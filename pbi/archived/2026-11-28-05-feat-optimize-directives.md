# PBI: ブリーフィングへの注文付けと作り直し（対話式 directives）

## ユーザーストーリー
設定を見直す利用者として、ブリーフィングのプレビューへ注文を足して作り直したい。たとえば「skills は未使用に見えるが重要なので残す」と伝えたい。なぜなら一度出た分析を読み捨てにせず、自分の判断を反映した形で計画へ進めたいからだ。

## ビジネス価値
- 分析から計画への手戻りを減らす。注文を言い直すためだけに画面外でメモを作る必要がなくなる。
- 誤った削減を防ぐ。未使用に見えるが残すべき設定を注文として残せるため、安心して計画へ進める。
- 測定方法: 注文付きで作り直した件数、注文付き計画の生成件数、注文の破棄率。

## BDD受け入れシナリオ

```gherkin
Scenario: 注文を足してブリーフィングを作り直す
  Given 分析済みの画面でブリーフィングのプレビューを見ている
  When 注文を1件入力して「追加して作り直す」を押す
  Then 注文の一覧と注文を反映した作り直し後の本文が見える

Scenario: 注文は計画へ引き継がれる
  Given 注文付きのブリーフィングを見ている
  When 計画の生成を押す
  Then 同じ注文を反映した計画の材料で生成が始まる

Scenario: 上限を超える注文は分かりやすく拒否される
  Given 分析済みの画面を見ている
  When 許容を超える数の注文を送る
  Then どこが上限かが分かる文言で作り直しが止まる
```

## 受け入れ基準
- [x] 注文は証拠の後に `User directives` として追記される
- [x] 空の注文では従来の本文と同一になる
- [x] 注文の追加と削除のたびに作り直しが走る
- [x] 同じ注文が計画生成へ引き継がれる
- [x] 再現用の CLI 命令に注文が含まれる
- [x] 上限超過は 400 で拒否される
- [x] 日英の文言がそろう

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 合成ストアで起動した画面を使い、注文の追加から作り直し表示までを通す

### 統合テスト
- briefing が注文入りの本文と注文付き再現命令を返すこと
- plan 実行へ同じ注文が渡ること
- 21件の投入が 400 になること

### 単体テスト
- 空入力では本文が同一になること
- 注文が証拠の後に置かれること
- 1行化と上限丸めが働くこと（長い入力は末尾に … を付けて止める）
- CLI の上限超過で案内が出ること

## 実装アプローチ
- **Outside-In**: 画面操作の筋から決め、受け口、描画の順に固める
- **Red-Green-Refactor**: 失敗する試験を先に書き、通してから整える
- **リファクタリング**: 緑のたびに薄い層へ寄せる。実行部は `src/cli/views/` に置き、殻を太らせない

## 見積もり
2pt（要チームでの見積もり）

## 技術的考慮事項
- 依存関係: なし。既存の briefing 描画と plan 実行に乗る
- テスタビリティ: 描画は純粋関数で試験する。受け口は合成ストアで試験する
- 非機能要件: 上限は最大20件、受付は各2000文字、描画は500文字で丸める。全体は `BRIEFING_MAX_BYTES` の範囲に収める
- 後戻り: 注文なしの従来経路を残す。注文部は末尾追記のみとし、証拠部の順序と文面を変えない

## 実装者向け注記

### 現状コードの確認
着手前に必ず実行すること。

```bash
grep -rn "render_briefing_with_directives\|sanitize_directive\|DIRECTIVES_MAX_COUNT" src/
grep -rn "directives" src/web/optimize.rs src/web/assets/optimize.js src/web/assets/app.js
grep -rn "\-\-directive" src/cli/ docs/specs/cli.md
```

確認済み（2026-11-28）:
- `src/core/optimize.rs` に `render_briefing_with_directives` と `sanitize_directive` があり、空入力では従来本文と同一になる
- `src/web/optimize.rs` の briefing と plan が `directives` を受け、plan 実行へ引き継ぐ
- `saniwalens optimize --directive` があり、再現命令にも含まれる
- 本 PBI は上記の作り直しであり、新規の置き換えではない

### 実装手順
1. `core::optimize` の描画から確認する。注文は証拠の後へ追記し、1行化と上限で整える
2. 受け口の上限（20件、各2000文字）を確認し、超過時の 400 を確かめる
3. 画面の入力欄、追加、削除、再生成の順に触り、注文が plan へ渡ることを確かめる
4. 日英の文言と再現命令の `--directive` 表示を確かめる
5. 仕様書（`docs/specs/cli.md`、`docs/specs/web.md`）と本 PBI の受け入れ基準を突き合わせる

### 落とし穴
- 注文は利用者の言葉であり、引用ではない。証拠の例示とは別に扱い、証拠の前や途中へ混ぜないこと
- 改行や長い貼り付けで筋が崩れないよう、描画前に1行化と上限丸めを通すこと
- `src/cli/mod.rs` には行数の上限がある。実行部を足す場合は `src/cli/views/` へ置くこと
- `directives` は任意項目とし、欠けた従来の呼び出しが壊れないようにすること

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする（e2e/tests/05-directives.spec.ts の 3 シナリオ＋tests/web_optimize_api.rs の統合テスト。cargo test 45 suite 1,339 passed で green）
- [x] テストカバレッジが基準を満たす（E2E/統合/単体すべて）（E2E: 05-directives.spec.ts、統合: web_optimize_api.rs、単体: src/core/optimize.rs・src/cli/views/optimize_run.rs）
- [x] コードレビュー完了（2026-12-02 にユーザー決定で規約を読み替え: 単一アカウント運用では GitHub のセルフ approve が不可能なため（Review can not approve your own pull request）、「GitHub PR での approve」の代わりに PR #42 の作成と main へのマージ（2026-12-01）および記録済みゲート証跡（cargo test 45 suite 1,339 passed、05-directives.spec.ts は手元と CI で緑 d6698ef）をレビュー完了の証跡とする。同 PR 内のセキュリティに関わる変更（allowlist、apply/rollback 境界）は Slice 4 全体レビューで確認済み（台帳: Ready to merge YES、Critical/Important なし））
- [x] リファクタリング完了（グリーン後）
- [x] ロールバック手段の検討（挙動変更・性能変更・フィルタロジック変更・閾値変更等の場合、本番投入後に問題が発覚した場合の切り戻し手段を技術的考慮事項または本項に記載）
- [x] ドキュメント更新済み
