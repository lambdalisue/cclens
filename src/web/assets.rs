//! Embedded ES module dashboard assets and dev-dir override serving.

use super::WebState;
use super::http::{RawResponse, WebError};
use super::query::percent_decode_path;

struct EmbeddedAsset {
    url_path: &'static str,
    file_name: &'static str,
    content_type: &'static str,
    body: &'static str,
}

const ASSETS: &[EmbeddedAsset] = &[
    EmbeddedAsset {
        url_path: "/",
        file_name: "index.html",
        content_type: "text/html; charset=utf-8",
        body: include_str!("assets/index.html"),
    },
    EmbeddedAsset {
        url_path: "/index.html",
        file_name: "index.html",
        content_type: "text/html; charset=utf-8",
        body: include_str!("assets/index.html"),
    },
    // Boot progress script (plain script, loaded before the app module under
    // the strict CSP; see PBI 22).
    EmbeddedAsset {
        url_path: "/assets/boot.js",
        file_name: "boot.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/boot.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/styles.css",
        file_name: "styles.css",
        content_type: "text/css; charset=utf-8",
        body: include_str!("assets/styles.css"),
    },
    EmbeddedAsset {
        url_path: "/assets/app.js",
        file_name: "app.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/app.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/api.js",
        file_name: "api.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/api.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/i18n.js",
        file_name: "i18n.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/i18n.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/charts.js",
        file_name: "charts.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/charts.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/views.js",
        file_name: "views.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/views.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/views_extra.js",
        file_name: "views_extra.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/views_extra.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/charts_extra.js",
        file_name: "charts_extra.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/charts_extra.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/export.js",
        file_name: "export.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/export.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/optimize.js",
        file_name: "optimize.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/optimize.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/workflow.js",
        file_name: "workflow.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/workflow.js"),
    },
    EmbeddedAsset {
        url_path: "/assets/guide.js",
        file_name: "guide.js",
        content_type: "application/javascript; charset=utf-8",
        body: include_str!("assets/guide.js"),
    },
];

/// Decode and validate a static URL path, rejecting path traversal (`..`, `.`),
/// backslashes, NUL bytes, and non-rooted paths.
pub(crate) fn sanitize_static_path(path: &str) -> Result<String, WebError> {
    let decoded = percent_decode_path(path).map_err(|_| WebError::NotFound)?;
    if !decoded.starts_with('/') || decoded.contains('\0') || decoded.contains('\\') {
        return Err(WebError::NotFound);
    }
    if decoded
        .split('/')
        .skip(1)
        .any(|segment| segment == ".." || segment == ".")
    {
        return Err(WebError::NotFound);
    }
    Ok(decoded)
}

