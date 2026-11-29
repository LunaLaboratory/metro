# metro format freeze candidate（v1）

- 版: 0.1
- 日付: 2026-11-29
- 状態: **freeze candidate。まだ freeze 宣言ではない**
- 決定: A7（format freeze は v1.0 のみ）。0.x では変更の余地を残す
- 関連: `FORMAT.md` / `PACK.md` / `DECISIONS.md` D14・D35 / `ROADMAP.md`

この文書は v1.0 で freeze する対象と、freeze までに決めることを固定する。
ここに載っている版は「現時点の候補」であり、freeze 宣言までは変更できる。

## 1. freeze 対象

| 対象 | 現在の版 | 備考 |
|---|---|---|
| loose object header | v1 | `magic || type || version || payload_len || zstd(payload)` |
| blob payload | v1 | 生バイト |
| tree payload | v1 / v2 | v2 で Mount（kind=3）と ChunkList（kind=4） |
| commit payload | v1 / v2 | v2 で Ed25519 署名 |
| ChunkList | v2 | chunked blob 用 |
| index file | v1 / v2 | v2 で `base_head` / `base_assumed` |
| ref file | 固定長 84 bytes | generation + head |
| config.toml | v1 / v2 | v2 で format_version=2 |
| Mount | tree v2 kind=3 | sideline の head を指す |
| signature | commit v2 | Ed25519 |
| addon index | schema 1 | host / checksum / file |
| package index | schema 1 | 単一 `.tar.gz` |
| pack file | v1 / v2 | v2 は delta 用。v1 reader は v2 を読まない |
| pack index | v1 / v2 | v2 は flags + base_id |
| addon archive | `.maps` | manifest v1 / v2 |
| package archive | `.tar.gz` | Windows / Linux x86_64 / aarch64 |

## 2. freeze の規則

- 既存の版を **意味変更しない**。読み取り互換を壊す変更は新しい版を追加する。
- 新 reader は旧版を読めること。旧 reader が新版を誤読しないこと（拒否を含む）。
- raw object の `version` は object type ごとに独立してよい。
- pack は保存表現であり、object ID / remote protocol の互換には影響しない。
- freeze 後の変更は major bump（`schema` / `format_version`）と migration 手順を必須にする。

## 3. v1.0 freeze の合格条件

1. pack v2 delta の仕様・実装・fsck・GC が安定している
2. `index rebase` の mount 形式が決着している
3. object / tree / index / ref / config / Mount / chunklist / signature の版が固定
4. v0.3.x の repo を v1.0 で読める migration テストがある
5. Windows NTFS / WSL ext4 / 電源断 VM で同じ形式が通る
6. freeze 後の変更ルール（major bump + migration）が文書化されている

## 4. まだ freeze しない理由

- pack v2 の delta は 0.3.7 で opt-in 実装したばかりで、実運用の計測が足りない
- delta の base 選択（path hint）は 0.3.9 で入れたが、圧縮率と read CPU の調整が残る
- `index rebase` mount は 0.3.8 で対応したが、形式の運用実績がまだ短い
- collaboration / remote の format 判断が残る

## 5. pack v2 delta（候補）

- `gc --pack --delta` でのみ生成する opt-in
- zstd の raw dictionary 圧縮。base payload を辞書にする
- delta chain は深さ1。base は同一 pack 内の plain record に限定
- base 選択は同じ path の旧版を優先（index + first-parent 履歴、最大 512 commit）
- 既定の `gc --pack` は v1 のまま。`gc --compact` は入力の版を引き継ぐ
- v1 reader は v2 pack を `unsupported pack version` で拒否する
- v2 reader は v1 / v2 の両方を読む
- 詳細は `PACK.md` §9
