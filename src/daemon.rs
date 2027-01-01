use crate::db::{Db, Job, Listing};
use crate::listing;
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::{Notify, broadcast},
};

pub struct Daemon {
    db: Mutex<Db>,
    limits: HashMap<String, usize>,
    default_limit: usize,
    notify: bool,
    /// None: only `launchbay prune` prunes.
    prune: Option<crate::prune::Policy>,
    token: String,
    home: PathBuf,
    port: u16,
    wake: Notify,
    /// Every job change, for /events subscribers.
    events: broadcast::Sender<Job>,
    /// Macs waiting to join this Mac's shared queue, as the queue last listed them.
    joins: Mutex<Value>,
}

impl Daemon {
    fn emit(&self, db: &Db, id: i64) {
        if let Ok(Some(j)) = db.get(id) {
            let _ = self.events.send(j); // Err only means nobody is listening
        }
    }
}
pub(crate) type S = Arc<Daemon>;
type ApiResult<T> = Result<T, (StatusCode, String)>;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn ise(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

pub async fn run(
    home: PathBuf,
    port: u16,
    limits: HashMap<String, usize>,
    default_limit: usize,
    notify: bool,
    prune: Option<crate::prune::Policy>,
) -> Result<()> {
    // Bind before touching the db so a second daemon can't "recover" the first one's jobs.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("port {port} is busy; is another launchbay daemon running?"))?;
    std::fs::create_dir_all(home.join("logs"))?;
    crate::update::link_cli();
    let db = Db::open(&home.join("launchbay.db"))?;
    let adopted = recover(&db, &home)?;
    if adopted.is_empty() {
        // Nothing is running now, so every leftover build workdir is garbage.
        let _ = std::fs::remove_dir_all(home.join("work"));
    }

    let d = Arc::new(Daemon {
        db: Mutex::new(db),
        limits,
        default_limit,
        notify,
        prune,
        token: crate::load_or_create_token(&home)?,
        home,
        port,
        wake: Notify::new(),
        events: broadcast::channel(256).0,
        joins: Mutex::new(Value::Array(Vec::new())),
    });
    for (id, pid) in adopted {
        eprintln!("job {id}: still running from the previous daemon (pid {pid}); watching it");
        tokio::spawn(watch_adopted(d.clone(), id, pid));
    }
    tokio::spawn(scheduler(d.clone()));
    tokio::spawn(tag_loop(d.clone()));
    tokio::spawn(crate::runner::run(d.clone()));
    tokio::spawn(crate::runner::watch_joins(d.clone()));
    tokio::spawn(crate::update::run(d.clone()));
    if let Some(policy) = d.prune {
        tokio::spawn(prune_loop(d.clone(), policy));
    }

    let app = Router::new()
        .route("/jobs", get(list).post(add))
        .route("/jobs/{id}", get(show))
        .route("/jobs/{id}/cancel", post(cancel))
        .route("/jobs/{id}/retry", post(retry))
        .route("/builds", post(builds))
        .route("/submits", post(submits))
        .route("/promotes", post(promotes))
        .route("/screenshots", post(screenshots))
        .route("/jobs/{id}/log", get(log))
        .route("/jobs/{id}/log/ws", get(log_ws))
        .route("/events", get(events_ws))
        .route("/listings", get(listings).post(save_listing))
        .route("/projects", get(projects))
        .route("/projects/hide", post(hide_project))
        .route("/listings/pull", post(pull_listing))
        .route("/listings/push", post(push_listing))
        .route(
            "/blobs",
            post(upload_blob).layer(DefaultBodyLimit::max(16 << 20)),
        )
        .route("/blobs/import", post(import_blob))
        .route("/blobs/{hash}", get(blob))
        .route("/icon", get(icon))
        .route("/prune", post(prune_handler))
        .route("/queue/joins", get(queue_joins))
        .route("/queue/approve", post(queue_approve))
        .route("/queue/sendable", get(queue_sendable))
        .route("/queue/runners", get(queue_runners))
        .route("/queue/send", post(queue_send))
        .route("/queue/runners/{name}/update", post(queue_update_runner))
        .route("/runner/status", get(runner_status))
        .route("/runner/readiness", get(runner_readiness))
        .route("/runner/join", post(runner_join))
        .route("/runner/clone", post(runner_clone))
        .route("/runner/adopt", post(runner_adopt))
        .route("/runner/github-login", post(runner_github_login))
        .route("/runner/import", post(runner_import))
        .route("/runner/pause", post(runner_pause))
        .route("/runner/install-tools", post(runner_install_tools))
        .route("/runner/queue", get(runner_queue))
        .route("/app/export", post(app_export))
        .layer(middleware::from_fn_with_state(d.clone(), auth))
        .with_state(d.clone());
    eprintln!(
        "launchbay daemon on http://127.0.0.1:{port} (limits {:?}, default {})",
        d.limits, d.default_limit
    );
    axum::serve(listener, app).await?;
    Ok(())
}

/// A macOS notification, so a finished build doesn't need the app open to be noticed.
fn notify(j: &Job) {
    let project = FsPath::new(&j.cwd)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = format!("{project}: job {} {}", j.id, j.status);
    if let Err(e) = notify_text(&title, &crate::display_cmd(&j.cmd)) {
        eprintln!("job {}: notification failed: {e}", j.id);
    }
}

pub(crate) fn notify_text(title: &str, body: &str) -> std::io::Result<()> {
    // Text goes in as argv, never spliced into the script, so job text can't inject AppleScript.
    let spawned = std::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
        ])
        .args([title, body])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Reap it off the runtime so it doesn't linger as a zombie.
    let mut c = spawned;
    drop(std::thread::spawn(move || c.wait()));
    Ok(())
}

/// Jobs left `running` by the previous daemon. Each runs under its own `launchbay supervise`,
/// which outlives the daemon: one still running is adopted (returned, to be watched until it
/// exits); one that ended meanwhile gets the result its supervisor recorded.
fn recover(db: &Db, home: &FsPath) -> Result<Vec<(i64, i32)>> {
    let mut adopted = Vec::new();
    for j in db.running()? {
        if let Some(pid) = j.pid.filter(|&pid| same_process(pid, "launchbay")) {
            adopted.push((j.id, pid));
            continue;
        }
        let path = crate::supervise::status_path(home, j.id);
        let (status, code, err) = result(crate::supervise::read(&path), j.cancel_requested);
        db.finish(j.id, status, code, err.as_deref(), now())?;
        let _ = std::fs::remove_file(path);
    }
    Ok(adopted)
}

