//! Runner mode: this Mac takes builds from a shared queue (`queue/`, a Cloudflare Worker every
//! Mac dials out to) and runs them as ordinary local jobs, streaming the log back and reporting
//! how they ended. Nothing connects in to the Mac.
//!
//! The queue knows apps by their git remote and subfolder (`github.com/vincentvella/caliburr`),
//! never by a path, so each Mac maps an app to its own checkout (`launchbay runner app add`).
//! A shared build names a commit; the runner fetches it into that checkout's repo and builds it
//! with `--git-ref`, which never touches the working tree.
use crate::daemon::{S, cancel_job, queue_remote};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

/// How often an idle runner asks for work. A claim is one request, so three Macs asking every
/// 15 s stay far inside the queue's free daily allowance.
fn poll() -> Duration {
    fast(Duration::from_secs(15))
}
/// Renewals, well inside the queue's 60 s lease.
fn renew_every() -> Duration {
    fast(Duration::from_secs(15))
}
/// How often new log output goes to the queue.
fn log_every() -> Duration {
    fast(Duration::from_secs(2))
}

/// A twentieth of the time under scripts/e2e-runner.sh, so it doesn't wait minutes.
fn fast(d: Duration) -> Duration {
    if std::env::var_os("LAUNCHBAY_TEST_SHARED_BUILD").is_some() {
        d / 20
    } else {
        d
    }
}
/// What this Mac can do is re-sent this often, and when it starts. Also how soon it hears that
/// another Mac asked it to update.
fn caps_every() -> Duration {
    fast(Duration::from_secs(300))
}

// ---- this Mac's link to a queue ----

/// `~/.launchbay/queue.json` (mode 0600: it holds the device token, like `~/.launchbay/token`).
#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    pub url: String,
    pub name: String,
    /// "runner" takes jobs; "client" only queues and watches.
    pub kind: String,
    pub token: String,
}

fn config_path(home: &Path) -> PathBuf {
    home.join("queue.json")
}

pub fn config(home: &Path) -> Option<Config> {
    serde_json::from_slice(&fs::read(config_path(home)).ok()?).ok()
}

fn save_config(home: &Path, c: &Config) -> Result<()> {
    fs::create_dir_all(home)?;
    let path = config_path(home);
    let tmp = path.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    std::io::Write::write_all(&mut f, &serde_json::to_vec_pretty(c)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}

/// A queue client: JSON in and out, the queue's own error message on failure.
pub struct Queue {
    url: String,
    token: Option<String>,
    agent: ureq::Agent,
}

/// A queue answer that isn't a success: its status, and the queue's message.
#[derive(Debug)]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the queue said {}: {}", self.status, self.message)
    }
}

impl std::error::Error for Refused {}

impl Queue {
    pub fn new(url: &str, token: Option<String>) -> Self {
        Self {
            url: url.trim_end_matches('/').to_string(),
            token,
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .into(),
        }
    }

    /// The queue this Mac joined.
    pub fn open(home: &Path) -> Result<(Config, Self)> {
        let c = config(home)
            .context("this Mac isn't on a queue; `launchbay runner join <url>` first")?;
        let q = Self::new(&c.url, Some(c.token.clone()));
        Ok((c, q))
    }

    /// Status and body; 2xx only counts as success to the callers that check.
    fn send(&self, method: &str, path: &str, body: Option<Body>) -> Result<(u16, String)> {
        let url = format!("{}/v1{path}", self.url);
        let auth = self.token.as_ref().map(|t| format!("Bearer {t}"));
        macro_rules! with_auth {
            ($req:expr) => {{
                let r = $req;
                match &auth {
                    Some(a) => r.header("Authorization", a),
                    None => r,
                }
            }};
        }
        let res = match (method, body) {
            ("GET", _) => with_auth!(self.agent.get(&url)).call(),
            ("DELETE", _) => with_auth!(self.agent.delete(&url)).call(),
            (m, body) => {
                let r = match m {
                    "PUT" => with_auth!(self.agent.put(&url)),
                    _ => with_auth!(self.agent.post(&url)),
                };
                match body {
                    Some(Body::Json(v)) => r.send_json(v),
                    Some(Body::Text(t)) => r.content_type("text/plain; charset=utf-8").send(t),
                    None => r.send_empty(),
                }
            }
        };
        let mut res = res.with_context(|| format!("can't reach the queue at {}", self.url))?;
        let status = res.status().as_u16();
        let text = res.body_mut().read_to_string().unwrap_or_default();
        Ok((status, text))
    }

    /// The JSON answer, or the queue's error as a [`Refused`].
    pub fn json(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let (status, text) = self.send(method, path, body.map(Body::Json))?;
        if !(200..300).contains(&status) {
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"].as_str().map(String::from))
                .unwrap_or(text);
            return Err(Refused { status, message }.into());
        }
        Ok(if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)?
        })
    }

    pub fn text(&self, path: &str) -> Result<(String, Option<String>)> {
        let url = format!("{}/v1{path}", self.url);
        let mut r = self.agent.get(&url);
        if let Some(t) = &self.token {
            r = r.header("Authorization", &format!("Bearer {t}"));
        }
        let mut res = r
            .call()
            .with_context(|| format!("can't reach the queue at {}", self.url))?;
        let next = res
            .headers()
            .get("x-next")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let status = res.status().as_u16();
        let text = res.body_mut().read_to_string().unwrap_or_default();
        if !(200..300).contains(&status) {
            bail!(Refused {
                status,
                message: text
            });
        }
        Ok((text, next))
    }
}

enum Body {
    Json(Value),
    Text(String),
}

/// Joins this Mac to a queue: the first device with the setup token, any other by a code that
/// a joined Mac approves (`launchbay runner approve`), so no token is pasted between machines.
pub fn join(home: &Path, url: &str, name: &str, kind: &str, setup: Option<&str>) -> Result<Config> {
    if let Some(c) = config(home) {
        bail!(
            "this Mac is already on {} as {}; `launchbay runner leave` first",
            c.url,
            c.name
        );
    }
    let token = match setup {
        Some(s) => {
            let q = Queue::new(url, Some(s.to_string()));
            let v = q.json(
                "POST",
                "/setup",
                Some(json!({ "name": name, "kind": kind })),
            )?;
            v["token"]
                .as_str()
                .context("no token in the queue's answer")?
                .to_string()
        }
        None => {
            let (code, poll) = request_join(home, url, name, kind)?;
            eprintln!(
                "Approve this Mac on one that's already on the queue: Launchbay there shows a\n\
                 notification and an Approve button. Check it shows {code}. Or run there:\n\n    \
                 launchbay runner approve {code}\n\nWaiting (10 minutes)…"
            );
            await_approval(url, &code, &poll)?
        }
    };
    joined(home, url, name, kind, token)
}

// ---- this Mac's key: what other Macs encrypt app keys to ----

fn key_path(home: &Path) -> PathBuf {
    home.join("runner-key")
}

/// This Mac's age identity (post-quantum hybrid: ML-KEM-768 with X25519), made the first time. The private half never leaves this file
/// (mode 0600); the public half goes with the join, and is what an approving Mac encrypts to.
pub fn identity(home: &Path) -> Result<age::pq::Identity> {
    use age::secrecy::ExposeSecret;
    let path = key_path(home);
    if let Ok(text) = fs::read_to_string(&path) {
        return text
            .trim()
            .parse()
            .map_err(|e| anyhow::anyhow!("{}: not a key ({e})", path.display()));
    }
    let id = age::pq::Identity::generate();
    fs::create_dir_all(home)?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    std::io::Write::write_all(&mut f, id.to_string().expose_secret().as_bytes())?;
    Ok(id)
}

pub fn public_key(home: &Path) -> Result<String> {
    Ok(identity(home)?.to_public().to_string())
}

/// Asks the queue to let this Mac in: (the code to approve it by, the id to poll with). A runner
/// sends its public key with it, so the Mac that approves can send it app keys.
pub fn request_join(home: &Path, url: &str, name: &str, kind: &str) -> Result<(String, String)> {
    let q = Queue::new(url, None);
    let pubkey = (kind == "runner").then(|| public_key(home)).transpose()?;
    let v = q.json(
        "POST",
        "/join",
        Some(json!({ "name": name, "kind": kind, "pubkey": pubkey })),
    )?;
    let code = v["code"]
        .as_str()
        .context("no code in the queue's answer")?;
    let poll = v["poll"]
        .as_str()
        .context("no poll id in the queue's answer")?;
    Ok((code.to_string(), poll.to_string()))
}

