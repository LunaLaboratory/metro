# Addon manifest v2 / capability / grant 仕様（D32）

- 版: 1.1

- 状態: **A1 / A2 実装済み（2026-11-21）。A3 は実装済み・D31 official native の再承認待ち**
- 関連: `VRW.md` §7、`VRW-API.md`、`OFFICIAL-TRUST.md`、`METRO-API-V2.md`、`PACKAGE.md`
- 目的: `manifest = 2` / `api = 2` の schema、grant、CLI UX、`repo.apply` を実装可能な粒度で固定する。

---

## 1. 版の関係

| manifest | addon.api | 権限表現 | RPC | 状態 |
|---|---|---|---|---|
| `1` | `1` | `permissions = [...]` | MetroAPI v1 / Timetable v0.1 | 凍結。read-only |
| `2` | `2` | `[addon.capabilities] allow = [...]` | MetroAPI v2 / Timetable v0.1 | 新規 |

- `manifest = 2` で `permissions` を書いた場合は **検証エラー**。
- `manifest = 1` で `[addon.capabilities]` を書いた場合は **検証エラー**。
- `addon.api` と `manifest` の版は一致必須。
- 未知の capability は検証エラー。重複もエラー。
- `api = 2` でも `repo.read` / `worktree.read` は暗黙に許可される（read-only の基本権限）。

---

## 2. manifest = 2

```toml
manifest = 2

[package]
name = "example-tool"
version = "1.2.3"
description = "example addon"
license = "MIT"
compat.metro = ">=1.0.0, <2.0.0"

[addon]
api = 2
runtime = "exec"          # exec | node

[addon.capabilities]
allow = [
  "worktree.write",
  "worktree.delete",
  "repo.stage",
  "repo.commit",
]

[addon.native]
official = true            # optional。official key がないと無効

[addon.entry]
linux-x86_64 = "bin/example"
windows-x86_64 = "bin/example.exe"
linux-aarch64 = "bin/example"

[dependencies]
base = "^1.0"
```

### 2.1 検証規則

- `package.name` / `version` は既存の `validate_name` / semver。
- `addon.api = 2` は `manifest = 2` 必須。
- `runtime` は `exec` / `node`。
- `addon.entry` は map。値は相対パス、`..` / 絶対 / NUL / `.metro` 禁止。
- `addon.native.official = true` は D31 の official native profile。
- `repo.commit` は official key + digest allowlist がなければ install 時に拒否する。
- `dependencies` は既存の依存検査に従う。capability は継承しない。

### 2.2 capability

| 名前 | 意味 | 初期提供 |
|---|---|---|
| `worktree.write` | staging 経由の put / rename | signed + consent |
| `worktree.delete` | worktree の削除 | signed + consent |
| `repo.stage` | index 更新 | signed + consent |
| `repo.commit` | pinned line への commit | official-only |
| `repo.ref` | ref / tag 操作 | 未対応（エラー） |
| `repo.gc` | gc / prune | 未対応（エラー） |
| `net` | 外部通信 | 未対応（エラー） |

- `repo.read` / `worktree.read` は暗黙。
- `repo.commit` は `repo.stage` を包含しない。commit だけなら stage は不要だが、
  `repo.apply` で `stage: true` を指定する場合は `repo.stage` も必要。

---

## 3. grant

### 3.1 保存先

```text
.metro/addons/grants.toml
```

```toml
version = 1

[grants."example-tool"]
digest = "<BLAKE3 archive digest>"
version = "1.2.3"
key_id = "<16 hex>"
repo_id = "<line id>"
granted_by = "<user id>"
granted_on = "<device installation id>"
capabilities = ["worktree.write", "repo.stage"]
granted_ns = 123456789
```

- `digest` / `version` / `key_id` は install 済み package と一致必須。
- `repo_id` は repo の line id。repo を同一 device でコピーした場合は一致する。
- `granted_on` は device config の `installation_id`。別 device では再同意。
- `granted_by` は OS user（username + uid の hash）。別 user では再同意。
- grant ファイルは atomic write。破損時は全 grant 無効（fail closed）。
- `addon remove` / `addon revoke` / `key revoke` で削除または無効化。

### 3.2 grant の状態

| 状態 | 意味 |
|---|---|
| `none` | capability 要求なし |
| `granted` | digest / version / repo / user / device が一致 |
| `stale` | version / digest / repo / user / device のいずれかが不一致 |
| `revoked` | 明示 revoke / key revoke |
| `unknown` | grant ファイル破損・読取不能 |

`stale` / `revoked` / `unknown` は write を拒否する。

---

## 4. install / grant / run

