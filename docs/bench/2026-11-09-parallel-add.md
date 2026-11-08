# 並列 add ベンチマーク（2026-11-09）

- 環境: WSL2 Ubuntu 24.04 / ext4 / root / 12 vCPU / cold（`drop_caches`）
- バイナリ: release（dir_sync バッチ + D15 + 並列 add）
- データ: `n` files = 100 dirs に均等配置（各 8〜10 バイト）
- 測定: `SIZES=10,100,1000,10000,100000 WORKERS=8,1,16,2,4 sh scripts/parallel-bench.sh`
- 各構成 1 回（順序は 8,1,16,2,4）。wall time、最大 RSS、位相別 profile を保存。
- 生データ: `/home/nekomakura/parallel-bench/results.jsonl` / `<n>/w<w>/time.txt`

## wall time

| files | w=1 | w=2 | w=4 | w=8 | w=16 |
|---|---:|---:|---:|---:|---:|
| 10 | 50 ms | 49 ms | 50 ms | 49 ms | 48 ms |
| 100 | 289 ms | 207 ms | 136 ms | 105 ms | 90 ms |
| 1,000 | 2,417 ms | 1,786 ms | 924 ms | 537 ms | 343 ms |
| 10,000 | 23,423 ms | 17,661 ms | 9,702 ms | 5,804 ms | 3,706 ms |
| 100,000 | 312,616 ms | 187,541 ms | 107,732 ms | 74,938 ms | **55,871 ms** |

- 10 files では並列化の効果なし（worker 起動のオーバーヘッド）。64 files 未満は逐次実行する実装。
- 100k は 16 worker で **55.9 s**（w=1 の 5.6 倍）。12 vCPU に対して軽い oversubscribe。
- 目標（< 120 s）は w=4 で達成、< 60 s は w=16。

## 最大 RSS

| files | w=1 | w=8 | w=16 |
|---|---:|---:|---:|
| 1,000 | 4.4 MB | 4.7 MB | 5.0 MB |
| 10,000 | 8.4 MB | 9.8 MB | 10.0 MB |
| 100,000 | 51.4 MB | 68.8 MB | 69.2 MB |

- メモリ増加は限定的（各 worker が 1 ファイルずつ処理するため）。

## 位相別（100k、累積時間）

| 位相 | w=1 | w=8 | w=16 |
|---|---:|---:|---:|
| add.read | 24.7 s | 35.7 s | 33.7 s |
| write.compress | 1.12 s | 0.77 s | 0.94 s |
| write.temp（含 file_sync） | 214.4 s | 373.8 s | 420.2 s |
| └ write.file_sync | 207.6 s | 359.4 s | 390.4 s |
| write.rename | 5.49 s | 47.0 s | 73.3 s |

- **累積時間は worker 数とともに増える**（file_sync の競合、rename の競合）。一方で wall time は大きく短縮される。
- つまり改善は「同期処理の総量削減」ではなく、**I/O の壁時計時間の圧縮**（並列発行）によるもの。
- 耐久性の契約（各 object の file fsync、ref 前の dir flush）は変わっていない。

## ストレージ

| files | object | logical | allocated |
|---|---:|---:|---:|
| 100k | 100,000 | 14.1 MB | 413 MiB |
| 10k | 10,000 | 1.39 MB | 42 MiB |
| 1k | 1,000 | 137 KB | 5.1 MiB |

- 並列化はストレージ量に影響しない。

## 判断

- **D13 の bulk durability は現時点で不要**。critical を維持したまま 100k add が 56 s（16 worker）。
- 既定 worker 数は `min(2 × CPU, 16)`（環境変数 `METRO_WORKERS` で上書き可能）。
- 低コア環境（2〜4 vCPU）では 120 s 前後になる可能性があるため、目標は環境別に記録する。
- 次の性能改善は pack（D14）に移る。fsck / commit の open 回数削減が主目的。