/// Waits (10 minutes at most) for a Mac on the queue to approve the join; its token.
pub fn await_approval(url: &str, code: &str, poll: &str) -> Result<String> {
    let q = Queue::new(url, None);
    let started = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let v = q.json("GET", &format!("/join/{poll}"), None)?;
        if let Some(t) = v["token"].as_str() {
            return Ok(t.to_string());
        }
        if started.elapsed() > Duration::from_secs(600) {
            bail!("nobody approved {code} in 10 minutes; join again");
        }
    }
}

/// Saves a joined Mac's link to the queue.
pub fn joined(home: &Path, url: &str, name: &str, kind: &str, token: String) -> Result<Config> {
    let c = Config {
        url: url.trim_end_matches('/').to_string(),
        name: name.to_string(),
        kind: kind.to_string(),
        token,
    };
    save_config(home, &c)?;
    Ok(c)
}

// ---- app keys from one Mac to another, through the queue, readable only by the recipient ----

/// Approves a waiting Mac by its code and, for each app in `send`, encrypts that app's keys
/// (`transfer::collect`) for the key the Mac joined with and leaves them at the queue for it. The
/// code ties the key to the join the person is looking at; nothing is sent unless asked.
pub fn approve_and_send(
    home: &Path,
    code: &str,
    send: &[PathBuf],
    env: &BTreeMap<String, String>,
) -> Result<Value> {
    let (_, q) = Queue::open(home)?;
    let v = q.json("POST", "/approve", Some(json!({ "code": code })))?;
    let name = v["name"]
        .as_str()
        .context("no name in the queue's answer")?
        .to_string();
    let sent = if send.is_empty() {
        Vec::new()
    } else {
        let pubkey = v["pubkey"].as_str().with_context(|| {
            format!("{name} joined without a key (an older Launchbay), so its keys can't be sent; it's approved")
        })?;
        seal_and_send(&q, home, &name, pubkey, send, env)?
    };
    Ok(json!({ "name": name, "kind": v["kind"], "sent": sent }))
}

/// Sends app keys to a Mac already on the queue, encrypted for the key it joined with (which the
/// queue keeps from its approval).
pub fn send_keys(
    home: &Path,
    name: &str,
    send: &[PathBuf],
    env: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let (_, q) = Queue::open(home)?;
    let runners = q.json("GET", "/runners", None)?;
    let runner = runners
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["name"] == name)
        .with_context(|| format!("no build Mac named {name} on the queue"))?;
    let pubkey = runner["pubkey"].as_str().with_context(|| {
        format!("{name} joined with a Launchbay older than 0.3.2, so it has no key to send to: remove it and join again")
    })?;
    seal_and_send(&q, home, name, pubkey, send, env)
}

/// Encrypts each app's keys (`transfer::collect`) for `pubkey` and leaves them at the queue for
/// `name`; returns the apps sent.
fn seal_and_send(
    q: &Queue,
    home: &Path,
    name: &str,
    pubkey: &str,
    send: &[PathBuf],
    env: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let recipient: age::pq::Recipient = pubkey
        .parse()
        .map_err(|e| anyhow::anyhow!("{name}'s key isn't valid: {e}"))?;
    let mut sent = Vec::new();
    for project in send {
        let bundle = crate::transfer::collect(home, project, true, env)?;
        let sealed =
            age::encrypt(&recipient, &serde_json::to_vec(&bundle)?).context("encrypting")?;
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(sealed);
        q.json(
            "POST",
            &format!("/devices/{name}/parcels"),
            Some(json!({ "app": bundle.app, "data": data })),
        )?;
        sent.push(bundle.app);
    }
    Ok(sent)
}

/// What collecting parcels changed: an app put in place (so the queue should hear what this Mac
/// can build now), and store credentials (which the daemon only reads at start).
#[derive(Default)]
struct Received {
    apps: bool,
    store: bool,
}

/// Collects the app keys other Macs sent this one and puts each in place in its checkout (cloning
/// the app if needed): keys sent at approval are how a Mac is given an app to build.
fn receive_parcels(home: &Path, cfg: &Config) -> Result<Received> {
    let q = Queue::new(&cfg.url, Some(cfg.token.clone()));
    let parcels = q.json("GET", "/parcels", None)?;
    let parcels = parcels.as_array().cloned().unwrap_or_default();
    if parcels.is_empty() {
        return Ok(Received::default());
    }
    let id = identity(home)?;
    let user = PathBuf::from(std::env::var("HOME").context("HOME is not set")?);
    let mut got = Received::default();
    for p in parcels {
        let from = p["sender"].as_str().unwrap_or("?").to_string();
        let opened = (|| -> Result<crate::transfer::Imported> {
            use base64::Engine;
            let data = base64::engine::general_purpose::STANDARD
                .decode(p["data"].as_str().unwrap_or_default())?;
            let plain =
                age::decrypt(&id, &data).map_err(|e| anyhow::anyhow!("can't open it: {e}"))?;
            let bundle: crate::transfer::Bundle = serde_json::from_slice(&plain)?;
            let key = normalize_key(&bundle.app);
            let project = match apps(home).remove(&key) {
                Some(p) => p,
                None => {
                    match find_checkouts(&search_dirs(), std::slice::from_ref(&key)).remove(&key) {
                        Some(p) => p,
                        None => clone_app(home, &key)?,
                    }
                }
            };
            // Sent on purpose by a Mac this one trusts: replace what's here.
            let done = crate::transfer::install(home, &user, &project, &bundle, true)?;
            add_app(home, &project)?;
            eprintln!(
                "runner: {} from {from}: {} files, {} secrets, {}{}",
                bundle.app,
                done.files.len(),
                done.secrets.len(),
                done.ios.join(", "),
                if done.store.is_empty() {
                    String::new()
                } else {
                    format!(", {}", done.store.join(", "))
                },
            );
            Ok(done)
        })();
        match opened {
            Ok(done) => {
                got.apps = true;
                got.store |= done.store.iter().any(|s| s != "EAS login");
            }
            Err(e) => eprintln!("runner: keys from {from} not put in place: {e:#}"),
        }
    }
    Ok(got)
}

// ---- your own apps, set up by themselves once this Mac is signed in to GitHub ----

/// Why an app of yours couldn't be set up here, by key, for the runner app; cleared when it is.
static CLONE_ERRORS: std::sync::Mutex<BTreeMap<String, String>> =
    std::sync::Mutex::new(BTreeMap::new());
/// Set when sync_apps adds an app, so the runner loop tells the queue at once.
static CAPS_STALE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const SYNC_EVERY: Duration = Duration::from_secs(120);

/// Sets up the queue's apps that belong to the GitHub account this Mac is signed in as (or one of
/// its organizations): a checkout found on this Mac is used, otherwise the app is cloned with the
/// sign-in. The queue's list alone is never trusted: any Mac on the queue can add to it, so other
/// repos stay suggestions for the person to take up.
pub fn sync_apps(home: &Path) -> Result<bool> {
    let Some(who) = crate::github::who() else {
        return Ok(false);
    };
    let (_, q) = Queue::open(home)?;
    let keys: Vec<String> = serde_json::from_value::<Vec<String>>(q.json("GET", "/apps", None)?)?
        .iter()
        .map(|k| normalize_key(k))
        .collect();
    let mine = apps(home);
    let wanted: Vec<String> = keys
        .into_iter()
        .filter(|k| !mine.contains_key(k) && crate::github::owns(&who, k))
        .collect();
    let found = find_checkouts(&search_dirs(), &wanted);
    let mut added = false;
    for key in wanted {
        let done = match found.get(&key) {
            Some(path) => add_app(home, path).map(|_| path.clone()),
            None => clone_app(home, &key),
        };
        let mut errors = CLONE_ERRORS.lock().unwrap_or_else(|e| e.into_inner());
        match done {
            Ok(path) => {
                eprintln!("runner: set up {key} in {}", path.display());
                errors.remove(&key);
                added = true;
            }
            Err(e) => {
                eprintln!("runner: couldn't set up {key}: {e:#}");
                errors.insert(key, format!("{e:#}"));
            }
        }
    }
    if added {
        CAPS_STALE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(added)
}

async fn sync_loop(home: PathBuf) {
    loop {
        let h = home.clone();
        if let Ok(Err(e)) = tokio::task::spawn_blocking(move || sync_apps(&h)).await {
            eprintln!("runner: couldn't check the queue's apps: {e:#}");
        }
        tokio::time::sleep(SYNC_EVERY).await;
    }
}

// ---- for the runner app: a Mac set up and watched without the terminal ----

/// A join the runner app started: `{status: "waiting", code, name, url}`, or `{status: "failed",
/// error}`; None once joined, or before any.
static JOINING: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);

