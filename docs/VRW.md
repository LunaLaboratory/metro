# VRW / unsafe / addon capability 仕様（D30–D33）

- 版: 2.1

- 状態: **実装済み（V5 完了）。経緯は §15 以降、現行 API は `crates/metro-vrw/src/lib.rs` を参照**
- 関連: `DECISIONS.md` D23 / D30–D33、`PACKAGE.md`、`BENCHMARK.md`、`METRO-API.md`、`TIMETABLE.md`
- 詳細仕様:
  - `docs/VRW-API.md`（D33 の型・lock・path）
  - `docs/ADDON-V2.md`（D32 の manifest / grant / CLI）
  - `docs/METRO-API-V2.md`（D32 の write RPC / MetroAPI v2）
  - `docs/OFFICIAL-TRUST.md`（D31 の official key / allowlist）
  - `docs/DURABILITY-UNSAFE.md`（D30 の config / CLI / 警告）
  - `docs/READ-PATH-PERF.md`（status / diff / fsck の最適化）
- 目的: 機能追加を止め、書き込み経路の最適化・安全性・拡張性を 1 つの設計に固定する。

---

## 1. 決定一覧

| ID | 決定 | 要約 |
|---|---|---|
| D30 | `durability.mode = "unsafe"` | ベンチ専用。fsync のみ省略。commit 検証と gc/pack は critical 固定 |
| D31 | official native `.maps` profile | `.nmaps` 拡張子は採用しない。`.maps` + manifest + official key で表現 |
| D32 | addon capability grant（D23 改訂） | `manifest = 2` / `api = 2` で write capability を明示・同意・host 経由で許可 |
| D33 | `metro-vrw` 完全分割 | repo / worktree の write をすべて VRW の transaction に集約 |

---

## 2. 非目的

- 読み取りまで VRW に通す VFS にはしない。
- addon に `.metro` の store / ref / lock / config を直接触らせない。
- `.nmaps` を新しいコンテナ形式にも拡張子にもしない。
- OS レベルの sandbox を D33 に含めない（別決議）。
- unsafe を既定にしない。CI は critical のみ。
- commit の意味論（tree / parent / merge / 署名）を VRW に移さない。

---

## 3. レイヤ構成（D33）

```text
metro-domain / metro-format
        ↑
metro-storage        物理レイアウトの読み取り、object / pack reader、decode、
                     reader 用 pack shared lock
        ↑
metro-vrw            すべての repo / worktree write、lock、durability、
                     capability、audit、path 検証、staging
        ↑
metro-core           add / commit / checkout / merge / reset / gc などの意味論
        ↑
metro-cli / daemon / addon RPC
```

### 3.1 責務

| 層 | 責務 | 持たないもの |
|---|---|---|
| `metro-storage` | object / pack の読み取り、layout、decode、検証用 reader、**reader 用 pack shared lock** | writer lock、transaction、audit、capability、VCS 意味論 |
| `metro-vrw` | write transaction、atomic write、writer lock、fsync policy、path 検証、audit、addon staging/apply | commit / tree / merge / index の意味論 |
| `metro-core` | commit / tree / index / checkout / merge / gc の意味論 | 生のファイル write |
| `metro-cli` | 引数、表示、addon 起動 | 生の repo write |

### 3.2 crate 構成

```text
crates/metro-domain
crates/metro-format
crates/metro-package
crates/metro-sign
crates/metro-storage     # read-only physical layer を目標
crates/metro-vrw         # 新規。完全分割
crates/metro-core
crates/metro-cli
crates/metro-test-support
```

- `metro-core` は `metro-vrw` に依存する。
- `metro-vrw` は `metro-storage` の reader / layout に依存する。
- `metro-storage` は `metro-vrw` に依存しない。
- `.maps` の build / sign は repo write ではないため VRW の対象外。
  `metro-sign` の device key 書き込みも対象外。

### 3.3 「完全分割」の意味

- object write、ref / index / repo config の atomic write、worktree write、
  writer lock、repo 内 audit write は `metro-vrw` に移す。
- `metro-storage` は read-only の物理層にする。
- **`.metro` 配下は原則すべて VRW の対象**。addon cache（`.metro/cache/addons`）、
  package registry（`.metro/packages`）、key trust（`.metro/keys`）、audit も含む。
