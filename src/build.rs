//! The build pipeline. The daemon runs it as `launchbay run-build` inside the job's process
//! group, so its stdout is the job log and a cancel stops xcodebuild/gradle with it.
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

pub struct BuildArgs {
    pub platform: String,
    pub profile: String,
    pub project: PathBuf,
    pub simulator: bool,
    pub apk: bool,
}

/// The subset of an eas.json build profile launchbay honours.
#[derive(Default, Debug, PartialEq)]
pub struct Profile {
    pub env: HashMap<String, String>,
    pub simulator: bool,
    pub configuration: Option<String>,
    pub scheme: Option<String>,
    pub apk: bool,
    pub gradle_command: Option<String>,
    pub internal: bool,
}

/// Reads build profile `name` from the project's eas.json, following `extends`.
/// Without an eas.json every profile is the defaults.
pub fn load_profile(project: &Path, name: &str) -> Result<Profile> {
    profile_from(&load_section(project, "build", name)?)
}

/// Profile `name` from eas.json's `section` ("build" or "submit"), with `extends` applied.
/// No eas.json, or no such section, gives an empty object.
pub fn load_section(project: &Path, section: &str, name: &str) -> Result<Value> {
    let path = project.join("eas.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Value::Object(Default::default()));
    };
    let json: Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if json[section].is_null() {
        return Ok(Value::Object(Default::default()));
    }
    resolve(&json[section], name, 0).with_context(|| format!("eas.json {section} profiles"))
}

fn profile_from(p: &Value) -> Result<Profile> {
    let mut env = HashMap::new();
    for (k, v) in p["env"].as_object().into_iter().flatten() {
        let v = v
            .as_str()
            .with_context(|| format!("eas.json env {k} must be a string"))?;
        env.insert(k.clone(), v.to_string());
    }
    let s = |v: &Value| v.as_str().map(String::from);
    Ok(Profile {
        env,
        simulator: p["ios"]["simulator"].as_bool().unwrap_or(false),
        configuration: s(&p["ios"]["buildConfiguration"]),
        scheme: s(&p["ios"]["scheme"]),
        apk: p["android"]["buildType"].as_str() == Some("apk"),
        gradle_command: s(&p["android"]["gradleCommand"]),
        internal: p["distribution"].as_str() == Some("internal"),
    })
}

fn resolve(build: &Value, name: &str, depth: usize) -> Result<Value> {
    if depth > 10 {
        bail!("eas.json: `extends` loops through profile {name:?}");
    }
    let Some(p) = build.get(name) else {
        let names: Vec<_> = build
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        bail!("no profile {name:?} (it has: {})", names.join(", "));
    };
    let mut base = match p["extends"].as_str() {
        Some(parent) => resolve(build, parent, depth + 1)?,
        None => Value::Object(Default::default()),
    };
    merge(&mut base, p);
    Ok(base)
}

/// Objects merge key by key; anything else in `over` replaces `base`.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// Builds and returns the artifact path.
pub fn run(a: BuildArgs) -> Result<PathBuf> {
    let job = std::env::var("LAUNCHBAY_JOB_ID")
        .context("run-build is meant to be started by the daemon")?;
    let home = crate::home();
    let mut profile = load_profile(&a.project, &a.profile)?;
    profile.simulator |= a.simulator;
    profile.apk |= a.apk;

    // Build from a private copy so an iOS and an Android build of the same app can run at once
    // without fighting over node_modules, and the user's tree never gets build output.
    let repo = git_root(&a.project)?;
    let rel = a
        .project
        .strip_prefix(&repo)
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let work = home.join("work").join(&job);
    step(&format!(
        "Copying {} (tracked + unignored files)",
        repo.display()
    ));
    copy_tree(&repo, &work)?;
    let app = work.join(&rel);

    let mut env = profile.env.clone();
    env.insert("CI".into(), "1".into());
    let (pm, pm_dir) = PackageManager::detect(&app, &work)?;
    step(&format!("Installing dependencies with {}", pm.name()));
    sh(pm.install(), &pm_dir, &env)?;

    // Same rule as EAS: a committed native folder means a bare project, so don't regenerate it.
    let native = if a.platform == "ios" {
        "ios"
    } else {
        "android"
    };
    let bare = !git(
        &repo,
        &["ls-files", rel.join(native).to_str().unwrap_or(native)],
    )?
    .trim()
    .is_empty();
    if !bare {
        step(&format!("expo prebuild --platform {native}"));
        let mut cmd = pm.exec("expo");
        cmd.extend(["prebuild".into(), "--platform".into(), native.into()]);
        sh(cmd, &app, &env)?;
    }

    let out = home.join("artifacts").join(&job);
    fs::create_dir_all(&out)?;
    let artifact = match a.platform.as_str() {
        "ios" => build_ios(&app, &profile, &out, &env, bare)?,
        "android" => build_android(&app, &profile, &out, &env)?,
        p => bail!("unknown platform {p:?}"),
    };
    step(&format!("artifact: {}", artifact.display()));
    Ok(artifact)
}

