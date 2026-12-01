//! Structured failure reports for the browser (`docs/specs/web.md`,
//! structured failure report): what failed, what to do next, and a redacted
//! one-line cause, so no failure is visible only on the server's stderr.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// What went wrong, in the browser's vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    StoreBusy,
    StoreUnavailable,
    PermissionDenied,
    InputUnreadable,
    ConfigInvalid,
    Timeout,
    Interrupted,
    OverBudget,
    PlanUnusable,
    AdvisorFailed,
    ServerFault,
    Internal,
}

impl FailureCategory {
    /// Every category, so the page's dictionary can be checked against it.
    pub const ALL: [Self; 12] = [
        Self::StoreBusy,
        Self::StoreUnavailable,
        Self::PermissionDenied,
        Self::InputUnreadable,
        Self::ConfigInvalid,
        Self::Timeout,
        Self::Interrupted,
        Self::OverBudget,
        Self::PlanUnusable,
        Self::AdvisorFailed,
        Self::ServerFault,
        Self::Internal,
    ];
}

/// The next step the page recommends for a [`FailureCategory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureAction {
    WaitAndRetry,
    CheckStoreLocation,
    CheckPermissions,
    CheckInputs,
    FixConfig,
    Retry,
    NarrowScope,
    CheckAdvisor,
    RestartServer,
}

impl FailureAction {
    /// Every action, so the page's dictionary can be checked against it.
    pub const ALL: [Self; 9] = [
        Self::WaitAndRetry,
        Self::CheckStoreLocation,
        Self::CheckPermissions,
        Self::CheckInputs,
        Self::FixConfig,
        Self::Retry,
        Self::NarrowScope,
        Self::CheckAdvisor,
        Self::RestartServer,
    ];
}

/// One failure as the browser receives it. The fields are private so the
/// redacting constructors are the only way to build one: an unredacted cause
/// cannot reach the job history by construction.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Failure {
    category: FailureCategory,
    action: FailureAction,
    retryable: bool,
    /// Redacted, single-line, capped (see [`redact_cause`]).
    cause: String,
    /// When the fault was recorded (epoch ms), stamped only by
    /// [`record_server_fault`]: the health banner shows how long ago the
    /// latest fault happened. Failures outside the health log (job failures,
    /// config errors) are point-in-time reports, not records, and keep the
    /// wire shape they always had.
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_at_ms: Option<u64>,
}

/// Upper bound on a cause's length: a frame stays small, and a cause is a
/// pointer to the problem, not a log.
pub const MAX_CAUSE_CHARS: usize = 300;

/// The category → (action, retryable) table.
pub fn recommended_action(category: FailureCategory) -> (FailureAction, bool) {
    use FailureAction as A;
    use FailureCategory as C;
    match category {
        C::StoreBusy => (A::WaitAndRetry, true),
        C::StoreUnavailable => (A::CheckStoreLocation, true),
        C::PermissionDenied => (A::CheckPermissions, true),
        C::InputUnreadable => (A::CheckInputs, true),
        C::ConfigInvalid => (A::FixConfig, false),
        C::Timeout | C::Interrupted | C::PlanUnusable | C::Internal => (A::Retry, true),
        C::OverBudget => (A::NarrowScope, true),
        C::AdvisorFailed => (A::CheckAdvisor, true),
        C::ServerFault => (A::RestartServer, false),
    }
}

/// Classify an error by the typed causes in its chain, never by its prose.
pub fn classify_error(err: &anyhow::Error) -> FailureCategory {
    for cause in err.chain() {
        if let Some(category) = cause
            .downcast_ref::<rusqlite::Error>()
            .and_then(classify_sqlite)
        {
            return category;
        }
        if let Some(category) = cause
            .downcast_ref::<rusqlite::ffi::Error>()
            .and_then(|e| classify_sqlite_code(e.code))
        {
            return category;
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::PermissionDenied => return FailureCategory::PermissionDenied,
                std::io::ErrorKind::NotFound => return FailureCategory::InputUnreadable,
                _ => {}
            }
        }
    }
    FailureCategory::Internal
}

fn classify_sqlite(err: &rusqlite::Error) -> Option<FailureCategory> {
    match err {
        rusqlite::Error::SqliteFailure(inner, _) => classify_sqlite_code(inner.code),
        _ => None,
    }
}

