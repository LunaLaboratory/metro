# リリース手順（D27 / D28 / D29）

- 状態: **決定済み（2026-11-19）**
- 関連: `DECISIONS.md` D25–D29 / `PACKAGE.md` / `CI.md`
- 前提: 通常 CI は x86_64。ARM64 と npm publish はリリース時だけ実施する。

## 1. 通常 CI

```sh
sh scripts/ci.sh
```

- 11 spec が strict で green であること（`v0.3-remote` を含む）。加えて
  `v0.3-official` が debug override で green。skip は環境依存のため固定の passed 数は書かない。
- Node 22 以上が必要（`v0.3-addon`）。22 未満は CI が起動時に拒否する。
  2026-11-19 は Node 22.14.0 と 24.22.3 で確認済み。
- `cargo-deny` / `cargo-audit` も green であること。

## 2. ARM64 ビルド確認（D27）

リリース前に、次のどちらか（推奨は RPi4 ネイティブ）で ARM64 を確認する。

### 2.1 RPi4 ネイティブ（推奨）

RPi4 には Rust 1.80 をユーザー空間に入れてある（`~/.cargo` / `~/.rustup`）。
`sudo` は不要。ソースを `~/metro-build` に置いて:

```sh
. $HOME/.cargo/env
cd ~/metro-build
CARGO_BUILD_JOBS=3 cargo build --release -p metro-cli --locked
./target/release/metro --version
```

- RPi4 の `tester` は `sudo` グループに属し、`sudo -n true` が通る。
- 3.7 GB RAM なので `CARGO_BUILD_JOBS=3` 程度に抑える。
- ビルド後は同じバイナリで §3 の smoke を行う。

### 2.2 x86 cross-check

aarch64 target と GNU cross compiler がある x86 環境で実行する。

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
- どちらの方法でも ARM64 のビルド確認が通らないリリースは行わない。

## 2.3 glibc baseline（0.3.5 以降）

Linux x86_64 / aarch64 は **glibc 2.17** を下限にする。Zig の wrapper で
`-target x86_64-linux-gnu.2.17` / `-target aarch64-linux-gnu.2.17` を明示する。
`objdump -T metro | grep GLIBC_ | sort -uV | tail` が 2.17 以下であることを確認する。
これにより Ubuntu 22.04（2.35）/ Debian 12（2.36）でも起動できる。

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
  この環境では `npm whoami` は `neko-makura` だが、publish は
  「Two-factor authentication or granular access token with bypass 2fa enabled is required」
  で拒否された。次のいずれかが必要:
  - 端末で `npm publish --access public` を実行して OTP を入力する
  - bypass 2FA を有効にした granular access token を用意する
- 公開前に `package.json` の `version` と `engines`（`>=22 <27`）を確認する。
- `files` は `dist` / `examples` / `README.md`。`src` / `test` / `node_modules` を含めない。
- 公開後は `npm view @neko-makura/metro-addon-sdk version` で確認する。
- 本体 `@neko-makura/metro` の platform package / 認証 / publish は保留のまま。
- **2026-11-19 公開完了**:
  - `0.1.0` が `latest`。`npm view` は `0.1.0`、`engines` は `>=22 <27`。
  - tarball: `https://registry.npmjs.org/@neko-makura/metro-addon-sdk/-/metro-addon-sdk-0.1.0.tgz`
  - Node 22.14.0 で `npm install @neko-makura/metro-addon-sdk@0.1.0` と ESM import を確認。
    export: `defineAddon` / `serve` / `RpcError` / `TIMETABLE_VERSION`（`timetable/0.1`）/
    `METRO_API_VERSION` / 各上限値。
  - `0.0.0-stage` は staged publishing の placeholder として残る。`latest` は `0.1.0` なので
    通常の install には影響しない。不要なら `npm deprecate @neko-makura/metro-addon-sdk@0.0.0-stage "..."`
    で非推奨表示にできる（削除はしない）。
- **2026-11-21 `0.2.1` 公開完了**:
  - `latest` は `0.2.1`（`npm view @neko-makura/metro-addon-sdk version` で確認）。
  - MetroAPI v2 の `repo.apply` / `repo.stage` / `repo.commit` と capability / staging 型、
    `METRO_API_VERSION_MAX` を含む。`api = 2` の context テストを追加。
  - `npm test` 49 tests / `npm pack --dry-run`（`0.2.1`、17.7 kB）を確認。
