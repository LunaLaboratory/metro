# metro TRANSACTIONS

- 版: 1.1
- 状態: 現行実装の commit point と障害時の扱いの規範
- 日付: 2026-11-30（初版 2026-11-02）
- 関連: `FORMAT.md`、`STORAGE.md`、`RECOVERY.md`

---

## 1. 原則

現行実装は複数ファイルの rollback を行わない。代わりに、次の性質で整合性を保つ。

1. **Object は immutable**。一度書けた object は変更しない。
2. **Object は content-addressed**。同じ内容は同じ ID になる。
3. **Ref 更新は単一ファイルの atomic replace**。これが commit point。
4. **Ref は存在しない object を指してはならない**。object を fsync してから ref を更新する。
5. **Index は再構築可能なキャッシュ**。失っても commit 済みデータは失われない。
6. **Untracked file は削除しない**。
7. **不完全な temp file は検出可能**。自動削除はしない。
8. **Rollback のための before-image は持たない**。失敗した操作は、ref が動いていなければ何も起きていない。

現行実装は `transactions/` ディレクトリを作らない。複数操作の journal は未実装（§8）。

---

## 2. Commit point

| 操作 | commit point | それ以前の失敗 | それ以後の失敗 |
|---|---|---|---|
| `init` | `config.toml` の atomic write | 再実行で作り直す | 既存 repo を検出して拒否 |
| `add` | index の atomic write | index は旧状態 | index は新状態。ref は不変 |
| `commit` | ref の atomic replace | 何も起きていない（orphan object は残る） | commit は成立。index を recovery で追従 |
| `reset --soft` | ref の atomic replace | ref は旧状態 | ref は新状態。index は次で追従 |
| `reset --mixed` | ref の atomic replace | ref は旧状態 | ref は新状態。index を rebuild |
| `reset --hard` | ref の atomic replace | ref は旧状態。worktree は部分更新 | ref は新状態。index を rename で追従 |
| `checkout` | なし（working tree のみ） | 部分 checkout。ref は不変 | 完了。ref は不変 |
| `fsck` | なし（読み取り） | - | - |

---

## 3. commit

### 3.1 手順

```text
1. index から tree を構築する
2. 必要な blob / tree / commit object を書く
3. 各 object を fsync し、親ディレクトリを fsync する
4. commit が参照する全 object の存在とハッシュを検証する
5. 新しい index（head = 新 commit、generation = ref.generation + 1）を
   .metro/lines/<id>/index.next に書く
6. index.next を fsync する
7. 新しい ref（head = 新 commit、generation = 旧 generation + 1）を
   同じディレクトリの temp に書き、fsync する
8. ref を atomic replace する   ← commit point
9. ref の親ディレクトリを fsync する
10. index.next を index に atomic replace する
11. index の親ディレクトリを fsync する
12. audit に append する（best-effort）
```

- 7 の ref 更新は、8 の replace が成功するまで可視化されない。
- 4 で object が欠けていれば commit を中止する。
- 10 で失敗しても commit は成立している。`index.next` を recovery が適用する。
- 12 の audit は正しさに不要。失敗しても commit は成立。

### 3.2 crash 時の状態

| crash 位置 | 状態 | 復旧 |
|---|---|---|
| 1-4 | ref 不変。orphan object / temp | `fsck` が report。commit は未成立 |
| 5-6 | index.next あり、ref 不変 | index が ref と一致すれば next を破棄。index も不一致なら next を破棄して `RebaseRequired` |
| 7-8 前 | ref temp あり、ref 不変 | temp を破棄。commit は未成立 |
| 8 後、10 前 | ref 更新済み、index.next あり | index.next を index に rename |
| 10 後、12 前 | commit + index 完了、audit なし | audit は best-effort。`fsck` が warning |
| 12 後 | 完了 | - |

- `index.next` が現在の ref と一致すれば適用（rename）する。
- 一致せず、現在の index が ref と一致する場合は next を破棄する（ref 更新前に書かれた next）。
- next も index も ref と一致しない場合は next を破棄し、**`RebaseRequired`** で停止する。
  自動で rebase / rebuild しない。`metro index rebase`（staged を載せ替える）または
  `metro fsck --rebuild-index`（staged を捨てる）を明示実行する。
