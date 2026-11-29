# PBI: `saniwalens web` 最適化ワークフロー統合（ブリーフィング + Plan ストリーミング + Diff 選択適用 & ロールバック）（Slice 4）

## ユーザーストーリー
`saniwalens web` で最適化ポイントを把握したユーザーとして、
画面上からそのまま最適化ブリーフィングを確認し、AI アドバイザーによる変更プランを生成して
ファイル単位のビジュアル Diff を目視レビューしたうえで、
納得した項目だけを自動バックアップ付きで適用（必要ならワンクリック復元）できるようになってほしい。
なぜなら「見る・理解する」だけでなく「安全に直す・戻せる」までが一気通貫で繋がって初めて、
設定最適化のサイクルを安心して回せるからだ。

## ビジネス価値
- **分析から改善までの摩擦ゼロ化**: 健康診断カードで見つけた問題から 1 クリックでブリーフィング確認・プラン生成へ進める。
- **心理的安全性の確保**: 設定ファイルの自動書き換えに対する不安を、**「根拠表示 → ビジュアル Diff → チェックボックス選択 → 事前チェックサム検証 → `0600` バックアップ作成 → ワンクリックロールバック」** の多層安全設計で解消する。
- **ハーネス差異の吸収**: Headless ハーネス（`opencode` 等）ではブラウザ完結のプラン生成〜適用を、Interactive ハーネス（`claude`, `kilocode`）ではブリーフィング確認＋そのまま貼れる実行コマンド提供を実現し、全ハーネスで一貫した体験を提供する。

## 既実装確認結果（フェーズ 0）
着手前に以下を確認済み（2026-11-28）:
- `src/core/optimize.rs` に純粋なブリーフィング組み立てロジック（`AdvisorLanguage` 対応）が既存。
- `src/cli/deliver.rs` に `DeliveryPlan`、`BriefingFile`（`0600` プライベート一時ファイル RAII ガード）が既存。
- `src/cli/headless.rs` に `HeadlessRun`（子プロセスとハートビートを Drop 時に確実に停止・reap する RAII ガード）が既存。
- `src/cli/handoff.rs` に `plans/` および `backups/` ディレクトリ解決（`$XDG_STATE_HOME/saniwalens/` 配下、`0600` 作成）が既存。
- ブラウザからの選択的 Diff 適用・TOCTOU チェックサム検証・マニフェスト付きバックアップロールバックは未実装（本 PBI で新設）。

## BDD 受け入れシナリオ

```gherkin
Scenario: 選択スコープと言語の最適化ブリーフィングを画面でプレビューできる
  Given 改善候補を含む合成ストアで `saniwalens web` が起動している
  When  ユーザーが対象ハーネス・スコープ・言語（`en` / `ja`）を選び「ブリーフィングを生成」を実行する
  Then  `POST /api/optimize/briefing` が `core::optimize` と同一のブリーフィング本文と、CLI で実行可能な同等コマンドを返す
  And   画面上でブリーフィング内容を確認でき、Interactive ハーネス（`claude` / `kilocode`）の場合は実行コマンドをワンクリックでコピーできる

Scenario: Headless ハーネスで最適化プランを生成し進捗をライブ確認できる
  Given Headless ハーネス（例: `opencode`、テスト時は合成スタブプロセス）で `saniwalens web` が通常モードで起動している
  When  ユーザーが「最適化プランを生成」を実行する
  Then  `POST /api/optimize/plan` が `HeadlessRun` ガード越しにバックグラウンド実行を開始し、SSE で進捗イベントを配信する
  And   完了後にプランが `$XDG_STATE_HOME/saniwalens/plans/` へ `0600` で保存され、ファイル変更項目ごとのビジュアル Diff（before / after）と事前チェックサムが表示される

Scenario: Diff を確認して選択した項目だけをバックアップ付きで適用し、ロールバックできる
  Given 2 件のファイル変更提案（A, B）を含むプランが画面に表示されている
  When  ユーザーが項目 A のみにチェックを入れて「適用」を実行し、その後「この世代をロールバック」を実行する
  Then  適用前に `$XDG_STATE_HOME/saniwalens/backups/<generation>/` へ元のファイル A とマニフェストが `0600` で保存され、ファイル A だけが更新されファイル B は無変更である
  And   ロールバック実行後はファイル A が適用前のバイト列に完全復元される

Scenario: 許可外パスへの書き込み・外部変更（TOCTOU）・`--frozen` 時適用を拒否する（セキュリティ・安全性境界）
  Given 最適化プランに許可された設定ルート外のパス（例: `~/.ssh/authorized_keys` や `../../etc/hosts`）、またはプレビュー後に外部編集されたファイルが含まれている
  When  ユーザーが `POST /api/optimize/apply` を送信する
  Then  許可ルート外のパスは `403 Forbidden` で拒否され、ファイルシステムは一切変更されない
  And   プレビュー時の事前チェックサムと不一致のファイルは `409 Conflict`（`file_changed_since_preview`）で拒否される
  And   `--frozen` モードでの `plan` / `apply` / `rollback` はすべて `409 Conflict` で拒否される
```

