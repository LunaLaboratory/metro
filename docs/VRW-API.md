# metro-vrw API 仕様（D33）

- 版: 2.1

- 状態: **実装済み（現行 API は `crates/metro-vrw/src/lib.rs`。経緯は §10 以降）**
- 関連: `VRW.md` §3–§5、`DECISIONS.md` D33
- 目的: `metro-vrw` の型・lock・path・transaction を実装可能な粒度で固定する。

---

## 1. crate と依存

```text
crates/metro-vrw
  src/lib.rs
  src/actor.rs      Actor / AddonIdentity
  src/policy.rs     Durability / Policy
  src/scope.rs      Scope
  src/tx.rs         Tx / primitives
  src/path.rs       RelPath / RepoPath / WritePath
  src/backend.rs    Backend
  src/lock.rs       lock 階層
  src/staging.rs    addon staging
  src/audit.rs      repo audit
```

依存方向:

```text
metro-core -> metro-vrw -> metro-storage -> metro-format -> metro-domain
```

- `metro-vrw` は `metro-core` に依存しない。
- `metro-storage` は `metro-vrw` に依存しない。
- `metro-core` は repo / worktree の write に `std::fs` を使わない。

---

## 2. 基本型

```rust
pub struct Vrw { /* repo root, policy, backend */ }

pub struct AddonIdentity {
    pub name: String,
    pub version: String,
    pub digest: String,
    pub key_id: String,
    pub session: String,
}

pub enum Actor {
    Core,
    Cli,
    Addon(AddonIdentity),
}

pub enum Scope {
    Line(LineId),
    Repo,
}

pub enum Durability {
    Critical,
    Unsafe,
}

pub struct Policy {
    pub durability: Durability,
}

pub enum VrwError {
    Storage(metro_storage::StorageError),
    PathDenied(String),
    CapabilityDenied(String),
    LockBusy,
    Conflict(String),
    Staging(String),
    Audit(String),
    Other(String),
}
```

- `metro-vrw` は `metro-core` に依存しないため、独自の `VrwError` を持つ。
- `metro-core` は `CoreError::Vrw(VrwError)` を追加し、`From<VrwError>` で写像する。
- core の closure 内では `From<CoreError> for VrwError` を使えるよう、core 側で実装する。
- `VrwError::Storage(StorageError::LockBusy)` は retryable。

- `Actor::Core` は capability 検査を bypass するが、path / lock / audit / durability は通す。
- `Actor::Cli` は core と同じ権限。audit に actor を残す。
- `Actor::Addon` は grant を検査する。addon RPC 層でも同じ検査を行う。

---

## 3. transaction

```rust
impl Vrw {
    pub fn open(repo: &Path, policy: Policy) -> Result<Self, VrwError>;

    pub fn transaction<T>(
        &self,
        scope: Scope,
        actor: Actor,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T, VrwError>,
    ) -> Result<T, VrwError>;
}
```

- `Tx` は transaction の外に持ち出せない。
- `transaction` は scope に応じた lock を取り、成功時に audit を flush する。
- 失敗時は `Tx` の Drop で lock を解放する。write の rollback は行わない。
- `REPO_BUSY` は retryable。

### 3.1 Tx

```rust
pub struct Tx<'a> { /* lock guard, backend, audit buffer */ }

impl Tx<'_> {
    // read（transaction 内の一貫性用）
    pub fn read_index(&self) -> Result<Index, VrwError>;
    pub fn read_index_next(&self) -> Result<Option<Index>, VrwError>;
    pub fn read_object(&self, id: ObjectId) -> Result<Object, VrwError>;
    pub fn object_type(&self, id: ObjectId) -> Result<ObjectType, VrwError>;
    pub fn head(&self, line: LineId) -> Result<Option<ObjectId>, VrwError>;

    // object
    pub fn write_objects(&mut self, objects: &[Object]) -> Result<Vec<ObjectId>, VrwError>;

    // index / ref
    pub fn write_index_next(&mut self, index: &Index) -> Result<(), VrwError>;
    pub fn cas_ref(
        &mut self,
        name: &str,
        expected: Option<ObjectId>,
        next: ObjectId,
    ) -> Result<(), VrwError>;
    pub fn commit_index(&mut self) -> Result<(), VrwError>;

    // worktree
    pub fn apply_worktree(&mut self, changes: &[WorktreeChange]) -> Result<(), VrwError>;
    pub fn remove_worktree(&mut self, path: RelPath) -> Result<(), VrwError>;

    // repo file
    pub fn write_repo_file(&mut self, path: RepoPath, bytes: &[u8]) -> Result<(), VrwError>;
    pub fn remove_repo_file(&mut self, path: RepoPath) -> Result<(), VrwError>;
    pub fn mkdir_repo(&mut self, path: RepoPath) -> Result<(), VrwError>;
    pub fn chmod(&mut self, path: WritePath, mode: u32) -> Result<(), VrwError>;

    // audit
    pub fn audit(&mut self, action: &str, detail: &str) -> Result<(), VrwError>;
}
```