/// A job's final status, exit code and error from how its command ended (`None`: unknown).
fn result(
    outcome: Option<crate::supervise::Outcome>,
    canceled: bool,
) -> (&'static str, Option<i32>, Option<String>) {
    match outcome {
        Some(o) if canceled => ("canceled", o.code, None),
        Some(o) if o.success() => ("succeeded", Some(0), None),
        Some(o) => (
            "failed",
            o.code,
            Some(match o.signal {
                Some(n) => format!("killed by signal {n}"),
                None => format!("exited with code {}", o.code.unwrap_or(-1)),
            }),
        ),
        None if canceled => ("canceled", None, None),
        None => (
            "failed",
            None,
            Some("the job's exit status was lost across a daemon restart".into()),
        ),
    }
}

/// Guards against pid reuse: only true if `pid` still leads its own group and runs `prog`.
// shortcut: compares executable basenames via `ps`; Linux truncates comm to 15 chars, so revisit for Linux hosts.
fn same_process(pid: i32, prog: &str) -> bool {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "pgid=,comm=", "-p", &pid.to_string()])
        .output()
    else {
        return false;
    };
    let out = String::from_utf8_lossy(&out.stdout);
    let Some((pgid, comm)) = out.trim().split_once(char::is_whitespace) else {
        return false;
    };
    pgid == pid.to_string() && FsPath::new(comm.trim()).file_name() == FsPath::new(prog).file_name()
}

fn first_entry(dir: &FsPath) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .next()
}

fn prune_now(d: &S, policy: crate::prune::Policy) -> Result<crate::prune::Summary> {
    let mut blobs = crate::prune::Summary::default();
    let ids = {
        let db = d.db.lock().unwrap();
        let ids = crate::prune::claim(&db, now(), policy)?;
        for &id in &ids {
            d.emit(&db, id); // the app drops "Submit to store" for a job whose artifact is gone
        }
        crate::prune::remove_unused_blobs(&d.home, &db.listing_images()?, &mut blobs);
        ids
    };
    let mut s = crate::prune::remove(&d.home, &ids);
    s.blobs = blobs.blobs;
    s.bytes += blobs.bytes;
    Ok(s)
}

/// At start, then every 5 minutes: new tags that `launchbay tags watch` patterns match get a build.
async fn tag_loop(d: S) {
    loop {
        let d2 = d.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::tags::poll(&d2.home, |w, tag| {
                queue_builds(
                    &d2,
                    NewBuild {
                        platform: w.platform.clone(),
                        profile: Some(w.profile.clone()),
                        project: w.project.clone(),
                        simulator: false,
                        apk: false,
                        submit: w.submit,
                        notes: None,
                        notes_language: None,
                        at: None,
                        git_ref: Some(tag.to_string()),
                        release: w.release,
                        no_launch_test: false,
                    },
                )
                .map(|_| ())
                .map_err(|(_, msg)| anyhow::anyhow!(msg))
            })
        })
        .await;
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

/// At start, then every 6 hours.
async fn prune_loop(d: S, policy: crate::prune::Policy) {
    loop {
        let d2 = d.clone();
        match tokio::task::spawn_blocking(move || prune_now(&d2, policy)).await {
            Ok(Ok(s)) if s.jobs + s.blobs > 0 => eprintln!(
                "pruned {} jobs' files and {} unused listing images, {} bytes",
                s.jobs, s.blobs, s.bytes
            ),
            Ok(Err(e)) => eprintln!("prune: {e:#}"),
            _ => {}
        }
        tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
    }
}

/// `POST /prune {days, keep}`: prune now, with the given policy.
async fn prune_handler(
    State(d): State<S>,
    Json(policy): Json<crate::prune::Policy>,
) -> ApiResult<Json<crate::prune::Summary>> {
    tokio::task::spawn_blocking(move || prune_now(&d, policy))
        .await
        .map_err(ise)?
        .map(Json)
        .map_err(ise)
}

async fn scheduler(d: S) {
    loop {
        if let Err(e) = tick(&d) {
            eprintln!("scheduler: {e:#}");
        }
        tokio::select! {
            _ = d.wake.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// Starts every due job whose lane has a free slot. Holds the db lock throughout so
/// claims are atomic with respect to cancel and other ticks.
fn tick(d: &S) -> Result<()> {
    let db = d.db.lock().unwrap();
    let mut busy: HashMap<String, usize> = HashMap::new();
    for j in db.running()? {
        *busy.entry(j.lane).or_default() += 1;
    }
    for j in db.due(now())? {
        let limit = d.limits.get(&j.lane).copied().unwrap_or(d.default_limit);
        let n = busy.entry(j.lane.clone()).or_default();
        if *n >= limit {
            continue;
        }
        match spawn(d, &j) {
            Ok(pid) => {
                db.mark_running(j.id, pid, now())?;
                *n += 1;
            }
            Err(e) => db.finish(j.id, "failed", None, Some(&format!("{e:#}")), now())?,
        }
        d.emit(&db, j.id);
    }
    Ok(())
}

fn spawn(d: &S, j: &Job) -> Result<i32> {
    let log = std::fs::File::create(d.home.join("logs").join(format!("{}.log", j.id)))?;
    let status = crate::supervise::status_path(&d.home, j.id);
    let _ = std::fs::remove_file(&status);
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .arg("supervise")
        .arg("--status")
        .arg(&status)
        .arg("--")
        .args(&j.cmd)
        .current_dir(&j.cwd)
        .env("LAUNCHBAY_JOB_ID", j.id.to_string())
        .env("LAUNCHBAY_HOME", &d.home)
        .env("LAUNCHBAY_PORT", d.port.to_string())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .with_context(|| format!("could not start {:?}", j.cmd[0]))?;
    let pid = child.id().context("child exited before reporting a pid")? as i32;

    let (d, id) = (d.clone(), j.id);
    tokio::spawn(async move {
        // The supervisor's file says how the command ended; its own status is the fallback for
        // a supervisor that was killed outright (a cancel's SIGKILL).
        let own = child.wait().await.ok().map(crate::supervise::Outcome::of);
        let outcome = crate::supervise::read(&status).or(own);
        finish_job(&d, id, outcome);
    });
    Ok(pid)
}

/// Watches a job started by a previous daemon until its supervisor exits.
async fn watch_adopted(d: S, id: i64, pid: i32) {
    // Not our child, so it can't be waited on; launchd reaps it, and kill(pid, 0) fails once it's gone.
    while unsafe { libc::kill(pid, 0) } == 0 {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let outcome = crate::supervise::read(&crate::supervise::status_path(&d.home, id));
    finish_job(&d, id, outcome);
}

fn finish_job(d: &S, id: i64, outcome: Option<crate::supervise::Outcome>) {
    {
        let db = d.db.lock().unwrap();
        let canceled = db
            .get(id)
            .ok()
            .flatten()
            .is_some_and(|j| j.cancel_requested);
        let (status, code, err) = result(outcome, canceled);
        if let Err(e) = db.finish(id, status, code, err.as_deref(), now()) {
            eprintln!("job {id}: could not record result: {e:#}");
        }
        let _ = std::fs::remove_file(crate::supervise::status_path(&d.home, id));
        if let Some(a) = first_entry(&d.home.join("artifacts").join(id.to_string())) {
            let _ = db.set_artifact(id, &a.to_string_lossy());
        }
        d.emit(&db, id);
        if d.notify
            && status != "canceled"
            && let Ok(Some(j)) = db.get(id)
        {
            notify(&j);
        }
    }
    d.wake.notify_one();
}

async fn auth(State(d): State<S>, req: Request, next: Next) -> Result<Response, StatusCode> {
    // ?token= too, because a WebSocket client (React Native's included) can't always set headers.
    let from_query = req
        .uri()
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=")));
    let presented = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .or(from_query);
    match presented {
        Some(t) if ct_eq(t.as_bytes(), d.token.as_bytes()) => Ok(next.run(req).await),
        _ => Err(StatusCode::UNAUTHORIZED),
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Deserialize)]
struct ListQuery {
    limit: Option<usize>,
}

async fn list(State(d): State<S>, Query(q): Query<ListQuery>) -> ApiResult<Json<Vec<Job>>> {
    Ok(Json(
        d.db.lock()
            .unwrap()
            .list(q.limit.unwrap_or(50))
            .map_err(ise)?,
    ))
}

#[derive(Deserialize)]
struct NewJob {
    lane: String,
    cmd: Vec<String>,
    cwd: String,
    scheduled_at: Option<i64>,
}

async fn add(State(d): State<S>, Json(j): Json<NewJob>) -> ApiResult<Json<Job>> {
    if j.cmd.is_empty() || j.cmd[0].is_empty() {
        return Err((StatusCode::BAD_REQUEST, "cmd is empty".into()));
    }
    if !FsPath::new(&j.cwd).is_dir() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("cwd {:?} is not a directory", j.cwd),
        ));
    }
    Ok(Json(insert_job(
        &d,
        &j.lane,
        &j.cmd,
        &j.cwd,
        j.scheduled_at,
    )?))
}

// ---- for runner mode (crate::runner), which runs a shared queue's jobs as local ones ----

// ---- the runner app's endpoints: a build Mac set up and watched without the terminal ----

/// Runs blocking work (git, the queue, the keychain) off the runtime; errors become 400s.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(ise)?
        .map_err(|e| bad(format!("{e:#}")))
}

