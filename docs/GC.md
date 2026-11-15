# metro GC / 到達可能性仕様（草案 v0.1）

- 状態: **提案（承認待ち）**。決定後に `docs/DECISIONS.md` の D19 へ反映する
- 日付: 2026-11-15
- 対象: D14-G7（到達可能性判定）/ D14-G8（到達不能 object の削除）
- 関連: `PACK.md` §8（GC）/ `DECISIONS.md` D9（GC の安全規則）/ `ROADMAP.md` D14-G

---

## 1. 目的

`gc` を「loose object の掃除」から「**到達不能 object を loose / pack の両方から削除する**」操作に
引き上げる。あわせて、root 集合を 1 か所に定義し、`fsck` と `gc` が同じ判定を使うようにする。

現状の分離:

| 操作 | 現在の意味 |
|---|---|
| `gc --dry-run` / `gc` | 到達不能な **loose** object の一覧・削除。packed は対象外（削除しても `NotFound` を無視するだけ） |
| `gc --pack` | loose → pack。loose は残す |
| `gc --prune-packed` | pack に正常に格納済みの loose 重複を削除。到達性は見ない |
| `gc --compact` | 複数 pack を 1 つに統合。到達性は見ない |

`gc` と `gc --prune-packed` の分離は維持する（前者は到達性、後者は重複除去）。

## 2. 用語

- **root**: 到達可能性の起点になる object id。
- **reachable**: root から commit / tree / blob / chunklist を辿って到達できる object の集合。
- **unreachable**: ストアに存在するが reachable でない object。
- **loose**: `.metro/objects/<2桁>/<残り>` のファイル。
- **packed**: `.metro/packs/pack-<id>.idx` に載っている object。

## 3. root 集合（G7 の中心）

root は次のすべて。**1 つでも欠けるとデータ消失につながる**ため、追加時はこの表を更新する。

| # | 源 | 場所 | 現在 | 提案 |
|---|---|---|---|---|
| 1 | 全 line の ref | `.metro/lines/<id>/ref`（central は `.metro/refs` 相当） | 取得済み | 維持 |
| 2 | 全 line の index の blob | `.metro/lines/<id>/index` | 取得済み（BUG-0003） | 維持 |
| 3 | 全 line の `index.next` | `.metro/lines/<id>/index.next` | **未取得** | **root に含める**（中断した add の回収余地を残す） |
| 4 | tag | `.metro/refs/tags/*` | 取得済み | 維持 |
| 5 | tombstone（end 済み line の head） | `.metro/lines/tombstones.toml` | 取得済み | 維持 |
| 6 | branchline | 別 worktree、object は central と共有。line ref は 1 に含まれる | 取得済み（1 経由） | 維持 |
| 7 | sideline 本体 | `<path>/.metro_sideline/objects`（別ストア） | 対象外 | **対象外を明記**。central gc は触らない |
| 8 | sideline の中央バックアップ | `.metro/sidelines/<id>/objects` | 対象外（`objects/` の外） | 対象外。掃除は将来 `gc --sidelines` |
| 9 | audit ログ | `.metro/audit` | 対象外 | **root にしない**（履歴であり復元には不要。gc 後に id が dangling になり得る） |

- `index.next` を含める理由: ref 更新前に落ちた場合、`recover` は「ref に無ければ捨てる」判定をするが、
  **捨てる前の状態で gc が走ると staged blob が消え、`status` が壊れる**。含めれば保守側に倒れる。
- sideline を root にしない理由: object が central の `objects/` に存在しないため、含めても判定に影響しない。
  Mount の head は tree の entry として現れるが、`walk_tree` は Mount を辿らない（`fsck` と同じ扱い）。

### 3.1 root 集合の単一実装

