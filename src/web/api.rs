//! Typed Slice 1 API handlers (`/api/auth/exchange`, `/api/meta`, `/api/views/*`).

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Context;

use crate::adapter::harness::Harness;
use crate::cli::views::doctor::{DoctorPayload, GlobalFindingsPayload, build_doctor_payload};
use crate::cli::views::inventory::{InventoryPayload, build_inventory_payload};
use crate::cli::views::overhead::{OverheadPayload, build_overhead_payload};
use crate::cli::views::waste::{UnknownLoadModesPayload, WastePayload, build_waste_payload};
use crate::cli::window::window_meta;
use crate::core::period::TimeRange;
use crate::core::scope::ScopeFilter;
use crate::store::{OpenMode, Store};

use super::WebState;
use super::http::{RawRequest, RawResponse, WebError};
use super::query::{parse_harness_param, parse_query, parse_scope_param, parse_window_params_at};

/// One harness choice exposed by `GET /api/meta`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HarnessOption {
    pub id: &'static str,
    pub display_name: &'static str,
}

/// Typed payload returned by `GET /api/meta`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MetaResponse {
    pub harness: &'static str,
    pub available_harnesses: Vec<HarnessOption>,
    pub harness_switchable: bool,
    pub profiles: Vec<String>,
    pub language: &'static str,
    pub language_source: &'static str,
    pub frozen: bool,
    pub store_exists: bool,
    pub store_path: String,
    pub analyzed_at: Option<String>,
    pub session_count: i64,
    pub project_count: i64,
    pub projects: Vec<String>,
}

/// Typed response returned by `GET /api/views/doctor`.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DoctorViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    pub session_count: i64,
    pub project_count: i64,
    #[serde(flatten)]
    pub payload: DoctorPayload,
}

/// Typed response returned by `GET /api/views/overhead`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct OverheadViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    pub session_count: i64,
    pub project_count: i64,
    #[serde(flatten)]
    pub payload: OverheadPayload,
}

/// Typed response returned by `GET /api/views/waste`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct WasteViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    #[serde(flatten)]
    pub payload: WastePayload,
}

/// Typed response returned by `GET /api/views/inventory`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct InventoryViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    #[serde(flatten)]
    pub payload: InventoryPayload,
}

fn resolve_target_harness(
    state: &WebState,
    requested: Option<Harness>,
) -> Result<Harness, WebError> {
    let harness = requested.unwrap_or(state.default_harness);
    if state.explicit_db.is_some() && harness != state.default_harness {
        return Err(WebError::Conflict {
            code: "harness_locked",
            message: format!(
                "store is locked to '{}' via --db; cannot switch to '{}'",
                state.default_harness.label(),
                harness.label()
            ),
        });
    }
    Ok(harness)
}

fn open_store_for_harness(
    state: &WebState,
    harness: Harness,
) -> Result<(PathBuf, Option<Store>), WebError> {
    let env = state.session_env();
    let config_db = (harness == state.default_harness)
        .then_some(state.config_db.as_deref())
        .flatten();
    let db_path = crate::session::Session::resolve_frozen_path(
        &harness,
        state.explicit_db.clone(),
        config_db,
        &env,
    )
    .map_err(WebError::Internal)?;

    // In switchable mode, a harness that has not yet been analyzed has no DB
    // file on disk; treat it cleanly as an empty/unanalyzed store rather than 500.
    if state.explicit_db.is_none() && !db_path.exists() {
        return Ok((db_path, None));
    }

    let store = Store::open(&db_path, OpenMode::ReadOnly)
        .with_context(|| format!("open store {}", db_path.display()))
        .map_err(WebError::Internal)?;
    crate::session::guard_harness(&store, &harness, &db_path).map_err(WebError::Internal)?;
    Ok((db_path, Some(store)))
}

fn read_profiles_best_effort(state: &WebState) -> Vec<String> {
    let env = state.session_env();
    let Some(path) = crate::session_env::config_file_path(env.config_home, env.home) else {
        return Vec::new();
    };
    match crate::adapter::config_file::load(&path) {
        Ok(Some(file)) => {
            let mut names: Vec<String> = file.profiles.into_keys().collect();
            names.sort();
            names
        }
        _ => Vec::new(),
    }
}

struct ViewContext {
    harness: Harness,
    scope: ScopeFilter,
    window: TimeRange,
    store: Option<Store>,
}

