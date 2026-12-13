# nekomakura.space/metro 公式サイト構成（実装引継ぎ）

- 版: 1.14
- 状態: **起案（2026-11-22）**。package 配信は稼働中（2026-11-28）。addon の配信・公開運用は未決
- 目的: `https://nekomakura.space/metro` で配信するもの・URL・schema・検証規則を固定し、サイト実装担当が判断すべき事項を明示する
- 旧ホスト: `https://metro.nekomakura.space`（301 で新 URL へ）
- 関連: `docs/PACKAGE.md` §11.6、`docs/OFFICIAL-TRUST.md`、`docs/ADDON-V2.md`、`crates/metro-core/src/addon_index.rs`、`crates/metro-core/src/package_index.rs`

---

## 1. 結論（サマリ）

- `https://nekomakura.space/metro` は **公式 addon index と `.maps` archive の読み取り専用配信元**。
- クライアント側で **URL・JSON schema・checksum 形式・host 制約** は固定済み。サイト側はこの契約に合わせる。
- サイト側で未決なのは **配信基盤（Cloudflare Tunnel / Pages / R2 など）、TLS、公開手順、保持・失効運用**。
- `addon cache reflash --fetch` は `HttpFetcher` で HTTPS 取得する（timeout 30s、redirect なし、64 MiB 上限）。既定は cache-only。
- したがって本作業の成果物は「サイトの実体」と「index 生成・公開手順」であり、クライアントの URL 契約は変更しない。

### 1.1 実装担当の成果物

1. 配信基盤の決定（§7 D1）と、`https://nekomakura.space/metro` の TLS 終端。
2. §3 のディレクトリ構成で `/v1/addon/index`・`/v1/addon/<name>/index`・
   `*.maps` を配信する。
3. `.maps` から per-addon index / global index を生成するスクリプト。
   - BLAKE3（`blake3:` 前置）と `file` 名を機械的に入れる。
   - 既存版の上書きを拒否する。
4. 公開手順（§5）の文書化と、可能なら CI 化。
5. §4・§6.1 の配信チェック（ヘッダ、404、JSON、checksum、redirect なし）。
6. `verify/specs/v0.4-official-site.py`（任意。fetcher 実装後に有効化）。

### 1.2 受け入れ条件

- `curl https://nekomakura.space/metro/v1/addon/index` が schema 1 の JSON を返す。
- `curl .../v1/addon/<name>/index` の `checksum` が、配信中の
  `<name>_<tag>.maps` の BLAKE3（`blake3:` + 小文字 hex）と一致する。
- 存在しない addon / 版は 404。
- どの URL も別ホスト・別 port へ redirect しない。
- 同じ版の `.maps` が 2 種類の bytes で存在しない。

---

## 2. クライアントが固定している契約（変更不可）

実装: `crates/metro-core/src/addon_index.rs`。

### 2.1 base と URL

> **2026-11-22 改訂（2026-11-30 反映）:** addon archive の URL は §10.1 の
> name ディレクトリ形式（`/v1/addon/<name>/<name>_<tag>.maps`）が現行契約。
> 下表は現行の実装（`official_archive_url()`）に合わせて更新した。
> metro 本体の配布は §10.2、その index は §10.3。

```text
OFFICIAL_BASE = https://nekomakura.space/metro
OFFICIAL_HOST = nekomakura.space
OFFICIAL_PATH_PREFIX = /metro
```

| 用途 | URL | 生成関数 |
|---|---|---|
| global index | `https://nekomakura.space/metro/v1/addon/index` | `official_global_index_url()` |
| per-addon index | `https://nekomakura.space/metro/v1/addon/<name>/index` | `official_addon_index_url(name)` |
| 版付き archive | `https://nekomakura.space/metro/v1/addon/<name>/<name>_<tag>.maps` | `official_archive_url(name, version)` |
| latest archive | `https://nekomakura.space/metro/v1/addon/<name>/<name>_latest.maps` | `official_archive_url(name, "latest")` |

`<tag>` は semver から機械的に決まる（`version_tag`）。

```text
1.2.3          -> v1-2-3
1.2.3-rc.1     -> v1-2-3-rc-1
1.2.3+build.5  -> v1-2-3-build-5
```

- 版表記は **canonical semver** のみ（`1.2.3` は可、`v1.2.3` / `1.2` は不可）。
- `latest` は特別扱いで、`_latest.maps` という別名を指す。

### 2.2 global index（`/v1/addon/index`）

```json
{
  "schema": 1,
  "addons": {
    "demo": { "latest": "1.2.3" }
  }
}
```

- `schema` は **1 固定**。それ以外は `unsupported` として拒否。
- `addons` の key は addon 名（`metro-package` の `validate_name` と同じ規則）。
- `latest` は semver（canonical 形を推奨。global index では per-addon のような canonical 検査はしない）。
- 未知フィールドは拒否（`deny_unknown_fields`）。**余計なメタデータを足さない**。

### 2.3 per-addon index（`/v1/addon/<name>/index`）

