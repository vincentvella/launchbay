use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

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
    /// Native compiles ccache served from the cache, and those it had to run, in an Android build.
    #[serde(default)]
    pub ccache_hits: Option<i64>,
    #[serde(default)]
    pub ccache_misses: Option<i64>,
    /// The native fingerprint (@expo/fingerprint) of an Expo build's platform: it changes when
    /// anything that needs a new binary does.
    #[serde(default)]
    pub fingerprint: Option<String>,
    /// The runtime version expo-updates resolved for the build: the OTA updates it will accept.
    #[serde(default)]
    pub runtime_version: Option<String>,
}

const COLS: &str = "id, lane, cmd, cwd, status, scheduled_at, created_at, started_at, \
                    finished_at, exit_code, pid, error, cancel_requested, artifact, ccache_hits, ccache_misses, \
                    fingerprint, runtime_version";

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
        ccache_hits: r.get(14)?,
        ccache_misses: r.get(15)?,
        fingerprint: r.get(16)?,
        runtime_version: r.get(17)?,
    })
}

/// One snapshot of a store listing for one locale. `fields` maps a text field to its value and
/// `images` an image type to the sha256 of a file in the blob store.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Listing {
    pub id: i64,
    pub project: String,
    pub platform: String,
    pub locale: String,
    pub source: String, // pulled | edited | pushed
    pub fields: BTreeMap<String, String>,
    pub images: BTreeMap<String, String>,
    pub job_id: Option<i64>,
    pub created_at: i64,
}

const LISTING_COLS: &str =
    "id, project, platform, locale, source, fields, images, job_id, created_at";

fn listing_row(r: &Row) -> rusqlite::Result<Listing> {
    let (fields, images): (String, String) = (r.get(5)?, r.get(6)?);
    Ok(Listing {
        id: r.get(0)?,
        project: r.get(1)?,
        platform: r.get(2)?,
        locale: r.get(3)?,
        source: r.get(4)?,
        fields: serde_json::from_str(&fields).unwrap_or_default(),
        images: serde_json::from_str(&images).unwrap_or_default(),
        job_id: r.get(7)?,
        created_at: r.get(8)?,
    })
}

