# PBI: resumeRunningJobs の JSDoc を実体の位置へ戻す

## ユーザーストーリー
このリポジトリの保守担当者として、`resumeRunningJobs` の契約コメントがその関数の直上にあってほしい。なぜなら、plan 状態ファクトリの抽出時に doc ブロックが取り残され、`runningPlanState` の直上に 2 つの JSDoc が連結して、ファクトリの契約を再接続の説明と誤読するから。

## ビジネス価値
- `runningPlanState` を読む人が、ファクトリ自身の契約（running 状態の共通形状・finished/error を意図的に外す旨）だけを読むようになる
- 測定: `src/web/assets/app.js` で `resumeRunningJobs` の直上に rejoin の JSDoc が置かれ、`runningPlanState` の直上にはファクトリの JSDoc のみが残ること

## 背景（2026-12-01 の /code-review より、Minor 1）
- `97847ee`（plan 状態ファクトリ抽出）で、旧 `resumeRunningJobs` の doc ブロックが `runningPlanState` の直上に残留した
- 現状: app.js:397-407 に 2 つの JSDoc が連結し、`resumeRunningJobs`（app.js:412）が無文書
- 過去の plan レビューで「collect_entries の doc ブロックが private ヘルパーに吸着」として Medium 扱いされた既知の型と同じ（`plans/2026-11-12-1911-*.md`）

## BDD受け入れシナリオ

```gherkin
Scenario: ファクトリの直上はファクトリの契約だけを語る
  Given app.js を開いた保守担当者が runningPlanState を読んでいる
  When  直上の JSDoc を読む
  Then  そこには running 状態の共通形状についての説明だけが書かれている
  And   再接続（rejoin）の説明は書かれていない

Scenario: 再接続の契約は呼び出し側の関数に付く
  Given 同じ保守担当者が resumeRunningJobs を読んでいる
  When  直上の JSDoc を読む
  Then  /api/meta の running_jobs を起点にリロード後の再接続を説明している
```

## 受け入れ基準
- [x] app.js の `runningPlanState` 直上にはファクトリの JSDoc のみがある
- [x] `resumeRunningJobs` 直上に rejoin の JSDoc が移動している
- [x] 動作変更なし（JS 構文の機械検査と既存 E2E が緑）

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 新 spec は作らない（コメント移動で振る舞いは不変）。既存 07/11 が app.js を読み込んで動くことで、構文的な破壊がないことを確認する

### 統合テスト
- なし

### 単体テスト
- なし（JS 単体ランナーは存在しない。PBI 08 の `node --check` ゲートが入れば構文検査はそちらに吸収される。本 PBI では場外の `node --check` で機械確認する）

## 実装アプローチ
- JSDoc ブロック 1 個を関数境界に沿って移動するのみ。red/green は存在しない（振る舞い変更ゼロ）ため、red 証跡の代わりに「移動前後でコード行が 1 行も変わらないこと」を diff で確認する

## 見積もり
1

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: 構文は `node --check`（.mjs として複製した上で）で機械確認
- 非機能要件: アセットは `include_str!` 埋め込みのため、コメント位置の変更はバイナリ内容に影響しない（サイズ不変）

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
sed -n '395,415p' src/web/assets/app.js
```
2026-12-01 時点で 2 つの JSDoc が連結していることを確認済み（レビュー Minor 1）。

### 実装手順
1. app.js:397-401 の JSDoc（rejoin の説明）を `function resumeRunningJobs(meta)` の直上へ移動する
2. `runningPlanState` 直上にはファクトリの JSDoc（app.js:402-407）のみを残す
3. `node --check` と cargo build 後の既存 E2E（07/11）で緑を確認する

### 落とし穴
- コメント本文は 1 文も変えない（移動のみ。文言を直すと diff の意図が曖昧になる）
- 関数間の空行 1 行のスタイルを保つ
- 埋め込みアセットのため、E2E で新しい app.js を実行させるには cargo build が先（stale バイナリは旧コメントを serve する）

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする（振る舞いテスト対象外。JSDoc の位置を機械確認）
- [x] テストカバレッジが基準を満たす（対象外: 振る舞い変更なし）
- [x] コードレビュー完了（diff 目視＋機械検査。docs 型の前例 2026-10-31-18 と同じ親エージェント確認）
- [x] リファクタリング完了（対象外: 本件自体が整理）
- [x] ドキュメント更新済み（不要: spec への影響なし）
