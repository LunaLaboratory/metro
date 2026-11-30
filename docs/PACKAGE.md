# package / addon 仕様（D23 決定済み）

- 状態: **決定済み。P1（manifest / `.maps`）・P2（検証・install registry）・P3（addon RPC / `addon run`）・A1（manifest=2 / capability / grant）・A2（repo.apply / rollback）・A3（repo.commit official / line pin）は実装済み。P4 の cache / index / reflash 配線も実装済み（HTTP fetch は `--fetch` の opt-in）。daemon・自動実行・書き込み API は D25 により v0.4 へ延期。D30–D33（unsafe / official native / capability / `metro-vrw`）は実装済み、D31 は再承認待ち**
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

- 拡張子 `.maps`。中身は **決定的な tar** + 署名フッター。
  - data package: `[addon]` を持たない `.maps`
  - addon: `[addon]` を持つ `.maps`
- `.maps` 以外の拡張子は受理しない。
  - official native profile は `.maps` の manifest と official key で表現する（D31）。
    `.nmaps` 拡張子は採用しない。
- 圧縮は初期実装では行わない（zstd は後で追加可能）。
- tar は metro 独自の canonical writer / reader（`crates/metro-package/src/tar.rs`）で扱う。
  OS の tar 実装には依存しない。

#### canonical tar

| 項目 | 規則 |
|---|---|
| 形式 | POSIX ustar のみ。PAX / GNU 拡張は生成せず、受理もしない |
| エントリ | 通常ファイル（typeflag `'0'`）のみ。ディレクトリはパスから暗黙に作る |
| 拒否する typeflag | ディレクトリ `'5'`、hardlink `'1'`、symlink `'2'`、device `'3'/'4'`、FIFO `'6'`、PAX `'x'/'g'`、GNU long name `'L'/'K'` |
| パス | UTF-8、`/` 区切り、相対。空・`.`・`..`・`\`・`:`・制御文字・NUL・末尾 `/` を拒否。Windows 予約名（`con` / `nul` / `com1` 等）と末尾 `.` / 空白も拒否 |
| パス長 | 1 パス 255 バイト以内。ustar の `name <= 100` / `prefix <= 155` に **最後に現れる `/`** で分割する（この分割だけが canonical） |
| 順序 | パスのバイト昇順。重複は拒否。正規化後に衝突するパスも拒否 |
| mode | 常に `0644`（`0000644\0`） |
| uid / gid | 常に `0`（`0000000\0`） |
| uname / gname | 空（全 NUL） |
| mtime | 常に `0`（`00000000000\0`） |
| size | 11 桁の八進 + NUL |
| checksum | 6 桁の八進 + NUL + 空白。計算時は checksum 欄を 8 個の空白として扱う |
| linkname / devmajor / devminor | 空（全 NUL） |
| magic / version | `ustar\0` / `00` |
| padding | 本文を 512 バイト境界まで NUL で埋める。非 NUL の padding は拒否 |
| 終端 | ゼロブロック 2 個。その後ろにデータを置かない（tar の後にフッターだけ） |

- reader は各ヘッダを解析後に canonical writer で再生成し、512 バイト全体を
  byte-for-byte 比較する。したがって数値表記の揺れ・別の prefix 分割・余分な
  フィールドなど、writer が生成しない表現はすべて非 canonical として拒否する。

#### リソース制限

manifest の申告値ではなく、**実際に読んだ tar エントリ**に対して適用する。
すべて `checked_add` / `try_from` で整数 overflow を検査する。

| 対象 | 上限 |
|---|---|
| エントリ数（manifest を含む） | 10,000 |
| 単一ファイル（展開後） | 64 MiB |
| 合計（展開後、manifest を含む） | 256 MiB |
| パス長 | 255 バイト |
| manifest | 1 MiB |
| `.maps` 全体（tar + footer） | 512 MiB |

#### 署名フッター

- 末尾に署名フッターを置く:

```text
[tar bytes]
footer_version: u8   # 1
sig_alg: u8          # 1 = Ed25519
key_id: [u8; 8]      # BLAKE3(public) の先頭 8 バイト
sig_len: u16         # ビッグエンディアン。Ed25519 は 64 固定
signature: [u8; sig_len]   # 64
```

- フッターは常に 76 バイト。`footer_version` / `sig_alg` / `sig_len` が既知の値でなければ
  展開前に拒否する。署名バイト列の検証は P2（`PackageVerifier`）の責務で、P1 の
  reader は構造・長さ・境界だけを検査する。

- 署名対象は `b"metro-package-v1\0" || footer_version || sig_alg || key_id || BLAKE3(tar)`。
  footer のメタデータも署名に含める（alg・鍵 ID のすり替えを防ぐ）。P1 はこの並びを
  `signing_message()` として公開し、P2 の署名・検証が仕様からずれないようにする。
- key_id は既存の `key trust` / `key revoke` の key-id と同一。信頼判定は鍵ストアを使う。
- 展開前に tar を安全に検査する。**署名検証と検査が終わるまで、内容を実行・展開しない**:

| 検査 | 規則 |
|---|---|
| 絶対パス / `..` | 拒否 |
| 重複エントリ | 拒否 |
| 空・`.`・NUL・不正 UTF-8 のパス | 拒否 |
| symlink / hardlink / デバイス / FIFO 等 | **初期版はすべて拒否**（通常ファイルとディレクトリのみ） |
| `.metro/` への書込 | 拒否 |
| エントリ数 / 合計サイズ | 上限（案: 10,000 entries / 256 MiB 展開後） |
| manifest | 重複キー拒否、未知の必須フィールド拒否、`manifest` 版の未知は拒否 |
| 展開先 | 専用の一時ディレクトリ。成功後にのみ `.metro/packages/` へ rename |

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
metro = ">=0.3.0,<2.0.0"

[package.dependencies]
# name = "semver requirement"（初期実装では解決のみ。自動 install はしない）

# addon の場合だけ存在する
[addon]
api = 1
runtime = "exec"            # "exec" | "node"
permissions = ["repo.read", "worktree.read"]
[addon.entry]
"linux-x86_64" = "bin/metro-fmt"
"windows-x86_64" = "bin/metro-fmt.exe"
# runtime = "node" の場合は JS の入口を置く（例: "any" = "dist/index.js"）
```

