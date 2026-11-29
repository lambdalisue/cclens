//! The tool's own config file: `$XDG_CONFIG_HOME/saniwalens/config.toml`
//! (or `~/.config/saniwalens/config.toml`).
//!
//! The file is optional — without it every invocation behaves exactly as
//! before. When present it supplies defaults the flags override: a default
//! harness, a default store, and named profiles `--profile` selects.
//! Resolution is pure over the loaded file so it is unit-testable; reading
//! the file from disk is a thin shell around it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

/// The whole file. Every field is optional.
#[derive(Debug, Default, Deserialize)]
pub struct FileConfig {
    /// Used when neither `--harness` nor a profile supplies one.
    #[serde(default)]
    pub default_harness: Option<String>,
    /// The advisor's output language (`en` | `ja`), overridden by
    /// `--language`. A top-level item like `default_harness` — profiles never
    /// carry it.
    #[serde(default)]
    pub language: Option<String>,
    /// Used when neither `--db` nor a profile supplies one. A relative path
    /// resolves against the directory holding the config file, never the
    /// current working directory.
    #[serde(default)]
    pub db: Option<PathBuf>,
    /// Named presets `--profile` selects.
    #[serde(default)]
    pub profiles: HashMap<String, ProfileConfig>,
}

/// One named profile. Every field is optional; an absent field falls through
/// to the top-level default, then to the builtin.
#[derive(Debug, Default, Deserialize, PartialEq)]
pub struct ProfileConfig {
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub db: Option<PathBuf>,
}

/// What the flags plus the file resolve to. `harness` stays the raw string so
/// the caller feeds it through the same parse — and the same error wording —
/// as an explicit `--harness`. `db` is absolute by the time it leaves here.
#[derive(Debug, Default, PartialEq)]
pub struct ResolvedConfig {
    pub harness: Option<String>,
    pub db: Option<PathBuf>,
}

/// Merge one invocation's inputs, strongest first: explicit flags, the named
/// profile, the file's top-level defaults, then nothing (the caller falls
/// back to the builtins). A relative `db` joins the directory holding the
/// config file, never the current working directory.
pub fn resolve(
    cli_harness: Option<&str>,
    cli_profile: Option<&str>,
    cli_db: Option<&Path>,
    file: Option<&FileConfig>,
    config_dir: Option<&Path>,
) -> Result<ResolvedConfig> {
    let profile = match (cli_profile, file) {
        (Some(name), Some(file)) => Some(
            file.profiles
                .get(name)
                .with_context(|| unknown_profile(name, &file.profiles))?,
        ),
        (Some(name), None) => anyhow::bail!("unknown --profile '{name}' (no config file)"),
        _ => None,
    };
    let harness = cli_harness
        .map(str::to_string)
        .or_else(|| profile.and_then(|p| p.harness.clone()))
        .or_else(|| file.and_then(|f| f.default_harness.clone()));
    let db = match (
        cli_db,
        profile.and_then(|p| p.db.as_deref()),
        file.and_then(|f| f.db.as_deref()),
    ) {
        // An explicit `--db` is taken as is, even when relative.
        (Some(p), _, _) => Some(p.to_path_buf()),
        // The file's own entries rebase onto the config directory. The None
        // dir arm is unreachable in practice (a file entry implies a file was
        // read, which implies its directory); it keeps the path untouched
        // rather than inventing a base.
        (None, Some(p), _) | (None, None, Some(p)) => Some(match (p.is_absolute(), config_dir) {
            (true, _) => p.to_path_buf(),
            (false, Some(dir)) => dir.join(p),
            (false, None) => p.to_path_buf(),
        }),
        (None, None, None) => None,
    };
    Ok(ResolvedConfig { harness, db })
}

/// Merge one invocation's language, strongest first: the explicit `--language`
/// flag, then the file's top-level default, then nothing (the caller falls
/// back to English). The same strongest-first shape as [`resolve`], minus the
/// profile layer — `language` is a top-level item only (PBI 2026-11-10-07),
/// so a profile never supplies it but also never blocks the file default.
pub fn resolve_language(cli_language: Option<&str>, file: Option<&FileConfig>) -> Option<String> {
    cli_language
        .map(str::to_string)
        .or_else(|| file.and_then(|f| f.language.clone()))
}

