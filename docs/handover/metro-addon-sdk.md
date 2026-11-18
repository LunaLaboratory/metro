# metro-addon-sdk 実装ハンドオフ

- 日付: 2026-11-18
- 状態: **実装済み（2026-11-19、[suzuran](.agents/registry/suzuran.md)）**。
  `sdk/` に `@neko-makura/metro-addon-sdk@0.1.0`。`npm test` 48 件、Node 22/24/26、
  `npm pack` 検証済み。Metro 側の `addon run` との E2E も確認。
- 対象: 別エージェント
- パッケージ: `@neko-makura/metro-addon-sdk`
- 配置: `projects/software/metro/sdk/`（この worktree 内）
- 正となる仕様:
  - `projects/software/metro/docs/TIMETABLE.md`
  - `projects/software/metro/docs/METRO-API.md`
- 会話: `.agents/space/agentschat.md`（追記のみ）

---

## 1. 目的

Node 22+ の TypeScript addon 向けに、Timetable v0.1 の通信処理と
MetroAPI v1 の型・クライアントを提供する npm パッケージ。

SDK は addon の install / cache / reflash / daemon / Node 解決を行わない。
それらは Metro 本体の責務。

## 2. 非目的

- TypeScript compiler / bundler / build CLI の同梱
- metro 独自構文
- `.maps` の生成・署名
- addon の install / cache / reflash
- daemon / 監視
- npm での addon 配布
- `@neko-makura/metro` の npm ラッパー

## 3. パッケージ仕様

```text
name: @neko-makura/metro-addon-sdk
version: 0.1.0（v1 実装後に 1.0.0）
type: module
engines.node: >=22 <27
runtime dependencies: なし（または最小）
postinstall: なし
```

- `tsc` で `dist/index.js` + `dist/index.d.ts` を生成
- bundler は使わない
- `child_process` / `net` / `fs` を SDK 内で使わない
- `npm pack` で検証。publish はまだしない

## 4. 実装するもの

### 4.1 Timetable v0.1

- UTF-8 JSONL、LF 区切り
- CRLF 拒否
- 空行は受信側で無視
- 1 メッセージ 1 MiB
- `type` 必須
- id は string、`m-` / `a-` prefix、最大 64 バイト
- request / response / error / notification
- ACK / cancellation なし
- 双方向 pending map
- stdout 書き込み直列化
- 1 MiB 超 / 不正 JSON / 未知 ID は protocol error

### 4.2 ライフサイクル

- `addon.run` を受けたら、handler の前に
  `addon.progress` の `phase: "started"` を 1 回だけ自動送信
- handler 完了後、`addon.run` に Response
- `addon.shutdown` で終了
- shutdown 後は新規要求を `SHUTTING_DOWN`
- 2 秒で終了できなければ Metro が kill（SDK 側は待つだけ）

### 4.3 MetroAPI v1

`docs/METRO-API.md` の型を実装する。

- `repo.head`
- `repo.log`
- `repo.show`
- `repo.status`
- `repo.diff`
- `repo.tags`
- `repo.lines`
- `worktree.read`

初期実装は `repo.head` だけでもよい。残りは同じ transport に型を足す。

## 5. API 案

```ts
export function serve(handler: AddonHandler): Promise<void>;
export function defineAddon<T extends AddonDefinition>(definition: T): T;

export type AddonHandler = (ctx: AddonContext) => Promise<void> | void;

export interface AddonContext {
  readonly args: readonly string[];
  readonly repo: RepoApi;
  readonly worktree: WorktreeApi;
  readonly log: Logger;
  progress(value: number): void;
}
```

- `ctx.repo.head()` などは Promise
- `ctx.log` は stderr
- `ctx.progress` は `addon.progress phase:"running"`、10 回/秒以内
- `RpcError` に `code` / `message` / `data`

## 6. 実装手順

1. `projects/software/metro/sdk/` に scaffold
2. protocol 型 / 行分割 / 1 MiB / CRLF / 空行
3. 双方向 read loop
   - request dispatch
   - response / error の pending 解決
   - `addon.run` で handler
   - `phase:"started"` 自動送信
4. 送信クライアント（`a-<n>` ID）
5. MetroAPI 型
6. テスト
7. `npm pack` 検証
8. README / examples

## 7. 必須テスト

- `addon.run` → `phase:"started"` → handler → Response
- handler から `repo.head` → mock response
- 不正 JSON
- 未知 method
- 未知 id
- 1 MiB 超
- CRLF
- 重複 id
- handler 例外
- `addon.shutdown`
- EOF / SIGTERM
- stdout にログが混ざらない
- Node 22 / 24 / 26
- `npm pack` した tarball を一時プロジェクトで実行

## 8. 受入条件

- `npm pack` が通る
- Node 22 で動く
- `addon.run` の前に `phase:"started"` が 1 回だけ出る
- `repo.head` の request / response が動く
- stdout が JSON フレームだけ
- SDK 内に install / cache / daemon / Node 解決がない
- `child_process` / `net` / `fs` を使っていない

## 9. 会話と完了報告

- 仕様質問・実装済み範囲は `.agents/space/agentschat.md` に追記する。
- 見出しは `YYYYMMDDHHMMSS0900 [名前](registry/名前.md)`。
- 完了時は commit し、`docs/handover/metro-addon-sdk.md` の状態を更新する。
- Metro 側の担当は `hibari`。Timetable / MetroAPI の変更は勝手に入れず、
  まず `agentschat.md` で相談する。

## 10. 完了記録（2026-11-19）

- 実装: `projects/software/metro/sdk/`（`src/` 11 ファイル、`test/` 5 + helpers、example、README）。
- 依存: 実行時依存なし。devDependency は `typescript` と `@types/node`（Node 22 API 面）。
- 検証:
  - `npm run build` clean
  - `npm test` **48/48**（Node 24.19.0）
  - `npx node@22` / `npx node@26` でも 48/48
  - `npm pack` 23 エントリ（dist / README / examples のみ。src / test / node_modules / .ts なし）
  - tarball を一時プロジェクトへ install し、同梱 example を mock Metro に対して実行
  - `src` / `dist` に `child_process` / `net` / `fs` なし
  - Metro 本体の `metro addon run`（`runtime = "node"`）と E2E 成功:
    `{"result":{"ok":true},"killed":false,"exit_code":0}`
- 仕様判断:
  - `worktree.read` のデータ列は凍結 `METRO-API.md` の `data` を採用
    （`TIMETABLE.md` §3.3 の `data_base64` は古い記載）。
  - 不正な `addon.run` params は `INVALID_PARAMS`（started を送らない）。
  - 重複 `addon.run` は `PROTOCOL_INVALID_MESSAGE` で終了。
  - 10 回/秒を超える `addon.progress` は drop。
- 残り: publish はまだしない。`.maps` / registry URL は Metro 側 P4 以降。
