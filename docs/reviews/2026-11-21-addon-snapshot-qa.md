# Addon / snapshot / GC の Q&A と弱点（2026-11-21）

- 対象: Metro のスナップショット保存、addon の読み取りビュー、`gc`、`repo.diff`
- 版: 1.0
- 前提: W4 A1–A3 / W5 が `metro` 本線に merge 済み（merge `3253a457`）
- 関連:
  - `docs/SPEC.md` §6（object / tree / chunk）
  - `docs/FORMAT.md` §3.5–3.7（tree / ChunkList）
  - `docs/GC.md` §3（root 集合）
  - `docs/METRO-API.md` §4.5 / §4.8
  - `docs/METRO-API-V2.md` §4.1
  - `docs/ADDON-V2.md` §5

---

## 1. Q&A

### Q1. commit ごとにツリー全体を保存するのか、パッチを保存するのか

スナップショット方式。パッチは保存しない。

- 1 commit は 1 つの root tree を指す
- 各 commit 時に index から tree を構築する
- tree / blob / chunk は content-addressed（BLAKE3）で、同じ ObjectId は
  `ObjectStore::write` が既存 object を検証して再利用する
- したがって「論理的には commit ごとの全ツリー、物理的には object 単位で共有」
- `diff` は保存パッチを読まず、tree / blob を比較してその場で生成する

### Q2. 共有はどの単位か

- tree: 変更のないサブツリーは同じ ObjectId になり再利用される
- blob: 同一内容は 1 つだけ保存される
- 大きいファイル: 1 MiB 以上を FastCDC で chunk 化
  - min 64 KiB / avg 256 KiB / max 1 MiB
  - chunk は content-addressed な blob
  - file は `ChunkList`（type=5）として chunk の ObjectId を並べる
- pack: loose object のバイト列を連結するだけで、**delta 圧縮はしない**
  （`docs/PACK.md`）

### Q3. addon は何を見るか。読み取り専用か、ref を書けるか

- addon は Metro の子プロセス。リポジトリのハンドルは渡さず、stdio の Timetable RPC のみ
- api=1: read-only
  - `repo.head/log/show/status/diff/tags/lines`
  - `worktree.read`（worktree の通常ファイルのみ。`.metro` / symlink / traversal は拒否）
- api=2: grant された capability の範囲で `repo.apply` のみ追加
  - `worktree.write` / `worktree.delete` / `repo.stage` / `repo.commit`
  - `repo.commit` は official native profile のみ
- **ref を直接書く API はない**
  - `repo.ref` / tag / `gc` / `checkout` / `merge` / net は未提供
  - ref が動くのは `repo.commit` が pin した line の head を進める場合だけ
- OS レベルでは同じユーザー権限で動く。API 権限であり sandbox ではない

### Q4. ピン留め commit の tree から読めば安定したビューになるか

- object model 上は yes。commit / tree / blob は immutable なので、
  commit ID から tree を辿れば worktree の変化に影響されない
- ただし**現在その読み取り API がない**
  - `repo.show` は commit メタデータと `tree` の ObjectId を返すだけ
  - tree entry / blob を revision 指定で読む API は v1/v2 にない
  - `worktree.read` は常に現在の worktree を読む
  - `repo.diff` は base 側だけが固定で、index / worktree 側は live
- 「line pin」は commit 先の line を固定するだけで、読み取りのスナップショット分離ではない
- 将来 `repo.blob(revision, path)`（必要なら `repo.tree(revision, path)`）を
  v2 の後方互換追加として足せば、このギャップは閉じられる

### Q5. 900 KiB で全変数が変わるファイルの「デルタギャップ」

- 900 KiB は **1 MiB の chunk 閾値未満**なので 1 個の blob
- 1 バイトでも変われば ObjectId が変わり、完全な別 blob になる
  - 旧 900 KiB + 新 900 KiB（zstd level 3 圧縮後のサイズで加算）
  - 共有 chunk / delta は 0
  - 旧 blob は参照 commit が GC 対象になるまで残る
- 1 MiB 以上でも、全バイトが変われば全 chunk のハッシュが変わり共有はほぼ 0
  - CDC が効くのは「一部変更」「挿入・削除で位置がずれたが内容が同じ領域」
- pack は delta 圧縮しないため、pack 後も実質フルサイズ
- `repo.diff` は全行変更だと旧+新で約 1.8 MiB になり、
  700 KiB 上限を超えて `RESOURCE_EXHAUSTED`。部分 diff は返らない

### Q6. `gc` は実行中 addon の pinned revision を保持するか

- **現状は保持しない**
- `gc` の root は line ref / index / index.next / tag / tombstone / pin のみ
  （`docs/GC.md` §3、`reachability::collect_roots`）
- addon session / pinned revision / active read lease は root に含まれない
- 通常の前進 commit では pinned commit は line ref の祖先なので残る
- ただし `reset --hard`、line 切替・強制変更、branchline / sideline 削除などで
  pinned commit が到達不能になると、**run 中でも削除され得る**
- addon は run 中に reader lock を保持しない。`gc` の writer lock と競合しない
  （`repo.apply` のトランザクション中だけ短時間 lock を取る）
- 現在の A3 の pin は「line の pin」であり、commit ID の pin ではない

### Q7. 700 KiB の diff 上限は固定か、呼び出し側が小さくできるか

- 固定。`addon_api.rs` の `MAX_DIFF_BYTES = 700 * 1024`
- 呼び出し側が調整できるのは `context`（0–20）と `path`（1 ファイル）だけ
- `max_bytes` / `truncated` / range / 部分 diff は v1/v2 にない
- 超過は `RESOURCE_EXHAUSTED` で全体失敗。部分 diff は返らない
- `worktree.read` は `offset` / `max_bytes` でページングできるが、`repo.diff` はできない

---

## 2. 訂正済みの理解

以前の説明から、次の 3 点を訂正する。

1. 900 KiB ファイルの commit あたりの保存コストは **900 KiB そのものではなく、
   zstd level 3 で圧縮した後のサイズ**。圧縮率次第で小さくなる。
2. chunk 閾値を下げると、閾値を跨ぐファイルは blob → ChunkList に保存形式が変わるため
   **ObjectId も変わる**。「ID は変わらない」は誤り。
3. 900 KiB の全変数ファイルは chunk 共有も delta もなく、
   `repo.diff` は 700 KiB を超えて `RESOURCE_EXHAUSTED` になり得る。
4. pinned commit の tree は immutable なので安定ビューになるが、
   それを読む API が現状はない。`repo.blob(revision, path)` が必要。

---

## 3. 見つかった弱点

