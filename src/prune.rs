//! Removes old jobs' artifacts and logs so `~/.launchbay` doesn't grow forever. Job rows stay
//! (history and stats still count them); only the files go, and the row's artifact is cleared.

use crate::db::{Db, Job};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Policy {
    /// Files of jobs that finished more than this many days ago go...
    pub days: u64,
    /// ...except the newest this-many successful builds per project and platform.
    pub keep: usize,
}

#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub jobs: usize,
    /// Listing images no snapshot uses any more.
    pub blobs: usize,
    pub bytes: u64,
}

/// Images written this recently stay even if unused: an import waits in an unsaved draft.
const BLOB_GRACE_SECS: u64 = 86_400;

/// Deletes the listing images in `<home>/blobs` that no snapshot names (`used`), unless written
/// within the grace period. Call under the db lock, so a save can't start using one meanwhile.
pub fn remove_unused_blobs(home: &Path, used: &HashSet<String>, s: &mut Summary) {
    let Ok(entries) = fs::read_dir(home.join("blobs")) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(meta) = e.metadata() else { continue };
        let recent = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_none_or(|age| age.as_secs() < BLOB_GRACE_SECS);
        if used.contains(&name) || recent || !meta.is_file() {
            continue;
        }
        if fs::remove_file(e.path()).is_ok() {
            s.blobs += 1;
            s.bytes += meta.len();
        }
    }
}

fn active(j: &Job) -> bool {
    matches!(j.status.as_str(), "queued" | "running")
}

/// The ids of the jobs whose files should go. `jobs` is every job, in any order.
pub fn select(jobs: &[Job], now: i64, p: Policy) -> Vec<i64> {
    let cutoff = now - (p.days as i64) * 86_400;
    // A queued submit of an old build names its artifact on its command line.
    let referenced: HashSet<&str> = jobs
        .iter()
        .filter(|j| active(j))
        .flat_map(|j| j.cmd.iter().map(String::as_str))
        .collect();
    let mut newest_first: Vec<&Job> = jobs.iter().collect();
    newest_first.sort_by_key(|j| std::cmp::Reverse(j.id));
    let mut kept: HashMap<(&str, &str), usize> = HashMap::new();
    let mut out = Vec::new();
    for j in newest_first {
        if active(j) {
            continue;
        }
        if j.status == "succeeded" && j.artifact.is_some() {
            let n = kept.entry((&j.cwd, &j.lane)).or_default();
            if *n < p.keep {
                *n += 1;
                continue;
            }
        }
        if j.finished_at.unwrap_or(j.created_at) > cutoff {
            continue;
        }
        if j.artifact
            .as_deref()
            .is_some_and(|a| referenced.contains(a))
        {
            continue;
        }
        out.push(j.id);
    }
    out
}

fn size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path)
        .map(|rd| rd.flatten().map(|e| size(&e.path())).sum())
        .unwrap_or(0)
}

/// Clears the selected jobs' artifacts in the db (under the caller's lock, so a submit can't pick
/// one up halfway), returning what to delete. Call `remove` afterwards, outside the lock.
pub fn claim(db: &Db, now: i64, p: Policy) -> Result<Vec<i64>> {
    let ids = select(&db.all()?, now, p);
    for &id in &ids {
        db.clear_artifact(id)?;
    }
    Ok(ids)
}

/// Deletes the claimed jobs' files. A job counts only if something was actually there.
pub fn remove(home: &Path, ids: &[i64]) -> Summary {
    let mut s = Summary::default();
    for id in ids {
        let dir = home.join("artifacts").join(id.to_string());
        let log = home.join("logs").join(format!("{id}.log"));
        let bytes = size(&dir) + size(&log);
        let removed = fs::remove_dir_all(&dir).is_ok() | fs::remove_file(&log).is_ok();
        if removed {
            s.jobs += 1;
            s.bytes += bytes;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    const NOW: i64 = 100 * DAY;

    fn job(id: i64, cwd: &str, lane: &str, status: &str, days_ago: i64) -> Job {
        Job {
            id,
            lane: lane.into(),
            cmd: vec!["launchbay".into(), "run-build".into()],
            cwd: cwd.into(),
            status: status.into(),
            scheduled_at: None,
            created_at: NOW - days_ago * DAY,
            started_at: Some(NOW - days_ago * DAY),
            finished_at: Some(NOW - days_ago * DAY),
            exit_code: None,
            pid: None,
            error: None,
            cancel_requested: false,
            artifact: (status == "succeeded").then(|| format!("/h/artifacts/{id}/app.aab")),
            ccache_hits: None,
            ccache_misses: None,
            fingerprint: None,
            runtime_version: None,
        }
    }

    #[test]
    fn keeps_recent_jobs_newest_builds_and_anything_a_queued_submit_needs() {
        let mut submit = job(9, "/w/helm", "android-submit", "queued", 0);
        submit.cmd = vec![
            "launchbay".into(),
            "run-submit".into(),
            "--path".into(),
            "/h/artifacts/2/app.aab".into(),
        ];
        let jobs = vec![
            job(1, "/w/helm", "android", "succeeded", 90), // 4th newest helm android build: goes
            job(2, "/w/helm", "android", "succeeded", 80), // would go, but the queued submit needs it
            job(3, "/w/helm", "android", "failed", 70),    // old failure: goes
            job(4, "/w/helm", "android", "succeeded", 60), // newest 2 builds: kept however old
            job(5, "/w/helm", "android", "succeeded", 50),
            job(6, "/w/helm", "ios", "succeeded", 40), // its own platform's newest: kept
            job(7, "/w/cue", "android", "failed", 5),  // recent: kept
            {
                let mut j = job(8, "/w/cue", "android", "running", 40);
                j.finished_at = None;
                j
            },
            submit,
        ];
        let mut ids = select(&jobs, NOW, Policy { days: 30, keep: 2 });
        ids.sort();
        assert_eq!(ids, vec![1, 3]);
    }

    #[test]
    fn unused_old_blobs_go_and_used_or_recent_ones_stay() {
        let home = std::env::temp_dir().join(format!("lb-blobs-{}", std::process::id()));
        let blobs = home.join("blobs");
        fs::create_dir_all(&blobs).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86_400);
        for (name, aged) in [("used", true), ("unused", true), ("fresh", false)] {
            let f = fs::File::create(blobs.join(name)).unwrap();
            f.set_len(7).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
        }
        let mut s = Summary::default();
        remove_unused_blobs(&home, &HashSet::from(["used".to_string()]), &mut s);
        assert_eq!((s.blobs, s.bytes), (1, 7));
        assert!(
            !blobs.join("unused").exists()
                && blobs.join("used").exists()
                && blobs.join("fresh").exists()
        );
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn remove_deletes_files_and_counts_only_jobs_that_had_any() {
        let home = std::env::temp_dir().join(format!("lb-prune-{}", std::process::id()));
        fs::create_dir_all(home.join("artifacts/1")).unwrap();
        fs::create_dir_all(home.join("logs")).unwrap();
        fs::write(home.join("artifacts/1/app.aab"), [0u8; 100]).unwrap();
        fs::write(home.join("logs/1.log"), [0u8; 10]).unwrap();
        fs::write(home.join("logs/3.log"), [0u8; 5]).unwrap();
        let s = remove(&home, &[1, 2, 3]);
        assert_eq!((s.jobs, s.bytes), (2, 115));
        assert!(!home.join("artifacts/1").exists() && !home.join("logs/3.log").exists());
        fs::remove_dir_all(&home).unwrap();
    }
}
