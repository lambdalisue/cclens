# PBI: `saniwalens web` 対話ダッシュボード MVP（ビジュアル解説 + 言語連動）

## ユーザーストーリー
coding-agent の設定を最適化したい saniwalens ユーザーとして、
`saniwalens web` でローカルの対話型 Web ダッシュボードを開き、
健康診断・コンテキスト内訳・設定×利用マップを人間向けのわかりやすい図解と
`en`/`ja` 説明付きで探索できるようになってほしい。
なぜなら CUI/TUI の表だけでは「なぜコストが高いのか」「どの設定が重いのに使われていないのか」を
直感的に把握しづらく、スコープや期間を切り替えながら原因を腹落ちさせるのに時間がかかるからだ。

## ビジネス価値
- **理解速度の向上**: `surfaces × events` の結合結果を視覚化（積み上げバー・2×2 散布図・ストーリーカード・用語 `?` ツールチップ）することで、saniwalens の語彙を知らないユーザーでも数秒で最適化ポイントを理解できる。
- **日本語ユーザー体験の改善**: 既存の `--language` / `config.toml` / ロケール解決と連動した `en`/`ja` 説明により、英語テーブルでは読み取りづらかった根拠と次の一手が母語で伝わる。
- **拡張の土台**: Slice 2（全ビュー・SQL探索）、Slice 3（`analyze` 再実行・設定編集）、Slice 4（`optimize` Diff 適用）を載せる安全なローカル HTTP サーバー＋型付き API 基盤を単一バイナリのまま確立できる。

## 既実装確認結果（フェーズ 0）
着手前に以下を確認済み（2026-11-28）:
- `grep -rnE "tiny_http|http|serve|web|Web|localhost|127\.0\.0\.1" src/` を実行し、`WebError`（ツールエラー分類）以外の Web サーバー・Web GUI 実装が存在しないことを確認。
- `src/cli/mod.rs` の `Command` enum に `web` / `ui` / `serve` 相当のサブコマンドが存在しないことを確認。
- 関連資産・制約を確認済み:
  - `tests/cli_mod_line_budget.rs`: `src/cli/mod.rs` 上限 1,135 行（現在 1,118 行、余裕 17 行）
  - `tests/cli_help_golden.rs`: `WHOLE_HISTORY` partition pin
  - `src/store/mod.rs`: `Store` は `rusqlite::Connection`（`Send` だが `!Sync`）を所有、`busy_timeout(5s)` 設定済み
  - `src/cli/views/{doctor,overhead,waste,inventory}.rs`: `overhead`/`inventory` は現在 `serde_json::Value` を直接構築、`doctor` は `to_value` 後に動的キー削除している（型付きペイロード化が必要）

## BDD 受け入れシナリオ

