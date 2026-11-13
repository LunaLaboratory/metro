# ビルド・テスト・環境の注意

## 1. ビルド

```sh
cd src/metro
cargo build --release --locked -p metro-cli
# -> target/release/metro （Windows は metro.exe）
```

- `--locked` を付ける（`Cargo.lock` を更新しない）。
- Rust 1.80 以上。`rust-toolchain.toml` がある場合はそれに従う。
- 初回は依存の取得にネットワークが必要。

## 2. テスト

```sh
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked
cargo run --release -p metro-fuzz --locked -- 1000000
```

- `--features fault` は故障注入（本番バイナリには入らない）。
- fuzz は 100 万回で数十秒〜数分。時間がなければ 10 万回でもよい。

## 3. 受入テスト

```sh
cd src/metro
METRO_BIN=$PWD/target/release/metro sh ../acceptance.sh
```

- `WORK` で作業ディレクトリを指定できる（既定 `./acceptance-work`）。
- **`acceptance.sh` は変更禁止**。失敗は実装で直す。
- v0.1 のまま実行すると 25 ok / 33 FAIL（`baseline-output.txt`）。

## 4. Windows の注意

- パスの長さ上限（260 文字）に注意。深いディレクトリを作らない。
- ディレクトリ fsync は no-op。`critical` の保証は file fsync + rename に依存する。
- `acceptance.sh` は Git Bash か WSL の bash で実行する。
- `metro.exe` を WSL から実行する場合、環境変数は既定で渡らない。
  `METRO_PROFILE` などを使うときは `WSLENV` に追加する。

## 5. WSL の注意

- 作業ディレクトリは **ext4**（`~/...`）に置く。`/mnt/c` や `/mnt/d` は対象外
  （性能・fsync の意味が変わる）。
- 受入テストは WSL2 Ubuntu 24.04 / ext4 で検証済み。

## 6. v0.1 の既知の挙動（実装時に踏みやすい）

| 挙動 | 内容 |
|---|---|
| `commit` の終了コード | staged が無いと 1（noop）。テストでは「失敗」と区別する |
| `checkout` | staged / dirty tracked は拒否。`--force` で上書き（untracked は消さない） |
| `status --short` | staged は `A `/`M `/`D `、untracked は `??` |
| `fsck` | 未到達 object は report するが exit 0 |
| lock | writer は repo-wide lock（line 追加後は repo-wide → line の順） |

## 7. 参考: v0.1 の CLI

```text
init / add / commit / status / log / diff / show / checkout / reset /
fsck / recover
```

`--json` / `--quiet` / `--repo` / `--lock-timeout` が使える。