fn build_ios(
    app: &Path,
    p: &Profile,
    out: &Path,
    env: &HashMap<String, String>,
    bare: bool,
) -> Result<PathBuf> {
    let ios = app.join("ios");
    if bare && ios.join("Podfile").exists() {
        step("pod install");
        sh(vec!["pod".into(), "install".into()], &ios, env)?;
    }
    let workspace = find_ext(&ios, "xcworkspace")?.context("no .xcworkspace in ios/")?;
    let scheme = match &p.scheme {
        Some(s) => s.clone(),
        None => default_scheme(&workspace)?,
    };
    let config = p.configuration.clone().unwrap_or_else(|| "Release".into());
    let build = app.join("build");
    let ws = workspace.to_string_lossy().into_owned();
    let mut xc = vec![
        "xcodebuild",
        "-workspace",
        &ws,
        "-scheme",
        &scheme,
        "-configuration",
        &config,
    ]
    .into_iter()
    .map(String::from)
    .collect::<Vec<_>>();
    xc.push("COMPILER_INDEX_STORE_ENABLE=NO".into());

    if p.simulator {
        step(&format!("xcodebuild {scheme} ({config}, simulator)"));
        let dd = build.join("dd");
        xc.extend(
            [
                "-sdk",
                "iphonesimulator",
                "-destination",
                "generic/platform=iOS Simulator",
            ]
            .map(String::from),
        );
        xc.extend([
            "-derivedDataPath".into(),
            dd.to_string_lossy().into(),
            "CODE_SIGNING_ALLOWED=NO".into(),
            "build".into(),
        ]);
        sh(xc, app, env)?;
        let products = dd.join(format!("Build/Products/{config}-iphonesimulator"));
        let built = find_ext(&products, "app")?.context("simulator build produced no .app")?;
        let dest = out.join(built.file_name().unwrap());
        sh(
            vec![
                "ditto".into(),
                built.to_string_lossy().into(),
                dest.to_string_lossy().into(),
            ],
            app,
            env,
        )?;
        return Ok(dest);
    }

    // Device build: automatic signing with whatever Apple account Xcode is signed in to.
    let team = std::env::var("LAUNCHBAY_APPLE_TEAM_ID").ok();
    let archive = build.join(format!("{scheme}.xcarchive"));
    step(&format!("xcodebuild archive {scheme} ({config})"));
    xc.extend(
        [
            "-destination",
            "generic/platform=iOS",
            "-allowProvisioningUpdates",
            "-archivePath",
        ]
        .map(String::from),
    );
    xc.push(archive.to_string_lossy().into());
    if let Some(t) = &team {
        xc.push(format!("DEVELOPMENT_TEAM={t}"));
    }
    xc.push("archive".into());
    sh(xc, app, env)?;

    step("xcodebuild -exportArchive");
    let plist = build.join("ExportOptions.plist");
    fs::write(
        &plist,
        export_options(
            if p.internal {
                "release-testing"
            } else {
                "app-store-connect"
            },
            team.as_deref(),
        ),
    )?;
    let export = build.join("export");
    sh(
        [
            "xcodebuild",
            "-exportArchive",
            "-allowProvisioningUpdates",
            "-archivePath",
            &archive.to_string_lossy(),
            "-exportPath",
            &export.to_string_lossy(),
            "-exportOptionsPlist",
            &plist.to_string_lossy(),
        ]
        .map(String::from)
        .to_vec(),
        app,
        env,
    )?;
    let ipa = find_ext(&export, "ipa")?.context("export produced no .ipa")?;
    let dest = out.join(ipa.file_name().unwrap());
    fs::copy(&ipa, &dest)?;
    Ok(dest)
}

