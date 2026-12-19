//! `launchbay app export` / `import`: everything a Mac needs to build and ship one app that isn't
//! in git, as one encrypted file to AirDrop to another Mac. It never goes through the shared
//! queue. Inside: the files `credentials.json` points at (Android keystore and the like),
//! `credentials.json` itself, the app's `launchbay secret` values (a secret that's a path to a
//! file, like `GOOGLE_SERVICES_FILE`, travels as the file), and optionally the store credentials.
//!
//! The file is `age`-encrypted with a passphrase made here and shown once; it isn't stored, so
//! the file alone is useless. `age -d` opens it too, if Launchbay isn't to hand.
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Bundle {
    pub version: u32,
    /// The app's queue name (git remote + subfolder), to find its checkout on the other Mac.
    pub app: String,
    /// Files inside the app's folder, by path relative to it.
    pub files: BTreeMap<String, String>,
    /// `launchbay secret` values, by name.
    pub secrets: BTreeMap<String, Secret>,
    /// Store credentials, when exported with them.
    pub store: Option<Store>,
    /// iOS signing: the distribution identity (certificate and private key) the app's App Store
    /// profiles name, as a PKCS#12 with its own one-time password. Added in 0.3.2; older files have none.
    #[serde(default)]
    pub ios_identity: Option<IosIdentity>,
    /// The app's App Store provisioning profiles, by UUID.
    #[serde(default)]
    pub profiles: BTreeMap<String, String>,
    /// The EAS CLI's login (`~/.expo/state.json`), for an EAS-linked app.
    #[serde(default)]
    pub expo_state: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct IosIdentity {
    /// What it is, for the summary: the certificate's name.
    pub name: String,
    /// The PKCS#12, base64.
    pub p12: String,
    /// Its password: random, made for this transfer, inside the same encrypted file.
    pub password: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Secret {
    Value {
        value: String,
    },
    /// A secret whose value is a file's path: the file travels, under its own name.
    File {
        name: String,
        data: String,
    },
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Default)]
pub struct Store {
    pub asc_key_id: Option<String>,
    pub asc_issuer_id: Option<String>,
    /// The App Store Connect `.p8`, base64.
    pub asc_key: Option<String>,
    /// The Play service account JSON, base64.
    pub play_account: Option<String>,
}

/// Paths `credentials.json` names (any `…Path` key), relative to the app, that exist.
fn credential_files(project: &Path) -> Vec<String> {
    fn walk(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, v) in m {
                    if k.ends_with("Path")
                        && let Some(s) = v.as_str()
                    {
                        out.push(s.to_string());
                    }
                    walk(v, out);
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let Ok(text) = fs::read_to_string(project.join("credentials.json")) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(&v, &mut out);
    // Inside the app's folder only: never `../` out of it, on either Mac.
    out.retain(|p| safe_rel(p) && project.join(p).is_file());
    out
}

fn safe_rel(p: &str) -> bool {
    let path = Path::new(p);
    path.is_relative()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// The store credentials the daemon uses: its environment as installed, else this shell's.
fn store_from(env: &BTreeMap<String, String>) -> Result<Option<Store>> {
    let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let mut s = Store {
        asc_key_id: get("LAUNCHBAY_ASC_KEY_ID"),
        asc_issuer_id: get("LAUNCHBAY_ASC_ISSUER_ID"),
        ..Store::default()
    };
    if let Some(id) = &s.asc_key_id {
        let path = get("LAUNCHBAY_ASC_KEY_PATH")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| {
                    PathBuf::from(h).join(format!(".appstoreconnect/private_keys/AuthKey_{id}.p8"))
                })
            });
        if let Some(p) = path.filter(|p| p.is_file()) {
            s.asc_key = Some(B64.encode(fs::read(p)?));
        }
    }
    if let Some(p) = get("LAUNCHBAY_PLAY_SERVICE_ACCOUNT").map(PathBuf::from)
        && p.is_file()
    {
        s.play_account = Some(B64.encode(fs::read(p)?));
    }
    Ok((s != Store::default()).then_some(s))
}

