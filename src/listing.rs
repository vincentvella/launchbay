//! Store listings: the text and images on an app's store page. A pull saves what the store has as
//! one snapshot per locale; a push sends edited snapshots back, then pulls again so the history
//! records what the store took. Images live once each in `<home>/blobs/<sha256>`.
//! The daemon runs this as `launchbay run-listing`, like builds and submits.
use crate::db::{Db, Listing};
use crate::submit::{ASC_API, Asc, EDITABLE, PLAY_API, Play, agent, read};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

type Map = BTreeMap<String, String>;

/// Text fields on the App Store: the app info's (any time a new app info is being edited) and the
/// version's (while a version is editable; promotional text any time).
const INFO_FIELDS: [&str; 3] = ["name", "subtitle", "privacyPolicyUrl"];
const VERSION_FIELDS: [&str; 6] = [
    "description",
    "keywords",
    "promotionalText",
    "whatsNew",
    "marketingUrl",
    "supportUrl",
];
const PLAY_FIELDS: [&str; 3] = ["title", "shortDescription", "fullDescription"];
const PLAY_IMAGES: [&str; 2] = ["icon", "featureGraphic"];

/// The text fields and editable image types of a platform's listing. iOS has no editable images:
/// its store icon comes from the build, so a pull records it for display only.
pub fn schema(platform: &str) -> Option<(Vec<&'static str>, &'static [&'static str])> {
    match platform {
        "ios" => Some(([&INFO_FIELDS[..], &VERSION_FIELDS[..]].concat(), &[])),
        "android" => Some((PLAY_FIELDS.to_vec(), &PLAY_IMAGES)),
        _ => None,
    }
}

/// One locale as the store has it.
#[derive(Debug, PartialEq)]
struct Live {
    locale: String,
    fields: Map,
    images: Map,
}

pub struct ListingArgs {
    pub push: bool,
    pub platform: String,
    pub profile: String,
    pub project: PathBuf,
    /// Edited snapshots to push.
    pub ids: Vec<i64>,
}

pub fn run(a: ListingArgs) -> Result<()> {
    let api = if a.platform == "ios" {
        ASC_API
    } else {
        PLAY_API
    };
    run_with(&crate::home(), api, &a)
}

fn run_with(home: &Path, api: &str, a: &ListingArgs) -> Result<()> {
    let db = Db::open(&home.join("launchbay.db"))?;
    let job = std::env::var("LAUNCHBAY_JOB_ID")
        .ok()
        .and_then(|j| j.parse().ok());
    let project = a.project.to_string_lossy();
    let mut rows = Vec::new();
    for &id in &a.ids {
        let l = db
            .listing(id)?
            .with_context(|| format!("no listing snapshot {id}"))?;
        if l.project != project || l.platform != a.platform {
            bail!("snapshot {id} is for {} on {}", l.project, l.platform);
        }
        rows.push(l);
    }
    let profile = crate::build::load_section(&a.project, "submit", &a.profile)?;
    let p = &profile[&a.platform];
    let live = match a.platform.as_str() {
        "ios" => {
            let asc = Asc::connect(&a.project, p, api)?;
            if a.push {
                ios_push(&asc, &rows)?;
            }
            ios_pull(&asc, home)?
        }
        "android" => {
            let play = Play::connect(&a.project, p, api)?;
            if a.push {
                let base = |locale: &str| db.live_listing(&project, "android", locale);
                play_push(&play, p, home, &rows, base)?;
            }
            play_pull(&play, home)?
        }
        other => bail!("platform must be ios or android, not {other:?}"),
    };
    let source = if a.push { "pushed" } else { "pulled" };
    for l in &live {
        db.insert_listing(
            &project,
            &a.platform,
            &l.locale,
            source,
            &l.fields,
            &l.images,
            job,
            crate::daemon::now(),
        )?;
    }
    let locales: Vec<&str> = live.iter().map(|l| l.locale.as_str()).collect();
    println!(
        "\n==> Saved the {} listing for {}",
        a.platform,
        locales.join(", ")
    );
    Ok(())
}

// ---- blob store ----

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Stores bytes under their sha256 and returns it. Writing is skipped when the blob exists.
pub fn put_blob(home: &Path, bytes: &[u8]) -> Result<String> {
    let hash = hex(&Sha256::digest(bytes));
    let dir = home.join("blobs");
    let path = dir.join(&hash);
    if !path.exists() {
        fs::create_dir_all(&dir)?;
        // Write then rename, so a reader never sees half a blob.
        let tmp = dir.join(format!(".{hash}.{}", std::process::id()));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)?;
    }
    Ok(hash)
}