/// Starts joining from the app: returns the code at once, and waits for approval on a thread.
pub fn start_join(
    home: &Path,
    url: &str,
    name: &str,
    on_joined: impl FnOnce() + Send + 'static,
) -> Result<String> {
    if let Some(c) = config(home) {
        bail!("this Mac is already on {} as {}", c.url, c.name);
    }
    if !name_ok(name) {
        bail!("a Mac's name is lowercase letters, digits and -, up to 40");
    }
    let url = url.trim().trim_end_matches('/').to_string();
    let (code, poll) = request_join(home, &url, name, "runner")?;
    *JOINING.lock().unwrap() =
        Some(json!({ "status": "waiting", "code": code, "name": name, "url": url }));
    let (home, name, code2) = (home.to_path_buf(), name.to_string(), code.clone());
    std::thread::spawn(move || {
        let done = await_approval(&url, &code2, &poll)
            .and_then(|t| joined(&home, &url, &name, "runner", t));
        *JOINING.lock().unwrap() = match done {
            Ok(_) => {
                on_joined();
                None
            }
            Err(e) => Some(json!({ "status": "failed", "error": format!("{e:#}") })),
        };
    });
    Ok(code)
}

fn name_ok(name: &str) -> bool {
    let mut c = name.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_lowercase() || f.is_ascii_digit())
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn joining() -> Option<Value> {
    JOINING.lock().unwrap().clone()
}

fn paused_path(home: &Path) -> PathBuf {
    home.join("runner-paused")
}

/// "Take builds" off: the Mac stays on the queue but claims nothing.
pub fn paused(home: &Path) -> bool {
    paused_path(home).exists()
}

pub fn set_paused(home: &Path, paused: bool) -> Result<()> {
    if paused {
        fs::write(paused_path(home), "")?;
    } else if paused_path(home).exists() {
        fs::remove_file(paused_path(home))?;
    }
    Ok(())
}

/// What the runner app's checklist shows: each app this Mac builds and what it still needs per
/// platform, the toolchain, upload rights, and the queue's other apps as suggestions.
///
/// The queue's app list is only ever a suggestion: any Mac on the queue can add to it, so a stolen
/// device token could list any repo. A Mac builds only apps it was given: by keys sent to it when
/// it was approved, or by the person on it ("Build it here", "Clone", `runner app add`).
pub fn readiness(home: &Path) -> Result<Value> {
    let mut missing = Vec::new();
    if let Ok((_, q)) = Queue::open(home) {
        let mut keys: Vec<String> =
            serde_json::from_value::<Vec<String>>(q.json("GET", "/apps", None)?)?
                .iter()
                .map(|k| normalize_key(k))
                .collect();
        keys.sort();
        keys.dedup();
        let mine = apps(home);
        let wanted: Vec<String> = keys.into_iter().filter(|k| !mine.contains_key(k)).collect();
        let found = find_checkouts(&search_dirs(), &wanted);
        let who = crate::github::who();
        let errors = CLONE_ERRORS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for key in wanted {
            // Your own account's apps are set up by sync_apps; anything else on the list is only
            // a suggestion, since any Mac on the queue can add to it.
            let auto = who.as_ref().is_some_and(|w| crate::github::owns(w, &key));
            missing.push(json!({
                "key": key,
                "clone": clone_hint(&key),
                "path": found.get(&key),
                "auto": auto,
                "error": errors.get(&key),
            }));
        }
    }
    let apps: Vec<Value> = apps(home)
        .into_iter()
        .map(|(key, path)| {
            json!({
                "key": key,
                "path": path,
                "ios": issue_list(home, &path, "ios"),
                "android": issue_list(home, &path, "android"),
            })
        })
        .collect();
    let (caps, _) = capabilities(home, Default::default());
    let ok = |cmd: &mut Command| cmd.output().is_ok_and(|o| o.status.success());
    let avds = crate::screenshots::sdk_tool("emulator/emulator", "emulator")
        .and_then(|e| Command::new(e).arg("-list-avds").output().ok())
        .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty());
    let sims = Command::new("xcrun")
        .args(["simctl", "list", "devices", "available"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("iPhone"));
    Ok(json!({
        "apps": apps,
        "missing": missing,
        "toolchain": {
            "xcode": ok(Command::new("xcrun").args(["--find", "xcodebuild"])),
            "android_sdk": std::env::var_os("ANDROID_HOME").or_else(|| std::env::var_os("ANDROID_SDK_ROOT")).is_some_and(|p| Path::new(&p).is_dir()),
            "emulator": avds,
            "simulator": sims,
        },
        "uploads": {
            "ios": caps.iter().any(|c| c == "upload:ios"),
            "android": caps.iter().any(|c| c == "upload:android"),
        },
        "github": {
            "gh": crate::github::gh().is_some(),
            "login": crate::github::who().map(|w| w.login),
            "signing_in": crate::github::login_state(),
        },
        "tools": {
            "gh": which("gh").is_some(),
            "brew": brew().is_some(),
            "bun": which("bun").is_some(),
            "node": which("node").is_some(),
            "cocoapods": which("pod").is_some(),
        },
    }))
}

/// A program on PATH.
pub(crate) fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_string_lossy()
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// The build tools an app's builds run, by Homebrew formula: (formula, the program it puts on PATH).
const TOOLS: [(&str, &str); 4] = [
    ("bun", "bun"),
    ("node", "node"),
    ("cocoapods", "pod"),
    ("gh", "gh"),
];

/// Homebrew, where it lives on either kind of Mac.
pub fn brew() -> Option<PathBuf> {
    which("brew").or_else(|| {
        ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
    })
}

/// The `brew install` that adds the build tools this Mac lacks, for the runner app's button; None
/// when it has them all. Errors without Homebrew, which is the one thing the person installs.
pub fn install_tools_cmd() -> Result<Option<Vec<String>>> {
    let missing: Vec<&str> = TOOLS
        .iter()
        .filter(|(_, bin)| which(bin).is_none())
        .map(|(formula, _)| *formula)
        .collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let brew = brew().context(
        "Homebrew isn't installed: paste the install line from brew.sh in Terminal first",
    )?;
    let mut cmd = vec![brew.to_string_lossy().into_owned(), "install".into()];
    cmd.extend(missing.iter().map(|m| m.to_string()));
    Ok(Some(cmd))
}

/// Starts building an app the queue suggested, from a checkout found on this Mac, when the person
/// clicks "Build it here".
pub fn adopt_app(home: &Path, key: &str) -> Result<PathBuf> {
    let key = normalize_key(key);
    let path = find_checkouts(&search_dirs(), std::slice::from_ref(&key))
        .remove(&key)
        .with_context(|| format!("no checkout of {key} on this Mac"))?;
    add_app(home, &path)?;
    Ok(path)
}

