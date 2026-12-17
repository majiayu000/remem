use anyhow::{Context, Result};
use rusqlite::Connection;

const MAX_SCAN_PAGES: usize = 16;

/// Sort once, then admit whole pages from the same cursor. The final page
/// also supplies candidates for downstream filtering and audit.
pub(super) fn fetch_until_admitted<T, I>(
    conn: &Connection,
    target: usize,
    fetch: impl FnOnce(i64) -> rusqlite::Result<I>,
    memory_id: impl Fn(&T) -> i64,
    as_of_epoch: i64,
) -> Result<Vec<T>>
where
    I: Iterator<Item = rusqlite::Result<T>>,
{
    if target == 0 {
        return Ok(Vec::new());
    }
    let page_size = target.clamp(32, 256);
    let scan_limit = (page_size * MAX_SCAN_PAGES) as i64;
    let mut rows = fetch(scan_limit)?;
    let mut collected = Vec::new();
    let mut admitted_count = 0usize;
    for _ in 0..MAX_SCAN_PAGES {
        let start = collected.len();
        for row in rows.by_ref().take(page_size) {
            collected.push(row?);
        }
        let page = &collected[start..];
        let ids = page.iter().map(&memory_id).collect::<Vec<_>>();
        let admitted = crate::truth::admit_many_for_current_context(conn, &ids, as_of_epoch)?;
        admitted_count += ids
            .iter()
            .filter(|id| {
                admitted
                    .get(id)
                    .is_some_and(|row| row.current_context_eligible)
            })
            .count();
        if admitted_count >= target || page.len() < page_size {
            return Ok(collected);
        }
    }
    anyhow::bail!(
        "G2 ranked scan budget exhausted after {scan_limit} rows without finding {target} eligible rows"
    )
}

/// Materialize one fixed ranked window and retain the shortest prefix that
/// contains `target` admitted rows. This avoids rebuilding hybrid ranking from
/// offset zero for every page while keeping the same fail-closed scan budget.
pub(super) fn fetch_bounded_ranked<T>(
    conn: &Connection,
    target: usize,
    initial_limit: i64,
    fetch: impl FnOnce(i64) -> Result<Vec<T>>,
    memory_id: impl Fn(&T) -> i64,
    as_of_epoch: i64,
) -> Result<Vec<T>> {
    fetch_bounded_ranked_where(
        conn,
        target,
        initial_limit,
        fetch,
        memory_id,
        as_of_epoch,
        |_| Ok(true),
    )
}

/// Retain the shortest ranked prefix containing `target` rows that pass both
/// G2 and the caller's remaining admission gates.
pub(super) fn fetch_bounded_ranked_where<T>(
    conn: &Connection,
    target: usize,
    initial_limit: i64,
    fetch: impl FnOnce(i64) -> Result<Vec<T>>,
    memory_id: impl Fn(&T) -> i64,
    as_of_epoch: i64,
    additionally_admitted: impl FnMut(&mut T) -> Result<bool>,
) -> Result<Vec<T>> {
    let window = fetch_bounded_ranked_window(
        conn,
        target,
        initial_limit,
        fetch,
        memory_id,
        as_of_epoch,
        additionally_admitted,
    )?;
    if let Some(shortfall) = window.shortfall {
        anyhow::bail!("{shortfall}");
    }
    Ok(window.rows)
}

/// A scanned ranked window. `shortfall` is set when the scan budget ran out
/// before `target` rows passed every admission gate while more ranked rows
/// remained unscanned; `rows` then holds the whole scanned window.
pub(super) struct BoundedRankedWindow<T> {
    pub(super) rows: Vec<T>,
    pub(super) shortfall: Option<ScanShortfall>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScanShortfall {
    pub(super) scanned: i64,
    pub(super) admitted: usize,
    pub(super) target: usize,
}

impl std::fmt::Display for ScanShortfall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "G2 ranked scan budget exhausted after {} rows without finding {} eligible rows (found {})",
            self.scanned, self.target, self.admitted
        )
    }
}

