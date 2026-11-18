# MetroAPI v1 仕様

- 状態: **v1 凍結（2026-11-18）**
- 対象: Addon が Metro に呼び出す読み取り専用 API
- Transport: Timetable v0.1（JSONL / stdio）
- 関連: `docs/PACKAGE.md`（D23） / `.maps` / `@neko-makura/metro-addon-sdk`
- write / capability は **MetroAPI v2**（`docs/METRO-API-V2.md`）。v1 は凍結のまま。

---

## 1. 目的と境界

MetroAPI は、Addon が Metro のリポジトリ情報を読み取るための API を定義する。

- Metro が唯一の writer。Addon は object store / ref / index / lock を直接触らない。
- v1 は **読み取り専用**。`repo.write` / net / 任意 FS は提供しない。
- Timetable は通信形式・ID・ライフサイクル・timeout を定義する。
- MetroAPI は Method、params、result、権限、ページング、サイズ制限を定義する。

### 1.1 Transport の前提

- stdin / stdout の JSONL
- stdout は Timetable 専用
- 1 メッセージ = 1 MiB
- Request / Response / Error / Notification
- `type` フィールド必須
- id は string、`m-` / `a-` prefix
- `addon.run` / `addon.shutdown` / `addon.progress phase:"started"` は
  Timetable v0.1 のライフサイクルに従う

Method は `addon.run` 完了後だけ利用できる。`addon.run` 前は
`METHOD_NOT_ALLOWED`、shutdown 開始後は `SHUTTING_DOWN`。

## 2. 共通規則

### 2.1 形式

- Method 名は `repo.*` / `worktree.*`
- `params` は JSON object
- `result` は JSON object
- ID・revision・path は UTF-8 string
- 不明な params フィールドは `INVALID_PARAMS`
- 必須 params の欠落は `INVALID_PARAMS`
- 型不一致は `INVALID_PARAMS`
- result の未知フィールドは、クライアントは無視しなければならない
  （後方互換な追加のため）

### 2.2 権限

| 権限 | Method |
|---|---|
| `repo.read` | `repo.head` / `repo.log` / `repo.show` / `repo.status` / `repo.diff` / `repo.tags` / `repo.lines` |
| `worktree.read` | `worktree.read` |

- default deny
- 権限不足は `PERMISSION_DENIED`
- `repo.write` / net は v1 では定義しない
- `.metro` 内部、秘密鍵、trust、audit、lock、object store の生ファイルは公開しない

### 2.3 ページング

一覧 API は次の共通形式を返す。

