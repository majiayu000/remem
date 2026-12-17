use anyhow::Result;
use rusqlite::Connection;

pub(super) fn push_owner_included_filter(
    conn: &Connection,
    project: &str,
    idx: &mut usize,
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> Result<()> {
    push_owner_included_filter_indexed(conn, project, "memories", idx, conditions, params)
}

pub(super) fn push_owner_included_filter_indexed(
    conn: &Connection,
    project: &str,
    table_ref: &str,
    idx: &mut usize,
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> Result<()> {
    let paths = bind_project_paths(conn, project, idx, params)?;
    let ids = crate::project_alias::project_candidate_ids_sql("memories", &paths);
    conditions.push(format!("{table_ref}.id IN ({ids})"));
    conditions.push(included_owner_sql(&paths));
    Ok(())
}

fn included_owner_sql(paths: &str) -> String {
    // Unary + keeps SQLite from scanning all repos via the owner_scope
    // prefix. The project indexes supply rowids for these ownership checks.
    format!(
        "((owner_scope = 'repo' AND owner_key IN ({paths}))
          OR (+owner_scope = 'repo' AND target_project IN ({paths}))
          OR (+owner_scope IS NULL AND project IN ({paths})
              AND COALESCE(scope, 'project') != 'global'))"
    )
}

fn bind_project_paths(
    conn: &Connection,
    project: &str,
    idx: &mut usize,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> Result<String> {
    let paths = crate::project_alias::project_filter_values(conn, project)?;
    params.push(Box::new(serde_json::to_string(&paths)?));
    let values = format!("SELECT value FROM json_each(?{idx})");
    *idx += 1;
    Ok(values)
}

pub(super) fn push_owner_excluded_filter(
    conn: &Connection,
    project: &str,
    idx: &mut usize,
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> Result<()> {
    let paths = bind_project_paths(conn, project, idx, params)?;
    conditions.push(format!("NOT {}", included_owner_sql(&paths)));
    Ok(())
}

pub(super) fn push_context_related_filter(
    conn: &Connection,
    project: &str,
    idx: &mut usize,
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> Result<()> {
    let mut clauses = Vec::new();
    for column in ["project", "source_project", "target_project", "owner_key"] {
        let (clause, next) =
            crate::project_alias::push_project_value_filter(conn, column, project, *idx, params)?;
        *idx = next;
        clauses.push(clause);
    }
    conditions.push(format!("({})", clauses.join(" OR ")));
    Ok(())
}

pub(super) fn push_excluded_type_filter(
    excluded_types: &[&str],
    idx: &mut usize,
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) {
    if excluded_types.is_empty() {
        return;
    }
    let placeholders: Vec<String> = excluded_types
        .iter()
        .map(|memory_type| {
            let placeholder = format!("?{idx}");
            params.push(Box::new((*memory_type).to_string()));
            *idx += 1;
            placeholder
        })
        .collect();
    conditions.push(format!("memory_type NOT IN ({})", placeholders.join(", ")));
}

/// Semantic-slot filter for SessionStart preselection.
///
/// A semantic slot is represented by one row: its current pointer. When an
/// active policy suppression hides that pointer row, the slot's newest other
/// visible row stands in for it, so CurrentTruth still gets a seed for the
/// slot and can keep its verified winner in Core (#1139). The suppressed
/// pointer row itself stays out through `memory_policy_filter_sql`, and older
/// rows of the slot stay out as they do while the pointer is visible.
pub(super) fn push_context_state_slot_filter(table_ref: &str, conditions: &mut Vec<String>) {
    let peer_current = crate::memory::memory_current_filter_sql(
        "slot_peer.status",
        "slot_peer.expires_at_epoch",
        false,
    );
    conditions.push(format!(
        "({current} OR (EXISTS (
             SELECT 1
             FROM memory_state_keys slot_sk
             JOIN memories slot_ptr ON slot_ptr.id = slot_sk.current_memory_id
             WHERE slot_sk.id = {table_ref}.state_key_id
               AND NOT {pointer_visible}
         ) AND NOT EXISTS (
             SELECT 1
             FROM memories slot_peer
             WHERE slot_peer.state_key_id = {table_ref}.state_key_id
               AND slot_peer.id <> {table_ref}.id
               AND {peer_current}
               AND {peer_visible}
               AND (slot_peer.updated_at_epoch > {table_ref}.updated_at_epoch
                    OR (slot_peer.updated_at_epoch = {table_ref}.updated_at_epoch
                        AND slot_peer.id > {table_ref}.id))
         )))",
        current = crate::memory::memory_state_key_current_filter_sql(table_ref),
        pointer_visible = crate::memory::suppression::memory_policy_filter_sql("slot_ptr"),
        peer_visible = crate::memory::suppression::memory_policy_filter_sql("slot_peer"),
    ));
}
