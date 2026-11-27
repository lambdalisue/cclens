/**
 * Complete English / Japanese UI dictionary, domain glossary, and safe formatter
 * helpers. Both `en` and `ja` dictionaries keep identical key sets.
 */

export const GLOSSARY = {
  "always-on": {
    term: {
      en: "Always-on",
      ja: "常時ロード (Always-on)",
    },
    body: {
      en: "Loaded in full at the start of every single session before you type a word (for example CLAUDE.md, AGENTS.md, and global rules without path globs). Every extra token here repeats across all turns.",
      ja: "指示を打つ前のセッション開始時に毎回丸ごと読み込まれる設定（CLAUDE.md、AGENTS.md、paths 指定のないルール等）です。ここのトークン増はすべてのセッションで毎回課金されます。",
    },
  },
  "on-demand": {
    term: {
      en: "On-demand",
      ja: "オンデマンド (On-demand)",
    },
    body: {
      en: "Only a short summary/description is loaded at startup; the full body is read only when the agent actually invokes that skill or subagent. Removing an unused on-demand surface mostly declutters the list rather than freeing large startup tokens.",
      ja: "起動時は短い説明文だけが読まれ、本体はスキルやサブエージェントが実際に呼ばれた時だけ読み込まれます。未使用のオンデマンド項目を消しても、起動時トークンの削減幅は小さくなります。",
    },
  },
  "path-conditional": {
    term: {
      en: "Path-conditional",
      ja: "パス条件付き (Path-conditional)",
    },
    body: {
      en: "Rules carrying a `paths:` glob filter. They cost 0 startup tokens and inject their body only when the agent touches a matching file.",
      ja: "`paths:` の glob 条件を持つルールです。セッション開始時のコストは 0 で、対象パスのファイルを扱った時だけ本体が読み込まれます。",
    },
  },
  "residual": {
    term: {
      en: "Residual overhead",
      ja: "残余オーバーヘッド (Residual)",
    },
    body: {
      en: "Observed startup floor minus the config files saniwalens can weigh from disk. It represents the harness system prompt, built-in tool schemas, and unmeasured MCP server tool schemas — none of which shrink by editing CLAUDE.md.",
      ja: "実測された最小開始コンテキスト（floor）から、設定ファイルの推定トークンを引いた残りです。ハーネス自身のシステムプロンプト・組み込みツール・計測不能な MCP スキーマが含まれ、Markdown を削っても減りません。",
    },
  },
  "floor": {
    term: {
      en: "Always-on floor",
      ja: "開始ベースライン (Floor)",
    },
    body: {
      en: "The leanest session-start context observed in transcripts before work begins. Comparing floors across projects reveals how much marginal weight a project's config or MCP servers add.",
      ja: "トランスクリプトから観測された、実作業が始まる直前の最小コンテキスト量です。プロジェクト間で floor を比べると、プロジェクト固有設定や MCP の追加コストが見えます。",
    },
  },
  "wedge": {
    term: {
      en: "Optimization wedge",
      ja: "最適化ウェッジ (Wedge)",
    },
    body: {
      en: "An actionable discrepancy surfaced by joining installed config against actual usage events: high cost with low/no use, heavy always-on files, never-firing rules, or duplicate descriptions.",
      ja: "「何が設定されているか」と「実際に使われたか」を突き合わせて見つかる改善の切り口です（未使用・常時ロード肥大・低頻度高コスト・未発火ルール・重複など）。",
    },
  },
  "unused": {
    term: {
      en: "Unused",
      ja: "未使用 (Unused)",
    },
    body: {
      en: "A usage-measurable surface (skill, agent, MCP server/tool, hook, permission) with 0 recorded invocations in the selected window. Inspect before deleting — a safety-net skill or subagent-only tool may still be intentional.",
      ja: "利用回数を観測できる設定（スキル、エージェント、MCP、フック等）のうち、対象期間内の呼び出しが 0 回のものです。削除前に、安全網やサブエージェント専用でないか確認してください。",
    },
  },
  "costly-rare": {
    term: {
      en: "Costly + Rare",
      ja: "高コスト・低頻度 (Costly+Rare)",
    },
    body: {
      en: "A heavy surface (800+ static tokens) invoked only 1–2 times in the window. Consider trimming its body or splitting rare procedures into smaller references.",
      ja: "800 トークン以上の大きさがありながら、対象期間中に 1〜2 回しか使われていない項目です。本文のスリム化や参照分割を検討する候補です。",
    },
  },
  "always-on-heavy": {
    term: {
      en: "Always-on heavy",
      ja: "常時ロード肥大 (Always-on heavy)",
    },
    body: {
      en: "A surface loaded in full on every session start (startup_full) weighing 800+ tokens. Slimming it or adding `paths:` globs directly reclaims context on every future session.",
      ja: "毎セッション開始時に全文ロードされ、800 トークン以上を占める設定です。内容を絞るか `paths:` 条件付きルールへ逃がすと、全セッションの起動コストを直接削減できます。",
    },
  },
  "never-fires": {
    term: {
      en: "Never-fires",
      ja: "未発火ルール (Never-fires)",
    },
    body: {
      en: "A path-conditional rule whose `paths:` globs did not match any file read in the selected window. Its globs may be stale, mistyped, or obsolete.",
      ja: "`paths:` 条件付きルールのうち、対象期間中に読まれたファイルに一度も一致しなかったものです。glob パターンが古いか誤記の可能性があります。",
    },
  },
  "redundant": {
    term: {
      en: "Redundant",
      ja: "重複目的 (Redundant)",
    },
    body: {
      en: "Two surfaces (skills, agents, or commands) whose descriptions share substantial overlap and likely compete for the same intent. Merge them or remove the duplicate.",
      ja: "説明文の目的が大きく重なっている2つの設定（スキル・エージェント・コマンド）です。統合するか片方を整理すると判断の迷いを減らせます。",
    },
  },
  "orphaned": {
    term: {
      en: "Orphaned usage",
      ja: "孤立イベント (Orphaned)",
    },
    body: {
      en: "Usage events recorded in past transcripts whose surface is no longer found in live config (renamed, removed, or installed under another checkout).",
      ja: "過去のトランスクリプトには利用記録があるものの、現在の設定カタログに見つからない項目です（リネーム・削除・別ディレクトリ由来など）。",
    },
  },
  "thrash": {
    term: {
      en: "Edit thrash",
      ja: "連続リトライ編集 (Thrash)",
    },
    body: {
      en: "A burst of rapid repeated edits to the same file in a short window — a strong signal that the agent got stuck fighting missing tests, preconditions, or unclear instructions.",
      ja: "短い時間内に同じファイルを何度も連続編集した状態です。エージェントが前提不足や仕様の曖昧さで行き詰まったサインです。",
    },
  },
  "scope": {
    term: {
      en: "Config scope",
      ja: "設定スコープ (Scope)",
    },
    body: {
      en: "Separates shared global config (`~/.claude`, `~/.config/opencode`) from project-local config (`.claude`, `AGENTS.md`). Fixes should always land in the layer that owns the behavior.",
      ja: "全プロジェクト共通の global 設定と、特定リポジトリ固有の project 設定の区別です。原因を持つレイヤー側で修正するのが鉄則です。",
    },
  },
};