- **2026-11-26 `0.3.0`（ローカル準備完了、公開は未）**:
  - `repo.blob` / `repo.diff_page` / `repo.diff { target: "commit", to }` の型と
    クライアントメソッドを追加。
  - `npm test` 51 tests / `npm pack --dry-run`（`0.3.0`、18.4 kB）を確認。
  - 公開は npm 認証 + OTP を伴うため人間が実行する。
- **2026-11-26 `0.3.0` 公開完了**:
  - `latest` は `0.3.0`（`npm view @neko-makura/metro-addon-sdk version` で確認）。
  - `dist.shasum` は `614a08e82a64254f10e64b4535f16d6e1f27b930`、
    `dist.integrity` は `sha512-u03Ofy9/rF7q5fjFjpDh+WI2gl6+iRuQmBKpfMIRK/SwUHQ/U+rN2bRNsTHspgvHDLgOYExbpsEeKtIuPa4ZRw==`。
    いずれも `npm pack --dry-run` の値と一致し、`engines` は `>=22 <27`。
  - 初回 publish は E404（トークン失効による未認証 PUT）で失敗。`npm login` し直した後に
    `npm publish --access public` で完了した。E404 はスコープ package への権限なし PUT の
    npm 仕様であり、package 不在を意味しない。
  - registry から `npm pack @neko-makura/metro-addon-sdk@0.3.0` で取得した tarball を検査し、
    23 files / `dist/metro-api.js` に `repo.blob` と `repo.diff_page` / `dist/metro-api.d.ts` に
    `RepoBlobParams`・`RepoDiffPageResult`・`RepoDiffTarget` の `"commit"` を含むことを確認。
    `src/` / `test/` は含まれない。
- **staged publishing は毎回必須ではない**。`npm stage publish` を選んだ場合だけ、
  各バージョンに maintainer の approve（2FA）が必要。通常の `npm publish` は OTP で直接公開できる。

## 5. リリース後にやらないこと

- daemon / addon 自動実行は v0.4 まで実装しない（D25）。
- device-scope の install registry は作らない（D26）。package は project-local。
- reflash の HTTP 取得は `addon cache reflash --fetch` の opt-in。既定は cache-only。
- `@neko-makura/metro` の npm 公開は保留。

## 6. 検証結果

### 2026-11-19 RPi4 ネイティブ

- 実機: RPi4 / `aarch64` / Ubuntu 26.04.1 / kernel `7.0.0-1023-raspi` / user `tester`
- `sudo -n true`: 成功
- Rust: `1.80.0-aarch64-unknown-linux-gnu`（`~/.cargo` / `~/.rustup`、sudo 不要）
- ビルド: `CARGO_BUILD_JOBS=3 cargo build --release -p metro-cli --locked`
  - `Finished \`release\` profile [optimized] target(s) in 6m 41s`
  - バイナリ: `/home/tester/metro-build/target/release/metro`
- smoke（`/home/tester/metro-smoke`）:
  - `init` / `add` / `commit` / `status --json` / `fsck`: 成功
  - `key generate` / `key trust`: 成功
  - `addon build` / `addon verify` / `addon install` / `addon list` /
    `addon run`（Node 22）/ `addon remove`: 成功
  - `addon cache reflash smoke-addon@latest`: 期待どおり終了コード 1
    （`network addon fetch is disabled ...`）
- 結果: **ARM64 release gate green**

## 配布アーカイブ（2026-11-24）

公式配布は **1 版 = 1 つの `.tar.gz`** に統一した。Windows と Linux の
バイナリを同じアーカイブに同梱する。

```text
v0-3-0.tar.gz
├── windows-x86_64/metro.exe
└── linux-x86_64/metro        # 0755
```

- URL: `https://nekomakura.space/metro/v1/package/<tag>.tar.gz`
- index: `https://nekomakura.space/metro/v1/package/index`
  （`versions.<ver> = { file, checksum }`）
- checksum は `.tar.gz` 全体の BLAKE3。展開後のバイナリではない。
- 旧 `/<tag>.exe` / `/<tag>` は提供しない。

作成例:

