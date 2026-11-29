# AGENTS.md (metro standalone)

このリポジトリは metro 単体のスタンドアローン git です。
2026-11-29 に monorepo (`D:\Workspace\main` の `projects/software/metro` + `release/metro`) から
履歴を path-rewrite して切り出した。`release/metro/` は `release/`、プロジェクト直下はリポジトリ直下。

## 構成

| パス | 用途 |
|------|------|
| `crates/` | Rust workspace (metro-cli / metro-core / metro-vrw / metro-storage ほか) |
| `docs/` | 仕様・決定・リリースノート |
| `scripts/` | CI・ベンチ・検証スクリプト |
| `verify/` | 検証 spec |
| `release/` | 配布物 (`v0.3.x/v0-3-x.tar.gz` と checksums) |
| `sdk/` / `addon/` / `package/` | addon SDK とサンプル |

## ビルド / テスト

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
sh scripts/ci.sh          # full CI (WSL/Linux 推奨)
```

配布物は `cargo build --release -p metro-cli`。クロスビルドは `docs/RELEASE.md`。

## 運用

- 破壊的変更 (`git reset --hard`、大量削除、force push) は行わない。
- 変更は小さく commit し、リリース時は `release/` に成果物と checksums を置く。
- リリース手順と checksum の記録は `docs/RELEASE.md` と `docs/V0.3-RELEASE.md`。
- 時刻は `YYYYMMDDHHMMSS0900` (+9)。
