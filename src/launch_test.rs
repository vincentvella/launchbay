//! The launch test: before an upload, the build is installed on a simulator or emulator and
//! launched, and if its process has died a few seconds later nothing is uploaded. caliburr 1.2.1
//! passed every build check, shipped without its server settings and crashed on launch, and App
//! Review was the first to open it.
//!
//! Android tests the artifact itself: an .apk as is, an .aab as the universal APK bundletool
//! makes from it (debug-signed, which an emulator accepts). An App Store .ipa can't run in the
//! simulator, so iOS builds a simulator copy of the same commit with the same profile and tests
//! that.
use crate::screenshots::{Emulator, emulator, run_ok, sdk_tool, simctl};
use anyhow::{Context, Result, bail};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, SystemTime},
};

/// How long the app has to stay up. A release build that's going to crash at startup has done
/// so well before this, even on an emulator's cold start.
const SURVIVE: Duration = Duration::from_secs(15);

/// The build an artifact came from, for building a simulator copy of it.
pub struct Source {
    pub profile: String,
    pub git_ref: Option<String>,
}

pub fn run(artifact: &Path, project: &Path, source: Option<&Source>) -> Result<()> {
    step("Launch test: does the build start?");
    match crate::submit::platform_of(artifact)? {
        "ios" => {
            let source = source.context(
                "an .ipa can't run in the simulator, so the launch test builds a simulator copy of \
                 its commit, and a bare .ipa doesn't say which commit. Submit the build job \
                 (`--job`), or skip the test with --no-launch-test",
            )?;
            ios(project, source)
        }
        _ => android(artifact),
    }
}

fn step(msg: &str) {
    println!("\n==> {msg}");
}

fn ios(project: &Path, source: &Source) -> Result<()> {
    if source.git_ref.is_none() {
        println!(
            "note: the build was of the working tree, so the simulator copy is of the working tree \
             as it is now"
        );
    }
    let app = crate::build::run(crate::build::BuildArgs {
        platform: "ios".into(),
        profile: source.profile.clone(),
        project: project.to_path_buf(),
        simulator: true,
        apk: false,
        git_ref: source.git_ref.clone(),
        release: false,
    })?
    .context("the simulator build produced no app")?;
    let result = ios_launch(&app);
    // The copy was only for the test: the job's artifact is the upload, not this.
    let _ = fs::remove_dir_all(&app);
    result
}

fn ios_launch(app: &Path) -> Result<()> {
    let plist = app.join("Info.plist");
    let key = |k: &str| {
        run_ok(
            Command::new("plutil")
                .args(["-extract", k, "raw"])
                .arg(&plist),
            &format!("reading {k}"),
        )
        .map(|s| s.trim().to_string())
    };
    let (bundle, executable) = (key("CFBundleIdentifier")?, key("CFBundleExecutable")?);
    let (udid, booted) = iphone()?;
    if !booted {
        run_ok(&mut simctl(&["boot", &udid]), "booting the simulator")?;
    }
    let result = (|| {
        run_ok(
            &mut simctl(&["bootstatus", &udid, "-b"]),
            "waiting for the simulator",
        )?;
        run_ok(simctl(&["install", &udid]).arg(app), "installing the app")?;
        let started = SystemTime::now();
        // Prints "<bundle>: <pid>"; a simulator app is a process on this Mac.
        let out = run_ok(
            &mut simctl(&["launch", "--terminate-running-process", &udid, &bundle]),
            "launching the app",
        )?;
        let pid: i32 = out
            .rsplit(':')
            .next()
            .and_then(|p| p.trim().parse().ok())
            .with_context(|| format!("no pid in simctl's output: {out}"))?;
        println!(
            "launched {bundle} (pid {pid}); waiting {}s",
            SURVIVE.as_secs()
        );
        thread::sleep(SURVIVE);
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        let _ = simctl(&["terminate", &udid, &bundle]).output();
        if !alive {
            let report = crash_report(&executable, started)
                .map(|r| format!("\ncrash report: {}", r.display()))
                .unwrap_or_default();
            bail!(
                "{bundle} quit within {}s of launch in the simulator, so it isn't uploaded{report}",
                SURVIVE.as_secs()
            );
        }
        println!("{bundle} is still running: launch test passed");
        Ok(())
    })();
    if !booted {
        let _ = simctl(&["shutdown", &udid]).output();
    }
    result
}

/// A booted iPhone simulator, else the first available one: (udid, booted).
fn iphone() -> Result<(String, bool)> {
    let list: serde_json::Value = serde_json::from_str(&run_ok(
        &mut simctl(&["list", "devices", "available", "-j"]),
        "listing simulators",
    )?)?;
    let mut phones: Vec<&serde_json::Value> = list["devices"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|v| v.as_array())
        .flatten()
        .filter(|d| d["name"].as_str().is_some_and(|n| n.starts_with("iPhone")))
        .collect();
    phones.sort_by_key(|d| d["state"] != "Booted");
    let d = phones.first().context(
        "no iPhone simulator to run the launch test on; add one in Xcode (Window > Devices and \
         Simulators), or skip the test with --no-launch-test",
    )?;
    Ok((
        d["udid"].as_str().unwrap_or_default().to_string(),
        d["state"] == "Booted",
    ))
}

