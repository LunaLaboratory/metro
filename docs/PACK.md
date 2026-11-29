# metro packfile 仕様（v1）

- 版: 0.1
- 日付: 2026-11-10
- 状態: **実装済み（D14-B/C/D/E、2026-11-10）**。D14-F（fsck 統合）・D14-G（計測）も進行。
- 実装: `crates/metro-storage/src/pack.rs`（`write_pack` / `PackFile` / `PackIndex` / `PackSet`）、`ObjectStore` の loose→pack フォールバック、`Repository::pack_all`、CLI `gc --pack`。
- 関連: `DECISIONS.md`（D14）/ `STORAGE.md` / `FORMAT.md`

---

## 1. 方針

- loose object と pack を**共存**させる。既存の loose object は削除しない（削除は別フェーズ）。
- 読み込みは **loose 優先、なければ pack**。
- delta compression は初期実装では**使わない**。
- pack は「loose object のファイルバイト列を連結したもの」。object の再エンコードはしない。
- pack と index は別ファイル。index がない pack は孤立として無視する。
- GC の削除は pack の読み込み・fsck が安定してから別フェーズで行う。

---

## 2. 配置

```text
.metro/
├── objects/            # loose（既存）
└── packs/
    ├── pack-<id>.pack
    └── pack-<id>.idx
```

- `<id>` は pack 内容（checksum を除く）の BLAKE3 先頭 16 バイトの hex（32 文字）。
- pack と index は同じ `<id>` を持たなければならない。不一致は無視し、fsck が警告する。

---

## 3. Pack file `pack-<id>.pack`

```text
magic:        "METROPACK" (9 bytes)
version:      u32 = 1
object_count: u32
objects:      object_count 個の「loose object file のバイト列」
checksum:     [u8; 32]   # 直前までの BLAKE3
```

- 「loose object file のバイト列」= `magic || type || version || payload_len || zstd(payload)`（`FORMAT.md` §3）。
- 各 object の長さ・オフセットは index にのみ記録する。pack 単体では境界を復元できない。
- `object_count` は最大 10,000,000。
- checksum は pack の末尾 32 バイト。読み込み時に全バイトを検証する。

---

## 4. Index file `pack-<id>.idx`

```text
magic:        "METROPIDX" (9)
version:      u32 = 1
pack_checksum:[u8; 32]   # pack 末尾の checksum と同じ
entry_count:  u32
entries:      entry_count 個（id の昇順、重複なし）
checksum:     [u8; 32]   # 直前までの BLAKE3
```

`entry`:

```text
id:            [u8; 32]
offset:        u64        # pack 内の object 先頭
stored_len:    u32        # loose object file の長さ
object_type:   u8         # 1=commit, 2=tree, 3=blob, 5=chunklist
object_version:u8
payload_len:   u32        # 展開後の payload 長
```

- `entry_count` は 10,000,000 以下。
- `id` は昇順・重複なし。違反は index 破損。
- `offset + stored_len` は pack の object 領域内でなければならない。
- `pack_checksum` が pack の実際の checksum と一致しない index は無効。

---

## 5. 生成（atomic publish）

1. 対象 loose object の ID を昇順に並べる。
2. 一時 pack（`packs/tmp/…`）に magic / version / count / objects を書き、checksum を計算して付ける。
3. pack 全体を fsync する。
4. `<id>` を内容から計算する。
5. `pack-<id>.pack` に rename する。
6. `packs/` を fsync する。
7. 一時 index を書き、fsync する。
8. `pack-<id>.idx` に rename する。
9. `packs/` を fsync する。
10. pack と index の checksum / count / offset を再検証する。

- **pack が先、index が後**。index のない pack は孤立として無視する。
- index があるのに pack がない状態は、公開手順では発生しない。存在した場合は index を無効として扱う。
- 途中で失敗した temp / 孤立 pack は `gc --prune-temp` で削除できる。

---

## 6. 読み込み

1. loose object を探す。
2. なければ pack index を引く（複数 pack は ID でマージ）。
3. pack から `stored_len` バイトを読み、`decode_object` で展開・ハッシュ検証する。
4. 見つからなければ `ObjectNotFound`。

- `object_type` は index のメタデータで返せる（I/O なし）。
- `exists` は loose または index に存在すれば true。
- `list_object_ids` は loose と pack の和集合（重複除去）。

---

## 7. 検証（fsck）

- pack の magic / version / count / checksum。
- index の magic / version / pack_checksum / count / checksum / 昇順 / offset 範囲 / ID 重複。
- index の ID から pack を読み、object の型・version・payload_len・hash を検証する。
- pack にあるが index にない object は warn（孤立）。
- index にあるが pack にない object は error。
- loose と pack の両方に同じ ID がある場合は許容（loose 優先）。

---

## 8. GC

