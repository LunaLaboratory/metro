# metro v0.1 STORAGE

- 版: 1.0-draft
- 状態: v0.1 の永続化・原子性・データ安全の規範
- 日付: 2026-11-02
- 関連: `FORMAT.md`（wire format）、`TRANSACTIONS.md`（commit point）、`RECOVERY.md`（復旧）

---

## 1. リポジトリ配置

```text
.metro/
├── config.toml
├── refs/
│   └── lines/
│       └── <line-id>          # ref v1
├── objects/
│   ├── <xx>/<62hex>           # object files
│   └── tmp/                   # object 一時ファイル
├── packs/                     # v0.3（D14）
│   ├── pack-<id>.pack
│   ├── pack-<id>.idx
│   └── tmp/                   # pack/index 一時ファイル
├── lines/
│   └── <line-id>/
│       └── index              # index v1
├── audit/
│   └── log.jsonl              # plain append
├── locks/
│   ├── write.lock             # persistent writer lock
│   └── packs.lock             # pack-set shared / exclusive lock（v0.3）
└── tmp/                       # index/ref/config の一時ファイル
```

- v0.1 は 1 line（`central`）のみ。`line-id` は `config.toml` に記録する。
- `checkouts/` / `trash/` / `transactions/` / `recovery/` / `gc/` は v0.2 以降。v0.1 では作らない。
- `refs/tags/` は v0.2。v0.1 では作らない。
- `.metro` は central の status / add から除外する。
- ルートの working tree が central の checkout。

---

## 2. 原子書き込み

すべてのメタデータ書き込みは次の順序で行う。

```text
1. 同一ディレクトリに一意な temp file を作る
2. 内容を書く
3. file を flush + fsync（Unix: fsync / Windows: FlushFileBuffers）
4. 最終パスへ atomic replace
5. 親ディレクトリを fsync（Unix のみ。Windows は best-effort）
```

- object は header を非圧縮、payload を zstd 圧縮して書く（`FORMAT.md` §3）。
- object の temp は `objects/tmp/` に置く。`objects/<xx>/` への rename は同一ボリューム。
- ref / index / config の temp は `.metro/tmp/` に置く。
- temp file 名は `<pid>-<random>.tmp`。内容の意味は持たせない。
- Windows の atomic replace は `ReplaceFileW` 相当を使う。`std::fs::rename` は既存ファイルを置換できない場合があるため、`tempfile` の persist / `MoveFileExW` をラップする。
- Unix では rename 後に親ディレクトリを fsync する。これを省略すると、電源断で rename が失われる可能性がある。
- **directory fsync はバッチ化できる**（`write_deferred` + `flush_pending_dirs`）。各 object の file fsync は維持し、directory だけをまとめて同期する。deterministic な順序として、add は index 更新前、commit は ref 更新前に flush する。
- Windows にはディレクトリ fsync がない。file の FlushFileBuffers と replace を使い、directory の耐久性は best-effort とする。この差は `STORAGE.md` の検証項目に含める。

---

## 3. Durability

v0.1 の `config.toml`:

```toml
[durability]
mode = "critical"
```

- v0.1 は `critical` のみ。
- `critical` の意味:
  1. object / tree / commit を書く
  2. 各 object の file を fsync する（directory fsync はバッチでまとめる）
  3. object の親ディレクトリを flush で fsync する
  4. 参照先 object の存在と型（header）を検証する（内容 hash は fsck）
  5. ref を temp に書き、fsync する
  6. ref を atomic replace する
  7. ref の親ディレクトリを fsync する
  8. ここまでで commit 成立
  9. index を更新する（後述）
  10. audit を append する（best-effort）

- **object の file fsync 前に ref を更新してはならない。** directory fsync はバッチ化できるが、ref 更新前に flush 済みであること。
- ref が指す object が存在しない状態は `CorruptRepository`。書き込みを拒否する。
- `none` / `all` は v0.2。v0.1 では設定を受け付けない。

---

## 4. Index の更新

- `add` は index のみを atomic write する。ref は変更しない。
- `commit` / `reset` は `index.next` を使う。

### 4.1 commit / reset の index.next

```text
1. 新しい index を .metro/lines/<id>/index.next に書く
2. index.next を fsync する
3. ref を atomic replace する（commit point）
4. index.next を index に atomic replace する
5. 親ディレクトリを fsync する
```