- `manifest = 2` / `addon.api = 2` では `permissions` を使わず、
  `[addon.capabilities] allow = [...]` を使う。詳細は `docs/ADDON-V2.md`。
- `api = 1` は read-only のまま凍結する。

- `runtime = "exec"`: entry を直接起動する。tar の mode は 0644 のため、run 時に
  Unix では実行ビットを付ける。
- `runtime = "node"`: Metro が `node`（または `METRO_NODE` の絶対パス）で entry を起動する。
  `PATH` は addon に渡さない。Node が見つからなければ run を拒否する。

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

### 4.1 API（既定は読み取りのみ、api=2 で capability）

RPC は 1 行 1 JSON:

```json
{"id":1,"method":"repo.head","params":{}}
{"id":1,"result":{"head":"b3:...","line":"central"}}
```

| 権限 / capability | 許可される method |
|---|---|
| `repo.read` | `repo.head`, `repo.log`, `repo.show`, `repo.status`, `repo.diff`, `repo.tags`, `repo.lines` |
| `worktree.read` | `worktree.read`（view 内のファイルのみ） |
| `worktree.write`（api=2） | staging + `repo.apply` の worktree 変更 |
| `repo.stage`（api=2） | index 更新 |
| `repo.commit`（api=2、初期は official-only） | current line への commit |
| `repo.ref` / `repo.gc` / `device` | 禁止 |
| `net` | 後日 |

- 権限は **default deny**。未知の権限名は manifest の検証エラー。
- `manifest = 1` / `api = 1` は read-only のまま凍結する。write は
  `manifest = 2` / `api = 2` の capability でのみ許可する。
- `api = 2` では `permissions` を使わず、`[addon.capabilities]` を正とする。
  併記は manifest 検証エラー。
