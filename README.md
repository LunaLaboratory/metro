# metro

Git に似た操作感を持つ独自のバージョン管理システムです。branch と worktree を `line` に統合し、1 リポジトリで複数 line を扱えます。

## 状態

**v1.0.1**（2026-11-30）。v1.0 で on-disk format を freeze し、1.0.1 で監査で見つかった merge / tag / gc の欠陥を修正しました。

サポート対象は **Windows 11 NTFS** と **WSL2 Ubuntu x86_64（ext4）** です。ARM64 はリリース前の cross-check と RPI4 実機 smoke のみ対象です（`docs/DECISIONS.md` D27 / `docs/RELEASE.md`）。

- `crates/metro-domain`: 型・不変条件（std のみ、typed ObjectId）
- `crates/metro-format`: wire format（blake3）
- `crates/metro-storage`: read-only の object store / pack reader / zstd
- `crates/metro-vrw`: 書き込み境界（repo / line lock、object / ref / index / worktree write、durability）
- `crates/metro-core`: repository / index / ref / commit / status / diff / worktree / recovery / fsck / merge / remote / view / addon
- `crates/metro-sign`: Ed25519 adapter
- `crates/metro-package`: package / addon の manifest と `.maps`（D23 P1/P2 の形式層）
- `crates/metro-cli`: `metro` バイナリ
- `crates/metro-test-support`: crash/failure test support（dev only）
- `crates/metro-fuzz`: decode fuzz（dev only、CI で 1M 回）
- `addon/` / `package/`: addon / package の設計メモ（daemon は v0.4）
- `sdk/`: `@neko-makura/metro-addon-sdk` 0.3.0（TypeScript、Timetable v0.1 / MetroAPI v1・v2 クライアント）
- `release/v1.0.1/`: 配布用 `v1-0-1.tar.gz`（Windows / Linux x86_64 / Linux aarch64）と checksums

## ドキュメント

v0.1 の規範:

