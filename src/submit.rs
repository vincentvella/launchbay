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
    match platform_of(&a.path)? {
        "ios" => ios(&a, &profile["ios"]),
        _ => android(&a, &profile["android"], PLAY_API),
    }
}

/// The env var if set, else the eas.json field.
fn setting(env: &str, field: &Value) -> Option<String> {
    std::env::var(env)
        .ok()
        .or_else(|| field.as_str().map(String::from))
}

fn ios(a: &SubmitArgs, p: &Value) -> Result<()> {
    let need = "set LAUNCHBAY_ASC_KEY_ID / LAUNCHBAY_ASC_ISSUER_ID, or ascApiKeyId / ascApiKeyIssuerId in eas.json's submit profile";
    let key_id = setting("LAUNCHBAY_ASC_KEY_ID", &p["ascApiKeyId"]).context(need)?;
    let issuer = setting("LAUNCHBAY_ASC_ISSUER_ID", &p["ascApiKeyIssuerId"]).context(need)?;
    let mut cmd = Command::new("xcrun");
    cmd.args(["altool", "--upload-package"]).arg(&a.path);
    cmd.args(["--api-key", &key_id, "--api-issuer", &issuer, "--wait"]);
    // Without a path, altool looks for AuthKey_<id>.p8 in ~/.appstoreconnect/private_keys and friends.
    if let Some(key) = setting("LAUNCHBAY_ASC_KEY_PATH", &p["ascApiKeyPath"]) {
        cmd.arg("--p8-file-path").arg(a.project.join(key));
    }
    println!(
        "\n==> Uploading {} to App Store Connect (waits for Apple's processing)",
        a.path.display()
    );
    let status = cmd.status().context("could not run xcrun altool")?;
    if !status.success() {
        bail!("altool upload failed ({status})");
    }
    println!("\n==> Uploaded; the build is processed and on TestFlight");
    Ok(())
}

const PLAY_API: &str = "https://androidpublisher.googleapis.com";

fn android(a: &SubmitArgs, p: &Value, api: &str) -> Result<()> {
    let sa_path = setting(
        "LAUNCHBAY_PLAY_SERVICE_ACCOUNT",
        &p["serviceAccountKeyPath"],
    )
    .context(
        "set LAUNCHBAY_PLAY_SERVICE_ACCOUNT, or serviceAccountKeyPath in eas.json's submit profile",
    )?;
    let sa_path = a.project.join(sa_path);
    let sa: Value = serde_json::from_str(
        &fs::read_to_string(&sa_path).with_context(|| format!("reading {}", sa_path.display()))?,
    )
    .context("service account key is not JSON")?;
    let package = match p["applicationId"].as_str() {
        Some(id) => id.to_string(),
        None => app_json_package(&a.project)?,
    };
    let track = p["track"].as_str().unwrap_or("internal");
    let rollout = p["rollout"].as_f64();
    let status = p["releaseStatus"].as_str().unwrap_or(if rollout.is_some() {
        "inProgress"
    } else {
        "completed"
    });

    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let auth = format!("Bearer {}", google_token(&http, &sa)?);
    let edits = format!("{api}/androidpublisher/v3/applications/{package}/edits");
    let edit = read(
        http.post(&edits)
            .header("Authorization", &auth)
            .send_json(json!({})),
        "creating edit",
    )?;
    let id = edit["id"]
        .as_str()
        .context("Play returned an edit without an id")?
        .to_string();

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
            .header("Authorization", &auth)
            .header("Content-Type", "application/octet-stream")
            .send(&bytes[..]);
        let uploaded = read(res, "uploading")?;
        let version_code = uploaded["versionCode"]
            .as_i64()
            .context("Play returned no versionCode")?;

        println!("==> Releasing version code {version_code} to track {track:?} ({status})");
        let mut release = json!({ "versionCodes": [version_code.to_string()], "status": status });
        if let Some(f) = rollout {
            release["userFraction"] = json!(f);
        }
        let body = json!({ "track": track, "releases": [release] });
        read(
            http.put(&format!("{edits}/{id}/tracks/{track}"))
                .header("Authorization", &auth)
                .send_json(body),
            "updating track",
        )?;

        let mut commit = format!("{edits}/{id}:commit");
        if let Some(b) = p["changesNotSentForReview"].as_bool() {
            commit.push_str(&format!("?changesNotSentForReview={b}"));
        }
        read(
            http.post(&commit)
                .header("Authorization", &auth)
                .send_empty(),
            "committing edit",
        )?;
        Ok(())
    })();

    if result.is_err() {
        // Don't leave a dangling draft edit that blocks the next upload.
        let _ = http
            .delete(&format!("{edits}/{id}"))
            .header("Authorization", &auth)
            .call();
    }
    result?;
    println!("\n==> Released to {track}");
    Ok(())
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

fn read(res: Result<ureq::http::Response<ureq::Body>, ureq::Error>, what: &str) -> Result<Value> {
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

// shortcut: reads android.package from a static app.json only; app.config.js users set applicationId.
fn app_json_package(project: &Path) -> Result<String> {
    let text = fs::read_to_string(project.join("app.json")).unwrap_or_default();
    let json: Value = serde_json::from_str(&text).unwrap_or_default();
    json["expo"]["android"]["package"]
        .as_str()
        .map(String::from)
        .context("no android.package in app.json; set applicationId in eas.json's submit profile")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, extract::Request, http::StatusCode};
    use std::sync::{Arc, Mutex};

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
    fn fake_play(fail_track: bool) -> (String, Arc<Mutex<Vec<String>>>, tokio::runtime::Runtime) {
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
                log.lock().unwrap().push(format!("{} {path}", parts.method));
                let reply = |s: StatusCode, v: Value| (s, v.to_string());
                if path == "/token" {
                    let form = String::from_utf8_lossy(&body);
                    assert!(
                        form.contains("jwt-bearer") && form.contains("assertion="),
                        "bad token form {form}"
                    );
                    return reply(StatusCode::OK, json!({ "access_token": "tok" }));
                }
                if !authed {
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
                        if fail_track {
                            return reply(StatusCode::BAD_REQUEST, json!({ "error": "nope" }));
                        }
                        reply(StatusCode::OK, v)
                    }
                    _ => reply(StatusCode::OK, json!({})),
                }
            }
        });
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, calls, rt)
    }

    /// A fresh RSA key per test run, so no private key (however throwaway) lives in the repo.
    fn test_key() -> &'static str {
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

    fn fixture(base: &str) -> (tempdir::Dir, SubmitArgs, Value) {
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
        };
        let profile = json!({ "serviceAccountKeyPath": "sa.json", "track": "beta", "rollout": 0.1, "changesNotSentForReview": true });
        (dir, args, profile)
    }

    #[test]
    fn play_upload_flow() {
        let (base, calls, _rt) = fake_play(false);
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
    fn play_failure_deletes_edit() {
        let (base, calls, _rt) = fake_play(true);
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

    /// Minimal self-deleting temp dir, to avoid a dev-dependency for two tests.
    mod tempdir {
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