/// Same scan as [`fetch_bounded_ranked_where`], but a budget shortfall is
/// reported to the caller instead of failing, for readers where fewer than
/// `target` rows is a valid (and separately logged) result.
pub(super) fn fetch_bounded_ranked_window<T>(
    conn: &Connection,
    target: usize,
    initial_limit: i64,
    fetch: impl FnOnce(i64) -> Result<Vec<T>>,
    memory_id: impl Fn(&T) -> i64,
    as_of_epoch: i64,
    mut additionally_admitted: impl FnMut(&mut T) -> Result<bool>,
) -> Result<BoundedRankedWindow<T>> {
    if target == 0 {
        return Ok(BoundedRankedWindow {
            rows: Vec::new(),
            shortfall: None,
        });
    }
    let page_size = initial_limit.max(target as i64).clamp(32, 256);
    let scan_limit = page_size
        .checked_mul(MAX_SCAN_PAGES as i64)
        .context("G2 ranked window size overflow")?;
    let mut rows = fetch(scan_limit)?;
    let source_exhausted = rows.len() < scan_limit as usize;
    let ids = rows.iter().map(&memory_id).collect::<Vec<_>>();
    let admitted = crate::truth::admit_many_for_current_context(conn, &ids, as_of_epoch)?;
    let mut admitted_count = 0usize;
    let mut prefix_len = rows.len();
    for (index, (id, row)) in ids.iter().zip(rows.iter_mut()).enumerate() {
        if admitted
            .get(id)
            .is_some_and(|row| row.current_context_eligible)
            && additionally_admitted(row)?
        {
            admitted_count += 1;
            if admitted_count == target {
                prefix_len = index + 1;
                break;
            }
        }
    }
    let shortfall = (admitted_count < target && !source_exhausted).then_some(ScanShortfall {
        scanned: scan_limit,
        admitted: admitted_count,
        target,
    });
    rows.truncate(prefix_len);
    Ok(BoundedRankedWindow { rows, shortfall })
}

/// Ranked rows one extended pass may cover, counting the first window.
pub(super) const EXTENDED_SCAN_ROWS: i64 = 4096;

