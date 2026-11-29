# metro v0.1 技術仕様

> 注意: 本書は v0.1 時点の設計メモ。現行の形式仕様は `FORMAT.md` / `FORMAT-FREEZE.md`、pack は `PACK.md`、remote は `REMOTE.md` を参照。

- 版: 0.1-draft
- 日付: 2026-11-02
- 状態: 実装前の技術要件
- 前提: `docs/SPEC.md`（プロダクト仕様）、`docs/LINES.md`（branchline / sideline 設計）

> **v0.1 再設計**: v0.1 の format / storage / transaction / CLI は `FORMAT.md` / `STORAGE.md` / `TRANSACTIONS.md` / `RECOVERY.md` / `COMMANDS.md` が正本。以下の §3〜§6 は初期構想であり、v0.1 の実装には使わない。v0.1 の範囲は `COMMANDS.md` §1。
>
> **サポート対象（2026-11-04 決議、2026-11-19 D27 更新）**: Windows 11 NTFS と WSL2 Ubuntu x86_64（ext4）のみ。ARM64 は通常サポート外だが、リリース前に aarch64 build と RPi4 smoke を行う。電源断試験は VM のみ。詳細は `DECISIONS.md`。
- 実装言語: Rust 2021 / MSRV 1.80

---

## 1. アーキテクチャ

### 1.1 crate

```text
projects/software/metro/
├── Cargo.toml                  # workspace
└── metro/
    ├── core/                   # lib: metro_core
    └── cli/                    # bin: metro
```

- `core` は CLI に依存しない。
- `cli` は `core` の application 層だけを使う。
- `addon` / `package` は v0.1 では README のみ。

### 1.2 層構成

```text
metro/core/src/
├── lib.rs
├── domain/          # std のみ。外部 crate を直接使わない
│   ├── object.rs
│   ├── tree.rs
│   ├── commit.rs
│   ├── tag.rs
│   ├── line.rs
│   ├── index.rs
│   ├── diff.rs
│   ├── policy.rs
│   └── error.rs
├── application/     # use case
│   ├── repository.rs
│   ├── commit.rs
│   ├── checkout.rs
│   ├── line_ops.rs
│   ├── transaction.rs
│   ├── recovery.rs
│   └── verify.rs
├── ports/           # trait
│   ├── hasher.rs
│   ├── compressor.rs
│   ├── signer.rs
│   ├── lock.rs
│   ├── clock.rs
│   └── filesystem.rs
└── infrastructure/  # 外部 crate の実装
    ├── hashing/blake3.rs
    ├── compression/zstd.rs
    ├── signing/ed25519.rs
    ├── serialization/toml.rs
    ├── serialization/json.rs
    ├── locking/fs4.rs
    ├── filesystem/real.rs
    └── time/system.rs
```

### 1.3 依存ルール

- `domain` は `std` のみ。
- `application` は `domain` と `ports` に依存する。
- `infrastructure` は `ports` を実装する。
- `cli` は `application` と `domain` の公開型に依存する。
- 外部 crate の型を公開 API に出さない。
- `#![forbid(unsafe_code)]` を core / cli に適用する。

### 1.4 主要 trait

```rust
pub trait Hasher {
    fn hash(&self, data: &[u8]) -> ObjectId;
}

pub trait Compressor {
    fn compress(&self, data: &[u8]) -> Result<Vec<u8>>;
    fn decompress(&self, data: &[u8], limit: usize) -> Result<Vec<u8>>;
}

pub trait Signer {
    fn sign(&self, key_id: &KeyId, message: &[u8]) -> Result<Signature>;
}

pub trait Verifier {
    fn verify(&self, public_key: &[u8], message: &[u8], sig: &Signature) -> Result<()>;
}

pub trait FileLock {
    fn try_lock_exclusive(&self) -> Result<()>;
    fn unlock(&self) -> Result<()>;
}

pub trait Clock {
    fn now(&self) -> OffsetDateTime;
}
```

- `Clock` はテストで固定時刻を注入するために使う。
- `Filesystem` は v0.1 では必須にしない。checkout のテストは一時ディレクトリで行う。

---

## 2. 依存ポリシー

### 2.1 採用条件

1. 自作するとバグりやすい領域（暗号、圧縮、ハッシュ、CLI 解析、diff、walk）を担う
2. Windows / Linux / ARM64 で追加のシステム依存なしにビルドできる
3. ライセンスが許容範囲（MIT / Apache-2.0 / BSD 系 / ISC）
4. MSRV 1.80 以下で動く
5. trait で隔離でき、後で差し替え可能
6. 推移的依存もライセンス監査の対象にする
7. RustSec / `cargo-deny` で脆弱性を検査する
8. 標準ライブラリで足りる機能は外部 crate を追加しない

### 2.2 初期リスト

