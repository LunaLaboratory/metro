# metro v0.1 → v0.2 line モデル実装テスト

これは **v0.1 最終スナップショット**（commit `d762962d`, 2026-11-05）と、
**v0.2.0 line モデルを実装する課題**、そして**ブラックボックスの受入テスト**を
まとめたパッケージです。

実装の正解は入っていません。受入テストを通すのが課題です。

---

## 構成

| パス | 内容 |
|---|---|
| `VERSION.md` | v0.1 スナップショットの事実（commit、機能、制限） |
| `TASK.md` | **課題**: 実装する範囲と振る舞い |
| `NOTES.md` | ビルド・テスト・環境の注意 |
| `ACCEPTANCE.md` | 合格条件と採点、実行方法 |
| `REPORT.md` | 提出時の報告テンプレート |
| `SUBMISSION.md` | 提出方法（git bundle / patch） |
| `BASELINE.md` | 開始時点（v0.1）の受入テスト結果 |
| `acceptance.sh` | 受入テスト本体（**変更禁止**） |
| `baseline-output.txt` | v0.1 で `acceptance.sh` を実行した出力 |
| `src/metro/` | v0.1 のソース一式（git リポジトリ、target なし） |

---

## はじめかた

1. `VERSION.md` で出発点を確認する。
2. `TASK.md` で実装範囲を読む。
3. `NOTES.md` の手順でビルドし、v0.1 のテストが通ることを確認する。
4. `ACCEPTANCE.md` の手順で受入テストを実行する（最初は失敗する）。
5. 実装する。`acceptance.sh` がすべて通るまで繰り返す。
6. v0.1 のテスト（`cargo test --workspace --locked`）も緑のままにする。
7. `REPORT.md` を埋めて返す。

```sh
cd src/metro
cargo build --release --locked -p metro-cli
METRO_BIN=$PWD/target/release/metro sh ../acceptance.sh
```

`src/metro` は v0.1 を baseline commit とした **git リポジトリ**です。
変更はそこで commit し、`SUBMISSION.md` の方法で提出してください。

---

## ルール

- `acceptance.sh` と `baseline-output.txt` は**変更しない**。通すのは実装側。
- v0.1 の既存テストを削除・改変して通さない。テストは追加してよい。
- 対象は **v0.2.0 line モデルまで**。branchline / sideline / merge / remote /
  pack / gc / 署名は対象外（`TASK.md` §6）。
- v0.2 以降の実装（本家の後続コミット）を参照しない。テストの意味がなくなる。
- 迷ったら `TASK.md` の「必須の振る舞い」と受入テストの名前を根拠にする。

---

## 動作環境

- 第一選択: **WSL2 Ubuntu 24.04 / ext4**（受入テストはこの環境で検証済み）
- 第二選択: **Windows 11 / NTFS**（`NOTES.md` の注意を読む）
- macOS / ARM64 は対象外。
