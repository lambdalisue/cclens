//! Parse a Claude Code session transcript (JSONL) into domain records.
//!
//! `parse_session` is a pure function over the file's text — file walking and
//! reading are a thin shell around it (`docs/specs/session-format.md`). It
//! deserializes defensively: only the needed fields, unknown fields ignored, a
//! line that fails to parse or lacks a timestamp simply yields no records.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::adapter::config::approx_tokens;
use crate::core::context_load::{ContextLoad, FileClass, LoadTrigger};
use crate::core::friction::{ErrorCategory, classify_error};
use crate::core::hook::{CallResult, HookOutcome, HookTrace, Step};
use crate::core::path::basename;
use crate::core::prompt::{PromptBehavior, classify_prompt};
use crate::core::span::{Record, RecordKind, Source};
use crate::core::thrash::BashOutcome;

const SYNTHETIC_MODEL: &str = "<synthetic>";

/// A transcript file's bytes decoded to text, with what the decoding had to
/// repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTranscript {
    /// The text, each invalid UTF-8 sequence replaced by U+FFFD.
    pub text: String,
    /// Lines that held invalid UTF-8 and were decoded lossily.
    pub invalid_lines: usize,
    /// The size of the raw input, which the lossy `text` need not match.
    pub byte_len: usize,
}

/// Decode a transcript's raw bytes, never failing on invalid UTF-8.
///
/// Claude Code can write a line that is not valid UTF-8 — a truncated
/// `api-request-blob` cut mid multi-byte character — and one such line must not
/// cost the whole file, let alone the whole run. Decoding is lossy: the bad
/// bytes become U+FFFD and the rest of the line, usually still valid JSON,
/// parses as before. `\n` is ASCII and never part of a multi-byte sequence, so
/// the repair stays within the line it occurs on (`docs/specs/session-format.md`).
pub fn decode_transcript(bytes: &[u8]) -> DecodedTranscript {
    let (text, invalid_lines) = match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), 0),
        Err(_) => (
            String::from_utf8_lossy(bytes).into_owned(),
            bytes
                .split(|&b| b == b'\n')
                .filter(|line| std::str::from_utf8(line).is_err())
                .count(),
        ),
    };
    DecodedTranscript {
        text,
        invalid_lines,
        byte_len: bytes.len(),
    }
}

/// Parse one transcript's text into domain records, in file order. Two things
/// are threaded across lines: the current turn's prompt id, stamped onto agent
/// spawns whose own record does not carry it (the join key to the subagent
/// transcript), and the output each API response has already reported, so a
/// response written as several lines is charged once (`assistant_records`).
pub fn parse_session(jsonl: &str) -> Vec<Record> {
    let mut current_prompt_id: Option<String> = None;
    let mut reported_output: HashMap<String, u64> = HashMap::new();
    let mut records = Vec::new();
    for line in jsonl.lines() {
        parse_line(
            line,
            &mut current_prompt_id,
            &mut reported_output,
            &mut records,
        );
    }
    records
}

/// The full prompt size (uncached + cache-read + cache-written input) summed
/// over a transcript's API responses, each counted once.
///
/// One response is written as several lines sharing a `message.id`, each
/// repeating its usage, so a per-line sum would bill a response once per
/// content block. The largest figure seen for an id stands for the response; a
/// line without an id has nothing to reconcile against and counts as is.
pub fn prompt_tokens(jsonl: &str) -> u64 {
    let mut by_response: HashMap<String, u64> = HashMap::new();
    let mut unidentified = 0;
    for line in jsonl.lines() {
        let Ok(raw) = serde_json::from_str::<Raw>(line) else {
            continue;
        };
        if raw.kind.as_deref() != Some("assistant") {
            continue;
        }
        let Some(message) = raw.message else {
            continue;
        };
        let Some(usage) = message.usage else {
            continue;
        };
        let size = usage.input_tokens.unwrap_or(0)
            + usage.cache_read_input_tokens.unwrap_or(0)
            + usage.cache_creation_input_tokens.unwrap_or(0);
        match message.id {
            Some(id) => {
                let seen = by_response.entry(id).or_insert(0);
                *seen = (*seen).max(size);
            }
            None => unidentified += size,
        }
    }
    by_response.values().sum::<u64>() + unidentified
}

#[derive(Deserialize)]
struct Raw {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
    #[serde(rename = "promptId")]
    prompt_id: Option<String>,
    /// Why a denied tool call was denied. Sits on the entry, one level above the
    /// `tool_result` block it explains, and only recent Claude Code versions
    /// write it — hence optional.
    #[serde(rename = "toolDenialKind")]
    denial_kind: Option<String>,
    message: Option<RawMessage>,
    /// Top-level content (system `local_command` records carry it here rather
    /// than under `message`).
    content: Option<Value>,
}

#[derive(Deserialize)]
struct RawMessage {
    /// The API response id. Shared by every line the response was written as
    /// (one per content block), which is what lets its usage be counted once
    /// (`assistant_records`).
    id: Option<String>,
    model: Option<String>,
    usage: Option<RawUsage>,
    content: Option<Value>,
}

#[derive(Deserialize)]
struct RawUsage {
    input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

fn parse_line(
    line: &str,
    current_prompt_id: &mut Option<String>,
    reported_output: &mut HashMap<String, u64>,
    out: &mut Vec<Record>,
) {
    let Ok(raw) = serde_json::from_str::<Raw>(line) else {
        return;
    };
    if raw.prompt_id.is_some() {
        current_prompt_id.clone_from(&raw.prompt_id);
    }
    let Some(ts) = raw.timestamp.as_deref().and_then(parse_timestamp_ms) else {
        return;
    };

    let mut records = match raw.kind.as_deref() {
        Some("assistant") => assistant_records(ts, raw.message.as_ref(), reported_output),
        Some("user") | Some("system") => prompt_or_invocation(ts, &raw),
        _ => Vec::new(),
    };
    for record in &mut records {
        if let RecordKind::AgentSpawn { prompt_id, .. } = &mut record.kind {
            prompt_id.clone_from(current_prompt_id);
        }
    }
    out.extend(records);
}

/// An assistant line yields its accumulated cost, plus a tool-path skill
/// invocation when it called the Skill tool (emitted first so the span starts
/// at the invocation and includes the calling turn's cost).
///
/// A line is not an API response: Claude Code writes one line per content
/// block of a response, every line carrying a usage object under the same
/// `message.id`. On the main thread each line repeats the response's final
/// usage; in a subagent transcript each carries the running total so far. The
/// record's `out_tokens` is therefore the *increment* over what earlier lines
/// of the same response already reported — the whole value on the first line
/// and zero on a repeat, or each step of a running total — so the core can sum
/// records and count every response exactly once, whichever shape the lines
/// take and wherever a span boundary falls between them. Every line still
/// yields a record, so timestamps and prompt sizes are seen as before. A line
/// with no id has nothing to reconcile against and reports its value as is.
/// See `docs/specs/session-format.md`.
fn assistant_records(
    ts: i64,
    message: Option<&RawMessage>,
    reported_output: &mut HashMap<String, u64>,
) -> Vec<Record> {
    let Some(message) = message else {
        return Vec::new();
    };
    let mut records = Vec::new();

    if let Some(blocks) = message
        .content
        .as_ref()
        .and_then(|content| content.as_array())
    {
        for block in blocks {
            if let Some(kind) = tool_use_kind(block, message.model.as_deref()) {
                records.push(Record {
                    timestamp_ms: ts,
                    kind,
                });
            }
        }
    }

    if let Some(usage) = &message.usage {
        let prompt_size = usage.input_tokens.unwrap_or(0)
            + usage.cache_read_input_tokens.unwrap_or(0)
            + usage.cache_creation_input_tokens.unwrap_or(0);
        let output = usage.output_tokens.unwrap_or(0);
        let out_tokens = match &message.id {
            Some(id) => {
                let reported = reported_output.entry(id.clone()).or_insert(0);
                let increment = output.saturating_sub(*reported);
                *reported = (*reported).max(output);
                increment
            }
            None => output,
        };
        records.push(Record {
            timestamp_ms: ts,
            kind: RecordKind::Assistant {
                prompt_size,
                out_tokens,
                model: message
                    .model
                    .clone()
                    .unwrap_or_else(|| SYNTHETIC_MODEL.to_string()),
            },
        });
    }

    records
}

/// A user/system line is a slash invocation (when its content *is* a command
/// wrapper), a human turn (a real prompt), or nothing we track.
fn prompt_or_invocation(ts: i64, raw: &Raw) -> Vec<Record> {
    if let Some(skill) = command_content(raw).and_then(extract_command_name) {
        return vec![Record {
            timestamp_ms: ts,
            kind: RecordKind::SkillInvocation {
                skill,
                source: Source::Slash,
            },
        }];
    }

    if is_human_turn(raw) {
        vec![Record {
            timestamp_ms: ts,
            kind: RecordKind::HumanTurn,
        }]
    } else {
        Vec::new()
    }
}

/// Identify a human turn by content structure, not by words in the serialized
/// line. A prompt can discuss a tool result without itself being one.
fn is_human_turn(raw: &Raw) -> bool {
    raw.kind.as_deref() == Some("user")
        && raw.is_meta != Some(true)
        && !raw
            .message
            .as_ref()
            .and_then(|message| message.content.as_ref())
            .and_then(|content| content.as_array())
            .is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            })
}

/// The record's content string *only when it is a command wrapper* — i.e. the
/// content, trimmed, begins with a `<command-…>` tag (a real invocation leads
/// with `<command-message>` or `<command-name>`). This is the structural guard
/// that keeps a `<command-name>` quoted inside ordinary prose (a prompt that
/// discusses commands) from being mis-read as an invocation. See
/// `docs/specs/session-format.md`.
fn command_content(raw: &Raw) -> Option<&str> {
    let content = raw
        .message
        .as_ref()
        .and_then(|message| message.content.as_ref())
        .or(raw.content.as_ref())?
        .as_str()?;
    content
        .trim_start()
        .starts_with("<command-")
        .then_some(content)
}

/// For each user prompt: a pointer `(source_line, epoch_ms)` and its behavioral
/// class (steer / correct / question / instruct). The prompt *text* is never
/// stored — only the pointer and the derived class — so prompt analysis stays
/// possible after transcripts rotate without copying personal text into the
/// store. See `docs/specs/storage.md`, `events.md`, `core::prompt`.
pub fn extract_prompt_pointers(jsonl: &str) -> Vec<(usize, i64, PromptBehavior)> {
    jsonl
        .lines()
        .enumerate()
        .filter_map(|(line_no, line)| {
            let raw: Raw = serde_json::from_str(line).ok()?;
            let ts = raw.timestamp.as_deref().and_then(parse_timestamp_ms)?;
            let is_prompt = is_human_turn(&raw) && command_content(&raw).is_none();
            if !is_prompt {
                return None;
            }
            let behavior = raw
                .message
                .as_ref()
                .and_then(|message| message.content.as_ref())
                .map(classify_prompt_content)
                .unwrap_or_else(|| classify_prompt(""));
            Some((line_no, ts, behavior))
        })
        .collect()
}

