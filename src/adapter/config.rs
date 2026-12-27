//! Parse Claude Code config into the surface catalog. Like the transcript
//! adapter, the parsing core is pure (over file content) and the directory
//! walking is a thin shell. See `docs/specs/config-format.md`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapter::path_map::{PathMap, is_recorded_absolute};
use crate::core::hook::HookDef;
use crate::core::surface::{LoadMode, Scope, Surface};

/// The Claude Code config root: `$CLAUDE_CONFIG_DIR` when it names a non-empty
/// path, else `.claude` under the home directory. Reading those two values is
/// the CLI's job, so the rule stays testable without a process to configure
/// (`docs/specs/config-format.md`).
pub fn claude_config_dir(config_dir: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = config_dir.filter(|dir| !dir.as_os_str().is_empty()) {
        return Some(dir.to_path_buf());
    }
    Some(home?.join(".claude"))
}

/// Approximate the token weight of injected text. A ranking signal, not a
/// billing figure (`docs/specs/config-format.md`), so a cheap, consistent
/// estimate is enough: roughly four characters per token.
pub fn approx_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

/// Build a `skill` surface from one `SKILL.md`. Skills load only their
/// description at startup, so the load mode is `StartupDescription`: the static
/// cost is the whole file (what is paid on-demand when invoked) and the startup
/// cost is the frontmatter `description` alone.
pub fn skill_surface(id: &str, config_path: &str, content: &str, scope: &Scope) -> Surface {
    Surface {
        kind: "skill".to_string(),
        id: id.to_string(),
        scope: scope.clone(),
        config_path: config_path.to_string(),
        static_tokens: Some(approx_tokens(content)),
        startup_tokens: Some(description_tokens(content)),
        load_mode: LoadMode::StartupDescription,
        attrs: Vec::new(),
    }
}

/// The startup weight of a description-loaded surface: its frontmatter
/// `description`, or zero when it declares none. Only the description text is
/// counted — the listing scaffolding Claude Code wraps it in is not ours to
/// weigh (`docs/specs/config-format.md`).
fn description_tokens(content: &str) -> u64 {
    frontmatter_description(content).map_or(0, |d| approx_tokens(&d))
}

/// Read every `<name>/SKILL.md` under a skills directory into surfaces. A
/// missing directory yields nothing (the scope may simply not exist). A file
/// `reach` does not admit is skipped.
pub fn read_skill_surfaces(skills_dir: &Path, scope: &Scope, reach: &Reach) -> Vec<Surface> {
    let Ok(entries) = fs::read_dir(skills_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let skill_md = entry.path().join("SKILL.md");
            let id = entry.file_name().to_str()?.to_string();
            if !reach.admits_path(&skill_md) {
                return None;
            }
            let content = fs::read_to_string(&skill_md).ok()?;
            Some(skill_surface(
                &id,
                &skill_md.display().to_string(),
                &content,
                scope,
            ))
        })
        .collect()
}

/// Build a `rule` surface. A rule with a `paths:` frontmatter key is loaded
/// only when a matching file is in play (`PathConditional`); one without is
/// always loaded (`StartupFull`). See `docs/specs/config-format.md`.
pub fn rule_surface(id: &str, config_path: &str, content: &str, scope: &Scope) -> Surface {
    let tokens = approx_tokens(content);
    let (load_mode, startup_tokens) = if has_paths_frontmatter(content) {
        // Nothing until a matching file is in play; then the whole body.
        (LoadMode::PathConditional, 0)
    } else {
        (LoadMode::StartupFull, tokens)
    };
    Surface {
        kind: "rule".to_string(),
        id: id.to_string(),
        scope: scope.clone(),
        config_path: config_path.to_string(),
        static_tokens: Some(tokens),
        startup_tokens: Some(startup_tokens),
        load_mode,
        attrs: Vec::new(),
    }
}

/// Build an `agent` surface. Like skills, only the description loads at startup.
pub fn agent_surface(id: &str, config_path: &str, content: &str, scope: &Scope) -> Surface {
    Surface {
        kind: "agent".to_string(),
        id: id.to_string(),
        scope: scope.clone(),
        config_path: config_path.to_string(),
        static_tokens: Some(approx_tokens(content)),
        startup_tokens: Some(description_tokens(content)),
        load_mode: LoadMode::StartupDescription,
        attrs: agent_run_attrs(content),
    }
}

/// Frontmatter keys that change what a run of an agent costs, by the path they
/// are reported under (`docs/specs/config-format.md`).
const AGENT_RUN_KEYS: [&str; 4] = [
    "model",
    "omitClaudeMd",
    "autoCompactWindow",
    "experimental.cacheTtl",
];

/// The [`AGENT_RUN_KEYS`] an agent's frontmatter declares, as plain scalars
/// kept verbatim and sorted by key. A nested key is read one level deep under
/// its top-level parent; an indented key under any other parent belongs to that
/// mapping, not to the agent.
fn agent_run_attrs(content: &str) -> Vec<(String, String)> {
    let Some(block) = frontmatter(content) else {
        return Vec::new();
    };
    let mut parent: Option<&str> = None;
    let mut attrs = Vec::new();
    for line in block.lines() {
        let indented = line.starts_with([' ', '\t']);
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        let path = match (indented, parent) {
            (false, _) => {
                parent = Some(key);
                key.to_string()
            }
            (true, Some(parent)) => format!("{parent}.{key}"),
            (true, None) => continue,
        };
        let value = plain_scalar(value.trim());
        if AGENT_RUN_KEYS.contains(&path.as_str()) && !value.is_empty() {
            attrs.push((path, value.to_string()));
        }
    }
    attrs.sort();
    attrs
}

/// A one-line YAML scalar's value: a quoted one up to its closing quote (any
/// comment after it dropped), a plain one with its trailing comment stripped.
fn plain_scalar(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest.find(quote).map_or(rest, |end| &rest[..end]);
        }
    }
    strip_comment(value, false)
}

/// Build a `claude_md` surface — always-on context paid every session, so its
/// whole text is startup cost.
pub fn claude_md_surface(id: &str, config_path: &str, content: &str, scope: &Scope) -> Surface {
    let tokens = approx_tokens(content);
    Surface {
        kind: "claude_md".to_string(),
        id: id.to_string(),
        scope: scope.clone(),
        config_path: config_path.to_string(),
        static_tokens: Some(tokens),
        startup_tokens: Some(tokens),
        load_mode: LoadMode::StartupFull,
        attrs: Vec::new(),
    }
}

/// The YAML frontmatter block of a markdown file, without its `---` fences.
/// The block ends at the first line that is *only* dashes: a substring search
/// would also stop at a line merely starting with them, dropping every key
/// below it — and a lost `paths:` changes a rule's load mode, not just its
/// weight.
fn frontmatter(content: &str) -> Option<&str> {
    let opened = content.trim_start().strip_prefix("---")?;
    let body = &opened[opened.find('\n')? + 1..];
    let mut end = 0;
    for line in body.split_inclusive('\n') {
        if line.trim() == "---" {
            return Some(&body[..end]);
        }
        end += line.len();
    }
    None
}

/// Whether a markdown file's YAML frontmatter declares a `paths:` key.
fn has_paths_frontmatter(content: &str) -> bool {
    frontmatter(content).is_some_and(|block| {
        block
            .lines()
            .any(|line| line.trim_start().starts_with("paths:"))
    })
}

/// The frontmatter `description` — the text a skill or agent contributes to
/// every session's startup listing. Parsed defensively: a plain or quoted
/// scalar, or a block scalar, in every case folded together with the indented
/// continuation lines that follow it — YAML wraps a value onto those lines with
/// or without a `>` / `|` indicator, and reading only the first line would
/// understate the startup cost. A file with no frontmatter, or none declaring
/// the key, yields `None`.
fn frontmatter_description(content: &str) -> Option<String> {
    let mut lines = frontmatter(content)?.lines();
    let first = loop {
        // Only a top-level key is the surface's own description; an indented
        // `description:` belongs to some nested mapping.
        match lines.next()?.strip_prefix("description:") {
            Some(value) => break value.trim(),
            None => continue,
        }
    };
    // A block indicator is syntax, not text; anything else on the line is the
    // value's first fragment. Inside a block scalar (or quotes) a `#` is literal
    // text, so comments are only stripped from a plain scalar.
    let block = first.starts_with('>') || first.starts_with('|');
    let mut folded: Vec<&str> = Vec::new();
    if !(first.is_empty() || block) {
        folded.push(strip_comment(first, block));
    }
    folded.extend(
        lines
            .take_while(|line| line.trim().is_empty() || line.starts_with([' ', '\t']))
            .map(|line| strip_comment(line.trim(), block))
            .filter(|line| !line.is_empty()),
    );
    if folded.is_empty() {
        return None;
    }
    // Unquote the folded value, not a fragment of it: a quoted scalar's closing
    // quote may sit on the last continuation line.
    let value = folded.join(" ");
    Some(unquote(&value).to_string())
}

