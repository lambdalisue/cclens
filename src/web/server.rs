//! Thin synchronous HTTP adapter over `tiny_http`, bounded worker pool,
//! `ServerHandle` lifecycle, and `saniwalens web` CLI entrypoint.
//!
//! `tiny_http` types stay strictly confined to this module; routing, auth,
//! security guards, and view handlers run over `RawRequest` / `RawResponse`.

use std::collections::VecDeque;
use std::io::{Read, Write};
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
use super::jobs::{JobEvent, job_events_path_suffix};
use super::{WebState, WebStateConfig, default_analyze_hook, handle_request, is_api_path};

const WORKER_THREADS: usize = 4;
const WORKER_QUEUE_BOUND: usize = 16;
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// How long an SSE stream waits for the next job event before re-checking the
/// shared shutdown flag: `SIGINT`/`SIGTERM` ends every stream within one tick.
const SSE_RECV_TIMEOUT: Duration = Duration::from_millis(250);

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
    sse_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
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
        // The shutdown flag lives on the shared state so the dedicated SSE
        // stream readers observe the same signal as the accept loop.
        let shutdown = Arc::clone(&state.shutdown);
        let sse_threads: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));

        let (tx, rx) = mpsc::sync_channel::<tiny_http::Request>(WORKER_QUEUE_BOUND);
        let rx = Arc::new(Mutex::new(rx));

        let mut workers = Vec::with_capacity(WORKER_THREADS);
        for idx in 0..WORKER_THREADS {
            let rx = Arc::clone(&rx);
            let worker_state = Arc::clone(&state);
            let worker_sse = Arc::clone(&sse_threads);
            let join = thread::Builder::new()
                .name(format!("saniwalens-web-worker-{idx}"))
                .spawn(move || {
                    worker_loop(&worker_state, &rx, &worker_sse);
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
            sse_threads,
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
        // In-flight plan workers notice the shutdown flag within one tick (the
        // abortable headless wait) and drop the `HeadlessRun` guard — killing
        // and reaping the advisor child — so joining here reaps every plan
        // child instead of leaving it until the briefing timeout. Request
        // workers are already gone, so no new plan can be racing this drain.
        let mut plan_threads = self
            .state
            .plan_threads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for handle in plan_threads.drain(..) {
            let _ = handle.join();
        }
        // SSE readers notice the shutdown flag within one recv tick, so every
        // stream ends and joins here: shutdown never hangs on an open stream.
        let mut sse_threads = self
            .sse_threads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for handle in sse_threads.drain(..) {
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

fn worker_loop(
    state: &Arc<WebState>,
    rx: &Mutex<mpsc::Receiver<tiny_http::Request>>,
    sse_threads: &Arc<Mutex<Vec<JoinHandle<()>>>>,
) {
    loop {
        let req = {
            let guard = rx.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.recv()
        };
        match req {
            Ok(req) => handle_tiny_request(state, sse_threads, req),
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

fn handle_tiny_request(
    state: &Arc<WebState>,
    sse_threads: &Arc<Mutex<Vec<JoinHandle<()>>>>,
    mut req: tiny_http::Request,
) {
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

    // Job-event streams run on dedicated bounded threads, never on the normal
    // request workers: hand the request off and free this worker immediately.
    let sse_job = (method == Method::Get)
        .then(|| job_events_path_suffix(path).map(str::to_owned))
        .flatten();
    if let Some(job_id) = sse_job {
        handle_sse_request(state, sse_threads, req, &job_id);
        return;
    }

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

/// Serve one `GET /api/jobs/:id/events` stream on its own bounded thread.
///
/// The worker only validates, subscribes, and hands off: the spawned thread
/// owns the request, the replay history, the live receiver, and one SSE slot
/// until the terminal event (or shutdown) ends the stream.
fn handle_sse_request(
    state: &Arc<WebState>,
    sse_threads: &Arc<Mutex<Vec<JoinHandle<()>>>>,
    req: tiny_http::Request,
    job_id: &str,
) {
    let headers = req.headers();
    let host = single_header(headers, "Host").map(str::to_owned);
    let token = single_header(headers, "X-Saniwalens-Token").map(str::to_owned);

    if host
        .as_deref()
        .is_none_or(|value| super::auth::validate_host(Some(value), state.bound_port).is_err())
    {
        let mut resp = WebError::Forbidden("invalid host header").into_response();
        apply_security_headers(&mut resp, true);
        respond_raw(req, resp);
        return;
    }
    if !state.token.verify(token.as_deref().unwrap_or("")) {
        let mut resp = WebError::Unauthorized.into_response();
        apply_security_headers(&mut resp, true);
        respond_raw(req, resp);
        return;
    }
    let Some((history, rx)) = state.jobs.subscribe(job_id) else {
        let mut resp = WebError::ResourceNotFound {
            code: "job_not_found",
            message: format!("unknown job '{job_id}'"),
        }
        .into_response();
        apply_security_headers(&mut resp, true);
        respond_raw(req, resp);
        return;
    };
    let Some(permit) = state.jobs.try_acquire_sse() else {
        let mut resp = WebError::TooManyRequests {
            code: "sse_busy",
            message: "too many concurrent event streams; retry shortly".to_string(),
        }
        .into_response();
        apply_security_headers(&mut resp, true);
        respond_raw(req, resp);
        return;
    };

    let shutdown = Arc::clone(&state.shutdown);
    match thread::Builder::new()
        .name(format!("saniwalens-web-sse-{job_id}"))
        .spawn(move || {
            let _permit = permit;
            stream_sse(req, history, rx, shutdown);
        }) {
        Ok(handle) => {
            sse_threads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(handle);
        }
        Err(err) => {
            // The request moved into the failed spawn; nothing left to answer
            // with. Thread spawn failure means the process is out of resources,
            // so logging is the honest remainder.
            eprintln!("saniwalens web: failed to spawn SSE stream thread: {err}");
        }
    }
}

/// One SSE frame per pull: the streaming writer flushes each frame on its own,
/// so the browser sees progress before the terminal event.
///
/// (`tiny_http::Request::respond` renders the whole `Read` body through a
/// buffered writer and only flushes at EOF, so headers and progress would
/// arrive together with completion. The SSE thread therefore takes
/// `into_writer` and frames chunks itself.)
///
/// The backing channel is polled with [`SSE_RECV_TIMEOUT`] so a `SIGINT` /
/// `SIGTERM` (or `ServerHandle::shutdown`) ends the stream within one tick
/// instead of hanging process exit on an open stream.
struct SseEventSource {
    pending: VecDeque<JobEvent>,
    rx: mpsc::Receiver<JobEvent>,
    shutdown: Arc<AtomicBool>,
    terminal_seen: bool,
}

impl SseEventSource {
    fn new(
        history: Vec<JobEvent>,
        rx: mpsc::Receiver<JobEvent>,
        shutdown: Arc<AtomicBool>,
    ) -> Self {
        let terminal_seen = history.iter().any(JobEvent::is_terminal);
        Self {
            pending: history.into(),
            rx,
            shutdown,
            terminal_seen,
        }
    }

    /// The next SSE frame, or `None` once the terminal event was delivered,
    /// the sender went away, or shutdown was signaled. A quiet interval
    /// blocks inside `recv_timeout` (no spin); each call returns at most one
    /// frame.
    fn next_frame(&mut self) -> Option<String> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                if event.is_terminal() {
                    self.terminal_seen = true;
                }
                return Some(event.sse_text());
            }
            if self.terminal_seen || self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            match self.rx.recv_timeout(SSE_RECV_TIMEOUT) {
                Ok(event) => self.pending.push_back(event),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.shutdown.load(Ordering::Acquire) {
                        return None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

/// Stream one job's events over the raw connection with an explicit flush per
/// frame: headers arrive immediately and every event its own chunk (HTTP/1.1)
/// or its own flushed write (HTTP/1.0, framed by connection close).
fn stream_sse(
    req: tiny_http::Request,
    history: Vec<JobEvent>,
    rx: mpsc::Receiver<JobEvent>,
    shutdown: Arc<AtomicBool>,
) {
    let chunked = req.http_version() == &tiny_http::HTTPVersion(1, 1);
    let mut writer = req.into_writer();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nContent-Security-Policy: {}\r\nX-Content-Type-Options: nosniff\r\n{}{}\r\n",
        super::http::CSP_HEADER_VALUE,
        if chunked {
            "Transfer-Encoding: chunked\r\n"
        } else {
            ""
        },
        "Connection: close\r\n",
    );
    if writer
        .write_all(head.as_bytes())
        .and_then(|()| writer.flush())
        .is_err()
    {
        return;
    }
    let mut source = SseEventSource::new(history, rx, shutdown);
    while let Some(frame) = source.next_frame() {
        let ok = if chunked {
            writer
                .write_all(format!("{:X}\r\n", frame.len()).as_bytes())
                .and_then(|()| writer.write_all(frame.as_bytes()))
                .and_then(|()| writer.write_all(b"\r\n"))
                .and_then(|()| writer.flush())
                .is_ok()
        } else {
            writer
                .write_all(frame.as_bytes())
                .and_then(|()| writer.flush())
                .is_ok()
        };
        if !ok {
            return;
        }
    }
    if chunked {
        let _ = writer.write_all(b"0\r\n\r\n").and_then(|()| writer.flush());
    }
    // Dropping the writer releases the connection; `Connection: close` (HTTP/1.0
    // framing) or the zero chunk (HTTP/1.1) already marked the end.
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
        analyze: default_analyze_hook(),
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

    #[test]
    fn sse_source_replays_history_one_frame_per_call_then_streams_live() {
        use crate::adapter::harness::AnalyzeStats;

        let shutdown = Arc::new(AtomicBool::new(false));
        let (_tx, rx) = mpsc::channel::<JobEvent>();
        let history = vec![
            JobEvent::started("job-1", Harness::Claude),
            JobEvent::done(
                "job-1",
                Harness::Claude,
                AnalyzeStats {
                    sessions: 1,
                    skipped: 0,
                    spans_total: 0,
                    surface_count: 0,
                    denials: 0,
                },
            ),
        ];
        let mut source = SseEventSource::new(history, rx, Arc::clone(&shutdown));

        // One frame per call: the history drains as exactly two frames.
        let first = source.next_frame().expect("started frame");
        assert!(first.starts_with("event: started\n"), "{first}");
        let second = source.next_frame().expect("done frame");
        assert!(second.starts_with("event: done\n"), "{second}");

        // Terminal event seen: end of stream without waiting.
        let started = Instant::now();
        assert_eq!(source.next_frame(), None);
        assert!(started.elapsed() < SSE_RECV_TIMEOUT);
    }

    #[test]
    fn sse_source_returns_none_promptly_on_shutdown() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let (_tx, rx) = mpsc::channel::<JobEvent>();
        let mut source = SseEventSource::new(Vec::new(), rx, Arc::clone(&shutdown));
        shutdown.store(true, Ordering::Release);
        let started = Instant::now();
        assert_eq!(source.next_frame(), None);
        assert!(started.elapsed() < SSE_RECV_TIMEOUT);
    }

    #[test]
    fn sse_source_delivers_live_events_after_empty_history() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<JobEvent>();
        let mut source = SseEventSource::new(Vec::new(), rx, Arc::clone(&shutdown));
        tx.send(JobEvent::started("job-9", Harness::Opencode))
            .unwrap();
        let started = Instant::now();
        let frame = source.next_frame().expect("live frame");
        assert!(started.elapsed() < SSE_RECV_TIMEOUT);
        assert!(frame.starts_with("event: started\n"), "{frame}");
    }
}
