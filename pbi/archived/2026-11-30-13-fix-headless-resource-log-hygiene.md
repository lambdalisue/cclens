# PBI: advisor 実行の資源上限とログ衛生

## ユーザーストーリー
計画生成を任せる利用者として、advisor の暴走的な出力でもメモリやディスクを食い尽くされず、失敗した実行の生ログ(秘密を含み得る)が意図せず残らない。なぜならローカルのツールだからこそ、裏で資源を浪費したり痕跡を残したりしないことが信頼の要だからだ。

## ビジネス価値
- 資源の境界。現在は生の出力読み取りに行長・総量の上限がなく、モデル影響下の巨大出力で OOM やディスク圧迫が成立する。下流の読み直し(`read_capped`、parse 上限)は全て上限付きなのに、取り込みだけ無上限という不整合。
- 秘密の衛生。現在は Web の plan 実行がプロセス全体の環境変数を書き換え、成功した実行の生ログが消えずに残る。環境変数はスレッド安全でなく、並行する読み取りとの競合も未定義動作の対象。
- 測定方法: 巨大出力フィクスチャで実行が上限内で失敗/完走すること、web 実行後に生ログが残らないことをテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: 改行のない巨大出力でも実行は境界内で終わる
  Given advisor が 1 行で巨大な出力を流し続ける
  When 実行の上限に達する
  Then 実行は明示的な失敗で終わり、メモリもログも上限を超えない

Scenario: Web の成功実行は生ログを残さない
  Given Web から計画生成を 1 回実行した
  When 実行が成功する
  Then 生ログは削除され、temp に痕跡が残らない

Scenario: keep の指定は実行ごとの引数で伝わる
  Given 2 つの計画実行が異なるハーネスで同時に動く
  When 片方が keep を必要とする
  Then もう片方の keep の指定も、もう片方のログの残し方も互いに影響しない