/// The friction categories a surface declares it targets, from cclens's own
/// `cclens-targets:` frontmatter key — an inline `[a, b]` list, a block list,
/// or one scalar (`docs/specs/config-format.md`). Empty when undeclared.
pub fn frontmatter_targets(content: &str) -> Vec<String> {
    const KEY: &str = "cclens-targets:";
    let Some(block) = frontmatter(content) else {
        return Vec::new();
    };
    let mut lines = block.lines().skip_while(|line| !line.starts_with(KEY));
    let Some(first) = lines.next() else {
        return Vec::new();
    };
    let value = target_scalar(first[KEY.len()..].trim());
    let items: Vec<&str> =
        if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            inner.split(',').collect()
        } else if value.is_empty() {
            // Blank and comment lines are legal inside a YAML block sequence;
            // only another key ends it.
            lines
                .map(str::trim_start)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map_while(|line| line.strip_prefix("- "))
                .map(target_scalar)
                .collect()
        } else {
            vec![value]
        };
    items
        .into_iter()
        .map(|item| unquote(item.trim()).to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

/// One target value without its trailing comment. A quoted value ends at its
/// closing quote, so a comment after it goes too — `strip_comment` keeps a
/// quoted value whole, because a description's quotes may span lines.
fn target_scalar(value: &str) -> &str {
    let value = value.trim();
    match value.chars().next() {
        Some(quote @ ('"' | '\'')) => value[1..]
            .find(quote)
            .map_or(value, |close| &value[..close + 2]),
        _ => strip_comment(value, false),
    }
}

/// Drop a plain scalar's trailing YAML comment — a `#` that opens the value or
/// follows whitespace is comment syntax, and no session ever loads it. Inside a
/// block scalar (`block`) or quotes, a `#` is literal text and stays.
fn strip_comment(value: &str, block: bool) -> &str {
    if block || value.starts_with(['"', '\'']) {
        return value;
    }
    if value.starts_with('#') {
        return "";
    }
    // Any whitespace opens a comment, not only a space.
    value
        .char_indices()
        .find(|&(at, ch)| ch == '#' && value[..at].ends_with(char::is_whitespace))
        .map_or(value, |(at, _)| value[..at].trim_end())
}

/// Strip one layer of matching surrounding quotes, if present.
fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// Read every `<name>.md` agent file in a directory into surfaces.
pub fn read_agent_surfaces(agents_dir: &Path, scope: &Scope, reach: &Reach) -> Vec<Surface> {
    read_markdown_files(agents_dir, reach)
        .into_iter()
        .map(|(id, path, content)| agent_surface(&id, &path, &content, scope))
        .collect()
}

/// Read every `*.md` rule (recursively, so category subdirs are included) into
/// surfaces. The id is the path relative to the rules dir, without `.md`.
pub fn read_rule_surfaces(rules_dir: &Path, scope: &Scope, reach: &Reach) -> Vec<Surface> {
    let mut surfaces = Vec::new();
    collect_rule_surfaces(rules_dir, rules_dir, scope, reach, &mut surfaces);
    surfaces
}

fn collect_rule_surfaces(
    root: &Path,
    dir: &Path,
    scope: &Scope,
    reach: &Reach,
    out: &mut Vec<Surface>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !reach.admits_path(&path) {
            continue;
        }
        if path.is_dir() {
            collect_rule_surfaces(root, &path, scope, reach, out);
        } else if path.extension().is_some_and(|ext| ext == "md")
            && let Ok(content) = fs::read_to_string(&path)
        {
            let id = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .with_extension("")
                .to_string_lossy()
                .into_owned();
            out.push(rule_surface(
                &id,
                &path.display().to_string(),
                &content,
                scope,
            ));
        }
    }
}

/// How many hops of `@import` Claude Code follows from a `CLAUDE.md`; a file
/// further away is never injected, so it is never weighed either.
const MAX_IMPORT_HOPS: usize = 5;

/// The raw `@path` imports a `CLAUDE.md` names, in order. An import is an `@`
/// opening a whitespace-separated word — so an e-mail address is not one — and
/// is not evaluated inside a code span or fenced block, where `@` is just text
/// (`docs/specs/config-format.md`).
fn import_refs(content: &str) -> Vec<&str> {
    let mut refs = Vec::new();
    let mut fence: Option<&str> = None;
    for line in content.lines() {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m));
        match (fence, marker) {
            (None, Some(open)) => fence = Some(open),
            (Some(open), Some(close)) if open == close => fence = None,
            _ => {}
        }
        if fence.is_some() || marker.is_some() {
            continue;
        }
        // Even-indexed pieces between backticks are outside any code span.
        for prose in line.split('`').step_by(2) {
            refs.extend(
                prose
                    .split_whitespace()
                    .filter_map(|word| word.strip_prefix('@'))
                    .filter(|path| !path.is_empty()),
            );
        }
    }
    refs
}

/// Where a `CLAUDE.md` `@import` may lead.
///
/// Config of this machine (`Reach::local`) imports what it names: `~/` from
/// the home directory, an absolute path as written. Config read through
/// `--map-path` rules (`Reach::mapped`) was written on another machine, so its
/// `~/` and absolute imports name *that* machine's files: they go through the
/// rules, and one no rule matches is absent. A relative import, or a link, that
/// resolves outside every rule's target and the config root is absent too —
/// read here, it would be some file of this machine's that merely shares the
/// name — and so is any other config file (skill, rule, agent, MCP, settings)
/// linked out of them (`docs/specs/config-format.md`).
pub struct Reach<'a> {
    home: Option<&'a Path>,
    map: Option<&'a PathMap>,
    boundary: Vec<PathBuf>,
}

impl<'a> Reach<'a> {
    pub fn local(home: Option<&'a Path>) -> Self {
        Self {
            home,
            map: None,
            boundary: Vec::new(),
        }
    }

    /// `local` when `map` has no rules — the inputs are this machine's own.
    pub fn mapped(map: &'a PathMap, config_root: &Path, home: Option<&'a Path>) -> Self {
        if map.is_empty() {
            return Self::local(home);
        }
        let boundary = map
            .targets()
            .chain(std::iter::once(config_root))
            .filter_map(|dir| fs::canonicalize(dir).ok())
            .collect();
        Self {
            home: None,
            map: Some(map),
            boundary,
        }
    }

    /// Where an `@path` import points: relative to the importing file's
    /// directory, `~/` to the home directory, an absolute path as written —
    /// each through the rules when there are any.
    fn resolve_import(&self, raw: &str, base_dir: &Path) -> Option<PathBuf> {
        if let Some(map) = self.map {
            if is_recorded_absolute(raw) {
                return map.local(raw);
            }
            // Written on Windows, `docs\guide.md` is two components, not one
            // name holding a backslash as it may be on POSIX.
            return Some(match map.records_windows() {
                true => base_dir.join(raw.replace('\\', "/")),
                false => base_dir.join(raw),
            });
        }
        match raw.strip_prefix("~/") {
            Some(rest) => Some(self.home?.join(rest)),
            None => Some(base_dir.join(raw)),
        }
    }

    /// Whether a canonical path may be read.
    fn admits(&self, resolved: &Path) -> bool {
        self.map.is_none() || self.boundary.iter().any(|dir| resolved.starts_with(dir))
    }

