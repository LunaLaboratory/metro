# Timetable v0.1

- 状態: 2026-11-18 凍結（startup 通知を含む）
- 対象: Metro ↔ Addon の stdio RPC
- 関連: `docs/PACKAGE.md`（D23） / `docs/METRO-API.md` / `.maps` /
  `@neko-makura/metro-addon-sdk`

---

## 1. 責務分離

| 層 | 責務 |
|---|---|
| Timetable | 通信形式、メッセージ種別、ID、タイムアウト、並行性、ライフサイクル |
| MetroAPI | Method、params / result、権限 |
| SDK | Timetable の通信処理、MetroAPI の型・クライアント |

Timetable と MetroAPI のバージョンは独立。

```text
Timetable: timetable/0.1
MetroAPI: 1 / 2
```

- MetroAPI v2（write）も **Timetable v0.1 のまま**使う。envelope / ID / JSONL は変えない。
- `addon.api = 2` は `METRO_ADDON_API=2` で起動する。
- `repo.apply` のような長い処理は、SDK が `addon.progress phase:"running"` を
  10 秒以内ごとに送り、`addon.run` の 30 秒 deadline を延長する。
- Timetable v0.2 は作らない。

## 2. Timetable v0.1

### 2.1 Transport / Framing

- stdio
- stdin: 受信
- stdout: Timetable 専用
- stderr: 診断ログ
- UTF-8 JSONL、LF 区切り
- CRLF は拒否
- 空行は受信側で無視。送信側は出力しない
- 1 メッセージ = 1 MiB（UTF-8、LF 除く）
- BOM、コメント、末尾カンマ、NaN、Infinity、重複キーは不正
- stdout に Timetable 以外の出力が混ざったら Metro が protocol error として終了

### 2.2 Message types

v0.1 は 4 種類。

| type | 用途 |
|---|---|
| `request` | 応答が必要な要求 |
| `response` | 正常応答 |
| `error` | 異常応答 |
| `notification` | 応答不要の通知 |

ACK / cancellation は v0.2 以降。

### 2.3 Request / Response / Error / Notification

Request:

```json
{"type":"request","id":"a-1","method":"repo.head","params":{}}
```

Response:

```json
{"type":"response","id":"a-1","result":{"head":"b3:...","line":"central"}}
```

Error:

```json
{"type":"error","id":"a-1","error":{"code":"METHOD_NOT_FOUND","message":"Unknown method"}}
```

Notification:

```json
{"type":"notification","method":"addon.progress","params":{"phase":"running","progress":50}}
```

- `params` は object
- `result` は object
- `error` は object
- `error.data` は object のみ。秘密情報禁止

### 2.4 ID

- string
- 最大 64 バイト
- prefix:
  - Metro: `m-`
  - Addon: `a-`
- 同一送信元で処理中 ID を重複させない
- 対応する Request が無い Response / Error は `PROTOCOL_UNKNOWN_ID`

### 2.5 Lifecycle

Metro が起動後に `addon.run` を 1 回送る。

```json
{
  "type":"request",
  "id":"m-1",
  "method":"addon.run",
  "params":{
    "api":1,
    "protocol":"timetable/0.1",
    "args":[]
  }
}
```

- `args` は `string[]`
- `api` / `protocol` の正は `addon.run` の params
- 環境変数は補助。値が違う場合は `addon.run` を優先
- `addon.run` は handler 完了まで待つ
- handler 中も Addon は `repo.*` / `worktree.read` を呼べる
- `addon.run` の重複は protocol error
- `addon.run` 前の通常 API 呼び出しは `METHOD_NOT_ALLOWED`
- 正常応答は `{"ok":true}`

`addon.run` を受信した Addon は、handler の本処理を開始する前に
`addon.progress` の `phase: "started"` を 1 回だけ送る。

```json
{"type":"notification","method":"addon.progress","params":{"phase":"started"}}
```

- `phase: "started"` は 1 回のみ
- Metro はこれを受信するまで 5 秒 startup timeout を適用する
- 受信後は `addon.run` の 30 秒 timeout に移行する
- 5 秒以内に通知が無ければ Metro は Addon を終了する
- handler の実行結果は従来どおり Response または Error で返す

終了:

```json
{"type":"notification","method":"addon.shutdown","params":{}}
```

- Metro は shutdown 後、新規要求を受け付けない
- 処理中の要求は終了対象
- 応答可能な要求には `SHUTTING_DOWN`
- 2 秒待ち、終了しなければ kill

### 2.6 Timeout

| Timeout | 対象 | 動作 |
|---:|---|---|
| 5 秒 | プロセス起動。`addon.progress phase:"started"` の受信まで | 失敗なら kill |
| 30 秒 | `addon.run` の handler 完了まで | 失敗なら kill |
| 30 秒 | 通常 Request | 失敗なら kill |
| 2 秒 | shutdown 後の終了待ち | kill |

- startup timeout と handler timeout は異なる障害を検出するため統合しない
- startup 完了条件は `addon.progress phase:"started"` の受信
- `phase: "started"` は 1 回だけ。2 回目は protocol error

### 2.7 Error categories

| Category | 例 | 動作 |
|---|---|---|
| Protocol Error | 不正 JSON、未知 ID、サイズ超過、重複 ID | 応答なし、stderr、終了 |
| Method Error | 未定義 Method、権限不足、不正 params | Error Response、継続 |
| Runtime Failure | Request timeout、プロセス異常終了 | セッション終了、必要なら kill |

