# 性能保証（v1.0）

v1.0 の性能は **絶対値の SLA ではなく、再現可能な基準値 + 回帰ゲート** として扱う。
数値は開発機（Windows 11 / WSL2、12 vCPU、NVMe、`durability = critical`）で
2026-11 に計測したもの。ハードウェア・FS・ウォーム状態で変わる。

## 1. v1.0 が保証するもの

1. `scripts/perf-gate.sh` の 2k smoke（checkout / fsck / status の wall と fsync 構造）が
   CI で green であること。
2. 100k files / 10 GB の基準値を文書化し、`scripts/nightly-bench.sh` で再計測できること。
3. 回帰した場合に比較できること（`scripts/bench-compare.py`）。
4. durability を下げて数値を稼がないこと（`critical` のまま計測する）。

## 2. 基準値（100k files / 10 GB）

| 操作 | 値 | 条件 |
|---|---:|---|
| 初回 `add .` | 55.9 s | 16 worker、12 vCPU |
| 初回 `add .`（4w） | 107.7 s | 4 worker |
| 再 `add` | 12.1 s | index v2 |
| `status` | 0.255 s | pack 後 |
| `commit` | 0.73 s | pack 後（loose は 2.9 s） |
| `fsck` | 1.21〜1.56 s | pack 後（loose は 15.5 s） |
| `gc --pack` | 3.30 s | 16 worker |
| `gc --prune-packed` | 1.12 s | |
| `gc --compact` | 0.60 s | 2 pack |
| `log` | < 10 ms | |

出典: `docs/bench/2026-11-08-100k.md`、`docs/bench/2026-11-21-w5-100k.md`、
`docs/ROADMAP.md` の性能表。

## 3. 再現手順

```sh
cargo build --release -p metro-cli
sh scripts/perf-gate.sh                 # 2k smoke（CI と同じ）
sh scripts/nightly-bench.sh <dir>       # 100k の一式（時間がかかる）
python scripts/add-bench.py --help      # 個別計測
sh scripts/pack-bench.sh <dir>
sh scripts/fsck-bench.sh <dir>
sh scripts/status-bench.sh <dir>
```

計測時は `METRO_PACK_WORKERS` / `METRO_WORKERS` を固定し、結果と環境
（CPU、FS、kernel、Windows/WSL）を併記する。

## 4. 非目標（v1.0 では保証しない）

- `status < 200 ms`（walk 下限のため未達。stretch 目標として継続）
- 初回 `add < 10 s`（撤回済み。durability を下げない）
- Windows NTFS の追加最適化（継続計測のみ）
- pack への直接 add、Incremental Filesystem Scanning（v1.1 以降で再評価）

## 5. 回帰時の扱い

- 2k gate が失敗した場合は merge しない。
- 100k の値が基準から 20% 以上悪化した場合は `docs/bench/` に再計測を残し、
  `docs/ROADMAP.md` の表を更新する。
