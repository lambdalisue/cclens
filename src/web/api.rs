//! Typed API handlers (`/api/auth/exchange`, `/api/meta`, `/api/views/*`, `/api/sql*`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::adapter::config_file::{
    profile_name_is_valid, render_default_harness, render_language, render_profile,
};
use crate::adapter::harness::{Harness, HarnessCapabilities};
use crate::cli::cleanup::{collect_entries, format_bytes, select_victims, sweep_area};
use crate::cli::views::doctor::{DoctorPayload, GlobalFindingsPayload, build_doctor_payload};
use crate::cli::views::failures::{FailuresPayload, UnknownLabelsPayload, build_failures_payload};
use crate::cli::views::inventory::{InventoryPayload, build_inventory_payload};
use crate::cli::views::models::{ModelsPayload, build_models_payload};
use crate::cli::views::overhead::{OverheadPayload, build_overhead_payload};
use crate::cli::views::prompts::{PromptsPayload, build_prompts_payload};
use crate::cli::views::sessions::{SessionsPayload, build_sessions_payload};
use crate::cli::views::stuck::{StuckPayload, build_stuck_payload};
use crate::cli::views::trend::{TrendPayload, build_trend_payload, empty_trend_payload};
use crate::cli::views::usage::{
    UsageByTimePayload, UsagePayload, UsageTokensPayload, build_usage_by_time_payload,
    build_usage_payload,
};
use crate::cli::views::waste::{UnknownLoadModesPayload, WastePayload, build_waste_payload};
use crate::cli::window::window_meta;
use crate::core::optimize::AdvisorLanguage;
use crate::core::period::TimeRange;
use crate::core::scope::ScopeFilter;
use crate::core::subagent::SplitCoverage;
use crate::session_env::home_dir;
use crate::store::{OpenMode, SchemaObject, SqlQueryError, Store};
use crate::web::failure::{Failure, FailureCategory};

use super::WebState;
use super::http::{RawRequest, RawResponse, WebError};
use super::jobs::{JobEvent, JobKind, new_job_id};
use super::query::{
    parse_bucket, parse_harness_param, parse_pair_window, parse_query, parse_scope_param,
    parse_session_sort, parse_window_params_at,
};

const DEFAULT_SQL_LIMIT: usize = 200;
const MAX_SQL_LIMIT: usize = 5_000;
const SQL_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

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
    pub capabilities: HarnessCapabilities,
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
    /// Why `config.toml` could not be read, when the best-effort read
    /// degraded to empty profiles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_error: Option<Failure>,
    /// Recent server-internal faults that belong to no job.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub health: Vec<Failure>,
    /// The analyze or plan run holding this harness's in-flight guard, so a
    /// reloaded page can rejoin its stream at boot (at most one per harness).
    pub running_jobs: Vec<crate::web::jobs::RunningJob>,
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

/// Typed response returned by `GET /api/views/failures`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct FailuresViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    #[serde(flatten)]
    pub payload: FailuresPayload,
}

/// Typed response returned by `GET /api/views/stuck`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct StuckViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    #[serde(flatten)]
    pub payload: StuckPayload,
}

/// Typed response returned by `GET /api/views/trend`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct TrendViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    #[serde(flatten)]
    pub payload: TrendPayload,
}

/// Typed response returned by `GET /api/views/usage` (per-skill mode).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct UsageSkillsViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    pub mode: &'static str,
    #[serde(flatten)]
    pub payload: UsagePayload,
}

/// Typed response returned by `GET /api/views/usage?by=<bucket>`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct UsageByTimeViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    pub mode: &'static str,
    pub bucket: &'static str,
    #[serde(flatten)]
    pub payload: UsageByTimePayload,
}

/// Typed response returned by `GET /api/views/models`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ModelsViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    #[serde(flatten)]
    pub payload: ModelsPayload,
}

/// Typed response returned by `GET /api/views/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SessionsViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    pub sort: &'static str,
    #[serde(flatten)]
    pub payload: SessionsPayload,
}

/// Typed response returned by `GET /api/views/prompts`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PromptsViewResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub empty: bool,
    pub supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported_reason: Option<&'static str>,
    pub session_count: i64,
    #[serde(flatten)]
    pub payload: PromptsPayload,
}

/// Typed response returned by `GET /api/sql/schema`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct SqlSchemaResponse {
    pub harness: &'static str,
    pub store_exists: bool,
    pub objects: Vec<SchemaObject>,
}

/// Typed response returned by `POST /api/sql`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct SqlResponse {
    pub harness: &'static str,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub row_count: usize,
    pub truncated: bool,
    pub limit: usize,
    pub elapsed_ms: u64,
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
    let config_db = crate::web::config_db_for_harness(
        harness,
        state.default_harness,
        state.config_db.as_deref(),
    );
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

/// Read the live `config.toml` for `/api/meta`'s profile list. Best-effort
/// by contract: `/api/meta` drives the whole page load and must survive a
/// broken config, so a missing file is the normal empty case and a broken
/// one degrades to empty after being recorded — never silently. The strict
/// counterpart is `read_config_response`, which surfaces the same failures
/// as a 500 because the editing surface must not pretend a broken file
/// exists.
fn read_profiles_best_effort(state: &WebState) -> (Vec<String>, Option<Failure>) {
    let Some(path) = config_path_for(state) else {
        return (Vec::new(), None);
    };
    match crate::adapter::config_file::load(&path) {
        Ok(Some(file)) => {
            let mut names: Vec<String> = file.profiles.into_keys().collect();
            names.sort();
            (names, None)
        }
        Ok(None) => (Vec::new(), None),
        Err(err) => {
            eprintln!("{}", broken_config_record(&path, &err));
            let failure = Failure::new(
                FailureCategory::ConfigInvalid,
                &config_error_headline(&err),
                None,
                state.home.as_deref().or(home_dir()),
            );
            (Vec::new(), Some(failure))
        }
    }
}

/// The first line of each error in the chain: a TOML parse error quotes the
/// offending source line after its headline, and a value on that line (a
/// relative `db` path, a profile name) is not path-shaped enough to mask.
fn config_error_headline(err: &anyhow::Error) -> String {
    err.chain()
        .filter_map(|cause| cause.to_string().lines().next().map(str::to_string))
        .collect::<Vec<_>>()
        .join(": ")
}

/// The stderr record for a `config.toml` that cannot be read or parsed when
/// a best-effort caller degrades instead of failing the request.
fn broken_config_record(path: &Path, err: &anyhow::Error) -> String {
    format!(
        "saniwalens web: ignoring unreadable config {}: {err:#}",
        path.display()
    )
}

struct ViewContext {
    harness: Harness,
    scope: ScopeFilter,
    window: TimeRange,
    store: Option<Store>,
}