- VRW の対象外は **`metro_dir` の外にある device state** のみ:
  - device config（`%LOCALAPPDATA%` / `$XDG_CONFIG_HOME`）
  - device key（`~/.config/metro/keys` など）
  - official index cache（device cache）
  - `.maps` build の出力ファイル
- `metro-core` から repo / worktree への直接 `std::fs` write を禁止する。
- Rust の `pub(crate)` は crate を跨げないため、移行期は `#[doc(hidden)]` と
  `scripts/check-write-boundary.sh` で境界を検査する。最終的には write 関数を
  `metro-vrw` に移し、`metro-storage` から write API を消す。

---

## 4. VRW API

### 4.1 公開 API（transaction + primitives）

VRW は **VCS の意味論を持たない**。core が transaction の中で意味論を実行し、
VRW が lock / path / durability / audit を外側で強制する。

```rust
pub struct Vrw { /* ... */ }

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

impl Vrw {
    pub fn open(repo: &Path, policy: Policy) -> Result<Self>;

    pub fn transaction<T>(
        &self,
        scope: Scope,
        actor: Actor,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError>;
}

pub struct Tx<'a> { /* ... */ }

impl Tx<'_> {
    // 一貫性のための最小 read
    pub fn read_index(&self) -> Result<Index, CoreError>;
    pub fn read_object(&self, id: ObjectId) -> Result<Object, CoreError>;
    pub fn head(&self, line: LineId) -> Result<Option<ObjectId>, CoreError>;

    // write primitives
    pub fn write_objects(&mut self, objects: &[Object]) -> Result<Vec<ObjectId>, CoreError>;
    pub fn replace_index(&mut self, index: &Index) -> Result<(), CoreError>;
    pub fn cas_ref(
        &mut self,
        name: &str,
        expected: Option<ObjectId>,
        next: ObjectId,
    ) -> Result<(), CoreError>;
    pub fn apply_worktree(&mut self, changes: &[WorktreeChange]) -> Result<(), CoreError>;
    pub fn remove_worktree(&mut self, path: RelPath) -> Result<(), CoreError>;
    pub fn write_repo_file(&mut self, path: RepoPath, bytes: &[u8]) -> Result<(), CoreError>;
    pub fn remove_repo_file(&mut self, path: RepoPath) -> Result<(), CoreError>;
    pub fn mkdir_repo(&mut self, path: RepoPath) -> Result<(), CoreError>;
    pub fn chmod(&mut self, path: WritePath, mode: u32) -> Result<(), CoreError>;
}

pub enum WritePath {
    Worktree(RelPath),
    Repo(RepoPath), // Actor::Core のみ。許可リストで制限
}

pub enum WorktreeChange {
    Put { path: RelPath, bytes: Vec<u8> },
    Delete { path: RelPath },
    Rename { from: RelPath, to: RelPath },
}
```

- `Tx` は transaction の外に持ち出せない（ライフタイムで保証）。
- `Scope::Line` は line lock、`Scope::Repo` は repo-wide lock を取る。
- lock 順序は **repo → line → nested → packs** を固定する。
- `write_objects` / `replace_index` / `cas_ref` / `apply_worktree` はバッチ API。
- `commit` / `tree` / `merge` は core が `Tx` の上で実行する。
- addon の `repo.apply` は core / addon RPC 層が `Vrw::transaction` を使って実装する。
  VRW 自体は `stage` / `commit` を知らない。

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
- `Fault` / `Memory` はテスト用。production crate に fault feature を残さない（D5）。
  fault は `metro-vrw-test` feature / test crate に隔離する。
- 将来の sandbox backend は別 variant として追加できる。

### 4.3 read と pack shared lock

- `repo.head` / `log` / `show` / `status` / `diff` / `tags` / `lines` は
  既存の reader / core を使う。VRW は read の公開 API を持たない。
- `PackSet` の shared lock は **`metro-storage` の reader が所有**する。
  VRW は reader を借りるだけで、独自の `ObjectStore` / pack cache を持たない。
- `gc` の exclusive lock は、同一プロセス内の reader を drop してから取得する。
  VRW の API 契約として「exclusive 取得前に reader を手放す」を明記する。
- これにより同一プロセス内の flock 自己競合を避ける。

### 4.4 lock と TOCTOU

- transaction 開始時に scope に応じた lock を取得する。
- lock 後の再検証は **変更対象 path の mtime / size / existence** に限定する。
  100k add で全ファイルを再 hash しない。
