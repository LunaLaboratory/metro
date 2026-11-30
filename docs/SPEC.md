# metro v0.1 仕様書

- 版: 0.1-draft
- 日付: 2026-11-01
- 状態: 実装前の確定案
- 実装言語: Rust (2021 edition)
- 関連: `projects/software/metro/`、`projects/software/metro-packages/`、`docs/LINES.md`

> **v0.1 再設計**: v0.1 の規範は `FORMAT.md` / `STORAGE.md` / `TRANSACTIONS.md` / `RECOVERY.md` / `COMMANDS.md`。本書はプロダクト構想と v0.2 以降の設計であり、v0.1 の wire format・永続化・transaction・CLI を再定義しない。v0.1 の実装範囲は `COMMANDS.md` §1。
>
> **サポート対象（2026-11-04 決議、2026-11-19 D27 更新）**: Windows 11 NTFS と WSL2 Ubuntu x86_64（ext4）のみ。ARM64 は通常サポート外だが、リリース前に aarch64 build と RPi4 smoke を行う。電源断試験は VM のみ。詳細は `DECISIONS.md`。

---

## 1. 概要

### 1.1 目的

`metro` は Git に似た操作感を持つ独自のバージョン管理システムである。Git との互換性は持たず、次の点を重視する。

- 履歴・チェックアウト・index・ポリシーを `line` という単一の単位に統合する
- 大容量リポジトリでも status / commit / log が軽い
- パス所有権・署名・line 権限を最初から扱える
- 将来のリアルタイム共同編集に余地を残す

### 1.2 非目的（v0.1）

- Git リポジトリの読み書き・相互運用
- merge / rebase / cherry-pick
- remote / push / pull / clone
- partial clone / sparse view / pinned line
- リアルタイム同期
- addon / package の実装

### 1.3 設計原則

1. **line が唯一の作業単位**。branch と worktree を別々に持たない。
2. **履歴は不変、ref だけが可変**。ref 更新は lock + compare-and-swap。
3. **安全側の既定**。削除・履歴書き換えは確認と監査ログを伴う。
4. **大容量優先**。チャンク化・stat cache・遅延取得を見据えた構造にする。
5. **ポリシーは commit 時に検査**。ローカルでは warn / strict を選べる。
6. **オブジェクト表現は仕様と1対1**。`serde` は設定・監査ログのみに使う。

---

## 2. 用語

| 用語 | 意味 |
|---|---|
| `line` | 履歴 + checkout + index + policy を統合した単位 |
| `central` | 既定の line。Git の main に相当 |
| `active` | checkout を持ち、変更できる line |
| `closed` | checkout を外して archive した line。`(closed)` と表示 |
| `ended` | 終了した line。一覧に出ない。tombstone に記録 |
| `pinned` | commit 固定の read-only line（v0.2） |
| `change` | 別の line へ乗り換える |
| `tombstone` | ended line の名前・head・base・実行者・日時 |
| `base` | line の fork 元。merge 先の既定 |
| `owner` | パスまたは line に対して権限を持つ鍵/ロール |
| `session` | 将来のリアルタイム同期単位 |

---

## 3. プロジェクト構成

### 3.1 名称と配置

| 項目 | 値 |
|---|---|
| アプリ / CLI | `metro` |
| worktree | `D:\Workspace\worktree\metro` |
| branch | `metro` |
| プロジェクト | `projects/software/metro/` |
| 配布用リポジトリ | `projects/software/metro-packages/` |

### 3.2 ディレクトリ

```text
projects/software/metro/
├── Cargo.toml                  # workspace
├── README.md
├── docs/
│   └── SPEC.md                 # 本書
└── metro/
    ├── core/
    │   ├── Cargo.toml
    │   └── src/
    ├── cli/
    │   ├── Cargo.toml
    │   └── src/
    ├── addon/
    │   └── README.md           # v0.1 はプレースホルダ
    └── package/
        └── README.md           # v0.1 はプレースホルダ
```

- v0.1 で実装するのは `core` と `cli`。
- `addon` / `package` はディレクトリと README のみ。
- `cli` のバイナリ名は `metro`。

### 3.3 配布用リポジトリ

```text
projects/software/metro-packages/
├── .git/                       # 独立リポジトリ
├── README.md
├── manifests/                  # リリースマニフェスト（v0.2）
└── docs/                       # ユーザー向け文書（v0.2）
```

