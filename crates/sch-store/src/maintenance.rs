use super::{MaintenanceReport, Store, is_busy_error, retry_busy};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{io::ErrorKind, path::Path, time::Duration};

const SESSION_LIMIT: i64 = 50_000;
const TELEMETRY_LIMIT: i64 = 5_000;
const TRIM_INTERVAL: i64 = 512;

#[derive(Debug, serde::Serialize)]
pub struct MaintenanceStatus {
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub free_bytes: u64,
    pub session_rows: i64,
    pub telemetry_rows: i64,
    pub pending_reviews: i64,
    pub eligible_sessions: i64,
    pub eligible_telemetry: i64,
    pub eligible_reviews: i64,
}

fn cutoff(days: i64, limit: i64) -> Result<i64> {
    ensure!(
        days > 0 && limit > 0,
        "retention days and telemetry limit must be positive"
    );
    let seconds = days
        .checked_mul(86_400)
        .ok_or_else(|| anyhow::anyhow!("retention days exceed the supported range"))?;
    Ok(Store::now_unix() - seconds)
}

fn trim_sessions(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM session_seen WHERE rowid <=
        (SELECT rowid FROM session_seen ORDER BY rowid DESC LIMIT 1 OFFSET ?1)",
        [SESSION_LIMIT],
    )
}

/// Preserve cumulative dashboard totals without keeping session IDs or per-call history.
fn trim_telemetry(conn: &Connection, keep: i64) -> rusqlite::Result<usize> {
    let last: Option<i64> = conn
        .query_row(
            "SELECT id FROM telemetry_savings ORDER BY id DESC LIMIT 1 OFFSET ?1",
            [keep],
            |r| r.get(0),
        )
        .optional()?;
    let Some(last) = last else { return Ok(0) };
    let sums: [i64; 4] = conn.query_row(
        "SELECT COUNT(*),SUM(full_file_tokens),SUM(returned_tokens),SUM(saved_tokens)
        FROM telemetry_savings WHERE id<=?1",
        [last],
        |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
    )?;
    let mut upsert = conn.prepare_cached(
        "INSERT INTO sch_meta(key,value) VALUES(?1,?2)
        ON CONFLICT(key) DO UPDATE SET value=sch_meta.value+excluded.value",
    )?;
    for (key, value) in [
        "savings.calls",
        "savings.full",
        "savings.returned",
        "savings.saved",
    ]
    .into_iter()
    .zip(sums)
    {
        upsert.execute(params![key, value])?;
    }
    conn.execute("DELETE FROM telemetry_savings WHERE id<=?1", [last])
}

pub(super) enum Bookkeeping {
    Seen,
    Savings,
}

const SAVINGS_BATCH_SIZE: usize = 64;

pub(super) struct SavingsReceipt {
    session: String,
    tool: String,
    pub(super) full: i64,
    pub(super) returned: i64,
    ts: i64,
}

impl SavingsReceipt {
    pub(super) fn saved(&self) -> i64 {
        self.full.saturating_sub(self.returned).max(0)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Err(error) = self.flush_savings() {
            tracing::warn!("could not persist remaining read receipts: {error:#}");
        }
    }
}

impl Store {
    /// Only long-lived MCP connections batch optional savings. A commit per
    /// query would grow a pinned WAL and invalidate peer caches on every read.
    pub fn enable_savings_batching(&mut self) {
        self.pending_savings.get_or_insert_with(Default::default);
    }

    pub fn record_savings(
        &self,
        session_id: &str,
        tool_name: &str,
        full_file_tokens: i64,
        returned_tokens: i64,
    ) -> Result<()> {
        if self.rebuild_running() {
            return Ok(());
        }
        let item = SavingsReceipt {
            session: session_id.into(),
            tool: tool_name.into(),
            full: full_file_tokens,
            returned: returned_tokens,
            ts: Self::now_unix(),
        };
        if let Some(batch) = &self.pending_savings {
            let mut batch = batch.borrow_mut();
            batch.push(item);
            if batch.len() < SAVINGS_BATCH_SIZE {
                return Ok(());
            }
            drop(batch);
            return self.flush_savings();
        }
        self.write_savings(&[item])
    }

    fn flush_savings(&self) -> Result<()> {
        let Some(batch) = &self.pending_savings else {
            return Ok(());
        };
        let mut batch = batch.borrow_mut();
        if batch.is_empty() {
            return Ok(());
        }
        let result = self.write_savings(&batch);
        batch.clear();
        result
    }

