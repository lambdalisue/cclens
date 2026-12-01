# PBI: 依存ゼロの JS ゲート（構文検査＋ i18n en/ja パリティ）

## ユーザーストーリー
このリポジトリの開発者として、12 ファイル約 9,254 行の JS アセットに、依存を増やさない最小の機械ゲートがほしい。なぜなら、構文壊れと en/ja キーの揺れを今は人の目と E2E しか拾えず、E2E は「走った経路」しか検査しないから。

## ビジネス価値
- 構文壊れと i18n キーの片落ちが、E2E 全体を回す前に数秒で red になる
- 測定: `just web-check` が CI と手元で走り、壊れた import やキー片落ちが失敗すること

## 背景（なぜなぜ分析 2026-12-01 第 2 回より、根本 H）
- justfile の check レシピは cargo fmt + clippy のみ（justfile:10-13）で、JS は対象外
- `guide.js:6-7` 自体が "the repo has no JS unit runner" と明言している
- `i18n.js` は純データ export（DOM 参照なし）で Node から直接 import 可能（2026-12-01 確認済み）
- i18n の「507/507」パリティは PBI 05 起票時の手数えで、機械検査が無い
- e2e ワークスペースは既に Node を要求する（e2e/README）ため、**製品配布のビルドレス方針は崩さない**（assets.rs の include_str! 埋め込みは変更しない）

## BDD受け入れシナリオ

```gherkin
Scenario: 構文壊れを拾う
  Given アセットの 1 ファイルに構文エラーを入れる
  When  just web-check を実行する
  Then  対象ファイル名とともに失敗する

Scenario: キーの片落ちを拾う
  Given en 辞書にのみキーを 1 つ追加する
  When  just web-check を実行する
  Then  ja に無いキー名を示して失敗する

Scenario: 正常時は数秒で通る
  Given 変更がない状態
  When  just web-check を実行する
  Then  E2E（ブラウザ）を起動せず数秒以内に合格する
```

## 受け入れ基準
- [x] `node --input-type=module --check` による構文検査が 12 ファイルすべてに走る（依存追加ゼロ）
- [x] `node:test` で `i18n.js` を import し、en/ja のキー集合が一致することを検査する（数だけでなく名前の差分を出す）
- [x] `justfile` に web-check recipe があり、e2e/README に書かれている
- [x] CI で動く（ci.yml に組むか e2e.yml に置くかの配置判断を実装時に記録）
- [x] `views.js` 等 DOM 参照モジュールは import せず構文検査のみ

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- なし（ゲートは E2E より手前の層）

### 統合テスト
- ゲート自体の自己テスト: 壊れた構文・キー片落ちの一時フィクスチャ（コミットしない）で red を確認する手順を README に残す

### 単体テスト
- キー集合差分の純関数（`keyDiff(en, ja)`）の node:test: 通常系 / en のみ / ja のみ / ネスト辞書

## 実装アプローチ
- **Outside-In**: `just web-check` の CLI 形 → ゲート実装 → 純関数
- **Red-Green-Refactor**: red は「キー片落ちのフィクスチャでゲートが落ちない」こと。純関数の red を先に書く

## 見積もり
3

## 技術的考慮事項
- 依存関係: なし。PBI 09（eslint/jscpd の判断）は本 PBI の結果を見てから
- テスタビリティ: keyDiff は純関数。構文検査は子プロセス起動の薄い殻
- 非機能要件: 依存追加ゼロ（Node 標準のみ）。E2E ワークスペースの devDependencies を増やさない

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
grep -n "scripts" -A 6 e2e/package.json
grep -n "check:" -A 3 justfile
node --input-type=module --check < src/web/assets/i18n.js && echo OK
```
2026-12-01 時点で JS ゲート無し・i18n.js は Node import 可能を確認済み。着手時に再確認すること。

### 実装手順
1. `keyDiff` の node:test を red → green（progress.ts と同じく helpers 配下か、e2e/scripts かは実装時に判断）
2. 構文検査ループ（`for f in src/web/assets/*.js; node --input-type=module --check < "$f"`）を npm script に置く
3. `justfile` に `web-check` recipe を追加し、e2e/README に記載
4. CI 配置を決めて配線（Windows runner に node が無い前提なら e2e.yml が素直）
5. 壊れたフィクスチャでの red 手順を README に残す

### 落とし穴
- `node --check` は ESM を stdin 経由で検査する（`--input-type=module`）。assets 直下に package.json を置くと include_str! の対象外だが混乱の元なので**置かない**
- キー比較は数一致ではなく**名前の集合差分**で判定する（数が揃っても名前が違えば落ちる）
- `GLOSSARY` の ja 欠落まで拾うか、検査範囲を DICTIONARIES に限定するかを実装時に決めて README に書く
- i18n.js 以外は import に失敗する可能性（DOM 参照・副作用）。import は i18n.js に限定し、他は構文検査のみにする
- Windows の just/node 環境差: ループは shell 依存になるため、node 側（1 ファイルのスクリプト）で回す方が持ち運びが良い

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
- [x] テストカバレッジが基準を満たす（単体）
- [x] コードレビュー完了
- [x] リファクタリング完了（グリーン後）
- [x] `justfile` と `e2e/README.md` の更新済み