- write は host-mediated API のみ。addon は `.metro` の store / ref / lock / config を直接触れない。
- grant は repo-local、package digest / version / repo / device 単位、明示同意。
- method は addon API 版で固定。未知 method はエラー。
- 各 method の params / result / ページング / サイズ制限は `docs/METRO-API.md` を正とする。
- write API の詳細は `docs/VRW.md` §7 を正とする。
- 通信形式・ライフサイクル・timeout は `docs/TIMETABLE.md` を正とする。

### 4.2 RPC の制約

| 項目 | 仕様 |
|---|---|
| stdin | metro → addon の RPC（1 行 1 JSON） |
| stdout | **RPC 応答専用**。ログ・進捗は出さない |
| stderr | addon の診断ログ（metro が記録） |
| メッセージ上限 | 1 行 1 MiB（応答・要求とも）。超過は protocol error |
| 不正 JSON / 未知 id / 不正な応答形 | protocol error として addon を終了 |
| timeout | リクエスト単位（案: 30 s）。超過は終了 |
| 終了コード | 0 以外は失敗。stdout の残りは破棄 |
| 再起動 | 初期版では自動再起動しない |
| 作業ディレクトリ | 専用の空ディレクトリ（worktree / `.metro` ではない） |
| 環境変数 | 最小限のみ。`PATH` は継承しない |
| 継承 fd | stdin / stdout / stderr 以外は閉じる（実装で best effort） |
| 並列 | 初期版は 1 addon 1 プロセス、リクエストは直列 |

### 4.3 読み取り境界

- `repo.read` は **RPC で公開したメタデータだけ**を返す:
  `repo.head` / `repo.log` / `repo.show` / `repo.status` / `repo.diff` / `repo.tags` / `repo.lines`。
  commit / tree / blob / tag / line の情報は API の応答としてのみ渡す。
- `worktree.read` は **現在の view 内の通常ファイル**だけ。パスは正規化し、
  symlink・reparse point・`.metro` 配下を拒否する。
- `.metro` 内部ファイル、秘密鍵、`keys/trusted.toml`、audit、lock、object store の生ファイルは
  **直接公開しない**。`repo.read` は `.metro` の読み取り許可ではない。
- 応答サイズにも上限を設ける（案: 8 MiB / response）。

## 5. 互換性

| 版 | 管理 |
|---|---|
| manifest 形式 | `manifest = 1`（read-only）/ `manifest = 2`（capability）。未知は拒否 |
| addon API | `addon.api = 1`（read-only、凍結）/ `api = 2`（capability、D32） |
| RPC | Timetable v0.1（共通）/ MetroAPI v1（read-only）/ MetroAPI v2（write） |
| metro 本体 | `package.compat.metro` の semver range。範囲外は install 時に拒否 |
| package format | `.maps` version（フッターの前）を将来追加。v1 は tar + 署名 |

- 互換性の判定は **install 時**と **addon run 時**の両方で行う。
- semver は標準規則（prerelease は release より前、build metadata は比較で無視）。
  `0.x` の範囲解釈は semver の caret 規則に従う。
- dependency は初期実装では「存在・版範囲・署名者の信頼」の検査のみ。自動解決・自動 install はしない。
  未解決・版不一致・信頼できない依存があれば install と run を拒否する。
- 依存グラフの**循環を拒否**する。自己依存も拒否。
- addon API の互換性: **api = 1 は v0.3 で凍結**。method の追加・変更・削除は api 版を上げる。
  metro は同時に 1 つの API 版だけを実装し、未知の api は run 時に拒否する。

## 6. 信頼・署名

- すべての `.maps` は署名必須。署名鍵は `metro key` と同じ Ed25519 / key-id を使う。
- **信頼は自動化しない**。`addon install` は署名と digest を検証するが、
  未知の鍵なら「信頼されていない」として拒否する。ユーザーが `key trust` した鍵のみ許可。
- registry に記録する: name / version / digest / signer key-id / source（URL or path）/
  install 日時 / enabled。
- 失効した鍵で署名された package は install 時に拒否。install 済みでも `addon verify` が失敗し、
  addon の実行を拒否する。
- 将来: package registry の URL を remote と同様に扱う（D12 の transport を再利用）。

## 7. ライフサイクル