```gherkin
Scenario: 対話ダッシュボードを起動してビジュアル健康診断を閲覧できる
  Given 合成データで分析済みの SQLite ストアが存在する
  When  ユーザーが `saniwalens web --no-open --port 0` を実行し、出力されたワンタイム引き換え URL からセッショントークンを取得して `/` と `/api/views/doctor` にアクセスする
  Then  サーバーは `127.0.0.1` の空きポートで起動し、単回消費の引き換えコード付き URL を stderr に出力する
  And   ブラウザ向け HTML/JS/CSS が外部 CDN への参照なしで返却される
  And   健康診断カード・コンテキスト開始時内訳（overhead）・設定×利用マップ（inventory/waste）のデータが構造化 JSON で返却され、画面に図解と解説が表示される

Scenario: ハーネス・スコープ・期間を画面から動的に切り替えられる
  Given global 設定と複数プロジェクトの分析データを持つストアで `saniwalens web` が起動している
  When  ユーザーがダッシュボード上でスコープを `global` または `project:<slug>` に切り替え、期間を `7d` / `30d` に変更する
  Then  該当条件で再クエリされた結果が即座に図解・カードに反映される
  And   CLI の同条件 `--format json` と数値・分類が一致する

Scenario: `--db` 明示指定時は単一ストアにロックされ別ハーネス切替を拒否する
  Given ユーザーが `--db <custom.db>` を明示して `saniwalens web` を起動している
  When  `/api/meta` を取得し、さらに別ハーネスを指定して `/api/views/doctor` を呼ぶ
  Then  `/api/meta` は `harness_switchable: false` を返す
  And   別ハーネス指定の API リクエストは `409 Conflict` で拒否される

Scenario: 既存の language 設定と連動して en/ja の説明が表示・切替できる
  Given ユーザーが `--language ja`（または `config.toml` の `language = "ja"`）を指定して `saniwalens web` を起動する
  When  ダッシュボードを開く
  Then  初期表示の UI ラベル・ストーリーカード解説・用語ツールチップが日本語で表示される
  And   ヘッダーの言語トグルで `EN` に切り替えるとリロードなしで英語説明に切り替わる

Scenario: トークン未指定・引き換え再利用・不正 Host/Origin・過大ボディを拒否する（セキュリティ境界）
  Given `saniwalens web` が `127.0.0.1:<port>` で起動している
  When  `X-Saniwalens-Token` なしで `/api/views/doctor` にアクセスする、使用済み引き換えコードを再送する、不正な `Host` または `Origin` ヘッダでアクセスする、または上限超過ボディを送る
  Then  トークン未指定・不一致および使用済み引き換えコードは `401 Unauthorized` で拒否される
  And   許可されない `Host` / `Origin` ヘッダは `403 Forbidden` で拒否される
  And   上限超過ボディは `413 Payload Too Large` で拒否される
  And   レスポンスに外部通信を遮断する `Content-Security-Policy` ヘッダが付与される

Scenario: 空のストアまたは `--frozen` でストア未存在の場合にわかりやすく案内する
  Given セッションが 0 件のストア、または `--frozen` 指定で DB ファイルが存在しない状態
  When  ユーザーが `saniwalens web` を起動またはダッシュボードを閲覧する
  Then  `--frozen` で DB 不在の場合は起動時に明確なエラーメッセージで非ゼロ終了する
  And   セッション 0 件の場合はクラッシュせず、分析手順を案内する空状態画面（en/ja 対応）が表示される
```

## 受け入れ基準

### 機能・UX
- [x] `saniwalens web [--port <PORT>] [--no-open] [--frozen] [--db <path>]` サブコマンドが追加され、グローバルフラグ（`--harness`, `--profile`, `--language`）と既存の優先順位で連動する
- [x] 既定では `127.0.0.1:0` にバインドし、OS 既定ブラウザで `#exchange=<hex>` 付き URL を開く（`--no-open` で抑止、起動失敗時も URL を stderr に表示して継続）
- [x] 以下 4 ビューが **型付き `Serialize` ペイロード構造体**（`serde_json::Value` の動的組み立てを廃止）として CLI 出力から分離され、CLI `--format json` と Web API の単一ソースになる:
  - `POST /api/auth/exchange`（単回消費・30秒有効の引き換えコードをセッショントークンへ交換）
  - `GET /api/meta`（ハーネス・利用可能ハーネス・`harness_switchable`・プロファイル・解決済み言語・ストア鮮度・プロジェクト一覧・frozen 状態）
  - `GET /api/views/doctor`
  - `GET /api/views/overhead`
  - `GET /api/views/waste`
  - `GET /api/views/inventory`
- [x] クエリパラメータ（`scope=project:<slug>` 等）はパーセントデコードした上で解析する
- [x] ダッシュボード UI（ビルド不要の Vanilla ES Modules + Inline SVG、`include_str!` 埋め込み）が以下を提供する:
  - 起動直後に `location.hash` から引き換えコードを取得・`history.replaceState` で URL から消去し、`POST /api/auth/exchange` でセッショントークンを取得（JS メモリのみに保持）
  - ストーリーカード形式の健康診断（「何が起きているか / なぜ損か / 次の一手」＋実行コマンドコピー）
  - セッション開始時コンテキストの横積み上げバー（`overhead`：設定由来 vs residual の色分けと解説）
  - Config × Usage の 2×2 散布図（`inventory` × `waste`：縦軸＝静的トークン、横軸＝利用回数、Prune ゾーン強調、クリックで詳細解説パネル表示）
  - ハーネス（`harness_switchable` が true のとき）・スコープ（all / global / project）・期間（all / 7d / 30d / カスタム）の動的切替
  - 専門用語（always-on / on-demand / residual / wedge 等）の `?` インライン解説ツールチップ
  - 初期言語の自動連動とヘッダーの `EN / JA` 即時トグル
