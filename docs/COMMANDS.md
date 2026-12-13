# metro v0.1 COMMANDS

- 版: 1.0-draft
- 状態: v0.1 の CLI 契約
- 日付: 2026-11-02
- 関連: `FORMAT.md`、`STORAGE.md`、`TRANSACTIONS.md`、`RECOVERY.md`

---

## 1. v0.1 の範囲

v0.1 は **単一 line（central）** のローカル VCS。

```text
metro init
metro add <path>...
metro add -A
metro commit -m <msg>
metro status [--short] [--json]
metro log [-n <count>] [--oneline]
metro diff [--staged] [<rev>] [<rev1> <rev2>] [-- <path>]
metro show <rev>
metro checkout <rev>
metro reset --soft|--mixed <rev>
metro fsck [--rebuild-index] [--prune-temp]
metro recover
```

v0.1 に含めない:

- `tag` / `line` / `change` / `end` / `close` / `branchline` / `sideline`
- `merge` / `remote` / `clone` / `push` / `pull`
- `reset --hard`
- `key` / `verify` / `owners` / `policy`
- `gc`
- `shell-init`
- `view` / `pinned`

---

## 2. グローバルオプション

- `--repo <path>`: リポジトリを明示する。省略時は cwd から `.metro` を探す。
- `--json`: 成功時の stdout を JSON にする。
- `--quiet`: 進捗・装飾を抑制する。
- `--no-color`: 色を無効にする。
- `--lock-timeout <sec>`: writer lock の待ち時間（既定 5 秒）。
- `-v`, `-vv`: ログレベル。

argv は UTF-8 のみ。非 UTF-8 の引数は `UnsupportedPathEncoding`（exit 1）で拒否する（v0.1.x、2026-11-06）。

v0.1 は単一 line なので `--line` は提供しない。`central` は暗黙。

---

## 3. リポジトリ解決

1. `--repo <path>` があれば、その path の `.metro` を使う。
2. なければ cwd から親方向に `.metro` を探す。
3. 見つからなければ `RepositoryNotFound`。

- `.metro` が見つかったディレクトリを repo root とする。
- v0.1 は repo root が central の checkout。
- 環境変数 `METRO_LINE` は v0.1 では使わない。

---

## 4. Revision grammar

v0.1 の `<rev>`:

| 表記 | 意味 |
|---|---|
| `HEAD` または `@` | 現在の ref head |
| `b3:<64 hex>` | 完全な ObjectId |
| `<64 hex>` | 完全な ObjectId（`b3:` 省略） |
| `<8..63 hex>` | 省略 ID。一意に解決できなければ `AmbiguousRevision` |

- tag / `line@rev` / `^` / `~` / `:path` は v0.2。
- 省略 ID は commit だけでなく tree / blob にも適用する。`show` で使う。
- `HEAD` が unborn の場合、`HEAD` を要求する操作は `UnbornHead`。

---

## 5. コマンド

### 5.1 init

```text
metro init [<dir>]
```

- `<dir>` 省略時は cwd。
- `.metro/config.toml` が存在すれば拒否。
- 既存の非空ディレクトリでも、`.metro` がなければ初期化できる。
- 初期 ref は unborn。初期 commit は作らない。

### 5.2 add

```text
metro add <path>...
metro add -f|--force <path>...
metro add -A
```

- `<path>` は file / directory。directory は再帰。
- `.git` と `.metro*` は常に無視する（`--force` でも追加できない）。
- `.gitignore` と `.metroignore` を各ディレクトリで読む。`.metroignore` は
  同じディレクトリの `.gitignore` より優先する。深いディレクトリの規則が優先。
- 無視された untracked file は `add <dir>` / `add .` では stage しない。
  明示的に file を指定した場合はエラーにし、`-f` / `--force` で追加できる。
- 既に tracked の file は、後から ignore 規則に一致しても stage できる。
- `.metroignore` 自身は `.metro*` 予約名のため commit できない（ローカル設定）。
- symlink / junction / reparse point は保存しない。`add <dir>` では警告して skip し、
  1 本の link でディレクトリ全体が失敗しない。明示指定した symlink はエラー。
