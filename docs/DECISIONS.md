# metro 決議録

- 版: 1.0
- 日付: 2026-11-04
- 状態: 決定済み + 決議待ち
- 関連: `ROADMAP.md` / `RELIABILITY.md` / `FILESYSTEM.md` / `VERIFICATION.md`

---

## 1. 決定済み（2026-11-04）

| ID | 決定 | 影響 |
|---|---|---|
| A1 | **電源断試験は VM のみ**。物理機の電源断は行わない | 試験環境は Hyper-V / VirtualBox / QEMU のいずれか。実ストレージのファームウェア依存は対象外 |
| A2 | **ARM64 は通常サポート/CI ゲートの対象外**（D27 で RPi4 release gate のみ追加） | RPi4 / Apple Silicon は通常サポート外。リリース前に aarch64 build + RPi4 smoke を行う |
| A3 | **Linux は WSL2 Ubuntu x86_64 のみ**。ネイティブ Linux はゲートしない | CI は Windows 11 NTFS + WSL2 Ubuntu（ext4）の 2 環境。`/mnt/c` `/mnt/d` は 9p のため対象外 |
| A4 | Git の wire / storage / index 互換は非ゴール | 独自 format を維持 |
| A5 | v0.1 は single writer / multiple reader | 並列 write は writer lock で直列化。並列 commit の失敗は retryable |
| A6 | v0.1 は `reset --hard` を提供しない | untracked / dirty の暗黙破壊を避ける |
| A7 | format freeze は **v1.0 のみ** | v0.2 / v0.3 で format を変更する余地を残す |

---

## 2. v0.1.x の決議（D1–D6, D3a 決定済み）

> 2026-11-04: D1–D4 と D3a を確定。2026-11-07: D5–D6 を確定。以下は決定の記録。

### D1. 電源断試験の合格条件（決定済み）

- 選択肢:
  - (a) VM で 50 サイクル、`fsck` 0 errors、ref→missing object 0、orphan object は許容
  - (b) VM で 100 サイクル、さらに audit 欠落も許容
  - (c) 境界ごとに 10 サイクル（add / object rename / index.next / ref replace / index apply）
- **決定（2026-11-04）**: 境界ごと 10 サイクル + 全体 50 サイクル。`fsck` 0 errors、ref→missing object 0、新規 untracked の消失 0。orphan object / 不完全 audit は許容（warning）。
- **実施状況（2026-11-06 完了）**: WSL2 VM termination 13 回。QEMU + Ubuntu 24.04（`cache=unsafe`）で**ランダム 50 サイクル + 境界別 50 サイクル**（add / object rename / index.next / ref replace / index apply × 10）を実施。全サイクル `fsck` 0、ref→missing object 0、新規 untracked 消失 0、mount 失敗 / timeout 0。途中 38 サイクル目で `fsck` の再帰による stack overflow を発見し、反復 DFS に修正（回帰テスト付き）。詳細は `VM-POWERLOSS.md`。
- 決議が必要だった理由: 「電源断で何を保証するか」を曖昧にすると、試験が通っても意味がない。

### D2. WSL のサポート範囲（決定済み）

- **決定（2026-11-04）**: WSL2 + ext4 のみサポート。`/mnt/*` と WSL1 は非サポート。
- repo root が `/mnt/*` の場合、`metro init` は **警告のみ**（拒否しない）。
- 理由: `/mnt/*` は 9p で rename / fsync の保証が弱い。

### D3. staged 変更がある checkout の扱い（決定済み）

- **決定（2026-11-04）**: staged 変更（index と HEAD の差）があれば `StagedChanges` で拒否する。
- 回避策: `metro reset --mixed HEAD` で index を HEAD に戻してから checkout する。
- `--force` は v0.2。
- 実装: `Repository::checkout_entries` で mutation 前に検査。テスト追加済み。

### D3a. `checkout --force` の前倒し（決定済み）

- 背景: D3 で staged 変更を拒否すると、古い rev へ checkout した後に HEAD へ戻る手段がなくなる。
- **決定（2026-11-04）**: `checkout --force` を v0.1.x に追加する。
  - staged / dirty な tracked file を明示的に上書きする。
  - **untracked file は削除も上書きもしない**（`UntrackedConflict` は `--force` でも拒否）。
- 実装: `Repository::checkout_force` / `metro checkout --force`。テスト追加済み。

### D4. 性能目標（決定済み）

- **決定（2026-11-04）**:
  - 10k files: status < 1 s、commit < 1 s を **必須**
  - 100k files: status < 200 ms、commit < 500 ms は v0.2.3 の **stretch**
- 測定環境: Windows 11 NTFS と WSL2 Ubuntu ext4 の両方。
- 現状: 3,184 files で status 299 ms / fsck 423 ms（Windows NTFS）。

### D5. fault feature の隔離（決定済み 2026-11-07）

- 選択肢:
  - (a) 別 crate `metro-fault`（dev-dependency のみ）に移す
  - (b) feature のまま、CI で release バイナリに fault symbol がないことを検査
  - (c) feature を削除し、テスト専用バイナリに分離
- **決定**: **v0.1.x は (b)、v0.2 で (a)**。
  - v0.1.x: CI で release の `metro` に fault point 文字列が含まれないことを検査する。
  - v0.2: fault hook を production crate から外し、test-support / 別 crate に移す。`--all-features` でも production に注入できない状態にする。
- 実装（v0.1.x）: `scripts/check-no-fault.ps1` / `scripts/check-no-fault.sh` を `ci.ps1` / `ci.sh` / `ci-wsl.ps1` から実行する。
- 完了条件（v0.2）: `metro-core` / `metro-storage` に `fault` feature が存在せず、release バイナリの検査が不要になる。

### D6. format のバージョン運用（決定済み 2026-11-07）

- 選択肢:
  - (a) v0.1 は format v1 固定。v0.2 で v2 + `metro migrate`
  - (b) v0.2 でも v1 のまま追加フィールドを予約領域で吸収
  - (c) v0.2 で破壊的変更を許し、移行ツールは v0.3
