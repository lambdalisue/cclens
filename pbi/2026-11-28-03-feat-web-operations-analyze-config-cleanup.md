# PBI: `saniwalens web` ローカル操作基盤（`analyze` SSE 進捗 + `config.toml` 編集 + `cleanup` 管理）（Slice 3）

## ユーザーストーリー
`saniwalens web` を日常的に使う saniwalens ユーザーとして、
ブラウザを閉じずに最新のセッションログを `analyze` で再取り込みし、
既定ハーネス・表示言語・プロファイル（`config.toml`）の編集や、
保存済みプラン・バックアップ（`cleanup`）の整理まで画面上で完結できるようになってほしい。
なぜなら作業のたびにターミナルへ戻ってコマンドを打ち直す手間をなくし、
データ更新から環境管理までを安全かつ視覚的なフィードバック付きで行いたいからだ。

## ビジネス価値
- **ブラウザ完結の運用ループ**: セッション後にボタン 1 つで `analyze` を走らせ、進捗と新規件数を確認した直後に最新グラフへ自動更新できる。
- **設定ミスの防止**: `config.toml` を手書きせずに GUI で安全に編集でき、既存のコメントや未知キーも破壊しない。
- **ストレージ衛生の可視化**: `plans/` と `backups/` に溜まったプライベートファイル（`0600`）の容量と世代数を一目で把握し、安全に整理できる。
- **Slice 4 への共通ジョブ基盤**: 上限付き独立 SSE スレッド＋ジョブ状態管理の土台をここで確立し、`optimize` 実行ストリーミングにそのまま再利用できる。

## 既実装確認結果（フェーズ 0）
着手前に以下を確認済み（2026-11-28）:
- `src/adapter/harness.rs` に `Harness::analyze` seam が存在し、増分取り込み統計 `AnalyzeStats` を返す。
- `src/cli/views/guide.rs` にコメント保持型の安全な TOML 更新関数 `upsert_toml_line`（274 行目付近）が既存。共有モジュールへ切り出せば Web 側と単一ソース化できる。
- `src/cli/cleanup.rs` に純粋な世代選定 `select_victims`、サイズ計算 `format_bytes`、シンボリックリンク越境防止の境界検証 `is_within` が既存。
- `src/store/mod.rs` に `busy_timeout(5s)` が設定済み。

## BDD 受け入れシナリオ

```gherkin
Scenario: ブラウザから analyze を実行して進捗と結果をライブ確認できる
  Given 合成トランスクリプトディレクトリとストアで `saniwalens web` が通常モード（非 `--frozen`）で起動している
  When  ユーザーがヘッダーの「最新を再解析（Analyze）」ボタンを押す
  Then  `POST /api/analyze` がバックグラウンドジョブ ID を即座に返し、他タブの閲覧 API をブロックしない
  And   SSE ストリーム経由で進捗と完了統計（新規・更新・スキップ件数）が画面に表示され、完了後にダッシュボードが自動更新される

Scenario: 同一ハーネスでの analyze 二重実行と `--frozen` 時の実行を拒否する
  Given 対象ハーネスで `analyze` ジョブが実行中、または `saniwalens web --frozen` で起動している
  When  ユーザーが `POST /api/analyze` を送信する
  Then  `409 Conflict` と理由コード（`already_running` / `frozen_mode`）が返り、画面にわかりやすい案内が表示される

Scenario: GUI から config.toml の既定ハーネス・言語・プロファイルを安全に編集できる
  Given 既存コメントとカスタム設定を含む `config.toml` が存在する
  When  ユーザーが設定画面で `default_harness` や `language` を変更、またはプロファイルを追加・保存する
  Then  `POST /api/config` が検証済みの値のみを安全な TOML upsert で書き込む
  And   既存のコメントや未知キーは保持され、保存後に UI の初期言語・プロファイル一覧へ即時反映される

Scenario: cleanup 画面で保存済みプランとバックアップを一覧確認・世代整理できる
  Given `$XDG_STATE_HOME/saniwalens/plans/` と `backups/` に複数世代のファイルが存在する
  When  ユーザーが管理画面で一覧を確認し、「最新 2 世代を残して削除」を実行する
  Then  削除前のプレビュー（対象件数・解放見込みサイズ）を経て、最新 2 世代のみが残り古い世代が安全に削除される
  And   `plans/` / `backups/` 外のパスやシンボリックリンク先には一切触れない
```

