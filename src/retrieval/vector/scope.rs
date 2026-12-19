use rusqlite::types::ToSql;

use super::VectorSearchFilters;

/// Eligibility assembled by trusted Rust callers, never caller-supplied SQL.
/// Both executors apply it before nearest-neighbor selection.
pub(crate) struct VectorSearchScope {
    pub(super) conditions: Vec<String>,
    pub(super) values: Vec<Box<dyn ToSql>>,
    indexed_project: bool,
}

impl VectorSearchScope {
    pub(crate) fn from_indexed_project(
        conditions: Vec<String>,
        values: Vec<Box<dyn ToSql>>,
    ) -> Self {
        Self {
            conditions,
            values,
            indexed_project: true,
        }
    }

    pub(super) fn from_filters(filters: VectorSearchFilters<'_>) -> Self {
        let (conditions, values) =
            super::super::vector_candidates::memory_filter_conditions(filters, 1);
        Self {
            conditions,
            values,
            indexed_project: false,
        }
    }

    /// A small project has no need for KNN pruning. This probe only selects
    /// an execution plan. The scoring query always checks full eligibility.
    pub(super) fn project_fits_window(
        &self,
        conn: &rusqlite::Connection,
        k: usize,
    ) -> anyhow::Result<bool> {
        if !self.indexed_project {
            return Ok(false);
        }
        let sql = format!(
            "SELECT NOT EXISTS (SELECT 1 FROM memories m NOT INDEXED
                                WHERE {} LIMIT 1 OFFSET {k})",
            self.predicate()
        );
        Ok(conn.query_row(
            &sql,
            crate::db::to_sql_refs(&self.values).as_slice(),
            |row| row.get(0),
        )?)
    }

    pub(super) fn predicate(&self) -> String {
        if self.conditions.is_empty() {
            "1 = 1".to_string()
        } else {
            self.conditions.join(" AND ")
        }
    }

    pub(super) fn eligible_ids_sql(&self, model_idx: usize, dimensions_idx: usize) -> String {
        format!(
            "SELECT e.memory_id FROM memory_embeddings e
             JOIN memories m ON m.id = e.memory_id
             WHERE e.model = ?{model_idx} AND e.dimensions = ?{dimensions_idx}
               AND {}",
            self.predicate()
        )
    }
}