- 親リポジトリには **gitlink** として記録する。
- 更新手順: `metro-packages` 内で commit → 親リポジトリで `git add projects/software/metro-packages` → 親で commit。
- 親リポジトリの `.gitignore` には追加しない。
- v0.1 では README と骨格のみ。

---

## 4. line モデル（v0.2 以降）

### 4.1 定義

```text
line = {
  id: LineId,             # 128-bit random hex (32 chars)
  name: String,           # 一意
  base: Option<LineId>,   # fork 元
  head: Option<ObjectId>, # 未コミットなら None
  state: active | closed | ending | ended,
  checkout: Option<Path>,
  view: Option<Vec<PathPrefix>>,  # v0.2
  policy: LinePolicy,
  session: Option<Session>,       # 将来
}
```

- `id` は不変。`name` は変更できる。
- `name` と checkout path は独立。`line rename` は path を動かさない。
- 1 つのリポジトリに複数の line があり、すべて同じ object store を共有する。

### 4.2 状態

| state | line list | checkout | head | 変更 | 復帰 |
|---|---|---|---|---|---|
| active | 表示 | あり | 可変 | 可 | - |
| closed | `(closed)` | あり（残す） | 保持 | 不可 | `change` で即復帰 |
| ending | 非表示 | 保持（trash 移動中） | 保持 | 不可 | `metro recover` |
| ended | 非表示 | なし | 削除（tombstone に記録） | - | 同名は新規作成 |
| pinned (v0.2) | 表示 | あり | 固定 | 不可 | - |

### 4.3 end / close / change

#### end（v0.1）

- 現在の line、または引数で指定した line を終了する。
- 作業ツリーが dirty なら拒否する。`--force` で続行できる。
- checkout を `.metro/trash/<id>/<timestamp>/` に移動する。
- `refs/lines/<id>` と `line.toml` を削除する。`refs/tombstones/<id>` は作らない。
- `tombstones.toml` に name・head・ended_ns・reason を記録する。
- line は既定の一覧から消える（`line list --all` では ended として表示される）。名前は再利用できる。
- 移動失敗時は `ending` 状態で残し、`metro recover` で復旧する。
- `central` は終了できない。

#### close（v0.1）

- 作業ツリーが dirty なら拒否する。`--force` で続行できる。
- checkout は残す。
- `state = closed` にし、`refs/lines/<id>` は保持する。
- 一覧には `(closed)` と表示する。
- `change` でそのまま入り、active に戻す。checkout が無ければ head から復元する。
- `central` は close できない。

#### change

- active: 対象 checkout に入る。現在の line の作業ツリーには触らない。
- closed: checkout があればそのまま入る。無ければ head から復元して active に戻る。
- unknown: 「line X は存在しない。central から作成するか？」を確認する。
- ended（tombstone あり）: 「line X は終了済み。central から新規作成するか？」を確認する。
- `--yes` で確認を省略、`--no-create` で自動作成を禁止。
- `--path` は移動せずパスだけを出力する。
- 実装はサブシェル起動と shell integration の両対応。
  - 既定: 対象 checkout でサブシェルを起動し、`METRO_LINE` を設定する。
  - `metro change --path <name>`: パス出力。
  - `metro shell-init bash|zsh|pwsh`: `cd` する関数を出力。

### 4.4 tombstone

```toml
[lines."<line-id>"]
head = "<commit-id>"
ended_ns = 1730000000000000000
reason = "end"
name = "feature-x"   # optional; tombstones written before this field omit it
```

- 最終 head は `tombstones.toml` に記録する（`refs/tombstones/<id>` は作らない）。
- `tombstones.toml` の head を gc の root に含めるため、ended line の履歴は消えない。
- `metro verify --all` は tombstone も検査する。
- tombstone の削除は v0.2 の `metro gc --purge-tombstones` でのみ行う。

---

## 5. リポジトリ形式（v0.2 構想）

> v0.1 のリポジトリ配置は `STORAGE.md` §1 を正本とする。

```text
.metro/
├── config.toml
├── refs/
│   ├── lines/<id>
│   ├── tombstones/<id>
│   └── tags/<name>
├── objects/
│   ├── info/
│   └── <xx>/<rest>
├── chunks/<xx>/<rest>
├── owners.toml
├── policy.toml
├── keys/
│   ├── <key-id>.pub
│   └── trust.toml
├── audit/
│   ├── log.jsonl
│   └── archive/              # v0.2
├── tombstones.toml
├── lines/<id>/
│   ├── line.toml
│   ├── generation
│   ├── index
│   └── ops/                  # v0.2 realtime
├── checkouts/<id>/            # central はリポジトリルート
│   ├── .metro-line
│   └── ...
├── trash/<id>/<timestamp>/
│   ├── meta.toml
│   └── ...
├── transactions/<txid>/
│   └── journal
├── locks/
├── recovery/
├── gc/                        # v0.2
└── tmp/
```