pub struct Db(Connection);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;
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
               artifact TEXT);
             CREATE TABLE IF NOT EXISTS listings(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               project TEXT NOT NULL,
               platform TEXT NOT NULL,
               locale TEXT NOT NULL,
               source TEXT NOT NULL,
               fields TEXT NOT NULL,
               images TEXT NOT NULL,
               job_id INTEGER,
               created_at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS listings_app ON listings(project, platform, locale, id);
             CREATE TABLE IF NOT EXISTS hidden_projects(path TEXT PRIMARY KEY);
             -- A local job running a shared queue's job: which one, and how much of its log
             -- the queue has.
             CREATE TABLE IF NOT EXISTS remote_jobs(
               local_id INTEGER PRIMARY KEY,
               remote_id INTEGER NOT NULL,
               log_sent INTEGER NOT NULL DEFAULT 0,
               reported INTEGER NOT NULL DEFAULT 0);",
        )?;
        // Columns added after the first release.
        let has_ccache: bool = c.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('jobs') WHERE name = 'ccache_hits'",
            [],
            |r| r.get(0),
        )?;
        if !has_ccache {
            c.execute_batch(
                "ALTER TABLE jobs ADD COLUMN ccache_hits INTEGER;
                 ALTER TABLE jobs ADD COLUMN ccache_misses INTEGER;",
            )?;
        }
        let has_fingerprint: bool = c.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('jobs') WHERE name = 'fingerprint'",
            [],
            |r| r.get(0),
        )?;
        if !has_fingerprint {
            c.execute_batch(
                "ALTER TABLE jobs ADD COLUMN fingerprint TEXT;
                 ALTER TABLE jobs ADD COLUMN runtime_version TEXT;",
            )?;
        }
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

    /// Every job, oldest first.
    pub fn all(&self) -> Result<Vec<Job>> {
        self.query("ORDER BY id", [])
    }

    pub fn clear_artifact(&self, id: i64) -> Result<()> {
        self.0
            .execute("UPDATE jobs SET artifact = NULL WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn set_artifact(&self, id: i64, path: &str) -> Result<()> {
        self.0.execute(
            "UPDATE jobs SET artifact = ?2 WHERE id = ?1",
            params![id, path],
        )?;
        Ok(())
    }

    /// Jobs in `project` whose native fingerprint is `fingerprint`, newest first.
    pub fn builds_with_fingerprint(&self, project: &str, fingerprint: &str) -> Result<Vec<Job>> {
        let mut st = self.0.prepare(&format!(
            "SELECT {COLS} FROM jobs WHERE cwd = ?1 AND fingerprint = ?2 ORDER BY id DESC"
        ))?;
        let rows = st.query_map(params![project, fingerprint], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_fingerprint(
        &self,
        id: i64,
        fingerprint: &str,
        runtime_version: Option<&str>,
    ) -> Result<()> {
        self.0.execute(
            "UPDATE jobs SET fingerprint = ?2, runtime_version = ?3 WHERE id = ?1",
            params![id, fingerprint, runtime_version],
        )?;
        Ok(())
    }

    pub fn set_ccache(&self, id: i64, hits: i64, misses: i64) -> Result<()> {
        self.0.execute(
            "UPDATE jobs SET ccache_hits = ?2, ccache_misses = ?3 WHERE id = ?1",
            params![id, hits, misses],
        )?;
        Ok(())
    }

    /// Jobs on `lane` that are running or waiting to.
    pub fn active_on(&self, lane: &str) -> Result<usize> {
        Ok(self.0.query_row(
            "SELECT COUNT(*) FROM jobs WHERE lane = ?1 AND status IN ('queued', 'running')",
            [lane],
            |r| r.get::<_, i64>(0),
        )? as usize)
    }

    pub fn add_remote(&self, local_id: i64, remote_id: i64) -> Result<()> {
        self.0.execute(
            "INSERT INTO remote_jobs(local_id, remote_id) VALUES(?1, ?2)",
            params![local_id, remote_id],
        )?;
        Ok(())
    }

    /// (local id, queue id, log bytes sent) of every shared job whose end the queue hasn't heard.
    pub fn unreported_remote(&self) -> Result<Vec<(i64, i64, u64)>> {
        let mut s = self
            .0
            .prepare("SELECT local_id, remote_id, log_sent FROM remote_jobs WHERE reported = 0")?;
        let rows = s
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn set_log_sent(&self, local_id: i64, bytes: u64) -> Result<()> {
        self.0.execute(
            "UPDATE remote_jobs SET log_sent = ?2 WHERE local_id = ?1",
            params![local_id, bytes as i64],
        )?;
        Ok(())
    }

    pub fn mark_reported(&self, local_id: i64) -> Result<()> {
        self.0.execute(
            "UPDATE remote_jobs SET reported = 1 WHERE local_id = ?1",
            [local_id],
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

    #[allow(clippy::too_many_arguments)]
    pub fn insert_listing(
        &self,
        project: &str,
        platform: &str,
        locale: &str,
        source: &str,
        fields: &BTreeMap<String, String>,
        images: &BTreeMap<String, String>,
        job: Option<i64>,
        now: i64,
    ) -> Result<Listing> {
        self.0.execute(
            "INSERT INTO listings(project, platform, locale, source, fields, images, job_id, created_at) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                project,
                platform,
                locale,
                source,
                serde_json::to_string(fields)?,
                serde_json::to_string(images)?,
                job,
                now
            ],
        )?;
        Ok(self
            .listing(self.0.last_insert_rowid())?
            .expect("row just inserted"))
    }

    pub fn listing(&self, id: i64) -> Result<Option<Listing>> {
        let sql = format!("SELECT {LISTING_COLS} FROM listings WHERE id = ?1");
        Ok(self.0.query_row(&sql, [id], listing_row).optional()?)
    }

    /// An app's snapshots on one platform, newest first.
    pub fn listings(&self, project: &str, platform: &str, limit: usize) -> Result<Vec<Listing>> {
        let mut s = self.0.prepare(&format!(
            "SELECT {LISTING_COLS} FROM listings WHERE project = ?1 AND platform = ?2 \
             ORDER BY id DESC LIMIT ?3"
        ))?;
        Ok(
            s.query_map(params![project, platform, limit as i64], listing_row)?
                .collect::<rusqlite::Result<_>>()?,
        )
    }

    /// Every folder with listing snapshots.
    pub fn listing_projects(&self) -> Result<Vec<String>> {
        let mut s = self.0.prepare("SELECT DISTINCT project FROM listings")?;
        Ok(s.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The newest snapshot of what the store has for a locale: the last pull or push.
    /// Every project with jobs or listing snapshots, most recently used first, minus hidden ones.
    pub fn projects(&self) -> Result<Vec<String>> {
        let mut stmt = self.0.prepare(
            "SELECT path FROM (
               SELECT cwd AS path, MAX(id) AS recent FROM jobs GROUP BY cwd
               UNION ALL
               SELECT project, 0 FROM listings GROUP BY project)
             WHERE path NOT IN (SELECT path FROM hidden_projects)
             GROUP BY path ORDER BY MAX(recent) DESC",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Hides a project from `projects` (`false` shows it again). Its jobs and snapshots stay.
    pub fn set_hidden(&self, path: &str, hidden: bool) -> Result<()> {
        let sql = if hidden {
            "INSERT OR IGNORE INTO hidden_projects(path) VALUES(?1)"
        } else {
            "DELETE FROM hidden_projects WHERE path = ?1"
        };
        self.0.execute(sql, [path])?;
        Ok(())
    }

    /// Every image hash any listing snapshot uses.
    pub fn listing_images(&self) -> Result<std::collections::HashSet<String>> {
        let mut stmt = self.0.prepare("SELECT images FROM listings")?;
        let mut out = std::collections::HashSet::new();
        for images in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let images: BTreeMap<String, String> =
                serde_json::from_str(&images?).unwrap_or_default();
            out.extend(images.into_values());
        }
        Ok(out)
    }

    pub fn live_listing(
        &self,
        project: &str,
        platform: &str,
        locale: &str,
    ) -> Result<Option<Listing>> {
        let sql = format!(
            "SELECT {LISTING_COLS} FROM listings WHERE project = ?1 AND platform = ?2 AND locale = ?3 \
             AND source IN ('pulled', 'pushed') ORDER BY id DESC LIMIT 1"
        );
        Ok(self
            .0
            .query_row(&sql, params![project, platform, locale], listing_row)
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_keeps_its_fingerprint_and_an_old_database_gains_the_columns() {
        let dir = crate::submit::tests::tempdir::Dir::new();
        let path = dir.0.join("launchbay.db");
        // A database from before the fingerprint columns, with a job in it.
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE jobs(id INTEGER PRIMARY KEY, lane TEXT NOT NULL, cmd TEXT NOT NULL,
               cwd TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'queued', scheduled_at INTEGER,
               created_at INTEGER NOT NULL, started_at INTEGER, finished_at INTEGER,
               exit_code INTEGER, pid INTEGER, error TEXT, cancel_requested INTEGER NOT NULL DEFAULT 0,
               artifact TEXT, ccache_hits INTEGER, ccache_misses INTEGER);
             INSERT INTO jobs(lane, cmd, cwd, created_at) VALUES('ios', '[]', '/w', 1);",
        )
        .unwrap();
        drop(old);
        let db = Db::open(&path).unwrap();
        assert_eq!(db.get(1).unwrap().unwrap().fingerprint, None);
        db.set_fingerprint(1, "d81af82d", Some("d81af82d")).unwrap();
        let j = db.get(1).unwrap().unwrap();
        assert_eq!(
            (j.fingerprint.as_deref(), j.runtime_version.as_deref()),
            (Some("d81af82d"), Some("d81af82d"))
        );
        // Opening again doesn't try to add them twice.
        Db::open(&path).unwrap();
    }

    #[test]
    fn projects_newest_first_with_listing_only_ones_last_and_hidden_ones_out() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.insert("ios", &[], "/w/old", None, 1).unwrap();
        db.insert("ios", &[], "/w/new", None, 2).unwrap();
        db.insert_listing(
            "/w/listed",
            "ios",
            "en-US",
            "pulled",
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
            3,
        )
        .unwrap();
        assert_eq!(db.projects().unwrap(), ["/w/new", "/w/old", "/w/listed"]);
        db.set_hidden("/w/new", true).unwrap();
        assert_eq!(db.projects().unwrap(), ["/w/old", "/w/listed"]);
        db.set_hidden("/w/new", false).unwrap();
        assert_eq!(db.projects().unwrap()[0], "/w/new");
    }
}
