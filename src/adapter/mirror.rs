//! A machine mirror: another machine's Claude Code input, copied under
//! `<state>/cclens/machines/<name>/` by `cclens collect` and read back by
//! `analyze` in place of this machine's `~/.claude` (`docs/specs/cli.md`
//! `collect`, `docs/specs/config-format.md` "Where config lives").
//!
//! The layout and the allowlist of what is copied are Claude Code path
//! conventions, so they live here in the adapter; the process plumbing that
//! fills a mirror is in the CLI.

use std::path::{Path, PathBuf};

/// The mirror's stand-in for the remote home directory.
const HOME: &str = "home";
/// Where remote project roots are unpacked, keyed by their remote path.
const ROOTS: &str = "roots";

/// Home-relative transcript directory, copied apart from config because it is
/// added to rather than replaced (`cli.md` `collect`).
pub const TRANSCRIPTS: &str = ".claude/projects";

/// Home-relative config files `analyze` reads at global scope, plus the files a
/// session rooted at the home directory reads as its project config. Exactly
/// what `read_global_surfaces` / `read_project_surfaces` open — an allowlist,
/// so credentials and caches beside them are never copied.
pub const HOME_CONFIG: [&str; 10] = [
    ".claude/CLAUDE.md",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/mcp.json",
    ".claude/skills",
    ".claude/rules",
    ".claude/agents",
    "CLAUDE.md",
    "AGENTS.md",
    ".mcp.json",
];

/// Root-relative project config files (`read_project_surfaces`).
const ROOT_CONFIG: [&str; 8] = [
    ".claude/skills",
    ".claude/rules",
    ".claude/agents",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".mcp.json",
    "CLAUDE.md",
    "AGENTS.md",
];

/// How far before the previous transfer's start an incremental transfer
/// reaches back. A file appended to while it was being read is re-sent because
/// its mtime is past that start; the slack covers clocks that disagree.
pub const INCREMENTAL_SLACK_SECS: i64 = 3600;

/// The `tar` option that limits a transcript transfer to files changed since
/// the previous one started, or nothing for a first (full) transfer. Spelled
/// as a UTC date, the one form GNU `tar` and bsdtar on macOS and Windows all
/// accept.
pub fn newer_than(previous_start_epoch: Option<i64>) -> Option<String> {
    let since = previous_start_epoch? - INCREMENTAL_SLACK_SECS;
    let date = chrono::DateTime::from_timestamp(since, 0)?;
    Some(format!(
        "--newer-mtime=\"{}\"",
        date.format("%Y-%m-%d %H:%M:%S UTC")
    ))
}

/// The mirror's copy of the remote home.
pub fn home(mirror: &Path) -> PathBuf {
    mirror.join(HOME)
}

/// The mirror's copy of the remote `~/.claude`.
pub fn config_dir(mirror: &Path) -> PathBuf {
    home(mirror).join(".claude")
}

/// The mirror's copy of the remote transcripts.
pub fn projects_dir(mirror: &Path) -> PathBuf {
    home(mirror).join(TRANSCRIPTS)
}

/// Where unpacked remote project roots live.
pub fn roots_dir(mirror: &Path) -> PathBuf {
    mirror.join(ROOTS)
}

/// Whether a remote home (and so the remote) is Windows: it starts with a drive.
fn is_windows(remote_home: &str) -> bool {
    drive_of(remote_home).is_some()
}

/// The drive letter a remote absolute path starts with, upper-cased.
pub fn drive_of(path: &str) -> Option<char> {
    let bytes = path.as_bytes();
    (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
        .then(|| char::from(bytes[0].to_ascii_uppercase()))
}

/// A remote absolute path as the components it lives at in a mirror tree: the
/// drive letter (kept, so `C:\src\app` and `D:\src\app` stay apart) and then
/// each name, with `.` dropped and `..` folded — never above the root, so no
/// remote path, however it is spelled, names anything outside the mirror.
pub fn key(path: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let rest = match drive_of(path) {
        Some(drive) => {
            parts.push(drive.to_string());
            &path[2..]
        }
        None => path,
    };
    let floor = parts.len();
    push_folded(&mut parts, floor, rest);
    parts
}

/// Append the components of `path` (either separator) to `parts`, folding `.`
/// and `..` without ever popping below `floor`.
fn push_folded(parts: &mut Vec<String>, floor: usize, path: &str) {
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.len() > floor {
                    parts.pop();
                }
            }
            name => parts.push(name.to_string()),
        }
    }
}

