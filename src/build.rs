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
    /// Build this tag, branch or commit (its committed files) instead of the working tree.
    pub git_ref: Option<String>,
    /// Build only if the native layer changed since a successful build of this app, platform and
    /// profile; otherwise publish the JS as an OTA update to the profile's channel.
    pub release: bool,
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
    pub ios_export: IosExport,
    /// The EAS Update channel the build asks expo-updates for.
    pub channel: Option<String>,
    /// The EAS environment whose variables the build gets: `environment`, else EAS's default for
    /// the profile (development for a development client, preview for internal, else production).
    pub environment: String,
}

/// How a device build is signed and exported, from eas.json: `ios.enterpriseProvisioning:
/// "universal"` is in-house, `distribution: "internal"` is ad hoc, or development with
/// `developmentClient` (EAS signs those ad hoc too, but Xcode's development profiles are what most
/// Macs have), and anything else is the App Store.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum IosExport {
    #[default]
    AppStore,
    AdHoc,
    Development,
    Enterprise,
}

impl IosExport {
    /// The profile kind ios_signing.rb looks for.
    fn kind(self) -> &'static str {
        match self {
            Self::AppStore => "app-store",
            Self::AdHoc => "ad-hoc",
            Self::Development => "development",
            Self::Enterprise => "enterprise",
        }
    }

    /// xcodebuild -exportArchive's method (Xcode 15.3+ names).
    fn method(self) -> &'static str {
        match self {
            Self::AppStore => "app-store-connect",
            Self::AdHoc => "release-testing",
            Self::Development => "debugging",
            Self::Enterprise => "enterprise",
        }
    }
}

/// Reads build profile `name` from the project's eas.json, following `extends`.
/// Without an eas.json every profile is the defaults.
pub fn load_profile(project: &Path, name: &str) -> Result<Profile> {
    profile_from(&load_section(project, "build", name)?)
}

/// The project's build settings: launchbay.toml if it has one (for apps without Expo), else
/// eas.json. Both have the same shape: `build` and `submit` tables of named profiles. Returns
/// the file name too, for messages; no file gives an empty object.
pub fn load_settings(project: &Path) -> Result<(&'static str, Value)> {
    let toml_path = project.join("launchbay.toml");
    if let Ok(text) = fs::read_to_string(&toml_path) {
        let v =
            toml::from_str(&text).with_context(|| format!("parsing {}", toml_path.display()))?;
        return Ok(("launchbay.toml", v));
    }
    let path = project.join("eas.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(("eas.json", Value::Object(Default::default())));
    };
    let v = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(("eas.json", v))
}

/// Profile `name` from the settings' `section` ("build" or "submit"), with `extends` applied.
/// No settings file, or no such section, gives an empty object.
pub fn load_section(project: &Path, section: &str, name: &str) -> Result<Value> {
    let (file, json) = load_settings(project)?;
    if json[section].is_null() {
        return Ok(Value::Object(Default::default()));
    }
    resolve(&json[section], name, 0).with_context(|| format!("{file} {section} profiles"))
}

fn profile_from(p: &Value) -> Result<Profile> {
    let mut env = HashMap::new();
    for (k, v) in p["env"].as_object().into_iter().flatten() {
        let v = v
            .as_str()
            .with_context(|| format!("build profile env {k} must be a string"))?;
        env.insert(k.clone(), v.to_string());
    }
    let s = |v: &Value| v.as_str().map(String::from);
    let internal = p["distribution"].as_str() == Some("internal");
    let dev_client = p["developmentClient"].as_bool().unwrap_or(false);
    let ios_export = if p["ios"]["enterpriseProvisioning"].as_str() == Some("universal") {
        IosExport::Enterprise
    } else if internal && dev_client {
        IosExport::Development
    } else if internal {
        IosExport::AdHoc
    } else {
        IosExport::AppStore
    };
    Ok(Profile {
        env,
        simulator: p["ios"]["simulator"].as_bool().unwrap_or(false),
        // Like EAS, a development client builds Debug, which is what turns its dev launcher on.
        configuration: s(&p["ios"]["buildConfiguration"]).or(dev_client.then(|| "Debug".into())),
        scheme: s(&p["ios"]["scheme"]),
        apk: p["android"]["buildType"].as_str() == Some("apk"),
        gradle_command: s(&p["android"]["gradleCommand"])
            .or(dev_client.then(|| ":app:assembleDebug".into())),
        ios_export,
        channel: s(&p["channel"]),
        environment: s(&p["environment"]).unwrap_or_else(|| {
            if dev_client {
                "development"
            } else if internal {
                "preview"
            } else {
                "production"
            }
            .into()
        }),
    })
}

