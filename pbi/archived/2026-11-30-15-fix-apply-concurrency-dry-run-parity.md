# PBI: 適用は同時実行でも一貫し、dry-run は本番と同じ判定をする

## ユーザーストーリー
設定の適用を行う利用者として、複数のタブや遅いネットワークでボタンを押し違えても、適用の結果が「ひとつの整合したトランザクション」として振る舞う。また dry-run で確認してから本番に進んだとき、本番でだけ新しい拒否に出会わない。なぜなら「確認したのに失敗する」のは、確認という行為そのものへの不信になるからだ。

## ビジネス価値
- 並行適用の整合。現在は apply と rollback に相互排除がなく、4 ワーカーの下で同時実行できる。同一バッチの 2 apply は双方「成功+自前の世代」を返し、後発が勝って先発の世代記録が現実と食い違う。rollback の復元も途中失敗で半分だけ戻る。
- dry-run と本番の同一判定。現在は dry-run が本番の拒否ラダー(duplicate → not_allowed → unreadable → TOCTOU)を順番ごと手写ししている。本番側に拒否を 1 つ足すと、dry-run は `would_apply` を返して本番だけ失敗する。
- 測定方法: 同時適用での世代整合、拒否マトリクスでの dry-run/本番の一致をテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: 同じ対象への同時適用はひとつしか成功しない
  Given 同じパスと同じ期待ハッシュを持つ適用要求が 2 つ届く
  When ほぼ同時に処理される
  Then 書き込みは逐次化され、成功した世代の記録はディスクの現実と一致する

Scenario: 適用中の rollback は書き込みの途中に入り込まない
  Given 適用が進行している
  When rollback を要求する
  Then 適用の完了を待つか、明示的な拒否になって、記録と現実が合わない中途状態を作らない

Scenario: 復元の途中失敗は中途半端に終わらない
  Given rollback の途中で 1 項目の復元が失敗する
  When rollback が終わる
  Then 失敗した項目までの復元が巻き戻され、世代記録の意味とディスクが一致する

Scenario: dry-run の判定は本番と同じ源から来る
  Given 拒否になる条件(重複・境界外・読めない・ハッシュ不一致)を様々に混ぜた要求がある
  When dry-run と本番を同じ入力で回す
  Then 両者は同じ拒否の種類を同じ順序で返す
```

## 受け入れ基準
- [x] apply と rollback が同一の相互排除下で動く(プロセス内で十分。ファイルロックは対象外と明記) [`mutation_lock()` を `apply_selected`/`rollback_generation` の本体全体で取得(`src/web/optimize_transact.rs`)。spec に「in-process locking is the whole scope; cross-process file locking is out of scope」と明記]
- [x] rollback の復元は、失敗時に既復元分を巻き戻す(apply 側の逆順ロールバックと対称) [`current_of` に復元直前のバイト+モードを記録し、復元失敗時に逆順で `atomic_write_with_mode`/削除で巻き戻し。巻き戻し自体の失敗は新設 `RollbackError::UnwindFailed`(`500`、`map_rollback_error` に追加)]
- [x] dry-run の拒否判定が本番と同一の関数を呼ぶ(手写しの廃止) [`check_refusals` 共通化+`dry_run_apply` 新設。`handle_apply` の dry-run 分岐の手写し 4 段(`optimize.rs` ~1030-1075)を削除し `dry_run_apply`+`map_apply_error` に一本化]
- [x] 拒否マトリクスの property/表駆動テストで、dry-run と本番の一致を固定 [`refusal_ladder_orders_the_checks`(ラダー優先位 6 ケース表駆動)、`dry_run_matches_production_across_the_refusal_matrix`(7 シナリオで拒否種別一致)、`concurrent_applies_to_one_target_leave_one_consistent_generation`(バリア同期 2 スレッド、成功 1 件+勝者世代 after_sha256==ディスク)、`rollback_concurrent_with_apply_stays_record_consistent`、`a_failed_restore_rolls_the_already_restored_entries_back`]
- [x] `docs/specs/web.md` の適用節に、逐次化と dry-run=本番の規約を追記 [Action Endpoints 節の Slice 4 Task 2 段落に逐次化・共通ラダー・巻き戻しを追記し、apply/rollback の誤り対応記述に dry_run の同一判定を追記]

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の apply/rollback e2e が壊れないこと(回帰)

### 統合テスト
- 2 スレッド同時 apply → 成功 1 件、もう一方は衝突または逐次化後の整合的結果
- rollback 途中失敗(読めない対象を仕込む)→ 巻き戻し確認
- 拒否マトリクス: dry-run と本番の応答コード一致

### 単体テスト
- 拒否ラダー関数: 入力の組合せ → 拒否種別(dry-run/本番共通の 1 関数を直接テスト)

## 実装アプローチ
- **Outside-In**: 拒否マトリクスの一致テストを赤で書き、共通判定関数の切り出しで緑にする
- **Red-Green-Refactor**: 相互排除は `WebState` の 1 Mutex から始め、必要なら JobManager に寄せる

## 見積もり
5 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 12(ジョブ終端)と排他の枠組みを共有し得る。独立着手可
- テスタビリティ: 同時テストはバリア同期で窓を開く。 フレークを避けるため逐次化の観測は「世代記録とディスクの一致」で行う
- 非機能要件: データ消失は現行設計で防がれている(sha ゲート)。この PBI は整合と一致性が対象

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "pub(crate) fn apply_selected\|fn restore_generation\|RestoreFailed" src/web/optimize_transact.rs
grep -n "dry_run" src/web/optimize.rs | head
```
- `src/web/optimize.rs:986-1119`(apply)、`:1169-1237`(rollback) ― ロックなし。`server.rs:29` の 4 ワーカーで並行実行可能
- `src/web/optimize.rs:1030-1075` ― dry-run が `src/web/optimize_transact.rs:374-424` の 4 段拒否を順番ごと再実装
- `src/web/optimize_transact.rs:566-584` ― rollback は `RestoreFailed` で即 return、済み分の巻き戻しなし(apply 側の `:467-489` は逆順ロールバックあり、非対称)
- 復元済み項目は以後 `ExternallyModified` に弾かれ confirm で回収可能 ― 現行の緩和策。PBI ではこれを**保証に変える**

### 実装手順
1. 拒否ラダーを transact の共通関数に切り出し、dry-run から呼ぶ(手写し廃止)
2. 拒否マトリクスの一致テストを緑にする
3. apply/rollback の相互排除を導入(WebState の Mutex)
4. rollback の巻き戻しを実装(apply と対称に)
5. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- 相互排除は**適用単位**で取る。ストア読み取りまで含めて広げると、分析中の apply が止まる
- 巻き戻し自体が失敗し得る(ディスク障害)。そのときの状態は「世代記録に不一致フラグを残す」まで。無限の保証を宣言しない
- dry-run と本番で見え方が違う値(エラーコードは同じ、ボディは差し替え)を壊さないこと。既存 e2e の期待値を先に読む

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする [同時 apply=1 成功+記録一致 / apply×rollback 競合 / 復元巻き戻し / dry-run マトリクス一致を `src/web/optimize_transact.rs` の `mod tests` で実装]
- [x] 同時実行・巻き戻し・拒否マトリクスのテストが緑 [`cargo test` 1344 passed(45 suites)、`cargo fmt --check` 0、`cargo clippy --all-targets --all-features -- -D warnings` 0]
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) [ラダー共通化・`LadderResult` 型エイリアス・pending 変換の前倒しで重複排除]
- [x] `docs/specs/web.md` 更新済み