- `docs/FORMAT.md`: object / index / ref / config の wire format（唯一の正本）
- `docs/STORAGE.md`: 永続化・原子性・single writer・データ安全
- `docs/TRANSACTIONS.md`: commit point と障害時の扱い
- `docs/RECOVERY.md`: 起動時復旧と fsck
- `docs/COMMANDS.md`: v0.1 の CLI 契約
- `docs/ARCHITECTURE.md`: crate 構成と依存方向
- `docs/FILESYSTEM.md`: OS / FS ごとの保証とテスト対象
- `docs/SECURITY.md`: 脅威モデルと必須対策
- `docs/RELIABILITY.md`: fsck / crash 状態テスト / 次の reliability 作業
- `docs/VERIFICATION.md`: v0.1 仕様適合マトリクスとクラッシュ検証
- `docs/ROADMAP.md`: v0.1.x hardening から v1.0 までの計画
- `docs/V0.2-LINE.md`: v0.2.0 line 基本の設計（2026-11-07）
- `docs/V0.2.1-BRANCHLINE.md`: v0.2.1 branchline の設計・実装（2026-11-07）
- `docs/V0.2.2-SIDELINE.md`: v0.2.2 sideline / Mount の設計（2026-11-07）
- `docs/V0.2.5-SIGNING.md`: v0.2.5 署名・owners / policy の設計（2026-11-08）
- `docs/DECISIONS.md`: 決定済み事項と決議待ち事項
- `docs/HANDOVER.md`: 引き継ぎ資料（環境・再現手順・既知の制約）
- `docs/PERF-2026-11-05.md`: 10k files 性能
- `docs/PERF-2026-11-07-100k.md`: 100k files 性能（WSL ext4）
- `docs/PERF-ADVISORY-2026-11-08.md`: 性能改善アドバイザリの評価
- `docs/BENCHMARK.md`: ベンチマーク方針（multi-VCS / cold-warm / durability）
- `docs/bench/2026-11-08-10k.md` / `-100k.md`: cold 位相別計測
- `docs/bench/2026-11-08-v2-10k.md` / `-v2-100k.md`: dir_sync バッチ / commit 検証分離の改善後
- `docs/bench/2026-11-09-parallel-add.md`: 並列 add（1/2/4/8/16 worker）
- `docs/bench/2026-11-08-D13-D14.md`: D13 / D14 判断材料
- `docs/PACK.md`: packfile v1 の形式・公開・検証・prune（D14）
- `docs/GC.md`: 到達可能性 GC の仕様（root 集合・repack 削除・D19 決定済み）
- `docs/FORMAT-FREEZE.md`: v1.0 の format freeze 宣言（版表・変更規則）
- `docs/PERF-V1.md`: v1.0 の性能基準値と回帰ゲート
- `docs/RELIABILITY-V1.md`: v1.0 の信頼性保証・backup/restore・復旧
- `docs/REMOTE.md`: remote プロトコル v1（SSH / fetch / push / pull / clone、D12）
- `docs/CI.md`: CI/CD（local runner / PR CI / nightly benchmark）
- `docs/RELEASE.md`: リリース手順（ARM64 cross-check / RPI4 smoke / SDK publish、D27-D29）
- `docs/V0.3-RELEASE.md`: v0.3（0.3.0〜0.3.8）のリリースノート・成果物・checksum
- `docs/V1.0-RELEASE.md`: v1.0.0 のリリースノート・成果物・checksum・既知の制限
- `docs/VIEW.md`: sparse view / pinned の仕様（D22）
- `docs/PACKAGE.md`: package / addon の仕様（D23 決定済み、P1-P4 実装済み）
- `docs/VRW.md`: VRW / unsafe / addon capability / official native の仕様（D30–D33、V3 実装中）
- `docs/DOC-VERSIONS.md`: 文書の版管理ルール（追記方式）
- `docs/VRW-API.md`: `metro-vrw` の型・lock・path・transaction 仕様
- `docs/ADDON-V2.md`: manifest = 2 / capability / grant / CLI 仕様
- `docs/OFFICIAL-TRUST.md`: official key set / allowlist / 失効仕様
- `docs/DURABILITY-UNSAFE.md`: durability unsafe の設定・CLI・警告仕様
- `docs/READ-PATH-PERF.md`: status / diff / fsck の最適化仕様
- `docs/PARALLEL-PLAN.md`: V3–V5 / addon / read path の並行実装計画（レーン・ファイル所有・受入条件）
- `docs/WRITE-BOUNDARY.md`: V4 write 境界チェックの仕組み・baseline・CI
- `docs/HEADSHOT-EXAM.md`: 致命的問題（Headshot-Exam）のルールと CI 集計
- `docs/METRO-API.md`: Addon 向け MetroAPI v1（読み取り専用、v1 凍結）
- `docs/METRO-API-V2.md`: Addon 向け MetroAPI v2（write / capability、v2）
- `docs/TIMETABLE.md`: Addon との stdio 双方向 RPC（Timetable v0.1、凍結）
- `docs/bench/2026-11-10-pack.md`: loose vs packed の fsck / commit / storage
- `docs/bench/2026-11-11-prune-packed.md`: `gc --prune-packed` 後の実運用状態の計測
- `docs/bench/2026-11-11-pack-build.md`: 並列 pack 構築と compaction
- `docs/bench/2026-11-12-status.md` / `docs/STATUS.md`: status 最適化と FS レイヤー方針
- `docs/bench/2026-11-21-w2w3-read-path.md`: status / diff / fsck の 100k 再測（W2/W3）
- `docs/bench/2026-11-12-checkout.md`: checkout の fsync バッチ化（D16）
- `docs/bench/2026-11-14-checkout-parallel.md`: checkout の並列化（C3-B）
- `docs/EXTERNAL-CHECK.md`: 低性能端末での検証手順（原本は `docs/external-check/`）
- `docs/handover/v0.1-line-task/`: v0.1 を渡して v0.2 line モデルを実装させる課題・受入テスト
- `docs/MRT.md`: Metro MRT（Git LFS 代替）構想
- `docs/VM-POWERLOSS.md`: QEMU + Ubuntu 24.04 電源断近似試験
- `DEPENDENCIES.md`: 依存と MSRV

構想・v0.2 以降:

- `docs/SPEC.md`: プロダクト構想
- `docs/TECH.md`: 技術構想
- `docs/LINES.md`: branchline / sideline 設計（v0.2 / v0.3）

矛盾する場合、v0.1 の format / storage / transaction / CLI は上記 5 文書を優先します。

## できること（v0.3）