```sh
mkdir -p stage/windows-x86_64 stage/linux-x86_64
cp target/x86_64-pc-windows-gnu/release/metro.exe stage/windows-x86_64/metro.exe
cp target/release/metro stage/linux-x86_64/metro
chmod 755 stage/linux-x86_64/metro
tar --sort=name --mtime='UTC 2026-01-01' --owner=0 --group=0 --numeric-owner \
    -czf v0-3-0.tar.gz -C stage windows-x86_64 linux-x86_64
b3sum v0-3-0.tar.gz
```

公開順序・ヘッダ・受け入れ条件は `docs/OFFICIAL-SITE.md` §12 を参照。

## 1.0.1 リリース記録（2026-11-30）

- 版: `1.0.1`（監査修正。format は 1.0.0 と同じ）。
- tag: `releases/metro/v1.0.1`。
- 成果物: `release/v1.0.1/v1-0-1.tar.gz`（9,746,759 bytes）
  - `windows-x86_64/metro.exe` 8,406,016 / `linux-x86_64/metro` 8,193,520 /
    `linux-aarch64/metro` 6,672,352（glibc 2.17）
  - BLAKE3 `2d1ec1afe93e03bfae42969cd08164fd47815944adcc9b1714aae10e872bc02c`
  - SHA256 `752eb68439ab34fef4c4129c6f968737d3f42defd2efc2caa16b2e61ad58f887`
- 内容: merge 競合の commit 拒否、競合中 checkout/reset の拒否、tag の revision 解決、
  `gc --compact` の hash 検証 + 失敗時 cleanup、clone の identity、recover の line 検証。
- 公開: index `latest` 1.0.1、site tar 9,643,562 bytes、BLAKE3 `246f1740…`。
- aarch64: RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar を smoke。
  `metro 1.0.1`、tag の revision 解決（`show v1`）、競合 commit の拒否（commit rc=1）、
  delta pack version 2 / 34,678 bytes、prune / compact、fsck 0。SHA256 一致。


## 1.2.0 リリース記録（2026-12-14）

- 版: `1.2.0`（v1.1/v1.2 features + internal repairs + drift closeout）。
- tag: `releases/metro/v1.2.0`。
- 成果物: `release/v1.2.0/v1-2-0.tar.gz`（10,209,127 bytes）
  - `windows-x86_64/metro.exe` 8,891,904 / `linux-x86_64/metro` 8,574,944 /
    `linux-aarch64/metro` 6,945,336（glibc 2.17）
  - BLAKE3 `9b337481c70a5f3b8f4f81b21e691ab5f54dd7ded00b13b356913a24db8afb93`
  - SHA256 `6bbf063904a43f4e3391aed10a5650d9f90420566bba76dac55dea24973b1804`
- リリース元: `G:\monospace\central\release\metro`（GitHub `LunaLaboratory/metro` へpush）。
- 確認: Windows workspace tests / clippy、WSL CI相当（tmpfs検証で全spec通過。
  ext4のfsyncが約253msのためperf timingは無効）、Windows smoke
  （delta pack / prune / fsck / `log HEAD~1`）。
- 未実施: 公式サイト掲載（公開基盤が環境に無いため保留）、RPi4 aarch64 smoke
  （対象ホストに接続できなかったため保留）。


## 1.0.0 リリース記録（2026-11-30）

- 版: `1.0.0`（format freeze 宣言。0.3.8 からの delta path hint / compact v2 保持 /
  `index rebase` mount を含む）。
- tag: `releases/metro/v1.0.0`。
- 成果物: `release/v1.0.0/v1-0-0.tar.gz`（9,725,543 bytes）
  - `windows-x86_64/metro.exe` 8,380,416 bytes
  - `linux-x86_64/metro` 8,173,056 bytes / glibc 2.17 / 0755
  - `linux-aarch64/metro` 6,652,024 bytes / glibc 2.17 / 0755
  - BLAKE3 `9158c2a91b0901d5f68ef2ff9c7a1d0c92a3665433edf89d8a09a731d0c13dad`
  - SHA256 `e09f4dd3df04fc0647603d594704a764434ffdc0b8cb1d8920fc678f4540f4b1`
- 内容: `docs/FORMAT-FREEZE.md` の v1.0 宣言、`docs/PERF-V1.md`、
  `docs/RELIABILITY-V1.md`。
- 確認: WSL full CI（11 spec、remote 29/29）、`cargo test --workspace`、clippy。
  Windows / Linux の `--version` は `metro 1.0.0`。