```json
{
  "schema": 1,
  "addon": "demo",
  "latest": "1.2.3",
  "versions": {
    "1.2.3": {
      "file": "demo_v1-2-3.maps",
      "checksum": "blake3:<64 lowercase hex>",
      "api": 1,
      "min_metro": "0.3.0"
    }
  }
}
```

制約（`AddonIndex::validate`）:

- `schema == 1`
- `addon` は要求された name と一致（`plan_reflash_in` が照合）
- `latest` は canonical semver かつ `versions` に存在
- `versions` の key は canonical semver
- `file` は **パスなしの裸のファイル名**
  - `/` `\` `:` を含まない、`.` `..` でない、1〜255 バイト
- `checksum` は `blake3:` + **小文字 hex 64 文字**
- `api` は現在 **1 のみ許可**（後述の未決事項）
- `min_metro` は任意。指定するなら `VersionReq`（例: `>=0.3.0`）
- 未知フィールドは拒否

### 2.4 checksum

- 対象は **`.maps` ファイル全体のバイト列**（tar / gzip の外側、ファイルそのもの）。
- 形式は `blake3:<hex>`。大文字 hex は拒否される。
- index の `checksum` と取得 bytes が一致しなければ、署名検証より前に破棄する。

### 2.5 URL / host の制約

`parse_https_url` / `authorize_url` の規則:

- `https://` のみ。`http://` は拒否。
- port は **443 のみ**（明示 `:443` は可、それ以外は拒否）。
- userinfo（`user@host`）は拒否。
- host は英数字・`.`・`-` のみ。
- host / path 判定:
  - `nekomakura.space` の **`/metro` 配下** → **Official**（無承認で取得可）
  - `nekomakura.space` のそれ以外（他アプリ）→ Unknown（`--yes` 等の承認が必要）
  - `metro.nekomakura.space`（旧ホスト、301）→ **Official**（互換のため）
  - 既知 registry（npm / pypi / crates.io など）→ KnownRegistry
  - `github.com` / `ghcr.io` は **既知 registry に入れていない**（明示承認が必要）
  - それ以外 → Unknown（`--yes` 等の承認が必要）

サイト側の含意:

- **別ホストへ redirect しない**。`https://nekomakura.space/metro` 以外へ飛ばすと host 制約に触れる。
  `nekomakura.space` 内の別パスへ移す場合も、`/metro` 配下でなければ Official にならない。
- CDN を前段に置く場合も、**クライアントが見る URL のホスト名と path を変えない**。
- 独自ドメインの別名（`metro-cdn.example.com` 等）へ 302 で逃がす構成は不可。

### 2.6 device cache（クライアント側の保存先）

```text
<cache>/index.json                 # global index
<cache>/addons/<name>/index.json   # per-addon index
```

- Windows: `%LOCALAPPDATA%\metro\cache\official`
- Linux: `$XDG_CACHE_HOME/metro/official`（未設定なら `~/.cache/metro/official`）
- `addon cache reflash <name[@version|@latest]>` はこの cache を読む。
- サイトは cache の形式を気にしない（クライアントが index を保存する）。

---

## 3. サイト側のファイル配置（提案）

> **2026-11-22 改訂:** addon は name ごとのディレクトリへ移動し、metro 本体の
> `/v1/package/` を追加した。最新の配置は §10.2 を使う（本節は v1.0 の記録）。

配信基盤が静的ファイル配信なら、URL をそのままディレクトリに写像する。

```text
www/
└── v1/
    └── addon/
        ├── index                        # global index (JSON)
        ├── demo/
        │   └── index                    # per-addon index (JSON)
        ├── demo_v1-2-3.maps             # versioned archive
        ├── demo_v1-2-4.maps
        └── demo_latest.maps             # optional alias (実体コピー)
```

- 拡張子なしの `index` を JSON として配信する（`Content-Type: application/json`）。
- `index` を `index.html` にしない（URL が変わる）。
- ディレクトリ一覧を公開しない。
- `demo_latest.maps` は任意。置く場合は **redirect ではなく実体コピー**にする（2.5 の理由）。

---

## 4. 配信要件

### 4.1 必須

- `GET` と `HEAD` を返す。
- 存在しないパスは **404**（200 のエラーページを返さない）。
- JSON は **UTF-8 / BOM なし / LF**。
- `Content-Length` を正しく返す（checksum は全体一致なので、途中で切れた応答は失敗する）。
- TLS は有効な証明書。`https://nekomakura.space` で 443。

### 4.2 推奨ヘッダ

| パス | Cache-Control（案） | 理由 |
|---|---|---|
| `/v1/addon/<name>/<name>_<tag>.maps` | `public, max-age=31536000, immutable` | 版付きは不変。上書き禁止 |
| `/v1/addon/index` | `public, max-age=60` | 更新を早く反映 |
| `/v1/addon/<name>/index` | `public, max-age=60` | 同上 |
| `/v1/addon/<name>/<name>_latest.maps` | `public, max-age=60` | 実体コピーなので更新あり |

- `ETag` / `Last-Modified` は付けてよい。
- `Content-Type` は `.maps` を `application/octet-stream`、`index` を `application/json`。
- 圧縮（gzip / br）は **`.maps` には適用しない**（checksum は配信 bytes に対して計算される）。JSON へは可。