- 基本: `init` / `add` / `commit` / `status` / `log` / `diff` / `show` / `checkout` / `reset --soft|--mixed|--hard` / `fsck` / `recover`
- line: `tag` / `line add|list|show|rename` / `change` / `end` / `close`
- branchline: `line branchline add|list|remove|copy|adopt`
- sideline: `line sideline add|list|merge|restore|remove|import`（Mount tree entry）
- ストレージ: chunking（閾値は repo 単位） / pack / `gc --pack|--prune-packed|--compact` / 到達可能性 GC
- 署名: `key generate|list|trust|revoke` / `verify` / commit v2 / owners / policy / audit hash chain
- 協調: `merge`（3-way、`--abort`） / view（sparse） / pin（GC root）
- remote: `remote add|list` / `fetch` / `push` / `pull` / `clone` / `serve`（SSH / `file://`、署名必須・fast-forward のみ）
- addon / package: `.maps` の build / install / verify / grant / apply / run、official project key 1本、`addon cache reflash --fetch`、MetroAPI v2
- durability: `critical`（既定） / `unsafe`（fsync のみ省略。gc / pack / prune は critical 固定）
- 配布: Windows 11 / Linux x86_64（glibc 2.17 以上）/ Linux aarch64（glibc 2.17 以上）
- ignore: `.gitignore` / `.metroignore`（各ディレクトリ、`add --force`、`status` は ignored untracked を非表示）
- symlink: 保存しない。`add` は警告して skip。Windows の case-only rename は `add -A` で commit 可能
- index: v2（`base_head` / `base_assumed`）、`metro index migrate`、`metro index rebase`
- pack: v1 既定 / v2 delta（`gc --pack --delta`、zstd dictionary、chain 1、同じ path の旧版を base に優先）。`gc --compact` は入力の版を引き継ぐ
- SDK: `@neko-makura/metro-addon-sdk` 0.3.0

v0.3 に含めない（v0.4 以降）:

- addon daemon / 自動実行（D25）
- `metro-sync`
- addon index の公開運用（未決 4 件）とユーザー global ignore

## 使い方

```sh
metro init
metro add .                 # ディレクトリは再帰（.gitignore / .metroignore を適用）
metro add -f ignored.log    # ignore された file を明示的に追加
metro add -A                # tracked の変更・削除を stage
metro commit -m "message" [--amend] [--sign <key-id>]
metro status [--short] [--json]
metro log [-n <count>] [--oneline] [<rev>|A..B]
metro diff [--staged] [--all] [<rev>] [<rev1> <rev2>] [-- <path>...]
metro show <rev>
metro checkout [--force] <rev>
metro reset --soft|--mixed|--hard <rev>
metro fsck [--rebuild-index] [--prune-temp] [--orphans]
metro recover
metro gc [--dry-run] [--prune-now] [--grace-days <N>] [--force]
         [--pack | --prune-packed | --compact | --sidelines] [--delta | --no-delta]
metro tag [<name>] [<rev>] | metro tag -d <name>
metro line add <name> [--from <rev>] | metro line list | metro line show <name>
metro change <name|id> | metro end <name|id> [--reason <text>]
metro merge <rev> [--abort] [--sign <key-id>] [-m <msg>]
metro view set|add <name> <path>... | metro view apply <name> | metro view clear
metro pin add <name> <rev|id> | metro pin list | metro pin remove <name>
metro key generate | metro key import <file> | metro key trust <id> [--pub <file>] | metro verify
metro fetch | metro push | metro pull [--sign <key-id>]
metro addon build <dir> --key <id> --out <file>
metro addon install <file> | metro addon run <name> -- <args>...
metro index migrate [--force] | metro index rebase [--from <rev>] [--ours|--theirs]
metro migrate [--check]
```

- pack 化の典型的な流れ: `metro gc --pack` → `metro gc --prune-packed`（以後の読み込みは pack から）。
- pack は増分で溜まるため、必要に応じて `metro gc --compact` で 1 つにまとめる。
  v2 delta pack をまとめるときは v2 + delta を再試行する（`--no-delta` で v1 に落とせる）。