- `write_index_next` は `index.next` を書く。
- `cas_ref` は ref 更新の commit point。
- `commit_index` は `index.next` を `index` に置き換える。
- commit の順序は `write_index_next` → `cas_ref` → `commit_index`。
- `write_objects` は内容 hash を計算し、既存 object の再検証はしない（critical でも既存 object は信頼する）。
- `apply_worktree` は per-file temp + rename。dir fsync は durability に従う。

---

## 4. path 型

```rust
pub struct RelPath(String);   // worktree 相対、'/'-区切り
pub struct RepoPath(String);  // metro_dir 相対、'/'-区切り

pub enum WritePath {
    Worktree(RelPath),
    Repo(RepoPath),
}

pub enum WorktreeChange {
    Put { path: RelPath, bytes: Vec<u8> },
    Delete { path: RelPath },
    Rename { from: RelPath, to: RelPath },
}
```

### 4.1 共通検証

- UTF-8、NUL 禁止、空禁止。
- 絶対パス禁止、`..` 禁止、`.` 禁止。
- Windows 予約名（`CON`, `NUL`, `COM1` など）禁止。
- 255 バイト上限（`max_path_bytes` に従う）。
- symlink / reparse point を辿らない。

### 4.2 RepoPath 許可リスト

`Actor::Core` のみ。`write_repo_file` / `remove_repo_file` / `mkdir_repo` で使う。

| prefix | 用途 | 備考 |
|---|---|---|
| `refs/` | ref / tag | `cas_ref` を優先 |
| `index`, `index.next` | index | `write_index_next` / `commit_index` を優先 |
| `config.toml` | repo config | 形式検証は core |
| `line.toml`, `current` | line registry | repo lock |
| `views/`, `view` | view | repo lock |
| `pins.toml` | pin | repo lock |
| `branchlines.toml`, `sidelines.toml` | branchline / sideline registry | repo lock |
| `remotes.toml`, `merge.toml` | remote / merge state | repo lock |
| `audit/` | audit | VRW の `audit()` を優先 |
| `packages/` | addon package registry / tree | core / CLI のみ |
| `cache/addons/` | addon cache | core / CLI のみ |
| `keys/` | key trust / owners / policy | core / CLI のみ |
| `packs/` | pack / index publish | core のみ。常に critical |

- `objects/` は `write_objects` 専用。`write_repo_file` では許可しない。
- `locks/` は lock 実装専用。`write_repo_file` では許可しない。
- `tmp/` は VRW 内部専用。
- `.maps` build の出力は `metro_dir` の外なので対象外。

### 4.3 禁止

- `.metro` 配下を `Worktree` path として扱うこと。
- `RepoPath` に `objects/` / `locks/` / `tmp/` を指定すること。
- addon が `Repo` path を書くこと（`Actor::Addon` は常に拒否）。
- addon が `worktree.write` なしに `Put` / `Rename` を行うこと。
- addon が `worktree.delete` なしに `Delete` を行うこと。

---

## 5. lock 階層

### 5.1 順序

```text
repo-wide
  → line
    → nested repo
      → packs
```

- 逆順取得は禁止。
- 同一プロセス内でも lock を再取得しない。
- `Scope::Line` は line lock のみ。`Scope::Repo` は repo-wide lock。
- `gc` / pack / prune / compact / line registry / view / pin は `Scope::Repo`。
- `add` / `commit` / `checkout` / `merge` / `reset` は `Scope::Line`。
- `addon repo.apply` は run 時に pin した line の `Scope::Line`。
- sideline / branchline は `Scope::Repo` + nested の `Vrw`。nested は親 lock の後に取る。

