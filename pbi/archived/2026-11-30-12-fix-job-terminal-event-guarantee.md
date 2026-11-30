# PBI: 開始されたジョブは必ず真実の終端イベントに到達する

## ユーザーストーリー
進捗を見ながら解析や計画を待つ利用者として、開始されたジョブがどのような状況でも必ず終わりの表示(done か error)に到達する。なぜならスピナーが止まったまま何も起きない画面は、「動いているのか死んでいるのか」を利用者に考えさせるからだ。

## ビジネス価値
- 「スピナーが永遠に回る」「何も動いていないのに already running」をなくす。現在は (a) ワーカーの panic で in-flight が永久ロック (b) 実行中ジョブが履歴追放で消え終端イベントが黙って捨てられる (c) 劣化時の id 衝突で別ジョブが上書きされる、という 3 経路で終端が失われる。
- 表示の真実性。計画完了のイベントが「0 セッション解析完了」のように誤表示されない。
- 測定方法: panic・大量ジョブ・劣化 id の各条件下で終端イベントが到達することをテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: ワーカーの異常終了でも終端が届く
  Given 解析処理が途中で異常終了する
  When ジョブが動き出す
  Then 購読者には error の終端が届き、同じハーネスで次のジョブを開始できる

Scenario: 実行中ジョブは履歴追放で消えない
  Given 長時間の計画が走っている
  When 32 件を超える別のジョブが完了していく
  Then 実行中ジョブの記録は残り、その終端イベントが購読者に届く

Scenario: 識別子の生成が劣化しても衝突しない
  Given 乱数源と時計がどちらも使えない状態である
  When ジョブが 2 件開始する
  Then 識別子は互いに異なり、片方の記録がもう片方で消えない

Scenario: 満杯のときは購読を登録しない
  Given SSE の枠がすべて埋まっている
  When 新しい購読を要求する
  Then 混雑応答が返り、死んだ購読者は登録されない

Scenario: 計画の終端は計画として現れる
  Given 計画ジョブが完了した
  When 終端イベントが画面に届く
  Then 「0 セッション解析完了」のような誤った体裁にならない
```

## 受け入れ基準
- [x] ワーカー クロージャが panic しても、in-flight が解放され、error 終端が購読者に届く(catch_unwind か等価機構) (`run_terminal_guarded` 導入。`worker_panic_becomes_an_error_terminal_and_releases_in_flight` / `integration_analyze_worker_panic_still_delivers_error_terminal` 緑)
- [x] 履歴追放は終端未満のジョブを選ばない(または追放時に購読者へ明示的な終端を流す) (victim を終端済み最古に限定。`eviction_never_drops_a_running_job`(旧実装で赤を確認) / `integration_running_job_survives_thirty_two_completed_evictions` 緑)
- [x] 識別子のフォールバックが乱数失敗・時計異常でも衝突しない(プロセス内カウンタを混ぜる) (`degraded_id_bytes` にカウンタ混入。`degraded_fallback_ids_stay_unique_when_the_clock_freezes` 緑)
- [x] SSE 購読の登録は枠の取得より後に行われる (`JobManager::subscribe_sse` に順序集約。`busy_sse_pool_registers_no_subscriber` / `sse_handoff_*` 緑、server.rs は同メソッド経由)
- [x] 終端イベントにはジョブ種別が分かる情報があり、計画完了が解析統計として描画されない (`JobKind` を終端イベントに追加。`terminal_events_carry_the_job_kind` / plan SSE の done に `kind:"plan"` を主張する回帰緑。フロント計画消費側は event 名分岐+PBI 19 世代ガードで無変更のまま互換)
- [x] `docs/specs/web.md` のジョブ節に、終端保証の不変条件を追記 (Job terminal guarantee 節を追記)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の plan ストリーム e2e が壊れないこと(回帰)

### 統合テスト
- panic する解析フックを注入 → error 終端 + 次のジョブ開始可能(`AnalyzeHook` は注入可能)
- 32 件追放条件下で走行中ジョブの終端が届く

### 単体テスト
- 追放の選択: 終端済みのみ追放される
- 識別子: 劣化フォールバックの連続生成が全て異なる
- 購読順: 枠なしのときに購読者リストが汚されない

## 実装アプローチ
- **Outside-In**: panic 注入の統合テストを赤で書き、catch_unwind 導入で緑にする
- **Red-Green-Refactor**: JobManager の不変条件をテストで宣言してから実装を変える

## 見積もり
5 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 11(停滞・終了)と終端の信頼を共有。独立に着手可能
- テスタビリティ: `AnalyzeHook` と `AdvisorLaunch` は既に注入可能。panic 注入も同じ継ぎ目で行う
- 非機能要件: panic 時のメッセージは利用者に内部情報を見せない(error 終端は汎用文言)

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "catch_unwind\|try_start\|finish(" src/web/jobs.rs src/web/optimize.rs src/web/api.rs | head -20
```
- `src/web/jobs.rs:222-245` — `try_start` の解放は `finish`/`cancel` のみ。ワーカー(`src/web/optimize.rs:783-843`、`src/web/api.rs:982-1001`)に catch_unwind なし
- `src/web/jobs.rs:238-243` — 追放は done と無関係に最古を pop。既存テスト `retained_job_history_evicts_oldest_beyond_32` は全完了後にしか踏まない
- `src/web/jobs.rs:31-49` — 乱数失敗+時計異常で全ゼロ id、`map.insert` は上書き
- `src/web/server.rs:348-367` — subscribe が permit 取得より先
- `src/web/jobs.rs:73-77` — `JobEvent::Done` に種別がなく、計画完了が `AnalyzeStats` の全ゼロで流れる

### 実装手順
1. panic 注入の統合テストを赤で書く
2. ワーカーを catch_unwind で包み、panic 時も error 終端+解放を保証
3. 追放の対象を終端済みに限定(または追放時に終端配信)
4. 識別子フォールバックにプロセス内カウンタを混ぜる
5. SSE 購読順の入れ替えと、終端イベントの種別化
6. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- catch_unwind はスレッドの panic メッセージを黙らせない。stderr への記録は残すこと
- 種別追加は SSE のイベント形(shape)に触る。フロントの消費側(`app.js` の `finishPlanStream`、解析側の再描画)を同時に変えないと互換が壊れる。旧来の形へのフォールバックを保つか、PBI 19 と調整すること
- 追放を「終端済みのみ」にすると、長時間ジョブの間に 32 件を超える完了が来た場合の追放が止まり得る。履歴は上限を保つ(終端済みの最古を追放)

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする (panic/追放/劣化 id/満杯購読/計画終端の各シナリオに対応する単体・統合テストが緑)
- [x] panic 注入・追放・劣化 id のテストが緑 (cargo test 46 スイート全緑)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) (fmt 適用、panic ガードと購読順序を JobManager の単一メソッドに集約し呼び出し側が順序を壊せない構造に)
- [x] `docs/specs/web.md` 更新済み (同じコミットで追記)