fn unknown_profile(name: &str, profiles: &HashMap<String, ProfileConfig>) -> String {
    let mut names: Vec<&str> = profiles.keys().map(String::as_str).collect();
    names.sort_unstable();
    if names.is_empty() {
        format!("unknown --profile '{name}' (no profiles defined)")
    } else {
        format!(
            "unknown --profile '{name}' (available: {})",
            names.join(", ")
        )
    }
}

fn parse(content: &str, source: &str) -> Result<FileConfig> {
    toml::from_str(content).with_context(|| format!("parse {source}"))
}

/// Read the tool's own config file. A missing file is not an error — it means
/// "behave exactly as before" — but anything else wrong with it is.
pub fn load(path: &Path) -> Result<Option<FileConfig>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e).with_context(|| format!("read {}", path.display()));
        }
    };
    parse(&content, &path.display().to_string()).map(Some)
}

/// Profile names are TOML bare keys and path-safe segments: ASCII
/// alphanumerics plus `-` and `_` only.
pub fn profile_name_is_valid(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The comment line a freshly created config starts with. Both save paths
/// write it only when creating a new file; an existing config is never
/// touched outside its target key line.
pub(crate) const CONFIG_HEADER: &str = "# saniwalens defaults (written by the guided TUI).";

/// Where `upsert_toml_line` looks for the key, and where it puts the line
/// when the key is missing. The save paths share one line-editing
/// skeleton and differ only in these two decisions, kept explicit at the
/// call site.
#[derive(Debug, Clone)]
pub(crate) enum InsertStrategy {
    /// Top-level key (`default_harness`, `language`): the line matches only
    /// before the first table header, and a missing line is inserted there —
    /// before the first `[table]`, or at EOF for a table-less config.
    BeforeFirstTable,
    /// Section key (`harness` under `[profiles.<name>]`): the line matches
    /// only inside the section whose header path equals `path`, and a
    /// missing line is inserted at that section's end (before the next
    /// table header, or at EOF). A section that never appears is appended
    /// at EOF as `[{path}]` after one blank line (none on an empty config).
    SectionEnd { path: String },
}

/// Line-based TOML upsert shared by every config save path (the guided TUI
/// and `saniwalens web` use the same implementation): replace the
/// first line matching `key_matches` inside the strategy's region with
/// `line`, otherwise insert `line` at the strategy's position. Everything
/// else — comments, blank lines, other sections, header spelling — is
/// preserved verbatim, so re-saving an unchanged value leaves the file
/// byte-identical, line endings included: the output keeps the file's
/// majority line ending (`dominant_eol`) and its trailing-newline presence,
/// so a CRLF or newline-less config is never rewritten. No Serialize
/// round-trip: `FileConfig` is Deserialize-only, and a rewrite would eat the
/// user's comments.
///
/// A same-named table spelled in a form the section matcher cannot align
/// (array-of-tables or exotic spellings) refuses the append with a stderr
/// warning instead of writing invalid TOML. The warning is plain text: the
/// TUI's styled wrapper renders identically when stderr is not a terminal
/// (pipes, captures, tests), so shared callers stay byte-identical there.
pub(crate) fn upsert_toml_line(
    existing: Option<&str>,
    fresh_file: String,
    line: String,
    key_matches: impl Fn(&str) -> bool,
    strategy: InsertStrategy,
) -> String {
    let Some(text) = existing else {
        return fresh_file;
    };
    // The endings the re-render keeps: the file's own majority ending and
    // whether it ended with a newline at all (`lines()` strips both, so the
    // information must be captured before the scan).
    let eol = dominant_eol(text);
    let trailing_newline = text.ends_with('\n');
    let mut out: Vec<String> = Vec::new();
    let mut done = false;
    // Whether a line was inserted rather than replaced: an insertion is new
    // content, and it always ends up newline-terminated.
    let mut inserted = false;
    // Whether the scan sits in the region the key may live in: outside
    // every table (`BeforeFirstTable`) or inside the target section
    // (`SectionEnd`).
    let mut in_region = matches!(strategy, InsertStrategy::BeforeFirstTable);
    // Where a `SectionEnd` insert lands once the target section closes;
    // the `BeforeFirstTable` insert is resolved after the scan instead.
    let mut insert_at: Option<usize> = None;
    for raw in text.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with('[') {
            // A table header closes the target section, so a missing key
            // line belongs right before it.
            if in_region && !done && matches!(strategy, InsertStrategy::SectionEnd { .. }) {
                insert_at = Some(out.len());
                done = true;
            }
            in_region = match &strategy {
                InsertStrategy::BeforeFirstTable => false,
                InsertStrategy::SectionEnd { path } => {
                    table_header(raw).is_some_and(|table| table == path.as_str())
                }
            };
        }
        let is_target = !done && in_region && key_matches(trimmed);
        out.push(if is_target {
            line.clone()
        } else {
            raw.to_string()
        });
        done = done || is_target;
    }
    // The target section running to EOF closes there: the same "end of
    // section" insert as the header-closed case in the loop.
    if in_region && !done && matches!(strategy, InsertStrategy::SectionEnd { .. }) {
        insert_at = Some(out.len());
        done = true;
    }
    if !done {
        match strategy {
            InsertStrategy::BeforeFirstTable => {
                let pos = out
                    .iter()
                    .position(|l| l.trim_start().starts_with('['))
                    .unwrap_or(out.len());
                out.insert(pos, line);
                inserted = true;
            }
            InsertStrategy::SectionEnd { path } => {
                if out.iter().any(|l| starts_same_named_table(l, &path)) {
                    // A same-named table starts somewhere the section
                    // matcher could not align (array-of-tables form,
                    // exotic spellings). Appending `[{path}]` would define
                    // the table twice — invalid TOML that breaks every
                    // later startup's config parse — so refuse the append
                    // and say so instead of corrupting the file.
                    eprintln!(
                        "config already defines [{path}]; not appending a duplicate — edit the section by hand"
                    );
                } else {
                    if !out.is_empty() {
                        out.push(String::new());
                    }
                    out.push(format!("[{path}]"));
                    out.push(line);
                    inserted = true;
                }
            }
        }
    } else if let Some(pos) = insert_at {
        out.insert(pos, line);
        inserted = true;
    }
    let mut rendered = out.join(eol);
    if inserted || trailing_newline {
        rendered.push_str(eol);
    }
    rendered
}

