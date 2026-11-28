# unsafe × 電源断 VM マトリクス（2026-11-28）

- 版: 1.0
- 状態: **完了（10 ラウンド）**。unsafe の限界を確認
- 関連: `DURABILITY-UNSAFE.md` §9.8 / §12、`VM-POWERLOSS.md`、`BENCHMARK.md`
- 実行: `F:\metro\vm\qemu_powerloss_unsafe.ps1`（10 rounds、KeepGoing）
- 生データ: `bench/2026-11-28-unsafe-powerloss/unsafe_cycles.json` / `unsafe_summary.json`

## 1. 環境と構成

| 項目 | 値 |
|---|---|
| ホスト | Windows 11 Pro 10.0.26200 / AMD Ryzen 5 8500G / 31.1 GiB |
| QEMU | 11.1.0（`qemu-system-x86_64`、WHPX） |
| ゲスト | Ubuntu 24.04 cloud image（`noble-amd64.img`、`snapshot=on`） |
| VM | 1 GiB RAM / 2 vCPU |
| データディスク | 2 GiB ext4（label `metrodata`）、`cache=unsafe` |
| overlays | ラウンドごとに `qemu-img` の qcow2 差分ディスクを使用し、baseline を共有 |
| metro | `metro 0.3.1`（Linux x86_64、release） |
| baseline | critical で 100 ファイルを commit（`e7a43d4e`）、その後 `config set durability.mode unsafe --yes` |
| 監視 | `metro recover` → `metro fsck` → `metro show <baseline>` / `show HEAD` / sentinel |

## 2. 方法

- baseline は **critical** で作成し、`mke2fs -d` で data.img に固定した（durable な基準）。
- その後 config を **unsafe** に切り替え、VM の crash モードで
  `add` / `commit` ループを回す。
- 35〜55 秒のランダム待ちで QEMU を強制終了し、同じ overlay を check モードで起動する。
- check モードは `recover` → `fsck` → HEAD / baseline の読み取り → untracked sentinel を確認。
- 10 ラウンドを `-KeepGoing` で実行し、各ラウンドの overlay は終了後に削除。
- 判定:
  - **baseline_read**: critical で作った baseline が読めるか（critical 部分の生存）
  - **head_read / fsck**: unsafe 側の ref が指す commit と object が読めるか
  - **sentinel**: untracked が消えていないか

## 3. 結果

全 10 ラウンドで **critical baseline は生存**し、**unsafe の HEAD は読めず**、
`fsck` が欠落を検出した。`fsck` は全ラウンド exit 3。

| round | commits | kill s | fsck exit | errors | unreachable | head | baseline | sentinel | sec |
|---:|---:|---:|---:|---:|---:|---|---|---|---:|
| 1 | 800 | 43 | 3 | 2,821 | 100 | fail | ok | ok | 72.7 |
| 2 | 1,098 | 48 | 3 | 3,948 | 100 | fail | ok | ok | 78.1 |
| 3 | 1,079 | 50 | 3 | 3,732 | 100 | fail | ok | ok | 81.7 |
| 4 | 578 | 42 | 3 | 1,535 | 100 | fail | ok | ok | 72.2 |
| 5 | 1,431 | 54 | 3 | 4,975 | 100 | fail | ok | ok | 83.1 |
| 6 | 1,284 | 52 | 3 | 4,911 | 100 | fail | ok | ok | 79.9 |
| 7 | 343 | 37 | 3 | 852 | 100 | fail | ok | ok | 67.5 |
| 8 | 432 | 37 | 3 | 1,668 | 100 | fail | ok | ok | 67.5 |
| 9 | 615 | 39 | 3 | 1,792 | 100 | fail | ok | ok | 68.4 |
| 10 | 797 | 44 | 3 | 2,796 | 100 | fail | ok | ok | 74.5 |

集計:

- baseline_read: **10 / 10 ok**
- head_read: **0 / 10 ok**
- fsck: **10 / 10 exit 3**、errors は 852〜4,975（中央値 2,808.5）
- untracked sentinel: **10 / 10 ok**
- commits before kill: 343〜1,431（中央値 798.5）
- 1 ラウンド 67.5〜83.1 秒

## 4. 解釈

