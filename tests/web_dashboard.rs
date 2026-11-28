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

use saniwalens::adapter::harness::Harness;
use saniwalens::core::optimize::AdvisorLanguage;
use saniwalens::core::span::{SessionStart, Source, Span};
use saniwalens::core::subagent::SubagentRun;
use saniwalens::core::surface::{LoadMode, Scope, Surface};
use saniwalens::core::usage::UsageEvent;
use saniwalens::session_env::{EnvRoots, LanguageSource};
use saniwalens::store::{IngestBatch, OpenMode, SessionMeta, Store};
use saniwalens::web::{CSP_HEADER_VALUE, MAX_BODY_BYTES, ServerHandle, WebStateConfig};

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
        now: Instant::now,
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
