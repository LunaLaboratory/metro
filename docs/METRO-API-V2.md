# MetroAPI v2 仕様（write / capability）

- 版: 1.3

- 状態: **実装済み（`repo.apply` / `repo.blob` / `repo.diff_page`）**
- 関連: `METRO-API.md`（v1、凍結）、`TIMETABLE.md`（v0.1）、`ADDON-V2.md`、`VRW-API.md`
- 目的: `addon.api = 2` の write メソッド、capability、長い `repo.apply` を v1 と分離して固定する。

---

## 1. 版の関係

| addon.api | MetroAPI | Timetable | 権限 |
|---|---|---|---|
| `1` | v1 | v0.1 | read-only |
| `2` | **v2** | v0.1 | read + capability write |

- **Timetable は v0.1 のまま**。envelope / ID / JSONL / progress / shutdown は変えない。
- `addon.api = 2` は `METRO_ADDON_API=2` で起動する。
- `addon.run` の params も `api: 2` / `protocol: "timetable/0.1"`。
- MetroAPI v1 は凍結。v1 の method / params / result は v2 でもそのまま使える。
- write は MetroAPI v2 の新 method として追加する。v1 の意味は変えない。

```text
Timetable: 0.1
MetroAPI: 2
```

---

## 2. version negotiation

- `manifest = 2` / `addon.api = 2` の addon は MetroAPI v2 で起動する。
- v2 の read methods は v1 と同一。
- `addon.api = 1` の addon は従来どおり v1。
- Metro は `METRO_ADDON_API=2` と `addon.run.params.api=2` の両方を検査し、不一致は protocol error。
- v2 の write method は grant がないと `PERMISSION_DENIED`。
- v1 addon が v2 write method を呼んでも `PERMISSION_DENIED`（api=1 は write 不可）。

起動時の環境変数:

| 変数 | 値 |
|---|---|
| `METRO_ADDON_API` | `1` / `2` |
| `METRO_ADDON_PROTOCOL` | `timetable/0.1` |
| `METRO_REPO_ROOT` | repo root |
| `METRO_ADDON_CAPABILITIES` | grant 済み capability の comma-separated |
| `METRO_ADDON_STAGING` | write capability がある場合のみ private staging dir |

---

## 3. v1 から継承する methods

以下は v1 と同一。v2 でも変更しない。

- `repo.head`
- `repo.log`
- `repo.show`
- `repo.status`
- `repo.diff`
- `repo.tags`
- `repo.lines`
- `worktree.read`

`MetroAPI v1` の params / result / pagination / error / size limit は `docs/METRO-API.md` を正とする。

---

## 4. write methods

### 4.1 `repo.apply`

worktree / index / commit を 1 transaction で適用する。

params:

```json
{
  "changes": [
    {"op": "put", "path": "src/a.txt", "staging": "a.txt"},
    {"op": "delete", "path": "src/b.txt"},
    {"op": "rename", "from": "src/c.txt", "to": "src/d.txt"}
  ],
  "stage": true,
  "commit": {"message": "update a and remove b"}
}
```

| field | 型 | 必須 | 意味 |
|---|---|---|---|
| `changes` | array | いいえ | worktree 変更 |
| `changes[].op` | `put` / `delete` / `rename` | はい | 操作 |
| `changes[].path` | string | put/delete | worktree 相対 path |
| `changes[].staging` | string | put | staging dir 相対 path |
| `changes[].from` | string | rename | 移動元 |
| `changes[].to` | string | rename | 移動先 |
| `stage` | bool | いいえ | index 更新 |
| `commit` | object | いいえ | commit 作成 |
| `commit.message` | string | はい | commit message |
| `commit.sign` | string | いいえ | 将来用。初期版は無視または拒否 |

result:

```json
{
  "changed": ["src/a.txt", "src/b.txt"],
  "staged": true,
  "commit": "b3:...",
  "line": "central",
  "txid": "01J..."
}
```

- `changed` は実際に変更した path。
- `commit` は commit を作成した場合のみ。
- `line` は pin された line。
- `txid` は rollback 用。

capability:

| 指定 | 必要 capability |
|---|---|
| `changes.put` / `changes.rename` | `worktree.write` |
| `changes.delete` | `worktree.delete` |
| `stage: true` | `repo.stage` |
| `commit` | `repo.commit` |

- 1 つでも未 grant なら全体拒否。
- `commit` は run 開始時に pin した line のみ。
- `repo.commit` は official-only（D31 / `OFFICIAL-TRUST.md`）。

### 4.2 追加しない methods（初期 v2）

