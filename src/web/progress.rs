//! The clock-and-thread shell around the pure `core::progress::Digest`: a
//! job worker reports through [`ProgressPump`] (a `ProgressSink`), and a
//! small companion thread ticks the digest so a stage that reports nothing
//! for a while still produces a heartbeat.
//!
//! The pump owns its thread: dropping it stops and joins the thread, then
//! flushes whatever the folding window still holds, so a worker that drops
//! the pump before recording its terminal event neither loses its last tool
//! markers nor has a heartbeat follow the end of the stream.

use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::adapter::harness::Harness;
use crate::core::progress::{
    DIGEST_WINDOW, Digest, DigestFrame, HEARTBEAT_AFTER, ProgressSink, ProgressUpdate,
};
use crate::web::JobManager;
use crate::web::jobs::JobEvent;

type Emit = Box<dyn Fn(&DigestFrame) + Send + Sync>;

struct Shared {
    digest: Mutex<Digest>,
    started: Instant,
    emit: Emit,
}

impl Shared {
    /// Run `step` on the digest at the current offset and emit its frame
    /// while still holding the lock, so frames leave in decision order.
    ///
    /// Lock order: this digest mutex, then (inside `emit`) the job
    /// registry's manager lock and the record's state lock. Nothing in the
    /// registry calls back into a pump, so the order never reverses and the
    /// worker and ticker threads cannot deadlock on it.
    fn step(&self, step: impl FnOnce(&mut Digest, Duration) -> Option<DigestFrame>) {
        let mut digest = self
            .digest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(frame) = step(&mut digest, self.started.elapsed()) {
            (self.emit)(&frame);
        }
    }

    /// How long the ticker may sleep: until the digest's next due time, but
    /// never longer than one folding window, so an update that arrives
    /// mid-sleep is flushed within a window of its arrival.
    fn wait(&self) -> Duration {
        let digest = self
            .digest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = self.started.elapsed();
        digest
            .next_due()
            .map_or(HEARTBEAT_AFTER, |due| due.saturating_sub(now))
            .min(DIGEST_WINDOW)
    }
}

/// A job's progress sink: digests updates and keeps a heartbeat going until
/// dropped.
pub struct ProgressPump {
    shared: Arc<Shared>,
    stop: Option<mpsc::Sender<()>>,
    ticker: Option<JoinHandle<()>>,
}

impl ProgressPump {
    /// A pump whose frames go to `emit`, with the default window and
    /// heartbeat.
    pub fn start(emit: impl Fn(&DigestFrame) + Send + Sync + 'static) -> Self {
        Self::with_digest(Digest::default(), emit)
    }

    /// A pump whose frames become `progress` events on `job_id`'s stream.
    pub fn for_job(jobs: Arc<JobManager>, job_id: String, harness: Harness) -> Self {
        Self::start(move |frame| {
            jobs.push_event(&job_id, JobEvent::progress(&job_id, harness, frame));
        })
    }

    fn with_digest(digest: Digest, emit: impl Fn(&DigestFrame) + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            digest: Mutex::new(digest),
            started: Instant::now(),
            emit: Box::new(emit),
        });
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let ticker_shared = Arc::clone(&shared);
        let ticker = std::thread::Builder::new()
            .name("saniwalens-web-progress".to_string())
            .spawn(move || {
                // Any other outcome means the pump dropped its sender: the
                // job is over.
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    stop_rx.recv_timeout(ticker_shared.wait())
                {
                    ticker_shared.step(|digest, now| digest.tick(now));
                }
            });
        let ticker = match ticker {
            Ok(handle) => Some(handle),
            Err(err) => {
                // Updates still flow without the ticker; only the heartbeat
                // and the flush of a folded tail are lost.
                crate::web::failure::report_server_fault(&format!(
                    "saniwalens web: progress heartbeat thread failed to start: {err}"
                ));
                None
            }
        };
        Self {
            shared,
            stop: Some(stop_tx),
            ticker,
        }
    }
}

impl ProgressSink for ProgressPump {
    fn report(&self, update: ProgressUpdate) {
        self.shared.step(|digest, now| digest.update(now, update));
    }
}

impl Drop for ProgressPump {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(ticker) = self.ticker.take() {
            let _ = ticker.join();
        }
        // After the join, so the flush is the stream's last progress frame
        // and nothing can race it before the worker records the terminal.
        self.shared.step(|digest, now| digest.flush(now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::progress::Stage;

    fn recording_pump(
        window: Duration,
        heartbeat: Duration,
    ) -> (ProgressPump, mpsc::Receiver<DigestFrame>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let pump = ProgressPump::with_digest(Digest::new(window, heartbeat), move |frame| {
            let _ = tx.lock().unwrap().send(frame.clone());
        });
        (pump, rx)
    }

    #[test]
    fn a_silent_stage_produces_heartbeats_until_the_pump_drops() {
        let (pump, rx) = recording_pump(Duration::from_millis(10), Duration::from_millis(50));
        pump.report(ProgressUpdate::stage(Stage::Store));
        let first = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("stage frame");
        assert!(!first.heartbeat);
        let beat = rx.recv_timeout(Duration::from_secs(2)).expect("heartbeat");
        assert!(beat.heartbeat);
        assert_eq!(beat.update.stage, Stage::Store);

        drop(pump);
        while rx.try_recv().is_ok() {}
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            rx.try_recv().is_err(),
            "no heartbeat may follow the pump's drop"
        );
    }

    #[test]
    fn a_folded_tail_is_flushed_without_a_further_update() {
        let (pump, rx) = recording_pump(Duration::from_millis(30), Duration::from_secs(60));
        pump.report(ProgressUpdate::counted(Stage::Read, 0, 3));
        pump.report(ProgressUpdate::counted(Stage::Read, 1, 3));
        pump.report(ProgressUpdate::counted(Stage::Read, 2, 3));
        let first = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("entry frame");
        assert_eq!(first.update.done, Some(0));
        let flushed = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("flushed tail");
        assert_eq!(flushed.update.done, Some(2));
        assert!(!flushed.heartbeat);
        assert_eq!(flushed.folded, 2);
    }

    #[test]
    fn dropping_the_pump_flushes_markers_still_inside_the_window() {
        let (pump, rx) = recording_pump(Duration::from_secs(60), Duration::from_secs(60));
        pump.report(ProgressUpdate::tally(Stage::Advisor, 0));
        let entry = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("entry frame");
        assert!(entry.details.is_empty());
        pump.report(ProgressUpdate::tally(Stage::Advisor, 1).with_detail("→ shell"));
        drop(pump);
        let flushed = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the folded marker must leave before the pump is gone");
        assert_eq!(flushed.details, vec!["→ shell"]);
    }
}