### 5.2 pack shared lock

- `metro-storage` の `ObjectReader` が `packs.lock` の shared lock を所有する。
- `metro-vrw` は reader を借りる。独自の `ObjectStore` / pack cache を持たない。
- `gc` の exclusive lock は、同一プロセス内の reader を drop してから取る。
- exclusive 取得中は新しい reader を作らない。
- `Tx` は pack の shared lock を保持しない。pack を読む必要がある場合は reader を明示的に渡す。

### 5.3 失敗時

- lock timeout は `StorageError::LockBusy`（retryable）。
- lock 取得後の再検証で変化を検出した場合は `VrwError::Conflict` とし、core 側で `CoreError::RefConflict` などに写像する。
- 部分 write は rollback しない。index / ref は最後。

---

## 6. transaction の観測状態

commit の commit point は `cas_ref`。

| 時点 | 観測される状態 |
|---|---|
| `write_objects` 後 | object は存在するが ref から未到達 |
| `write_index_next` 後 | `index.next` が新しい。`index` は古い |
| `cas_ref` 後 | HEAD は新しい。`index` は古い |
| `commit_index` 後 | HEAD / index が一致 |

- `status` は `index.next` が存在する場合、「commit 適用中」として警告してよい。
- addon apply は transaction marker を置き、crash 時に部分適用を検出する。
- `fsck` は `index.next` を orphan として扱わない（既存仕様に従う）。

---

## 7. backend

```rust
enum Backend {
    Critical,
    Unsafe,
    Fault(FaultPlan),
    Memory,
}
```

- `Critical` / `Unsafe` は同じコード。`Policy.durability` で fsync だけ分岐。
- `Unsafe` は D30 の範囲だけを省略する。commit 検証と gc/pack は critical。
- `Fault` は test feature。production crate に fault feature を残さない（D5）。
- `Memory` は unit test 用。path / lock / audit のテストに使う。

---

## 8. core からの移行対応

| 現行 | VRW |
|---|---|
| `ObjectStore::write` / `write_deferred` | `Tx::write_objects` |
| `flush_pending_dirs` | transaction 終了時の flush（critical のみ） |
| `atomic_write(index)` | `write_index_next` + `commit_index` |
| `atomic_write(ref)` | `cas_ref` |
| `atomic_write(config / line / view / pin / registry)` | `write_repo_file` |
| `atomic_write(audit)` | `Tx::audit` |
| `write_worktree_file` | `apply_worktree` |
| `fsync_directory` | VRW backend 内部 |
| `prune_temp_files` | `Tx::remove_repo_file` / 内部 |
| `fs::copy`（sideline backup） | `Tx::write_repo_file` に置換、または VRW の copy primitive |

---

## 9. 受入テスト

1. `Tx` が transaction 外に漏れない（コンパイルテスト）。
2. `Scope::Line` で 2 line の並列 commit が成功する。
3. `Scope::Repo` と `Scope::Line` の lock 順序が守られる。
4. pack shared lock と gc exclusive が自己 deadlock しない。
5. `RepoPath` の許可リスト外を拒否する。
6. addon actor が `RepoPath` を書けない。
7. `write_index_next` → `cas_ref` → `commit_index` の中断で `fsck` が回復できる。
8. `Unsafe` で fsync カウンタが 0、critical で >0。
9. `Unsafe` でも commit の object 検証が走る。
10. `Memory` backend で transaction の unit test が動く。

## 10. V1 実装メモ（v1.1）

- `crates/metro-vrw` を追加し、workspace に参加させた。
- V1 の `Tx` は **byte-oriented**:
  - `read_repo_file` / `write_repo_file` / `remove_repo_file`
  - `write_objects`（`ObjectStore::write_deferred` + flush）
  - `apply_worktree`（`write_worktree_file` + dir fsync）
- `replace_index` / `cas_ref` の型付き API は V2 で追加する。
  `metro-vrw` が `metro-core` に依存しないため、index / ref の encode/decode は core に残す。
- `Actor::Addon` は V1 では repo write を拒否する。grant/capability は V3。
- `Scope::Repo` / `Scope::Line` の lock を実装。line lock は
  `.metro/locks/lines/<line>.lock`。
