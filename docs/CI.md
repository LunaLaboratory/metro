# CI / CD（metro）

- 状態: **ローカル運用（remote なし）**。CI-2 は `scripts/ci.sh` で確立し、ローカルで rc=0 を確認。
  nightly は WSL cron / Windows タスクで手動登録。GitHub workflows は将来 remote を作る場合の
  テンプレートで、このリポジトリには含まれない
- 関連: `scripts/ci.sh` / `scripts/nightly-bench.sh` / `scripts/bench-compare.py`

---

## 1. 現在の構成

**このリポジトリは remote を持たず、CI はローカルで実行する。**

```text
開発者（Windows）
   │ .\scripts\ci-wsl.ps1  （または WSL で sh scripts/ci.sh）
   ▼
WSL2 Ubuntu 26.04 / ext4
   └─ scripts/ci.sh  … 全ゲート（唯一の実装）
   │
   ▼
nightly（任意）: WSL cron / Windows タスク
   └─ scripts/nightly-bench.sh → bench-history / summary.md
   │
   ▼
必要な時だけ docs/bench に手動記録
```

- `.github/workflows/` は GitHub 等に置く場合のテンプレート。remote が無いため現在は未実行（このリポジトリには含まれない）
- ローカル CI は `scripts/ci.sh` の 1 か所だけ。`ci.ps1` / `ci-wsl.ps1` は WSL へ委譲するだけ。
- 常設 runner・PR ゲート・branch protection は、remote を決めた時点で有効化する（§3）。

## 2. PR / push CI（CI-2）