/// A human prompt may be a string or contain multiple text blocks. Join the
/// actual text blocks in order, ignoring other block types (e.g. images).
/// Only the resulting behavior class leaves this function.
fn classify_prompt_content(content: &Value) -> PromptBehavior {
    match content {
        Value::String(text) => classify_prompt(text),
        Value::Array(blocks) => {
            let text = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            classify_prompt(&text)
        }
        _ => classify_prompt(""),
    }
}

/// One failed tool result: when it happened, its friction category, a readable
/// excerpt of the error text, the tool that produced it, and the call's target —
/// the file_path it edited or the command it ran, recovered from the originating
/// `tool_use` input (the error text alone often omits it, e.g. edit-precondition).
pub struct ToolError {
    pub epoch_ms: i64,
    pub category: ErrorCategory,
    pub excerpt: String,
    pub tool: String,
    pub target: String,
}

/// Extract failed tool results from a transcript — the raw material for friction
/// analysis. A tool result is a failure when it is flagged `is_error` or carries
/// a `tool_use_error` wrapper. A denied call is categorised from the entry's
/// `toolDenialKind` marker (see `denial_category`) and everything else from its
/// text (`core::friction`). Two details ride along so a report is actionable without
/// re-reading the transcript: a cleaned, truncated **excerpt** (the actual
/// failing path/file), and the originating **tool** — recovered by threading the
/// `tool_use` → `tool_result` link (the result's `tool_use_id` matches the
/// assistant `tool_use` block's `id`), so file-edit failures are told apart from,
/// say, a Playwright locator miss that merely reads as "not found".
pub fn extract_tool_errors(jsonl: &str) -> Vec<ToolError> {
    // tool_use id -> (tool name, target), filled as assistant records stream past
    // (a tool_use always precedes its result, so one forward pass suffices).
    let mut tool_calls: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let mut errors = Vec::new();
    for line in jsonl.lines() {
        let Ok(raw) = serde_json::from_str::<Raw>(line) else {
            continue;
        };
        match raw.kind.as_deref() {
            Some("assistant") => {
                let Some(blocks) = raw
                    .message
                    .as_ref()
                    .and_then(|message| message.content.as_ref())
                    .and_then(|content| content.as_array())
                else {
                    continue;
                };
                for block in blocks {
                    if block.get("type").and_then(|v| v.as_str()) != Some("tool_use") {
                        continue;
                    }
                    if let (Some(id), Some(name)) = (
                        block.get("id").and_then(|v| v.as_str()),
                        block.get("name").and_then(|v| v.as_str()),
                    ) {
                        let target = tool_target(block.get("input"));
                        tool_calls.insert(id.to_string(), (name.to_string(), target));
                    }
                }
            }
            Some("user") => {
                let Some(ts) = raw.timestamp.as_deref().and_then(parse_timestamp_ms) else {
                    continue;
                };
                let Some(blocks) = raw
                    .message
                    .as_ref()
                    .and_then(|message| message.content.as_ref())
                    .and_then(|content| content.as_array())
                else {
                    continue;
                };
                // Collected once: the marker needs their count, the loop needs
                // the blocks themselves.
                let failed: Vec<&Value> = blocks
                    .iter()
                    .filter(|block| is_failed_result(block))
                    .collect();
                // The marker sits on the entry and names no block, so it can only
                // be attributed when the entry holds a single failure. Every
                // transcript seen writes exactly one `tool_result` per entry;
                // were upstream ever to batch several, a shared marker would not
                // say which of them it denied, so the text decides for all.
                let denial = raw
                    .denial_kind
                    .as_deref()
                    .and_then(denial_category)
                    .filter(|_| failed.len() == 1);
                for block in failed {
                    let content_value = block.get("content");
                    // Classify on the JSON form (substring heuristics); excerpt
                    // from the human-readable text.
                    let content = content_value.map(|v| v.to_string()).unwrap_or_default();
                    let call = block
                        .get("tool_use_id")
                        .and_then(|v| v.as_str())
                        .and_then(|id| tool_calls.get(id));
                    let (tool, target) = match call {
                        Some((name, target)) => (name.clone(), target.clone()),
                        None => ("unknown".to_string(), String::new()),
                    };
                    errors.push(ToolError {
                        epoch_ms: ts,
                        category: failure_category(content_value, &content, denial),
                        excerpt: content_value.map(error_excerpt).unwrap_or_default(),
                        tool,
                        target,
                    });
                }
            }
            _ => {}
        }
    }
    errors
}

/// The friction category of one failed result, most structural source first:
/// the entry's denial marker, then the harness's sandbox report, then the text.
/// `json_text` is the content's JSON form, which the text heuristics match on.
fn failure_category(
    content: Option<&Value>,
    json_text: &str,
    denial: Option<ErrorCategory>,
) -> ErrorCategory {
    denial
        .or_else(|| content.and_then(|c| sandbox_category(&result_text(c))))
        .unwrap_or_else(|| classify_error(json_text))
}

/// The category of a refusal the Bash sandbox reported itself: a
/// `<sandbox_violations>` block the harness appends to the result, one
/// `deny <operation> <target>` line per refusal. A network operation is
/// `SandboxNetwork`; any other refused operation is a write the sandbox
/// guarded. `None` without a block, so the text classifier decides.
fn sandbox_category(text: &str) -> Option<ErrorCategory> {
    let (_, rest) = text.split_once("<sandbox_violations>")?;
    let block = rest.split("</sandbox_violations>").next().unwrap_or(rest);
    let operations: Vec<&str> = block
        .lines()
        .filter_map(|line| line.trim().strip_prefix("deny "))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    if operations.iter().any(|op| op.starts_with("network")) {
        Some(ErrorCategory::SandboxNetwork)
    } else if operations.is_empty() {
        None
    } else {
        Some(ErrorCategory::SandboxWrite)
    }
}

/// Whether a content block is a **failed** `tool_result`: flagged `is_error`, or
/// wrapping a `tool_use_error`.
fn is_failed_result(block: &Value) -> bool {
    block.get("type").and_then(|v| v.as_str()) == Some("tool_result")
        && (block.get("is_error").and_then(|v| v.as_bool()) == Some(true)
            || block.get("content").is_some_and(wraps_tool_use_error))
}

/// Whether a tool-result `content` carries the `tool_use_error` wrapper. Plain
/// string content — the common shape, and the one every wrapper uses — is
/// searched in place; only the array and object forms pay for a serialized copy.
/// This runs over every tool result in every transcript, most of which succeeded
/// and reach the substring test, so the copy is the cost worth not paying.
fn wraps_tool_use_error(content: &Value) -> bool {
    match content.as_str() {
        Some(text) => text.contains("tool_use_error"),
        None => content.to_string().contains("tool_use_error"),
    }
}

/// The friction category a denied tool call belongs to, from the `toolDenialKind`
/// marker Claude Code stamps on the denying entry. This is what makes denials
/// classifiable at all: the text below a denial is written by the *user's* hook,
/// so it carries arbitrary wording in an arbitrary language and no keyword list
/// can converge on it — while the marker is upstream's own, fixed vocabulary.
///
/// `None` for a kind we do not know, so the error text still gets its say;
/// upstream adds kinds over time and an unrecognised one must not erase what the
/// text already reveals. Teaching this map a new kind requires bumping
/// `ANALYZER_VERSION` (`store.rs`), or already-ingested sessions keep their old
/// categories forever (`docs/specs/storage.md`).
fn denial_category(kind: &str) -> Option<ErrorCategory> {
    match kind {
        // Refused by a permission rule, a PreToolUse hook, or auto mode's
        // classifier — all config the user owns and can relax.
        "permission-rule" | "automode-blocked" => Some(ErrorCategory::BlockedByHook),
        // The user answered no at the prompt: a stop, not a code fault.
        "user-rejected" => Some(ErrorCategory::Cancelled),
        _ => None,
    }
}

/// The subject of a tool call, from its `input`: the file it touched or the
/// command it ran — the first present of a small set of identifying fields. This
/// is what the error text frequently omits (an edit-precondition failure names
/// no path), so it is what a friction-by-file query needs.
fn tool_target(input: Option<&Value>) -> String {
    let Some(input) = input else {
        return String::new();
    };
    for key in [
        "file_path",
        "notebook_path",
        "path",
        "command",
        "pattern",
        "url",
    ] {
        if let Some(value) = input.get(key).and_then(|v| v.as_str()) {
            return clean_truncate(value);
        }
    }
    String::new()
}

/// Whitespace-collapse and truncate by Unicode scalar (never mid-character).
fn clean_truncate(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

/// Distil a tool-result `content` value into a short, readable excerpt: the text
/// payload (a bare string, or the joined `text` blocks), whitespace-collapsed and
/// truncated by Unicode scalar so multi-byte text is never split mid-character.
fn error_excerpt(content: &Value) -> String {
    clean_truncate(&result_text(content))
}

/// The readable text of a tool-result `content`: a bare string, or the joined
/// `text` blocks. Line breaks survive, which the sandbox report is read by.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// One unit of work Claude performed: a Bash command or a file edit.
pub struct WorkEvent {
    pub epoch_ms: i64,
    pub kind: &'static str,
    /// The ranking identity: the command's leading word, or the edited file's
    /// basename. Deliberately lossy — it is what groups a hotspot list.
    pub id: String,
    /// The edited file's full path (`file_edit` only). The basename cannot tell
    /// two same-named files apart, which matters for thrash detection
    /// (`core::thrash`) even though it does not for a hotspot ranking.
    pub path: Option<String>,
    /// What a Bash run did (`bash_cmd` only): the retry-loop and
    /// unsandboxed-retry detectors read it (`core::thrash`).
    pub bash: Option<BashRun>,
}

/// One Bash run as the detectors need it. The command and output are handed on
/// whole so the core can derive the check key and spot a failure the exit
/// status hid; neither is persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BashRun {
    pub command: String,
    /// `None` when the transcript holds no result for the call.
    pub outcome: Option<BashOutcome>,
    /// The result's readable text; empty when there is no result.
    pub output: String,
    /// Ran with the sandbox disabled (`dangerouslyDisableSandbox`).
    pub unsandboxed: bool,
}

