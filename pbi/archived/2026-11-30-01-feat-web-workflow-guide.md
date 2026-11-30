# PBI: WebUI 内の作業フローガイド(状態連動ステップ帯 + 画面内解析実行)

## ユーザーストーリー
初めて `saniwalens web` を開いたユーザーとして、
「①データを用意 → ②健康診断を読む → ③気になるところを掘り下げる → ④最適化して適用」
という作業フローを画面の中で案内され、解析が必要なときはターミナルに戻らず
その場で解析を実行して完了を待てるようになってほしい。
なぜなら chart と解説は揃っていても「何をどの順で見て、最後に何をすればいいか」が分からないと
案内として不親切で、④の安全な適用までユーザーが辿り着けないからだ。

## ビジネス価値
- **初見の迷いゼロ化**: 機能は揃っているが手順が見えない状態を解消し、インストール直後のユーザーが Health Check から Optimize まで自力で辿り着ける。
- **ターミナルへの強制送りをなくす**: 空状態が CLI コマンドを示して終わる現状に対し、`POST /api/analyze`(実装済み・未配線)を UI から実行でき、解析完了で自動再取得する。
- **④への信頼構築**: 帯の終着点である最適化適用に「安全にロールバックできる」という文言を添え、設定書き換えへの不安を下げる。
- **測定**: E2E `08-workflow-guide.spec.ts` の緑化と、帯文言の en/ja 辞書パリティテストで担保。

## 既実装確認結果(フェーズ 0)
着手前に以下を確認済み(2026-11-30、設計書と同時):
- `src/web/assets/` 全資産への `workflow` / `onboard` / `guide` 検索 → ステップ帯・オンボーディング要素は**未実装**。
- `POST /api/analyze` と `GET /api/jobs/:id/events` はサーバ側に存在するが、**フロントエンドからは一度も呼ばれていない**(検索で呼び出し箇所なし)。
- 空状態(`views.js` の `empty-state`)は CLI コマンドボックス表示のみ。
- 番号付きセクション("1. Health Check …")と用語集 `?` ポップ、説明パネルは既存(帯と補完関係。帯は手順、既存機構は語彙を担う)。

## BDD 受け入れシナリオ

```gherkin
Scenario: 未解析のとき帯から解析を実行し、完了で①が完了表示に変わる
  Given 解析を実行していないストアで `saniwalens web` が起動している
  When  ユーザーが Overview 先頭のステップ帯で「解析を実行」を押す
  Then  ① が解析中表示(経過秒つき)に変わり、解析完了後に Overview が自動で再取得される
  And   ① は緑チェックと最終解析時刻を示し、ボタンは小さな「再解析」リンクに格下げされる

Scenario: --frozen では解析ボタンが妨げられ、理由が見える
  Given `--frozen` 付きで `saniwalens web` が起動している
  When  ユーザーがステップ帯を見る
  Then  「解析を実行」ボタンは無効で、`--frozen` が理由であることがインライン表示される
  And   CLI で実行する代替経路(CLI コマンド表示)が 1 行で併記されている

Scenario: 解析してもセッションが 0 件のとき、① は未達のまま案内する
  Given セッションを含まない構成で解析が完了している
  When  ユーザーがステップ帯を見る
  Then  ① は「解析済みだがセッションが見つからない」ことを示し、「解析を実行」の再押下を促さない文言になる
  And   CLI での解析を案内する代替経路が併記されている

Scenario: 他のタブでも工程の中の現在地が分かる
  Given 解析済みのストアで `saniwalens web` が起動している
  When  ユーザーが Friction タブへ移動する
  Then  ナビ直下の 1 行に `①✓ → ② → ③(ここ) → ④` の形の現在地が出る
  And   その行から Overview のステップ帯へ戻れる

Scenario: 言語を切り替えると帯と現在地行の文言が追従する
  Given `en` でステップ帯が表示されている
  When  ユーザーがヘッダで `ja` に切り替える
  Then  4 工程の文言と ① の状態文言がすべて日本語に変わる
```