- `PROTOCOL_*` は診断コード。Error envelope の `code` には使わない
- `TIMEOUT` は Addon handler が自発的に返す Method Error として残してよい
- Metro の Request timeout は Runtime Failure で、応答は返らない

Error codes:

```text
METHOD_NOT_FOUND
METHOD_NOT_ALLOWED
INVALID_PARAMS
PERMISSION_DENIED
RESOURCE_EXHAUSTED
TIMEOUT
SHUTTING_DOWN
INTERNAL_ERROR
```

Protocol diagnostics:

```text
PROTOCOL_INVALID_JSON
PROTOCOL_INVALID_MESSAGE
PROTOCOL_UNKNOWN_TYPE
PROTOCOL_DUPLICATE_ID
PROTOCOL_UNKNOWN_ID
PROTOCOL_TOO_LARGE
```

### 2.8 Concurrency

- Metro → Addon: Addon 側で複数 Request を管理可能
- Addon → Metro: Metro 側で直列処理
- outstanding 64 / direction
- queue 256
- 超過は `RESOURCE_EXHAUSTED`
- stdout 書き込みは SDK 内で直列化

### 2.9 Notification allowlist

| Method | Direction | 制限 |
|---|---|---|
| `addon.progress` | Addon → Metro | 10 回/秒。`phase: "started"` は 1 回のみ |
| `addon.shutdown` | Metro → Addon | 終了時のみ |

`addon.progress` の `phase` は定義済みの値のみ許可する。

| phase | 用途 |
|---|---|
| `started` | `addon.run` 受信直後。startup timeout の解除 |
| `running` | 実行中の任意の進捗通知。`progress` 0〜100 を任意で持つ |

未知 Notification は protocol error。

### 2.10 Shutdown

- 新規要求の受付を停止
- 処理中の要求は終了処理の対象
- 応答可能な要求には `SHUTTING_DOWN`
- 2 秒以内に終了しなければ Metro が kill

## 3. MetroAPI v1

### 3.1 確定

`repo.head`

Result:

```json
{
  "head": "b3:...",
  "line": "central"
}
```

- `revision` は使わない
- Timetable の Response は共通 envelope
- Method 固有の結果は MetroAPI で定義

### 3.2 権限

| 権限 | Method |
|---|---|
| `repo.read` | `repo.head` / `repo.log` / `repo.show` / `repo.status` / `repo.diff` / `repo.tags` / `repo.lines` |
| `worktree.read` | `worktree.read` |

- default deny
- `repo.write` / net は v1 では不許可
- `.metro` 内部、鍵、trust、audit、lock、store は公開しない

### 3.3 worktree.read

Request:

```json
{
  "path":"src/a.ts",
  "offset":0,
  "max_bytes":65536
}
```

Result:

```json
{
  "path":"src/a.ts",
  "data_base64":"SGVsbG8=",
  "size":12345,
  "truncated":false
}
```

- 既定 `max_bytes` = 64 KiB
- 最大は 700 KiB 程度、または最終シリアライズ後 1 MiB 以下を検証
- Base64 + envelope の overhead を考慮
- `offset` は 0 以上、`size` 以下
- `truncated` は `offset + len < size`
- バイナリは Base64
- パスは正規化、symlink / reparse point / `.metro` を拒否

### 3.4 v1 凍結

MetroAPI v1 は `docs/METRO-API.md` で凍結済み。

- `repo.head/log/show/status/diff/tags/lines`
- `worktree.read`
- 共通ページング（`limit` / opaque `cursor`）
- Revision 規則
- エラーコード（`STALE_CURSOR` を含む）
- サイズ上限
- `repo.diff` は `target: index|worktree` の unified diff

本文書では Timetable との境界だけを扱う。Method schema は
`docs/METRO-API.md` を正とする。

## 4. SDK への反映

- `id` は string、`m-` / `a-` prefix
- `type` フィールド必須
- ACK / cancellation 非対応
- 1 MiB 上限
- `addon.run` / `addon.shutdown`
- `args: string[]`
- 双方向受信ループ
- `addon.run` 待ちでも受信を止めない
- stdout 書き込み直列化
- `addon.progress` 10 回/秒。`phase: "started"` は 1 回のみ
- startup 完了は `addon.progress phase:"started"` の受信
- `worktree.read` は offset / max_bytes / truncated
- Protocol Error は終了、Method Error は応答して継続
- Runtime Failure はセッション終了

## 5. Metro 実装上の必須条件

`addon.run` の応答待ちと Addon からの Request 処理を分離する。

- 入力ストリームの受信・解析は継続
- Addon からの Request は直列ディスパッチ
- Metro からの Request の pending は独立管理
- `addon.run` 完了待ちの間も受信を停止しない
- これを守らないと、`addon.run` が `repo.head` を待ち、Metro が
  `addon.run` を待つデッドロックになる

## 6. 残タスク

1. ~~Timetable を `docs/TIMETABLE.md` に配置~~（2026-11-18 完了）
2. ~~SDK 実装資料を `docs/METRO-API.md` に合わせて更新~~（2026-11-18 完了）
3. ~~SDK 実装~~（`sdk/`、2026-11-19）
4. Metro 本体の addon cache / index を `addon run` に統合（`metro-core::addon_cache` /
   `addon_index` は実装済み）
5. `.maps` の生成・署名と package registry の URL 取得（P4 以降）
