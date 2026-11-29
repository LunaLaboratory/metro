# metro 引き継ぎ資料

- 日付: 2026-11-06
- リポジトリ: `D:\Workspace\worktree\metro`（branch `metro`）
- プロジェクト: `projects/software/metro`
- 担当: [tsubame](.agents/registry/tsubame.md)（kite(v1) から引き継ぎ）
- 現在地: v0.1.x hardening の主要項目（R1 / R3 / R4 / R7 / R8 / D3a、D5 の v0.1.x 部分）完了

> **2026-11-26 追記**: 本文は 2026-11-06 時点の記録。最新の現在地は §12、
> v0.3.0 の成果物は `docs/V0.3-RELEASE.md` を参照。

---

## 1. 最初に読むもの

1. `README.md` — ビルド、コマンド、範囲
2. `docs/DECISIONS.md` — 決定済み / 決議待ち
3. `docs/ROADMAP.md` — フェーズと次タスク
4. `docs/VERIFICATION.md` — 仕様適合マトリクス、レビュー対応
5. `docs/RELIABILITY.md` — fsck / crash / fault injection
6. `docs/STRESS-TEST-2026-11-04.md` — 実運用負荷試験
7. `docs/PERF-2026-11-05.md` — 10k files 性能
8. `docs/HANDOVER.md`（本書）

規範（v0.1）:

- `docs/FORMAT.md` — object / index / ref / config
- `docs/STORAGE.md` — 永続化・atomic write・single writer
- `docs/TRANSACTIONS.md` — commit point と index.next
- `docs/RECOVERY.md` — 起動時復旧と fsck
- `docs/COMMANDS.md` — CLI 契約

---

## 2. 現在の状態

### 実装済み

- `init` / `add`（再帰・`-A`） / `commit` / `status` / `log` / `diff` / `show`
- `checkout`（staged 変更は拒否、`--force` で明示上書き）
- `reset --soft|--mixed` / `fsck`（`--rebuild-index` / `--prune-temp`） / `recover`
- 単一 line、single writer / multiple reader、`critical` durability、`index.next`
- audit（plain append）、fault injection（`fault` feature、dev のみ）、実プロセスクラッシュテスト

### 検証済み

- workspace **171 tests**、fault **112 tests**（Windows）
- WSL2 Ubuntu 24.04 / ext4 でも同じテストが通る（`scripts/ci-wsl.ps1`）
- 10k files: status 0.95 s（Windows）/ 0.15 s（WSL）、commit 0.67 s / 0.53 s
- 並列 120 commit / 120 add / 720 read、実プロセス kill 12 回、`.metro` 破壊 7 種（`STRESS-TEST-2026-11-04.md`）
- WSL2 VM 強制終了 13 回で `fsck` 0
- **QEMU + Ubuntu 24.04 で D1 完了: ランダム 50 サイクル + 境界別 50 サイクル。全 100 サイクルで `fsck` 0、untracked 消失 0**（`docs/VM-POWERLOSS.md`）
- 外部再レビュー（2026-11-07）: **Blocker 0 / High 0**。Medium 2 件は修正済み、Low は `VERIFICATION.md` §11 に記録

### 未完了

| ID | 内容 | 備考 |
|---|---|---|
| R5 | fault feature の release 分離 | v0.1.x は CI 検査済み（D5）。crate 分離は v0.2 |
| R6 | `max_path_bytes` の config 貫通 | 完了（v0.2.3 で全経路に貫通） |
| R10 | 100k files / repo 全体の fuzz | decode fuzz は完了（`metro-fuzz`、1M 回）。100k は v0.2.3 |
| — | branch / merge / remote / tag / team features | v0.2 / v0.3 |

---

## 3. ビルドとテスト

### Windows

```powershell
cd D:\Workspace\worktree\metro\projects\software\metro
cargo fmt --all -- --check
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked
cargo clippy --workspace --all-targets -- -D warnings
```

- `rust-toolchain.toml` で 1.80 固定。`Cargo.lock` は commit 済み。
- `blake3 1.5.5` / `jobserver 0.1.32` / `indexmap 2.7.1` は Cargo 1.80 の MSRV 制約で固定。
- release: `cargo build --release -p metro-cli --locked` → `target/release/metro.exe`

