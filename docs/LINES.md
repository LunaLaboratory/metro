# metro branchline / sideline 設計

- 版: 0.1-draft
- 日付: 2026-11-02
- 状態: v0.2 / v0.3 の設計。v0.1 は単一 line のみ
- 関連: `SPEC.md`（プロダクト仕様）、`TECH.md`（技術仕様）、`COMMANDS.md`（v0.1 の CLI）、`V0.2-LINE.md`（v0.2.0 line 基本）

> v0.1 は単一 line（central）のみで、branchline / sideline は実装しない。v0.1 の規範は `COMMANDS.md` / `FORMAT.md` / `STORAGE.md` / `TRANSACTIONS.md` / `RECOVERY.md`。

---

## 1. 目的

`project/project1` と `project/project2` のような複数のサブプロジェクトを、central の単一 branch / 単一履歴に混ぜずに管理する。

- **branchline**: Git の worktree + branch 相当。central の full checkout を別の場所に作り、並列作業する
- **sideline**: サブディレクトリを独立した小さな repo として切り出し、履歴を分離する
- central は umbrella として、branchline と sideline の統合状態を管理する

---

## 2. 用語

| 用語 | 意味 |
|---|---|
| central | リポジトリ本体。`.metro` と umbrella tree を持つ |
| branchline | central または sideline の full checkout + branch。`.metro_branchline` を持つ |
| sideline | サブディレクトリを root とする独立 repo。`.metro_sideline` を持つ |
| mount | 親 tree から sideline を参照する entry。中身は親 tree に入れない |
| fork sideline | branchline 内に作られた sideline。ID は `[BranchlineID]-[SidelineID]` |
| pack | sideline / fork sideline の object を central に保存したもの |
| branchline_root | central branchline を置く共通ルート（既定 `/branch/`） |
| sidebranch_root | sideline branchline を置く共通ルート（既定 `/sidebranch/`） |

---

## 3. 配置

```text
central/
├── .metro/
│   ├── general.jsonc                 # 設定の正本
│   ├── branchlines.jsonc             # central branchline 登録
│   ├── sidelines.jsonc               # central sideline 登録
│   ├── sideline/<id>/pack            # sideline の object pack
│   ├── branchline/<id>/sideline/<fork-id>/pack
│   ├── locks/
│   ├── transactions/
│   └── recovery/
├── .metroignore
└── project/
    ├── project1/
    │   └── .metro_sideline/          # sideline の独立 repo
    └── project2/
        └── .metro_sideline/

branch/                                # branchline_root
└── central/
    └── along/
        ├── .metro_branchline/
        │   ├── general.jsonc         # branchline ローカル設定
        │   ├── sidelines.jsonc       # fork sideline のローカル登録
        │   └── index
        ├── .metroignore
        ├── .metrobranch-ignore
        └── project/
            └── project1/
                └── .metro_sideline/  # ID = [along]-[project1]

sidebranch/                            # sidebranch_root
└── <sideline-id>/
    └── hotfix/
        └── .metro_branchline/         # sideline の .metro_sideline を指す
```

- `branchline_root` / `sidebranch_root` は central の `.metro/general.jsonc` で変更できる。
- central branchline は `<branchline_root>/central/<name>/`。
- sideline branchline は `<sidebranch_root>/<sideline-id>/<name>/`。
- branchline の `.metro_branchline` は、central なら central の `.metro`、sideline なら sideline の `.metro_sideline` を `repo` として指す。
- sideline の `.metro_sideline` は独立した object store / refs / index を持つ。

---

## 4. ID

- line ID: 128-bit random hex（32 chars）
- sideline ID: 128-bit random hex（32 chars）
- fork sideline ID: `[BranchlineID]-[SidelineID]`
  - 例: `a1b2...-c3d4...`
- branchline を copy した場合:
  - 新しい BranchlineID を割り当てる
  - 含まれる fork sideline は `[NewBranchlineID]-[SidelineID]` に再 ID する（suffix は元の sideline ID）
- fork sideline を central に merge するとき:
  - prefix を外して元の sideline ID に戻す
  - 元の sideline が存在しない場合は merge を中止し、`metro sideline import` を案内する
- nested branchline は禁止。branchline の中に `.metro_branchline` を置けない。
- nested sideline は v1 では禁止。将来は `[ParentSidelineID]-[ChildSidelineID]` の間接統治にする。

---

## 5. Mount entry

親 tree では sideline のルートを通常の tree にせず、mount entry として記録する。

```text
TreeEntryKind::Mount {
  nested_kind: Sideline,
  nested_id: SidelineId,
  head: ObjectId,
}
```

- 親 tree には sideline の中身を入れない。
- `status` は mount を nested line として表示し、中には入らない。
- `commit` は mount の head を更新する。
- `checkout` / `clone` は sideline repo または central pack から内容を解決する。
- `gc` は mount head と pack を root に含める。
- `verify` は mount 先の sideline head と pack の整合性を検査する。

