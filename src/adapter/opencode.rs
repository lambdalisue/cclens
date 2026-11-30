//! Parse opencode session data (SQLite `message`/`part` rows) into domain records.
//!
//! `parse_session` is pure over the rows' JSON — reading the database file is a
//! thin shell around it. See `docs/specs/session-format-opencode.md`. Like the
//! Claude Code adapter it deserializes defensively: only the needed fields,
//! unknown types ignored, missing optional ones tolerated.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::adapter::harness::{
    AnalyzeStats, Harness, ParsedSession, Site, load_agents, load_claude_md, load_commands,
    load_skills_deduped,
};
use crate::adapter::transcript::{
    ToolError, WorkEvent, clean_truncate, resolve_usage_field, warn_dropped_usage_fields,
};
use crate::core::friction::classify_error;
use crate::core::path::basename;
use crate::core::progress::ProgressSink;
use crate::core::span::{
    DEFAULT_IDLE_GAP_MS, Record, RecordKind, Source, extract_spans, session_start,
};
use crate::core::subagent::SubagentRun;
use crate::core::surface::{LoadMode, Scope, Surface};
use crate::core::usage::{attribute_subagents, extract_usage_events, output_tokens};
use crate::session_env::{home_dir, xdg_from_env};
use crate::store::SessionMeta;

/// The model label when a message names none — honest, never a guess.
const UNKNOWN_MODEL: &str = "unknown";

/// The analysis semantics the opencode rows were built with. **Bump it
/// whenever opencode extraction changes what an unchanged database yields.**
/// It lives apart from the shared `CLAUDE_ANALYZER_VERSION` (`adapter::transcript`) on
/// purpose: an opencode-only change must never force every Claude Code user
/// through a full re-analyze. Stored under its own `meta` key.
pub const OPENCODE_ANALYZER_VERSION: &str = "6";

/// The `meta` key holding the opencode analysis semantics.
pub const OPENCODE_ANALYZER_META_KEY: &str = "opencode_analyzer_version";

/// One `message` row: the columns plus its JSON `data` blob.
pub struct MessageRow<'a> {
    pub id: &'a str,
    pub session_id: &'a str,
    pub time_created_ms: i64,
    pub parent_id: Option<&'a str>,
    pub data: &'a Value,
}

/// One `part` row: the columns plus its JSON `data` blob.
pub struct PartRow<'a> {
    pub id: &'a str,
    pub message_id: &'a str,
    pub session_id: &'a str,
    pub time_created_ms: i64,
    pub data: &'a Value,
}

/// Parse one session's rows into domain records, in transcript order.
///
/// Messages order by `time_created` (ties by id); within a message the
/// part-derived records come before that message's own cost record, so a span
/// opens at its invocation and includes the calling turn's cost. The cost
/// record is stamped with the turn's *end* (the latest part time, falling
/// back to the message time) — stamping it with the turn's start would invert
/// the stream whenever tools ran after the message was created, producing
/// negative durations. See `docs/specs/session-format-opencode.md`.
pub fn parse_session(messages: &[MessageRow], parts: &[PartRow]) -> Vec<Record> {
    let mut ordered: Vec<&MessageRow> = messages.iter().collect();
    ordered.sort_by_key(|m| (m.time_created_ms, m.id));

    let mut by_message: std::collections::HashMap<&str, Vec<&PartRow>> =
        std::collections::HashMap::new();
    for part in parts {
        by_message.entry(part.message_id).or_default().push(part);
    }
    for list in by_message.values_mut() {
        list.sort_by_key(|p| (part_time(p), p.id));
    }

    let mut records = Vec::new();
    let mut dropped_usage_fields = 0usize;
    for message in ordered {
        let role = message
            .data
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("");
        let message_parts: &[&PartRow] =
            by_message.get(message.id).map(Vec::as_slice).unwrap_or(&[]);
        match role {
            "user" => {
                let has_turn = message_parts.iter().any(|part| {
                    matches!(
                        part.data.get("type").and_then(Value::as_str),
                        Some("text") | Some("file")
                    )
                });
                if has_turn {
                    records.push(Record {
                        timestamp_ms: message.time_created_ms,
                        kind: RecordKind::HumanTurn,
                    });
                }
            }
            "assistant" => {
                for part in message_parts {
                    if let Some(kind) = part_record_kind(part, message) {
                        records.push(Record {
                            timestamp_ms: part_time(part),
                            kind,
                        });
                    }
                }
                let turn_end = message_parts
                    .iter()
                    .map(|part| part_time(part))
                    .max()
                    .unwrap_or(message.time_created_ms)
                    .max(message.time_created_ms);
                let (cost, dropped) = assistant_record(message, turn_end);
                dropped_usage_fields += dropped;
                records.push(cost);
            }
            _ => {}
        }
    }
    warn_dropped_usage_fields(dropped_usage_fields);
    records
}

/// One failed tool call per `part` whose `state.status` is `"error"`: its
/// friction category, a readable excerpt, the originating tool, and the call's
/// target from its input (`filePath` first — opencode spells it camelCase).
pub fn extract_tool_errors(parts: &[PartRow]) -> Vec<ToolError> {
    let mut errors = Vec::new();
    for part in parts {
        let state = part.data.get("state");
        if state.and_then(|s| s.get("status")).and_then(Value::as_str) != Some("error") {
            continue;
        }
        let text = state
            .and_then(|s| s.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let input = state.and_then(|s| s.get("input"));
        errors.push(ToolError {
            epoch_ms: part_time(part),
            category: classify_error(text),
            excerpt: clean_truncate(text),
            tool: part_tool(part).unwrap_or("unknown").to_string(),
            target: tool_target(input),
        });
    }
    errors
}

/// One unit of work opencode performed: a Bash command's leading word or an
/// Edit/Write target's basename (with the full path alongside, as for Claude
/// Code work events).
pub fn extract_work_events(parts: &[PartRow]) -> Vec<WorkEvent> {
    let mut events = Vec::new();
    for part in parts {
        if part.data.get("type").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let input = part.data.get("state").and_then(|s| s.get("input"));
        match part_tool(part) {
            Some("bash") => {
                if let Some(cmd) = input
                    .and_then(|i| i.get("command"))
                    .and_then(Value::as_str)
                    .and_then(|c| c.split_whitespace().next())
                {
                    events.push(WorkEvent {
                        epoch_ms: part_time(part),
                        kind: "bash_cmd",
                        id: cmd.to_string(),
                        path: None,
                    });
                }
            }
            Some("edit") | Some("write") => {
                let path = tool_target(input);
                if !path.is_empty() {
                    events.push(WorkEvent {
                        epoch_ms: part_time(part),
                        kind: "file_edit",
                        id: basename(&path).to_string(),
                        path: Some(path),
                    });
                }
            }
            _ => {}
        }
    }
    events
}

/// When a part ran: its own `state.time.start`, else its row timestamp.
fn part_time(part: &PartRow<'_>) -> i64 {
    part.data
        .get("state")
        .and_then(|s| s.get("time"))
        .and_then(|t| t.get("start"))
        .and_then(Value::as_i64)
        .unwrap_or(part.time_created_ms)
}

/// A whole opencode database, read into owned rows. The CLI shell calls
/// `read_database` once and lends the rows to the pure mapping above, so no
/// SQL leaks past the adapter (`docs/specs/harness.md`). The snapshot is
/// resident for the whole analyze — its message and part data at full size,
/// transiently about twice that while each text blob converts to its owned
/// `Value` — with no size gate: refusing a database would drop every session
/// at once, and bounding the residency means a per-session streaming read,
/// a redesign of this seam and of the `child_costs` prepass, not a cap.
pub struct Snapshot {
    pub sessions: Vec<SnapshotSession>,
    pub messages: Vec<SnapshotMessage>,
    pub parts: Vec<SnapshotPart>,
}

/// One `session` row: identity plus the fingerprint and project root.
pub struct SnapshotSession {
    pub id: String,
    pub slug: String,
    pub directory: String,
    pub time_created_ms: i64,
    pub time_updated_ms: i64,
}

/// One `message` row with its parsed JSON blob.
pub struct SnapshotMessage {
    pub id: String,
    pub session_id: String,
    pub time_created_ms: i64,
    pub data: Value,
}

/// One `part` row with its parsed JSON blob.
pub struct SnapshotPart {
    pub id: String,
    pub message_id: String,
    pub session_id: String,
    pub time_created_ms: i64,
    pub data: Value,
}

/// Read an opencode database file into a snapshot. Opened read-only: analysis
/// must never mutate the harness's own data. Rows whose `data` blob is not
/// readable JSON are skipped, never fatal — the database stays queryable even
/// when one row comes from a newer opencode.
pub fn read_database(path: &Path) -> Result<Snapshot> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("open opencode database {}", path.display()))?;

    let mut sessions = Vec::new();
    let mut statement = conn.prepare(
        "SELECT id, slug, directory, time_created, time_updated
         FROM session ORDER BY time_created",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        sessions.push(SnapshotSession {
            id: row.get(0)?,
            slug: row.get(1)?,
            directory: row.get(2)?,
            time_created_ms: row.get(3)?,
            time_updated_ms: row.get(4)?,
        });
    }

    // Copy the text out of SQLite before parsing it: the parsed `Value`s are
    // owned by the snapshot, not borrowed from a row that is already gone.
    let texts: Vec<(String, String, i64, String)> = conn
        .prepare("SELECT id, session_id, time_created, data FROM message ORDER BY time_created")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut messages = Vec::new();
    for (id, session_id, time_created_ms, data) in texts {
        let Ok(data) = serde_json::from_str(&data) else {
            continue;
        };
        messages.push(SnapshotMessage {
            id,
            session_id,
            time_created_ms,
            data,
        });
    }

    let texts: Vec<(String, String, String, i64, String)> = conn
        .prepare(
            "SELECT id, message_id, session_id, time_created, data
             FROM part ORDER BY time_created",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut parts = Vec::new();
    for (id, message_id, session_id, time_created_ms, data) in texts {
        let Ok(data) = serde_json::from_str(&data) else {
            continue;
        };
        parts.push(SnapshotPart {
            id,
            message_id,
            session_id,
            time_created_ms,
            data,
        });
    }

    Ok(Snapshot {
        sessions,
        messages,
        parts,
    })
}

