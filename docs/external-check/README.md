# metro external check — 手順

このパッケージは metro の性能と整合性を、開発機以外の端末で確認するためのもの。
metro のソースは含まない。バイナリ（または Rust ツールチェーン）だけ用意する。

## 1. 準備

```sh
# どちらか
export METRO_BIN=/path/to/metro          # 既存バイナリ
# または
cargo build --release --locked -p /path/to/metro-src/crates/metro-cli
export METRO_BIN=/path/to/metro-src/target/release/metro
```

## 2. 実行

```sh
sh check.sh
# 小さい端末なら
FILES=500 sh check.sh
```

- 作業ディレクトリは `$WORK`（既定 `./work`）。毎回作り直す。
- 結果は `results/` に出力する。

## 3. 出力

| ファイル | 内容 |
|---|---|
| `results/report.md` | 環境、各操作の wall time、合否、profile |
| `results/results.json` | 機械可読の結果 |
| `results/profile-*.txt` | `METRO_PROFILE=1` の位相別時間 |
| `results/failures.log` | 失敗の詳細（あれば） |

## 4. 判定

`expected.md` を見る。時間の合否は端末ごとの相対比較でよい（絶対値は環境依存）。

## 5. 報告

`results/` を丸ごと返す。可能なら `uname -a`、`df -T .`、CPU 数、メモリ量を `report.md` に含める（`check.sh` が自動で入れる）。
