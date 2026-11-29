//! Background `analyze` job management for `saniwalens web` (Slice 3 Task 1).
//!
//! Transport-independent job registry over plain value types: no `tiny_http`
//! here, so the whole contract (per-harness in-flight exclusion, bounded job
//! history, SSE fan-out with replay) is unit-testable without sockets. The
//! thin HTTP adapter in `server.rs` owns the threads, the chunked framing,
//! and the shutdown watch.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::Result;

use crate::adapter::harness::{AnalyzeStats, Harness};

/// How a background `analyze` run is executed: the harness, the optional
/// projects/input dir snapshot, and the store path. Defaults to the same seam
/// the CLI uses (`crate::cli::run_analyze`: guard, then `Harness::analyze`),
/// so the Web worker and the terminal analyze the same thing. Tests inject a
/// stub to stay hermetic (no real transcripts, no process-env input roots).
pub type AnalyzeHook =
    Arc<dyn Fn(&Harness, Option<PathBuf>, &Path) -> Result<AnalyzeStats> + Send + Sync>;

/// The production [`AnalyzeHook`]: the CLI's guard-then-analyze seam.
pub fn default_analyze_hook() -> AnalyzeHook {
    let run: fn(&Harness, Option<PathBuf>, &Path) -> Result<AnalyzeStats> = crate::cli::run_analyze;
    Arc::new(run)
}

/// Generate a fresh 128-bit hex job id via the OS CSPRNG.
pub fn new_job_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes[..16].copy_from_slice(&nanos.to_le_bytes());
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &byte in &bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Retained completed-job history cap: older jobs are evicted first so a
/// long-lived server cannot grow memory without bound.
pub const MAX_RETAINED_JOBS: usize = 32;

/// Per-job event replay cap: an SSE subscriber replays at most this many past
/// events before going live.
pub const MAX_JOB_EVENTS: usize = 32;

/// Upper bound on concurrent SSE streams: SSE runs on dedicated threads, never
/// on the normal request workers, and the bound keeps slow consumers from
/// piling up.
pub const MAX_SSE_CONNECTIONS: usize = 4;

/// One lifecycle event of a background `analyze` job, serialized to the SSE
/// stream as `event: <status>` plus the JSON payload as `data:`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobEvent {
    Started {
        job_id: String,
        harness: String,
    },
    Done {
        job_id: String,
        harness: String,
        stats: AnalyzeStats,
    },
    Error {
        job_id: String,
        harness: String,
        code: &'static str,
        message: String,
    },
    /// One advisor progress line of a running plan job (the same short text
    /// the terminal shows). Never terminal: a burst of tool calls must not
    /// end the stream, and the replay cap keeps only the recent tail.
    Progress {
        job_id: String,
        harness: String,
        text: String,
    },
}

impl JobEvent {
    /// A job just left the queue and its worker thread started.
    pub fn started(job_id: &str, harness: Harness) -> Self {
        Self::Started {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
        }
    }

    /// The worker finished `Harness::analyze` with incremental statistics.
    pub fn done(job_id: &str, harness: Harness, stats: AnalyzeStats) -> Self {
        Self::Done {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
            stats,
        }
    }

    /// The worker failed: details go to server stderr, the stream carries a
    /// safe code only (store paths and SQLite diagnostics never reach the
    /// browser).
    pub fn error(job_id: &str, harness: Harness) -> Self {
        Self::Error {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
            code: "analyze_failed",
            message: "analyze failed; see the server stderr log for details".to_string(),
        }
    }

    /// One advisor progress line for a running plan job's SSE tail.
    pub fn progress(job_id: &str, harness: Harness, text: &str) -> Self {
        Self::Progress {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
            text: text.to_string(),
        }
    }

    /// Whether this event ends the stream: the reader returns EOF after it.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::Error { .. })
    }

    fn event_name(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::Done { .. } => "done",
            Self::Error { .. } => "error",
            Self::Progress { .. } => "progress",
        }
    }

    /// Render one event as a single SSE frame (`event:` + `data:` + blank).
    /// The streaming adapter flushes each frame on its own, so the browser
    /// sees progress before the terminal event.
    pub fn sse_text(&self) -> String {
        let data = serde_json::to_value(self)
            .unwrap_or_else(|_| serde_json::json!({"status":"error","code":"encode_failed"}));
        format!("event: {}\ndata: {data}\n\n", self.event_name())
    }
}

