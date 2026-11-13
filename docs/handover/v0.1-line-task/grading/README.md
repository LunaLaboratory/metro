# 採点用スクリプト（答えなし）

このディレクトリは **採点者用** です。実装の正解は含みません。
`acceptance.sh` と `checks.tsv`（チェック名と配点グループ）だけで採点します。

## 使い方

```sh
sh grade.sh /path/to/candidate/src/metro [output-dir]
```

- 候補の `Cargo.toml` があるディレクトリを渡す。
- ビルド → 受入テスト（**このディレクトリの** `acceptance.sh` を使用）→ 回帰テスト
  （`cargo test --workspace --locked` と `--features fault`）を実行する。
- 出力（既定は `results/`）:

| ファイル | 内容 |
|---|---|
| `report.md` | 点数、内訳、失敗チェック一覧 |
| `grade.json` | 機械可読の結果 |
| `acceptance.txt` | 受入テスト全文 |
| `result.tsv` | グループ / チェック / 合否 |
| `test-workspace.log` / `test-fault.log` | 回帰テスト |
| `build.log` | ビルド |

## 採点

`rubric.md` の配点に従う。合計 100 点。

- 受入テストは候補の `acceptance.sh` ではなく、**このディレクトリのもの**を使う
  （改変による不正を防ぐ）。
- ビルド失敗は 0 点。
- 回帰テスト（v0.1 の 109 テスト + fault）が落ちた場合は 15 点を失う。

## 整合性の確認

`checks.tsv` のチェック名は `acceptance.sh` の出力と一致している必要がある。
`acceptance.sh` を更新したら、参照実装で 1 回実行して名前を確認すること。

```sh
METRO_BIN=/path/to/reference sh acceptance.sh | sed -n 's/^\(ok\|FAIL\): //p'
```
