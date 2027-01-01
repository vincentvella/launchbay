//! An Android upload keystore for an app that has none on this Mac.
//!
//! Most of these apps keep theirs nowhere locally: EAS made it, or nothing has yet. Without one,
//! a build is signed with the debug key, which Google Play refuses. So before signing:
//!
//! 1. pull: an app linked to EAS whose keystore is there gets it downloaded, the way
//!    `eas credentials` would, with the EAS login this Mac already has. Safe anywhere, since
//!    there's one keystore to pull.
//! 2. create: with nothing on EAS either, a new upload keystore is made with keytool -- but only
//!    on a Mac building its own checkout, never on a build Mac taking shared jobs. Two Macs each
//!    making one would hold different upload keys, and Play takes only the first; build Macs get
//!    the one key through Send keys.
//!
//! Either way it's written as `eas credentials` writes it -- credentials.json pointing at
//! credentials/android/keystore.jks, in the app's own folder -- kept out of git through the
//! repository's own `.git/info/exclude`, so nothing committed changes.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde_json::{Value, json};

const KEYSTORE: &str = "credentials/android/keystore.jks";
const EAS_GRAPHQL: &str = "https://api.expo.dev/graphql";

/// A keystore and what opens it.
pub struct Keystore {
    pub bytes: Vec<u8>,
    pub store_password: String,
    pub alias: String,
    pub key_password: String,
}

/// Whether credentials.json already points at a keystore that's there.
pub fn has_keystore(project: &Path) -> bool {
    fs::read_to_string(project.join("credentials.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| {
            v["android"]["keystore"]["keystorePath"]
                .as_str()
                .map(|p| project.join(p))
        })
        .is_some_and(|p| p.is_file())
}

/// Before an Android build: pull the app's keystore from EAS, or create one if this Mac may.
/// What happened is printed; an Err is for the caller to report, not to stop the build over.
pub fn ensure_for_build(home: &Path, project: &Path, env: &HashMap<String, String>) -> Result<()> {
    if has_keystore(project) || std::env::var_os("LAUNCHBAY_ANDROID_KEYSTORE").is_some() {
        return Ok(());
    }
    if pull(project, env)? {
        return Ok(());
    }
    if crate::runner::config(home).is_some_and(|c| c.kind == "runner") {
        println!(
            "note: no Android upload keystore for this app here or on EAS, and this is a build Mac, \
             so it doesn't make one (another Mac making its own would split the app's upload key): \
             build it for Android once on your own Mac, then Send keys"
        );
        return Ok(());
    }
    let made = create(project)?;
    write(project, &made)?;
    println!(
        "==> made a new Android upload keystore for this app: {} (alias {})\n    \
         Back it up -- with credentials.json beside it -- somewhere safe, like your password manager. \
         Google Play ties the app to it at the first upload, and losing it means asking Google to \
         reset the upload key. Send keys gives it to your build Macs.",
        project.join(KEYSTORE).display(),
        made.alias
    );
    Ok(())
}

/// Pulls the app's keystore from EAS if it's linked there and has one: true when it did.
pub fn pull(project: &Path, env: &HashMap<String, String>) -> Result<bool> {
    if has_keystore(project) {
        return Ok(false);
    }
    let Some(project_id) = crate::submit::app_json(project, "/expo/extra/eas/projectId") else {
        return Ok(false);
    };
    let Some(package) = crate::submit::app_json(project, "/expo/android/package") else {
        return Ok(false);
    };
    let Some(auth) = eas_auth(env) else {
        println!(
            "note: this app is on EAS, but this Mac isn't logged in to it, so its Android keystore can't be pulled"
        );
        return Ok(false);
    };
    let Some(found) = eas_keystore(&auth, &project_id, &package)? else {
        return Ok(false);
    };
    write(project, &found)?;
    println!(
        "==> pulled this app's Android upload keystore from EAS (alias {}) into {}",
        found.alias,
        project.join(KEYSTORE).display()
    );
    Ok(true)
}

/// The header that authenticates to EAS: an EXPO_TOKEN (the build's secrets, then the
/// environment), else the session `eas login` left in ~/.expo/state.json.
fn eas_auth(env: &HashMap<String, String>) -> Option<(&'static str, String)> {
    if let Some(token) = env
        .get("EXPO_TOKEN")
        .cloned()
        .or_else(|| std::env::var("EXPO_TOKEN").ok())
    {
        return Some(("authorization", format!("Bearer {token}")));
    }
    let home = std::env::var_os("HOME")?;
    let state: Value = serde_json::from_str(
        &fs::read_to_string(PathBuf::from(home).join(".expo/state.json")).ok()?,
    )
    .ok()?;
    let secret = state["auth"]["sessionSecret"].as_str()?;
    Some(("expo-session", secret.to_string()))
}