`scripts/ci.sh` の順序:

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets --locked -- -D warnings`
3. V4 write boundary（`check-write-boundary.py --self-test` + `check-write-boundary.sh`）
4. V5 storage read-only（`check-storage-readonly.py --self-test` + 本体）
5. `cargo test --workspace --locked`
6. `cargo test -p metro-core --features fault --locked`
7. release バイナリに fault hook がないこと（`check-no-fault.sh`）
8. decode fuzz 1,000,000 回
9. performance gate（2,000 files、構造カウンタ込み）
10. 11 spec strict（v0.1 / v0.2 / extreme / signing / storage / merge / reset / view / remote / package / addon）
    - `v0.3-remote` は remote CLI 有効化に伴い必須（29 checks）
11. `v0.3-official`（debug binary + `METRO_OFFICIAL_KEYS` / `METRO_OFFICIAL_ALLOWLIST`）
12. Headshot-Exam（`verify/headshot.py --root`）
13. verification selftest（`scripts/verify-selftest.sh`）
14. `cargo deny check`
15. `cargo audit`

- `cargo-deny` / `cargo-audit` は**必須**。未導入なら CI は失敗する（skip しない）。
- python3 も必須（spec 実行のため）。
- `node` 22 以上も必須。`v0.3-addon` は実 Node addon を起動するため、
  未導入なら CI は起動時に失敗する（skip で緑にしない）。
- **`strace` も必須**。L4 crash 検証を skip したまま green にしない。
  どうしても無い環境では `METRO_NO_STRACE=1` を明示した非安全 smoke のみ許可する。
- `v0.3-official` は debug-only override を使うため、release バイナリではなく
  `target/debug/metro` で実行する。release は override を無視する。
- Headshot-Exam は通常の score / pass line と独立。詳細は `docs/HEADSHOT-EXAM.md`。
- 実行環境は WSL2 + ext4 を前提とする。`/mnt/*`（9p）は対象外。
- ARM64 のビルド確認はリリースゲート（D27）。通常 CI には含めず、RPi4 ネイティブまたは
  `METRO_CROSS=1 sh scripts/ci.sh`（cross gcc 必要）で実行する。手順は `docs/RELEASE.md`。
- 検証実績（2026-11-29）: WSL Ubuntu 26.04 + Zig `zig cc` で `scripts/ci.sh` が rc=0。
  11 spec（`v0.3-remote` を含む）+ `v0.3-official`、Headshot-Exam / selftest / deny / audit
  すべて green。spec の passed 数は strace / root の有無で変わるため固定値にしない。
- nightly の smoke（2,000 files / 1 run）も `nightly-bench.sh` で完走を確認。

### 依存監査ツールの導入

```sh
cargo install cargo-deny --locked
cargo install cargo-audit --locked
```

- 検証済みバージョン（2026-11-16）: `cargo-deny 0.20.2` / `cargo-audit 0.23.0`。
  ツールは既定ツールチェーンでビルドし、リポジトリの `rust-toolchain.toml`（1.80）とは独立に動く。
- `cargo audit` は advisory DB と crates.io index を取得するため**ネットワークが必要**。
  オフライン CI では DB を runner にキャッシュし、`--stale` 等の扱いを別途決める。
- `deny.toml`: ライセンス許可リスト、`multiple-versions = "deny"`、`wildcards = "deny"`、
  `allow-wildcard-paths`、`unmaintained = "workspace"`。`syn` / `windows-sys` の重複は
  依存スタック由来のため skip している（理由を deny.toml にコメント）。
- ワークスペース crate は未公開（`publish = false`）のため `[licenses] private = { ignore = true }`。

## 3. 将来 remote を置く場合の runner 設計（現在は未使用）

remote（GitHub private など）を決めた時点で、以下を有効化する。`.github/workflows/ci.yml` /
`nightly.yml` はこの構成を前提にしたテンプレートだが、**このリポジトリには含まれていない**
（必要になった時点で作成する）。

- Windows host 上の WSL2 Ubuntu 26.04 に runner を置き、repo を ext4 上に clone する。
- ラベル: `self-hosted`, `metro-ci`（cold 用は追加で `metro-cold`）。
- runner は**使い捨てに近い**運用にする（作業ツリーと `CARGO_TARGET_DIR` 以外を保持しない）。
- `CARGO_TARGET_DIR` は repository variable `METRO_CARGO_TARGET_DIR` で指定可能
  （未設定なら `$HOME/metro-target`）。

### セキュリティ

- リポジトリは **private** を前提とする。外部コントリビュータの PR は承認制にする。
- **PR ジョブに秘密情報を渡さない**。release 用の鍵は PR / nightly の runner に置かない。
- `pull_request_target` は使わない（fork のコードに secrets が渡る事故を避ける）。
- `sudo` は cold 専用ラベル `metro-cold` の runner にだけ、`drop_caches` に限定して許可する。
- workflow の `permissions` は `contents: read` のみ。

### 導入手順（ホスティング決定後）

1. GitHub に private リポジトリを作成し、`metro` ブランチを push する。
2. WSL2 内で runner を登録する:
   ```sh
   mkdir -p ~/actions-runner && cd ~/actions-runner
   # GitHub の Settings → Actions → Runners から token を取得
   ./config.sh --url https://github.com/<owner>/<repo> --token <token> \
       --labels self-hosted,metro-ci --work ~/actions-runner/_work
   ./run.sh
   ```
3. 必要ならサービス化（`svc.sh install` は WSL では systemd 連携を確認）。
4. cold 用 runner は別ユーザー / 別 work dir にし、sudoers を
   `NOPASSWD: /bin/sh -c 'sync; echo 3 > /proc/sys/vm/drop_caches'` 相当に限定する。
5. PR で CI が走ることを確認し、branch protection で `verify` を必須にする。

## 4. Nightly benchmark（ローカル）

```sh
# warm（非 root）。リポジトリは D:\... のままでよい（計測 corpus は ext4）
FILES=100000 REPEATS=3 MODE=warm OUT=$HOME/metro-target/bench-history \
  sh scripts/nightly-bench.sh

# cold（root。drop_caches が必要）
sudo env PATH="$PATH" MODE=cold FILES=100000 REPEATS=3 \
  OUT=/home/nekomakura/metro-target/bench-history sh scripts/nightly-bench.sh
```

自動化する場合（任意）:

- WSL cron: `0 3 * * * cd "$HOME/metro" && CARGO_TARGET_DIR=$HOME/metro-target FILES=100000 REPEATS=3 OUT=$HOME/metro-target/bench-history sh scripts/nightly-bench.sh >> $HOME/metro-target/nightly.log 2>&1`
- Windows タスク: 上記を `wsl.exe -d Ubuntu-26.04 -e bash -lc "..."` で毎日実行する。
- cold は root が必要なため、通常の nightly とは別ジョブ（手動または専用タスク）にする。
- 自動登録は環境変更になるため、このリポジトリでは行っていない。必要ならユーザーが登録する。

- `scripts/baseline.py --vcs metro` で add / commit / status / diff / checkout / gc / fsck / size を計測。
- 結果は `OUT/<mode>/<UTC timestamp>/results.jsonl`、比較サマリは同 `summary.md`。
- `scripts/bench-compare.py` は直近 7 run の中央値と比較し、`--threshold`（既定 20%）を超える
  劣化を `--fail` で失敗扱いにする。nightly は `FAIL=1` で実行する。
  cold と warm を混ぜない: `MODE=warm` は非 root、`MODE=cold` は root を強制する。
  `baseline.py` は cold 対象の op 名を常に `cold` と表示するが、非 root では実際には
  `drop_caches` しない（= warm）。履歴ディレクトリを mode 別に分けているため比較は混ざらない。
- 100k は 1 run でも数分かかる。nightly は `REPEATS=3` を既定にし、中央値で比較する。
- `docs/bench/` への記録は、意味のある変化があったときだけ手動で行う（nightly の全履歴は artifact）。

## 4.1 追加 workflow（テンプレート・未作成）

以下は remote を置いた場合のテンプレート。`.github/` はこのリポジトリに存在しない。

- `.github/workflows/windows.yml`（未作成）: `windows-latest` で `cargo fmt` /
  `cargo test --workspace` / `--features fault` を実行。Windows のパス・
  reparse point・addon 起動を継続検証する。
- `.github/workflows/sdk.yml`（未作成）: Node 22 / 24 の matrix で、`sdk` の
  `npm install` / `npm test` / `npm pack --dry-run` / version 検査を実行。
- `scripts/perf-gate.sh` は 2k の閾値を実測比で締め、次を gate する。
  - clean diff の `blob_reads == 0`、10 files 変更で `<= 10`
  - `fsck_objects == fsck_headers == fsck_hashes`
  - checkout の `worktree_files` / `worktree_dir_fsync` / `file_fsync` / `status_hashes`
- 100k の回帰は nightly（`FAIL=1`、閾値 20%）で検出する。

## 5. 状態と次の段階

| 段階 | 内容 | 状態 |
|---|---|---|
| CI-1 | self-hosted runner | **不要（remote なしのローカル運用）。将来 remote を置く場合のみ** |
| CI-2 | PR / push 自動検証 | **ローカルで確立**（`scripts/ci.sh`。PR という概念は remote 追加後） |
| CI-3 | nightly benchmark | **スクリプト・smoke 済み。自動実行はユーザーが cron / タスク登録**。100k 比較は `FAIL=1` |
| CI-4 | 署名付きリリース | 未着手（D22 の後） |
| CI-5 | SDK / Windows workflow | **未作成**（`.github/` は存在しない。テンプレートのみ） |

- リポジトリの公開範囲・remote は未決定のまま。外部へ push しない方針。
- 日常運用: 区切りのよい時点で `.\scripts\ci-wsl.ps1` を実行し、rc=0 を確認してから commit / 引き継ぎ。
- nightly の cold は sudo が必要なので、必要なときだけ手動で実行する。
- 次は v1.3 の line / branchline 整合（copy / adopt、fork registry）と docs の継続的な整合。
  `docs/CI.md` のローカル CI を回しながら進める。
