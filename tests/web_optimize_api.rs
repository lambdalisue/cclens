//! Slice 4 Task 3 (RED → GREEN): HTTP wiring for the optimize workflow.
//!
//! `POST /api/optimize/briefing`, `POST /api/optimize/plan` (+ `GET
//! /api/optimize/plans/:job_id`), `POST /api/optimize/apply`, and `POST
//! /api/optimize/rollback` over real TCP sockets against synthetic fixtures
//! only. The advisor is a generated stub shell script (selected through the
//! test-only `SANIWALENS_WEB_PLAN_STUB` seam) whose stdout is a deterministic
//! sequence of opencode `--format json` text events, so every run exercises
//! the real `HeadlessRun` guard (kill/reap/timeout) without spawning a real
//! advisor.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use saniwalens::adapter::harness::Harness;
use saniwalens::core::optimize::AdvisorLanguage;
use saniwalens::core::optimize_apply::sha256_hex;
use saniwalens::session_env::{EnvRoots, LanguageSource};
use saniwalens::store::{IngestBatch, OpenMode, SessionMeta, Store};
use saniwalens::web::jobs::{JobEvent, JobKind, MAX_SSE_CONNECTIONS};
use saniwalens::web::{ServerHandle, WebStateConfig, WebTimeouts, default_analyze_hook};

mod common;
use common::ScratchDir;

/// Serializes every test that points the server at a stub advisor: the stub
/// path travels in a process-wide env var, so two such tests must not overlap.
#[cfg(unix)]
static STUB_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Test-only advisor override read by the plan worker: a stub executable run
/// through the real `HeadlessRun` guard instead of the harness binary.
#[cfg(unix)]
const STUB_ENV: &str = "SANIWALENS_WEB_PLAN_STUB";

#[cfg(unix)]
struct StubEnvGuard {
    previous: Option<std::ffi::OsString>,
}

#[cfg(unix)]
impl StubEnvGuard {
    fn set(path: &Path) -> Self {
        let previous = std::env::var_os(STUB_ENV);
        unsafe {
            std::env::set_var(STUB_ENV, path);
        }
        Self { previous }
    }
}

#[cfg(unix)]
impl Drop for StubEnvGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(STUB_ENV, value),
                None => std::env::remove_var(STUB_ENV),
            }
        }
    }
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|err| {
            panic!(
                "expected valid JSON body (status {}): {err}\nbody={}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

fn send_http(
    addr: SocketAddr,
    method: &str,
    target: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> HttpResponse {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .unwrap_or_else(|err| panic!("connect to {addr} failed: {err}"));
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set write timeout");

    let mut req = format!("{method} {target} HTTP/1.1\r\n");
    let has_host = extra_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
        req.push_str(&format!("Host: 127.0.0.1:{}\r\n", addr.port()));
    }
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() || method == "POST" {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("Connection: close\r\n\r\n");

    let mut payload = req.into_bytes();
    payload.extend_from_slice(body);
    stream.write_all(&payload).expect("write request");
    let _ = stream.flush();

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .unwrap_or_else(|err| panic!("read response from {addr} failed: {err}"));

    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> HttpResponse {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| {
            panic!(
                "missing HTTP header terminator in response:\n{}",
                String::from_utf8_lossy(raw)
            )
        });
    let head = std::str::from_utf8(&raw[..split]).expect("HTTP headers must be UTF-8");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("invalid status line: {status_line:?}"));

    let mut chunked = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("transfer-encoding")
            && val.trim().eq_ignore_ascii_case("chunked")
        {
            chunked = true;
        }
    }

    let body_raw = &raw[split + 4..];
    let body = if chunked {
        decode_chunked(body_raw)
    } else {
        body_raw.to_vec()
    };

    HttpResponse { status, body }
}

fn decode_chunked(mut input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&input[..pos])
            .expect("chunk size utf8")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .unwrap_or_else(|err| panic!("bad chunk size {size_str:?}: {err}"));
        input = &input[pos + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    out
}

/// One session rooted at a synthetic project dir, so the store's known
/// project roots resolve inside the scratch dir (never a real home).
fn seed_store_with_project(db_path: &Path, project_root: &Path) {
    seed_store_with_project_as(db_path, project_root, "opencode");
}

fn seed_store_with_project_as(db_path: &Path, project_root: &Path, harness: &str) {
    let mut store = Store::open(db_path, OpenMode::ReadWrite).unwrap();
    let meta = SessionMeta {
        id: "s1".to_string(),
        project: "repo".to_string(),
        slug: "repo".to_string(),
        root: project_root.display().to_string(),
        source_path: "/tmp/synthetic.jsonl".to_string(),
        sub_tokens: 0,
        sub_agent_count: 0,
        start: None,
    };
    store.ingest(IngestBatch::new(&meta, &[], &[])).unwrap();
    store
        .set_meta("analyzed_at", "2026-10-08T00:00:00+00:00")
        .unwrap();
    store.set_meta("harness", harness).unwrap();
}

fn test_config(
    dir: &Path,
    explicit_db: Option<PathBuf>,
    frozen: bool,
    default_harness: Harness,
) -> WebStateConfig {
    let state_home = dir.join("state");
    let config_home = dir.join("config");
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&config_home).unwrap();
    WebStateConfig {
        env_roots: EnvRoots {
            state_home: Some(state_home),
            config_home: Some(config_home),
        },
        home: Some(dir.display().to_string()),
        default_harness,
        config_db: None,
        explicit_db,
        frozen,
        initial_language: AdvisorLanguage::En,
        language_source: LanguageSource::Default,
        dev_assets_dir: None,
        analyze: default_analyze_hook(),
        now: Instant::now,
        timeouts: Default::default(),
    }
}

fn extract_exchange_code(url: &str) -> String {
    let (_, code) = url
        .split_once("#exchange=")
        .unwrap_or_else(|| panic!("missing #exchange= fragment in launch URL: {url}"));
    code.trim().to_string()
}

