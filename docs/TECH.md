# metro 技術仕様（現行アーキテクチャ）

- 版: 2.0
- 日付: 2026-11-30
- 対象: metro 1.0.x（1.0.1 + v1.1 / v1.2 の実装）
- 状態: 実装済みの構成を説明する。wire format の正本は `FORMAT.md`、
  永続化と原子性は `STORAGE.md`、commit point は `TRANSACTIONS.md`、
  書き込み境界は `VRW.md` / `WRITE-BOUNDARY.md`。

> 旧 `TECH.md`（v0.1 設計メモ）の envelope 全体圧縮、テキスト ref、journal、
> owners / policy / session は実装されていない。本書は現行コードに合わせて全面的に置き換えた。

---

## 1. 正本ドキュメント

| 領域 | 正本 |
|---|---|
| object / index / ref / config の wire format | `FORMAT.md`（`FORMAT-FREEZE.md` が版の凍結） |
| 永続化・atomic write・durability | `STORAGE.md` |
| commit point・crash 復旧 | `TRANSACTIONS.md` / `RECOVERY.md` |
| pack | `PACK.md` |
| 書き込み境界・トランザクション | `VRW.md` / `WRITE-BOUNDARY.md` |
| line / branchline / sideline | `LINES.md` / `SPEC.md` |
| CLI | `COMMANDS.md` / `README.md` |
| remote | `REMOTE.md` |
| package / addon | `PACKAGE.md` / `ADDON-V2.md` |

`SPEC.md` はプロダクト構想を含むが、wire format を再定義しない。実装と矛盾する
場合は上表の正本とコードを優先する。

---

## 2. クレート構成

workspace は次の 10 クレートで構成する（`Cargo.toml`）。

```text
crates/
├── metro-domain/        # 型・不変条件・エラー。I/O を持たない
├── metro-format/        # object の encode / decode。ファイルシステムに触れない
├── metro-storage/       # 読み取り専用の物理層（decode / verify / pack 読み込み）
├── metro-vrw/           # 書き込み境界。atomic write / lock / object write / pack publish
├── metro-core/          # repository / ref / index / line / merge / remote / package
├── metro-sign/          # Ed25519 署名・鍵ストア
├── metro-package/       # canonical tar / manifest / `.maps`
├── metro-cli/           # bin: metro（引数解析と表示）
├── metro-test-support/  # テスト用ヘルパ
└── metro-fuzz/          # decode fuzz（配布しない）
```

依存方向:

```text
metro-cli
  └── metro-core
        ├── metro-domain
        ├── metro-format ── metro-domain
        ├── metro-storage ─ metro-domain / metro-format   （read-only）
        ├── metro-vrw ───── metro-domain / metro-format / metro-storage
        ├── metro-sign ──── metro-domain
        └── metro-package
```

- `metro-domain` は外部 crate の型を公開 API に出さない。
- `metro-format` は bytes と domain 型だけを扱い、zstd もファイル I/O も持たない。
- `metro-storage` は **read-only**。decode / verify / pack の読み込み、`Durability` 型、
  lock と `profile` / `fault` の補助だけを持つ。
- 書き込み（temp file → fsync → rename → directory fsync、object write、pack publish、
  writer lock）は `metro-vrw` が行う。`scripts/check-storage-readonly.py` が
  storage への write API 再追加を CI で止める。
- `metro-core` は VRW のクライアントであり、typed な index / ref 操作を持つ。

---

## 3. Object

### 3.1 保存形式

```text
magic:       "METROOBJ\0"  (9 bytes)
type:        u8             (1=commit, 2=tree, 3=blob, 5=chunklist)
version:     u8             (object ごと)
payload_len: u32            (展開後の payload 長、little-endian)
payload:     zstd(payload)  (payload_len バイトに展開される)
```

- header（magic / type / version / payload_len）は**非圧縮**で保存し、payload だけを
  zstd（level 3）で圧縮する。
- `type=4`（tag object）は予約。現行 reader は拒否する。tag は `refs/tags/<name>` で表す。
- 展開上限は `payload_len` と `config.max_object_size`（既定 1 GiB）。

### 3.2 ObjectId

```text
ObjectId = BLAKE3-256(magic || type || version || payload_len || payload)
```

- ハッシュ対象は**展開後の object 全体**（header + 非圧縮 payload）。
  保存ファイル上の zstd バイト列はハッシュ対象ではない。
