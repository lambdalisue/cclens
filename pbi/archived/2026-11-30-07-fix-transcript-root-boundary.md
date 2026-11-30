# PBI: transcript 由来の root が書き込み境界と指示文を汚さない

## ユーザーストーリー
ローカルでトランスクリプトを解析する利用者として、解析対象に不正な `cwd` を含む transcript が混入していても、Web の適用で書ける場所と advisor に渡る指示が汚されない。なぜなら自分の設定ファイルを信頼して適用するには、境界の根拠が「DB の文字列」ではなく「実在する自分の環境」であってほしいからだ。

## ビジネス価値
- 書き込み境界の直轄化。現在は transcript 記載の cwd がそのまま apply の allowlist に入るため、毒された 1 行で `~/.claude/**` 級の場所が書ける状態にある。
- 指示文の完全性。advisor への briefing に改行混入の偽指示を植え込めなくなる。
- 測定方法: 毒入 transcript を含むストアでの apply 拒否件数、breifing への複数行混入 0 件(テストで固定)。

## BDD受け入れシナリオ

```gherkin
Scenario: 実在しない cwd は適用境界に入らない
  Given 解析対象に「存在しないディレクトリを cwd とする transcript」が混入している
  When Web で適用の許可境界を組み立てる
  Then その cwd は project root として採用されない

Scenario: 改行を含む root は指示文を壊さない
  Given 改行を含む cwd を記録した transcript が混入している
  When ブリーフィングを組み立てる
  Then root の表示は 1 行に整えられ、指示として読める行は増えない

Scenario: 境界が空のときは今までどおり明示的に失敗する
  Given 有効な root がひとつも解決できない
  When 適用やブリーフィングを要求する
  Then roots 未解決の応答が返り、何も書かれない
```

## 受け入れ基準
- [x] `allow_roots_for` が採用する project root は、実在するディレクトリに限定される(存在しない root は棄却) — `adopt_project_roots`(`src/web/optimize.rs`):絶対パスかつ `is_dir` のみ採用。単体テスト `adopt_project_roots_keeps_only_existing_directories`(実在/不在/ファイル/空/相対)
- [x] root を briefing に載せる箇所は、excerpt と同じ単一行化+文字数上限を通る — `single_line_capped`(`src/core/optimize.rs`)を excerpt・root で共用。テスト `a_poisoned_root_cannot_add_a_line_to_the_briefing` / `an_overlong_root_is_capped_and_a_blank_root_drops_the_suffix`
- [x] 毒入 transcript フィクスチャ(合成データのみ)で、root 外の `.claude/**` への apply が拒否される — 統合テスト `apply_refuses_targets_under_a_poisoned_store_root`(403 `not_allowed`、ディスク無変更・バックアップ生成なし)
- [x] 既存の正規フロー(実在する project root での plan→apply)は壊れない — `cargo test` 1381 件全 Green(`tests/web_optimize_api.rs` の実在 root E2E を含む)
- [x] `docs/specs/web.md` の書き込み境界節に、root の採用条件が追記されている — root 採用条件・`roots_unresolved` 409 維持・briefing 単一行契約を追記

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 毒入 transcript を取り込んだストアで、画面から plan→apply を試みると root 外は拒否される(境界の見え方の確認)
  → 統合テスト層でカバー(`src/web/optimize.rs` の handler 直呼び + 既存 HTTP E2E の実在 root 回帰)

### 統合テスト
- `handle_apply` に毒入 root のストアを渡すと `not_allowed`、ディスクは無変更 — `apply_refuses_targets_under_a_poisoned_store_root`
- briefing 生成で、root 由来の改行が 1 行化されている — `a_poisoned_root_cannot_add_a_line_to_the_briefing`
- 追加: 全 root 毒入+global 未解決 → 既存どおり 409 `roots_unresolved`(`apply_with_only_poisoned_roots_fails_explicitly`)

### 単体テスト
- root の採用フィルタ: 実在する / しない / 空文字 / 相対
- root 表示の 1 行化: 改行・タブ・長過ぎる文字列

## 実装アプローチ
- **Outside-In**: 統合テスト(毒入ストア→403)を先に赤で書き、フィルタ実装で緑にする
- **Red-Green-Refactor**: フィルタは純関数に切り出し、core 側の allowlist は触らない

## 見積もり
3 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: root フィルタは `Store` に依存しない純関数として切り出す
- 非機能要件: プライバシー規約により、毒入 transcript は合成フィクスチャのみ

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること。行番号は 2026-11-30 時点、 drift に注意)
```bash
grep -n "session_roots" src/web/optimize.rs
grep -n "format!(\" (root: " src/core/optimize.rs
```
- `src/web/optimize.rs:112-119` — `store.session_roots()` を検証なしで `AllowRoots.projects` に投入している
- `src/adapter/claude.rs:281` — transcript の `cwd` を `normalize_root` するだけで採録
- `src/core/optimize_apply.rs:40-49,212-232` — project root 配下の `CLAUDE.md` 等と `.claude`/`.opencode` subtree を許可
- `src/core/optimize.rs:527-533` — `p.root` を無消毒で ` (root: {})` 埋め込み(同じ briefing 内の excerpt は `split_whitespace`+上限+フェンス済み)

### 実装手順
1. 統合テストを赤で書く(毒入 root のストア → apply 403、briefing に複数行混入)
2. root 採用フィルタ(実在ディレクトリ限定)を純関数として実装し `allow_roots_for` に組み込む
3. root 表示を excerpt と同じ sanitize 経由に変える
4. 全テスト緑 → `docs/specs/web.md` の境界節を更新

### 落とし穴
- 「実在する root のみ採用」は正規の利用でも起こる: プロジェクトを移動/削除済みの古い root が消える。これは**意図した挙動**なので、テストと spec に明記すること
- claude と opencode で root の由来が違う(claude=transcript cwd、opencode=storage DB の directory)。両アダプタの毒入経路を両方テストすること
- フィルタで root を落とすと `roots_unresolved` に到達し得る。既存の 409 応答を壊さないこと

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする
- [x] 統合・単体テストが追加され、既存 1037+ テストと共存(lib 1068 + 統合 48 系全 Green)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) — `render_example` の単一行化を `single_line_capped` として切り出し、root 表示と共用
- [x] `docs/specs/web.md` 更新済み