/// On a queue or not, a join under way, paused, and the shared jobs this Mac is running.
async fn runner_status(State(d): State<S>) -> ApiResult<Json<Value>> {
    let cfg = crate::runner::config(&d.home);
    let building: Vec<Value> = d
        .with_db(|db| db.unreported_remote())
        .map_err(ise)?
        .into_iter()
        .filter_map(|(local, remote, _)| {
            let j = d.job(local)?;
            Some(json!({ "remote": remote, "job": j }))
        })
        .collect();
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "queue": cfg.map(|c| json!({ "url": c.url, "name": c.name, "kind": c.kind })),
        "joining": crate::runner::joining(),
        "paused": crate::runner::paused(&d.home),
        "building": building,
        "update": crate::update::state(),
    })))
}

async fn runner_readiness(State(d): State<S>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    blocking(move || crate::runner::readiness(&home))
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct RunnerJoin {
    url: String,
    name: String,
}

/// Starts joining; the code comes back at once, and /runner/status follows the approval.
async fn runner_join(State(d): State<S>, Json(j): Json<RunnerJoin>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    // The apps this Mac has built, for the queue's list, once it's in.
    let projects: Vec<PathBuf> = d
        .with_db(|db| db.projects())
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let code = blocking(move || {
        let h2 = home.clone();
        crate::runner::start_join(&home, &j.url, &j.name, move || {
            let mut all = projects;
            all.extend(crate::runner::apps(&h2).into_values());
            let _ = crate::runner::register_apps(&h2, &all);
        })
    })
    .await?;
    Ok(Json(json!({ "code": code })))
}

#[derive(Deserialize)]
struct RunnerClone {
    key: String,
}

async fn runner_clone(State(d): State<S>, Json(c): Json<RunnerClone>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let path = blocking(move || crate::runner::clone_app(&home, &c.key)).await?;
    Ok(Json(json!({ "path": path })))
}

/// Signs this Mac in to GitHub from the runner app: the one-time code to enter at the URL.
async fn runner_github_login() -> ApiResult<Json<Value>> {
    let login = blocking(crate::github::start_login).await?;
    Ok(Json(json!(login)))
}

/// "Build it here": a checkout of a suggested app, found on this Mac.
async fn runner_adopt(State(d): State<S>, Json(c): Json<RunnerClone>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let path = blocking(move || crate::runner::adopt_app(&home, &c.key)).await?;
    Ok(Json(json!({ "path": path })))
}

#[derive(Deserialize)]
struct RunnerImport {
    path: String,
    passphrase: String,
}

/// Puts an exported app file in place; with store keys, restarts the daemon so builds see them.
async fn runner_import(State(d): State<S>, Json(i): Json<RunnerImport>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let (app, done) = blocking(move || {
        let data = std::fs::read(&i.path).with_context(|| i.path.clone())?;
        let bundle = crate::transfer::open(&data, &i.passphrase)?;
        let project = crate::runner::apps(&home)
            .remove(&crate::runner::normalize_key(&bundle.app))
            .or_else(|| {
                crate::runner::find_checkouts(
                    &crate::runner::search_dirs(),
                    std::slice::from_ref(&bundle.app),
                )
                .remove(&bundle.app)
            })
            .with_context(|| {
                format!("no checkout of {} on this Mac; clone it first", bundle.app)
            })?;
        let user = PathBuf::from(std::env::var("HOME").context("HOME is not set")?);
        let done = crate::transfer::install(&home, &user, &project, &bundle, false)?;
        crate::runner::add_app(&home, &project)?;
        Ok((bundle.app, done))
    })
    .await?;
    let restart = !done.store.is_empty();
    if restart {
        // After answering: launchd restarts the daemon, which reads ~/.launchbay/env at start.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            let _ = crate::service::restart();
        });
    }
    Ok(Json(json!({
        "app": app,
        "files": done.files,
        "secrets": done.secrets,
        "store": done.store,
        "restarting": restart,
    })))
}

/// Installs the build tools this Mac lacks with Homebrew, as a job whose log the app can show.
async fn runner_install_tools(State(d): State<S>) -> ApiResult<Json<Value>> {
    let cmd = blocking(crate::runner::install_tools_cmd).await?;
    let Some(cmd) = cmd else {
        return Ok(Json(json!({ "job": null })));
    };
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let job = insert_job(&d, "setup", &cmd, &home, None)?;
    Ok(Json(json!({ "job": job.id })))
}

#[derive(Deserialize)]
struct RunnerPause {
    paused: bool,
}

async fn runner_pause(State(d): State<S>, Json(p): Json<RunnerPause>) -> ApiResult<Json<Value>> {
    crate::runner::set_paused(&d.home, p.paused).map_err(ise)?;
    Ok(Json(json!({ "paused": p.paused })))
}

