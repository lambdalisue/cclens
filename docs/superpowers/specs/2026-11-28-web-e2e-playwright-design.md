# Web e2e 試験 (Playwright) 設計書

日付: 2026-11-28
状態: 承認済み案 (案A 分離型e2e)
対象: `saniwalens web` の表題操作

## 1. 背景と目的

- 現状の Web 試験は Rust による TCP 層の確認が中心で、実際の表題操作 (押す・切替・入力) は確かめていない。
- 目的は主要な画面遷移の保護である。見た目の画像比較や性能測定は含めない。
- 制約として単一二値配布と Node 不要方針 (`docs/specs/web.md`) を守る。`cargo install`、`flake.nix`、Homebrew、Releases に Node の片りんを残さない。

## 2. 条件 (承認済み)

用語: 表題 = browser page、受付札 = session token、交換符号 = exchange code、写し = screenshot、映像 = video、読込器 = browser。

- 目的: 主要な画面遷移
- 実行: 任意の開発者試験 (要る人だけ手元で動かす) と CI の別わく
- 読込器: Chromium のみ
- 資料: 合成 SQLite (仮の記録から作る小さな DB)
- 初版範囲: 6 枚の表示に加え再解析、設定保存、片付け操作まで
- 言語: TypeScript と Node (Playwright 既定)

## 3. 構成 (設計 1)

- `e2e/` に隔離する。`cargo test` や `cargo build` には混ぜない。
- 持ち物:
  - `e2e/package.json` (Playwright のみ)
  - `e2e/playwright.config.ts` (Chromium のみ、再試行 1 回、証跡は失敗時のみ)
  - `e2e/tests/*.spec.ts` (後述の 6 本前後)
  - `e2e/helpers/*.ts` (起動、受付札受渡し、言語切替)
- `Cargo.toml` の `exclude` と `flake.nix` の対象外として配布物に入れない。
- まず起動と概要の煙試験 (`smoke.spec.ts`) から入り、他の表題へ広げる。

## 4. 部品と台本 (設計 2)

- 助け:
  - `launchWeb`: 合成 DB を指して `saniwalens web --no-open --port 0` を子工程で起動する
  - `exchangeToken`: 標準出力の URL 断片から交換符号を取り、`POST /api/auth/exchange` で受付札を得る
  - `switchLanguage`: EN / JA 切替の押下と文言の確認
- 見本:
  - 合成 DB 作成 (空の状態と資料ありの状態の二種)
  - 設定記入 (言語、表形、仮の置場)
- 台本:
  - `smoke.spec.ts`: 起動、受付札受取り、概要表示、言語切替
  - `trend.spec.ts`: 傾向表の表示と期間切替
  - `friction.spec.ts`: 停滞表の表示と掘下げ
  - `usage.spec.ts`: 利用・型・会議表の表示切替
  - `prompts-sql.spec.ts`: 案内表と SQL 実行、CSV 取出し
  - `actions.spec.ts`: 再解析、設定保存、片付けの乾いた予行と実書込み
- 読込器は Chromium のみ。再試行は 1 回。写しと映像は失敗時のみ残す。

## 5. 流れ (設計 3)

1. 試験前に一時置場を作り、合成 DB を用意する。
2. 子工程で `saniwalens web --no-open --port 0` を起動する。
3. 標準出力の URL 断片から交換符号を取り、表題の hash を消した後に `POST /api/auth/exchange` で受付札を得る。
4. 各台本は受付札を使い、表題操作と API 応答の両方を確かめる。
5. 終了時に子工程を止め、一時置場を消す。

## 6. 誤りと安定化 (設計 4)

- 起動待ちは表題の目印 (概要の見出しなど) で行い、固定待ちは使わない。
- 管轄外の外向き要求は禁じる (現行の CSP 方針とそろえる)。
- 書換え系は乾いた予行 (`dry_run`) で先に確かめ、実書込み後は元に戻す。
- 凍結 (`--frozen`) の場合は読取りのみ確かめ、書込み拒否 (`409`) を確かめる。
- 失敗時は写しと映像を残す。受付札と交換符号は記録に残さない。

## 7. 試験と運用 (設計 5)

- 手元:
  - `just e2e`: 全台本を実行する (初回のみ読込器取得)
  - `just e2e-smoke`: 煙試験のみ実行する
- `cargo test`、`cargo deny check`、仕様同期には混ぜない。任意の別立てとする。
- CI は任意の別わくで Chromium のみ動かし、失敗時の写しを残す。
- Node 版と読込器版を `e2e/` に記し、再現できるようにする。
- `e2e/` は配布外と明記する (`README` と本書で二重に示す)。

## 8. 含めないもの

- 画像比較による見た目のくずれ検出
- 性能測定と負荷試験
- Firefox と WebKit への対応 (将来の広げしろとする)
- 実 DB の写しの利用 (合成資料に限る)

## 9. 受入れ条件

- 新しい手元で `just e2e-smoke` が通る。
- 資料ありの状態で `just e2e` が通り、6 枚の表示と再解析・設定・片付けの操作を確かめられる。
- `cargo build` と `cargo test` が Node 無しで従来どおり通る。
- 配布物に `e2e/` が含まれない。
