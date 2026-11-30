//! HTTP-library-independent Web core for `saniwalens web`.
//!
//! Security boundaries, routing, query parsing, and typed API handlers live
//! here over pure value types (`RawRequest` / `RawResponse`) so the HTTP crate
//! stays isolated in a thin adapter (`docs/specs/web.md`).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use std::time::Instant;

use crate::adapter::harness::Harness;
use crate::core::optimize::AdvisorLanguage;
use crate::session_env::{EnvRoots, LanguageSource, SessionEnv};

pub mod api;
pub mod assets;
pub mod auth;
pub mod failure;
pub mod http;
pub mod jobs;
pub mod optimize;
pub mod optimize_transact;
pub mod progress;
pub mod query;
pub mod server;

pub use assets::serve_static;
pub use auth::{
    EXCHANGE_TTL, ExchangeStore, SessionToken, constant_time_eq, validate_host, validate_origin,
};
pub use http::{
    CSP_HEADER_VALUE, MAX_BODY_BYTES, Method, RawRequest, RawResponse, WebError,
    apply_security_headers,
};
pub use jobs::{AnalyzeHook, JobManager, default_analyze_hook};
pub use server::{ServerHandle, WebArgs, WebTimeouts, run_web};

/// Startup configuration used to construct [`WebState`] once the HTTP listener
/// binds its local port.
pub struct WebStateConfig {
    pub env_roots: EnvRoots,
    pub home: Option<String>,
    pub default_harness: Harness,
    pub config_db: Option<PathBuf>,
    pub explicit_db: Option<PathBuf>,
    pub frozen: bool,
    pub initial_language: AdvisorLanguage,
    pub language_source: LanguageSource,
    pub dev_assets_dir: Option<PathBuf>,
    pub analyze: AnalyzeHook,
    pub now: fn() -> Instant,
    /// Wait budgets for the HTTP adapter (body read, SSE write hand-off).
    /// Defaults are production values; tests inject shorter ones.
    pub timeouts: WebTimeouts,
}

impl WebStateConfig {
    /// Materialize a [`WebState`] for the bound loopback port with a fresh
    /// 256-bit CSPRNG [`SessionToken`], an empty [`ExchangeStore`], an empty
    /// job registry, and a fresh shared shutdown flag.
    pub fn into_state(self, bound_port: u16) -> anyhow::Result<WebState> {
        Ok(WebState {
            env_roots: self.env_roots,
            home: self.home,
            default_harness: self.default_harness,
            config_db: self.config_db,
            explicit_db: self.explicit_db,
            frozen: self.frozen,
            initial_language: self.initial_language,
            language_source: self.language_source,
            bound_port,
            token: SessionToken::generate()?,
            exchanges: ExchangeStore::new(),
            jobs: Arc::new(JobManager::new()),
            analyze: self.analyze,
            shutdown: Arc::new(AtomicBool::new(false)),
            plan_threads: Arc::new(Mutex::new(Vec::new())),
            dev_assets_dir: self.dev_assets_dir,
            now: self.now,
            timeouts: self.timeouts,
        })
    }
}

/// Which `config.toml` `db` a harness's store resolution may apply: only the
/// default harness's. A configured `db` names ONE harness's store file, so a
/// switched harness must never resolve to it — its analyze would open (and
/// `ReadWrite` materialize) the wrong store. Pure over its inputs, and the
/// single gate every store-resolving route (open / readonly / analyze / plan)
/// goes through; `--db` precedence is resolved by the caller, not here.
pub(crate) fn config_db_for_harness(
    harness: Harness,
    default_harness: Harness,
    config_db: Option<&Path>,
) -> Option<&Path> {
    (harness == default_harness).then_some(config_db).flatten()
}

