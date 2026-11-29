# metro GC / 到達可能性仕様（v1.0）

- 状態: **D19 で承認済み（2026-11-15、条件付き）**。条件は本文に反映済み
- 対象: D14-G7（到達可能性判定）/ D14-G8（到達不能 object の削除）
- 関連: `PACK.md` §8（GC）/ `DECISIONS.md` D9・D19 / `ROADMAP.md` D14-G / `BUGS.md` BUG-0012

---

## 1. 目的

`gc` を「loose object の掃除」から「**到達不能 object を loose / pack の両方から削除する**」操作に
引き上げる。あわせて、**「何を保持すべきか」の判断を fsck と gc の共通基盤に集約する**。
削除アルゴリズムそのものより、この集約を G7 の主目的とする。

現状の分離:

| 操作 | 現在の意味 |
|---|---|
| `gc` / `gc --dry-run` | 到達不能 object を**報告**する（既定は削除しない）。`gc --prune-now` で削除（既定 14 日の grace、`--force` で age 無視） |
| `gc --pack` | loose → pack。loose は残す |
| `gc --prune-packed` | pack に正常に格納済みの loose 重複を削除。到達性は見ない |
| `gc --compact` | 重複 pack を 1 つに統合。到達性は見ない。既定で入力の版を引き継ぐ（v2 入力は v2 + delta で再書き込み） |

- `gc --compact --delta` は v1 入力でも v2 を書き、`--no-delta` は v2 入力でも v1 を書く。`gc --pack` の既定は v1（`--delta` で v2）。到達不能 object の掃除で pack を作り直すときも入力の版を引き継ぐ。

`gc` と `gc --prune-packed` の分離は維持する（前者は到達性、後者は重複除去）。

## 2. 用語

- **root**: 到達可能性の起点になる object id。
- **reachable**: root から commit / tree / blob / chunklist を辿って到達できる object の集合。
- **unreachable**: ストアに存在するが reachable でない object。
- **loose**: `.metro/objects/<2桁>/<残り>` のファイル。
- **packed**: `.metro/packs/pack-<id>.idx` に載っている object。
- **index.next**: 次の index の完全な内容。`add` / `checkout` が書き、ref 確定後に index へ
  atomic replace される。**一時ファイルではなく、復旧のための第 2 の index 版**。

## 3. root 集合（G7 の中心）

root は次のすべて。**1 つでも欠けるとデータ消失につながる**ため、追加時はこの表を更新する。

| # | 源 | 場所 | 現在 | 決定 |
|---|---|---|---|---|
| 1 | 全 line の ref | `.metro/lines/<id>/ref`（central は `.metro/refs` 相当） | 取得済み | 維持 |
| 2 | 全 line の index の blob | `.metro/lines/<id>/index` | 取得済み（BUG-0003） | 維持 |
| 3 | 全 line の `index.next` | `.metro/lines/<id>/index.next` | **未取得** | **root に含める**（§3.2） |
| 4 | tag | `.metro/refs/tags/*` | 取得済み | 維持 |
| 5 | tombstone（end 済み line の head） | `.metro/lines/tombstones.toml` | 取得済み | 維持 |
| 6 | branchline | 別 worktree。object は central と共有。line ref は 1 に含まれる | 取得済み（1 経由） | 維持 |
| 7 | sideline 本体 | `<path>/.metro_sideline/objects`（別ストア） | 対象外 | **対象外を明記**（§3.3） |
| 8 | sideline の中央バックアップ | `.metro/sidelines/<id>/objects` | 対象外（`objects/` の外） | 対象外。`gc --sidelines` は sideline 自身の store を掃除する |
| 9 | audit ログ | `.metro/audit` | 対象外 | root にしない（履歴であり復元に不要） |

### 3.1 root 集合の単一実装

現在は `Repository::gc_roots`（gc 用）と `fsck::fsck_all_lines` 内の走査（fsck 用）が**別実装**で、
fsck 側は index の blob を見ていない。このため `add` 直後の `fsck --all-lines` は staged blob を
`unreachable` と誤報告する（実測: `0 error(s), 0 warning(s), 1 unreachable object(s)`、同じ repo で
`gc --dry-run` は `unreachable 0`。BUG-0012）。

**決定**: 到達可能性を次の共通基盤に集約し、fsck / gc / dry-run は同じ結果だけを使う。