- **決定**: **(a)**。
  - v0.1.x: format v1 を凍結する。wire 変更は行わない（互換な明確化のみ）。
  - v0.2: format v2 を追加する（chunking / Mount / 署名）。v2 reader は v1 を読める。`metro migrate` で v1 → v2 に移行する（crash-safe）。v0.2 以降の書き込みは常に v2。
  - v0.3: v1 の read 対応を落とす場合は v0.2 のリリースノートで告知する。
- 完了条件: v1 repo を `metro migrate` で v2 に変換でき、`fsck` 0。v1 と v2 の差分を `FORMAT.md` に記載する。

### D8. `max_path_bytes` の扱い（決定済み 2026-11-07）

- 選択肢:
  - (a) config 値を index / tree / fsck に貫通させる
  - (b) config から削除し、32,767 固定を明記
- **決定**: **(a)**。貫通は v0.2.3 で完了。
  - 1〜32,767 の `max_path_bytes` を index / tree / fsck / checkout で検査する。
- **実施状況（2026-11-07）**: v0.2.3 で config 値を index / tree / fsck / checkout に貫通。1〜32,767 を許可し、`Index::read` / add / commit / checkout / fsck が `max_path_bytes` を検査する。
- 完了条件（v0.2.3）: `max_path_bytes = 4096` の repo で 4,097 バイトの path が add / tree / fsck で拒否され、4,096 バイトは通る。

---

## 3. v0.2 の決議（D7, D9, D10 決定済み 2026-11-07）

### D7. branchline のモデル（決定済み 2026-11-07）

- 選択肢:
  - (a) branchline = 「external checkout を持つ line」。履歴型は line のみ
  - (b) branchline を独立した履歴型として複製する
- **決定**: **(a)**。`LINES.md` の方針どおり、object store を共有し ref は line ごと。branchline は worktree とローカル index だけを持ち、HEAD は `refs/lines/<id>` が唯一の正本。実装は v0.2.1。

### D9. GC の安全規則（決定済み 2026-11-07）

- 選択肢:
  - (a) tombstone を root にし、未到達 object は **明示 `gc` のみ**削除
  - (b) 一定期間後に自動削除
- **決定**: **(a)**。自動削除はしない。grace period は設けず、`gc --dry-run` を必須にする。root は open / closed line の ref、tag、ended line の tombstone。
- **実施状況（2026-11-07）**: `metro gc [--dry-run]` を実装。root は line ref / tag / tombstone / index の blob。`fsck --all-lines` が error の場合は拒否。repo-wide lock + 全 line lock を取る。

### D10. 署名・policy の時期（決定済み 2026-11-07）

- 選択肢:
  - (a) v0.2.5（remote より前）
  - (b) v0.3（remote と同時）
  - (c) v1.0 まで延期
- **決定**: **(a)**。v0.2.5 で Ed25519 署名・owners / policy・`verify` を入れる。remote（v0.3）を署名なしで出さない。

---

## 4. v0.3 の決議（D13 / D14 決定済み、D11 / D12 待ち）

### D11. merge の範囲（決定済み 2026-11-16）

- 選択肢:
  - (a) 3-way、テキストのみ、rename detection なし、conflict marker は Git 互換
  - (b) 3-way + rename detection + binary merge
- **決定: (a)**。
  - merge-base を使う 3-way merge。対象はテキストのみ。バイナリは自動 merge せず conflict。
  - rename detection なし。octopus なし。merge commit は **2 parent**（ours / theirs）。
  - conflict marker は Git 互換: `<<<<<<< HEAD` / `=======` / `>>>>>>> <rev>`。
  - fast-forward 対応。ours が theirs の祖先なら HEAD を theirs に進める（merge commit を作らない）。
  - **複数 merge-base は明示的に拒否**（仮想 merge-base は作らない）。共通祖先がない場合も拒否。
  - 削除/変更: delete/modify は conflict（存在する側を残す）、delete/delete は削除。
  - add/add: 同一内容は採用、異なる内容は conflict。
  - `merge --abort` は merge 開始前の HEAD / index / worktree を復元する。merge が追加した
    tracked file は削除し、元からあった untracked file には触らない。
  - 署名: merge commit も commit v2 の署名対象（`merge --sign`）、policy は `verify` が適用する。
- 実装: `crates/metro-core/src/merge.rs`（独立 engine）、`Repository::merge` / `merge_abort`、
  CLI `merge <rev> [--abort] [--sign] [-m]`。D12 の pull でも同じ engine を使う。### D12. remote / 認証

- 選択肢:
  - (a) 独自 protocol、transport は SSH のみ、push は署名必須
  - (b) HTTPS + token、署名は任意
  - (c) v0.3 では read-only clone のみ
- **決定: (a)**。transport を SSH に限定すると認証を自前実装しなくて済む。
- **追加決定（2026-11-16）**:
  - transport は SSH（公開鍵認証は SSH に委譲）またはローカルの `file://`（テスト用）。
    リモートでは `metro serve --stdio <path>` を実行する。
  - push は **全 commit の署名が必須**（transport の独立条件）。受信側で署名、trust、revoke、
    policy を独立に検証する。policy は strict なら違反を拒否、warn なら許可（push の署名必須条件は別）。
  - 通常 push は **fast-forward のみ**。force push は実装しない。
  - 転送は object 単位。受信側は object id を再計算して検証し、既存 object は省略する。
  - **ref 更新が push の commit point**。object 転送・検証がすべて成功した後に
    `RefStore` の CAS で原子的に更新する。途中で切断された場合、ref は動かない（未参照 object は残ってよい）。
  - pull は fetch（remote-tracking ref のみ更新）→ 取得 head の署名・policy 検証 →
    既存 MergeEngine で fast-forward または 3-way merge の順。
  - clone は init + fetch + 初期 ref / checkout。**remote の trust 情報は取り込まない**。
    公開鍵は手動で `key trust` する。未知の署名鍵は fsck warning、pull は拒否、push は拒否。
- 仕様・プロトコル: `docs/REMOTE.md`。実装: `crates/metro-core/src/remote.rs`、CLI `serve` / `remote` /
  `fetch` / `push` / `pull` / `clone`。

### D21. `reset --hard` の意味論（決定済み 2026-11-16）

- 対象: HEAD / index / tracked worktree を指定 commit の内容に一致させる。
  untracked・ignored は保持する。
