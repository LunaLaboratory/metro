# Metro MRT（Mass Rapid Transit）構想 — Git LFS 代替

- 状態: **アイデア（未着手）**。v0.3 以降の候補として保持する。実装・仕様確定はしない。
- 日付: 2026-11-12
- 関連: `PACK.md`（pack / Pack Builder）、`V0.2.2-SIDELINE.md`（chunking / chunklist）、`ROADMAP.md`、`DECISIONS.md` D12（remote）

---

## 1. 目的

大きなバイナリ（画像・3D モデル・データセット・動画素材）を metro で扱えるようにする。

Git LFS との違い:

- LFS は「履歴にはポインタだけを置き、実体はリポジトリ外の LFS サーバ」に置く。実体は content-addressed だが、**metro の object store / fsck / GC の外**にある。
- MRT は実体も metro の object として同じ store に置く。履歴・実体・GC が同じ整合性モデルに入る。

名前は「大量高速輸送」。大きいファイルを路線（lane）に乗せて運ぶイメージで、ローカルの pack とリモートの転送を同じ単位で扱う。

---

## 2. 既存資産（そのまま使えるもの）

| 資産 | 状態 | MRT での役割 |
|---|---|---|
| chunking（CDC、`CHUNK_THRESHOLD_BYTES`） | 実装済み（v0.2.3） | 大きいファイルを chunk blob + chunklist に分解 |
| chunklist object | 実装済み | 論理ファイルの目次。tree / index からはこれを参照 |
| pack / Pack Builder / 圧縮 | 実装済み（D14） | chunk をまとめて保存・転送 |
| `gc --pack` / `--prune-packed` / `--compact` | 実装済み | lane 単位で保守 |
| fsck の chunklist 検証 | 実装済み | chunk の存在・長さ・型を検査 |
| remote（D12） | v0.3 | 転送経路 |

つまり MRT は「新しいストレージ」ではなく、**既存の chunk + pack + fsck を大きいファイル向けに運用する層**として設計できる。

---

## 3. 設計の骨子（案）

### 3.1 lane（路線）

大きい object を通常の pack と別の pack 群に分ける。

```text
.metro/packs/            # 通常（小さい object）
.metro/packs/mrt/        # MRT lane（chunk blob と chunklist）
```

- 理由: fsck / compaction / 転送のコストを分離する。小さい object の保守に大きい chunk を巻き込まない。
- Pack Builder はすでに source を差し替えられるので、lane は「出力先ディレクトリ + 対象 id のフィルタ」で表現できる（実装時に拡張）。

### 3.2 materialize / dematerialize

- `mrt materialize <path>`: chunklist から worktree に実体を展開する（LFS の smudge 相当）。
- `mrt dematerialize <path>`: worktree の実体を chunk に分解して chunklist だけ残す（clean 相当）。
- 「実体が worktree にあるか」と「store に chunk があるか」を区別して報告する。

### 3.3 転送

- `mrt push` / `mrt pull` は chunklist を起点に、**不足している chunk だけ**を送る。content-addressed なので差分計算が不要。
- 転送単位は pack（既存形式）を再利用する。受信側は pack を検証してから公開する（D14 と同じ atomic publish）。
- 途中中断は pack 単位で再開できる（部分的に受信した chunk は保持しない）。

### 3.4 整合性

- fsck は chunklist → chunk の存在・hash・長さを検証する（既存の拡張）。
- 「chunklist はあるが chunk がない」状態を **明示的な missing** として報告する。LFS の「ポインタだけ残る」状態を、metro では検出可能な状態として扱う。
- compaction は lane ごと。到達不能 chunk の削除は D14-G7/G8 の root 集合に chunklist を含める（chunk は chunklist 経由でのみ到達可能）。

---

## 4. 未決事項

- lane の粒度: サイズ閾値か、tree entry のフラグか、config か。metro には `.gitattributes` 相当がない。
- chunk サイズと重複排除のトレードオフ（既存 CDC パラメータを流用するか）。
- リモートの保存形式: pack のままか、chunk 単位か。
- materialize のタイミング（checkout 時に自動か、明示コマンドか）。
- 認証・署名（D10/D12）と MRT の関係。
- LFS 互換は目指さない（metro は Git 非互換の方針）。

---

## 5. 段階案

| 段階 | 内容 | 前提 |
|---|---|---|
| M0 | 本文書（構想の固定） | — |
| M1 | lane 分離 pack（ローカルのみ） | Pack Builder の出力先拡張 |
| M2 | fsck の chunk 欠落検出 + `mrt status` | 既存 chunklist 検証 |
| M3 | `mrt push` / `mrt pull` | v0.3 remote（D12） |
| M4 | `materialize` / `dematerialize` | M1–M3 |

M1 は pack の保存先を分けるだけなので、D14 の範囲で小さく試せる。M3 以降は remote 設計と同時に決める。

---

## 6. 位置づけ

- 現時点の優先順位は status 最適化 → D14-G7/G8（到達可能性）→ v0.3。
- MRT は **v0.3 の remote 設計時に再評価**する。それまでは本文書を更新しない（実装しない）。
