# PBI: Web の長時間処理で 2 秒以上黙らない処理ダイジェスト

## ユーザーストーリー
Web UI の利用者として、analyze / optimize plan / apply の実行中に処理内容の要約が 2 秒以内の間隔で更新されてほしい。なぜなら、止まっているのか進んでいるのかを terminal を見ずに判断したいから。

## ビジネス価値
- 「固まった？」と感じて中断・リロードする離脱を防ぐ
- 測定: E2E で、実行中の進捗表示の更新間隔が常に 2 秒以下であることを検証する

## BDD受け入れシナリオ

```gherkin
Scenario: analyze の進行が段階と件数で見える
  Given transcripts が複数ある環境で Web UI を開いている
  When  利用者がワークフロー帯の Analyze を押す
  Then  「transcripts 読込 12/40」のように現在の段階と件数が表示される
  And   表示は 2 秒以内の間隔で更新され続ける
  And   完了時に、取り込んだ sessions / events / surfaces の件数サマリが表示される

Scenario: 進捗が数えられない長い段階でも黙らない
  Given 1 段階が 2 秒以上かかる処理を実行している
  When  その段階の内部から新しい進捗が届かない
  Then  「store 書込中（経過 5s）」のような heartbeat が 2 秒以内の間隔で表示される

Scenario: 大量の進捗は間引かれて読める
  Given 1 秒間に数百件の進捗が発生する
  When  analyze を実行する
  Then  画面にはまとめた要約だけが表示され、UI が詰まらない
```

## 受け入れ基準
- [x] analyze が段階（準備 / 読込（events 生成・取り込みを含む）/ surfaces 収集 / store 書込）と件数を `progress` イベントで送る
- [x] optimize plan も同じダイジェスト形式に揃える（apply / rollback は 1 レスポンスで完結する同期リクエストでジョブではないため、ダイジェストの対象外。`docs/specs/web.md` に記載）
- [x] どの長時間ジョブでも、`progress` イベントの間隔が 2 秒以下になる（heartbeat を含む）
- [x] 1 秒あたりに送るイベント数に上限がある（間引き）
- [x] 進捗の文言は en / ja の i18n を持ち、個人データ（パスの本文やプロンプト）を含めない

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- Playwright: Analyze を押してから完了するまで、進捗表示の DOM 更新間隔が 2 秒以下であることを確認する

### 統合テスト
- `/api/jobs/:id/events` の SSE で、analyze ジョブから `started → progress* → done` の順にイベントが届く
- 遅延を注入した段階で heartbeat の `progress` が出る

### 単体テスト
- `Digest`（純関数）
  - 間引き: 同じ段階の連続更新を窓ごとに 1 件へまとめる
  - heartbeat: 最終送信から 2 秒経ったら tick で要約を出す
  - 段階が切り替わったら即時に送る
- 境界値: 0 件、1 件、ちょうど 2.0 秒
- 文言の秘匿: パスや本文を含まない

## 実装アプローチ
- **Outside-In**: E2E（失敗）→ SSE 統合（失敗）→ `Digest` 単体 → 実装
- **Red-Green-Refactor** を各層で回す
- pure core には `ProgressSink` trait だけを注入し、I/O から切り離したままにする

## 見積もり
5pt（暫定、要チームでの見積もり）

## 技術的考慮事項
- 依存関係: なし（02 / 03 とは独立）
- テスタビリティ: 時計を注入して heartbeat を決定論的にテストする
- 非機能要件: 進捗の送信コストが analyze 本体を遅くしない（間引きで抑える）

## 実装者向け注記

### 現状コードの確認
- `src/web/api.rs` ~1030 の `POST /api/analyze` は `started` と `done`/`failed` だけを送る
- `src/web/assets/workflow.js:133` は経過秒数だけを表示する
- `src/web/optimize.rs:756` は advisor の行を `progress` として逐次送っている（流用元）。ただし heartbeat はない
- `src/web/jobs.rs` に SSE の履歴再生と配信がある。新しいトランスポートは作らない

### 実装手順
1. E2E: 進捗表示の更新間隔を測るテストを書き、Red を確認する
2. SSE 統合テスト: analyze ジョブのイベント列を検証する（Red）
3. `Digest` を純関数として単体テストつきで実装する
4. analyze の pipeline に `ProgressSink` を通し、`jobs.rs` の `progress` に接続する
5. optimize / apply も `Digest` 経由にする
6. `workflow.js` の表示を経過秒数から要約表示に変える
7. `docs/specs/web.md` の進捗の節を更新する

### 落とし穴
- heartbeat をスレッドで回すと、ジョブ終了後に送り続けやすい。終了時に必ず止める
- SSE の履歴再生で、heartbeat が大量に再送されないようにする（履歴には段階変化だけを残す）

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
- [x] E2E / 統合 / 単体のテストがそろっている
- [x] コードレビュー完了
- [x] リファクタリング完了（グリーン後）
- [x] `docs/specs/web.md` を更新済み