/// Clones an app the queue knows into `~/Workspace`, when the person clicks Clone.
pub fn clone_app(home: &Path, key: &str) -> Result<PathBuf> {
    let key = normalize_key(key);
    let (repo, sub) = key.split_once('#').unwrap_or((key.as_str(), ""));
    let name = repo.rsplit('/').next().unwrap_or("app");
    let ws = PathBuf::from(std::env::var("HOME").context("HOME is not set")?).join("Workspace");
    let dest = ws.join(name);
    if dest.exists() {
        bail!(
            "{} already exists; if it's this app, its remote doesn't match {repo}",
            dest.display()
        );
    }
    fs::create_dir_all(&ws)?;
    // With this Mac's GitHub sign-in, for private repos; never a password prompt nobody can answer.
    let out = Command::new("git")
        .arg("clone")
        .args(crate::github::clone_auth())
        .args(["--quiet", &format!("https://{repo}.git")])
        .arg(&dest)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()?;
    if !out.status.success() {
        bail!(
            "git clone failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let app = if sub.is_empty() { dest } else { dest.join(sub) };
    add_app(home, &app)?;
    Ok(app)
}

/// The queue as the runner app shows it: what this Mac could take next, and what it ran lately.
pub fn queue_view(home: &Path, slots: BTreeMap<String, usize>) -> Result<Value> {
    let (c, q) = Queue::open(home)?;
    let jobs = q.json("GET", "/jobs?limit=100", None)?;
    let (caps, _) = capabilities(home, slots);
    let can = |j: &Value| {
        let pinned_ok = j["pin"].as_str().is_none_or(|p| p == c.name);
        let needs: Vec<&str> = j["needs"]["caps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str())
            .collect();
        pinned_ok && needs.iter().all(|n| caps.iter().any(|c| c == n))
    };
    let list = jobs.as_array().cloned().unwrap_or_default();
    let mut upcoming: Vec<&Value> = list
        .iter()
        .filter(|j| j["status"] == "queued" && can(j))
        .collect();
    upcoming.reverse(); // oldest first: the order this Mac takes them
    let recent: Vec<&Value> = list
        .iter()
        .filter(|j| {
            j["runner"] == c.name.as_str()
                && !matches!(j["status"].as_str(), Some("queued" | "running"))
        })
        .take(10)
        .collect();
    Ok(json!({ "name": c.name, "upcoming": upcoming, "recent": recent }))
}

/// Forgets the queue on this Mac, and revokes its token there when it still can.
pub fn leave(home: &Path) -> Result<String> {
    let (c, q) = Queue::open(home)?;
    if let Err(e) = q.json("DELETE", &format!("/devices/{}", c.name), None) {
        eprintln!(
            "note: couldn't revoke {} on the queue ({e:#}); `launchbay runner rm {}` from another Mac",
            c.name, c.name
        );
    }
    fs::remove_file(config_path(home))?;
    Ok(c.name)
}

/// Re-reads the Macs waiting to join, for the app's banner.
pub async fn refresh_joins(d: &S) -> Vec<Value> {
    let home = d.home().to_path_buf();
    let got = tokio::task::spawn_blocking(move || -> Result<Value> {
        let (_, q) = Queue::open(&home)?;
        q.json("GET", "/joins", None)
    })
    .await;
    let list = match got {
        Ok(Ok(Value::Array(a))) => a,
        _ => return Vec::new(),
    };
    d.set_joins(Value::Array(list.clone()));
    list
}

/// While this Mac is on a queue, notices Macs asking to join it: a notification for each new one,
/// and the list for the app, which approves with a click. Runs on runners and clients alike.
pub async fn watch_joins(d: S) {
    let mut seen = std::collections::HashSet::new();
    loop {
        if config(d.home()).is_some() {
            for j in refresh_joins(&d).await {
                let (Some(name), Some(code)) = (j["name"].as_str(), j["code"].as_str()) else {
                    continue;
                };
                if seen.insert(code.to_string()) && d.notifies() {
                    let _ = crate::daemon::notify_text(
                        &format!("{name} wants to join your build queue"),
                        &format!("If it shows {code}, approve it in Launchbay"),
                    );
                }
            }
        }
        tokio::time::sleep(poll()).await;
    }
}

// ---- apps: the queue's names for them, and this Mac's checkouts ----

/// A git remote without its scheme, user, `.git` or trailing slash, lowercased, so every
/// spelling of one repo agrees: `git@github.com:A/B.git` and `https://github.com/a/b` are both
/// `github.com/a/b`. GitHub, GitLab and Bitbucket ignore case in owner and repo names, so a
/// checkout cloned as `Caliburr` and one cloned as `caliburr` are the same app.
pub fn normalize_remote(url: &str) -> String {
    let mut s = url.trim().to_string();
    for scheme in ["https://", "http://", "ssh://", "git://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest.to_string();
        }
    }
    if let Some((user, rest)) = s.split_once('@')
        && !user.contains('/')
    {
        s = rest.to_string();
    }
    // scp-style host:path (a port would be all digits, as in host:22/path)
    if let Some((host, path)) = s.split_once(':')
        && !host.contains('/')
        && !path
            .split('/')
            .next()
            .is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()))
    {
        s = format!("{host}/{path}");
    }
    let s = s.trim_end_matches('/');
    let s = s.strip_suffix(".git").unwrap_or(s);
    s.to_lowercase()
}

/// An app key in today's spelling: its repo part lowercased (as [`normalize_remote`] does), its
/// subfolder kept as it is on disk. Keys registered by Launchbay 0.3.0 kept the repo's case.
pub fn normalize_key(key: &str) -> String {
    match key.split_once('#') {
        Some((repo, sub)) => format!("{}#{sub}", repo.to_lowercase()),
        None => key.to_lowercase(),
    }
}

/// Whether `dir` is in a linked git worktree rather than a repo's main checkout.
pub fn is_worktree(dir: &Path) -> bool {
    match (
        git(dir, &["rev-parse", "--git-dir"]),
        git(dir, &["rev-parse", "--git-common-dir"]),
    ) {
        (Ok(own), Ok(common)) => {
            let full = |p: &str| fs::canonicalize(dir.join(p)).unwrap_or_else(|_| dir.join(p));
            full(&own) != full(&common)
        }
        _ => false,
    }
}

