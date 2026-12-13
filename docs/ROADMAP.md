# metro ロードマップ

- 版: 1.0
- 日付: 2026-11-04
- 現在地: v0.1 ローカル最小核を実装・負荷試験済み
- 関連: `VERIFICATION.md` / `STRESS-TEST-2026-11-04.md` / `SPEC.md` / `TECH.md` / `LINES.md`

---

## 0. 方針

1. **format を凍結するのは最後**。v0.2 の chunking / Mount / 署名を入れるまで v1 を freeze しない（1.0.0 で freeze 済み）。
2. **安全性 > 機能**。電源断・移植性・破損検出が通らない限り、branch / merge / remote を積まない。
3. **v0.1 の約束を壊さない**。untracked を消さない、dirty を上書きしない、ref は存在しない object を指さない。
4. 各段階に **測定可能な完了条件**を置く。機能一覧ではなく、テストと数値で判定する。

---

## 1. 現在地（v0.1）

実装済み:

- `init` / `add`（再帰・`-A`） / `commit` / `status` / `log` / `diff` / `show` / `checkout` / `reset --soft|--mixed` / `fsck` / `recover`
- 単一 line、single writer / multiple reader、critical durability、`index.next`、audit（plain append）
- fault injection（in-process 8 境界）と実プロセスクラッシュ（add/commit 12 回）
- 仕様適合マトリクスと外部レビュー Blocker/High の修正

負荷試験の結果:

- 並列 120 commit / 120 add / 720 read で破損なし
- 実 kill 12 回で `fsck` 0
- `.metro` 破壊 7 種を検出
- `status` 約 299 ms / 3,184 files、`fsck` 約 423 ms

残っている v0.1 課題:

| ID | 課題 | 優先 |
|---|---|---|
| R1 | VM 電源断は QEMU + Ubuntu 24.04 でランダム 50 + 境界別 50 を完了（fsck 0 / untracked 消失 0） | 完了 |
| R2 | WSL2 Ubuntu x86_64 の CI は実装・実行済み（ARM64 はリリース前の release gate のみ、D27） | 完了 |
| R3 | `objects/<xx>/` 新規作成時の親ディレクトリ fsync がない（M8） | 完了 |
| R4 | 非 UTF-8 argv は `args_os` + `UnsupportedPathEncoding` で拒否（M9） | 完了 |
| R5 | fault hook の production 混入 | v0.1.x は CI 検査で防止（D5）。v0.2 で crate 分離 | 完了（v0.1.x） |
| R6 | `max_path_bytes` の config 貫通（1〜32,767 を index / tree / fsck / checkout で検査） | 完了 |
| R7 | format の厳密性（timestamp 範囲、NUL、未ソート index、flags） | 完了 |
| R8 | staged 変更がある checkout は拒否。`--force` で明示上書き可（D3/D3a 決定済み） | 完了 |
| R9 | 性能: 10k files で status/commit 目標を達成（Windows 0.95s / 0.67s、WSL 0.15s / 0.53s） | 完了（10k） |
| R10 | merge / branch は未実装 | v0.2 |

---

### 2026-11-26 現在地（v0.3.0）

- v0.1.x / v0.2 / v0.3 / v1.0 の機能実装は完了。`metro 1.2.0` の配布物を
  `release/v1.2.0/` に作成した（ARM64 同梱）。v1.2 で lines（branchline/sideline）を完成させ、内部修復を行った。
- 2026-11-21 レビューの M-1〜M-27、O-1（push 側 lock）、`metro index rebase` まで対応済み。
- 2026-11-29: 実用性レビューの P0-1〜P0-5、P1-1 / P1-2 / P1-5 / P1-7 に対応。
- 2026-11-30: delta path hint、`gc --compact` の v2 保持、`index rebase` mount を 1.0.0 として公開。
- 未完了（v1.1 以降）: v0.4 daemon / addon 自動実行、`metro-sync`、backup/restore の
  自動化、pack / TOML / remote の fuzz。
  pack delta。
- 実装済み（未リリース）: unsafe 電源断後の `recover --list` / `recover --to` と
  `fsck --prune-corrupt` による明示復旧。
