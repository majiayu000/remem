use serde::Deserialize;

#[cfg(test)]
use super::redaction::{
    hook_payload_preview_redaction_input, redact_token,
    HOOK_PAYLOAD_PREVIEW_REDACTION_LOOKAHEAD_BYTES,
};
use super::redaction::{redact_and_truncate, redact_log_summary};
pub(crate) use super::redaction::{
    redact_hook_payload_preview, redact_projected_project_text, redact_projected_sensitive_text,
    redact_sensitive_text, redact_sensitive_value, redact_structured_sensitive_text,
};
use crate::adapter::{EventSummary, ParsedHookEvent};
use crate::db;
use crate::memory::raw_archive::redact_archived_text;
use crate::observe::short_path;

#[cfg(test)]
mod tests;

/// Project a rendered label without revalidating expanded redaction markers.
pub(crate) fn redact_session_label(
    mut label: crate::memory::session_label::SessionLabelView,
) -> crate::memory::session_label::SessionLabelView {
    if let Some(topic) = label.session_topic.as_deref() {
        // Preserve whole-line assignment redaction before applying the stricter
        // inline/option redactor. Rendered labels already passed topic validation.
        let safe_topic = redact_projected_sensitive_text(&redact_sensitive_text(topic));
        label.display_label = label
            .display_label
            .map(|text| text.replacen(topic, &safe_topic, 1));
        label.display_title = label.display_title.replacen(topic, &safe_topic, 1);
        label.session_topic = Some(safe_topic);
    }
    label.display_label = label
        .display_label
        .as_deref()
        .map(redact_projected_sensitive_text);
    label.display_title = redact_projected_sensitive_text(&label.display_title);
    label
}

const ACTION_TOOLS: &[&str] = &[
    "Write",
    "Edit",
    "NotebookEdit",
    "Bash",
    "Grep",
    "Glob",
    "Task",
    "Agent",
];

const SKIP_TOOLS: &[&str] = &[
    "ListMcpResourcesTool",
    "SlashCommand",
    "Skill",
    "TodoWrite",
    "AskUserQuestion",
    "TaskCreate",
    "TaskUpdate",
    "TaskList",
    "TaskGet",
    "EnterPlanMode",
    "ExitPlanMode",
];

const BASH_SKIP_PREFIXES: &[&str] = &[
    "git status",
    "git log",
    "git diff",
    "git branch",
    "git stash list",
    "git remote",
    "git fetch",
    "git show",
    "ls",
    "pwd",
    "echo ",
    "which ",
    "type ",
    "whereis ",
    "cat ",
    "head ",
    "tail ",
    "wc ",
    "file ",
    "npm install",
    "npm ci",
    "yarn install",
    "pnpm install",
    "cargo build",
    "cargo check",
    "cargo clippy",
    "cargo fmt",
    "cd ",
    "pushd ",
    "popd",
    "lsof ",
    "ps ",
    "top",
    "htop",
    "df ",
    "du ",
];

const SEARCH_RESPONSE_PREVIEW_BYTES: usize = 240;

#[derive(Debug, Deserialize)]
struct HookInput {
    session_id: Option<String>,
    cwd: Option<String>,
    reference_time_epoch: Option<i64>,
    created_at_epoch: Option<i64>,
    timestamp: Option<serde_json::Value>,
    tool_name: Option<String>,
    tool_input: Option<serde_json::Value>,
    tool_response: Option<serde_json::Value>,
    tool_output: Option<serde_json::Value>,
    tool_result: Option<serde_json::Value>,
}

pub(crate) fn parse_tool_hook(raw_json: &str) -> Option<ParsedHookEvent> {
    let hook: HookInput = match serde_json::from_str(raw_json) {
        Ok(hook) => hook,
        Err(e) => {
            crate::log::error(
                "adapter",
                &format!(
                    "failed to parse hook payload: {e}; raw (truncated): {}",
                    redact_hook_payload_preview(raw_json, 512)
                ),
            );
            return None;
        }
    };
    let session_id = hook.session_id?;
    let cwd = hook.cwd;
    let reference_time_epoch = hook
        .reference_time_epoch
        .or(hook.created_at_epoch)
        .or_else(|| {
            hook.timestamp.as_ref().and_then(|value| {
                crate::memory::reference_time::parse_json_epoch_value(Some(value))
            })
        });
    let project = db::project_from_cwd(cwd.as_deref().unwrap_or("."));
    Some(ParsedHookEvent {
        session_id,
        cwd,
        project,
        reference_time_epoch,
        tool_name: hook.tool_name.unwrap_or_else(|| "unknown".into()),
        tool_input: hook.tool_input,
        tool_response: hook.tool_response.or(hook.tool_output).or(hook.tool_result),
    })
}

pub(crate) fn should_skip_tool(tool_name: &str) -> bool {
    SKIP_TOOLS.contains(&tool_name) || !ACTION_TOOLS.contains(&tool_name)
}