/// The repo's main checkout of the folder `dir` is (the same subfolder of it) when `dir` is in a
/// linked worktree, else `dir`. Store listings and the app picker count an app once this way,
/// not once per velmux slot.
pub fn main_checkout(dir: &Path) -> PathBuf {
    if !is_worktree(dir) {
        return dir.to_path_buf();
    }
    let (Ok(top), Ok(common)) = (
        git(dir, &["rev-parse", "--show-toplevel"]),
        git(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ),
    ) else {
        return dir.to_path_buf();
    };
    let common = PathBuf::from(common);
    let (Some(repo), true) = (common.parent(), common.file_name() == Some(".git".as_ref())) else {
        return dir.to_path_buf(); // a bare repo's worktree: no main checkout to point at
    };
    let here = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let rel = here.strip_prefix(&top).unwrap_or(Path::new(""));
    // Not join(""), which leaves a trailing slash: the same folder, but not the same string.
    let main = if rel.as_os_str().is_empty() {
        repo.to_path_buf()
    } else {
        repo.join(rel)
    };
    if main.is_dir() {
        main
    } else {
        dir.to_path_buf()
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if !out.status.success() {
        bail!(
            "git {} failed in {}: {}",
            args.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The queue's name for the app in `project`: its repo's origin, plus the subfolder when the app
/// isn't at the repo's root (`github.com/a/monorepo#apps/mobile`).
pub fn app_key(project: &Path) -> Result<String> {
    let root = PathBuf::from(git(project, &["rev-parse", "--show-toplevel"])?);
    let remote = git(project, &["remote", "get-url", "origin"])
        .context("a shared build needs the app's repo to have an `origin` remote")?;
    let project = fs::canonicalize(project)?;
    let rel = project
        .strip_prefix(fs::canonicalize(&root)?)
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .into_owned();
    let base = normalize_remote(&remote);
    Ok(if rel.is_empty() {
        base
    } else {
        format!("{base}#{rel}")
    })
}

/// `~/.launchbay/runner-apps.json`: app key → this Mac's checkout of it.
fn apps_path(home: &Path) -> PathBuf {
    home.join("runner-apps.json")
}

pub fn apps(home: &Path) -> BTreeMap<String, PathBuf> {
    let saved: BTreeMap<String, PathBuf> = fs::read(apps_path(home))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    saved
        .into_iter()
        // A checkout that was deleted or moved isn't one: the app is offered for cloning again.
        .filter(|(_, v)| v.is_dir())
        .map(|(k, v)| (normalize_key(&k), v))
        .collect()
}

fn save_apps(home: &Path, apps: &BTreeMap<String, PathBuf>) -> Result<()> {
    fs::create_dir_all(home)?;
    let tmp = apps_path(home).with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(apps)?)?;
    fs::rename(tmp, apps_path(home))?;
    Ok(())
}

pub fn add_app(home: &Path, project: &Path) -> Result<String> {
    let project = fs::canonicalize(project)?;
    let key = app_key(&project)?;
    let mut all = apps(home);
    all.insert(key.clone(), project);
    save_apps(home, &all)?;
    Ok(key)
}

/// Stops building an app, named by its key (`github.com/owner/repo`), its repo's name when only
/// one app has it (`caliburr`), or its folder.
pub fn remove_app(home: &Path, key_or_path: &str) -> Result<String> {
    let mut all = apps(home);
    let wanted = normalize_key(key_or_path);
    let path = fs::canonicalize(key_or_path).ok();
    let by_name: Vec<&String> = all
        .keys()
        .filter(|k| k.rsplit(['/', '#']).next() == Some(wanted.as_str()))
        .collect();
    let key = if all.contains_key(&wanted) {
        wanted
    } else if let Some((k, _)) = all.iter().find(|(_, v)| Some(*v) == path.as_ref()) {
        k.clone()
    } else if let [k] = by_name[..] {
        k.clone()
    } else if by_name.len() > 1 {
        bail!("more than one app is called {key_or_path}; name it in full (`runner app ls`)")
    } else {
        bail!("no app {key_or_path} on this Mac")
    };
    all.remove(&key);
    save_apps(home, &all)?;
    Ok(key)
}

/// Tells the queue about apps (their keys), so a Mac that joins later can find its checkouts.
pub fn register_apps(home: &Path, projects: &[PathBuf]) -> Result<Vec<String>> {
    let (_, q) = Queue::open(home)?;
    let mut keys: Vec<String> = projects
        .iter()
        .filter(|p| looks_like_app(p))
        .filter_map(|p| app_key(p).ok())
        .collect();
    keys.sort();
    keys.dedup();
    if keys.is_empty() {
        return Ok(keys);
    }
    q.json("PUT", "/apps", Some(json!({ "keys": keys })))?;
    Ok(keys)
}

/// A folder Launchbay can build: an Expo, Flutter or native mobile project, or one with Launchbay
/// settings. A job's working folder can be anything (`launchbay add` runs any command), and only
/// apps belong in the queue's list, which other Macs clone from.
pub fn looks_like_app(dir: &Path) -> bool {
    [
        "eas.json",
        "app.json",
        "launchbay.toml",
        "pubspec.yaml",
        "ios",
        "android",
    ]
    .iter()
    .any(|f| dir.join(f).exists())
}

/// The folders `runner setup` looks in for checkouts: the usual project homes that exist.
pub fn search_dirs() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    [
        "Workspace",
        "Developer",
        "Projects",
        "code",
        "src",
        "dev",
        "Documents/GitHub",
    ]
    .iter()
    .map(|d| home.join(d))
    .filter(|d| d.is_dir())
    .collect()
}

/// Git checkouts up to three folders down, skipping hidden folders and dependency trees.
fn repos_under(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if dir.join(".git").exists() {
        out.push(dir.to_path_buf());
        return;
    }
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.')
            || matches!(
                name.as_str(),
                "node_modules" | "Pods" | "build" | "target" | "Library"
            )
        {
            continue;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            repos_under(&e.path(), depth - 1, out);
        }
    }
}

/// Checkouts on this Mac of the apps in `keys`: key → the app's folder.
pub fn find_checkouts(dirs: &[PathBuf], keys: &[String]) -> BTreeMap<String, PathBuf> {
    let mut repos = Vec::new();
    for d in dirs {
        repos_under(d, 3, &mut repos);
    }
    let mut found = BTreeMap::new();
    for repo in repos {
        let Ok(remote) = git(&repo, &["remote", "get-url", "origin"]) else {
            continue;
        };
        let base = normalize_remote(&remote);
        for key in keys {
            let (k_base, sub) = key.split_once('#').unwrap_or((key.as_str(), ""));
            let dir = if sub.is_empty() {
                repo.clone()
            } else {
                repo.join(sub)
            };
            if k_base == base && dir.is_dir() {
                found.entry(key.clone()).or_insert(dir);
            }
        }
    }
    found
}

/// A clone command for an app this Mac has no checkout of.
pub fn clone_hint(key: &str) -> String {
    let base = key.split('#').next().unwrap_or(key);
    let name = base.rsplit('/').next().unwrap_or("app");
    format!("git clone https://{base}.git ~/Workspace/{name}")
}

// ---- what this Mac can build ----

/// Why this Mac can't build `project` for `platform`; empty when it can. Each line says what to
/// do about it. Launchbay diagnoses here and never installs anything.
pub fn check(home: &Path, project: &Path, platform: &str) -> Vec<String> {
    issues(home, project, platform)
        .into_iter()
        .map(|(_, text)| text)
        .collect()
}

fn issue_list(home: &Path, project: &Path, platform: &str) -> Vec<Value> {
    issues(home, project, platform)
        .into_iter()
        .map(|(code, text)| json!({ "code": code, "text": text }))
        .collect()
}

/// `check`'s problems, each with a code the runner app groups them by: `folder`, `remote`,
/// `xcode`, `android_sdk`, `signing` (a certificate or keystore that comes with the app's keys)
/// and `eas`.
pub fn issues(home: &Path, project: &Path, platform: &str) -> Vec<(&'static str, String)> {
    let mut missing = Vec::new();
    if !project.is_dir() {
        return vec![("folder", format!("{} doesn't exist", project.display()))];
    }
    if git(project, &["remote", "get-url", "origin"]).is_err() {
        missing.push((
            "remote",
            "its repo has no `origin` remote to fetch commits from".into(),
        ));
    }
    match platform {
        "ios" => {
            if Command::new("xcrun")
                .args(["--find", "xcodebuild"])
                .output()
                .map(|o| !o.status.success())
                .unwrap_or(true)
            {
                missing.push(("xcode", "no Xcode (`xcrun --find xcodebuild` fails)".into()));
            }
            let ids = Command::new("security")
                .args(["find-identity", "-v", "-p", "codesigning"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            if !ids.contains("Distribution") {
                missing.push((
                    "signing",
                    "no Apple Distribution certificate in the keychain (`appsign install`)".into(),
                ));
            }
        }
        _ => {
            let sdk = std::env::var_os("ANDROID_HOME")
                .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
                .map(PathBuf::from);
            if !sdk.is_some_and(|s| s.is_dir()) {
                missing.push((
                    "android_sdk",
                    "no Android SDK (`ANDROID_HOME` unset or missing)".into(),
                ));
            }
            if !android_keystore(project) {
                missing.push((
                    "signing",
                    "no upload keystore: credentials.json's android.keystore.keystorePath, or LAUNCHBAY_ANDROID_KEYSTORE, copied from a Mac that has it"
                        .into(),
                ));
            }
        }
    }
    // An app.config can't be read without node_modules, which a build Mac's checkout never has,
    // so eas.json alone counts as linked (the mini's caliburr was never checked otherwise).
    let linked = crate::submit::app_json(project, "/expo/extra/eas/projectId").is_some()
        || project.join("eas.json").is_file();
    if linked && let Some(why) = eas_refused(home, project) {
        missing.push(("eas", why));
    }
    missing
}

/// Why EAS won't take this app's login, if it won't: asked of EAS itself, since a login file
/// can outlive its session (the mini's did, and its builds went out without the EAS
/// environment). Nothing when EAS can't be reached, which says nothing about the login.
fn eas_refused(home: &Path, project: &Path) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;
    // Readiness runs at every capabilities report; EAS is asked once in ten minutes per login.
    static SEEN: Mutex<Option<HashMap<String, (Instant, bool)>>> = Mutex::new(None);
    let env: HashMap<String, String> = crate::secrets::values(home, project)
        .unwrap_or_default()
        .into_iter()
        .filter(|(k, _)| k == "EXPO_TOKEN")
        .collect();
    let token = env.contains_key("EXPO_TOKEN") || std::env::var_os("EXPO_TOKEN").is_some();
    let key = env.get("EXPO_TOKEN").cloned().unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        fs::read_to_string(PathBuf::from(home).join(".expo/state.json")).unwrap_or_default()
    });
    let cached = SEEN
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(&key).copied())
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(600));
    let ok = match cached {
        Some((_, ok)) => ok,
        None => {
            let ok = match crate::android_keys::eas_whoami(&env) {
                Ok(who) => who.is_some(),
                Err(_) => return None,
            };
            SEEN.lock()
                .unwrap()
                .get_or_insert_default()
                .insert(key, (Instant::now(), ok));
            ok
        }
    };
    (!ok).then(|| {
        if token {
            "EAS refuses the EXPO_TOKEN secret (expired or revoked?): make a new one and `launchbay secret set EXPO_TOKEN`".into()
        } else {
            "not logged in to EAS, or its login has expired (`eas login`, or `launchbay secret set EXPO_TOKEN`)".into()
        }
    })
}

fn android_keystore(project: &Path) -> bool {
    // Apps without a credentials.json are signed with the daemon's LAUNCHBAY_ANDROID_KEYSTORE.
    if std::env::var_os("LAUNCHBAY_ANDROID_KEYSTORE").is_some_and(|k| Path::new(&k).is_file()) {
        return true;
    }
    let Ok(text) = fs::read_to_string(project.join("credentials.json")) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    v["android"]["keystore"]["keystorePath"]
        .as_str()
        .is_some_and(|p| project.join(p).is_file())
}

