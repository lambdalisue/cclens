# PBI: e2e TypeScript の型検査をゲートに載せる

## ユーザーストーリー
このリポジトリの開発者として、e2e ワークスペースの `tsc --noEmit` が既存のどれかのゲートで自動的に走ってほしい。なぜなら、TS 7 更新（2026-12-01）のとき型エラー 3 件（`13-guided-navigation` の `page.evaluate` 内動的 import に対する TS2307）が「どのゲートにも型検査が無い」ために潜在的に生き残っていて、tsc を手で初めて回ったときに見つかったから。同じクラスの問題はまた潜る。

## ビジネス価値
- 型エラーがブラウザ E2E より手前の層で数秒で red になる（E2E 1 回 4.5 分より安い）
- 測定: 意図的な型エラーでゲートが落ち、正常時は数秒以内に合格すること

## 背景（2026-12-01 の依存更新タスクより）
- `e2e/tsconfig.json` は存在するが、どの npm script・just recipe・CI にも `tsc` は配線されていない（台帳 2026-12-01 継続 9 で確認）
- 潜在 TS2307×3 は TS 5.6 でも同じく出ていた（退行ではなく未検出）。非リテラル変数パターンで修正済み（コミット `2364959`）
- typescript は既に devDependencies（7.0.2）。依存追加は不要

## BDD受け入れシナリオ

```gherkin
Scenario: 型エラーを拾う
  Given e2e の 1 ファイルに型エラーを 1 つ入れる
  When ゲートを実行する
  Then 対象ファイル名とエラー番号つきで失敗する

Scenario: 正常時は数秒で通る
  Given 変更がない状態
  When ゲートを実行する
  Then ブラウザを起動せず数秒以内に合格する

Scenario: CI でも同じゲートが走る
  Given PR を出す
  When CI が回る
  Then 型検査が e2e ワークフローの手前の層として実行される
```

## 受け入れ基準
- [ ] `tsc --noEmit -p e2e/tsconfig.json` 相当が 1 コマンドで走る（npm script か just recipe）
- [ ] 配置判断（web-check に統合するか、独立コマンドにするか）を実装時に記録する
- [ ] CI で動く（e2e.yml の既存 web-check ステップに乗るのが最短）
- [ ] e2e/README に使用方法と red 確認手順（壊れた型フィクスチャ・コミットしない）を記載する

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- なし（ゲートは E2E より手前の層）

### 統合テスト
- ゲート自体の自己テスト: 型エラーの一時フィクスチャ（コミットしない）で red を確認する手順を README に残す

### 単体テスト
- なし（検査本体は tsc 自身。ラッパーの exit code 取り扱いのみ）

## 実装アプローチ
- **Red-Green-Refactor**: red は「現状、型エラーを入れてもどのゲートも落ちない」ことの実演

## 見積もり
2

## 技術的考慮事項
- 依存関係: なし（typescript 7.0.2 は既存）。PBI 08 の web-check（`e2e/scripts/web-check.mjs`）が既に `spawnSync` パターンを持つため、統合するなら同型で依存ゼロを維持できる
- テスタビリティ: ラッパーは薄い殻（exit code と標準出力の受け渡しのみ）
- 非機能要件: tsc は秒台（web-check 現行 ~1s に加算）。それでも E2E 4.5 分より 2 桁安い

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
grep -n "tsc" /Users/yaar/Playground/saniwalens/justfile /Users/yaar/Playground/saniwalens/e2e/package.json /Users/yaar/Playground/saniwalens/e2e/scripts/web-check.mjs /Users/yaar/Playground/saniwalens/.github/workflows/e2e.yml
```
2026-12-02 時点で tsc 配線なしを確認済み（手動実行は `e2e/node_modules/.bin/tsc --noEmit -p e2e/tsconfig.json`）。着手時に再確認すること。

### 実装手順
1. red: 型エラーを 1 つ入れて現行ゲート（web-check）が落ちないことを実演し、レポートに残す
2. 配置判断: 案 A は web-check.mjs の step 3 として spawnSync で tsc を呼ぶ（1 コマンドに統一・CI 変更不要）、案 B は独立 npm script＋just recipe＋e2e.yml ステップ追加。案 A を既定とするが、tsc の失敗メッセージの見え方で確定する
3. 配線し、正常時 green・フィクスチャ red を確認して戻す
4. e2e/README に記載

### 落とし穴
- TS 7 は native バイナリ。`npx tsc` はキャッシュ不一致の元なので `node_modules/.bin/tsc` を直接呼ぶ
- `page.evaluate` 内の動的 import は TS2307 になる。既存の非リテラル変数パターン（`13-guided-navigation.spec.ts`、2026-12-01 修正）を守ること。この PBI で「検査を通すために検査を弱める」変更をしない
- e2e.yml の web-check は cargo build の前に走る。tsc をそこに乗せると browser install より手前で型壊れが落ちる（望ましい性質）
- tsconfig の `include` は playwright.config.ts / helpers / tests のみ。assets の JS は対象外（PBI 08 の web-check が管轄）。管轄を混ぜない

## Definition of Done
- [ ] 全BDDシナリオが自動テストとして実装されパスする（統合: 自己テスト手順含む）
- [ ] コードレビュー完了
- [ ] リファクタリング完了（グリーン後）
- [ ] `e2e/README.md` 更新済み
