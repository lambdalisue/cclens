# PBI: 設定の保存が権限・行末・並行編集を壊さない

## ユーザーストーリー
設定を手で編集する利用者として、Web や TUI からの保存が、自分が整えたファイルの権限・改行・コメントを壊さない。また 2 つの場所から設定を開いて保存したとき、一方の変更が黙って消えない。なぜなら設定ファイルは「勝手に変わるもの」ではなく「自分の管理下にあるもの」だからだ。

## ビジネス価値
- 権限の保全。現在は config の保存だけが普通の `fs::write` で、rename 後のモードが umask 既定(通常 0644)に戻る。0600 にしていた利用者の設定が**保存のたびに広がる**。他の保存経路(deliver、apply)は `create_new`+0600 で統一済みで、ここだけ開いている。
- 行末の保全。doc は「byte-identical」を約束するのに、CRLF のファイルが保存で LF に書き換わる。
- 並行保存の失われ防止。TUI と Web の同時保存が後勝ちで、片方のキー追加が無音に消える。
- 測定方法: 権限・行末・並行保存の各テストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: 保存で権限が広がらない
  Given オーナーのみ読める権限の設定ファイルがある
  When Web から設定を保存する
  Then 保存後も権限はオーナーのみのままである

Scenario: 変更のない保存はファイルを byte 等価に保つ
  Given CRLF 改行とコメントを含む設定ファイルがある
  When 同じ値で保存する
  Then ファイルは byte 等価である(CRLF も保たれる)

Scenario: 先行する symlink でなく実ファイルに書く
  Given 設定ディレクトリに同名の symlink が仕掛けられている
  When 保存が走る
  Then 保存は失敗するか、symlink を追わない経路で書かれる

Scenario: 同時保存で片方の変更が黙って消えない
  Given 同じ設定を 2 つの場所から開いてそれぞれ編集している
  When ほぼ同時に保存する
  Then 後の保存は失敗するか、両方の変更が確認可能な形で統合される
