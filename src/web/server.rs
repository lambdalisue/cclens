//! Thin synchronous HTTP adapter over `tiny_http`, bounded worker pool,
//! `ServerHandle` lifecycle, and `saniwalens web` CLI entrypoint.
//!
//! `tiny_http` types stay strictly confined to this module; routing, auth,
//! security guards, and view handlers run over `RawRequest` / `RawResponse`.

use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::adapter::harness::{AnalyzeStats, Harness};
use crate::core::optimize::AdvisorLanguage;
use crate::session::Session;
use crate::session_env::{EnvRoots, LanguageSource, SessionEnv, home_dir};

use super::http::{
    MAX_BODY_BYTES, Method, RawRequest, RawResponse, WebError, apply_security_headers,
};
use super::{WebState, WebStateConfig, handle_request, is_api_path};

const WORKER_THREADS: usize = 4;
const WORKER_QUEUE_BOUND: usize = 16;
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Command-line flags for `saniwalens web`.
#[derive(Debug, Clone, clap::Args)]
pub struct WebArgs {
    /// Loopback port to bind on 127.0.0.1 (0 picks an OS-assigned ephemeral port).
    #[arg(long, default_value_t = 0)]
    pub port: u16,
    /// Print the authenticated launch URL on stderr without launching a browser.
    #[arg(long)]
    pub no_open: bool,
    /// Skip startup refresh, open the existing store read-only, and reject mutating endpoints.
    #[arg(long)]
    pub frozen: bool,
    /// Store path (default: $XDG_STATE_HOME/saniwalens/saniwalens.db).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// Running local HTTP server handle for `saniwalens web` and integration tests.
///
/// Dropping or calling [`ServerHandle::shutdown`] signals all background threads
/// to exit cleanly and closes the listening socket.
pub struct ServerHandle {
    addr: SocketAddr,
    state: Arc<WebState>,
    server: Arc<tiny_http::Server>,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
}

impl ServerHandle {
    /// Bind strictly to `127.0.0.1:<port>`, construct [`WebState`] with the
    /// OS-assigned port, and start the accept loop + bounded worker pool.
    pub fn spawn(config: WebStateConfig, port: u16) -> Result<Self> {
        let bind_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let server = tiny_http::Server::http(bind_addr)
            .map_err(|err| anyhow::anyhow!("bind http://{bind_addr}: {err}"))?;
        let addr = server
            .server_addr()
            .to_ip()
            .context("HTTP server bound a non-IP address")?;
        let state = Arc::new(config.into_state(addr.port())?);
        let server = Arc::new(server);
        let shutdown = Arc::new(AtomicBool::new(false));

        let (tx, rx) = mpsc::sync_channel::<tiny_http::Request>(WORKER_QUEUE_BOUND);
        let rx = Arc::new(Mutex::new(rx));

        let mut workers = Vec::with_capacity(WORKER_THREADS);
        for idx in 0..WORKER_THREADS {
            let rx = Arc::clone(&rx);
            let worker_state = Arc::clone(&state);
            let join = thread::Builder::new()
                .name(format!("saniwalens-web-worker-{idx}"))
                .spawn(move || {
                    worker_loop(&worker_state, &rx);
                })
                .context("spawn HTTP worker thread")?;
            workers.push(join);
        }

        let accept_server = Arc::clone(&server);
        let accept_shutdown = Arc::clone(&shutdown);
        let accept_thread = thread::Builder::new()
            .name("saniwalens-web-accept".to_string())
            .spawn(move || {
                accept_loop(&accept_server, &accept_shutdown, tx);
            })
            .context("spawn HTTP accept thread")?;

        Ok(Self {
            addr,
            state,
            server,
            shutdown,
            accept_thread: Some(accept_thread),
            workers,
        })
    }

    /// The bound loopback socket address (`127.0.0.1:<port>`).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The bound loopback port.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Shared immutable server state and token/exchange stores.
    pub fn state(&self) -> &Arc<WebState> {
        &self.state
    }