/// One bounded pass past a short window. `fetch` re-ranks up to
/// [`EXTENDED_SCAN_ROWS`] rows; rows the first window already scanned are
/// skipped, and only rows that pass G2 and every caller gate are appended, so
/// the first window's drop audit is unchanged and deeper rejected rows are not
/// returned. `admit` runs only on G2-eligible rows. The shortfall is cleared
/// once `target` rows are admitted or the ranked source is exhausted.
pub(super) fn extend_short_window<T>(
    conn: &Connection,
    window: &mut BoundedRankedWindow<T>,
    fetch: impl FnOnce(i64) -> Result<Vec<T>>,
    memory_id: impl Fn(&T) -> i64,
    as_of_epoch: i64,
    mut admit: impl FnMut(&mut T) -> Result<bool>,
) -> Result<()> {
    let Some(shortfall) = window.shortfall else {
        return Ok(());
    };
    let scanned_ids = window
        .rows
        .iter()
        .map(&memory_id)
        .collect::<std::collections::HashSet<_>>();
    let ranked = fetch(EXTENDED_SCAN_ROWS)?;
    let source_exhausted = ranked.len() < EXTENDED_SCAN_ROWS as usize;
    let fresh = ranked
        .into_iter()
        .filter(|row| !scanned_ids.contains(&memory_id(row)))
        .collect::<Vec<_>>();
    let fresh_ids = fresh.iter().map(&memory_id).collect::<Vec<_>>();
    let visibility = crate::truth::admit_many_for_current_context(conn, &fresh_ids, as_of_epoch)?;
    let mut admitted = shortfall.admitted;
    let mut scanned = shortfall.scanned;
    let mut reached_target = false;
    for (id, mut row) in fresh_ids.into_iter().zip(fresh) {
        scanned += 1;
        let eligible = visibility
            .get(&id)
            .is_some_and(|visibility| visibility.current_context_eligible);
        if eligible && admit(&mut row)? {
            window.rows.push(row);
            admitted += 1;
            if admitted >= shortfall.target {
                reached_target = true;
                break;
            }
        }
    }
    window.shortfall = (!reached_target && !source_exhausted).then_some(ScanShortfall {
        scanned,
        admitted,
        target: shortfall.target,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;

    #[test]
    fn legacy_heavy_backfill_advances_bounded_pages() {
        let conn = Connection::open_in_memory().expect("in-memory connection");
        super::super::tests::setup_context_schema(&conn);
        for id in 1..=40 {
            super::super::tests::insert_memory(
                &conn,
                id,
                "demo/project",
                Some(&format!("paged-{id}")),
                "bugfix",
                &format!("memory {id}"),
                "body",
                1_710_000_000,
            );
        }
        conn.execute(
            "UPDATE memory_candidates SET review_status = 'rejected'
             WHERE id BETWEEN 7200001 AND 7200032",
            [],
        )
        .expect("make first page G2-ineligible");
        let recent = super::super::recent_memory::query_owner_included_memory_rows(
            &conn,
            "demo/project",
            None,
            &[],
            1,
            1_710_000_000,
        )
        .expect("read the short second page in ID order for equal timestamps");
        assert_eq!(
            recent.iter().map(|row| row.memory.id).collect::<Vec<_>>(),
            (1..=40).collect::<Vec<_>>()
        );

        let rows = fetch_until_admitted(
            &conn,
            1,
            |limit| {
                assert_eq!(limit, 512);
                // An error on page three must not be read after page two qualifies.
                Ok((1_i64..=64)
                    .map(Ok)
                    .chain([Err(rusqlite::Error::InvalidQuery)]))
            },
            |id| *id,
            1_710_000_000,
        )
        .expect("paged backfill");

        assert_eq!(rows, (1..=64).collect::<Vec<_>>());
    }

    #[test]
    fn recent_backfill_propagates_a_read_failure_in_the_current_page() {
        let conn = Connection::open_in_memory().unwrap();
        let error = fetch_until_admitted(
            &conn,
            1,
            |_| Ok([Ok(1_i64), Err(rusqlite::Error::InvalidQuery)].into_iter()),
            |id| *id,
            1_710_000_000,
        )
        .expect_err("an unreadable candidate must not truncate a page");
        assert!(matches!(
            error.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::InvalidQuery)
        ));
    }

    #[test]
    fn legacy_heavy_backfill_reports_total_budget_exhaustion() {
        let conn = Connection::open_in_memory().expect("in-memory connection");
        super::super::tests::setup_context_schema(&conn);
        let error = fetch_until_admitted(
            &conn,
            1,
            |_| Ok((1_i64..=512).map(Ok)),
            |id| *id,
            1_710_000_000,
        )
        .expect_err("missing rows must exhaust the bounded scan");

        assert!(error.to_string().contains("scan budget exhausted"));
    }

    #[test]
    fn bounded_window_reports_shortfall_instead_of_failing() {
        let conn = Connection::open_in_memory().expect("in-memory connection");
        super::super::tests::setup_context_schema(&conn);
        for id in [3_i64, 9] {
            super::super::tests::insert_memory(
                &conn,
                id,
                "demo/project",
                Some(&format!("short-{id}")),
                "bugfix",
                &format!("memory {id}"),
                "body",
                1_710_000_000,
            );
        }
        let source = (1_i64..=600).collect::<Vec<_>>();
        let window = fetch_bounded_ranked_window(
            &conn,
            4,
            4,
            |limit| Ok(source.iter().take(limit as usize).copied().collect()),
            |id| *id,
            1_710_000_000,
            |_| Ok(true),
        )
        .expect("short window is not an error");

        assert_eq!(
            window.shortfall,
            Some(ScanShortfall {
                scanned: 512,
                admitted: 2,
                target: 4,
            })
        );
        assert_eq!(window.rows.len(), 512);

        let error = fetch_bounded_ranked_where(
            &conn,
            4,
            4,
            |limit| Ok(source.iter().take(limit as usize).copied().collect()),
            |id| *id,
            1_710_000_000,
            |_| Ok(true),
        )
        .expect_err("strict readers keep failing closed");
        assert!(error.to_string().contains("scan budget exhausted"));
    }

    fn insert_eligible(conn: &Connection, ids: &[i64]) {
        for &id in ids {
            super::super::tests::insert_memory(
                conn,
                id,
                "demo/project",
                Some(&format!("extended-{id}")),
                "bugfix",
                &format!("memory {id}"),
                "body",
                1_710_000_000,
            );
        }
    }

    fn short_window(conn: &Connection, source: &[i64]) -> BoundedRankedWindow<i64> {
        let window = fetch_bounded_ranked_window(
            conn,
            4,
            4,
            |limit| Ok(source.iter().take(limit as usize).copied().collect()),
            |id| *id,
            1_710_000_000,
            |_| Ok(true),
        )
        .expect("first window");
        assert!(
            window.shortfall.is_some(),
            "first window must come up short"
        );
        window
    }

    #[test]
    fn extended_pass_appends_only_admitted_rows_past_the_first_window() {
        let conn = Connection::open_in_memory().expect("in-memory connection");
        super::super::tests::setup_context_schema(&conn);
        insert_eligible(&conn, &[3, 540, 580, 590, 595]);
        let source = (1_i64..=600).collect::<Vec<_>>();
        let mut window = short_window(&conn, &source);
        let mut gated = Vec::new();

        extend_short_window(
            &conn,
            &mut window,
            |limit| {
                assert_eq!(limit, EXTENDED_SCAN_ROWS);
                Ok(source.iter().take(limit as usize).copied().collect())
            },
            |id| *id,
            1_710_000_000,
            |id| {
                gated.push(*id);
                Ok(*id != 580)
            },
        )
        .expect("extended pass");

        assert_eq!(
            gated,
            vec![540, 580, 590, 595],
            "gates see only G2-eligible fresh rows"
        );
        assert_eq!(window.shortfall, None);
        assert_eq!(window.rows.len(), 512 + 3);
        assert_eq!(&window.rows[512..], &[540, 590, 595]);
    }

    #[test]
    fn extended_pass_skips_rows_the_first_window_scanned() {
        let conn = Connection::open_in_memory().expect("in-memory connection");
        super::super::tests::setup_context_schema(&conn);
        insert_eligible(&conn, &[3, 700]);
        let source = (1_i64..=800).collect::<Vec<_>>();
        let mut window = short_window(&conn, &source);
        // A re-ranked source may move first-window rows; they are not rescanned.
        let reranked = source.iter().rev().copied().collect::<Vec<_>>();
        let mut gated = Vec::new();

        extend_short_window(
            &conn,
            &mut window,
            |limit| Ok(reranked.iter().take(limit as usize).copied().collect()),
            |id| *id,
            1_710_000_000,
            |id| {
                gated.push(*id);
                Ok(true)
            },
        )
        .expect("extended pass");

        assert_eq!(gated, vec![700]);
        assert_eq!(
            window.shortfall, None,
            "exhausted source is not a shortfall"
        );
        assert_eq!(window.rows.last(), Some(&700));
    }

    #[test]
    fn extended_pass_reports_the_remaining_shortfall() {
        let conn = Connection::open_in_memory().expect("in-memory connection");
        super::super::tests::setup_context_schema(&conn);
        insert_eligible(&conn, &[3]);
        let source = (1_i64..=5_000).collect::<Vec<_>>();
        let mut window = short_window(&conn, &source);

        extend_short_window(
            &conn,
            &mut window,
            |limit| Ok(source.iter().take(limit as usize).copied().collect()),
            |id| *id,
            1_710_000_000,
            |_| Ok(true),
        )
        .expect("extended pass");

        assert_eq!(
            window.shortfall,
            Some(ScanShortfall {
                scanned: EXTENDED_SCAN_ROWS,
                admitted: 1,
                target: 4,
            })
        );
        assert_eq!(window.rows.len(), 512);
    }
}
