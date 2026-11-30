# PBI: 実ハーネスでも計画が生成される( advisor への plan 形式の教示)

## ユーザーストーリー
Web で計画を生成する利用者として、実際のハーネスで計画生成が完走してほしい。なぜならテストのスタブでは動いていても、実在する advisor には出力形式が教えられておらず、常に empty plan で失敗するのは機能していないも同然だからだ。

## ビジネス価値
- Web の plan 機能が実運用で初めて価値を提供する。現在は parser だけが `### change` 形式を知っており、advisor は形式を教えられていないため、実ハーネスでは 100% `plan_failed: empty plan` になる。
- **実機での裏付け(2026-11-30)**: opencode の実 advisor が 266 秒・116 イベント(ツール実行のみ、テキスト 0)で終わり `empty_plan` で失敗した。形式を教えていないことに加え、「最終メッセージで本文を text として出すこと」も教えていないため、advisor はリポジトリ探索に全時間を使って回答を出さずに終わった。
- 形式の単一情報源。プロンプトの例示と parser の契約を 1 つのテストで固定し、今後の形式変更が両側で壊れることを検知できる。
- 測定方法: 実ハーネス相当の契約テスト(プロンプト内の例→parser 通過)が緑であること。

## BDD受け入れシナリオ

```gherkin
Scenario: advisor は形式の例示を受け取る
  Given headless モードで計画生成を始めた
  When ブリーフィングが advisor に渡される
  Then ブリーフィングには適用ブロックの書式(パス・ハッシュ・before/after)の例が含まれる

Scenario: 例示どおりの出力は parser を通る
  Given ブリーフィングに記載された例をそのまま出力した advisor の結果がある
  When 計画の取り込みが走る
  Then 例示のブロックは applicable として解析される

Scenario: advisor は最終メッセージでの本文出力を求められる
  Given headless モードで計画生成を始めた
  When ブリーフィングが advisor に渡される
  Then 指示は「最終の返答で適用ブロックを本文として出力すること」を含む
  And 分析はブリーフィングに含まれるため、追加の探索は最小限でよいことも伝わる

Scenario: 言語に関係なく契約はひとつ
  Given 言語が英語でも日本語でも
  When ブリーフィングが組み立てられる
  Then 形式の例示は同一で、消費されない固定文言に依存しない
```

## 受け入れ基準
- [x] headless 用の指示文に、`### change` / `sha-before:` / `--- before` / `--- after` / `--- end` の実例が含まれる — `PLAN_BLOCK_EXAMPLE`(`src/core/optimize_apply.rs`)を headless 指示に埋め込み。テスト `headless_instructions_teach_the_plan_block_shape`
- [x] 指示文が「最終メッセージで plan 本文を text として出力する」ことを明示する(headless は text パートの有無のみで readable を判定するため、ツール実行だけで終わると empty plan になる) — 同指示文に「your final message must carry the plan as plain text」と明記
- [x] 指示文が「分析は briefing に含まれる。追加探索は必要最小限」という期待を伝える(実機で 116 回のツール実行の後に本文ゼロで終わった実績がある) — 「keep further exploration minimal」を指示文に追加(同テストが固定)
- [x] 「プロンプトから例を抽出して parser に流す」契約テストが緑(プロンプト側の文言変更が parser と乖離したら赤になる) — `the_prompt_example_parses_and_cannot_apply_verbatim`(抽出例→applicable 1 件+例のパスは allowlist 外で逐語出力は適用不可)
- [x] en ランに日本語のステータス行を要求しない(要求するなら、それを消費する実装が存在する) — 消費する実装が存在しないため ja を含め要求自体を削除。`headless_instructions_do_not_demand_unconsumed_wording`(en/ja 両方で固定文言なし)
- [x] fence 行の前後空白・`### Change` のような表記ゆれは、quarantine か明示エラーのどちらかで**無音に無視されない** — near-miss ヘッダ判定 `intended_change_header` で quarantine。`plan_parser_quarantines_a_near_miss_change_header` / `plan_parser_quarantines_fence_whitespace_variants_loudly`
- [x] `docs/specs/web.md` の plan run 節に、advisor への形式契約が追記されている

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の stub advisor e2e が壊れないこと(回帰) — `cargo test` 1386 件全 Green(stub e2e 含む)

