//! Store screenshots, captured instead of taken by hand. The app's `launchbay.json` names the
//! screens (Expo Router paths) and, per store screenshot set, the simulator or emulator to use:
//!
//! ```json
//! { "screenshots": {
//!     "profile": "screenshots",
//!     "routes": ["/", "/remote?mode=keypad", "/settings"],
//!     "ios": { "APP_IPHONE_67": "iPhone 17 Pro Max", "APP_IPAD_PRO_3GEN_129": "iPad Pro 13-inch (M5)" },
//!     "android": { "phoneScreenshots": "Medium_Phone_API_35" } } }
//! ```
//!
//! The job builds the profile (an iOS simulator app or an APK) with launchbay's own build, opens
//! each route on each device with a clean status bar, and saves the shots as an edited listing
//! snapshot to review and push. `"backend": "web"` captures the app's web export in headless
//! Chrome at each set's size instead: no Xcode or emulator, close to but not the native look.
//!
//! iOS asks before opening a deep link sent by `simctl openurl`, which nothing here can answer, so
//! iOS gets the route as a `-route <path>` launch argument (NSUserDefaults; React Native's
//! `Settings.get('route')`), which the app's screenshot build navigates to. Android deep links
//! (`<scheme>://<path>`) open without asking.
use crate::build::{BuildArgs, which};
use crate::db::Db;
use crate::listing::{editable_image, put_blob};
use crate::submit::app_json;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize, Debug)]
pub struct Config {
    #[serde(default = "default_profile")]
    pub profile: String,
    pub routes: Vec<String>,
    #[serde(default)]
    pub backend: Backend,
    /// Seconds to let each screen settle before capturing.
    #[serde(default = "default_wait")]
    pub wait: u64,
    /// "light" or "dark" on every device, so the sets match; unset leaves each device as it is.
    #[serde(default)]
    pub appearance: Option<Appearance>,
    #[serde(default)]
    pub ios: BTreeMap<String, String>,
    #[serde(default)]
    pub android: BTreeMap<String, String>,
}

#[derive(Deserialize, Debug, Default, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Simulator,
    Web,
}

#[derive(Deserialize, Debug, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Light,
    Dark,
}

fn default_profile() -> String {
    "screenshots".into()
}

fn default_wait() -> u64 {
    5
}

impl Config {
    /// The set -> device map for a platform.
    pub fn sets(&self, platform: &str) -> &BTreeMap<String, String> {
        if platform == "ios" {
            &self.ios
        } else {
            &self.android
        }
    }
}

/// Reads and checks `launchbay.json`'s `screenshots`, for `platform` if given.
pub fn load(project: &Path, platform: Option<&str>) -> Result<Config> {
    let path = project.join("launchbay.json");
    let Ok(text) = fs::read_to_string(&path) else {
        let app = project
            .file_name()
            .map_or("this app".into(), |n| n.to_string_lossy());
        bail!(
            "{app} has no launchbay.json yet; it lists the screens and devices to capture \
             (see Store screenshots in launchbay's README)"
        );
    };
    let json: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let cfg: Config = serde_json::from_value(json["screenshots"].clone())
        .with_context(|| format!("{}: \"screenshots\"", path.display()))?;
    if cfg.routes.is_empty() {
        bail!("launchbay.json: screenshots.routes is empty");
    }
    if let Some(r) = cfg.routes.iter().find(|r| !r.starts_with('/')) {
        bail!("launchbay.json: route {r:?} should be a path like \"/settings\"");
    }
    for p in ["ios", "android"] {
        if let Some(set) = cfg
            .sets(p)
            .keys()
            .find(|s| !editable_image(p, &format!("{s}.1")))
        {
            bail!("launchbay.json: {set:?} is not a {p} screenshot set");
        }
    }
    if let Some(p) = platform
        && cfg.sets(p).is_empty()
    {
        bail!("launchbay.json: no {p} screenshot sets under screenshots.{p}");
    }
    Ok(cfg)
}

pub struct Args {
    pub platform: String,
    pub project: PathBuf,
    pub locale: String,
}