- header も含めるので、type / version / 長さのすり替えは ID を変える。
- 内部表現は 32 バイト。文字列表現は `b3:<64 lowercase hex>`。
- 読み込み時に ID を再計算し、ファイル名と一致しなければ `CorruptObject`。
- object は immutable / content-addressed。同じ内容は同じ ID になり、再書き込みは
  既存ファイルの検証だけを行う。

### 3.3 type と version

| type | 内容 | 書く version |
|---|---|---|
| 1 | commit | 署名なし = 1、署名あり = 2 |
| 2 | tree | Mount / ChunkList を含まない = 1、含む = 2 |
| 3 | blob | 1 |
| 5 | chunk list | 2 |

- tree v2 の `kind=3` は Mount（sideline の head を指す）、`kind=4` は ChunkList。
- commit v2 は Ed25519 署名を末尾に持つ。v2 は必ず署名付き。
- reader は各 type の既知 version をすべて読む。未知 version は拒否する。
- `config.format_version`（1 / 2）は**機能ゲート**であり、object の版ではない。
  `format_version=1` の repo でも index は v2、tree / commit は必要なら v2 を書く。

### 3.4 ChunkList

- 1 MiB 以上のファイルは content-defined chunking（min 64 KiB / avg 256 KiB /
  max 1 MiB）で分割し、type=5 の chunk list に `(ObjectId, u64 length)` を並べる。
- 各 chunk は type=3 の blob。chunk list は tree から `kind=4` で参照する。
- chunk list の payload も他の object と同様に zstd 圧縮される。個々の chunk は
  blob として保存される。

---

## 4. Ref

`refs/lines/<line-id>` と `refs/tags/<name>` は 84 バイトの固定長バイナリ。

```text
magic:      "METROREF" (8 bytes)
version:    u32 = 1
head:       [u8; 32]   # unborn はゼロ
generation: u64        # ref 更新ごとに +1
checksum:   [u8; 32]   # 直前 52 バイトの BLAKE3
```

- 合計 84 バイト。テキストの `b3:<hex>` ではない。
- `head` がゼロなら unborn。unborn の `generation` は 0。
- 更新は CAS。期待 `generation` が一致しなければ `RefConflict`。
- `generation` は単調増加。桁あふれは `CorruptRef` として拒否する。
- HEAD ファイルは置かない。ref が唯一の head。
- 更新は temp → fsync → atomic replace → directory fsync（`STORAGE.md` §2）。

---

## 5. Index

index は line ごとの staged 状態を持つ再構築可能なキャッシュ。

```text
lines/<line-id>/index
```

- 現行 writer は**常に v2** を書く。v1 は読み取りのみ（v1 を読むと
  `base_assumed = true` になり、次回書き込みで v2 になる）。
- v2 のフィールドは `FORMAT.md` §4.1 が正本。要点:
  - `base_head`（index を作った時点の ref head）
  - `index_generation`（そのときの ref generation）
  - `base_assumed`（v1 から読んだため base を証明できない）
  - entry ごとの `flags`（bit0 = chunked）
- `base_head` / `index_generation` は**診断用のヒントではない**。ref と一致しない
  index で add / commit すると `RebaseRequired` で停止する。
  - staged 変更を新しい HEAD に載せ替える: `metro index rebase`
  - staged を捨てて HEAD から作り直す: `metro fsck --rebuild-index`
- `metro index migrate` は v1 index を v2 に明示移行する。
- index の更新は line lock の下で行う。index 専用 lock は無い。
- `add` は index を直接 atomic write する。`commit` / `reset` は `index.next` を
  経由し、ref 更新後に適用する（`TRANSACTIONS.md`）。

---

## 6. Pack

loose object と pack は共存する。読み込みは **loose 優先、なければ pack**。

```text
packs/
├── pack-<id>.pack
└── pack-<id>.idx
```

- pack v1: `"METROPACK" || u32 1 || u32 count || loose object files... || checksum[32]`。
  「loose object file のバイト列」をそのまま連結する（再エンコードしない）。
- pack v2: 同じ外枠に record kind を足し、payload を同一 pack 内の base に対する
  zstd raw dictionary delta として保存できる。
  - plain record: `u8 0 || loose object file`
  - delta record: `u8 1 || base_id[32] || type u8 || version u8 || payload_len u32 || delta_len u32 || delta`
