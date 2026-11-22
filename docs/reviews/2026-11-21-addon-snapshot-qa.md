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

## 11. 変更履歴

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