pub fn run(a: Args) -> Result<()> {
    let job: i64 = std::env::var("LAUNCHBAY_JOB_ID")
        .context("run-screenshots is meant to be started by the daemon")?
        .parse()?;
    let home = crate::home();
    let cfg = load(&a.project, Some(&a.platform))?;
    let shots_dir = home
        .join("artifacts")
        .join(job.to_string())
        .join("screenshots");
    fs::create_dir_all(&shots_dir)?;
    let build = |platform: &str| {
        crate::build::run(BuildArgs {
            platform: platform.into(),
            profile: cfg.profile.clone(),
            project: a.project.clone(),
            simulator: platform == "ios",
            apk: platform == "android",
            git_ref: None,
            release: false,
        })
        .and_then(|a| a.context("the build produced no artifact"))
    };
    let mut captured: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    match cfg.backend {
        Backend::Simulator => {
            let artifact = build(&a.platform)?;
            for (set, device) in cfg.sets(&a.platform) {
                let dir = shots_dir.join(set);
                fs::create_dir_all(&dir)?;
                step(&format!("{set}: {device}"));
                let files = if a.platform == "ios" {
                    let bundle = app_json(&a.project, "/expo/ios/bundleIdentifier")
                        .context("no expo.ios.bundleIdentifier in app.json")?;
                    ios_capture(device, &artifact, &bundle, &cfg, &dir)?
                } else {
                    let package = app_json(&a.project, "/expo/android/package")
                        .context("no expo.android.package in app.json")?;
                    let scheme = app_json(&a.project, "/expo/scheme").context(
                        "no expo.scheme in app.json; Android screenshots open routes as deep links",
                    )?;
                    android_capture(device, &artifact, &package, &scheme, &cfg, &dir)?
                };
                captured.insert(set.clone(), files);
            }
        }
        Backend::Web => {
            let site = build("web")?;
            if !site.join("index.html").is_file() {
                bail!(
                    "the web export has no index.html; set expo.web.output to \"static\" or \"single\" \
                     (\"server\" renders pages on a server, which screenshots don't run)"
                );
            }
            let server = serve(&site)?;
            let chrome = chrome().context(
                "the web backend needs Google Chrome (or chromium on PATH) for headless captures",
            )?;
            for set in cfg.sets(&a.platform).keys() {
                let (w, h, scale) = viewport(set);
                let dir = shots_dir.join(set);
                fs::create_dir_all(&dir)?;
                step(&format!("{set}: {w}x{h} at {scale}x in headless Chrome"));
                let mut files = Vec::new();
                for (n, route) in cfg.routes.iter().enumerate() {
                    let file = dir.join(format!("{}.png", n + 1));
                    web_capture(
                        &chrome,
                        &format!("{server}/__frame/{w}/{h}{route}"),
                        (w, h, scale),
                        cfg.wait,
                        cfg.appearance,
                        &file,
                    )?;
                    println!("{route} -> {}", file.display());
                    files.push(file);
                }
                captured.insert(set.clone(), files);
            }
        }
    }
    save(&home, job, &a, &captured)
}

/// Adds the captures to the newest snapshot of the locale (keeping its text and other images) as
/// a new edited snapshot.
fn save(home: &Path, job: i64, a: &Args, captured: &BTreeMap<String, Vec<PathBuf>>) -> Result<()> {
    let db = Db::open(&home.join("launchbay.db"))?;
    let project = a.project.to_string_lossy();
    let latest = db
        .listings(&project, &a.platform, 200)?
        .into_iter()
        .find(|l| l.locale == a.locale);
    let (fields, mut images) = latest.map(|l| (l.fields, l.images)).unwrap_or_default();
    for (set, files) in captured {
        images.retain(|k, _| !k.starts_with(&format!("{set}.")));
        for (n, file) in files.iter().enumerate() {
            let bytes = fs::read(file)?;
            if let (Some(size), Some(want)) = (png_size(&bytes), expected(set))
                && !want.contains(&size)
            {
                println!(
                    "warning: {} is {}x{}; the store expects {} for {set}",
                    file.display(),
                    size.0,
                    size.1,
                    want.iter()
                        .map(|(w, h)| format!("{w}x{h}"))
                        .collect::<Vec<_>>()
                        .join(" or ")
                );
            }
            images.insert(format!("{set}.{}", n + 1), put_blob(home, &bytes)?);
        }
    }
    let l = db.insert_listing(
        &project,
        &a.platform,
        &a.locale,
        "edited",
        &fields,
        &images,
        Some(job),
        crate::daemon::now(),
    )?;
    let count: usize = captured.values().map(Vec::len).sum();
    println!(
        "\n==> Saved {count} screenshots to the {} {} listing as an edit (snapshot {}); review them in the app's Store listings, then push",
        a.platform, a.locale, l.id
    );
    Ok(())
}

