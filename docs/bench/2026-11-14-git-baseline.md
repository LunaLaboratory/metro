# Git 対比ベースライン（2026-11-14）

- 目的: 外部ベンチマークの数値は参考値として扱い、**metro のリポジトリ内で Git を同じ条件で測る**。
- 実装: `scripts/baseline.py`（Git と metro を同一手順で実行）、`scripts/git-baseline.py`（Git 単体・複数回）
- 環境: WSL2 Ubuntu 24.04 / ext4 / root / 12 vCPU / AMD Ryzen 5 8500G
- Git: 2.43.0（Linux）、metro: 現行 release
- データ: `file <i>\n`（一意、約 10 バイト）× N、100 ディレクトリに均等配置
- cold: `sync; echo 3 > /proc/sys/vm/drop_caches`。warm: そのまま
- 反復: 1k = 3 回、10k = 2 回、100k = 1 回。中央値
- 生データ: `/home/nekomakura/git-baseline/results.jsonl`（Git）、`/home/nekomakura/baseline/results.jsonl`（metro）
- 再実行:

```sh
# Git のみ（default と core.fsync=all の 2 モード）
sudo python3 scripts/git-baseline.py --sizes 1000,10000,100000 \
    --modes default,fsync-all --repeats 1000:3,10000:2,100000:1 \
    --root /home/nekomakura/git-baseline

# metro（critical のみ）
sudo python3 scripts/baseline.py --vcs metro --sizes 1000,10000,100000 \
    --repeats 1000:3,10000:2,100000:1 --root /home/nekomakura/baseline
```

## 1. 公平性: どの Git 設定と比べるか

Git には 2 つの測定値がある。

| モード | 意味 | 電源断での挙動（外部 QEMU 試験） |
|---|---|---|
| `default` | Git 既定の fsync | 6/6 + gcwork 3/3 で破損 |
| `fsync-all` | `core.fsync=all` | 3/3 整合（未コミット変更のみ） |

metro は `critical` のみで、object fsync + ref 前 flush を行う。**耐久性を揃えた比較は
`fsync-all` 対 metro `critical`**であり、`default` との比較は「安いが壊れる設定」との
比較である。以下の表は両方を並べ、結論では `fsync-all` を主軸にする。

## 2. 100k files（主結果）

| 操作 | 温度 | Git default | Git fsync-all | metro critical | metro / fsync-all |
|---|---|---:|---:|---:|---:|
| add（初回） | cold | 21.33 s | **356.66 s** | **57.24 s** | **6.2× 速い** |
| add（全変更） | warm | 12.95 s | 444.86 s | 138.87 s | 3.2× 速い |
| commit（初回） | warm | 0.336 s | 0.896 s | 0.531 s | 1.7× 速い |
| commit（変更） | warm | 0.320 s | 0.949 s | 0.536 s | 1.8× 速い |
| status（clean） | warm | 0.089 s | 0.112 s | 0.472 s | **4.2× 遅い** |
| diff（clean） | warm | 0.037 s | 0.041 s | 2.370 s | **58× 遅い** |
| fsck（`--full` / `--all-lines`） | cold | 0.442 s | 0.392 s | 5.006 s | **12.8× 遅い** |
| gc（pack + prune） | cold | 42.66 s | 42.98 s | **8.32 s** | **5.2× 速い** |
| checkout（全ファイル） | cold | 21.65 s | 24.51 s | **3.77 s** | **6.5× 速い** |
| branch / line add | warm | 0.002 s | 0.009 s | 0.085 s | 9–40× 遅い（絶対値 85 ms） |
| tag create | warm | 0.003 s | 0.007 s | 0.008 s | 同等 |

## 3. 10k files

| 操作 | 温度 | Git default | Git fsync-all | metro critical | metro / fsync-all |
|---|---|---:|---:|---:|---:|
| add（初回） | cold | 2.834 s | 22.213 s | 2.891 s | 7.7× 速い |
| add（全変更） | warm | 1.176 s | 20.877 s | 3.527 s | 5.9× 速い |
| commit | warm | 0.063 s | 0.279 s | 0.251 s | 1.1× 速い |
| status（clean） | warm | 0.014 s | 0.011 s | 0.039 s | 3.5× 遅い |
| fsck | cold | 0.066 s | 0.070 s | 0.523 s | 7.5× 遅い |
| gc | cold | 4.142 s | 4.374 s | 0.885 s | 4.7× 速い |
| checkout | cold | 2.434 s | 2.339 s | 0.380 s | 6.2× 速い |

