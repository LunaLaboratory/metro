# リリース手順（D27 / D28 / D29）

- 状態: **決定済み（2026-11-19）**
- 関連: `DECISIONS.md` D25–D29 / `PACKAGE.md` / `CI.md`
- 前提: 通常 CI は x86_64。ARM64 と npm publish はリリース時だけ実施する。

## 1. 通常 CI

```sh
sh scripts/ci.sh
```

- 10 spec / 1,965 チェックが strict で green であること。
- Node 22 以上が必要（`v0.3-addon`）。22 未満は CI が起動時に拒否する。
- `cargo-deny` / `cargo-audit` も green であること。

## 2. ARM64 cross-check（D27）

リリース前に、aarch64 target と GNU cross compiler がある環境で実行する。

```sh
rustup target add aarch64-unknown-linux-gnu --toolchain 1.80-x86_64-unknown-linux-gnu
sudo apt-get install gcc-aarch64-linux-gnu
sh scripts/cross-check.sh
```

`scripts/cross-check.sh` は次を行う。

```sh
cargo check --target aarch64-unknown-linux-gnu --workspace --all-targets --locked
```

- `cargo check` でも C 依存（blake3 / zstd）のために cross gcc が要る。
- 通常 CI には入れない。`METRO_CROSS=1 sh scripts/ci.sh` で CI の一部としても実行できる。
- cross-check が通らないリリースは行わない。

## 3. RPI4 実機 smoke（D27）

共用機の空き時間に、リリース候補のバイナリで最小確認を行う。

```sh
cargo build --release --target aarch64-unknown-linux-gnu -p metro-cli
```

RPI4（Ubuntu 26 LTS / ARM64）で:

```sh
./metro --version
mkdir -p /tmp/metro-smoke && cd /tmp/metro-smoke
./metro init .
printf 'hello\n' > a.txt
./metro add a.txt
./metro commit -m smoke
./metro status --json
./metro fsck
```

addon を含める場合は、署名済み `.maps` を 1 つ用意し、`addon build` せずに
`addon install` / `addon run` / `addon verify` を確認する。Node addon は
device config の `node.path` または `PATH` の Node 22 以上で動かす。

記録する項目:

- `metro --version` / `uname -m`
- init / add / commit / status / fsck の終了コード
- addon の install / run / verify の終了コード
- 失敗時は stderr と再現手順

## 4. SDK の npm 公開（D28）

**SDK のみ**公開する。`@neko-makura/metro` 本体は公開しない。

```sh
cd sdk
npm install
npm test
npm pack --dry-run
npm publish --access public
```

- `npm publish` は npm 認証と 2FA を伴うため、人間が実行する。
- 公開前に `package.json` の `version` と `engines`（`>=22 <27`）を確認する。
- `files` は `dist` / `examples` / `README.md`。`src` / `test` / `node_modules` を含めない。
- 公開後は `npm view @neko-makura/metro-addon-sdk version` で確認する。
- 本体 `@neko-makura/metro` の platform package / 認証 / publish は保留のまま。

## 5. リリース後にやらないこと

- daemon / addon 自動実行は v0.4 まで実装しない（D25）。
- device-scope の install registry は作らない（D26）。package は project-local。
- reflash の HTTP 取得は公式 index の運用開始まで無効のまま。
- `@neko-makura/metro` の npm 公開は保留。
