# metro v0.1 RECOVERY

- 版: 1.3-draft
- 状態: v0.1 の起動時復旧と fsck の規範
- 日付: 2026-11-02
- 関連: `FORMAT.md`、`STORAGE.md`、`TRANSACTIONS.md`

---

## 1. 起動時の復旧

書き込みコマンドは、`.metro/locks/write.lock` の排他ロックを取得した後、次を順に実行する。

1. `index.next` の処理
2. 不完全 temp file の検出
3. ref の検証
4. index の検証
5. audit の確認（best-effort）

読み取りコマンドは復旧を行わない。壊れた状態を検出した場合は警告し、`fsck` を案内する。

---

## 2. index.next

`lines/<id>/index.next` が存在する場合:

```text
if index.next.head == ref.head
   and index.next.index_generation == ref.generation:
    index.next -> index に atomic replace
else:
    index.next を破棄する
```

- 一致すれば、ref 更新後の index 適用が未完了だったので完了させる。
- 一致しなければ、ref 更新前に書かれた index.next なので破棄する。
- `index.next` の checksum が壊れている場合も破棄する。
- 破棄・適用は audit に記録する。

### 2.1 状態表

| Ref | Index | index.next | 復旧 |
|---|---|---|---|
| 旧 | 旧 | なし | 通常（`Nothing`） |
| 新 | 旧 | 新 | index.next を適用（`ApplyNext`） |
| 新 | 新 | なし | 通常（`Nothing`） |
| 旧 | 旧 | 新 | 未 commit の候補として破棄（`DiscardNext`） |
| 新 | 不一致 | 不一致 | index.next を破棄し、index を再構築（`DiscardNextAndRebuildIndex`） |
| 新 | なし | なし | index を再構築（`RebuildIndex`） |

この判定は `metro-core` の `recovery::decide` に実装し、単体テストで固定する。

> **2026-11-24 改訂（M-17 / M-27）:** 上表の
> 「新 / 不一致 / 不一致 → 再構築」と「新 / 不一致 / なし → 再構築」は廃止した。
> index が存在して ref と一致しない場合は **rebuild せず保持**し、
> `RebaseRequired` を返す（§2.2）。

### 2.2 非破壊の復旧（v1.1）

`index` が **存在する** のに ref と一致しない場合、HEAD からの rebuild は行わない。
rebuild すると staged 変更が無言で消えるため（push 着地後の `add` / `commit`）。

| Ref | Index | index.next | 復旧 |
|---|---|---|---|
| 新 | 一致 | 新 | `ApplyNext` |
| 旧 | 一致 | 新 | `DiscardNext` |
| 新 | 不一致 | 不一致 | `DiscardNextAndRebase`（next だけ破棄し、index は保持） |
| 新 | 不一致 | なし | `RebaseRequired`（index を保持） |
| 新 | なし | なし | `RebuildIndex`（失うものが無いので再構築） |
| 新 | なし | 不一致 | `DiscardNextAndRebuildIndex` |

- `RebaseRequired` は `CoreError::RebaseRequired` として返り、`add` / `commit` /
  `reset` / `checkout` / `merge` などの変更系コマンドを止める。
- index は削除しない。`head` / `index_generation` も書き換えない
  （`write_index_tx` は `written_at_ns` だけ更新する）。
- commit 時にも `index.head == ref.head && index.index_generation == ref.generation`
  を検査する。`recover_locked` の後で外部 push が入る窓（M-15）を塞ぐ。
- 明示的な復旧は `metro fsck --rebuild-index`（staged を破棄して HEAD から再構築）。
- 非破壊の復帰は `metro index rebase`（v1.2 追記）: base / index / HEAD の 3-way。
  conflict は `--ours` / `--theirs`、base を証明できない v1 index は `--from <commit>`。
  worktree は index と一致する path だけ更新し、unstaged edit は上書きしない。
- `fsck --rebuild-index` は staged を破棄する最後の手段として残る。
- 自動 rebuild は「index が無い」「index が壊れている」場合だけ。

### 2.3 HEAD が壊れた場合（unsafe 電源断、v1.3 追記）

unsafe の電源断では、ref が存在しない commit を指すこと、または ref ファイル自体が
切り詰められることがある。`recover_locked` は HEAD を読めないと `CorruptRef` で止まるため、
通常の `recover` / `reset --hard` では復旧できない。明示的な復旧コマンドを使う。

- `metro recover --list [--limit N] [--json]`:
  store 内の commit を時刻の新しい順に列挙する（現在の line のみ）。
  壊れた object は読み飛ばす。既定の表示数は 20。
- `metro recover --to <commit>`:
  指定 commit に ref と index を合わせる。**worktree は書き換えない**。
  ref ファイルが欠損・切り詰め・checksum 破損でも動作する（recovery は repo + line
  lock を保持するため、CAS ではなく ref を直接置換する）。
  差分は untracked / modified として残るので、`status` で確認し、必要なら
  `checkout --force` で同期する。引数なしの `recover` は ref を読むため、
  ref 破損時は `--to <commit>` を使う。
- 対象は commit のみ。tree などを指定すると `InvalidRevision`。
- 成功時は ref の generation を進め、index の base を target にする。
  監査ログ `recover.to` を残す。
- `recover --list` は全 object を走査するため、通常運用ではなく復旧専用。

> `recover --list` の時刻表示は 0.3.5 で修正済み（以前は 1970 年になっていた）。

- v1.1 以降、`recover --to` は staged 変更を target の tree に重ねて staged のまま保持する（worktree は変更しない）。

