# PBI: クリーンアップの確認画面は実際の削除と一致する

## ユーザーストーリー
古いデータを削除する利用者として、確認バナーに書かれた件数と実際に消える件数が一致する。なぜなら破壊的な操作の確認は、その表示の正しさすべてに懸かっているからだ。

## ビジネス価値
- 破壊的操作の信頼性。現在は keep の入力が確認状態だけを黙って解除し、バナーと件数は古い preview を出し続ける。2 回押しで「確認文の件数(10 件)」と「実際の削除(全世代)」が不一致のまま通る。
- e2e の空白を埋める。クリーンアップの UI 分岐は e2e が API 直叩きのみで、この不整合は当日検出できなかった。
- 測定方法: keep 変更後の確認→削除で、表示件数=削除件数を e2e で固定。

## BDD受け入れシナリオ

```gherkin
Scenario: keep を変えたら確認は新しい条件で組み直される
  Given preview が出て確認状態になっている
  When keep の値を変更する
  Then 古い preview の確認は無効になり、新しい条件での preview を要求する案内が現れる

Scenario: 確認バナーの件数は適用される件数と同じである
  Given 確認バナーに件数が表示されている
  When 削除を実行する
  Then 実際に消えた件数がバナーの件数と一致する

Scenario: keep の入力中にフォーカスを失わない
  Given keep の入力欄に文字を打っている
  When 1 文字打つたびに
  Then 入力欄のフォーカスは保持される
```

## 受け入れ基準
- [x] keep の入力変更で、preview と確認状態が無効化され、画面の案内が新しい条件を指す(実効 keep が表示中 preview の keep と異なる(またはパース不能)ときだけ preview=null+案内バナー(`cleanup.stale_preview`)+再描画。同一 keep の再入力では無効化しない)
- [x] 適用は「表示されている preview の条件」に対してのみ可能(適用側で keep と preview の一致を検証する形でもよい)(onCleanupApply が `keep === preview.keep` を検証し、不一致なら適用を止めて案内へ戻す)
- [x] 入力中のフォーカスが失われない(部分更新またはフォーカス復帰)(無効化キーストロークでのみ再描画し、`#cleanup-keep` へ再フォーカス+キャレット末尾復帰。preview がない打鍵では再描画しない)
- [x] 上記を通す e2e(preview → keep 変更 → 削除)が追加される(e2e/tests/09-cleanup-confirm.spec.ts「cleanup confirm flow: keep change retires the preview and the banner count matches the real deletion」が緑。preview(keep=2) → keep 変更で確認解除と案内表示 → 再 preview → 二段階削除まで通す)
- [x] `docs/specs/web.md` のクリーンアップ節に、確認と適用の一致規約を追記(/api/cleanup の UI 節に確認条件の束縛規約を追加)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- preview(keep=2)→ keep=0 入力 → バナーが「無効」を示す → 再 preview → 削除件数一致(本 PBI の主シナリオ)
- 既存のクリーンアップ e2e(04)が壊れないこと(回帰)

### 統合テスト
- (サーバ側変更なしのため対象外)

### 単体テスト
- (JS のため単体レイヤなし。e2e と server 側の既存テストで担保)

## 実装アプローチ
- **Outside-In**: e2e を赤で書き、UI の修正で緑にする
- **Red-Green-Refactor**: 無効化の方法は「preview を null にする全体再描画」を基本に、フォーカスだけ部分更新で守る

## 見積もり
2 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: e2e は既存の stub 流儀(`e2e/tests/*.spec.ts`)に倣う
- 非機能要件: キーボード操作の継続性(フォーカス)を壊さない

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "onCleanupKeepInput\|onCleanupApply\|onCleanupPreview" src/web/assets/app.js
grep -n "banner-warn" src/web/assets/views.js
```
- `src/web/assets/app.js:687-693` — `onCleanupKeepInput` は `armed=false` のみで再描画しない(タイピング中のフォーカス維持が意図)
- `src/web/assets/app.js:728-751` — `onCleanupApply` は**適用時**に `keepRaw` を再パースする(表示との不一致の起点)
- `src/web/assets/views.js:726-755` — バナーと件数は `box.preview` の値をそのまま出す
- 修正方針の選択肢: (a) keep 変更で preview=null+全体再描画(最も単純。フォーカスは復帰処理で守る) (b) 部分更新でバナーだけ差し替え。まず (a) で受け入れ基準を満たし、フォーカス要件が (a) で満たせない場合のみ (b) へ

### 実装手順
1. e2e を赤で書く(現状、確認文と削除数が不一致のまま通ることを観測)
2. keep 変更時の preview 無効化+案内表示を実装
3. フォーカス復帰(入力欄への再フォーカス)を入れる
4. e2e と既存 e2e が緑 → `docs/specs/web.md` 更新

### 落とし穴
- preview 無効化で「入力のたびに画面がちらつく」体験にならないこと。案内表示は preview の欠如として自然に見える形(`cleanup.invalid_keep` 系の既存キーの文脈)にする
- e2e の削除件数の検証は API 応答の `victim_count` ではなく、**削除後の実データ**(世代の残数)で行うこと。表示と結果の一致を検証するのが本 PBI の趣旨
- i18n キーを足す場合はリテラル参照にする(動的キーは検知されない)

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする(keep 変更で確認が組み直される/バナー件数=削除件数(適用側の keep===preview.keep 検証)/入力中フォーカス保持を、tests/web_asset_contracts.rs と node 挙動検証で固定)
- [x] 新規 e2e が緑(実データでの件数一致を含む)(e2e/tests/09-cleanup-confirm.spec.ts が緑。合成 plans 5 件+backups 3 件を隔離 HOME に撒き、確認バナーの件数 8 がディスク上の実削除件数(残存 0 件からの差分)と一致することを確認)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)(無効化は preview の欠在として自然に見え、再描画は無効化キーストロークの 1 回だけ)
- [x] `docs/specs/web.md` 更新済み