/// What this Mac tells the queue: `app:<key>:<platform>` for each app and platform it can build,
/// `upload:<platform>` where it holds store credentials; and its lane limits as slots.
pub fn capabilities(
    home: &Path,
    slots: BTreeMap<String, usize>,
) -> (Vec<String>, BTreeMap<String, usize>) {
    let mut caps = Vec::new();
    for (key, path) in apps(home) {
        for platform in ["ios", "android"] {
            if check(home, &path, platform).is_empty() {
                caps.push(format!("app:{key}:{platform}"));
            }
        }
    }
    let set = |v: &str| std::env::var(v).is_ok_and(|s| !s.is_empty());
    if set("LAUNCHBAY_ASC_KEY_ID") && set("LAUNCHBAY_ASC_ISSUER_ID") {
        caps.push("upload:ios".into());
    }
    if set("LAUNCHBAY_PLAY_SERVICE_ACCOUNT") {
        caps.push("upload:android".into());
    }
    (caps, slots)
}

// ---- queueing a shared build (the CLI side) ----

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct BuildSpec {
    pub kind: String,
    pub app: String,
    pub git_ref: String,
    pub commit: String,
    pub platform: String,
    pub profile: String,
    #[serde(default)]
    pub simulator: bool,
    #[serde(default)]
    pub apk: bool,
    #[serde(default)]
    pub release: bool,
    #[serde(default)]
    pub submit: bool,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub notes_language: Option<String>,
    #[serde(default)]
    pub no_launch_test: bool,
}

/// The commit `git_ref` names, refused unless the remote has it: another Mac can only build what
/// it can fetch.
pub fn pushed_commit(project: &Path, git_ref: &str) -> Result<String> {
    let commit = git(
        project,
        &["rev-parse", "--verify", &format!("{git_ref}^{{commit}}")],
    )
    .with_context(|| format!("{git_ref:?} isn't a tag, branch or commit here"))?;
    let _ = git(project, &["fetch", "--quiet", "origin"]);
    let on_branch = !git(project, &["branch", "-r", "--contains", &commit])?.is_empty();
    let on_tag = || {
        git(project, &["ls-remote", "--tags", "origin"])
            .map(|out| out.lines().any(|l| l.starts_with(&commit)))
            .unwrap_or(false)
    };
    if !on_branch && !on_tag() {
        bail!(
            "{git_ref} ({}) isn't on origin yet; push it first, so the Mac that builds it can fetch it",
            &commit[..12]
        );
    }
    Ok(commit)
}

/// What a build needs from the Mac that takes it.
pub fn needs(spec: &BuildSpec) -> Value {
    let mut caps = vec![format!("app:{}:{}", spec.app, spec.platform)];
    if spec.submit {
        caps.push(format!("upload:{}", spec.platform));
    }
    json!({ "platform": spec.platform, "caps": caps })
}

// ---- runner mode, inside the daemon ----

/// Runs while the daemon does, when this Mac is a runner on a queue: tells the queue what it
/// can build, claims jobs into free lanes, and follows each until the queue has its end.
pub async fn run(d: S) {
    let home = d.home().to_path_buf();
    // A Mac can join while the daemon runs: keep looking, so no restart is needed.
    let cfg = loop {
        if let Some(c) = config(&home)
            && c.kind == "runner"
        {
            break c;
        }
        tokio::time::sleep(poll()).await;
    };
    eprintln!("runner: on {} as {}", cfg.url, cfg.name);
    // Shared jobs a previous daemon was following.
    if let Ok(left) = d.with_db(|db| db.unreported_remote()) {
        for (local, remote, sent) in left {
            tokio::spawn(follow(d.clone(), cfg.clone(), local, remote, sent));
        }
    }
    tokio::spawn(sync_loop(home.clone()));
    let mut caps_at: Option<Instant> = None;
    loop {
        if CAPS_STALE.swap(false, std::sync::atomic::Ordering::Relaxed) {
            caps_at = None;
        }
        if caps_at.is_none_or(|t| t.elapsed() >= caps_every()) {
            let (d2, c2) = (d.clone(), cfg.clone());
            let sent = tokio::task::spawn_blocking(move || report_caps(&d2, &c2)).await;
            match sent {
                Ok(Ok(update)) => {
                    caps_at = Some(Instant::now());
                    if update {
                        tokio::spawn(crate::update::requested(d.clone()));
                    }
                }
                Ok(Err(e)) => eprintln!("runner: couldn't send capabilities: {e:#}"),
                Err(e) => eprintln!("runner: {e}"),
            }
        }
        let (h2, c2) = (home.clone(), cfg.clone());
        if let Ok(Ok(got)) = tokio::task::spawn_blocking(move || receive_parcels(&h2, &c2)).await {
            if got.store {
                // Store keys arrived: Launchbay reads them at start.
                let _ = tokio::task::spawn_blocking(crate::service::restart).await;
            }
            if got.apps {
                caps_at = None; // tell the queue at once what this Mac can build now
            }
        }
        let room = !paused(&home) && ["ios", "android"].iter().any(|l| d.lane_has_room(l));
        let claimed = if room {
            let (d2, c2) = (d.clone(), cfg.clone());
            match tokio::task::spawn_blocking(move || claim(&d2, &c2)).await {
                Ok(Ok(Some((local, remote)))) => {
                    tokio::spawn(follow(d.clone(), cfg.clone(), local, remote, 0));
                    true
                }
                Ok(Ok(None)) => false,
                Ok(Err(e)) => {
                    eprintln!("runner: {e:#}");
                    false
                }
                Err(e) => {
                    eprintln!("runner: {e}");
                    false
                }
            }
        } else {
            false
        };
        // Straight back for another after a claim; otherwise wait.
        if !claimed {
            tokio::time::sleep(poll()).await;
        }
    }
}

/// Tells the queue what this Mac can build; answers whether another Mac asked it to update.
fn report_caps(d: &S, cfg: &Config) -> Result<bool> {
    let slots: BTreeMap<String, usize> = ["ios", "android"]
        .iter()
        .map(|l| (l.to_string(), d.limit(l)))
        .collect();
    let (caps, slots) = capabilities(d.home(), slots);
    let answer = Queue::new(&cfg.url, Some(cfg.token.clone())).json(
        "PUT",
        "/runner/caps",
        Some(json!({ "caps": caps, "slots": slots, "version": env!("CARGO_PKG_VERSION") })),
    )?;
    Ok(answer["update"].as_bool().unwrap_or(false))
}

/// Asks the runner `name` to look for a newer Launchbay at its next capabilities report (within
/// five minutes) rather than its next six-hourly check.
pub fn request_update(home: &Path, name: &str) -> Result<()> {
    let (_, q) = Queue::open(home)?;
    q.json("POST", &format!("/devices/{name}/update"), Some(json!({})))?;
    Ok(())
}

/// Takes a job, if the queue has one for this Mac, and queues it locally: (local id, queue id).
/// A job this Mac can't start is reported failed at once, with why.
fn claim(d: &S, cfg: &Config) -> Result<Option<(i64, i64)>> {
    let q = Queue::new(&cfg.url, Some(cfg.token.clone()));
    let v = q.json("POST", "/runner/claim", None)?;
    if v.is_null() {
        return Ok(None);
    }
    let remote = v["id"].as_i64().context("a claimed job without an id")?;
    match start(d, &v["spec"], remote) {
        Ok(local) => {
            eprintln!("runner: took queue job {remote} as job {local}");
            Ok(Some((local, remote)))
        }
        Err(e) => {
            let _ = q.json(
                "POST",
                &format!("/runner/jobs/{remote}/finish"),
                Some(json!({ "status": "failed", "error": format!("{} couldn't start it: {e:#}", cfg.name) })),
            );
            Err(e.context(format!("queue job {remote}")))
        }
    }
}

/// The local `run-build` for a shared build: this Mac's checkout, the commit fetched into it.
fn start(d: &S, spec: &Value, remote: i64) -> Result<i64> {
    let spec: BuildSpec =
        serde_json::from_value(spec.clone()).context("a job this Launchbay doesn't understand")?;
    if spec.kind != "build" {
        bail!("a {:?} job; this Launchbay only runs builds", spec.kind);
    }
    let project = apps(d.home())
        .remove(&normalize_key(&spec.app))
        .with_context(|| {
            format!(
                "no checkout of {} on this Mac (`launchbay runner app add`)",
                spec.app
            )
        })?;
    on_origin(&project, &spec.commit)?;
    let cmd = build_cmd(&spec, &project)?;
    let job = queue_remote(d, &spec.platform, &cmd, &project.to_string_lossy(), remote)?;
    Ok(job.id)
}

