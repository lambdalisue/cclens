//! Pure safety core for the `saniwalens web` optimize workflow (Slice 4,
//! Task 1: steps 1-2 of the PBI's implementation plan).
//!
//! This module only decides; it never touches the filesystem beyond resolving
//! the paths it is asked about, never opens a store, and never logs or
//! returns file bodies. The HTTP layer (a later task) maps these decisions to
//! status codes (`403` / `409`); the backup/apply transaction (also later)
//! calls [`check_toctou`] before writing anything and [`check_rollback`]
//! before restoring anything.
//!
//! Contents: a dependency-free SHA-256 digest ([`sha256_hex`]), the allowlist
//! predicate ([`is_allowed_path`]), the pre-write checksum comparison
//! ([`check_toctou`]), the frozen-mode predicate ([`require_mutable`]), the
//! backup manifest round-trip ([`manifest_to_json`] / [`manifest_from_json`]),
//! the restore precondition ([`check_rollback`]), the plan-text parser
//! ([`parse_plan`]), and the line diff ([`diff_lines`]).
//!
//! The allowlist check mirrors the resolution rule in
//! `crate::cli::cleanup::is_within` (resolve links first, then compare), but
//! lives here because core must not import `cli`: a write-path predicate that
//! resolved the seat instead of the target would admit link escapes, so both
//! copies resolve first. A dangling link is denied outright here (the cleanup
//! sweep removes the link itself, while an apply would write through it into
//! whatever the link names).

use std::path::{Path, PathBuf};

/// Hard ceiling, in bytes, for plan text the parser accepts. It mirrors the
/// handoff's `PLAN_MAX_BYTES` (`cli::handoff`): an over-long plan fails
/// whole-parse instead of half-applying from a cut.
pub const PLAN_PARSE_MAX_BYTES: usize = 64 * 1024;

/// Cell budget for the diff's LCS table. Past it the diff falls back to
/// whole-file delete-plus-add instead of allocating an unbounded table.
const DIFF_LCS_CELL_BUDGET: usize = 1_000_000;

/// File names that may be edited directly under a known project root. The
/// list is the PBI's set (`.claude/`, `CLAUDE.md`, `AGENTS.md`, `.kilorules`,
/// `kilo.json`) plus the opencode equivalents (`.opencode/`, `opencode.json`).
const PROJECT_CONFIG_FILES: &[&str] = &[
    "CLAUDE.md",
    "AGENTS.md",
    ".kilorules",
    "kilo.json",
    "opencode.json",
];

/// Directory names under a project root whose whole subtree is editable.
const PROJECT_CONFIG_DIRS: &[&str] = &[".claude", ".opencode"];

// ---- SHA-256 (dependency-free) ----

/// SHA-256 over `data`, as 64 lowercase hex characters. A from-spec
/// implementation (FIPS 180-4 §6.2.2) so the checksum path adds no crate to
/// `deny.toml`; the two NIST vectors in the tests below pin its bytes.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            *slot = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

// ---- allowlist ----

/// The roots a write may land under: global config roots (whole subtree) and
/// known project roots (only the config file names below). The HTTP layer
/// builds this per request from the harness's config dir and the store's
/// project roots; the predicate itself takes paths, not a harness, so it
/// stays testable without env or store access.
#[derive(Debug, Clone, Default)]
pub struct AllowRoots {
    pub global: Vec<PathBuf>,
    pub projects: Vec<PathBuf>,
}

/// Resolve `path` for the boundary comparison: an existing path (links
/// followed) canonicalizes directly; a missing path resolves through its
/// nearest existing ancestor with the remainder re-attached. A link whose
/// target cannot be resolved resolves to nothing (denied by the caller):
/// for a write path the seat is not enough, the bytes would land wherever
/// the link names. `None` means "cannot be placed inside any root".
fn resolve_for_check(path: &Path) -> Option<PathBuf> {
    if let Ok(resolved) = path.canonicalize() {
        return Some(resolved);
    }
    if std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return None;
    }
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut ancestor = path;
    loop {
        if let Ok(mut base) = ancestor.canonicalize() {
            for part in missing.iter().rev() {
                base.push(part);
            }
            return Some(base);
        }
        let name = ancestor.file_name()?;
        missing.push(name.to_os_string());
        ancestor = ancestor.parent()?;
    }
}

