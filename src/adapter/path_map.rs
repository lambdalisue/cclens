//! Rewrite paths recorded in transcripts — on another machine, in a backup, in
//! a container — to where those files are on this machine (`--map-path`).
//!
//! Transcripts record absolute paths as the recording machine spelled them: a
//! session's `cwd`, the files it loaded, the `@` imports its `CLAUDE.md` names.
//! Once any rule is given, the inputs are not this machine's own, so a recorded
//! path no rule matches is **absent** — never looked up here, where the same
//! spelling names an unrelated file (`docs/specs/config-format.md`).
//!
//! Windows paths are matched with separators, drive letter and case
//! normalized, since Windows itself ignores those differences; POSIX paths are
//! matched as written. `.` and `..` are folded before matching and never climb
//! above the root, so no spelling escapes the rule that matched it.

use std::fs;
use std::path::{Path, PathBuf};

/// How a recorded path is rooted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `/…`
    Posix,
    /// `C:\…`, `\\server\share\…`
    Windows,
    /// `~/…`, the recording machine's home, as written in a `CLAUDE.md` import.
    Home,
}

/// A recorded absolute path split into folded components. For Windows the
/// first component is the drive (`C:`) or the share (`\\server\share`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Recorded {
    kind: Kind,
    parts: Vec<String>,
}

impl Recorded {
    fn parse(path: &str) -> Option<Self> {
        let path = path.strip_prefix(r"\\?\").unwrap_or(path);
        let (kind, head, rest) = if path == "~" || path.starts_with("~/") {
            (Kind::Home, None, &path[1..])
        } else if let Some(rest) = path.strip_prefix(r"\\") {
            // UNC: the share is the root; a path that names no share is no path.
            let mut segments = rest.splitn(3, ['\\', '/']);
            let (server, share) = (segments.next()?, segments.next()?);
            if server.is_empty() || share.is_empty() {
                return None;
            }
            let head = format!(r"\\{server}\{share}");
            (Kind::Windows, Some(head), segments.next().unwrap_or(""))
        } else if is_drive(path) {
            let drive = format!("{}:", path[..1].to_ascii_uppercase());
            (Kind::Windows, Some(drive), &path[2..])
        } else if path.starts_with('/') {
            (Kind::Posix, None, path)
        } else {
            return None;
        };
        // A POSIX file name may hold a backslash; a Windows one may not.
        let separators: &[char] = match kind {
            Kind::Windows => &['\\', '/'],
            Kind::Posix | Kind::Home => &['/'],
        };
        let mut parts: Vec<String> = head.into_iter().collect();
        let floor = parts.len();
        for segment in rest.split(separators) {
            match segment {
                "" | "." => {}
                ".." => {
                    if parts.len() > floor {
                        parts.pop();
                    }
                }
                name => parts.push(name.to_string()),
            }
        }
        Some(Self { kind, parts })
    }

    /// Whether `prefix` is this path or one of its ancestors.
    fn starts_with(&self, prefix: &Recorded) -> bool {
        self.kind == prefix.kind
            && self.parts.len() >= prefix.parts.len()
            && self
                .parts
                .iter()
                .zip(&prefix.parts)
                .all(|(a, b)| match self.kind {
                    Kind::Windows => a.eq_ignore_ascii_case(b),
                    Kind::Posix | Kind::Home => a == b,
                })
    }
}

/// `C:\…`, `C:/…` or a bare `C:`.
fn is_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/'))
}

/// Whether `path` is absolute as some machine records it — POSIX, Windows, or
/// `~/` — whatever this machine's own convention is.
pub fn is_recorded_absolute(path: &str) -> bool {
    Recorded::parse(path).is_some()
}

/// One `FROM=TO` rule.
#[derive(Debug, Clone)]
pub struct PathRule {
    /// The rule as given, kept for the store's record.
    spec: String,
    from: String,
    to: PathBuf,
}

impl PathRule {
    /// Parse `FROM=TO`: `FROM` an absolute path as the recording machine spells
    /// it (or `~` for its home), `TO` an existing directory here. The first
    /// `=` splits, since a Windows or POSIX root never holds one.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (from, to) = spec
            .split_once('=')
            .ok_or_else(|| format!("--map-path '{spec}' is not FROM=TO"))?;
        if Recorded::parse(from).is_none() {
            return Err(format!(
                "--map-path '{spec}': FROM must be an absolute path or ~"
            ));
        }
        let to = fs::canonicalize(to)
            .ok()
            .filter(|dir| dir.is_dir())
            .ok_or_else(|| format!("--map-path '{spec}': TO is not a directory here"))?;
        Ok(Self {
            spec: spec.to_string(),
            from: from.to_string(),
            to,
        })
    }
}

/// The rules of one analysis. Empty means the inputs are this machine's own:
/// every path is read as recorded.
#[derive(Debug, Clone, Default)]
pub struct PathMap {
    rules: Vec<(Recorded, PathBuf)>,
    specs: Vec<String>,
}

