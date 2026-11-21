# 本線引き継ぎ（W4/W5 残タスク）

- 日付: 2026-11-21
- 状態: W4 A1–A3 / W5 のコードと WSL 100k 測定は `metro` 本線に merge 済み
- 最新 merge: `3253a457`（`metro-w4w5` → `metro`）
- SDK: `@neko-makura/metro-addon-sdk@0.2.1` を準備（0.2.0 は npm 公開済み）

---

## 1. 完了したもの

- W4 A1: `manifest = 2` / capability / grant / audit / `addon list|show|install|grant|revoke`
- W4 A2: `repo.apply` / staging / dirty 拒否 / backup marker / rollback / 300 秒
- W4 A3: `repo.commit` official-only / line pin / archive digest / official key + allowlist
- W5: `config get|set durability.mode`、audit fsync の critical/unsafe、benchmark script
- W5 測定: WSL2/ext4 100k warm / cold 各 3 反復
  （`docs/bench/2026-11-21-w5-100k.md`、`docs/DURABILITY-UNSAFE.md` v1.3）
- V4 write-boundary: grant store は VRW 経由。baseline 94 / violations 0
- 検証: 272 core / 46 CLI、10 spec pass、clippy / fmt green

## 2. 本線で続けるタスク

| 優先 | タスク | 条件 / 注意 |
|---|---|---|
| 1 | Windows NTFS 100k の正式比較 | 他レーン停止、同一温度、3 反復。既存の生値は比較不能（gc が critical 固定なのに 33×差）。`docs/bench/2026-11-21-w5-100k.md` §7 |
| 2 | unsafe × 電源断 VM マトリクス | `docs/VM-POWERLOSS.md` の QEMU セットアップを unsafe 用 boot に変更。1 サイクル 50–80 秒。仕様 §9.8 |
| 3 | official revoke（端末 revocation） | `OFFICIAL-TRUST.md` §4.2。device config に `official-revocations.toml`。install / run / verify で拒否 |
| 4 | D31 official native profile の再承認 | A3 実装後の承認。`OFFICIAL-TRUST.md` |
| 5 | ~~SDK 0.2.1 の npm publish~~ | **完了（2026-11-21）**。`METRO_API_VERSION_MAX` export と api=2 context テストを含む 0.2.1 を公開、install smoke 確認済み |
| 6 | `official verify` の JSON / `addon verify` の profile 表示拡張 | 任意。現状は text 中心 |

## 3. WSL 測定の再現メモ

- 環境: Ubuntu-26.04 / ext4 / 12 CPU。`build-essential` が無い場合は Zig 0.17.1 の
  `zig cc` を `CC` / `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER` に使う。
  Rust triple の `x86_64-unknown-linux-gnu` を `x86_64-linux-gnu` に正規化するラッパーが必要。
- Cargo fingerprint が古いバイナリを指すことがある。測定前に `cargo clean -p metro-cli` と
  `metro --help | grep 'config get'` を確認する。
- cold は `wsl -d Ubuntu-26.04 -u root` で実行（`drop_caches`）。
- 100k の結果は `/home/nekomakura/durability-bench-100k{,-cold}` に残っている可能性がある。

## 4. 触らないもの

- `metro-w4w5` worktree / branch は履歴として残す。不要になったら削除判断はユーザー。
- SDK の `dist/` / `node_modules/` / `*.tgz` は gitignore。

## 5. 検証コマンド

```powershell
cd D:\Workspace\worktree\metro\projects\software\metro
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
python scripts\check-write-boundary.py
python verify\run.py run --spec v0.3-addon --bin target\debug\metro.exe --out .local\temp\v --strict
```
