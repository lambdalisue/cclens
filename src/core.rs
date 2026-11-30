//! Pure analysis core: records → events → aggregates. No I/O, no clock, no SQL.
//! This layer is the tool's primary test surface (see `.claude/rules/tdd.md`).

pub mod bucket;
pub mod findings;
pub mod friction;
pub mod glob_match;
pub mod metrics;
pub mod optimize;
pub mod optimize_apply;
pub mod path;
pub mod period;
pub mod progress;
pub mod prompt;
pub mod scope;
pub mod span;
pub mod subagent;
pub mod surface;
pub mod thrash;
pub mod trend;
pub mod usage;
