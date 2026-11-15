# CI / CD（metro）

- 状態: **CI-1 / CI-2 準備済み、nightly（CI-3）定義済み。ホスティング未決定のため未稼働**
- 関連: `scripts/ci.sh` / `scripts/nightly-bench.sh` / `.github/workflows/`

---

## 1. 現在の構成

```text
開発者 / GitHub
   │ push / PR / schedule / manual
   ▼
GitHub Actions（workflow 定義のみ。remote 未設定のため未稼働）
   │
   ▼
self-hosted runner（Windows host → WSL2 Ubuntu 24.04 → ext4）
   ├─ ci.yml        : PR / push で scripts/ci.sh
   └─ nightly.yml   : 100k benchmark（schedule + manual、cold は別ラベル）
   │
   ▼
artifacts（bench-history）/ docs/bench（必要な時だけ手動で記録）
```

- リポジトリには remote がないため、workflow はまだ実行されない。
- ローカルでは従来どおり `scripts/ci-wsl.ps1`（Windows）または `sh scripts/ci.sh`（WSL）で同じゲートを実行できる。
- **ゲートの実装は `scripts/ci.sh` の 1 か所だけ**。`ci.ps1` / `ci-wsl.ps1` は WSL へ委譲するだけ。

## 2. PR / push CI（CI-2）

`scripts/ci.sh` の順序:

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets --locked -- -D warnings`
3. `cargo test --workspace --locked`
4. `cargo test -p metro-core --features fault --locked`
5. release バイナリに fault hook がないこと（`check-no-fault.sh`）
6. decode fuzz 1,000,000 回
7. performance gate（2,000 files、構造カウンタ込み）
8. 8 spec strict（v0.1 / v0.2 / extreme / signing / storage / merge / remote / reset）
9. `cargo deny check`
10. `cargo audit`

- `cargo-deny` / `cargo-audit` は**必須**。未導入なら CI は失敗する（skip しない）。
- python3 も必須（spec 実行のため）。
- 実行環境は WSL2 + ext4 を前提とする。`/mnt/*`（9p）は対象外。

### 依存監査ツールの導入

```sh
cargo install cargo-deny --locked
cargo install cargo-audit --locked
```

- `deny.toml`: ライセンス許可リスト、`multiple-versions = "deny"`、`wildcards = "deny"`、
  advisory の vulnerability は deny、unmaintained は warn。
- `cargo audit` は RustSec の脆弱性を検査する。ネットワーク / advisory DB に依存するため、
  失敗時は DB の更新状況も確認する。
- ツールのバージョンは runner に固定する（`cargo install --locked`）。CI の再現性のため、
  導入したバージョンを `docs/CI.md` か runner のセットアップ記録に残す。

## 3. self-hosted runner の設計（CI-1）

- Windows host 上の WSL2 Ubuntu 24.04 に runner を置き、repo を ext4 上に clone する。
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

## 4. Nightly benchmark（CI-3）

```sh
# warm（非 root）
FILES=100000 REPEATS=3 MODE=warm OUT=$HOME/metro-target/bench-history \
  sh scripts/nightly-bench.sh

# cold（root。drop_caches が必要）
sudo env PATH="$PATH" MODE=cold FILES=100000 REPEATS=3 \
  OUT=/home/nekomakura/metro-target/bench-history sh scripts/nightly-bench.sh
```

- `scripts/baseline.py --vcs metro` で add / commit / status / diff / checkout / gc / fsck / size を計測。
- 結果は `OUT/<mode>/<UTC timestamp>/results.jsonl`、比較サマリは同 `summary.md`。
- `scripts/bench-compare.py` は直近 7 run の中央値と比較し、`--threshold`（既定 20%）を超える
  劣化を警告する。`--fail` を付けた場合だけ失敗扱い（単発のノイズで nightly を落とさない）。
- **cold と warm を混ぜない**: `MODE=warm` は非 root、`MODE=cold` は root を強制する。
- 100k は 1 run でも数分かかる。nightly は `REPEATS=3` を既定にし、中央値で比較する。
- `docs/bench/` への記録は、意味のある変化があったときだけ手動で行う（nightly の全履歴は artifact）。

## 5. 未実施 / 次の段階

| 段階 | 内容 | 状態 |
|---|---|---|
| CI-1 | self-hosted runner の構築 | **ホスティング決定待ち** |
| CI-2 | PR / push 自動検証 | workflow・スクリプト準備済み |
| CI-3 | nightly benchmark | workflow・スクリプト準備済み（cold は runner 設定待ち） |
| CI-4 | 署名付きリリース | 未着手（CI 専用鍵、checksum、署名検証） |

- ホスティング先（GitHub private / セルフホストのみ / 別サービス）と公開範囲の決定が必要。
- 決定後、runner を登録して `ci.yml` を有効化し、branch protection を設定する。
- リリース自動化は D22 の後でよい（優先順: PR CI → nightly → D22 → release）。
