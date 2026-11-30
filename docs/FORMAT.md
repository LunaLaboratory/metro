# metro FORMAT

- 版: 1.3
- 状態: **規範仕様（唯一の正本）**
- 日付: 2026-11-30（初版 2026-11-07）
- 対象: object / index / ref / config の wire format

> この文書と `SPEC.md` が矛盾する場合、データ形式はこの文書を優先する。
> `SPEC.md` はプロダクト構想を含むが、wire format を再定義しない。

## 0. バージョン運用（D6、2026-11-07 決定）

- **v0.1.x**: v1 を凍結する。wire 変更は行わない（互換な明確化のみ）。
- **v0.2**: v2 を追加する（chunking / Mount / 署名）。v2 reader は v1 を読める。`metro migrate` で v1 → v2 に移行する。v0.2 以降、index は常に v2、tree は Mount / ChunkList を含むときだけ v2、commit は署名時だけ v2。
- **v0.3**: v1 の read 対応を落とす場合は v0.2 のリリースノートで告知する。

---

## 1. 表記

- 整数は **little-endian**。
- `u8` / `u16` / `u32` / `u64` は符号なし、`i32` / `i64` は符号付き。
- `bytes` は長さ接頭辞なしの生バイト列。
- `string` は `u32` バイト長 + UTF-8 バイト列。NUL を含まない。
- `list<T>` は `u32` 件数 + `T` の繰り返し。
- すべての長さ・件数はリトルエンディアン。
- 予約領域はゼロで埋める。
- 未知の `version` / `type` / `kind` は **エラー**。黙って読み飛ばさない。

---

## 2. ObjectId

- 内部表現: **32 バイト**（BLAKE3-256 の生バイト）。
- 文字列表現: `b3:<64 lowercase hex>`。
- wire format では常に 32 バイト。`b3:` 接頭辞や hex 文字列を wire に埋めない。
- 比較・ソートは生 32 バイトの辞書順。
- ObjectId の hex は小文字に固定する。

---

## 3. Object

### 3.1 Header

```text
magic:        "METROOBJ\0"  (9 bytes: 4D 45 54 52 4F 4F 42 4A 00)
type:         u8
version:      u8 (1)
payload_len:  u32
payload:      bytes
```

- `type`: 1=commit, 2=tree, 3=blob。4=tag、5=chunklist、6..255 は予約。
- v0.1 は 1, 2, 3 のみ。4/5 は v0.2。未知 type は `UnsupportedObjectType`。
- `payload_len` は **非圧縮** payload の長さ。
- `payload_len` は `max_object_size` 以下でなければならない。

### 3.2 Object ID

```text
ObjectId = BLAKE3-256(
    magic || type || version || payload_len || payload
)
```

- magic / type / version / payload_len もハッシュ対象に含める。
- ID は非圧縮の header + payload から計算する。
- 保存ファイルは header を非圧縮で先頭に置き、payload のみ zstd 圧縮する。

```text
stored object file:
  magic || type || version || payload_len || zstd(payload)
```

- 読み込み時は header を読み、`payload_len` で展開上限を決めてから payload を展開する。
- 展開後に ObjectId を再計算し、ファイル名と一致しなければ `CorruptObject`。
- `payload_len` が `max_object_size` を超える場合は読まない。

### 3.3 Identity

```text
name:          string
email:         string
timestamp_ns:  i64    # Unix epoch からのナノ秒
tz_offset_min: i32    # +09:00 なら 540
```

- `timestamp_ns` は署名対象・commit 内容の一部。
- 範囲: 0（1970-01-01T00:00:00Z）から `i64` の最大値（2262-04-11T23:47:16.854775807Z 相当）。範囲外は `InvalidTimestamp`。
  - 当初「9999-12-31 相当」と記載していたが、`i64` ナノ秒では表現できないため 2026-11-07 に訂正した（v0.1 の wire 変更ではなく、仕様の明確化）。

### 3.4 Commit v1

```text
parent_count: u32
parents:      [ObjectId; parent_count]
tree:         ObjectId
author:       Identity
committer:    Identity
message:      string
line_id:      [u8; 16]
```

- merge commit は `parent_count = 2` を書ける。reader は最大 16 まで読む。
- `line_id` は 128-bit。commit が属する line を表す。
- v1 に signature / owners / policy は **含めない**。署名付き commit は v2（§3.4a）。
- 未知の commit version は `UnsupportedVersion`。
- `message` は UTF-8。長さ上限は 1 MiB。

### 3.4a Commit v2（署名、v0.2.5）

版 = 2。v1 の全フィールドの後ろに次を付ける。

