# 性能改善アドバイザリの評価（2026-11-08）

- 入力: 外部アドバイザリ「metro VCS 性能比較・改善提言」（v0.2.3 / 100k files）
- 対象: `PERF-2026-11-07-100k.md` の測定結果
- 目的: 提言の採否、既存設計との整合、v0.3 の作業順序を固定する

---

## 1. 結論

提言の方向性は妥当。**P0（pack-based storage / bulk durability）と P1（差分スキャン / tree 構築 / 並列 object 処理）を v0.3 の性能ワークストリームとして採用する**。

ただし、以下は独断で決めない。

- bulk durability は D13 の決議後に実装する（ref が指す object の消失を防ぐ契約を維持）。
- packfile は format に関わるため、D14（packfile の採用と形式）を起票して決議する。
- 他 VCS との比較は、耐久性条件を揃えない限り「速い / 遅い」と断定しない。

---

## 2. 提言の採否

| 提言 | 採否 | 対応 |
|---|---|---|
| P0 Pack-based Object Storage | **採用（v0.3）** | format / pack index / delta の可否 / crash recovery を D14 で決議。loose object との共存から始める |
| P0 Transactional Bulk Durability | **採用（D13 決議後）** | `durability.mode` を追加。object → index → ref の順序と「ref が指す object は必ず存在」を維持 |
| P1 Incremental Filesystem Scanning | **採用（v0.3）** | まず directory mtime + file_id。OS 通知は抽象化レイヤを挟み、取りこぼし時の再スキャンを必須にする |
| P1 Tree Construction Optimization | **採用（v0.3）** | まずプロファイル。100k entries の BTreeMap / String 割り当て / ソートを計測してから変更 |
| P1 Parallel Object Processing | **採用（v0.3）** | single writer は維持。object 書き込み / ハッシュ / 圧縮のみ並列化し、ref / index は直列 |
| P2 Stat Cache Extension | **採用（v0.3）** | `file_id` を実際に埋める（Unix dev+ino、Windows volume+file id）。inode 再利用に注意 |
| P2 Commit Graph | **保留** | `log` は 10ms 未満のため優先度低。履歴が大規模化した時点で再評価 |
| 共通ベンチマーク | **採用** | `BENCHMARK.md` を追加。multi-VCS / cold-warm / durability-equivalent を定義 |

---

## 3. 提言への補足・修正

1. **初回 add の 791.9 秒は fsync 律速**。CPU（blake3 / zstd）ではない。並列化だけでは 10 秒目標に届かない可能性が高く、bulk durability（D13）との組み合わせが前提。
2. **status 1.30 秒は readdir + stat 律速**。stat cache は既に導入済みで、これ以上の改善には差分スキャン（directory mtime / OS 通知）が必要。
3. **commit 2.40 秒**は 100k entries の tree 構築と 101 個の tree object 書き込み。`write_dir` の BTreeMap / String 割り当てをプロファイルしてから最適化する。
4. **fsck 2.54〜16.9 秒**は cold / warm の区別が不十分。次回は page cache の状態を明記する（可能なら `drop_caches` を使用し、権限がない場合はその旨を記録）。
5. **ストレージ 136 倍**は 4 KiB ブロック + loose object の固定費。packfile と small-object の統合で改善する。ただし pack は crash recovery と fsck の設計を伴うため、D14 で決議する。
6. **他 VCS 比較**は、Git の `core.fsync` / `core.fsyncMethod`、Mercurial / Fossil / Pijul / Jujutsu のデフォルト設定を記録し、「durability-equivalent」と「default」を分けて測る。現時点で優劣を断定しない。

---

## 4. v0.3 の実施順序（採用）

1. ベンチマーク環境の共通化（`BENCHMARK.md` + 実装）
2. ObjectStore / tree / status のプロファイリング
3. **D13**（bulk durability）の決議
4. Bulk durability の実装 + 電源断試験（QEMU）で契約を再検証
5. **D14**（packfile）の決議 → pack の設計・実装（loose との共存）
6. Tree construction の最適化
7. Incremental filesystem scanning
8. Parallel object processing
9. Stat cache の file_id 拡張
10. Commit graph（保留の再評価）

各段階で回帰テスト + クラッシュ耐性試験を実施する。

---

## 5. 暫定目標（v0.3）

提言の目標を**開発目標**として採用する。達成保証値ではない。

| 操作 | v0.2.3 | v0.3 目標 | 前提 |
|---|---:|---:|---|
| init | < 100 ms | < 100 ms | |
| 初回 add（100k） | 791.9 s | < 10 s | bulk durability + 並列化。durability 契約の変更が必要 |
| 再 add（100k） | 10.8 s | < 3 s | file_id / 差分スキャン |
| status（100k） | 1.30 s | < 200 ms | 差分スキャン / OS 通知（stretch） |
| commit（100k） | 2.40 s | < 500 ms | tree 最適化 + pack |
| fsck（100k） | 2.54〜16.9 s | < 5 s | pack / cold-warm の明確化 |
| log | < 10 ms | < 10 ms | |

- 初回 add < 10 s は **durability を緩めずには達成困難**。D13 で `critical` を維持する場合、目標を「< 60 s」などに再設定する可能性がある。
- 目標と耐久性条件は分離して評価する（性能のために default の保証を下げない）。

---

## 6. ベンチマーク方針（採用）

- 環境: WSL2 Ubuntu 24.04 / ext4 / release build。CPU・メモリ・ストレージを記録。
- データセット: 1k / 10k / 100k（将来 500k）。32 バイトファイル + 実用サイズの混合。
- 操作: init / 初回 add / 再 add / status / commit / log / fsck、変更 100 / 1000、追加 1000、削除 1000、連続 commit、gc 後 fsck。
- cold / warm を明記。`drop_caches` が使えない場合はその条件を記録する。
- durability-equivalent と default を分ける。比較対象は Git / Jujutsu / Mercurial / Fossil / Pijul（導入可能なものから）。
- 結果は `docs/bench/` に日付・バージョン・設定付きで保存する。

---

## 7. 記録

- 本評価は `ROADMAP.md` の v0.3 性能ワークストリームと `BENCHMARK.md` に反映する。
- D13 / D14 の決議待ちを `DECISIONS.md` に追加する。

## 8. Performance Regression Gate（追加提案の採用）

`BENCHMARK.md` §9-10 と `scripts/perf-gate.sh` で実装。

- 2,000 files の smoke を CI（WSL）で実行し、fsck 0 と add / commit / status / fsck の閾値を検査する。
- 10k / 100k は時間が長いため CI では計測のみ（レポート）とし、リリース前に手動で確認する。
- `METRO_PROFILE=1` で位相別の累積時間を取得できるようにした（ObjectStore の encode / compress / temp / file_sync / rename / dir_sync、add read、tree build、status walk/stat/untracked、fsck）。
- cold / warm は CI では warm のみ。cold は手動で `drop_caches` を使い、使えない場合は条件を記録する。
