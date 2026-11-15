# package / addon 仕様（草案 v0.1、D23 決議待ち）

- 状態: **提案（承認待ち）**
- 日付: 2026-11-16
- 関連: `DECISIONS.md` D23 / `V0.2.5-SIGNING.md` / `REMOTE.md`

---

## 1. 目的と非目的

- 目的: 外部の配布物（テンプレート、ツール、拡張）を metro に導入するための
  形式・権限・互換性・信頼・ライフサイクルを定義する。
- 非目的: 任意コードの完全なサンドボックス。OS 権限を超える隔離は主張しない。
  初期実装は「明示的に信頼したコードだけを実行する」モデルにする。

## 2. package と addon の分離

| 概念 | 定義 |
|---|---|
| **package** | 配布・依存解決・バージョン管理の単位。内容はデータ / テンプレート / ライブラリ / 実行ファイル。実行権限は持たない |
| **addon** | package のうち `[addon]` を持つもの。metro の子プロセスとして明示実行され、権限を宣言する |

- package は必ずしも実行可能ではない。addon は package の一種であり、追加の制約を受ける。
- 将来のテンプレート・フック・外部ツール・ライブラリは package として配布し、
  実行が必要なものだけ addon とする。

## 3. 配布形式

### 3.1 アーカイブ

- 拡張子 `.mpkg`。中身は **決定的な tar**（ustar、エントリ名でソート、mtime 0、所有者 0）。
- 圧縮は初期実装では行わない（zstd は後で追加可能）。
- 末尾に署名フッターを置く:

```text
[tar bytes]
sig_alg: u8      # 1 = Ed25519（0 は不可）
sig_len: u16
signature: [u8; sig_len]   # 64
```

- 署名対象は **tar bytes の BLAKE3 digest**（`metro-sign` の domain prefix を使う:
  `b"metro-package-v1\0" || digest`）。
- 展開前に tar を安全に検査する:
  - 絶対パス・`..`・シンボリックリンク・デバイス・ハードリンクを拒否
  - `.metro/` への書込を拒否
  - 合計サイズ・エントリ数の上限（実装時に決定、案: 256 MiB / 10,000）
  - 重複パスを拒否

### 3.2 manifest

package ルートの `metro.toml`。

```toml
manifest = 1

[package]
name = "metro-fmt"          # [a-z0-9][a-z0-9._-]*、64 文字以内
version = "1.2.3"           # semver
description = "formatter"
authors = ["alice <alice@example.com>"]
license = "MIT"

[package.compat]
metro = ">=0.3.0,<1.0.0"

[package.dependencies]
# name = "semver requirement"（初期実装では解決のみ。自動 install はしない）

# addon の場合だけ存在する
[addon]
api = 1
runtime = "exec"
permissions = ["repo.read", "worktree.read"]
[addon.entry]
"linux-x86_64" = "bin/metro-fmt"
"windows-x86_64" = "bin/metro-fmt.exe"
```

- `manifest` は manifest 形式の版。未知の版は明示的に拒否する。
- package の同一性は `name` + `version` + archive digest で扱う。registry は name ごとに
  1 バージョンだけを有効にする（update は置換）。
- `[addon]` が無ければ data package。`addon run` の対象外。

## 4. 実行モデル（推奨: 外部プロセス）

- addon は **metro の子プロセス**として起動する。組み込みランタイム / 動的リンクは行わない。
- 起動時の環境:
  - 作業ディレクトリ: 一時ディレクトリ（worktree / `.metro` ではない）
  - 環境変数: 最小限（`PATH` は渡さない。必要なら addon が宣言した絶対パス）
  - stdin/stdout: 行区切り JSON の RPC のみ。stderr はログへ
  - タイムアウト・最大メモリは実装時に設定（案: 60 s / 256 MiB、強制は OS に依存）
- **metro が唯一の writer**。addon は object store / ref / lock / config を直接触らない。
- ただし子プロセスはユーザー権限で動くため、OS レベルではファイルシステムに触れ得る。
  これは「API 権限」であり「完全なサンドボックス」ではないことを明記する。
  厳密な隔離が必要になったら container / namespace / job object を別途導入する。

### 4.1 API（初期版は読み取りのみ）

RPC は 1 行 1 JSON:

```json
{"id":1,"method":"repo.head","params":{}}
{"id":1,"result":{"head":"b3:...","line":"central"}}
```

