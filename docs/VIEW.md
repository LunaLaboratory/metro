# view / pinned 仕様（D22）

- 状態: 実装済み（2026-11-16）
- 関連: `DECISIONS.md` D22 / `GC.md`（root 集合）/ `REMOTE.md`

---

## 1. view（sparse materialization）

view は **worktree に materialize する tracked path の範囲**を決める。
HEAD・index・履歴・ref・remote tracking ref は変更しない。

### 保存

```toml
# .metro/views/docs.toml
version = 1
name = "docs"
paths = ["docs", "README.md"]
```

- 有効な view 名は `.metro/view`（1 行）に保存する。`view clear` で削除。
- path はリポジトリ相対の正規化済み。重複は除去、空集合は拒否、`..` / 絶対パスは拒否。
- 書き込みは temp + atomic replace。壊れた定義・不正な定義は操作を中止し、既存 view を壊さない。
- 有効 view の定義が無い場合は **エラー**（壊れた view でファイルを隠さない）。

### 一致規則

`path == prefix` または `path.starts_with(prefix + "/")`。最長一致のような優先順位はなく、
いずれかに一致すれば view 内。

### status

| 対象 | 扱い |
|---|---|
| view 内 tracked | 通常どおり modified / deleted を検出 |
| view 外 tracked | **未 materialize**。存在しなくても削除と判定しない |
| view 内 untracked | 通常どおり表示 |
| view 外 untracked | 表示しない（保持する） |
| staged（HEAD vs index） | view に関係なく全件表示 |

index は全ツリーのまま。view に合わせて index を削らない。

### 操作

| 操作 | 挙動 |
|---|---|
| `view apply <name>` | view 内で**存在しない** tracked file を index から materialize。既存ファイルは上書きしない。HEAD / index 不変 |
| `view clear` | 全 tracked file のうち存在しないものを materialize し、有効 view を削除 |
| `view set/add` | 定義のみ。worktree は触らない |
| `view delete <name>` | 有効中の view は削除できない |
| `checkout` / `checkout --force` | view 外の entry は書かない。view 外の削除もしない。index は全件（view 外は stat 無しの entry を保持） |
| `reset --hard` | 同上。view 内だけ書き換え |
| `merge` | merge 中は view 変更を拒否。clean な結果は view 外を書かない。conflict path は view に含めないと編集できない（`view add` → `view apply`） |
| `add -A` | view 外の entry を暗黙に削除しない（未 materialize のため） |
| `commit` | index 全件（view 外も含む） |

### 非破壊性

- view 切替で既存ファイルを削除しない。view 外に出た tracked file は残ってよい（status では無視）。
- untracked / ignored は常に保持。
- 明示的な `view clean`（未実装）を将来追加できる。

## 2. pinned（GC 保持根）

pinned は **object を指す不変の名前付きポインタ**。ref ではない。

```toml
# .metro/pins.toml
[pin.base]
id = "6f1c..."      # ObjectId hex
kind = "commit"     # commit | tree | blob | chunklist（情報。GC は型で辿る）
```

- `pin add <name> <rev|id>`: 既存 object のみ。同じ名前の追加は拒否（実質 immutable）。
- `pin remove <name>` / `pin list` / `pin show <name>`。
- fetch / pull / push で自動更新しない。remote tracking ref と独立。
- 到達可能性は既存の `meta_roots` → `walk` に `RootKind::Pin` として統合する。
  - commit: 親・tree・blob・chunklist・chunk
  - tree: 配下全部
  - blob: 本体
  - chunklist: chunk
- 参照先が存在しない pin は **GC fail closed**（`gc` は分析エラーで中止、`fsck` は error）。
- pin の追加・削除は repo-wide lock を取る。`gc` も同じ lock 下で root snapshot を作るため、
  保持判定と削除が競合しない。
- 名前: 英数字と `._-`、64 文字以内。
