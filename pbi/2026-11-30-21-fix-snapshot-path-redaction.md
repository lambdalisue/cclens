# PBI: エクスポートしたスナップショットはそのまま共有できる

## ユーザーストーリー
分析結果を同僚や issue に共有する利用者として、エクスポートした HTML スナップショットにローカルのパスやユーザ名が載らない。なぜなら「共有してよい形に落としてある」という画面の約束が、ホームディレクトリの丸見えで破られるのは一度起きたら取り返しがつかないからだ。

## ビジネス価値
- プライバシーの硬い制約(リポジトリ規約)の遵守。スナップショットは「the saved file can be shared」と先頭で宣言する唯一の成果物だが、project 表示に transcript 由来のパス( `-Users-<name>-…` スラッグ、opencode の絶対パス)をそのまま載せる。
- 既存の redact 機構の活性化。`redact` の `secrets` 引数は唯一の呼び出しから渡されず、防御が 6 個の正規表現に尽きている。死んだ安全装置は次の改修者を誤誘導する。
- 測定方法: エクスポート結果にホームパス・ユーザ名が現れないことを e2e で固定。

## BDD受け入れシナリオ

```gherkin
Scenario: project のパス由来の名前は共有形に整えられる
  Given project 名がホームディレクトリ由来のスラッグや絶対パスである
  When スナップショットを書き出す
  Then エクスポート結果にユーザ名やホームの階層が現れない

Scenario: 既存の秘匿は壊れない
  Given トークン形式の文字列や URL が結果に含まれる
  When スナップショットを書き出す
  Then 従来どおり [redacted] に置き換わる

Scenario: 画面上の表示は変わらない
  Given 画面で分析結果を見ている
  When 通常の操作をする
  Then 画面の project 表示は従来どおりである(エクスポート時のみ共有形になる)
```

## 受け入れ基準
- [x] エクスポート経路の project 文字列が、パス/ユーザ名を含まない形に整えられる(マスクまたはスラッグ化)(純粋関数 `shareableProjectName` を export.js に 1 箇所定義し、4 つの emit 箇所(waste/failures/episodes/sessions)に適用。契約テスト+node 挙動検証で固定)
- [x] `REDACTIONS` にパス系の規則が加わる、または project 専用の整え関数が `redact` と同じ呼び出し点で走る(project 専用整え関数を採用。esc パイプライン(redact → esc)の直前の値段に適用されるため、redact と同じ呼び出し点で走る)
- [x] `redact` の `secrets` 引数を唯一の呼び出しが渡す、または引数が削除される(死んだ設計の解消)(引数を削除。buildHtmlSnapshot の `secrets` オプションも削除し、契約テストで export.js から `secrets` が消えたことを固定)
- [x] 上記を e2e で固定(エクスポート→HTML 解析→ホームパス不在)(e2e/tests/10-export-redaction.spec.ts「exported snapshot carries no home hierarchy, folded slug, or credentials」が緑。隔離 HOME のパス文字列と合成ホームスラッグ(-Users-shared-…)がエクスポート HTML に現れず、最終セグメント(synth-*)は残ることを確認)
- [x] `docs/specs/web.md` の export 節に、共有形の規約を追記(Shareable project names 節を追加)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- seed に `/tmp/...` や `-Users-...` 形の project を使ってエクスポート → パス不在の検証
- 既存の export e2e が壊れないこと(回帰)

### 統合テスト
- (JS のため統合レイヤなし)

### 単体テスト
- (JS のため単体レイヤなし。整え関数は純関数として export し、将来のテスト導入に備える)

## 実装アプローチ
- **Outside-In**: e2e を赤で書き、整え関数の実装で緑にする
- **Red-Green-Refactor**: 整えは `export.js` 内の 1 関数に集約し、`esc()` と混ぜない

## 見積もり
2 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: 整え関数は純関数。正規表現の規則は定数として列挙
- 非機能要件: 「共有形」の定義(どこまで消すか)を spec に明記。過剰なマスクで分析価値を落とさない

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "REDACTIONS\|export function redact" src/web/assets/export.js
grep -n "project:" src/web/assets/export.js | head
```
- `src/web/assets/export.js:71-88` — REDACTIONS は URL・exchange・トークンヘッダ名・ループバック・32+ hex のみ。パス規則なし
- `src/web/assets/export.js:171,208,234` — `w.project` / `f.project` / `s.slug || s.project` をそのまま載せる
- `src/web/assets/export.js:81,127` — `redact(value, secrets = [])` の secrets 引数は唯一の呼び出し(`src/web/assets/app.js:479-484`)から渡されていない
- project の由来: `src/adapter/claude.rs:37-43`(パス由来スラッグ)、opencode はセッション directory の絶対パス

### 実装手順
1. e2e を赤で書く(seed の project にパス形を使い、エクスポート HTML に現れることを観測)
2. project の整え関数(パス/ユーザ名のマスク規約)を実装し、3 つの載せ箇所に適用
3. `secrets` 引数の扱いを決める(渡す or 削除)して doc の宣言と一致させる
4. e2e が緑 → `docs/specs/web.md` 更新

### 落とし穴
- マスクしすぎると共有先で文脈が分からなくなる。**ユーザ名とホームの階層**を消し、プロジェクト名自体は残す(例: `~/…/<name>` → `<name>`)を既定とする。spec で明文化
- `redact` は HTML エスケープ**前**に走る設計。順序を変えると正規表現が壊れる。現行の流れ(redact → esc)を維持すること
- seed の project に本物のユーザパスを**コミットしない**こと(プライバシー規約)。e2e は合成パスを使う

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする(パスの最終セグメント化/ホームスラッグの接頭辞除去/既に共有形の値の素通し/死んだ secrets 引数の削除を、tests/web_asset_contracts.rs と node 挙動検証で固定)
- [x] エクスポートの e2e が緑(パス不在の検証を含む)(e2e/tests/10-export-redaction.spec.ts が緑。sessions/failures 由来の project 行で emit 箇所を通し、ホームパス不在に加えて既存の秘匿(exchange コード不在)も確認)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)(整え規約を 3 つの定数正規表現に列挙し、emit 箇所は 1 行の関数呼び出しに集約)
- [x] `docs/specs/web.md` 更新済み
