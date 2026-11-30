# PBI: コピーした CLI コマンドは常に貼り付け安全

## ユーザーストーリー
分析結果をターミナルで再現する利用者として、画面のコピーボタンで得たコマンドをそのまま貼り付けて実行できる。なぜなら project 名にシェルの特殊文字が混ざっていても、貼り付けた瞬間に意図しないコマンドが実行されるのは安全でないからだ。

## ビジネス価値
- ユーザのシェルへの注入を塞ぐ。現在は `--scope` の値が無引用で連結され、`project:x; curl …|sh` がコピーボタン 1 つでクリップボードに載る。`--directive` は引用済みという非対称が直接の原因。
- transcript 由来の project 名(ディレクトリ名)は表示の全経路で不活性化済みだが、**クリップボードだけが DOM の外=ユーザのシェルに届く**。この唯一の橋を閉じる。
- 測定方法: メタ文字を含む project/scope に対し、生成コマンドの全引数が引用済みであることをテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: 特殊文字を含む project のコマンドは引用される
  Given project 名にセミコロンやバッククォートが含まれている
  When 画面が再現コマンドを組み立てる
  Then scope の値は単一引用符で包まれ、貼り付けで 1 コマンドとして実行される

Scenario: directive は従来どおり引用される
  Given 空白を含む directive がある
  When 再現コマンドが組み立てられる
  Then directive は今までどおり引用済みで壊れない

Scenario: 単純な値は引用なしで読みやすいまま
  Given project 名が英数字とハイフンだけである
  When 再現コマンドが組み立てられる
  Then 余計な引用符は付かない
```

## 受け入れ基準
- [x] サーバ側: `cli_command` が scope を `shell_quote` 経由で連結する(directive と同じ経路)(実施済み: `--scope` を `shell_quote(scope_label)` に統一し、ラベル全体(`project:` 接頭辞込み)をクライアントの `shellQuoteArg(`project:…`)` と同一規約で引用。単体テスト cli_command_quotes_the_scope_like_the_directives と統合テスト briefing_cli_command_quotes_a_metachar_scope・interactive_refusal_quotes_a_metachar_scope_in_its_alternatives で固定)
- [x] クライアント側: `views.js` が組み立てる `--scope project:…` も同じ引用規約を通る(health カード 2 箇所と explain パネル 1 箇所を `shellQuoteArg(\`project:…\`)` 経由に変更。tests/web_asset_contracts.rs で固定)
- [x] 引用ヘルパは JS 側でも 1 箇所に置き、3 つの組み立て箇所から使われる(`shellQuoteArg` を views.js に 1 定義。サーバの `shell_quote` と同じ規約: ascii alphanumeric と `_-./:` の非空なら裸、それ以外は単一引用符+`'\''` エスケープ)
- [x] 生成コマンドの「全引数が貼り付け安全」を、サーバ/クライアント両方で固定するテスト(クライアント側は tests/web_asset_contracts.rs の契約テスト+node による挙動検証で固定。サーバ側は scope 経由の単体テスト(cli_command_quotes_the_scope_like_the_directives)と briefing/interactive 409 の統合テスト、--directive 経由の既存 briefing テストで担保)
- [x] `docs/specs/web.md` の cli_command 節に引用規約を追記(cli_command 専用の節は存在しないため、Frontend Architecture 節に CLI command quoting を追加)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 特殊文字を含む project のカードで、cli-box のテキストに `--scope 'project:…'` が現れる

### 統合テスト
- briefing 応答の `cli_command` に、メタ文字を含む scope が引用済みで入る
- interactive 409 応答の alternatives も同様

### 単体テスト
- サーバ: `shell_quote` は既存。scope 経由の呼び出しを pin
- クライアント: JS 引用ヘルパの振る舞い(引用済み/素通し/既に引用済みの入力)

## 実装アプローチ
- **Outside-In**: 統合テスト(cli_command の引用)を赤で書き、サーバ→クライアントの順で緑にする
- **Red-Green-Refactor**: 引用規約は 1 関数/1 モジュールに集約

## 見積もり
2 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: JS 側の引用ヘルパは純関数として export し、将来の JS テスト導入に備える
- 非機能要件: 引用によって**コピー体験を損なわない**(単純値は裸のまま)

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "scope_label" src/web/optimize.rs | head
grep -n "shell_quote" src/web/optimize.rs
grep -n "scope project:" src/web/assets/views.js
```
- `src/web/optimize.rs:299-301` — `--scope {scope_label}` を生埋め込み(直後の directives は `shell_quote` 済み)
- `src/core/scope.rs:23-27` — `project:` 以降のスラッグは文字種を検証しない(検証で塞ぐのではなく引用で塞ぐ方針)
- `src/web/assets/views.js:1214,1236,1692-1699` — transcript 由来の `proj.project` を無引用で連結
- クリップボードへの着地: `views.js:127-154`(copyCommand)、`optimize.js:183-192`(cliBox)

### 実装手順
1. 統合テストを赤で書く(メタ文字 scope → 引用済み cli_command)
2. サーバ側の `cli_command` に `shell_quote` を適用
3. JS 側に引用ヘルパを置き、views.js の 3 箇所を置き換え
4. 全テスト緑 → `docs/specs/web.md` 更新

### 落とし穴
- scope は `project:` **ラベルごと**引用するか、スラッグだけ引用するかで見た目が変わる。`--scope 'project:x y'` 形式(全体引用)が最も安全で parser と両立する。`ScopeFilter::parse` が引用符付きを受け取れることを確認すること
- クライアントの引用とサーバの引用で規約がずれると、同じ画面に 2 種類のコマンドが並ぶ。1 ヘルパへの集約と双方のテストで防ぐ
- `esc()`(HTML エスケープ)と shell 引用は別物。混ぜない

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする(引用ヘルパ 1 定義/3 組み立て箇所の通過/無引用連結の不在を tests/web_asset_contracts.rs で固定し、挙動は node 検証で確認)
- [x] サーバ・クライアント両方の引用テストが緑(クライアント側は契約テスト+node 検証が緑。サーバ側は scope 経由の単体テストと統合テストが緑、既存テストも回帰なし)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)(安全文字集合を定数 SHELL_SAFE に列挙し、エスケープは 1 行の split/join に集約)
- [x] `docs/specs/web.md` 更新済み