export const DICTIONARIES = {
  en: {
    "app.title": "saniwalens",
    "app.subtitle": "Config x Usage Diagnostic Lens",
    "auth.title": "Session authorization required",
    "auth.body": "This local dashboard keeps its session token in browser memory only, so reloading after the one-time launch code was used requires a fresh launch code from `saniwalens web`.",
    "auth.hint": "Run `saniwalens web` again, or paste the `#exchange=...` URL printed in your terminal below.",
    "auth.placeholder": "127.0.0.1:<port>/#exchange=<hex> or <hex>",
    "auth.submit": "Authorize tab",
    "auth.invalid": "Enter a valid launch URL (`#exchange=<hex>`) or hex exchange code.",
    "auth.rejected": "That exchange code was expired, already used, or rejected by the server. Launch `saniwalens web` to mint a fresh one.",
    "badge.frozen": "FROZEN",
    "badge.live": "LIVE",
    "badge.sessions": "{count} sessions",
    "badge.projects": "{count} projects",
    "badge.analyzed_at": "Analyzed {time}",
    "badge.never_analyzed": "Not analyzed",
    "controls.harness": "Harness",
    "controls.harness_locked": "Locked to {harness} by --db flag",
    "controls.scope": "Scope",
    "controls.scope_all": "All scopes",
    "controls.scope_global": "Global only",
    "controls.scope_project_all": "All projects",
    "controls.window": "Window",
    "controls.window_all": "All time",
    "controls.window_7d": "Last 7d",
    "controls.window_30d": "Last 30d",
    "controls.window_custom": "Custom",
    "controls.since": "Since",
    "controls.until": "Until",
    "controls.loading": "Updating view data...",
    "controls.reload": "Reload",
    "controls.reloading": "Reloading...",
    "error.fetch_title": "Could not load view data",
    "error.conflict": "Store is locked to the active harness via `--db`.",
    "empty.no_store_title": "No store found for {harness}",
    "empty.no_store_body": "Analyze this harness first so saniwalens can extract sessions and catalog installed config.",
    "empty.no_sessions_title": "No sessions matched this filter",
    "empty.no_sessions_body": "No sessions were found in the current scope or time window. Widen the window or run `saniwalens analyze`.",
    "empty.reload_action": "Reload store",
    "health.title": "1. Health Check — What to Fix First",
    "health.subtitle": "Cross-cuts recurring tool friction, edit thrash, and expensive dead weight by the config layer that owns each fix.",
    "health.hero": "Analyzed {sessions} sessions across {projects} projects ({harness}).",
    "health.kpi_floor": "Startup floor",
    "health.kpi_floor_unknown": "Not observed",
    "health.kpi_floor_sub": "{config} config + {residual} residual",
    "health.kpi_floor_sub_clamped": "Config estimate ({config}) covers observed floor",
    "health.kpi_output": "Skill & subagent output",
    "health.kpi_output_sub": "{main} main / {sub} sub ({runs} runs)",
    "health.kpi_waste": "Cleanup opportunities",
    "health.kpi_waste_sub": "{tokens} reclaimable/session across {count} item(s)",
    "health.kpi_prompt_mix": "Prompting mix",
    "health.kpi_prompt_mix_none": "No prompt stats",
    "health.kpi_prompt_mix_sub": "{steer}% steer · {correct}% corrections",
    "health.degraded_unknown_modes": "Degraded evidence: {count} catalog row(s) had unknown load_mode ({labels}) and were excluded from waste classification.",
    "health.degraded_unresolved_rules": "Degraded evidence: {count} rule(s) exceeded the glob evaluation budget ({rules}) and were excluded from never-fires detection.",
    "health.beat_fact": "What happened",
    "health.beat_why": "Why it costs",
    "health.beat_next": "What to do next",
    "health.copy": "Copy",
    "health.copied": "Copied",
    "health.copy_toast": "Copied command to clipboard",
    "health.sev_high": "High impact",
    "health.sev_med": "Worth fixing",
    "health.sev_info": "Habit signal",
    "health.card_project_friction_title": "Recurring failures in {project}",
    "health.card_project_friction_fact": "{count} actionable tool failures recorded ({top}).",
    "health.card_project_friction_thrash": " Also stuck re-editing {file} ({edits} edits in {mins}m).",
    "health.card_project_friction_why": "Every failed call burns a full assistant turn plus error recovery context inside {project}.",
    "health.card_project_friction_next": "Add targeted guidance in {config_ref} ({suggestion}).",
    "health.card_global_friction_title": "Cross-project failure: {label}",
    "health.card_global_friction_fact": "Occurred {count} times across {projects} projects.",
    "health.card_global_friction_why": "Because no single project owns this pattern, fixing it once globally stops repeated retries everywhere.",
    "health.card_global_friction_next": "Update {global_ref} ({suggestion}).",
    "health.card_cd_title": "Frequent `cd` directory churn",
    "health.card_cd_fact": "{pct}% of all Bash commands are `cd`.",
    "health.card_cd_why": "Repeated directory changes add noisy tool turns and raise path-mistake risk.",
    "health.card_cd_next": "Set a working-directory rule in your global {instruction_file}.",
    "health.card_prompts_title": "High steering & correction rate",
    "health.card_prompts_fact": "{steer}% of prompts steer and {correct}% correct previous work.",
    "health.card_prompts_why": "Mid-flight corrections mean the agent spent tokens exploring the wrong path first.",
    "health.card_prompts_next": "Sharpen upfront task specs or add guardrails in {instruction_file}.",
    "health.card_prune_title": "Prunable config in {layer}",
    "health.card_prune_fact": "{unused} unused surface(s) and {heavy} always-on heavy surface(s) ({tokens}/session).",
    "health.card_prune_why": "Always-on bytes repeat on every turn; stale unused items clutter tool selection.",
    "health.card_prune_next": "Review ranked savings in {layer} and trim or add `paths:` globs.",
    "health.none_flagged": "No recurring friction or heavy dead weight flagged in this scope/window.",
    "health.subagent_partial": "Subagent note: {known} of {total} tokens ({known_runs} of {total_runs} runs) have per-agent splits; top agents: {top}.",
    "health.subagent_unavailable": "Subagent note: {total} tokens ({total_runs} runs) lack per-agent breakdown in this store/window.",
    "health.subagent_top": "Top subagents: {top}.",
    "health.healthy_title": "Looks healthy",
    "health.healthy_prompts": "Prompting mix ({steer}% steer / {correct}% corrections) shows solid autonomy.",
    "health.healthy_no_global_friction": "No recurring failure habit spans multiple projects.",
    "health.healthy_lean_global": "Global readable config is lean ({config} of ~{floor} startup floor).",
    "overhead.title": "2. Session-Start Context Overhead",
    "overhead.subtitle": "Shows what every session pays before any task starts across {harness} (window-filtered across all projects).",
    "overhead.scope_note": "Overhead always compares across all projects to expose marginal MCP/config weight.",
    "overhead.floor_missing_title": "Always-on floor not yet observed",
    "overhead.floor_missing_body": "{sessions} analyzed session(s) exist in this window, but none record an initial start-context snapshot yet. Future sessions will populate this automatically.",
    "overhead.callout_title": "Why you cannot shrink Residual from Markdown",
    "overhead.callout_body": "Your readable config files ({readable}) only account for {config}. The remaining {residual} is {harness}'s own system prompt, built-in tools, and unweighed MCP schemas.",
    "overhead.callout_delta": "Compare project floors below: a project that enables an extra MCP server or heavy CLAUDE.md starts visibly higher.",
    "overhead.legend_config": "Readable config ({tokens})",
    "overhead.legend_residual": "Harness + MCP residual ({tokens})",
    "overhead.clamped_note": "Readable config estimate ({config}) >= observed floor ({floor}); residual clamped to 0.",
    "overhead.per_project_title": "Per-project leanest startup floor",
    "overhead.project_sessions": "{sessions} sess",
    "overhead.no_projects": "No per-project session starts observed in this window.",
    "map.title": "3. Config x Usage Map & Explorer",
    "map.subtitle": "Every installed surface plotted by invocation count (X) vs token weight (Y). Click any point or row for its explanation.",
    "map.zone_prune": "Prune / Trim Zone",
    "map.zone_declutter": "Declutter Zone",
    "map.zone_healthy": "Healthy Core",
    "map.axis_x": "Uses in window",
    "map.axis_y": "Token weight (startup ?? static)",
    "map.heavy_line": "800 tok heavy line",
    "map.legend_critical": "Always-on heavy / Unused",
    "map.legend_caution": "Costly+Rare / Redundant / Never-fires",
    "map.legend_healthy": "Healthy active",
    "map.legend_unweighed": "Unweighed schema (MCP)",
    "map.non_event_label": "Non-event / orphaned items ({count}):",
    "map.non_event_more": "+{count} more in table below",
    "map.no_plottable": "No usage-measurable catalog items match the active scope.",
    "explain.empty": "Click any bubble on the Config x Usage map or any row below to inspect how it loads, what it costs, and what to do.",
    "explain.startup": "Startup cost",
    "explain.static": "Full / body size",
    "explain.uses": "Uses",
    "explain.load_mode": "Load mode",
    "explain.scope": "Scope",
    "explain.verdict_healthy": "Healthy active surface",
    "explain.verdict_catalog": "Catalog-only surface",
    "explain.verdict_orphaned": "Orphaned historical usage",
    "explain.why_always_on_heavy": "Loaded in full before every session starts ({tokens} tok each time). Because it is >= 800 tokens, it shrinks your working headroom even in unrelated tasks.",
    "explain.why_unused": "Configured and measurable, yet invoked 0 times in this window. Removing a description-only surface mainly declutters choices (its {body} body stays on-demand), while removing an always-on surface saves {startup} every session.",
    "explain.why_costly_rare": "Carries a large {body} body while used only {uses} time(s). Splitting rare instructions into smaller references avoids paying that weight on light runs.",
    "explain.why_never_fires": "Its `paths:` globs matched zero read files in this window, so its rules never activated.",
    "explain.why_redundant": "Its description overlaps strongly with another installed surface, causing ambiguity when selecting tools or skills.",
    "explain.why_orphaned": "Past sessions invoked this surface {uses} time(s), but it is absent from live config now (deleted, renamed, or scoped elsewhere).",
    "explain.why_catalog_only": "This surface kind ({kind}) does not emit invocation events, so absence of uses is normal — judge it by its startup weight.",
    "explain.why_healthy": "Actively used ({uses} uses) relative to its footprint.",
    "explain.next_healthy": "Keep as-is; no immediate optimization needed.",
    "explain.next_catalog_only": "If startup cost feels high, split less-needed sections into `paths:` conditional rules.",
    "explain.next_orphaned": "Usually safe to ignore; re-run `saniwalens analyze` if you moved config files recently.",
    "explorer.tab_waste": "Waste Opportunities ({count})",
    "explorer.tab_inventory": "Full Catalog & Usage ({count})",
    "explorer.search_placeholder": "Filter by id, project, kind...",
    "explorer.kind_all": "All kinds",
    "explorer.status_all": "All statuses",
    "explorer.status_flagged": "Flagged / Waste only",
    "explorer.status_unused": "Unused",
    "explorer.status_active": "Active",
    "explorer.status_catalog": "Catalog-only",
    "explorer.status_orphaned": "Orphaned",
    "explorer.col_surface": "Surface",
    "explorer.col_scope": "Scope",
    "explorer.col_startup": "Startup tok",
    "explorer.col_static": "Static tok",
    "explorer.col_uses": "Uses",
    "explorer.col_mode": "Load mode / Wedge",
    "explorer.col_status": "Status / Suggestion",
    "explorer.empty": "No items match the current table filters.",
    "footer.privacy": "Local loopback only · zero external requests · token kept in JS memory only",
    "footer.store": "Store: {path}",
  },
  ja: {
    "app.title": "saniwalens",
    "app.subtitle": "設定 × 利用実績 診断レンズ",
    "auth.title": "セッション認証が必要です",
    "auth.body": "このローカルダッシュボードはセッショントークンをブラウザのメモリ内にのみ保持するため、単回利用の起動コード消費後にリロードした場合は再認証が必要です。",
    "auth.hint": "`saniwalens web` を再実行するか、ターミナルに表示された `#exchange=...` URL を下に貼り付けてください。",
    "auth.placeholder": "127.0.0.1:<port>/#exchange=<hex> または <hex>",
    "auth.submit": "このタブを認証",
    "auth.invalid": "有効な起動 URL（`#exchange=<hex>`）または hex コードを入力してください。",
    "auth.rejected": "コードが期限切れ・使用済み・または拒否されました。`saniwalens web` を再起動して新しい URL を発行してください。",
    "badge.frozen": "読み取り専用 (FROZEN)",
    "badge.live": "最新ストア (LIVE)",
    "badge.sessions": "{count} セッション",
    "badge.projects": "{count} プロジェクト",
    "badge.analyzed_at": "分析日時 {time}",
    "badge.never_analyzed": "未分析",
    "controls.harness": "ハーネス",
    "controls.harness_locked": "--db 指定により {harness} に固定中",
    "controls.scope": "スコープ",
    "controls.scope_all": "すべて",
    "controls.scope_global": "Global のみ",
    "controls.scope_project_all": "全プロジェクト",
    "controls.window": "期間",
    "controls.window_all": "全期間",
    "controls.window_7d": "直近 7日",
    "controls.window_30d": "直近 30日",
    "controls.window_custom": "カスタム",
    "controls.since": "開始",
    "controls.until": "終了",
    "controls.loading": "データを再取得中...",
    "controls.reload": "再読み込み",
    "controls.reloading": "読込中...",
    "error.fetch_title": "データの取得に失敗しました",
    "error.conflict": "`--db` によりストアが現在のハーネスに固定されています。",
    "empty.no_store_title": "{harness} のストアがまだありません",
    "empty.no_store_body": "先に `saniwalens analyze` でこのハーネスの履歴と設定を分析してください。",
    "empty.no_sessions_title": "条件に一致するセッションがありません",
    "empty.no_sessions_body": "指定したスコープ・期間にセッションが見つかりませんでした。期間を広げるか再分析してください。",
    "empty.reload_action": "分析後に再読み込み",
    "health.title": "1. 健康診断 — まず直すこと",
    "health.subtitle": "ツール失敗の反復、編集空回り、重すぎる常時ロード設定を「どの設定層が直すべきか」ごとに整理しました。",
    "health.hero": "{projects} プロジェクト・{sessions} セッションを分析（{harness}）。",
    "health.kpi_floor": "開始ベースライン",
    "health.kpi_floor_unknown": "未観測",
    "health.kpi_floor_sub": "設定由来 {config} + 残余 {residual}",
    "health.kpi_floor_sub_clamped": "設定推定値 ({config}) が実測値以上",
    "health.kpi_output": "スキル・サブエージェント出力",
    "health.kpi_output_sub": "本体 {main} / サブ {sub} ({runs} 回)",
    "health.kpi_waste": "削減・整理候補",
    "health.kpi_waste_sub": "{count} 件で毎セッション {tokens} 削減可",
    "health.kpi_prompt_mix": "プロンプト傾向",
    "health.kpi_prompt_mix_none": "データなし",
    "health.kpi_prompt_mix_sub": "誘導 {steer}% · 訂正 {correct}%",
    "health.degraded_unknown_modes": "不完全データの警告: {count} 件の設定で不明な load_mode（{labels}）が検出され、分類から除外されました。",
    "health.degraded_unresolved_rules": "不完全データの警告: {count} 件のルール（{rules}）で glob 評価予算を超過したため、未発火判定から除外されました。",
    "health.beat_fact": "何が起きているか",
    "health.beat_why": "なぜ損か",
    "health.beat_next": "次の一手",
    "health.copy": "コピー",
    "health.copied": "コピー済",
    "health.copy_toast": "コマンドをクリップボードにコピーしました",
    "health.sev_high": "影響大",
    "health.sev_med": "要改善",
    "health.sev_info": "運用シグナル",
    "health.card_project_friction_title": "{project} で繰り返し失敗",
    "health.card_project_friction_fact": "改善可能なツール失敗が {count} 回発生（{top}）。",
    "health.card_project_friction_thrash": " さらに {file} で連続リトライ編集（{mins}分間に {edits} 回）。",
    "health.card_project_friction_why": "失敗のたびに1ターン分の思考とエラー回復コンテキストが {project} 内で浪費されます。",
    "health.card_project_friction_next": "{config_ref} に予防手順を追記してください（{suggestion}）。",
    "health.card_global_friction_title": "プロジェクト横断の失敗: {label}",
    "health.card_global_friction_fact": "{projects} 個のプロジェクトにまたがり計 {count} 回発生しました。",
    "health.card_global_friction_why": "特定プロジェクト固有ではないため、共通設定で1回直せば全プロジェクトのやり直しが減ります。",
    "health.card_global_friction_next": "{global_ref} を更新してください（{suggestion}）。",
    "health.card_cd_title": "`cd` コマンドの空回り",
    "health.card_cd_fact": "Bash 実行の {pct}% が単なる `cd` です。",
    "health.card_cd_why": "作業ディレクトリの迷走は余計なターン消費とパス誤認を招きます。",
    "health.card_cd_next": "グローバルの {instruction_file} に作業ディレクトリ規約を書いてください。",
    "health.card_prompts_title": "指示出し直し・訂正の比率が高い",
    "health.card_prompts_fact": "プロンプトの {steer}% が誘導、{correct}% がやり直し訂正です。",
    "health.card_prompts_why": "途中訂正が多いほど、誤った探索にトークンが費やされたことになります。",
    "health.card_prompts_next": "事前仕様の明確化や {instruction_file} への前提追記を検討してください。",
    "health.card_prune_title": "{layer} に整理可能な設定",
    "health.card_prune_fact": "未使用 {unused} 件、常時ロード肥大 {heavy} 件（毎セッション {tokens}）。",
    "health.card_prune_why": "常時ロード分は毎ターン積み上がり、未使用項目の放置は選択ノイズになります。",
    "health.card_prune_next": "{layer} の削減候補を見直し、圧縮または `paths:` 条件付きへ移行してください。",
    "health.none_flagged": "このスコープ・期間では大きな反復失敗や重い不要設定は見つかりませんでした。",
    "health.subagent_partial": "サブエージェント内訳注記: 全 {total} トークン（{total_runs} 回）のうち {known}（{known_runs} 回）のみエージェント別内訳あり。上位: {top}。",
    "health.subagent_unavailable": "サブエージェント内訳注記: このストア/期間では {total} トークン（{total_runs} 回）のエージェント別内訳が未記録です。",
    "health.subagent_top": "主なサブエージェント消費: {top}。",
    "health.healthy_title": "良好な状態 (Looks healthy)",
    "health.healthy_prompts": "プロンプト比率（誘導 {steer}% / 訂正 {correct}%）は自律性が高く良好です。",
    "health.healthy_no_global_friction": "複数プロジェクトにまたがる失敗の癖はありません。",
    "health.healthy_lean_global": "グローバル設定はスリムです（開始ベースライン ~{floor} のうち {config}）。",
    "overhead.title": "2. セッション開始時コンテキスト内訳",
    "overhead.subtitle": "{harness} で作業を始める前に毎回消費されるコンテキスト量と、設定ファイル由来の割合を示します。",
    "overhead.scope_note": "オーバーヘッド比較は全プロジェクト横断で表示し、MCP 等の差分を見やすくしています。",
    "overhead.floor_missing_title": "開始ベースラインがまだ観測されていません",
    "overhead.floor_missing_body": "この期間に {sessions} 件のセッションがありますが、開始時コンテキストの記録が含まれていません。新しいセッションの分析後に表示されます。",
    "overhead.callout_title": "なぜ Residual は Markdown を削っても減らないのか",
    "overhead.callout_body": "手元の設定ファイル（{readable}）が占めるのは {config} のみです。残りの {residual} は {harness} のシステムプロンプト、組み込みツール定義、および静的計測できない MCP ツールスキーマです。",
    "overhead.callout_delta": "下のプロジェクト別バーを比較すると、特定の MCP や重い設定ファイルを有効にしたプロジェクトだけ開始位置が高いことが分かります。",
    "overhead.legend_config": "読取可能な設定 ({tokens})",
    "overhead.legend_residual": "本体 + MCP 残余 ({tokens})",
    "overhead.clamped_note": "設定推定 ({config}) が観測最小値 ({floor}) 以上のため、残余を 0 に丸めています。",
    "overhead.per_project_title": "プロジェクト別の最小開始コンテキスト",
    "overhead.project_sessions": "{sessions} 回",
    "overhead.no_projects": "この期間にプロジェクト別の開始コンテキスト記録がありません。",
    "map.title": "3. 設定 × 利用実績マップ & エクスプローラー",
    "map.subtitle": "横軸＝利用回数、縦軸＝トークン重み。点や行をクリックすると、なぜコストがかかるかと次の対策を右側に表示します。",
    "map.zone_prune": "削減・見直しゾーン",
    "map.zone_declutter": "整理ゾーン (低起動コスト)",
    "map.zone_healthy": "有効活用コア",
    "map.axis_x": "期間内の利用回数",
    "map.axis_y": "トークン重み (起動時 ?? 静的)",
    "map.heavy_line": "800 tok 肥大ライン",
    "map.legend_critical": "常時ロード肥大 / 未使用",
    "map.legend_caution": "高コスト低頻度 / 重複 / 未発火",
    "map.legend_healthy": "活用中",
    "map.legend_unweighed": "重み未計測 (MCP等)",
    "map.non_event_label": "イベント非発生 / 孤立項目 ({count} 件):",
    "map.non_event_more": "他 {count} 件は下の表を参照",
    "map.no_plottable": "このスコープには利用回数計測対象の設定がありません。",
    "explain.empty": "左の「設定 × 利用実績マップ」の点、または下の表の行をクリックすると、ロード方式・コスト内訳・改善策を解説します。",
    "explain.startup": "起動時コスト",
    "explain.static": "本体/全体サイズ",
    "explain.uses": "利用回数",
    "explain.load_mode": "ロード方式",
    "explain.scope": "スコープ",
    "explain.verdict_healthy": "健全に活用中",
    "explain.verdict_catalog": "カタログ専用（非イベント種別）",
    "explain.verdict_orphaned": "過去の利用のみ（孤立）",
    "explain.why_always_on_heavy": "毎セッション開始時に全文（{tokens} トークン）が読まれます。800 トークン以上のため、関係のないタスクでも常に作業余白を圧迫します。",
    "explain.why_unused": "設定されているにもかかわらず対象期間の利用が 0 回です。説明文のみ起動ロードされる種類は削除しても起動時節約は {startup} のみ（本体 {body} はオンデマンド）ですが、常時ロード型なら毎セッション丸ごと節約できます。",
    "explain.why_costly_rare": "本体サイズが {body} と大きいのに、期間内の利用は {uses} 回のみです。滅多に使わない手順を外出しすると負荷を下げられます。",
    "explain.why_never_fires": "設定された `paths:` glob に一致するファイル読み込みが期間中に一度も発生しませんでした。",
    "explain.why_redundant": "説明文が別の設定と大きく重複しており、エージェントの呼び出し判断が曖昧になりやすい状態です。",
    "explain.why_orphaned": "過去のログでは {uses} 回使われましたが、現在の設定ファイルからは消えているか別場所へ移っています。",
    "explain.why_catalog_only": "この種別（{kind}）は呼び出しイベントを記録しないため利用回数 0 は異常ではありません。起動時トークン量で重さを判断します。",
    "explain.why_healthy": "サイズに対して十分に活用されています（{uses} 回利用）。",
    "explain.next_healthy": "現状維持で問題ありません。",
    "explain.next_catalog_only": "起動コストが重い場合は、特定ファイルでのみ使う節を `paths:` ルールへ分離してください。",
    "explain.next_orphaned": "通常は放置して問題ありません。設定を移動した直後なら再分析を実行してください。",
    "explorer.tab_waste": "最適化候補 ({count})",
    "explorer.tab_inventory": "全設定カタログ × 利用実績 ({count})",
    "explorer.search_placeholder": "ID・プロジェクト・種別で絞り込み...",
    "explorer.kind_all": "全種別",
    "explorer.status_all": "全ステータス",
    "explorer.status_flagged": "課題ありのみ",
    "explorer.status_unused": "未使用のみ",
    "explorer.status_active": "利用中",
    "explorer.status_catalog": "カタログ専用",
    "explorer.status_orphaned": "孤立",
    "explorer.col_surface": "設定項目",
    "explorer.col_scope": "スコープ",
    "explorer.col_startup": "起動時 tok",
    "explorer.col_static": "全体 tok",
    "explorer.col_uses": "利用回数",
    "explorer.col_mode": "方式 / 課題",
    "explorer.col_status": "状態 / 改善提案",
    "explorer.empty": "現在のフィルタ条件に一致する項目はありません。",
    "footer.privacy": "127.0.0.1 ローカル完結 · 外部通信ゼロ · トークンは JS メモリ内のみ保持",
    "footer.store": "ストア: {path}",
  },
};

