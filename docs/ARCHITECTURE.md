# Architecture

- 版: 1.2-draft
- 対象: v0.1
- 関連: `FORMAT.md`、`STORAGE.md`、`TRANSACTIONS.md`、`RECOVERY.md`、`COMMANDS.md`

## 1. Crate

```text
crates/
├── metro-domain/       # 型・不変条件。std のみ
├── metro-format/       # wire format。blake3
├── metro-storage/      # object store / atomic write / lock
├── metro-core/         # repository / index / ref / commit pipeline
├── metro-cli/          # bin: metro
└── metro-test-support/ # crash/failure test support (dev only)
```

## 2. 依存方向

```text
metro-cli
    │
    ▼
metro-core ──────────┐
    │                 │
    ▼                 ▼
metro-storage     metro-domain
    │                 ▲
    ▼                 │
metro-format ─────────┘
```

- `metro-domain` は `std` のみ。`std::fs`、`std::time`、OS 固有 path、外部 crate の型を持ち込まない。
- `metro-format` は `metro-domain` と `blake3` にだけ依存する。
- `metro-storage` は `metro-domain` / `metro-format` と、圧縮・lock・temp file の crate に依存する。
- `metro-core` は `metro-domain` / `metro-format` / `metro-storage` に依存する。
- `metro-cli` は `metro-core` に依存する。
- `metro-test-support` は dev-dependency のみ。**production binary に crash hook をリンクしない。**

## 3. 層の責務

| 層 | 責務 | 禁止 |
|---|---|---|
| domain | ObjectId / Tree / Commit / Identity / Blob / 不変条件 | filesystem / clock / OS path / 外部 crate |
| format | header / payload の encode/decode / hash / test vector | filesystem / compression / lock |
| storage | loose object / zstd / fsync / atomic replace / writer lock | CLI / command semantics |
| core | init / ref / index / commit point / recovery decision | CLI parsing / terminal output |
| cli | 引数 / 出力 / 終了コード | direct filesystem / direct object encoding |
| test-support | crash injection / fault matrix | production binary へのリンク |

## 4. 実装順

1. `metro-format` の object encode/decode と test vector（完了）
2. `metro-storage` の object write/read/fsync/writer lock（完了）
3. `metro-core` の init / ref / index / commit pipeline / index.next（完了）
4. `metro-core` の fsck / 状態ベース crash test / fault injection（完了）
5. `metro-cli` の全 v0.1 コマンド（完了）
6. status / log / diff / show / checkout / reset（完了）
7. 実プロセス kill（完了）/ VM 電源断 / WSL2 Ubuntu x86_64 検証（未。ARM64 はリリース前の cross/native build と RPi4 smoke のみ、D27）

## 5. 禁止事項

- domain から `std::fs` / `std::time` / `std::env` を使わない。
- format から filesystem を触らない。
- storage から CLI の都合（表示文字列・終了コード）を持ち込まない。
- `metro-test-support` を `metro-cli` の依存に入れない。
- `target/` や build artifact を commit しない。

## 6. Typed IDs（M-14 / 2026-11-25）

`metro-domain` に `CommitId` / `TreeId` / `BlobId` / `ChunkListId` を追加した。
いずれも `ObjectId` の newtype で、**wire format は変えない**。

型を付ける境界:

- `RefStore::update` / `prepare_update` は `CommitId` を受ける（ref は commit を指す）。
- `Repository::verify_new_commit` は `CommitId` / `TreeId` を受ける。
- 型付き accessor:
  - `Commit::tree_id()` / `Commit::parent_ids()`
  - `TreeEntry::blob_id()` / `tree_id()` / `chunk_list_id()`
  - `ChunkRef::blob_id()`
  - `IndexEntry::blob()` は chunked entry で `None`、`IndexEntry::chunk_list()` は
    chunked entry で `Some`
  - `Repository::read_commit_id()` / `read_blob_id()` / `read_chunk_list_id()` /
    `tree_entries_typed()`（型が違えばエラー）

generic な走査（`ObjectStore::read(ObjectId)`、fsck、reachability）は
`ObjectId` のまま。型の正しさは実行時検証（`object_type` / fsck）でも確認する。
blob / chunk の読み取り API を完全に型付きにするのは段階的に行う。

## 7. Consistent reads（M-19 / 2026-11-25）

`status` と `diff` は lock を取らずに ref と index を別々に読むため、commit の途中で
「新しい ref + 古い index」を観測し得た。

- `Repository::consistent_state()` を追加:
  1. ref → index → ref を読み、前後の ref が一致し、
     `index.head == ref.head` かつ `index.index_generation == ref.generation` なら採用。
  2. 不一致なら数回 retry（`yield_now`）。
  3. それでも不一致なら line lock を取って 1 回だけ読み直す。
     それでも不一致なら `fsck --rebuild-index` を案内して失敗する。
- `status` と CLI `diff`（HEAD / index side）はこの snapshot を使う。
- 通常経路は lock-free のまま。書き込みと競合した場合だけ lock に落ちる。
- `status` は永続的な不一致をエラーにせず、`base_mismatch` / `base_head` を返す。
  - long status は「Index base: out of date」を表示する。
  - `status --json` は `base_mismatch` / `base_head` を追加する。
  - `diff` は一致した snapshot が必要なため strict のまま（`consistent_state`）。

## 8. Chunk threshold（M-5 / M-7 / 2026-11-25）

1 MiB 未満のファイルは chunk 化されず、単一 blob になる。900 KiB のファイルを
少し変えると毎回フル blob が増えるため、閾値を repo 単位で設定できるようにした。

```toml
# .metro/config.toml（既定値なら省略される）
chunk_threshold_bytes = 262144
```

```sh
metro config get chunk.threshold_bytes
metro config set chunk.threshold_bytes 262144
```

- 既定は **1 MiB**（`metro-domain::CHUNK_THRESHOLD_BYTES`）。
- 値は `1..=max_object_size`。0 や上限超えは拒否。
- 設定は `config.toml` に保存され、`add` のたびに参照する。
- 変更は **wire format を変えない**。ただし閾値を跨いだファイルは、
  次に stage したときに blob と chunk list で **ObjectId が変わる**（M-7）。
  古い object は履歴から引き続き読める。既存ファイルを一括で移行はしない。
- 変更は audit log に `config.chunk_threshold_bytes=<old>-><new>` として残る。
- 新規 repo では大きいファイルを追加する前に設定するのが望ましい。