/// Bounded, non-panicking GET used to probe a server that may be stalled or
/// hold an open SSE stream: returns the response status parsed from whatever
/// arrived before the read timeout (`None` when nothing arrived).
fn try_get_status(
    addr: SocketAddr,
    target: &str,
    extra_headers: &[(&str, &str)],
    read_timeout: Duration,
) -> Option<u16> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(read_timeout)).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .ok()?;
    let mut req = format!(
        "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n",
        addr.port()
    );
    for (name, value) in extra_headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut raw = Vec::new();
    // An open SSE stream only ends in a read timeout; the bytes read so far
    // still carry the status line.
    let _ = stream.read_to_end(&mut raw);
    let head = std::str::from_utf8(&raw).ok()?;
    let status_line = head.split("\r\n").next()?;
    status_line.split_whitespace().nth(1)?.parse().ok()
}

/// Open one SSE stream and never read a byte of it: the raw subscriber that
/// stalls the server-side stream writer once frames flow.
fn open_sse_no_read(addr: SocketAddr, token: &str, job_id: &str) -> TcpStream {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .expect("connect stalled SSE reader");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set write timeout");
    let req = format!(
        "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Saniwalens-Token: {token}\r\n\r\n",
        addr.port()
    );
    stream.write_all(req.as_bytes()).expect("write SSE request");
    let _ = stream.flush();
    stream
}

fn exchange_token(addr: SocketAddr, launch_url: &str) -> String {
    let code = extract_exchange_code(launch_url);
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let body = serde_json::to_vec(&serde_json::json!({ "code": code })).unwrap();
    let resp = send_http(
        addr,
        "POST",
        "/api/auth/exchange",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        &body,
    );
    assert_eq!(resp.status, 200, "exchange failed");
    resp.json()["token"].as_str().expect("token").to_string()
}

fn post_optimize(
    addr: SocketAddr,
    token: &str,
    path: &str,
    body: &serde_json::Value,
) -> HttpResponse {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let raw = serde_json::to_vec(body).unwrap();
    send_http(
        addr,
        "POST",
        path,
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", token),
            ("Content-Type", "application/json"),
        ],
        &raw,
    )
}

/// Read one job's SSE stream to its terminal frame; returns the terminal
/// event name (`done` / `error`) and its parsed `data` payload.
#[cfg(unix)]
fn read_sse_terminal(addr: SocketAddr, token: &str, job_id: &str) -> (String, serde_json::Value) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let req = format!(
        "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Saniwalens-Token: {token}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let _ = stream.flush();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let resp = parse_http_response(&raw);
    assert_eq!(resp.status, 200, "SSE stream failed: {resp:?}");
    let text = String::from_utf8(resp.body).expect("SSE frames are UTF-8");
    let mut terminal = None;
    for frame in text.split("\n\n") {
        let mut event = None;
        let mut data = None;
        for line in frame.lines() {
            if let Some(name) = line.strip_prefix("event: ") {
                event = Some(name.trim().to_string());
            } else if let Some(payload) = line.strip_prefix("data: ") {
                data = Some(payload.trim().to_string());
            }
        }
        if let (Some(event), Some(data)) = (event, data) {
            assert!(
                event == "started" || event == "progress" || event == "done" || event == "error",
                "unexpected SSE event: {event}"
            );
            if event == "done" || event == "error" {
                let value: serde_json::Value = serde_json::from_str(&data).unwrap();
                terminal = Some((event, value));
            }
        }
    }
    terminal.unwrap_or_else(|| panic!("SSE stream ended without a terminal event:\n{text}"))
}

/// A deterministic stub advisor: prints each line of `plan_text` as an
/// opencode text event, records its pid, and exits 0. The plan lines are
/// test-controlled (no single quotes), so shell quoting stays safe.
#[cfg(unix)]
fn write_success_stub(dir: &Path, name: &str, plan_text: &str, pid_file: &Path) -> PathBuf {
    assert!(
        !plan_text.contains('\''),
        "stub plan text must avoid single quotes"
    );
    let path = dir.join(name);
    let mut script = format!(
        "#!/bin/sh\necho $$ > \"{}\"\nwhile IFS= read -r line; do\n  printf '{{\"type\":\"text\",\"timestamp\":1,\"sessionID\":\"stub\",\"part\":{{\"id\":\"p\",\"type\":\"text\",\"text\":\"%s\"}}}}\\n' \"$line\"\ndone <<'STUB_PLAN_EOF'\n",
        pid_file.display()
    );
    script.push_str(plan_text);
    if !plan_text.ends_with('\n') {
        script.push('\n');
    }
    script.push_str("STUB_PLAN_EOF\n");
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    path
}

#[cfg(unix)]
fn write_exit_stub(dir: &Path, name: &str, pid_file: &Path, status: i32) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho $$ > \"{}\"\nprintf 'boom\\n'\nexit {status}\n",
            pid_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    path
}

#[cfg(unix)]
fn strict_block(path: &Path, before: &str, after: &str) -> String {
    format!(
        "Consider slimming the config.\n\n### change {}\nsha-before: {}\n--- before\n{}--- after\n{}--- end\n",
        path.display(),
        sha256_hex(before.as_bytes()),
        before,
        after
    )
}

/// A stub advisor that streams only tool-use lines and exits 0 — the real
/// shape of the 2026-11-30 incident: the advisor ran tools and never spoke,
/// so the plan run ends `empty_plan` with events but no text.
#[cfg(unix)]
fn write_tool_only_stub(dir: &Path, name: &str, tools: &[&str], pid_file: &Path) -> PathBuf {
    let path = dir.join(name);
    let mut script = format!("#!/bin/sh\necho $$ > \"{}\"\n", pid_file.display());
    for tool in tools {
        script.push_str(&format!(
            "printf '{{\"type\":\"tool_use\",\"part\":{{\"type\":\"tool\",\"tool\":\"{tool}\"}}}}\\n'\n"
        ));
    }
    std::fs::write(&path, script).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    path
}

