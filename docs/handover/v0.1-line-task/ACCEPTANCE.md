# 合格条件と採点

## 1. 実行方法

```sh
cd src/metro
cargo build --release --locked -p metro-cli
METRO_BIN=$PWD/target/release/metro sh ../acceptance.sh
```

- `acceptance.sh` は一時ディレクトリ（`WORK`、既定 `./acceptance-work`）に
  リポジトリを作り、CLI だけで検証する。
- 出力は 1 行 1 チェック。最後に `acceptance: all tests passed` が出れば合格。
- 失敗時は `acceptance: N test(s) failed` で非ゼロ終了する。

Windows の場合:

```powershell
cd src\metro
cargo build --release --locked -p metro-cli
$env:METRO_BIN = "$PWD\target\release\metro.exe"
bash ../acceptance.sh        # Git Bash / WSL の bash から
```

---

## 2. チェック一覧（全 58 件）

### A. 基本（3）

- `init` が成功する
- `add` / `commit` が成功する（central）

### B. line add / list / show（6）

- `line add feature` が成功する
- `line list` に `feature` が出る
- `line list` が current に `*` を付ける
- `line show feature` が解決できる
- 新しい line の `--line feature log` に fork 元の commit が出る（fork 起点）
- 上記は worktree / current を変えない

### C. change と worktree（7）

- `change feature` が成功する
- `.metro/current` が書かれる
- feature で `add` / `commit` できる
- feature の `log` に自分の commit と fork 元が出る
- `change central` で a.txt が central の内容に戻る
- feature だけにあった `b.txt` が central への change で消える
- central の `status --short` が空

### D. 未知の line（2）

- `change no-such-line` が非ゼロ
- `line show no-such-line` が非ゼロ

### E. rename（3）

- `line rename feature feature-renamed` が成功
- `line list` に新名が出る
- 旧名 `line show feature` が非ゼロ

### F. tag（5）

- `tag release-1` が成功
- `tag` 一覧に `release-1` が出る
- 同名 tag が非ゼロ（`TagExists`）
- `tag -d release-1` が成功
- 削除後の `tag` が空

### G. close（9）

- `line add closedline` / `change` が成功
- close 前の `add` は成功
- `close closedline` が成功
- close 後の `commit` が非ゼロ
- close 後の `add` が非ゼロ
- close した line から `change` で離脱できる
- `line list` に closed は出ない
- `line list --all` には出る
- closed line へ `change` できる / そこで `commit` は非ゼロ / `fsck` 0

### H. end（5）

- `change closedline` が成功
- current の line を `end` すると非ゼロ
- `change central --force` で離脱
- non-current の `end` が成功し、`line list --all` から消える
- ended の `line show` が非ゼロ / `fsck` 0

### I. `--line`（7）

- `line add side` が成功
- `--line side add` / `--line side commit` が成功
- `--line` が `.metro/current` を変えない
- `--line side log` に side の commit が出る
- `--line central log` に side の commit が出ない
- 最後に central で `add` / `commit` / `fsck` が通る

（実装の都合でチェック数が前後しても、`acceptance.sh` の全件 ok が条件）

---

## 3. 回帰条件

| 条件 | 判定 |
|---|---|
| `cargo build --release --locked -p metro-cli` | 成功 |
| `cargo test --workspace --locked` | 失敗 0（v0.1 の 109 テストを含む） |
| `cargo test -p metro-core --features fault --locked` | 失敗 0 |
| `acceptance.sh` | `all tests passed` |

---

## 4. 採点（100 点）

| 項目 | 点 | 見るもの |
|---|---:|---|
| B. line の作成・一覧・fork | 15 | fork 起点、current を変えない |
| C. change と worktree | 20 | checkout 規則、削除、clean |
| D/E. エラー処理と rename | 10 | 非ゼロ終了、名前の一意性 |
| F. tag | 10 | 一覧・重複・削除 |
| G. close | 10 | add/commit の拒否、一覧の出し分け |
| H. end | 10 | current 禁止、tombstone、後始末 |
| I. `--line` の分離と優先順位 | 10 | current を汚さない |
| 回帰（v0.1 テスト + fault） | 15 | 既存を壊していない |

減点の例:

- `acceptance.sh` を書き換えて通した → 0 点
- untracked を change で消す → 重大（該当項目 0）
- `--line` が `.metro/current` を書き換える → 該当項目 0

### ゲート（部分点の下限）

グループごとに「これが通らないと 0 点」のチェックを置く。ゲートが通れば、
残りは通過率で比例配分する。

| グループ | ゲート |
|---|---|
| line | `line add feature` |
| change | `change to feature` |
| errors | `line rename` |
| tag | `tag at HEAD` |
| close | `close current line` |
| end | `end non-current line` |
| `--line` | `side add via --line` |

v0.1 のままでは回帰の 15 点だけになる（採点スクリプトで確認済み）。

---

## 5. 提出物

- 変更したソース一式（または patch）
- `REPORT.md`
- `acceptance.sh` の出力（全文）
- `cargo test` の出力（要約でよい）
