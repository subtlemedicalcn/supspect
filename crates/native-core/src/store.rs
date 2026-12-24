//! Crash-safe job queue in SQLite (WAL, synchronous=FULL).
//!
//! A series moves through these states:
//!
//! - `receiving`: instances arrive; it becomes `ready` after the quiet period.
//! - `ready`: waiting for the worker, possibly after a backoff.
//! - `processing`: the worker runs a product on it; a crash returns it to `ready`.
//! - `sending`: outputs wait in `outputs` for every destination.
//! - `done`, `skipped` (no product accepted it) or `failed`: final, until a new instance of the series arrives.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::product::{Instance, Series};

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Metadata of one received instance, recorded before the C-STORE response.
#[derive(Debug, Clone)]
pub struct ReceivedInstance {
    pub study_instance_uid: String,
    pub series_instance_uid: String,
    pub sop_instance_uid: String,
    pub sop_class_uid: String,
    pub modality: String,
    pub path: PathBuf,
}

/// A series claimed by the worker.
#[derive(Debug, Clone)]
pub struct Claimed {
    pub series: Series,
    /// Processing attempts before this one.
    pub attempts: u32,
}

/// One output instance waiting for one destination.
#[derive(Debug, Clone)]
pub struct PendingOutput {
    pub id: i64,
    pub series_instance_uid: String,
    pub destination: String,
    pub path: PathBuf,
    /// Send attempts before this one.
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesStatus {
    pub state: String,
    pub product: Option<String>,
    pub error: Option<String>,
}

pub struct Store {
    conn: Mutex<Connection>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS series (
    series_uid      TEXT PRIMARY KEY,
    study_uid       TEXT NOT NULL,
    modality        TEXT NOT NULL,
    state           TEXT NOT NULL,
    product         TEXT,
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    last_received   INTEGER NOT NULL,
    error           TEXT,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS series_state ON series(state);
CREATE TABLE IF NOT EXISTS instances (
    sop_uid     TEXT PRIMARY KEY,
    series_uid  TEXT NOT NULL REFERENCES series(series_uid),
    sop_class   TEXT NOT NULL,
    path        TEXT NOT NULL,
    received_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS instances_series ON instances(series_uid);
CREATE TABLE IF NOT EXISTS outputs (
    id              INTEGER PRIMARY KEY,
    series_uid      TEXT NOT NULL REFERENCES series(series_uid),
    destination     TEXT NOT NULL,
    path            TEXT NOT NULL,
    state           TEXT NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    error           TEXT
);
CREATE INDEX IF NOT EXISTS outputs_state ON outputs(state, next_attempt_at);
";

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening queue {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a stored instance; the caller answers the C-STORE only after this returns `Ok`.
    ///
    /// A new instance of a finished series reopens it, so a resent series is processed again.
    pub fn record_instance(&self, inst: &ReceivedInstance, at: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO series (series_uid, study_uid, modality, state, last_received, updated_at)
             VALUES (?1, ?2, ?3, 'receiving', ?4, ?4)
             ON CONFLICT(series_uid) DO UPDATE SET
                 last_received = ?4, updated_at = ?4,
                 state = CASE WHEN state IN ('done', 'skipped', 'failed') THEN 'receiving' ELSE state END,
                 attempts = CASE WHEN state IN ('done', 'skipped', 'failed') THEN 0 ELSE attempts END,
                 error = CASE WHEN state IN ('done', 'skipped', 'failed') THEN NULL ELSE error END",
            params![inst.series_instance_uid, inst.study_instance_uid, inst.modality, at],
        )?;
        tx.execute(
            "INSERT INTO instances (sop_uid, series_uid, sop_class, path, received_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(sop_uid) DO UPDATE SET path = ?4, received_at = ?5",
            params![
                inst.sop_instance_uid,
                inst.series_instance_uid,
                inst.sop_class_uid,
                inst.path.to_string_lossy(),
                at
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// After a restart, series that were being processed go back to `ready`.
    pub fn recover(&self, at: i64) -> Result<usize> {
        Ok(self
            .conn()
            .execute("UPDATE series SET state = 'ready', updated_at = ?1 WHERE state = 'processing'", params![at])?)
    }

    /// Mark series complete when nothing arrived for `quiet_seconds`.
    pub fn promote_ready(&self, quiet_seconds: u64, at: i64) -> Result<usize> {
        Ok(self.conn().execute(
            "UPDATE series SET state = 'ready', updated_at = ?1
             WHERE state = 'receiving' AND last_received <= ?1 - ?2",
            params![at, quiet_seconds as i64],
        )?)
    }

    /// Claim the oldest ready series whose backoff has passed.
    pub fn claim_ready(&self, at: i64) -> Result<Option<Claimed>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row = tx
            .query_row(
                "SELECT series_uid, study_uid, modality, attempts FROM series
                 WHERE state = 'ready' AND next_attempt_at <= ?1
                 ORDER BY last_received LIMIT 1",
                params![at],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, u32>(3)?)),
            )
            .optional()?;
        let Some((series_uid, study_uid, modality, attempts)) = row else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE series SET state = 'processing', updated_at = ?2 WHERE series_uid = ?1",
            params![series_uid, at],
        )?;
        let instances = {
            let mut stmt = tx.prepare(
                "SELECT sop_uid, sop_class, path FROM instances WHERE series_uid = ?1 ORDER BY received_at, sop_uid",
            )?;
            stmt.query_map(params![series_uid], |r| {
                Ok(Instance {
                    sop_instance_uid: r.get(0)?,
                    sop_class_uid: r.get(1)?,
                    path: PathBuf::from(r.get::<_, String>(2)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        tx.commit()?;
        Ok(Some(Claimed {
            series: Series { study_instance_uid: study_uid, series_instance_uid: series_uid, modality, instances },
            attempts,
        }))
    }

    /// Queue the outputs for every destination and move the series to `sending`, or to `done` without outputs.
    pub fn finish_processing(
        &self,
        series_uid: &str,
        product: &str,
        outputs: &[PathBuf],
        destinations: &[String],
        at: i64,
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM outputs WHERE series_uid = ?1", params![series_uid])?;
        for dest in destinations {
            for path in outputs {
                tx.execute(
                    "INSERT INTO outputs (series_uid, destination, path, state) VALUES (?1, ?2, ?3, 'pending')",
                    params![series_uid, dest, path.to_string_lossy()],
                )?;
            }
        }
        let state = if outputs.is_empty() || destinations.is_empty() { "done" } else { "sending" };
        tx.execute(
            "UPDATE series SET state = ?2, product = ?3, error = NULL, updated_at = ?4 WHERE series_uid = ?1",
            params![series_uid, state, product, at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// No product accepted the series: it is never enhanced.
    pub fn skip(&self, series_uid: &str, reason: &str, at: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE series SET state = 'skipped', error = ?2, updated_at = ?3 WHERE series_uid = ?1",
            params![series_uid, reason, at],
        )?;
        Ok(())
    }

    /// Processing failed: retry at `retry_at`, or fail the series when it is `None`.
    pub fn fail_processing(
        &self,
        series_uid: &str,
        product: &str,
        error: &str,
        retry_at: Option<i64>,
        at: i64,
    ) -> Result<()> {
        let (state, next) = match retry_at {
            Some(t) => ("ready", t),
            None => ("failed", 0),
        };
        self.conn().execute(
            "UPDATE series SET state = ?2, product = ?3, error = ?4, attempts = attempts + 1,
                 next_attempt_at = ?5, updated_at = ?6
             WHERE series_uid = ?1",
            params![series_uid, state, product, error, next, at],
        )?;
        Ok(())
    }

    /// Outputs whose backoff has passed, oldest first.
    pub fn due_outputs(&self, at: i64, limit: usize) -> Result<Vec<PendingOutput>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, series_uid, destination, path, attempts FROM outputs
             WHERE state = 'pending' AND next_attempt_at <= ?1 ORDER BY id LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![at, limit as i64], |r| {
                Ok(PendingOutput {
                    id: r.get(0)?,
                    series_instance_uid: r.get(1)?,
                    destination: r.get(2)?,
                    path: PathBuf::from(r.get::<_, String>(3)?),
                    attempts: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn mark_sent(&self, output_id: i64, at: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let series_uid: String =
            tx.query_row("SELECT series_uid FROM outputs WHERE id = ?1", params![output_id], |r| r.get(0))?;
        tx.execute("UPDATE outputs SET state = 'sent', error = NULL WHERE id = ?1", params![output_id])?;
        settle(&tx, &series_uid, at)?;
        tx.commit()?;
        Ok(())
    }

    /// Sending failed: retry at `retry_at`, or fail the output, and with it the series, when it is `None`.
    pub fn mark_send_failed(&self, output_id: i64, error: &str, retry_at: Option<i64>, at: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let series_uid: String =
            tx.query_row("SELECT series_uid FROM outputs WHERE id = ?1", params![output_id], |r| r.get(0))?;
        let (state, next) = match retry_at {
            Some(t) => ("pending", t),
            None => ("failed", 0),
        };
        tx.execute(
            "UPDATE outputs SET state = ?2, error = ?3, attempts = attempts + 1, next_attempt_at = ?4 WHERE id = ?1",
            params![output_id, state, error, next],
        )?;
        settle(&tx, &series_uid, at)?;
        tx.commit()?;
        Ok(())
    }

    pub fn series_status(&self, series_uid: &str) -> Result<Option<SeriesStatus>> {
        Ok(self
            .conn()
            .query_row("SELECT state, product, error FROM series WHERE series_uid = ?1", params![series_uid], |r| {
                Ok(SeriesStatus { state: r.get(0)?, product: r.get(1)?, error: r.get(2)? })
            })
            .optional()?)
    }

    /// Series counts per state, for logs and status.
    pub fn counts(&self) -> Result<Vec<(String, i64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT state, COUNT(*) FROM series GROUP BY state ORDER BY state")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

/// When no output of a sending series is pending, it becomes `done`, or `failed` if any output failed.
fn settle(tx: &rusqlite::Transaction<'_>, series_uid: &str, at: i64) -> Result<()> {
    let (pending, failed): (i64, i64) = tx.query_row(
        "SELECT COALESCE(SUM(state = 'pending'), 0), COALESCE(SUM(state = 'failed'), 0)
         FROM outputs WHERE series_uid = ?1",
        params![series_uid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if pending == 0 {
        let (state, error) = if failed > 0 { ("failed", Some("sending failed")) } else { ("done", None) };
        tx.execute(
            "UPDATE series SET state = ?2, error = COALESCE(?3, error), updated_at = ?4
             WHERE series_uid = ?1 AND state = 'sending'",
            params![series_uid, state, error, at],
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../test/unit/native-core/store.rs"]
mod tests;
