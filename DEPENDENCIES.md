# Dependencies

- 版: 1.0-draft
- 対象: v0.1
- 方針: 自作すると危険な領域だけ外部 crate を使い、trait で隔離する。

## 現在の依存

| crate | 版 | 用途 | ライセンス | 備考 |
|---|---|---|---|---|
| `blake3` | `=1.5.5` | ObjectId の BLAKE3-256 | Apache-2.0 OR CC0-1.0 OR Apache-2.0 WITH LLVM-exception | 1.8.7 は `cpufeatures 0.3.1`（edition2024）を引き、Cargo 1.80 で読めないため固定 |
| `zstd` | `0.13.4` | object payload の圧縮 | MIT OR BSD-3-Clause OR GPL-2.0 | `zstd-sys` の C ビルド。C コンパイラ必須 |
| `fs4` | `0.12.0` | `write.lock` の OS ファイルロック | MIT OR Apache-2.0 | persistent lock file。`fs2` は保守停滞のため不採用 |
| `serde` | `1.0.229` | `config.toml` のシリアライズ | MIT OR Apache-2.0 | derive |
| `serde_json` | `1.0.154` | Timetable JSONL / MetroAPI の JSON | MIT OR Apache-2.0 | Addon RPC。推移依存 `zmij` / `itoa` |
| `toml` | `0.8.23` | `config.toml` の読み書き | MIT OR Apache-2.0 | 0.8 系に固定 |
| `ed25519-dalek` | `=2.1.1` | v0.2.5 の commit 署名 / 検証 | BSD-3-Clause | `metro-sign` だけがリンクする。`rand_core` feature |
| `rand_core` | `=0.6.4` | 鍵生成（OS RNG） | MIT OR Apache-2.0 | `getrandom` feature |
| `semver` | `=1.0.28` | manifest / 依存のバージョン範囲 | MIT OR Apache-2.0 | MSRV 1.68。`metro-package` だけが使う |

推移的依存の注意:

- `cc` の build dependency である `jobserver` は `Cargo.lock` で `0.1.32` に固定している。`jobserver 0.1.35` は `getrandom 0.4.3`（edition2024）を引き、Cargo 1.80 で読めない。
- `toml` の `indexmap` は `Cargo.lock` で `2.7.1` に固定している。`indexmap 2.14.2` は `hashbrown 0.17.1`（edition2024）を引き、Cargo 1.80 で読めない。
- v0.2.5: `zeroize` は `1.8.1`、`base64ct` は `1.6.0` に固定している。それぞれ 1.9 / 1.8 系が
  edition2024 を要求し、Cargo 1.80 で manifest を読めないため。
- `cargo update` の後は `Cargo.lock` を確認し、1.80 で `cargo test --workspace --locked` を再実行する。
- `blake3` / `zstd` / `cc` は C コンパイラを必要とする。**「追加のシステム依存なし」は v0.1 では成立しない**ため、CI と README に明記する。

## v0.2 以降で追加予定

| crate | 用途 | ライセンス | 備考 |
|---|---|---|---|
| `tempfile` | ref / index の atomic replace 補助 | MIT OR Apache-2.0 | v0.1 storage は自前 temp + rename で実装 |
| `proptest` | encode/decode の性質テスト | MIT OR Apache-2.0 | dev |
| `assert_cmd` | CLI の golden test | MIT OR Apache-2.0 | dev |
| `predicates` | CLI 出力の検査 | MIT OR Apache-2.0 | dev |

## MSRV

- `rust-toolchain.toml` で `1.80` を固定。
- `cargo test --workspace --locked` を 1.80 で実行する。
- 依存更新時は `Cargo.lock` を commit し、1.80 で再検証する。
- `blake3` の固定は MSRV の実例。将来 `cpufeatures` が edition2024 でない版に戻れば更新を検討する。

## 追加時のチェック

1. 用途と代替案
2. ライセンス（推移的依存を含む）
3. MSRV
4. ビルド時の C ツールチェーン / システム依存
5. 隔離する trait
6. `cargo deny check` / `cargo audit`
