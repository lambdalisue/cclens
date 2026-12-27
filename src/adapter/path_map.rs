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
        // `\\?\UNC\server\share` is the extended spelling of `\\server\share`;
        // any other `\\?\` prefix just precedes an ordinary drive path.
        const EXTENDED_UNC: &str = r"\\?\UNC\";
        let unc;
        let path = match path.get(..EXTENDED_UNC.len()) {
            Some(prefix) if prefix.eq_ignore_ascii_case(EXTENDED_UNC) => {
                unc = format!(r"\\{}", &path[EXTENDED_UNC.len()..]);
                unc.as_str()
            }
            _ => path.strip_prefix(r"\\?\").unwrap_or(path),
        };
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

/// `dir/name`, spelled as `dir` holds it when an entry differs from `name`
/// only in case — the exact name first, then the first such entry by name, for
/// a deterministic pick. As recorded when `dir` holds neither.
fn entry_ignoring_case(dir: &Path, name: &str) -> PathBuf {
    let Ok(entries) = fs::read_dir(dir) else {
        return dir.join(name);
    };
    let mut matches: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|entry| entry.eq_ignore_ascii_case(name))
        .collect();
    if matches.iter().any(|entry| entry == name) {
        return dir.join(name);
    }
    matches.sort();
    dir.join(matches.first().map_or(name, String::as_str))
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
    /// The rule with `TO` made absolute, for the store's record: a later run
    /// from another directory must find the same copy.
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
            spec: format!("{from}={}", to.display()),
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

    /// The rules, `TO` absolute, for the store's record and a refresh to
    /// re-parse.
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
        for part in &path.parts[from.parts.len()..] {
            local = match path.kind {
                // Windows names `App` and `app` alike; the copy, on a
                // case-sensitive file system, holds one of them.
                Kind::Windows => entry_ignoring_case(&local, part),
                Kind::Posix | Kind::Home => local.join(part),
            };
        }
        Some(local)
    }

    /// The key an unmatched recorded load is stored under: it keeps the
    /// recorded spelling for display, but is not an absolute path here, so it
    /// never equals a catalogued file's path and joins nothing.
    pub fn unmatched_key(&self, recorded: &str) -> String {
        format!("unmapped:{recorded}")
    }

    /// Whether the rules describe a Windows machine: some rule is rooted at a
    /// drive or share and none at `/`. Its config then separates the path of a
    /// relative `@import` with `\` as well as `/`.
    pub fn records_windows(&self) -> bool {
        let rooted = |kind| self.rules.iter().any(|(from, _)| from.kind == kind);
        rooted(Kind::Windows) && !rooted(Kind::Posix)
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
    fn an_extended_unc_path_is_the_share_it_names() {
        let share = scratch("extended-unc");
        let map = map(&[(r"\\nas\team", &share)]);
        assert_eq!(
            map.local(r"\\?\UNC\nas\team\doc.md"),
            Some(share.join("doc.md"))
        );
        // A rule may be spelled the extended way too.
        let map = super::PathMap::new(vec![
            PathRule::parse(&format!(r"\\?\UNC\nas\team={}", share.display())).unwrap(),
        ]);
        assert_eq!(map.local(r"\\nas\team\doc.md"), Some(share.join("doc.md")));
    }

    #[test]
    fn a_windows_path_finds_the_copy_whatever_the_case_of_its_rest() {
        let home = scratch("windows-rest-case");
        fs::create_dir_all(home.join("src/App/.claude/rules")).unwrap();
        fs::write(home.join("src/App/.claude/rules/Rust.md"), "").unwrap();
        let map = map(&[(r"C:\Users\Me", &home)]);
        assert_eq!(
            map.local(r"c:\users\me\SRC\app\.claude\rules\rust.md"),
            Some(home.join("src/App/.claude/rules/Rust.md"))
        );
        // A name the copy lacks keeps the recorded spelling.
        assert_eq!(
            map.local(r"C:\Users\Me\src\App\Missing\x.md"),
            Some(home.join("src/App/Missing/x.md"))
        );
    }

    #[test]
    fn a_rule_records_its_target_as_an_absolute_path() {
        let home = scratch("relative-target");
        let parent = home.parent().unwrap();
        let name = home.file_name().unwrap().to_str().unwrap();
        let cwd = std::env::current_dir().unwrap();
        // `TO` relative to the parent, spelled from wherever the run started.
        let relative = pathdiff(parent, &cwd).join(name);
        let rule = PathRule::parse(&format!("/home/me={}", relative.display())).unwrap();
        let map = PathMap::new(vec![rule]);
        assert_eq!(map.specs(), [format!("/home/me={}", home.display())]);
    }

    /// `to` spelled relative to `from` (both absolute).
    fn pathdiff(to: &Path, from: &Path) -> PathBuf {
        let common = to
            .components()
            .zip(from.components())
            .take_while(|(a, b)| a == b)
            .count();
        let mut out = PathBuf::new();
        for _ in from.components().skip(common) {
            out.push("..");
        }
        out.extend(to.components().skip(common));
        out
    }

    #[test]
    fn an_unmatched_recording_joins_nothing_here() {
        let home = scratch("unmatched-key");
        let map = map(&[("/home/me", &home)]);
        let key = map.unmatched_key("/other/x.md");
        // Never the spelling of a path of this machine, mapped or not.
        assert!(!Path::new(&key).is_absolute(), "{key}");
        assert!(key.contains("/other/x.md"), "{key}");
    }

    #[test]
    fn the_recording_machine_is_windows_when_every_rooted_rule_is() {
        let dir = scratch("flavor");
        assert!(map(&[(r"C:\Users\Me", &dir), ("~", &dir)]).records_windows());
        assert!(!map(&[("/home/me", &dir), ("~", &dir)]).records_windows());
        assert!(!map(&[("~", &dir)]).records_windows());
        assert!(!PathMap::default().records_windows());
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