    fn write_savings(&self, items: &[SavingsReceipt]) -> Result<()> {
        self.record_bookkeeping(Bookkeeping::Savings, |conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO telemetry_savings (session_id,tool_name,full_file_tokens,returned_tokens,saved_tokens,ts)
                 VALUES (?1,?2,?3,?4,?5,?6)",
            )?;
            for item in items {
                stmt.execute(params![item.session, item.tool, item.full, item.returned, item.saved(), item.ts])?;
            }
            Ok(items.len())
        })
    }

    /// Run bounded retention in the same transaction as the triggering insert. Count
    /// only our bookkeeping rows so unrelated index writes still invalidate caches.
    pub(super) fn record_bookkeeping(
        &self,
        kind: Bookkeeping,
        insert: impl Fn(&Connection) -> rusqlite::Result<usize>,
    ) -> Result<()> {
        if self.rebuild_running() {
            return Ok(());
        }
        // Optional read receipts must not inherit the indexer's multi-second
        // writer retry policy. Restore the caller's timeout on every result.
        let timeout: u64 = self
            .conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
        self.conn.busy_timeout(Duration::ZERO)?;
        let result = (|| -> rusqlite::Result<u64> {
            let tx = self.conn.unchecked_transaction()?;
            let mut changes = insert(&tx)?;
            let row = tx.last_insert_rowid();
            // A batch starting at a non-multiple can cross the trim boundary.
            if changes > 0 && row % TRIM_INTERVAL < changes as i64 {
                match kind {
                    Bookkeeping::Seen if row > SESSION_LIMIT => changes += trim_sessions(&tx)?,
                    Bookkeeping::Savings if row > TELEMETRY_LIMIT => {
                        let dropped = trim_telemetry(&tx, TELEMETRY_LIMIT)?;
                        if dropped > 0 {
                            changes += dropped + 4;
                        }
                    }
                    _ => {}
                }
            }
            tx.commit()?;
            Ok(changes as u64)
        })();
        self.conn.busy_timeout(Duration::from_millis(timeout))?;
        let changes = match result {
            Err(err) if is_busy_error(&err) => return Ok(()),
            other => other?,
        };
        self.bookkeeping_changes
            .set(self.bookkeeping_changes.get() + changes);
        Ok(())
    }

    /// Count candidates in a single read snapshot. Disk sizes exclude the WAL
    /// from db_bytes; free_bytes are reusable pages, not promised OS savings.
    pub fn maintenance_status(&self, days: i64, limit: i64) -> Result<MaintenanceStatus> {
        let cutoff = cutoff(days, limit)?;
        let (db_bytes, wal_bytes) = if let Some(path) = self.conn.path().filter(|p| !p.is_empty()) {
            let main = std::fs::metadata(Path::new(path))?.len();
            let wal = match std::fs::metadata(format!("{path}-wal")) {
                Ok(meta) => meta.len(),
                Err(e) if e.kind() == ErrorKind::NotFound => 0,
                Err(e) => return Err(e.into()),
            };
            (main, wal)
        } else {
            (0, 0)
        };
        let tx = self.conn.unchecked_transaction()?;
        let (sessions, telemetry, pending, reviews): (i64, i64, i64, i64) = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM session_seen), (SELECT COUNT(*) FROM telemetry_savings),
                (SELECT COUNT(*) FROM ediff_reviews WHERE status='pending'),
                (SELECT COUNT(*) FROM ediff_reviews WHERE status!='pending' AND created_at<?1)",
            [cutoff],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let free: u64 = tx.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        let page_size: u64 = tx.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        tx.commit()?;
        Ok(MaintenanceStatus {
            db_bytes,
            wal_bytes,
            free_bytes: free * page_size,
            session_rows: sessions,
            telemetry_rows: telemetry,
            pending_reviews: pending,
            eligible_sessions: (sessions - SESSION_LIMIT).max(0),
            eligible_telemetry: (telemetry - limit).max(0),
            eligible_reviews: reviews,
        })
    }

    /// Explicit pruning runs to completion; routine indexing has a smaller page budget.
    pub fn prune_and_vacuum(
        &mut self,
        retention_days: i64,
        max_telemetry_rows: i64,
        full_vacuum: bool,
    ) -> Result<MaintenanceReport> {
        let cutoff = cutoff(retention_days, max_telemetry_rows)?;
        let (pruned_sessions, pruned_reviews, pruned_telemetry) = retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let ps = trim_sessions(&tx)?;
            let pr = tx.execute(
                "DELETE FROM ediff_reviews WHERE status!='pending' AND created_at<?1",
                [cutoff],
            )?;
            let pt = trim_telemetry(&tx, max_telemetry_rows)?;
            tx.commit()?;
            Ok((ps, pr, pt))
        })?;
        let vacuumed = if full_vacuum {
            retry_busy(|| self.conn.execute_batch("VACUUM;"))?;
            true
        } else if self
            .conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0))?
            == 2
        {
            self.reclaim_free_pages()?;
            true
        } else {
            false
        };
        self.conn.execute_batch("PRAGMA optimize;")?;
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        Ok(MaintenanceReport {
            pruned_sessions,
            pruned_reviews,
            pruned_telemetry,
            wal_checkpointed: busy == 0,
            vacuumed,
        })
    }
}
