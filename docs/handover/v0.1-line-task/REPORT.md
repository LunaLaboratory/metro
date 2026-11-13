# 実装報告

- 名前:
- 日付:
- 対象 commit（開始時）: d762962d

## 1. 実装したこと

（line のストレージ、CLI、切り替え、close/end、tag など）

## 2. 設計メモ

- line の識別子:
- `line.toml` の項目:
- ロック順序:
- `change` の commit point:
- `--line` / `METRO_LINE` / `.metro/current` の解決順:

## 3. テスト結果

```text
cargo test --workspace --locked
（結果を貼る）

cargo test -p metro-core --features fault --locked
（結果を貼る）

METRO_BIN=... sh ../acceptance.sh
（結果を貼る。最後の 3 行だけでよい）
```

## 4. 変更点の概要

```text
（git diff --stat など）
```

## 5. 既知の制限・未実装

- 対象外（branchline / sideline / merge / remote / pack / gc / 署名）は未実装。
- 気づいた v0.1 の不具合があれば書く。

## 6. 判断に迷った点

（仕様の解釈、テストの意図、v0.1 との整合性など）

## 7. 所要時間

- 実装:
- テスト:
- 調査:

## 8. 再現手順

```sh
cd src/metro
cargo build --release --locked -p metro-cli
METRO_BIN=$PWD/target/release/metro sh ../acceptance.sh
```
