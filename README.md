# metro

Git に似た操作感を持つ独自のバージョン管理システムです。branch と worktree を `line` に統合し、`central` を既定の line とします。

## 状態

v0.1 scaffold のみ。まだ実装は入っていません。

- `metro/core`: ドメイン、ユースケース、ポート、インフラストラクチャの骨格
- `metro/cli`: `metro` バイナリの骨格
- `metro/addon`: v0.2 以降の拡張用（README のみ）
- `metro/package`: v0.2 以降のパッケージ用（README のみ）
- `docs/SPEC.md`: プロダクト仕様
- `docs/TECH.md`: 技術仕様
- `docs/LINES.md`: branchline / sideline 設計（v0.2 / v0.3）

## ビルド

```sh
cargo check --workspace
cargo test --workspace
```

## 設計の要点

- `line` = 履歴 + checkout + index + policy
- `central` はリポジトリルートを checkout とする例外
- `checkouts` / `trash` は line ID ベース
- index は `target_head` / `base_generation` / `index_generation` を持つ
- 複数ファイル操作は `transactions/` でジャーナリングする
- audit は `seq` / `id` / `prev` の hash chain
- commit は owners / policy のスナップショットを参照する

## 実装順

1. object storage
2. line management
3. index
4. transaction / recovery
5. status / diff / log

remote、packfile、view、pinned、addon、package は v0.2 以降です。
