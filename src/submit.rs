//! Store uploads. The daemon runs this as `launchbay run-submit`, like builds.
//! iOS goes through `altool`; Google Play through its Edits API, ported from adjah-l/leas (MIT).
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

pub struct SubmitArgs {
    pub path: PathBuf,
    pub profile: String,
    pub project: PathBuf,
    /// (language, text): on the new Play release, or the build's TestFlight What to Test.
    pub notes: Option<(String, String)>,
    /// Launch the build on a simulator or emulator first, and upload only if it stays up.
    pub launch_test: bool,
    /// The build the artifact came from, which iOS's launch test builds again for the simulator.
    pub source: Option<crate::launch_test::Source>,
}

/// Which store an artifact goes to, from its extension.
pub fn platform_of(path: &Path) -> Result<&'static str> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("ipa") => Ok("ios"),
        Some("aab" | "apk") => Ok("android"),
        Some("app") => bail!(
            "{} is a simulator build; build without --simulator to submit",
            path.display()
        ),
        _ => bail!(
            "don't know how to submit {}; expected an .ipa, .aab or .apk",
            path.display()
        ),
    }
}

pub fn run(a: SubmitArgs) -> Result<()> {
    let profile = crate::build::load_section(&a.project, "submit", &a.profile)?;
    if a.launch_test {
        // iOS's test is a whole simulator build: fail on missing credentials before it, not after.
        if platform_of(&a.path)? == "ios" {
            asc_credentials(&profile["ios"])?;
        }
        crate::launch_test::run(&a.path, &a.project, a.source.as_ref())?;
    }
    match platform_of(&a.path)? {
        "ios" => {
            ios(&a, &profile["ios"])?;
            if let Some((lang, text)) = &a.notes {
                // The upload is done, so a failure here mustn't fail the job (a retry would re-upload).
                if let Err(e) = testflight_notes(&a, &profile["ios"], ASC_API, lang, text) {
                    println!("warning: uploaded, but couldn't set What to Test: {e:#}");
                }
            }
            let groups = testflight_group_names(&a.project, &profile["ios"]);
            if !groups.is_empty()
                && let Err(e) = testflight_groups(&a, &profile["ios"], ASC_API, &groups)
            {
                println!("warning: uploaded, but couldn't add it to every TestFlight group: {e:#}");
            }
            Ok(())
        }
        _ => android(&a, &profile["android"], PLAY_API),
    }
}

/// The highest build number the store has for this app (0 if none), read with the credentials
/// of the submit profile named like the build profile. `autoIncrement` builds use this + 1, so
/// they stay ahead of builds made by EAS or uploaded by hand.
/// `config` is where the app's config can be read (`expo config` needs its node_modules): a build's
/// own copy, which a build Mac's checkout, never installed, isn't. Keys still come from `project`.
pub fn latest_build_number(
    project: &Path,
    config: &Path,
    profile: &str,
    platform: &str,
) -> Result<u64> {
    let mut p = crate::build::load_section(project, "submit", profile)?;
    fill_app_id(&mut p, config, platform);
    match platform {
        "ios" => asc_latest(project, &p["ios"], ASC_API),
        _ => play_latest(project, &p["android"], PLAY_API),
    }
}

/// Fills the submit profile's app id (bundleIdentifier, applicationId) from the app's config in
/// `config`, when the profile doesn't set it.
fn fill_app_id(p: &mut Value, config: &Path, platform: &str) {
    let ids = [
        ("ios", "bundleIdentifier", "/expo/ios/bundleIdentifier"),
        ("android", "applicationId", "/expo/android/package"),
    ];
    for (os, field, pointer) in ids {
        if os == platform && p[os][field].is_null() {
            let id = app_json(config, pointer).or_else(|| {
                (os == "android")
                    .then(|| crate::build::gradle_application_id(config))
                    .flatten()
            });
            if let Some(id) = id {
                p[os][field] = Value::String(id);
            }
        }
    }
}

/// The env var if set, else the eas.json field.
fn setting(env: &str, field: &Value) -> Option<String> {
    std::env::var(env)
        .ok()
        .or_else(|| field.as_str().map(String::from))
}

fn ios(a: &SubmitArgs, p: &Value) -> Result<()> {
    let (key_id, issuer) = asc_credentials(p)?;
    let mut cmd = Command::new("xcrun");
    cmd.args(["altool", "--upload-package"]).arg(&a.path);
    cmd.args(["--api-key", &key_id, "--api-issuer", &issuer, "--wait"]);
    // Without it altool looks the app up by bundle id first, an extra API call that fails on its
    // own (e.g. while an agreement is pending) with only "Cannot determine the Apple ID".
    if let Some(id) = p["ascAppId"]
        .as_str()
        .map(String::from)
        .or(p["ascAppId"].as_u64().map(|n| n.to_string()))
    {
        cmd.args(["--apple-id", &id]);
    }
    // Without a path, altool looks for AuthKey_<id>.p8 in ~/.appstoreconnect/private_keys and friends.
    if let Some(key) = setting("LAUNCHBAY_ASC_KEY_PATH", &p["ascApiKeyPath"]) {
        cmd.arg("--p8-file-path").arg(a.project.join(key));
    }
    println!(
        "\n==> Uploading {} to App Store Connect (waits for Apple's processing)",
        a.path.display()
    );
    let out = upload_with_retries(&[30, 120, 300], || run_logged(&mut cmd))?;
    println!("\n==> Uploaded; the build is processed and on TestFlight");
    let warnings = altool_warnings(&out);
    if !warnings.is_empty() {
        println!("\n==> Apple's warnings about this build");
        for w in warnings {
            println!("- {w}");
        }
    }
    // Uploading works with a Developer key; attaching it to a version and App Review don't.
    if let Ok(Some(false)) =
        Asc::connect(&a.project, p, ASC_API).and_then(|asc| asc_can_manage(&asc))
    {
        println!("\nnote: {CANT_MANAGE}");
    }
    Ok(())
}

/// What a key without App Manager can't do, and where to do it instead.
pub(crate) const CANT_MANAGE: &str = "this App Store Connect API key can't change App Store versions, so \
    `launchbay promote --platform ios` (attach the build, submit to App Review) will fail; do that \
    in App Store Connect, or give the key the App Manager or Admin role (Users and Access > \
    Integrations)";

/// The warnings in altool's output (an upload can succeed with them: an SDK deadline, say),
/// one line each, without the duplicates altool prints.
fn altool_warnings(out: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut in_block = false;
    for line in out.lines() {
        let line = line.trim();
        if line == "= PROCESSING-WARNINGS:" {
            in_block = true;
            continue;
        }
        match line.strip_prefix("= ") {
            Some(w) if in_block => {
                if !found.iter().any(|f| f == w) {
                    found.push(w.to_string());
                }
            }
            _ => in_block = false,
        }
    }
    found
}

/// Whether the key may change App Store versions (attach builds, submit to App Review), tried
/// with an empty update of one, which changes nothing: a Developer key gets 403, a key with the
/// role 200 (or 409 when the version can't be edited). None when the app has no version yet.
pub(crate) fn asc_can_manage(asc: &Asc) -> Result<Option<bool>> {
    let versions = asc.get(
        &format!("/v1/apps/{}/appStoreVersions?limit=1", asc.app),
        "listing App Store versions",
    )?;
    let Some(id) = versions["data"][0]["id"].as_str() else {
        return Ok(None);
    };
    let body = json!({ "data": { "type": "appStoreVersions", "id": id } });
    match asc.patch(
        &format!("/v1/appStoreVersions/{id}"),
        body,
        "checking the key's role",
    ) {
        Ok(_) => Ok(Some(true)),
        Err(e) if e.to_string().contains("HTTP 403") => Ok(Some(false)),
        Err(e) if e.to_string().contains("HTTP 409") => Ok(Some(true)),
        Err(e) => Err(e),
    }
}

/// altool output that means Apple or the network hiccuped, not that the build is wrong.
fn altool_transient(out: &str) -> bool {
    [
        "NSURLErrorDomain",
        "network connection was lost",
        "request timed out",
        "Could not connect to the server",
        "Internet connection appears to be offline",
        "status code 500",
        "status code 502",
        "status code 503",
        "status code 504",
        "status code 429",
        "Internal Server Error",
        "Service Unavailable",
        "Bad Gateway",
        "Gateway Timeout",
    ]
    .iter()
    .any(|s| out.contains(s))
}

/// Runs the upload, and again after each delay (seconds) while it fails transiently. `run`
/// returns whether altool succeeded and what it printed.
fn upload_with_retries(
    delays: &[u64],
    mut run: impl FnMut() -> Result<(bool, String)>,
) -> Result<String> {
    for attempt in 0.. {
        let (ok, out) = run()?;
        if ok {
            return Ok(out);
        }
        // An attempt that failed while waiting on Apple may still have delivered the build.
        if attempt > 0 && out.contains("ITMS-90189") {
            println!("\n==> An earlier attempt delivered this build");
            return Ok(out);
        }
        match delays.get(attempt) {
            Some(&secs) if altool_transient(&out) => {
                println!("\n==> altool hit a network or server error, retrying in {secs}s");
                std::thread::sleep(std::time::Duration::from_secs(if cfg!(test) {
                    0
                } else {
                    secs
                }));
            }
            _ => bail!("altool upload failed"),
        }
    }
    unreachable!()
}

