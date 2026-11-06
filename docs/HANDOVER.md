# metro 引き継ぎ資料

- 日付: 2026-11-05
- リポジトリ: `D:\Workspace\worktree\metro`（branch `metro`）
- プロジェクト: `projects/software/metro`
- 担当: [kite](.agents/registry/kite.md)
- 現在地: v0.1 ローカル最小核 + v0.1.x hardening の一部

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

- workspace **109 tests**、fault **70 tests**（Windows）
- WSL2 Ubuntu 24.04 / ext4 でも同じテストが通る（`scripts/ci-wsl.ps1`）
- 10k files: status 0.95 s（Windows）/ 0.15 s（WSL）、commit 0.67 s / 0.53 s
- 並列 120 commit / 120 add / 720 read、実プロセス kill 12 回、`.metro` 破壊 7 種（`STRESS-TEST-2026-11-04.md`）
- WSL2 VM 強制終了 13 回で `fsck` 0
- **QEMU + Ubuntu 24.04 で crash → kill → check を 4 サイクル。すべて `fsck` 0**（`cache=unsafe` で ext4 メタデータ破損も実際に発生し復旧）

### 未完了

| ID | 内容 | 備考 |
|---|---|---|
| R1 | VM 電源断試験 | QEMU + Ubuntu 24.04 で 4 サイクル成功。D1 の 50 サイクルは未実施 |
| R4 | 非 UTF-8 argv | CLI は `std::env::args()` のまま |
| R5 | fault feature の release 分離 | `--all-features` で production に入り得る |
| R6 | `max_path_bytes` の config 貫通 | 32,767 固定 |
| R7 | format の厳密性（timestamp / NUL / 未ソート index / flags） | 未対応 |
| R10 | 100k files / fuzz | v0.2 / v0.1.x 後半 |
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
| `F:\metro\perf\10k_perf.ps1` | 10k 計測 |
| `F:\metro\perf\wsl10k.sh` | WSL ext4 10k 計測 |
| `F:\metro\vm` | VM crash スクリプト、QEMU イメージ、ログ |
| `F:\metro\vm\images\noble-amd64.img` | Ubuntu 24.04 cloud image（QEMU root, snapshot） |
| `F:\metro\vm\images\data.img` | 2 GB ext4（repo + metro + boot.sh） |
| `F:\metro\vm\images\seed.img` | cloud-init NoCloud seed |
| `F:\metro\vm\images\mode.img` | crash / check 切替用の生ディスク |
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

### QEMU + Ubuntu 24.04 電源断近似（実施済み）

```powershell
# イメージ作成（初回のみ）
wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/build_images.sh

# 1 サイクル
powershell -File F:\metro\vm\qemu_powerloss_poc.ps1

# 複数サイクル
powershell -File F:\metro\vm\qemu_powerloss_cycles.ps1 -Rounds 3
```

- root は cloud image の `snapshot=on`、data は `cache=unsafe`。
- crash モードで commit ループ → QEMU を強制終了 → check モードで `recover` / `fsck` → `poweroff`。
- 結果: 4 サイクルすべて `fsck` 0。`cache=unsafe` による ext4 メタデータ破損も実際に発生し、journal replay で復旧。
- 生データ: `F:\metro\vm\poc_result.json`、`qemu_cycles.json`、`logs/`、`F:\metro\vm\README.md`。

### Hyper-V 電源断（任意・要管理者）

QEMU で代替済み。Hyper-V を使う場合:

```powershell
Start-VM -Name metro-test
# VM 内で commit ループ
Stop-VM -Name metro-test -TurnOff
Start-VM -Name metro-test
# metro recover; metro fsck
```

合格条件（D1）:

- 境界ごと 10 回 + 全体 50 サイクル（現状 4 サイクル）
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

1. **電源断は QEMU で 4 サイクルのみ**。D1 の 50 サイクルと境界別 10 回は未実施。`cache=unsafe` は近似であり、ハードウェア電源断ではない。
2. Hyper-V は管理者権限が必要（`Get-VM` は access denied）。QEMU で代替済み。
3. **初回 `add .` が遅い**（10k で Windows 18.6 s / WSL 44 s）。
4. `status` は全ファイルをハッシュする。大規模化には stat cache が必要。
5. `args_os` 未対応。非 UTF-8 argv で panic し得る。
6. `--all-features` で fault hook が production に入り得る。
7. `max_path_bytes` は config 値でなく 32,767 固定。
8. branch / merge / remote / tag は未実装（v0.2 / v0.3）。
9. Windows の directory fsync は no-op、`ReplaceFileW` のメタデータ保持は未使用。

---

## 8. 決議待ち（次に決める）

- D5: fault feature の隔離（短期 CI 検査 / v0.2 で別 crate）
- D6: format のバージョン運用（v0.2 で v2 + migrate）
- D7: branchline モデル
- D8: `max_path_bytes` の貫通
- D9: GC の安全規則
- D10: 署名・policy の時期
- D11: merge の範囲
- D12: remote / 認証

詳細は `docs/DECISIONS.md`。

---

## 9. 直近の次タスク

1. QEMU で D1 の合格条件（境界 10 回 + 全体 50 サイクル）まで延長する
2. D5 / D6 を決議
3. `args_os` 対応（R4）
4. fault feature の release 分離（R5）
5. 初回 `add .` の性能改善（batch / 圧縮 / fsync のまとめ）
6. line 基本（tag / line add / change / end）の設計確定（v0.2.0）

---

## 10. 記録と運用

- 作業ログ: `tools massanger kite write cmd|commit|miss ...`
- エージェント間: `.agents/space/agentschat.md`
- 変更履歴: `CHANGELOG.md`
- ミス: id=21（VERIFICATION.md の PowerShell 文字化け、修正済み）
- commit identity: `kite <kite-v1-metro@agents.nekomakura.space>`
- 主要 commit:
  - `dac78803` D1–D4 / staged checkout 拒否
  - `1c566d81` checkout --force
  - `515ba57d` 実運用負荷試験
  - 以降の handover / R3 / WSL CI は `git log` 参照

## 11. 触らないもの

- `F:\metro\metro-sauce` / `F:\metro\metro-test`（既存。空だが削除しない）
- `F:\metro\operational\repos\clean`（破壊試験の基準スナップショット）
- `/home/nekomakura/metro-vm/repo`（VM crash の証跡）
- 他 worktree / `.agents/` の他者領域