| crate | 用途 | 区分 |
|---|---|---|
| `blake3` | ハッシュ | 必須 |
| `zstd` | 圧縮 | 必須 |
| `ed25519-dalek` | 署名プリミティブ | 必須 |
| `serde` | 設定・監査のシリアライズ | 必須 |
| `toml` | 設定ファイル | 必須 |
| `serde_json` | JSON 出力・監査 | 必須 |
| `thiserror` | エラー型 | 必須 |
| `tempfile` | 一時ファイル・atomic replace | 必須 |
| `clap` | CLI 解析 | 推奨 |
| `ignore` | ignore 対応 walk | 推奨 |
| `globset` | owner の glob | 推奨 |
| `rayon` | 並列ハッシュ・walk | 推奨 |
| `fastcdc` | コンテンツ定義チャンク | 推奨 |
| `similar` | diff | 推奨 |
| `time` | 時刻・オフセット | 推奨 |
| `hex` | 16 進変換 | 推奨 |
| `rand` | line ID 生成 | 推奨 |
| `fs4` | ファイルロック | 推奨 |
| `anyhow` | CLI の文脈付加 | CLI 限定 |

### 2.3 保留・不採用

| crate | 判断 |
|---|---|
| `fs2` | 保守停滞のため `fs4` を第一候補にする |
| `byteorder` | `std` の `to_le_bytes` で足りる範囲は自作。複雑な読み書きで採用 |
| `crc32fast` | v0.1 は BLAKE3 checksum で足りる。packfile 導入時の v0.2 |
| `memmap2` | v0.2（index / pack の高速化） |
| `parking_lot` | 競合計測後。v0.1 は std |
| `crossbeam` | `rayon` で足りる。v0.1 は不要 |
| `unicode-normalization` | パス正規化は別問題。v0.2 |
| SQLite / tokio | v0.1 では使わない |

### 2.4 運用

- `Cargo.lock` を commit する。
- `deny.toml` を置き、`cargo deny check` を実行する。
- `cargo audit` を実行する。
- `cargo +1.80 check --workspace --all-targets` と `cargo +1.80 test --workspace` を CI に入れる。
- 依存追加時は `docs/DEPENDENCIES.md` に次を記録する。
  - 用途
  - 代替案
  - ライセンス
  - MSRV
  - ビルド時のシステム依存
  - 隔離する trait
- `zstd-sys` の C ビルドを Windows / Linux / ARM64 で確認する。
- `ed25519-dalek` は署名プリミティブのみ。鍵管理・信頼・ポリシーは `domain/policy` と `infrastructure/signing` に置く。

---

## 3. バイナリ形式（初期構想）

> v0.1 の wire format は `FORMAT.md` を正本とする。

### 3.1 共通プリミティブ

- 整数: little-endian
- 文字列: `u32` バイト長 + UTF-8
- リスト: `u32` 件数 + 要素
- マップ: `u32` 件数 + キー順の (string, bytes)
- 真偽値: `u8`（0/1）
- Option: `u8` タグ（0=None, 1=Some）+ 値

### 3.2 object envelope

```text
magic:      "METROOBJ\0"  (9 bytes)
type:       u8             (1=commit, 2=tree, 3=blob, 4=tag, 5=chunklist)
version:    u8             (1)
payload_len:u32
payload:    bytes
```

- Object ID = envelope 全体の BLAKE3-256。
- 保存時は envelope 全体を zstd 圧縮する。
- 読み込み時に展開サイズを `payload_len` で制限する。
- ID は `b3:<64 hex>` で表記する。

### 3.3 commit

```text
parent_count: u32
parents:      [ObjectId; parent_count]
tree:         ObjectId
author:       Identity
committer:    Identity
message:      string
line_id:      [u8; 16]
owners:       Option<ObjectId>
policy:       Option<ObjectId>
session_id:   Option<string>
extra_count:  u32
extra:        [(string, bytes); extra_count]  # key 順
signature:    Option<Signature>
```

- `owners` / `policy` は commit 時点の `owners.toml` / `policy.toml` を blob 化したもの。
- `verify` は commit に記録された blob を使って当時の所有権・ポリシーを検査する。

`Identity`:

```text
name:            string
email:           string
timestamp_ms:    i64
tz_offset_min:   i32
```

### 3.4 tree

```text
entry_count: u32
entries:     [TreeEntry; entry_count]  # name のバイト順
```

`TreeEntry`:

```text
name: string
mode: u32        # 100644 / 100755 / 120000
kind: u8         # 1=blob, 2=tree
id:   ObjectId
```

- 重複名、`..`、絶対パス、`.metro` を拒否する。
- tree の深さ上限は 1024。

### 3.5 blob / chunklist

- 小さいファイル: type 3 の blob。payload は raw bytes。
- 大きいファイル: type 5 の chunklist。

```text
ChunkList {
  total_size: u64
  chunk_count: u32
  chunk_ids: [ObjectId; chunk_count]
}
```

- チャンクファイル:

```text
magic: "METROCH1" (8 bytes)
raw_len: u32
payload: zstd(raw bytes)
```

- チャンク ID = raw bytes の BLAKE3。
- 展開サイズは `raw_len` で制限する。
- ChunkList も object として `objects/` に保存する。
- chunk の順序は保持する。重複 chunk は同じ ID を共有する。
- 読み込み時に各 chunk の BLAKE3 を検証する。

### 3.6 tag

```text
target:    ObjectId
name:      string
tagger:    Identity
message:   string
signature: Option<Signature>
```

### 3.7 signature

```text
key_id:    string
algorithm: u8      # 1=Ed25519
bytes:     [u8; 64]
```