- `metro recover --list` / `--to <commit>` と `metro fsck --prune-corrupt` で、壊れた HEAD と到達不能な破損 object を復旧できる。
- `metro log <rev>` / `log A..B` / `HEAD~N` / `HEAD^N` が使える。`commit --amend` は HEAD を置き換える。
- `metro gc` は既定で報告のみ。`--prune-now` で削除（`--grace-days` 既定 14、`--force` で age 無視）。
- `metro gc --sidelines` は sideline の store の到達不能 object を削除する（`--dry-run` / `--json`）。
- `metro line sideline import <path> --from <pack-dir>` で sideline を別 repo から取り込める。
- `line end` / `close` は branchline checkout を安全に処理する（未 merge の fork sideline は `--force` が必要）。
- `metro diff` は既定で tracked のみ。`--all` で untracked / ignored を含める。
- `metro checkout <rev>` は HEAD を動かさない（注記を表示）。戻すには `metro checkout HEAD`。
- `line branchline copy <src> <dst>` / `adopt <name>` で checkout を複製・登録（line id と fork sideline は再発行）。`.metrobranch-ignore` は branchline 内で有効。
- `line list --all` / `line show` は終了した line（tombstone）も表示する。
- `line sideline list --json` は merge 済みの fork に `merged_into` を出す。
- `official revoke` は TTY で確認する（`--yes` で省略）。
- `metro key import <file>` / `key trust <id> --pub <file>` で署名鍵を取り込む。`pull --sign` で merge に署名。
- `metro index rebase` は外部 push で index の base がずれたとき、staged を保ったまま載せ替える。
  conflict は `--ours` / `--theirs`、v1 index の base は `--from <commit>`、破棄は `--discard-staged`。
- `<rev>` は `HEAD` / `@` / `b3:<hex>` / 8 文字以上の一意な hex 省略形。
- `--repo <path>` でリポジトリを明示できる。
- `--json` は `status` / `log` / `commit` / `show` / `fsck` / `index` / `addon` などで使える。
- `init` の user は `METRO_USER_NAME` / `METRO_USER_EMAIL`、なければ `USERNAME` から作る。
- 環境変数: `METRO_WORKERS` / `METRO_CHECKOUT_WORKERS` / `METRO_PACK_WORKERS` / `METRO_LINE`。

## ビルド

```sh
cargo check --workspace
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo run --release -p metro-fuzz -- 1000000
```

WSL（ext4）の full CI は `sh scripts/ci.sh`。10 spec + perf gate + fuzz + deny/audit を実行する。
リリース手順は `docs/RELEASE.md`、v1.0.0 の成果物は `docs/V1.0-RELEASE.md`。

## セキュリティと暗号化

- object store は**暗号化しない**。BLAKE3 による完全性検証と Ed25519 commit 署名のみを提供する。
- addon は **OS sandbox で実行されない**。capability は Metro API の write を制限するが、
  addon プロセスはユーザー権限でファイルシステムやプロセスにアクセスできる。
  信頼できる addon だけを実行すること。
- 秘密情報を repo に置く場合は、OS のディスク暗号化など別層の保護を使う。

## 設計の要点

- object は immutable、content-addressed
- ref 更新は単一ファイルの atomic replace。これが commit point
- object を fsync してから ref を更新する（`unsafe` は fsync のみ省略）
- untracked file は暗黙に削除しない
- index は再構築可能なキャッシュ（v2 は base を保持する）
- writer は repo lock → line lock の順で排他。reader は lock を取らない
- 書き込みは `metro-vrw` に集約し、`metro-storage` は read-only（V4/V5）
- 不明な format / version / kind は拒否する

## リリース

- 現在: **v1.0.1**（2026-11-30）。`metro --version` は `metro 1.0.1`。
- `metro` ブランチは v1.1 / v1.2 の変更（CLI UX / lines）を含む（未リリース）。
- 配布物: `release/v1.0.1/v1-0-1.tar.gz`
  （`windows-x86_64/metro.exe` / `linux-x86_64/metro` / `linux-aarch64/metro`）。
- 公開: `https://nekomakura.space/metro`（旧 `https://metro.nekomakura.space` は 301）。
  1.0.0 で format freeze を宣言し、delta pack の path hint、
  `gc --compact` の v2 保持、`index rebase` の mount 対応を含む。
- checksum と公開手順: `docs/V1.0-RELEASE.md` / `docs/OFFICIAL-SITE.md` §22。
- SDK: `@neko-makura/metro-addon-sdk` 0.3.0（npm 公開済み）。
- ARM64 / RPi4 の release gate は 2026-11-27 に green。1.0.0 の aarch64 は Zig cross-build で、
  2026-11-30 に公開 tar を RPi4（<rpi-host>）で smoke 済み。
- 1.0.1 は公式サイトに公開済み（2026-11-30、index `latest` 1.0.1）。
