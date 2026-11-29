# 信頼性保証（v1.0）

v1.0 の信頼性は「committed データがプロセス kill / 電源断で失われないこと」と
「破損は検出され、黙って修復されないこと」を、`durability = critical` と
サポート対象 FS に限定して保証する。絶対値ではなく、**テストで固定された範囲**として扱う。

## 1. 保証すること

1. object は immutable / content-addressed。ref の replace が唯一の commit point。
2. `critical` モードでは、commit 済みの ref と object はプロセス kill 後に残る。
3. 電源断（FS の dirty cache 損失を含む）でも ref は old か new のどちらかで、
   混在しない（`fsck` 0）。
4. 破損（bitrot / torn copy / 不正な長さ・型・版）は `fsck` が検出する。自動修復はしない。
5. 復旧手順（`recover` / `index rebase` / `fsck --rebuild-index`）が文書化され、
   非破壊な経路が既定。
6. backup/restore の runbook があり、コピーに対して `fsck` で検証できる。

## 2. 保証しないこと（v1.0 の範囲外）

- `durability = unsafe`（fsync 省略）: 電源断で repo が読めなくなり得る。
- 信頼できない remote / 悪意ある server。remote は SSH 認証と trusted host 前提。
- 同時書き込み（single writer のみ）。
- OneDrive / ネットワーク FS / junction / reparse point の復元忠実性。
- 未マージの branchline / fork sideline の作業内容の backup
  （`LINES.md` のとおり中央 backup の対象外）。
- pack / config(TOML) / addon index / remote protocol の fuzz（v1.1 で拡張）。

## 3. commit point と順序

`TRANSACTIONS.md` のとおり:

1. object 書き込み + fsync
2. `index.next` 書き込み
3. ref replace（commit point）
4. index apply
5. audit 追記（best-effort）

`critical` では 1〜3 の fsync を省略しない。`unsafe` は 1 の fsync を省略する
（gc / pack / prune は critical 固定）。

## 4. 障害モデルと検証

| 障害 | 検証 | 場所 | CI |
|---|---|---|---|
| プロセス kill（in-process 境界） | 8 boundary で crash 後に再 open / fsck | `crates/metro-core/tests/fault_injection.rs` | yes |
| プロセス kill（実プロセス `exit(134)`） | commit / add / checkout / package の境界 | `crates/metro-core/tests/process_crash.rs` | yes |
| SIGKILL（strace 起点） | 9 操作 + fsync EIO | `verify/specs/v0_2_line_extreme.py` | yes |
| gc / pack 中の SIGKILL | pack publish / retire | `verify/specs/v0_3_storage.py` | yes |
| 電源断（QEMU `cache=unsafe`） | ランダム 50 + 境界 50 サイクル、fsck 0 | `docs/VM-POWERLOSS.md`（手動） | no |
| fsync EIO | コマンド失敗・repo は fsck clean | `v0_2_line_extreme.py` | yes |
| 破損 object / pack | 型・版・長さ・hash の拒否 | unit tests + `v0_3_storage.py` | yes |

VM の電源断は `cache=unsafe` による近似であり、ハードウェアの電源断そのものではない。
実行スクリプトは現状リポジトリ外にあり、v1.1 で同梱する（§9 の D5）。

## 5. fsck の範囲

- 検証する: object の magic / type / version / 長さ / hash、tree / commit の構造、
  ref / index の checksum、pack の end-to-end checksum と delta base の存在・同一 pack、
  audit chain、temp / `index.next`、到達可能性。
- `fsck --all-lines`: line / tag / tombstone / pin / addon session を加える。
- 検証しない: remote の ref、view、addon marker の意味、package registry、
  sideline の外部ストア。
- exit code: 0 = 正常、3 = 破損検出、4 = 修復が必要。読み取り専用で、
  修復は明示フラグのみ（`--rebuild-index` / `--prune-corrupt` / `--prune-temp`）。

## 6. 復旧 runbook

1. `metro recover`（`index.next` の apply / discard）。`RebaseRequired` は非破壊。
2. HEAD が壊れた場合: `metro recover --list` → `metro recover --to <commit>` →
   `metro fsck --prune-corrupt`。
3. index の不整合: `metro index rebase`（staged を保つ。mount 変更にも対応）を優先。
   `fsck --rebuild-index` は staged を捨てる。
4. 不明な場合は作業を止め、`.metro` をコピーしてから触る。

## 7. backup / restore

-  writers を止める（または FS snapshot を取る）。`objects/` と `packs/` は対でコピーし、
  `refs/` / `index` / `config.toml` の順にコピーする。
- コピー先で `metro fsck --all-lines`（exit 0）、`status`、`log -n 1`、`show` 1 件、
  `checkout --force HEAD` と内容確認を行う。
- 別パスへ復元した場合は branchline registry のパスと `remotes.toml` の `file://` URL を
  確認する。worktree は最後に checkout する。
- `metro clone` は 1 line の remote コピーであり backup ではない。
- 手順の詳細は `docs/STORAGE.md` §backup。v1.0 では drill の記録を
  `docs/RELIABILITY.md` に残す（コマンドと fsck の exit code）。

## 8. 悪意あるリポジトリ

- 脅威モデル: ローカルユーザーは信頼する。**内容**は信頼しない。
  decode 時に path traversal / symlink prefix / `.metro` への書き込み / 型・版・kind /
  count・長さ上限を検証し、panic せず拒否する。
- 証拠: object / index / pack / package の decode unit tests、package の 4,000 変異、
  `v0_3_storage.py` の破損 10 ケース。
- 未対応（v1.1）: pack / TOML / addon index / remote protocol の fuzz、
  悪意あるが形式上有効な repo fixture の一括実行。

## 9. fuzz

- `metro-fuzz` が object / index / ref の decoder を 1M iteration / CI で回す。
- 現状は seed 固定の決定論的ループで、pack / TOML / remote は対象外。
- v1.1 で corpus をディスクに置き、seed を可変にし、sanitizer / Miri を追加する。

## 10. v1.0 の既知の限界

| ID | 限界 | 影響 |
|---|---|---|
| L1 | `backup` / `restore` コマンドがない | runbook と drill で運用する |
| L2 | オンライン（無停止）backup の保証なし | 書き込みを止めるか snapshot が必要 |
| L3 | branchline / fork sideline の backup 対象外 | 未マージ作業は別途保存する |
| L4 | pack / TOML / remote の fuzz なし | 悪意ある入力の保証は decode 範囲に限る |
| L5 | VM 電源断テストが手動・リポジトリ外 | リリースゲートで手動実行する |
| L6 | Windows の復元忠実性（ACL / junction）対象外 | サポート外と明記 |
| L7 | 監査ログの外部 anchoring なし | hash chain までの保証 |
| L8 | 同時書き込み非対応 | single writer |
| L9 | `curve25519-dalek` 4.1.3 の RUSTSEC-2026-0620 | AVX-512 backend のみ。配布物（stable / generic target）は非該当。v1.1 で 5.1.0 + `ed25519-dalek` 3.x に更新 |

## 11. リリースゲート

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. fault / no-fault / fuzz / perf gate（`scripts/ci.sh`）
5. 手動: VM 電源断 1 回、backup/restore drill 1 回、100k 基準値の確認、RPi4 smoke
6. 記録: CI ログ、`fsck` の exit code、VM の生データ、drill の出力を残す

## 12. 再検証のトリガー

- format の変更（freeze 後は major bump）
- fsync / 書き込み順序の変更
- 新しいストレージ backend、pack の既定変更
- remote protocol の変更