```text
Reachability
├── collect_roots()
│   ├── line refs
│   ├── indexes
│   ├── index.next（解析できるものだけ。破損は error）
│   ├── tags
│   └── tombstones
├── walk_objects()
│   ├── commit → tree + parents（反復）
│   ├── tree → entries（Mount は辿らない）
│   ├── blob → leaf
│   └── chunklist → chunks
└── ReachabilityResult
    ├── reachable: BTreeSet<ObjectId>
    ├── unreachable: 全 object − reachable（loose / packed に分類）
    ├── roots: Vec<ObjectId>（監査・診断用）
    └── errors: Vec<ReachabilityError>（破損 root など）
```

- `fsck`: 参照整合性・破損・unreachable を**報告**する（削除しない）。
- `gc --dry-run`: 削除候補を**報告**する。
- `gc`: 削除候補を**処理**する。`ReachabilityResult.errors` が空でない場合は中断する。
- root の種類を増やしても、保持判断が 2 か所に分岐しない構造にする。

### 3.2 `index.next` の扱い

`index.next` は「次の index の完全な内容」であり、`index` と同格の保持根拠として扱う。

| 状態 | 扱い |
|---|---|
| 存在しない | 無視する |
| 解析・検証できる | その blob を root に含める（通常 index と統合する） |
| 破損・解析不能 | **GC を中断する**。何も削除しない |

- 無視して続行すると、復旧に必要な object を削除する恐れがあるため、破損は必ず中断する。
- `index.next` は「次版」なので、`index` より古いとは限らない。両方を root に含めて和集合を取る
  （どちらが新しいかを判定する必要はない）。
- `fsck` 側も同じ扱いにし、`index.next` の blob を unreachable と言わない。

### 3.3 ストア境界（sideline）

- sideline は `<path>/.metro_sideline/` の**独立ストア**を持ち、object を必要に応じてコピーして保持する。
  **sideline → central ストアへの object 参照はない**（central の object を指さない）。
- central は tree の Mount entry に sideline の head を記録するが、その head は central の `objects/` に
  存在しない。したがって central GC の削除対象にもならない。
- 以上から、**central GC は sideline が利用する object を削除し得ない**。sideline のデータは
  central GC の前後で変化しない。
- `.metro/sidelines/<id>/objects`（`pack_sideline` が作る中央バックアップ）は `objects/` の外なので
  central GC は触らない。掃除は `gc --sidelines` が sideline 自身の store に対して行う（中央 pack は対象外）。
- 将来、ストア間参照（sideline が central の object を指す等）を導入する場合は、
  **central GC に保護情報を渡す設計を同時に決める**。決めずに参照を追加してはならない。

## 4. 到達可能性の走査

`walk_objects` を唯一の実装とする（BUG-0003 で型分岐を導入済み）。

| object 型 | 辿る先 |
|---|---|
| Commit | tree、および全 parent（反復 DFS。再帰は使わない） |
| Tree | 各 entry の blob / tree。**Mount entry は辿らない** |
| Blob | なし |
| ChunkList | 各 chunk |

- **Mount を辿らない理由**: Mount は「別ストア（sideline）の head を指すポインタ」であり、
  central の object graph の node ではない。central のストアに該当 object は存在せず、存在検査も
  できない。外部ストアのライフサイクルは central GC の責任範囲外とする（§3.3）。
- 読み込み失敗（欠損）は走査を止めない。`gc` は事前の `fsck --all-lines` が error 0 であることを
  条件にしているため、欠損があればそもそも実行されない。
- 未知の型は辿らない（format 拡張時にここを更新する）。

## 5. 削除候補と dry-run

```text
all      = store.list_object_ids()        # loose ∪ packed
loose    = store.list_loose_object_ids()
packed   = all - loose
R        = reachable(roots)
loose_unreachable  = loose  - R
packed_unreachable = packed - R
```

- `gc --dry-run` は両方の件数と id 一覧を出す（CLI は先頭 N 件 + 残件数、`--json` は全件）。
- 既定は **報告のみ**。削除は `gc --prune-now`（既定 14 日の grace、`--force` で age 無視、D9 を更新）。

## 6. 削除手順（G8）

順序は「pack から消す → loose を消す」。**新 pack が完全に利用可能になるまで旧 pack を削除しない**。

