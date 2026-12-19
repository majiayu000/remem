use anyhow::Result;
use rusqlite::Connection;

use crate::memory;

use super::filters::{
    push_context_state_slot_filter, push_excluded_type_filter, push_owner_included_filter,
};
use super::query::{map_context_memory_row, ContextMemoryRow, MEMORY_OWNER_COLS};

pub(super) fn query_owner_included_memory_rows(
    conn: &Connection,
    project: &str,
    current_branch: Option<&str>,
    excluded_types: &[&str],
    target: usize,
    visibility_epoch: i64,
) -> Result<Vec<ContextMemoryRow>> {
    let mut conditions = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let mut idx = 1;
    push_owner_included_filter(conn, project, &mut idx, &mut conditions, &mut params)?;
    conditions.push(crate::memory::memory_current_filter_sql(
        // Keep the low-selectivity cleanup index out of this owner-scoped lookup.
        "+status",
        "expires_at_epoch",
        false,
    ));
    push_context_state_slot_filter("memories", &mut conditions);
    conditions.push(crate::memory::suppression::memory_policy_filter_sql(
        "memories",
    ));
    if let Some(branch) = current_branch.filter(|branch| !branch.trim().is_empty()) {
        conditions.push(format!("(branch = ?{idx} OR branch IS NULL)"));
        params.push(Box::new(branch.to_string()));
        idx += 1;
    }

    push_excluded_type_filter(excluded_types, &mut idx, &mut conditions, &mut params);
    let sql = format!(
        "SELECT {}, {} FROM memories NOT INDEXED \
         WHERE {} \
         ORDER BY updated_at_epoch DESC, id ASC LIMIT ?{idx}",
        memory::MEMORY_COLS,
        MEMORY_OWNER_COLS,
        conditions.join(" AND "),
    );
    let mut stmt = conn.prepare(&sql)?;
    super::g2_backfill::fetch_until_admitted(
        conn,
        target,
        |limit| {
            params.push(Box::new(limit));
            let refs = crate::db::to_sql_refs(&params);
            stmt.query_map(refs.as_slice(), map_context_memory_row)
        },
        |row| row.memory.id,
        visibility_epoch,
    )
}
