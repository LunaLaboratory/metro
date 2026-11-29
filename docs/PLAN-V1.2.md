# metro v1.2 計画（lines complete）

`docs/LINES.md` の設計と実装の差を埋める。対象は branchline / sideline の
「壊れない・履歴が残る・検証できる」に関わる 6 項目。実施済み（2026-11-30）。format freeze の対象外
（新形式は追加しない。既存 object / tree / pack を再利用する）。

## 1. 現状の差（2026-11-30 監査）

| # | 差 | 影響 |
|---|---|---|
| 1 | `sideline add` は history を分割せず「sideline init」1 commit を作る | sideline に分けた瞬間に履歴が消える |
| 2 | `sideline add` は中央 pack を書かない（merge 時のみ） | merge 前に backup が無く、remove できない |
| 3 | `fsck` は Mount / sideline pack を検証しない | 壊れた sideline を検出できない |
| 4 | `line end` / `close` が branchline を考慮しない | checkout と registry が残り、以後の操作が壊れる |
| 5 | `gc --sidelines` が無い | sideline の object store が無限に増える |
| 6 | `sideline import` が無い | fork sideline を別 repo で統合できない |

## 2. 作業パッケージ（3 本）

| ID | 内容 | 主なファイル | ブランチ |
|---|---|---|---|
| F | sideline add の履歴分割 + add 時 pack | `crates/metro-core/src/repository.rs`, `sideline.rs`, tests | `improve/sideline-history` |
| G | fsck の mount 検証 + `gc --sidelines` | `crates/metro-core/src/fsck.rs`, `repository.rs`, `crates/metro-cli/src/main.rs`, tests | `improve/fsck-gc-sidelines` |
| H | branchline 対応の `line end` / `close` + `sideline import` | `crates/metro-core/src/repository.rs`, `crates/metro-cli/src/main.rs`, tests | `improve/line-lifecycle` |

worktree: `E:\metro-wt-sideline` / `E:\metro-wt-fsck` / `E:\metro-wt-line`。

## 3. 受入条件

### F（履歴分割 + pack）
- `metro line sideline add <path>` は、`<path>` の履歴を新しい nested repo に移す。
  - 現在の line の HEAD から到達可能な commit を古い順に走査し、`<path>` の tree が
    変わった commit だけを nested repo の commit として再生する。
  - tree / blob は object id を保ったまま nested store にコピーする（content-addressed）。
  - commit の message / author / committer / 時刻は元の commit を引き継ぐ。
  - nested の HEAD は元の HEAD 時点の `<path>` と一致する。
  - 分割できない場合（path が一度も commit されていない等）は、従来どおり
    snapshot 1 commit にフォールバックし、その旨を stderr に出す。
- add の最後に中央 pack（`.metro/sidelines/<id>/objects`）を書く。
- 既存テスト（sideline_gets_an_independent_repository 等）を壊さない。
- 新テスト: 3 commit の履歴を持つディレクトリを sideline 化し、
  nested の `log` が 3 件、HEAD の tree が元と一致する。

### G（fsck + gc --sidelines）
- `fsck`（および `fsck --all-lines`）が各 Mount について検証する:
  - mount 先 path が worktree に存在し、`.metro_sideline` を持つ
  - sideline の HEAD が mount head と一致する
  - 中央 pack に mount head から到達可能な object が揃っている
  - 不整合は error（exit 3）として報告する
- `gc --sidelines` を追加: 各 sideline の store で到達不能 object を削除する。
  `--dry-run` / `--json` に対応。他モードと同時指定は usage エラー。
- 新テスト: mount head を書き換えて fsck が失敗する / pack を欠損させて fsck が失敗する /
  sideline に unreachable を作って `gc --sidelines --dry-run` が報告する。

### H（line lifecycle + import）
- `line end <branchline-line>` と `line close` が branchline を安全に扱う:
  - checkout を削除または trash へ移動し、`.metro_branchline` を残さない
  - `branchlines.jsonc` / fork sideline の登録を更新する
  - 未 merge の fork sideline があれば警告し、`--force` なしでは中止する
- `line sideline import <path> <pack-dir>`（または `--from <repo>`）を追加:
  - 指定した sideline pack（`.metro/sidelines/<id>/objects`）から object を読み、
    現在の repo に sideline として登録する。mount は作らない（`merge` で行う）。
  - id / head / generation を検証し、既に同名 path があれば拒否する。
- 新テスト: end で checkout が消える / import した sideline を merge できる。

## 4. 手順

1. 各エージェントは worktree で実装し、対象テスト + clippy を通して commit（push しない）。
2. 本体が F → G → H の順に merge し、conflict を解消。
3. `cargo test --workspace` / clippy / fmt / WSL full CI を実行。
4. 1.2.0 としてリリース（ビルド・公開・RPi smoke）は別ターン。

## 5. ゲート

- 既存の `line` / `sideline` / `fsck` / `gc` の挙動を壊さない
- V4 write boundary: core の新規書き込みは `metro-vrw` 経由（`write_internal_file` 等）
- `gc` の既定（report-only）と `--prune-now` の契約を維持
- 追加テストがパッケージごとに 1 本以上

## 6. その後（v1.3 以降）

- `merge --continue`、`diff --stat` / `--name-only`、`status --porcelain`
- `backup` / `restore`、`doctor`
- branchline `copy` / `adopt`、`sideline` の rename / status / log
- `gc --sidelines` の夜間実行とレポート
