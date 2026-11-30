# metro 引き継ぎ資料

- 日付: 2026-11-06（§12 は 2026-11-30 更新）
- リポジトリ: `E:\metro`（standalone repo、branch `metro`）
- 担当: hibari（kite(v1) / tsubame から引き継ぎ）
- 現在地: v1.0.1。v1.1 / v1.2 の変更は `metro` に統合済み

> **2026-11-26 追記 / 2026-11-30 更新**: §2–§11 は 2026-11-06 時点の記録で、
> monorepo 時代の構成を含む。現行の standalone repo は `E:\metro` で、
> 最新の現在地は §12、履歴の切り出しは `docs/MIGRATION.md` を参照。
> v0.3.0 の成果物は `docs/V0.3-RELEASE.md`、v1.0 系は `docs/V1.0-RELEASE.md`。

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

規範:

- `docs/FORMAT.md` — object / index / ref / config
- `docs/STORAGE.md` — 永続化・atomic write・repo / line lock
- `docs/TRANSACTIONS.md` — commit point と index.next
- `docs/RECOVERY.md` — 起動時復旧と fsck
- `docs/COMMANDS.md` — CLI 契約

---

## 2. 現在の状態

### 実装済み

- `init` / `add`（再帰・`-A`） / `commit` / `status` / `log` / `diff` / `show`
- `checkout`（staged 変更は拒否、`--force` で明示上書き）
- `reset --soft|--mixed|--hard` / `fsck`（`--rebuild-index` / `--prune-temp` / `--prune-corrupt`） / `recover`
- 複数 line / branchline / sideline、repo + line lock、`critical` / `unsafe` durability、index v2
- audit（plain append）、fault injection（`fault` feature、dev のみ）、実プロセスクラッシュテスト

### 検証済み

- workspace **171 tests**、fault **112 tests**（Windows）
- WSL2 Ubuntu / ext4 でも同じテストが通る（`scripts/ci-wsl.ps1`）
- 10k files: status 0.95 s（Windows）/ 0.15 s（WSL）、commit 0.67 s / 0.53 s
- 並列 120 commit / 120 add / 720 read、実プロセス kill 12 回、`.metro` 破壊 7 種（`STRESS-TEST-2026-11-04.md`）
- WSL2 VM 強制終了 13 回で `fsck` 0
- **QEMU + Ubuntu で D1 完了: ランダム 50 サイクル + 境界別 50 サイクル。全 100 サイクルで `fsck` 0、untracked 消失 0**（`docs/VM-POWERLOSS.md`）
- 外部再レビュー（2026-11-07）: **Blocker 0 / High 0**。Medium 2 件は修正済み、Low は `VERIFICATION.md` §11 に記録

### 未完了

| ID | 内容 | 備考 |
|---|---|---|
| — | branchline の `copy` / `adopt` | v1.3 |
| — | fork sideline registry / `.metrobranch-ignore` / `merged_into` | v1.3 |
| — | `fsck --all-lines` の fork mount 解決 | v1.3 |
| — | `official revoke` の対話確認 | v1.3（D4） |
| R10 | 100k files / repo 全体の fuzz | decode fuzz は完了（`metro-fuzz`、1M 回）。100k は nightly で継続 |

---

## 3. ビルドとテスト

### Windows

```powershell
cd E:\metro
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
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\ci-wsl.ps1
```

- 既定 distro: `Ubuntu-26.04`
- `CARGO_TARGET_DIR=$HOME/metro-target`
- ソースは ext4 上の clone（例 `$HOME/metro`）。**`/mnt/*` を repo root にしない**（9p）。

---

## 4. 環境

standalone repo の現行環境。

| パス | 内容 |
|---|---|
| `E:\metro` | リポジトリ本体（branch `metro`） |
| `E:\metro\.local` | 追跡外の作業データ・監査メモ |
| `E:\metro\release` | 配布物（`<version>/<file>.tar.gz` + checksums） |
| `$HOME/metro-target` | WSL の `CARGO_TARGET_DIR` |
| `$HOME/metro` | WSL の ext4 clone（任意。`/mnt/*` を repo root にしない） |

- WSL は **Ubuntu-26.04** を使う。`scripts/ci.sh` は distro 非依存。
- VM 電源断試験の QEMU イメージ・生データはこのリポジトリに含まれない。
  結果と手順は `docs/VM-POWERLOSS.md` に記録する。