### WSL2 Ubuntu x86_64（ext4）

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File projects\software\metro\scripts\ci-wsl.ps1
```

- 既定 distro: `Ubuntu-24.04`
- `CARGO_TARGET_DIR=/home/nekomakura/metro-target`
- ソースは `/mnt/d/...`、ビルド成果物は ext4 側。**`/mnt/*` を repo root にしない**（9p）。

---

## 4. 環境（実機の状態）

| パス | 内容 |
|---|---|
| `F:\metro\operational` | 負荷試験環境（1,401→3,184 files、106 commits） |
| `F:\metro\operational\repos\app` | メイン負荷試験 repo |
| `F:\metro\operational\repos\clean` | 破壊試験用スナップショット |
| `F:\metro\operational\repos\tamper` | 破壊試験の作業コピー |
| `F:\metro\operational\scripts` | 00〜06 の負荷試験スクリプト |
| `F:\metro\operational\results` | 生 JSON + `summary.md` |
| `F:\metro\operational\bin\metro.exe` | release バイナリ |
| `F:\metro\perf\repo10k` | Windows 10k files repo |
| `/home/nekomakura/metro-100k/repo` | WSL ext4 100k files bench repo |
| `F:\metro\perf\bench100k.sh` | 100k bench スクリプト |
| `F:\metro\perf\10k_perf.ps1` | 10k 計測 |
| `F:\metro\perf\wsl10k.sh` | WSL ext4 10k 計測 |
| `F:\metro\vm` | VM crash スクリプト、QEMU イメージ、ログ |
| `F:\metro\vm\images\noble-amd64.img` | Ubuntu 24.04 cloud image（QEMU root, snapshot） |
| `F:\metro\vm\images\data.img` | 2 GB ext4（repo + metro + boot.sh） |
| `F:\metro\vm\images\seed.img` | cloud-init NoCloud seed |
| `F:\metro\vm\images\mode.img` | crash / check / boundary 切替用の生ディスク |
| `F:\metro\vm\images_boundary\*` | 境界別試験用イメージ（`metro-boundary` 入り） |
| `F:\metro\vm\qemu_powerloss_d1.ps1` | D1 ランダム 50 サイクル実行 |
| `F:\metro\vm\qemu_boundary_d1.ps1` | D1 境界別 50 サイクル実行 |
| `F:\metro\vm\build_images_boundary.sh` | 境界別イメージ作成 |
| `F:\metro\vm\d1_cycles.json` / `d1_boundary_cycles.json` | D1 生データ |
| `/home/nekomakura/metro-vm/repo` | WSL 内 VM crash repo |
| `/home/nekomakura/metro-target` | WSL ビルド target |
| `F:\metro\metro-sauce`, `F:\metro\metro-test` | 既存の空ディレクトリ。消さない |

- WSL distros: `Ubuntu-24.04`（既定）, `Ubuntu-26.04`, `kali-linux`, `docker-desktop`
- Hyper-V は存在するが、**現在のユーザーは管理者ではない**ため `Get-VM` / 電源断は不可。QEMU で代替済み。
- QEMU は `C:\Program Files\qemu`。WHPX が使える。

---

## 5. 再現手順

### 負荷試験

```powershell
powershell -File F:\metro\operational\scripts\01_concurrent_commits.ps1
powershell -File F:\metro\operational\scripts\02_add_contention.ps1
powershell -File F:\metro\operational\scripts\03_ci_storm.ps1
powershell -File F:\metro\operational\scripts\04_process_kill.ps1
powershell -File F:\metro\operational\scripts\05_tamper.ps1
powershell -File F:\metro\operational\scripts\06_conflicts.ps1
```

注意: 既存 repo を前提にするスクリプトがある。`00_setup.ps1` は `.metro` がある場合に停止する。

### 10k 性能

```powershell
powershell -File F:\metro\perf\10k_perf.ps1
wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/perf/wsl10k.sh
```

### WSL VM クラッシュ（VM termination）

```powershell
wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/wsl_vm_prep.sh
powershell -File F:\metro\vm\wsl_vm_crash.ps1
```

結果は `F:\metro\operational\vm\wsl_vm_crash.json` と `logs/`。

### QEMU + Ubuntu 24.04 電源断近似（D1 完了）

```powershell
# イメージ作成（初回のみ）
wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/build_images.sh
wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/build_images_boundary.sh

# 1 サイクル
powershell -File F:\metro\vm\qemu_powerloss_poc.ps1

# D1: ランダム 50 サイクル
powershell -File F:\metro\vm\qemu_powerloss_d1.ps1 -Rounds 50 -StartRound 1

# D1: 境界別 50 サイクル（5 境界 x 10）
powershell -File F:\metro\vm\qemu_boundary_d1.ps1
```

- root は cloud image の `snapshot=on`、data は `cache=unsafe`。
- ランダム: crash モードで commit ループ → 35〜54 秒後に QEMU を強制終了 → check モードで `recover` / `fsck`。
- 境界別: `metro-boundary <point>` が指定 fault point で `exit(134)` → `sync` せず `poweroff -f`。
- 結果: **ランダム 50 + 境界別 50 = 100 サイクルすべて `fsck` 0、untracked sentinel 消失 0**。
- 生データ: `F:\metro\vm\d1_cycles.json`、`d1_boundary_cycles.json`、`logs\d1_cycle_*`、`logs_boundary\`、`F:\metro\vm\README.md`。

### Hyper-V 電源断（任意・要管理者）

QEMU で代替済み。Hyper-V を使う場合:

```powershell
Start-VM -Name metro-test
# VM 内で commit ループ
Stop-VM -Name metro-test -TurnOff
Start-VM -Name metro-test
# metro recover; metro fsck
```

合格条件（D1・達成済み）:

- 境界ごと 10 回 + 全体 50 サイクル（2026-11-06 に完了）
- `fsck` 0 errors
- ref→missing object 0
- 新規 untracked の消失 0
- orphan / 不完全 audit は許容

---

## 6. 設計の要点（触る前に）

- object は immutable / content-addressed。header は非圧縮、payload は zstd。
- commit point は **ref の atomic replace**。object → index.next → ref → index の順。
- ref は存在しない object を指してはならない。`verify_new_commit` が新 tree を検証。
- `index.next` は head + generation で照合し、apply / discard を決める。
- writer lock は persistent `locks/write.lock`。stale lock を消さない。
- checkout は untracked を削除しない。staged は拒否、`--force` でも untracked は保護。
- `.metro` 配下を worktree entry にしない。
- Windows の reparse / symlink は拒否。`/mnt/*` は 9p のため非対応。

---

## 7. 既知の制約・リスク

1. **電源断は QEMU による近似**。D1 はランダム 50 + 境界別 50 を完了（全 `fsck` 0）。`cache=unsafe` は書き込みキャッシュ消失の近似であり、ハードウェア電源断ではない。
2. Hyper-V は管理者権限が必要（`Get-VM` は access denied）。QEMU で代替済み。
3. **初回 `add .` が遅い**（10k で Windows 18.6 s / WSL 44 s）。
4. `status` は全ファイルをハッシュする。大規模化には stat cache が必要。
5. `--all-features` で fault hook が production に入り得る。
6. `max_path_bytes` は 32,767 固定。異なる config 値は `Config` エラー（D8、貫通は v0.2.3）。
7. branch / merge / remote / tag は未実装（v0.2 / v0.3）。
8. Windows の directory fsync は no-op、`ReplaceFileW` のメタデータ保持は未使用。

---

## 8. 決議待ち（次に決める）

決定済み: D1–D10（D7 = branchline は line + external checkout、D9 = GC は明示のみ + tombstone root、D10 = 署名は v0.2.5）。

- D11: merge の範囲
- D12: remote / 認証

詳細は `docs/DECISIONS.md`。

---

## 9. 直近の次タスク

1. v0.3 性能ワークストリーム: D13 / D14 を決議し、BENCHMARK.md の環境を整備（`PERF-ADVISORY-2026-11-08.md`）
2. fault feature の crate 分離（R5、v0.2）
3. 初回 `add .` の性能改善（batch / 圧縮 / fsync のまとめ）
4. branchline の `remove` / orphan 検出 / `branchline_root` 設定

---

## 10. 記録と運用

- 作業ログ: `tools massanger tsubame write cmd|commit|miss ...`
- エージェント間: `.agents/space/agentschat.md`
- 変更履歴: `CHANGELOG.md`
- ミス: id=21（VERIFICATION.md の PowerShell 文字化け、修正済み）
- commit identity: `tsubame <tsubame-v1-metro@agents.nekomakura.space>`
- 主要 commit:
  - `dac78803` D1–D4 / staged checkout 拒否
  - `1c566d81` checkout --force
  - `515ba57d` 実運用負荷試験
  - `38edd2f3` R4 args_os
  - `b473917b` fsck の長い親チェーンを反復化（D1 で発見）
  - 以降の handover / R3 / WSL CI / D1 は `git log` 参照

## 11. 触らないもの

- `F:\metro\metro-sauce` / `F:\metro\metro-test`（既存。空だが削除しない）
- `F:\metro\operational\repos\clean`（破壊試験の基準スナップショット）
- `/home/nekomakura/metro-vm/repo`（VM crash の証跡）
- 他 worktree / `.agents/` の他者領域

## 12. 2026-11-26 現在地（追記）

### 状態

- 版: **v1.0.0**（tag `releases/metro/v0.3.0`〜`v1.0.0`、`metro --version` = `metro 1.0.0`）
- branch: `metro`（standalone repo。`E:\metro`）
- 最新の計画: `docs/ROADMAP.md`、決定: `docs/DECISIONS.md`、
  リリース: `docs/V1.0-RELEASE.md`、freeze: `docs/FORMAT-FREEZE.md`
- SDK: `@neko-makura/metro-addon-sdk` 0.3.0 を npm 公開済み
- 配布物: `release/v1.0.0/v1-0-0.tar.gz`
  （Windows / Linux x86_64 / Linux aarch64 同梱、BLAKE3 付き）
- 公開: `https://nekomakura.space/metro`（旧 `https://metro.nekomakura.space` は 301）。
  1.0.0 の package を公開済み（index `latest` 1.0.0）。
- 公開ゲート: 0.3.1 は native gate green。0.3.2〜1.0.0 の aarch64 は cross-build。
  glibc 2.17。pack v2 delta は `gc --pack --delta` の opt-in。
  1.0.0 の公開 tar は RPi4（<rpi-host>）で smoke 済み。
- 信頼性: `docs/RELIABILITY-V1.md`、性能: `docs/PERF-V1.md`。
  glibc 2.17。pack v2 delta は `gc --pack --delta` の opt-in。
  0.3.8 の公開 tar は RPi4（<rpi-host>）で smoke 済み。

### v0.1 以降の主な追加

- v0.2: line / branchline / sideline、chunking / pack / GC、Ed25519 署名 / policy
- v0.3: merge / remote（CLI 無効）/ view / pin / `reset --hard` / addon / package
- 最適化: VRW（write を `metro-vrw` に集約）、`metro-storage` read-only、unsafe durability、
  read path（status / diff / fsck）、typed ObjectId、index v2
- 安全性: `metro index rebase`、push 受信の repo + line lock（O-1）

### 開発環境の変化

- WSL は現在 **Ubuntu-26.04 のみ**（Ubuntu-24.04 はこのマシンから消えている）。
  `scripts/ci.sh` は distro 非依存。`/mnt/d/...` を repo root にしない方針は継続。
- CI は Linux 側で zigcc を CC / linker に使う（`scripts/ci.sh` / 旧 `run_ci.sh`）。
- Windows の full test は `cargo test --workspace --locked`、
  fault は `cargo test -p metro-core --features fault --locked`。

### 次にやる候補

1. v1.1: addon daemon / 自動実行（D25）、`metro-sync`（op log 同期）
2. 信頼性の残り: backup/restore の drill 自動化、pack / TOML / remote の fuzz
3. 性能: `status < 200 ms`（walk 下限）、pack への直接 add、Incremental Filesystem Scanning
4. 公式サイトの未決（`api` フィールド / `_latest.maps` / 版保持 / 承認フロー）
5. freeze 後は format 変更を major bump + migration のみ許可する

### 触る前に読むもの

- `docs/SPEC.md` §8.1.2（index rebase）、`docs/RECOVERY.md` §2.2（RebaseRequired）
- `docs/WRITE-BOUNDARY.md`（V4/V5）、`docs/VRW.md` / `VRW-API.md`
- `docs/PARALLEL-PLAN.md`（`repository.rs` は同時編集しない）
- `docs/DOC-VERSIONS.md`（仕様文書は追記方式）
