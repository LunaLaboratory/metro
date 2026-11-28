# nekomakura.space/metro 実装指示書

- 版: 1.1
- 日付: 2026-11-24（v1.1: 2026-11-28 に新ホストへ更新）
- 対象: サイト実装担当
- 前提: クライアント側（`metro-core`）は実装済み。サイトをこの契約に合わせる
- 関連: `docs/OFFICIAL-SITE.md`（契約の詳細と経緯）、`docs/PACKAGE.md` §11.6、
  `crates/metro-core/src/addon_index.rs`、`crates/metro-core/src/package_index.rs`

---

## 0. 完了条件（DoD）

1. addon archive が `/v1/addon/<name>/<name>_<tag>.maps` で配信される。
2. metro 本体が `/v1/package/<tag>.tar.gz` の**単一アーカイブ**で配信される。
3. `/v1/addon/index`・`/v1/addon/<name>/index`・`/v1/package/index` が
   下記 schema に一致する。
4. 旧 URL（`/v1/addon/<name>_<tag>.maps`、`/v1/package/<tag>.exe`、
   `/v1/package/<tag>`）は 404。
5. HTTPS 強制・HSTS・HTML のキャッシュ設定が入っている。
6. §8 の受け入れテストがすべて通る。

---

## 1. 現状（2026-11-23 実測）

| 項目 | 状態 |
|---|---|
| `/` | 200、Next.js の landing page |
| `/v1/addon/index` | 200 `{"schema":1,"addons":{}}`（有効） |
| `/v1/package/index` | 200 `{"schema":1,"latest":null,"versions":{}}`（**有効**。空 index） |
| 未公開 addon / package | 404（想定どおり） |
| `/v1/*` の 404 | 空 body |
| `HEAD` | 200 |
| `POST` / `PUT` / `OPTIONS` | 405 |
| `Content-Type`（JSON） | `application/json; charset=utf-8` |
| `Cache-Control`（index） | `public, max-age=60` |
| 配信 | Cloudflare（`Server: cloudflare`、h3 告知あり） |
| `http://` | **200 のまま**（https へ redirect なし） |
| HSTS | **なし** |
| `/` の HTML | `Cache-Control: s-maxage=31536000`（1年） |
| landing の Download | `.exe` / `.tar.gz` の2択メニュー（アンカーのみ） |

未対応は §7 の移行手順で直す。

---

## 2. 最終的な URL

### 2.1 addon

```text
https://nekomakura.space/metro/v1/addon/index
https://nekomakura.space/metro/v1/addon/<name>/index
https://nekomakura.space/metro/v1/addon/<name>/<name>_<tag>.maps
https://nekomakura.space/metro/v1/addon/<name>/<name>_latest.maps   # 任意
```

### 2.2 metro 本体

```text
https://nekomakura.space/metro/v1/package/index
https://nekomakura.space/metro/v1/package/<tag>.tar.gz
```

`<tag>` は `version_tag`（`0.3.0` → `v0-3-0`、`1.2.3-rc.1` → `v1-2-3-rc-1`）。

---

## 3. ファイル配置

```text
www/
└── v1/
    ├── addon/
    │   ├── index                       # global index
    │   └── demo/
    │       ├── index                   # per-addon index
    │       ├── demo_v1-2-3.maps
    │       └── demo_latest.maps        # 任意（実体コピー）
    └── package/
        ├── index                       # metro binary index
        └── v0-3-0.tar.gz               # windows + linux 同梱
```

- 拡張子なしの `index` を JSON として配信する（`index.html` にしない）。
- ディレクトリ一覧を公開しない。
- サイト画像（icon / layer / train）は現在 `/v1/` にある。動作はするが、
  可能なら `/assets/` に移し、`/v1/` を配布 API 専用にする。

---

## 4. index schema

### 4.1 global addon index（`/v1/addon/index`）

```json
{
  "schema": 1,
  "addons": {
    "demo": { "latest": "1.2.3" }
  }
}
```

- `schema == 1`、未知フィールド禁止。
- key は addon 名（manifest と同じ規則）。
- `latest` は semver。