## 受け入れ基準

### ジョブ基盤・`analyze` SSE
- [x] `POST /api/analyze`（`Origin` + トークン必須）がハーネス単位のインフライト排他（`Mutex<HashSet<Harness>>`）を取得し、`std::thread::spawn` でバックグラウンド実行して `202 Accepted`（`{ "job_id": "..." }`）を返す
- [x] 二重起動または `--frozen` 時は `409 Conflict` を返す
- [x] `GET /api/jobs/:id/events`（SSE）が以下を満たす:
  - 通常リクエスト用スレッドとは別の **上限付き独立 SSE スレッド（例: 最大 4 接続）** で処理され、SSE 接続中も通常 API がブロックされない
  - `mpsc::Receiver::recv_timeout(250ms)` で共有 `Arc<AtomicBool>` シャットダウンフラグを監視し、`SIGINT`/`SIGTERM` 時に即座に `Ok(0)`（EOF）を返してプロセスがハングせず終了する
  - 認証は `fetch` ストリーミング + `X-Saniwalens-Token` ヘッダで行い、クエリ文字列に長期セッショントークンを載せない
  - 完了済みジョブ履歴は上限件数（例: 直近 32 件）で古いものから破棄しメモリリークを防ぐ
- [x] `analyze` 実行中に別スレッドから Read API（`OpenMode::ReadOnly`）を呼んでもパニックやデッドロックが起きない

### `config.toml` GUI 編集
- [x] `src/cli/views/guide.rs` の安全な TOML upsert ロジックを共有モジュールへ抽出し、CLI guide と Web API が同じ実装を使う（既存 `guide_flow.rs` テストはバイト同一維持）
- [x] `GET /api/config` が現在の `config.toml` 内容（存在有無、解決済み `default_harness`, `language`, `profiles`, パス）を返す
- [x] `POST /api/config`（`Origin` + トークン必須）がバリデーション（既知ハーネス・既知言語・妥当なプロファイル名・パストラバーサル/制御文字拒否）の上で書き込み、既存コメントと未知キーを保持する
- [x] ヘッダーの言語トグルから「この言語を既定として保存」を 1 クリックで行える

### `cleanup` 管理
- [x] `GET /api/cleanup` が `src/cli/cleanup.rs` の一覧ロジックを流用して `plans` / `backups` の世代一覧（ファイル名、サイズ、更新日時、合計容量）を返す
- [x] `POST /api/cleanup`（`Origin` + トークン必須、ボディ `{ "keep": N, "dry_run": bool }`）が `select_victims` と `is_within` を使って対象を判定・削除し、`dry_run: true` で削除前プレビューを返す
- [x] `--frozen` 時は `POST /api/cleanup` を許可するか拒否するかを明確に仕様化し（推奨: 破壊的操作のため `--frozen` 時は `409 Conflict`）、テストで固定する

### 品質・ゲート
- [x] すべての `POST` エンドポイントで `Origin` 検証・トークン検証・`64 KiB` ボディ上限が強制される
- [x] `docs/specs/web.md` を更新し、`tests/prose_reference_gate.rs` を通す
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green

## テスト戦略（t_wada スタイル Outside-In）

### E2E テスト
- 実バイナリ起動（合成 projects dir + 一時 `XDG_STATE_HOME` / `XDG_CONFIG_HOME`）で `POST /api/analyze` → SSE 完了受信 → `/api/views/doctor` に新規セッション反映を一気通貫検証
- `--frozen` 起動時の `POST /api/analyze` / `POST /api/cleanup` の `409 Conflict` を検証

### 統合テスト
- **SSE 並行性・終了テスト**: SSE 接続を開いた状態で同時に `GET /api/meta` が即座に `200` で返ること、および `ServerHandle::shutdown()` 呼び出し後に SSE スレッドを含め 1 秒以内に完全終了すること
- **ハーネス二重起動排他テスト**: 同一ハーネスへの連続 `POST /api/analyze` で 2 件目が `409 Conflict` になること
- **`config.toml` ラウンドトリップテスト**: コメント・未知キー入りの既存ファイルに対し `POST /api/config` で更新してもコメントと未知キーが損なわれないこと
- **`cleanup` 境界テスト**: `dry_run: true` で無削除、`dry_run: false` で古い世代のみ削除、シンボリックリンクが `plans/` 外を指してもターゲットを削除しないこと

