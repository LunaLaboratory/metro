# checkout の並列化（2026-11-14、D16 / C3-B〜D）

- 環境: WSL2 Ubuntu 24.04 / ext4 / root / 12 vCPU / 各ラウンド `drop_caches`
- データ: 10,000 / 100,000 files（v1 / v2 の 2 commit、全ファイルが異なる）
- 方法: `CHECKOUT_WORKERS="1 2 4 8 16" SIZES=... bash scripts/checkout-bench.sh`
  - 各 worker で 2 ラウンド（v1 → v2）。両方 cold。
- 実装: `METRO_CHECKOUT_WORKERS`（未設定なら `METRO_WORKERS`、既定 `min(2×CPU, 16)`）

---

## 1. 結果（wall、2 ラウンドの中央値）

| files | w=1 | w=2 | w=4 | w=8 | w=16 |
|---|---:|---:|---:|---:|---:|
| 10,000 | 1,487 ms | 839 ms | 702 ms | 622 ms | **549 ms** |
| 100,000 | 11,597 ms | 8,107 ms | 6,601 ms | 5,768 ms | **5,590 ms** |

- 10k: 2.7 倍（1.49 s → 0.55 s）
- 100k: 2.1 倍（11.6 s → 5.6 s）
- 100k の伸びが鈍いのは、**preflight（1.5 s、単一スレッド）**と
  ext4 の書き込み競合が支配的になるため。

## 2. 位相（100k、cold、2 ラウンド）

| worker | wall | preflight | read（累積） | write.data | dir fsync | file fsync |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 11.60 s | 1.57 | 1.57 | 0.86 | 0.013 | 0.010 |
| 2 | 8.11 s | 1.45 | 2.24 | 0.83 | 0.014 | 0.008 |
| 4 | 6.60 s | 1.52 | 3.51 | 1.17 | 0.018 | 0.007 |
| 8 | 5.77 s | 1.54 | 6.73 | 1.27 | 0.016 | 0.009 |
| 16 | 5.59 s | 1.56 | 20.50 | 1.76 | 0.020 | 0.008 |

- `checkout.read` は**累積**なので worker とともに増える（decompress の競合）。
  wall は 5.6 s なので、16 worker で約 3.7 倍の並列度が出ている。
- `dir fsync` はディレクトリ数（100）に固定、`file fsync` は index の 1 回のみ。
  **C2 の構造は並列化後も維持**。
- preflight は単一スレッドのまま 1.5 s。100k w16 では wall の 28%。

## 3. 実装（C3-B）

```text
preflight（単一）: パス検証・dirty 検査・target_paths を保持
        │
        ▼
bounded workers（METRO_CHECKOUT_WORKERS）
  各 worker: object read → temp write → rename → chmod
        │  失敗したら cancelled を立て、他は次の entry で停止
        ▼
全 worker を join
        │
        ▼
dir fsync（触れたディレクトリを 1 回ずつ）
        │
        ▼
index atomic write（呼び出し側）
```

- target path は preflight で確定済みなので、worker は再検証しない。
- path は一意（index が重複を拒否）なので、同一ファイルへの競合は起きない。
- `create_dir_all` は並行呼び出しに対して冪等。
- **fault injector 使用時は単一 worker**（thread-local の injector を worker が
  継承しないため）。`cargo test --features fault` と process_crash は従来どおり。

## 4. 検証（C3-D）

- `cargo test --workspace --locked`（Windows / WSL）: 130 + checkout_fsync 4 + CLI 28。
- `cargo test -p metro-core --features fault --locked`: process_crash 4（checkout 中断を含む）。
- 構造テスト: 400 files / 20 dirs で `worktree_files_written=400`、
  `worktree_dir_fsync=20`、`file_fsync=1`（並列経路）。
- worker 数不変テスト: 1/2/4/8/16 で worktree 内容と index が一致。
- 100k 実行後の実地確認: 全ファイルが v2、`status` 0 行、`fsck` 0 error。

## 5. 次の候補

1. preflight の並列化（1.5 s）。`--force` ではハッシュしないが、
   `safe_worktree_path` の成分 stat が残っている。
2. rename/chmod の削減（同一 mode の省略、rename の一括化）。
3. 書き込み先のディレクトリ分散（現状は 100 dirs で足りている）。
4. checkout 全体の journal（D16 の再検討事項）。