- テスト: path 検証、repo file write/read、addon 拒否、worktree apply。

## 11. V2a 実装メモ（v1.2）

- `metro-core` が `metro-vrw` に依存。
- `Repository` が `Vrw` を保持し、`Vrw::execute_unlocked` で core の既存 lock 下から使う。
  - `execute_unlocked` は **呼び出し側が lock を保持している**前提。
- index write と `index.next` → `index` rename を VRW 経由にした。
- ref write を VRW 経由にした（CAS は core の `RefStore::prepare_update`）。
- `CoreError::Vrw`、`atomic_replace_with` を追加。
- V2b で tree / commit / remote object write と typed helper を追加する。
- core の lock 所有を VRW に移すのは V3。

## 12. V2b 実装メモ（v1.3）

- `metro-core::tree::ObjectWriter` を追加。`ObjectStore` と `metro_vrw::Tx` が実装。
- `write_tree_*` は `ObjectWriter` を受け取る generic に変更。
- commit path は `Vrw::tx_unlocked` の `Tx` で tree / commit object を書く。
- remote object write も `Tx::write_object` に移した。
- `Tx` の write は `&self` 化。`write_object` / `write_object_deferred` / `flush_objects` を追加。
- 未移行: add の blob / chunk write、merge conflict blob write、typed `replace_index` / `cas_ref`。

## 13. V2c 実装メモ（v1.4）

- add の blob / chunk write を `Tx` 経由にした。
  - `stage_entry` は `metro_vrw::Tx` を受け取る。
  - `chunk_and_store` は `ObjectWriter` generic。
- merge conflict の blob write を `ObjectWriter` 経由にした。
- typed helper は core 側に置いた:
  - `Repository::replace_index`
  - `Repository::cas_ref`
  - `metro-vrw` が core に依存しないため、VRW は byte-oriented のまま。
- V2c 完了。V3 で lock 所有を VRW に移す。

## 14. V3a 実装メモ（v1.5）

- `Repository::write_current_head` は `Vrw::transaction(Scope::Repo, Actor::Core, ...)` を使う。
  - この経路では core は lock を取らず、VRW が repo lock を所有する。
- V3b で add / commit / checkout / merge / reset / gc の lock を移す。
- `execute_unlocked` / `tx_unlocked` は V3b まで残る。

## 15. V3b（commit）実装メモ（v1.6）

- 公開 `commit` / `commit_signed` / `commit_empty` は
  `Vrw::transaction(Scope::Line(self.line_id), Actor::Core, ...)` を使う。
- `commit_with_tx` が渡された `Tx` で tree / commit / index / ref を書く。
  - `write_index_file_tx` / `rename_index_file_tx` / `write_ref_update_tx` を追加。
- sideline 内部の `commit_locked` は core lock + `tx_unlocked` のまま。
- V3b の残り: add / checkout / merge / reset / gc の lock 移行。
- full CI 10 spec / 1,965 green。

## 16. V3c（add / checkout）実装メモ（v1.7）

- `with_line_tx` helper を追加（line lock を VRW が所有し、CoreError を保持）。
- `stage_file` / `add_paths` / `add_all_tracked` を `with_line_tx` に移行。
- `stage_files` / `stage_into_index` は `Tx` を受け取る。
- `checkout` / `checkout_force` は `checkout_inner_tx` で `Tx` を受ける。
- 未移行: merge / reset / gc、sideline `commit_locked`、`execute_unlocked` / `tx_unlocked`。

## 17. V3c（reset）実装メモ（v1.8）

- `reset --soft` / `--mixed` / `--hard` を `with_line_tx` に移行。
- `reset_hard_tx` / `reset_tx` が `Tx` で index / ref を書く。
- 未移行: merge / gc、sideline `commit_locked`、`execute_unlocked` / `tx_unlocked`。

## 18. V3c（merge / sideline / gc）実装メモ（v1.9）

- 新 API:
  - `Vrw::transaction_repo_line(line, actor, f)`: repo lock -> line lock の順で取得し、`Tx` を渡す。
  - `Vrw::lock(scope) -> HeldLocks`: 単一 lock の RAII guard。
  - `Vrw::lock_lines(&[LineId]) -> HeldLocks`: line id を昇順に並べ、重複を除いて取得。