/// A stub advisor that first emits two tool-use lines (the terminal's
/// `→ read` / `→ shell` markers) and then the plan text, so the plan run's
/// SSE tail can be asserted frame by frame.
#[cfg(unix)]
fn write_progress_stub(dir: &Path, name: &str, plan_text: &str, pid_file: &Path) -> PathBuf {
    assert!(
        !plan_text.contains('\''),
        "stub plan text must avoid single quotes"
    );
    let path = dir.join(name);
    let mut script = format!(
        "#!/bin/sh\necho $$ > \"{}\"\nprintf '{{\"type\":\"tool_use\",\"part\":{{\"type\":\"tool\",\"tool\":\"read\"}}}}\\n'\nprintf '{{\"type\":\"tool_use\",\"part\":{{\"type\":\"tool\",\"tool\":\"shell\"}}}}\\n'\nwhile IFS= read -r line; do\n  printf '{{\"type\":\"text\",\"timestamp\":1,\"sessionID\":\"stub\",\"part\":{{\"id\":\"p\",\"type\":\"text\",\"text\":\"%s\"}}}}\\n' \"$line\"\ndone <<'STUB_PLAN_EOF'\n",
        pid_file.display()
    );
    script.push_str(plan_text);
    if !plan_text.ends_with('\n') {
        script.push('\n');
    }
    script.push_str("STUB_PLAN_EOF\n");
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    path
}

/// Read every SSE frame of a plan job in order, without constraining the
/// event names, so progress lines can be asserted ahead of the terminal one.
#[cfg(unix)]
fn read_sse_all(addr: SocketAddr, token: &str, job_id: &str) -> Vec<(String, String)> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let req = format!(
        "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Saniwalens-Token: {token}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let _ = stream.flush();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let resp = parse_http_response(&raw);
    assert_eq!(resp.status, 200, "SSE stream failed: {resp:?}");
    let text = String::from_utf8(resp.body).expect("SSE frames are UTF-8");
    let mut frames = Vec::new();
    for frame in text.split("\n\n") {
        let mut event = None;
        let mut data = None;
        for line in frame.lines() {
            if let Some(name) = line.strip_prefix("event: ") {
                event = Some(name.trim().to_string());
            } else if let Some(payload) = line.strip_prefix("data: ") {
                data = Some(payload.trim().to_string());
            }
        }
        if let (Some(event), Some(data)) = (event, data) {
            frames.push((event, data));
        }
    }
    assert!(!frames.is_empty(), "SSE stream ended without any frame");
    frames
}

#[cfg(unix)]
fn pid_is_dead(pid_file: &Path) -> bool {
    let pid = std::fs::read_to_string(pid_file)
        .expect("stub wrote its pid")
        .trim()
        .to_string();
    // A zombie still answers `kill -0`; ESRCH failure proves wait() reaped it.
    !std::process::Command::new("kill")
        .args(["-0", &pid])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("kill -0 runs")
        .success()
}

#[test]
fn briefing_returns_core_identical_body_mode_and_cli_command() {
    let dir = ScratchDir::new("saniwalens-web-opt", "briefing");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    // Headless harness: mode + CLI command name the harness and subcommand.
    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let body = resp.json();
    assert_eq!(body["harness"], "opencode");
    assert_eq!(body["mode"], "headless");
    assert!(
        body["briefing"]
            .as_str()
            .unwrap()
            .contains("# saniwalens analysis"),
        "{body}"
    );
    let cmd = body["cli_command"].as_str().unwrap();
    assert!(cmd.contains("saniwalens optimize"), "{cmd}");
    assert!(cmd.contains("opencode"), "{cmd}");

    // Interactive harness: same endpoint on a claude-locked server reports
    // the interactive mode. (A second server because --db locks the harness.)
    let claude_db = dir.join("claude.db");
    seed_store_with_project_as(&claude_db, &project, "claude");
    let claude_handle = ServerHandle::spawn(
        test_config(&dir, Some(claude_db), false, Harness::Claude),
        0,
    )
    .unwrap();
    let claude_url = claude_handle.issue_launch_url().unwrap();
    let claude_token = exchange_token(claude_handle.addr(), &claude_url);
    let resp = post_optimize(
        claude_handle.addr(),
        &claude_token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "claude" }),
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.json()["mode"], "interactive");
    claude_handle.shutdown();

    handle.shutdown();
}

#[test]
fn interactive_plan_is_409_with_reason_and_alternatives() {
    let dir = ScratchDir::new("saniwalens-web-opt", "interactive409");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Claude), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "claude" }),
    );
    assert_eq!(resp.status, 409, "{}", String::from_utf8_lossy(&resp.body));
    let body = resp.json();
    assert_eq!(body["error"]["code"], "interactive_harness");
    assert!(
        body["alternatives"]["cli_command"]
            .as_str()
            .unwrap()
            .contains("saniwalens optimize"),
        "{body}"
    );

    handle.shutdown();
}

#[test]
fn briefing_cli_command_quotes_a_metachar_scope() {
    // The clipboard is the one route a rendered command takes into the
    // user's shell: a transcript-sourced project slug may carry shell
    // metacharacters, so the server's repro command quotes the scope the
    // same way it quotes the directives — and leaves a plain slug bare.
    let dir = ScratchDir::new("saniwalens-web-opt", "briefing-scope-quote");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode", "scope": "project:x;y" }),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let cmd = resp.json()["cli_command"].as_str().unwrap().to_string();
    assert!(
        cmd.contains("--scope 'project:x;y'"),
        "a metachar scope must be single-quoted: {cmd}"
    );

    let plain = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode", "scope": "project:my-repo" }),
    );
    assert_eq!(plain.status, 200);
    let plain_cmd = plain.json()["cli_command"].as_str().unwrap().to_string();
    assert!(
        plain_cmd.contains("--scope project:my-repo"),
        "a plain scope stays bare: {plain_cmd}"
    );
    assert!(!plain_cmd.contains('\''), "no stray quotes: {plain_cmd}");

    handle.shutdown();
}