/// True when the resolved `candidate` sits under the resolved `root`. A root
/// that does not resolve admits nothing.
fn path_inside_resolved(root: &Path, candidate: &Path) -> bool {
    let (Ok(root), Some(candidate)) = (root.canonicalize(), resolve_for_check(candidate)) else {
        return false;
    };
    candidate.starts_with(&root)
}

/// The relative path under a project root, when it resolves inside it.
fn resolved_relative(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let (Ok(root), Some(candidate)) = (root.canonicalize(), resolve_for_check(candidate)) else {
        return None;
    };
    candidate.strip_prefix(&root).ok().map(Path::to_path_buf)
}

/// True when the project-relative path names a known config file: the bare
/// file name matches, or the first component is a known config dir.
fn is_project_config_rel(rel: &Path) -> bool {
    let mut parts = rel.components();
    let Some(first) = parts.next() else {
        return false;
    };
    let std::path::Component::Normal(name) = first else {
        return false;
    };
    let name = name.to_string_lossy();
    if PROJECT_CONFIG_FILES.contains(&name.as_ref()) {
        return true;
    }
    PROJECT_CONFIG_DIRS.contains(&name.as_ref())
}

/// Whether `path` may be written: under a global root (whole subtree), or
/// under a project root at a known config file. Everything else — absolute
/// outsiders, `..` escapes, unresolvable paths, NUL-bearing paths — is not.
pub fn is_allowed_path(path: &Path, roots: &AllowRoots) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if path.as_os_str().as_bytes().contains(&0) {
            return false;
        }
    }
    for root in &roots.global {
        if path_inside_resolved(root, path) {
            return true;
        }
    }
    for root in &roots.projects {
        if let Some(rel) = resolved_relative(root, path)
            && is_project_config_rel(&rel)
        {
            return true;
        }
    }
    false
}

// ---- TOCTOU ----

/// Compare each previewed file's recorded SHA-256 against bytes freshly read
/// by the caller. The return lists the paths that no longer match (or whose
/// recorded hash is malformed, which fails closed the same way). An empty
/// return means every file still matches; the apply layer writes only then,
/// so one changed file stops the whole batch before any write. Paths only —
/// no bodies travel in the result.
pub fn check_toctou(files: &[(PathBuf, String, &[u8])]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|(_, expected, actual)| {
            !is_canonical_sha256(expected) || sha256_hex(actual) != *expected
        })
        .map(|(path, _, _)| path.clone())
        .collect()
}

/// A recorded hash is usable only as 64 lowercase hex characters; anything
/// else fails closed at comparison time rather than matching nothing.
fn is_canonical_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ---- frozen gate ----

/// Marker for a refused mutation while frozen. The HTTP layer maps it to its
/// `409`; the predicate lives here so both `plan` and `apply`/`rollback`
/// share one refusal point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrozenDeny;

/// Refuse when `frozen` is set. Read-only preview paths never call this.
pub fn require_mutable(frozen: bool) -> Result<(), FrozenDeny> {
    if frozen { Err(FrozenDeny) } else { Ok(()) }
}

// ---- backup manifest ----

/// One backed-up file: where it lives and the hashes bracketing the apply.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestEntry {
    pub path: PathBuf,
    pub before_sha256: String,
    pub after_sha256: String,
}

/// The restore record for one backup generation. `version` is `1`; any other
/// value fails the parse so a future format never loads as this one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupManifest {
    pub version: u32,
    pub entries: Vec<ManifestEntry>,
}