| 権限 | 許可される method |
|---|---|
| `repo.read` | `repo.head`, `repo.log`, `repo.show`, `repo.status`, `repo.diff` |
| `worktree.read` | `worktree.read`（view 内のファイルのみ） |
| `repo.write`（初期版は不許可） | 将来: `repo.commit` 等を metro 側で検証・lock・audit して実行 |
| `net`（初期版は不許可） | 将来 |

- 権限は **default deny**。未知の権限名は manifest の検証エラー。
- 初期版では書き込み API・ネットワーク・プロセス起動権限を提供しない。
- method は addon API 版（`addon.api = 1`）で固定。未知 method はエラー。

## 5. 互換性

| 版 | 管理 |
|---|---|
| manifest 形式 | `manifest = 1`。未知は拒否 |
| addon API | `addon.api = 1`。metro は対応 API 版を 1 つだけ持つ（複数併存はしない） |
| metro 本体 | `package.compat.metro` の semver range。範囲外は install 時に拒否 |
| package format | `.mpkg` version（フッターの前）を将来追加。v1 は tar + 署名 |

- 互換性の判定は **install 時**と **addon run 時**の両方で行う。
- dependency は初期実装では「存在と版の検査」のみ。自動解決・自動 install はしない。
  未解決依存があれば install を拒否する（`--allow-missing-deps` は設けない）。

## 6. 信頼・署名

- すべての `.mpkg` は署名必須。署名鍵は `metro key` と同じ Ed25519 / key-id を使う。
- **信頼は自動化しない**。`pkg install` は署名と digest を検証するが、
  未知の鍵なら「信頼されていない」として拒否する。ユーザーが `key trust` した鍵のみ許可。
- registry に記録する: name / version / digest / signer key-id / source（URL or path）/
  install 日時 / enabled。
- 失効した鍵で署名された package は install 時に拒否。install 済みでも `pkg verify` が失敗し、
  addon の実行を拒否する。
- 将来: package registry の URL を remote と同様に扱う（D12 の transport を再利用）。

## 7. ライフサイクル

```text
metro pkg install <file|url> [--json]
metro pkg list
metro pkg show <name>
metro pkg verify <name|file>
metro pkg remove <name>
metro addon list
metro addon run <name> [-- <args>...]
```

- install:
  1. archive の形式・パス安全性・署名・compat・依存を検証
  2. `.metro/packages/<name>/<version>/` に展開（temp → rename）
  3. registry `.metro/packages/installed.toml` を atomic 更新
  4. audit `pkg.install`
- update は sama name の別 version を install して registry を置換（旧版は rename で退避後に削除）。
- remove は registry から外し、ディレクトリを削除。repo の object / ref には触れない。
- addon run は compat / 信頼 / 権限を再検証し、子プロセスを起動して RPC を中継する。
- enable / disable は初期実装では「addon run の可否」だけ。自動フックは無い。
- フック（pre-commit 等）は v0.3 では実装しない。必要になった時点で別決議。

## 8. セキュリティ上の非保証

- OS 権限を超える隔離は行わない。信頼した addon はユーザー権限で動く。
- したがって初期版の addon は「信頼できる配布物」だけを対象とする。
- 悪意ある package の自動実行は行わない（install は展開のみ、run は明示操作）。
- repo の完全性は metro 側の API 境界・lock・audit で守る。addon に store を直接渡さない。

## 9. 実装順（承認後）

| 段階 | 内容 |
|---|---|
| P1 | manifest の解析・検証、`.mpkg` の読み書き・安全な展開 |
| P2 | 署名・digest・信頼の検証、`pkg install/list/show/verify/remove` |
| P3 | addon RPC（read-only API）、`addon run`、権限検査 |
| P4 | 障害試験（破損 archive、パストラバーサル、署名改ざん、compat 違反） |
| P5 | 仕様の再評価（書き込み API / hooks / registry） |

## 10. 承認が必要な決定（D23 候補）

| # | 論点 | 推奨 |
|---|---|---|
| D23-1 | 実行モデル | **外部プロセス + stdio JSON RPC**（組み込みランタイムはしない） |
| D23-2 | 初期権限 | **read-only**（`repo.read` / `worktree.read`）。write / net は不許可 |
| D23-3 | 配布形式 | **`.mpkg`（決定的 tar + Ed25519 署名）**、圧縮なし |
| D23-4 | 信頼 | **署名必須・信頼は手動**（`key trust`）。未知鍵は install 拒否 |
| D23-5 | フック | **初期実装では自動フックなし**、`addon run` のみ |
| D23-6 | package と addon | **分離**（addon は `[addon]` を持つ package） |
| D23-7 | 依存 | **検査のみ、自動解決・install なし**。未解決は拒否 |