- pack index も v1 / v2。v2 entry は v1 entry の後ろに `flags u8 || base_id[32]` を足す。
- v1 reader は v2 pack を拒否する。v2 reader は v1 / v2 の両方を読む。
- `gc --pack` の既定は v1。`gc --pack --delta` が v2 を生成する opt-in。
  `gc --compact` は入力の版を引き継ぐ。
- pack の公開は pack → index の順。途中の temp / 孤立 pack は `fsck --prune-temp` で掃除する。
- pack の読み書きは `locks/packs.lock` の shared / exclusive で reader と pruner を排他する。

---

## 7. リポジトリ配置

```text
.metro/
├── config.toml
├── current                       # 現在の line id
├── refs/
│   ├── lines/<line-id>           # 84 byte ref
│   └── tags/<name>               # 84 byte ref
├── objects/<xx>/<62hex>          # loose object
├── objects/tmp/                  # object の一時ファイル（同一ボリューム）
├── packs/
│   ├── pack-<id>.pack
│   ├── pack-<id>.idx
│   └── tmp/
├── lines/<line-id>/
│   ├── line.toml                 # 名前・状態・親
│   ├── index                     # index v2
│   └── index.next                # commit / reset の途中状態
├── tombstones.toml               # end 済み line の索引
├── branchlines.toml              # branchline registry
├── sidelines.toml                # sideline registry
├── pins.toml                     # view の pin
├── remotes.toml                  # remote registry
├── audit/log.jsonl               # append-only 監査ログ
├── locks/
│   ├── write.lock                # repo-wide writer lock（永続）
│   ├── lines/<line-id>.lock      # per-line lock
│   └── packs.lock                # pack 維持の shared / exclusive lock
├── addons/ packages/ keys/       # addon・package・鍵
└── cache/addons/                 # content-addressed addon cache
```

- `central` の checkout はリポジトリルート。branchline は `.metro_branchline` を、
  sideline は `.metro_sideline` を独立 store として持つ。
- registry はすべて TOML。旧 JSONC registry は使わない。
- `lines.toml` という中央 registry は無い。line の一覧は `lines/<id>/line.toml` を走査する。

---

## 8. 書き込み境界とロック

### 8.1 書き込み境界

- repo / worktree への write はすべて `metro-vrw` を通す（D33 / V5）。
- `metro-storage` は読み取り専用で、write API を持たない。
- VRW は path 検証、atomic write、durability、lock、object write、pack publish を持つ。
- addon の write は staging + `repo.apply` のみ。VRW が capability と path を検査する。

### 8.2 ロック

| lock | ファイル | 用途 |
|---|---|---|
| repo lock | `.metro/locks/write.lock` | repo 全体の writer。line lock より先に取る |
| line lock | `.metro/locks/lines/<line-id>.lock` | その line の index / ref / checkout 更新 |
| pack lock | `.metro/locks/packs.lock` | pack set の reader（shared）/ pruner（exclusive） |
| audit lock | `.metro/audit/log.lock` | audit 1 行 append |
| addon session lock | addon ごとの lock | `addon run` の多重起動防止 |

- 取得順は **repo → line**。`gc` は repo lock を取ってから全 line lock を ID 順に取る。
- lock ファイルは削除しない。OS がプロセス終了時に解放するため、stale lock の
  自動削除や `unlock` コマンドは無い。
- reader は通常 lock を取らない。index と ref の不整合を検出した場合だけ line lock を
  取って再確認する。
- lock 取得の timeout は既定 5 秒。取得できなければ `LockBusy`（retryable）。

---

## 9. commit point と crash 復旧

複数ファイルにまたがる journal（`transactions/`）は**無い**。整合性は次の性質で保つ。

1. object は immutable / content-addressed。
2. ref 更新は単一ファイルの atomic replace。これが commit point。
3. ref は存在しない object を指さない。object を fsync してから ref を更新する。
4. index は再構築可能なキャッシュ。失っても commit 済みデータは失われない。
5. untracked file は削除しない。
6. 不完全な temp file は検出できるが、自動削除しない。

commit の順序:

```text
blob / tree / commit を書く
  → 各 object を fsync（directory fsync はバッチ可）
  → index.next を書く
  → ref を atomic replace（commit point）
  → index.next を index に atomic replace
  → audit に append（best-effort）
```

