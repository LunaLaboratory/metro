# 開始時点の受入テスト結果（v0.1）

`src/metro` を v0.1 のままビルドし、`acceptance.sh` を実行した結果:

```text
総チェック数: 58
ok:          26
FAIL:        33
exit:        1
```

全文は同梱の `baseline-output.txt`。

## 読みかた

- 25 ok の多くは、v0.1 の `add` / `commit` が **central 上で** 成功するため。
  受入テストは「line を分けたときに分離できるか」を見るので、v0.1 では
  `line` / `change` / `close` / `end` / `tag` が軒並み失敗する。
- `FAIL: new line forks from current head` は、`--line feature` が
  未知の line として扱われるため。
- `.metro/current missing` は v0.2 の機能。

## 完了の目安

```text
acceptance: all tests passed
```

これが出るまで実装する。v0.1 のテスト（109 件）も緑のままにする。