/// Refuses a commit unless one of origin's own branches or tags contains it. It never fetches a
/// commit by its id: GitHub serves commits from forks through the original repo's URL, so a job
/// naming a fork's commit would otherwise build (and could ship) code you never pushed. Fetching
/// origin's refs and checking them means only what's on your repo is built.
fn on_origin(project: &Path, commit: &str) -> Result<()> {
    if commit.len() != 40 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("{commit:?} isn't a full commit id");
    }
    git(project, &["fetch", "--quiet", "--tags", "origin"]).context("fetching origin")?;
    let refs = git(
        project,
        &[
            "for-each-ref",
            "--contains",
            commit,
            "--format=%(refname)",
            "refs/remotes/origin",
            "refs/tags",
        ],
    )
    .unwrap_or_default(); // an unknown commit errors: the same as no ref containing it
    if refs
        .lines()
        .any(|r| !r.is_empty() && r != "refs/remotes/origin/HEAD")
    {
        return Ok(());
    }
    bail!("{commit} isn't on any of origin's branches or tags, so this Mac won't build it")
}

fn build_cmd(spec: &BuildSpec, project: &Path) -> Result<Vec<String>> {
    if let Ok(fake) = std::env::var("LAUNCHBAY_TEST_SHARED_BUILD") {
        // e2e only: a shell command stands in for the build, with no toolchain needed.
        return Ok(vec!["sh".into(), "-c".into(), fake]);
    }
    let exe = std::env::current_exe()?.to_string_lossy().into_owned();
    let mut cmd: Vec<String> = vec![exe, "run-build".into()];
    cmd.extend(["--platform".into(), spec.platform.clone()]);
    cmd.extend(["--profile".into(), spec.profile.clone()]);
    cmd.extend(["--project".into(), project.to_string_lossy().into_owned()]);
    cmd.extend(["--git-ref".into(), spec.commit.clone()]);
    if spec.simulator {
        cmd.push("--simulator".into());
    }
    if spec.apk {
        cmd.push("--apk".into());
    }
    if spec.release {
        cmd.push("--release".into());
    }
    if spec.submit {
        cmd.push("--submit".into());
        if let Some(n) = &spec.notes {
            cmd.extend(["--notes".into(), n.clone()]);
            cmd.extend([
                "--notes-language".into(),
                spec.notes_language
                    .clone()
                    .unwrap_or_else(|| "en-US".into()),
            ]);
        }
        if spec.no_launch_test {
            cmd.push("--no-launch-test".into());
        }
    }
    Ok(cmd)
}

/// Follows one shared job: renews its lease, sends its log, stops it when the queue says so, and
/// reports how it ended. Until the queue has that, a daemon restart picks it up again.
async fn follow(d: S, cfg: Config, local: i64, remote: i64, mut sent: u64) {
    let log = d.home().join("logs").join(format!("{local}.log"));
    let mut renewed = Instant::now() - renew_every();
    let mut canceled = false;
    // Sends of a finished job's log that failed in a row: retried, backing off, before giving up.
    let mut end_failures = 0u32;
    loop {
        let job = d.job(local);
        let done = job
            .as_ref()
            .is_none_or(|j| !matches!(j.status.as_str(), "queued" | "running"));
        // Log first, so a finished job's last lines arrive before its end.
        let (c2, log2) = (cfg.clone(), log.clone());
        let sending = tokio::task::spawn_blocking(move || send_log(&c2, remote, &log2, sent)).await;
        let send_failed = !matches!(sending, Ok(Ok(_)));
        if let Ok(Ok(n)) = sending
            && n != sent
        {
            sent = n;
            let _ = d.with_db(|db| db.set_log_sent(local, sent));
        }
        // A build can write far faster than one piece a pass (xcodebuild near the end of an
        // archive), so a finished job's log is sent to its end before the end is reported: once
        // reported, the queue takes no more, and the lines that say why it failed were lost.
        // A failing send is retried, backing off, for about four minutes (a build Mac's link to
        // the queue drops for a while now and then), then it ends with what got there, so a dead
        // link can't hold the job open.
        let behind = fs::metadata(&log).is_ok_and(|m| m.len() > sent);
        if done && behind {
            if !send_failed {
                end_failures = 0;
                continue;
            }
            if end_failures < END_SEND_TRIES {
                end_failures += 1;
                tokio::time::sleep(end_backoff(end_failures)).await;
                continue;
            }
            eprintln!(
                "runner: couldn't send the end of queue job {remote}'s log; reporting it without"
            );
        }
        if done {
            let (c2, j2, home) = (cfg.clone(), job.clone(), d.home().to_path_buf());
            // True once the queue has the end, or has given the job up; else try again shortly.
            if let Ok(true) =
                tokio::task::spawn_blocking(move || report_end(&c2, remote, j2.as_ref(), &home))
                    .await
            {
                let _ = d.with_db(|db| db.mark_reported(local));
                return;
            }
        } else if renewed.elapsed() >= renew_every() {
            let c2 = cfg.clone();
            match tokio::task::spawn_blocking(move || renew(&c2, remote)).await {
                Ok(Ok(cancel)) => {
                    renewed = Instant::now();
                    if cancel && !canceled {
                        canceled = true;
                        eprintln!("runner: queue job {remote} canceled; stopping job {local}");
                        let _ = cancel_job(&d, local);
                    }
                }
                Ok(Err(Stop)) => {
                    // The queue gave the job up (its lease ran out, or it was revoked): stop.
                    eprintln!(
                        "runner: queue job {remote} isn't ours any more; stopping job {local}"
                    );
                    let _ = cancel_job(&d, local);
                    let _ = d.with_db(|db| db.mark_reported(local));
                    return;
                }
                _ => {} // unreachable for now; the lease covers a short outage
            }
        }
        tokio::time::sleep(log_every()).await;
    }
}

/// Tries at sending a finished job's last log before reporting it without.
const END_SEND_TRIES: u32 = 8;

/// The wait before the `n`th retry: 2, 4, 8 ... seconds, at most a minute (about four in all).
fn end_backoff(n: u32) -> Duration {
    fast(Duration::from_secs(2u64.pow(n.min(6)).min(60)))
}

/// The queue no longer counts this Mac as running the job (409), or never heard of it.
struct Stop;

fn refused(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<Refused>().map(|r| r.status)
}

fn renew(cfg: &Config, remote: i64) -> Result<bool, Stop> {
    let q = Queue::new(&cfg.url, Some(cfg.token.clone()));
    match q.json("POST", &format!("/runner/jobs/{remote}/renew"), None) {
        Ok(v) => Ok(v["cancel"].as_bool().unwrap_or(false)),
        Err(e) if matches!(refused(&e), Some(404 | 409)) => Err(Stop),
        // Network trouble: say "keep going"; a long outage ends with a 409 once reachable.
        Err(_) => Ok(false),
    }
}

/// Sends the log from byte `from` on; returns how far the queue now has it.
fn send_log(cfg: &Config, remote: i64, log: &Path, from: u64) -> Result<u64> {
    let mut f = match fs::File::open(log) {
        Ok(f) => f,
        Err(_) => return Ok(from),
    };
    let len = f.metadata()?.len();
    if len <= from {
        return Ok(from);
    }
    // At most 256 KB a request; the rest goes on the next pass.
    let take = (len - from).min(256 * 1024);
    f.seek(SeekFrom::Start(from))?;
    let mut buf = vec![0; take as usize];
    f.read_exact(&mut buf)?;
    let q = Queue::new(&cfg.url, Some(cfg.token.clone()));
    let (status, _) = q.send(
        "POST",
        &format!("/runner/jobs/{remote}/log"),
        Some(Body::Text(String::from_utf8_lossy(&buf).into_owned())),
    )?;
    if !(200..300).contains(&status) {
        bail!("the queue refused log for job {remote} ({status})");
    }
    Ok(from + take)
}