/// Runs `cmd` with its output going to the job log as it comes, and returns it too.
fn run_logged(cmd: &mut Command) -> Result<(bool, String)> {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not run xcrun altool")?;
    let pipe = |r: Box<dyn std::io::Read + Send>, err: bool| {
        std::thread::spawn(move || {
            let mut seen = String::new();
            for line in BufReader::new(r).lines().map_while(Result::ok) {
                if err {
                    eprintln!("{line}");
                } else {
                    println!("{line}");
                }
                seen.push_str(&line);
                seen.push('\n');
            }
            seen
        })
    };
    let out = pipe(Box::new(child.stdout.take().unwrap()), false);
    let err = pipe(Box::new(child.stderr.take().unwrap()), true);
    let status = child.wait()?;
    let text = out.join().unwrap_or_default() + &err.join().unwrap_or_default();
    Ok((status.success(), text))
}

/// CFBundleVersion and CFBundleShortVersionString of the app inside an .ipa.
fn ipa_versions(ipa: &Path) -> Result<(String, String)> {
    let plist = Command::new("sh")
        .arg("-c")
        .arg("unzip -p \"$0\" 'Payload/*.app/Info.plist' | plutil -convert json -o - -")
        .arg(ipa)
        .output()?;
    let info: Value = serde_json::from_slice(&plist.stdout)
        .with_context(|| format!("reading Info.plist from {}", ipa.display()))?;
    let get = |k: &str| {
        info[k]
            .as_str()
            .map(String::from)
            .with_context(|| format!("no {k} in the app's Info.plist"))
    };
    Ok((get("CFBundleVersion")?, get("CFBundleShortVersionString")?))
}

/// The uploaded build's App Store Connect id and its (version, build number).
fn uploaded_build(a: &SubmitArgs, asc: &Asc) -> Result<(String, String, String)> {
    let (build_number, version) = ipa_versions(&a.path)?;
    let query = format!(
        "/v1/builds?filter%5Bapp%5D={}&filter%5Bversion%5D={build_number}&filter%5BpreReleaseVersion.version%5D={version}&limit=1",
        asc.app
    );
    // altool --wait returns once Apple has the build, but the API can lag behind a little.
    let mut build = None;
    for attempt in 0..10 {
        let found = asc.get(&query, "looking up the uploaded build")?;
        if let Some(id) = found["data"][0]["id"].as_str() {
            build = Some(id.to_string());
            break;
        }
        if attempt < 9 {
            std::thread::sleep(std::time::Duration::from_secs(if cfg!(test) {
                0
            } else {
                30
            }));
        }
    }
    let build = build.with_context(|| {
        format!("build {version} ({build_number}) isn't on App Store Connect yet")
    })?;
    Ok((build, version, build_number))
}

/// Sets What to Test on the uploaded build for one language, creating the localization if needed.
fn testflight_notes(a: &SubmitArgs, p: &Value, api: &str, lang: &str, text: &str) -> Result<()> {
    let asc = Asc::connect(&a.project, p, api)?;
    let (build, version, build_number) = uploaded_build(a, &asc)?;
    println!("==> What to Test ({lang}) for build {version} ({build_number})");
    let locs = asc.get(
        &format!("/v1/builds/{build}/betaBuildLocalizations"),
        "reading the build's localizations",
    )?;
    let existing = locs["data"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["attributes"]["locale"] == lang)
        .and_then(|l| l["id"].as_str());
    match existing {
        Some(id) => asc.patch(
            &format!("/v1/betaBuildLocalizations/{id}"),
            json!({ "data": { "type": "betaBuildLocalizations", "id": id, "attributes": { "whatsNew": text } } }),
            "setting What to Test",
        )?,
        None => asc.post(
            "/v1/betaBuildLocalizations",
            json!({ "data": {
                "type": "betaBuildLocalizations",
                "attributes": { "locale": lang, "whatsNew": text },
                "relationships": { "build": { "data": { "type": "builds", "id": build } } },
            } }),
            "setting What to Test",
        )?,
    };
    Ok(())
}

