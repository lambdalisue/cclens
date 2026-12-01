//! Progress digest for long-running jobs: what stage a job is in, how far
//! along it is, and a throttled, heartbeat-backed stream of summaries.
//!
//! Pure: the pipeline reports through the [`ProgressSink`] trait, and the
//! [`Digest`] takes the current time as a parameter, so the throttle and the
//! heartbeat are deterministic under test. The shell that owns the clock and
//! the transport lives in the web layer.
//!
//! An update carries a stage, counts, and at most a short `detail` label that
//! the caller derives from a fixed vocabulary (an advisor tool name), never a
//! path or a prompt body: the frames are shown to anyone watching the page.

use std::time::Duration;

/// How long a stage's updates are folded before the newest one is sent: at
/// most one frame per window per stage, so a burst of hundreds of updates a
/// second reaches the browser as a handful of summaries.
pub const DIGEST_WINDOW: Duration = Duration::from_millis(250);

/// Once this long has passed since the last frame, the next tick sends a
/// heartbeat restating the current stage with its elapsed time. The promise
/// on the wire is "never silent for more than 2 s"; firing at 1.5 s leaves
/// room for a late ticker wake-up and the trip through the stream.
pub const HEARTBEAT_AFTER: Duration = Duration::from_millis(1500);

/// The most tool markers one frame carries. Markers are batched rather than
/// folded away, so the browser's tool tail keeps every call; the cap bounds a
/// frame's size under a runaway burst, dropping the oldest of that batch.
pub const MAX_DETAILS_PER_FRAME: usize = 64;

/// The coarse stages a job moves through. The wire name (snake_case) is the
/// browser's i18n key suffix, so the copy never travels on the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Listing the input and opening the store, before any source is read.
    Prepare,
    /// Reading each source and generating its events (counted).
    Read,
    /// Cataloguing the installed configuration surfaces.
    Surfaces,
    /// Writing the catalog and the run's metadata to the store.
    Store,
    /// A headless advisor run (counted by streamed tool events).
    Advisor,
}

impl Stage {
    /// Every stage, for exhaustive copy checks.
    pub const ALL: [Stage; 5] = [
        Stage::Prepare,
        Stage::Read,
        Stage::Surfaces,
        Stage::Store,
        Stage::Advisor,
    ];

    /// The wire name, the same string serde writes.
    pub fn wire_name(self) -> &'static str {
        match self {
            Stage::Prepare => "prepare",
            Stage::Read => "read",
            Stage::Surfaces => "surfaces",
            Stage::Store => "store",
            Stage::Advisor => "advisor",
        }
    }
}

/// One progress report from inside a pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressUpdate {
    pub stage: Stage,
    pub done: Option<usize>,
    pub total: Option<usize>,
    pub detail: Option<String>,
}

impl ProgressUpdate {
    /// Entering a stage that has nothing to count.
    pub fn stage(stage: Stage) -> Self {
        Self {
            stage,
            done: None,
            total: None,
            detail: None,
        }
    }

    /// `done` of `total` units of a counted stage.
    pub fn counted(stage: Stage, done: usize, total: usize) -> Self {
        Self {
            stage,
            done: Some(done),
            total: Some(total),
            detail: None,
        }
    }

    /// `done` units of a stage whose total is unknown up front.
    pub fn tally(stage: Stage, done: usize) -> Self {
        Self {
            stage,
            done: Some(done),
            total: None,
            detail: None,
        }
    }

    /// Attach a short fixed-vocabulary label (an advisor tool name).
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// Where a pipeline reports its progress. `&self` so one sink can be shared
/// by the closures of a pipeline without threading `&mut` through them.
pub trait ProgressSink {
    fn report(&self, update: ProgressUpdate);
}

/// The sink for callers that do not watch progress (the CLI).
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn report(&self, _update: ProgressUpdate) {}
}

/// One summary the digest decided to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestFrame {
    pub update: ProgressUpdate,
    /// Time spent in the current stage so far.
    pub stage_elapsed: Duration,
    /// Whether this frame only restates the current state after a silence.
    pub heartbeat: bool,
    /// How many updates this frame summarizes (0 for a heartbeat).
    pub folded: usize,
    /// Every `detail` reported since the previous frame, oldest first
    /// (newest [`MAX_DETAILS_PER_FRAME`] kept; empty for a heartbeat).
    pub details: Vec<String>,
}

