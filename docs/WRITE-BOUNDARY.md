# Write boundary（V4）

- 版: 1.1
- 状態: **実装済み（2026-11-21）**
- 関連: `VRW.md`、`PARALLEL-PLAN.md`、`metro-vrw`

---

## 1. 目的

`metro-core` が repo / worktree に直接 write する経路を増やさない。
V5 で `metro-storage` を read-only 化するまでの間、新しい直接 write を CI で止める。

## 2. 仕組み

`scripts/check-write-boundary.py` が `crates/metro-core/src` の production code
（`#[cfg(test)]` 以降は除外）を走査し、次の API の出現回数を
`(file, pattern)` ごとに数える。

- `fs::write` / `fs::remove_file` / `fs::remove_dir` / `fs::remove_dir_all`
- `fs::rename` / `fs::create_dir` / `fs::create_dir_all` / `fs::copy`
- `atomic_write` / `atomic_write_with` / `atomic_replace` / `atomic_replace_with`
- `Index::write_with` / `File::create`

比較先は `scripts/write-boundary-allowlist.txt`。

- baseline より増えた `(file, pattern)` は **失敗**
- baseline にない新しい `(file, pattern)` は **失敗**
- 減った場合は note を出して成功（baseline を縮める余地）

`crates/metro-core/src/bin/metro-boundary.rs` は fault 注入用 CLI のため除外する。

## 3. CI

`scripts/ci.sh` の clippy 後に次を実行する。

```sh
python3 scripts/check-write-boundary.py --self-test
sh scripts/check-write-boundary.sh
```

`--self-test` は一時ディレクトリに `fs::write` を注入し、検出できること、
`#[cfg(test)]` 内の write を無視することを確認する（負例テスト）。

## 4. baseline の更新

V5 で write を VRW に移したら、実際の件数を確認して baseline を更新する。

```sh
python3 scripts/check-write-boundary.py --update
```

新しいコードのために baseline へ行を追加してはいけない。例外が必要なら
設計（VRW の API か allowlist 対象ファイル）を先に決める。

## 5. 現在の baseline

初版は 94 件。主な内訳:

- `package.rs` / `addon_cache.rs`: `.maps` の build / install / cache（許可例外）
- `audit.rs`: audit log の追記（許可例外）
- `config.rs` / `device_config.rs` / `branchline.rs` / `line.rs` / `pin.rs` /
  `view.rs` / `refs.rs` / `index.rs`: repo metadata（V5 で移設）
- `repository.rs`: recovery・worktree 派生ビュー・pack 周辺（V5 で整理）
- `sideline.rs` / `signing.rs`: sideline meta / 鍵（許可例外）

## 変更履歴

- 2026-11-21: v1.0 初版。

## 6. v1.1 強化（2026-11-21）

- baseline のキーを `(file, pattern)` から
  `(file, pattern, sha256(normalized line)[:16])` に変更した。
  - 同じファイル内で既存の write を別の場所に置き換えても、
    **signature が変わるため net-zero では通らない**。
  - 行のインデントや空白だけの移動は正規化される。
- 検出パターンを追加:
  - `fs::hard_link` / `fs::set_permissions`
  - `OpenOptions::new` / `File::options`
- `--self-test` に「同じ件数で別の場所への置換を検出する」負例を追加。
- 現在の baseline は **99 件**。V5 で削減する。
- 既存の 3 列 baseline は読み込めないため、移行時は `--update` で再生成する。
