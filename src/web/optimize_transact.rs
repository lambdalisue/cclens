//! Backup-backed selective apply & rollback for the `saniwalens web` optimize
//! workflow (Slice 4, Task 2: step 3 of the PBI's implementation plan).
//!
//! The browser reviews per-file diffs and applies single checked items; this
//! module is the transaction underneath that button. It validates (frozen
//! gate, allowlist, preview checksums), snapshots the pre-apply bytes into a
//! fresh generation under `$XDG_STATE_HOME/saniwalens/backups/`, mutates the
//! targets atomically, and restores them on demand. The HTTP layer (Task 3)
//! maps the typed errors to status codes (`403` for the allowlist refusals,
//! `409` for the checksum/frozen refusals) and resolves the backups root via
//! `cli::handoff::backups_dir`; nothing here knows HTTP.
//!
//! All decisions reuse `core::optimize_apply` and never re-spell it, and all
//! private paths/modes reuse the handoff/delivery helpers, so the safety and
//! privacy rules exist once. Errors carry paths and hashes only: file bodies
//! never travel in a return value.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::deliver::{create_private_dir_all, unique_temp_stem, write_private_file};
use crate::cli::report::Style;
use crate::core::optimize_apply as apply_core;

// ---- Slice 4 Task 2: backup-backed selective apply & rollback ----
//
// The web optimize workflow lets a reviewed plan apply single file changes
// and roll a whole applied generation back. This layer is that transaction:
// validate (frozen gate, allowlist, preview checksums), snapshot the
// pre-apply bytes into a fresh backup generation, mutate the targets
// atomically, and restore them on demand. The HTTP layer (a later task) maps
// the typed errors below to status codes (`403` for [`ApplyError::NotAllowed`]
// / [`RollbackError::NotAllowed`], `409` for the checksum/frozen refusals);
// nothing here knows HTTP.
//
// All decisions reuse `core::optimize_apply` — the allowlist predicate, the
// TOCTOU comparison, the manifest round-trip with validation, the restore
// precondition, the digest — and never re-spell them, so Task 1's tests keep
// pinning the exact semantics this layer enforces. All private paths and
// modes reuse the handoff/delivery helpers (`backups_dir`,
// `create_private_dir_all`, `write_private_file`, `unique_temp_stem`), so the
// `0700`/`0600` rules exist once. Errors carry paths and hashes only: file
// bodies never travel in a return value (pinned by
// `errors_carry_paths_never_bodies` below).

/// The manifest file inside every backup generation: the restore record
/// `rollback_generation` validates before touching a target.
const MANIFEST_FILE: &str = "manifest.json";

/// The backup-copy file holding one entry's pre-apply bytes: the `index`-th
/// manifest entry (request order) reads `generation.join(backup_copy_name(index))`.
/// The index coupling is why duplicate targets are refused — two entries for
/// one path would fork the restore.
fn backup_copy_name(index: usize) -> String {
    format!("{index:04}.bak")
}

/// One file mutation the apply transaction performs: the target, the
/// preview-time SHA-256 its current bytes must still have, and the new bytes
/// — or `None` to delete the file (the PBI's "unused skill removal" case).
/// Bodies travel here, on the way in; never in errors or logs.
#[derive(Debug)]
pub struct PendingWrite {
    pub path: PathBuf,
    pub expected_sha256: String,
    pub new_body: Option<Vec<u8>>,
}

/// What a successful apply leaves behind: the backup generation dir holding
/// the pre-apply bytes plus the manifest, and the touched paths in request
/// order. The generation outlives the call — `rollback_generation` restores
/// from it, and `cleanup` prunes it — so it is returned, not guarded.
#[derive(Debug)]
pub struct ApplyOutcome {
    pub generation: PathBuf,
    pub applied: Vec<PathBuf>,
}