| ID | 弱点 | 重大度 | 現在の挙動 | 推奨 |
|---|---|---|---|---|
| M-1 | 実行中 addon の pinned revision が GC root にない | **High** | ref から外れると run 中でも削除され得る | `.metro/addons/active/<session>.toml` に revision/line を書き、root に追加。読めない場合は GC fail-closed |
| M-2 | addon 実行中の read lease がない | **High** | `gc` は run 中の reader を検知しない | active session を `gc` が検知したら拒否、または shared read lease を取得 |
| M-3 | commit / tree 起点の読み取り API がない | Medium | `repo.show` の tree ID を辿れない。`worktree.read` は live | `repo.blob(revision, path)` を v2 追加。必要なら tree entry 用 API も |
| M-4 | `repo.diff` の 700 KiB が固定でページング不可 | Medium | 大きい diff は `RESOURCE_EXHAUSTED`、部分返却なし | `repo.diff_page` 等で `max_bytes` + `truncated` + `next_cursor` を提供。既存 `repo.diff` の意味は変えない |
| M-5 | 1 MiB 未満は chunk 化されない「閾値の崖」 | Medium | 900 KiB の局所変更でも毎回フル blob | 閾値の再評価。ただし変更は ObjectId と format に影響するため versioned migration が必要 |
| M-6 | pack が delta 圧縮しない | Medium（設計） | 類似した大きい blob がフルサイズで並ぶ | 設計判断として維持するなら docs に明記。必要なら v0.4 以降で delta pack を検討 |
| M-7 | chunk 閾値跨ぎで ObjectId が変わる | Low（仕様） | blob ↔ ChunkList で ID が変わる | 閾値変更時は migration / cache 無効化を必須にする |
| M-8 | addon の読み取りは live worktree で snapshot 分離なし | Medium（設計） | 外部変更が見える。line pin は commit 先だけ | snapshot read API を追加するか、「live + line pin」を仕様として明記 |
| M-9 | addon に汎用 ref 書き込み API がない | Low（設計） | `repo.commit` 以外は ref を書けない | セキュリティ上は意図どおり。必要になったら capability と監査を設計 |
| M-10 | addon は OS sandbox ではない | Low（設計） | 同一ユーザー権限で動く。API 境界のみ | 信頼できる addon のみ実行する運用を明記。必要なら container / namespace |
| M-11 | Object format migration が object を書き換えない | Medium | `migrate_format` は config の版だけ更新。既存 object は v1 のまま | 既存 ID は安定。将来 encoding を変える場合は旧 reader 維持か、ref / index / tag / tombstone を含む原子的な ID 移行が必要 |
| M-12 | ref は型を持たない | Low | `line_head` は任意の ObjectId を返し、commit 型は fsck / 呼び出し側が検査 | ref 形式に kind を足すか、読み取り時に commit 型を必須検査する |
| M-13 | ObjectId に repo / line の salt がない | Low（設計） | 同一内容は別 repo / line でも同じ ID | 重複排除の利点。相関性を避ける要件が出たら salt / namespace を別途設計 |
| M-14 | 低レベル API が raw ObjectId を受ける | Medium | `RefStore::update` / `write_current_head` は任意の ObjectId を書ける。型検査は呼び出し側と fsck のみ | `CommitId` / `TreeId` などの typed ID を導入し、低レベル API の引数を型付きにする |
| M-15 | commit が index の基準 head を再検証しない | **High** | `recover_locked` の後・`ref_state` 読みの前に外部 push が入ると、index は旧 head 由来のまま、親と CAS expected は新 head になる。結果、他者の変更を含まない tree を新 head の子として記録し得る（暗黙 revert） | commit 前に `index.head == ref_state.head` を検証し、不一致なら `RebaseRequired` で拒否する |
| M-16 | 並列 commit / push 競合の end-to-end テストがない | Low〜Medium | CAS 自体の unit test（`stale_generation_conflicts`）はあるが、2 プロセス同時 commit、push と commit の競合、M-15 の再現を検証するテストはない | threads / 子プロセスで同時 commit と push 競合を再現し、`RefConflict` と index 不整合の扱いを固定する |
| M-17 | 外部 head 移動時に staged 変更が無言で破棄される | **High** | `recover_locked` は index と ref の (head, generation) 不一致を **HEAD からの破壊的 rebuild** で解消する。push 着地後の `add` / `commit` で staged が消え、commit は `NoChanges` を返す。警告もエラーもない | 不一致は `RebaseRequired` として保持し、rebuild は明示操作（`index rebase` / `fsck --rebuild-index`）に限る。破損時のみ自動 rebuild |
| M-18 | SPEC §8.1 の index 仕様と実装が乖離 | Low | SPEC は `base_generation` / `IndexConflict` / `locks/index-<id>.lock` / `metro index reload` を記述するが、実装は `head` + `index_generation` + `written_at_ns`、CAS なし、コマンドなし | SPEC を実装に合わせて改訂するか、実装を仕様に寄せる（Q5 の設計判断と同時に決める） |
| M-19 | 読み取り経路が lock を取らず ref / index の過渡的スキューを見る | Low | `status` / `diff` / `log` は ref と index を別々に読むため、commit の途中で「新 ref + 旧 index」を観測し得る。表示が一瞬だけ実際とずれる | `ref.generation`（開始） == `index.index_generation` == `ref.generation`（終了）の三連一致で再読込する。`index.next` の有無は補助。必要なら読み取りにも line lock |
| M-20 | addon の stage/commit が単一トランザクションでない | **High** | `apply_changes` は worktree apply / stage / commit を別々の lock 取得で行い、`stage_changes` の削除経路は `read_index()` を **lock 外**で読んでから書き込む。**METRO-API-V2 §4.1 の「worktree / index / commit を 1 transaction で適用する」契約にも反する** | `remove_paths` を core に追加し、`commit_with_index_tx`（メモリ上の index を受ける commit）を用意して 1 回の行 lock に統合する（Q8 の C 案） |
| M-21 | v1 index の base は復元不能 | Medium | v1 の `head` は上書きされるため、entries の由来を一意に決められない。無条件に v2 化すると誤った基準を確定してしまう | 明示 `index migrate` + バックアップ + `RecoveryRequired` / `base_assumed` で保護する（Q5 移行方針） |
| M-22 | apply rollback が適用後 content を検証しない | Medium | marker は backup のみを記録し、適用後 bytes の digest を持たない。crash 後にユーザーが編集したファイルも rollback で上書きし得る | marker に適用後 digest を記録し、不一致なら rollback を拒否（`--force` で強制） |
| M-23 | stage 成功 + commit 失敗で phantom staged が残る | Medium | 失敗時の復元は worktree のみ。index には staged が残り、worktree は元に戻るため「staged だが差分がない」状態になる | Q8 の C: stage と commit を 1 tx に統合し、index は `index.next` 経由で ref 更新後にだけ確定する。暫定策は line lock 内での index snapshot / restore + generation 検査（B） |
| M-24 | apply backup が無期限に増える | Low | `.metro/addons/apply/<txid>/` は GC / fsck / prune の対象外。`applied` / `rolled_back` 後も残る | `addon apply --prune` を追加し、状態で区別する（applying / recovery_required は禁止、applied / rolled_back は保持期限後、failed は復旧完了確認後）。object store の GC とは別管理 |
| M-25 | `applying` marker を誰も検出せず、txid の探索手段もない | **High** | `recover` / `open` / `fsck` は `addons/apply` を走査しない。`--list` もないため、crash 後に txid を失うと rollback できない。部分適用のまま `add` / `reset` / `checkout` / 別 apply も通ってしまう | recovery で検出し、**同一 line の変更系操作を lock 取得後に一律拒否**（`APPLY_INCOMPLETE`）。例外は rollback / recover / 読み取り。`addon apply --list` を追加 |
| M-26 | marker が「確定した commit」を記録しない | Medium | crash が「ref 更新前」か「更新後」かを marker から判別できない。Q8 の C を入れると、更新後の crash を rollback と誤判定して**commit 済みの内容を worktree から巻き戻す**恐れがある | marker に `commit_id`（ref 更新前に書く）を記録し、recovery は `ref.head == marker.commit_id` で apply / rollback を決める |
| M-27 | recovery の rebuild が staged 変更を破壊する | **High** | `index.next` が残っていて ref と一致せず、index も ref と一致しない場合、`recovery::decide` は `DiscardNextAndRebuildIndex` を返し HEAD から index を作り直す。CAS 失敗（`RefConflict`）で `index.next` が残った直後の `add` / `commit` で staged が消える | 不一致では rebuild しない。`index.next` は「ref と一致しなければ破棄」のみ行い、index は保持して `RebaseRequired` を返す |