```text
1. locks: repo-wide exclusive + 全 line lock + packs.lock exclusive
2. fsck --all-lines が error 0（warning は許容）でなければ拒否
3. ReachabilityResult を計算（§3.1）。errors があれば中断
4. loose_unreachable, packed_unreachable を求める
5. dry-run なら報告して終了
6. packed_unreachable が 1 件以上あれば repack:
   a. 既存 pack をすべて end-to-end 検証（1 つでも壊れていれば中断）
   b. 新しい pack に「packed ∩ R」を書く（複数 pack の重複は id で dedupe）
   c. 新 pack の全 object を検証（書き込み時 hash + publish 時 checksum）
   d. pack と index の整合性を検証（件数・offset・checksum）
   e. publish を完了（pack → index の順に rename、両ファイルと packs/ を fsync）
   f. publish 済み pack が読めることを確認（index 経由で全 object を読む）
   g. 旧 pack を retire（exclusive lock 保持中に削除、packs/ を fsync）
7. loose_unreachable を unlink（`NotFound` は無視、busy は残す）
8. 影響ディレクトリを fsync、audit に `gc` を記録
```

- 6c〜6f は「新 pack が完全に利用可能になるまで」の条件。1 つでも欠ければ 6g に進まない。
- `METRO_PACK_WORKERS` は repack でも使う（既存 builder を流用）。
- 1 つの pack だけを部分的に書き換えることはしない（pack は不変・publish 単位）。
- `gc` が repack を行うのは **packed_unreachable > 0 のときだけ**。到達不能が loose にしか無い場合、
  既存 pack には触らない（不要な全書き換えを避ける）。

### 6.1 安全条件（削除してよい条件）

1. 事前 `fsck --all-lines` が error 0、`ReachabilityResult.errors` が空。
2. root 集合が §3 の全項目を満たす（実装は単一関数）。
3. repack では、旧 pack 退役前に §6 の 6c〜6f を完了している。
4. 破損 pack がある場合は repack を中断し、何も削除しない。
5. loose 削除は到達性が根拠であり、pack 側のコピー有無を問わない（unreachable の定義そのもの）。
6. Windows で unlink が busy の object は残し、`busy` として報告する（既存と同じ）。

### 6.2 到達可能 packed が 0 件の場合

- 到達可能な packed object が存在しない場合、**新規 pack は生成しない**。
- 既存 pack はすべて退役対象とする（`packs/` が空になるのは正常）。
- ただし **到達可能な loose object は通常の loose object として保持する**（削除しない）。

例: 到達可能 packed 0 / 到達可能 loose 100 / 到達不能が大量、のとき、
全 pack を退役させたうえで loose の 100 個は残し、到達不能だけを削除する。
「pack を全退役させる」ことと「loose を消す」ことを混同しない。

## 7. 中断・再実行

| 中断位置 | 状態 | 再実行 |
|---|---|---|
| 6b の前後 | 旧 pack は無傷、新 pack は未 publish | 何も失われない。やり直す |
| 6c〜6f の途中 | 旧 pack は無傷。新 pack は未 publish または不完全 | publish 前に落ちた pack は孤立として無視される。やり直す |
| 6g の前後 | 新 pack と旧 pack が併存 | 読み込みは id で dedupe。再実行で retire が完了する（G6 と同じ） |
| 6g と 7 の間 | loose の重複が残る | 再実行で削除される |
| 7 の途中 | 一部だけ削除 | 冪等（`NotFound` 無視） |

- どの時点で落ちても `fsck --all-lines` は error 0 を維持する。
- publish 済みの新 pack は検証済みでなければ採用しない（既存の publish 検証を流用）。

## 8. 報告形式

`GcReport` を拡張する（既存フィールドは残す）。報告は監査・検証のため、状態と削除を区別する。

```json
{"gc":{"scanned":100102,"reachable":100100,
       "reachable_loose":100,   "reachable_packed":100000,
       "unreachable":["..."],
       "loose_unreachable":2,   "packed_unreachable":0,
       "removed_loose":2,       "removed_packed":0,
       "retired_packs":0,       "removed_total":2,
       "repacked_objects":0,    "dry_run":false}}
```