- 公開: `https://nekomakura.space/metro/v1/package/v1-0-0.tar.gz`。
  index `latest` 1.0.0、site tar 9,623,580 bytes、
  BLAKE3 `d4222ff6f2611921192ed5eea7c610d6e89997e4804dad4908d559bd6d77dd76`。
- aarch64: RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar を smoke。
  `metro 1.0.0`、delta pack version 2 / 33,497 bytes、prune 後 fsck 0、SHA256 一致。


## v0.3.0 リリース記録（2026-11-26）

- 版: `0.3.0`（workspace `Cargo.toml` / `Cargo.lock` を bump）。
- tag: `releases/metro/v0.3.0`。
- 成果物: `release/v0.3.0/v0-3-0.tar.gz`
  - `windows-x86_64/metro.exe` 6,153,216 bytes（Windows ネイティブビルド）
  - `linux-x86_64/metro` 5,877,600 bytes / 0755（WSL Ubuntu 26.04 でビルド）
  - BLAKE3 `a04b9ade15646adfc1d30c04ee0afd214b9d78fb5b5fcdb8b304e0f8504a4cb3`
  - SHA256 `93455c7a701f6b639010e8fd0b13058d277447158f4098c60a6be36c5f9fa484`
- 作成環境: Windows 11 + WSL Ubuntu 26.04（ext4、`CARGO_TARGET_DIR=$HOME/metro-target`）。
  `tar --sort=name --mtime="UTC 2026-11-26" --owner=0 --group=0 --numeric-owner`。
- 確認:
  - 両バイナリの `--version` が `metro 0.3.0`。
  - Linux 成果物で `init` / `add` / `commit` / `status --json` / `fsck` の smoke 成功。
  - WSL full CI（10 spec 100%、perf gate、fuzz 1M、deny / audit）green。
- **ARM64 / RPi4 gate（2026-11-27、完了）**:
  - 実機: RPi4 4GB / Ubuntu 26.04.1 LTS / kernel `7.0.0-1023-raspi` / aarch64 /
    rustc 1.80.0 / Node 22.22.1 / 4 cores。
  - ソース: v0.3.0 の `Cargo.toml` + `Cargo.lock` + `crates/`（tar の SHA256
    `b10a2c1fc852cd9a519ad009c3e65716e097c091e24f7b3802b7cda927e96e1f`）を
    `~/metro-build` に展開。旧ツリーは `metro-build.backup-20261127214746` に退避。
  - ビルド: `CARGO_BUILD_JOBS=3 cargo build --release -p metro-cli --locked` が
    3m54s で成功。`target/release/metro` は 6,235,088 bytes、`metro 0.3.0`。
  - smoke: `init` / `add` / `commit` / `status --json` / `fsck` / `tag` / `log` 成功。
  - addon: `key generate` / `key trust` / `addon build` / `addon install` /
    `addon list` / `addon verify` / `addon run` / `addon remove` 成功
    （Node 22、read-only addon、digest / signature / trust / compat すべて ok）。
  - 結果: **ARM64 release gate green**。配布 `.tar.gz` は x86_64 のみ同梱。
- 詳細: `docs/V0.3-RELEASE.md`。


## 0.3.1 リリース記録（2026-11-28）

- 版: `0.3.1`（ARM64 配布の追加。0.3.0 の成果物・tag は変更しない）。
- tag: `releases/metro/v0.3.1`。
- 成果物: `release/v0.3.1/v0-3-1.tar.gz`（7,077,658 bytes）
  - `windows-x86_64/metro.exe` 6,153,216 bytes
  - `linux-x86_64/metro` 5,877,600 bytes / 0755
  - `linux-aarch64/metro` 6,235,136 bytes / 0755（RPi4 ネイティブ、ビルド 7m30s）
  - BLAKE3 `d11671de57a8ca740ed450dfda08c31eb9a60136a670d7cdfa515654bd47b83b`
  - SHA256 `9ba3c269a342308ce54381d717ff05099ecec323c3b24dfe5b0fa10f43b93753`
- 作成: `tar --sort=name --mtime="UTC 2026-11-27" --owner=0 --group=0 --numeric-owner`。
- 確認:
  - 3 バイナリの `--version` が `metro 0.3.1`。
  - Linux x86_64 で init / add / commit / fsck、aarch64 で init / add / commit /
    status --json / fsck が成功。
  - 転送後の tar SHA256 がローカルと一致。