- commit point より前で停止した場合、ref は変わらない。orphan object は `gc` まで残る。
- commit point 後、index 適用前に停止した場合、`index.next` の `head` / `generation` が
  現在の ref と一致すれば適用し、しなければ破棄する。
- index の base が ref と一致しない場合は `RebaseRequired`。自動で rebase しない。
- `metro index rebase` は staged 変更を新しい HEAD に 3-way で載せ替える。
  競合は `IndexRebaseConflict`（exit 1）で停止する。
- `fsck` は読み取り専用の検査。`--rebuild-index` / `--prune-temp` / `--prune-corrupt` は
  明示操作に限る。

addon の `repo.apply` だけは、crash 時に `applying` marker と backup を残す独自の
rollback 機構を持つ（`ADDON-V2.md` / `metro-core::addon_apply`）。これは repo metadata の
journal ではない。

---

## 10. line / branchline / sideline / view / remote

- **line**: 名前付きの履歴。head は `refs/lines/<id>`。`line.toml` は表示用 metadata。
- **branchline**: central の full checkout + `.metro_branchline`。object store は central と共有し、
  head は central の ref。central 側は `branchlines.toml` に登録する。
- **sideline**: サブディレクトリを独立 repo として切り出す。`.metro_sideline` が独立 store を持ち、
  親 tree には Mount（tree kind=3）だけを置く。登録は `sidelines.toml`。
- **view / pin**: sparse view と immutable pin。`pins.toml`。
- **remote**: `remotes.toml` に remote を登録し、protocol v1 の frame で
  fetch / push / pull / clone する。`ssh://` と `file://` を扱う。

line の end は checkout を trash に移し、`refs/lines/<id>` を削除して
`tombstones.toml` に残す。close は checkout と ref を残す。

---

## 11. 設計上の判断（維持する理由）

- **content-addressed / immutable**: 同一内容の重複を排除し、crash 時に「書けたか
  書けていないか」だけを問題にできる。途中まで書いた object は ref から到達不能なので
  壊れた状態を公開しない。
- **header 非圧縮 + payload 圧縮**: 読み込み時に type / version / 展開長を圧縮解除なしで
  検証でき、展開爆弾を `payload_len` で止められる。
- **index はキャッシュ**: index を失っても ref から再構築できる。staged 変更だけは
  失われるため、rebuild は明示操作にする。
- **ref の atomic replace を唯一の commit point にする**: 複数ファイルの journal を
  持たずに、ref が動いたかどうかで commit の成否を判定できる。
- **index の base を ref に固定する**: 外部 push や別プロセスが ref を動かした後に
  commit すると、変更を黙って巻き戻す commit を作ってしまう。`RebaseRequired` で止める。
- **repo → line の lock 階層**: line 単位の並列 commit を許しつつ、gc や branchline 操作の
  ような全体操作は repo lock で直列化する。
- **storage を read-only にする**: 書き込み経路を `metro-vrw` に一本化し、atomic write /
  durability / path 検証の抜けを CI で検出できる。
- **untracked を削除しない**: checkout / reset の失敗で作業中のファイルを失わない。
  削除してよいのは、更新前の index に tracked として存在し、更新後の tree に無い path だけ。
- **path 検証を全経路で行う**: `..`、絶対パス、drive letter、UNC、`.metro`、Windows 予約名、
  末尾ドット / 空白、大小文字衝突を拒否する。
- **symlink は保存しない**: v1.x は symlink / reparse point を stage も checkout もしない
  （`SymlinkUnsupported`）。`mode=120000` は decode 専用。

---

## 12. 既知の制約

- tag object（type=4）は無い。tag は `refs/tags/<name>` の ref。
- owners / policy / session を commit に埋め込む仕組みは無い。
- branchline の `copy` / `adopt` は未実装（v1.3）。
- `.metrobranch-ignore` は未実装。ignore は `.gitignore` / `.metroignore` のみ。
- `fsck --all-lines` は branchline の fork mount を中央 registry で解決するため、
  fork sideline を誤検知し得る（v1.3 で修正）。
- `diff --staged` は revision と併用できない。`diff A B --all` の `--all` は
  worktree 側にだけ効く。
- `addon install` はローカルファイルのみ。HTTP 取得は `addon cache reflash --fetch` に限る。
- Windows の directory fsync は no-op。file の `FlushFileBuffers` と atomic replace で
  できる範囲を保証する。
- `gc` の既定は report-only。削除には `--prune-now` と grace（既定 14 日）が必要。