## 受け入れ基準

### ステップ帯(Overview)
- [x] Overview 先頭に 4 工程の帯を常設する(完了後も折りたたまず、①のボタン格下げで最小面積を保つ)(views.js が overview 先頭・ストアなし分岐でも先頭にマウント。e2e 08 で帯の表示と完了後の「再解析」格下げを主張)
- [x] ①の完了条件は `/api/meta` の `session_count > 0`(`doctor` の値は scope / window フィルタ後のため使わない)(workflow.js の deriveWorkflowSteps が meta.session_count のみ使用。資産テストが workflow.js 内に session_count があり doctor を含まないことを主張)
- [x] ①の文言は 4 状態(未解析 / 空解析 / 解析中 / 失敗)を区別する(資産テストが idle/empty/running/failed/done の 5 文言が両辞書に存在し相互に異なることを主張。running/done は e2e 08 でも主張)
- [x] ④の文言に「設定を書き換えても安全に適用・ロールバックできる」を含める(`workflow.step_optimize_note` を en/ja で実装し ④カードで描画、キーは資産テストで担保)
- [x] 帯は手順を示し、語彙の学習は既存の用語集 `?` ポップと説明パネルに委譲する(限界宣言のとおり)(workflow.js は手順・現在地・状態のみを担い、語彙の再定義をしない)

### 画面内解析実行
- [x] `api.js` に `postAnalyze` を追加し(既存 `postJson` 流用)、`202 { job_id }` を受け取って `subscribePlanEvents` で完了を待つ(api.js に postAnalyze 追加。資産テストが workflow.js の postAnalyze / subscribePlanEvents 利用を主張、e2e 08 が一連の流れを green)
- [x] 解析中は経過秒を表示する(analyze job は `started` / `done` / `error` のみを出し、progress フレームは存在しない)(progress フレーム無しを確認済みのため startElapsedTimer のローカルタイマーで描画。e2e 08 が「2s」への進行を主張)
- [x] `done` で meta と overview のキーを無効化して再取得し、帯を更新する(完了で actions.onReload()=既存 loadAllViews の単一データ経路。e2e 08 が完了後の sessions ピル増加(2001 sessions)を主張)
- [x] `409 already_running` は「既に解析が走っています。完了したら Reload してください」を表示する(job_id は返らないため合流しない)(workflow.js の 409 分岐で info 案内。文言は資産テストで両辞書担保。E2E では落とし穴どおり再現せず辞書で担保)
- [x] `409 frozen_mode` は CLI ボックスを案内し、`409 harness_locked` は `--db` 固定の説明を出す(同一 409 分岐で frozen_reason / harness_locked を出し分け。frozen の CLI 併記は e2e 08 が green、文言は資産テストで担保)
- [x] SSE の `error` / 切断は赤文言 + 「再試行」、ジョブ消失(404)は「サーバが再起動した可能性」を 1 行で案内する(非 409/404/401 の失敗は phase failed で workflow-status-failed + 再試行ボタン、404 は job_lost 案内。文言は資産テストで担保)
- [x] 解析中のページ再読込後に ① が idle に戻ることは許容仕様とし、バグとして扱わない(ジョブは workflow.js のモジュールスロットがメモリ保持し、再読込で意図的に破棄して /api/meta にフォールバックする設計を spec web.md に明記)