/// Shared read-only configuration and transient auth state for the Web server.
///
/// Never holds an open `Store` or `Session` (`rusqlite::Connection` is `!Sync`);
/// each request opens `OpenMode::ReadOnly` briefly and closes on return.
/// Background `analyze` jobs live in the shared [`JobManager`] (interior
/// mutability only); workers open their own short-lived store connections.
pub struct WebState {
    pub env_roots: EnvRoots,
    pub home: Option<String>,
    pub default_harness: Harness,
    pub config_db: Option<PathBuf>,
    pub explicit_db: Option<PathBuf>,
    pub frozen: bool,
    pub initial_language: AdvisorLanguage,
    pub language_source: LanguageSource,
    pub bound_port: u16,
    pub token: SessionToken,
    pub exchanges: ExchangeStore,
    pub jobs: Arc<JobManager>,
    pub analyze: AnalyzeHook,
    pub shutdown: Arc<AtomicBool>,
    /// In-flight `POST /api/optimize/plan` worker threads, tracked like the
    /// SSE threads in `server.rs`: shutdown joins every one, whose abortable
    /// wait drops the `HeadlessRun` guard — killing and reaping the advisor
    /// child — instead of leaving it until the briefing timeout.
    pub plan_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
    pub dev_assets_dir: Option<PathBuf>,
    pub now: fn() -> Instant,
    /// Wait budgets bounding every blocking wait in the HTTP adapter
    /// (`src/web/server.rs`); injected through `WebStateConfig`.
    pub timeouts: crate::web::server::WebTimeouts,
}

impl fmt::Debug for WebState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebState")
            .field("default_harness", &self.default_harness)
            .field("explicit_db", &self.explicit_db)
            .field("frozen", &self.frozen)
            .field("initial_language", &self.initial_language)
            .field("language_source", &self.language_source)
            .field("bound_port", &self.bound_port)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl WebState {
    /// Borrow a hermetic [`SessionEnv`] from the owned roots in [`WebState`].
    pub fn session_env(&self) -> SessionEnv<'_> {
        SessionEnv {
            state_home: self.env_roots.state_home.as_deref(),
            home: self.home.as_deref(),
            config_home: self.env_roots.config_home.as_deref(),
        }
    }

    /// Issue a fresh single-use launch exchange code using the configured clock.
    pub fn issue_exchange_code(&self) -> anyhow::Result<String> {
        self.issue_exchange_code_at((self.now)())
    }

    /// Issue a fresh single-use launch exchange code stamped at `now`.
    pub fn issue_exchange_code_at(&self, now: Instant) -> anyhow::Result<String> {
        self.exchanges.issue_exchange_code(now)
    }
}

pub(crate) fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

fn route_request(
    state: &WebState,
    req: &RawRequest<'_>,
    now: Instant,
    now_epoch_secs: i64,
) -> Result<RawResponse, WebError> {
    validate_host(req.host, state.bound_port)?;
    if req.body_too_large || req.body.len() > MAX_BODY_BYTES {
        return Err(WebError::PayloadTooLarge);
    }
    if !req.method.is_safe_read() {
        validate_origin(req.origin, state.bound_port)?;
    }

    if is_api_path(req.path) {
        if req.path == "/api/auth/exchange" {
            if req.method != Method::Post {
                return Err(WebError::MethodNotAllowed);
            }
            return api::handle_exchange(state, req, now);
        }

        let authorized = req.token.is_some_and(|cand| state.token.verify(cand));
        if !authorized {
            return Err(WebError::Unauthorized);
        }
        if req.path == "/api/sql" {
            if req.method != Method::Post {
                return Err(WebError::MethodNotAllowed);
            }
            return api::handle_sql(state, req);
        }
        if req.path == "/api/analyze" {
            if req.method != Method::Post {
                return Err(WebError::MethodNotAllowed);
            }
            return api::handle_analyze(state, req);
        }
        if req.path == "/api/config" {
            if req.method == Method::Get {
                return api::handle_config_get(state, req);
            }
            if req.method == Method::Post {
                return api::handle_config_post(state, req);
            }
            return Err(WebError::MethodNotAllowed);
        }
        if req.path == "/api/cleanup" {
            if req.method == Method::Get {
                return api::handle_cleanup_get(state);
            }
            if req.method == Method::Post {
                return api::handle_cleanup_post(state, req);
            }
            return Err(WebError::MethodNotAllowed);
        }
        // Slice 4 Task 3: optimize workflow (briefing, plan + result,
        // selective apply, rollback). Auth, Origin, and body-cap guards above
        // already apply — every route here lives under `/api/*`.
        if let Some(resp) = optimize::route_optimize(state, req) {
            return resp;
        }
        // Job-event streams are served by the thin HTTP adapter's dedicated
        // SSE threads (`server.rs`), never by the worker pool: reaching the
        // shared router means the request did not take that path.
        if jobs::job_events_path_suffix(req.path).is_some() {
            return Err(WebError::MethodNotAllowed);
        }
        if !req.method.is_safe_read() {
            return Err(WebError::MethodNotAllowed);
        }
        let resp = match req.path {
            "/api/meta" => api::handle_meta(state, req)?,
            "/api/sql/schema" => api::handle_sql_schema(state, req)?,
            "/api/views/doctor" => api::handle_doctor(state, req, now_epoch_secs)?,
            "/api/views/overhead" => api::handle_overhead(state, req, now_epoch_secs)?,
            "/api/views/waste" => api::handle_waste(state, req, now_epoch_secs)?,
            "/api/views/inventory" => api::handle_inventory(state, req, now_epoch_secs)?,
            "/api/views/failures" => api::handle_failures(state, req, now_epoch_secs)?,
            "/api/views/stuck" => api::handle_stuck(state, req, now_epoch_secs)?,
            "/api/views/trend" => api::handle_trend(state, req, now_epoch_secs)?,
            "/api/views/usage" => api::handle_usage(state, req, now_epoch_secs)?,
            "/api/views/models" => api::handle_models(state, req, now_epoch_secs)?,
            "/api/views/sessions" => api::handle_sessions(state, req, now_epoch_secs)?,
            "/api/views/prompts" => api::handle_prompts(state, req, now_epoch_secs)?,
            _ => return Err(WebError::NotFound),
        };
        return Ok(resp);
    }

    if !req.method.is_safe_read() {
        return Err(WebError::MethodNotAllowed);
    }
    serve_static(state, req.path)
}