- 検証済み: Windows NTFS 100k と unsafe × 電源断 VM（2026-11-28）。unsafe は電源断非対応と確認。
- 詳細: `docs/V0.3-RELEASE.md`、`docs/HANDOVER.md` §12。

---

## 2. フェーズ


### v0.1.x — Hardening（次）

目的: 「大事なデータの唯一のコピー」にできる最低線を作る。

| 作業 | 完了条件 |
|---|---|
| 電源断試験 | VM（QEMU + Ubuntu 24.04、`cache=unsafe`）。**ランダム 50 + 境界別 50 を完了（fsck 0 / untracked 消失 0）** |
| R3 fanout fsync | `objects/` の親ディレクトリ fsync。**実装済み** |
| Linux CI | WSL2 Ubuntu x86_64（ext4）で全テスト + clippy。`/mnt/*` は対象外。**実装・実行済み** |
| R4 args_os | 非 UTF-8 argv を `UnsupportedPathEncoding` で拒否。**実装済み** |
| R5 feature 分離 | release バイナリに fault symbol がないことを CI で検査。**v0.1.x 実装済み（D5）**。crate 分離は v0.2 |
| R8 checkout 方針 | staged 変更は `StagedChanges` で拒否（実装済み）。`--force` は staged/dirty を上書き（実装済み） |
| R9 性能 | 10k files で status < 1 s、commit < 1 s。**Windows / WSL とも達成（`PERF-2026-11-05.md`）** |
| R10 fuzz | 1M 回の object/index/ref decode で panic / OOM なし。**`metro-fuzz` 実装済み** |
| 外部再レビュー | Blocker 0、High 0 または受容記録。**2026-11-07 実施: Blocker 0 / High 0** |

**Exit gate**: 上記がすべて通り、`VERIFICATION.md` の未対応表が「意図的」だけになる。

---

### v0.2 — Line model / branchline / sideline

目的: 「複数 line を 1 リポジトリで扱う」という metro の核を作る。

- format v2 と `metro migrate`（D6: v1 は凍結し、v2 で chunking / Mount / 署名）
- fault hook を production crate から分離（D5）

#### v0.2.0 line 基本

設計: `docs/V0.2-LINE.md`（2026-11-07）。**実装済み（2026-11-07）**。

- `tag`（軽量 tag）
- `line add/list/show/rename`（`line move` は意味未決のため v0.2.0 では提供しない）
- `change` / `end` / `close`
- tombstone（ended line の head を GC root として保持）
- line ごとの `line.toml` / index / ref
- `--line` > `METRO_LINE` > `.metro/current` > central の優先順位
- line 単位 lock（registry は repo-wide lock、lock 順序は repo-wide → line）

完了条件:

- line の作成・切替・終了が crash-safe（`change` は `current.next` → `current` の atomic replace）
- `end` した line の head が tombstone に残り、`fsck` が通る
- 2 line の並列 commit が成立し、同一 line は lock で直列化される
- v0.1 repo（line.toml / current なし）がそのまま開ける

#### v0.2.1 branchline（external checkout）

設計・実装: `docs/V0.2.1-BRANCHLINE.md`（2026-11-07）。**実装済み（`remove` は D24 で完了。orphan 検出は `fsck --orphans`）**。

- `.metro_branchline`、`checkouts/<line-id>`
- 共有 object store、worktree のみ複製
- branchline 作成時の fork sideline 複製
- branchline の `HEAD` を持たない（ref が唯一の head）

完了条件:

- branchline の checkout / commit / fsck が central と独立して動く
- branchline 削除で central の object が消えない

#### v0.2.2 sideline（nested repo + Mount）

設計: `docs/V0.2.2-SIDELINE.md`（2026-11-07）。**add / list / merge / pack / restore / fork / remove 実装済み。sparse view は view 機能（D22）で代替**。

- `.metro_sideline`、Mount tree entry（kind=3）
- fork ID `[BranchlineID]-[SidelineID]`
- 間接登録、central pack
- cross-repo の検出と拒否（v0.2 では transaction を広げない）

完了条件:

- sideline 単体の commit / fsck
- branchline 作成時の fork と ID 再割当
- Mount を含む tree の checkout が安全（symlink 親子と同様の検査）