/// The app's default Android build credentials' keystore on EAS, if there is one.
/// Whether EAS takes this Mac's login or EXPO_TOKEN: `Ok(Some(who))` when it names an account,
/// `Ok(None)` when it doesn't (no login, or one it no longer accepts: an expired session can get
/// an anonymous answer, not an error). `Err` when EAS couldn't be asked, which says nothing
/// about the login.
pub fn eas_whoami(env: &HashMap<String, String>) -> Result<Option<String>> {
    eas_whoami_at(EAS_GRAPHQL, env)
}

fn eas_whoami_at(api: &str, env: &HashMap<String, String>) -> Result<Option<String>> {
    let Some(auth) = eas_auth(env) else {
        return Ok(None);
    };
    let query = "{ meActor { __typename ... on User { username } ... on Robot { firstName } } }";
    let mut res = crate::submit::agent()
        .post(api)
        .header("content-type", "application/json")
        .header(auth.0, &auth.1)
        .header(
            "user-agent",
            &format!("launchbay/{}", env!("CARGO_PKG_VERSION")),
        )
        .send_json(json!({ "query": query }))
        .context("asking EAS who this Mac is")?;
    let status = res.status();
    let body: Value = res.body_mut().read_json().unwrap_or(Value::Null);
    let me = &body["data"]["meActor"];
    if status.is_success() && me.is_object() {
        let name = me["username"]
            .as_str()
            .or(me["firstName"].as_str())
            .unwrap_or("a robot");
        return Ok(Some(name.to_string()));
    }
    let refused = body["errors"]
        .as_array()
        .is_some_and(|e| e.iter().any(|e| e["code"] == "AUTHENTICATION_ERROR"));
    if status.as_u16() == 401 || refused || (status.is_success() && me.is_null()) {
        return Ok(None);
    }
    bail!("EAS answered {status}")
}