- 契約: `OFFICIAL-SITE.md` §13（v1.4）で `linux-aarch64/metro` を追加。
- 詳細: `docs/V0.3-RELEASE.md` の 0.3.1 節。

## 0.3.8 リリース記録（2026-11-29）

- 版: `0.3.8`（index rebase mount。0.3.7 の成果物・tag は変更しない）。
- tag: `releases/metro/v0.3.8`。
- 成果物: `release/v0.3.8/v0-3-8.tar.gz`（9,689,679 bytes）
  - `windows-x86_64/metro.exe` 8,355,840 bytes
  - `linux-x86_64/metro` 8,143,064 bytes / glibc 2.17 / 0755
  - `linux-aarch64/metro` 6,638,120 bytes / glibc 2.17 / 0755
  - BLAKE3 `cb41960d2c21013452d0dd3644c317c973f8a9f13557fd922029a94ec5081f0a`
  - SHA256 `ad6685d0247259ec9f716e5f3bf0cc0ed8a06a0e7d9266b97eaebc04bc291363`
- 内容: `index rebase` の mount 追加・削除・head 変更対応。
- 確認: 全 workspace tests、WSL full CI（11 spec、remote 29/29）green。
- 公開: `https://nekomakura.space/metro/v1/package/v0-3-8.tar.gz`。index `latest` 0.3.8、
  checksum `blake3:6dda46ef8016e825032c06004a0214318ec3260ee161d233c3bfe5debdb1dfe4`。
- aarch64: RPi4（<rpi-host>）で公開 tar を smoke。0.3.8、init/add/commit/fsck、
  `index rebase`（up to date）成功。SHA256 一致。

## 0.3.7 リリース記録（2026-11-29）

- 版: `0.3.7`（pack v2 delta / freeze candidate。0.3.6 の成果物・tag は変更しない）。
- tag: `releases/metro/v0.3.7`。
- 成果物: `release/v0.3.7/v0-3-7.tar.gz`（9,692,348 bytes）
  - `windows-x86_64/metro.exe` 8,383,488 bytes
  - `linux-x86_64/metro` 8,148,824 bytes / glibc 2.17 / 0755
  - `linux-aarch64/metro` 6,637,256 bytes / glibc 2.17 / 0755
  - BLAKE3 `85d2ee099e6af85febaf5855132f15b81cbbfbcd60796565e9fe4d949ce12cdc`
  - SHA256 `e6d4dc175e02e23e7ccfc10f0815c93f793bcfcdf721c0c36c77d48d2b00e89d`
- 内容: pack v2 delta（zstd dictionary、chain 1、opt-in）、`FORMAT-FREEZE.md` candidate。
- 確認: Windows / Linux の `--version` は `metro 0.3.7`。Linux で delta pack を作成し、
  `--prune-packed` 後も fsck / status / 再読が成功。WSL full CI green。
- 公開: `https://nekomakura.space/metro/v1/package/v0-3-7.tar.gz`。index `latest` 0.3.7、
  checksum `blake3:6aa84e8c37dd49190ca9fcd018aded9a29bd899c06702d0853932190fb78a5d3`。
- aarch64: RPi4（<rpi-host>）で公開 tar を smoke。pack version 2 / 33,495 bytes、
  prune 後 fsck 0、delta 再読成功。SHA256 一致。

## 0.3.6 リリース記録（2026-11-29）

- 版: `0.3.6`（P1-3 / P1-6。0.3.5 の成果物・tag は変更しない）。
- tag: `releases/metro/v0.3.6`。
- 成果物: `release/v0.3.6/v0-3-6.tar.gz`（9,671,345 bytes）
  - `windows-x86_64/metro.exe` 8,355,840 bytes
  - `linux-x86_64/metro` 8,128,712 bytes / glibc 2.17 / 0755
  - `linux-aarch64/metro` 6,621,216 bytes / glibc 2.17 / 0755
  - BLAKE3 `831f5bc120f433fe417175c2d180d8390bc0a74c0d5dd9a2bcb043be27659094`
  - SHA256 `c12606e45bed24bb24f9b931b257741f968503c5a5711c0eabca899ff2441252`
- 内容: official project key、`addon cache reflash --fetch`（ureq/rustls）、
  D34（非暗号化 / 非 sandbox）とサイト表記。
