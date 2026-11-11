# `gc --prune-packed` 後の計測（2026-11-11、D14-F7）

- 環境: WSL2 Ubuntu 24.04 / ext4 / root / 12 vCPU / cold（各操作の直前に `drop_caches`）
- バイナリ: release（並列 add + pack + prune 実装済み）
- データ: 100,000 files = 100 dirs × 1,000 files（各 8〜10 バイト）
- 測定: `SIZES=100000 bash scripts/pack-bench.sh` を **3 回**、中央値を採用
- 手順: init / add / commit → loose で計測 → `gc --pack` → **`gc --prune-packed`** → pack のみで計測
- 生データ: `/home/nekomakura/pack-bench/results.jsonl`、`100000/*.txt`（profile）

> 前回の `2026-11-10-pack.md` は loose を手で消した模擬状態だった。本計測は実装された prune を使った**実運用状態**の確定値。

## 中央値（3 回）

| 操作 | loose | packed（prune 後） | 変化 |
|---|---:|---:|---:|
| fsck | 17.80 s | **2.00 s** | −89% (8.9×) |
| commit（1 file 変更） | 2.86 s | **0.76 s** | −73% (3.8×) |
| status | 1.7 s | 1.7 s | 変化なし |
| `gc --pack` | — | 15.8 s | 1 回 |
| `gc --prune-packed` | — | 2.72 s | 1 回 |
| `.metro` allocated | 416 MiB | **37 MiB** | −91% (11×) |
| `.metro` logical | 17.5 MB | 26.0 MB | +49% |

`.metro` 37 MiB の内訳（prune 後の新しい commit を含む）: `packs/` 12 MiB（pack 11.4 MiB + index 4.8 MiB）、`objects/` 16 MiB（prune 後の commit が書いた 103 object = 101 tree + blob + commit）、残りが index / ref / lines / audit。prune 後も**以後の commit は loose を書く**ため、objects はゼロにはならない（次の prune で pack へ）。

## 3 回のばらつき

| 指標 | run1 | run2 | run3 | 中央値 |
|---|---:|---:|---:|---:|
| loose fsck | 17.53 s | 22.22 s | 17.80 s | 17.80 s |
| packed fsck | 2.20 s | 1.99 s | 2.00 s | 2.00 s |
| loose commit | 3.27 s | 2.83 s | 2.86 s | 2.86 s |
| packed commit | 0.76 s | 0.72 s | 0.79 s | 0.76 s |
| `gc --pack` | 15.77 s | 15.86 s | 14.75 s | 15.77 s |
| `gc --prune-packed` | 2.75 s | 2.72 s | 2.41 s | 2.72 s |

- loose fsck は 17.5〜22.2 s と振れる（100k の open が支配的で、WSL のページキャッシュ・I/O スケジューラの影響を受けやすい）。
- packed 側は安定（fsck 2.0 s、commit 0.76 s）。**pack は分散も減らす**。
- `gc --pack` は 15〜16 s で安定。

## 位相別（run3）

| 位相 | loose | packed |
|---|---:|---:|
| fsck 全体 | 17.80 s | 1.98 s |
| └ read.io | 14.27 s | **0.306 s** |
| └ read.decompress | 0.629 s | 0.383 s |
| └ read.verify | 0.085 s | 0.052 s |
| commit 全体 | 2.86 s | 0.76 s |
| └ verify.objects | 2.55 s | **0.236 s** |
| └ commit.tree_build | 0.051 s | 0.262 s |
| └ write.file_sync | 0.015 s | 0.200 s |
| `gc --prune-packed` | — | 2.72 s（read.io 0.075 / decompress 0.141 / verify 0.019） |

- prune の 2.72 s の大半は 100,102 個の `unlink` と 256 fanout directory の fsync。pack からの再読み込み + hash 検証は約 0.24 s。
- packed commit の `verify.objects` は 0.236 s（index メタデータ）。残りは tree 再構築（101 tree、0.26 s）と新 object の fsync（0.20 s）。
- packed fsck の残りは zstd 展開（0.38 s）と graph 探索。

## 目標との比較（100k cold）

| 指標 | 目標 | 結果 | 判定 |
|---|---:|---:|---|
| fsck | < 5 s | **2.00 s** | **達成** |
| commit | < 2 s | **0.76 s** | **達成** |
| status | < 500 ms | 1.7 s | 未達（別作業） |
| 初回 add | < 120 s | 55.9 s（16w、別計測） | **達成** |
| `.metro` allocated | — | 37 MiB（loose 416 MiB） | — |

## 判断

- **D14-F（prune）完了により、pack が実運用の読み込み経路になった**。loose を残す構成では pack の性能は使われないため、この削除フェーズが D14 を実用化する必須工程だった。
- 安全性は「削除前の fsync」と「object hash の再検証」で担保する。破損 pack の object は削除されない。
- prune は冪等・再実行可能。Windows の削除競合はその object を残して報告する。
- 次: (1) 並列 pack 構築（15.8 s の短縮）、(2) 複数 pack の compaction、(3) 到達不能 object の pack 内削除、(4) status の 1.7 s。

## 再現

```sh
SIZES=100000 bash scripts/pack-bench.sh
# 3 回反復して中央値を採る場合
for run in 1 2 3; do SIZES=100000 bash scripts/pack-bench.sh; done
```