### 単体テスト（`RawRequest` / `RawResponse` 駆動）
- `POST /api/config` の不正ハーネス・不正言語・不正プロファイル名（空白/制御文字/`]` 等）の `400 Bad Request`
- `POST /api/cleanup` の `keep` 境界値（`0`, 最大値超過、負数/不正 JSON）
- ジョブマネージャの履歴上限（32 件超過時の eviction）と SSE 同時接続数上限超過時の `429 Too Many Requests` / `503 Service Unavailable`

## 実装アプローチ
- **Outside-In**: まず「SSE を開いたまま他 API が詰まらず、シャットダウンで綺麗終了する」統合テストと `POST /api/analyze` の赤テストを書き、ジョブ基盤 → `analyze` → `config` → `cleanup` の縦スライス順に緑にする。
- **依存追加ゼロ**: Slice 1 のクレート構成（`tiny_http`, `getrandom`, `ctrlc`）のみで完結する。

## 見積もり
3 日（Slice 1 完了後に着手可能。Slice 2 と独立しているため順序入れ替えも可）

## 技術的考慮事項
- **依存関係**: Slice 1 完了が前提（Slice 2 とは独立）。
- **`config.toml` の原子的書き込み**: 既存書き込みパスと整合しつつ、一時ファイル作成→rename（または既存プライベートファイル書き込みヘルパー）で途中クラッシュによるファイル破損を防ぐ。
- **SSE フォーマット**: `Content-Type: text/event-stream`, `Cache-Control: no-store`, `X-Accel-Buffering: no`。`tiny_http::Response::new` にカスタム `impl Read` を渡して chunked 転送でイベント単位にフラッシュされることを統合テストで確認する。

## 実装者向け注記

### 現状コードの確認
```bash
grep -rn "upsert_toml_line" src/cli/views/guide.rs
grep -rn "pub fn " src/cli/cleanup.rs
```

### 実装手順（Outside-In 縦スライス順）
1. **外側テスト（RED）**: `POST /api/analyze` + SSE ストリーム＋並行 Read＋シャットダウン終了テスト、および `config`/`cleanup` の統合テストを書く。
2. **ジョブ管理＋独立 SSE スレッド実装**: `JobManager`（`Arc<Mutex<...>>`、ハーネス排他、上限付き履歴）と `SseStreamReader`（`recv_timeout` + `AtomicBool` 監視、最大同時接続数ガード）を実装する。
3. **`POST /api/analyze` 配線**: `Harness::analyze` をワーカー上で実行し、進捗/完了 `AnalyzeStats` を SSE へ配信する。
4. **`config.toml` upsert 抽出 & API 実装**: `guide.rs` の `upsert_toml_line` を共有化し、`GET/POST /api/config` と設定画面 UI を実装する。
5. **`cleanup` API & 管理 UI 実装**: `src/cli/cleanup.rs` の純粋関数と安全な削除パスを再利用し、`GET/POST /api/cleanup` と確認付き整理 UI を実装する。
6. **Spec 同期・全ゲート検証**: `docs/specs/web.md` を更新し、全テスト・lint・`cargo deny check` を通す。

### 落とし穴
- **SSE での `tiny_http` バッファリング**: `impl Read` が 1 回で複数イベントを詰めるのではなく 1 チャンクずつ返さないとブラウザに即時届かない。統合テストで「完了前に中間イベントを受信できること」を必ず検証すること。
- **`guide_flow.rs` のバイト同一回帰**: `upsert_toml_line` を移動しても既存の TUI テスト（`tests/guide_flow.rs`）が 1 バイトも変わらないことを確認すること。
- **`--db` 明示時の `POST /api/analyze`**: `--db` 明示起動時は明示された DB と既定ハーネスに対してのみ `analyze` を許可し、別ハーネス指定は `409 Conflict` にすること。

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] SSE 接続中の並行 Read および `SIGINT`/シャットダウン時の即時終了が統合テストで証明されている
- [x] `config.toml` のコメント/未知キー保持と `cleanup` のパス境界安全性がテストされている
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green
- [x] コードレビュー完了・ドキュメント更新済み