#### v0.2.3 規模

- chunking（content-defined chunk、chunklist object）。**実装済み（2026-11-07）**
- pack / 圧縮の改善（D14 決議後）
- GC（tombstone を root、未到達 object 削除）。**`metro gc [--dry-run]` 実装済み（2026-11-07）**
- 100k files / 10 GB の bench。**cold 位相別を 2026-11-08 に再計測（`docs/bench/2026-11-08-100k.md`）。add 747 s / commit 18.2 s / status 1.77 s / fsck 17.6 s。stretch 目標は未達**
- `max_path_bytes` の config 貫通。**実装済み（2026-11-07）**

完了条件:

- 100k files で status < 200 ms、commit < 500 ms（stretch）
- GC 後に `fsck` 0、削除してはいけない object が残る
- chunking の parameter を format に固定し、再現可能

**Exit gate**: branchline / sideline / GC / chunking の e2e が通り、format v1 の変更点が文書化される。

---

### v0.2.5 — 所有権・署名（任意だが推奨）

設計: `docs/V0.2.5-SIGNING.md`（2026-11-08）。**実装済み（2026-11-15、D20）**。

- Ed25519 署名（commit v2）
- key generate/list/trust/revoke
- owners / policy（line 名でなく line ID）
- `verify`
- fsck は各 line の HEAD を検査（全履歴は `verify --all`）
- audit hash chain（次項）

完了条件:

- 署名付き commit の検証、改ざん検出
- revoke / trust の状態が commit にスナップショットされる
- policy 違反が warn / strict で再現

> 複数人・CI で使うなら v0.3 より前に必要。単独利用なら v0.3 の後でもよい。

---

### v0.3 — Collaboration

- merge（3-way、conflict marker、`merge --abort`）。**実装済み（2026-11-16、D11）**
  - テキストのみ、rename detection なし、複数 merge-base は拒否、fast-forward 対応
  - 独立 engine `crates/metro-core/src/merge.rs`、CLI `merge <rev> [--abort] [--sign]`
  - 検証: `verify/specs/v0_3_merge.py`（37 チェック）
- remote / clone / push / pull（metro 独自 wire、Git 非互換）。**実装済み（2026-11-16、D12）**
  - SSH transport（`metro serve --stdio`）と `file://`、fetch / push / pull / clone
  - push は署名必須・fast-forward のみ・ref 更新が commit point
  - 仕様: `docs/REMOTE.md`、検証: `verify/specs/v0_3_remote.py`（29 チェック）
- view / pinned。**実装済み（2026-11-16、D22）**
  - view: sparse materialization（status / checkout / reset / merge 連携、非破壊）
  - pinned: 不変の GC root（`meta_roots` に統合、欠落は fail closed）
  - 仕様: `docs/VIEW.md`、検証: `verify/specs/v0_3_view.py`（39 チェック）
- `reset --hard`（明示的な危険操作として）。**実装済み（2026-11-16、D21）**
  - HEAD / index / tracked worktree を一致、untracked は保持、merge 中は拒否
  - 検証: `verify/specs/v0_3_reset.py`（24 チェック、SIGKILL 含む）
- addon / package。**実装済み（2026-11-26。P1–P4、A1–A3、official trust、MetroAPI v2）**
- `metro-sync`。**未実装（v0.4 以降）**

完了条件:

- 2 line の merge が conflict を含めて再現可能
- push / pull で object 欠落がなく、`fsck` が通る
- merge 競合の自動テスト

#### v0.3 性能ワークストリーム

評価: `docs/PERF-ADVISORY-2026-11-08.md` / 測定方針: `docs/BENCHMARK.md` / 材料: `docs/bench/2026-11-08-D13-D14.md`。