impl DigestFrame {
    /// A plain English one-line rendering, for consumers without the i18n
    /// catalog. Built from the stage, counts, and elapsed time only.
    pub fn plain_text(&self) -> String {
        let mut text = self.update.stage.wire_name().to_string();
        match (self.update.done, self.update.total) {
            (Some(done), Some(total)) => text.push_str(&format!(" {done}/{total}")),
            (Some(done), None) => text.push_str(&format!(" {done}")),
            _ => {}
        }
        if self.heartbeat {
            text.push_str(&format!(" ({}s elapsed)", self.stage_elapsed.as_secs()));
        }
        text
    }
}

/// The throttle-and-heartbeat state machine over a job's progress updates.
///
/// - A stage change is sent at once, so the page never lags a transition.
/// - Updates within one stage are folded: at most one frame per
///   [`DIGEST_WINDOW`], carrying the newest update plus every `detail`
///   reported in between, so a marker is batched, never lost.
/// - When [`HEARTBEAT_AFTER`] has passed since the last frame, [`Digest::tick`]
///   sends a heartbeat restating the current stage.
///
/// Times are offsets from the job's start, supplied by the caller.
#[derive(Debug, Clone)]
pub struct Digest {
    window: Duration,
    heartbeat: Duration,
    current: Option<ProgressUpdate>,
    stage_started: Duration,
    last_emit: Duration,
    /// Updates folded since the last frame that has not been sent yet.
    unsent: usize,
    pending_details: std::collections::VecDeque<String>,
}

impl Default for Digest {
    fn default() -> Self {
        Self::new(DIGEST_WINDOW, HEARTBEAT_AFTER)
    }
}

impl Digest {
    pub fn new(window: Duration, heartbeat: Duration) -> Self {
        Self {
            window,
            heartbeat,
            current: None,
            stage_started: Duration::ZERO,
            last_emit: Duration::ZERO,
            unsent: 0,
            pending_details: std::collections::VecDeque::new(),
        }
    }

    /// Take one update at `now`; returns the frame to send, if any.
    pub fn update(&mut self, now: Duration, update: ProgressUpdate) -> Option<DigestFrame> {
        let stage_changed = self
            .current
            .as_ref()
            .is_none_or(|current| current.stage != update.stage);
        if stage_changed {
            self.stage_started = now;
        }
        if let Some(detail) = &update.detail {
            if self.pending_details.len() == MAX_DETAILS_PER_FRAME {
                self.pending_details.pop_front();
            }
            self.pending_details.push_back(detail.clone());
        }
        self.current = Some(update);
        self.unsent += 1;
        if stage_changed || now.saturating_sub(self.last_emit) >= self.window {
            return self.emit(now, false);
        }
        None
    }

    /// Advance the clock to `now`; returns a folded update whose window has
    /// closed, or a heartbeat after a silence, if either is due.
    pub fn tick(&mut self, now: Duration) -> Option<DigestFrame> {
        self.current.as_ref()?;
        let since = now.saturating_sub(self.last_emit);
        if self.unsent > 0 && since >= self.window {
            return self.emit(now, false);
        }
        if since >= self.heartbeat {
            return self.emit(now, true);
        }
        None
    }

    /// The job is ending: send whatever the folding window still holds (the
    /// newest update and its batched markers), or nothing when every update
    /// already left in a frame.
    pub fn flush(&mut self, now: Duration) -> Option<DigestFrame> {
        if self.unsent == 0 {
            return None;
        }
        self.emit(now, false)
    }

    /// When the next [`Digest::tick`] can send something: the end of the
    /// folding window while updates wait, else the heartbeat deadline.
    /// `None` before the first update (there is nothing to restate).
    pub fn next_due(&self) -> Option<Duration> {
        self.current.as_ref()?;
        Some(if self.unsent > 0 {
            self.last_emit + self.window
        } else {
            self.last_emit + self.heartbeat
        })
    }

