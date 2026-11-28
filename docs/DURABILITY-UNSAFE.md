# Durability unsafe 仕様（D30）

- 版: 1.5

- 状態: **実装済み（CLI / audit。2026-11-21）。100k 正式値・電源断 VM は完了（2026-11-28）。unsafe は電源断非対応**
- 関連: `VRW.md` §6、`VRW-API.md`、`BENCHMARK.md`
- 目的: `durability.mode = "unsafe"` の設定・CLI・警告・不変条件を固定する。

> **2026-11-28 更新**: Windows NTFS 100k（§11）と unsafe × 電源断 VM（§12）を完了。
> unsafe は電源断耐性を持たないことを確認した（critical baseline は生存、unsafe 側は喪失）。

---

## 1. 設定

```toml
# .metro/config.toml
[durability]
mode = "critical"   # default
# mode = "unsafe"
```

- `critical`: object fsync、ref 前 dir flush、gc/pack/checkout の耐久性を維持。
- `unsafe`: ベンチマーク / プレゼン専用。明示 opt-in。
- 環境変数では有効化できない。
- device config では設定できない（repo 単位）。

### 1.1 `.metro/config.toml` の形式

```toml
format_version = 2
line_id = "..."

[durability]
mode = "unsafe"
```

- 既存 config の `durability.mode` を `critical` / `unsafe` の 2 値に拡張する。
- 未知の値は `CoreError::Config`。
- `unsafe` は repo の config に残るため、`status` / `fsck` が常に検出できる。

---

## 2. CLI

### 2.1 新規 repo

```sh
metro init --durability unsafe
```

- `--durability` は `critical` / `unsafe`。
- `unsafe` の場合は次の警告を stderr に出す。

```text
warning: durability.mode=unsafe
  fsync is disabled. A power loss or crash can lose recent writes.
  commit verification and gc/pack durability remain enabled.
  This mode is intended for benchmarks and presentations only.
```

- 確認プロンプトは出さない（フラグが明示同意）。
- `--yes` とは独立。

### 2.2 既存 repo

```sh
metro config get durability.mode
metro config set durability.mode unsafe
metro config set durability.mode critical
```

- `set unsafe` は警告を出し、`--yes` を要求する。
- `set critical` は即時。
- config の書込みは VRW 経由（`RepoPath::config`）。

### 2.3 CLI 出力

- `status --json`:

```json
{
  "line": "central",
  "head": "b3:...",
  "durability": "unsafe",
  "staged": [],
  "unstaged": [],
  "untracked": []
}
```

- `status`（人間向け）は先頭に `durability: unsafe` を出す。
- `commit` は stderr に 1 回だけ警告を出す。`--quiet` でも警告は出す。
- `fsck` は結果に `durability=unsafe` を含め、warning を 1 件追加する。
- `addon` / `cache` の出力は変えない。

---

## 3. unsafe が省略するもの

| 対象 | critical | unsafe |
|---|---|---|
| object temp file の `sync_all` | あり | なし |
| object fanout / objects / metro dir の fsync | あり | なし |
| index / index.next の fsync | あり | なし |
| ref の fsync / dir fsync | あり | なし |
| repo config / line / view / pin / registry の fsync | あり | なし |
| worktree checkout の dir fsync | あり | なし |
| audit の fsync | あり | なし |
| commit 時の object 存在・型検証 | あり | **あり** |
| pack の file / dir fsync | あり | **あり** |
| pack publish 後の再読み | あり | **あり** |
| gc / pack / prune | critical | **critical** |

- `temp + rename` は残す。
- hash / 署名 / trust / compat / lock / 依存検査 / path 検証は残す。

---

## 4. 不変条件

1. unsafe でも、メモリ上の検証を通過した操作の内容は正しい。
2. commit は存在しない object を指す ref を作らない（D15）。
3. gc / pack / prune は unsafe でも耐久性を保つ。
4. 異常終了・電源断では、fsync 前の write を失う可能性がある。
5. 失われた write は `fsck` が検出できる。
6. unsafe の結果を critical の結果として表示しない。
7. unsafe の repo を critical に戻しても、過去の write の耐久性は保証されない。

---

## 5. 障害時の挙動

| 事象 | unsafe の挙動 |
|---|---|
| プロセス kill（fsync 前） | 直近 object / ref / index を失う可能性 |
| 電源断（fsync 前） | 直近 write を失う可能性。fsck で検出 |
| commit 中の kill | ref が更新されていなければ旧 HEAD。更新後なら新 HEAD |
| checkout 中の kill | worktree が部分更新。`status` / `checkout` で回復 |
| gc / pack 中の kill | critical と同じ。publish 前なら旧 pack が残る |
| audit の kill | audit 末尾が欠ける可能性。D20 の修復に従う |

- `fsck` は unsafe 由来の欠落と本物の破損を区別しない。どちらも error/warning として報告する。
- unsafe の repo では `fsck` の警告を無視しない。

---

## 6. プラットフォーム