fn prepare_view(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
    parse_scope: bool,
) -> Result<ViewContext, WebError> {
    let params = parse_query(req.query)?;
    let scope = if parse_scope {
        parse_scope_param(&params)?
    } else {
        ScopeFilter::All
    };
    let requested_harness = parse_harness_param(&params)?;
    let window = parse_window_params_at(&params, now_epoch_secs)?;
    let harness = resolve_target_harness(state, requested_harness)?;
    let (_path, store) = open_store_for_harness(state, harness)?;
    Ok(ViewContext {
        harness,
        scope,
        window,
        store,
    })
}

/// Trade a single-use, unexpired launch exchange code for the active session token.
pub(crate) fn handle_exchange(
    state: &WebState,
    req: &RawRequest<'_>,
    now: Instant,
) -> Result<RawResponse, WebError> {
    #[derive(serde::Deserialize)]
    struct ExchangeRequest {
        code: String,
    }
    #[derive(serde::Serialize)]
    struct ExchangeResponse {
        token: String,
    }

    let body: ExchangeRequest =
        serde_json::from_slice(req.body).map_err(|_| WebError::BadRequest {
            code: "invalid_json",
            message: "expected JSON body with 'code' field".to_string(),
        })?;
    if !state.exchanges.consume_exchange_code(&body.code, now) {
        return Err(WebError::Unauthorized);
    }
    RawResponse::json(&ExchangeResponse {
        token: state.token.to_hex(),
    })
}

/// Return active harness metadata, available harnesses, profiles, language, and store stats.
pub(crate) fn handle_meta(state: &WebState, req: &RawRequest<'_>) -> Result<RawResponse, WebError> {
    let params = parse_query(req.query)?;
    let requested = parse_harness_param(&params)?;
    let harness = resolve_target_harness(state, requested)?;
    let (db_path, store) = open_store_for_harness(state, harness)?;

    let (store_exists, analyzed_at, session_count, project_count, projects) = match store {
        Some(store) => {
            let analyzed_at = store.meta("analyzed_at")?;
            let (session_count, project_count) = store.session_stats(TimeRange::ALL)?;
            let projects = store.distinct_projects()?;
            (true, analyzed_at, session_count, project_count, projects)
        }
        None => (false, None, 0, 0, Vec::new()),
    };

    let available_harnesses = Harness::ALL
        .iter()
        .map(|h| HarnessOption {
            id: h.label(),
            display_name: h.display_name(),
        })
        .collect();

    RawResponse::json(&MetaResponse {
        harness: harness.label(),
        available_harnesses,
        harness_switchable: state.explicit_db.is_none(),
        profiles: read_profiles_best_effort(state),
        language: state.initial_language.label(),
        language_source: state.language_source.label(),
        frozen: state.frozen,
        store_exists,
        store_path: db_path.display().to_string(),
        analyzed_at,
        session_count,
        project_count,
        projects,
    })
}

