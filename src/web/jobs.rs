//! Background `analyze` job management for `saniwalens web` (Slice 3 Task 1).
//!
//! Transport-independent job registry over plain value types: no `tiny_http`
//! here, so the whole contract (per-harness in-flight exclusion, bounded job
//! history, SSE fan-out with replay) is unit-testable without sockets. The
//! thin HTTP adapter in `server.rs` owns the threads, the chunked framing,
//! and the shutdown watch.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::Result;

use crate::adapter::harness::{AnalyzeStats, Harness};
use crate::core::progress::{DigestFrame, ProgressSink, Stage};
use crate::web::failure::{Failure, FailureCategory};

/// How a background `analyze` run is executed: the harness, the optional
/// projects/input dir snapshot, the store path, and the sink the run reports
/// its stages through. Defaults to the same seam the CLI uses
/// (`crate::cli::run_analyze_with_progress`: guard, then the harness
/// analyze), so the Web worker and the terminal analyze the same thing.
/// Tests inject a stub to stay hermetic (no real transcripts, no process-env
/// input roots).
pub type AnalyzeHook = Arc<
    dyn Fn(&Harness, Option<PathBuf>, &Path, &dyn ProgressSink) -> Result<AnalyzeStats>
        + Send
        + Sync,
>;

/// The production [`AnalyzeHook`]: the CLI's guard-then-analyze seam.
pub fn default_analyze_hook() -> AnalyzeHook {
    let run: fn(&Harness, Option<PathBuf>, &Path, &dyn ProgressSink) -> Result<AnalyzeStats> =
        crate::cli::run_analyze_with_progress;
    Arc::new(run)
}

/// Which pipeline a job runs. Terminal events carry it so a consumer can
/// never render a plan completion as analyze statistics: a plan `done` is
/// not an analyze result, its zeroed stats are only a shape compatibility
/// filler (`docs/specs/web.md`, job terminal guarantee).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Analyze,
    Plan,
}

