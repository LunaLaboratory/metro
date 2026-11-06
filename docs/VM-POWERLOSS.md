# VM / power-loss test environment

- 日付: 2026-11-06
- 目的: metro の VM レベル / 電源断クラッシュ試験
- 現状: **QEMU + Ubuntu 24.04 cloud image で PoC + 3 サイクル成功**。WSL2 VM termination 13 回も実施済み。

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

作成: `wsl -d Ubuntu-24.04 -e bash /mnt/f/metro/vm/build_images.sh`

### 実行

```powershell
# 1 サイクル（crash → kill → check）
powershell -File F:\metro\vm\qemu_powerloss_poc.ps1

# 複数サイクル
powershell -File F:\metro\vm\qemu_powerloss_cycles.ps1 -Rounds 3
```

### boot.sh の動作

- `mode=crash`: `metro add` / `commit` を無限ループ。
- `mode=check`: `metro recover` → `metro fsck` → `STATUS_LINES` → `poweroff -f`。
- 出力はすべて `/dev/console`（QEMU の `-nographic` で取得）。

### 結果

| 試験 | 結果 |
|---|---|
| PoC 1 サイクル | crash 起動・45 秒後に kill・check で `FSCK_EXIT=0`、`STATUS_LINES=1` |
| 追加 3 サイクル | すべて `FSCK_EXIT=0`、`METRO_MOUNT_FAILED` なし、status 1 行 |
| 観測された破損 | `cache=unsafe` により ext4 の block bitmap checksum 不一致が実際に発生。再起動後の ext4 journal replay + `metro recover` で復旧 |
| 生データ | `F:\metro\vm\poc_result.json`、`qemu_cycles.json`、`logs/` |

### 注意

- これは「ハードウェア電源断」ではなく、**VM 強制終了 + 仮想ディスク書き込みキャッシュ消失**の近似。
- `cache=unsafe` は意図的に安全性を下げている。通常の耐久性試験は `cache=none` で行う。
- `status 1 行` は crash 中に作られた `crash.txt`（未 commit/staged）で、データ損失ではない。
- D1 の完全合格には「境界ごと 10 回 + 全体 50 サイクル」が必要。現状は 4 サイクル。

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
