mod android_keys;
mod build;
mod daemon;
mod db;
mod github;
mod launch_test;
mod listing;
mod procs;
mod prune;
mod runner;
mod screenshots;
mod secrets;
mod service;
#[cfg(test)]
mod settings_doc;
mod submit;
mod supervise;
mod tags;
mod transfer;
mod update;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDateTime, NaiveTime, TimeZone};
use clap::{Parser, Subcommand};
use db::Job;
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    name = "launchbay",
    version,
    about = "Local build and store-upload queue"
)]
struct Cli {
    /// Daemon port on 127.0.0.1
    #[arg(long, global = true, env = "LAUNCHBAY_PORT", default_value_t = 7717)]
    port: u16,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Write and load the agent, with PATH, JAVA_HOME, ANDROID_HOME and LAUNCHBAY_* from this shell
    Install {
        /// Extra `launchbay daemon` arguments, e.g. -- --limit android=2
        #[arg(last = true)]
        daemon_args: Vec<String>,
    },
    /// Stop and remove the agent
    Uninstall,
}

#[derive(Subcommand)]
enum RunnerAction {
    /// Put this Mac on a shared queue: as a runner that takes builds, or with --client to only
    /// queue and watch. A Mac already on the queue approves it with the code this prints
    Join {
        /// The queue's URL
        url: String,
        /// This Mac's name on the queue (default: its local host name)
        #[arg(long)]
        name: Option<String>,
        /// Only queue and watch builds; take none
        #[arg(long)]
        client: bool,
        /// The queue's setup token: lets in the first Mac, while there are none
        #[arg(long, env = "LAUNCHBAY_QUEUE_SETUP_TOKEN", hide_env_values = true)]
        setup_token: Option<String>,
    },
    /// Everything a new Mac needs to take builds, in one go: joins the queue (approve it on a Mac
    /// already on it), finds its checkouts of the queue's apps, and lists what's left to do
    Setup {
        /// The queue's URL
        url: String,
        /// This Mac's name on the queue (default: its local host name)
        #[arg(long)]
        name: Option<String>,
        /// The queue's setup token: lets in the first Mac, while there are none
        #[arg(long, env = "LAUNCHBAY_QUEUE_SETUP_TOKEN", hide_env_values = true)]
        setup_token: Option<String>,
    },
    /// Let a joining Mac in, by the code it shows; with --send, also send it an app's signing
    /// keys, secrets and store credentials, encrypted so only that Mac can open them
    Approve {
        code: String,
        /// An app's folder whose keys to send (repeat for more)
        #[arg(long)]
        send: Vec<PathBuf>,
    },
    /// Take a Mac off the queue (revokes its token)
    Rm { name: String },
    /// Ask a build Mac to look for a newer Launchbay now (within five minutes), rather than at
    /// its next six-hourly check; it installs it between builds
    Update { name: String },
    /// Take this Mac off its queue
    Leave,
    /// For each app this Mac builds for the queue: what it still needs, per platform
    Check,
    /// The apps this Mac builds for the queue, each mapped to its checkout here
    App {
        #[command(subcommand)]
        action: AppAction,
    },
}

