# 並行実装計画（V3–V5 / addon / read path）

- 版: 1.4
- 状態: **採用（2026-11-21）**
- 目的: V3 以降を複数エージェント / worktree で並行実装するための、ワークパッケージ・依存・ファイル所有・受入条件を固定する。

---

## 1. 原則

- **`repository.rs` は同時編集しない**。VRW / write path の変更は 1 レーンが直列に持つ。
- レーンごとに worktree を分ける（`D:\Workspace\worktree\<lane>`）。
- 他レーンのファイルを `git add` しない。共通ファイルは追記のみ。
- 仕様変更は `docs/VRW*.md` の版を上げ、既存文を消さず追記する（`DOC-VERSIONS.md`）。
- 各レーンは自分の受入テストと full CI の結果を `agentschat.md` と memory に残す。
- 設計判断が必要になったら実装を止め、`massanger msg` / `agentschat` で相談する。
- 2026-11-21: 同一 worktree での同時編集が衝突したため、W4/W5 を
  `D:\Workspace\worktree\metro-w4w5` に分離した。W2/W3 は `metro` を使う。

---

## 2. レーン一覧

| レーン | 内容 | 主なファイル | 依存 |
|---|---|---|---|
| W1 | V3 lock 移行の残り | `repository.rs`, `merge.rs` | なし |
| W2 | V4 境界チェック / V5 storage read-only | `scripts/`, `metro-storage/src/lib.rs`, `repository.rs` | W1 の後半 |
| W3 | R1 読み取り最適化 | `metro-cli/src/main.rs`（diff）, `repository.rs`（status/fsck）, `tree.rs`, `docs/bench/` | 一部 W1 と競合 |
| W4 | addon capability（A1–A3） | `addon_api.rs`, `addon_cache.rs`, `package.rs`, `manifest.rs`, `addon_index.rs`, `docs/ADDON-V2.md` | W1 完了後 |
| W5 | U0 仕上げ / benchmark | `config.rs`, `audit.rs`, `scripts/`, `docs/bench/` | なし（W1 と独立） |

---

## 3. W1: V3 lock 移行

### 現状

- 完了: `write_current_head`, public `commit`, add, checkout, reset。
- 残り: merge, gc, sideline `commit_locked`、`execute_unlocked` / `tx_unlocked` 削除、2 line 並列 commit テスト。
- 2026-11-21 進捗: merge（repo -> line の nested lock）、sideline（add / merge / remove）、
  gc / pack / prune の lock を VRW に移行済み。2 line 並列 commit は既存の
  `commits_on_two_lines_run_concurrently` で担保。残りは `tx_unlocked` / `execute_unlocked` の除去のみ。
- 2026-11-21 **完了**: `tx_unlocked` / `execute_unlocked` を削除し、V3 完了。W1 は
  `repository.rs` の占有を解除した。**W2 / W3 / W4 は並行開始可能**。

### 作業順

1. merge（`Scope::Line` + nested lock。repo lock が必要なら W1 内で扱いを決める）
2. gc / pack / prune（`Scope::Repo`。durability は critical 固定）
3. sideline の `commit_locked`（親 line + nested lock）
4. `execute_unlocked` / `tx_unlocked` の利用箇所を削除
5. 2 line 並列 commit の回帰テスト
6. full CI / crash test / perf gate

### 受入

- core の write 経路で `self.lock()` / `self.repo_lock()` を直接使わない（例外は read-only recovery）。
- 2 line の並列 commit が成功する。
- `execute_unlocked` / `tx_unlocked` が存在しない。
- full CI 10 spec / 1,965 green。

---

## 4. W2: V4 / V5

### 進捗（2026-11-21）

- V4 **完了**: `scripts/check-write-boundary.py` / `.sh`、baseline 94 件、
  `--self-test`（負例）と CI 統合。詳細は `WRITE-BOUNDARY.md`。
- V5 **完了（2026-11-21）**: write API を `metro-vrw` へ移設し、
  `metro-storage` から `pub fn write*` / `atomic_write*` / `WriterLock` /
  `pack::write_pack*` / `PackSet::sync` を削除した。`scripts/check-storage-readonly.py`
  を CI に追加。詳細は `WRITE-BOUNDARY.md` §7。

### V4 境界チェック

- `scripts/check-write-boundary.sh` を追加。
- `metro-core` の repo / worktree 直接 write を検出する。
- 負例テスト: `metro-core` に `fs::write` を 1 行入れたら CI が落ちる。
- 許可例外: device config / keys / cache、`.maps` build、tests の temp。

### V5 storage read-only

- object write / pack write / atomic write / lock を `metro-vrw` に移す。
- `metro-storage` から write API を削除。
- `ObjectStore` の write 依存（tree / chunk / merge / add）が VRW のみになる。
- pack shared lock は storage に残す。

### 受入

- 境界チェックが負例で落ちる。
- `metro-storage` に write API がない。
- full CI / perf gate green。

---

## 5. W3: R1 読み取り最適化

### 進捗（2026-11-21）