branchline 自体は central の tree に入らない。`branchlines.jsonc` で管理する。

---

## 6. branchline

### 6.1 作成

`metro line branchline add <name>`:

1. `<branchline_root>/central/<name>/` を作成する。
2. central の head tree を full checkout する。
3. `.metro_branchline` を作成する。
   - `repo = "../.."`（branchline から central `.metro` への相対パス）
   - `central_id`（central repo の line id。移動・コピー時の照合）
   - `line_id`
   - `index`
   - `general.jsonc`（ローカル上書き）
   - `sidelines.jsonc`（fork sideline のローカル登録）
4. central の `.metro/branchlines.jsonc` に登録する。
5. audit に記録する。

- branchline は「external checkout を持つ line」であり、独立した履歴型ではない。
- head の正本は `refs/lines/<id>`。`.metro_branchline` に HEAD ファイルは置かない。
- object store は central と共有する。履歴は複製しない。
- working tree は full copy なので、checkout 分の容量は増える。

### 6.2 sideline を fork する

central の tree に sideline の mount がある場合、branchline 作成時に fork する。

1. sideline の `.metro_sideline` を branchline 内に複製する。
2. sideline ID を `[BranchlineID]-[SidelineID]` に変更する。
3. branchline の `.metro_branchline/sidelines.jsonc` に登録する。
4. central の `.metro/branchline/<id>/sideline/<fork-id>/` に pack の置き場を作る。
5. central へは **間接登録**。central の `sidelines.jsonc` には出さない。

- fork sideline は独立 store を持つ。
- central の pack は **branchline の close / merge 時**に更新する。
- それまでの未 merge の変更は fork store にしかない。central 単体のバックアップには含まれない。

### 6.3 copy（未実装、v1.3）

`metro line branchline copy <src> <dst>`:

1. 新しい BranchlineID を割り当てる。
2. working tree を複製する。
3. `.metro_branchline` の `line_id` を更新する。
4. 含まれる fork sideline を `[NewBranchlineID]-[SidelineID]` に再 ID する。
5. central の `.metro/branchlines.jsonc` と pack 置き場を更新する。
6. audit に記録する。

raw copy（OS のコピー）は、初回 `metro` 実行時に重複 line ID を検出し、`metro line branchline adopt` を案内する。adopt は新しい line ID と fork sideline の再 ID を行う。

### 6.4 close / end

- `close`: checkout を残し、line を `(closed)` にする。fork sideline の pack を central に更新する。
- `end`: checkout を trash に移し、line を削除する。fork sideline の pack を central に更新し、未 merge の fork がある場合は警告する。
- 実装 (v1.2): `metro close <line>` / `metro end <line>` は、その line が登録 branchline
  を持っていれば checkout (`.metro/branches/<name>`) も扱う。
  - `end` は checkout を `.metro/trash/<name>-<timestamp>/` に移動し、
    `.metro_branchline` を削除してから `branchlines.toml` の登録を外す。
    line の ref / `line.toml` は従来どおり削除し、tombstone を残す。
  - `close` は checkout と `.metro_branchline` を残し、line を closed にする。
  - どちらも fork sideline の pack を `.metro/branchline/<line-id>/sideline/<fork-id>/`
    に更新する。fork の HEAD が central 側の元 sideline と一致しない場合は
    「未 merge」として `--force` なしでは中止する。

---

## 7. sideline

### 7.1 作成

`metro line sideline add <path>`:

1. `<path>` が central で追跡済みなら、履歴を sideline に移す（現行実装は first-parent 履歴の再生。merge の第 2 親側は線形化される）。
2. `<path>/.metro_sideline/` を初期化する。
   - object store / refs / index
   - `general.jsonc`
   - `.metroignore`
3. central の tree の `<path>` を `Mount` entry に置き換える。
4. central の `.metro/sidelines.jsonc` に登録する。
5. central の `.metro/sideline/<id>/pack` を更新する。
6. audit に記録する。

- `.metro_sideline` は独立 repo。central の `.metro` とは別の object store を持つ。
- central は `<path>` の中身を直接管理しない。
- 既存履歴を移す場合、subtree split の merge commit / provenance を central の履歴に残す（未実装: 現行は provenance commit を作らない）。

### 7.2 merge

`metro line sideline merge <path>`:

1. sideline の head を central の mount entry に反映する。
2. sideline の object を central の `.metro/sideline/<id>/pack` に取り込む。
3. 必要なら central の統合 commit を作る。
4. sideline に `merged_into` を記録する。
5. audit に記録する。

- central の tree は mount entry のまま。sideline の中身を central の tree に展開しない。
- central 単体で復元できるよう、pack を更新する。
- fork sideline の merge は、prefix を外して元の sideline に統合する。

### 7.3 close / end

