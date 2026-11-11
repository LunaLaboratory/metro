# 並列 pack 構築と compaction（2026-11-11、D14-G）

- 環境: WSL2 Ubuntu 24.04 / ext4 / root / 12 vCPU / cold（各操作の直前に `drop_caches`）
- バイナリ: release（Pack Builder + 並列読み込み + `gc --compact` + 並列 prune）
- データ: 10,000 / 100,000 files = 100 dirs に均等配置（各 8〜10 バイト）
- 計測: `CLOCK_MONOTONIC`（perl）。WSL の実時間時計は host の suspend / 時刻同期で −4〜−8 秒戻ることがあり、`date` や `/usr/bin/time` の経過時間は信用できない
- 生データ: `/home/nekomakura/pack-build/results.jsonl`、`/home/nekomakura/pack-bench/results.jsonl`

## 1. Pack Builder

`gc --pack`（loose → pack）と `gc --compact`（pack → pack）は同じ基盤を使う。

```text
PackSource (ids / size_hint / load)
   → batcher（256 objects / 8 MiB 目安）
   → parallel read + verify（METRO_PACK_WORKERS、既定 min(2×CPU, 16)）
   → single writer（offset は逐次、checksum はストリーム）
   → index 生成 → atomic publish → pack checksum で再検証
```

- `LooseSource` は `verify_stored_only`（展開しながら BLAKE3）で検証してから書き込む。
- `PackSetSource` はロード時に pack checksum を検証済みなので再ハッシュしない。
- メモリは 1 バッチ分のみ（同時に保持する object バイト列）。

## 2. worker スケーリング（`gc --pack`）

`METRO_PACK_WORKERS` を変えて同じ loose 集合を pack（cold）。

| files | w=1 | w=8 | w=16 |
|---|---:|---:|---:|
| 10,000 | 1,661 ms | 418 ms | 333 ms |
| 100,000 | 14,799 ms | 4,170 ms | **3,375 ms** |

- 100k は w=1 の 4.4 倍（w=16）。**目標 < 5 s を達成**（3.3〜3.6 s、3 回中央値 3.30 s）。
- 内訳は「100,102 個の loose file の open + read + 検証」で、これを 16 並列にしたものが主効果。
- pack のバイト数は worker 数によらず同一（11,919,472 B）＝ **決定的**。offset は単一 writer が決めるため。
- 100k の w=8→16 の伸びは小さい（12 vCPU に対して oversubscribe。ディスクのキュー深度）。

## 3. compaction

小さな commit で 2 つ目の pack を作り、`gc --compact` で 1 つに統合。

| files | packs before → after | wall | bytes |
|---|---:|---:|---:|
| 10,000 | 2 → 1 | 83 ms | 1,203,439 |
| 100,000 | 2 → 1 | **541 ms** | 11,957,751 |

- 100k でも 0.54 s。読み込み元が「100k の loose file」ではなく「2 つの pack」なので、pack 構築よりはるかに速い。
- 旧 pack（pack + index の 4 ファイル）を退役させ、`packs/` を fsync する。
- 破損 pack があれば中断する（壊れたデータを新 pack から落とさない）。

## 4. 運用計測（100k cold、3 回中央値）

`scripts/pack-bench.sh`（init → add → commit → loose 計測 → `gc --pack` → `gc --prune-packed` → packed 計測）。

| 操作 | 変更前（D14-F） | 変更後（D14-G） | 目標 | 判定 |
|---|---:|---:|---:|---|
| `gc --pack` | 15.77 s | **3.30 s** | < 5 s | **達成** |
| `gc --prune-packed` | 2.72 s | **1.12 s** | < 2 s | **達成** |
| fsck（packed） | 2.00 s | **1.56 s** | < 2 s 維持 | **達成** |
| commit（packed） | 0.76 s | **0.73 s** | < 1 s 維持 | **達成** |
| fsck（loose） | 17.80 s | 15.52 s | — | （参考） |
| commit（loose） | 2.86 s | 2.91 s | — | （参考） |
| allocated | 37 MiB | **37 MiB** | 維持 | **達成** |

3 回の値:

| 指標 | run1 | run2 | run3 | 中央値 |
|---|---:|---:|---:|---:|
| packed fsck | 1,599 | 1,559 | 1,466 | 1,559 |
| packed commit | 733 | 677 | 638 | 677 |
| `gc --pack` | 3,355 | 3,302 | 3,136 | 3,302 |
| `gc --prune-packed` | 1,184 | 1,123 | 1,080 | 1,123 |

## 5. prune と fsck の追加改善

- **prune の並列化**: fanout directory（最大 256）単位で unlink を並列化。2.72 → 1.12 s。排他ロックは保持したままで、安全性は変わらない。
- **fsck の型検査を header のみに**: tree / index の blob 型確認を `store.read`（展開 + デコード）から `object_type`（pack index のメタデータ / loose header）へ。100k で 200k 回分の blob デコードを削減。2.0 → 1.56 s。内容の完全性は別途 `verify`（全 object の hash）が担う。
- `ObjectStore::verify` を hash のみ（`verify_stored_only`、16 KiB スタックバッファ）に変更。オブジェクトのデコードをやめた。
- `PackSet::verify` は pack checksum + index 整合のみ（entry ごとの再読み込みはしない）。entry ヘッダは読み込み時に検証され、fsck は全 object を読む。

## 6. 目標との比較

| 指標 | 目標 | 結果 | 判定 |
|---|---:|---:|---|
| 100k `gc --pack` | < 5 s | 3.30 s | **達成** |
| 100k `gc --prune-packed` | < 2 s | 1.12 s | **達成** |
| 100k fsck | < 2 s 維持 | 1.56 s | **達成** |
| 100k commit | < 1 s 維持 | 0.73 s | **達成** |
| allocated storage | 37 MiB 以下 | 37 MiB | **維持** |

## 7. 注意

- compaction は新 pack を一時的に追加するため、`packs/` のピーク使用量は「旧 pack + 新 pack」になる（100k で約 24 MiB）。`du` ベースの計測は compaction 後の値。
- 測定は `CLOCK_MONOTONIC`。`date +%s%N` や `/usr/bin/time` は WSL の時計戻りで負値を出したため使わない。
- 100k の worker 比較は 1/8/16 のみ（2/4 は 10k で確認: 1,041 ms / 630 ms は旧計測）。

## 8. 次の作業

1. 到達可能性を考慮した compaction（`gc --repack --reachable` 相当、D14-G7/G8）。
2. delta compression（v0.3 後半）。
3. status 1.7 s（pack 関連が安定したので次候補）。