async fn runner_queue(State(d): State<S>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let slots: std::collections::BTreeMap<String, usize> = ["ios", "android"]
        .iter()
        .map(|l| (l.to_string(), d.limit(l)))
        .collect();
    blocking(move || crate::runner::queue_view(&home, slots))
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct AppExport {
    project: String,
}

/// From the app: writes one app's signing files, secrets and store keys to the Desktop as one
/// encrypted file, for a build Mac's Launchbay Runner; the passphrase comes back once.
async fn app_export(State(d): State<S>, Json(e): Json<AppExport>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    blocking(move || {
        let project = PathBuf::from(&e.project);
        // The daemon's own environment is what it uploads with.
        let env: std::collections::BTreeMap<String, String> = std::env::vars()
            .filter(|(k, _)| k.starts_with("LAUNCHBAY_"))
            .collect();
        let bundle = crate::transfer::collect(&home, &project, true, &env)?;
        let name = project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "app".into());
        let out = PathBuf::from(std::env::var("HOME").context("HOME is not set")?)
            .join("Desktop")
            .join(format!("{name}.launchbay"));
        let pass = crate::transfer::passphrase()?;
        crate::transfer::save_sealed(&out, &crate::transfer::seal(&bundle, &pass)?)?;
        Ok(json!({
            "path": out,
            "passphrase": pass,
            "files": bundle.files.len(),
            "secrets": bundle.secrets.len(),
            "store": bundle.store.is_some(),
        }))
    })
    .await
    .map(Json)
}

/// The build Macs on this Mac's queue: name, version, online, and the apps each can build.
async fn queue_runners(State(d): State<S>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let v = blocking(move || {
        let (_, q) = crate::runner::Queue::open(&home)?;
        let runners = q.json("GET", "/runners", None)?;
        Ok(json!(
            runners
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| json!({
                    "name": r["name"],
                    "version": r["version"],
                    "online": r["online"],
                    "caps": r["caps"],
                    "can_receive": r["pubkey"].is_string(),
                }))
                .collect::<Vec<_>>()
        ))
    })
    .await?;
    Ok(Json(v))
}

/// Asks a build Mac to look for a newer Launchbay now; see `runner update`.
async fn queue_update_runner(
    State(d): State<S>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let asked = name.clone();
    blocking(move || crate::runner::request_update(&home, &asked)).await?;
    Ok(Json(json!({ "requested": name })))
}

#[derive(Deserialize)]
struct SendKeys {
    name: String,
    send: Vec<String>,
}

/// Sends the ticked apps' keys to a build Mac already on the queue, encrypted for it alone.
async fn queue_send(State(d): State<S>, Json(s): Json<SendKeys>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let sent = blocking(move || {
        let env: std::collections::BTreeMap<String, String> = std::env::vars()
            .filter(|(k, _)| k.starts_with("LAUNCHBAY_"))
            .collect();
        let send: Vec<PathBuf> = s.send.iter().map(PathBuf::from).collect();
        crate::runner::send_keys(&home, &s.name, &send, &env)
    })
    .await?;
    Ok(Json(json!({ "sent": sent })))
}

/// The apps whose keys this Mac could send a joining Mac: the apps it has built.
async fn queue_sendable(State(d): State<S>) -> ApiResult<Json<Value>> {
    let mut projects = d.with_db(|db| db.projects()).map_err(ise)?;
    // One per app, named after its repo (a worktree's folder is "slot-1"). The main checkout
    // wins over a worktree: keystores and credentials.json are git-ignored, so a worktree
    // usually has none to send. Otherwise the most recent checkout first (a stable sort).
    projects.sort_by_key(|p| crate::runner::is_worktree(FsPath::new(p)));
    let mut seen = std::collections::HashSet::new();
    let apps: Vec<Value> = projects
        .into_iter()
        .filter(|p| crate::runner::looks_like_app(FsPath::new(p)))
        .filter_map(|p| {
            let key = crate::runner::app_key(FsPath::new(&p)).ok()?;
            let name = key.rsplit(['/', '#']).next().unwrap_or(&key).to_string();
            seen.insert(key)
                .then(|| json!({ "project": p, "name": name }))
        })
        .collect();
    Ok(Json(json!(apps)))
}

/// Macs asking to join this Mac's shared queue, each with the code it shows.
async fn queue_joins(State(d): State<S>) -> Json<Value> {
    Json(d.joins.lock().unwrap().clone())
}

#[derive(Deserialize)]
struct Approve {
    code: String,
    /// Apps (their folders) whose keys to send the Mac, encrypted for it alone. Empty: none.
    #[serde(default)]
    send: Vec<String>,
}

/// Lets a Mac in, from the app's banner: the code the joining Mac shows, and the apps whose keys
/// the person ticked.
async fn queue_approve(State(d): State<S>, Json(a): Json<Approve>) -> ApiResult<Json<Value>> {
    let home = d.home.clone();
    let v = blocking(move || {
        let env: std::collections::BTreeMap<String, String> = std::env::vars()
            .filter(|(k, _)| k.starts_with("LAUNCHBAY_"))
            .collect();
        let send: Vec<PathBuf> = a.send.iter().map(PathBuf::from).collect();
        crate::runner::approve_and_send(&home, &a.code, &send, &env)
    })
    .await?;
    crate::runner::refresh_joins(&d).await;
    Ok(Json(v))
}

impl Daemon {
    pub(crate) fn home(&self) -> &FsPath {
        &self.home
    }

    pub(crate) fn limit(&self, lane: &str) -> usize {
        self.limits.get(lane).copied().unwrap_or(self.default_limit)
    }

    /// Whether a job put on `lane` now would start at once rather than wait its turn.
    pub(crate) fn lane_has_room(&self, lane: &str) -> bool {
        let active = self
            .db
            .lock()
            .unwrap()
            .active_on(lane)
            .unwrap_or(usize::MAX);
        active < self.limit(lane)
    }

    pub(crate) fn set_joins(&self, joins: Value) {
        *self.joins.lock().unwrap() = joins;
    }

    pub(crate) fn notifies(&self) -> bool {
        self.notify
    }

    pub(crate) fn job(&self, id: i64) -> Option<Job> {
        self.db.lock().unwrap().get(id).ok().flatten()
    }

    pub(crate) fn with_db<T>(&self, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        f(&self.db.lock().unwrap())
    }
}

/// Queues a local job for a claimed shared one, linked to it so a restart can pick it up again.
pub(crate) fn queue_remote(
    d: &S,
    lane: &str,
    cmd: &[String],
    cwd: &str,
    remote_id: i64,
) -> Result<Job> {
    let job = {
        let db = d.db.lock().unwrap();
        let job = db.insert(lane, cmd, cwd, None, now())?;
        db.add_remote(job.id, remote_id)?;
        job
    };
    let _ = d.events.send(job.clone());
    d.wake.notify_one();
    Ok(job)
}

