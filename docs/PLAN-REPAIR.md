# metro 内部修復計画（2026-12-14、実施済み）

リリース（1.2.0）は後回し。内部の欠陥・堅牢性の修復を先に行う。

## 配置（一本化済み）

- 正本: `G:\monospace\central\project\metro`（`.git` を内包する単独リポジトリ）
- GitHub: `https://github.com/LunaLaboratory/metro.git`（`origin`、push済み）
- 作業: `D:\metro-temp\work`（正本からのclone、ビルドはこの内部）

## 修復パッケージ

| ID | 内容 | ブランチ |
|---|---|---|
| R1 | delta復元の上限、fsckのpacked hash検証、`base_assumed`のガード | `fix/storage-safety` |
| R2 | sideline addの失敗時rollback/preflight、`merge --continue` | `fix/sideline-merge` |
| R3 | Windows `file:///` URL、ssh port、`policy strict`のcommit適用、capability installの対話確認 | `fix/remotes-policy` |

worktree: `D:\metro-temp\wt-storage` / `wt-sideline` / `wt-remote`

## 受入条件

### R1
- delta recordの `payload_len` が上限（既定object上限相当）を超える場合は
  確保前にエラーにする。
- `fsck` は loose重複があるobjectでも packed recordを読みhash検証する。
- `base_assumed = true` のindexでは commitを拒否し、`index rebase` / `index migrate` を案内する。

### R2
- `sideline add` は既存Mountとの重なり（配下/祖先）を事前に拒否し、
  途中で失敗した場合は nested repo と registry を巻き戻す。
- `merge --continue [--sign <id>] [-m <msg>]` で競合解消後のmergeを確定する。
  未解消（markerのままaddされた）場合は拒否する。

### R3
- `file:///E:/path` と `D:\path` をlocal remoteとして受ける。
- `ssh://host:port/path` のportをsshへ渡す。
- `policy strict` では署名なし/未信頼鍵のcommitを拒否する。
- addon installでcapability要求がありフラグが無くTTYの場合は `[y/N]` を出す
  （純粋関数に切り出して単体テスト可能にする）。

## 手順

1. 各エージェントはworktreeで実装・対象テスト・clippyを通してcommit（pushしない）。
2. 本体がR1→R2→R3の順に統合し、conflict解消。
3. workspace tests / clippy / fmt / write boundary を実行。
4. 結果を正本（G）へpushし、GitHubへもpushする（リリースtagは作らない）。
