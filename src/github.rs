//! This Mac's GitHub sign-in, through the GitHub CLI: who it's signed in as (so a runner clones
//! that account's apps by itself), signing in from the runner app, and cloning private repos with
//! that sign-in.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

/// The account this Mac is signed in to GitHub as, and the owners whose repos it may build: the
/// account and its organizations, lowercase.
#[derive(Clone, Debug, Serialize)]
pub struct Who {
    pub login: String,
    pub owners: Vec<String>,
}

/// Asking GitHub on every readiness poll would be slow; a sign-in clears this.
static WHO: Mutex<Option<(Instant, Option<Who>)>> = Mutex::new(None);
const WHO_FOR: Duration = Duration::from_secs(600);

pub fn gh() -> Option<PathBuf> {
    crate::runner::which("gh")
}

/// Who this Mac is signed in to GitHub as; None without the GitHub CLI or a sign-in.
pub fn who() -> Option<Who> {
    let mut cached = WHO.lock().unwrap_or_else(|e| e.into_inner());
    // Not signed in is checked again sooner: a sign-in from Terminal should show within a minute.
    if let Some((at, who)) = cached.as_ref()
        && at.elapsed()
            < if who.is_some() {
                WHO_FOR
            } else {
                Duration::from_secs(60)
            }
    {
        return who.clone();
    }
    let who = ask();
    *cached = Some((Instant::now(), who.clone()));
    who
}

fn forget() {
    *WHO.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn api(gh: &PathBuf, path: &str, jq: &str) -> Option<String> {
    let out = Command::new(gh)
        .args(["api", path, "--jq", jq])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn ask() -> Option<Who> {
    let gh = gh()?;
    let login = api(&gh, "user", ".login").filter(|l| !l.is_empty())?;
    let mut owners = vec![login.to_lowercase()];
    // Organizations need the read:org scope, which `gh auth login` asks for; without it, only the
    // account's own repos.
    if let Some(orgs) = api(&gh, "user/orgs", ".[].login") {
        owners.extend(
            orgs.lines()
                .map(|o| o.trim().to_lowercase())
                .filter(|o| !o.is_empty()),
        );
    }
    Some(Who { login, owners })
}

/// Whether `key` (`github.com/owner/repo`, lowercase) is a repo of the signed-in account or one of
/// its organizations: what a runner may clone without being asked.
pub fn owns(who: &Who, key: &str) -> bool {
    let repo = key.split('#').next().unwrap_or(key);
    match repo.split('/').collect::<Vec<_>>()[..] {
        ["github.com", owner, _] => who.owners.iter().any(|o| o == owner),
        _ => false,
    }
}

/// A sign-in started from the runner app: GitHub's one-time code and where to enter it.
#[derive(Clone, Debug, Serialize)]
pub struct Login {
    pub code: String,
    pub url: String,
}

/// Where the last sign-in got to, for the runner app: waiting on the code, or how it failed.
static LOGIN: Mutex<Option<Result<Login, String>>> = Mutex::new(None);

pub fn login_state() -> Option<Result<Login, String>> {
    LOGIN.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Starts `gh auth login` in the browser flow and returns the code it shows; the sign-in finishes
/// when the person enters the code at github.com/login/device. The token stays in the GitHub
/// CLI's store (the login keychain); Launchbay never sees it.
pub fn start_login() -> Result<Login> {
    let gh = gh().context("the GitHub CLI isn't installed: press Install build tools first")?;
    let mut child = Command::new(gh)
        .args([
            "auth",
            "login",
            "--web",
            "--hostname",
            "github.com",
            "--git-protocol",
            "https",
            "--skip-ssh-key",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting gh auth login")?;
    let stderr = child.stderr.take().context("no output from gh")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut said = String::new();
        let mut sent = false;
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            said.push_str(&line);
            said.push('\n');
            if !sent && let Some(code) = one_time_code(&line) {
                let _ = tx.send(code);
                sent = true;
            }
        }
        let ok = child.wait().is_ok_and(|s| s.success());
        forget();
        let mut state = LOGIN.lock().unwrap_or_else(|e| e.into_inner());
        *state = if ok {
            None
        } else {
            Some(Err(said
                .trim()
                .lines()
                .last()
                .unwrap_or("gh auth login failed")
                .to_string()))
        };
    });
    let code = rx
        .recv_timeout(Duration::from_secs(30))
        .context("gh didn't show a sign-in code")?;
    let login = Login {
        code,
        url: "https://github.com/login/device".into(),
    };
    *LOGIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(login.clone()));
    Ok(login)
}

/// The code in gh's "First copy your one-time code: ABCD-1234" line.
fn one_time_code(line: &str) -> Option<String> {
    let code = line.split("one-time code:").nth(1)?.trim();
    let valid = code.len() == 9
        && code.as_bytes()[4] == b'-'
        && code
            .chars()
            .filter(|c| *c != '-')
            .all(|c| c.is_ascii_alphanumeric());
    valid.then(|| code.to_string())
}

/// `git clone` arguments that fetch with this Mac's GitHub sign-in, for private repos. They're
/// kept in the new checkout's own config, so later fetches use it too, without touching the
/// Mac's global git config. Empty without the GitHub CLI.
pub fn clone_auth() -> Vec<String> {
    let Some(gh) = gh() else { return Vec::new() };
    let gh = gh.to_string_lossy().replace('\'', "'\\''");
    vec![
        "-c".into(),
        // Clears any helper from the global config first, so only gh answers for github.com.
        "credential.https://github.com.helper=".into(),
        "-c".into(),
        format!("credential.https://github.com.helper=!'{gh}' auth git-credential"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_one_time_code() {
        assert_eq!(
            one_time_code("! First copy your one-time code: AB12-CD34").as_deref(),
            Some("AB12-CD34")
        );
        assert_eq!(one_time_code("Open this URL to continue"), None);
        assert_eq!(one_time_code("one-time code: not a code"), None);
    }

    #[test]
    fn owns_the_accounts_and_its_organizations_repos_only() {
        let who = Who {
            login: "VincentVella".into(),
            owners: vec!["vincentvella".into(), "vellapps".into()],
        };
        assert!(owns(&who, "github.com/vincentvella/helm"));
        assert!(owns(&who, "github.com/vellapps/app#apps/mobile"));
        assert!(!owns(&who, "github.com/someone/else"));
        assert!(!owns(&who, "gitlab.com/vincentvella/helm"));
        assert!(!owns(&who, "github.com/vincentvella"));
    }
}