/// Queues a job, tells /events subscribers and wakes the scheduler.
fn insert_job(d: &S, lane: &str, cmd: &[String], cwd: &str, at: Option<i64>) -> ApiResult<Job> {
    let job = {
        let db = d.db.lock().unwrap();
        // Using an app again brings it back to the app's picker.
        db.set_hidden(cwd, false).map_err(ise)?;
        db.insert(lane, cmd, cwd, at, now()).map_err(ise)?
    };
    let _ = d.events.send(job.clone());
    d.wake.notify_one();
    Ok(job)
}

fn bad(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, e.to_string())
}

fn parse_at(at: Option<&str>) -> ApiResult<Option<i64>> {
    at.filter(|s| !s.trim().is_empty())
        .map(|s| crate::parse_at(s.trim(), chrono::Local::now()))
        .transpose()
        .map_err(|e| bad(format!("{e:#}")))
}

fn exe() -> ApiResult<String> {
    Ok(std::env::current_exe()
        .map_err(ise)?
        .to_string_lossy()
        .into_owned())
}

#[derive(Deserialize)]
struct NewBuild {
    platform: String,
    profile: Option<String>,
    project: String,
    #[serde(default)]
    simulator: bool,
    #[serde(default)]
    apk: bool,
    #[serde(default)]
    submit: bool,
    /// Release notes for the upload `submit` queues, in `notes_language` (en-US by default).
    notes: Option<String>,
    notes_language: Option<String>,
    at: Option<String>,
    /// Build this tag, branch or commit instead of the working tree.
    git_ref: Option<String>,
    /// Build only if the native layer changed, else publish an OTA update.
    #[serde(default)]
    release: bool,
    /// Upload without launching the build first.
    #[serde(default)]
    no_launch_test: bool,
}

/// Queues one build job per platform, each on its platform's lane. Profiles are checked here so
/// a typo fails now rather than minutes into the job.
async fn builds(State(d): State<S>, Json(b): Json<NewBuild>) -> ApiResult<Json<Vec<Job>>> {
    queue_builds(&d, b).map(Json)
}

fn queue_builds(d: &S, b: NewBuild) -> ApiResult<Vec<Job>> {
    let profile = b.profile.unwrap_or_else(|| "production".into());
    let project = std::fs::canonicalize(&b.project)
        .map_err(|e| bad(format!("project {:?}: {e}", b.project)))?;
    let platforms: &[&str] = match b.platform.as_str() {
        "all" => &["ios", "android"],
        "ios" => &["ios"],
        "android" => &["android"],
        p => {
            return Err(bad(format!(
                "platform must be ios, android or all, not {p:?}"
            )));
        }
    };
    crate::build::load_profile(&project, &profile).map_err(|e| bad(format!("{e:#}")))?;
    if b.submit {
        crate::build::load_section(&project, "submit", &profile)
            .map_err(|e| bad(format!("{e:#}")))?;
        if b.simulator && b.platform != "android" {
            return Err(bad("can't submit a simulator build"));
        }
    }
    let notes = notes_args(b.notes, b.notes_language)?;
    if !notes.is_empty() && !b.submit {
        return Err(bad("release notes are for the upload; add --submit"));
    }
    if let Some(r) = &b.git_ref {
        crate::build::resolve_ref(&project, r).map_err(|e| bad(format!("{e:#}")))?;
    }
    if b.release && b.simulator {
        return Err(bad("a release is for devices, not the simulator"));
    }
    let at = parse_at(b.at.as_deref())?;
    let (exe, project) = (exe()?, project.to_string_lossy().into_owned());
    let mut jobs = Vec::new();
    for p in platforms {
        let mut cmd = vec![
            exe.clone(),
            "run-build".into(),
            "--platform".into(),
            p.to_string(),
        ];
        cmd.extend([
            "--profile".into(),
            profile.clone(),
            "--project".into(),
            project.clone(),
        ]);
        if b.simulator && *p == "ios" {
            cmd.push("--simulator".into());
        }
        if b.apk && *p == "android" {
            cmd.push("--apk".into());
        }
        if b.submit {
            cmd.push("--submit".into());
            cmd.extend(notes.iter().cloned());
            if b.no_launch_test {
                cmd.push("--no-launch-test".into());
            }
        }
        if let Some(r) = &b.git_ref {
            cmd.extend(["--git-ref".into(), r.clone()]);
        }
        if b.release {
            cmd.push("--release".into());
        }
        jobs.push(insert_job(d, p, &cmd, &project, at)?);
    }
    Ok(jobs)
}

#[derive(Deserialize)]
struct NewSubmit {
    /// Upload this build job's artifact...
    job: Option<i64>,
    /// ...or this file.
    path: Option<String>,
    profile: Option<String>,
    /// Defaults to the build job's project.
    project: Option<String>,
    at: Option<String>,
    /// Release notes for the upload, in `notes_language` (en-US by default).
    notes: Option<String>,
    notes_language: Option<String>,
    /// Upload without launching the build first.
    #[serde(default)]
    no_launch_test: bool,
    /// The build's profile and ref when `path` is its artifact (a build job's own --submit), for
    /// iOS's launch test; a `job` supplies them itself.
    build_profile: Option<String>,
    build_ref: Option<String>,
}