### 4.2 per-addon index（`/v1/addon/<name>/index`）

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
      "min_metro": ">=0.3.0"
    }
  }
}
```

制約:

- `schema == 1`、`addon` はディレクトリ名と一致。
- `latest` は canonical semver かつ `versions` に存在。
- `versions` の key は canonical semver。
- `file` は **`<name>_<tag>.maps` と完全一致**（裸のファイル名）。
- `checksum` は `.maps` 全体の `blake3:` + 小文字 hex 64 文字。
- `api` は現在 **1 のみ**（§9 の未決事項を参照）。
- `min_metro` は任意。`VersionReq`（例 `>=0.3.0`）。
- `latest` 用の別名 `<name>_latest.maps` は任意。置く場合は実体コピー。

### 4.3 package index（`/v1/package/index`）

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

- `schema == 1`、未知フィールド禁止。
- `latest` は空 index では `null`、非空では canonical semver かつ `versions` に存在。
- `file` は **`<tag>.tar.gz` と完全一致**。
- `checksum` は **`.tar.gz` 全体**の BLAKE3（展開後のバイナリではない）。

空 index（公開前）:

```json
{"schema":1,"latest":null,"versions":{}}
```

---

## 5. アーカイブの中身

### 5.1 addon（`.maps`）

`metro addon build` の出力をそのまま配信する。`.nmaps` は使わない。
ファイル名は `<name>_<tag>.maps` に固定。

### 5.2 metro（`.tar.gz`）

```text
windows-x86_64/metro.exe
linux-x86_64/metro        # 0755
```

- 上記 2 エントリが契約。`LICENSE` / `README.md` の追加は可。
- `linux-x86_64/metro` は **実行ビット 0755** を付ける。

作成例:

```sh
mkdir -p stage/windows-x86_64 stage/linux-x86_64
cp metro.exe stage/windows-x86_64/metro.exe
cp metro     stage/linux-x86_64/metro
chmod 755    stage/linux-x86_64/metro

tar --sort=name --mtime='UTC 2026-01-01' --owner=0 --group=0 --numeric-owner \
    -czf v0-3-0.tar.gz -C stage windows-x86_64 linux-x86_64

b3sum v0-3-0.tar.gz   # -> blake3:<hex> を index に入れる
```

---

## 6. サーバ要件

### 6.1 必須

- `GET` / `HEAD` を返す。存在しないパスは **404**。
- JSON は UTF-8 / BOM なし / LF。
- `Content-Length` を正しく返す。
- ディレクトリ一覧を返さない。
- **別ホスト・別 port へ redirect しない**（クライアントは
  `https://nekomakura.space` の 443、`/metro` 配下以外を Official として扱わない）。
- `Content-Type`:
  - index: `application/json; charset=utf-8`
  - `.maps`: `application/octet-stream`
  - `.tar.gz`: `application/gzip`
- `.maps` / `.tar.gz` に **`Content-Encoding` を付けない**
  （checksum が配信 bytes と一致しなくなる。CDN の自動圧縮も無効化する）。

### 6.2 キャッシュ

| パス | Cache-Control |
|---|---|
| `/v1/addon/<name>/<ver>.maps` | `public, max-age=31536000, immutable` |
| `/v1/addon/<name>/<name>_latest.maps` | `public, max-age=60` |
| `/v1/addon/index` | `public, max-age=60` |
| `/v1/addon/<name>/index` | `public, max-age=60` |
| `/v1/package/<tag>.tar.gz` | `public, max-age=31536000, immutable` |
| `/v1/package/index` | `public, max-age=60` |
| `/`（HTML） | `public, max-age=0, s-maxage=60` 程度（現状の 1 年は不可） |

### 6.3 セキュリティ

- Cloudflare の **Always Use HTTPS** を有効化（現在 `http://` が 200）。
- `Strict-Transport-Security: max-age=31536000; includeSubDomains` を付与。
- サイトは公開読み取りのみ。認証を要求しない。
- 版付きアーティファクトは上書き禁止。

---

## 7. 移行手順（現状 → 最終）

1. **今すぐ直す**
   - Always Use HTTPS を有効化。
   - HSTS を追加。
   - `/` の `s-maxage` を 60 秒程度に下げる。
