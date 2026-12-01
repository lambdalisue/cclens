# PBI: 選択ゼロでプラン表示中の次の一手を「変更を選ぶ」へ導く

## ユーザーストーリー
Web UI の利用者として、プランの変更をすべて選択解除した状態で、次の一手が「変更を選ぶ」ことを指してほしい。なぜなら、無効になった Apply ボタンを押しても無音で失敗し、terminal を見ずに先へ進めないから。

## ビジネス価値
- 「押しても何も起きない」状態をなくし、次の一手の原則（1 状態 1 CTA、押せば進める）を適用の最終段まで守る
- 測定: E2E で、選択ゼロ→CTA が選択を促すものに変わり、選択→Apply に戻ることを検証する

## 背景（なぜなぜ分析 2026-12-01 より）
- `nextStep` は選択数を入力に取らず、「プラン成立なら applicable を自動全選択」が暗黙前提だった（`app.js` の `finishPlanStream`）
- 変更ごとの選択解除は正規操作（`optimize.js` の `renderChange`）なので前提が崩れ、`markNextStep` と `applyBtn.disabled` が独立に動く（`optimize.js` 付近、`guide.js` の `apply_plan`）
- 押しても `onOptimizeApplyPreview` が `items.length === 0` で早期 return し、無音で失敗する

## BDD受け入れシナリオ

```gherkin
Scenario: 選択ゼロの次の一手は選択を促す
  Given プランの適用可能な変更が 2 件あり、利用者が選択をすべて解除している
  When  ガイドの次の一手を見る
  Then  CTA は「変更を選ぶ」を指す
  And   押すと Optimize の変更一覧へ移動し、選択チェックボックスが強調される

Scenario: 選択すれば Apply に戻る
  Given 「変更を選ぶ」が次の一手として示されている
  When  利用者が 1 件以上の変更を選択する
  Then  次の一手は Apply selected に戻り、押せる

Scenario: プランがない状態では選択を促さない
  Given プランがまだ生成されていない
  When  ガイドの次の一手を見る
  Then  現行の nextStep（例: generate_plan）が優先され、「変更を選ぶ」は出ない
```

## 受け入れ基準
- [x] `nextStep` の入力に選択数が加わり、選択ゼロ＋プラン表示中で `select_changes` を返す表が `guide.js` に追加される
- [x] `select_changes` の i18n（en / ja）があり、CTA から選択一覧への導線が動く
- [x] 1 件以上の選択で `apply_plan` に戻る（表の優先順位が崩れない）
- [x] 13 の表駆動テストに新 row が追加され、無効な Apply を指す現状の行が置き換わる

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- プラン生成→全選択解除→CTA が「変更を選ぶ」→ 1 件選択→ CTA が Apply selected に戻る往復

### 統合テスト
- なし（純粋なクライアント状態遷移。E2E と単体で網羅）

### 単体テスト
- `guide.js` の nextStep 表: 選択ゼロ / 1 件以上 / プランなし / プラン表示中の組み合わせ（13 の表駆動テストに追加）

## 実装アプローチ
- **Outside-In**: E2E（CTA の往復）→ 単体（nextStep 表）→ 実装（`deriveAppStatus` / `nextStep` の入力拡張と CTA 配線）
- **Red-Green-Refactor**: 表駆動テストの red（`select_changes` が未知で default に落ちる）を先に確認する

## 見積もり
3 （UX 判断を 1 つ含む: 下記「実装アプローチの判断」）

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: nextStep は既存の純関数テスト（13）で直接検証できる
- 非機能要件: i18n の en / ja パリティ（既存の 507/507 を維持）

## 実装アプローチの判断（実装前に確定すること）
- 案 A: 選択ゼロで `select_changes` CTA を示し、押すと変更一覧へスクロール＋強調（本 PBI の既定）
- 案 B: 無効な Apply のまま横説明（`optimize.apply_none`）を強調するだけ（現状の延長）
- 本 PBI は案 A を既定とするが、実装時に「押した先の強調の見え方」だけレビューで確定する

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
grep -n "apply_plan" src/web/assets/guide.js
grep -n "markNextStep\|applyBtn.disabled" src/web/assets/optimize.js
grep -n "deriveAppStatus" src/web/assets/guide.js
```
2026-12-01 時点で未実装（`select_changes` という id は存在しない）を確認済み。

### 実装手順
1. `guide.js`: `nextStep` の入力に `selectedCount` を加え、表に「選択ゼロ＋プラン表示中 → select_changes」の行を足す（13 の表に先に row を追加して red）
2. `i18n.js`: `next.select_changes`（en / ja）を追加
3. `workflow.js`: `performNext` に `select_changes` の case（Optimize タブの変更一覧への導線）
4. `optimize.js`: 選択ゼロ時に無効な Apply への `markNextStep` を外す（CTA が二重化しないように）
5. E2E を red → green

### 落とし穴
- `apply_plan` の行を削るのではなく優先順位で上書きすること（選択ありの既存テストを壊さない）
- CTA が Optimize タブの inline（`markNextStep`）と band / locator の両方に出る現行構造を保つこと。片方だけ直すと 2 つの CTA が食い違う
- プレビュー（dryRun モーダル）表示中は nextStep がどうなるかも表で決めること（現状 `apply_plan` のままなので、モーダル中は選択変更ができない点を確認）

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
- [x] テストカバレッジが基準を満たす（E2E/統合/単体すべて）
- [x] コードレビュー完了
- [x] リファクタリング完了（グリーン後）
- [x] `docs/specs/web.md` のガイド（次の一手）の記述を更新済み