- `index` が失われた場合、`fsck --rebuild-index` で ref から再構築する。commit 済みの内容は失われない。

---

## 4. add

```text
1. index を読む（壊れていれば fsck --rebuild-index を案内）
2. 指定 path の stat / hash を取り、entry を更新する
3. 新しい index を index に atomic write する（temp → fsync → rename）
4. 親ディレクトリを fsync する
```

- ref は変更しない。
- `add -A` は tracked path の削除だけを stage する。untracked file は stage しない。
- index の `head` / `index_generation` は現在の ref と一致していなければならない。
  不一致なら `RebaseRequired` で停止する（`metro index rebase` で解消）。
- crash 時は index が旧状態か新状態のどちらか。temp は `fsck --prune-temp` で掃除できる。

---

## 5. reset

### 5.1 --soft

```text
1. index.next に「新 head / 新 generation / 旧 entries」を書く
2. index.next を fsync する
3. 新しい ref を atomic replace（commit point。head = target、generation + 1）
4. index.next を index に rename する
```

- `status` は index の entries と新 HEAD を比較する。これが staged 変更になる。
- index の entries は失われない。
- crash 後は index.next を recovery が適用する。

### 5.2 --mixed

```text
1. target の tree から index を再構築する
2. index.next に「新 head / 新 generation / 新 entries」を書く
3. index.next を fsync する
4. 新しい ref を atomic replace（commit point。head = target、generation + 1）
5. index.next を index に rename する
```

- working tree は変更しない。staged 変更は失われるが、working tree の変更は残る。

### 5.3 --hard

```text
1. target の tree から index / worktree を構築する
2. index.next に「新 head / 新 generation / 新 entries」を書く
3. target の tree を worktree に反映する
4. 新しい ref を atomic replace（commit point。head = target、generation + 1）
5. index.next を index に rename する
```

- tracked file の dirty 変更は上書きする（明示的な破壊操作）。untracked / ignored file は
  削除しない。
- merge 中は拒否する。先に `metro merge --abort` が必要。
- index 書き込み後、ref 更新前に crash した場合、HEAD は旧状態で worktree だけが新しい。
  `recover` が未適用の `index.next` を破棄し、再実行で完了する。
- 旧世代のドキュメントにある「`--hard` は v0.1 では提供しない」は現在は該当しない。

---

## 6. checkout

- ref は変更しない。
- tree の entry を working tree に書く。
- 書き込みは file ごとに temp → replace。
- 削除してよいのは、更新前の index に tracked として存在し、更新後の tree に存在しない path だけ。
- untracked file は削除しない。
- 更新対象の tracked file が working tree で変更されている場合は拒否する。
- 途中で失敗した場合、部分 checkout のまま残る。ref は不変。`status` で差分を確認し、再実行する。
- `.metro` 配下には書き込まない。

---

## 7. init

```text
1. .metro/ とサブディレクトリを作る
2. objects/, objects/tmp/, lines/<id>/, refs/lines/, locks/, audit/ を作る
3. config.toml を最後に atomic write する
4. 空の index v2 と unborn ref（head = 0）を書く
5. write.lock / per-line lock は最初のロック取得時に作られる（init では作らない）
```

- `config.toml` が存在するディレクトリで `init` した場合は拒否する。
- 途中で失敗した場合、`config.toml` がなければ再実行できる。
- `config.toml` が存在すれば初期化済みとみなす。

---

## 8. 未実装（backlog）

以下は 2026-11-30 時点で未実装。

- 複数操作の journal（`transactions/`）と before-image / rollback
- cross-repo transaction（branchline / sideline の coordinator）
- pack / chunk の transaction
- owner / policy / signature の検証トランザクション

`reset --hard` と GC は実装済み。`reset --hard` の手順は §5.3、GC は `GC.md` を参照。
addon の `repo.apply` は独自の `applying` marker と backup で rollback する（`ADDON-V2.md`）。
