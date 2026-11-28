# Official key set / official native profile 仕様（D31）

- 版: 1.1

- 状態: **実装済み（仕様 2026-11-19 / 現状 2026-11-29）**。
  project official key `59ccea9c60e3811d` を builtin に投入済み（0.3.6）。
  private key は repo 外（`.local/secrets/`）に置き、公開鍵だけを同梱する。
  addon fetch は `addon cache reflash --fetch` で有効。既定は cache-only。
- 関連: `VRW.md` §8、`ADDON-V2.md`、`DECISIONS.md` D31
- 目的: official native addon の鍵・digest allowlist・更新・失効を固定する。

---

## 1. 何を official と呼ぶか

official native addon は、次の **すべて** を満たす `.maps` だけを指す。

1. `manifest = 2` / `addon.api = 2`
2. `addon.runtime = "exec"`
3. `[addon.native] official = true`
4. 署名 key_id が **official key set** に含まれる
5. archive digest が **official allowlist** に含まれる
6. 完全一致する platform entry がある
7. ユーザーが D32 の capability に同意している

- `official = true` は自己申告であり、単独では何の権限も持たない。
- `.nmaps` 拡張子は使わない。`.maps` のみ。
- official でも `repo.commit` はユーザー同意が必須。

---

## 2. official key set

### 2.1 正本

- metro バイナリに **埋め込む**。
- 実装場所: `crates/metro-core/src/official_keys.rs`（生成ファイル）。
- リリース時に更新する。実行時にネットワーク取得しない。

```rust
pub struct OfficialKey {
    pub key_id: [u8; 8],
    pub public_key: [u8; 32],
    pub not_before: i64,
    pub not_after: Option<i64>,
    pub status: OfficialKeyStatus, // Active | Retired
}

pub const OFFICIAL_KEYS: &[OfficialKey] = &[ ... ];
```

- `key_id` は既存 `metro key` と同じ（公開鍵の BLAKE3 先頭 8 バイト、16 hex）。
- `not_before` / `not_after` は UNIX 秒。
- 期限切れ・Retired の鍵は新規 install を拒否する。既存 install の verify は警告。

### 2.2 テスト用 override

- 0.3.6 の builtin key set は project key 1 本。official allowlist は addon 公開時に追記する。
- `METRO_OFFICIAL_KEYS` は **debug/test build のみ**許可する。
- release build では無視する（または存在すれば起動エラー）。
- これによりテスト fixture で official key を差し替えられる。

### 2.3 ユーザー上書き

- 原則禁止。
- どうしても必要な enterprise 向けには、device config の
  `[official] key_set = "path"` を明示した場合だけ許可する。
- 上書き時は `status` / `addon verify` に `official-source = "override"` を表示する。
- 上書き key set は、埋め込み set を **置き換える**（追加ではない）。
- 上書きは利用者の責任であり、metro は公式サポートしない。

---

## 3. official allowlist

### 3.1 何を記録するか

```toml
# crates/metro-core/src/official_allowlist.toml（release に埋め込み）
version = 1

[[addons]]
name = "official-tool"
version = "1.2.3"
digest = "<BLAKE3 archive digest>"
platforms = ["linux-x86_64", "windows-x86_64", "linux-aarch64"]
```

- `digest` は `.maps` 全体の BLAKE3。
- allowlist にない digest は `repo.commit` を許可しない。
- allowlist は release ごとに更新する。実行時ネットワーク取得はしない。

### 3.2 なぜ key だけでなく digest も固定するか

- official key が侵害された場合の影響を、allowlist 済みの版に限定する。
- key だけだと、侵害後に任意の native binary を署名できてしまう。
- digest 固定は更新コストが高いが、`repo.commit` のような高リスク capability には必要。

---

## 4. 更新・ローテーション

### 4.1 通常更新

1. 新しい official key を生成する。
2. `not_before` を未来にし、現行 key と overlap させる。
3. metro リリースに新しい `OFFICIAL_KEYS` を同梱する。
4. 新しい addon は新 key で署名する。
5. 旧 key は `not_after` まで verify を許可し、その後 Retired。

