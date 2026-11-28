//! The `optimize` delivery: briefing plus user orders behind a private
//! pointer file, or the full prompt on `--print`. Lives here (not in
//! `cli/mod.rs`) under the view-landing rule: the shell stays thin.

use std::path::PathBuf;

use anyhow::Result;

use crate::cli::report::eprint_language_decision;
use crate::core::optimize as optimize_mod;
use crate::core::scope::ScopeFilter;
use crate::session::Session;

/// The briefing carries concrete paths and error excerpts that may be
/// sensitive, so it is written to a private (`0600`) temp file and only a
/// pointer is passed on argv — never the data, which `ps` would otherwise
/// expose. The file is removed as soon as the session ends. `--print`
/// instead writes the full prompt (briefing inline) to stdout.
#[allow(clippy::too_many_arguments)]
pub(crate) fn optimize(
    sess: &Session,
    projects: Option<PathBuf>,
    filter: &ScopeFilter,
    directives: &[String],
    frozen: bool,
    print: bool,
    verbose: bool,
    timeout: Option<std::time::Duration>,
) -> Result<()> {
    eprint_language_decision(verbose, sess.language_source, sess.language);
    if directives.len() > optimize_mod::DIRECTIVES_MAX_COUNT {
        anyhow::bail!(
            "at most {} --directive flags are accepted",
            optimize_mod::DIRECTIVES_MAX_COUNT
        );
    }
    let (findings, db_display, copy) = super::super::prepare_optimize(sess, projects, frozen)?;

    let (binary, leading, run_mode) = sess.harness.launch_command();

    let plan = match super::super::delivery_mode(print, run_mode) {
        super::super::DeliveryMode::Print => {
            super::super::DeliveryPlan::print(optimize_mod::compose_prompt_with_directives(
                &findings,
                &db_display,
                filter,
                &copy,
                directives,
            ))
        }
        mode => super::super::DeliveryPlan::launch(
            (binary, leading),
            mode,
            optimize_mod::render_briefing_with_directives(&findings, filter, &copy, directives),
            sess.harness.display_name(),
            verbose,
            sess.harness.run_line_renderer(),
            timeout,
            |path| {
                optimize_mod::launch_prompt(
                    &path.to_string_lossy(),
                    &db_display,
                    filter,
                    &copy,
                    run_mode,
                )
            },
        ),
    };
    super::super::deliver(plan, &mut super::super::ProcessAdvisor)?;
    Ok(())
}