- `central` の checkout はリポジトリルート（例外）。
- それ以外の line の checkout は `.metro/checkouts/<line-id>/`。
- `checkouts` / `trash` は line ID ベース。name は表示専用。
- `refs/tombstones/<id>` が最終 head の正本。`tombstones.toml` は索引。
- `transactions/` は複数ファイル操作のジャーナル。`locks/` は lock を集約する。
- `recovery/` は復旧レポート、`gc/` は v0.2 の GC 状態。
- `.metro` は central の status から除外する。

外部 checkout の直下:

```text
.metro-line
```

```toml
id = "..."
repo = "D:/Workspace/main/projects/software/metro"
```

- repo ルートの checkout は `central` の checkout であり、`.metro/` を直下に持つ。
- 外部 checkout では `.metro-line` を辿ってリポジトリを解決する。
- `refs/heads` は作らない。

---

## 6. オブジェクトモデル

### 6.1 共通

- ハッシュ: BLAKE3-256
- オブジェクト ID: `b3:<64 hex>`
- エンコード: 手書きバイナリ、リトルエンディアン
- 文字列: `u32` 長 + UTF-8
- リスト: `u32` 件数 + 要素
- マップ: キー順に整列
- オブジェクト先頭: `type: u8`, `version: u8`, `payload_len: u32`
- ID は `type + version + payload_len + payload` の BLAKE3

### 6.2 commit

```text
Commit {
  parents: Vec<ObjectId>,
  tree: ObjectId,
  author: Identity,
  committer: Identity,
  message: String,
  line_id: LineId,
  owners: Option<ObjectId>,
  policy: Option<ObjectId>,
  session_id: Option<String>,
  extra: BTreeMap<String, Vec<u8>>,
  signature: Option<Signature>,
}
```

- `Identity { name, email, timestamp_ms, timezone_offset_min }`
- `line_id` は commit を作成した line。
- `owners` / `policy` は commit 時点のポリシーを blob 化したもの。
- `session_id` は将来のリアルタイム同期用。
- 署名は commit の正規化バイト列（署名フィールドを除く）に対して行う。

### 6.3 tree

```text
Tree {
  entries: Vec<TreeEntry>,
}

TreeEntry {
  name: String,
  mode: u32,        # 100644 / 100755 / 120000
  kind: u8,         # blob / tree
  id: ObjectId,
}
```

- `entries` は `name` のバイト列で昇順。
- `..`、絶対パス、`.metro` を含むパスは拒否する。
- submodule / xattr は v0.1 非対応。

### 6.4 blob / chunk

```text
Blob = raw bytes

ChunkList {
  total_size: u64,
  chunks: Vec<ObjectId>,
}
```

- 1 MiB 以上のファイルは FastCDC でチャンク化する。
- パラメータ: min 256 KiB / avg 1 MiB / max 4 MiB。
- チャンクは content-addressed で、バージョン間で共有する。

### 6.5 tag

```text
Tag {
  target: ObjectId,
  name: String,
  tagger: Identity,
  message: String,
  signature: Option<Signature>,
}
```

- 軽量タグは `refs/tags/<name>` のみ。
- 注釈付きタグは tag オブジェクトを作る。

### 6.6 signature

```text
Signature {
  key_id: String,
  algorithm: u8,     # 1 = Ed25519
  bytes: [u8; 64],
}
```

- 秘密鍵は `~/.config/metro/keys/<key-id>.key`（0600）。
- 公開鍵は `.metro/keys/<key-id>.pub` または allowed_signers。

---

## 7. 保存と原子性

- オブジェクトは `objects/<first2>/<rest>` に loose 配置。
- チャンクは `chunks/<first2>/<rest>`。
- 圧縮: オブジェクトは zstd level 3、チャンクは zstd level 1。
- 書き込み: 同一ディレクトリに temp → `sync_all` → rename。
- ref 更新: `<ref>.lock` を `O_EXCL` で作成 → 現在値を確認 → temp 書き込み → rename → lock 削除。
- index: temp → rename。
- 監査ログ: `O_APPEND` で追記し、必要に応じて `sync_data`。
- v0.1 では自動 gc を行わない。packfile は v0.2。

