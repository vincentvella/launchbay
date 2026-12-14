mod build;
mod daemon;
mod db;
mod launch_test;
mod listing;
mod procs;
mod prune;
mod screenshots;
mod secrets;
mod service;
#[cfg(test)]
mod settings_doc;
mod submit;
mod supervise;
mod tags;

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
        } => {
            let project = fs::canonicalize(project.unwrap_or(std::env::current_dir()?))?;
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
        } => {
            let project = fs::canonicalize(project.unwrap_or(std::env::current_dir()?))?;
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