/// Why an apply refused or failed. Paths and an OS detail at most — never
/// file bodies. The HTTP layer maps `NotAllowed` to `403` and the checksum /
/// frozen refusals to `409`; `WriteFailed` / `RollbackFailed` name the path
/// that stopped the batch.
#[derive(Debug)]
pub enum ApplyError {
    /// Mutations are disabled (the frozen gate): refusing before anything.
    Frozen,
    /// One or more targets fall outside the allowlist: refusing the whole
    /// batch before any read or write.
    NotAllowed(Vec<PathBuf>),
    /// One or more preview checksums no longer match: refusing the whole
    /// batch before any write.
    ChangedSincePreview(Vec<PathBuf>),
    /// One path named twice: refusing, since two entries would fork the
    /// backup copies and the restore.
    DuplicateTarget(PathBuf),
    /// A target that is missing or unreadable at apply time: fail closed
    /// before any write.
    Unreadable(PathBuf),
    /// The backup generation or its manifest could not be written: nothing
    /// was mutated yet.
    BackupFailed { path: PathBuf, detail: String },
    /// The manifest this layer built failed its own validation: a bug, since
    /// entries are constructed canonical — surfacing it instead of writing
    /// targets onto an unrestorable generation.
    ManifestInvalid(String),
    /// A mid-apply write failed after the already-applied items were rolled
    /// back to their pre-apply bytes.
    WriteFailed { path: PathBuf, detail: String },
    /// A mid-apply write failed and the auto-rollback of an earlier item
    /// failed too: the named path may hold a half-applied batch, and the
    /// generation's manifest still describes the pre-apply bytes.
    RollbackFailed { path: PathBuf, detail: String },
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Frozen => write!(f, "mutations are disabled (frozen mode): refusing to apply"),
            Self::NotAllowed(paths) => write!(
                f,
                "refusing to apply: {} path(s) fall outside the allowed config roots: {}",
                paths.len(),
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::ChangedSincePreview(paths) => write!(
                f,
                "refusing to apply: {} file(s) changed since the preview: {}",
                paths.len(),
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::DuplicateTarget(path) => write!(
                f,
                "refusing to apply: {} is named twice in one batch",
                path.display()
            ),
            Self::Unreadable(path) => write!(
                f,
                "refusing to apply: {} cannot be read, so its preview cannot be verified",
                path.display()
            ),
            Self::BackupFailed { path, detail } => write!(
                f,
                "refusing to apply: the backup at {} could not be written ({detail}); nothing was changed",
                path.display()
            ),
            Self::ManifestInvalid(detail) => write!(
                f,
                "refusing to apply: the backup manifest failed validation ({detail}); nothing was changed"
            ),
            Self::WriteFailed { path, detail } => write!(
                f,
                "the write to {} failed ({detail}); the already-applied items were rolled back",
                path.display()
            ),
            Self::RollbackFailed { path, detail } => write!(
                f,
                "the write failed and rolling back {} failed too ({detail}); the batch may be half-applied",
                path.display()
            ),
        }
    }
}

impl std::error::Error for ApplyError {}

/// Why a rollback refused or failed. Paths and a detail at most — never file
/// bodies. `ExternallyModified` without the confirm flag maps to HTTP `409`;
/// `NotAllowed` to `403`; `Frozen` to `409`.
#[derive(Debug)]
pub enum RollbackError {
    /// Mutations are disabled (the frozen gate): refusing before anything.
    Frozen,
    /// No backup generation at the given path.
    GenerationMissing(PathBuf),
    /// The manifest is missing, unreadable, or fails validation (unknown
    /// version, unknown field, malformed hash): refusing to restore from a
    /// record that misdescribes the backup.
    ManifestInvalid(String),
    /// A manifest entry's backup copy is missing from the generation.
    BackupMissing(PathBuf),
    /// A manifest entry names a path outside the allowlist: refusing before
    /// restoring anything.
    NotAllowed(PathBuf),
    /// One or more current files no longer match their recorded post-apply
    /// state (edited, deleted, or recreated after the apply): refusing
    /// without the confirm flag so the restore cannot silently discard
    /// someone else's bytes.
    ExternallyModified(Vec<PathBuf>),
    /// A restore write itself failed: earlier entries in the same generation
    /// may already be restored.
    RestoreFailed { path: PathBuf, detail: String },
}

impl std::fmt::Display for RollbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Frozen => write!(
                f,
                "mutations are disabled (frozen mode): refusing to roll back"
            ),
            Self::GenerationMissing(path) => {
                write!(f, "no backup generation at {}", path.display())
            }
            Self::ManifestInvalid(detail) => write!(
                f,
                "the backup manifest is missing or invalid ({detail}): refusing to restore"
            ),
            Self::BackupMissing(path) => write!(
                f,
                "the backup copy for {} is missing from its generation: refusing to restore",
                path.display()
            ),
            Self::NotAllowed(path) => write!(
                f,
                "refusing to restore: {} falls outside the allowed config roots",
                path.display()
            ),
            Self::ExternallyModified(paths) => write!(
                f,
                "refusing to restore: {} file(s) changed since the apply (pass the confirm flag to restore over them): {}",
                paths.len(),
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::RestoreFailed { path, detail } => {
                write!(f, "restoring {} failed ({detail})", path.display())
            }
        }
    }
}

impl std::error::Error for RollbackError {}

/// `write_private_file` (`deliver.rs`) for bytes: exclusive creation
/// (`create_new`, so a pre-created path fails instead of capturing whatever
/// is there) with `0600` on unix. The string half lives in `deliver`; this
/// one exists because backup copies are raw pre-apply bytes, not UTF-8 text.
fn write_private_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(bytes)?;
    Ok(())
}

/// Ownership of an apply temp file, modeled on `BriefingFile` (`deliver.rs`):
/// dropping it removes the temp file, so a failed rename never leaks one
/// beside the target. A successful rename disarms it first (the path is gone
/// by then, so the removal would be a silent no-op either way).
struct TempFile {
    path: Option<PathBuf>,
}

impl TempFile {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        // Best-effort like the briefing guard: the run is over, so a removal
        // failure warns instead of failing — but unlike `let _ = remove_file`
        // it is never swallowed.
        if let Some(path) = self.path.take()
            && let Err(err) = fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "{}",
                Style::stderr().warn(&format!(
                    "warning: could not remove apply temp file {} ({err})",
                    path.display()
                ))
            );
        }
    }
}