| フィールド | 意味 |
|---|---|
| `reachable_loose` / `reachable_packed` | 保持対象の内訳 |
| `removed_loose` / `removed_packed` | 削除した object の内訳 |
| `retired_packs` | 退役した pack 数 |
| `removed_total` | 削除した object の総数 |
| `repacked_objects` | 新 pack に書き直した object 数 |
| `unreachable` | 後方互換のため loose + packed の和集合 |

## 9. 回帰テスト計画

`v0.3-storage` spec の `gc-roots` を拡張し、次を追加する（reference 実装が満点になるまで）。

1. `gc` が packed の到達不能 object を削除する（`gc --pack` → 到達不能を作る → `gc` → pack から消える）。
2. `gc` が packed の reachable を残す（tag / tombstone / index staged の各 root）。
3. `gc --pack` 後に `gc` を実行しても staged blob が残る（BUG-0003 の pack 版）。
4. `gc --dry-run` が packed 候補を報告し、何も消さない。
5. 破損 pack があると `gc` が中断し、loose / pack とも削除しない。
6. pack 退役と loose 削除の間で SIGKILL → `fsck` 0、再実行で完了（crash 検査の追加）。
7. 到達可能 packed が 0 件のとき、空 pack を作らず全 pack を退役し、到達可能 loose は残る（§6.2）。
8. `index.next` にのみ存在する blob が root として残る。
9. `index.next` が破損しているとき、`gc` が削除処理へ進まない（§3.2）。
10. `fsck --all-lines` の `unreachable` と `gc --dry-run` の候補が一致する（BUG-0012）。
11. sideline のデータが central GC の前後で変化しない（§3.3）。

## 10. 実装順

| 段階 | 内容 | 完了条件 |
|---|---|---|
| G7-1 | Root Set Specification | §3 の全 root を定義（本稿） |
| G7-2 | 共通 Reachability 実装 | `collect_roots` / `walk_objects` / `ReachabilityResult` を fsck と gc が共用 |
| G7-3 | 回帰テスト | staged blob・`index.next`・sideline を含む全ケースで fsck と gc が一致 |
| G8-1 | `gc --dry-run` | 削除候補（loose / packed / 内訳）を正確に表示 |
| G8-2 | 新 pack 構築 | 到達可能 object のみを格納 |
| G8-3 | atomic publish / retire | 中断時にデータを失わない（§6 の 6c〜6g） |
| G8-4 | loose 削除 | 冪等性・fsync を検証 |
| G8-5 | 障害試験 | SIGKILL 後の再実行で正常復旧 |

実装状況（2026-11-15）: **G7-1〜G7-3 と G8-1〜G8-5 完了**。実装は §12。

## 12. 実装メモ（G7/G8、2026-11-15）

### 12.1 共通基盤（G7）

- `crates/metro-core/src/reachability.rs`: root 収集（`snapshot_line` / `meta_roots` /
  `analyze`）と走査（`walk` / `WalkState`）の唯一の実装。
- `crates/metro-core/src/fsck.rs`: `run` / `run_all` はこのモジュールだけから reachable 集合を得る。
  旧 `run_all` の独立した root 走査は削除した。`fsck --all-lines` は index / index.next の blob も
  root として扱う（BUG-0012 の修正）。
- `crates/metro-core/src/repository.rs`: `gc_roots` を削除し、`reachability::analyze` を使う。
  `ReachabilityResult.errors` が空でなければ削除へ進まない（fail-closed）。
- 失敗時の扱い:
  - ref が commit 以外を指す → `ref_not_commit`（旧挙動を維持）。
  - root の object が無い・壊れている → `object` / `index_missing_blob` / `index` / `index_next`。
  - `index.next` が解析不能 → `index_next` で GC 中断（§3.2）。
- ストア境界: `TreeEntryKind::Mount` は読まない・reachable に入れない（§3.3、§4）。
- 決定性: roots は入力順、reachable は `BTreeSet`、`unreachable` は `list_object_ids` の並び。
  同じ状態で 2 回実行すると `Reachability` は完全一致する（テストあり）。

### 12.2 packed の削除（G8）

- `Repository::gc` の手順は §6 のとおり。packed の到達不能があるときだけ exclusive pack lock を取り、
  既存 pack を全検証 → `PackSetSource::from_ids`（到達可能のみ）で新 pack を構築
  （`verify_entries` 有効）→ publish 済み pack から全 object を読み直して内容ハッシュ検証 →
  旧 pack  retire、の順に進む。