現在は `Repository::gc_roots`（gc 用）と `fsck::fsck_all_lines` 内の走査（fsck 用）が**別実装**で、
fsck 側は index の blob を見ていない。このため `add` 直後の `fsck --all-lines` は staged blob を
`unreachable` と誤報告する（実測: `0 error(s), 0 warning(s), 1 unreachable object(s)`、同じ repo で
`gc --dry-run` は `unreachable 0`）。→ **単一の root 収集関数を fsck と gc で共有する**。

## 4. 到達可能性の走査

`fsck::reachable_from` を唯一の実装とする（BUG-0003 で型分岐を導入済み）。

| object 型 | 辿る先 |
|---|---|
| Commit | tree、および全 parent（反復 DFS。再帰は使わない） |
| Tree | 各 entry の blob / tree。Mount entry は辿らない |
| Blob | なし |
| ChunkList | 各 chunk |

- 読み込み失敗（欠損）は走査を止めない。`gc` は事前の `fsck --all-lines` が error 0 であることを条件に
  しているため、欠損があればそもそも実行されない。
- 未知の型は辿らない（format 拡張時にここを更新する）。

## 5. 削除候補と dry-run

```text
all      = store.list_object_ids()        # loose ∪ packed
loose    = store.list_loose_object_ids()
packed   = all - loose
R        = reachable_from(roots)
loose_unreachable  = loose  - R
packed_unreachable = packed - R
```

- `gc --dry-run` は両方の件数と id 一覧を出す（CLI は先頭 N 件 + 残件数、`--json` は全件）。
- 既定は **dry-run しない**（明示 `gc` のみ削除、D9 のまま）。自動実行・grace period は設けない。

## 6. 削除手順（G8）

順序は「pack から消す → loose を消す」。どの中間状態でも**reachable の唯一のコピーを失わない**。

```text
1. locks: repo-wide exclusive + 全 line lock + packs.lock exclusive
2. fsck --all-lines が error 0（warning は許容）でなければ拒否
3. roots / R を計算
4. loose_unreachable, packed_unreachable を求める
5. dry-run なら報告して終了
6. packed_unreachable が 1 件以上あれば repack:
   a. 既存 pack をすべて end-to-end 検証（1 つでも壊れていれば中断）
   b. 新しい pack に「packed ∩ R」を書く（複数 pack の重複は id で dedupe）
   c. 新 pack を publish（検証 → rename → fsync）
   d. 新 pack がすべての packed ∩ R を含むことを件数で確認
   e. 旧 pack を retire（exclusive lock 保持中に削除、packs/ を fsync）
7. loose_unreachable を unlink（`NotFound` は無視、busy は残す）
8. 影響ディレクトリを fsync、audit に `gc` を記録
```

- 6 で「packed ∩ R が空」になる場合は pack を書かず、旧 pack を retire して終わる
  （空 pack は作らない。`packs/` が空になるのは正常）。
- `METRO_PACK_WORKERS` は repack でも使う（既存 builder を流用）。
- 1 つの pack だけを部分的に書き換えることはしない（pack は不変・publish 単位）。
- `gc` が repack を行うのは **packed_unreachable > 0 のときだけ**。到達不能が loose にしか無い場合、
  既存 pack には触らない（不要な全書き換えを避ける）。

### 6.1 安全条件（削除してよい条件）

1. 事前 `fsck --all-lines` が error 0。
2. root 集合が §3 の全項目を満たす（実装は単一関数）。
3. repack では、旧 pack 退役前に「新 pack が packed ∩ R をすべて含む」ことを確認済み。
4. 破損 pack がある場合は repack を中断し、何も削除しない。
5. loose 削除は `gc --prune-packed` の既存安全条件（§8.2）を流用しない。こちらは**到達性**が根拠で、
   pack 側のコピー有無を問わず削除してよい（unreachable の定義そのもの）。
6. Windows で unlink が busy の object は残し、`busy` として報告する（既存と同じ）。

## 7. 中断・再実行