/// The newest crash report for `executable` written since `since`.
fn crash_report(executable: &str, since: SystemTime) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var("HOME").ok()?).join("Library/Logs/DiagnosticReports");
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(executable))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(t, _)| *t >= since)
        .max()
        .map(|(_, p)| p)
}

fn android(artifact: &Path) -> Result<()> {
    let tmp = tempdir()?;
    let apk = if artifact.extension().is_some_and(|e| e == "aab") {
        universal_apk(artifact, &tmp)?
    } else {
        artifact.to_path_buf()
    };
    let package = package_of(&apk)?;
    let e = any_emulator()?;
    install(&e, &apk, &package)?;
    e.shell(&format!("am force-stop {package}"))?;
    let _ = e.adb(&["logcat", "-c", "-b", "crash"]).output();
    e.shell(&format!(
        "monkey -p {package} -c android.intent.category.LAUNCHER 1"
    ))?;
    println!(
        "launched {package} on {}; waiting {}s",
        e.serial,
        SURVIVE.as_secs()
    );
    thread::sleep(SURVIVE);
    let pid = e
        .shell(&format!("pidof {package}"))
        .unwrap_or_default()
        .trim()
        .to_string();
    let crash = run_ok(
        &mut e.adb(&["logcat", "-d", "-b", "crash"]),
        "reading crashes",
    )
    .unwrap_or_default();
    let _ = e.shell(&format!("am force-stop {package}"));
    let _ = fs::remove_dir_all(&tmp);
    if pid.is_empty() {
        let crash: Vec<&str> = crash.lines().take(20).collect();
        bail!(
            "{package} quit within {}s of launch on the emulator, so it isn't uploaded\n{}",
            SURVIVE.as_secs(),
            crash.join("\n")
        );
    }
    println!("{package} is still running (pid {pid}): launch test passed");
    Ok(())
}

fn tempdir() -> Result<PathBuf> {
    let job = std::env::var("LAUNCHBAY_JOB_ID").unwrap_or_else(|_| std::process::id().to_string());
    let dir = crate::home()
        .join("work")
        .join(format!("launch-test-{job}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The universal APK of an .aab, debug-signed by bundletool.
fn universal_apk(aab: &Path, dir: &Path) -> Result<PathBuf> {
    let bundletool = sdk_tool("bundletool", "bundletool").context(
        "the launch test turns the .aab into an APK with bundletool, which isn't installed \
         (`brew install bundletool`); or skip the test with --no-launch-test",
    )?;
    let apks = dir.join("app.apks");
    let key = test_key(&crate::home())?;
    run_ok(
        Command::new(bundletool)
            .args(["build-apks", "--mode=universal", "--overwrite"])
            // Signed explicitly: left to itself bundletool signs with ~/.android/debug.keystore,
            // and on a Mac without one (the mini) it leaves the APK unsigned, which won't install
            // (INSTALL_PARSE_FAILED_NO_CERTIFICATES).
            .arg(format!("--ks={}", key.display()))
            .args([
                format!("--ks-pass=pass:{TEST_KEY_PASS}"),
                format!("--ks-key-alias={TEST_KEY_ALIAS}"),
                format!("--key-pass=pass:{TEST_KEY_PASS}"),
            ])
            .arg(format!("--bundle={}", aab.display()))
            .arg(format!("--output={}", apks.display())),
        "making a universal APK with bundletool",
    )?;
    run_ok(
        Command::new("unzip")
            .args(["-o", "-q"])
            .arg(&apks)
            .arg("universal.apk")
            .arg("-d")
            .arg(dir),
        "unpacking the universal APK",
    )?;
    Ok(dir.join("universal.apk"))
}

/// The launch test's own signing key: throwaway, since the APK only ever goes to the emulator, so
/// its password is no secret.
const TEST_KEY_ALIAS: &str = "launchtest";
const TEST_KEY_PASS: &str = "launchtest";

/// Launchbay's key for signing launch-test APKs, made with keytool the first time.
fn test_key(home: &Path) -> Result<PathBuf> {
    let ks = home.join("launch-test.keystore");
    if ks.is_file() {
        return Ok(ks);
    }
    fs::create_dir_all(home)?;
    let tmp = home.join("launch-test.keystore.new");
    let _ = fs::remove_file(&tmp);
    run_ok(
        Command::new(crate::android_keys::keytool())
            .args([
                "-genkeypair",
                "-storetype",
                "PKCS12",
                "-keyalg",
                "RSA",
                "-keysize",
                "2048",
            ])
            .args(["-validity", "10000", "-alias", TEST_KEY_ALIAS])
            .args(["-dname", "CN=Launchbay launch test"])
            .args([
                "-storepass",
                TEST_KEY_PASS,
                "-keypass",
                TEST_KEY_PASS,
                "-keystore",
            ])
            .arg(&tmp),
        "making the launch test's signing key with keytool",
    )?;
    fs::rename(&tmp, &ks)?;
    Ok(ks)
}

/// The APK's package name, from aapt2 in the newest build-tools.
pub(crate) fn package_of(apk: &Path) -> Result<String> {
    let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .find_map(|v| std::env::var(v).ok())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join("Library/Android/sdk"))
        })
        .context("no Android SDK; set ANDROID_HOME")?;
    let mut tools: Vec<PathBuf> = fs::read_dir(sdk.join("build-tools"))
        .context("no build-tools in the Android SDK")?
        .flatten()
        .map(|e| e.path().join("aapt2"))
        .filter(|p| p.is_file())
        .collect();
    tools.sort();
    let aapt2 = tools.last().context("no aapt2 in the SDK's build-tools")?;
    let out = run_ok(
        Command::new(aapt2).args(["dump", "packagename"]).arg(apk),
        "reading the APK's package name",
    )?;
    Ok(out.trim().to_string())
}

