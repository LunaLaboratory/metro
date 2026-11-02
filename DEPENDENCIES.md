# Dependencies

- 版: 1.0-draft
- 対象: v0.1
- 方針: 自作すると危険な領域だけ外部 crate を使い、trait で隔離する。

## 現在の依存

| crate | 版 | 用途 | ライセンス | 備考 |
|---|---|---|---|---|
| `blake3` | `=1.5.5` | ObjectId の BLAKE3-256 | Apache-2.0 OR CC0-1.0 OR Apache-2.0 WITH LLVM-exception | 1.8.7 は `cpufeatures 0.3.1`（edition2024）を引き、Cargo 1.80 で読めないため固定 |

`blake3` のビルドには `cc` / `shlex` / `find-msvc-tools` が入り、C コンパイラを必要とする。Windows では MSVC、Linux では gcc/clang が必要。**「追加のシステム依存なし」は v0.1 では成立しない**ため、CI と README に明記する。

## v0.1 storage で追加予定

| crate | 用途 | ライセンス | 備考 |
|---|---|---|---|
| `zstd` | payload の圧縮 | MIT OR BSD-3-Clause OR GPL-2.0 | `zstd-sys` の C ビルド。C コンパイラ必須 |
| `fs4` | `write.lock` の OS ファイルロック | MIT OR Apache-2.0 | persistent lock file。`fs2` は保守停滞のため不採用 |
| `tempfile` | temp file と atomic replace の補助 | MIT OR Apache-2.0 | Windows の replace は別途ラップする |

## dev 依存（予定）

| crate | 用途 |
|---|---|
| `proptest` | encode/decode の性質テスト |
| `assert_cmd` | CLI の golden test |
| `predicates` | CLI 出力の検査 |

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
