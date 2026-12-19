//! Keeps the Launchbay Runner app current: a newer release on GitHub is downloaded, checked (signed
//! by the same Developer ID team as the running app, notarized, the version it says), and put in
//! place between builds, then the daemon and the app restart on it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::daemon::S;

const RELEASES: &str = "https://api.github.com/repos/vincentvella/launchbay/releases/latest";
const APP_NAME: &str = "Launchbay Runner.app";
const EVERY: Duration = Duration::from_secs(6 * 3600);
/// A release zip is ~30 MB; this is a bound, not an expectation.
const MAX_BYTES: u64 = 300 * 1024 * 1024;

/// What the runner app shows about updates: the last check's outcome.
static STATE: Mutex<Option<Value>> = Mutex::new(None);

pub fn state() -> Value {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or(Value::Null)
}

fn set_state(v: Value) {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
}

/// The Launchbay Runner app this daemon runs from, if it does (not when installed with cargo).
pub fn bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == APP_NAME))
        .map(Path::to_path_buf)
}

/// Puts the Runner's `launchbay` on the PATH, as a link in Homebrew's bin (on the PATH, and
/// writable without admin). Run at every start, so a Runner that's been set up or updated has it.
pub fn link_cli() {
    let Some(exe) = bundle().and_then(|_| std::env::current_exe().ok()?.canonicalize().ok()) else {
        return; // not running from the Runner app
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
    match link_into(
        &exe,
        &dirs,
        &std::env::split_paths(&path).collect::<Vec<_>>(),
    ) {
        Ok(Some(link)) => println!("linked {} -> {}", link.display(), exe.display()),
        Ok(None) => {}
        Err(e) => println!("note: couldn't put launchbay on the PATH: {e:#}"),
    }
}

/// Links `exe` as `launchbay` in the first of `dirs` that exists, unless another launchbay
/// (say, a cargo install) is already on `path`. Only ever replaces a link into a Runner app.
fn link_into(exe: &Path, dirs: &[PathBuf], path: &[PathBuf]) -> Result<Option<PathBuf>> {
    let ours = |p: &Path| {
        fs::read_link(p).is_ok_and(|t| t.components().any(|c| c.as_os_str() == APP_NAME))
    };
    for d in path {
        let p = d.join("launchbay");
        if p.exists() && !ours(&p) && p.canonicalize().ok().as_deref() != Some(exe) {
            return Ok(None); // someone else's launchbay comes first: leave it be
        }
    }
    let Some(dir) = dirs.iter().find(|d| d.is_dir()) else {
        return Ok(None);
    };
    let link = dir.join("launchbay");
    if fs::read_link(&link).is_ok_and(|t| t == exe) {
        return Ok(None);
    }
    if link.symlink_metadata().is_ok() {
        if !ours(&link) {
            return Ok(None);
        }
        fs::remove_file(&link)?;
    }
    std::os::unix::fs::symlink(exe, &link)
        .with_context(|| format!("linking {}", link.display()))?;
    Ok(Some(link))
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

/// Whether version `a` is newer than `b` (both `x.y.z`).
pub fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parts(a) > parts(b)
}

/// The latest release: (version, the Runner zip's download URL for this Mac's kind of CPU).
fn latest() -> Result<(String, String)> {
    let mut res = crate::submit::agent()
        .get(RELEASES)
        .header("User-Agent", "launchbay")
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("can't reach GitHub")?;
    if res.status() != 200 {
        bail!("GitHub answered {} for the latest release", res.status());
    }
    let release: Value = res.body_mut().read_json()?;
    let version = release["tag_name"]
        .as_str()
        .context("no tag on the latest release")?
        .trim_start_matches('v')
        .to_string();
    let want = format!("Launchbay-Runner-{version}-{}.zip", arch());
    let url = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"] == want.as_str())
        .and_then(|a| a["browser_download_url"].as_str())
        .with_context(|| format!("the {version} release has no {want}"))?
        .to_string();
    Ok((version, url))
}

fn team(app: &Path) -> Option<String> {
    let out = Command::new("codesign").arg("-dv").arg(app).output().ok()?;
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .map(str::to_string)
        .filter(|t| t != "not set")
}

fn plist_value(app: &Path, key: &str) -> Option<String> {
    let out = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", &format!("Print :{key}")])
        .arg(app.join("Contents/Info.plist"))
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Refuses a downloaded app unless it's what a release of this app is: signed by the same team as
/// the running one, intact, notarized, and the version the release says.
fn verify(new: &Path, current: &Path, version: &str) -> Result<()> {
    let ours = team(current)
        .context("this app isn't signed with a Developer ID, so it can't update itself")?;
    let theirs = team(new).context("the download isn't signed")?;
    if theirs != ours {
        bail!("the download is signed by team {theirs}, not {ours}");
    }
    let intact = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(new)
        .status()?
        .success();
    if !intact {
        bail!("the download's signature doesn't verify");
    }
    let notarized = Command::new("spctl")
        .args(["--assess", "--type", "execute"])
        .arg(new)
        .status()?
        .success();
    if !notarized {
        bail!("Gatekeeper refuses the download (not notarized?)");
    }
    let says = plist_value(new, "CFBundleShortVersionString").unwrap_or_default();
    if says != version {
        bail!("the download says it's {says}, not {version}");
    }
    Ok(())
}

/// Downloads and checks release `version` for the app at `current`, then swaps it in; the old app
/// is kept in `home/old` until the next update.
fn install(home: &Path, current: &Path, version: &str, url: &str) -> Result<()> {
    let work = home.join("work").join(format!("update-{version}"));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let zip = work.join("runner.zip");
    let mut res = crate::submit::agent()
        .get(url)
        .header("User-Agent", "launchbay")
        .call()
        .context("downloading the update")?;
    if res.status() != 200 {
        bail!("GitHub answered {} for the download", res.status());
    }
    let bytes = res
        .body_mut()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_vec()
        .context("downloading the update")?;
    std::fs::write(&zip, bytes)?;
    let unzipped = work.join("app");
    let ok = Command::new("ditto")
        .args(["-x", "-k"])
        .arg(&zip)
        .arg(&unzipped)
        .status()?
        .success();
    if !ok {
        bail!("couldn't unzip the update");
    }
    let new = unzipped.join(APP_NAME);
    verify(&new, current, version)?;

    let old = home.join("old");
    let _ = std::fs::remove_dir_all(&old);
    std::fs::create_dir_all(&old)?;
    let kept = old.join(APP_NAME);
    // Moving keeps the running daemon and app working from the old files until they restart.
    std::fs::rename(current, &kept).context("moving the current app aside")?;
    let copied = Command::new("ditto").arg(&new).arg(current).status();
    if !copied.is_ok_and(|s| s.success()) {
        let _ = std::fs::remove_dir_all(current);
        std::fs::rename(&kept, current).context("putting the current app back")?;
        bail!("couldn't copy the update into place");
    }
    let _ = std::fs::remove_dir_all(&work);
    Ok(())
}

/// Restarts what runs from `app` on its new files: the window (only if it was open) and the
/// daemon (only if the installed service runs from it). The daemon goes last: it's this process.
fn restart(app: &Path) {
    let running = Command::new("pgrep")
        .args(["-f", &format!("{}/Contents/MacOS/", app.display())])
        .output()
        .is_ok_and(|o| o.status.success());
    if running {
        if let Some(id) = plist_value(app, "CFBundleIdentifier") {
            let _ = Command::new("osascript")
                .args(["-e", &format!("quit app id \"{id}\"")])
                .status();
            std::thread::sleep(Duration::from_secs(2));
        }
        let _ = Command::new("open").arg(app).status();
    }
    if crate::service::program().is_some_and(|p| p.starts_with(app)) {
        let _ = crate::service::restart();
    }
}

/// One check: installs a newer release when there is one and nothing is building. `as_version`
/// stands in for this build's version (for trying an update by hand). Returns the version
/// installed, if any.
pub fn check(home: &Path, busy: bool, as_version: Option<&str>) -> Result<Option<String>> {
    let current = bundle().context("this Launchbay isn't running from the Launchbay Runner app")?;
    let running = as_version.unwrap_or(env!("CARGO_PKG_VERSION"));
    let (version, url) = latest()?;
    if !newer(&version, running) {
        set_state(json!({ "current": running, "latest": version }));
        return Ok(None);
    }
    if busy {
        set_state(
            json!({ "current": running, "latest": version, "waiting": "for the build to finish" }),
        );
        return Ok(None);
    }
    set_state(json!({ "current": running, "latest": version, "installing": true }));
    install(home, &current, &version, &url)?;
    set_state(json!({ "current": version, "latest": version }));
    eprintln!("update: installed {version}; restarting on it");
    restart(&current);
    Ok(Some(version))
}

/// Checks every six hours (and soon after start) while the daemon runs from the Runner app.
/// One check, its outcome logged and kept for the runner app.
async fn check_once(d: &S, busy: bool) {
    let home = d.home().to_path_buf();
    match tokio::task::spawn_blocking(move || check(&home, busy, None)).await {
        Ok(Err(e)) => {
            eprintln!("update: {e:#}");
            set_state(json!({ "current": env!("CARGO_PKG_VERSION"), "error": format!("{e:#}") }));
        }
        Err(e) => eprintln!("update: {e}"),
        Ok(Ok(_)) => {}
    }
}

fn building(d: &S) -> bool {
    d.with_db(|db| db.running()).is_ok_and(|r| !r.is_empty())
}

/// A check asked for from another Mac: now, or as soon as the builds running here finish.
pub async fn requested(d: S) {
    if bundle().is_none() {
        eprintln!("update: asked to update, but this Launchbay isn't running from the Runner app");
        return;
    }
    eprintln!("update: asked to look for a newer Launchbay now");
    while building(&d) {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    check_once(&d, false).await;
}

pub async fn run(d: S) {
    if bundle().is_none() {
        return;
    }
    tokio::time::sleep(Duration::from_secs(120)).await;
    loop {
        let busy = building(&d);
        check_once(&d, busy).await;
        // A build was running: look again soon rather than in six hours.
        let wait = if busy {
            Duration::from_secs(600)
        } else {
            EVERY
        };
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runners_cli_is_linked_unless_another_launchbay_is_on_the_path() {
        let d = crate::submit::tests::tempdir::Dir::new();
        let app = d.0.join(APP_NAME).join("Contents/Resources/bin");
        fs::create_dir_all(&app).unwrap();
        let exe = app.join("launchbay");
        fs::write(&exe, "").unwrap();
        let brew = d.0.join("brew-bin");
        let missing = d.0.join("no-such-dir");
        fs::create_dir_all(&brew).unwrap();
        let dirs = [missing.clone(), brew.clone()];

        // Linked into the first bin that exists, then left alone.
        assert_eq!(
            link_into(&exe, &dirs, std::slice::from_ref(&brew)).unwrap(),
            Some(brew.join("launchbay"))
        );
        assert_eq!(fs::read_link(brew.join("launchbay")).unwrap(), exe);
        assert_eq!(
            link_into(&exe, &dirs, std::slice::from_ref(&brew)).unwrap(),
            None
        );

        // A moved Runner's stale link is replaced.
        let moved = d.0.join("moved").join(APP_NAME).join("launchbay");
        fs::create_dir_all(moved.parent().unwrap()).unwrap();
        fs::write(&moved, "").unwrap();
        assert!(
            link_into(&moved, &dirs, std::slice::from_ref(&brew))
                .unwrap()
                .is_some()
        );
        assert_eq!(fs::read_link(brew.join("launchbay")).unwrap(), moved);

        // Another launchbay earlier on the PATH (a cargo install) wins, and nothing is touched.
        let cargo = d.0.join("cargo-bin");
        fs::create_dir_all(&cargo).unwrap();
        fs::write(cargo.join("launchbay"), "").unwrap();
        fs::remove_file(brew.join("launchbay")).unwrap();
        assert_eq!(
            link_into(&exe, &dirs, &[cargo.clone(), brew.clone()]).unwrap(),
            None
        );
        assert!(brew.join("launchbay").symlink_metadata().is_err());

        // A real file in Homebrew's bin is never replaced.
        fs::write(brew.join("launchbay"), "mine").unwrap();
        assert_eq!(link_into(&exe, &dirs, &[]).unwrap(), None);
        assert_eq!(fs::read_to_string(brew.join("launchbay")).unwrap(), "mine");
    }

    #[test]
    fn compares_versions_by_number() {
        assert!(newer("0.3.3", "0.3.2"));
        assert!(newer("0.10.0", "0.9.9"));
        assert!(!newer("0.3.2", "0.3.2"));
        assert!(!newer("0.3.1", "0.3.2"));
    }
}
