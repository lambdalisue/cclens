# PBI: plan 実行の進捗が要約され、失敗が文脈を持つ

## ユーザーストーリー
plan 生成を待つ利用者として、進捗表示は何が起きているか分かる形で要約され、失敗したときには次の一手に届く文脈(イベント統計)が見える。なぜなら 116 件の進捗が 3 種のラベルの羅列で、失敗メッセージが「no readable text」だけでは、advisor が暴走したのか取りこぼしが起きたのかさえ分からないからだ。

## ビジネス価値
- 待ち体験の成立。実機(2026-11-30)では `step-start`/`shell`/`step-finish` が 116 件流れ、画面は「動いている」ことしか伝えなかった。同一ラベルの連続を `shell ×38` 形式に畳むことで、進捗の「形」が一目で分かる。
- 失敗診断の 5 分化。`empty_plan` が「116 イベント中テキスト 0」のような統計を伴えば、「advisor が黙って終わった」(指示の問題)と「0 イベント」(adapter・パイプの不整合)を画面で区別できる。
- 測定方法: 統計付きの失敗 frame のテスト、連圧縮の単体テストが緑であること。

## BDD受け入れシナリオ

```gherkin
Scenario: 連続する同一の進捗は要約される
  Given 計画生成が進行中である
  When 同じ種別の進捗が連続して届く
  Then 画面は「shell ×38」のような要約として見せ、生の羅列はしない

Scenario: 終端付近の進捗は生のまま見える
  Given 計画生成が進行中である
  When 進捗が届く
  Then 直近の数件は生のラベルで見え、流れを追える

Scenario: テキストゼロの失敗は統計を伴う
  Given advisor がツール実行のみで終わった
  When 失敗が画面に流れる
  Then 失敗にはイベント総数と種別内訳とテキスト件数が含まれる

Scenario: 統計はパスや秘密を運ばない
  Given 失敗 frame が組み立てられる
  When ブラウザに届く
  Then ストアやログのパス、advisor の生出力は含まれない
```