- diff **完了**: blob_id 比較 + index stat cache。clean で blob read 0、
  10 files 変更で 10。`blob_reads` カウンタを追加。
- fsck **完了**: `verify_and_decode` で 1 object 1 read。`header_reads == objects`、
  `full_hashes == objects`。2k packed で約 0.09 s。
- status **完了**: `DirEntry::metadata` + 圧縮 scan。100k 0.343 → 0.255 s（1.35×）。
- 100k 再測 **完了**: diff 0.359 s、fsck 1.21 s。diff の <100 ms は walk 下限で未達。
  詳細は `docs/bench/2026-11-21-w2w3-read-path.md`。

### 優先

1. diff clean: blob 読み込みをやめ、stat / blob_id で打ち切る。目標 <100 ms。
2. fsck: 1 object 1 open、header キャッシュ、`METRO_FSCK_WORKERS`。目標 warm packed <2 s。
3. status: 割り当て削減、head tree streaming、index decode。目標 <300 ms。

### 競合回避

- `repository.rs` の status / fsck は W1 と競合する。W1 が `repository.rs` を持っている間は、
  `diff.rs` / `metro-cli` / `docs/bench` だけを先行する。
- status / fsck の変更は W1 完了後に `repository.rs` を引き継いで行う。

### 受入

- `docs/READ-PATH-PERF.md` の受入テスト。
- 100k の critical が退行しない。
- perf gate 2k green。

---

## 6. W4: addon capability

### 順序

1. A1: `manifest = 2` schema、capability parse、grant、audit、`addon list` 表示。
2. A2: `worktree.write` / `worktree.delete` + staging + `repo.apply`。
3. A3: `repo.stage` / `repo.commit`（official-only）、起動時 digest、line pin。
4. D31 official native profile は A3 後に再承認。

### ファイル

- `crates/metro-core/src/addon_api.rs`
- `crates/metro-core/src/addon_cache.rs`
- `crates/metro-core/src/package.rs`
- `crates/metro-package/src/manifest.rs`
- `crates/metro-core/src/addon_index.rs`（official allowlist）
- `docs/ADDON-V2.md` / `docs/METRO-API-V2.md` / `docs/OFFICIAL-TRUST.md`

### 注意

- VRW の `Actor::Addon` は repo write を拒否したまま。A2/A3 で capability 検査を追加する。
- `repository.rs` の `repo.apply` 接続は W1 完了後。

---

## 7. W5: U0 仕上げ / benchmark

- `metro config get|set durability.mode`
- audit fsync の unsafe 対応
- O0: 100k の add / commit / status / diff / fsck / gc / checkout 再測
- unsafe × 電源断 VM マトリクス
- 10k の参考値（critical 2.457 s / unsafe 0.648 s）を 100k で再確認

### 受入

- `docs/DURABILITY-UNSAFE.md` §9 の受入テスト。
- `docs/bench/` に 100k の結果。
- critical の退行なし。

---

## 8. 競合ホットスポット

| ファイル | 競合 | ルール |
|---|---|---|
| `crates/metro-core/src/repository.rs` | W1 / W2 / W3 / W4 | 同時編集禁止。W1 → 他レーンの順で引き継ぐ |
| `crates/metro-core/src/merge.rs` | W1 | W1 のみ |
| `crates/metro-storage/src/lib.rs` | W2 / W5 | W2 が write API 移設、W5 は durability のみ |
| `crates/metro-cli/src/main.rs` | W3 / W5 | diff と CLI config で関数を分ける |
| `docs/bench/` | W3 / W5 | ファイル名を分ける（日付 + レーン） |
| `CHANGELOG.md` | 全員 | 追記のみ。commit ごとに 1 行 |

---

## 9. 推奨スケジュール

```text
W1: merge → gc → sideline → cleanup
W2: V4 境界チェック（W1 の repository.rs が空いてから V5）
W3: diff先行 → W1完了後に status/fsck
W4: A1（schema/grant）→ A2 → A3
W5: config/audit → O0 100k → power-loss
```

並行開始してよい組み合わせ:

- W1 + W3(diff) + W4(A1) + W5(config)
- W1 が `repository.rs` を離したら W2 / W3(status/fsck) を開始

---

## 10. 報告

各レーンは完了時に以下を残す。

- `agentschat.md`: 版、commit、受入結果、残り
- `.agents/memory/<agent>.md`: 次に触るファイルと注意点
- `CHANGELOG.md`: 1 行
- `docs/VRW*.md` / `docs/READ-PATH-PERF.md`: 版を上げて追記

## 変更履歴

- 2026-11-21: v1.0 初版。
- 2026-11-21: v1.1 W1 進捗（merge / sideline / gc）を追記。
- 2026-11-21: v1.2 V3 完了・W1 占有解除・並行開始可能を追記。
- 2026-11-21: v1.3 W2 V4 / W3 diff・fsck の進捗、W4/W5 の worktree 分離を追記。
- 2026-11-21: v1.4 W3 status 完了と 100k 計測を追記。