- dirty な tracked file は破棄する（`--hard` の明示的な意味）。staged 変更も同様。
- merge 進行中（`merge.toml` がある）は拒否する（`merge --abort` を先に）。
- 順序は checkout と同じ耐久性設計: 全ファイル書き込み（temp → rename）→ dir fsync →
  index.next → ref の CAS → index の atomic replace。audit に `reset.hard` を記録。
- 中断時: HEAD は旧、worktree/index は部分的になり得る。`recover` が未確定の index.next を破棄し、
  `fsck` が不整合を報告、再実行で完了する（checkout と同じ非原子性として明記）。
- 実装: `Repository::reset_hard`、CLI `reset --hard <rev>`。検証: `verify/specs/v0_3_reset.py`
  （24 チェック、SIGKILL を含む）。

### D22. view / pinned（決定済み 2026-11-16）

- **view = sparse materialization**。worktree に出す tracked path の範囲だけを管理し、
  HEAD / index / 履歴 / ref は変更しない。
  - `view 外` の tracked file は「未 materialize」として status の削除判定から除外する。
    index は全ツリーのまま削らない。staged（HEAD vs index）は全件表示する。
  - view 切替は既存ファイルを削除しない。untracked / ignored は常に保持する。
  - `view apply` は view 内で存在しないファイルだけを materialize し、既存（dirty 含む）は上書きしない。
    `view clear` は全 tracked の欠損を materialize する。
  - checkout / reset --hard は view 外を書かず、view 外の削除もしない（index は全件保持）。
    merge は merge 中の view 変更を拒否し、conflict path は view に含めてから解決する。
  - 定義は `.metro/views/<name>.toml` + `.metro/view`。atomic replace、正規化、重複除去、
    空集合拒否。壊れた定義・有効 view の欠落はエラーにして操作を中止する。
- **pinned = GC 保持根**。commit / tree / blob / chunklist を指す不変の名前付きポインタ。
  - 保存先 `.metro/pins.toml`。名前の重複・参照先の不在はエラー。初期実装では参照先を変更しない。
  - `reachability::meta_roots` に `RootKind::Pin` として統合し、専用の走査を作らない。
  - 参照先が欠落した pin は **GC fail closed**。pin 操作と GC は repo-wide lock で直列化する。
  - remote tracking ref とは独立。fetch / pull / push で自動更新しない。
- 実装: `crates/metro-core/src/view.rs` / `pin.rs`、CLI `view` / `pin`。
  仕様: `docs/VIEW.md`。検証: `verify/specs/v0_3_view.py`（39 チェック）。

### D23. package / addon の範囲（決定済み 2026-11-16）

- 背景: v0.3 の残りは addon / package。外部コードを metro 内部にどう受け入れるか、
  権限・API 境界・互換性・信頼・配布形式を先に固定する必要がある。
- 仕様: `docs/PACKAGE.md`（承認条件を反映済み）。
- **決定**:
  - package と addon を分離する（addon は `[addon]` を持つ package）。
  - 実行は **外部子プロセス + stdio JSON RPC**。metro が唯一の writer で、object store /
    ref / lock を addon に渡さない。
  - 初期権限は **read-only**（`repo.read` / `worktree.read`）で default deny。
    `.metro` 内部・秘密鍵・trust・audit・store の生ファイルは RPC で公開しない。
  - 配布は **`.maps`**（決定的 tar + Ed25519 署名）。署名は tar digest とフッター
    （version / alg / key id）を含む。展開前にパス安全性・重複・symlink/特殊ファイル・
    上限を検査し、署名検証前に実行・展開しない。
  - 署名は必須。**信頼は手動**（既存の `key trust` / `revoke`）。未知・失効鍵は拒否。
  - RPC は 1 行 1 MiB、stdout は応答専用、リクエスト単位 timeout、自動再起動なし。
  - 互換性は manifest 版・addon API 版（api=1 を凍結）・metro semver の三段階。
    依存は検査のみ（存在・版・信頼・循環）。未解決は install / run を拒否。
  - 自動フックは初期実装なし（`addon run` のみ）。
  - D32（2026-11-19）で `api = 2` の capability を追加。`api = 1` は read-only のまま凍結する。
- 実装順: v0.2 の `remove` / orphan 検出を片付けた後、P1（manifest と `.maps`）→ P5。

### D24. branchline / sideline の remove と orphan 検出（決定済み 2026-11-16）

- 背景: v0.2 の未完操作。削除はデータ喪失に直結するため、保持するものと削除するものを固定する。
- **branchline remove**:
  - 削除するのは外部 checkout と registry エントリだけ。line / ref / index / object / 履歴は保持する。
    「branchline と外部 checkout の管理関係を解除する」操作と定義する。
  - 通常は branchline の worktree が clean（staged / unstaged / untracked なし）のときだけ許可。
    `--force` は dirty / untracked の破棄を明示する。ignored は削除の可否判定に含めない
    （checkout ごと削除されるため、残すことはできない。仕様として明記する）。
  - 削除対象は registry の checkout の範囲に限定する。実体パスを正規化し、
    `.metro/branches/<name>` 以外を削除しない。
  - repo-wide lock + 対象 line lock。dir 削除 → registry の atomic 更新。中断・再実行で安全に完了する。
  - audit `branchline.remove`。
- **sideline remove**:
  - 前提: nested が clean（dirty は `--force` でのみ許可）**かつ有効な中央バックアップ**があること。
    バックアップは `--force` でも必須。存在しない・破損・不完全なら拒否する。
  - バックアップ検証: `pack.toml` の head が nested の head と一致し、その closure が
    バックアップの object store で完全に読めること。
  - 順序（中断耐性）:
    1. nested の状態を検査
    2. 中央バックアップの存在・整合性・復元可能性を検証
    3. repo-wide lock + 親 line lock + nested の lock
    4. 親の**現在の状態**から Mount を除去する（過去の commit の Mount は不変）
    5. 親の更新を永続化
    6. nested データを削除
    7. registry を更新
  - Mount 除去後に停止しても nested は残り、再実行で削除を完了できる。中央バックアップは保持する。
  - audit `sideline.remove`。
