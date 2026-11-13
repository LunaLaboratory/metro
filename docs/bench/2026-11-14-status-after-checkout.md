# status 再計測（2026-11-14、C3-E の影響）

- 環境: WSL2 Ubuntu 24.04 / ext4 / root / 12 vCPU / cold は `drop_caches`
- データ: 100,000 files（v1 / v2 の 2 commit、`checkout-bench` のリポジトリ）
- 方法: `scripts/status-after-checkout.sh`（checkout 直後・変更・削除・untracked・commit 後）
- 構造カウンタ: `worktree_stats`（worktree walk の stat 数）、`worktree_hashes`（内容 hash の数）

---

## 1. 背景

C3-E で checkout が書く index を「書き込み後の stat」で再構築するようにした。
従来は tree の entry をそのまま index にしていたため `mtime/size` が 0 で、
checkout 直後の status / checkout は **全ファイルを hash** していた。

S1（2026-11-12）の計測は commit 後の index（stat あり）を対象にしていたため、
この差は数値に出ていなかった。今回は checkout 直後を含めて測り直す。

---

## 2. 結果（100k）

| 条件 | wall | `worktree_stats` | `worktree_hashes` |
|---|---:|---:|---:|
| checkout 直後（cold） | 1,070 ms | 100,100 | **0** |
| checkout 直後（warm） | 566 ms / 460 ms（2 回） | 100,100 | **0** |
| 10 files 変更 | 451 ms | 100,100 | **10** |
| 10 files 削除 | 466 ms | 100,090 | **0** |
| untracked 10 files | 453 ms | 100,110 | **0** |
| commit → checkout → status | 412 ms | 100,101 | **0** |

- `worktree_stats` は walk の stat 数。100k files + 100 dirs = 100,100 で、
  **1 ファイル 1 stat**（理論下限）。
- `worktree_hashes` は checkout 直後・削除・untracked で **0**。
  変更した 10 ファイルのときだけ **10**。stat cache が効いている。
- 削除は walk に現れないことで判定され、hash は発生しない。
- untracked も walk との差分で判定され、hash は発生しない。

### S1 との比較

| 指標 | S1（2026-11-12） | 今回（2026-11-14） |
|---|---:|---:|
| 通常 status cold | 1,180 ms | 1,264 ms |
| 通常 status warm | 423 ms | 484 ms |
| sparse（10 files） | 438 ms | 445 ms |
| dense（5,000 files） | 477 ms | 452 ms |
| `find` cold / warm（環境の対照） | 248 / 56 ms | 265 / 57 ms |
| checkout 直後の hash 数 | 全件（推定 100,000） | **0** |
| 非 force checkout の dirty hash（累積） | 28.4 s | **0.03 s** |

S1 の「warm 423 ms / stat 1 ファイル 1 回」は維持している。
warm が 484 ms と 14% 遅いのは、`find` の cold が 248 → 265 ms（+7%）と
環境がやや遅いことと、run 間のばらつき（S1 も 423–646 ms の幅があった）の範囲。
checkout 直後の hash が 0 になった点が今回の追加改善。

---

## 3. 解釈

- status のコストは **walk の stat（1 ファイル 1 回）** が下限で、
  hash は「stat が index と一致しないファイル」だけに発生する。
- C3-E 以前は checkout が作る index がこの前提を壊していた（全件 hash）。
  修正後は「checkout → status」が通常の status と同じコストになる。
- cold 1.07 s は walk の stat が cold I/O を伴うため。S1 の cold 1.18 s と同水準。
- `commit → checkout → status` が 412 ms で、実運用の一連の操作も軽い。

---

## 4. 再現

```sh
# 100k の checkout 用リポジトリを用意（初回のみ）
SIZES=100000 bash scripts/checkout-bench.sh

# status の条件別計測
SIZES=100000 bash scripts/status-after-checkout.sh
```

結果は `/home/nekomakura/status-after-checkout/results.jsonl` に追記される。
