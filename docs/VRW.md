# VRW / unsafe / addon capability 仕様（D30–D33）

- 状態: **仕様決定済み（2026-11-19）。実装前**
- 関連: `DECISIONS.md` D23 / D30–D33、`PACKAGE.md`、`BENCHMARK.md`、`METRO-API.md`、`TIMETABLE.md`
- 目的: 機能追加を止め、書き込み経路の最適化・安全性・拡張性を 1 つの設計に固定する。

---

## 1. 決定一覧

| ID | 決定 | 要約 |
|---|---|---|
| D30 | `durability.mode = "unsafe"` | ベンチ専用。fsync と一部再検証を省略 |
| D31 | official native `.maps` profile | `.nmaps` は新形式にせず `.maps` の制約付きプロファイル |
| D32 | addon capability grant（D23 改訂） | api=2 で write capability を明示・同意・host 経由で許可 |
| D33 | `metro-vrw` 完全分割 | repo / worktree の write をすべて VRW に集約 |

---

## 2. 非目的

- 読み取りまで VRW に通す VFS にはしない。
- addon に `.metro` の store / ref / lock / config を直接触らせない。
- `.nmaps` を新しいコンテナ形式にしない。
- OS レベルの sandbox を D33 に含めない（別決議）。
- unsafe を既定にしない。CI は critical のみ。

---

## 3. レイヤ構成（D33）

```text
metro-domain / metro-format
        ↑
metro-storage        物理レイアウトの読み取り、object / pack reader、decode
        ↑
metro-vrw            すべての repo / worktree write、lock、durability、capability、audit
        ↑
metro-core           add / commit / checkout / merge / reset / gc などの意味論
        ↑
metro-cli / daemon / addon RPC
```

### 3.1 責務

| 層 | 責務 | 持たないもの |
|---|---|---|
| `metro-storage` | object / pack の読み取り、layout、decode、検証用 reader | repo / worktree の write、lock、audit、capability |
| `metro-vrw` | write transaction、atomic write、lock、fsync policy、path 検証、audit、addon staging/apply | VCS の意味論（commit の作り方など） |
| `metro-core` | commit / tree / index / checkout / merge / gc の意味論 | 生のファイル write |
| `metro-cli` | 引数、表示、addon 起動 | 生の repo write |

### 3.2 crate 構成

```text
crates/metro-domain
crates/metro-format
crates/metro-storage     # read-only physical layer を目標
crates/metro-vrw         # 新規。完全分割
crates/metro-core
crates/metro-cli
```

- `metro-core` は `metro-vrw` に依存する。
- `metro-vrw` は `metro-storage` の reader / layout に依存する。
- `metro-storage` は `metro-vrw` に依存しない。
- device config / keys / addon cache / official index cache は repo write ではないため VRW の対象外。
  必要なら別の `DeviceStore` に分ける。

### 3.3 「完全分割」の意味

- object write、pack write、ref / index / repo config の atomic write、worktree write、
  lock、audit write は `metro-vrw` に移す。
- `metro-storage` は read-only の物理層にする。
- `metro-core` から `std::fs` の write 系 API を直接呼ばない。
- 例外は device-scope（鍵、device config、cache）と、`.maps` の build / install など
  repo 外のファイル操作。

> Rust の `pub(crate)` は crate を跨げないため、移行期は `#[doc(hidden)]` と
> `scripts/check-write-boundary.sh` で境界を検査する。最終的には write 関数を
> `metro-vrw` に移し、`metro-storage` から write API を消す。

---

## 4. VRW API

### 4.1 公開 API

```rust
pub struct Vrw { /* ... */ }

pub enum Actor {
    Core,
    Cli,
    Addon(AddonIdentity),
}

pub struct Policy {
    pub durability: Durability,       // Critical | Unsafe
    pub commit_verification: bool,
    pub pack_verification: bool,
}

pub enum Durability {
    Critical,
    Unsafe,
}

pub struct WriteRequest {
    pub changes: Vec<Change>,
    pub stage: bool,
    pub commit: Option<CommitRequest>,
    pub pack: Option<PackRequest>,
}

pub struct Change {
    pub op: ChangeOp,                 // Put | Delete | Rename
    pub path: PathBuf,
    pub staging: Option<PathBuf>,
    pub from: Option<PathBuf>,
}

pub struct WriteOutcome {
    pub changed: Vec<PathBuf>,
    pub commit: Option<CommitId>,
    pub warnings: Vec<String>,
}

impl Vrw {
    pub fn open(repo: &Path, policy: Policy) -> Result<Self>;
    pub fn apply(&self, actor: Actor, request: WriteRequest) -> Result<WriteOutcome>;
    pub fn write_objects(&self, actor: Actor, objects: &[Object]) -> Result<Vec<ObjectId>>;
    pub fn update_ref(&self, actor: Actor, update: RefUpdate) -> Result<()>;
}
```