/// A running emulator, else the first AVD started headless.
fn any_emulator() -> Result<Emulator> {
    let emu = sdk_tool("emulator/emulator", "emulator")
        .context("no Android emulator; set ANDROID_HOME")?;
    let adb = sdk_tool("platform-tools/adb", "adb").context("no adb; set ANDROID_HOME")?;
    let devices = run_ok(Command::new(&adb).arg("devices"), "listing adb devices")?;
    let running = devices
        .lines()
        .filter(|l| l.ends_with("\tdevice"))
        .filter_map(|l| l.split_whitespace().next())
        .find(|s| s.starts_with("emulator-"));
    let avd = match running {
        Some(s) => {
            let out = run_ok(
                Command::new(&adb).args(["-s", s, "emu", "avd", "name"]),
                "naming the running emulator",
            )?;
            out.lines().next().unwrap_or_default().trim().to_string()
        }
        None => run_ok(Command::new(&emu).arg("-list-avds"), "listing AVDs")?
            .lines()
            .next()
            .context(
                "no Android emulator (AVD) for the launch test; create one in Android Studio, \
                 or skip the test with --no-launch-test",
            )?
            .trim()
            .to_string(),
    };
    emulator(&avd)
}

/// Installs the APK. A copy signed with another key (the store's, while this one is
/// debug-signed), a newer copy, or a nearly full emulator needs the old copy removed first; that clears the
/// app's data on this emulator, which is a test device.
fn install(e: &Emulator, apk: &Path, package: &str) -> Result<()> {
    let Err(err) = run_ok(e.adb(&["install", "-r"]).arg(apk), "installing the APK") else {
        return Ok(());
    };
    let msg = err.to_string();
    let replace = [
        "INSTALL_FAILED_UPDATE_INCOMPATIBLE",
        "INSTALL_FAILED_VERSION_DOWNGRADE",
        "INSUFFICIENT_STORAGE",
    ];
    if !replace.iter().any(|r| msg.contains(r)) {
        return Err(err);
    }
    println!("replacing the {package} already on the emulator (its data is cleared)");
    let _ = e.adb(&["uninstall", package]).output();
    run_ok(e.adb(&["install"]).arg(apk), "installing the APK").map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launch_test_makes_its_signing_key_once() {
        if Command::new(crate::android_keys::keytool())
            .arg("-help")
            .output()
            .is_err()
        {
            return; // no JDK here
        }
        let d = crate::submit::tests::tempdir::Dir::new();
        let ks = test_key(&d.0).unwrap();
        let made = fs::metadata(&ks).unwrap().modified().unwrap();
        assert_eq!(test_key(&d.0).unwrap(), ks);
        assert_eq!(
            fs::metadata(&ks).unwrap().modified().unwrap(),
            made,
            "made once, then reused"
        );
        let list = Command::new(crate::android_keys::keytool())
            .args([
                "-list",
                "-storepass",
                TEST_KEY_PASS,
                "-alias",
                TEST_KEY_ALIAS,
                "-keystore",
            ])
            .arg(&ks)
            .output()
            .unwrap();
        assert!(
            list.status.success(),
            "{}",
            String::from_utf8_lossy(&list.stderr)
        );
    }

    #[test]
    fn an_ipa_without_its_build_cannot_be_launch_tested() {
        let err = run(Path::new("/x/App.ipa"), Path::new("/x"), None).unwrap_err();
        assert!(err.to_string().contains("--no-launch-test"), "{err}");
    }

    #[test]
    fn the_newest_crash_report_since_launch_is_found() {
        assert!(crash_report("no-such-app-launchbay-test", SystemTime::now()).is_none());
    }
}