/// A fresh backup generation dir under `backups_root`: `<backups_root>/`
/// stays `0700` (`create_private_dir_all`), and the generation itself is
/// created `0700` the same way. The name carries the clock nanos plus the
/// pid/sequence stem, so two applies never share a generation (exclusive
/// creation of the manifest would otherwise collide on the second).
fn create_generation_dir(backups_root: &Path) -> std::io::Result<PathBuf> {
    create_private_dir_all(backups_root)?;
    let stem = unique_temp_stem();
    let generation = backups_root.join(format!("apply-{:x}-{}-{}", stem.nanos, stem.pid, stem.seq));
    create_private_dir_all(&generation)?;
    Ok(generation)
}

/// The unix mode bits of `path`, masked to the permission half; `0600`
/// elsewhere, where modes are the directory's business, not the file's
/// (`write_private_file` documents why).
#[cfg(unix)]
fn file_mode(path: &Path) -> std::io::Result<u32> {
    use std::os::unix::fs::PermissionsExt;

    Ok(fs::metadata(path)?.permissions().mode() & 0o7777)
}

/// Overwrite `path` with `bytes` atomically, leaving it with `mode`: write a
/// fresh `0600` temp file in the same directory (so the rename never crosses
/// filesystems), chmod it, then rename over the target. The temp file is
/// guard-owned, so a failed rename removes it instead of leaking it.
fn atomic_write_with_mode(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = unique_temp_stem();
    let tmp = parent.join(format!(
        ".saniwalens-tmp-{}-{:x}-{}.tmp",
        stem.pid, stem.nanos, stem.seq
    ));
    let mut guard = TempFile::new(tmp.clone());
    write_private_bytes(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    fs::rename(&tmp, path)?;
    guard.disarm();
    Ok(())
}

/// [`atomic_write_with_mode`] keeping the target's own current mode, so a
/// replace never widens or narrows what is already there.
fn atomic_write_preserving_mode(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    let mode = file_mode(path)?;
    #[cfg(not(unix))]
    let mode = 0o600;
    atomic_write_with_mode(path, bytes, mode)
}

/// Apply the selected `items` with a backup generation, refusing the whole
/// batch before writing anything when the frozen gate, the allowlist, the
/// preview checksums, or the duplicate-target check says no. On success every
/// target is replaced atomically (same-dir temp file plus rename, mode kept)
/// or deleted, and the returned [`ApplyOutcome`] names the generation
/// `rollback_generation` restores from. On a mid-apply write failure the
/// already-applied items are restored from their pre-apply bytes first, so a
/// 2-item batch whose 2nd write fails leaves the 1st byte-identical.
pub fn apply_selected(
    backups_root: &Path,
    roots: &apply_core::AllowRoots,
    items: &[PendingWrite],
    frozen: bool,
) -> Result<ApplyOutcome, ApplyError> {
    apply_core::require_mutable(frozen).map_err(|_| ApplyError::Frozen)?;
    // Two entries for one path would fork the backup copies the restore is
    // indexed by: refuse before anything is read or written.
    {
        let mut seen = HashSet::new();
        for item in items {
            if !seen.insert(&item.path) {
                return Err(ApplyError::DuplicateTarget(item.path.clone()));
            }
        }
    }
    // The allowlist is re-decided here, at apply time — not delegated to the
    // caller — so a path that escaped between preview and apply still
    // refuses. One outsider refuses the whole batch before any read or write.
    let denied: Vec<PathBuf> = items
        .iter()
        .filter(|item| !apply_core::is_allowed_path(&item.path, roots))
        .map(|item| item.path.clone())
        .collect();
    if !denied.is_empty() {
        return Err(ApplyError::NotAllowed(denied));
    }
    // Read every target before writing any: a missing or unreadable target
    // fails the batch closed while the filesystem is still untouched.
    let mut originals: Vec<(Vec<u8>, u32)> = Vec::with_capacity(items.len());
    for item in items {
        let bytes = fs::read(&item.path).map_err(|_| ApplyError::Unreadable(item.path.clone()))?;
        #[cfg(unix)]
        let mode = file_mode(&item.path).map_err(|_| ApplyError::Unreadable(item.path.clone()))?;
        #[cfg(not(unix))]
        let mode = 0o600;
        originals.push((bytes, mode));
    }
    // TOCTOU, re-validated immediately before the backup: the preview bytes
    // must still match, or nothing is written. Paths only — bodies never
    // travel in the refusal.
    let preview: Vec<(PathBuf, String, &[u8])> = items
        .iter()
        .zip(originals.iter())
        .map(|(item, (bytes, _))| {
            (
                item.path.clone(),
                item.expected_sha256.clone(),
                bytes.as_slice(),
            )
        })
        .collect();
    let changed = apply_core::check_toctou(&preview);
    if !changed.is_empty() {
        return Err(ApplyError::ChangedSincePreview(changed));
    }
    // Snapshot first: the pre-apply bytes and the manifest land in a fresh
    // private generation before any target is mutated, so even a crash past
    // this point leaves a restorable record. A deletion's post-apply state is
    // "no bytes", recorded as the empty digest; the bytes themselves always
    // survive in the backup copy.
    let empty_hash = apply_core::sha256_hex(b"");
    let generation =
        create_generation_dir(backups_root).map_err(|err| ApplyError::BackupFailed {
            path: backups_root.to_path_buf(),
            detail: err.to_string(),
        })?;
    let mut entries = Vec::with_capacity(items.len());
    for (index, (item, (original, _))) in items.iter().zip(originals.iter()).enumerate() {
        let copy_path = generation.join(backup_copy_name(index));
        write_private_bytes(&copy_path, original).map_err(|err| ApplyError::BackupFailed {
            path: copy_path.clone(),
            detail: err.to_string(),
        })?;
        entries.push(apply_core::ManifestEntry {
            path: item.path.clone(),
            before_sha256: apply_core::sha256_hex(original),
            after_sha256: match &item.new_body {
                Some(bytes) => apply_core::sha256_hex(bytes),
                None => empty_hash.clone(),
            },
        });
    }
    let manifest = apply_core::BackupManifest {
        version: 1,
        entries,
    };
    let manifest_text = apply_core::manifest_to_json(&manifest)
        .map_err(|err| ApplyError::ManifestInvalid(err.to_string()))?;
    write_private_file(&generation.join(MANIFEST_FILE), &manifest_text).map_err(|err| {
        ApplyError::BackupFailed {
            path: generation.join(MANIFEST_FILE),
            detail: err.to_string(),
        }
    })?;
    // Mutate, in order. A failure rolls the already-applied prefix back from
    // the pre-apply bytes (reverse order, original modes) before the error
    // leaves, so the batch is all-or-nothing to the caller.
    for (index, item) in items.iter().enumerate() {
        let step = match &item.new_body {
            Some(bytes) => atomic_write_with_mode(&item.path, bytes, originals[index].1),
            None => fs::remove_file(&item.path),
        };
        if let Err(err) = step {
            for (done_item, (done_bytes, done_mode)) in
                items[..index].iter().zip(originals[..index].iter()).rev()
            {
                if let Err(rollback_err) =
                    atomic_write_with_mode(&done_item.path, done_bytes, *done_mode)
                {
                    return Err(ApplyError::RollbackFailed {
                        path: done_item.path.clone(),
                        detail: rollback_err.to_string(),
                    });
                }
            }
            return Err(ApplyError::WriteFailed {
                path: item.path.clone(),
                detail: err.to_string(),
            });
        }
    }
    Ok(ApplyOutcome {
        generation,
        applied: items.iter().map(|item| item.path.clone()).collect(),
    })
}

/// Restore every file in the backup `generation` to its pre-apply bytes:
/// validate the manifest (unknown version, unknown field, malformed hash all
/// refuse), re-check the allowlist boundary, then refuse without `confirm_external`
/// when any current file no longer matches its recorded post-apply state —
/// edited, deleted, or recreated after the apply — so the restore cannot
/// silently discard someone else's bytes. With `confirm_external` the restore
/// proceeds anyway. A deletion entry (no post-apply bytes) recreates its path
/// from the backup copy when the path is still absent. Returns the restored
/// paths in manifest order. The generation itself is kept: `cleanup` prunes
/// it, like plans.
pub fn rollback_generation(
    generation: &Path,
    roots: &apply_core::AllowRoots,
    confirm_external: bool,
    frozen: bool,
) -> Result<Vec<PathBuf>, RollbackError> {
    apply_core::require_mutable(frozen).map_err(|_| RollbackError::Frozen)?;
    if !generation.is_dir() {
        return Err(RollbackError::GenerationMissing(generation.to_path_buf()));
    }
    let text = fs::read_to_string(generation.join(MANIFEST_FILE)).map_err(|err| {
        RollbackError::ManifestInvalid(format!("the manifest cannot be read: {err}"))
    })?;
    let manifest = apply_core::manifest_from_json(&text)
        .map_err(|err| RollbackError::ManifestInvalid(err.to_string()))?;
    // The boundary is re-decided at restore time, like at apply time: a
    // manifest naming an outsider restores nothing.
    for entry in &manifest.entries {
        if !apply_core::is_allowed_path(&entry.path, roots) {
            return Err(RollbackError::NotAllowed(entry.path.clone()));
        }
    }
    // Every backup copy must be present before anything is restored: a
    // half-recorded generation refuses instead of half-restoring.
    let mut copies: Vec<Vec<u8>> = Vec::with_capacity(manifest.entries.len());
    for (index, entry) in manifest.entries.iter().enumerate() {
        match fs::read(generation.join(backup_copy_name(index))) {
            Ok(copy) => copies.push(copy),
            Err(_) => return Err(RollbackError::BackupMissing(entry.path.clone())),
        }
    }
    // The external-edit gate, over every entry before any restore: a present
    // file must still hash to its recorded post-apply state, and an absent
    // path is ours only when the apply left no bytes behind (a deletion or an
    // empty write). Collecting every offender first keeps the refusal
    // all-or-nothing.
    let empty_hash = apply_core::sha256_hex(b"");
    let mut current_of: Vec<Option<Vec<u8>>> = Vec::with_capacity(manifest.entries.len());
    let mut modified: Vec<PathBuf> = Vec::new();
    for entry in &manifest.entries {
        let current = fs::read(&entry.path).ok();
        let ours = match &current {
            Some(bytes) => {
                apply_core::check_rollback(entry, bytes)
                    == apply_core::RollbackCheck::ReadyToRestore
            }
            None => entry.after_sha256 == empty_hash,
        };
        if !ours {
            modified.push(entry.path.clone());
        }
        current_of.push(current);
    }
    if !modified.is_empty() && !confirm_external {
        return Err(RollbackError::ExternallyModified(modified));
    }
    // Restore: a present target is replaced atomically keeping its own
    // current mode; an absent one is recreated `0600` (modes are not part of
    // the manifest schema, and private is the safe default for a re-creation).
    let mut restored = Vec::with_capacity(manifest.entries.len());
    for ((entry, copy), current) in manifest
        .entries
        .iter()
        .zip(copies.iter())
        .zip(current_of.iter())
    {
        let step = match current {
            Some(_) => atomic_write_preserving_mode(&entry.path, copy),
            None => write_private_bytes(&entry.path, copy),
        };
        if let Err(err) = step {
            return Err(RollbackError::RestoreFailed {
                path: entry.path.clone(),
                detail: err.to_string(),
            });
        }
        restored.push(entry.path.clone());
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::ScratchDir;
    // ---- Slice 4 Task 2: transaction tests ----
    //
    // The contract was written before the implementation (RED: missing
    // `PendingWrite`, `apply_selected`, `rollback_generation`), then kept as
    // the guard suite. Every test uses synthetic
    // fixtures only — scratch config roots and a scratch state home, never a
    // real home — and every refusal asserts the filesystem is unchanged, so a
    // removed guard fails here instead of shipping a silent write.

    /// A synthetic global config root plus one synthetic project root, both
    /// under a scratch dir, with a scratch backups home beside them. Mirrors
    /// the `Fixture` in `tests/web_optimize_safety.rs` (the same shape the
    /// pure core's tests pin), extended with the state-home side the
    /// transaction layer owns.
    struct TransactFixture {
        scratch: ScratchDir,
        global: PathBuf,
        project: PathBuf,
        backups: PathBuf,
    }

    impl TransactFixture {
        fn new(tag: &str) -> Self {
            let scratch = ScratchDir::new("saniwalens-apply-transact", tag);
            let global = scratch.join("home").join(".claude");
            let project = scratch.join("work").join("repo");
            let backups = scratch.join("state").join("saniwalens").join("backups");
            std::fs::create_dir_all(&global).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            Self {
                scratch,
                global,
                project,
                backups,
            }
        }

        fn roots(&self) -> apply_core::AllowRoots {
            apply_core::AllowRoots {
                global: vec![self.global.clone()],
                projects: vec![self.project.clone()],
            }
        }
    }

    /// A modify item for `path` with the preview hash read from its current
    /// bytes — the honest preview, so only the intended guard can refuse it.
    fn write_item(path: &Path, new_body: &str) -> PendingWrite {
        let current = fs::read(path).unwrap();
        PendingWrite {
            path: path.to_path_buf(),
            expected_sha256: apply_core::sha256_hex(&current),
            new_body: Some(new_body.as_bytes().to_vec()),
        }
    }

    /// A delete item for `path`, previewed against its current bytes.
    fn delete_item(path: &Path) -> PendingWrite {
        let current = fs::read(path).unwrap();
        PendingWrite {
            path: path.to_path_buf(),
            expected_sha256: apply_core::sha256_hex(&current),
            new_body: None,
        }
    }

    /// The unix mode bits of `path`, masked to the permission half.
    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn apply_writes_only_the_selected_item_and_backs_it_up() {
        // BDD: 2-item plan, item A checked: A updates, B is byte-identical,
        // and the generation holds A's original bytes plus a manifest naming
        // the before/after hashes.
        let fix = TransactFixture::new("select");
        let a = fix.global.join("settings.json");
        let b = fix.project.join("AGENTS.md");
        fs::write(&a, "before-a\n").unwrap();
        fs::write(&b, "before-b\n").unwrap();

        let outcome = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "after-a\n")],
            false,
        )
        .expect("the selected apply succeeds");

        assert_eq!(outcome.applied, vec![a.clone()]);
        assert_eq!(fs::read(&a).unwrap(), b"after-a\n");
        assert_eq!(
            fs::read(&b).unwrap(),
            b"before-b\n",
            "the unchecked item stays byte-identical"
        );
        assert!(outcome.generation.starts_with(&fix.backups));
        let manifest = apply_core::manifest_from_json(
            &fs::read_to_string(outcome.generation.join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.entries.len(), 1);
        assert_eq!(manifest.entries[0].path, a);
        assert_eq!(
            manifest.entries[0].before_sha256,
            apply_core::sha256_hex(b"before-a\n")
        );
        assert_eq!(
            manifest.entries[0].after_sha256,
            apply_core::sha256_hex(b"after-a\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn backup_artifacts_are_born_private() {
        // PBI: plans//backups/ are always 0700/0600. A world-readable backup
        // of config secrets is the leak this pins.
        let fix = TransactFixture::new("modes");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before-a\n").unwrap();

        let outcome = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "after-a\n")],
            false,
        )
        .expect("the apply succeeds");

        assert_eq!(mode_of(&outcome.generation), 0o700);
        assert_eq!(mode_of(&outcome.generation.join("manifest.json")), 0o600);
        assert_eq!(mode_of(&outcome.generation.join("0000.bak")), 0o600);
    }

    #[test]
    fn apply_refuses_a_path_outside_the_allowlist_without_touching_anything() {
        // BDD: an outsider in the batch refuses the whole apply before any
        // read or write — the inside item stays, and the outsider is never
        // created. Removing the allowlist re-check lets the inside write
        // land, so this fails without the guard.
        let fix = TransactFixture::new("allowlist");
        let inside = fix.global.join("settings.json");
        fs::write(&inside, "before\n").unwrap();
        let outside = fix.scratch.join("elsewhere").join("authorized_keys");

        let err = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[
                write_item(&inside, "after\n"),
                PendingWrite {
                    path: outside.clone(),
                    expected_sha256: apply_core::sha256_hex(b""),
                    new_body: Some(b"pwned\n".to_vec()),
                },
            ],
            false,
        )
        .unwrap_err();

        assert!(
            matches!(err, ApplyError::NotAllowed(_)),
            "an outsider is a typed allowlist refusal: {err:?}"
        );
        assert_eq!(
            fs::read(&inside).unwrap(),
            b"before\n",
            "the allowed item is not written when the batch is refused"
        );
        assert!(!outside.exists(), "the outsider is never created");
        assert!(
            !fix.backups.exists(),
            "a refused apply leaves no generation behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn apply_refuses_a_symlink_that_escapes_the_root() {
        // The seat is inside but the bytes would land outside: the link
        // itself is the target, and the re-check must deny it.
        let fix = TransactFixture::new("link-escape");
        let secret = fix.scratch.join("outside-secret");
        fs::write(&secret, "secret\n").unwrap();
        let link = fix.global.join("settings.json");
        std::os::unix::fs::symlink(&secret, &link).unwrap();

        let err = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[PendingWrite {
                path: link.clone(),
                expected_sha256: apply_core::sha256_hex(b"secret\n"),
                new_body: Some(b"changed\n".to_vec()),
            }],
            false,
        )
        .unwrap_err();

        assert!(
            matches!(err, ApplyError::NotAllowed(_)),
            "an escaping link is refused: {err:?}"
        );
        assert_eq!(fs::read(&secret).unwrap(), b"secret\n");
    }

    #[test]
    fn apply_refuses_when_a_file_changed_since_the_preview() {
        // BDD (TOCTOU): one changed byte refuses the whole batch and writes
        // nothing. Skipping the re-validation applies cleanly, so this fails
        // without the guard.
        let fix = TransactFixture::new("toctou");
        let a = fix.global.join("settings.json");
        let b = fix.global.join("other.json");
        fs::write(&a, "before-a\n").unwrap();
        fs::write(&b, "before-b\n").unwrap();
        let items = vec![write_item(&a, "after-a\n"), write_item(&b, "after-b\n")];
        fs::write(&b, "tampered-b\n").unwrap();

        let err = apply_selected(&fix.backups, &fix.roots(), &items, false).unwrap_err();

        assert!(
            matches!(err, ApplyError::ChangedSincePreview(_)),
            "a changed file is a typed checksum refusal: {err:?}"
        );
        assert_eq!(fs::read(&a).unwrap(), b"before-a\n");
        assert_eq!(
            fs::read(&b).unwrap(),
            b"tampered-b\n",
            "the refusal writes nothing, not even the unchanged item"
        );
    }

    #[test]
    fn duplicate_targets_are_refused_before_any_write() {
        // Two items naming one path would fork the manifest's backups: fail
        // closed with the path, writing nothing.
        let fix = TransactFixture::new("duplicate");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before\n").unwrap();

        let err = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "first\n"), write_item(&a, "second\n")],
            false,
        )
        .unwrap_err();

        assert!(
            matches!(err, ApplyError::DuplicateTarget(_)),
            "a doubled path is refused: {err:?}"
        );
        assert_eq!(fs::read(&a).unwrap(), b"before\n");
        assert!(!fix.backups.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_second_write_rolls_the_first_one_back() {
        // PBI's required test: 2 items, the 2nd write fails (its directory is
        // read-only, so the same-directory temp file cannot be created), and
        // the already-applied 1st item is restored byte-identical.
        // Removing the auto-rollback leaves "after-a" behind, so this fails
        // without the guard.
        use std::os::unix::fs::PermissionsExt;

        let fix = TransactFixture::new("mid-fail");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before-a\n").unwrap();
        let locked = fix.global.join("locked");
        fs::create_dir_all(&locked).unwrap();
        let b = locked.join("other.json");
        fs::write(&b, "before-b\n").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        struct Restore<'a> {
            path: &'a Path,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                let _ = fs::set_permissions(self.path, fs::Permissions::from_mode(0o755));
            }
        }
        let _restore = Restore { path: &locked };

        let err = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "after-a\n"), write_item(&b, "after-b\n")],
            false,
        )
        .unwrap_err();

        assert!(
            matches!(err, ApplyError::WriteFailed { .. }),
            "the second write fails the apply: {err:?}"
        );
        assert_eq!(
            fs::read(&a).unwrap(),
            b"before-a\n",
            "the first item is rolled back"
        );
        assert_eq!(fs::read(&b).unwrap(), b"before-b\n");
        let names: Vec<String> = fs::read_dir(&locked)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|name| name.contains("saniwalens-tmp")),
            "no temp file leaks beside the target: {names:?}"
        );
    }

    #[test]
    fn apply_then_rollback_round_trips_a_deletion() {
        // PBI: a plan that deletes a file retires the bytes into the
        // generation first, and rollback recreates the path byte-identical.
        let fix = TransactFixture::new("delete");
        let a = fix.project.join("AGENTS.md");
        fs::write(&a, "stale rules\n").unwrap();

        let outcome = apply_selected(&fix.backups, &fix.roots(), &[delete_item(&a)], false)
            .expect("the deletion applies");
        assert!(!a.exists(), "the target is deleted");
        assert_eq!(outcome.applied, vec![a.clone()]);

        let restored = rollback_generation(&outcome.generation, &fix.roots(), false, false)
            .expect("rollback recreates the deleted file");
        assert_eq!(restored, vec![a.clone()]);
        assert_eq!(fs::read(&a).unwrap(), b"stale rules\n");
    }

    #[test]
    fn rollback_refuses_a_recreated_path_without_confirm() {
        // After our deletion, an external empty file at the path is someone
        // else's: refuse without confirm, restore with it.
        let fix = TransactFixture::new("delete-external");
        let a = fix.project.join("AGENTS.md");
        fs::write(&a, "stale rules\n").unwrap();

        let outcome = apply_selected(&fix.backups, &fix.roots(), &[delete_item(&a)], false)
            .expect("the deletion applies");
        fs::write(&a, "someone else\n").unwrap();

        let err = rollback_generation(&outcome.generation, &fix.roots(), false, false).unwrap_err();
        assert!(
            matches!(err, RollbackError::ExternallyModified(_)),
            "the recreated file blocks a confirm-less rollback: {err:?}"
        );
        assert_eq!(fs::read(&a).unwrap(), b"someone else\n");

        rollback_generation(&outcome.generation, &fix.roots(), true, false)
            .expect("confirm restores over the external file");
        assert_eq!(fs::read(&a).unwrap(), b"stale rules\n");
    }

    #[test]
    fn rollback_restores_the_pre_apply_bytes() {
        let fix = TransactFixture::new("rollback");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before\n").unwrap();

        let outcome = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "after\n")],
            false,
        )
        .expect("the apply succeeds");
        assert_eq!(fs::read(&a).unwrap(), b"after\n");

        let restored = rollback_generation(&outcome.generation, &fix.roots(), false, false)
            .expect("the rollback succeeds");
        assert_eq!(restored, vec![a.clone()]);
        assert_eq!(
            fs::read(&a).unwrap(),
            b"before\n",
            "the rollback is byte-complete"
        );
    }

    #[test]
    fn rollback_refuses_an_externally_edited_file_without_confirm() {
        // BDD: post-apply hash mismatch refuses without the confirm flag and
        // restores nothing; with confirm the pre-apply bytes return.
        // Bypassing the hash gate restores over the edit, so this fails
        // without the guard.
        let fix = TransactFixture::new("rollback-external");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before\n").unwrap();

        let outcome = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "after\n")],
            false,
        )
        .expect("the apply succeeds");
        fs::write(&a, "external edit\n").unwrap();

        let err = rollback_generation(&outcome.generation, &fix.roots(), false, false).unwrap_err();
        assert!(
            matches!(err, RollbackError::ExternallyModified(_)),
            "the external edit is a typed refusal: {err:?}"
        );
        assert_eq!(
            fs::read(&a).unwrap(),
            b"external edit\n",
            "the refusal restores nothing"
        );

        rollback_generation(&outcome.generation, &fix.roots(), true, false)
            .expect("confirm restores over the external edit");
        assert_eq!(fs::read(&a).unwrap(), b"before\n");
    }

    #[test]
    fn rollback_rejects_a_tampered_manifest_and_restores_nothing() {
        // A flipped version refuses the parse instead of loading a manifest
        // that misdescribes the backup. Skipping validation restores anyway,
        // so this fails without the guard.
        let fix = TransactFixture::new("tamper");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before\n").unwrap();

        let outcome = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "after\n")],
            false,
        )
        .expect("the apply succeeds");
        fs::write(
            outcome.generation.join("manifest.json"),
            r#"{"version":99,"entries":[]}"#,
        )
        .unwrap();

        let err = rollback_generation(&outcome.generation, &fix.roots(), true, false).unwrap_err();
        assert!(
            matches!(err, RollbackError::ManifestInvalid(_)),
            "the tampered manifest is rejected: {err:?}"
        );
        assert_eq!(
            fs::read(&a).unwrap(),
            b"after\n",
            "a rejected manifest restores nothing"
        );
    }

    #[test]
    fn rollback_refuses_a_path_outside_the_allowlist() {
        // The boundary is re-checked at restore time: a crafted manifest
        // naming an outsider restores nothing. Removing the check creates the
        // file, so this fails without the guard.
        let fix = TransactFixture::new("rollback-allowlist");
        let outside = fix.scratch.join("elsewhere").join("planted.md");
        let generation = create_generation_dir(&fix.backups).unwrap();
        let original = b"planted\n";
        write_private_bytes(&generation.join("0000.bak"), original).unwrap();
        let manifest = apply_core::BackupManifest {
            version: 1,
            entries: vec![apply_core::ManifestEntry {
                path: outside.clone(),
                before_sha256: apply_core::sha256_hex(original),
                after_sha256: apply_core::sha256_hex(original),
            }],
        };
        write_private_file(
            &generation.join("manifest.json"),
            &apply_core::manifest_to_json(&manifest).unwrap(),
        )
        .unwrap();

        let err = rollback_generation(&generation, &fix.roots(), true, false).unwrap_err();

        assert!(
            matches!(err, RollbackError::NotAllowed(_)),
            "an outsider manifest entry is refused: {err:?}"
        );
        assert!(!outside.exists(), "the refusal creates nothing");
    }

    #[test]
    fn frozen_mode_refuses_apply_and_rollback() {
        // The frozen gate is one predicate for every mutation: both entries
        // refuse before touching the filesystem.
        let fix = TransactFixture::new("frozen");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before\n").unwrap();

        let err = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[write_item(&a, "after\n")],
            true,
        )
        .unwrap_err();
        assert!(
            matches!(err, ApplyError::Frozen),
            "a frozen apply refuses: {err:?}"
        );
        assert_eq!(fs::read(&a).unwrap(), b"before\n");

        let err = rollback_generation(&fix.backups.join("no-such-gen"), &fix.roots(), false, true)
            .unwrap_err();
        assert!(
            matches!(err, RollbackError::Frozen),
            "a frozen rollback refuses: {err:?}"
        );
    }

    #[test]
    fn duplicate_and_empty_applies_behave() {
        // An empty selection records an empty generation and writes nothing;
        // two applies never share a generation dir (exclusive creation would
        // otherwise collide on the second manifest).
        let fix = TransactFixture::new("empty");
        let a = fix.global.join("settings.json");
        fs::write(&a, "before\n").unwrap();

        let first = apply_selected(&fix.backups, &fix.roots(), &[], false)
            .expect("an empty apply succeeds");
        assert!(first.applied.is_empty());
        let second = apply_selected(&fix.backups, &fix.roots(), &[], false)
            .expect("a second empty apply succeeds");
        assert_ne!(first.generation, second.generation);
        assert_eq!(fs::read(&a).unwrap(), b"before\n");
    }

    #[test]
    fn errors_carry_paths_never_bodies() {
        // Privacy: secrets ride paths the user chose, but bodies never travel
        // in a return value. Every error below must name its path while the
        // distinctive body marker stays out of every rendering.
        const MARKER: &str = "SUPERSECRET-BODY-zzz";
        let fix = TransactFixture::new("hygiene");
        let a = fix.global.join("settings.json");
        fs::write(&a, format!("alpha {MARKER}\n")).unwrap();
        let item = write_item(&a, "after\n");
        fs::write(&a, format!("tampered {MARKER}\n")).unwrap();

        let err = apply_selected(&fix.backups, &fix.roots(), &[item], false).unwrap_err();
        let rendered = format!("{err} {err:?}");
        assert!(rendered.contains("settings.json"), "{rendered}");
        assert!(!rendered.contains(MARKER), "{rendered}");

        let outside = fix.scratch.join("elsewhere").join("x.md");
        let err = apply_selected(
            &fix.backups,
            &fix.roots(),
            &[PendingWrite {
                path: outside.clone(),
                expected_sha256: apply_core::sha256_hex(b""),
                new_body: Some(format!("evil {MARKER}\n").into_bytes()),
            }],
            false,
        )
        .unwrap_err();
        let rendered = format!("{err} {err:?}");
        assert!(rendered.contains("elsewhere"), "{rendered}");
        assert!(!rendered.contains(MARKER), "{rendered}");
    }
}