export function t(lang, key, params = {}) {
  const dict = DICTIONARIES[lang] || DICTIONARIES.en;
  const fallback = DICTIONARIES.en;
  const template = dict[key] !== undefined ? dict[key] : (fallback[key] !== undefined ? fallback[key] : key);
  return template.replace(/\{([a-zA-Z0-9_]+)\}/g, (_, name) => {
    const val = params[name];
    return val === undefined || val === null ? "" : String(val);
  });
}

export function formatTokens(n) {
  if (n === null || n === undefined || Number.isNaN(Number(n))) {
    return "?";
  }
  const num = Number(n);
  if (num >= 1_000_000) {
    return `${(num / 1e6).toFixed(1)}M`;
  }
  if (num >= 1_000) {
    return `${(num / 1e3).toFixed(1)}k`;
  }
  return String(Math.round(num));
}

export function glossaryEntry(lang, termKey) {
  const entry = GLOSSARY[termKey];
  if (!entry) return null;
  const l = lang === "ja" ? "ja" : "en";
  return {
    term: entry.term[l] || entry.term.en,
    body: entry.body[l] || entry.body.en,
  };
}

export function wedgeToGlossaryKey(wedge) {
  switch (wedge) {
    case "UNUSED":
      return "unused";
    case "ALWAYS-ON HEAVY":
      return "always-on-heavy";
    case "COSTLY+RARE":
      return "costly-rare";
    case "NEVER-FIRES":
      return "never-fires";
    case "REDUNDANT":
      return "redundant";
    default:
      return "wedge";
  }
}