- API は小さく保つ。read は VRW の公開 API にしない。
- `Actor::Core` は capability 検査を bypass するが、durability / audit / path 検証は通す。
- `Actor::Addon` は grant を検査する。
- `Actor::Cli` は core と同じ権限だが audit に actor を残す。

### 4.2 Backend

```rust
enum Backend {
    Critical,
    Unsafe,
    Fault(FaultPlan),
    Memory,
}
```

- ホットパスで trait object を使わない。
- `Critical` / `Unsafe` は同じコードを通し、policy だけで分岐する。
- `Fault` / `Memory` はテスト用。
- 将来の sandbox backend は別 enum variant として追加できる。

### 4.3 read

- `repo.head` / `log` / `show` / `status` / `diff` / `tags` / `lines` は
  既存の reader / core を使う。
- `fsck` の読み取り検証も VRW を通さない。
- VRW は write の直前・直後の検証に必要な read だけを持つ。

---

## 5. Transaction

### 5.1 順序

```text
1. request の構文・capability・path・staging を検証
2. repo-wide lock を取得
3. lock 後に状態を再検証（TOCTOU）
4. worktree を temp + rename で反映
5. index を更新
6. commit を作成
7. ref を atomic に更新
8. audit を記録
9. unlock
```

### 5.2 原子性

- object / pack / ref / index は atomic write。
- worktree は per-file temp + rename。完全 rollback はしない。
- index / ref は最後に更新する。
- 失敗時は `status` で差分が見え、`checkout` で修復できる。
- lock timeout は `REPO_BUSY`。
- addon の `repo.apply` も同じ transaction を通る。

---

## 6. Durability（D30 unsafe）

### 6.1 設定

```toml
# .metro/config.toml
[durability]
mode = "critical"   # default
# mode = "unsafe"   # benchmark / presentation only
```

- 既定は `critical`。
- `unsafe` は repo config に明示した場合だけ有効。
- 環境変数による暗黙の上書きは禁止。
- 有効化は `metro init --durability unsafe` または config の手動編集。
- `status --json` に `"durability":"unsafe"` を出す。
- `fsck` と `commit` は unsafe の warning を出す。
- CI は critical のみ。unsafe はベンチ専用。

### 6.2 unsafe が省略するもの

- object temp file の `sync_all`
- object / ref / index / repo config / registry の directory fsync
- pack の file / directory fsync
- checkout の directory fsync
- audit の fsync
- commit 時の object 存在・型の再検証（D15 の緩和）
- pack publish 後の再読み・再検証（G8 の緩和）
- Phase 2/3 で効果を測ってから、zstd level と worker 既定値の調整を追加する

### 6.3 unsafe でも残すもの

- temp file + rename の原子性
- object ID のための hash 計算
- 署名・trust・compat の検証
- lock（single writer）
- 依存検査
- `fsck` の完全検証（明示実行時）
- path 検証、`.metro` への直接アクセス禁止

### 6.4 不変条件

- unsafe でも、正常終了した操作の内容は正しい。
- 異常終了・電源断では、直近の write を失う可能性がある。
- 異常終了後に `fsck` が破損を検出できること。
- unsafe の結果を critical の結果として表示しない。

### 6.5 ベンチ比較

- 耐久性を揃えた比較: metro `critical` vs Git `core.fsync=all`
- 最大速比較: metro `unsafe` vs Git `default`
- 混ぜない。スライドには `unsafe (fsync off)` と明記する。
- unsafe は add / commit に効く。diff / fsck / status は別の最適化が必要。

---

## 7. Addon capability（D32）

### 7.1 API 版

- `api = 1`: read-only のまま凍結。
- `api = 2`: capability 対応。
- MetroAPI v1 は凍結。write は **MetroWriteAPI v1**（または MetroAPI v2）として別仕様。
- Timetable v0.1 の wire format は変えない。method 名だけ追加する。

### 7.2 manifest

```toml
[addon]
api = 2
runtime = "exec"

[addon.capabilities]
worktree = "write"        # none | read | write
repo = "stage-commit"     # none | read | stage-commit
net = false
```

### 7.3 capability