- `index.next` は「ref 更新後に適用する index」を表す。
- crash 後に `index.next` が残っている場合:
  - `index.next.head == ref.head` かつ `index.next.index_generation == ref.generation` なら rename して完了。
  - 一致しなければ破棄する（ref 更新前に crash した）。
- `index` の `head` / `index_generation` は診断用。単一 writer の v0.1 では、これらを理由に add/commit を拒否しない。
- `reset --soft` は index の entry を変えず、head / generation だけを新しい ref に合わせる。
- `reset --mixed` は新しい ref から index を再構築する。
- `index` が破損した場合は `metro fsck --rebuild-index` で HEAD から再構築する。staged 変更は失われるため、明示操作にする。

---

## 5. 単一 writer / 複数 reader

v0.1 は **Single Writer / Multiple Reader**。

- 書き込みコマンドは `.metro/locks/write.lock` に対して `fs4` の排他ロックを取る。
- `write.lock` は **削除しない persistent file**。lock ファイルを unlink すると、待機中のプロセスが別 inode をロックする事故が起きる。
- OS がプロセス終了時に lock を解放するため、stale lock の自動削除は不要。
- 読み取りコマンドは lock を取らない。ref / index は atomic replace なので、reader は古いか新しいかのどちらかを読む。
- lock 取得の timeout は既定 5 秒。取得できなければ `RepositoryBusy`（retryable）。
- `unlock` コマンドは v0.1 では提供しない。
- recovery は writer lock の下で、書き込みコマンドの開始時に実行する。

将来の line 単位 lock は v0.2 以降。v0.1 の `write.lock` は repo-wide。

---

## 6. データ安全

### 6.1 untracked file

- **untracked file を暗黙に削除してはならない。**
- `checkout` / `reset` / `commit` は untracked file を削除しない。
- `add -A` は index に載っている tracked path の削除だけを stage する。untracked file は stage しない。

### 6.2 checkout

- 書き込み対象は tree の entry のみ。
- 削除してよいのは、**更新前の index に tracked として存在し、更新後の tree に存在しない path** だけ。
- 更新対象の tracked file が working tree で変更されている場合（index と hash が違う）は拒否する。
- `--force` は明示操作。staged / dirty を上書きする（untracked は上書き・削除しない）。
- 未追跡の同名 file がある場合、上書きせず拒否する。
- symlink の親子衝突（`a` が symlink で `a/b` が entry）を拒否する。
- Windows の reparse point / junction は v0.1 では拒否する。symlink は `FORMAT.md` の mode 120000 と `config.toml` の `symlinks` 設定に従う。v0.1 は Windows でテキスト代替を既定にする。

#### 6.2.1 checkout の durability（D16）

- worktree は**派生ビュー**であり、リポジトリの正本は object / index / ref。checkout のファイル書き込みに per-file の fsync は行わない。
- 順序: 全ファイルを temp → rename → **触れたディレクトリを 1 回ずつ fsync** → **index を atomic write**。
- 並列化（`METRO_CHECKOUT_WORKERS`）しても順序は同じ。**全 worker の完了を待ってから** dir fsync と index 書き込みを行う。
- 書き込む index は、**書き込み後の stat（size / mtime / ctime / mode）で再構築**する。これにより checkout 直後の `status` が全ファイルを hash せずに済む。
- 途中でクラッシュした場合、worktree は部分的に更新され、index は更新前のまま。`status` が差分として報告し、再実行した `checkout` が修復する。**リポジトリの object / ref は壊れない。**
- untracked file は書き込み対象にも削除対象にもならない。
- 個々のファイル置換は atomic（temp + rename）。checkout 全体の atomicity は保証しない（journal は未実装）。

### 6.3 path