export function localizeWedge(lang, wedge) {
  const jaMap = {
    "UNUSED": "未使用",
    "ALWAYS-ON HEAVY": "常時ロード肥大",
    "COSTLY+RARE": "高コスト・低頻度",
    "NEVER-FIRES": "未発火ルール",
    "REDUNDANT": "重複目的",
  };
  if (lang === "ja" && jaMap[wedge]) {
    return `${jaMap[wedge]} (${wedge})`;
  }
  return wedge;
}

export function loadModeGlossaryKey(mode) {
  switch (mode) {
    case "startup_full":
      return "always-on";
    case "startup_description":
    case "on_demand":
      return "on-demand";
    case "path_conditional":
      return "path-conditional";
    default:
      return "residual";
  }
}

export function localizeLoadMode(lang, mode) {
  const map = {
    startup_full: {
      en: "Always-on (full body at startup)",
      ja: "常時ロード (起動時に全文)",
    },
    startup_description: {
      en: "Startup description + on-demand body",
      ja: "起動時は説明のみ + 本体はオンデマンド",
    },
    path_conditional: {
      en: "Path-conditional (loads on matching glob)",
      ja: "パス条件付き (一致時のみロード)",
    },
    on_demand: {
      en: "On-demand (loads when invoked)",
      ja: "オンデマンド (呼び出し時のみ)",
    },
    tool_schema: {
      en: "Tool schema (always injected, unweighed)",
      ja: "ツールスキーマ (毎回注入・重さ未計測)",
    },
  };
  const l = lang === "ja" ? "ja" : "en";
  return (map[mode] && map[mode][l]) || mode || "-";
}

