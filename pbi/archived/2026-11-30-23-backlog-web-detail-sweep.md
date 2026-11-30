# PBI(backlog): Web 細部の一貫性スイープ

## ユーザーストーリー
日常的に Web UI を使う利用者として、表示や振る舞いの細部が一貫している。なぜなら低頻度でも「同じ部品なのに挙動が違う」「未定義のキーが素の文字列で見える」状態は、品質への信頼を静かに削るからだ。

## ビジネス価値
- 細部の欠落をまとめて払拭する。個々は軽微だが、放置すると「直したはずの面が別の場所でまた壊れる」原因になる。
- 監査可能性。テスト列挙がハードコードのままの場所を、1 つの情報源から導出する形に寄せる。
- 測定方法: 下記チェックリストの各項に対応するテスト/実装が緑になること。

## BDD受け入れシナリオ

```gherkin
Scenario: 未定義の言語キーは素の文字列として現れない
  Given サーバが新しい値(例: 新しい振る舞いの分類)を返す
  When 対応する言語キーが未定義である
  Then 画面は生のキー文字列を表示せず、既定文言か開発時の警告で示す

Scenario: 同じ部品のコピー表示は同じ振る舞いをする
  Given 2 箇所のコピー部品がある
  When コピーに失敗する
  Then どちらも成功トーストを出さない(失敗の案内が現れる)

Scenario: 同じ情報源から導出される一覧は一致する
  Given アセットの一覧テーブルがある
  When 各不変条件テスト(MIME・外部 URL・DOM 注入・言語キー)が走る
  Then すべてのアセットが自動的に列挙され、手書きの一覧との乖離がない
```

## 受け入れ基準(チェックリスト)
- [x] 動的 i18n キー(`views.js:792,1339`、`views_extra.js:319,377,529`、`export.js:182,271` のテンプレートキー)の候補集合を定数化し、`assets.rs:412-417` の検査に通す。未使用キーの検知も同時に(既存の残骸キーの掃除) → 実施。`dynamic_i18n_keys_resolve_and_no_dictionary_key_is_dead`(assets.rs):サーバ由来の `prompts.behavior_*`/`trend.dir_*` は `PromptBehavior::label()` と Direction の serde 値から導出、クライアント側 8 ファミリーは定数化、未知のテンプレート接頭辞は候補追加を強制。残骸キー 10 個(boot.slow_hint ほか)を en/ja から削除。`t()` は未定義キーで console.warn + 既定文言(`i18n_t_falls_back_...`)。`workflow.status_idle` は workflow 契約テストに固定された状態語彙として明示例外
- [x] `optimize.js:183-192` の cliBox がコピー失敗でも成功トーストを出すのを、`views.js:127-154` と同じ挙動に統一 → 実施。`optimize_clibox_branches_the_copy_toast_on_the_copy_result`(assets.rs):成功時のみ copied ラベル+成功トースト、失敗時は `showToast(cmd)`(views.js copyCommand と同一契約)
- [x] `SessionToken::from_bytes`(`auth.rs:27-30`)を `pub(crate)` または `#[cfg(test)]` に閉じる → 実施。`#[cfg(test)] pub(crate)` に変更(利用は 4 テストモジュールのみ確認済み)。可視性はコンパイル時契約のため clippy --all-targets + 全テストのビルドが検証
- [x] `assets.rs` の 4 つのハードコード列挙テスト(`:196-214,254-266,290-300,401-409`)を `ASSETS` から導出する形に寄せる → 実施。`all_asset_routes` / `js_asset_paths` / `asset_content_type` ヘルパーに寄せ、MIME・外部URL・DOM注入・i18n リテラルの 4 テストを ASSETS 単一情報源から導出。MIME テストはテーブル代表値のスポット検査も追加
- [x] exchange コードの上限到達(`auth.rs:127-131`)が無音 evict でない(記録されるか、上限を緩和) → 実施。evict 判定を純関数 `evict_oldest_count` に抽出(境界テスト付き)、あふれ件数と上限を `evicted_codes_message` で stderr 記録。上限一杯+1 で最古が消費不可・新コードは消費可の挙動もテスト
- [x] `/api/meta` と `/api/config` の不整合(`api.rs:273-286` vs `1050-1081`:プロファイル握り潰し、言語の再解決)を解消 → 実施。`read_profiles_best_effort` を `config_path_for` + `config_file::load` 経由に統一し、壊れは `broken_config_record` で記録してから空に degrade(meta はページ読みを壊さない)。`read_config_response` も `config_file::load` に統一(壊れ=500 を維持)。成功時の両面プロファイル一致・meta=起動時票 / config=ファイル単独解決という言語の分担を `meta_and_config_read_config_toml_with_one_documented_policy` で固定。spec も同じコミットで更新
- [x] view 系 GET の `scope`(`api.rs:305-325`)が黙って捨てられない(送らないを明示、または受けて効かせる) → 実施済み(先行対応の確認)。サーバ側 `prepare_view(..., parse_scope)` がスコープ非対応 view(overhead/stuck/models/prompts)で `false` を明示し、対応 view(doctor/waste/inventory/failures)で `true`(api.rs:423,462,500,535,565,600,733,801)。クライアント側 `api.js` のスコープ非対応クライアント(fetchOverhead/fetchStuck/fetchTrend/fetchModels/fetchPrompts/fetchSessions)は `scope` を送らない。捨てるのではなく「送らない・受けない」が宣言されており、本 PBI の「送らないを明示」を満たすため追加実装なし
- [x] SSE ヘッド(`server.rs:463-472`)が `apply_security_headers` と同じ源からヘッダを取る → 実施。`sse_head(chunked)` 純関数に抽出し、RawResponse + `apply_security_headers` から保安ヘッダ集合を取得。テスト期待値も同じ関数から導出し、今後の必須ヘッダ追加が SSE ヘッドに自動で乗ることを固定(`sse_head_sources_security_headers_from_apply_security_headers`)
- [x] `respond_raw`(`server.rs:509-515`)が不正ヘッダを無音に落とさない(記録する) → 実施。ヘッダ検証を `wire_header` に抽出、拒否時は `dropped_header_message` でヘッダ名を stderr 記録してから応答(`wire_header_validates_and_rejections_are_recorded_by_name`)
- [x] `sanitize_sql_error` の分類統合(`ReadOnlyViolation` と `InvalidOrFailed`)を spec と一致させる → 実施(spec 側)。コードは既に統合済み(api.rs:932 で双方 400 `sql_error`、メッセージはパス除去、timeout は 408)で既存テストが固定。`docs/specs/web.md` の POST /api/sql 節に分類を明記し、Error Handling 一覧に欠落していた `TooManyRequests`(429)も補完。コード変更なし

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 対象外(細部は単体/文字列検査で担保)

