# PBI: 適用が root 内の symlink を壊さない

## ユーザーストーリー
設定ファイルを dotfiles リポジトリで symlink 管理している利用者として、`opencode.json` や `.claude` 配下が symlink でも適用が安全に振る舞う。なぜなら stow 等の運用でリンク越しに設定を管理しているとき、適用 1 回でリンクが黙って普通のファイルに置き換わり、管理構成が崩れるのは受け入れがたいからだ。

## ビジネス価値
- 一般的な dotfiles 運用の保護。現在は root 内へ向く symlink は許可されるのに、書き込みは rename で**リンク自体を普通のファイルに置換**する。脱出するリンクだけが拒否され、成功側のリンク変換は誰も扱っていない。
- 復元可能性。リンクが壊れた場合、現行の rollback も普通のファイルを書くだけで戻る道がない。
- 測定方法: リンク対象への適用が、リンクを保つ(または明示的に拒否する)ことを unix テストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: リンク対象への適用はリンクを保つ
  Given 設定ファイルが root 内の実ファイルへの symlink である
  When そのパスへの適用を要求する
  Then 既定の振る舞いでは明示的に拒否され、リンクとその参照先は無変更である

Scenario: 拒否の理由は利用者に伝わる
  Given symlink であることを理由に適用が拒否された
  When 応答を見る
  Then どうすればよいか(リンクを外す、手動で行う)が分かる文言が返る

Scenario: リンクでない普通のファイルは今までどおり適用できる
  Given 対象が root 配下の普通のファイルである
  When 適用を要求する
  Then 既存の適用手順が変わらず機能する
```

## 受け入れ基準
- [x] 書き込み直前に symlink かを検出し、既定では明示的な拒否(新しい拒否種別)を返す [`check_refusals` の読み取り後・TOCTOU 前に `path_is_symlink`(`symlink_metadata`、リンクを追わない)で全対象を検出し `ApplyError::SymlinkTarget(Vec<PathBuf>)` で拒否。HTTP は `409` `symlink_target`]
- [x] 拒否時のディスク変更はゼロ(バックアップも世代も作らない) [検出は `create_generation_dir` より前の共通ラダー内。`applying_over_an_internal_symlink_is_refused_and_touches_nothing` が `!backups.exists()` を断言]
- [x] 拒否文言に次の一手が書かれている [`Display` と HTTP メッセージに「remove the link (keeping the real file) and apply to it directly, or apply the change by hand」。`the_refusal_names_the_next_step` が断言]
- [x] 普通のファイル・外向きリンク・dangling リンクの既存挙動は変わらない(回帰) [普通のファイル=既存 e2e 全緑、外向きリンク=NotAllowed(`symlink_pointing_outside_the_root_is_denied` が pin)、dangling=読み取り段で `target_unreadable`。`path_is_symlink_distinguishes_links_from_plain_files` で検出の境界を pin]
- [x] `docs/specs/web.md` の適用節に symlink の扱いを追記 [ラダー記述に symlink 段と 409/次の一手、判定許可と書き込み拒否の非矛盾、dangling/外向き/親ディレクトリリンクの扱いを追記]

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の apply e2e が壊れないこと(回帰)。リンク系は OS 依存のため e2e では触らない

### 統合テスト
- symlink 対象の apply → 拒否コード、リンクと参照先が byte 等価のまま(unix ゲート)
- 拒否後に普通のファイルへ適用 → 成功(同じセッション内の回復導線)

### 単体テスト
- symlink 検出の純関数: リンク/普通のファイル/存在しない/dangling

## 実装アプローチ
- **Outside-In**: 統合テストを赤で書き、検出と拒否で緑にする
- **Red-Green-Refactor**: 検出は `optimize_transact` の書き込み直前、拒否種別は既存の `ApplyError` に追加

## 見積もり
2 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 15(適用の整合)と同じ拒否ラダーに乗る。15 の後に着手すると楽
- テスタビリティ: symlink は unix 限定。`#[cfg(unix)]` テストとして既存の `web_optimize_safety.rs` の流儀に倣う
- 非機能要件: 「リンク先へ書く」設計を選んだ場合も、本 PBI の受け入れ基準(リンクが壊れない)は同じ

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "symlink" src/core/optimize_apply.rs tests/web_optimize_safety.rs | head
grep -n "fs::rename" src/web/optimize_transact.rs
```
- `src/core/optimize_apply.rs:176-181` ― canonicalize して比較するため、root 内へ向く symlink は許可される(`tests/web_optimize_safety.rs:129-137` が pin)
- `src/web/optimize_transact.rs:329-348` ― 同 dir temp → `fs::rename`。rename はリンク経由でなく**リンクパス自体**を置換する
- `src/web/optimize_transact.rs:575` ― rollback の再作成も普通のファイル(`write_private_bytes`)
- 設計判断の分岐: (a) 既定で拒否(推奨。安全で説明が簡単) (b) リンク先へ書く(dotfiles には優しいが、リンク先の所有・権限問題が増える)。spec で決めてから実装

### 実装手順
1. 統合テストを赤で書く(リンク対象 → 新しい拒否種別、無変更)
2. `symlink_metadata` による検出を書き込み直前に追加
3. `ApplyError` に拒否種別を足し、SSE/HTTP の応答文言を接続
4. spec に symlink の扱いを記載

### 落とし穴
- `.claude` **ディレクトリ**が symlink の場合もある(stow では普通)。中のファイルの適用は「リンク先の実ファイルへの書き込み」となり、リンクそのものを置換しない。検出は**書き込み対象のファイル**に対して行うこと(親ディレクトリのリンクは rename の置換対象にならない)
- Windows では symlink 作成に権限が要るため、テストは unix ゲート。検出側(`symlink_metadata`)は全プラットフォームで動く
- 既存テスト `symlink_pointing_inside_the_root_stays_allowed` は「**判定**は allowed」を pin している。書き込み拒否と判定許可は矛盾しない(判定は読みの許可)。テスト名と文言で混乱しないこと

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする [リンク保護=refuse+無変更、文言=次の一手、普通のファイル=回復導線テスト+既存 e2e 回帰]
- [x] unix 統合テストが緑 [`tests/web_optimize_safety.rs` `mod symlink_write_safety` 4 テスト+単体(`path_is_symlink`、ラダー優先位、拒否マトリクスに symlink シナリオ)。`cargo test` 全緑]
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) [検出は PBI 15 の共通ラダーに一段として組み込み、本番/dry-run で自動的に同一判定]
- [x] `docs/specs/web.md` 更新済み