    fn emit(&mut self, now: Duration, heartbeat: bool) -> Option<DigestFrame> {
        let update = self.current.clone()?;
        let folded = if heartbeat { 0 } else { self.unsent };
        let details = if heartbeat {
            Vec::new()
        } else {
            self.pending_details.drain(..).collect()
        };
        self.unsent = 0;
        self.last_emit = now;
        Some(DigestFrame {
            update,
            stage_elapsed: now.saturating_sub(self.stage_started),
            heartbeat,
            folded,
            details,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn no_update_means_no_frame_even_after_a_long_silence() {
        let mut digest = Digest::default();
        assert_eq!(digest.tick(Duration::from_secs(60)), None);
        assert_eq!(digest.next_due(), None);
    }

    #[test]
    fn the_first_update_is_sent_at_once() {
        let mut digest = Digest::default();
        let frame = digest
            .update(ms(0), ProgressUpdate::counted(Stage::Read, 0, 40))
            .expect("first update is a stage change");
        assert_eq!(frame.update.done, Some(0));
        assert!(!frame.heartbeat);
        assert_eq!(frame.folded, 1);
    }

    #[test]
    fn same_stage_updates_inside_one_window_fold_into_one_frame() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::counted(Stage::Read, 0, 40));
        for done in 1..=10 {
            assert_eq!(
                digest.update(
                    ms(done as u64 * 10),
                    ProgressUpdate::counted(Stage::Read, done, 40)
                ),
                None,
                "update {done} lands inside the window"
            );
        }
        let frame = digest.tick(DIGEST_WINDOW).expect("window closed");
        assert_eq!(frame.update.done, Some(10), "the newest update wins");
        assert_eq!(frame.folded, 10);
        assert!(!frame.heartbeat);
    }

    #[test]
    fn a_stage_change_is_sent_immediately_even_inside_the_window() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::counted(Stage::Read, 40, 40));
        let frame = digest
            .update(ms(1), ProgressUpdate::stage(Stage::Surfaces))
            .expect("stage change is not throttled");
        assert_eq!(frame.update.stage, Stage::Surfaces);
        assert_eq!(frame.stage_elapsed, Duration::ZERO);
    }

    #[test]
    fn heartbeat_fires_exactly_at_the_threshold_and_not_before() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::stage(Stage::Store));
        assert_eq!(digest.tick(ms(1499)), None);
        let beat = digest.tick(ms(1500)).expect("1.5s of silence");
        assert!(beat.heartbeat);
        assert_eq!(beat.folded, 0);
        assert_eq!(beat.update.stage, Stage::Store);
        assert_eq!(beat.stage_elapsed, ms(1500));
        assert_eq!(
            digest.next_due(),
            Some(ms(3000)),
            "the next beat counts from this one"
        );
    }

    #[test]
    fn heartbeat_elapsed_counts_from_the_stage_start_not_the_job_start() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::counted(Stage::Read, 1, 1));
        digest.update(ms(3000), ProgressUpdate::stage(Stage::Store));
        let beat = digest
            .tick(ms(4500))
            .expect("silence after the stage change");
        assert_eq!(beat.stage_elapsed, ms(1500));
    }

    #[test]
    fn hundreds_of_updates_per_second_send_at_most_one_frame_per_window() {
        let mut digest = Digest::default();
        let mut frames = 0;
        for i in 0..1000u64 {
            let now = ms(i);
            if digest
                .update(now, ProgressUpdate::counted(Stage::Read, i as usize, 1000))
                .is_some()
            {
                frames += 1;
            }
            if digest.tick(now).is_some() {
                frames += 1;
            }
        }
        let cap = 1 + (1000 / DIGEST_WINDOW.as_millis() as usize);
        assert!(frames <= cap, "{frames} frames in 1s, cap {cap}");
        assert!(frames >= 2, "the burst is summarized, not swallowed");
    }

    #[test]
    fn a_running_stage_is_never_silent_for_more_than_the_heartbeat() {
        // Drive a tick every 10ms across a stage that reports nothing new
        // after its start: the gap between frames must stay within 2s.
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::stage(Stage::Surfaces));
        let mut last = Duration::ZERO;
        let mut worst = Duration::ZERO;
        for i in 1..=1000u64 {
            let now = ms(i * 10);
            if digest.tick(now).is_some() {
                worst = worst.max(now - last);
                last = now;
            }
        }
        assert_eq!(worst, HEARTBEAT_AFTER);
    }

    /// The wire promise is "never silent for more than 2s"; the ticker wakes
    /// a little late and the frame still has to cross the stream, so the
    /// heartbeat itself must fire well inside that bound.
    #[test]
    fn the_heartbeat_leaves_jitter_headroom_under_the_two_second_promise() {
        const PROMISE: Duration = Duration::from_secs(2);
        const JITTER_BUDGET: Duration = Duration::from_millis(400);
        assert!(
            HEARTBEAT_AFTER + JITTER_BUDGET <= PROMISE,
            "heartbeat {HEARTBEAT_AFTER:?} leaves no room for scheduling jitter"
        );
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::stage(Stage::Store));
        let mut last = Duration::ZERO;
        let mut worst = Duration::ZERO;
        // A ticker that wakes up to 100ms late on every beat.
        let mut now = Duration::ZERO;
        while now < Duration::from_secs(20) {
            now = digest.next_due().unwrap() + ms(100);
            if digest.tick(now).is_some() {
                worst = worst.max(now - last);
                last = now;
            }
        }
        assert!(worst < PROMISE, "worst gap {worst:?}");
    }

    #[test]
    fn every_tool_marker_inside_one_window_rides_the_next_frame_in_order() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::tally(Stage::Advisor, 0));
        digest.update(
            ms(10),
            ProgressUpdate::tally(Stage::Advisor, 1).with_detail("→ read"),
        );
        digest.update(
            ms(20),
            ProgressUpdate::tally(Stage::Advisor, 2).with_detail("→ shell"),
        );
        digest.update(
            ms(30),
            ProgressUpdate::tally(Stage::Advisor, 3).with_detail("→ shell"),
        );
        let frame = digest.tick(DIGEST_WINDOW).expect("window closed");
        assert_eq!(frame.details, vec!["→ read", "→ shell", "→ shell"]);
        assert_eq!(frame.update.done, Some(3));
        let beat = digest
            .tick(DIGEST_WINDOW + HEARTBEAT_AFTER)
            .expect("heartbeat");
        assert!(beat.details.is_empty(), "a heartbeat carries no markers");
    }

    #[test]
    fn flush_sends_folded_markers_the_window_has_not_released_yet() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::tally(Stage::Advisor, 0));
        digest.update(
            ms(10),
            ProgressUpdate::tally(Stage::Advisor, 1).with_detail("→ read"),
        );
        let frame = digest.flush(ms(20)).expect("pending marker flushed");
        assert_eq!(frame.details, vec!["→ read"]);
        assert!(!frame.heartbeat);
        assert!(digest.flush(ms(30)).is_none(), "nothing left to flush");
    }

    #[test]
    fn carried_markers_are_capped_per_frame_keeping_the_newest() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::tally(Stage::Advisor, 0));
        let burst = MAX_DETAILS_PER_FRAME + 10;
        for i in 1..=burst {
            digest.update(
                ms(1),
                ProgressUpdate::tally(Stage::Advisor, i).with_detail(format!("→ t{i}")),
            );
        }
        let frame = digest.tick(DIGEST_WINDOW).expect("window closed");
        assert_eq!(frame.details.len(), MAX_DETAILS_PER_FRAME);
        assert_eq!(
            frame.details.last().map(String::as_str),
            Some(format!("→ t{burst}").as_str())
        );
        assert_eq!(
            frame.folded, burst,
            "the fold count still covers the whole burst"
        );
    }

    #[test]
    fn next_due_is_the_window_end_while_updates_wait() {
        let mut digest = Digest::default();
        digest.update(ms(0), ProgressUpdate::counted(Stage::Read, 0, 2));
        assert_eq!(digest.next_due(), Some(HEARTBEAT_AFTER));
        digest.update(ms(5), ProgressUpdate::counted(Stage::Read, 1, 2));
        assert_eq!(digest.next_due(), Some(DIGEST_WINDOW));
    }

    #[test]
    fn plain_text_carries_only_stage_counts_and_elapsed_seconds() {
        let frame = DigestFrame {
            update: ProgressUpdate::counted(Stage::Read, 12, 40),
            stage_elapsed: ms(5400),
            heartbeat: true,
            folded: 0,
            details: Vec::new(),
        };
        assert_eq!(frame.plain_text(), "read 12/40 (5s elapsed)");
        let tally = DigestFrame {
            update: ProgressUpdate::tally(Stage::Advisor, 3).with_detail("read"),
            stage_elapsed: ms(0),
            heartbeat: false,
            folded: 1,
            details: vec!["read".to_string()],
        };
        assert_eq!(
            tally.plain_text(),
            "advisor 3",
            "the detail label stays out of the plain summary"
        );
    }

    #[test]
    fn stage_wire_names_match_serde() {
        for stage in Stage::ALL {
            assert_eq!(
                serde_json::to_value(stage).unwrap(),
                serde_json::Value::String(stage.wire_name().to_string())
            );
        }
    }
}