2. **index は現状のままで有効**
   - `/v1/addon/index` = `{"schema":1,"addons":{}}`。
   - `/v1/package/index` = `{"schema":1,"latest":null,"versions":{}}`。
3. **addon の最初の公開時**
   - `demo_v1-2-3.maps` を `/v1/addon/demo/` にアップロード。
   - `/v1/addon/demo/index` を作成（§4.2）。
   - `/v1/addon/index` の `addons.demo.latest` を更新。
   - 旧 URL `/v1/addon/demo_v1-2-3.maps` は作らない。
4. **metro の最初の公開時**
   - `v0-3-0.tar.gz` を `/v1/package/` にアップロード。
   - `/v1/package/index` の `versions` と `latest` を更新（§4.3）。
   - `v0-3-0.exe` / `v0-3-0` は作らない。
5. **landing page**
   - Download を 1 つにし、`/v1/package/index` の `latest` から
     `<tag>.tar.gz` を引く。
   - `.exe` / `.tar.gz` の2択メニューを廃止。
   - 案内: Windows は `windows-x86_64\metro.exe`、Linux は
     `linux-x86_64/metro`。
6. **公開順序**（常に）
   - アーティファクト → per-addon index → global index
   - アーティファクト → package index
   - ロールバックは index だけ戻す（アーティファクトは消さない）。

---

## 8. 受け入れテスト

```sh
BASE=https://nekomakura.space/metro

# index が JSON で返る
curl -sS -D - "$BASE/v1/addon/index" -o /tmp/addon.json
curl -sS -D - "$BASE/v1/package/index" -o /tmp/pkg.json

# 空 index の形
grep -q '"schema":1' /tmp/addon.json
grep -q '"schema":1' /tmp/pkg.json

# 未公開は 404（空 body）
curl -sS -o /dev/null -w '%{http_code}\n' "$BASE/v1/addon/nope/index"          # 404
curl -sS -o /dev/null -w '%{http_code}\n' "$BASE/v1/addon/nope/nope_v1-0-0.maps" # 404

# 旧 URL は 404
curl -sS -o /dev/null -w '%{http_code}\n' "$BASE/v1/addon/demo_v1-2-3.maps"    # 404
curl -sS -o /dev/null -w '%{http_code}\n' "$BASE/v1/package/v0-3-0.exe"        # 404
curl -sS -o /dev/null -w '%{http_code}\n' "$BASE/v1/package/v0-3-0"            # 404

# 公開後（<name>/<tag> を置換）
# - index の file / checksum と実ファイルが一致する
# - tar -tzf に windows-x86_64/metro.exe と linux-x86_64/metro
# - tar -tvzf で linux-x86_64/metro が -rwxr-xr-x
b3sum v0-3-0.tar.gz
tar -tvzf v0-3-0.tar.gz

# redirect がない
curl -sS -I "$BASE/v1/package/index" | grep -i '^location:' && echo NG
```

---

## 9. 未決事項

- **`api` フィールド**: `AddonIndex::validate` は `api != 1` を拒否する。
  一方、manifest には `api = 2`（capability）がある。index の `api` が
  「addon API 版」を意味するなら、api=2 の公式 addon を配信できない。
  index 形式の版を意味するならフィールド名を変えるべき。
  決めるまで公式 addon は `api = 1` に限定される。
- **`_latest.maps`**: 置くか置かないか。置く場合は実体コピー（redirect 不可）。
- **版の保持**: 全版保持か、N 版 + latest か。
- **公開承認フロー**: 手動か CI か。

---

## 10. 参照

| 対象 | 場所 |
|---|---|
| 契約の詳細・経緯 | `docs/OFFICIAL-SITE.md`（v1.3 §12 が現行） |
| addon index / URL | `crates/metro-core/src/addon_index.rs` |
| package index / URL | `crates/metro-core/src/package_index.rs` |
| パッケージ形式 | `docs/PACKAGE.md` §11.6、`crates/metro-package` |
| official key / allowlist | `docs/OFFICIAL-TRUST.md` |
| リリース手順 | `docs/RELEASE.md` |

---

## 変更履歴

- 2026-11-24: v1.0 初版。現状の実測、最終 URL、schema、配信要件、移行手順、
  受け入れテスト、未決事項をまとめた。
