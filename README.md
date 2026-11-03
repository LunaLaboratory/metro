# metro

Git に似た操作感を持つ独自のバージョン管理システムです。branch と worktree を `line` に統合する構想ですが、v0.1 は **単一 line（central）の最小核** に絞っています。

## 状態

v0.1 は実装検証中。`metro-format` の object encode/decode、`metro-storage` の loose object store / writer lock、`metro-core` の init / ref / index / commit pipeline / fsck / fault injection は実装済み。

- `crates/metro-domain`: 型・不変条件（std のみ）
- `crates/metro-format`: wire format（blake3）
- `crates/metro-storage`: loose object store / zstd / writer lock
- `crates/metro-core`: init / ref / index / commit pipeline / recovery
- `crates/metro-cli`: `metro` バイナリ
- `crates/metro-test-support`: crash/failure test support（dev only）
- `addon/` / `package/`: v0.2 以降（README のみ）

## ドキュメント

v0.1 の規範:

- `docs/FORMAT.md`: object / index / ref / config の wire format（唯一の正本）
- `docs/STORAGE.md`: 永続化・原子性・single writer・データ安全
- `docs/TRANSACTIONS.md`: commit point と障害時の扱い
- `docs/RECOVERY.md`: 起動時復旧と fsck
- `docs/COMMANDS.md`: v0.1 の CLI 契約
- `docs/ARCHITECTURE.md`: crate 構成と依存方向
- `docs/FILESYSTEM.md`: OS / FS ごとの保証とテスト対象
- `docs/SECURITY.md`: 脅威モデルと必須対策
- `docs/RELIABILITY.md`: fsck / crash 状態テスト / 次の reliability 作業
- `DEPENDENCIES.md`: 依存と MSRV

構想・v0.2 以降:

- `docs/SPEC.md`: プロダクト構想
- `docs/TECH.md`: 技術構想
- `docs/LINES.md`: branchline / sideline 設計（v0.2 / v0.3）

矛盾する場合、v0.1 の format / storage / transaction / CLI は上記 5 文書を優先します。

## v0.1 の範囲

- `init` / `add` / `commit` / `status` / `log` / `diff` / `show` / `checkout`
- `reset --soft` / `reset --mixed`
- `fsck`
- 単一 line（`central`）
- single writer / multiple reader
- `critical` durability
- `index.next` による commit 後の index 追従

v0.1 に含めない:

- tag / line / change / end / close / branchline / sideline
- merge / remote / clone / push / pull
- chunking / packfile / gc / view / pinned
- owners / policy / keys / signatures / hash-chain audit
- `reset --hard`
- addon / package

## ビルド

```sh
cargo check --workspace
cargo test --workspace --locked
```

## 設計の要点

- object は immutable、content-addressed
- ref 更新は単一ファイルの atomic replace。これが commit point
- object を fsync してから ref を更新する
- untracked file は暗黙に削除しない
- index は再構築可能なキャッシュ
- writer は repo-wide lock。reader は lock を取らない
- 不明な format / version / kind は拒否する

## 実装順

1. `FORMAT.md` の test vector を固定（完了）
2. object store / writer lock（完了）
3. ref / index / init / commit pipeline / index.next（完了）
4. fsck / 状態ベース crash test / fault injection（完了）
5. CLI の最小コマンド（次）
6. status / log / diff / show / checkout / reset
7. 実プロセス kill / Linux / ARM64 実機検証

branchline / sideline / chunking / owners / policy / keys / merge / remote は v0.2 以降です。
