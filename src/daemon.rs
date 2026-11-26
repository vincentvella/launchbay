use crate::db::{Db, Job};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{
        Path, Query, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::process::ExitStatusExt,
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
    token: String,
    home: PathBuf,
    port: u16,
    wake: Notify,
    /// Every job change, for /events subscribers.
    events: broadcast::Sender<Job>,
}

impl Daemon {
    fn emit(&self, db: &Db, id: i64) {
        if let Ok(Some(j)) = db.get(id) {
            let _ = self.events.send(j); // Err only means nobody is listening
        }
    }
}
type S = Arc<Daemon>;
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
) -> Result<()> {
    // Bind before touching the db so a second daemon can't "recover" the first one's jobs.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("port {port} is busy; is another launchbay daemon running?"))?;
    std::fs::create_dir_all(home.join("logs"))?;
    let db = Db::open(&home.join("launchbay.db"))?;
    recover(&db)?;
    // Nothing is running now, so every leftover build workdir is garbage.
    let _ = std::fs::remove_dir_all(home.join("work"));

    let d = Arc::new(Daemon {
        db: Mutex::new(db),
        limits,
        default_limit,
        notify,
        token: crate::load_or_create_token(&home)?,
        home,
        port,
        wake: Notify::new(),
        events: broadcast::channel(256).0,
    });
    tokio::spawn(scheduler(d.clone()));

    let app = Router::new()
        .route("/jobs", get(list).post(add))
        .route("/jobs/{id}", get(show))
        .route("/jobs/{id}/cancel", post(cancel))
        .route("/jobs/{id}/retry", post(retry))
        .route("/builds", post(builds))
        .route("/submits", post(submits))
        .route("/jobs/{id}/log", get(log))
        .route("/jobs/{id}/log/ws", get(log_ws))
        .route("/events", get(events_ws))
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
    let body = crate::display_cmd(&j.cmd);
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
        .args([&title, &body])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match spawned {
        // Reap it off the runtime so it doesn't linger as a zombie.
        Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
        Err(e) => eprintln!("job {}: notification failed: {e}", j.id),
    }
}

/// Jobs left `running` by a daemon that died: stop their process group and mark them failed.
fn recover(db: &Db) -> Result<()> {
    for j in db.running()? {
        if let Some(pid) = j.pid.filter(|&pid| same_process(pid, &j.cmd[0])) {
            signal_group(pid, libc::SIGTERM);
        }
        db.finish(
            j.id,
            "failed",
            None,
            Some("daemon restarted while job was running"),
            now(),
        )?;
    }
    Ok(())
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

fn signal_group(pid: i32, sig: i32) {
    // Jobs run in their own process group, so this reaches xcodebuild/gradle children too.
    unsafe { libc::kill(-pid, sig) };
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
    let mut child = tokio::process::Command::new(&j.cmd[0])
        .args(&j.cmd[1..])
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
        let res = child.wait().await;
        {
            let db = d.db.lock().unwrap();
            let canceled = db
                .get(id)
                .ok()
                .flatten()
                .is_some_and(|j| j.cancel_requested);
            let (status, code, err) = match res {
                Ok(s) if canceled => ("canceled", s.code(), None),
                Ok(s) if s.success() => ("succeeded", Some(0), None),
                Ok(s) => (
                    "failed",
                    s.code(),
                    Some(match s.signal() {
                        Some(n) => format!("killed by signal {n}"),
                        None => format!("exited with code {}", s.code().unwrap_or(-1)),
                    }),
                ),
                Err(e) => ("failed", None, Some(e.to_string())),
            };
            if let Err(e) = db.finish(id, status, code, err.as_deref(), now()) {
                eprintln!("job {id}: could not record result: {e:#}");
            }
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
        // A build workdir holds node_modules, Pods and native build output: gigabytes.
        let work = d.home.join("work").join(id.to_string());
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(work)).await;
        d.wake.notify_one();
    });
    Ok(pid)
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

/// Queues a job, tells /events subscribers and wakes the scheduler.
fn insert_job(d: &S, lane: &str, cmd: &[String], cwd: &str, at: Option<i64>) -> ApiResult<Job> {
    let job =
        d.db.lock()
            .unwrap()
            .insert(lane, cmd, cwd, at, now())
            .map_err(ise)?;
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
    at: Option<String>,
}

/// Queues one build job per platform, each on its platform's lane. Profiles are checked here so
/// a typo fails now rather than minutes into the job.
async fn builds(State(d): State<S>, Json(b): Json<NewBuild>) -> ApiResult<Json<Vec<Job>>> {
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
        }
        jobs.push(insert_job(&d, p, &cmd, &project, at)?);
    }
    Ok(Json(jobs))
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
}

/// Queues a store upload on the artifact's platform's submit lane.
async fn submits(State(d): State<S>, Json(s): Json<NewSubmit>) -> ApiResult<Json<Job>> {
    let (path, job_project) = match (s.job, s.path) {
        (Some(id), _) => {
            let j = find(&d, id)?;
            let artifact = j.artifact.filter(|_| j.status == "succeeded");
            let artifact = artifact
                .ok_or_else(|| bad(format!("job {id} has no artifact (status {})", j.status)))?;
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
    let cmd = [
        exe()?,
        "run-submit".into(),
        "--path".into(),
        path.to_string_lossy().into(),
        "--profile".into(),
        profile,
        "--project".into(),
        project.clone(),
    ];
    Ok(Json(insert_job(
        &d,
        &format!("{platform}-submit"),
        &cmd,
        &project,
        at,
    )?))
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
    {
        let db = d.db.lock().unwrap();
        let queued = db.cancel_queued(id, now()).map_err(ise)?;
        if !queued {
            let pid = db.request_cancel(id).map_err(ise)?.ok_or((
                StatusCode::CONFLICT,
                format!("job {id} is not queued or running"),
            ))?;
            signal_group(pid, libc::SIGTERM);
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
                    signal_group(pid, libc::SIGKILL);
                }
            });
        }
        d.emit(&db, id);
    }
    Ok(Json(find(&d, id)?))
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