- 確認: Windows / Linux の `--version` は `metro 0.3.6`。Windows file:// clone、
  Linux init/add/commit/status/fsck、`official list`、HTTPS fetch 404。
  WSL full CI（11 spec、remote 29/29）green。
- 公開: `https://nekomakura.space/metro/v1/package/v0-3-6.tar.gz`。index `latest` 0.3.6、
  checksum `blake3:a7ecf25702c9faaafd5b800543fb5c113817b97a1232282107c088182eae7d12`。
- aarch64: RPi4（<rpi-host>）で公開 tar を smoke。official key、HTTPS 404、
  ignore、recover 時刻、line 表示、init/add/commit/status/fsck 成功。SHA256 一致。

## 0.3.5 リリース記録（2026-11-29）

- 版: `0.3.5`（P1 修正。0.3.4 の成果物・tag は変更しない）。
- tag: `releases/metro/v0.3.5`。
- 成果物: `release/v0.3.5/v0-3-5.tar.gz`（6,754,364 bytes）
  - `windows-x86_64/metro.exe` 6,232,064 bytes
  - `linux-x86_64/metro` 5,988,888 bytes / glibc 2.17 / 0755
  - `linux-aarch64/metro` 4,774,248 bytes / glibc 2.17 / 0755
  - BLAKE3 `a9f053184b8c770f977c60dcf3223285ea5b02deab6f07657374905183df5f7a`
  - SHA256 `c2d6e3db70f633c8a90a8bce9252595d7f9a7753ef010f67f3e2e743b3bac1c3`
- 内容: recover の ref 破損 / 時刻、line 名表示、fsck の到達可能 corrupt object、
  glibc 2.17。P1-3 / P1-6 は docs / サイト表記を実装状態に合わせた。
- 確認: Windows / Linux の `--version` は `metro 0.3.5`。Windows file:// clone、
  Linux init/add/commit/status/fsck 成功。WSL full CI（11 spec、remote 29/29）green。
- 公開: `https://nekomakura.space/metro/v1/package/v0-3-5.tar.gz`。index `latest` 0.3.5、
  checksum `blake3:409ec7ff4668220104aa8896a3e0773897e530386ea51785eb227ffc33cec009`。
- aarch64: 公開 tar を RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で smoke。
  `metro 0.3.5`、ignore skip、init/add/commit/status/fsck、`recover --list`、
  `--line feat` 表示、`fsck --prune-corrupt --dry-run` 成功。SHA256 一致。

## 0.3.4 リリース記録（2026-11-29）

- 版: `0.3.4`（実用性 P0-1〜P0-5。0.3.3 の成果物・tag は変更しない）。
- tag: `releases/metro/v0.3.4`。
- 成果物: `release/v0.3.4/v0-3-4.tar.gz`（6,751,143 bytes）
  - `windows-x86_64/metro.exe` 6,227,968 bytes
  - `linux-x86_64/metro` 5,989,552 bytes / 0755
  - `linux-aarch64/metro` 4,772,472 bytes / 0755（Zig cross-build）
  - BLAKE3 `0fe392709631fee7f32a291ef414b5c32cb6f7905b9c6fe4d4858c049ecc852f`
  - SHA256 `c79961e230b2f0e447e7b5fd38f2d07631e7d2ba1f054a9650df43f8ebadf1eb`
- 内容: ignore / `.git` 除外、symlink skip、Windows case-only rename、remote CLI 有効化、
  branchline の相対パス化。
- 確認: Windows / Linux の `--version` は `metro 0.3.4`。Windows file:// clone、
  Linux init/add/commit/status/fsck 成功。WSL full CI（11 spec、`v0.3-remote` 29/29）green。
- 公開: `https://nekomakura.space/metro/v1/package/v0-3-4.tar.gz`。index `latest` 0.3.4、
  checksum `blake3:e370d8276d86b890530a06d9e9d7b6d0772d940cec5b3745289f772f1317c56d`。
  サイト tar は 6,669,084 bytes、3 エントリ。index checksum とダウンロードの BLAKE3 が一致。
- aarch64: 公開 tar を RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で smoke。
  `metro 0.3.4`、ignore の skip を含む init / add / commit / status --json / fsck、
  `recover --list`、`fsck --prune-corrupt --dry-run` 成功。SHA256 一致。