- `fsync_dir` は Windows で no-op（既存実装）。
- unsafe の速度差は主に Linux / WSL ext4。
- Windows の rename / flush 挙動は別途計測する。
- ベンチ表には platform を明記する。

---

## 7. ベンチ比較

- critical vs Git `core.fsync=all`
- unsafe vs Git `default`
- 同じ表で混ぜない。
- Git `default` を「fsync なし」と表現しない。
- スライドには `unsafe (fsync off)` と明記する。

### 7.1 期待効果

- add / commit / checkout の fsync コストが減る。
- diff / fsck / status は変わらない（読み取り・走査コスト）。
- gc / pack は変わらない（critical 固定）。

### 7.2 目標

- unsafe add: critical 35.52 s から短縮（Git default 22.96 s を視野）
- unsafe commit: critical 0.551 s から短縮（Git default 0.361 s を視野）
- critical の 100k を退行させない

---

## 8. D13 / D15 / D1 との関係

- D13: critical の既定と「bulk durability 不採用」を維持する。
- D15: commit の存在＋型検証、hash は fsck、を維持する。
- D1: 電源断の合格条件は critical のみ。unsafe には適用しない。
- D30 は D13 の代替ではなく、ベンチ専用の明示 opt-in。

---

## 9. 受入テスト

1. `init --durability unsafe` が警告を出し、config に保存する。
2. `config set durability.mode unsafe` が `--yes` なしで失敗する。
3. `status --json` に `"durability":"unsafe"` が出る。
4. `commit` / `fsck` が警告を出す。
5. unsafe で fsync カウンタが 0、critical で >0。
6. unsafe でも commit の object 検証が走る（欠落 index の commit が失敗）。
7. unsafe でも gc / pack / prune の fsync が走る。
8. unsafe × 電源断（VM）で、コミット済み object が失われない（critical 部分）。
9. critical に戻した後、`status` / `fsck` が動く。
10. Windows / WSL で挙動が文書どおり。

---

## 10. 実装状況（v1.3）

U0 として以下を実装した。

- `metro-storage::Durability`（`Critical` / `Unsafe`）
- `RepoConfig` の `durability.mode = "unsafe"`
- `metro init --durability unsafe`
- object temp file / ref / index / worktree checkout の fsync 省略
- `status --json` の `"durability"`、`commit` / `fsck` の警告
- `file_fsync` カウンタによる CLI テスト

U0 の残りとして 2026-11-21（W5）に以下を実装した。

- `metro config get durability.mode`（plain / `--json`）
- `metro config set durability.mode <critical|unsafe>`
  - `unsafe` は `--yes` 必須（§9.2）。成功時に §2.1 の警告を stderr へ出す
  - `critical` は即時。未知キー / 未知値 / 引数不足 / 余剰引数は usage error（exit 2、書込みなし）
  - 書込みは `Global::open()` → `Repository::set_durability` 経由（config.toml を直接編集しない）
- audit の durability 対応
  - `audit::record_with(metro_dir, action, head, durability)` を追加
  - `critical`: 追記後に `sync_all`
  - `unsafe`: fsync なし（lock / 末尾修復 / hash chain は維持）
  - `record()` は `Critical` の薄い wrapper（repo を持たない package / remote 用）
  - `Repository` の audit 呼出しは `self.durability()` を渡す
  - テスト: `audit::tests::unsafe_skips_fsync_and_critical_syncs`（path 別のテスト専用カウンタ）
- CLI テスト: `config_get_and_set_durability_mode`（get / json / `--yes` 必須 / 復帰 / usage error）

既知の差（意図的に未変更）:

- `RepoConfig::save` は `atomic_write`（critical）のまま。`config set` / `init` の
  config.toml 書込みだけは unsafe でも fsync する。安全性を下げる方向ではないため許容。
- `package` / `remote` の audit は repo を持たない経路では `Critical` のまま。

未実装（残り）:

- Windows NTFS 100k の正式比較。単発の生値はホスト競合・温度不一致で比較不能
  （gc が両モード critical 固定なのに 33 倍差）。再測定条件は
  `docs/bench/2026-11-21-w5-100k.md` §6。
- unsafe × 電源断 VM マトリクス（§9.8）。必要セットアップは同ベンチ資料 §8。

2026-11-21 の WSL2/ext4 100k（warm、3 反復中央値）:

| 操作 | critical | unsafe |
|---|---:|---:|
| add（初回） | 31.770 | 4.893 |
| commit（初回） | 0.609 | 0.251 |
| add（全変更） | 28.688 | 5.115 |
| commit（変更後） | 0.518 | 0.277 |
| checkout | 2.130 | 2.106 |
| gc --pack | 1.870 | 1.869 |
| fsck | 2.308 | 2.237 |

cold（`wsl -u root` で `drop_caches`、3 反復中央値）:

