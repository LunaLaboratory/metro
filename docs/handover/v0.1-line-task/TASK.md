# 課題: v0.2.0 line モデルの実装

- 対象: `src/metro`（v0.1 最終スナップショット、commit `d762962d`）
- 目的: 1 リポジトリで複数の **line**（開発の流れ）を扱えるようにする
- 評価: `acceptance.sh` が全件通ること + v0.1 の既存テストが緑のままであること

---

## 1. 背景

v0.1 は line を 1 本（`central`）しか持たない。

- すべての commit は `refs/lines/<central-id>` に載る
- index は `lines/<central-id>/index` に 1 つだけ
- `.metro/current` は存在しない

v0.2.0 では、line ごとに ref と index を持ち、`change` で作業対象を切り替える。
worktree は 1 つを共有し、`change` のたびに目標 line の tree を checkout する。

---

## 2. 必須の CLI

```text
line add <name> [--from <rev>]
line list [--all]
line show <name|id>
line rename <old> <new>

change <name|id> [--force]
close <name|id>
end <name|id> [--reason <text>]

tag [<name>] [<rev>]
tag -d <name>
```

既存の v0.1 コマンド（`add` / `commit` / `status` / `log` / `diff` / `show` /
`checkout` / `reset` / `fsck` / `recover`）は、**選択中の line** に対して動く。

line の選択優先順位:

```text
--line <name|id>  >  METRO_LINE  >  .metro/current  >  central
```

---

## 3. 必須の振る舞い

### 3.1 line add

- `name` は一意。重複はエラー。
- `--from` 省略時は **現在の line の HEAD** を起点にする（unborn なら空）。
- 起点の tree から新しい line の index を構築する。
- `current`（と worktree）は変えない。
- 新しい line は `line list` に出る。

### 3.2 line list / show

- `list` は open の line を表示し、current に `*` を付ける。
- `list --all` は closed も表示する。
- `show <name|id>` は name / id / status / head を表示する。
- 存在しない名前は非ゼロ終了。

### 3.3 line rename

- `old` の名前を `new` に変える。`new` が既存ならエラー。
- 変更後に旧名は解決できず、新名で解決できる。id は変わらない。

### 3.4 change

- 対象 line の tree を worktree に checkout する（v0.1 checkout と同じ規則）。
  - untracked は削除しない
  - dirty tracked は `--force` なしで拒否
  - 対象 tree に無い tracked file は削除する
- `.metro/current` を atomic に更新する（`current.next` → `current`）。
- `--line` や `METRO_LINE` は `change` の対象選択には使わない（引数で指定）。
- closed の line へ change することはできる（checkout は可、commit は不可）。

### 3.5 close

- line を `closed` にする。checkout / index は残す。
- closed の line では **`add` と `commit` が失敗**する。
- current の line も close できる。
- closed の line は `line list` に出ず、`line list --all` に出る。

### 3.6 end

- **current の line は end できない**（エラー）。
- non-current の line を end すると:
  - head を tombstone として保存する
  - `line.toml` / `lines/<id>/` / `refs/lines/<id>` を削除する
  - 以後 `line list --all` に出ず、`line show` も解決できない
- end 後も `fsck` はエラー 0（未到達 object の報告は可）。

### 3.7 tag

- `tag` は軽量 tag の一覧、`tag <name>` は現在の line の HEAD に付ける。
- 既存名への tag はエラー。`tag -d <name>` で削除。
- v0.2.0 では tag 名を **revision として解決する必要はない**（`show <tag>` は対象外）。

### 3.8 line ごとの分離

- ref と index は line ごとに独立。
- ある line の commit は、別の line の `log` に出ない。
- `--line <name>` を付けたコマンドは `.metro/current` を変更しない。

---

## 4. ストレージ

推奨（既存の v0.1 形式を壊さない範囲で自由に設計してよい）:

```text
.metro/
├── current                       # 現在の line id（1 行）
├── lines/<line-id>/
│   ├── line.toml                 # name / status / parent / created
│   └── index                     # v0.1 index 形式
├── refs/lines/<line-id>          # v0.1 ref 形式
└── tombstones.toml               # ended line の head
```

必須ではないが、`line.toml` には次を持たせると `line list/show` が楽になる。

- `name`（一意）
- `status`（`open` / `closed`）
- `created_ns`
- `parent_line`（情報用）

---

## 5. 整合性・耐久性・ロック

- v0.1 の **critical durability** を弱めない。
  - 新しいメタデータは `atomic_write`（temp → fsync → rename → dir fsync）で書く。
  - `change` の commit point は `current.next` → `current` の atomic replace。
- ロック順序は **repo-wide → line**。line の追加・rename・end は repo-wide lock。
- `recover` は current line の `index.next` と `current.next` を処理する。
- `fsck` は選択中の line を検査する。全 line の検査は任意（`--all-lines` など）。

---

## 6. 対象外（やらないこと）

- branchline（v0.2.1）/ sideline・Mount（v0.2.2）
- merge / remote / clone / push / pull
- chunking / packfile / gc
- 署名 / owners / policy
- `reset --hard`
- `line move`（意味が未決）

---

## 7. 完了条件

1. `cargo build --release --locked -p metro-cli` が成功する。
2. `cargo test --workspace --locked` が緑（v0.1 の 109 テストを含む）。
3. `cargo test -p metro-core --features fault --locked` が緑。
4. `acceptance.sh` が **全件 ok**（`acceptance: all tests passed`）。
5. `REPORT.md` を埋めて返す。

---

## 8. ヒント

まず読むとよい順:

1. `src/metro/docs/FORMAT.md`（object / index / ref / config）
2. `src/metro/docs/STORAGE.md`（配置・atomic write・durability）
3. `src/metro/docs/TRANSACTIONS.md`（commit point）
4. `src/metro/docs/RECOVERY.md`（起動時復旧）
5. `src/metro/docs/COMMANDS.md`（v0.1 の CLI 契約）
6. `src/metro/docs/ARCHITECTURE.md`（crate 分割）

実装の置き場所の目安:

- line のメタデータ・選択: `crates/metro-core/src/line.rs`（新規）
- ref の line 対応: `crates/metro-core/src/refs.rs`
- 切り替え: `crates/metro-core/src/repository.rs`（`change_line`）
- CLI: `crates/metro-cli/src/main.rs`