- [x] 開発用環境変数（`SANIWALENS_WEB_DEV_DIR`）指定時のみディスクからアセット直読みでき、通常起動時はバイナリ埋め込みアセットのみ配信する

### Rust 設計・並行性・エラー処理
- [x] `Arc<WebState>` は `Store` / `Session` を常駐させず（`rusqlite::Connection` は `!Sync`）、owned な `EnvRoots` と起動設定のみを保持し、各 Read リクエストで `OpenMode::ReadOnly` の `Store` を短命に開く
- [x] HTTP クレート依存を薄いアダプタモジュールに隔離し、ルーティング・認証・セキュリティ検証・ハンドラは純粋な値型（`RawRequest` / `RawResponse`）で実装してソケット不要で単体テスト可能にする
- [x] `web` 層専用の `WebError` enum（`400/401/403/404/409/413/500`）を定義し、`Internal(anyhow::Error)` は詳細を stderr にのみ出してレスポンスには内部パスや SQLite 詳細を漏らさない
- [x] 通常リクエストは上限付きスレッドで並列処理し、`SIGINT`/`SIGTERM` で共有 `Arc<AtomicBool>`＋`Server::unblock()` によりクリーン終了する（Slice 3 の SSE 用独立スレッド分離を想定した境界にする）

### セキュリティ・プライバシー
- [x] バインド先は `127.0.0.1` 固定（`0.0.0.0` 不可）
- [x] 起動ごとに `getrandom` で 256-bit `SessionToken([u8; 32])`（`Debug` は `"[REDACTED]"` 出力）を生成し、全 `/api/*`（`/api/auth/exchange` 除く）で固定長バイト配列に対する定数時間比較を行う（不正・欠落は `401`）
- [x] ブラウザ起動 URL には長期セッショントークンではなく **単回消費・30 秒有効の引き換えコード** を渡し、argv 露出リスクを最小化する
- [x] `Host` ヘッダ検証により `127.0.0.1:<port>` / `localhost:<port>` 以外を `403` で拒否する（DNS Rebinding 対策）
- [x] 非 `GET`/`HEAD` リクエストは同一オリジンの `Origin` ヘッダを必須とする（欠落・不一致は `403`）
- [x] リクエストボディ読み込みに `Read::take(MAX_BODY_BYTES + 1)`（既定 64 KiB）の上限を設け、超過時は `413 Payload Too Large` を返す
- [x] 全レスポンスにオフライン強制 `Content-Security-Policy`（`default-src 'self'` 等）と `X-Content-Type-Options: nosniff`、`/api/*` に `Cache-Control: no-store` を付与する
- [x] 外部 URL（CDN・Web フォント等）への参照が埋め込みアセット内に一切存在しない
- [x] HTML/SVG 描画は DOM テキスト API を使用し、未エスケープの `innerHTML` 補間を行わない（XSS 防止）

### アーキテクチャ・配布・ゲート
- [x] 依存スパイクで確認した極小クレート構成（HTTP サーバー + `getrandom` + シグナル処理）が `cargo deny check` を新規例外ゼロで通過する
- [x] `src/cli/mod.rs` には `Command::Web` と 1 行 dispatch のみを置き、`tests/cli_mod_line_budget.rs` を通す
- [x] `tests/cli_help_golden.rs` の `WHOLE_HISTORY` に `"web"` を追加し、既存 11 ビューの `--help` および `--format json` 出力がバイト同一を維持する
- [x] `docs/specs/web.md`・`docs/specs/architecture.md`・`docs/specs/cli.md` を同一 PR で同期し、`tests/prose_reference_gate.rs` を通す
- [x] `flake.nix` の `proseSources` に Web アセットを含め、`nix build`（利用可能なら）および `cargo install --path .` 相当でビルド・テストが通る
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green

## テスト戦略（t_wada スタイル Outside-In）

### E2E テスト
- 実バイナリを `saniwalens web --no-open --port 0 --db <synthetic.db>` で起動し、stderr から URL と `#exchange=...` を抽出 → `POST /api/auth/exchange` でセッショントークン取得 → `/` の 200 & CSP ヘッダ、`/api/meta` と `/api/views/doctor` の JSON 応答、トークンなし `401`、使用済み引き換えコード再利用 `401`、クリーン終了を検証
- `--language ja` / `--language en` での `/api/meta` 初期言語連動を検証
- `--frozen` + DB 未存在時の非ゼロ終了を検証

