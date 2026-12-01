//! Integration and E2E tests for `saniwalens web` Slice 1 (MVP).
//!
//! Exercises the real local HTTP server (`ServerHandle` on `127.0.0.1:0`) and
//! the compiled binary (`saniwalens web --no-open --port 0`) over real TCP
//! sockets against 100% synthetic SQLite fixtures.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use saniwalens::adapter::harness::{AnalyzeStats, Harness};
use saniwalens::core::optimize::AdvisorLanguage;
use saniwalens::core::span::{SessionStart, Source, Span};
use saniwalens::core::subagent::SubagentRun;
use saniwalens::core::surface::{LoadMode, Scope, Surface};
use saniwalens::core::usage::UsageEvent;
use saniwalens::session_env::{EnvRoots, LanguageSource};
use saniwalens::store::{IngestBatch, OpenMode, SessionMeta, Store};
use saniwalens::web::{
    AnalyzeHook, CSP_HEADER_VALUE, MAX_BODY_BYTES, ServerHandle, WebStateConfig,
    default_analyze_hook,
};

mod common;
use common::ScratchDir;

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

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
        .set_read_timeout(Some(Duration::from_secs(5)))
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
    if let Err(err) = stream.write_all(&payload)
        && !matches!(
            err.kind(),
            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
        )
    {
        panic!("write request to {addr} failed: {err}");
    }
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

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }
    }

    let body_raw = &raw[split + 4..];
    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        decode_chunked(body_raw)
    } else {
        body_raw.to_vec()
    };

    HttpResponse {
        status,
        headers,
        body,
    }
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

    let s1_ms = 1_790_800_000_000_i64; // 2026-10-01..2026-10-07 JST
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

    let s2_ms = 1_700_000_000_000_i64;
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

fn synthetic_config(dir: &Path, explicit_db: Option<PathBuf>, frozen: bool) -> WebStateConfig {
    synthetic_config_with_analyze(dir, explicit_db, frozen, default_analyze_hook())
}

fn synthetic_config_with_analyze(
    dir: &Path,
    explicit_db: Option<PathBuf>,
    frozen: bool,
    analyze: AnalyzeHook,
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
        default_harness: Harness::Claude,
        config_db: None,
        explicit_db,
        frozen,
        initial_language: AdvisorLanguage::En,
        language_source: LanguageSource::Default,
        dev_assets_dir: None,
        analyze,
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
    assert_eq!(
        resp.status,
        200,
        "exchange failed: {}",
        String::from_utf8_lossy(&resp.body)
    );
    assert_eq!(resp.header("Cache-Control"), Some("no-store"));
    assert_eq!(
        resp.header("Content-Security-Policy"),
        Some(CSP_HEADER_VALUE)
    );
    assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
    resp.json()["token"]
        .as_str()
        .expect("token field")
        .to_string()
}

