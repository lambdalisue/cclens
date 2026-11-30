//! Thin synchronous HTTP adapter over `tiny_http`, bounded worker pool,
//! `ServerHandle` lifecycle, and `saniwalens web` CLI entrypoint.
//!
//! `tiny_http` types stay strictly confined to this module; routing, auth,
//! security guards, and view handlers run over `RawRequest` / `RawResponse`.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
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
use crate::web::failure::report_server_fault;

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
/// Default deadline for reading one request body. Local browsers post at most
/// `MAX_BODY_BYTES` instantly, so this is generous yet finite: a client that
/// sends headers and stalls frees its worker at the deadline instead of
/// pinning it forever (`tiny_http 0.12` exposes no socket timeouts).
pub const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Default deadline for handing one write unit (head or frame) to an SSE
/// stream's writer thread. Per single write, never per frame interval, so a
/// quiet stream waiting for its next job event is never misread as a stall.
pub const SSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How many write units may sit in the hand-off channel to an SSE stream's
/// writer before the producer counts the reader as not draining.
const SSE_WRITE_CHANNEL_BOUND: usize = 4;
/// Poll interval while the SSE writer hand-off channel is full: coarse enough
/// to cost nothing, fine enough that the write deadline stays honest.
const HAND_OFF_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Wait budgets that bound every blocking wait the HTTP adapter can sit in.
/// Defaults are generous for local browsers; tests inject millisecond budgets
/// so stall scenarios stay fast and deterministic.
#[derive(Debug, Clone, Copy)]
pub struct WebTimeouts {
    /// Deadline for reading one request body before the worker abandons the
    /// connection (a body that arrives late is answered with `408`).
    pub body_read: Duration,
    /// Deadline for handing one write unit to an SSE stream writer; a reader
    /// that stops draining stalls the hand-off and the stream is abandoned,
    /// freeing its SSE slot.
    pub sse_write: Duration,
}