### 4.2 緊急失効

- 新しい metro リリースで該当 key を削除または `Retired` にする。
- 既存バイナリは古い key を信頼し続けるため、**オフライン失効には限界がある**。
- 端末単位の緊急失効は `metro official revoke <key_id>` で行う。

```sh
metro official revoke <key_id> --reason "compromised"
```

- 失効は device config の `official-revocations.toml` に保存する。
- 失効した key の addon は install / run / verify で拒否する。
- 失効は取り消せない（再 trust は不可）。

---

## 5. CLI

```sh
metro official list [--json]
metro official verify <file.maps> [--json]
metro official revoke <key_id> [--reason <text>]
metro official allowlist [--json]
```

### 5.1 `official list`

```text
key_id            status   not_before            not_after
0123456789abcdef  active   2026-01-01T00:00:00Z  -
fedcba9876543210  retired  2025-01-01T00:00:00Z  2026-01-01T00:00:00Z
```

### 5.2 `official verify`

- 署名 key が official set にあるか
- key が期限内か
- digest が allowlist にあるか
- platform が完全一致するか
- 結果を `profile = "official-native"` として表示

### 5.3 `official revoke`

- 対話確認を必須にする（`--yes` 不可）。
- 失効後は `official list` に `revoked` と表示する。

---

## 6. 失敗時の扱い

| 事象 | 挙動 |
|---|---|
| official key set が空 | `repo.commit` を許可しない（fail closed） |
| key が期限切れ | install / run を拒否 |
| key が revoked | install / run を拒否 |
| digest が allowlist にない | `repo.commit` を拒否 |
| platform が完全一致しない | install / run を拒否 |
| `official = true` だが key が official でない | 通常 addon として扱う。`repo.commit` は拒否 |
| 展開ツリーが registry と不一致 | run を拒否 |
| allowlist ファイルが壊れている | 全 official を無効化（fail closed） |

---

## 7. 脅威モデル

- official key の侵害: digest allowlist により、既知の版以外への影響を限定する。
- 署名鍵の誤用: `repo.commit` はユーザー同意必須。
- オフライン失効: 新リリースまたは端末 revoke まで旧バイナリは信頼する。限界を明記する。
- ユーザー override: 明示設定のみ。`status` に表示する。
- supply chain: official allowlist は release に同梱し、release 自体の署名／配布経路を別途守る。

---

## 8. 受入テスト

1. official key で署名した `.maps` が `official verify` を通る。
2. 非 official key は `repo.commit` を拒否する。
3. allowlist 外の digest は `repo.commit` を拒否する。
4. 期限切れ / revoked key を拒否する。
5. platform 不一致を拒否する。
6. official key set が空なら fail closed。
7. `official revoke` が device config に永続化される。
8. release build では `METRO_OFFICIAL_KEYS` を無視する。
9. 展開ツリー改ざんを run 時に検出する。
10. `official list` / `verify` の JSON が安定している。

## 9. 実装状況（v1.1 / 2026-11-21）

- `metro official revoke <key_id> [--reason <text>] [--json]` を実装。
  - `DeviceConfig::official_revocations` に追記し、同じ key の再実行は冪等。
  - `verify_official` が device revoke を確認し、`key_revoked` を返す。
  - device config が壊れている場合は official を fail closed にする。
- `metro official list --json` に `revoked` を追加。
- `METRO_OFFICIAL_ALLOWLIST`（debug/test build のみ）を追加。
  release build は無視する。allowlist の正本は引き続き埋め込み TOML。
- `addon build --json` / `addon show --json` に `archive_digest` を追加。
- `verify/specs/v0_3_official.py` を追加。key / digest / platform / empty /
  corrupt allowlist / device revoke / official `repo.commit` の 40 checks。
- `v0.3-official` は debug binary で実行し、CI に組み込む。

## 変更履歴

- 2026-11-20: v1.0 初版。
- 2026-11-21: v1.1 実装状況（revoke / allowlist override / verify spec）を追記。
