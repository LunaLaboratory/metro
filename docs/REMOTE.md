# metro remote 仕様（v1、v0.3 / D12）

- 状態: 実装済み・CLI 有効（2026-11-29）。`remote` / `fetch` / `push` / `pull` /
  `clone` / `serve` を利用できる。`v0.3-remote` spec は CI の必須 spec（29 checks）。
- 0.3.4 系で clone 時の index 初期化と、外部 push 後の `checkout --force` を修正した。
- 関連: `DECISIONS.md` D12 / `V0.2.5-SIGNING.md` / `merge`（D11）

---

## 1. 方針

- transport は **SSH**（認証は SSH 公開鍵）。テスト・ローカル用に `file://` を許す。
- **push は全 commit の署名が必須**。受信側は transport とは独立に署名・trust・revoke・policy を検証する。
- 通常 push は **fast-forward のみ**（force push は実装しない）。
- **ref 更新が push の commit point**。object の転送・検証が終わるまで ref を動かさない。
- pull は fetch と merge を分離し、既存 MergeEngine（D11）を再利用する。
- remote の trust 情報は clone で取り込まない。公開鍵は手動で `key trust` する。

## 2. URL と設定

```toml
# .metro/remotes.toml
[remotes.origin]
url = "ssh://user@host/abs/path/to/repo"
```

| URL | transport |
|---|---|
| `ssh://[user@]host[:port]/path` | `ssh <host> metro serve --stdio <path>` |
| `file:///abs/path` または `/abs/path` | ローカルで `<metro> serve --stdio <path>` を起動する |
| `file:///E:/path` / `file://localhost/path` / `E:\path` | ローカル（Windows のドライブ形式） |
| `ssh://host:port/path` | SSH（port を `-p` に渡す） |

- リモート側に `metro` が PATH にあること（`PATH` の設定は SSH 側の責任）。
- 認証・ホスト鍵検証は SSH に委譲する。metro は資格情報を保存しない。

CLI:

```text
metro remote add <name> <url>
metro remote list
metro fetch [<remote>] [<line>]     # default: origin central
metro push  [<remote>] [<line>]
metro pull  [<remote>] [<line>]
metro clone <url> <dir> [--line <name>]
metro serve --stdio <path>          # リモート側で実行される
```

## 3. フレーム

```text
frame  := u32_le length | u8 kind | payload
```

- 1 frame の上限は 256 MiB。0 長は不正。
- 文字列は `u32 length | bytes`（UTF-8）。ObjectId は 32 バイト。

| kind | 方向 | 内容 |
|---|---|---|
| 1 Hello | 両方 | `u16 version`（現在 1） |
| 2 Advertise | C→S | refs を要求 |
| 3 Fetch | C→S | `line` |
| 4 Refs | S→C | lines (`name`, `head`, `generation`) と tags |
| 5 Object | S→C | `id` + 正規の object エンコード |
| 6 Done | S→C | `line`, `head`, `generation`, `objects` |
| 7 Error | S→C | `code`, `message` |
| 8 Push | C→S | `line`, `new` |
| 9 PushObject | C→S | `id` + object エンコード |
| 10 PushDone | C→S | push の終端 |
| 11 Ok | S→C | `message` |

## 4. Fetch

1. Hello / Advertise で remote の line と head を取得。
2. `Fetch(line)` を送る。
3. server は line head から到達可能な object をすべて `Object` で送る（順序は不定）。
4. client は各 object の **id を再計算**して一致を確認し、未所持なら書き込む（既存はスキップ）。
5. `Done` の object 数と受信数を照合し、**remote-tracking ref**
   `.metro/refs/remotes/<remote>/<line>` を更新する。**line ref は動かさない**。

## 5. Push

1. client は Hello / Advertise で remote の現在 head を確認。
2. local head の到達可能 object を `PushObject` で送る（既存は受信側でスキップ）。
3. server はすべて受信した後、次を検証する:
   - `old` が zero でない場合、`old` が `new` の祖先である（fast-forward）。
   - `new` は commit。
   - `new` から `old` まで（`old` を除く）の全 commit が、既知の公開鍵で検証でき、
     trust 済み・失効していない（**未署名・未知鍵・失効は拒否**）。
   - policy が `strict` の場合は policy 違反も拒否。`warn` は許可（署名必須条件は別）。
   - 到達可能性: 転送された object だけで `new` の closure が完結している。
4. すべて成功したら `RefStore` の CAS で ref を更新（generation + 1）。失敗（競合）は拒否。
5. audit に `push` を記録。

- object 転送中に切断されても ref は動かない。未参照 object は残ってよい（次回 fetch/gc で扱う）。
- 非 fast-forward は常に拒否する。強制 push は未実装。

## 6. Pull

1. `fetch` と同じ手順で remote-tracking ref を更新する。
2. 取得した head の署名・trust・policy を検証する。
   - 未知の鍵は **拒否**（`key trust` を促す）。strict の policy 違反も拒否。
3. local head と remote head を `merge`（D11）で統合する。
   - remote が local の祖先なら fast-forward、local が祖先なら up-to-date、それ以外は 3-way。
   - conflict は merge と同じ扱い（markers、`merge --abort`）。
4. tracking ref と local ref を混同しない（fetch は tracking のみ、pull が local を進める）。

## 7. Clone

- `init` → `fetch(central)` → local ref を remote head に設定 → checkout → `remotes.toml` に origin を追加。
- **trust 情報は取り込まない**。署名付き commit は未知鍵として `fsck` が warning を出し、
  `pull` / `push` はそのままでは拒否される。`key trust` で明示的に信頼する。

## 8. 制約・未実装

- object は個別転送（pack 転送は未実装）。大規模 repo では遅い。
- 1 接続で扱うのは 1 line。複数 line / tag の同期は未実装。
- pull の署名検証は取得 head のみ（履歴全体は `verify --all`）。
- force push、remote gc、認証の独自実装は対象外。
- SSH のホスト鍵・agent 設定はユーザーの SSH 設定に従う。