/// Dispatch one transport-independent request using `(state.now)()`.
pub fn handle_request(state: &WebState, req: &RawRequest<'_>) -> RawResponse {
    handle_request_at(state, req, (state.now)())
}

/// Dispatch one transport-independent request with an explicit monotonic `now`
/// clock (for deterministic exchange-code expiry tests without sleeping).
pub fn handle_request_at(state: &WebState, req: &RawRequest<'_>, now: Instant) -> RawResponse {
    handle_request_at_epoch(state, req, now, crate::time::now_epoch_secs())
}

/// Dispatch one request with both monotonic `now` and UTC `now_epoch_secs`
/// injected so window queries (`?last=7d`) and exchange expiry stay deterministic.
pub(crate) fn handle_request_at_epoch(
    state: &WebState,
    req: &RawRequest<'_>,
    now: Instant,
    now_epoch_secs: i64,
) -> RawResponse {
    let is_api = is_api_path(req.path);
    let mut resp = match route_request(state, req, now, now_epoch_secs) {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    };
    if req.method == Method::Head {
        resp.body.clear();
    }
    apply_security_headers(&mut resp, is_api);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::harness::Harness;
    use crate::core::optimize::AdvisorLanguage;
    use crate::session_env::{EnvRoots, LanguageSource};
    #[test]
    fn head_requests_always_return_empty_body_including_errors() {
        let state = WebStateConfig {
            env_roots: EnvRoots {
                state_home: None,
                config_home: None,
            },
            home: None,
            default_harness: Harness::Claude,
            config_db: None,
            explicit_db: None,
            frozen: false,
            initial_language: AdvisorLanguage::En,
            language_source: LanguageSource::Default,
            dev_assets_dir: None,
            analyze: default_analyze_hook(),
            now: Instant::now,
            timeouts: Default::default(),
        }
        .into_state(4567)
        .unwrap();

        let head_unauth = RawRequest {
            method: Method::Head,
            path: "/api/views/doctor",
            query: "",
            host: Some("127.0.0.1:4567"),
            origin: None,
            token: None,
            body: &[],
            body_too_large: false,
        };
        let resp_unauth = handle_request(&state, &head_unauth);
        assert_eq!(resp_unauth.status, 401);
        assert!(resp_unauth.body.is_empty());

        let head_not_found = RawRequest {
            path: "/nonexistent",
            ..head_unauth.clone()
        };
        let resp_not_found = handle_request(&state, &head_not_found);
        assert_eq!(resp_not_found.status, 404);
        assert!(resp_not_found.body.is_empty());

        let head_bad_host = RawRequest {
            host: Some("evil.example:4567"),
            ..head_unauth
        };
        let resp_bad_host = handle_request(&state, &head_bad_host);
        assert_eq!(resp_bad_host.status, 403);
        assert!(resp_bad_host.body.is_empty());
    }
}
