# PBI: 起動が固まったときのリカバリ導線が実際に動く

## ユーザーストーリー
起動の待ち画面を見ている利用者として、「15 秒以上かかっているなら再読み込みを」という案内が実際に表示される。なぜなら現在は CSP の `script-src 'self'` が index.html 内の唯一の inline script を全ブラウザで無効化しており、回復導線が恒久的に届かない状態だからだ。

## ビジネス価値
- 死んでいる回復導線の復活。CSP は厳格なまま(`'unsafe-inline'` を足さない)で、inline script を外部ファイル化するだけで直る。
- 「実ブラウザで一度も検証されていない不整合」の排除。以後、CSP と index.html の整合を不変条件テストで固定する。
- 測定方法: CSP ヘッダが現行どおり厳格であること+boot スクリプトが実行されることの両立をテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: 起動の進行表示が動く
  Given Web UI を開いた直後である
  When 待ち画面が表示されている
  Then 進行表示が動き、15 秒後には再読み込みの案内が現れる

Scenario: CSP は厳格なままである
  Given ページが読み込まれる
  When セキュリティヘッダを確認する
  Then script-src は 'self' のままであり、inline を許す形に緩められていない

Scenario: アプリ本体の読み込み後は待ち表示が静かに退く
  Given アプリの初期化が完了した
  When 待ち画面が取り除かれる
  Then 待ち表示の計時は停止し、余計な更新が残らない
```

## 受け入れ基準
- [x] boot の計時・案内ロジックが外部 JS(`/assets/boot.js`)に移され、index.html に inline script がなくなる(現行 IIFE を依存なし・非 module のまま移動。`index_html_carries_no_inline_script_and_serves_boot_js` が全 `<script>` 要素の src 必須を検査)
- [x] CSP ヘッダの値は現行のまま(緩和しない)(`csp_stays_strict_while_boot_is_external` が `script-src` ディレクティブが厳密に `'self'` であることを固定、`'unsafe-eval'` も禁止)
- [x] index.html に「src なしの script 要素を許さない」不変条件テストが追加される(同テストが `<script` タグを走査し src なしを検出。inline 残存の RED→外部化 GREEN を確認)
- [x] e2e で boot の進行表示が実際に動くことを確認(`data-boot-phase` 属性の変化など)(既存 e2e/tests/06-boot-log.spec.ts は app.js 側の boot バナーのみで data-boot-phase は未coverだったため、06 にテストを追記:「boot progress ticks and advances data-boot-phase while app.js is still loading」が緑。app.js の読み込みを遅延させ、boot.js 単独で data-boot-phase が connect→exchange に進むこと・経過秒テキストが 1 秒刻みで動くこと・15 秒前は slow hint が休止していることを確認)
- [x] `docs/specs/web.md` のセキュリティヘッダ節に、CSP とアセットの整合規約を追記("CSP & asset consistency" を追加、Verification Strategy の資産数も 12 に修正)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- boot 画面の `data-boot-phase` が時間経過で変化する、または計時テキストが更新される
- 15 秒待たずに済む形(タイマーの起点や属性の直接確認)で検証する

### 統合テスト
- `assets.rs` の不変条件テスト: index.html の inline script 検出(既存のアセット検査の流儀に追加)

### 単体テスト
- (JS のため単体レイヤなし)

## 実装アプローチ
- **Outside-In**: 不変条件テスト(inline script 禁止)を赤で書き、外部化で緑にする
- **Red-Green-Refactor**: boot.js は依存なしの即時実行関数のままにし、ES module 化しない(読み込み順の単純さを保つ)

## 見積もり
2 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: 不変条件は `src/web/assets.rs` の文字列検査で十分
- 非機能要件: boot.js は小さく保つ(数 KB)。計時の setInterval 後始末は現行ロジックを維持

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "script" src/web/assets/index.html | head
grep -n "CSP_HEADER_VALUE" src/web/http.rs | head -3
```
- `src/web/http.rs:10` — `script-src 'self'`(nonce/hash/'unsafe-inline' なし)。全レスポンスに適用され(`http.rs:224-242`)、テストが付与を保証(`api.rs` の CSP テスト)
- `src/web/assets/index.html:24-71` — inline の `<script>` ブロック(フェーズ表示・15 秒後のヒント・reload)
- 修正の選択肢: (a) 外部ファイル化(推奨。CSP を緩めない) (b) hash 付き CSP(ビルドの複雑さが増す)。spec では (a) を既定とする

### 実装手順
1. 不変条件テストを赤で書く(inline script の検出)
2. inline ブロックを `/assets/boot.js` へ移し、`<script src>` に置き換える
3. `ASSETS` テーブルに boot.js を登録(MIME は application/javascript)。**4 つのハードコード列挙テストの更新漏れに注意**(詳細は backlog 23 の指摘)
4. e2e で boot 表示の動作を確認
5. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- boot.js の**読み込み順**。app.js(module、defer 相当)より先に評価されるよう、body 末尾で `<script src>` を module なしで置く。後置でも評価順が保たれる
- `ASSETS` への追加漏れがあると 404 になり、待ち画面がさらに壊れる。assets.rs の全列挙テストを一気に更新すること
- e2e での 15 秒待ちは書かない。タイマーの起点や属性で検証する

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする(進行表示の動作=boot.js 移動+マーカー固定、CSP 厳格維持=不変条件テスト、待ち表示の退避=既存ロジック維持+`clearInterval` マーカー検査)
- [x] 不変条件テスト(inline 禁止)と e2e が緑(不変条件2本+列挙4件更新は `cargo test` 緑。e2e は e2e/tests/06-boot-log.spec.ts への data-boot-phase 遷移テスト追記で緑)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)(boot.js に理由コメントを付与、列挙テスト4件を同一パターンで更新)
- [x] `docs/specs/web.md` 更新済み(セキュリティヘッダ節に整合規約を追記)