- Hyper-V の電源断は管理者権限が必要なため、通常は QEMU で代替する。

---

## 5. 再現手順

### 通常の検証

```powershell
cd E:\metro
cargo fmt --all -- --check
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked
cargo clippy --workspace --all-targets -- -D warnings
```

WSL の full CI:

```sh
cd "$HOME/metro"          # ext4 上の clone
sh scripts/ci.sh
```

### 電源断・クラッシュ試験

- 通常 CI には含めない。手順と過去の結果は `docs/VM-POWERLOSS.md`、実装は
  `scripts/powerloss-unsafe.sh` / `metro-boundary` を参照。
- `METRO_POWERLOSS=1 sh scripts/ci.sh` で unsafe durability の matrix を opt-in 実行する。
- 合格条件: `fsck` 0 errors、ref→missing object 0、新規 untracked の消失 0。
  orphan / 不完全 audit は許容する。

### ベンチマーク

```sh
FILES=100000 REPEATS=3 MODE=warm OUT=$HOME/metro-target/bench-history \
  sh scripts/nightly-bench.sh
```

- cold は root で `MODE=cold`（`drop_caches` が必要）。
- 結果は `OUT/<mode>/<timestamp>/results.jsonl` と `summary.md`。
- `scripts/bench-compare.py` が直近 7 run の中央値と比較する。

---

## 6. 設計の要点（触る前に）

- object は immutable / content-addressed。header は非圧縮、payload は zstd。
- commit point は **ref の atomic replace**。object → index.next → ref → index の順。
- ref は存在しない object を指してはならない。`verify_new_commit` が新 tree を検証。
- `index.next` は head + generation で照合し、apply / discard を決める。
- lock は repo-wide `locks/write.lock` + per-line `locks/lines/<id>.lock` + pack `locks/packs.lock`。
  取得順は repo → line。stale lock を消さない。
- checkout は untracked を削除しない。staged は拒否、`--force` でも untracked は保護。
- `.metro` 配下を worktree entry にしない。
- Windows の reparse / symlink は拒否。`/mnt/*` は 9p のため非対応。

---

## 7. 既知の制約・リスク

1. **電源断は QEMU による近似**。`cache=unsafe` は書き込みキャッシュ消失の近似であり、
   ハードウェア電源断ではない。手順と結果は `docs/VM-POWERLOSS.md`。
2. `max_path_bytes` は config で 1〜32,767 の範囲に設定できる。上限を超える値は `Config` エラー。
3. branchline の `copy` / `adopt` は未実装（v1.3）。fork sideline の registry も v1.3。
4. `fsck --all-lines` は branchline の fork mount を中央 registry で解決するため、
   fork sideline を誤検知し得る（v1.3 で修正）。
5. `diff --staged` は revision と併用できない。`diff A B --all` の `--all` は worktree 側だけに効く。
6. `addon install` はローカルファイルのみ。HTTP 取得は `addon cache reflash --fetch` に限る。
7. tag object（type=4）は無い。tag は `refs/tags/<name>` の ref。
   owners / policy / session を commit に埋め込む仕組みも無い。
8. Windows の directory fsync は no-op。`ReplaceFileW` のメタデータ保持は未使用。

---

## 8. 決定の参照

D1–D33 は `docs/DECISIONS.md` に記録済み（D7 = branchline は line + external checkout、
D9 = GC は明示のみ + tombstone root、D10 = 署名は v0.2.5、D14 = pack、D19 = GC 統合、
D30 = unsafe durability、D32 = capability、D33 = VRW）。

未決・再承認待ちは `docs/DECISIONS.md` の該当節を参照する。

---

## 9. 直近の次タスク

1. v1.3: branchline の `copy` / `adopt`、fork sideline registry、`.metrobranch-ignore`、`merged_into`
2. `fsck --all-lines` の fork mount 解決（D5）
3. CLI 整合: 短縮 usage、`diff --staged <rev>`、`gc --sidelines --grace-days`、fsck exit code
4. 性能: `status < 200 ms`（walk 下限）、pack への直接 add
5. 公式サイトの未決（`api` フィールド / `_latest.maps` / 版保持 / 承認フロー）

---

## 10. 記録と運用