/// Whether the queue is done with the job: it took the end, or no longer counts it as ours.
fn report_end(cfg: &Config, remote: i64, job: Option<&crate::db::Job>, _home: &Path) -> bool {
    let (status, error, artifact) = match job {
        Some(j) => (
            j.status.as_str(),
            j.error.clone(),
            j.artifact.as_ref().map(|a| {
                let p = Path::new(a);
                json!({
                    "name": p.file_name().map(|n| n.to_string_lossy().into_owned()),
                    "size": fs::metadata(p).map(|m| m.len()).ok(),
                })
            }),
        ),
        None => ("failed", Some("the local job is gone".into()), None),
    };
    let mut body = json!({ "status": status, "error": error });
    if let Some(a) = artifact {
        body["artifact"] = a;
    }
    let q = Queue::new(&cfg.url, Some(cfg.token.clone()));
    match q.json("POST", &format!("/runner/jobs/{remote}/finish"), Some(body)) {
        Ok(_) => true,
        Err(e) if matches!(refused(&e), Some(404 | 409)) => true,
        Err(e) => {
            eprintln!("runner: couldn't report queue job {remote}, retrying: {e:#}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_jobs_last_log_is_retried_for_about_four_minutes() {
        let total: Duration = (1..=END_SEND_TRIES).map(end_backoff).sum();
        assert_eq!(end_backoff(1), Duration::from_secs(2));
        assert_eq!(end_backoff(END_SEND_TRIES), Duration::from_secs(60));
        assert_eq!(total, Duration::from_secs(242));
    }

    #[test]
    fn ssh_and_https_spellings_of_a_repo_agree() {
        for url in [
            "git@github.com:VincentVella/caliburr.git",
            "https://github.com/VincentVella/caliburr",
            "https://user@github.com/VincentVella/caliburr.git/",
            "ssh://git@GitHub.com/VincentVella/caliburr.git",
        ] {
            assert_eq!(
                normalize_remote(url),
                "github.com/vincentvella/caliburr",
                "{url}"
            );
        }
        assert_eq!(
            normalize_remote("ssh://git@host.example:2222/a/b.git"),
            "host.example:2222/a/b"
        );
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn only_commits_on_origins_branches_or_tags_are_built() {
        use crate::submit::tests::tempdir::Dir;
        let (origin, fork, mine, theirs) = (Dir::new(), Dir::new(), Dir::new(), Dir::new());
        sh(&origin.0, &["init", "-q", "--bare", "-b", "main"]);
        let o = origin.0.to_string_lossy().into_owned();
        sh(&mine.0, &["clone", "-q", &o, "."]);
        sh(&mine.0, &["commit", "-q", "--allow-empty", "-m", "one"]);
        sh(&mine.0, &["push", "-q", "origin", "HEAD:main"]);
        let pushed = sh(&mine.0, &["rev-parse", "HEAD"]);

        // A runner's checkout: a clone of origin.
        sh(&theirs.0, &["clone", "-q", &o, "."]);
        assert!(on_origin(&theirs.0, &pushed).is_ok());

        // A fork's commit, present in the runner's object store (as a fetch by id would leave it)
        // but on none of origin's refs: refused.
        sh(&fork.0, &["clone", "-q", &o, "."]);
        sh(&fork.0, &["commit", "-q", "--allow-empty", "-m", "evil"]);
        let evil = sh(&fork.0, &["rev-parse", "HEAD"]);
        let f = fork.0.to_string_lossy().into_owned();
        sh(&theirs.0, &["fetch", "-q", &f, "HEAD"]);
        let err = on_origin(&theirs.0, &evil).unwrap_err().to_string();
        assert!(
            err.contains("isn't on any of origin's branches or tags"),
            "{err}"
        );

        // Pushed as a tag: built.
        sh(&mine.0, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let tagged = sh(&mine.0, &["rev-parse", "HEAD"]);
        sh(&mine.0, &["tag", "v1.0.0"]);
        sh(&mine.0, &["push", "-q", "origin", "v1.0.0"]);
        assert!(on_origin(&theirs.0, &tagged).is_ok());

        // Not a full commit id: refused before anything runs.
        assert!(on_origin(&theirs.0, "HEAD").is_err());
        assert!(on_origin(&theirs.0, "--upload-pack=x").is_err());
    }

    #[test]
    fn a_macs_key_is_private_to_it_and_opens_what_was_sealed_for_it() {
        use std::os::unix::fs::PermissionsExt;
        let home = crate::submit::tests::tempdir::Dir::new();
        let first = public_key(&home.0).unwrap();
        assert!(first.starts_with("age1pq1"));
        assert_eq!(public_key(&home.0).unwrap(), first, "made once, then kept");
        let mode = fs::metadata(key_path(&home.0))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        let recipient: age::pq::Recipient = first.parse().unwrap();
        let sealed = age::encrypt(&recipient, b"the keystore").unwrap();
        assert_eq!(
            age::decrypt(&identity(&home.0).unwrap(), &sealed).unwrap(),
            b"the keystore"
        );
        let other = crate::submit::tests::tempdir::Dir::new();
        assert!(
            age::decrypt(&identity(&other.0).unwrap(), &sealed).is_err(),
            "another Mac's key can't open it"
        );
    }

    #[test]
    fn an_app_is_removed_by_its_key_or_its_repos_name() {
        let home = crate::submit::tests::tempdir::Dir::new();
        let (a, b) = (home.0.join("a"), home.0.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let saved = json!({ "github.com/x/caliburr": a, "github.com/x/helm": b });
        fs::write(apps_path(&home.0), saved.to_string()).unwrap();
        assert_eq!(
            remove_app(&home.0, "Caliburr").unwrap(),
            "github.com/x/caliburr"
        );
        assert_eq!(
            remove_app(&home.0, "github.com/X/helm").unwrap(),
            "github.com/x/helm"
        );
        assert!(remove_app(&home.0, "helm").is_err());
    }

    #[test]
    fn an_app_whose_folder_is_gone_is_not_this_macs() {
        let home = crate::submit::tests::tempdir::Dir::new();
        let here = home.0.join("here");
        fs::create_dir_all(&here).unwrap();
        let saved = json!({ "github.com/a/here": here, "github.com/a/gone": home.0.join("gone") });
        fs::write(apps_path(&home.0), saved.to_string()).unwrap();
        assert_eq!(
            apps(&home.0).into_keys().collect::<Vec<_>>(),
            ["github.com/a/here"]
        );
    }

    #[test]
    fn a_linked_worktree_is_told_apart_from_the_main_checkout() {
        let d = crate::submit::tests::tempdir::Dir::new();
        let main = d.0.join("main");
        let run = |dir: &Path, args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(dir)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{args:?}"
            );
        };
        fs::create_dir_all(&main).unwrap();
        run(&main, &["init", "-q", "-b", "main"]);
        run(
            &main,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ],
        );
        run(&main, &["worktree", "add", "-q", "../slot", "-b", "slot"]);
        assert!(!is_worktree(&main));
        assert!(is_worktree(&d.0.join("slot")));
        assert!(!is_worktree(&d.0), "not a repository at all");
    }

    #[test]
    fn only_app_folders_are_apps() {
        let d = crate::submit::tests::tempdir::Dir::new();
        assert!(!looks_like_app(&d.0));
        fs::write(d.0.join("eas.json"), "{}").unwrap();
        assert!(looks_like_app(&d.0));
    }

    #[test]
    fn keys_ignore_the_repos_case_but_keep_the_subfolders() {
        assert_eq!(
            normalize_key("github.com/VincentVella/Caliburr"),
            "github.com/vincentvella/caliburr"
        );
        assert_eq!(
            normalize_key("github.com/A/Mono#apps/Mobile"),
            "github.com/a/mono#apps/Mobile"
        );
        let home = crate::submit::tests::tempdir::Dir::new();
        let checkout = home.0.join("caliburr");
        fs::create_dir_all(&checkout).unwrap();
        let saved = json!({ "github.com/VincentVella/Caliburr": checkout });
        fs::write(apps_path(&home.0), saved.to_string()).unwrap();
        assert_eq!(apps(&home.0)["github.com/vincentvella/caliburr"], checkout);
    }

    #[test]
    fn a_build_needs_its_app_and_platform_and_upload_rights_to_submit() {
        let mut spec = BuildSpec {
            kind: "build".into(),
            app: "github.com/a/b".into(),
            git_ref: "v1".into(),
            commit: "abc".into(),
            platform: "ios".into(),
            profile: "production".into(),
            simulator: false,
            apk: false,
            release: false,
            submit: false,
            notes: None,
            notes_language: None,
            no_launch_test: false,
        };
        assert_eq!(needs(&spec)["caps"], json!(["app:github.com/a/b:ios"]));
        spec.submit = true;
        assert_eq!(
            needs(&spec)["caps"],
            json!(["app:github.com/a/b:ios", "upload:ios"])
        );
        let cmd = build_cmd(&spec, Path::new("/w/b")).unwrap();
        let s = cmd.join(" ");
        assert!(s.contains("run-build --platform ios --profile production --project /w/b --git-ref abc --submit"), "{s}");
    }
}