| 優先 | 作業 | 状態 / 完了条件 |
|---|---|---|
| P0 | commit の全 object 再検証を整理（D15） | **実装済み（存在 + header 型。hash は fsck）** |
| P0 | directory fsync のバッチ化（D13 の一部） | **実装済み（file fsync は維持）** |
| P0 | bounded parallel object processing | **実装済み（`METRO_WORKERS`、静的チャンク）。100k add 55.9 s（16w）、既定 `min(2 × CPU, 16)`** |
| P0 | Transactional Bulk Durability（D13） | **不採用（2026-11-10）**。既定 `critical` を維持。別バックエンド / 耐久性モード導入時に再検討 |
| P1 | tree object の再利用 | 変更のないサブツリーを再生成しない。部分変更 commit で検証 |
| P1 | pack format / writer / reader / index | **実装済み（`docs/PACK.md` v1、2026-11-10）** |
| P1 | ObjectStore 統合（loose / pack 共存） | **実装済み。100k fsck 18.5 s → 1.85 s、commit 3.06 s → 0.72 s** |
| P1 | `gc --pack` | **実装済み（増分・冪等・loose は残す）**。削除フェーズは未実装 |
| P1 | Incremental Filesystem Scanning | directory mtime / file_id で status を短縮。OS 通知は再スキャン付き |
| P2 | pack への直接 add | 初回 add を pack として永続化（形式と recovery の検証後） |
| P2 | Stat Cache Extension / Commit Graph | file_id 実装 / 履歴大規模化時に再評価 |
| Gate | Performance Regression Gate | 2k smoke を CI。10k / 100k は計測のみ |

暫定目標（開発目標、保証値ではない）:

| 操作 | 現状（cold 100k） | 次の目標 | 中長期 |
|---|---:|---:|---:|
| 初回 add | 55.9 s（16w）/ 107.7 s（4w） | **達成（< 120 s、12 vCPU）** | pack 直接取り込み後に再評価 |
| 再 add | 12.1 s（v2） | < 3 s | |
| status | 1.66 s（cold）/ 1.03 s（warm） | < 500 ms | < 200 ms |
| commit | **0.73 s（pack 後）** / 2.9 s（loose） | **達成（< 2 s）** | < 500 ms |
| fsck | **1.56 s（pack 後）** / 15.5 s（loose） | **達成（< 5 s、< 2 s も達成）** | |
| `gc --pack` | **3.30 s（100k、16w）** | **達成（< 5 s）** | |
| `gc --prune-packed` | **1.12 s（100k）** | **達成（< 2 s）** | |
| `gc --compact` | 0.60 s（100k、2 pack） | | |
| log | < 10 ms | < 10 ms | |

> 初回 add < 10 s は撤回し、< 120 s を暫定目標とする。durability を下げて目標を達成しない。

#### D16 checkout 性能と durability

| フェーズ | 内容 | 完了条件 |
|---|---|---|
| C1 | 計測 | file write / file fsync / rename / dir fsync / object read / preflight を cold・warm で分離。**完了** |
| C2 | ディレクトリ単位の fsync バッチ化 | checkout が「全ファイル → dir fsync → index」の順で書く。**実装済み** |
| C2-F | perf gate 追加 | 2k checkout の wall・fsync 構造・untracked・fsck を CI で固定。**実装済み** |
| C3-A | 並列化前のテスト整備 | worker 数不変・write 失敗で index 不変・dir 集約・untracked 保護。**実装済み** |
| C3-B | bounded parallel write | object read + temp write + rename の並列化。**実装済み（`METRO_CHECKOUT_WORKERS`）** |
| C3-C | worker scaling | 1/2/4/8/16 の 10k / 100k 比較。**計測済み** |
| C3-D | 障害注入・耐久性再検証 | 並列化後も C2 の保証を維持。**fault 実行時は単一 worker に固定して検証** |
| C3-E1 | preflight の段階計測 | `checkout.path` / `checkout.dirty` を追加。**完了** |
| C3-E2 | 独立処理の並列化 | 親検証をディレクトリ単位化 + 対象検査を並列化。**完了** |
| C3-E3 | 結果統合と index stat cache | パス順で最初のエラー、書き込み後の stat で index を再構築。**完了** |
| C3-E4 | worker scaling | 100k w16 で preflight 1.56 s → 0.14 s。**計測済み** |
| C3-E5 | 障害注入・Windows/WSL 検証 | fault 時は単一 worker、workspace tests / process_crash / checkout_fsync。**完了** |
| C4 | 障害注入 | checkout 中断後に index が旧版、再実行で復旧。**実装済み（process_crash）** |

