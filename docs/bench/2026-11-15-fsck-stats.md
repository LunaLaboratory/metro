# fsck 計測（2026-11-15、G7/G8 後）

- 目的: G7 で `fsck --all-lines` が index の全 entry について object type（header）を
  検証するようになったため、以前の値（`docs/bench/2026-11-15-git-baseline-full.md`）を
  そのまま使わず再計測する。G8 の安全性検証とは独立。
- 環境: WSL2 Ubuntu 24.04 / ext4 / 100,000 files / metro release バイナリ
- 状態: 100k を `add` → `commit`（loose）、その後 `gc --pack` + `gc --prune-packed`（packed）
- 実行: `sh scripts/fsck-bench.sh /tmp/metro-fsck-100k 100000 5 warm`

## 1. 結果（warm、5 回）

| 状態 | run 1 | 2 | 3 | 4 | 5 | 中央値 |
|---|---:|---:|---:|---:|---:|---:|
| loose | 4,704 ms | 4,479 ms | 2,780 ms | 4,589 ms | 4,550 ms | **4,550 ms** |
| packed | 3,019 ms | 2,789 ms | 2,815 ms | 2,804 ms | 2,867 ms | **2,815 ms** |

- run 3 の 2,780 ms は他 run と離れている（page cache の残り方の差）。中央値を採用する。
- packed 後の `.metro` は **33,940 KiB**（`du -s`）。

## 2. カウンタ（loose / packed 共通）

```json
{"objects":100102,"commits":1,"trees":101,"chunk_lists":0,
 "blobs":100000,"header_reads":200001,"full_hashes":100102}
```

| 項目 | 値 | 意味 |
|---|---:|---|
| objects | 100,102 | loose ∪ packed の object 数 |
| commits | 1 | 到達可能な commit 数 |
| trees | 101 | 到達可能な tree 数（root + 100 ディレクトリ） |
| chunk_lists | 0 | chunk list 数（2 MiB 未満のみなので 0） |
| blobs | 100,000 | 到達可能な blob 数（重複は 1 回） |
| header_reads | 200,001 | `object_type` 呼び出し。内訳: index entry 100,000 + tree entry 100,000 + root 1 |
| full_hashes | 100,102 | 全 object の内容ハッシュ検証（`store.verify`） |

- G7 前との差は **index entry の header read 100,000 回**（tree entry は従来も検証していた）。
- full hash は従来どおり全件（D15 の「commit は存在+型のみ、fsck は全件」を維持）。

## 3. 比較上の注意

- 旧記録の fsck **5.46 s は cold**（`docs/bench/2026-11-15-git-baseline-full.md`）。
  今回の warm 2.8 s と直接比較しない。
- cold は `drop_caches` に root が必要で、この計測では実施できていない（§4）。

## 4. 未実施: cold

root で次を実行すると同じ形式で cold が取れる（`/proc/sys/vm/drop_caches` が書けると
スクリプトが自動で cold モードになる）。

```sh
cd /mnt/d/Workspace/worktree/metro/projects/software/metro
sudo sh scripts/fsck-bench.sh /tmp/metro-fsck-100k-cold 100000 3 cold
```

- 既存 repo を使う場合は第 1 引数に `/tmp/metro-fsck-100k` を渡し、`gc --prune-packed` 後に
  実行する（スクリプトは `.metro` があれば再作成しない）。
- cold と warm を混ぜて比較しない（`docs/BENCHMARK.md` §2）。

## 5. 再現

```sh
export CARGO_TARGET_DIR=$HOME/metro-target
cargo build --release -p metro-cli
sh scripts/fsck-bench.sh /tmp/metro-fsck-100k 100000 5 warm
```
