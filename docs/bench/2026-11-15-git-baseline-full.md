# Git 対比ベースライン 全再測定（2026-11-15）

- 目的: `add` の O(n²) 修正（BUG-0004）後の全操作を、Git と metro で最初から測り直す。
- 実装: `scripts/baseline.py`（同一データセット・同一時計・同一 cache 方針）
- 環境: WSL2 Ubuntu 24.04 / ext4 / root / 12 vCPU / AMD Ryzen 5 8500G
- Git 2.43.0、metro 現行 release
- データ: `file <i>\n` × N、100 dirs、cold は `drop_caches`
- 反復: 1k = 3、10k = 2、100k = 1。中央値
- 生データ: `/home/nekomakura/baseline2/results.jsonl`
- 再実行:

```sh
sudo python3 scripts/baseline.py --vcs both --sizes 1000,10000,100000 \
    --modes default,fsync-all --repeats 1000:3,10000:2,100000:1
```

## 1. 100k files

| 操作 | 温度 | Git default | Git fsync=all | metro critical | metro / fsync=all |
|---|---|---:|---:|---:|---:|
| add（初回） | cold | 22.96 s | 411.83 s | **35.52 s** | **11.6× 速い** |
| add（全変更） | warm | 12.81 s | 575.15 s | **27.49 s** | **20.9× 速い** |
| commit（初回） | warm | 0.361 s | 0.995 s | 0.551 s | 1.8× 速い |
| status（clean） | warm | 0.096 s | 0.175 s | 0.413 s | 2.4× 遅い（default 比 4.3×） |
| diff（clean） | warm | 0.043 s | 0.034 s | 2.463 s | **72× 遅い** |
| fsck（all-lines） | cold | 0.411 s | 0.423 s | 5.456 s | **12.9× 遅い** |
| gc（pack + prune） | cold | 45.51 s | 48.49 s | **8.92 s** | **5.4× 速い** |
| checkout（全書換） | cold | 23.80 s | 29.66 s | **4.15 s** | **7.2× 速い** |
| branch / line add | warm | 0.002 s | 0.009 s | 0.091 s | 10× 遅い（絶対 91 ms） |
| tag create | warm | 0.003 s | 0.008 s | 0.007 s | 同等 |

`diff` は両者とも full diff（`--stat` なし）で比較している。

## 2. 10k files（抜粋）

| 操作 | Git default | Git fsync=all | metro | metro / fsync=all |
|---|---:|---:|---:|---:|
| add | 2.862 s | 22.338 s | 3.421 s | 6.5× 速い |
| add（全変更） | 1.109 s | 20.620 s | 2.719 s | 7.6× 速い |
| commit | 0.068 s | 0.280 s | 0.246 s | 1.1× 速い |
| status | 0.012 s | 0.012 s | 0.040 s | 3.3× 遅い |
| diff（clean） | 0.007 s | 0.008 s | 0.242 s | 30× 遅い |
| fsck | 0.064 s | 0.065 s | 0.577 s | 8.9× 遅い |
| gc | 4.344 s | 4.402 s | 0.928 s | 4.7× 速い |
| checkout | 2.411 s | 2.343 s | 0.405 s | 5.8× 速い |

## 3. add 修正の効果（100k）

| 指標 | 修正前 | 修正後 | 改善 |
|---|---:|---:|---:|
| add（cold） | 57.24 s | **35.52 s** | 1.6× |
| add（全変更） | 138.87 s | **27.49 s** | 5.1× |
| commit | 0.531 s | 0.551 s | 変化なし |

`Index::upsert` の per-entry `retain` + 全ソートを、`Index::merge_staged` の
1 回ソート + マージに置き換えた効果。BUG-0004。

## 4. リポジトリサイズ（100k、2 commit）

| 指標 | Git | metro | 比 |
|---|---:|---:|---:|
| loose 論理 | 17.8 MiB | 33.7 MiB | 1.9× |
| loose 割当 | 810.5 MiB | 830.1 MiB | 1.02× |
| packed 論理 | 22.4 MiB | 43.2 MiB | 1.9× |
| packed 割当 | 22.6 MiB | 64.8 MiB | 2.9× |

## 5. 結論

- **耐久性を揃えた比較**（metro critical vs Git `core.fsync=all`）では、metro が
  add 11.6×、全変更 add 20.9×、checkout 7.2×、gc 5.4×、commit 1.8× で速い。
- 負けは diff clean 72×、fsck 12.9×、status 2.4–4.3×。いずれも BUG-0006〜0008。
- Git の既定 fsync は add 23.0 s と速いが、外部 QEMU 試験で電源断 6/6 破損した設定。
  比較の主軸にはしない。
- `git fsync=all` の 100k add は前回 356.7 s、今回 411.8 s。fsync 支配で
  ラン間の変動が大きい（同一マシン・同一データ）。

## 6. 次の目標

1. diff clean を index の stat 一致で打ち切る（BUG-0006）。
2. status の固定費（起動 + index デコード + walk）を分解（BUG-0007）。
3. fsck の pack 検証コストを分解（BUG-0008）。
4. 上記の後に D14-G7/G8（GC root 集合）の仕様確定。