### M-1 / M-2 の補足

`gc` は repo-wide exclusive lock + 全 line lock + packs lock を取るが、
addon の `worktree.read` / `repo.*` はその lock を保持しない。
したがって「GC が走らない」保証は現状ない。
`repo.apply` の間だけは `Vrw` の lock で競合する。

対策の最小形:

1. run 開始時に active session marker を atomic write
2. `reachability::collect_roots` に `RootKind::AddonSession` を追加
3. marker が読めない / 不正なら `gc` を拒否（fail-closed）
4. 可能なら run 中は shared read lease を取り、`gc` 側で active session を検知

### M-3 の補足

`repo.blob(revision, path)` を追加する場合も、M-1 の root 登録が必要。
revision を root に含めないと、`repo.blob` の実行中に GC がその commit を消し得る。

### M-4 の補足

`repo.diff` は「部分 diff を返さない」ことが凍結仕様なので、
既存 method に `truncated` を足すのは不可。新しい method か v3 が必要。
`context` を 0 にしても、全行変更の 900 KiB ファイルは約 1.8 MiB になる。

---

## 4. 次のアクション（優先）

1. **M-1 / M-2**: active addon session を GC root に追加し、GC を fail-closed にする
2. **M-3**: `repo.blob(revision, path)` の仕様を v2 追加として起草
3. **M-4**: `repo.diff_page`（`max_bytes` / `truncated` / `next_cursor`）の仕様を起草
4. **M-5 / M-7**: chunk 閾値変更の影響（ObjectId / format / cache）を評価
5. **M-8**: addon の読み取りを live とするか snapshot とするかを仕様で明文化

## 5. 設計レビュー Q1: Snapshot / Patch

ユーザー評価（2026-11-21）:

| 項目 | 評価 | コメント |
|---|---|---|
| Snapshot中心 | 適切 | 履歴の正を一本化できる |
| Content-addressed | 適切 | 重複排除と不変性に優れる |
| FastCDC | 適切 | 大容量ファイルの部分共有に有効 |
| Diff cache | 適切 | 非権威キャッシュとして合理的 |
| GC設計 | 適切 | 到達可能性の管理が単純 |
| Object format migration | 要確認 | 既存 ObjectId との互換性が重要 |

決定: **A（Snapshot中心）を維持**。Patch は表示・転送・キャッシュの派生物に限定し、
履歴の正にはしない。B / C は採用しない。

## 6. 設計レビュー Q2: Commit / Line の参照構造

比較案:

- A. Commit参照型: Line → Commit → Tree
- B. Tree参照型: Line → Tree（履歴は別管理）
- C. 複合型: Line → Commit + Tree

ユーザー推奨は A（親子関係・履歴・merge base・メタデータの一貫性）。

### 現在の Metro は A（Commit参照型）

事実確認:

- `Ref { head: ObjectId, generation: u64 }` は **commit ID** を保持する
  （`crates/metro-core/src/refs.rs`）
- `commit_with_tx` は新しい commit を作り、その commit ID を
  `write_ref_update_tx` で line ref に書く
- commit が `tree: ObjectId` を持ち、tree は commit からのみ辿る
- `line.toml` の `parent` は fork 元の **commit ID**
- tag ref の head、tombstone の head、sideline の head も commit ID
- `MountEntry.head` は nested line の head（commit ID）
- `repo.lines` の `head`、`repo.head`、`repo.show` の revision も commit ID
- `log` は commit の `parents` を辿る
- tree を直接指す永続 ref は存在しない（pin は commit / tree / blob / chunklist を
  型付きで保持できるが、line head ではない）

したがって「Line / Sideline の Head は Tree を指す」という以前の説明は誤り。
**Line / Sideline / tag / tombstone / mount はすべて Commit を指す**。

## 7. ObjectId の仕様（レビュー）

`crates/metro-format/src/lib.rs` の実装:

```text
ObjectId = BLAKE3-256(
    MAGIC "METROOBJ\0" (9 bytes)
  || object_type (1 byte: commit=1, tree=2, blob=3, chunklist=5)
  || format_version (1 byte)
  || payload_len (u32 LE, 4 bytes)
  || payload
)
```

- **Object Type はハッシュ入力に含まれる**。同じ payload でも blob と tree は別 ID
- **format version も含まれる**。v1 と v2 で同じ payload でも別 ID
- payload 長も含まれるため、長さの異なる object は明確に分離される
- `hash_blob_stream` も同じ header を hash する
- 表示は `b3:<64 hex>`（`ObjectId::from_hex` は `b3:` 省略も受理）
- ObjectId に repo / line の salt はない（同一内容は共有される）

### Object format migration

- 現在の `migrate_format` は **`config.toml` の format_version を v2 に上げるだけ**で、
  既存 object を再エンコードしない
- 既存の v1 object は v1 のまま読め、**ObjectId も変わらない**
- 新しい書き込みは、必要な場合だけ v2 を使う
  - Mount / ChunkList を含む tree
  - ChunkList
  - 署名付き commit
- したがって v0.1 → v0.2 の移行で既存 ID は安定
- 将来、同じ意味の object を別 encoding で書き直すと **ID が変わる**。
  その場合は旧 reader を残すか、ref / index / tag / tombstone を含む
  ID 移行を原子的に行う必要がある（未実装）

## 8. 設計レビュー Q3: Ref の型安全性

ユーザー評価（2026-11-21）:

- ObjectId は問題なし（type / version / length の分離、repo をまたぐ共有、streaming hash の一貫性）
- M-11 は要注意（完全再エンコード時の ID 移行）
- M-12 は改善推奨（typed ID によるコンパイル時防止）
- M-13 は評価保留

比較案:

- A. 現状維持: `ObjectId` のまま、読み込み・更新・fsck で検証
- B. 型付きID: `CommitId` / `TreeId` / `BlobId` / `ChunkListId` を導入。ディスク形式は不変
- C. 型付きRef: `Ref` に参照先の Object Type を持たせ、永続化時にも検証
- D. 独自案

### 現在の Metro は A

- `Ref { head: ObjectId, generation }`。型は `ObjectId` のみ
- `Commit { tree: ObjectId, parents: Vec<ObjectId> }`
- `TreeEntry { id: ObjectId, kind }`（kind は別フィールド）
- `MountEntry.head: ObjectId`
- `RefStore::update(expected_generation, head: ObjectId)` は任意の ID を受け付ける
- `write_current_head(head: ObjectId, ...)` も任意の ID を受け付ける
- ただし読み取り側は `read_commit` が Object Type を検査し、
  `head_commit` / `log` は commit 以外で失敗する
- `reachability` は line ref が commit でない場合 `ref_not_commit` を記録し、
  `gc` は fail-closed する
- `fsck` も ref / tag / tombstone / mount の型を検査する

つまり **A + 実行時検証**。コンパイル時の誤用防止はない。

### 方針案: B を基本、C は必要時

レビュー推奨（B + C）に同意するが、順序は分ける。

1. **B を先に導入**（ディスク形式は不変）
   - domain に `CommitId` / `TreeId` / `BlobId` / `ChunkListId` を
     `#[repr(transparent)]` の newtype として追加
   - `ObjectId` は storage / wire / hash の共通表現として残す
   - `Commit { tree: TreeId, parents: Vec<CommitId> }`
   - `Ref { head: CommitId, generation }`
   - `MountEntry.head: CommitId`
   - `TreeEntry` は `EntryId::{Tree(TreeId), Blob(BlobId), ChunkList(ChunkListId), Mount(CommitId)}`
   - `IndexEntry.blob_id` は `BlobOrChunkId` のような型で表現
   - 変換は object 読み込み時に header の type を検証して行う
   - JSON / TOML / CLI では `b3:` 文字列との相互変換を境界で行う