- case-insensitive FS（Windows / macOS）では実ファイルの case を index に採用する。
  `add -A` は case-only rename を削除 + 追加として stage する。
- untracked file を index に追加する。
- tracked file の変更を stage する。
- `-A` は tracked file の削除も stage する。untracked file は stage しない。
- 削除を stage するのは `-A` のみ。`add <path>` で存在しない path を指定した場合はエラー。
- index は atomic write。ref は変更しない。

### 5.3 commit

```text
metro commit -m <msg>
```

- index を tree に変換し、ref の head を親とする commit を作る。
- index が空で HEAD が unborn なら `NothingToCommit`。
- HEAD がある場合、index が空なら空 tree の commit を許可する（全ファイル削除を commit できる）。
- `-m` は必須。editor は v0.2。
- message は UTF-8、1 MiB 以下。
- author / committer は `config.toml` の `[user]`。未設定なら `UserNotConfigured`。
- commit point は ref の atomic replace。
- 成功時: `[central <short-id>] <subject>`。
- commit 後の index 更新は `TRANSACTIONS.md` §3。

### 5.4 status

```text
metro status [--short] [--json]
```

- index と HEAD tree を比較 → staged。
- working tree と index を比較 → unstaged。
- working tree の untracked を列挙。
- ignore された untracked file は `untracked` に出さない。tracked file は
  ignore 規則に一致しても表示する。
- `--short`: 1 行 1 entry。
- `--json`: 下記スキーマ。

```json
{
  "line": "central",
  "head": "b3:...",
  "staged": [{"path": "a.txt", "status": "modified"}],
  "unstaged": [{"path": "b.txt", "status": "modified"}],
  "untracked": ["c.txt"]
}
```

- status は読み取り専用。ref / index を変更しない。
- index が壊れている場合は `CorruptIndex` を返し、`fsck --rebuild-index` を案内する。

### 5.5 log

```text
metro log [-n <count>] [--oneline]
```

- ref head から親を辿る。
- **topological order**。同時刻は ObjectId の昇順で tie-break。
- `-n` の既定は 20。
- `--oneline`: `<short-id> <subject>`。
- v0.1 は merge がないため、実質は線形。

### 5.6 diff

```text
metro diff
metro diff --staged [<rev>]   # <rev> を指定すると <rev> → index の差分
metro diff <rev>
metro diff <rev1> <rev2>
metro diff [--staged] [<rev>] -- <path>...
```

- `metro diff`: working tree vs index。
- `--staged`: index vs HEAD。
- `<rev>`: working tree vs rev。
- `<rev1> <rev2>`: 2 rev の比較。
- `-- <path>`: path で絞る。
- text は unified diff、context 3。
- 先頭 8000 bytes に NUL があれば binary として `Binary files differ`。
- 不正 UTF-8 は binary 扱い。
- rename detection は v0.2。

### 5.7 show

```text
metro show <rev>
```

- commit: id / parents / author / committer / message / tree。
- tree: entry 一覧。
- blob: 内容（binary はサイズと hash のみ）。
- 省略 ID の解決は §4。

### 5.8 checkout

```text
metro checkout [--force] <rev>
```

- 単一 line の working tree と index を `<rev>` の tree に更新する。
- ref は変更しない（detached 状態は作らない）。
- staged 変更（index と HEAD の差）がある場合は `StagedChanges` で拒否する（2026-11-04 決定 D3）。`reset --mixed HEAD` で解消してから再実行する。
- 更新対象の tracked file が working tree で変更されている場合は `DirtyWorktree` で拒否する。
- `--force` は staged / dirty な tracked file を明示的に上書きする（決定 D3a）。**untracked file は削除も上書きもしない**。未追跡の同名 file がある場合は `--force` でも `UntrackedConflict` で拒否する。
- untracked file は削除しない。
- 削除してよいのは、更新前の index に tracked として存在し、更新後の tree に存在しない path だけ。
- `--hard` は提供しない。