### 統合テスト
- 合成 SQLite ストアに対するローカルサーバー起動（`127.0.0.1:0`）での全 Slice 1 API コントラクトテスト（`auth/exchange`, `meta`, `doctor`, `overhead`, `waste`, `inventory`）
- 並列スレッドからの同時 Read リクエストがロック競合せず成功することの検証
- `--db` 明示時の `harness_switchable: false` と別ハーネス指定 `409 Conflict`
- CLI `--format json` 出力と Web API JSON 出力のパリティ検証（同一ストア・同一 scope/window で数値・件数・分類が一致）
- 埋め込みアセット検査：外部 `http://` / `https://` リソース参照ゼロ、`en` / `ja` i18n 辞書のキー完全一致

### 単体テスト（ソケット不要の `handle_request(&WebState, &RawRequest)` 駆動）
- `SessionToken` の `Debug` マスク（`"[REDACTED]"`）と定数時間比較（一致・長さ違い・1バイト違い・非 hex 文字列）
- ワンタイム引き換えコードの 1 回消費・期限切れ（注入クロック）・再利用拒否
- `Host` / `Origin` バリデータの境界値（ポート違い、大文字小文字、IPv6、サブドメイン偽装 `127.0.0.1.evil.com`）
- リクエストボディ上限（ちょうど上限は通過、上限+1 は `413`）
- パストラバーサル（`/assets/../` → `404`）と `WebError::Internal` の内部情報非露出
- クエリパラメータのパーセントデコード（`project%3Amy-app`、不正 `%ZZ`、境界値 proptest）
- 型付き ViewModel / ペイロードビルダーの純粋ロジック（空ストア、部分スコープ、residual 計算）

## 実装アプローチ
- **Outside-In**: まず E2E / 統合テストで `saniwalens web` の起動・引き換え認証・API 応答の赤テストを書き、そこからサーバー・セキュリティ・型付きペイロード抽出・UI へと内側を実装する。
- **Red-Green-Refactor**: 各レイヤーで小さく回す。特に既存ビューの型付きペイロード化時は、既存の `render_view_golden` / `e2e_golden_harness` がバイト同一で緑のままであることを毎回確認する。
- **サブエージェント駆動**: 実装フェーズでは `AGENTS.md` に従い `subagent-driven-development` を用いる。

## 見積もり
3 日（Slice 1 MVP 単体）

> **スコープ境界（後続 PBI へ分割）**:
> - Slice 2: 残り 7 ビュー（`failures`, `stuck`, `trend`, `usage`, `models`, `sessions`, `prompts`）の図解 + Read-only SQL エクスプローラ + 単一 HTML スナップショット書き出し
> - Slice 3: `POST /api/analyze`（バックグラウンド実行＋上限付き独立スレッド SSE 進捗）+ `config.toml` GUI 編集 + `cleanup` 管理
> - Slice 4: `optimize` ブリーフィング・Plan ストリーミング・Diff ビジュアルレビュー・選択適用 & バックアップ復元

## 技術的考慮事項
- **依存スパイク結果（2026-11-28 隔離環境で実測済み）**:
  - 確定クレート:
    - `tiny_http = "0.12"`（`v0.12.0`、新規ロック増分: `ascii`, `chunked_transfer`, `httpdate` の 3 クレート + 既存 `log` 再利用）
    - `getrandom = "0.4"`（`v0.4.3`、新規ロック増分: **0** — `Cargo.lock` 既存版と完全一致。`0.3` ではなく `0.4` を指定すること）
    - `ctrlc = { version = "3", features = ["termination"] }`（`v3.5.3`、新規ロック増分: `ctrlc`, `nix`, `dispatch2`, `block2`, `objc2`, `objc2-encode` の 6 クレート）
  - 検証結果: `cargo deny check` 全通過（`advisories ok, bans ok, licenses ok, sources ok`、新規重複バージョン 0、`deny.toml` 変更不要）、クリーン状態からのオフライン `cargo check` 7.67 秒。
  - 注記: 定数時間比較に `subtle` は使わない（`BSD-3-Clause` のため `deny.toml` 許可リスト外）。固定長 `[u8; 32]` に対する非短絡 XOR + `std::hint::black_box` を `SessionToken::verify` に閉じ込める。