/// The remote absolute path a mirror key names, spelled for the remote.
pub fn render(key: &[String], remote_home: &str) -> String {
    if is_windows(remote_home) {
        match key.split_first() {
            Some((drive, rest)) => format!("{drive}:\\{}", rest.join("\\")),
            None => String::new(),
        }
    } else {
        format!("/{}", key.join("/"))
    }
}

/// Where `tar` unpacks a remote absolute path under `base`, given that paths
/// on a drive are unpacked under a directory named for it: `tar` drops the
/// drive, so the CLI pulls each drive's paths into its own directory, and two
/// drives cannot collide.
pub fn unpacked_at(base: &Path, remote: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(key(remote));
    path
}

/// What a symlink unpacked from the remote points at. Windows `tar` does not
/// follow links even when asked to, and writes their targets in the
/// `//?/C:/…` form; those are spelled back as a native Windows path.
#[derive(Debug, PartialEq)]
pub enum LinkTarget {
    /// An absolute path on the remote.
    Absolute(String),
    /// A path relative to the link's own remote directory.
    Relative(String),
    /// A network share (`\\server\share\…`), which `collect` does not copy.
    Share,
}

pub fn link_target(target: &str) -> LinkTarget {
    let bare = target
        .strip_prefix("//?/")
        .or_else(|| target.strip_prefix("\\\\?\\"))
        .unwrap_or(target);
    if ["UNC/", "UNC\\", "\\\\", "//"]
        .iter()
        .any(|share| bare.starts_with(share))
    {
        return LinkTarget::Share;
    }
    if drive_of(bare).is_some() && matches!(bare.as_bytes().get(2), Some(b'/' | b'\\')) {
        return LinkTarget::Absolute(bare.replace('/', "\\"));
    }
    if bare.starts_with('/') {
        return LinkTarget::Absolute(bare.to_string());
    }
    LinkTarget::Relative(bare.to_string())
}

/// The remote absolute path a relative link target names, read from the
/// directory the link sits in on the remote (`dir`, a mirror key).
pub fn resolve_relative(dir: &[String], target: &str, remote_home: &str) -> String {
    let mut parts = dir.to_vec();
    let floor = usize::from(is_windows(remote_home) && !parts.is_empty());
    push_folded(&mut parts, floor, target);
    render(&parts, remote_home)
}

/// Where a remote session root's config sits in the mirror. The remote home
/// maps to the mirror's `home/`, so its `.claude` is the global config root
/// there as it is on the remote; every other root lands under `roots/` at its
/// key.
pub fn root_dir(mirror: &Path, remote_home: &str, root: &str) -> PathBuf {
    let root = key(root);
    if root == key(remote_home) {
        return home(mirror);
    }
    let mut dir = roots_dir(mirror);
    dir.extend(root);
    dir
}

/// Where a file a remote session read sits in the mirror, so its load joins
/// the catalog, which is read from the mirror: the remote home's config under
/// `home/`, anything else under `roots/` as `root_dir` places it. Never a path
/// on this machine, which may hold an unrelated file of the same name.
pub fn local_path(mirror: &Path, remote_home: &str, remote: &str) -> PathBuf {
    let path = key(remote);
    if let Some(rest) = path.strip_prefix(key(remote_home).as_slice()) {
        let home_config = rest.first().is_some_and(|first| first == ".claude")
            || HOME_CONFIG.contains(&rest.join("/").as_str());
        if home_config {
            let mut local = home(mirror);
            local.extend(rest.iter());
            return local;
        }
    }
    let mut local = roots_dir(mirror);
    local.extend(path);
    local
}

/// The remote paths to copy for one project root, spelled with the root's own
/// separator so the remote `tar` reads them natively.
pub fn root_paths(root: &str) -> Vec<String> {
    let windows = root.contains('\\');
    let sep = if windows { '\\' } else { '/' };
    let base = root.trim_end_matches(['/', '\\']);
    ROOT_CONFIG
        .iter()
        .map(|rel| {
            let rel = if windows {
                rel.replace('/', "\\")
            } else {
                rel.to_string()
            };
            format!("{base}{sep}{rel}")
        })
        .collect()
}