/// Extract work events from a transcript: the leading word of each Bash command
/// (`kind = "bash_cmd"`) and each Edit/Write target (`kind = "file_edit"`). These
/// drive the command-mix and file-hotspot views — where effort (and churn)
/// concentrates.
pub fn extract_work_events(jsonl: &str) -> Vec<WorkEvent> {
    let outcomes = result_outcomes(jsonl);
    let mut events = Vec::new();
    for line in jsonl.lines() {
        let Ok(raw) = serde_json::from_str::<Raw>(line) else {
            continue;
        };
        if raw.kind.as_deref() != Some("assistant") {
            continue;
        }
        let Some(ts) = raw.timestamp.as_deref().and_then(parse_timestamp_ms) else {
            continue;
        };
        let Some(blocks) = raw
            .message
            .as_ref()
            .and_then(|message| message.content.as_ref())
            .and_then(|content| content.as_array())
        else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(|v| v.as_str()) != Some("tool_use") {
                continue;
            }
            let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let input = block.get("input");
            match name {
                "Bash" => {
                    let Some(command) = input
                        .and_then(|i| i.get("command"))
                        .and_then(|v| v.as_str())
                    else {
                        continue;
                    };
                    let Some(leading) = command.split_whitespace().next() else {
                        continue;
                    };
                    let backgrounded = input
                        .and_then(|i| i.get("run_in_background"))
                        .and_then(|v| v.as_bool())
                        == Some(true);
                    // A background run's result only says it started — or, for
                    // one the harness moved there on timeout, that it is still
                    // going. Its real end is not in this record.
                    let result = block
                        .get("id")
                        .and_then(|v| v.as_str())
                        .and_then(|id| outcomes.get(id))
                        .filter(|_| !backgrounded)
                        .filter(|(_, text)| {
                            !text
                                .lines()
                                .next()
                                .is_some_and(|line| line.contains("moved to the background"))
                        });
                    let unsandboxed = input
                        .and_then(|i| i.get("dangerouslyDisableSandbox"))
                        .and_then(|v| v.as_bool())
                        == Some(true);
                    events.push(WorkEvent {
                        epoch_ms: ts,
                        kind: "bash_cmd",
                        id: leading.to_string(),
                        path: None,
                        bash: Some(BashRun {
                            command: command.to_string(),
                            outcome: result.map(|(outcome, _)| *outcome),
                            unsandboxed,
                            output: result.map(|(_, text)| text.clone()).unwrap_or_default(),
                        }),
                    });
                }
                "Edit" | "Write" | "NotebookEdit" => {
                    if let Some(path) = input
                        .and_then(|i| i.get("file_path"))
                        .and_then(|v| v.as_str())
                    {
                        events.push(WorkEvent {
                            epoch_ms: ts,
                            kind: "file_edit",
                            id: basename(path).to_string(),
                            path: Some(path.to_string()),
                            bash: None,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    events
}

/// A session's hook traces, plus the ordered calls and human turns a block's
/// retry cost is measured over (`core::hook::retry_calls`).
#[derive(Debug, Default, PartialEq)]
pub struct HookActivity {
    pub traces: Vec<HookTrace>,
    pub steps: Vec<Step>,
}

/// The fields of a raw entry that hook traces live in.
#[derive(Deserialize)]
struct RawHookEntry {
    #[serde(rename = "type")]
    kind: Option<String>,
    subtype: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
    attachment: Option<Value>,
    #[serde(rename = "hookInfos")]
    hook_infos: Option<Vec<Value>>,
    #[serde(rename = "preventedContinuation")]
    prevented_continuation: Option<bool>,
    #[serde(rename = "toolDenialKind")]
    denial_kind: Option<String>,
    message: Option<RawMessage>,
}

/// Extract the traces hooks left, and the session's call/turn sequence. Only
/// what Claude Code recorded is read: a hook that passed silently left nothing
/// (`docs/specs/session-format.md` "Hook traces").
pub fn extract_hook_activity(jsonl: &str) -> HookActivity {
    let mut activity = HookActivity::default();
    // Call id -> its index in `steps`, so a later result can mark it failed.
    let mut call_at: HashMap<String, usize> = HashMap::new();
    for line in jsonl.lines() {
        let Ok(raw) = serde_json::from_str::<RawHookEntry>(line) else {
            continue;
        };
        let Some(ts) = raw.timestamp.as_deref().and_then(parse_timestamp_ms) else {
            continue;
        };
        let blocks = raw
            .message
            .as_ref()
            .and_then(|message| message.content.as_ref())
            .and_then(|content| content.as_array());
        match (raw.kind.as_deref(), raw.subtype.as_deref()) {
            (Some("assistant"), _) => {
                for block in blocks.into_iter().flatten() {
                    if block.get("type").and_then(|v| v.as_str()) != Some("tool_use") {
                        continue;
                    }
                    if let (Some(id), Some(tool)) = (
                        block.get("id").and_then(|v| v.as_str()),
                        block.get("name").and_then(|v| v.as_str()),
                    ) {
                        call_at.insert(id.to_string(), activity.steps.len());
                        activity.steps.push(Step::Call {
                            epoch_ms: ts,
                            id: id.to_string(),
                            tool: tool.to_string(),
                            result: CallResult::Pending,
                        });
                    }
                }
            }
            (Some("user"), _) => {
                let results: Vec<&Value> = blocks
                    .into_iter()
                    .flatten()
                    .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
                    .collect();
                if results.is_empty() {
                    // Decided by structure: a prompt that merely mentions a
                    // tool result in its text is still the human's turn.
                    if raw.is_meta != Some(true) {
                        activity.steps.push(Step::HumanTurn);
                    }
                    continue;
                }
                // The marker names no block, so — as for friction — it is only
                // attributed when the entry holds a single failed result.
                let marked = raw.denial_kind.is_some()
                    && results.iter().filter(|r| is_failed_result(r)).count() == 1;
                for result in results {
                    let id = result.get("tool_use_id").and_then(|v| v.as_str());
                    let block = block_trace(ts, result);
                    // Refused before it ran — by a hook, a rule, or the user — is
                    // not a failure of the tool, and reaches no post-execution hook.
                    let outcome = if block.is_some()
                        || (marked && is_failed_result(result))
                        || is_unmarked_denial(result)
                    {
                        CallResult::Denied
                    } else if is_failed_result(result) {
                        CallResult::Failed
                    } else {
                        CallResult::Succeeded
                    };
                    if let Some(Step::Call {
                        result: answered, ..
                    }) = id
                        .and_then(|id| call_at.get(id))
                        .and_then(|&at| activity.steps.get_mut(at))
                    {
                        *answered = outcome;
                    }
                    activity.traces.extend(block);
                }
            }
            (Some("attachment"), _) => {
                if let Some(trace) = raw
                    .attachment
                    .as_ref()
                    .and_then(|a| attachment_trace(ts, a))
                {
                    activity.traces.push(trace);
                }
            }
            (Some("system"), Some("stop_hook_summary")) => {
                let runs: Vec<(&str, Option<i64>)> = raw
                    .hook_infos
                    .iter()
                    .flatten()
                    .filter_map(|info| {
                        let command = info.get("command").and_then(|c| c.as_str())?;
                        let duration = info.get("durationMs").and_then(|d| d.as_i64());
                        Some((command, duration))
                    })
                    // Claude Code's own stop handling, not a configured hook.
                    .filter(|(command, _)| *command != "callback")
                    .collect();
                // The summary says the stop was prevented, not by which hook: it
                // is one hook's block only when there was one hook to do it.
                let prevented = raw.prevented_continuation == Some(true);
                if prevented && runs.len() != 1 {
                    activity.traces.push(HookTrace {
                        epoch_ms: ts,
                        event: "Stop".to_string(),
                        subject: None,
                        command: None,
                        outcome: HookOutcome::Blocked,
                        exit_code: None,
                        duration_ms: None,
                        context_tokens: 0,
                        tool_use_id: None,
                    });
                }
                let outcome = if prevented && runs.len() == 1 {
                    HookOutcome::Blocked
                } else {
                    HookOutcome::Ok
                };
                for (command, duration_ms) in runs {
                    activity.traces.push(HookTrace {
                        epoch_ms: ts,
                        event: "Stop".to_string(),
                        subject: None,
                        command: named_command(command),
                        outcome,
                        exit_code: None,
                        duration_ms,
                        context_tokens: 0,
                        tool_use_id: None,
                    });
                }
            }
            _ => {}
        }
    }
    activity
}

/// A refusal in a transcript that predates the `toolDenialKind` marker, read
/// from upstream's fixed wording for a rule's or the user's refusal — the same
/// fallback `is_rule_denial` uses.
fn is_unmarked_denial(result: &Value) -> bool {
    const REFUSALS: [&str; 2] = [
        "Permission for this action was denied",
        "The user doesn't want to proceed with this tool use",
    ];
    is_failed_result(result)
        && result.get("content").is_some_and(|content| {
            let text = content.to_string();
            REFUSALS.iter().any(|refusal| text.contains(refusal))
        })
}

/// The text Claude Code writes ahead of a hook's own message when the hook
/// blocked a call: `<Event>:<subject> hook error: [<command>]`.
const BLOCK_MARKER: &str = " hook error: [";

/// A block trace from a failed `tool_result`, read from upstream's fixed prefix
/// alone — the hook's message after it is never parsed.
fn block_trace(ts: i64, result: &Value) -> Option<HookTrace> {
    if !is_failed_result(result) {
        return None;
    }
    let text = match result.get("content")? {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .find_map(|b| b.get("text").and_then(|t| t.as_str()))?
            .to_string(),
        _ => return None,
    };
    let (name, rest) = text.split_once(BLOCK_MARKER)?;
    let (event, subject) = name.split_once(':')?;
    if event.is_empty() || !event.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return None;
    }
    let command = rest
        .find("]: ")
        .or_else(|| rest.rfind(']'))
        .map(|end| &rest[..end])?;
    Some(HookTrace {
        epoch_ms: ts,
        event: event.to_string(),
        subject: Some(subject.to_string()).filter(|s| !s.is_empty()),
        command: named_command(command),
        outcome: HookOutcome::Blocked,
        exit_code: None,
        duration_ms: None,
        context_tokens: 0,
        tool_use_id: result
            .get("tool_use_id")
            .and_then(|v| v.as_str())
            .map(String::from),
    })
}

/// A trace from a hook attachment (`hook_success`, `hook_non_blocking_error`,
/// `hook_additional_context`). One whose `hookName` does not begin with its
/// event is Claude Code's own injection, not a hook, and yields nothing.
fn attachment_trace(ts: i64, attachment: &Value) -> Option<HookTrace> {
    let field = |key: &str| attachment.get(key).and_then(|v| v.as_str());
    let outcome = match field("type")? {
        "hook_success" => HookOutcome::Ok,
        "hook_non_blocking_error" => HookOutcome::Error,
        "hook_additional_context" => HookOutcome::Context,
        _ => return None,
    };
    let event = field("hookEvent")?;
    let subject = match field("hookName")?.strip_prefix(event)? {
        "" => None,
        rest => Some(rest.strip_prefix(':')?.to_string()),
    };
    let context_tokens = match outcome {
        HookOutcome::Context => attachment
            .get("content")
            .and_then(|c| c.as_array())
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str())
            .map(approx_tokens)
            .sum(),
        _ => 0,
    };
    Some(HookTrace {
        epoch_ms: ts,
        event: event.to_string(),
        subject,
        command: field("command").and_then(named_command),
        outcome,
        exit_code: attachment.get("exitCode").and_then(|v| v.as_i64()),
        duration_ms: attachment.get("durationMs").and_then(|v| v.as_i64()),
        context_tokens,
        tool_use_id: field("toolUseID").map(String::from),
    })
}

/// The command a trace names, or `None` for the anonymous placeholder Claude
/// Code sometimes writes instead (`command hook`, `command hook 2`).
fn named_command(command: &str) -> Option<String> {
    let anonymous = command
        .strip_prefix("command hook")
        .is_some_and(|rest| rest.trim().chars().all(|ch| ch.is_ascii_digit()));
    (!anonymous && !command.is_empty()).then(|| command.to_string())
}

/// Extract every config-file load a transcript records: each file the
/// `instructions` attachment lists at session start, and each `nested_memory`
/// attachment written when a touched file pulled in a conditional rule or a
/// subdirectory `CLAUDE.md` (`docs/specs/session-format.md`). Only path,
/// timestamp and file class are read — never the injected text.
pub fn extract_context_loads(jsonl: &str) -> Vec<ContextLoad> {
    let mut loads = Vec::new();
    for line in jsonl.lines() {
        // Cheap pre-filter: nearly every line is not a load attachment.
        if !(line.contains("\"nested_memory\"") || line.contains("\"instructions\"")) {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if record.get("type").and_then(Value::as_str) != Some("attachment") {
            continue;
        }
        let Some(epoch_ms) = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_timestamp_ms)
        else {
            continue;
        };
        let Some(attachment) = record.get("attachment") else {
            continue;
        };
        let version = record
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string);
        match attachment.get("type").and_then(Value::as_str) {
            Some("instructions") => {
                let files = attachment.get("files").and_then(Value::as_array);
                for file in files.into_iter().flatten() {
                    let Some(path) = file.get("path").and_then(Value::as_str) else {
                        continue;
                    };
                    let class = if file.get("type").and_then(Value::as_str) == Some("AutoMem") {
                        FileClass::Memory
                    } else if is_rules_path(path) {
                        FileClass::Rule
                    } else {
                        FileClass::ClaudeMd
                    };
                    loads.push(ContextLoad {
                        epoch_ms,
                        path: path.to_string(),
                        class,
                        trigger: LoadTrigger::Startup,
                        version: version.clone(),
                    });
                }
            }
            Some("nested_memory") => {
                let content = attachment.get("content");
                let Some(path) = attachment
                    .get("path")
                    .or_else(|| content.and_then(|c| c.get("path")))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let is_rule = content
                    .and_then(|c| c.get("isRule"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let has_globs = content
                    .and_then(|c| c.get("globs"))
                    .and_then(Value::as_array)
                    .is_some_and(|globs| !globs.is_empty());
                let auto_memory =
                    content.and_then(|c| c.get("type")).and_then(Value::as_str) == Some("AutoMem");
                let class = if is_rule || has_globs {
                    FileClass::Rule
                } else if auto_memory {
                    FileClass::Memory
                } else {
                    FileClass::ClaudeMd
                };
                loads.push(ContextLoad {
                    epoch_ms,
                    path: path.to_string(),
                    class,
                    trigger: LoadTrigger::OnDemand,
                    version,
                });
            }
            _ => {}
        }
    }
    loads
}

/// Whether a startup-loaded file sits under a `rules` directory. The
/// `instructions` entry does not say which files are rules, and the label only
/// matters for a load the catalog cannot match by path.
fn is_rules_path(path: &str) -> bool {
    path.split(['/', '\\']).any(|segment| segment == "rules")
}

/// The outcome of every tool call that has a result, by `tool_use_id`, judged
/// exactly as `extract_tool_errors` judges a failure so a failed Bash run and
/// its `tool_error` row always agree on the category.
fn result_outcomes(jsonl: &str) -> HashMap<String, (BashOutcome, String)> {
    let mut outcomes = HashMap::new();
    for line in jsonl.lines() {
        if !line.contains("tool_result") {
            continue;
        }
        let Ok(raw) = serde_json::from_str::<Raw>(line) else {
            continue;
        };
        if raw.kind.as_deref() != Some("user") {
            continue;
        }
        let Some(blocks) = raw
            .message
            .as_ref()
            .and_then(|message| message.content.as_ref())
            .and_then(|content| content.as_array())
        else {
            continue;
        };
        let failed = blocks.iter().filter(|b| is_failed_result(b)).count();
        let denial = raw
            .denial_kind
            .as_deref()
            .and_then(denial_category)
            .filter(|_| failed == 1);
        for block in blocks {
            if block.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                continue;
            }
            let Some(id) = block.get("tool_use_id").and_then(|v| v.as_str()) else {
                continue;
            };
            let outcome = if is_failed_result(block) {
                let content = block.get("content");
                let json_text = content.map(|v| v.to_string()).unwrap_or_default();
                BashOutcome::Failed(failure_category(content, &json_text, denial))
            } else {
                BashOutcome::Ok
            };
            let text = block.get("content").map(result_text).unwrap_or_default();
            outcomes.insert(id.to_string(), (outcome, text));
        }
    }
    outcomes
}

/// Count the main-thread tool calls — every assistant `tool_use` block, whatever
/// the tool. This is the exposure the friction rate is measured against: the
/// failures come from the same thread, and a session's length in calls varies
/// far more than its count (`core::effect`).
pub fn count_tool_calls(jsonl: &str) -> u64 {
    jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Raw>(line).ok())
        .filter(|raw| raw.kind.as_deref() == Some("assistant"))
        .filter_map(|raw| {
            let blocks = raw.message?.content?;
            Some(
                blocks
                    .as_array()?
                    .iter()
                    .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_use"))
                    .count() as u64,
            )
        })
        .sum()
}

/// Count the denials an allow rule could have prevented — the friction signal
/// behind the `permission` surface. A denying entry states its own reason, so
/// counting is structural wherever that marker is present; a user's own "no" is
/// excluded, since no rule change would have avoided it. Older transcripts carry
/// no marker, so the English denial phrase remains as a fallback — that part is
/// still a lower-confidence heuristic (`docs/specs/session-format.md`).
pub fn count_permission_denials(jsonl: &str) -> usize {
    jsonl.lines().filter(|line| is_rule_denial(line)).count()
}

/// Whether one raw entry is a denial an allow rule could have prevented.
fn is_rule_denial(line: &str) -> bool {
    const MARKER: &str = "Permission for this action was denied";
    match line_denial_kind(line).as_deref().map(denial_category) {
        // A kind we know decides on its own — including deciding *against*, as a
        // user's own "no" does.
        Some(Some(category)) => category == ErrorCategory::BlockedByHook,
        // No marker, or one we do not recognise: let the text speak.
        _ => line.contains("tool_result") && line.contains(MARKER),
    }
}

/// The denial marker on one raw entry, parsed only for lines that mention it so
/// the common case stays a substring check.
fn line_denial_kind(line: &str) -> Option<String> {
    if !line.contains("toolDenialKind") {
        return None;
    }
    serde_json::from_str::<Raw>(line)
        .ok()
        .and_then(|raw| raw.denial_kind)
}

/// The working directory a session started in — the project root. Records carry
/// a `cwd` field; a session that changes directory mid-way stamps later records
/// with the child path, so the **first** recorded cwd is the root (it is the
/// directory the transcript's own cwd-slug encodes, and it is deterministic).
/// `None` when no record carries one.
pub fn session_cwd(jsonl: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct RawCwd {
        cwd: Option<String>,
    }
    jsonl.lines().find_map(|line| {
        serde_json::from_str::<RawCwd>(line)
            .ok()
            .and_then(|raw| raw.cwd)
    })
}

/// The `promptId` a subagent transcript was spawned under — the coarse join key
/// back to the spawning span. Read from the first record that carries one.
pub fn subagent_prompt_id(jsonl: &str) -> Option<String> {
    jsonl.lines().find_map(|line| {
        serde_json::from_str::<Raw>(line)
            .ok()
            .and_then(|raw| raw.prompt_id)
    })
}

/// What a subagent transcript's **sidecar** says about the run: which agent type
/// ran, which `Agent` call spawned it, and where it sits in the spawn tree.
///
/// The transcript itself never names the agent type, so without the sidecar a
/// run's cost cannot be attributed to a type at all. Only the fields the tool
/// needs are read, and every one is optional — a sidecar from a newer (or
/// older) Claude Code still yields whatever it does carry, and a missing file
/// yields `None` rather than a guess (`docs/specs/session-format.md`).
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct SubagentSidecar {
    #[serde(rename = "agentType")]
    pub agent_type: Option<String>,
    #[serde(rename = "toolUseId")]
    pub tool_use_id: Option<String>,
    #[serde(rename = "parentAgentId")]
    pub parent_agent_id: Option<String>,
    #[serde(rename = "spawnDepth")]
    pub spawn_depth: Option<u32>,
    /// The model the spawning call asked for, as written — not the model the
    /// run used, which only its own transcript records.
    #[serde(rename = "model")]
    pub requested_model: Option<String>,
}

/// Parse a subagent sidecar's JSON. `None` when the text is not readable JSON —
/// an absent or malformed sidecar leaves the run's type unknown, which every
/// consumer reports as unknown rather than filling in.
pub fn parse_subagent_sidecar(json: &str) -> Option<SubagentSidecar> {
    serde_json::from_str(json).ok()
}

/// The subagent's own id, from its transcript file name `agent-<agentId>.jsonl`
/// — the key a nested run's sidecar names as its parent.
pub fn subagent_id_from_file_name(file_stem: &str) -> String {
    file_stem
        .strip_prefix("agent-")
        .unwrap_or(file_stem)
        .to_string()
}

/// Where a session's subagent transcripts live: `<sessionId>/subagents/` beside
/// the main transcript (`docs/specs/session-format.md`).
///
/// A path rule, not a read — the shell still does the walking. It lives here
/// because the *layout* is Claude Code's, so a release that moves these files
/// changes this function and nothing downstream
/// (`.claude/rules/format-isolation.md`).
pub fn subagents_dir(transcript: &Path) -> PathBuf {
    transcript.with_extension("").join("subagents")
}

/// The sidecar beside a subagent transcript: `agent-<id>.jsonl` →
/// `agent-<id>.meta.json`.
pub fn subagent_sidecar_path(run_path: &Path) -> PathBuf {
    run_path.with_extension("meta.json")
}

fn parse_timestamp_ms(timestamp: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Classify a `tool_use` content block into a domain record kind: the Skill tool
/// is a tool-path skill invocation, the Agent tool is a subagent spawn, and any
/// other named tool is a `ToolUse` (the core decides which are MCP). Returns
/// `None` for non-`tool_use` blocks.
fn tool_use_kind(block: &Value, caller_model: Option<&str>) -> Option<RecordKind> {
    if block.get("type")?.as_str()? != "tool_use" {
        return None;
    }
    let name = block.get("name")?.as_str()?;
    match name {
        "Skill" => {
            let skill = block.get("input")?.get("skill")?.as_str()?.to_string();
            Some(RecordKind::SkillInvocation {
                skill,
                source: Source::Tool,
            })
        }
        "Agent" => {
            let input = block.get("input")?;
            let agent = input.get("subagent_type")?.as_str()?.to_string();
            // The spawning turn's prompt id is threaded in by parse_session; the
            // Agent record itself does not carry it. The block's own id does
            // identify this call, and the spawned transcript names it back.
            Some(RecordKind::AgentSpawn {
                agent,
                tool_use_id: block.get("id").and_then(|id| id.as_str()).map(String::from),
                prompt_id: None,
                requested_model: input
                    .get("model")
                    .and_then(|model| model.as_str())
                    .filter(|model| !model.is_empty())
                    .map(String::from),
                caller_model: caller_model
                    .filter(|model| *model != SYNTHETIC_MODEL)
                    .map(String::from),
            })
        }
        tool => Some(RecordKind::ToolUse {
            tool: tool.to_string(),
        }),
    }
}

/// The skill name from a `<command-name>/NAME</command-name>` tag, leading slash
/// stripped. The caller passes only a verified command-wrapper string
/// (`command_content`), so this is structural, not a substring scan over
/// arbitrary content — see `docs/specs/session-format.md`.
fn extract_command_name(content: &str) -> Option<String> {
    let start = content.find("<command-name>")? + "<command-name>".len();
    let end = start + content[start..].find("</command-name>")?;
    let name = content[start..end].trim().trim_start_matches('/').trim();
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::span::extract_spans;

    #[test]
    fn a_line_with_invalid_utf8_is_decoded_lossily_and_counted() {
        // A synthetic line cut mid multi-byte character (`e5 a0` is the head of
        // a 3-byte sequence), as a truncated `api-request-blob` line can be.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(
            br#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"<command-name>/git-commit</command-name>"}}"#,
        );
        bytes.push(b'\n');
        bytes.extend_from_slice(br#"{"type":"api-request-blob","blob":""#);
        bytes.extend_from_slice(&[0xe5, 0xa0]);
        bytes.push(b'\n');
        bytes.extend_from_slice(
            br#"{"type":"user","timestamp":"2026-01-01T00:00:05.000Z","message":{"content":"thanks"}}"#,
        );

        let decoded = decode_transcript(&bytes);

        assert_eq!(decoded.invalid_lines, 1);
        assert_eq!(decoded.byte_len, bytes.len());
        let stamps: Vec<i64> = parse_session(&decoded.text)
            .iter()
            .map(|r| r.timestamp_ms)
            .collect();
        assert_eq!(stamps.first(), Some(&1_767_225_600_000));
        assert_eq!(stamps.last(), Some(&1_767_225_605_000));
    }

    #[test]
    fn a_valid_transcript_decodes_unchanged_with_no_invalid_lines() {
        let text = "{\"type\":\"user\"}\n{\"content\":\"日本語\"}\n";

        let decoded = decode_transcript(text.as_bytes());

        assert_eq!(decoded.text, text);
        assert_eq!(decoded.invalid_lines, 0);
        assert_eq!(decoded.byte_len, text.len());
    }

    #[test]
    fn parses_a_slash_invocation_with_its_assistant_cost() {
        // A synthetic, fabricated transcript — never a real one (privacy rule).
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"<command-name>/git-commit</command-name>"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":40}}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:03.000Z","message":{"model":"claude-opus-4-7","usage":{"input_tokens":0,"cache_read_input_tokens":250,"cache_creation_input_tokens":0,"output_tokens":60}}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:05.000Z","message":{"content":"thanks"}}"#,
        );

        let spans = extract_spans(
            &parse_session(jsonl),
            crate::core::span::DEFAULT_IDLE_GAP_MS,
        );

        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.skill, "git-commit");
        assert_eq!(span.source, Source::Slash);
        assert_eq!(span.out_tokens, 100); // 40 + 60
        assert_eq!(span.ctx_growth, 150); // (250 - 100), the closing prompt excluded
        assert_eq!(span.duration_sec, 3.0); // last in-window record at 3s, start at 0s
        assert_eq!(span.model.as_deref(), Some("claude-opus-4-7"));
    }

    #[test]
    fn a_main_thread_message_split_across_lines_is_counted_once() {
        // Claude Code writes one line per content block (thinking, text,
        // tool_use) of an assistant message, and on the main thread every line
        // repeats the same `message.usage`. Three lines are one API response.
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"<command-name>/git-commit</command-name>"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"id":"msg_a","model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":100},"content":[{"type":"thinking","thinking":"..."}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.500Z","message":{"id":"msg_a","model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":100},"content":[{"type":"text","text":"..."}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"id":"msg_a","model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":100},"content":[{"type":"tool_use","name":"Bash","input":{"command":"true"}}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:04.000Z","message":{"id":"msg_b","model":"claude-opus-4-7","usage":{"input_tokens":0,"cache_read_input_tokens":250,"cache_creation_input_tokens":0,"output_tokens":60},"content":[{"type":"text","text":"done"}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:05.000Z","message":{"content":"thanks"}}"#,
        );

        let spans = extract_spans(
            &parse_session(jsonl),
            crate::core::span::DEFAULT_IDLE_GAP_MS,
        );

        let span = &spans[0];
        assert_eq!(span.out_tokens, 160); // msg_a once (100) + msg_b (60)
        // The repeated lines still shape the other metrics exactly as before.
        assert_eq!(span.ctx_growth, 150);
        assert_eq!(span.duration_sec, 4.0);
    }

    #[test]
    fn a_message_whose_lines_straddle_a_span_boundary_is_charged_once() {
        // The response thinks inside the first span, then its tool_use line
        // invokes a skill — which closes that span and opens the next one. The
        // response's output must land in exactly one of the two.
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"<command-name>/git-commit</command-name>"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"id":"msg_a","model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":100},"content":[{"type":"thinking","thinking":"..."}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"id":"msg_a","model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":100},"content":[{"type":"tool_use","name":"Skill","input":{"skill":"loop"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:05.000Z","message":{"content":"thanks"}}"#,
        );

        let spans = extract_spans(
            &parse_session(jsonl),
            crate::core::span::DEFAULT_IDLE_GAP_MS,
        );

        assert_eq!(spans.len(), 2);
        let total: u64 = spans.iter().map(|span| span.out_tokens).sum();
        assert_eq!(total, 100);
    }

    #[test]
    fn an_assistant_line_without_a_message_id_keeps_its_own_value() {
        // Nothing ties id-less lines together, so each reports what it carries.
        let jsonl = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"model":"claude-opus-4-7","usage":{"output_tokens":40}}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"model":"claude-opus-4-7","usage":{"output_tokens":40}}}"#,
        );

        let total = crate::core::usage::output_tokens(&parse_session(jsonl));

        assert_eq!(total, 80);
    }

    #[test]
    fn a_subagent_message_split_across_lines_keeps_its_final_cumulative_value() {
        // In a subagent transcript the per-line usage of a multi-line message is
        // a running total, not a repeat: the last line carries the whole message.
        let jsonl = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"id":"msg_a","model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":30},"content":[{"type":"thinking","thinking":"..."}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"id":"msg_a","model":"claude-opus-4-7","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0,"output_tokens":100},"content":[{"type":"tool_use","name":"Bash","input":{"command":"true"}}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:04.000Z","message":{"id":"msg_b","model":"claude-opus-4-7","usage":{"input_tokens":0,"cache_read_input_tokens":250,"cache_creation_input_tokens":0,"output_tokens":20},"content":[{"type":"text","text":"done"}]}}"#,
        );

        let total = crate::core::usage::output_tokens(&parse_session(jsonl));

        assert_eq!(total, 120); // msg_a's final 100 + msg_b's 20
    }

    #[test]
    fn detects_a_tool_path_invocation_from_a_skill_tool_use() {
        let jsonl = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"model":"claude-opus-4-7","usage":{"input_tokens":5,"cache_read_input_tokens":5,"cache_creation_input_tokens":0,"output_tokens":1},"content":[{"type":"tool_use","name":"Skill","input":{"skill":"loop"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":"done"}}"#,
        );

        let spans = extract_spans(
            &parse_session(jsonl),
            crate::core::span::DEFAULT_IDLE_GAP_MS,
        );

        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].skill, "loop");
        assert_eq!(spans[0].source, Source::Tool);
    }

    #[test]
    fn detects_a_command_wrapper_that_leads_with_command_message() {
        // Real invocations lead with <command-message>, then <command-name>.
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"<command-message>git-commit</command-message>\n<command-name>/git-commit</command-name>"}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":"ok"}}"#,
        );

        let spans = extract_spans(
            &parse_session(jsonl),
            crate::core::span::DEFAULT_IDLE_GAP_MS,
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].skill, "git-commit");
    }

    #[test]
    fn work_events_capture_bash_leading_word_and_edit_basename() {
        let jsonl = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cd /x && cargo test"}}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"/a/b/cli.rs"}}]}}"#,
        );
        let events = extract_work_events(jsonl);
        assert_eq!(events[0].kind, "bash_cmd");
        assert_eq!(events[0].id, "cd"); // leading word only
        assert_eq!(events[0].path, None);
        assert_eq!(events[1].kind, "file_edit");
        assert_eq!(events[1].id, "cli.rs"); // basename, for hotspot ranking
        // The full path rides along so thrash detection can tell two same-named
        // files apart.
        assert_eq!(events[1].path.as_deref(), Some("/a/b/cli.rs"));
    }

    #[test]
    fn work_events_take_the_edit_basename_from_a_backslash_path() {
        // A transcript written on Windows spells the target natively, and the
        // same file also arrives with forward slashes. Both must land on one id
        // or the hotspot list ranks spellings instead of files.
        let jsonl = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"C:\\example\\repo\\cli.rs"}}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"repo/cli.rs"}}]}}"#,
        );
        let events = extract_work_events(jsonl);
        assert_eq!(events[0].id, "cli.rs");
        assert_eq!(events[1].id, "cli.rs");
        // The full path still distinguishes them for thrash detection.
        assert_eq!(events[0].path.as_deref(), Some(r"C:\example\repo\cli.rs"));
    }

    #[test]
    fn a_bash_work_event_carries_the_command_its_outcome_and_the_sandbox_flag() {
        let jsonl = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"rm /tmp/example/x"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":"rm: /tmp/example/x: Operation not permitted"}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"tool_use","id":"toolu_2","name":"Bash","input":{"command":"rm /tmp/example/x","dangerouslyDisableSandbox":true}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2","content":""}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:04.000Z","message":{"content":[{"type":"tool_use","id":"toolu_3","name":"Bash","input":{"command":"ls"}}]}}"#,
        );
        let runs: Vec<BashRun> = extract_work_events(jsonl)
            .into_iter()
            .filter_map(|e| e.bash)
            .collect();
        assert_eq!(
            runs,
            vec![
                BashRun {
                    command: "rm /tmp/example/x".to_string(),
                    outcome: Some(BashOutcome::Failed(ErrorCategory::SandboxWrite)),
                    unsandboxed: false,
                    output: "rm: /tmp/example/x: Operation not permitted".to_string(),
                },
                BashRun {
                    command: "rm /tmp/example/x".to_string(),
                    outcome: Some(BashOutcome::Ok),
                    unsandboxed: true,
                    output: String::new(),
                },
                // The transcript ended before the result: unknown, not a pass.
                BashRun {
                    command: "ls".to_string(),
                    outcome: None,
                    unsandboxed: false,
                    output: String::new(),
                },
            ]
        );
    }

    #[test]
    fn a_background_run_has_no_outcome_yet() {
        // The result only says the command started; how it ended is unknown.
        let jsonl = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"cargo test","run_in_background":true}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Command running in background with ID: abc123."}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"tool_use","id":"toolu_2","name":"Bash","input":{"command":"cargo test"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:10:00.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2","content":"Command did not finish within its 600s timeout and was moved to the background (ID: def456)."}]}}"#,
        );
        let outcomes: Vec<Option<BashOutcome>> = extract_work_events(jsonl)
            .into_iter()
            .filter_map(|e| e.bash.map(|run| run.outcome))
            .collect();
        assert_eq!(outcomes, vec![None, None]);
    }

    #[test]
    fn a_sandbox_violations_block_classifies_a_network_refusal_structurally() {
        // The command's own output reads like a missing path; the harness's
        // block says what actually happened.
        let jsonl = r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","is_error":true,"content":"Exit code 1\nerror: No such file\n<sandbox_violations>\ndeny network-outbound example.invalid:443 (not allowed)\n</sandbox_violations>"}]}}"#;
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors[0].category, ErrorCategory::SandboxNetwork);
    }

    #[test]
    fn a_sandbox_violations_block_naming_a_file_operation_is_a_sandbox_write() {
        let jsonl = r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","is_error":true,"content":"Exit code 1\n<sandbox_violations>\ndeny file-write-create /tmp/example/y\n</sandbox_violations>"}]}}"#;
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors[0].category, ErrorCategory::SandboxWrite);
    }

    #[test]
    fn counts_permission_denials_in_tool_results_only() {
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","content":"Permission for this action was denied by the user"}]}}"#,
            "\n",
            // The same phrase quoted in a prompt is not a denial.
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":"why does Permission for this action was denied appear?"}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#,
        );
        assert_eq!(count_permission_denials(jsonl), 1);
    }

    #[test]
    fn prompt_pointers_point_at_user_prompts_only() {
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"do the thing"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"output_tokens":1}}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03.000Z","message":{"content":"and another"}}"#,
        );

        let pointers = extract_prompt_pointers(jsonl);
        // Lines 0 and 3 are prompts; line 1 is assistant, line 2 a tool result.
        let lines: Vec<usize> = pointers.iter().map(|(line, _, _)| *line).collect();
        assert_eq!(lines, vec![0, 3]);
        assert!(
            pointers
                .iter()
                .all(|(_, _, b)| *b == crate::core::prompt::PromptBehavior::Instruct)
        );
    }

    #[test]
    fn a_prompt_about_tool_results_closes_a_skill_span() {
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"<command-name>/git-commit</command-name>"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"output_tokens":40}}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"tool_result","content":"done"}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03.000Z","message":{"content":"How does tool_result work?"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:04.000Z","message":{"usage":{"output_tokens":60}}}"#,
        );

        let spans = extract_spans(
            &parse_session(jsonl),
            crate::core::span::DEFAULT_IDLE_GAP_MS,
        );
        assert_eq!(spans.len(), 1);
        // The follow-up question is a new turn, not part of the skill.
        assert_eq!(spans[0].out_tokens, 40);
        assert_eq!(spans[0].duration_sec, 1.0);
        assert!(!spans[0].is_trailing);

        let prompts = extract_prompt_pointers(jsonl);
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].0, 3);
        assert_eq!(prompts[0].2, PromptBehavior::Question);
    }

    #[test]
    fn prompt_detection_uses_the_type_of_content_blocks_not_their_text() {
        let jsonl = [
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"text","text":"explain tool_result"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_\u0072esult","content":"done"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","isMeta":true,"message":{"content":"explain tool_result"}}"#,
        ]
        .join("\n");

        let records = parse_session(&jsonl);
        assert_eq!(records.len(), 1);
        assert!(matches!(records[0].kind, RecordKind::HumanTurn));
        assert_eq!(records[0].timestamp_ms, 1_767_225_600_000);
        let prompts = extract_prompt_pointers(&jsonl);
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].0, 0);
    }

    #[test]
    fn prompt_behavior_is_the_same_for_string_and_text_block_content() {
        let jsonl = [
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"How does tool_result work?"}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"text","text":"How does tool_result work?"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"text","text":"How does"},{"type":"image","text":"instead"},{"type":"text","text":"tool_result work?"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03.000Z","message":{"content":[{"type":"text","text":"yes"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:04.000Z","message":{"content":[{"type":"text","text":"no, try again"}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:05.000Z","message":{"content":[{"type":"text","text":"Build the project."}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:06.000Z","message":{"content":[{"type":"text","text":"Is this a tool result?"},{"type":"tool_result","content":"done"}]}}"#,
        ]
        .join("\n");

        let prompts = extract_prompt_pointers(&jsonl);
        let labels: Vec<_> = prompts
            .iter()
            .map(|(line, _, behavior)| (*line, *behavior))
            .collect();
        assert_eq!(
            labels,
            vec![
                (0, PromptBehavior::Question),
                (1, PromptBehavior::Question),
                (2, PromptBehavior::Question),
                (3, PromptBehavior::Steer),
                (4, PromptBehavior::Correct),
                (5, PromptBehavior::Instruct),
            ]
        );
    }

    #[test]
    fn does_not_treat_a_quoted_command_name_in_prose_as_an_invocation() {
        // A real prompt that merely *discusses* the tag must not be mis-detected.
        let jsonl = r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"explain how <command-name>/git-commit</command-name> works"}}"#;

        let spans = extract_spans(
            &parse_session(jsonl),
            crate::core::span::DEFAULT_IDLE_GAP_MS,
        );
        assert!(spans.is_empty());
    }

    #[test]
    fn ignores_unparseable_lines_and_tool_results() {
        let jsonl = concat!(
            "not json\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
        );
        assert!(parse_session(jsonl).is_empty());
    }

    #[test]
    fn session_cwd_is_the_first_recorded_cwd() {
        // A session may change directory mid-way (records then carry a child
        // cwd); the project root is the cwd the session *started* in — the same
        // directory the transcript's slug encodes.
        let jsonl = concat!(
            r#"{"type":"user","cwd":"/tmp/example/project","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"hi"}}"#,
            "\n",
            r#"{"type":"user","cwd":"/tmp/example/project/subdir","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":"more"}}"#,
        );
        assert_eq!(session_cwd(jsonl).as_deref(), Some("/tmp/example/project"));
    }

    #[test]
    fn session_cwd_is_none_when_no_record_carries_one() {
        let jsonl = concat!(
            "not json\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"hi"}}"#,
        );
        assert_eq!(session_cwd(jsonl), None);
    }

    #[test]
    fn tool_errors_keep_a_readable_excerpt_with_the_failing_path() {
        // A string-content failure: the excerpt must carry the actual path so a
        // report can show which path was missed, not just the category.
        let jsonl = r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","is_error":true,"content":"File does not exist: /tmp/example/foo.rs"}]}}"#;
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::PathNotFound);
        assert!(errors[0].excerpt.contains("/tmp/example/foo.rs"));
    }

    #[test]
    fn tool_errors_are_attributed_to_the_tool_and_target_that_produced_them() {
        // The assistant's tool_use names the tool and its input target; the
        // failing tool_result links back via tool_use_id. The error text omits
        // the path, so the target must come from the tool_use input.
        let jsonl = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Edit","input":{"file_path":"/tmp/example/foo.rs"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":"File has not been read yet."}]}}"#,
        );
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::EditPrecondition);
        assert_eq!(errors[0].tool, "Edit");
        assert_eq!(errors[0].target, "/tmp/example/foo.rs");
    }

    #[test]
    fn bash_tool_error_target_is_the_command() {
        let jsonl = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_2","name":"Bash","input":{"command":"fd --type f"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2","is_error":true,"content":"command not found: fd"}]}}"#,
        );
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].tool, "Bash");
        assert_eq!(errors[0].target, "fd --type f");
    }

    #[test]
    fn an_error_with_no_matching_tool_use_is_attributed_to_unknown() {
        let jsonl = r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_x","is_error":true,"content":"boom"}]}}"#;
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].tool, "unknown");
    }

    #[test]
    fn a_marked_denial_is_classified_by_its_kind_not_its_wording() {
        // The text is hook-authored, so it can be in any language and match no
        // keyword; the entry-level denial marker classifies it regardless.
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","toolDenialKind":"permission-rule","#,
            r#""message":{"content":[{"type":"tool_result","is_error":true,"content":"この操作は許可されていません"}]}}"#,
        );
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::BlockedByHook);
    }

    #[test]
    fn a_marker_is_not_spread_across_several_failures_in_one_entry() {
        // The marker names no block, so with more than one failure it cannot say
        // which one it denied — the text decides for all of them.
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","toolDenialKind":"permission-rule","message":{"content":["#,
            r#"{"type":"tool_result","is_error":true,"content":"この操作は許可されていません"},"#,
            r#"{"type":"tool_result","is_error":true,"content":"File does not exist: /tmp/example/foo.rs"}]}}"#,
        );
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].category, ErrorCategory::Other);
        assert_eq!(errors[1].category, ErrorCategory::PathNotFound);
    }

    #[test]
    fn a_user_rejection_is_cancelled_not_a_blocked_call() {
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","toolDenialKind":"user-rejected","#,
            r#""message":{"content":[{"type":"tool_result","is_error":true,"content":"やめておいて"}]}}"#,
        );
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::Cancelled);
    }

    #[test]
    fn an_unknown_denial_kind_falls_back_to_the_error_text() {
        // Upstream may add kinds; an unrecognised one must not swallow what the
        // text already tells us.
        let jsonl = concat!(
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","toolDenialKind":"some-future-kind","#,
            r#""message":{"content":[{"type":"tool_result","is_error":true,"content":"File does not exist: /tmp/example/foo.rs"}]}}"#,
        );
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::PathNotFound);
    }

    #[test]
    fn permission_denials_are_counted_by_marker_and_by_text() {
        let jsonl = concat!(
            // Marked, and in a language no keyword list reaches.
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","toolDenialKind":"permission-rule","message":{"content":[{"type":"tool_result","is_error":true,"content":"この操作は許可されていません"}]}}"#,
            "\n",
            // Marked and phrased in English — counted once, not twice.
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.000Z","toolDenialKind":"permission-rule","message":{"content":[{"type":"tool_result","is_error":true,"content":"Permission for this action was denied"}]}}"#,
            "\n",
            // A user saying no is not a rule the user could relax.
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.000Z","toolDenialKind":"user-rejected","message":{"content":[{"type":"tool_result","is_error":true,"content":"やめておいて"}]}}"#,
            "\n",
            // Unmarked (older transcript): the text heuristic still finds it.
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03.000Z","message":{"content":[{"type":"tool_result","content":"Permission for this action was denied by the user"}]}}"#,
            "\n",
            // A kind from a future release: the text still gets its say.
            r#"{"type":"user","timestamp":"2026-01-01T00:00:04.000Z","toolDenialKind":"some-future-kind","message":{"content":[{"type":"tool_result","is_error":true,"content":"Permission for this action was denied"}]}}"#,
        );
        assert_eq!(count_permission_denials(jsonl), 4);
    }

    #[test]
    fn an_agent_spawn_carries_the_call_id_that_names_it() {
        let jsonl = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","promptId":"p1","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Agent","input":{"subagent_type":"Explore"}}]}}"#;
        let records = parse_session(jsonl);
        let RecordKind::AgentSpawn {
            agent,
            tool_use_id,
            prompt_id,
            ..
        } = &records[0].kind
        else {
            panic!("expected an agent spawn, got {:?}", records[0].kind);
        };
        assert_eq!(agent, "Explore");
        assert_eq!(tool_use_id.as_deref(), Some("toolu_1"));
        assert_eq!(prompt_id.as_deref(), Some("p1"));
    }

    fn spawn_models(jsonl: &str) -> (Option<String>, Option<String>) {
        let records = parse_session(jsonl);
        let Some(RecordKind::AgentSpawn {
            requested_model,
            caller_model,
            ..
        }) = records.into_iter().map(|record| record.kind).next()
        else {
            panic!("expected an agent spawn first");
        };
        (requested_model, caller_model)
    }

    #[test]
    fn an_agent_spawn_carries_the_model_its_call_requested_and_the_callers_model() {
        let jsonl = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"model":"claude-big-1","content":[{"type":"tool_use","id":"toolu_1","name":"Agent","input":{"subagent_type":"Explore","model":"sonnet"}}]}}"#;
        assert_eq!(
            spawn_models(jsonl),
            (Some("sonnet".into()), Some("claude-big-1".into()))
        );
    }

    #[test]
    fn an_agent_spawn_naming_no_model_requests_none() {
        let jsonl = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"model":"claude-big-1","content":[{"type":"tool_use","id":"toolu_1","name":"Agent","input":{"subagent_type":"Explore"}}]}}"#;
        assert_eq!(spawn_models(jsonl), (None, Some("claude-big-1".into())));
    }

    #[test]
    fn a_synthetic_caller_model_is_no_caller_model() {
        let jsonl = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"model":"<synthetic>","content":[{"type":"tool_use","id":"toolu_1","name":"Agent","input":{"subagent_type":"Explore"}}]}}"#;
        assert_eq!(spawn_models(jsonl), (None, None));
    }

    #[test]
    fn prompt_tokens_count_each_response_once() {
        // Two lines of one response repeat its usage; a second response adds its own.
        let jsonl = [
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"id":"msg_a","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":5,"output_tokens":1}}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"id":"msg_a","usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":5,"output_tokens":9}}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03.000Z","message":{"content":"next"}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:04.000Z","message":{"id":"msg_b","usage":{"input_tokens":1,"cache_read_input_tokens":200,"output_tokens":3}}}"#,
        ]
        .join("\n");
        assert_eq!(prompt_tokens(&jsonl), 105 + 201);
    }

    #[test]
    fn prompt_tokens_without_a_response_id_count_every_line() {
        let jsonl = [
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"usage":{"input_tokens":10}}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"usage":{"input_tokens":20}}}"#,
        ]
        .join("\n");
        assert_eq!(prompt_tokens(&jsonl), 30);
    }

    #[test]
    fn a_sidecar_names_the_agent_type_and_the_call_that_spawned_it() {
        let json = r#"{"agentType":"Explore","description":"look around","toolUseId":"toolu_1","spawnDepth":2,"model":"sonnet","parentAgentId":"a1","newField":"ignored"}"#;
        assert_eq!(
            parse_subagent_sidecar(json),
            Some(SubagentSidecar {
                agent_type: Some("Explore".into()),
                tool_use_id: Some("toolu_1".into()),
                parent_agent_id: Some("a1".into()),
                spawn_depth: Some(2),
                requested_model: Some("sonnet".into()),
            })
        );
    }

    #[test]
    fn a_sidecar_missing_every_known_field_still_parses() {
        // Forward compatibility: a renamed or dropped upstream field must not
        // fail the whole run, only leave that fact unknown.
        assert_eq!(
            parse_subagent_sidecar("{}"),
            Some(SubagentSidecar::default())
        );
        assert_eq!(parse_subagent_sidecar("not json"), None);
    }

    #[test]
    fn a_subagent_id_comes_from_its_file_name() {
        assert_eq!(subagent_id_from_file_name("agent-a1b2c3"), "a1b2c3");
    }

    #[test]
    fn subagent_files_are_laid_out_beside_the_main_transcript() {
        let transcript = Path::new("/tmp/example/projects/slug/session.jsonl");
        let dir = subagents_dir(transcript);
        assert_eq!(
            dir,
            Path::new("/tmp/example/projects/slug/session/subagents")
        );
        assert_eq!(
            subagent_sidecar_path(&dir.join("agent-a1b2c3.jsonl")),
            dir.join("agent-a1b2c3.meta.json")
        );
    }

    #[test]
    fn tool_error_excerpt_joins_text_blocks_and_collapses_whitespace() {
        // Array content (text blocks) with noisy whitespace — the excerpt is the
        // joined, single-spaced text.
        let jsonl = r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":[{"type":"tool_result","is_error":true,"content":[{"type":"text","text":"String to replace not found\n   in   /tmp/example/bar.rs"}]}]}}"#;
        let errors = extract_tool_errors(jsonl);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].category, ErrorCategory::EditPrecondition);
        assert_eq!(
            errors[0].excerpt,
            "String to replace not found in /tmp/example/bar.rs"
        );
    }

    /// A synthetic main-thread session exercising every hook trace shape.
    fn hook_session() -> String {
        [
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"run it"}}"#,
            r#"{"type":"attachment","timestamp":"2026-01-01T00:00:00.100Z","attachment":{"type":"hook_additional_context","hookName":"UserPromptSubmit","hookEvent":"UserPromptSubmit","toolUseID":"hook-1","content":["twelve chars"]}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"sed -i x"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.500Z","toolDenialKind":"permission-rule","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"PreToolUse:Bash hook error: [/tmp/example/guard.sh]: use perl instead"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02.000Z","message":{"content":[{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"/tmp/example/a"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:02.500Z","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:03.000Z","message":{"content":[{"type":"tool_use","id":"t3","name":"Bash","input":{"command":"perl -pi x"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:03.500Z","message":{"content":[{"type":"tool_result","tool_use_id":"t3","content":"done"}]}}"#,
            r#"{"type":"attachment","timestamp":"2026-01-01T00:00:03.600Z","attachment":{"type":"hook_non_blocking_error","hookName":"PostToolUse:Write","hookEvent":"PostToolUse","toolUseID":"t3","command":"command hook","exitCode":127,"durationMs":42,"stdout":"","stderr":"not found"}}"#,
            r#"{"type":"attachment","timestamp":"2026-01-01T00:00:03.700Z","attachment":{"type":"hook_additional_context","hookName":"tool.call","hookEvent":"PostToolUse","toolUseID":"t3","content":["internal"]}}"#,
            r#"{"type":"system","subtype":"stop_hook_summary","timestamp":"2026-01-01T00:00:04.000Z","hookCount":2,"hookInfos":[{"command":"/tmp/example/notify","durationMs":15},{"command":"callback"}],"preventedContinuation":false}"#,
        ]
        .join("\n")
    }

    #[test]
    fn a_block_is_read_from_the_hook_error_prefix() {
        let activity = extract_hook_activity(&hook_session());
        let block = activity
            .traces
            .iter()
            .find(|t| t.outcome == HookOutcome::Blocked)
            .unwrap();
        assert_eq!(block.event, "PreToolUse");
        assert_eq!(block.subject.as_deref(), Some("Bash"));
        assert_eq!(block.command.as_deref(), Some("/tmp/example/guard.sh"));
        assert_eq!(block.tool_use_id.as_deref(), Some("t1"));
    }

    #[test]
    fn a_non_blocking_error_keeps_its_exit_and_duration_but_not_a_placeholder_command() {
        let activity = extract_hook_activity(&hook_session());
        let error = activity
            .traces
            .iter()
            .find(|t| t.outcome == HookOutcome::Error)
            .unwrap();
        assert_eq!(error.subject.as_deref(), Some("Write"));
        assert_eq!(error.command, None);
        assert_eq!(error.exit_code, Some(127));
        assert_eq!(error.duration_ms, Some(42));
    }

    #[test]
    fn injected_context_is_weighed_and_internal_injections_are_skipped() {
        let activity = extract_hook_activity(&hook_session());
        let contexts: Vec<_> = activity
            .traces
            .iter()
            .filter(|t| t.outcome == HookOutcome::Context)
            .collect();
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0].event, "UserPromptSubmit");
        assert_eq!(contexts[0].subject, None);
        assert_eq!(contexts[0].context_tokens, 3); // "twelve chars" = 12 chars
    }

    #[test]
    fn a_stop_summary_yields_one_run_per_user_hook() {
        let activity = extract_hook_activity(&hook_session());
        let stops: Vec<_> = activity
            .traces
            .iter()
            .filter(|t| t.event == "Stop")
            .collect();
        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].command.as_deref(), Some("/tmp/example/notify"));
        assert_eq!(stops[0].outcome, HookOutcome::Ok);
        assert_eq!(stops[0].duration_ms, Some(15));
    }

    const EPOCH_T1: i64 = 1_767_225_601_000;
    const EPOCH_T2: i64 = 1_767_225_602_000;
    const EPOCH_T3: i64 = 1_767_225_603_000;

    #[test]
    fn the_steps_record_calls_their_failure_and_human_turns_in_order() {
        let activity = extract_hook_activity(&hook_session());
        assert_eq!(
            activity.steps,
            [
                Step::HumanTurn,
                Step::Call {
                    epoch_ms: EPOCH_T1,
                    id: "t1".into(),
                    tool: "Bash".into(),
                    result: CallResult::Denied
                },
                Step::Call {
                    epoch_ms: EPOCH_T2,
                    id: "t2".into(),
                    tool: "Read".into(),
                    result: CallResult::Succeeded
                },
                Step::Call {
                    epoch_ms: EPOCH_T3,
                    id: "t3".into(),
                    tool: "Bash".into(),
                    result: CallResult::Succeeded
                },
            ]
        );
    }

    #[test]
    fn a_call_without_a_result_yet_is_pending() {
        let jsonl = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"sleep 60"}}]}}"#;
        let activity = extract_hook_activity(jsonl);
        assert_eq!(
            activity.steps,
            [Step::Call {
                epoch_ms: EPOCH_T1,
                id: "t1".into(),
                tool: "Bash".into(),
                result: CallResult::Pending,
            }]
        );
    }

    #[test]
    fn a_prevented_stop_with_several_hooks_blames_none_of_them() {
        let jsonl = r#"{"type":"system","subtype":"stop_hook_summary","timestamp":"2026-01-01T00:00:04.000Z","hookInfos":[{"command":"/tmp/example/a"},{"command":"/tmp/example/b"}],"preventedContinuation":true}"#;
        let traces = extract_hook_activity(jsonl).traces;
        let blocked: Vec<_> = traces
            .iter()
            .filter(|t| t.outcome == HookOutcome::Blocked)
            .collect();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].command, None);
        assert_eq!(
            traces
                .iter()
                .filter(|t| t.outcome == HookOutcome::Ok)
                .count(),
            2
        );
    }

    #[test]
    fn a_prevented_stop_with_one_hook_is_that_hooks_block() {
        let jsonl = r#"{"type":"system","subtype":"stop_hook_summary","timestamp":"2026-01-01T00:00:04.000Z","hookInfos":[{"command":"/tmp/example/a"},{"command":"callback"}],"preventedContinuation":true}"#;
        let traces = extract_hook_activity(jsonl).traces;
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].outcome, HookOutcome::Blocked);
        assert_eq!(traces[0].command.as_deref(), Some("/tmp/example/a"));
    }

    #[test]
    fn an_unmarked_refusal_is_a_denial_not_a_failure() {
        let jsonl = [
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"rm x"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.500Z","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"Permission for this action was denied."}]}}"#,
        ]
        .join("\n");
        let steps = extract_hook_activity(&jsonl).steps;
        assert!(matches!(
            steps[0],
            Step::Call {
                result: CallResult::Denied,
                ..
            }
        ));
    }

    #[test]
    fn a_prompt_that_mentions_tool_result_is_still_a_human_turn() {
        let jsonl = r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"explain tool_result instead"}}"#;
        assert_eq!(extract_hook_activity(jsonl).steps, [Step::HumanTurn]);
    }
    #[test]
    fn a_denial_marker_is_not_spread_onto_a_successful_result_beside_it() {
        let jsonl = [
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:01.000Z","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"a"}},{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"/tmp/example/b"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01.500Z","toolDenialKind":"permission-rule","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"refused"},{"type":"tool_result","tool_use_id":"t2","content":"ok"}]}}"#,
        ]
        .join("\n");
        let results: Vec<CallResult> = extract_hook_activity(&jsonl)
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Call { result, .. } => Some(*result),
                Step::HumanTurn => None,
            })
            .collect();
        assert_eq!(results, [CallResult::Denied, CallResult::Succeeded]);
    }
    fn attachment(timestamp: &str, attachment: serde_json::Value) -> String {
        serde_json::json!({
            "type": "attachment",
            "timestamp": timestamp,
            "sessionId": "s-1",
            "attachment": attachment,
        })
        .to_string()
    }

    #[test]
    fn startup_instructions_yield_one_load_per_file() {
        let line = attachment(
            "2026-01-01T00:00:00.000Z",
            serde_json::json!({"type": "instructions", "files": [
                {"path": "/tmp/example/home/.claude/CLAUDE.md", "type": "User", "content": "x"},
                {"path": "/tmp/example/home/.claude/rules/style.md", "type": "User", "content": "x"},
            ]}),
        );
        let loads = extract_context_loads(&line);
        assert_eq!(
            loads,
            vec![
                ContextLoad {
                    epoch_ms: 1_767_225_600_000,
                    path: "/tmp/example/home/.claude/CLAUDE.md".to_string(),
                    class: FileClass::ClaudeMd,
                    trigger: LoadTrigger::Startup,
                    version: None,
                },
                ContextLoad {
                    epoch_ms: 1_767_225_600_000,
                    path: "/tmp/example/home/.claude/rules/style.md".to_string(),
                    class: FileClass::Rule,
                    trigger: LoadTrigger::Startup,
                    version: None,
                },
            ]
        );
    }

    #[test]
    fn auto_memory_in_startup_instructions_is_memory() {
        let line = attachment(
            "2026-01-01T00:00:00.000Z",
            serde_json::json!({"type": "instructions", "files": [
                {"path": "/tmp/example/memory/MEMORY.md", "type": "AutoMem"},
            ]}),
        );
        assert_eq!(extract_context_loads(&line)[0].class, FileClass::Memory);
    }

    #[test]
    fn a_nested_memory_rule_is_an_on_demand_rule_load() {
        let line = attachment(
            "2026-01-01T00:00:01.000Z",
            serde_json::json!({"type": "nested_memory", "path": "/tmp/example/repo/.claude/rules/rust.md",
                "content": {"type": "Project", "isRule": true, "globs": ["**/*.rs"], "content": "x"}}),
        );
        assert_eq!(
            extract_context_loads(&line),
            vec![ContextLoad {
                epoch_ms: 1_767_225_601_000,
                path: "/tmp/example/repo/.claude/rules/rust.md".to_string(),
                class: FileClass::Rule,
                trigger: LoadTrigger::OnDemand,
                version: None,
            }]
        );
    }

    #[test]
    fn a_nested_memory_rule_without_is_rule_is_recognised_by_its_globs() {
        let line = attachment(
            "2026-01-01T00:00:01.000Z",
            serde_json::json!({"type": "nested_memory", "path": "/tmp/example/rules/ts.md",
                "content": {"type": "User", "globs": ["**/*.ts"]}}),
        );
        assert_eq!(extract_context_loads(&line)[0].class, FileClass::Rule);
    }

    #[test]
    fn a_nested_claude_md_is_an_on_demand_claude_md_load() {
        let line = attachment(
            "2026-01-01T00:00:01.000Z",
            serde_json::json!({"type": "nested_memory", "path": "/tmp/example/repo/sub/CLAUDE.md",
                "content": {"type": "Project"}}),
        );
        let loads = extract_context_loads(&line);
        assert_eq!(loads[0].class, FileClass::ClaudeMd);
        assert_eq!(loads[0].trigger, LoadTrigger::OnDemand);
    }

    #[test]
    fn a_nested_memory_falls_back_to_its_content_path() {
        let line = attachment(
            "2026-01-01T00:00:01.000Z",
            serde_json::json!({"type": "nested_memory",
                "content": {"path": "/tmp/example/rules/go.md", "globs": ["**/*.go"]}}),
        );
        assert_eq!(
            extract_context_loads(&line)[0].path,
            "/tmp/example/rules/go.md"
        );
    }

    #[test]
    fn other_attachments_and_records_yield_no_loads() {
        let text = [
            attachment(
                "2026-01-01T00:00:00.000Z",
                serde_json::json!({"type": "skill_listing", "content": "x"}),
            ),
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"content":"nested_memory instructions"}}"#.to_string(),
            attachment(
                "2026-01-01T00:00:00.000Z",
                serde_json::json!({"type": "nested_memory", "content": {}}),
            ),
        ]
        .join("\n");
        assert!(extract_context_loads(&text).is_empty());
    }

    #[test]
    fn a_load_carries_the_version_that_wrote_it() {
        let line = serde_json::json!({"type": "attachment", "version": "2.1.302",
            "timestamp": "2026-01-01T00:00:01.000Z",
            "attachment": {"type": "nested_memory", "path": "/tmp/example/rules/go.md"}})
        .to_string();
        assert_eq!(
            extract_context_loads(&line)[0].version.as_deref(),
            Some("2.1.302")
        );
    }

    #[test]
    fn a_load_without_a_timestamp_is_skipped() {
        let line = serde_json::json!({"type": "attachment", "attachment": {
            "type": "nested_memory", "path": "/tmp/example/rules/go.md"}})
        .to_string();
        assert!(extract_context_loads(&line).is_empty());
    }

    #[test]
    fn counts_every_tool_call_once_whatever_the_tool() {
        // One response split across two records, each holding its own block,
        // plus a user record whose tool_result must not count as a call.
        let jsonl = [
            r#"{"type":"assistant","message":{"id":"msg_a","content":[{"type":"tool_use","id":"t1","name":"Read","input":{}}]}}"#,
            r#"{"type":"assistant","message":{"id":"msg_a","content":[{"type":"text","text":"x"},{"type":"tool_use","id":"t2","name":"mcp__x__y","input":{}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            r#"not json"#,
        ]
        .join("\n");
        assert_eq!(count_tool_calls(&jsonl), 2);
    }
}
