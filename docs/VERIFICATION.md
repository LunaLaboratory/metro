# metro v0.1 仕様適合マトリクス

- 版: 1.2
- 日付: 2026-11-06
- 対象: v0.1 実装
- 正本: `FORMAT.md` / `STORAGE.md` / `TRANSACTIONS.md` / `RECOVERY.md` / `COMMANDS.md`
- 補助: `ARCHITECTURE.md` / `FILESYSTEM.md` / `SECURITY.md` / `RELIABILITY.md`

状態の意味:

| 状態 | 意味 |
|---|---|
| OK | 実装済みでテストまたは手動確認がある |
| PARTIAL | 実装済みだが仕様の一部を満たさない |
| DEVIATION | 仕様と実装が異なる（意図的な簡略化を含む） |
| MISSING | 未実装 |
| N/A | v0.1 の対象外 |

---

## 1. FORMAT.md

| 項目 | 状態 | 実装 / テスト | 備考 |
|---|---|---|---|
| ObjectId = 32 raw bytes、表示 `b3:<hex>` | OK | `metro-domain` `ObjectId` | 小文字 hex |
| `METROOBJ\0` + type + version + payload_len | OK | `metro-format` | test vector あり |
| ObjectId = BLAKE3(header + payload) | OK | `object_id` | 圧縮前で計算 |
| stored = header 非圧縮 + zstd payload | OK | `metro-storage` | |
| 展開前に `payload_len` 上限を確認 | OK | `decode_header` → `zstd::bulk::decompress(max)` | |
| 読み込み後に ObjectId 再計算 | OK | `ObjectStore::read` | |
| Identity (name/email/timestamp_ns/tz_offset_min) | PARTIAL | `metro-domain::Identity` | `tz_offset_min` は常に 0（UTC） |
| Commit v1 (parents/tree/author/committer/message/line_id) | OK | `metro-format` test vector | |
| parent_count 0/1 を書く、最大 16 を読む | OK | `Commit::new` / decode | |
| message 1 MiB 上限 | OK | `MAX_MESSAGE_BYTES` | |
| Tree v1 (name/mode/kind/id, name 昇順) | OK | `Tree` / `TreeEntry` | |
| name の `/` `\` NUL `.` `..` `.metro*` 拒否 | OK | `validate_entry_name` | |
| mode 100644 / 100755 / 120000 / 040000 | OK | `FileMode` | 040000 は tree 専用 |
| kind と mode の整合 | OK | `TreeEntry::new` | `InvalidTreeEntryMode` |
| entry_count 最大 1,000,000 | OK | `MAX_TREE_ENTRIES` | |
| 重複 name 拒否 | OK | `Tree::new` | |
| tree 深さ最大 1024 | OK | `tree::write_dir` / `flatten_tree_at` | 超過はエラー |
| path 長 `max_path_bytes`（既定 32,767） | OK | `IndexEntry::new` / tree 構築・flatten | config 上限も検証 |
| Blob = 生バイト、chunking なし | OK | `Object::Blob` | |
| Index v1 のフィールドと checksum | OK | `metro-core::index` | |
| IndexEntry の path/mode/blob_id/size/mtime/ctime/file_id/flags | PARTIAL | `IndexEntry` | `file_id` は常にゼロ |
| Index checksum 不一致 → `CorruptIndex` | OK | `Index::decode` | |
| Index entry_count 最大 1,000,000 | OK | `MAX_INDEX_ENTRIES` | |
| Index path の安全性 | OK | `validate_index_path` | Windows 予約名・長さも検査 |
| Ref v1 (magic/version/head/generation/checksum) | OK | `metro-core::refs` | |
| Ref generation 単調増加 / overflow | OK | `RefStore::update` | |
| HEAD ファイルを置かない | OK | ref のみ | |
| Config v1 の全フィールド | OK | `metro-core::config` | |
| 未知 `format_version` 拒否 | OK | `RepoConfig::validate` | |
| durability は `critical` のみ | OK | `RepoConfig::validate` | |
| max_object_size 上限 4 GiB - 1 | OK | u32 の上限と一致 | |
| max_path_bytes 上限 32,767 | OK | `RepoConfig::validate` | |
| test vectors（empty/hello/tree/commit） | OK | `metro-format` 15 tests | |
| 不正入力の拒否（magic/version/type/length/UTF-8/trailing） | OK | `metro-format` tests | |

---

## 2. STORAGE.md

| 項目 | 状態 | 実装 / テスト | 備考 |
|---|---|---|---|
| リポジトリ配置 | OK | `Repository::init` | `.metro/tmp/` も作成 |
| object の atomic write（temp → fsync → rename → dir fsync） | OK | `ObjectStore::write_temp` | |
| ref / index の atomic write | OK | `atomic_write` | temp は宛先と同ディレクトリ |
| Windows の atomic replace | PARTIAL | `std::fs::rename` | `ReplaceFileW` のメタデータ保持は未使用 |
| Windows の directory fsync | PARTIAL | best-effort（no-op） | 仕様どおり |
| critical: object fsync → ref 更新 | OK | `Repository::commit` | |
| critical: 参照先 object の存在と型を再検証（内容 hash は fsck） | PARTIAL | `verify_new_commit` | 全 object read を廃止（D15）。hash は fsck が全件検査 |
| index.next を書く → ref CAS → index apply | OK | `Repository::commit` | fault test 8 境界 |
| reset --soft / --mixed | OK | `Repository::reset_soft` / `reset_mixed` | |
| index 破損 → `fsck --rebuild-index` | OK | `Repository::rebuild_index_from_head` | |
| single writer / multiple reader | OK | `WriterLock` | reader は lock なし |
| pack の atomic publish（pack → fsync → rename → dir fsync → index → …） | OK | `metro_storage::pack::write_pack` | 再検証まで含む。孤立 pack は無視 |
| pack の読み込み（loose 優先 → pack index → `pread`） | OK | `PackSet` / `ObjectStore::read` | 壊れた pack は warning で飛ばす |
| pack index による存在 / 型の確認 | OK | `ObjectStore::exists` / `object_type` | I/O なし |
| `gc --pack`（loose は残す、増分・冪等） | OK | `Repository::pack_all` | 削除は `--prune-packed` |
| `gc --prune-packed`（検証済みの loose 重複のみ削除） | OK | `Repository::prune_packed` | hash 一致を確認、冪等・再実行可 |
| pack-set shared / exclusive lock | OK | `pack::PackLock` | reader は `PackSet` が shared を保持 |
| checkout の書き込み順（files → dir fsync → index） | OK | `Repository::checkout_entries` | worktree は派生ビュー（D16） |
| checkout は per-file fsync をしない | OK | `write_worktree_file` + counters | `file_fsync == 1`（index のみ）を gate で検査 |
| checkout の dir fsync はディレクトリ単位 | OK | `WORKTREE_DIR_FSYNC` | 同ディレクトリの複数ファイルで 1 回 |
| checkout は worker 数によらず同一結果 | OK | `checkout_worktree_is_identical_for_any_worker_count` | 1/2/4/8/16 |
| checkout 失敗時に index を更新しない | OK | `checkout_write_failure_leaves_the_index_unchanged` | fault feature |
| checkout 中断後の再実行 | OK | `crash_during_checkout_keeps_the_old_index_and_can_be_retried` | process_crash |
| fsck の pack 検証（checksum / index / offset） | OK | `fsck::add_pack_problems` | 破損 pack は error、孤立は warning |
| fsck の loose / pack 重複 warning | OK | `fsck::add_pack_problems` | `gc --prune-packed` を促す |
| persistent lock / stale lock を消さない | OK | `locks/write.lock` | |
| lock timeout 既定 5 秒 | OK | CLI `--lock-timeout` 既定 5 | core 単体の既定は即時 |
| `unlock` を提供しない | OK | なし | |
| 書き込み開始時に recovery | OK | `recover_locked` | ref head の existence/type も検証 |
| untracked file を削除しない | OK | `checkout_entries` / test | |
| `add -A` は tracked の削除のみ | OK | `add_all_tracked` / test | |
| checkout は tracked file の削除だけ | OK | `checkout_entries` | dirty 削除も拒否 |
| dirty tracked file の上書き拒否 | OK | `DirtyWorktree` / test | |
| `--force` を提供しない | OK | なし | |
| untracked 同名 file の上書き拒否 | OK | `UntrackedConflict` | 同一内容なら許可 |
| symlink 親子衝突の拒否 | OK | tree 構造上不可能 + symlink 拒否 | |
| Windows reparse point / junction 拒否 | OK | `worktree::is_reparse_point` | stage / checkout / diff で拒否 |
| Windows symlink のテキスト代替 | N/A | v0.1 は symlink 自体を拒否 | 仕様の `symlinks` 設定は未実装 |
| path の `.` `..` 絶対パス `.metro` 拒否 | OK | `normalize_relative` / `validate_index_path` | |
| drive letter / UNC / Windows 予約名 / 末尾ドット・空白の拒否 | OK | `validate_component` / `normalize_relative` | |
| 大小文字衝突の検出 | OK | `Index::new`（Windows） | 書込時に拒否 |
| path 長 `max_path_bytes` | OK | `IndexEntry::new` / tree | |
| fsck の検査項目 | OK | `Repository::fsck` | audit 末尾も追加 |
| fsck は自動修復しない | OK | 読み取り専用 | |
| `--rebuild-index` / `--prune-temp` は明示操作 | OK | CLI | |
| GC を実装しない | OK | 到達不能は report のみ | |
| OneDrive 配下の警告 | PARTIAL | `warn_if_onedrive` | `init` 時のみ。強制ブロックはしない |
| バックアップは `.metro` + working tree | OK | ドキュメントのみ | |

---

## 3. TRANSACTIONS.md

| 項目 | 状態 | 実装 / テスト | 備考 |
|---|---|---|---|
| init の commit point = config atomic write | OK | `Repository::init` | |
| add の commit point = index atomic write | OK | `add_paths` / `stage_file` | |
| commit の commit point = ref atomic replace | OK | `RefStore::update` | |
| reset の commit point = ref atomic replace | OK | `Repository::reset` | |
| checkout は ref を変えない | OK | `checkout_entries` | |
| fsck は読み取り専用 | OK | `fsck::run` | |
| commit 手順 1-3（tree / object / fsync） | OK | `commit` | |
| commit 手順 4（参照 object の存在と型の検証） | PARTIAL | `verify_new_commit` | 内容 hash は fsck（D15） |
| commit 手順 5-6（index.next / fsync） | OK | `Index::write` | |
| commit 手順 7-9（ref temp / replace / dir fsync） | OK | `atomic_write` | |
| commit 手順 10-11（index apply / dir fsync） | OK | `atomic_replace` | |
| commit 手順 12（audit） | OK | `audit::record`（best-effort） | |
| crash matrix | OK | `tests/fault_injection.rs` + `process_crash.rs` | in-process と実プロセス |
| index.next の一致判定（head + generation） | OK | `recovery::decide` / tests | |
| 不一致 index.next の破棄 | OK | `recover_locked` / tests | |
| index 欠落時の再構築 | OK | `rebuild_index` / test | |
| add 手順（index.next → index） | PARTIAL | 直接 index を atomic write | 仕様は index.next 経由。単一 writer では等価 |
| reset --soft の index entries 保持 | OK | `reset(..., false)` / test | |
| reset --mixed の index 再構築 | OK | `reset(..., true)` / test | |
| checkout の部分失敗 | OK | 部分的に残る | ref 不変 |
| init の順序（config 最後） | OK | `Repository::init` | |
| `.metro/tmp` を使う | DEVIATION | 同ディレクトリ temp | 同一ボリューム rename のため機能的には同等 |
| v0.2 以降の journal / rollback | N/A | なし | |

---

## 4. RECOVERY.md

| 項目 | 状態 | 実装 / テスト | 備考 |
|---|---|---|---|
| 起動時 recovery の順序 | PARTIAL | index.next → ref → index | temp 検出は起動時に行わない |
| index.next の適用 / 破棄 | OK | `recovery::decide` | |
| temp file を自動削除しない | OK | `prune_temp_files` のみ | |
| ref の magic/version/checksum/generation | OK | `RefStore::read` | |
| ref head の存在と type=commit の検証 | OK | `recover_locked` | |
| generation 減少の検出 | N/A | 履歴を持たない | |
| index の magic/version/checksum/entries | OK | `Index::decode` | |
| index の blob 欠落を report | OK | fsck | |
| index 破損時に自動修復しない | OK | `read_index` はエラー | |
| index.head / generation 不一致を拒否しない | OK | 診断用 | |
| fsck の 12 項目 | OK | `fsck::run` | |
| fsck 終了コード 0/3/4 | OK | CLI | |
| crash matrix | OK | state test + fault test + process crash | 電源断は未 |
| 手動修復コマンド | OK | `--rebuild-index` / `--prune-temp` | |
| audit は plain append | OK | `audit::record` | |
| audit 末尾の不完全を warning | OK | `has_incomplete_tail` | |
| hash chain は v0.2 | N/A | なし | |

---

## 5. COMMANDS.md

| 項目 | 状態 | 実装 / テスト | 備考 |
|---|---|---|---|
| `init [dir]` | OK | CLI | |
| `add <path>...` / ディレクトリ再帰 | OK | `add_paths` | |
| `add -A` | OK | `add_all_tracked` | |
| `commit -m` / 空 index 拒否 | OK | `Repository::commit` | |
| `status` / `--short` / `--json` | OK | CLI / test | |
| `log` / `-n` / `--oneline` / `--json` | OK | CLI | topo order は線形 |
| `diff` / `--staged` / 1 rev / 2 rev / `-- <path>` | OK | CLI / core `diff` | rename detection なし（仕様どおり） |
| `show`（commit/tree/blob） | OK | CLI | |
| `checkout <rev>` | OK | `checkout_entries` | |
| `reset --soft` / `--mixed` | OK | CLI / core | |
| `fsck` / `--rebuild-index` / `--prune-temp` | OK | CLI / core | |
| `--repo` / `--json` / `--quiet` / `--no-color` / `--lock-timeout` / `-v` | OK | `--no-color` と `-v` は no-op | |
| repo 解決（`--repo` → 親方向） | OK | `discover_root` | |
| revision grammar（HEAD/@/full/short 8+） | OK | `resolve_revision` / test | tag は v0.2 |
| 省略 ID の一意性 | OK | `AmbiguousRevision` | |
| 終了コード 0/1/2/3/4 | OK | CLI | |
| JSON エラー形式 | OK | `--json` 時に stderr へ code/message/retryable | |
| status / log / show / fsck の JSON schema | PARTIAL | 実装済み、`show` は tree/blob も返す | |
| untracked を暗黙削除しない | OK | checkout / test | |
| `.git` / `.metro` を entry にしない | OK | `is_ignored_name`、`add --force` テスト | |
| `.gitignore` / `.metroignore` を適用 | OK | `ignore.rs`、add / status テスト | |
| symlink で `add .` が失敗しない | OK | Unix テスト（警告付き skip） | |
| Windows case-only rename | OK | Windows テスト（add -A / 明示 add） | |
| `reset --hard` を提供しない | OK | usage error | |

---

## 6. ARCHITECTURE.md

| 項目 | 状態 | 実装 | 備考 |
|---|---|---|---|
| `metro-domain` は std のみ | OK | `std::cmp` / `fmt` のみ | |
| domain に fs/time/OS path なし | OK | なし | |
| `metro-format` は fs を触らない | OK | なし | |
| `metro-storage` は CLI を知らない | OK | なし | |
| `metro-cli` は直接 filesystem を触らない | OK | worktree 読み取りは core 経由 | `Repository::worktree_bytes` |
| `metro-test-support` を production に入れない | OK | dev-dependency のみ | `cargo tree` 確認済み |
| fault feature は production で無効 | OK | default off | |

---

## 7. FILESYSTEM.md / SECURITY.md / RELIABILITY.md

| 項目 | 状態 | 備考 |
|---|---|---|
| file fsync / dir fsync | OK / PARTIAL | Windows dir は no-op |
| atomic replace | PARTIAL | `std::fs::rename` |
| file identity 24 bytes | PARTIAL | 常にゼロ |
| case sensitivity 衝突検出 | OK | Windows の index 書込時 |
| symlink | OK | v0.1 は拒否 |
| junction / reparse | OK | 拒否 |
| long path `\\?\` | MISSING | 未対応 |
| OneDrive | PARTIAL | init で警告のみ |
| path traversal | OK | drive/UNC/予約名も拒否 |
| untracked 保護 | OK | |
| tracked の local 変更保護 | OK | 上書き・削除とも |
| object 長・件数上限 | OK | |
| TOCTOU | N/A | 脅威モデル外 |
| fsck / 状態 crash test / fault injection | OK | |
| 実プロセス kill | OK | `tests/process_crash.rs` |
| 電源断 | OK | QEMU + Ubuntu 24.04（`cache=unsafe`）でランダム 50 + 境界別 50 サイクル。全 100 サイクルで `fsck` 0、untracked sentinel 消失 0。`docs/VM-POWERLOSS.md` |
| Linux / ARM64 実機 | PARTIAL | WSL2 Ubuntu x86_64 は全テスト通過。ARM64 は RPi4 で native release build + addon smoke が green（2026-11-19、D27）。通常 CI は x86_64 のみ |
| 10 万ファイル性能 | PARTIAL | 100k cold（3 回中央値）: add 55.9 s（16w）/ 107.7 s（4w）、commit 0.73 s（pack 後）/ 2.9 s（loose）、status 1.7 s、fsck 1.56 s（pack 後）/ 15.5 s（loose）、`gc --pack` 3.30 s、`gc --prune-packed` 1.12 s。`docs/bench/2026-11-09-parallel-add.md` / `2026-11-11-prune-packed.md` / `2026-11-11-pack-build.md` |
| malicious repo fuzz | PARTIAL | `metro-fuzz` で object / index / ref の decode を 1M 回（CI も 1M）。repo 全体（fsck / checkout / add の悪性入力）は v0.2 |

---

## 8. 実プロセスクラッシュ検証

`crates/metro-core/tests/process_crash.rs`（`--features fault`）:

- 親テストが repo を作り、child を再実行する。
- child は `install_abort` で指定境界に到達した瞬間に `process::exit(134)` する（unwind なし、Drop なし、追加書き込みなし）。
- 対象:
  - commit の 8 境界（ObjectBeforeRename / ObjectAfterRename / BeforeIndexNextWrite / AfterIndexNextWrite / BeforeRefReplace / AfterRefReplace / BeforeIndexApply / AfterIndexApply）
  - add の `AtomicWriteBeforeRename`
- 検証:
  - child が非成功で終わる
  - ref の到達状態が境界と一致する（ref 前は head 0、ref 後は非 0）
  - `fsck` が errors なし
  - `recover` 後も `fsck` が errors なし
  - staged した user file が消えていない
- これは電源断ではなく「プロセスが境界で即死する」テスト。ディスクキャッシュの消失は再現しない。

---

## 9. 総括

v0.1 の主要経路（init → add → commit → status → log → diff → show → checkout → reset → fsck）は動作し、commit point と crash matrix は in-process fault injection と実プロセスクラッシュの両方で固定されている。

残る不足:

1. **電源断 / ディスクキャッシュ消失**: QEMU + Ubuntu 24.04 でランダム 50 + 境界別 50 サイクルを完了（全 `fsck` 0）。`cache=unsafe` は近似であり、ハードウェア電源断そのものではない。
2. **Linux**: WSL2 Ubuntu x86_64（ext4）は全テスト通過。ARM64 は RPi4 で native build + addon smoke を確認済み（D27）。通常 CI は x86_64 のみ。
3. **性能**: 10k files は D4 達成（status 0.95 s / commit 0.67 s on Windows、0.15 s / 0.53 s on WSL）。100k と初回 `add .` の改善は未対応。
4. **Windows の細部**: long path (`\\?\`)、`ReplaceFileW` のメタデータ、directory fsync の保証。
5. **file_id / stat cache**: 常にゼロで、racy 判定なし。
6. **TZ offset**: 常に 0（UTC 表示）。
7. **malicious repo fuzz**: object / index / ref の decode は 1M 回実施（`metro-fuzz`）。repo 全体の fuzz は未実施。

外部レビューの結果は次節に追記する。

---

## 10. 外部レビュー（2026-11-03）と対応

外部レビュアー（read-only サブエージェント）による指摘と、その後の対応。

### 10.1 Blocker / High

| ID | 指摘 | 対応 |
|---|---|---|
| B1 | checkout / add が中間 symlink を辿り、repo 外へ書き込み・削除できる | **修正**: `worktree::safe_worktree_path` で全 prefix を lstat し、symlink / reparse を拒否。checkout / add / status / diff に適用。Unix の symlink escape テスト追加 |
| B2 | checkout が index 検証より先に worktree を変更する | **修正**: `Index::new` と削除対象の dirty 検査を全 mutation の前に実施。Windows の case collision テストで「失敗時に何も書き換えない」ことを確認 |
| H1 | file ↔ directory 遷移ができない | **修正**: 削除 → prune → 書込の順に変更し、両方向の遷移テストを追加 |
| H2 | commit が全履歴を再検証して O(history) | **修正**: `verify_new_commit` は新 commit + 新 tree のみ検証。親は `read_commit` で存在/type を確認 |
| H3 | 大きいファイルを読む前に上限検査していない | **部分修正**: `metadata.len()` を `fs::read` 前に検査。status は `hash_blob_stream` でストリームハッシュ。stage は上限内のみ全読み |
| H4 | diff が全行・全 blob をメモリに載せる | **部分修正**: 行数と総バイトを収集前に検査（16 MiB / 4M cells）。worktree は 64 MiB 上限。side_map は依然として side 全体を保持 |
| H5 | `Index::upsert` 経由で case collision を書ける | **修正**: `Index::encode` でも検査。Windows の add テスト追加 |
| H6 | fsck が ref→blob や型不一致を healthy と判定する | **修正**: ref→commit、commit→tree/parents、tree entry kind↔type、深さ/path 長を検証。ref→blob テスト追加 |
| H7 | 壊れた index.next が全 write を永久に塞ぐ | **修正**: recovery が `CorruptIndex` の index.next を削除して続行。fsck は error として報告。`metro recover` を追加 |

### 10.2 Medium / Low（対応したもの）

| ID | 対応 |
|---|---|
| M1 | status が blob_id と mode の両方を比較。chmod テスト追加 |
| M2 | status は ref を 1 回だけ読み、その head で tree を展開 |
| M3 | `--rebuild-index` が index.next を削除。テスト追加 |
| M5 | zstd を stream decoder に変更し、展開長と frame 終端を検査 |
| M6 | temp file を `.metro` 配下全体から再帰的に検出・削除（`*.tmp` のみ） |
| M9 | argv を `args_os` で取得し、非 UTF-8 argv は panic せず `UnsupportedPathEncoding`（exit 1）で拒否。CLI テスト追加 |
| M11 | CLI が argv を cwd 基準で解決し、repo root 相対に変換。subdir からの add テスト追加 |
| M12 | 空 tree の commit を許可（unborn のみ拒否）。仕様も更新 |
| L1 | init は lock 取得後に config の存在を再検査 |
| L2 | `--lock-timeout` は finite かつ 0..=3600 のみ許可 |
| L3 | `--prune-temp` は `*.tmp` のみ削除 |
| L5 | committer 表示、UnsupportedFormat → exit 4、init/add/checkout/reset の `--json` を実装 |
| L4 | timestamp 範囲（0..=`i64::MAX`）、string の NUL、index の未ソート/重複、`flags != 0` を拒否。テスト追加 |
| M7 | `max_path_bytes` を config から index / tree / fsck / checkout に貫通（1〜32,767）。テスト追加 |

### 10.3 未対応（意図的または v0.2）

| ID | 内容 | 理由 |
|---|---|---|
| M4 | staged 変更がある checkout で index が置き換わる | `COMMANDS.md` の checkout 仕様（index を target に更新し、差を staged として見せる）を維持 |
| M10 | Windows 予約名を全 OS で拒否 | 可搬性のための意図的 policy。Unix の合法名は拒否される |
| M13 | `--all-features` で fault hook が production に入る | v0.1.x は `scripts/check-no-fault.*` を CI で実行して release 混入を検出（D5）。crate 分離は v0.2 |

### 10.4 レビュー後の検証

- `cargo test --workspace --locked`: 171 tests
- `cargo test -p metro-core --features fault --locked`: 112 tests（in-process 8 境界 + 実プロセス 8 境界 + add + 状態/型検査）
- `cargo run --release -p metro-fuzz -- 1000000`: OK（object / index / ref decode、panic / OOM なし）
- `cargo clippy --workspace --all-targets -- -D warnings`: OK
- 追加テスト: symlink escape（Unix）、case collision の非破壊 checkout（Windows）、file↔dir 遷移、ref→blob の fsck 検出、壊れた index.next の回復、rebuild 後の index.next 削除、mode-only 変更、空 tree commit、cwd 相対 add、lock-timeout の拒否、非 UTF-8 argv、長い commit 親チェーンの fsck、負の timestamp / NUL / 未ソート index / flags、巨大 entry_count の事前拒否、prefix 衝突の解消、ref 欠落の検出、壊れた index の recover、chunking の roundtrip / gc、JSON 出力。

### 10.5 D1 電源断試験で発見した不具合

| ID | 内容 | 対応 |
|---|---|---|
| F1 | `fsck` が commit の親チェーンを再帰で辿り、約 11,000 commits で stack overflow（exit 134） | `walk_commit` を明示スタックの反復 DFS に変更。2,000 commits / 256 KB stack の回帰テストを追加 |

---

## 11. 外部再レビュー（2026-11-07）

read-only の外部レビュアー（サブエージェント）が契約文書と全 crate を読み、使い捨て repo で CLI を検証した。

- 結論: **Blocker 0 / High 0**。v0.1.x の exit gate を満たす。
- レビュー時の検証: workspace 118 tests、fault 74 tests、clippy、fmt、fuzz 300k。
- 指摘は 14 件（Medium 2 / Low 12）。

| # | 重大度 | 指摘 | 対応 |
|---|---|---|---|
| 1 | Medium | `add` が prefix 衝突（`node` と `node/x`）の index を作り、以後の commit が失敗する | `Index::upsert` が祖先/子孫 entry を除去。`Index::new` / decode は prefix 衝突を `CorruptIndex` で拒否。テスト追加 |
| 2 | Medium | `init` が unborn ref を書かず、ref 欠落を「unborn」と区別できない | `init` で ref を書く。`ref_state` は欠落を `CorruptRef`、`fsck` も error。テスト追加 |
| 3 | Low | checkout が untracked 空 dir を preflight で見ず、blob 検証前に削除する | 未対応（v0.2 で preflight 強化） |
| 4 | Low | read 前にファイル全体を確保する | object / ref / index に metadata 長の事前検査を追加 |
| 5 | Low | fuzz が checksum で弾かれ、index / ref の field parser を試せない | 変異後に checksum を再計算した入力も decode |
| 6 | Low | fsck が index head / generation の不一致を警告しない | warning を追加 |
| 7 | Low | fsck が index entry の blob 型を検査しない | `Object::Blob` を要求 |
| 8 | Low | `recover` が壊れた index を再構築できない | `CorruptIndex` を rebuild に回す。テスト追加 |
| 9 | Low | `encode` / `upsert` が 1M 上限と `flags` を検査しない | `encode` で拒否。テスト追加 |
| 10 | Low | fsck の `visited` 共有で path 長 / depth を取りこぼす | 未対応（craft 限定。v0.2） |
| 11 | Low | index 欠落時に `status` が黙って「全削除」を出す | 未対応（fsck は警告。v0.2 で status 警告） |
| 12 | Low | `.metro*` が untracked にも表示されない | 仕様どおり（意図的）。文書化のみ |
| 13 | Low | CLI 契約の細部（fsck JSON の `path`、`--staged` + rev、exit 4 の説明、`--quiet`、init の lock-timeout） | exit 4 の説明を `COMMANDS.md` で修正。他は v0.2 |
| 14 | Low | `TRANSACTIONS` の reset 順序が実装と逆 | 文書を実装（index.next → ref → apply）に修正 |

残る Low（#3, #10, #11, #13 の一部）は v0.2 の preflight / 診断強化で扱う。