/// Serve `/` or `/assets/*` while rejecting path traversal segments (`..`, `.`),
/// symlink escapes out of `dev_assets_dir`, and non-asset paths with `404 NotFound`.
pub fn serve_static(state: &WebState, path: &str) -> Result<RawResponse, WebError> {
    let decoded = sanitize_static_path(path)?;
    let asset = ASSETS
        .iter()
        .find(|entry| entry.url_path == decoded)
        .ok_or(WebError::NotFound)?;

    if let Some(dev_dir) = &state.dev_assets_dir {
        let base = std::fs::canonicalize(dev_dir).map_err(|_| WebError::NotFound)?;
        let resolved =
            std::fs::canonicalize(dev_dir.join(asset.file_name)).map_err(|_| WebError::NotFound)?;
        if !resolved.starts_with(&base) || !resolved.is_file() {
            return Err(WebError::NotFound);
        }
        let body = std::fs::read(&resolved).map_err(|_| WebError::NotFound)?;
        return Ok(RawResponse::new(200, asset.content_type, body));
    }

    Ok(RawResponse::new(
        200,
        asset.content_type,
        asset.body.as_bytes().to_vec(),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Instant;

    use crate::adapter::harness::Harness;
    use crate::cli::views::trend::Direction;
    use crate::core::optimize::AdvisorLanguage;
    use crate::core::prompt::PromptBehavior;
    use crate::scratch::ScratchDir;
    use crate::session_env::{EnvRoots, LanguageSource};
    use crate::web::{CSP_HEADER_VALUE, ExchangeStore, SessionToken};

    use super::*;

    fn state_with_dev_dir(dev_dir: Option<std::path::PathBuf>) -> WebState {
        WebState {
            env_roots: EnvRoots {
                state_home: None,
                config_home: None,
            },
            home: None,
            default_harness: Harness::Claude,
            config_db: None,
            explicit_db: None,
            frozen: false,
            initial_language: AdvisorLanguage::En,
            language_source: LanguageSource::Default,
            bound_port: 4567,
            token: SessionToken::from_bytes([0x11; 32]),
            exchanges: ExchangeStore::new(),
            jobs: std::sync::Arc::new(crate::web::JobManager::new()),
            analyze: crate::web::default_analyze_hook(),
            shutdown: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            plan_threads: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            dev_assets_dir: dev_dir,
            now: Instant::now,
            timeouts: Default::default(),
        }
    }

    /// Every route the ASSETS table serves. The invariant tests below
    /// derive their scan lists from this (PBI 2026-11-30-23), so a new
    /// asset is covered by every check without anyone remembering to
    /// extend hand-copied lists.
    fn all_asset_routes() -> Vec<&'static str> {
        ASSETS.iter().map(|asset| asset.url_path).collect()
    }

    fn js_asset_paths() -> Vec<&'static str> {
        ASSETS
            .iter()
            .filter(|asset| asset.file_name.ends_with(".js"))
            .map(|asset| asset.url_path)
            .collect()
    }

    /// The content type the ASSETS table declares for one route.
    fn asset_content_type(url_path: &str) -> &'static str {
        ASSETS
            .iter()
            .find(|asset| asset.url_path == url_path)
            .map(|asset| asset.content_type)
            .unwrap_or_else(|| panic!("unknown asset route {url_path}"))
    }

    #[test]
    fn sanitize_static_path_blocks_traversal_even_when_targeting_valid_asset_names() {
        assert_eq!(sanitize_static_path("/").unwrap(), "/");
        assert_eq!(
            sanitize_static_path("/assets/app.js").unwrap(),
            "/assets/app.js"
        );
        for bad in [
            "/assets/../index.html",
            "/assets/%2e%2e/index.html",
            "/assets/%2E%2E/",
            "/assets/./app.js",
            "/assets/..%2fCargo.toml",
            "/assets/%2e%2e%5csecret",
            "/assets/foo%00bar",
            "relative/path",
        ] {
            let err = sanitize_static_path(bad).unwrap_err();
            assert_eq!(err.status_code(), 404, "expected 404 for {bad}");
        }
    }

    #[test]
    fn embedded_assets_serve_all_routes_with_accurate_mime_types() {
        let state = state_with_dev_dir(None);
        // Every route in the ASSETS table serves with the table's own MIME
        // type and a non-empty body; the derivation keeps new assets covered
        // without extending a hand list (PBI 2026-11-30-23).
        for path in all_asset_routes() {
            let mime = asset_content_type(path);
            let resp = serve_static(&state, path).unwrap_or_else(|e| panic!("failed {path}: {e}"));
            assert_eq!(resp.status, 200, "path={path}");
            assert_eq!(resp.content_type, mime, "path={path}");
            assert!(!resp.body.is_empty(), "empty body for {path}");
        }
        // Spot-check the table itself: a copy-pasted content_type on one
        // entry would pass the derived comparison above.
        assert_eq!(asset_content_type("/"), "text/html; charset=utf-8");
        assert_eq!(
            asset_content_type("/assets/styles.css"),
            "text/css; charset=utf-8"
        );
        assert_eq!(
            asset_content_type("/assets/app.js"),
            "application/javascript; charset=utf-8"
        );

        let index = String::from_utf8(serve_static(&state, "/").unwrap().body).unwrap();
        assert!(index.contains("/assets/styles.css"), "missing CSS link");
        assert!(
            index.contains(r#"<script type="module" src="/assets/app.js"></script>"#),
            "missing module script tag"
        );

        for unknown in [
            "/assets/missing.js",
            "/assets/index.html",
            "/styles.css",
            "/favicon.ico",
            "/assets/",
        ] {
            assert_eq!(
                serve_static(&state, unknown).unwrap_err().status_code(),
                404,
                "expected 404 for {unknown}"
            );
        }
    }

    /// PBI 22: the boot recovery UI must stay reachable under the strict CSP.
    /// `script-src 'self'` disables every inline script in all browsers, so an
    /// inline boot block is silently dead code and the "reload after 15 s"
    /// hint never appears. index.html must therefore reference the boot logic
    /// as an external `/assets/boot.js` served from the ASSETS table, keep the
    /// markup markers the boot script drives, and the CSP must stay exactly as
    /// strict as before — externalizing must never be paid for with
    /// `'unsafe-inline'` or a hash.
    #[test]
    fn index_html_carries_no_inline_script_and_serves_boot_js() {
        let state = state_with_dev_dir(None);
        let index = String::from_utf8(serve_static(&state, "/").unwrap().body).unwrap();

        // Every script element must load an external src: under
        // `script-src 'self'` an inline script body never runs.
        let mut cursor = 0;
        let mut script_tags = 0;
        while let Some(found) = index[cursor..].find("<script") {
            let start = cursor + found;
            let tag_end = start + index[start..].find('>').expect("script tag is closed");
            let tag = &index[start..=tag_end];
            assert!(
                tag.contains("src="),
                "index.html must not contain a src-less (inline) script: {tag}"
            );
            script_tags += 1;
            cursor = tag_end;
        }
        assert!(
            script_tags >= 2,
            "expected the boot script and the app module script, found {script_tags}"
        );
        assert!(
            index.contains(r#"<script src="/assets/boot.js"></script>"#),
            "index.html must reference /assets/boot.js before the app module"
        );

        // The boot logic is served as a first-class asset with the right MIME,
        // keeping its observable markers: phase attributes, the 15 s recovery
        // hint, and the interval cleanup.
        let boot = serve_static(&state, "/assets/boot.js")
            .unwrap_or_else(|e| panic!("/assets/boot.js must be served: {e}"));
        assert_eq!(
            boot.content_type, "application/javascript; charset=utf-8",
            "boot.js must be served as JavaScript"
        );
        let boot_src = String::from_utf8(boot.body).unwrap();
        assert!(
            boot_src.contains("data-boot-phase"),
            "boot.js must drive the data-boot-phase attribute"
        );
        assert!(
            boot_src.contains("15000"),
            "boot.js must keep the 15 s slow-load hint timing"
        );
        assert!(
            boot_src.contains("clearInterval"),
            "boot.js must clean up its intervals when the boot screen goes away"
        );

        // The markup markers the boot script drives must stay in index.html.
        assert!(
            index.contains("data-boot-phase"),
            "index.html must keep the boot phase marker"
        );
        assert!(
            index.contains("boot-slow-hint"),
            "index.html must keep the slow-load hint"
        );
    }

    /// PBI 22: the CSP header value itself must not change. The pairing of a
    /// strict CSP with an externalized boot script is the whole point of this
    /// fix; loosening either side silently regresses the other.
    #[test]
    fn csp_stays_strict_while_boot_is_external() {
        let script_directive = CSP_HEADER_VALUE
            .split(';')
            .map(str::trim)
            .find(|directive| directive.starts_with("script-src"))
            .expect("CSP must declare a script-src directive");
        assert_eq!(
            script_directive, "script-src 'self'",
            "script-src must stay exactly 'self' (no nonce/hash/'unsafe-inline')"
        );
        assert!(
            !CSP_HEADER_VALUE
                .to_ascii_lowercase()
                .contains("'unsafe-eval'"),
            "CSP must not allow eval: {CSP_HEADER_VALUE}"
        );
    }

    #[test]
    fn embedded_assets_contain_zero_external_urls() {
        let state = state_with_dev_dir(None);
        for path in all_asset_routes() {
            let body = String::from_utf8(serve_static(&state, path).unwrap().body).unwrap();
            let cleaned = body.replace("http://www.w3.org/2000/svg", "");
            let lower = cleaned.to_ascii_lowercase();
            for forbidden in [
                "http://",
                "https://",
                "//cdn",
                "fonts.googleapis",
                "unpkg.com",
                "jsdelivr",
                "cdnjs",
            ] {
                assert!(
                    !lower.contains(forbidden),
                    "asset {path} must not contain external reference {forbidden:?}"
                );
            }
        }
    }

    #[test]
    fn embedded_js_assets_forbid_unsafe_dom_injection() {
        let state = state_with_dev_dir(None);
        for path in js_asset_paths() {
            let body = String::from_utf8(serve_static(&state, path).unwrap().body).unwrap();
            let lower = body.to_ascii_lowercase();
            for forbidden in [
                ".innerhtml",
                ".outerhtml",
                "document.write",
                "insertadjacenthtml",
            ] {
                assert!(
                    !lower.contains(forbidden),
                    "JS asset {path} must not use {forbidden}"
                );
            }
        }
    }

    #[test]
    fn dev_assets_dir_overrides_from_disk_and_blocks_symlink_traversal() {
        let dir = ScratchDir::new("saniwalens-assets", "dev-override");
        let dev_dir = dir.join("dev");
        let outside_dir = dir.join("outside");
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        std::fs::write(
            dev_dir.join("index.html"),
            "<!doctype html><html><body>dev-override-ok</body></html>",
        )
        .unwrap();
        std::fs::write(
            dev_dir.join("app.js"),
            "export const devMarker = 'from-disk';\n",
        )
        .unwrap();
        let secret = outside_dir.join("secret.js");
        std::fs::write(&secret, "export const secret = true;\n").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, dev_dir.join("api.js")).unwrap();

        let state = state_with_dev_dir(Some(dev_dir));

        let html = serve_static(&state, "/").unwrap();
        assert_eq!(html.content_type, "text/html; charset=utf-8");
        assert!(String::from_utf8_lossy(&html.body).contains("dev-override-ok"));

        let js = serve_static(&state, "/assets/app.js").unwrap();
        assert_eq!(js.content_type, "application/javascript; charset=utf-8");
        assert!(String::from_utf8_lossy(&js.body).contains("from-disk"));

        assert_eq!(
            serve_static(&state, "/assets/../outside/secret.js")
                .unwrap_err()
                .status_code(),
            404
        );
        #[cfg(unix)]
        assert_eq!(
            serve_static(&state, "/assets/api.js")
                .unwrap_err()
                .status_code(),
            404,
            "symlink escaping dev_assets_dir must return 404"
        );
    }

    #[test]
    fn i18n_en_and_ja_dictionaries_and_glossary_have_identical_keys() {
        let state = state_with_dev_dir(None);
        let src = String::from_utf8(serve_static(&state, "/assets/i18n.js").unwrap().body).unwrap();

        let en_map = extract_string_entries_in_block(&src, "en: {");
        let ja_map = extract_string_entries_in_block(&src, "ja: {");
        let en_keys: BTreeSet<String> = en_map.keys().cloned().collect();
        let ja_keys: BTreeSet<String> = ja_map.keys().cloned().collect();
        assert!(
            en_keys.len() >= 50,
            "expected rich i18n dictionary, got {} keys",
            en_keys.len()
        );
        let missing_in_ja: Vec<_> = en_keys.difference(&ja_keys).collect();
        let missing_in_en: Vec<_> = ja_keys.difference(&en_keys).collect();
        assert!(
            missing_in_ja.is_empty() && missing_in_en.is_empty(),
            "en/ja mismatch: missing_in_ja={missing_in_ja:?}, missing_in_en={missing_in_en:?}"
        );

        // Verify template `{placeholder}` parity between English and Japanese.
        for (key, en_val) in &en_map {
            let ja_val = &ja_map[key];
            assert!(!en_val.is_empty(), "empty en string for {key}");
            assert!(!ja_val.is_empty(), "empty ja string for {key}");
            assert_eq!(
                extract_placeholders(en_val),
                extract_placeholders(ja_val),
                "placeholder mismatch for key {key}"
            );
        }

        // Verify every literal `t(lang, "...")` reference across all JS
        // modules resolves; the list derives from ASSETS so a new JS asset
        // is scanned automatically (PBI 2026-11-30-23).
        for js_path in js_asset_paths() {
            let js_src = String::from_utf8(serve_static(&state, js_path).unwrap().body).unwrap();
            for used_key in extract_literal_t_keys(&js_src) {
                assert!(
                    en_keys.contains(&used_key),
                    "{js_path} references missing i18n key {used_key:?}"
                );
            }
        }

        let glossary_start = src
            .find("export const GLOSSARY = {")
            .expect("GLOSSARY export in i18n.js");
        let glossary_keys = extract_top_level_keys_in_block(&src[glossary_start..], "GLOSSARY = {");
        let required_terms: BTreeSet<String> = [
            "always-on",
            "on-demand",
            "path-conditional",
            "residual",
            "floor",
            "wedge",
            "unused",
            "costly-rare",
            "always-on-heavy",
            "never-fires",
            "redundant",
            "orphaned",
            "thrash",
            "scope",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let missing_terms: Vec<_> = required_terms.difference(&glossary_keys).collect();
        assert!(
            missing_terms.is_empty(),
            "missing required glossary terms: {missing_terms:?}"
        );
        for term in &glossary_keys {
            let marker = format!("\"{term}\": {{");
            let entry_block = slice_brace_block(&src[glossary_start..], &marker);
            let term_block = slice_brace_block(entry_block, "term: {");
            let body_block = slice_brace_block(entry_block, "body: {");
            assert!(
                term_block.contains("en:") && term_block.contains("ja:"),
                "missing en/ja term in {term}"
            );
            assert!(
                body_block.contains("en:") && body_block.contains("ja:"),
                "missing en/ja body in {term}"
            );
        }
    }

    /// PBI 2026-11-30-23: the dynamic `t(lang, \`prefix${value}\`)` template
    /// keys must resolve in both dictionaries, and no dictionary key may be
    /// dead. Each family below is the single checked-in statement of the
    /// values one template can receive:
    ///
    /// - server-derived families expand from the Rust enums the API actually
    ///   serializes, so a new enum variant fails this test until its copy
    ///   lands in i18n.js (the BDD harm: a raw key string on screen);
    /// - client families mirror the JS sources named in the comments, and the
    ///   template-coverage assertion below fails when a JS template prefix
    ///   appears without a family here;
    /// - every dictionary key must be referenced by a JS string literal or a
    ///   family candidate, so leftover keys surface instead of rotting.
    #[test]
    fn dynamic_i18n_keys_resolve_and_no_dictionary_key_is_dead() {
        let state = state_with_dev_dir(None);
        let i18n_src =
            String::from_utf8(serve_static(&state, "/assets/i18n.js").unwrap().body).unwrap();
        let en_map = extract_string_entries_in_block(&i18n_src, "en: {");
        let ja_map = extract_string_entries_in_block(&i18n_src, "ja: {");

        let js_sources: BTreeMap<&str, String> = js_asset_paths()
            .into_iter()
            .filter(|path| *path != "/assets/i18n.js")
            .map(|path| {
                let body = serve_static(&state, path).unwrap().body;
                (path, String::from_utf8(body).unwrap())
            })
            .collect();

        // -- Template families: the candidate value sets. -------------------
        let mut families: Vec<(&'static str, Vec<String>)> = vec![
            // views.js NAV_TABS, workflow.js DEEP_DIVE_TABS + locator
            (
                "nav.",
                [
                    "overview", "trend", "friction", "usage", "prompts", "sql", "optimize",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ),
            // views.js story-card severities
            (
                "health.sev_",
                ["high", "med", "info"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
            // views_extra.js usage bucket buttons
            (
                "usage.by_",
                ["year", "month", "week", "day", "hour"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
            // views_extra.js sessions sort buttons
            (
                "sessions.sort_",
                ["tokens", "duration", "friction"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
            // views_extra.js SQL download buttons
            (
                "sql.",
                ["csv", "json"].iter().map(|s| s.to_string()).collect(),
            ),
            // workflow.js deriveWorkflowSteps step ids
            (
                "workflow.step_",
                ["prepare", "read", "dig", "optimize"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            ),
            // guide.js next-step ids (nextStep + emptyStateAction), rendered
            // by workflow.js as `next.${id}`
            (
                "next.",
                [
                    "run_analyze",
                    "reanalyze",
                    "wait_analyze",
                    "retry_analyze",
                    "open_settings",
                    "copy_cli",
                    "switch_harness",
                    "open_health",
                    "open_dig",
                    "open_optimize",
                    "generate_plan",
                    "preview_briefing",
                    "wait_plan",
                    "review_plan",
                    "apply_plan",
                    "widen_filters",
                    "clear_filters",
                    "select_top",
                    "select_changes",
                    "reload",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ),
        ];
        // prompts.behavior_: every class the server's PromptBehavior can label.
        families.push((
            "prompts.behavior_",
            [
                PromptBehavior::Steer,
                PromptBehavior::Correct,
                PromptBehavior::Question,
                PromptBehavior::Instruct,
            ]
            .iter()
            .map(|b| b.label().to_string())
            .collect(),
        ));
        // progress.stage_: every stage a job's digest frame can name
        // (optimize.js formatProgressDigest), from the serialized enum.
        families.push((
            "progress.stage_",
            crate::core::progress::Stage::ALL
                .iter()
                .map(|stage| stage.wire_name().to_string())
                .collect(),
        ));
        // progress.unit_: the harness label a frame carries picks the read
        // stage's unit noun.
        families.push((
            "progress.unit_",
            crate::adapter::harness::Harness::ALL
                .iter()
                .map(|harness| harness.label().to_string())
                .collect(),
        ));
        // failure.category_ / failure.action_: every value a failure object
        // can carry (i18n.js failureCopy), from the serialized enums.
        families.push((
            "failure.category_",
            crate::web::failure::FailureCategory::ALL
                .iter()
                .map(|v| {
                    serde_json::to_value(v)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_string()
                })
                .collect(),
        ));
        families.push((
            "failure.action_",
            crate::web::failure::FailureAction::ALL
                .iter()
                .map(|v| {
                    serde_json::to_value(v)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_string()
                })
                .collect(),
        ));
        // trend.dir_: the Direction wire values the template interpolates.
        // `unavailable` never reaches the template — export.js special-cases
        // it to the literal `trend.dir_na`, which the literal scan covers.
        families.push((
            "trend.dir_",
            [Direction::Up, Direction::Down, Direction::Same]
                .iter()
                .map(direction_wire_name)
                .collect(),
        ));

        // -- Coverage: every JS template prefix belongs to a family. --------
        let mut known_prefixes: BTreeSet<&str> = BTreeSet::new();
        for (prefix, _) in &families {
            known_prefixes.insert(prefix);
        }
        for (path, src) in &js_sources {
            for prefix in extract_template_prefixes(src) {
                assert!(
                    known_prefixes.contains(prefix.as_str()),
                    "{path} interpolates template keys with prefix {prefix:?} \
                     but no family above enumerates its candidate values"
                );
            }
        }

        // -- Every candidate key resolves in BOTH dictionaries. -------------
        for (prefix, values) in &families {
            for value in values {
                let key = format!("{prefix}{value}");
                assert!(
                    en_map.contains_key(&key),
                    "en dictionary is missing dynamic key {key:?}"
                );
                assert!(
                    ja_map.contains_key(&key),
                    "ja dictionary is missing dynamic key {key:?}"
                );
            }
        }

        // -- Referenced keys: JS string literals shaped like i18n keys. -----
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        for (path, src) in &js_sources {
            for literal in extract_dotted_key_literals(src) {
                assert!(
                    en_map.contains_key(&literal),
                    "{path} references missing i18n key {literal:?}"
                );
                assert!(
                    ja_map.contains_key(&literal),
                    "{path} references missing i18n key {literal:?}"
                );
                referenced.insert(literal);
            }
        }
        for (prefix, values) in &families {
            for value in values {
                referenced.insert(format!("{prefix}{value}"));
            }
        }

        // -- Dead keys: defined but referenced nowhere. ---------------------
        let dead: Vec<&String> = en_map
            .keys()
            .filter(|key| !referenced.contains(*key))
            .collect();
        assert!(
            dead.is_empty(),
            "dead i18n keys (defined, referenced nowhere): {dead:?}"
        );
    }

    /// The Direction wire values ride `serde(rename_all = "snake_case")`, so
    /// the family derives them through the actual serializer instead of a
    /// hand-copied string list.
    fn direction_wire_name(direction: &Direction) -> String {
        serde_json::to_value(direction)
            .expect("Direction serializes")
            .as_str()
            .expect("Direction serializes to a string")
            .to_string()
    }

    /// Every backtick template literal whose text before the first `${`
    /// looks like an i18n key prefix (lowercase dotted segments ending in
    /// `.` or `_`). CSS-class and id interpolations contain hyphens, spaces,
    /// or start mid-expression and do not match the key shape.
    fn extract_template_prefixes(js_src: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        let bytes = js_src.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'`' {
                i += 1;
                continue;
            }
            // Collect the literal text before the first `${` (or the closing
            // backtick), honoring escapes.
            let mut j = i + 1;
            let mut prefix = String::new();
            let mut interpolated = false;
            while j < bytes.len() && bytes[j] != b'`' {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'$' && j + 1 < bytes.len() && bytes[j + 1] == b'{' {
                    interpolated = true;
                    break;
                }
                prefix.push(bytes[j] as char);
                j += 1;
            }
            if interpolated && is_key_prefix(&prefix) {
                out.insert(prefix);
            }
            i = j + 1;
        }
        out.into_iter().collect()
    }

    fn is_key_prefix(prefix: &str) -> bool {
        let bytes = prefix.as_bytes();
        !prefix.is_empty()
            && bytes.first().is_some_and(|b| b.is_ascii_lowercase())
            && bytes.last().is_some_and(|b| *b == b'.' || *b == b'_')
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'.' || *b == b'_')
    }

    /// Every quoted string shaped like an i18n key (two or more lowercase
    /// dotted segments). Covers keys passed through data tables
    /// (`titleKey: "sql.preset_..."`), ternaries, and option arrays without
    /// parsing JavaScript. File names and non-key strings are excluded by
    /// shape: keys never contain hyphens, slashes, uppercase, or spaces.
    fn extract_dotted_key_literals(js_src: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        let bytes = js_src.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'"' {
                i += 1;
                continue;
            }
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'"' {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                j += 1;
            }
            if j < bytes.len() {
                let literal = &js_src[i + 1..j];
                if is_key_literal(literal) {
                    out.insert(literal.to_string());
                }
                i = j + 1;
            } else {
                break;
            }
        }
        out.into_iter().collect()
    }

    fn is_key_literal(literal: &str) -> bool {
        let segments: Vec<&str> = literal.split('.').collect();
        segments.len() >= 2
            && segments.iter().all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
            && literal
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_lowercase())
    }

    /// PBI 2026-11-30-23: an undefined key must never paint the raw key
    /// string into the page (BDD: 未定義の言語キーは素の文字列として現れない).
    /// The fallback warns for development and renders a defined placeholder
    /// per language; the old silent passthrough (`: key`) is gone.
    #[test]
    fn i18n_t_falls_back_to_a_defined_copy_and_warns_on_unknown_keys() {
        let state = state_with_dev_dir(None);
        let src = String::from_utf8(serve_static(&state, "/assets/i18n.js").unwrap().body).unwrap();
        assert!(
            src.contains("console.warn"),
            "the missing-key fallback must warn so development sees the key"
        );
        assert!(
            src.contains("\"(missing label)\"") && src.contains("\"(表示ラベル未定義)\""),
            "both languages need a defined missing-copy placeholder"
        );
        assert!(
            !src.contains(": key)") && !src.contains(": key;"),
            "t() must not pass the raw key through as the rendered value"
        );
    }

    /// PBI 2026-11-30-23: both copy widgets share one failure contract — a
    /// failed copy never shows the success toast. optimize.js's
    /// copyWithToast (behind cliBox and the guide's copy CTA) must branch its
    /// toast on the copy result exactly like views.js's copyCommand: success
    /// gets the copy toast, failure surfaces the command itself so it can be
    /// copied by hand.
    #[test]
    fn optimize_clibox_branches_the_copy_toast_on_the_copy_result() {
        let state = state_with_dev_dir(None);
        let optimize =
            String::from_utf8(serve_static(&state, "/assets/optimize.js").unwrap().body).unwrap();

        let copy_at = optimize
            .find("await copyText(cmd)")
            .expect("copyWithToast copies through copyText");
        let ok_at = optimize[copy_at..]
            .find("if (ok) {")
            .expect("the copy result must be branched on");
        let toast_at = optimize[copy_at..]
            .find("health.copy_toast")
            .expect("success still shows the copy toast");
        let fail_at = optimize[copy_at..]
            .find("showToast(cmd)")
            .expect("failure surfaces the command itself, like views.js copyCommand");
        assert!(
            ok_at < toast_at && ok_at < fail_at,
            "both toasts must be inside the result branch, never unconditional"
        );

        // The reference contract in views.js stays pinned: failure guidance
        // is the command text, and the success toast lives only on success.
        let views =
            String::from_utf8(serve_static(&state, "/assets/views.js").unwrap().body).unwrap();
        assert!(
            views.contains("showToast(cmd)"),
            "views.js copyCommand must keep the failure guidance"
        );
    }

    fn extract_string_entries_in_block(
        src: &str,
        marker: &str,
    ) -> std::collections::BTreeMap<String, String> {
        let block = slice_brace_block(src, marker);
        let mut map = std::collections::BTreeMap::new();
        for line in block.lines() {
            let trimmed = line.trim();
            if let Some((k, rest)) = trimmed
                .strip_prefix('"')
                .and_then(|s| s.split_once("\": \""))
            {
                let val = rest.strip_suffix("\",").or_else(|| rest.strip_suffix('"'));
                if let Some(val) = val {
                    map.insert(k.to_string(), val.to_string());
                }
            }
        }
        map
    }

    fn extract_placeholders(template: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = template;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            if let Some(close) = after.find('}') {
                let name = &after[..close];
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    out.insert(name.to_string());
                }
                rest = &after[close + 1..];
            } else {
                break;
            }
        }
        out
    }

    fn extract_literal_t_keys(js_src: &str) -> Vec<String> {
        let mut out = Vec::new();
        let needle = "t(lang, \"";
        let mut rest = js_src;
        while let Some(pos) = rest.find(needle) {
            let after = &rest[pos + needle.len()..];
            if let Some(end) = after.find('"') {
                let key = &after[..end];
                if !key.contains('{') && !key.ends_with('_') {
                    out.push(key.to_string());
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
        out
    }

    fn slice_brace_block<'a>(src: &'a str, marker: &str) -> &'a str {
        let start = src
            .find(marker)
            .unwrap_or_else(|| panic!("missing marker {marker:?}"));
        let open_brace = src[start..]
            .find('{')
            .map(|offset| start + offset)
            .expect("opening brace");
        let bytes = src.as_bytes();
        let mut i = open_brace;
        let mut depth = 0usize;
        let mut block_end = bytes.len();
        while i < bytes.len() {
            match bytes[i] {
                b'"' | b'\'' | b'`' => {
                    let quote = bytes[i];
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == quote {
                            break;
                        }
                        i += 1;
                    }
                }
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        block_end = i;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        &src[open_brace + 1..block_end]
    }

    fn extract_top_level_keys_in_block(src: &str, marker: &str) -> BTreeSet<String> {
        let inner = slice_brace_block(src, marker);
        let mut keys = BTreeSet::new();
        let mut cur_depth = 0usize;
        for line in inner.lines() {
            let trimmed = line.trim();
            if cur_depth == 0
                && let Some(key) = trimmed
                    .strip_prefix('"')
                    .and_then(|rest| rest.split_once("\":"))
                    .map(|(k, _)| k.to_string())
            {
                keys.insert(key);
            }
            let mut j = 0;
            let lb = trimmed.as_bytes();
            while j < lb.len() {
                match lb[j] {
                    b'"' | b'\'' | b'`' => {
                        let q = lb[j];
                        j += 1;
                        while j < lb.len() {
                            if lb[j] == b'\\' {
                                j += 2;
                                continue;
                            }
                            if lb[j] == q {
                                break;
                            }
                            j += 1;
                        }
                    }
                    b'{' => cur_depth += 1,
                    b'}' => cur_depth = cur_depth.saturating_sub(1),
                    _ => {}
                }
                j += 1;
            }
        }
        keys
    }

    /// Slice 4 Task 4 (申送り a): a literal `--- end` line inside pasted file
    /// content truncates that block — the parser has no escape rule, so the
    /// block stays `applicable` with silently truncated text. The UI absorbs
    /// this by always rendering the `optimize.fence_note` caution next to a
    /// plan (pinned below); the API is untouched.
    #[test]
    fn plan_end_fence_inside_content_truncates_deterministically() {
        let hash = "ab".repeat(32);
        let plan = format!(
            "### change /tmp/example/repo/AGENTS.md\nsha-before: {hash}\n--- before\nold line\n--- after\nnew line 1\n--- end\ntrailing prose\n--- end\n"
        );
        let parsed = crate::core::optimize_apply::parse_plan(&plan).expect("parses");
        assert_eq!(parsed.applicable.len(), 1, "block stays applicable");
        assert!(
            parsed.proposal_only.is_empty(),
            "nothing is quarantined: the truncation is silent"
        );
        assert_eq!(parsed.applicable[0].after_text, "new line 1\n");
    }

    /// Slice 4 Task 4: the optimize UI streams plan progress over the Slice 3
    /// SSE route with the session token in the `X-Saniwalens-Token` header
    /// (never in the query), renders line diffs through `textContent` only,
    /// and keeps the Task 3 harness mapping visible via `globalRef` display
    /// text instead of constructing paths itself.
    #[test]
    fn optimize_asset_uses_header_token_sse_and_safe_diff_rendering() {
        let state = state_with_dev_dir(None);
        let src =
            String::from_utf8(serve_static(&state, "/assets/optimize.js").unwrap().body).unwrap();
        // SSE subscription reuses the Slice 3 route with a header token.
        assert!(src.contains("/api/jobs/"), "must hit the jobs SSE route");
        assert!(
            src.contains("X-Saniwalens-Token"),
            "SSE fetch must carry the header token"
        );
        assert!(
            !src.contains("?token=") && !src.contains("&token="),
            "session token must never ride the query string"
        );
        // Visual diff branching: additions green, deletions red.
        for marker in ["diff-add", "diff-del", "diff-same", "diff-line"] {
            assert!(src.contains(marker), "missing diff class {marker}");
        }
        assert!(
            src.contains("textContent"),
            "diff text must use textContent"
        );
        // Harness display stays consistent with the Task 3 mapping through the
        // shared copy meta (claude ~/.claude, opencode ~/.config/opencode,
        // kilocode ~/.config/kilo) instead of hardcoded UI paths.
        assert!(src.contains("globalRef"), "must show the harness root hint");
        assert!(
            src.contains("fence_note"),
            "must render the --- end fence caution next to every plan"
        );
        // Proposal-only items are quarantined in the UI as well: no checkbox.
        assert!(
            src.contains("proposal-only"),
            "must visually quarantine proposal-only items"
        );
    }

    /// PBI 2026-11-30-01: the workflow band's copy lives in the i18n catalog,
    /// so the four step-1 states (never analyzed / empty analysis / running /
    /// failed) plus completion, the step labels, and the cross-tab locator
    /// must exist in BOTH dictionaries. Placeholder parity for `{time}` /
    /// `{seconds}` is asserted per key; a missing key here means the band
    /// silently renders its key name in one language.
    #[test]
    fn workflow_i18n_covers_steps_states_and_locator_in_both_languages() {
        let state = state_with_dev_dir(None);
        let src = String::from_utf8(serve_static(&state, "/assets/i18n.js").unwrap().body).unwrap();
        let en_map = extract_string_entries_in_block(&src, "en: {");
        let ja_map = extract_string_entries_in_block(&src, "ja: {");

        let required: &[&str] = &[
            "workflow.band_label",
            "workflow.step_prepare",
            "workflow.step_read",
            "workflow.step_dig",
            "workflow.step_optimize",
            "workflow.step_optimize_note",
            "workflow.status_idle",
            "workflow.status_empty",
            "workflow.status_running",
            "workflow.status_failed",
            "workflow.status_done",
            "next.label",
            "next.run_analyze",
            "workflow.reanalyze",
            "workflow.frozen_reason",
            "workflow.cli_alt",
            "workflow.already_running",
            "workflow.job_lost",
            "workflow.harness_locked",
            "next.open_health",
            "workflow.retry",
            "workflow.locator_label",
            "workflow.locator_here",
            "workflow.locator_back",
            "workflow.summary",
            "progress.line",
            "progress.tally",
            "progress.stage_read",
        ];
        for key in required {
            assert!(
                en_map.contains_key(*key),
                "en dictionary is missing workflow key {key}"
            );
            assert!(
                ja_map.contains_key(*key),
                "ja dictionary is missing workflow key {key}"
            );
            assert!(
                !en_map[*key].is_empty() && !ja_map[*key].is_empty(),
                "empty workflow string for {key}"
            );
            assert_eq!(
                extract_placeholders(&en_map[*key]),
                extract_placeholders(&ja_map[*key]),
                "workflow placeholder mismatch for {key}"
            );
        }

        // The four step-1 states must be *distinguishable* copy, not one
        // string: idle (never analyzed), empty (analyzed but 0 sessions),
        // running (elapsed seconds), failed, and done (last analyzed time).
        let mut distinct = std::collections::BTreeSet::new();
        for key in [
            "workflow.status_idle",
            "workflow.status_empty",
            "workflow.status_running",
            "workflow.status_failed",
            "workflow.status_done",
        ] {
            distinct.insert(en_map[key].clone());
        }
        assert_eq!(
            distinct.len(),
            5,
            "the five step-1 states must carry five distinct copies, got {distinct:?}"
        );
        assert!(
            extract_placeholders(&en_map["workflow.status_running"]).contains("seconds"),
            "the running copy must show elapsed seconds"
        );
        assert!(
            extract_placeholders(&en_map["workflow.status_done"]).contains("time"),
            "the done copy must show the last analyzed time"
        );
    }

    /// PBI 2026-11-30-01: the workflow module keeps the band's invariants the
    /// way optimize.js pins its own — steps derive from a pure function, the
    /// in-page analyze run reuses the existing `postAnalyze` client and the
    /// shared `subscribePlanEvents` SSE route (header token, never the query
    /// string), the current step is marked with `aria-current="step"` inside a
    /// `<nav aria-label>`, and DOM is built with `createElement`/`textContent`
    /// only.
    #[test]
    fn workflow_asset_derives_steps_purely_and_reuses_the_shared_sse_route() {
        let state = state_with_dev_dir(None);
        let src =
            String::from_utf8(serve_static(&state, "/assets/workflow.js").unwrap().body).unwrap();
        assert!(
            src.contains("export function deriveWorkflowSteps"),
            "step derivation must be one exported pure function"
        );
        assert!(
            src.contains("postAnalyze"),
            "the in-page analyze run must go through the api.js client"
        );
        assert!(
            src.contains("subscribePlanEvents"),
            "analyze completion must wait on the shared SSE route (renamed copies hide it)"
        );
        assert!(
            !src.contains("?token=") && !src.contains("&token="),
            "session token must never ride the query string"
        );
        assert!(
            src.contains("aria-current") && src.contains("\"step\""),
            "the current step must carry aria-current=step"
        );
        assert!(
            src.contains("aria-label"),
            "the band must be a labelled nav landmark"
        );
        assert!(src.contains("textContent"), "DOM must be built safely");
        // The four steps are exactly four; only step 1 carries a machine
        // completion condition (session_count > 0), steps 2-4 show position.
        assert!(
            src.contains("session_count"),
            "step 1 completion must read /api/meta's session_count, not doctor"
        );
        assert!(
            !src.contains("doctor"),
            "the band must not key off the doctor view (its counts are filter-scoped)"
        );
    }

    /// The elapsed-seconds timer paints into the mounted band only: when the
    /// band is unmounted (the user moved to another tab mid-run), the next
    /// tick must stop the interval instead of ticking into the detached node
    /// until the job ends. The initial paint stays unguarded — it runs while
    /// the freshly built band is not yet attached — and the next
    /// `renderWorkflowBand` restarts the timer from `startedAt`.
    #[test]
    fn workflow_elapsed_timer_stops_once_its_node_is_detached() {
        let state = state_with_dev_dir(None);
        let src =
            String::from_utf8(serve_static(&state, "/assets/workflow.js").unwrap().body).unwrap();
        // The interval callback guards on the node it paints into;
        // `node.isConnected` is unique to it (the slot repaints check
        // `*.el.isConnected`).
        assert_eq!(
            src.matches("node.isConnected").count(),
            1,
            "the timer tick must be the one place guarding node attachment"
        );
        let paint = src
            .split("const paint = () => {")
            .nth(1)
            .unwrap_or_default();
        let guard = paint.split("};").next().unwrap_or_default();
        assert!(
            guard.contains("stopElapsedTimer()"),
            "a detached node must stop the timer, not keep ticking: {guard}"
        );
        assert!(
            guard.contains("return"),
            "a detached node must not be painted into: {guard}"
        );
    }

    /// The locator's waiting digest repaints on its own 500 ms timer, which
    /// must stop once the locator leaves the page (a tab switch rebuilds it).
    #[test]
    fn workflow_locator_digest_timer_stops_once_its_node_is_detached() {
        let state = state_with_dev_dir(None);
        let src =
            String::from_utf8(serve_static(&state, "/assets/workflow.js").unwrap().body).unwrap();
        let timer = src
            .split("function startLocatorTimer(")
            .nth(1)
            .unwrap_or_default();
        let timer = timer.split("\n}\n").next().unwrap_or_default();
        assert!(
            timer.contains("formatProgressDigest"),
            "the locator must paint the job digest: {timer}"
        );
        assert!(
            timer.contains("digestNode.isConnected") && timer.contains("stopLocatorTimer()"),
            "a detached locator must stop its timer: {timer}"
        );
        assert!(
            timer.contains("500"),
            "the locator ticks every 500 ms: {timer}"
        );
    }
}
