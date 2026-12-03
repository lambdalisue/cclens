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
pub const HOME_CONFIG: [&str; 9] = [
    ".claude/CLAUDE.md",
    ".claude/settings.json",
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

/// A remote path with any drive letter dropped, separators made `/`, and no
/// leading or trailing `/` — the member name `tar` gives it on either platform.
fn archive_name(path: &str) -> String {
    let path = path.replace('\\', "/");
    let bytes = path.as_bytes();
    let path = if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        &path[2..]
    } else {
        path.as_str()
    };
    path.trim_matches('/').to_string()
}

/// Where `tar` unpacks a remote absolute path under `base`.
pub fn unpacked_at(base: &Path, remote: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(
        archive_name(remote)
            .split('/')
            .filter(|part| !part.is_empty()),
    );
    path
}

/// The remote path a symlink unpacked from the remote points at, when it is
/// absolute — and so names the remote's file system, not this one. Windows
/// `tar` does not follow links even when asked to, and writes their targets
/// in the `//?/C:/…` form; those are spelled back as a native Windows path.
pub fn remote_link_target(target: &str) -> Option<String> {
    let bare = target
        .strip_prefix("//?/")
        .or_else(|| target.strip_prefix("\\\\?\\"))
        .unwrap_or(target);
    let bytes = bare.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return Some(bare.replace('/', "\\"));
    }
    bare.starts_with('/').then(|| bare.to_string())
}

/// Where a remote session root's config sits in the mirror. The remote home
/// maps to the mirror's `home/`, so its `.claude` is the global config root
/// there as it is on the remote; every other root lands under `roots/` at its
/// archive name.
pub fn root_dir(mirror: &Path, remote_home: &str, root: &str) -> PathBuf {
    let name = archive_name(root);
    if name == archive_name(remote_home) {
        return home(mirror);
    }
    let mut dir = roots_dir(mirror);
    dir.extend(name.split('/').filter(|part| !part.is_empty()));
    dir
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
/// shell expands the first, `cmd` the second, PowerShell the first; whichever
/// word is left unexpanded is the literal and is dropped.
pub fn parse_remote_home(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .find(|word| *word != "$HOME" && *word != "%USERPROFILE%")
        .map(str::to_string)
}

/// Whether a remote `tar` complaint only says a requested path is absent, or
/// is the bookkeeping around such complaints. Those are expected — most roots
/// have no project config — and every other line is passed through.
pub fn is_expected_tar_noise(line: &str) -> bool {
    const EXPECTED: [&str; 4] = [
        "No such file or directory",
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
    fn a_windows_root_drops_its_drive_letter_as_tar_does() {
        assert_eq!(
            root_dir(Path::new("/m"), "C:\\Users\\me", "C:\\src\\app"),
            Path::new("/m/roots/src/app")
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
    fn a_windows_link_target_is_spelled_back_as_a_windows_path() {
        assert_eq!(
            remote_link_target("//?/C:/Users/me/.dotfiles/.claude/CLAUDE.md").as_deref(),
            Some("C:\\Users\\me\\.dotfiles\\.claude\\CLAUDE.md")
        );
        assert_eq!(
            remote_link_target("C:\\Users\\me\\skills").as_deref(),
            Some("C:\\Users\\me\\skills")
        );
    }

    #[test]
    fn a_posix_absolute_link_target_names_the_remote() {
        assert_eq!(
            remote_link_target("/home/me/.dotfiles/rules").as_deref(),
            Some("/home/me/.dotfiles/rules")
        );
    }

    #[test]
    fn a_relative_link_target_stays_inside_the_mirror() {
        assert_eq!(remote_link_target("../shared/CLAUDE.md"), None);
    }

    #[test]
    fn a_remote_path_unpacks_at_its_archive_name() {
        assert_eq!(
            unpacked_at(Path::new("/s"), "C:\\Users\\me\\x.md"),
            Path::new("/s/Users/me/x.md")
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
