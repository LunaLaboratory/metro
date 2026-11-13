# status の走査設計と FS レイヤー方針

- 版: 0.1
- 日付: 2026-11-12
- 状態: 方針決定（Virtual FS は導入しない。まず現行 FS 上の metro 側コストを削減）
- 計測: `docs/bench/2026-11-12-status.md`
- 関連: `STORAGE.md`（index）、`BENCHMARK.md`（計測方針）

---

## 1. 結論

1. **Virtual FS（ファイル情報を metro 内に持つ最適化レイヤー）は今は導入しない。**
2. **FS Cache Layer も今は入れない。** まず metro 自身の走査コストを削減する。
3. 判断の根拠は計測: 100k files の `status` warm 1.14 s のうち、素の readdir + stat（`find` 相当）は **0.052 s**。差の大半は metro のパス処理（`safe_worktree_path` が 1 パスあたり 2 回余分に `symlink_metadata` する等）だった。
4. 将来キャッシュを入れる場合も、**FS を正本**とし、破損・不整合・通知欠落時は完全走査へ戻す。`FsBackend` / `FsCache` / `FsMonitor` / `StatusScanner` を分離し、`StatusScanner` だけが両者を知る。

---

## 2. 現行 status の構成

`Repository::status` は次の順で動く。

| 段階 | 内容 | profile スロット |
|---|---|---|
| index | ref と index（5 MB, 100k entry）を読む | `status.index` |
| walk | worktree を再帰走査し、相対パスを列挙 | `status.walk` |
| head | HEAD の tree を読み、平坦化（staged 判定用） | `status.head` |
| staged | HEAD と index の差分 | `status.staged` |
| stat | index の各 entry を `symlink_metadata` し、size/mtime/ctime で判定 | `status.stat` |
| untracked | walk 結果から index にないものを抽出 | `status.untracked` |

判定の優先順位は「size/mtime/ctime が index と一致 → 変更なし」。タイムスタンプが index 書き込み時刻以降なら hash で確認する（同一秒の取りこぼし対策）。

---

## 3. 計測結果（100k、WSL ext4）

| 条件 | 改善前 | 改善後（S1） | 備考 |
|---|---:|---:|---|
| status cold | 1.92 s | **1.18 s** | walk が支配（cold の readdir + 100k stat） |
| status warm | 1.14 s | **0.42 s** | 2.7× |
| `find`（d_type、stat なし）cold | 0.25 s | 0.25 s | 参考値 |
| `find` warm | 0.05 s | 0.06 s | 参考値 |

warm の内訳（改善後）:

| 段階 | 改善前 | 改善後 |
|---|---:|---:|
| walk | 0.27 s | 0.30 s |
| stat 判定 | 0.56 s | **0.01 s** |
| head | 0.13 s | 0.05 s |
| staged | 0.05 s | **0.00 s** |
| index | 0.10 s | 0.04 s |

**FS は律速ではない。** 改善前の `statx` は 200,219 回（1 ファイル 2 回）。改善後は 100,219 回（1 ファイル 1 回）で、理論下限に一致する。詳細は `docs/bench/2026-11-12-status.md`。

### 3.1 checkout 直後の status（C3-E、2026-11-14）

checkout が書く index に実 stat を持たせるようにしたため、checkout 直後の status は
**hash 0 回**で判定できる（`docs/bench/2026-11-14-status-after-checkout.md`）。

| 条件（100k） | wall | stat | hash |
|---|---:|---:|---:|
| checkout 直後 warm | 566 ms | 100,100 | **0** |
| 10 files 変更 | 451 ms | 100,100 | **10** |
| 10 files 削除 | 466 ms | 100,090 | **0** |
| untracked 10 | 453 ms | 100,110 | **0** |
| commit → checkout → status | 412 ms | 100,101 | **0** |

hash は「stat が index と一致しないファイル」だけに発生する。

2026-11-14 の再計測では、通常 status も cold 1,264 ms / warm 484 ms
（`find` の対照が +7% 遅い環境）。S1 の水準を維持している。