#[test]
fn interactive_refusal_quotes_a_metachar_scope_in_its_alternatives() {
    // The 409's CLI alternative is the same paste-safe command, so the
    // interactive route quotes the scope through the same rule.
    let dir = ScratchDir::new("saniwalens-web-opt", "interactive-scope-quote");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project_as(&db, &project, "claude");

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Claude), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "claude", "scope": "project:x;y" }),
    );
    assert_eq!(resp.status, 409, "{}", String::from_utf8_lossy(&resp.body));
    let cmd = resp.json()["alternatives"]["cli_command"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        cmd.contains("--scope 'project:x;y'"),
        "the alternative command must quote the scope: {cmd}"
    );

    handle.shutdown();
}

#[test]
fn frozen_rejects_plan_apply_rollback_but_allows_briefing() {
    let dir = ScratchDir::new("saniwalens-web-opt", "frozen");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), true, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    // Read-only preview stays available under --frozen.
    let briefing = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(briefing.status, 200);

    for (path, body) in [
        (
            "/api/optimize/plan",
            serde_json::json!({ "harness": "opencode" }),
        ),
        ("/api/optimize/apply", serde_json::json!({ "items": [] })),
        (
            "/api/optimize/rollback",
            serde_json::json!({ "generation": "/tmp/nope" }),
        ),
    ] {
        let resp = post_optimize(handle.addr(), &token, path, &body);
        assert_eq!(
            resp.status,
            409,
            "{path}: {}",
            String::from_utf8_lossy(&resp.body)
        );
        assert_eq!(resp.json()["error"]["code"], "frozen_mode", "{path}");
    }

    handle.shutdown();
}

#[test]
fn apply_rejects_outside_root_with_403_and_touches_nothing() {
    let dir = ScratchDir::new("saniwalens-web-opt", "allowlist403");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let inside = dir.join("config").join("opencode").join("opencode.json");
    std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
    std::fs::write(&inside, "before\n").unwrap();
    let outside = dir.join("elsewhere").join("authorized_keys");

    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/apply",
        &serde_json::json!({
            "harness": "opencode",
            "items": [
                {
                    "path": inside.display().to_string(),
                    "expected_sha256": sha256_hex(b"before\n"),
                    "new_body": "after\n",
                },
                {
                    "path": outside.display().to_string(),
                    "expected_sha256": sha256_hex(b""),
                    "new_body": "pwned\n",
                },
            ],
        }),
    );
    assert_eq!(resp.status, 403, "{}", String::from_utf8_lossy(&resp.body));
    assert!(
        resp.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not_allowed"),
        "{}",
        String::from_utf8_lossy(&resp.body)
    );
    assert_eq!(std::fs::read(&inside).unwrap(), b"before\n");
    assert!(!outside.exists(), "the outsider is never created");

    handle.shutdown();
}

#[test]
fn apply_rejects_toctou_mismatch_with_409_and_touches_nothing() {
    let dir = ScratchDir::new("saniwalens-web-opt", "toctou409");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let target = dir.join("config").join("opencode").join("opencode.json");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "before\n").unwrap();
    let stale_hash = sha256_hex(b"before\n");
    // External edit lands between preview and apply.
    std::fs::write(&target, "tampered\n").unwrap();

    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/apply",
        &serde_json::json!({
            "harness": "opencode",
            "items": [
                {
                    "path": target.display().to_string(),
                    "expected_sha256": stale_hash,
                    "new_body": "after\n",
                },
            ],
        }),
    );
    assert_eq!(resp.status, 409, "{}", String::from_utf8_lossy(&resp.body));
    assert_eq!(resp.json()["error"]["code"], "file_changed_since_preview");
    assert_eq!(std::fs::read(&target).unwrap(), b"tampered\n");

    handle.shutdown();
}