pub fn should_skip_bash_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    let lowered = trimmed.to_lowercase();

    if is_search_command(trimmed, &lowered) {
        return !is_bounded_search_command(trimmed, &lowered);
    }

    BASH_SKIP_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
        || lowered.contains("| grep ")
        || is_read_only_polling_cmd(&lowered)
}

fn is_search_tool_input(tool_name: &str, input: &Option<serde_json::Value>) -> bool {
    match tool_name {
        "Grep" | "Glob" => true,
        "Bash" => input
            .as_ref()
            .and_then(|value| value.get("command"))
            .and_then(|command| command.as_str())
            .is_some_and(|command| {
                is_bounded_search_command(command.trim(), &command.trim().to_lowercase())
            }),
        _ => false,
    }
}

fn is_bounded_search_command(trimmed: &str, lowered: &str) -> bool {
    let tokens = shell_like_tokens(trimmed);
    if tokens.is_empty() {
        return false;
    }

    if tokens.first().is_some_and(|token| token == "find") {
        return find_has_target_path(&tokens);
    }

    if lowered.starts_with("git grep ") {
        return true;
    }

    if tokens.first().is_some_and(|token| token == "rg") {
        return search_has_explicit_scope(&tokens[1..], 1);
    }

    if tokens.first().is_some_and(|token| token == "grep") {
        return search_has_explicit_scope(&tokens[1..], 1);
    }

    false
}

fn is_search_command(trimmed: &str, lowered: &str) -> bool {
    let tokens = shell_like_tokens(trimmed);
    tokens
        .first()
        .is_some_and(|token| matches!(token.as_str(), "rg" | "grep" | "find"))
        || lowered.starts_with("git grep ")
}

fn shell_like_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }

        if ch == '\\' {
            escaped = true;
            continue;
        }

        if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }

        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            continue;
        }

        if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(current.to_lowercase());
                current.clear();
            }
            continue;
        }

        current.push(ch);
    }

    if !current.is_empty() {
        tokens.push(current.to_lowercase());
    }

    tokens
}

