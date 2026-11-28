# PBI: `saniwalens web` 全ビュー可視化 + SQL エクスプローラ + HTML スナップショット書き出し（Slice 2）

## ユーザーストーリー
`saniwalens web` で健康診断と設定マップを確認したユーザーとして、
摩擦・スタック・トレンド・利用推移・モデル/セッション別コスト・プロンプト傾向もすべて
Web ダッシュボード上で図解・深掘りし、さらに任意の読み取り専用 SQL 探索と
閲覧中レポートの単一 HTML 保存ができるようになってほしい。
なぜなら「何が重いか」を見つけたあとに「いつから増えたか」「どのツール・ファイルで詰まっているか」を
同じ画面でシームレスに裏取りし、設定変更の前後比較や記録保存まで完結させたいからだ。

## ビジネス価値
- **CLI 全 11 ビューのビジュアル網羅**: CUI と Web の機能ギャップをなくし、どの観点の調査でも Web 上で完結できる。
- **アドホック分析の敷居低減**: プリセット付き SQL エクスプローラにより、スキーマを暗記していなくても `tool_errors` などの深掘り・CSV/JSON 出力ができる。
- **記録・共有の容易化**: 設定改善の Before/After を自己完結 HTML 1 枚として手元に残せる（サーバー停止後もオフラインで閲覧可能）。

## 既実装確認結果（フェーズ 0）
着手前に以下を確認済み（2026-11-28）:
- Slice 1 PBI（`pbi/2026-11-28-01-feat-web-dashboard-mvp.md`）が 4 ビュー（`doctor`, `overhead`, `waste`, `inventory`）のみを対象とし、残り 7 ビュー・SQL・HTML 書き出しを Slice 2 へ分離済み。
- CLI 側には以下 7 ビューと `sql` が既存:
  - `src/cli/views/{failures,stuck,trend,usage,models,sessions,prompts}.rs`
  - `src/cli/mod.rs` の `fn sql`（`OpenMode::ReadOnly`、行数上限契約は `tests/sql_row_limit.rs` が pin 済み）
- `src/cli/views/trend.rs` はすでに型付きペイロード構成済み（`tests/trend_json_golden.rs` で pin）。他 6 ビューの JSON 生成箇所の型付き化が必要。

## BDD 受け入れシナリオ

```gherkin
Scenario: 残り 7 ビューすべてがビジュアル解説付きで探索できる
  Given Slice 1 の `saniwalens web` が合成データ入りストアで起動している
  When  ユーザーがナビゲーションから「トレンド」「摩擦・スタック」「利用・モデル・セッション」「プロンプト」各タブを開き、スコープや期間を切り替える
  Then  `trend` の 2 期間比較チャート、`failures` / `stuck` のプロジェクト×カテゴリ別内訳、`usage --by` の時系列グラフ、`models` / `sessions` のコスト分布、`prompts` の行動構成比が SVG 図解と `en`/`ja` 解説付きで表示される
  And   各 API レスポンスは同条件の CLI `--format json` と数値・分類が一致する
  And   opencode の `prompts` 等、ハーネス非対応ビューでは欠損理由を正直に案内する（ゼロ埋めしない）

Scenario: 読み取り専用 SQL エクスプローラでアドホッククエリを実行・出力できる
  Given `saniwalens web` が起動している
  When  ユーザーが SQL タブでプリセットまたは任意の `SELECT` クエリを実行する
  Then  `OpenMode::ReadOnly` でクエリが実行され、結果テーブルと件数（上限超過時は切り詰め警告）が表示される
  And   結果を CSV または JSON としてダウンロードできる

Scenario: SQL エクスプローラで書き込み系 SQL を拒否する（セキュリティ・安全性境界）
  Given `saniwalens web` が起動している
  When  ユーザーが `DELETE FROM events` や `DROP TABLE sessions` 等の更新系 SQL を `POST /api/sql` へ送信する
  Then  SQLite の読み取り専用接続により実行が拒否され、`400 Bad Request` の安全なエラー JSON が返る
  And   ストアの行は 1 件も変更されない

Scenario: 閲覧中のダッシュボードを自己完結 HTML スナップショットとして保存できる
  Given ユーザーがダッシュボード上で特定ハーネス・スコープ・言語のレポートを閲覧している
  When  「HTML スナップショット保存」を実行する
  Then  外部 CDN 参照ゼロ・セッショントークン非含有の単一 HTML ファイルがダウンロードされる
  And   サーバーを停止した状態でもブラウザでその HTML を開いて同じ図解・解説を閲覧できる
```