/// Return the scope- and window-filtered doctor payload plus store metadata.
pub(crate) fn handle_doctor(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, true)?;
    let response = match ctx.store {
        Some(store) => {
            let (session_count, project_count) = store.session_stats(ctx.window)?;
            let payload = build_doctor_payload(&store, &ctx.scope, ctx.window)?;
            DoctorViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: session_count == 0,
                session_count,
                project_count,
                payload,
            }
        }
        None => DoctorViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            session_count: 0,
            project_count: 0,
            payload: DoctorPayload {
                global: ctx
                    .scope
                    .includes_global()
                    .then(GlobalFindingsPayload::default),
                projects: Vec::new(),
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the window-filtered overhead reconciliation payload.
pub(crate) fn handle_overhead(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, false)?;
    let response = match ctx.store {
        Some(store) => {
            let (session_count, project_count) = store.session_stats(ctx.window)?;
            let payload = build_overhead_payload(&store, ctx.window)?;
            OverheadViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: session_count == 0,
                session_count,
                project_count,
                payload,
            }
        }
        None => OverheadViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            session_count: 0,
            project_count: 0,
            payload: OverheadPayload {
                floor: None,
                config_tokens: 0,
                residual: None,
                per_project: Vec::new(),
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the scope- and window-filtered waste opportunities payload.
pub(crate) fn handle_waste(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, true)?;
    let response = match ctx.store {
        Some(store) => {
            let assembly = build_waste_payload(&store, &ctx.scope, ctx.window)?;
            WasteViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: assembly.payload.wedges.is_empty(),
                payload: assembly.payload,
            }
        }
        None => WasteViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            payload: WastePayload {
                wedges: Vec::new(),
                unknown_load_modes: UnknownLoadModesPayload {
                    count: 0,
                    labels: Vec::new(),
                },
                unresolved_rules: Vec::new(),
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the scope- and window-filtered inventory catalog x usage payload.
pub(crate) fn handle_inventory(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, true)?;
    let response = match ctx.store {
        Some(store) => {
            let assembly = build_inventory_payload(&store, &ctx.scope, ctx.window)?;
            InventoryViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: assembly.is_empty,
                payload: assembly.payload,
            }
        }
        None => InventoryViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            payload: InventoryPayload {
                surfaces: Vec::new(),
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use crate::adapter::harness::Harness;
    use crate::cli::views::{
        doctor::build_doctor_payload, inventory::build_inventory_payload,
        overhead::build_overhead_payload, waste::build_waste_payload,
    };
    use crate::core::optimize::AdvisorLanguage;
    use crate::core::period::TimeRange;
    use crate::core::scope::ScopeFilter;
    use crate::core::span::{SessionStart, Source, Span};
    use crate::core::subagent::SubagentRun;
    use crate::core::surface::{LoadMode, Scope, Surface};
    use crate::core::usage::UsageEvent;
    use crate::scratch::ScratchDir;
    use crate::session_env::{EnvRoots, LanguageSource};
    use crate::store::{IngestBatch, OpenMode, SessionMeta, Store};
    use crate::web::{
        CSP_HEADER_VALUE, EXCHANGE_TTL, ExchangeStore, MAX_BODY_BYTES, Method, RawRequest,
        RawResponse, SessionToken, WebState, handle_request_at, handle_request_at_epoch,
    };

    const PORT: u16 = 4567;

    fn test_state(
        state_home: Option<&Path>,
        config_home: Option<&Path>,
        explicit_db: Option<PathBuf>,
    ) -> WebState {
        WebState {
            env_roots: EnvRoots {
                state_home: state_home.map(Path::to_path_buf),
                config_home: config_home.map(Path::to_path_buf),
            },
            home: None,
            default_harness: Harness::Claude,
            config_db: None,
            explicit_db,
            frozen: false,
            initial_language: AdvisorLanguage::En,
            language_source: LanguageSource::Default,
            bound_port: PORT,
            token: SessionToken::from_bytes([0x42; 32]),
            exchanges: ExchangeStore::new(),
            dev_assets_dir: None,
            now: Instant::now,
        }
    }

    fn get_req<'a>(path: &'a str, query: &'a str, token: Option<&'a str>) -> RawRequest<'a> {
        RawRequest {
            method: Method::Get,
            path,
            query,
            host: Some("127.0.0.1:4567"),
            origin: None,
            token,
            body: &[],
            body_too_large: false,
        }
    }

    fn header_value<'a>(resp: &'a RawResponse, name: &str) -> Option<&'a str> {
        resp.extra_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn seed_synthetic_store(db_path: &Path) {
        let mut store = Store::open(db_path, OpenMode::ReadWrite).unwrap();
        store
            .replace_surfaces(&[
                Surface {
                    kind: "claude_md".to_string(),
                    id: "CLAUDE.md".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/CLAUDE.md".to_string(),
                    static_tokens: Some(400),
                    startup_tokens: Some(400),
                    load_mode: LoadMode::StartupFull,
                    paths: vec![],
                    description: None,
                },
                Surface {
                    kind: "rule".to_string(),
                    id: "heavy-rule".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/rules/heavy.md".to_string(),
                    static_tokens: Some(1_200),
                    startup_tokens: Some(1_200),
                    load_mode: LoadMode::StartupFull,
                    paths: vec![],
                    description: None,
                },
                Surface {
                    kind: "skill".to_string(),
                    id: "used-skill".to_string(),
                    scope: Scope::Global,
                    config_path: "/tmp/skills/used/SKILL.md".to_string(),
                    static_tokens: Some(500),
                    startup_tokens: Some(80),
                    load_mode: LoadMode::StartupDescription,
                    paths: vec![],
                    description: Some("Used workflow skill".to_string()),
                },
                Surface {
                    kind: "skill".to_string(),
                    id: "idle-skill".to_string(),
                    scope: Scope::Project("my-app".to_string()),
                    config_path: "/tmp/skills/idle/SKILL.md".to_string(),
                    static_tokens: Some(600),
                    startup_tokens: Some(90),
                    load_mode: LoadMode::StartupDescription,
                    paths: vec![],
                    description: Some("Unused project skill".to_string()),
                },
                Surface {
                    kind: "rule".to_string(),
                    id: "docs-rule".to_string(),
                    scope: Scope::Project("other-app".to_string()),
                    config_path: "/tmp/rules/docs.md".to_string(),
                    static_tokens: Some(300),
                    startup_tokens: Some(0),
                    load_mode: LoadMode::PathConditional,
                    paths: vec!["docs/**".to_string()],
                    description: None,
                },
            ])
            .unwrap();

        let s1_ms = 1_790_800_000_000_i64; // inside 2026-10-01..2026-10-07 JST
        let s1 = SessionMeta {
            id: "s1".to_string(),
            project: "my-app".to_string(),
            slug: "my-app".to_string(),
            root: String::new(),
            source_path: "/tmp/s1.jsonl".to_string(),
            sub_tokens: 300,
            sub_agent_count: 1,
            start: Some(SessionStart {
                timestamp_ms: s1_ms,
                ctx: 3_000,
            }),
        };
        let s1_span = Span {
            skill: "used-skill".to_string(),
            source: Source::Slash,
            started_epoch_ms: s1_ms + 5_000,
            duration_sec: 3.0,
            out_tokens: 250,
            ctx_growth: 10,
            ctx_start: 0,
            ctx_peak: 10,
            model: None,
            is_trailing: false,
            spawns: vec![],
            sub_tokens: 0,
            sub_agent_count: 0,
            sub_tokens_estimated: false,
        };
        let s1_usage = UsageEvent {
            surface_kind: "skill".to_string(),
            surface_id: "used-skill".to_string(),
            started_epoch_ms: s1_ms + 5_000,
            tool_use_id: None,
        };
        store
            .ingest(
                IngestBatch::new(&s1, &[s1_span], &[s1_usage])
                    .tool_errors(&[(s1_ms + 10_000, "timeout", "timed out", "Bash", "sleep 5")])
                    .work_events(&[(
                        s1_ms + 12_000,
                        "file_read",
                        "lib.rs",
                        Some("/repo/src/lib.rs"),
                    )])
                    .subagent_runs(&[SubagentRun {
                        agent: Some("Explore".to_string()),
                        agent_id: "Explore-1".to_string(),
                        run_path: "/tmp/sub.jsonl".to_string(),
                        tool_use_id: None,
                        parent_agent_id: None,
                        spawn_depth: 1,
                        model: Some("opus".to_string()),
                        prompt_id: None,
                        out_tokens: 300,
                        started_epoch_ms: s1_ms + 6_000,
                        root_tool_use_id: None,
                    }]),
            )
            .unwrap();

        let s2_ms = 1_700_000_000_000_i64; // older session outside 2026-10-01..2026-10-07
        let s2 = SessionMeta {
            id: "s2".to_string(),
            project: "other-app".to_string(),
            slug: "other-app".to_string(),
            root: String::new(),
            source_path: "/tmp/s2.jsonl".to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: s2_ms,
                ctx: 2_200,
            }),
        };
        store
            .ingest(IngestBatch::new(&s2, &[], &[]).tool_errors(&[(
                s2_ms + 5_000,
                "path-not-found",
                "missing",
                "Read",
                "nofile",
            )]))
            .unwrap();

        store
            .set_meta("analyzed_at", "2026-10-08T00:00:00+00:00")
            .unwrap();
        store.set_meta("harness", "claude").unwrap();
    }

    #[test]
    fn host_and_body_cap_and_origin_guards_reject_before_handlers() {
        let dir = ScratchDir::new("saniwalens-web", "guards");
        let db = dir.join("missing.db");
        let state = test_state(None, None, Some(db));
        let t0 = Instant::now();

        // Bad Host on / and /api/* -> 403 + security headers
        let bad_host = RawRequest {
            method: Method::Get,
            path: "/",
            query: "",
            host: Some("evil.com:4567"),
            origin: None,
            token: None,
            body: &[],
            body_too_large: false,
        };
        let resp = handle_request_at(&state, &bad_host, t0);
        assert_eq!(resp.status, 403);
        assert_eq!(
            header_value(&resp, "Content-Security-Policy"),
            Some(CSP_HEADER_VALUE)
        );
        assert_eq!(
            header_value(&resp, "X-Content-Type-Options"),
            Some("nosniff")
        );

        // Body at MAX_BODY_BYTES passes body check (fails JSON parse as 400, not 413)
        let exact_body = vec![b' '; MAX_BODY_BYTES];
        let max_ok = RawRequest {
            method: Method::Post,
            path: "/api/auth/exchange",
            query: "",
            host: Some("localhost:4567"),
            origin: Some("http://localhost:4567"),
            token: None,
            body: &exact_body,
            body_too_large: false,
        };
        assert_eq!(handle_request_at(&state, &max_ok, t0).status, 400);

        // Body > MAX_BODY_BYTES or body_too_large = true -> 413 + no-store
        let over_body = vec![b' '; MAX_BODY_BYTES + 1];
        let too_big = RawRequest {
            body: &over_body,
            ..max_ok.clone()
        };
        let resp_big = handle_request_at(&state, &too_big, t0);
        assert_eq!(resp_big.status, 413);
        assert_eq!(header_value(&resp_big, "Cache-Control"), Some("no-store"));

        let flagged_big = RawRequest {
            body: b"{}",
            body_too_large: true,
            ..max_ok.clone()
        };
        assert_eq!(handle_request_at(&state, &flagged_big, t0).status, 413);

        // Missing or foreign Origin on POST -> 403
        let missing_origin = RawRequest {
            origin: None,
            body: b"{}",
            ..max_ok.clone()
        };
        assert_eq!(handle_request_at(&state, &missing_origin, t0).status, 403);

        let foreign_origin = RawRequest {
            origin: Some("https://evil.example:4567"),
            body: b"{}",
            ..max_ok
        };
        assert_eq!(handle_request_at(&state, &foreign_origin, t0).status, 403);
    }

    #[test]
    fn exchange_endpoint_trades_code_once_and_guards_api_routes() {
        let state = test_state(None, None, None);
        let t0 = Instant::now();
        let code = state.issue_exchange_code_at(t0).unwrap();
        let body = serde_json::to_vec(&serde_json::json!({ "code": code })).unwrap();

        let post_exchange = RawRequest {
            method: Method::Post,
            path: "/api/auth/exchange",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin: Some("http://127.0.0.1:4567"),
            token: None,
            body: &body,
            body_too_large: false,
        };
        let ok = handle_request_at(&state, &post_exchange, t0 + Duration::from_secs(10));
        assert_eq!(ok.status, 200);
        assert_eq!(header_value(&ok, "Cache-Control"), Some("no-store"));
        let json: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
        assert_eq!(json["token"], state.token.to_hex());

        // Second attempt fails with 401
        assert_eq!(
            handle_request_at(&state, &post_exchange, t0 + Duration::from_secs(10)).status,
            401
        );

        // Expired attempt (> 30s) fails with 401
        let expired_code = state.issue_exchange_code_at(t0).unwrap();
        let expired_body =
            serde_json::to_vec(&serde_json::json!({ "code": expired_code })).unwrap();
        let expired_req = RawRequest {
            body: &expired_body,
            ..post_exchange
        };
        assert_eq!(
            handle_request_at(
                &state,
                &expired_req,
                t0 + EXCHANGE_TTL + Duration::from_secs(1)
            )
            .status,
            401
        );

        // API endpoints require X-Saniwalens-Token
        assert_eq!(
            handle_request_at(&state, &get_req("/api/meta", "", None), t0).status,
            401
        );
        assert_eq!(
            handle_request_at(&state, &get_req("/api/views/doctor", "", Some("wrong")), t0).status,
            401
        );
        assert_eq!(
            handle_request_at(&state, &get_req("/api/unknown", "", None), t0).status,
            401
        );

        let token = state.token.to_hex();
        assert_eq!(
            handle_request_at(&state, &get_req("/api/unknown", "", Some(&token)), t0).status,
            404
        );
    }

    #[test]
    fn meta_reports_profiles_projects_harness_switchability_and_missing_store() {
        let dir = ScratchDir::new("saniwalens-web", "meta");
        let state_home = dir.join("state");
        let config_home = dir.join("config");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        std::fs::create_dir_all(config_home.join("saniwalens")).unwrap();
        std::fs::write(
            config_home.join("saniwalens/config.toml"),
            "[profiles.work]\nharness = \"claude\"\n[profiles.personal]\nharness = \"opencode\"\n",
        )
        .unwrap();
        let claude_db = state_home.join("saniwalens").join("saniwalens.db");
        seed_synthetic_store(&claude_db);

        let mut state = test_state(Some(&state_home), Some(&config_home), None);
        state.initial_language = AdvisorLanguage::Ja;
        state.language_source = LanguageSource::Flag;
        let token = state.token.to_hex();
        let t0 = Instant::now();

        let resp = handle_request_at(&state, &get_req("/api/meta", "", Some(&token)), t0);
        assert_eq!(resp.status, 200);
        let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(json["harness"], "claude");
        assert_eq!(json["harness_switchable"], true);
        assert_eq!(json["profiles"], serde_json::json!(["personal", "work"]));
        assert_eq!(json["language"], "ja");
        assert_eq!(json["language_source"], "flag");
        assert_eq!(json["frozen"], false);
        assert_eq!(json["store_exists"], true);
        assert_eq!(json["analyzed_at"], "2026-10-08T00:00:00+00:00");
        assert_eq!(json["session_count"], 2);
        assert_eq!(json["project_count"], 2);
        assert_eq!(json["projects"], serde_json::json!(["my-app", "other-app"]));
        assert_eq!(json["available_harnesses"].as_array().unwrap().len(), 3);

        // Unanalyzed switchable harness returns store_exists: false cleanly
        let opencode_meta = handle_request_at(
            &state,
            &get_req("/api/meta", "harness=opencode", Some(&token)),
            t0,
        );
        assert_eq!(opencode_meta.status, 200);
        let oc: serde_json::Value = serde_json::from_slice(&opencode_meta.body).unwrap();
        assert_eq!(oc["harness"], "opencode");
        assert_eq!(oc["store_exists"], false);
        assert_eq!(oc["analyzed_at"], serde_json::Value::Null);
        assert_eq!(oc["session_count"], 0);
        assert_eq!(oc["project_count"], 0);
        assert_eq!(oc["projects"], serde_json::json!([]));

        // Unanalyzed switchable view returns empty state cleanly without 500
        for view_path in [
            "/api/views/doctor",
            "/api/views/overhead",
            "/api/views/waste",
            "/api/views/inventory",
        ] {
            let oc_view = handle_request_at(
                &state,
                &get_req(view_path, "harness=opencode", Some(&token)),
                t0,
            );
            assert_eq!(oc_view.status, 200, "failed on {view_path}");
            let oc_json: serde_json::Value = serde_json::from_slice(&oc_view.body).unwrap();
            assert_eq!(oc_json["harness"], "opencode");
            assert_eq!(oc_json["store_exists"], false);
            assert_eq!(oc_json["empty"], true);
        }
    }

    #[test]
    fn corrupt_db_returns_500_without_leaking_sqlite_or_path_details() {
        let dir = ScratchDir::new("saniwalens-web", "corrupt-db");
        let corrupt_db = dir.join("secret-corrupt.db");
        std::fs::write(&corrupt_db, b"not a sqlite file").unwrap();

        let state = test_state(None, None, Some(corrupt_db));
        let token = state.token.to_hex();
        let resp = handle_request_at(
            &state,
            &get_req("/api/views/doctor", "", Some(&token)),
            Instant::now(),
        );
        assert_eq!(resp.status, 500);
        let body = String::from_utf8(resp.body).unwrap();
        assert!(!body.contains("secret-corrupt.db"), "{body}");
        assert!(!body.to_lowercase().contains("sqlite"), "{body}");
        assert!(!body.to_lowercase().contains("not a database"), "{body}");
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["error"]["code"], "internal_error");
        assert_eq!(json["error"]["message"], "internal server error");
    }

    #[test]
    fn method_not_allowed_and_head_requests_enforce_http_methods() {
        let state = test_state(None, None, None);
        let token = state.token.to_hex();
        let t0 = Instant::now();

        let get_exchange = get_req("/api/auth/exchange", "", None);
        assert_eq!(handle_request_at(&state, &get_exchange, t0).status, 405);

        let post_meta = RawRequest {
            method: Method::Post,
            path: "/api/meta",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin: Some("http://127.0.0.1:4567"),
            token: Some(&token),
            body: b"{}",
            body_too_large: false,
        };
        assert_eq!(handle_request_at(&state, &post_meta, t0).status, 405);

        let post_root = RawRequest {
            path: "/",
            token: None,
            ..post_meta
        };
        assert_eq!(handle_request_at(&state, &post_root, t0).status, 405);

        let head_root = RawRequest {
            method: Method::Head,
            ..get_req("/", "", None)
        };
        let head_resp = handle_request_at(&state, &head_root, t0);
        assert_eq!(head_resp.status, 200);
        assert!(head_resp.body.is_empty());
        assert_eq!(
            header_value(&head_resp, "Content-Security-Policy"),
            Some(CSP_HEADER_VALUE)
        );
    }

    #[test]
    fn explicit_db_locks_harness_and_internal_error_never_leaks_paths() {
        let dir = ScratchDir::new("saniwalens-web", "lock-and-err");
        let missing_secret_db = dir.join("secret-dir/private-store.db");
        let state = test_state(None, None, Some(missing_secret_db));
        let token = state.token.to_hex();
        let t0 = Instant::now();

        // --db lock in /api/meta and conflict on ?harness=opencode
        let conflict_meta = handle_request_at(
            &state,
            &get_req("/api/meta", "harness=opencode", Some(&token)),
            t0,
        );
        assert_eq!(conflict_meta.status, 409);
        let conflict_json: serde_json::Value = serde_json::from_slice(&conflict_meta.body).unwrap();
        assert_eq!(conflict_json["error"]["code"], "harness_locked");

        let conflict_view = handle_request_at(
            &state,
            &get_req("/api/views/doctor", "harness=kilocode", Some(&token)),
            t0,
        );
        assert_eq!(conflict_view.status, 409);

        // Explicit missing/unreadable DB triggers 500 Internal without leaking path
        let err_resp = handle_request_at(&state, &get_req("/api/meta", "", Some(&token)), t0);
        assert_eq!(err_resp.status, 500);
        let body_text = String::from_utf8(err_resp.body).unwrap();
        assert!(!body_text.contains("secret-dir"), "{body_text}");
        assert!(!body_text.contains("private-store.db"), "{body_text}");
        let err_json: serde_json::Value = serde_json::from_str(&body_text).unwrap();
        assert_eq!(err_json["error"]["code"], "internal_error");
        assert_eq!(err_json["error"]["message"], "internal server error");
    }

    #[test]
    fn all_four_view_endpoints_match_cli_payload_builders_and_filters() {
        let dir = ScratchDir::new("saniwalens-web", "views-parity");
        let db = dir.join("store.db");
        seed_synthetic_store(&db);
        let state = test_state(None, None, Some(db.clone()));
        let token = state.token.to_hex();
        let store = Store::open(&db, OpenMode::ReadOnly).unwrap();
        let t0 = Instant::now();
        let now_epoch = 1_791_385_000_i64;

        let scope = ScopeFilter::Project(Some("my-app".to_string()));
        let window = TimeRange {
            start: Some(1_790_780_400),
            end: Some(1_791_385_199),
        };
        let query = "scope=project%3Amy-app&since=2026-10-01&until=2026-10-07";

        // 1. Doctor parity
        let doc_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/doctor", query, Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(doc_resp.status, 200);
        let doc_json: serde_json::Value = serde_json::from_slice(&doc_resp.body).unwrap();
        let expected_doc =
            serde_json::to_value(build_doctor_payload(&store, &scope, window).unwrap()).unwrap();
        assert_eq!(doc_json["harness"], "claude");
        assert_eq!(doc_json["store_exists"], true);
        assert_eq!(doc_json["empty"], false);
        assert_eq!(doc_json["session_count"], 1);
        assert_eq!(doc_json["project_count"], 1);
        assert_eq!(doc_json["global"], expected_doc["global"]);
        assert_eq!(doc_json["projects"], expected_doc["projects"]);
        assert_eq!(doc_json["window"], expected_doc["window"]);

        // 2. Overhead parity (bounded via ?last=30d at deterministic now_epoch)
        let oh_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/overhead", "last=30d", Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(oh_resp.status, 200);
        let oh_json: serde_json::Value = serde_json::from_slice(&oh_resp.body).unwrap();
        let rolling = TimeRange {
            start: Some(now_epoch - 30 * 86_400),
            end: Some(now_epoch),
        };
        let expected_oh =
            serde_json::to_value(build_overhead_payload(&store, rolling).unwrap()).unwrap();
        assert_eq!(oh_json["floor"], expected_oh["floor"]);
        assert_eq!(oh_json["config_tokens"], expected_oh["config_tokens"]);
        assert_eq!(oh_json["residual"], expected_oh["residual"]);
        assert_eq!(oh_json["per_project"], expected_oh["per_project"]);
        assert_eq!(oh_json["window"], expected_oh["window"]);

        // 3. Waste parity (unfiltered and scoped)
        let waste_resp = handle_request_at_epoch(
            &state,
            &get_req(
                "/api/views/waste",
                "scope=&last=&since=&until=",
                Some(&token),
            ),
            t0,
            now_epoch,
        );
        assert_eq!(waste_resp.status, 200);
        let waste_json: serde_json::Value = serde_json::from_slice(&waste_resp.body).unwrap();
        let expected_waste = serde_json::to_value(
            build_waste_payload(&store, &ScopeFilter::All, TimeRange::ALL)
                .unwrap()
                .payload,
        )
        .unwrap();
        assert_eq!(waste_json["wedges"], expected_waste["wedges"]);
        assert_eq!(
            waste_json["unknown_load_modes"],
            expected_waste["unknown_load_modes"]
        );
        assert_eq!(
            waste_json["unresolved_rules"],
            expected_waste["unresolved_rules"]
        );

        // 4. Inventory parity
        let inv_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/inventory", query, Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(inv_resp.status, 200);
        let inv_json: serde_json::Value = serde_json::from_slice(&inv_resp.body).unwrap();
        let expected_inv = serde_json::to_value(
            build_inventory_payload(&store, &scope, window)
                .unwrap()
                .payload,
        )
        .unwrap();
        assert_eq!(inv_json["surfaces"], expected_inv["surfaces"]);
        assert_eq!(inv_json["window"], expected_inv["window"]);

        // Conflicting window params -> 400
        let bad_win = handle_request_at_epoch(
            &state,
            &get_req(
                "/api/views/doctor",
                "last=7d&since=2026-10-01",
                Some(&token),
            ),
            t0,
            now_epoch,
        );
        assert_eq!(bad_win.status, 400);

        // Empty store -> empty: true with valid payload
        let empty_db = dir.join("empty.db");
        Store::open(&empty_db, OpenMode::ReadWrite).unwrap();
        let empty_state = test_state(None, None, Some(empty_db));
        let empty_tok = empty_state.token.to_hex();
        let empty_doc = handle_request_at_epoch(
            &empty_state,
            &get_req("/api/views/doctor", "", Some(&empty_tok)),
            t0,
            now_epoch,
        );
        assert_eq!(empty_doc.status, 200);
        let empty_doc_json: serde_json::Value = serde_json::from_slice(&empty_doc.body).unwrap();
        assert_eq!(empty_doc_json["empty"], true);
        assert_eq!(empty_doc_json["session_count"], 0);
    }

    #[test]
    fn static_hook_serves_root_with_csp_and_rejects_path_traversal() {
        let state = test_state(None, None, None);
        let t0 = Instant::now();

        let root = handle_request_at(&state, &get_req("/", "", None), t0);
        assert_eq!(root.status, 200);
        assert_eq!(root.content_type, "text/html; charset=utf-8");
        assert_eq!(
            header_value(&root, "Content-Security-Policy"),
            Some(CSP_HEADER_VALUE)
        );
        assert_eq!(
            header_value(&root, "X-Content-Type-Options"),
            Some("nosniff")
        );

        for traversal in [
            "/assets/../Cargo.toml",
            "/assets/%2e%2e/secret",
            "/assets/..%2fCargo.toml",
            "/assets/%2e%2e%5csecret",
            "/../Cargo.toml",
        ] {
            let resp = handle_request_at(&state, &get_req(traversal, "", None), t0);
            assert_eq!(resp.status, 404, "expected 404 for {traversal}");
        }
    }
}