---

## 8. index と status

### 8.1 index

> **2026-11-25 改訂（M-18 / M-21）:** 以下の v1 表は初期仕様。実装は §8.1.1 の v2。
> `base_generation` / `locks/index-<id>.lock` / `IndexConflict` / `metro index reload` は
> 実装していない（line lock と `RebaseRequired` を使う）。

バイナリ形式 v1:

```text
magic: "METROIDX" (8 bytes)
version: u32 (1)
line_id: [u8; 16]
target_head: [u8; 32]
base_generation: u64
index_generation: u64
entry_count: u32
entries: [IndexEntry; entry_count]  # path 昇順
checksum: [u8; 32]                  # BLAKE3
```

- `index_generation` を使った CAS で、同一 HEAD に対する複数プロセスの index 更新競合を防ぐ。
- 更新は `locks/index-<id>.lock` の下で、現在の `index_generation` を確認してから行う。
- 不一致時は `IndexConflict`。呼び出し側は再読込してリトライする。
- `metro index reload` で HEAD から再構築できる。
- stat cache は正しさの根拠ではなく、変更検出を高速化するヒントとして扱う。

### 8.1.1 実装の index 形式（v2 / 2026-11-25）

```text
magic: "METROIDX" (8 bytes)
version: u32 (2)
line_id: [u8; 16]
base_head: [u8; 32]        # この index が基づく commit
index_generation: u64      # base_head の ref generation
written_at_ns: i64
base_assumed: u8           # 1 = v1 から読み、base が証明できない
entry_count: u32
entries: [IndexEntry; entry_count]  # path 昇順
checksum: [u8; 32]                  # BLAKE3
```

- v1（version 1）も読める。v1 は `base_assumed = true` として扱う。
  v1 の `head` は旧実装が保存のたびに現在の ref で上書きしていたため、
  base を証明できない。
- 書き込みは常に v2。v1 を読んで書いた場合も `base_assumed = true` を残す。
- 排他は **line lock**（`.metro/locks/lines/<id>.lock`）。index 専用 lock は無い。
- 書き込みは現在の line lock 内で index を読み、`base_head` / generation を
  確認してから書く。
- `base_head != ref.head` などの不一致は `RebaseRequired`。自動 rebuild はしない。
- `metro index migrate [--force]`:
  - 既存 index を `index.v1.bak` に退避し、HEAD から再構築して v2 にする。
  - v2 で `base_assumed = false` なら no-op（staged を捨てない）。
  - 壊れた index は `--force` が必要（`RecoveryRequired`）。
- `metro index reload` は実装していない（`fsck --rebuild-index` が同等）。

### 8.1.2 `metro index rebase`（2026-11-26）

`base_head != ref.head` のとき、staged changes を新しい HEAD に載せ替える。
ref は動かさない。

- 3-way: base = `index.head`（`--from <commit>` で明示可）、ours = index entries、
  theirs = ref head tree。path 単位で `(mode, object id)` を比較する。
- 片側だけ変更 → その側を採用。両側が違う内容に変更 → conflict。
  既定は何も書かず `IndexRebaseConflict`（exit 1）で停止する。
- `--ours` / `--theirs` は conflict の解決方針。`--from` は v1 の
  `base_assumed = true` のとき必須（`RecoveryRequired`）。
- worktree は「現在のファイルが index と一致する」path だけ更新する。
  unstaged edit / untracked file は上書きせず `DirtyWorktree` /
  `UntrackedConflict` で停止する。sparse view の外は materialize しない。
- mount が base / HEAD で追加・削除・head 変更された場合も rebase する。
  HEAD で mount になる path は base から除外し、新 mount 配下に staged entry があれば
  `Config` エラーで停止する。mount 自体は index に載せない（nested sideline が保持）。
- `--discard-staged` は index を HEAD から再構築する（staged は捨てる。
  worktree は触らないので、内容は unstaged として残る）。
- 成功時は index v2 を base = `ref.head` / generation = ref generation で書き、
  `base_assumed = false` にする。`index.next` は recovery の決定に従って破棄する。

`IndexEntry`:

- path
- mode
- blob id
- size
- mtime (sec, nsec)
- ctime (sec, nsec)
- dev / ino（Windows は volume serial / file index）
- flags

### 8.2 status

