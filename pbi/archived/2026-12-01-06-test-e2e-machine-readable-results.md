# PBI: E2E 結果を機械可読に残し、retry と所要が集計できる

## ユーザーストーリー
このリポジトリの開発者として、E2E 実行の retry 件数と各テストの所要が機械可読な形で**成功時にも**残ってほしい。なぜなら、flaky の頻度を後から集計できなければ、タイミング系テスト（07/11 の進捗系）の悪化に気づけないから。

## ビジネス価値
- flaky が retry で吸収されて不可視になる構造を止め、「頻度の事実」を台帳に残せる
- 測定: 連続 2 週の実行から「テスト別 retry 率と所要 p95」が集計できること

## 背景（なぜなぜ分析 2026-12-01 第 2 回より、根本 G）
- reporter は list + html のみ（`playwright.config.ts:16`、html は `open: "never"`）で機械可読出力が無い
- CI は失敗時しか成果物を上げない（`.github/workflows/e2e.yml` の upload-artifact `if: failure()`）
- 週次の standing harness という型の先例が `mutants.yml` に既にある
- 第 1 回分析の根本 (C)「flaky の不可視化」の未解消面

## BDD受け入れシナリオ

```gherkin
Scenario: 成功した実行も結果を残す
  Given E2E が全緑で終了する
  When  実行結果を確認する
  Then  JUnit XML が生成され、各テストの所要が含まれる
  And   CI は成功時にも JUnit を成果物としてアップロードする

Scenario: retry が区別できる
  Given あるテストが 1 回失敗し retry で通った
  When  JUnit XML を読む
  Then  そのテストが retry を伴ったことが判別できる
  And   総テスト数と retry を伴ったテスト数が数えられる

Scenario: 集計が 1 コマンドで動く
  Given JUnit XML が 1 つ以上ある
  When  集計コマンドを実行する
  Then  テスト別の retry 回数と所要（p50 / p95）が出力される
  And   集計スクリプトは依存を追加しない（Node 標準のみ）
```

## 受け入れ基準
- [x] `playwright.config.ts` に junit reporter を追加する（既存の list / html は維持）
- [x] `e2e.yml` が成功時にも junit をアップロードする（失敗時の playwright-report は現行どおり）
- [x] junit に各テストの所要と retry 情報が含まれる（1.65.1 の実出力を確認のうえ集計を設計）
- [x] 集計コマンドが just recipe か npm script として 1 つ存在し、依存追加ゼロ
- [x] 台帳（progress.md）への記録手順が e2e/README に追記されている
- [x] junit に exchange code・セッショントークン・実データが含まれない（テスト名と数値のみ）

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- なし（インフラの変更。既存 41 件が全緑を維持することで確認）

### 統合テスト
- JUnit XML の shape 検査: node でパースし、testcase 数・所要属性・retry 判別の有無を検査する node:test（依存ゼロ）

### 単体テスト
- 集計の純関数（XML 文字列 → テスト別集計）の node:test。p50/p95 の計算を含む

## 実装アプローチ
- **Outside-In**: 集計の出力（何が見えたら嬉しいか）→ XML shape 検査 → junit reporter 追加 → CI 配線
- **Red-Green-Refactor**: red は「現状、retry を伴った実行の事実がどこにも残らない」こと自体。XML shape の red は「junit がまだ無い」で確認する

## 見積もり
3

## 技術的考慮事項
- 依存関係: なし（この PBI 単体で価値を届ける）。PBI 07 は junit への添付先として本 PBI に依存
- テスタビリティ: 集計は純関数化し、XML の読み取りと出力は薄い殻に分ける
- 非機能要件: junit は KB 級で成果物サイズへの影響は軽微。playwright-report（trace/video）は失敗時のみのまま維持

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
cat e2e/playwright.config.ts | grep -n reporter
grep -n "if: failure" .github/workflows/e2e.yml
ls e2e/scripts 2>/dev/null
```
2026-12-01 時点で junit 無し・失敗時のみ upload を確認済み。着手時に再確認すること。

### 実装手順
1. `playwright.config.ts` の reporter 配列に `["junit", { outputFile: "test-results/junit.xml" }]` を追加
2. 手元で 1 spec を意図的に失敗→retry させ、junit の retries 表現を実物で確認する（1.65.1 依存。ここから逆算して集計を設計）
3. 集計スクリプト（node 標準のみ）を `e2e/scripts/` か npm script に置き、node:test で shape 検査と集計純関数を先に書く（red → green）
4. `e2e.yml` の upload 条件を変更（junit は常に、playwright-report は failure のまま）
5. `e2e/README.md` に集計と台帳記録の手順を追記、just recipe 化

### 落とし穴
- Playwright の junit reporter の retries 表現はバージョン依存。設計は実出力の確認後にする（先に集計を書かない）
- junit には failure message が載る。テストの expect メッセージに実データを含めない既存規約（プライバシー）を壊さない
- concurrency で打ち切られた run は成果物が出ない — 集計の対象外として明示的に扱う
- `workers: 1` 直列ゆえ所要の分散は環境差が大きい。p95 の比較は同一環境間でのみ意味を持たせる

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする（統合/単体）
- [x] テストカバレッジが基準を満たす（統合/単体）
- [x] コードレビュー完了
- [x] リファクタリング完了（グリーン後）
- [x] `e2e/README.md` と台帳手順の更新済み