fn search_has_explicit_scope(tokens: &[String], required_query_terms: usize) -> bool {
    let mut query_terms = 0usize;
    let mut index = 0usize;
    while index < tokens.len() {
        let token = &tokens[index];
        if token == "--" {
            return tokens[index + 1..]
                .iter()
                .any(|candidate| is_scoped_path(candidate));
        }
        if token.starts_with('-') {
            if option_supplies_query(token) {
                query_terms += 1;
                index += 1;
                continue;
            }
            if option_consumes_next(token) {
                if option_consumes_query(token) && index + 1 < tokens.len() {
                    query_terms += 1;
                }
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }

        if query_terms < required_query_terms {
            query_terms += 1;
            index += 1;
            continue;
        }

        if is_scoped_path(token) {
            return true;
        }
        index += 1;
    }
    false
}

fn option_consumes_query(token: &str) -> bool {
    matches!(token, "-e" | "--regexp")
}

fn option_supplies_query(token: &str) -> bool {
    token.starts_with("-e") && token.len() > 2 || token.starts_with("--regexp=")
}

fn option_consumes_next(token: &str) -> bool {
    matches!(
        token,
        "-e" | "--regexp"
            | "-f"
            | "--file"
            | "-g"
            | "--glob"
            | "--type"
            | "-t"
            | "--type-not"
            | "-T"
            | "-m"
            | "--max-count"
            | "-A"
            | "--after-context"
            | "-B"
            | "--before-context"
            | "-C"
            | "--context"
    )
}

fn find_has_target_path(tokens: &[String]) -> bool {
    tokens
        .iter()
        .skip(1)
        .find(|token| !token.starts_with('-') && !find_expression_token(token))
        .is_some_and(|path| is_scoped_path(path))
}

fn find_expression_token(token: &str) -> bool {
    matches!(
        token,
        "!" | "(" | ")" | "-name" | "-iname" | "-path" | "-type" | "-maxdepth" | "-mindepth"
    )
}

fn is_scoped_path(token: &str) -> bool {
    token != "." && token != "/" && token != "~" && !token.starts_with('|')
}

fn is_read_only_polling_cmd(cmd_lower: &str) -> bool {
    let is_curl = cmd_lower.starts_with("curl ");
    let has_mutation_method = cmd_lower.contains("-x post")
        || cmd_lower.contains("-x put")
        || cmd_lower.contains("-x patch")
        || cmd_lower.contains("-x delete")
        || cmd_lower.contains("--request post")
        || cmd_lower.contains("--request put")
        || cmd_lower.contains("--request patch")
        || cmd_lower.contains("--request delete");

    if is_curl && !has_mutation_method {
        return true;
    }

    cmd_lower.starts_with("sleep ") && cmd_lower.contains("&& curl ")
}

pub(crate) fn event_summary(
    tool_name: &str,
    input: &Option<serde_json::Value>,
    response: &Option<serde_json::Value>,
) -> Option<EventSummary> {
    match tool_name {
        "Edit" => file_event(input, "file_path", "file_edit", "Edit "),
        "Write" => file_event(input, "file_path", "file_create", "Create "),
        "NotebookEdit" => notebook_event(input),
        // The stored label only drops recognizable credentials, so ordinary
        // commands and paths stay as they were typed.
        "Bash" => bash_event(input, response, redact_archived_text),
        "Grep" => grep_event(input),
        "Glob" => glob_event(input),
        "Agent" | "Task" => agent_event(input, redact_archived_text),
        _ => None,
    }
}

/// Render an event for the plaintext log.
///
/// The log rules are stricter than the stored label's. They have to see the
/// whole command or description, because the stored label may already have cut
/// a value they would recognize. Hosts with their own event types write labels
/// that carry no tool input.
pub(crate) fn event_log_summary(event: &ParsedHookEvent, summary: &EventSummary) -> String {
    let relabeled = match summary.event_type.as_str() {
        "bash" => bash_event(&event.tool_input, &event.tool_response, redact_log_summary),
        "agent" => agent_event(&event.tool_input, redact_log_summary),
        _ => None,
    };
    relabeled.map_or_else(
        || redact_log_summary(&summary.summary),
        |relabeled| relabeled.summary,
    )
}

fn file_event(
    input: &Option<serde_json::Value>,
    field: &str,
    event_type: &str,
    prefix: &str,
) -> Option<EventSummary> {
    let file = input.as_ref()?.get(field)?.as_str()?;
    Some(EventSummary {
        event_type: event_type.into(),
        summary: format!("{}{}", prefix, short_path(file)),
        detail: None,
        files_json: serde_json::to_string(&[file]).ok(),
        exit_code: None,
    })
}

fn notebook_event(input: &Option<serde_json::Value>) -> Option<EventSummary> {
    let file = input
        .as_ref()?
        .get("notebook_path")?
        .as_str()
        .or_else(|| input.as_ref()?.get("file_path")?.as_str())?;
    Some(EventSummary {
        event_type: "file_edit".into(),
        summary: format!("NotebookEdit {}", short_path(file)),
        detail: None,
        files_json: serde_json::to_string(&[file]).ok(),
        exit_code: None,
    })
}

fn bash_event(
    input: &Option<serde_json::Value>,
    response: &Option<serde_json::Value>,
    redact_label: fn(&str) -> String,
) -> Option<EventSummary> {
    let command = input.as_ref()?.get("command")?.as_str()?;
    let is_search = is_search_tool_input("Bash", input);
    let exit_code = response
        .as_ref()
        .and_then(|value| value.get("exitCode"))
        .and_then(|code| code.as_i64())
        .map(|code| code as i32);
    let stderr = if exit_code.unwrap_or(0) != 0 {
        response
            .as_ref()
            .and_then(|value| value.get("stderr"))
            .and_then(|stderr| stderr.as_str())
            .map(|stderr| {
                if is_search {
                    redact_and_truncate(stderr, SEARCH_RESPONSE_PREVIEW_BYTES)
                } else {
                    db::truncate_str(&redact_archived_text(stderr), 500).to_string()
                }
            })
    } else {
        None
    };
    let code_label = exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "?".into());
    let event_type = if is_search { "search" } else { "bash" };
    let verb = if is_search { "Search" } else { "Run" };
    let command_label = if is_search {
        redact_and_truncate(command.trim(), 60)
    } else {
        db::truncate_str(&redact_label(command.trim()), 60).to_string()
    };

    Some(EventSummary {
        event_type: event_type.into(),
        summary: format!("{} `{}` (exit {})", verb, command_label, code_label),
        detail: stderr,
        files_json: None,
        exit_code,
    })
}

fn grep_event(input: &Option<serde_json::Value>) -> Option<EventSummary> {
    let pattern = input.as_ref()?.get("pattern")?.as_str().unwrap_or("?");
    let path = input
        .as_ref()
        .and_then(|value| value.get("path"))
        .and_then(|path| path.as_str())
        .unwrap_or(".");
    Some(EventSummary {
        event_type: "search".into(),
        summary: format!(
            "Grep '{}' in {}",
            redact_and_truncate(pattern, 40),
            short_path(path)
        ),
        detail: None,
        files_json: None,
        exit_code: None,
    })
}

fn glob_event(input: &Option<serde_json::Value>) -> Option<EventSummary> {
    let pattern = input.as_ref()?.get("pattern")?.as_str().unwrap_or("?");
    Some(EventSummary {
        event_type: "search".into(),
        summary: format!("Glob {}", redact_and_truncate(pattern, 80)),
        detail: None,
        files_json: None,
        exit_code: None,
    })
}

fn agent_event(
    input: &Option<serde_json::Value>,
    redact_label: fn(&str) -> String,
) -> Option<EventSummary> {
    let desc = input
        .as_ref()
        .and_then(|value| value.get("description").or_else(|| value.get("prompt")))
        .and_then(|desc| desc.as_str())
        .unwrap_or("agent task");
    Some(EventSummary {
        event_type: "agent".into(),
        summary: format!("Agent: {}", db::truncate_str(&redact_label(desc), 80)),
        detail: None,
        files_json: None,
        exit_code: None,
    })
}