- UTF-8 のみ。非 UTF-8 は `UnsupportedPathEncoding`。
- `/` 区切り。`\` は path 区切りとして扱わない。
- `..`、絶対パス、drive letter、UNC、`.metro`、Windows 予約名、末尾ドット/空白を拒否する。
- 大小文字違いの衝突を Windows で検出し、`CaseCollision` として拒否する。
- 長さは `max_path_bytes` 以下。

---

## 7. fsck

`metro fsck` は読み取り専用で次を検査する。

1. すべての object の magic / type / version / payload_len / hash（loose と pack の両方）
2. ref の magic / version / checksum / generation / head
3. ref が指す commit の存在
4. commit の tree / parents の存在
5. tree の name / mode / kind / 重複 / 深さ / path 長 / symlink 親子衝突
6. index の checksum / entry / blob_id の存在
7. `objects/tmp` / `packs/tmp` / `tmp` の不完全 temp file
8. 到達不能 object（report のみ。削除しない）
9. `index.next` の残骸（ref と一致すれば rename、しなければ report）
10. pack の magic / version / count / checksum / index の整合（D14）

- `fsck` は破壊的修復を自動で行わない。
- `--rebuild-index` は明示操作。staged 変更は失われる。
- `--prune-temp` は明示操作。temp file を削除する。
- pack の読み込み時に壊れた pack / index は読み飛ばし、`fsck` が error として報告する（1 つの pack の破損でリポジトリ全体が読めなくならない）。

---

## 7.1 pack（v0.3、D14）

- 形式・公開順序・検証は `PACK.md`。`objects/` と `packs/` は共存する。
- 読み込みは **loose 優先、なければ pack index**。`object_type` / `exists` は pack index のメタデータのみで答える（I/O なし）。
- `metro gc --pack` は loose object を 1 つの pack にまとめ、**loose は削除しない**。
  - 既に pack にある object は再格納しない（増分・冪等）。
  - pack に入れる前に内容を検証する（壊れた loose object があれば中断）。
  - repo-wide lock と全 line lock を取る（`gc` と排他）。
- `metro gc --prune-packed` が **pack に検証済みコピーがある loose object** を削除する。
  - `locks/packs.lock` の shared（reader）/ exclusive（pruner）ロックで排他する。shared ロックは `PackSet` が保持する。
  - 削除前に pack から読み直し、**object hash が id と一致**することを確認する。
  - 冪等・再実行可能。途中失敗では残りの loose を次回削除する。Windows の削除競合はその object を残す。
  - 削除した fanout directory を fsync する。
- `metro gc --compact` が複数 pack を 1 つに統合する（重複除去、旧 pack 退役）。破損 pack があれば中断する。
- `gc --pack` / `gc --compact` は共通の pack builder（並列 read + 単一 writer）を使う。worker は `METRO_PACK_WORKERS`。
- 到達不能 object の削除（`gc`）と pack 内 object の削除（compaction へのフィルタ統合）は別フェーズ。

---

## 8. バックアップ / 復元

- バックアップ対象は `.metro/` と working tree。
- `.metro/objects/` は content-addressed。`fsck` が通れば object は完全。
- `audit/log.jsonl` は plain append。v0.1 では正しさの根拠にしない。
- 復元後は `metro fsck` を実行する。
- リポジトリ移動時は `.metro` 内に絶対パスを保存しない（v0.1 は 1 line・外部 checkout なし）。

---

## 9. Windows / Linux の差異

| 項目 | Linux | Windows |
|---|---|---|
| file fsync | `fsync` | `FlushFileBuffers` |
| directory fsync | 可能 | なし（best-effort） |
| atomic replace | `rename` | `ReplaceFileW` 相当 |
| file identity | dev + ino | volume serial + 128-bit file ID |
| symlink | 実体 | 既定はテキスト代替 |
| reparse point | n/a | v0.1 は拒否 |
| long path | n/a | long path 有効化を前提。失敗時は明示エラー |
| case sensitivity | 区別 | 大小文字衝突を検出 |

v0.1 の受け入れ条件には、Windows と Linux の両方で `fsck` が通ることを含める。ARM64 は Linux と同じ経路で検証する。

---

---

## V5 追記: read-only physical layer（2026-11-21）

本節は v1.0 の記述を上書きせず、V5 以降の実装境界を追記する。

- `metro-storage` は **read-only**。decode / verify / pack の load と lock /
  `Durability` policy 型 / `profile` / `fault` だけを持つ。
- 本文書が「storage が行う」と書いている write（temp → fsync → rename → dir
  fsync、object write、pack publish、writer lock）は `metro-vrw` の
  `write` / `object` / `pack` モジュールが行う。
- 原子性・順序・durability の意味は変えない。実装の置き場所だけが変わった。
- `scripts/check-storage-readonly.py` が storage への write API 再追加を CI で
  止める（pack lock の 2 行だけ allowlist）。