/// The line ending a re-render keeps: the file's majority ending, counted
/// over the whole text (a `\r\n` is one ending). A tie — and an ending-free
/// text — normalizes to LF, the tool's own convention, so a mixed file
/// normalizes to its majority side. That boundary is the documented rule:
/// byte-for-byte preservation applies to unchanged saves of uniform files.
fn dominant_eol(text: &str) -> &'static str {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    if crlf > lf { "\r\n" } else { "\n" }
}

/// A `[table]` header's dotted path, tolerant of the legal spellings a
/// hand-edited config may carry: inner whitespace (`[ profiles.work ]`),
/// whitespace around the dots (`[profiles . work]`), a trailing comment
/// (`[profiles.work] # note`), and trailing whitespace. Array-of-tables
/// (`[[x]]`), an empty inner, and unterminated lines are not headers: they
/// still close an open section but never match one.
///
/// The scanner reads from `[` to the first `]` and ignores the rest of the
/// line. This leans on a premise this tool's headers always satisfy: no
/// string literal can appear inside the bracket span (bare dotted keys
/// only), so a `#` after `]` is always a comment. A `#` inside a key
/// line's value is untouched — only header lines are inspected here.
pub(crate) fn table_header(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix('[')?;
    let close = rest.find(']')?;
    let inner = &rest[..close];
    if inner.starts_with('[') {
        return None;
    }
    let name = inner
        .split('.')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(".");
    if name.is_empty() {
        return None;
    }
    Some(name)
}

/// Whether `line` starts a table named `path` under a lenient reading:
/// whitespace anywhere inside the brackets or around the dots, and the
/// array-of-tables `[[path]]` form. Only the append guard uses this — an
/// exact `table_header` match always routes through in-section
/// replacement, so a line reaching the guard is a header spelling the
/// matcher cannot align. Quoting deliberately does not normalize
/// (`["a.b"]` is a quoted root key, a different table from `[a.b]`).
fn starts_same_named_table(line: &str, path: &str) -> bool {
    let Some(rest) = line.trim_start().strip_prefix('[') else {
        return false;
    };
    let rest = rest.strip_prefix('[').unwrap_or(rest);
    let Some(close) = rest.find(']') else {
        return false;
    };
    let name = rest[..close]
        .split('.')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(".");
    name == path
}

