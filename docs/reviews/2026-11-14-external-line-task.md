# 外部提出のコードレビュー（v0.1 line task、2026-11-14）

- 対象: 返却 tarball 内の**未コミット差分** 461 行
  - `crates/metro-cli/src/main.rs` +184
  - `crates/metro-core/src/repository.rs` +284
  - `crates/metro-core/src/lib.rs` +2（`LineMetadata` の re-export）
  - `line.rs` は無し（line の実装を repository.rs に同居）
- 採点: **100 / 100**、受入 58 ok / 0 fail、回帰（workspace + fault）ok
  - 結果: `F:\metro-test-easy\grading\results\`
- 本稿は点数ではなく、**実運用で壊れる経路**と**こちらの実装との差**の記録。

---

## 1. 実測で確認した不具合

候補の release バイナリ（`.../src/metro/target/release/metro`）で再現した。

### 1.1 tag 名の未検証 → `.metro` 外への書き込み・既存ファイル削除（重大）

```sh
metro tag '../escaped'          # .metro/escaped ができる（.metro/tags/ の外）
metro tag -d '../config.toml'   # .metro/config.toml が消える
metro status                    # metro: repository not initialized
```

- 原因: `cmd_tag` が `tags_dir.join(name)` を検証なしで使い、`std::fs::write` /
  `std::fs::remove_file` を直接呼ぶ。`..` を含む名前で `.metro` 配下の任意ファイルを
  上書き・削除できる。
- tag の保存も `fs::write`（atomic でない、fsync なし）。
- こちら: `line::validate_tag_name`（英数 `._-` のみ、`.`/`..`/先頭末尾 `.` を拒否）→
  `.metro/refs/tags/<name>` に `RefStore`（atomic + generation）で保存。

### 1.2 `close central` / `end central` が通る（重大）

```sh
metro close central        # exit 0。以後 add / commit が "line is closed" で全滅
metro change feature
metro end central          # central の line dir と ref が消える。復帰不能
```

- こちら: `close_line` / `end_line` は central を `CoreError::CentralLine` で拒否。
  `end_line` は current も拒否。候補は `end` のみ current を拒否し、central の保護が無い。

### 1.3 `end` の tombstone が読めない形式・`--reason` が捨てられる（中）

```text
metro end feature --reason "merged into central"
→ .metro/tombstones.toml:
   6476df... = "2c2558..."