- 変更履歴: `CHANGELOG.md` / `git log`
- ミス: id=21（VERIFICATION.md の PowerShell 文字化け、修正済み）
- commit identity: `hibari <hibari-v1-metro@agents.nekomakura.space>`
- 主要 commit:
  - `dac78803` D1–D4 / staged checkout 拒否
  - `1c566d81` checkout --force
  - `515ba57d` 実運用負荷試験
  - `38edd2f3` R4 args_os
  - `b473917b` fsck の長い親チェーンを反復化（D1 で発見）
  - 以降の handover / R3 / WSL CI / D1 は `git log` 参照

## 11. 触らないもの

- tracked 外の作業データ（`.local/`、ベンチ結果、VM イメージ）
- `release/` の公開済み成果物（checksums を含む）
- 他の worktree（`E:\metro-wt-*`）とその未 commit 変更
- `docs/DOC-VERSIONS.md` の方針に反する仕様文書の全面上書き

## 12. 2026-11-30 現在地

### 状態

- 版: **v1.0.1**（`Cargo.toml` / `metro --version` = `metro 1.0.1`）。
  v1.1 / v1.2 の変更は `metro` に統合済み。
- branch: `metro`（standalone repo。`E:\metro`）
- 最新の計画: `docs/ROADMAP.md`、決定: `docs/DECISIONS.md`、
  リリース: `docs/V1.0-RELEASE.md`、freeze: `docs/FORMAT-FREEZE.md`
- SDK: `@neko-makura/metro-addon-sdk` 0.3.0 を npm 公開済み
- 配布物: `release/v1.0.1/v1-0-1.tar.gz`
  （Windows / Linux x86_64 / Linux aarch64 同梱、BLAKE3 付き）
- 公開: `https://nekomakura.space/metro`（旧 `https://metro.nekomakura.space` は 301）。
  package index の `latest` は 1.0.1。
- 公開ゲート: 0.3.1 は native gate green。0.3.2〜1.0.1 の aarch64 は cross-build。
  glibc 2.17。pack v2 delta は `gc --pack --delta` の opt-in。
  1.0.x の公開 tar は RPi4（<rpi-host>）で smoke 済み。
- 信頼性: `docs/RELIABILITY-V1.md`、性能: `docs/PERF-V1.md`。

### v0.1 以降の主な追加

- v0.2: line / branchline / sideline、chunking / pack / GC、Ed25519 署名
- v0.3: merge / remote（CLI 有効）/ view / pin / `reset --hard` / addon / package
- v1.0: format freeze、official trust、addon v2（capability / grant / `repo.apply`）
- v1.1 / v1.2: report-only `gc`、`gc --sidelines`、`key import`、sideline import、
  branchline lifecycle、index rebase
- 最適化: VRW（write を `metro-vrw` に集約）、`metro-storage` read-only、unsafe durability、
  read path（status / diff / fsck）、typed ObjectId、index v2
- 安全性: `metro index rebase`、push 受信の repo + line lock（O-1）

### 開発環境の変化

- WSL は現在 **Ubuntu-26.04 のみ**。
  `scripts/ci.sh` は distro 非依存。`/mnt/*` を repo root にしない方針は継続。
- CI は Linux 側で zigcc を CC / linker に使う（`scripts/ci.sh` / 旧 `run_ci.sh`）。
- Windows の full test は `cargo test --workspace --locked`、
  fault は `cargo test -p metro-core --features fault --locked`。

### 次にやる候補

1. v1.3: branchline copy / adopt、fork sideline registry、`merged_into`、`.metrobranch-ignore`
2. 信頼性の残り: backup/restore の drill 自動化、pack / TOML / remote の fuzz
3. 性能: `status < 200 ms`（walk 下限）、pack への直接 add、Incremental Filesystem Scanning
4. 公式サイトの未決（`api` フィールド / `_latest.maps` / 版保持 / 承認フロー）
5. freeze 後は format 変更を major bump + migration のみ許可する

### 触る前に読むもの

- `docs/SPEC.md` §8.1.2（index rebase）、`docs/RECOVERY.md` §2.2（RebaseRequired）
- `docs/WRITE-BOUNDARY.md`（V4/V5）、`docs/VRW.md` / `VRW-API.md`
- `docs/PARALLEL-PLAN.md`（`repository.rs` は同時編集しない）
- `docs/DOC-VERSIONS.md`（仕様文書は追記方式）