/// Why a manifest failed to load. The variants carry field names, never file
/// contents (a manifest holds paths and hashes only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Json(String),
    Schema(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(detail) => write!(f, "the backup manifest is not valid JSON: {detail}"),
            Self::Schema(detail) => write!(f, "the backup manifest failed validation: {detail}"),
        }
    }
}

impl std::error::Error for ManifestError {}

fn validate_manifest(manifest: &BackupManifest) -> Result<(), ManifestError> {
    if manifest.version != 1 {
        return Err(ManifestError::Schema(format!(
            "unsupported manifest version {}",
            manifest.version
        )));
    }
    for entry in &manifest.entries {
        if entry.path.as_os_str().is_empty() {
            return Err(ManifestError::Schema(
                "a manifest entry has an empty path".into(),
            ));
        }
        if !is_canonical_sha256(&entry.before_sha256) {
            return Err(ManifestError::Schema(
                "a manifest entry has a malformed before_sha256".into(),
            ));
        }
        if !is_canonical_sha256(&entry.after_sha256) {
            return Err(ManifestError::Schema(
                "a manifest entry has a malformed after_sha256".into(),
            ));
        }
    }
    Ok(())
}

/// Serialize a manifest for the backup generation dir.
pub fn manifest_to_json(manifest: &BackupManifest) -> Result<String, ManifestError> {
    validate_manifest(manifest)
        .map_err(|err| ManifestError::Schema(format!("refusing to write: {err}")))?;
    serde_json::to_string(manifest).map_err(|err| ManifestError::Json(err.to_string()))
}

/// Parse and validate a stored manifest. Unknown fields, missing fields, bad
/// JSON, a wrong version, and malformed hashes all fail.
pub fn manifest_from_json(text: &str) -> Result<BackupManifest, ManifestError> {
    let manifest: BackupManifest =
        serde_json::from_str(text).map_err(|err| ManifestError::Json(err.to_string()))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

// ---- rollback precondition ----

/// Whether a restore may proceed for one manifest entry given the file's
/// current bytes: it may only while the current bytes still match the
/// recorded post-apply hash. Anything else means an external edit landed
/// after the apply, and restoring over it would discard that edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackCheck {
    ReadyToRestore,
    RefuseExternallyModified,
}

pub fn check_rollback(entry: &ManifestEntry, current_bytes: &[u8]) -> RollbackCheck {
    if sha256_hex(current_bytes) == entry.after_sha256 {
        RollbackCheck::ReadyToRestore
    } else {
        RollbackCheck::RefuseExternallyModified
    }
}

// ---- plan parser ----

/// One machine-readable file change: the target, the hash its current bytes
/// must still have at apply time, and the before/after texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeProposal {
    pub path: PathBuf,
    pub expected_sha256: String,
    pub before_text: String,
    pub after_text: String,
}

/// A plan item that must stay human-reviewed: what it names (when it names a
/// path) and why it is not applicable, with the block's starting line. The
/// reason never quotes plan or file text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalOnly {
    pub path: Option<PathBuf>,
    pub reason: String,
    pub line: usize,
}

/// The plan block shape, verbatim: the one example the headless instructions
/// teach the advisor and the one shape [`parse_plan`] reads — a single source
/// both sides derive from, with the prompt-example→parser contract test
/// pinning the agreement. The path is deliberately a placeholder that names
/// nothing real, so an advisor echoing the example back can never turn it into
/// an applied edit (the allowlist refuses the path at apply time).
pub const PLAN_BLOCK_EXAMPLE: &str = "\
### change /absolute/path/to/config.json
sha-before: 0000000000000000000000000000000000000000000000000000000000000000
--- before
the file's current content, verbatim
--- after
the file's new content, verbatim
--- end";

/// A parsed plan: auto-applicable changes versus human-review items. An empty
/// plan (free prose, no blocks) parses to empty halves, not an error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedPlan {
    pub applicable: Vec<ChangeProposal>,
    pub proposal_only: Vec<ProposalOnly>,
}