/// `--notes <text> --notes-language <lang>` for an upload, or nothing when there are no notes.
fn notes_args(notes: Option<String>, lang: Option<String>) -> ApiResult<Vec<String>> {
    let Some(notes) = notes.filter(|n| !n.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let lang = lang.unwrap_or_else(|| "en-US".into());
    if !lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || lang.is_empty() {
        return Err(bad(format!("{lang:?} is not a language code")));
    }
    Ok(vec![
        "--notes".into(),
        notes,
        "--notes-language".into(),
        lang,
    ])
}

/// Queues a store upload on the artifact's platform's submit lane.
async fn submits(State(d): State<S>, Json(s): Json<NewSubmit>) -> ApiResult<Json<Job>> {
    let (mut build_profile, mut build_ref) = (s.build_profile, s.build_ref);
    let (path, job_project) = match (s.job, s.path) {
        (Some(id), _) => {
            let j = find(&d, id)?;
            let artifact = j.artifact.filter(|_| j.status == "succeeded");
            let artifact = artifact
                .ok_or_else(|| bad(format!("job {id} has no artifact (status {})", j.status)))?;
            if j.cmd.get(1).map(String::as_str) == Some("run-build") {
                build_profile = flag(&j.cmd, "--profile");
                build_ref = flag(&j.cmd, "--git-ref");
            }
            (PathBuf::from(artifact), Some(j.cwd))
        }
        (None, Some(p)) => (PathBuf::from(p), None),
        (None, None) => return Err(bad("give a job or a path")),
    };
    let project = s
        .project
        .or(job_project)
        .ok_or_else(|| bad("project is required with a path"))?;
    let profile = s.profile.unwrap_or_else(|| "production".into());
    if !path.is_file() && !path.is_dir() {
        return Err(bad(format!("{} does not exist", path.display())));
    }
    let platform = crate::submit::platform_of(&path).map_err(|e| bad(format!("{e:#}")))?;
    crate::build::load_section(FsPath::new(&project), "submit", &profile)
        .map_err(|e| bad(format!("{e:#}")))?;
    let at = parse_at(s.at.as_deref())?;
    let mut cmd = vec![
        exe()?,
        "run-submit".into(),
        "--path".into(),
        path.to_string_lossy().into(),
        "--profile".into(),
        profile,
        "--project".into(),
        project.clone(),
    ];
    cmd.extend(notes_args(s.notes, s.notes_language)?);
    if s.no_launch_test {
        cmd.push("--no-launch-test".into());
    } else if let Some(p) = build_profile {
        cmd.extend(["--build-profile".into(), p]);
        if let Some(r) = build_ref {
            cmd.extend(["--build-ref".into(), r]);
        }
    }
    Ok(Json(insert_job(
        &d,
        &format!("{platform}-submit"),
        &cmd,
        &project,
        at,
    )?))
}

/// The value after `name` in a job's command.
fn flag(cmd: &[String], name: &str) -> Option<String> {
    cmd.iter()
        .position(|a| a == name)
        .and_then(|i| cmd.get(i + 1))
        .cloned()
}

#[derive(Deserialize)]
struct NewPromote {
    #[serde(flatten)]
    args: crate::submit::PromoteArgs,
    at: Option<String>,
}

/// Queues a promote (Play track move, or iOS App Review) on the platform's submit lane, checked
/// up front like the CLI's, so a bad track or profile fails now.
async fn promotes(State(d): State<S>, Json(p): Json<NewPromote>) -> ApiResult<Json<Job>> {
    let mut a = p.args;
    let project = a
        .project
        .as_ref()
        .ok_or_else(|| bad("project is required"))?
        .to_string_lossy()
        .into_owned();
    let project = canonical(&project)?;
    a.project = Some(PathBuf::from(&project));
    a.check().map_err(|e| bad(format!("{e:#}")))?;
    let profile = crate::build::load_section(FsPath::new(&project), "submit", &a.profile)
        .map_err(|e| bad(format!("{e:#}")))?;
    if a.platform == "ios" {
        // A key without App Manager fails at the first change; say so now. A probe that can't
        // run (no credentials, offline) leaves it to the job, which explains.
        let dir = PathBuf::from(&project);
        let can = tokio::task::spawn_blocking(move || {
            crate::submit::Asc::connect(&dir, &profile["ios"], crate::submit::ASC_API)
                .and_then(|asc| crate::submit::asc_can_manage(&asc))
        })
        .await
        .map_err(ise)?;
        if let Ok(Some(false)) = can {
            return Err(bad(crate::submit::CANT_MANAGE));
        }
    }
    let at = parse_at(p.at.as_deref())?;
    let mut cmd = vec![exe()?, "run-promote".into()];
    cmd.extend(a.to_args());
    Ok(Json(insert_job(
        &d,
        &format!("{}-submit", a.platform),
        &cmd,
        &project,
        at,
    )?))
}

#[derive(Deserialize)]
struct NewScreenshots {
    project: String,
    /// ios, android or all
    platform: String,
    locale: Option<String>,
    at: Option<String>,
}

/// Queues a screenshot job per platform on its build lane (it builds, then drives a simulator).
/// launchbay.json and the build profile are checked here, so a typo fails now.
async fn screenshots(
    State(d): State<S>,
    Json(s): Json<NewScreenshots>,
) -> ApiResult<Json<Vec<Job>>> {
    let project = canonical(&s.project)?;
    let platforms: &[&str] = match s.platform.as_str() {
        "all" => &["ios", "android"],
        "ios" => &["ios"],
        "android" => &["android"],
        p => {
            return Err(bad(format!(
                "platform must be ios, android or all, not {p:?}"
            )));
        }
    };
    let cfg =
        crate::screenshots::load(FsPath::new(&project), None).map_err(|e| bad(format!("{e:#}")))?;
    let platforms: Vec<&str> = platforms
        .iter()
        .copied()
        .filter(|p| !cfg.sets(p).is_empty())
        .collect();
    if platforms.is_empty() {
        return Err(bad(format!(
            "launchbay.json has no {} screenshot sets",
            s.platform
        )));
    }
    crate::build::load_profile(FsPath::new(&project), &cfg.profile)
        .map_err(|e| bad(format!("{e:#}")))?;
    let locale = s.locale.unwrap_or_else(|| "en-US".into());
    if locale.is_empty()
        || !locale
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(bad(format!("{locale:?} is not a locale")));
    }
    let at = parse_at(s.at.as_deref())?;
    let exe = exe()?;
    let mut jobs = Vec::new();
    for p in platforms {
        let cmd = [
            exe.clone(),
            "run-screenshots".into(),
            "--platform".into(),
            p.into(),
            "--project".into(),
            project.clone(),
            "--locale".into(),
            locale.clone(),
        ];
        jobs.push(insert_job(&d, p, &cmd, &project, at)?);
    }
    Ok(Json(jobs))
}

fn canonical(project: &str) -> ApiResult<String> {
    std::fs::canonicalize(project)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| bad(format!("project {project:?}: {e}")))
}

#[derive(Deserialize)]
struct AppQuery {
    project: String,
    platform: String,
}

/// Apps with jobs or listings whose folders still exist, most recently used first, minus the ones
/// hidden with `/projects/hide`. Jobs of a gone folder stay in the job list.
async fn projects(State(d): State<S>) -> ApiResult<Json<Vec<String>>> {
    let all = d.db.lock().unwrap().projects().map_err(ise)?;
    Ok(Json(one_per_app(all)))
}

/// Apps, once each, in the order given: a worktree counts as its repo's main checkout, and a
/// folder that isn't an app (a job can run anywhere) or no longer exists is left out.
fn one_per_app(paths: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|p| FsPath::new(p).is_dir())
        .map(|p| crate::runner::main_checkout(FsPath::new(&p)))
        .filter(|p| crate::runner::looks_like_app(p))
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

#[derive(Deserialize)]
struct HideProject {
    project: String,
}

/// Takes an app out of `/projects` until it gets a new job. Nothing else about it changes.
async fn hide_project(State(d): State<S>, Json(h): Json<HideProject>) -> ApiResult<Json<Value>> {
    d.db.lock()
        .unwrap()
        .set_hidden(&h.project, true)
        .map_err(ise)?;
    Ok(Json(serde_json::json!({ "hidden": h.project })))
}