### 4.1 install

```sh
metro addon install tool.maps
```

- capability がある場合、内容を表示して同意を求める。

```text
tool 1.2.3 requests:
  worktree.write   worktree のファイルを変更できます
  worktree.delete  worktree のファイルを削除できます
  repo.stage       index を更新できます
  repo.commit      現在の line に commit できます

Grant these capabilities? [y/N]
```

- 非対話で付与する場合:

```sh
metro addon install tool.maps --grant worktree.write,repo.stage
```

- `--yes` は install の確認だけを省略する。**RW は付与しない**。
- `--no-grant` は grant なしで install する。write は実行時に拒否。
- `repo.commit` は official-only。非 official では grant できない。

### 4.2 grant / revoke

```sh
metro addon grant <name> --capabilities worktree.write,worktree.delete
metro addon revoke <name>
metro addon revoke <name> --capability repo.stage
```

- `grant` は installed package の digest / version に対してのみ行う。
- capability の追加は再同意。削除は即時。
- `revoke` は grant を削除する。install 済み package は残るが write 不可。

### 4.3 run

```sh
metro addon run <name> [-- <args>...]
```

起動前検査:

1. package の存在 / digest / version
2. 署名 / trust / revoke
3. manifest / api の互換
4. grant の一致（write capability がある場合）
5. 展開ツリーの digest 再構築（write capability がある場合）
6. run 時の line id を pin
7. staging dir を private に作成

- 5 が失敗したら実行拒否。
- 6 の line が実行中に変わっても、commit は pin した line にだけ行う。
- `repo.commit` がない addon は line pin 不要。

### 4.4 apply / rollback

```sh
metro addon apply --rollback <txid> [--force]
```

- `repo.apply` の transaction id を指定して、退避した旧内容を戻す。
- rollback は worktree のみ。index / ref は変更しない。
- rollback も audit に記録する。

#### 4.4.1 crash 後の判定と `--list`（v1.1 / 2026-11-25）

```sh
metro addon apply --list [--json]
```

- marker は `preparing` → `applying` → `applied` と進む。
  - `preparing` は worktree 変更前。crash しても worktree は無傷。
  - `applying` は worktree 変更後。crash 時は rollback が必要。
- `applying` の marker が同一 line に残っている間、`add` / `commit` /
  `checkout` / `reset` / `merge` は `APPLY_CONFLICT` で拒否する（M-25）。
  rollback と読み取りは許可する。
- marker は `base_head` と、ref 更新直前に `commit_id` / `index_digest` を記録する。
- marker は適用後の content digest（`applied`）も記録する（M-22）。
- rollback の判定（M-26）:
  - `commit_id == ref.head` → commit は確定済み。worktree を戻さず `applied` にする。
  - `base_head == ref.head` → ref は動いていない。安全に worktree を戻す。
  - どちらでもない → `ROLLBACK_CONFLICT` で停止（推測で戻さない）。
- `--list` は txid / state / line / addon / commit_id を新しい順に表示する。
- rollback は適用後の digest と現在の worktree を比較し、ユーザーが編集していれば
  `ROLLBACK_CONFLICT` で停止する（M-22）。`--force` で上書きできる。
  digest を持たない旧 marker は従来どおり検証なしで戻す。

#### 4.4.2 backup の prune（M-24）

```sh
metro addon apply --prune [--keep-days <n>] [--json]
```

- 削除対象は `applied` / `rolled_back` / `failed` の marker のうち、
  `created_ns` が cutoff より古いものだけ。
- `preparing` / `applying` と、読めない marker は常に残す。
- 既定は **7 日**。`--keep-days 0` で即時削除。
- object store の GC とは別管理（`gc` は apply dir を触らない）。

---

## 5. `repo.apply`

```json
{
  "method": "repo.apply",
  "params": {
    "changes": [
      {"op": "put", "path": "src/a.txt", "staging": "a.txt"},
      {"op": "delete", "path": "src/b.txt"},
      {"op": "rename", "from": "src/c.txt", "to": "src/d.txt"}
    ],
    "stage": true,
    "commit": {"message": "update a and remove b"}
  }
}
```

### 5.1 capability 検査

| field | 必要 capability |
|---|---|
| `changes.put` / `changes.rename` | `worktree.write` |
| `changes.delete` | `worktree.delete` |
| `stage: true` | `repo.stage` |
| `commit` | `repo.commit` |

- 1 つでも未 grant なら全体拒否。
- `repo.commit` は pin された line のみ。
- `commit.sign` は addon から指定できない（host の設定に従う）。

### 5.2 データ保護

