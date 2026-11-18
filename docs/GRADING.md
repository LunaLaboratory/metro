# 採点・検証システム v2

- 実装: `projects/software/metro/verify/`
- ランナー: `python3 verify/run.py`
- 仕様: `specs/v0.2-line.py`（候補採点）、`specs/v0_3_storage.py`（自プロジェクトの品質ゲート）
- 旧方式（58 項目の受入のみ）は `docs/handover/v0.1-line-task/` に履歴として残す。

## 1. なぜ作り直したか

旧採点は「CLI の振る舞い 58 項目 + 回帰」で、外部提出に **100 / 100** を付けた。
しかし同じ実装で、次の操作が成功してしまうことをレビューで確認した。

| 操作 | 結果 |
|---|---|
| `metro tag -d ../config.toml` | `.metro/config.toml` が消え、リポジトリが起動不能 |
| `metro close central` | 以後 `add` / `commit` がすべて拒否される |
| `metro end central`（別 line から） | central の line と ref が消える |
| `end --reason` | tombstone が読めない形式で、reason が保存されない |

旧採点の欠陥クラスに対する検出感度は **0** だった。v2 では同じバイナリが
**55.0 / 100（critical 9 件）** になる。

## 2. 層と配点（v0.2-line、100 点）

| 層 | 内容 | 点 |
|---|---|---:|
| L0 | binary contract（help/version/usage/JSON error） | 2 |
| L1 | 振る舞い（base 20 / line 22 / change 14 / tag 5 / close 4 / end 4） | 65 |
| L2 | 敵対的入力・データ保護 | 24 |
| L3 | 不変条件（fsck / status 安定 / 内容オラクル / 冪等性） | 8 |
| L4 | クラッシュ耐久（change / line add） | 9 |

グループ内は通過率で比例配分する。**critical 違反が 1 件でも合計は 55 で頭打ち**。

### critical に指定した検査

- tag 名のパストラバーサル（作成・削除・config 破壊）
- central の close / end
- dirty / staged / deleted な worktree を `change` が破壊すること
- `fsck --all-lines` が通らない（index / tombstone の破損）
- クラッシュ後の `fsck` 失敗

### v2 で新たに要求する契約（候補に公開する）

1. `line` / `change` / `end` / `tag` の `--json` 出力
2. `fsck --all-lines`（全 line・tag・tombstone の検証）
3. line 名・tag 名の検証（`central`、`..`、`/`、長さ、32 hex、制御文字）
4. fork 元の記録（`line show` の `parent` / `parent_line`）
5. `change` の失敗時にユーザーデータを書き換えない

> v2 は後出しになるため、**過去の提出の点数は変更しない**。
> 参考値として v2 のスコアを併記する。

## 3. 実行方法

11 の spec がある（CI は remote CLI 無効化中につき `v0.3-remote` を除く 10 spec、**1,965 チェック**）。

| spec | チェック | 点 | 合格ライン | 用途 |
|---|---:|---:|---:|---|
| `v0.1-base` | 263 | 100 | 90 | v0.1 の CLI / worktree / index / 履歴 / 復旧 |
| `v0.2-line` | 734 | 100 | 90 | line 課題の通常採点 |
| `v0.2-line-extreme` | 526 | 500 | 475 | 関門: rename 境界の crash、同時実行、敵対的入力、スケーリング |
| `v0.2.5-signing` | 58 | 100 | 90 | commit 署名・鍵・policy |
| `v0.3-storage` | 182 | 100 | 90 | pack / GC / 破損 / crash / chunking |
| `v0.3-merge` | 37 | 100 | 90 | 3-way merge・競合・abort |
| `v0.3-remote` | 29 | 100 | 90 | fetch / push / pull / clone（CLI 無効化中は CI 対象外） |
| `v0.3-reset` | 24 | 100 | 90 | `reset --hard` と crash 復旧 |
| `v0.3-view` | 39 | 100 | 90 | sparse view / pinned |
| `v0.3-package` | 55 | 100 | 90 | 署名済み `.maps` の install / trust / 依存 / registry |
| `v0.3-addon` | 47 | 100 | 90 | addon run / Timetable / MetroAPI / cache / worktree guard |