- `gc --pack` は **loose object を pack にまとめるだけ**で、loose は削除しない。
- `gc --prune-packed` が、**pack に正常に格納済みの loose object** を削除する。到達可能性は判定しない（到達不能 object でも packed なら loose 重複は消せる）。
- 到達不能 object 自体の削除は別操作（`gc`）。
- 将来 `gc` は pack → prune-packed → prune（到達不能）を統合する。

### 8.1 pack-set lock（reader 保護）

`locks/packs.lock`（永続ファイル、削除しない）に対する shared / exclusive ロックで reader と pruner を排他する。

```text
Reader:
    acquire shared packs.lock
    load pack index
    open pack fd
    read objects
    close fd
    release shared

Pruner (gc --prune-packed):
    acquire repo-wide lock + all line locks
    acquire exclusive packs.lock        # 既存 reader の終了を待つ
    validate pack + index
    fsync pack + index + packs/         # 以後 loose が唯一の重複でなくなる
    for each candidate: verify packed bytes hash to the id
    unlink loose object
    fsync affected object directories
    release exclusive
```

- shared ロックは `PackSet` が保持し、その pack fd を使い終わる（＝`PackSet` が drop される）まで解放しない。
- shared 同士は共存できる。exclusive は shared が 0 になるまで待つ。
- Windows でも「open 中のファイルを消さない」ために必要（Unix の unlink 意味論に依存しない）。
- 最初の実装では prune 中 reader が停止することを許容する。将来は pack generation 単位の pinning に移行できる。

### 8.2 削除の安全条件

loose copy を削除するのは、次をすべて満たす場合だけ。

1. pack と index がロード時に検証されている（破損 pair はロードされない）。
2. index にその object id がある。
3. pack から読んだバイト列の **object hash が id と一致する**。
4. その loose object ファイルが現在も存在する。
5. exclusive lock を保持している（reader 競合なし）。

- pack checksum が正しいことと、個々の object id が正しいことは別。3 を必ず行う。
- 破損 pack は読み込み時にスキップされるため、その中のように見える object の loose copy は削除されない。
- 複数 pack がある場合、「**少なくとも 1 つの有効な pack** に検証済みコピーがある」ことを条件とする。重複は許容。

### 8.3 中断・再実行

削除は pack + index の公開（fsync + 再検証）が完了した後に始まる。途中で落ちても pack に全 object があるため、データは失われない。削除済みの loose は戻らないが、次回実行が残りを削除する。

- 冪等: 削除済み object は `NotFound` として無視する。
- 再実行可能: 残った loose を続けて削除する。
- 1 つの削除に失敗しても（Windows の共有違反など）、その object を残して継続する（`busy` として報告）。
- 検証に失敗した object は削除せず残す（`unverified` として報告）。

---

## 9. 性能への期待

- fsck: 100,102 個の open → pack 数個 + index 数個。`read.io` の削減。
- commit の `verify.objects`: pack index のメタデータ参照で existence + type を確認できる。
- ストレージ: loose の 4 KiB ブロック割り当て（allocated 416 MiB）を pack + index の連続領域に置き換える。

---

### 8.4 compaction（複数 pack の統合）

`gc --compact` は複数 pack を 1 つにまとめる。

```text
existing packs
   │  read + validate (すべての pack を end-to-end 検証)
   ▼
deduplicate by object id
   │
   ▼
build new pack (並列読み込み → 単一 writer)
   │
   ▼
validate + atomic publish
   │
   ▼
retire old packs (exclusive lock 保持中に削除、packs/ を fsync)
```

- 破損 pack が 1 つでもあれば**中断**する（壊れたデータを黙って新 pack から落とさない）。
- 新 pack の公開前に旧 pack を削除しない。
- reader が旧 pack を使用中に削除しない（exclusive lock が保証する）。
- 公開と削除の間で落ちると pack が重複するが、読み込みは id で dedupe するため無害。再実行で解消する。
- 到達不能 object の削除は、この「新 pack を作り直して旧 pack を退役させる」経路に除外フィルタを足す形で行う（未実装）。仕様は `docs/GC.md`（D19 決議待ち）。

---

## 10. pack builder（D14-G1/G2/G3）

`gc --pack` と `gc --compact` は同じ builder を使う。

```text
PackSource (ids / size_hint / load)   ← loose objects / existing packs
      │
      ▼
batcher（件数 + 推定バイト数で区切る）
      │
      ▼
parallel read + verify（worker = METRO_PACK_WORKERS、既定 min(2×CPU, 16)）
      │
      ▼
single writer（offset は逐次、checksum はストリーム）
      │
      ▼
index 生成 → atomic publish → 再検証
```

