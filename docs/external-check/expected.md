# 期待値（external check）

`check.sh` は次を検証する。1 つでも失敗したら `results.json` の `ok` が false になる。

| # | シナリオ | 期待 |
|---|---|---|
| 1 | `init` | exit 0、`.metro/` ができる |
| 2 | 少数ファイルの add / commit を 3 回 | 各 exit 0、`log` が 3 件 |
| 3 | `status --short` | クリーン（0 行） |
| 4 | `diff` / `show` | exit 0、内容が一致 |
| 5 | `checkout --force <first>` | 内容が初回コミットに戻り、2 回目のファイルが消える |
| 6 | `checkout --force @` | 最新に戻る |
| 7 | untracked file | checkout 後も残る（削除されない） |
| 8 | `fsck` | exit 0 |
| 9 | `gc --pack` | exit 0、`.metro/packs/` に pack + index |
| 10 | `gc --prune-packed` | exit 0、loose の重複が消える |
| 11 | `gc --compact` | exit 0、pack が 1 つ |
| 12 | pack 後の `log` / `show` / `checkout` | exit 0、内容が一致 |
| 13 | 追加 commit | exit 0、`fsck` 0 |
| 14 | 2,000 files の add / commit / status / fsck | exit 0、時間を記録 |
| 15 | 2,000 files の `checkout --force` | exit 0、全ファイルが復元、untracked が残る |

## 時間の見方

絶対値は FS（ext4 / NTFS / exFAT / SMB）と CPU に強く依存する。比較は次の比で行う。

- `checkout / add`（同じファイル数）
- `status / add`
- `fsck / add`

開発機（WSL ext4 / 12 vCPU、2,000 files）の参考値:

| 操作 | 参考値 |
|---|---:|
| add | 約 0.5 s |
| commit | 約 60 ms |
| status | 約 10 ms |
| fsck | 約 40 ms |
| checkout | 約 190 ms |

低性能端末では数倍〜十数倍になることを許容する。**異常に遅い（100 倍など）場合だけ**調査対象とする。

## 構造的な確認

`check.sh` は `METRO_PROFILE=1` の出力から次も記録する。

- `[count] file_fsync`: checkout 後に **1**（index のみ。worktree ファイルは fsync しない）
- `[count] worktree_dir_fsync`: checkout で触れたディレクトリ数（ファイル数ではない）

これらが崩れている場合、耐久性の設計が意図せず変わっている。
