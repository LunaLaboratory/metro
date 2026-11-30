# metro format freeze（v1.0 宣言）

- 版: 1.0
- 日付: 2026-11-30
- 状態: **freeze 宣言（v1.0）**
- 決定: A7（format freeze は v1.0 のみ）。v1.0 以降の on-disk 形式の変更は
  major bump + migration を必須とする。
- 関連: `FORMAT.md` / `PACK.md` / `REMOTE.md` / `DECISIONS.md` D14・D35 / `ROADMAP.md`

この文書は v1.0 で固定した on-disk 形式の版と、freeze 後の変更規則を定める。
ここに載る版は実装の定数と一致していなければならない。

## 1. freeze した形式

| 対象 | 版 | 備考 |
|---|---|---|
| loose object header | v1 | `magic "METROOBJ" || type u8 || version u8 || payload_len u32 LE || zstd(payload)` |
| blob payload | v1 | 生バイト |
| tree payload | v1 / v2 | v2 で Mount（kind=3）と ChunkList（kind=4）。v1 は読み取り専用 |
| commit payload | v1 / v2 | v2 で Ed25519 署名。v1 は読み取り専用 |
| ChunkList | v2 | chunked blob。`id[32] || len u64` の交互列 |
| index file | v1 / v2 | v2 で `base_head` / `base_assumed`。flags bit0 = chunked |
| ref file | v1（固定長 84 bytes） | magic `METROREF` || version u32 || head || generation || checksum |
| config.toml | v1 / v2 | `format_version` は**機能ゲート**（下記 §3） |
| device config | v1 | `%LOCALAPPDATA%\metro\config.toml`（Windows）/ `$XDG_CONFIG_HOME/metro/config.toml`（未設定なら `~/.config/metro/config.toml`）。`METRO_DEVICE_CONFIG` で上書き |
| Mount | tree v2 kind=3 | sideline の head を指す |
| signature | commit v2 | Ed25519（64 bytes） |
| addon index | schema 1 | host / checksum / file |
| package index | schema 1 | 単一 `.tar.gz` |
| package registry | v1 | ローカル install 記録 |
| pack file | v1 / v2 | v2 は delta 用。v1 reader は v2 を `unsupported pack version` で拒否 |
| pack index | v1 / v2 | v2 は `flags u8 || base_id[32]` を追加 |
| addon archive `.maps` | footer v1 | `version u8 || alg u8 || key_id[8] || sig_len u16 BE || sig[64]` |
| remote protocol | v1 | hello / capabilities / frame 長。SSH 認証必須 |
| package archive | `.tar.gz` | 3 platform（Windows / Linux x86_64 / aarch64） |

## 2. 版の固定（実装定数）

| 定数 | 値 | 場所 |
|---|---:|---|
| `FORMAT_VERSION` | 1 | `metro-format` |
| `TREE_FORMAT_VERSION` | 2 | `metro-format` |
| `COMMIT_FORMAT_VERSION` | 2 | `metro-format` |
| `INDEX_VERSION_V1` / `INDEX_VERSION` | 1 / 2 | `metro-core::index` |
| `REF_VERSION` | 1 | `metro-core::refs` |
| `CONFIG_FORMAT_VERSION` / `_V2` | 1 / 2 | `metro-core::config` |
| `DEVICE_CONFIG_FORMAT_VERSION` | 1 | `metro-core::device_config` |
| `PACK_VERSION_V1` / `_V2` | 1 / 2 | `metro-storage::pack` |
| `INDEX_VERSION_V1` / `_V2`（pack） | 1 / 2 | `metro-storage::pack` |
| `FOOTER_VERSION` | 1 | `metro-package` |
| `PROTO_VERSION` | 1 | `metro-core::remote` |

## 3. `format_version` の意味（混同しないこと）

`config.toml` の `format_version` は **リポジトリの機能ゲート** であり、
object / tree / index / pack の版とは独立している。

- `1`: v0.1 互換のゲート。Mount / sideline の作成は `metro migrate` まで不可。
- `2`: Mount / sideline を許可。
- index は常に v2 を書く。tree は Mount / ChunkList を含むときだけ v2、
  commit は署名されたときだけ v2、それ以外は v1 を書く
  （`metro migrate` は object を書き換えない）。`format_version = 1` の
  repo でも index は v2 である。
- v1.0 の `metro init` は `1` を書き、`line sideline add` が自動で `2` に上げる。
  これは互換のための遅延移行であり、wire の変更ではない。

## 4. freeze の規則（v1.0 以降）

1. 既存の版の**意味を変更しない**。読み取り互換を壊す変更は新しい版を追加する。
2. 新しい reader は旧版を読めること。旧 reader が新版を誤読しないこと
   （明示的な拒否を含む）。
3. raw object の `version` は object type ごとに独立してよい。
4. pack は保存表現であり、object ID / remote protocol の互換には影響しない。
5. 変更は major bump（`schema` / `format_version`）と migration 手順を必須とする。
   object の in-place 書き換えはしない（content-addressed を壊すため）。
6. freeze 対象外（版を持たないメタデータ）: `line.toml` / `tombstones.toml` /
   `sidelines.toml` / `pack.toml` / `pins.toml` / `branchlines.toml` / `remotes.toml` /
   addon cache index / audit log。これらは additive にのみ変更し、未知フィールドは無視する。
   破壊的変更が必要になった時点で個別に版を導入する。

## 5. pack v2 delta（freeze 済み・opt-in）

- `gc --pack --delta` でのみ生成する opt-in。既定の `gc --pack` は v1。
- zstd の raw dictionary 圧縮。base payload を辞書にする。
- delta chain は深さ1。base は同一 pack 内の plain record に限定。
- 圧縮後に 5% 以上小さくならなければ plain に戻す。
- base 選択は同じ path の旧版を優先（index + first-parent 履歴、最大 512 commit）。
  **選択ヒューリスティクスは形式ではない**ので、freeze 後も変更できる。
- v1 reader は v2 pack を拒否する。v2 reader は v1 / v2 の両方を読む。
- `gc --compact` は入力の版を引き継ぐ（`--delta` / `--no-delta` で明示可）。
- 詳細は `PACK.md` §13。

## 6. freeze の合格条件（v1.0 時点）

1. pack v2 delta の仕様・実装・fsck・GC が安定している（0.3.7 で opt-in、0.3.9 で path hint）
2. `index rebase` の mount 対応が入っている（0.3.8）
3. object / tree / commit / index / ref / config / Mount / ChunkList / signature /
   pack / remote の版が固定され、実装定数と一致する
4. v0.3.x の repo を v1.0 で読める（同一形式。v1.0 は新形式を追加していない）
5. Windows NTFS / WSL ext4 / 電源断 VM で同じ形式が通る
6. freeze 後の変更ルール（major bump + migration）が文書化されている