2. **A の実行時検証は維持**
   - ディスク破損・外部書き込み・旧データは型で防げないため
   - `decode_ref` / `read_commit` / `fsck` / `reachability` の検査は残す
3. **C は必要になった時点で ref format v2**
   - 現在の ref は `REF_MAGIC + version + head(32) + generation(8) + checksum(32)`。
     `version` フィールドがあるため、v2 で kind byte を追加できる
   - v1 ref は「commit」とみなして後方互換に読む
   - ただし line / tag / tombstone / mount は現状すべて commit なので、
     C の便益は「外部 writer や将来の非 commit ref」に限られる
   - そのため v1.x では B + A を優先し、C は format 変更を伴う別決議にする

### C を今すぐ採らない理由

- 現在の永続 ref はすべて commit を指す運用で、kind byte の追加は
  ref 形式・checksum・全 reader の変更を伴う
- B でアプリケーション層の誤用は防げる
- ディスク破損は A の fsck / decode 検証で検出できる
- C を足すなら ref format v2 として、v1 を commit とみなす移行が必要

## 9. 設計レビュー Q4: 並列 Commit の競合解決

ユーザー評価（2026-11-21）:

- Typed ID 採用推奨、ObjectId 維持、実行時検証維持、Ref v2 は保留で妥当
- 追加懸念: Typed ID の生成経路、型変換コスト、Mount を含む EntryId の再帰検査
- 並列 Commit の暫定推奨は D（CAS 基本 + 競合時に Sideline / Merge を選択）

比較案:

- A. CAS方式
- B. 自動リトライ方式
- C. 自動分岐方式
- D. ハイブリッド方式

### 現在の Metro は A（CAS）+ line 単位の writer lock

- `Vrw::transaction(Scope::Line(line_id), ...)` が line 単位の writer lock を取る
- `commit_with_tx` は lock 内で `ref_state` を読み、tree / commit を作り、
  `write_ref_update_tx` で **期待 generation 付きの CAS** を行う
- generation が一致しなければ `CoreError::RefConflict`（retryable、exit 4）
- 自動リトライはしない。CLI も自動再適用しない
- 自動分岐もしない。競合時に branchline / sideline を作るのはユーザー操作
- `merge` は明示操作。3-way / fast-forward は実装済み
- `push` は受信側で fast-forward のみ許可し、ref 更新は CAS。
  non-fast-forward は拒否され、自動 merge はしない

### 同じ line で「同時 commit」した場合の実際

- 同じリポジトリの同じ line は index / worktree も 1 つなので、
  add / commit は line writer lock で直列化される
- 2 つの独立した staged state は存在しない
- Agent 1 が commit した後、Agent 2 の commit は新しい head を親にする
  （Agent 2 が同じ index を使っている場合、Agent 1 の commit 後の index を見る）
- 独立した変更を並列に積むには、branchline / sideline（別 line / 別 repo）を使う
- 別 clone から同じ line に push する場合は fast-forward のみ。
  非 fast-forward は拒否され、fetch / merge / push をユーザーが行う

### D との関係

D の「CAS を基本に、競合時に Sideline / Merge を選択」は、
**現在は自動化されていない手動ワークフロー**として存在する。

- CAS: 実装済み
- branchline / sideline 作成: 明示コマンド
- merge: 明示コマンド
- 自動リトライ / 自動分岐: 未実装

自動リトライを許すなら、少なくとも commit は危険。
index が古い head 基準のまま再適用されると、他者の変更を巻き戻す可能性がある。
安全に自動化できるのは「読み取り + 再計算が可能な操作」に限られる。

### 追加で見つかった弱点 M-15（機序を訂正）

`commit_with_tx` は `ref_state` と `index` を読むが、
**`index.head` が現在の `ref_state.head` と一致するかを検証していない**。

窓は「`recover_locked` の後、`ref_state` 読みの前」である（当初「ref 読みの後」と
書いたが誤り。ref 読み後に generation が進むケースは CAS が捕まえる）。

1. `recover_locked` は index (H1, G1) と ref (H1, G1) の一致を確認して何もしない
2. 外部 push が ref を H2 / G2 に進める
3. `commit_with_tx` が `ref_state = (H2, G2)` を読む。index は H1 由来のまま
4. tree を H1 由来の entries から作り、parent = H2、CAS expected = G2
5. on-disk の generation は G2 のままなので **CAS は成功する**
6. 結果、H2 の変更を含まない tree が H2 の子として記録される（暗黙 revert）

- 対策: commit 前に `index.head == ref_state.head` を検証し、
  不一致なら `RebaseRequired` で拒否する
- 補足: `write_index_tx` は index を書くたびに `index.head` を現在の `ref_state.head` に
  上書きする（`repository.rs:1649`）。この上書きが「基準のズレ」を隠すため、
  M-15 の検出を難しくしている

### M-17: staged 変更の無言破棄

`recover_locked` は不一致を HEAD からの **破壊的 rebuild** で解消する（M-17）。

- push が先に着地した後で `add` / `commit` すると、
  index が HEAD から作り直され、**staged 変更がすべて消える**
- commit は `NoChanges` を返すため「変更がなかった」ように見える
- `status` は HEAD tree と index を比較するだけで基準のズレを表示しないため、
  新 head の変更が「削除を staged した」ように見える
- 対策: 不一致は保持し、rebuild を明示操作に限定する

### テスト状況

- `RefStore` の generation CAS には unit test がある（`refs.rs` の `stale_generation_conflicts`）
- 2 プロセス同時 commit、push と commit の競合、M-15 / M-17 の再現を確認する
  end-to-end テストはない（M-16）

## 10. 設計レビュー Q5: Index の基準 Snapshot と更新方式

ユーザー評価（2026-11-21）:

- Line 単位 writer lock / generation CAS / fast-forward 制限 / 自動 retry なし / 明示 sideline は良好
- Push の lock 不使用は要検討、M-15 は要修正、M-16 は要追加
- 暫定推奨は A または C。`index.head` を現在の Head に合わせて書き換えるべきではない

### 現在の Metro の Index（事実）

```rust
pub struct Index {
    pub line_id: LineId,
    pub head: ObjectId,          // 「どの HEAD と同期しているか」のマーカー
    pub index_generation: u64,
    pub written_at_ns: i64,
    entries: Vec<IndexEntry>,
}
```

- ディスク形式 v1: `METROIDX` / version / line_id / head / index_generation /
  written_at_ns / entry_count / entries / checksum（`index.rs:249`）
- `head` は**構築元の証明（provenance）ではない**。次の用途しかない
  - `recovery::decide` の一致判定
  - `fsck` の generation 不一致警告
  - `status` では使わない（HEAD tree と entries を直接比較する）
- `write_index_tx` は保存のたびに `head = ref_state.head`、
  `index_generation = ref_state.generation` を**上書き**する（`repository.rs:1649`）
- `recover_locked` は (head, generation) の不一致を HEAD からの rebuild で解消する
  （`repository.rs:4204`）。`stage_file` / `add_paths` / `add_all_tracked` /
  `commit_with_tx` / `reset` / `checkout` の冒頭で呼ばれる
- `reset --soft` は entries を保持したまま `head` だけ target に付け替える
  （`reset(revision, false)`）。`reset --mixed` は target tree から rebuild する
- 明示 rebuild は `rebuild_index_from_head`（`fsck --rebuild-index`）と `metro recover`

### 分類: 実装は C の変種。ただし不変条件は A を暗黙に要求している