決定: `DECISIONS.md` D16（worktree は派生ビュー、per-file fsync なし、dir fsync は index より前）。

#### v0.3 最適化 / VRW（D30–D33、2026-11-19 決定）

機能追加を止め、write path の最適化と拡張性を先に固める。詳細は `docs/VRW.md` /
`docs/VRW-API.md` / `docs/ADDON-V2.md` / `docs/METRO-API-V2.md` / `docs/OFFICIAL-TRUST.md` /
`docs/DURABILITY-UNSAFE.md` / `docs/READ-PATH-PERF.md`。

| フェーズ | 内容 | 完了条件 |
|---|---|---|
| O0 | 現 HEAD の再ベースライン | 100k の add / commit / status / diff / fsck / gc / checkout を再測し、`docs/bench/` に記録 |
| U0 | fsync のみの unsafe プロトタイプ | storage policy で fsync を切る。100k add / commit の効果を測定 |
| V1 | `metro-vrw` crate の骨格 | **実装済み（2026-11-20）**。`Actor` / `Scope` / `Policy` / `Tx` / `Backend`、repo file / object / worktree write、line/repo lock |
| V2 | ref / index / object write を VRW へ | **V2a/V2b/V2c 実装済み（2026-11-21）**。V3 で lock 所有を VRW へ |
| V3 | lock 所有を VRW へ | **完了（2026-11-21）**。unlocked API 削除済み。`repository.rs` は W1 占有を解除 |
| V4 | 境界チェック | **完了（2026-11-21）**。`scripts/check-write-boundary.py`、baseline 94 件、`--self-test` と CI 統合。詳細は `WRITE-BOUNDARY.md` |
| V5 | `metro-storage` を read-only 化 | **完了（2026-11-21）**。write API を `metro-vrw` に移設し、storage から削除。`scripts/check-storage-readonly.py` を CI に追加。詳細は `WRITE-BOUNDARY.md` §7 |
| A1 | addon capability（api=2） | **実装済み（2026-11-21）**。grant / audit / `addon list` 表示、`repo.commit` は grant 拒否 |
| A2 | `worktree.write` / `worktree.delete` + staging + `repo.apply` | **実装済み（2026-11-21）**。dirty / untracked 拒否、rollback、path / symlink / サイズ / 300 秒 timeout / crash marker テスト |
| A3 | `repo.stage` + `repo.commit`（official-only） | **実装済み（2026-11-21）**。grant なし拒否、archive digest 保存、line pin、official key / allowlist 検証、audit。D31 再承認待ち |
| A4 | OS sandbox（D34 候補） | 必要になった時点で別決議 |
| R1 | status / diff / fsck の読み取り最適化 | **実装済み（2026-11-21）**。status 0.255 s / fsck 1.21 s（100k）。diff は 0.359 s で walk 下限のため <100 ms は未達 |

暫定目標（critical を退行させない）:

- unsafe add: critical 35.52 s から明確に短縮（Git default 22.96 s を視野）
- unsafe commit: critical 0.551 s から短縮（Git default 0.361 s を視野）
- commit 検証は維持（100k でも約 0.1 秒）。gc / pack / prune は critical 固定
- critical の 100k: 2026-11-15 の値から退行しない
- diff / fsck / status は fsync では改善しないため、R1 で別途最適化する
- D31 official native profile は A3 後に再承認する

#### D14-G 実装フェーズ