1. HEAD tree と index を比較 → staged
2. index と作業ツリーを stat で比較
3. 差分があるファイルだけハッシュ → unstaged
4. 未追跡ファイルを walk
5. `.gitignore` / `.metroignore` を適用（untracked のみ）

- 出力: staged / unstaged / untracked の 3 セクション。
- `--short` と `--json` を用意。
- 大小文字を無視する FS では、大小文字違いの衝突を検出してエラーにする。

### 8.3 ignore

- `.gitignore` と `.metroignore`（リポジトリルートと各ディレクトリ）。
  `.metroignore` は同一ディレクトリの `.gitignore` より優先する。
- `*` / `?` / `**` / `[]`、`!` 否定、`#` コメント、末尾 `/` の
  directory-only、先頭 `/` の anchor をサポートする。
- `.git` と `.metro*` は規則に関係なく常に無視する。
- `add .` / `add <dir>` は無視された untracked file を stage しない。
  明示指定は `-f` / `--force` が必要。
- ユーザー global ignore（`~/.config/metro/ignore`）と
  `.metro/info/exclude` は未実装。

---

## 9. diff

- テキスト判定: 先頭 8000 バイトに NUL が含まれればバイナリ。
- テキスト: Myers diff、unified 形式、context 3。
- バイナリ: `Binary files differ`。
- 既定: working tree vs index。
- `--staged`: index vs HEAD。
- `<rev>`: working tree vs rev。
- `<a> <b>`: 2 つの rev の比較。
- `--stat`、`--name-only`、`--no-color`。
- rename detection は v0.2。

---

## 10. CLI（v0.2 以降の構想）

> v0.1 のコマンドは `COMMANDS.md` §1 を正本とする。

### 10.1 一覧

```text
metro init
metro line add <name> [--from <line>[@<rev>]] [--path <dir>]
metro line list [--json]
metro line show <name>
metro line rename <name> <new>
metro line move <name> <path>
metro change <name> [--path] [--yes] [--no-create]
metro change --sync [<name>] [--force]
metro checkout [<line>] [--force]
metro end [line] [--force]
metro close [line] [--force]
metro add <path>...
metro add -A
metro commit -m <msg> | -F <file>
metro tag <name> [-a -m <msg>] [-s]
metro tag -l
metro tag -d <name>
metro status [--short] [--json]
metro log [-n <count>] [--oneline] [--verify]
metro diff [--staged] [<rev>] [<a> <b>] [-- <path>]
metro reset [--soft|--mixed|--hard] <rev>
metro index reload [<line>]
metro key generate [--name <id>]
metro key list
metro key trust <pubkey>
metro key revoke <key-id>
metro verify [--all]
metro audit verify
metro recover
metro unlock <resource>
metro gc [--now]        # v0.2
metro shell-init <bash|zsh|pwsh>
```

### 10.2 共通オプション

- `--repo <path>`: リポジトリを明示
- `--line <name>`: 対象 line を明示（現在の line を上書き）
- `--json`: 機械可読出力
- `--quiet`: 進捗・装飾を抑制
- `--no-color`
- `-v`, `-vv`: ログレベル

### 10.3 終了コード

| code | 意味 |
|---|---|
| 0 | 成功 |
| 1 | 一般エラー |
| 2 | 使い方の誤り |
| 3 | 整合性エラー・conflict |
| 4 | ポリシー違反 |

### 10.4 出力

- 人向け: 表・色付き（TTY のときのみ）
- `--json`: `line list`, `line show`, `status`, `log`, `diff --stat`, `verify`
- 秘密情報（秘密鍵、パスワード）は絶対に出さない。

---

## 11. line 操作の詳細（v0.2 以降）

### 11.1 init

- `.metro/` を作成する。
- `config.toml`、`refs/`、`objects/`、`chunks/`、`audit/`、`trash/` を作成。
- `central` line を作成する。
  - id: ランダム 128-bit
  - base: なし
  - head: なし（unborn）
  - checkout: リポジトリルート
  - state: active
- `refs/lines/<central-id>` が head。HEAD ファイルは置かない。
- 初期 commit は作らない。最初の commit が root commit になる。

### 11.2 line add

- 既定の base は**現在の line の head**。
- `--from <line>[@<rev>]` で変更できる。
- checkout の既定パス: `.metro/checkouts/<line-id>/`。
- name は表示用で、checkout パスには使わない。
- `--path` で変更できる。
- 既存の非空ディレクトリは拒否する。
- 他の line の checkout の内側は拒否する。
- metadata、ref、checkout、index、marker を作成する。
- 作成後、パスを表示する。`change` は自動では行わない。

