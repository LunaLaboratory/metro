# 読み取り経路の最適化仕様（status / diff / fsck）

- 版: 1.2

- 状態: **仕様決定済み（2026-11-19）。実装前**
- 関連: `BENCHMARK.md`、`STATUS.md`、`docs/bench/2026-11-15-git-baseline-full.md`、`docs/bench/2026-11-15-fsck-stats.md`
- 目的: D30 unsafe では改善しない読み取り経路の劣化を、独立トラックで解消する。

---

## 1. 現状

100k files、WSL2 ext4、2026-11-15 の値。

| 操作 | Git default | metro critical | 差 |
|---|---:|---:|---:|
| status（clean, warm） | 0.096 s | 0.413 s | 4.3× 遅い |
| diff（clean, warm） | 0.043 s | 2.463 s | **57× 遅い** |
| fsck（cold） | 0.411 s | 5.456 s | **13× 遅い** |
| fsck（warm, packed） | - | 2.815 s | - |
| fsck（warm, loose） | - | 4.550 s | - |

優先順:

1. **diff clean** — 最大の差。独立して直しやすい。
2. **fsck** — 全 object の検証コスト。並列化・二重 read の削減。
3. **status** — warm 0.413 s。目標 < 300 ms、stretch < 200 ms。

D30 unsafe はこの 3 つには効かない。fsync を切っても読み取りコストは変わらない。

---

## 2. diff clean

### 2.1 現状の実装

`cmd_diff` は次の流れ。

1. `side_map(left)` / `side_map(right)` を作る。
2. `Side::Head` / `Index` / `Revision` は tree/index entry を列挙し、
   **各 entry の blob を `repo.blob_bytes` で読む**。
3. `Side::Worktree` は `repo.worktree_bytes()` で全ファイルを読む。
4. `BTreeMap<String, Vec<u8>>` を union し、`old == new` で比較する。
5. 差分があるものだけ `unified_diff` を呼ぶ。

clean diff でも 100k blob を両側で読み、`Vec<u8>` を保持するため、I/O とメモリが支配的。

### 2.2 変更仕様

#### A. Head / Index / Revision 同士

- tree/index entry の `blob_id` を比較する。
- `blob_id` が同じなら blob を読まない。
- 異なる path だけ blob を読む。
- `chunklist` は chunk 単位で比較できるが、初期版は blob 単位でよい。

#### B. Index / Head vs Worktree

- index entry の `(size, mtime, ctime, blob_id)` と worktree の stat を比較する。
- stat が一致する path は blob を読まない。
- stat が不一致、または未追跡の path だけ内容を読む。
- 既存 `status` の scan 結果を再利用する。
  - `status` と同じ `walk + merge` を使い、index と worktree の対応を 1 回で作る。
  - `diff` は「変更 path の集合」を受け取り、その path だけ blob を読む。

#### C. filter

- `-- <path>` filter を **blob 読み込み前**に適用する。
- filter 外の path は tree entry 比較だけ行う。

#### D. 出力

- 出力形式は変えない。
- clean diff は無出力。
- `Binary` / `TooLarge` の判定は現状維持。

### 2.3 目標

| 条件 | 現状 | 目標 |
|---|---:|---:|
| clean diff（100k, warm） | 2.463 s | **< 100 ms** |
| 10 files 変更（100k） | - | < 150 ms |
| 1 file 変更 | - | < 100 ms |

### 2.4 受入

- clean diff で blob read が 0 回（profile カウンタで確認）。
- 10 files 変更で blob read が 10 回以下。
- 出力が旧実装と byte 一致（変更ケース）。
- binary / too large / filter の既存テスト green。

---

## 3. status

### 3.1 現状

`docs/STATUS.md` / `2026-11-12-status.md` の S1 で、1 file 1 stat まで削減済み。

- warm 0.413–0.484 s。
- 内訳: walk 0.30 s、head 0.05 s、index 0.04 s、staged 0.00 s。
- `find` 下限 warm 0.056 s。差は metro の割り当て・パス処理。

### 3.2 変更仕様

1. **walk の割り当て削減**
   - `entry.path()` を避け、`file_name()` + 親パスから相対パスを構築。
   - `file_type()` を使い、不要な `metadata` を避ける。
   - ソートを 1 回に固定。
2. **head tree のストリーム比較**
   - 100k entry の `Vec<IndexEntry>` を一度に作らず、tree を走査しながら index とマージ。
   - `staged` 判定の map 生成を削減。
3. **index decode**
   - 100k entry の decode を 1 パスに。
   - 必要なら `Index::read` の割り当てを削減。
4. **対象外**
   - Virtual FS / FS Cache は導入しない（STATUS.md の判断を維持）。
   - ディレクトリ mtime はファイル内容変更を検出しないため、変更判定には使わない。

### 3.3 目標

| 条件 | 現状 | 目標 | stretch |
|---|---:|---:|---:|
| warm status（100k） | 0.413 s | < 300 ms | < 200 ms |
| cold status（100k） | 1.18 s | < 1.2 s 維持 | - |
| statx | 1/file | 1/file 維持 | - |

### 3.4 受入

- cold / warm / sparse / dense の bench が退行しない。
- `statx` が 1 file 1 回。
- checkout 直後 status の hash 0 を維持。
- symlink の既存挙動テスト green。

---

## 4. fsck

### 4.1 現状