---

## 4. 実施済みの改善（2026-11-12）

### 4.1 パス成分ごとの stat をやめる

- `safe_worktree_path` は symlink 検査のため **パス成分ごとに `symlink_metadata`** する。`status` は直前に worktree 全体を走査しており、実ディレクトリの集合を知っている。
- 走査で通ったディレクトリ集合（`dirs`）を返し、`status` は親がそこに含まれる場合 `root.join(path)` で直接アクセスする。含まれない場合（親が symlink / 欠落）だけ従来の完全検査に落とす。

### 4.2 1 ファイル 1 stat（walk の metadata を再利用）

- 改善前は `walk` で 1 回 + stat ループで 1 回 = **1 ファイル 2 回の `statx`**（100k で 200,219 回）。`find` 相当は 1 回。
- `worktree::scan_worktree` が `(path, metadata)` を返し、`status` は index と walk を**マージ**して判定する。index にあって walk にない path は deleted、walk にあって index にない path は untracked。
- これで `statx` は 1 ファイル 1 回になり、stat ループ（0.21 s）と untracked 用の追加走査が消えた。

### 4.3 挙動

- 追跡ファイルが symlink に置き換わった場合は **modified**。
- 親ディレクトリが symlink に置き換わった場合、走査はその中に入らないため **deleted**（リンク自体は untracked として出る）。`add` / `checkout` は従来どおり symlink を拒否する。
- `status` は読み取り専用で、symlink を辿って内容を読むことはない（hash は walk で見つかった実ファイルのみ）。

---

## 5. Virtual FS / FS Cache Layer を入れない理由

| 観点 | 現状 |
|---|---|
| 律速 | metro のパス処理・割り当て。FS ではない |
| cold | 1.9 s のうち FS 由来は 0.9 s（walk）だが、これは readdir の実コスト |
| warm | FS 由来 0.05 s。キャッシュで削れる余地が小さい |
| リスク | キャッシュ無効化・通知欠落・mtime の粒度・時計戻り |
| 複雑性 | index とは別に「第二の正本」に近いものを持つ |

特に **ディレクトリ mtime はファイル内容の変更では更新されない**。untracked 検出には使えても、追跡ファイルの変更判定には使えない。変更判定には結局 per-file stat が必要で、そこが warm の 0.56 s の大半。

したがって、キャッシュを入れても warm の削減は限定的で、複雑性と整合性リスクに見合わない。まず以下を削る。

1. per-path の余分な stat（実施済み）
2. 走査での String / PathBuf 割り当て（`entry.path()` の回避、`file_type()` の利用）
3. head tree の平坦化（100k entry の `String` 生成）をストリーム比較にする（未実施）
4. index の読み込み（5 MB の decode）

---

## 6. 将来キャッシュを入れる場合の設計（保留）

```
StatusScanner
   ├── FsBackend   (OS 標準の readdir / stat / open)
   ├── FsCache     (取得済み metadata の保持。正本ではない)
   └── FsMonitor   (OS の変更通知。任意)
```

不変条件:

- **FS が正本**。キャッシュは常に再検証可能。
- 通知の欠落・監視停止・想定外の変更を検出したら**完全走査に戻す**。
- キャッシュは削除可能（`.metro/` 内の再生成可能ファイル）。壊れても正しさに影響しない。
- cold 性能を悪化させない（キャッシュ構築コストを cold に乗せない）。

導入判断は、上記 1〜4 を削った後の再計測で行う。目標は warm < 400 ms、cold < 1.2 s。

---

## 7. 未実施

- walk の割り当て削減（`entry.path()` の回避、パス文字列の再利用、`file_type()` の利用）
- head tree のストリーム比較（100k entry の平坦化をやめる）
- staged 判定のマップ生成をマージに置き換え
- index の読み込み（5 MB）の高速化
- 変更通知（inotify / ReadDirectoryChangesW）は v1.0 まで保留
- `checkout` の 1 ファイルごとの fsync（100k で 8 分超。別タスク）
