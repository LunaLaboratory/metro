# metro ベンチマーク方針

- 版: 0.1
- 日付: 2026-11-08
- 関連: `PERF-2026-11-07-100k.md` / `PERF-ADVISORY-2026-11-08.md`

---

## 1. 目的

metro 単体の数値ではなく、同じ環境・データ・操作・耐久性条件で他 VCS と比較できる測定を整備する。性能改善は必ずこのベンチマークで前後比較する。

## 2. 環境

- WSL2 Ubuntu 24.04 / ext4（`/mnt/*` は使わない）
- CPU / メモリ / ストレージ / カーネルを記録
- release ビルド（`cargo build --release`）
- 各ツールのバージョンを記録
- cold / warm を区別する
  - cold: `sync; echo 3 > /proc/sys/vm/drop_caches` が使える場合のみ。使えない場合は「warm」と明記
  - warm: 直前に同じ操作を 1 回実行した後

## 3. データセット

| ID | ファイル数 | 内容 |
|---|---:|---|
| D1 | 1,000 | 32 バイトの小ファイル（100 dirs x 10） |
| D2 | 10,000 | 100 dirs x 100 |
| D3 | 100,000 | 100 dirs x 1,000 |
| D4 | 500,000 | 将来 |

- 追加で「実用サイズ混合」（1 KiB / 64 KiB / 1 MiB を混ぜる）を用意する。
- 生成スクリプトは `F:\metro\perf\` に置き、シード固定で再現可能にする。

## 4. 操作

基本:

- init
- 初回 add
- 再 add（変更なし）
- status
- commit
- log
- fsck

追加:

- 100 / 1,000 ファイル変更 → add + commit
- 1,000 ファイル新規追加
- 1,000 ファイル削除
- 10 回連続 commit
- 大規模履歴での log
- gc / pack 後の fsck

## 5. 耐久性条件

比較では次の 2 条件を分ける。

**durability-equivalent**

- metro: `durability.mode = critical`（object fsync → ref）
- Git: `core.fsync = all`（または同等の設定）
- 他 VCS: 同等の同期設定を明記

**default**

- 各 VCS の既定設定。耐久性の差を許容するが、その差を記録する。

同じ表で両者を混ぜない。

## 6. 比較対象

- metro
- Git
- Jujutsu
- Mercurial
- Fossil
- Pijul

導入できないツールは「未測定」と記録し、数値を推測しない。

## 7. 記録

- 結果は `docs/bench/YYYY-MM-DD-<dataset>.md` に保存する。
- 必須項目: 日付、metro の commit、ツールのバージョン、環境、データセット、cold/warm、耐久性条件、各操作の時間、リポジトリサイズ、object 数。
- 目標値（v0.3）は `ROADMAP.md` / `PERF-ADVISORY-2026-11-08.md` を参照。

## 8. 注意

- 他 VCS の公開ベンチマークと条件が違う数値を比較しない。
- 単一実行の結果を断定に使わない（最低 3 回、中央値と範囲を記録）。
- 性能のために default の耐久性を下げない。下げる場合は D13 の決議と明示的な opt-in を必要とする。

## 9. 位相別プロファイリング

`METRO_PROFILE=1` を付けると、CLI が処理終了時に位相別の累積時間を stderr に出す。

```sh
METRO_PROFILE=1 target/release/metro add . 2> profile.txt
```

| スロット | 内容 |
|---|---|
| `write.encode` | object header + payload のエンコード |
| `write.compress` | zstd 圧縮 |
| `write.temp` | temp file の作成・書き込み |
| `write.file_sync` | `sync_all` |
| `write.rename` | temp → object の rename |
| `write.dir_sync` | fanout / objects / .metro の fsync |
| `add.read` | worktree ファイルの読み込み |
| `commit.tree_build` | index → tree の構築 |
| `status.walk` | ディレクトリ走査 |
| `status.stat` | stat / hash / mode 比較 |
| `status.untracked` | untracked 判定 |
| `fsck` | fsck 全体 |

- これらは累積値。1 操作あたりの平均は「累積 / 対象件数」で求める。
- 本番の性能に影響しないよう、`METRO_PROFILE` 未設定時はタイマーを取らない。

## 10. Performance Regression Gate

`scripts/perf-gate.sh` がスモーク（既定 2,000 files）を実行し、以下を検査する。

- `fsck` が 0
- 初回 add / commit / status / fsck が閾値内（2k 用の緩い閾値）
- **checkout**（v1 ↔ v2 の全ファイル書き換え）
  - wall time（2k で < 5 s）
  - **構造**: `worktree_files_written` = ファイル数、`worktree_dir_fsync` = ディレクトリ数、`file_fsync` = 1（index のみ）
  - checkout 直後の `status` が **hash 0**（index に実 stat が入っている）
  - untracked file が残る
  - checkout 後の `fsck` が 0
- 3,000 件以上は計測のみ（v0.3 目標の追跡用）

構造カウンタは `METRO_PROFILE=1` の `[count]` 行に出る（`profile::counters`）。wall time だけでなく「per-file fsync が復活していないこと」「dir fsync がディレクトリ単位に集約されていること」を CI で固定する。

実行:

```sh
sh scripts/perf-gate.sh          # 2,000 files, gate
sh scripts/perf-gate.sh 10000    # 10k, report only
sh scripts/perf-gate.sh 100000   # 100k, report only
```

CI へ組み込む場合は、WSL の `ci-wsl.ps1` から smoke を呼ぶ。cold / warm は別途記録し、CI では warm のみと明記する。

## 11. 並列 add ベンチマーク

- `METRO_WORKERS=<n>`（1〜64）で add の read / hash / compress / file_sync / rename を並列化する。既定は `min(2 × CPU, 16)`。
- index 更新と ref 更新は単一スレッドのまま（single writer を維持）。
- 実装は **静的なチャンク分割**。動的な bounded queue ではないため、同時処理数 = worker 数、メモリはおおよそ `workers × 最大ファイルサイズ`。
- `scripts/parallel-bench.sh` でサイズと worker 数の組み合わせを測定する。

```sh
# 10 / 100 / 1k / 10k / 100k を 8,1,16,2,4 worker で（順序を固定しない）
SIZES=10,100,1000,10000,100000 WORKERS=8,1,16,2,4 sh scripts/parallel-bench.sh
```

結果は `/home/nekomakura/parallel-bench/results.jsonl` に JSONL で追記される。wall time、最大 RSS、object 数、logical / allocated size、位相別 profile を保存する。

注意:

- worker 数を増やすと file_sync の並列度が上がるが、ディスクのキュー深度で頭打ちになる。
- 小規模（10〜100 files）では worker 起動のオーバーヘッドが勝つ場合がある。64 files 未満は常に逐次実行する。
- 累積時間（profile）と wall-clock の両方を記録する。

## 12. pack ベンチマーク（D14）

`scripts/pack-bench.sh` が loose と packed を同一リポジトリで比較する。

```sh
SIZES=10000,100000 sh scripts/pack-bench.sh