```

- TOML としては valid だが、こちらの
  `Tombstones { lines: { <id>: { head, ended_ns, reason } } }` と非互換。
- 読み戻すコードが無いので、`--reason` は CLI でパースして捨てている。
- 結果として tombstone は GC / fsck の root にならず、「終了したが参照は残す」情報が失われる。

### 1.4 `cargo fmt --check` が落ちる（軽）

`cmd_tag` に列 0 の行が混在（`std::fs::create_dir_all(...)` の直後の `map_err` 行）。
提出前の `cargo fmt` 未実行。

---

## 2. 差分レビュー（重要度順）

### A. 状態破壊・データ損失

1. **tag のパストラバーサル**（1.1）。
2. **central の close / end**（1.2）。
3. **`change_line` の削除が lock / dirty 検証 / fsync の外**:
   - dirty 判定は lock 外の `status()`、checkout は `force = true` 固定。
     判定と実行の間に変更が入る（TOCTOU）。
   - checkout 後に「current index にあって target に無い path」を `fs::remove_file` で削除。
     dirty なら変更が消える。エラーは `let _ =` で握り潰し、dir fsync も prune もしない。
   - こちら: `checkout_entries` の preflight で削除対象を dirty 検証（force でなければ
     hash 比較）→ 本体で削除 → 親 dir を `touched` に積んで prune → dir fsync。
4. **`add_line` の ref 書き込みが `let _ =`**:
   `refs.update(0, from_head)` の失敗を無視する。失敗すると「index に entries があるが
   ref が無い」line ができる。`Index::new(..., generation = 0, written_at = 0)` も
   ref の generation（1）と一致しない。
5. **`write_current` の commit point が二重**:
   `current` を直接 atomic_write → `current.next` を書く → replace。
   `current.next` が意味を持たず、crash 時に `current` だけ新 line を指す状態を作れる。
   こちらは `current.next` → `atomic_replace` → remove の 1 経路のみ。
6. **`Repository::open` が `current` の `line.toml` 存在を検証しない**:
   ended line を指す `current` をそのまま受け入れる。`open_line` も存在検証なしのバイパス
   （CLI 経由では `resolve_line` が先に走るので露出は限定的）。

### B. 意味論・互換

7. `LineMetadata` に `id` が無く、`parent_line: Option<String>` は常に `None`
   （fork 元が記録されない）。こちらは `id` / `parent`（commit）/ `parent_line`（line 名）を保存。
8. **central の扱い**: 候補は init 時に `lines/<central>/line.toml` と `current` を書く。
   こちらは v0.1 互換のため暗黙 central（`line.toml` 無しでも `central` として解決）を使い、
   必要時に生成する。候補で `rename central x` すると、以後 `central` は別 line に化ける。
9. **ロック粒度**: 候補は全 line 操作が `self.lock()`（選択中 line のライタロック）のみ。
   別 line を選んだ 2 プロセスが同名 line を同時に作れる（一意性検査が repo-wide でない）。
   こちらは `repo_lock` → 対象 line lock の順。
10. **tag の保存先**: `.metro/tags` vs `.metro/refs/tags`。後者でないと fsck / GC の root に
    入らない（v0.3 の `gc --pack` 以降、tag 済み commit を到達可能性判定で落とす危険）。
11. `resolve_line` が id 指定で `line.toml` の存在のみ確認。未知 line のエラーは
    `RevisionNotFound`（こちらは `LineNotFound`）。
12. **監査ログなし**。こちらは `line.add` / `line.rename` / `line.change` / `line.close` /
    `line.end` を `audit::record` に残す。
13. **テスト追加なし**。受入テストが観測する範囲のみ。こちらは line / tombstone / crash /
    fsck を含む 130+ の workspace テスト。

---

## 3. こちらの実装との対応表

| 項目 | 候補 | こちら |
|---|---|---|
| 実装場所 | repository.rs に `LineMetadata` | `line.rs`（`LineMeta` / `LineStore` / `Tombstones` / `validate_name`） |
| メタデータ | name / status / parent_line(Option, 常に None) / created_ns | id / name / status / created_ns / parent(commit) / parent_line |
| current 解決 | 直接 read、検証なし | `LineStore::current`（未存在なら `LineNotFound`、ファイル無しは central） |
| line 切替 | current 直書き + next（二重 commit point） | `current.next` → `atomic_replace` → remove、`complete_pending_change` で復旧 |
| 切替の削除 | checkout 後に無検証削除・エラー無視 | preflight で dirty 検証 → 削除 → prune → dir fsync |
| ロック | line ロックのみ | repo lock + 対象 line lock（GC は全 line lock） |
| tag | `.metro/tags` + `fs::write` + 名前未検証 | `.metro/refs/tags` + `RefStore` + `validate_tag_name` + fsck/GC root |
| tombstone | 生 `id = "head"`、読み戻しなし | `[lines.<id>]` に head / ended_ns / reason、GC root、fsck |
| central 保護 | なし | `CentralLine` エラー |
| 監査 | なし | `audit::record` |
| テスト | 追加なし | 130+（line / tombstone / process_crash / checkout_fsck ほか） |

---

## 4. 総評

- 受入仕様（観測可能な CLI の振る舞い）は満たしている。実装の置き場所
  （repository.rs + CLI）も v0.1 の構成に沿っており、無理がない。
- 一方で「壊れた状態を作れる経路」が多い。tag のパストラバーサル、central の close/end、
  change の無検証削除、ref 書き込みのエラー握り潰しは、いずれも受入テストの外側。
- こちらの実装との本質的な差は機能数ではなく、**v0.1 の設計に組み込んだか**の一点:
  - ロック順序（repo → line）
  - index の品質（stat を持つ index、generation の一致）
  - ref / tag / tombstone を fsck と GC の root 集合に入れる
  - 失敗を握り潰さない（`Result` を返す）
  - 監査ログ
- 改善を依頼するなら優先順:
  1. tag 名の検証 + `refs/tags` へ移動
  2. central / current のガード
  3. tombstone を TOML スキーマに（`--reason` を保存）
  4. `let _ =` の除去
  5. `cargo fmt`

---

## 5. 再現手順

```sh
bin=/home/nekomakura/returned/metro-v0.1-line-task/src/metro/target/release/metro
mkdir -p /tmp/t && cd /tmp/t
"$bin" init
printf 'one\n' > a.txt
"$bin" add a.txt && "$bin" commit -m one

"$bin" tag '../escaped'          # .metro/escaped ができる
"$bin" tag -d '../config.toml'   # .metro/config.toml が消える
"$bin" status                     # metro: repository not initialized

"$bin" close central              # exit 0、以後 add / commit が line is closed
```

```sh
# central の end（別 line に切り替えてから）
"$bin" line add feature && "$bin" change feature
"$bin" end central                # central の line dir と ref が消える
"$bin" change central             # revision not found: central
```
