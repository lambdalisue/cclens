//! Slice 4 Task 1 (RED): safety-boundary tests for the optimize workflow's
//! pure safety core (`core::optimize_apply`).
//!
//! These tests pin the deny/allow decisions with synthetic fixtures only (temp
//! dirs, no real homes, no tokens). They were written before the module
//! existed, so they failed to compile first (RED); the pure core then made
//! them pass (GREEN). HTTP status mapping (`403` / `409`) and file-writing
//! transactions belong to later tasks; what is pinned here is the decision
//! logic those layers must call.

use std::path::{Path, PathBuf};

use saniwalens::core::optimize_apply::{
    AllowRoots, BackupManifest, ChangeProposal, ManifestEntry, ParsedPlan, PlanParseError,
    check_rollback, check_toctou, diff_lines, is_allowed_path, manifest_from_json,
    manifest_to_json, parse_plan, require_mutable, sha256_hex,
};

mod common;
use common::ScratchDir;

/// A synthetic global config root plus one synthetic project root, both under
/// a scratch dir so no real home path appears in any fixture.
struct Fixture {
    _scratch: ScratchDir,
    global: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let scratch = ScratchDir::new("saniwalens-optimize-safety", tag);
        let global = scratch.join("home").join(".claude");
        let project = scratch.join("work").join("repo");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        Self {
            _scratch: scratch,
            global,
            project,
        }
    }

    fn roots(&self) -> AllowRoots {
        AllowRoots {
            global: vec![self.global.clone()],
            projects: vec![self.project.clone()],
        }
    }
}

#[test]
fn absolute_path_outside_every_root_is_denied() {
    // A request naming a file far outside the configured roots is denied, and
    // the decision carries no file content.
    let fix = Fixture::new("outside-absolute");
    let roots = fix.roots();
    let outside = fix._scratch.join("elsewhere").join("authorized_keys");
    assert!(!is_allowed_path(&outside, &roots));
    assert!(!is_allowed_path(Path::new("/etc/hosts"), &roots));
}

#[test]
fn dotdot_traversal_that_escapes_a_root_is_denied() {
    // `..` segments that climb out of the project root do not stay allowed
    // just because they were spelled under it.
    let fix = Fixture::new("dotdot");
    let roots = fix.roots();
    let escaped = fix.project.join("..").join("..").join("etc-hosts-standin");
    assert!(!is_allowed_path(&escaped, &roots));
}

#[test]
fn real_file_directly_under_the_global_root_is_allowed() {
    // The global config root itself is writable: a real file in it passes.
    let fix = Fixture::new("global-ok");
    let target = fix.global.join("settings.json");
    std::fs::write(&target, "{}").unwrap();
    assert!(is_allowed_path(&target, &fix.roots()));
}

#[test]
fn project_config_files_are_allowed_but_plain_sources_are_not() {
    // Only the known config file names under a project root pass; an
    // adjacent source file does not.
    let fix = Fixture::new("project-names");
    let roots = fix.roots();
    for name in [
        "CLAUDE.md",
        "AGENTS.md",
        ".kilorules",
        "kilo.json",
        "opencode.json",
    ] {
        assert!(
            is_allowed_path(&fix.project.join(name), &roots),
            "{name} is a known project config file"
        );
    }
    assert!(is_allowed_path(
        &fix.project.join(".claude").join("settings.json"),
        &roots
    ));
    assert!(is_allowed_path(
        &fix.project.join(".opencode").join("agent.md"),
        &roots
    ));
    assert!(!is_allowed_path(
        &fix.project.join("src").join("main.rs"),
        &roots
    ));
}

#[cfg(unix)]
#[test]
fn symlink_pointing_outside_the_root_is_denied() {
    // A link seated inside the global root but resolving outside it reads as
    // outside: the check follows the link before comparing.
    let fix = Fixture::new("link-escape");
    let outside = fix._scratch.join("outside-secret");
    std::fs::write(&outside, "outside").unwrap();
    let link = fix.global.join("settings.json");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(!is_allowed_path(&link, &fix.roots()));
}