| フェーズ | 内容 | 完了条件 |
|---|---|---|
| D14-A | pack format | 仕様確定（`docs/PACK.md` v1、2026-11-10 完了） |
| D14-B | pack writer / reader | round-trip・破損検出 |
| D14-C | pack index | ID 検索・offset 検証 |
| D14-D | ObjectStore 統合 | loose / pack 共存、既存テストが通る |
| D14-E | `gc --pack` | atomic publish・再実行安全性 | **実装済み（増分・冪等、loose は残す）** |
| D14-F | fsck 統合 | pack 内 object の完全検証 | **実装済み（`add_pack_problems`、重複 warning）** |
| D14-G | 性能計測 | 10k / 100k の commit / fsck / storage を再計測 | **完了（`docs/bench/2026-11-10-pack.md`）** |
| D14-F1 | pack maintenance lock | reader / pruner 競合テスト | **実装済み（shared / exclusive、`tests` 8 件）** |
| D14-F2 | prune candidate discovery | pack index との照合 | **実装済み** |
| D14-F3 | 削除前検証 | object hash 一致 | **実装済み（`verify_stored`）** |
| D14-F4 | loose object 削除 | 冪等・再実行可能 | **実装済み（`gc --prune-packed`）** |
| D14-F5 | directory durability | 削除後の dir sync | **実装済み** |
| D14-F6 | fsck 統合（重複検出） | loose / pack の重複・欠落検出 | **実装済み（重複 warning、pack error）** |
| D14-F7 | 性能計測 | prune 後の 10k / 100k | **完了（`docs/bench/2026-11-11-prune-packed.md`）** |
| D14-G1 | Pack Builder 共通化 | `gc --pack` が新基盤で動作 | **実装済み（`PackSource` / `write_pack_from`）** |
| D14-G2 | Parallel object read/verify | worker 別性能計測 | **実装済み（`METRO_PACK_WORKERS`、batch 読み込み）** |
| D14-G3 | Pack writer / index 最適化 | checksum・index 整合性 | **実装済み（単一 writer + streaming checksum、publish 検証を 1 回読みに）** |
| D14-G4 | Compaction 設計 | 複数 pack 統合仕様 | **完了（`PACK.md` §8.4）** |
| D14-G5 | `gc --compact` | 重複除去・atomic publish | **実装済み** |
| D14-G6 | 旧 pack retirement | reader 保護・クラッシュ復旧 | **実装済み（exclusive lock 保持中に削除、再実行で解消）** |
| D14-G7 | 到達可能性判定 | root 集合の完全性 | **完了（2026-11-15）**。共通基盤 `reachability` に集約、fsck と gc が同じ集合を使う |
| D14-G8 | Prune 統合 | 到達不能 object の安全な削除 | **完了（2026-11-15）**。新 pack の検証・publish・読み取り確認後に旧 pack を退役 |

並列削除: `gc --prune-packed` は fanout directory 単位で並列に unlink する（同じ排他ロックの内側）。

残: 到達不能 object の除外（G7/G8）、pack 内 delta。

---

### v1.0 — 安定版

- format v1 freeze（object / tree / index / ref / config / Mount / chunklist / signature）
- アップグレード・マイグレーション手順
- サポート宣言: Windows 11 NTFS + WSL2 Ubuntu x86_64（ext4）。ARM64 は release gate のみ（D27）
- 電源断（VM）・fuzz・malicious repo の継続試験
- 100k files / 10 GB の性能保証（WSL ext4 を含む）
- バックアップ / 復元手順

**Exit gate**: Windows 11 と WSL2 Ubuntu の 2 環境、VM 電源断、破損、merge、remote、移行のすべてが通り、format を変えないと宣言できる。

---

## 3. 依存関係

```text
v0.1.x hardening
   ├── power-loss (VM) / fsync
   ├── WSL2 Ubuntu x86_64 CI
   └── checkout policy
        │
        ▼
v0.2.0 line 基本
        │
        ├── v0.2.1 branchline
        │        │
        │        ▼
        │   v0.2.2 sideline / Mount
        │        │
        │        ▼
        │   v0.2.3 chunking / GC / 100k
        │
        └── v0.2.5 keys / policy / audit chain
                 │
                 ▼
            v0.3 merge / remote
                 │
                 ▼
              v1.0 format freeze
```

- **merge は line と branchline の後**。line が安定しないと merge の意味が定まらない。
- **format freeze は chunking / Mount / 署名の後**。先に freeze すると移行が地獄になる。
- **GC は tombstone の後**。tombstone がないと「削除した line の object」を消してしまう。

---

## 4. 直近 10 タスク（優先順）

