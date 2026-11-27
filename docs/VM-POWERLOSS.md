# VM / power-loss test environment

- 日付: 2026-11-06
- 目的: metro の VM レベル / 電源断クラッシュ試験
- 現状: **QEMU + Ubuntu 24.04 cloud image で D1 を完了**（ランダム 50 サイクル + 境界別 50 サイクル、すべて `fsck` 0）。WSL2 VM termination 13 回も実施済み。

## 1. QEMU + Ubuntu 24.04（推奨・実施済み）

### 構成

```text
qemu-system-x86_64 (WHPX)
  ├─ noble-amd64.img   Ubuntu 24.04 cloud image (snapshot=on, 使い捨て root)
  ├─ seed.img          cloud-init NoCloud (FAT, label cidata)
  ├─ data.img          ext4 (label metrodata, repo + metro + boot.sh)
  └─ mode.img          生のモードディスク ("crash" / "check")
```

- `data.img` は `cache=unsafe`。QEMU を強制終了すると書き込みキャッシュが失われ、**電源断に近い状態**になる。
- `mode.img` はファイルシステムを持たない生ディスク。`/dev/vdd` を `dd` で読み、`crash` / `check` を切り替える。
- root は `snapshot=on` なので毎回同じ cloud image から起動する。

### イメージ

| パス | 内容 |
|---|---|
| `F:\metro\vm\images\noble-amd64.img` | Ubuntu 24.04 cloud image（約 593 MB qcow2） |
| `F:\metro\vm\images\seed.img` | cloud-init seed（2 MB FAT, label `cidata`） |
| `F:\metro\vm\images\data.img` | 2 GB ext4（label `metrodata`） |
| `F:\metro\vm\images\mode.img` | モード切替用の生ディスク |
| `F:\metro\vm\images_boundary\*` | 境界別試験用の同構成イメージ（`metro-boundary` 入り） |

作成: `wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/build_images.sh`
境界別: `wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/build_images_boundary.sh`

### 実行

```powershell
# 1 サイクル（crash → kill → check）
powershell -File F:\metro\vm\qemu_powerloss_poc.ps1

# 複数サイクル
powershell -File F:\metro\vm\qemu_powerloss_cycles.ps1 -Rounds 3

# D1: ランダム 50 サイクル（untracked sentinel 付き、途中再開可）
powershell -File F:\metro\vm\qemu_powerloss_d1.ps1 -Rounds 50 -StartRound 1

# D1: 境界別 10 回 x 5 境界（images_boundary）
powershell -File F:\metro\vm\qemu_boundary_d1.ps1
```

### boot.sh の動作

- `mode=crash`: `metro add` / `commit` を無限ループ。開始時に `untracked_sentinel.txt` を作成し、未 track のまま残す。
- `mode=check`: `metro recover` → `metro fsck` → `UNTRACKED_SENTINEL` → `STATUS_LINES` → `poweroff -f`。
- `mode=boundary:<point>`: `metro-boundary <point> /mnt/data/repo` を実行。指定 fault point で `process::exit(134)` した直後に **`sync` せず** `poweroff -f` する。
- 出力はすべて `/dev/console`（QEMU の `-nographic` で取得）。

### 結果

| 試験 | 結果 |
|---|---|
| PoC 1 サイクル | crash 起動・45 秒後に kill・check で `FSCK_EXIT=0`、`STATUS_LINES=1` |
| 追加 3 サイクル | すべて `FSCK_EXIT=0`、`METRO_MOUNT_FAILED` なし、status 1 行 |
| 観測された破損 | `cache=unsafe` により ext4 の block bitmap checksum 不一致が実際に発生。再起動後の ext4 journal replay + `metro recover` で復旧 |
| 生データ | `F:\metro\vm\poc_result.json`、`qemu_cycles.json`、`logs/` |

### D1: ランダム 50 サイクル（2026-11-06 完了）

- 開始 17:48:08 / 終了 18:59:07。総所要 65.5 分、平均 78.6 秒/サイクル。
- crash 起動 → 35〜54 秒（平均 45.6 秒）で QEMU を強制終了 → check で `recover` / `fsck`。
- crash 前に `untracked_sentinel.txt` を作成し、電源断後も残ることを確認。

| 項目 | 結果 |
|---|---|
| `FSCK_EXIT=0` | 50/50 |
| ref→missing object | 0（`fsck` 0 で担保） |
| `UNTRACKED_SENTINEL=ok` | 50/50 |
| `METRO_MOUNT_FAILED` / check timeout | 0 / 0 |
| 生データ | `d1_cycles.json`、`d1_summary.json`、`logs\d1_cycle_*` |

