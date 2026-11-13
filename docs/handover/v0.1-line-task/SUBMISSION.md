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
git add -A
git commit -m "implement v0.2.0 line model"
git bundle create ../../submission.bundle --all
```

### B. patch

```sh
cd src/metro
git add -A
git commit -m "implement v0.2.0 line model"
git format-patch --stdout v0.1-baseline > ../../submission.patch
```

## 2.1 提出物に含めないもの

**作業フォルダを丸ごと tar しない。** 次のものは送らない。

- `target/`（ビルド成果物。数百 MB になる）
- `acceptance-work/`（受入テストの一時ディレクトリ）
- 元の配布 tarball（`metro-v0.1-line-task-*.tar.gz`）
- `.metro/`（テストで作ったリポジトリ）

送るもの:

```text
submission.bundle   （または submission.patch）
REPORT.md
grading/results/    （採点スクリプトを自分で回した場合）
```

> 参考: 作業フォルダ全体を tar すると 130 MB を超えることがある。
> bundle は通常数十 KB で済む。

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