## 4. リポジトリサイズ（100k、2 commit 分）

| 指標 | Git | metro | 比 |
|---|---:|---:|---:|
| loose 論理 | 17.8 MiB | 33.7 MiB | 1.9× |
| loose 割当 | 810.5 MiB | 830.1 MiB | 1.02× |
| packed 論理 | 22.4 MiB | 43.2 MiB | 1.9× |
| packed 割当 | 22.6 MiB | 64.8 MiB | 2.9× |

metro の pack は 2 commit 分の blob をそのまま含むため、履歴 2 版で 1.9×。
割当は pack 1 ファイル + index のため Git より大きい（160 万ファイルの loose ではない）。

## 5. 読み取れること

### metro が勝つところ

1. **耐久性を揃えた add**: Git は 100k の loose object を 1 個ずつ fsync するため
   356.7 秒。metro は 16 worker で並列化して 57.2 秒（6.2×）。D13 の並列化判断が
   そのまま効いている。
2. **checkout**: 3.77 秒 vs 21.7–24.5 秒（6.5×）。D16 の「per-file fsync をやめて
   dir fsync にバッチ」の効果。
3. **gc**: 8.3 秒 vs 42.7 秒（5.2×）。pack builder の並列化（D14-G）。
4. **commit**: 0.53 秒 vs 0.90 秒（1.7×）。

### metro が負けるところ

1. **status**: 0.47 秒 vs 0.09 秒（4–5×）。walk の stat は 1 ファイル 1 回の下限に
   達しているが、Git の index は 48 ms で返る。起動・index デコード・walk の
   固定費を詰める余地がある。
2. **fsck**: 5.0 秒 vs 0.39 秒（13×）。`--all-lines` で全 line を検証する差はあるが、
   100k では pack の再ハッシュが支配的。Git は pack の index を信頼して
   connectivity だけを見る箇所がある。
3. **diff（clean）**: 2.37 秒 vs 0.04 秒（58×）。index の stat が一致しているのに
   全ファイルを読んでいる疑いがある（`diff` の side_map 構築）。
4. **add（全変更）**: 139 秒。**実装上の O(n²) が見つかった**（下記）。

### 発見: `add` の O(n²)

`Repository::stage_files` は収集した 100k entry を 1 件ずつ `Index::upsert` に渡す。
`Index::upsert` は毎回 `retain`（O(n)）+ `push` + **全ソート**（O(n log n)）を行うため、
100k で約 10^10 回の比較になる。

- 初回 add 57 秒のうち相当部分がこれ。
- 既存 index が 100k の変更 add では `retain` の対象が常に 100k のため、初回より
  2.4× 遅い（57 → 139 秒）。
- `scripts/perf-gate.sh` の 2k では 59 ms で目立たない。100k で初めて表面化する。

修正案: 収集した entry を 1 回だけソートし、既存 index とマージして `Index::new` で
1 回検証する（`retain`/`sort` を 100k 回やらない）。prefix 衝突（file ↔ dir）だけ
隣接判定で処理する。見込み: 初回 add 57 → 25 秒前後、変更 add 139 → 30 秒前後
（要実測）。次の性能タスクの第一候補。

## 6. 制約

- checkout は意味が完全には同じではない。Git は HEAD を動かし、metro は ref を
  動かさず worktree と index だけを切り替える。どちらも全ファイルを書き直すため
  I/O の比較には使えるが、同一操作ではない。
- `diff` は Git が `diff --stat`、metro が full diff（`scripts/git-baseline.py` と
  `scripts/baseline.py` の差）。clean の比較のみ意味がある。
- Git は Linux 2.43 のみ。Windows/NTFS は外部レポートの 32× 差があるため、
  本表には含めない（metro の主対象は ext4）。
- ウォームの add は測っていない。cold 同士で比較している。
- 1k はプロセス起動（20–30 ms）が支配的で、比は参考程度。

## 7. 次の作業

1. `add` の O(n²) を修正し、本表を再測定する（最優先）。
2. `diff`（clean）が全ファイルを読まないようにする。
3. `status` の固定費（起動 + index デコード + walk）を分解する。
4. `fsck` の pack 検証を Git 並みにする（index 信頼 + サンプリングではなく、
   現行の全ハッシュ検証を維持するならコストの内訳を出す）。