1. 真の VM 電源断試験（Hyper-V 管理者権限待ち。QEMU で 50 + 50 サイクル完了）— 完了
2. `objects/` 親ディレクトリ fsync（R3）— 完了
3. WSL2 Ubuntu x86_64（ext4）の CI — 完了
4. 10k files 計測（R9）— 完了（`PERF-2026-11-05.md`）。100k は v0.2.3
5. staged checkout の方針（R8）— 完了（拒否 + `--force`）
6. `args_os` 対応（R4）— 完了
7. fault feature の crate 分離（R5、v0.2）
8. decode fuzz（R10）— 完了（`metro-fuzz`、1M 回）
9. line 基本（tag / line add/change/end）の設計確定 — 完了（`V0.2-LINE.md`）
10. branchline / sideline の最小 e2e — 完了（v0.2.1 / v0.2.2）
11. v0.3 性能ワークストリーム（D13 / D14 決議後、`PERF-ADVISORY-2026-11-08.md`）
12. v0.3.2 リリース整備 — 3 プラットフォーム同梱・ARM64 は cross-build（2026-11-28）。公開済み

---

## 5. リスク

| リスク | 影響 | 対策 |
|---|---|---|
| format を早く freeze する | 移行不能 | chunking / Mount / 署名まで freeze しない |
| branchline と line の二重モデル | 実装分裂 | v0.2.0 で line を確定してから branchline |
| Windows の FS 差異 | 破損・性能 | 電源断 + NTFS + reparse + long path を CI |
| 性能（全ハッシュ / 全 tree 検証） | 大規模で使えない | stat cache、差分検証、bench gate |
| 複数人利用 | 署名・policy 不足 | v0.2.5 を前倒しする判断 |
| merge の複雑さ | v0.3 が終わらない | 3-way のみ、rename detection は後回し |

---

## 6. 非ゴール

- Git の wire / storage / index 互換
- リアルタイム同期
- クラウドホスト型のサービス
- GUI（CLI と API のみ）
- rename detection（v1.0 まで不要）


## 7. 2026-11-28 ロードマップレビュー（追記）

### 7.1 完了状況

| フェーズ | 状態 | 根拠 |
|---|---|---|
| v0.1.x hardening | 完了 | 電源断 100 サイクル、WSL CI、外部レビュー Blocker/High 0 |
| v0.2 line / branchline / sideline / GC / chunking | 完了 | v0.2.0〜v0.2.3、100k bench |
| v0.2.5 署名 / policy / audit chain | 完了 | D20、spec 48 checks |
| v0.3 merge / remote / view / reset --hard | 完了 | merge / remote / view の spec |
| v0.3 addon / package / official trust | 完了 | A1–A3、P1–P4、`.maps` |
| v0.3 最適化 / VRW / V4 / V5 / read path | 完了 | V1–V5、R1、write boundary 99 |
| 100k durability 比較（WSL / NTFS） | 完了 | WSL 3 反復、NTFS 3 反復 interleaved |
| unsafe × 電源断 VM | 完了（危険性を確認） | 10 ラウンド、critical baseline 10/10、unsafe HEAD 0/10 |
| 壊れた HEAD の復旧 | 実装済み（未リリース） | `recover --list` / `--to` / `fsck --prune-corrupt` |
| 配布（x86_64 / ARM64） | 0.3.8 まで完了 | `v0-3-8.tar.gz`、glibc 2.17、ARM64 は cross-build + RPi4 smoke 済み |
| 公式サイト公開 | **package 配信開始（2026-11-28）** | `https://nekomakura.space/metro`、0.3.3 公開（クライアント URL も新ホスト）。addon index の 4 未決は残る |
| v1.0 format freeze | 完了（1.0.0） | `FORMAT-FREEZE.md` に版表と変更規則を固定 |

### 7.2 残タスク（優先順）

**P0: リリースを閉じる**

1. 公式サイト公開（package は 2026-11-28 に開始）
   - 残るのは addon index の未決 4 件（`api` フィールド、`_latest.maps`、版の保持、公開承認フロー）