- read-after-write は `Tx` の read API で transaction 内の一貫性を保つ。
- transaction 外の read が観測する中間状態は許容リストで定義する（§5.3）。

---

## 5. Transaction

### 5.1 順序

```text
1. request の構文・capability・path・staging を検証
2. scope に応じた lock を取得
3. 変更対象の mtime / size / existence を再検証
4. worktree を per-file temp + rename で反映
5. index を replace
6. ref を CAS で更新
7. audit を記録
8. unlock
```

### 5.2 原子性と部分適用

- object / ref / index / repo file は atomic write。
- worktree は per-file temp + rename。完全 rollback はしない。
- index / ref は最後に更新する。
- 失敗時は `status` で差分が見え、`checkout` で修復できる。
- addon の `repo.apply` は §7.5 の追加保護を持つ。
- lock timeout は `REPO_BUSY`。retry 方針は core の既存契約に従う。

### 5.3 観測される中間状態

ref 更新後・index 適用前に `status` を読むと「新 HEAD × 旧 index」が見える。
これは既存挙動であり、transaction の commit point は ref 更新とする。
unsafe で worktree の dir fsync を切る場合も、index は最後に更新する。
部分適用を検出できるよう、addon apply では transaction marker を置く。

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
- 名前は Rust の `unsafe` と衝突するため、内部型は `Durability::Unsafe` とし、
  コードコメントで「Rust の unsafe ではない」と明記する。

### 6.2 unsafe が省略するもの

- object temp file の `sync_all`
- object / ref / index / repo config の directory fsync
- worktree checkout の directory fsync
- audit の fsync

### 6.3 unsafe でも省略しないもの

- commit 時の object 存在・型の検証（D15 の保証を維持。100k でも約 0.1 秒）
- pack の file / directory fsync、pack publish 後の再読み
- **gc / pack / prune は durability 設定に関係なく常に critical**
- temp file + rename の原子性
- object ID のための hash 計算
- 署名・trust・compat の検証
- writer lock（single writer）
- 依存検査
- `fsck` の完全検証（明示実行時）
- path 検証、`.metro` への直接アクセス禁止

### 6.4 不変条件

- unsafe でも、メモリ上の検証を通過した操作の内容は正しい。
- commit は存在しない object を指す ref を作らない（D15 を維持）。
- 異常終了・電源断では、直近の fsync 前 write を失う可能性がある。
- gc / pack / prune は unsafe でも耐久性を保つ。
- 異常終了後に `fsck` が破損を検出できること。
- unsafe の結果を critical の結果として表示しない。

### 6.5 D13 / D15 との関係

- D13 の「bulk durability は採用しない」は critical の既定として維持する。
- D30 は D13 の代替ではなく、ベンチ専用の明示 opt-in。
- D15 の「commit は存在＋型を検証、hash は fsck」は unsafe でも維持する。
- D1 の電源断合格条件は critical にのみ適用する。unsafe には適用しない。

### 6.6 プラットフォーム

- `fsync_dir` は Windows で no-op（既存実装）。unsafe の速度差は主に Linux / WSL ext4。
- ベンチ表にはプラットフォームを明記する。
- Windows の rename / flush 挙動は別途計測する。

### 6.7 ベンチ比較

- 耐久性を揃えた比較: metro `critical` vs Git `core.fsync=all`
- 最大速比較: metro `unsafe` vs Git `default`
- 混ぜない。スライドには `unsafe (fsync off)` と明記する。
- Git `default` を「fsync なし」と表現しない（一部メタデータは fsync し得る）。
- unsafe は add / commit / checkout に効く。diff / fsck / status は別の最適化が必要。

---

## 7. Addon capability（D32）

### 7.1 API 版と manifest

- `manifest = 1` / `api = 1`: read-only。凍結。
- `manifest = 2` / `api = 2`: capability 対応。
- `api = 2` では `permissions` を使わず、`[addon.capabilities]` を正とする。
  `permissions` との併記は manifest 検証エラー。
- MetroAPI v1 は凍結。write は **MetroAPI v2** として追加する（`docs/METRO-API-V2.md`）。
- Timetable v0.1 の wire format は変えない。write method と SDK の heartbeat だけ追加する。

```toml
manifest = 2

[addon]
api = 2
runtime = "exec"

[addon.capabilities]
allow = ["worktree.write", "worktree.delete", "repo.stage", "repo.commit"]
```

### 7.2 capability

