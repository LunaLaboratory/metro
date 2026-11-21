# metro

Git に似た操作感を持つ独自のバージョン管理システムです。branch と worktree を `line` に統合する構想ですが、v0.1 は **単一 line（central）の最小核** に絞っています。

## 状態

v0.1 のローカル最小核は実装済みです。`metro-format` の object encode/decode、`metro-storage` の loose object store / writer lock、`metro-core` の init / ref / index / commit pipeline / status / diff / checkout / reset / fsck / fault injection、`metro-cli` の全 v0.1 コマンドが動きます。

サポート対象は **Windows 11 NTFS** と **WSL2 Ubuntu x86_64（ext4）** です。ARM64 はリリース前の cross-check と RPI4 実機 smoke のみ対象です（`docs/DECISIONS.md` D27 / `docs/RELEASE.md`）。

- `crates/metro-domain`: 型・不変条件（std のみ）
- `crates/metro-format`: wire format（blake3）
- `crates/metro-storage`: loose object store / zstd / writer lock
- `crates/metro-core`: repository / index / ref / commit / status / diff / worktree / recovery / fsck
- `crates/metro-sign`: Ed25519 adapter
- `crates/metro-package`: package / addon の manifest と `.maps`（D23 P1/P2 の形式層）
- `crates/metro-cli`: `metro` バイナリ
- `crates/metro-test-support`: crash/failure test support（dev only）
- `crates/metro-fuzz`: decode fuzz（dev only、CI で 1M 回）
- `addon/` / `package/`: v0.2 以降の設計メモ（P1-P4 実装済み、daemon は v0.4）
- `sdk/`: `@neko-makura/metro-addon-sdk`（TypeScript、Timetable v0.1 / MetroAPI v1・v2 クライアント）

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
- `docs/REMOTE.md`: remote プロトコル v1（SSH / fetch / push / pull / clone、D12）
- `docs/CI.md`: CI/CD（local runner / PR CI / nightly benchmark）
- `docs/RELEASE.md`: リリース手順（ARM64 cross-check / RPI4 smoke / SDK publish、D27-D29）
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

## v0.1 の範囲

- `init` / `add` / `commit` / `status` / `log` / `diff` / `show` / `checkout`
- `reset --soft` / `reset --mixed`
- `fsck`
- 単一 line（`central`）
- single writer / multiple reader
- `critical` durability
- `index.next` による commit 後の index 追従

v0.1 に含めない:

- tag / line / change / end / close / branchline / sideline
- merge / remote / clone / push / pull
- chunking / packfile / gc / view / pinned
- owners / policy / keys / signatures / hash-chain audit
- `reset --hard`
- addon / package

## 使い方

```sh
metro init
metro add .                 # ディレクトリは再帰
metro add -A                # tracked の変更・削除を stage
metro commit -m "message"
metro status [--short] [--json]
metro log [-n <count>] [--oneline]
metro diff [--staged] [<rev>] [<rev1> <rev2>] [-- <path>...]
metro show <rev>
metro checkout [--force] <rev>
metro reset --soft|--mixed <rev>
metro fsck [--rebuild-index] [--prune-temp]
metro recover
metro gc [--dry-run] [--pack | --prune-packed | --compact]
metro gc --pack            # loose object を 1 つの pack にまとめる（loose は残す）
metro gc --prune-packed    # pack に検証済みコピーがある loose の重複を削除
metro gc --compact         # 複数 pack を 1 つに統合（重複除去・旧 pack 退役）
```

- pack 化の典型的な流れ: `metro gc --pack` → `metro gc --prune-packed`（以後の読み込みは pack から）。
- pack は増分で溜まるため、必要に応じて `metro gc --compact` で 1 つにまとめる。

- `<rev>` は `HEAD` / `@` / `b3:<hex>` / 8 文字以上の一意な hex 省略形。
- `--repo <path>` でリポジトリを明示できる。
- `--json` は `status` / `log` / `commit` / `show` / `fsck` で使える。
- `init` の user は `METRO_USER_NAME` / `METRO_USER_EMAIL`、なければ `USERNAME` から作る。

## ビルド

```sh
cargo check --workspace
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked
cargo run --release -p metro-fuzz -- 1000000
```

## 設計の要点

- object は immutable、content-addressed
- ref 更新は単一ファイルの atomic replace。これが commit point
- object を fsync してから ref を更新する
- untracked file は暗黙に削除しない
- index は再構築可能なキャッシュ
- writer は repo-wide lock。reader は lock を取らない
- 不明な format / version / kind は拒否する

## 実装順

1. `FORMAT.md` の test vector を固定（完了）
2. object store / writer lock（完了）
3. ref / index / init / commit pipeline / index.next（完了）
4. fsck / 状態ベース crash test / fault injection（完了）
5. CLI の最小コマンド（完了）
6. status / log / diff / show / checkout / reset（完了）
7. 実プロセス kill / Linux / ARM64 実機検証（未）

branchline / sideline / chunking / owners / policy / keys / merge / remote は v0.2 以降です。
