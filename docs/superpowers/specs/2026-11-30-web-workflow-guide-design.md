# 設計書: WebUI 内の作業フローガイド(状態連動ステップ帯)

日付: 2026-11-30
出発点: WebUI は chart と解説は揃っているが、「何をどの順で見て、最後に何をすればいいか」という作業フローの案内が UI の中にない。初めて開いた人は解析の必要すら気づけず、空状態が CLI コマンドを示して終わる。全体ライフサイクル(解析 → 診断 → 掘り下げ → 最適化適用)を WebUI 自身が案内し、案内の中から直接アクション(解析実行)できるようにする。なぜなぜ分析(3立場×30段、`/private/var/folders/b_/fzr253l50g58s5p7d94nxjmc0000gn/T/opencode/whywhy-web-workflow-guide.md`)の結論を本書に反映する。

## 目的

- Overview の先頭に 4 工程のステップ帯を置き、ストアの実態から各工程の状態(未達/現在地/完了/妨げ)を常時導出して示す。
- 未解析・空ストアのときは帯の中から `POST /api/analyze` を実行でき、経過秒を見ながら完了で自動再取得する。ターミナルへ戻らせない。
- 他タブにも 1 行の現在地を常設し、どのタブにいても工程の中の位置が分かる。
- サーバは無変更。フロントが既に持つ meta・ビュー payload・typed error・SSE 部品の再利用で作る。
- 帯は「手順」を解決する。独自語の学習(overhead / wedge / scope / steer など)は既存の用語集 `?` ポップと説明パネルに委譲し、両者は補完関係にある(帯の限界宣言)。

## 置き場と構成

- 新規は `src/web/assets/workflow.js` の 1 本。状態導出の純関数 `deriveWorkflowSteps` と帯の DOM 生成を置く(`textContent` のみ)。リポジトリに JS の単体テストランナーは無いため、状態遷移は E2E の文言 / role アサーションで押さえる。
- 既存の改修は `views.js`(帯のマウント、他タブの現在地行)、`app.js`(解析ジョブの状態保持と再取得の配線)、`api.js`(`postAnalyze` 追加)、`i18n.js`(`workflow.*` の en/ja)、`styles.css`。
- SSE は `optimize.js` の `subscribePlanEvents` をそのまま再利用(改名しない)。ヘッダトークン付きの既存実装。
- E2E は `e2e/tests/08-workflow-guide.spec.ts` を新規。既存 `helpers/server.ts` と `helpers/seed.ts` の流儀に乗る。
- `docs/specs/web.md` に Workflow guidance の節を追記(spec-sync)。

## 画面の振る舞い

ステップ帯は 4 工程のカード列で、Overview の先頭に置く。番号は既存セクション("1. Health Check …")と混同しないよう ①〜④ を使う。

- ① データを用意。完了条件は `/api/meta` の `session_count > 0`(フィルタ外の値。`doctor` の `session_count` は scope / window フィルタ後のため、フィルタ操作で完了が揺れるので使わない)。未達のとき primary の「解析を実行」ボタンを出す。完了後は緑チェックと最終解析時刻、小さな「再解析」リンクに格下げ。文言は 4 状態(未解析 / 空解析=解析済みだがセッション 0 件 / 解析中 / 失敗)を区別する。
- ② 健康診断を読む。位置のみ。Health セクションへのスクロールリンク。
- ③ 気になるところを掘り下げる。位置のみ。Trend / Friction / Usage / Prompts / SQL へのリンク。
- ④ 最適化して適用。位置のみ。Optimize タブへのジャンプ。文言は「設定を書き換えても安全に適用・ロールバックできる」ことを含む(帯の終着点は④への信頼構築)。

- 解析中は ① の内部に経過秒を表示する。analyze job が発行するイベントは `started` と `done` / `error` のみ(`progress` フレームは plan job 専用)なので、進行テールは存在しない。`done` で meta と overview のキーを無効化して再取得し、帯が更新される。
- 帯は常設。完了後も折りたたまず、ボタンの格下げ(緑チェック + 再解析リンク)で最小の面積に保つ。
- `--frozen` ではボタンを無効化し、理由をインライン表示する(`meta.frozen`)。UI の無効化は案内であって門ではなく、真の門はサーバ側の `409 frozen_mode` が担う。
- 空状態の既存 CLI ボックスは残す。SSH やヘッドレスではブラウザから解析できないため、帯は「CLI で解析 → Reload」の代替経路も 1 行で併記する。
- 他タブの現在地行は `renderNav` 直下の 1 行。`①✓ → ② → ③(ここ) → ④` の形で、右端に次の工程へのリンクを置く。Overview への復帰リンクを兼ねる。
- アクセシビリティは帯を `<nav aria-label>` にし、現在地に `aria-current="step"` を付ける。

## 状態とデータフロー

状態導出は純関数 `deriveWorkflowSteps({ meta, tab, analyzeJob })` に集める。入力はフロントが既に持つ値のみで、返すのは工程ごとの `{ id, state, action }`。`state` は `idle` / `here` / `done` / `blocked`。機械判定の完了条件を持つのは ① だけで、②〜④ は位置を示すだけ。

