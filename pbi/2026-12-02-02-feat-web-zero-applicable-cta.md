# PBI: 適用可能ゼロのプランを deselect-all と区別する

## ユーザーストーリー
Web ダッシュボードの開発者として、自動適用できる変更が 1 つもないプランを開いたとき、「適用する変更を選ぶ」CTA が空の変更リストへの無音 no-op として出ないでほしい。なぜなら、押しても何も起きない CTA は PBI 05 が作ったガイド導線全体への信頼を損なうから。

## ビジネス価値
- CTA が常に「押したら何かが起きる」ことを保てる（PBI 05 の導線品質を、プラン全件 proposal-only のケースでも維持）
- 測定: zero-applicable プランで select_changes が出ないこと、deselect-all では今まで通り出ることが spec 13 の純粋テーブルで固定される

## 背景（2026-12-02 継続 13 Minor 台帳・最終レビュー CAN-WAIT 7 の筆頭より）
- PBI 05 は planned ＋ tab=optimize ＋ `selectedCount === 0` で `select_changes` を返す。プランの `applicable` が空のとき `opt.selected` も空（app.js が applicable で選択を初期化する）なので同じ CTA になるが、変更リストには `.opt-change` カードが 1 つも描画されない。`selectChanges()` は rAF 内で first が見つからなければ黙って return する（workflow.js のガード済み no-op nav）。ユーザーには「押しても無反応な CTA」に見える
- 台帳の記録: "zero-applicable plan indistinguishable from deselect-all (guarded no-op nav; follow-up idea: applicableCount input into nextStep)". 本 PBI はその起票で、緊急性は主張しない（レビュー判定 CAN-WAIT）
- 適用可能ゼロは現実に起きる: プラン解析（`optimize_apply.rs` の `ParsedPlan`）は `applicable` と proposal-only を分け、ブロックが全部 proposal-only（人間レビュー専用）なら `applicable` は空になる。Rust 側に `apply_prompt_covers_a_plan_with_no_applicable_steps` テストが存在する＝サーバはこの形状を想定済み

## BDD受け入れシナリオ

```gherkin
Scenario: 適用可能ゼロのプランで選択 CTA を出さない
  Given 表示中のプランの applicable が空である
  When Optimize タブで CTA を導出する
  Then CTA は select_changes にならない
  And 空の変更リストへのナビゲーションが発生しない

Scenario: deselect-all は今まで通り select_changes
  Given applicable を 1 つ以上持つプランで
  When 全チェックを外す
  Then CTA は select_changes のままである

Scenario: applicableCount が来ない呼び出しは壊れない
  Given applicableCount を渡さない既存の呼び出し元（dryRun プレビューモーダル等）がある
  When CTA を導出する
  Then PBI 05 以前と同一の挙動である
```

## 受け入れ基準
- [ ] `nextStep` の入力に `applicableCount`（プランの `applicable.length`）が増え、在否の扱いが `selectedCount` と同型（undefined は legacy、明示値のみ特殊化）である
- [ ] zero-applicable プランの planned 状態で `select_changes` を返さない（返す先は実装時に決めて記録する。押した先が空になる選択肢は不可）
- [ ] `selectChanges()` の no-op ガードが、zero-applicable では CTA 自体が出ないことで実質到達不能になる
- [ ] spec 13 の純粋テーブルに行を追加する（zero-applicable / deselect-all / absent-applicableCount の 3 行）
- [ ] アセット変更のため `cargo test` も回す（`.claude/rules/embedded-assets.md`）
- [ ] docs/specs/web.md の CTA 記述を更新する（新規行に CP932 外文字なし）

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 可能なら spec 14 の `route.fetch` 合成注入パターンを `/api/optimize/plan` 結果に適用し、zero-applicable プランの round trip を 1 行追加する。合成が困難な場合は spec 13 純粋テーブル＋既存 round trip で代替し、判断を実装レポートに記録する

### 統合テスト
- spec 13 の nextStep テーブル駆動（page.evaluate）に 3 行を追加。リポジトリに JS 単体ランナーはないため、純粋関数はこの形が標準

### 単体テスト
- なし（`nextStep` は純粋関数で、上記テーブルが単体相当）

## 実装アプローチ
- **Red-Green-Refactor**: red は spec 13 に zero-applicable 行を追加し、現行だと `select_changes` になることを示す
- **Outside-In**: 見える振る舞い（CTA の有無と押した結果）→ nextStep 純粋テーブル → i18n パリティ → spec 更新

## 見積もり
2

## 技術的考慮事項
- 依存関係: なし。PBI 05 は完了済み。`applicable` は `state.optimize.result.applicable` としてフロントに既にある（app.js が使用中）。追加データの取得は不要
- selectedCount との対称性: undefined は「呼び出し元が古い／モーダル」で legacy 挙動、明示 0 だけが特殊化。PBI 05 と同じ契約
- テスタビリティ: `nextStep` は純粋関数なので、入力追加はテーブル行の追加で足りる
- 新 i18n キーを出す場合: i18n.js en/ja への追加と、assets.rs の next. ファミリー dead-key リストへの登録（`f65d21e` と同型の事故クラス）がセット。web-check のパリティゲートを通っても Rust 側ゲートで落ちる点に注意（規約ファイル参照）

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
grep -rn "applicableCount" src/ e2e/ ; grep -n "selectedCount" src/web/assets/guide.js src/web/assets/workflow.js
```
2026-12-02 時点で `applicableCount` は未実装（grep 0 件を確認済み）。`nextStep` の入力は `{ status, blocked, configError, tab, selectedCount }`（guide.js の doc comment 参照）。

### 実装手順
1. red: spec 13 テーブルに zero-applicable 行を追加し、現行では `select_changes` になることを示す
2. guide.js: `nextId` の planned 分岐で `applicableCount === 0` を先に判定する。undefined なら `selectedCount` のみで判定（legacy 保持）
3. workflow.js: `currentNextStep` が `applicableCount: (opt.result && opt.result.applicable || []).length` を渡す（planned は hasPlanResult 前提なので result は在る）
4. 戻り先を決める: 既定案は `review_plan`（tab=optimize では inline）か、押し先が実在する新 id。空リストへの nav は不可
5. spec 13 行追加、web-check、cargo test、E2E spec 13 を回す
6. docs/specs/web.md の CTA 表を更新する

### 落とし穴
- dryRun プレビューモーダルは planned で開くことがある（spec 13 に明示行あり）。モーダル内の早期 return と checkbox 不変の挙動を壊さない
- zero-applicable のとき `opt.selected` は常に空（app.js が applicable で初期化）。`selectedCount === 0` だけでは 2 ケースを区別できないのが本件の根拠
- `.opt-change` カードは applicable から描画されるため、applicable 空ならマーク対象が存在しない
- `page.evaluate` 内の動的 import は TS2307 になる。非リテラル変数パターン（spec 13 の 2026-12-01 修正）を守る。tsc ゲート（2026-12-02-01 完了後）が拾うはずだが、頼らない
- spec 追記行に em dash を入れない（CP932 docs 規約）

## Definition of Done
- [ ] 全BDDシナリオが spec 13 テーブル（＋可能なら round trip）で実装されパスする
- [ ] コードレビュー完了
- [ ] リファクタリング完了（グリーン後）
- [ ] `cargo test` パス（アセット変更のため）
- [ ] docs/specs/web.md 更新済み