- commit の署名対象: `signature = None` として再エンコードした commit payload。
- ドメイン分離: `BLAKE3("metro-commit-sig-v1" || payload)`。
- tag も同様に `"metro-tag-sig-v1"`。

### 3.8 index

```text
magic:       "METROIDX" (8 bytes)
version:     u32 (1)
line_id:     [u8; 16]
target_head: ObjectId
base_generation:  u64
index_generation: u64
entry_count: u32
entries:     [IndexEntry; entry_count]  # path のバイト順
checksum:    [u8; 32]                   # 直前までの BLAKE3
```

- `target_head` と `base_generation` が現在の ref / `lines/<id>/generation` と一致しない index は stale。
- `index_generation` は index 更新ごとに増える。書き込みは CAS で行う。
- 更新手順:
  1. `locks/index-<id>.lock` を取得
  2. 現在の index を読み、`index_generation` が期待値と一致するか確認
  3. 不一致なら `IndexConflict`。呼び出し側は再読込して操作をやり直す
  4. 一致すれば変更を適用し、`index_generation + 1` で書く
- staged entry があって stale な場合は拒否し、なければ自動再読込する。
- `metro index reload` で HEAD から index を再構築できる。

`IndexEntry`:

```text
path:       string
mode:       u32
blob_id:    ObjectId
size:       u64
mtime_sec:  i64
mtime_nsec: u32
ctime_sec:  i64
ctime_nsec: u32
dev:        u64
ino:        u64
flags:      u32
```

- Windows では `dev` / `ino` に volume serial / file index を入れる。
- v0.1 の `flags` は予約。

### 3.9 ref

- `refs/lines/<id>`: `b3:<hex>\n`。line の head の正本。
- `refs/tombstones/<id>`: `b3:<hex>\n`。終了 line の最終 head の正本。
- `refs/tags/<name>`: target の ObjectId
- unborn は ref ファイルなし。
- HEAD ファイルは置かない。`refs/lines/<id>` が唯一の head。
- `lines/<id>/generation` は ref 更新ごとに増える u64。

### 3.10 line / marker / config / audit

`line.toml`:

```toml
id = "..."
name = "feature"
state = "active"        # active | closed | ending
base = "..."            # 任意
created_at = "..."
path = ".metro/checkouts/<line-id>"
trash = ""              # end 時の移動先（監査用）

[policy]
require_signature = false
allow_rewrite = true

[session]
enabled = false
```

`.metro-line`:

```toml
id = "..."
repo = "D:/Workspace/worktree/metro"
```

`config.toml`:

```toml
version = 1
default_line = "central"
repo_id = "..."
hash = "blake3-256"

[durability]
mode = "critical"       # none | critical | all

[chunking]
threshold = 1048576
min = 262144
avg = 1048576
max = 4194304

[user]
name = "..."
email = "..."
signing_key = ""

[symlinks]
mode = "auto"           # auto | true | false

[time]
trust = "audit"         # audit | signed | strict
```

`keys/trust.toml`:

```toml
[keys."<key-id>"]
status = "trusted"      # trusted | revoked
added_at = "..."
revoked_at = ""
roles = ["core"]
```

`tombstones.toml`:

```toml
[lines."<line-id>"]
name = "feature"
base = "..."
ended_at = "..."
ended_by = "..."
reason = "end"
trash = ".metro/trash/<line-id>/<ts>"
merge_commit = ""       # v0.2
```

- head は `refs/tombstones/<id>` を読む。重複して持たない。

`audit/log.jsonl`:

```json
{"v":1,"seq":42,"id":"b3:...","prev":"b3:...","txid":"...","event_id":"...","recorded_at":"...","signed_at":"...","actor":"key:...","action":"commit","target":"line:...","result":"ok","detail":{}}
```

- `seq` はリポジトリ内で単調増加。
- `id` = BLAKE3(`prev` || canonical_json(record without id))。
- `prev` は直前レコードの `id`。先頭は 32 バイトゼロ。
- `txid` / `event_id` は transaction からの冪等な再実行に使う。
- `signed_at` は commit / tag の Identity 時刻。`recorded_at` は audit を書いた時刻。
- canonical_json はキー順・空白なし・UTF-8。
- 不完全な末尾レコードは警告し、自動 truncate しない。
- ローテーションは v0.2（`audit/archive/`）。

---

## 4. ストレージ（初期構想）

> v0.1 の永続化は `STORAGE.md` を正本とする。

### 4.1 配置

```text
.metro/
├── config.toml
├── refs/
│   ├── lines/<id>
│   ├── tombstones/<id>
│   └── tags/<name>
├── objects/
│   ├── info/
│   └── <xx>/<rest>
├── chunks/<xx>/<rest>
├── owners.toml
├── policy.toml
├── keys/
│   ├── <key-id>.pub
│   └── trust.toml
├── audit/
│   ├── log.jsonl
│   └── archive/              # v0.2
├── tombstones.toml
├── lines/<id>/
│   ├── line.toml
│   ├── generation
│   ├── index
│   └── ops/                  # v0.2 realtime
├── checkouts/<id>/
│   ├── .metro-line
│   └── ...
├── trash/<id>/<ts>/
│   ├── meta.toml
│   └── ...
├── transactions/<txid>/
│   └── journal
├── locks/
├── recovery/
├── gc/                        # v0.2
└── tmp/
```