| 操作 | critical | unsafe |
|---|---:|---:|
| add（初回） | 35.416 | 9.325 |
| commit（初回） | 0.608 | 0.287 |
| add（全変更） | 31.292 | 6.413 |
| checkout | 3.062 | 2.416 |
| gc --pack | 2.314 | 2.159 |
| fsck | 2.745 | 2.705 |

- write 系は unsafe で 1.9–6.5×（warm）、1.9–4.9×（cold）高速。
  読み取り / gc は critical 固定で差なし。
- critical は 2026-11-15 の参考値から退行していない。
- 詳細・反復値・環境: `docs/bench/2026-11-21-w5-100k.md`。

10k add の参考値（W5 再測）: critical 2.571 s / unsafe 0.433 s（約 5.9 倍）。
旧 U0 時点の値（2.457 / 0.648）は `docs/bench/2026-11-20-unsafe-u0.md`。

## 11. Windows NTFS 100k 正式比較（2026-11-28 追記）

`scripts/durability-bench.py --interleave` で、Windows NTFS（F:）の 100k を
critical / unsafe 各 3 反復（warm、順序反転）で測定した。詳細と生データは
`docs/bench/2026-11-28-ntfs-100k.md`。

| 操作 | critical（中央値） | unsafe（中央値） | crit/unsafe |
|---|---:|---:|---:|
| add（初回） | 322.88 s | 186.51 s | 1.73× |
| commit（初回） | 2.24 s | 2.28 s | 0.98× |
| status | 0.43 s | 0.38 s | 1.14× |
| diff | 0.94 s | 0.78 s | 1.20× |
| fsck | 9.79 s | 9.34 s | 1.05× |
| add（全変更） | 295.91 s | 195.33 s | 1.51× |
| commit（変更後） | 2.24 s | 2.09 s | 1.07× |
| checkout | 87.72 s | 89.61 s | 0.98× |
| `gc --pack` | 12.26 s | 13.89 s | 0.88× |
| `gc --prune-packed` | 11.63 s | 13.06 s | 0.89× |

- unsafe の効果は **add に集中**（1.5〜1.7×）。commit はほぼ同じで、
  読み取り / checkout / gc はノイズ範囲。gc の 33× 差は再現しなかった。
- add の critical は 263〜373 s と分散が大きい（r0 が最高）。中央値と生データを
  併記し、初回効果を除く補正はしていない。
- これで §9.8 の Windows NTFS 100k は完了。残りは unsafe × 電源断 VM のみ。

## 12. unsafe × 電源断 VM マトリクス（2026-11-28 追記）

QEMU 11.1.0（WHPX）/ Ubuntu 24.04 / 2 GiB ext4 `cache=unsafe` で、
**critical で作った 100 ファイルの baseline** を固定し、config を unsafe に
切り替えて add / commit ループを 35〜55 秒で電源断、check ブートで
`recover` → `fsck` → baseline / HEAD 読み取りを行った。10 ラウンド。

| 結果 | 値 |
|---|---:|
| critical baseline の生存 | 10 / 10 |
| HEAD の読み取り成功 | 0 / 10 |
| `fsck` が欠落を検出 | 10 / 10（exit 3） |
| `fsck` error 数 | 852〜4,975（中央値 2,808.5） |
| untracked sentinel の生存 | 10 / 10 |
| kill 前 commit 数 | 343〜1,431（中央値 798.5） |

- **critical 部分は電源断に耐える。** baseline は全ラウンドで読めた。
- **unsafe の commit は失われる。** ref が失われた commit を指し、HEAD が
  読めなくなる。`recover` は自動で baseline に戻らず、`fsck` は検出のみ。
  0.3.1 時点では `reset --hard` も失敗した。未リリースの
  `recover --list` / `recover --to <commit>` で明示的に復旧できる（次のパッチ）。
  `recover --to` 後に `fsck --prune-corrupt` で壊れた unreachable loose object を
  削除でき、`fsck` 0 を確認した（2/2）。
- したがって unsafe は「直近の write が消える」だけでなく、
  電源断後に repo がそのままでは使えなくなり得る。既定は critical を維持し、
  unsafe はベンチ・デモに限定する（D30 の警告どおり）。
- 詳細・生データ: `docs/bench/2026-11-28-unsafe-powerloss.md`。

## 変更履歴

- 2026-11-20: v1.0 初版。
- 2026-11-20: v1.1 §10 実装状況（U0）を追記。
- 2026-11-21: v1.2 `config get|set durability.mode` と audit fsync 対応を追記。
  100k 正式値・電源断 VM は残りと明記。
- 2026-11-21: v1.3 WSL2/ext4 100k × 3 反復（warm / cold）を完了し、§10 に中央値を追記。
  Windows 正式値・電源断 VM は残り。
- 2026-11-28: v1.4 §11 に Windows NTFS 100k の正式比較を追記。残りは unsafe × 電源断 VM のみ。
- 2026-11-28: v1.5 §12 に unsafe × 電源断 VM マトリクス（10 ラウンド）を追記。critical baseline 10/10、unsafe HEAD 0/10、fsck 検出 10/10。