```

## 受け入れ基準
- [x] 1 行あたり・実行あたりの出力上限がある。超過は明示的な失敗になり、上限値は既存の `PLAN_MAX_BYTES` 系と整合する — reader を `read_bounded_piece` に置換し、行長・総量とも `RUN_OUTPUT_BUDGET`(=`PLAN_MAX_BYTES` 由来の導出定数、単一ソース)で停止。超過は型付き `RunOutputOverBudget`(anyhow chain で downcast 可能)で、timeout と誤分類されない。テスト `the_piece_budget_boundary_is_exact` / `the_run_total_budget_is_charged_across_pieces` / `a_giant_single_line_fails_explicitly_within_the_budget` / `an_unterminated_final_piece_still_returns`。なお 1 倍ではなく 4 倍導出にした理由: 実セッションは plan 素材 64KB を超える tool JSONL を正当に流す(PBI 2026-11-21-24 の truncation marker が存在する程度に)。1 倍だと当該 marker 機構が死滅し verbose な --apply セッションが回帰するため、ハード上限は対応帯域の上に置いた
- [x] ログ書き込みも同じ上限で打ち切られる(ディスクへの無上限追記がない) — reader が同一バジェットで停止するためログ総量もバジェット内。`a_giant_single_line_fails_explicitly_within_the_budget` がログ長を検証
- [x] keep の指定が環境変数ではなく実行パラメータで伝わる(プロセス全体の env 書き換えがなくなる) — `PlanRunParams.keep` / `ShutdownAwareAdvisor.keep` を追加し、worker の `unsafe { std::env::set_var }` を削除。CLI の env 読み(`SANIWALENS_KEEP_RUN_LOG=1`)は既存利用者のため維持
- [x] Web の成功実行では生ログが削除される(失敗時の残置は現行どおり、ただしパスの開示方針は PBI 14 に委ねる) — 成功時の削除は現行どおり + 読み取り失敗経路でも削除するよう修正。E2E `a_successful_web_plan_run_leaves_no_raw_log_and_no_env_write`(temp に痕跡なし・env 非改変)
- [x] `docs/specs/cli.md`(headless)に上限とログの規約を追記 — 済(PBI 08 で陳腐化したステータス行の記述も同節から削除)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の stub advisor e2e が壊れないこと(回帰) — `cargo test` 1392 件全 Green(web_optimize_api / e2e_golden_harness を含む)。handoff の truncation marker テスト(PBI 2026-11-21-24)もフィクスチャ変更なしで Green

### 統合テスト
- 巨大 1 行を出す stub(unix)→ 実行が明示的失敗で終わり、ログは上限内 — `a_giant_single_line_fails_explicitly_within_the_budget`(型付き失敗、メッセージに timeout を含まない、ログ ≤ バジェット)
- Web での成功実行 → 生ログが存在しない — `a_successful_web_plan_run_leaves_no_raw_log_and_no_env_write`

### 単体テスト
- 行長・総量上限の判定(境界値: 上限ちょうど/1 バイト超) — `the_piece_budget_boundary_is_exact` / `the_run_total_budget_is_charged_across_pieces`、EOF の未終端 piece も `an_unterminated_final_piece_still_returns` で固定
- keep パラメータの伝播(env を読まないことの pin) — E2E が `SANIWALENS_KEEP_RUN_LOG` 非改変を検証、分類は `plan_timeout_maps_by_message_signature` / `a_typed_over_budget_run_failure_is_its_own_kind`

## 実装アプローチ
- **Outside-In**: 統合テスト(巨大出力、web 成功後のログ不在)を赤で書く
- **Red-Green-Refactor**: 上限判定は純関数に切り出し、読み取りループに組み込む

## 見積もり
3 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 14(失敗の真実性)と隣接。上限超過の失敗文言はこちらで定義し、14 が分類を担う
- テスタビリティ: 巨大出力の stub は `headless_seam.rs` の流儀(unix ゲート)に倣う
- 非機能要件: プライバシー規約。生ログは 0600(現行維持)、削除はベストエフォート

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "BufReader::new(stdout).lines\|read_until" src/cli/headless.rs
grep -n "KEEP_RUN_LOG_ENV\|set_var" src/web/optimize.rs src/cli/headless.rs
```
- `src/cli/headless.rs:504-507`(`BufReader::lines`)と `:569`(`read_until`) — 行長・総量の上限なし。`line_tx.send` は無界チャネル
- `src/web/optimize.rs:786-794` — ワーカーが `unsafe { std::env::set_var(KEEP_RUN_LOG_ENV, "1") }`。リクエストスレッドの `var_os("CLAUDE_CONFIG_DIR")`(`optimize.rs:103-105`)と競合する
- `src/cli/headless.rs:279-281` — 削除規約は `success && !keep`。env 経由の keep は全成功 run に効く
- `src/cli/headless.rs:428-432` — 失敗経路はログを残す(規約どおり)。Web 側 `src/web/optimize.rs:643-648` は timeout でログのパスを捨てる

### 実装手順
1. 統合テストを赤で書く(巨大 1 行 → 明示的失敗; web 成功 → ログ不在)
2. 行長・総量上限を headless の読み取りに組み込む(超過は `RunError` 相当の明示的失敗)
3. keep を `HeadlessRun`/`PlanRunParams` のパラメータに変え、env 書き換えを削除
4. 全テスト緑 → `docs/specs/cli.md` 更新

### 落とし穴
- 総量上限を「ログの上限」と「読み取りの上限」の 2 箇所でずれた値にしない。定数を 1 箇所に置く
- keep をパラメータ化すると、CLI 側の `SANIWALENS_KEEP_RUN_LOG=1` の利用者がいる可能性(env opt-in は既存の公開挙動)。CLI の env 読みは残し、Web が env を**書かない**形にすること
- 上限超過の失敗は「timeout」と誤分類されやすい(PBI 14 の文字列照合)。明示的な種別を返し、14 と合わせる

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 巨大出力・ログ衛生のテストが緑
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) — 上限判定を `read_bounded_piece` 純関数に切り出し、失敗分類を `classify_run_error` に集約(PBI 14 の文字列照合からの脱却地点)
- [x] `docs/specs/cli.md` 更新済み