- `central` の checkout はリポジトリルート（例外）。
- それ以外の line の既定 checkout は `.metro/checkouts/<line-id>/`。
- `--path` で外部パスを指定できる。repo 内で `.metro` の外は拒否する。
- checkout 直下に `.metro-line` を置く。
- `checkouts` / `trash` は line ID ベース。name は表示専用。
- `tombstones.toml` は索引。最終 head の正本は `refs/tombstones/<id>`。
- `locks/` は全 lock を集約する。
- `transactions/` は複数ファイル操作のジャーナル。`recovery/` は復旧レポート。
- `gc/` は v0.2 の GC 状態。
- `.metro` は central の status から除外する。

### 4.2 圧縮

- object: zstd level 3
- chunk: zstd level 1
- 展開上限:
  - object: `payload_len`
  - chunk: `raw_len`
  - 上限を超えたら `CorruptObject`

### 4.3 原子性

- 書き込み: 同一ディレクトリに temp → `sync_all` → `persist`（atomic replace）。
- ref: `locks/ref-<id>.lock` を `create_new` → `fs4` で排他 → 現在値を確認 → temp → `persist` → lock 削除。
- index: `locks/index-<id>.lock` → temp → `persist`。
- audit: `locks/audit.lock` を取得して 1 行 append。
- 複数ファイル操作: `transactions/<txid>/journal` を書いてから実行する。
- Windows の rename は `tempfile::NamedTempFile::persist` を使う。

### 4.4 durability

```toml
[durability]
mode = "critical"
```

- `none`: fsync しない。
- `critical`: ref / index / audit / transaction journal を fsync。object / chunk は close のみ。
- `all`: object / chunk も fsync。
- CLI `--fsync` で一時上書き。

### 4.5 trash

- `end` は checkout を `.metro/trash/<line-id>/<timestamp>/` に移動する。
- `meta.toml` に line_id / name / head / base / reason / actor / timestamp / original_path を記録する。
- `close` は checkout を残す。
- 同一ボリュームなので `rename` を使う。
- `--path` で外部ボリュームを指定した場合のみ、copy → サイズ/BLAKE3 検証 → 元削除。
- 移動失敗時は line を `ending` 状態で残し、ref と metadata を消さない。
- `metro gc` は v0.2。v0.1 では trash を手動削除できる。

---

## 5. アルゴリズム（初期構想）

### 5.1 status

1. HEAD tree と index を比較 → staged
2. index と作業ツリーを stat 比較
3. 差分のあるファイルだけハッシュ → unstaged
4. 未追跡ファイルを walk
5. `.gitignore` / `.metroignore` を untracked に適用

- racy timestamp: index 書き込み時刻と mtime が近い場合は再ハッシュする。
- walk は自前実装、ignore の glob 照合は `glob` crate。
- 大小文字衝突は Windows で検出する。

### 5.2 diff

- 先頭 8000 バイトに NUL → バイナリ。
- 不正 UTF-8 もバイナリ扱い。
- `similar` の Myers、unified、context 3。
- 既定: working vs index。
- `--staged`: index vs HEAD。
- `<rev>`: working vs rev。
- `<a> <b>`: 2 rev。
- 1 MB 超はヒューリスティックに切り替え、必要なら「files differ」にフォールバック。

### 5.3 chunking

- `fastcdc`。
- 1 MiB 以上で適用。
- min 256 KiB / avg 1 MiB / max 4 MiB。
- ストリーム処理し、ファイル全体をメモリに載せない。

### 5.4 checkout

- tree を深さ優先で走査。
- ディレクトリ作成 → ファイルごとに temp → `persist`。
- symlink は `core.symlinks` に従う。
- `--hard` / `--sync` は tree にないファイルを削除する。
- `.metro` と `.metro-line` は保護する。
- パス検証:
  - `..`、絶対パス、ドライブレター、UNC を拒否
  - `.metro` を拒否
  - Windows 予約名、末尾ドット/空白を拒否
  - symlink の親を辿らない

### 5.5 owner 照合

- `globset`。
- 変更パス（staged）に対して最も具体的なパターンを適用する。
- 具体度:
  1. リテラル一致
  2. 長いリテラル前置詞
  3. ワイルドカードが少ない
  4. 後定義
- 該当なしは `role:default`。
- 削除は旧パスの owner を見る。
- rename detection は v0.1 では行わない（削除 + 追加として扱う）。

### 5.6 署名

- Ed25519。
- 秘密鍵: 32 バイト seed + 32 バイト public + checksum の独自形式、0600。
- 公開鍵: `.metro/keys/<key-id>.pub` に hex。
- key id: `BLAKE3(public_key)` の先頭 16 バイトの hex。
- commit / tag の署名対象は 3.7 の通り。
- Windows では 0600 を保証できないため、ユーザープロファイル配下に置き、警告を出す。
- `keys/trust.toml` で status (trusted/revoked), added_at, revoked_at, roles を管理する。
- commit / tag の `Identity.timestamp_ms` は署名対象に含まれる。改変すると署名検証が失敗する。
- ただし署名時刻は自己申告であり、ローカル時計の改変で過去に偽装できる。
- audit には `signed_at` と `recorded_at` を記録する。
- revoke 判定:
  - audit がある場合: `signed_at < revoked_at` かつ `recorded_at < revoked_at` を要求する。
  - audit がない場合（import 等）: `signed_at` を使うが、`[time] trust` の設定に従う。
  - `strict`: audit がない commit は失効判定不能として拒否する。
