# 端末側エージェントへの指示

あなたはこの端末で metro の外部検証を実行するエージェントである。目的は**性能の記録**と**整合性の確認**であり、metro の改造ではない。

## やること

1. `README.md` を読み、`METRO_BIN` を決める。
2. `sh check.sh`（非力なら `FILES=500 sh check.sh`）を実行する。
3. `results/report.md` と `results/results.json` を確認する。
4. `expected.md` の必須項目がすべて満たされているか確認する。
5. `results/` を tar.gz にまとめて返す。

## やらないこと

- metro のソースを変更しない。`check.sh` も変更しない（記録のみ）。
- 既存ファイルを削除しない。作業は `$WORK` の中だけで行う。
- 失敗を隠さない。失敗したら `results/failures.log` と `report.md` をそのまま返す。
- 電源断試験は行わない（別途 VM で実施）。

## 失敗時の扱い

- `fsck` が 0 以外、または `results.json` の `ok` が false の場合、**そのまま報告**する。修復はしない。
- 時間が開発機より極端に遅い場合も、数値をそのまま報告する（比較は開発側で行う）。

## 報告フォーマット（例）

```text
metro external check
- commit: <hash>
- kernel: <uname -a>
- fs: <df -T .>
- cpu: <nproc> / ram: <free -h>
- files: 2000
- ok: true
- times: add=...ms commit=...ms status=...ms fsck=...ms checkout=...ms pack=...ms prune=...ms compact=...ms
- notes: <あれば>
```