- 構築時は snapshot から作る（A 的）
- その後の staged entries は独立して保持する（B 的）
- `head` は「同期マーカー」であり、書き手が自由に付け替える

したがって「Index は Snapshot 派生か、独立作業状態か」の答えは
**「派生ビューを名乗りながら、基準の同一性を保証していない」**である。
A の不変条件（base == HEAD）を、破壊的 rebuild と relabel で**暗黙に**維持している点が弱点。

### 推奨: A を不変条件として明示する

`IndexEntry` は現行どおりでよいが、基準を不変フィールドとして持つ。

```text
base_head: CommitId       # 構築元 snapshot。stage では絶対に書き換えない
base_generation: u64
entries: [IndexEntry]     # base に対する overlay（staged を含む）
staged: [path]            # 任意。base と異なる entry の集合
```

- 不変条件: `base_head == HEAD` のときだけ commit できる
- `stage` は `entries` と `staged` だけを更新する。`base_head` は触らない
- `base_head != HEAD` は**正当な状態**として保持する（エラーでも破損でもない）
  - commit は `RebaseRequired`（新設、非破壊、exit 4 系）で拒否
  - `status` は `index based on <old>, HEAD is <new>` を明示
- 再統合は明示操作 `metro index rebase`:
  - base tree と新 HEAD tree の path 単位 3-way
  - staged path は staged 内容を維持
  - 両方変更の path は conflict として列挙し、ユーザーが選ぶ
- `recover_locked` の rebuild は**破損・欠落時のみ**。基準ズレでは rebuild しない

### B（完全独立）を採らない理由

- commit の tree は index 全体から作られるため、base を失うと
  「全ファイル置換」の commit になり、暗黙 revert を防ぐ手段がなくなる
- M-15 / M-17 はまさに「base を追跡していない」ことに起因する
- A の不変条件を保てば、commit は常に「ある snapshot からの差分」として説明できる

### ディスク形式の扱い

- index は content-addressed でなくローカル派生なので、v2 化のコストは低い。
  旧 reader は `fsck --rebuild-index` / `metro recover` で再生成できる
- ただし旧バイナリは v2 を `UnsupportedVersion` で拒否するため、
  ダウングレード手順（index を削除して rebuild）をリリースノートに明記する
- v1 互換を優先するなら、`head` を `base_head` 専用にして書き換えをやめ、
  同期マーカーを別ファイル（例 `index.sync`）に置く案もある

### v1 → v2 移行（重要）

v1 の `head` は「構築元」ではなく「最後に書き込んだ時点の ref」なので、
**entries の由来は一意に復元できない**。

```text
Commit A → Index(entries=A+staged, head=A)
         → 外部 push で Commit B
         → write_index_tx が head だけ B に上書き
現在: head=B / entries=A+staged      ← base は A だが、そう読む根拠が残っていない
```

これを `base_head = B` として無条件に v2 化すると、**誤った基準を正式な事実として固定**する。
ユーザー指摘のとおり、フィールド名の変更では解決しない。

#### 移行時に使える判定材料

| 材料 | 意味 |
|---|---|
| `entries == flatten(tree(index.head))` | staged が無いので base = head で確定 |
| `index.index_generation == ref.generation` | 最後の index 書き込みが現在の世代 |
| `index.written_at_ns` vs ref ファイル mtime | index より後に ref が動いていれば基準ズレの疑い |
| audit の `commit` / `push` / `reset` / `merge` と `written_at_ns` | 同上（時刻で比較） |

`written_at_ns` は index に保存済み、audit は既存の `audit/log.jsonl` を使える。
ただし「B に進めた後で index を書いた」場合は原理的に検出できない
（そのとき staged の差分に B の変更が混ざる）。したがって**完全検出は不可能**である。

#### 移行方針（提案）

1. 自動変換しない。明示コマンド `metro index migrate` でのみ v2 化する
2. 変換前に `index.v1.bak` を同一ディレクトリへコピーする（GC 対象にしない）
3. `entries` はバイト単位で保持し、再エンコードで内容を変えない
4. 基準を確定できない場合は **`RecoveryRequired`** を返して commit を止める
   - staged は破棄しない
   - `index rebase --from <commit>` または `--discard-staged` をユーザーが選ぶ
5. 判定が「疑わしいが矛盾はしない」場合は `base_assumed: true` を立て、
   `status` に「base は推定」と表示し、最初の commit 前に一度だけ確認を求める
6. v2 を書いた後のダウングレードは「index を削除 → `fsck --rebuild-index`」のみ
   （staged は失われることを明記）

この手順なら、移行処理そのものが M-17 と同じ事故を起こさない。

### Base / Index / Worktree の三層

```text
Base Snapshot --(staged)--> Index --(unstaged)--> Worktree
Base ---------------------(total)---------------> Worktree
```

- `status`: Base→Index を staged、Index→Worktree を unstaged
- `diff --staged`: Base→Index
- `diff`: Index→Worktree（現行どおり）
- `diff <rev>`: worktree vs rev = rev からの total changes
- 追加で「Base と HEAD のズレ」を metadata として表示する（三層モデルには含まれない第4の状態）

現行実装はこの三層のうち Base を HEAD で代用している。`base_head` を導入すると
比較対象が HEAD から base に置き換わり、意味が一貫する。

### 実装順（M-15 / M-17 の修正）

1. `write_index_tx` から `head` 上書きを削除（最小・非破壊）
2. `commit_with_tx` に `index.head == ref_state.head` の検査を追加 → `RebaseRequired`
3. `recover_locked` の不一致 rebuild をやめ、保持する（破損時のみ rebuild）
4. `status` に基準ズレの表示を追加
5. `metro index rebase`（3-way 再統合）を追加
6. M-16 の並列テストで 1–3 を固定

### 未決事項 O-1: push 側の lock / transaction 境界

- 現状 push 受信は line lock を取らず、ref の CAS のみ（`remote.rs:778`）
- 受信リポジトリが同時にローカル commit される運用（local remote）では M-15 の窓が残る
- 案: (a) push も `Scope::Line` を取る、(b) 受信側 repo への commit を禁止、
  (c) CAS のみのまま index 側で検出する
- 推奨: (a) + (c)。lock で順序を固定し、CAS を最後の防波堤として残す
- **2026-11-26 決定・実装**: (a) + (c) を採用。`remote::serve_push` は
  repo lock + line lock の内側で ref 読み → 検証 → ref 更新を行う。
  併せて `metro index rebase`（3-way、`--from` / `--ours` / `--theirs` /
  `--discard-staged`）を実装した（`docs/SPEC.md` §8.1.2、`docs/RECOVERY.md` §2.2）。

## 11. 設計レビュー Q6: Index の排他制御とトランザクション境界

ユーザー評価（2026-11-21）:

- 暫定推奨は A（Line Lock のみ）
- 複数プロセスから同じ Line を操作する場合の実装保証を確認したい

### 現在の実装（事実）

- lock は **OS の排他ファイルロック**。`try_lock_exclusive` を使い、
  `.metro/locks/lines/<line-id>.lock` を作成して保持する（`metro-vrw/src/write.rs:215`）
- 取得は 25 ms 間隔でリトライし、`--lock-timeout`（既定 5 秒）で `LockBusy`
- 解放は `Drop`（`unlock`）。プロセス終了時も OS が解放する
- **プロセスをまたいで排他**される（in-process の Mutex ではない）
- `with_line_tx` = `transaction(Scope::Line(self.line_id), ...)` で lock を取得し、
  **closure 全体（read → modify → write）を保持**する（`repository.rs:1660`）