- **orphan 検出**:
  - `reachable`（root から到達可能）/ `orphan`（存在するが到達不能）/ `dangling reference`
    （ref・tag・tombstone・pin が存在しない/不正な object を指す）を区別する。
  - orphan は破損ではない。`fsck` は orphan として**報告**し、削除は `gc` に委ねる（検出と削除を分離）。
  - `fsck` の orphan 集合と `gc --dry-run` の削除候補は完全一致する。判定は shared `Reachability` のみ。
  - dangling reference は error とし、`gc` は削除を開始しない（fail closed）。
  - sideline の中央バックアップは従来どおり root 対象外。
- **共通要件**:
  - 冪等性: remove の再実行は正常終了または明確な既削除結果。中断後に状態を壊さない。
  - 排他: repo-wide lock → line lock → nested lock の順序を固定する。
  - 障害注入: バックアップ検証後 / Mount 除去後 / 親の永続化後 / nested 削除中 / registry 更新中に
    SIGKILL を注入し、再実行で整合性が回復することを確認する。
- 実装順: branchline remove → sideline remove → orphan 検出 → v0.2 完了判定。

### D25. daemon / addon 自動実行（決定済み 2026-11-19）

- 背景: install 時の自動実行許可と常駐監視を v0.3 に含めるか。
- **決定**:
  - v0.3 では daemon・自動実行・install 時の自動実行許可を**実装しない**。
    実行は明示的な `addon run` のみ。
  - v0.4 で書き込み API / hooks / daemon / 自動実行許可を**まとめて**設計する。
    manifest に `auto_run` 等の予約フィールドを先行追加しない。
  - daemon を入れる場合は、監視対象・起動条件・再起動・停止・権限・監査を
    `docs/PACKAGE.md` の read-only 境界と同時に固定する。
- 理由: 常駐プロセスと自動実行は権限・監査・障害時の責務が大きく、
  read-only addon の境界が固まる前に個別実装すると後で破壊的になる。

### D26. addon package の保存単位（決定済み 2026-11-19）

- 背景: install 済み package を project 単位と device 単位のどちらで持つか。
- **決定**:
  - `.metro/packages/installed.toml` と `.metro/packages/<name>/<version>/` を
    **唯一の install registry** とする（project-local）。
  - device 側は `.metro/cache/addons` の **artifact cache のみ**を共有する。
  - device-scope の install registry は採用しない。
- 理由: trust・版・依存・有効/無効を repository 単位で固定でき、
  監査と再現性が保ちやすい。重複 artifact は cache で吸収できる。

### D27. RPI4 / ARM64 の検証（決定済み 2026-11-19）

- 背景: RPI4 は共用機で、常用の CI 実行環境にはできない。
- **決定**:
  - 通常 CI は x86_64 のまま。
  - **リリース前に aarch64 のビルド確認**を行う。方法は 2 つ:
    1. RPi4 上でネイティブに `cargo build --release -p metro-cli`（推奨。実機に近い）
    2. x86 環境で `cargo check --target aarch64-unknown-linux-gnu ...`（cross gcc が必要）
  - RPi4 には Rust 1.80 をユーザー空間に入れ、`sudo` なしでビルドできる。
    実機の `sudo -n` は検証済み。
  - RPi4 実機の smoke は**リリース前のみ**、共用機の空き時間に手動で行う。
    通常 CI に実機を入れない。
  - cross-check は `scripts/cross-check.sh`、手順は `docs/RELEASE.md` に固定する。
  - 2026-11-19: RPi4 で **ネイティブ release build (6m41s) と smoke が green**。
    結果は `docs/RELEASE.md` §6。

### D28. SDK の npm 公開（決定済み 2026-11-19）

- 背景: `@neko-makura/metro` 本体の公開は保留が決まっている。
- **決定**:
  - **`@neko-makura/metro-addon-sdk` のみ npm 公開**する。
  - `@neko-makura/metro` 本体は当面公開しない。
  - SDK は platform package を持たず、Timetable v0.1 / MetroAPI v1 は凍結済みのため、
    本体の release と独立に公開できる。
  - 実際の publish は npm 認証と 2FA を伴うため人間が実行する。
    手順と確認項目は `docs/RELEASE.md` に置く。
  - `engines` は `>=22 <27` とし、Node 26 までを視野に入れる。

### D29. Node の対応範囲（決定済み 2026-11-19）

- **決定**:
  - 下限は **Node 22**。22 未満は CI で拒否する。
  - CI は 22 と最新 LTS（24）で確認する。26 はリリース後に追加を検討する。
  - `package.json` の `engines` は `>=22 <27`。
  - Node の場所は device config の `node.path`、`METRO_NODE`、`PATH` の順で解決する（D23 / PACKAGE §11.7）。
  - 2026-11-19: Node 22.14.0 と 24.22.3 で `v0.3-addon` 47/47、full CI は 24.22.3 で green。

### D30. durability `unsafe`（決定済み 2026-11-19、レビュー反映）

- 背景: 機能追加を止め、最適化とプレゼン用の最大速モードが必要になった。
- **決定**:
  - repo config に `[durability] mode = "critical" | "unsafe"` を追加する。既定は `critical`。
  - `unsafe` はベンチマーク / プレゼン専用の明示 opt-in。環境変数では有効化しない。
  - unsafe が省略するのは **fsync のみ**:
    object / ref / index / repo config / worktree / audit。
  - commit 時の object 存在・型の検証（D15）は **unsafe でも維持**する。
    100k でも約 0.1 秒で、ホットパスではない。
  - pack の fsync・publish 後の再読み、**gc / pack / prune は durability 設定に関係なく critical 固定**。
  - temp + rename、hash、署名・trust・compat、lock、依存検査、path 検証は残す。
  - `status` / `fsck` / `commit` は unsafe を明示する。CI は critical のみ。
  - ベンチは critical vs Git `core.fsync=all`、unsafe vs Git `default` を混ぜない。
  - D13 の critical 既定と D15 は維持。D1 の電源断合格条件は critical のみ。
- 詳細: `docs/VRW.md` §6 / `docs/DURABILITY-UNSAFE.md`。

### D31. official native `.maps` profile（決定済み 2026-11-19、レビュー反映）

