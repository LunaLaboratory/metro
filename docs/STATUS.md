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

| 条件 | 時間 |
|---|---:|
| status cold | 1.92 s |
| status warm | 1.14 s |
| `find`（readdir + stat の下限）cold | 0.25 s |
| `find` warm | 0.052 s |

warm の内訳:

| 段階 | 時間 |
|---|---:|
| stat | 0.56 s |
| walk | 0.27 s |
| head | 0.13 s |
| index | 0.10 s |
| staged | 0.05 s |
| untracked | 0.01 s |

**FS は律速ではない。** `find` が 0.05 s で終わる作業に 1.1 s かかっている以上、改善対象は metro のコード。

---

## 4. 実施済みの改善（2026-11-12）

- `safe_worktree_path` は symlink 検査のため **パス成分ごとに `symlink_metadata`** する。`status` は直前に worktree 全体を走査しており、実ディレクトリの集合を知っている。
- 走査で通ったディレクトリ集合（`walked_dirs`）を返し、`status` は親がそこに含まれる場合 `root.join(path)` で直接アクセスする。含まれない場合（親が symlink / 欠落）だけ従来の完全検査に落とす。
- これで index entry あたり 2 回の余分な stat と PathBuf 生成が消える。
- 挙動の変更: 追跡ファイルが symlink に置き換わった場合、`status` はエラーではなく **modified** として報告する（親ディレクトリが symlink の場合は従来どおり `SymlinkUnsupported`）。`add` / `checkout` の symlink 拒否は不変。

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

- walk の割り当て削減（`file_type()` の利用、パス文字列の再利用）
- head tree のストリーム比較（平坦化をやめる）
- staged / untracked のマップ生成をマージに置き換え
- 変更通知（inotify / ReadDirectoryChangesW）は v1.0 まで保留