/// Whether a trimmed line sets `key` (`key = ...`, any spacing). The
/// key-match predicate every save path hands to `upsert_toml_line`.
fn is_key_line(trimmed: &str, key: &str) -> bool {
    trimmed.starts_with(key) && trimmed[key.len()..].trim_start().starts_with('=')
}

/// New file text with `default_harness` set. Line-based edit: everything else
/// (comments, profiles, blank lines) is preserved verbatim — see
/// `upsert_toml_line` for the shared contract.
pub(crate) fn render_default_harness(existing: Option<&str>, harness: &str) -> String {
    let line = format!("default_harness = \"{harness}\"");
    upsert_toml_line(
        existing,
        format!("{CONFIG_HEADER}\n{line}\n"),
        line,
        |trimmed| is_key_line(trimmed, "default_harness"),
        InsertStrategy::BeforeFirstTable,
    )
}

/// New file text with top-level `language` set. Same line-preserving
/// contract as `render_default_harness`: the guided TUI never wrote this
/// key, but the Web GUI persists the header language toggle through it.
pub(crate) fn render_language(existing: Option<&str>, language: &str) -> String {
    let line = format!("language = \"{language}\"");
    upsert_toml_line(
        existing,
        format!("{CONFIG_HEADER}\n{line}\n"),
        line,
        |trimmed| is_key_line(trimmed, "language"),
        InsertStrategy::BeforeFirstTable,
    )
}

/// New file text with `[profiles.<name>]` carrying `harness`. Same
/// line-preserving contract as `render_default_harness`.
pub(crate) fn render_profile(existing: Option<&str>, name: &str, harness: &str) -> String {
    let line = format!("harness = \"{harness}\"");
    upsert_toml_line(
        existing,
        format!("{CONFIG_HEADER}\n[profiles.{name}]\n{line}\n"),
        line,
        |trimmed| is_key_line(trimmed, "harness"),
        InsertStrategy::SectionEnd {
            path: format!("profiles.{name}"),
        },
    )
}

/// The bytes this process last saved — or last observed while refusing — per
/// config path: the baseline the next save compares the disk against, so a
/// cross-process write is refused instead of silently clobbered. First-save
/// false negatives (no baseline yet) are the accepted gap, documented in the
/// spec; in-process saves serialize on `save_lock` instead.
fn last_saved() -> &'static std::sync::Mutex<HashMap<PathBuf, Vec<u8>>> {
    static LAST: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, Vec<u8>>>> =
        std::sync::OnceLock::new();
    LAST.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// The in-process save serialization: two overlapping saves in one process
/// hold this lock for their whole write, so a rename never interleaves with
/// another save's read-check-write. Cross-process races are the baseline
/// check's business (`last_saved`).
fn save_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

/// Exclusive `0600` creation for the save's temp file: `create_new` (a
/// pre-created or pre-planted path fails instead of capturing whatever is
/// there) with owner-only permissions on unix. The same procedure as
/// `write_private_file` (`deliver.rs`) and the apply layer's backup copies;
/// those helpers live above this layer, so the few lines repeat here.
fn write_private_file(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(text.as_bytes())?;
    Ok(())
}