- `[time] trust = "audit" | "signed" | "strict"`。既定は `audit`。
- ローカル時計は信頼できないため、厳密な時刻保証が必要なら外部タイムスタンプ / transparency log を v0.2 以降で検討する。
- `metro verify` は `revoked_by_signed_time` / `revoked_by_audit_time` を区別して表示する。
- `metro key revoke <id>` は trust.toml を更新し、audit に記録する。

### 5.7 log

- 現在の line head から祖先を走査。
- 既定は committer time の降順、同時刻は ObjectId 順。
- `--oneline`, `-n`, `--verify`。
- v0.2 で `--graph`, `--topo-order`。

### 5.8 reset

- `--soft`: ref のみ。
- `--mixed`（既定）: ref + index。
- `--hard`: ref + index + checkout。dirty なら確認。
- `allow_rewrite = false` の line では拒否。
- 監査ログに old/new head を記録。

### 5.9 owners / policy の更新

- `owners.toml` / `policy.toml` は `locks/policy.lock` の下で temp + `persist` する。
- commit 時に両ファイルを blob 化し、commit の `owners` / `policy` フィールドに記録する。
- これにより、後から owners / policy が変わっても commit 時点のポリシーで `verify` できる。
- owners / policy の変更は audit に記録する。

---

## 6. 並行性・クラッシュ安全性（初期構想）

> v0.1 は `STORAGE.md` の single writer、`TRANSACTIONS.md` の commit point、`RECOVERY.md` の fsck を使う。

### 6.1 ロック

`locks/` に集約する。

- `locks/line-<id>.lock`
- `locks/index-<id>.lock`
- `locks/ref-<id>.lock`（lines / tombstones / tags）
- `locks/policy.lock`
- `locks/audit.lock`
- `locks/trash.lock`
- `locks/transaction.lock`
- `locks/gc.lock`（v0.2）

取得順は固定する。

```text
transaction -> gc -> line -> index -> ref -> policy -> audit -> trash
```

- `fs4` で OS レベルの排他を取る。
- lock ファイルには `pid`, `host`, `txid`, `started_at`, `resource` を書く。
- stale 判定: 同一 host で pid が存在しない、または 10 分超。
- stale でも自動削除しない。`metro unlock <resource>` で明示解除する。
- `--force` は stale lock を無視できるが、プロセスは殺さない。
- lock 取得は timeout 付き（既定 5 秒、`--lock-timeout`）。

### 6.2 書き込み順

1. tree / blob / chunk を書く
2. commit を書く
3. ref を CAS で更新
4. audit に追記

- 途中で失敗した場合、ref は変わらない。orphan object は v0.2 の gc で回収する。
- `METRO_TEST_CRASH_AT` で各段階のクラッシュを注入できるようにする。

### 6.3 checkout の並行性

- 同じ line の checkout / index を更新する操作は `line.lock` を取る。
- `status` は読み取りのみで lock を取らない。
- `change` は既存ディレクトリに入るだけなら lock 不要。
- `change --sync` / `reset --hard` は lock を取る。

### 6.4 transactions

複数ファイルにまたがる操作は `transactions/<txid>/journal` に記録する。

対象: commit, line create, line close, line end, line rename, line move, reset, change --sync。

状態遷移:

```text
prepared -> running -> committed -> audited -> cleaned
```

journal は JSONL:

```json
{"v":1,"txid":"...","op":"line.end","state":"prepared","ts":"...","actor":"..."}
{"step":"move_checkout","state":"running","data":{...},"ts":"..."}
{"step":"move_checkout","state":"done","data":{...},"ts":"..."}
{"state":"committed","ts":"..."}
{"state":"audited","ts":"..."}
```

- 各レコードは fsync する（durability が `critical` 以上）。
- step は冪等にする。再実行しても同じ結果になること。
- `committed` は「操作として成立した」点。audit はその後に行う。
- `audited` の後に transaction ディレクトリを削除する。
- 途中で失敗した場合、journal を残す。

#### 6.4.1 commit point と step

| op | commit point | steps |
|---|---|---|
| commit | ref の CAS 更新 | write_objects, update_ref, update_index, audit |
| line.create | ref 作成 | create_metadata, create_ref, create_checkout, write_marker, audit |
| line.close | `line.toml` の state=closed | set_state, audit |
| line.end | ref を tombstone に置換 | set_state_ending, move_checkout, replace_ref, update_tombstones, remove_metadata, audit |
| line.rename | `line.toml` の name 更新 | update_name, audit |
| line.move | `line.toml` の path 更新 | move_checkout, update_path, update_marker, audit |
| reset | ref の CAS 更新 | update_ref, update_index, checkout, audit |
| change.sync | index の CAS 更新 | update_index, checkout, audit |

- commit point より前で停止した場合は rollback する。
- commit point より後で停止した場合は rollforward する。
- commit の orphan object は削除しない（v0.2 の gc で回収）。
- `line.end` の commit point は ref 置換。それ以前に move した checkout は trash から戻す。
- `line.create` の commit point は ref 作成。それ以前の metadata / checkout は削除する。

