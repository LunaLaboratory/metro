# Architecture

- 版: 1.0-draft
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