| capability | できること | 危険度 | 初期提供 |
|---|---|---|---|
| `repo.read` | 既存 MetroAPI v1 | 低 | 全 addon |
| `worktree.read` | worktree 読み取り | 低 | 全 addon |
| `worktree.write` | staging 経由で worktree を変更 | 中 | signed + consent |
| `repo.stage` | index 更新 | 中 | signed + consent |
| `repo.commit` | current line に commit | 高 | official-only |
| `repo.ref` | ref / tag 操作 | 重大 | 禁止 |
| `repo.gc` | gc / prune | 重大 | 禁止 |
| `net` | 外部通信 | 高 | 後日 |

### 7.4 grant

```toml
# .metro/addons/grants.toml
version = 1

[grants."tool"]
digest = "<BLAKE3>"
version = "1.2.3"
key_id = "<16 hex>"
capabilities = ["worktree.write", "repo.stage-commit"]
granted_ns = 123456789
granted_by = "user"
```

- repo-local。device config には置かない（D26）。
- package digest / version に一致する場合だけ有効。
- install 時に明示同意。`--yes` だけでは RW を付与しない。
- version / digest 変更で失効し、再同意。
- `addon remove` / `addon revoke` / `key revoke` で失効。
- 依存 addon に capability を継承しない。
- grant ファイルは addon から触れない。

### 7.5 staging + `repo.apply`

```text
METRO_ADDON_STAGING=/tmp/metro-addon-<session>/
```

```json
{
  "method": "repo.apply",
  "params": {
    "changes": [
      {"op": "put", "path": "src/a.txt", "staging": "a.txt"},
      {"op": "delete", "path": "src/b.txt"}
    ],
    "stage": true,
    "commit": {"message": "update a and remove b"}
  }
}
```

- `changes` は `worktree.write`、`stage` は `repo.stage`、`commit` は `repo.commit` を要求する。
- 1 つでも未 grant なら transaction 全体を拒否する。
- staging は repo の外に置き、host が通常ファイルだけを受理する。
- path は相対 UTF-8。絶対パス、`..`、`.metro`、NUL、Windows 予約名を拒否する。
- 既存パスの symlink 経由の escape を拒否する。
- 初期版では mode / symlink 変更を禁止する。
- 削除は tracked file のみ。
- host が lock 下で検証・適用し、audit に記録する。

### 7.6 official-only

`repo.commit` の初期ポリシー:

- official key_id に一致
- digest が official allowlist に一致
- manifest が `official = true`
- それでも user consent は必須
- official key の revoke / rotation / digest revoke を用意

### 7.7 失敗時の扱い

| 事象 | 挙動 |
|---|---|
| grant なし | `PERMISSION_DENIED`、部分適用なし |
| capability 不足 | transaction 全体を拒否 |
| path traversal | 全体拒否 |
| symlink / 特殊ファイル | 全体拒否 |
| staging 上限超過 | 全体拒否 |
| lock timeout | `REPO_BUSY`、変更なし |
| apply 中の crash | index / ref は未更新。worktree は `status` / `checkout` で回復 |
| addon の途中終了 | staging 破棄、変更なし |
| version / digest 変更 | grant 失効、再同意 |
| key revoke | 即時拒否 |

### 7.8 OS sandbox の注意

現状の addon はユーザー権限の外部プロセスであり、API で read-only と言っても
OS 的には worktree や `.metro` を直接書ける。D32 の capability は API 契約・監査・
整合性のためのものであり、悪意ある addon の直接 FS 書き込みを防ぐ sandbox ではない。

強制隔離が必要なら別決議（D34 候補）で、Landlock / seccomp / AppContainer /
job object / 専用ユーザーなどを導入する。

---

## 8. Official native `.maps` profile（D31）

### 8.1 形式

- `.nmaps` は**新しいコンテナ形式ではない**。
- 中身は `.maps` と同じ tar + footer + Ed25519。
- `.nmaps` は official native profile の配布マーカーとしてのみ使う。
- 通常の `.maps` は今までどおり。

### 8.2 条件

```toml
[addon]
api = 2
runtime = "exec"

[addon.native]
official = true

[addon.capabilities]
worktree = "write"
repo = "stage-commit"

[addon.entry]
linux-x86_64 = "bin/tool"
windows-x86_64 = "bin/tool.exe"
linux-aarch64 = "bin/tool"
```

- `runtime = "exec"` 必須。
- platform entry は完全一致のみ。`any` fallback 禁止。
- official key_id に一致する署名だけ受理。
- official でも D32 の consent は必須。
- `addon verify` は `profile = "official-native"` を表示する。