fn resolve(build: &Value, name: &str, depth: usize) -> Result<Value> {
    if depth > 10 {
        bail!("`extends` loops through profile {name:?}");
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
/// A build copies the app, installs node_modules and Pods and writes native output: gigabytes.
const MIN_FREE_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Bytes free to this user on the volume holding `path`.
fn free_bytes(path: &Path) -> Result<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        bail!(
            "statvfs {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }
    Ok(st.f_bavail as u64 * st.f_frsize as u64)
}

/// Fails before any work when the volume is nearly full, rather than deep inside xcodebuild or
/// Gradle with an error that doesn't say why.
fn check_free_space(home: &Path, need: u64) -> Result<()> {
    fs::create_dir_all(home)?;
    let free = free_bytes(home)?;
    if free < need {
        bail!(
            "only {:.1} GB free on the volume holding {}; a build needs about {} GB. Free some space \
             (`launchbay prune` deletes old artifacts and logs) and retry",
            free as f64 / 1e9,
            home.display(),
            need / 1_000_000_000
        );
    }
    Ok(())
}

/// The build's artifact, or None when a release published an OTA update instead.
pub fn run(a: BuildArgs) -> Result<Option<PathBuf>> {
    let job = std::env::var("LAUNCHBAY_JOB_ID")
        .context("run-build is meant to be started by the daemon")?;
    let home = crate::home();
    check_free_space(&home, MIN_FREE_BYTES)?;
    let raw = load_section(&a.project, "build", &a.profile)?;
    let mut profile = profile_from(&raw)?;
    profile.simulator |= a.simulator;
    profile.apk |= a.apk;
    if a.release && profile.simulator {
        bail!("a release is for devices: it can't be a simulator build");
    }

    // Build from a private copy so an iOS and an Android build of the same app can run at once
    // without fighting over node_modules, and the user's tree never gets build output.
    let repo = git_root(&a.project)?;
    let rel = a
        .project
        .strip_prefix(&repo)
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let slot = Workdir::claim(&home.join("work"), &repo, &a.platform)?;
    let work = slot.path.clone();
    match &a.git_ref {
        Some(r) => {
            let commit = resolve_ref(&repo, r)?;
            step(&format!(
                "Exporting {r} ({}) from git",
                &commit[..commit.len().min(12)]
            ));
            copy_ref(&repo, &commit, &work)?;
        }
        None => {
            step(&format!(
                "Copying {} (tracked + unignored files)",
                repo.display()
            ));
            copy_tree(&repo, &work)?;
        }
    }
    let app = work.join(&rel);
    // A ref's own settings, not today's working tree's.
    if a.git_ref.is_some() {
        let raw = load_section(&app, "build", &a.profile)?;
        profile = Profile {
            simulator: profile.simulator,
            apk: profile.apk,
            ..profile_from(&raw)?
        };
    }

    let mut env = profile.env.clone();
    // Secrets fill in what the profile's env doesn't set.
    for (name, value) in crate::secrets::values(&home, &a.project)? {
        env.entry(name).or_insert(value);
    }
    env.insert("CI".into(), "1".into());
    // Lets an app config leave dev-only plugins out; EAS_BUILD did that on EAS.
    env.insert("EXPO_RELEASE".into(), "1".into());
    // A native app (no package.json) has no JS to install, prebuild or hook.
    let js = app.join("package.json").exists();
    let pm = if js {
        let (pm, pm_dir) = PackageManager::detect(&app, &work)?;
        Some((pm, pm_dir))
    } else if is_flutter(&app) {
        step("pubspec.yaml: a Flutter app");
        None
    } else {
        step("No package.json: a native project, so no JS install or prebuild");
        None
    };
    let flutter = !js && is_flutter(&app);
    let hooks = match &pm {
        Some((pm, _)) => Hooks::read(&app, pm, &a.platform, &a.profile),
        None => Hooks::none(),
    };
    hooks.run("eas-build-pre-install", &env)?;
    if let Some((pm, pm_dir)) = &pm {
        step(&format!("Installing dependencies with {}", pm.name()));
        sh(pm.install(), pm_dir, &env)?;
    }
    // Then, as on EAS, the app's EAS environment: the 1.2.1 caliburr builds went out without
    // their Supabase URL because launchbay never read it, and crashed on launch. Read in the
    // build's own copy, once its packages are in: an app.config needs them to say its EAS
    // project, and a build Mac's checkout never has them (so its builds skipped this unsaid).
    if app.join("eas.json").is_file() {
        if crate::submit::app_json(&app, "/expo/extra/eas/projectId").is_some() {
            for (name, value) in eas_env(&app, &profile.environment, &env, &home, &job)? {
                env.entry(name).or_insert(value);
            }
        } else {
            println!(
                "note: eas.json but no EAS project id in the app's config, so no EAS environment is pulled"
            );
        }
    }
    // Metro caches each module with the EXPO_PUBLIC_ values it inlined, and a changed value
    // doesn't miss that cache: caliburr's builds on the mini kept bundling an empty Supabase URL
    // cached from before it was pulled. So each set of values gets its own cache (Metro's lives
    // in TMPDIR): builds with the same values still share theirs.
    let metro = metro_tmpdir(&home, &env)?;
    env.insert("TMPDIR".into(), format!("{}/", metro.display()));

    // Before prebuild, as expo-updates computes it: generated native folders aren't inputs.
    let identity = if js && (a.platform == "ios" || a.platform == "android") {
        record_native_identity(&app, &work, &a.platform, &env, &home, &job)
    } else {
        None
    };
    if a.release {
        let db = crate::db::Db::open(&home.join("launchbay.db"))?;
        match release_match(&db, &a, job.parse()?, identity.as_ref())? {
            Ok(build) => {
                let Some((pm, _)) = &pm else {
                    bail!("an OTA update needs a JS app");
                };
                step(&format!(
                    "Native layer unchanged since job {build}: publishing an OTA update instead of building"
                ));
                publish_update(&app, pm, &a, &profile, &env)?;
                return Ok(None);
            }
            Err(why) => step(&format!("Building: {why}")),
        }
    }
    let build_number =
        if auto_increment(&raw, &a.platform) && !profile.simulator && a.platform != "web" {
            Some(next_build_number(&a, &app)?)
        } else {
            None
        };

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
    // A web export (store screenshots without a simulator) needs no native project.
    if let Some((pm, _)) = pm.as_ref().filter(|_| !bare && a.platform != "web") {
        step(&format!("expo prebuild --platform {native}"));
        let mut cmd = pm.exec("expo");
        cmd.extend(["prebuild".into(), "--platform".into(), native.into()]);
        sh(cmd, &app, &env)?;
    }

    if let Some(channel) = &profile.channel {
        set_update_channel(&app, native, channel)?;
    }
    // Prebuild runs pod install itself; a bare project's Pods are installed here, before
    // post-install, which is where EAS runs it too.
    // A native app is bare too: nothing to prebuild, so its own Podfile (if any) is installed.
    let ios = ios_root(&app);
    if flutter {
        flutter_prepare(&app, &a.platform, &profile, build_number, &env)?;
    } else if (bare || !js) && a.platform == "ios" && ios.join("Podfile").exists() {
        step("pod install");
        sh(vec!["pod".into(), "install".into()], &ios, &env)?;
    }
    hooks.run("eas-build-post-install", &env)?;

    let out = home.join("artifacts").join(&job);
    fs::create_dir_all(&out)?;
    // ccache's own counters are global, so overlapping builds would mix; this log is ours alone.
    let ccache_log = work.join("ccache-stats.log");
    env.insert("CCACHE_STATSLOG".into(), ccache_log.display().to_string());
    let built = (|| -> Result<PathBuf> {
        Ok(match a.platform.as_str() {
            "ios" if flutter && profile.simulator => flutter_simulator_app(&app, &out, &env)?,
            "ios" => {
                let team = apple_team(&a.project, &a.profile);
                // Flutter's build number went into Generated.xcconfig in flutter_prepare.
                let number = if flutter { None } else { build_number };
                let key = crate::submit::asc_key(&a.project, &a.profile);
                build_ios(&app, &profile, &out, &env, number, &team, key)?
            }
            "android" if flutter => {
                build_flutter_android(&app, &a.project, &profile, &out, &env, build_number)?
            }
            "android" => build_android(&app, &a.project, &profile, &out, &env, build_number)?,
            "web" => {
                let dest = out.join("web");
                step("expo export --platform web");
                let (pm, _) = pm
                    .as_ref()
                    .context("a web export needs a JS app (package.json)")?;
                let mut cmd = pm.exec("expo");
                cmd.extend(["export", "--platform", "web", "--output-dir"].map(String::from));
                cmd.push(dest.display().to_string());
                sh(cmd, &app, &env)?;
                dest
            }
            p => bail!("unknown platform {p:?}"),
        })
    })();
    let artifact = hooks.finish(built, &env)?;
    step(&format!("artifact: {}", artifact.display()));
    if let Some((hits, misses)) = fs::read_to_string(&ccache_log)
        .ok()
        .and_then(|log| ccache_counts(&log))
    {
        println!(
            "ccache: {hits} of {} native compiles were cache hits",
            hits + misses
        );
        let id: i64 = job.parse()?;
        crate::db::Db::open(&home.join("launchbay.db"))?.set_ccache(id, hits, misses)?;
    }
    Ok(Some(artifact))
}

/// What EAS Build does with a profile's `channel`: the native expo-updates config gets an
/// `expo-channel-name` request header, so the build asks EAS Update for that channel's updates.
/// An app without expo-updates configured is left alone, with a note.
fn set_update_channel(app: &Path, platform: &str, channel: &str) -> Result<()> {
    let header = serde_json::to_string(&serde_json::json!({ "expo-channel-name": channel }))?;
    match platform {
        "ios" => {
            let Some(plist) = expo_plist(&app.join("ios")) else {
                println!(
                    "note: channel {channel:?} set, but this app has no expo-updates config (Expo.plist)"
                );
                return Ok(());
            };
            step(&format!(
                "EAS Update channel {channel:?} in {}",
                plist.display()
            ));
            let status = Command::new("plutil")
                .args(["-replace", "EXUpdatesRequestHeaders", "-json", &header])
                .arg(&plist)
                .status()?;
            if !status.success() {
                bail!("plutil could not set the channel in {}", plist.display());
            }
        }
        "android" => {
            let manifest = app.join("android/app/src/main/AndroidManifest.xml");
            let xml = fs::read_to_string(&manifest).unwrap_or_default();
            let Some(updated) = with_channel_header(&xml, &header) else {
                println!(
                    "note: channel {channel:?} set, but this app has no expo-updates config (AndroidManifest.xml)"
                );
                return Ok(());
            };
            step(&format!(
                "EAS Update channel {channel:?} in {}",
                manifest.display()
            ));
            fs::write(&manifest, updated)?;
        }
        _ => {}
    }
    Ok(())
}

/// The app's Expo.plist with an EXUpdatesURL, outside Pods and build output.
fn expo_plist(ios: &Path) -> Option<PathBuf> {
    let mut stack = vec![ios.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).ok()?.flatten() {
            let p = e.path();
            let name = e.file_name();
            if p.is_dir()
                && !["Pods", "build", "DerivedData"].contains(&name.to_str().unwrap_or(""))
            {
                stack.push(p);
            } else if name == "Expo.plist"
                && fs::read_to_string(&p).is_ok_and(|t| t.contains("EXUpdatesURL"))
            {
                return Some(p);
            }
        }
    }
    None
}

const ANDROID_HEADERS_KEY: &str = "expo.modules.updates.UPDATES_CONFIGURATION_REQUEST_HEADERS_KEY";

/// `xml` with the request-headers meta-data set to `header` (replacing one already there), placed
/// after the update URL; None when the manifest doesn't configure expo-updates.
fn with_channel_header(xml: &str, header: &str) -> Option<String> {
    let value = header
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let line =
        format!(r#"<meta-data android:name="{ANDROID_HEADERS_KEY}" android:value="{value}"/>"#);
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    for l in xml.lines() {
        if l.contains(ANDROID_HEADERS_KEY) {
            continue;
        }
        out.push(l.to_string());
        if !placed && l.contains("expo.modules.updates.EXPO_UPDATE_URL") {
            let indent: String = l.chars().take_while(|c| c.is_whitespace()).collect();
            out.push(format!("{indent}{line}"));
            placed = true;
        }
    }
    placed.then(|| out.join("\n") + "\n")
}

/// EAS's build lifecycle hooks: package.json scripts EAS runs at fixed points in a build.
/// Launchbay runs the same ones at the same points, with the same EAS_BUILD_* variables.
struct Hooks {
    app: PathBuf,
    pm: String,
    scripts: Vec<String>,
    env: Vec<(String, String)>,
}

impl Hooks {
    /// No hooks: a native app has no package.json to define them.
    fn none() -> Self {
        Self {
            app: PathBuf::new(),
            pm: String::new(),
            scripts: vec![],
            env: vec![],
        }
    }

    fn read(app: &Path, pm: &PackageManager, platform: &str, profile: &str) -> Self {
        let pkg: Value = fs::read_to_string(app.join("package.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let scripts = pkg["scripts"]
            .as_object()
            .map(|m| {
                m.keys()
                    .filter(|k| k.starts_with("eas-build-"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        Self {
            app: app.to_path_buf(),
            pm: pm.name().to_string(),
            scripts,
            env: vec![
                ("EAS_BUILD_PLATFORM".into(), platform.into()),
                ("EAS_BUILD_PROFILE".into(), profile.into()),
            ],
        }
    }

    /// Runs `name` if the app defines it.
    fn run(&self, name: &str, env: &HashMap<String, String>) -> Result<()> {
        self.run_with(name, env, &[])
    }

    fn run_with(
        &self,
        name: &str,
        env: &HashMap<String, String>,
        extra: &[(&str, &str)],
    ) -> Result<()> {
        if !self.scripts.iter().any(|s| s == name) {
            return Ok(());
        }
        step(&format!("{} run {name}", self.pm));
        let mut env = env.clone();
        env.extend(self.env.iter().cloned());
        env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        sh(
            vec![self.pm.clone(), "run".into(), name.into()],
            &self.app,
            &env,
        )
        .with_context(|| format!("the {name} script failed"))
    }

    /// After the native build: eas-build-on-success or -on-error, then -on-complete with
    /// EAS_BUILD_STATUS. A failing on-success hook fails the build, as on EAS; a failing hook
    /// after a failed build is reported, but the build's own error is the one returned.
    fn finish(&self, built: Result<PathBuf>, env: &HashMap<String, String>) -> Result<PathBuf> {
        match built {
            Ok(artifact) => {
                self.run("eas-build-on-success", env)?;
                self.run_with(
                    "eas-build-on-complete",
                    env,
                    &[("EAS_BUILD_STATUS", "finished")],
                )?;
                Ok(artifact)
            }
            Err(e) => {
                for (name, extra) in [
                    ("eas-build-on-error", vec![]),
                    (
                        "eas-build-on-complete",
                        vec![("EAS_BUILD_STATUS", "errored")],
                    ),
                ] {
                    if let Err(hook) = self.run_with(name, env, &extra) {
                        eprintln!("{hook:#}");
                    }
                }
                Err(e)
            }
        }
    }
}

/// Hits and misses in a ccache stats log (CCACHE_STATSLOG): a `# file` line per compile, then its
/// counters. Compiles ccache couldn't cache at all (linking, odd flags) are neither. None if empty.
fn ccache_counts(log: &str) -> Option<(i64, i64)> {
    let (mut hits, mut misses) = (0, 0);
    for line in log.lines() {
        match line.trim() {
            "direct_cache_hit" | "preprocessed_cache_hit" => hits += 1,
            "cache_miss" => misses += 1,
            _ => {}
        }
    }
    (hits + misses > 0).then_some((hits, misses))
}

/// LAUNCHBAY_APPLE_TEAM_ID, else appleTeamId from the submit profile named like the build
/// profile, else from any submit profile. Empty means the signing script takes the team of the
/// keychain's distribution certificate.
fn apple_team(project: &Path, profile: &str) -> String {
    if let Ok(t) = std::env::var("LAUNCHBAY_APPLE_TEAM_ID") {
        return t;
    }
    let team = |p: &Value| p["ios"]["appleTeamId"].as_str().map(String::from);
    if let Some(t) = load_section(project, "submit", profile)
        .ok()
        .as_ref()
        .and_then(team)
    {
        return t;
    }
    let json = load_settings(project).map(|(_, v)| v).unwrap_or_default();
    json["submit"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .find_map(team)
        .unwrap_or_default()
}

/// eas.json's `autoIncrement`, where `ios`/`android` override the profile's top level.
fn auto_increment(raw: &Value, platform: &str) -> bool {
    let v = match &raw[platform]["autoIncrement"] {
        Value::Null => &raw["autoIncrement"],
        v => v,
    };
    !matches!(v, Value::Null | Value::Bool(false))
}

/// One past the store's latest build number. EAS keeps this counter on its servers; asking the
/// store instead needs no account and can't fall behind builds made elsewhere.
/// Fails the build when the store can't say: guessing the project's own number meant minutes of
/// building for an upload the store then rejected as a duplicate.
fn next_build_number(a: &BuildArgs, app: &Path) -> Result<u64> {
    step("Reading the latest build number from the store (autoIncrement)");
    let n = retry_transient(&[5, 15, 45], || {
        crate::submit::latest_build_number(&a.project, app, &a.profile, &a.platform)
    })
    .context(
        "couldn't read the latest build number from the store; fix the error above, or turn off \
         autoIncrement in the build profile to build with the project's own number",
    )?;
    println!("store has {n}; building {}", n + 1);
    Ok(n + 1)
}

/// A store hiccup worth waiting out: a 5xx, a 429, or a request that never got an answer.
fn transient(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}");
    text.contains("request failed")
        || text.contains("HTTP 429")
        || ["HTTP 500", "HTTP 502", "HTTP 503", "HTTP 504"]
            .iter()
            .any(|code| text.contains(code))
}

/// Runs `f`, and again after each delay (seconds) while it fails transiently.
pub(crate) fn retry_transient<T>(delays: &[u64], mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let mut delays = delays.iter();
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => match delays.next() {
                Some(&secs) if transient(&e) => {
                    println!("{e:#}\nretrying in {secs}s");
                    std::thread::sleep(std::time::Duration::from_secs(if cfg!(test) {
                        0
                    } else {
                        secs
                    }));
                }
                _ => return Err(e),
            },
        }
    }
}

fn build_ios(
    app: &Path,
    p: &Profile,
    out: &Path,
    env: &HashMap<String, String>,
    build_number: Option<u64>,
    team: &str,
    asc_key: Option<(PathBuf, String, String)>,
) -> Result<PathBuf> {
    let ios = ios_root(app);
    // A workspace when there is one (CocoaPods makes one), else the project (Swift packages only).
    let (flag, container) = match find_ext(&ios, "xcworkspace")? {
        Some(w) => ("-workspace", w),
        None => (
            "-project",
            find_ext(&ios, "xcodeproj")?
                .with_context(|| format!("no .xcworkspace or .xcodeproj in {}", ios.display()))?,
        ),
    };
    let scheme = match &p.scheme {
        Some(s) => s.clone(),
        None => default_scheme(flag, &container)?,
    };
    let config = p.configuration.clone().unwrap_or_else(|| "Release".into());
    let build = app.join("build");
    let ws = container.to_string_lossy().into_owned();
    let mut xc = vec![
        "xcodebuild",
        flag,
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

    if let Some(n) = build_number {
        // Sets CFBundleVersion in every target's Info.plist, so app extensions match the app.
        step(&format!("agvtool new-version {n}"));
        sh(
            ["xcrun", "agvtool", "new-version", "-all", &n.to_string()]
                .map(String::from)
                .to_vec(),
            &ios,
            env,
        )?;
    }
    let xcodeproj = find_ext(&ios, "xcodeproj")?
        .with_context(|| format!("no .xcodeproj in {}", ios.display()))?;
    let kind = p.ios_export.kind();
    step(&format!(
        "Signing every target with an installed {kind} profile"
    ));
    let script = build.join("ios_signing.rb");
    fs::create_dir_all(&build)?;
    fs::write(&script, include_str!("ios_signing.rb"))?;
    let signing: Value = serde_json::from_str(&capture(
        signing_ruby()
            .arg(&script)
            .arg(&xcodeproj)
            .arg(team)
            .arg(&config)
            .arg(kind)
            .current_dir(&ios)
            // Its per-target choices and errors go to the job log.
            .stderr(std::process::Stdio::inherit()),
    )?)
    .context("parsing the signing script's output")?;

    let archive = build.join(format!("{scheme}.xcarchive"));
    step(&format!("xcodebuild archive {scheme} ({config})"));
    xc.extend(["-destination", "generic/platform=iOS", "-archivePath"].map(String::from));
    xc.push(archive.to_string_lossy().into());
    xc.push("archive".into());
    sh(xc, app, env)?;

    step("xcodebuild -exportArchive");
    let plist = build.join("ExportOptions.plist");
    fs::write(&plist, export_options(p.ios_export.method(), &signing)?)?;
    let export = build.join("export");
    let mut cmd = [
        "xcodebuild",
        "-exportArchive",
        "-archivePath",
        &archive.to_string_lossy(),
        "-exportPath",
        &export.to_string_lossy(),
        "-exportOptionsPlist",
        &plist.to_string_lossy(),
    ]
    .map(String::from)
    .to_vec();
    // With the API key the export never asks Xcode's Apple ID account, which can sit expired.
    if let Some((path, id, issuer)) = asc_key {
        cmd.extend([
            "-authenticationKeyPath".into(),
            path.to_string_lossy().into_owned(),
            "-authenticationKeyID".into(),
            id,
            "-authenticationKeyIssuerID".into(),
            issuer,
        ]);
    }
    sh(cmd, app, &system_tools_first(env))?;
    let ipa = find_ext(&export, "ipa")?.context("export produced no .ipa")?;
    let dest = out.join(ipa.file_name().unwrap());
    fs::copy(&ipa, &dest)?;
    Ok(dest)
}

/// Export options from the signing script's choice: manual signing names the profile for each
/// bundle id; automatic (Xcode-managed profiles) lets Xcode find the installed ones.
fn export_options(method: &str, signing: &Value) -> Result<String> {
    let field = |k: &str| {
        signing[k]
            .as_str()
            .with_context(|| format!("signing script gave no {k}"))
    };
    if signing["style"].as_str() == Some("automatic") {
        return Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>{method}</string>
  <key>signingStyle</key><string>automatic</string>
  <key>teamID</key><string>{team}</string>
  <key>manageAppVersionAndBuildNumber</key><false/>
</dict>
</plist>
"#,
            team = field("team")?,
        ));
    }
    let mut profiles = String::new();
    for (bundle, uuid) in signing["profiles"].as_object().into_iter().flatten() {
        let uuid = uuid.as_str().context("profile UUID is not a string")?;
        profiles.push_str(&format!("    <key>{bundle}</key><string>{uuid}</string>\n"));
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>{method}</string>
  <key>signingStyle</key><string>manual</string>
  <key>teamID</key><string>{team}</string>
  <key>signingCertificate</key><string>{cert}</string>
  <key>provisioningProfiles</key>
  <dict>
{profiles}  </dict>
  <key>manageAppVersionAndBuildNumber</key><false/>
</dict>
</plist>
"#,
        team = field("team")?,
        cert = field("certificate")?,
    ))
}

/// A Ruby that can load the `xcodeproj` gem the signing script needs. A Homebrew CocoaPods (how a
/// build Mac gets it) keeps its gems in its own GEM_HOME, run by Homebrew's Ruby, out of reach of
/// the system `ruby`; a gem install (rbenv, say) is in reach of `ruby` itself.
fn signing_ruby() -> Command {
    let has_gem = |cmd: &mut Command| {
        cmd.args(["-e", "require 'xcodeproj'"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if has_gem(&mut Command::new("ruby")) {
        return Command::new("ruby");
    }
    let Some(prefix) =
        crate::runner::brew().and_then(|b| Some(b.parent()?.parent()?.to_path_buf()))
    else {
        return Command::new("ruby");
    };
    let (ruby, gems) = (
        prefix.join("opt/ruby/bin/ruby"),
        prefix.join("opt/cocoapods/libexec"),
    );
    if !has_gem(Command::new(&ruby).env("GEM_HOME", &gems)) {
        return Command::new("ruby"); // its own error then says what's missing
    }
    let mut cmd = Command::new(ruby);
    cmd.env("GEM_HOME", gems);
    cmd
}

/// The Xcode project's folder: `ios/` in an Expo or React Native app, else the app itself when
/// its `.xcodeproj` sits at the root (a native iOS app).
fn ios_root(app: &Path) -> PathBuf {
    let rn = app.join("ios");
    let has_project = |d: &Path| find_ext(d, "xcodeproj").ok().flatten().is_some();
    if !has_project(&rn) && has_project(app) {
        app.to_path_buf()
    } else {
        rn
    }
}

fn default_scheme(flag: &str, container: &Path) -> Result<String> {
    let out = capture(
        Command::new("xcodebuild")
            .args(["-list", "-json", flag])
            .arg(container),
    )?;
    let json: Value = serde_json::from_str(&out).context("parsing xcodebuild -list")?;
    let key = flag.trim_start_matches('-');
    let schemes: Vec<&str> = json[key]["schemes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    // Pods schemes come along with the workspace; the app scheme matches the project file's name.
    let project = find_ext(container.parent().unwrap(), "xcodeproj")?
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
    project
        .filter(|name| schemes.contains(&name.as_str()))
        .or_else(|| {
            schemes
                .iter()
                .find(|s| !s.ends_with("Tests") && !s.starts_with("Pods"))
                .map(|s| s.to_string())
        })
        .context("no app scheme in the workspace; set ios.scheme in the build profile")
}

fn build_android(
    app: &Path,
    project: &Path,
    p: &Profile,
    out: &Path,
    env: &HashMap<String, String>,
    build_number: Option<u64>,
) -> Result<PathBuf> {
    let android = android_root(app);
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
    // Every job builds in a fresh workdir, so without the shared build cache (~/.gradle/caches/
    // build-cache-1) each one recompiles all ~1000 tasks; relocatable task outputs come from there.
    cmd.push("--build-cache".into());

    let mut env = env.clone();
    // An app whose upload keystore is on EAS, or nowhere yet, gets one before it's signed.
    if let Err(e) = crate::android_keys::ensure_for_build(&crate::home(), project, &env) {
        println!("warning: couldn't get this app an Android upload keystore: {e:#}");
    }
    match upload_key(project)? {
        Some((source, key)) => {
            println!("signing with the upload key from {source}");
            // Android Studio's injected-signing properties, passed through the environment so the
            // passwords never appear in `ps`.
            for (k, v) in key {
                env.insert(
                    format!("ORG_GRADLE_PROJECT_android.injected.signing.{k}"),
                    v,
                );
            }
        }
        None => println!(
            "note: no credentials.json with an android keystore and no LAUNCHBAY_ANDROID_KEYSTORE, so \
             this is signed with the project's own release config (the Expo template uses the debug \
             key, which Play rejects)"
        ),
    }

    // React Native's native modules are CMake builds, which Gradle's build cache can't reuse, so
    // they dominate a warm build. ccache can, if paths are taken relative to the workdir and the
    // freshly copied headers' new mtimes are ignored. CMake 3.17+ reads the launcher from the env.
    if let Some(ccache) = which("ccache") {
        env.insert("CMAKE_C_COMPILER_LAUNCHER".into(), ccache.clone());
        env.insert("CMAKE_CXX_COMPILER_LAUNCHER".into(), ccache);
        env.insert("CCACHE_BASEDIR".into(), app.display().to_string());
        env.insert("CCACHE_NOHASHDIR".into(), "1".into());
        env.insert(
            "CCACHE_SLOPPINESS".into(),
            "include_file_mtime,include_file_ctime,time_macros".into(),
        );
    }

    if let Some(n) = build_number {
        // Rewritten in the workdir's build.gradle, as EAS does: Android Studio's
        // android.injected.version.code only reaches APK outputs, so a bundle kept the old number.
        let gradle =
            app_gradle(&android).context("no app/build.gradle(.kts) to set versionCode in")?;
        let src =
            fs::read_to_string(&gradle).with_context(|| format!("reading {}", gradle.display()))?;
        fs::write(
            &gradle,
            set_version_code(&src, n)
                .with_context(|| format!("no versionCode in {}", gradle.display()))?,
        )?;
        println!("versionCode {n}");
    }
    step(&format!("gradle {task}"));
    gradle_memory(&mut env);
    sh_watched(cmd, &android, &env, GRADLE_SILENCE)?;
    let ext = if task.contains("bundle") {
        "aab"
    } else {
        "apk"
    };
    // Whatever module the task built: the newest output in any module's build/outputs (not
    // build/intermediates, which holds an intermediary .aab too).
    let mut found = Vec::new();
    for e in fs::read_dir(&android)?.flatten() {
        found.extend(newest_with_ext(&e.path().join("build/outputs"), ext)?);
    }
    let modified = |p: &PathBuf| fs::metadata(p).and_then(|m| m.modified()).ok();
    let built = found
        .into_iter()
        .max_by_key(modified)
        .with_context(|| format!("gradle produced no .{ext}"))?;
    let dest = out.join(built.file_name().unwrap());
    fs::copy(&built, &dest)?;
    Ok(dest)
}

/// The full path of `name` on PATH, if it's there.
pub(crate) fn which(name: &str) -> Option<String> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
        .map(|p| p.display().to_string())
}

type UploadKey = [(&'static str, String); 4];

/// The Android upload key as Gradle's injected-signing values, and where it came from. The
/// project's own credentials.json comes first (the layout `eas-cli credentials` and `appsign
/// install` write, read from the project rather than the workdir since it is gitignored), so one
/// daemon signs each app with its own key; the LAUNCHBAY_ANDROID_* env is the fallback.
fn upload_key(project: &Path) -> Result<Option<(String, UploadKey)>> {
    let file = project.join("credentials.json");
    if let Ok(text) = fs::read_to_string(&file) {
        let json: Value =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        let k = &json["android"]["keystore"];
        if !k.is_null() {
            let field = |name: &str| {
                k[name].as_str().map(String::from).with_context(|| {
                    format!("{}: android.keystore.{name} is missing", file.display())
                })
            };
            let path = project.join(field("keystorePath")?);
            if !path.is_file() {
                bail!(
                    "{}: keystore {} does not exist",
                    file.display(),
                    path.display()
                );
            }
            let store_pw = field("keystorePassword")?;
            return Ok(Some((
                file.display().to_string(),
                [
                    ("store.file", path.display().to_string()),
                    (
                        "key.password",
                        field("keyPassword").unwrap_or_else(|_| store_pw.clone()),
                    ),
                    ("store.password", store_pw),
                    ("key.alias", field("keyAlias")?),
                ],
            )));
        }
    }
    let Ok(keystore) = std::env::var("LAUNCHBAY_ANDROID_KEYSTORE") else {
        return Ok(None);
    };
    let need = |k: &str| {
        std::env::var(k)
            .with_context(|| format!("LAUNCHBAY_ANDROID_KEYSTORE is set, so {k} is required"))
    };
    let store_pw = need("LAUNCHBAY_ANDROID_KEYSTORE_PASSWORD")?;
    let key_pw =
        std::env::var("LAUNCHBAY_ANDROID_KEY_PASSWORD").unwrap_or_else(|_| store_pw.clone());
    Ok(Some((
        "LAUNCHBAY_ANDROID_KEYSTORE".into(),
        [
            ("store.file", keystore),
            ("store.password", store_pw),
            ("key.alias", need("LAUNCHBAY_ANDROID_KEY_ALIAS")?),
            ("key.password", key_pw),
        ],
    )))
}

/// Replaces the number on the first `versionCode N` line (Groovy DSL, as Expo's template writes it).
/// `node_modules/<package>/<file>` from the app up to the workdir root (monorepos hoist).
fn node_module_file(app: &Path, root: &Path, package: &str, file: &str) -> Option<PathBuf> {
    for dir in app.ancestors() {
        let p = dir.join("node_modules").join(package).join(file);
        if p.is_file() {
            return Some(p);
        }
        if dir == root {
            break;
        }
    }
    None
}

/// Runs a package's CLI with node and parses the JSON it prints.
fn node_json(
    cli: &Path,
    args: &[&str],
    app: &Path,
    env: &HashMap<String, String>,
) -> Result<Value> {
    let out = Command::new("node")
        .arg(cli)
        .args(args)
        .current_dir(app)
        .envs(env)
        .stderr(std::process::Stdio::null())
        .output()
        .context("could not run node")?;
    if !out.status.success() {
        bail!(
            "{} {} failed ({})",
            cli.display(),
            args.join(" "),
            out.status
        );
    }
    serde_json::from_slice(&out.stdout).context("its output isn't JSON")
}

/// The app's native fingerprint for `platform` (@expo/fingerprint, which comes with Expo) and,
/// when it uses expo-updates, the runtime version that decides which OTA updates a build takes.
fn native_identity(
    app: &Path,
    root: &Path,
    platform: &str,
    env: &HashMap<String, String>,
) -> Result<Option<(String, Option<String>)>> {
    let Some(cli) = node_module_file(app, root, "@expo/fingerprint", "bin/cli.js") else {
        return Ok(None);
    };
    let fp = node_json(
        &cli,
        &["fingerprint:generate", "--platform", platform],
        app,
        env,
    )?;
    let hash = fp["hash"]
        .as_str()
        .context("no hash in the fingerprint")?
        .to_string();
    let runtime = match node_module_file(app, root, "expo-updates", "bin/cli.js") {
        Some(cli) => node_json(
            &cli,
            &["runtimeversion:resolve", "--platform", platform],
            app,
            env,
        )?["runtimeVersion"]
            .as_str()
            .map(String::from),
        None => None,
    };
    Ok(Some((hash, runtime)))
}

/// Logs the build's native fingerprint and runtime version and stores them on the job. A failure
/// here is reported, never fatal: the build itself doesn't depend on them.
fn record_native_identity(
    app: &Path,
    root: &Path,
    platform: &str,
    env: &HashMap<String, String>,
    home: &Path,
    job: &str,
) -> Option<(String, Option<String>)> {
    let stored = native_identity(app, root, platform, env).and_then(|found| {
        let Some((hash, runtime)) = found else {
            return Ok(None);
        };
        match &runtime {
            Some(r) => println!("native fingerprint {hash}, runtime version {r}"),
            None => println!("native fingerprint {hash}"),
        }
        crate::db::Db::open(&home.join("launchbay.db"))?.set_fingerprint(
            job.parse()?,
            &hash,
            runtime.as_deref(),
        )?;
        Ok(Some((hash, runtime)))
    });
    stored.unwrap_or_else(|e| {
        println!("note: couldn't record the native fingerprint: {e:#}");
        None
    })
}

/// For a release: the id of an earlier successful device build of this app, platform and
/// profile with the same native fingerprint and runtime version (so an OTA update reaches it),
/// or why there's no such build and this one has to build.
fn release_match(
    db: &crate::db::Db,
    a: &BuildArgs,
    this_job: i64,
    identity: Option<&(String, Option<String>)>,
) -> Result<std::result::Result<i64, String>> {
    let Some((fingerprint, runtime)) = identity else {
        return Ok(Err("no native fingerprint (not an Expo app?)".into()));
    };
    let Some(runtime) = runtime else {
        return Ok(Err(
            "the app has no expo-updates, so it can't take an OTA update".into(),
        ));
    };
    let project = a.project.to_string_lossy();
    let arg = |cmd: &[String], name: &str| {
        cmd.iter()
            .position(|c| c == name)
            .and_then(|i| cmd.get(i + 1))
            .cloned()
    };
    let found = db
        .builds_with_fingerprint(&project, fingerprint)?
        .into_iter()
        .find(|j| {
            j.id != this_job
                && j.status == "succeeded"
                && j.runtime_version.as_deref() == Some(runtime.as_str())
                && j.cmd.get(1).map(String::as_str) == Some("run-build")
                && arg(&j.cmd, "--platform").as_deref() == Some(a.platform.as_str())
                && arg(&j.cmd, "--profile").as_deref() == Some(a.profile.as_str())
                && !j.cmd.iter().any(|c| c == "--simulator")
        });
    Ok(match found {
        Some(j) => Ok(j.id),
        None => Err(format!(
            "no earlier successful {} {} build with native fingerprint {fingerprint}",
            a.platform, a.profile
        )),
    })
}

/// `eas update` for the release's platform, to the build profile's channel, from the build's
/// installed copy. Needs eas-cli to be logged in, or EXPO_TOKEN (`launchbay secret set EXPO_TOKEN`).
fn publish_update(
    app: &Path,
    pm: &PackageManager,
    a: &BuildArgs,
    p: &Profile,
    env: &HashMap<String, String>,
) -> Result<()> {
    let channel = p.channel.as_deref().with_context(|| {
        format!(
            "the {} profile has no channel, so there's nowhere to publish the update; set `channel` in it",
            a.profile
        )
    })?;
    let message = format!(
        "launchbay release {}",
        a.git_ref.as_deref().unwrap_or("of the working tree")
    );
    let mut cmd = pm.dlx("eas-cli@latest");
    cmd.extend(
        [
            "update",
            "--channel",
            channel,
            "--platform",
            &a.platform,
            "--message",
            &message,
            "--non-interactive",
        ]
        .map(String::from),
    );
    step(&format!(
        "eas update --channel {channel} --platform {}",
        a.platform
    ));
    sh(cmd, app, env)
}

/// The EAS environment's variables, from `eas env:pull` (run in the user's checkout, which has the
/// dependencies to resolve the app config). Values are never printed. Secret-visibility variables
/// can't leave EAS's servers, so any of those not set some other way is named in the log.
fn eas_env(
    project: &Path,
    environment: &str,
    env: &HashMap<String, String>,
    home: &Path,
    job: &str,
) -> Result<Vec<(String, String)>> {
    step(&format!("Pulling the EAS {environment} environment"));
    let file = home.join("work").join(format!("eas-env-{job}"));
    let out = Command::new("bunx")
        .args(["eas-cli@latest", "env:pull", "--non-interactive"])
        .args(["--environment", environment, "--path"])
        .arg(&file)
        .current_dir(project)
        .envs(env)
        .output();
    let text = fs::read_to_string(&file);
    let _ = fs::remove_file(&file);
    let out = out.context("could not run bunx eas-cli")?;
    let log =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        bail!(
            "eas env:pull failed, so the build would miss the app's EAS variables. Log in with \
             `eas login`, or `launchbay secret set EXPO_TOKEN`:\n{}",
            log.trim()
        );
    }
    let vars = parse_dotenv(&text?);
    let missing: Vec<&str> = secret_only(&log)
        .into_iter()
        .filter(|n| !env.contains_key(*n))
        .collect();
    println!(
        "{} variables: {}",
        vars.len(),
        vars.iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    if !missing.is_empty() {
        println!(
            "warning: {} secret on EAS and can't be pulled; set it with `launchbay secret set`: {}",
            if missing.len() == 1 {
                "this is"
            } else {
                "these are"
            },
            missing.join(", ")
        );
    }
    Ok(vars)
}

/// `KEY=value` lines, with `#` comments and blank lines skipped and one pair of quotes removed.
fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.trim().split_once('='))
        .filter(|(k, _)| crate::secrets::valid_name(k.trim()))
        .map(|(k, v)| {
            let v = v.trim();
            let v = ['"', '\'']
                .iter()
                .find_map(|q| v.strip_prefix(*q)?.strip_suffix(*q))
                .unwrap_or(v);
            (k.trim().to_string(), v.to_string())
        })
        .collect()
}

/// The names eas-cli says it couldn't pull: "... in your .env file: A, B."
fn secret_only(log: &str) -> Vec<&str> {
    log.lines()
        .find_map(|l| l.split_once("in your .env file:"))
        .map(|(_, names)| {
            names
                .trim()
                .trim_end_matches('.')
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// A Flutter app: a pubspec.yaml that depends on the Flutter SDK.
fn is_flutter(app: &Path) -> bool {
    fs::read_to_string(app.join("pubspec.yaml")).is_ok_and(|p| {
        p.lines()
            .any(|l| l.trim_start().starts_with("sdk: flutter"))
    })
}

/// `flutter pub get`, and for iOS `flutter build ios --config-only`, which writes
/// Generated.xcconfig (with the build number) and installs the Pods, so the usual Xcode archive,
/// signing and export can follow.
fn flutter_prepare(
    app: &Path,
    platform: &str,
    p: &Profile,
    build_number: Option<u64>,
    env: &HashMap<String, String>,
) -> Result<()> {
    step("flutter pub get");
    sh(
        ["flutter", "pub", "get"].map(String::from).to_vec(),
        app,
        env,
    )?;
    if platform == "ios" && !p.simulator {
        let mut cmd = ["flutter", "build", "ios", "--config-only", "--release"]
            .map(String::from)
            .to_vec();
        cmd.extend(build_number.map(|n| format!("--build-number={n}")));
        step("flutter build ios --config-only");
        sh(cmd, app, env)?;
    }
    Ok(())
}

/// A simulator build of a Flutter app: debug, the only mode Flutter builds for the simulator.
fn flutter_simulator_app(app: &Path, out: &Path, env: &HashMap<String, String>) -> Result<PathBuf> {
    step("flutter build ios --simulator");
    sh(
        ["flutter", "build", "ios", "--simulator", "--debug"]
            .map(String::from)
            .to_vec(),
        app,
        env,
    )?;
    let built = find_ext(&app.join("build/ios/iphonesimulator"), "app")?
        .context("flutter produced no simulator .app")?;
    let dest = out.join(built.file_name().unwrap());
    sh(
        vec![
            "ditto".into(),
            built.display().to_string(),
            dest.display().to_string(),
        ],
        app,
        env,
    )?;
    Ok(dest)
}

/// `flutter build appbundle` (or `apk`), signed with the same upload key as other Android builds:
/// Flutter runs Gradle, which reads Android Studio's injected-signing properties from the env.
fn build_flutter_android(
    app: &Path,
    project: &Path,
    p: &Profile,
    out: &Path,
    env: &HashMap<String, String>,
    build_number: Option<u64>,
) -> Result<PathBuf> {
    let mut env = env.clone();
    // An app whose upload keystore is on EAS, or nowhere yet, gets one before it's signed.
    if let Err(e) = crate::android_keys::ensure_for_build(&crate::home(), project, &env) {
        println!("warning: couldn't get this app an Android upload keystore: {e:#}");
    }
    match upload_key(project)? {
        Some((source, key)) => {
            println!("signing with the upload key from {source}");
            for (k, v) in key {
                env.insert(
                    format!("ORG_GRADLE_PROJECT_android.injected.signing.{k}"),
                    v,
                );
            }
        }
        None => println!(
            "note: no credentials.json with an android keystore and no LAUNCHBAY_ANDROID_KEYSTORE, so \
             this is signed with the project's own release config (Flutter's template uses the debug key)"
        ),
    }
    let (kind, ext, dir) = if p.apk {
        ("apk", "apk", "build/app/outputs/flutter-apk")
    } else {
        ("appbundle", "aab", "build/app/outputs/bundle/release")
    };
    let mut cmd = ["flutter", "build", kind, "--release"]
        .map(String::from)
        .to_vec();
    cmd.extend(build_number.map(|n| format!("--build-number={n}")));
    step(&format!("flutter build {kind}"));
    gradle_memory(&mut env);
    sh_watched(cmd, app, &env, GRADLE_SILENCE)?;
    let built = newest_with_ext(&app.join(dir), ext)?
        .with_context(|| format!("flutter produced no .{ext} in {dir}"))?;
    let dest = out.join(built.file_name().unwrap());
    fs::copy(&built, &dest)?;
    Ok(dest)
}

/// The Gradle project: `android/` in an Expo or React Native app, else the app itself when
/// `gradlew` sits at its root (a native Android app).
fn android_root(app: &Path) -> PathBuf {
    let rn = app.join("android");
    if !rn.join("gradlew").exists() && app.join("gradlew").exists() {
        app.to_path_buf()
    } else {
        rn
    }
}

/// The app module's build file, Groovy or Kotlin.
fn app_gradle(root: &Path) -> Option<PathBuf> {
    ["app/build.gradle", "app/build.gradle.kts"]
        .iter()
        .map(|f| root.join(f))
        .find(|p| p.exists())
}

/// The app module's `applicationId`, for a native app without an app.json to name its package.
pub fn gradle_application_id(project: &Path) -> Option<String> {
    let src = fs::read_to_string(app_gradle(&android_root(project))?).ok()?;
    src.lines().find_map(|l| {
        let rest = l.trim_start().strip_prefix("applicationId")?;
        let quoted = rest.trim().trim_start_matches('=').trim();
        let q = quoted.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        Some(quoted[1..].split(q).next()?.to_string())
    })
}

/// Sets the first `versionCode N` (Groovy) or `versionCode = N` (Kotlin) line to `n`.
fn set_version_code(gradle: &str, n: u64) -> Option<String> {
    let mut done = false;
    let lines: Vec<String> = gradle
        .split_inclusive('\n')
        .map(|line| {
            let t = line.trim_start();
            let Some(rest) = t.strip_prefix("versionCode") else {
                return line.to_string();
            };
            let value = rest.trim().trim_end_matches(';');
            let (kts, value) = match value.strip_prefix('=') {
                Some(v) => (true, v.trim()),
                None => (false, value),
            };
            if done || value.parse::<u64>().is_err() {
                return line.to_string();
            }
            done = true;
            let indent = &line[..line.len() - t.len()];
            let nl = if line.ends_with('\n') { "\n" } else { "" };
            let eq = if kts { " =" } else { "" };
            format!("{indent}versionCode{eq} {n}{nl}")
        })
        .collect();
    done.then(|| lines.concat())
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

    /// Runs a package that isn't a dependency, fetched on demand.
    fn dlx(&self, package: &str) -> Vec<String> {
        let pre: &[&str] = match self {
            Self::Bun => &["bunx"],
            Self::Pnpm => &["pnpm", "dlx"],
            Self::Yarn => &["yarn", "dlx"],
            Self::Npm => &["npx", "--yes"],
        };
        pre.iter()
            .map(|s| s.to_string())
            .chain([package.to_string()])
            .collect()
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

/// What EAS Build gives Gradle. Expo's template caps it at a 2 GB heap and 512 MB of metaspace,
/// which a larger app's Kotlin symbol processing outgrows (caliburr's release ran out and hung).
const EAS_GRADLE_OPTS: &str =
    "-Dorg.gradle.jvmargs=\"-Xmx4g -XX:MaxMetaspaceSize=1g -Dfile.encoding=UTF-8\"";

/// EAS's Gradle memory, unless the profile's env sets its own GRADLE_OPTS.
fn gradle_memory(env: &mut HashMap<String, String>) {
    env.entry("GRADLE_OPTS".into())
        .or_insert_with(|| EAS_GRADLE_OPTS.into());
}

/// How long Gradle may print nothing before it's taken to have hung.
const GRADLE_SILENCE: std::time::Duration = std::time::Duration::from_secs(20 * 60);

/// Like `sh`, for tools that can wedge instead of exiting: Gradle out of memory keeps its
/// process alive for hours. The command runs in its own process group with its output passed
/// through; it's stopped, and the step fails, at the first `java.lang.OutOfMemoryError` or after
/// `silence` with no output at all.
fn sh_watched(
    cmd: Vec<String>,
    cwd: &Path,
    env: &HashMap<String, String>,
    silence: std::time::Duration,
) -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::process::CommandExt;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    println!("$ {}", cmd.join(" "));
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .current_dir(cwd)
        .envs(env)
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("could not run {}", cmd[0]))?;
    let last = Arc::new(Mutex::new(Instant::now()));
    let oom = Arc::new(Mutex::new(false));
    let pipe = |r: Box<dyn std::io::Read + Send>, err: bool| {
        let (last, oom) = (last.clone(), oom.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(r).split(b'\n').map_while(Result::ok) {
                *last.lock().unwrap() = Instant::now();
                const OOM: &[u8] = b"java.lang.OutOfMemoryError";
                if line.windows(OOM.len()).any(|w| w == OOM) {
                    *oom.lock().unwrap() = true;
                }
                let _ = if err {
                    std::io::stderr().write_all(&[&line[..], b"\n"].concat())
                } else {
                    std::io::stdout().write_all(&[&line[..], b"\n"].concat())
                };
            }
        })
    };
    let readers = [
        pipe(Box::new(child.stdout.take().context("no stdout")?), false),
        pipe(Box::new(child.stderr.take().context("no stderr")?), true),
    ];
    let pgid = child.id() as i32;
    let stopped = loop {
        if let Some(status) = child.try_wait()? {
            break Ok(status);
        }
        let why = if *oom.lock().unwrap() {
            Some("ran out of memory (java.lang.OutOfMemoryError above)".to_string())
        } else if last.lock().unwrap().elapsed() > silence {
            Some(format!(
                "printed nothing for {} minutes",
                silence.as_secs() / 60
            ))
        } else {
            None
        };
        if let Some(why) = why {
            // The whole tree, taken first: Gradle's daemon leaves the group.
            let pids = crate::procs::tree(pgid);
            crate::procs::signal(pgid, &pids, libc::SIGTERM);
            for _ in 0..100 {
                if child.try_wait()?.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            crate::procs::signal(pgid, &pids, libc::SIGKILL);
            let _ = child.wait();
            break Err(why);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    for r in readers {
        let _ = r.join();
    }
    match stopped {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => bail!("{} failed ({status})", cmd[0]),
        Err(why) => bail!(
            "{} {why}, so it was stopped instead of left to hang",
            cmd[0]
        ),
    }
}

/// A temp folder for the build named by a hash of its EXPO_PUBLIC_ variables, so Metro's cache
/// (in TMPDIR) is never reused across different values of them.
/// shortcut: these folders aren't pruned; one per distinct set of values, so few in practice.
fn metro_tmpdir(home: &Path, env: &HashMap<String, String>) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let mut public: Vec<(&String, &String)> = env
        .iter()
        .filter(|(k, _)| k.starts_with("EXPO_PUBLIC_"))
        .collect();
    public.sort();
    let mut h = Sha256::new();
    for (k, v) in public {
        h.update(format!("{k}={v}\0"));
    }
    let hash = crate::listing::hex(&h.finalize());
    let dir = home.join("tmp").join(format!("metro-{}", &hash[..16]));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// `env` with the system's own tools ahead of everything else on PATH. Making the .ipa, Xcode's
/// `/usr/bin/rsync` (Apple's openrsync) starts its other half as whatever `rsync` is first on PATH;
/// a Homebrew rsync 3.x there (opam pulls one in) doesn't know `--extended-attributes`, and the
/// export ends in "Copy failed".
fn system_tools_first(env: &HashMap<String, String>) -> HashMap<String, String> {
    let rest = env
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let mut env = env.clone();
    env.insert(
        "PATH".into(),
        format!("/usr/bin:/bin:/usr/sbin:/sbin:{rest}"),
    );
    env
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
/// A build's private copy of the repo, at the same path for every build of this app and platform
/// (`work/helm-1a2b3c4d-android-0`), so the absolute paths compilers see repeat between builds and
/// ccache can hit; a per-job path made most native compiles miss. A lock file picks the next slot
/// when builds of the same app and platform overlap. Deleted when the build ends; a killed build's
/// copy is cleared by the next build in that slot, or by the daemon at startup.
struct Workdir {
    path: PathBuf,
    _lock: fs::File,
}

impl Workdir {
    fn claim(root: &Path, repo: &Path, platform: &str) -> Result<Self> {
        use std::hash::{Hash, Hasher};
        fs::create_dir_all(root)?;
        let name = repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "app".into());
        // Two checkouts with the same folder name mustn't share a slot.
        let mut h = std::collections::hash_map::DefaultHasher::new();
        repo.hash(&mut h);
        let id = format!("{name}-{:08x}-{platform}", h.finish() as u32);
        for n in 0.. {
            let path = root.join(format!("{id}-{n}"));
            let lock = fs::File::create(root.join(format!("{id}-{n}.lock")))?;
            match lock.try_lock() {
                Ok(()) => {
                    match fs::remove_dir_all(&path) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                            return Err(e).with_context(|| format!("clearing {}", path.display()));
                        }
                        _ => {}
                    }
                    return Ok(Self { path, _lock: lock });
                }
                Err(fs::TryLockError::WouldBlock) => continue,
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        // node_modules, Pods and native build output: gigabytes.
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The commit `r` names in `repo`, or an error saying it names none.
pub fn resolve_ref(repo: &Path, r: &str) -> Result<String> {
    let out = Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{r}^{{commit}}"),
        ])
        .current_dir(repo)
        .output()?;
    if !out.status.success() {
        bail!("{r:?} isn't a tag, branch or commit in {}", repo.display());
    }
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}

/// A commit's files, as `git archive` has them, into `dst`.
fn copy_ref(repo: &Path, commit: &str, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    let mut archive = Command::new("git")
        .args(["archive", "--format=tar", commit])
        .current_dir(repo)
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let untar = Command::new("tar")
        .args(["-x", "-C"])
        .arg(dst)
        .stdin(archive.stdout.take().context("no git archive output")?)
        .status()?;
    if !archive.wait()?.success() || !untar.success() {
        bail!("could not export {commit} from {}", repo.display());
    }
    Ok(())
}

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

    #[test]
    fn metro_gets_a_cache_per_set_of_public_values() {
        let d = crate::submit::tests::tempdir::Dir::new();
        let env = |url: &str| {
            HashMap::from([
                ("EXPO_PUBLIC_SUPABASE_URL".to_string(), url.to_string()),
                ("PATH".to_string(), "/usr/bin".to_string()),
            ])
        };
        let a = metro_tmpdir(&d.0, &env("https://a.test")).unwrap();
        assert!(a.is_dir());
        assert_eq!(
            a,
            metro_tmpdir(&d.0, &env("https://a.test")).unwrap(),
            "same values, same cache"
        );
        assert_ne!(
            a,
            metro_tmpdir(&d.0, &env("https://b.test")).unwrap(),
            "a changed value misses it"
        );
        let mut other = env("https://a.test");
        other.insert("PATH".into(), "/elsewhere".into());
        assert_eq!(
            a,
            metro_tmpdir(&d.0, &other).unwrap(),
            "only EXPO_PUBLIC_ values count"
        );
        assert!(
            !a.to_string_lossy().contains("a.test"),
            "values aren't in the name"
        );
    }

    #[test]
    fn the_export_finds_apples_rsync_before_homebrews() {
        let env = HashMap::from([("PATH".to_string(), "/usr/local/bin:/usr/bin".to_string())]);
        let path = &system_tools_first(&env)["PATH"];
        assert!(path.starts_with("/usr/bin:/bin:"), "{path}");
        assert!(
            path.ends_with("/usr/local/bin:/usr/bin"),
            "the rest is kept: {path}"
        );
    }

    /// Whatever Ruby the signing script gets can load xcodeproj, when this Mac has it anywhere.
    /// (Run with PATH=/usr/bin:/bin:/opt/homebrew/bin to check the Homebrew CocoaPods fallback.)
    #[test]
    fn the_signing_ruby_loads_xcodeproj() {
        if crate::runner::brew().is_none() && which_ruby_gem().is_none() {
            return;
        }
        let ok = signing_ruby()
            .args(["-e", "require 'xcodeproj'"])
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "no Ruby here loads xcodeproj");
    }

    fn which_ruby_gem() -> Option<()> {
        Command::new("ruby")
            .args(["-e", "require 'xcodeproj'"])
            .status()
            .ok()?
            .success()
            .then_some(())
    }

    #[test]
    fn ccache_counts_hits_and_misses_per_compile() {
        let log = "# a.c\ncache_miss\ndirect_cache_miss\nlocal_storage_miss\n# a.c\ndirect_cache_hit\n\
                   local_storage_hit\n# b.c\npreprocessed_cache_hit\n# link\ncalled_for_link\n";
        assert_eq!(ccache_counts(log), Some((2, 1)));
        assert_eq!(ccache_counts("# link\ncalled_for_link\n"), None);
    }
    use serde_json::json;

    #[test]
    fn store_reads_retry_hiccups_and_give_up_on_real_errors() {
        let mut calls = 0;
        let n = retry_transient(&[1, 1, 1], || {
            calls += 1;
            if calls < 3 {
                bail!("listing apks: HTTP 503 Service Unavailable: {{}}")
            }
            Ok(7)
        });
        assert_eq!((n.unwrap(), calls), (7, 3));

        let mut calls = 0;
        let r: Result<u64> = retry_transient(&[1, 1], || {
            calls += 1;
            bail!("listing apks: HTTP 503 Service Unavailable")
        });
        assert!(r.is_err() && calls == 3, "gives up after the last delay");

        let mut calls = 0;
        let r: Result<u64> = retry_transient(&[1, 1], || {
            calls += 1;
            bail!("set LAUNCHBAY_PLAY_SERVICE_ACCOUNT or serviceAccountKeyPath")
        });
        assert!(
            r.is_err() && calls == 1,
            "a missing credential isn't retried"
        );
    }

    #[test]
    fn eas_env_pull_output_is_read_without_its_comments() {
        let vars =
            parse_dotenv("# Environment: production\n\nA=1\nB=\"two words\"\nC='x=y'\n# D=no\n");
        assert_eq!(
            vars,
            [("A", "1"), ("B", "two words"), ("C", "x=y")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
        );
        let log = "Pulled ...\n\nThe following variables have the secret visibility and can't be \
                   read outside of EAS servers. Set their values manually in your .env file: \
                   GOOGLE_SERVICES_FILE, X.\n";
        assert_eq!(secret_only(log), ["GOOGLE_SERVICES_FILE", "X"]);
        assert!(secret_only("Pulled.").is_empty());
    }

    #[test]
    fn a_profile_gets_eas_default_environment() {
        let env = |p: &str| {
            profile_from(&serde_json::from_str(p).unwrap())
                .unwrap()
                .environment
        };
        assert_eq!(env("{}"), "production");
        assert_eq!(env(r#"{"distribution":"internal"}"#), "preview");
        assert_eq!(
            env(r#"{"distribution":"internal","developmentClient":true}"#),
            "development"
        );
        assert_eq!(env(r#"{"environment":"staging"}"#), "staging");
    }

    #[test]
    fn launchbay_toml_is_read_like_eas_json_and_wins_over_it() {
        let dir = std::env::temp_dir().join(format!("lb-settings-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("eas.json"),
            r#"{"build":{"production":{"env":{"FROM":"eas"}}}}"#,
        )
        .unwrap();
        assert_eq!(load_profile(&dir, "production").unwrap().env["FROM"], "eas");

        fs::write(
            dir.join("launchbay.toml"),
            r#"
[build.base]
env = { FROM = "toml" }
ios = { scheme = "Native" }

[build.production]
extends = "base"
android = { buildType = "apk" }

[submit.production]
android = { track = "beta", serviceAccountKeyPath = "play.json" }
"#,
        )
        .unwrap();
        let p = load_profile(&dir, "production").unwrap();
        assert_eq!(p.env["FROM"], "toml");
        assert_eq!(p.scheme.as_deref(), Some("Native"));
        assert!(p.apk);
        let submit = load_section(&dir, "submit", "production").unwrap();
        assert_eq!(submit["android"]["track"], "beta");
        let err = load_section(&dir, "build", "nope").unwrap_err();
        assert!(format!("{err:#}").contains("launchbay.toml build profiles"));

        fs::write(dir.join("launchbay.toml"), "build = [").unwrap();
        assert!(
            load_profile(&dir, "production").is_err(),
            "a broken file is an error, not ignored"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_nearly_full_volume_fails_the_build_before_it_starts() {
        let home = std::env::temp_dir();
        let free = free_bytes(&home).unwrap();
        assert!(free > 0);
        check_free_space(&home, 1).unwrap();
        let err = check_free_space(&home, free.saturating_mul(2).max(1)).unwrap_err();
        assert!(format!("{err:#}").contains("GB free"), "{err:#}");
    }

    fn hooks_app(scripts: Value) -> (crate::submit::tests::tempdir::Dir, Hooks) {
        let dir = crate::submit::tests::tempdir::Dir::new();
        fs::write(
            dir.0.join("package.json"),
            json!({ "scripts": scripts }).to_string(),
        )
        .unwrap();
        let hooks = Hooks::read(&dir.0, &PackageManager::Npm, "android", "production");
        (dir, hooks)
    }

    fn hook_log(dir: &Path) -> String {
        fs::read_to_string(dir.join("log")).unwrap_or_default()
    }

    #[test]
    fn eas_build_hooks_run_at_their_points_with_eas_variables() {
        if Command::new("npm").arg("--version").output().is_err() {
            return; // npm runs the scripts; skip where it isn't installed.
        }
        let rec = |n: &str| {
            format!("echo {n} $EAS_BUILD_PLATFORM $EAS_BUILD_PROFILE $EAS_BUILD_STATUS >> log")
        };
        let scripts = json!({
            "eas-build-pre-install": rec("pre"),
            "eas-build-on-success": rec("success"),
            "eas-build-on-error": rec("error"),
            "eas-build-on-complete": rec("complete"),
            "build": "echo not a hook >> log",
        });
        let env = HashMap::new();

        let (dir, hooks) = hooks_app(scripts.clone());
        hooks.run("eas-build-pre-install", &env).unwrap();
        hooks.run("eas-build-post-install", &env).unwrap(); // not defined: nothing runs
        hooks.finish(Ok(PathBuf::from("a.aab")), &env).unwrap();
        assert_eq!(
            hook_log(&dir.0),
            "pre android production\nsuccess android production\ncomplete android production finished\n"
        );

        let (dir, hooks) = hooks_app(scripts);
        let err = hooks
            .finish(Err(anyhow::anyhow!("gradle failed")), &env)
            .unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "gradle failed",
            "the build's own error, not a hook's"
        );
        assert_eq!(
            hook_log(&dir.0),
            "error android production\ncomplete android production errored\n"
        );

        let (_dir, hooks) = hooks_app(json!({ "eas-build-on-success": "exit 3" }));
        let err = hooks.finish(Ok(PathBuf::from("a.aab")), &env).unwrap_err();
        assert!(
            format!("{err:#}").contains("eas-build-on-success"),
            "{err:#}"
        );
    }

    #[test]
    fn the_channel_goes_into_the_android_manifest_once() {
        let xml = "<manifest>\n  <application>\n    <meta-data android:name=\"expo.modules.updates.EXPO_UPDATE_URL\" android:value=\"https://u.expo.dev/x\"/>\n  </application>\n</manifest>\n";
        let header = r#"{"expo-channel-name":"production"}"#;
        let once = with_channel_header(xml, header).unwrap();
        assert!(once.contains(r#"    <meta-data android:name="expo.modules.updates.UPDATES_CONFIGURATION_REQUEST_HEADERS_KEY" android:value="{&quot;expo-channel-name&quot;:&quot;production&quot;}"/>"#), "{once}");
        // Setting another channel replaces the header rather than adding a second.
        let twice = with_channel_header(&once, r#"{"expo-channel-name":"beta"}"#).unwrap();
        assert_eq!(twice.matches(ANDROID_HEADERS_KEY).count(), 1);
        assert!(twice.contains("beta") && !twice.contains("production"));
        assert_eq!(with_channel_header("<manifest/>", header), None);
    }

    #[test]
    fn a_ref_builds_from_its_commit_not_the_working_tree() {
        let (repo, dst) = (
            crate::submit::tests::tempdir::Dir::new(),
            crate::submit::tests::tempdir::Dir::new(),
        );
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .args(args)
                .current_dir(&repo.0)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        fs::write(
            repo.0.join("eas.json"),
            r#"{"build":{"production":{"env":{"V":"1"}}}}"#,
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "one"]);
        git(&["tag", "v1"]);
        fs::write(
            repo.0.join("eas.json"),
            r#"{"build":{"production":{"env":{"V":"2"}}}}"#,
        )
        .unwrap();
        fs::write(repo.0.join("scratch.txt"), "uncommitted").unwrap();

        let commit = resolve_ref(&repo.0, "v1").unwrap();
        assert_eq!(commit.len(), 40);
        copy_ref(&repo.0, &commit, &dst.0).unwrap();
        assert_eq!(load_profile(&dst.0, "production").unwrap().env["V"], "1");
        assert!(!dst.0.join("scratch.txt").exists());
        assert!(resolve_ref(&repo.0, "v9").is_err());
    }

    #[test]
    fn development_clients_build_debug_unless_told_otherwise() {
        let p = profile_from(&json!({ "developmentClient": true, "distribution": "internal" }))
            .unwrap();
        assert_eq!(p.configuration.as_deref(), Some("Debug"));
        assert_eq!(p.gradle_command.as_deref(), Some(":app:assembleDebug"));
        let p = profile_from(&json!({
            "developmentClient": true,
            "ios": { "buildConfiguration": "Release" },
            "android": { "gradleCommand": ":app:assembleRelease" }
        }))
        .unwrap();
        assert_eq!(p.configuration.as_deref(), Some("Release"));
        assert_eq!(p.gradle_command.as_deref(), Some(":app:assembleRelease"));
        assert_eq!(profile_from(&json!({})).unwrap().configuration, None);
    }

    #[test]
    fn export_method_follows_distribution() {
        let export = |p: Value| profile_from(&p).unwrap().ios_export;
        assert_eq!(export(json!({})), IosExport::AppStore);
        assert_eq!(
            export(json!({ "distribution": "store" })),
            IosExport::AppStore
        );
        assert_eq!(
            export(json!({ "distribution": "internal" })),
            IosExport::AdHoc
        );
        assert_eq!(
            export(json!({ "distribution": "internal", "developmentClient": true })),
            IosExport::Development
        );
        assert_eq!(
            export(
                json!({ "distribution": "internal", "ios": { "enterpriseProvisioning": "universal" } })
            ),
            IosExport::Enterprise
        );
        assert_eq!(
            export(
                json!({ "distribution": "internal", "ios": { "enterpriseProvisioning": "adhoc" } })
            ),
            IosExport::AdHoc
        );
    }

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
        assert!(p.apk && p.simulator);
        assert_eq!(p.ios_export, IosExport::AdHoc);
        assert!(
            resolve(&build, "missing", 0)
                .unwrap_err()
                .to_string()
                .contains("base")
        );
        assert!(resolve(&build, "loop1", 0).is_err());
        assert_eq!(
            profile_from(&json!({})).unwrap(),
            Profile {
                environment: "production".into(),
                ..Profile::default()
            }
        );
    }

    #[test]
    fn auto_increment_platform_overrides_top_level() {
        let raw = json!({ "autoIncrement": true, "android": { "autoIncrement": false } });
        assert!(auto_increment(&raw, "ios"));
        assert!(!auto_increment(&raw, "android"));
        assert!(auto_increment(
            &json!({ "ios": { "autoIncrement": "buildNumber" } }),
            "ios"
        ));
        assert!(!auto_increment(&json!({}), "ios"));
    }

    #[test]
    fn upload_key_reads_project_credentials_json() {
        let dir = std::env::temp_dir().join(format!("lb-upload-key-{}", std::process::id()));
        fs::create_dir_all(dir.join("credentials/android")).unwrap();
        // No file at all: falls through to the env (unset in tests), so None.
        if std::env::var("LAUNCHBAY_ANDROID_KEYSTORE").is_err() {
            assert!(upload_key(&dir).unwrap().is_none());
        }
        let creds = r#"{"android":{"keystore":{"keystorePath":"credentials/android/keystore.jks","keystorePassword":"sp","keyAlias":"upload"}}}"#;
        fs::write(dir.join("credentials.json"), creds).unwrap();
        assert!(
            upload_key(&dir).is_err(),
            "missing keystore file must fail, not sign with debug"
        );
        fs::write(dir.join("credentials/android/keystore.jks"), b"x").unwrap();
        let (source, key) = upload_key(&dir).unwrap().unwrap();
        assert!(source.ends_with("credentials.json"));
        let get = |k: &str| key.iter().find(|(n, _)| *n == k).unwrap().1.clone();
        assert_eq!(
            get("store.file"),
            dir.join("credentials/android/keystore.jks")
                .display()
                .to_string()
        );
        assert_eq!(get("key.password"), "sp"); // defaults to the store password, like the env path
        assert_eq!(get("key.alias"), "upload");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn workdir_is_stable_and_overlapping_builds_get_their_own_slot() {
        let root = std::env::temp_dir().join(format!("launchbay-work-{}", std::process::id()));
        let repo = Path::new("/x/helm");
        let a = Workdir::claim(&root, repo, "android").unwrap();
        fs::create_dir_all(a.path.join("node_modules")).unwrap();
        let b = Workdir::claim(&root, repo, "android").unwrap();
        assert_ne!(a.path, b.path, "a running build's slot is taken");
        let first = a.path.clone();
        assert!(
            first
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("helm-")
        );
        assert!(first.to_string_lossy().ends_with("-android-0"));
        drop(a);
        assert!(!first.exists(), "removed when the build ends");
        // Another test's fork can hold the lock fd for an instant before its exec closes it.
        let c = (0..100)
            .map(|_| {
                let c = Workdir::claim(&root, repo, "android").unwrap();
                if c.path != first {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                c
            })
            .find(|c| c.path == first);
        assert!(c.is_some(), "the next build gets the same path");
        drop((b, c));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn set_version_code_rewrites_first_line_only() {
        let src = "android {\n    defaultConfig {\n        versionCode 1\n        versionName \"1.0.0\"\n    }\n}\n// versionCode 9\n";
        let out = set_version_code(src, 42).unwrap();
        assert!(out.contains("        versionCode 42\n"));
        assert!(out.contains("// versionCode 9"));
        assert_eq!(out.len(), src.len() + 1);
        assert!(set_version_code("android {}\n", 2).is_none());
    }

    #[test]
    fn kotlin_gradle_files_get_their_version_code_and_package_read() {
        let kts = "android {\n    defaultConfig {\n        applicationId = \"com.example.native\"\n        versionCode = 3\n    }\n}\n";
        assert!(
            set_version_code(kts, 42)
                .unwrap()
                .contains("        versionCode = 42\n")
        );

        let app = crate::submit::tests::tempdir::Dir::new();
        fs::write(app.0.join("gradlew"), "").unwrap();
        fs::create_dir_all(app.0.join("app")).unwrap();
        fs::write(app.0.join("app/build.gradle.kts"), kts).unwrap();
        assert_eq!(android_root(&app.0), app.0);
        assert_eq!(
            gradle_application_id(&app.0).as_deref(),
            Some("com.example.native")
        );

        // A React Native app's Gradle project is android/, Groovy, single quotes or double.
        let rn = crate::submit::tests::tempdir::Dir::new();
        fs::create_dir_all(rn.0.join("android/app")).unwrap();
        fs::write(rn.0.join("android/gradlew"), "").unwrap();
        fs::write(
            rn.0.join("android/app/build.gradle"),
            "    applicationId 'com.example.rn'\n",
        )
        .unwrap();
        assert_eq!(android_root(&rn.0), rn.0.join("android"));
        assert_eq!(
            gradle_application_id(&rn.0).as_deref(),
            Some("com.example.rn")
        );
    }

    #[test]
    fn the_xcode_project_is_in_ios_or_at_a_native_apps_root() {
        let native = crate::submit::tests::tempdir::Dir::new();
        fs::create_dir_all(native.0.join("Sample.xcodeproj")).unwrap();
        assert_eq!(ios_root(&native.0), native.0);
        let rn = crate::submit::tests::tempdir::Dir::new();
        fs::create_dir_all(rn.0.join("ios/App.xcodeproj")).unwrap();
        assert_eq!(ios_root(&rn.0), rn.0.join("ios"));
        // Before prebuild there is no ios/ at all: still ios/, which prebuild will make.
        let fresh = crate::submit::tests::tempdir::Dir::new();
        assert_eq!(ios_root(&fresh.0), fresh.0.join("ios"));
    }

    #[test]
    fn a_flutter_app_is_a_pubspec_on_the_flutter_sdk() {
        let app = crate::submit::tests::tempdir::Dir::new();
        assert!(!is_flutter(&app.0));
        fs::write(
            app.0.join("pubspec.yaml"),
            "name: cli_tool\ndependencies:\n  args: ^2.0.0\n",
        )
        .unwrap();
        assert!(!is_flutter(&app.0), "a plain Dart package isn't");
        fs::write(
            app.0.join("pubspec.yaml"),
            "name: app\ndependencies:\n  flutter:\n    sdk: flutter\n",
        )
        .unwrap();
        assert!(is_flutter(&app.0));
    }

    #[test]
    fn a_release_updates_only_over_a_matching_successful_device_build() {
        let db = crate::db::Db::open(Path::new(":memory:")).unwrap();
        let build = |platform: &str, profile: &str, extra: &[&str]| -> Vec<String> {
            [
                "lb",
                "run-build",
                "--platform",
                platform,
                "--profile",
                profile,
            ]
            .iter()
            .chain(extra)
            .map(|s| s.to_string())
            .collect()
        };
        let add = |cmd: Vec<String>, status: &str, fp: &str, rt: Option<&str>| -> i64 {
            let j = db.insert("android", &cmd, "/app", None, 1).unwrap();
            db.set_fingerprint(j.id, fp, rt).unwrap();
            db.finish(j.id, status, Some(0), None, 2).unwrap();
            j.id
        };
        let args = BuildArgs {
            platform: "android".into(),
            profile: "production".into(),
            project: PathBuf::from("/app"),
            simulator: false,
            apk: false,
            git_ref: None,
            release: true,
        };
        let id = |fp: &str, rt: Option<&str>| (fp.to_string(), rt.map(String::from));
        // Lookalikes that mustn't count: failed, simulator, another platform or profile, and one
        // whose runtime version differs (an update wouldn't reach it).
        add(
            build("android", "production", &[]),
            "failed",
            "F",
            Some("F"),
        );
        add(
            build("ios", "production", &["--simulator"]),
            "succeeded",
            "F",
            Some("F"),
        );
        add(build("ios", "production", &[]), "succeeded", "F", Some("F"));
        add(
            build("android", "preview", &[]),
            "succeeded",
            "F",
            Some("F"),
        );
        add(
            build("android", "production", &[]),
            "succeeded",
            "F",
            Some("old"),
        );
        assert!(
            release_match(&db, &args, 99, Some(&id("F", Some("F"))))
                .unwrap()
                .is_err()
        );

        let good = add(
            build("android", "production", &["--release"]),
            "succeeded",
            "F",
            Some("F"),
        );
        assert_eq!(
            release_match(&db, &args, 99, Some(&id("F", Some("F")))).unwrap(),
            Ok(good)
        );
        // The job being decided doesn't match itself.
        assert!(
            release_match(&db, &args, good, Some(&id("F", Some("F"))))
                .unwrap()
                .is_err()
        );
        // A changed fingerprint builds; so does an app without expo-updates or a fingerprint.
        assert!(
            release_match(&db, &args, 99, Some(&id("G", Some("G"))))
                .unwrap()
                .is_err()
        );
        let why = release_match(&db, &args, 99, Some(&id("F", None)))
            .unwrap()
            .unwrap_err();
        assert!(why.contains("expo-updates"), "{why}");
        assert!(release_match(&db, &args, 99, None).unwrap().is_err());
    }

    #[test]
    fn a_wedged_build_tool_is_stopped_instead_of_left_to_hang() {
        let env = HashMap::new();
        let dir = std::env::temp_dir();
        let run = |script: &str, silence: u64| {
            sh_watched(
                vec!["sh".into(), "-c".into(), script.into()],
                &dir,
                &env,
                std::time::Duration::from_secs(silence),
            )
        };
        run("echo working; echo done", 5).unwrap();
        assert!(run("echo nope; exit 3", 5).is_err());
        let started = std::time::Instant::now();
        let err = run(
            "echo 'e: [ksp] java.lang.OutOfMemoryError: Metaspace'; sleep 60",
            30,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("ran out of memory"), "{err:#}");
        let err = run("echo started; sleep 60", 1).unwrap_err();
        assert!(format!("{err:#}").contains("printed nothing"), "{err:#}");
        // Both were stopped at once, not after their 60-second sleeps.
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn gradle_gets_eas_memory_unless_the_profile_sets_its_own() {
        let mut env = HashMap::new();
        gradle_memory(&mut env);
        assert!(env["GRADLE_OPTS"].contains("MaxMetaspaceSize=1g"));
        let mut env = HashMap::from([("GRADLE_OPTS".to_string(), "-Xmx8g".to_string())]);
        gradle_memory(&mut env);
        assert_eq!(env["GRADLE_OPTS"], "-Xmx8g");
    }

    #[test]
    fn export_options_name_each_profile() {
        let signing = json!({ "team": "ABCDE12345", "certificate": "F00D", "profiles": {
            "com.example.app": "uuid-app", "com.example.app.widget": "uuid-widget" } });
        let plist = export_options("app-store-connect", &signing).unwrap();
        for want in [
            "<string>app-store-connect</string>",
            "<string>manual</string>",
            "<key>teamID</key><string>ABCDE12345</string>",
            "<key>signingCertificate</key><string>F00D</string>",
            "<key>com.example.app</key><string>uuid-app</string>",
            "<key>com.example.app.widget</key><string>uuid-widget</string>",
        ] {
            assert!(plist.contains(want), "missing {want} in {plist}");
        }
        assert!(export_options("app-store-connect", &json!({})).is_err());

        let auto = json!({ "team": "ABCDE12345", "style": "automatic", "profiles": {} });
        let plist = export_options("debugging", &auto).unwrap();
        assert!(
            plist.contains("<string>debugging</string>")
                && plist.contains("<string>automatic</string>")
        );
        assert!(!plist.contains("provisioningProfiles"));
    }
}