- `stage_file` / `add_paths` / `add_all_tracked` / `commit_with_tx` / `reset` / `checkout`
  はすべて `with_line_tx` の内側で read-modify-write する
- index の書き込みは `atomic_write`（temp → rename）。reader は旧か新の完全なファイルしか見ない
- repo-wide lock は `Scope::Repo`（`.metro/locks/write.lock`）。順序は repo → line に固定
  （`lock_lines` は line-id 昇順）

したがって質問の図（Agent A と B が同時に read → stage → write）は、
**CLI 経路では防げている**。B は A の lock 解放まで待ち、待機後に read し直す。

```text
A: lock(line) ─ read ─ stage ─ write ─ unlock
B:             └─ lock 待ち ───────────────→ read（A の結果が見える）─ stage ─ write
```

### ただし例外が 3 つある

1. **addon の削除 stage（M-20）**: `stage_changes` は `read_index()` を lock 外で行い、
   書き込みだけ lock 内（`addon_apply.rs:1012-1026`）。ここは図の通りの lost update が起き得る
2. **addon apply が単一トランザクションでない（M-20）**: worktree apply / stage / commit が
   別々の lock 取得（`addon_apply.rs:906`, `915`, `922`）。間に他者の commit が入り得る
3. **読み取りは lock を取らない（M-19）**: `status` / `diff` / `log` は ref と index を
   別々に読む。commit の途中で「新 ref + 旧 index」を観測し得る（表示だけの一時的なズレ）

### 方式の評価

| 方式 | 評価 |
|---|---|
| A. Line Lock のみ | **主経路として成立**。cross-process で直列化される |
| B. Index 専用 Lock | 不要。同一 line に独立した index を複数持つ設計になった時だけ必要 |
| C. Index CAS | line lock がある限り defensive。ただし「lock 外で read する経路」には必須 |
| D. ハイブリッド | **推奨**。A を基本に、lock 外 read が残る経路だけ CAS を必須にする |

ユーザーの暫定推奨 A は正しい。ただし「A だけ」では M-20 の addon 経路が塞げないので、
**A + 限定的な C**（= D）が実態に合う。line lock は外さない。

### 修正案

1. `remove_paths` を core に追加し、addon の削除 stage を 1 tx 内の read-modify-write にする
2. addon `apply` を 1 回の行 lock で囲む。難しければ「stage と commit の間で ref generation が
   変わったら失敗」を明示する（CAS 的検証）
3. index 書き込み時に `index_generation` の CAS を実装（SPEC の `IndexConflict`）。
   lock 外 read の検出と M-18 の解消を同時に満たす
4. `status` / `diff` は読み取り開始時の ref generation を再確認し、変化していれば再読込する

### 運用

- `--lock-timeout` の既定 5 秒は、AI エージェントの並列実行には短い可能性がある。
  10〜30 秒を推奨。`LockBusy` は retryable（exit 4）なので再試行してよい
- lock は line 単位なので、別 line / branchline / sideline / 別 clone は並列に進められる
- lock の待ち行列に公平性はない（ポーリング）。長時間保持する処理を避ける

### lock と atomicity は別の保証

一括 lock で得られるのは相互排他と分離性であり、**クラッシュ時の全ロールバックではない**。

| 保証 | Line Lock で実現できるか |
|---|---|
| 他プロセスの途中介入防止 | できる |
| 異常終了時の worktree / index / ref の一括復元 | **できない** |

VRW の `write_repo_file` は 1 ファイルごとの atomic write で、複数ファイルをまとめて
rollback する仕組みは持たない。`tx.apply_worktree` も同様。したがって
「単一 lock = 原子的」とは呼ばない。addon apply のクラッシュ整合性は §12 で扱う。

### M-19 の再読込方式への追加条件

commit の順序が `index.next` → ref update → index rename である以上、
**ref generation の前後比較だけでは不十分**。

```text
Writer: index.next → ref update ───────→ index rename
Reader:                 ref read ─ index read ─ ref read
```

Reader は新しい ref を 2 回読めるため、generation が一致していても古い index を観測し得る。

既存プロトコルには既に in-flight マーカーがある。**`index.next` の存在**がそれである。

- reader は読む前後に `index.next` の有無を確認し、存在すれば短時間待って再読込する
- `index.next` は crash 後も残り得るので、その場合は `recover` の判断（apply/discard）に委ねる
- 読み取りに line lock を取る案は、`status` の頻度を考えると最後の手段でよい

この方式なら lock を増やさず、journal も新設せずに M-19 を閉じられる。

### M-20 の修正優先順位（CAS より境界統一）

CAS 追加は「上書きの検出」であり、正常な CLI 経路と同じ保証にはならない。順序は次のとおり。

1. `remove_paths` を core に追加し、削除 stage を Line Lock 内で完結させる
2. `apply_changes` の worktree 適用・stage・commit を、可能な限り同じ Line Lock の保持範囲に置く
3. それでも lock 外 read が必要な経路に限り、index generation による競合検出を設ける

`index.head = ref_state.head` の更新は `base_head` モデルと両立しない。
addon 側は index の基準 snapshot を変更できない設計（`base_head` を書かない API）にする。

## 12. 設計レビュー Q7: addon apply のクラッシュ整合性

ユーザーの暫定推奨は B（適用前に記録し、recovery で検出・復旧）。
質問は「現在の Metro では addon apply の途中終了をどこまで復旧対象にする想定か」。

### 現在の実装（事実）

```text
1. dirty / untracked 検査（全対象。1 つでも汚れていれば全体拒否）
2. staging bytes を読み、全 target を検証
3. txid を発行
4. marker (`state = "applying"`) と backup bytes を .metro/addons/apply/<txid>/ に書く
5. worktree に適用（別トランザクション）
6. stage（別トランザクション。削除は lock 外 read → M-20）
7. commit（別トランザクション）
8. 成功: marker を `applied` に更新。失敗: worktree を backup から復元し marker を `failed`
```

| 項目 | 現状 |
|---|---|
| crash 時の痕跡 | `state = "applying"` の marker が残る |
| 復旧手段 | `metro addon apply --rollback <txid>`（worktree のみ） |
| 自動検出 | **なし**。`recover` / `open` / `fsck` は `addons/apply` を見ない |
| txid の探索 | **なし**。`--list` のようなコマンドがなく、crash 後は txid を失うと rollback できない |
| rollback の安全性 | 適用後 content を記録していないため、crash 後にユーザーが編集したファイルも上書きし得る |
| backup の掃除 | **なし**。`applied` / `rolled_back` 後も `.metro/addons/apply/<txid>/` が残り続ける |
| index / ref の復旧 | 対象外（仕様どおり） |
| stage 成功 + commit 失敗 | worktree は戻るが index の staged は残る（phantom staged） |
| テスト | `rollback_recovers_an_applying_marker_after_a_crash` は marker を手で作って rollback を検証 |

**結論: 復旧対象は「worktree のみ、手動、txid を知っている場合に限る」。**
index / ref は対象外で、自動検出も掃除もない。

### A / B / C / D の評価

| 方式 | 現状との関係 |
|---|---|
| A. lock のみ、部分適用を許容 | 実装の一部。marker / backup がある分 A より進んでいる |
| **B. 事前記録 + recovery 検出** | **記録と復旧ツールは実装済み。検出と駆動が欠けている** |
| C. 一時領域 + 切替 | 未実装。ファイル単位の atomic write のみ |
| D. apply と commit を分離 | 未実装。`repo.apply` が `stage` / `commit` を同時に指定できる |

つまり現状は **「B の材料だけ揃った A+」**。B を完成させるのが最小の追加コストで済む。

### B を完成させる具体案