| 中断位置 | 状態 | 再実行 |
|---|---|---|
| 6b の前後 | 旧 pack は無傷、新 pack は未 publish | 何も失われない。やり直す |
| 6c と 6e の間 | 新 pack と旧 pack が併存 | 読み込みは id で dedupe。再実行で retire が完了する（G6 と同じ） |
| 6e と 7 の間 | loose の重複が残る | 再実行で削除される |
| 7 の途中 | 一部だけ削除 | 冪等（`NotFound` 無視） |

- どの時点で落ちても `fsck --all-lines` は error 0 を維持する。
- publish 済みの新 pack は検証済みでなければ採用しない（既存の publish 検証を流用）。

## 8. 報告形式

`GcReport` を拡張する（既存フィールドは残す）。

```json
{"gc":{"scanned":100102,"reachable":100100,"unreachable":["..."],
       "loose_unreachable":2,"packed_unreachable":0,
       "removed":2,"repacked_objects":0,"retired_packs":0,"dry_run":false}}
```

- `unreachable` は後方互換のため loose + packed の和集合。
- 人間向け表示は `scanned / reachable / unreachable (loose X, packed Y) / removed / repacked / retired`。

## 9. 回帰テスト計画

`v0.3-storage` spec の `gc-roots` を拡張し、次を追加する（reference 実装が満点になるまで）。

1. `gc` が packed の到達不能 object を削除する（`gc --pack` → 到達不能を作る → `gc` → pack から消える）。
2. `gc` が packed の reachable を残す（tag / tombstone / index staged の各 root）。
3. `gc --pack` 後に `gc` を実行しても staged blob が残る（BUG-0003 の pack 版）。
4. `gc --dry-run` が packed 候補を報告し、何も消さない。
5. 破損 pack があると `gc` が中断し、loose / pack とも削除しない。
6. pack 退役と loose 削除の間で SIGKILL → `fsck` 0、再実行で完了（crash 検査の追加）。
7. 全 object が unreachable のとき、空 pack を作らず `packs/` が空になる。
8. `index.next` にのみ存在する blob が root として残る。
9. `fsck --all-lines` の `unreachable` と `gc --dry-run` の `unreachable` が一致する（§3.1 の回帰）。

## 10. 実装順（G7 → G8）

1. **G7-a**: root 収集を `Repository::reachability_roots()` に一本化し、`fsck_all_lines` から使う。
   `index.next` を追加。§9-9 のテスト。
2. **G7-b**: `fsck` の `unreachable` 報告を新しい root 集合に合わせる（誤報告の解消）。
3. **G8-a**: `GcReport` に `packed_unreachable` / `repacked_objects` / `retired_packs` を追加。
   dry-run の報告のみ先に実装（削除はまだ）。
4. **G8-b**: pack の除外フィルタ付き repack（compaction の経路を流用）と旧 pack 退役。
5. **G8-c**: loose 削除を repack 後に移動。crash 検査を追加。
6. spec 拡張と CI green を確認して完了。

## 11. 承認が必要な決定（D19 候補）

| # | 論点 | 推奨 |
|---|---|---|
| D19-1 | `gc` が loose と packed の両方を削除するか、`--repack` などで分けるか | **統合**（`gc` 1 回で両方。repack は packed 候補がある時だけ） |
| D19-2 | packed の削除方法 | **到達可能 packed のみの新 pack を作り旧 pack を退役**（pack 単位の部分削除はしない） |
| D19-3 | 到達可能 packed が 0 件のとき | **空 pack を作らず全 pack を退役** |
| D19-4 | `index.next` を root に含めるか | **含める**（保守側。`recover` 前でも失わない） |
| D19-5 | sideline の中央バックアップ（`.metro/sidelines/`）の掃除 | **今回の対象外**。将来 `gc --sidelines` で、sideline が現存する間は残す |

未決のまま残すもの: pack 内 delta（無関係）、`gc` の既定 worker 数（既存 `METRO_PACK_WORKERS` に従う）。