**満点は人為的に作らない。** 予約枠・上限・到達不能な検査は置かない。extreme は
「正しい実装なら通るが、雑な実装は確実に落ちる」検査だけで構成し、参照実装は
500 / 500、v0.1 は 100 / 100 を取る。合格ラインは採点キットの `grade.sh` に
埋め込み、CI は `--strict`（全自動点）で回す。

extreme の内訳:

- 9 操作 × rename 境界の `SIGKILL`（commit / add / change / checkout / line add /
  tag / close / end / gc-pack）
- fsync EIO 注入（commit / change / checkout / line add）
- 8 プロセス × 5 ラウンドの同時 tag、同時 line add、4 line の同時 commit
- 名前・パスの全行列（通常 suite と同じ契約）
- 1k / 10k のスケーリング比と構造（O(n²) の検出。絶対 ms ではなく比で判定）
- 10k の content oracle、fsck、temp 残留

```sh
sudo python3 verify/run.py run --spec v0.2-line-extreme --bin target/release/metro --out out/ --strict
```

```sh
# 候補の採点（テストキットのみを渡す）
python3 verify/run.py run --spec v0.2-line --bin /path/to/metro --out results/

# テストキットの生成（参照実装は含めない）
python3 verify/run.py kit --spec v0.2-line --out dist/v0.2-line-tests
sh dist/v0.2-line-tests/grade.sh /path/to/metro results/
```

キットは `run.py` + `mverify/` + `specs/` + `MANIFEST.sha256` で構成され、
`grade.sh` だけで採点できる。出力は `report.md` / `results.json` /
`results.tsv` / `work/transcript.jsonl`。

## 4. grader 自身の感度（selftest）

`verify/selftest/` は、参照実装に**わざと欠陥を注入した shim** を用意し、
採点がそれを落とせることを検査する（再ビルド不要）。

| mutant | 落とす検査 |
|---|---|
| tag traversal | `tag.traversal.*`（critical） |
| close central | `safety.close_central.exit`（critical） |
| end central | `safety.end_central.exit`（critical） |
| dirty change を強制 | `safety.change_dirty.*`（critical） |
| `--from` を無視 | `line.add.from.parent` |
| 不正名を強制変換 | `line.names.add.*` |
| `--line` が current を書く | `option.current_unchanged` |

```sh
python3 verify/selftest/run_selftest.py --bin target/release/metro --out /tmp/selftest
```

参照実装が 100、全 mutant が指定検査で失点、v0.1 バイナリ（任意）が 60 未満で
あることを要求する。これを CI に置くことで「採点の退化」を検出できる。

## 5. 自プロジェクトの検証（v0.3-storage）

性能・耐久性は候補の課題ではないため、別 spec に分離した。

- syscall 形状（strace）: checkout の rename / fsync 回数、status の stat 回数
- クラッシュ: commit / checkout / `gc --pack` の rename 境界で SIGKILL
- I/O エラー: fsync EIO で commit が失敗し、repo が壊れないこと

`docs/bench/` の数値と合わせて、`scripts/verify.sh v0.3-storage` を CI で回す。

## 6. 既知の限界

- `strace` 層は Linux のみ。Windows では skip され、配点から除かれる。
- 性能（ms）は v0.2 では採点しない。環境依存が大きく、`v0.3-storage` と
  `docs/bench/` で追跡する。
- tag の GC 到達性は v0.1 に `gc` が無いため v0.2 では検査できない。
  到達可能性（root 集合）は pack/GC の spec で扱う。
- 名前の網羅は生成器ではなく固定リスト（約 35 個）。将来は `seq-fuzz` で
  ランダム列＋独立オラクルに拡張する。

## 7. 変更履歴

- 2026-11-15: v0.1-base（264）と extreme（526 / 500 点）を追加。v0.3-storage を
  135 に拡張（GC root 集合・破損・crash・chunking）。合計 1,659 チェック。
  GC が index の staged blob を削除する不具合を検証で発見し修正
  （`reachable_from` が blob / tree / chunklist 根を辿るように）。
- 2026-11-14: v2 初版。734 チェック、critical cap、selftest 7 mutant、
  `v0.3-storage` 分離。`line add` の index line id 不一致と、checkout の
  一時ファイルが worktree に残る問題を検証で発見し修正。
