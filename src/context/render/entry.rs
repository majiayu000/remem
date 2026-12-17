use anyhow::Result;

use super::generate_with_connection;
use crate::context::hook_warning::append_hook_integrity_warning;
use crate::context::invocation::{
    direct_context_invocation, resolve_context_invocation, resolve_cursor_context_invocation,
    ContextCliOptions, ContextInvocation,
};

pub(super) fn generate_context_output_for_invocation(
    invocation: ContextInvocation,
    use_gate: bool,
) -> Result<String> {
    let branch = start_branch_probe(&invocation, use_gate);
    generate_with_connection(&invocation, use_gate, branch, None)
}

// Only the standalone hook overlaps Git with the independent storage open.
// Always resolve the probe before rendering, including database-open errors.
fn start_branch_probe(
    invocation: &ContextInvocation,
    use_gate: bool,
) -> impl FnOnce() -> Option<String> + '_ {
    let probe = if use_gate
        && invocation.session_id.is_some()
        && crate::runtime_config::hook_runtime_mode()
    {
        let cwd = invocation.cwd.clone();
        std::thread::Builder::new()
            .spawn(move || crate::db::detect_git_branch(&cwd))
            .ok()
    } else {
        None
    };
    move || match probe {
        Some(handle) => handle
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        None => crate::db::detect_git_branch(&invocation.cwd),
    }
}

pub fn generate_context(
    cwd: &str,
    session_id: Option<&str>,
    use_colors: bool,
    host_arg: Option<&str>,
    debug: bool,
) -> Result<()> {
    let invocation = direct_context_invocation(cwd, session_id, use_colors, host_arg, debug);
    generate_context_for_invocation(invocation, false)
}

pub fn generate_context_from_cli(
    cwd: Option<String>,
    session_id: Option<String>,
    use_colors: bool,
    host: Option<String>,
    debug: bool,
    force: bool,
    gate_mode: Option<String>,
) -> Result<()> {
    generate_cli_context(
        ContextCliOptions {
            cwd,
            session_id,
            host,
            use_colors,
            debug,
            force,
            gate_mode,
        },
        false,
    )
}

pub(crate) fn generate_cli_context(options: ContextCliOptions, from_hook: bool) -> Result<()> {
    let (invocation, stdin_warning) = resolve_context_invocation(options)?;
    if from_hook && stdin_warning.is_none() {
        #[cfg(unix)]
        if let Some(stdout) = crate::context::warm::dispatch(&invocation)? {
            print!("{stdout}");
            return Ok(());
        }
    }
    let mut stdout = generate_context_output_for_invocation(invocation, true)?;
    append_hook_integrity_warning(&mut stdout, stdin_warning.as_deref());
    print!("{stdout}");
    Ok(())
}

/// Cursor `remem context` entrypoint (GH-823): bounded stdin read, strict
/// exact `sessionStart` validation, then the shared render pipeline. Any
/// parse/limit failure returns before context generation with empty stdout
/// and no side effects (B-009); no CLI/current-cwd fallback exists.
pub fn generate_cursor_context_from_stdin() -> Result<()> {
    let bytes = crate::cursor_hook::input::read_bounded_hook_stdin(&mut std::io::stdin().lock())?;
    generate_cursor_context_from_bytes(&bytes)
}

pub fn generate_cursor_context_from_bytes(bytes: &[u8]) -> Result<()> {
    let event = crate::cursor_hook::input::parse_session_start(bytes)?;
    let invocation = resolve_cursor_context_invocation(&event);
    generate_context_for_invocation(invocation, true)
}

pub(super) fn generate_context_for_invocation(
    invocation: ContextInvocation,
    use_gate: bool,
) -> Result<()> {
    let stdout = generate_context_output_for_invocation(invocation, use_gate)?;
    print!("{stdout}");
    Ok(())
}

#[cfg(test)]
pub(in crate::context) fn generate_context_for_test(
    invocation: ContextInvocation,
    use_gate: bool,
) -> Result<()> {
    generate_context_for_invocation(invocation, use_gate)
}

#[cfg(test)]
pub(in crate::context) fn generate_context_output_for_test(
    invocation: ContextInvocation,
    use_gate: bool,
) -> Result<String> {
    generate_context_output_for_invocation(invocation, use_gate)
}