/// Why plan text was refused wholesale. Per-item defects quarantine into
/// [`ProposalOnly`] instead; only an over-budget input fails the whole parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanParseError {
    OverBudget { bytes: usize },
}

impl std::fmt::Display for PlanParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OverBudget { bytes } => write!(
                f,
                "the plan text is {bytes} bytes, over the {PLAN_PARSE_MAX_BYTES}-byte budget: refusing whole-parse"
            ),
        }
    }
}

impl std::error::Error for PlanParseError {}

/// Parse plan text into applicable changes and proposal-only items.
///
/// The strict block shape is [`PLAN_BLOCK_EXAMPLE`] verbatim: `### change
/// <path>`, a `sha-before:` line with 64 lowercase hex characters, and the
/// `--- before` / `--- after` / `--- end` fences, all spelled exactly — case
/// and spacing are part of the contract.
///
/// A `### change` block with any defect (empty path, malformed hash,
/// missing fence) becomes a [`ProposalOnly`] item — never an applicable
/// change — so ambiguous advisor prose cannot turn into an automatic edit.
/// A header that *intends* a block but misses the spelling (`### Change`,
/// leading whitespace, no path) also quarantines: a near miss must never
/// vanish silently into an empty plan.
pub fn parse_plan(text: &str) -> Result<ParsedPlan, PlanParseError> {
    if text.len() > PLAN_PARSE_MAX_BYTES {
        return Err(PlanParseError::OverBudget { bytes: text.len() });
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut plan = ParsedPlan::default();
    let mut i = 0;
    while i < lines.len() {
        let line_no = i + 1;
        let Some(path_text) = lines[i].strip_prefix("### change ") else {
            if intended_change_header(lines[i]) {
                plan.proposal_only.push(ProposalOnly {
                    path: None,
                    reason: "a change-like header is not spelled exactly \
                             `### change <path>` (case, spacing, and the path are part of \
                             the contract; see the shape the instructions teach)"
                        .to_string(),
                    line: line_no,
                });
            }
            i += 1;
            continue;
        };
        let path_text = path_text.trim();
        // Advance past the block-start line; a defect below quarantines the
        // block and scanning resumes after it, so one bad block cannot eat
        // a later good one.
        i += 1;
        let flagged = |reason: &str, path: Option<PathBuf>| ProposalOnly {
            path,
            reason: reason.to_string(),
            line: line_no,
        };
        if path_text.is_empty() || path_text.contains('\0') {
            plan.proposal_only
                .push(flagged("the change block names no usable path", None));
            continue;
        }
        let path = PathBuf::from(path_text);
        let Some(hash_line) = lines.get(i) else {
            plan.proposal_only.push(flagged(
                "the change block ends after its path line",
                Some(path),
            ));
            continue;
        };
        let Some(hash) = hash_line.strip_prefix("sha-before: ") else {
            plan.proposal_only.push(flagged(
                "the change block has no sha-before line",
                Some(path),
            ));
            continue;
        };
        let hash = hash.trim().to_string();
        if !is_canonical_sha256(&hash) {
            plan.proposal_only.push(flagged(
                "the change block's sha-before is not 64 lowercase hex",
                Some(path),
            ));
            continue;
        }
        i += 1;
        if lines.get(i) != Some(&"--- before") {
            plan.proposal_only.push(flagged(
                "the change block has no --- before fence",
                Some(path),
            ));
            continue;
        }
        i += 1;
        let mut before = String::new();
        while i < lines.len() && lines[i] != "--- after" {
            if lines[i].starts_with("### change ") || lines[i] == "--- end" {
                break;
            }
            before.push_str(lines[i]);
            before.push('\n');
            i += 1;
        }
        if lines.get(i) != Some(&"--- after") {
            plan.proposal_only.push(flagged(
                "the change block never closes its before section",
                Some(path),
            ));
            continue;
        }
        i += 1;
        let mut after = String::new();
        while i < lines.len() && lines[i] != "--- end" {
            if lines[i].starts_with("### change ") {
                break;
            }
            after.push_str(lines[i]);
            after.push('\n');
            i += 1;
        }
        if lines.get(i) != Some(&"--- end") {
            plan.proposal_only.push(flagged(
                "the change block never closes its after section",
                Some(path),
            ));
            continue;
        }
        i += 1;
        plan.applicable.push(ChangeProposal {
            path,
            expected_sha256: hash,
            before_text: before,
            after_text: after,
        });
    }
    Ok(plan)
}

/// Whether a line looks like it intends a `### change` block header but does
/// not spell it exactly — a case variant (`### Change`), leading whitespace,
/// a glued form (`###change`), or a bare header with no path. Prose headings
/// like `### changes to make` do not count: after `change` must come the
/// line's end or whitespace, so ordinary plan prose stays out of quarantine.
fn intended_change_header(line: &str) -> bool {
    let Some(rest) = line.trim().strip_prefix("###").map(str::trim_start) else {
        return false;
    };
    let after = match rest.get(..6) {
        Some(head) if head.eq_ignore_ascii_case("change") => &rest[6..],
        _ => return false,
    };
    after.is_empty() || after.starts_with(char::is_whitespace)
}

// ---- line diff ----

/// One rendered line of a before/after comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Same,
    Add,
    Del,
}