- **offset は単一 writer が決める**。並列化するのは「読み込み・検証」だけ。pack への同時書き込みは行わない。
- メモリ上限はバッチで決まる: 同時に保持するのは 1 バッチ分の object バイト列のみ（既定 256 objects / 8 MiB 目安）。
- `PackSource` を差し替えることで、loose → pack（`gc --pack`）と pack → pack（`gc --compact`）が同じ経路になる。
- loose からの読み込みは `verify_stored_only`（展開しながら BLAKE3 を更新）で検証してから書き込む。
- pack からの読み込みは、ロード時に pack checksum を検証済みなので再ハッシュしない。
- publish 後の再検証は pack checksum（全バイト）とする。entry ヘッダは書き込み時に検証済み。`fsck` は全 entry を再検証する。
- worker 数は `METRO_PACK_WORKERS` で `add` と独立に設定できる。

---

## 11. 未決事項

- delta compression: v2 として opt-in 実装（§13）。実運用の計測は継続。
- pack の最大サイズ / 分割単位。
- 削除フェーズの安全規則（reader との競合）。
- format v1 freeze 時の pack version の扱い。

## 12. 実装メモ（2026-11-10）

- 実装: `crates/metro-storage/src/pack.rs`。
- index magic は `METROPIDX` の 9 バイト（本仕様の初版は 8 と誤記していた）。
- `gc --pack` は**増分**。既に pack にある object は再格納しない（`pack id` は内容から決まるので冪等）。
- pack に格納する前に各 loose object の**内容を検証**する（壊れた object があれば中断し、pack を作らない）。
- `gc --pack` は repo-wide lock と全 line lock を取る（`gc` と排他、`--prune-temp` との競合回避）。
- `gc --prune-packed` は `locks/packs.lock` の exclusive ロックを取り、pack から読み直したうえで **object hash の一致を確認してから** loose を削除する（D14-F、§8）。
- 実測（100k cold、3 回中央値、`docs/bench/2026-11-11-pack-build.md`）: fsck 1.56 s、commit 0.73 s、allocated 37 MiB、`gc --pack` 3.30 s（16w）、`gc --prune-packed` 1.12 s、`gc --compact` 0.60 s。packed 側は run 間の分散も小さい。
- `packs/tmp/` の残骸は既存の `fsck` / `--prune-temp` が `.tmp` として検出・削除する。
- 壊れた pack / index は読み込み時に warning として飛ばし、`fsck` が error にする（1 つの破損で全体が読めなくならない）。

---

## V5 追記: 実装の置き場所（2026-11-21）

- pack の **読み取り**は `crates/metro-storage/src/pack.rs` に残る
  （`PackFile` / `PackIndex` / `PackSet` / `PackLock` / 検証）。
- pack の **publish** は `crates/metro-vrw/src/pack.rs` に移った
  （`write_pack` / `write_pack_from` / `PackSource` / `PackWriteOptions` /
  `sync_packs`）。
- wire format・publish 順序（pack → fsync → rename → dir fsync → index → …）・
  checksum・再検証は変えない。

## 13. pack v2 / delta（2026-11-29）

`gc --pack --delta` でのみ v2 を生成する opt-in。既定の `gc --pack` は v1 のまま。

```text
pack v2 record:
  kind u8
    0 = plain: loose object file
    1 = delta: base_id[32] || type u8 || version u8
               || payload_len u32 || delta_len u32 || delta

index v2 entry:
  v1 entry（id / offset / stored_len / type / version / payload_len）
  || flags u8 || base_id[32]
```

- delta は zstd の raw dictionary 圧縮。base の **payload** を辞書にする。
- chain 深さは 1。base は同一 pack 内の plain record のみ。
- delta base の選択は **path hint 優先**。`gc` は index と各 line の first-parent 履歴（最大 512 commit）から「同じ path の blob」を集め、同じ path の旧版をまず辞書に試す。見つからなければ直近 4 件のサイズ類似候補にフォールバックする。hint は圧縮率だけに影響し、保存バイト列は変えない。
- 圧縮後に 5% 以上小さくならなければ plain に戻す。
- v1 reader は v2 pack を `unsupported pack version` で拒否する。
- v2 reader は v1 / v2 の両方を読む。idx と pack の版が違う組は無効。
- reader は delta を復元して通常の loose object bytes に再構成する
  （最初の実装。payload 直返しは計測後の最適化）。
- fsck は delta を復元して object hash を検証し、base の存在・非 delta・
  同一 index 内を確認する。
- `gc --compact` は入力の版を引き継ぐ。v2 を含む pack をまとめるときは v2 + delta を再試行し、v1 のみなら v1 を書く。`gc --compact --delta` は v2 を強制、`--no-delta` は v1 を強制する。到達不能 object の掃除で pack を作り直す場合も同じ規則。
- freeze の扱いは `FORMAT-FREEZE.md`。v1.0 まで freeze しない。