```json
{
  "items": [],
  "next_cursor": null
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `items` | array | Yes | 現在ページの要素 |
| `next_cursor` | string \| null | Yes | 次ページ。終端は `null` |

params:

| フィールド | 型 | 必須 | 制約 |
|---|---|---|---|
| `limit` | integer | No | 1〜200。省略時 50 |
| `cursor` | string \| null | No | opaque。省略時は先頭 |

- `offset` は一覧 API では使わない
- `offset` は `worktree.read` 専用
- `cursor` と `offset` の併用は `INVALID_PARAMS`
- `limit` はページごとに変更できる
- `next_cursor` は Addon が解釈・生成してはならない
- 最終 JSON が 1 MiB を超えた場合は `RESOURCE_EXHAUSTED`
- 件数の自動縮小は行わない

### 2.4 cursor の共通規則

cursor は opaque string。

- 形式不正は `INVALID_PARAMS`
- 以前は有効だった cursor が無効になった場合は `STALE_CURSOR`
- `repo.log` / `repo.tags` / `repo.lines` は初回ページ取得時の
  スナップショットを参照する
- `repo.status` は status generation と最後の path を含む
- スナップショットを継続できない場合（GC、compaction、generation 変更）は
  `STALE_CURSOR`
- 新しい commit / tag / line が途中で追加されても、進行中のページ列には
  混ぜない

### 2.5 Revision

`repo.show` と `repo.diff` の `base` は共通の Revision resolver を使う。

許可する表記:

| 種類 | 例 | 許可 |
|---|---|---|
| 完全な commit ID | `b3:...` | Yes |
| `HEAD` | `HEAD` | Yes |
| tag 名 | `v1.0.0` | Yes |
| line 名 | `main` | Yes |
| 短縮 commit ID | `abc123` | No |
| 相対指定 | `HEAD~1` / `HEAD^` | No |
| range | `A..B` | No |

- tag と line が同名の場合は `INVALID_PARAMS`（ambiguous revision）
- 存在しない revision は `NOT_FOUND`
- `repo.log` の `line` は line 名のみを受け付ける

### 2.6 nullable の扱い

- `string | null` は明示的に null を返す
- 空配列と null は別
- 空文字列は「長さ 0 の文字列」であり、null の代用にしない

## 3. 共通型

### 3.1 Page

```json
{
  "items": [],
  "next_cursor": null
}
```

### 3.2 Error

```json
{
  "code": "NOT_FOUND",
  "message": "The requested revision was not found."
}
```

- `code` は SDK が分岐に使う
- `message` は診断用。文言は v1 で固定しない
- `data` は任意の object。秘密情報を含めない
- Error は Timetable の `error` envelope に格納する

### 3.3 StatusEntry

```json
{
  "path": "src/main.rs",
  "staged": "modified",
  "unstaged": "modified",
  "untracked": false,
  "conflicted": false,
  "old_path": null
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `path` | string | Yes | 現在のパス |
| `staged` | enum \| null | Yes | index と HEAD の差 |
| `unstaged` | enum \| null | Yes | worktree と index の差 |
| `untracked` | boolean | Yes | 未追跡 |
| `conflicted` | boolean | Yes | 競合 |
| `old_path` | string \| null | Yes | rename 元 |

enum: `added` / `modified` / `deleted` / `renamed`

- `staged` と `unstaged` は独立して評価する
- 同一ファイルに両方の変更があれば両方に値が入る
- rename のときだけ `old_path` が string
- untracked は `staged` / `unstaged` が null になり得る

## 4. Methods

### 4.1 repo.head

params:

```json
{}
```

result:

```json
{
  "head": "b3:...",
  "line": "central"
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `head` | string \| null | Yes | 現在 line の head。unborn は null |
| `line` | string | Yes | 現在の line 名 |

- 失敗: `PERMISSION_DENIED` / `INTERNAL_ERROR`

### 4.2 repo.log

params:

```json
{
  "line": "main",
  "limit": 50,
  "cursor": null
}
```

| フィールド | 型 | 必須 | 制約 |
|---|---|---|---|
| `line` | string | No | 省略時は現在 line。未知は `NOT_FOUND` |
| `limit` | integer | No | 1〜200。省略時 50 |
| `cursor` | string \| null | No | opaque |

result:

```json
{
  "items": [
    {
      "id": "commit-id",
      "message": "Commit message",
      "author": "Author",
      "timestamp": 1795000000,
      "parents": ["parent-commit-id"],
      "line": "main"
    }
  ],
  "next_cursor": null
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `id` | string | Yes | commit ID |
| `message` | string | Yes | commit message |
| `author` | string | Yes | author |
| `timestamp` | integer | Yes | Unix time（秒） |
| `parents` | array[string] | Yes | 親 commit ID。root は空 |
| `line` | string | Yes | クエリ対象 line |

- 並び順: 新しいものから古いものへの降順
- cursor は初回ページのスナップショットを参照
- 継続不能は `STALE_CURSOR`
- 1 ページが 1 MiB を超えたら `RESOURCE_EXHAUSTED`

### 4.3 repo.show

commit のメタデータのみを返す。tree 内容、blob、diff は返さない。

params:

```json
{
  "revision": "HEAD"
}
```

| フィールド | 型 | 必須 |
|---|---|---|
| `revision` | string | Yes |

result:

```json
{
  "id": "commit-id",
  "message": "Commit message",
  "author": "Author",
  "timestamp": 1795000000,
  "parents": ["parent-commit-id"],
  "tree": "tree-id"
}
```

| フィールド | 型 | 必須 |
|---|---|---|
| `id` | string | Yes |
| `message` | string | Yes |
| `author` | string | Yes |
| `timestamp` | integer | Yes |
| `parents` | array[string] | Yes |
| `tree` | string | Yes |

- revision は §2.5 の共通規則
- 内容・diff が必要なら `repo.diff` または将来の tree/blob API
- 1 MiB 超過は `RESOURCE_EXHAUSTED`

### 4.4 repo.status

params:

```json
{
  "limit": 50,
  "cursor": null
}
```

| フィールド | 型 | 必須 | 制約 |
|---|---|---|---|
| `limit` | integer | No | 1〜200。省略時 50 |
| `cursor` | string \| null | No | opaque |

result:

```json
{
  "line": "main",
  "head": "commit-id",
  "clean": false,
  "items": [
    {
      "path": "src/main.rs",
      "staged": "modified",
      "unstaged": "modified",
      "untracked": false,
      "conflicted": false,
      "old_path": null
    }
  ],
  "next_cursor": null
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `line` | string | Yes | 現在 line |
| `head` | string \| null | Yes | unborn は null |
| `clean` | boolean | Yes | worktree 全体が clean |
| `items` | array[StatusEntry] | Yes | 現在ページ |
| `next_cursor` | string \| null | Yes | 次ページ |

- `clean` はページ単位ではなく worktree 全体
- 並び順は path の UTF-8 byte 昇順
- `staged` / `unstaged` は独立
- cursor は status generation を含む
- generation 不一致は `STALE_CURSOR`
- 1 ページが 1 MiB を超えたら `RESOURCE_EXHAUSTED`

### 4.5 repo.diff

v1 は **commit と index / worktree の比較**に限定する。
commit 同士の比較は v1 では提供しない。

params:

```json
{
  "base": "HEAD",
  "target": "worktree",
  "path": "src/main.rs",
  "context": 3
}
```

| フィールド | 型 | 必須 | 制約 |
|---|---|---|---|
| `base` | string | No | 省略時 `HEAD`。§2.5 の revision |
| `target` | enum | No | `index` \| `worktree`。省略時 `worktree` |
| `path` | string | No | 省略時は全 path |
| `context` | integer | No | 0〜20。省略時 3 |

比較対象:

| target | 比較 |
|---|---|
| `index` | base commit → index |
| `worktree` | base commit → worktree（staged + unstaged） |

- `staged` フィールドは設けない
- 矛盾する組み合わせは存在しない
- `path` は正規化された相対パス。不正は `INVALID_PARAMS`
- `path` が base / target のどちらにも存在しない場合は `NOT_FOUND`
- `context` が範囲外なら `INVALID_PARAMS`

result:

```json
{
  "format": "unified",
  "diff": "diff --git ..."
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `format` | string | Yes | `"unified"` 固定 |
| `diff` | string | Yes | UTF-8 unified diff |

- binary は `Binary files a and b differ` 相当の行で表現
- 差分なしは `diff: ""`
- `truncated` は設けない
- 本文上限は約 700 KiB
- 最終 JSON が 1 MiB を超える場合は `RESOURCE_EXHAUSTED`
- 部分 diff は返さない

### 4.6 repo.tags

params:

```json
{
  "limit": 50,
  "cursor": null
}
```

result:

```json
{
  "items": [
    {
      "name": "v1.0.0",
      "target": "commit-id",
      "timestamp": 1795000000,
      "message": "Release 1.0.0"
    }
  ],
  "next_cursor": null
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `name` | string | Yes | tag 名 |
| `target` | string | Yes | commit ID |
| `timestamp` | integer \| null | Yes | annotated のみ。lightweight は null |
| `message` | string \| null | Yes | annotated のみ。lightweight は null |

- 並び順は name の UTF-8 byte 昇順
- cursor は初回ページのスナップショットを参照
- 継続不能は `STALE_CURSOR`
- 1 ページが 1 MiB を超えたら `RESOURCE_EXHAUSTED`

### 4.7 repo.lines

params:

```json
{
  "limit": 50,
  "cursor": null
}
```

result:

```json
{
  "items": [
    {
      "name": "main",
      "head": "commit-id",
      "current": true
    }
  ],
  "next_cursor": null
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `name` | string | Yes | line 名 |
| `head` | string \| null | Yes | unborn は null |
| `current` | boolean | Yes | 現在の worktree の line |

- 並び順は name の UTF-8 byte 昇順
- cursor は初回ページのスナップショットを参照
- 継続不能は `STALE_CURSOR`
- 1 ページが 1 MiB を超えたら `RESOURCE_EXHAUSTED`

### 4.8 worktree.read

worktree 内の通常ファイルを読み取る。内容は Base64。

params:

```json
{
  "path": "src/main.rs",
  "offset": 0,
  "max_bytes": 65536
}
```

| フィールド | 型 | 必須 | 制約 |
|---|---|---|---|
| `path` | string | Yes | worktree 内の相対パス |
| `offset` | integer | No | 0 以上。省略時 0 |
| `max_bytes` | integer | No | 1〜716800。省略時 65536 |

result:

```json
{
  "path": "src/main.rs",
  "offset": 0,
  "data": "cHViIGZuIG1haW4oKSB7fQ==",
  "bytes_read": 19,
  "total_bytes": 19,
  "truncated": false
}
```

| フィールド | 型 | 必須 | 意味 |
|---|---|---|---|
| `path` | string | Yes | 読み取りパス |
| `offset` | integer | Yes | 実際の開始位置 |
| `data` | string | Yes | 生バイトの Base64 |
| `bytes_read` | integer | Yes | 読み取りバイト数 |
| `total_bytes` | integer | Yes | ファイル全体のサイズ |
| `truncated` | boolean | Yes | 続きがあるか |

境界条件:

- `S = total_bytes`
- `O = offset`
- `M = max_bytes`
- `R = min(M, S - O)`
- `bytes_read = R`
- `truncated = (O + R < S)`

| 条件 | 動作 |
|---|---|
| `0 <= O < S` | 通常 |
| `O == S` | `data: ""`, `bytes_read: 0`, `truncated: false` |
| `O > S` | `INVALID_PARAMS` |
| `P` がディレクトリ / symlink / reparse point | `INVALID_PARAMS` |
| `P` が存在しない | `NOT_FOUND` |
| `P` が `.metro` 配下 | `INVALID_PARAMS` |
| 絶対パス / `..` / worktree 外 | `INVALID_PARAMS` |

- `data` は空ファイルで `""`
- `max_bytes` は元ファイルのバイト数に適用する
- Base64 後のサイズではない
- 最終 JSON が 1 MiB を超える場合は `RESOURCE_EXHAUSTED`
- 送信直前に JSON 全体のサイズを検証する

## 5. エラーコード

| code | 意味 |
|---|---|
| `METHOD_NOT_FOUND` | 未定義の method |
| `METHOD_NOT_ALLOWED` | lifecycle 上許可されない method |
| `INVALID_PARAMS` | 型・必須・範囲・未知 params・不正 cursor 形式・ambiguous revision |
| `PERMISSION_DENIED` | 権限不足 |
| `NOT_FOUND` | commit / line / tag / path が存在しない |
| `RESOURCE_EXHAUSTED` | サイズ・件数・同時実行数の上限超過 |
| `TIMEOUT` | handler 自身が処理期限を超過した場合のみ |
| `SHUTTING_DOWN` | shutdown 開始後 |
| `STALE_CURSOR` | 以前は有効だった cursor が無効 |
| `INTERNAL_ERROR` | その他の内部エラー |

- Metro の Request timeout は Runtime Failure であり、Addon に
  `TIMEOUT` を返させるものではない
- Protocol Error の `PROTOCOL_*` は Timetable の診断コードであり、
  MetroAPI の `error.code` には使わない
- `message` は SDK の分岐に使わない
- `data` に内部パス・鍵・`.metro` の内容を入れない

## 6. サイズ・件数上限

| 対象 | 上限 |
|---|---|
| Timetable message | 1 MiB（UTF-8、LF 除く） |
| `repo.log` | 1 ページ 200 件 |
| `repo.tags` | 1 ページ 200 件 |
| `repo.lines` | 1 ページ 200 件 |
| `repo.status` | 1 ページ 200 件 |
| `repo.diff` 本文 | 約 700 KiB |
| `worktree.read` 生データ | 716800 bytes |
| MetroAPI result | 最終 JSON 1 MiB 以下 |

- 1 MiB は JSON の UTF-8 バイト列で計測する
- キー、エスケープ、Base64 の overhead を含む
- 上限超過は `RESOURCE_EXHAUSTED`
- 件数の自動縮小はしない
- Addon は `limit` を下げて再要求できる
- 単一結果 API で巨大な結果が必要な場合は、将来のページング API を追加する

## 7. セキュリティ

- params は信頼できない入力として検証する
- `path` は正規化し、絶対パス・`..`・worktree 外・symlink / reparse point を拒否
- `.metro` 内部、鍵、trust、audit、lock、object store は返さない
- Error / log に内部パスや秘密情報を入れない
- stdout は Timetable 専用
- 1 MiB / 200 件 / 700 KiB の上限を守る
- Addon の権限は MetroAPI と Metro 本体で強制する

## 8. Versioning

- MetroAPI v1 は `addon.api = 1` に対応する
- Timetable のバージョンとは独立
- v1 では既存フィールドの意味・型を変更しない
- 後方互換な任意フィールドの追加は許可する
- クライアントは result の未知フィールドを無視する
- 破壊的変更は新しい API バージョンで行う
- 新しい method の追加は、既存 v1 クライアントを壊さない限り許可する

## 9. MetroAPI v1 Freeze

```text
## MetroAPI v1 Freeze

MetroAPI v1 schema is frozen.

The following are normative for v1 implementations:

- Method names and availability
- Request parameter schemas
- Result schemas
- Pagination behavior
- Revision resolution rules
- Error codes and their semantics
- Response size limits
- Binary data encoding
- worktree.read offset and truncation semantics
- repo.diff output format

Implementations MUST NOT change the meaning or type of
existing fields in v1.

Backward-compatible additions MAY be introduced only when
they do not invalidate existing v1 clients.

Breaking changes require a new API version.

Protocol transport and message lifecycle are defined by
Timetable, not by this document.
```