---

## 9. VRW の境界強制

- `metro-core` は repo / worktree の write に `std::fs` を使わない。
- `metro-storage` の write API は最終的に `metro-vrw` に移す。
- 移行期は `#[doc(hidden)]` + `scripts/check-write-boundary.sh` で検査する。
- 許可する例外:
  - `metro-vrw` 内部
  - device config / keys / addon cache / official index cache
  - `.maps` build / install など repo 外のファイル
- CI に境界チェックを追加する。

---

## 10. 性能設計

- `write_objects(&[Object])` / `repo.apply` のバッチ API を必須にする。
- per-object の trait object / 仮想呼び出しをしない。
- `Backend` は enum。
- profile のスロットは VRW 内で維持する。
- critical / unsafe で同じコードを通す。
- VRW 導入前後で 2k perf gate と 100k ベースラインを比較する。

---

## 11. 移行手順

1. `metro-vrw` crate の骨格（Actor / Policy / WriteRequest / Backend）
2. `Critical` backend を既存処理の薄いラッパーとして実装
3. ref / index / object write を VRW 経由に（挙動は変えない）
4. worktree / checkout / pack write を VRW 経由に
5. `Unsafe` backend を追加し、100k で critical と比較
6. addon `repo.apply` / capability grant を追加
7. `Memory` / `Fault` backend を追加し、crash test を VRW に集約
8. 境界チェックを CI に追加
9. `metro-storage` から write API を削除（完全分割）

---

## 12. ベンチ・受入

### 12.1 基準の再測

最適化の前に、現 HEAD で 100k を再測する。

- `scripts/baseline.py --vcs both --sizes 1000,10000,100000`
- `scripts/fsck-bench.sh`
- `scripts/status-bench.sh`
- `scripts/checkout-bench.sh`
- `scripts/perf-gate.sh 2000`

### 12.2 比較ルール

- critical vs Git `core.fsync=all`
- unsafe vs Git `default`
- 同じ表で混ぜない
- unsafe の数値を通常性能として表示しない

### 12.3 既知の最新値（2026-11-15、100k）

| 操作 | Git default | Git fsync=all | metro critical |
|---|---:|---:|---:|
| add（cold） | 22.96 s | 411.83 s | 35.52 s |
| add（全変更） | 12.81 s | 575.15 s | 27.49 s |
| commit | 0.361 s | 0.995 s | 0.551 s |
| status（clean） | 0.096 s | 0.175 s | 0.413 s |
| diff（clean） | 0.043 s | 0.034 s | 2.463 s |
| fsck（cold） | 0.411 s | 0.423 s | 5.456 s |
| gc | 45.51 s | 48.49 s | 8.92 s |
| checkout | 23.80 s | 29.66 s | 4.15 s |

fsck 再測（G7/G8 後、warm）: loose 4.550 s / packed 2.815 s。

### 12.4 受入

- critical の性能を退行させない。
- unsafe で add / commit が明確に改善する。
- `fsck` は unsafe でも破損を検出できる。
- CI は critical のみで green。
- 100k の結果を docs/bench に記録する。

---

## 13. 保留・将来

- OS sandbox（D34 候補）
- `repo.ref` / `net` capability
- zstd level / worker 既定値の unsafe 最適化
- `repo.checkout` など高レベル write API
- `.nmaps` 拡張子を正式採用するか（現時点は profile 名）
- 別バイナリ `metro-unsafe` の要否

---

## 14. 正式決定文

### D30

`durability.mode = "unsafe"` を追加する。ベンチマーク専用の明示 opt-in とし、
fsync 全廃、commit / pack の再検証省略を行う。既定は `critical`、CI は critical のみ。
fail 時は fsck で検出できることを条件とする。

### D31

`.nmaps` は新しいコンテナ形式にしない。`.maps` の official native profile とし、
同じ tar + footer + Ed25519、`runtime = "exec"`、official key、完全一致 platform を要求する。

### D32

D23 を改訂し、`api = 2` の capability model を追加する。既定 deny、repo-local grant、
package digest/version 一致、明示同意、host-mediated write、staging + `repo.apply`、
audit、revoke を必須とする。`repo.commit` は初期版 official-only。
raw `.metro` アクセスは禁止する。

### D33

`metro-vrw` を新設し、repo / worktree の write をすべて VRW に集約する。
`metro-storage` は read-only の物理層、`metro-core` は VRW のクライアントとする。
D30 / D32 は VRW の policy として実装する。