step の冪等性:

- `write_objects`: content-addressed なので再実行可能。
- `update_ref`: 既に target なら成功。old のままなら CAS で更新。それ以外は conflict。
- `update_index`: `index_generation` の CAS。既に target なら成功。
- `move_checkout`: source があれば move。destination のみなら完了。両方あれば conflict。
- `set_state` / `update_tombstones` / `update_path`: keyed write で冪等。
- `remove_metadata`: 既に無ければ完了。
- `audit`: `event_id` による append-if-absent。

### 6.5 recovery

- 起動時に `transactions/` を走査する。
- 1 つの transaction は `locks/transaction.lock` の下で復旧する。
- 実際のリポジトリ状態を見て commit point に到達したかを判定する。journal のマーカーだけを信じない。
- commit point 未到達: 完了済み step を逆順に rollback する。
- commit point 到達済み: 残りの step を rollforward する。
- 復旧結果を `recovery/<txid>.json` に残す。
- 不明な状態は自動削除せず、`metro recover` で人間に提示する。
- `metro recover` は冪等。

クラッシュ位置ごとの扱い:

| クラッシュ位置 | 状態 | 復旧 |
|---|---|---|
| commit point 前 | prepared / running | 完了 step を rollback |
| commit point 後、`committed` 前 | 操作は成立 | 実状態を確認して rollforward |
| `committed` 後、`audited` 前 | audit 未記録 | audit を冪等に再実行 |
| `audited` 後、cleanup 前 | 後処理のみ | transaction ディレクトリを削除 |
| 判定不能 | 不明 | 自動処理せず `recovery/<txid>.json` に記録 |

Audit の再実行:

- audit レコードは `txid` と `event_id` を持つ。
- `event_id` = `BLAKE3(txid || op || step)`。
- `append_if_absent(event_id)` で重複を防ぐ。
- v0.1 は audit ログを走査して event_id を確認する。件数が増えたら v0.2 で索引を追加する。
- audit は append-only。復旧時も既存行を書き換えない。

起動時の挙動:

- 書き込み系コマンドは、未完了 transaction があれば自動 recovery を試みる。
- recovery に失敗した場合は書き込みを拒否し、`metro recover` を案内する。
- 読み取り系コマンドは警告のみで実行できる。

### 6.6 GC（v0.2）

- `gc/` に last_run, retention, marks を置く。
- mark root:
  - `refs/lines/*`
  - `refs/tags/*`
  - `refs/tombstones/*`
  - `lines/*/index` の staged blob
  - `transactions/*/journal` が参照する object
- sweep: 到達不能 object / chunk を retention 経過後に削除。
- packfile は v0.2。
- GC 中は `locks/gc.lock` を取り、他操作を止める。

### 6.7 audit integrity

- 各レコードは `seq`, `id`, `prev` を持つ hash chain。
- `metro audit verify` で chain を検証する。
- 不完全な末尾レコードは警告し、自動 truncate しない。
- ローテーションは v0.2。`audit/archive/` に移し、`prev` は継続する。

---

## 7. パス・セキュリティ

### 7.1 パス

- v0.1 は UTF-8 のみ。
- 非 UTF-8 は `UnsupportedPathEncoding`。
- tree 内は `/` 区切り。
- Windows 予約名（CON, PRN, AUX, NUL, COM1-9, LPT1-9）を拒否。
- 末尾のドット/空白を拒否。
- 大小文字違いの衝突を検出。
- パス長は Windows の long path を考慮し、絶対パスで扱う。

### 7.2 symlink

- `core.symlinks`:
  - `auto`: Unix は実体、Windows はテキスト代替
  - `true`: 全 OS で実体
  - `false`: 全 OS でテキスト代替
- テキスト代替は「リンク先を内容に持つ通常ファイル」。index の mode は 120000 のまま。
- junction / reparse point は v0.1 では拒否。

### 7.3 不正リポジトリ対策

- object / index の長さ・件数・深さに上限を設ける。
- zstd の展開上限を必須にする。
- tree の重複名・循環を拒否する。
- commit の parent 循環を拒否する。
- ref / line / tag 名を検証する。
- 署名検証でアルゴリズム混乱を防ぐ。
- object / index パーサを fuzz する。
- checkout は symlink の親を辿らない。TOCTOU はベストエフォートで、制限を文書化する。

---

## 8. CLI 契約

### 8.1 グローバルオプション

- `--repo <path>`
- `--line <name>`
- `-C <path>`
- `--json`
- `--quiet`
- `--no-color`
- `--fsync`
- `-v`, `-vv`

### 8.2 コマンド