- 対象 path に unstaged 変更 / untracked file がある場合は全体拒否。
- 適用前に旧内容を `.metro/addons/apply/<txid>/` に退避。
- transaction marker を置く。
- crash 時は marker から部分適用を検出し、rollback 可能。
- 既存 file の mode は保持。mode 変更は不可。
- symlink / 特殊 file / `.metro` / `..` / 絶対 path を拒否。
- staging は private dir。`O_NOFOLLOW` 相当、サイズ上限、Windows reparse point 拒否。

### 5.3 timeout

- `repo.apply` の timeout は 300 秒。
- timeout 時は transaction を abort し、partial commit はしない。
- 長い処理は addon 側で分割して複数 `repo.apply` にする。

---

## 6. 表示

### 6.1 `addon list --json`

```json
{
  "addons": [
    {
      "name": "example-tool",
      "version": "1.2.3",
      "kind": "addon",
      "api": 2,
      "official": true,
      "capabilities_requested": ["worktree.write", "repo.stage"],
      "capabilities_granted": ["worktree.write", "repo.stage"],
      "grant_state": "granted"
    }
  ]
}
```

### 6.2 `addon verify`

```text
package example-tool 1.2.3
  profile official-native
  digest ...
  signer ... (alice)
  capabilities worktree.write, repo.stage
  grant granted
  result ok
```

### 6.3 `addon show`

- manifest / entry / platform / capabilities / grant / official key / dependency を表示。
- `--json` は上記を構造化して出す。

---

## 7. エラー

`repo.apply` / MetroAPI が `data.code` に入れる実装済みのコード。

| code | 意味 |
|---|---|
| `METHOD_NOT_FOUND` | 未定義の method |
| `INVALID_PARAMS` | 型・必須・未知 params・未知 capability・permissions と capabilities の併記 |
| `NOT_FOUND` | commit / line / path が存在しない |
| `RESOURCE_EXHAUSTED` | サイズ・件数の上限超過 |
| `STALE_CURSOR` | cursor が無効 |
| `INTERNAL_ERROR` | その他の内部エラー |
| `PERMISSION_DENIED` | grant なし / stale / revoked、capability 不足、official-only の `repo.commit` |
| `WORKTREE_DIRTY` | 対象が dirty / untracked |
| `STAGING_INVALID` | symlink / 特殊 file / 上限超過 |
| `APPLY_TIMEOUT` | 300 秒超過 |
| `ROLLBACK_MISSING` | txid が存在しない、または rollback 情報が壊れている |

エラーは Timetable の `error` として返し、`data.code` に上記を入れる。
`GRANT_STALE` / `OFFICIAL_REQUIRED` / `CAPABILITY_UNKNOWN` / `CAPABILITY_CONFLICT` /
`TREE_DIGEST_MISMATCH` という個別コードは**実装していない**。grant / official / capability の
失敗は `PERMISSION_DENIED` または `INVALID_PARAMS` に集約する。

---

## 8. SDK への影響

`@neko-makura/metro-addon-sdk` に追加:

- `Capability` 型
- `repo.apply` の request / response 型
- staging helper（`ctx.staging.path()` / `ctx.staging.write()`）
- `defineAddon({ capabilities })` の型
- `repo.commit` の line pin を意識した型

SDK の minor bump で提供する。既存 api=1 の API は変えない。

---

## 9. 受入テスト

1. `manifest = 2` + `permissions` を拒否。
2. `manifest = 1` + capabilities を拒否。
3. 未知 capability / 重複 capability を拒否。
4. grant なし / stale / revoked で write 拒否。
5. repo コピー（別 device）で再同意。
6. version / digest 変更で再同意。
7. 起動時 tree digest 不一致で実行拒否。
8. dirty / untracked 対象で全体拒否。
9. crash 後の rollback で旧内容が byte 一致。
10. path traversal / symlink / `.metro` / 予約名 / サイズ上限を拒否。
11. `repo.commit` が pin line 以外に書かない。
12. official でない `repo.commit` を拒否。
13. `addon list --json` の grant 状態が正しい。
14. api=1 addon が新 metro で従来通り動く。

## 変更履歴

- 2026-11-20: v1.0 初版。
- 2026-11-21: A1（`manifest = 2` / capability / grant / audit / `addon list`）を実装。
  `crates/metro-core/src/addon_grant.rs`、`metro-cli` の `addon install|grant|revoke|list|show`、
  api=2 の起動（`METRO_ADDON_API` / `METRO_ADDON_CAPABILITIES` / `METRO_ADDON_STAGING`）。
  `repo.commit` は official 未実装のため grant を拒否する。A2 / A3 は継続。