    /// Whether `path` may be read, once its links are resolved. Under rules,
    /// one that does not resolve is not admitted — there is nothing to read.
    fn admits_path(&self, path: &Path) -> bool {
        if self.map.is_none() {
            return true;
        }
        fs::canonicalize(path).is_ok_and(|resolved| self.admits(&resolved))
    }
}

/// Read the `CLAUDE.md` / `AGENTS.md` files of one scope, plus everything they
/// `@import`, into surfaces. Each `(path, id)` that exists becomes a surface;
/// each file reached through imports becomes its own surface too, with id
/// `@<path>` (relative to the importing top-level file's directory when inside
/// it), so the always-on cost lands on the file that carries it and can be
/// pruned file by file. Every file is weighed once however many times it is
/// reached — by symlink, by a second import, by a cycle — because Claude Code
/// injects it once (`docs/specs/config-format.md`).
pub fn read_claude_md_surfaces(
    files: &[(&Path, &str)],
    scope: &Scope,
    home: Option<&Path>,
) -> Vec<Surface> {
    read_claude_md_surfaces_reaching(files, scope, &Reach::local(home))
}

/// `read_claude_md_surfaces` with the imports `reach` allows.
pub fn read_claude_md_surfaces_reaching(
    files: &[(&Path, &str)],
    scope: &Scope,
    reach: &Reach,
) -> Vec<Surface> {
    walk_claude_md(files, scope, reach, &HashSet::new())
}

/// `read_claude_md_surfaces`, except that a file whose resolved path is in
/// `weighed_elsewhere` is not catalogued — another scope already weighs it —
/// while its imports are still followed, because a relative import resolves
/// against the path it was reached by and can lead to files the other scope
/// never reads.
fn walk_claude_md(
    files: &[(&Path, &str)],
    scope: &Scope,
    reach: &Reach,
    weighed_elsewhere: &HashSet<PathBuf>,
) -> Vec<Surface> {
    let mut seen = HashSet::new();
    let mut surfaces = Vec::new();
    let mut pending = Vec::new();
    for &(path, id) in files {
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if !reach.admits(&resolved) || !seen.insert(resolved.clone()) {
            continue;
        }
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        if !weighed_elsewhere.contains(&resolved) {
            surfaces.push(claude_md_surface(
                id,
                &path.display().to_string(),
                &content,
                scope,
            ));
        }
        let root = path.parent().unwrap_or(Path::new("")).to_path_buf();
        pending.push((path.to_path_buf(), content, root, 0));
    }
    // Breadth-first, so a file reachable at several depths is met at the
    // shallowest one and the hop limit cuts exactly where Claude Code does.
    let mut cursor = 0;
    while let Some((path, content, root, hops)) = pending.get(cursor).cloned() {
        cursor += 1;
        if hops == MAX_IMPORT_HOPS {
            continue;
        }
        let base_dir = path.parent().unwrap_or(Path::new(""));
        for raw in import_refs(&content) {
            let Some(target) = reach.resolve_import(raw, base_dir) else {
                continue;
            };
            let Ok(resolved) = fs::canonicalize(&target) else {
                continue;
            };
            if !resolved.is_file() || !reach.admits(&resolved) || !seen.insert(resolved.clone()) {
                continue;
            }
            let Ok(imported) = fs::read_to_string(&target) else {
                continue;
            };
            if !weighed_elsewhere.contains(&resolved) {
                let shown = target.strip_prefix(&root).unwrap_or(&target);
                surfaces.push(claude_md_surface(
                    &format!("@{}", shown.display()),
                    &target.display().to_string(),
                    &imported,
                    scope,
                ));
            }
            pending.push((target, imported, root.clone(), hops + 1));
        }
    }
    surfaces
}

/// Read one project's installed config into surfaces, every one stamped with
/// that project's scope. Mirrors the global layout under `<root>/.claude`, plus
/// the in-repo `CLAUDE.md` / `AGENTS.md` (with their `@import`s) and
/// `.mcp.json` (`docs/specs/config-format.md`). `home` resolves a `~/` import.
/// A root with none of these yields nothing.
///
/// `config_root` is the global config root (`claude_config_dir`). Whatever in
/// the project resolves to it — the whole `.claude` of a session run from the
/// home directory, or a file the global `CLAUDE.md` already puts in context —
/// is global config already and is not catalogued a second time under the
/// project.
pub fn read_project_surfaces(
    root: &Path,
    project: &str,
    home: Option<&Path>,
    config_root: Option<&Path>,
) -> Vec<Surface> {
    read_project_surfaces_reaching(root, project, &Reach::local(home), config_root)
}

/// `read_project_surfaces` with the imports `reach` allows.
pub fn read_project_surfaces_reaching(
    root: &Path,
    project: &str,
    reach: &Reach,
    config_root: Option<&Path>,
) -> Vec<Surface> {
    let scope = Scope::Project(project.to_string());
    let claude = root.join(".claude");
    let mut surfaces = Vec::new();
    if !config_root.is_some_and(|config| same_file(&claude, config)) {
        surfaces.extend(read_skill_surfaces(&claude.join("skills"), &scope, reach));
        surfaces.extend(read_rule_surfaces(&claude.join("rules"), &scope, reach));
        surfaces.extend(read_agent_surfaces(&claude.join("agents"), &scope, reach));
    }
    surfaces.extend(read_mcp_server_surfaces(
        &root.join(".mcp.json"),
        &scope,
        reach,
    ));
    surfaces.extend(read_hook_surfaces(
        &[
            claude.join("settings.json"),
            claude.join("settings.local.json"),
        ],
        &scope,
        reach,
    ));
    // A repo that serves both agent conventions usually ships `AGENTS.md` as a
    // symlink to `CLAUDE.md`; listing `CLAUDE.md` first makes it the one that
    // is reported when the pair resolves to one file.
    let (claude_md, agents_md) = (root.join("CLAUDE.md"), root.join("AGENTS.md"));
    surfaces.extend(walk_claude_md(
        &[(&claude_md, "CLAUDE.md"), (&agents_md, "AGENTS.md")],
        &scope,
        reach,
        &global_claude_md_files(config_root, reach),
    ));
    surfaces
}

/// The resolved paths of every file the global `CLAUDE.md` puts in context —
/// itself and its imports — which the global scope already weighs.
fn global_claude_md_files(config_root: Option<&Path>, reach: &Reach) -> HashSet<PathBuf> {
    let Some(config_root) = config_root else {
        return HashSet::new();
    };
    read_claude_md_surfaces_reaching(
        &[(&config_root.join("CLAUDE.md"), "global")],
        &Scope::Global,
        reach,
    )
    .iter()
    .filter_map(|surface| fs::canonicalize(&surface.config_path).ok())
    .collect()
}