- `repo.ref`
- `repo.gc`
- `repo.checkout`
- `repo.merge`
- `net`
- 任意の object / ref / lock 直接操作

これらは `METHOD_NOT_FOUND` または `PERMISSION_DENIED`。

---

## 5. 長い `repo.apply` と timeout

### 5.1 制約

- `repo.apply` は 100k files で 300 秒を超え得る。
- Timetable v0.1 の `addon.run` は 30 秒で kill する。
- ただし `addon.progress phase:"running"` を受けるたびに deadline を延長する
  （既存実装の挙動）。
- Metro 側の `repo.apply` handler 自体は 300 秒で打ち切る。

### 5.2 必須の heartbeat

SDK / addon は `repo.apply` の待機中、**10 秒以内ごとに** `addon.progress phase:"running"` を送る。

```json
{"type":"notification","method":"addon.progress","params":{"phase":"running","progress":40}}
```

- `progress` は 0–100 の任意。
- heartbeat が 30 秒途切れると `addon.run` timeout で kill。
- `phase:"started"` は起動時に 1 回だけ。`running` は何度でも可。

### 5.3 SDK

`@neko-makura/metro-addon-sdk` の `repo.apply` helper は、
待機中に自動で heartbeat を送る。addon 作者が手動で送る必要はない。

- `METRO_ADDON_API=2` のときだけ write helper を公開。
- `api=1` の SDK は write helper を持たない。

### 5.4 Timetable の版

- **Timetable v0.2 は作らない。**
- 既存の `addon.progress` / deadline 延長で足りる。
- 変更するのは MetroAPI の method と SDK の挙動だけ。

---

## 6. staging

- host は起動時に `METRO_ADDON_STAGING` を渡す。
- addon は staging 内だけを直接書ける。
- `repo.apply` の `staging` は staging dir 相対。
- staging の検証・上限・symlink 拒否は host が行う（`ADDON-V2.md` §5）。
- staging は repo の外の private dir。

---

## 7. error

MetroAPI v2 が `data.code` に入れる実装済みのコード。

| code | 意味 |
|---|---|
| `PERMISSION_DENIED` | grant なし / stale / revoked、capability 不足、official-only の `repo.commit` |
| `INVALID_PARAMS` | 未知 capability、permissions と capabilities の併記、型・必須・未知 params |
| `WORKTREE_DIRTY` | 対象が dirty / untracked |
| `STAGING_INVALID` | symlink / 特殊 file / 上限超過 |
| `APPLY_TIMEOUT` | 300 秒超過 |
| `ROLLBACK_MISSING` | txid が存在しない、または rollback 情報が壊れている |
| `NOT_FOUND` | commit / line / path が存在しない |
| `RESOURCE_EXHAUSTED` | サイズ・件数の上限超過 |
| `INTERNAL_ERROR` | その他の内部エラー |

- `data.code` に入れる。
- `message` は診断用。v2 で固定しない。
- `PERMISSION_DENIED` はどの capability が不足したかを `data.capability` に入れる。
- `GRANT_STALE` / `OFFICIAL_REQUIRED` / `CAPABILITY_UNKNOWN` / `CAPABILITY_CONFLICT` /
  `TREE_DIGEST_MISMATCH` という個別コードは実装していない。上表のコードに集約する。

---

## 8. 例

### 8.1 put + stage + commit

```json
{"type":"request","id":"m-1","method":"repo.apply","params":{
  "changes":[{"op":"put","path":"a.txt","staging":"a.txt"}],
  "stage":true,
  "commit":{"message":"add a"}
}}
```

```json
{"type":"response","id":"m-1","result":{
  "changed":["a.txt"],
  "staged":true,
  "commit":"b3:...",
  "line":"central",
  "txid":"01J..."
}}
```

### 8.2 失敗

```json
{"type":"response","id":"m-2","error":{
  "code":"PERMISSION_DENIED",
  "message":"missing capability: worktree.delete",
  "data":{"capability":"worktree.delete"}
}}
```

---

## 9. 受入テスト

1. `addon.api=2` で `METRO_ADDON_API=2` が渡る。
2. `addon.api=1` は v1 のまま。write method を拒否。
3. v2 read methods が v1 と同一結果。
4. `repo.apply` が capability なしで全体拒否。
5. `worktree.delete` なしの delete を拒否。
6. `repo.commit` が pin line 以外に書かない。
7. 100k apply で heartbeat により 30 秒 kill を避ける。
8. 300 秒で `APPLY_TIMEOUT`。
9. SDK が heartbeat を自動送信する。
10. Timetable v0.1 の既存テストが green（envelope 不変）。