```text
metro addon build <dir> --key <id> --out <file>
metro addon install <file> [--update] [--force]
metro addon list [--all]
metro addon show <name>
metro addon verify <name|file>
metro addon remove <name|file> [--force]
metro addon run <name> [-- <args>...]
metro addon cache list | load <file> | unload <name[@version]|digest> | prune [--max-mib N] | clear
metro addon cache reflash <name[@version|@latest]>
```

- package と addon は同じ `.maps` 形式で扱う。`[addon]` の有無だけが実行可否を分ける。
- `.maps` を唯一の package 形式とする。`pkg` コマンドは提供しない。
- `addon build` は package source ディレクトリ（`metro.toml` + ファイル）から canonical tar を作り、
  指定鍵で署名して `.maps` を書き出すローカル補助コマンド。install / trust は行わない。
  P2 の `PackageWriter` と `signing_message()` をそのまま使う。

- install:
  1. archive の形式・パス安全性・署名・compat・依存を検証
  2. `.metro/packages/<name>/<version>/` に展開（temp → rename）
  3. registry `.metro/packages/installed.toml` を atomic 更新
  4. D32 の capability を要求する場合は grant を取得（明示同意）
  5. audit `addon.install`
- update は same name の別 version を install して registry を置換（旧版は rename で退避後に削除）。
  capability が増えた場合は再同意する。
- remove は registry から外し、ディレクトリを削除。repo の object / ref には触れない。
  grant store は削除しない（grant は別管理で、残っていても再 install / run 時に再検証される）。
- addon run は compat / 信頼 / 権限 / grant を再検証し、子プロセスを起動して RPC を中継する。
  write は D32 の staging + `repo.apply` のみ（`docs/VRW.md` §7）。
- enable / disable は初期実装では「addon run の可否」だけ。自動フックは無い。
- フック（pre-commit 等）は v0.3 では実装しない。必要になった時点で別決議。
- daemon / addon 自動実行 / install 時の自動実行許可は **v0.4 まで実装しない**（D25）。
  v0.3 の実行は明示的な `addon run` のみ。
- install 済み package の registry は **project-local**（`.metro/packages`）を維持する（D26）。
  device 側は artifact cache のみを共有し、device-scope registry は作らない。

## 8. セキュリティ上の非保証

- OS 権限を超える隔離は行わない。信頼した addon はユーザー権限で動く。
- D32 の capability は API 契約・監査・整合性のためのものであり、OS sandbox ではない。
  悪意ある addon の直接 FS 書き込みは、sandbox（D34 候補）なしでは防げない。
- したがって初期版の addon は「信頼できる配布物」だけを対象とする。
- 悪意ある package の自動実行は行わない（install は展開のみ、run は明示操作）。
- repo の完全性は metro 側の API 境界・lock・audit で守る。addon に store を直接渡さない。

## 9. 実装順（承認後）

| 段階 | 内容 |
|---|---|
| P1 | manifest の解析・検証、`.maps` の読み書き・安全な展開（`crates/metro-package`、**実装済み**） |
| P2 | 署名・digest・信頼の検証、`addon build/install/list/show/verify/remove`（`metro-core::package`、**実装済み**） |
| P3 | addon RPC（read-only API）、`addon run`、権限検査（`metro-core::addon` / `addon_api` / `addon_cache`、**実装済み**） |
| P4 | 障害試験（破損 archive、パストラバーサル、署名改ざん、compat 違反） |
| P5 | 仕様の再評価（書き込み API / hooks / registry） |

### P1 の API 境界

- `PackageWriter` / `PackageReader` / `Manifest::parse`（`PackageError`）: P1。
- `PackageVerifier` / `PackageRegistry` / trust: P2。P1 の writer は呼び出し側が用意した
  `SignatureBlock` を受け取るだけで、署名済み・信頼済みとは主張しない。
- `AddonRuntime` / `RpcSession` / 権限強制: P3。P1 の展開結果をそのまま実行しない。
- `Package::extract` は新規または空のディレクトリにだけ書き込む。install 側は
  一時ディレクトリに展開し、P2 の検証後に rename で採用する。