/// Gathers the bundle for the app in `project`.
pub fn collect(
    home: &Path,
    project: &Path,
    with_store: bool,
    env: &BTreeMap<String, String>,
) -> Result<Bundle> {
    let app = crate::runner::app_key(project)?;
    // A keystore only EAS has is pulled first, so Send keys and Export carry it too.
    let pull_env: std::collections::HashMap<String, String> = env.clone().into_iter().collect();
    if let Err(e) = crate::android_keys::pull(project, &pull_env) {
        println!("note: couldn't pull the Android keystore from EAS: {e:#}");
    }
    let mut files = BTreeMap::new();
    let creds = credential_files(project);
    if project.join("credentials.json").is_file() {
        files.insert(
            "credentials.json".to_string(),
            B64.encode(fs::read(project.join("credentials.json"))?),
        );
    }
    for rel in creds {
        files.insert(rel.clone(), B64.encode(fs::read(project.join(&rel))?));
    }
    let mut secrets = BTreeMap::new();
    for (name, value) in crate::secrets::values(home, project)? {
        let path = Path::new(&value);
        let s = if path.is_absolute() && path.is_file() {
            Secret::File {
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| name.clone()),
                data: B64.encode(fs::read(path)?),
            }
        } else {
            Secret::Value { value }
        };
        secrets.insert(name, s);
    }
    let store = if with_store { store_from(env)? } else { None };
    let (ios_identity, profiles) = match ios_signing(project) {
        Ok(Some((identity, profiles))) => (Some(identity), profiles),
        Ok(None) => (None, BTreeMap::new()),
        // iOS signing is best effort: an Android-only app, or a Mac without the profiles, still
        // sends the rest; the other Mac's checklist says what's missing.
        Err(e) => {
            eprintln!("note: iOS signing not included: {e:#}");
            (None, BTreeMap::new())
        }
    };
    let expo_state = expo_login(project);
    if files.is_empty() && secrets.is_empty() && store.is_none() && ios_identity.is_none() {
        bail!(
            "nothing to export for {app}: no credentials.json, secrets, signing or store credentials"
        );
    }
    Ok(Bundle {
        version: 1,
        app,
        files,
        secrets,
        store,
        ios_identity,
        profiles,
        expo_state,
    })
}

/// A random passphrase, five groups of four, about 100 bits: read off one screen, typed on another.
pub fn passphrase() -> Result<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut bytes = [0u8; 20];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let chars: Vec<char> = bytes
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect();
    Ok(chars
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-"))
}

pub fn seal(bundle: &Bundle, pass: &str) -> Result<Vec<u8>> {
    let r = age::scrypt::Recipient::new(age::secrecy::SecretString::from(pass.to_string()));
    age::encrypt(&r, &serde_json::to_vec(bundle)?).context("encrypting")
}

pub fn open(data: &[u8], pass: &str) -> Result<Bundle> {
    let pass = pass.trim().to_uppercase();
    let id = age::scrypt::Identity::new(age::secrecy::SecretString::from(pass));
    let plain = age::decrypt(&id, data)
        .map_err(|_| anyhow::anyhow!("that passphrase doesn't open this file"))?;
    let b: Bundle = serde_json::from_slice(&plain).context("not a Launchbay app file")?;
    if b.version != 1 {
        bail!(
            "this file is from a newer Launchbay (version {}); update this one",
            b.version
        );
    }
    Ok(b)
}