fn export_options(method: &str, team: Option<&str>) -> String {
    let team = team
        .map(|t| format!("  <key>teamID</key><string>{t}</string>\n"))
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>{method}</string>
  <key>signingStyle</key><string>automatic</string>
{team}</dict>
</plist>
"#
    )
}

fn default_scheme(workspace: &Path) -> Result<String> {
    let out = capture(
        Command::new("xcodebuild")
            .args(["-list", "-json", "-workspace"])
            .arg(workspace),
    )?;
    let json: Value = serde_json::from_str(&out).context("parsing xcodebuild -list")?;
    let schemes: Vec<&str> = json["workspace"]["schemes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    // Pods schemes come along with the workspace; the app scheme matches the project file's name.
    let project = find_ext(workspace.parent().unwrap(), "xcodeproj")?
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
    project
        .filter(|name| schemes.contains(&name.as_str()))
        .or_else(|| {
            schemes
                .iter()
                .find(|s| !s.ends_with("Tests") && !s.starts_with("Pods"))
                .map(|s| s.to_string())
        })
        .context("no app scheme in the workspace; set ios.scheme in eas.json")
}

fn build_android(
    app: &Path,
    p: &Profile,
    out: &Path,
    env: &HashMap<String, String>,
) -> Result<PathBuf> {
    let android = app.join("android");
    let task = p.gradle_command.clone().unwrap_or_else(|| {
        if p.apk {
            ":app:assembleRelease"
        } else {
            ":app:bundleRelease"
        }
        .into()
    });
    let mut cmd = vec!["./gradlew".to_string()];
    cmd.extend(task.split_whitespace().map(String::from));
    // No daemon: a cancel must stop gradle entirely, and per-job workdirs would each spawn one.
    cmd.push("--no-daemon".into());

    let mut env = env.clone();
    match std::env::var("LAUNCHBAY_ANDROID_KEYSTORE") {
        Ok(keystore) => {
            let need = |k: &str| {
                std::env::var(k).with_context(|| {
                    format!("LAUNCHBAY_ANDROID_KEYSTORE is set, so {k} is required")
                })
            };
            let store_pw = need("LAUNCHBAY_ANDROID_KEYSTORE_PASSWORD")?;
            let key_pw = std::env::var("LAUNCHBAY_ANDROID_KEY_PASSWORD")
                .unwrap_or_else(|_| store_pw.clone());
            // Android Studio's injected-signing properties, passed through the environment so the
            // passwords never appear in `ps`.
            for (k, v) in [
                ("store.file", keystore),
                ("store.password", store_pw),
                ("key.alias", need("LAUNCHBAY_ANDROID_KEY_ALIAS")?),
                ("key.password", key_pw),
            ] {
                env.insert(
                    format!("ORG_GRADLE_PROJECT_android.injected.signing.{k}"),
                    v,
                );
            }
        }
        Err(_) => println!(
            "note: no LAUNCHBAY_ANDROID_KEYSTORE set, so this is signed with the project's own release \
             config (the Expo template uses the debug key, which Play rejects)"
        ),
    }

    step(&format!("gradle {task}"));
    sh(cmd, &android, &env)?;
    let ext = if task.contains("bundle") {
        "aab"
    } else {
        "apk"
    };
    let built = newest_with_ext(&android.join("app/build/outputs"), ext)?
        .with_context(|| format!("gradle produced no .{ext}"))?;
    let dest = out.join(built.file_name().unwrap());
    fs::copy(&built, &dest)?;
    Ok(dest)
}

enum PackageManager {
    Bun,
    Pnpm,
    Yarn,
    Npm,
}

impl PackageManager {
    /// Finds the nearest lockfile from the app dir up to the workdir root (monorepos keep it at the root).
    fn detect(app: &Path, root: &Path) -> Result<(Self, PathBuf)> {
        for dir in app.ancestors() {
            for (file, pm) in [
                ("bun.lock", Self::Bun),
                ("bun.lockb", Self::Bun),
                ("pnpm-lock.yaml", Self::Pnpm),
                ("yarn.lock", Self::Yarn),
                ("package-lock.json", Self::Npm),
            ] {
                if dir.join(file).exists() {
                    return Ok((pm, dir.to_path_buf()));
                }
            }
            if dir == root {
                break;
            }
        }
        bail!("no lockfile found; commit bun.lock, package-lock.json, yarn.lock or pnpm-lock.yaml")
    }

    fn name(&self) -> &str {
        match self {
            Self::Bun => "bun",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Npm => "npm",
        }
    }

    fn install(&self) -> Vec<String> {
        match self {
            Self::Npm => vec!["npm".into(), "ci".into()],
            _ => vec![
                self.name().into(),
                "install".into(),
                "--frozen-lockfile".into(),
            ],
        }
    }

    fn exec(&self, bin: &str) -> Vec<String> {
        let pre: &[&str] = match self {
            Self::Bun => &["bunx"],
            Self::Pnpm => &["pnpm", "exec"],
            Self::Yarn => &["yarn"],
            Self::Npm => &["npx"],
        };
        pre.iter()
            .map(|s| s.to_string())
            .chain([bin.to_string()])
            .collect()
    }
}

fn step(msg: &str) {
    println!("\n==> {msg}");
}

fn sh(cmd: Vec<String>, cwd: &Path, env: &HashMap<String, String>) -> Result<()> {
    println!("$ {}", cmd.join(" "));
    let status = Command::new(&cmd[0])
        .args(&cmd[1..])
        .current_dir(cwd)
        .envs(env)
        .status()
        .with_context(|| format!("could not run {}", cmd[0]))?;
    if !status.success() {
        bail!("{} failed ({status})", cmd[0]);
    }
    Ok(())
}

fn capture(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("could not run {:?}", cmd.get_program()))?;
    if !out.status.success() {
        bail!(
            "{:?} failed: {}",
            cmd.get_program(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    capture(Command::new("git").arg("-C").arg(repo).args(args))
}

fn git_root(project: &Path) -> Result<PathBuf> {
    let root = git(project, &["rev-parse", "--show-toplevel"])
        .context("launchbay builds a git checkout; run `git init` first")?;
    Ok(PathBuf::from(root.trim()))
}

/// Copies tracked and untracked-but-not-ignored files, like EAS does. Ignored files such as
/// .env.local are left behind; put build env in eas.json instead.
fn copy_tree(repo: &Path, dst: &Path) -> Result<()> {
    let out = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(repo)
        .output()?;
    if !out.status.success() {
        bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for rel in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let rel = Path::new(OsStr::from_bytes(rel));
        let (src, to) = (repo.join(rel), dst.join(rel));
        let Ok(meta) = fs::symlink_metadata(&src) else {
            continue; // deleted in the working tree but still in the index
        };
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        if meta.file_type().is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&src)?, &to)?;
        } else if meta.is_file() {
            fs::copy(&src, &to).with_context(|| format!("copying {}", rel.display()))?;
        } // a directory here is a submodule; not supported yet
    }
    Ok(())
}