## 受け入れ基準

### バックエンド API・型付きペイロード
- [x] 残り 7 ビューの型付き `Serialize` ペイロードを CLI 出力から分離し、CLI `--format json` と以下 7 エンドポイントの単一ソースにする:
  - `GET /api/views/failures?harness=&scope=&last=&since=&until=`
  - `GET /api/views/stuck?harness=&last=&since=&until=`
  - `GET /api/views/trend?harness=&last=&since=&until=`
  - `GET /api/views/usage?harness=&by=&last=&since=&until=`
  - `GET /api/views/models?harness=&last=&since=&until=`
  - `GET /api/views/sessions?harness=&last=&since=&until=`
  - `GET /api/views/prompts?harness=&last=&since=&until=`
- [x] ハーネス制約（例: opencode で `prompts` 未対応、opencode/kilocode で subagent 分割なし）を `capabilities` または構造化ギャップ情報として正直に返し、推測値で埋めない
- [x] `POST /api/sql` が以下を満たす:
  - 必ず `OpenMode::ReadOnly` で開いた接続で実行する（`INSERT`/`UPDATE`/`DELETE`/`DROP`/`ATTACH`/`PRAGMA` 書き込みを構造的に防止）
  - 既存 `saniwalens sql` と同じ行数上限・タイムアウト境界（クエリ中断または制限）と `64 KiB` ボディ上限を守る
  - クエリ結果（`columns`, `rows`, `truncated`, `row_count`, `elapsed_ms`）を構造化 JSON で返す
  - `Origin` 検証および `X-Saniwalens-Token` 検証を必須とする

### フロントエンド可視化・UX
- [x] 以下の Inline SVG 図解と `en`/`ja` 解説を提供する（外部ライブラリ・CDN ゼロ）:
  - **トレンド（`trend`）**: 前期間 vs 今期間のデルタ棒グラフ・増減ハイライトカード（改善＝緑、悪化＝赤、用語 `?` 解説）
  - **摩擦・スタック（`failures` / `stuck`）**: ツール×エラー種別の横積み上げバー、プロジェクト別集中度、繰り返し編集ファイル（thrash）のバースト一覧と改善ヒント
  - **利用・モデル・セッション（`usage` / `models` / `sessions`）**: 時間バケット切替（`year`/`month`/`week`/`day`/`hour`）対応の時系列棒/折れ線グラフ、モデル別メイン/サブエージェント内訳、高コストセッションの散布/ランキング一覧
  - **プロンプト（`prompts`）**: `steer` / `correct` / `question` / `instruct` の構成比バーと反復テンプレート候補（スキル化候補）の展開カード
- [x] **SQL エクスプローラ画面**:
  - スキーマ参照（`sqlite_master` 相当の読み取り専用一覧）と初心者向けプリセットクエリ集（`en`/`ja` 説明付き）
  - ソート可能な結果テーブル、CSV（RFC 4180 エスケープ + CSV インジェクション対策）・JSON ダウンロード
- [x] **単一 HTML スナップショット書き出し**:
  - 現在の表示データ・スタイル・SVG 描画ロジックを単一 HTML にバンドルしてクライアント側ダウンロード（外部 URL ゼロ）
  - 認証トークン・引き換えコード・ローカルサーバー URL を出力 HTML に一切含めない

### 品質・ゲート
- [x] 既存 11 ビューの CLI `--help` および `--format json` ゴールデンテストがバイト同一を維持する
- [x] `docs/specs/web.md`（Slice 2 完了状態の同期）を更新し、`tests/prose_reference_gate.rs` を通す
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green

## テスト戦略（t_wada スタイル Outside-In）

### E2E テスト
- 実バイナリで `saniwalens web --no-open --port 0` を起動し、残り 7 ビュー API と `POST /api/sql`（正常 `SELECT` および更新系拒否）を通し検証