- 背景: 公式の Rust バイナリ addon を配りたいが、新しいコンテナ形式も拡張子も増やしたくない。
- **決定**:
  - **`.maps` のみを受理する。`.nmaps` 拡張子は採用しない。**
  - official native は `.maps` の manifest と official key で表現する。
  - `manifest = 2` / `api = 2`、`runtime = "exec"`、`[addon.native] official = true` を要求する。
  - official key 集合は metro バイナリに埋め込み、リリースで更新する。
    未定義・空なら `repo.commit` は許可しない（fail closed）。
  - 完全一致 platform entry 必須。`any` fallback は禁止。
  - official でも D32 の consent は必須。
  - `addon verify` は `profile = "official-native"` を表示する。
- 詳細: `docs/VRW.md` §8 / `docs/OFFICIAL-TRUST.md`。

### D32. addon capability grant（D23 改訂、決定済み 2026-11-19、レビュー反映）

- 背景: 今後の addon 開発では write が必要になるが、D23 の read-only 境界は維持したい。
- **決定**:
  - `manifest = 1` / `api = 1` は read-only のまま凍結。
    `manifest = 2` / `api = 2` で capability を宣言できる。
  - `api = 2` の RPC は **MetroAPI v2**（`docs/METRO-API-V2.md`）。
    Timetable は v0.1 のまま。長い `repo.apply` は
    `addon.progress phase:"running"` で 30 秒 deadline を延長する。
  - `api = 2` では `permissions` を使わず、`[addon.capabilities]` を正とする。
    併記は manifest 検証エラー。
  - capability: `worktree.write` / `worktree.delete` / `repo.stage` / `repo.commit`。
    `repo.ref` / `repo.gc` / `device` は禁止。`net` は後日。
  - 既定 deny。repo-local grant に package digest / version と一致して記録された場合だけ有効。
  - grant は `repo_id` / `granted_by` / `granted_on` に束縛する。
    不一致なら再同意。`.metro` ごとコピーされた grant を信頼しない。
  - install 時に明示同意。`--yes` だけでは RW を付与しない。
  - write は host-mediated API のみ。raw `.metro` アクセスは禁止。
  - staging + `repo.apply`。path 検証、lock、audit、revoke、version/digest 変更時の再同意を必須とする。
  - dirty / untracked の対象は全体拒否。旧内容を退避し、`addon apply --rollback` を提供する。
  - write capability を持つ addon は、起動時に展開ツリーの digest を再検証する。
  - `repo.commit` は run 開始時に pin した line にだけ許可する。初期版は official-only。
  - OS sandbox は D32 に含めない。現状は API 契約であり、直接 FS 書き込みは防げない。
- 詳細: `docs/VRW.md` §7 / `docs/ADDON-V2.md`。

### D33. `metro-vrw` 完全分割（決定済み 2026-11-19、レビュー反映）

- 背景: D30 / D32 の policy と write 経路が core / storage に散らばるのを避ける。
- **決定**:
  - 新 crate `crates/metro-vrw` を作り、repo / worktree の write をすべて集約する。
  - `metro-storage` は read-only の物理層、`metro-core` は VRW のクライアントにする。
  - VRW は VCS の意味論を持たない。`transaction(scope, actor, closure)` と
    `write_objects` / `replace_index` / `cas_ref` / `apply_worktree` などの
    primitive だけを公開し、commit / tree / merge は core が closure 内で実行する。
  - `Scope::Line` / `Scope::Repo` で line lock / repo-wide lock を選ぶ。
    lock 順序は repo → line → nested → packs。
  - pack の reader 用 shared lock は `metro-storage` が所有する。
    VRW は独自の `ObjectStore` / pack cache を持たない。
  - `.metro` 配下は原則すべて VRW の対象（addon cache / package registry / keys / audit を含む）。
    除外は `metro_dir` 外の device state と `.maps` build 出力のみ。
  - `metro-core` から repo / worktree への直接 `std::fs` write を禁止する。
  - 移行は fsync のみの unsafe プロトタイプ → VRW 骨格 → ref/index/object →
    worktree → 境界チェックの順。境界チェックには負例テストを置く。
- 詳細: `docs/VRW.md` §3–§11 / `docs/VRW-API.md`。

### D34. encryption at rest / addon sandbox（決定済み 2026-11-29）

- 背景: サイトの "Secure storage" が暗号化を連想させ、addon capability が
  OS sandbox と誤解されていた。
- **決定**:
  - v0.3.x では object store を**暗号化しない**。BLAKE3 による完全性検証と
    Ed25519 commit 署名のみを提供する。
  - content-addressed object ID と remote protocol の互換を優先し、暗号化は
    v1.0 以降に at-rest 層として別 format で設計する（既存 repo の migration を伴う）。
  - addon は **OS sandbox で実行しない**。D32 の capability は Metro API の
    write を制限する契約であり、直接の FS / プロセスアクセスは防がない。
  - サイト / README の表現を "Secure storage" から "Verifiable storage" に改め、
    非暗号化・非 sandbox を明記する。
- 詳細: `docs/VRW.md` §7.9、README「セキュリティと暗号化」。

### D35. pack v2 / delta compression（決定済み 2026-11-29）

- **決定**:
  - pack v2 を追加し、`gc --pack --delta` の opt-in でのみ生成する。
  - delta は zstd raw dictionary（base payload を辞書）で、chain 深さ1。
    base は同一 pack 内の plain record に限る。
  - 既定の `gc --pack` は v1 のまま。v2 reader は v1/v2 の両方を読む。
  - v1 reader は v2 を拒否する（誤読しない）。
  - 圧縮率が 5% 未満なら plain に戻す。
  - `gc --compact` は入力の版を引き継ぐ（v2 入力なら v2 + delta を再試行、v1 のみなら v1）。`--delta` / `--no-delta` で明示できる。
- 背景: M-6。delta は format freeze 前に判断する必要があった。
- base 選択: 0.3.9 で path hint を実装。index と各 line の first-parent 履歴（最大 512 commit）から同じ path の旧版を優先し、なければ直近候補に戻す。
- 未決: 実運用の圧縮率・read CPU、v2 を default にするか。
- 詳細: `PACK.md` §13、`FORMAT-FREEZE.md`。freeze は A7 のとおり v1.0。

