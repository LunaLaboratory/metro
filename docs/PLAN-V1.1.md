# metro v1.1 改善計画（第 1 弾）

対象: `docs/IMPROVEMENTS-V1.1.md` の A〜E。5 本の作業ブランチを並行で作り、
検証後に統合する。実施済み（2026-11-30）。format freeze の対象外（CLI / UX / 鍵導線のみ）。

## 1. 作業パッケージ

| ID | 内容 | 主なファイル | ブランチ |
|---|---|---|---|
| A | 実行時エラーで usage を出さない。per-command の短い usage | `crates/metro-cli/src/main.rs`, `crates/metro-cli/tests/cli.rs` | `improve/error-ux` |
| B | `HEAD~N` / `HEAD^` / `rev~N` / `rev^N`、`log <rev>`、`commit --amend` | `crates/metro-core/src/repository.rs`, `crates/metro-cli/src/main.rs`, tests | `improve/revisions` |
| C | `key import`、`key trust --pub`、merge / pull の `--sign` | `crates/metro-cli/src/main.rs`, `crates/metro-core/src/signing.rs`, `remote.rs`, tests | `improve/keys` |
| D | `diff` の ignore / untracked 既定、`checkout` のヒント | `crates/metro-cli/src/main.rs`, `crates/metro-core/src/diff.rs`, tests | `improve/diff-checkout` |
| E | `gc` の grace / 明示削除、`recover --to` の staged 保持 | `crates/metro-core/src/repository.rs`, `crates/metro-cli/src/main.rs`, tests | `improve/gc-recover` |

worktree: `E:\metro-wt-err` / `E:\metro-wt-rev` / `E:\metro-wt-key` /
`E:\metro-wt-diff` / `E:\metro-wt-gc`。

## 2. 受入条件

### A
- 引数エラー（不明フラグ、必須引数なし）は exit 2、`metro: <message>` + **短い usage 1 行**。
- 実行時エラー（存在しない addon、clone 先が非空、remote 不在など）は exit 1、
  `metro: <message>` のみ（usage を出さない）。
- 失敗メッセージに次のアクションを含める（例: `run metro help clone`）。
- 既存の終了コード規約（2 = usage、1 = 一般、3 = 破損、4 = 要復旧）を維持。

### B
- `metro log --oneline HEAD~1`、`show HEAD^`、`checkout HEAD~2`、`reset --soft HEAD~1` が動く。
- `HEAD^2` は merge の 2 番目の親。`rev~N` は first-parent を N 回。
- 範囲 `A..B` は `log` / `diff` で受ける（少なくとも `log A..B`）。
- `commit --amend` は HEAD を置き換え、親を引き継ぎ、index をそのまま使う。
- 既存の hex / tag 解決を壊さない（1.0.1 の tag 対応を含む）。

### C
- `metro key import <file>` で公開鍵を `.metro/keys/<id>.pub` に取り込む。
- `metro key trust <id> --pub <file>` が import を兼ねる。
- `metro merge --sign <id>` は既存。`metro pull --sign <id>` を追加。
- 署名鍵が見つからない場合、`key import` を案内する。
- `push` の unknown key エラーに「相手 repo で `key trust`」を案内。

### D
- `metro diff` の既定は tracked の変更のみ（status と同じ扱い）。ignored / untracked は
  `--all` で含める。`--staged` / rev / range との組み合わせを壊さない。
- `checkout <rev>` の非 JSON 出力に「HEAD は動いていない。戻すには `metro checkout HEAD`」を
  1 行追加する。`--json` の形は変えない。

### E
- `metro gc` の既定は **grace**。到達不能 object を報告するだけで削除しない。
  削除は `--prune-now`（明示）で行い、`--grace-days <N>`（既定 14）より新しい object は
  `--prune-now` でも残す。`--prune-now --force` で age を無視する。
- `gc --pack` / `--compact` / `--prune-packed` の挙動は変えない。
- `metro recover --to <rev>` は staged を保持する: 現在の index の「HEAD との差分」を
  target の tree に path 単位で重ね、staged として残す。worktree は触らない。
- テスト: grace で残る / `--prune-now --force` で消える。staged が recover 後も staged のまま。

## 3. 手順

1. 各エージェントは自分の worktree で実装し、対象テストを green にして commit（push しない）。
2. 本体が A → B → C → D → E の順に merge し、conflict を解消。
3. 全 workspace tests / clippy / fmt / WSL full CI を 1 回実行。
4. 1.1.0 としてビルド・公開・RPi smoke（別ターンでも可）。

## 4. ゲート

- `cargo test --workspace` / `cargo clippy --workspace --all-targets -- -D warnings` / `cargo fmt --check`
- WSL full CI（11 spec、remote 29/29）
- 追加した CLI テストが各パッケージに 1 本以上
- 既存の終了コード・エラーメッセージ規約を壊さない

## 5. backlog（第 2 弾以降）

- merge --continue
- Windows URL、remote add 検証、fsck の packed 検証、delta 上限
- sideline add rollback、base_assumed、line end、capability 対話、policy strict