### 11.3 line list

- 列: `NAME`, `STATE`, `BASE`, `HEAD`, `PATH`
- closed は `STATE` に `(closed)` を表示。
- ended は表示しない。
- `--json` は active/closed のみを配列で返す。

### 11.4 line show

- id、name、state、base、head、path、created_at、policy、last commit を表示。
- `--json` 対応。

### 11.5 line rename

- name を変更する。checkout path は変更しない。
- 大小文字無視で一意性を検査する。
- 監査ログに記録する。

### 11.6 line move

- checkout ディレクトリを移動する。
- metadata と `.metro-line` を更新する。
- 移動先が存在する場合は拒否する。
- closed line の場合は、次回復元するパスを更新する。

### 11.7 commit

- index が HEAD と同じなら「nothing to commit」で終了する。
- index から tree を作成し、commit を作成する。
- 現在の line の ref を CAS で更新する。
- `line_id` を commit に記録する。
- 署名設定に応じて署名する。
- 所有権モードに応じて変更パスを検査する。
- 監査ログに old/new head を記録する。
- 出力: `[<line> <short-id>] <subject>`

### 11.8 reset

- 現在の line のみ対象。
- `--soft`: ref だけ移動。
- `--mixed`（既定）: ref + index を移動。作業ツリーはそのまま。
- `--hard`: ref + index + 作業ツリーを強制更新。dirty なら確認する。
- `allow_rewrite` が false の line では拒否する。
- 旧 head / 新 head / 実行者 / 日時を監査ログに記録する。

### 11.9 end / close

- 現在の line、または引数の line。
- dirty なら拒否。`--force` で続行。
- `end`: checkout を `.metro/trash/<id>/<ts>/` に移動する。
- `close`: checkout は残す。
- `end`: ref と `line.toml` を削除し、`tombstones.toml` に記録して一覧から消す。
- `close`: state を closed にし、ref は保持。一覧に `(closed)`。
- `central` は対象外。

---

## 12. 所有権・署名・監査（v0.2 以降）

### 12.1 owners.toml

```toml
["src/**"] = ["key:ed25519:...", "role:core"]
["docs/**"] = ["role:docs"]
["*"] = ["role:default"]
```

- glob は `**` を含む。
- 変更パスに対して最も具体的なパターンを適用する。
- 該当する owner が 1 つもない場合は `default` を適用する。

### 12.2 policy.toml

```toml
[defaults]
ownership_mode = "warn"     # off | warn | strict
signature_mode = "optional" # optional | auto | required
allow_create = true
allow_rewrite = false
allow_rename = true
allow_move = true

[lines.central]
allow_end = false
allow_close = false
allow_rewrite = false
require_signature = false
```

- line ごとの上書きを許可する。
- `central` は end / close / rewrite を禁止する。
- `strict` の所有権違反は commit を拒否する。
- `required` の署名不足は commit を拒否する。

### 12.3 署名

- Ed25519。
- commit / tag の正規化バイト列を署名する。
- `key_id` を署名に含める。
- `metro key generate` は秘密鍵を `~/.config/metro/keys/<id>.key` に 0600 で保存する。
- `metro key trust` は公開鍵を `.metro/keys/` に追加する。
- `keys/trust.toml` で trusted / revoked / roles / revoked_at を管理する。
- 署名対象には commit / tag の Identity 時刻が含まれる。ただし自己申告なので、audit の `recorded_at` と併用する。
- revoke 判定は `signed_at < revoked_at` かつ（audit があれば）`recorded_at < revoked_at`。
- audit がない場合は `[time] trust` に従う。既定は `audit`。
- `metro key revoke <id>` は revoked_at 以降の署名に適用し、audit に記録する。

### 12.4 監査ログ

`.metro/audit/log.jsonl`:

```json
{"v":1,"seq":42,"id":"b3:...","prev":"b3:...","txid":"...","event_id":"...","recorded_at":"2026-11-01T12:00:00+09:00","signed_at":"2026-11-01T11:59:58+09:00","actor":"key:...","action":"commit","target":"line:...","result":"ok","detail":{}}
```