| capability | できること | 危険度 | 初期提供 |
|---|---|---|---|
| `repo.read` | 既存 MetroAPI v1 | 低 | 全 addon |
| `worktree.read` | worktree 読み取り | 低 | 全 addon |
| `worktree.write` | staging 経由で worktree の作成・更新・rename | 中 | signed + consent |
| `worktree.delete` | worktree の削除 | 中 | signed + consent（個別） |
| `repo.stage` | index 更新 | 中 | signed + consent |
| `repo.commit` | pinned line への commit | 高 | official-only |
| `repo.ref` | ref / tag 操作 | 重大 | 禁止 |
| `repo.gc` | gc / prune | 重大 | 禁止 |
| `net` | 外部通信 | 高 | 後日 |

### 7.3 grant

```toml
# .metro/addons/grants.toml
version = 1

[grants."tool"]
digest = "<BLAKE3>"
version = "1.2.3"
key_id = "<16 hex>"
repo_id = "<repo identifier>"
granted_by = "<user identifier>"
granted_on = "<device installation id>"
capabilities = ["worktree.write", "repo.stage"]
granted_ns = 123456789
```

- repo-local。device config には置かない（D26）。
- package digest / version に一致する場合だけ有効。
- `repo_id` / `granted_by` / `granted_on` が一致しない場合は再同意。
  `.metro` ごとコピーされた grant をそのまま信頼しない。
- install 時に明示同意。`--yes` だけでは RW を付与しない。
- version / digest 変更で失効し、再同意。
- `addon remove` / `addon revoke` / `key revoke` で失効。
- 依存 addon に capability を継承しない。
- grant ファイルは **API 経由では** addon から触れない（OS レベルでは §7.9）。
- grant の更新は atomic write。破損時は fail closed（全 grant 無効）。

### 7.4 install と run

- install は capability を表示し、明示同意を取る。
- `addon run` は起動前に grant を再検証する。
- **write capability を持つ addon は、起動直前に展開ツリーの digest を再構築し、
  registry と照合する**。不一致なら実行拒否。
- `addon.run` 開始時の line id を pin し、`repo.commit` はその line にだけ許可する。
  途中で `metro change` されても別 line に commit しない。
- staging dir は `metro_dir` の外に private に作る（§7.5）。

### 7.5 staging + `repo.apply`

```text
METRO_ADDON_STAGING=<private temp dir>/metro-addon-<session>/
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

- `changes.put` / `rename` は `worktree.write`、`delete` は `worktree.delete`、
  `stage` は `repo.stage`、`commit` は `repo.commit` を要求する。
- 1 つでも未 grant なら transaction 全体を拒否する。
- **dirty / untracked の保護**:
  - 対象 path に unstaged 変更または untracked file がある場合、全体を拒否する。
  - ユーザーの `checkout --force` 相当の明示 opt-in なしに上書きしない。
  - 適用前に旧内容を `.metro/addons/apply/<txid>/` に退避する。
  - `metro addon apply --rollback <txid>` を提供する。
- staging は private dir（0700）に作り、host が通常ファイルだけを受理する。
  - `O_NOFOLLOW` 相当で open し、stat→open の差し替えを避ける。
  - 読み取り中にサイズ上限を強制する。
  - Windows は `%TEMP%` 配下 + reparse point 拒否。
- path は相対 UTF-8。絶対パス、`..`、`.metro`、NUL、Windows 予約名を拒否する。
- 既存パスの symlink 経由の escape を拒否する。
- 既存ファイルの mode は保持する。mode 変更は初期版では禁止。
- `repo.apply` の timeout は 300 秒。部分 commit はしない。
- 適用前に transaction marker を置き、crash 時は部分適用を検出できるようにする。

### 7.6 official-only

`repo.commit` の初期ポリシー:

- official key_id に一致
- digest が official allowlist に一致
- manifest が `[addon.native] official = true`
- それでも user consent は必須
- official key の revoke / rotation / digest revoke を用意

official key 集合:

- metro バイナリに埋め込んだ official 公開鍵セットを正とする。
- ユーザー上書きは device config の明示設定のみ。
- 更新は metro リリースに同梱する。
- `metro official revoke <key_id>` と有効期限を持つ。
- official key 集合が未定義・空の場合、`repo.commit` は許可しない（fail closed）。

### 7.7 失敗時の扱い

| 事象 | 挙動 |
|---|---|
| grant なし / 不一致 | `PERMISSION_DENIED`、部分適用なし |
| capability 不足 | transaction 全体を拒否 |
| path traversal | 全体拒否 |
| symlink / 特殊ファイル | 全体拒否 |
| staging 上限超過 | 全体拒否 |
| dirty / untracked 対象 | 全体拒否 |
| lock timeout | `REPO_BUSY`、変更なし |
| apply 中の crash | marker で検出。index / ref は未更新。rollback 可能 |
| addon の途中終了 | staging 破棄、変更なし |
| 展開ツリー digest 不一致 | 実行拒否 |
| version / digest / repo / device 変更 | grant 失効、再同意 |
| key revoke | 即時拒否 |
| audit 書込み失敗（addon write） | apply を中止（core の通常操作は D20 のまま） |

### 7.8 audit

- `addon.grant` / `addon.revoke` / `addon.apply` / `addon.rollback` を記録する。
- audit は commit point ではない（D20）。ただし addon write では audit 失敗時に
  apply を中止する。grant の失効判断を audit に依存させない。

### 7.9 OS sandbox の注意

現状の addon はユーザー権限の外部プロセスであり、API で read-only と言っても
OS 的には worktree や `.metro` を直接書ける。D32 の capability は API 契約・監査・
整合性のためのものであり、悪意ある addon の直接 FS 書き込みを防ぐ sandbox ではない。

強制隔離が必要なら別決議（D34 候補）で、Landlock / seccomp / AppContainer /
job object / 専用ユーザーなどを導入する。

---

## 8. Official native profile（D31）

### 8.1 形式

- **`.maps` のみを受理する。`.nmaps` 拡張子は採用しない。**
- official native は `.maps` の manifest と official key で表現する。
- 中身は同じ tar + footer + Ed25519。

### 8.2 条件

```toml
manifest = 2

