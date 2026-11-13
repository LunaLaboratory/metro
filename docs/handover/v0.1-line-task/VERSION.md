# 出発点: v0.1 最終スナップショット

- commit: `d762962d`（2026-11-05 21:06:52 +0900）
- ブランチ: `metro`（本家リポジトリ）
- 状態: v0.2 の作業を始める直前。v0.1.x hardening 完了。

## 1. 含まれるもの

```text
src/metro/
├── crates/
│   ├── metro-domain      型・不変条件（std のみ）
│   ├── metro-format       wire format（BLAKE3）
│   ├── metro-storage      loose object store / zstd / writer lock
│   ├── metro-core         repository / index / ref / commit / status / diff / worktree / recovery / fsck
│   ├── metro-cli          metro バイナリ
│   ├── metro-fuzz         decode fuzz
│   └── metro-test-support crash/failure test support（dev のみ）
├── docs/                  FORMAT / STORAGE / TRANSACTIONS / RECOVERY / COMMANDS / ...
├── scripts/               検証用
├── addon/ package/        README のみ（v0.2 以降）
├── Cargo.toml / Cargo.lock / rust-toolchain.toml / deny.toml
```

## 2. v0.1 の機能

- `init` / `add`（再帰・`-A`） / `commit` / `status` / `log` / `diff` / `show`
- `checkout`（`--force` あり） / `reset --soft|--mixed`
- `fsck` / `recover`
- 単一 line（`central`）、single writer / multiple reader
- `critical` durability（object fsync → ref 更新、index.next による commit 後追記）

## 3. v0.1 に無いもの（今回の課題で一部を追加する）

- **tag / line / change / close / end**（← 課題の対象）
- branchline / sideline
- merge / remote / clone / push / pull
- chunking / packfile / gc
- 署名 / owners / policy
- `reset --hard`

## 4. 形式

- object: v1（`FORMAT.md` §3）
- index: v1
- ref: v1
- config: v1
- format の freeze は v1.0 まで行わない方針。今回の追加は v1 を壊さないこと。

## 5. テスト

```sh
cargo test --workspace --locked            # 109 passed（14 バイナリ）
cargo test -p metro-core --features fault --locked
cargo run --release -p metro-fuzz --locked -- 1000000
```

- 受入テスト（`acceptance.sh`）は v0.1 では **26 ok / 33 FAIL** で失敗する。
  これは正常（`BASELINE.md`）。

## 6. ビルド環境

- Rust 1.80 以上（`rust-toolchain.toml` を参照）
- edition 2021
- Windows 11 NTFS / WSL2 Ubuntu 24.04 x86_64（ext4）
- ARM64 / macOS は対象外