/// Whether `path` is a job-event stream route, returning the job id:
/// exactly `/api/jobs/<id>/events` with a short, slash-free id.
pub fn job_events_path_suffix(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api/jobs/")?;
    let (id, tail) = rest.split_once('/')?;
    if tail != "events" || id.is_empty() || id.len() > 128 {
        return None;
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(id)
}

struct JobRecord {
    state: Mutex<JobState>,
}

struct JobState {
    events: Vec<JobEvent>,
    done: bool,
    subscribers: Vec<mpsc::Sender<JobEvent>>,
}

struct Inner {
    in_flight: HashSet<Harness>,
    order: VecDeque<String>,
    map: HashMap<String, Arc<JobRecord>>,
    sse_used: usize,
}

/// The shared background-job registry held by [`crate::web::WebState`].
///
/// `Send + Sync`: every field hides behind one `Mutex`, and the registry
/// never holds an open `Store` (`rusqlite::Connection` is `!Sync`) — workers
/// open short-lived connections per run and close on return.
pub struct JobManager {
    inner: Mutex<Inner>,
}

impl JobManager {
    /// An empty registry: no in-flight harnesses, no retained jobs.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                in_flight: HashSet::new(),
                order: VecDeque::new(),
                map: HashMap::new(),
                sse_used: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Atomically claim the per-harness in-flight guard and register the job.
    /// Returns `false` when that harness already has a running job: the caller
    /// answers `409 Conflict` (`already_running`) without spawning anything.
    pub fn try_start(&self, job_id: &str, harness: Harness) -> bool {
        let mut guard = self.lock();
        if guard.in_flight.contains(&harness) {
            return false;
        }
        guard.in_flight.insert(harness);
        guard.order.push_back(job_id.to_string());
        guard.map.insert(
            job_id.to_string(),
            Arc::new(JobRecord {
                state: Mutex::new(JobState {
                    events: Vec::new(),
                    done: false,
                    subscribers: Vec::new(),
                }),
            }),
        );
        while guard.order.len() > MAX_RETAINED_JOBS {
            if let Some(oldest) = guard.order.pop_front() {
                guard.map.remove(&oldest);
            }
        }
        true
    }

    /// Drop a claimed job without recording a terminal event: the spawn path
    /// that fails after claiming (a thread that could not start).
    pub fn cancel(&self, job_id: &str, harness: Harness) {
        let mut guard = self.lock();
        guard.in_flight.remove(&harness);
        guard.map.remove(job_id);
        guard.order.retain(|id| id != job_id);
    }

    fn record(&self, job_id: &str) -> Option<Arc<JobRecord>> {
        self.lock().map.get(job_id).cloned()
    }

    /// Append an event to the job's replay history (capped) and fan out to
    /// live SSE subscribers, pruning receivers whose stream already went away.
    pub fn push_event(&self, job_id: &str, event: JobEvent) {
        let Some(record) = self.record(job_id) else {
            return;
        };
        let mut state = record.state.lock().unwrap_or_else(|p| p.into_inner());
        state.events.push(event.clone());
        if state.events.len() > MAX_JOB_EVENTS {
            let overflow = state.events.len() - MAX_JOB_EVENTS;
            state.events.drain(..overflow);
        }
        state
            .subscribers
            .retain(|tx| tx.send(event.clone()).is_ok());
    }

    /// Record the terminal event, wake every live subscriber, and release the
    /// per-harness in-flight guard so the next run may start.
    pub fn finish(&self, job_id: &str, harness: Harness, event: JobEvent) {
        debug_assert!(event.is_terminal());
        let Some(record) = self.record(job_id) else {
            self.lock().in_flight.remove(&harness);
            return;
        };
        {
            let mut state = record.state.lock().unwrap_or_else(|p| p.into_inner());
            state.events.push(event.clone());
            if state.events.len() > MAX_JOB_EVENTS {
                let overflow = state.events.len() - MAX_JOB_EVENTS;
                state.events.drain(..overflow);
            }
            state.done = true;
            state
                .subscribers
                .retain(|tx| tx.send(event.clone()).is_ok());
        }
        self.lock().in_flight.remove(&harness);
    }

    /// Whether `harness` currently has a running job.
    pub fn is_in_flight(&self, harness: Harness) -> bool {
        self.lock().in_flight.contains(&harness)
    }

    /// Whether the job's terminal event was recorded (`None`: unknown id).
    pub fn is_done(&self, job_id: &str) -> Option<bool> {
        let record = self.record(job_id)?;
        Some(record.state.lock().unwrap_or_else(|p| p.into_inner()).done)
    }

    /// Number of retained jobs (bounded by [`MAX_RETAINED_JOBS`]).
    pub fn len(&self) -> usize {
        self.lock().map.len()
    }

    /// Whether the registry holds no jobs.
    pub fn is_empty(&self) -> bool {
        self.lock().map.is_empty()
    }

    /// Subscribe an SSE stream: replays the stored history, then receives
    /// live events. `None` for an unknown (or evicted) job id.
    pub fn subscribe(&self, job_id: &str) -> Option<(Vec<JobEvent>, mpsc::Receiver<JobEvent>)> {
        let record = self.record(job_id)?;
        let mut state = record.state.lock().unwrap_or_else(|p| p.into_inner());
        let (tx, rx) = mpsc::channel();
        let history = state.events.clone();
        state.subscribers.push(tx);
        Some((history, rx))
    }

    /// Claim one of the [`MAX_SSE_CONNECTIONS`] stream slots. The permit
    /// releases its slot on drop, so a finished or abandoned stream always
    /// frees capacity.
    pub fn try_acquire_sse(self: &Arc<Self>) -> Option<SsePermit> {
        let mut guard = self.lock();
        if guard.sse_used >= MAX_SSE_CONNECTIONS {
            return None;
        }
        guard.sse_used += 1;
        Some(SsePermit {
            manager: Arc::clone(self),
        })
    }

    fn release_sse(&self) {
        let mut guard = self.lock();
        guard.sse_used = guard.sse_used.saturating_sub(1);
    }

    /// How many SSE stream slots are currently held. Test observability for
    /// the bounded stream pool: a stalled reader must eventually release its
    /// slot, which is only visible from the outside through this count.
    pub fn sse_in_use(&self) -> usize {
        self.lock().sse_used
    }
}

impl Default for JobManager {
    fn default() -> Self {
        Self::new()
    }
}

/// One held SSE stream slot; dropping it frees capacity for the next stream.
pub struct SsePermit {
    manager: Arc<JobManager>,
}

impl Drop for SsePermit {
    fn drop(&mut self) {
        self.manager.release_sse();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> Arc<JobManager> {
        Arc::new(JobManager::new())
    }

    #[test]
    fn job_ids_are_32_hex_chars_and_unique() {
        let a = new_job_id();
        let b = new_job_id();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn same_harness_cannot_start_twice_while_other_harnesses_can() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Claude));
        assert!(!jobs.try_start("job-2", Harness::Claude));
        assert!(jobs.is_in_flight(Harness::Claude));

        assert!(jobs.try_start("job-3", Harness::Opencode));
        assert!(jobs.is_in_flight(Harness::Opencode));

        jobs.finish(
            "job-1",
            Harness::Claude,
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
        );
        assert!(!jobs.is_in_flight(Harness::Claude));
        assert!(jobs.try_start("job-4", Harness::Claude));
    }

    #[test]
    fn retained_job_history_evicts_oldest_beyond_32() {
        let jobs = manager();
        for i in 0..(MAX_RETAINED_JOBS + 1) {
            let id = format!("job-{i:02}");
            let harness = Harness::ALL[i % Harness::ALL.len()];
            assert!(jobs.try_start(&id, harness));
            jobs.finish(
                &id,
                harness,
                JobEvent::done(
                    &id,
                    harness,
                    AnalyzeStats {
                        sessions: 0,
                        skipped: 0,
                        spans_total: 0,
                        surface_count: 0,
                        denials: 0,
                    },
                ),
            );
        }
        assert_eq!(jobs.len(), MAX_RETAINED_JOBS);
        assert!(jobs.subscribe("job-00").is_none());
        assert!(
            jobs.subscribe(&format!("job-{:02}", MAX_RETAINED_JOBS))
                .is_some()
        );
    }

    #[test]
    fn subscriber_replays_history_then_receives_live_events() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Claude));
        jobs.push_event("job-1", JobEvent::started("job-1", Harness::Claude));

        let (history, rx) = jobs.subscribe("job-1").expect("known job");
        assert_eq!(history.len(), 1);
        assert!(matches!(history[0], JobEvent::Started { .. }));

        jobs.finish(
            "job-1",
            Harness::Claude,
            JobEvent::done(
                "job-1",
                Harness::Claude,
                AnalyzeStats {
                    sessions: 2,
                    skipped: 1,
                    spans_total: 3,
                    surface_count: 4,
                    denials: 0,
                },
            ),
        );
        let live = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert!(matches!(live, JobEvent::Done { .. }));
        assert_eq!(jobs.is_done("job-1"), Some(true));
    }

    #[test]
    fn progress_lines_stream_as_non_terminal_frames_and_keep_a_capped_tail() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Opencode));
        jobs.push_event("job-1", JobEvent::started("job-1", Harness::Opencode));
        for i in 0..(MAX_JOB_EVENTS + 5) {
            jobs.push_event(
                "job-1",
                JobEvent::progress("job-1", Harness::Opencode, &format!("→ tool-{i}")),
            );
        }
        let frame = JobEvent::progress("job-1", Harness::Opencode, "→ read").sse_text();
        assert!(
            frame.starts_with("event: progress\ndata: "),
            "unexpected frame: {frame}"
        );
        let body: serde_json::Value = serde_json::from_str(
            frame
                .strip_prefix("event: progress\ndata: ")
                .unwrap()
                .trim_end(),
        )
        .expect("progress frame carries JSON");
        assert_eq!(body["text"], "→ read");
        assert!(!JobEvent::progress("job-1", Harness::Opencode, "→ read").is_terminal());

        let (history, _) = jobs.subscribe("job-1").expect("known job");
        assert_eq!(history.len(), MAX_JOB_EVENTS);
        assert!(
            history
                .iter()
                .all(|e| matches!(e, JobEvent::Progress { .. })),
            "the capped tail keeps the newest progress lines"
        );
    }

    #[test]
    fn unknown_job_subscribes_to_nothing() {
        let jobs = manager();
        assert!(jobs.subscribe("no-such-job").is_none());
        assert_eq!(jobs.is_done("no-such-job"), None);
        jobs.push_event(
            "no-such-job",
            JobEvent::started("no-such-job", Harness::Claude),
        );
        jobs.finish(
            "no-such-job",
            Harness::Claude,
            JobEvent::error("no-such-job", Harness::Claude),
        );
    }

    #[test]
    fn sse_slots_cap_at_four_and_release_on_drop() {
        let jobs = manager();
        let mut permits = Vec::new();
        for _ in 0..MAX_SSE_CONNECTIONS {
            permits.push(jobs.try_acquire_sse().expect("slot"));
        }
        assert!(jobs.try_acquire_sse().is_none());
        permits.pop();
        assert!(jobs.try_acquire_sse().is_some());
    }

    #[test]
    fn events_render_as_single_sse_frames_with_names() {
        let started = JobEvent::started("abc", Harness::Claude);
        let text = started.sse_text();
        assert!(text.starts_with("event: started\ndata: "));
        assert!(text.ends_with("\n\n"));
        assert_eq!(text.matches('\n').count(), 3);
        let done = JobEvent::done(
            "abc",
            Harness::Claude,
            AnalyzeStats {
                sessions: 1,
                skipped: 0,
                spans_total: 0,
                surface_count: 0,
                denials: 0,
            },
        );
        assert!(done.is_terminal());
        assert!(!started.is_terminal());
        assert!(done.sse_text().starts_with("event: done\ndata: "));
    }

    #[test]
    fn job_events_routes_match_only_slash_free_ids() {
        assert_eq!(
            job_events_path_suffix("/api/jobs/abc123/events"),
            Some("abc123")
        );
        assert_eq!(
            job_events_path_suffix("/api/jobs/a-b_c/events"),
            Some("a-b_c")
        );
        assert_eq!(job_events_path_suffix("/api/jobs/abc123"), None);
        assert_eq!(job_events_path_suffix("/api/jobs//events"), None);
        assert_eq!(job_events_path_suffix("/api/jobs/a/b/events"), None);
        assert_eq!(job_events_path_suffix("/api/jobs/abc/events?x=1"), None);
        assert_eq!(job_events_path_suffix("/api/meta"), None);
    }
}