1. `metro recover`（および `open` 時）に `addons/apply/*/marker.toml` の走査を追加し、
   `state = "applying"` があれば `apply_incomplete` として報告する
2. `applying` が残っている間は `commit` を拒否する（fail-closed）。
   解消は `--rollback` / `--accept-partial` の明示操作
3. `metro addon apply --list`（`--state applying`）を追加し、txid を発見できるようにする
4. marker に **適用後 content の digest**（`blake3`）を記録する。
   rollback は現 content が digest と一致する場合だけ上書きし、不一致なら拒否（`--force` で強制）
5. 復元は「未適用のファイル」も含めて冪等にする（`existed = false` の削除は missing を許容）
6. `applied` / `rolled_back` の backup は `addon apply --prune` または `gc` の対象にする
   （既定は 7 日など。object store の GC とは別扱い）
7. marker の状態遷移を audit に残す（現在は apply / failed / rollback のみ）
8. timeout（300 秒）で中断した場合も 1〜7 の対象にする

### C（一時領域 + 切替）を今採らない理由

- 複数ファイルの切替は 1 回の rename では済まず、ディレクトリ単位でしか原子的にできない
- 削除・rename・mode 保持の組み合わせで制約が多い
- 「原子的」を名乗るなら C が必要だが、現行の要求（部分適用を検出して復旧できればよい）には B で足りる
- C を採るなら apply の意味論（対象ディレクトリ全体の置換）を先に決める必要がある

## 13. 設計レビュー Q8: apply 失敗時の Index の扱い

### 質問への回答: 一体化の方針は**維持する**（仕様もそうなっている）

METRO-API-V2 §4.1 は「worktree / index / commit を **1 transaction で適用する**」と明記している。
`stage` / `commit` は独立フィールドだが、1 回の `repo.apply` で両方を受け取り、
結果にも `staged` と `commit` を同時に返す。capability も `repo.stage` / `repo.commit` を
組み合わせて要求する。

つまり **方針は既に「一体」**であり、実装（3 回の lock 取得）が契約に追いついていない。
Q8 は「方針を変えるか」ではなく「契約どおりに実装する方法を選ぶ」問題である。

### M-23 は復旧ツールではなく apply の失敗時整合性の問題（同意）

```text
Base     = 変更前
Index    = addon 適用後
Worktree = 変更前        ← worktree だけ戻した結果
```

`Index != Worktree` という意図しない staged が残る。したがって Q8 の C を目標にする。

### 推奨: C（1 transaction）を `index.next` プロトコルで実装する

既存の commit は既に 2 相プロトコルを持つ。

```text
index.next を書く → ref を CAS で更新 → index.next を index に rename
```

stage を「ディスクの index に書く」のではなく「メモリ上の index を更新する」に変えれば、
**index は commit が確定するまでディスクに書かれない**。これで M-23 は構造的に消える。

```text
1 回の Scope::Line の中で:
  1. marker (state=applying) を書く
  2. worktree に適用
  3. メモリ上の index を更新（put / delete / rename。remove_paths を新設）
  4. メモリ index から tree と commit を構築 → commit_id 確定
  5. marker に commit_id を書く（ref 更新より前）
  6. index.next を書く（entries は 3 の結果、head は commit_id）
  7. ref を CAS で更新
  8. index.next → index に rename
  9. marker を applied に更新
```

失敗時の挙動:

| 失敗位置 | index | worktree | 対応 |
|---|---|---|---|
| 1〜6 | 不変（未書き込み） | 適用済みの可能性 | backup から復元、marker failed |
| 7（CAS 失敗） | 不変 | 適用済み | index.next を捨て、backup から復元、marker failed |
| 8 | index.next が残る | 適用済み | recovery が index.next を適用（head 一致） |

**基準となる index のバックアップは不要**になる。これが B との決定的な差。

必要な実装:

- `remove_paths(&self, paths) -> Result<usize>`（line lock 内で read-modify-write）
- `commit_with_index_tx(tx, index: Index, ...)`（現在の `commit_with_tx` の `read_index()` を引数化）
- marker への `commit_id` 記録（M-26）

### C の限界（worktree は原子的にならない）

C が原子的にするのは **index と ref の確定順序**だけである。複数ファイルの worktree 変更は
依然として原子的ではなく、marker / backup による復旧が必要。

| 保証 | C で得られるか |
|---|---|
| index と ref の食い違いを作らない | 得られる |
| 失敗時に index へ中途半端な staged を残さない | 得られる |
| worktree の全ファイル一括ロールバック | **得られない**（marker/backup の担当） |

### crash 判定（M-26）

C を入れると「ref 更新後・index rename 前」の crash が新たに問題になる。
marker に `commit_id` がないと rollback と誤判定し、**commit 済みの内容を worktree から消す**。

| marker.state | index.next | ref.head == marker.commit_id | 動作 |
|---|---|---|---|
| applying | なし | — | worktree を rollback |
| applying | あり（head 一致） | はい | index.next を適用し、applied に |
| applying | あり | いいえ | index.next を捨て、worktree を rollback |
| applied | — | — | 何もしない（prune 候補） |

この表は **rename 後・marker 更新前の crash** を扱えていない（index は確定済みなのに
「next なし」で rollback してしまう）。判定に index の状態を含める必要があり、
§14（Q9）で訂正する。

### B を暫定採用する場合の条件

C を一度に入れないなら B でもよいが、次の条件を満たすこと。

1. index snapshot を **line lock 取得後**に取る
2. 復元も同じ lock 内で行う
3. 復元前に `index_generation` を検査し、他者が index を変更していたら競合として停止する
4. snapshot は `.metro/addons/apply/<txid>/index.before` に置き、prune 対象に含める

### A / D を採らない理由

- **A（index を残す）**: 三層の不整合がそのまま残り、利用者が `reset` する必要がある。M-23 の解決にならない
- **D（apply を worktree までに限定）**: 責務は明確だが、`repo.apply` の 1 call 契約と
  `{changed, staged, commit}` の戻り値が壊れる。addon 側の実装負担も増える

### 付随して直すべき点

- 応答の `staged` は **要求値**をそのまま返している（`request.stage`）。
  stage を要求しなかったが commit が index を使った場合など、実際の意味とずれる
- `APPLY_INCOMPLETE` を新しいエラーコードとして追加し、終了コードの扱いを決める
  （利用者操作が必要なので retryable の 4 ではなく、汎用 1 か新設 5）

## 14. 設計レビュー Q9: Commit 確定後の recovery 判定

### 現在の `recovery::decide`（事実）

```rust
let index_matches = index.is_some_and(|i| matches(i, ref_state));

if let Some(next) = next {
    if matches(next, ref_state) { return ApplyNext; }
    if !index_matches { return DiscardNextAndRebuildIndex; }  // ← 破壊的
    return DiscardNext;
}
if index_matches { Nothing } else { RebuildIndex }            // ← 破壊的
```

- `matches` は `head` と `generation` の一致だけを見る
- `index.next` が残っていて ref と一致せず、index も ref と一致しない場合は **HEAD から rebuild**
- つまり「CAS 失敗で `index.next` が残った」直後の `add` / `commit` で staged が消える（M-27）

### 回答: C を基本に A / B を組み合わせる（推奨どおり）

判定を 3 層に分ける。

| 層 | 内容 | コスト |
|---|---|---|
| **A. 権威** | `ref.head == marker.commit_id` なら commit は確定 | O(1) |
| **B. 整合性** | `index.head == commit_id` かつ `index.index_generation == ref.generation` かつ `index_digest == marker.index_digest` | O(1) |
| **C. 対象検証** | `commit_id` が Commit object として読める（常時、header のみ） | O(1) |
| **C-deep** | `flatten_tree(commit.tree())` と index entries を比較 | O(n) |

