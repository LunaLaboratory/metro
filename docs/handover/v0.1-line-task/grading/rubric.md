# 採点基準（100 点）

## 1. 配点

| グループ | 点 | 対象チェック（`checks.tsv`） |
|---|---:|---|
| line（作成・一覧・show・fork） | 15 | `line add feature` 〜 `new line forks from current head` |
| change と worktree | 20 | `change to feature` 〜 `central status clean` |
| エラー処理と rename | 10 | `change unknown line` 〜 `old name is gone` |
| tag | 10 | `tag at HEAD` 〜 `tag list empty after delete` |
| close | 10 | `line add closedline` 〜 `fsck after close` |
| end | 10 | `change to closedline again` 〜 `fsck after end` |
| `--line` の分離 | 10 | `line add side` 〜 `central does not see side` |
| 回帰（v0.1 テスト + fault） | 15 | `cargo test --workspace` / `--features fault` |

グループ内は **通過率で比例配分**する（例: 20 点のグループで 8/11 通過なら 15 点）。
ただし、グループごとに **ゲート**を置く。ゲートが通らないグループは 0 点。

| グループ | ゲート（これが通らないと 0 点） |
|---|---|
| line | `line add feature` |
| change | `change to feature` |
| errors | `line rename` |
| tag | `tag at HEAD` |
| close | `close current line` |
| end | `end non-current line` |
| `--line` | `side add via --line` |

これにより、v0.1 のまま（line 未実装）では回帰の 15 点だけになる。

## 2. 0 点・失格

- `acceptance.sh` を書き換えて通した（採点は同梱の `acceptance.sh` を使う）。
- ビルドが通らない。
- untracked file を change で削除する実装（データ保護違反）。
- `--line` が `.metro/current` を書き換える（分離違反）。

## 3. 部分点の考え方

- グループ単位で比例配分するので、line だけできて change ができない場合は
  15 点前後 + 回帰 15 点になる。
- `base` グループ（init / add / commit / fsck）は配点 0。失敗すると他の
  グループも落ちるため、実質的な足切りになる。

## 4. 手動レビュー（任意・点外）

以下は点数に含めないが、コメントとして残すとよい。

- line のメタデータを `atomic_write` で書いているか（critical durability）。
- `change` の commit point が `current.next` → `current` の atomic replace か。
- ロック順序が repo-wide → line か。
- `recover` が `current.next` / `index.next` を処理するか。
- テストを追加しているか（既存テストの削除・改変がないか）。
