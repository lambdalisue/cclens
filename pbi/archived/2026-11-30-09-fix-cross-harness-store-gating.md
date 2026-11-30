# PBI: ハーネス切替が他人のストアを読み書きしない

## ユーザーストーリー
複数ハーネスの設定を分析する利用者として、画面でハーネスを切り替えたときに、切替先の解析が必ず切替先自身のストアに対して行われる。なぜなら config.toml に `db` を書いた利用者がハーネスを切り替えただけで、既定ハーネスのストアが汚染され、以後の画面が壊れるのは受け入れがたいからだ。

## ビジネス価値
- データの完全性。現在は analyze と plan の 2 経路だけ `config_db` を無条件に適用し、kilocode の解析が claude のストアパスに向かい得る。`OpenMode::ReadWrite` はファイルを作るため、存在しなければ作られ、以後 claude 側の全エンドポイントが guard 違反で 500 になる。
- 修復コストの回避。一度作られた誤ストアは利用者には消し方が分からない。
- 測定方法: config.toml に `db` がある状態での全ハーネス操作が、自分のストアだけに触れることをテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: 切替先の解析は切替先のストアに向かう
  Given config.toml に db が設定され、既定ハーネスとは別のハーネスを選んでいる
  When そのハーネスで解析を実行する
  Then 解析は切替先ハーネス自身のストアに対して行われ、config の db パスには触れない

Scenario: 切替先のストアが存在しなければ明示的に不在を返す
  Given config.toml に db が設定され、切替先ハーネスのストアが存在しない
  When そのハーネスで解析を実行する
  Then ストア不在の応答が返り、ファイルは作られない

Scenario: 計画生成も同じ境界に従う
  Given config.toml に db が設定され、切替先ハーネスを選んでいる
  When 計画生成を実行する
  Then 解析と同じストア解決の規約に従う
```

## 受け入れ基準
- [x] analyze と plan のストア解決が、既存の `open_store_for_harness` / `open_readonly_store` と同じゲート(harness が既定と一致するときだけ config_db)を通る (ゲートを `web::config_db_for_harness` に集約し 4 経路すべてから呼ぶように変更。`config_db_applies_only_to_the_default_harness` 緑)
- [x] config.toml に `db` がある状態で、非既定ハーネスの操作が config の db パスを一度も開かないことをテストで固定 (`integration_config_db_never_leaks_into_a_switched_harness_analyze` / `..._plan` 緑。旧実装では双方 202+ジョブ起動で赤を確認。analyze は自身のストア不在時に `404 store_not_found` で止め ReadWrite 具現化を遮断)
- [x] 既定ハーネスの挙動は変わらない(回帰) (web_dashboard 23 / web_optimize_api 16 / 全 46 スイート緑。既定ハーネスの config db ブートストラップと explicit_db 優先順位は変更なし)
- [x] `docs/specs/web.md` のストア解決節に、`config_db` の適用条件が追記されている (Configured `db` gates to the default harness 節)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の dashboard/optimize e2e が壊れないこと(回帰)

### 統合テスト
- `db` 付き config で非既定ハーネスの analyze → 切替先のストア不在応答、config パスのファイルは作られない
- 同条件の plan → 同じ規約

### 単体テスト
- ストア解決の分岐: harness==既定 / !=既定 × config_db あり/なし × explicit_db あり/なし

## 実装アプローチ
- **Outside-In**: 統合テストを赤で書き、2 経路の解決呼び出しを共通ヘルパに置き換えて緑にする
- **Red-Green-Refactor**: 「config_db を渡してよいか」の判定を 1 関数に集約し、4 経路から使う

## 見積もり
2 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: 解決ヘルパは `WebState` から純粋引数だけを受ける形にする
- 非機能要件: 誤って作られたストアのクリーンアップは対象外(別途)

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "config_db" src/web/api.rs src/web/optimize.rs
```
- `src/web/api.rs:958-962`(analyze)と `src/web/optimize.rs:737-744`(plan) — `state.config_db` を無条件に `resolve_frozen_path` へ渡す
- `src/web/api.rs:249-251` と `src/web/optimize.rs:145-147` — 同じファイル内の既存 2 経路は `harness == state.default_harness` でゲート済み。この 4 経路の不一致が本体
- `src/session.rs:118-123` — `db.or_else(config_db)` の優先順位

### 実装手順
1. 統合テストを赤で書く(db 付き config + 非既定ハーネス → 不在応答、ファイル非作成)
2. ゲート判定を 1 関数に集約し、4 経路すべてから呼ぶ
3. 既定ハーネスの回帰テストが緑であることを確認
4. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- `--frozen` のときの解決(`resolve_frozen_path` の frozen 版)も同じ経路を通る。frozen 側のテストも更新漏れなく
- ゲートを「既定と一致」と「config_db が None」の合成で書くと、explicit_db との優先順位を壊しやすい。既存テストの期待値を先に読むこと

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする (切替先ストアへ向かう/不在を明示返答/計画も同一規約の 3 シナリオを 2 統合テスト+1 単体テストで固定)
- [x] 統合テストが追加され緑 (web_dashboard に 2 件追加、旧実装で赤→修正後緑を確認)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) (ゲート判定を 1 関数に集約し、呼び出し側は純粋引数のみを受ける形に。explicit_db の優先順位はゲート外に保持)
- [x] `docs/specs/web.md` 更新済み (同じコミットで追記)
