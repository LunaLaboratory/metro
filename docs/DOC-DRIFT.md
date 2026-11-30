# metro ドキュメント乖離レポート（2026-11-30）

初期設計資料と現状実装（v1.2 まで）の乖離を 4 領域で監査した。
詳細表は `.local/v1/drift-{core,lines,cli,ext}.md`（追跡外）。
本ファイルは要点と、今回修正した項目を記録する。

- 合計: **98 件**（high 15 / medium 45 / low 38）
- 監査時 HEAD: `498ba55`（v1.1/v1.2 統合後）

## 1. high（要修正）

| # | 文書 | 実装 | 判定 | 対応 |
|---|---|---|---|---|
| 1 | `FORMAT.md` / `FORMAT-FREEZE.md`: object は常に v2 | tree は Mount/ChunkList のときだけ v2、commit は署名時だけ v2、blob は v1 | doc が過大 | 文書修正 |
| 2 | `TECH.md`: envelope 全体 zstd、テキスト ref、journal 等 | header + zstd payload、84 byte バイナリ ref、journal なし | 旧設計のまま | 冒頭に「v0.1 設計メモ」注記 |
| 3 | `FORMAT.md` / `STORAGE.md` / `TRANSACTIONS.md`: index の head 不一致は add/commit を止めない | `RebaseRequired` で停止 | doc が古い | 文書修正 |
| 4 | `VRW.md` / `VRW-API.md`: 「実装前」 | metro-vrw は V5 で実装済み、API も byte 指向に変化 | doc が古い | 状態行を更新 |
| 5 | `LINES.md` / `V0.2.2`: 全履歴を subtree split | first-parent のみ再生（v1.2 の制約） | doc が過大 | 文書修正 |
| 6 | `LINES.md`: fsck は mount を検証 | 検証するが、`--all-lines` は branchline fork を中央 registry で解決し誤検知し得る | 実装の制約 | 文書に制約を明記 |
| 7 | `GC.md`: `gc --sidelines` は将来、中央 backup を掃除 | 実装済み。各 sideline の `.metro_sideline` store を掃除し、中央 pack は触らない | doc が逆 | 文書修正 |
| 8 | `LINES.md`: branchline copy / adopt | 未実装 | 未実装 | v1.3 へ（文書に未実装と明記） |
| 9 | `GC.md`: plain `gc` は即削除・grace なし | 既定は report-only、`--prune-now` で削除、14 日 grace | doc が古い | 文書修正 |
| 10 | `PACK.md`: `gc --prune-temp` | そのフラグは無い（`fsck --prune-temp`） | doc が誤り | 文書修正 |
| 11 | `METRO-API-V2.md`: 実装前 | `repo.apply` / `repo.blob` / `repo.diff_page` 実装済み | doc が古い | 文書修正 |
| 12 | `ROADMAP.md`: v1.0 freeze「未着手」 | 同ファイル内で完了・1.0.0/1.0.1 公開済み | 自己矛盾 | 文書修正 |
| 13 | `ROADMAP.md`: `REMOTE_CLI_ENABLED = false` | `true`、CI で remote spec 実行 | doc が古い | 文書修正 |
| 14 | `ADDON-V2.md`: `compat.metro = ">=0.3, <0.4"` | 1.0.1 は `<0.4` を拒否 | 例が古い | 文書修正 |
| 15 | `OFFICIAL-TRUST.md`: `official revoke` は対話確認 | 確認なしで即時 revoke | doc と実装が不一致 | 実装を確認付きにするか doc を修正（v1.3） |

## 2. 主な medium

- **形式**: `FORMAT.md` に index v2 の規範レイアウトが無い（SPEC のみ）。`FORMAT-FREEZE.md` の
  ref フィールド順が逆、ChunkList の長さが `u32` と記載（実装は `u64`）。→ 今回修正。
- **lines**: fork sideline の `.metro_branchline/sidelines.jsonc` を書かない、`.metrobranch-ignore`
  未実装、`.jsonc` と実体 `.toml` の差、Mount の serialize 記述が架空の構造、`merged_into` 未実装。
- **CLI**: 短縮 usage に v1.1 の新フラグが無い、`diff --staged <rev>` が文書と不一致、
  `gc --sidelines --grace-days` を黙って無視、GC JSON のキー名、fsck exit 4 の説明過大。
- **ext**: `PACKAGE.md` の HTTP fetch 無効記述と実装の矛盾、`addon install <url>` は未対応、
  存在しない error code、`.github/workflows` の記載、HANDOVER/CI の monorepo 残滓。

## 3. 今回修正した文書

`FORMAT-FREEZE.md` / `FORMAT.md` / `GC.md` / `PACK.md` / `RECOVERY.md` / `ROADMAP.md` /
`METRO-API-V2.md` / `ADDON-V2.md` / `TECH.md` / `VRW.md` / `VRW-API.md` / `README.md` /
`LINES.md`（履歴分割の制約）。

コード修正: fsck / remove のメッセージが参照していた `metro line sideline pack <path>` を CLI に追加した（core の `pack_sideline` を公開）。

## 4. 未修正（backlog）

- `line branchline copy` / `adopt`
- fork sideline の registry / pack / fsck の完全対応、`.metrobranch-ignore`
- `official revoke` の確認、`addon install <url>` の実装（現行はローカルファイルのみ）
- D1（2026-11-30）で `TECH.md` 全面改訂、`FORMAT.md` の index v2、`.jsonc` → `.toml`、
  `PACKAGE.md` / `verify/README.md` / `OFFICIAL-SITE.md` / `HANDOVER.md` / `CI.md` /
  エラーコード表を処理済み。残りは D2–D5。

## 5. 追記（2026-11-30）: 残件をすべて処理

D1〜D5 を並行実装し、以下を解消した。

- **D1 docs**: `TECH.md` を現行仕様に改訂、`FORMAT.md` に index v2 規範、
  `STORAGE.md` / `TRANSACTIONS.md` の index / lock 記述、`.jsonc` → `.toml` 統一、
  `PACKAGE.md` の `--fetch`、`OFFICIAL-SITE.md` の addon URL、`HANDOVER.md` / `CI.md` の
  monorepo 残滓、`verify/README.md` の spec 件数。
- **D2 lines**: `line branchline copy` / `adopt`、`.metro_branchline/sidelines.toml`
  （fork registry）、`.metrobranch-ignore`。
- **D3 lines**: sideline `merged_into`、`line list --all` / `line show` の tombstone 表示、
  end/close の SPEC 整合（自動 merge しない）。
- **D4 CLI**: 短縮 usage の v1.1 フラグ、`diff --staged <rev>`、`gc --sidelines` の
  不正フラグ拒否、`official revoke` の TTY 確認（`--yes`）、`addon install` の URL エラー。
- **D5 fsck**: `fsck --all-lines` が branchline fork Mount を line ごとに解決。

残る既知の限界: `fsck`（単一 line、branchline 内）は central 解決のまま、
fork pack の `line_id` は未検証、`.metrobranch-ignore` は branchline root のみ。