- tar の mode は `0644` 固定なので、addon entry の実行ビットは P3 の install / run 時に
  付与する（パッケージ形式には実行ビットを持たせない）。

## 10. 承認が必要な決定（D23 候補）

| # | 論点 | 推奨 |
|---|---|---|
| D23-1 | 実行モデル | **外部プロセス + stdio JSON RPC**（組み込みランタイムはしない） |
| D23-2 | 初期権限 | **read-only**（`repo.read` / `worktree.read`）。write / net は不許可 |
| D23-3 | 配布形式 | **`.maps`（決定的 tar + Ed25519 署名）**、圧縮なし |
| D23-4 | 信頼 | **署名必須・信頼は手動**（`key trust`）。未知鍵は install 拒否 |
| D23-5 | フック | **初期実装では自動フックなし**、`addon run` のみ |
| D23-6 | package と addon | **分離**（addon は `[addon]` を持つ package） |
| D23-7 | 依存 | **検査のみ、自動解決・install なし**。未解決・循環は拒否 |
| D23-8 | アーカイブ検証 | 署名・パス安全性・重複・symlink/特殊ファイル拒否・上限を展開前に検査（§3.1） |
| D23-9 | RPC 制約 | 1 行 1 MiB、stdout は応答専用、timeout、再起動なし（§4.2） |
| D23-10 | 読み取り境界 | RPC で公開したデータのみ。`.metro` 内部・鍵・audit・store は直接公開しない（§4.3） |

## 11. P2: 検証・install registry・原子性

P2 は暗号検証だけでなく、**検証済みパッケージを安全に公開し、registry と
ファイルシステムの状態を一致させ続ける**処理を担当する。`PackageVerifier` と
`PackageRegistry` は分離し、install の原子性とクラッシュ回復を独立した受入条件とする。

### 11.1 検証順序と判定

検証は次の順序に固定する。

1. archive サイズと footer 構造（P1 `PackageReader`）
2. tar 部分の BLAKE3 digest
3. `signing_message()` の生成
4. footer の `key_id` に対応する公開鍵の取得
5. trust store の `trusted` / `revoked` の確認
6. Ed25519 署名検証
7. manifest と `compat.metro` の検証
8. 依存関係（存在・版・署名者・循環）と install 可否

判定は次の独立した事実に分ける。署名が数学的に正しくても、unknown key や
revoked key なら install を拒否する。

| 判定 | 意味 |
|---|---|
| Digest valid | tar の内容が署名対象と一致 |
| Signature valid | 対応する秘密鍵で署名されている |
| Key trusted | 現在の trust store で信頼されている |
| Key not revoked | 失効していない |
| Compatible | metro / addon API と互換性がある |
| Dependencies ok | 依存が存在し、版・署名者・循環に問題がない |

- `key_id` は footer の 8 バイトを 16 桁 hex にしたもの。`KeyStore::public_key` は
  公開鍵から再計算した key id とファイル名の一致を要求する。
- 署名対象は `signing_message(digest, footer)`（P1 で固定）。`key_id` の差し替え、
  `alg` の差し替え、tar の改変はすべて署名検証で失敗する。
- 失効・削除された鍵で署名されたインストール済みパッケージは自動削除しない。
  `addon verify` が不整合を報告し、実行可否（P3）は別途 trust を確認する。

### 11.2 registry とディレクトリ

```text
.metro/packages/installed.toml       # registry（atomic write）
.metro/packages/<name>/<version>/    # 展開済みパッケージ
.metro/packages/.staging/            # 展開・rollback 用（registry から参照しない）
.metro/locks/packages.lock           # install / remove / verify の排他
```

registry は `version = 1` とし、name ごとに 1 エントリを持つ。

```toml
version = 1

[packages.demo]
version = "1.2.3"
digest = "<BLAKE3(tar) hex>"
key_id = "<16 hex>"
signature = "<128 hex>"
owner = "alice"
source = "<install 元のパス>"
installed_ns = 123456789
enabled = true

[packages.demo.dependencies]
base = "^1.0"
```