[addon]
api = 2
runtime = "exec"

[addon.native]
official = true

[addon.capabilities]
allow = ["worktree.write", "repo.stage", "repo.commit"]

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
- `.metro` 配下は原則すべて VRW。addon cache / package registry / keys / audit を含む。
- 除外は **`metro_dir` の外の device state** と `.maps` build 出力のみ。
- 移行期は `#[doc(hidden)]` + `scripts/check-write-boundary.sh` で検査する。
- 境界チェックには**負例テスト**を置く。`metro-core` に `fs::write` を 1 行入れたら
  CI が落ちることを確認する。
- 許可例外:
  - `metro-vrw` 内部
  - device config / device keys / official index cache
  - `.maps` build / sign の出力
  - tests の一時ディレクトリ

---

## 10. 性能設計

- `write_objects(&[Object])` / `apply_worktree` のバッチ API を必須にする。
- per-object の trait object / 仮想呼び出しをしない。
- `Backend` は enum。
- profile のスロットは VRW 内で維持する。
  `[count] file_fsync` / `worktree_dir_fsync` の移設先を明記する。
- critical / unsafe で同じコードを通す。
- VRW 導入前後で 2k perf gate と 100k ベースラインを比較する。
- lock 階層（repo → line → nested → packs）を型とテストで固定する。
- pack shared lock の所有者を storage に固定し、VRW は reader を借りる。

---

## 11. 移行手順

1. **O0**: 現 HEAD の 100k 再ベースライン
2. **U0**: fsync のみの unsafe プロトタイプを storage policy で実装し、効果を測定
3. **V1**: `metro-vrw` crate の骨格（Actor / Scope / Policy / Tx / Backend）
4. **V2**: ref / index / object write を VRW へ（挙動不変）
5. **V3**: worktree / checkout / repo file write を VRW へ
6. **V4**: 境界チェックを CI に追加（負例テスト付き）
7. **V5**: `metro-storage` から write API を削除
8. **A1**: capability schema / grant / audit / `addon list` 表示
9. **A2**: `worktree.write` / `worktree.delete` + staging + `repo.apply`
10. **A3**: `repo.stage` / `repo.commit`（official-only）
11. **D31**: official native profile は A3 の後に再承認
12. **並行**: status / diff / fsck の読み取り最適化を別トラックで進める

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
- Git の版と `core.fsync` / `core.fsyncMethod` を表に併記する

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

### 12.4 受入テスト

1. **unsafe × 電源断**: add / commit / checkout の各境界で 10 サイクル。
   コミット済み object が失われないこと。