### D13. add の fsync バッチ化 / durability mode（決定済み 2026-11-10）

- **決定**:
  - 既定は `critical`。object の file fsync と、ref 更新前の directory flush を維持する。
  - **bulk durability は採用しない**（現時点）。
  - 並列 object 処理を採用し、既定 worker は `min(2 × CPU, 16)`。`METRO_WORKERS` で上書きできる。
  - 将来、別のストレージバックエンドや耐久性モードを導入する際に再検討する。

- 背景: 100k files の初回 `add .` が 791.9 秒。object ごとの fsync が支配的（`PERF-2026-11-07-100k.md`）。
- 選択肢:
  - (a) 現状維持（`critical` のみ）。並列 fsync / 並列 object 書き込みだけで改善し、契約は変えない
  - (b) `durability.mode = "fast"` を追加し、object の fsync を省略して commit 時に ref だけ fsync する（電源断で object 消失のリスクを明示的に受容）
  - (c) `durability.mode = "bulk"`: object を fsync せずに書き、commit 前に store 全体を一括同期する（Linux の `syncfs` 等が必要。可搬性の設計が必要）
- 推奨: **(a) を既定**。性能が必要なユーザー向けに (b) を明示 opt-in で追加する場合は、D1 の合格条件（電源断で fsck 0）を (b) に適用しないことを明記する。
- **並列化の実測（2026-11-09）**: critical のまま 100k add が 55.9 s（16 worker、12 vCPU）。現時点で bulk は不要と判断し、**採用しない**。
- 既定 worker 数は `min(2 × CPU, 16)`。`METRO_WORKERS` で上書きできる。低コア環境で再評価する。
- **実施状況（2026-11-08）**: directory fsync を `write_deferred` + `flush_pending_dirs` でバッチ化。file fsync は各 object で維持し、add は index 更新前、commit は ref 更新前に flush する。bulk / fast モードは D13 で不採用（現時点）。
- **並列化（2026-11-09）**: `METRO_WORKERS` で add の read / hash / compress / file_sync / rename を並列化（静的チャンク、index と ref は単一 writer）。critical を維持したまま 100k add 55.9 s を確認し、D13 の根拠とした。

### D14. packfile の採用と形式（決定済み 2026-11-10）

- **決定**: (c) loose と pack を共存させ、`gc --pack` で pack に統合する（読み取りは loose 優先、次に pack）。
  - packfile 形式は `docs/PACK.md` v1 で固定。delta compression は初期実装では使わない。
  - pack → index の順で atomic publish。index のない pack は孤立として無視する。
  - `gc --pack` は loose を pack にまとめるだけで削除しない。loose 削除は別フェーズ。
  - commit の `verify.objects` は pack index のメタデータ参照で存在 + 型を確認できる（hash は fsck）。

- 背景: 100k files で loose object 100,102 個 / 416 MiB（元データの約 136 倍）。`PERF-ADVISORY-2026-11-08.md` の P0。
- 選択肢:
  - (a) loose object を維持し、pack は任意のバックアップ形式に限定する
  - (b) packfile を primary storage にし、loose は一時領域のみとする
  - (c) loose と pack を併存させ、`gc` で pack に統合する（読み取りは両方）
- 推奨: **(c)**。まず loose との共存と `gc --pack` を実装し、crash recovery / fsck / delta の可否を検証してから primary 化を判断する。
- 検討必須: pack index、delta compression の採用可否、pack の atomic 更新、部分破損時の復旧、pack 内 object の verify。
- **実測（2026-11-10、100k cold）**: fsck 18.53 → **1.85 s**（read.io 14.28 → 0.37 s）、commit 3.06 → **0.72 s**（verify.objects 2.73 → 0.13 s）、allocated 416 MiB → **26 MiB**、`gc --pack` 13.1 s。`docs/bench/2026-11-10-pack.md`。
- **実装（2026-11-10）**: `crates/metro-storage/src/pack.rs`、`ObjectStore` の loose→pack フォールバック、`gc --pack`（増分・冪等・loose は残す）、fsck の pack 検証。
- **削除フェーズ（2026-11-11、D14-F）**: `gc --prune-packed` を追加。`locks/packs.lock` の shared（reader）/ exclusive（pruner）で排他し、pack から読み直した object hash の一致を確認してから loose copy を削除する。冪等・再実行可能、Windows の削除競合はその object を残す。これにより pack が実運用の primary 読み込み経路になる。
- **ライフサイクル（2026-11-11、D14-G）**: pack builder を `PackSource` + `write_pack_from` に共通化し、読み込み・検証を並列化（`METRO_PACK_WORKERS`、既定 `min(2×CPU, 16)`、batch でメモリ上限）。`gc --compact` で複数 pack を 1 つに統合（重複除去・破損時中断・旧 pack 退役）。`gc --prune-packed` は fanout dir 単位で並列削除。

### D15. commit 時の object 検証範囲（決定済み 2026-11-08）

- 背景: 100k commit の 18.2 s のうち 16.7 s が `verify_new_commit` の全 object read（`docs/bench/2026-11-08-100k.md`）。
- **決定**: commit は新しい tree の全参照について **存在 + 型（header）** を検証する。内容ハッシュ / 展開の全件検証は `fsck` が担う。`add` は書き込み時に内容を検証する。
- 維持する保証: **ref は存在しない object / 型の違う object を指さない**。
- 失う保証: commit 時点での bitrot 検出。破損 object は commit を通り得るが、`fsck` が全件検査する。
- 追加条件: add と commit が別プロセスの場合も、参照先の存在確認は commit で行う。

### D16. checkout の性能と durability（決定済み 2026-11-12）

> 番号注: 当初 D15 と呼ばれていたが、D15 は commit 時の object 検証範囲（2026-11-08）で使用済みのため D16 とする。