/// An app's listing snapshots on one platform, newest first.
async fn listings(State(d): State<S>, Query(q): Query<AppQuery>) -> ApiResult<Json<Vec<Listing>>> {
    let project = canonical(&q.project)?;
    let app = crate::runner::main_checkout(FsPath::new(&project));
    let db = d.db.lock().unwrap();
    // Snapshots saved from any checkout of the app (its worktrees too), newest first.
    let mut all = Vec::new();
    for p in db.listing_projects().map_err(ise)? {
        if p == project || crate::runner::main_checkout(FsPath::new(&p)) == app {
            all.extend(db.listings(&p, &q.platform, 500).map_err(ise)?);
        }
    }
    all.sort_by_key(|l| std::cmp::Reverse(l.id));
    all.truncate(500);
    Ok(Json(all))
}

#[derive(Deserialize)]
struct NewListing {
    project: String,
    platform: String,
    locale: String,
    fields: BTreeMap<String, String>,
    #[serde(default)]
    images: BTreeMap<String, String>,
}

/// Saves an edit as a new snapshot. Only the platform's own fields and images, and only images
/// already in the blob store, so a push can't be handed something the store would choke on.
async fn save_listing(State(d): State<S>, Json(l): Json<NewListing>) -> ApiResult<Json<Listing>> {
    let fields = listing::fields(&l.platform).ok_or_else(|| {
        bad(format!(
            "platform must be ios or android, not {:?}",
            l.platform
        ))
    })?;
    let locale_ok = !l.locale.is_empty()
        && l.locale.len() <= 16
        && l.locale
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !locale_ok {
        return Err(bad(format!("{:?} is not a locale", l.locale)));
    }
    if let Some(k) = l.fields.keys().find(|k| !fields.contains(&k.as_str())) {
        return Err(bad(format!("{} listings have no field {k:?}", l.platform)));
    }
    for (kind, hash) in &l.images {
        // iOS keeps the pulled icon for display; it is never pushed.
        let shown = l.platform == "ios" && kind == "icon";
        if !shown && !listing::editable_image(&l.platform, kind) {
            return Err(bad(format!(
                "{} listings have no image {kind:?}",
                l.platform
            )));
        }
        if listing::blob_path(&d.home, hash).is_none() {
            return Err(bad(format!("no uploaded image {hash}")));
        }
    }
    let project = canonical(&l.project)?;
    Ok(Json(
        d.db.lock()
            .unwrap()
            .insert_listing(
                &project,
                &l.platform,
                &l.locale,
                "edited",
                &l.fields,
                &l.images,
                None,
                now(),
            )
            .map_err(ise)?,
    ))
}

#[derive(Deserialize)]
struct ListingJob {
    project: String,
    platform: String,
    profile: Option<String>,
    /// Edited snapshots to push.
    #[serde(default)]
    ids: Vec<i64>,
    at: Option<String>,
}

async fn pull_listing(State(d): State<S>, Json(j): Json<ListingJob>) -> ApiResult<Json<Job>> {
    listing_job(&d, j, false)
}

async fn push_listing(State(d): State<S>, Json(j): Json<ListingJob>) -> ApiResult<Json<Job>> {
    listing_job(&d, j, true)
}

/// Queues a pull or push on the platform's submit lane, so it never races an upload.
fn listing_job(d: &S, j: ListingJob, push: bool) -> ApiResult<Json<Job>> {
    if listing::fields(&j.platform).is_none() {
        return Err(bad(format!(
            "platform must be ios or android, not {:?}",
            j.platform
        )));
    }
    let project = canonical(&j.project)?;
    let profile = j.profile.unwrap_or_else(|| "production".into());
    crate::build::load_section(FsPath::new(&project), "submit", &profile)
        .map_err(|e| bad(format!("{e:#}")))?;
    if push {
        if j.ids.is_empty() {
            return Err(bad("nothing to push: give the edited snapshots' ids"));
        }
        let db = d.db.lock().unwrap();
        for &id in &j.ids {
            let l = db.listing(id).map_err(ise)?;
            let fits = l.is_some_and(|l| {
                l.project == project && l.platform == j.platform && l.source == "edited"
            });
            if !fits {
                return Err(bad(format!(
                    "snapshot {id} is not an edit of this app's {} listing",
                    j.platform
                )));
            }
        }
    }
    let mut cmd = vec![
        exe()?,
        "run-listing".into(),
        "--action".into(),
        if push { "push" } else { "pull" }.into(),
        "--platform".into(),
        j.platform.clone(),
        "--profile".into(),
        profile,
        "--project".into(),
        project.clone(),
    ];
    if push {
        let ids: Vec<String> = j.ids.iter().map(i64::to_string).collect();
        cmd.extend(["--ids".into(), ids.join(",")]);
    }
    let at = parse_at(j.at.as_deref())?;
    Ok(Json(insert_job(
        d,
        &format!("{}-submit", j.platform),
        &cmd,
        &project,
        at,
    )?))
}

#[derive(Deserialize)]
struct Import {
    path: String,
}

/// Stores an image file the user picked; the app's JS can't read files, so the daemon does.
async fn import_blob(State(d): State<S>, Json(i): Json<Import>) -> ApiResult<Json<Value>> {
    let bytes = tokio::fs::read(&i.path)
        .await
        .map_err(|e| bad(format!("{}: {e}", i.path)))?;
    upload_blob(State(d), bytes.into()).await
}

/// Stores an image for a listing edit and returns its hash.
async fn upload_blob(State(d): State<S>, body: Bytes) -> ApiResult<Json<Value>> {
    if listing::image_type(&body) == "application/octet-stream" {
        return Err(bad("not a PNG or JPEG image"));
    }
    let hash = listing::put_blob(&d.home, &body).map_err(ise)?;
    Ok(Json(json!({ "hash": hash })))
}

fn image(bytes: Vec<u8>, cache: &'static str) -> Response {
    let kind = listing::image_type(&bytes);
    (
        [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, cache)],
        bytes,
    )
        .into_response()
}

async fn blob(State(d): State<S>, Path(hash): Path<String>) -> ApiResult<Response> {
    let path = listing::blob_path(&d.home, &hash)
        .ok_or((StatusCode::NOT_FOUND, format!("no image {hash}")))?;
    let bytes = tokio::fs::read(path).await.map_err(ise)?;
    // Named by content, so it never changes.
    Ok(image(bytes, "max-age=31536000, immutable"))
}

#[derive(Deserialize)]
struct IconQuery {
    project: String,
}

/// The app's icon from its app.json, for showing beside its jobs.
async fn icon(Query(q): Query<IconQuery>) -> ApiResult<Response> {
    let project = PathBuf::from(canonical(&q.project)?);
    let missing = || {
        (
            StatusCode::NOT_FOUND,
            "no icon in the Expo config".to_string(),
        )
    };
    // Resolving an app.config.ts runs `expo config`, which blocks for a moment the first time.
    let p = project.clone();
    let rel = tokio::task::spawn_blocking(move || crate::submit::app_json(&p, "/expo/icon"))
        .await
        .map_err(ise)?
        .ok_or_else(missing)?;
    let path = std::fs::canonicalize(project.join(rel)).map_err(|_| missing())?;
    // Only files inside the project, and only images.
    if !path.starts_with(&project) {
        return Err(bad("the icon is outside the project"));
    }
    let bytes = tokio::fs::read(&path).await.map_err(|_| missing())?;
    if listing::image_type(&bytes) == "application/octet-stream" {
        return Err(bad("the icon is not a PNG or JPEG"));
    }
    Ok(image(bytes, "no-cache"))
}