/// The remote home, from the output of `echo $HOME %USERPROFILE%`: a POSIX
/// shell expands the first, `cmd` the second, PowerShell the first (printing
/// each word on a line of its own); whichever is left unexpanded is the
/// literal and is dropped. What remains is the home, spaces and all.
pub fn parse_remote_home(output: &str) -> Option<String> {
    let joined = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut home = joined.as_str();
    if let Some(rest) = home.strip_prefix("$HOME") {
        home = rest.trim_start();
    }
    if let Some(rest) = home.strip_suffix("%USERPROFILE%") {
        home = rest.trim_end();
    }
    (!home.is_empty()).then(|| home.to_string())
}

/// Whether a remote `tar` complaint only says a requested path is absent, or
/// is the bookkeeping around such complaints. Those are expected — most roots
/// have no project config — and every other line is passed through.
pub fn is_expected_tar_noise(line: &str) -> bool {
    const EXPECTED: [&str; 5] = [
        "No such file or directory",
        // A transcript appended to while it was read: it arrives cut short,
        // which the decoder tolerates, and the next collect sends it again
        // (`INCREMENTAL_SLACK_SECS`).
        "file changed as we read it",
        "Removing leading",
        "Error exit delayed from previous errors",
        "Exiting with failure status due to previous errors",
    ];
    line.trim().is_empty() || EXPECTED.iter().any(|needle| line.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_posix_root_lands_under_roots_at_its_own_path() {
        assert_eq!(
            root_dir(Path::new("/m"), "/home/me", "/srv/app"),
            Path::new("/m/roots/srv/app")
        );
    }

    #[test]
    fn windows_roots_on_different_drives_stay_apart() {
        assert_eq!(
            root_dir(Path::new("/m"), "C:\\Users\\me", "C:\\src\\app"),
            Path::new("/m/roots/C/src/app")
        );
        assert_eq!(
            root_dir(Path::new("/m"), "C:\\Users\\me", "d:\\src\\app"),
            Path::new("/m/roots/D/src/app")
        );
    }

    #[test]
    fn a_remote_path_never_climbs_out_of_the_mirror() {
        assert_eq!(
            root_dir(Path::new("/m"), "/home/me", "/../../outside"),
            Path::new("/m/roots/outside")
        );
        assert_eq!(
            unpacked_at(Path::new("/s"), "C:\\..\\..\\x"),
            Path::new("/s/C/x")
        );
    }

    #[test]
    fn a_load_maps_into_the_mirror_where_the_catalog_reads_it() {
        let m = Path::new("/m");
        assert_eq!(
            local_path(m, "/home/me", "/srv/app/.claude/rules/x.md"),
            root_dir(m, "/home/me", "/srv/app").join(".claude/rules/x.md")
        );
        assert_eq!(
            local_path(m, "/home/me", "/home/me/.claude/rules/x.md"),
            Path::new("/m/home/.claude/rules/x.md")
        );
        assert_eq!(
            local_path(m, "/home/me", "/home/me/CLAUDE.md"),
            Path::new("/m/home/CLAUDE.md")
        );
        assert_eq!(
            local_path(m, "/home/me", "/home/me/app/CLAUDE.md"),
            root_dir(m, "/home/me", "/home/me/app").join("CLAUDE.md")
        );
        assert_eq!(
            local_path(m, "C:\\Users\\me", "C:\\Users\\me\\.claude\\CLAUDE.md"),
            Path::new("/m/home/.claude/CLAUDE.md")
        );
    }

    #[test]
    fn the_remote_home_maps_to_the_mirror_home() {
        assert_eq!(
            root_dir(Path::new("/m"), "/home/me", "/home/me/"),
            Path::new("/m/home")
        );
        assert_eq!(
            root_dir(Path::new("/m"), "C:\\Users\\me", "c:\\Users\\me"),
            Path::new("/m/home")
        );
    }

    #[test]
    fn a_directory_below_the_home_is_an_ordinary_root() {
        assert_eq!(
            root_dir(Path::new("/m"), "/home/me", "/home/me/app"),
            Path::new("/m/roots/home/me/app")
        );
    }

    #[test]
    fn root_paths_use_the_roots_own_separator() {
        assert!(root_paths("/srv/app/").contains(&"/srv/app/.claude/rules".to_string()));
        assert!(root_paths("C:\\src\\app").contains(&"C:\\src\\app\\.claude\\rules".to_string()));
    }

    #[test]
    fn the_remote_home_is_whichever_word_the_shell_expanded() {
        assert_eq!(
            parse_remote_home("/home/me %USERPROFILE%\n").as_deref(),
            Some("/home/me")
        );
        assert_eq!(
            parse_remote_home("$HOME C:\\Users\\me\r\n").as_deref(),
            Some("C:\\Users\\me")
        );
        assert_eq!(parse_remote_home("$HOME %USERPROFILE%"), None);
    }

    #[test]
    fn a_home_with_a_space_is_kept_whole() {
        assert_eq!(
            parse_remote_home("$HOME C:\\Users\\Example User\r\n").as_deref(),
            Some("C:\\Users\\Example User")
        );
        assert_eq!(
            parse_remote_home("/home/a b %USERPROFILE%\n").as_deref(),
            Some("/home/a b")
        );
        // PowerShell prints each word on a line of its own.
        assert_eq!(
            parse_remote_home("C:\\Users\\Example User\r\n%USERPROFILE%\r\n").as_deref(),
            Some("C:\\Users\\Example User")
        );
    }

    #[test]
    fn a_windows_link_target_is_spelled_back_as_a_windows_path() {
        assert_eq!(
            link_target("//?/C:/Users/me/.dotfiles/.claude/CLAUDE.md"),
            LinkTarget::Absolute("C:\\Users\\me\\.dotfiles\\.claude\\CLAUDE.md".into())
        );
        assert_eq!(
            link_target("C:\\Users\\me\\skills"),
            LinkTarget::Absolute("C:\\Users\\me\\skills".into())
        );
    }

    #[test]
    fn a_posix_absolute_link_target_names_the_remote() {
        assert_eq!(
            link_target("/home/me/.dotfiles/rules"),
            LinkTarget::Absolute("/home/me/.dotfiles/rules".into())
        );
    }

    #[test]
    fn a_share_is_told_apart_from_a_path() {
        assert_eq!(link_target("\\\\server\\share\\rules"), LinkTarget::Share);
        assert_eq!(link_target("//?/UNC/server/share/rules"), LinkTarget::Share);
    }

    #[test]
    fn a_relative_link_is_read_from_its_own_remote_directory() {
        let dir = key("/home/me/.claude");
        assert_eq!(
            link_target("../shared-rules"),
            LinkTarget::Relative("../shared-rules".into())
        );
        assert_eq!(
            resolve_relative(&dir, "../shared-rules", "/home/me"),
            "/home/me/shared-rules"
        );
        assert_eq!(
            resolve_relative(
                &key("C:\\Users\\me\\.claude"),
                "..\\..\\..\\..\\x",
                "C:\\Users\\me"
            ),
            "C:\\x"
        );
    }

    #[test]
    fn a_remote_path_unpacks_under_its_drive() {
        assert_eq!(
            unpacked_at(Path::new("/s"), "C:\\Users\\me\\x.md"),
            Path::new("/s/C/Users/me/x.md")
        );
    }

    #[test]
    fn a_first_transfer_is_full() {
        assert_eq!(newer_than(None), None);
    }

    #[test]
    fn a_later_transfer_reaches_back_before_the_previous_start() {
        // 2026-01-01T01:00:00Z, less the slack.
        assert_eq!(
            newer_than(Some(1_767_229_200)).as_deref(),
            Some("--newer-mtime=\"2026-01-01 00:00:00 UTC\"")
        );
    }

    #[test]
    fn absent_paths_are_expected_but_other_complaints_are_not() {
        assert!(is_expected_tar_noise(
            "tar: /srv/app/AGENTS.md: Cannot stat: No such file or directory"
        ));
        assert!(is_expected_tar_noise(
            "tar: Removing leading drive letter from member names"
        ));
        assert!(!is_expected_tar_noise(
            "tar: /srv/app/.claude: Cannot open: Permission denied"
        ));
    }
}