#[derive(Subcommand)]
enum TransferAction {
    /// Write this app's signing files, secrets and store credentials to one encrypted file, to
    /// AirDrop to another Mac (never through the queue). Shows the passphrase that opens it
    Export {
        /// The app's directory (defaults to the current one)
        #[arg(long)]
        project: Option<PathBuf>,
        /// Where to write it (default: the Desktop, as <app>.launchbay)
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Leave out the App Store Connect and Google Play credentials
        #[arg(long)]
        no_store_keys: bool,
    },
    /// Put an exported app file in place on this Mac: asks for its passphrase, finds the app's
    /// checkout, and sets up its files, secrets and store credentials
    Import {
        file: PathBuf,
        /// The app's checkout here (default: found by the app's git remote)
        #[arg(long)]
        project: Option<PathBuf>,
        /// Replace files here that differ from the imported ones
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum AppAction {
    /// Build this app for the queue, from this checkout
    Add {
        /// The app's directory (defaults to the current one)
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Stop building an app for the queue (its key, or its directory)
    Rm { app: String },
    /// List them
    Ls,
}

#[derive(Subcommand)]
enum QueueAction {
    /// Shared jobs, newest first
    Ls {
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// A shared job's log
    Logs {
        id: i64,
        /// Keep printing as it builds
        #[arg(short, long)]
        follow: bool,
    },
    /// Cancel a shared job
    Cancel { id: i64 },
    /// Queue a fresh copy of a finished shared job
    Retry { id: i64 },
}

#[derive(Subcommand)]
enum TagsAction {
    /// Build each new tag matching a pattern; tags that exist now count as already built
    Watch {
        /// git's tag glob
        #[arg(long, default_value = "v*")]
        pattern: String,
        #[arg(long, value_parser = ["ios", "android", "all"], default_value = "all")]
        platform: String,
        /// Build profile from launchbay.toml or eas.json (the tag's own copy)
        #[arg(long, default_value = "production")]
        profile: String,
        /// Queue a store upload of each build when it succeeds
        #[arg(long)]
        submit: bool,
        /// Run each tag as a release: an OTA update when the native layer is unchanged since a
        /// successful build, else a build (see `launchbay release`)
        #[arg(long)]
        release: bool,
        /// The app's directory (defaults to the current one)
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// List the watches
    Ls,
    /// Stop watching a pattern
    Unwatch {
        #[arg(long, default_value = "v*")]
        pattern: String,
        #[arg(long)]
        project: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum SecretAction {
    /// Store a secret; the value is read from stdin (typed without echo at a terminal)
    Set {
        name: String,
        /// The app's directory (defaults to the current one)
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// List the app's secret names (never their values)
    Ls {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Delete a secret
    Rm {
        name: String,
        #[arg(long)]
        project: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the queue daemon in the foreground
    Daemon {
        /// Max concurrent jobs for a lane, e.g. --limit ios=1 --limit android=2 (ios defaults to 1)
        #[arg(long = "limit", value_parser = parse_limit)]
        limits: Vec<(String, usize)>,
        /// Max concurrent jobs for lanes without a --limit
        #[arg(long, default_value_t = 1)]
        default_limit: usize,
        /// Don't post a macOS notification when a job succeeds or fails
        #[arg(long)]
        no_notify: bool,
        /// Every 6 hours, delete the artifacts and logs of jobs that finished more than this many
        /// days ago (0: never)
        #[arg(long, default_value_t = 30)]
        keep_days: u64,
        /// ...but keep this many newest successful builds per project and platform, however old
        #[arg(long, default_value_t = 3)]
        keep_builds: usize,
    },
    /// Capture store screenshots from simulators/emulators (or the web build), per launchbay.json,
    /// into an edited listing snapshot to review and push
    Screenshots {
        #[arg(long, value_parser = ["ios", "android", "all"], default_value = "all")]
        platform: String,
        /// The app's directory (defaults to the current one)
        #[arg(long)]
        project: Option<PathBuf>,
        /// The listing locale the screenshots go to
        #[arg(long, default_value = "en-US")]
        locale: String,
        /// When to start; same forms as `add --at`
        #[arg(long)]
        at: Option<String>,
    },
    #[command(hide = true)]
    RunScreenshots {
        #[arg(long)]
        platform: String,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        locale: String,
    },
    /// Delete old jobs' artifacts and logs now (the daemon also does this every 6 hours)
    Prune {
        /// Jobs that finished more than this many days ago
        #[arg(long, default_value_t = 30)]
        days: u64,
        /// Newest successful builds to keep per project and platform, however old
        #[arg(long, default_value_t = 3)]
        keep: usize,
    },
    /// An app's signing files, secrets and store credentials, as one encrypted file for another Mac
    App {
        #[command(subcommand)]
        action: TransferAction,
    },
    /// Take builds from a shared queue that several Macs dial out to, and manage the Macs on it
    Runner {
        #[command(subcommand)]
        action: RunnerAction,
    },
    /// The Macs on this Mac's shared queue: online, version, what each can build, its jobs
    Runners {
        #[arg(long)]
        json: bool,
    },
    /// Jobs on the shared queue
    Queue {
        #[command(subcommand)]
        action: QueueAction,
    },
    /// Build an app when a new release tag appears (the daemon checks every 5 minutes)
    Tags {
        #[command(subcommand)]
        action: TagsAction,
    },
    /// Build secrets kept out of git: per-app values in the login keychain, set as environment
    /// variables in that app's builds
    Secret {
        #[command(subcommand)]
        action: SecretAction,
    },
    /// Update the Launchbay Runner app to the latest release now (it also checks every six hours)
    Update {
        /// Act as this version, to try an update without a newer release (for testing)
        #[arg(long, hide = true)]
        as_version: Option<String>,
    },
    /// Run the daemon as a launchd agent (at login, restarted if it dies)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Queue a command: launchbay add --lane ios -- <cmd> [args...]
    Add {
        #[arg(long, default_value = "default")]
        lane: String,
        /// When to start: +10m, +2h, 21:30, "2026-11-20 21:30" or RFC 3339
        #[arg(long)]
        at: Option<String>,
        /// Working directory (defaults to the current one)
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Queue a release: per platform, a build when the native layer changed since a successful
    /// build of this profile (its fingerprint), else an OTA update (`eas update`) to the
    /// profile's channel
    Release {
        #[arg(long, value_parser = ["ios", "android", "all"])]
        platform: String,
        /// Build profile from launchbay.toml or eas.json (following `extends`); needs a `channel`
        /// for the update half
        #[arg(long, default_value = "production")]
        profile: String,
        /// The app's directory (defaults to the current one)
        #[arg(long)]
        project: Option<PathBuf>,
        /// Android: an .apk instead of an .aab, when it builds
        #[arg(long)]
        apk: bool,
        /// Queue a store upload of each build (an OTA update needs none)
        #[arg(long)]
        submit: bool,
        /// Release notes for those uploads
        #[arg(long, requires = "submit")]
        notes: Option<String>,
        /// The language of --notes
        #[arg(long, default_value = "en-US")]
        notes_language: String,
        /// Upload without first launching the build on a simulator or emulator
        #[arg(long, requires = "submit")]
        no_launch_test: bool,
        /// When to start; same forms as `add --at`
        #[arg(long)]
        at: Option<String>,
        /// Release this tag, branch or commit (from git, not the working tree)
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// With a shared queue: build here, not on whichever Mac is free
        #[arg(long, requires = "git_ref", conflicts_with = "on")]
        local: bool,
        /// With a shared queue: wait for this Mac to build it
        #[arg(long, requires = "git_ref")]
        on: Option<String>,
    },
    /// Queue an app build: one job per platform, on that platform's lane
    Build {
        #[arg(long, value_parser = ["ios", "android", "all"])]
        platform: String,
        /// Build profile from launchbay.toml or eas.json (following `extends`); optional without either
        #[arg(long, default_value = "production")]
        profile: String,
        /// The app's directory (defaults to the current one)
        #[arg(long)]
        project: Option<PathBuf>,
        /// iOS: build a simulator .app instead of a signed .ipa
        #[arg(long)]
        simulator: bool,
        /// Android: build an .apk instead of an .aab
        #[arg(long)]
        apk: bool,
        /// Queue a store upload of each build when it succeeds
        #[arg(long)]
        submit: bool,
        /// Release notes for those uploads: on the new Play release, or TestFlight's What to Test
        #[arg(long, requires = "submit")]
        notes: Option<String>,
        /// The language of --notes
        #[arg(long, default_value = "en-US")]
        notes_language: String,
        /// Upload without first launching the build on a simulator or emulator
        #[arg(long, requires = "submit")]
        no_launch_test: bool,
        /// When to start; same forms as `add --at`
        #[arg(long)]
        at: Option<String>,
        /// Build this tag, branch or commit (from git, not the working tree)
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// With a shared queue: build here, not on whichever Mac is free
        #[arg(long, requires = "git_ref", conflicts_with = "on")]
        local: bool,
        /// With a shared queue: wait for this Mac to build it
        #[arg(long, requires = "git_ref")]
        on: Option<String>,
    },
    /// Queue a store upload: .ipa to App Store Connect / TestFlight, .aab or .apk to Google Play
    Submit {
        /// Upload the artifact of this build job
        #[arg(long, required_unless_present = "path", conflicts_with = "path")]
        job: Option<i64>,
        /// Upload this file
        #[arg(long)]
        path: Option<PathBuf>,
        /// Submit profile from launchbay.toml or eas.json (following `extends`); optional without either
        #[arg(long, default_value = "production")]
        profile: String,
        /// The app's directory, for its settings file and relative key paths (defaults to the build job's, or the current one)
        #[arg(long)]
        project: Option<PathBuf>,
        /// Release notes: on the new Play release, or TestFlight's What to Test for the build
        #[arg(long)]
        notes: Option<String>,
        /// The language of --notes
        #[arg(long, default_value = "en-US")]
        notes_language: String,
        /// Upload without first launching the build on a simulator or emulator
        #[arg(long)]
        no_launch_test: bool,
        /// When to start; same forms as `add --at`
        #[arg(long)]
        at: Option<String>,
    },
    /// Move a release to another Play track or change its rollout, or send an iOS build to App Review
    Promote {
        #[command(flatten)]
        args: submit::PromoteArgs,
        /// When to start; same forms as `add --at`
        #[arg(long)]
        at: Option<String>,
    },
    /// Runs a promotion; the daemon starts this for promote jobs
    #[command(hide = true)]
    RunPromote {
        #[command(flatten)]
        args: submit::PromoteArgs,
    },
    /// Pulls or pushes a store listing; the daemon starts this for listing jobs
    #[command(hide = true)]
    RunListing {
        #[arg(long, value_parser = ["pull", "push"])]
        action: String,
        #[arg(long, value_parser = ["android", "ios"])]
        platform: String,
        #[arg(long)]
        profile: String,
        #[arg(long)]
        project: PathBuf,
        /// Edited snapshots to push
        #[arg(long, value_delimiter = ',')]
        ids: Vec<i64>,
    },
    /// Runs one platform's build; the daemon starts this for build jobs
    #[command(hide = true)]
    RunBuild {
        #[arg(long)]
        release: bool,
        #[arg(long)]
        git_ref: Option<String>,
        #[arg(long)]
        platform: String,
        #[arg(long)]
        profile: String,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        simulator: bool,
        #[arg(long)]
        apk: bool,
        #[arg(long)]
        submit: bool,
        #[arg(long)]
        notes: Option<String>,
        #[arg(long, default_value = "en-US")]
        notes_language: String,
        #[arg(long)]
        no_launch_test: bool,
    },
    /// Runs a job's command and records how it ended; the daemon starts every job through this
    #[command(hide = true)]
    Supervise {
        #[arg(long)]
        status: PathBuf,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Uploads one artifact; the daemon starts this for submit jobs
    #[command(hide = true)]
    RunSubmit {
        #[arg(long)]
        path: PathBuf,
        #[arg(long)]
        profile: String,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        notes: Option<String>,
        #[arg(long, default_value = "en-US")]
        notes_language: String,
        #[arg(long)]
        no_launch_test: bool,
        /// The build's profile and ref, for the iOS launch test's simulator copy
        #[arg(long)]
        build_profile: Option<String>,
        #[arg(long)]
        build_ref: Option<String>,
    },
    /// List recent jobs
    Ls {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Cancel a queued or running job
    Cancel { id: i64 },
    /// Queue a fresh copy of a job
    Retry { id: i64 },
    /// Print a job's log
    Logs {
        id: i64,
        /// Keep streaming until the job ends; exits non-zero unless it succeeded
        #[arg(short, long)]
        follow: bool,
    },
    /// Stream job changes as they happen
    Watch {
        /// Print the raw event JSON, one per line
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    // Settings an `app import` brought, before anything reads the environment (clap included).
    transfer::load_env_file(&home());
    toolchain_defaults();
    let cli = Cli::parse();
    let port = cli.port;
    match cli.cmd {
        Cmd::Daemon {
            limits,
            default_limit,
            no_notify,
            keep_days,
            keep_builds,
        } => {
            let home = home();
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&home)?;
            let mut map = HashMap::from([("ios".to_string(), 1)]);
            map.extend(limits);
            tokio::runtime::Runtime::new()?.block_on(daemon::run(
                home,
                port,
                map,
                default_limit,
                !no_notify,
                (keep_days > 0).then_some(prune::Policy {
                    days: keep_days,
                    keep: keep_builds,
                }),
            ))
        }
        Cmd::Runner { action } => runner_cmd(action),
        Cmd::App { action } => transfer_cmd(action),
        Cmd::Runners { json } => {
            let (_, q) = runner::Queue::open(&home())?;
            let v = q.json("GET", "/runners", None)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            for r in v.as_array().into_iter().flatten() {
                let jobs: Vec<String> = r["jobs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|j| j.to_string())
                    .collect();
                println!(
                    "{:<16} {:<8} {:<8} slots {}  {}",
                    r["name"].as_str().unwrap_or(""),
                    if r["online"].as_bool() == Some(true) {
                        "online"
                    } else {
                        "offline"
                    },
                    r["version"].as_str().unwrap_or("-"),
                    r["slots"],
                    if jobs.is_empty() {
                        "idle".to_string()
                    } else {
                        format!("running {}", jobs.join(", "))
                    },
                );
                for c in r["caps"].as_array().into_iter().flatten() {
                    println!("    {}", c.as_str().unwrap_or(""));
                }
            }
            Ok(())
        }
        Cmd::Queue { action } => queue_cmd(action),
        Cmd::Tags { action } => {
            let here = |p: Option<PathBuf>| -> Result<String> {
                let p = fs::canonicalize(p.map_or_else(std::env::current_dir, Ok)?)?;
                Ok(p.to_string_lossy().into_owned())
            };
            match action {
                TagsAction::Watch {
                    pattern,
                    platform,
                    profile,
                    submit,
                    release,
                    project,
                } => {
                    let project = here(project)?;
                    build::load_profile(Path::new(&project), &profile)?;
                    let w = tags::watch(
                        &home(),
                        tags::Watch {
                            project,
                            pattern,
                            platform,
                            profile,
                            submit,
                            release,
                            baseline: vec![],
                        },
                    )?;
                    println!(
                        "watching {} in {} ({} existing tags count as built); the daemon checks every 5 minutes",
                        w.pattern,
                        w.project,
                        w.baseline.len()
                    );
                    Ok(())
                }
                TagsAction::Ls => {
                    for w in tags::list(&home()) {
                        let submit = if w.submit { " --submit" } else { "" };
                        let release = if w.release { " --release" } else { "" };
                        println!(
                            "{}  {}  --platform {} --profile {}{submit}{release}",
                            w.project, w.pattern, w.platform, w.profile
                        );
                    }
                    Ok(())
                }
                TagsAction::Unwatch { pattern, project } => {
                    tags::unwatch(&home(), &here(project)?, &pattern)
                }
            }
        }
        Cmd::Secret { action } => {
            let here = |p: Option<PathBuf>| p.map_or_else(std::env::current_dir, Ok);
            match action {
                SecretAction::Set { name, project } => {
                    if !secrets::valid_name(&name) {
                        anyhow::bail!("{name:?} isn't an environment variable name");
                    }
                    let project = here(project)?;
                    secrets::set(&home(), &project, &name, &secrets::read_value()?)?;
                    println!(
                        "stored {name}; builds of {} get it from the next one",
                        project.display()
                    );
                    Ok(())
                }
                SecretAction::Ls { project } => {
                    for name in secrets::names(&home(), &here(project)?)? {
                        println!("{name}");
                    }
                    Ok(())
                }
                SecretAction::Rm { name, project } => {
                    secrets::remove(&home(), &here(project)?, &name)
                }
            }
        }
        Cmd::Update { as_version } => {
            match update::check(&home(), false, as_version.as_deref())? {
                Some(v) => println!("updated to {v}"),
                None => println!("up to date"),
            }
            Ok(())
        }
        Cmd::Service { action } => match action {
            ServiceAction::Install { daemon_args } => service::install(&home(), &daemon_args),
            ServiceAction::Uninstall => service::uninstall(),
        },
        Cmd::Add { lane, at, cwd, cmd } => {
            let cwd = fs::canonicalize(cwd.unwrap_or(std::env::current_dir()?))?;
            let scheduled_at = at.map(|s| parse_at(&s, Local::now())).transpose()?;
            let body = serde_json::json!({ "lane": lane, "cmd": cmd, "cwd": cwd, "scheduled_at": scheduled_at });
            let job: Job = serde_json::from_str(&api(port, "POST", "/jobs", Some(body))?)?;
            println!("queued job {} on lane {}", job.id, job.lane);
            Ok(())
        }
        Cmd::Build {
            platform,
            profile,
            project,
            simulator,
            apk,
            submit,
            notes,
            notes_language,
            no_launch_test,
            at,
            git_ref,
            local,
            on,
        } => {
            let project = fs::canonicalize(project.unwrap_or(std::env::current_dir()?))?;
            if let Some(r) = git_ref
                .as_deref()
                .filter(|_| !local && runner::config(&home()).is_some())
            {
                return queue_shared(
                    &project,
                    r,
                    &platform,
                    &profile,
                    SharedOpts {
                        apk,
                        simulator,
                        release: false,
                        submit,
                        notes,
                        notes_language,
                        no_launch_test,
                        on,
                        at,
                    },
                );
            }
            let body = serde_json::json!({
                "platform": platform, "profile": profile, "project": project,
                "simulator": simulator, "apk": apk, "submit": submit, "at": at,
                "notes": notes, "notes_language": notes_language, "git_ref": git_ref,
                "no_launch_test": no_launch_test,
            });
            let jobs: Vec<Job> = serde_json::from_str(&api(port, "POST", "/builds", Some(body))?)?;
            for j in jobs {
                println!("queued job {} ({})", j.id, display_cmd(&j.cmd));
            }
            Ok(())
        }
        Cmd::Release {
            platform,
            profile,
            project,
            apk,
            submit,
            notes,
            notes_language,
            no_launch_test,
            at,
            git_ref,
            local,
            on,
        } => {
            let project = fs::canonicalize(project.unwrap_or(std::env::current_dir()?))?;
            if let Some(r) = git_ref
                .as_deref()
                .filter(|_| !local && runner::config(&home()).is_some())
            {
                return queue_shared(
                    &project,
                    r,
                    &platform,
                    &profile,
                    SharedOpts {
                        apk,
                        simulator: false,
                        release: true,
                        submit,
                        notes,
                        notes_language,
                        no_launch_test,
                        on,
                        at,
                    },
                );
            }
            let body = serde_json::json!({
                "platform": platform, "profile": profile, "project": project,
                "apk": apk, "submit": submit, "at": at, "release": true,
                "notes": notes, "notes_language": notes_language, "git_ref": git_ref,
                "no_launch_test": no_launch_test,
            });
            let jobs: Vec<Job> = serde_json::from_str(&api(port, "POST", "/builds", Some(body))?)?;
            for j in jobs {
                println!("queued job {} ({})", j.id, display_cmd(&j.cmd));
            }
            Ok(())
        }
        Cmd::RunBuild {
            release,
            git_ref,
            platform,
            profile,
            project,
            simulator,
            apk,
            submit,
            notes,
            notes_language,
            no_launch_test,
        } => {
            let artifact = build::run(build::BuildArgs {
                platform,
                profile: profile.clone(),
                project: project.clone(),
                simulator,
                apk,
                git_ref: git_ref.clone(),
                release,
            })?;
            let Some(artifact) = artifact else {
                println!("\n==> published an OTA update; there's no build to upload");
                return Ok(());
            };
            if submit {
                let body = serde_json::json!({
                    "path": artifact, "profile": profile, "project": project,
                    "notes": notes, "notes_language": notes_language,
                    "no_launch_test": no_launch_test, "build_profile": profile, "build_ref": git_ref,
                });
                let job: Job = serde_json::from_str(&api_through_restart(port, "/submits", body)?)?;
                println!("\n==> queued submit job {}", job.id);
            }
            Ok(())
        }
        Cmd::Submit {
            job,
            path,
            profile,
            project,
            notes,
            notes_language,
            no_launch_test,
            at,
        } => {
            // A build job knows its project; a bare file is relative to where you are.
            let project = match (&project, &path) {
                (Some(p), _) => Some(fs::canonicalize(p)?),
                (None, Some(_)) => Some(std::env::current_dir()?),
                (None, None) => None,
            };
            let path = path.map(fs::canonicalize).transpose()?;
            let body = serde_json::json!({
                "job": job, "path": path, "profile": profile, "project": project, "at": at,
                "notes": notes, "notes_language": notes_language, "no_launch_test": no_launch_test,
            });
            let j: Job = serde_json::from_str(&api(port, "POST", "/submits", Some(body))?)?;
            println!("queued submit job {} ({})", j.id, display_cmd(&j.cmd));
            Ok(())
        }
        Cmd::Promote { mut args, at } => {
            let project =
                fs::canonicalize(args.project.take().unwrap_or(std::env::current_dir()?))?;
            args.project = Some(project);
            let mut body = serde_json::to_value(&args)?;
            body["at"] = serde_json::json!(at);
            let j: Job = serde_json::from_str(&api(port, "POST", "/promotes", Some(body))?)?;
            println!("queued promote job {} ({})", j.id, display_cmd(&j.cmd));
            Ok(())
        }
        Cmd::RunPromote { args } => submit::promote(&args),
        Cmd::RunListing {
            action,
            platform,
            profile,
            project,
            ids,
        } => listing::run(listing::ListingArgs {
            push: action == "push",
            platform,
            profile,
            project,
            ids,
        }),
        Cmd::Supervise { status, cmd } => supervise::run(&status, &cmd),
        Cmd::RunSubmit {
            path,
            profile,
            project,
            notes,
            notes_language,
            no_launch_test,
            build_profile,
            build_ref,
        } => submit::run(submit::SubmitArgs {
            path,
            profile,
            project,
            notes: notes.map(|text| (notes_language, text)),
            launch_test: !no_launch_test,
            source: build_profile.map(|profile| launch_test::Source {
                profile,
                git_ref: build_ref,
            }),
        }),
        Cmd::Ls { limit, json } => {
            let text = api(port, "GET", &format!("/jobs?limit={limit}"), None)?;
            if json {
                println!("{text}");
            } else {
                print_jobs(&serde_json::from_str(&text)?);
            }
            Ok(())
        }
        Cmd::Screenshots {
            platform,
            project,
            locale,
            at,
        } => {
            let project = fs::canonicalize(project.unwrap_or(std::env::current_dir()?))?;
            let body = serde_json::json!({ "platform": platform, "project": project, "locale": locale, "at": at });
            let jobs: Vec<Job> =
                serde_json::from_str(&api(port, "POST", "/screenshots", Some(body))?)?;
            for j in jobs {
                println!("queued job {} ({})", j.id, display_cmd(&j.cmd));
            }
            Ok(())
        }
        Cmd::RunScreenshots {
            platform,
            project,
            locale,
        } => screenshots::run(screenshots::Args {
            platform,
            project,
            locale,
        }),
        Cmd::Prune { days, keep } => {
            let body = serde_json::json!({ "days": days, "keep": keep });
            let s: serde_json::Value =
                serde_json::from_str(&api(port, "POST", "/prune", Some(body))?)?;
            println!(
                "removed the files of {} jobs and {} unused listing images, {:.1} MB",
                s["jobs"],
                s["blobs"],
                s["bytes"].as_f64().unwrap_or(0.0) / 1e6
            );
            Ok(())
        }
        Cmd::Cancel { id } => {
            let job: Job =
                serde_json::from_str(&api(port, "POST", &format!("/jobs/{id}/cancel"), None)?)?;
            println!(
                "job {} {}",
                job.id,
                if job.status == "canceled" {
                    "canceled"
                } else {
                    "canceling"
                }
            );
            Ok(())
        }
        Cmd::Retry { id } => {
            let job: Job =
                serde_json::from_str(&api(port, "POST", &format!("/jobs/{id}/retry"), None)?)?;
            println!("queued job {} (retry of {id})", job.id);
            Ok(())
        }
        Cmd::Logs { id, follow: false } => {
            print!("{}", api(port, "GET", &format!("/jobs/{id}/log"), None)?);
            Ok(())
        }
        Cmd::Logs { id, follow: true } => {
            let mut ok = false;
            ws_stream(port, &format!("/jobs/{id}/log/ws"), |ev| {
                match ev["type"].as_str() {
                    Some("log") => {
                        print!("{}", ev["data"].as_str().unwrap_or_default());
                        std::io::stdout().flush().ok();
                    }
                    Some("end") => {
                        let status = ev["job"]["status"].as_str().unwrap_or_default();
                        ok = status == "succeeded";
                        eprintln!("\n[job {id} {status}]");
                    }
                    _ => {}
                }
            })?;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Cmd::Watch { json } => ws_stream(port, "/events", |ev| {
            if json {
                println!("{ev}");
                return;
            }
            match ev["type"].as_str() {
                Some("snapshot") => {
                    if let Ok(jobs) = serde_json::from_value::<Vec<Job>>(ev["jobs"].clone()) {
                        print_jobs(&jobs);
                        println!("-- watching for changes (ctrl-c to stop)");
                    }
                }
                Some("job") => {
                    if let Ok(j) = serde_json::from_value::<Job>(ev["job"].clone()) {
                        let err = j
                            .error
                            .as_deref()
                            .map(|e| format!(" ({e})"))
                            .unwrap_or_default();
                        println!(
                            "job {} {}: {}{err}  {}",
                            j.id,
                            j.lane,
                            j.status,
                            display_cmd(&j.cmd)
                        );
                    }
                }
                _ => {}
            }
        }),
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("LAUNCHBAY_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").expect("HOME is not set")).join(".launchbay")
        })
}

/// The bearer token clients present. Kept across daemon restarts so clients don't need re-auth.
pub fn load_or_create_token(home: &Path) -> Result<String> {
    let path = home.join("token");
    if let Ok(t) = fs::read_to_string(&path) {
        return Ok(t.trim().to_string());
    }
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?
        .write_all(token.as_bytes())?;
    Ok(token)
}

/// Connects to one of the daemon's WebSocket endpoints and calls `on_event` per JSON message
/// until the server closes.
fn ws_stream(port: u16, path: &str, mut on_event: impl FnMut(serde_json::Value)) -> Result<()> {
    use tungstenite::{Message, client::IntoClientRequest};
    let token = fs::read_to_string(home().join("token"))
        .context("no daemon token found; start the daemon with `launchbay daemon`")?;
    let mut req = format!("ws://127.0.0.1:{port}{path}").into_client_request()?;
    req.headers_mut()
        .insert("Authorization", format!("Bearer {}", token.trim()).parse()?);
    let (mut ws, _) = tungstenite::connect(req)
        .with_context(|| format!("can't open {path} on the daemon at 127.0.0.1:{port}"))?;
    loop {
        match ws.read() {
            Ok(Message::Text(t)) => on_event(serde_json::from_str(t.as_str())?),
            Ok(Message::Close(_)) => return Ok(()),
            Ok(_) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// POSTs from inside a job, which outlives a daemon restart: launchd can take up to 10s to bring
/// the daemon back, so a refused connection is retried for a minute. Refused means nothing was
/// queued, so the retry can't queue twice.
// shortcut: a request cut off mid-flight gets the same error and is retried too, so a daemon dying
// inside that one request could queue the upload twice; tell the two apart if that ever happens.
fn api_through_restart(port: u16, path: &str, body: serde_json::Value) -> Result<String> {
    for _ in 0..30 {
        match api(port, "POST", path, Some(body.clone())) {
            Err(e) if format!("{e}").starts_with("can't reach the daemon") => {
                eprintln!("{e:#}; retrying in 2s");
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            res => return res,
        }
    }
    api(port, "POST", path, Some(body))
}

fn api(port: u16, method: &str, path: &str, body: Option<serde_json::Value>) -> Result<String> {
    let token = fs::read_to_string(home().join("token"))
        .context("no daemon token found; start the daemon with `launchbay daemon`")?;
    let url = format!("http://127.0.0.1:{port}{path}");
    let auth = format!("Bearer {}", token.trim());
    let res = if method == "GET" {
        ureq::get(&url)
            .config()
            .http_status_as_error(false)
            .build()
            .header("Authorization", &auth)
            .call()
    } else {
        let req = ureq::post(&url)
            .config()
            .http_status_as_error(false)
            .build()
            .header("Authorization", &auth);
        match body {
            Some(b) => req.send_json(b),
            None => req.send_empty(),
        }
    };
    let mut res = res.with_context(|| {
        format!("can't reach the daemon on 127.0.0.1:{port}; is `launchbay daemon` running?")
    })?;
    let status = res.status();
    let text = res.body_mut().read_to_string()?;
    if !status.is_success() {
        bail!("{status}: {text}");
    }
    Ok(text)
}

struct SharedOpts {
    apk: bool,
    simulator: bool,
    release: bool,
    submit: bool,
    notes: Option<String>,
    notes_language: String,
    no_launch_test: bool,
    on: Option<String>,
    at: Option<String>,
}

/// A build of a pushed ref, queued on the shared queue for whichever capable Mac is free.
fn queue_shared(
    project: &Path,
    git_ref: &str,
    platform: &str,
    profile: &str,
    o: SharedOpts,
) -> Result<()> {
    if o.at.is_some() {
        bail!("--at is for this Mac's queue; add --local");
    }
    let (_, q) = runner::Queue::open(&home())?;
    let app = runner::app_key(project)?;
    let commit = runner::pushed_commit(project, git_ref)?;
    let _ = runner::register_apps(&home(), &[project.to_path_buf()]);
    let platforms: &[&str] = match platform {
        "all" => &["ios", "android"],
        "ios" => &["ios"],
        _ => &["android"],
    };
    for p in platforms {
        let spec = runner::BuildSpec {
            kind: "build".into(),
            app: app.clone(),
            git_ref: git_ref.into(),
            commit: commit.clone(),
            platform: p.to_string(),
            profile: profile.into(),
            simulator: o.simulator && *p == "ios",
            apk: o.apk && *p == "android",
            release: o.release,
            submit: o.submit,
            notes: o.notes.clone(),
            notes_language: Some(o.notes_language.clone()),
            no_launch_test: o.no_launch_test,
        };
        let body = serde_json::json!({ "spec": spec, "needs": runner::needs(&spec), "pin": o.on });
        let j = q.json("POST", "/jobs", Some(body))?;
        println!(
            "queued shared job {} (build {p} at {git_ref}{})",
            j["id"],
            o.on.as_deref()
                .map(|m| format!(", on {m}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn runner_cmd(action: RunnerAction) -> Result<()> {
    let home = home();
    match action {
        RunnerAction::Join {
            url,
            name,
            client,
            setup_token,
        } => {
            let name = match name {
                Some(n) => n,
                None => default_name()?,
            };
            let kind = if client { "client" } else { "runner" };
            let c = runner::join(&home, &url, &name, kind, setup_token.as_deref())?;
            println!("on {} as {} ({})", c.url, c.name, c.kind);
            register_local_apps(&home);
            if kind == "runner" {
                println!(
                    "Next: `launchbay runner app add` in each app's checkout this Mac should build, then `launchbay runner check`."
                );
            }
            Ok(())
        }
        RunnerAction::Setup {
            url,
            name,
            setup_token,
        } => runner_setup(&home, &url, name, setup_token),
        RunnerAction::Approve { code, send } => {
            // What the daemon uploads with, then this shell over it.
            let mut env = service::installed_env();
            env.extend(std::env::vars().filter(|(k, _)| k.starts_with("LAUNCHBAY_")));
            let send = send
                .iter()
                .map(fs::canonicalize)
                .collect::<std::io::Result<Vec<_>>>()?;
            let v = runner::approve_and_send(&home, &code, &send, &env)?;
            println!(
                "{} is on the queue ({})",
                v["name"].as_str().unwrap_or("?"),
                v["kind"].as_str().unwrap_or("?")
            );
            for app in v["sent"].as_array().into_iter().flatten() {
                println!(
                    "  sent {}'s keys, encrypted for it",
                    app.as_str().unwrap_or("?")
                );
            }
            Ok(())
        }
        RunnerAction::Update { name } => {
            runner::request_update(&home, &name)?;
            println!(
                "asked {name} to update: it checks within five minutes, and installs a newer Launchbay between builds"
            );
            Ok(())
        }
        RunnerAction::Rm { name } => {
            let (_, q) = runner::Queue::open(&home)?;
            q.json("DELETE", &format!("/devices/{name}"), None)?;
            println!("{name} is off the queue");
            Ok(())
        }
        RunnerAction::Leave => {
            println!("{} left the queue", runner::leave(&home)?);
            Ok(())
        }
        RunnerAction::Check => {
            let apps = runner::apps(&home);
            if apps.is_empty() {
                println!("no apps yet: `launchbay runner app add` in each app's checkout");
            }
            for (key, path) in apps {
                println!("{key}  ({})", path.display());
                for platform in ["ios", "android"] {
                    let missing = runner::check(&home, &path, platform);
                    if missing.is_empty() {
                        println!("  {platform}: ready");
                    } else {
                        println!("  {platform}: not yet");
                        for m in missing {
                            println!("    - {m}");
                        }
                    }
                }
            }
            let (caps, _) = runner::capabilities(&home, Default::default());
            for p in ["ios", "android"] {
                if !caps.iter().any(|c| c == &format!("upload:{p}")) {
                    println!(
                        "uploads ({p}): no store credentials in this shell (see the Submit docs)"
                    );
                }
            }
            Ok(())
        }
        RunnerAction::App { action } => match action {
            AppAction::Add { project } => {
                let project = project.unwrap_or(std::env::current_dir()?);
                let key = runner::add_app(&home, &project)?;
                if let Err(e) = runner::register_apps(&home, std::slice::from_ref(&project)) {
                    eprintln!("note: couldn't tell the queue about it: {e:#}");
                }
                println!(
                    "this Mac builds {key} for the queue, from {}",
                    fs::canonicalize(&project)?.display()
                );
                Ok(())
            }
            AppAction::Rm { app } => {
                println!(
                    "this Mac no longer builds {} for the queue",
                    runner::remove_app(&home, &app)?
                );
                Ok(())
            }
            AppAction::Ls => {
                for (k, p) in runner::apps(&home) {
                    println!("{k}  {}", p.display());
                }
                Ok(())
            }
        },
    }
}

fn transfer_cmd(action: TransferAction) -> Result<()> {
    let home = home();
    match action {
        TransferAction::Export {
            project,
            out,
            no_store_keys,
        } => {
            let project = fs::canonicalize(project.unwrap_or(std::env::current_dir()?))?;
            // What the daemon runs with, then this shell over it.
            let mut env = service::installed_env();
            env.extend(std::env::vars().filter(|(k, _)| k.starts_with("LAUNCHBAY_")));
            let bundle = transfer::collect(&home, &project, !no_store_keys, &env)?;
            let name = project
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "app".into());
            let out = match out {
                Some(o) => o,
                None => PathBuf::from(std::env::var("HOME")?)
                    .join("Desktop")
                    .join(format!("{name}.launchbay")),
            };
            let pass = transfer::passphrase()?;
            transfer::save_sealed(&out, &transfer::seal(&bundle, &pass)?)?;
            println!("wrote {}", out.display());
            println!(
                "  {} files, {} secrets{}",
                bundle.files.len(),
                bundle.secrets.len(),
                if bundle.store.is_some() {
                    ", store credentials"
                } else {
                    ""
                }
            );
            println!(
                "\nPassphrase (shown once, not saved; read it off this screen on the other Mac):\n\n    {pass}\n"
            );
            println!(
                "AirDrop the file, then on the other Mac: launchbay app import ~/Downloads/{name}.launchbay"
            );
            Ok(())
        }
        TransferAction::Import {
            file,
            project,
            force,
        } => {
            let data = fs::read(&file).with_context(|| format!("{}", file.display()))?;
            let pass = secrets::read_hidden("passphrase")?;
            let bundle = transfer::open(&data, &pass)?;
            let project = match project {
                Some(p) => fs::canonicalize(p)?,
                None => runner::apps(&home)
                    .remove(&bundle.app)
                    .or_else(|| {
                        runner::find_checkouts(
                            &runner::search_dirs(),
                            std::slice::from_ref(&bundle.app),
                        )
                        .remove(&bundle.app)
                    })
                    .with_context(|| {
                        format!(
                            "no checkout of {} on this Mac; clone it ({}) or pass --project",
                            bundle.app,
                            runner::clone_hint(&bundle.app)
                        )
                    })?,
            };
            let user_home = PathBuf::from(std::env::var("HOME")?);
            let done = transfer::install(&home, &user_home, &project, &bundle, force)?;
            println!("{} → {}", bundle.app, project.display());
            for f in &done.files {
                println!("  file    {f}");
            }
            for s in &done.secrets {
                println!("  secret  {s}");
            }
            for s in &done.store {
                println!("  store   {s}");
            }
            if runner::config(&home).is_some_and(|c| c.kind == "runner") {
                runner::add_app(&home, &project)?;
            }
            if !done.store.is_empty() {
                match service::restart() {
                    Ok(true) => println!("restarted Launchbay's daemon, so it uploads with them"),
                    _ => println!(
                        "start Launchbay's daemon (`launchbay service install`) to upload with them"
                    ),
                }
            }
            Ok(())
        }
    }
}

/// Where Android Studio and Homebrew put things on a Mac whose shell never said: the SDK, the
/// Java that Android Studio bundles, and Homebrew's and bun's bin folders on PATH. Only fills what
/// the environment leaves unset, so a shell's own settings win. Called first thing in main, before
/// any thread starts.
fn toolchain_defaults() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let set = |k: &str, v: &Path| {
        if std::env::var_os(k).is_none() && v.is_dir() {
            // SAFETY: called from main before any thread starts.
            unsafe { std::env::set_var(k, v) };
        }
    };
    if std::env::var_os("ANDROID_SDK_ROOT").is_none() {
        set("ANDROID_HOME", &home.join("Library/Android/sdk"));
    }
    set(
        "JAVA_HOME",
        Path::new("/Applications/Android Studio.app/Contents/jbr/Contents/Home"),
    );
    let path = std::env::var("PATH").unwrap_or_default();
    let mut dirs: Vec<String> = path
        .split(':')
        .filter(|d| !d.is_empty())
        .map(String::from)
        .collect();
    for extra in [
        "/opt/homebrew/bin".to_string(),
        "/usr/local/bin".to_string(),
        home.join(".bun/bin").to_string_lossy().into_owned(),
    ] {
        if Path::new(&extra).is_dir() && !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    // SAFETY: as above.
    unsafe { std::env::set_var("PATH", dirs.join(":")) };
}

fn default_name() -> Result<String> {
    let out = std::process::Command::new("scutil")
        .args(["--get", "LocalHostName"])
        .output()?;
    let name: String = String::from_utf8_lossy(&out.stdout)
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    Ok(if name.is_empty() { "mac".into() } else { name })
}

fn daemon_port() -> u16 {
    std::env::var("LAUNCHBAY_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(7717)
}

/// Tells the queue about the apps this Mac's daemon has built, so other Macs can find theirs.
fn register_local_apps(home: &Path) {
    let projects: Vec<PathBuf> = api(daemon_port(), "GET", "/projects", None)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .chain(runner::apps(home).into_values())
        .collect();
    if let Err(e) = runner::register_apps(home, &projects) {
        eprintln!("note: couldn't tell the queue about this Mac's apps: {e:#}");
    }
}

/// Everything a new Mac needs to take builds: on the queue, its checkouts found, and a list of
/// what's left, each with what to do. Safe to run again after each fix.
fn runner_setup(
    home: &Path,
    url: &str,
    name: Option<String>,
    setup_token: Option<String>,
) -> Result<()> {
    match runner::config(home) {
        Some(c) if c.url == url.trim_end_matches('/') => println!("✓ on {} as {}", c.url, c.name),
        Some(c) => bail!(
            "this Mac is on another queue ({}); `launchbay runner leave` first",
            c.url
        ),
        None => {
            let name = match name {
                Some(n) => n,
                None => default_name()?,
            };
            let c = runner::join(home, url, &name, "runner", setup_token.as_deref())?;
            println!("✓ on {} as {}", c.url, c.name);
        }
    }
    register_local_apps(home);

    let (_, q) = runner::Queue::open(home)?;
    // Names registered by 0.3.0 kept the repo's case: fold them into today's spelling.
    let mut keys: Vec<String> =
        serde_json::from_value::<Vec<String>>(q.json("GET", "/apps", None)?)?
            .iter()
            .map(|k| runner::normalize_key(k))
            .collect();
    keys.sort();
    keys.dedup();
    let mine = runner::apps(home);
    let found = runner::find_checkouts(&runner::search_dirs(), &keys);
    let mut todo: Vec<String> = Vec::new();
    for key in &keys {
        if let Some(p) = mine.get(key) {
            println!("✓ {key}: {}", p.display());
        } else if let Some(p) = found.get(key) {
            // A suggestion from the queue's list, which any Mac on it can add to: not adopted
            // without the person saying so.
            todo.push(format!(
                "{key}: found {}. To build it on this Mac: launchbay runner app add --project '{}'",
                p.display(),
                p.display()
            ));
        } else {
            todo.push(format!(
                "{key}: no checkout here. Clone it, then run setup again:\n      {}",
                runner::clone_hint(key)
            ));
        }
    }
    if keys.is_empty() {
        println!(
            "  The queue knows no apps yet: queue a build from another Mac, or `launchbay runner app add` here."
        );
    }

    for (key, path) in runner::apps(home) {
        let mut ready = true;
        for platform in ["ios", "android"] {
            let missing = runner::check(home, &path, platform);
            if missing.is_empty() {
                println!("✓ {key} on {platform}: ready");
            } else {
                ready = false;
                for m in missing {
                    todo.push(format!("{key} on {platform}: {m}"));
                }
            }
        }
        if !ready {
            todo.push(format!(
                "{key}: signing files and secrets from a Mac that has them: `launchbay app export` there, \
                 AirDrop the file, `launchbay app import <file>` here"
            ));
        }
    }
    let (caps, _) = runner::capabilities(home, Default::default());
    for (p, store) in [("ios", "App Store Connect"), ("android", "Google Play")] {
        if !caps.iter().any(|c| c == &format!("upload:{p}")) {
            todo.push(format!(
                "uploads to {store}: no store credentials on this Mac (they come with `launchbay app import`)"
            ));
        }
    }
    if api(daemon_port(), "GET", "/jobs?limit=1", None).is_err() {
        todo.push("Launchbay's daemon isn't running here: `launchbay service install`".into());
    }
    if todo.is_empty() {
        println!("\nThis Mac is ready: it takes builds from the queue now.");
    } else {
        println!("\nLeft to do:");
        for t in &todo {
            println!("  - {t}");
        }
        println!(
            "\nRun `launchbay runner setup {url}` again after each; it picks up where it left off."
        );
    }
    Ok(())
}

fn queue_cmd(action: QueueAction) -> Result<()> {
    let (_, q) = runner::Queue::open(&home())?;
    match action {
        QueueAction::Ls { limit, json } => {
            let v = q.json("GET", &format!("/jobs?limit={limit}"), None)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!(
                "{:>5}  {:<9} {:<10} {:<14} JOB",
                "ID", "PLATFORM", "STATUS", "MAC"
            );
            for j in v.as_array().into_iter().flatten() {
                let spec = &j["spec"];
                let mut status = j["status"].as_str().unwrap_or("").to_string();
                if let Some(e) = j["error"].as_str() {
                    status = format!("{status} ({e})");
                }
                println!(
                    "{:>5}  {:<9} {:<10} {:<14} {} at {}{}",
                    j["id"],
                    j["needs"]["platform"].as_str().unwrap_or(""),
                    status,
                    j["runner"].as_str().unwrap_or("-"),
                    spec["app"].as_str().unwrap_or("?"),
                    spec["git_ref"].as_str().unwrap_or("?"),
                    j["pin"]
                        .as_str()
                        .map(|p| format!(" [on {p}]"))
                        .unwrap_or_default(),
                );
            }
            Ok(())
        }
        QueueAction::Logs { id, follow } => {
            let mut after = String::from("0");
            loop {
                let (text, next) = q.text(&format!("/jobs/{id}/log?after={after}"))?;
                print!("{text}");
                if let Some(n) = next {
                    after = n;
                }
                if !follow {
                    return Ok(());
                }
                let j = q.json("GET", &format!("/jobs/{id}"), None)?;
                if !matches!(j["status"].as_str(), Some("queued" | "running")) {
                    let (rest, _) = q.text(&format!("/jobs/{id}/log?after={after}"))?;
                    print!("{rest}");
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
        QueueAction::Cancel { id } => {
            let j = q.json("POST", &format!("/jobs/{id}/cancel"), None)?;
            println!("shared job {id}: {}", j["status"].as_str().unwrap_or("?"));
            Ok(())
        }
        QueueAction::Retry { id } => {
            let j = q.json("POST", &format!("/jobs/{id}/retry"), None)?;
            println!("queued shared job {} (a retry of {id})", j["id"]);
            Ok(())
        }
    }
}

fn print_jobs(jobs: &Vec<Job>) {
    println!(
        "{:>5}  {:<14} {:<10} {:<16} CMD",
        "ID", "LANE", "STATUS", "WHEN"
    );
    let fmt = |t: i64| {
        Local
            .timestamp_opt(t, 0)
            .single()
            .map(|t| t.format("%m-%d %H:%M:%S").to_string())
            .unwrap_or_default()
    };
    for j in jobs {
        let when = match (j.status.as_str(), j.started_at, j.finished_at) {
            ("queued", _, _) => j
                .scheduled_at
                .map(|t| format!("at {}", fmt(t)))
                .unwrap_or_else(|| "waiting".into()),
            (_, Some(s), Some(f)) => format!("took {}s", f - s),
            (_, Some(s), None) => format!("since {}", fmt(s)),
            _ => String::new(),
        };
        let mut status = j.status.clone();
        if let Some(e) = &j.error {
            status = format!("{status} ({e})");
        }
        println!(
            "{:>5}  {:<14} {:<10} {:<16} {}",
            j.id,
            j.lane,
            j.status,
            when,
            display_cmd(&j.cmd)
        );
        if status != j.status {
            println!("{:>5}  ↳ {}", "", status);
        }
        if let Some(a) = &j.artifact {
            println!("{:>5}  ↳ {}", "", a);
        }
        if let Some(f) = &j.fingerprint {
            match j.runtime_version.as_deref().filter(|r| r != f) {
                Some(r) => println!("{:>5}  ↳ fingerprint {f}, runtime {r}", ""),
                None => println!("{:>5}  ↳ fingerprint {f}", ""),
            }
        }
    }
}

/// Build and submit jobs run launchbay itself; show them as `build ios (production)` rather than argv.
pub(crate) fn display_cmd(cmd: &[String]) -> String {
    let arg = |name: &str| {
        cmd.iter()
            .position(|a| a == name)
            .and_then(|i| cmd.get(i + 1))
            .cloned()
            .unwrap_or_default()
    };
    if cmd.get(1).map(String::as_str) == Some("run-submit") {
        let file = Path::new(&arg("--path"))
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        return format!("submit {file} ({})", arg("--profile"));
    }
    if cmd.get(1).map(String::as_str) == Some("run-screenshots") {
        return format!("screenshots {} ({})", arg("--platform"), arg("--locale"));
    }
    if cmd.get(1).map(String::as_str) == Some("run-listing") {
        return format!(
            "{} {} listing ({})",
            arg("--action"),
            arg("--platform"),
            arg("--profile")
        );
    }
    if cmd.get(1).map(String::as_str) == Some("run-promote") {
        let rollout = match arg("--rollout") {
            r if r.is_empty() => String::new(),
            r => format!(" at {r}"),
        };
        return format!(
            "promote {} to {}{rollout} ({})",
            arg("--platform"),
            arg("--to"),
            arg("--profile")
        );
    }
    if cmd.get(1).map(String::as_str) == Some("run-build") {
        let flags: String = cmd
            .iter()
            .filter(|a| *a == "--simulator" || *a == "--apk" || *a == "--submit")
            .map(|a| format!(" {a}"))
            .collect();
        let at = match arg("--git-ref") {
            r if r.is_empty() => String::new(),
            r => format!(" at {r}"),
        };
        let verb = if cmd.iter().any(|a| a == "--release") {
            "release"
        } else {
            "build"
        };
        return format!(
            "{verb} {}{at} ({}){flags}",
            arg("--platform"),
            arg("--profile")
        );
    }
    cmd.join(" ")
}

fn parse_limit(s: &str) -> Result<(String, usize), String> {
    let (lane, n) = s.split_once('=').ok_or("expected lane=N")?;
    let n: usize = n.parse().map_err(|_| format!("{n:?} is not a number"))?;
    if n == 0 {
        return Err("limit must be at least 1".into());
    }
    Ok((lane.to_string(), n))
}

/// Parses --at into unix seconds, relative to `now`.
fn parse_at(s: &str, now: DateTime<Local>) -> Result<i64> {
    let bad = || {
        anyhow::anyhow!("can't parse --at {s:?}; use +10m, 21:30, \"2026-11-20 21:30\" or RFC 3339")
    };
    if let Some(rel) = s.strip_prefix('+') {
        let unit = rel.chars().last().ok_or_else(bad)?;
        let n: i64 = rel[..rel.len() - unit.len_utf8()]
            .parse()
            .map_err(|_| bad())?;
        let mult = match unit {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            _ => return Err(bad()),
        };
        return Ok(now.timestamp() + n * mult);
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.timestamp());
    }
    for f in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(s, f) {
            return Local
                .from_local_datetime(&n)
                .earliest()
                .map(|t| t.timestamp())
                .ok_or_else(bad);
        }
    }
    if let Ok(t) = NaiveTime::parse_from_str(s, "%H:%M") {
        // A bare time means its next occurrence.
        let mut at = now.date_naive().and_time(t);
        if at <= now.naive_local() {
            at += chrono::Duration::days(1);
        }
        return Local
            .from_local_datetime(&at)
            .earliest()
            .map(|t| t.timestamp())
            .ok_or_else(bad);
    }
    Err(bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_at_a_ref_says_which() {
        let cmd = |extra: &[&str]| -> Vec<String> {
            [
                "lb",
                "run-build",
                "--platform",
                "android",
                "--profile",
                "production",
            ]
            .iter()
            .chain(extra)
            .map(|s| s.to_string())
            .collect()
        };
        assert_eq!(display_cmd(&cmd(&[])), "build android (production)");
        assert_eq!(
            display_cmd(&cmd(&["--submit", "--git-ref", "v1.1.0"])),
            "build android at v1.1.0 (production) --submit"
        );
        assert_eq!(
            display_cmd(&cmd(&["--release", "--git-ref", "v2"])),
            "release android at v2 (production)"
        );
    }

    #[test]
    fn parse_at_forms() {
        let now = Local.with_ymd_and_hms(2026, 11, 18, 20, 0, 0).unwrap();
        assert_eq!(parse_at("+10m", now).unwrap(), now.timestamp() + 600);
        assert_eq!(parse_at("+2h", now).unwrap(), now.timestamp() + 7200);
        assert_eq!(parse_at("21:30", now).unwrap(), now.timestamp() + 5400);
        // Already past today, so tomorrow.
        assert_eq!(parse_at("19:00", now).unwrap(), now.timestamp() + 23 * 3600);
        assert_eq!(
            parse_at("2026-11-18 21:00", now).unwrap(),
            now.timestamp() + 3600
        );
        assert_eq!(
            parse_at("2026-11-18T20:00:00Z", now).unwrap(),
            1_795_032_000
        );
        for bad in ["", "+", "+10", "+10x", "+m", "tomorrow", "25:00"] {
            assert!(parse_at(bad, now).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn limits() {
        assert_eq!(parse_limit("ios=1").unwrap(), ("ios".into(), 1));
        assert!(parse_limit("ios=0").is_err());
        assert!(parse_limit("ios").is_err());
    }
}
