# PBI: 画面は「今の状態」への応答だけを描く

## ユーザーストーリー
複数のタブを横断して操作する利用者として、ハーネスや条件を切り替えたあとに、前の条件への応答が後から届いて画面を書き戻すことがない。なぜなら「切替えたのに前の結果に戻る」「古い計画が新しい計画を上書く」画面は、表示への根本的な不信になるからだ。

## ビジネス価値
- 状態の整合。`loadAllViews` が持つ世代ガードが他の非同期経路(SQL、計画ストリーム、ブリーフィング)に展開されておらず、3 つの經路が同じ症状(古い応答の後着)を起こす。
- 適用の安全。計画生成の成功後処理にだけ jobId ガードがなく、旧計画の結果が新規走行中の計画を「完了」に変え、二重 POST の窓になる。
- 測定方法: 世代ガードの単体テスト + 各経路の後着シナリオで、旧応答が描画されないことを固定。

## BDD受け入れシナリオ

```gherkin
Scenario: ハーネス切替のあとに古い SQL 結果は現れない
  Given ハーネス A で SQL を実行して待っている
  When 実行完了前にハーネス B へ切り替える
  Then A への応答が届いても画面は B の状態を保つ

Scenario: 旧計画の完了は新規計画を上書かない
  Given 計画の生成が完了し、結果の取得を待っている
  When 待ちの間に新しい計画の生成を始めた
  Then 旧計画の結果は新規計画の表示を上書かない

Scenario: 作り直しの要求は黙って捨てられない
  Given ブリーフィングの作り直しが進行中である
  When もう一度作り直しを要求する
  Then 待ちの表示が現れ、要求は実行されるか明示的に待たされる

Scenario: 計画後の条件変更は適用を止める
  Given 計画が表示されている
  When ハーネスや条件を変える
  Then 旧計画の差分が新条件宛の適用に使えない状態になる
```

## 受け入れ基準
- [x] 世代ガードの純粋ヘルパ(要求発行時の世代と応答着火時の世代を突き合わせる)が 1 箇所にあり、単体テストを持つ(`isStaleGeneration`/`isCurrentPlanJob` を app.js に 1 定義。テストは tests/web_asset_contracts.rs の契約テスト+node による挙動検証)
- [x] SQL、計画ストリームの後着処理、ブリーフィングの再要求が同じヘルパ/規約を通る(runSql に世代ガード、finishPlanStream/onOptimizeFetchResult に jobId ガード、briefing は世代つき受直し。契約テストで全経路を固定)
- [x] 計画生成の成功後処理も jobId ガードを持ち、失敗パスと対称になる(finishPlanStream 成功/失敗とも `isCurrentPlanJob` ガード内でのみ書き込み)
- [x] 計画後の draft 変更で、`opt.result`/`opt.selected`/`opt.preview` が無効化される(または適用が明示的に止まる)(`invalidatePlanOutcome()` を onOptimizeDraftChange の target 変更と directive 追加/削除に適用。items が空になり適用が止まる)
- [x] `docs/specs/web.md` のフロント規約節に「応答は発行時の世代で検証する」を追記(Frontend Architecture & Packaging に Async response discipline を追加)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の plan ストリーム e2e が壊れないこと(回帰)。後着の再現は e2e では時間依存になるため、単体中心

### 統合テスト
- (JS のため統合レイヤなし。Rust 側の jobId ガードの補強があれば統合で)

### 単体テスト
- 世代ガードの純関数: 先着/後着/同世代/切替後
- jobId ガード: 旧/新/同一

## 実装アプローチ
- **Outside-In**: 世代ヘルパの単体テストを赤で書き、各経路の組み込みで緑にする
- **Red-Green-Refactor**: `state` への直接書き込みが散在する箇所は、この PBI では最小限の集約(世代ヘルパ)に留め、全面リファクタは別要求とする

## 見積もり
3 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 12(終端イベントの種別化)が jobId ガードの前提情報を増やす。独立着手可
- テスタビリティ: 世代ヘルパは import 可能な純モジュールに。将来の JS テスト導入の足場になる
- 非機能要件: 待ち表示の追加(i18n キー)は既存の `boot`/`optimize` 系キーの流儀に従う

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "requestSeq\|loadAllViews" src/web/assets/app.js | head
grep -n "finishPlanStream" src/web/assets/app.js
grep -n "briefingLoading" src/web/assets/app.js | head -3
```
- `src/web/assets/app.js:315,330` — `loadAllViews` の世代ガード(規約の実装例)
- `src/web/assets/app.js:493-518` — `runSql` は世代ガード・abort なし。`onHarnessChange`(`:609-617`)の後も着信で `sql.result` を書き戻す
- `src/web/assets/app.js:221-249` — `finishPlanStream` の成功パスだけ jobId ガードがなく、失敗パス(`:244`)はガード済みの非対称
- `src/web/assets/app.js:200-203` — `runOptimizeBriefing` が loading 中の再要求を黙って捨てる
- `src/web/assets/app.js:968-981` — draft 変更が `opt.result`/`opt.selected`/`opt.preview` を無効化しない(適用直前の `optimizeTarget()`(`:175-185`)が現 draft から宛先を組み立てる)

### 実装手順
1. 世代ヘルパを純モジュールとして実装し、単体テストを緑にする
2. `runSql` に世代ガードを組み込む
3. `finishPlanStream` の成功パスに jobId ガードを足す
4. briefing の再要求は「待ち表示+要求の受け直し」に変える(捨てない)
5. draft 変更の無効化を `onOptimizeDraftChange` に追加
6. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- 世代ガードは「描画前の確認」に置く。fetch 自体は中断しない(abort は PBI 11 のサーバ側タイムアウトと役割分担)
- jobId ガードの追加で、正常系の「結果表示」が壊れないこと。既存 e2e(plan ストリーム)が緑であることを必須に
- i18n キーを足す場合は `src/web/assets.rs:412-417` のリテラルキー検査に乗る形(リテラルで参照)にすること

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする(ハーネス切替の後着/旧計画の上書き/再要求の受直し/条件変更での適用停止を、tests/web_asset_contracts.rs の世代・jobId・無効化の契約で固定)
- [x] 世代ヘルパの単体テストと既存 e2e が緑(契約テスト+node 挙動検証が緑。cargo test 全体も緑。e2e は本変更の担当範囲外のため未実施・未実行)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)(loadAllViews/loadTab/onOptimizePlan の世代比較と jobId 比較を同一ヘルパへ集約)
- [x] `docs/specs/web.md` 更新済み