```text
signature_alg: u8        # 1 = Ed25519
signature_len: u16
signature:     [u8; signature_len]
```

- v2 は必ず署名付き。`signature_alg = 1`、`signature_len = 64`。alg 1 以外・長さ違いは拒否する。
- 署名対象は `b"metro-commit-v2\0"` と、**alg / len / signature を除く v2 の body**
  （v1 と同じフィールド列）を連結したバイト列。
- ObjectId は v2 全体（署名を含む）の BLAKE3-256。署名を変えると object id も変わる。
- `line_id` は署名対象に含める（line のすり替え防止）。
- v1 reader は version 2 の commit を `UnsupportedVersion` で拒否する。v2 reader は v1 も読める。

### 3.5 Tree v1

```text
entry_count: u32
entries:     [TreeEntry; entry_count]   # name の UTF-8 バイト列で昇順
```

`TreeEntry`:

```text
name: string
mode: u32        # blob: 100644 / 100755 / 120000, tree: 040000
kind: u8         # 1=blob, 2=tree, 3..15=予約, 16..255=予約
id:   ObjectId
```

- `name` は 1 つの path component。`/`、`\`、NUL、`.`、`..`、空文字を含まない。
- `.metro` で始まる名前は拒否する。
- `entry_count` は最大 1,000,000。
- 重複 name は拒否する。
- `kind=3..15` は予約。v0.1 の reader は未知 kind を `UnsupportedTreeEntryKind` として拒否する。
- **v2**: `kind=3` を Mount として扱う。Mount は `mode=040000`、`id` は sideline の head commit。v1 の reader は kind=3 を拒否する。
- **v2**: `kind=4` を ChunkList として扱う。`id` は chunk list object（type=5）。v1 の reader は kind=4 を拒否する。
- Mount の sideline id は tree に含めない（`sidelines.toml` で管理。v0.3 で tree に追加する余地を残す）。
- tree は Mount / ChunkList を含む場合のみ version 2 で書く。それ以外は v1。
- `mode` は blob が 100644 / 100755 / 120000、tree が 040000。kind と mode の組み合わせが不正なら `InvalidTreeEntryMode`。
- tree の深さは最大 1024。
- tree の総 path 長は `max_path_bytes`（既定 32,767）以下。

### 3.6 Blob

- `type=3` の payload は生バイト列。
- `payload_len` は `max_object_size` 以下。
- 1 MiB 以上のファイルは chunklist（type=5、§3.7）で扱う。chunk threshold は config で変更できる。

### 3.7 ChunkList（v2）

```text
chunk_count: u32
chunks:      (ObjectId id || u64 length) * chunk_count   # id と length を交互に
```

- `type=5`、version=2。
- 各 chunk は Blob（type=3）。length は chunk のバイト数。
- chunk 境界は gear hash の content-defined chunking。min 64 KiB、avg 256 KiB、max 1 MiB。
- 1 MiB 以上のファイルは ChunkList として保存し、tree では `kind=4` で参照する。
- `chunk_count` は 1〜1,000,000。空の ChunkList は不正。

---

## 4. Index v1

```text
magic:              "METROIDX" (8 bytes)
version:            u32 (1)
line_id:            [u8; 16]
head:               [u8; 32]        # index を書いた時点の ref head。unborn はゼロ
index_generation:   u64
index_written_at_ns:i64
entry_count:        u32
entries:            [IndexEntry; entry_count]  # path の UTF-8 バイト列で昇順
checksum:           [u8; 32]        # 直前までの BLAKE3
```

`IndexEntry`:

```text
path:       string
mode:       u32
blob_id:    ObjectId
size:       u64
mtime_ns:   i64
ctime_ns:   i64      # Unix: ctime。Windows: creation time（無ければ 0）
file_id:    [u8; 24] # platform-specific file identity
flags:      u32      # bit0 = chunked（v0.3+）。bit1..31 は予約（0）
```

`file_id` のエンコード:

- Unix: `dev: u64` + `ino: u64` + 8 バイトゼロ
- Windows: `volume_serial: u64` + `file_id: u128`（16 バイト）
- `file_id` は stat cache のヒント。正しさの根拠にしない。

- `head` / `index_generation` は診断用のヒントではない。v1 を読んだ場合も、書き込み時に
  v2 へ移行して base を固定する。不一致時の add / commit は `RebaseRequired`
  （`metro index rebase` または `fsck --rebuild-index` で解消）になる。
- `checksum` が不一致なら `CorruptIndex`。
- `entry_count` は最大 1,000,000。
- entries は `path` の UTF-8 バイト列で**厳密に昇順**。重複・未ソートは `CorruptIndex`。
- `flags` は bit0 = chunked。bit1..31 は予約で 0。未知 bit は `CorruptIndex`。
- path は repo root 相対、`/` 区切り、UTF-8。
- `.metro` で始まる path は含めない。

### 4.1 Index v2（現行 writer）

現在の writer は常に v2 を書く。v1 は**読み取り専用**。

```text
magic:              "METROIDX" (8 bytes)
version:            u32 = 2
line_id:            [u8; 16]
base_head:          [u8; 32]        # この index が基づく ref head。unborn はゼロ
index_generation:   u64             # base_head に対応する ref generation
written_at_ns:      i64
base_assumed:       u8             # 1 = v1 から読み、base を証明できない
entry_count:        u32
entries:            [IndexEntry; entry_count]  # path の UTF-8 バイト列で昇順
checksum:           [u8; 32]        # 直前までの BLAKE3
```

- `entries` より前のヘッダは **81 バイト**。オフセットは
  `magic 0..8` / `version 8..12` / `line_id 12..28` / `base_head 28..60` /
  `index_generation 60..68` / `written_at_ns 68..76` / `base_assumed 76..77` /
  `entry_count 77..81`。
- `checksum` は末尾 32 バイトで、`bytes[0 .. len-32]` の BLAKE3-256。
- `IndexEntry` のフィールドは v1 と同じ（§4）。`file_id` は stat cache のヒントで、
  正しさの根拠にしない。
- `base_head` / `index_generation` は**正しさの根拠**。add / commit の前に ref と比較し、
  一致しなければ `RebaseRequired` で停止する。index の自動 rebuild / 自動 rebase はしない。
  - staged 変更を新しい HEAD に載せ替える: `metro index rebase`
  - staged を捨てて HEAD から作り直す: `fsck --rebuild-index`
- v1（`version=1`）を読んだ場合、`head` を `base_head`、`index_generation` をそのまま
  読み、`base_assumed = true` にする。v1 は毎回 `head` を現在の ref で上書きしていたため、
  base を証明できない。次に書くときは必ず v2 になる。
- `metro index migrate [--force]` は v1 index を `index.v1.bak` に退避して v2 に移行する。
  v2 で `base_assumed = false` なら no-op。`base_assumed = true` の rebase には
  `--from <commit>` が必要（`RecoveryRequired`）。
- index の更新は **line lock**（`.metro/locks/lines/<id>.lock`）の下で行う。
  index 専用 lock は無い。
- `index.next` は同じ v2 encoding で、commit / reset の途中状態を表す。ref 更新後に
  `index` へ atomic replace する。
- `entry_count` は最大 1,000,000、index ファイルは最大 1 GiB。
- `flags` の未知 bit は `CorruptIndex`。

---

## 5. Ref v1

```text
magic:      "METROREF" (8 bytes)
version:    u32 (1)
head:       [u8; 32]   # unborn はゼロ
generation: u64        # ref 更新ごとに +1
checksum:   [u8; 32]   # 直前までの BLAKE3
```

- `refs/lines/<line-id>` に保存する。tag は `refs/tags/<name>` に同じ形式で保存する。
- `head` がゼロなら unborn。
- ref 更新は temp → fsync → atomic replace → directory fsync。
- `generation` は ref 更新のたびに単調増加。桁あふれは `CorruptRef`。
- HEAD ファイルは置かない。ref が唯一の head。

---

## 6. Config v1

`.metro/config.toml`:

```toml
format_version = 1
line_id = "00112233445566778899aabbccddeeff"
max_object_size = 1073741824
max_path_bytes = 32767