- cold 5.456 s、warm loose 4.550 s、warm packed 2.815 s。
- カウンタ: `objects=100102`, `header_reads=200001`, `full_hashes=100102`。
- header_reads は index entry 100k + tree entry 100k + root 1。
- full hash は全 object 100,102。

### 4.2 変更仕様

#### A. 1 object 1 open

- `object_type` と `verify` を別々に呼ばず、**1 回の open / read で header 型と payload hash を検証**する。
- loose: `fs::read` 1 回 → header decode → hash。
- pack: pack index から offset を引き、1 回 read → header + hash。
- `header_reads` を `objects` と同程度に削減する。

#### B. 並列化

- `METRO_FSCK_WORKERS`（既定 `min(2 × CPU, 16)`）で object 検証を並列化。
- pack 読み取りは pack ごとに reader を共有し、seek/read をロックで直列化しない。
- 出力順は path 順で固定する。

#### C. header 型検査の統合

- tree 走査で `object_type` を呼んだ object は、その型をキャッシュして index entry 検証で再利用する。
- 重複する header read を排除する。

#### D. pack 検証

- pack index の offset / length を検証し、payload を 1 回だけ読む。
- pack 全体の checksum は既存どおり。
- `gc --prune-packed` の「読み直し」は critical 固定（D30）。

### 4.3 目標

| 条件 | 現状 | 目標 |
|---|---:|---:|
| warm packed（100k） | 2.815 s | **< 2.0 s** |
| warm loose（100k） | 4.550 s | **< 3.0 s** |
| cold（100k） | 5.456 s | **< 5.0 s** |
| header_reads | 200,001 | **≈ objects** |
| full_hashes | 100,102 | 100,102（維持） |

### 4.4 受入

- corruption / missing / wrong type の既存テスト green。
- `fsck` の出力順が安定。
- `fsck --all-lines` が同じ結果。
- pack / loose 混在で正しい。
- `METRO_FSCK_WORKERS=1` と既定で結果一致。

---

## 5. 実装順

1. diff clean の blob 読み込み削減（最も独立）
2. fsck の 1 object 1 open + header キャッシュ
3. fsck の並列化
4. status の割り当て削減 / head streaming
5. 再ベンチと docs/bench 記録

---

## 6. ベンチ

```sh
sudo python3 scripts/baseline.py --vcs both --sizes 100000 \
    --modes default,fsync-all --repeats 100000:1
sh scripts/fsck-bench.sh /tmp/metro-fsck-100k 100000 5 warm
RESET=1 SIZES=100000 bash scripts/status-bench.sh
SIZES=100000 bash scripts/checkout-bench.sh
```

- 各変更の前後で 3 回以上、中央値。
- cold / warm を混ぜない。
- `METRO_PROFILE=1` のカウンタ（blob read / header read / hash）を記録する。
- critical の退行を許さない。

---

## 7. 受入テスト一覧

1. clean diff の blob read 0。
2. 10 files 変更 diff の blob read ≤ 10。
3. diff 出力が旧実装と一致。
4. status の statx 1/file、cold/warm 目標。
5. fsck の header_reads ≈ objects。
6. fsck の full_hashes が objects と一致。
7. fsck の破損検出テスト green。
8. `METRO_FSCK_WORKERS` の結果一致。
9. 100k の critical が退行しない。
10. perf gate 2k が green。

---

## 8. 実装状況（v1.1 / 2026-11-21）

### diff

- `Repository::worktree_diff_state` を追加。index の stat cache が一致する path は
  `Some(blob_id)`、読む必要がある path は `None`、削除は map に存在しない。
- CLI は `blob_id` が両側で一致する path を読み飛ばし、必要な side だけ読む。
- `blob_reads` カウンタを追加（`Repository::blob_bytes`）。
- 手動確認（2k、200 files の一部変更）:
  - clean diff: `blob_reads: 0`
  - 10 files 変更: `blob_reads: 10`
  - untracked / 削除の出力は従来どおり。
- 100k clean diff（release）: 0.446 s → **0.359 s**（1.24×）。
  walk の stat が下限のため < 100 ms は未達。詳細は
  `docs/bench/2026-11-21-w2w3-read-path.md`。

### fsck

- `ObjectStore::verify_and_decode` を追加。1 回の read で型・payload hash・
  payload 長を検証し、blob 以外は decode 済み object を返す。
- `reachability::VerifiedObjects` に型・commit/tree/chunklist・blob 長をキャッシュし、
  `walk_cached` と `snapshot_line_cached` が再 read しない。
- `fsck` は「全 object を 1 回検証 → その cache で root 検証と reachability」。
- 100k packed（release）: **1.21 s**、`objects = header_reads = full_hashes = 100,022`。

### status

- `DirEntry::metadata()`（ディレクトリ相対）に変更し、フルパス再解決を削減。
- `WorktreeScan` を `WorktreeFile`（size / mtime / ctime / mode / is_file）に圧縮。
- `dirs` の `BTreeSet<String>` を削除し、相対パス構築の割り当てを削減。
- 100k clean（release）: 0.343 s → **0.255 s**（1.35×）。目標 < 300 ms を達成。

## 変更履歴

- 2026-11-20: v1.0 初版。
- 2026-11-21: v1.1 diff / fsck の実装状況を追記。
- 2026-11-21: v1.2 status 実装と 100k 計測を追記。