fn classify_sqlite_code(code: rusqlite::ErrorCode) -> Option<FailureCategory> {
    use rusqlite::ErrorCode as E;
    match code {
        E::DatabaseBusy | E::DatabaseLocked => Some(FailureCategory::StoreBusy),
        E::CannotOpen => Some(FailureCategory::StoreUnavailable),
        E::ReadOnly | E::PermissionDenied => Some(FailureCategory::PermissionDenied),
        _ => None,
    }
}

/// The plan pipeline's structured error codes mapped onto categories.
pub fn classify_plan_code(code: &str) -> FailureCategory {
    match code {
        "plan_timeout" => FailureCategory::Timeout,
        "plan_interrupted" => FailureCategory::Interrupted,
        "plan_over_budget" => FailureCategory::OverBudget,
        "plan_format" | "plan_truncated_log" | "empty_plan" => FailureCategory::PlanUnusable,
        "advisor_failed" => FailureCategory::AdvisorFailed,
        _ => FailureCategory::Internal,
    }
}

impl Failure {
    /// A failure of `category` whose raw cause is redacted here, so no
    /// caller can hand the browser an unredacted one.
    pub fn new(
        category: FailureCategory,
        raw_cause: &str,
        store_path: Option<&Path>,
        home: Option<&str>,
    ) -> Self {
        let (action, retryable) = recommended_action(category);
        Self {
            category,
            action,
            retryable,
            cause: redact_cause(raw_cause, store_path, home),
            recorded_at_ms: None,
        }
    }

    /// Classify and redact an error chain in one step.
    pub fn from_error(err: &anyhow::Error, store_path: Option<&Path>, home: Option<&str>) -> Self {
        Self::new(classify_error(err), &format!("{err:#}"), store_path, home)
    }
}

/// Redact a raw cause and cap it at [`MAX_CAUSE_CHARS`] characters.
pub fn redact_cause(raw: &str, store_path: Option<&Path>, home: Option<&str>) -> String {
    let redacted = redact_paths(raw, store_path, home);
    if redacted.chars().count() <= MAX_CAUSE_CHARS {
        return redacted;
    }
    let mut capped: String = redacted.chars().take(MAX_CAUSE_CHARS - 1).collect();
    capped.push('…');
    capped
}