## 0.3.3 リリース記録（2026-11-28）

- 版: `0.3.3`（クライアント URL の新ホスト化。0.3.2 の成果物・tag は変更しない）。
- tag: `releases/metro/v0.3.3`。
- 成果物: `release/v0.3.3/v0-3-3.tar.gz`（6,647,585 bytes）
  - `windows-x86_64/metro.exe` 6,137,856 bytes（Windows ネイティブ）
  - `linux-x86_64/metro` 5,905,192 bytes / 0755（WSL Ubuntu 26.04）
  - `linux-aarch64/metro` 4,704,760 bytes / 0755（Zig 0.17.1 cross-build）
  - BLAKE3 `9d16eec5e1bd0b43eed5f1ec1ccdbde62869974942dd308b135f6755afd5d204`
  - SHA256 `9fdeacccafc5ccc08e6463591ea5901f8dfd61fceed97e8378add085088f3f36`
- コード: `OFFICIAL_BASE` = `https://nekomakura.space/metro`、
  `PACKAGE_BASE` = `https://nekomakura.space/metro/v1/package`。
  Official 信頼は `nekomakura.space` の `/metro` 配下のみ。旧ホストは互換のため Official。
- 確認: 3 バイナリの `--version` は `metro 0.3.3`。x86_64 Linux の
  init / add / commit / status --json / fsck 成功。
  WSL full CI（fmt / clippy / workspace / fault / no-fault / fuzz 1M /
  10 spec 100% / perf gate / deny / audit）green。
- 公開: `https://nekomakura.space/metro/v1/package/v0-3-3.tar.gz`。
  index `latest` 0.3.3、checksum `blake3:9094fe89367a80ed5cd0e7eb4995bf27e9035477178a28af38c2e6c0c89e574b`。
  サイト tar は 6,572,430 bytes、3 エントリ。index checksum とダウンロードの BLAKE3 が一致。
- aarch64: 公開 tar を RPi4（kernel `7.0.0-1024-raspi`）で smoke し、`metro 0.3.3`、
  init / add / commit / status --json / fsck、`recover --list`、
  `fsck --prune-corrupt --dry-run` が成功。SHA256 も一致。

## 0.3.2 リリース記録（2026-11-28）

- 版: `0.3.2`。
- tag: `releases/metro/v0.3.2`。
- 成果物: `release/v0.3.2/v0-3-2.tar.gz`（6,644,623 bytes）
  - `windows-x86_64/metro.exe` 6,151,680 bytes
  - `linux-x86_64/metro` 5,903,264 bytes / 0755
  - `linux-aarch64/metro` 4,703,768 bytes / 0755（Zig 0.17.1 cross-build）
  - BLAKE3 `f1f594f34f971208f316a4bd342e5d1a8ac0b7b4b8dbf80f6436d8acda1a7d28`
  - SHA256 `73ab6d5a5f01af7331fc6f972d35bfba442577512c529f1d3cdbff01481c086a`
- 内容: `recover --list` / `--to`、`fsck --prune-corrupt`。
- Cargo: `metro-vcs` 0.1.0 を crates.io に公開（名前確保、機能なし）。
- 確認:
  - Windows / Linux x86_64 の `--version` は `metro 0.3.2`。
  - Linux x86_64 で init / add / commit / fsck 成功。
- aarch64: Zig 0.17.1 cross-build。2026-11-28 に RPi4（kernel `7.0.0-1024-raspi`）で
  配布 tar の `linux-aarch64/metro` を実行し、`metro 0.3.2`、
  init / add / commit / status --json / fsck、`recover --list`、
  `fsck --prune-corrupt --dry-run` が成功。SHA256 も一致。
- 詳細: `docs/V0.3-RELEASE.md` の 0.3.2 節。
- **公開（2026-11-28）**: `https://nekomakura.space/metro/v1/package/v0-3-2.tar.gz`。
  index `latest` 0.3.2、checksum `blake3:133f2b15a14386fb1441abf69f3649c2bd6c685f66d9b20f02a8eaaf0ff1c6d4`。
  サイト tar は 6,568,637 bytes、3 エントリ（Windows / Linux x86_64 / Linux aarch64）。
  旧ホスト `https://metro.nekomakura.space/` は 301。
0.3.3 以降のクライアントは新 URL を直接使う。