### 統合テスト
- 合成 SQLite ストアに対し、7 ビューすべての CLI `--format json` vs Web API JSON パリティテスト
- `POST /api/sql`: 正常クエリ、行数上限到達時の `truncated: true`、更新系 SQL（`DELETE`, `INSERT`, `PRAGMA user_version = 1`, `ATTACH DATABASE`）の拒否と DB 無改変の検証
- 非対応ハーネス（opencode の `prompts` 等）での正直なギャップ応答テスト

### 単体テスト（`RawRequest` / `RawResponse` 駆動）
- `usage` の `--by` 不正値、`trend` の `--until` 単独指定エラー等のクエリパラメータ検証
- SQL エラーメッセージのサニタイズ（構文エラーは `400` で返しつつ内部パスは漏らさない）
- スナップショット生成・CSV セルエスケープ・i18n 辞書 (`en`/`ja`) キー完全一致テスト

## 実装アプローチ
- **Outside-In**: 7 ビューのパリティテストと `POST /api/sql` 安全性テスト（RED）から開始し、型付きペイロード抽出 → ルート配線 → SVG 図解＆SQL UI ＆スナップショットの順に進める。
- **依存追加ゼロ**: Slice 1 のクレート構成のまま追加クレートなしで実装する。

## 見積もり
3 日（Slice 1 完了後に着手）

## 技術的考慮事項
- **依存関係**: Slice 1（`pbi/2026-11-28-01-feat-web-dashboard-mvp.md`）完了が前提。新規クレート追加なし。
- **`prompts` ビューのプライバシーと読み取り**: `prompts` は `events.prompt` の `(source_path, source_line)` ポインタからトランスクリプトを再読する設計（`docs/specs/architecture.md`）。欠損・ローテート済みファイルはエラーではなく pruned 計上とする既存契約をそのまま引き継ぐこと。
- **SQL 安全性**: `OpenMode::ReadOnly` に加えて `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` の多層防御を検討し、長時間フルスキャン対策として `Connection::progress_handler` で一定時間超過を中断できる構造にするとさらに堅い。

## 実装者向け注記

### 現状コードの確認
```bash
ls -la src/cli/views/
grep -rn "fn sql" src/cli/
cat tests/sql_row_limit.rs | head -n 60
```

### 実装手順（Outside-In 縦スライス順）
1. **外側テスト（RED）**: 7 ビューの CLI-Web パリティ統合テストと、`POST /api/sql` の正常/更新拒否/上限切り詰めテストを書く。
2. **残り 6 ビューの型付きペイロード化**: `trend.rs` を手本に `failures`, `stuck`, `usage`, `models`, `sessions`, `prompts` のペイロード構造体を切り出し、既存 CLI ゴールデンテストのバイト同一を維持したまま Web API を接続する。
3. **`POST /api/sql` 実装**: 既存の `sql` ロジック（行上限・型変換）を共有化し、`OpenMode::ReadOnly` + `Origin` + トークン検証付きで公開する。
4. **フロントエンド図解・SQL UI・HTML 書き出し**: 各ビューの Inline SVG コンポーネント、SQL プリセット＆テーブル＆CSV/JSON エクスポート、単一 HTML スナップショット生成（トークン非含有テスト込み）を実装する。
5. **Spec 同期・全ゲート検証**: `docs/specs/web.md` を更新し、全テスト・lint・`cargo deny check` を通す。

### 落とし穴
- **CSV インジェクション**: `=`, `+`, `-`, `@` で始まるセルを Excel 等で開く際の対策として、CSV エクスポート時は適切にクォート・エスケープすること。
- **HTML スナップショットへのトークン混入**: `window.__SANIWALENS_TOKEN__` や `sessionStorage` 相当を絶対にシリアライズ対象に含めないこと。
- **既存 `trend` の `PairArgs` 契約**: `trend` は `--until` 単独指定を禁止している（`docs/specs/cli.md`）。Web API のクエリ解析でも同じエラー契約を保つこと。

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 全 11 ビューで CLI `--format json` と Web API のパリティが取れている
- [x] `POST /api/sql` の読み取り専用保証（更新系拒否＋DB無改変）がテストで証明されている
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green
- [x] コードレビュー完了・ドキュメント更新済み