/// Writes `data` to `path` readable only by this user, refusing to replace a different file
/// unless `force`.
fn write_private(path: &Path, data: &[u8], force: bool) -> Result<bool> {
    if let Ok(existing) = fs::read(path) {
        if existing == data {
            return Ok(false);
        }
        if !force {
            bail!(
                "{} already exists and differs; move it aside or pass --force",
                path.display()
            );
        }
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("lbtmp");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(data)?;
    fs::rename(&tmp, path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(true)
}

/// Writes a sealed file readable only by this user (it's encrypted, but nobody else needs it).
pub fn save_sealed(path: &Path, data: &[u8]) -> Result<()> {
    write_private(path, data, true).map(drop)
}

/// What an import did, for the summary.
#[derive(Default, Debug)]
pub struct Imported {
    pub files: Vec<String>,
    pub secrets: Vec<String>,
    pub store: Vec<String>,
    pub ios: Vec<String>,
}

/// Puts a bundle in place on this Mac: files into the app's folder, secrets into the keychain
/// (file secrets under `~/.launchbay/files/`), store credentials into `~/.launchbay/env`, which
/// Launchbay reads at start.
/// `user_home` is the user's home folder, where the App Store Connect key goes.
pub fn install(
    home: &Path,
    user_home: &Path,
    project: &Path,
    b: &Bundle,
    force: bool,
) -> Result<Imported> {
    let mut done = Imported::default();
    for (rel, data) in &b.files {
        if !safe_rel(rel) {
            bail!("the file names a path outside the app ({rel}); not importing it");
        }
        if write_private(&project.join(rel), &B64.decode(data)?, force)? {
            done.files.push(rel.clone());
        }
    }
    let files_dir = home.join("files").join(b.app.replace(['/', '#', ':'], "_"));
    for (name, s) in &b.secrets {
        let value = match s {
            Secret::Value { value } => value.clone(),
            Secret::File { name: file, data } => {
                if !safe_rel(file) {
                    bail!("secret {name} names a bad file name ({file})");
                }
                let path = files_dir.join(file);
                write_private(&path, &B64.decode(data)?, true)?;
                path.to_string_lossy().into_owned()
            }
        };
        crate::secrets::set(home, project, name, &value)?;
        done.secrets.push(name.clone());
    }
    if !b.profiles.is_empty() {
        let dir = user_home.join("Library/Developer/Xcode/UserData/Provisioning Profiles");
        for (uuid, data) in &b.profiles {
            if !uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                bail!("a profile with a bad name ({uuid}); not importing it");
            }
            write_private(
                &dir.join(format!("{uuid}.mobileprovision")),
                &B64.decode(data)?,
                true,
            )?;
        }
        done.ios
            .push(format!("{} provisioning profiles", b.profiles.len()));
    }
    if let Some(id) = &b.ios_identity {
        import_identity(home, user_home, id)?;
        done.ios.push(id.name.clone());
    }
    if let Some(state) = &b.expo_state {
        // Only onto a Mac that isn't logged in: never replace another account's login.
        let path = user_home.join(".expo/state.json");
        let logged_in = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .is_some_and(|v| !v["auth"].is_null());
        if !logged_in {
            write_private(&path, &B64.decode(state)?, true)?;
            done.store.push("EAS login".into());
        }
    }
    if let Some(s) = &b.store {
        let mut env = read_env_file(home);
        if let (Some(id), Some(key)) = (&s.asc_key_id, &s.asc_key) {
            let dir = user_home.join(".appstoreconnect/private_keys");
            let path = dir.join(format!("AuthKey_{id}.p8"));
            write_private(&path, &B64.decode(key)?, force)?;
            env.insert("LAUNCHBAY_ASC_KEY_ID".into(), id.clone());
            env.insert(
                "LAUNCHBAY_ASC_KEY_PATH".into(),
                path.to_string_lossy().into_owned(),
            );
            done.store.push("App Store Connect key".into());
        }
        if let Some(issuer) = &s.asc_issuer_id {
            env.insert("LAUNCHBAY_ASC_ISSUER_ID".into(), issuer.clone());
        }
        if let Some(play) = &s.play_account {
            let path = home.join("keys").join("play-service-account.json");
            write_private(&path, &B64.decode(play)?, force)?;
            env.insert(
                "LAUNCHBAY_PLAY_SERVICE_ACCOUNT".into(),
                path.to_string_lossy().into_owned(),
            );
            done.store.push("Google Play service account".into());
        }
        write_env_file(home, &env)?;
    }
    Ok(done)
}

// ---- iOS signing: the App Store profiles for the app, and the identity they name ----

/// The app's App Store provisioning profiles on this Mac, and the one distribution identity they
/// name that's valid here, exported with a random password. None for an app with no iOS bundle id.
fn ios_signing(project: &Path) -> Result<Option<(IosIdentity, BTreeMap<String, String>)>> {
    let Some(plan) = ios_signing_plan(project)? else {
        return Ok(None);
    };
    let password = passphrase()?;
    let p12 = export_identity(&plan.sha1, &password)?;
    Ok(Some((
        IosIdentity {
            name: plan.identity,
            p12: B64.encode(p12),
            password,
        },
        plan.profiles,
    )))
}

/// What `ios_signing` sends, before anything is exported (which asks the person).
pub struct SigningPlan {
    /// The app's App Store profiles, by UUID, base64.
    pub profiles: BTreeMap<String, String>,
    /// The identity they name: its certificate's SHA-1 and its name.
    pub sha1: String,
    pub identity: String,
}

pub fn ios_signing_plan(project: &Path) -> Result<Option<SigningPlan>> {
    let Some(bundle) = crate::submit::app_json(project, "/expo/ios/bundleIdentifier") else {
        return Ok(None);
    };
    let home = PathBuf::from(std::env::var("HOME").context("HOME is not set")?);
    let mut profiles = BTreeMap::new();
    let mut certs: Vec<String> = Vec::new();
    for dir in [
        "Library/Developer/Xcode/UserData/Provisioning Profiles",
        "Library/MobileDevice/Provisioning Profiles",
    ] {
        for entry in fs::read_dir(home.join(dir)).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some(plist) = profile_plist(&path) else {
                continue;
            };
            let get = |key: &str| plist_value(&plist, key);
            let app_id = get("Entitlements.application-identifier").unwrap_or_default();
            let id = app_id.split_once('.').map(|(_, id)| id).unwrap_or("");
            let ours = id == bundle || id.starts_with(&format!("{bundle}."));
            // App Store: no device list, not for all devices (enterprise), not debuggable (development).
            let app_store = get("ProvisionedDevices").is_none()
                && get("ProvisionsAllDevices").as_deref() != Some("true")
                && get("Entitlements.get-task-allow").as_deref() != Some("true");
            let current = get("ExpirationDate").is_some_and(|d| d.as_str() > now_iso().as_str());
            if ours && app_store && current {
                let uuid = get("UUID").context("a profile without a UUID")?;
                profiles.insert(uuid, B64.encode(fs::read(&path)?));
                let n: usize = get("DeveloperCertificates")
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0);
                for i in 0..n {
                    if let Some(der) =
                        get(&format!("DeveloperCertificates.{i}")).and_then(|d| B64.decode(d).ok())
                    {
                        use sha1::{Digest, Sha1};
                        certs.push(
                            Sha1::digest(&der)
                                .iter()
                                .map(|b| format!("{b:02X}"))
                                .collect(),
                        );
                    }
                }
            }
        }
    }
    if profiles.is_empty() {
        bail!("no current App Store provisioning profile for {bundle} on this Mac");
    }
    // The first identity in the keychain that's valid and that one of those profiles names.
    let listing = std::process::Command::new("security")
        .args(["find-identity", "-v", "-p", "codesigning"])
        .output()?;
    let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
    let (sha, name) = listing
        .lines()
        .filter(|l| !l.contains("CSSMERR"))
        .filter_map(|l| {
            let (_, rest) = l.trim().split_once(") ")?;
            let (sha, name) = rest.split_once(' ')?;
            Some((sha.to_string(), name.trim_matches('"').to_string()))
        })
        .find(|(sha, _)| certs.contains(sha))
        .with_context(|| format!("none of {bundle}'s App Store profiles names a signing identity in this Mac's keychain"))?;
    Ok(Some(SigningPlan {
        profiles,
        sha1: sha,
        identity: name,
    }))
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// A provisioning profile's plist, out of its signed envelope.
fn profile_plist(path: &Path) -> Option<Vec<u8>> {
    let out = std::process::Command::new("security")
        .args(["cms", "-D", "-i"])
        .arg(path)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// One value of a plist by key path, as `plutil -extract … raw` prints it: a string, a date as
/// ISO 8601, `true`/`false`, data as base64, an array's length. None when the key isn't there.
/// (A profile has dates and data, which `plutil` can't turn into JSON, hence one key at a time.)
fn plist_value(plist: &[u8], key: &str) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("plutil")
        .args(["-extract", key, "raw", "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(plist).ok()?;
    let out = child.wait_with_output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Exports one identity (by its certificate's SHA-1) from the keychain as a PKCS#12. `security
/// export` can only export them all, so a few lines of Swift pick the one. macOS asks the person
/// to allow exporting its private key, which is the keychain doing its job.
fn export_identity(sha1: &str, password: &str) -> Result<Vec<u8>> {
    const SCRIPT: &str = r#"
import Foundation
import Security
import CryptoKit
let args = CommandLine.arguments
let want = args[1].uppercased(), out = args[2], pass = args[3]
var found: CFTypeRef?
let query: [String: Any] = [kSecClass as String: kSecClassIdentity, kSecMatchLimit as String: kSecMatchLimitAll, kSecReturnRef as String: true]
guard SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess, let ids = found as? [SecIdentity] else { exit(2) }
for id in ids {
  var cert: SecCertificate?
  guard SecIdentityCopyCertificate(id, &cert) == errSecSuccess, let cert = cert else { continue }
  let der = SecCertificateCopyData(cert) as Data
  let sha = Insecure.SHA1.hash(data: der).map { String(format: "%02X", $0) }.joined()
  guard sha == want else { continue }
  var params = SecItemImportExportKeyParameters()
  params.version = UInt32(SEC_KEY_IMPORT_EXPORT_PARAMS_VERSION)
  params.passphrase = Unmanaged.passRetained(pass as CFString as AnyObject)
  var data: CFData?
  let status = SecItemExport(id, .formatPKCS12, [], &params, &data)
  guard status == errSecSuccess, let data = data else { FileHandle.standardError.write("export failed: \(status)\n".data(using: .utf8)!); exit(3) }
  try! (data as Data).write(to: URL(fileURLWithPath: out))
  exit(0)
}
exit(4)
"#;
    if !sha1.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("{sha1:?} isn't a certificate hash");
    }
    let dir = crate::home()
        .join("work")
        .join(format!("identity-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let (script, out) = (dir.join("export.swift"), dir.join("identity.p12"));
    fs::write(&script, SCRIPT)?;
    let run = std::process::Command::new("xcrun")
        .arg("swift")
        .arg(&script)
        .args([sha1])
        .arg(&out)
        .arg(password)
        .output();
    let data = fs::read(&out);
    let _ = fs::remove_dir_all(&dir);
    let run = run.context("running swift to export the identity")?;
    if !run.status.success() {
        bail!(
            "couldn't export the signing identity (was the keychain prompt allowed?): {}",
            String::from_utf8_lossy(&run.stderr).trim()
        );
    }
    Ok(data?)
}

/// Imports an identity into the login keychain, for codesign. Already there is fine.
fn import_identity(home: &Path, user_home: &Path, id: &IosIdentity) -> Result<()> {
    let dir = home
        .join("work")
        .join(format!("identity-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let p12 = dir.join("identity.p12");
    write_private(&p12, &B64.decode(&id.p12)?, true)?;
    let keychain = user_home.join("Library/Keychains/login.keychain-db");
    let out = std::process::Command::new("security")
        .arg("import")
        .arg(&p12)
        .arg("-k")
        .arg(&keychain)
        .args([
            "-f",
            "pkcs12",
            "-P",
            &id.password,
            "-T",
            "/usr/bin/codesign",
            "-T",
            "/usr/bin/security",
        ])
        .output();
    let _ = fs::remove_dir_all(&dir);
    let out = out.context("running security import")?;
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && !err.contains("already exists") {
        bail!("couldn't import {}: {}", id.name, err.trim());
    }
    Ok(())
}

/// The EAS CLI's login, for an EAS-linked app, when this Mac has one.
fn expo_login(project: &Path) -> Option<String> {
    crate::submit::app_json(project, "/expo/extra/eas/projectId")?;
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let text = fs::read(home.join(".expo/state.json")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&text).ok()?;
    (!v["auth"].is_null()).then(|| B64.encode(&text))
}

// ---- ~/.launchbay/env: settings Launchbay reads at start, for what an import brings ----

fn env_path(home: &Path) -> PathBuf {
    home.join("env")
}

pub fn read_env_file(home: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(env_path(home))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.starts_with("LAUNCHBAY_"))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

fn write_env_file(home: &Path, env: &BTreeMap<String, String>) -> Result<()> {
    let text: String = env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    write_private(&env_path(home), text.as_bytes(), true)?;
    Ok(())
}

/// Sets each `~/.launchbay/env` setting that the environment doesn't already have. Called first
/// thing in `main`, before any thread starts.
pub fn load_env_file(home: &Path) {
    for (k, v) in read_env_file(home) {
        if std::env::var_os(&k).is_none() {
            // SAFETY: main calls this before starting any thread, so nothing reads the
            // environment concurrently.
            unsafe { std::env::set_var(k, v) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::tests::tempdir::Dir;

    #[test]
    fn a_bundle_round_trips_only_with_its_passphrase() {
        let b = Bundle {
            version: 1,
            app: "github.com/a/b".into(),
            files: [("credentials.json".to_string(), B64.encode("{}"))].into(),
            secrets: [(
                "GOOGLE_SERVICES_FILE".to_string(),
                Secret::File {
                    name: "google-services.json".into(),
                    data: B64.encode("{\"x\":1}"),
                },
            )]
            .into(),
            store: None,
            ios_identity: None,
            profiles: BTreeMap::new(),
            expo_state: None,
        };
        let pass = passphrase().unwrap();
        assert_eq!(pass.len(), 24);
        let sealed = seal(&b, &pass).unwrap();
        assert_eq!(open(&sealed, &pass.to_lowercase()).unwrap(), b);
        assert!(open(&sealed, "AAAA-AAAA-AAAA-AAAA-AAAA").is_err());
    }

    #[test]
    fn files_stay_inside_the_app() {
        assert!(safe_rel("credentials/android/keystore.jks"));
        assert!(!safe_rel("../outside"));
        assert!(!safe_rel("/etc/passwd"));
        assert!(!safe_rel("a/../../b"));
    }

    #[test]
    fn credentials_json_brings_the_files_it_names() {
        let app = Dir::new();
        fs::create_dir_all(app.0.join("credentials/android")).unwrap();
        fs::write(app.0.join("credentials/android/upload.jks"), "key").unwrap();
        fs::write(
            app.0.join("credentials.json"),
            r#"{"android":{"keystore":{"keystorePath":"credentials/android/upload.jks","keystorePassword":"p"}},
                "ios":{"provisioningProfilePath":"../elsewhere.mobileprovision"}}"#,
        )
        .unwrap();
        assert_eq!(credential_files(&app.0), ["credentials/android/upload.jks"]);
    }

    #[test]
    fn imported_files_never_replace_different_ones_without_force() {
        let d = Dir::new();
        let p = d.0.join("k.jks");
        assert!(write_private(&p, b"one", false).unwrap());
        assert!(!write_private(&p, b"one", false).unwrap());
        assert!(write_private(&p, b"two", false).is_err());
        assert!(write_private(&p, b"two", true).unwrap());
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn an_import_puts_files_file_secrets_and_store_keys_in_place() {
        let (home, user, app) = (Dir::new(), Dir::new(), Dir::new());
        let b = Bundle {
            version: 1,
            app: "github.com/a/b".into(),
            files: [("credentials/upload.jks".to_string(), B64.encode("key"))].into(),
            secrets: BTreeMap::new(), // keychain secrets aren't touched in tests
            store: Some(Store {
                asc_key_id: Some("ABC123".into()),
                asc_issuer_id: Some("issuer".into()),
                asc_key: Some(B64.encode("p8")),
                play_account: Some(B64.encode("{}")),
            }),
            ios_identity: None,
            profiles: BTreeMap::new(),
            expo_state: None,
        };
        let done = install(&home.0, &user.0, &app.0, &b, false).unwrap();
        assert_eq!(done.files, ["credentials/upload.jks"]);
        assert_eq!(
            fs::read(app.0.join("credentials/upload.jks")).unwrap(),
            b"key"
        );
        let p8 = user
            .0
            .join(".appstoreconnect/private_keys/AuthKey_ABC123.p8");
        assert_eq!(fs::read(&p8).unwrap(), b"p8");
        let env = read_env_file(&home.0);
        assert_eq!(env["LAUNCHBAY_ASC_KEY_ID"], "ABC123");
        assert_eq!(env["LAUNCHBAY_ASC_ISSUER_ID"], "issuer");
        assert_eq!(env["LAUNCHBAY_ASC_KEY_PATH"], p8.to_string_lossy());
        assert!(Path::new(&env["LAUNCHBAY_PLAY_SERVICE_ACCOUNT"]).is_file());
        // Again: identical files are left alone, nothing fails.
        assert!(
            install(&home.0, &user.0, &app.0, &b, false)
                .unwrap()
                .files
                .is_empty()
        );
    }

    #[test]
    fn the_env_file_holds_launchbay_settings_only() {
        let d = Dir::new();
        let env: BTreeMap<String, String> =
            [("LAUNCHBAY_ASC_KEY_ID".to_string(), "ABC".to_string())].into();
        write_env_file(&d.0, &env).unwrap();
        fs::write(d.0.join("env"), "LAUNCHBAY_ASC_KEY_ID=ABC\nPATH=/evil\n").unwrap();
        assert_eq!(read_env_file(&d.0), env);
    }
}