- 28 サイクル目でホストのサーバー再起動が発生。残存 QEMU を 48 秒時点で kill し、手動 check で `fsck` 0 を確認してから `-StartRound` で再開した。

### D1: 境界別 50 サイクル（2026-11-06 完了）

- `metro-boundary`（`--features fault` 限定 bin）で指定 fault point に到達した瞬間に `process::exit(134)`。
- VM 側は `boundary:<point>` モードで実行後、`sync` せず `poweroff -f`（書き込みキャッシュ消失）。

| 境界 | ポイント（各 5 回） | 結果 |
|---|---|---|
| add | `atomic_write.before_rename` / `atomic_write.after_rename` | 10/10 |
| object rename | `object.before_rename` / `object.after_rename` | 10/10 |
| index.next | `index_next.before_write` / `index_next.after_write` | 10/10 |
| ref replace | `atomic_replace.before_rename` / `atomic_replace.after_rename` | 10/10 |
| index apply | `index.before_apply` / `index.after_apply` | 10/10 |

- 全 50 サイクルで `BOUNDARY_EXIT=134`（境界に到達）、`FSCK_EXIT=0`、mount 失敗 / timeout なし。
- 開始 19:02:57 / 終了 19:43:50。平均 49.1 秒/サイクル。
- 生データ: `d1_boundary_cycles.json`、`d1_boundary_summary.json`、`logs_boundary\`。

### D1 で発見・修正した不具合

- 38 サイクル目（親チェーン約 11,000 commits）で `metro fsck` が **stack overflow**（`thread 'main' has overflowed its stack`、exit 134）。
- 原因: `fsck::walk_commit` が commit の親を再帰で辿っていた。
- 修正: 明示スタックの反復 DFS に変更。回帰テスト `handles_a_long_commit_chain_without_stack_overflow`（2,000 commits / 256 KB stack）を追加。
- 修正版バイナリで round 38 を再 check → `FSCK_EXIT=0`。以降の 12 サイクルもすべて合格。

### 注意

- これは「ハードウェア電源断」ではなく、**VM 強制終了 + 仮想ディスク書き込みキャッシュ消失**の近似。
- `cache=unsafe` は意図的に安全性を下げている。通常の耐久性試験は `cache=none` で行う。
- `status` の行数は crash 中に作られた `crash.txt` / `untracked_sentinel.txt` の状態で 1〜2 行になる。どちらもデータ損失ではない。
- D1（境界ごと 10 回 + 全体 50 サイクル）は 2026-11-06 に完了した。上記のとおり `fsck` 0 / untracked 消失 0。

## 2. WSL2 VM termination（実施済み）

```powershell
wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/wsl_vm_prep.sh
powershell -File F:\metro\vm\wsl_vm_crash.ps1
```

- 13 回すべて `fsck` 0。
- 電源断ではなく VM termination。QEMU 試験の前段として有効。

## 3. Hyper-V（管理者権限待ち）

`Get-VM` / `Stop-VM` は access denied（実行ユーザーが管理者ではない）。
QEMU で代替可能なため、Hyper-V は必須ではない。

## 4. 注意

- `F:\metro\metro-sauce` / `F:\metro\metro-test` は消さない。
- `~/metro-vm/repo` は証跡として残す。
- WSL の repo root は ext4 側（`/home/...`）。`/mnt/*` は 9p のため対象外。

## 5. unsafe × 電源断マトリクス（2026-11-28 追記）

critical で baseline を作成し、config を unsafe に切り替えて crash ループを
35〜55 秒で電源断する 10 ラウンドを実施した。

- 構成: QEMU 11.1.0 / Ubuntu 24.04 / 2 GiB ext4 `cache=unsafe`、
  ラウンドごとの qcow2 overlay で baseline を共有。
- 結果: critical baseline 10/10 生存、unsafe HEAD 0/10、
  `fsck` 10/10 が欠落を検出（exit 3、errors 852〜4,975）、
  untracked sentinel 10/10 生存。
- 結論: unsafe は電源断耐性を持たない。既定の critical を維持し、
  unsafe はベンチ・デモに限定する。
- 詳細: `docs/bench/2026-11-28-unsafe-powerloss.md`。
- 実行スクリプト（リポジトリ外、`F:\metro\vm`）:
  - `build_images_unsafe.sh`（critical baseline + unsafe config の data.img）
  - `qemu_powerloss_unsafe.ps1`（overlay 付き 10 ラウンド）