### 4.3 禁止

- 別ホスト・別 port への redirect。
- 認証（公開読み取りのみ。認証を要求しない）。
- ディレクトリリスティング。
- 版付き `.maps` の上書き（同じ `name_vX-Y-Z.maps` に別 bytes を置かない）。

---

## 5. 公開手順（publish pipeline）

前提: `.maps` は `metro addon build` で生成する。`.nmaps` は使わない。

1. **archive をビルド**する。
2. **BLAKE3 を計算**し、`blake3:<64 lowercase hex>` を作る。
   - `metro addon build --json` の `archive_digest` は **生の 64 hex**（`blake3:` なし）なので、
     index へ入れるときは `blake3:` を前置する。
   - もしくは `b3sum` で計算する。
3. **版付き archive をアップロード**する（`<name>_<tag>.maps`）。
   - 既存ファイルがある場合は **上書きせず失敗**させる（immutable の担保）。
4. **per-addon index を生成**する。
   - 既存の `versions` に新版を追加し、`latest` を更新する。
   - `file` は手順 3 のファイル名、`checksum` は手順 2 の値。
5. **global index を更新**する（`addons.<name>.latest` を新版へ）。
6. `_latest.maps` を運用する場合は、手順 3 と同じ bytes を実体コピーで置く。
7. 公開順序は **archive → per-addon index → global index**。
   - 逆順にすると、index が存在しない archive を指す瞬間ができる。
8. ロールバックは **index だけ戻す**（global → per-addon の順）。archive は消さない。

### 5.1 冪等性

- 同じ版を再公開するときは、checksum が一致すれば何もしない（no-op）。
- checksum が違うのに同じ版が存在する場合は **失敗**（版の使い回しを禁止）。

### 5.2 署名との関係

- index の checksum は完全性（転送ミス・改ざん検出）用。
- 配布元の信頼は `.maps` 内の署名と `OFFICIAL-TRUST.md` の official key / allowlist で担保する。
- サイトは秘密鍵を持たない。署名はリリース側で行う。

---

## 6. 検証

### 6.1 サイト側

- `curl -I` で 200 / `Content-Length` / `Content-Type` / `Cache-Control` を確認。
- `b3sum <file>` と index の `checksum` が一致すること。
- `python3 -m json.tool` で JSON が妥当であること（BOM なし）。
- 別ホストへの redirect がないこと（`curl -I` で `Location` を確認）。

### 6.2 クライアント側（fetcher 実装後）

- `AddonFetcher` の実装を差し替え、`plan_reflash_in` の結果 URL を取得する。
- 既存の `verify/specs/v0.3-official.py` はローカル archive の検証なので、サイト取得は別 spec にする。
- 追加 spec 案: `verify/specs/v0.4-official-site.py`
  - global index の parse と latest 解決
  - per-addon index の parse と file / checksum の整合
  - checksum 不一致の拒否
  - `http://` / port 443 以外 / userinfo / 別 host の拒否
  - 404 を「取得失敗」として扱う
- 既定の cache-only 経路は `DisabledFetcher`、`--fetch` は `HttpFetcher` を使う。

---

## 7. 決定が必要な事項

実装担当だけでは決めず、ユーザー確認が必要なもの。

| # | 事項 | 選択肢 | 影響 |
|---|---|---|---|
| D1 | 配信基盤 | Cloudflare Tunnel / Cloudflare Pages / R2 / 自前 nginx | TLS・Cache-Control・公開手順が変わる |
| D2 | `index` の `api` フィールドの意味 | 「index 形式の版」として 1 固定 / addon API 版を入れる | 現状 `api != 1` は拒否。api=2 addon を公式配信できるか要決定 |
| D3 | `_latest.maps` を置くか | 実体コピー / 置かない（index の latest だけ） | 置く場合の更新タイミングと cache |
| D4 | 版の保持期間 | 全版保持 / N 版 + latest / 削除あり | 古い `min_metro` 利用者への影響 |
| D5 | 公開の承認フロー | 手動アップロード / CI 自動 / 署名後に自動 | 誤公開・乗っ取りのリスク |
| D6 | 失効・削除の表現 | index から外す / `yanked` を足す（schema 変更になる） | schema 1 のままでは yanked を表現できない |

特に **D2** は実装上の矛盾になり得る。`AddonIndex::validate` は `entry.api != 1` を
`Unsupported` で拒否する一方、manifest には `api = 2`（capability）が存在する。
index の `api` が「archive の addon API」を意味するなら、api=2 の公式 addon を
配信できない。index 形式の版を意味するならフィールド名を変えるべき。
どちらかに決めるまで、公式配信は `api = 1` の addon に限定される。

---

## 8. 変更禁止リスト

サイト実装のために以下を変えない。

- `OFFICIAL_BASE` / `OFFICIAL_HOST`
- URL のパス（`/v1/addon/...`）
- index の `schema = 1` とフィールド名
- checksum の形式（`blake3:` + 小文字 64 hex）
- `version_tag` の規則
- https / 443 / userinfo 拒否 / host + `/metro` path の Official 判定
- `.maps` を唯一の package 形式とする方針（`.nmaps` を作らない）