/// Build a `command` surface from one custom-command file. Commands run on
/// demand; only the frontmatter `description` is startup-listed, so the load
/// mode is `StartupDescription` — the same assumption as a skill body (see
/// `docs/specs/config-format-opencode.md`).
pub fn command_surface(id: &str, config_path: &str, content: &str, scope: &Scope) -> Surface {
    Surface {
        kind: "command".to_string(),
        id: id.to_string(),
        scope: scope.clone(),
        config_path: config_path.to_string(),
        static_tokens: Some(crate::adapter::config::approx_tokens(content)),
        startup_tokens: Some(description_tokens(content)),
        load_mode: LoadMode::StartupDescription,
        paths: Vec::new(),
        description: frontmatter_description(content),
    }
}

/// Build an `agent` surface from one custom-agent file. Like commands, only
/// the description loads at startup.
pub fn agent_surface(id: &str, config_path: &str, content: &str, scope: &Scope) -> Surface {
    Surface {
        kind: "agent".to_string(),
        id: id.to_string(),
        scope: scope.clone(),
        config_path: config_path.to_string(),
        static_tokens: Some(crate::adapter::config::approx_tokens(content)),
        startup_tokens: Some(description_tokens(content)),
        load_mode: LoadMode::StartupDescription,
        paths: Vec::new(),
        description: frontmatter_description(content),
    }
}

/// The startup weight of a description-listed surface: its frontmatter
/// `description`, or zero when it declares none.
fn description_tokens(content: &str) -> u64 {
    frontmatter_description(content).map_or(0, |d| crate::adapter::config::approx_tokens(&d))
}

/// The YAML frontmatter block of a markdown file, without its `---` fences.
/// The block ends at the first line that is *only* dashes.
fn frontmatter(content: &str) -> Option<&str> {
    let opened = content.trim_start().strip_prefix("---")?;
    let body = &opened[opened.find('\n')? + 1..];
    let mut end = 0;
    for line in body.split_inclusive('\n') {
        if line.trim() == "---" {
            return Some(&body[..end]);
        }
        end += line.len();
    }
    None
}

/// The frontmatter `description`, folded with its indented continuation
/// lines. Parsed defensively and opencode-side: a plain or quoted scalar, or
/// a block scalar; a missing key yields `None`.
fn frontmatter_description(content: &str) -> Option<String> {
    let mut lines = frontmatter(content)?.lines();
    let first = loop {
        match lines.next()?.strip_prefix("description:") {
            Some(value) => break value.trim(),
            None => continue,
        }
    };
    let block = first.starts_with('>') || first.starts_with('|');
    let mut folded: Vec<&str> = Vec::new();
    if !(first.is_empty() || block) {
        folded.push(first);
    }
    folded.extend(
        lines
            .take_while(|line| line.trim().is_empty() || line.starts_with([' ', '\t']))
            .map(|line| line.trim())
            .filter(|line| !line.is_empty()),
    );
    if folded.is_empty() {
        return None;
    }
    let value = folded.join(" ");
    Some(unquote(&value).to_string())
}

/// Strip one layer of matching surrounding quotes, if present.
fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// Read every `*.md` command file in a directory into surfaces, keyed by file
/// stem. A missing directory yields nothing.
pub fn read_command_surfaces(dir: &Path, scope: &Scope) -> Vec<Surface> {
    read_markdown_surfaces(dir, scope, command_surface)
}

/// Read every `*.md` agent file in a directory into surfaces, keyed by file
/// stem. A missing directory yields nothing.
pub fn read_agent_surfaces(dir: &Path, scope: &Scope) -> Vec<Surface> {
    read_markdown_surfaces(dir, scope, agent_surface)
}

fn read_markdown_surfaces(
    dir: &Path,
    scope: &Scope,
    build: fn(&str, &str, &str, &Scope) -> Surface,
) -> Vec<Surface> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                let id = path.file_stem()?.to_str()?.to_string();
                let content = std::fs::read_to_string(&path).ok()?;
                Some(build(&id, &path.display().to_string(), &content, scope))
            } else {
                None
            }
        })
        .collect()
}

/// The opencode global config sites, as data (`adapter::harness::Site`):
/// opencode-native first, then the compatible homes opencode also loads. No
/// global `AGENTS.md` — whether opencode loads one is unverified
/// (`docs/specs/config-format-opencode.md`).
pub(crate) fn global_sites(config_dir: &Path, home: Option<&Path>) -> Vec<Site> {
    let mut sites = vec![
        Site::new(config_dir.join("command"), load_commands),
        Site::new(config_dir.join("agent"), load_agents),
        Site::new(config_dir.join("skills"), load_skills_deduped),
    ];
    if let Some(home) = home {
        sites.push(Site::new(
            home.join(".claude").join("skills"),
            load_skills_deduped,
        ));
        sites.push(Site::new(
            home.join(".agents").join("skills"),
            load_skills_deduped,
        ));
    }
    sites
}

/// Read all installed config (global scope) into one surface list — the
/// direct entry point the catalog tests drive; `analyze` goes through
/// `adapter::harness::catalog_surfaces`, which loads the same rows under the
/// scope it builds. `seen` dedups skill definitions across sites.
pub fn read_global_surfaces(
    config_dir: &Path,
    home: Option<&Path>,
    seen: &mut HashSet<PathBuf>,
) -> Vec<Surface> {
    crate::adapter::harness::load_sites(&global_sites(config_dir, home), &Scope::Global, home, seen)
}

/// The opencode per-project config sites, as data: the `.opencode` pair, the
/// three skills sites under the root, and the repo `AGENTS.md`.
pub(crate) fn project_sites(root: &Path) -> Vec<Site> {
    let opencode = root.join(".opencode");
    vec![
        Site::new(opencode.join("command"), load_commands),
        Site::new(opencode.join("agent"), load_agents),
        Site::new(opencode.join("skills"), load_skills_deduped),
        Site::new(root.join(".claude").join("skills"), load_skills_deduped),
        Site::new(root.join(".agents").join("skills"), load_skills_deduped),
        Site::with_payload(
            root.to_path_buf(),
            load_claude_md,
            &[("AGENTS.md", "AGENTS.md")],
        ),
    ]
}

/// Read one project's opencode config into surfaces — the direct entry point
/// the catalog tests drive (see `read_global_surfaces`). `seen` skips skill
/// definitions already catalogued from the global sites.
pub fn read_project_surfaces(
    root: &Path,
    project: &str,
    home: Option<&Path>,
    seen: &mut HashSet<PathBuf>,
) -> Vec<Surface> {
    crate::adapter::harness::load_sites(
        &project_sites(root),
        &Scope::Project(project.to_string()),
        home,
        seen,
    )
}

/// Add one skills site's `skills/*/SKILL.md` surfaces, deduped by canonical
/// path: the six documented sites may reach one shared directory through
/// symlinks (`.opencode/skills -> ../.agents/skills` is the observed shape),
/// and one definition must count once no matter which site reaches it.
/// A part's tool name, when it is a `tool` part.
fn part_tool<'a>(part: &PartRow<'a>) -> Option<&'a str> {
    if part.data.get("type").and_then(Value::as_str) != Some("tool") {
        return None;
    }
    part.data.get("tool").and_then(Value::as_str)
}