- 到達可能 packed が 0 件なら新 pack を書かずに全 pack を退役する（§6.2）。到達可能 loose は残す。
- 到達不能が loose にしか無い場合は pack に触らない（`packs_before = retired_packs = 0`）。
- `GcReport` は `reachable_loose` / `reachable_packed` / `loose_unreachable` / `packed_unreachable` /
  `removed_loose` / `removed_packed` / `repacked_objects` / `packs_before` / `retired_packs` を返す。
  `gc --json` も同じ内訳を出す。

### 12.3 検証

- `cargo test`: metro-core **145**（G7 の 6 件 + G8 の 4 件: packed 削除と keep-set 一致、
  dry-run 内訳、全 pack 退役、loose のみ）。
- `v0.3-storage`: **178 チェック**（`gc-packed` シナリオ、repack publish / retire の SIGKILL、
  fsck と gc の一致、破損 index.next、plain gc の SIGKILL を含む）。
- CI 4 spec strict green: **264 / 734 / 526 / 178**。
- fsck 100k 再計測（warm、G7 の header read 増加分を含む）:
  `docs/bench/2026-11-15-fsck-stats.md`。loose 4.55 s / packed 2.82 s、
  header read 200,001、full hash 100,102。cold は root 権限が必要で未実施。

## 11. 決定事項（D19、2026-11-15 承認）

| # | 論点 | 決定 |
|---|---|---|
| D19-1 | `gc` が loose と packed の両方を削除するか | **統合**（`gc` 1 回。repack は packed 候補がある時だけ）。報告は §8 の内訳付き |
| D19-2 | packed の削除方法 | **到達可能 packed のみの新 pack を作り旧 pack を退役**。§6 の 6c〜6g を条件とする |
| D19-3 | 到達可能 packed が 0 件のとき | **空 pack を作らず全 pack を退役。到達可能 loose は保持**（§6.2） |
| D19-4 | `index.next` を root に含めるか | **含める**。解析不能なら GC 中断（§3.2） |
| D19-5 | sideline を対象に含めるか | **今回の対象外**。ストア境界を §3.3 に明記。`gc --sidelines`（1.2 で実装、sideline store のみ） |

未決のまま残すもの: pack 内 delta（無関係）、`gc` の既定 worker 数（既存 `METRO_PACK_WORKERS` に従う）。

---

## 追記: 実行中 addon の保持（2026-11-25 / M-1・M-2）

`metro addon run` が読んでいる revision を `gc` が消さないようにした。

### 保持の仕組み

- `addon run` は開始時に `locks/addons.lock` を **shared** で取得し、
  セッション終了まで保持する。
  - 同じタイミングで `addons/active/<session>.toml` を書く。
  - 内容: `session` / `name` / `version` / `line` / `head` / `started_ns` / `pid`。
  - 終了時（Drop）に marker を削除する。
- `gc` は同じ lock を **exclusive** で取得する。取得できなければ
  `gc refused: an addon session is running` で停止する（fail closed）。
- lock 順序は **repo -> addons -> line**。`addon run` は addons を取ってから
  line lock を取るため、`gc` と交差しない。

### 到達可能性

- marker の `head` は `RootKind::Session` として到達可能性の root に加える。
- marker が読めない・TOML が壊れている・`head` / `line` が不正な場合は
  **gc 全体を拒否**する（推測で消さない）。

### crash したセッション

- exclusive lock を保持している間に残っている marker は、起動中のセッションが
  存在し得ないため **stale** と判定できる。
- その `head` は今回の gc の root として保持したうえで、marker を削除する
  （`addon.session.prune` を audit に記録）。次回の gc では通常どおり回収できる。
- marker を書いた直後に crash した場合も、次回の gc が 1 回だけ head を保持する。

### テスト

- `gc_is_refused_while_an_addon_session_runs`
- `gc_prunes_a_stale_session_marker_and_keeps_its_head`
- `gc_fails_closed_on_an_unreadable_session_marker`
- `addon_session` の marker lifecycle / malformed marker / prune

### 残り

- OS sandbox（M-10）と read lease の粒度（line 単位）は別途。
- `repo.gc` を addon API に出す場合は capability と監査が必要（未対応のまま）。