schema を変える必要が出た場合は、`schema` を上げ、クライアント側の
`INDEX_SCHEMA` と互換性を別途決議する（本 doc の改版 + `DECISIONS.md` 追記）。

---

## 9. 現在のコード位置

| 対象 | 場所 |
|---|---|
| URL / schema / host 判定 | `crates/metro-core/src/addon_index.rs` |
| reflash の解決 | 同 `plan_reflash_in` |
| fetcher trait | 同 `AddonFetcher` / `DisabledFetcher` |
| cache 配置 | 同 `device_official_cache_dir` |
| パッケージ形式 | `docs/PACKAGE.md`、`crates/metro-package` |
| official key / allowlist | `docs/OFFICIAL-TRUST.md`、`crates/metro-core/src/official_keys.rs` |
| 検証 spec | `verify/specs/v0.3-official.py` |

---

## 10. 2026-11-22 の URL 改訂（v1.1）

addon の archive を name ごとのディレクトリへ移し、metro 本体の配布
（`/v1/package/`）を追加した。addon の index 契約は v1.0 のまま。

### 10.1 addon の URL（新）

| 用途 | URL |
|---|---|
| global index | `https://nekomakura.space/metro/v1/addon/index` |
| per-addon index | `https://nekomakura.space/metro/v1/addon/<name>/index` |
| 版付き archive | `https://nekomakura.space/metro/v1/addon/<name>/<name>_<tag>.maps` |
| latest archive | `https://nekomakura.space/metro/v1/addon/<name>/<name>_latest.maps` |

- 実装: `crates/metro-core/src/addon_index.rs` の `official_archive_url()`。
- `<tag>` の規則は v1.0 と同じ（`1.2.3` → `v1-2-3`）。
- per-addon index の `file` は **引き続き裸のファイル名**
  （`demo_v1-2-3.maps`）。ディレクトリ部分は name から決まるので index には入れない。

### 10.2 サイト配置（新）

> **2026-11-24 改訂:** `package/` 配下は §12 の単一 `.tar.gz` に変更。
> 以下の `v0-3-0.exe` / `v0-3-0` は v1.1 時点の記録。

```text
www/
└── v1/
    ├── addon/
    │   ├── index                       # global index
    │   └── demo/
    │       ├── index                   # per-addon index
    │       ├── demo_v1-2-3.maps
    │       ├── demo_v1-2-4.maps
    │       └── demo_latest.maps        # optional (実体コピー)
    └── package/
        ├── index                       # metro binary index
        ├── v0-3-0.exe                  # Windows x86_64
        ├── v0-3-0                      # Unix (Linux x86_64)
        ├── v0-3-1.exe
        └── v0-3-1
```

### 10.3 `/v1/package/index`（metro 本体）

> **2026-11-24 改訂:** 配布物は §12 の単一 `.tar.gz`。`windows` / `unix` の
> 分割は廃止し、`versions.<ver>` は `file` + `checksum` だけになる（§12.3）。

> **2026-11-23 追記:** 空 index では `latest` を `null` にする（§11）。
> 1 版でも存在する場合は文字列で、`versions` に含まれる必要がある。

metro 本体の index / latest はこの 1 枚だけ。addon の index は含めない。

```json
{
  "schema": 1,
  "latest": "0.3.0",
  "versions": {
    "0.3.0": {
      "windows": {
        "file": "v0-3-0.exe",
        "checksum": "blake3:<64 lowercase hex>"
      },
      "unix": {
        "file": "v0-3-0",
        "checksum": "blake3:<64 lowercase hex>"
      }
    }
  }
}
```

制約（`PackageIndex::validate`）:

- `schema == 1`、未知フィールド拒否
- `latest` は canonical semver かつ `versions` に存在
- `versions` の key は canonical semver
- `<tag>` は `version_tag` から導出（`0.3.0` → `v0-3-0`）
- `windows.file` は **`<tag>.exe`**、`unix.file` は **`<tag>`** と完全一致
- `checksum` は `blake3:` + 小文字 hex 64 文字（アーティファクト全体）
- `latest` 用の別名ファイルは作らない（latest は index で解決する）

実装: `crates/metro-core/src/package_index.rs`
（`official_package_index_url()` / `official_package_archive_url()` / `PackageIndex`。
v1.3 で `official_package_artifact_url` は `official_package_archive_url` に統合）。

### 10.4 metro 本体の公開順序

1. `metro` をビルドし、Windows / Unix の 2 アーティファクトを作る。
2. それぞれの BLAKE3 を計算し、`blake3:` を前置する。
3. `v<tag>.exe` / `v<tag>` をアップロードする（同じ tag の上書き禁止）。
4. `/v1/package/index` の `versions` に追加し、`latest` を更新する。
5. 公開順序は **アーティファクト → index**（index が先だと 404 を指す瞬間ができる）。

ロールバックは index の `latest` を戻すだけ（アーティファクトは消さない）。

### 10.5 配信ヘッダ（metro 本体）