/// Generate a fresh 128-bit hex job id via the OS CSPRNG. If the CSPRNG
/// fails, degrade to clock nanos folded with a process-local counter, so two
/// degraded ids generated in the same nanosecond (or with a broken clock)
/// still differ and one job's record can never overwrite another's.
pub fn new_job_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes = degraded_id_bytes(nanos, next_degraded_counter());
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &byte in &bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Process-local counter that keeps degraded ids unique even when both the
/// CSPRNG and the clock are unusable.
static DEGRADED_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_degraded_counter() -> u64 {
    use std::sync::atomic::Ordering;
    DEGRADED_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Pure core of the degraded id path: fold the wall clock and the
/// process-local counter into the 16 id bytes.
fn degraded_id_bytes(nanos: u128, counter: u64) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[..16].copy_from_slice(&nanos.to_le_bytes());
    for (slot, byte) in bytes[8..16].iter_mut().zip(counter.to_le_bytes()) {
        *slot ^= byte;
    }
    bytes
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
        kind: JobKind,
        stats: AnalyzeStats,
    },
    Error {
        job_id: String,
        harness: String,
        kind: JobKind,
        code: &'static str,
        message: String,
        /// The failed plan run's per-kind event counts — counts only, so they
        /// cannot carry a path or a body. `None` for every other failure and
        /// omitted from the frame, keeping the analyze error shape unchanged.
        #[serde(skip_serializing_if = "Option::is_none")]
        stats: Option<crate::web::optimize::PlanRunStats>,
        /// Category, next step, and the cause, redacted before the event is
        /// recorded (`crate::web::failure`).
        failure: Failure,
    },
    /// One digest frame of a running job (`core::progress::Digest`): the
    /// stage, its counts, the time spent in it, and whether the frame is a
    /// heartbeat. Never terminal. `details` are the advisor's tool markers
    /// batched since the previous frame (the same short text the terminal
    /// shows); `text` joins them, or is a plain English summary when there
    /// are none. The browser renders its own copy from the structured fields.
    Progress {
        job_id: String,
        harness: String,
        stage: Stage,
        #[serde(skip_serializing_if = "Option::is_none")]
        done: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        total: Option<usize>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        details: Vec<String>,
        elapsed_ms: u64,
        heartbeat: bool,
        folded: usize,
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
            kind: JobKind::Analyze,
            stats,
        }
    }

    /// The plan pipeline's terminal event: a plan `done` is not an analyze
    /// result, so its stats stay zeroed and [`JobKind::Plan`] tells the
    /// consumer to never render them as analyze statistics.
    pub fn plan_done(job_id: &str, harness: Harness) -> Self {
        Self::Done {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
            kind: JobKind::Plan,
            stats: AnalyzeStats {
                sessions: 0,
                skipped: 0,
                spans_total: 0,
                surface_count: 0,
                denials: 0,
            },
        }
    }

    /// The worker failed: the full chain goes to server stderr, the stream
    /// carries the classified, already-redacted `failure`.
    pub fn error(job_id: &str, harness: Harness, failure: Failure) -> Self {
        Self::Error {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
            kind: JobKind::Analyze,
            code: "analyze_failed",
            message: "analyze failed".to_string(),
            stats: None,
            failure,
        }
    }

    /// The plan pipeline failed: same safe-shape rule as [`JobEvent::error`],
    /// labeled [`JobKind::Plan`]. `stats` rides only when the failure kind
    /// carries it (today: `empty_plan`); counts cannot name a path.
    pub fn plan_error(
        job_id: &str,
        harness: Harness,
        code: &'static str,
        message: String,
        stats: Option<crate::web::optimize::PlanRunStats>,
    ) -> Self {
        // The cause is the typed safe message, never the raw error: advisor
        // output can carry prompt bodies that no path rule recognizes.
        let failure = Failure::new(
            crate::web::failure::classify_plan_code(code),
            &message,
            None,
            crate::session_env::home_dir(),
        );
        Self::Error {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
            kind: JobKind::Plan,
            code,
            message,
            stats,
            failure,
        }
    }

    /// One digest frame of a running job.
    pub fn progress(job_id: &str, harness: Harness, frame: &DigestFrame) -> Self {
        let update = &frame.update;
        Self::Progress {
            job_id: job_id.to_string(),
            harness: harness.label().to_string(),
            stage: update.stage,
            done: update.done,
            total: update.total,
            details: frame.details.clone(),
            elapsed_ms: u64::try_from(frame.stage_elapsed.as_millis()).unwrap_or(u64::MAX),
            heartbeat: frame.heartbeat,
            folded: frame.folded,
            text: if frame.details.is_empty() {
                frame.plain_text()
            } else {
                frame.details.join(" ")
            },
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

impl JobRecord {
    /// Whether the terminal event was already recorded.
    fn is_done(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .done
    }
}

struct JobState {
    events: Vec<JobEvent>,
    done: bool,
    subscribers: Vec<mpsc::Sender<JobEvent>>,
    /// Whether the last stored event is a same-stage follow-up progress
    /// frame that the next one of that stage may overwrite.
    tail_replaceable: bool,
}

impl JobState {
    /// Store `event` for replay. Heartbeats are live-only, and a stage keeps
    /// at most its entry frame plus its latest count-only update, so a run
    /// without tool markers (every analyze) keeps `started` and replays no
    /// flood of beats. A frame carrying tool markers is always appended: the
    /// markers are the plan tail a reconnecting reader rebuilds. Those frames
    /// count against [`MAX_JOB_EVENTS`] like any other, so a plan run with
    /// more of them than the cap drops its oldest events, `started` included.
    fn remember(&mut self, event: &JobEvent) {
        if let JobEvent::Progress {
            stage,
            heartbeat,
            details,
            ..
        } = event
        {
            if *heartbeat {
                return;
            }
            if !details.is_empty() {
                self.tail_replaceable = false;
                self.push_capped(event);
                return;
            }
            let same_stage = matches!(
                self.events.last(),
                Some(JobEvent::Progress { stage: last, .. }) if last == stage
            );
            if same_stage && self.tail_replaceable {
                if let Some(last) = self.events.last_mut() {
                    *last = event.clone();
                }
                return;
            }
            self.tail_replaceable = same_stage;
        } else {
            self.tail_replaceable = false;
        }
        self.push_capped(event);
    }

    fn push_capped(&mut self, event: &JobEvent) {
        self.events.push(event.clone());
        if self.events.len() > MAX_JOB_EVENTS {
            let overflow = self.events.len() - MAX_JOB_EVENTS;
            self.events.drain(..overflow);
        }
    }
}

/// The job holding a harness's in-flight guard. `started_at_ms` is the
/// epoch time the guard was claimed, so a page that joins the run late
/// counts its elapsed seconds from the real start, not from the join.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RunningJob {
    pub job_id: String,
    pub kind: JobKind,
    pub started_at_ms: u64,
}

fn epoch_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

struct Inner {
    /// The running job per harness, by id and kind, so a refused start can
    /// name the run the caller should join instead.
    in_flight: HashMap<Harness, RunningJob>,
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
                in_flight: HashMap::new(),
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
    /// answers `409 Conflict` (`already_running`) without spawning anything,
    /// naming the running job ([`JobManager::running_job`]).
    pub fn try_start(&self, job_id: &str, harness: Harness, kind: JobKind) -> bool {
        let mut guard = self.lock();
        if guard.in_flight.contains_key(&harness) {
            return false;
        }
        guard.in_flight.insert(
            harness,
            RunningJob {
                job_id: job_id.to_string(),
                kind,
                started_at_ms: epoch_ms_now(),
            },
        );
        guard.order.push_back(job_id.to_string());
        guard.map.insert(
            job_id.to_string(),
            Arc::new(JobRecord {
                state: Mutex::new(JobState {
                    events: Vec::new(),
                    done: false,
                    subscribers: Vec::new(),
                    tail_replaceable: false,
                }),
            }),
        );
        while guard.order.len() > MAX_RETAINED_JOBS {
            // Only a terminal job may be evicted: a running job's record must
            // survive until its terminal event, or its subscribers would lose
            // the ending silently. Per-harness exclusion bounds non-terminal
            // jobs at one per harness, so an over-cap registry always holds a
            // terminal job to evict; if it somehow does not, keeping history
            // temporarily over cap is the safe side of the trade.
            let Some(victim) = guard
                .order
                .iter()
                .find(|id| guard.map.get(*id).is_some_and(|record| record.is_done()))
                .cloned()
            else {
                break;
            };
            guard.order.retain(|id| id != &victim);
            guard.map.remove(&victim);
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

    /// Record an event for replay (capped; see [`JobState::remember`]) and
    /// fan out to live SSE subscribers, pruning receivers whose stream
    /// already went away. Nothing is accepted after the terminal event.
    pub fn push_event(&self, job_id: &str, event: JobEvent) {
        let Some(record) = self.record(job_id) else {
            return;
        };
        let mut state = record.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.done {
            // A late frame (a heartbeat racing the terminal) must not follow
            // the end of the stream.
            return;
        }
        state.remember(&event);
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
            state.remember(&event);
            state.done = true;
            state
                .subscribers
                .retain(|tx| tx.send(event.clone()).is_ok());
        }
        self.lock().in_flight.remove(&harness);
    }

    /// Whether `harness` currently has a running job.
    pub fn is_in_flight(&self, harness: Harness) -> bool {
        self.lock().in_flight.contains_key(&harness)
    }

    /// The job currently holding `harness`'s in-flight guard, if any.
    pub fn running_job(&self, harness: Harness) -> Option<RunningJob> {
        self.lock().in_flight.get(&harness).cloned()
    }

    /// Whether the job's terminal event was recorded (`None`: unknown id).
    pub fn is_done(&self, job_id: &str) -> Option<bool> {
        let record = self.record(job_id)?;
        Some(record.state.lock().unwrap_or_else(|p| p.into_inner()).done)
    }

    /// The worker-side terminal guarantee: run `body`, and if it panics,
    /// deliver the safe error terminal for `kind` and release the in-flight
    /// guard. The body owns its own Ok/Err terminals; this only covers the
    /// path where the body never reaches one. The default panic hook still
    /// prints the panic to stderr (catch_unwind never silences it); the extra
    /// line adds the job id the hook cannot know. The terminal text stays
    /// generic so internal panic details never reach the browser.
    pub fn run_terminal_guarded(
        &self,
        job_id: &str,
        harness: Harness,
        kind: JobKind,
        body: impl FnOnce(),
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_err() {
            eprintln!(
                "saniwalens web: job {job_id} worker panicked; delivering the safe error terminal"
            );
            let fallback = match kind {
                JobKind::Analyze => JobEvent::error(
                    job_id,
                    harness,
                    Failure::new(
                        FailureCategory::Internal,
                        "the analyze worker stopped unexpectedly",
                        None,
                        None,
                    ),
                ),
                JobKind::Plan => JobEvent::plan_error(
                    job_id,
                    harness,
                    "plan_failed",
                    "the plan run stopped unexpectedly; try generating the plan again".to_string(),
                    None,
                ),
            };
            self.finish(job_id, harness, fallback);
        }
    }

    /// How many live subscribers the job currently fans out to (`None`:
    /// unknown id). Test observability for the subscribe/permit order: a busy
    /// SSE pool must not register anyone.
    pub fn subscriber_count(&self, job_id: &str) -> Option<usize> {
        let record = self.record(job_id)?;
        Some(
            record
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .subscribers
                .len(),
        )
    }

    /// Number of retained jobs (bounded by [`MAX_RETAINED_JOBS`]).
    pub fn len(&self) -> usize {
        self.lock().map.len()
    }

    /// Whether the registry holds no jobs.
    pub fn is_empty(&self) -> bool {
        self.lock().map.is_empty()
    }

    /// The SSE handoff, atomic under one manager-lock hold: the stream slot
    /// is claimed and the subscription registered in the same critical
    /// section, so no interleaving is possible. A full pool therefore never
    /// leaves a subscriber registered (the old subscribe-then-permit order
    /// polluted the fan-out list with a receiver nobody owned), an unknown or
    /// evicted job never holds a slot, and a concurrent `try_start`'s
    /// eviction — which runs under the same lock — can never land between
    /// the claim and the registration to turn a subscribable terminal job
    /// into a spurious `404`.
    pub fn subscribe_sse(
        self: &Arc<Self>,
        job_id: &str,
    ) -> Result<(Vec<JobEvent>, mpsc::Receiver<JobEvent>, SsePermit), SseSubscribeError> {
        let mut guard = self.lock();
        if guard.sse_used >= MAX_SSE_CONNECTIONS {
            return Err(SseSubscribeError::Busy);
        }
        // Manager lock → record state lock is the established nesting order
        // (`try_start`'s eviction does the same), so this cannot deadlock.
        let Some(record) = guard.map.get(job_id).cloned() else {
            return Err(SseSubscribeError::UnknownJob);
        };
        let (tx, rx) = mpsc::channel();
        let history = {
            let mut state = record.state.lock().unwrap_or_else(|p| p.into_inner());
            state.subscribers.push(tx);
            state.events.clone()
        };
        guard.sse_used += 1;
        Ok((
            history,
            rx,
            SsePermit {
                manager: Arc::clone(self),
            },
        ))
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

/// Why a combined [`JobManager::subscribe_sse`] handoff failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseSubscribeError {
    /// All [`MAX_SSE_CONNECTIONS`] stream slots are held: answer `429`.
    Busy,
    /// The job id is unknown (or evicted): answer `404`.
    UnknownJob,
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

    fn internal_failure() -> Failure {
        Failure::new(FailureCategory::Internal, "synthetic", None, None)
    }
    use crate::core::progress::ProgressUpdate;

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
        assert!(jobs.try_start("job-1", Harness::Claude, JobKind::Analyze));
        assert!(!jobs.try_start("job-2", Harness::Claude, JobKind::Analyze));
        assert!(jobs.is_in_flight(Harness::Claude));

        assert!(jobs.try_start("job-3", Harness::Opencode, JobKind::Analyze));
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
        assert!(jobs.try_start("job-4", Harness::Claude, JobKind::Analyze));
    }

    #[test]
    fn running_job_names_the_guard_holder_until_it_finishes() {
        let jobs = manager();
        assert_eq!(jobs.running_job(Harness::Opencode), None);
        assert!(jobs.try_start("plan-1", Harness::Opencode, JobKind::Plan));
        let running = jobs
            .running_job(Harness::Opencode)
            .expect("plan-1 holds the guard");
        assert_eq!(running.job_id, "plan-1");
        assert_eq!(running.kind, JobKind::Plan);
        assert!(
            running.started_at_ms > 0,
            "the claim records its epoch time"
        );
        assert_eq!(jobs.running_job(Harness::Claude), None);
        jobs.finish(
            "plan-1",
            Harness::Opencode,
            JobEvent::plan_done("plan-1", Harness::Opencode),
        );
        assert_eq!(jobs.running_job(Harness::Opencode), None);
    }

    #[test]
    fn retained_job_history_evicts_oldest_beyond_32() {
        let jobs = manager();
        for i in 0..(MAX_RETAINED_JOBS + 1) {
            let id = format!("job-{i:02}");
            let harness = Harness::ALL[i % Harness::ALL.len()];
            assert!(jobs.try_start(&id, harness, JobKind::Analyze));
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
        assert!(jobs.try_start("job-1", Harness::Claude, JobKind::Analyze));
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

    fn frame(update: ProgressUpdate, heartbeat: bool) -> DigestFrame {
        let details = if heartbeat {
            Vec::new()
        } else {
            update.detail.iter().cloned().collect()
        };
        DigestFrame {
            update,
            stage_elapsed: std::time::Duration::from_millis(5400),
            heartbeat,
            folded: usize::from(!heartbeat),
            details,
        }
    }

    fn progress(job_id: &str, update: ProgressUpdate) -> JobEvent {
        JobEvent::progress(job_id, Harness::Opencode, &frame(update, false))
    }

    fn heartbeat(job_id: &str, update: ProgressUpdate) -> JobEvent {
        JobEvent::progress(job_id, Harness::Opencode, &frame(update, true))
    }

    fn stages_of(history: &[JobEvent]) -> Vec<(Stage, Option<usize>)> {
        history
            .iter()
            .filter_map(|event| match event {
                JobEvent::Progress { stage, done, .. } => Some((*stage, *done)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn progress_frames_serialize_stage_counts_and_heartbeat_as_non_terminal() {
        let event = JobEvent::progress(
            "job-1",
            Harness::Opencode,
            &frame(ProgressUpdate::counted(Stage::Read, 12, 40), true),
        );
        assert!(!event.is_terminal());
        let text = event.sse_text();
        let body: serde_json::Value = serde_json::from_str(
            text.strip_prefix("event: progress\ndata: ")
                .expect("progress event name")
                .trim_end(),
        )
        .expect("progress frame carries JSON");
        assert_eq!(body["stage"], "read");
        assert_eq!(body["done"], 12);
        assert_eq!(body["total"], 40);
        assert_eq!(body["heartbeat"], true);
        assert_eq!(body["elapsed_ms"], 5400);
        assert_eq!(body["text"], "read 12/40 (5s elapsed)");
    }

    #[test]
    fn a_batched_frame_carries_every_tool_marker_and_names_them_in_its_text() {
        let mut batched = frame(
            ProgressUpdate::tally(Stage::Advisor, 2).with_detail("→ shell"),
            false,
        );
        batched.details = vec!["→ read".to_string(), "→ shell".to_string()];
        let event = JobEvent::progress("job-1", Harness::Opencode, &batched);
        let body: serde_json::Value = serde_json::from_str(
            event
                .sse_text()
                .strip_prefix("event: progress\ndata: ")
                .expect("progress event name")
                .trim_end(),
        )
        .expect("progress frame carries JSON");
        assert_eq!(body["details"], serde_json::json!(["→ read", "→ shell"]));
        assert_eq!(body["text"], "→ read → shell");
    }

    #[test]
    fn frames_carrying_tool_markers_are_all_kept_for_replay() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Opencode, JobKind::Analyze));
        jobs.push_event(
            "job-1",
            progress("job-1", ProgressUpdate::tally(Stage::Advisor, 0)),
        );
        for (i, tool) in ["→ read", "→ shell", "→ read"].into_iter().enumerate() {
            jobs.push_event(
                "job-1",
                progress(
                    "job-1",
                    ProgressUpdate::tally(Stage::Advisor, i + 1).with_detail(tool),
                ),
            );
        }
        let (history, _) = jobs.subscribe("job-1").expect("known job");
        let texts: Vec<&str> = history
            .iter()
            .filter_map(|event| match event {
                JobEvent::Progress { details, .. } if !details.is_empty() => {
                    Some(details[0].as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["→ read", "→ shell", "→ read"]);
    }

    #[test]
    fn heartbeats_reach_live_subscribers_but_never_the_replay_history() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Opencode, JobKind::Analyze));
        jobs.push_event("job-1", JobEvent::started("job-1", Harness::Opencode));
        let (_, rx) = jobs.subscribe("job-1").expect("known job");
        jobs.push_event(
            "job-1",
            progress("job-1", ProgressUpdate::stage(Stage::Store)),
        );
        for _ in 0..(MAX_JOB_EVENTS + 5) {
            jobs.push_event(
                "job-1",
                heartbeat("job-1", ProgressUpdate::stage(Stage::Store)),
            );
        }
        let live: Vec<JobEvent> = rx.try_iter().collect();
        assert_eq!(
            live.len(),
            MAX_JOB_EVENTS + 6,
            "live fan-out sees every frame"
        );

        let (history, _) = jobs.subscribe("job-1").expect("known job");
        assert_eq!(
            history.len(),
            2,
            "started + the stage change only: {history:?}"
        );
        assert!(matches!(history[0], JobEvent::Started { .. }));
    }

    #[test]
    fn replay_history_keeps_each_stage_entry_and_its_latest_update_only() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Opencode, JobKind::Analyze));
        jobs.push_event("job-1", JobEvent::started("job-1", Harness::Opencode));
        for done in 0..=100 {
            jobs.push_event(
                "job-1",
                progress("job-1", ProgressUpdate::counted(Stage::Read, done, 100)),
            );
        }
        jobs.push_event(
            "job-1",
            progress("job-1", ProgressUpdate::stage(Stage::Surfaces)),
        );
        jobs.push_event(
            "job-1",
            progress("job-1", ProgressUpdate::stage(Stage::Store)),
        );

        let (history, _) = jobs.subscribe("job-1").expect("known job");
        assert!(
            matches!(history[0], JobEvent::Started { .. }),
            "started survives a long run"
        );
        assert_eq!(
            stages_of(&history),
            vec![
                (Stage::Read, Some(0)),
                (Stage::Read, Some(100)),
                (Stage::Surfaces, None),
                (Stage::Store, None),
            ]
        );
    }

    #[test]
    fn progress_after_the_terminal_is_dropped() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Opencode, JobKind::Analyze));
        let (_, rx) = jobs.subscribe("job-1").expect("known job");
        jobs.finish(
            "job-1",
            Harness::Opencode,
            JobEvent::error("job-1", Harness::Opencode, internal_failure()),
        );
        jobs.push_event(
            "job-1",
            heartbeat("job-1", ProgressUpdate::stage(Stage::Store)),
        );
        let live: Vec<JobEvent> = rx.try_iter().collect();
        assert_eq!(live.len(), 1, "only the terminal: {live:?}");
        let (history, _) = jobs.subscribe("job-1").expect("known job");
        assert!(history.last().is_some_and(JobEvent::is_terminal));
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
            JobEvent::error("no-such-job", Harness::Claude, internal_failure()),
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

    fn zero_stats() -> AnalyzeStats {
        AnalyzeStats {
            sessions: 0,
            skipped: 0,
            spans_total: 0,
            surface_count: 0,
            denials: 0,
        }
    }

    #[test]
    fn eviction_never_drops_a_running_job() {
        let jobs = manager();
        assert!(jobs.try_start("running", Harness::Claude, JobKind::Analyze));
        for i in 0..MAX_RETAINED_JOBS {
            let id = format!("done-{i:02}");
            assert!(
                jobs.try_start(&id, Harness::Opencode, JobKind::Analyze),
                "start {id}"
            );
            jobs.finish(
                &id,
                Harness::Opencode,
                JobEvent::done(&id, Harness::Opencode, zero_stats()),
            );
        }
        // The registry keeps its cap: the oldest *terminal* job made room.
        assert_eq!(jobs.len(), MAX_RETAINED_JOBS);
        assert!(jobs.subscribe("done-00").is_none(), "oldest done evicted");
        assert!(
            jobs.subscribe("running").is_some(),
            "a running job must survive eviction"
        );
        assert_eq!(jobs.is_done("running"), Some(false));

        // Its terminal still reaches a subscriber that joined before the churn.
        let (_, rx) = jobs.subscribe("running").expect("running job subscribable");
        jobs.finish(
            "running",
            Harness::Claude,
            JobEvent::done("running", Harness::Claude, zero_stats()),
        );
        let live = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert!(matches!(live, JobEvent::Done { .. }));
    }

    #[test]
    fn worker_panic_becomes_an_error_terminal_and_releases_in_flight() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Claude, JobKind::Analyze));
        let jobs_for_body = Arc::clone(&jobs);
        jobs.run_terminal_guarded("job-1", Harness::Claude, JobKind::Analyze, move || {
            jobs_for_body.push_event("job-1", JobEvent::started("job-1", Harness::Claude));
            panic!("synthetic worker panic");
        });
        assert!(
            !jobs.is_in_flight(Harness::Claude),
            "panic must release the in-flight guard"
        );
        assert_eq!(jobs.is_done("job-1"), Some(true));
        let (history, _) = jobs.subscribe("job-1").expect("record kept");
        match history.last() {
            Some(JobEvent::Error { message, .. }) => {
                assert!(
                    !message.contains("synthetic"),
                    "the panic detail must not reach the stream: {message}"
                );
            }
            other => panic!("panic must deliver the safe error terminal: {other:?}"),
        }
        // The same harness can start again.
        assert!(jobs.try_start("job-2", Harness::Claude, JobKind::Analyze));
    }

    #[test]
    fn worker_panic_guard_keeps_the_plan_kind_on_the_terminal() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Opencode, JobKind::Analyze));
        jobs.run_terminal_guarded("job-1", Harness::Opencode, JobKind::Plan, || {
            panic!("synthetic plan worker panic");
        });
        let (history, _) = jobs.subscribe("job-1").expect("record kept");
        match history.last() {
            Some(JobEvent::Error { kind, message, .. }) => {
                assert_eq!(*kind, JobKind::Plan);
                // The page renders this text; it must not send the user to
                // a terminal they may not have open.
                for word in ["stderr", "terminal", "log"] {
                    assert!(
                        !message.contains(word),
                        "the plan panic copy names `{word}`: {message}"
                    );
                }
            }
            other => panic!("panic must deliver the safe error terminal: {other:?}"),
        }
    }

    #[test]
    fn degraded_fallback_ids_stay_unique_when_the_clock_freezes() {
        let nanos: u128 = 123_456_789;
        assert_ne!(
            degraded_id_bytes(nanos, 0),
            degraded_id_bytes(nanos, 1),
            "two ids in the same nanosecond must not collide"
        );
        let seen: std::collections::HashSet<[u8; 16]> = (0..1000u64)
            .map(|counter| degraded_id_bytes(nanos, counter))
            .collect();
        assert_eq!(
            seen.len(),
            1000,
            "consecutive degraded counters never collide"
        );
    }

    #[test]
    fn busy_sse_pool_registers_no_subscriber() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Claude, JobKind::Analyze));
        let mut permits = Vec::new();
        for _ in 0..MAX_SSE_CONNECTIONS {
            permits.push(jobs.try_acquire_sse().expect("slot"));
        }
        let err = match jobs.subscribe_sse("job-1") {
            Err(err) => err,
            Ok(_) => panic!("a full pool must refuse the handoff"),
        };

        assert!(matches!(err, SseSubscribeError::Busy));
        assert_eq!(
            jobs.subscriber_count("job-1"),
            Some(0),
            "a full pool must not register a subscriber"
        );
    }

    #[test]
    fn sse_handoff_releases_the_slot_when_the_job_is_unknown() {
        let jobs = manager();
        let err = match jobs.subscribe_sse("no-such-job") {
            Err(err) => err,
            Ok(_) => panic!("an unknown job must refuse the handoff"),
        };
        assert!(matches!(err, SseSubscribeError::UnknownJob));
        assert_eq!(
            jobs.sse_in_use(),
            0,
            "a failed subscribe must not leak the slot"
        );
    }

    #[test]
    fn sse_handoff_subscribes_only_after_the_slot_is_held() {
        let jobs = manager();
        assert!(jobs.try_start("job-1", Harness::Claude, JobKind::Analyze));
        jobs.push_event("job-1", JobEvent::started("job-1", Harness::Claude));
        let (history, rx, _permit) = jobs.subscribe_sse("job-1").expect("handoff");
        assert_eq!(history.len(), 1);
        assert_eq!(jobs.subscriber_count("job-1"), Some(1));
        drop(_permit);
        drop(rx);
        jobs.push_event(
            "job-1",
            JobEvent::progress(
                "job-1",
                Harness::Claude,
                &frame(ProgressUpdate::stage(Stage::Store), true),
            ),
        );
        assert_eq!(
            jobs.subscriber_count("job-1"),
            Some(0),
            "a gone receiver is pruned on the next push"
        );
    }

    #[test]
    fn sse_handoff_registers_a_finished_job_without_eviction_racing_the_handoff() {
        // The reconnect path: a client that re-opens a stream for an already
        // terminal job. The handoff must register it atomically — the slot
        // claim and the registration sit under one manager-lock hold, so a
        // concurrent try_start's eviction can never land between them and
        // turn a subscribable job into a spurious 404.
        let jobs = manager();
        assert!(jobs.try_start("done-job", Harness::Claude, JobKind::Analyze));
        jobs.push_event("done-job", JobEvent::started("done-job", Harness::Claude));
        jobs.finish(
            "done-job",
            Harness::Claude,
            JobEvent::done("done-job", Harness::Claude, zero_stats()),
        );
        let (history, _rx, permit) = jobs.subscribe_sse("done-job").expect("handoff");
        assert!(matches!(history.last(), Some(JobEvent::Done { .. })));
        assert_eq!(jobs.sse_in_use(), 1, "the stream slot is held");
        drop(permit);
        assert_eq!(jobs.sse_in_use(), 0, "the slot frees on drop");
    }

    #[test]
    fn terminal_events_carry_the_job_kind() {
        let done = JobEvent::done(
            "abc",
            Harness::Claude,
            AnalyzeStats {
                sessions: 3,
                skipped: 0,
                spans_total: 0,
                surface_count: 0,
                denials: 0,
            },
        );
        assert!(done.sse_text().contains("\"kind\":\"analyze\""), "{done:?}");
        let plan_done = JobEvent::plan_done("abc", Harness::Claude);
        let text = plan_done.sse_text();
        assert!(text.contains("\"kind\":\"plan\""), "{text}");
        assert!(text.contains("\"sessions\":0"), "{text}");
        let err = JobEvent::error("abc", Harness::Claude, internal_failure());
        assert!(err.sse_text().contains("\"kind\":\"analyze\""), "{err:?}");
        let plan_err = JobEvent::plan_error(
            "abc",
            Harness::Claude,
            "plan_failed",
            "boom".to_string(),
            None,
        );
        assert!(
            plan_err.sse_text().contains("\"kind\":\"plan\""),
            "{plan_err:?}"
        );
    }

    #[test]
    fn an_analyze_error_terminal_carries_the_classified_failure() {
        let failure = crate::web::failure::Failure::new(
            crate::web::failure::FailureCategory::StoreBusy,
            "open store: database is locked",
            None,
            None,
        );
        let event = JobEvent::error("abc", Harness::Claude, failure);
        let data: serde_json::Value = serde_json::to_value(&event).unwrap();
        assert_eq!(data["status"], "error");
        assert_eq!(data["code"], "analyze_failed");
        assert_eq!(data["failure"]["category"], "store_busy");
        assert_eq!(data["failure"]["action"], "wait_and_retry");
        assert_eq!(data["failure"]["retryable"], true);
        assert_eq!(data["failure"]["cause"], "open store: database is locked");
    }

    #[test]
    fn a_plan_error_terminal_derives_its_failure_from_the_code() {
        let event = JobEvent::plan_error(
            "abc",
            Harness::Claude,
            "plan_timeout",
            "the advisor did not finish before the timeout".to_string(),
            None,
        );
        let data: serde_json::Value = serde_json::to_value(&event).unwrap();
        assert_eq!(data["failure"]["category"], "timeout");
        assert_eq!(data["failure"]["action"], "retry");
        assert_eq!(
            data["failure"]["cause"],
            "the advisor did not finish before the timeout"
        );
    }

    #[test]
    fn the_replay_history_holds_the_redacted_cause_only() {
        // Redaction happens before the event is recorded: a late subscriber
        // replays history, so a display-side scrub would come too late.
        let manager = Arc::new(JobManager::new());
        assert!(manager.try_start("job-r", Harness::Claude, JobKind::Analyze));
        let failure = crate::web::failure::Failure::new(
            crate::web::failure::FailureCategory::InputUnreadable,
            "read /home/synth-user/projects/a.jsonl: not found",
            None,
            Some("/home/synth-user"),
        );
        manager.finish(
            "job-r",
            Harness::Claude,
            JobEvent::error("job-r", Harness::Claude, failure),
        );
        let Ok((history, _rx, _permit)) = manager.subscribe_sse("job-r") else {
            panic!("subscribe failed");
        };
        let replayed: Vec<String> = history.iter().map(JobEvent::sse_text).collect();
        let joined = replayed.join("");
        assert!(joined.contains("[home]"), "{joined}");
        assert!(!joined.contains("synth-user"), "{joined}");
    }
}