### 統合テスト
- ブリーフィング文字列から形式例を抽出し、`parse_plan` が applicable を返す(プロンプト↔parser 契約) — `the_prompt_example_parses_and_cannot_apply_verbatim`
- 表記ゆれ(`### Change`、fence 後の空白)が無音に捨てられない — near-miss/fence の 2 テスト

### 単体テスト
- 指示文組み立て: mode=headless で例示を含む / interactive で含まない — `headless_instructions_teach_the_plan_block_shape` / `interactive_instructions_do_not_teach_the_headless_block_shape`
- 指示文組み立て: 最終メッセージでの本文出力指示と「探索は最小限」の文言を headless で含む — 同上
- 言語別に例示が同一であること — 例示は言語非依存の定数 1 箇所(`PLAN_BLOCK_EXAMPLE`)で、言語差は `language_sentence_block` のみ

## 実装アプローチ
- **Outside-In**: 契約テスト(プロンプト例→parser)を赤で書き、指示文の拡充で緑にする
- **Red-Green-Refactor**: 例示は定数として 1 箇所に置き、parser の doc-comment と重複させない

## 見積もり
3 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 14(失敗表示の真実性)と隣接するが、独立に着手できる
- テスタビリティ: 例示定数を core に置き、web と parser から参照
- 非機能要件: ブリーフィング全体のバイト上限(`truncate_briefing`)で**例示が切り捨てられないこと**。例示は末尾でなく本文に置くか、切り捨て保護を入れる

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -rn "sha-before" src/ --include="*.rs" | grep -v test
grep -n "Deliver a concrete" src/core/optimize.rs
```
- `src/core/optimize.rs:349-358` — headless の指示は「concrete, prioritized action plan」という散文依頼のみで、形式は教えていない
- `src/core/optimize_apply.rs:447,474,490-524` — parser だけが形式を知る。fence 行は trim なし完全一致、`### Change` は quarantine されず無音に無視
- `src/core/optimize.rs:353-358` — en ランにも日本語のステータス行を冒頭に要求。これを parse するコードはリポジトリに存在しない
- 実機での失敗例(2026-11-30): opencode 実 advisor が 266 秒・116 イベント(`step-start`/`shell`/`step-finish` のみ)で text 0 のまま終了 → `EmptyPlan`(`src/web/optimize.rs:473`)。headless は text パートの有無(`readable`)だけで判定する(`src/cli/headless.rs:536-551`)ため、ツール実行だけで終わった advisor は何も残さない

### 実装手順
1. 契約テストを赤で書く(現行プロンプトからは例が抽出できない)
2. 形式例の定数を core に置き、headless 指示文に組み込む
3. 日本語ステータス行の扱いを決める(en では要求しない、が既定案)。doc(`optimize_apply.rs` 冒頭)と実装の矛盾を解消する
4. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- 例示をプロンプトに入れると advisor が**例そのものを出力してしまう**ことがある。例のパスには明らかに架空の値(例: `/absolute/path/to/config.json`)を使い、parser はそれを quarantine する分岐で受けること
- 例示を briefing の末尾に置くと `truncate_briefing` で消える。配置と上限の相互作用を必ずテストすること
- 形式を教えても advisor がツール実行に全時間を使い、本文を出さずに終わることがある(2026-11-30 の実機で発生)。「最終メッセージで本文を出せ」「探索は最小限」の文言は装飾ではなく、text パートが一度も来ないと empty plan になる仕様への対処
- interactive モードの文言は対象外。headless の契約だけを変える

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 契約テスト(プロンプト例→parser)が追加され緑
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) — 例示を `PLAN_BLOCK_EXAMPLE` 定数 1 箇所に集約し、parser の doc-comment は定数参照に統一
- [x] `docs/specs/web.md` 更新済み
