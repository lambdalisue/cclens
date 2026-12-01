# PBI: agedRunningAnalyze に /api/meta の不変条件を前提として明記する

## ユーザーストーリー
このリポジトリの保守担当者として、`agedRunningAnalyze` の「再取得で `null` が返るのは完了の一意な意味であり、終端ジョブを aged 済みと誤認する競合は起き得ない」という前提が、コードの注記として読める状態であってほしい。なぜなら、レビューでこの競合が疑われた際に、サーバ実装を掘り返さず安全判断できるから。

## ビジネス価値
- 未来の読者が「/api/meta が完了済みジョブを一瞬返す可能性」を検討するコストをゼロにする（サーバ側の不変条件とそれを守る単体テストへの参照付きで）
- 測定: `e2e/helpers/progress.ts` の doc comment に不変条件と根拠（jobs.rs の finish/remove・単体テスト名）が書かれていること

## 背景（2026-12-01 の /code-review より、Minor 2）
- レビューでは「/api/meta が終端エントリを一瞬残す実装だった場合、完了済みジョブが aged として返り得る」競合が Minor として指摘された（次の attempt で自己修復するが、join 側の失敗が分かりにくくなる）
- 実態確認の結果、競合は構造的に起き得ない:
  - `src/web/jobs.rs` の `running_job()` は `in_flight` のみを読む
  - `finish()` は同一ロック内で `in_flight` から原子除去する
  - 単体テスト `running_job_names_the_guard_holder_until_it_finishes` が finish 後 `None` を保証する
- つまりコード変更は不要で、前提の明記のみが deliverable

## BDD受け入れシナリオ

```gherkin
Scenario: 前提が注記から読める
  Given progress.ts を開いた保守担当者が agedRunningAnalyze の再取得ループを読んでいる
  When  doc comment を読む
  Then  「running_jobs に終端ジョブは現れない」ことと、その根拠（jobs.rs の不変条件と単体テスト名）が書かれている

Scenario: 前提の破壊は既存テストで検知される
  Given 未来の変更で /api/meta が完了済みジョブを返すようになった
  When  jobs.rs の既存単体テストが走る
  Then  running_job_names_the_guard_holder_until_it_finishes が失敗して検知される
```

## 受け入れ基準
- [x] progress.ts の `agedRunningAnalyze` doc comment に不変条件と根拠が明記されている
- [x] コードの振る舞いは 1 行も変わらない（既存 E2E が緑）

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- 新 spec は作らない（注記のみ）。既存 07/11 がヘルパーを通ることで構文的破壊がないことを確認する

### 統合テスト
- なし

### 単体テスト
- なし（根拠となる不変条件は既に jobs.rs の単体テストで守られている。注記はその参照であり、新しい検査を作らない）

## 実装アプローチ
- doc comment に WHY を 1 段追加するのみ。red/green は存在しない（振る舞い変更ゼロ）

## 見積もり
1

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: 不変条件の本体は jobs.rs の既存単体テスト
- 非機能要件: なし

## 実装者向け注記

### 現状コードの確認
（着手前に必ず実行すること）
```bash
sed -n '69,102p' e2e/helpers/progress.ts
grep -n "fn running_job" src/web/jobs.rs
```
2026-12-01 時点で doc comment は「aged past `minAgeMs` and still running」まで書いてあり、終端ジョブが現れない前提の根拠は未記載（レビュー Minor 2）。

### 実装手順
1. doc comment に 1 段追加する: 再取得の `null` は完了の一意な意味であり、終端エントリが残って誤認される競合は jobs.rs の不変条件（`running_job()` は `in_flight` のみを読み、`finish()` が同一ロック内で原子除去）により構造的に起き得ない旨
2. 既存 07/11 を実行して緑を確認する

### 落とし穴
- コメントは英語・自明でない WHY のみ（リポジトリ規約）。実装の要約を書き直さない
- 根拠の参照は単体テスト名まで具体的に（将来の改名時に辿れるように）

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする（振る舞いテスト対象外。注記の存在を機械確認。前提の検知は既存単体テストが担う）
- [x] テストカバレッジが基準を満たす（対象外: 振る舞い変更なし。根拠の単体テストは既存）
- [x] コードレビュー完了（diff 目視。docs 型の前例 2026-10-31-18 と同じ親エージェント確認）
- [x] リファクタリング完了（対象外: 本件自体が整理）
- [x] ドキュメント更新済み（不要: spec への影響なし）