```

## 受け入れ基準
- [x] temp ファイルが `create_new`(O_EXCL)で作られ、0600 が保たれる(他の保存経路と同一の手順) [`write_private_file`(config_file.rs)が `create_new`+`mode(0o600)`。先行配置パスは保存失敗(捕捉されない)。`deliver.rs`/apply 側と同一手順、層の向きにより関数は此方に再掲]
- [x] rename 後の config のモードが、保存前のモードを引き継ぐ(または規約上の既定に固定され spec に明記) [既存ファイルのモードを temp に chmod してから rename。初回作成は 0600 固定を規約とし spec(`config-format.md`)に明記。テスト: `a_save_keeps_the_file_s_own_mode`(0600)/`a_save_keeps_a_wider_mode_when_it_was_there`(0644)/`a_first_save_creates_the_config_owner_only`]
- [x] CRLF/末尾改行の有無が保存で変質しない。「byte-identical」契約のテストが既存の LF フィクスチャに加えて CRLF でも通る [`upsert_toml_line` が多数決 EOL(`dominant_eol`)+末尾改行の有無を保存。`an_unchanged_crlf_save_stays_byte_identical`/`an_unchanged_save_without_a_trailing_newline_stays_byte_identical`/`a_change_keeps_the_file_s_dominant_eol`/`a_mixed_file_normalizes_to_its_majority_eol`(混在は多数決側に正規化、同点は LF と spec 明記)]
- [x] 同時保存が silent に lost update にならない(プロセス内では保存を逐次化し、プロセス間の競合は検知して明示的に失敗) [`save_lock` でプロセス内逐次化(`concurrent_saves_serialize_and_land_one_whole_text`)。プロセス間競合は「本プロセスが最後に保存したバイト」との照合で検知し、明示的に失敗(ディスク無変更)+観測値を基線に採用して再保存で統合(`a_save_after_an_external_edit_refuses_instead_of_clobbering`)。初回保存の false negative と、削除後の再作成は許容として spec 明記(`a_first_save_cannot_detect_a_pre_existing_external_edit`/`a_save_recreates_a_file_that_was_deleted_outside`)]
- [x] `docs/specs/config-format.md` に保存の完全性規約を追記 [末尾に「The tool's own `config.toml` ― save integrity」節を追加(行末・権限・symlink・同時保存の規約と許容ギャップ)。`docs/specs/cli.md` の Config save 段落にも EOL 保存と規約参照を追記]

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- Web から言語トグルを保存 → 設定ファイルの権限・行末が保たれる(unix)

### 統合テスト
- CRLF フィクスチャの unchanged save → byte 等価
- 同時保存 → 後続が明示的に失敗(または両方反映)のどちらかで、無音消失がない

### 単体テスト
- 行末の検出と復元(純関数)
- temp 命名と O_EXCL の pin(既存テストの拡張)

## 実装アプローチ
- **Outside-In**: CRLF の byte-identical テスト(現状赤)から始める
- **Red-Green-Refactor**: 保存手順は既存の `atomic_write_preserving_mode` 系と共通化する

## 見積もり
3 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: なし
- テスタビリティ: 行末検出は `upsert_toml_line` の前段の純関数に
- 非機能要件: プロセス kill 安全は現行どおり維持(rename まで)。電源断の完全保証(fsync)は対象外と spec に明記

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "fn write_config_file_atomically" src/adapter/config_file.rs
grep -n "byte-identical\|preserved verbatim" src/adapter/config_file.rs
```
- `src/adapter/config_file.rs:384-401` ― `std::fs::write`(O_EXCL なし、先行 symlink を追従して truncate し得る)→ rename。対照: `src/cli/deliver.rs:426`、`src/web/optimize_transact.rs:254` は `create_new`+0600
- `src/adapter/config_file.rs:174-187` ― doc が「byte-identical」を約束
- `src/adapter/config_file.rs:207` ― `text.lines()` が CRLF を剥ぎ、`:269-271` の `join("\n")+末尾改行` で全行 EOL が書き変わる
- read-modify-write に排他なし: Web はリクエスト単位に「fresh read」(`:381-382` のコメント自認)

### 実装手順
1. CRLF byte-identical テストを赤で書く
2. 行末検出(LF 優勢/CRLF 優勢)と、保存時の EOL 復元を純関数で実装
3. 保存手順を `create_new`+0600+モード保存に統一(`optimize_transact.rs` の `atomic_write_with_mode` と同じ形)
4. プロセス内保存の逐次化(Mutex)+ プロセス間競合の検知(rename 前に mtime/ハッシュ照合して失敗)
5. 全テスト緑 → `docs/specs/config-format.md` 更新

### 落とし穴
- モード保存の「保存前のモードを引き継ぐ」は、初回作成時には適用できない(まだ存在しない)。初回は 0600 固定を規約とする
- 逐次化はプロセス内だけ。TUI と Web が**別プロセス**で走る競合は mtime/ハッシュ照合で検知する設計。false negative の許容範囲を spec に書くこと
- CRLF 検出は「1 行でも CRLF があれば CRLF」でなく、多数決系の単純規則でよい。境界(混在ファイル)は spec に明記する

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする [権限=0600/0644 保存/初回 0600、CRLF byte 等価、symlink 拒否+リンク無変更、同時保存=逐次化+外部変更の明示的失敗を `src/adapter/config_file.rs` の `mod tests` で実装]
- [x] 権限・行末・並行保存のテストが緑 [新規 11 テスト+既存 17。`cargo test` 1362 passed(45 suites)/`cargo fmt --check` 0/`cargo clippy -D warnings` 0]
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後) [temp 作成を `write_private_file` に切り出し、EOL 検出を純関数 `dominant_eol` に分離]
- [x] `docs/specs/config-format.md` 更新済み [「The tool's own `config.toml` ― save integrity」節+`docs/specs/cli.md` の Config save 段落更新]
