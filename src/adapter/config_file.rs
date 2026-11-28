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
/// byte-identical. No Serialize round-trip: `FileConfig` is
/// Deserialize-only, and a rewrite would eat the user's comments.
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
    let mut out: Vec<String> = Vec::new();
    let mut done = false;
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
                }
            }
        }
    } else if let Some(pos) = insert_at {
        out.insert(pos, line);
    }
    let mut rendered = out.join("\n");
    rendered.push('\n');
    rendered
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

/// Atomically replace `path` with `text`: create parents, write to a
/// pid-unique sibling temp file, then rename into place — so a mid-write
/// kill leaves either the old or the new config, never a truncation.
/// A crash leaves the unique `.toml.tmp` sibling behind (deliberate residue,
/// self-evident on next run; unique names never collide across processes).
/// Mirrors the guided TUI's save helper without its dialog snapshot check
/// (the Web request is itself the fresh read).
pub(crate) fn write_config_file_atomically(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sibling = format!("{}.{}.{}.toml.tmp", std::process::id(), nanos, seq);
    let tmp = path.with_extension(sibling);
    std::fs::write(&tmp, text)?;
    // Unix rename replaces atomically, so no remove-first window exists in
    // which a crash would leave no config at all. Windows rename cannot
    // replace, so the remove stays there (documented platform gap).
    #[cfg(windows)]
    let _ = std::fs::remove_file(path);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
fn load_str(content: &str) -> Result<FileConfig> {
    parse(content, "test")
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