2. **commit 不変条件**: unsafe でも object 欠落 index の commit が失敗すること。
3. **gc / pack**: unsafe でも pack publish / prune が critical で動くこと。
4. **addon apply のデータ保護**: dirty / untracked 拒否、crash 後の rollback、byte 一致。
5. **grant の非移送**: repo コピー / device 変更で再同意。
6. **同意後の改ざん検出**: 展開ツリー変更で `addon run` 拒否。
7. **lock**: 2 line の並列 commit、repo→line→nested の順序、自己 deadlock なし。
8. **境界チェックの負例**: `metro-core` に `fs::write` を入れたら CI が落ちる。
9. **path / staging 敵対試験**: `..`、絶対パス、`.metro`、NUL、予約名、symlink 差し替え。
10. **API 版の相互運用**: api=1 が新 metro で動く、api=2 + permissions 併記を拒否。
11. **性能パリティ**: V2/V3 前後で 2k 構造カウンタと 100k が退行しない。
12. **profile counters**: `file_fsync` / `worktree_dir_fsync` の移設後も perf gate が通る。

---

## 13. 保留・将来

- OS sandbox（D34 候補）
- `repo.ref` / `net` capability
- zstd level / worker 既定値の unsafe 最適化
- `repo.checkout` など高レベル write API
- `.nmaps` 拡張子（現時点では採用しない）
- 別バイナリ `metro-unsafe` の要否
- status / diff / fsck の読み取り最適化

---

## 14. 正式決定文

### D30

`durability.mode = "unsafe"` を追加する。ベンチマーク専用の明示 opt-in とし、
object / ref / index / repo config / worktree / audit の fsync を省略する。
commit 時の object 存在・型検証、pack の fsync と再読み、gc / pack / prune は
critical 固定とする。既定は `critical`、CI は critical のみ。
D15 の commit 検証と D1 の critical 合格条件は維持する。

### D31

official native は `.maps` の manifest と official key で表現する。
`.nmaps` 拡張子は採用しない。`runtime = "exec"`、official key、完全一致 platform、
`[addon.native] official = true` を要求する。official でも D32 の consent は必須。

### D32

D23 を改訂し、`manifest = 2` / `api = 2` の capability model を追加する。
既定 deny、repo-local grant、digest / version / repo / device 一致、明示同意、
host-mediated write、staging + `repo.apply`、audit、revoke を必須とする。
`repo.commit` は初期版 official-only。raw `.metro` アクセスは禁止する。
dirty / untracked の保護、rollback、起動時 digest 再検証を含む。

### D33

`metro-vrw` を新設し、repo / worktree の write をすべて VRW の transaction に集約する。
VRW は VCS の意味論を持たず、core が transaction closure の中で意味論を実行する。
`metro-storage` は read-only の物理層、`metro-core` は VRW のクライアントとする。
D30 / D32 は VRW の policy として実装する。

---

## 15. 実装状況（v1.1）

- U0 実装済み: `Durability`、`durability.mode = "unsafe"`、object / ref / index / worktree の fsync 省略、
  `init --durability unsafe`、status / commit / fsck の警告。
- 未実装: `metro-vrw` crate、config get/set、audit fsync 省略、addon capability、
  official native profile、read path 最適化。
- 10k add 参考値: critical 2.457 s / unsafe 0.648 s（約3.8倍）。
  詳細は `docs/bench/2026-11-20-unsafe-u0.md`。

---

## 16. 実装状況（v1.2）

- V1 実装済み: `crates/metro-vrw` を追加。
  - `Actor` / `Scope` / `Policy` / `VrwError` / `RelPath` / `RepoPath` / `WritePath` /
    `WorktreeChange` / `Tx` / `Vrw::transaction`。
  - repo file の atomic write、object write、worktree put/delete/rename、line/repo lock。
  - path 検証、addon write 拒否、unit test 4 件。
- §15 の「未実装: `metro-vrw` crate」は §16 で更新する。
- V2 で `metro-core` の ref / index / object write を VRW 経由にする。
  typed `replace_index` / `cas_ref` は V2 で追加する。
- 未実装: config get/set、audit fsync 省略、addon capability、official native profile、
  read path 最適化。

---

## 17. 実装状況（v1.3）

- V2a 実装済み:
  - `metro-core` が `metro-vrw` に依存。
  - `Repository` が `Vrw` を保持し、`execute_unlocked` で core の既存 lock 下から VRW を使う。
  - index write / `index.next` → `index` rename、ref write を VRW 経由にした。
  - `CoreError::Vrw`、`VrwError::is_retryable`、`atomic_replace_with` を追加。
  - full CI 10 spec / 1,965 green。