[durability]
mode = "critical"       # critical | unsafe

[user]
name = "..."
email = "..."
```

- `format_version` が未知なら `UnsupportedFormat` で拒否する。現行 reader は 1 または 2 を読む。
- `format_version` は**機能ゲート**であり、保存形式の版ではない。`1` は Mount / sideline を作らない（`metro migrate` で `2` に上げる）。index は常に v2、tree は Mount / ChunkList を含むときだけ v2、commit は署名時だけ v2 を書く。`format_version = 1` の repo でも index は v2 である。
- v1.0 の `metro init` は `1` を書き、`line sideline add` が自動で `2` に上げる。 これは互換のための遅延移行であり、wire の変更ではない。
- v2 は Mount（tree kind=3）を許す。既存の v1 tree はそのまま読める。
- `metro migrate` は `format_version` を 2 に上げる（lazy migration。tree を書き換えない）。
- `line_id` は central line の 32 hex。line は複数持てる。
- `durability.mode` は `critical`（既定）または `unsafe`。`unsafe` は fsync を省く opt-in（D30）。
- `max_object_size` の上限は 4 GiB - 1。既定 1 GiB。
- `max_path_bytes` は 1〜32,767。index / tree / fsck / checkout の path 長検査に使う（D8）。

---

## 7. 制限

| 項目 | 現行 |
|---|---|
| object type | commit / tree / blob / chunklist |
| chunking | 1 MiB 以上を content-defined chunking |
| tag | ref のみ（type 4 は予約） |
| signature | commit v2 で任意（Ed25519） |
| owners / policy | なし |
| line | 複数（central + line / branchline / sideline） |
| merge | あり（commit の parent は最大 16 まで読む） |
| tree kind | 1=blob / 2=tree / 3=Mount / 4=ChunkList |
| max object | 1 GiB 既定 |
| max path | 32,767 bytes |
| max tree depth | 1024 |
| max entries | 1,000,000 |

---

## 8. Test vectors

すべて BLAKE3-256。`ObjectId` は hex 表示。

### 8.1 Empty blob

```text
type = 3, version = 1, payload = "" (0 bytes)
header = 4d4554524f4f424a00 03 01 00000000
ObjectId = f468ac73e3dcf41feaf7ee1a0e1836f91acf0178cbed88830997a46b86966646
stored header bytes = 4d4554524f4f424a00030100000000
```

### 8.2 Blob "hello\n"

```text
type = 3, version = 1, payload = 68 65 6c 6c 6f 0a
header = 4d4554524f4f424a00 03 01 06000000
ObjectId = 5ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc
raw = 4d4554524f4f424a0003010600000068656c6c6f0a
```

### 8.3 Tree with one entry

```text
entry_count = 1
entry:
  name = "hello.txt"
  mode = 0o100644 = 0x000081a4  (LE: a4 81 00 00)
  kind = 1
  id = 5ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc

payload:
  01000000
  09000000 68656c6c6f2e747874
  a4810000
  01
  5ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc

ObjectId = e3559d2789346e3fd0809d4c747c331d40139d6b2d9b11edaa0178e1127a7bb2
raw = 4d4554524f4f424a00020136000000010000000900000068656c6c6f2e747874a4810000015ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc
```

### 8.4 Commit with one parent = none

```text
parent_count = 0
tree = e3559d2789346e3fd0809d4c747c331d40139d6b2d9b11edaa0178e1127a7bb2
author = name "Test", email "test@example.com", timestamp_ns 0, tz 0
committer = 同上
message = "test\n"
line_id = 00000000000000000000000000000000

ObjectId = 17b3ecc52d6e4dd2aebe1c63277a96fd634fbdcf6d11ae63008abfaa73f4c0d6
raw = 4d4554524f4f424a0001018d00000000000000e3559d2789346e3fd0809d4c747c331d40139d6b2d9b11edaa0178e1127a7bb204000000546573741000000074657374406578616d706c652e636f6d00000000000000000000000004000000546573741000000074657374406578616d706c652e636f6d00000000000000000000000005000000746573740a00000000000000000000000000000000
```

---

## 9. 実装上の必須チェック

- 読み込み時に magic / type / version / payload_len / payload_len 上限 / ハッシュを検証する。
- tree の name / mode / kind / 重複 / 深さ / path 長を検証する。
- commit の parent_count / tree / identity / message / line_id を検証する。
- index の checksum / entry_count / path / mode / blob_id を検証する。
- ref の magic / version / checksum / generation を検証する。
- 未知の type / version / kind は拒否する。
- すべての読み込みで展開サイズ上限を適用する。

---

## 10. Encoding 変更時の ID 移行方針（M-11 / 2026-11-25）

object の `version` は **per-object** の header にあり、reader は既知の version を
すべて読む（例: tree は v1/v2、commit は v1/v2）。

- `metro migrate` は `config.format_version` だけを上げ、**object を書き換えない**。
  既存 ObjectId は安定し、v1 の tree / commit もそのまま読める。
- 新しい encoding を入れる場合の規則:
  1. **version を上げる**。同じ version でバイト列を変えてはいけない。
  2. 旧 reader を維持する（新 version を書き、旧 version も読む）のが第一候補。
     既存 object は書き換え不要。
  3. 旧 version を捨てる場合だけ、明示的な移行コマンドを用意する。
     ref / index / tags / tombstones / pins / sideline を 1 つの排他区間で
     新しい ID に書き換え、途中状態を recovery で判別できるようにする。
     **object の in-place 書き換えはしない**（content-addressed を壊すため）。
- `metro migrate --check` は現在の `format_version` と target、および
  `objects_rewritten = false` を表示する。
- `fsck` は全 object の header version を検証し、未知 version を拒否する。