/// Atomically replace `path` with `text`: create parents, write to a
/// pid-unique sibling temp file created exclusively at `0600`, chmod the
/// temp to the existing file's mode (a first creation stays `0600` — there
/// is nothing to inherit), then rename into place — so a mid-write kill
/// leaves either the old or the new config, never a truncation, and a save
/// never widens or narrows the user's permissions. A crash leaves the unique
/// `.toml.tmp` sibling behind (deliberate residue, self-evident on next run;
/// unique names never collide across processes).
///
/// Three saves safety nets sit around the rename: a symlink at the config
/// path refuses (the rename would replace the link with a plain file, and a
/// planted link must not capture the write); the process serializes saves on
/// one lock; and the disk is compared against the bytes this process last
/// saved, refusing with an explicit conflict when another writer changed the
/// file — the observed bytes become the new baseline, so the caller's retry
/// (whose fresh read includes the external change) is a merge. An absent
/// file proceeds: a save recreates, and there is nothing on disk to clobber.
pub(crate) fn write_config_file_atomically(path: &Path, text: &str) -> Result<()> {
    let _serial = save_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        anyhow::bail!(
            "refusing to save {}: it is a symlink; remove the link (keeping the real file) and save again, or edit it by hand",
            path.display()
        );
    }
    let baseline = last_saved()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let current = std::fs::read(path).ok();
    if let (Some(expected), Some(bytes)) = (baseline.get(path), current.as_deref())
        && bytes != expected
    {
        // Adopt what was observed: the refusing save records the other
        // writer's bytes, so the retry after the caller's fresh read
        // compares clean and merges instead of refusing forever.
        drop(baseline);
        last_saved()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_path_buf(), bytes.to_vec());
        anyhow::bail!(
            "refusing to save {}: it changed since this process last saved it; re-run the save to merge",
            path.display()
        );
    }
    drop(baseline);
    // The mode the renamed file must carry: the existing file's own, or the
    // `0600` the temp was created with when nothing exists yet.
    #[cfg(unix)]
    let inherited_mode = std::fs::metadata(path).ok().map(|meta| {
        use std::os::unix::fs::PermissionsExt;

        meta.permissions().mode() & 0o7777
    });
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sibling = format!("{}.{}.{}.toml.tmp", std::process::id(), nanos, seq);
    let tmp = path.with_extension(sibling);
    write_private_file(&tmp, text)?;
    #[cfg(unix)]
    if let Some(mode) = inherited_mode {
        fs_set_mode(&tmp, mode)?;
    }
    // Unix rename replaces atomically, so no remove-first window exists in
    // which a crash would leave no config at all. Windows rename cannot
    // replace, so the remove stays there (documented platform gap).
    #[cfg(windows)]
    let _ = std::fs::remove_file(path);
    std::fs::rename(&tmp, path)?;
    last_saved()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.to_path_buf(), text.as_bytes().to_vec());
    Ok(())
}