2. **0.3.2 リリース（完了）**
   - `recover --list` / `--to` / `fsck --prune-corrupt` を含む
   - version bump、Windows / Linux x86_64 / Linux aarch64 の再ビルド、tag
   - aarch64 は Zig cross-build。2026-11-28 に RPi4 実機 smoke 済み
   - Cargo パッケージ `metro-vcs` 0.1.0 を crates.io に公開（名前確保）
   - **0.3.3（2026-11-28）**: クライアント URL を新ホストへ切替。
     Official 信頼は `nekomakura.space` の `/metro` 配下に限定。公開済み、RPi4 smoke 済み
   - **0.3.4（2026-11-29）**: 実用性 P0-1〜P0-5。公開済み
   - **0.3.5（2026-11-29）**: P1-1 / P1-2 / P1-5 / P1-7。公開済み
   - **0.3.6（2026-11-29）**: official key、addon fetch --fetch、D34（非暗号化 / 非 sandbox）。公開済み
   - **0.3.7（2026-11-29）**: pack v2 delta（opt-in）、`FORMAT-FREEZE.md` candidate。公開済み
   - **0.3.8（2026-11-29）**: `index rebase` の mount 対応。公開済み
   - **1.0.0（2026-11-30）**: format freeze 宣言。delta path hint、`gc --compact` の v2 保持、`index rebase` mount を含む。公開済み

**P1: v0.4（協調・自動化）**

3. addon daemon / 自動実行（D25。現状は `addon run` のみ）
4. `metro-sync`（op log の同期）
5. pack の delta 圧縮（M-6）: **実装済み（0.3.7、opt-in）**。`gc --pack --delta`、pack v2、zstd dictionary、chain 1。
   path hint（同 path 優先）と `gc --compact` の v2 保持は 0.3.9
6. `index rebase` の mount 対応: **実装済み（0.3.8、未リリース）**。mount head 変更 / 新 mount 配下の staged entry 拒否

**P2: v1.0 前提**

7. format freeze の宣言: **完了（1.0.0）**。`docs/FORMAT-FREEZE.md` に版表と変更規則を固定
   - `docs/FORMAT-FREEZE.md` に candidate を固定。宣言は v1.0 まで行わない
8. 100k / 10 GB の性能保証と再現手順: **完了（`docs/PERF-V1.md`）**
   - 基準値: status 0.255 s、commit 0.73 s、fsck 1.21〜1.56 s、add 55.9 s（100k、pack 後）
   - stretch の status < 200 ms は未達（walk 下限）
   - 現状: status 0.255 s、commit 0.73 s、fsck 1.56 s、add 55.9 s（100k、pack 後）
   - stretch の status < 200 ms は未達（walk 下限）
9. バックアップ / 復元手順、malicious repo、長期 fuzz / 電源断: **範囲を明記（`docs/RELIABILITY-V1.md`）**。自動化は v1.1
10. nightly bench の cron 登録（現在は手動）
11. Windows NTFS の性能基準を継続計測に組み込む

**P3: 性能の残り（機能追加を止めているわけではない）**

12. tree object の再利用、Incremental Filesystem Scanning、Stat Cache / Commit Graph、
    pack への直接 add。いずれも v1.0 の保証値に必要になった時点で再評価する。

### 7.3 クリティカルパス

- v1.0.0 / 1.0.1 は公開済み。次は v1.1 / v1.2 の変更を 1.2.0 としてリリースするのがクリティカルパス。
- **format freeze は 1.0.0 で宣言済み**。以降の形式変更は major bump + migration のみ。
  `FORMAT-FREEZE.md` は candidate であり、宣言は v1.0 まで行わない。
- v0.4 の daemon は addon session / GC root / capability が揃っているため、
  設計と実装を開始できる状態。
- v1.0 の性能保証は「critical を退行させない」が前提。unsafe は保証対象外。

### 7.4 リスクと注意

- **unsafe は電源断耐性を持たない**（2026-11-28 の VM マトリクスで確認）。
  既定 critical を維持し、unsafe はベンチ・デモ専用とする。
- 公式サイトの未決 4 件が配布を止めている。サイト無しでも 0.3.2 の
  ローカル成果物と tag は作れる。
- remote CLI は有効（`REMOTE_CLI_ENABLED = true`、CI で `v0.3-remote` を実行）。collaboration を
  対外機能として出す前に有効化と spec 実行が必要。
- `metro-sync` / delta pack / daemon は未実装であり、v1.0 の説明に含めない。