`index_digest` は `Index::encode()` のバイト列に対する BLAKE3 とし、marker に保存する。
mtime は使わない（rename で変わらない、解像度が粗い、コピーで変わる）。
C-deep は recovery のたびには重いので `fsck` / `--deep` に限定する。

### 判定表（Q8 の表を訂正）

「旧 Index / 新 Index」は **digest 一致**で判定する。

| marker | index.next | `ref.head` | index | 動作 |
|---|---|---|---|---|
| applying | なし | `!= commit_id` | 旧 | worktree を rollback |
| applying | あり | `== commit_id` | 旧 | next を適用して applied に |
| applying | あり | `!= commit_id` | 旧 | next を破棄して rollback |
| applying | なし | `== commit_id` | **新（digest 一致）** | **applied に確定（rollback しない）** |
| applying | あり | `== commit_id` | 新 | 不整合 → 調査（fail-closed） |
| applying | なし | `!= commit_id` | 新 | 不整合 → 調査（fail-closed） |
| 上記以外 | — | — | — | `RecoveryRequired` |

- 4 行目が今回追加された「rename 後・marker 更新前」のケース。ここで rollback すると
  commit 済みの内容を worktree から消してしまう
- 下 2 行は通常順序では起こらない。破損・外部操作・不完全な recovery を想定して
  自動修復せず `RECOVERY_CONFLICT`（新設）で停止し、txid を提示する
- `index_digest` を持たない v1 marker は `head` / `generation` で近似し、
  確定できなければ `RecoveryRequired`

記録する監査イベント: `recover.apply.applied` / `recover.apply.rolled_back` /
`recover.apply.conflict`。

### 永続化順序（指摘 2）

現状の保証を実装で確認した。

| 対象 | 実装 | 保証 |
|---|---|---|
| ref / index / index.next / marker | `atomic_write_with` が Critical で **file fsync → rename → dir fsync** | unix では durable |
| object（tree / commit） | `write_object_deferred` + `flush_pending()`（commit の ref 更新前に実行、`repository.rs:2588`） | ref より先に durable |
| index.next → index | `atomic_replace_with` が rename → dir fsync | unix では durable |
| Windows | `fsync_dir` が `Ok(())`（no-op） | **ディレクトリの durable 性は保証されない** |
| `durability.mode = unsafe` | すべての fsync をスキップ | 保証なし |

したがって要求する順序は次で正しい。

```text
1. marker(commit_id) を fsync
2. index.next を fsync
3. ref を fsync
4. index.next → index rename + dir fsync
5. marker(applied) を fsync
```

ただし表現は「順序を保証する」ではなく、**「この順序で書き、保証外の状態は検出して止める」**
が正確である。

- unix + Critical: 1〜5 の順序が保たれる
- Windows: 4 の rename が電源断で失われ得る。その場合「ref だけ新しい」状態になり、
  index.next が消えていれば index は旧 → digest 不一致 → **fail-closed（調査）**。安全側に倒れる
- unsafe: どの段階も失われ得る。recovery は常に fail-closed

### M-19 の訂正（指摘 3）

前回の「`index.next` の前後確認」は不十分である（Reader が旧 index を読んだ直後に
rename が完了すると、最後の確認では next が存在しない）。

正しい条件は **generation の三連一致**。

```text
ref.generation (読み始め) == index.index_generation == ref.generation (読み終わり)
```

commit 後は `index.index_generation == ref.generation` になるため、
rename 前は ref だけが進んで不一致になり、検出できる。
`index.next` の存在は補助シグナル（あれば retry）として併用する。

保証の定義も明示する。この方式が与えるのは **「ref と index の世代が一致する pair」**
であり、worktree の安定性ではない。編集中のファイルは読み取りごとに変わり得る。

### M-27: recovery の rebuild を廃止する

現行の `DiscardNextAndRebuildIndex` / `RebuildIndex` は「整合性を回復する」ために
**staged を破棄する**。これは M-17 と同じ事故を recovery 経由で起こす。

- 不一致のときは rebuild しない
- `index.next` は「ref と一致しなければ破棄」のみ
- index は保持し、`base_head != HEAD` として `RebaseRequired` を返す（Q5 の設計）
- rebuild は明示操作（`fsck --rebuild-index` / `index migrate`）に限る

### Q9 の結論

1. **A を権威**にする（ref が commit 確定の唯一の根拠）
2. **B を digest で検査**する（index が commit の結果であることを O(1) で確認）
3. **C は常時 header 検証、deep は任意**
4. 判定不能・不整合は **fail-closed**（自動修復しない）
5. recovery の自動 rebuild を廃止する（M-27）

## 15. 変更履歴

- 2026-11-21: 初版。Q&A、訂正、弱点 M-1〜M-10、優先アクションを記録。
- 2026-11-21: 設計レビュー Q1（Snapshot/Patch）と Q2（Commit/Line）、ObjectId 仕様、
  format migration の確認結果、弱点 M-11〜M-13 を追記。
- 2026-11-21: 設計レビュー Q3（Ref の型安全性、A 現状 / B 基本 / C 必要時）と
  弱点 M-14 を追記。B の typed ID 導入案を記載。
- 2026-11-21: 設計レビュー Q4（並列 commit の競合解決、A CAS + line lock、
  D は手動ワークフロー）、弱点 M-15 / M-16 を追記。
- 2026-11-21: 設計レビュー Q5（index の基準 snapshot と更新方式、A を不変条件化）を追記。
  M-15 の機序を訂正（窓は `recover_locked` 後・`ref_state` 読み前）し、
  M-17（staged の無言破棄）/ M-18（SPEC と実装の乖離）を追加。O-1（push の lock 境界）を記録。
- 2026-11-21: Q5 に v1 → v2 移行方針（復元不能性、判定材料、`index migrate`、`RecoveryRequired`）と
  Base / Index / Worktree の三層を追記。M-21 を追加。
- 2026-11-21: 設計レビュー Q6（index の排他制御）を追記。OS 排他ファイルロック、
  `with_line_tx` の read-modify-write 保証、例外 3 件（addon 削除 stage / apply 非原子 / lock-free read）、
  A + 限定 C（= D）を推奨。M-19 / M-20 を追加。
- 2026-11-21: Q6 に「lock と atomicity は別の保証」、M-19 の `index.next` 再読込条件、
  M-20 の修正優先順位（境界統一 → CAS）を追記。
- 2026-11-21: 設計レビュー Q7（addon apply のクラッシュ整合性）を追記。
  現状は worktree のみ・手動・txid 必須で、自動検出も掃除もない（B の材料だけ揃った A+）。
  B の完成案（recovery 検出 / commit fail-closed / `--list` / 適用後 digest / prune）を記録。
  M-22〜M-25 を追加。
- 2026-11-21: 設計レビュー Q8（apply 失敗時の index）を追記。METRO-API-V2 §4.1 の
  「1 transaction」契約を確認し、C（`index.next` による stage+commit の一体化）を推奨。
  B の条件、C の限界、crash 判定表を記録。M-20 / M-23 / M-24 / M-25 を更新し、M-26 を追加。
- 2026-11-21: 設計レビュー Q9（commit 確定後の recovery 判定）を追記。
  A（ref 権威）+ B（index digest）+ C（commit object / deep tree）の組合せ、
  rename 後 crash を含む判定表、永続化順序と OS 差、M-19 の三連一致条件を記録。
  M-27（recovery の自動 rebuild が staged を破壊）を追加し、M-19 を更新。