fn step(msg: &str) {
    println!("\n==> {msg}");
}

pub(crate) fn run_ok(cmd: &mut Command, what: &str) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("{what}: could not start"))?;
    if !out.status.success() {
        bail!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---- iOS simulator ----

pub(crate) fn simctl(args: &[&str]) -> Command {
    let mut c = Command::new("xcrun");
    c.arg("simctl").args(args);
    c
}

/// (udid, booted) of an available simulator with this name, preferring a booted one.
fn find_simulator(name: &str) -> Result<(String, bool)> {
    let list: serde_json::Value = serde_json::from_str(&run_ok(
        &mut simctl(&["list", "devices", "available", "-j"]),
        "listing simulators",
    )?)?;
    let devices: Vec<&serde_json::Value> = list["devices"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|v| v.as_array())
        .flatten()
        .collect();
    let mut matches: Vec<&&serde_json::Value> =
        devices.iter().filter(|d| d["name"] == name).collect();
    matches.sort_by_key(|d| d["state"] != "Booted");
    if let Some(d) = matches.first() {
        return Ok((
            d["udid"].as_str().unwrap_or_default().to_string(),
            d["state"] == "Booted",
        ));
    }
    let mut names: Vec<&str> = devices.iter().filter_map(|d| d["name"].as_str()).collect();
    names.sort();
    names.dedup();
    bail!(
        "no available simulator named {name:?}. Add one in Xcode (Window > Devices and Simulators) \
         or with `xcrun simctl create`. Available: {}",
        names.join(", ")
    )
}

fn ios_capture(
    device: &str,
    app: &Path,
    bundle: &str,
    cfg: &Config,
    dir: &Path,
) -> Result<Vec<PathBuf>> {
    let (udid, booted) = find_simulator(device)?;
    if !booted {
        run_ok(&mut simctl(&["boot", &udid]), "booting the simulator")?;
    }
    let result = (|| {
        run_ok(
            &mut simctl(&["bootstatus", &udid, "-b"]),
            "waiting for the simulator",
        )?;
        run_ok(
            &mut simctl(&[
                "status_bar",
                &udid,
                "override",
                "--time",
                "9:41",
                "--batteryState",
                "charged",
                "--batteryLevel",
                "100",
                "--wifiBars",
                "3",
                "--cellularBars",
                "4",
                "--dataNetwork",
                "wifi",
            ]),
            "setting the status bar",
        )?;
        if let Some(a) = cfg.appearance {
            let mode = if a == Appearance::Dark {
                "dark"
            } else {
                "light"
            };
            run_ok(
                &mut simctl(&["ui", &udid, "appearance", mode]),
                "setting the appearance",
            )?;
        }
        run_ok(
            simctl(&["install", &udid]).arg(app),
            "installing the app on the simulator",
        )?;
        let mut files = Vec::new();
        for (n, route) in cfg.routes.iter().enumerate() {
            let _ = simctl(&["terminate", &udid, bundle]).output();
            let mut launch = simctl(&["launch", &udid, bundle]);
            if route != "/" {
                launch.args(["-route", route]);
            }
            run_ok(&mut launch, "launching the app")?;
            thread::sleep(Duration::from_secs(cfg.wait));
            let file = dir.join(format!("{}.png", n + 1));
            run_ok(
                simctl(&["io", &udid, "screenshot"]).arg(&file),
                "taking a screenshot",
            )?;
            println!("{route} -> {}", file.display());
            files.push(file);
        }
        Ok(files)
    })();
    let _ = simctl(&["status_bar", &udid, "clear"]).output();
    let _ = simctl(&["terminate", &udid, bundle]).output();
    if !booted {
        let _ = simctl(&["shutdown", &udid]).output();
    }
    result
}

// ---- Android emulator ----

pub(crate) fn sdk_tool(rel: &str, name: &str) -> Option<String> {
    ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .map(|sdk| Path::new(&sdk).join(rel))
        .find(|p| p.is_file())
        .map(|p| p.display().to_string())
        .or_else(|| which(name))
}

pub(crate) struct Emulator {
    adb: String,
    pub(crate) serial: String,
    started: Option<Child>,
}

impl Emulator {
    pub(crate) fn adb(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.adb);
        c.args(["-s", &self.serial]).args(args);
        c
    }

    pub(crate) fn shell(&self, cmd: &str) -> Result<String> {
        run_ok(&mut self.adb(&["shell", cmd]), &format!("adb shell {cmd}"))
    }

    fn demo(&self, command: &str, extras: &str) -> Result<()> {
        self.shell(&format!(
            "am broadcast -a com.android.systemui.demo -e command {command} {extras}"
        ))
        .map(drop)
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.demo("exit", "");
        if let Some(mut child) = self.started.take() {
            let _ = self.adb(&["emu", "kill"]).output();
            let _ = child.wait();
        }
    }
}