/// Briefing → plan (SSE to `done`) → apply → backup → rollback, one pass,
/// with the stub child provably reaped afterwards.
// The stub advisor is a POSIX shell script, so the run itself is unix-only;
// the API surface it drives is covered platform-independently elsewhere.
#[cfg(unix)]
#[test]
fn full_flow_briefing_plan_sse_apply_rollback() {
    let _stub_guard = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = ScratchDir::new("saniwalens-web-opt", "fullflow");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let target = dir.join("config").join("opencode").join("opencode.json");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "before\n").unwrap();

    let plan_text = strict_block(&target, "before\n", "after\n");
    let pid_file = dir.join("stub.pid");
    let stub = write_success_stub(&dir, "stub-advisor.sh", &plan_text, &pid_file);
    let _stub_env = StubEnvGuard::set(&stub);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    // 1. Briefing previews the work.
    let briefing = post_optimize(
        addr,
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(briefing.status, 200);

    // 2. Plan runs in the background; SSE ends with `done`.
    let plan = post_optimize(
        addr,
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(plan.status, 202, "{}", String::from_utf8_lossy(&plan.body));
    let job_id = plan.json()["job_id"].as_str().unwrap().to_string();
    let (event, _data) = read_sse_terminal(addr, &token, &job_id);
    assert_eq!(event, "done");

    // 3. The parsed plan carries the structured change with its diff.
    let got = send_http(
        addr,
        "GET",
        &format!("/api/optimize/plans/{job_id}"),
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(got.status, 200, "{}", String::from_utf8_lossy(&got.body));
    let plan_json = got.json();
    assert_eq!(plan_json["applicable"].as_array().unwrap().len(), 1);
    let item = &plan_json["applicable"][0];
    assert_eq!(item["path"], target.display().to_string());
    assert_eq!(item["expected_sha256"], sha256_hex(b"before\n"));
    assert!(item["before_text"].as_str().unwrap().contains("before"));
    assert!(item["after_text"].as_str().unwrap().contains("after"));

    // 4. Apply writes only the selected item and names its backup generation.
    let applied = post_optimize(
        addr,
        &token,
        "/api/optimize/apply",
        &serde_json::json!({
            "harness": "opencode",
            "items": [
                {
                    "path": item["path"],
                    "expected_sha256": item["expected_sha256"],
                    "new_body": item["after_text"],
                },
            ],
        }),
    );
    assert_eq!(
        applied.status,
        200,
        "{}",
        String::from_utf8_lossy(&applied.body)
    );
    let applied_json = applied.json();
    assert_eq!(std::fs::read(&target).unwrap(), b"after\n");
    let generation = applied_json["generation"].as_str().unwrap().to_string();
    assert!(Path::new(&generation).is_dir(), "{applied_json}");

    // 5. Rollback restores the pre-apply bytes exactly.
    let rolled = post_optimize(
        addr,
        &token,
        "/api/optimize/rollback",
        &serde_json::json!({ "harness": "opencode", "generation": generation }),
    );
    assert_eq!(
        rolled.status,
        200,
        "{}",
        String::from_utf8_lossy(&rolled.body)
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"before\n");

    // 6. The stub child was reaped, not left as a zombie.
    assert!(pid_is_dead(&pid_file), "stub child survived the run");

    handle.shutdown();
}

/// A successful web plan run is hygienic: the raw run log (which may echo
/// secrets) is gone from temp once the plan file carries the content, and the
/// run never rewrites the process environment — the keep decision travels as
/// a run parameter, not a global env write racing concurrent readers.
#[cfg(unix)]
#[test]
fn a_successful_web_plan_run_leaves_no_raw_log_and_no_env_write() {
    let _stub_guard = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = ScratchDir::new("saniwalens-web-opt", "log-hygiene");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let target = dir.join("config").join("opencode").join("opencode.json");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "before\n").unwrap();

    let plan_text = strict_block(&target, "before\n", "after\n");
    let pid_file = dir.join("stub.pid");
    let stub = write_success_stub(&dir, "stub-advisor.sh", &plan_text, &pid_file);
    let _stub_env = StubEnvGuard::set(&stub);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let plan = post_optimize(
        addr,
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(plan.status, 202, "{}", String::from_utf8_lossy(&plan.body));
    let job_id = plan.json()["job_id"].as_str().unwrap().to_string();
    let (event, _data) = read_sse_terminal(addr, &token, &job_id);
    assert_eq!(event, "done");

    let prefix = format!("saniwalens-run-{}-", std::process::id());
    let leftover: Vec<String> = std::env::temp_dir()
        .read_dir()
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    assert!(leftover.is_empty(), "raw run logs survived: {leftover:?}");
    assert!(
        std::env::var_os("SANIWALENS_KEEP_RUN_LOG").is_none(),
        "the plan worker rewrote the process environment"
    );

    handle.shutdown();
}

#[cfg(unix)]
#[test]
fn plan_streams_progress_lines_before_done() {
    let _stub_guard = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = ScratchDir::new("saniwalens-web-opt", "plan-progress");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let target = dir.join("config").join("opencode").join("opencode.json");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "before\n").unwrap();

    let plan_text = strict_block(&target, "before\n", "after\n");
    let pid_file = dir.join("stub.pid");
    let stub = write_progress_stub(&dir, "progress-advisor.sh", &plan_text, &pid_file);
    let _stub_env = StubEnvGuard::set(&stub);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let plan = post_optimize(
        addr,
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(plan.status, 202, "{}", String::from_utf8_lossy(&plan.body));
    let job_id = plan.json()["job_id"].as_str().unwrap().to_string();

    let frames = read_sse_all(addr, &token, &job_id);
    assert_eq!(frames[0].0, "started");
    assert_eq!(frames.last().expect("frames").0, "done");
    // The plan terminal names its kind: a plan `done` is not an analyze
    // result, so no consumer may render its zeroed stats as "N sessions
    // analyzed".
    let (terminal_event, terminal_data) = frames.last().expect("frames");
    let terminal: serde_json::Value = serde_json::from_str(terminal_data).unwrap();
    assert_eq!(terminal_event, "done");
    assert_eq!(terminal["kind"], "plan");
    let progress: Vec<&(String, String)> = frames
        .iter()
        .filter(|(event, _)| event == "progress")
        .collect();
    assert!(
        !progress.is_empty(),
        "no progress frames streamed: {frames:?}"
    );
    let texts: Vec<String> = progress
        .iter()
        .map(|(_, data)| {
            serde_json::from_str::<serde_json::Value>(data).expect("progress data is JSON")["text"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    assert!(
        texts.iter().any(|text| text.contains("read")),
        "progress tail names no tool: {texts:?}"
    );
    for (_, data) in &progress {
        let value: serde_json::Value = serde_json::from_str(data).unwrap();
        assert_eq!(value["job_id"], job_id);
        assert_eq!(value["harness"], "opencode");
    }

    // The plan still extracts after the progress burst.
    let got = send_http(
        addr,
        "GET",
        &format!("/api/optimize/plans/{job_id}"),
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(got.status, 200, "{}", String::from_utf8_lossy(&got.body));

    handle.shutdown();
}

#[cfg(unix)]
#[test]
fn an_empty_plan_error_frame_carries_event_stats() {
    let _stub_guard = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = ScratchDir::new("saniwalens-web-opt", "empty-plan-stats");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let pid_file = dir.join("stub.pid");
    let stub = write_tool_only_stub(
        &dir,
        "silent-advisor.sh",
        &["read", "shell", "read"],
        &pid_file,
    );
    let _stub_env = StubEnvGuard::set(&stub);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let plan = post_optimize(
        addr,
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(plan.status, 202, "{}", String::from_utf8_lossy(&plan.body));
    let job_id = plan.json()["job_id"].as_str().unwrap().to_string();
    // The tool-only stub streams progress frames, so read them all and take
    // the terminal one.
    let frames = read_sse_all(addr, &token, &job_id);
    let (event, data) = frames.last().expect("frames").clone();
    let data: serde_json::Value = serde_json::from_str(&data).expect("terminal data is JSON");
    assert_eq!(event, "error");
    assert_eq!(data["code"], "empty_plan");
    assert_eq!(data["kind"], "plan");
    // The incident's diagnostic, on the frame: 3 streamed events, all
    // progress, zero text — "the advisor ran tools and never spoke", not
    // "the pipe was empty".
    assert_eq!(data["stats"]["events"], 3);
    assert_eq!(data["stats"]["text_events"], 0);
    assert_eq!(data["stats"]["by_kind"]["progress"], 3);
    assert_eq!(data["stats"]["by_kind"]["text"], 0);
    assert_eq!(data["stats"]["by_kind"]["silent"], 0);
    // The stats are counts only: no scratch path may ride the frame.
    let raw = data.to_string();
    assert!(!raw.contains('/') && !raw.contains('\\'), "{raw}");

    // No plan file was written for the failed run.
    let got = send_http(
        addr,
        "GET",
        &format!("/api/optimize/plans/{job_id}"),
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(got.status, 404);

    handle.shutdown();
}

#[cfg(unix)]
#[test]
fn advisor_failure_is_a_structured_sse_error_and_no_plan() {
    let _stub_guard = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = ScratchDir::new("saniwalens-web-opt", "advisor-fail");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let pid_file = dir.join("stub.pid");
    let stub = write_exit_stub(&dir, "fail-advisor.sh", &pid_file, 3);
    let _stub_env = StubEnvGuard::set(&stub);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let plan = post_optimize(
        addr,
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(plan.status, 202);
    let job_id = plan.json()["job_id"].as_str().unwrap().to_string();
    let (event, data) = read_sse_terminal(addr, &token, &job_id);
    assert_eq!(event, "error");
    assert_eq!(data["code"], "advisor_failed");
    // Only `empty_plan` carries event stats; every other failure keeps the
    // plain shape.
    assert!(data.get("stats").is_none(), "{data}");
    assert!(pid_is_dead(&pid_file), "failed stub child was not reaped");

    let got = send_http(
        addr,
        "GET",
        &format!("/api/optimize/plans/{job_id}"),
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(got.status, 404);

    handle.shutdown();
}

#[test]
fn apply_dry_run_validates_without_writing() {
    let dir = ScratchDir::new("saniwalens-web-opt", "dryrun");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let target = dir.join("config").join("opencode").join("opencode.json");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "before\n").unwrap();

    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/apply",
        &serde_json::json!({
            "harness": "opencode",
            "dry_run": true,
            "items": [
                {
                    "path": target.display().to_string(),
                    "expected_sha256": sha256_hex(b"before\n"),
                    "new_body": "after\n",
                },
            ],
        }),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    assert_eq!(resp.json()["dry_run"], true);
    assert_eq!(std::fs::read(&target).unwrap(), b"before\n");

    handle.shutdown();
}

#[test]
fn rollback_refuses_external_edit_without_confirm_and_restores_with_it() {
    let dir = ScratchDir::new("saniwalens-web-opt", "rollback-confirm");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let target = dir.join("config").join("opencode").join("opencode.json");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "before\n").unwrap();

    let applied = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/apply",
        &serde_json::json!({
            "harness": "opencode",
            "items": [
                {
                    "path": target.display().to_string(),
                    "expected_sha256": sha256_hex(b"before\n"),
                    "new_body": "after\n",
                },
            ],
        }),
    );
    assert_eq!(applied.status, 200);
    let generation = applied.json()["generation"].as_str().unwrap().to_string();

    // Someone else edits the file after the apply.
    std::fs::write(&target, "external edit\n").unwrap();

    let refused = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/rollback",
        &serde_json::json!({ "harness": "opencode", "generation": generation }),
    );
    assert_eq!(
        refused.status,
        409,
        "{}",
        String::from_utf8_lossy(&refused.body)
    );
    assert_eq!(refused.json()["error"]["code"], "externally_modified");
    assert_eq!(std::fs::read(&target).unwrap(), b"external edit\n");

    let restored = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/rollback",
        &serde_json::json!({
            "harness": "opencode",
            "generation": generation,
            "confirm_external": true,
        }),
    );
    assert_eq!(
        restored.status,
        200,
        "{}",
        String::from_utf8_lossy(&restored.body)
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"before\n");

    // Unknown generations and generations outside the backups root are refused.
    let missing = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/rollback",
        &serde_json::json!({
            "harness": "opencode",
            "generation": dir.join("state").join("saniwalens").join("backups").join("no-such-gen").display().to_string(),
        }),
    );
    assert_eq!(missing.status, 404);

    // The boundary refusal (403) needs a path that is a real directory on
    // every platform but outside the backups root; `/tmp` does not exist on
    // Windows, where the friendlier 404 would win the ordering instead.
    let escape = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/rollback",
        &serde_json::json!({
            "harness": "opencode",
            "generation": std::env::temp_dir().display().to_string()
        }),
    );
    assert_eq!(escape.status, 403);

    handle.shutdown();
}

#[cfg(unix)]
#[test]
fn server_shutdown_does_not_hang_on_a_running_plan() {
    let _stub_guard = STUB_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = ScratchDir::new("saniwalens-web-opt", "shutdown");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    // A long-running stub that records its pid: shutdown must kill and reap
    // it (no zombie, `wait()` consumed), not merely return while it runs on.
    let pid_file = dir.join("stub.pid");
    let slow = dir.join("slow-advisor.sh");
    std::fs::write(
        &slow,
        format!(
            "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
            pid_file.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&slow).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&slow, perms).unwrap();
    }
    let _stub_env = StubEnvGuard::set(&slow);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let plan = post_optimize(
        addr,
        &token,
        "/api/optimize/plan",
        &serde_json::json!({ "harness": "opencode" }),
    );
    assert_eq!(plan.status, 202);

    // Wait until the worker actually spawned the stub before shutting down:
    // otherwise the reap assertion would race the spawn.
    let spawned = Instant::now();
    while !pid_file.exists() {
        assert!(
            spawned.elapsed() < Duration::from_secs(10),
            "the plan worker never spawned the stub advisor"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let started = Instant::now();
    handle.shutdown();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "shutdown hung on a running plan: {elapsed:?}"
    );
    assert!(
        pid_is_dead(&pid_file),
        "shutdown left the stub child alive or as a zombie"
    );
}

#[test]
fn optimize_post_endpoints_require_origin_and_token() {
    let dir = ScratchDir::new("saniwalens-web-opt", "guards");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &dir.join("work").join("repo"));

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let addr = handle.addr();
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let body = serde_json::to_vec(&serde_json::json!({ "harness": "opencode" })).unwrap();

    // Missing Origin on a POST is 403 even with a valid token; missing token is 401.
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/optimize/briefing",
            &[("X-Saniwalens-Token", &token)],
            &body,
        )
        .status,
        403
    );
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/optimize/briefing",
            &[("Origin", &origin)],
            &body
        )
        .status,
        401
    );
    // GET on a POST-only route is 405.
    assert_eq!(
        send_http(
            addr,
            "GET",
            "/api/optimize/briefing",
            &[("X-Saniwalens-Token", &token)],
            &[]
        )
        .status,
        405
    );
    let _ = (Ipv4Addr::LOCALHOST, origin);

    handle.shutdown();
}

