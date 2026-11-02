# Security / threat model

- 版: 1.0-draft
- 対象: v0.1
- 関連: `FORMAT.md`、`STORAGE.md`、`COMMANDS.md`

## 1. v0.1 の脅威モデル

v0.1 は **ローカル単一ユーザーのリポジトリ** を前提とする。

- remote / clone / push / pull はない。
- リポジトリの所有者は信頼する。
- 署名・owners / policy は v0.2。v0.1 の commit は認証しない。
- 監査ログは plain append。改ざん検知はしない。

## 2. 守るもの

1. リポジトリ外への書き込み（path traversal / symlink escape）
2. untracked file の消失
3. 破損 object / index / ref の読み込みによる panic / OOM
4. 不正な length / 展開サイズによる資源消費
5. 既存 tracked file の意図しない上書き

## 3. 守らないもの

- リポジトリ所有者による `.metro` の改ざん
- 同時に動作する悪意あるプロセスによる TOCTOU
- OS / ファイルシステムの脆弱性
- OneDrive / network FS の同期競合
- 署名の偽造（v0.1 は署名なし）

## 4. 実装上の必須対策

- tree entry の name は 1 component。`..`、絶対パス、`/`、`\`、NUL、`.metro*` を拒否する。
- symlink entry が他の entry の path prefix になる tree を拒否する（`a` が symlink で `a/b` が存在する等）。
- checkout は symlink の親を辿らない。`symlink_metadata` で判定する。
- untracked file を削除しない。checkout は「更新前の index に tracked だった path」だけを削除する。
- tracked file の local 変更を検出したら checkout を拒否する。
- object の header を先に読み、`payload_len` の上限を確認してから展開する。
- `entry_count` / `parent_count` / `string` 長に上限を設ける。
- 未知の type / version / kind を拒否する。
- writer lock は persistent file。stale lock を理由に手動削除を要求しない。
- `fsck` は破壊的修復を自動で行わない。

## 5. TOCTOU の扱い

v0.1 は path 検証 + `symlink_metadata` + temp → atomic replace で守るが、悪意あるプロセスが同時にディレクトリを差し替える TOCTOU までは保証しない。

- v0.1 の脅威モデル: **信頼できるローカルユーザー**。同時攻撃者は対象外。
- 信頼できないリポジトリを checkout する用途は v0.1 の対象外。
- v0.2 で `openat` / `O_NOFOLLOW`（Linux）と handle-based API（Windows）による強化を検討する。

## 6. テスト

- path traversal: `..`、絶対パス、drive letter、UNC
- symlink escape: symlink の親子衝突
- untracked file の保持
- tracked file の local 変更拒否
- 不正 header / length / type / version / kind
- payload 上限 / 展開上限
- index / ref の checksum 破損
- OneDrive / junction / reparse の拒否

## 7. v0.2 以降

- Ed25519 署名、owners / policy、hash-chain audit
- `openat` / `O_NOFOLLOW` / handle-based checkout
- OneDrive / network FS の対応
- malicious repository の fuzzing