- パスは registry の文字列から直接組み立てない。name は `validate_name`、version は
  semver を再検証し、`.metro/packages/<name>/<version>` だけを使用する。
  `..`・絶対パス・区切り文字を含む registry は読み込み時に拒否する。
- registry に存在しないディレクトリ（staging、未登録の最終ディレクトリ）は
  **インストール済みとして扱わない**。`addon list --all` / `addon verify <name>` は registry のみを見る。
- registry の更新は `atomic_write`。ディレクトリ公開と registry 更新は別操作なので、
  中断状態を次回の install / remove が回復する。

### 11.3 install の原子性

```text
read archive (size limit)
    → verify digest / signature / trust / compat
    → check dependencies and cycles
    → extract to .metro/packages/.staging/<unique>
    → rebuild canonical tar from the staging tree and compare digest
    → publish (rename) to .metro/packages/<name>/<version>
    → atomically update registry
    → remove rollback / old version
```

- 最終ディレクトリを展開先にしない。registry に載るまで install 済みではない。
- 既存の同一 name は次で扱う。
  - 同一 version・同一 digest: 冪等に `AlreadyInstalled`（変更なし）。
  - 同一 version・異なる digest、または別 version: `--update`（または `--force`）が
    なければ拒否。置換は旧ディレクトリを `.staging/rollback` に rename してから行う。
  - registry に無い最終ディレクトリ: 未完了 install とみなし、`--force` でのみ置換。
- 置換の順序は `final → rollback`、`staging → final`、registry 更新、rollback 削除。
  各段階の中断は次回の recover で修復する。
  - `final` が無く rollback がある: rollback を final に戻す。
  - `final` があり rollback がある: final が registry の digest と一致すれば rollback を
    削除、一致しなければ rollback を復元する。
- 既存 install のファイルは置換成功まで変更しない。失敗時に半端な状態を
  install 済みとして公開しない。

### 11.4 コマンドと依存関係

| コマンド | 責務 |
|---|---|
| `addon build <dir> --key <id> --out <file>` | package source から canonical tar + 署名を生成（install しない） |
| `addon install <file> [--update] [--force]` | 検証・依存確認・staging 展開・公開・registry 更新 |
| `addon list [--all]` | registry の一覧。既定は addon、`--all` は data も含む |
| `addon show <name>` | manifest、署名者、依存、インストール状態の表示 |
| `addon verify <name\|file>` | archive またはインストール済み内容の整合性検証 |
| `addon remove <name> [--force]` | 依存されていなければ registry 解除と領域削除 |
| `addon run <name>` | install 済みまたは cache の addon を実行 |
| `addon cache ...` | content-addressed cache の load / list / unload / prune / clear |

- 依存は「存在・semver 範囲・依存先の署名鍵の trust/revoke・循環」を install 時と
  `addon verify` の両方で検査する。自動解決・自動 install はしない。
- install 元は **ローカルファイルのみ**。HTTP(S) URL を直接 install することはできない
  （URL からの取得は `addon cache reflash --fetch` に限る）。`file://` も未対応。
- `addon install <url>` という構文は存在しない。archive を取得したい場合は
  `addon cache reflash --fetch` で cache に入れてから `addon run` するか、
  archive をローカルに保存して `addon install <file>` する。
- 依存されているパッケージの remove は拒否する。`--force` は依存を壊すことを明示する。
- `addon verify <name>` は registry の digest と、インストール済みツリーから再構築した
  canonical tar の digest を比較する。ファイルの追加・削除・改変を検出する。
  署名は registry に保存した key_id / signature と再構築 digest で再検証する。
- `addon verify <file>` は配布 archive を検証する。`<name>` と `<file>` は、
  実在するファイルなら archive、それ以外はインストール済み name として扱う。

### 11.5 P2 の受入テスト

- 正しい署名 / unknown key / revoked key / 署名改変 / tar 改変
- `key_id` 差し替え / `alg` 差し替え / 同一 key id で異なる公開鍵
- 依存先の不足・版不一致・署名者不一致・循環
- install 中の SIGKILL 相当の中断と再実行（staging / rollback / registry 更新）
- registry 更新前後の中断と再実行
- 同時 install / remove の直列化
- インストール済みファイルの改変検出
- registry の name / version を利用したパス逸脱の拒否

