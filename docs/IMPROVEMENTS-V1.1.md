# metro 改善点（v1.1 候補）

2026-11-30 の監査（`.local/v1/defects-pack.md` / `defects-core.md` / `ux-basics.md` /
`ux-ext.md`）と 1.0.1 の修正を踏まえた改善候補。優先度は「日常利用の摩擦」と
「データ安全」の順。工数は 1 人日の概算。

## P0 — 日常利用のブロッカー

| # | 改善 | 現状 | 期待 | 工数 |
|---|---|---|---|---|
| 1 | 実行時エラーで usage を出さない | `metro commit` 以外の失敗でも 100 行の usage + exit 2 | 1 行のエラー + 次アクション。usage は引数エラーのみ、短い 1 行 | 0.5 |
| 2 | revision 構文 | `HEAD~1` / `HEAD^` / `A..B` / `log <rev>` がない | git 互換の `~N` / `^` / range / `log <rev>` | 1.5 |
| 3 | undo の道具 | `--amend` なし。hex をコピる必要 | `commit --amend`、`reset --soft HEAD~1` が使える | 0.5 |
| 4 | 署名の導線 | `key trust` は pubkey を手で置く前提、`key import` なし | `key import <file>` / `key trust <id> --pub <file>`、clone 後の案内 | 1.0 |
| 5 | 署名の既定 | merge / pull が unsigned で作られ push で拒否 | merge / pull が `--sign` を受け、policy が strict なら既定で署名 | 0.5 |
| 6 | checkout の意味 | HEAD が動かず「戻れない」と感じる | 出力に「HEAD は動いていません。戻すには `checkout HEAD`」 | 0.2 |

## P1 — 摩擦と取りこぼし

| # | 改善 | 内容 | 工数 |
|---|---|---|---|
| 7 | `merge --continue` | 競合解消後に `add` だけでなく明示的な続行コマンド | 0.5 |
| 8 | `diff` の既定 | ignore / untracked を出さない（`--all` で出す） | 0.5 |
| 9 | `gc` の grace | unreachable を即時削除しない。`--prune-now` か日数指定 | 1.0 |
| 10 | `recover --to` の staged 保持 | 復旧時に staged を untracked に落とさない | 0.5 |
| 11 | Windows URL | `file:///E:/...` を受ける。`remote add` の検証と重複警告 | 0.5 |
| 12 | `fsck` の packed 検証 | loose 重複があっても packed record の hash を検証 | 1.0 |

## P2 — データ安全・堅牢性

| # | 改善 | 内容 | 工数 |
|---|---|---|---|
| 13 | delta の上限 | 復元 `payload_len` に `max_object_size` を適用 | 0.5 |
| 14 | sideline add の rollback | 失敗時に index / registry / nested repo を元に戻す | 1.0 |
| 15 | `base_assumed` の guard | v1 index のまま commit させない（`index migrate` を促す） | 0.5 |
| 16 | `line end` の guard | branchline の line を削除しない | 0.5 |
| 17 | capability install | 対話確認（`[y/N]`）と `--grant` の検証 | 0.5 |
| 18 | `official revoke` | 不明 id を拒否、取り消し不可を明示 | 0.3 |
| 19 | `policy strict` | commit 時に適用（現状は verify のみ） | 1.0 |

## 今回（v1.1 第 1 弾）の対象

- **A**: #1（エラー UX）+ 短い per-command usage
- **B**: #2 / #3（revision 構文 + `--amend`）
- **C**: #4 / #5（key import / trust、merge / pull の署名）

残りは `docs/PLAN-V1.1.md` の backlog。