- `analyzeJob = { jobId, phase, startedAt }` を `state.tabData` の外に 1 件だけ持つ。二重起動は型の上で弾く。
- 解析の流れは `postAnalyze`(api.js 追加、既存 `postJson` 流用)→ `202 { job_id }` → `subscribePlanEvents(jobId)` → `done` で再取得。
- 解析中にページを再読込すると進行は再接続できない(ジョブ一覧 API は無く、registry はメモリのみ)。再読込後に ① が idle に戻るのは許容仕様で、完了後の Reload で整合する。

失敗時は既存の typed error をそのまま文言化する。409 `already_running` は job_id を返さない(`src/web/api.rs` は code + message のみ)ため、合流ではなく案内にする。

- `409 already_running` は「既に解析が走っています。完了したら Reload してください」を表示する。
- `409 frozen_mode` は CLI ボックスを示して案内する。
- `409 harness_locked` は `--db` 固定の説明を出す(既存 `controls.harness_locked` と同系)。
- SSE の `error` フレームと切断は ① の内に赤文言と「再試行」を出す。ジョブ消失(404)は「サーバが再起動した可能性」を 1 行で案内する。
- それ以外の想定外(`413` / `401` 等)は既存のグローバルエラー表示に委譲する。

不変条件は既存の資産テストのままで、新しい DOM は `textContent` と `createElement` のみ、外部 URL と新 crate はゼロ、サーバは無変更。攻撃面の増分ゼロの根拠は、新ルート 0・新外部入力 0・新 crate 0・新状態保持はメモリ 1 件、そして job_id が 128-bit CSPRNG(`src/web/jobs.rs` の `new_job_id`)であること。

## やらないこと

- サーバ側の workflow 状態 API の新設(フロントが既に持つ情報の再配信になるため)。
- `analyzed_at` による「データが古い」判定(基準がない。手動 Reload と再解析リンクで足りる)。
- 初回ツアーのオーバーレイ、CLI ガイド TUI(`src/cli/views/guide.rs`)との工程定義の共有。
- 工程完了や帯を閉じた状態の永続化(localStorage にも置かない。①〜④は毎回ストアの実態から再導出でき、常設なので閉じない)。

## 受け入れ目安

- ①の 4 状態(未解析 / 空解析 / 解析中 / 失敗)と完了の文言が en/ja で出る(E2E は文言と role で主張)。
- 解析ボタンを押すと経過秒が進み、`done` 後に ① が完了表示に変わる(E2E `08-workflow-guide.spec.ts`)。
- `--frozen` 起動ではボタンが無効で理由が見える(E2E 同一 spec)。
- 他タブに現在地の 1 行が出て、Overview へ戻れる(E2E 同一 spec)。
- `workflow.*` の en/ja 辞書パリティと資産テスト(危険 DOM・外部 URL マーカー)が緑。
- 既存の 7 本の E2E spec と cargo の門(fmt / clippy / test / deny / prose / help golden)がすべて緑。

## 深掘りセッション — 2026-11-30

3立場×30段のなぜなぜ分析で、再利用する既存契約の想い込みを裏取りし、次を反映した(全文は上記の分析ファイル)。

### 挑戦した仮定

| 仮定 | リスク | 発見 | 決定 |
|------|--------|------|------|
| 409 already_running が job_id を返す | 高(実装不能な契約) | api.rs は返さない | エラー対応表を案内に修正 |
| analyze job が progress フレームを出す | 高(進行表示が実装されない) | started / done / error のみ | 経過秒のみに修正 |
| ①の完了条件は doctor の session_count | 高(フィルタで状態が揺れる) | meta の値を使うべき | 入力を meta に修正 |
| session_count>0 は常に達成される | 中(空解析でループ誘発) | 空解析の文言が必要 | 4 状態文言を追加 |
| 純関数を単体テストできる | 中(置き場がない) | JS ランナー不在 | E2E の文言 / role で押さえる |
| 帯は手順と語彙の両方を解決する | 低(過剰期待) | 手順のみ。語彙は既存機構に委譲 | 目的に限界宣言を追記 |
| 帯の常設は自明に良い | 低(ノイズ化) | 最小面積ポリシーが必要 | 常設・最小面積を明文化 |
| job_id は推測不能であるべき | 低(確認済みで安全) | 128-bit CSPRNG を確認 | 攻撃面の根拠に記載 |

### 新たに発見したリスク(実装フェーズ向け)

- E2E で「未解析の帯」を観測するには、起動時 auto-refresh とのレースを扱う必要がある(空の仮 HOME で起動すると自動解析が走る)。PBI の実装者メモに載せる。

### 再利用契約の裏取り済み印

- `POST /api/analyze` は `202 { job_id }` / `409`(already_running は job_id を返さない)。
- analyze job のイベントは `started` と `done` / `error` のみ。
- `GET /api/meta` の `session_count` はフィルタ外。
- `new_job_id` は 128-bit CSPRNG。
- `subscribePlanEvents` はヘッダトークン付きの汎用ジョブ SSE。