- V2b 未実装:
  - tree / commit / remote object write の VRW 経由化。
  - typed `replace_index` / `cas_ref`。
  - core の lock 所有を VRW に移すのは V3。
- `execute_unlocked` は「呼び出し側が lock を保持している」前提。V3 で削除する。

---

## 18. 実装状況（v1.4）

- V2b 実装済み:
  - `ObjectWriter` 抽象を `metro-core::tree` に追加。
    `ObjectStore` と `metro_vrw::Tx` の両方が実装する。
  - tree / commit / remote object write を `Vrw::tx_unlocked` 経由にした。
  - `Tx::write_object` / `write_object_deferred` / `flush_objects` を追加。
- V2b の残り:
  - add の blob / chunk write（`stage_entry` / `chunk_and_store`）はまだ `ObjectStore` 直接。
  - merge conflict blob write も直接。
  - typed `replace_index` / `cas_ref` は未追加（V2a は byte-oriented）。
- V3 で core の lock 所有を VRW に移し、`execute_unlocked` / `tx_unlocked` を削除する。

---

## 19. 実装状況（v1.5）

- V2c 実装済み:
  - add の blob write と chunk write を `Tx` 経由にした
    （`stage_entry` / `chunk_and_store`）。
  - merge conflict の blob write を `ObjectWriter` 経由にした。
  - `Repository::replace_index` / `Repository::cas_ref` を typed helper として追加。
    `metro-vrw` が core に依存しないため、typed helper は core 側に置く。
- V2c 完了。V3 で core の lock 所有を VRW に移す。
- `execute_unlocked` / `tx_unlocked` は V3 まで残る。

---

## 20. 実装状況（v1.6）

- V3a 実装済み:
  - `Repository::write_current_head` の repo lock を `Vrw::transaction(Scope::Repo, ...)` に移した。
  - これにより、この経路では core が lock を取らず VRW が所有する。
- V3b 未実装:
  - add / commit / checkout / merge / reset / gc の lock 所有移行。
  - `execute_unlocked` / `tx_unlocked` の削除。
  - line lock と repo lock の既存挙動（2 line 並列 commit）の維持テスト。
- V3 は一括ではなく、経路ごとに移行する。

---

## 21. 実装状況（v1.7）

- V3b（commit）実装済み:
  - 公開 `commit` / `commit_signed` / `commit_empty` は
    `Vrw::transaction(Scope::Line(self.line_id), ...)` で line lock を VRW が所有する。
  - `commit_with_tx` が渡された `Tx` で tree / commit / index / ref を書く。
  - sideline 内部の `commit_locked` はまだ core lock + `tx_unlocked` を使う。
- V3b の残り:
  - add / checkout / merge / reset / gc の lock 移行。
  - `execute_unlocked` / `tx_unlocked` の削除。
  - 2 line 並列 commit の回帰テスト。

---

## 22. 実装状況（v1.8）

- V3c（add / checkout）実装済み:
  - `stage_file` / `add_paths` / `add_all_tracked` は
    `with_line_tx` で line lock を VRW が所有する。
  - `checkout` / `checkout_force` は `with_line_tx` + `checkout_inner_tx`。
  - `stage_files` / `stage_into_index` は `Tx` を受け取る。
- V3c の残り:
  - merge / reset / gc の lock 移行。
  - sideline 内部の `commit_locked`。
  - `execute_unlocked` / `tx_unlocked` の削除。
  - 2 line 並列 commit の回帰テスト。

---

## 23. 実装状況（v1.9）

- V3c（reset）実装済み:
  - `reset --soft` / `--mixed` / `--hard` を `with_line_tx` に移行。
  - `reset_hard_tx` / `reset_tx` が `Tx` で index / ref を書く。
- 並行実装計画 `docs/PARALLEL-PLAN.md` v1.0 を追加。
- V3c の残り:
  - merge / gc。
  - sideline 内部の `commit_locked`。
  - `execute_unlocked` / `tx_unlocked` の削除。
  - 2 line 並列 commit の回帰テスト。

---

## 24. 実装状況（v2.0）