- `close`: `.metro_sideline` と checkout を残す。central の pack を更新する。
- `end`: checkout を trash に移し、central の pack を更新する。`sidelines.jsonc` から削除する。
- 未 merge の変更がある場合は警告する。

### 7.4 import

`metro line sideline import <path> --from <pack-dir>`:

1. `<pack-dir>` は `pack_sideline` / `merge` が書いた `.metro/sidelines/<id>`
   （`pack.toml` + `objects/`）を指す。別 repo からコピーしたディレクトリでもよい。
2. `pack.toml` の id / head / generation を検証し、head から到達可能な object が
   pack に揃っていることを確認する。
3. object を現在の repo の `.metro/sidelines/<id>/objects` にコピーし、
   `<path>/.metro_sideline` を pack から構築して `sidelines.toml` に登録する。
4. parent tree は変更しない（Mount を作らない）。`metro line sideline merge <path>`
   で初めて mount する。
5. `<path>` が既に sideline の場合、または registry に同じ path / id がある場合は拒否する。

---

## 8. 設定

### 8.1 general.jsonc

`general.jsonc` が設定の正本。各 repo に置ける。

- central: `.metro/general.jsonc`
- branchline: `.metro_branchline/general.jsonc`
- sideline: `.metro_sideline/general.jsonc`

優先順位:

1. ローカルの `general.jsonc`
2. 親 repo の `general.jsonc`
3. ユーザー設定

### 8.2 TOML へのコンパイル

`general.jsonc` から次を生成する。

- `config.toml`
- `policy.toml`
- `owners.toml`

`line.toml` / `tombstones.toml` はランタイム metadata であり、`general.jsonc` から生成しない。

生成ファイルの先頭に次を入れる。

```text
# generated from general.jsonc; do not edit
# source_hash: b3:...
```

- `metro config apply` で明示的に検証・コンパイル・audit する。
- `metro` 起動時に `general.jsonc` のハッシュ変化を検出して自動適用する。
- `--no-auto-config` で自動適用を抑止する。
- 生成 TOML を手で編集した場合はハッシュ不一致を検出し、警告または上書きする。

### 8.3 ignore

| 場所 | 参照する ignore |
|---|---|
| central `.metro` | `.metroignore` |
| branchline `.metro_branchline` | `.metroignore` + `.metrobranch-ignore` |
| sideline `.metro_sideline` | `.metroignore` |

優先順位:

1. branchline: `.metrobranch-ignore`
2. branchline: その branchline の `.metroignore`（central を置換）
3. sideline: その sideline の `.metroignore`
4. central: `.metroignore`（sideline では prefix 変換して適用）
5. ユーザー global ignore

- `.metrobranch-ignore` は branchline 専用。
- branchline の `.metroignore` が変更された場合、その branchline の `.metroignore` が優先される。
- sideline の `.metroignore` はローカルパスに対して適用し、central の `.metroignore` は `sideline_root + local_path` に適用する。

---

## 9. Transaction

branchline / sideline の作成・copy・merge・end は複数 repo を更新する。

- coordinator: central `.metro/transactions/<txid>/`
- participants: central, branchline, sideline
- 2-phase: prepare（lock / validate）→ commit（refs / mounts / packs）→ audit → cleanup
- lock order: central → branchline → sideline（同一階層は ID 順）
- recovery: central の coordinator が participant の journal を走査し、rollback / rollforward する
- fork sideline の pack 更新は close / merge 時の transaction に含める

---

## 10. 制限

- branchline の nested は禁止。
- sideline の nested は v1 では禁止。
- branchline の copy は許可。raw copy は adopt が必要。
- sideline の base は central のみ（v1）。
- 同じパスに対する複数の sideline は禁止。
- branchline 内の fork sideline は、branchline の close / merge まで central の pack に反映されない。

---

## 11. 実装順

| 版 | 内容 |
|---|---|
| v0.1 | full line のみ。branchline / sideline は実装しない |
| v0.2.0 | line 基本（tag / line / change / end / close / tombstone / line lock）。`V0.2-LINE.md` |
| v0.2.1 | branchline（full checkout + `.metro_branchline`）、sparse view、`general.jsonc` コンパイル |
| v0.2.2 | sideline（`.metro_sideline`、mount entry、pack）、fork sideline、cross-repo merge / transaction |
| v0.2.3 | chunking / GC / 100k files |
| v0.4 | nested sideline（親 sideline の `.metro_sideline` が子を管理） |

---

## 12. 未決事項

1. central pack の形式（単一 pack / 増分 pack / ref mirror）
2. fork sideline の未 merge 作業のバックアップ方針（central pack は close / merge 時のみ）
3. raw copy の adopt 手順の詳細
4. `general.jsonc` のスキーマとバリデーション
5. `branchline_root` / `sidebranch_root` の既定値と相対パス解決
6. cross-repo transaction の journal 形式と recovery 手順
7. mount entry の object 表現と clone 時の解決順
8. branchline 内 fork sideline の merge 先が削除されていた場合の扱い