/// Whether two paths name one file or directory once symlinks, `..` and
/// separator spelling are resolved. A path that does not exist names nothing,
/// so it matches nothing.
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Read MCP server declarations from an `mcp.json` (top-level `mcpServers`
/// object) into surfaces. The tool-schema cost is dynamic and not on disk, so
/// `static_tokens` is unknown (`None`) — see `docs/specs/config-format.md`.
pub fn read_mcp_server_surfaces(mcp_json: &Path, scope: &Scope, reach: &Reach) -> Vec<Surface> {
    if !reach.admits_path(mcp_json) {
        return Vec::new();
    }
    let Ok(text) = fs::read_to_string(mcp_json) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let Some(servers) = value.get("mcpServers").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    servers
        .keys()
        .map(|name| Surface {
            kind: "mcp_server".to_string(),
            // The catalog id must match the usage id, which is extracted from a
            // tool name (`mcp__<server>__…`) where Claude Code has already
            // sanitized the server name. Apply the same sanitization here so a
            // server like `grafana:prod` joins its `grafana_prod` usage instead
            // of showing up as both UNUSED (catalog) and ORPHANED (usage).
            id: sanitize_mcp_server_id(name),
            scope: scope.clone(),
            config_path: mcp_json.display().to_string(),
            static_tokens: None,
            // Its schema is loaded every session, but the weight is unknowable
            // from local config — unknown, never a false zero.
            startup_tokens: None,
            load_mode: LoadMode::ToolSchema,
            attrs: Vec::new(),
        })
        .collect()
}

/// Parse the `hooks` of one `settings.json` into surfaces, one per entry of
/// `hooks.<Event>[].hooks[]`. The id is the core's `<Event>[<matcher>]
/// <command>` (`HookDef::id`); an entry with no `command` is named by its type.
/// A hook injects no text of its own, so its weight is unknown and its startup
/// cost zero (`docs/specs/config-format.md`). Unreadable text yields nothing.
pub fn hook_surfaces(settings: &str, config_path: &str, scope: &Scope) -> Vec<Surface> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(settings) else {
        return Vec::new();
    };
    let Some(events) = value.get("hooks").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut surfaces = Vec::new();
    for (event, groups) in events {
        for group in groups.as_array().into_iter().flatten() {
            let matcher = group
                .get("matcher")
                .and_then(|m| m.as_str())
                .map(String::from);
            for hook in group
                .get("hooks")
                .and_then(|h| h.as_array())
                .into_iter()
                .flatten()
            {
                let command = match hook.get("command").and_then(|c| c.as_str()) {
                    Some(command) => command.to_string(),
                    // Named by what it runs, so two such hooks in one place stay
                    // two surfaces rather than collapsing into one type label.
                    None => {
                        let kind = hook.get("type").and_then(|t| t.as_str()).unwrap_or("?");
                        let body = ["prompt", "url"]
                            .into_iter()
                            .find_map(|key| hook.get(key).and_then(|v| v.as_str()))
                            .unwrap_or_default();
                        format!("({kind}) {}", hook_body_label(body))
                            .trim_end()
                            .to_string()
                    }
                };
                let def = HookDef {
                    event: event.clone(),
                    matcher: matcher.clone(),
                    command,
                };
                surfaces.push(Surface {
                    kind: "hook".to_string(),
                    id: def.id(),
                    scope: scope.clone(),
                    config_path: config_path.to_string(),
                    static_tokens: None,
                    startup_tokens: Some(0),
                    load_mode: LoadMode::OnDemand,
                    attrs: Vec::new(),
                });
            }
        }
    }
    surfaces
}