- `seq` は単調増加。`id` = BLAKE3(`prev` || canonical_json(record without id))。
- `prev` は直前の id。先頭はゼロ。
- `txid` / `event_id` は transaction からの冪等な再実行に使う。
- `signed_at` は commit / tag の Identity 時刻。`recorded_at` は audit を書いた時刻。
- 不完全な末尾レコードは警告し、自動 truncate しない。
- action: `create`, `rename`, `move`, `commit`, `reset`, `close`, `end`, `change`, `verify`
- 秘密情報は記録しない。
- append-only。既存行は変更・削除しない。

### 12.5 verify

- 既定: 現在の line の履歴を検査する。
- `--all`: すべての line と tombstone を検査する。
- 署名、所有者、line 権限を検査する。
- 失敗時は exit 3。
- `--json` の基本形: `{ok: bool, entries: [{target, id, signature, owner, policy, result, signed_at, recorded_at, revoked_at, time_status}]}`。

### 12.6 owners / policy のスナップショット

- commit 時に `owners.toml` / `policy.toml` を blob 化し、commit の `owners` / `policy` フィールドに記録する。
- `verify` は commit に記録された blob を使い、当時のポリシーで検査する。
- `owners` / `policy` の変更は lock + audit で記録する。

### 12.7 Transaction と Audit の整合性

- 複数ファイル操作は `transactions/<txid>/journal` を正本とする。
- journal は `prepared -> running -> committed -> audited -> cleaned`。
- commit point は操作ごとに定義する（commit = ref CAS、line.end = ref 置換、line.close = state 更新など）。
- commit point 前のクラッシュは rollback、後は rollforward。
- `committed` 後 `audited` 前のクラッシュは、audit を `event_id` で冪等に再実行する。
- `event_id` = `BLAKE3(txid || op || step)`。
- audit は append-only。復旧時も既存行を書き換えない。
- `metro recover` は冪等。判定不能時は `recovery/<txid>.json` に残して自動処理しない。
- v0.2 の transaction / audit は未決。v0.1 は `TRANSACTIONS.md` / `RECOVERY.md` を正本とする。

---

## 13. merge（v0.2）

- `end` / `close` は base への自動 merge を行わない。merge が必要な場合は事前に
  `metro merge <line>` を実行する。
- `--into <line>` は未実装。
- fast-forward 可能なら merge commit を作らない。
- できない場合は 3-way merge commit を作る。
- `close` は checkout と ref を残し、line を `closed` にする。head は merge commit に進めない。
- `change` で復帰した line は merge 後から再開する。
- `end` は checkout を trash に移し、ref と `line.toml` を削除する。tombstone には
  end 時点の head を記録する（merge commit ではない）。
- conflict は中断し、手動解決後に再実行する。
- `metro merge <line>` を v0.2 で追加する。

---

## 14. リアルタイム（将来）

- `line.toml` に `[session]` を予約する。
- commit に `session_id` を持たせる。
- `lines/<id>/ops/` を予約する（v0.1 では未使用）。
- 将来 `metro-sync` が op log を同期し、確定時だけ通常の commit に materialize する。
- commit / tree に CRDT 構造は入れない。

---

## 15. 設定（v0.2 以降）

> v0.1 の設定は `FORMAT.md` §6 の `config.toml` のみ。

### 15.1 リポジトリ設定

`.metro/config.toml`:

```toml
default_line = "central"
repo_id = "..."
hash = "blake3-256"

[chunking]
threshold = 1048576
min = 262144
avg = 1048576
max = 4194304

[user]
name = "..."
email = "..."
signing_key = ""

[ownership]
mode = "warn"

[signature]
mode = "optional"

[durability]
mode = "critical"   # none | critical | all

[time]
trust = "audit"     # audit | signed | strict
```

### 15.2 ユーザー設定

`~/.config/metro/config.toml`:

```toml
[user]
name = "..."
email = "..."
signing_key = "..."

[ignore]
file = "~/.config/metro/ignore"
```

---

## 16. 性能目標

| 項目 | 目標 |
|---|---|
| 10 万ファイルの status（warm） | 200 ms 以下 |
| commit（10 万ファイル） | 500 ms 以下 |
| log 初回表示 | 100 ms 以下 |
| 1 MB テキストの diff | 100 ms 以下 |
| status 時のメモリ | 200 MB 以下 |

手段:

- index の stat cache
- 変化したファイルだけハッシュ
- `ignore` crate による並列 walk
- `rayon` による並列ハッシュ
- 大きいファイルのチャンク化
- v0.2 で packfile / view / 遅延取得

