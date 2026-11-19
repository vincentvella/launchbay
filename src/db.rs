use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// One queued unit of work. Times are unix seconds.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub id: i64,
    pub lane: String,
    pub cmd: Vec<String>,
    pub cwd: String,
    pub status: String, // queued | running | succeeded | failed | canceled
    pub scheduled_at: Option<i64>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub pid: Option<i32>,
    pub error: Option<String>,
    pub cancel_requested: bool,
    pub artifact: Option<String>,
}

const COLS: &str = "id, lane, cmd, cwd, status, scheduled_at, created_at, started_at, \
                    finished_at, exit_code, pid, error, cancel_requested, artifact";

fn row(r: &Row) -> rusqlite::Result<Job> {
    let cmd: String = r.get(2)?;
    Ok(Job {
        id: r.get(0)?,
        lane: r.get(1)?,
        cmd: serde_json::from_str(&cmd).unwrap_or_default(),
        cwd: r.get(3)?,
        status: r.get(4)?,
        scheduled_at: r.get(5)?,
        created_at: r.get(6)?,
        started_at: r.get(7)?,
        finished_at: r.get(8)?,
        exit_code: r.get(9)?,
        pid: r.get(10)?,
        error: r.get(11)?,
        cancel_requested: r.get(12)?,
        artifact: r.get(13)?,
    })
}

pub struct Db(Connection);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS jobs(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               lane TEXT NOT NULL,
               cmd TEXT NOT NULL,
               cwd TEXT NOT NULL,
               status TEXT NOT NULL DEFAULT 'queued',
               scheduled_at INTEGER,
               created_at INTEGER NOT NULL,
               started_at INTEGER,
               finished_at INTEGER,
               exit_code INTEGER,
               pid INTEGER,
               error TEXT,
               cancel_requested INTEGER NOT NULL DEFAULT 0,
               artifact TEXT);",
        )?;
        Ok(Db(c))
    }

    pub fn insert(
        &self,
        lane: &str,
        cmd: &[String],
        cwd: &str,
        at: Option<i64>,
        now: i64,
    ) -> Result<Job> {
        self.0.execute(
            "INSERT INTO jobs(lane, cmd, cwd, scheduled_at, created_at) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![lane, serde_json::to_string(cmd)?, cwd, at, now],
        )?;
        Ok(self
            .get(self.0.last_insert_rowid())?
            .expect("row just inserted"))
    }

    pub fn get(&self, id: i64) -> Result<Option<Job>> {
        let sql = format!("SELECT {COLS} FROM jobs WHERE id = ?1");
        Ok(self.0.query_row(&sql, [id], row).optional()?)
    }

    fn query(&self, tail: &str, p: impl rusqlite::Params) -> Result<Vec<Job>> {
        let mut s = self.0.prepare(&format!("SELECT {COLS} FROM jobs {tail}"))?;
        Ok(s.query_map(p, row)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn list(&self, limit: usize) -> Result<Vec<Job>> {
        self.query("ORDER BY id DESC LIMIT ?1", [limit as i64])
    }

    /// Queued jobs whose time has come, oldest first.
    pub fn due(&self, now: i64) -> Result<Vec<Job>> {
        self.query(
            "WHERE status = 'queued' AND COALESCE(scheduled_at, 0) <= ?1 \
             ORDER BY COALESCE(scheduled_at, created_at), id",
            [now],
        )
    }

    pub fn running(&self) -> Result<Vec<Job>> {
        self.query("WHERE status = 'running'", [])
    }

    pub fn mark_running(&self, id: i64, pid: i32, now: i64) -> Result<()> {
        self.0.execute(
            "UPDATE jobs SET status = 'running', pid = ?2, started_at = ?3 WHERE id = ?1",
            params![id, pid, now],
        )?;
        Ok(())
    }

    pub fn finish(
        &self,
        id: i64,
        status: &str,
        code: Option<i32>,
        error: Option<&str>,
        now: i64,
    ) -> Result<()> {
        self.0.execute(
            "UPDATE jobs SET status = ?2, exit_code = ?3, error = ?4, finished_at = ?5 WHERE id = ?1",
            params![id, status, code, error, now],
        )?;
        Ok(())
    }

    pub fn set_artifact(&self, id: i64, path: &str) -> Result<()> {
        self.0.execute(
            "UPDATE jobs SET artifact = ?2 WHERE id = ?1",
            params![id, path],
        )?;
        Ok(())
    }

    /// Cancels a job that hasn't started. False if it isn't queued.
    pub fn cancel_queued(&self, id: i64, now: i64) -> Result<bool> {
        let n = self.0.execute(
            "UPDATE jobs SET status = 'canceled', finished_at = ?2 WHERE id = ?1 AND status = 'queued'",
            params![id, now],
        )?;
        Ok(n == 1)
    }

    /// Flags a running job for cancel and returns its pid, or None if it isn't running.
    pub fn request_cancel(&self, id: i64) -> Result<Option<i32>> {
        let n = self.0.execute(
            "UPDATE jobs SET cancel_requested = 1 WHERE id = ?1 AND status = 'running'",
            [id],
        )?;
        Ok(if n == 1 {
            self.get(id)?.and_then(|j| j.pid)
        } else {
            None
        })
    }
}