#[test]
fn briefing_carries_user_directives_and_rejects_overflow() {
    let dir = ScratchDir::new("saniwalens-web-opt", "directives");
    let project = dir.join("work").join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &project);

    let handle =
        ServerHandle::spawn(test_config(&dir, Some(db), false, Harness::Opencode), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({
            "harness": "opencode",
            "directives": ["skills look unused but must stay enabled"],
        }),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let body = resp.json();
    assert!(
        body["briefing"]
            .as_str()
            .unwrap()
            .contains("## User directives"),
        "{body}"
    );
    assert!(
        body["briefing"]
            .as_str()
            .unwrap()
            .contains("skills look unused but must stay enabled"),
        "{body}"
    );
    assert!(
        body["cli_command"]
            .as_str()
            .unwrap()
            .contains("--directive"),
        "{body}"
    );

    let too_many: Vec<String> = (0..21).map(|i| format!("note {i}")).collect();
    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode", "directives": too_many }),
    );
    assert_eq!(resp.status, 400, "{}", String::from_utf8_lossy(&resp.body));

    // The one directive limit is core's DIRECTIVE_MAX_CHARS, and the error
    // names the true limit: exactly 500 characters is accepted, one over is
    // refused with "500" — never the old 2000 facade, under which a note was
    // accepted and then silently cut.
    let at_limit = "x".repeat(500);
    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode", "directives": [at_limit] }),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    assert!(
        resp.json()["briefing"]
            .as_str()
            .unwrap()
            .contains(&at_limit)
    );

    let over_limit = "y".repeat(501);
    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode", "directives": [over_limit] }),
    );
    assert_eq!(resp.status, 400, "{}", String::from_utf8_lossy(&resp.body));
    let body = String::from_utf8_lossy(&resp.body);
    assert!(body.contains("directive_too_long"), "{body}");
    assert!(body.contains("500"), "{body}");

    // The limit binds the whitespace-collapsed form: a long raw input whose
    // words fold under 500 characters is accepted and travels uncut.
    let padded = "word ".repeat(100); // 500 raw chars, 499 collapsed
    let expected = "word".to_string() + &" word".repeat(99);
    let resp = post_optimize(
        handle.addr(),
        &token,
        "/api/optimize/briefing",
        &serde_json::json!({ "harness": "opencode", "directives": [padded] }),
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let briefing = resp.json()["briefing"].as_str().unwrap().to_string();
    assert!(
        briefing.contains(&expected),
        "the folded note arrives whole: {briefing}"
    );

    handle.shutdown();
}