- 背景: 100k files の `checkout --force` が 8 分超。10k の計測で per-file の `file fsync` 18.4 s + ディレクトリ fsync（毎ファイル）が支配的と判明（`docs/bench/2026-11-12-checkout.md`）。
- **決定**:
  - worktree は**派生ビュー**と位置づけ、checkout のファイル書き込みに per-file fsync を行わない。
  - 順序は「全ファイルを temp → rename」→「触れたディレクトリを 1 回ずつ fsync」→「index を atomic write」。ディレクトリ fsync は index より前。
  - 途中クラッシュでは worktree が部分的に更新され index は旧版のまま。`status` が検出し、再 `checkout` で修復する。**object / ref の耐久性は従来どおり critical**。
  - 個々のファイル置換は atomic（temp + rename）。checkout 全体の atomicity は保証しない（journal は未実装）。
- 維持する保証: untracked を書き込み・削除しない、dirty を `--force` なしで上書きしない、symlink / reparse point を拒否する。
- 失う保証: checkout 中断時に worktree が「全ファイル旧」または「全ファイル新」になること。部分更新を許容する。
- 再検討: checkout 全体の atomicity が必要になったら journal / transaction marker を導入する（`docs/STATUS.md` ではなく本決議の下で設計）。
- **並列化（2026-11-14、C3-B）**: 書き込み（object read → temp → rename → chmod）は `METRO_CHECKOUT_WORKERS`（既定は `METRO_WORKERS` と同じ）で並列化する。パスは一意なので競合しない。**全 worker の完了 → dir fsync → index** の順序は変えない。fault injector 使用時は thread-local の都合で単一 worker に固定する。
- **preflight（2026-11-14、C3-E）**:
  - 親ディレクトリの検証はディレクトリ単位で 1 回（100k で約 50 万 stat → 10 万 + 100）。
  - 対象エントリの stat / dirty 検査は並列化する（読み取りのみ。エラーはパス順で最初）。
  - **index は書き込み後の stat で再構築する**。tree の entry をそのまま使うと mtime/size が 0 になり、次の status / checkout が全ファイルを hash してしまう。
  - 結果: 100k 5.59 → 3.87 s、preflight 1.56 → 0.14 s、非 force の dirty 28.4 s（累積）→ 0.03 s。

### D17. 検証・採点システム v2（決定済み 2026-11-14）

- 背景: v0.1 line task の旧採点は CLI の振る舞い 58 項目だけで、外部提出に 100 / 100 を付けた。
  しかし同じ実装で `tag -d ../config.toml` が `.metro/config.toml` を削除し、
  `close central` / `end central` が central を破壊し、`end --reason` が読めない
  tombstone を書くことを実測で確認した。欠陥クラスに対する検出感度は 0 だった。
- **決定**:
  - 採点を L0 契約 / L1 振る舞い / L2 敵対的・データ保護 / L3 不変条件 / L4 クラッシュの
    5 層に分ける（100 点）。L2 の critical 違反は合計を 55 で頭打ちにする。
  - 検査は公開 CLI のみ。JSON・`fsck --all-lines`・名前検証・fork 元の記録を v2 の契約に加える。
  - grader 自身の感度を mutant shim で測る（`verify/selftest`）。参照実装 100、
    全 mutant が指定検査で失点することを CI 条件にする。
  - 性能・耐久性（syscall 形状・crash・EIO）は候補課題の外なので
    `v0.3-storage` spec に分離し、自プロジェクトのゲートとして回す。
- 維持する保証: 観測可能な CLI の振る舞いだけを採点する（`.metro/tags` か `refs/tags` かは問わない）。
- 失う保証: v1 と v2 の点数の直接比較。過去の提出は v1 の点数を維持し、v2 は参考値として併記する。
- 実装: `projects/software/metro/verify/`、方針は `docs/GRADING.md`。

### D18. worktree 一時ファイルの名前と後始末（D16 の補足、2026-11-14）

- 背景: checkout は「temp → rename」で書くが、temp を対象ディレクトリに `<pid>-<n>.tmp`
  で作っていた。`change` 中の SIGKILL で worktree に temp が残り、`status` が untracked
  として表示し、非 force の再実行が dirty 判定で止まることを検証で発見した。
- **決定**:
  - worktree の temp は予約接頭辞 `.metro-tmp-` を付ける。walk は `.metro*` を無視するため
    `status` に出ない。
  - `fsck --prune-temp` が `.metro` と worktree の両方から `.metro-tmp-*` を削除する。
    ユーザーの `*.tmp` は削除しない。
  - D16 の「全ファイル書き込み → ディレクトリ fsync → index」の順序は変えない。
- 検証: `process_crash` の checkout 断、`v0.2-line` の crash 検査、
  `prune_temp_files_removes_checkout_temps_but_not_user_tmp`。

### D19. 到達可能性 GC と pack の削除（決定済み 2026-11-15）

- 背景: `gc` は loose の到達不能しか削除できず、pack 化が進むと実質何もしない。
  root 集合も `gc` と `fsck` で別実装で、`add` 直後の `fsck --all-lines` が staged blob を
  unreachable と誤報告する（BUG-0012）。
- 仕様: `docs/GC.md`（root 集合・走査・削除手順・中断・報告・テスト計画）。
- **決定**:
  - `gc` 1 回で loose と packed の両方を削除する（packed 候補がある時だけ repack）。
  - packed は「到達可能 packed のみの新 pack を作り、旧 pack を退役」で削除する。
    部分書換はしない。新 pack の検証・publish・読み取り確認が終わるまで旧 pack を削除しない。
  - 到達可能 packed が 0 件なら空 pack を作らず全 pack を退役する。到達可能な loose は保持する。
  - `index.next` を root に含める。解析できるものは採用、解析不能なら GC を中断する。
  - `.metro/sidelines/` と sideline 本体は今回の対象外。sideline は central の object を参照しない
    ため、central GC は sideline のデータを削除し得ない（境界は `docs/GC.md` §3.3）。
  - 到達可能性は `collect_roots` / `walk_objects` / `ReachabilityResult` の共通基盤に集約し、
    fsck と gc が同じ結果を使う（BUG-0012 の修正）。
- 報告: `reachable_loose` / `reachable_packed` / `removed_loose` / `removed_packed` /
  `retired_packs` / `removed_total` を区別する。