> **2026-11-24 改訂:** 現行は §12.5（`.tar.gz` を `application/gzip`）を使う。

| パス | Cache-Control（案） | Content-Type |
|---|---|---|
| `/v1/package/<tag>.exe` | `public, max-age=31536000, immutable` | `application/octet-stream` |
| `/v1/package/<tag>` | `public, max-age=31536000, immutable` | `application/octet-stream` |
| `/v1/package/index` | `public, max-age=60` | `application/json` |

- `.exe` / Unix バイナリに gzip / br を適用しない（checksum は配信 bytes 対象）。
- redirect を返さない（§2.5 と同じ）。

### 10.6 受け入れ条件（追加分）

- `/v1/addon/demo/demo_v1-2-3.maps` が取得でき、index の checksum と一致する。
- 旧 URL `/v1/addon/demo_v1-2-3.maps` は 404（互換 alias を置かない）。
- `/v1/package/index` の `latest` が存在する版を指す。
- `/v1/package/v0-3-0.tar.gz` が取得でき、checksum と一致する。
- 旧 `/v1/package/v0-3-0.exe` と `/v1/package/v0-3-0` は 404。
- index の `file` と実際のファイル名が一致する。

## 11. 空の package index（v1.2 / 2026-11-23）

最初のリリース前でも `/v1/package/index` は 200 で返してよい。その場合は
`latest` を `null`、`versions` を空にする。

```json
{"schema":1,"latest":null,"versions":{}}
```

| `versions` | `latest` | 判定 |
|---|---|---|
| 空 | `null`（または省略） | 有効（空 index） |
| 空 | 文字列 | **invalid** |
| 非空 | `null` | **invalid** |
| 非空 | `versions` にある canonical semver | 有効 |
| 非空 | `versions` にない版 / 非 canonical | **invalid** |

クライアント側（`PackageIndex`）:

- `latest` は `Option<String>`
- `latest_version() -> Option<&str>`
- `latest_archive_url() -> Result<Option<String>, _>` は空 index で `None`
  （v1.3 で platform 引数を廃止し、単一 `.tar.gz` を返す）

サイト側:

- 公開前は空 index を返す（404 にしない）。
- 最初の 1 版を公開した時点で `latest` を文字列にし、以後は「非空 + 文字列」を守る。
- ロールバックで全版を消す場合だけ空 index に戻す。

## 12. 単一 tar.gz への移行（v1.3 / 2026-11-24）

metro 本体は **1 版 = 1 つの `.tar.gz`** で配布する。Windows と Linux の
バイナリを同じアーカイブに同梱する。

### 12.1 URL

```text
https://nekomakura.space/metro/v1/package/index
https://nekomakura.space/metro/v1/package/<tag>.tar.gz
```

例: `https://nekomakura.space/metro/v1/package/v0-3-0.tar.gz`

- `<tag>` は addon と同じ `version_tag`（`0.3.0` → `v0-3-0`）。
- `latest` 用の別名ファイルは作らない（index の `latest` で解決）。
- 旧 `/<tag>.exe` と `/<tag>` は **提供しない**（404）。

### 12.2 アーカイブの中身

```text
windows-x86_64/metro.exe
linux-x86_64/metro
```

- 上記 2 エントリが契約。`LICENSE` / `README.md` などを追加してもよい。
- `linux-x86_64/metro` は **実行ビット（0755）** を付ける。tar はモードを保持する。
- トップレベルに版ディレクトリは置かない（展開先は利用者が決める）。

### 12.3 `/v1/package/index` schema（v1.3）

```json
{
  "schema": 1,
  "latest": "0.3.0",
  "versions": {
    "0.3.0": {
      "file": "v0-3-0.tar.gz",
      "checksum": "blake3:<64 lowercase hex>"
    }
  }
}
```

- `schema == 1`、未知フィールド拒否。
- `latest` は空 index では `null`（§11）、非空では canonical semver かつ
  `versions` に存在。
- `versions` の key は canonical semver。
- `file` は **`<tag>.tar.gz` と完全一致**（裸のファイル名）。
- `checksum` は **`.tar.gz` 全体**（展開後のバイナリではない）の
  `blake3:` + 小文字 hex 64 文字。

`schema` は 1 のまま。旧 2 アーティファクト形式（`windows` / `unix`）は
実データを公開していないため、単一アーカイブ形式を schema 1 として確定する。

クライアント API（`crates/metro-core/src/package_index.rs`）:

- `official_package_archive_url(version)` → `<base>/<tag>.tar.gz`
- `PackagePlatform::archive_entry()` → アーカイブ内のパス
  （`windows-x86_64/metro.exe` / `linux-x86_64/metro` / `linux-aarch64/metro`）
- `PackageIndex::latest_archive_url()` → 空 index で `None`

### 12.4 公開手順

```sh
# 1. 2 つのバイナリを配置
mkdir -p stage/windows-x86_64 stage/linux-x86_64
cp metro.exe stage/windows-x86_64/metro.exe
cp metro     stage/linux-x86_64/metro
chmod 755    stage/linux-x86_64/metro

# 2. 単一アーカイブ化（再現性のためメタデータを固定する例）
tar --sort=name --mtime='UTC 2026-01-01' --owner=0 --group=0 --numeric-owner     -czf v0-3-0.tar.gz -C stage windows-x86_64 linux-x86_64

# 3. checksum
b3sum v0-3-0.tar.gz
```