/// An emulator running this AVD: one already running, else one started headless (and stopped
/// again when dropped).
pub(crate) fn emulator(avd: &str) -> Result<Emulator> {
    let adb = sdk_tool("platform-tools/adb", "adb").context("no adb; set ANDROID_HOME")?;
    let emu = sdk_tool("emulator/emulator", "emulator")
        .context("no Android emulator; set ANDROID_HOME")?;
    let avds = run_ok(Command::new(&emu).arg("-list-avds"), "listing AVDs")?;
    if !avds.lines().any(|l| l.trim() == avd) {
        bail!(
            "no AVD named {avd:?}. Create one in Android Studio's Device Manager or with `avdmanager create avd`. \
             Available: {}",
            avds.split_whitespace().collect::<Vec<_>>().join(", ")
        );
    }
    let devices = run_ok(Command::new(&adb).arg("devices"), "listing adb devices")?;
    let serials: Vec<&str> = devices
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|s| s.starts_with("emulator-"))
        .collect();
    for s in &serials {
        let name = Command::new(&adb)
            .args(["-s", s, "emu", "avd", "name"])
            .output();
        if name.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().next() == Some(avd)) {
            return Ok(Emulator {
                adb,
                serial: s.to_string(),
                started: None,
            });
        }
    }
    let port = (5580..5680)
        .step_by(2)
        .find(|p| !serials.contains(&format!("emulator-{p}").as_str()))
        .context("no free emulator port")?;
    println!("starting {avd} headless on port {port}");
    // Its output is kept, so a boot that never finishes can say why.
    let log = crate::home()
        .join("logs")
        .join(format!("emulator-{port}.log"));
    fs::create_dir_all(log.parent().expect("has a parent"))?;
    let out = fs::File::create(&log)?;
    let child = Command::new(&emu)
        .args(["-avd", avd, "-port", &port.to_string()])
        .args([
            "-no-window",
            "-no-audio",
            "-no-boot-anim",
            "-no-snapshot-save",
        ])
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()
        .context("starting the emulator")?;
    let e = Emulator {
        adb,
        serial: format!("emulator-{port}"),
        started: Some(child),
    };
    wait_for_boot(&e, &log, BOOT_LIMIT)?;
    Ok(e)
}

const BOOT_LIMIT: Duration = Duration::from_secs(300);

