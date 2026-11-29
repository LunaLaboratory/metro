# metro standalone 移行（2026-11-29）

このリポジトリは `D:\Workspace\main`（Obsidian vault / monorepo）から
metro 関連のパスだけを抜き出したスタンドアローン git である。

## 移行内容

| 項目 | 移行前 (monorepo) | 移行後 (このリポジトリ) |
|------|-------------------|--------------------------|
| コード | `projects/software/metro/` | リポジトリ直下 |
| 配布物 | `release/metro/v0.3.x/` | `release/v0.3.x/` |
| ブランチ | `metro` (`84162122`) | `metro` (`bef33c7`) |
| ブランチ | `metro-w4w5` (`f7c0d15`) | `metro-w4w5` (`625532e`) |
| タグ | `releases/metro/v0.3.0`〜`v0.3.8` | 同名タグ（filtered commit を指す） |

- 履歴は 228 commit。monorepo で `projects/software/metro` または
  `release/metro` を変更したコミットだけを残し、パスを書き換えている。
- 書き換えは `git filter-repo --path projects/software/metro --path release/metro
  --path-rename projects/software/metro/: --path-rename release/metro/:release/`。
- 旧→新の commit 対応表は `E:\metro-accident\commit-map.txt` に保存した
  （このリポジトリには含めない）。

## 既知の制約

- monorepo 側の `.agents/`、`CHANGELOG.md`、`tools` などの運用系は移行していない。
  このリポジトリの運用は `AGENTS.md` を参照。
- ドキュメント内の古い monorepo パス (`projects/software/metro`) は
  コメント・歴史的記述として残っている箇所がある。
- `release/metro/` を指していた箇所は `release/` に置換済み。

## 事故記録（monorepo 側）

移行作業中、`git filter-repo --source E:/metro-work ...` の書き込み先が
カレント repo（`D:\Workspace\main` の共有 object store）だったため、
monorepo の `refs/heads/main` が削除され、tip `f39d02a7` と main 専用の
merge 履歴が gc で消失した。

- 復旧: main の作業ツリー/index の tree `bda51c88` から
  `2d5baa0f`（root commit）として内容を復元。作業ツリーの内容は無傷。
- 消失: main tip `f39d02a7` と main 専用コミット（2026-11-25 の railid シリーズ等）。
  remote / bundle / shadow copy がなく復旧不能。
- このリポジトリの履歴・内容には影響なし（同じ実行で生成された filtered refs から作成）。
- 詳細: `E:\metro-accident\`（commit-map / ref-map / changed-refs）と
  monorepo `.agents/massanger/miss/000001.jsonc`。