## 受け入れ基準

### ブリーフィング・プラン生成
- [x] `POST /api/optimize/briefing`（`Origin` + トークン必須）が既存の `core::optimize` を呼び出してブリーフィング本文・対象項目サマリ・ハーネス実行モード（`interactive` / `headless`）・CLI 再現コマンドを返す
- [x] `POST /api/optimize/plan`（Headless ハーネス向け、`Origin` + トークン必須）が以下を満たす:
  - 既存の `BriefingFile`（`0600` ポインタファイル）と `HeadlessRun` RAII ガード（子プロセス強制回収・タイムアウト境界・`SIGINT` 時の確実な停止）を再利用する
  - Slice 3 のジョブ基盤＋SSE 経由で進捗（経過時間・イベント数・ログ抜粋）を配信し、プロセス異常終了やタイムアウトを構造化エラーで通知する
  - プランテキストを `$XDG_STATE_HOME/saniwalens/plans/` に `0600` で保存し、構造化された変更提案（対象パス、変更種別、before/after テキスト、SHA-256 事前チェックサム、proposal-only 項目）を返す
  - Interactive ハーネスに対して呼ばれた場合は `409 Conflict` で理由と代替手順（ブリーフィング＋CLI コマンド）を返す

### 安全な選択適用・バックアップ・ロールバック
- [x] `POST /api/optimize/apply`（`Origin` + トークン必須）が以下をすべて満たす:
  - **許可パス境界（Allowlist）**: 書き換え対象は正規化後の実パス（シンボリックリンク解決後）が「対象ハーネスのグローバル設定ルート（例: `~/.claude`, `~/.config/opencode`, `~/.config/kilo`）」または「ストアに記録された既知プロジェクトルート配下の設定ファイル（`.claude/`, `CLAUDE.md`, `AGENTS.md`, `.kilorules`, `kilo.json` 等）」に収まるもののみ許可。範囲外・シンボリックリンク越境は全件ロールバック前に `403 Forbidden` で拒否する
  - **TOCTOU 防止**: リクエストに含まれる各ファイルの事前 SHA-256 チェックサムを適用直前に再検証し、1 件でも不一致なら何も書かずに `409 Conflict` で中断する
  - **バックアップ世代とマニフェスト**: 変更前に `$XDG_STATE_HOME/saniwalens/backups/<timestamp-id>/` を `0700` で作成し、変更前ファイル群と復元用マニフェスト（元パス・変更前ハッシュ・適用後ハッシュ・作成時刻・`0600`）を保存する
  - **原子的置換**: 同一ディレクトリ内の一時ファイルへ書き込み後 `rename`（パーミッション維持）し、途中失敗時は既適用分を自動ロールバックしてエラーを返す
