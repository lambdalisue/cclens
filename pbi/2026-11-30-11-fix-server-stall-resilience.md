# PBI: 停滞した接続で Web サーバが凍らず、終了が常に完走する

## ユーザーストーリー
ローカルで Web UI を動かす利用者として、ヘッダだけ送ってボディを送らない接続や、読まない SSE 購読者がいても、サーバが応答し続け、Ctrl+C で必ず終了する。なぜなら画面を閉じたノート PC や暴走したローカルプロセスのために、再起動まで UI が死ぬのは受け入れがたいからだ。

## ビジネス価値
- 可用性。現在は認証前のボディ読み取りにタイムアウトがなく、4 接続で全ワーカーが止まり、さらに accept ループごと停止する(トークン不要で到達できる唯一の破壊点)。SSE も逆方向に同じ構図で、4 スロットを恒久占有し、終了の join も永久にブロックする。
- 終了の信頼性。「Ctrl+C を押しても終わらない」「プロセスだけ残る」をなくす。
- 測定方法: 停滞クライアント存在下での応答継続・終了完走を、上限時間つきテストで固定。

## BDD受け入れシナリオ

```gherkin
Scenario: ボディを送らない接続は時間切れで閉じられる
  Given ヘッダだけを送りボディを送らない接続がある
  When 上限時間が経つ
  Then その接続は閉じられ、他のリクエストは応答し続ける

Scenario: 読まない SSE 購読者はスロットを恒久占有しない
  Given SSE のフレームを読まない購読者がいる
  When 上限時間が経つ
  Then そのストリームは閉じられ、スロットが解放される

Scenario: accept の一時的エラーでサーバは静かに死なない
  Given accept が一時的なエラーを返す
  When ループがエラーを受けた
  Then エラーの内容が記録され、サーバは受け付けを続けるか、明示的に終了する

Scenario: 実行中のジョブがあっても終了が完走する
  Given 停滞した SSE 購読者と実行中の計画ジョブがある
  When 終了を要求する
  Then 上限時間内に全スレッドが回収され、プロセスが終了する
```

## 受け入れ基準
- [x] ボディ読み取りに上限時間がある(または等価な切断機構)。認証前の読み取りが無期限にブロックしない(`read_body_with_deadline` が `WebTimeouts::body_read` 既定 10s で期限化、期限超過後の遅延ボディには 408。`body_read_deadline_frees_the_worker_and_answers_late_bodies_with_408` と `stalled_body_clients_do_not_starve_other_requests` で固定、旧動作への変異で赤を確認)
- [x] SSE のフレーム書き込みに上限時間がある。停滞購読者はスロットを解放する(書き込み 1 回あたり `WebTimeouts::sse_write` 既定 5s の hand-off 期限、専任ライタスレッド分離。`stalled_sse_readers_release_stream_slots` が緑、ブロッキング send への変異で赤を確認)
- [x] accept ループのエラーは内容を記録し、一時的エラーで終了しない(`accept_loop` が `eprintln!` で記録し `TcpListener::bind` + `Server::from_listener` で同一アドレスへ再構築。再構築失敗時のみ明示終了)
- [x] 終了時の join が、停滞ストリーム存在下でも上限時間内に完走する(`shutdown_completes_with_stalled_sse_and_running_job` が 10s 有界で緑、ブロッキング send への変異でハング赤を確認)
- [x] いずれの上限も定数として明示され、`docs/specs/web.md` のサーバ節に記載される(`BODY_READ_TIMEOUT`/`SSE_WRITE_TIMEOUT` 定数、Bounded threads 節に追記済み)

## テスト戦略(t_wadaスタイル)

### E2Eテスト
- 既存の shutdown テスト(`server_shutdown_does_not_hang_on_a_running_plan`)が壊れないこと(回帰)

### 統合テスト
- stall クライアント(ヘッダのみ送信)を作り、時間切れ後に正常リクエストが応答する
- SSE を読まないクライアントのあと、新規 SSE が 429 にならない
- 終了テスト: stall 購読者 + 走行中ジョブで、終了が上限時間内に完走する

### 単体テスト
- 上限時間の定数と、切断判定の純粋ロジック(注入可能な時計があればそちらで)

## 実装アプローチ
- **Outside-In**: 統合テスト(停滞→回復)を赤で書き、タイムアウト機構で緑にする
- **Red-Green-Refactor**: 待ち時間は全部注入可能な形にして、テストの実行時間を短く保つ

## 見積もり
5 (要チームでの見積もり)

## 技術的考慮事項
- 依存関係: PBI 12(ジョブ終端保証)と隣接。着手順は自由だが、終了テストは両方に効く
- テスタビリティ: stall クライアントは生 TCP で作れる(`tests/web_optimize_api.rs` の send_http 流用)
- 非機能要件: タイムアウト値は寛容に(ローカル用途)。秒単位で十分

## 実装者向け注記

### 現状コードの確認
(着手前に必ず実行すること)
```bash
grep -n "read_to_end\|WORKER_THREADS\|WORKER_QUEUE_BOUND" src/web/server.rs | head
grep -n "recv_timeout\|write_all" src/web/server.rs | head
```
- `src/web/server.rs:259-267` — 認証・ルーティング前に `read_to_end`(タイムアウトなし)。`ACCEPT_POLL_INTERVAL` は accept 待ち専用で読み取りには効かない
- `src/web/server.rs:29-30,213` — ワーカー 4・キュー 16・`tx.send` で accept ごと停止
- `src/web/server.rs:481-498` — SSE 書き込みにタイムアウトなし、permit 握ったまま
- `src/web/server.rs:218` — `Err(_) => break` が無記録。EMFILE 級の一時的エラーでも accept 終了→静かな死
- tiny_http 0.12 はソケットタイムアウトを露出しない。設計判断が必要(下記)

### 実装手順
1. 統合テストを赤で書く(stall→回復、stall SSE→スロット解放、終了完走)
2. 設計判断: ボディ読み取りの期限化は (a) 読み取りを期限つきスレッドに分離 (b) tiny_http 前段での受入制御 のいずれか。SSE は書き込み側に期限つき書き込みヘルパ
3. accept エラーの記録と継続方針を実装
4. 全テスト緑 → `docs/specs/web.md` のサーバ節に上限一覧を記載

### 落とし穴
- タイムアウト導入で**遅いが正常な**クライアントを切らないこと。ローカルのブラウザは速いが、大きな plan ペイロード(64KiB)の POST はある。上限はその数十倍に
- SSE の書き込み期限は「フレーム間」ではなく「書き込み 1 回あたり」にすること。フレーム間にすると正常な静寂(job 待ち)を誤切断する
- テストの実時間が伸びやすい。上限を注入可能にして、テストはミリ秒級に

## Definition of Done
- [x] 全 BDD シナリオが自動テストとして実装されパスする(ボディ時間切れ=統合1+単体3、SSE スロット解放=統合1、accept 継続=実装記録+再構築、終了完走=統合1。いずれも `cargo test` 緑)
- [x] 停滞系の統合テストが緑(実時間が妥当)(3本合計約 2.7s、待ち時間はミリ秒級を注入)
- [ ] コードレビュー完了(GitHub PR approve)
- [x] リファクタリング完了(グリーン後)(`hand_off` 判定関数の純粋化、`BodyOutcome` の `describe` をテスト専用に分離、突然変異検査でテストの検出力を検証済み)
- [x] `docs/specs/web.md` 更新済み(Bounded threads & non-blocking SSE 節に待ち時間一覧と accept 再構築を追記)