### 現在地行・i18n・品質
- [x] 他タブの `renderNav` 直下に 1 行の現在地(`aria-current="step"`、帯は `<nav aria-label>`)を置き、Overview へ戻れる(e2e 08 が optimize タブでの現在地行・④(here)・Overview 復帰、frozen ja での ④(ここ) を主張)
- [x] `workflow.*` を en/ja 両辞書に追加し、辞書パリティテストを通す(資産テスト workflow_i18n_covers_steps_states_and_locator_in_both_languages が 23 キーの両辞書存在と {time}/{seconds} プレースホルダ一致を主張)
- [x] 新規 DOM は `textContent` / `createElement` のみ、外部 URL ゼロ、新 crate ゼロ、サーバ無変更(攻撃面増分ゼロ)(資産テスト 3 マーカーループに workflow.js を追加済み。サーバロジック無変更 — assets.rs は include_str! 登録と資産テストのみ)
- [x] `docs/specs/web.md` に Workflow guidance の節を追記し、`tests/prose_reference_gate.rs` を通す(Frontend Architecture 節に bullet 追記、cargo test 1378 件 green に gate 含む)
- [x] `cargo fmt --check` / `cargo clippy --all-targets --all-features -- -D warnings` / `cargo test` / `cargo deny check` / 既存 E2E 7 本がすべて緑(fmt OK、clippy 問題なし、test 1378 件、deny 全項目 ok、e2e 12 テスト(既存 7 本 + 新 08)全 green)

## テスト戦略(t_wada スタイル Outside-In)

本リポジトリには JS の単体テストランナーが存在しないため、ピラミッドの「単体」層は Rust 側の資産テスト(文字列走査)と E2E の文言 / role アサーションで置き換える(設計書の決定)。

### E2E テスト(`e2e/tests/08-workflow-guide.spec.ts` 新規)
- 解析済みストアで「再解析」→ 経過秒の進行 → 完了後に ① が完了表示へ変わる一気通貫
- `--frozen` 起動でボタン無効と理由の文言
- Friction タブの現在地行と Overview への復帰
- 状態文言(未解析 / 空解析 / 解析中 / 失敗 / 完了)は文言と role で主張する
- 実装は Playwright の流儀(`helpers/server.ts` + `helpers/seed.ts`、表示の出現待ち、class 直指定を避ける)

### 統合テスト(既存で担保・変更なし)
- `POST /api/analyze` の 202 / 409 契約と SSE 進行は `tests/web_dashboard.rs` が既存で固定している
- UI が触る契約の変更は一切ないため、Rust 側の統合テスト追加は不要

### 単体テスト相当(`src/web/assets.rs` 拡張)
- `workflow.*` の en/ja 辞書パリティ(プレースホルダ `{time}` 等を含む)
- 危険 DOM(`innerHTML` 等)・外部 URL のマーカーテストに `workflow.js` が乗ること
- `deriveWorkflowSteps` の状態組合せ(idle / here / done / blocked × 4 工程)は 08 spec の文言 / role で押さえる

## 実装アプローチ
- **Outside-In**: 08 spec を RED で書く → `workflow.js`(状態導出 + 帯 DOM) → `api.js` / `app.js` の配線 → `views.js`(マウント + 現在地行) → `i18n.js` / `styles.css` → 資産テスト拡張 → spec 同期の順に縦に掘る。
- **Red-Green-Refactor**: 08 spec の各シナリオを順に緑化し、緑になるたびに `views.js` への追記を最小化する(帯の実体は `workflow.js` に保つ)。

## 見積もり
3 日(サーバ無変更・既存部品再利用が前提。E2E の未解析観測の工夫に半日を見る)

## 技術的考慮事項
- **依存関係**: なし(スライス 1〜4 完済、ジョブ基盤と SSE は既存)。
- **テスタビリティ**: 再利用する契約は設計書「再利用契約の裏取り済み印」で確認済み(409 は job_id を返さない、analyze job に progress なし、`/api/meta` の `session_count` はフィルタ外、job_id は 128-bit CSPRNG、`subscribePlanEvents` は汎用ジョブ SSE)。
- **非機能要件**: 攻撃面増分ゼロ(新ルート 0 / 新外部入力 0 / 新 crate 0 / 新状態保持はメモリ 1 件)。UI の無効化は案内であり、門はサーバ側の 409 が担う。

## 実装者向け注記

### 現状コードの確認
```bash
# 未実装の確認(ステップ帯・UI からの解析呼び出し)
grep -rn "workflow\|onboard" src/web/assets/
grep -rn "api/analyze" src/web/assets/
# 再利用する既存部品
grep -n "subscribePlanEvents" src/web/assets/optimize.js
grep -n "postJson" src/web/assets/api.js
```