fn eas_keystore(
    auth: &(&str, String),
    project_id: &str,
    package: &str,
) -> Result<Option<Keystore>> {
    let query = "query($appId: String!, $pkg: String) { app { byId(appId: $appId) { \
        androidAppCredentials(filter: {applicationIdentifier: $pkg}) { androidAppBuildCredentialsList { \
        isDefault androidKeystore { keystore keystorePassword keyAlias keyPassword } } } } } }";
    let mut res = crate::submit::agent()
        .post(EAS_GRAPHQL)
        .header("content-type", "application/json")
        .header(auth.0, &auth.1)
        // EAS sits behind Cloudflare, which refuses some clients' default user agents (error 1010).
        .header(
            "user-agent",
            &format!("launchbay/{}", env!("CARGO_PKG_VERSION")),
        )
        .send_json(json!({ "query": query, "variables": { "appId": project_id, "pkg": package } }))
        .context("asking EAS for the app's Android credentials")?;
    let status = res.status();
    let body: Value = res.body_mut().read_json().context("reading EAS's answer")?;
    if !status.is_success() || body["errors"].is_array() {
        bail!(
            "EAS refused the credentials query ({status}): {}",
            body["errors"]
        );
    }
    let builds: Vec<&Value> = body["data"]["app"]["byId"]["androidAppCredentials"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| {
            c["androidAppBuildCredentialsList"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .collect();
    let chosen = builds
        .iter()
        .find(|b| b["isDefault"] == true)
        .or(builds.first())
        .map(|b| &b["androidKeystore"]);
    let Some(k) = chosen.filter(|k| k["keystore"].is_string()) else {
        return Ok(None);
    };
    let text = |name: &str| {
        k[name]
            .as_str()
            .map(String::from)
            .with_context(|| format!("EAS's keystore has no {name}"))
    };
    Ok(Some(Keystore {
        bytes: base64::engine::general_purpose::STANDARD
            .decode(text("keystore")?)
            .context("EAS's keystore isn't base64")?,
        store_password: text("keystorePassword")?,
        alias: text("keyAlias")?,
        key_password: text("keyPassword")?,
    }))
}

fn random_password() -> Result<String> {
    let mut bytes = [0u8; 24];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The JDK's keytool: JAVA_HOME's (the service sets it), else whichever is on PATH.
pub fn keytool() -> PathBuf {
    std::env::var_os("JAVA_HOME")
        .map(|j| PathBuf::from(j).join("bin/keytool"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("keytool"))
}

/// A new upload keystore, made by the JDK's keytool (Android Studio's, which the build uses).
pub fn create(project: &Path) -> Result<Keystore> {
    let keytool = keytool();
    let package =
        crate::submit::app_json(project, "/expo/android/package").unwrap_or_else(|| "app".into());
    let password = random_password()?;
    let alias = "upload".to_string();
    let scratch =
        std::env::temp_dir().join(format!("launchbay-keystore-{}.jks", std::process::id()));
    let _ = fs::remove_file(&scratch);
    let out = Command::new(&keytool)
        .args([
            "-genkeypair",
            "-storetype",
            "JKS",
            "-keyalg",
            "RSA",
            "-keysize",
            "2048",
            "-validity",
            "10000",
        ])
        .arg("-keystore")
        .arg(&scratch)
        .args(["-alias", &alias, "-dname", &format!("CN={package}")])
        // From the environment rather than the command line, so the password isn't in `ps`.
        .args([
            "-storepass:env",
            "LAUNCHBAY_KEYSTORE_PW",
            "-keypass:env",
            "LAUNCHBAY_KEYSTORE_PW",
        ])
        .env("LAUNCHBAY_KEYSTORE_PW", &password)
        .output()
        .with_context(|| {
            format!(
                "running {} (it comes with Android Studio's JDK)",
                keytool.display()
            )
        })?;
    if !out.status.success() {
        let _ = fs::remove_file(&scratch);
        bail!(
            "keytool couldn't make a keystore: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let bytes = fs::read(&scratch)?;
    let _ = fs::remove_file(&scratch);
    Ok(Keystore {
        bytes,
        store_password: password.clone(),
        alias,
        key_password: password,
    })
}

/// Writes the keystore and credentials.json (keeping anything else credentials.json had, like
/// iOS), both 0600, and makes sure git ignores them.
pub fn write(project: &Path, k: &Keystore) -> Result<()> {
    let path = project.join(KEYSTORE);
    fs::create_dir_all(path.parent().expect("has a parent"))?;
    write_private(&path, &k.bytes)?;
    let creds_path = project.join("credentials.json");
    let mut creds: Value = fs::read_to_string(&creds_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    creds["android"]["keystore"] = json!({
        "keystorePath": KEYSTORE,
        "keystorePassword": k.store_password,
        "keyAlias": k.alias,
        "keyPassword": k.key_password,
    });
    write_private(
        &creds_path,
        serde_json::to_string_pretty(&creds)?.as_bytes(),
    )?;
    keep_out_of_git(project, &["credentials.json", KEYSTORE])
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        std::io::Write::write_all(&mut f, bytes)?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Adds each path git wouldn't already ignore to the repository's own `.git/info/exclude`:
/// local to this checkout, so no committed .gitignore changes and nothing secret is staged.
fn keep_out_of_git(project: &Path, paths: &[&str]) -> Result<()> {
    let git = |args: &[&str]| Command::new("git").args(args).current_dir(project).output();
    let Ok(out) = git(&["rev-parse", "--git-path", "info/exclude"]) else {
        return Ok(()); // no git: nothing to keep it out of
    };
    if !out.status.success() {
        return Ok(());
    }
    let exclude = project.join(String::from_utf8_lossy(&out.stdout).trim());
    let prefix = String::from_utf8_lossy(&git(&["rev-parse", "--show-prefix"])?.stdout)
        .trim()
        .to_string();
    let mut add = String::new();
    for p in paths {
        let ignored = git(&["check-ignore", "-q", p]).is_ok_and(|o| o.status.success());
        if !ignored {
            add.push_str(&format!("/{prefix}{p}\n"));
        }
    }
    if !add.is_empty() {
        fs::create_dir_all(exclude.parent().expect("has a parent"))?;
        let existing = fs::read_to_string(&exclude).unwrap_or_default();
        let sep = if existing.is_empty() || existing.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        fs::write(
            &exclude,
            format!("{existing}{sep}# Launchbay: Android signing, never committed\n{add}"),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> crate::submit::tests::tempdir::Dir {
        let d = crate::submit::tests::tempdir::Dir::new();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&d.0)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            d.0.join("app.json"),
            r#"{"expo": {"android": {"package": "com.example.app"}}}"#,
        )
        .unwrap();
        d
    }

    #[test]
    fn a_created_keystore_opens_with_what_credentials_json_says_and_git_ignores_both() {
        let d = repo();
        fs::write(
            d.0.join("credentials.json"),
            r#"{"ios": {"provisioningProfilePath": "keep.mobileprovision"}}"#,
        )
        .unwrap();
        let k = match create(&d.0) {
            Ok(k) => k,
            Err(e) if e.to_string().contains("running") => return, // no JDK on this machine
            Err(e) => panic!("{e:#}"),
        };
        write(&d.0, &k).unwrap();
        assert!(has_keystore(&d.0));
        let creds: Value =
            serde_json::from_str(&fs::read_to_string(d.0.join("credentials.json")).unwrap())
                .unwrap();
        assert_eq!(
            creds["ios"]["provisioningProfilePath"], "keep.mobileprovision",
            "iOS kept"
        );
        assert_eq!(creds["android"]["keystore"]["keyAlias"], "upload");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(d.0.join(KEYSTORE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        // keytool can list the key with the password credentials.json holds.
        let keytool = std::env::var_os("JAVA_HOME")
            .map(|j| PathBuf::from(j).join("bin/keytool"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| "keytool".into());
        let list = Command::new(keytool)
            .args(["-list", "-keystore"])
            .arg(d.0.join(KEYSTORE))
            .args([
                "-storepass",
                creds["android"]["keystore"]["keystorePassword"]
                    .as_str()
                    .unwrap(),
                "-alias",
                "upload",
            ])
            .output()
            .unwrap();
        assert!(
            list.status.success(),
            "{}",
            String::from_utf8_lossy(&list.stderr)
        );
        // And git won't stage either.
        for p in ["credentials.json", KEYSTORE] {
            let ignored = Command::new("git")
                .args(["check-ignore", "-q", p])
                .current_dir(&d.0)
                .status()
                .unwrap();
            assert!(ignored.success(), "{p} isn't ignored");
        }
    }

    #[test]
    fn an_existing_ignore_rule_isnt_repeated() {
        let d = repo();
        fs::write(d.0.join(".gitignore"), "credentials.json\ncredentials/\n").unwrap();
        keep_out_of_git(&d.0, &["credentials.json", KEYSTORE]).unwrap();
        let exclude = fs::read_to_string(d.0.join(".git/info/exclude")).unwrap_or_default();
        assert!(!exclude.contains("Launchbay"), "{exclude}");
    }

    /// Against the real EAS, for an app this Mac's EAS login can see:
    /// `LAUNCHBAY_TEST_EAS_APP=<app folder> cargo test eas_answers -- --ignored --nocapture`.
    /// Pulls into a copy of the app's app.json, never into the app itself.
    #[test]
    #[ignore]
    fn eas_answers_for_a_real_app() {
        let Some(app) = std::env::var_os("LAUNCHBAY_TEST_EAS_APP") else {
            return;
        };
        let d = crate::submit::tests::tempdir::Dir::new();
        fs::copy(PathBuf::from(app).join("app.json"), d.0.join("app.json")).unwrap();
        let pulled = pull(&d.0, &HashMap::new()).unwrap();
        println!("pulled: {pulled}, keystore now: {}", has_keystore(&d.0));
        assert_eq!(pulled, has_keystore(&d.0));
    }

    /// A stand-in EAS answering every request with `status` and `body`.
    fn fake_eas(status: u16, body: &'static str) -> (String, tokio::runtime::Runtime) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let url = format!("http://{}/graphql", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(move || async move {
            (axum::http::StatusCode::from_u16(status).unwrap(), body)
        });
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, rt)
    }

    #[test]
    fn eas_is_asked_who_this_mac_is_and_only_a_named_account_counts() {
        let env = HashMap::from([("EXPO_TOKEN".to_string(), "tok".to_string())]);
        let ask = |status, body| {
            let (url, _rt) = fake_eas(status, body);
            eas_whoami_at(&url, &env)
        };
        let user = r#"{"data":{"meActor":{"__typename":"User","username":"vincentvella"}}}"#;
        assert_eq!(ask(200, user).unwrap().as_deref(), Some("vincentvella"));
        let robot = r#"{"data":{"meActor":{"__typename":"Robot","firstName":"ci"}}}"#;
        assert_eq!(ask(200, robot).unwrap().as_deref(), Some("ci"));
        // An expired session can get an anonymous answer rather than an error.
        assert_eq!(ask(200, r#"{"data":{"meActor":null}}"#).unwrap(), None);
        assert_eq!(
            ask(401, r#"{"errors":[{"code":"AUTHENTICATION_ERROR"}]}"#).unwrap(),
            None
        );
        assert_eq!(
            ask(
                200,
                r#"{"errors":[{"code":"AUTHENTICATION_ERROR"}],"data":null}"#
            )
            .unwrap(),
            None
        );
        // EAS down says nothing about the login.
        assert!(ask(503, "unavailable").is_err());
    }

    /// Against the real EAS with this Mac's own login: `cargo test eas_knows -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn eas_knows_this_mac() {
        println!("EAS says: {:?}", eas_whoami(&HashMap::new()));
    }

    #[test]
    fn no_eas_project_means_nothing_to_pull() {
        let d = repo();
        assert!(!pull(&d.0, &HashMap::new()).unwrap());
    }
}