export function localizeSurfaceKind(lang, kind) {
  const map = {
    skill: { en: "skill", ja: "スキル" },
    rule: { en: "rule", ja: "ルール" },
    claude_md: { en: "instruction file", ja: "指示ファイル" },
    mcp_server: { en: "MCP server", ja: "MCP サーバー" },
    mcp_tool: { en: "MCP tool", ja: "MCP ツール" },
    hook: { en: "hook", ja: "フック" },
    agent: { en: "agent", ja: "エージェント" },
    command: { en: "command", ja: "コマンド" },
    permission: { en: "permission", ja: "権限ルール" },
  };
  const l = lang === "ja" ? "ja" : "en";
  return (map[kind] && map[kind][l]) || kind;
}

export function localizeFrictionSuggestion(lang, label, instructionFile) {
  const file = instructionFile || "CLAUDE.md";
  const enMap = {
    "edit-precondition": "re-read before editing; a stale or fuzzy match keeps failing",
    "blocked-by-hook": "a habit keeps hitting a rule/hook — align workflow or rule",
    "command-not-found": "missing tool binary; install it or note its absence",
    "path-not-found": `paths are being guessed wrong — add a file map in ${file}`,
    "compile-error": "recurring compile spikes; clarify build conventions",
    "test-failure": "flaky or brittle tests; stabilize or document test command",
    "timeout": "slow commands; raise timeout or split the work",
    "tool-not-available": "called a nonexistent or deferred tool name",
    "input-validation": "tool called with invalid arguments",
    "web-error": "fetched URL returned HTTP error — update or drop dead links",
    "binary-file": "reader refused binary file — exclude or convert",
    "mcp-error": "MCP server erroring (auth/validation/upstream)",
  };
  const jaMap = {
    "edit-precondition": "編集前の再読み込みを徹底（古い内容や曖昧一致で失敗）",
    "blocked-by-hook": "フック/権限ルールに繰り返し引っかかっています",
    "command-not-found": "存在しないコマンドを実行 — ツール導入か代替明記が必要",
    "path-not-found": `ファイルパス推測ミス — ${file} にディレクトリ構成図を書くと激減します`,
    "compile-error": "コンパイルエラーが頻発 — ビルド手順や型前提の補強候補",
    "test-failure": "テスト失敗の反復 — 実行方法の明記または不安定テスト修正",
    "timeout": "コマンドのタイムアウト — 分割実行またはタイムアウト見直し",
    "tool-not-available": "存在しない/未ロードのツール名を呼び出しています",
    "input-validation": "ツール引数の形式エラーが繰り返されています",
    "web-error": "参照先 URL が HTTP エラーを返しています",
    "binary-file": "バイナリファイルをテキスト読み込みしようとしています",
    "mcp-error": "MCP サーバー側で認証・検証エラーが発生しています",
  };
  const table = lang === "ja" ? jaMap : enMap;
  return table[label] || label;
}

export function harnessCopyMeta(harness) {
  switch (harness) {
    case "opencode":
      return {
        displayName: "opencode",
        instructionFile: "AGENTS.md",
        globalRef: "~/.config/opencode",
        projectRef: ".opencode / AGENTS.md",
        readable: "AGENTS.md, commands, agent descriptions",
      };
    case "kilocode":
      return {
        displayName: "kilocode",
        instructionFile: "AGENTS.md",
        globalRef: "~/.config/kilo",
        projectRef: "AGENTS.md",
        readable: "AGENTS.md, command and skill descriptions",
      };
    default:
      return {
        displayName: "Claude Code",
        instructionFile: "CLAUDE.md",
        globalRef: "~/.claude",
        projectRef: ".claude / CLAUDE.md",
        readable: "CLAUDE.md, always-on rules, skill/agent descriptions",
      };
  }
}
