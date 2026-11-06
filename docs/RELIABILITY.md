# Reliability

- 版: 1.0-draft
- 対象: v0.1
- 関連: `STORAGE.md`、`TRANSACTIONS.md`、`RECOVERY.md`

## 1. 目的

v0.1 の Reliability は、次の 3 つを先に固める。

1. 永続化境界ごとの状態を再現できること
2. `fsck` が破損を検出できること
3. 復旧が ref / index / object の実状態から決定できること

## 2. 実装済み

### 2.1 fsck

`Repository::fsck()` は読み取り専用で次を検査する。

- ref の magic / version / checksum / generation / head
- ref head が commit を指すこと
- commit の tree / parents
- tree の entries と blob
- index の magic / version / checksum / line_id / entries
- index の blob_id が存在すること
- object の magic / type / version / payload_len / hash
- `objects/tmp` / `.metro/tmp` の temp file
- `index.next` の残骸
- 到達不能 object の report（削除はしない）

`FsckReport { errors, warnings, unreachable }` を返す。`errors` が空なら `ok() == true`。

### 2.2 audit（best-effort）

- `commit` / `reset` の成功後に `.metro/audit/log.jsonl` へ 1 行追記する。
- 形式は `{"ts":<ns>,"action":"commit|reset","head":"b3:..."}`。
- 追記失敗はコマンドを失敗させない（正しさに不要）。
- `fsck` は末尾が改行で終わらない場合に warning を出す。

### 2.3 状態ベースの crash test

実際のプロセス kill ではなく、永続化境界の状態を直接作って復旧を検証する。

| 状態 | テスト |
|---|---|
| commit 前（index.next あり、ref 旧） | `discards_index_next_when_ref_not_updated` |
| ref 更新後、index apply 前 | `applies_matching_index_next` |
| index 欠落 | `rebuilds_index_from_tree` |
| index 破損 | `detects_corrupt_index` |
| ref が欠落 object を指す | `detects_missing_head_object` |
| object 破損 | `detects_corrupt_object` |
| 到達不能 object | `reports_unreachable_objects_without_failing` |
| temp file 残骸 | `reports_temp_files` |

## 3. 実プロセスクラッシュ

`crates/metro-core/tests/process_crash.rs` が、子プロセスを commit の 8 境界と add の index 書込前で `process::exit(134)` させる。unwind も Drop も走らない。

各境界で確認する:

- ref の到達状態（ref 前は head 0、ref 後は非 0）
- `fsck` が errors なし
- `recover` 後も `fsck` が errors なし
- staged した user file が消えない

これは電源断ではなく「プロセスが境界で即死する」テスト。

## 3.1 VM クラッシュ

### WSL2 VM termination

`wsl --terminate` で 13 回。すべて `fsck` 0。VM レベルだが、ディスクキャッシュ消失の再現ではない。

### QEMU + Ubuntu 24.04（電源断近似）

- Ubuntu 24.04 cloud image、`cache=unsafe` の data disk。
- crash モードで commit ループ → QEMU を強制終了 → check モードで `recover` / `fsck`。
- **ランダム 50 サイクル（2026-11-06）**: 35〜54 秒で kill。50/50 で `fsck` 0、untracked sentinel 消失 0。
- **境界別 50 サイクル（2026-11-06）**: add / object rename / index.next / ref replace / index apply の before/after 各 5 回。`metro-boundary` で境界に到達させ、`sync` せず `poweroff -f`。50/50 で `fsck` 0。
- `cache=unsafe` により ext4 の block bitmap checksum 不一致が実際に発生し、再起動後の journal replay で復旧。
- **発見・修正**: 38 サイクル目（親チェーン約 11,000 commits）で `fsck` が再帰により stack overflow。`walk_commit` を明示スタックの反復 DFS に変更し、回帰テストを追加。
- 手順と生データ: `docs/VM-POWERLOSS.md`、`F:\metro\vm\README.md`。

D1（境界ごと 10 回 + 全体 50 サイクル）は完了。

## 4. まだやっていないこと

- 10 万ファイル規模の fsck 性能
- malicious repository の fuzz

## 5. 次の Reliability 作業

1. 大規模リポジトリでの fsck / status / commit 性能
2. malicious repository の fuzz

## 6. 設計上の制約

- v0.1 は単一 writer。複数 writer の競合は対象外。
- `fsck` は自動修復しない。`index rebuild` / temp 削除は明示操作にする。
- 到達不能 object は report のみ。GC は v0.2。
- Windows の directory fsync は best-effort。file fsync + replace を必須とする。
- OneDrive / junction / reparse point は v0.1 の対象外。