### 5.9 reset

```text
metro reset --soft <rev>
metro reset --mixed <rev>
```

- `--soft`: ref を `<rev>` に移動。index entries はそのまま。
- `--mixed`: ref を `<rev>` に移動し、index を `<rev>` の tree から再構築。
- `--hard` は v0.1 では提供しない。
- working tree は変更しない。
- commit point は ref の atomic replace。

### 5.10 fsck

```text
metro fsck
metro fsck --rebuild-index
metro fsck --prune-temp
```

- 読み取り専用。`--rebuild-index` / `--prune-temp` のみ書き込む。
- 検査項目は `RECOVERY.md` §6。
- 破損があれば exit 3。
- 到達不能 object は report のみ。削除しない。
- `--prune-corrupt [--dry-run]`（2026-11-28 追記、1.0.0 で実装済み）
  到達不能で壊れた loose object のみ削除する。到達可能な破損、pack 内の破損、
  I/O 不明の object は削除せず、拒否または報告する。

### 5.11 recover

```text
metro recover
```

- writer lock の下で `index.next` の apply / discard、index の再構築を行う。
- `fsck` の警告から案内される復旧コマンド。

> **2026-11-28 追記**: `metro recover --list [--limit N]` と
> `metro recover --to <commit>` は実装済み。HEAD が存在しない object を指す
> unsafe 電源断の復旧用。詳細は `RECOVERY.md` §2.3。

---

## 6. 終了コード

| exit | 意味 | 例 |
|---:|---|---|
| 0 | 成功 | 通常完了 |
| 1 | 一般エラー | 運用失敗、`RebaseRequired`、`DirtyWorktree`、addon 実行失敗 |
| 2 | usage | 未知の flag、引数不足 |
| 3 | 整合性エラー | 破損 ref / index / object、format 破損 |
| 4 | retryable / 未対応 format | `LockBusy`、`RefConflict`、`UnsupportedFormat` |

- 5 以降は使わない（policy 用のコードは無い）。
- `UnsupportedFormat` は整合性エラーでもあるが、exit 4 が優先される。
- 実装: `crates/metro-core/src/error.rs` の `is_retryable` / `is_unsupported` / `is_integrity`、
  `crates/metro-cli/src/main.rs` の `CliError::exit_code`。
- `--json` のエラーは stderr に `{"error":{"code":"...","message":"...","retryable":false}}`。
  `code` は `usage` / `error` / `retryable` / `corrupt_repository` / `addon` のいずれか。

---

## 7. JSON スキーマ

### status

```json
{"line":"central","head":"b3:...","staged":[],"unstaged":[],"untracked":[]}
```

### log

```json
{"commits":[{"id":"b3:...","parents":[],"author":{"name":"...","email":"..."},"committer":{"name":"...","email":"..."},"message":"...","tree":"b3:..."}]}
```

### show

```json
{"type":"commit","id":"b3:...","parents":[],"tree":"b3:...","author":{},"committer":{},"message":"..."}
```

### fsck

```json
{"ok":false,"errors":[{"code":"missing_object","path":"objects/...","message":"..."}],"warnings":[],"unreachable":[]}
```

---

## 8. データ安全の約束

1. untracked file を暗黙に削除しない。
2. checkout は tracked file の削除だけを行う。
3. tracked file の local 変更を上書きしない。
4. `.metro` 配下を working tree の entry として扱わない。
5. symlink の親子衝突を拒否する。
6. writer lock は persistent file で、OS が解放する。stale lock を理由に手動削除を要求しない。
7. 不明な format / version / kind は拒否する。

---

## 9. v0.1 以降の履歴

以下は v0.1 時点のロードマップ。現在の実装状況:

- 実装済み: `tag` / `line` / `change` / `end` / `close` / branchline / sideline /
  `merge` / `remote` / `reset --hard` / `key` / `verify` / `gc` / `view` / `pin` /
  `addon` 一式。
