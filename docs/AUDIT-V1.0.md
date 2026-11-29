# v1.0 監査（欠陥探し・実用性検査）

2026-11-30、1.0.0 公開後に 4 本の監査を実施した。追跡ファイルは変更せず、
`metro.exe` を捨て repo で操作した結果を `.local/v1/` に保存した
（`defects-pack.md` / `defects-core.md` / `ux-basics.md` / `ux-ext.md`）。

## 1. 1.0.1 で修正したもの

| 種別 | 内容 | 修正 |
|---|---|---|
| defect / UX blocker | merge 競合のまま `commit` でき、marker が履歴に入る | 競合 path の index blob を `merge.toml` に記録し、未解決の commit を拒否 |
| defect | 競合中に `checkout --force` すると `merge.toml` が残り、次の commit が両側を巻き戻す | 競合中の `checkout` を拒否 |
| defect | 競合中に `reset --soft/--mixed` すると `merge.toml` が残り復旧不能 | 競合中の `reset` を拒否 |
| UX high | `tag v1` が revision として解決されない（`show v1` 等が失敗） | `resolve_revision` が tag を解決 |
| defect high | `gc --compact` が旧 pack を hash 検証せず削除する | 全 object を read + hash 検証してから retire。失敗時は新 pack を削除 |
| defect high | 失敗した gc が検証不能な pack を残し、以後 gc 不能になる | 失敗時に新 pack / index を削除 |
| UX high | `clone` が `METRO_USER_*` を無視して `metro@localhost` で commit する | `clone_into_as` で init と同じ identity を使用 |
| defect medium | `recover --to` が別 line の commit を受け入れる | line_id を検証 |

## 2. 1.0.2 以降に回したもの

- `fsck` は loose 重複がある packed record の hash を省略する（false negative）。
- delta 復元の `payload_len` に `max_object_size` の上限がない。
- `line sideline add` の失敗時に index が巻き戻らない（phantom staged deletion）。
- v1 index の `base_assumed` を commit / recover が無視する。
- `line end` が branchline の line を削除できる。
- `gc`（plain）が到達不能履歴を即時削除する（grace / 確認なし）。
- `recover --to` が staged を untracked に落とす。
- `diff` が ignore / untracked を表示する。
- 実行時エラーが全コマンド一覧を表示する（usage の出し分け）。
- Windows の `file:///E:/...` URL、`remote add` の検証、key trust の導線。
- merge / pull の署名（`pull` に `--sign` がない）。
- capability install の対話確認、`official revoke` の検証、`policy strict` の commit 適用。

## 3. 監査で確認できた良い点

- push の non-fast-forward / unsigned / unknown key 拒否。
- dirty worktree の checkout / merge 拒否。
- `.maps` と install 後の改竄検出。
- pack + 署名の clone roundtrip。
- crash / fsync EIO / SIGKILL の既存テスト。