/// The blob's file, if `hash` is a sha256 and the blob exists.
pub fn blob_path(home: &Path, hash: &str) -> Option<PathBuf> {
    let valid = hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let path = home.join("blobs").join(hash);
    (valid && path.is_file()).then_some(path)
}

/// The image's media type from its first bytes; Play rejects uploads without the right one.
pub fn image_type(bytes: &[u8]) -> &'static str {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        _ => "application/octet-stream",
    }
}

fn download(url: &str) -> Result<Vec<u8>> {
    let mut res = agent()
        .get(url)
        .call()
        .with_context(|| format!("downloading {url}"))?;
    if !res.status().is_success() {
        bail!("downloading {url}: HTTP {}", res.status());
    }
    Ok(res.body_mut().with_config().limit(32 << 20).read_to_vec()?)
}

// ---- App Store Connect ----

fn ids(v: &Value) -> Vec<&Value> {
    v["data"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

fn attrs(v: &Value, keys: &[&str]) -> Map {
    keys.iter()
        .filter_map(|k| Some((k.to_string(), v["attributes"][k].as_str()?.to_string())))
        .collect()
}

/// The app info and App Store version a listing reads and writes: the ones being prepared if there
/// are, else the live ones.
fn asc_targets(asc: &Asc) -> Result<(String, String)> {
    let infos = asc.get(
        &format!("/v1/apps/{}/appInfos", asc.app),
        "listing app infos",
    )?;
    let state = |v: &Value, keys: &[&str]| {
        keys.iter()
            .find_map(|k| v["attributes"][k].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let infos = ids(&infos);
    let info = infos
        .iter()
        .find(|i| state(i, &["state", "appStoreState"]) != "READY_FOR_DISTRIBUTION")
        .or(infos.first())
        .and_then(|i| i["id"].as_str())
        .context("the app has no app info on App Store Connect")?
        .to_string();
    let versions = asc.get(
        &format!(
            "/v1/apps/{}/appStoreVersions?filter%5Bplatform%5D=IOS&limit=200",
            asc.app
        ),
        "listing App Store versions",
    )?;
    let versions = ids(&versions);
    let editable =
        |v: &&&Value| EDITABLE.contains(&state(v, &["appVersionState", "appStoreState"]).as_str());
    let version = versions
        .iter()
        .find(editable)
        .or(versions.first())
        .and_then(|v| v["id"].as_str())
        .context("the app has no App Store version yet; create one in App Store Connect")?
        .to_string();
    Ok((info, version))
}

fn asc_localizations(asc: &Asc, info: &str, version: &str) -> Result<(Value, Value)> {
    Ok((
        asc.get(
            &format!("/v1/appInfos/{info}/appInfoLocalizations?limit=200"),
            "listing app info localizations",
        )?,
        asc.get(
            &format!("/v1/appStoreVersions/{version}/appStoreVersionLocalizations?limit=200"),
            "listing version localizations",
        )?,
    ))
}

fn ios_pull(asc: &Asc, home: &Path) -> Result<Vec<Live>> {
    let (info, version) = asc_targets(asc)?;
    let (info_locs, version_locs) = asc_localizations(asc, &info, &version)?;
    let mut by_locale: BTreeMap<String, Map> = BTreeMap::new();
    for (locs, keys) in [
        (&info_locs, &INFO_FIELDS[..]),
        (&version_locs, &VERSION_FIELDS[..]),
    ] {
        for l in ids(locs) {
            if let Some(locale) = l["attributes"]["locale"].as_str() {
                by_locale
                    .entry(locale.into())
                    .or_default()
                    .extend(attrs(l, keys));
            }
        }
    }
    // The store icon is the newest build's; worth showing, not worth failing a pull over.
    let images: Map = match ios_icon(asc, home) {
        Ok(Some(hash)) => [("icon".to_string(), hash)].into(),
        Ok(None) => Map::new(),
        Err(e) => {
            println!("(skipping the store icon: {e:#})");
            Map::new()
        }
    };
    Ok(by_locale
        .into_iter()
        .map(|(locale, fields)| Live {
            locale,
            fields,
            images: images.clone(),
        })
        .collect())
}

/// The newest build's App Store icon, as a blob.
fn ios_icon(asc: &Asc, home: &Path) -> Result<Option<String>> {
    let builds = asc.get(
        &format!("/v1/builds?filter%5Bapp%5D={}&sort=-uploadedDate&limit=1&fields%5Bbuilds%5D=iconAssetToken", asc.app),
        "finding the newest build",
    )?;
    let Some(template) = builds["data"][0]["attributes"]["iconAssetToken"]["templateUrl"].as_str()
    else {
        return Ok(None);
    };
    let url = template
        .replace("{w}", "512")
        .replace("{h}", "512")
        .replace("{f}", "png");
    Ok(Some(put_blob(home, &download(&url)?)?))
}

/// Writes each snapshot's changed fields to its locale, creating the locale if the store lacks it.
fn ios_push(asc: &Asc, rows: &[Listing]) -> Result<()> {
    let (info, version) = asc_targets(asc)?;
    let (info_locs, version_locs) = asc_localizations(asc, &info, &version)?;
    for r in rows {
        let targets = [
            (
                &info_locs,
                &INFO_FIELDS[..],
                "appInfoLocalizations",
                "appInfo",
                "appInfos",
                &info,
            ),
            (
                &version_locs,
                &VERSION_FIELDS[..],
                "appStoreVersionLocalizations",
                "appStoreVersion",
                "appStoreVersions",
                &version,
            ),
        ];
        for (locs, keys, kind, parent, parent_kind, parent_id) in targets {
            let existing = ids(locs)
                .into_iter()
                .find(|l| l["attributes"]["locale"] == r.locale.as_str());
            let live = existing.map(|l| attrs(l, keys)).unwrap_or_default();
            // Only what changed: Apple refuses edits to fields locked in the current state.
            let changed: serde_json::Map<String, Value> = keys
                .iter()
                .filter_map(|k| {
                    let v = r.fields.get(*k)?;
                    (live.get(*k).map(String::as_str).unwrap_or("") != v)
                        .then(|| (k.to_string(), json!(v)))
                })
                .collect();
            if changed.is_empty() {
                continue;
            }
            let names: Vec<&String> = changed.keys().collect();
            println!("==> {} {kind}: {names:?}", r.locale);
            match existing.and_then(|l| l["id"].as_str()) {
                Some(id) => asc.patch(
                    &format!("/v1/{kind}/{id}"),
                    json!({ "data": { "type": kind, "id": id, "attributes": changed } }),
                    &format!("updating {kind} {}", r.locale),
                )?,
                None => {
                    let mut attributes = changed;
                    attributes.insert("locale".into(), json!(r.locale));
                    asc.post(
                        &format!("/v1/{kind}"),
                        json!({ "data": { "type": kind, "attributes": attributes,
                            "relationships": { parent: { "data": { "type": parent_kind, "id": parent_id } } } } }),
                        &format!("adding {kind} {}", r.locale),
                    )?
                }
            };
        }
    }
    Ok(())
}

// ---- Google Play ----

fn play_pull(play: &Play, home: &Path) -> Result<Vec<Live>> {
    let id = play.create_edit()?;
    let result = (|| {
        let listings = play.get(&id, "listings")?;
        let mut out = Vec::new();
        for l in listings["listings"].as_array().into_iter().flatten() {
            let locale = l["language"]
                .as_str()
                .context("Play returned a listing without a language")?;
            let fields = PLAY_FIELDS
                .iter()
                .filter_map(|k| Some((k.to_string(), l[k].as_str()?.to_string())))
                .collect();
            let mut images = Map::new();
            for kind in PLAY_IMAGES {
                let list = play.get(&id, &format!("listings/{locale}/{kind}"))?;
                if let Some(url) = list["images"][0]["url"].as_str() {
                    images.insert(kind.to_string(), put_blob(home, &download(url)?)?);
                }
            }
            out.push(Live {
                locale: locale.into(),
                fields,
                images,
            });
        }
        Ok(out)
    })();
    // A pull changes nothing; always drop its edit.
    play.delete_edit(&id);
    result
}

/// One edit for every snapshot: the listing text, then each image that differs from the last
/// pulled or pushed one, then a commit. A failure drops the edit, so nothing half-lands.
fn play_push(
    play: &Play,
    p: &Value,
    home: &Path,
    rows: &[Listing],
    base: impl Fn(&str) -> Result<Option<Listing>>,
) -> Result<()> {
    let id = play.create_edit()?;
    let send = |method: &str, url: &str, body: Option<(Vec<u8>, &str)>, what: &str| {
        let req = ureq::http::Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", &play.auth);
        let res = match body {
            Some((bytes, kind)) => play.http.run(req.header("Content-Type", kind).body(bytes)?),
            None => play.http.run(req.body(())?),
        };
        read(res, what)
    };
    let result = (|| {
        for r in rows {
            let lang = &r.locale;
            let url = format!("{}/{id}/listings/{lang}", play.edits);
            let mut body = json!({ "language": lang });
            for k in PLAY_FIELDS {
                body[k] = json!(r.fields.get(k).cloned().unwrap_or_default());
            }
            println!("==> {lang}: listing text");
            send(
                "PUT",
                &url,
                Some((body.to_string().into_bytes(), "application/json")),
                &format!("updating the {lang} listing"),
            )?;
            let before = base(lang)?.map(|l| l.images).unwrap_or_default();
            for (kind, hash) in &r.images {
                if !PLAY_IMAGES.contains(&kind.as_str()) || before.get(kind) == Some(hash) {
                    continue;
                }
                let path = blob_path(home, hash)
                    .with_context(|| format!("image {hash} is not in the blob store"))?;
                let bytes = fs::read(path)?;
                println!("==> {lang}: {kind}");
                send(
                    "DELETE",
                    &format!("{url}/{kind}"),
                    None,
                    &format!("clearing the {lang} {kind}"),
                )?;
                let upload = format!("{url}/{kind}?uploadType=media").replacen(
                    "/androidpublisher/",
                    "/upload/androidpublisher/",
                    1,
                );
                let kind_header = image_type(&bytes);
                send(
                    "POST",
                    &upload,
                    Some((bytes, kind_header)),
                    &format!("uploading the {lang} {kind}"),
                )?;
            }
        }
        play.commit(&id, p)
    })();
    if result.is_err() {
        play.delete_edit(&id);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::tests::{asc_fixture, fixture, tempdir};
    use axum::{Router, body::Bytes, extract::Request, http::StatusCode};
    use std::sync::{Arc, Mutex};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake";

    /// A fake App Store Connect + Play Edits API that records each call.
    fn fake() -> (String, Arc<Mutex<Vec<String>>>, tokio::runtime::Runtime) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (log, me) = (calls.clone(), base.clone());
        let app = Router::new().fallback(move |req: Request| {
            let (log, me) = (log.clone(), me.clone());
            async move {
                let (parts, body) = req.into_parts();
                let body: Bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let path = parts.uri.path_and_query().unwrap().to_string();
                let method = parts.method.to_string();
                log.lock().unwrap().push(format!("{method} {path}"));
                let ok = |v: Value| (StatusCode::OK, v.to_string().into_bytes());
                let edits = "/androidpublisher/v3/applications/com.example.app/edits";
                match (method.as_str(), path.as_str()) {
                    ("POST", "/token") => ok(json!({ "access_token": "tok" })),
                    ("POST", p) if p == edits => ok(json!({ "id": "e1" })),
                    ("GET", p) if p == format!("{edits}/e1/listings") => ok(json!({ "listings": [
                        { "language": "en-US", "title": "App", "shortDescription": "Short", "fullDescription": "Full" },
                    ] })),
                    ("GET", p) if p.ends_with("/listings/en-US/icon") => {
                        ok(json!({ "images": [{ "url": format!("{me}/img/icon.png") }] }))
                    }
                    ("GET", p) if p.ends_with("/listings/en-US/featureGraphic") => ok(json!({})),
                    ("GET", "/img/icon.png") => (StatusCode::OK, PNG.to_vec()),
                    ("PUT", p) if p.ends_with("/e1/listings/en-US") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["title"], "New title");
                        assert_eq!(v["fullDescription"], "Full");
                        ok(v)
                    }
                    ("POST", p) if p.starts_with("/upload/") && p.ends_with("/featureGraphic?uploadType=media") => {
                        assert_eq!(parts.headers["content-type"], "image/png");
                        assert_eq!(&body[..], b"\x89PNG\r\n\x1a\nnew");
                        ok(json!({}))
                    }
                    // App Store Connect
                    ("GET", "/v1/apps/123/appInfos") => ok(json!({ "data": [
                        { "id": "live", "attributes": { "state": "READY_FOR_DISTRIBUTION" } },
                        { "id": "next", "attributes": { "state": "PREPARE_FOR_SUBMISSION" } },
                    ] })),
                    ("GET", p) if p.starts_with("/v1/apps/123/appStoreVersions") => ok(json!({ "data": [
                        { "id": "v1", "attributes": { "appVersionState": "PREPARE_FOR_SUBMISSION" } },
                    ] })),
                    ("GET", p) if p.starts_with("/v1/appInfos/next/appInfoLocalizations") => ok(json!({ "data": [
                        { "id": "il1", "attributes": { "locale": "en-US", "name": "App", "subtitle": "Sub" } },
                    ] })),
                    ("GET", p) if p.starts_with("/v1/appStoreVersions/v1/appStoreVersionLocalizations") => ok(json!({ "data": [
                        { "id": "vl1", "attributes": { "locale": "en-US", "description": "Desc", "keywords": "a,b" } },
                    ] })),
                    ("GET", p) if p.starts_with("/v1/builds?") => ok(json!({ "data": [{ "attributes": {
                        "iconAssetToken": { "templateUrl": format!("{me}/img/{{w}}x{{h}}bb.{{f}}") } } }] })),
                    ("GET", "/img/512x512bb.png") => (StatusCode::OK, PNG.to_vec()),
                    ("GET", p) if p.starts_with("/v1/apps?") => ok(json!({ "data": [{ "id": "123" }] })),
                    ("PATCH", "/v1/appStoreVersionLocalizations/vl1") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["attributes"], json!({ "description": "New desc" }));
                        ok(v)
                    }
                    ("POST", "/v1/appInfoLocalizations") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["attributes"], json!({ "locale": "de-DE", "name": "App DE" }));
                        assert_eq!(v["data"]["relationships"]["appInfo"]["data"]["id"], "next");
                        ok(v)
                    }
                    _ => ok(json!({})),
                }
            }
        });
        rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, calls, rt)
    }

    fn eas(dir: &Path, platform: &str, p: &Value) {
        let eas = json!({ "submit": { "production": { platform: p } } });
        fs::write(dir.join("eas.json"), eas.to_string()).unwrap();
    }

    fn args(dir: &Path, platform: &str, push: bool, ids: Vec<i64>) -> ListingArgs {
        ListingArgs {
            push,
            platform: platform.into(),
            profile: "production".into(),
            project: dir.into(),
            ids,
        }
    }

    #[test]
    fn blob_store_dedupes_and_validates() {
        let home = tempdir::Dir::new();
        let a = put_blob(&home.0, PNG).unwrap();
        assert_eq!(put_blob(&home.0, PNG).unwrap(), a);
        assert!(blob_path(&home.0, &a).is_some());
        assert!(blob_path(&home.0, "../token").is_none());
        assert_eq!(image_type(PNG), "image/png");
    }

    #[test]
    fn play_pull_then_push_changes_only_what_changed() {
        let (base, calls, _rt) = fake();
        let (dir, _, p) = fixture(&base);
        eas(&dir.0, "android", &p);
        let home = tempdir::Dir::new();
        run_with(&home.0, &base, &args(&dir.0, "android", false, vec![])).unwrap();
        let db = Db::open(&home.0.join("launchbay.db")).unwrap();
        let project = dir.0.to_string_lossy();
        let pulled = db
            .live_listing(&project, "android", "en-US")
            .unwrap()
            .unwrap();
        assert_eq!(pulled.fields["title"], "App");
        assert_eq!(pulled.images["icon"], put_blob(&home.0, PNG).unwrap());
        assert!(
            calls.lock().unwrap().last().unwrap().starts_with("DELETE"),
            "a pull drops its edit"
        );

        // Edit the title and add a feature graphic; the unchanged icon isn't re-uploaded.
        let mut fields = pulled.fields.clone();
        fields.insert("title".into(), "New title".into());
        let mut images = pulled.images.clone();
        images.insert(
            "featureGraphic".into(),
            put_blob(&home.0, b"\x89PNG\r\n\x1a\nnew").unwrap(),
        );
        let edited = db
            .insert_listing(
                &project, "android", "en-US", "edited", &fields, &images, None, 1,
            )
            .unwrap();
        calls.lock().unwrap().clear();
        run_with(
            &home.0,
            &base,
            &args(&dir.0, "android", true, vec![edited.id]),
        )
        .unwrap();
        let calls = calls.lock().unwrap();
        let writes: Vec<&String> = calls
            .iter()
            .filter(|c| !c.starts_with("GET") && !c.contains("/token"))
            .collect();
        let e = "/androidpublisher/v3/applications/com.example.app/edits";
        assert_eq!(
            writes,
            vec![
                &format!("POST {e}"),
                &format!("PUT {e}/e1/listings/en-US"),
                &format!("DELETE {e}/e1/listings/en-US/featureGraphic"),
                &format!("POST /upload{e}/e1/listings/en-US/featureGraphic?uploadType=media"),
                &format!("POST {e}/e1:commit?changesNotSentForReview=true"),
                // the pull that records what landed
                &format!("POST {e}"),
                &format!("DELETE {e}/e1"),
            ]
        );
        assert_eq!(
            db.listings(&project, "android", 10).unwrap()[0].source,
            "pushed"
        );
    }

    #[test]
    fn ios_pull_merges_info_and_version_and_push_patches_or_creates() {
        let (base, calls, _rt) = fake();
        let (dir, p) = asc_fixture();
        eas(&dir.0, "ios", &p);
        let home = tempdir::Dir::new();
        run_with(&home.0, &base, &args(&dir.0, "ios", false, vec![])).unwrap();
        let db = Db::open(&home.0.join("launchbay.db")).unwrap();
        let project = dir.0.to_string_lossy();
        let live = db.live_listing(&project, "ios", "en-US").unwrap().unwrap();
        assert_eq!(live.fields["name"], "App");
        assert_eq!(live.fields["description"], "Desc");
        assert!(live.images.contains_key("icon"));

        let mut fields = live.fields.clone();
        fields.insert("description".into(), "New desc".into());
        let en = db
            .insert_listing(
                &project,
                "ios",
                "en-US",
                "edited",
                &fields,
                &Map::new(),
                None,
                1,
            )
            .unwrap();
        let de_fields: Map = [("name".to_string(), "App DE".to_string())].into();
        let de = db
            .insert_listing(
                &project,
                "ios",
                "de-DE",
                "edited",
                &de_fields,
                &Map::new(),
                None,
                1,
            )
            .unwrap();
        calls.lock().unwrap().clear();
        run_with(
            &home.0,
            &base,
            &args(&dir.0, "ios", true, vec![en.id, de.id]),
        )
        .unwrap();
        let calls = calls.lock().unwrap();
        let writes: Vec<&String> = calls.iter().filter(|c| !c.starts_with("GET")).collect();
        assert_eq!(
            writes,
            vec![
                "PATCH /v1/appStoreVersionLocalizations/vl1",
                "POST /v1/appInfoLocalizations"
            ]
        );
    }

    #[test]
    fn push_refuses_another_apps_snapshot() {
        let home = tempdir::Dir::new();
        let db = Db::open(&home.0.join("launchbay.db")).unwrap();
        let l = db
            .insert_listing(
                "/other",
                "ios",
                "en-US",
                "edited",
                &Map::new(),
                &Map::new(),
                None,
                1,
            )
            .unwrap();
        let err = run_with(
            &home.0,
            "http://127.0.0.1:1",
            &args(Path::new("/mine"), "ios", true, vec![l.id]),
        )
        .unwrap_err();
        assert!(err.to_string().contains("is for /other"), "{err}");
    }
}