#[cfg(unix)]
#[test]
fn symlink_pointing_inside_the_root_stays_allowed() {
    // A link whose target is also under the global root is still inside.
    let fix = Fixture::new("link-inside");
    let target = fix.global.join("real.json");
    std::fs::write(&target, "{}").unwrap();
    let link = fix.global.join("linked.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(is_allowed_path(&link, &fix.roots()));
}

#[test]
fn sha256_matches_the_published_vector() {
    // The dependency-free digest must agree with the standard test vector:
    // `SHA-256("abc")` starts `ba7816bf`.
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(sha256_hex(b"").len(), 64);
}

#[test]
fn toctou_check_reports_the_mismatching_path_without_file_content() {
    // A file changed by one byte since the preview is reported by path; the
    // error value carries paths only, never bodies.
    let before = b"line one\nline two\n";
    let mut after = before.to_vec();
    after[0] = b'L';
    let expected = sha256_hex(before);
    let mismatches = check_toctou(&[(
        PathBuf::from("/tmp/example/repo/AGENTS.md"),
        expected,
        after.as_slice(),
    )]);
    assert_eq!(mismatches.len(), 1);
    assert_eq!(mismatches[0], PathBuf::from("/tmp/example/repo/AGENTS.md"));
    let rendered = format!("{mismatches:?}");
    assert!(
        !rendered.contains("line two"),
        "mismatch reports must not echo file bodies: {rendered}"
    );
}

#[test]
fn toctou_check_passes_unchanged_files() {
    let body = b"same\n";
    let mismatches = check_toctou(&[(
        PathBuf::from("/tmp/example/repo/CLAUDE.md"),
        sha256_hex(body),
        body.as_slice(),
    )]);
    assert!(mismatches.is_empty());
}

#[test]
fn frozen_mode_refuses_mutation() {
    // The pure frozen gate both states refuse and permit, so the API layer's
    // `409` has one predicate to call.
    assert!(require_mutable(true).is_err());
    assert!(require_mutable(false).is_ok());
}

#[test]
fn rollback_check_distinguishes_applied_from_externally_modified() {
    // Restore proceeds only while the current bytes still match the recorded
    // post-apply hash; an external edit after apply refuses.
    let before = b"before\n";
    let after = b"after\n";
    let entry = ManifestEntry {
        path: PathBuf::from("/tmp/example/repo/AGENTS.md"),
        before_sha256: sha256_hex(before),
        after_sha256: sha256_hex(after),
    };
    assert!(matches!(
        check_rollback(&entry, after),
        saniwalens::core::optimize_apply::RollbackCheck::ReadyToRestore
    ));
    assert!(matches!(
        check_rollback(&entry, b"someone else edited\n"),
        saniwalens::core::optimize_apply::RollbackCheck::RefuseExternallyModified
    ));
}

#[test]
fn manifest_round_trip_preserves_entries() {
    let manifest = BackupManifest {
        version: 1,
        entries: vec![ManifestEntry {
            path: PathBuf::from("/tmp/example/repo/AGENTS.md"),
            before_sha256: sha256_hex(b"before\n"),
            after_sha256: sha256_hex(b"after\n"),
        }],
    };
    let text = manifest_to_json(&manifest).unwrap();
    assert_eq!(manifest_from_json(&text).unwrap(), manifest);
}

#[test]
fn manifest_rejects_tampered_and_incomplete_text() {
    // A flipped hash, an unknown version, and a missing field each fail the
    // parse instead of loading a manifest that misdescribes the backup.
    let mut manifest = BackupManifest {
        version: 1,
        entries: vec![ManifestEntry {
            path: PathBuf::from("/tmp/example/repo/AGENTS.md"),
            before_sha256: sha256_hex(b"before\n"),
            after_sha256: sha256_hex(b"after\n"),
        }],
    };
    let mut tampered: serde_json::Value =
        serde_json::from_str(&manifest_to_json(&manifest).unwrap()).unwrap();
    tampered["entries"][0]["after_sha256"] = serde_json::Value::String("not-a-hash".into());
    assert!(manifest_from_json(&tampered.to_string()).is_err());

    manifest.version = 99;
    // Craft the stored text without the write guard: the read side must still
    // refuse the unknown version.
    let stored = serde_json::to_string(&manifest).unwrap();
    assert!(manifest_from_json(&stored).is_err());

    assert!(manifest_from_json(r#"{"version":1}"#).is_err());
    assert!(manifest_from_json("not json at all").is_err());
}

fn valid_block(path: &str, before: &str, after: &str) -> String {
    format!(
        "### change {path}\nsha-before: {}\n--- before\n{before}--- after\n{after}--- end\n",
        sha256_hex(before.as_bytes())
    )
}

#[test]
fn plan_parser_accepts_a_well_formed_block() {
    let plan = valid_block("/tmp/example/repo/AGENTS.md", "a\n", "b\n");
    let parsed: ParsedPlan = parse_plan(&plan).unwrap();
    assert_eq!(parsed.applicable.len(), 1);
    assert!(parsed.proposal_only.is_empty());
    let change: &ChangeProposal = &parsed.applicable[0];
    assert_eq!(change.after_text, "b\n");
}

#[test]
fn plan_parser_quarantines_malformed_blocks_as_proposal_only() {
    // A block with a bad checksum line is never auto-applied: it lands in
    // `proposal_only` with a reason naming the path and line, not the body.
    let bad = "### change /tmp/example/repo/AGENTS.md\nsha-before: not-a-hash\n--- before\na\n--- after\nb\n--- end\n";
    let parsed = parse_plan(bad).unwrap();
    assert!(parsed.applicable.is_empty());
    assert_eq!(parsed.proposal_only.len(), 1);
    let rendered = format!("{:?}", parsed.proposal_only[0]);
    assert!(
        rendered.contains("/tmp/example/repo/AGENTS.md"),
        "{rendered}"
    );

    // Free prose with no blocks parses to an empty plan, not an error.
    let parsed = parse_plan("Consider slimming always-on rules.\n").unwrap();
    assert!(parsed.applicable.is_empty());
    assert!(parsed.proposal_only.is_empty());
}

#[test]
fn plan_parser_rejects_text_over_the_byte_budget() {
    // Over-budget input fails whole-parse: a cut plan must never half-apply.
    let big = "x".repeat(64 * 1024 + 1);
    let err = parse_plan(&big).unwrap_err();
    assert!(
        matches!(err, PlanParseError::OverBudget { .. }),
        "over-budget input fails with OverBudget: {err:?}"
    );
}

#[test]
fn diff_marks_added_removed_and_kept_lines() {
    let lines = diff_lines("a\nb\nc\n", "a\nB\nc\nd\n");
    let kinds: Vec<(&str, &str)> = lines
        .iter()
        .map(|line| {
            (
                match line.kind {
                    saniwalens::core::optimize_apply::DiffKind::Same => "same",
                    saniwalens::core::optimize_apply::DiffKind::Add => "add",
                    saniwalens::core::optimize_apply::DiffKind::Del => "del",
                },
                line.text.as_str(),
            )
        })
        .collect();
    assert!(kinds.contains(&("same", "a\n")));
    assert!(kinds.contains(&("del", "b\n")));
    assert!(kinds.contains(&("add", "B\n")));
    assert!(kinds.contains(&("add", "d\n")));
}

// ---- PBI 2026-11-30-16: applying never replaces a symlink ----
//
// The decision level allows a link seated inside a root (pinned by
// `symlink_pointing_inside_the_root_stays_allowed` above — that check follows
// the link before comparing, and reading through it is fine). The write level
// is different: the apply's atomic write is a same-dir rename, and a rename
// replaces the link *path itself* with a plain file, silently unwinding
// stow-style dotfiles management. These tests pin the write-time refusal.
// Unix-gated: creating symlinks needs privileges on Windows.
#[cfg(unix)]
mod symlink_write_safety {
    use std::path::{Path, PathBuf};

    use saniwalens::core::optimize_apply::sha256_hex;
    use saniwalens::web::optimize_transact::{
        ApplyError, PendingWrite, apply_selected, dry_run_apply,
    };

    use crate::Fixture;

    /// The decision fixture plus a scratch backups root handed to the
    /// transaction layer. The backups dir is deliberately not created here:
    /// a refusal must not create anything, so `!backups.exists()` is the
    /// zero-disk-change assertion.
    struct Transact {
        fix: Fixture,
        backups: PathBuf,
    }

    impl Transact {
        fn new(tag: &str) -> Self {
            let fix = Fixture::new(tag);
            let backups = fix._scratch.join("backups");
            Self { fix, backups }
        }
    }

    fn write_item(path: &Path, expected: &str, body: &str) -> PendingWrite {
        PendingWrite {
            path: path.to_path_buf(),
            expected_sha256: sha256_hex(expected.as_bytes()),
            new_body: Some(body.as_bytes().to_vec()),
        }
    }

    #[test]
    fn applying_over_an_internal_symlink_is_refused_and_touches_nothing() {
        // Scenario: the default behavior refuses explicitly; the link stays a
        // link, its referent keeps its bytes, and no backup generation — not
        // even the backups root — is created.
        let t = Transact::new("link-refused");
        let real = t.fix.global.join("real.json");
        std::fs::write(&real, "before\n").unwrap();
        let link = t.fix.global.join("opencode.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = apply_selected(
            &t.backups,
            &t.fix.roots(),
            &[write_item(&link, "before\n", "after\n")],
            false,
        )
        .unwrap_err();
        match &err {
            ApplyError::SymlinkTarget(paths) => assert_eq!(paths, std::slice::from_ref(&link)),
            other => panic!("expected the symlink refusal, got {other:?}"),
        }
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link is still a link"
        );
        assert_eq!(
            std::fs::read(&real).unwrap(),
            b"before\n",
            "the referent is unchanged"
        );
        assert!(
            !t.backups.exists(),
            "a refusal creates neither a generation nor the backups root"
        );
    }

    #[test]
    fn the_dry_run_refuses_a_symlink_target_the_same_way() {
        // The dry-run runs the shared ladder, so the preview refuses before
        // the user ever clicks apply for real.
        let t = Transact::new("link-dryrun");
        let real = t.fix.global.join("real.json");
        std::fs::write(&real, "before\n").unwrap();
        let link = t.fix.global.join("opencode.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = dry_run_apply(
            &t.fix.roots(),
            &[write_item(&link, "before\n", "after\n")],
            false,
        )
        .unwrap_err();
        assert!(
            matches!(err, ApplyError::SymlinkTarget(_)),
            "the dry-run refuses by the same kind: {err:?}"
        );
    }

    #[test]
    fn a_regular_file_applies_after_a_symlink_refusal() {
        // Scenario: the same session's recovery path — remove the link, put
        // a real file in its place, and the existing apply flow works
        // unchanged. The refusal never locked anything in.
        let t = Transact::new("link-recovery");
        let real = t.fix.global.join("real.json");
        std::fs::write(&real, "before\n").unwrap();
        let link = t.fix.global.join("opencode.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let items = vec![write_item(&link, "before\n", "after\n")];
        assert!(
            apply_selected(&t.backups, &t.fix.roots(), &items, false).is_err(),
            "the link target refuses first"
        );

        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "before\n").unwrap();
        let outcome = apply_selected(&t.backups, &t.fix.roots(), &items, false).unwrap();
        assert_eq!(outcome.applied, vec![link.clone()]);
        assert_eq!(std::fs::read(&link).unwrap(), b"after\n");
    }

    #[test]
    fn the_refusal_names_the_next_step() {
        // Scenario: the guidance tells the user what to do — remove the link
        // (keeping the real file) and apply to it, or apply by hand — so the
        // refusal is actionable, not a dead end.
        let t = Transact::new("link-guidance");
        let real = t.fix.global.join("real.json");
        std::fs::write(&real, "before\n").unwrap();
        let link = t.fix.global.join("opencode.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = apply_selected(
            &t.backups,
            &t.fix.roots(),
            &[write_item(&link, "before\n", "after\n")],
            false,
        )
        .unwrap_err();
        let rendered = err.to_string();
        assert!(rendered.contains(&link.display().to_string()), "{rendered}");
        assert!(
            rendered.contains("remove the link") && rendered.contains("by hand"),
            "the guidance names the next step: {rendered}"
        );
    }
}