- `HeldLocks` は不透明。lock の解放は drop 時。
- metro-core:
  - `merge` / `merge_abort` は `with_repo_line_tx`。
  - `lock()` / `repo_lock()` / `lock_all_lines()` は `HeldLocks` を返す。
  - `add_sideline` / `merge_sideline` / `remove_sideline` は VRW transaction。
  - `commit_locked` を削除し、`commit_with_tx` を直接呼ぶ。
- 残り: line 追加 / switch / recovery の `tx_unlocked` 依存、`execute_unlocked` / `tx_unlocked` の削除。

## 19. V3 完了（unlocked API 削除）（v2.0）

- `Vrw::execute_unlocked` / `Vrw::tx_unlocked` を削除。
  `Tx` は必ず `transaction` / `transaction_repo_line` が取得した lock を保持する。
- `Tx._lock` は常に `Some`。
- metro-core の移行:
  - `recover_locked(tx)` が index 再構築 / `index.next` 昇格を `Tx` で行う。
  - `add_line` / `add_branchline` は `with_repo_tx`。
  - `change_line`（同一 line 修復）/ `apply_view` / `clear_view` / `recover` /
    `rebuild_index_from_head` は VRW transaction。
  - 他 line lock は `Vrw::lock(Scope::Line)`、nested sideline は `nested.repo_lock()`。
- 削除した非 VRW helper: `replace_index` / `cas_ref` / 非 tx の
  `write_index_file` / `rename_index_file` / `write_ref_update`。

## 20. V5 storage read-only 実装メモ（v2.1）

§8 の移行対応を完了した。`metro-storage` から write API を削除し、実体を
`metro-vrw` に置いた。

| 旧 | 新 |
|---|---|
| `ObjectStore::write` / `write_deferred` | `metro_vrw::object::write_object` / `write_object_deferred` |
| `flush_pending_dirs` | `Tx::flush_objects`（`Mutex<BTreeSet<PathBuf>>` に保留） |
| `atomic_write` / `atomic_write_with` | `metro_vrw::write::atomic_write*` |
| `atomic_replace` / `atomic_replace_with` | `metro_vrw::write::atomic_replace*` |
| `write_worktree_file` | `metro_vrw::write::write_worktree_file` |
| `fsync_directory` / `fsync_directory_with` | `metro_vrw::write::fsync_directory*` |
| `WriterLock` | `metro_vrw::WriterLock` |
| `pack::write_pack` / `write_pack_from` / `PackSource` / `PackWriteOptions` | `metro_vrw::pack` |
| `PackSet::sync` / `PackFile::sync_all` | `metro_vrw::pack::sync_packs` |

- `Tx` は `write_object_deferred` の保留ディレクトリを保持し、
  `flush_objects` で 1 回ずつ fsync する（粒度は V5 前と同じ）。
- `metro-storage` には `Durability`（policy 型）、`profile`、`fault`、pack の
  load / lock だけが残る。`PackLock` の lock ファイル作成が唯一の write 例外。
- `scripts/check-storage-readonly.py` が再混入を CI で止める。
- `metro-core` の `ObjectWriter for ObjectStore` と `merge_trees(store, ..)` を
  削除。writer は `Tx`（またはテスト用の薄い wrapper）だけ。

## 変更履歴

- 2026-11-20: v1.0 初版。
- 2026-11-20: v1.1 §10 V1 実装メモを追記。
- 2026-11-21: v1.2 §11 V2a 実装メモを追記。
- 2026-11-21: v1.3 §12 V2b 実装メモを追記。
- 2026-11-21: v1.4 §13 V2c 実装メモを追記。
- 2026-11-21: v1.5 §14 V3a 実装メモを追記。
- 2026-11-21: v1.6 §15 V3b（commit）実装メモを追記。
- 2026-11-21: v1.7 §16 V3c（add / checkout）実装メモを追記。
- 2026-11-21: v1.8 §17 V3c（reset）実装メモを追記。
- 2026-11-21: v1.9 §18 V3c（merge / sideline / gc）実装メモを追記。
- 2026-11-21: v2.0 §19 V3 完了（unlocked API 削除）を追記。
- 2026-11-21: v2.1 §20 V5 storage read-only 実装メモを追記。
