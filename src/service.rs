//! `launchbay service`: run the daemon as a launchd agent, so it starts at login, restarts if it
//! dies, and is there for the packaged app, which can't start it with a usable environment.
use anyhow::{Context, Result, bail};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

const LABEL: &str = "com.vincentvella.launchbay.daemon";

/// What builds need from the shell: tools on PATH, the Android and Java homes, and Launchbay's
/// own settings. launchd starts agents with almost none of it.
fn captured_env() -> Vec<(String, String)> {
    const KEEP: [&str; 5] = [
        "PATH",
        "JAVA_HOME",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
        "LANG",
    ];
    let mut env: Vec<_> = std::env::vars()
        .filter(|(k, _)| {
            KEEP.contains(&k.as_str()) || (k.starts_with("LAUNCHBAY_") && k != "LAUNCHBAY_JOB_ID")
        })
        .collect();
    env.sort();
    env
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist(args: &[String], env: &[(String, String)], log: &str) -> String {
    let args: String = args
        .iter()
        .map(|a| format!("<string>{}</string>", esc(a)))
        .collect();
    let env: String = env
        .iter()
        .map(|(k, v)| format!("\n    <key>{}</key><string>{}</string>", esc(k), esc(v)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>{args}</array>
  <key>EnvironmentVariables</key>
  <dict>{env}
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        log = esc(log)
    )
}

/// The environment the installed agent runs with, from its plist; empty when there's none.
pub fn installed_env() -> std::collections::BTreeMap<String, String> {
    let Ok(path) = plist_path() else {
        return Default::default();
    };
    let out = Command::new("plutil")
        .args(["-extract", "EnvironmentVariables", "json", "-o", "-"])
        .arg(&path)
        .output();
    out.ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default()
}

/// Restarts the installed agent, so it rereads its settings. False when it isn't installed.
pub fn restart() -> Result<bool> {
    if !plist_path()?.is_file() {
        return Ok(false);
    }
    let ok = Command::new("launchctl")
        .args(["kickstart", "-k", &format!("{}/{LABEL}", domain()?)])
        .status()?
        .success();
    Ok(ok)
}

/// The program the installed service runs, if one is installed.
pub fn program() -> Option<PathBuf> {
    let out = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :ProgramArguments:0"])
        .arg(plist_path().ok()?)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

fn plist_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(format!("Library/LaunchAgents/{LABEL}.plist")))
}

fn domain() -> Result<String> {
    let uid = Command::new("id").arg("-u").output()?.stdout;
    Ok(format!("gui/{}", String::from_utf8(uid)?.trim()))
}

/// Writes the agent and (re)loads it. `daemon_args` go after `launchbay daemon`.
pub fn install(home: &std::path::Path, daemon_args: &[String]) -> Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    if exe.components().any(|c| c.as_os_str() == "target") {
        eprintln!(
            "note: the agent will run {} (a cargo build output); `cargo install --path .` gives it a stable home",
            exe.display()
        );
    }
    let mut args = vec![exe.to_string_lossy().into_owned(), "daemon".into()];
    args.extend(daemon_args.iter().cloned());
    let env = captured_env();
    let log = home.join("daemon.log");
    let path = plist_path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, plist(&args, &env, &log.to_string_lossy()))?;
    // Holds key paths and ids, not keys, but there's no reason for anyone else to read it.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;

    let domain = domain()?;
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{LABEL}")])
        .output(); // not loaded yet is fine
    let out = Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&path)
        .output()
        .context("could not run launchctl")?;
    if !out.status.success() {
        bail!(
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    println!("installed {} ({})", path.display(), args[1..].join(" "));
    println!("environment from this shell: {}", names.join(", "));
    if !names.iter().any(|n| n.starts_with("LAUNCHBAY_")) {
        println!(
            "no LAUNCHBAY_* settings in this shell: if you keep upload credentials in them, export \
             them in ~/.zprofile or ~/.zshrc (the app's Set up reads your login shell) and rerun this, \
             or keep them in the submit profile"
        );
    }
    println!("log: {}", log.display());
    println!("rerun this after changing those settings; `launchbay service uninstall` removes it");
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{}/{LABEL}", domain()?)])
        .output();
    let path = plist_path()?;
    match fs::remove_file(&path) {
        Ok(()) => println!("removed {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("not installed"),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_escapes_and_lints() {
        let p = plist(
            &[
                "/bin/launchbay".into(),
                "daemon".into(),
                "--limit".into(),
                "android=2".into(),
            ],
            &[("PATH".into(), "/a&b:/usr/bin".into())],
            "/tmp/<log>",
        );
        assert!(p.contains("<string>/a&amp;b:/usr/bin</string>"));
        assert!(p.contains("<string>android=2</string>"));
        let f = std::env::temp_dir().join(format!("launchbay-plist-{}.plist", std::process::id()));
        fs::write(&f, &p).unwrap();
        // plutil is macOS-only; CI's Linux runner checks the escaping above and skips this.
        let lint = Command::new("plutil").arg("-lint").arg(&f).status();
        let _ = fs::remove_file(&f);
        if let Ok(status) = lint {
            assert!(status.success(), "plutil rejected:\n{p}");
        }
    }
}