/// A no-command hook's definition as an id fragment: whitespace-collapsed, and
/// past 80 characters cut and suffixed with a hash of the whole text, so two
/// definitions sharing a long opening stay two hooks. The hash need not be
/// stable across releases — ids are rebuilt from config on every analyze and
/// nothing stored is keyed by them.
fn hook_body_label(body: &str) -> String {
    use std::hash::{Hash, Hasher};
    const SHOWN: usize = 80;
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= SHOWN {
        return collapsed;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    collapsed.hash(&mut hasher);
    let shown: String = collapsed.chars().take(SHOWN).collect();
    format!("{shown}… #{:08x}", hasher.finish() as u32)
}

/// Read the hooks of every settings file of one scope, in order. A hook
/// declared in more than one of them (a project's shared and local settings)
/// is one surface, kept from the first file. A file `reach` does not admit is
/// skipped.
pub fn read_hook_surfaces(
    settings_files: &[PathBuf],
    scope: &Scope,
    reach: &Reach,
) -> Vec<Surface> {
    let mut seen = HashSet::new();
    settings_files
        .iter()
        .filter(|path| reach.admits_path(path))
        .filter_map(|path| Some((path, fs::read_to_string(path).ok()?)))
        .flat_map(|(path, text)| hook_surfaces(&text, &path.display().to_string(), scope))
        .filter(|surface| seen.insert(surface.id.clone()))
        .collect()
}

/// Sanitize an MCP server name to the id form Claude Code uses in tool names:
/// characters outside `[A-Za-z0-9_-]` (notably `:`) become `_`.
pub fn sanitize_mcp_server_id(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Read every `<name>.md` (recursively) as `(id, path, content)`, id being the
/// file stem. A file `reach` does not admit is skipped.
fn read_markdown_files(dir: &Path, reach: &Reach) -> Vec<(String, String, String)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") && reach.admits_path(&path) {
                let id = path.file_stem()?.to_str()?.to_string();
                let content = fs::read_to_string(&path).ok()?;
                Some((id, path.display().to_string(), content))
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_config_dir_is_dot_claude_under_home() {
        assert_eq!(
            claude_config_dir(None, Some(Path::new("/tmp/example/home"))),
            Some(PathBuf::from("/tmp/example/home/.claude"))
        );
    }

    #[test]
    fn claude_config_dir_prefers_an_explicit_config_dir_over_home() {
        assert_eq!(
            claude_config_dir(
                Some(Path::new("/tmp/example/cfg")),
                Some(Path::new("/tmp/example/home"))
            ),
            Some(PathBuf::from("/tmp/example/cfg"))
        );
    }

    #[test]
    fn claude_config_dir_falls_back_to_home_for_an_empty_config_dir() {
        assert_eq!(
            claude_config_dir(Some(Path::new("")), Some(Path::new("/tmp/example/home"))),
            Some(PathBuf::from("/tmp/example/home/.claude"))
        );
    }

    #[test]
    fn claude_config_dir_without_a_home_has_no_answer() {
        assert_eq!(claude_config_dir(None, None), None);
    }

    #[test]
    fn approx_tokens_is_about_four_chars_each() {
        assert_eq!(approx_tokens(""), 0);
        assert_eq!(approx_tokens("abcd"), 1);
        assert_eq!(approx_tokens("abcde"), 2); // rounds up
    }

    #[test]
    fn skill_surface_weighs_the_whole_file_and_loads_by_description() {
        let surface = skill_surface(
            "git-commit",
            "/tmp/skills/git-commit/SKILL.md",
            "12345678", // 8 chars -> 2 tokens
            &Scope::Global,
        );

        assert_eq!(surface.kind, "skill");
        assert_eq!(surface.id, "git-commit");
        assert_eq!(surface.scope, Scope::Global);
        assert_eq!(surface.static_tokens, Some(2));
        assert_eq!(surface.load_mode, LoadMode::StartupDescription);
    }

    #[test]
    fn a_skill_pays_only_its_description_at_startup() {
        // The body is loaded on invocation, so the startup cost is the
        // description alone — 25 chars, ~7 tokens — not the 1000-char file.
        let content = format!(
            "---\nname: repro\ndescription: short startup description\n---\n{}",
            "x".repeat(1000)
        );
        let surface = skill_surface(
            "repro",
            "/tmp/skills/repro/SKILL.md",
            &content,
            &Scope::Global,
        );

        assert_eq!(surface.startup_tokens, Some(7));
        assert_eq!(surface.static_tokens, Some(approx_tokens(&content)));
    }

    #[test]
    fn a_description_less_skill_costs_nothing_at_startup() {
        let surface = skill_surface(
            "bare",
            "/tmp/skills/bare/SKILL.md",
            "# body",
            &Scope::Global,
        );
        assert_eq!(surface.startup_tokens, Some(0));
    }

    #[test]
    fn a_quoted_or_folded_description_is_read_like_any_other() {
        let quoted = "---\ndescription: \"abcdefgh\"\n---\nbody";
        assert_eq!(frontmatter_description(quoted).as_deref(), Some("abcdefgh"));
        // A folded block scalar spreads the description over the indented lines
        // that follow; all of it is startup-loaded text.
        let folded = "---\ndescription: >-\n  abcd\n  efgh\n---\nbody";
        assert_eq!(
            frontmatter_description(folded).as_deref(),
            Some("abcd efgh")
        );
        // No frontmatter at all, and a frontmatter without the key.
        assert_eq!(frontmatter_description("# body"), None);
        assert_eq!(frontmatter_description("---\nname: x\n---\nbody"), None);
    }

    #[test]
    fn a_wrapped_description_keeps_its_continuation_lines() {
        // A plain scalar needs no `>` to wrap: YAML folds the indented lines
        // that follow into one value, and all of it is startup-loaded text.
        // Reading only the first line would understate the startup cost.
        let wrapped = "---\ndescription: abcd\n  efgh\n---\nbody";
        assert_eq!(
            frontmatter_description(wrapped).as_deref(),
            Some("abcd efgh")
        );
        // A quoted value may span lines too — the quotes belong to the folded
        // value, not to its first fragment.
        let quoted = "---\ndescription: \"abcd\n  efgh\"\n---\nbody";
        assert_eq!(
            frontmatter_description(quoted).as_deref(),
            Some("abcd efgh")
        );
    }

    #[test]
    fn only_a_line_that_is_just_dashes_closes_the_frontmatter() {
        // A value line merely starting with dashes must not end the block:
        // truncating there drops the keys below it, and for a rule that means
        // losing `paths:` — which flips its load mode, not just its weight.
        let content = "---\nname: x\n---nope\ndescription: abcd\n---\nbody";
        assert_eq!(frontmatter_description(content).as_deref(), Some("abcd"));
        let ruled = "---\n---nope\npaths:\n  - \"src/**\"\n---\nbody";
        assert_eq!(
            rule_surface("r", "/c/r.md", ruled, &Scope::Global).load_mode,
            LoadMode::PathConditional
        );
        // CRLF frontmatter reads the same.
        let crlf = "---\r\ndescription: abcd\r\n---\r\nbody";
        assert_eq!(frontmatter_description(crlf).as_deref(), Some("abcd"));
    }

    #[test]
    fn an_inline_comment_is_not_part_of_the_description() {
        // Claude Code loads what YAML says the value is, and YAML drops a
        // whitespace-preceded `#` — counting it would weigh text no session
        // ever sees.
        let commented = "---\ndescription: Real text # not the description\n---\nbody";
        assert_eq!(
            frontmatter_description(commented).as_deref(),
            Some("Real text")
        );
        // Any whitespace opens a comment, not only a space.
        let tabbed = "---\ndescription: Real text\t# not the description\n---\nbody";
        assert_eq!(
            frontmatter_description(tabbed).as_deref(),
            Some("Real text")
        );
        // Inside quotes, and inside a block scalar, a `#` is literal text.
        let quoted = "---\ndescription: \"a # b\"\n---\nbody";
        assert_eq!(frontmatter_description(quoted).as_deref(), Some("a # b"));
        let block = "---\ndescription: |\n  a # b\n---\nbody";
        assert_eq!(frontmatter_description(block).as_deref(), Some("a # b"));
    }

    #[test]
    fn an_agent_pays_only_its_description_at_startup() {
        let content = "---\ndescription: abcdefgh\n---\nlong body";
        let surface = agent_surface("explorer", "/c/explorer.md", content, &Scope::Global);
        assert_eq!(surface.startup_tokens, Some(2));
        assert_eq!(surface.static_tokens, Some(approx_tokens(content)));
    }

    #[test]
    fn an_agent_keeps_the_frontmatter_keys_that_shape_its_runs() {
        let content = "---\nname: explorer\ndescription: looks around\nmodel: sonnet # cheap\n\
                       omitClaudeMd: true\nautoCompactWindow: 50000\nexperimental:\n  cacheTtl: \"1h\"\n\
                       color: blue\n---\nbody";
        let surface = agent_surface("explorer", "/c/explorer.md", content, &Scope::Global);
        assert_eq!(
            surface.attrs,
            vec![
                ("autoCompactWindow".to_string(), "50000".to_string()),
                ("experimental.cacheTtl".to_string(), "1h".to_string()),
                ("model".to_string(), "sonnet".to_string()),
                ("omitClaudeMd".to_string(), "true".to_string()),
            ]
        );
    }

    #[test]
    fn a_quoted_agent_value_drops_the_comment_after_its_closing_quote() {
        let content = "---\ndescription: x\nmodel: \"inherit\" # follow caller\n---\nbody";
        let surface = agent_surface("explorer", "/c/explorer.md", content, &Scope::Global);
        assert_eq!(
            surface.attrs,
            vec![("model".to_string(), "inherit".to_string())]
        );
    }

    #[test]
    fn an_agent_declaring_none_of_those_keys_has_no_attrs() {
        let content = "---\ndescription: looks around\n---\nmodel: not frontmatter";
        let surface = agent_surface("explorer", "/c/explorer.md", content, &Scope::Global);
        assert!(surface.attrs.is_empty());
    }

    #[test]
    fn an_indented_model_key_belongs_to_a_nested_mapping() {
        let content = "---\ndescription: x\nhooks:\n  model: haiku\n---\nbody";
        let surface = agent_surface("explorer", "/c/explorer.md", content, &Scope::Global);
        assert!(surface.attrs.is_empty());
    }

    #[test]
    fn an_always_on_rule_pays_its_whole_text_at_startup() {
        let surface = rule_surface("convention", "/cfg/convention.md", "abcd", &Scope::Global);
        assert_eq!(surface.startup_tokens, Some(1));
        assert_eq!(surface.static_tokens, Some(1));
    }

    #[test]
    fn a_path_conditional_rule_pays_nothing_until_it_fires() {
        let content = "---\npaths:\n  - \"src/**/*.rs\"\n---\n# Rule body";
        let surface = rule_surface("spec-sync", "/cfg/spec-sync.md", content, &Scope::Global);
        assert_eq!(surface.startup_tokens, Some(0));
        assert_eq!(surface.static_tokens, Some(approx_tokens(content)));
    }

    #[test]
    fn claude_md_pays_its_whole_text_at_startup() {
        let surface = claude_md_surface("global", "/c/CLAUDE.md", "abcd", &Scope::Global);
        assert_eq!(surface.startup_tokens, Some(1));
    }

    #[test]
    fn an_mcp_server_startup_cost_is_unknown_not_zero() {
        let dir = std::env::temp_dir().join(format!("cclens-test-mcp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".mcp.json");
        fs::write(&path, r#"{"mcpServers":{"playwright":{}}}"#).unwrap();

        let surfaces = read_mcp_server_surfaces(&path, &Scope::Global, &Reach::local(None));
        fs::remove_dir_all(&dir).ok();

        assert_eq!(surfaces[0].startup_tokens, None);
    }

    #[test]
    fn a_rule_with_paths_frontmatter_is_path_conditional() {
        let content = "---\npaths:\n  - \"src/**/*.rs\"\n---\n# Rule body";
        let surface = rule_surface("spec-sync", "/cfg/spec-sync.md", content, &Scope::Global);
        assert_eq!(surface.kind, "rule");
        assert_eq!(surface.load_mode, LoadMode::PathConditional);
    }

    #[test]
    fn a_rule_without_paths_is_always_on() {
        let content = "---\ndescription: a thing\n---\n# Body";
        let surface = rule_surface("convention", "/cfg/convention.md", content, &Scope::Global);
        assert_eq!(surface.load_mode, LoadMode::StartupFull);
    }

    #[test]
    fn a_rule_with_no_frontmatter_is_always_on() {
        let surface = rule_surface("plain", "/cfg/plain.md", "# Just a heading", &Scope::Global);
        assert_eq!(surface.load_mode, LoadMode::StartupFull);
    }

    #[test]
    fn mcp_server_id_is_sanitized_to_match_tool_name_usage() {
        // A `grafana:prod` config key must become `grafana_prod` so it joins the
        // usage extracted from `mcp__grafana_prod__...` tool names.
        assert_eq!(sanitize_mcp_server_id("grafana:prod"), "grafana_prod");
        assert_eq!(
            sanitize_mcp_server_id("grafana:unofficial-economy-production"),
            "grafana_unofficial-economy-production"
        );
        // Already-clean names are unchanged.
        assert_eq!(sanitize_mcp_server_id("playwright"), "playwright");
    }

    #[test]
    fn read_project_surfaces_walks_the_project_layout() {
        // A synthetic project directory (privacy rule: fixtures are fabricated).
        let root = std::env::temp_dir().join(format!("cclens-test-project-{}", std::process::id()));
        let claude = root.join(".claude");
        fs::create_dir_all(claude.join("skills/deploy")).unwrap();
        fs::write(claude.join("skills/deploy/SKILL.md"), "deploy skill").unwrap();
        fs::create_dir_all(claude.join("rules")).unwrap();
        fs::write(claude.join("rules/tdd.md"), "# tdd").unwrap();
        fs::write(root.join("CLAUDE.md"), "project claude md").unwrap();
        fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"playwright":{}}}"#,
        )
        .unwrap();

        let surfaces = read_project_surfaces(&root, "alpha", None, None);
        fs::remove_dir_all(&root).ok();

        let has = |kind: &str, id: &str| surfaces.iter().any(|s| s.kind == kind && s.id == id);
        assert!(
            surfaces
                .iter()
                .all(|s| s.scope == Scope::Project("alpha".to_string()))
        );
        assert!(has("skill", "deploy"));
        assert!(has("rule", "tdd"));
        assert!(has("claude_md", "CLAUDE.md"));
        assert!(has("mcp_server", "playwright"));
    }

    #[cfg(unix)]
    #[test]
    fn an_agents_md_symlinked_to_claude_md_is_one_surface() {
        // A repo serving both agent conventions ships AGENTS.md as a symlink to
        // CLAUDE.md. Claude Code injects that content once, so counting both
        // paths would double the always-on figure and suggest deleting a link
        // that costs nothing.
        let root = std::env::temp_dir().join(format!(
            "cclens-test-symlink-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        // Start from an empty directory: a leftover AGENTS.md from an aborted
        // run would make the symlink below fail with AlreadyExists.
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("CLAUDE.md"), "project claude md").unwrap();
        std::os::unix::fs::symlink("CLAUDE.md", root.join("AGENTS.md")).unwrap();

        let surfaces = read_project_surfaces(&root, "alpha", None, None);
        fs::remove_dir_all(&root).ok();

        let claude_mds: Vec<_> = surfaces.iter().filter(|s| s.kind == "claude_md").collect();
        assert_eq!(claude_mds.len(), 1);
        assert_eq!(claude_mds[0].id, "CLAUDE.md");
    }

    #[cfg(unix)]
    #[test]
    fn an_agents_md_of_its_own_stays_a_separate_surface() {
        // Only the *same file* is deduplicated: a standalone AGENTS.md is real
        // extra always-on context.
        let root = std::env::temp_dir().join(format!(
            "cclens-test-distinct-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        // Start from an empty directory: a leftover symlinked AGENTS.md from an
        // aborted run would write through to CLAUDE.md and hide the two files.
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("CLAUDE.md"), "project claude md").unwrap();
        fs::write(root.join("AGENTS.md"), "project agents md").unwrap();

        let surfaces = read_project_surfaces(&root, "alpha", None, None);
        fs::remove_dir_all(&root).ok();

        let mut ids: Vec<_> = surfaces
            .iter()
            .filter(|s| s.kind == "claude_md")
            .map(|s| s.id.as_str())
            .collect();
        ids.sort();
        assert_eq!(ids, ["AGENTS.md", "CLAUDE.md"]);
    }

    #[test]
    fn declared_targets_read_as_an_inline_list_a_block_list_or_a_scalar() {
        let inline = "---\ncclens-targets: [edit-precondition, \"path-not-found\"]\n---\nbody";
        assert_eq!(
            frontmatter_targets(inline),
            ["edit-precondition", "path-not-found"]
        );
        let block = "---\npaths:\n  - \"src/**\"\ncclens-targets:\n  - blocked-by-hook # sed/awk\n  - timeout\ndescription: x\n---\n";
        assert_eq!(frontmatter_targets(block), ["blocked-by-hook", "timeout"]);
        let quoted = "---\ncclens-targets:\n  - \"timeout\" # why\n  - 'path-not-found'\n---\n";
        assert_eq!(frontmatter_targets(quoted), ["timeout", "path-not-found"]);
        let quoted_scalar = "---\ncclens-targets: \"timeout\" # why\n---\n";
        assert_eq!(frontmatter_targets(quoted_scalar), ["timeout"]);
        let commented = "---\ncclens-targets:\n  # what the rule is for\n  - timeout\n\n  - path-not-found\nname: x\n---\n";
        assert_eq!(
            frontmatter_targets(commented),
            ["timeout", "path-not-found"]
        );
        let scalar = "---\ncclens-targets: timeout\n---\n";
        assert_eq!(frontmatter_targets(scalar), ["timeout"]);
    }

    #[test]
    fn no_declaration_means_no_targets() {
        assert!(frontmatter_targets("# rule body").is_empty());
        assert!(frontmatter_targets("---\npaths:\n  - x\n---\n").is_empty());
        assert!(frontmatter_targets("---\ncclens-targets: []\n---\n").is_empty());
    }

    /// An empty scratch directory unique to the calling test.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cclens-test-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_mapped_import_reads_the_copy_and_never_this_machine() {
        let tmp = fs::canonicalize(scratch_dir("mapped-import")).unwrap();
        let (copy, config, outside) =
            (tmp.join("copy"), tmp.join("config"), tmp.join("outside.md"));
        fs::create_dir_all(copy.join("notes")).unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::write(&outside, "this machine's file").unwrap();
        fs::write(copy.join("notes/a.md"), "remote notes").unwrap();
        fs::write(copy.join("shared.md"), "remote shared").unwrap();
        fs::write(
            config.join("CLAUDE.md"),
            format!(
                "@/home/me/notes/a.md\n@~/shared.md\n@{}\n@../outside.md\n@/etc/hosts\n",
                outside.display()
            ),
        )
        .unwrap();
        let rule = |spec: String| crate::adapter::path_map::PathRule::parse(&spec).unwrap();
        let map = PathMap::new(vec![
            rule(format!("/home/me={}", copy.display())),
            rule(format!("~={}", copy.display())),
        ]);
        let reach = Reach::mapped(&map, &config, None);
        let top = config.join("CLAUDE.md");
        let mut paths: Vec<String> =
            read_claude_md_surfaces_reaching(&[(&top, "global")], &Scope::Global, &reach)
                .into_iter()
                .map(|surface| surface.config_path)
                .collect();
        paths.sort();
        let mut expected = vec![
            top.display().to_string(),
            copy.join("notes/a.md").display().to_string(),
            copy.join("shared.md").display().to_string(),
        ];
        expected.sort();
        assert_eq!(paths, expected);
        fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn a_windows_relative_import_reads_the_copy_whatever_its_separators() {
        let tmp = fs::canonicalize(scratch_dir("windows-import")).unwrap();
        let (copy, config) = (tmp.join("copy"), tmp.join("config"));
        fs::create_dir_all(copy.join("docs")).unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::write(copy.join("docs/guide.md"), "guide").unwrap();
        fs::write(copy.join("CLAUDE.md"), r"@docs\guide.md").unwrap();
        let rule =
            crate::adapter::path_map::PathRule::parse(&format!(r"C:\Users\Me={}", copy.display()))
                .unwrap();
        let map = PathMap::new(vec![rule]);
        let reach = Reach::mapped(&map, &config, None);
        let top = copy.join("CLAUDE.md");
        let paths: Vec<String> =
            read_claude_md_surfaces_reaching(&[(&top, "CLAUDE.md")], &Scope::Global, &reach)
                .into_iter()
                .map(|surface| surface.config_path)
                .collect();
        assert_eq!(
            paths,
            [
                top.display().to_string(),
                copy.join("docs/guide.md").display().to_string()
            ]
        );
        fs::remove_dir_all(&tmp).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_mapped_project_never_reads_config_linked_out_of_the_copy() {
        let tmp = fs::canonicalize(scratch_dir("mapped-links")).unwrap();
        let (copy, config, outside) = (tmp.join("copy"), tmp.join("config"), tmp.join("outside"));
        let root = copy.join("app");
        let claude = root.join(".claude");
        fs::create_dir_all(claude.join("skills/inside")).unwrap();
        fs::create_dir_all(claude.join("rules")).unwrap();
        fs::create_dir_all(claude.join("agents")).unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::write(claude.join("skills/inside/SKILL.md"), "inside").unwrap();
        fs::write(claude.join("rules/inside.md"), "inside").unwrap();
        // This machine's config, which the copy links to.
        fs::create_dir_all(outside.join("skill")).unwrap();
        fs::create_dir_all(outside.join("rules")).unwrap();
        fs::write(outside.join("skill/SKILL.md"), "outside").unwrap();
        fs::write(outside.join("rules/linked-dir.md"), "outside").unwrap();
        fs::write(outside.join("rule.md"), "outside").unwrap();
        fs::write(outside.join("agent.md"), "outside").unwrap();
        fs::write(outside.join("mcp.json"), r#"{"mcpServers":{"local":{}}}"#).unwrap();
        fs::write(
            outside.join("settings.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x"}]}]}}"#,
        )
        .unwrap();
        let link = std::os::unix::fs::symlink;
        link(outside.join("skill"), claude.join("skills/outside")).unwrap();
        link(outside.join("rules"), claude.join("rules/linked")).unwrap();
        link(outside.join("rule.md"), claude.join("rules/outside.md")).unwrap();
        link(outside.join("agent.md"), claude.join("agents/outside.md")).unwrap();
        link(outside.join("mcp.json"), root.join(".mcp.json")).unwrap();
        link(outside.join("settings.json"), claude.join("settings.json")).unwrap();

        let rule =
            crate::adapter::path_map::PathRule::parse(&format!("/home/me={}", copy.display()))
                .unwrap();
        let map = PathMap::new(vec![rule]);
        let mut ids: Vec<String> = read_project_surfaces_reaching(
            &root,
            "app",
            &Reach::mapped(&map, &config, None),
            Some(&config),
        )
        .into_iter()
        .map(|surface| format!("{}:{}", surface.kind, surface.id))
        .collect();
        ids.sort();
        assert_eq!(ids, ["rule:inside", "skill:inside"]);
        // Read as this machine's own config, the links are followed as ever.
        assert_eq!(
            read_project_surfaces(&root, "app", None, Some(&config)).len(),
            8
        );
        fs::remove_dir_all(&tmp).ok();
    }

    /// A synthetic home whose `.claude` holds one skill, rule and agent, plus a
    /// `CLAUDE.md` of its own at the home root.
    fn home_with_global_config(name: &str) -> PathBuf {
        let home = scratch_dir(name);
        let claude = home.join(".claude");
        fs::create_dir_all(claude.join("skills/deploy")).unwrap();
        fs::write(claude.join("skills/deploy/SKILL.md"), "deploy skill").unwrap();
        fs::create_dir_all(claude.join("rules")).unwrap();
        fs::write(claude.join("rules/tdd.md"), "# tdd").unwrap();
        fs::create_dir_all(claude.join("agents")).unwrap();
        fs::write(claude.join("agents/explorer.md"), "explorer agent").unwrap();
        fs::write(claude.join("CLAUDE.md"), "global claude md").unwrap();
        home
    }

    fn kinds_and_ids(surfaces: &[Surface]) -> Vec<(&str, &str)> {
        let mut pairs: Vec<_> = surfaces
            .iter()
            .map(|s| (s.kind.as_str(), s.id.as_str()))
            .collect();
        pairs.sort();
        pairs
    }

    #[test]
    fn a_project_whose_claude_dir_is_the_config_root_adds_no_copy_of_it() {
        // A session run from $HOME has $HOME as its root; reading $HOME/.claude
        // as project config would duplicate every global surface as a project
        // row that shadows the global one for that project's sessions.
        let home = home_with_global_config("home-root");

        let surfaces = read_project_surfaces(&home, "home", None, Some(&home.join(".claude")));
        fs::remove_dir_all(&home).ok();

        assert_eq!(kinds_and_ids(&surfaces), []);
    }

    #[test]
    fn the_home_project_keeps_its_own_files_outside_the_config_root() {
        // $HOME/CLAUDE.md is a different file from ~/.claude/CLAUDE.md and is
        // loaded on top of it, so it remains that project's surface.
        let home = home_with_global_config("home-own-files");
        fs::write(home.join("CLAUDE.md"), "home claude md").unwrap();
        fs::write(
            home.join(".mcp.json"),
            r#"{"mcpServers":{"playwright":{}}}"#,
        )
        .unwrap();

        let surfaces = read_project_surfaces(&home, "home", None, Some(&home.join(".claude")));
        fs::remove_dir_all(&home).ok();

        assert_eq!(
            kinds_and_ids(&surfaces),
            [("claude_md", "CLAUDE.md"), ("mcp_server", "playwright")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_config_root_named_through_a_symlink_is_still_the_same_root() {
        // CLAUDE_CONFIG_DIR may name the tree through a symlink; the project's
        // `.claude` is the same directory all the same.
        let home = home_with_global_config("home-symlink");
        let link = home.join("config-link");
        std::os::unix::fs::symlink(home.join(".claude"), &link).unwrap();

        let surfaces = read_project_surfaces(&home, "home", None, Some(&link));
        fs::remove_dir_all(&home).ok();

        assert_eq!(kinds_and_ids(&surfaces), []);
    }

    #[test]
    fn a_home_claude_dir_is_project_config_when_the_config_root_is_elsewhere() {
        // With CLAUDE_CONFIG_DIR pointing elsewhere, Claude Code treats
        // $HOME/.claude as an ordinary project directory, and so do we.
        let home = home_with_global_config("home-elsewhere");
        let elsewhere = home.join("relocated");
        fs::create_dir_all(&elsewhere).unwrap();

        let surfaces = read_project_surfaces(&home, "home", None, Some(&elsewhere));
        fs::remove_dir_all(&home).ok();

        assert_eq!(
            kinds_and_ids(&surfaces),
            [("agent", "explorer"), ("rule", "tdd"), ("skill", "deploy")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_project_claude_md_linked_to_the_global_one_is_not_counted_again() {
        // A symlink into the config root is the global CLAUDE.md, which the
        // global scope already weighs.
        let home = home_with_global_config("home-md-link");
        std::os::unix::fs::symlink(".claude/CLAUDE.md", home.join("CLAUDE.md")).unwrap();

        let surfaces = read_project_surfaces(&home, "home", None, Some(&home.join(".claude")));
        fs::remove_dir_all(&home).ok();

        assert_eq!(kinds_and_ids(&surfaces), []);
    }

    #[cfg(unix)]
    #[test]
    fn imports_of_a_project_link_to_the_global_claude_md_are_still_followed() {
        // A relative import resolves against the link's own directory, so from
        // the project it can reach a file the global side never does.
        let home = home_with_global_config("home-md-link-import");
        fs::write(home.join(".claude/CLAUDE.md"), "@instructions.md").unwrap();
        fs::write(home.join("instructions.md"), "home instructions").unwrap();
        std::os::unix::fs::symlink(".claude/CLAUDE.md", home.join("CLAUDE.md")).unwrap();

        let surfaces = read_project_surfaces(&home, "home", None, Some(&home.join(".claude")));
        fs::remove_dir_all(&home).ok();

        assert_eq!(
            kinds_and_ids(&surfaces),
            [("claude_md", "@instructions.md")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_global_claude_md_already_imports_is_not_counted_again() {
        // A `~/` import resolves to one file from either side; the global scope
        // weighs it, so the project must not book it a second time.
        let home = home_with_global_config("home-md-link-shared");
        fs::write(home.join(".claude/CLAUDE.md"), "@~/shared.md").unwrap();
        fs::write(home.join("shared.md"), "shared instructions").unwrap();
        std::os::unix::fs::symlink(".claude/CLAUDE.md", home.join("CLAUDE.md")).unwrap();

        let surfaces =
            read_project_surfaces(&home, "home", Some(&home), Some(&home.join(".claude")));
        fs::remove_dir_all(&home).ok();

        assert_eq!(kinds_and_ids(&surfaces), []);
    }

    #[test]
    fn an_import_is_an_at_word_outside_code() {
        let content = "@a.md\nSee @b.md and @c.md for more.\nmail me@example.com\n\
                       `@inline.md` stays text\n```\n@fenced.md\n```\n@d.md";
        assert_eq!(import_refs(content), ["a.md", "b.md", "c.md", "d.md"]);
    }

    #[test]
    fn an_import_resolves_against_the_importing_file_or_home() {
        let base = Path::new("/tmp/example/cfg");
        let home = Some(Path::new("/tmp/example/home"));
        assert_eq!(
            Reach::local(home).resolve_import("docs/x.md", base),
            Some(PathBuf::from("/tmp/example/cfg/docs/x.md"))
        );
        assert_eq!(
            Reach::local(home).resolve_import("~/notes.md", base),
            Some(PathBuf::from("/tmp/example/home/notes.md"))
        );
        assert_eq!(
            Reach::local(home).resolve_import("/tmp/example/abs.md", base),
            Some(PathBuf::from("/tmp/example/abs.md"))
        );
        assert_eq!(Reach::local(None).resolve_import("~/notes.md", base), None);
    }

    #[test]
    fn imported_files_are_weighed_as_their_own_always_on_surfaces() {
        // A CLAUDE.md made only of import lines costs little itself; the
        // imported text is what every session pays, so it must be catalogued
        // rather than left to the unattributed residual.
        let dir = scratch_dir("imports");
        fs::create_dir_all(dir.join("parts")).unwrap();
        fs::write(dir.join("CLAUDE.md"), "@parts/a.md\n@missing.md\n").unwrap();
        fs::write(
            dir.join("parts/a.md"),
            format!("{}\n@b.md", "x".repeat(400)),
        )
        .unwrap();
        fs::write(dir.join("parts/b.md"), "y".repeat(40)).unwrap();

        let surfaces =
            read_claude_md_surfaces(&[(&dir.join("CLAUDE.md"), "global")], &Scope::Global, None);
        fs::remove_dir_all(&dir).ok();

        let found: Vec<_> = surfaces
            .iter()
            .map(|s| (s.id.as_str(), s.startup_tokens, s.load_mode))
            .collect();
        assert_eq!(
            found,
            [
                ("global", Some(6), LoadMode::StartupFull),
                ("@parts/a.md", Some(102), LoadMode::StartupFull),
                ("@parts/b.md", Some(10), LoadMode::StartupFull),
            ]
        );
    }

    #[test]
    fn a_file_reached_twice_or_in_a_cycle_is_weighed_once() {
        let dir = scratch_dir("import-cycle");
        fs::write(dir.join("CLAUDE.md"), "@a.md @a.md").unwrap();
        fs::write(dir.join("a.md"), "@CLAUDE.md").unwrap();

        let surfaces =
            read_claude_md_surfaces(&[(&dir.join("CLAUDE.md"), "global")], &Scope::Global, None);
        fs::remove_dir_all(&dir).ok();

        let ids: Vec<_> = surfaces.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["global", "@a.md"]);
    }

    #[test]
    fn imports_beyond_the_hop_limit_are_not_weighed() {
        // CLAUDE.md -> 1 -> 2 -> 3 -> 4 -> 5 -> 6: the sixth hop is never
        // injected, so it must not be counted as always-on cost.
        let dir = scratch_dir("import-depth");
        fs::write(dir.join("CLAUDE.md"), "@1.md").unwrap();
        for n in 1..=6 {
            fs::write(dir.join(format!("{n}.md")), format!("@{}.md", n + 1)).unwrap();
        }

        let surfaces =
            read_claude_md_surfaces(&[(&dir.join("CLAUDE.md"), "global")], &Scope::Global, None);
        fs::remove_dir_all(&dir).ok();

        let ids: Vec<_> = surfaces.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["global", "@1.md", "@2.md", "@3.md", "@4.md", "@5.md"]);
    }

    #[test]
    fn a_project_claude_md_importing_agents_md_counts_it_once() {
        // `@AGENTS.md` in CLAUDE.md is the import form of the symlink pair:
        // the same file must not be weighed as both a root and an import.
        let root = scratch_dir("import-agents");
        fs::write(root.join("CLAUDE.md"), "@AGENTS.md").unwrap();
        fs::write(root.join("AGENTS.md"), "project agents md").unwrap();

        let surfaces = read_project_surfaces(&root, "alpha", None, None);
        fs::remove_dir_all(&root).ok();

        let mut ids: Vec<_> = surfaces
            .iter()
            .filter(|s| s.kind == "claude_md")
            .map(|s| s.id.as_str())
            .collect();
        ids.sort();
        assert_eq!(ids, ["AGENTS.md", "CLAUDE.md"]);
    }

    #[test]
    fn claude_md_is_always_on_and_agents_load_by_description() {
        assert_eq!(
            claude_md_surface("global", "/c/CLAUDE.md", "x", &Scope::Global).load_mode,
            LoadMode::StartupFull
        );
        assert_eq!(
            agent_surface("explorer", "/c/explorer.md", "x", &Scope::Global).load_mode,
            LoadMode::StartupDescription
        );
    }

    #[test]
    fn every_hook_command_is_its_own_surface() {
        let settings = r#"{"hooks": {"PreToolUse": [
            {"matcher": "Bash", "hooks": [
                {"type": "command", "command": "/tmp/example/a.sh"},
                {"type": "command", "command": "/tmp/example/b.sh"}]},
            {"matcher": "Edit|Write", "hooks": [
                {"type": "command", "command": "/tmp/example/a.sh"}]}],
          "Stop": [{"hooks": [{"type": "command", "command": "notify"}]}]}}"#;
        let mut ids: Vec<String> = hook_surfaces(settings, "/c/settings.json", &Scope::Global)
            .into_iter()
            .map(|s| s.id)
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            [
                "PreToolUse[Bash] /tmp/example/a.sh",
                "PreToolUse[Bash] /tmp/example/b.sh",
                "PreToolUse[Edit|Write] /tmp/example/a.sh",
                "Stop[*] notify",
            ]
        );
    }

    #[test]
    fn a_hook_costs_nothing_at_startup_and_loads_on_demand() {
        let settings =
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "notify"}]}]}}"#;
        let surface = &hook_surfaces(settings, "/c/settings.json", &Scope::Global)[0];
        assert_eq!(surface.kind, "hook");
        assert_eq!(surface.load_mode, LoadMode::OnDemand);
        assert_eq!(surface.startup_tokens, Some(0));
        assert_eq!(surface.static_tokens, None);
    }

    #[test]
    fn a_hook_without_a_command_is_named_by_its_type_and_definition() {
        let settings = r#"{"hooks": {"Stop": [{"hooks": [{"type": "prompt", "prompt": "check  the\nwork"}]}]}}"#;
        let surfaces = hook_surfaces(settings, "/c/settings.json", &Scope::Global);
        assert_eq!(surfaces[0].id, "Stop[*] (prompt) check the work");
    }

    #[test]
    fn two_different_prompt_hooks_stay_two_surfaces() {
        let settings = r#"{"hooks": {"Stop": [{"hooks": [
            {"type": "prompt", "prompt": "check tests"},
            {"type": "prompt", "prompt": "check docs"}]}]}}"#;
        let surfaces = read_hook_surfaces_from_text(settings);
        assert_eq!(surfaces.len(), 2);
    }

    #[test]
    fn prompt_hooks_sharing_a_long_opening_stay_two_surfaces() {
        let opening = "check ".repeat(20);
        let settings = format!(
            r#"{{"hooks": {{"Stop": [{{"hooks": [
                {{"type": "prompt", "prompt": "{opening} tests"}},
                {{"type": "prompt", "prompt": "{opening} docs"}}]}}]}}}}"#
        );
        assert_eq!(read_hook_surfaces_from_text(&settings).len(), 2);
    }

    fn read_hook_surfaces_from_text(settings: &str) -> Vec<Surface> {
        let dir = scratch_dir("hooks-prompt-pair");
        let path = dir.join("settings.json");
        fs::write(&path, settings).unwrap();
        let surfaces = read_hook_surfaces(&[path], &Scope::Global, &Reach::local(None));
        fs::remove_dir_all(&dir).ok();
        surfaces
    }

    #[test]
    fn settings_without_hooks_or_unreadable_yield_nothing() {
        assert!(hook_surfaces(r#"{"permissions": {}}"#, "s", &Scope::Global).is_empty());
        assert!(hook_surfaces("not json", "s", &Scope::Global).is_empty());
    }

    #[test]
    fn a_hook_in_both_project_settings_files_is_one_surface() {
        let root = scratch_dir("hooks-shared-and-local");
        fs::create_dir_all(root.join(".claude")).unwrap();
        let settings =
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "notify"}]}]}}"#;
        fs::write(root.join(".claude/settings.json"), settings).unwrap();
        fs::write(root.join(".claude/settings.local.json"), settings).unwrap();

        let surfaces = read_project_surfaces(&root, "alpha", None, None);
        fs::remove_dir_all(&root).ok();

        let hooks: Vec<_> = surfaces.iter().filter(|s| s.kind == "hook").collect();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].scope, Scope::Project("alpha".into()));
    }
}