/// Classify one `tool` part into a domain record, or `None` for the kinds
/// that are not usage: `skill_use` (context loading, not invocation) and
/// `subtask` (the child-side mirror of a `task` spawn).
fn part_record_kind(part: &PartRow<'_>, message: &MessageRow<'_>) -> Option<RecordKind> {
    match part_tool(part)? {
        "skill" => {
            let skill = part
                .data
                .get("state")?
                .get("input")?
                .get("name")?
                .as_str()?
                .to_string();
            Some(RecordKind::SkillInvocation {
                skill,
                source: Source::Tool,
            })
        }
        "task" => {
            let input = part.data.get("state").and_then(|s| s.get("input"));
            let agent = input
                .and_then(|i| i.get("subagent_type"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            Some(RecordKind::AgentSpawn {
                agent,
                tool_use_id: part
                    .data
                    .get("callID")
                    .and_then(Value::as_str)
                    .map(String::from),
                prompt_id: message.parent_id.map(String::from),
            })
        }
        "skill_use" => None,
        tool => Some(RecordKind::ToolUse {
            tool: tool.to_string(),
        }),
    }
}

/// One `task` tool part's link to the subagent session it started, read from
/// the part's own `state.metadata.sessionId` — the child session id the
/// parent names. opencode runs subagents in-session, so there is no sidecar
/// transcript: the run's cost is the child session's own output tokens, and
/// its locator is `opencode:<child session id>` (joinable back to
/// `sessions.id` by stripping the prefix).
fn task_runs(
    parts: &[PartRow],
    sessions: &std::collections::HashMap<&str, &SnapshotSession>,
    costs: &std::collections::HashMap<&str, u64>,
    session_id: &str,
    mut ordinal: usize,
) -> Vec<SubagentRun> {
    let mut runs = Vec::new();
    for part in parts {
        if part_tool(part) != Some("task") {
            continue;
        }
        let state = part.data.get("state");
        let input = state.and_then(|s| s.get("input"));
        let child = state
            .and_then(|s| s.get("metadata"))
            .and_then(|m| m.get("sessionId"))
            .and_then(|v| v.as_str());
        let Some(child) = child else { continue };
        let Some(child_session) = sessions.get(child) else {
            // Names a session that is not in this snapshot (pruned, or a
            // different file's): no cost to attribute anywhere. Dropped, not
            // guessed — the session totals still carry the spend.
            continue;
        };
        let call_id = part.data.get("callID").and_then(|v| v.as_str());
        let agent_id = call_id
            .map(str::to_string)
            .unwrap_or_else(|| format!("{session_id}#task-{ordinal}"));
        ordinal += 1;
        runs.push(SubagentRun {
            agent: Some(
                input
                    .and_then(|i| i.get("subagent_type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
            ),
            agent_id,
            run_path: format!("opencode:{child}"),
            tool_use_id: call_id.map(str::to_string),
            parent_agent_id: None,
            spawn_depth: 1,
            model: state
                .and_then(|s| s.get("metadata"))
                .and_then(|m| m.get("model"))
                .and_then(|m| m.get("modelID"))
                .and_then(|v| v.as_str())
                .map(str::to_string),
            prompt_id: None,
            out_tokens: costs.get(child).copied().unwrap_or(0),
            started_epoch_ms: child_session.time_created_ms,
            root_tool_use_id: call_id.map(str::to_string),
        });
    }
    runs
}
/// One assistant message's cost row. Message-level tokens are authoritative
/// (at most one `step-finish` part echoes them), so parts are never summed.
/// `prompt_size` mirrors the Claude Code sum — see
/// `docs/specs/session-format-opencode.md`. Stamped with the turn's end (see
/// `parse_session`), not the message creation time. Each token field resolves
/// through [`resolve_usage_field`] — the database blob is untrusted input, and
/// a field that is not a non-negative integer (over the realistic ceiling,
/// negative, fractional) reads as 0 and counts one drop.
fn assistant_record(message: &MessageRow<'_>, turn_end_ms: i64) -> (Record, usize) {
    let tokens = message.data.get("tokens");
    let number = |key: &str| resolve_usage_field(tokens.and_then(|t| t.get(key)));
    let cache = tokens.and_then(|t| t.get("cache"));
    let cached = |key: &str| resolve_usage_field(cache.and_then(|c| c.get(key)));
    let (input, d1) = number("input");
    let (cache_read, d2) = cached("read");
    let (cache_write, d3) = cached("write");
    let (output, d4) = number("output");
    let record = Record {
        timestamp_ms: turn_end_ms,
        kind: RecordKind::Assistant {
            prompt_size: input.saturating_add(cache_read).saturating_add(cache_write),
            out_tokens: output,
            model: message
                .data
                .get("modelID")
                .and_then(Value::as_str)
                .unwrap_or(UNKNOWN_MODEL)
                .to_string(),
        },
    };
    (record, d1 + d2 + d3 + d4)
}

/// The subject of a tool call: the first present identifying input field.
/// opencode spells the file key `filePath`.
fn tool_target(input: Option<&Value>) -> String {
    let Some(input) = input else {
        return String::new();
    };
    for key in ["filePath", "file_path", "path", "command", "pattern", "url"] {
        if let Some(value) = input.get(key).and_then(Value::as_str) {
            return clean_truncate(value);
        }
    }
    String::new()
}

/// The opencode database for this run: the environment read that
/// `adapter::harness::opencode_db_path` deliberately does not do.
fn default_opencode_db() -> Result<PathBuf> {
    let data_home = xdg_from_env("XDG_DATA_HOME");
    Harness::opencode_db_path(data_home.as_deref(), home_dir().map(Path::new))
        .context("set XDG_DATA_HOME or HOME")
}

/// The opencode config root for this run: the environment read that
/// `adapter::harness::opencode_config_dir` deliberately does not do.
pub(crate) fn opencode_home() -> Result<PathBuf> {
    let config_home = xdg_from_env("XDG_CONFIG_HOME");
    Harness::opencode_config_dir(config_home.as_deref(), home_dir().map(Path::new))
        .context("set XDG_CONFIG_HOME or HOME")
}

/// The live fingerprint of one session: its current `time_updated` and
/// message count, re-read from the database. The snapshot is read once up
/// front, so a session that grows while earlier sessions ingest would
/// otherwise be stamped with the snapshot's stale pair and skipped next run --
/// the caller compares this against the snapshot values after ingest and
/// stamps only on a match. `None` when the session row is gone (pruned
/// mid-run): fail closed, so the gate refuses the stamp.
pub(crate) fn query_session_fingerprint(db: &Path, session_id: &str) -> Result<Option<(i64, i64)>> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("open opencode database {}", db.display()))?;
    let time_updated: Option<i64> = match conn.query_row(
        "SELECT time_updated FROM session WHERE id = ?1",
        [session_id],
        |row| row.get(0),
    ) {
        Ok(value) => Some(value),
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(other) => return Err(other.into()),
    };
    let message_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM message WHERE session_id = ?1",
        [session_id],
        |row| row.get(0),
    )?;
    Ok(time_updated.map(|updated| (updated, message_count)))
}

/// Analyze an opencode database into the opencode store. The row-to-record
/// mapping is `adapter::opencode`; this shell reads the database read-only,
/// groups rows by session, and ingests each session idempotently. See
/// `docs/specs/harness.md` for the v1 capability boundaries (no subagent
/// runs, no prompts, no permission denials, empty surface catalog).
pub fn analyze(
    input: Option<PathBuf>,
    db: &Path,
    progress: &dyn ProgressSink,
) -> Result<AnalyzeStats> {
    let input = match input {
        Some(path) => path,
        None => default_opencode_db()?,
    };
    if !input.is_file() {
        anyhow::bail!(
            "no opencode database at {} — is opencode installed (or pass its path via --projects)?",
            input.display()
        );
    }
    let config_dir = opencode_home()?;
    let snapshot = read_database(&input)?;
    let mut messages_by_session: std::collections::HashMap<&str, Vec<&SnapshotMessage>> =
        std::collections::HashMap::new();
    for message in &snapshot.messages {
        messages_by_session
            .entry(message.session_id.as_str())
            .or_default()
            .push(message);
    }
    let mut parts_by_message: std::collections::HashMap<&str, Vec<&SnapshotPart>> =
        std::collections::HashMap::new();
    for part in &snapshot.parts {
        parts_by_message
            .entry(part.message_id.as_str())
            .or_default()
            .push(part);
    }

    // Per-session output totals up front: a parent's runs cost what their
    // child sessions wrote, and children can come after parents in the
    // snapshot. Parsing is pure, so this pass changes nothing.
    let mut child_costs: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    let mut sessions_by_id: std::collections::HashMap<&str, &SnapshotSession> =
        std::collections::HashMap::new();
    for session in &snapshot.sessions {
        sessions_by_id.insert(session.id.as_str(), session);
        let session_messages = messages_by_session
            .get(session.id.as_str())
            .cloned()
            .unwrap_or_default();
        let message_rows: Vec<MessageRow> = session_messages
            .iter()
            .map(|m| MessageRow {
                id: m.id.as_str(),
                session_id: m.session_id.as_str(),
                time_created_ms: m.time_created_ms,
                parent_id: m.data.get("parentID").and_then(|v| v.as_str()),
                data: &m.data,
            })
            .collect();
        let mut part_rows: Vec<PartRow> = session_messages
            .iter()
            .flat_map(|m| {
                parts_by_message
                    .get(m.id.as_str())
                    .cloned()
                    .unwrap_or_default()
            })
            .map(|p| PartRow {
                id: p.id.as_str(),
                message_id: p.message_id.as_str(),
                session_id: p.session_id.as_str(),
                time_created_ms: p.time_created_ms,
                data: &p.data,
            })
            .collect();
        part_rows.sort_by_key(|p| (p.time_created_ms, p.id));
        child_costs.insert(
            session.id.as_str(),
            output_tokens(&parse_session(&message_rows, &part_rows)),
        );
    }
    let mut ordinal = 0usize;
    // The snapshot rows are cheap to hold; each parse maps one session, so a
    // skipped session costs no parse. The template owns the skip, ingest,
    // stamp, catalog, meta, and stats steps around those parses.
    crate::adapter::harness::analyze_template(
        Harness::Opencode,
        db,
        OPENCODE_ANALYZER_META_KEY,
        OPENCODE_ANALYZER_VERSION,
        &input,
        &config_dir,
        (0..snapshot.sessions.len()).collect(),
        |index| {
            let session = &snapshot.sessions[*index];
            // Per-session fingerprint: the whole-file stat would re-ingest every
            // session on each run (opencode appends constantly).
            let message_count = messages_by_session
                .get(session.id.as_str())
                .map(Vec::len)
                .unwrap_or(0) as i64;
            (
                format!("opencode:{}", session.id),
                Some((session.time_updated_ms, message_count)),
            )
        },
        |index: usize, pre| {
            let session = &snapshot.sessions[index];
            let session_messages = messages_by_session
                .get(session.id.as_str())
                .cloned()
                .unwrap_or_default();
            let fingerprint_key = format!("opencode:{}", session.id);
            let message_rows: Vec<MessageRow> = session_messages
                .iter()
                .map(|m| MessageRow {
                    id: m.id.as_str(),
                    session_id: m.session_id.as_str(),
                    time_created_ms: m.time_created_ms,
                    parent_id: m.data.get("parentID").and_then(|v| v.as_str()),
                    data: &m.data,
                })
                .collect();
            let mut part_rows: Vec<PartRow> = session_messages
                .iter()
                .flat_map(|m| {
                    parts_by_message
                        .get(m.id.as_str())
                        .cloned()
                        .unwrap_or_default()
                })
                .map(|p| PartRow {
                    id: p.id.as_str(),
                    message_id: p.message_id.as_str(),
                    session_id: p.session_id.as_str(),
                    time_created_ms: p.time_created_ms,
                    data: &p.data,
                })
                .collect();
            part_rows.sort_by_key(|p| (p.time_created_ms, p.id));
            let records = parse_session(&message_rows, &part_rows);
            let mut spans = extract_spans(&records, DEFAULT_IDLE_GAP_MS);
            let usage = extract_usage_events(&records);
            // Per-run costs joined on callID: each `task` part naming a child
            // session becomes one run carrying that session's own output tokens.
            // Parts that name no session (or an unknown one) are skipped, and
            // spans with no matching run keep their cost — attribution only ever
            // moves tokens it can join, the same rule as the Claude Code path.
            let runs = task_runs(
                &part_rows,
                &sessions_by_id,
                &child_costs,
                &session.id,
                ordinal,
            );
            ordinal += runs.len();
            attribute_subagents(&mut spans, &runs);
            let meta = SessionMeta {
                id: session.id.clone(),
                project: session.directory.clone(),
                slug: session.slug.clone(),
                root: session.directory.clone(),
                source_path: fingerprint_key.clone(),
                sub_tokens: 0,
                sub_agent_count: 0,
                start: session_start(&records),
            };
            // The template borrows these into its rows.
            let errors = extract_tool_errors(&part_rows);
            let work = extract_work_events(&part_rows);
            let input = input.clone();
            let id = session.id.clone();
            Ok(ParsedSession {
                meta,
                spans,
                usage,
                runs,
                prompts: Vec::new(),
                errors,
                work,
                denials: 0,
                stamp: pre,
                // The snapshot is read once up front: re-read this session's live
                // fingerprint and stamp only when it still matches what was ingested.
                // A session that grew mid-run keeps its previous stamp, so the next
                // run re-ingests it instead of skipping on a stale stamp. An unreadable
                // live row fails closed to no stamp, for the same reason.
                restat: move || query_session_fingerprint(&input, &id).ok().flatten(),
            })
        },
        progress,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::friction::ErrorCategory;
    use crate::core::span::Source;
    use crate::core::surface::{LoadMode, Scope};
    use serde_json::json;

    fn task_part(
        _session_id: &str,
        call_id: Option<&str>,
        child: Option<&str>,
        agent: &str,
        model: Option<&str>,
    ) -> Value {
        let mut state = serde_json::Map::new();
        state.insert("status".to_string(), Value::String("completed".into()));
        let mut input = serde_json::Map::new();
        input.insert("subagent_type".to_string(), Value::String(agent.into()));
        let mut meta = serde_json::Map::new();
        if let Some(child) = child {
            meta.insert("sessionId".to_string(), Value::String(child.into()));
        }
        if let Some(model) = model {
            meta.insert(
                "model".to_string(),
                json!({"modelID": model, "providerID": "example"}),
            );
        }
        state.insert("input".to_string(), Value::Object(input));
        state.insert("metadata".to_string(), Value::Object(meta));
        let mut part = serde_json::Map::new();
        part.insert("type".to_string(), Value::String("tool".into()));
        part.insert("tool".to_string(), Value::String("task".into()));
        if let Some(call_id) = call_id {
            part.insert("callID".to_string(), Value::String(call_id.into()));
        }
        part.insert("state".to_string(), Value::Object(state));
        Value::Object(part)
    }

    #[test]
    fn runs_link_task_calls_to_their_child_session() {
        // A task part naming a child session becomes one run: agent type and
        // model from the call, out_tokens from the child's own cost, the
        // parent's callID as the join key both sides share.
        let part = task_part(
            "ses_1",
            Some("call_9"),
            Some("ses_child"),
            "Explore",
            Some("m"),
        );
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_1",
            session_id: "ses_1",
            time_created_ms: 1_000,
            data: &part,
        }];
        let child = SnapshotSession {
            id: "ses_child".into(),
            slug: "s".into(),
            directory: "/tmp".into(),
            time_created_ms: 2_000,
            time_updated_ms: 3_000,
        };
        let sessions = std::collections::HashMap::from([("ses_child", &child)]);
        let mut costs = std::collections::HashMap::new();
        costs.insert("ses_child", 42u64);
        let runs = task_runs(&parts, &sessions, &costs, "ses_1", 0);
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!(run.agent.as_deref(), Some("Explore"));
        assert_eq!(run.agent_id, "call_9");
        assert_eq!(run.tool_use_id.as_deref(), Some("call_9"));
        assert_eq!(run.model.as_deref(), Some("m"));
        assert_eq!(run.out_tokens, 42);
        assert_eq!(run.spawn_depth, 1);
        assert_eq!(run.run_path, "opencode:ses_child");
    }

    #[test]
    fn runs_skip_unjoinable_task_parts() {
        // No child session, no callID, unknown agent: still a run (counted,
        // unattributed) or skipped — but never a crash, and never someone
        // else's cost.
        let no_child = task_part("ses_1", Some("call_x"), Some("ses_gone"), "Explore", None);
        let no_call = task_part("ses_1", None, Some("ses_child"), "Explore", None);
        let parts = [
            PartRow {
                id: "p1",
                message_id: "m1",
                session_id: "ses_1",
                time_created_ms: 1_000,
                data: &no_child,
            },
            PartRow {
                id: "p2",
                message_id: "m1",
                session_id: "ses_1",
                time_created_ms: 2_000,
                data: &no_call,
            },
        ];
        let child = SnapshotSession {
            id: "ses_child".into(),
            slug: "s".into(),
            directory: "/tmp".into(),
            time_created_ms: 2_000,
            time_updated_ms: 3_000,
        };
        let sessions = std::collections::HashMap::from([("ses_child", &child)]);
        let costs = std::collections::HashMap::from([("ses_child", 7u64)]);
        let runs = task_runs(&parts, &sessions, &costs, "ses_1", 0);
        // The dangling sessionId is dropped (no cost to attribute anywhere);
        // the callID-less call still counts with an unattributed key.
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].tool_use_id, None);
        assert_eq!(runs[0].out_tokens, 7);
    }

    #[test]
    fn a_user_message_with_text_is_a_human_turn() {
        let data = json!({"role": "user"});
        let text = json!({"type": "text", "text": "do the thing"});
        let messages = [MessageRow {
            id: "msg_1",
            session_id: "ses_1",
            time_created_ms: 1_000,
            parent_id: None,
            data: &data,
        }];
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_1",
            session_id: "ses_1",
            time_created_ms: 1_000,
            data: &text,
        }];

        let records = parse_session(&messages, &parts);

        assert!(matches!(records[0].kind, RecordKind::HumanTurn));
    }

    #[test]
    fn a_user_message_with_only_compaction_is_not_a_human_turn() {
        let data = json!({"role": "user"});
        let compaction = json!({"type": "compaction", "auto": true});
        let messages = [MessageRow {
            id: "msg_1",
            session_id: "ses_1",
            time_created_ms: 1_000,
            parent_id: None,
            data: &data,
        }];
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_1",
            session_id: "ses_1",
            time_created_ms: 1_000,
            data: &compaction,
        }];

        assert!(parse_session(&messages, &parts).is_empty());
    }

    #[test]
    fn an_assistant_message_carries_its_own_cost() {
        let data = json!({
            "role": "assistant",
            "modelID": "preview/example-model",
            "tokens": {"input": 100, "output": 40, "cache": {"read": 900, "write": 10}},
        });
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: Some("msg_1"),
            data: &data,
        }];

        let records = parse_session(&messages, &[]);

        assert_eq!(records.len(), 1);
        let RecordKind::Assistant {
            prompt_size,
            out_tokens,
            model,
        } = &records[0].kind
        else {
            panic!("expected an assistant record, got {:?}", records[0].kind);
        };
        // The opencode prompt-size mirror: input + cache.read + cache.write.
        assert_eq!(*prompt_size, 1010);
        assert_eq!(*out_tokens, 40);
        assert_eq!(model, "preview/example-model");
    }

    #[test]
    fn the_same_wrong_typed_usage_counts_the_same_drops_everywhere() {
        // The shared 3-harness fixture (negative, fractional, u64::MAX —
        // see the same-named scenario in adapter::transcript and
        // adapter::kilocode): every harness reads all three as 0 and counts
        // exactly three drops. Previously they silently read as 0 with no
        // drop counted.
        let data = json!({
            "role": "assistant",
            "modelID": "m",
            "tokens": {
                "input": -7,
                "output": 1.5,
                "cache": {"read": 18_446_744_073_709_551_615u64},
            },
        });
        let message = MessageRow {
            id: "msg_p",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: None,
            data: &data,
        };
        let (record, dropped) = assistant_record(&message, 2_000);
        assert_eq!(dropped, 3);
        let RecordKind::Assistant {
            prompt_size,
            out_tokens,
            ..
        } = &record.kind
        else {
            panic!("expected an assistant record, got {:?}", record.kind);
        };
        assert_eq!(*prompt_size, 0);
        assert_eq!(*out_tokens, 0);
    }

    #[test]
    fn an_assistant_message_without_a_model_is_unknown() {
        let data = json!({"role": "assistant", "tokens": {"input": 5, "output": 1}});
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: None,
            data: &data,
        }];

        let records = parse_session(&messages, &[]);

        let RecordKind::Assistant { model, .. } = &records[0].kind else {
            panic!("expected an assistant record, got {:?}", records[0].kind);
        };
        assert_eq!(model, "unknown");
    }

    #[test]
    fn a_usage_field_over_the_realistic_limit_reads_as_zero() {
        // A poisoned message row: fields over the ceiling read as 0 — one per
        // field, boundary value kept — and the parse never overflows.
        let data = json!({
            "role": "assistant",
            "modelID": "m",
            "tokens": {
                "input": 18_446_744_073_709_551_615u64,
                "output": 18_446_744_073_709_551_614u64,
                "cache": {"read": 9_223_372_036_854_775_808u64, "write": 1_000_000_000u64},
            },
        });
        let messages = [MessageRow {
            id: "msg_3",
            session_id: "ses_1",
            time_created_ms: 3_000,
            parent_id: None,
            data: &data,
        }];

        let records = parse_session(&messages, &[]);

        let RecordKind::Assistant {
            prompt_size,
            out_tokens,
            ..
        } = &records[0].kind
        else {
            panic!("expected an assistant record, got {:?}", records[0].kind);
        };
        // u64::MAX, i64::MAX+1 and the over-limit output drop; the at-limit
        // cache write stays.
        assert_eq!(*prompt_size, 1_000_000_000);
        assert_eq!(*out_tokens, 0);
    }

    #[test]
    fn a_skill_part_invokes_before_the_turn_cost() {
        let data = json!({"role": "assistant", "tokens": {"input": 5, "output": 1}});
        let skill = json!({
            "type": "tool", "tool": "skill", "callID": "call_1",
            "state": {"status": "completed", "input": {"name": "git-commit"}},
        });
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: None,
            data: &data,
        }];
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 1_900,
            data: &skill,
        }];

        let records = parse_session(&messages, &parts);

        assert_eq!(records.len(), 2);
        let RecordKind::SkillInvocation { skill, source } = &records[0].kind else {
            panic!(
                "expected a skill invocation first, got {:?}",
                records[0].kind
            );
        };
        assert_eq!(skill, "git-commit");
        assert_eq!(*source, Source::Tool);
        assert!(matches!(records[1].kind, RecordKind::Assistant { .. }));
    }

    #[test]
    fn a_task_part_spawns_with_its_call_and_parent_keys() {
        let data = json!({"role": "assistant", "tokens": {"input": 5, "output": 1}});
        let task = json!({
            "type": "tool", "tool": "task", "callID": "call_9",
            "state": {"status": "completed",
                      "input": {"subagent_type": "explore", "prompt": "look around"}},
        });
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: Some("msg_1"),
            data: &data,
        }];
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 1_900,
            data: &task,
        }];

        let records = parse_session(&messages, &parts);

        let RecordKind::AgentSpawn {
            agent,
            tool_use_id,
            prompt_id,
        } = &records[0].kind
        else {
            panic!("expected an agent spawn first, got {:?}", records[0].kind);
        };
        assert_eq!(agent, "explore");
        assert_eq!(tool_use_id.as_deref(), Some("call_9"));
        assert_eq!(prompt_id.as_deref(), Some("msg_1"));
    }

    #[test]
    fn subtask_and_skill_use_mirrors_emit_nothing() {
        let data = json!({"role": "assistant", "tokens": {"input": 5, "output": 1}});
        let subtask = json!({"type": "subtask", "agent": "build", "command": "review"});
        let skill_use = json!({
            "type": "tool", "tool": "skill_use", "callID": "call_2",
            "state": {"status": "completed", "input": {"skill_names": ["x"]}},
        });
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: None,
            data: &data,
        }];
        let parts = [
            PartRow {
                id: "prt_1",
                message_id: "msg_2",
                session_id: "ses_1",
                time_created_ms: 1_900,
                data: &subtask,
            },
            PartRow {
                id: "prt_2",
                message_id: "msg_2",
                session_id: "ses_1",
                time_created_ms: 1_910,
                data: &skill_use,
            },
        ];

        let records = parse_session(&messages, &parts);

        // Only the turn's own cost row; the mirrors are not invocations.
        assert_eq!(records.len(), 1);
        assert!(matches!(records[0].kind, RecordKind::Assistant { .. }));
    }

    #[test]
    fn other_tools_are_generic_tool_use() {
        let data = json!({"role": "assistant", "tokens": {"input": 5, "output": 1}});
        let read = json!({
            "type": "tool", "tool": "read", "callID": "call_3",
            "state": {"status": "completed", "input": {"filePath": "/tmp/example/a.md"}},
        });
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: None,
            data: &data,
        }];
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 1_900,
            data: &read,
        }];

        let records = parse_session(&messages, &parts);

        let RecordKind::ToolUse { tool } = &records[0].kind else {
            panic!("expected tool use first, got {:?}", records[0].kind);
        };
        assert_eq!(tool, "read");
    }

    #[test]
    fn failed_tools_keep_their_tool_and_camel_case_target() {
        let read = json!({
            "type": "tool", "tool": "read", "callID": "call_4",
            "state": {"status": "error", "error": "File does not exist: /tmp/example/foo.md",
                      "input": {"filePath": "/tmp/example/foo.md"}},
        });
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 1_900,
            data: &read,
        }];

        let errors = extract_tool_errors(&parts);

        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::PathNotFound);
        assert_eq!(errors[0].tool, "read");
        assert_eq!(errors[0].target, "/tmp/example/foo.md");
        assert!(errors[0].excerpt.contains("/tmp/example/foo.md"));
    }

    #[test]
    fn an_unclassified_phrasing_is_kept_not_dropped() {
        // Classification reuses the shared `core::friction` vocabulary; a
        // phrasing it does not cover still yields its tool, target, and
        // excerpt under `Other` rather than disappearing.
        let read = json!({
            "type": "tool", "tool": "read", "callID": "call_7",
            "state": {"status": "error", "error": "widgets could not be evaluated",
                      "input": {"filePath": "/tmp/example/img.png"}},
        });
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 1_900,
            data: &read,
        }];

        let errors = extract_tool_errors(&parts);

        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::Other);
        assert_eq!(errors[0].tool, "read");
        assert_eq!(errors[0].target, "/tmp/example/img.png");
    }

    #[test]
    fn work_events_cover_bash_and_camel_case_edits() {
        let bash = json!({
            "type": "tool", "tool": "bash", "callID": "call_5",
            "state": {"status": "completed", "input": {"command": "cargo test --all"}},
        });
        let edit = json!({
            "type": "tool", "tool": "edit", "callID": "call_6",
            "state": {"status": "completed", "input": {"filePath": "/tmp/example/cli.rs"}},
        });
        let parts = [
            PartRow {
                id: "prt_1",
                message_id: "msg_2",
                session_id: "ses_1",
                time_created_ms: 1_900,
                data: &bash,
            },
            PartRow {
                id: "prt_2",
                message_id: "msg_2",
                session_id: "ses_1",
                time_created_ms: 1_910,
                data: &edit,
            },
        ];

        let events = extract_work_events(&parts);

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "bash_cmd");
        assert_eq!(events[0].id, "cargo");
        assert_eq!(events[1].kind, "file_edit");
        assert_eq!(events[1].id, "cli.rs");
        assert_eq!(events[1].path.as_deref(), Some("/tmp/example/cli.rs"));
    }

    /// A scratch database path unique to the calling test.
    fn scratch_db(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "saniwalens-test-opencode-{name}-{}-{:?}.db",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::remove_file(&path).ok();
        path
    }

    #[test]
    fn reads_a_database_into_owned_rows() {
        let path = scratch_db("read");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session
               (id TEXT PRIMARY KEY, slug TEXT, directory TEXT,
                time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message
               (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part
               (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT,
                time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('ses_1', 'example', '/tmp/example', 1000, 2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES
             ('msg_1', 'ses_1', 1000, '{\"role\":\"user\"}'),
             ('msg_2', 'ses_1', 2000, '{\"role\":\"assistant\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES
             ('prt_1', 'msg_1', 'ses_1', 1000, '{\"type\":\"text\"}')",
            [],
        )
        .unwrap();
        drop(conn);

        let snapshot = read_database(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].directory, "/tmp/example");
        assert_eq!(snapshot.messages.len(), 2);
        assert_eq!(snapshot.parts.len(), 1);
    }

    #[test]
    fn unreadable_blobs_are_skipped_not_fatal() {
        let path = scratch_db("blobs");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session
               (id TEXT PRIMARY KEY, slug TEXT, directory TEXT,
                time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message
               (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part
               (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT,
                time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('ses_1', 'example', '/tmp/example', 1000, 2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_1', 'ses_1', 1000, 'not json')",
            [],
        )
        .unwrap();
        drop(conn);

        let snapshot = read_database(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(snapshot.sessions.len(), 1);
        assert!(snapshot.messages.is_empty());
    }

    #[test]
    fn a_missing_database_is_an_error() {
        let path = scratch_db("missing");
        assert!(read_database(&path).is_err());
    }

    // ---- PBI C11: the live session re-query behind the re-stat gate ----

    /// A synthetic opencode database with one session and one message —
    /// never a real one (`.claude/rules/session-data-privacy.md`).
    fn restat_fixture_db(path: &std::path::Path) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session
               (id TEXT PRIMARY KEY, slug TEXT, directory TEXT,
                time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message
               (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part
               (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT,
                time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('ses_1', 'example', '/tmp/example', 1000, 2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_1', 'ses_1', 1000, '{\"role\":\"user\"}')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn the_live_fingerprint_sees_rows_added_after_the_snapshot() {
        // The production race in miniature: the snapshot is read once up
        // front, then the session grows while earlier sessions ingest. The
        // re-query must report the fresh pair, and the gate must refuse the
        // snapshot's stale stamp — otherwise the new rows are skipped.
        let path = scratch_db("restat-drift");
        restat_fixture_db(&path);
        let snapshot = read_database(&path).unwrap();
        let session = snapshot.sessions.iter().find(|s| s.id == "ses_1").unwrap();
        let pre = (
            session.time_updated_ms,
            snapshot
                .messages
                .iter()
                .filter(|m| m.session_id == "ses_1")
                .count() as i64,
        );
        // A concurrent append lands after the snapshot read.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_2', 'ses_1', 2500, '{\"role\":\"user\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE session SET time_updated = 2500 WHERE id = 'ses_1'",
            [],
        )
        .unwrap();
        drop(conn);

        let fresh = query_session_fingerprint(&path, "ses_1").unwrap();
        assert_eq!(fresh, Some((2500, 2)));
        assert!(
            !crate::adapter::harness::restat_matches(Some(pre), fresh),
            "a session that grew mid-run must not be stamped stale"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_live_fingerprint_of_a_quiet_session_matches_its_snapshot() {
        // The gate must not add re-ingests on the quiet path: nothing moved,
        // so the re-query agrees with the snapshot and the stamp proceeds.
        let path = scratch_db("restat-quiet");
        restat_fixture_db(&path);
        let snapshot = read_database(&path).unwrap();
        let session = snapshot.sessions.iter().find(|s| s.id == "ses_1").unwrap();
        let pre = (
            session.time_updated_ms,
            snapshot
                .messages
                .iter()
                .filter(|m| m.session_id == "ses_1")
                .count() as i64,
        );
        let fresh = query_session_fingerprint(&path, "ses_1").unwrap();
        assert_eq!(fresh, Some(pre));
        assert!(crate::adapter::harness::restat_matches(Some(pre), fresh));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_live_fingerprint_of_a_missing_session_is_none() {
        // A session pruned mid-run re-queries to nothing: fail closed, so the
        // gate refuses the stamp and the next run re-ingests, never skips.
        let path = scratch_db("restat-gone");
        restat_fixture_db(&path);
        assert_eq!(query_session_fingerprint(&path, "ses_gone").unwrap(), None);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_cost_record_closes_the_turn_never_opens_it() {
        // Tools run after their message is created; stamping the cost row
        // with the creation time would invert the stream and produce
        // negative span durations.
        let data = json!({"role": "assistant", "tokens": {"input": 5, "output": 1}});
        let tool = json!({
            "type": "tool", "tool": "read", "callID": "call_8",
            "state": {"status": "completed",
                      "input": {"filePath": "/tmp/example/a.md"},
                      "time": {"start": 5_000, "end": 6_000}},
        });
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: None,
            data: &data,
        }];
        let parts = [PartRow {
            id: "prt_1",
            message_id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            data: &tool,
        }];

        let records = parse_session(&messages, &parts);

        assert_eq!(records.len(), 2);
        assert!(records[0].timestamp_ms <= records[1].timestamp_ms);
        assert_eq!(records[1].timestamp_ms, 5_000);
        assert!(matches!(records[1].kind, RecordKind::Assistant { .. }));
    }

    #[test]
    fn a_poison_timestamp_pair_spans_without_panicking() {
        // A synced/corrupted database can carry part times at the i64 ends:
        // one skill part at i64::MIN and one part at i64::MAX make the
        // invocation and the turn-cost record an adjacent MIN/MAX pair after
        // sorting. Analyze must survive it — no debug panic, no release wrap
        // — and yield a deterministic span: the saturated gap closes the span
        // at the cost record instead of swallowing the rest of the session.
        let data = json!({"role": "assistant", "tokens": {"input": 5, "output": 1}});
        let skill = json!({
            "type": "tool", "tool": "skill", "callID": "call_1",
            "state": {"status": "completed", "input": {"name": "git-commit"},
                      "time": {"start": i64::MIN}},
        });
        let cost_part = json!({
            "type": "text", "text": "done",
            "state": {"time": {"start": i64::MAX}},
        });
        let messages = [MessageRow {
            id: "msg_2",
            session_id: "ses_1",
            time_created_ms: 2_000,
            parent_id: None,
            data: &data,
        }];
        let parts = [
            PartRow {
                id: "prt_1",
                message_id: "msg_2",
                session_id: "ses_1",
                time_created_ms: 1_900,
                data: &skill,
            },
            PartRow {
                id: "prt_2",
                message_id: "msg_2",
                session_id: "ses_1",
                time_created_ms: 1_950,
                data: &cost_part,
            },
        ];

        let records = parse_session(&messages, &parts);

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].timestamp_ms, i64::MIN);
        assert_eq!(records[1].timestamp_ms, i64::MAX);
        assert!(matches!(
            records[0].kind,
            RecordKind::SkillInvocation { .. }
        ));
        assert!(matches!(records[1].kind, RecordKind::Assistant { .. }));

        let spans = extract_spans(&records, DEFAULT_IDLE_GAP_MS);

        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.skill, "git-commit");
        assert_eq!(span.started_epoch_ms, i64::MIN);
        assert!(!span.is_trailing);
        assert_eq!(span.duration_sec, 0.0);
    }

    #[test]
    fn a_command_pays_only_its_description_at_startup() {
        let content = "---\ndescription: review the branch diff\n---\n$ARGUMENTS";
        let surface = command_surface("review", "/cfg/command/review.md", content, &Scope::Global);

        assert_eq!(surface.kind, "command");
        assert_eq!(surface.id, "review");
        assert_eq!(surface.load_mode, LoadMode::StartupDescription);
        assert_eq!(
            surface.static_tokens,
            Some(crate::adapter::config::approx_tokens(content))
        );
        assert!(surface.startup_tokens.unwrap() < surface.static_tokens.unwrap());
    }

    #[test]
    fn a_description_less_command_costs_nothing_at_startup() {
        let surface = command_surface("bare", "/cfg/command/bare.md", "# body", &Scope::Global);
        assert_eq!(surface.startup_tokens, Some(0));
    }

    #[test]
    fn an_agent_pays_only_its_description_at_startup() {
        let content = "---\ndescription: explores the codebase\n---\nlong body";
        let surface = agent_surface("explore", "/cfg/agent/explore.md", content, &Scope::Global);

        assert_eq!(surface.kind, "agent");
        assert_eq!(surface.load_mode, LoadMode::StartupDescription);
        assert_eq!(surface.startup_tokens, Some(6));
    }

    #[test]
    fn a_missing_commands_dir_yields_nothing() {
        let surfaces = read_command_surfaces(Path::new("/tmp/example/no-such-dir"), &Scope::Global);
        assert!(surfaces.is_empty());
    }

    #[test]
    fn read_project_surfaces_walks_the_opencode_layout() {
        let root = std::env::temp_dir().join(format!(
            "saniwalens-test-opencode-project-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(root.join(".opencode/command")).unwrap();
        std::fs::write(
            root.join(".opencode/command/review.md"),
            "---\ndescription: review\n---\nbody",
        )
        .unwrap();
        std::fs::create_dir_all(root.join(".opencode/agent")).unwrap();
        std::fs::write(
            root.join(".opencode/agent/scout.md"),
            "---\ndescription: scouts\n---\nbody",
        )
        .unwrap();
        std::fs::write(root.join("AGENTS.md"), "project instructions").unwrap();

        let mut seen = HashSet::new();
        let surfaces = read_project_surfaces(&root, "demo", None, &mut seen);
        std::fs::remove_dir_all(&root).ok();

        let has = |kind: &str, id: &str| surfaces.iter().any(|s| s.kind == kind && s.id == id);
        assert!(
            surfaces
                .iter()
                .all(|s| s.scope == Scope::Project("demo".to_string()))
        );
        assert!(has("command", "review"));
        assert!(has("agent", "scout"));
        assert!(has("claude_md", "AGENTS.md"));
    }

    #[cfg(unix)]
    #[test]
    fn skill_sites_dedup_across_a_symlink() {
        // The observed shape: one shared skills directory, reached through a
        // project symlink. One definition must count once — the project row
        // would shadow the global one and read it as unused.
        let root = std::env::temp_dir().join(format!(
            "saniwalens-dedup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("shared/skills/nikki-make")).unwrap();
        std::fs::write(
            root.join("shared/skills/nikki-make/SKILL.md"),
            "---\nname: nikki-make\ndescription: make a nikki\n---\nbody",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("project/.opencode")).unwrap();
        std::os::unix::fs::symlink(
            root.join("shared/skills"),
            root.join("project/.opencode/skills"),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("home/.agents")).unwrap();
        std::os::unix::fs::symlink(root.join("shared/skills"), root.join("home/.agents/skills"))
            .unwrap();

        let mut seen = HashSet::new();
        let mut surfaces =
            read_global_surfaces(&root.join("cfg"), Some(&root.join("home")), &mut seen);
        surfaces.extend(read_project_surfaces(
            &root.join("project"),
            "demo",
            Some(&root.join("home")),
            &mut seen,
        ));
        std::fs::remove_dir_all(&root).ok();

        let skills: Vec<_> = surfaces.iter().filter(|s| s.kind == "skill").collect();
        assert_eq!(skills.len(), 1, "{skills:?}");
        assert_eq!(skills[0].id, "nikki-make");
        assert_eq!(skills[0].scope, Scope::Global);
    }
}

/// One rendered slice of a `opencode run --format json` output line — what the
/// terminal shows while a headless optimize session runs. The upstream event
/// shapes are unversioned and vary across opencode releases, so the parse is
/// lenient: a line that carries no recognizable text yields `Silent` and the
/// raw line goes to the log file instead (`docs/specs/harness.md`).
#[derive(Debug, PartialEq)]
pub enum RunEvent {
    /// Agent-visible text: the narration lines and the final plan.
    Text(String),
    /// A compact one-line progress marker — a tool name (`read`, `shell`) or
    /// a part type (`step-start`) for events with no agent text.
    Progress(String),
    /// A line with nothing to show (not JSON, no type anywhere).
    Silent,
}

/// Render one `--format json` line. Text parts surface as `Text`; every other
/// typed part surfaces as a one-line `Progress` marker — so a headless run
/// streams the plan and never sits silent while the advisor works. The part
/// usually sits **nested** under `part` inside an event envelope whose own
/// `type` names the event (`tool_use`, `step_start`), so the nested part is
/// what gets rendered, with the top level as the fallback.
pub fn render_run_line(line: &str) -> RunEvent {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return RunEvent::Silent;
    };
    render_run_value(&v)
}

fn render_run_value(v: &Value) -> RunEvent {
    match v {
        Value::Array(items) => items
            .iter()
            .find_map(|item| match render_run_value(item) {
                RunEvent::Silent => None,
                event => Some(event),
            })
            .unwrap_or(RunEvent::Silent),
        Value::Object(_) => {
            let candidates = [
                v.get("part"),
                v.get("parts").and_then(|p| p.get(0)),
                Some(v),
            ];
            for candidate in candidates.into_iter().flatten() {
                let Some(kind) = candidate.get("type").and_then(Value::as_str) else {
                    continue;
                };
                return match kind {
                    "text" => match candidate.get("text").and_then(Value::as_str) {
                        Some(text) if !text.trim().is_empty() => RunEvent::Text(text.to_string()),
                        _ => RunEvent::Silent,
                    },
                    "tool" => match candidate
                        .get("tool")
                        .or_else(|| candidate.get("toolName"))
                        .or_else(|| candidate.get("name"))
                        .and_then(Value::as_str)
                    {
                        Some(tool) if !tool.is_empty() => RunEvent::Progress(tool.to_string()),
                        _ => RunEvent::Progress("tool".to_string()),
                    },
                    other => RunEvent::Progress(other.to_string()),
                };
            }
            RunEvent::Silent
        }
        _ => RunEvent::Silent,
    }
}

#[cfg(test)]
mod run_event_tests {
    use super::*;
    use crate::store::{OpenMode, Store};

    #[test]
    fn a_text_part_renders_its_text() {
        let line = r#"{"type":"text","text":"Plan: batch wiki edits"}"#;
        assert_eq!(
            render_run_line(line),
            RunEvent::Text("Plan: batch wiki edits".to_string())
        );
    }

    #[test]
    fn a_nested_text_part_renders_too() {
        let line = r#"{"part":{"type":"text","text":"narration"}}"#;
        assert_eq!(
            render_run_line(line),
            RunEvent::Text("narration".to_string())
        );
    }

    #[test]
    fn an_event_envelope_renders_the_nested_part() {
        // The real `--format json` shape: an envelope naming the event kind
        // (snake_case) wrapping the part (hyphenated types) under `part`.
        let tool = r#"{"type":"tool_use","timestamp":1792904532992,"sessionID":"ses_demo","part":{"partID":"prt_demo","type":"tool","tool":"read","state":{"status":"completed"}}}"#;
        assert_eq!(
            render_run_line(tool),
            RunEvent::Progress("read".to_string())
        );
        let text = r#"{"type":"text","timestamp":1792904882135,"sessionID":"ses_demo","part":{"id":"prt_demo","type":"text","text":"The plan covers three projects"}}"#;
        assert_eq!(
            render_run_line(text),
            RunEvent::Text("The plan covers three projects".to_string())
        );
    }

    #[test]
    fn an_unrecognized_envelope_renders_the_nested_type() {
        // A typed part with no agent text still marks progress — a headless
        // run never sits silent while the advisor works.
        let step =
            r#"{"type":"step_start","timestamp":1,"part":{"type":"step-start","snapshot":"abc"}}"#;
        assert_eq!(
            render_run_line(step),
            RunEvent::Progress("step-start".to_string())
        );
        let bare = r#"{"type":"tool","state":{"status":"pending"}}"#;
        assert_eq!(
            render_run_line(bare),
            RunEvent::Progress("tool".to_string())
        );
    }

    #[test]
    fn a_tool_part_renders_a_progress_marker() {
        let line = r#"{"type":"tool","tool":"bash","state":{"status":"running"}}"#;
        assert_eq!(
            render_run_line(line),
            RunEvent::Progress("bash".to_string())
        );
    }

    #[test]
    fn untyped_and_unparseable_lines_stay_silent() {
        for line in [
            r#"{"timestamp":1,"sessionID":"ses_demo"}"#,
            "not json at all",
            "",
        ] {
            assert_eq!(render_run_line(line), RunEvent::Silent, "{line}");
        }
    }

    #[test]
    fn an_empty_text_part_stays_silent() {
        assert_eq!(
            render_run_line(r#"{"type":"text","text":"  "}"#),
            RunEvent::Silent
        );
    }

    // ---- PBI 10: the opencode skip is out of scope for the mtime fix ----

    /// A synthetic opencode database — never a real one
    /// (`.claude/rules/session-data-privacy.md`).
    fn fixture_db(path: &std::path::Path) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT, slug TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, slug, directory, time_created, time_updated)
             VALUES ('ses_1', 'proj', '/tmp/example/proj', 1700000000000, 1700000000000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data)
             VALUES ('msg_1', 'ses_1', 1700000000000, '{\"role\":\"user\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, data)
             VALUES ('prt_1', 'msg_1', 'ses_1', 1700000000000, '{\"type\":\"text\",\"text\":\"do the thing\"}')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn the_skip_keys_on_db_rows_not_on_the_db_file_mtime() {
        // Out-of-scope pin for PBI 10
        // (`pbi/2026-11-08-10-fix-fingerprint-stale-skip.md`): opencode's
        // fingerprint is `(time_updated_ms, message_count)` from the
        // database rows, so moving the database file's mtime — at any
        // granularity — must not re-ingest, and only a row change must.
        let dir = std::env::temp_dir().join(format!(
            "saniwalens-opencode-incremental-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // No other test sets `XDG_CONFIG_HOME`, so the env read has no
        // parallel reader to race with.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", dir.join("config-home")) };
        let input = dir.join("opencode.db");
        fixture_db(&input);

        let db = dir.join("store.db");
        let first = analyze(Some(input.clone()), &db, &crate::core::progress::NoProgress).unwrap();
        assert_eq!((first.sessions, first.skipped), (1, 0));

        // Unchanged rows, moved file mtime: still skipped. The file stat is
        // not the fingerprint, so the PBI-10 granularity change cannot reach
        // this path.
        let stamp = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::new(1_700_000_100, 600_000_000);
        std::fs::File::options()
            .write(true)
            .open(&input)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        let second = analyze(Some(input.clone()), &db, &crate::core::progress::NoProgress).unwrap();
        assert_eq!(
            (second.sessions, second.skipped),
            (0, 1),
            "a bare file-mtime move must not re-ingest an opencode session"
        );

        // New row + bumped time_updated: re-ingested.
        let conn = rusqlite::Connection::open(&input).unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data)
             VALUES ('msg_2', 'ses_1', 1700000005000, '{\"role\":\"user\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, data)
             VALUES ('prt_2', 'msg_2', 'ses_1', 1700000005000, '{\"type\":\"text\",\"text\":\"and more\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE session SET time_updated = 1700000005000 WHERE id = 'ses_1'",
            [],
        )
        .unwrap();
        drop(conn);
        let third = analyze(Some(input.clone()), &db, &crate::core::progress::NoProgress).unwrap();
        assert_eq!((third.sessions, third.skipped), (1, 0));

        unsafe { std::env::remove_var("XDG_CONFIG_HOME") };
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn task_spawns_become_attributed_subagent_runs() {
        // End to end through analyze: a parent session whose `task` tool part
        // names a child session writes one subagent run carrying the child's
        // own output tokens, and the parent span that spawned it absorbs that
        // cost (no double count: the run's total is the child's measurement,
        // attributed once). Synthetic DB only — never a real transcript.
        let dir = std::env::temp_dir().join(format!(
            "saniwalens-opencode-runs-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("opencode.db");
        let conn = rusqlite::Connection::open(&input).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT, slug TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        // Child session first: its assistant message carries 40 output tokens.
        conn.execute(
            "INSERT INTO session (id, slug, directory, time_created, time_updated)
             VALUES ('ses_child', 'proj', '/tmp/example/proj', 1700000000000, 1700000000000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data)
             VALUES ('msg_c', 'ses_child', 1700000000000, '{\"role\":\"assistant\",\"model\":\"sonnet\",\"tokens\":{\"input\":5,\"output\":40}}')",
            [],
        )
        .unwrap();
        // Parent session: a skill span (its own 10 tokens) whose window holds
        // a `task` tool part spawning the child. The spawn joins the run on
        // callID, so the parent span absorbs the child's 40 tokens.
        conn.execute(
            "INSERT INTO session (id, slug, directory, time_created, time_updated)
             VALUES ('ses_1', 'proj', '/tmp/example/proj', 1700000001000, 1700000002000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data)
             VALUES ('msg_1', 'ses_1', 1700000001000, '{\"role\":\"assistant\",\"model\":\"opus\",\"tokens\":{\"input\":5,\"output\":10}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, data)
             VALUES ('prt_0', 'msg_1', 'ses_1', 1700000000000, '{\"type\":\"tool\",\"tool\":\"skill\",\"callID\":\"call_0\",\"state\":{\"status\":\"completed\",\"input\":{\"name\":\"review\"}}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, data)
             VALUES ('prt_1', 'msg_1', 'ses_1', 1700000001000, '{\"type\":\"tool\",\"tool\":\"task\",\"callID\":\"call_9\",\"state\":{\"status\":\"completed\",\"input\":{\"subagent_type\":\"Explore\",\"prompt\":\"look around\"},\"metadata\":{\"sessionId\":\"ses_child\",\"model\":{\"modelID\":\"sonnet\",\"providerID\":\"example\"}}}}')",
            [],
        )
        .unwrap();
        drop(conn);

        let db = dir.join("store.db");
        let stats = analyze(Some(input), &db, &crate::core::progress::NoProgress).unwrap();
        assert_eq!((stats.sessions, stats.skipped), (2, 0));

        // Scoped so the store handle is released before the temp dir is
        // removed (Windows holds file locks on open handles).
        {
            let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
            let (cols, rows) = store
                .query("SELECT agent, agent_id, out_tokens, spawn_depth FROM subagent_runs ORDER BY agent_id")
                .unwrap();
            assert_eq!(cols, vec!["agent", "agent_id", "out_tokens", "spawn_depth"]);
            assert_eq!(rows.len(), 1, "exactly the joined spawn: {rows:?}");
            assert_eq!(
                rows[0],
                vec!["Explore", "call_9", "40", "1"],
                "the run carries the child's own cost"
            );
            // The parent span absorbed the run: its own 10 plus the 40 it spawned.
            let (_, spans) = store
                .query("SELECT sub_tokens, out_tokens FROM events WHERE kind = 'skill_invocation'")
                .unwrap();
            assert_eq!(spans, vec![vec!["40", "10"]]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