- V3c（merge / sideline / gc）実装済み:
  - `merge` / `merge_abort` は `with_repo_line_tx`（repo -> line の順で VRW が両 lock を所有）。
  - VRW に `transaction_repo_line` / `lock` / `lock_lines` を追加。`HeldLocks` は不透明な RAII guard。
  - `add_sideline` / `merge_sideline` / `remove_sideline` を VRW transaction に移行し、
    `commit_locked` を削除（`commit_with_tx` を直接呼ぶ）。
  - `lock()` / `repo_lock()` / `lock_all_lines()` は VRW guard を返す。
    `gc` / `gc --pack` / `gc --compact` / `prune-packed` の repo + 全 line lock は VRW 所有。
- 2 line 並列 commit の回帰テストは既存の `commits_on_two_lines_run_concurrently` で担保。
- V3 の残り:
  - line 追加 / switch / recovery が使う `write_index_file` 系の `tx_unlocked` 依存の解消。
  - `execute_unlocked` / `tx_unlocked` の削除。
  - その後 V4 境界チェックへ。

---

## 25. 実装状況（v2.1 / V3 完了）

- `execute_unlocked` / `tx_unlocked` を `metro-vrw` から削除。VRW の `Tx` は必ず lock を保持する。
- `recover_locked` は `Tx` を受け取り、index の再構築・`index.next` の昇格を VRW 経由で行う。
- `add_line` / `add_branchline` は `with_repo_tx`、`change_line` の同一 line 修復・
  `apply_view` / `clear_view` / `recover` / `rebuild_index_from_head` は VRW transaction。
- `change_line` / `remove_branchline` の他 line lock、`remove_sideline` の nested repo lock も
  VRW の `lock` / `repo_lock` に統一。
- 未使用の `replace_index` / `cas_ref`、非 tx の `write_index_file` / `rename_index_file` /
  `write_ref_update` を削除。
- 受入:
  - core の repo / line lock は `Vrw::lock` / `lock_lines` / `transaction*` 経由。
    `WriterLock` の直接取得は init（VRW 構築前）のみ。
  - 2 line 並列 commit は `commits_on_two_lines_run_concurrently`。
  - full CI 10 spec / 1,965 green。
- これで `repository.rs` を W1 が占有する必要がなくなり、W2 / W3 / W4 を並行開始できる。

## 26. 実装状況（v2.2 / V5 storage read-only 完了）

`metro-storage` から write API を削除し、`metro-vrw` に移した。

- `metro_vrw::write`: `atomic_write*` / `atomic_replace*` / `write_worktree_file` /
  `fsync_directory*` / `WriterLock` / `WORKTREE_TEMP_PREFIX` / `init_layout`。
- `metro_vrw::object`: `write_object` / `write_object_deferred` / `flush_pending`。
  `Tx` は保留ディレクトリを持ち、`flush_objects` でまとめて fsync する。
- `metro_vrw::pack`: `write_pack` / `write_pack_from` / `PackSource` /
  `LooseSource` / `PackSetSource` / `PackWriteOptions` / `sync_packs`。
- `metro-storage` に残るもの: decode / verify、pack の load と lock、
  `Durability`（policy 型）、`profile`、`fault`。
- `PackLock` の lock ファイル作成だけが storage の write 例外。
- `scripts/check-storage-readonly.py` が storage への write API 再追加を CI で止める。
- 受入: workspace tests / fault 274 / full CI green。

## 変更履歴（追記）

- 2026-11-20: v1.0 初版。
- 2026-11-20: v1.1 §15 実装状況（U0）を追記。
- 2026-11-20: v1.2 §16 実装状況（V1 / metro-vrw）を追記。
- 2026-11-21: v1.3 §17 実装状況（V2a / ref・index）を追記。
- 2026-11-21: v1.4 §18 実装状況（V2b / tree・commit・remote）を追記。
- 2026-11-21: v1.5 §19 実装状況（V2c / add・merge・typed helper）を追記。
- 2026-11-21: v1.6 §20 実装状況（V3a / write_current_head）を追記。
- 2026-11-21: v1.7 §21 実装状況（V3b / commit）を追記。
- 2026-11-21: v1.8 §22 実装状況（V3c / add・checkout）を追記。
- 2026-11-21: v1.9 §23 実装状況（V3c / reset、PARALLEL-PLAN）を追記。
- 2026-11-21: v2.0 §24 実装状況（V3c / merge・sideline・gc、nested lock）を追記。
- 2026-11-21: v2.1 §25 実装状況（V3 完了 / unlocked API 削除）を追記。
