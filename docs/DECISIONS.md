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
| A2 | **ARM64 は対象外**。v0.1〜v1.0 のサポート宣言・CI ゲートから外す | RPi4 / Apple Silicon は非サポート。必要になった時点で別マイルストーン |
| A3 | **Linux は WSL2 Ubuntu x86_64 のみ**。ネイティブ Linux はゲートしない | CI は Windows 11 NTFS + WSL2 Ubuntu（ext4）の 2 環境。`/mnt/c` `/mnt/d` は 9p のため対象外 |
| A4 | Git の wire / storage / index 互換は非ゴール | 独自 format を維持 |
| A5 | v0.1 は single writer / multiple reader | 並列 write は writer lock で直列化。並列 commit の失敗は retryable |
| A6 | v0.1 は `reset --hard` を提供しない | untracked / dirty の暗黙破壊を避ける |
| A7 | format freeze は **v1.0 のみ** | v0.2 / v0.3 で format を変更する余地を残す |

---

## 2. 決議待ち（v0.1.x まで）

### D1. 電源断試験の合格条件

- 選択肢:
  - (a) VM で 50 サイクル、`fsck` 0 errors、ref→missing object 0、orphan object は許容
  - (b) VM で 100 サイクル、さらに audit 欠落も許容
  - (c) 境界ごとに 10 サイクル（add / object rename / index.next / ref replace / index apply）
- 推奨: **(c) + 全体 50 サイクル**。境界を網羅しつつ時間を抑える。
- 合格条件:
  - `fsck` 0 errors
  - ref が指す object の欠落 0
  - worktree のうち commit 済みでない新規ファイルの消失 0
  - orphan object / 不完全 audit は許容（warning）
- 決議が必要な理由: 「電源断で何を保証するか」を曖昧にすると、試験が通っても意味がない。

### D2. WSL のサポート範囲

- 選択肢:
  - (a) WSL2 + ext4 のみサポート。`/mnt/*` と WSL1 は非サポート
  - (b) WSL2 の `/mnt/*` も best-effort
  - (c) ネイティブ Linux も best-effort
- 推奨: **(a)**。`/mnt/*` は 9p で rename / fsync の保証が弱い。
- 追加決定: repo root が `/mnt/*` の場合、`init` で警告するか拒否するか。
  - 推奨: **警告のみ**（既存の OneDrive と同じ扱い）。

### D3. staged 変更がある checkout の扱い

- 現状: index を target に置き換える（staged 変更は失われる）。
- 選択肢:
  - (a) staged 変更があれば `StagedChanges` で拒否
  - (b) 自動 stash（v0.1 では stash 機能がないため、退避ファイルを作る）
  - (c) 現状維持（置き換え）
- 推奨: **(a) 拒否**。`--force` は v0.2。理由: 暗黙の作業損失を避ける。
- 影響: `COMMANDS.md` の checkout 記述を変更。テスト追加。

### D4. 性能目標

- 現状: 3,184 files で status 299 ms / fsck 423 ms（Windows NTFS）。
- 選択肢:
  - (a) 10k files: status <1 s、commit <1 s を **必須**。100k は stretch
  - (b) 100k files: status <200 ms、commit <500 ms を必須
  - (c) 性能はゲートしない（機能優先）
- 推奨: **(a)**。v0.1.x は 10k を必須、100k は v0.2.3 の stretch。
- 測定環境: Windows 11 NTFS と WSL2 Ubuntu ext4 の両方。

### D5. fault feature の隔離

- 現状: `fault` feature が `metro-storage` / `metro-core` にあり、`--all-features` で production に入り得る。
- 選択肢:
  - (a) 別 crate `metro-fault`（dev-dependency のみ）に移す
  - (b) feature のまま、CI で release バイナリに fault symbol がないことを検査
  - (c) feature を削除し、テスト専用バイナリに分離
- 推奨: **(b) を v0.1.x、 (a) を v0.2 まで**。短期は CI 検査、長期は crate 分離。

### D6. format のバージョン運用

- 選択肢:
  - (a) v0.1 は format v1 固定。v0.2 で v2 + `metro migrate`
  - (b) v0.2 でも v1 のまま追加フィールドを予約領域で吸収
  - (c) v0.2 で破壊的変更を許し、移行ツールは v0.3
- 推奨: **(a)**。v0.2 の chunking / Mount / 署名は v2 とし、v1 からの読み取りと移行を提供。

---

## 3. 決議待ち（v0.2 まで）

### D7. branchline のモデル

- 選択肢:
  - (a) branchline = 「external checkout を持つ line」。履歴型は line のみ
  - (b) branchline を独立した履歴型として複製する
- 推奨: **(a)**。`LINES.md` の方針と一致。object store を共有し、ref は line ごと。

### D8. `max_path_bytes` の扱い

- 選択肢:
  - (a) config 値を index / tree / fsck に貫通させる
  - (b) config から削除し、32,767 固定を明記
- 推奨: **(a)**。v0.2.3 で貫通。それまでは「32,767 固定」と明記し、config 値が異なる場合はエラー。

### D9. GC の安全規則

- 選択肢:
  - (a) tombstone を root にし、未到達 object は **明示 `gc` のみ**削除
  - (b) 一定期間後に自動削除
- 推奨: **(a)**。自動削除はしない。grace period は設けず、`gc --dry-run` を必須にする。

### D10. 署名・policy の時期

- 選択肢:
  - (a) v0.2.5（remote より前）
  - (b) v0.3（remote と同時）
  - (c) v1.0 まで延期
- 推奨: **(a)**。remote を署名なしで出すと、改ざん検出がないまま共有することになる。

---

## 4. 決議待ち（v0.3 まで）

### D11. merge の範囲

- 選択肢:
  - (a) 3-way、テキストのみ、rename detection なし、conflict marker は Git 互換
  - (b) 3-way + rename detection + binary merge
- 推奨: **(a)**。v1.0 まで rename detection は非ゴール。

### D12. remote / 認証

- 選択肢:
  - (a) 独自 protocol、transport は SSH のみ、push は署名必須
  - (b) HTTPS + token、署名は任意
  - (c) v0.3 では read-only clone のみ
- 推奨: **(a)**。transport を SSH に限定すると認証を自前実装しなくて済む。

---

## 5. 決議の期限

| 期限 | 決議 |
|---|---|
| v0.1.x 着手前 | D1, D2, D3, D4 |
| v0.1.x 完了前 | D5, D6 |
| v0.2 設計前 | D7, D8, D9, D10 |
| v0.3 設計前 | D11, D12 |

---

## 6. 変更履歴

- 2026-11-04: 初版。A1–A7（VM のみ / ARM64 対象外 / WSL のみ）と D1–D12 を整理。