/// Waits for the emulator to finish booting, all of it inside `limit`. `adb wait-for-device`
/// isn't used: it waits forever while a device is listed but offline, which is how a boot hangs
/// (the mini's launch test sat an hour that way). On timeout the emulator stops (when `e` is
/// dropped) and the error says what adb saw, with the emulator's last output.
fn wait_for_boot(e: &Emulator, log: &Path, limit: Duration) -> Result<()> {
    let start = Instant::now();
    loop {
        // Fails at once while the device is missing or offline.
        if e.shell("getprop sys.boot_completed")
            .unwrap_or_default()
            .trim()
            == "1"
        {
            return Ok(());
        }
        if start.elapsed() > limit {
            let state = e
                .adb(&["get-state"])
                .output()
                .map(|o| {
                    String::from_utf8_lossy(if o.status.success() {
                        &o.stdout
                    } else {
                        &o.stderr
                    })
                    .trim()
                    .to_string()
                })
                .unwrap_or_default();
            let text = fs::read_to_string(log).unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().take(15).collect();
            bail!(
                "the emulator didn't finish booting in {} minutes (adb: {}); its last output, from {}:\n{}",
                limit.as_secs() / 60,
                if state.is_empty() {
                    "no answer"
                } else {
                    &state
                },
                log.display(),
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            );
        }
        thread::sleep(Duration::from_secs(2));
    }
}

fn android_capture(
    avd: &str,
    apk: &Path,
    package: &str,
    scheme: &str,
    cfg: &Config,
    dir: &Path,
) -> Result<Vec<PathBuf>> {
    let e = emulator(avd)?;
    e.shell("settings put global sysui_demo_allowed 1")?;
    e.demo("enter", "")?;
    e.demo("clock", "-e hhmm 0941")?;
    e.demo("battery", "-e level 100 -e plugged false")?;
    e.demo("network", "-e wifi show -e level 4")?;
    e.demo("network", "-e mobile show -e datatype none -e level 4")?;
    e.demo("notifications", "-e visible false")?;
    if let Some(a) = cfg.appearance {
        let night = if a == Appearance::Dark { "yes" } else { "no" };
        e.shell(&format!("cmd uimode night {night}"))?;
    }
    if let Err(err) = run_ok(e.adb(&["install", "-r"]).arg(apk), "installing the APK") {
        // An update keeps the old copy until the new one is in; a nearly full emulator can't.
        if !err.to_string().contains("INSUFFICIENT_STORAGE") {
            return Err(err);
        }
        println!("the emulator is short on space; uninstalling the old {package} and retrying");
        let _ = e.adb(&["uninstall", package]).output();
        run_ok(e.adb(&["install"]).arg(apk), "installing the APK")?;
    }
    let mut files = Vec::new();
    for (n, route) in cfg.routes.iter().enumerate() {
        e.shell(&format!("am force-stop {package}"))?;
        let url = format!("{scheme}://{}", route.trim_start_matches('/'));
        // adb shell joins its arguments into one device shell command: quote the URL (? and &).
        e.shell(&format!(
            "am start -W -a android.intent.action.VIEW -d '{}' {package}",
            url.replace('\'', "'\\''")
        ))?;
        thread::sleep(Duration::from_secs(cfg.wait));
        let file = dir.join(format!("{}.png", n + 1));
        let png = e.adb(&["exec-out", "screencap", "-p"]).output()?;
        if !png.status.success() || png_size(&png.stdout).is_none() {
            bail!(
                "screencap failed: {}",
                String::from_utf8_lossy(&png.stderr).trim()
            );
        }
        fs::write(&file, &png.stdout)?;
        println!("{route} -> {}", file.display());
        files.push(file);
    }
    let _ = e.shell(&format!("am force-stop {package}"));
    Ok(files)
}

// ---- web ----

/// CSS viewport and device scale per set, giving the store's pixel size.
fn viewport(set: &str) -> (u32, u32, f32) {
    match set {
        "APP_IPHONE_67" => (440, 956, 3.0),           // 1320x2868
        "APP_IPHONE_65" => (414, 896, 3.0),           // 1242x2688
        "APP_IPAD_PRO_3GEN_129" => (1032, 1376, 2.0), // 2064x2752
        "sevenInchScreenshots" => (600, 960, 2.0),    // 1200x1920
        "tenInchScreenshots" => (800, 1280, 2.0),     // 1600x2560
        _ => (360, 780, 3.0),                         // phone: 1080x2340
    }
}