fn find_ext(dir: &Path, ext: &str) -> Result<Option<PathBuf>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.extension() == Some(OsStr::new(ext)) {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

fn newest_with_ext(dir: &Path, ext: &str) -> Result<Option<PathBuf>> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension() == Some(OsStr::new(ext)) {
                let t = p.metadata()?.modified()?;
                if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
                    best = Some((t, p));
                }
            }
        }
    }
    Ok(best.map(|(_, p)| p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn profiles_follow_extends() {
        let build = json!({
            "base": { "env": { "A": "1", "B": "base" }, "android": { "buildType": "apk" } },
            "preview": { "extends": "base", "distribution": "internal", "env": { "B": "preview" }, "ios": { "simulator": true } },
            "loop1": { "extends": "loop2" },
            "loop2": { "extends": "loop1" }
        });
        let p = profile_from(&resolve(&build, "preview", 0).unwrap()).unwrap();
        assert_eq!(p.env["A"], "1");
        assert_eq!(p.env["B"], "preview");
        assert!(p.apk && p.simulator && p.internal);
        assert!(
            resolve(&build, "missing", 0)
                .unwrap_err()
                .to_string()
                .contains("base")
        );
        assert!(resolve(&build, "loop1", 0).is_err());
        assert_eq!(profile_from(&json!({})).unwrap(), Profile::default());
    }

    #[test]
    fn export_options_method_and_team() {
        assert!(
            export_options("app-store-connect", None)
                .contains("<string>app-store-connect</string>")
        );
        assert!(!export_options("app-store-connect", None).contains("teamID"));
        assert!(
            export_options("release-testing", Some("ABCDE12345"))
                .contains("<string>ABCDE12345</string>")
        );
    }
}
