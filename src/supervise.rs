//! `launchbay supervise`: the process the daemon starts for every job. It runs the job's command
//! and writes how it ended to a status file, so a job outlives a daemon restart: the next daemon
//! adopts the still-running supervisor and reads the file when it exits, instead of killing it.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// How a job's command ended.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Outcome {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

impl Outcome {
    pub fn of(s: ExitStatus) -> Self {
        Self {
            code: s.code(),
            signal: s.signal(),
        }
    }

    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

pub fn status_path(home: &Path, id: i64) -> PathBuf {
    home.join("status").join(format!("{id}.json"))
}

pub fn read(path: &Path) -> Option<Outcome> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write(path: &Path, o: Outcome) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&o)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

extern "C" fn ignore(_: libc::c_int) {}

/// Runs `cmd` to the end, records its outcome in `status`, and exits the way it did.
pub fn run(status: &Path, cmd: &[String]) -> Result<()> {
    // Cancel signals the whole process group. The supervisor must live to record the result, but
    // SIG_IGN would be inherited by the command; a handler is reset to the default by exec.
    let handler = ignore as extern "C" fn(libc::c_int) as libc::sighandler_t;
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGHUP, handler);
    }
    let (prog, args) = cmd.split_first().context("supervise needs a command")?;
    let outcome = match std::process::Command::new(prog).args(args).status() {
        Ok(s) => Outcome::of(s),
        Err(e) => {
            eprintln!("could not start {prog:?}: {e}");
            Outcome {
                code: Some(127),
                signal: None,
            }
        }
    };
    if let Some(dir) = status.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write(status, outcome).with_context(|| format!("recording {}", status.display()))?;
    std::process::exit(match outcome {
        Outcome { code: Some(c), .. } => c,
        Outcome {
            signal: Some(n), ..
        } => 128 + n,
        _ => 1,
    })
}