- 未実装: `owners` / `policy`（commit に埋め込まない）、設定コンパイラ
  （現行は `config.toml` を直接使う）。
- editor 連携は `shell-init` と `$EDITOR` のみ。

---

## 10. 実装ノート（2026-11-03 時点）

- 短縮 ID は **8 文字以上**。`log --oneline` / `commit` の表示も 8 文字。
- `add .` は repo root 全体の再帰。`add <dir>` も再帰。
- `add -A` は tracked の変更・削除のみ。untracked は追加しない。
- `checkout` は working tree と index を更新し、ref は動かさない。
- `reset --soft` / `--mixed` は ref を動かし、`index.next` で index を追従させる。
- `fsck --rebuild-index` は staged 変更を捨てる。
- symlink は stage / checkout ともに拒否する（`SymlinkUnsupported`）。
- commit の `tz_offset_min` は現状 `0`（UTC 表示）。ローカル TZ の取得は未実装。
- `file_id` は現状ゼロ。stat cache の最適化は未実装。
- `status` は毎回 working tree をハッシュするため、大規模 repo では遅い。

---

## 11. addon（v0.3 / D23 P3）

```text
metro addon build <dir> --key <id> --out <file>
metro addon install <file> [--update] [--force]
metro addon list [--all] [--json]
metro addon show <name>
metro addon verify <name|file>
metro addon remove <name> [--force]
metro addon run <name> [--json] [-- <args>...]
metro addon cache list [--json]
metro addon cache load <file> [--json]
metro addon cache unload <name[@version]|digest> [--json]
metro addon cache prune [--max-mib N] [--json]
metro addon cache clear [--json]
metro addon cache reflash <name[@version|@latest]> [--json]
```

- `.maps` を主形式とする。data package は `[addon]` を持たない `.maps`、addon は `[addon]` を持つ `.maps`。
- `addon install/build/show/verify/remove` は共通の package 実装を使う。
  `pkg` コマンドは提供しない。旧 script は `addon` に移行する。
- `addon list` は既定で addon のみ、`--all` で data package も `kind` 付きで出す。

- `addon cache load` は archive を署名・trust・digest・compat まで検証してから
  `.metro/cache/addons/<archive-digest>/` に展開する。reflash の cache 置換も同じ entry を使う。
- `addon cache list` は name / version / archive digest / source を出す。
- `addon cache unload` は `name` / `name@version` / archive digest を受け付ける。
  `name` だけならその addon の全 cache entry を削除する。
- `addon cache prune` は `last_used_ns` → `cached_ns` → digest の順で LRU 削除する。
  既定上限は 256 MiB。
- `addon cache reflash <name[@version|@latest]>` は device cache
  (`global index` / `addons/<name>/index.json`) から archive URL と checksum を確定する。
  既定は cache-only で、fetch は行わない。
- `addon cache reflash --fetch` は公式 site から per-addon index を取得して cache に保存し、
  archive を HTTPS で取得する。timeout 30s、redirect なし、64 MiB 上限。
  取得 bytes は index の BLAKE3 と照合してから通常の検証に進む。
- `addon run <name>` は installed を優先し、無ければ cache を解決する。
  `name@version` の exact 指定、`name@latest` の latest 指定に対応する。
  cache entry は実行前に digest / 署名 / trust / revoke / compat / 依存を再検証する。

- `addon list` は install 済み package のうち `[addon]` を持つものだけを出す。
  出力: name / version / api / permissions / entry の platform 一覧。
- `addon run` は次を順に検査する:
  1. package が `[addon]` を持つ（data package は拒否）
  2. `addon.api` が実装版（1）と一致
  3. installed または cache の tree を digest / 署名 / trust / revoke / compat / 依存で再検証
  4. `addon.entry` から実行 platform の entry を選ぶ（`any` を fallback）
  5. entry が package 内の通常ファイルであること（正規化・canonical 化）
  6. manifest の permission を超える method 呼び出しを `PERMISSION_DENIED` で拒否
