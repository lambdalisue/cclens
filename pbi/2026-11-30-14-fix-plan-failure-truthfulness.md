# PBI: 計画とブリーフィングの失敗表示が嘘をつかない

## ユーザーストーリー
計画生成が失敗した利用者として、失敗の理由が実際の原因を正しく伝えてほしい。なぜなら「5KB しかないのに予算超過」「タイムアウトなのに起動失敗」のような表示は、原因特定を 1 日単位で無駄にするからだ。

## ビジネス価値
- 誤診の排除。現在は (a) parse 失敗が「over budget」として偽装される (b) ログ切り詰めの事実が捨てられる (c) timeout 分類がエラーメッセージの部分文字列照合 (d) 501〜2000 文字の directive が受理されたあと無音に切られる。4 つとも「報告の真実性」の欠落。
- 保守の速度。タイムアウトの分類が型で結ばれれば、文言改善の PR が静かに分類を壊さない。
- 測定方法: 各失敗種別が正しいコードで流れることを、実物のエラー経由のテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: 形式の壊れた計画は予算超過として現れない
  Given advisor の出力が上限内だが形式が壊れている
  When 計画の取り込みが走る
  Then 失敗は形式の問題として現れ、バイト数についての嘘は出ない

Scenario: 切り詰められたログの事実が消えない
  Given 生ログが上限で切り詰められた
  When 計画の取り込みが走る
  Then 切り詰めの事実が失敗表示に現れる

Scenario: タイムアウトは文言でなく種別で分類される
  Given advisor が時間切れで殺された
  When 失敗が画面に流れる
  Then タイムアウトとして分類される(起動失敗の文言ではない)

Scenario: directive の上限は約束と一致する
  Given 上限を 1 文字だけ超える directive を送る
  When ブリーフィングを作り直す
  Then 受理されるなら切らずに届き、切るならその事実と真の上限が応答に現れる