/// Scrub local filesystem paths out of an error message before it reaches
/// the browser. Three layers, strongest first: the resolved store path and
/// the home directory replaced verbatim wherever they appear (deterministic
/// against any wording, and surviving whitespace inside a path), whole
/// tokens that are paths (leading `/`, Windows drives, any backslash), and an
/// absolute path hiding inside a token after punctuation
/// (`err:/abs/path:tail`), cut from its separator to the token end. Prose
/// separators (`and/or`, `a/b`) survive: the path must start after a
/// non-alphanumeric character.
pub fn redact_paths(raw: &str, store_path: Option<&Path>, home: Option<&str>) -> String {
    if raw.contains("CANTOPEN") || raw.contains("unable to open database") {
        return "unable to open database".to_string();
    }
    let raw = match store_path {
        Some(path) => raw.replace(&path.display().to_string(), "[store]"),
        None => raw.to_string(),
    };
    let raw = match home {
        Some(home) if !home.is_empty() => raw.replace(home, "[home]"),
        _ => raw,
    };
    let mut scrubbed: Vec<String> = Vec::new();
    // Whether the previous token was masked as (part of) a path. A path that
    // holds whitespace splits into several tokens, and the later ones still
    // carry a '/' ("Projects/app.db"): masked too. Prose with a slash right
    // after a path ("read/write") is therefore over-masked — the safe side
    // of the ambiguity.
    let mut after_path = false;
    for tok in raw.split_whitespace() {
        let unquoted = tok.trim_matches(|c| matches!(c, '\'' | '"' | ',' | ';' | '(' | ')' | ':'));
        let looks_unix_path = unquoted.starts_with('/') && unquoted.len() > 1;
        let looks_win_path = unquoted.len() >= 3
            && unquoted.as_bytes()[0].is_ascii_alphabetic()
            && unquoted.as_bytes()[1] == b':'
            && (unquoted.as_bytes()[2] == b'\\' || unquoted.as_bytes()[2] == b'/');
        if looks_unix_path || looks_win_path || unquoted.contains('\\') {
            scrubbed.push("[path]".to_string());
            after_path = true;
            continue;
        }
        // The verbatim home layer fired inside this token; whatever follows
        // it is a fragment under the home directory, so nothing survives.
        if tok.starts_with("[home]") {
            scrubbed.push("[home]".to_string());
            after_path = true;
            continue;
        }
        if let Some(idx) = tok.find('/') {
            let prose = tok[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
            if !prose {
                scrubbed.push(format!("{}[path]", &tok[..idx]));
                after_path = true;
                continue;
            }
        }
        if after_path && tok.contains('/') {
            scrubbed.push("[path]".to_string());
            continue;
        }
        after_path = false;
        scrubbed.push(tok.to_string());
    }
    scrubbed.join(" ")
}

/// How many server-internal faults `/api/meta` keeps: enough to show that a
/// server is degraded and why, never a growing log.
pub const MAX_HEALTH_FAULTS: usize = 8;

/// Server-internal faults that belong to no job (accept errors, thread spawn
/// failures, temp-file cleanup). Process-wide because the sites that hit
/// them (the transaction layer's drop guards, the progress ticker) hold no
/// server state, and one process serves one server in production.
fn health_log() -> &'static Mutex<VecDeque<Failure>> {
    static LOG: OnceLock<Mutex<VecDeque<Failure>>> = OnceLock::new();
    LOG.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Record a server-internal fault for the page; redacted before it is kept.
/// The clock is read exactly here: recording is what makes a fault a record,
/// and the health banner's elapsed time is only as honest as this stamp.
pub fn record_server_fault(raw_cause: &str) {
    let mut failure = Failure::new(
        FailureCategory::ServerFault,
        raw_cause,
        None,
        crate::session_env::home_dir(),
    );
    failure.recorded_at_ms = Some(crate::time::now_epoch_ms());
    let mut log = health_log()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    log.push_back(failure);
    while log.len() > MAX_HEALTH_FAULTS {
        log.pop_front();
    }
}

/// Log a server-internal fault to stderr in full and record it, redacted,
/// for the page.
pub fn report_server_fault(message: &str) {
    eprintln!("{message}");
    record_server_fault(message);
}

/// The recorded faults, oldest first.
pub fn server_faults() -> Vec<Failure> {
    health_log()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_maps_to_its_action_and_retryability() {
        use FailureAction as A;
        use FailureCategory as C;
        let table = [
            (C::StoreBusy, A::WaitAndRetry, true),
            (C::StoreUnavailable, A::CheckStoreLocation, true),
            (C::PermissionDenied, A::CheckPermissions, true),
            (C::InputUnreadable, A::CheckInputs, true),
            (C::ConfigInvalid, A::FixConfig, false),
            (C::Timeout, A::Retry, true),
            (C::Interrupted, A::Retry, true),
            (C::OverBudget, A::NarrowScope, true),
            (C::PlanUnusable, A::Retry, true),
            (C::AdvisorFailed, A::CheckAdvisor, true),
            (C::ServerFault, A::RestartServer, false),
            (C::Internal, A::Retry, true),
        ];
        for (category, action, retryable) in table {
            assert_eq!(
                recommended_action(category),
                (action, retryable),
                "{category:?}"
            );
        }
    }

    fn sqlite_error(code: std::ffi::c_int) -> anyhow::Error {
        anyhow::Error::new(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            Some("synthetic".to_string()),
        ))
    }

    #[test]
    fn sqlite_codes_in_the_chain_classify_the_store_state() {
        let table = [
            (rusqlite::ffi::SQLITE_BUSY, FailureCategory::StoreBusy),
            (rusqlite::ffi::SQLITE_LOCKED, FailureCategory::StoreBusy),
            (
                rusqlite::ffi::SQLITE_CANTOPEN,
                FailureCategory::StoreUnavailable,
            ),
            (
                rusqlite::ffi::SQLITE_READONLY,
                FailureCategory::PermissionDenied,
            ),
            (
                rusqlite::ffi::SQLITE_PERM,
                FailureCategory::PermissionDenied,
            ),
            (rusqlite::ffi::SQLITE_CORRUPT, FailureCategory::Internal),
        ];
        for (code, expected) in table {
            let err = sqlite_error(code).context("open store");
            assert_eq!(classify_error(&err), expected, "code {code}");
        }
    }

    #[test]
    fn io_kinds_in_the_chain_classify_inputs_and_permissions() {
        let table = [
            (
                std::io::ErrorKind::PermissionDenied,
                FailureCategory::PermissionDenied,
            ),
            (
                std::io::ErrorKind::NotFound,
                FailureCategory::InputUnreadable,
            ),
            (std::io::ErrorKind::Other, FailureCategory::Internal),
        ];
        for (kind, expected) in table {
            let err = anyhow::Error::new(std::io::Error::new(kind, "synthetic"))
                .context("read transcripts");
            assert_eq!(classify_error(&err), expected, "{kind:?}");
        }
    }

    #[test]
    fn prose_alone_never_classifies() {
        let err = anyhow::anyhow!("database is locked");
        assert_eq!(classify_error(&err), FailureCategory::Internal);
    }

    #[test]
    fn plan_codes_map_onto_categories() {
        let table = [
            ("plan_timeout", FailureCategory::Timeout),
            ("plan_interrupted", FailureCategory::Interrupted),
            ("plan_over_budget", FailureCategory::OverBudget),
            ("plan_format", FailureCategory::PlanUnusable),
            ("plan_truncated_log", FailureCategory::PlanUnusable),
            ("empty_plan", FailureCategory::PlanUnusable),
            ("advisor_failed", FailureCategory::AdvisorFailed),
            ("plan_failed", FailureCategory::Internal),
        ];
        for (code, expected) in table {
            assert_eq!(classify_plan_code(code), expected, "{code}");
        }
    }

    #[test]
    fn a_failure_redacts_the_home_directory_and_store_path() {
        let failure = Failure::new(
            FailureCategory::InputUnreadable,
            "read /home/synth-user/projects/x.jsonl failed; store /tmp/synth/store.db",
            Some(Path::new("/tmp/synth/store.db")),
            Some("/home/synth-user"),
        );
        assert_eq!(failure.cause, "read [home] failed; store [store]");
        assert_eq!(failure.action, FailureAction::CheckInputs);
    }

    #[test]
    fn a_home_with_whitespace_is_still_redacted() {
        let cause = redact_cause(
            "cannot read /Users/Synth User/x",
            None,
            Some("/Users/Synth User"),
        );
        assert_eq!(cause, "cannot read [home]");
    }

    #[test]
    fn a_cause_at_the_cap_is_kept_and_one_over_is_cut() {
        let at_cap = "a".repeat(MAX_CAUSE_CHARS);
        assert_eq!(redact_cause(&at_cap, None, None), at_cap);
        let over = "a".repeat(MAX_CAUSE_CHARS + 1);
        let cut = redact_cause(&over, None, None);
        assert_eq!(cut.chars().count(), MAX_CAUSE_CHARS);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn the_failure_serializes_snake_case_fields() {
        let failure = Failure::new(FailureCategory::StoreBusy, "database is locked", None, None);
        let json = serde_json::to_value(&failure).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "category": "store_busy",
                "action": "wait_and_retry",
                "retryable": true,
                "cause": "database is locked",
            })
        );
    }

    #[test]
    fn server_faults_are_redacted_and_bounded() {
        let home = crate::session_env::home_dir().unwrap_or("/synth-home-absent");
        for i in 0..(MAX_HEALTH_FAULTS + 2) {
            record_server_fault(&format!("synthetic-fault-{i} under {home}/x"));
        }
        let faults = server_faults();
        assert!(faults.len() <= MAX_HEALTH_FAULTS);
        let last = faults.last().unwrap();
        assert!(
            last.cause
                .contains(&format!("synthetic-fault-{}", MAX_HEALTH_FAULTS + 1))
        );
        assert!(!last.cause.contains(home), "{}", last.cause);
        assert_eq!(last.category, FailureCategory::ServerFault);
    }

    /// The health banner shows how long ago the latest fault happened, so a
    /// recorded fault must carry its record time on the wire, while failures
    /// outside the health log (job failures, config errors) keep today's
    /// shape: only the health log records, so only it stamps.
    #[test]
    fn a_recorded_fault_serializes_its_record_time_and_a_plain_failure_omits_it() {
        record_server_fault("synthetic-stamp-shape");
        let recorded = server_faults()
            .last()
            .cloned()
            .expect("the fault just recorded is the newest");
        let json = serde_json::to_value(&recorded).unwrap();
        assert!(
            json["recorded_at_ms"].is_u64(),
            "a health record stamps its record time: {json}"
        );
        let stamp = json["recorded_at_ms"].as_u64().unwrap();
        let now_ms = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        assert!(
            stamp <= now_ms,
            "the stamp is never from the future: {stamp} > {now_ms}"
        );
        assert!(
            now_ms - stamp < 5_000,
            "the stamp is the record moment, not some past epoch: {stamp} vs {now_ms}"
        );

        let plain = Failure::new(FailureCategory::StoreBusy, "database is locked", None, None);
        let plain_json = serde_json::to_value(&plain).unwrap();
        assert!(
            plain_json.get("recorded_at_ms").is_none(),
            "a failure outside the health log carries no record time: {plain_json}"
        );
    }
}