- [x] `POST /api/optimize/rollback`（`Origin` + トークン必須）が指定バックアップ世代のマニフェストを検証し、境界チェック＋現在ファイルとのハッシュ照合（外部編集済みなら確認フラグなしは `409 Conflict`）を経て元ファイルへ復元する
- [x] `--frozen` モードでは `POST /api/optimize/plan`、`apply`、`rollback` をすべて `409 Conflict` で拒否する（`briefing` の読み取りプレビューのみ許可）

### フロントエンド UX
- [x] 健康診断（`doctor`）および `waste` カードから「この内容を最適化へ」の導線を提供する
- [x] 最適化画面に以下を実装する（`en`/`ja` 対応、外部ライブラリゼロ）:
  - ブリーフィングの折りたたみプレビューと CLI 再現コマンドのワンクリックコピー
  - Headless プラン生成の SSE 進捗バー＋キャンセル/待機表示
  - ファイル単位のビジュアル Diff ビューア（行単位の追加＝緑・削除＝赤のハイライト、`textContent` による安全な描画）
  - 項目ごとのチェックボックス選択、proposal-only 項目（自動適用不可）の明確な区別
  - 適用確認モーダル（バックアップ保存先の明示）と、適用履歴からのワンクリックロールバック UI

### 品質・ゲート
- [x] `docs/specs/web.md`・`docs/specs/cli.md` を同期し、`tests/prose_reference_gate.rs` を通す
- [x] `verify-safety-claims` 相当の検証: 許可パス境界・TOCTOU チェックサム・ロールバック復元をそれぞれ「ガードを壊したらテストが落ちる」レベルで自動テスト固定する
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green

## テスト戦略（t_wada スタイル Outside-In）

### E2E テスト
- 合成ストア＋一時設定ディレクトリ＋スタブアドバイザープロセスで、`briefing` → `plan`（SSE 完了）→ Diff 取得 → 項目選択 `apply` → バックアップ生成確認 → `rollback` で元バイト完全復元までを一気通貫検証
- サーバー停止（`SIGINT`）時に実行中のスタブ子プロセスが確実に reap されゾンビ化しないことを検証

### 統合テスト
- **セキュリティ・境界テスト**:
  - 許可ルート外パス（絶対パス、相対 `..`、ルート外を指すシンボリックリンク）の `403 Forbidden` とファイル無改変
  - TOCTOU テスト：プレビュー後にファイルを 1 バイト書き換えてから `apply` → `409 Conflict` と全ファイル無改変
  - 途中失敗ロールバック：2 件中 2 件目が失敗した場合に 1 件目も元に戻ること
  - ロールバック時の外部編集検知（マニフェストの適用後ハッシュ不一致 → `409 Conflict`）
  - `--frozen` 時の `plan` / `apply` / `rollback` の `409 Conflict`
- Interactive ハーネス（`claude`）での `POST /api/optimize/plan` が `409 Conflict` になり、ブリーフィングとコマンド案内を返すこと

### 単体テスト（`RawRequest` / `RawResponse` および純粋関数）
- 許可パス判定（グローバル設定ルート・プロジェクト設定ファイル・シンボリックリンク・Windows/Unix パス正規化・境界値）
- プランテキスト → 構造化変更提案パーサ（有効な diff、破損ブロック、proposal-only 混在、バイト上限超過）
- SHA-256 事前チェックサム照合および行単位 Diff 生成ロジック
- マニフェストのシリアライズ/デシリアライズと改ざん・欠損フィールド拒否

## 実装アプローチ
- **Outside-In**: まずセキュリティ境界テスト（許可パス外拒否・TOCTOU 拒否・ロールバック復元）とスタブプロセス E2E（RED）から着手し、純粋なパス/チェックサム/パーサ層 → バックアップ・適用トランザクション → HTTP API → Diff UI の順に構築する。
- **サブプロセス抽象化**: 既存の `AdvisorLaunch` トレイト（`src/cli/deliver.rs`）と `HeadlessRun` を再利用し、テスト時は決定論的なスタブで高速・安定検証する。