/// PBI 11: headers-only clients must not pin the worker pool. All four
/// workers stall on declared-but-unsent large bodies (a Content-Length above
/// 1024 is read by the worker, smaller ones are buffered inside tiny_http)
/// while the queue fills, and with the old unbounded read the accept loop
/// itself then blocks on the full queue. A normal request must still be
/// answered within a bounded time once the injected read deadline frees the
/// workers.
#[test]
fn stalled_body_clients_do_not_starve_other_requests() {
    let dir = ScratchDir::new("saniwalens-web-opt", "stall-body");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &dir.join("work").join("repo"));

    let mut config = test_config(&dir, Some(db), false, Harness::Opencode);
    config.timeouts = WebTimeouts {
        body_read: Duration::from_millis(200),
        ..Default::default()
    };
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();

    // Fill every worker and the whole queue with headers-only clients.
    let mut stalled = Vec::new();
    for _ in 0..(4 + 16) {
        let mut stream =
            TcpStream::connect_timeout(&addr, Duration::from_secs(5)).expect("connect staller");
        let head = format!(
            "POST /api/auth/exchange HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 65536\r\n\r\n",
            addr.port()
        );
        stream.write_all(head.as_bytes()).expect("write head");
        let _ = stream.flush();
        stalled.push(stream);
        std::thread::sleep(Duration::from_millis(10));
    }

    let started = Instant::now();
    let mut answered = None;
    while started.elapsed() < Duration::from_secs(10) {
        if let Some(status) = try_get_status(addr, "/", &[], Duration::from_secs(2)) {
            answered = Some(status);
            break;
        }
    }
    assert_eq!(
        answered,
        Some(200),
        "server never answered a normal request while stalled clients existed"
    );
    handle.shutdown();
}