/// One rendered line: its kind and its text including the terminator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
}

/// Split text into display lines, keeping each line's terminator.
fn display_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split_inclusive('\n').collect()
}

/// A line-level LCS diff of `before` against `after`. Past the cell budget
/// the result is whole-file delete-plus-add rather than an unbounded table.
pub fn diff_lines(before: &str, after: &str) -> Vec<DiffLine> {
    let old: Vec<&str> = display_lines(before);
    let new: Vec<&str> = display_lines(after);
    let (n, m) = (old.len(), new.len());
    if (n as u64) * (m as u64) > DIFF_LCS_CELL_BUDGET as u64 {
        let mut out = Vec::with_capacity(n + m);
        out.extend(old.iter().map(|line| DiffLine {
            kind: DiffKind::Del,
            text: (*line).to_string(),
        }));
        out.extend(new.iter().map(|line| DiffLine {
            kind: DiffKind::Add,
            text: (*line).to_string(),
        }));
        return out;
    }
    let stride = m + 1;
    let mut table = vec![0u32; (n + 1) * stride];
    for i in 1..=n {
        for j in 1..=m {
            table[i * stride + j] = if old[i - 1] == new[j - 1] {
                table[(i - 1) * stride + (j - 1)] + 1
            } else {
                table[(i - 1) * stride + j].max(table[i * stride + (j - 1)])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        if old[i - 1] == new[j - 1] {
            out.push(DiffLine {
                kind: DiffKind::Same,
                text: old[i - 1].to_string(),
            });
            i -= 1;
            j -= 1;
        } else if table[(i - 1) * stride + j] >= table[i * stride + (j - 1)] {
            out.push(DiffLine {
                kind: DiffKind::Del,
                text: old[i - 1].to_string(),
            });
            i -= 1;
        } else {
            out.push(DiffLine {
                kind: DiffKind::Add,
                text: new[j - 1].to_string(),
            });
            j -= 1;
        }
    }
    while i > 0 {
        out.push(DiffLine {
            kind: DiffKind::Del,
            text: old[i - 1].to_string(),
        });
        i -= 1;
    }
    while j > 0 {
        out.push(DiffLine {
            kind: DiffKind::Add,
            text: new[j - 1].to_string(),
        });
        j -= 1;
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // NIST vectors: the digest's bytes are pinned, not just its length.
    #[test]
    fn sha256_of_empty_is_the_published_digest() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn sha256_of_the_long_vector_covers_multi_block_input() {
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn unresolvable_roots_admit_nothing() {
        // Fail closed twice: a root that does not exist, and a candidate no
        // ancestor of which exists, each deny.
        let roots = AllowRoots {
            global: vec![PathBuf::from("/tmp/saniwalens-no-such-root-abcdef")],
            projects: vec![],
        };
        assert!(!is_allowed_path(
            Path::new("/tmp/saniwalens-no-such-root-abcdef/f"),
            &roots
        ));
        assert!(!is_allowed_path(Path::new("/nonexistent-abcdef/f"), &roots));
    }

    #[test]
    fn missing_file_under_an_existing_global_root_is_allowed() {
        // A not-yet-created file still places through its existing parent, so
        // the predicate answers before the apply layer creates anything.
        let dir = std::env::temp_dir().join(format!(
            "saniwalens-allow-missing-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let roots = AllowRoots {
            global: vec![dir.clone()],
            projects: vec![],
        };
        assert!(is_allowed_path(&dir.join("fresh.json"), &roots));
        assert!(!is_allowed_path(
            &dir.join("..").join("outside-fresh.json"),
            &roots
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn dangling_link_inside_a_root_is_denied() {
        // The seat is inside but the target resolves nowhere: deny, because a
        // write would land wherever the link names.
        let dir = std::env::temp_dir().join(format!(
            "saniwalens-allow-dangling-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("dangling.json");
        std::os::unix::fs::symlink(dir.join("no-such-target-abcdef"), &link).unwrap();
        let roots = AllowRoots {
            global: vec![dir.clone()],
            projects: vec![],
        };
        assert!(!is_allowed_path(&link, &roots));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn nul_in_path_is_denied() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!(
            "saniwalens-allow-nul-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = [dir.to_string_lossy().as_bytes(), b"/a\0b"].concat();
        let evil = PathBuf::from(OsStr::from_bytes(&raw));
        let roots = AllowRoots {
            global: vec![dir.clone()],
            projects: vec![],
        };
        assert!(!is_allowed_path(&evil, &roots));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn toctou_treats_a_malformed_recorded_hash_as_mismatch() {
        // A recorded hash that is not canonical fails closed like a change.
        let mismatches = check_toctou(&[(
            PathBuf::from("/tmp/example/x"),
            "short".to_string(),
            b"body\n".as_slice(),
        )]);
        assert_eq!(mismatches.len(), 1);
    }

    #[test]
    fn manifest_rejects_an_unknown_field_and_an_empty_path() {
        let entry = ManifestEntry {
            path: PathBuf::from("/tmp/example/repo/AGENTS.md"),
            before_sha256: sha256_hex(b"before\n"),
            after_sha256: sha256_hex(b"after\n"),
        };
        let manifest = BackupManifest {
            version: 1,
            entries: vec![entry],
        };
        let mut value: serde_json::Value =
            serde_json::from_str(&manifest_to_json(&manifest).unwrap()).unwrap();
        value["extra"] = serde_json::Value::Bool(true);
        assert!(manifest_from_json(&value.to_string()).is_err());

        let bad = BackupManifest {
            version: 1,
            entries: vec![ManifestEntry {
                path: PathBuf::from(""),
                before_sha256: sha256_hex(b"before\n"),
                after_sha256: sha256_hex(b"after\n"),
            }],
        };
        let text = serde_json::to_string(&bad).unwrap();
        assert!(manifest_from_json(&text).is_err());
    }

    #[test]
    fn manifest_write_refuses_an_invalid_manifest() {
        // Serializing validates too: a bad manifest never reaches the backup
        // dir in the first place.
        let bad = BackupManifest {
            version: 2,
            entries: vec![],
        };
        assert!(manifest_to_json(&bad).is_err());
    }

    #[test]
    fn plan_parser_quarantines_a_block_missing_its_end_fence() {
        let plan = format!(
            "### change /tmp/example/repo/AGENTS.md\nsha-before: {}\n--- before\na\n--- after\nb\n",
            sha256_hex(b"a\n")
        );
        let parsed = parse_plan(&plan).unwrap();
        assert!(parsed.applicable.is_empty());
        assert_eq!(parsed.proposal_only.len(), 1);
        assert_eq!(parsed.proposal_only[0].line, 1);
    }

    #[test]
    fn plan_parser_keeps_parsing_after_a_bad_block() {
        // One bad block quarantines itself; the good block after it still
        // applies, so a single defect does not void the whole plan.
        let good_before = "ok\n";
        let plan = format!(
            "### change /tmp/example/repo/BAD.md\nsha-before: nope\n--- before\nx\n--- after\ny\n--- end\n### change /tmp/example/repo/AGENTS.md\nsha-before: {}\n--- before\n{good_before}--- after\nbetter\n--- end\n",
            sha256_hex(good_before.as_bytes())
        );
        let parsed = parse_plan(&plan).unwrap();
        assert_eq!(parsed.applicable.len(), 1);
        assert_eq!(parsed.proposal_only.len(), 1);
    }

    #[test]
    fn plan_parser_at_exact_budget_parses() {
        // At the cap the text still parses; one byte more refuses.
        let filler = "x".repeat(PLAN_PARSE_MAX_BYTES);
        assert!(parse_plan(&filler).is_ok());
    }

    #[test]
    fn plan_parser_quarantines_a_near_miss_change_header() {
        // A header that intends a block but misses the exact spelling
        // (`### Change`, stray leading whitespace, no path at all) must not
        // vanish silently: it quarantines with a reason, so an advisor's
        // near-miss output is visible instead of an empty plan with no trace.
        let body = format!(
            "sha-before: {}\n--- before\nold\n--- after\nnew\n--- end\n",
            sha256_hex(b"old\n")
        );
        for header in [
            "### Change /tmp/example/repo/AGENTS.md",
            "  ### change /tmp/example/repo/AGENTS.md",
            "###change /tmp/example/repo/AGENTS.md",
            "### change",
        ] {
            let parsed = parse_plan(&format!("{header}\n{body}")).unwrap();
            assert!(parsed.applicable.is_empty(), "{header}");
            assert_eq!(parsed.proposal_only.len(), 1, "{header}");
            assert!(
                parsed.proposal_only[0].reason.contains("### change"),
                "{header}: {}",
                parsed.proposal_only[0].reason
            );
        }
    }

    #[test]
    fn plan_parser_quarantines_fence_whitespace_variants_loudly() {
        // Fence lines are matched exactly, and a variant (`--- before ` with a
        // trailing space) quarantines the block with the fence reason — never
        // a silent skip that would read as an empty plan.
        let header = format!(
            "### change /tmp/example/repo/AGENTS.md\nsha-before: {}\n",
            sha256_hex(b"old\n")
        );
        let parsed = parse_plan(&format!(
            "{header}--- before \nold\n--- after\nnew\n--- end\n"
        ))
        .unwrap();
        assert!(parsed.applicable.is_empty());
        assert_eq!(parsed.proposal_only.len(), 1);
        assert!(
            parsed.proposal_only[0].reason.contains("fence"),
            "{}",
            parsed.proposal_only[0].reason
        );
    }

    #[test]
    fn diff_of_identical_text_is_all_same() {
        let lines = diff_lines("a\nb\n", "a\nb\n");
        assert!(lines.iter().all(|line| line.kind == DiffKind::Same));
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn diff_of_empty_before_is_all_add() {
        let lines = diff_lines("", "a\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].kind, DiffKind::Add);
    }

    #[test]
    fn diff_past_the_cell_budget_falls_back_to_whole_file() {
        // 2000 x 2000 cells exceed the budget: every old line deletes and
        // every new line adds, with no LCS table allocated.
        let before = "a\n".repeat(2000);
        let after = "b\n".repeat(2000);
        let lines = diff_lines(&before, &after);
        assert_eq!(lines.len(), 4000);
        assert!(
            lines
                .iter()
                .take(2000)
                .all(|line| line.kind == DiffKind::Del)
        );
        assert!(
            lines
                .iter()
                .skip(2000)
                .all(|line| line.kind == DiffKind::Add)
        );
    }
}