# 100k は 3 回反復して中央値を採る
for run in 1 2 3; do SIZES=100000 sh scripts/pack-bench.sh; done
```

手順:

1. 新規リポジトリを作り、init / add / commit。
2. cold で `fsck` / `status` / `commit` を計測（loose）。
3. `gc --pack` と `gc --prune-packed` を計測（実 prune。以降は pack が読み込み経路）。
4. cold で `fsck` / `status` / `commit` を再計測（packed）。

記録する値:

- wall time（fsck / status / commit / gc --pack / gc --prune-packed）
- 位相別 profile（`verify.objects` / `read.io` / `read.decompress`）
- `.metro` の logical / allocated size、pack / index のバイト数、残った loose 数

注意:

- `gc --prune-packed` は削除前に pack から読み直し、object hash の一致を確認する（破損 pack の object は消さない）。
- `gc --pack` は冪等・増分。2 回目以降は未 pack の object だけを格納する。
- prune 中は reader が `locks/packs.lock` の shared ロックで待つ（計測は単一プロセスなので影響しない）。
- 100k のような大きい条件は **3 回測って中央値**を採る（WSL ext4 は run 間の分散が大きい）。
- WSL の実時間時計は host の suspend / 時刻同期で大きく戻ることがある（実測で −4〜−8 秒）。計測は `CLOCK_MONOTONIC`（perl）で行う。`scripts/pack-bench.sh` / `pack-build-bench.sh` はこの方式。perl 起動のオーバーヘッドは約 7 ms/呼び出しで、対象操作は 250 ms 以上。

## 13. pack build / compaction ベンチマーク（D14-G）

`scripts/pack-build-bench.sh` が `gc --pack` の worker スケーリングと `gc --compact` を測る。

```sh
SIZES=10000,100000 WORKERS=8,1,16,4,2 sh scripts/pack-build-bench.sh
```

- loose は pack 化で変化しないため、`.metro/packs` を消して同じリポジトリを worker 数ごとに再 pack する。
- `METRO_PACK_WORKERS` で `add` の worker 設定と独立に指定する。
- 続けて小さな commit で 2 つ目の pack を作り、`gc --compact` の wall time と pack 数を記録する。
- 記録: worker 別 wall time、pack 数、`packs/` のバイト数、compaction の前後の pack 数。


## 14. status ベンチマーク（S1）

`scripts/status-bench.sh` が status の段階別時間・cold/warm・変更量・syscall を測る。

```sh
RESET=1 SIZES=100000 bash scripts/status-bench.sh
```

- `RESET=1` はリポジトリを作り直す（cold/warm を同じ内容・mtime で比較するため）。`checkout --force` は使わない（1 ファイルごとに fsync して 100k で 8 分超）。
- 計測: cold（`drop_caches`）/ warm / sparse（10 files 変更）/ dense（5,000 files 変更）。
- 対照: `find . -path ./.metro -prune -o -type f -print` の cold/warm（readdir と d_type の下限）。
- `strace -c` で syscall 数を記録（`statx` が 1 ファイル 1 回か）。
- profile: `status.index` / `status.walk` / `status.head` / `status.staged` / `status.stat`。
- 結果: `docs/bench/2026-11-12-status.md`。

## 15. checkout ベンチマーク（D16）

`scripts/checkout-bench.sh` が 100k files の checkout（全ファイル書き換え）を測る。

```sh
SIZES=100000 bash scripts/checkout-bench.sh
```

- v1 / v2 の 2 commit を用意し、全ファイルが異なる状態で交互相に `checkout --force` する（4 ラウンド）。
- 奇数ラウンドは `drop_caches`（cold）、偶数はそのまま（warm）。
- 記録: wall、`write.data` / `write.file_sync` / `write.dir_sync` / `checkout.read` / `checkout.path` / `checkout.dirty` / `checkout.preflight`。
- worker スケーリング: `CHECKOUT_WORKERS="1 2 4 8 16"` を付けると、worker ごとに 2 ラウンド（cold）実行する。
- 結果: `docs/bench/2026-11-12-checkout.md`。
- `checkout`（非 force）は HEAD と index がずれていると `StagedChanges` で止まるため、ベンチは `--force` を使う。

## 16. Git 対比ベースライン（対外比較）

外部レポートの数値は参考値とし、metro のリポジトリ内で Git を同じ条件で測る。
`scripts/baseline.py` は Git と metro を同一データセット・同一時計・同一 cache 方針で
実行し、`scripts/git-baseline.py` は Git の `default` / `core.fsync=all` を複数回測る。

```sh
sudo python3 scripts/git-baseline.py --sizes 1000,10000,100000 --modes default,fsync-all
sudo python3 scripts/baseline.py --vcs metro --sizes 1000,10000,100000
```

100k files、WSL2/ext4、cold の主結果（詳細は `docs/bench/2026-11-15-git-baseline-full.md`）:

| 操作 | Git default | Git fsync=all | metro critical |
|---|---:|---:|---:|
| add（初回） | 22.96 s | 411.83 s | **35.52 s** |
| commit | 0.361 s | 0.995 s | 0.551 s |
| status | 0.096 s | 0.175 s | 0.413 s |
| fsck | 0.411 s | 0.423 s | 5.456 s |
| gc | 45.51 s | 48.49 s | **8.92 s** |
| checkout（全書換） | 23.80 s | 29.66 s | **4.15 s** |

- 耐久性を揃えた比較（metro `critical` vs Git `core.fsync=all`）では、add **11.6×**、
  全変更 add **20.9×**、checkout 7.2×、gc 5.4×、commit 1.8× で metro が速い。
  status 2.4×、fsck 12.9×、diff（clean）72× は metro が遅い。
- 以前の表の 57.2 s は `add` の O(n²) 修正（BUG-0004）前。修正後は 35.5 s。
- Git の既定 fsync は 100k add 23.0 秒だが、外部 QEMU 試験では電源断で 6/6 破損した
  設定であり、metro の比較対象にはしない。

## 17. unsafe durability mode（D30）

`durability.mode = "unsafe"` はベンチマーク / プレゼン専用の明示 opt-in。既定は `critical`。

```toml
[durability]
mode = "unsafe"
```

- object / ref / index / repo config / worktree / audit の fsync を省略する。
- commit 時の object 存在・型の検証（D15）は **unsafe でも維持**する。
- **pack の fsync・publish 後の再読み、gc / pack / prune は critical 固定**。
- temp + rename、hash、署名・trust・compat、lock、path 検証は残す。
- 異常終了・電源断では直近の write を失う可能性がある。
- CI は critical のみ。unsafe の結果を通常性能として表示しない。

比較ルール:

| モード | 比較対象 | 意味 |
|---|---|---|
| `critical` | Git `core.fsync=all` | 耐久性を揃えた比較 |
| `unsafe` | Git `default` | 最大速比較（両者 fsync なし） |

同じ表で両者を混ぜない。スライドには `unsafe (fsync off)` と明記する。
Git `default` を「fsync なし」と表現しない。Git の版と `core.fsync` 設定を併記する。

- unsafe は add / commit / checkout に効く。
- diff / fsck / status は fsync ではなく読み取り・走査コストなので、別途最適化する。
- unsafe は Windows では fsync_dir が no-op のため、主な効果は Linux / WSL ext4。
- 詳細: `docs/VRW.md` §6。

## 18. 最適化前の再基準（D33）

最適化・unsafe・VRW の前に、現 HEAD で次を再測する。

```sh
sudo python3 scripts/baseline.py --vcs both --sizes 1000,10000,100000 \
    --modes default,fsync-all --repeats 1000:3,10000:2,100000:1
sh scripts/fsck-bench.sh /tmp/metro-fsck-100k 100000 5 warm
RESET=1 SIZES=100000 bash scripts/status-bench.sh
SIZES=100000 bash scripts/checkout-bench.sh
sh scripts/perf-gate.sh 2000
```

- 結果は `docs/bench/YYYY-MM-DD-*.md` に記録する。
- critical の退行を許さない。
- unsafe は `critical` と同じ操作・同じデータで比較する。
- 2026-11-15 の値を最終ベースラインとして扱い、再測後に置き換える。