#[test]
fn integration_auth_exchange_and_all_slice_1_endpoints() {
    let dir = ScratchDir::new("saniwalens-web-int", "slice1");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let handle = ServerHandle::spawn(synthetic_config(&dir, Some(db), true), 0).unwrap();
    let addr = handle.addr();
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(handle.port(), 0);
    assert_eq!(handle.state().bound_port, handle.port());

    let launch_url = handle.issue_launch_url().unwrap();
    let expected_prefix = format!("http://127.0.0.1:{}/#exchange=", handle.port());
    assert!(launch_url.starts_with(&expected_prefix), "{launch_url}");

    let token = exchange_token(addr, &launch_url);
    assert_eq!(token.len(), 64);

    // Reusing the same one-time exchange code must be rejected with 401.
    let replay_body = serde_json::to_vec(&serde_json::json!({
        "code": extract_exchange_code(&launch_url)
    }))
    .unwrap();
    let origin = format!("http://127.0.0.1:{}", handle.port());
    let replay = send_http(
        addr,
        "POST",
        "/api/auth/exchange",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        &replay_body,
    );
    assert_eq!(replay.status, 401);

    // GET / returns 200 HTML with CSP + nosniff.
    let root = send_http(addr, "GET", "/", &[], &[]);
    assert_eq!(root.status, 200);
    assert_eq!(
        root.header("Content-Security-Policy"),
        Some(CSP_HEADER_VALUE)
    );
    assert_eq!(root.header("X-Content-Type-Options"), Some("nosniff"));

    // All Slice 1 API endpoints return 200, valid JSON, and security headers.
    for path in [
        "/api/meta",
        "/api/views/doctor",
        "/api/views/overhead",
        "/api/views/waste",
        "/api/views/inventory",
    ] {
        let resp = send_http(addr, "GET", path, &[("X-Saniwalens-Token", &token)], &[]);
        assert_eq!(
            resp.status,
            200,
            "{path} returned {}: {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        );
        assert_eq!(
            resp.header("Content-Security-Policy"),
            Some(CSP_HEADER_VALUE)
        );
        assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(resp.header("Cache-Control"), Some("no-store"));
        let json = resp.json();
        assert_eq!(json["harness"], "claude", "{path}: {json}");
        assert_eq!(json["store_exists"], true, "{path}: {json}");
    }

    handle.shutdown();
}

#[test]
fn integration_cli_json_and_web_api_parity_on_same_store() {
    let dir = ScratchDir::new("saniwalens-web-int", "cli-parity");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let handle = ServerHandle::spawn(synthetic_config(&dir, Some(db.clone()), true), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let run_cli_json = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(env!("CARGO_BIN_EXE_saniwalens"))
            .args(args)
            .arg("--db")
            .arg(&db)
            .arg("--frozen")
            .arg("--format")
            .arg("json")
            .env("HOME", &*dir)
            .env("CLAUDE_CONFIG_DIR", dir.join(".claude"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .output()
            .expect("run saniwalens binary");
        assert!(
            out.status.success(),
            "CLI {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("CLI JSON output")
    };

    // 1. Doctor parity (scoped + windowed)
    let cli_doc = run_cli_json(&[
        "doctor",
        "--scope",
        "project:my-app",
        "--since",
        "2026-10-01",
        "--until",
        "2026-10-07",
    ]);
    let web_doc = send_http(
        handle.addr(),
        "GET",
        "/api/views/doctor?scope=project%3Amy-app&since=2026-10-01&until=2026-10-07",
        &[("X-Saniwalens-Token", &token)],
        &[],
    )
    .json();
    assert_eq!(web_doc["global"], cli_doc["global"]);
    assert_eq!(web_doc["projects"], cli_doc["projects"]);
    assert_eq!(web_doc["window"], cli_doc["window"]);

    // 2. Overhead parity (windowed)
    let cli_oh = run_cli_json(&["overhead", "--since", "2026-10-01", "--until", "2026-10-07"]);
    let web_oh = send_http(
        handle.addr(),
        "GET",
        "/api/views/overhead?since=2026-10-01&until=2026-10-07",
        &[("X-Saniwalens-Token", &token)],
        &[],
    )
    .json();
    assert_eq!(web_oh["floor"], cli_oh["floor"]);
    assert_eq!(web_oh["config_tokens"], cli_oh["config_tokens"]);
    assert_eq!(web_oh["residual"], cli_oh["residual"]);
    assert_eq!(web_oh["per_project"], cli_oh["per_project"]);
    assert_eq!(web_oh["window"], cli_oh["window"]);

    // 3. Waste parity (scoped + windowed)
    let cli_waste = run_cli_json(&[
        "waste",
        "--scope",
        "global",
        "--since",
        "2026-10-01",
        "--until",
        "2026-10-07",
    ]);
    let web_waste = send_http(
        handle.addr(),
        "GET",
        "/api/views/waste?scope=global&since=2026-10-01&until=2026-10-07",
        &[("X-Saniwalens-Token", &token)],
        &[],
    )
    .json();
    assert_eq!(web_waste["wedges"], cli_waste["wedges"]);
    assert_eq!(
        web_waste["unknown_load_modes"],
        cli_waste["unknown_load_modes"]
    );
    assert_eq!(web_waste["window"], cli_waste["window"]);

    // 4. Inventory parity (scoped + windowed)
    let cli_inv = run_cli_json(&[
        "inventory",
        "--scope",
        "project:my-app",
        "--since",
        "2026-10-01",
        "--until",
        "2026-10-07",
    ]);
    let web_inv = send_http(
        handle.addr(),
        "GET",
        "/api/views/inventory?scope=project%3Amy-app&since=2026-10-01&until=2026-10-07",
        &[("X-Saniwalens-Token", &token)],
        &[],
    )
    .json();
    assert_eq!(web_inv["surfaces"], cli_inv["surfaces"]);
    assert_eq!(web_inv["window"], cli_inv["window"]);

    handle.shutdown();
}

#[test]
fn integration_concurrent_reads_succeed_across_parallel_threads() {
    let dir = ScratchDir::new("saniwalens-web-int", "concurrent");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let handle = ServerHandle::spawn(synthetic_config(&dir, Some(db), true), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let mut joins = Vec::with_capacity(threads);
    for idx in 0..threads {
        let barrier = Arc::clone(&barrier);
        let token = token.clone();
        joins.push(std::thread::spawn(move || {
            barrier.wait();
            let path = if idx % 2 == 0 {
                "/api/views/doctor"
            } else {
                "/api/views/inventory"
            };
            for _ in 0..3 {
                let resp = send_http(addr, "GET", path, &[("X-Saniwalens-Token", &token)], &[]);
                assert_eq!(resp.status, 200, "thread {idx} failed on {path}");
                let json = resp.json();
                assert_eq!(json["harness"], "claude");
            }
        }));
    }

    for join in joins {
        join.join().expect("worker request thread panicked");
    }

    handle.shutdown();
}

/// The health banner needs to say how long ago the latest fault happened, so
/// every health record carries its record time. The health log is process-wide
/// and this test binary owns it, so recording here is the same log the spawned
/// server serves at `/api/meta`.
#[test]
fn integration_meta_health_keeps_oldest_first_order_with_record_times() {
    let dir = ScratchDir::new("saniwalens-web-int", "health-time");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let handle = ServerHandle::spawn(synthetic_config(&dir, Some(db), true), 0).unwrap();
    let addr = handle.addr();
    let token = exchange_token(addr, &handle.issue_launch_url().unwrap());

    saniwalens::web::failure::record_server_fault("synthetic-health-time-first");
    saniwalens::web::failure::record_server_fault("synthetic-health-time-second");

    let meta = send_http(
        addr,
        "GET",
        "/api/meta",
        &[("X-Saniwalens-Token", &token)],
        &[],
    )
    .json();
    let health = meta["health"]
        .as_array()
        .expect("/api/meta must carry a health array after a recorded fault");

    let first = health
        .iter()
        .position(|f| f["cause"] == "synthetic-health-time-first")
        .unwrap_or_else(|| panic!("the first synthetic fault is in health: {health:?}"));
    let second = health
        .iter()
        .position(|f| f["cause"] == "synthetic-health-time-second")
        .unwrap_or_else(|| panic!("the second synthetic fault is in health: {health:?}"));
    assert!(first < second, "health stays oldest first: {health:?}");

    let missing = |value: &serde_json::Value| {
        format!("each health record carries its record time, got: {value}")
    };
    let first_ms = health[first]["recorded_at_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("{}", missing(&health[first])));
    let second_ms = health[second]["recorded_at_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("{}", missing(&health[second])));
    assert!(
        first_ms <= second_ms,
        "record times never run backwards: {first_ms} > {second_ms}"
    );

    handle.shutdown();
}

#[test]
fn integration_explicit_db_lock_and_security_guards_over_tcp() {
    let dir = ScratchDir::new("saniwalens-web-int", "security");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let handle = ServerHandle::spawn(synthetic_config(&dir, Some(db), true), 0).unwrap();
    let addr = handle.addr();
    let port = handle.port();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    // --db lock: harness_switchable: false and ?harness=opencode -> 409 Conflict
    let meta = send_http(
        addr,
        "GET",
        "/api/meta",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(meta.status, 200);
    assert_eq!(meta.json()["harness_switchable"], false);

    let conflict = send_http(
        addr,
        "GET",
        "/api/views/doctor?harness=opencode",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(conflict.status, 409);
    assert_eq!(conflict.json()["error"]["code"], "harness_locked");

    // Missing token -> 401
    assert_eq!(send_http(addr, "GET", "/api/meta", &[], &[]).status, 401);
    assert_eq!(
        send_http(addr, "GET", "/api/views/doctor", &[], &[]).status,
        401
    );

    // Wrong Host header -> 403
    assert_eq!(
        send_http(
            addr,
            "GET",
            "/api/meta",
            &[
                ("Host", &format!("evil.example:{port}")),
                ("X-Saniwalens-Token", &token),
            ],
            &[],
        )
        .status,
        403
    );

    // Wrong / missing Origin on POST -> 403
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/auth/exchange",
            &[("Origin", &format!("https://evil.example:{port}"))],
            b"{}",
        )
        .status,
        403
    );
    assert_eq!(
        send_http(addr, "POST", "/api/auth/exchange", &[], b"{}").status,
        403
    );

    // Oversized body (> 64 KiB) -> 413
    let origin = format!("http://127.0.0.1:{port}");
    let oversized = vec![b'a'; MAX_BODY_BYTES + 1];
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/auth/exchange",
            &[("Origin", &origin)],
            &oversized,
        )
        .status,
        413
    );

    // Path traversal -> 404
    assert_eq!(
        send_http(addr, "GET", "/assets/../Cargo.toml", &[], &[]).status,
        404
    );

    // Case-insensitive headers + HEAD over real TCP
    let lower_tok = send_http(
        addr,
        "GET",
        "/api/meta",
        &[
            ("host", &format!("LOCALHOST:{port}")),
            ("x-saniwalens-token", &token),
        ],
        &[],
    );
    assert_eq!(lower_tok.status, 200);

    let head_root = send_http(addr, "HEAD", "/", &[], &[]);
    assert_eq!(head_root.status, 200);
    assert!(head_root.body.is_empty());

    // Duplicate Host header -> 403
    assert_eq!(
        send_http(
            addr,
            "GET",
            "/api/meta",
            &[
                ("Host", &format!("127.0.0.1:{port}")),
                ("Host", &format!("evil.example:{port}")),
                ("X-Saniwalens-Token", &token),
            ],
            &[],
        )
        .status,
        403
    );

    // Streaming oversized chunked body (no Content-Length) -> 413 via take(MAX_BODY_BYTES + 1)
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let chunk_size = MAX_BODY_BYTES + 1;
    let chunk_header = format!(
        "POST /api/auth/exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{chunk_size:x}\r\n"
    );
    let mut chunk_payload = chunk_header.into_bytes();
    chunk_payload.extend(std::iter::repeat_n(b'x', chunk_size));
    chunk_payload.extend_from_slice(b"\r\n0\r\n\r\n");
    let _ = stream.write_all(&chunk_payload);
    let _ = stream.flush();
    let mut raw_chunk_resp = Vec::new();
    stream.read_to_end(&mut raw_chunk_resp).unwrap();
    assert_eq!(parse_http_response(&raw_chunk_resp).status, 413);

    let started = Instant::now();
    handle.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown took too long: {:?}",
        started.elapsed()
    );
    // The OS may hold the port briefly after close under load; poll for
    // release instead of asserting a single instant check.
    let freed = Instant::now();
    while TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
        if freed.elapsed() > Duration::from_secs(5) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err(),
        "port should be closed after shutdown"
    );
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_web_child(dir: &Path, extra_args: &[&str]) -> (ChildGuard, mpsc::Receiver<String>) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_saniwalens"));
    cmd.arg("web")
        .arg("--no-open")
        .arg("--port")
        .arg("0")
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env("HOME", dir)
        .env("CLAUDE_CONFIG_DIR", dir.join(".claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env_remove("LANG")
        .env_remove("LANGUAGE")
        .env_remove("SANIWALENS_WEB_DEV_DIR");
    let mut child = cmd.spawn().expect("spawn saniwalens web");
    let stderr = child.stderr.take().expect("piped stderr");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    (ChildGuard(Some(child)), rx)
}

fn wait_for_launch_url(rx: &mpsc::Receiver<String>) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(line) => {
                if let Some(idx) = line.find("http://127.0.0.1:") {
                    let url = line[idx..].split_whitespace().next().unwrap_or("");
                    if url.contains("/#exchange=") {
                        return url.to_string();
                    }
                }
                seen.push(line);
            }
            Err(_) => break,
        }
    }
    panic!(
        "timed out waiting for launch URL on stderr; saw:\n{}",
        seen.join("\n")
    );
}

fn addr_from_url(url: &str) -> SocketAddr {
    let rest = url
        .strip_prefix("http://")
        .unwrap_or_else(|| panic!("expected http:// URL: {url}"));
    let host_port = rest.split('/').next().expect("host:port");
    host_port
        .parse()
        .unwrap_or_else(|err| panic!("invalid socket addr in {url}: {err}"))
}

fn terminate_web_child(mut guard: ChildGuard) {
    let mut child = guard.0.take().expect("child process");
    #[cfg(unix)]
    {
        let pid = child.id().to_string();
        let kill_status = Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .expect("send SIGINT");
        assert!(kill_status.success(), "kill -INT failed");
        let deadline = Instant::now() + Duration::from_secs(5);
        let exit = loop {
            if let Some(status) = child.try_wait().expect("poll child exit") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "timed out waiting 5s for saniwalens web child (pid {pid}) to exit on SIGINT"
                );
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        assert!(
            exit.success(),
            "expected clean exit 0 on SIGINT, got {exit:?}"
        );
    }
    #[cfg(not(unix))]
    {
        child.kill().expect("kill child");
        let _ = child.wait().expect("reap child");
    }
}

#[test]
fn e2e_web_subcommand_serves_dashboard_and_exits_cleanly_on_signal() {
    let dir = ScratchDir::new("saniwalens-web-e2e", "frozen-ja");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let db = dir.join("synthetic.db");
    seed_synthetic_store(&db);

    let db_arg = db.display().to_string();
    let (guard, rx) = spawn_web_child(&dir, &["--frozen", "--db", &db_arg, "--language", "ja"]);

    let url = wait_for_launch_url(&rx);
    let addr = addr_from_url(&url);
    let token = exchange_token(addr, &url);

    let root = send_http(addr, "GET", "/", &[], &[]);
    assert_eq!(root.status, 200);
    assert_eq!(
        root.header("Content-Security-Policy"),
        Some(CSP_HEADER_VALUE)
    );

    let meta = send_http(
        addr,
        "GET",
        "/api/meta",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(meta.status, 200);
    let meta_json = meta.json();
    assert_eq!(meta_json["language"], "ja");
    assert_eq!(meta_json["frozen"], true);
    assert_eq!(meta_json["harness_switchable"], false);

    let doctor = send_http(
        addr,
        "GET",
        "/api/views/doctor",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(doctor.status, 200);
    let doc_json = doctor.json();
    assert_eq!(doc_json["session_count"], 2);
    assert_eq!(doc_json["project_count"], 2);

    terminate_web_child(guard);
}

#[test]
fn e2e_frozen_missing_db_fails_immediately_with_nonzero_exit() {
    let dir = ScratchDir::new("saniwalens-web-e2e", "frozen-missing");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let missing = dir.join("does-not-exist.db");

    let out = Command::new(env!("CARGO_BIN_EXE_saniwalens"))
        .args(["web", "--no-open", "--port", "0", "--frozen", "--db"])
        .arg(&missing)
        .env("HOME", &*dir)
        .env("CLAUDE_CONFIG_DIR", dir.join(".claude"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .output()
        .expect("run saniwalens web");

    assert!(
        !out.status.success(),
        "expected non-zero exit for --frozen with missing DB"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("http://127.0.0.1:"),
        "server should not start when --frozen DB is missing:\n{stderr}"
    );
    assert!(
        stderr.contains("open store") || stderr.contains("analyze"),
        "expected clear missing-store error on stderr:\n{stderr}"
    );
}

#[test]
fn e2e_non_frozen_auto_refreshes_and_supports_harness_switching() {
    let dir = ScratchDir::new("saniwalens-web-e2e", "non-frozen");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();

    let (guard, rx) = spawn_web_child(&dir, &["--language", "en"]);
    let url = wait_for_launch_url(&rx);
    let addr = addr_from_url(&url);
    let token = exchange_token(addr, &url);

    let meta = send_http(
        addr,
        "GET",
        "/api/meta",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(meta.status, 200);
    let meta_json = meta.json();
    assert_eq!(meta_json["frozen"], false);
    assert_eq!(meta_json["harness_switchable"], true);
    assert_eq!(meta_json["store_exists"], true);
    assert_eq!(meta_json["session_count"], 0);
    assert_eq!(meta_json["language"], "en");

    // Without --db lock, switching to an unanalyzed harness returns 200 store_exists: false.
    let oc = send_http(
        addr,
        "GET",
        "/api/views/doctor?harness=opencode",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(oc.status, 200);
    assert_eq!(oc.json()["store_exists"], false);
    assert_eq!(oc.json()["empty"], true);

    assert_eq!(meta_json["capabilities"]["supports_prompts"], true);
    let oc_prompts = send_http(
        addr,
        "GET",
        "/api/views/prompts?harness=opencode",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(oc_prompts.status, 200);
    assert_eq!(oc_prompts.json()["store_exists"], false);
    assert_eq!(oc_prompts.json()["supported"], false);
    assert_eq!(
        oc_prompts.json()["unsupported_reason"],
        "prompts_not_ingested"
    );

    terminate_web_child(guard);
}

fn seed_slice2_parity_store(dir: &Path, db_path: &Path) {
    let transcript_path = dir.join("s_cur.jsonl");
    let lines: Vec<String> = (0..3)
        .map(|i| {
            format!(
                "{{\"type\":\"user\",\"timestamp\":\"2026-10-03T01:00:0{i}.000Z\",\"message\":{{\"content\":\"fix typo in file{i}.rs\"}}}}"
            )
        })
        .collect();
    std::fs::write(&transcript_path, lines.join("\n")).unwrap();

    let mut store = Store::open(db_path, OpenMode::ReadWrite).unwrap();
    let cur_ms = 1_790_900_000_000_i64; // inside 2026-10-01..2026-10-07 JST
    let prev_ms = 1_790_300_000_000_i64; // inside 2026-09-24..2026-09-30 JST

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
    let work_events: Vec<(i64, &str, &str, Option<&str>)> = (0..4)
        .map(|i| {
            (
                cur_ms + 20_000 + i * 30_000,
                "file_edit",
                "main.rs",
                Some("/repo/src/main.rs"),
            )
        })
        .collect();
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

    let s_cur2 = SessionMeta {
        id: "s-cur-2".to_string(),
        project: "other-app".to_string(),
        slug: "other-app".to_string(),
        root: String::new(),
        source_path: dir.join("rotated.jsonl").display().to_string(),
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
fn integration_slice_2_views_cli_json_parity_over_tcp() {
    let dir = ScratchDir::new("saniwalens-web-int", "slice2-parity");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();
    let db = dir.join("store.db");
    seed_slice2_parity_store(&dir, &db);

    let handle = ServerHandle::spawn(synthetic_config(&dir, Some(db.clone()), true), 0).unwrap();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(handle.addr(), &launch_url);

    let run_cli_json = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(env!("CARGO_BIN_EXE_saniwalens"))
            .args(args)
            .arg("--db")
            .arg(&db)
            .arg("--frozen")
            .arg("--format")
            .arg("json")
            .env("HOME", &*dir)
            .env("CLAUDE_CONFIG_DIR", dir.join(".claude"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .output()
            .expect("run saniwalens binary");
        assert!(
            out.status.success(),
            "CLI {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("CLI JSON output")
    };

    let get_web = |target: &str| -> serde_json::Value {
        let resp = send_http(
            handle.addr(),
            "GET",
            target,
            &[("X-Saniwalens-Token", &token)],
            &[],
        );
        assert_eq!(
            resp.status,
            200,
            "{target} returned {}: {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        );
        assert_eq!(
            resp.header("Content-Security-Policy"),
            Some(CSP_HEADER_VALUE)
        );
        assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(resp.header("Cache-Control"), Some("no-store"));
        resp.json()
    };

    // 1. failures
    let cli_fail = run_cli_json(&[
        "failures",
        "--scope",
        "global",
        "--since",
        "2026-10-01",
        "--until",
        "2026-10-07",
    ]);
    let web_fail = get_web("/api/views/failures?scope=global&since=2026-10-01&until=2026-10-07");
    assert_eq!(web_fail["total"], cli_fail["total"]);
    assert_eq!(web_fail["failures"], cli_fail["failures"]);
    assert_eq!(web_fail["unknown_labels"], cli_fail["unknown_labels"]);
    assert_eq!(web_fail["window"], cli_fail["window"]);

    // 2. stuck
    let cli_stuck = run_cli_json(&["stuck", "--since", "2026-10-01", "--until", "2026-10-07"]);
    let web_stuck = get_web("/api/views/stuck?since=2026-10-01&until=2026-10-07");
    assert_eq!(web_stuck["episodes"], cli_stuck["episodes"]);
    assert_eq!(web_stuck["window"], cli_stuck["window"]);

    // 3. trend
    let cli_trend = run_cli_json(&["trend", "--since", "2026-10-01", "--until", "2026-10-07"]);
    let web_trend = get_web("/api/views/trend?since=2026-10-01&until=2026-10-07");
    assert_eq!(web_trend["window"], cli_trend["window"]);
    assert_eq!(web_trend["kinds"], cli_trend["kinds"]);
    assert_eq!(web_trend["skills"], cli_trend["skills"]);
    assert_eq!(web_trend["surfaces"], cli_trend["surfaces"]);
    assert_eq!(web_trend["sessions"], cli_trend["sessions"]);
    assert_eq!(web_trend["subagent_runs"], cli_trend["subagent_runs"]);
    assert_eq!(web_trend["sub_tokens"], cli_trend["sub_tokens"]);

    // 4. usage (skills + by day)
    let cli_usage = run_cli_json(&["usage", "--since", "2026-10-01", "--until", "2026-10-07"]);
    let web_usage = get_web("/api/views/usage?since=2026-10-01&until=2026-10-07");
    assert_eq!(web_usage["mode"], "skills");
    assert_eq!(web_usage["tokens"], cli_usage["tokens"]);
    assert_eq!(web_usage["agent_split"], cli_usage["agent_split"]);
    assert_eq!(web_usage["agents"], cli_usage["agents"]);
    assert_eq!(web_usage["skills"], cli_usage["skills"]);
    assert_eq!(web_usage["window"], cli_usage["window"]);

    let cli_usage_day = run_cli_json(&[
        "usage",
        "--by",
        "day",
        "--since",
        "2026-10-01",
        "--until",
        "2026-10-07",
    ]);
    let web_usage_day = get_web("/api/views/usage?by=day&since=2026-10-01&until=2026-10-07");
    assert_eq!(web_usage_day["mode"], "by_time");
    assert_eq!(web_usage_day["bucket"], "day");
    assert_eq!(web_usage_day["buckets"], cli_usage_day["buckets"]);
    assert_eq!(web_usage_day["window"], cli_usage_day["window"]);

    // 5. models
    let cli_models = run_cli_json(&["models", "--since", "2026-10-01", "--until", "2026-10-07"]);
    let web_models = get_web("/api/views/models?since=2026-10-01&until=2026-10-07");
    assert_eq!(web_models["main"], cli_models["main"]);
    assert_eq!(web_models["subagents"], cli_models["subagents"]);
    assert_eq!(web_models["window"], cli_models["window"]);

    // 6. sessions (tokens + friction)
    for sort in ["tokens", "duration", "friction"] {
        let cli_sessions = run_cli_json(&[
            "sessions",
            "--sort",
            sort,
            "--since",
            "2026-10-01",
            "--until",
            "2026-10-07",
        ]);
        let web_sessions = get_web(&format!(
            "/api/views/sessions?sort={sort}&since=2026-10-01&until=2026-10-07"
        ));
        assert_eq!(web_sessions["sort"], sort);
        assert_eq!(web_sessions["sessions"], cli_sessions["sessions"]);
        assert_eq!(web_sessions["window"], cli_sessions["window"]);
    }

    // 7. prompts
    let cli_prompts = run_cli_json(&["prompts", "--since", "2026-10-01", "--until", "2026-10-07"]);
    let web_prompts = get_web("/api/views/prompts?since=2026-10-01&until=2026-10-07");
    assert_eq!(web_prompts["supported"], true);
    assert_eq!(web_prompts["total"], cli_prompts["total"]);
    assert_eq!(web_prompts["behaviors"], cli_prompts["behaviors"]);
    assert_eq!(web_prompts["candidates"], cli_prompts["candidates"]);
    assert_eq!(web_prompts["pruned_prompts"], cli_prompts["pruned_prompts"]);
    assert_eq!(web_prompts["window"], cli_prompts["window"]);

    handle.shutdown();
}

#[test]
fn integration_sql_schema_and_readonly_sql_safety_over_tcp() {
    let dir = ScratchDir::new("saniwalens-web-int", "sql-safety");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let handle = ServerHandle::spawn(synthetic_config(&dir, Some(db.clone()), true), 0).unwrap();
    let addr = handle.addr();
    let origin = format!("http://127.0.0.1:{}", handle.port());
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    // Schema endpoint
    let schema = send_http(
        addr,
        "GET",
        "/api/sql/schema",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(schema.status, 200);
    let schema_json = schema.json();
    assert_eq!(schema_json["store_exists"], true);
    let objs = schema_json["objects"].as_array().unwrap();
    assert!(
        objs.iter()
            .any(|o| o["name"] == "sessions" && o["type"] == "table")
    );
    assert!(
        objs.iter()
            .any(|o| o["name"] == "tool_errors" && o["type"] == "view")
    );

    // Valid SELECT under --frozen
    let ok_body = serde_json::to_vec(&serde_json::json!({
        "query": "SELECT id, project FROM sessions ORDER BY id"
    }))
    .unwrap();
    let ok = send_http(
        addr,
        "POST",
        "/api/sql",
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", &token),
            ("Content-Type", "application/json"),
        ],
        &ok_body,
    );
    assert_eq!(ok.status, 200);
    let ok_json = ok.json();
    assert_eq!(ok_json["columns"], serde_json::json!(["id", "project"]));
    assert_eq!(
        ok_json["rows"],
        serde_json::json!([["s1", "my-app"], ["s2", "other-app"]])
    );
    assert_eq!(ok_json["row_count"], 2);
    assert_eq!(ok_json["truncated"], false);

    // Truncated SELECT at limit = 1
    let trunc_body = serde_json::to_vec(&serde_json::json!({
        "query": "SELECT id FROM sessions ORDER BY id",
        "limit": 1
    }))
    .unwrap();
    let trunc = send_http(
        addr,
        "POST",
        "/api/sql",
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", &token),
            ("Content-Type", "application/json"),
        ],
        &trunc_body,
    );
    assert_eq!(trunc.status, 200);
    let trunc_json = trunc.json();
    assert_eq!(trunc_json["truncated"], true);
    assert_eq!(trunc_json["row_count"], 1);

    // Auth / CSRF guards on POST /api/sql
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/sql",
            &[("X-Saniwalens-Token", &token)],
            &ok_body,
        )
        .status,
        403
    );
    assert_eq!(
        send_http(addr, "POST", "/api/sql", &[("Origin", &origin)], &ok_body).status,
        401
    );

    // Mutating / multi-statement SQL rejected cleanly with 400
    for bad_sql in [
        "DELETE FROM events",
        "INSERT INTO sessions (id, project, slug, root, source_path, started_at) VALUES ('x', 'p', 'p', '', '/tmp/x', '')",
        "UPDATE sessions SET project = 'hacked'",
        "DROP TABLE sessions",
        "PRAGMA user_version = 1",
        "ATTACH DATABASE '/tmp/extra.db' AS extra",
        "SELECT 1; DROP TABLE events",
    ] {
        let body = serde_json::to_vec(&serde_json::json!({ "query": bad_sql })).unwrap();
        let resp = send_http(
            addr,
            "POST",
            "/api/sql",
            &[
                ("Origin", &origin),
                ("X-Saniwalens-Token", &token),
                ("Content-Type", "application/json"),
            ],
            &body,
        );
        assert_eq!(resp.status, 400, "expected 400 for {bad_sql}");
        assert_eq!(resp.json()["error"]["code"], "sql_error");
    }

    // Verify DB rows remained untouched
    let store = Store::open(&db, OpenMode::ReadOnly).unwrap();
    let (sessions, projects) = store
        .session_stats(saniwalens::core::period::TimeRange::ALL)
        .unwrap();
    assert_eq!((sessions, projects), (2, 2));
    let (_, event_count) = store.query("SELECT COUNT(*) FROM events").unwrap();
    assert_eq!(event_count, vec![vec!["7".to_string()]]);

    handle.shutdown();
}

// ---- Slice 3 Task 1: analyze job queue + bounded SSE progress ----

fn post_analyze(addr: SocketAddr, token: &str, body: &[u8]) -> HttpResponse {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    send_http(
        addr,
        "POST",
        "/api/analyze",
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", token),
            ("Content-Type", "application/json"),
        ],
        body,
    )
}

fn gated_analyze_hook(
    millis: u64,
    stats: AnalyzeStats,
) -> (AnalyzeHook, std::sync::mpsc::Receiver<()>) {
    // A stub [`AnalyzeHook`] that signals when the worker actually starts,
    // then sleeps. The signal removes the spawn race: once received, the job
    // is guaranteed in-flight for the whole sleep window.
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let hook: AnalyzeHook = std::sync::Arc::new(move |_, _, _, _| {
        let _ = started_tx.send(());
        std::thread::sleep(Duration::from_millis(millis));
        Ok(stats)
    });
    (hook, started_rx)
}

/// A server started with a configured `db` (the `config.toml` db), switchable
/// across harnesses.
fn synthetic_config_with_config_db(
    dir: &Path,
    config_db: PathBuf,
    analyze: AnalyzeHook,
) -> WebStateConfig {
    let mut config = synthetic_config_with_analyze(dir, None, false, analyze);
    config.config_db = Some(config_db);
    config
}

/// A minimal store stamped for one harness, enough for the harness guard.
fn seed_empty_store_as(db_path: &Path, harness: &str) {
    let mut store = Store::open(db_path, OpenMode::ReadWrite).unwrap();
    store.set_meta("harness", harness).unwrap();
}

/// With a configured `db`, a switched harness must resolve to its OWN store:
/// the config db path is never opened, and a missing own store is answered
/// (`store_not_found`) instead of materialized by the worker's ReadWrite open.
#[test]
fn integration_config_db_never_leaks_into_a_switched_harness_analyze() {
    let dir = ScratchDir::new("saniwalens-web-int", "config-db-gate-analyze");
    let config_db = dir.join("claude-from-config.db");
    assert!(!config_db.exists(), "precondition: the config db is absent");

    // Mimics `cli::run_analyze`: opens whichever path the resolution handed
    // over with ReadWrite, so the test observes the resolved path itself.
    let hook: AnalyzeHook = Arc::new(|_, _, db: &Path, _| {
        Store::open(db, OpenMode::ReadWrite)?;
        Ok(AnalyzeStats {
            sessions: 0,
            skipped: 0,
            spans_total: 0,
            surface_count: 0,
            denials: 0,
        })
    });
    let config = synthetic_config_with_config_db(&dir, config_db.clone(), hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    // Scenario: the switched harness has no store of its own -> an explicit
    // not-found, and the config db path stays untouched.
    let body = serde_json::to_vec(&serde_json::json!({ "harness": "opencode" })).unwrap();
    let resp = post_analyze(addr, &token, &body);
    assert_eq!(resp.status, 404, "{}", String::from_utf8_lossy(&resp.body));
    assert_eq!(resp.json()["error"]["code"], "store_not_found");
    assert!(
        !config_db.exists(),
        "the config db path was materialized by a switched harness"
    );

    // Scenario: with its OWN store present, the switched harness analyzes
    // into its own store, still never touching the config db path.
    let own_db = dir
        .join("state")
        .join("saniwalens")
        .join("saniwalens-opencode.db");
    seed_empty_store_as(&own_db, "opencode");
    let resp = post_analyze(addr, &token, &body);
    assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
    let job_id = resp.json()["job_id"].as_str().expect("job_id").to_string();
    let deadline = Instant::now() + Duration::from_secs(30);
    while handle.state().jobs.is_done(&job_id) != Some(true) {
        assert!(Instant::now() < deadline, "opencode analyze never finished");
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !config_db.exists(),
        "the config db path was touched by a switched harness"
    );
    assert!(
        own_db.exists(),
        "the switched harness analyzed its own store"
    );

    handle.shutdown();
}

/// The configured `db` serves the default harness as before: a switched
/// harness's plan must follow the same resolution rule and refuse its own
/// missing store instead of planning against the configured (claude) store.
#[test]
fn integration_config_db_never_leaks_into_a_switched_harness_plan() {
    let dir = ScratchDir::new("saniwalens-web-int", "config-db-gate-plan");
    let config_db = dir.join("claude-from-config.db");
    seed_empty_store_as(&config_db, "claude");

    let hook: AnalyzeHook = Arc::new(|_, _, _, _| {
        Ok(AnalyzeStats {
            sessions: 0,
            skipped: 0,
            spans_total: 0,
            surface_count: 0,
            denials: 0,
        })
    });
    let config = synthetic_config_with_config_db(&dir, config_db.clone(), hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let origin = format!("http://127.0.0.1:{}", addr.port());
    let body = serde_json::to_vec(&serde_json::json!({ "harness": "opencode" })).unwrap();
    let resp = send_http(
        addr,
        "POST",
        "/api/optimize/plan",
        &[
            ("Origin", origin.as_str()),
            ("X-Saniwalens-Token", &token),
            ("Content-Type", "application/json"),
        ],
        &body,
    );
    // The switched harness's own store is absent: refuse before any job
    // starts, rather than opening the configured claude store in the worker.
    assert_eq!(resp.status, 404, "{}", String::from_utf8_lossy(&resp.body));
    assert_eq!(resp.json()["error"]["code"], "store_not_found");
    assert_eq!(
        handle.state().jobs.len(),
        0,
        "a refused plan must not claim a job"
    );

    handle.shutdown();
}

/// An open SSE stream: headers already consumed, body chunks read incrementally
/// so the test can assert progress arrived before completion.
struct OpenSse {
    reader: BufReader<TcpStream>,
    status: u16,
    headers: BTreeMap<String, String>,
}

fn open_sse(addr: SocketAddr, token: &str, job_id: &str) -> OpenSse {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .unwrap_or_else(|err| panic!("connect to {addr} failed: {err}"));
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set read timeout");
    let req = format!(
        "GET /api/jobs/{job_id}/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Saniwalens-Token: {token}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    stream.write_all(req.as_bytes()).expect("write SSE request");
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("SSE status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("invalid SSE status line: {status_line:?}"));
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("SSE header line");
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }
    }
    OpenSse {
        reader,
        status,
        headers,
    }
}

fn sse_header<'a>(sse: &'a OpenSse, name: &str) -> Option<&'a str> {
    sse.headers
        .get(&name.to_ascii_lowercase())
        .map(String::as_str)
}

/// Read exactly one chunked SSE data chunk (for tests that must observe a
/// frame and then act while the stream is still open, e.g. shutdown).
fn read_one_sse_chunk(sse: &mut OpenSse) -> Vec<u8> {
    let mut size_line = String::new();
    let n = sse
        .reader
        .read_line(&mut size_line)
        .expect("SSE chunk size");
    assert!(n > 0, "SSE stream ended before the first frame");
    let size_str = size_line
        .trim_end_matches(['\r', '\n'])
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let size = usize::from_str_radix(size_str, 16)
        .unwrap_or_else(|err| panic!("bad SSE chunk size {size_str:?}: {err}"));
    assert!(size > 0, "SSE stream ended before the first frame");
    let mut chunk = vec![0u8; size];
    sse.reader.read_exact(&mut chunk).expect("SSE chunk body");
    let mut crlf = [0u8; 2];
    sse.reader.read_exact(&mut crlf).expect("SSE chunk CRLF");
    chunk
}

/// Read chunked SSE data chunks until the terminal `done`/`error` frame or
/// EOF, whichever comes first. Returns the non-empty data chunks in order.
fn read_sse_chunks(sse: &mut OpenSse) -> Vec<Vec<u8>> {
    let mut chunks = Vec::new();
    let mut accumulated = Vec::new();
    loop {
        let mut size_line = String::new();
        if sse
            .reader
            .read_line(&mut size_line)
            .expect("SSE chunk size")
            == 0
        {
            break;
        }
        let size_str = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .unwrap_or_else(|err| panic!("bad SSE chunk size {size_str:?}: {err}"));
        if size == 0 {
            break;
        }
        let mut chunk = vec![0u8; size];
        sse.reader.read_exact(&mut chunk).expect("SSE chunk body");
        let mut crlf = [0u8; 2];
        sse.reader.read_exact(&mut crlf).expect("SSE chunk CRLF");
        accumulated.extend_from_slice(&chunk);
        if !chunk.is_empty() {
            chunks.push(chunk);
        }
        let text = String::from_utf8_lossy(&accumulated);
        if text.contains("\"status\":\"done\"") || text.contains("\"status\":\"error\"") {
            break;
        }
        assert!(
            chunks.len() < 64,
            "SSE stream produced too many chunks without a terminal event"
        );
    }
    chunks
}

#[test]
fn integration_analyze_double_start_conflicts_then_releases_after_finish() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-exclusive");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let stats = AnalyzeStats {
        sessions: 1,
        skipped: 2,
        spans_total: 3,
        surface_count: 4,
        denials: 0,
    };
    let (hook, started) = gated_analyze_hook(2000, stats);
    let config = synthetic_config_with_analyze(&dir, Some(db), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let first = post_analyze(addr, &token, b"{}");
    assert_eq!(first.status, 202);
    let job_id = first.json()["job_id"].as_str().expect("job_id").to_string();
    assert_eq!(job_id.len(), 32);
    started
        .recv_timeout(Duration::from_secs(10))
        .expect("analyze worker started");

    // Same harness while the first job runs: 409 already_running.
    let second = post_analyze(addr, &token, b"{}");
    assert_eq!(second.status, 409);
    assert_eq!(second.json()["error"]["code"], "already_running");

    // After the worker finishes, the guard is released and a new run starts.
    // Poll for the terminal state instead of a fixed sleep: the stub job
    // runs 2000ms, so a fixed 2500ms wait leaves only 500ms margin and
    // flakes under parallel load.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if handle.state().jobs.is_done(&job_id) == Some(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "analyze job did not finish in time"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let third = post_analyze(addr, &token, b"{}");
    assert_eq!(third.status, 202);

    handle.shutdown();
}

#[test]
fn integration_analyze_frozen_and_db_lock_reject_with_409() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-guards");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let frozen = ServerHandle::spawn(synthetic_config(&dir, Some(db.clone()), true), 0).unwrap();
    let frozen_url = frozen.issue_launch_url().unwrap();
    let frozen_token = exchange_token(frozen.addr(), &frozen_url);
    let frozen_resp = post_analyze(frozen.addr(), &frozen_token, b"{}");
    assert_eq!(frozen_resp.status, 409);
    assert_eq!(frozen_resp.json()["error"]["code"], "frozen_mode");
    frozen.shutdown();

    let locked = ServerHandle::spawn(synthetic_config(&dir, Some(db), false), 0).unwrap();
    let locked_url = locked.issue_launch_url().unwrap();
    let locked_token = exchange_token(locked.addr(), &locked_url);
    let other_body = serde_json::to_vec(&serde_json::json!({"harness": "opencode"})).unwrap();
    let locked_resp = post_analyze(locked.addr(), &locked_token, &other_body);
    assert_eq!(locked_resp.status, 409);
    assert_eq!(locked_resp.json()["error"]["code"], "harness_locked");
    locked.shutdown();
}

#[test]
fn integration_analyze_sse_streams_progress_without_blocking_reads() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-sse");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let stats = AnalyzeStats {
        sessions: 5,
        skipped: 0,
        spans_total: 1,
        surface_count: 2,
        denials: 0,
    };
    // The worker sleeps well past every assertion below, so the in-flight
    // checks are deterministic rather than a <1s race.
    let (hook, started) = gated_analyze_hook(8000, stats);
    let config = synthetic_config_with_analyze(&dir, Some(db), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let accepted = post_analyze(addr, &token, b"{}");
    assert_eq!(accepted.status, 202);
    let job_id = accepted.json()["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();

    // The worker announced itself: the job is now deterministically in-flight
    // (and its `started` event already in the replay history).
    started
        .recv_timeout(Duration::from_secs(10))
        .expect("analyze worker started");

    // The stream opens on its own bounded threads: headers arrive at once,
    // before the job completes.
    let mut sse = open_sse(addr, &token, &job_id);
    assert_eq!(sse.status, 200);
    assert_eq!(sse_header(&sse, "Content-Type"), Some("text/event-stream"));
    assert_eq!(sse_header(&sse, "Cache-Control"), Some("no-store"));
    assert_eq!(sse_header(&sse, "X-Accel-Buffering"), Some("no"));

    // Normal reads are never blocked by the open stream or the running job.
    let meta_started = Instant::now();
    let meta = send_http(
        addr,
        "GET",
        "/api/meta",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(meta.status, 200);
    assert!(meta_started.elapsed() < Duration::from_secs(10));
    assert!(handle.state().jobs.is_in_flight(Harness::Claude));

    let barrier = Arc::new(Barrier::new(5));
    let mut joins = Vec::new();
    for _ in 0..4 {
        let barrier = Arc::clone(&barrier);
        let token = token.clone();
        joins.push(std::thread::spawn(move || {
            barrier.wait();
            let resp = send_http(
                addr,
                "GET",
                "/api/views/doctor",
                &[("X-Saniwalens-Token", &token)],
                &[],
            );
            assert_eq!(resp.status, 200);
            assert_eq!(resp.json()["session_count"], 2);
        }));
    }
    barrier.wait();
    for join in joins {
        join.join().expect("concurrent read panicked");
    }

    // Progress streams before completion, one event per chunk, then EOF.
    let chunks = read_sse_chunks(&mut sse);
    assert!(chunks.len() >= 2, "expected started + done frames");
    let first = String::from_utf8_lossy(&chunks[0]);
    assert!(first.contains("event: started"), "{first}");
    let last = String::from_utf8_lossy(&chunks[chunks.len() - 1]);
    assert!(last.contains("event: done"), "{last}");
    assert!(last.contains("\"sessions\":5"), "{last}");

    let started = Instant::now();
    handle.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "shutdown took too long: {:?}",
        started.elapsed()
    );
}

#[test]
fn integration_analyze_open_sse_exits_cleanly_on_shutdown() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-sse-down");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let stats = AnalyzeStats {
        sessions: 0,
        skipped: 0,
        spans_total: 0,
        surface_count: 0,
        denials: 0,
    };
    // A job that outlives the test: shutdown must still end its open stream.
    let (hook, started) = gated_analyze_hook(30_000, stats);
    let config = synthetic_config_with_analyze(&dir, Some(db), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let accepted = post_analyze(addr, &token, b"{}");
    assert_eq!(accepted.status, 202);
    let job_id = accepted.json()["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();

    started
        .recv_timeout(Duration::from_secs(10))
        .expect("analyze worker started");

    let mut sse = open_sse(addr, &token, &job_id);
    assert_eq!(sse.status, 200);
    // The first frame arrives while the job still sleeps: true streaming,
    // not a buffered-at-completion response.
    let first = read_one_sse_chunk(&mut sse);
    let first_text = String::from_utf8_lossy(&first);
    assert!(first_text.contains("event: started"), "{first_text}");

    let started = Instant::now();
    handle.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "shutdown with an open SSE stream took too long: {:?}",
        started.elapsed()
    );
}

/// A worker that panics must still ground the job at the safe error terminal
/// and release the per-harness in-flight guard: the stream ends with `error`
/// (no internal panic detail) and the next run on the same harness starts.
#[test]
fn integration_analyze_worker_panic_still_delivers_error_terminal() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-panic");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let hook: AnalyzeHook = Arc::new(|_, _, _, _| -> Result<AnalyzeStats, anyhow::Error> {
        panic!("synthetic analyze panic");
    });
    let config = synthetic_config_with_analyze(&dir, Some(db), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let first = post_analyze(addr, &token, b"{}");
    assert_eq!(
        first.status,
        202,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    let job_id = first.json()["job_id"].as_str().expect("job_id").to_string();

    // Poll for the terminal instead of sleeping: a panicking worker without
    // the guard would never get there and the deadline fails the test.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if handle.state().jobs.is_done(&job_id) == Some(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "panicking worker never reached a terminal event"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // The SSE stream ends with the safe error terminal, no panic detail.
    let mut sse = open_sse(addr, &token, &job_id);
    let chunks = read_sse_chunks(&mut sse);
    let last = String::from_utf8_lossy(&chunks[chunks.len() - 1]);
    assert!(last.contains("event: error"), "{last}");
    assert!(last.contains("\"status\":\"error\""), "{last}");
    assert!(
        !last.contains("synthetic"),
        "the panic detail must not reach the stream: {last}"
    );

    // The in-flight guard is released: the next run on the same harness starts.
    let second = post_analyze(addr, &token, b"{}");
    assert_eq!(
        second.status,
        202,
        "{}",
        String::from_utf8_lossy(&second.body)
    );

    handle.shutdown();
}

/// A failed analyze reaches the page as a classified failure with the next
/// step, and the home directory in the raw error never rides the wire.
#[test]
fn integration_analyze_failure_frame_carries_a_redacted_classified_failure() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-failure-frame");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);
    let home = dir.display().to_string();
    let raw_home = home.clone();
    let hook: AnalyzeHook = Arc::new(move |_, _, _, _| -> Result<AnalyzeStats, anyhow::Error> {
        let missing = std::io::Error::new(std::io::ErrorKind::NotFound, "synthetic missing");
        Err(anyhow::Error::new(missing).context(format!(
            "read transcripts under {raw_home}/projects/synth-alpha"
        )))
    });
    let config = synthetic_config_with_analyze(&dir, Some(db), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let accepted = post_analyze(addr, &token, b"{}");
    assert_eq!(accepted.status, 202);
    let job_id = accepted.json()["job_id"].as_str().unwrap().to_string();

    let mut sse = open_sse(addr, &token, &job_id);
    let chunks = read_sse_chunks(&mut sse);
    let last = String::from_utf8_lossy(&chunks[chunks.len() - 1]).to_string();
    assert!(last.contains("event: error"), "{last}");
    let data_line = last
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .expect("data line");
    let data: serde_json::Value = serde_json::from_str(data_line).unwrap();
    assert_eq!(data["failure"]["category"], "input_unreadable", "{data}");
    assert_eq!(data["failure"]["action"], "check_inputs", "{data}");
    assert_eq!(data["failure"]["retryable"], true, "{data}");
    let cause = data["failure"]["cause"].as_str().unwrap();
    assert!(cause.contains("[home]"), "{cause}");
    assert!(cause.contains("synthetic missing"), "{cause}");
    assert!(
        !last.contains(&home),
        "the home path must not ride the wire: {last}"
    );

    handle.shutdown();
}

/// A store another process holds a write lock on classifies as `store_busy`
/// from the real SQLite error the store open returns, not from its wording.
#[test]
fn integration_a_locked_store_fails_analyze_as_store_busy() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-store-busy");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);
    // The run opens the store only once the lock is held: the accept path
    // reads the store too, and must not be the one that waits out the lock.
    let (locked_tx, locked_rx) = mpsc::channel::<()>();
    let locked_rx = std::sync::Mutex::new(locked_rx);
    let hook: AnalyzeHook = Arc::new(move |_, _, db: &Path, _| {
        let _ = locked_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
        Store::open(db, OpenMode::ReadWrite)?;
        Ok(AnalyzeStats {
            sessions: 0,
            skipped: 0,
            spans_total: 0,
            surface_count: 0,
            denials: 0,
        })
    });
    let config = synthetic_config_with_analyze(&dir, Some(db.clone()), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let accepted = post_analyze(addr, &token, b"{}");
    assert_eq!(accepted.status, 202);
    let job_id = accepted.json()["job_id"].as_str().unwrap().to_string();
    let holder = rusqlite::Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    locked_tx.send(()).unwrap();
    let mut sse = open_sse(addr, &token, &job_id);
    let chunks = read_sse_chunks(&mut sse);
    let last = String::from_utf8_lossy(&chunks[chunks.len() - 1]).to_string();
    holder.execute_batch("COMMIT;").unwrap();

    assert!(last.contains("event: error"), "{last}");
    assert!(last.contains("\"category\":\"store_busy\""), "{last}");
    assert!(last.contains("\"action\":\"wait_and_retry\""), "{last}");
    assert!(!last.contains(&db.display().to_string()), "{last}");

    handle.shutdown();
}

/// While one job runs, 32 other jobs complete and push it past the history
/// cap. The running job's record must survive the churn and its terminal
/// event must still reach a subscriber that joined before it.
#[test]
fn integration_running_job_survives_thirty_two_completed_evictions() {
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-evict-running");

    // The claude run blocks until released; every opencode run returns at
    // once. Startup auto-refresh (not armed) takes the instant path too.
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let (blocked_tx, blocked_rx) = mpsc::channel::<()>();
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let armed_for_hook = Arc::clone(&armed);
    let stats = AnalyzeStats {
        sessions: 1,
        skipped: 0,
        spans_total: 0,
        surface_count: 0,
        denials: 0,
    };
    // `Receiver` is not `Sync`; the per-harness exclusion means only one
    // claude worker ever locks it, so the mutex never contends.
    let go_rx = std::sync::Mutex::new(go_rx);
    let hook: AnalyzeHook = Arc::new(move |harness: &Harness, _: Option<PathBuf>, _: &Path, _| {
        if armed_for_hook.load(std::sync::atomic::Ordering::SeqCst)
            && matches!(harness, Harness::Claude)
        {
            let _ = blocked_tx.send(());
            let _ = go_rx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .recv();
        }
        Ok(stats)
    });
    let config = synthetic_config_with_analyze(&dir, None, false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    // Startup refresh runs the instant path; wait for it to leave claude free.
    let deadline = Instant::now() + Duration::from_secs(30);
    while handle.state().jobs.is_in_flight(Harness::Claude) {
        assert!(Instant::now() < deadline, "startup refresh never finished");
        std::thread::sleep(Duration::from_millis(25));
    }
    armed.store(true, std::sync::atomic::Ordering::SeqCst);

    // The long-running claude job.
    let running = post_analyze(addr, &token, b"{}");
    assert_eq!(
        running.status,
        202,
        "{}",
        String::from_utf8_lossy(&running.body)
    );
    let running_id = running.json()["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();
    blocked_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the claude worker entered the blocking hook");

    // Its subscriber joins before the churn.
    let mut sse = open_sse(addr, &token, &running_id);
    assert_eq!(sse.status, 200);

    // 32 opencode jobs complete one by one (per-harness exclusion), pushing
    // the history past the cap while the claude job still runs.
    for i in 0..32 {
        let body = serde_json::to_vec(&serde_json::json!({ "harness": "opencode" })).unwrap();
        let resp = post_analyze(addr, &token, &body);
        assert_eq!(
            resp.status,
            202,
            "opencode job {i} refused: {}",
            String::from_utf8_lossy(&resp.body)
        );
        let job_id = resp.json()["job_id"].as_str().expect("job_id").to_string();
        let deadline = Instant::now() + Duration::from_secs(30);
        while handle.state().jobs.is_done(&job_id) != Some(true) {
            assert!(Instant::now() < deadline, "opencode job {i} never finished");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    // The running job's record survived the eviction churn.
    assert_eq!(
        handle.state().jobs.is_done(&running_id),
        Some(false),
        "the running job's record was evicted"
    );

    // Release the running job; its terminal must reach the early subscriber.
    let _ = go_tx.send(());
    let chunks = read_sse_chunks(&mut sse);
    let last = String::from_utf8_lossy(&chunks[chunks.len() - 1]);
    assert!(last.contains("event: done"), "{last}");
    assert_eq!(handle.state().jobs.is_done(&running_id), Some(true));

    handle.shutdown();
}

// ---- Slice 3 Task 2: config.toml GUI editor ----

fn post_config(addr: SocketAddr, token: &str, body: &[u8]) -> HttpResponse {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    send_http(
        addr,
        "POST",
        "/api/config",
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", token),
            ("Content-Type", "application/json"),
        ],
        body,
    )
}

fn get_config(addr: SocketAddr, token: &str) -> HttpResponse {
    send_http(
        addr,
        "GET",
        "/api/config",
        &[("X-Saniwalens-Token", token)],
        &[],
    )
}

#[test]
fn integration_config_get_post_round_trip_over_tcp() {
    let dir = ScratchDir::new("saniwalens-web-config", "roundtrip");
    let handle = ServerHandle::spawn(synthetic_config(&dir, None, false), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    // The config path resolves under the synthetic XDG_CONFIG_HOME.
    let before = get_config(addr, &token);
    assert_eq!(before.status, 200);
    let before_json = before.json();
    assert_eq!(before_json["exists"], false);
    let path = before_json["path"]
        .as_str()
        .expect("config path")
        .to_string();
    assert!(path.starts_with(dir.join("config").display().to_string().as_str()));

    // Seed a hand-edited file with comments and unknown keys.
    let seed = "# hand-kept comment\nunknown_key = 42\ndefault_harness = \"claude\"\n\n[profiles.work]\nharness = \"opencode\"\n";
    std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
    std::fs::write(&path, seed).unwrap();

    // Language toggle "save as default" writes just the language.
    let saved = post_config(addr, &token, br#"{"language":"ja"}"#);
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    assert_eq!(saved.json()["resolved_language"], "ja");

    // Full settings save: harness, profile upsert, comment preservation.
    let updated = post_config(
        addr,
        &token,
        br#"{"default_harness":"kilocode","profiles":{"home":"kilocode"}}"#,
    );
    assert_eq!(updated.status, 200);
    let updated_json = updated.json();
    assert_eq!(updated_json["exists"], true);
    assert_eq!(updated_json["default_harness"], "kilocode");
    assert_eq!(updated_json["language"], "ja");
    assert_eq!(updated_json["profiles"]["work"]["harness"], "opencode");
    assert_eq!(updated_json["profiles"]["home"]["harness"], "kilocode");

    // GET reflects the persisted file; comments and unknown keys survived.
    let after = get_config(addr, &token);
    assert_eq!(after.status, 200);
    assert_eq!(after.json(), updated_json);
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("# hand-kept comment\n"), "{written}");
    assert!(written.contains("unknown_key = 42\n"), "{written}");
    assert!(
        written.contains("default_harness = \"kilocode\"\n"),
        "{written}"
    );
    assert!(written.contains("language = \"ja\"\n"), "{written}");

    // Invalid values are rejected without touching the file.
    for (body, code) in [
        (r#"{"default_harness":"borg"}"#, "invalid_harness"),
        (r#"{"language":"xx"}"#, "invalid_language"),
        (r#"{"profiles":{"bad name":"claude"}}"#, "invalid_profile"),
        (r#"{"profiles":{"x]y":"claude"}}"#, "invalid_profile"),
    ] {
        let rejected = post_config(addr, &token, body.as_bytes());
        assert_eq!(rejected.status, 400, "{body}");
        assert_eq!(rejected.json()["error"]["code"], code, "{body}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

    handle.shutdown();
}

#[test]
fn integration_config_post_guards_over_tcp() {
    let dir = ScratchDir::new("saniwalens-web-config", "guards");
    let handle = ServerHandle::spawn(synthetic_config(&dir, None, false), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);
    let origin = format!("http://127.0.0.1:{}", addr.port());

    // Missing token -> 401.
    let no_token = send_http(
        addr,
        "POST",
        "/api/config",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        br#"{"language":"ja"}"#,
    );
    assert_eq!(no_token.status, 401);

    // Missing Origin -> 403.
    let no_origin = send_http(
        addr,
        "POST",
        "/api/config",
        &[
            ("X-Saniwalens-Token", &token),
            ("Content-Type", "application/json"),
        ],
        br#"{"language":"ja"}"#,
    );
    assert_eq!(no_origin.status, 403);

    // Over-cap body -> 413 via the shared route guard.
    let big = vec![b'x'; MAX_BODY_BYTES + 1];
    let too_big = send_http(
        addr,
        "POST",
        "/api/config",
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", &token),
            ("Content-Type", "application/json"),
        ],
        &big,
    );
    assert_eq!(too_big.status, 413);

    handle.shutdown();

    // Frozen mode rejects the mutation but still serves the read.
    let frozen = ServerHandle::spawn(synthetic_config(&dir, None, true), 0).unwrap();
    let frozen_addr = frozen.addr();
    let frozen_url = frozen.issue_launch_url().unwrap();
    let frozen_token = exchange_token(frozen_addr, &frozen_url);
    let denied = post_config(frozen_addr, &frozen_token, br#"{"language":"ja"}"#);
    assert_eq!(denied.status, 409);
    assert_eq!(denied.json()["error"]["code"], "frozen_mode");
    let readable = get_config(frozen_addr, &frozen_token);
    assert_eq!(readable.status, 200);
    frozen.shutdown();
}

#[test]
fn e2e_analyze_post_sse_completion_reflects_doctor() {
    let dir = ScratchDir::new("saniwalens-web-e2e", "analyze-loop");
    std::fs::create_dir_all(dir.join(".claude").join("projects")).unwrap();

    let (guard, rx) = spawn_web_child(&dir, &["--language", "en"]);
    let url = wait_for_launch_url(&rx);
    let addr = addr_from_url(&url);
    let token = exchange_token(addr, &url);

    let meta = send_http(
        addr,
        "GET",
        "/api/meta",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(meta.status, 200);
    assert_eq!(meta.json()["session_count"], 0);

    // A brand-new synthetic transcript lands after startup: only the explicit
    // POST /api/analyze may ingest it (startup already refreshed on empty input).
    let transcript_dir = dir.join(".claude").join("projects").join("my-app");
    std::fs::create_dir_all(&transcript_dir).unwrap();
    std::fs::write(
        transcript_dir.join("e2e-session-1.jsonl"),
        "{\"type\":\"user\",\"timestamp\":\"2026-10-03T01:00:00.000Z\",\"message\":{\"content\":\"fix typo in main.rs\"}}\n",
    )
    .unwrap();

    let accepted = post_analyze(addr, &token, b"{}");
    assert_eq!(accepted.status, 202);
    let job_id = accepted.json()["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();

    let mut sse = open_sse(addr, &token, &job_id);
    assert_eq!(sse.status, 200);
    let chunks = read_sse_chunks(&mut sse);
    let all = chunks
        .iter()
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<String>();
    assert!(all.contains("event: started"), "{all}");
    assert!(all.contains("event: done"), "{all}");
    assert!(all.contains("\"sessions\":1"), "{all}");

    let doctor = send_http(
        addr,
        "GET",
        "/api/views/doctor",
        &[("X-Saniwalens-Token", &token)],
        &[],
    );
    assert_eq!(doctor.status, 200);
    assert_eq!(doctor.json()["session_count"], 1);

    terminate_web_child(guard);
}

// ---- Slice 3 Task 3: cleanup manager (list + keep-N sweep) ----

fn post_cleanup(addr: SocketAddr, token: &str, body: &[u8]) -> HttpResponse {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    send_http(
        addr,
        "POST",
        "/api/cleanup",
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", token),
            ("Content-Type", "application/json"),
        ],
        body,
    )
}

fn get_cleanup(addr: SocketAddr, token: &str) -> HttpResponse {
    send_http(
        addr,
        "GET",
        "/api/cleanup",
        &[("X-Saniwalens-Token", token)],
        &[],
    )
}

fn stamp_mtime(path: &Path, secs: u64) {
    use std::time::{Duration, SystemTime};
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn integration_cleanup_get_preview_sweep_get_round_trip_over_tcp() {
    let dir = ScratchDir::new("saniwalens-web-cleanup", "roundtrip");
    let plans = dir.join("state").join("saniwalens").join("plans");
    let backups = dir.join("state").join("saniwalens").join("backups");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::create_dir_all(&backups).unwrap();
    for (name, body, secs) in [
        ("plan-oldest.md", "old", 100),
        ("plan-mid.md", "mid!", 200),
        ("plan-newest.md", "newest!", 300),
    ] {
        std::fs::write(plans.join(name), body).unwrap();
        stamp_mtime(&plans.join(name), secs);
    }
    let generation = backups.join("2026-01-01T00-00-00");
    std::fs::create_dir_all(&generation).unwrap();
    std::fs::write(generation.join("a.md"), "12345").unwrap();

    let handle = ServerHandle::spawn(synthetic_config(&dir, None, false), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    // GET: both areas listed with names, sizes, mtimes, and totals.
    let listed = get_cleanup(addr, &token);
    assert_eq!(listed.status, 200);
    let listed_json = listed.json();
    assert_eq!(listed_json["total_count"], 4);
    assert_eq!(listed_json["total_bytes"], 3 + 4 + 7 + 5);
    let areas = listed_json["areas"].as_array().unwrap();
    assert_eq!(areas[0]["area"], "plans");
    assert_eq!(areas[0]["count"], 3);
    // Newest-first display order.
    assert_eq!(areas[0]["entries"][0]["name"], "plan-newest.md");
    assert_eq!(areas[0]["entries"][2]["name"], "plan-oldest.md");
    assert!(
        areas[0]["entries"][0]["modified"]
            .as_str()
            .unwrap()
            .starts_with("1970-01-01T00:05:00")
    );
    assert_eq!(areas[1]["area"], "backups");
    assert_eq!(areas[1]["count"], 1);
    assert_eq!(areas[1]["total_bytes"], 5);

    // POST dry_run: preview names the oldest victim and frees nothing.
    let preview = post_cleanup(addr, &token, br#"{"keep":2,"dry_run":true}"#);
    assert_eq!(preview.status, 200);
    let preview_json = preview.json();
    assert_eq!(preview_json["dry_run"], true);
    assert_eq!(preview_json["victim_count"], 1);
    assert_eq!(preview_json["freed_bytes"], 3);
    assert!(plans.join("plan-oldest.md").exists());

    // POST real: the oldest generation is deleted, the newest two stay.
    let swept = post_cleanup(addr, &token, br#"{"keep":2,"dry_run":false}"#);
    assert_eq!(swept.status, 200);
    let swept_json = swept.json();
    assert_eq!(swept_json["victim_count"], 1);
    assert!(!plans.join("plan-oldest.md").exists());
    assert!(plans.join("plan-mid.md").exists());
    assert!(plans.join("plan-newest.md").exists());

    // GET again: the listing reflects the sweep.
    let relisted = get_cleanup(addr, &token);
    assert_eq!(relisted.status, 200);
    let relisted_json = relisted.json();
    assert_eq!(relisted_json["total_count"], 3);
    assert_eq!(relisted_json["areas"][0]["count"], 2);

    // keep boundary rejections over TCP.
    for (body, code) in [
        (r#"{"keep":-1,"dry_run":true}"#, "invalid_keep"),
        (r#"{"keep":2}"#, "invalid_dry_run"),
        (r#"not json"#, "invalid_json"),
    ] {
        let rejected = post_cleanup(addr, &token, body.as_bytes());
        assert_eq!(rejected.status, 400, "{body}");
        assert_eq!(rejected.json()["error"]["code"], code, "{body}");
    }

    handle.shutdown();
}

#[test]
fn integration_cleanup_guards_over_tcp() {
    let dir = ScratchDir::new("saniwalens-web-cleanup", "guards");
    let handle = ServerHandle::spawn(synthetic_config(&dir, None, false), 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);
    let origin = format!("http://127.0.0.1:{}", addr.port());

    // Missing token -> 401.
    let no_token = send_http(
        addr,
        "POST",
        "/api/cleanup",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        br#"{"keep":2,"dry_run":true}"#,
    );
    assert_eq!(no_token.status, 401);

    // Missing Origin -> 403.
    let no_origin = send_http(
        addr,
        "POST",
        "/api/cleanup",
        &[
            ("X-Saniwalens-Token", &token),
            ("Content-Type", "application/json"),
        ],
        br#"{"keep":2,"dry_run":true}"#,
    );
    assert_eq!(no_origin.status, 403);

    // Over-cap body -> 413 via the shared route guard.
    let big = vec![b'x'; MAX_BODY_BYTES + 1];
    let too_big = send_http(
        addr,
        "POST",
        "/api/cleanup",
        &[
            ("Origin", &origin),
            ("X-Saniwalens-Token", &token),
            ("Content-Type", "application/json"),
        ],
        &big,
    );
    assert_eq!(too_big.status, 413);

    handle.shutdown();

    // Frozen mode rejects the mutation but still serves the read.
    let frozen = ServerHandle::spawn(synthetic_config(&dir, None, true), 0).unwrap();
    let frozen_addr = frozen.addr();
    let frozen_url = frozen.issue_launch_url().unwrap();
    let frozen_token = exchange_token(frozen_addr, &frozen_url);
    let denied = post_cleanup(frozen_addr, &frozen_token, br#"{"keep":2,"dry_run":true}"#);
    assert_eq!(denied.status, 409);
    assert_eq!(denied.json()["error"]["code"], "frozen_mode");
    let readable = get_cleanup(frozen_addr, &frozen_token);
    assert_eq!(readable.status, 200);
    frozen.shutdown();
}

#[test]
fn integration_optimize_asset_served_with_safe_ui_contract() {
    // Slice 4 Task 4: the optimize module ships as a first-class embedded
    // asset and advertises the new nav tab in both dictionaries.
    let dir = ScratchDir::new("saniwalens-web-optimize", "asset");
    let handle = ServerHandle::spawn(synthetic_config(&dir, None, false), 0).unwrap();
    let addr = handle.addr();

    let optimize = send_http(addr, "GET", "/assets/optimize.js", &[], &[]);
    assert_eq!(optimize.status, 200);
    assert_eq!(
        optimize.header("Content-Type"),
        Some("application/javascript; charset=utf-8")
    );
    let body = String::from_utf8(optimize.body.clone()).expect("optimize.js is UTF-8");
    assert!(body.contains("X-Saniwalens-Token"), "header-token SSE");
    assert!(!body.contains("?token="), "no token in query");
    for marker in [
        "diff-add",
        "diff-del",
        "diff-same",
        "fence_note",
        "proposal-only",
    ] {
        assert!(body.contains(marker), "missing UI marker {marker}");
    }
    assert!(
        !body.to_ascii_lowercase().contains("innerhtml"),
        "optimize UI must use textContent only"
    );

    let i18n = send_http(addr, "GET", "/assets/i18n.js", &[], &[]);
    assert_eq!(i18n.status, 200);
    let dict = String::from_utf8(i18n.body.clone()).expect("i18n.js is UTF-8");
    assert!(dict.contains("\"nav.optimize\""), "optimize nav tab key");

    handle.shutdown();
}

/// Split SSE chunks into `(event, data)` frames in stream order.
fn sse_frames(chunks: &[Vec<u8>]) -> Vec<(String, serde_json::Value)> {
    let text: String = chunks
        .iter()
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect();
    text.split("\n\n")
        .filter_map(|frame| {
            let mut event = None;
            let mut data = None;
            for line in frame.lines() {
                if let Some(name) = line.strip_prefix("event: ") {
                    event = Some(name.trim().to_string());
                } else if let Some(payload) = line.strip_prefix("data: ") {
                    data = serde_json::from_str(payload.trim()).ok();
                }
            }
            Some((event?, data?))
        })
        .collect()
}

fn wait_done(handle: &ServerHandle, job_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while handle.state().jobs.is_done(job_id) != Some(true) {
        assert!(Instant::now() < deadline, "job {job_id} never finished");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The analyze job streams `started → progress* → done`, and its progress
/// frames carry the stages and counts the pipeline reported.
#[test]
fn integration_analyze_streams_stage_progress_between_started_and_done() {
    use saniwalens::core::progress::{ProgressUpdate, Stage};
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-progress-order");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let hook: AnalyzeHook = Arc::new(|_, _, _, progress| {
        for done in 0..=3 {
            progress.report(ProgressUpdate::counted(Stage::Read, done, 3));
        }
        progress.report(ProgressUpdate::stage(Stage::Surfaces));
        progress.report(ProgressUpdate::stage(Stage::Store));
        Ok(AnalyzeStats {
            sessions: 3,
            skipped: 0,
            spans_total: 7,
            surface_count: 2,
            denials: 0,
        })
    });
    let config = synthetic_config_with_analyze(&dir, Some(db), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let resp = post_analyze(addr, &token, b"{}");
    assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
    let job_id = resp.json()["job_id"].as_str().expect("job_id").to_string();
    wait_done(&handle, &job_id);

    let mut sse = open_sse(addr, &token, &job_id);
    let frames = sse_frames(&read_sse_chunks(&mut sse));
    let names: Vec<&str> = frames.iter().map(|(event, _)| event.as_str()).collect();
    assert_eq!(names.first(), Some(&"started"), "{names:?}");
    assert_eq!(names.last(), Some(&"done"), "{names:?}");
    assert!(
        names[1..names.len() - 1]
            .iter()
            .all(|name| *name == "progress"),
        "{names:?}"
    );
    let stages: Vec<&str> = frames
        .iter()
        .filter(|(event, _)| event == "progress")
        .filter_map(|(_, data)| data["stage"].as_str())
        .collect();
    assert_eq!(stages.first(), Some(&"read"), "{stages:?}");
    assert!(stages.contains(&"surfaces"), "{stages:?}");
    assert_eq!(stages.last(), Some(&"store"), "{stages:?}");
    let read = frames
        .iter()
        .find(|(_, data)| data["stage"] == "read")
        .expect("a read frame");
    assert_eq!(read.1["total"], 3);
    let done = &frames.last().unwrap().1;
    assert_eq!(done["stats"]["sessions"], 3);
    assert_eq!(done["stats"]["spans_total"], 7);
    assert_eq!(done["stats"]["surface_count"], 2);

    handle.shutdown();
}

/// A stage that reports nothing for several seconds still streams heartbeat
/// `progress` frames, restating the stage, so the stream is never silent for
/// more than 2s as a live reader sees it; none of the beats stay in the
/// replay history.
#[test]
fn integration_a_slow_analyze_stage_streams_heartbeats() {
    use saniwalens::core::progress::{ProgressUpdate, Stage};
    let dir = ScratchDir::new("saniwalens-web-int", "analyze-heartbeat");
    let db = dir.join("store.db");
    seed_synthetic_store(&db);

    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let entered_tx = std::sync::Mutex::new(entered_tx);
    let hook: AnalyzeHook = Arc::new(move |_, _, _, progress| {
        progress.report(ProgressUpdate::stage(Stage::Store));
        let _ = entered_tx.lock().unwrap().send(());
        std::thread::sleep(Duration::from_millis(5000));
        Ok(AnalyzeStats {
            sessions: 0,
            skipped: 0,
            spans_total: 0,
            surface_count: 0,
            denials: 0,
        })
    });
    let config = synthetic_config_with_analyze(&dir, Some(db), false, hook);
    let handle = ServerHandle::spawn(config, 0).unwrap();
    let addr = handle.addr();
    let launch_url = handle.issue_launch_url().unwrap();
    let token = exchange_token(addr, &launch_url);

    let resp = post_analyze(addr, &token, b"{}");
    assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
    let job_id = resp.json()["job_id"].as_str().expect("job_id").to_string();
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the worker entered the slow stage");
    let mut sse = open_sse(addr, &token, &job_id);
    // Time each frame as it arrives on the socket: the gap a live reader
    // sees is the server's guarantee, independent of any client repaint.
    let mut timed: Vec<(Instant, String, serde_json::Value)> = Vec::new();
    loop {
        let chunk = read_one_sse_chunk(&mut sse);
        let at = Instant::now();
        let frames = sse_frames(&[chunk]);
        let terminal = frames
            .iter()
            .any(|(event, _)| event == "done" || event == "error");
        timed.extend(frames.into_iter().map(|(event, data)| (at, event, data)));
        if terminal {
            break;
        }
    }
    let worst = timed
        .windows(2)
        .map(|pair| pair[1].0 - pair[0].0)
        .max()
        .expect("more than one frame");
    let summary: Vec<(&String, &serde_json::Value)> =
        timed.iter().map(|(_, event, data)| (event, data)).collect();
    assert!(
        worst <= Duration::from_secs(2),
        "the stream went silent for {worst:?}: {summary:?}"
    );
    let beats: Vec<&serde_json::Value> = timed
        .iter()
        .filter(|(_, event, data)| event == "progress" && data["heartbeat"] == true)
        .map(|(_, _, data)| data)
        .collect();
    assert!(beats.len() >= 2, "too few heartbeats in {summary:?}");
    assert!(beats.iter().all(|beat| beat["stage"] == "store"));
    assert!(beats[0]["elapsed_ms"].as_u64().unwrap() >= 1500);

    let mut replay = open_sse(addr, &token, &job_id);
    let replayed = sse_frames(&read_sse_chunks(&mut replay));
    assert!(
        replayed.iter().all(|(_, data)| data["heartbeat"] != true),
        "heartbeats leaked into the replay history: {replayed:?}"
    );

    handle.shutdown();
}