### 11.6 reflash と device index cache

> **2026-11-22 追記:** addon archive の URL は
> `https://nekomakura.space/metro/v1/addon/<name>/<name>_<tag>.maps` に変更した。
> 以下の `<file>` は新 URL の**ファイル名部分**を指す。index の場所
> （`/v1/addon/index`、`/v1/addon/<name>/index`）は変わらない。
> metro 本体は `/v1/package/<tag>.exe` / `/v1/package/<tag>` で配布し、
> index は `/v1/package/index` に置く。詳細は `docs/OFFICIAL-SITE.md` §10。

reflash は「device の公式 index cache を読み、archive を取得し、検証して cache に置く」
処理として実装済み。取得は既定で cache-only で、`--fetch` を付けたときだけ HTTP を使う。

```text
<device cache>/index.json                  # global index
<device cache>/addons/<name>/index.json    # per-addon index
```

- device cache の位置は OS ごとに決める。Windows は `%LOCALAPPDATA%\metro\cache\official`、
  Linux は `$XDG_CACHE_HOME/metro/official`（未設定なら `~/.cache/metro/official`）。
- `addon cache reflash <name[@version|@latest]>` は per-addon index を読み、
  `@latest` / 版省略では global index の `latest` を優先する。
- archive URL は `https://nekomakura.space/metro/v1/addon/<name>/<file>`。URL は
  `authorize_url` を通し、公式 host 以外を暗黙に取得しない（Official は
  `nekomakura.space` の `/metro` 配下のみ。旧 `metro.nekomakura.space` も可）。
- 取得した bytes は index の `blake3:` checksum と照合する。その後は通常の
  `addon cache load` と同じく署名・trust・digest・compat を検証して cache に入れる。
- 既定は cache-only で、`DisabledFetcher` が失敗する。`addon cache reflash --fetch` は
  `HttpFetcher` で per-addon index と archive を HTTPS 取得する（timeout 30s、
  redirect なし、64 MiB 上限、`authorize_url` で host を制限）。
  index は parse 後に device cache へ atomic write する。
- `--fetch` は明示 opt-in であり、install や他のコマンドが暗黙に HTTP 取得することはない。
  呼び出し側の schema・cache 形式・検証順序は `--fetch` の有無で変えない。

### 11.7 device config

Node の場所と cache 上限は **device 単位**の設定にする。repository の
`.metro/config.toml` には書かない（machine 固有の絶対パスや容量を checkout に
混ぜないため）。

```text
%LOCALAPPDATA%\metro\config.toml          # Windows
$XDG_CONFIG_HOME/metro/config.toml        # Linux / macOS
~/.config/metro/config.toml               # XDG_CONFIG_HOME 未設定時
```

```toml
format_version = 1

[node]
path = "/usr/local/bin/node"   # 省略可

[cache]
addons_max_mib = 256           # 省略時 256
```

- `node.path` は `runtime = "node"` addon の起動に使う。解決順は
  `METRO_NODE` → device config `node.path` → `PATH` の `node`。
  設定されたパスがファイルでなければ失敗し、PATH へ黙って fallback しない。
- `cache.addons_max_mib` は `.metro/cache/addons` の LRU 上限。
  `addon cache prune --max-mib N` はその場限りの上書き。
- 設定ファイルが無い場合は既定値（Node は PATH、cache 256 MiB）で動く。
  壊れた設定は無視せずエラーにする。
- `METRO_DEVICE_CONFIG` はテスト・隔離実行用のパス上書き。

### 11.8 write path と VRW

- repo / worktree の write は **すべて `metro-vrw` を通す**（D33）。
- `metro-storage` は read-only の物理層、`metro-core` は VRW のクライアントになる。
- VRW が transaction、lock、durability（D30）、capability（D32）、audit、path 検証、
  addon staging / apply を持つ。
- `.metro` 配下は原則すべて VRW の対象（addon cache / package registry / keys / audit を含む）。
  除外は `metro_dir` 外の device state と `.maps` build 出力のみ。
- 詳細: `docs/VRW.md`。