1. **critical の baseline は 10/10 で生存した。** critical の fsync と
   commit 検証は電源断に対して有効であり、D1 の結論と矛盾しない。
2. **unsafe の commit は失われる。** 800〜1,400 回の commit 後でも、
   `fsck` は 850〜5,000 個の object 欠落を検出した。
   `cache=unsafe` の書き込みキャッシュが電源断で失われるためで、
   これは D30 が「ベンチ・デモ専用」としている理由そのもの。
3. **ref が失われた commit を指し、HEAD が読めない。** baseline は読めるが、
   `metro recover` は自動で baseline に戻らない。`fsck` は検出するが修復しない。
   0.3.1 時点では `reset --hard <baseline>` も `recover_locked` で失敗し、
   ref の手動修復が必要だった。未リリースの `recover --list` / `recover --to <commit>`
   で復旧できるようになった（次のパッチ）。
4. §9.8 の「commit 済み object が失われない（critical 部分）」は、
   **critical baseline については満たす**。unsafe 側の commit は満たさない。
   unsafe を durability の選択肢として扱ってはいけない。
5. 副次的に、untracked sentinel は 10/10 で残った。worktree の untracked 保護は
   unsafe の電源断でも維持される。

## 5. 判定と推奨

- **unsafe は電源断耐性を持たない**。既定の `critical` を維持する。
- unsafe を使うのは、電源断・クラッシュを許容できるベンチ／デモに限定する。
- 将来 unsafe を実用にするなら、少なくとも次のどれかが必要:
  - ref 更新前の object 耐久性バリア（実質 critical）
  - 直前の durable ref を保持し、HEAD が読めない場合に `recover` が fallback する
  - unsafe 専用の明示的な「失われた commit を切り捨てる」復旧コマンド
- 本ラウンドではコード変更は行っていない。仕様どおりの危険性を確認した記録とする。

## 6. 再現

```powershell
# 1) baseline 兼 data.img を作成（WSL、mke2fs）
wsl -d Ubuntu-26.04 -e env OUT=/mnt/f/metro/vm/images_unsafe_20261128c `
    BIN=/home/nekomakura/metro-target/release/metro `
    sh /mnt/f/metro/vm/build_images_unsafe.sh

# 2) 10 ラウンド
powershell -NoProfile -ExecutionPolicy Bypass `
    -File F:\metro\vm\qemu_powerloss_unsafe.ps1 `
    -ImageDir F:\metro\vm\images_unsafe_20261128c `
    -LogDir F:\metro\vm\logs_unsafe_c -Rounds 10 -KeepGoing
```

- 生出力: `F:\metro\vm\logs_unsafe_c\unsafe_cycle_<n>_{crash,check}.out`
- 集計: `unsafe_cycles.json` / `unsafe_summary.json`（本書に同梱）

## 7. 変更履歴

- 2026-11-28: v1.0 初版（10 ラウンド、critical baseline + unsafe crash）。

## 8. `recover --to` の追試（2026-11-28）

上の 10 ラウンドとは別に、修正版（未リリース）の `metro recover --to <baseline>` を同じ QEMU 構成で検証した。check ブートで `recover --to <baseline>` → `fsck` → baseline / HEAD 読み取り。

| round | commits | recover_to | HEAD | baseline | fsck | errors | sentinel |
|---:|---:|---|---|---|---:|---:|---|
| 1 | 1,023 | rc=0 | `fd565f3b` | ok | 3 | 3,840 | ok |
| 2 | 1,360 | rc=0 | `fd565f3b` | ok | 3 | 5,224 | ok |

- `recover --to` は 2/2 で成功し、HEAD は baseline に戻り、baseline も読めた。
  `status` も動作した（3 行）。
- ただし `fsck` は依然 exit 3。**失われた unsafe tail の壊れた object が
  store に残る**ためで、HEAD から到達不能な object の破損を fsck が数えている。
  つまり「repo が使えない」状態は解消するが、「fsck が clean」にはならない。
- 破損した unreachable object の掃除は未実装。必要なら fsck の
  ignore-unreachable-corruption か、`recover --to` 後の明示 cleanup を設計する。
- 検証データ: `F:\metro\vm\logs_recoverfix\unsafe_cycles.json`。