    /// Shared shutdown flag (extension seam for Slice 3 SSE worker pools).
    pub fn shutdown_flag(&self) -> &Arc<AtomicBool> {
        &self.shutdown
    }

    /// Issue a fresh single-use launch URL (`http://127.0.0.1:<port>/#exchange=<hex>`).
    pub fn issue_launch_url(&self) -> Result<String> {
        let code = self.state.issue_exchange_code()?;
        Ok(format!("http://127.0.0.1:{}/#exchange={code}", self.port()))
    }

    /// Trigger graceful shutdown and wait for accept and worker threads to exit.
    pub fn shutdown(mut self) {
        self.stop();
    }

    /// Block until an external signal triggers shutdown, then join all threads.
    fn wait_until_shutdown(mut self) {
        self.join_threads();
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.server.unblock();
        self.join_threads();
    }

    fn join_threads(&mut self) {
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    server: &tiny_http::Server,
    shutdown: &AtomicBool,
    tx: mpsc::SyncSender<tiny_http::Request>,
) {
    while !shutdown.load(Ordering::Acquire) {
        match server.recv_timeout(ACCEPT_POLL_INTERVAL) {
            Ok(Some(req)) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                if tx.send(req).is_err() {
                    break;
                }
            }
            Ok(None) => continue,
            Err(_) => break,
        }
    }
    drop(tx);
}

fn worker_loop(state: &WebState, rx: &Mutex<mpsc::Receiver<tiny_http::Request>>) {
    loop {
        let req = {
            let guard = rx.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.recv()
        };
        match req {
            Ok(req) => handle_tiny_request(state, req),
            Err(_) => break,
        }
    }
}

fn single_header<'a>(headers: &'a [tiny_http::Header], name: &'static str) -> Option<&'a str> {
    let mut found: Option<&'a str> = None;
    for header in headers {
        if header.field.equiv(name) {
            if found.is_some() {
                return None;
            }
            found = Some(header.value.as_str());
        }
    }
    found
}

fn handle_tiny_request(state: &WebState, mut req: tiny_http::Request) {
    let mut body = Vec::new();
    let mut body_too_large = req.body_length().is_some_and(|len| len > MAX_BODY_BYTES);
    if !body_too_large {
        let read_cap = (MAX_BODY_BYTES + 1) as u64;
        if req
            .as_reader()
            .take(read_cap)
            .read_to_end(&mut body)
            .is_err()
        {
            let url = req.url();
            let path = url.split_once('?').map_or(url, |(p, _)| p);
            let mut resp = WebError::BadRequest {
                code: "invalid_body",
                message: "failed to read request body".to_string(),
            }
            .into_response();
            apply_security_headers(&mut resp, is_api_path(path));
            respond_raw(req, resp);
            return;
        }
        if body.len() > MAX_BODY_BYTES {
            body_too_large = true;
            body.truncate(MAX_BODY_BYTES);
        }
    }

    let url = req.url();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let method = Method::parse(req.method().as_str());
    let headers = req.headers();
    let host = single_header(headers, "Host");
    let origin = single_header(headers, "Origin");
    let token = single_header(headers, "X-Saniwalens-Token");

    let raw_req = RawRequest {
        method,
        path,
        query,
        host,
        origin,
        token,
        body: &body,
        body_too_large,
    };
    let raw_resp = handle_request(state, &raw_req);
    respond_raw(req, raw_resp);
}

fn respond_raw(req: tiny_http::Request, raw: RawResponse) {
    let mut response = tiny_http::Response::from_data(raw.body)
        .with_status_code(tiny_http::StatusCode(raw.status));
    if let Ok(hdr) = tiny_http::Header::from_bytes("Content-Type", raw.content_type) {
        response.add_header(hdr);
    }
    for (name, value) in raw.extra_headers {
        if let Ok(hdr) = tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response.add_header(hdr);
        }
    }
    let _ = req.respond(response);
}

fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut cmd = std::process::Command::new("open");
        cmd.arg(url);
        cmd
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/c", "start", "", url]);
        cmd
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = {
        let mut cmd = std::process::Command::new("xdg-open");
        cmd.arg(url);
        cmd
    };

    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

fn dev_assets_dir_from_os(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|val| !val.is_empty()).map(PathBuf::from)
}

/// Entrypoint for `saniwalens web`: prepares/validates the store, starts the
/// loopback server, installs `SIGINT`/`SIGTERM` handling, prints the launch
/// URL, optionally opens the browser, and blocks until shutdown.
pub fn run_web(
    args: WebArgs,
    harness: Harness,
    config_db: Option<PathBuf>,
    language: AdvisorLanguage,
    language_source: LanguageSource,
    roots: EnvRoots,
    analyze: impl FnOnce(&Harness, Option<PathBuf>, &Path) -> Result<AnalyzeStats>,
) -> Result<()> {
    let home = home_dir().map(str::to_owned);
    let env = SessionEnv {
        state_home: roots.state_home.as_deref(),
        home: home.as_deref(),
        config_home: roots.config_home.as_deref(),
    };

    // Validate or refresh the store upfront, then drop the Session so per-request
    // handlers open short-lived ReadOnly connections independently.
    let sess = Session::open_read(
        &harness,
        args.db.clone(),
        config_db.as_deref(),
        args.frozen,
        &env,
        analyze,
    )?;
    drop(sess);

    let dev_assets_dir = dev_assets_dir_from_os(std::env::var_os("SANIWALENS_WEB_DEV_DIR"));

    let config = WebStateConfig {
        env_roots: roots,
        home,
        default_harness: harness,
        config_db,
        explicit_db: args.db,
        frozen: args.frozen,
        initial_language: language,
        language_source,
        dev_assets_dir,
        now: Instant::now,
    };

    let handle = ServerHandle::spawn(config, args.port)?;

    // Install signal shutdown BEFORE printing the launch URL so a caller or
    // test signaling immediately after reading stderr exits cleanly with code 0.
    let signal_shutdown = Arc::clone(&handle.shutdown);
    let signal_server = Arc::clone(&handle.server);
    ctrlc::set_handler(move || {
        signal_shutdown.store(true, Ordering::Release);
        signal_server.unblock();
    })
    .context("install SIGINT/SIGTERM handler")?;

    let url = handle.issue_launch_url()?;
    eprintln!("saniwalens web: listening on {url}");
    eprintln!("saniwalens web: press Ctrl+C to stop");

    if !args.no_open
        && let Err(err) = open_browser(&url)
    {
        eprintln!("saniwalens web: failed to open browser ({err}); open {url} manually");
    }

    handle.wait_until_shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn dev_assets_dir_ignores_absent_or_empty_env_and_accepts_path() {
        assert_eq!(dev_assets_dir_from_os(None), None);
        assert_eq!(dev_assets_dir_from_os(Some(OsString::from(""))), None);
        assert_eq!(
            dev_assets_dir_from_os(Some(OsString::from("/tmp/saniwalens-dev"))),
            Some(PathBuf::from("/tmp/saniwalens-dev"))
        );
    }

    #[test]
    fn single_header_matches_case_insensitively_and_rejects_duplicates() {
        let h1 = tiny_http::Header::from_bytes("x-saniwalens-token", "abc").unwrap();
        let h2 = tiny_http::Header::from_bytes("Host", "127.0.0.1:4321").unwrap();
        let h3 = tiny_http::Header::from_bytes("HOST", "evil.example:4321").unwrap();

        assert_eq!(
            single_header(std::slice::from_ref(&h1), "X-Saniwalens-Token"),
            Some("abc")
        );
        assert_eq!(single_header(&[h1, h2, h3], "Host"), None);
    }
}
