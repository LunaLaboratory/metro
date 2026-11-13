# 提出方法

このリポジトリ（`src/metro`）は v0.1 を baseline commit とした git リポジトリです。
変更はこの中で commit してください。

## 1. 作業開始

```sh
cd src/metro
git log --oneline          # baseline を確認
git status                 # クリーンであること
```

## 2. 提出物

次のどちらか。

### A. git bundle（推奨）

```sh
cd src/metro
git bundle create ../../submission.bundle --all
```

### B. patch

```sh
cd src/metro
git format-patch --stdout origin/main > ../../submission.patch
# baseline がタグなら:
git format-patch --stdout v0.1-baseline > ../../submission.patch
```

## 3. 提出前に確認

```sh
cargo build --release --locked -p metro-cli
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked
METRO_BIN=$PWD/target/release/metro sh ../../acceptance.sh
```

最後のコマンドが `acceptance: all tests passed` になっていること。
`acceptance.sh` は変更しないこと（採点では同梱の別コピーを使う）。

## 4. 報告

`../REPORT.md` を埋めて、`submission.bundle`（または patch）と一緒に返す。