/// PBI 11: SSE readers that never drain must not hold stream slots forever
/// once frames flow: the per-write handoff deadline abandons the stalled
/// streams and frees the slots for the next subscriber.
#[test]
fn stalled_sse_readers_release_stream_slots() {
    let dir = ScratchDir::new("saniwalens-web-opt", "stall-sse");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &dir.join("work").join("repo"));

    let mut config = test_config(&dir, Some(db), false, Harness::Opencode);
    config.timeouts = WebTimeouts {
        sse_write: Duration::from_millis(150),
        ..Default::default()
    };
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);
    let state = Arc::clone(handle.state());
    let job_id = "job-stall-test".to_string();
    assert!(
        state
            .jobs
            .try_start(&job_id, Harness::Opencode, JobKind::Plan)
    );

    // Four subscribers that never read a byte take every slot.
    let mut stalled = Vec::new();
    for _ in 0..MAX_SSE_CONNECTIONS {
        stalled.push(open_sse_no_read(addr, &token, &job_id));
    }
    let started = Instant::now();
    while state.jobs.sse_in_use() < MAX_SSE_CONNECTIONS {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the stalled readers never took all {} stream slots",
            MAX_SSE_CONNECTIONS
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Drive frames until the writers back up, the per-write deadline fires,
    // and the slots free up; then a new subscriber must get 200 instead of
    // the 429 the old code returned forever.
    let frame = bulk_progress(&job_id, 80);
    let started = Instant::now();
    let mut freed = None;
    while started.elapsed() < Duration::from_secs(15) {
        for _ in 0..1000 {
            state.jobs.push_event(&job_id, frame.clone());
        }
        // A 429 means the stalled readers still hold every slot: keep
        // storming until the per-write deadline abandons their streams and
        // a subscription succeeds again.
        if try_get_status(
            addr,
            &format!("/api/jobs/{job_id}/events"),
            &[("X-Saniwalens-Token", &token)],
            Duration::from_secs(2),
        ) == Some(200)
        {
            freed = Some(200);
            break;
        }
    }
    assert_eq!(
        freed,
        Some(200),
        "a new SSE subscription stayed locked out behind stalled readers"
    );
    handle.shutdown();
}

/// A non-heartbeat advisor frame whose tool marker is `bytes` long: live
/// subscribers receive every push of it, which is what the stall tests need
/// to back the stream writers up.
fn bulk_progress(job_id: &str, bytes: usize) -> JobEvent {
    use saniwalens::core::progress::{DigestFrame, ProgressUpdate, Stage};
    JobEvent::progress(
        job_id,
        Harness::Opencode,
        &DigestFrame {
            update: ProgressUpdate::tally(Stage::Advisor, 1).with_detail("x".repeat(bytes)),
            stage_elapsed: Duration::ZERO,
            heartbeat: false,
            folded: 1,
            details: vec!["x".repeat(bytes)],
        },
    )
}

/// PBI 11: shutdown must complete with a stalled SSE reader whose writer is
/// blocked mid-frame and a job that never finishes: the per-write deadline
/// (or the shutdown flag) ends the stream instead of hanging the join.
#[test]
fn shutdown_completes_with_stalled_sse_and_running_job() {
    let dir = ScratchDir::new("saniwalens-web-opt", "stall-shutdown");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let db = dir.join("store.db");
    seed_store_with_project(&db, &dir.join("work").join("repo"));

    let mut config = test_config(&dir, Some(db), false, Harness::Opencode);
    config.timeouts = WebTimeouts {
        sse_write: Duration::from_millis(150),
        ..Default::default()
    };
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);
    let state = Arc::clone(handle.state());
    let job_id = "job-stall-shutdown".to_string();
    assert!(
        state
            .jobs
            .try_start(&job_id, Harness::Opencode, JobKind::Plan)
    );
    let stalled = open_sse_no_read(addr, &token, &job_id);
    let started = Instant::now();
    while state.jobs.sse_in_use() < 1 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the stalled reader never took its stream slot"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Saturate the stalled stream's socket path: 100 x 32 KiB frames per tick
    // (~3.2 MB / 20 ms) dwarfs every OS socket buffer, so the stream writer is
    // genuinely blocked mid-write — not idling on a quiet stream — by the time
    // shutdown runs. The storm stops first; the backlog it queued keeps the
    // writer blocked for the whole assertion.
    let stop = Arc::new(AtomicBool::new(false));
    let storm = {
        let stop = Arc::clone(&stop);
        let state = Arc::clone(&state);
        let job_id = job_id.clone();
        std::thread::spawn(move || {
            let frame = bulk_progress(&job_id, 32 * 1024);
            while !stop.load(Ordering::Relaxed) {
                for _ in 0..100 {
                    state.jobs.push_event(&job_id, frame.clone());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    std::thread::sleep(Duration::from_millis(400));
    stop.store(true, Ordering::Relaxed);
    storm.join().unwrap();

    // Bounded shutdown: run it on a thread so a regression fails the test
    // instead of hanging the whole suite.
    let shutdowner = std::thread::spawn(move || handle.shutdown());
    let started = Instant::now();
    while !shutdowner.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "shutdown hung on a stalled SSE stream with a running job"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    shutdowner.join().unwrap();
    drop(stalled);
}