fn resolve_harness_store(
    state: &WebState,
    params: &BTreeMap<String, String>,
) -> Result<(Harness, PathBuf, Option<Store>), WebError> {
    let requested = parse_harness_param(params)?;
    let harness = resolve_target_harness(state, requested)?;
    let (db_path, store) = open_store_for_harness(state, harness)?;
    Ok((harness, db_path, store))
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
    let window = parse_window_params_at(&params, now_epoch_secs)?;
    let (harness, _path, store) = resolve_harness_store(state, &params)?;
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
    let (harness, db_path, store) = resolve_harness_store(state, &params)?;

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

    let (profiles, config_error) = read_profiles_best_effort(state);
    RawResponse::json(&MetaResponse {
        harness: harness.label(),
        available_harnesses,
        harness_switchable: state.explicit_db.is_none(),
        capabilities: harness.capabilities(),
        profiles,
        language: state.initial_language.label(),
        language_source: state.language_source.label(),
        frozen: state.frozen,
        store_exists,
        store_path: db_path.display().to_string(),
        analyzed_at,
        session_count,
        project_count,
        projects,
        config_error,
        health: crate::web::failure::server_faults(),
        running_jobs: state.jobs.running_job(harness).into_iter().collect(),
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

/// Return the scope- and window-filtered failures payload.
pub(crate) fn handle_failures(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, true)?;
    let response = match ctx.store {
        Some(store) => {
            let payload = build_failures_payload(&store, &ctx.harness, &ctx.scope, ctx.window)?;
            FailuresViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: payload.total == 0,
                payload,
            }
        }
        None => FailuresViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            payload: FailuresPayload {
                total: 0,
                failures: Vec::new(),
                unknown_labels: UnknownLabelsPayload {
                    count: 0,
                    labels: Vec::new(),
                },
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the window-filtered stuck thrash-episodes payload.
pub(crate) fn handle_stuck(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, false)?;
    let response = match ctx.store {
        Some(store) => {
            let payload = build_stuck_payload(&store, ctx.window)?;
            StuckViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: payload.episodes.is_empty(),
                payload,
            }
        }
        None => StuckViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            payload: StuckPayload {
                episodes: Vec::new(),
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the two-window comparison trend payload.
pub(crate) fn handle_trend(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let params = parse_query(req.query)?;
    let pair = parse_pair_window(&params, now_epoch_secs)?;
    let (harness, _path, store) = resolve_harness_store(state, &params)?;
    let response = match store {
        Some(store) => {
            let payload = build_trend_payload(&store, pair)?;
            TrendViewResponse {
                harness: harness.label(),
                store_exists: true,
                empty: payload.is_empty(),
                payload,
            }
        }
        None => TrendViewResponse {
            harness: harness.label(),
            store_exists: false,
            empty: true,
            payload: empty_trend_payload(pair),
        },
    };
    RawResponse::json(&response)
}

/// Return per-skill/per-agent usage or time-bucketed usage when `?by=` is set.
pub(crate) fn handle_usage(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let params = parse_query(req.query)?;
    let bucket = parse_bucket(&params)?;
    let window = parse_window_params_at(&params, now_epoch_secs)?;
    let (harness, _path, store) = resolve_harness_store(state, &params)?;

    if let Some(bucket) = bucket {
        let response = match store {
            Some(store) => {
                let payload = build_usage_by_time_payload(&store, bucket, window)?;
                UsageByTimeViewResponse {
                    harness: harness.label(),
                    store_exists: true,
                    empty: payload.buckets.is_empty(),
                    mode: "by_time",
                    bucket: bucket.label(),
                    payload,
                }
            }
            None => UsageByTimeViewResponse {
                harness: harness.label(),
                store_exists: false,
                empty: true,
                mode: "by_time",
                bucket: bucket.label(),
                payload: UsageByTimePayload {
                    buckets: Vec::new(),
                    window: window_meta(window),
                },
            },
        };
        return RawResponse::json(&response);
    }

    let response = match store {
        Some(store) => {
            let payload = build_usage_payload(&store, window)?;
            let empty = payload.skills.is_empty()
                && payload.agents.is_empty()
                && payload.tokens.sub_tokens == 0;
            UsageSkillsViewResponse {
                harness: harness.label(),
                store_exists: true,
                empty,
                mode: "skills",
                payload,
            }
        }
        None => UsageSkillsViewResponse {
            harness: harness.label(),
            store_exists: false,
            empty: true,
            mode: "skills",
            payload: UsagePayload {
                tokens: UsageTokensPayload {
                    main_out: 0,
                    sub_tokens: 0,
                    sub_agents: 0,
                },
                agent_split: SplitCoverage::default(),
                agents: Vec::new(),
                skills: Vec::new(),
                window: window_meta(window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the window-filtered main-thread vs subagent model breakdown payload.
pub(crate) fn handle_models(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, false)?;
    let response = match ctx.store {
        Some(store) => {
            let payload = build_models_payload(&store, ctx.window)?;
            ModelsViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: payload.main.is_empty() && payload.subagents.is_empty(),
                payload,
            }
        }
        None => ModelsViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            payload: ModelsPayload {
                main: Vec::new(),
                subagents: Vec::new(),
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the sorted, window-filtered sessions breakdown payload.
pub(crate) fn handle_sessions(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let params = parse_query(req.query)?;
    let sort = parse_session_sort(&params)?;
    let window = parse_window_params_at(&params, now_epoch_secs)?;
    let (harness, _path, store) = resolve_harness_store(state, &params)?;

    let response = match store {
        Some(store) => {
            let payload = build_sessions_payload(&store, sort, window)?;
            SessionsViewResponse {
                harness: harness.label(),
                store_exists: true,
                empty: payload.sessions.is_empty(),
                sort: sort.label(),
                payload,
            }
        }
        None => SessionsViewResponse {
            harness: harness.label(),
            store_exists: false,
            empty: true,
            sort: sort.label(),
            payload: SessionsPayload {
                sessions: Vec::new(),
                window: window_meta(window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return the window-filtered prompt behavior and candidate payload with honest
/// harness capability flags.
pub(crate) fn handle_prompts(
    state: &WebState,
    req: &RawRequest<'_>,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    let ctx = prepare_view(state, req, now_epoch_secs, false)?;
    let supported = ctx.harness.capabilities().supports_prompts;
    let unsupported_reason = (!supported).then_some("prompts_not_ingested");
    let response = match ctx.store {
        Some(store) => {
            let (session_count, _) = store.session_stats(ctx.window)?;
            let payload = build_prompts_payload(&store, ctx.window)?;
            PromptsViewResponse {
                harness: ctx.harness.label(),
                store_exists: true,
                empty: !supported || payload.total == 0,
                supported,
                unsupported_reason,
                session_count,
                payload,
            }
        }
        None => PromptsViewResponse {
            harness: ctx.harness.label(),
            store_exists: false,
            empty: true,
            supported,
            unsupported_reason,
            session_count: 0,
            payload: PromptsPayload {
                total: 0,
                behaviors: Vec::new(),
                candidates: Vec::new(),
                pruned_prompts: 0,
                window: window_meta(ctx.window),
            },
        },
    };
    RawResponse::json(&response)
}

/// Return user tables and views from `sqlite_master` for the SQL Explorer.
pub(crate) fn handle_sql_schema(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    let params = parse_query(req.query)?;
    let (harness, _path, store) = resolve_harness_store(state, &params)?;
    let response = match store {
        Some(store) => SqlSchemaResponse {
            harness: harness.label(),
            store_exists: true,
            objects: store.schema_objects()?,
        },
        None => SqlSchemaResponse {
            harness: harness.label(),
            store_exists: false,
            objects: Vec::new(),
        },
    };
    RawResponse::json(&response)
}

/// Execute one bounded read-only SQL query against the selected harness store.
pub(crate) fn handle_sql(state: &WebState, req: &RawRequest<'_>) -> Result<RawResponse, WebError> {
    handle_sql_with_timeout(state, req, SQL_QUERY_TIMEOUT)
}

pub(crate) fn handle_sql_with_timeout(
    state: &WebState,
    req: &RawRequest<'_>,
    timeout: Duration,
) -> Result<RawResponse, WebError> {
    #[derive(serde::Deserialize)]
    struct SqlRequest {
        query: String,
        harness: Option<String>,
        limit: Option<usize>,
    }

    let body: SqlRequest = serde_json::from_slice(req.body).map_err(|_| WebError::BadRequest {
        code: "invalid_json",
        message: "expected JSON body with 'query' field".to_string(),
    })?;

    let trimmed = body.query.trim();
    if trimmed.is_empty() {
        return Err(WebError::BadRequest {
            code: "empty_query",
            message: "SQL query must not be empty".to_string(),
        });
    }

    let limit = body.limit.unwrap_or(DEFAULT_SQL_LIMIT);
    if limit == 0 || limit > MAX_SQL_LIMIT {
        return Err(WebError::BadRequest {
            code: "invalid_limit",
            message: format!("limit must be between 1 and {MAX_SQL_LIMIT}"),
        });
    }

    let requested_harness = match body.harness.as_deref().filter(|s| !s.is_empty()) {
        None => None,
        Some(value) => Some(Harness::parse(value).ok_or_else(|| WebError::BadRequest {
            code: "invalid_harness",
            message: format!("unknown harness '{value}' ({})", Harness::label_list()),
        })?),
    };
    let harness = resolve_target_harness(state, requested_harness)?;
    let (db_path, store) = open_store_for_harness(state, harness)?;
    let Some(mut store) = store else {
        return Err(WebError::ResourceNotFound {
            code: "store_not_found",
            message: format!("no analyzed store found for harness '{}'", harness.label()),
        });
    };

    let started = Instant::now();
    match store.query_json_readonly_bounded(trimmed, limit, timeout) {
        Ok((columns, rows, truncated)) => {
            let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let row_count = rows.len();
            RawResponse::json(&SqlResponse {
                harness: harness.label(),
                columns,
                rows,
                row_count,
                truncated,
                limit,
                elapsed_ms,
            })
        }
        Err(SqlQueryError::Timeout) => Err(WebError::RequestTimeout {
            code: "query_timeout",
            message: format!("SQL query exceeded {}s timeout", timeout.as_secs()),
        }),
        Err(SqlQueryError::ReadOnlyViolation(msg) | SqlQueryError::InvalidOrFailed(msg)) => {
            Err(WebError::BadRequest {
                code: "sql_error",
                message: sanitize_sql_error(&msg, Some(&db_path)),
            })
        }
    }
}

/// Trigger a background `analyze` for the selected harness (Slice 3 Task 1).
///
/// Claims the per-harness in-flight guard, spawns a worker thread running the
/// [`AnalyzeHook`], and answers `202 Accepted` immediately so tab reads never
/// block. Progress and completion stream on `GET /api/jobs/:id/events`.
pub(crate) fn handle_analyze(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    if state.frozen {
        return Err(WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; analyze is disabled".to_string(),
        });
    }

    #[derive(serde::Deserialize)]
    struct AnalyzeRequest {
        harness: Option<String>,
    }
    let requested: AnalyzeRequest = if req.body.is_empty() {
        AnalyzeRequest { harness: None }
    } else {
        serde_json::from_slice(req.body).map_err(|_| WebError::BadRequest {
            code: "invalid_json",
            message: "expected JSON body like {\"harness\": \"claude\"}".to_string(),
        })?
    };
    let requested_harness = match requested.harness.as_deref().filter(|s| !s.is_empty()) {
        None => None,
        Some(value) => Some(Harness::parse(value).ok_or_else(|| WebError::BadRequest {
            code: "invalid_harness",
            message: format!("unknown harness '{value}' ({})", Harness::label_list()),
        })?),
    };
    let harness = resolve_target_harness(state, requested_harness)?;

    // Snapshot everything the worker needs while still on the request thread:
    // the store path resolves purely, and the projects dir is read through a
    // short-lived ReadOnly open that is dropped before the worker starts — the
    // shared state never holds an open Store.
    let env = state.session_env();
    let config_db = crate::web::config_db_for_harness(
        harness,
        state.default_harness,
        state.config_db.as_deref(),
    );
    let db_path = crate::session::Session::resolve_frozen_path(
        &harness,
        state.explicit_db.clone(),
        config_db,
        &env,
    )
    .map_err(WebError::Internal)?;
    // A configured `db` pins the store layout: a switched harness without its
    // own store is a not-found, never a ReadWrite materialization of a
    // surprising path (the plan route refuses the same way). The default
    // harness keeps bootstrapping its configured store here.
    if state.explicit_db.is_none()
        && state.config_db.is_some()
        && harness != state.default_harness
        && !db_path.exists()
    {
        return Err(WebError::ResourceNotFound {
            code: "store_not_found",
            message: format!("no analyzed store found for harness '{}'", harness.label()),
        });
    }
    let projects = read_projects_dir_best_effort(&db_path);

    let job_id = new_job_id();
    if !state.jobs.try_start(&job_id, harness, JobKind::Analyze) {
        return Err(WebError::JobRunning {
            message: format!("analyze is already running for '{}'", harness.label()),
            running: state.jobs.running_job(harness),
        });
    }

    let jobs = Arc::clone(&state.jobs);
    let analyze = Arc::clone(&state.analyze);
    let home = state
        .home
        .clone()
        .or_else(|| home_dir().map(str::to_string));
    let worker_job_id = job_id.clone();
    if let Err(err) = std::thread::Builder::new()
        .name(format!("saniwalens-web-analyze-{job_id}"))
        .spawn(move || {
            // The terminal guarantee: even a worker panic ends at the safe
            // error terminal with the in-flight guard released, so the next
            // run can start and no subscriber waits forever.
            jobs.run_terminal_guarded(&worker_job_id, harness, JobKind::Analyze, || {
                jobs.push_event(&worker_job_id, JobEvent::started(&worker_job_id, harness));
                let pump = crate::web::progress::ProgressPump::for_job(
                    Arc::clone(&jobs),
                    worker_job_id.clone(),
                    harness,
                );
                let outcome = analyze(&harness, projects, &db_path, &pump);
                // The heartbeat stops before the terminal is recorded, so no
                // progress frame can trail the end of the stream.
                drop(pump);
                match outcome {
                    Ok(stats) => jobs.finish(
                        &worker_job_id,
                        harness,
                        JobEvent::done(&worker_job_id, harness, stats),
                    ),
                    Err(err) => {
                        eprintln!("saniwalens web: analyze job {worker_job_id} failed: {err:#}");
                        let failure = crate::web::failure::Failure::from_error(
                            &err,
                            Some(&db_path),
                            home.as_deref(),
                        );
                        jobs.finish(
                            &worker_job_id,
                            harness,
                            JobEvent::error(&worker_job_id, harness, failure),
                        );
                    }
                }
            });
        })
    {
        state.jobs.cancel(&job_id, harness);
        return Err(WebError::Internal(anyhow::anyhow!(
            "spawn analyze worker: {err}"
        )));
    }

    #[derive(serde::Serialize)]
    struct AnalyzeAccepted {
        job_id: String,
    }
    let body = serde_json::to_vec(&AnalyzeAccepted { job_id })
        .map_err(|err| WebError::Internal(anyhow::anyhow!("serialize analyze response: {err}")))?;
    Ok(RawResponse::new(202, "application/json", body))
}

/// One configured profile as exposed by `GET /api/config`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ConfigProfile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db: Option<String>,
}

/// Typed response returned by `GET /api/config` and `POST /api/config`:
/// the file's own values plus the resolved effective defaults.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ConfigResponse {
    pub exists: bool,
    pub path: Option<String>,
    pub default_harness: Option<String>,
    pub language: Option<String>,
    pub profiles: BTreeMap<String, ConfigProfile>,
    pub resolved_default_harness: &'static str,
    pub resolved_language: &'static str,
    pub language_source: &'static str,
}

/// Where this server's `config.toml` lives, if anywhere: under
/// `$XDG_CONFIG_HOME/saniwalens/`, else `~/.config/saniwalens/`.
fn config_path_for(state: &WebState) -> Option<PathBuf> {
    let env = state.session_env();
    crate::session_env::config_file_path(env.config_home, env.home)
}

/// Read the live `config.toml` and resolve the effective defaults through
/// the same precedence the CLI uses (flags aside: file, then builtins).
/// One loader (`config_file::load`) serves both this and `/api/meta`'s
/// best-effort profile read, so the two surfaces share one parse policy.
fn read_config_response(state: &WebState) -> Result<ConfigResponse, WebError> {
    let env = state.session_env();
    let path = config_path_for(state);
    let file = match &path {
        Some(path) => crate::adapter::config_file::load(path).map_err(WebError::Internal)?,
        None => None,
    };
    // Same resolver the CLI uses, without flag overrides or the process
    // locale (deterministic for tests; the startup vote — `--language`,
    // locale — stays in `GET /api/meta`, so `resolved_*` here answers what
    // the file alone resolves to).
    let resolved = crate::session_env::resolve_cli_with_language(None, None, None, None, &env)
        .map_err(WebError::Internal)?;
    let exists = file.is_some();
    let profiles = file
        .as_ref()
        .map(|file| {
            file.profiles
                .iter()
                .map(|(name, profile)| {
                    (
                        name.clone(),
                        ConfigProfile {
                            harness: profile.harness.clone(),
                            db: profile.db.as_ref().map(|db| db.display().to_string()),
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(ConfigResponse {
        exists,
        path: path.as_ref().map(|path| path.display().to_string()),
        default_harness: file.as_ref().and_then(|file| file.default_harness.clone()),
        language: file.as_ref().and_then(|file| file.language.clone()),
        profiles,
        resolved_default_harness: resolved.harness.label(),
        resolved_language: resolved.language.label(),
        language_source: resolved.language_source.label(),
    })
}

/// Return the current `config.toml` content (`GET /api/config`, Slice 3
/// Task 2). Read-only: allowed under `--frozen`.
pub(crate) fn handle_config_get(
    state: &WebState,
    _req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    RawResponse::json(&read_config_response(state)?)
}

/// Validate and persist `config.toml` edits (`POST /api/config`, Slice 3
/// Task 2). Every value is validated before anything is written; the write
/// itself is a byte-preserving line upsert, so existing comments and
/// unknown keys survive the round trip.
pub(crate) fn handle_config_post(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    if state.frozen {
        return Err(WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; config editing is disabled".to_string(),
        });
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ConfigUpdateRequest {
        #[serde(default)]
        default_harness: Option<String>,
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        profiles: Option<BTreeMap<String, String>>,
    }

    let body: ConfigUpdateRequest =
        serde_json::from_slice(req.body).map_err(|_| WebError::BadRequest {
            code: "invalid_json",
            message: "expected JSON body like {\"default_harness\": \"claude\"}".to_string(),
        })?;

    if let Some(harness) = &body.default_harness {
        Harness::parse(harness).ok_or_else(|| WebError::BadRequest {
            code: "invalid_harness",
            message: format!("unknown harness '{harness}' ({})", Harness::label_list()),
        })?;
    }
    if let Some(language) = &body.language {
        AdvisorLanguage::parse(language).ok_or_else(|| WebError::BadRequest {
            code: "invalid_language",
            message: format!(
                "unknown language '{language}' ({})",
                AdvisorLanguage::label_list()
            ),
        })?;
    }
    if let Some(profiles) = &body.profiles {
        for (name, harness) in profiles {
            if !profile_name_is_valid(name) {
                return Err(WebError::BadRequest {
                    code: "invalid_profile",
                    message: format!(
                        "invalid profile name '{name}': use ASCII alphanumerics, '-' or '_' only"
                    ),
                });
            }
            Harness::parse(harness).ok_or_else(|| WebError::BadRequest {
                code: "invalid_harness",
                message: format!(
                    "unknown harness '{harness}' for profile '{name}' ({})",
                    Harness::label_list()
                ),
            })?;
        }
    }

    let path = config_path_for(state).ok_or_else(|| WebError::Conflict {
        code: "config_unavailable",
        message: "no config file location (no XDG_CONFIG_HOME or HOME)".to_string(),
    })?;
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(WebError::Internal(anyhow::anyhow!(
                "read {}: {e}",
                path.display()
            )));
        }
    };
    // Sequentially upsert each supplied field onto the bytes just read, so
    // comments and unknown keys never pass through a serializer.
    let mut rendered = existing.clone();
    if let Some(harness) = &body.default_harness {
        rendered = Some(render_default_harness(rendered.as_deref(), harness));
    }
    if let Some(language) = &body.language {
        rendered = Some(render_language(rendered.as_deref(), language));
    }
    if let Some(profiles) = &body.profiles {
        for (name, harness) in profiles {
            rendered = Some(render_profile(rendered.as_deref(), name, harness));
        }
    }
    let touched =
        body.default_harness.is_some() || body.language.is_some() || body.profiles.is_some();
    if touched {
        let text = rendered.unwrap_or_default();
        crate::adapter::config_file::write_config_file_atomically(&path, &text)
            .map_err(WebError::Internal)?;
    }
    RawResponse::json(&read_config_response(state)?)
}

/// One listed cleanup generation: a plan file or one backup generation dir.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CleanupEntry {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub size_display: String,
    pub modified: String,
}

/// One cleanup area (`plans` / `backups`) with its generations newest-first.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CleanupArea {
    pub area: &'static str,
    pub entries: Vec<CleanupEntry>,
    pub total_bytes: u64,
    pub total_display: String,
    pub count: usize,
}

/// Typed response returned by `GET /api/cleanup`: the `plans` / `backups`
/// generations listed through the shared `cli::cleanup` seam.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CleanupListResponse {
    pub areas: Vec<CleanupArea>,
    pub total_bytes: u64,
    pub total_display: String,
    pub total_count: usize,
}

/// The `plans` / `backups` dirs under the state home, resolved exactly like
/// the `cleanup` CLI command (`src/cli/cleanup.rs`).
fn cleanup_areas(state: &WebState) -> Result<Vec<(&'static str, PathBuf)>, WebError> {
    let env = state.session_env();
    let home = env.home.map(std::path::Path::new);
    let plans = crate::cli::handoff::plans_dir(env.state_home, home).map_err(WebError::Internal)?;
    let backups =
        crate::cli::handoff::backups_dir(env.state_home, home).map_err(WebError::Internal)?;
    Ok(vec![("plans", plans), ("backups", backups)])
}

/// List one area newest-first through [`collect_entries`]: the same entries
/// the CLI lists, minus its table rendering.
fn list_cleanup_area(area: &'static str, dir: &Path) -> CleanupArea {
    let mut listed = collect_entries(dir).entries;
    // Newest-first for display, mirroring the CLI listing: a newer mtime
    // wins, and an mtime tie breaks on the path for a deterministic order.
    listed.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    let total_bytes: u64 = listed.iter().map(|entry| entry.bytes).sum();
    let entries = listed
        .into_iter()
        .map(|entry| CleanupEntry {
            name: entry
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| entry.path.display().to_string()),
            path: entry.path.display().to_string(),
            size_bytes: entry.bytes,
            size_display: format_bytes(entry.bytes),
            modified: crate::time::format_system_time_utc_rfc3339(entry.modified),
        })
        .collect::<Vec<_>>();
    let count = entries.len();
    let total_display = format_bytes(total_bytes);
    CleanupArea {
        area,
        entries,
        total_bytes,
        total_display,
        count,
    }
}

/// Return the saved plans and backups generations (`GET /api/cleanup`,
/// Slice 3 Task 3). Read-only: allowed under `--frozen`.
pub(crate) fn handle_cleanup_get(state: &WebState) -> Result<RawResponse, WebError> {
    let areas = cleanup_areas(state)?
        .into_iter()
        .map(|(area, dir)| list_cleanup_area(area, &dir))
        .collect::<Vec<_>>();
    let total_bytes: u64 = areas.iter().map(|area| area.total_bytes).sum();
    let total_count: usize = areas.iter().map(|area| area.count).sum();
    let total_display = format_bytes(total_bytes);
    RawResponse::json(&CleanupListResponse {
        areas,
        total_bytes,
        total_display,
        total_count,
    })
}

/// Validate and apply a `cleanup` sweep (`POST /api/cleanup`, Slice 3
/// Task 3). `dry_run: true` previews through [`select_victims`] without
/// deleting; `dry_run: false` deletes through [`sweep_area`], which
/// re-checks every victim with `is_within` right before the delete.
pub(crate) fn handle_cleanup_post(
    state: &WebState,
    req: &RawRequest<'_>,
) -> Result<RawResponse, WebError> {
    if state.frozen {
        return Err(WebError::Conflict {
            code: "frozen_mode",
            message: "server is running with --frozen; cleanup is disabled".to_string(),
        });
    }

    let body: serde_json::Value =
        serde_json::from_slice(req.body).map_err(|_| WebError::BadRequest {
            code: "invalid_json",
            message: "expected JSON body like {\"keep\": 2, \"dry_run\": true}".to_string(),
        })?;
    let keep = body
        .get("keep")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| WebError::BadRequest {
            code: "invalid_keep",
            message: "expected 'keep' to be a non-negative integer".to_string(),
        })?;
    let dry_run = body
        .get("dry_run")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| WebError::BadRequest {
            code: "invalid_dry_run",
            message: "expected 'dry_run' to be a boolean".to_string(),
        })?;
    let keep_usize: usize = keep.try_into().map_err(|_| WebError::BadRequest {
        code: "invalid_keep",
        message: "expected 'keep' to fit the platform word size".to_string(),
    })?;

    #[derive(serde::Serialize)]
    struct VictimView {
        area: &'static str,
        path: String,
        size_bytes: u64,
    }
    #[derive(serde::Serialize)]
    struct AreaReport {
        area: &'static str,
        kept: usize,
        removed: Vec<VictimView>,
        removed_bytes: u64,
        skipped: Vec<String>,
    }
    #[derive(serde::Serialize)]
    struct CleanupPostResponse {
        keep: u64,
        dry_run: bool,
        victim_count: usize,
        freed_bytes: u64,
        freed_display: String,
        areas: Vec<AreaReport>,
    }

    let mut reports = Vec::new();
    for (area, dir) in cleanup_areas(state)? {
        let collected = collect_entries(&dir).entries;
        if dry_run {
            // Preview only: the same victim choice the sweep would make, with
            // the same boundary scoping, but nothing is deleted.
            let (kept, victims) = select_victims(collected, keep_usize);
            let mut removed = Vec::new();
            let mut skipped = Vec::new();
            for victim in victims {
                if crate::cli::cleanup::is_within(&dir, &victim.path) {
                    removed.push(VictimView {
                        area,
                        path: victim.path.display().to_string(),
                        size_bytes: victim.bytes,
                    });
                } else {
                    skipped.push(victim.path.display().to_string());
                }
            }
            let removed_bytes: u64 = removed.iter().map(|entry| entry.size_bytes).sum();
            reports.push(AreaReport {
                area,
                kept: kept.len(),
                removed,
                removed_bytes,
                skipped,
            });
        } else {
            let report = sweep_area(&dir, collected, keep_usize).map_err(WebError::Internal)?;
            let removed = report
                .removed
                .iter()
                .map(|entry| VictimView {
                    area,
                    path: entry.path.display().to_string(),
                    size_bytes: entry.bytes,
                })
                .collect::<Vec<_>>();
            let removed_bytes: u64 = removed.iter().map(|entry| entry.size_bytes).sum();
            reports.push(AreaReport {
                area,
                kept: report.kept,
                removed,
                removed_bytes,
                skipped: report
                    .skipped
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect(),
            });
        }
    }
    let victim_count: usize = reports.iter().map(|report| report.removed.len()).sum();
    let freed_bytes: u64 = reports.iter().map(|report| report.removed_bytes).sum();
    let freed_display = format_bytes(freed_bytes);
    RawResponse::json(&CleanupPostResponse {
        keep,
        dry_run,
        victim_count,
        freed_bytes,
        freed_display,
        areas: reports,
    })
}

/// Best-effort `projects_dir` for the worker: the store's own meta when a
/// store file already exists, else `None` so the harness falls back to its
/// default input root. Never creates, migrates, or holds the store.
fn read_projects_dir_best_effort(db_path: &PathBuf) -> Option<PathBuf> {
    if !db_path.exists() {
        return None;
    }
    let store = crate::store::Store::open(db_path, crate::store::OpenMode::ReadOnly).ok()?;
    store.meta("projects_dir").ok()?.map(PathBuf::from)
}

/// Scrub local filesystem paths out of a SQLite error message before it
/// reaches the browser. Three layers, strongest first: the resolved store
/// path itself replaced verbatim wherever it appears (deterministic against
/// any wording), whole tokens that are paths (leading `/`, Windows drives,
/// any backslash), and an absolute path hiding inside a token after
/// punctuation (`err:/abs/path:tail`), cut from its separator to the token
/// end. Prose separators (`and/or`, `a/b`) survive: the path must start
/// after a non-alphanumeric character.
fn sanitize_sql_error(raw: &str, store_path: Option<&Path>) -> String {
    sanitize_sql_error_with_home(raw, store_path, home_dir())
}

/// The pure core of [`sanitize_sql_error`] with the home directory injected,
/// so tests pin the home layer without depending on the process environment.
/// The rule itself is shared with every failure report the page receives
/// (`crate::web::failure::redact_paths`).
fn sanitize_sql_error_with_home(
    raw: &str,
    store_path: Option<&Path>,
    home: Option<&str>,
) -> String {
    crate::web::failure::redact_paths(raw, store_path, home)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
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
    use crate::web::api::{broken_config_record, sanitize_sql_error, sanitize_sql_error_with_home};
    use crate::web::{
        CSP_HEADER_VALUE, EXCHANGE_TTL, ExchangeStore, MAX_BODY_BYTES, Method, RawRequest,
        RawResponse, SessionToken, WebState, config_db_for_harness, handle_request_at,
        handle_request_at_epoch,
    };

    const PORT: u16 = 4567;

    fn test_state(
        state_home: Option<&Path>,
        config_home: Option<&Path>,
        explicit_db: Option<PathBuf>,
    ) -> WebState {
        test_state_with_analyze(
            state_home,
            config_home,
            explicit_db,
            crate::web::default_analyze_hook(),
        )
    }

    fn test_state_with_analyze(
        state_home: Option<&Path>,
        config_home: Option<&Path>,
        explicit_db: Option<PathBuf>,
        analyze: crate::web::AnalyzeHook,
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
            jobs: Arc::new(crate::web::JobManager::new()),
            analyze,
            shutdown: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            plan_threads: Arc::new(std::sync::Mutex::new(Vec::new())),
            dev_assets_dir: None,
            now: Instant::now,
            timeouts: Default::default(),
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

    /// A parse error quotes the offending source line, and a relative path
    /// on it (`db = "clients/acme.db"`) is not path-shaped enough to mask:
    /// the page gets the error's headline only, never the source snippet.
    #[test]
    fn meta_config_error_cause_never_echoes_the_config_source() {
        let dir = ScratchDir::new("saniwalens-web", "meta-config-snippet");
        let state_home = dir.join("state");
        let config_home = dir.join("config");
        let config_dir = config_home.join("saniwalens");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            "db = \"clients/acme.db\" trailing\n",
        )
        .unwrap();
        let state = test_state(Some(&state_home), Some(&config_home), None);
        let token = state.token.to_hex();

        let meta = handle_request_at(
            &state,
            &get_req("/api/meta", "", Some(&token)),
            Instant::now(),
        );
        let json: serde_json::Value = serde_json::from_slice(&meta.body).unwrap();
        let cause = json["config_error"]["cause"]
            .as_str()
            .expect("config_error");
        assert!(!cause.contains("acme"), "{cause}");
        assert!(!cause.contains('\n'), "{cause}");
        assert!(cause.contains("line 1"), "the headline survives: {cause}");
    }

    /// PBI 2026-11-30-23: `/api/meta` and `/api/config` read the same
    /// `config.toml` through one loader and one documented policy:
    /// - meta is best-effort (the page must load without a config file) but
    ///   never silent — a broken file degrades to empty profiles and is
    ///   recorded, while config GET is strict (500) because the editing
    ///   surface must not pretend a broken file exists;
    /// - on success both endpoints report the same profile set;
    /// - language: meta carries the startup vote (`--language`), while
    ///   config's `resolved_*` answers what the file alone resolves to —
    ///   a documented division, not an accident.
    #[test]
    fn meta_and_config_read_config_toml_with_one_documented_policy() {
        let dir = ScratchDir::new("saniwalens-web", "meta-config-policy");
        let state_home = dir.join("state");
        let config_home = dir.join("config");
        let config_dir = config_home.join("saniwalens");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        std::fs::create_dir_all(&config_dir).unwrap();
        let config_path = config_dir.join("config.toml");
        std::fs::write(
            &config_path,
            "language = \"en\"\n[profiles.work]\nharness = \"claude\"\n[profiles.personal]\nharness = \"opencode\"\n",
        )
        .unwrap();
        let claude_db = state_home.join("saniwalens").join("saniwalens.db");
        seed_synthetic_store(&claude_db);

        let mut state = test_state(Some(&state_home), Some(&config_home), None);
        // The server was started with `--language ja`: the flag vote lives in
        // meta; the file's own default stays what config resolves.
        state.initial_language = AdvisorLanguage::Ja;
        state.language_source = LanguageSource::Flag;
        let token = state.token.to_hex();
        let t0 = Instant::now();

        // -- Success: one profile set reported by both endpoints. -----------
        let meta = handle_request_at(&state, &get_req("/api/meta", "", Some(&token)), t0);
        assert_eq!(meta.status, 200);
        let meta_json: serde_json::Value = serde_json::from_slice(&meta.body).unwrap();
        assert_eq!(
            meta_json["profiles"],
            serde_json::json!(["personal", "work"])
        );
        // The startup vote stays in meta...
        assert_eq!(meta_json["language"], "ja");
        assert_eq!(meta_json["language_source"], "flag");

        let config = handle_request_at(&state, &get_req("/api/config", "", Some(&token)), t0);
        assert_eq!(config.status, 200);
        let config_json: serde_json::Value = serde_json::from_slice(&config.body).unwrap();
        let config_profiles: Vec<String> = config_json["profiles"]
            .as_object()
            .expect("config profiles object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            serde_json::json!(config_profiles),
            meta_json["profiles"],
            "both endpoints must report the same profile set"
        );
        // ...while config resolves the file alone.
        assert_eq!(config_json["language"], "en");
        assert_eq!(config_json["resolved_language"], "en");

        // -- Broken file: meta degrades (with a record); config is strict. --
        std::fs::write(&config_path, "not [ valid toml").unwrap();
        let meta_broken = handle_request_at(&state, &get_req("/api/meta", "", Some(&token)), t0);
        assert_eq!(
            meta_broken.status, 200,
            "the dashboard page must load even with a broken config.toml"
        );
        let meta_broken_json: serde_json::Value =
            serde_json::from_slice(&meta_broken.body).unwrap();
        assert_eq!(meta_broken_json["profiles"], serde_json::json!([]));
        // The degrade reaches the page too, not only the server's stderr.
        assert_eq!(
            meta_broken_json["config_error"]["category"],
            "config_invalid"
        );
        assert_eq!(meta_broken_json["config_error"]["action"], "fix_config");
        let cause = meta_broken_json["config_error"]["cause"].as_str().unwrap();
        assert!(
            !cause.contains(&dir.display().to_string()),
            "the config path is redacted: {cause}"
        );
        assert!(meta_json.get("config_error").is_none());

        let config_broken =
            handle_request_at(&state, &get_req("/api/config", "", Some(&token)), t0);
        assert_eq!(
            config_broken.status, 500,
            "the editing surface must not pretend a broken file exists"
        );
        let err_json: serde_json::Value = serde_json::from_slice(&config_broken.body).unwrap();
        assert_eq!(err_json["error"]["code"], "internal_error");
        assert_eq!(err_json["error"]["failure"]["category"], "internal");
        assert_eq!(err_json["error"]["failure"]["action"], "retry");
        assert_eq!(
            err_json["error"]["failure"]["cause"],
            "internal server error"
        );

        let record = broken_config_record(&config_path, &anyhow::anyhow!("parse failed"));
        assert!(
            record.contains("config.toml") && record.contains("ignoring"),
            "the record names the file and the degradation: {record}"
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

    fn post_sql_req<'a>(
        body: &'a [u8],
        origin: Option<&'a str>,
        token: Option<&'a str>,
    ) -> RawRequest<'a> {
        RawRequest {
            method: Method::Post,
            path: "/api/sql",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin,
            token,
            body,
            body_too_large: false,
        }
    }

    fn seed_slice2_store(dir: &Path, db_path: &Path) {
        use crate::cli::views::prompts::build_prompts_payload;
        let _ = build_prompts_payload;
        let transcript_path = dir.join("s1.jsonl");
        let lines: Vec<String> = (0..3)
            .map(|i| {
                format!(
                    "{{\"type\":\"user\",\"timestamp\":\"2026-10-03T01:00:0{i}.000Z\",\"message\":{{\"content\":\"fix typo in file{i}.rs\"}}}}"
                )
            })
            .collect();
        std::fs::write(&transcript_path, lines.join("\n")).unwrap();

        let mut store = Store::open(db_path, OpenMode::ReadWrite).unwrap();
        // Current window: 2026-10-01..2026-10-07 JST (1_790_780_400 ..= 1_791_385_199)
        // Previous window: 2026-09-24..2026-09-30 JST (1_790_175_600 ..= 1_790_780_399)
        let cur_ms = 1_790_900_000_000_i64;
        let prev_ms = 1_790_300_000_000_i64;

        let s_cur = SessionMeta {
            id: "s-cur".to_string(),
            project: "my-app".to_string(),
            slug: "my-app".to_string(),
            root: String::new(),
            source_path: transcript_path.display().to_string(),
            sub_tokens: 300,
            sub_agent_count: 1,
            start: Some(SessionStart {
                timestamp_ms: cur_ms,
                ctx: 3_000,
            }),
        };
        let s_cur_spans = [
            Span {
                skill: "used-skill".to_string(),
                source: Source::Slash,
                started_epoch_ms: cur_ms + 5_000,
                duration_sec: 4.5,
                out_tokens: 250,
                ctx_growth: 20,
                ctx_start: 100,
                ctx_peak: 120,
                model: Some("opus".to_string()),
                is_trailing: false,
                spawns: vec![],
                sub_tokens: 0,
                sub_agent_count: 0,
                sub_tokens_estimated: false,
            },
            Span {
                skill: "review-skill".to_string(),
                source: Source::Tool,
                started_epoch_ms: cur_ms + 15_000,
                duration_sec: 2.0,
                out_tokens: 100,
                ctx_growth: 10,
                ctx_start: 120,
                ctx_peak: 130,
                model: None,
                is_trailing: false,
                spawns: vec![],
                sub_tokens: 0,
                sub_agent_count: 0,
                sub_tokens_estimated: false,
            },
        ];
        let s_cur_usage = [UsageEvent {
            surface_kind: "skill".to_string(),
            surface_id: "used-skill".to_string(),
            started_epoch_ms: cur_ms + 5_000,
            tool_use_id: None,
        }];
        let mut work_events = Vec::new();
        for i in 0..4 {
            work_events.push((
                cur_ms + 20_000 + i * 30_000,
                "file_edit",
                "main.rs",
                Some("/repo/src/main.rs"),
            ));
        }
        store
            .ingest(
                IngestBatch::new(&s_cur, &s_cur_spans, &s_cur_usage)
                    .prompts(&[
                        (0, cur_ms + 1_000, "instruct"),
                        (1, cur_ms + 2_000, "instruct"),
                        (2, cur_ms + 3_000, "steer"),
                    ])
                    .tool_errors(&[(cur_ms + 10_000, "timeout", "timed out", "Bash", "sleep 5")])
                    .work_events(&work_events)
                    .subagent_runs(&[SubagentRun {
                        agent: Some("Explore".to_string()),
                        agent_id: "Explore-1".to_string(),
                        run_path: "/tmp/sub.jsonl".to_string(),
                        tool_use_id: None,
                        parent_agent_id: None,
                        spawn_depth: 1,
                        model: Some("sonnet".to_string()),
                        prompt_id: None,
                        out_tokens: 300,
                        started_epoch_ms: cur_ms + 6_000,
                        root_tool_use_id: None,
                    }]),
            )
            .unwrap();

        // Second session in same current window with longer duration and higher friction, fewer tokens.
        let missing_transcript = dir.join("rotated.jsonl");
        let s_cur2 = SessionMeta {
            id: "s-cur-2".to_string(),
            project: "other-app".to_string(),
            slug: "other-app".to_string(),
            root: String::new(),
            source_path: missing_transcript.display().to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: cur_ms + 100_000,
                ctx: 2_000,
            }),
        };
        store
            .ingest(
                IngestBatch::new(&s_cur2, &[], &[])
                    .prompts(&[(0, cur_ms + 101_000, "correct")])
                    .tool_errors(&[
                        (cur_ms + 102_000, "timeout", "timed out", "Bash", "cmd1"),
                        (
                            cur_ms + 500_000,
                            "path-not-found",
                            "missing",
                            "Read",
                            "a.rs",
                        ),
                    ]),
            )
            .unwrap();

        // Previous window session for trend comparison.
        let s_prev = SessionMeta {
            id: "s-prev".to_string(),
            project: "my-app".to_string(),
            slug: "my-app".to_string(),
            root: String::new(),
            source_path: "/tmp/prev.jsonl".to_string(),
            sub_tokens: 0,
            sub_agent_count: 0,
            start: Some(SessionStart {
                timestamp_ms: prev_ms,
                ctx: 2_500,
            }),
        };
        let prev_span = Span {
            skill: "used-skill".to_string(),
            source: Source::Slash,
            started_epoch_ms: prev_ms + 5_000,
            duration_sec: 1.5,
            out_tokens: 90,
            ctx_growth: 5,
            ctx_start: 10,
            ctx_peak: 15,
            model: Some("opus".to_string()),
            is_trailing: false,
            spawns: vec![],
            sub_tokens: 0,
            sub_agent_count: 0,
            sub_tokens_estimated: false,
        };
        let prev_usage = UsageEvent {
            surface_kind: "skill".to_string(),
            surface_id: "used-skill".to_string(),
            started_epoch_ms: prev_ms + 5_000,
            tool_use_id: None,
        };
        store
            .ingest(IngestBatch::new(&s_prev, &[prev_span], &[prev_usage]))
            .unwrap();

        store
            .set_meta("analyzed_at", "2026-10-08T00:00:00+00:00")
            .unwrap();
        store.set_meta("harness", "claude").unwrap();
    }

    #[test]
    fn meta_exposes_per_harness_capabilities_and_prompts_honest_gap() {
        let dir = ScratchDir::new("saniwalens-web", "caps");
        let state_home = dir.join("state");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();

        let claude_db = state_home.join("saniwalens/saniwalens.db");
        seed_synthetic_store(&claude_db);

        let oc_db = state_home.join("saniwalens/saniwalens-opencode.db");
        {
            let mut oc_store = Store::open(&oc_db, OpenMode::ReadWrite).unwrap();
            oc_store.set_meta("harness", "opencode").unwrap();
            oc_store
                .ingest(IngestBatch::new(
                    &SessionMeta {
                        id: "oc-1".to_string(),
                        project: "oc-proj".to_string(),
                        slug: "oc-proj".to_string(),
                        root: String::new(),
                        source_path: "opencode:oc-1".to_string(),
                        sub_tokens: 0,
                        sub_agent_count: 0,
                        start: Some(SessionStart {
                            timestamp_ms: 1_790_900_000_000,
                            ctx: 1_000,
                        }),
                    },
                    &[],
                    &[],
                ))
                .unwrap();
        }

        let state = test_state(Some(&state_home), None, None);
        let token = state.token.to_hex();
        let t0 = Instant::now();

        let claude_meta: serde_json::Value = serde_json::from_slice(
            &handle_request_at(
                &state,
                &get_req("/api/meta", "harness=claude", Some(&token)),
                t0,
            )
            .body,
        )
        .unwrap();
        assert_eq!(claude_meta["capabilities"]["supports_prompts"], true);
        assert_eq!(claude_meta["capabilities"]["supports_subagent_split"], true);
        assert_eq!(
            claude_meta["capabilities"]["gap_notes"],
            serde_json::json!([])
        );

        let oc_meta: serde_json::Value = serde_json::from_slice(
            &handle_request_at(
                &state,
                &get_req("/api/meta", "harness=opencode", Some(&token)),
                t0,
            )
            .body,
        )
        .unwrap();
        assert_eq!(oc_meta["capabilities"]["supports_prompts"], false);
        assert_eq!(oc_meta["capabilities"]["supports_subagent_split"], true);

        let kilo_meta: serde_json::Value = serde_json::from_slice(
            &handle_request_at(
                &state,
                &get_req("/api/meta", "harness=kilocode", Some(&token)),
                t0,
            )
            .body,
        )
        .unwrap();
        assert_eq!(kilo_meta["capabilities"]["supports_prompts"], false);
        assert_eq!(kilo_meta["capabilities"]["supports_subagent_split"], false);

        // Analyzed opencode store reports prompts unsupported honestly rather than pretending 0 prompts.
        let oc_prompts = handle_request_at(
            &state,
            &get_req("/api/views/prompts", "harness=opencode", Some(&token)),
            t0,
        );
        assert_eq!(oc_prompts.status, 200);
        let oc_p: serde_json::Value = serde_json::from_slice(&oc_prompts.body).unwrap();
        assert_eq!(oc_p["store_exists"], true);
        assert_eq!(oc_p["supported"], false);
        assert_eq!(oc_p["unsupported_reason"], "prompts_not_ingested");
        assert_eq!(oc_p["session_count"], 1);

        let kilo_prompts = handle_request_at(
            &state,
            &get_req("/api/views/prompts", "harness=kilocode", Some(&token)),
            t0,
        );
        assert_eq!(kilo_prompts.status, 200);
        let kilo_p: serde_json::Value = serde_json::from_slice(&kilo_prompts.body).unwrap();
        assert_eq!(kilo_p["store_exists"], false);
        assert_eq!(kilo_p["supported"], false);
        assert_eq!(kilo_p["unsupported_reason"], "prompts_not_ingested");
    }

    #[test]
    fn all_seven_slice_2_view_endpoints_match_cli_payloads_and_validate_params() {
        use crate::cli::views::{
            failures::build_failures_payload,
            models::build_models_payload,
            prompts::build_prompts_payload,
            sessions::{SessionSort, build_sessions_payload},
            stuck::build_stuck_payload,
            trend::build_trend_payload,
            usage::{build_usage_by_time_payload, build_usage_payload},
        };
        use crate::core::bucket::{Bucket, JST_OFFSET_SECS};
        use crate::core::period;

        let dir = ScratchDir::new("saniwalens-web", "slice2-views");
        let state_home = dir.join("state");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        let db = state_home.join("saniwalens/saniwalens.db");
        seed_slice2_store(&dir, &db);

        let state = test_state(Some(&state_home), None, None);
        let token = state.token.to_hex();
        let store = Store::open(&db, OpenMode::ReadOnly).unwrap();
        let t0 = Instant::now();
        let now_epoch = 1_791_385_000_i64;

        let window = TimeRange {
            start: Some(1_790_780_400),
            end: Some(1_791_385_199),
        };
        let win_q = "since=2026-10-01&until=2026-10-07";

        // 1. failures
        let fail_resp = handle_request_at_epoch(
            &state,
            &get_req(
                "/api/views/failures",
                &format!("scope=global&{win_q}"),
                Some(&token),
            ),
            t0,
            now_epoch,
        );
        assert_eq!(fail_resp.status, 200);
        let fail_json: serde_json::Value = serde_json::from_slice(&fail_resp.body).unwrap();
        let exp_fail = serde_json::to_value(
            build_failures_payload(&store, &Harness::Claude, &ScopeFilter::Global, window).unwrap(),
        )
        .unwrap();
        assert_eq!(fail_json["empty"], false);
        assert_eq!(fail_json["total"], exp_fail["total"]);
        assert_eq!(fail_json["failures"], exp_fail["failures"]);
        assert_eq!(fail_json["unknown_labels"], exp_fail["unknown_labels"]);
        assert_eq!(fail_json["window"], exp_fail["window"]);

        let fail_scoped_resp = handle_request_at_epoch(
            &state,
            &get_req(
                "/api/views/failures",
                &format!("scope=project%3Amy-app&{win_q}"),
                Some(&token),
            ),
            t0,
            now_epoch,
        );
        assert_eq!(fail_scoped_resp.status, 200);
        let fail_scoped_json: serde_json::Value =
            serde_json::from_slice(&fail_scoped_resp.body).unwrap();
        let exp_fail_scoped = serde_json::to_value(
            build_failures_payload(
                &store,
                &Harness::Claude,
                &ScopeFilter::Project(Some("my-app".to_string())),
                window,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(fail_scoped_json["total"], exp_fail_scoped["total"]);
        assert_eq!(fail_scoped_json["failures"], exp_fail_scoped["failures"]);

        // 2. stuck
        let stuck_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/stuck", win_q, Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(stuck_resp.status, 200);
        let stuck_json: serde_json::Value = serde_json::from_slice(&stuck_resp.body).unwrap();
        let exp_stuck = serde_json::to_value(build_stuck_payload(&store, window).unwrap()).unwrap();
        assert_eq!(stuck_json["empty"], false);
        assert_eq!(stuck_json["episodes"], exp_stuck["episodes"]);
        assert_eq!(stuck_json["window"], exp_stuck["window"]);

        // 3. trend (dated pair + default 7d pair + invalid until-without-since)
        let pair = period::resolve_pair(
            Some("2026-10-01"),
            Some("2026-10-07"),
            None,
            now_epoch,
            JST_OFFSET_SECS,
        )
        .unwrap();
        let trend_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/trend", win_q, Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(trend_resp.status, 200);
        let trend_json: serde_json::Value = serde_json::from_slice(&trend_resp.body).unwrap();
        let exp_trend = serde_json::to_value(build_trend_payload(&store, pair).unwrap()).unwrap();
        assert_eq!(trend_json["empty"], false);
        assert_eq!(trend_json["window"], exp_trend["window"]);
        assert_eq!(trend_json["kinds"], exp_trend["kinds"]);
        assert_eq!(trend_json["skills"], exp_trend["skills"]);
        assert_eq!(trend_json["surfaces"], exp_trend["surfaces"]);
        assert_eq!(trend_json["sessions"], exp_trend["sessions"]);
        assert_eq!(trend_json["subagent_runs"], exp_trend["subagent_runs"]);
        assert_eq!(trend_json["sub_tokens"], exp_trend["sub_tokens"]);

        // Default trend (no query params) resolves 7d rolling pair at now_epoch
        let default_pair =
            period::resolve_pair(None, None, None, now_epoch, JST_OFFSET_SECS).unwrap();
        let default_trend_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/trend", "", Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(default_trend_resp.status, 200);
        let default_trend_json: serde_json::Value =
            serde_json::from_slice(&default_trend_resp.body).unwrap();
        let exp_default_trend =
            serde_json::to_value(build_trend_payload(&store, default_pair).unwrap()).unwrap();
        assert_eq!(default_trend_json["window"], exp_default_trend["window"]);
        assert_eq!(
            default_trend_json["sessions"],
            exp_default_trend["sessions"]
        );

        assert_eq!(
            handle_request_at_epoch(
                &state,
                &get_req("/api/views/trend", "until=2026-10-07", Some(&token)),
                t0,
                now_epoch,
            )
            .status,
            400
        );

        // 4. usage (skills mode + by=day mode + bad by)
        let usage_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/usage", win_q, Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(usage_resp.status, 200);
        let usage_json: serde_json::Value = serde_json::from_slice(&usage_resp.body).unwrap();
        let exp_usage = serde_json::to_value(build_usage_payload(&store, window).unwrap()).unwrap();
        assert_eq!(usage_json["mode"], "skills");
        assert_eq!(usage_json["empty"], false);
        assert_eq!(usage_json["tokens"], exp_usage["tokens"]);
        assert_eq!(usage_json["agent_split"], exp_usage["agent_split"]);
        assert_eq!(usage_json["agents"], exp_usage["agents"]);
        assert_eq!(usage_json["skills"], exp_usage["skills"]);
        assert_eq!(usage_json["window"], exp_usage["window"]);

        let usage_time_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/usage", &format!("by=day&{win_q}"), Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(usage_time_resp.status, 200);
        let usage_time_json: serde_json::Value =
            serde_json::from_slice(&usage_time_resp.body).unwrap();
        let exp_usage_time =
            serde_json::to_value(build_usage_by_time_payload(&store, Bucket::Day, window).unwrap())
                .unwrap();
        assert_eq!(usage_time_json["mode"], "by_time");
        assert_eq!(usage_time_json["bucket"], "day");
        assert_eq!(usage_time_json["empty"], false);
        assert_eq!(usage_time_json["buckets"], exp_usage_time["buckets"]);
        assert_eq!(usage_time_json["window"], exp_usage_time["window"]);

        assert_eq!(
            handle_request_at_epoch(
                &state,
                &get_req("/api/views/usage", "by=fortnight", Some(&token)),
                t0,
                now_epoch,
            )
            .status,
            400
        );

        // 5. models
        let models_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/models", win_q, Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(models_resp.status, 200);
        let models_json: serde_json::Value = serde_json::from_slice(&models_resp.body).unwrap();
        let exp_models =
            serde_json::to_value(build_models_payload(&store, window).unwrap()).unwrap();
        assert_eq!(models_json["empty"], false);
        assert_eq!(models_json["main"], exp_models["main"]);
        assert_eq!(models_json["subagents"], exp_models["subagents"]);
        assert_eq!(models_json["window"], exp_models["window"]);

        // 6. sessions (sort variants + bad sort)
        for (sort_param, sort_enum) in [
            ("tokens", SessionSort::Tokens),
            ("duration", SessionSort::Duration),
            ("friction", SessionSort::Friction),
        ] {
            let sess_resp = handle_request_at_epoch(
                &state,
                &get_req(
                    "/api/views/sessions",
                    &format!("sort={sort_param}&{win_q}"),
                    Some(&token),
                ),
                t0,
                now_epoch,
            );
            assert_eq!(sess_resp.status, 200);
            let sess_json: serde_json::Value = serde_json::from_slice(&sess_resp.body).unwrap();
            let exp_sess =
                serde_json::to_value(build_sessions_payload(&store, sort_enum, window).unwrap())
                    .unwrap();
            assert_eq!(sess_json["sort"], sort_param);
            assert_eq!(sess_json["sessions"], exp_sess["sessions"]);
            assert_eq!(sess_json["window"], exp_sess["window"]);
        }
        assert_eq!(
            handle_request_at_epoch(
                &state,
                &get_req("/api/views/sessions", "sort=bogus", Some(&token)),
                t0,
                now_epoch,
            )
            .status,
            400
        );

        // 7. prompts
        let prompts_resp = handle_request_at_epoch(
            &state,
            &get_req("/api/views/prompts", win_q, Some(&token)),
            t0,
            now_epoch,
        );
        assert_eq!(prompts_resp.status, 200);
        let prompts_json: serde_json::Value = serde_json::from_slice(&prompts_resp.body).unwrap();
        let exp_prompts =
            serde_json::to_value(build_prompts_payload(&store, window).unwrap()).unwrap();
        assert_eq!(prompts_json["supported"], true);
        assert_eq!(prompts_json["empty"], false);
        assert_eq!(prompts_json["total"], exp_prompts["total"]);
        assert_eq!(prompts_json["behaviors"], exp_prompts["behaviors"]);
        assert_eq!(prompts_json["candidates"], exp_prompts["candidates"]);
        assert_eq!(
            prompts_json["pruned_prompts"],
            exp_prompts["pruned_prompts"]
        );
        assert_eq!(prompts_json["window"], exp_prompts["window"]);

        // Missing switchable secondary harness returns 200 store_exists: false, empty: true across all 7 views.
        for path in [
            "/api/views/failures",
            "/api/views/stuck",
            "/api/views/trend",
            "/api/views/usage",
            "/api/views/usage?by=day",
            "/api/views/models",
            "/api/views/sessions",
            "/api/views/prompts",
        ] {
            let (base, q) = path.split_once('?').unwrap_or((path, ""));
            let full_q = if q.is_empty() {
                "harness=opencode".to_string()
            } else {
                format!("harness=opencode&{q}")
            };
            let resp = handle_request_at_epoch(
                &state,
                &get_req(base, &full_q, Some(&token)),
                t0,
                now_epoch,
            );
            assert_eq!(resp.status, 200, "failed on {path}");
            let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(v["harness"], "opencode");
            assert_eq!(v["store_exists"], false);
            assert_eq!(v["empty"], true);
        }
    }

    /// The path scrubbing must survive format changes: quoting, symbol
    /// concatenation, and future SQLite wording all hide the store path.
    /// Table-driven because every shape is a separate leak vector.
    #[test]
    fn sanitize_sql_error_masks_paths_in_every_shape_but_keeps_plain_text() {
        let store = Path::new("/home/u/.local/state/saniwalens/saniwalens.db");
        let cases: &[(&str, &str)] = &[
            // Current wording: the path as its own (colon-suffixed) token.
            (
                "unable to open store /home/u/.local/state/saniwalens/saniwalens.db: code 14",
                "unable to open store [path] code 14",
            ),
            // Quoted form.
            (
                "database \"/home/u/.local/state/saniwalens/saniwalens.db\" is locked",
                "database [path] is locked",
            ),
            // Symbol-concatenated: the path hides after ':' with a tail.
            (
                "open failure:/home/u/.local/state/saniwalens/saniwalens.db:code=14",
                "open failure:[path]",
            ),
            // Wording change: any token with an embedded absolute path is cut
            // from the separator on.
            (
                "at /home/u/.local/state/saniwalens/saniwalens.db whatever future wording",
                "at [path] whatever future wording",
            ),
            // Windows path.
            (
                "cannot lock C:\\Users\\u\\saniwalens.db now",
                "cannot lock [path] now",
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(&sanitize_sql_error(raw, None), expected, "raw: {raw}");
        }

        // Path-less messages pass through untouched; separators that are
        // plain prose survive.
        for plain in [
            "statement is not read-only",
            "no such table: events",
            "unknown or ambiguous and/or a/b ratio",
        ] {
            assert_eq!(sanitize_sql_error(plain, None), plain, "raw: {plain}");
        }

        // The resolved store path itself is replaced verbatim in any
        // position, even where the token heuristic alone would misfire.
        assert_eq!(
            sanitize_sql_error(
                "busy:/home/u/.local/state/saniwalens/saniwalens.db!",
                Some(store)
            ),
            "busy:[store]!"
        );
    }

    /// The home directory is a verbatim layer like the store path, and it is
    /// the one that survives whitespace inside a path — the token heuristic
    /// cannot. A whitespace-split path's slash-bearing continuation after the
    /// first masked token is masked too.
    #[test]
    fn sanitize_sql_error_strips_the_home_layer_and_whitespace_path_continuations() {
        // Whitespace under home: the verbatim replace carries the whole path
        // where token splitting would leave fragments.
        assert_eq!(
            sanitize_sql_error_with_home(
                "lock failed on /Users/u/My Projects/app.db: retrying",
                None,
                Some("/Users/u"),
            ),
            "lock failed on [home] [path] retrying",
        );
        // A path holding whitespace splits into tokens; the continuation
        // right after the first masked token keeps a '/', so it is masked.
        assert_eq!(
            sanitize_sql_error_with_home("cannot read /var/data Projects/app.db now", None, None),
            "cannot read [path] [path] now",
        );
        // Accepted residue: a non-slash fragment between the first masked
        // token and a later slash-bearing one survives — masking it would
        // eat prose like "whatever future wording".
        assert_eq!(
            sanitize_sql_error_with_home(
                "cannot read /var/data My Projects/app.db now",
                None,
                None,
            ),
            "cannot read [path] My Projects/app.db now",
        );
        // Prose with a slash directly after a path is over-masked — the safe
        // side of the ambiguity.
        assert_eq!(
            sanitize_sql_error_with_home("failed on /var/db: read/write error", None, None),
            "failed on [path] [path] error",
        );
    }

    /// "Bounded" must also bound bytes: one wide scalar cell completes in
    /// fewer opcodes than the progress handler fires, so only a cumulative
    /// byte budget stops it from ballooning the response.
    #[test]
    fn sql_response_stays_bounded_when_one_cell_is_wide() {
        let dir = ScratchDir::new("saniwalens-web", "sql-wide-cell");
        let state_home = dir.join("state");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        let db = state_home.join("saniwalens/saniwalens.db");
        seed_synthetic_store(&db);

        let state = test_state(Some(&state_home), None, None);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        let body = serde_json::to_vec(&serde_json::json!({
            "query": "SELECT printf('%020000000d', 1) AS wide"
        }))
        .unwrap();
        let resp = handle_request_at(&state, &post_sql_req(&body, Some(origin), Some(&token)), t0);
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
        let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(
            json["truncated"], true,
            "the 20 MB cell must trip the byte cap"
        );
        assert_eq!(json["rows"], serde_json::json!([]));
        // The response itself stays far under the materialized cell size.
        assert!(
            resp.body.len() < 1024 * 1024,
            "the response must not carry the 20 MB cell"
        );
    }

    #[test]
    fn sql_schema_and_query_enforce_readonly_bounds_auth_frozen_and_timeout() {
        let dir = ScratchDir::new("saniwalens-web", "sql-api");
        let state_home = dir.join("state");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        let db = state_home.join("saniwalens/saniwalens.db");
        seed_synthetic_store(&db);

        let mut state = test_state(Some(&state_home), None, None);
        state.frozen = true;
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        // GET /api/sql/schema returns tables and views
        let schema_resp =
            handle_request_at(&state, &get_req("/api/sql/schema", "", Some(&token)), t0);
        assert_eq!(schema_resp.status, 200);
        let schema_json: serde_json::Value = serde_json::from_slice(&schema_resp.body).unwrap();
        assert_eq!(schema_json["harness"], "claude");
        assert_eq!(schema_json["store_exists"], true);
        let objects = schema_json["objects"].as_array().unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o["name"] == "sessions" && o["type"] == "table")
        );
        assert!(
            objects
                .iter()
                .any(|o| o["name"] == "tool_errors" && o["type"] == "view")
        );

        // Unanalyzed switchable harness schema -> 200 store_exists: false, objects: []
        let oc_schema = handle_request_at(
            &state,
            &get_req("/api/sql/schema", "harness=opencode", Some(&token)),
            t0,
        );
        assert_eq!(oc_schema.status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&oc_schema.body).unwrap(),
            serde_json::json!({ "harness": "opencode", "store_exists": false, "objects": [] })
        );

        // Missing token -> 401; missing Origin -> 403; GET /api/sql -> 405
        let ok_body = serde_json::to_vec(&serde_json::json!({
            "query": "SELECT id FROM sessions ORDER BY id"
        }))
        .unwrap();
        assert_eq!(
            handle_request_at(&state, &post_sql_req(&ok_body, Some(origin), None), t0).status,
            401
        );
        assert_eq!(
            handle_request_at(&state, &post_sql_req(&ok_body, None, Some(&token)), t0).status,
            403
        );
        assert_eq!(
            handle_request_at(&state, &get_req("/api/sql", "", Some(&token)), t0).status,
            405
        );

        // Valid SELECT works even under --frozen!
        let ok_resp = handle_request_at(
            &state,
            &post_sql_req(&ok_body, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(ok_resp.status, 200);
        let ok_json: serde_json::Value = serde_json::from_slice(&ok_resp.body).unwrap();
        assert_eq!(ok_json["harness"], "claude");
        assert_eq!(ok_json["columns"], serde_json::json!(["id"]));
        assert_eq!(ok_json["rows"], serde_json::json!([["s1"], ["s2"]]));
        assert_eq!(ok_json["row_count"], 2);
        assert_eq!(ok_json["truncated"], false);
        assert_eq!(ok_json["limit"], 200);
        assert!(ok_json["elapsed_ms"].is_u64());

        // Limit truncation at 1
        let trunc_body = serde_json::to_vec(&serde_json::json!({
            "query": "SELECT id FROM sessions ORDER BY id",
            "limit": 1
        }))
        .unwrap();
        let trunc_json: serde_json::Value = serde_json::from_slice(
            &handle_request_at(
                &state,
                &post_sql_req(&trunc_body, Some(origin), Some(&token)),
                t0,
            )
            .body,
        )
        .unwrap();
        assert_eq!(trunc_json["truncated"], true);
        assert_eq!(trunc_json["row_count"], 1);
        assert_eq!(trunc_json["limit"], 1);

        // Invalid limit (0, 5001) and empty query -> 400
        for (payload, expected_code) in [
            (serde_json::json!({ "query": "   " }), "empty_query"),
            (
                serde_json::json!({ "query": "SELECT 1", "limit": 0 }),
                "invalid_limit",
            ),
            (
                serde_json::json!({ "query": "SELECT 1", "limit": 5001 }),
                "invalid_limit",
            ),
        ] {
            let body = serde_json::to_vec(&payload).unwrap();
            let r = handle_request_at(&state, &post_sql_req(&body, Some(origin), Some(&token)), t0);
            assert_eq!(r.status, 400, "payload={payload}");
            let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            assert_eq!(v["error"]["code"], expected_code);
        }

        // Unanalyzed secondary harness on POST /api/sql -> 404 store_not_found
        let missing_body = serde_json::to_vec(&serde_json::json!({
            "query": "SELECT 1",
            "harness": "opencode"
        }))
        .unwrap();
        let missing_resp = handle_request_at(
            &state,
            &post_sql_req(&missing_body, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(missing_resp.status, 404);
        let missing_json: serde_json::Value = serde_json::from_slice(&missing_resp.body).unwrap();
        assert_eq!(missing_json["error"]["code"], "store_not_found");

        // Mutating / multi-statement / ATTACH / PRAGMA write -> 400 sql_error without leaking paths
        for sql in [
            "DELETE FROM events",
            "INSERT INTO sessions (id, project, slug, root, source_path, started_at) VALUES ('x', 'p', 'p', '', '/tmp/x', '')",
            "UPDATE sessions SET project = 'evil'",
            "DROP TABLE sessions",
            "PRAGMA user_version = 1",
            "ATTACH DATABASE '/Users/alice/secret.db' AS evil",
            "SELECT 1; DROP TABLE events",
            "SELECT * FROM nonexistent_table",
        ] {
            let body = serde_json::to_vec(&serde_json::json!({ "query": sql })).unwrap();
            let r = handle_request_at(&state, &post_sql_req(&body, Some(origin), Some(&token)), t0);
            assert_eq!(r.status, 400, "sql={sql}");
            let txt = String::from_utf8(r.body).unwrap();
            assert!(!txt.contains("/Users/alice"), "{txt}");
            assert!(!txt.contains("saniwalens.db"), "{txt}");
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            assert_eq!(v["error"]["code"], "sql_error");
        }

        // Verify DB rows remained untouched after all rejected queries
        let count_body = serde_json::to_vec(&serde_json::json!({
            "query": "SELECT COUNT(*) FROM events"
        }))
        .unwrap();
        let count_json: serde_json::Value = serde_json::from_slice(
            &handle_request_at(
                &state,
                &post_sql_req(&count_body, Some(origin), Some(&token)),
                t0,
            )
            .body,
        )
        .unwrap();
        assert_eq!(count_json["rows"], serde_json::json!([[7]]));

        // Recursive CTE timeout -> 408 query_timeout
        let cte_body = serde_json::to_vec(&serde_json::json!({
            "query": "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt) SELECT COUNT(*) FROM cnt"
        }))
        .unwrap();
        let timeout_resp = super::handle_sql_with_timeout(
            &state,
            &post_sql_req(&cte_body, Some(origin), Some(&token)),
            Duration::from_millis(50),
        )
        .unwrap_err();
        assert_eq!(timeout_resp.status_code(), 408);
        assert_eq!(timeout_resp.error_code(), "query_timeout");

        // Explicit --db lock rejects ?harness=opencode on GET /api/sql/schema and POST /api/sql with 409
        let locked_state = test_state(None, None, Some(db));
        let locked_token = locked_state.token.to_hex();
        assert_eq!(
            handle_request_at(
                &locked_state,
                &get_req("/api/sql/schema", "harness=opencode", Some(&locked_token)),
                t0
            )
            .status,
            409
        );
        assert_eq!(
            handle_request_at(
                &locked_state,
                &post_sql_req(&missing_body, Some(origin), Some(&locked_token)),
                t0
            )
            .status,
            409
        );
    }

    fn post_analyze_req<'a>(
        body: &'a [u8],
        origin: Option<&'a str>,
        token: Option<&'a str>,
    ) -> RawRequest<'a> {
        RawRequest {
            method: Method::Post,
            path: "/api/analyze",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin,
            token,
            body,
            body_too_large: false,
        }
    }

    fn wait_job_done(state: &WebState, job_id: &str) -> Vec<crate::web::jobs::JobEvent> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if state.jobs.is_done(job_id) == Some(true) {
                let (history, _) = state.jobs.subscribe(job_id).expect("retained job");
                return history;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for job {job_id}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn config_db_applies_only_to_the_default_harness() {
        let config_db = Path::new("/tmp/example/claude-from-config.db");

        // The default harness consumes the configured db.
        assert_eq!(
            config_db_for_harness(Harness::Claude, Harness::Claude, Some(config_db)),
            Some(config_db)
        );
        // A switched harness never does: a config `db` names one harness's
        // store file, and pointing another harness's analyze/plan at it would
        // read or (ReadWrite) create the wrong store.
        assert_eq!(
            config_db_for_harness(Harness::Opencode, Harness::Claude, Some(config_db)),
            None
        );
        // No configured db: nothing to apply either way.
        assert_eq!(
            config_db_for_harness(Harness::Claude, Harness::Claude, None),
            None
        );
        assert_eq!(
            config_db_for_harness(Harness::Opencode, Harness::Claude, None),
            None
        );
        // The gate decides only config_db; explicit_db stays a separate
        // resolution argument so `--db` precedence is untouched.
    }

    #[test]
    fn analyze_post_accepts_runs_worker_and_releases_in_flight() {
        use crate::adapter::harness::AnalyzeStats;

        let dir = ScratchDir::new("saniwalens-web", "analyze-ok");
        let state_home = dir.join("state");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        let analyze: crate::web::AnalyzeHook = Arc::new(|_, _, _, _| {
            Ok(AnalyzeStats {
                sessions: 2,
                skipped: 1,
                spans_total: 3,
                surface_count: 4,
                denials: 0,
            })
        });
        let state = test_state_with_analyze(Some(&state_home), None, None, analyze);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        // Empty body means the default harness.
        let accepted = handle_request_at(
            &state,
            &post_analyze_req(b"", Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(accepted.status, 202);
        let json: serde_json::Value = serde_json::from_slice(&accepted.body).unwrap();
        let job_id = json["job_id"].as_str().expect("job_id").to_string();
        assert_eq!(job_id.len(), 32);

        let history = wait_job_done(&state, &job_id);
        assert!(history.len() >= 2, "{history:?}");
        assert!(matches!(
            history[0],
            crate::web::jobs::JobEvent::Started { .. }
        ));
        let done = history.iter().find_map(|event| match event {
            crate::web::jobs::JobEvent::Done { stats, .. } => Some(*stats),
            _ => None,
        });
        assert_eq!(
            done,
            Some(AnalyzeStats {
                sessions: 2,
                skipped: 1,
                spans_total: 3,
                surface_count: 4,
                denials: 0,
            })
        );

        // The harness guard is released: a follow-up run is accepted again.
        let again = handle_request_at(
            &state,
            &post_analyze_req(b"", Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(again.status, 202);
        let again_id: serde_json::Value = serde_json::from_slice(&again.body).unwrap();
        wait_job_done(&state, again_id["job_id"].as_str().unwrap());
    }

    #[test]
    fn analyze_post_rejects_second_run_while_in_flight() {
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let gate_rx = std::sync::Mutex::new(gate_rx);
        let analyze: crate::web::AnalyzeHook = Arc::new(move |_, _, _, _| {
            let _ = gate_rx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recv_timeout(Duration::from_secs(10));
            Ok(crate::adapter::harness::AnalyzeStats {
                sessions: 0,
                skipped: 0,
                spans_total: 0,
                surface_count: 0,
                denials: 0,
            })
        });
        let dir = ScratchDir::new("saniwalens-web", "analyze-busy");
        let state_home = dir.join("state");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        let state = test_state_with_analyze(Some(&state_home), None, None, analyze);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        let first = handle_request_at(
            &state,
            &post_analyze_req(b"", Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(first.status, 202);

        let second = handle_request_at(
            &state,
            &post_analyze_req(b"", Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(second.status, 409);
        let err: serde_json::Value = serde_json::from_slice(&second.body).unwrap();
        assert_eq!(err["error"]["code"], "already_running");
        // The refusal names the running job, so a reloaded page can rejoin
        // its stream instead of losing the progress display.
        let first_id: serde_json::Value = serde_json::from_slice(&first.body).unwrap();
        assert_eq!(err["error"]["job_id"], first_id["job_id"]);
        assert_eq!(err["error"]["job_kind"], "analyze");
        let before_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let started = err["error"]["job_started_at_ms"]
            .as_u64()
            .expect("the refusal carries the run's start time");
        assert!(
            started <= before_ms && before_ms - started < 60_000,
            "started_at_ms is the epoch time the run started: {started} vs {before_ms}"
        );

        // A reloaded page learns about the run without starting anything:
        // `/api/meta` lists it with the same id, kind, and start time.
        let meta = handle_request_at(&state, &get_req("/api/meta", "", Some(&token)), t0);
        assert_eq!(meta.status, 200);
        let meta: serde_json::Value = serde_json::from_slice(&meta.body).unwrap();
        let running = meta["running_jobs"].as_array().expect("running_jobs");
        assert_eq!(running.len(), 1, "{running:?}");
        assert_eq!(running[0]["job_id"], first_id["job_id"]);
        assert_eq!(running[0]["kind"], "analyze");
        assert_eq!(running[0]["started_at_ms"].as_u64(), Some(started));

        // A different harness is not blocked by the first run.
        let other_body = serde_json::to_vec(&serde_json::json!({"harness": "opencode"})).unwrap();
        let other = handle_request_at(
            &state,
            &post_analyze_req(&other_body, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(other.status, 202);

        drop(gate_tx);
    }

    #[test]
    fn analyze_post_validates_frozen_harness_and_json() {
        let dir = ScratchDir::new("saniwalens-web", "analyze-guards");
        let state_home = dir.join("state");
        std::fs::create_dir_all(state_home.join("saniwalens")).unwrap();
        let mut state = test_state(Some(&state_home), None, None);
        state.frozen = true;
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        let frozen = handle_request_at(
            &state,
            &post_analyze_req(b"", Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(frozen.status, 409);
        let frozen_json: serde_json::Value = serde_json::from_slice(&frozen.body).unwrap();
        assert_eq!(frozen_json["error"]["code"], "frozen_mode");

        let mut open = test_state(Some(&state_home), None, None);
        open.frozen = false;
        let open_token = open.token.to_hex();

        for (body, code) in [
            (b"not json".as_slice(), "invalid_json"),
            (br#"{"harness":"borg"}"#.as_slice(), "invalid_harness"),
        ] {
            let resp = handle_request_at(
                &open,
                &post_analyze_req(body, Some(origin), Some(&open_token)),
                t0,
            );
            assert_eq!(resp.status, 400, "body={:?}", String::from_utf8_lossy(body));
            let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(v["error"]["code"], code);
        }

        // Missing Origin on POST -> 403 before the handler runs.
        let no_origin =
            handle_request_at(&open, &post_analyze_req(b"", None, Some(&open_token)), t0);
        assert_eq!(no_origin.status, 403);

        // Missing token -> 401.
        let no_token = handle_request_at(&open, &post_analyze_req(b"", Some(origin), None), t0);
        assert_eq!(no_token.status, 401);

        // GET on the mutation endpoint -> 405.
        let get = handle_request_at(&open, &get_req("/api/analyze", "", Some(&open_token)), t0);
        assert_eq!(get.status, 405);

        // SSE route through the shared router (not the adapter's SSE threads) -> 405.
        let sse = handle_request_at(
            &open,
            &get_req("/api/jobs/abc123/events", "", Some(&open_token)),
            t0,
        );
        assert_eq!(sse.status, 405);
    }

    #[test]
    fn analyze_post_honors_explicit_db_lock_with_409() {
        let dir = ScratchDir::new("saniwalens-web", "analyze-lock");
        let db = dir.join("store.db");
        seed_synthetic_store(&db);
        let state = test_state(None, None, Some(db));
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        let other_body = serde_json::to_vec(&serde_json::json!({"harness": "kilocode"})).unwrap();
        let locked = handle_request_at(
            &state,
            &post_analyze_req(&other_body, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(locked.status, 409);
        let v: serde_json::Value = serde_json::from_slice(&locked.body).unwrap();
        assert_eq!(v["error"]["code"], "harness_locked");
    }

    fn post_config_req<'a>(
        body: &'a [u8],
        origin: Option<&'a str>,
        token: Option<&'a str>,
    ) -> RawRequest<'a> {
        RawRequest {
            method: Method::Post,
            path: "/api/config",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin,
            token,
            body,
            body_too_large: false,
        }
    }

    fn config_path_of(state: &WebState) -> PathBuf {
        let env = state.session_env();
        crate::session_env::config_file_path(env.config_home, env.home).unwrap()
    }

    #[test]
    fn config_get_reports_missing_file_with_resolved_defaults() {
        let dir = ScratchDir::new("saniwalens-web", "config-missing");
        let state = test_state(Some(&dir.join("state")), Some(&dir.join("config")), None);
        let token = state.token.to_hex();
        let t0 = Instant::now();

        let resp = handle_request_at(&state, &get_req("/api/config", "", Some(&token)), t0);
        assert_eq!(resp.status, 200);
        let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(json["exists"], false);
        assert!(
            json["path"]
                .as_str()
                .unwrap()
                .ends_with("saniwalens/config.toml")
        );
        assert!(json["default_harness"].is_null());
        assert!(json["language"].is_null());
        assert_eq!(json["profiles"], serde_json::json!({}));
        assert_eq!(json["resolved_default_harness"], "claude");
        assert_eq!(json["resolved_language"], "en");
    }

    #[test]
    fn config_post_rejects_unknown_harness_language_and_profile_names() {
        let dir = ScratchDir::new("saniwalens-web", "config-invalid");
        let state = test_state(Some(&dir.join("state")), Some(&dir.join("config")), None);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        for (body, code) in [
            (r#"{"default_harness":"borg"}"#, "invalid_harness"),
            (r#"{"default_harness":""}"#, "invalid_harness"),
            (r#"{"language":"fr"}"#, "invalid_language"),
            (r#"{"language":"EN"}"#, "invalid_language"),
            (r#"{"profiles":{"bad name":"claude"}}"#, "invalid_profile"),
            (r#"{"profiles":{"a/b":"claude"}}"#, "invalid_profile"),
            (r#"{"profiles":{"..":"claude"}}"#, "invalid_profile"),
            (r#"{"profiles":{"x]y":"claude"}}"#, "invalid_profile"),
            (r#"{"profiles":{"":"claude"}}"#, "invalid_profile"),
            (r#"{"profiles":{"tab\there":"claude"}}"#, "invalid_profile"),
            (r#"{"profiles":{"work":"borg"}}"#, "invalid_harness"),
            (r#"{"bogus":1}"#, "invalid_json"),
            (r#"not json"#, "invalid_json"),
        ] {
            let resp = handle_request_at(
                &state,
                &post_config_req(body.as_bytes(), Some(origin), Some(&token)),
                t0,
            );
            assert_eq!(resp.status, 400, "body={body}");
            let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(json["error"]["code"], code, "body={body}");
        }
        // Nothing was written: no config file appeared.
        assert!(!config_path_of(&state).exists());
    }

    #[test]
    fn config_post_round_trip_preserves_comments_and_unknown_keys() {
        let dir = ScratchDir::new("saniwalens-web", "config-roundtrip");
        let state = test_state(Some(&dir.join("state")), Some(&dir.join("config")), None);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();
        let path = config_path_of(&state);

        let seed = "# hand-kept comment\nunknown_key = true\ndefault_harness = \"claude\"\n\n[profiles.work]\nharness = \"opencode\"\n";
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, seed).unwrap();

        let body =
            br#"{"default_harness":"kilocode","language":"ja","profiles":{"home":"kilocode"}}"#;
        let resp = handle_request_at(
            &state,
            &post_config_req(body.as_slice(), Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(resp.status, 200);
        let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(json["exists"], true);
        assert_eq!(json["default_harness"], "kilocode");
        assert_eq!(json["language"], "ja");
        assert_eq!(json["profiles"]["work"]["harness"], "opencode");
        assert_eq!(json["profiles"]["home"]["harness"], "kilocode");
        assert_eq!(json["resolved_default_harness"], "kilocode");
        assert_eq!(json["resolved_language"], "ja");

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("# hand-kept comment\n"), "{written}");
        assert!(written.contains("unknown_key = true\n"), "{written}");
        assert!(
            written.contains("default_harness = \"kilocode\"\n"),
            "{written}"
        );
        assert!(written.contains("language = \"ja\"\n"), "{written}");
        assert!(
            written.contains("[profiles.work]\nharness = \"opencode\"\n"),
            "{written}"
        );
        assert!(
            written.contains("[profiles.home]\nharness = \"kilocode\"\n"),
            "{written}"
        );
        // Re-saving the same values is byte-identical.
        let again = handle_request_at(
            &state,
            &post_config_req(body.as_slice(), Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(again.status, 200);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

        // GET sees the persisted file.
        let got = handle_request_at(&state, &get_req("/api/config", "", Some(&token)), t0);
        assert_eq!(got.status, 200);
        let got_json: serde_json::Value = serde_json::from_slice(&got.body).unwrap();
        assert_eq!(got_json, json);

        // No temp sibling is left behind by the atomic write.
        let residue: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".toml.tmp"))
            .collect();
        assert!(residue.is_empty(), "temp residue: {residue:?}");
    }

    #[test]
    fn config_post_is_rejected_under_frozen_and_by_route_guards() {
        let dir = ScratchDir::new("saniwalens-web", "config-guards");
        let mut frozen = test_state(Some(&dir.join("state")), Some(&dir.join("config")), None);
        frozen.frozen = true;
        let frozen_token = frozen.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        let denied = handle_request_at(
            &frozen,
            &post_config_req(
                br#"{"language":"ja"}"#.as_slice(),
                Some(origin),
                Some(&frozen_token),
            ),
            t0,
        );
        assert_eq!(denied.status, 409);
        let denied_json: serde_json::Value = serde_json::from_slice(&denied.body).unwrap();
        assert_eq!(denied_json["error"]["code"], "frozen_mode");
        // Frozen still allows the read.
        let readable = handle_request_at(
            &frozen,
            &get_req("/api/config", "", Some(&frozen_token)),
            t0,
        );
        assert_eq!(readable.status, 200);

        let open = test_state(Some(&dir.join("state")), Some(&dir.join("config")), None);
        let open_token = open.token.to_hex();

        // Missing Origin -> 403, missing token -> 401, wrong method -> 405.
        let no_origin = handle_request_at(
            &open,
            &post_config_req(br#"{}"#.as_slice(), None, Some(&open_token)),
            t0,
        );
        assert_eq!(no_origin.status, 403);
        let no_token = handle_request_at(
            &open,
            &post_config_req(br#"{}"#.as_slice(), Some(origin), None),
            t0,
        );
        assert_eq!(no_token.status, 401);
        let put = RawRequest {
            method: Method::Other("PUT".to_string()),
            ..post_config_req(b"{}", Some(origin), Some(&open_token))
        };
        assert_eq!(handle_request_at(&open, &put, t0).status, 405);

        // Over-cap body -> 413 via the shared route guard.
        let big_body = vec![b'x'; MAX_BODY_BYTES + 1];
        let big = RawRequest {
            body: &big_body,
            ..post_config_req(b"", Some(origin), Some(&open_token))
        };
        assert_eq!(handle_request_at(&open, &big, t0).status, 413);
    }

    fn post_cleanup_req<'a>(
        body: &'a [u8],
        origin: Option<&'a str>,
        token: Option<&'a str>,
    ) -> RawRequest<'a> {
        RawRequest {
            method: Method::Post,
            path: "/api/cleanup",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin,
            token,
            body,
            body_too_large: false,
        }
    }

    fn seed_cleanup_area(dir: &Path, area: &str, files: &[(&str, &str, u64)]) -> PathBuf {
        use std::time::{Duration, SystemTime};
        let area_dir = dir.join("state").join("saniwalens").join(area);
        std::fs::create_dir_all(&area_dir).unwrap();
        for (name, body, secs) in files {
            let path = area_dir.join(name);
            std::fs::write(&path, body).unwrap();
            let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(*secs);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        }
        area_dir
    }

    fn cleanup_test_state(dir: &Path) -> WebState {
        test_state(Some(&dir.join("state")), Some(&dir.join("config")), None)
    }

    #[test]
    fn cleanup_get_lists_both_areas_with_sizes_and_totals() {
        let dir = ScratchDir::new("saniwalens-web", "cleanup-get");
        seed_cleanup_area(&dir, "plans", &[("plan-a.md", "12345", 100)]);
        // Backups generations are dirs in production: one generation dir with
        // a nested file keeps the recursive total honest here too.
        let backups_dir = dir.join("state").join("saniwalens").join("backups");
        std::fs::create_dir_all(&backups_dir).unwrap();
        let gen_dir = backups_dir.join("gen-dir");
        std::fs::create_dir_all(&gen_dir).unwrap();
        std::fs::write(gen_dir.join("a.md"), "12345").unwrap();
        std::fs::write(gen_dir.join("b.md"), "1234567").unwrap();

        let state = cleanup_test_state(&dir);
        let token = state.token.to_hex();
        let t0 = Instant::now();

        let resp = handle_request_at(&state, &get_req("/api/cleanup", "", Some(&token)), t0);
        assert_eq!(resp.status, 200);
        let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(json["total_count"], 2);
        // plans/plan-a.md (5 B) + backups/gen-dir (5 + 7 = 12 B).
        assert_eq!(json["total_bytes"], 17);
        assert_eq!(json["total_display"], "17 B");
        let areas = json["areas"].as_array().unwrap();
        assert_eq!(areas.len(), 2);
        assert_eq!(areas[0]["area"], "plans");
        assert_eq!(areas[0]["count"], 1);
        assert_eq!(areas[0]["total_bytes"], 5);
        assert_eq!(areas[0]["entries"][0]["name"], "plan-a.md");
        assert_eq!(areas[0]["entries"][0]["size_bytes"], 5);
        assert_eq!(areas[0]["entries"][0]["size_display"], "5 B");
        assert!(
            areas[0]["entries"][0]["modified"]
                .as_str()
                .unwrap()
                .starts_with("1970-01-01T00:01:40"),
            "{}",
            areas[0]["entries"][0]["modified"]
        );
        assert_eq!(areas[1]["area"], "backups");
        assert_eq!(areas[1]["count"], 1);
        assert_eq!(areas[1]["total_bytes"], 12);
    }

    #[test]
    fn cleanup_get_lists_missing_areas_as_empty_and_allows_frozen() {
        let dir = ScratchDir::new("saniwalens-web", "cleanup-missing");
        let mut state = cleanup_test_state(&dir);
        state.frozen = true;
        let token = state.token.to_hex();
        let t0 = Instant::now();

        let resp = handle_request_at(&state, &get_req("/api/cleanup", "", Some(&token)), t0);
        assert_eq!(resp.status, 200);
        let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(json["total_count"], 0);
        assert_eq!(json["total_bytes"], 0);
        assert_eq!(json["areas"][0]["entries"], serde_json::json!([]));
        assert_eq!(json["areas"][1]["entries"], serde_json::json!([]));
    }

    #[test]
    fn cleanup_post_rejects_bad_keep_and_json_shapes() {
        let dir = ScratchDir::new("saniwalens-web", "cleanup-invalid");
        let state = cleanup_test_state(&dir);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        for (body, code) in [
            (r#"{"keep":-1,"dry_run":true}"#, "invalid_keep"),
            (r#"{"keep":1.5,"dry_run":true}"#, "invalid_keep"),
            (r#"{"keep":"2","dry_run":true}"#, "invalid_keep"),
            (r#"{"dry_run":true}"#, "invalid_keep"),
            (r#"{"keep":2}"#, "invalid_dry_run"),
            (r#"{"keep":2,"dry_run":"yes"}"#, "invalid_dry_run"),
            (r#"{"keep":2,"dry_run":1}"#, "invalid_dry_run"),
            (r#"not json"#, "invalid_json"),
            (r#"[1,2]"#, "invalid_keep"),
        ] {
            let resp = handle_request_at(
                &state,
                &post_cleanup_req(body.as_bytes(), Some(origin), Some(&token)),
                t0,
            );
            assert_eq!(resp.status, 400, "body={body}");
            let json: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
            assert_eq!(json["error"]["code"], code, "body={body}");
        }
    }

    #[test]
    fn cleanup_post_accepts_keep_boundaries_zero_and_huge() {
        let dir = ScratchDir::new("saniwalens-web", "cleanup-keep-bounds");
        seed_cleanup_area(&dir, "plans", &[("plan-a.md", "12345", 100)]);
        let state = cleanup_test_state(&dir);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        // keep = 0 previews every generation as a victim without deleting.
        let zero = handle_request_at(
            &state,
            &post_cleanup_req(br#"{"keep":0,"dry_run":true}"#, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(zero.status, 200);
        let zero_json: serde_json::Value = serde_json::from_slice(&zero.body).unwrap();
        assert_eq!(zero_json["dry_run"], true);
        assert_eq!(zero_json["keep"], 0);
        assert_eq!(zero_json["victim_count"], 1);
        assert_eq!(zero_json["freed_bytes"], 5);
        assert!(
            dir.join("state")
                .join("saniwalens")
                .join("plans")
                .join("plan-a.md")
                .exists()
        );

        // keep far above the generation count previews zero victims.
        let huge = handle_request_at(
            &state,
            &post_cleanup_req(
                br#"{"keep":18446744073709551615,"dry_run":true}"#,
                Some(origin),
                Some(&token),
            ),
            t0,
        );
        // u64::MAX overflows usize on 32-bit targets: 400 there, 200 with no
        // victims on 64-bit. Either way the file survives the preview.
        let huge_json: serde_json::Value = serde_json::from_slice(&huge.body).unwrap();
        if huge.status == 200 {
            assert_eq!(huge_json["victim_count"], 0);
            assert_eq!(huge_json["freed_bytes"], 0);
        } else {
            assert_eq!(huge.status, 400);
            assert_eq!(huge_json["error"]["code"], "invalid_keep");
        }
        assert!(
            dir.join("state")
                .join("saniwalens")
                .join("plans")
                .join("plan-a.md")
                .exists()
        );
    }

    #[test]
    fn cleanup_post_dry_run_previews_then_real_sweep_deletes_only_oldest() {
        let dir = ScratchDir::new("saniwalens-web", "cleanup-sweep");
        let plans = seed_cleanup_area(
            &dir,
            "plans",
            &[
                ("plan-oldest.md", "old", 100),
                ("plan-mid.md", "mid!", 200),
                ("plan-newest.md", "newest!", 300),
            ],
        );
        let state = cleanup_test_state(&dir);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        // Preview: exactly the oldest victim, nothing deleted.
        let preview = handle_request_at(
            &state,
            &post_cleanup_req(br#"{"keep":2,"dry_run":true}"#, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(preview.status, 200);
        let preview_json: serde_json::Value = serde_json::from_slice(&preview.body).unwrap();
        assert_eq!(preview_json["dry_run"], true);
        assert_eq!(preview_json["victim_count"], 1);
        assert_eq!(preview_json["freed_bytes"], 3);
        assert_eq!(preview_json["freed_display"], "3 B");
        assert!(plans.join("plan-oldest.md").exists());
        assert!(plans.join("plan-mid.md").exists());
        assert!(plans.join("plan-newest.md").exists());

        // Real sweep: the oldest generation goes, the newest two stay.
        let swept = handle_request_at(
            &state,
            &post_cleanup_req(br#"{"keep":2,"dry_run":false}"#, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(swept.status, 200);
        let swept_json: serde_json::Value = serde_json::from_slice(&swept.body).unwrap();
        assert_eq!(swept_json["dry_run"], false);
        assert_eq!(swept_json["victim_count"], 1);
        assert_eq!(swept_json["freed_bytes"], 3);
        assert!(!plans.join("plan-oldest.md").exists(), "the oldest is gone");
        assert!(
            plans.join("plan-mid.md").exists(),
            "a kept generation stays"
        );
        assert!(plans.join("plan-newest.md").exists(), "the newest stays");

        // A second identical sweep finds nothing left to remove.
        let again = handle_request_at(
            &state,
            &post_cleanup_req(br#"{"keep":2,"dry_run":false}"#, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(again.status, 200);
        let again_json: serde_json::Value = serde_json::from_slice(&again.body).unwrap();
        assert_eq!(again_json["victim_count"], 0);
        assert_eq!(again_json["freed_bytes"], 0);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_post_never_follows_an_escaping_symlink_target() {
        use std::os::unix::fs::symlink;
        let dir = ScratchDir::new("saniwalens-web", "cleanup-escape");
        let plans = seed_cleanup_area(
            &dir,
            "plans",
            &[("plan-old.md", "old", 100), ("plan-new.md", "new", 300)],
        );
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let target = outside.join("secret.md");
        std::fs::write(&target, "secret").unwrap();
        // An escaping link: the victim choice names it, but the sweep must
        // skip the link itself and never touch its target.
        let link = plans.join("plan-link.md");
        symlink(&target, &link).unwrap();
        // keep = 0 names every entry a victim however the filesystem
        // timestamps fall, so the escaping link is always in the victim set
        // and this stays deterministic without stamping symlink mtimes.

        let state = cleanup_test_state(&dir);
        let token = state.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        // Preview first: both real plans would go, the escaping link is
        // reported skipped, and nothing is deleted yet.
        let preview = handle_request_at(
            &state,
            &post_cleanup_req(br#"{"keep":0,"dry_run":true}"#, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(preview.status, 200);
        let preview_json: serde_json::Value = serde_json::from_slice(&preview.body).unwrap();
        assert_eq!(preview_json["victim_count"], 2);
        let skipped = preview_json["areas"][0]["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].as_str().unwrap().ends_with("plan-link.md"));
        assert!(std::fs::symlink_metadata(&link).is_ok());

        let swept = handle_request_at(
            &state,
            &post_cleanup_req(br#"{"keep":0,"dry_run":false}"#, Some(origin), Some(&token)),
            t0,
        );
        assert_eq!(swept.status, 200);
        let swept_json: serde_json::Value = serde_json::from_slice(&swept.body).unwrap();
        assert_eq!(swept_json["victim_count"], 2);
        let swept_skipped = swept_json["areas"][0]["skipped"].as_array().unwrap();
        assert_eq!(swept_skipped.len(), 1);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "secret");
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "the escaping link itself stays"
        );
        assert!(!plans.join("plan-old.md").exists());
        assert!(!plans.join("plan-new.md").exists());
    }

    #[test]
    fn cleanup_post_is_rejected_under_frozen_and_by_route_guards() {
        let dir = ScratchDir::new("saniwalens-web", "cleanup-guards");
        let mut frozen = cleanup_test_state(&dir);
        frozen.frozen = true;
        let frozen_token = frozen.token.to_hex();
        let origin = "http://127.0.0.1:4567";
        let t0 = Instant::now();

        let denied = handle_request_at(
            &frozen,
            &post_cleanup_req(
                br#"{"keep":2,"dry_run":true}"#.as_slice(),
                Some(origin),
                Some(&frozen_token),
            ),
            t0,
        );
        assert_eq!(denied.status, 409);
        let denied_json: serde_json::Value = serde_json::from_slice(&denied.body).unwrap();
        assert_eq!(denied_json["error"]["code"], "frozen_mode");
        // Frozen still allows the read.
        let readable = handle_request_at(
            &frozen,
            &get_req("/api/cleanup", "", Some(&frozen_token)),
            t0,
        );
        assert_eq!(readable.status, 200);

        let open = cleanup_test_state(&dir);
        let open_token = open.token.to_hex();

        // Missing Origin -> 403, missing token -> 401, wrong method -> 405.
        let no_origin = handle_request_at(
            &open,
            &post_cleanup_req(br#"{}"#.as_slice(), None, Some(&open_token)),
            t0,
        );
        assert_eq!(no_origin.status, 403);
        let no_token = handle_request_at(
            &open,
            &post_cleanup_req(br#"{}"#.as_slice(), Some(origin), None),
            t0,
        );
        assert_eq!(no_token.status, 401);
        let put = RawRequest {
            method: Method::Other("PUT".to_string()),
            ..post_cleanup_req(b"{}", Some(origin), Some(&open_token))
        };
        assert_eq!(handle_request_at(&open, &put, t0).status, 405);
        let get_on_post_only = handle_request_at(
            &open,
            &get_req("/api/unknown-cleanup", "", Some(&open_token)),
            t0,
        );
        assert_eq!(get_on_post_only.status, 404);

        // Over-cap body -> 413 via the shared route guard.
        let big_body = vec![b'x'; MAX_BODY_BYTES + 1];
        let big = RawRequest {
            body: &big_body,
            ..post_cleanup_req(b"", Some(origin), Some(&open_token))
        };
        assert_eq!(handle_request_at(&open, &big, t0).status, 413);
    }
}