- 実装順: `docs/GC.md` §10（G7-1〜G8-5）。
- **実施状況（2026-11-15）**: G7-1〜G7-3 完了。`crates/metro-core/src/reachability.rs` に
  `collect_roots` / `walk` / `Reachability` を実装し、fsck と gc の独立した root 判定を撤去した
  （BUG-0012 の修正）。G8-1〜G8-5 も完了: 到達不能 packed は「到達可能のみの新 pack を検証・
  publish・読み取り確認してから旧 pack を退役」で削除し、到達可能 packed 0 件なら全 pack を退役する。
  100k fsck の再計測は `docs/bench/2026-11-15-fsck-stats.md`（warm）。cold は root 権限待ち。

### D20. v0.2.5 署名の運用（決定済み 2026-11-15）

- 背景: D10 で「remote より前に署名」と決定済み。設計は `docs/V0.2.5-SIGNING.md`。
- **決定**:
  - commit v2（Ed25519）を採用し、署名対象は `b"metro-commit-v2\0"` + 署名を除く body。
    形式は `docs/FORMAT.md` §3.4a。v1 commit はそのまま読める（未署名は warning）。
  - 鍵は `metro-sign` crate に隔離し、core は dalek に直接依存しない。
  - key-id = BLAKE3(公開鍵) の先頭 8 バイト hex。秘密鍵は repo に置かず、
    `~/.config/metro/keys/<id>.key`（0600）に保存する。`HOME` / `USERPROFILE` を使用。
  - `verify` の既定は HEAD。`--all` で現在 line の履歴。policy は `warn` / `strict`。
  - `fsck` は署名不正・未信頼・失効を error、未署名を warning とする。
    policy が `require_signature` なら未署名は policy 違反（strict で error）。
  - path の policy は **最長一致の prefix** 1 つを適用する（glob は v0.3 以降）。
  - audit log は BLAKE3 ハッシュチェーン（`prev` / `hash`）を持ち、`fsck` は鎖の破れを
    error、未完了 tail を warning とする。旧形式（`prev` / `hash` なし）は legacy prefix として読む。
    監査ログは commit point ではないため、欠損や追加失敗で操作を止めない。
- 実装: `crates/metro-sign`、`crates/metro-core/src/signing.rs`、commit v2（`metro-format`）。
- 検証: `verify/specs/v0_2_5_signing.py`（48 チェック）、core の署名テスト 5 件。
- 未決のまま残す: N-of-M / key rotation / passphrase 保護（v0.3 以降）。

---

### O-1. push 受信の lock / transaction 境界（決定済み 2026-11-26）

- 背景: `push` 受信は line lock を取らず ref の CAS のみだった。受信 repo が同時に
  ローカル commit される運用（local remote）では、M-15 と同じ「ref 読み → 検証 →
  ref 書き」の窓が残る。また、受信した object は ref 更新まで到達不能なため、
  同時 `gc` が先に削除し得る。
- 決定: **(a) + (c)**。受信側は ref の読み取りから fast-forward / 署名 / 到達性の
  検証、ref 更新までを **repo lock + line lock** の内側で行う。CAS は最終防波堤
  として残す。object の受信（ingest）は lock の外で行い、検証と ref 更新だけを
  lock する。
- 実装: `remote::serve_push` が `with_repo_line_tx_for(line)` を使う。repo lock は
  `gc` の root 収集と直列化し、受信 object の削除競合を防ぐ。
- 影響: push 中は同一 repo の他 line の書き込みも待つ。push は低頻度なので
  正しさを優先する。CLI の remote コマンドは `REMOTE_CLI_ENABLED = false` の間は
  無効で、`METRO_REMOTE=1` の spec 実行時に検証する。

---

## 5. 決議の期限


| 期限 | 決議 |
|---|---|
| v0.1.x 着手前 | D1, D2, D3, D3a, D4（**2026-11-04 決定済み**） |
| v0.1.x 完了前 | D5, D6（**2026-11-07 決定済み**） |
| v0.2 設計前 | D7, D9, D10（**2026-11-07 決定済み**） |
| 追加 | D8（**2026-11-07 決定済み**。v0.1.x は固定 + 非既定値拒否、v0.2.3 で貫通） |
| v0.3 設計前 | D11（**2026-11-16 決定済み**）, D12（**2026-11-16 決定済み**） |
| v0.3 操作 | D21（**2026-11-16 決定済み**。`reset --hard`） |
| v0.3 view / pinned | D22（**2026-11-16 決定済み**。`docs/VIEW.md`） |
| addon / package 実装前 | D23（**2026-11-16 決定済み**。`docs/PACKAGE.md`） |
| v0.2 残課題 | D24（**2026-11-16 決定済み**。remove / orphan 検出） |
| v0.3 addon 残り | D25（**2026-11-19 決定済み**。daemon / 自動実行は v0.4）, D26（**2026-11-19 決定済み**。project-local registry）, D27（**2026-11-19 決定済み**。ARM64 は release gate）, D28（**2026-11-19 決定済み**。SDK のみ公開）, D29（**2026-11-19 決定済み**。Node 22 下限） |
| v0.3 最適化 / VRW | D30（**2026-11-19 決定済み**。unsafe）, D31（**2026-11-19 決定済み**。official native profile）, D32（**2026-11-19 決定済み**。addon capability）, D33（**2026-11-19 決定済み**。`metro-vrw` 完全分割） |
| v0.3 性能作業前 | D13, D14（**2026-11-10 決定済み**） |
| D14-G7/G8 着手前 | D19（**2026-11-15 決定済み**。`docs/GC.md`） |
| v0.2.5 実装前 | D20（**2026-11-15 決定済み**。`docs/V0.2.5-SIGNING.md`） |

---

## 6. 変更履歴

- 2026-11-04: 初版。A1–A7（VM のみ / ARM64 対象外 / WSL のみ）と D1–D12 を整理。
- 2026-11-04: D1–D4 を推奨案で決定。D3（staged checkout 拒否）と D2（`/mnt/*` 警告）を実装。
- 2026-11-26: O-1（push 受信の repo lock + line lock、CAS は最終防波堤）を決定。
- 2026-11-26: `metro index rebase` の実装に伴い、`RebaseRequired` の復帰手順を
  `index rebase` / `fsck --rebuild-index` の二択として明記。
