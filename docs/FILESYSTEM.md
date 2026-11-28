# Filesystem guarantees

- 版: 1.0-draft
- 対象: v0.1
- 関連: `STORAGE.md`、`RECOVERY.md`

v0.1 は「同じファイルシステム上の atomic replace」と「object を ref より先に永続化する」ことに依存する。OS / FS ごとの保証をここに固定する。

## 1. 保証表

| 項目 | Linux ext4 / xfs | Windows NTFS | 備考 |
|---|---|---|---|
| file fsync | `fsync` | `FlushFileBuffers` | 必須 |
| directory fsync | 可能 | なし | Windows は best-effort |
| atomic replace | `rename` | `ReplaceFileW` 相当 | 既存ファイルの置換 |
| lock | `fs4` | `fs4` | persistent file。unlink しない |
| case sensitivity | 区別 | 区別しない | Windows で衝突検出 |
| file identity | dev + ino | volume serial + 128-bit file ID | index は 24 bytes |
| symlink | 実体 | 実体 | 保存しない。`add` は警告して skip、checkout は拒否 |
| junction / reparse | n/a | 実体 | 保存しない。`add` は警告して skip、checkout は拒否 |
| long path | n/a | `\\?\` を前提 | 失敗時は明示エラー |
| CoW / reflink | 未使用 | 未使用 | v0.1 では full copy |

## 2. テスト対象

v0.1 のリリース前に、次の環境を分けて検証する。

| 環境 | 必須 | 内容 |
|---|---|---|
| Windows 11 NTFS | 必須 | init/add/commit/status/fsck、rename/fsync、case collision、long path |
| WSL2 Ubuntu x86_64 (ext4) | 必須 | 同上、directory fsync、symlink。`/mnt/*` は 9p のため対象外 |
| Linux ARM64 (RPi4) | **対象外** | 2026-11-04 決議でサポート対象から除外 |
| OneDrive 配下 | 条件付き | placeholder / reparse / 同期競合。v0.1 は repo root として非対応 |
| junction | 条件付き | v0.1 は拒否。エラーメッセージを確認 |
| symlink | 必須 | `add .` が 1 本で失敗せず、警告して skip する |
| reparse point | 条件付き | `add` は警告して skip、checkout は拒否 |
| long path | 必須 | 260 文字超の path |
| case-only rename | 必須 | Windows で `Case.txt` → `case.txt` を `add -A` で commit できる |

## 3. OneDrive / 同期 FS

OneDrive 配下は、次の理由で通常の NTFS と同じ保証を仮定しない。

- placeholder file / on-demand hydration
- reparse point
- 同期による rename / delete の競合
- directory のメタデータ更新が非同期

v0.1 は **repo root を OneDrive 配下に置くことを非対応** とし、`metro init` で警告する。checkout も同様。v0.2 で対応する場合は、hydration 状態と reparse point を検査する専用テストを追加する。

## 4. Windows の実装メモ

- `std::fs::rename` は既存ファイルを置換できない場合がある。`ReplaceFileW` / `MoveFileExW` をラップする。
- `FlushFileBuffers` は file handle に対して行う。directory handle の flush は保証しない。
- `file_id` は `FILE_ID_INFO` の 128-bit file ID と volume serial を使う。`u64` の ino に切り詰めない。
- long path は `\\?\` prefix を使う。UNC は `\\?\UNC\`。
- case-insensitive FS では、index の path と実ファイルの case が異なる場合に実ファイルの
  case を採用する。`add -A` は case-only rename を削除 + 追加として stage し、
  `status` は削除 + untracked ではなく同じ path として扱う。
- 大文字小文字だけ異なる 2 entry は index で拒否する（同一 FS では共存できない）。
- junction / reparse point は `FILE_ATTRIBUTE_REPARSE_POINT` を検出し、`add` では警告して skip する。

## 5. Linux の実装メモ

- rename 後に親ディレクトリを `fsync` する。
- symlink は `symlink_metadata` で判定する。`add` / `status` は保存せず skip し、
  checkout では親を辿らない。
- `dev` / `ino` を `file_id` の先頭 16 bytes に入れる。
- 検証対象は WSL2 Ubuntu x86_64 の ext4 のみ。`/mnt/*` は 9p のため保証対象外。
- ARM64 は 2026-11-04 決議で対象外。

## 6. 失敗時の扱い

- atomic replace が失敗した場合、元のファイルは変更しない。
- directory fsync が失敗した場合、Unix では `StorageError::SyncFailed` として commit を中止する。
- Windows の directory flush は best-effort。file flush と replace の成功を必須とする。
- FS が保証を満たさない場合（OneDrive / network FS / junction）、`metro fsck` は警告し、書き込みを拒否する。