### 実装手順(Outside-In 縦スライス順)
1. **E2E RED**: `e2e/tests/08-workflow-guide.spec.ts` を文言 / role 中心で書く(再解析 → 完了、`--frozen`、現在地行、言語切替)。
2. **`workflow.js`**: `deriveWorkflowSteps({ meta, tab, analyzeJob })` と帯の DOM 生成(`textContent` のみ、`<nav aria-label>` + `aria-current="step"`)。
3. **配線**: `api.js` に `postAnalyze`、`app.js` に `analyzeJob = { jobId, phase, startedAt }`(tabData 外の単一状態)と `subscribePlanEvents` 購読、`done` での meta / overview 再取得。
4. **`views.js`**: Overview 先頭へのマウント、他タブの現在地行(`renderNav` 直下)。
5. **`i18n.js` / `styles.css`**: `workflow.*` の en/ja と最小限のスタイル(既存バッジ / 変数の流用)。
6. **資産テストと spec 同期**: `src/web/assets.rs` の辞書パリティ / マーカーテスト拡張、`docs/specs/web.md` へ Workflow guidance 節の追記、全ゲート確認。

### 落とし穴
- **E2E で「未解析の帯」を観測するレース**: 空の仮 HOME で起動すると起動時 auto-refresh が解析を走らせ、store が直ぐに出来る。安定化は (a) 未解析・空解析の文言は資産テスト(辞書カタログ)で担保し、E2E は「再解析 → 完了」を主眼にする (b) ページを先に開いて自動解析の完了前に ① を観測する(要検証、flaky なら (a) に寄せる)。`--frozen` + seed なら「解析済み + ボタン無効」は安定して観測できる。
- **already_running の再現困難**: 解析完了が速すぎて 409 を E2E で起こすのは不安定。文言は資産テスト(辞書カタログ)で担保し、E2E で無理に再現しない。
- **①の入力を doctor にしない**: doctor の `session_count` は scope / window フィルタ後。フィルタ操作で ① が未達に戻る「たまに揺れる」バグになる。必ず `/api/meta` から取る。
- **進行テールを作らない**: analyze job に progress フレームは存在しない。経過秒はローカルタイマーで描く(plan job 用の `JobEvent::progress` を期待しない)。
- **409 already_running を合流に使わない**: job_id は返らない。「完了したら Reload してください」の案内で縮める。
- **i18n プレースホルダ**: `{time}` / `{seconds}` 等は en/ja で同一の名前にし、辞書パリティテストに乗せる。

## Definition of Done
- [x] 全 BDD シナリオが E2E または資産テストとして実装され、パスする(自動化できないシナリオはその理由と代替の担保手段を実装者メモに記す)(「再解析→完了」「frozen」「現在地」「ja 切替」は e2e 08 が green。「未解析」「空解析」は起動時 auto-refresh で安定観測できないため落とし穴の (a) どおり資産テスト(辞書カタログ)で担保)
- [x] ①の 4 状態文言と完了表示、現在地行、言語切替が E2E で主張されている(解析中(経過秒進行)/完了/現在地行/ja 切替は e2e 08 が主張。未解析/空解析/失敗の文言は設計決定どおり資産テストで両辞書担保)
- [x] サーバ・Rust コードに変更がないことが `git diff --stat src/web/*.rs` で確認できる(差分は src/web/assets.rs のみ = 新資産の include_str! 登録と資産テスト追加。api.rs / server.rs / jobs.rs 等のサーバロジックは無変更)
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check`、E2E 7 本 + 新 spec がすべて green(fmt OK / clippy 問題なし / test 1378 件 / deny 全項目 ok / e2e 12 テスト全 green)
- [x] `docs/specs/web.md` 更新済み、`tests/prose_reference_gate.rs` 緑
- [ ] コードレビュー完了・リファクタリング完了(グリーン後)