```text
metro init
metro line add <name> [--from <line>[@<rev>]] [--path <dir>]
metro line list [--json]
metro line show <name>
metro line rename <name> <new>
metro line move <name> <path>
metro change <name> [--path] [--yes] [--no-create]
metro change --sync [<name>] [--force]
metro checkout [<line>] [--force]
metro end [line] [--force]
metro close [line] [--force]
metro add <path>... | -A
metro commit -m <msg> | -F <file>
metro tag <name> [-a -m <msg>] [-s]
metro tag -l | -d <name>
metro status [--short] [--json]
metro log [-n <count>] [--oneline] [--verify]
metro diff [--staged] [<rev>] [<a> <b>] [-- <path>]
metro reset [--soft|--mixed|--hard] <rev>
metro index reload [<line>]
metro key generate [--name <id>]
metro key list
metro key trust <pubkey>
metro key revoke <key-id>
metro verify [--all]
metro audit verify
metro recover
metro unlock <resource>
metro gc [--now]        # v0.2
metro shell-init <bash|zsh|pwsh>
```

### 8.3 change と checkout

- `metro change <line>`:
  - 対象 line を解決する
  - checkout がなければ head から作成する
  - 既存ディレクトリには入るだけで、ファイルを上書きしない
  - dirty でも入れる
- `metro change --sync [<line>]`:
  - Git checkout 相当。作業ツリーと index を line head に合わせる
  - dirty なら拒否。`--force` で破棄
- `metro checkout [<line>]`:
  - `metro change --sync` の別名。change 系に内包しつつ、慣れた名前でも使える
  - パス単位 restore は v0.2
- `metro change --path <line>`:
  - パスだけ出力する
- `metro change --restore <path>...`:
  - 指定パスを head から復元する（v0.2）

### 8.4 出力・終了コード

- `--json` のスキーマは固定する。
  - `line list`: array of `{id,name,state,base,head,path,created_at}`
  - `status`: `{line,head,staged,unstaged,untracked}`
  - `log`: array of `{id,parents,author,committer,message,line_id,signature}`
  - `verify`: `{ok: bool, entries: [{target, id, signature, owner, policy, result, signed_at, recorded_at, revoked_at, time_status}]}`
- エラーは stderr。`--json` 時は `{"error":{"code","message"}}`。
- 終了コード: 0=成功, 1=一般, 2=usage, 3=整合性/conflict, 4=policy。

---

## 9. line ライフサイクル実装（v0.2 以降）

### 9.1 init

- `.metro/` を作成。
- `central` line を作成。
- `central` の checkout はリポジトリルート。
- `refs/lines/<central-id>` が head。HEAD ファイルは置かない。
- 初期 commit は作らない。

### 9.2 line add

- 既定の base は現在の line head。
- checkout は `.metro/checkouts/<line-id>/`。
- name は表示用。checkout パスには使わない。
- `--path` で変更。
- 既存の非空ディレクトリは拒否。
- 他の checkout の内側は拒否。
- metadata、ref、checkout、index、marker を作成。

### 9.3 line rename

- name を変更する。checkout は ID ベースなので移動しない。
- 表示名と内部 ID を分離する。
- 監査ログに記録する。

### 9.4 line move

- checkout を移動する。
- metadata と `.metro-line` を更新する。
- 移動先が存在する場合は拒否。

### 9.5 close

- dirty なら拒否。`--force` で続行。
- checkout は残す。
- `state = closed`。
- `refs/lines/<id>` は保持。
- `line list` に `(closed)`。
- `change` でそのまま入れる。

### 9.6 end

- dirty なら拒否。`--force` で続行。
- checkout を `.metro/trash/<id>/<ts>/` に移動。
- `refs/lines/<id>` を削除し、`refs/tombstones/<id>` を作成。
- `tombstones.toml` に記録。
- 移動失敗時は `ending` 状態で停止し、ref/metadata を残す。
- プロセスは殺さない。
- trash は v0.2 の `metro gc` まで残す。v0.1 では手動削除も可能。
- `central` は対象外。

### 9.7 change

- active: checkout に入る。無ければ head から作成。
- closed: checkout は残っているのでそのまま入る。無ければ head から作成。
- unknown: 確認プロンプトのうえ `central` から作成。
- ended: 確認プロンプトのうえ `central` から新規作成。
- `--sync`: head に合わせて checkout / index を更新。
- `metro checkout`: `--sync` の別名。
- `--path`: パス出力。
- shell integration は `metro shell-init`。

---

## 10. テスト・ベンチマーク

### 10.1 テスト

| 層 | 内容 |
|---|---|
| 単体 | object / tree / index / diff / ignore / glob |
| 結合 | init → add → commit → line add → change → close/end |
| 性質 | エンコード往復、index 往復、DAG 不変条件 |
| クラッシュ | `METRO_TEST_CRASH_AT` で各段階を強制終了 |
| セキュリティ | パス逸脱、symlink 脱出、長さ境界、展開爆弾、署名偽造 |
| クロスプラットフォーム | Windows / Linux / ARM64 |
| CLI | `assert_cmd` / `predicates` の golden test |

### 10.2 ベンチマーク

- `criterion`:
  - hash 1 MiB
  - object encode/decode
  - index read/write 10k / 100k
  - status warm / cold
  - commit 10k / 100k
  - log 1000 commits
  - diff 1 MB
  - chunking 100 MB
- テストリポジトリ生成スクリプト:
  - 10k / 100k files
  - 1 GB / 10 GB
  - 大きなファイル、深いディレクトリ、symlink、日本語パス

### 10.3 受け入れ条件

- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo +1.80 check/test --workspace --all-targets`
- `cargo deny check`
- `FORMAT.md` の test vector と一致する
- `metro fsck` が破損 object / ref / index を検出する
- crash matrix（`TRANSACTIONS.md` §3.2）で commit / index が壊れない
- checkout が untracked file を削除しない
- Windows / Linux / ARM64 で基本シナリオが通る
- 10k files の status が 1 秒以内（v0.1）
- 100k / 200ms は v0.2 の目標

---

## 11. 決定済みの技術要件

> v0.2 以降の構想。v0.1 の決定は `FORMAT.md` / `STORAGE.md` / `TRANSACTIONS.md` / `RECOVERY.md` / `COMMANDS.md` を参照する。

1. `central` の checkout はリポジトリルート。他は `.metro/checkouts/<line-id>`。
2. Git checkout 相当は `metro change --sync` と `metro checkout` の両方。
3. パス単位 restore は v0.2。
4. `line rename` は name のみ変更。checkout は ID ベースなので移動しない。
5. trash は `.metro/trash/<line-id>/<ts>`。v0.2 の gc まで残す。
6. index は独自バイナリ `METROIDX`。`target_head` / `base_generation` / `index_generation` を持つ。
7. `end --force` はプロセスを殺さない。dirty / stale lock の無視に限定。
8. `close` は checkout を残す。
9. 依存は `fs4` 中心。`byteorder` は必要時、`crc32fast` / `memmap2` は v0.2。
10. durability は設定切替。既定は `critical`。
11. Windows は UTF-8 パス + symlink テキスト代替。
12. `refs/tombstones/<id>` が最終 head の正本。`tombstones.toml` は索引。
13. audit は `seq` / `id` / `prev` の hash chain。
14. 複数ファイル操作は `transactions/` にジャーナリングする。
15. `locks/` に lock を集約し、取得順を固定する。
16. `recovery/` は復旧レポート、`gc/` は v0.2 の GC 状態。
17. commit は `owners` / `policy` の blob を参照し、当時のポリシーを検証できる。
18. `keys/trust.toml` で信頼・失効を管理する。
19. `checkouts` / `trash` は ID ベース。name は表示専用。
20. `objects/info/` と `audit/archive/` を v0.2 用に予約する。
21. index は `base_generation` + `index_generation` の CAS で更新する。
22. transaction journal を復旧の正本とし、audit は `event_id` で冪等に再実行する。
23. revoke 判定は `signed_at` と `recorded_at` の両方を使う。
24. journal の step 種別と commit point を v0.1 で固定する。

## 12. 残る未決事項

1. `metro verify` の JSON スキーマ: 基本形 `{ok, entries[]}` を v0.1 で定義し、詳細は v0.2
2. Windows Restart Manager: v0.2
3. `.gitignore` / `.metroignore`: 次パッチで実装（`glob` crate、nested 対応）。ユーザー global ignore は未実装
4. `metro checkout --from <rev>`: v0.2
5. `gc/` の retention と mark root: v0.2
6. packfile / remote: v0.2 以降
7. addon / package: v0.2 以降
8. 外部タイムスタンプ / transparency log: v0.2 以降

## 13. 決定履歴

| 日付 | 決定 |
|---|---|
| 2026-11-02 | index は独自バイナリ `METROIDX` |
| 2026-11-02 | `change` は line ごとの checkout に入る。`--sync` で Git checkout 相当 |
| 2026-11-02 | `metro checkout` を `--sync` の別名として追加 |
| 2026-11-02 | `central` の checkout はリポジトリルート（例外） |
| 2026-11-02 | パス単位 restore は v0.2 |
| 2026-11-02 | checkouts / trash は line ID ベース。name は表示専用 |
| 2026-11-02 | `line rename` は name のみ変更し、checkout を移動しない |
| 2026-11-02 | `end` は checkout を `.metro/trash/<line-id>/<ts>` に移動 |
| 2026-11-02 | `end --force` はプロセスを強制終了しない |
| 2026-11-02 | trash は v0.2 の gc まで保持 |
| 2026-11-02 | 依存は `fs4` 中心、`fs2` は不採用 |
| 2026-11-02 | durability は `none` / `critical` / `all` の設定切替 |
| 2026-11-02 | Windows は UTF-8 パス + symlink テキスト代替 |
| 2026-11-02 | `refs/tombstones/<id>` を最終 head の正本、`tombstones.toml` を索引にする |
| 2026-11-02 | index に `target_head` / `base_generation` / `index_generation` を持たせる |
| 2026-11-02 | audit に `seq` / `id` / `prev` の hash chain を導入する |
| 2026-11-02 | `transactions/` で複数ファイル操作をジャーナリングする |
| 2026-11-02 | `locks/` に lock を集約し、取得順を固定する |
| 2026-11-02 | `recovery/` と `gc/` を追加する |
| 2026-11-02 | commit に owners / policy の blob を記録する |
| 2026-11-02 | `keys/trust.toml` で信頼・失効を管理する |
| 2026-11-02 | index は `base_generation` + `index_generation` の CAS で更新する |
| 2026-11-02 | transaction journal を復旧の正本とし、audit を `event_id` で冪等に再実行する |
| 2026-11-02 | revoke 判定は `signed_at` と `recorded_at` の両方を使う |
| 2026-11-02 | journal の step 種別と commit point を v0.1 で固定する |