/// Pixel sizes App Store Connect accepts per display type (Play takes a range of sizes).
fn expected(set: &str) -> Option<&'static [(u32, u32)]> {
    match set {
        "APP_IPHONE_67" => Some(&[(1290, 2796), (1320, 2868)]),
        "APP_IPHONE_65" => Some(&[(1242, 2688), (1284, 2778)]),
        "APP_IPAD_PRO_3GEN_129" => Some(&[(2048, 2732), (2064, 2752)]),
        _ => None,
    }
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let n = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
    Some((n(16), n(20)))
}

fn chrome() -> Option<String> {
    let mac = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
    Path::new(mac)
        .is_file()
        .then(|| mac.to_string())
        .or_else(|| {
            ["google-chrome", "chromium", "chromium-browser"]
                .iter()
                .find_map(|n| which(n))
        })
}

fn web_capture(
    chrome: &str,
    url: &str,
    (w, h, scale): (u32, u32, f32),
    wait: u64,
    appearance: Option<Appearance>,
    file: &Path,
) -> Result<()> {
    let profile = std::env::temp_dir().join(format!("launchbay-chrome-{}", std::process::id()));
    run_ok(
        Command::new(chrome)
            .args([
                "--headless=new",
                "--hide-scrollbars",
                "--disable-gpu",
                "--no-first-run",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--window-size={w},{h}"))
            .arg(format!("--force-device-scale-factor={scale}"))
            .args((appearance == Some(Appearance::Dark)).then_some("--force-dark-mode"))
            .arg(format!("--virtual-time-budget={}", wait * 1000))
            .arg(format!("--screenshot={}", file.display()))
            .arg(url),
        "headless Chrome",
    )?;
    let _ = fs::remove_dir_all(&profile);
    if !file.is_file() {
        bail!("headless Chrome saved no screenshot for {url}");
    }
    Ok(())
}

/// Serves an `expo export` web build on 127.0.0.1 for as long as the job runs: a file if the path
/// names one, else `<path>.html` (static output), else index.html (single-page output).
fn serve(root: &Path) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let root = root.to_path_buf();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let root = root.clone();
            thread::spawn(move || {
                let _ = respond(&root, stream);
            });
        }
    });
    Ok(base)
}

fn respond(root: &Path, mut stream: std::net::TcpStream) -> Result<()> {
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("/");
    if let Some(html) = frame(path) {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        )?;
        return Ok(());
    }
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("/")
        .trim_start_matches('/');
    // No climbing out of the export.
    let safe = !path.split('/').any(|seg| seg == "..");
    let candidates = [
        root.join(path),
        root.join(format!("{path}.html")),
        root.join(path).join("index.html"),
        root.join("index.html"),
    ];
    let file = candidates.iter().filter(|_| safe).find(|p| p.is_file());
    let (status, body, kind) = match file {
        Some(f) => {
            let mut body = Vec::new();
            fs::File::open(f)?.read_to_end(&mut body)?;
            ("200 OK", body, content_type(f))
        }
        None => ("404 Not Found", b"not found".to_vec(), "text/plain"),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    Ok(())
}