1. アーカイブをアップロードする（同名の上書き禁止）。
2. `/v1/package/index` の `versions` に `file` と `checksum` を追加し、
   `latest` を更新する。
3. 公開順序は **アーカイブ → index**。
4. ロールバックは index の `latest` を戻す（アーカイブは消さない）。

### 12.5 配信ヘッダ

| パス | Cache-Control | Content-Type |
|---|---|---|
| `/v1/package/<tag>.tar.gz` | `public, max-age=31536000, immutable` | `application/gzip` |
| `/v1/package/index` | `public, max-age=60` | `application/json` |

- **`Content-Encoding` を付けない**。`.tar.gz` を gzip 転送すると checksum が
  配信 bytes と一致しなくなる（CDN の自動圧縮も無効にする）。
- `Content-Length` を正しく返す。redirect を返さない。

### 12.6 ランディングページ

- Download は **1 つ**にする。`/v1/package/index` の `latest` から
  `<tag>.tar.gz` を引いてダウンロードさせる。
- 現在の「Windows `.exe` / Linux `.tar.gz`」の 2 択メニューは廃止する。
- 案内文の例:
  - Windows: 展開して `windows-x86_64\metro.exe`
  - Linux: 展開して `linux-x86_64/metro`（実行ビット付き）

### 12.7 受け入れ条件（追加分）

- `tar -tzf v0-3-0.tar.gz` に `windows-x86_64/metro.exe` と
  `linux-x86_64/metro` が含まれる。
- `tar -tvzf` で `linux-x86_64/metro` のモードが `-rwxr-xr-x`。
- `/v1/package/index` の `file` が実ファイル名と一致し、`checksum` が
  `.tar.gz` の BLAKE3 と一致する。
- 旧 `/<tag>.exe` と `/<tag>` は 404。

## 13. ARM64 配布の追加（v1.4 / 2026-11-28）

0.3.1 から、単一 `.tar.gz` に `linux-aarch64/metro` を含める。§12.5 の
2 エントリ契約を、次の 3 エントリに置き換える。

```text
v0-3-1.tar.gz
├── windows-x86_64/metro.exe
├── linux-x86_64/metro      # 0755
└── linux-aarch64/metro     # 0755
```

- `linux-aarch64/metro` は RPi4（Ubuntu 26.04.1 / rustc 1.80）の
  ネイティブビルド。
- x86_64 利用者への影響はない。未知の追加エントリは無視できる。
- クライアントの `PackagePlatform` に `LinuxAarch64` を追加した
  （`archive_entry = "linux-aarch64/metro"`）。ただし現在の fetcher は無効。
- 受け入れ条件:
  - `tar -tzf v0-3-1.tar.gz` に 3 エントリが含まれる。
  - `linux-x86_64/metro` と `linux-aarch64/metro` のモードが `-rwxr-xr-x`。
  - `linux-aarch64/metro --version` が `metro 0.3.1`。
  - index の `checksum` が `.tar.gz` 全体の BLAKE3 と一致する。

## 変更履歴

- 2026-11-22: v1.0 初版。クライアント側の固定契約、サイト配置案、公開手順、未決事項を整理。
- 2026-11-22: v1.1 §10 に addon URL の name ディレクトリ化、`/v1/package/` の
  metro 本体配布、`/v1/package/index` schema と公開順序を追記。
- 2026-11-23: v1.2 §11 に空の package index（`latest: null`）の規則を追記。
- 2026-11-24: v1.3 §12 に単一 `.tar.gz` 配布（windows-x86_64 / linux-x86_64 同梱）と
  index schema の変更を追記。
- 2026-11-28: v1.4 §13 に `linux-aarch64` の同梱と受け入れ条件を追記。

## 14. 0.3.2 の ARM64（2026-11-28）

0.3.2 の `linux-aarch64/metro` は Zig 0.17.1 の cross-build。
2026-11-28 に RPi4（kernel `7.0.0-1024-raspi`）で smoke し、
`metro 0.3.2`、init / add / commit / status / fsck、`recover --list`、
`fsck --prune-corrupt --dry-run` が成功した。配布レイアウトは §13 の 3 エントリ。

## 15. 配信開始（v1.5 / 2026-11-28）

公式サイトは `https://nekomakura.space/metro` で稼働している。旧ホスト
`https://metro.nekomakura.space/` は 301 で新 URL へ転送する。

- `/metro/v1/package/index`: `latest` 0.3.2、`file` `v0-3-2.tar.gz`、
  `checksum` `blake3:133f2b15a14386fb1441abf69f3649c2bd6c685f66d9b20f02a8eaaf0ff1c6d4`。
- `/metro/v1/package/v0-3-2.tar.gz`: 6,568,637 bytes、3 エントリ
  （`windows-x86_64/metro.exe` / `linux-x86_64/metro` 0755 /
  `linux-aarch64/metro` 0755）。