/// `fs::set_permissions` with a mode number, so the chmod site reads like
/// the create-with-mode site above.
#[cfg(unix)]
fn fs_set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(test)]
fn load_str(content: &str) -> Result<FileConfig> {
    parse(content, "test")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn example_dir() -> PathBuf {
        PathBuf::from("/tmp/example/config/saniwalens")
    }

    fn file_with_profile() -> FileConfig {
        toml::from_str(
            r#"
default_harness = "kilocode"

[profiles.work]
harness = "claude"
db = "work.db"
"#,
        )
        .unwrap()
    }

    #[test]
    fn default_harness_applies_without_flags() {
        let resolved = resolve(
            None,
            None,
            None,
            Some(&file_with_profile()),
            Some(&example_dir()),
        )
        .unwrap();
        assert_eq!(resolved.harness.as_deref(), Some("kilocode"));
    }

    #[test]
    fn profile_selects_harness_and_config_relative_db() {
        let resolved = resolve(
            None,
            Some("work"),
            None,
            Some(&file_with_profile()),
            Some(&example_dir()),
        )
        .unwrap();
        assert_eq!(resolved.harness.as_deref(), Some("claude"));
        assert_eq!(resolved.db, Some(example_dir().join("work.db")));
    }

    #[test]
    fn explicit_flags_beat_everything() {
        let resolved = resolve(
            Some("opencode"),
            Some("work"),
            Some(Path::new("/tmp/explicit.db")),
            Some(&file_with_profile()),
            Some(&example_dir()),
        )
        .unwrap();
        assert_eq!(resolved.harness.as_deref(), Some("opencode"));
        assert_eq!(resolved.db, Some(PathBuf::from("/tmp/explicit.db")));
    }

    #[test]
    fn absolute_db_in_file_is_taken_as_is() {
        // Absolute on every OS: `/tmp/...` is not absolute on Windows, so a
        // spelled-out fixture would be treated as relative and rebased.
        let abs = std::env::temp_dir().join("saniwalens-abs.db");
        let file: FileConfig =
            toml::from_str(&format!("db = {:?}", abs.to_str().unwrap())).unwrap();
        let resolved = resolve(None, None, None, Some(&file), Some(&example_dir())).unwrap();
        assert_eq!(resolved.db, Some(abs));
    }

    #[test]
    fn tilde_db_is_not_expanded() {
        // `~` is data, not a home reference: it joins the config directory
        // like any other relative path instead of expanding.
        let file: FileConfig = toml::from_str(r#"db = "~/.x.db""#).unwrap();
        let resolved = resolve(None, None, None, Some(&file), Some(&example_dir())).unwrap();
        assert_eq!(resolved.db, Some(example_dir().join("~/.x.db")));
    }

    #[test]
    fn explicit_relative_db_stays_cwd_relative() {
        // An explicit `--db` is taken as is, even when relative — only the
        // file's own entries rebase onto the config directory.
        let resolved = resolve(
            None,
            Some("work"),
            Some(Path::new("relative.db")),
            Some(&file_with_profile()),
            Some(&example_dir()),
        )
        .unwrap();
        assert_eq!(resolved.db, Some(PathBuf::from("relative.db")));
    }

    #[test]
    fn profile_without_any_file_is_an_error() {
        let err = resolve(None, Some("work"), None, None, Some(&example_dir())).unwrap_err();
        assert!(format!("{err:#}").contains("no config file"));
    }

    #[test]
    fn unknown_profile_names_the_available_ones() {
        let err = resolve(
            None,
            Some("play"),
            None,
            Some(&file_with_profile()),
            Some(&example_dir()),
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("play"), "{msg}");
        assert!(msg.contains("work"), "{msg}");
    }

    #[test]
    fn broken_toml_is_an_error_not_a_fallback() {
        assert!(load_str("default_harness = = ==").is_err());
    }

    #[test]
    fn unknown_keys_are_ignored_for_forward_compatibility() {
        let file =
            load_str("future_key = true\n[profiles.work]\nharness = \"claude\"\nnew_thing = 1")
                .unwrap();
        assert_eq!(file.default_harness, None);
        assert_eq!(
            file.profiles["work"],
            ProfileConfig {
                harness: Some("claude".to_string()),
                db: None,
            }
        );
    }

    #[test]
    fn no_file_means_no_resolution() {
        let resolved = resolve(None, None, None, None, Some(&example_dir())).unwrap();
        assert_eq!(resolved.harness, None);
        assert_eq!(resolved.db, None);
    }

    #[test]
    fn language_flag_beats_the_file() {
        let file: FileConfig = toml::from_str("language = \"ja\"").unwrap();
        assert_eq!(
            resolve_language(Some("en"), Some(&file)),
            Some("en".to_string())
        );
    }

    #[test]
    fn language_falls_back_to_the_file_top_level() {
        let file: FileConfig = toml::from_str("language = \"ja\"").unwrap();
        assert_eq!(resolve_language(None, Some(&file)), Some("ja".to_string()));
    }

    #[test]
    fn language_unset_means_no_resolution() {
        let file: FileConfig = toml::from_str("default_harness = \"claude\"").unwrap();
        assert_eq!(resolve_language(None, Some(&file)), None);
        assert_eq!(resolve_language(None, None), None);
    }

    #[test]
    fn language_sits_beside_default_harness_at_the_top_level() {
        // PBI 2026-11-10-07: `language` is a top-level item like
        // `default_harness` — never inside a profile.
        let file: FileConfig =
            toml::from_str("language = \"ja\"\n[profiles.work]\nharness = \"claude\"").unwrap();
        assert_eq!(file.language.as_deref(), Some("ja"));
        assert_eq!(resolve_language(None, Some(&file)), Some("ja".to_string()));
    }

    // ---- PBI 2026-11-30-17: the save keeps endings, permissions, and
    // concurrent edits intact ----

    #[test]
    fn an_unchanged_crlf_save_stays_byte_identical() {
        // BDD: a config with CRLF endings and comments survives an unchanged
        // save byte for byte — the "byte-identical" promise cannot be
        // LF-only. The lines() scan used to strip every `\r` and rejoin with
        // `\n`, silently rewriting the whole file.
        let text = "default_harness = \"claude\"\r\n# a comment\r\n\r\n[profiles.work]\r\nharness = \"claude\"\r\n";
        assert_eq!(render_default_harness(Some(text), "claude"), text);
    }

    #[test]
    fn an_unchanged_save_without_a_trailing_newline_stays_byte_identical() {
        // Same contract for the trailing newline: the join used to append one
        // unconditionally.
        let text = "default_harness = \"claude\"";
        assert_eq!(render_default_harness(Some(text), "claude"), text);
    }

    #[test]
    fn a_change_keeps_the_file_s_dominant_eol() {
        // Editing a CRLF file renders every line ending CRLF — the other
        // lines' endings are the user's, not the renderer's.
        let text = "default_harness = \"claude\"\r\n[profiles.work]\r\nharness = \"claude\"\r\n";
        let out = render_default_harness(Some(text), "kilocode");
        assert_eq!(
            out.matches("\r\n").count(),
            out.matches('\n').count(),
            "every newline is a CRLF: {out:?}"
        );
        assert!(out.contains("default_harness = \"kilocode\"\r\n"));
        assert!(out.ends_with("\r\n"));
    }

    #[test]
    fn a_mixed_file_normalizes_to_its_majority_eol() {
        // The documented boundary: a mixed file normalizes to its majority
        // side, and a tie falls to LF (the tool's own convention).
        let crlf_majority = "a = 1\r\nb = 2\r\nc = 3\n";
        let out = render_language(Some(crlf_majority), "ja");
        assert_eq!(
            out.matches("\r\n").count(),
            out.matches('\n').count(),
            "CRLF majority normalizes to CRLF: {out:?}"
        );
        let lf_majority = "a = 1\nb = 2\nc = 3\r\n";
        let out = render_language(Some(lf_majority), "ja");
        assert_eq!(
            out.matches("\r\n").count(),
            0,
            "LF majority normalizes to LF: {out:?}"
        );
    }

    struct SaveFixture {
        _scratch: crate::scratch::ScratchDir,
        path: PathBuf,
    }

    impl SaveFixture {
        fn new(tag: &str) -> Self {
            let scratch = crate::scratch::ScratchDir::new("saniwalens-config-save", tag);
            let path = scratch
                .join("config")
                .join("saniwalens")
                .join("config.toml");
            Self {
                _scratch: scratch,
                path,
            }
        }

        #[cfg(unix)]
        fn mode(&self) -> u32 {
            use std::os::unix::fs::PermissionsExt;

            std::fs::metadata(&self.path).unwrap().permissions().mode() & 0o7777
        }

        fn parent(&self) -> &Path {
            self.path.parent().unwrap()
        }
    }

    #[test]
    fn a_save_keeps_the_file_s_own_mode() {
        // BDD: the owner-only mode a user set is not widened back to the
        // umask default by a save — the mode travels through the temp file
        // and the rename.
        let fix = SaveFixture::new("mode-kept");
        std::fs::create_dir_all(fix.parent()).unwrap();
        std::fs::write(&fix.path, "default_harness = \"claude\"\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&fix.path, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_config_file_atomically(&fix.path, "default_harness = \"kilocode\"\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&fix.path).unwrap(),
            "default_harness = \"kilocode\"\n"
        );
        #[cfg(unix)]
        assert_eq!(fix.mode(), 0o600, "the save preserves the file's mode");
    }

    #[test]
    fn a_save_keeps_a_wider_mode_when_it_was_there() {
        // The rule is "inherit", not "tighten": whatever the user had stands.
        let fix = SaveFixture::new("mode-wide");
        std::fs::create_dir_all(fix.parent()).unwrap();
        std::fs::write(&fix.path, "default_harness = \"claude\"\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&fix.path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_config_file_atomically(&fix.path, "default_harness = \"kilocode\"\n").unwrap();
        #[cfg(unix)]
        assert_eq!(fix.mode(), 0o644, "the save preserves a wider mode too");
    }

    #[test]
    fn a_first_save_creates_the_config_owner_only() {
        // No file yet, so there is no mode to inherit: the convention fixes
        // the first creation at 0600 (spec'd; same as every other save path).
        let fix = SaveFixture::new("mode-first");
        write_config_file_atomically(&fix.path, "language = \"ja\"\n").unwrap();
        #[cfg(unix)]
        assert_eq!(fix.mode(), 0o600, "the first creation is owner-only");
        assert_eq!(
            std::fs::read_to_string(&fix.path).unwrap(),
            "language = \"ja\"\n"
        );
    }

    #[test]
    fn a_successful_save_leaves_no_temp_sibling_behind() {
        let fix = SaveFixture::new("no-residue");
        write_config_file_atomically(&fix.path, "language = \"ja\"\n").unwrap();
        let residue: Vec<String> = std::fs::read_dir(fix.parent())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".toml.tmp"))
            .collect();
        assert!(residue.is_empty(), "no temp residue: {residue:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_save_refuses_to_replace_a_symlink_with_a_plain_file() {
        // BDD: a symlink planted at the config path is neither followed nor
        // replaced — the save refuses, and the link and its referent are
        // exactly as they were. The old plain `fs::write` would have
        // truncated through the link.
        let fix = SaveFixture::new("symlink");
        std::fs::create_dir_all(fix.parent()).unwrap();
        let referent = fix.parent().join("elsewhere.toml");
        std::fs::write(&referent, "seed\n").unwrap();
        std::os::unix::fs::symlink(&referent, &fix.path).unwrap();

        let err = write_config_file_atomically(&fix.path, "language = \"ja\"\n").unwrap_err();
        assert!(format!("{err:#}").contains("symlink"), "{err:#}");
        assert!(
            std::fs::symlink_metadata(&fix.path)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link is still a link"
        );
        assert_eq!(std::fs::read(&referent).unwrap(), b"seed\n");
    }

    #[test]
    fn a_save_after_an_external_edit_refuses_instead_of_clobbering() {
        // BDD: another process wrote after this process's last save — the
        // next save refuses loudly and leaves the disk untouched, instead of
        // silently dropping the other writer's edit. The caller's retry (its
        // re-read includes the external change) merges and succeeds.
        let fix = SaveFixture::new("conflict");
        std::fs::create_dir_all(fix.parent()).unwrap();
        std::fs::write(&fix.path, "language = \"en\"\n").unwrap();
        write_config_file_atomically(&fix.path, "language = \"en\"\n").unwrap();
        let external = "# someone else was here\nlanguage = \"en\"\n";
        std::fs::write(&fix.path, external).unwrap();

        let err = write_config_file_atomically(&fix.path, "language = \"ja\"\n").unwrap_err();
        assert!(format!("{err:#}").contains("changed since"), "{err:#}");
        assert_eq!(
            std::fs::read_to_string(&fix.path).unwrap(),
            external,
            "the refusal leaves the disk exactly as the other writer left it"
        );
        // The merge retry: the render now includes the external line, and the
        // save proceeds.
        write_config_file_atomically(&fix.path, "# someone else was here\nlanguage = \"ja\"\n")
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&fix.path).unwrap(),
            "# someone else was here\nlanguage = \"ja\"\n"
        );
    }

    #[test]
    fn a_save_recreates_a_file_that_was_deleted_outside() {
        // A file deleted since this process's last save has nothing on disk
        // to clobber: the save recreates it (the request's read saw it
        // absent) instead of refusing forever.
        let fix = SaveFixture::new("recreate");
        std::fs::create_dir_all(fix.parent()).unwrap();
        std::fs::write(&fix.path, "language = \"en\"\n").unwrap();
        write_config_file_atomically(&fix.path, "language = \"en\"\n").unwrap();
        std::fs::remove_file(&fix.path).unwrap();
        write_config_file_atomically(&fix.path, "language = \"ja\"\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&fix.path).unwrap(),
            "language = \"ja\"\n"
        );
    }

    #[test]
    fn a_first_save_cannot_detect_a_pre_existing_external_edit() {
        // The spec'd false negative, pinned as intended behavior: this
        // process has never saved the file, so there is no baseline to
        // compare against — the save proceeds (every save path's read is its
        // own fresh observation).
        let fix = SaveFixture::new("no-baseline");
        std::fs::create_dir_all(fix.parent()).unwrap();
        std::fs::write(&fix.path, "# someone else was here\n").unwrap();
        write_config_file_atomically(&fix.path, "language = \"ja\"\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&fix.path).unwrap(),
            "language = \"ja\"\n"
        );
    }

    #[test]
    fn concurrent_saves_serialize_and_land_one_whole_text() {
        // BDD: overlapping saves never interleave — the final file is exactly
        // one of the saved texts (in-process saves hold one lock).
        let fix = SaveFixture::new("concurrent");
        std::fs::create_dir_all(fix.parent()).unwrap();
        let path = fix.path.clone();
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    write_config_file_atomically(&path, &format!("language = \"v{i}\"\n")).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let final_text = std::fs::read_to_string(&path).unwrap();
        assert!(
            (0..4).any(|i| final_text == format!("language = \"v{i}\"\n")),
            "the final file is exactly one saved text: {final_text:?}"
        );
    }
}