`recover --to` の後も、失われた tail の壊れた object が store に残るため、
`fsck` は error を返すことがある。これは HEAD から到達不能な object の破損であり、
復旧自体は完了している。`metro fsck --prune-corrupt` で削除できる（2/2 検証）。

- HEAD の tree から到達可能な object が壊れている場合、`fsck` は `corrupt_object` を
  報告するが、**unreachable には分類しない**（0.3.5 で修正）。`gc` / `prune` は削除しない。
  worktree が無事なら `checkout --force HEAD` で store を再構築できる。worktree も
  壊れている場合はバックアップや別 commit から復元する。
- `status` は worktree と index の比較であり、object store の全数検証はしない。
  ストアの破損検出は `fsck` の役割。

## 変更履歴（追記）

- 2026-11-24: v1.1 §2.2 に非破壊の復旧（`RebaseRequired`）を追記。M-17 / M-27。
- 2026-11-26: v1.2 §2.2 に `metro index rebase` と `--from` / `--ours` / `--theirs` を追記。
- 2026-11-28: v1.3 §2.3 に `recover --list` / `recover --to`（壊れた HEAD の復旧）を追記。

---

## 3. temp file

- `objects/tmp/` と `.metro/tmp/` の `*.tmp` を列挙する。
- 自動削除はしない。`fsck` が report する。
- `metro fsck --prune-temp` でのみ削除する。
- temp file は正しさに影響しない。object は最終パスに rename されたものだけが有効。

---

## 4. ref の検証

`refs/lines/<id>` を読む。

- magic / version / checksum / generation が不正 → `CorruptRef`。書き込みを拒否する。
- `head` がゼロ（unborn）なら OK。
- `head` が非ゼロなら、その object が存在し、type=commit であることを確認する。
- 存在しない / type が違う → `CorruptRepository`。書き込みを拒否し、`fsck` を案内する。
- ref の `generation` は単調増加。減少していたら `CorruptRef`。

---

## 5. index の検証

`lines/<id>/index` を読む。

- magic / version / checksum / entry_count / path / mode / blob_id を検証する。
- `blob_id` が存在しない場合、その entry は `MissingObject` として report する。
- `index` が壊れている場合:
  - 自動修復しない。
  - `metro fsck --rebuild-index` を案内する。
  - `--rebuild-index` は ref の tree から index を作り直す。staged 変更は失われる。
- `index.head` / `index_generation` が ref と一致しない場合:
  - 単一 writer では正常な状態（soft reset / crash 後）があり得る。
  - 拒否しない。`status` は entries と HEAD を比較する。
  - `fsck` は warning を出す。

---

## 6. fsck

`metro fsck` の検査項目:

1. すべての object の magic / type / version / payload_len / hash
2. object の展開サイズ上限
3. ref の magic / version / checksum / generation / head
4. ref → commit の存在と type
5. commit → tree / parents の存在と type
6. tree の name / mode / kind / 重複 / 深さ / path 長
7. tree の symlink 親子衝突
8. index の checksum / entry / blob_id
9. `index.next` の残骸
10. `objects/tmp/` / `tmp/` の temp file
11. 到達不能 object の report
12. audit の末尾が不完全でないか（plain append のため警告のみ）

`fsck` の終了コード:

| code | 意味 |
|---|---|
| 0 | 問題なし（unreachable object の report は警告） |
| 3 | 修復が必要な破損 |
| 4 | 読み取り不能・未対応 format |

`fsck` は破壊的修復を自動で行わない。

---

## 7. crash matrix

| crash 位置 | 状態 | 復旧 |
|---|---|---|
| init 途中 | config.toml なし | 再実行 |
| object 書き込み中 | temp file | `fsck` report。`--prune-temp` で削除 |
| object 書き込み後、ref 前 | orphan object | commit 未成立。`fsck` が unreachable を report |
| ref temp 書き込み中 | ref 不変 | temp を report。commit 未成立 |
| ref replace 後、index 前 | commit 成立、index.next あり | index.next を適用 |
| index 適用後、audit 前 | commit + index 成立、audit なし | audit は best-effort。warning |
| add の index 書き込み中 | index 旧 or 新 | `fsck` report。必要なら index rebuild |
| checkout 途中 | 部分 checkout、ref 不変 | `status` で確認し再実行。untracked は保持 |
| reset --soft の ref 後 | ref 新、index 旧 | index.next を適用 |
| reset --mixed の ref 後 | ref 新、index 旧 | index rebuild |

---

## 8. 手動修復

v0.1 で提供する修復コマンド:

```text
metro fsck
metro fsck --rebuild-index
metro fsck --prune-temp
```

- `--rebuild-index` は staged 変更を失う。実行前に確認する。
- `--prune-temp` は temp file のみ削除する。object / ref は削除しない。
- v0.1 は到達不能 object の削除（GC）を行わない。
- v0.1 は `unlock` を提供しない。writer lock は OS が解放する。

---

## 9. 監査ログ

- `audit/log.jsonl` は plain append。v0.1 では hash chain を持たない。
- 復旧の正しさは ref / index / object で決まる。audit は補助情報。
- 末尾の不完全レコードは警告する。自動 truncate しない。
- hash chain / rotation は v0.2。

---

## 10. v0.2 以降

- `transactions/` journal による複数操作の rollback / rollforward
- cross-repo recovery（branchline / sideline）
- hash-chain audit と anchored head
- GC と unreachable object の削除
- pack / chunk の復旧
- `reset --hard` の復旧