- サイトの tar は `apps/metro/scripts/publish-package.mjs` が生成するため、
  metro リポジトリのローカル tar とは mtime が異なり checksum も異なる。
- `publish-package.mjs` に `--aarch64` を追加し、0.3.2 から 3 エントリで公開。
- クライアント定数（`PACKAGE_BASE` / `ADDON_BASE`）はまだ旧ホストを指す。
  301 で追従する。次リリースで新 URL に更新する（v1.6 で更新済み）。
- 2026-11-28: v1.5 §15 に配信開始と 0.3.2 の公開情報を追記。

## 16. クライアント URL の新ホスト化（v1.6 / 2026-11-28）

0.3.3 でクライアントの公式 URL を新ホストへ切り替えた。

```text
OFFICIAL_BASE        = https://nekomakura.space/metro
OFFICIAL_HOST        = nekomakura.space
OFFICIAL_PATH_PREFIX = /metro
PACKAGE_BASE         = https://nekomakura.space/metro/v1/package
```

- Official 信頼は `nekomakura.space` の `/metro` 配下だけに限定した。
  同じホストの他アプリ（`/terra` など）は Unknown として承認を要求する。
- `metro.nekomakura.space` は旧ホストとして Official のまま残す。
  301 で新 URL へ転送されるが、既存 cache の index / archive URL を壊さない。
- `..` / `.` の path segment を含む URL は Official にしない。
- URL テストは `addon_index.rs` / `package_index.rs` を新 URL に更新した。
- 公開（2026-11-28）: index `latest` 0.3.3、`v0-3-3.tar.gz` 6,572,430 bytes、
  `blake3:9094fe89367a80ed5cd0e7eb4995bf27e9035477178a28af38c2e6c0c89e574b`。
  0.3.2 も `versions` に残る。
- RPi4（kernel `7.0.0-1024-raspi`）で公開 tar の `linux-aarch64/metro` を smoke し、
  `metro 0.3.3`、init / add / commit / status / fsck、`recover --list`、
  `fsck --prune-corrupt --dry-run` 成功。
- 2026-11-28: v1.6 §16 にクライアント URL の新ホスト化、path 限定の Official 信頼、
  0.3.3 の公開と RPi4 smoke を追記。

## 17. 0.3.4 の公開（v1.7 / 2026-11-29）

0.3.4 を公開した。クライアント定数は 0.3.3 から変更していない
（`OFFICIAL_BASE` = `https://nekomakura.space/metro`）。

- `/metro/v1/package/index`: `latest` 0.3.4、`file` `v0-3-4.tar.gz`、
  `checksum` `blake3:e370d8276d86b890530a06d9e9d7b6d0772d940cec5b3745289f772f1317c56d`。
- `/metro/v1/package/v0-3-4.tar.gz`: 6,669,084 bytes、3 エントリ
  （`windows-x86_64/metro.exe` / `linux-x86_64/metro` 0755 /
  `linux-aarch64/metro` 0755）。0.3.2 / 0.3.3 も `versions` に残る。
- index の checksum とダウンロードした tar の BLAKE3 が一致することを確認した。
- 0.3.4 は ignore / symlink skip / Windows case-only rename / remote CLI /
  branchline 相対パス化を含む。
- RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar の
  `linux-aarch64/metro` を smoke し、`metro 0.3.4`、ignore の skip を含む
  init / add / commit / status / fsck、`recover --list`、
  `fsck --prune-corrupt --dry-run` 成功。SHA256 も一致。
- 2026-11-29: v1.7 §17 に 0.3.4 の公開情報を追記。

## 18. 0.3.5 の公開（v1.8 / 2026-11-29）

0.3.5 を公開した。クライアント定数は変更していない。

- `/metro/v1/package/index`: `latest` 0.3.5、`file` `v0-3-5.tar.gz`、
  `checksum` `blake3:409ec7ff4668220104aa8896a3e0773897e530386ea51785eb227ffc33cec009`。
- `/metro/v1/package/v0-3-5.tar.gz`: 6,673,288 bytes、3 エントリ。
  0.3.2〜0.3.4 も `versions` に残る。
- x86_64 / aarch64 とも glibc 2.17 を下限にした。
- 0.3.5 は recover の ref 破損 / 時刻、line 名表示、fsck の到達可能 corrupt object、
  glibc 2.17 を含む。
- RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar の aarch64 を smoke し、
  `metro 0.3.5`、ignore skip、init/add/commit/status/fsck、`recover --list`、
  `--line feat` の表示、`fsck --prune-corrupt --dry-run` 成功。SHA256 一致。
- 2026-11-29: v1.8 §18 に 0.3.5 の公開情報を追記。

## 19. 0.3.6 の公開（v1.9 / 2026-11-29）

0.3.6 を公開した。クライアント定数は変更していない。

- `/metro/v1/package/index`: `latest` 0.3.6、`file` `v0-3-6.tar.gz`、
  `checksum` `blake3:a7ecf25702c9faaafd5b800543fb5c113817b97a1232282107c088182eae7d12`。
