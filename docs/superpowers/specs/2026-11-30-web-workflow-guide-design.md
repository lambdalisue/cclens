# 設計書: WebUI 内の作業フローガイド(状態連動ステップ帯)

日付: 2026-11-30
出発点: WebUI は chart と解説は揃っているが、「何をどの順で見て、最後に何をすればいいか」という作業フローの案内が UI の中にない。初めて開いた人は解析の必要すら気づけず、空状態が CLI コマンドを示して終わる。全体ライフサイクル(解析 → 診断 → 掘り下げ → 最適化適用)を WebUI 自身が案内し、案内の中から直接アクション(解析実行)できるようにする。

## 目的

- Overview の先頭に 4 工程のステップ帯を置き、ストアの実態から各工程の状態(未達/現在地/完了/妨げ)を常時導出して示す。
- 未解析・空ストアのときは帯の中から `POST /api/analyze` を実行でき、SSE の進行を見ながら完了で自動再取得する。ターミナルへ戻らせない。
- 他タブにも 1 行の現在地を常設し、どのタブにいても工程の中の位置が分かる。
- サーバは無変更。フロントが既に持つ meta・ビュー payload・typed error・SSE 部品の再利用で作る。

## 置き場と構成

- 新規は `src/web/assets/workflow.js` の 1 本。状態導出の純関数 `deriveWorkflowSteps` と帯の DOM 生成を置く(`textContent` のみ)。
- 既存の改修は `views.js`(帯のマウント、他タブの現在地行)、`app.js`(解析ジョブの状態保持と再取得の配線)、`api.js`(`postAnalyze` 追加)、`i18n.js`(`workflow.*` の en/ja)、`styles.css`。
- SSE は `optimize.js` の `subscribePlanEvents` をそのまま再利用(改名しない)。ヘッダトークン付きの既存実装。
- E2E は `e2e/tests/08-workflow-guide.spec.ts` を新規。既存 `helpers/server.ts` と `helpers/seed.ts` の流儀に乗る。
- `docs/specs/web.md` に Workflow guidance の節を追記(spec-sync)。

## 画面の振る舞い

ステップ帯は 4 工程のカード列で、Overview の先頭に置く。番号は既存セクション("1. Health Check …")と混同しないよう ①〜④ を使う。

- ① データを用意。完了条件は `session_count > 0`。未達のとき primary の「解析を実行」ボタンを出す。完了後は緑チェックと最終解析時刻、小さな「再解析」リンクに格下げ。
- ② 健康診断を読む。位置のみ。Health セクションへのスクロールリンク。
- ③ 気になるところを掘り下げる。位置のみ。Trend / Friction / Usage / Prompts / SQL へのリンク。
- ④ 最適化して適用。位置のみ。Optimize タブへのジャンプ。

- 解析中は ① の内部に経過秒と SSE `progress` フレームの 1 行テールを出す(boot log と同じ見た目の部品)。`done` で meta と overview のキーを無効化して再取得し、帯が更新される。
- `--frozen` ではボタンを無効化し、理由をインライン表示する(`meta.frozen`)。
- 空状態の既存 CLI ボックスは残す。SSH やヘッドレスではブラウザから解析できないため、帯は「CLI で解析 → Reload」の代替経路も 1 行で併記する。
- 他タブの現在地行は `renderNav` 直下の 1 行。`①✓ → ② → ③(ここ) → ④` の形で、右端に次の工程へのリンクを置く。Overview への復帰リンクを兼ねる。
- アクセシビリティは帯を `<nav aria-label>` にし、現在地に `aria-current="step"` を付ける。

## 状態とデータフロー

状態導出は純関数 `deriveWorkflowSteps({ meta, doctor, tab, analyzeJob })` に集める。入力はフロントが既に持つ値のみで、返すのは工程ごとの `{ id, state, action }`。`state` は `idle` / `here` / `done` / `blocked`。機械判定の完了条件を持つのは ① だけで、②〜④ は位置を示すだけ。

- `analyzeJob = { jobId, phase, startedAt }` を `state.tabData` の外に 1 件だけ持つ。二重起動は型の上で弾く。
- 解析の流れは `postAnalyze`(api.js 追加、既存 `postJson` 流用)→ `202 { job_id }` → `subscribePlanEvents(jobId)` → `done` で再取得。`progress` フレームは ① のテールへ流す。

失敗時は既存の typed error をそのまま文言化する。

- `409 already_running` は返却の `job_id` に再購読して進行表示に合流する。
- `409 frozen_mode` は CLI ボックスを示して案内する。
- `409 harness_locked` は `--db` 固定の説明を出す(既存 `controls.harness_locked` と同系)。
- SSE の `error` フレームと切断は ① の内に赤文言と「再試行」を出す。
- それ以外の想定外(`413` / `401` 等)は既存のグローバルエラー表示に委譲する。

不変条件は既存の資産テストのままで、新しい DOM は `textContent` と `createElement` のみ、外部 URL と新 crate はゼロ、サーバは無変更。

## やらないこと

- サーバ側の workflow 状態 API の新設(フロントが既に持つ情報の再配信になるため)。
- `analyzed_at` による「データが古い」判定(基準がない。手動 Reload と再解析リンクで足りる)。
- 初回ツアーのオーバーレイ、CLI ガイド TUI(`src/cli/views/guide.rs`)との工程定義の共有。
- 工程完了や帯を閉じた状態の永続化(localStorage にも置かない。①〜④は毎回ストアの実態から再導出でき、常設なので閉じない)。

## 受け入れ目安

- 未解析ストアで起動すると ① に「解析を実行」が出て、押すと SSE 進行ののち ① が完了表示に変わる(E2E `08-workflow-guide.spec.ts`)。
- `--frozen` 起動ではボタンが無効で理由が見える(E2E 同一 spec)。
- 他タブに現在地の 1 行が出て、Overview へ戻れる(E2E 同一 spec)。
- `workflow.*` の en/ja 辞書パリティと資産テスト(危険 DOM・外部 URL マーカー)が緑。
- 既存の 7 本の E2E spec と cargo の門(fmt / clippy / test / deny / prose / help golden)がすべて緑。