/// `/__frame/<w>/<h><route>`: a page holding the route in a w x h CSS-pixel iframe at the top
/// left. Headless Chrome won't lay a page out narrower than 500px, but an iframe can be any size,
/// and a window of w x h captures exactly it.
fn frame(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/__frame/")?;
    let mut parts = rest.splitn(3, '/');
    let w: u32 = parts.next()?.parse().ok()?;
    let h: u32 = parts.next()?.parse().ok()?;
    let route = format!("/{}", parts.next().unwrap_or(""));
    let src = route
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Some(format!(
        "<!doctype html><html><body style=\"margin:0;overflow:hidden\">\
         <iframe src=\"{src}\" style=\"border:0;display:block;width:{w}px;height:{h}px\"></iframe>\
         </body></html>"
    ))
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boot_that_never_finishes_times_out_with_the_emulators_output() {
        let d = crate::submit::tests::tempdir::Dir::new();
        // An adb that answers like one whose device stays offline.
        let adb = d.0.join("adb");
        fs::write(
            &adb,
            "#!/bin/sh\necho 'error: device offline' >&2\nexit 1\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&adb, fs::Permissions::from_mode(0o755)).unwrap();
        let log = d.0.join("emulator.log");
        fs::write(&log, "INFO | booting\nWARNING | the last thing it said\n").unwrap();
        let e = Emulator {
            adb: adb.display().to_string(),
            serial: "emulator-5580".into(),
            started: None,
        };
        let t = Instant::now();
        let err = wait_for_boot(&e, &log, Duration::from_millis(100))
            .unwrap_err()
            .to_string();
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "it doesn't wait past its limit"
        );
        assert!(err.contains("didn't finish booting"), "{err}");
        assert!(err.contains("device offline"), "says what adb saw: {err}");
        assert!(
            err.contains("the last thing it said"),
            "shows the emulator's output: {err}"
        );
    }
    use crate::submit::tests::tempdir;

    #[test]
    fn config_checks_routes_and_sets() {
        let dir = tempdir::Dir::new();
        let write =
            |v: serde_json::Value| fs::write(dir.0.join("launchbay.json"), v.to_string()).unwrap();
        write(serde_json::json!({ "screenshots": {
            "routes": ["/", "/settings"],
            "ios": { "APP_IPHONE_67": "iPhone 17 Pro Max" },
        } }));
        let cfg = load(&dir.0, Some("ios")).unwrap();
        assert_eq!(
            (cfg.profile.as_str(), cfg.wait, cfg.backend),
            ("screenshots", 5, Backend::Simulator)
        );
        let err = load(&dir.0, Some("android")).unwrap_err().to_string();
        assert!(err.contains("no android screenshot sets"), "{err}");
        write(
            serde_json::json!({ "screenshots": { "routes": ["settings"], "ios": { "APP_IPHONE_67": "x" } } }),
        );
        assert!(
            load(&dir.0, None)
                .unwrap_err()
                .to_string()
                .contains("should be a path")
        );
        write(
            serde_json::json!({ "screenshots": { "routes": ["/"], "ios": { "phoneScreenshots": "x" } } }),
        );
        assert!(
            load(&dir.0, None)
                .unwrap_err()
                .to_string()
                .contains("not a ios screenshot set")
        );
    }

    #[test]
    fn web_viewports_give_the_store_sizes() {
        for set in ["APP_IPHONE_67", "APP_IPHONE_65", "APP_IPAD_PRO_3GEN_129"] {
            let (w, h, s) = viewport(set);
            let px = ((w as f32 * s) as u32, (h as f32 * s) as u32);
            assert!(expected(set).unwrap().contains(&px), "{set}: {px:?}");
        }
    }

    #[test]
    fn server_serves_files_html_routes_and_falls_back_to_index() {
        let dir = tempdir::Dir::new();
        fs::write(dir.0.join("index.html"), "home").unwrap();
        fs::write(dir.0.join("settings.html"), "settings").unwrap();
        fs::create_dir_all(dir.0.join("_expo")).unwrap();
        fs::write(dir.0.join("_expo/app.js"), "js").unwrap();
        let base = serve(&dir.0).unwrap();
        let get = |p: &str| {
            let res = crate::submit::agent()
                .get(&format!("{base}{p}"))
                .call()
                .unwrap();
            let kind = res.headers()["content-type"].to_str().unwrap().to_string();
            (res.into_body().read_to_string().unwrap(), kind)
        };
        assert_eq!(get("/settings?x=1").0, "settings");
        assert_eq!(
            get("/_expo/app.js"),
            ("js".into(), "text/javascript".into())
        );
        assert_eq!(get("/remote").0, "home");
        assert_eq!(get("/../etc/passwd").0, "not found");
        let (html, kind) = get("/__frame/440/956/remote?mode=apps&x=1");
        assert!(kind.starts_with("text/html"));
        assert!(
            html.contains(r#"src="/remote?mode=apps&amp;x=1""#),
            "{html}"
        );
        assert!(html.contains("width:440px;height:956px"), "{html}");
    }
}
