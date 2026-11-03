# metro 実運用負荷試験 2026-11-04

- 環境: `F:\metro\operational`
- バイナリ: `F:\metro\operational\bin\metro.exe`（release, rustc 1.80.1）
- リポジトリ: `F:\metro\operational\repos\app`
- 生データ: `F:\metro\operational\results\*.json`、`results\logs\`
- スクリプト: `F:\metro\operational\scripts\*.ps1`

## 1. 環境

| 項目 | 値 |
|---|---|
| 初期ファイル数 | 1,401 |
| 現在の worktree ファイル数 | 3,184 |
| 最終 commit 数 | 106 |
| `.metro` サイズ | 951,038 bytes |
| 初期 init + add + commit | 4,142 ms |
| `status` | 約 299 ms |
| `log -n 100000 --oneline` | 約 14 ms |
| `fsck` | 約 423 ms |

構成: `src/module0..19/file_0..39.rs`、`docs/*.md`、`tests/*.rs`、`assets/*.json`、日本語パスの文書。

## 2. 並列 commit（01）

- 8 ワーカー × 15 ラウンド = 120 操作
- add 成功 120 / lock busy 0 / その他 0
- commit 成功 69 / no-op 51 / lock busy 0 / その他 0
- 実時間 9,816 ms
- 実行中・実行後の `fsck`: 0 errors
- 実行後の `status --short`: 0 行（全ファイルが HEAD に反映）

所見: add と commit が別ロックなので、他ワーカーの add をまとめて commit する競合が起きるが、ref CAS と index の atomic write により破損しない。no-op 51 は正常。

## 3. add 取り合い（02）

- 24 ワーカー × 5 ファイル = 120 add
- add 成功 120 / lock busy 0 / その他 0
- 実時間 5,413 ms
- commit 前の staged 行数: 120（**lost update なし**）
- commit 後 `fsck`: 0 errors、`status --short`: 0 行

所見: `add` は writer lock の下で index 全体を読み書きするため、並列 add でも取りこぼしは発生しなかった。

## 4. CI/CD 嵐（03）

- リーダー 6 種 × 120 回 = 720 操作
  - `status --json` / `log --json` / `diff --staged` / `diff` / `fsck` / `show HEAD`
- ライター 4 × 10 = 40 操作
- 実時間 36,796 ms
- リーダー失敗: **0**
- ライター commit: 成功 27 / no-op 13 / lock busy 0 / その他 0
- 実行後 `fsck`: 0 errors

所見: 読み取りコマンドは writer lock を取らないが、720 回の同時実行で破損・panic・不正終了はなかった。

## 5. 実プロセス kill（04）

6 ラウンド。各ラウンドで:

1. 250 ファイル作成
2. `metro add -A` を起動し 10–90 ms 後に `Stop-Process -Force`
3. `recover` → `fsck`
4. `add .` で staging
5. `commit` を起動し 5–70 ms 後に `Stop-Process -Force`
6. `recover` → `fsck`
7. `add .` → drain commit → `fsck`

結果:

- kill 成功: add 6/6、commit 6/6
- 各 kill 後の `recover` exit: 0
- 各 kill 後の `fsck` exit: 0（6 ラウンドすべて）
- drain commit: 6/6 成功
- 最終 `status --short`: 0 行
- 最終 `fsck`: 0 errors
- commit 数: 98 → 104（drain 6 件）

所見: プロセス即死では ref/index/index.next は破損せず、`recover` で継続できた。電源断（ディスクキャッシュ消失）は未検証。

## 6. `.metro` 内部破壊（05）

| 破壊 | `fsck` | `status` | 復旧 |
|---|---|---|---|
| index を 6 bytes に切り詰め | 3 | 3 | `recover` 3（不可）→ `fsck --rebuild-index` 0 |
| ref の head バイトを反転 | 3 | 3 | 手動復旧が必要 |
| HEAD commit object を 10 bytes に切り詰め | 3 | 3 | 手動復旧が必要 |
| index.next にゴミ | 3 | 0 | `recover` 0 → `fsck` 0 |
| config の format_version=99 | 4 | 4 | 設定修正が必要 |
| HEAD commit object を削除 | 3 | 3 | 手動復旧が必要 |
| audit 末尾を不完全に | 0（warning 1） | 0 | 自動 truncate しない |

### 所見

1. **status の exit code**: 初回試験では HEAD object の破損・欠落時に `status` が 1 を返した。`StorageError::Format` と `ObjectNotFound` を integrity に分類して修正し、再試験で 3 になることを確認した。
2. **corrupt ref 時の unreachable 出力**: 初回は ref が読めないと全 object（1,780 件）を unreachable として列挙し、`fsck` の出力が 451 KB になった。ref が壊れている場合は unreachable 判定を抑制するよう修正した。
3. **recover は index 破損を自動修復しない**: 仕様どおり `--rebuild-index` が必要。案内は出る。
4. **index.next 破損は自動破棄**され、`recover` で復旧した。
5. **config の未知 version は exit 4** で拒否。
6. **audit 末尾の不完全は warning のみ**で、正しさに影響しない。

## 7. 競合・merge・同時編集（06）

| 項目 | 結果 |
|---|---|
| `branch` / `merge` / `line` | exit 2（v0.1 未実装） |
| dirty tracked file がある checkout | exit 1、ファイル内容は保持 |
| untracked file がある checkout | checkout 成功、untracked は残存 |
| 同一 path への 10 並列 add | 全 exit 0、`fsck` 0、commit 0 |
| 2 並列 checkout（異なる rev） | 1 件 exit 0、もう 1 件は測定上 null（`fsck` 0、最終 checkout 0） |
| 追記中のファイルを 21 回 add | 全 exit 0、`fsck` 0、ファイル 3,496 bytes |
| 最終状態 | `fsck` 0、`status --short` 0 行（stress cleanup commit 後） |

### 所見

- **branch / merge は v0.1 に存在しない**ため、「大量 branch」「merge 競合」は metro 自体では実行できない。merge 競合の代わりに dirty checkout の拒否を検証した。
- 同一 path への並列 add は writer lock で直列化され、最後の内容が index に残る。破損はなし。
- 追記中の add は「その時点の prefix」を blob 化する。ファイルを truncate する writer がいる場合、部分ファイルを stage し得る（ファイル単位の排他はしない）。今回は append のみで破損なし。
- checkout は writer lock で直列化されるが、staged 変更を置き換える仕様（M4）は運用上の注意点。

## 8. 総合判定

- **小規模〜中規模のローカル利用**: 実用範囲。120 並列 commit、120 並列 add、720 読取、6 回の実 kill で破損なし。最終状態は 106 commits、`fsck` 0、working tree clean、unreachable 1（kill 由来の orphan）。
- **branch / merge / CI 連携**: v0.1 の範囲外。merge 競合試験は未実施（機能がない）。
- **大事なデータの唯一のコピー**: 電源断試験が未実施のため非推奨。
- **改善候補**:
  1. ファイル編集と add の同時実行に対するスナップショット保証（現状は読み取れた bytes）
  2. staged 変更がある checkout の扱いを明示（拒否 or stash）
  3. 電源断（VM / 実ストレージ）試験
  4. Windows の antivirus 由来 rename 失敗に対する再試行は追加済み（5 回 / 20 ms）