impl PathMap {
    pub fn new(rules: Vec<PathRule>) -> Self {
        let mut map = Self::default();
        for rule in rules {
            // Parsed once already in `PathRule::parse`.
            if let Some(from) = Recorded::parse(&rule.from) {
                map.rules.push((from, rule.to));
                map.specs.push(rule.spec);
            }
        }
        map
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The rules as given, for the store's record and a refresh to re-parse.
    pub fn specs(&self) -> &[String] {
        &self.specs
    }

    /// Where a recorded path is on this machine. With no rules, the path as
    /// recorded. With rules, the longest matching rule's target plus the rest
    /// of the path; `None` — absent — when no rule matches, or the path is not
    /// absolute and so names nothing on its own.
    pub fn local(&self, recorded: &str) -> Option<PathBuf> {
        if self.is_empty() {
            return Some(PathBuf::from(recorded));
        }
        let path = Recorded::parse(recorded)?;
        let (from, to) = self
            .rules
            .iter()
            .filter(|(from, _)| path.starts_with(from))
            .max_by_key(|(from, _)| from.parts.len())?;
        let mut local = to.clone();
        local.extend(&path.parts[from.parts.len()..]);
        Some(local)
    }

    /// The directories the rules lead to: with rules, everything an analysis
    /// reads besides the config root lies inside one of them.
    pub fn targets(&self) -> impl Iterator<Item = &Path> {
        self.rules.iter().map(|(_, to)| to.as_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cclens-path-map-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    fn map(rules: &[(&str, &Path)]) -> PathMap {
        PathMap::new(
            rules
                .iter()
                .map(|(from, to)| PathRule::parse(&format!("{from}={}", to.display())).unwrap())
                .collect(),
        )
    }

    #[test]
    fn without_rules_a_path_is_read_as_recorded() {
        let map = PathMap::default();
        assert_eq!(
            map.local("/home/me/src"),
            Some(PathBuf::from("/home/me/src"))
        );
    }

    #[test]
    fn the_longest_matching_rule_wins() {
        let (home, src) = (scratch("home"), scratch("src"));
        let map = map(&[("/home/me", &home), ("/home/me/src", &src)]);
        assert_eq!(map.local("/home/me/notes.md"), Some(home.join("notes.md")));
        assert_eq!(map.local("/home/me/src/app"), Some(src.join("app")));
        // A rule matches whole components only.
        assert_eq!(map.local("/home/me2/x"), None);
    }

    #[test]
    fn a_path_no_rule_matches_is_absent() {
        let home = scratch("absent");
        let map = map(&[("/home/me", &home)]);
        assert_eq!(map.local("/etc/hosts"), None);
        assert_eq!(map.local("relative/path"), None);
    }

    #[test]
    fn dot_dot_never_leaves_the_rule() {
        let home = scratch("dotdot");
        let map = map(&[("/home/me", &home)]);
        assert_eq!(map.local("/home/me/../../etc/passwd"), None);
        assert_eq!(map.local("/home/me/a/../b"), Some(home.join("b")));
    }

    #[test]
    fn a_windows_path_matches_whatever_its_separators_and_case() {
        let home = scratch("windows");
        let map = map(&[(r"C:\Users\Me", &home)]);
        for recorded in [
            r"C:\Users\Me\src\app",
            "c:/users/me/src/app",
            r"\\?\C:\Users\ME\src\app",
        ] {
            assert_eq!(
                map.local(recorded),
                Some(home.join("src").join("app")),
                "{recorded}"
            );
        }
        // Another drive is another tree.
        assert_eq!(map.local(r"D:\Users\Me\src"), None);
    }

    #[test]
    fn a_posix_path_keeps_its_case() {
        let home = scratch("posix-case");
        let map = map(&[("/home/me", &home)]);
        assert_eq!(map.local("/home/Me/x"), None);
    }

    #[test]
    fn a_share_is_its_own_root() {
        let share = scratch("share");
        let map = map(&[(r"\\nas\team", &share)]);
        assert_eq!(map.local(r"\\NAS\team\doc.md"), Some(share.join("doc.md")));
        assert_eq!(map.local(r"\\nas\other\doc.md"), None);
    }

    #[test]
    fn tilde_names_the_recording_home() {
        let home = scratch("tilde");
        let map = map(&[("~", &home)]);
        assert_eq!(
            map.local("~/notes/a.md"),
            Some(home.join("notes").join("a.md"))
        );
    }

    #[test]
    fn a_rule_must_name_an_absolute_source_and_a_directory_here() {
        let home = scratch("parse");
        assert!(PathRule::parse("no-equals").is_err());
        assert!(PathRule::parse(&format!("relative={}", home.display())).is_err());
        assert!(PathRule::parse("/home/me=/nonexistent/cclens/target").is_err());
        assert!(PathRule::parse(&format!(r"C:\Users\Me={}", home.display())).is_ok());
    }
}