## 10. repo.apply の原子性（v1.1 / 2026-11-25）

`repo.apply` の worktree / index / commit を **1 つの line lock** で行うようにした
（M-20 / M-23）。

- worktree 変更、index の組み立て、commit を同じ transaction 内で実行する。
- index はメモリ上で組み立て、`index.next` → ref CAS → rename の
  commit プロトコルでのみ永続化する。
- したがって **commit が失敗した場合、index には staged 変更が残らない**。
  worktree は既存どおり backup から復元する。
- `stage = true` で `commit` なしの場合は、同じ transaction の最後に index を
  1 回だけ書く。
- 失敗時の `index.next` は recovery が「ref と一致しない next」として破棄する
  （index は保持される）。
- marker は `base_head` / `commit_id` / `index_digest` を記録する（M-26）。
  `applying` の marker がある間は同一 line の変更系を `APPLY_CONFLICT` で拒否し、
  `metro addon apply --list` と `--rollback` で復旧する（M-25）。

追加のエラー:

| code | 意味 |
|---|---|
| `APPLY_CONFLICT`（既存） | index の基準が ref とずれている場合も返す。ユーザーは `metro fsck --rebuild-index` が必要 |

## 11. v2 read additions（v1.2 / 2026-11-25）

v1 の read 契約は凍結したまま、`addon.api = 2` に次の read を追加する（M-3 / M-4）。
v1 の addon が呼ぶと `METHOD_NOT_FOUND` になる。

### 11.1 `repo.blob`

```json
{"revision":"HEAD","path":"src/a.txt","offset":0,"max_bytes":65536}
```

| field | 型 | 必須 | 意味 |
|---|---|---|---|
| `revision` | string | はい | `HEAD` / full commit id / tag / line |
| `path` | string | はい | その revision の tree 内の相対 path |
| `offset` | number | いいえ | 読み始め（既定 0） |
| `max_bytes` | number | いいえ | 1〜716800（既定 65536） |

result:

```json
{
  "revision": "b3:...",
  "path": "src/a.txt",
  "blob": "b3:...",
  "offset": 0,
  "data": "aGVsbG8K",
  "bytes_read": 6,
  "total_bytes": 6,
  "truncated": false
}
```

- `data` は base64。`worktree.read` と同じ paging 規則。
- path は **revision の tree** で解決する（worktree ではない）。
- 存在しない path / 未知の revision は `NOT_FOUND`。

### 11.2 `repo.diff_page`

```json
{"base":"HEAD","target":"worktree","max_bytes":65536,"cursor":null}
```

- `base` / `target` / `path` / `context` は `repo.diff` と同じ。
- `max_bytes` は 1〜524288（既定 65536）。
- `cursor` は opaque。前ページの `next_cursor` を渡す。

result:

```json
{
  "format": "unified",
  "diff": "...",
  "bytes": 65536,
  "truncated": true,
  "next_cursor": "m1.diff.<token>.<offset>"
}
```

- 最初の呼び出しで diff 全体を snapshot し、以降は byte offset で切り出す。
- snapshot の上限は 8 MiB。超える場合は `RESOURCE_EXHAUSTED`。
- ref / index が変わると `STALE_CURSOR`。
- `repo.diff` の 700 KiB 上限と意味は変えない。

## 12. 読み取りの一貫性（M-8 / 2026-11-25）

- `worktree.read` / `repo.status` / `repo.diff`（target = `index` / `worktree`）は
  **live** である。実行中に外部プロセスが worktree / index / ref を変えると見える。
- line pin は **commit 先**を固定するだけで、読み取り view は固定しない。
- 安定した snapshot が必要な addon は、開始時に `repo.head` の commit を控え、
  次の 2 つで読む:
  - `repo.blob(revision, path)`（M-3）
  - `repo.diff` の `target: "commit"` + `to`（v2）

```json
{"base":"<commit>","target":"commit","to":"<commit>","path":"src/a.txt"}
```

- `target: "commit"` は **v2 のみ**。v1 addon が呼ぶと `METHOD_NOT_FOUND`。
- `to` は `target: "commit"` のとき必須。それ以外で指定すると `INVALID_PARAMS`。
- 既存の `repo.diff`（index / worktree）の意味は変えない。

## 変更履歴

- 2026-11-20: v1.0 初版。
- 2026-11-25: v1.1 §10 に `repo.apply` の単一トランザクション化（M-20 / M-23）を追記。
- 2026-11-25: v1.2 §11 に `repo.blob` / `repo.diff_page` を追記。
- 2026-11-25: v1.3 §12 に live / snapshot の読み取り規約と `repo.diff` target `commit` を追記。