- 実行環境: 作業ディレクトリは空の一時ディレクトリ、環境変数は `METRO_ADDON_API`
  （`1` / `2`）/ `METRO_ADDON_PROTOCOL` / `METRO_REPO_ROOT` / `METRO_ADDON_CAPABILITIES`
  （grant 済みのみ、comma-separated）/ `METRO_ADDON_STAGING`（write 時のみ）と OS の最小変数のみ。
  `PATH` は渡さない。
- `runtime = "exec"`: entry を直接起動。Unix では実行ビットを付ける。
- `runtime = "node"`: Metro が device config の `node.path`、`METRO_NODE`、`PATH` の順で
  `node` を解決して entry を起動する。設定パスが無効なら PATH へ fallback しない。
  device config の場所と `cache.addons_max_mib` は `PACKAGE.md` §11.7 を参照。
- stdout は Timetable の JSONL 専用。stderr は診断として扱い、失敗時はエラーへ含める。
- 終了コードが 0 以外、または shutdown timeout（2 秒）で kill した場合は失敗。
- `-- <args>...` はプロセスの引数ではなく `addon.run.params.args` として渡す。

### 11.1 manifest = 2 / capability（D32 A1）

```text
metro addon install <file> [--grant <caps> | --no-grant] [--yes]
metro addon grant <name> --capabilities <list>
metro addon revoke <name> [--capability <name>]
```

- `manifest = 2` / `addon.api = 2` は `[addon.capabilities] allow = [...]` を使う。
  `permissions` との併記は検証エラー。
- capability: `worktree.write` / `worktree.delete` / `repo.stage` / `repo.commit`。
  `repo.ref` / `repo.gc` / `net` は予約（未実装）でエラー。
- grant は package の digest / version / key_id、repo line、OS user、device installation に束縛する。
  一致しない grant は `stale`、明示 revoke は `revoked`、壊れた grant ファイルは `unknown` として
  write を拒否する。
- `addon install` は capability がある場合、対話 TTY なら同意を求める。非対話では
  `--grant` か `--no-grant` が必須。`--yes` は grant を付与しない。
- 実行時は `METRO_ADDON_API` / `METRO_ADDON_CAPABILITIES` / `METRO_ADDON_STAGING` を渡す。
  `api = 2` の read は暗黙に許可。write は grant された capability のみ。
- `repo.commit` は official native profile（D31）実装まで grant を拒否する。

### 11.2 `repo.apply` / rollback（D32 A2–A3）

```text
metro addon apply --rollback <txid>
```

- `repo.apply` は `changes`（put / delete / rename）、`stage`、`commit` を 1 要求で適用する。
  capability は put/rename=`worktree.write`、delete=`worktree.delete`、stage=`repo.stage`、
  commit=`repo.commit`。1 つでも未 grant なら全体を拒否する。
- 対象 path に unstaged / untracked があれば全体を拒否（`WORKTREE_DIRTY`）。
- 旧内容を `.metro/addons/apply/<txid>/backup/` に退避し、marker を先に書く。
  crash 後は `addon apply --rollback <txid>` で worktree を復元できる。
- staging は addon の private dir。symlink / 特殊 file / 64 MiB per file / 256 MiB per request /
  traversal を拒否する。`repo.apply` の host 上限は 300 秒。
- `repo.commit` は official native（`addon.native.official = true`、official key set、
  archive digest allowlist、platform entry）を満たす場合だけ grant できる。
  run 時は line を pin し、commit は pin line にのみ行う。
- `metro official list|allowlist|verify <file.maps>` で official key / allowlist を確認できる。
- `metro official revoke <id>` は TTY で確認する（`--yes` で省略、非 TTY は `--yes` 必須）。

## 追記（v1.2）

- `metro merge --continue [-m <msg>] [--sign <key-id>]`: 競合解消後のmergeを確定する
  （未解消の場合は拒否。`merge --abort` と排他）。
- `policy.mode = "strict"` では署名なし・未信頼鍵のcommitを拒否する。
- remote URLは `file:///E:/path` / `file://localhost/path` / `E:\path` / `ssh://host:port/path` を受ける。
