# PBI: terminal を見なくても Web だけで失敗理由が分かり、復旧できる

## ユーザーストーリー
Web UI の利用者として、処理の失敗理由と次の操作、それに接続切れからの復帰を Web 上で知りたい。なぜなら、terminal に戻らないと先へ進めない状態は導線の行き止まりになるから。

## ビジネス価値
- 失敗時やリロード時に Web 上で作業を続けられる
- 測定: E2E の失敗系シナリオで、terminal の出力を見ずに復旧まで進められる

## BDD受け入れシナリオ

```gherkin
Scenario: analyze の失敗理由と次の操作が画面に出る
  Given store が他のプロセスにロックされている
  When  利用者が Analyze を押す
  Then  「store が使用中です」という原因が画面に表示される
  And   「再試行」ボタンと対処の説明が表示される

Scenario: 起動リンクの失効後も Web から再接続できる
  Given 起動から 30 秒以上経ち、交換コードが失効している
  When  利用者がページを再読み込みする
  Then  「再接続」画面が表示され、terminal を見ずにセッションを取り戻せる

Scenario: 失敗詳細に個人データが漏れない
  Given 失敗メッセージにホームディレクトリのパスが含まれる
  When  failed イベントが画面に届く
  Then  パスは秘匿化されて表示される
```

## 受け入れ基準
- [x] `failed` イベントに、秘匿化済みの原因・分類・推奨操作を載せる（analyze / optimize / apply / config）
- [x] 現在 stderr にしか出ない失敗は、すべて UI にも届く
- [x] リロードや交換コードの失効から、Web だけで復旧できる
- [x] 主導線から `workflow.cli_alt`（terminal で analyze）を外し、補足扱いにする
- [x] 認証の境界（127.0.0.1 限定、トークンをヘッダで送る方式）は弱めない

## テスト戦略（t_wadaスタイル）

### E2Eテスト
- ロックした store で analyze を実行し、原因の表示と再試行ができることを確認する
- 失効後に再読み込みして、再接続できることを確認する

### 統合テスト
- 各ジョブの `failed` payload のコントラクト（分類・原因・推奨操作）
- 再接続 API の認可（他オリジンや、トークンがない場合は拒否する）

### 単体テスト
- エラーを分類して推奨操作へ写す純関数（表駆動）
- 秘匿化（既存の redaction を流用）の境界値

## 実装アプローチ
- **Outside-In**: 失敗系 E2E → payload コントラクト → 分類の純関数 → 実装
- 再接続方式はスパイクで決める。候補は 2 つある
  - sessionStorage に保持したトークンを再利用する
  - localhost 限定の再発行フロー
- どちらにするかは `docs/specs/web.md` の認証節に書いてから実装する

## 見積もり
5pt（暫定。再接続方式によっては増える）

## 技術的考慮事項
- 依存関係: なし（01 と並行可能）
- セキュリティ: 再発行フローは CSRF / DNS rebinding に注意する。Host / Origin を検証する
- プライバシー: `.claude/rules/session-data-privacy.md` に従う

## 実装者向け注記

### 現状コードの確認
- stderr にしか出ない失敗: `src/web/api.rs:1038`, `api.rs:295`, `src/web/optimize.rs:1029/1043`, `src/web/optimize_transact.rs:319`, `src/web/jobs.rs:431`
- 起動 URL と失効: `src/web/server.rs:875-881`（交換コードの期限は 30 秒）
- 秘匿化の流用元: `e2e/tests/10-export-redaction.spec.ts` が検証している redaction
- 失敗状態の文言: `src/web/assets/i18n.js:581-600`

### 実装手順
1. 失敗系 E2E を書き、Red を確認する
2. エラー分類の純関数と `failed` payload の型を作る
3. 各 stderr 出力箇所で、同じ内容を秘匿化して `failed` に載せる
4. 再接続方式をスパイクで決め、spec に書いてから実装する
5. UI に原因 / 推奨操作 / 再試行を表示し、`cli_alt` を降格する

### 落とし穴
- サーバー内部の失敗（accept やスレッド生成）はジョブに紐づかない。stderr に加えてヘルス状態として UI へ出す
- 秘匿化を表示側だけで行うと、SSE 履歴に生のまま残る。送信前に秘匿化する

## Definition of Done
- [x] 全BDDシナリオが自動テストとして実装されパスする
- [x] E2E / 統合 / 単体のテストがそろっている
- [x] コードレビュー完了（セキュリティ観点を含む）
- [x] リファクタリング完了（グリーン後）
- [x] `docs/specs/web.md` を更新済み