- `/metro/v1/package/v0-3-6.tar.gz`: 9,573,643 bytes、3 エントリ。
  0.3.2〜0.3.5 も `versions` に残る。
- official project key `59ccea9c60e3811d` を builtin に投入。
- `addon cache reflash --fetch` は `HttpFetcher`（HTTPS、timeout 30s、redirect なし、
  64 MiB 上限）を使う。site の addon index はまだ空で、未公開 addon は 404。
- RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar の aarch64 を smoke。
  `metro 0.3.6`、official key、HTTPS fetch 404、ignore、recover 時刻、line 表示、
  init/add/commit/status/fsck、prune dry-run 成功。SHA256 一致。
- 2026-11-29: v1.9 §19 に 0.3.6 の公開情報を追記。

## 20. 0.3.7 の公開（v1.10 / 2026-11-29）

0.3.7 を公開した。クライアント定数は変更していない。

- `/metro/v1/package/index`: `latest` 0.3.7、`file` `v0-3-7.tar.gz`、
  `checksum` `blake3:6aa84e8c37dd49190ca9fcd018aded9a29bd899c06702d0853932190fb78a5d3`。
- `/metro/v1/package/v0-3-7.tar.gz`: 9,593,099 bytes、3 エントリ。
  0.3.2〜0.3.6 も `versions` に残る。
- 0.3.7 は pack v2 delta（`gc --pack --delta`、zstd dictionary、chain 1）と
  `FORMAT-FREEZE.md` candidate を含む。既定の `gc --pack` は v1。
- RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar の aarch64 を smoke。
  `metro 0.3.7`、delta pack が version 2 / 33,495 bytes、prune 後 fsck 0、
  delta から再読成功。SHA256 一致。
- 2026-11-29: v1.10 §20 に 0.3.7 の公開情報を追記。

## 21. 0.3.8 の公開（v1.11 / 2026-11-29）

0.3.8 を公開した。クライアント定数は変更していない。

- `/metro/v1/package/index`: `latest` 0.3.8、`file` `v0-3-8.tar.gz`、
  `checksum` `blake3:6dda46ef8016e825032c06004a0214318ec3260ee161d233c3bfe5debdb1dfe4`。
- `/metro/v1/package/v0-3-8.tar.gz`: 9,587,864 bytes、3 エントリ。
  0.3.2〜0.3.7 も `versions` に残る。
- 0.3.8 は `index rebase` の mount 対応（head 変更 / 新 mount 配下の staged entry 拒否）。
- RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar の aarch64 を smoke。
  `metro 0.3.8`、init/add/commit/fsck、`index rebase`（up to date）成功。SHA256 一致。
- 2026-11-29: v1.11 §21 に 0.3.8 の公開情報を追記。

## 22. 1.0.0 の公開（v1.12 / 2026-11-30）

1.0.0 を公開した。クライアント定数は変更していない。

- `/metro/v1/package/index`: `latest` 1.0.0、`file` `v1-0-0.tar.gz`、
  `checksum` `blake3:d4222ff6f2611921192ed5eea7c610d6e89997e4804dad4908d559bd6d77dd76`。
- `/metro/v1/package/v1-0-0.tar.gz`: 9,623,580 bytes、3 エントリ。
  0.3.2〜0.3.8 も `versions` に残る。
- 1.0.0 は format freeze 宣言（`FORMAT-FREEZE.md`）。delta path hint、
  `gc --compact` の v2 保持、`index rebase` mount を含む。
- RPi4（<rpi-host> / kernel `7.0.0-1024-raspi`）で公開 tar の aarch64 を smoke。
  `metro 1.0.0`、delta pack v2 33,497 bytes、prune 後 fsck 0、SHA256 一致。

## 23. 1.0.1 の公開（v1.13 / 2026-11-30）

1.0.1 を公開した。format は 1.0.0 と同じ。

- `/metro/v1/package/index`: `latest` 1.0.1、`checksum`
  `blake3:246f1740e52d4f8c0d2ec7a375dba3756ba5c37c51fa982d243d4758b4342a8f`。
- `/metro/v1/package/v1-0-1.tar.gz`: 9,643,562 bytes、3 エントリ。
- 内容: merge 競合 commit の拒否、tag の revision 解決、`gc --compact` の hash 検証、
  clone identity、recover の line 検証。
- RPi4（<rpi-host>）で公開 tar の aarch64 を smoke。`metro 1.0.1`、`show v1`、
  競合 commit 拒否、delta pack v2 34,678 bytes、prune / compact、fsck 0。SHA256 一致。

## 24. 1.2.0 の公開（v1.14 / 2026-12-14）

1.2.0 を GitHub tag `releases/metro/v1.2.0` で公開した。
公式サイトへの掲載は公開基盤（terra）がこの環境に無いため保留中。

- 成果物: `release/v1.2.0/v1-2-0.tar.gz`（10,209,127 bytes、
  BLAKE3 `9b337481c70a5f3b8f4f81b21e691ab5f54dd7ded00b13b356913a24db8afb93`）。
- サイト index は `latest` 1.0.1 のまま。復旧後に
  `publish-package.mjs --version 1.2.0` で掲載する。