- **テスタビリティ**: ルーティング・認証・ハンドラは `RawRequest` / `RawResponse` で HTTP ライブラリから完全隔離し、サーバー本体も `ServerHandle`（バインド済みアドレスと停止シグナルを持つ）としてライブラリ公開する。
- **非機能要件**: オフライン完結・外部通信ゼロ・合成 fixture のみ（`.claude/rules/session-data-privacy.md`）・`unsafe` ゼロ。

## 実装者向け注記

### 現状コードの確認
着手前に以下を確認すること:
```bash
grep -rn "WHOLE_HISTORY" tests/cli_help_golden.rs
wc -l src/cli/mod.rs
cargo deny check
```

### 実装手順（Outside-In 縦スライス順）
1. **外側テスト（RED）**: `saniwalens web --no-open --port 0` の起動・引き換えコード出力・`/api/auth/exchange`・`/`・`/api/meta`・セキュリティ拒否（`401`/`403`/`413`）を検証する統合・E2E テストを書く。
2. **CLI 配線と薄い HTTP アダプタ＋純粋ルーター（GREEN）**: `src/web/` モジュール新設 + `src/cli/mod.rs` へ `Command::Web` と 1 行 dispatch 追加 + `tests/cli_help_golden.rs` の `WHOLE_HISTORY` 更新。`RawRequest`/`RawResponse`・`WebError`・`SessionToken`・`Host`/`Origin`・ボディ上限・CSP を先に実装する。
3. **4 ビューの型付きペイロード化と共通化**: `doctor` / `overhead` / `waste` / `inventory` を明示的な `#[derive(Serialize)]` 構造体へリファクタし、既存の CLI ゴールデンテストと新規の CLI-Web パリティテストを両方 green にする。
4. **ビジュアルダッシュボード + `en`/`ja` 連動**: `src/web/assets/` に ES Modules + Inline SVG（引き換え認証、ストーリーカード、Overhead 積み上げバー、Config×Usage 2×2 散布図、`?` 用語ツールチップ、ハーネス/スコープ/期間フィルタ、`EN/JA` トグル）を実装し、アセット検査テスト（外部 URL ゼロ・i18n キー一致）を通す。
5. **Spec 同期と全ゲート検証**: `docs/specs/architecture.md`、`docs/specs/cli.md`、`docs/specs/web.md`、`flake.nix` を更新し、`cargo fmt --check && cargo clippy --all-targets --all-features -- -D warnings && cargo test && cargo deny check` を通す。

### 落とし穴
- **`tests/cli_mod_line_budget.rs`**: `src/cli/mod.rs` は現在 1,118 行 / 上限 1,135 行（余裕 17 行）。`WebArgs` や起動ロジックは `src/web/` 側へ置き、`cli/mod.rs` には最小限の variant と dispatch だけを書くこと。
- **`tests/prose_reference_gate.rs`**: `docs/specs/*.md` にバッククォート付き `.rs` パスを書く際は実在ファイルのみにすること。
- **`tests/cli_help_golden.rs`**: `Command::Web` を足したら `WHOLE_HISTORY` への `"web"` 追加が必須。
- **`flake.nix` の `proseSources`**: `src/web/assets/*`（`.html`/`.css`/`.js`）は `craneLib.filterCargoSources` に含まれないため、フィルタ追加を忘れると `nix build` が `include_str!` で失敗する。
- **`rusqlite::Connection` の `!Sync`**: `WebState` に `Store` を持たせず、リクエストごとに `OpenMode::ReadOnly` で短命オープンすること。
- **XSS / 文字化け**: トランスクリプト由来の文字列には任意の文字（`<script>` や bidi 制御文字等）が混ざり得る。フロントエンドは必ず `textContent` / `createElementNS` 等で描画すること。

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] CLI `--format json` と Web API のパリティテストおよびセキュリティテストがすべてパスする
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green
- [x] コードレビュー完了（spec compliance + code quality）
- [x] `docs/specs/web.md`・`docs/specs/architecture.md`・`docs/specs/cli.md` および `flake.nix` が更新済み
