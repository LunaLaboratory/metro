# metro external check（低性能端末での検証手順）

- 版: 1
- 日付: 2026-11-12
- 対象: metro v0.3（pack / compaction / prune / checkout を含む）
- 目的: 開発機（WSL ext4 / 12 vCPU）以外の環境で、性能と整合性を確認する

このディレクトリは**検証パッケージの原本**。`scripts/make-external-package.sh` が tar.gz にまとめる。端末側にはエージェントがいる前提で、手順・スクリプト・期待値だけを渡す（metro のソースは含めない）。

---

## 1. パッケージの作成（開発機）

```sh
sh scripts/make-external-package.sh
# => .local/temp/metro-external-check-<commit>.tar.gz
```

## 2. 端末側の準備

- metro のバイナリを用意する（どちらか）。
  - 開発機で `cargo build --release -p metro-cli` した `metro` をコピーする（同じ OS / arch のみ）。
  - 端末で `cargo build --release --locked -p metro-cli` する（Rust ツールチェーンが必要）。
- `METRO_BIN` でバイナリのパスを指定する。
- Windows の `metro.exe` を WSL から起動する場合、profile の `[count]` を読むには `WSLENV=METRO_PROFILE` を設定する（WSL interop は既定で環境変数を渡さない）。`check.sh` は `METRO_PROFILE=1` を付けて実行する。

## 3. 実行

```sh
tar xzf metro-external-check-<commit>.tar.gz
cd metro-external-check-<commit>
METRO_BIN=/path/to/metro sh check.sh
```

- 既定は 2,000 files（`FILES=2000`）。非力な端末では `FILES=500` から始めてよい。
- `check.sh` は毎回リポジトリを作り直す。作業ディレクトリは `$WORK`（既定 `./work`）。
- 結果は `results/` に出力される（`report.md`、`results.json`、profile、失敗ログ）。

## 4. 判定

`expected.md` の表に従う。最低限、次がすべて満たされること。

| 項目 | 期待 |
|---|---|
| `fsck` | 各段階で exit 0 |
| add / commit / status | exit 0、件数が期待どおり |
| checkout | 内容が復元され、untracked が残る |
| pack / prune / compact | exit 0、`packs/` が 1 つに統合される |
| pack 後の読み込み | `log` / `show` / `checkout` が動く |
| 時間 | wall time を記録（合否は端末の相対比較で判断） |

## 5. 報告

`results/` をそのまま返す（tar.gz 可）。`report.md` に次が入る。

- `uname -a`、CPU 数、メモリ、ファイルシステム種別
- metro の commit / バイナリのビルド条件
- 各操作の wall time（cold / warm）
- `METRO_PROFILE=1` の位相別時間
- 失敗したチェックとログ

## 6. 注意

- 端末のファイルシステムが NTFS / exFAT / SMB の場合、`fsync` の意味が変わる。結果には FS 種別を必ず添える。
- 電源断試験はこのパッケージの対象外（別途 VM で行う）。
- `gc --prune-packed` は pack に検証済みコピーがある loose object だけを削除する。失敗してもデータは失われない。