---

## 17. テスト方針

| 層 | 内容 |
|---|---|
| 単体 | オブジェクト符号化、tree 整列、index、diff、ignore |
| 結合 | init → add → commit → line add → change → close/end |
| 性質 | オブジェクト往復、DAG 不変条件、index 往復 |
| クラッシュ | commit / ref 更新 / index 書き込み中の強制終了 |
| クロスプラットフォーム | Windows（大小文字非依存）、Linux、ARM64 |
| CLI | `assert_cmd` / `predicates` による golden test |
| セキュリティ | パス逸脱、symlink 脱出、オブジェクト長境界、署名偽造 |

---

## 18. v0.1 スコープとマイルストーン

> v0.1 の実装範囲は `COMMANDS.md` §1 を正本とする。以下は最小核の要約。

### 18.1 含む

- `init` / `add` / `commit` / `status` / `log` / `diff` / `show` / `checkout`
- `reset --soft` / `reset --mixed`
- `fsck`
- 単一 line（`central`）のみ
- format v1、single writer / multiple reader
- `critical` durability、`index.next` による commit 後の index 追従

### 18.2 含まない

- `tag` / `line` / `change` / `end` / `close`
- branchline / sideline
- merge / remote / clone / push / pull
- chunking / packfile / gc / view / pinned
- owners / policy / keys / signatures / hash-chain audit
- `reset --hard`
- addon / package
- 複数 line の並列実行

### 18.3 マイルストーン

| ID | 内容 | 完了条件 |
|---|---|---|
| m1 | `FORMAT.md` + object store + fsck | test vector と破損検出が通る |
| m2 | ref / index / commit / index.next | crash matrix が通る |
| m3 | add / status / log / diff / show / checkout / reset | 基本シナリオの結合テスト通過 |
| m4 | クラッシュ・Windows / Linux / ARM64 | 破損・データ損失がない |
| v0.2 | tag / line / branchline / sideline / owners / policy / keys / chunking / GC | - |
| v0.3 | merge / remote / addon / package | - |

---

## 19. 未決事項（v0.2 以降）

1. merge の詳細（3-way の対象、conflict marker の形式、binary conflict）
2. view（部分チェックアウト）のパス指定と commit 時の扱い
3. pinned line の作成・復帰・GC
4. remote プロトコル（push/pull/clone、認証、暗号化）
5. packfile / 遅延取得 / promisor
6. `metro gc` の保持期間と tombstone の削除
7. addon の API と package の形式
8. 配布用 `metro-packages` の中身とリリース手順
9. 監査ログの保持期間とローテーション
10. キー信頼モデルの高度化（TOFU / allowed_signers、外部タイムスタンプ）
11. Windows のファイル ID・ACL の扱い
12. `metro verify` の JSON スキーマ詳細（基本形 `{ok, entries[]}` は v0.1 で定義済み）

---

## 20. 決定履歴

| 日付 | 決定 |
|---|---|
| 2026-11-01 | アプリ名を `metro`、CLI を `metro` にする |
| 2026-11-01 | 既定 line を `central` にする |
| 2026-11-01 | branch と worktree を廃止し、`line` に統合する |
| 2026-11-01 | `change` で line を乗り換える |
| 2026-11-01 | `end` は削除、`close` は archive。ended は一覧に出さない |
| 2026-11-01 | pinned / view は v0.2 |
| 2026-11-01 | merge は v0.2。v0.1 の end/close は状態遷移のみ |
| 2026-11-01 | reset は許可し、監査ログを残す |
| 2026-11-01 | 所有権・署名は設定で切替 |
| 2026-11-01 | `packages` は独立 repo とし、親は gitlink で記録 |
| 2026-11-01 | `addon` / `package` は v0.1 ではディレクトリのみ |
| 2026-11-02 | `checkouts` / `trash` は line ID ベース。`HEAD` ファイルは置かない |
| 2026-11-02 | `tombstones.toml` は索引。最終 head の正本は `refs/tombstones/<id>` |
| 2026-11-02 | index は `base_generation` + `index_generation` の CAS で更新する |
| 2026-11-02 | transaction journal を復旧の正本とし、audit を `event_id` で冪等に再実行する |
| 2026-11-02 | commit に owners / policy の blob を記録する |
| 2026-11-02 | revoke 判定は `signed_at` と `recorded_at` の両方を使う |
| 2026-11-02 | journal の step 種別と commit point を v0.1 で固定する |