```

## 受け入れ基準
- [x] parse 失敗と予算超過が別の失敗種別に分かれる(現在は単一 variant への畳み込み) — web の写像を `PlanParseError` の exhaustive match に(variant 追加時は嘘でなくコンパイルエラーで止まる)。読めたテキストに block がない形式問題は新種別 `plan_format`(`NoChangeBlocks`)として現れ、バイト数の嘘は出ない。`readable_text_without_change_blocks_is_a_format_problem`
- [x] ログ切り詰めフラグ(`_log_truncated`)が破棄されず、失敗表示に反映される — `read_capped` の判定を伝播: 抽出が空なら `plan_truncated_log` として切り詰めの事実を表示(temp パスは出さない)、成功時は CLI 双子と同じ `PLAN_TRUNCATION_MARKER` を保存 plan に付ける。`a_truncated_log_names_the_cut_when_the_plan_text_vanishes` / `the_saved_plan_marks_a_truncated_log_like_the_cli_twin`
- [x] timeout 分類が、エラーの種別(型)で行われる。`contains("timeout")` の照合を廃止 — headless に `RunTimeout`(deadline)と `RunInterrupted`(shutdown 中断)の型を導入し、`classify_run_error` を型駆動に。shutdown は `plan_interrupted` として中断と明示。`a_deadline_is_classified_by_type_not_by_word`("timeout" という語を含む非 deadline エラーは RunFailed に落ちる) / `a_shutdown_interrupts_the_run_instead_of_timing_out` / headless 側 `the_deadline_failure_is_typed` / `the_shutdown_failure_is_typed`
- [x] web の directive 上限と core の `DIRECTIVE_MAX_CHARS` が 1 つの定数に寄せられ、エラーメッセージが真の上限を語る — web の 2000 検証を廃止し、core 由来の 500(`DIRECTIVE_MAX_CHARS`)に統一。上限は整形後(空白圧縮後)の単行長に束縛し、エラーは "at most 500 characters" と語る。e2e で 500 境界(受理)/ 501(400+真の上限)/ 圧縮で 500 未満の長文(受理・未切断)を固定
- [x] 切り詰めが起こる設計を選んだ場合、応答に明示される(無音切断の廃止) — web は「切らない」設計を選択(超過は 400 で拒否、受理は無切断)。CLI 描画側の切る設計は維持し、既存の省略記号で明示(無音ではない)。`the_directive_limit_is_the_core_limit_and_it_binds_the_clean_form`
- [x] `docs/specs/web.md` の plan run 節に、失敗種別の一覧を追記 — 済(型駆動分類・directive 単一上限の方針も記載)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の advisor 失敗 e2e(`advisor_failure_is_a_structured_sse_error_and_no_plan`)が壊れないこと(回帰) — `cargo test` 1399 件全 Green

### 統合テスト
- 形式壊れの plan → `plan_format` 相当のコードで SSE に流れる — `readable_text_without_change_blocks_is_a_format_problem`(stub log + `run_plan_once`)
- 超過ログ → 切り詰めの事実を含む失敗 — `a_truncated_log_names_the_cut_when_the_plan_text_vanishes`、成功側は `the_saved_plan_marks_a_truncated_log_like_the_cli_twin`
- 実物の headless エラーを seam 経由で流し、timeout が正しく分類される — `the_deadline_failure_is_typed` / `the_shutdown_failure_is_typed`(実 spawn)

### 単体テスト
- 分類の純関数: headless の各エラー種別 → 画面向け種別 — `a_deadline_is_classified_by_type_not_by_word` / `a_shutdown_interrupts_the_run_instead_of_timing_out`(語 "timeout" を含む非 deadline が RunFailed に落ちる反証も同梱)
- directive 上限: 499/500/501 文字の挙動 — e2e で 500(受理)/501(400)/圧縮 499(受理・未切断)、単体は `the_directive_limit_is_the_core_limit_and_it_binds_the_clean_form`

## 実装アプローチ
- **Outside-In**: 統合テスト(実物のエラー→分類)を赤で書く
- **Red-Green-Refactor**: headless のエラーを enum に起こし、web は型で受け取る

## 見積もり
3 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 13(資源上限)が新しい失敗種別を足す。着手順は 13→14 が自然だが独立も可
- テスタビリティ: headless のエラー型化は `AdvisorLaunch` トレイトの継ぎ目で行う
- 非機能要件: 失敗表示に内部パスや秘密を含めない(既存の規約維持)

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "OverBudget" src/core/optimize_apply.rs src/web/optimize.rs | head
grep -n "contains(\"timeout\")" src/web/optimize.rs
grep -n "DIRECTIVE_MAX_CHARS" src/core/optimize.rs src/web/optimize.rs
```
- `src/web/optimize.rs:672-674` — `parse_plan` の全失敗を `OverBudget { bytes: plan.len() }` に畳む。`PlanParseError` は現在同名 variant 単独のため**偶然**整合しているが、variant が増えた瞬間に嘘のメッセージが流れる
- `src/web/optimize.rs:653` — `_log_truncated` を破棄。CLI の双子(`src/cli/handoff.rs:199-211`)はマーカーを出す
- `src/web/optimize.rs:641-647` — `contains("timeout")`。実物の文言は `src/cli/headless.rs:175` と `:642` に 2 種。pin 用テスト(`optimize.rs:1543-1561`)は自分のコピーとしか突き合わせていない
- `src/web/optimize.rs:266-273` は 2000 文字を約束し、`src/core/optimize.rs:396-401` は 500 で黙って切る。応答の `directives`(`optimize.rs:399`)は切済み版を正当値として返す

### 実装手順
1. 統合テストを赤で書く(実物のエラー経由の分類)
2. headless のエラーを型で起こし(`RunError` 系)、web の分類を型駆動に変える
3. `PlanParseError` を parse 失敗と予算超過に分ける
4. 切り詰めフラグの伝播と、directive 上限の定数統一
5. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- エラー型化で headless の公開 API が変わる。CLI 側の呼び出し(`src/cli/`)と TUI の呼び出しも同時に緑にすること
- shutdown 中断のエラーは「timeout を含まない」ことが**現在**暗黙の契約になっている。型化すればこの暗黙契約が消える(これは嬉しい)。shutdown は timeout でなく中断として分類すること
- directive の上限統一は**既存ユーザ入力への影響**がある(500 超が 400 になるか、切られなくなるか)。spec に方針を書いてから変える

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 実物エラー経由の分類テストが緑
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) — `sanitize_directive` を `collapse_directive`(無切断)+切断ラッパに分解し、web は無切断設計・CLI は切断+省略記号と責務を明示
- [x] `docs/specs/web.md` 更新済み
