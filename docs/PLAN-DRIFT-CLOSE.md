# ドキュメント乖離の残件処理計画（2026-11-30）

`docs/DOC-DRIFT.md` の残件を 5 パッケージで処理する（2026-11-30 実施済み）。原則:

- **実装が正**。docs を実装に合わせる。ただし実装が仕様に反する場合は、
  危険な挙動変更を避け、明示的に「未実装 / 制約」と書く。
- 新機能は freeze 対象外（CLI / registry / ignore / メタデータ）。
- V4 write boundary: core の新規書き込みは metro-vrw 経由。

## パッケージ

| ID | 内容 | 主な対象 | ブランチ |
|---|---|---|---|
| D1 | docs 全面整合 | `TECH.md`（現行仕様へ改訂）、`STORAGE.md` / `TRANSACTIONS.md` の index 記述、`FORMAT.md` に index v2 規範、`.jsonc`→`.toml` 統一、`PACKAGE.md` の HTTP fetch、`verify/README.md` の件数、`OFFICIAL-SITE.md` の URL 表、`HANDOVER.md` / `CI.md` の monorepo 残滓、エラーコード表 | docs のみ | `improve/docs-sweep` |
| D2 | branchline copy / adopt + fork registry + `.metrobranch-ignore` | `repository.rs`, `branchline.rs`, `ignore.rs`, `main.rs`, `LINES.md` | `improve/lines-a` |
| D3 | `merged_into` + end/close の仕様整合 + tombstone 表示 | `repository.rs`, `line.rs`, `main.rs`, `SPEC.md` / `LINES.md` | `improve/lines-b` |
| D4 | CLI 整合（短縮 usage の新フラグ、`diff --staged <rev>`、`gc --sidelines` の不正フラグ、fsck exit 4、`official revoke` 確認、`addon install` URL） | `main.rs`, `cli.rs`, docs | `improve/cli-align` |
| D5 | `fsck --all-lines` の branchline fork mount 解決 | `fsck.rs`, `reachability.rs`, `repository.rs`, tests | `improve/fsck-forks` |

worktree: `E:\metro-wt-docs` / `-linesa` / `-linesb` / `-cli2` / `-fsck2`。

## 受入条件

- D1: TECH.md が現行の object/pack/ref/index 形式・クレート構成を説明し、旧 envelope 記述が消える。
  FORMAT.md に index v2（`base_head` / `base_assumed` / flags）の規範レイアウトが入る。
  docs 内の `.jsonc` は実体（`.toml`）に統一。`gc --prune-temp` 等の存在しないコマンドが無い。
- D2: `line branchline copy <src> <dst>` と `adopt` が動く（line id 再発行、fork sideline の接頭辞更新、
  registry 更新）。`.metrobranch-ignore` を ignore 判定に追加（branchline 内のみ）。
  branchline 作成時に fork sideline registry を書く。テスト付き。
- D3: sideline に `merged_into` を記録し `line sideline list --json` に出す。
  `line list --all` / `line show` が tombstone を表示する。end/close の merge 挙動は
  SPEC と実装のどちらかに寄せ、docs に明記（自動 merge はしない）。
- D4: 短縮 usage が v1.1 の新フラグを列挙。`diff --staged <rev>` は受理または明示拒否。
  `gc --sidelines --grace-days` は usage エラー。fsck の exit code 記述を実装に合わせる。
  `official revoke` は TTY で確認（`--yes` で省略）。`addon install <url>` は実装するか
  docs を「local file のみ」に修正（危険なら後者）。
- D5: `fsck --all-lines` が branchline の fork mount を、その line の checkout と fork registry で
  解決する（中央 registry で誤検知しない）。テスト付き。

## 手順

1. 5 エージェントが worktree で実装・テスト・commit（push しない）。
2. 本体が D1 → D2 → D3 → D4 → D5 の順に merge。
3. workspace tests / clippy / fmt / WSL full CI。
