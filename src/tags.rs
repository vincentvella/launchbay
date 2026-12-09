//! `launchbay tags`: queue a build when a release tag appears. A watch names an app and a tag
//! pattern; the daemon fetches tags every few minutes and builds each new match at that tag.
//! Watches live in `~/.launchbay/tag-watches.json` (the CLI writes it), and the tags already
//! handled in `tag-seen.json` (the daemon writes it).
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Watch {
    pub project: String,
    pub pattern: String,
    pub platform: String,
    pub profile: String,
    pub submit: bool,
    /// Run each tag as a release (an OTA update when the native layer is unchanged) rather than
    /// always building. Watches made before this existed build.
    #[serde(default)]
    pub release: bool,
    /// Tags that matched when the watch was made: those are old releases, not new ones.
    pub baseline: Vec<String>,
}

impl Watch {
    fn key(&self) -> String {
        format!("{}#{}", self.project, self.pattern)
    }
}

fn watches_path(home: &Path) -> PathBuf {
    home.join("tag-watches.json")
}

fn seen_path(home: &Path) -> PathBuf {
    home.join("tag-seen.json")
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn list(home: &Path) -> Vec<Watch> {
    read_json(&watches_path(home))
}

/// Adds (or replaces) the watch for its app and pattern, with today's matching tags as baseline.
pub fn watch(home: &Path, mut w: Watch) -> Result<Watch> {
    fetch(Path::new(&w.project));
    w.baseline = matching(Path::new(&w.project), &w.pattern)?;
    let mut all = list(home);
    all.retain(|x| x.key() != w.key());
    all.push(w.clone());
    write_json(&watches_path(home), &all)?;
    Ok(w)
}

pub fn unwatch(home: &Path, project: &str, pattern: &str) -> Result<()> {
    let mut all = list(home);
    let before = all.len();
    all.retain(|x| !(x.project == project && x.pattern == pattern));
    if all.len() == before {
        bail!("no watch for {pattern:?} in {project}");
    }
    write_json(&watches_path(home), &all)
}

/// Brings the app's tags up to date with its remote; quietly does nothing without one.
pub fn fetch(project: &Path) {
    let _ = Command::new("git")
        .args(["fetch", "--tags", "--quiet"])
        .current_dir(project)
        .output();
}

/// Tags matching `pattern` (git's glob), oldest first.
pub fn matching(project: &Path, pattern: &str) -> Result<Vec<String>> {
    let out = Command::new("git")
        .args(["tag", "--list", "--sort=creatordate", pattern])
        .current_dir(project)
        .output()?;
    if !out.status.success() {
        bail!(
            "git tag failed in {}: {}",
            project.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8(out.stdout)?
        .lines()
        .map(String::from)
        .collect())
}

/// One daemon pass: each watch's new tags, oldest first, marked seen as they're returned.
/// `queue` builds one; a tag it fails to queue is still marked, so it isn't retried forever.
pub fn poll(home: &Path, mut queue: impl FnMut(&Watch, &str) -> Result<()>) {
    let mut seen: BTreeMap<String, BTreeSet<String>> = read_json(&seen_path(home));
    let mut changed = false;
    for w in list(home) {
        fetch(Path::new(&w.project));
        let tags = match matching(Path::new(&w.project), &w.pattern) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("tags: {e:#}");
                continue;
            }
        };
        let done = seen.entry(w.key()).or_default();
        for tag in tags {
            if w.baseline.contains(&tag) || done.contains(&tag) {
                continue;
            }
            match queue(&w, &tag) {
                Ok(()) => eprintln!("tags: queued a build of {tag} in {}", w.project),
                Err(e) => eprintln!("tags: could not queue {tag} in {}: {e:#}", w.project),
            }
            done.insert(tag);
            changed = true;
        }
    }
    if changed && let Err(e) = write_json(&seen_path(home), &seen) {
        eprintln!("tags: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::tests::tempdir::Dir;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn only_tags_made_after_the_watch_are_built_and_each_only_once() {
        let (home, repo) = (Dir::new(), Dir::new());
        git(&repo.0, &["init", "-q"]);
        git(&repo.0, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&repo.0, &["tag", "v1.0.0"]);
        git(&repo.0, &["tag", "nightly-1"]);
        let project = repo.0.to_string_lossy().into_owned();
        let w = watch(
            &home.0,
            Watch {
                project: project.clone(),
                pattern: "v*".into(),
                platform: "all".into(),
                profile: "production".into(),
                submit: true,
                release: true,
                baseline: vec![],
            },
        )
        .unwrap();
        assert_eq!(w.baseline, ["v1.0.0"]);

        let mut built = Vec::new();
        poll(&home.0, |_, t| {
            built.push(t.to_string());
            Ok(())
        });
        assert!(built.is_empty(), "the baseline isn't new: {built:?}");

        git(&repo.0, &["commit", "-q", "--allow-empty", "-m", "two"]);
        git(&repo.0, &["tag", "v1.1.0"]);
        git(&repo.0, &["tag", "nightly-2"]);
        poll(&home.0, |w, t| {
            assert!(w.submit && w.release);
            built.push(t.to_string());
            bail!("even a failed queue marks it seen")
        });
        poll(&home.0, |_, t| {
            built.push(t.to_string());
            Ok(())
        });
        assert_eq!(built, ["v1.1.0"]);

        unwatch(&home.0, &project, "v*").unwrap();
        assert!(list(&home.0).is_empty());
        assert!(unwatch(&home.0, &project, "v*").is_err());
    }
}