fn find(d: &S, id: i64) -> ApiResult<Job> {
    d.db.lock()
        .unwrap()
        .get(id)
        .map_err(ise)?
        .ok_or((StatusCode::NOT_FOUND, format!("no job {id}")))
}

async fn show(State(d): State<S>, Path(id): Path<i64>) -> ApiResult<Json<Job>> {
    Ok(Json(find(&d, id)?))
}

async fn cancel(State(d): State<S>, Path(id): Path<i64>) -> ApiResult<Json<Job>> {
    cancel_job(&d, id)?;
    Ok(Json(find(&d, id)?))
}

/// Cancels a queued job, or stops a running one (SIGTERM, then SIGKILL after 10s).
pub(crate) fn cancel_job(d: &S, id: i64) -> ApiResult<()> {
    {
        let db = d.db.lock().unwrap();
        let queued = db.cancel_queued(id, now()).map_err(ise)?;
        if !queued {
            let pid = db.request_cancel(id).map_err(ise)?.ok_or((
                StatusCode::CONFLICT,
                format!("job {id} is not queued or running"),
            ))?;
            // Collected now, while a Gradle daemon (which leaves the group) is still a descendant.
            let pids = crate::procs::tree(pid);
            crate::procs::signal(pid, &pids, libc::SIGTERM);
            let d = d.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let still =
                    d.db.lock()
                        .unwrap()
                        .get(id)
                        .ok()
                        .flatten()
                        .is_some_and(|j| j.status == "running");
                if still {
                    crate::procs::signal(pid, &pids, libc::SIGKILL);
                }
            });
        }
        d.emit(&db, id);
    }
    Ok(())
}

async fn retry(State(d): State<S>, Path(id): Path<i64>) -> ApiResult<Json<Job>> {
    let old = find(&d, id)?;
    Ok(Json(insert_job(&d, &old.lane, &old.cmd, &old.cwd, None)?))
}

async fn log(State(d): State<S>, Path(id): Path<i64>) -> ApiResult<String> {
    find(&d, id)?;
    let bytes = std::fs::read(d.home.join("logs").join(format!("{id}.log"))).unwrap_or_default();
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `/events`: a `snapshot` of recent jobs on connect, then a `job` message for every change.
async fn events_ws(State(d): State<S>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| events_loop(d, socket))
}

async fn events_loop(d: S, mut socket: WebSocket) {
    let mut rx = d.events.subscribe(); // before the snapshot, so no change falls in between
    if send_snapshot(&d, &mut socket).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            ev = rx.recv() => {
                let sent = match ev {
                    Ok(job) => send(&mut socket, json!({ "type": "job", "job": job })).await,
                    // Fell behind: a fresh snapshot is cheaper than replaying.
                    Err(broadcast::error::RecvError::Lagged(_)) => send_snapshot(&d, &mut socket).await,
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if sent.is_err() {
                    return;
                }
            }
            msg = socket.recv() => if matches!(msg, None | Some(Err(_)) | Some(Ok(Message::Close(_)))) {
                return;
            }
        }
    }
}

async fn send_snapshot(d: &S, socket: &mut WebSocket) -> Result<(), axum::Error> {
    let jobs = d.db.lock().unwrap().list(200).unwrap_or_default();
    send(socket, json!({ "type": "snapshot", "jobs": jobs })).await
}

async fn send(socket: &mut WebSocket, v: Value) -> Result<(), axum::Error> {
    socket.send(Message::Text(v.to_string().into())).await
}

/// `/jobs/{id}/log/ws`: the log so far, then new output as it's written, as `log` messages;
/// an `end` message with the final job once it has finished and the log is drained.
async fn log_ws(
    State(d): State<S>,
    Path(id): Path<i64>,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    find(&d, id)?;
    Ok(ws.on_upgrade(move |socket| log_loop(d, id, socket)))
}

async fn log_loop(d: S, id: i64, mut socket: WebSocket) {
    let path = d.home.join("logs").join(format!("{id}.log"));
    let mut offset = 0u64;
    let mut pending: Vec<u8> = Vec::new(); // bytes of a UTF-8 character split across reads
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // Read the status before the file: if it's final, nothing more can be written after this read.
        let Ok(job) = find(&d, id) else { return };
        let finished = !matches!(job.status.as_str(), "queued" | "running");
        let n = match tokio::fs::File::open(&path).await {
            Ok(mut f) => {
                if f.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
                    return;
                }
                f.read(&mut buf).await.unwrap_or(0)
            }
            Err(_) => 0, // not started yet
        };
        if n > 0 {
            offset += n as u64;
            pending.extend_from_slice(&buf[..n]);
            let valid = match std::str::from_utf8(&pending) {
                Ok(_) => pending.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(), // incomplete char at the end
                Err(_) => pending.len(),                              // really invalid: send lossy
            };
            let text = String::from_utf8_lossy(&pending[..valid]).into_owned();
            pending.drain(..valid);
            if !text.is_empty()
                && send(
                    &mut socket,
                    json!({ "type": "log", "id": id, "data": text }),
                )
                .await
                .is_err()
            {
                return;
            }
            continue; // drain without sleeping while there's output
        }
        if finished {
            let _ = send(&mut socket, json!({ "type": "end", "job": job })).await;
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            msg = socket.recv() => if matches!(msg, None | Some(Err(_)) | Some(Ok(Message::Close(_)))) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_picker_lists_each_app_once_under_its_main_checkout() {
        let d = crate::submit::tests::tempdir::Dir::new();
        let root = std::fs::canonicalize(&d.0).unwrap();
        let (main, slot, not_app) = (root.join("app"), root.join("slot-1"), root.join("scripts"));
        let git = |dir: &FsPath, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&not_app).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        std::fs::write(main.join("app.json"), "{}").unwrap();
        git(&main, &["add", "."]);
        git(
            &main,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "one",
            ],
        );
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                slot.to_str().unwrap(),
                "-b",
                "feature",
            ],
        );

        assert_eq!(
            crate::runner::main_checkout(&slot),
            main,
            "a worktree counts as its main checkout"
        );
        assert_eq!(crate::runner::main_checkout(&main), main);
        let s = |p: &FsPath| p.to_string_lossy().into_owned();
        let listed = one_per_app(vec![s(&slot), s(&main), s(&not_app), s(&root.join("gone"))]);
        assert_eq!(
            listed,
            vec![s(&main)],
            "once, under the main checkout; no non-apps or missing folders"
        );
    }
}