## 受け入れ基準
- [x] クライアントの進捗ログ(`liveLog`)が同一ラベルの連続を連圧縮する(例: `→ shell ×38`)。**サーバ・SSE shape は不変**(PBI 12 の shape 変更と競合しない)(純関数 `pushProgressLine` を optimize.js に 1 定義し app.js の push 箇所に組み込み。契約テスト tests/web_asset_contracts.rs と node 挙動検証で固定。progress frame の shape は無変更)
- [x] 末尾の数件は生ラベルのまま保持する(既存の 30 件上限と整合させる)(`PROGRESS_LOG_RAW_TAIL=3`: 圧縮後リストの末尾 3 件は生ラベル。30 件上限は圧縮後リストに適用し、front 切詰めで run を分割しないことを node 検証で確認)
- [x] headless のイベントカウントが種別別になる(`run.count_event()` の拡張)(実装手順からの置換: count_event は CLI 心拍ビート用の総数カウンタであり、これを広げるには `AdvisorLaunch::headless` の (ExitStatus, PathBuf) 契約を全実装に渡って変更が必要。web plan 実行の分類点(run_plan_once の再レンダリング済み `Vec<RunLine>`)で `PlanRunStats::of_lines`(純関数)として種別別に集計 — 同一分類・同一数、シーム無変更。単体テスト run_stats_count_events_by_kind / run_stats_zero_events_boundary_is_all_zero)
- [x] `PlanError::EmptyPlan` が統計(`{events, by_kind, text_events}`)を持ち、SSE error frame の data に含まれる(他の PlanError は現行どおり)(`EmptyPlan { stats }` → `sse_parts` が `Option<&PlanRunStats>` を返し `JobEvent::Error` が `skip_serializing_if` で運ぶ。統合テスト an_empty_plan_error_frame_carries_event_stats(ツールのみ stub → `{events:3, by_kind:{progress:3}, text_events:0}`)、advisor_failed は stats なしを pin)
- [x] error frame がパス・生出力を含まないことを固定する不変条件テスト(`sse_parts` の既存のプライバシー線を維持)(単体 an_empty_plan_error_frame_carries_counts_never_paths_or_output: 統計付き frame JSON に `/` も `\` も現れない。統合テストでも生 frame を同じ条件で検査)
- [x] `docs/specs/web.md` の plan run 節に、進捗の要約と失敗統計の規約を追記(進捗の run-length 要約・生 tail と `empty_plan` 統計の規約を同一コミットで追記)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の progress e2e(`plan_streams_progress_lines_before_done`)が壊れないこと(回帰)

### 統合テスト
- ツールのみ・テキストゼロで終わる stub advisor → error frame の data に統計が含まれる
- 正常な plan run → error frame が存在せず、現行の done frame と同じ shape

### 単体テスト
- 連圧縮の純関数: 同一連続/異種交互/空/上限との相互作用
- 種別別カウント: by_kind の集計と境界(0 イベント)

## 実装アプローチ
- **Outside-In**: 統合テスト(ツールのみの stub → 統計付き error frame)を赤で書き、カウント拡張で緑にする
- **Red-Green-Refactor**: 連圧縮は JS の純関数として export し、将来の JS テスト導入の足場にする

## 見積もり
3 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 08(根因。本 PBI は原因を治さず、万が一の診断性を担う)、PBI 12(SSE shape。data への追加フィールドは後方互換で行う)、PBI 14(失敗分類)と隣接。独立に着手可
- テスタビリティ: 連圧縮と by_kind 集計は純関数
- 非機能要件: `sse_parts` はパスを出さない既存契約を維持する。統計はカウントのみ

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "count_event" src/cli/headless.rs
grep -n "liveLog" src/web/assets/app.js
grep -n "EmptyPlan" src/web/optimize.rs | head
```
- `src/cli/headless.rs:519` — `run.count_event()` は総数のみ。種別は `RunLine::Text/Progress/Silent` として既に分類済み(`:536-551`)なので、分類点で数える
- `src/cli/headless.rs:543-551` — 進捗は `→ {tool}` の 1 行として流れる。ラベルは adapter の生値(opencode の `step-start` パートはそのまま進捗ラベル、`src/adapter/opencode.rs:1891,1999`)
- `src/web/assets/app.js:1046-1053` — `liveLog` は末尾 30 件を素通りで保持(連圧縮なし)
- `src/web/optimize.rs:473,501` — `EmptyPlan` は文脈なしの固定文言。`sse_parts` はプライバシーのため意図的に generic(`:448-455` の doc)
- 発端の実機事例(2026-11-30): opencode 実 advisor が 266 秒・116 イベント(text 0)で `empty_plan`。進捗は 3 種のラベルの羅列のみ

### 実装手順
1. 統合テストを赤で書く(ツールのみの stub → error frame data に統計)
2. headless のカウントを種別別に拡張し、`HeadlessRun` から統計を取り出す経路を作る
3. `PlanError::EmptyPlan` に統計を持たせ、`sse_parts` の data を拡張(他の variant は触らない)
4. JS の連圧縮ヘルパを純関数として実装し、`liveLog` の push 箇所に組み込む
5. 不変条件テスト(error frame にパスなし)を追加
6. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- 統計付きの error frame は「EmptyPlan だけ data が濃い」変則 shape になる。フロントは `data.stats` の有無で分岐し、PBI 12 の shape 変更と調整すること
- 連圧縮は「同一ラベルの**連続**」だけを畳む。異種交互(`shell`/`read`/`shell`…)は畳まない(情報を落とさない)。run-length の定義をテストで固定すること
- 進捗ラベルは advisor 出力由来の生値。要約表示でも既存の進捗行と同じエスケープ経路(`esc()`/`textContent`)を通すこと
- 種別名を i18n に寄せたくなるが、動的キーは検知対象外(PBI 23 の指摘)。ラベルは生値のまま要約する
- この PBI を着手しても `empty_plan` 自体は直らない(PBI 08 の領域)。両方を主張する spec 文言にしない

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする(連続の要約=pushProgressLine の契約テスト+node 挙動検証、終端の生表示=RAW_TAIL 定数と同一検証、統計付き失敗=統合テスト an_empty_plan_error_frame_carries_event_stats、パス非移送=不変条件テスト。Playwright e2e は本 PBI の触らない範囲のため、BDD の画面側は PBI のテスト戦略どおり契約/統合/単体で担保)
- [x] 統計付き error frame の統合テストと連圧縮の単体テストが緑(cargo test 全数 1422 パス)
- [x] 既存の progress e2e が回帰なし(tests/web_optimize_api.rs の plan_streams_progress_lines_before_done を含む統合スイートが全緑)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)(sse_parts を 3 タプル化し他 variant は None を返す形に集約。PlanRunStats は AnalyzeStats と同様の pub DTO。JS 側は圧縮・整形・上限を純関数 1 定義に集約)
- [x] `docs/specs/web.md` 更新済み(plan run 節に進捗要約と empty_plan 統計の規約を追記)