### 統合テスト
- assets.rs の列挙導出化、meta/config の整合、view scope の挙動

### 単体テスト
- i18n キー候補の列挙、cliBox の挙動(JS は文字列検査で代替)、`SessionToken` の可視性(コンパイル時)

## 実装アプローチ
- **Outside-In**: チェックリストの各項を「赤いテストが書けるものから」順に潰す
- **Red-Green-Refactor**: 1 項 = 1 コミット程度の粒度。項をまたぐ共通化は最後に

## 見積もり
5 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 22(boot.js 化)が `assets.rs` の列挙に触れるため、こちらより先に済ませるのが安全
- テスタビリティ: JS の挙動は現状 e2e/文字列検査のみ。純関数 export が将来の足場
- 非機能要件: この PBI は振る舞いを**統一**するものであり、新機能を足さない

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n 't(lang, `.*\${' src/web/assets/*.js | head
grep -n "from_bytes" src/web/auth.rs
grep -n "prepare_view" src/web/api.rs | head -3
```
- 動的キーの出力先は常に `textContent`/`esc()` なので安全だが、**未知の値で生キーが見える**。サーバ側 enum の値集合を鍵候補の定数化に使う
- `sanitize_sql_error`(`api.rs:1462-1484`)の分類統合は、`docs/specs/web.md` のエラー分類と一致させること。不一致が残れば spec を直す
- この PBI は「実装済み機能の改善」なので、着手時点のコードに各項がまだ存在するかを毎回確認すること。既に直っている項はチェックを外して記録する

### 実装手順
1. チェックリストの各項を 1 コミット粒度で実施(赤→緑)
2. `assets.rs` の列挙導出化は PBI 22 の後に行う
3. 完了後、チェックリストの状態をこのファイルに記録してクローズ

### 落とし穴
- 「統一」は既存の挙動への依存を壊すことがある(cliBox のトースト文案を変えると e2e の文字列アサートが動く)。既存 e2e の期待値を先に読むこと
- meta/config の不整合解消は、config 編集画面の挙動に触れる。既存の config e2e との整合を必ず確認
- 項を減らして「すべて直った」とはしない。残った項は明示的に次の機会へ記録する

## Definition of Done
- [x] チェックリストの全項が実装または明示的な記録(見送り理由)付きで処理済み
- [x] 既存テスト全緑
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)
- [x] `docs/specs/web.md` の対応節を更新済み
