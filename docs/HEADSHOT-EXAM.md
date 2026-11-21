# Headshot-Exam（致命的問題）

- 版: 1.0
- 状態: **実装済み（2026-11-21）**
- 関連: `verify/README.md`、`verify/mverify/headshot.py`、`scripts/ci.sh`

---

## 1. 目的

通常の合格ライン（score / pass line）とは別に、**落としたら全体を不合格にする
致命的問題**を定義する。Headshot-Exam は spec をまたいで集計する。

## 2. ルール

致命的問題（`headshot=True` の check）のうち、実行されたものだけを数える。

- 全体が **15 問以上**: 失敗数が `ceil(全体 / 5)` 以上で **全体不合格**
- 全体が **15 問未満**: 失敗数が **2 以上**で **全体不合格**
- 0 問: 適用しない

例:

| 全体 | 失敗 | 判定 |
|---:|---:|---|
| 14 | 1 | PASS |
| 14 | 2 | **FAIL** |
| 15 | 2 | PASS |
| 15 | 3 | **FAIL** |
| 20 | 3 | PASS |
| 20 | 4 | **FAIL** |

- 15 問ちょうどは「15 問以上」の 1/5 ルールを適用する。
- skip は「出題されなかった」ため分母に入れない。ただし CI では L4 の skip 自体を
  失敗にする（`VERIFY_REQUIRE_L4=1`）。
- Headshot-Exam が FAIL の場合、通常の点数や pass line に関係なく
  `run.py` / CI は失敗する。

## 3. マーキング

spec の check に `headshot=True` を付ける。

```python
ctx.eq("official.positive.profile", status["official"], True, headshot=True)
```

現在の主な Headshot:

- `v0.3-official`: official key / allowlist / platform / revoke / official repo.commit
- `v0.3-addon`: apply の rollback など（今後拡張）

## 4. 集計

spec 単体:

```sh
python3 verify/run.py run --spec v0.3-official --bin target/debug/metro --out out/
```

CI（全 spec）:

```sh
python3 verify/headshot.py --root "$VERIFY_ROOT"
```

`--root` は `*/results.json` を読み、全体の Headshot-Exam を表示する。
`--self-test` は境界値（14/15/20/21）を検証する。

## 5. 出力

`report.md` に次を追加する。

```text
- Headshot-Exam: PASS (failed 0 / 40, allowed 7; >= 15: 1/5 (ceil) = 8)
```

`results.json` には `headshot` セクションと、各 check の `headshot` フラグが入る。

## 6. 現在の構成（2026-11-21）

- `v0.3-official`: 40 checks（official key / allowlist / platform / revoke / repo.commit）
- `v0.3-addon`: 15 checks（apply / rollback）
- 全体 55 checks。全体の失敗 11 以上で Headshot-Exam FAIL（`ceil(55/5)`）。
- 個別 spec でも `run.py` が Headshot-Exam を評価し、triggered なら
  pass line に関係なく exit 1 を返す。
- `scripts/ci.sh` は全 spec の `results.json` を `verify/headshot.py --root` で集計する。

## 変更履歴

- 2026-11-21: v1.0 初版。