/// The TestFlight groups every upload of this app goes to, by name: app.json's top-level
/// `launchbay.testflightGroups` (beside `expo`, which EAS ignores -- eas.json refuses keys it
/// doesn't know), and the submit profile's `ios.testflightGroups` for a launchbay.toml app.
pub(crate) fn testflight_group_names(project: &Path, p: &Value) -> Vec<String> {
    let app_json: Value = fs::read_to_string(project.join("app.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let mut names = Vec::new();
    for v in [
        &app_json["launchbay"]["testflightGroups"],
        &p["testflightGroups"],
    ] {
        match v {
            Value::String(name) => names.push(name.clone()),
            Value::Array(list) => {
                names.extend(list.iter().filter_map(|n| n.as_str().map(String::from)))
            }
            _ => {}
        }
    }
    names.dedup();
    names
}

/// Adds the uploaded build to each TestFlight group named in `groups`. An external group's
/// testers only get a build Apple has reviewed, so the build is also sent to Beta App Review
/// (once) when any group is external.
fn testflight_groups(a: &SubmitArgs, p: &Value, api: &str, groups: &[String]) -> Result<()> {
    let asc = Asc::connect(&a.project, p, api)?;
    let (build, version, build_number) = uploaded_build(a, &asc)?;
    let all = asc.get(
        &format!(
            "/v1/betaGroups?filter%5Bapp%5D={}&limit=200&fields%5BbetaGroups%5D=name,isInternalGroup",
            asc.app
        ),
        "listing the app's TestFlight groups",
    )?;
    let all: Vec<&Value> = all["data"].as_array().into_iter().flatten().collect();
    let mut external = false;
    let mut failed = Vec::new();
    for name in groups {
        let Some(group) = all
            .iter()
            .find(|g| g["attributes"]["name"] == name.as_str())
        else {
            let have: Vec<&str> = all
                .iter()
                .filter_map(|g| g["attributes"]["name"].as_str())
                .collect();
            failed.push(format!(
                "no TestFlight group named {name:?}; this app has {}",
                have.join(", ")
            ));
            continue;
        };
        let id = group["id"].as_str().unwrap_or_default();
        let added = write_hint(asc.post(
            &format!("/v1/betaGroups/{id}/relationships/builds"),
            json!({ "data": [{ "type": "builds", "id": build }] }),
            &format!("adding the build to {name}"),
        ));
        match added {
            Ok(_) => {
                let internal = group["attributes"]["isInternalGroup"]
                    .as_bool()
                    .unwrap_or(true);
                external |= !internal;
                println!(
                    "==> build {version} ({build_number}) added to TestFlight group {name}{}",
                    if internal { "" } else { " (external)" }
                );
            }
            Err(e) => failed.push(format!("{e:#}")),
        }
    }
    if external {
        let submission = asc.get(
            &format!("/v1/builds/{build}/betaAppReviewSubmission"),
            "checking for a Beta App Review submission",
        )?;
        if submission["data"].is_null() {
            write_hint(asc.post(
                "/v1/betaAppReviewSubmissions",
                json!({ "data": {
                    "type": "betaAppReviewSubmissions",
                    "relationships": { "build": { "data": { "type": "builds", "id": build } } },
                } }),
                "sending the build to Beta App Review",
            ))?;
            println!("==> sent to Beta App Review: external testers get it once Apple approves it");
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("\n"));
    }
    Ok(())
}

fn asc_credentials(p: &Value) -> Result<(String, String)> {
    let need = "set LAUNCHBAY_ASC_KEY_ID / LAUNCHBAY_ASC_ISSUER_ID, or ascApiKeyId / ascApiKeyIssuerId in the submit profile (eas.json or launchbay.toml)";
    Ok((
        setting("LAUNCHBAY_ASC_KEY_ID", &p["ascApiKeyId"]).context(need)?,
        setting("LAUNCHBAY_ASC_ISSUER_ID", &p["ascApiKeyIssuerId"]).context(need)?,
    ))
}

/// The App Store Connect API key (its .p8, id, issuer) the environment or the submit profile
/// names, if it's here. xcodebuild's export signs in with it, so a build Mac needn't have Xcode
/// signed in to an Apple ID (an expired session there failed every export).
pub(crate) fn asc_key(project: &Path, profile: &str) -> Option<(PathBuf, String, String)> {
    let p = crate::build::load_section(project, "submit", profile).ok()?;
    let p = &p["ios"];
    let (id, issuer) = asc_credentials(p).ok()?;
    let path = match setting("LAUNCHBAY_ASC_KEY_PATH", &p["ascApiKeyPath"]) {
        Some(k) => project.join(k),
        None => default_p8(project, &id).ok()?,
    };
    path.is_file().then_some((path, id, issuer))
}

pub(crate) const ASC_API: &str = "https://api.appstoreconnect.apple.com";

/// An App Store Connect API client for one app.
pub(crate) struct Asc {
    pub(crate) http: ureq::Agent,
    pub(crate) auth: String,
    pub(crate) api: String,
    pub(crate) app: String,
}

impl Asc {
    pub(crate) fn connect(project: &Path, p: &Value, api: &str) -> Result<Self> {
        let (key_id, issuer) = asc_credentials(p)?;
        let key_path = match setting("LAUNCHBAY_ASC_KEY_PATH", &p["ascApiKeyPath"]) {
            Some(k) => project.join(k),
            None => default_p8(project, &key_id)?,
        };
        let pem = fs::read(&key_path).with_context(|| format!("reading {}", key_path.display()))?;
        let key = jsonwebtoken::EncodingKey::from_ec_pem(&pem).with_context(|| {
            format!("{} is not an App Store Connect .p8 key", key_path.display())
        })?;
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some(key_id);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let claims =
            json!({ "iss": issuer, "iat": now, "exp": now + 1200, "aud": "appstoreconnect-v1" });
        let mut asc = Self {
            http: agent(),
            auth: format!("Bearer {}", jsonwebtoken::encode(&header, &claims, &key)?),
            api: api.to_string(),
            app: String::new(),
        };
        asc.app = match p["ascAppId"]
            .as_str()
            .map(String::from)
            .or(p["ascAppId"].as_u64().map(|n| n.to_string()))
        {
            Some(id) => id,
            None => {
                let bundle = p["bundleIdentifier"]
                    .as_str()
                    .map(String::from)
                    .or_else(|| app_json(project, "/expo/ios/bundleIdentifier"))
                    .context(
                    "no ios.bundleIdentifier in app.json; set ascAppId in the submit profile (eas.json or launchbay.toml)",
                )?;
                let apps = asc.get(
                    &format!("/v1/apps?filter%5BbundleId%5D={bundle}"),
                    "looking up the app",
                )?;
                apps["data"][0]["id"]
                    .as_str()
                    .with_context(|| format!("no App Store Connect app with bundle id {bundle}"))?
                    .to_string()
            }
        };
        Ok(asc)
    }

    pub(crate) fn get(&self, path: &str, what: &str) -> Result<Value> {
        read(
            self.http
                .get(&format!("{}{path}", self.api))
                .header("Authorization", &self.auth)
                .call(),
            what,
        )
    }

    pub(crate) fn post(&self, path: &str, body: Value, what: &str) -> Result<Value> {
        write_hint(read(
            self.http
                .post(&format!("{}{path}", self.api))
                .header("Authorization", &self.auth)
                .send_json(body),
            what,
        ))
    }

    pub(crate) fn patch(&self, path: &str, body: Value, what: &str) -> Result<Value> {
        write_hint(read(
            self.http
                .patch(&format!("{}{path}", self.api))
                .header("Authorization", &self.auth)
                .send_json(body),
            what,
        ))
    }
}

impl Asc {
    pub(crate) fn delete(&self, path: &str, what: &str) -> Result<Value> {
        write_hint(read(
            self.http
                .delete(&format!("{}{path}", self.api))
                .header("Authorization", &self.auth)
                .call(),
            what,
        ))
    }
}

/// Uploading and reading work with a Developer key; changing versions and submitting don't.
fn write_hint(r: Result<Value>) -> Result<Value> {
    r.map_err(|e| {
        if e.to_string().contains("HTTP 403") {
            anyhow::anyhow!("{e:#}\nThe App Store Connect API key needs the App Manager or Admin role for this (Users and Access > Integrations).")
        } else {
            e
        }
    })
}

fn asc_latest(project: &Path, p: &Value, api: &str) -> Result<u64> {
    let asc = Asc::connect(project, p, api)?;
    // Build numbers only have to grow, not be contiguous, so the newest 200 uploads are enough.
    let builds = asc.get(
        &format!(
            "/v1/builds?filter%5Bapp%5D={}&sort=-uploadedDate&limit=200&fields%5Bbuilds%5D=version",
            asc.app
        ),
        "listing builds",
    )?;
    Ok(builds["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["attributes"]["version"].as_str()?.parse::<u64>().ok())
        .max()
        .unwrap_or(0))
}

/// Version states in which a build can still be attached and the version submitted.
pub(crate) const EDITABLE: [&str; 5] = [
    "PREPARE_FOR_SUBMISSION",
    "DEVELOPER_REJECTED",
    "REJECTED",
    "METADATA_REJECTED",
    "INVALID_BINARY",
];

/// Sends a processed build to App Review: finds or creates the App Store version for its
/// version string, attaches the build, and submits it. Metadata (screenshots, description,
/// what's new) must already be filled in App Store Connect; Apple's error says what's missing.
fn asc_review(a: &PromoteArgs, project: &Path, p: &Value, api: &str) -> Result<()> {
    let asc = Asc::connect(project, p, api)?;
    let app = asc.app.clone();
    let mut q = format!(
        "/v1/builds?filter%5Bapp%5D={app}&filter%5BprocessingState%5D=VALID&sort=-uploadedDate&limit=1&include=preReleaseVersion"
    );
    if let Some(n) = a.version_code {
        q.push_str(&format!("&filter%5Bversion%5D={n}"));
    }
    let builds = asc.get(&q, "finding the build")?;
    let build = &builds["data"][0];
    let build_id = build["id"].as_str().with_context(|| match a.version_code {
        Some(n) => format!("no processed build {n} on App Store Connect"),
        None => "no processed build on App Store Connect".into(),
    })?;
    let pre = &build["relationships"]["preReleaseVersion"]["data"]["id"];
    let version = builds["included"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["id"] == *pre)
        .and_then(|i| i["attributes"]["version"].as_str())
        .context("App Store Connect returned the build without its version")?
        .to_string();
    let number = build["attributes"]["version"].as_str().unwrap_or("?");

    let versions = asc.get(
        &format!("/v1/apps/{app}/appStoreVersions?filter%5Bplatform%5D=IOS&limit=200"),
        "listing App Store versions",
    )?;
    let versions = versions["data"].as_array().cloned().unwrap_or_default();
    let state = |v: &Value| {
        v["attributes"]["appVersionState"]
            .as_str()
            .or(v["attributes"]["appStoreState"].as_str())
            .unwrap_or("")
            .to_string()
    };
    let id_of = |v: &Value| {
        v["id"]
            .as_str()
            .map(String::from)
            .context("version without an id")
    };
    let exact = versions
        .iter()
        .find(|v| v["attributes"]["versionString"] == version.as_str());
    // Apple keeps at most one editable version, e.g. the "1.0" made with the app.
    let editable = versions
        .iter()
        .find(|v| EDITABLE.contains(&state(v).as_str()));
    let version_id = match (exact, editable) {
        (Some(v), _) if EDITABLE.contains(&state(v).as_str()) => id_of(v)?,
        (Some(v), _) => bail!(
            "App Store version {version} is {}; bump the app version to submit a new one",
            state(v)
        ),
        (None, Some(v)) => {
            let id = id_of(v)?;
            println!(
                "==> Renaming App Store version {} to {version}",
                v["attributes"]["versionString"].as_str().unwrap_or("?")
            );
            asc.patch(
                &format!("/v1/appStoreVersions/{id}"),
                json!({ "data": { "type": "appStoreVersions", "id": id, "attributes": { "versionString": version } } }),
                "renaming the App Store version",
            )?;
            id
        }
        (None, None) => {
            println!("==> Creating App Store version {version}");
            let v = asc.post(
                "/v1/appStoreVersions",
                json!({ "data": { "type": "appStoreVersions",
                    "attributes": { "platform": "IOS", "versionString": version },
                    "relationships": { "app": { "data": { "type": "apps", "id": app } } } } }),
                "creating the App Store version",
            )?;
            v["data"]["id"]
                .as_str()
                .context("created version without an id")?
                .to_string()
        }
    };

    println!("==> Attaching build {number} to version {version}");
    asc.patch(
        &format!("/v1/appStoreVersions/{version_id}/relationships/build"),
        json!({ "data": { "type": "builds", "id": build_id } }),
        "attaching the build",
    )?;

    // Apple allows one open submission per platform; reuse it (e.g. left by a failed run).
    let open = asc.get(
        &format!("/v1/reviewSubmissions?filter%5Bapp%5D={app}&filter%5Bplatform%5D=IOS&filter%5Bstate%5D=READY_FOR_REVIEW"),
        "listing review submissions",
    )?;
    let submission = match open["data"][0]["id"].as_str() {
        Some(id) => id.to_string(),
        None => asc.post(
            "/v1/reviewSubmissions",
            json!({ "data": { "type": "reviewSubmissions", "attributes": { "platform": "IOS" },
                    "relationships": { "app": { "data": { "type": "apps", "id": app } } } } }),
            "creating the review submission",
        )?["data"]["id"]
            .as_str()
            .context("created submission without an id")?
            .to_string(),
    };
    asc.post(
        "/v1/reviewSubmissionItems",
        json!({ "data": { "type": "reviewSubmissionItems", "relationships": {
            "reviewSubmission": { "data": { "type": "reviewSubmissions", "id": submission } },
            "appStoreVersion": { "data": { "type": "appStoreVersions", "id": version_id } } } } }),
        "adding the version to the review submission",
    )?;
    println!("==> Submitting {version} ({number}) for App Review");
    asc.patch(
        &format!("/v1/reviewSubmissions/{submission}"),
        json!({ "data": { "type": "reviewSubmissions", "id": submission, "attributes": { "submitted": true } } }),
        "submitting for review",
    )?;
    println!("\n==> Waiting for review");
    Ok(())
}

/// Where altool looks for AuthKey_<id>.p8 when no path is given.
fn default_p8(project: &Path, key_id: &str) -> Result<PathBuf> {
    let name = format!("AuthKey_{key_id}.p8");
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    [
        project.join("private_keys"),
        home.join("private_keys"),
        home.join(".private_keys"),
        home.join(".appstoreconnect/private_keys"),
    ]
    .into_iter()
    .map(|d| d.join(&name))
    .find(|p| p.exists())
    .with_context(|| format!("no {name} in ~/.appstoreconnect/private_keys; set LAUNCHBAY_ASC_KEY_PATH or ascApiKeyPath"))
}

fn play_latest(project: &Path, p: &Value, api: &str) -> Result<u64> {
    let play = Play::connect(project, p, api)?;
    let id = play.create_edit()?;
    let result = (|| -> Result<u64> {
        let mut codes = Vec::new();
        for kind in ["bundles", "apks"] {
            for b in play.get(&id, kind)?[kind].as_array().into_iter().flatten() {
                codes.extend(b["versionCode"].as_u64());
            }
        }
        // Releases can reference version codes whose files aren't listed (e.g. uploaded elsewhere).
        for t in play.get(&id, "tracks")?["tracks"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for r in t["releases"].as_array().into_iter().flatten() {
                for c in r["versionCodes"].as_array().into_iter().flatten() {
                    codes.extend(c.as_str().and_then(|c| c.parse::<u64>().ok()));
                }
            }
        }
        Ok(codes.into_iter().max().unwrap_or(0))
    })();
    play.delete_edit(&id);
    result
}

pub(crate) const PLAY_API: &str = "https://androidpublisher.googleapis.com";

/// An authenticated Play Edits API client for one app.
pub(crate) struct Play {
    pub(crate) http: ureq::Agent,
    pub(crate) auth: String,
    pub(crate) package: String,
    pub(crate) edits: String,
}

impl Play {
    pub(crate) fn connect(project: &Path, p: &Value, api: &str) -> Result<Self> {
        let sa_path = setting(
            "LAUNCHBAY_PLAY_SERVICE_ACCOUNT",
            &p["serviceAccountKeyPath"],
        )
        .context(
            "set LAUNCHBAY_PLAY_SERVICE_ACCOUNT, or serviceAccountKeyPath in the submit profile (eas.json or launchbay.toml)",
        )?;
        let sa_path = project.join(sa_path);
        let sa: Value = serde_json::from_str(
            &fs::read_to_string(&sa_path)
                .with_context(|| format!("reading {}", sa_path.display()))?,
        )
        .context("service account key is not JSON")?;
        let package = match p["applicationId"].as_str() {
            Some(id) => id.to_string(),
            None => app_json(project, "/expo/android/package")
                .or_else(|| crate::build::gradle_application_id(project))
                .context(
                    "no android.package in app.json or applicationId in app/build.gradle; set applicationId in the submit profile (eas.json or launchbay.toml)",
                )?,
        };
        let http = agent();
        let auth = format!("Bearer {}", google_token(&http, &sa)?);
        let edits = format!("{api}/androidpublisher/v3/applications/{package}/edits");
        Ok(Self {
            http,
            auth,
            package,
            edits,
        })
    }

    pub(crate) fn create_edit(&self) -> Result<String> {
        let edit = retry(|| {
            read(
                self.http
                    .post(&self.edits)
                    .header("Authorization", &self.auth)
                    .send_json(json!({})),
                "creating edit",
            )
        })?;
        Ok(edit["id"]
            .as_str()
            .context("Play returned an edit without an id")?
            .to_string())
    }

    pub(crate) fn get(&self, id: &str, what: &str) -> Result<Value> {
        retry(|| {
            read(
                self.http
                    .get(&format!("{}/{id}/{what}", self.edits))
                    .header("Authorization", &self.auth)
                    .call(),
                &format!("listing {what}"),
            )
        })
    }

    pub(crate) fn put_track(&self, id: &str, track: &str, release: Value) -> Result<()> {
        let body = json!({ "track": track, "releases": [release] });
        retry(|| {
            read(
                self.http
                    .put(&format!("{}/{id}/tracks/{track}", self.edits))
                    .header("Authorization", &self.auth)
                    .send_json(&body),
                "updating track",
            )
        })?;
        Ok(())
    }

    pub(crate) fn commit(&self, id: &str, p: &Value) -> Result<()> {
        let mut url = format!("{}/{id}:commit", self.edits);
        if let Some(b) = p["changesNotSentForReview"].as_bool() {
            url.push_str(&format!("?changesNotSentForReview={b}"));
        }
        let mut tries = 0;
        retry(|| {
            tries += 1;
            read(
                self.http
                    .post(&url)
                    .header("Authorization", &self.auth)
                    .send_empty(),
                "committing edit",
            )
        })
        .map_err(|e| {
            // An edit is gone once committed, so a retry's 404 can mean the failed try got through.
            if tries > 1 && format!("{e:#}").contains("HTTP 404") {
                e.context("an earlier try may have saved this release; check Play Console before retrying")
            } else {
                e
            }
        })?;
        Ok(())
    }

    /// Drops a draft edit, so it doesn't block the next upload.
    pub(crate) fn delete_edit(&self, id: &str) {
        let _ = self
            .http
            .delete(&format!("{}/{id}", self.edits))
            .header("Authorization", &self.auth)
            .call();
    }
}

/// Play answers 5xx and 429 now and then (a 503 committing Helm's edit, once); those are retried.
fn retry<T>(f: impl FnMut() -> Result<T>) -> Result<T> {
    crate::build::retry_transient(&[5, 15, 45], f)
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

/// The package name an .aab or .apk was built with, from its own manifest.
fn artifact_package(path: &Path) -> Option<String> {
    if path.extension().is_some_and(|e| e == "aab") {
        let bundletool = crate::screenshots::sdk_tool("bundletool", "bundletool")?;
        let out = Command::new(bundletool)
            .args(["dump", "manifest", "--xpath", "/manifest/@package"])
            .arg(format!("--bundle={}", path.display()))
            .output()
            .ok()?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !id.is_empty()).then_some(id)
    } else {
        crate::launch_test::package_of(path).ok()
    }
}

fn android(a: &SubmitArgs, p: &Value, api: &str) -> Result<()> {
    let track = p["track"].as_str().unwrap_or("internal");
    let rollout = p["rollout"].as_f64();
    let status = p["releaseStatus"].as_str().unwrap_or(if rollout.is_some() {
        "inProgress"
    } else {
        "completed"
    });
    // The package is in the file being uploaded: read there, a build Mac's checkout (never
    // installed, so its app.config can't be read) doesn't have to say it.
    let mut p = p.clone();
    if p["applicationId"].is_null()
        && let Some(id) = artifact_package(&a.path)
    {
        p["applicationId"] = Value::String(id);
    }
    let play = Play::connect(&a.project, &p, api)?;
    let Play {
        http,
        auth,
        package,
        ..
    } = &play;
    let id = play.create_edit()?;

    let result = (|| -> Result<()> {
        let kind = if a.path.extension().is_some_and(|e| e == "aab") {
            "bundles"
        } else {
            "apks"
        };
        println!(
            "\n==> Uploading {} to Google Play ({package})",
            a.path.display()
        );
        let bytes = fs::read(&a.path)?;
        let upload = format!(
            "{api}/upload/androidpublisher/v3/applications/{package}/edits/{id}/{kind}?uploadType=media"
        );
        let res = http
            .post(&upload)
            .header("Authorization", auth)
            .header("Content-Type", "application/octet-stream")
            .send(&bytes[..]);
        let uploaded = read(res, "uploading")?;
        let version_code = uploaded["versionCode"]
            .as_i64()
            .context("Play returned no versionCode")?;

        println!("==> Releasing version code {version_code} to track {track:?} ({status})");
        let mut release = json!({ "versionCodes": [version_code.to_string()], "status": status });
        if let Some((lang, text)) = &a.notes {
            println!("==> Release notes ({lang})");
            release["releaseNotes"] = json!([{ "language": lang, "text": text }]);
        }
        if let Some(f) = rollout {
            release["userFraction"] = json!(f);
        }
        play.put_track(&id, track, release)?;
        play.commit(&id, &p)
    })();

    if result.is_err() {
        play.delete_edit(&id);
    }
    result?;
    println!("\n==> Released to {track}");
    Ok(())
}

#[derive(clap::Args, Clone, serde::Deserialize, serde::Serialize)]
pub struct PromoteArgs {
    /// android: move a release to a Play track; ios: send a build to App Review
    #[arg(long, value_parser = ["android", "ios"])]
    pub platform: String,
    /// android: internal, alpha, beta, production or a custom track; ios: app-store
    #[arg(long)]
    pub to: String,
    /// android: the track to promote from: its newest release, or with --version-code that
    /// release (keeping its name and notes)
    #[arg(long, default_value = "internal")]
    #[serde(default = "internal")]
    pub from: String,
    /// The version code (android) or build number (ios) instead of the newest
    #[arg(long, visible_alias = "build-number")]
    pub version_code: Option<u64>,
    /// android: staged rollout to this fraction of users (0 < f <= 1); 1 completes a staged rollout
    #[arg(long, value_parser = parse_fraction)]
    pub rollout: Option<f64>,
    /// android: release status, e.g. draft (required while the app has never been published)
    #[arg(long)]
    pub status: Option<String>,
    /// Submit profile from launchbay.toml or eas.json, for credentials and changesNotSentForReview
    #[arg(long, default_value = "production")]
    #[serde(default = "production")]
    pub profile: String,
    /// The app's directory (defaults to the current one)
    #[arg(long)]
    pub project: Option<PathBuf>,
}

fn internal() -> String {
    "internal".into()
}

fn production() -> String {
    "production".into()
}

impl PromoteArgs {
    /// What clap can't check (and the daemon's JSON endpoint skips clap entirely).
    pub fn check(&self) -> Result<()> {
        if self.platform != "android" && self.platform != "ios" {
            bail!("platform must be android or ios, not {:?}", self.platform);
        }
        if let Some(f) = self.rollout {
            parse_fraction(&f.to_string()).map_err(anyhow::Error::msg)?;
        }
        if self.platform == "ios" {
            if self.to != "app-store" {
                bail!(
                    "on ios, --to is app-store (App Review); TestFlight is where uploads already land"
                );
            }
            if self.rollout.is_some() || self.status.is_some() {
                bail!("--rollout and --status are for android");
            }
        }
        Ok(())
    }

    /// Back to argv, for the job the daemon runs.
    pub fn to_args(&self) -> Vec<String> {
        let mut v = vec![
            "--platform".into(),
            self.platform.clone(),
            "--to".into(),
            self.to.clone(),
        ];
        v.extend(["--from".into(), self.from.clone()]);
        if let Some(n) = self.version_code {
            v.extend(["--version-code".into(), n.to_string()]);
        }
        if let Some(f) = self.rollout {
            v.extend(["--rollout".into(), f.to_string()]);
        }
        if let Some(s) = &self.status {
            v.extend(["--status".into(), s.clone()]);
        }
        v.extend(["--profile".into(), self.profile.clone()]);
        if let Some(p) = &self.project {
            v.extend(["--project".into(), p.to_string_lossy().into_owned()]);
        }
        v
    }
}

fn parse_fraction(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(f) if f > 0.0 && f <= 1.0 => Ok(f),
        _ => Err("rollout must be a fraction above 0 and at most 1, e.g. 0.1".into()),
    }
}

pub fn promote(a: &PromoteArgs) -> Result<()> {
    let project = a.project.clone().unwrap_or(std::env::current_dir()?);
    let profile = crate::build::load_section(&project, "submit", &a.profile)?;
    a.check()?;
    if a.platform == "ios" {
        return asc_review(a, &project, &profile["ios"], ASC_API);
    }
    play_promote(a, &project, &profile["android"], PLAY_API)
}

/// Puts an already-uploaded release on a track, in one edit: a promotion (internal to
/// production) or a rollout change (same track, new --rollout).
fn play_promote(a: &PromoteArgs, project: &Path, p: &Value, api: &str) -> Result<()> {
    let play = Play::connect(project, p, api)?;
    let id = play.create_edit()?;
    let result = (|| -> Result<()> {
        let t = play.get(&id, &format!("tracks/{}", a.from))?;
        let mut release = pick_release(&t, &a.from, a.version_code)?;
        let staged = a.rollout.is_some_and(|f| f < 1.0);
        let status = a
            .status
            .clone()
            .unwrap_or(if staged { "inProgress" } else { "completed" }.into());
        release["status"] = json!(status);
        if staged {
            release["userFraction"] = json!(a.rollout);
        }
        println!(
            "==> Releasing version code(s) {} to track {:?} ({status}{})",
            release["versionCodes"],
            a.to,
            a.rollout
                .filter(|_| staged)
                .map(|f| format!(", {}% of users", f * 100.0))
                .unwrap_or_default()
        );
        play.put_track(&id, &a.to, release)?;
        play.commit(&id, p)
    })();
    if result.is_err() {
        play.delete_edit(&id);
    }
    result?;
    println!("\n==> Released to {}", a.to);
    Ok(())
}

/// The release to promote from a track: the newest, or the one holding `code`, keeping the name
/// and release notes testers saw. A `code` that isn't on the track still promotes, bare.
fn pick_release(track: &Value, from: &str, code: Option<u64>) -> Result<Value> {
    let releases: Vec<&Value> = track["releases"].as_array().into_iter().flatten().collect();
    let found = match code {
        Some(n) => releases.into_iter().find(|r| {
            r["versionCodes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c.as_str() == Some(&n.to_string()))
        }),
        None => Some(
            releases
                .into_iter()
                .max_by_key(|r| max_code(r))
                .with_context(|| format!("track {from:?} has no release to promote"))?,
        ),
    };
    let Some(r) = found else {
        let n = code.unwrap_or_default();
        println!(
            "note: version code {n} isn't on track {from:?}; promoting it without a name or notes"
        );
        return Ok(json!({ "versionCodes": [n.to_string()] }));
    };
    let mut out = json!({ "versionCodes": r["versionCodes"] });
    for k in ["name", "releaseNotes"] {
        if !r[k].is_null() {
            out[k] = r[k].clone();
        }
    }
    Ok(out)
}

pub(crate) fn max_code(release: &Value) -> u64 {
    release["versionCodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str()?.parse().ok())
        .max()
        .unwrap_or(0)
}

/// Exchanges a service-account key for an OAuth access token (JWT bearer grant).
fn google_token(http: &ureq::Agent, sa: &Value) -> Result<String> {
    let email = sa["client_email"]
        .as_str()
        .context("service account key has no client_email")?;
    let pem = sa["private_key"]
        .as_str()
        .context("service account key has no private_key")?;
    let token_uri = sa["token_uri"]
        .as_str()
        .unwrap_or("https://oauth2.googleapis.com/token");
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let claims = json!({
        "iss": email,
        "scope": "https://www.googleapis.com/auth/androidpublisher",
        "aud": token_uri,
        "iat": now,
        "exp": now + 3600,
    });
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(pem.as_bytes())
        .context("service account private_key is not an RSA PEM")?;
    let jwt = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
        &claims,
        &key,
    )?;
    let res = http.post(token_uri).send_form([
        ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
        ("assertion", jwt.as_str()),
    ]);
    let body = read(res, "getting a Google access token")?;
    Ok(body["access_token"]
        .as_str()
        .context("token response has no access_token")?
        .to_string())
}

pub(crate) fn read(
    res: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    what: &str,
) -> Result<Value> {
    let mut res = res.with_context(|| format!("{what}: request failed"))?;
    let status = res.status();
    let text = res.body_mut().read_to_string()?;
    if !status.is_success() {
        bail!("{what}: HTTP {status}: {text}");
    }
    Ok(if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text)?
    })
}

// shortcut: reads a static app.json only; app.config.js users set applicationId / ascAppId.
/// A string from the app's Expo config, by JSON pointer under `/expo`.
pub(crate) fn app_json(project: &Path, pointer: &str) -> Option<String> {
    expo_config(project)?
        .pointer(pointer)?
        .as_str()
        .map(String::from)
}

const DYNAMIC_CONFIGS: [&str; 4] = [
    "app.config.ts",
    "app.config.js",
    "app.config.mjs",
    "app.config.cjs",
];

/// The app's Expo config as `{"expo": ...}`: app.json as written, or, when an app.config.* file
/// computes it, what `expo config` resolves (cached until that file or app.json changes, since
/// it takes a second or two).
fn expo_config(project: &Path) -> Option<Value> {
    use std::{collections::BTreeMap, sync::Mutex, time::SystemTime};
    /// Per project: the config files' mtimes when resolved, and the result.
    type Resolved = (Vec<SystemTime>, Value);
    static CACHE: Mutex<BTreeMap<PathBuf, Resolved>> = Mutex::new(BTreeMap::new());
    let dynamic: Vec<PathBuf> = DYNAMIC_CONFIGS
        .iter()
        .map(|f| project.join(f))
        .filter(|p| p.is_file())
        .collect();
    if dynamic.is_empty() {
        let text = fs::read_to_string(project.join("app.json")).ok()?;
        return serde_json::from_str(&text).ok();
    }
    let stamps: Vec<SystemTime> = dynamic
        .iter()
        .chain(std::iter::once(&project.join("app.json")))
        .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
        .collect();
    if let Some((s, v)) = CACHE.lock().unwrap().get(project)
        && *s == stamps
    {
        return Some(v.clone());
    }
    let expo = project.join("node_modules/.bin/expo");
    let out = match Command::new(&expo)
        .args(["config", "--json", "--type", "public"])
        .current_dir(project)
        .env("CI", "1")
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            eprintln!(
                "warning: couldn't run {} to read the app's config: {e}",
                expo.display()
            );
            return None;
        }
    };
    if !out.status.success() {
        // Said, because what comes next is "no android.package" or the like: a missing setting,
        // when the real problem is that the config couldn't be evaluated on this Mac at all.
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(15).collect();
        eprintln!(
            "warning: `expo config` failed in {} ({}), so the app's app.config file couldn't be read:\n{}",
            project.display(),
            out.status,
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
        return None;
    }
    let v = json!({ "expo": serde_json::from_slice::<Value>(&out.stdout).ok()? });
    CACHE
        .lock()
        .unwrap()
        .insert(project.to_path_buf(), (stamps, v.clone()));
    Some(v)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::{Router, body::Bytes, extract::Request, http::StatusCode};
    use std::sync::{Arc, Mutex};

    fn fake_altool(
        runs: Vec<(bool, &'static str)>,
    ) -> (Arc<Mutex<usize>>, impl FnMut() -> Result<(bool, String)>) {
        let calls = Arc::new(Mutex::new(0));
        let c = calls.clone();
        let run = move || {
            let mut n = c.lock().unwrap();
            let (ok, out) = runs[*n];
            *n += 1;
            Ok((ok, out.to_string()))
        };
        (calls, run)
    }

    #[test]
    fn altool_retries_network_errors_then_succeeds() {
        let lost = "Error Domain=NSURLErrorDomain Code=-1005 \"The network connection was lost.\"";
        let (calls, run) = fake_altool(vec![(false, lost), (false, "status code 503"), (true, "")]);
        upload_with_retries(&[1, 1, 1], run).unwrap();
        assert_eq!(*calls.lock().unwrap(), 3);
    }

    #[test]
    fn altool_does_not_retry_a_rejected_build() {
        let (calls, run) = fake_altool(vec![
            (false, "ERROR ITMS-90062: invalid bundle"),
            (true, ""),
        ]);
        assert!(upload_with_retries(&[1, 1, 1], run).is_err());
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[test]
    fn altool_gives_up_after_the_last_retry() {
        let t = "request timed out";
        let (calls, run) = fake_altool(vec![(false, t), (false, t), (false, t)]);
        assert!(upload_with_retries(&[1, 1], run).is_err());
        assert_eq!(*calls.lock().unwrap(), 3);
    }

    #[test]
    fn altool_redundant_upload_after_a_retry_means_it_landed() {
        let dup = "ERROR ITMS-90189: Redundant Binary Upload.";
        let (_, run) = fake_altool(vec![(false, "Gateway Timeout"), (false, dup)]);
        upload_with_retries(&[1], run).unwrap();
        // On the first attempt the same error is a real mistake (a reused build number).
        let (_, run) = fake_altool(vec![(false, dup)]);
        assert!(upload_with_retries(&[1], run).is_err());
    }

    #[test]
    fn run_logged_returns_both_streams_and_the_exit() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo out; echo err >&2; exit 3"]);
        let (ok, text) = run_logged(&mut cmd).unwrap();
        assert!(!ok);
        assert!(text.contains("out\n") && text.contains("err\n"));
    }

    #[test]
    fn platform_from_extension() {
        assert_eq!(platform_of(Path::new("a.ipa")).unwrap(), "ios");
        assert_eq!(platform_of(Path::new("a.aab")).unwrap(), "android");
        assert!(
            platform_of(Path::new("a.app"))
                .unwrap_err()
                .to_string()
                .contains("simulator")
        );
        assert!(platform_of(Path::new("a.zip")).is_err());
    }

    /// A fake Google token endpoint + Play Edits API that records each call. `fail_track` makes
    /// the track update return 400 so the edit cleanup path runs.
    /// `flaky_commit`: the first commit answers 503, as Play once did.
    fn fake_play(
        fail_track: bool,
        flaky_commit: bool,
    ) -> (String, Arc<Mutex<Vec<String>>>, tokio::runtime::Runtime) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = calls.clone();
        let app = Router::new().fallback(move |req: Request| {
            let log = log.clone();
            async move {
                let (parts, body) = req.into_parts();
                let body: Bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let path = parts.uri.path_and_query().unwrap().to_string();
                let authed = parts
                    .headers
                    .get("authorization")
                    .is_some_and(|v| v == "Bearer tok");
                let first_commit = {
                    let mut log = log.lock().unwrap();
                    log.push(format!("{} {path}", parts.method));
                    path.contains(":commit") && log.iter().filter(|c| c.contains(":commit")).count() == 1
                };
                let reply = |s: StatusCode, v: Value| (s, v.to_string());
                if flaky_commit && first_commit {
                    return reply(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "unavailable" }));
                }
                if path == "/token" {
                    let form = String::from_utf8_lossy(&body);
                    assert!(
                        form.contains("jwt-bearer") && form.contains("assertion="),
                        "bad token form {form}"
                    );
                    return reply(StatusCode::OK, json!({ "access_token": "tok" }));
                }
                if path.starts_with("/v1/") {
                    let jwt = parts.headers["authorization"].to_str().unwrap();
                    let jwt = jwt.strip_prefix("Bearer ").unwrap();
                    let header = jsonwebtoken::decode_header(jwt).unwrap();
                    assert_eq!(header.alg, jsonwebtoken::Algorithm::ES256);
                    assert_eq!(header.kid.as_deref(), Some("KEY123"));
                } else if !authed {
                    return reply(StatusCode::UNAUTHORIZED, json!({}));
                }
                match (parts.method.as_str(), path.as_str()) {
                    ("POST", p) if p.ends_with("/edits") => {
                        reply(StatusCode::OK, json!({ "id": "e1" }))
                    }
                    ("POST", p) if p.contains("/bundles?uploadType=media") => {
                        assert_eq!(&body[..], b"fake-aab");
                        reply(StatusCode::OK, json!({ "versionCode": 42 }))
                    }
                    ("PUT", p) if p.ends_with("/tracks/beta") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["releases"][0]["versionCodes"][0], "42");
                        assert_eq!(v["releases"][0]["status"], "inProgress");
                        assert_eq!(v["releases"][0]["userFraction"], 0.1);
                        assert_eq!(
                            v["releases"][0]["releaseNotes"],
                            json!([{ "language": "en-US", "text": "Fixes" }])
                        );
                        if fail_track {
                            return reply(StatusCode::BAD_REQUEST, json!({ "error": "nope" }));
                        }
                        reply(StatusCode::OK, v)
                    }
                    ("GET", p) if p.ends_with("/edits/e1/bundles") => reply(
                        StatusCode::OK,
                        json!({ "bundles": [{ "versionCode": 3 }, { "versionCode": 5 }] }),
                    ),
                    ("GET", p) if p.ends_with("/edits/e1/apks") => {
                        reply(StatusCode::OK, json!({ "kind": "apks" }))
                    }
                    ("GET", p) if p.ends_with("/edits/e1/tracks/internal") => reply(
                        StatusCode::OK,
                        json!({ "track": "internal", "releases": [
                            { "versionCodes": ["6"], "status": "completed" },
                            { "versionCodes": ["7"], "status": "completed", "name": "1.0.0 (7)",
                              "releaseNotes": [{ "language": "en-US", "text": "Fixes" }] },
                        ] }),
                    ),
                    ("GET", p) if p.ends_with("/edits/e1/tracks/alpha") => {
                        reply(StatusCode::OK, json!({ "track": "alpha" }))
                    }
                    ("PUT", p) if p.ends_with("/tracks/production") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        let r = &v["releases"][0];
                        assert_eq!(r["versionCodes"], json!(["7"]));
                        assert_eq!(r["name"], "1.0.0 (7)");
                        assert_eq!(r["releaseNotes"][0]["text"], "Fixes");
                        assert_eq!(r["status"], "inProgress");
                        assert_eq!(r["userFraction"], 0.2);
                        reply(StatusCode::OK, v)
                    }
                    ("GET", p) if p.ends_with("/edits/e1/tracks") => reply(
                        StatusCode::OK,
                        json!({ "tracks": [{ "track": "internal", "releases": [{ "versionCodes": ["7"] }] }] }),
                    ),
                    ("GET", p) if p.contains("processingState%5D=VALID") => {
                        assert!(p.contains("filter%5Bapp%5D=123"));
                        reply(
                            StatusCode::OK,
                            json!({ "data": [{ "id": "b1", "attributes": { "version": "12" },
                                "relationships": { "preReleaseVersion": { "data": { "id": "p1" } } } }],
                                "included": [{ "type": "preReleaseVersions", "id": "p1", "attributes": { "version": "1.2.0" } }] }),
                        )
                    }
                    ("GET", "/v1/apps/123/appStoreVersions?filter%5Bplatform%5D=IOS&limit=200") => reply(
                        StatusCode::OK,
                        json!({ "data": [
                            { "id": "v0", "attributes": { "versionString": "1.1.0", "appVersionState": "READY_FOR_DISTRIBUTION" } },
                            { "id": "v1", "attributes": { "versionString": "1.0", "appVersionState": "PREPARE_FOR_SUBMISSION" } },
                        ] }),
                    ),
                    ("PATCH", "/v1/appStoreVersions/v1") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["attributes"]["versionString"], "1.2.0");
                        reply(StatusCode::OK, v)
                    }
                    ("PATCH", "/v1/appStoreVersions/v1/relationships/build") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["id"], "b1");
                        (StatusCode::NO_CONTENT, String::new())
                    }
                    ("GET", p) if p.starts_with("/v1/reviewSubmissions?") => {
                        reply(StatusCode::OK, json!({ "data": [] }))
                    }
                    ("POST", "/v1/reviewSubmissions") => {
                        reply(StatusCode::CREATED, json!({ "data": { "id": "s1" } }))
                    }
                    ("POST", "/v1/reviewSubmissionItems") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["relationships"]["appStoreVersion"]["data"]["id"], "v1");
                        assert_eq!(v["data"]["relationships"]["reviewSubmission"]["data"]["id"], "s1");
                        reply(StatusCode::CREATED, json!({ "data": { "id": "i1" } }))
                    }
                    ("PATCH", "/v1/reviewSubmissions/s1") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["attributes"]["submitted"], true);
                        reply(StatusCode::OK, v)
                    }
                    ("GET", p) if p.starts_with("/v1/apps?filter%5BbundleId%5D=com.example.app") => {
                        reply(StatusCode::OK, json!({ "data": [{ "id": "123" }] }))
                    }
                    ("GET", p) if p.starts_with("/v1/builds?filter%5Bapp%5D=123&filter%5Bversion%5D=12&filter%5BpreReleaseVersion.version%5D=1.2.0") => {
                        reply(StatusCode::OK, json!({ "data": [{ "id": "b12" }] }))
                    }
                    ("GET", p) if p.starts_with("/v1/betaGroups?filter%5Bapp%5D=123&") => reply(
                        StatusCode::OK,
                        json!({ "data": [
                            { "id": "g-in", "attributes": { "name": "Friends", "isInternalGroup": true } },
                            { "id": "g-ext", "attributes": { "name": "Public", "isInternalGroup": false } },
                        ] }),
                    ),
                    ("POST", p) if p.starts_with("/v1/betaGroups/g-") && p.ends_with("/relationships/builds") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"], json!([{ "type": "builds", "id": "b12" }]));
                        reply(StatusCode::NO_CONTENT, Value::Null)
                    }
                    ("GET", "/v1/builds/b12/betaAppReviewSubmission") => {
                        reply(StatusCode::OK, json!({ "data": null }))
                    }
                    ("POST", "/v1/betaAppReviewSubmissions") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["relationships"]["build"]["data"]["id"], "b12");
                        reply(StatusCode::CREATED, v)
                    }
                    ("GET", "/v1/builds/b12/betaBuildLocalizations") => reply(
                        StatusCode::OK,
                        json!({ "data": [{ "id": "bl-de", "attributes": { "locale": "de-DE" } }] }),
                    ),
                    ("POST", "/v1/betaBuildLocalizations") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["attributes"], json!({ "locale": "en-US", "whatsNew": "Try pairing" }));
                        assert_eq!(v["data"]["relationships"]["build"]["data"]["id"], "b12");
                        reply(StatusCode::CREATED, v)
                    }
                    ("GET", p) if p.starts_with("/v1/builds?filter%5Bapp%5D=123&") => reply(
                        StatusCode::OK,
                        json!({ "data": [
                            { "attributes": { "version": "9" } },
                            { "attributes": { "version": "12" } },
                            { "attributes": { "version": "1.0.3" } },
                        ] }),
                    ),
                    _ => reply(StatusCode::OK, json!({})),
                }
            }
        });
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, calls, rt)
    }

    /// A fresh RSA key per test run, so no private key (however throwaway) lives in the repo.
    pub(crate) fn test_key() -> &'static str {
        static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        KEY.get_or_init(|| {
            let out = Command::new("openssl")
                .args([
                    "genpkey",
                    "-algorithm",
                    "RSA",
                    "-pkeyopt",
                    "rsa_keygen_bits:2048",
                ])
                .output()
                .expect("openssl is needed to generate the test key");
            assert!(out.status.success(), "openssl genpkey failed");
            String::from_utf8(out.stdout).unwrap()
        })
    }

    pub(crate) fn fixture(base: &str) -> (tempdir::Dir, SubmitArgs, Value) {
        let dir = tempdir::Dir::new();
        let sa = json!({
            "client_email": "ci@example.iam.gserviceaccount.com",
            "private_key": test_key(),
            "token_uri": format!("{base}/token"),
        });
        fs::write(dir.0.join("sa.json"), sa.to_string()).unwrap();
        fs::write(dir.0.join("app-release.aab"), "fake-aab").unwrap();
        fs::write(
            dir.0.join("app.json"),
            r#"{"expo":{"android":{"package":"com.example.app"}}}"#,
        )
        .unwrap();
        let args = SubmitArgs {
            path: dir.0.join("app-release.aab"),
            profile: "production".into(),
            project: dir.0.clone(),
            notes: Some(("en-US".into(), "Fixes".into())),
            launch_test: false,
            source: None,
        };
        let profile = json!({ "serviceAccountKeyPath": "sa.json", "track": "beta", "rollout": 0.1, "changesNotSentForReview": true });
        (dir, args, profile)
    }

    #[test]
    fn play_upload_flow() {
        let (base, calls, _rt) = fake_play(false, false);
        let (_dir, args, profile) = fixture(&base);
        android(&args, &profile, &base).unwrap();
        let edits = "/androidpublisher/v3/applications/com.example.app/edits";
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "POST /token".to_string(),
                format!("POST {edits}"),
                "POST /upload/androidpublisher/v3/applications/com.example.app/edits/e1/bundles?uploadType=media".into(),
                format!("PUT {edits}/e1/tracks/beta"),
                format!("POST {edits}/e1:commit?changesNotSentForReview=true"),
            ]
        );
    }

    #[test]
    fn play_retries_a_commit_that_play_was_too_busy_for() {
        let (base, calls, _rt) = fake_play(false, true);
        let (_dir, args, profile) = fixture(&base);
        android(&args, &profile, &base).unwrap();
        let commits = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains(":commit"))
            .count();
        assert_eq!(commits, 2);
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with("DELETE"))
        );
    }

    #[test]
    fn play_failure_deletes_edit() {
        let (base, calls, _rt) = fake_play(true, false);
        let (_dir, args, profile) = fixture(&base);
        let err = android(&args, &profile, &base).unwrap_err().to_string();
        assert!(
            err.contains("updating track") && err.contains("400"),
            "{err}"
        );
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.last().unwrap(),
            "DELETE /androidpublisher/v3/applications/com.example.app/edits/e1"
        );
        assert!(!calls.iter().any(|c| c.contains(":commit")));
    }

    fn promote_args(to: &str, rollout: Option<f64>) -> PromoteArgs {
        PromoteArgs {
            platform: "android".into(),
            to: to.into(),
            from: "internal".into(),
            version_code: None,
            rollout,
            status: None,
            profile: "production".into(),
            project: None,
        }
    }

    #[test]
    fn play_promote_copies_newest_release() {
        let (base, calls, _rt) = fake_play(false, false);
        let (_dir, args, profile) = fixture(&base);
        play_promote(
            &promote_args("production", Some(0.2)),
            &args.project,
            &profile,
            &base,
        )
        .unwrap();
        let edits = "/androidpublisher/v3/applications/com.example.app/edits";
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "POST /token".to_string(),
                format!("POST {edits}"),
                format!("GET {edits}/e1/tracks/internal"),
                format!("PUT {edits}/e1/tracks/production"),
                format!("POST {edits}/e1:commit?changesNotSentForReview=true"),
            ]
        );
    }

    #[test]
    fn play_promote_empty_track_deletes_edit() {
        let (base, calls, _rt) = fake_play(false, false);
        let (_dir, args, profile) = fixture(&base);
        let mut a = promote_args("production", None);
        a.from = "alpha".into();
        let err = play_promote(&a, &args.project, &profile, &base)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no release"), "{err}");
        assert!(calls.lock().unwrap().last().unwrap().starts_with("DELETE "));
    }

    #[test]
    fn a_version_code_is_taken_from_its_track_with_its_notes() {
        let track = json!({ "releases": [
            { "versionCodes": ["19"], "name": "1.2.1", "releaseNotes": [{ "language": "en-US", "text": "old" }] },
            { "versionCodes": ["20"], "name": "1.2.2", "releaseNotes": [{ "language": "en-US", "text": "new" }] },
        ]});
        assert_eq!(
            pick_release(&track, "internal", None).unwrap()["name"],
            "1.2.2"
        );
        let r = pick_release(&track, "internal", Some(19)).unwrap();
        assert_eq!(
            (r["name"].as_str(), r["versionCodes"][0].as_str()),
            (Some("1.2.1"), Some("19"))
        );
        assert_eq!(r["releaseNotes"][0]["text"], "old");
        let bare = pick_release(&track, "internal", Some(7)).unwrap();
        assert_eq!(bare, json!({ "versionCodes": ["7"] }));
        assert!(pick_release(&json!({}), "alpha", None).is_err());
    }

    #[test]
    fn apple_warnings_are_pulled_out_of_altool_output_once_each() {
        let out = "UPLOAD SUCCEEDED with no errors, 1 warning\n\
                   = PROCESSING-WARNINGS:\n\
                   = SDK version issue. Starting April 2027 ... (90725)\n\
                      server_warning : \n\
                   = PROCESSING-WARNINGS:\n\
                   = SDK version issue. Starting April 2027 ... (90725)\n\
                   No errors, 1 warnings, uploading archive\n";
        assert_eq!(
            altool_warnings(out),
            ["SDK version issue. Starting April 2027 ... (90725)"]
        );
        assert!(altool_warnings("UPLOAD SUCCEEDED with no errors").is_empty());
    }

    #[test]
    fn promote_args_round_trip() {
        use clap::Parser;
        #[derive(Parser)]
        struct P {
            #[command(flatten)]
            a: PromoteArgs,
        }
        let mut a = promote_args("beta", Some(0.5));
        a.project = Some("/x".into());
        let argv = std::iter::once("p".to_string()).chain(a.to_args());
        let b = P::parse_from(argv).a;
        assert_eq!(b.to_args(), a.to_args());
        // --from and --version-code together: that release, from that track.
        a.from = "beta".into();
        a.version_code = Some(20);
        let b = P::parse_from(std::iter::once("p".to_string()).chain(a.to_args())).a;
        assert_eq!((b.from.as_str(), b.version_code), ("beta", Some(20)));
        assert!(
            P::try_parse_from([
                "p",
                "--platform",
                "android",
                "--to",
                "x",
                "--rollout",
                "1.5"
            ])
            .is_err()
        );
    }

    #[test]
    fn an_artifact_that_cant_be_read_says_no_package_rather_than_a_wrong_one() {
        assert_eq!(
            artifact_package(Path::new("/no/such/app-release.aab")),
            None
        );
        assert_eq!(artifact_package(Path::new("/no/such/app.apk")), None);
    }

    #[test]
    fn the_export_signs_in_with_the_profiles_api_key_when_its_there() {
        let d = tempdir::Dir::new();
        fs::write(
            d.0.join("eas.json"),
            r#"{"submit": {"production": {"ios": {"ascApiKeyId": "KEY1", "ascApiKeyIssuerId": "iss", "ascApiKeyPath": "keys/AuthKey_KEY1.p8"}}}}"#,
        )
        .unwrap();
        assert_eq!(asc_key(&d.0, "production"), None, "no key file yet");
        fs::create_dir_all(d.0.join("keys")).unwrap();
        fs::write(d.0.join("keys/AuthKey_KEY1.p8"), "").unwrap();
        // The environment wins over the profile, as for uploads; this test runs without it set.
        if std::env::var_os("LAUNCHBAY_ASC_KEY_ID").is_none()
            && std::env::var_os("LAUNCHBAY_ASC_KEY_PATH").is_none()
        {
            assert_eq!(
                asc_key(&d.0, "production"),
                Some((
                    d.0.join("keys/AuthKey_KEY1.p8"),
                    "KEY1".into(),
                    "iss".into()
                ))
            );
        }
        assert_eq!(asc_key(&d.0, "no-such-profile"), None);
    }

    #[test]
    fn the_app_id_comes_from_the_builds_copy_unless_the_profile_sets_it() {
        let d = tempdir::Dir::new();
        fs::write(
            d.0.join("app.json"),
            r#"{"expo": {"ios": {"bundleIdentifier": "com.x.ios"}, "android": {"package": "com.x.android"}}}"#,
        )
        .unwrap();
        let mut p = json!({});
        fill_app_id(&mut p, &d.0, "android");
        assert_eq!(p, json!({"android": {"applicationId": "com.x.android"}}));
        let mut p = json!({"ios": {"bundleIdentifier": "set.in.profile"}});
        fill_app_id(&mut p, &d.0, "ios");
        assert_eq!(p["ios"]["bundleIdentifier"], "set.in.profile");
    }

    #[test]
    fn play_latest_takes_max_of_files_and_releases() {
        let (base, calls, _rt) = fake_play(false, false);
        let (_dir, args, profile) = fixture(&base);
        assert_eq!(play_latest(&args.project, &profile, &base).unwrap(), 7);
        assert_eq!(
            calls.lock().unwrap().last().unwrap(),
            "DELETE /androidpublisher/v3/applications/com.example.app/edits/e1"
        );
    }

    pub(crate) fn asc_fixture() -> (tempdir::Dir, Value) {
        let dir = tempdir::Dir::new();
        let out = Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "EC",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        fs::write(dir.0.join("key.p8"), out.stdout).unwrap();
        fs::write(
            dir.0.join("app.json"),
            r#"{"expo":{"ios":{"bundleIdentifier":"com.example.app"}}}"#,
        )
        .unwrap();
        let p = json!({ "ascApiKeyId": "KEY123", "ascApiKeyIssuerId": "iss", "ascApiKeyPath": "key.p8" });
        (dir, p)
    }

    #[test]
    fn asc_latest_finds_app_by_bundle_id_and_takes_max() {
        let (base, _calls, _rt) = fake_play(false, false);
        let (dir, p) = asc_fixture();
        assert_eq!(asc_latest(&dir.0, &p, &base).unwrap(), 12);
    }

    // Reads the .ipa with plutil, which only macOS has (as it has altool, which uploads it).
    #[cfg(target_os = "macos")]
    #[test]
    fn testflight_notes_find_the_uploaded_build_and_add_the_locale() {
        let (base, calls, _rt) = fake_play(false, false);
        let (dir, p) = asc_fixture();
        let app = dir.0.join("Payload/App.app");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleVersion</key><string>12</string>
            <key>CFBundleShortVersionString</key><string>1.2.0</string></dict></plist>"#,
        )
        .unwrap();
        let zipped = Command::new("zip")
            .args(["-qr", "App.ipa", "Payload"])
            .current_dir(&dir.0)
            .status()
            .unwrap();
        assert!(zipped.success());
        let a = SubmitArgs {
            path: dir.0.join("App.ipa"),
            profile: "production".into(),
            project: dir.0.clone(),
            notes: None,
            launch_test: false,
            source: None,
        };
        testflight_notes(&a, &p, &base, "en-US", "Try pairing").unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.last().unwrap(), "POST /v1/betaBuildLocalizations");
    }

    /// An .ipa whose Info.plist says version 1.2.0, build 12, and SubmitArgs for it.
    #[cfg(target_os = "macos")]
    fn ipa_args(dir: &Path) -> SubmitArgs {
        let app = dir.join("Payload/App.app");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleVersion</key><string>12</string>
            <key>CFBundleShortVersionString</key><string>1.2.0</string></dict></plist>"#,
        )
        .unwrap();
        assert!(
            Command::new("zip")
                .args(["-qr", "App.ipa", "Payload"])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
        SubmitArgs {
            path: dir.join("App.ipa"),
            profile: "production".into(),
            project: dir.to_path_buf(),
            notes: None,
            launch_test: false,
            source: None,
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn testflight_groups_add_the_build_and_send_it_to_beta_review_for_an_external_group() {
        let (base, calls, _rt) = fake_play(false, false);
        let (dir, p) = asc_fixture();
        let a = ipa_args(&dir.0);
        let groups = vec![
            "Friends".to_string(),
            "Public".to_string(),
            "Nope".to_string(),
        ];
        let err = testflight_groups(&a, &p, &base, &groups)
            .unwrap_err()
            .to_string();
        // A group that doesn't exist is named, with the ones that do, and doesn't stop the rest.
        assert!(err.contains("no TestFlight group named \"Nope\""), "{err}");
        assert!(err.contains("Friends, Public"), "{err}");
        let calls = calls.lock().unwrap();
        let posts: Vec<&str> = calls
            .iter()
            .filter(|c| c.starts_with("POST"))
            .map(|c| c.as_str())
            .collect();
        assert_eq!(
            posts,
            [
                "POST /v1/betaGroups/g-in/relationships/builds",
                "POST /v1/betaGroups/g-ext/relationships/builds",
                "POST /v1/betaAppReviewSubmissions",
            ]
        );
    }

    #[test]
    fn a_config_that_wont_evaluate_is_no_config_and_says_why() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::submit::tests::tempdir::Dir::new();
        fs::write(dir.0.join("app.config.ts"), "export default {}").unwrap();
        let bin = dir.0.join("node_modules/.bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(
            bin.join("expo"),
            "#!/bin/sh\necho 'Error: Node.js 26 is not supported' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(bin.join("expo"), fs::Permissions::from_mode(0o755)).unwrap();
        // None, so callers fall back as before; the reason goes to stderr (the job's log).
        assert!(expo_config(&dir.0).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn testflight_groups_internal_only_needs_no_beta_review() {
        let (base, calls, _rt) = fake_play(false, false);
        let (dir, p) = asc_fixture();
        let a = ipa_args(&dir.0);
        testflight_groups(&a, &p, &base, &["Friends".to_string()]).unwrap();
        let calls = calls.lock().unwrap();
        assert!(
            !calls.iter().any(|c| c.contains("betaAppReview")),
            "{calls:?}"
        );
    }

    #[test]
    fn testflight_groups_come_from_app_json_and_a_launchbay_toml_profile() {
        let dir = crate::submit::tests::tempdir::Dir::new();
        fs::write(
            dir.0.join("app.json"),
            r#"{"expo": {"name": "x"}, "launchbay": {"testflightGroups": ["Friends", "Family"]}}"#,
        )
        .unwrap();
        assert_eq!(
            testflight_group_names(&dir.0, &json!({})),
            ["Friends", "Family"]
        );
        assert_eq!(
            testflight_group_names(&dir.0, &json!({ "testflightGroups": "Beta" })),
            ["Friends", "Family", "Beta"]
        );
        let none = crate::submit::tests::tempdir::Dir::new();
        assert!(testflight_group_names(&none.0, &json!({})).is_empty());
    }

    #[test]
    fn asc_review_renames_editable_version_attaches_build_and_submits() {
        let (base, calls, _rt) = fake_play(false, false);
        let (dir, p) = asc_fixture();
        let mut a = promote_args("app-store", None);
        a.platform = "ios".into();
        asc_review(&a, &dir.0, &p, &base).unwrap();
        let calls = calls.lock().unwrap();
        let methods: Vec<&str> = calls.iter().map(|c| c.split('?').next().unwrap()).collect();
        assert_eq!(
            methods,
            vec![
                "GET /v1/apps",
                "GET /v1/builds",
                "GET /v1/apps/123/appStoreVersions",
                "PATCH /v1/appStoreVersions/v1",
                "PATCH /v1/appStoreVersions/v1/relationships/build",
                "GET /v1/reviewSubmissions",
                "POST /v1/reviewSubmissions",
                "POST /v1/reviewSubmissionItems",
                "PATCH /v1/reviewSubmissions/s1",
            ]
        );
    }

    /// Minimal self-deleting temp dir, to avoid a dev-dependency for two tests.
    pub(crate) mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let p =
                    std::env::temp_dir().join(format!("launchbay-test-{}-{n}", std::process::id()));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