impl Default for WebTimeouts {
    fn default() -> Self {
        Self {
            body_read: BODY_READ_TIMEOUT,
            sse_write: SSE_WRITE_TIMEOUT,
        }
    }
}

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
/// to exit cleanly and closes the listening socket. The listener itself is
/// owned by the accept loop, which rebuilds it on the same loopback address
/// after a temporary accept error (see `accept_loop`).
pub struct ServerHandle {
    addr: SocketAddr,
    state: Arc<WebState>,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
    sse_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

/// Bind `127.0.0.1:<port>` ourselves and hand the listener to `tiny_http`:
/// the explicit listener is what lets the accept loop rebuild the socket on
/// the same (OS-assigned) address after an accept error.
fn bind_server(bind_addr: SocketAddrV4) -> Result<(tiny_http::Server, SocketAddr)> {
    let addr = SocketAddr::from(bind_addr);
    let listener =
        TcpListener::bind(addr).map_err(|err| anyhow::anyhow!("bind http://{addr}: {err}"))?;
    let bound = listener.local_addr().context("read bound HTTP address")?;
    let server = tiny_http::Server::from_listener(listener, None)
        .map_err(|err| anyhow::anyhow!("start http server on {bound}: {err}"))?;
    Ok((server, bound))
}

impl ServerHandle {
    /// Bind strictly to `127.0.0.1:<port>`, construct [`WebState`] with the
    /// OS-assigned port, and start the accept loop + bounded worker pool.
    pub fn spawn(config: WebStateConfig, port: u16) -> Result<Self> {
        let (server, addr) = bind_server(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        let state = Arc::new(config.into_state(addr.port())?);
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

        let accept_shutdown = Arc::clone(&shutdown);
        let accept_thread = thread::Builder::new()
            .name("saniwalens-web-accept".to_string())
            .spawn(move || {
                accept_loop(server, addr, &accept_shutdown, tx);
            })
            .context("spawn HTTP accept thread")?;

        Ok(Self {
            addr,
            state,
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
        // No `unblock()` here: the accept loop owns the listener now and
        // wakes within one `ACCEPT_POLL_INTERVAL` tick to see the flag.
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
    mut server: tiny_http::Server,
    addr: SocketAddr,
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
            Err(err) => {
                // tiny_http 0.12's internal accept thread stops on the first
                // accept error (it records the error and exits), so the only
                // ways forward are a rebuilt listener or an explicit stop.
                // Record the error content and rebuild on the same loopback
                // address: temporary failures (ECONNABORTED, EMFILE) then
                // delay acceptance instead of silently ending it.
                report_server_fault(&format!(
                    "saniwalens web: accept error: {err}; rebuilding listener"
                ));
                drop(server);
                thread::sleep(ACCEPT_POLL_INTERVAL);
                match bind_server(SocketAddrV4::new(Ipv4Addr::LOCALHOST, addr.port())) {
                    Ok((rebuilt, _)) => server = rebuilt,
                    Err(rebuild) => {
                        report_server_fault(&format!(
                            "saniwalens web: listener rebuild failed: {rebuild:#}; stopping"
                        ));
                        shutdown.store(true, Ordering::Release);
                        break;
                    }
                }
            }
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

/// Outcome of the deadline-bounded body read in [`read_body_with_deadline`].
enum BodyOutcome {
    Complete {
        req: tiny_http::Request,
        body: Vec<u8>,
        body_too_large: bool,
    },
    ReadFailed {
        req: tiny_http::Request,
    },
    /// The deadline fired: the worker is freed and never touches the
    /// connection again (the reader thread owns it until the client acts).
    TimedOut,
}

impl BodyOutcome {
    /// Debug-friendly one-line description for assertions (test-only: the
    /// struct holds a `tiny_http::Request`, which has no `Debug`).
    #[cfg(test)]
    fn describe(&self) -> &'static str {
        match self {
            Self::Complete { .. } => "complete",
            Self::ReadFailed { .. } => "read_failed",
            Self::TimedOut => "timed_out",
        }
    }
}

fn read_body_inline(mut req: tiny_http::Request) -> BodyOutcome {
    let mut body = Vec::new();
    let read_cap = (MAX_BODY_BYTES + 1) as u64;
    if req
        .as_reader()
        .take(read_cap)
        .read_to_end(&mut body)
        .is_err()
    {
        return BodyOutcome::ReadFailed { req };
    }
    let body_too_large = body.len() > MAX_BODY_BYTES;
    if body_too_large {
        body.truncate(MAX_BODY_BYTES);
    }
    BodyOutcome::Complete {
        req,
        body,
        body_too_large,
    }
}

/// Read one request body with an injected deadline.
///
/// `tiny_http 0.12` exposes no socket timeouts, so the read runs on a helper
/// thread the worker waits on for at most `deadline`: a client that sends
/// headers and then stalls frees its worker instead of pinning it forever.
/// The helper keeps the connection until the read unblocks — a body that
/// arrives late is answered with `408` and the socket is closed. Note that a
/// declared body above [`MAX_BODY_BYTES`] takes the fast path and is never
/// read (the router answers `413`), and that a stalled small body
/// (Content-Length ≤ 1024) never reaches this code: `tiny_http` buffers it
/// while building the request.
fn read_body_with_deadline(req: tiny_http::Request, deadline: Duration) -> BodyOutcome {
    if req.body_length().is_some_and(|len| len > MAX_BODY_BYTES) {
        return BodyOutcome::Complete {
            req,
            body: Vec::new(),
            body_too_large: true,
        };
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let reader = thread::Builder::new()
        .name("saniwalens-web-body".to_string())
        .spawn(move || {
            let outcome = read_body_inline(req);
            if let Err(mpsc::SendError(outcome)) = tx.send(outcome)
                && let BodyOutcome::Complete {
                    req,
                    body_too_large: false,
                    ..
                } = outcome
            {
                // The worker gave up after its deadline and this thread still
                // owns the connection: tell the late client why, then drop it.
                respond_request_timeout(req);
            }
        });
    match reader {
        Ok(_detached) => match rx.recv_timeout(deadline) {
            Ok(outcome) => outcome,
            // Deadline hit, or the reader thread died: either way the worker
            // must not wait any longer and the connection is on its own.
            Err(_) => BodyOutcome::TimedOut,
        },
        Err(err) => {
            // Thread spawn failure means the process is out of resources. The
            // failed closure is dropped with the request inside, tiny_http
            // answers it with its built-in 500, and the worker is freed
            // exactly like a deadline hit.
            report_server_fault(&format!(
                "saniwalens web: failed to spawn body reader thread: {err}"
            ));
            BodyOutcome::TimedOut
        }
    }
}

fn respond_request_timeout(req: tiny_http::Request) {
    let url = req.url();
    let path = url.split_once('?').map_or(url, |(p, _)| p);
    let mut resp = WebError::RequestTimeout {
        code: "body_read_timeout",
        message: "the request body was not sent in time".to_string(),
    }
    .into_response();
    apply_security_headers(&mut resp, is_api_path(path));
    respond_raw(req, resp);
}

fn handle_tiny_request(
    state: &Arc<WebState>,
    sse_threads: &Arc<Mutex<Vec<JoinHandle<()>>>>,
    req: tiny_http::Request,
) {
    // Job-event streams run on dedicated bounded threads, never on the normal
    // request workers: hand the request off and free this worker immediately.
    let sse_job = {
        let url = req.url();
        let (path, _) = url.split_once('?').unwrap_or((url, ""));
        (Method::parse(req.method().as_str()) == Method::Get)
            .then(|| job_events_path_suffix(path).map(str::to_owned))
            .flatten()
    };
    if let Some(job_id) = sse_job {
        handle_sse_request(state, sse_threads, req, &job_id);
        return;
    }

    match read_body_with_deadline(req, state.timeouts.body_read) {
        BodyOutcome::Complete {
            req,
            body,
            body_too_large,
        } => {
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
        BodyOutcome::ReadFailed { req } => {
            let url = req.url();
            let path = url.split_once('?').map_or(url, |(p, _)| p);
            let mut resp = WebError::BadRequest {
                code: "invalid_body",
                message: "failed to read request body".to_string(),
            }
            .into_response();
            apply_security_headers(&mut resp, is_api_path(path));
            respond_raw(req, resp);
        }
        // The worker is freed; the reader thread answers `408` if the body
        // shows up late, and drops the connection otherwise.
        BodyOutcome::TimedOut => {}
    }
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
    // The handoff claims the stream slot BEFORE registering the subscription,
    // so a full pool never leaves a subscriber registered, and an unknown job
    // never holds a slot (`JobManager::subscribe_sse` owns the order).
    let (history, rx, permit) = match state.jobs.subscribe_sse(job_id) {
        Ok(parts) => parts,
        Err(super::jobs::SseSubscribeError::UnknownJob) => {
            let mut resp = WebError::ResourceNotFound {
                code: "job_not_found",
                message: format!("unknown job '{job_id}'"),
            }
            .into_response();
            apply_security_headers(&mut resp, true);
            respond_raw(req, resp);
            return;
        }
        Err(super::jobs::SseSubscribeError::Busy) => {
            let mut resp = WebError::TooManyRequests {
                code: "sse_busy",
                message: "too many concurrent event streams; retry shortly".to_string(),
            }
            .into_response();
            apply_security_headers(&mut resp, true);
            respond_raw(req, resp);
            return;
        }
    };

    let shutdown = Arc::clone(&state.shutdown);
    let write_budget = state.timeouts.sse_write;
    match thread::Builder::new()
        .name(format!("saniwalens-web-sse-{job_id}"))
        .spawn(move || {
            let _permit = permit;
            stream_sse(req, history, rx, shutdown, write_budget);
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
            report_server_fault(&format!(
                "saniwalens web: failed to spawn SSE stream thread: {err}"
            ));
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
///
/// Every blocking write happens on a dedicated writer thread that owns the
/// connection; this producer thread only hands pre-encoded units to it within
/// [`WebTimeouts::sse_write`] per unit. A subscriber that stops draining backs
/// the writer up, the hand-off deadline fires, and the producer abandons the
/// stream — freeing its SSE slot instead of holding it forever. A quiet
/// stream (no frames to write) is never misread as a stall: the deadline is
/// per write, never per frame interval.
fn stream_sse(
    req: tiny_http::Request,
    history: Vec<JobEvent>,
    rx: mpsc::Receiver<JobEvent>,
    shutdown: Arc<AtomicBool>,
    write_budget: Duration,
) {
    let chunked = req.http_version() == &tiny_http::HTTPVersion(1, 1);
    let head = sse_head(chunked);
    let (unit_tx, unit_rx) = mpsc::sync_channel::<Vec<u8>>(SSE_WRITE_CHANNEL_BOUND);
    let spawned_writer = thread::Builder::new()
        .name("saniwalens-web-sse-write".to_string())
        .spawn(move || {
            let mut writer = req.into_writer();
            for unit in unit_rx {
                if writer
                    .write_all(&unit)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    return;
                }
            }
            // Dropping the writer releases the connection; `Connection: close`
            // (HTTP/1.0 framing) or the zero chunk (HTTP/1.1) already marked
            // the end of the stream.
        });
    if spawned_writer.is_err() {
        // Thread spawn failure means the process is out of resources; there
        // is no usable writer to answer with.
        report_server_fault("saniwalens web: failed to spawn SSE writer thread");
        return;
    }
    if !hand_off(&unit_tx, head.into_bytes(), write_budget) {
        return;
    }
    let mut source = SseEventSource::new(history, rx, shutdown);
    while let Some(frame) = source.next_frame() {
        // One hand-off per frame: the size prefix and terminator ride with
        // the frame so a flush lands exactly at frame boundaries.
        let unit = if chunked {
            format!("{:X}\r\n{frame}\r\n", frame.len())
        } else {
            frame
        };
        if !hand_off(&unit_tx, unit.into_bytes(), write_budget) {
            return;
        }
    }
    if chunked {
        let _ = hand_off(&unit_tx, b"0\r\n\r\n".to_vec(), write_budget);
    }
}

/// Hand one write unit to the stream writer within `budget`. `false` means
/// the writer did not drain in time — the reader stopped consuming — so the
/// caller abandons the stream and frees its SSE slot.
///
/// Polls [`SyncSender::try_send`]: `SyncSender::send_timeout` is still
/// unstable, and on a healthy stream the first `try_send` succeeds anyway, so
/// the poll interval only ever delays an already-stalled stream.
fn hand_off(tx: &mpsc::SyncSender<Vec<u8>>, unit: Vec<u8>, budget: Duration) -> bool {
    let started = Instant::now();
    let mut unit = unit;
    loop {
        match tx.try_send(unit) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Full(again)) => {
                if started.elapsed() >= budget {
                    return false;
                }
                thread::sleep(HAND_OFF_POLL_INTERVAL);
                unit = again;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
        }
    }
}

/// The raw HTTP head for an SSE stream. SSE bypasses `tiny_http::Response`,
/// but its security-header set still comes from the single source
/// [`apply_security_headers`] — this head never carries a hand copy, so a
/// future mandatory header reaches the stream automatically. On top of that
/// set it adds only SSE framing: the event-stream type, `X-Accel-Buffering`
/// so proxies do not buffer the stream away, chunked framing on HTTP/1.1,
/// and `Connection: close` to end the stream when the writer drops.
fn sse_head(chunked: bool) -> String {
    let mut resp = RawResponse::new(200, "text/event-stream", Vec::new());
    apply_security_headers(&mut resp, true);
    // The status line names the version the client spoke: HTTP/1.1 streams
    // frame by chunked encoding, HTTP/1.0 streams by connection close.
    let version = if chunked { "HTTP/1.1" } else { "HTTP/1.0" };
    let mut head = format!(
        "{version} 200 OK\r\nContent-Type: {}\r\n",
        resp.content_type
    );
    for (name, value) in resp.extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("X-Accel-Buffering: no\r\n");
    if chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    head
}

/// Validate one response header for the wire. `None` means tiny_http would
/// reject the name or value (non-ASCII or otherwise malformed bytes); the
/// caller must record every `None` instead of dropping it silently.
fn wire_header(name: &str, value: &str) -> Option<tiny_http::Header> {
    tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
}

/// The stderr record for a header that failed [`wire_header`]. A silently
/// missing security header is invisible from outside, so the drop is named.
fn dropped_header_message(name: &str) -> String {
    format!(
        "saniwalens web: dropped invalid response header {name:?} (malformed name or value bytes)"
    )
}

fn respond_raw(req: tiny_http::Request, raw: RawResponse) {
    let mut response = tiny_http::Response::from_data(raw.body)
        .with_status_code(tiny_http::StatusCode(raw.status));
    match wire_header("Content-Type", raw.content_type) {
        Some(hdr) => response.add_header(hdr),
        None => report_server_fault(&dropped_header_message("Content-Type")),
    }
    for (name, value) in raw.extra_headers {
        match wire_header(name, value.as_str()) {
            Some(hdr) => response.add_header(hdr),
            None => report_server_fault(&dropped_header_message(name)),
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
        timeouts: WebTimeouts::default(),
    };

    let handle = ServerHandle::spawn(config, args.port)?;

    // Install signal shutdown BEFORE printing the launch URL so a caller or
    // test signaling immediately after reading stderr exits cleanly with code 0.
    let signal_shutdown = Arc::clone(&handle.shutdown);
    ctrlc::set_handler(move || {
        signal_shutdown.store(true, Ordering::Release);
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

    /// PBI 2026-11-30-23: the SSE head must take its security-header set from
    /// the single source (`apply_security_headers`), never its own hand copy.
    /// The expectation below is derived from a `RawResponse` that went through
    /// the same application, so a future mandatory header lands in SSE heads
    /// automatically instead of only on JSON responses.
    #[test]
    fn sse_head_sources_security_headers_from_apply_security_headers() {
        let mut source = RawResponse::new(200, "text/event-stream", Vec::new());
        apply_security_headers(&mut source, true);

        let head = sse_head(true);
        for (name, value) in &source.extra_headers {
            assert!(
                head.contains(&format!("{name}: {value}\r\n")),
                "SSE head is missing the mandatory header {name}: {value}\n--- head ---\n{head}"
            );
        }
        // Framing: status line, event-stream type, chunked on HTTP/1.1 only.
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "head: {head}");
        assert!(
            head.contains("Content-Type: text/event-stream\r\n"),
            "head: {head}"
        );
        assert!(
            head.contains("Transfer-Encoding: chunked\r\n"),
            "head: {head}"
        );
        assert!(head.ends_with("\r\n\r\n"), "head must end cleanly: {head}");
        // Proxies must not buffer the stream away.
        assert!(head.contains("X-Accel-Buffering: no\r\n"), "head: {head}");

        let head_10 = sse_head(false);
        assert!(
            !head_10.contains("Transfer-Encoding"),
            "HTTP/1.0 streams close instead of chunking: {head_10}"
        );
        // The status line names the version the client spoke: an HTTP/1.0
        // stream must not answer with an HTTP/1.1 status line.
        assert!(
            head_10.starts_with("HTTP/1.0 200 OK\r\n"),
            "head: {head_10}"
        );
    }

    /// PBI 2026-11-30-23: a header tiny_http rejects must be recorded, not
    /// dropped silently — a silently missing CSP is invisible from outside.
    #[test]
    fn wire_header_validates_and_rejections_are_recorded_by_name() {
        let ok = wire_header("X-Saniwalens-Token", "abc123");
        assert!(ok.is_some(), "plain ASCII headers validate");

        // tiny_http rejects non-ASCII bytes in either part; the helper must
        // surface that as None so the caller can record the drop.
        assert!(wire_header("X-Header", "café").is_none());

        let message = dropped_header_message("Content-Security-Policy");
        assert!(
            message.contains("Content-Security-Policy"),
            "the record names the dropped header: {message}"
        );
        assert!(
            message.contains("dropped"),
            "the record says the header was dropped: {message}"
        );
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

    #[test]
    fn timeout_defaults_are_explicit_and_finite() {
        let timeouts = WebTimeouts::default();
        // Generous for local browsers posting at most 64 KiB, yet finite so a
        // stalled client resolves within bounded time.
        assert!(
            timeouts.body_read >= Duration::from_secs(5)
                && timeouts.body_read <= Duration::from_secs(60),
            "body read deadline must be explicit and bounded: {:?}",
            timeouts.body_read
        );
        assert!(
            timeouts.sse_write >= Duration::from_secs(1)
                && timeouts.sse_write <= Duration::from_secs(60),
            "SSE write deadline must be explicit and bounded: {:?}",
            timeouts.sse_write
        );
    }

    #[test]
    fn sse_hand_off_times_out_when_the_writer_is_backed_up() {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        tx.send(b"head".to_vec()).expect("first unit queued");

        // The writer is still busy with the first unit: the next hand-off
        // must time out (stall detected) instead of blocking forever.
        let started = Instant::now();
        assert!(!hand_off(&tx, b"frame".to_vec(), Duration::from_millis(50)));
        assert!(started.elapsed() >= Duration::from_millis(50));

        // Once the writer drains, the hand-off succeeds immediately.
        assert_eq!(rx.recv().expect("first unit"), b"head");
        let started = Instant::now();
        assert!(hand_off(&tx, b"frame".to_vec(), Duration::from_millis(50)));
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn body_read_deadline_frees_the_worker_and_answers_late_bodies_with_408() {
        let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind");
        let addr = server.server_addr().to_ip().expect("bound addr");
        let client = thread::spawn(move || {
            let mut stream = std::net::TcpStream::connect(addr).expect("connect");
            stream
                .write_all(
                    b"POST /api/x HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 8192\r\n\r\n",
                )
                .expect("write head");
            std::thread::sleep(Duration::from_millis(200));
            stream.write_all(&[b'a'; 8192]).expect("late body");
            let mut raw = Vec::new();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            let _ = stream.read_to_end(&mut raw);
            raw
        });
        // A Content-Length above 1024 yields the request before its body, so
        // the worker holds it while the body never arrives.
        let req = server.recv().expect("request with pending body");
        let started = Instant::now();
        let outcome = read_body_with_deadline(req, Duration::from_millis(100));
        assert_eq!(
            outcome.describe(),
            "timed_out",
            "a stalled body must hit the deadline"
        );
        assert!(
            started.elapsed() < Duration::from_millis(1000),
            "the worker must be freed by the deadline, not by the client"
        );
        let raw = client.join().expect("client finishes");
        let text = String::from_utf8_lossy(&raw);
        assert!(
            text.starts_with("HTTP/1.1 408"),
            "late body must be answered with 408: {text}"
        );
    }

    #[test]
    fn body_read_returns_complete_bodies_within_the_deadline() {
        let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind");
        let addr = server.server_addr().to_ip().expect("bound addr");
        let client = thread::spawn(move || {
            let mut stream = std::net::TcpStream::connect(addr).expect("connect");
            stream
                .write_all(
                    b"POST /api/x HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 8192\r\n\r\n",
                )
                .expect("write head");
            stream.write_all(&[b'b'; 8192]).expect("write body");
            let mut raw = Vec::new();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            let _ = stream.read_to_end(&mut raw);
            raw
        });
        let req = server.recv().expect("request");
        let outcome = read_body_with_deadline(req, Duration::from_secs(5));
        assert_eq!(outcome.describe(), "complete");
        let BodyOutcome::Complete {
            req,
            body,
            body_too_large,
        } = outcome
        else {
            unreachable!("described complete above");
        };
        assert_eq!(body, vec![b'b'; 8192]);
        assert!(!body_too_large);
        // The deadline read only consumes the body; tiny_http answers an
        // unanswered, dropped request with its built-in empty 500.
        drop(req);
        let raw = client.join().expect("client finishes");
        assert!(
            String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 500"),
            "expected tiny_http's unanswered-request close: {raw:?}"
        );
    }

    #[test]
    fn body_read_reports_oversized_bodies_without_reading_them() {
        let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind");
        let addr = server.server_addr().to_ip().expect("bound addr");
        let client = thread::spawn(move || {
            let mut stream = std::net::TcpStream::connect(addr).expect("connect");
            stream
                .write_all(
                    b"POST /api/x HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 999999\r\n\r\n",
                )
                .expect("write head");
            std::thread::sleep(Duration::from_millis(100));
        });
        let req = server.recv().expect("request");
        let started = Instant::now();
        let outcome = read_body_with_deadline(req, Duration::from_secs(5));
        assert_eq!(outcome.describe(), "complete");
        let BodyOutcome::Complete {
            body_too_large,
            body,
            ..
        } = outcome
        else {
            unreachable!("described complete above");
        };
        assert!(body_too_large);
        assert!(body.is_empty(), "no bytes of an oversized body are read");
        assert!(started.elapsed() < Duration::from_millis(1000));
        client.join().expect("client finishes");
    }
}