## 見積もり
4 日（Slice 3 完了後に着手。複雑度が高いため着手前に Diff プラン形式の詳細を小さく確認してから進める）

## 技術的考慮事項
- **依存関係**: Slice 1・Slice 3（ジョブ管理＋SSE 基盤）完了が前提。
- **SHA-256 計算**: チェックサム用に新規クレートを足す場合は `cargo deny check` ゲートを通すこと（または依存ゼロの極小純粋 Rust SHA-256 実装〜70 行で `deny.toml` 影響ゼロにする選択肢も有力）。
- **プラン構造化フォーマット**: Headless アドバイザーが出力するプランは自然言語を含むため、「構造化パッチとして安全に解析できた項目（適用可能）」と「解析できない / 手動判断が必要な項目（proposal-only）」を厳格に分離し、曖昧な推測で自動編集しないこと。
- **プロセス寿命管理**: ブラウザタブが閉じられても子プロセスが孤立しないよう、タイムアウトとサーバー終了時の `HeadlessRun` drop による確実な kill/wait を保証する。

## 実装者向け注記

### 現状コードの確認
```bash
grep -rn "pub.*fn " src/cli/handoff.rs src/cli/headless.rs src/cli/deliver.rs
```

### 実装手順（Outside-In 縦スライス順）
1. **外側テスト（RED）**: 許可パス境界拒否・TOCTOU 拒否・選択適用＆ロールバック・スタブ `HeadlessRun` の統合/E2E テストを書く。
2. **純粋安全性コア実装**: 許可設定パス判定、SHA-256 チェックサム、行単位 Diff、プラン抽出（適用可能 vs proposal-only 分離）を純粋関数＋単体テストで実装する。
3. **バックアップ付き適用・ロールバック層**: `$XDG_STATE_HOME/saniwalens/backups/<gen>/` への `0600` マニフェスト保存、原子的ファイル置換、途中失敗時の自動巻き戻し、`rollback` 復元を実装する。
4. **API 配線**: `POST /api/optimize/{briefing,plan,apply,rollback}` を Slice 3 のジョブ基盤＋SSE・`HeadlessRun` と接続する。
5. **Diff レビュー & 適用 UI**: ブリーフィング表示、SSE 進捗、行 Diff ハイライト、チェックボックス選択適用、バックアップ世代ロールバック UI（`en`/`ja` 対応）を実装する。
6. **Spec 同期・安全性検証・全ゲート確認**: `docs/specs/web.md` / `cli.md` を更新し、全テスト・lint・`cargo deny check` を通す。

### 落とし穴
- **シンボリックリンク経由の TOCTOU**: パス検証は親ディレクトリ含めて正規化し、リンク先が許可ルート外へ抜ける場合は必ず拒否すること。
- **シークレット保護**: `plans/`・`backups/` のファイルとディレクトリは必ず既存のプライベート権限ヘルパー（`0700`/`0600`）で作成し、ログやエラー応答にファイル本文をダンプしないこと。
- **ファイル削除の扱い**: プランが「未使用スキルの削除」を提案する場合も、必ずバックアップ世代に元ファイルを退避したうえで削除し、ロールバックで元パスへ再作成できるようにすること。

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 許可パス境界・TOCTOU・途中失敗巻き戻し・ロールバック復元の安全性主張がすべて実テストで裏付けられている
- [x] `HeadlessRun` による子プロセス回収がタイムアウト・異常終了・`SIGINT` の全経路でテストされている
- [x] `cargo fmt --check`、`cargo clippy --all-targets --all-features -- -D warnings`、`cargo test`、`cargo deny check` がすべて green
- [x] コードレビュー完了・ドキュメント更新済み
