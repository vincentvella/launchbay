//! Store listings: the text and images on an app's store page. A pull saves what the store has as
//! one snapshot per locale; a push sends edited snapshots back, then pulls again so the history
//! records what the store took. Images live once each in `<home>/blobs/<sha256>`.
//! The daemon runs this as `launchbay run-listing`, like builds and submits.
use crate::db::{Db, Listing};
use crate::submit::{ASC_API, Asc, EDITABLE, PLAY_API, Play, agent, max_code, read};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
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
/// Not on the listing but on the newest release of the submit profile's track, per language.
const RELEASE_NOTES: &str = "releaseNotes";
const PLAY_IMAGES: [&str; 2] = ["icon", "featureGraphic"];
/// Up to 8 each, stored as `phoneScreenshots.1` .. `phoneScreenshots.8` in order.
const PLAY_SCREENSHOTS: [&str; 3] = [
    "phoneScreenshots",
    "sevenInchScreenshots",
    "tenInchScreenshots",
];
const MAX_SCREENSHOTS: usize = 8;
/// App Store screenshot sets launchbay edits (iPhone 6.9", 6.5", iPad 13"), up to 10 each, stored
/// like Play's: `APP_IPHONE_67.1` .. `.10`. Other display types are left as they are.
const ASC_SCREENSHOTS: [&str; 3] = ["APP_IPHONE_67", "APP_IPHONE_65", "APP_IPAD_PRO_3GEN_129"];
const MAX_ASC_SCREENSHOTS: usize = 10;

fn screenshot_sets(platform: &str) -> (&'static [&'static str], usize) {
    match platform {
        "android" => (&PLAY_SCREENSHOTS, MAX_SCREENSHOTS),
        "ios" => (&ASC_SCREENSHOTS, MAX_ASC_SCREENSHOTS),
        _ => (&[], 0),
    }
}

/// The text fields of a platform's listing, or None for an unknown platform.
pub fn fields(platform: &str) -> Option<Vec<&'static str>> {
    match platform {
        "ios" => Some([&INFO_FIELDS[..], &VERSION_FIELDS[..]].concat()),
        "android" => Some([&PLAY_FIELDS[..], &[RELEASE_NOTES]].concat()),
        _ => None,
    }
}

/// Whether a push can send this image key: Play's icon and feature graphic, and either store's
/// numbered screenshots. The iOS icon comes from the build, so a pull records it for display only.
pub fn editable_image(platform: &str, key: &str) -> bool {
    if platform == "android" && PLAY_IMAGES.contains(&key) {
        return true;
    }
    let (sets, max) = screenshot_sets(platform);
    key.split_once('.').is_some_and(|(kind, n)| {
        sets.contains(&kind)
            && n.parse::<usize>().is_ok_and(|n| (1..=max).contains(&n))
            && !n.starts_with('0')
    })
}

/// An image key's type: `phoneScreenshots.2` is one of the `phoneScreenshots`.
fn image_kind(key: &str) -> &str {
    key.split_once('.').map_or(key, |(kind, _)| kind)
}

/// The hashes of each image type, in order (`.2` before `.10`).
fn by_kind(images: &Map) -> BTreeMap<&str, Vec<&str>> {
    let mut keyed: Vec<(&str, usize, &str)> = images
        .iter()
        .map(|(key, hash)| {
            let n = key.split_once('.').and_then(|(_, n)| n.parse().ok());
            (image_kind(key), n.unwrap_or(0), hash.as_str())
        })
        .collect();
    keyed.sort();
    let mut out: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (kind, _, hash) in keyed {
        out.entry(kind).or_default().push(hash);
    }
    out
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
            let known = if a.push {
                let base = |locale: &str| db.live_listing(&project, "ios", locale);
                ios_push(&asc, home, &rows, base)?
            } else {
                HashMap::new()
            };
            ios_pull(&asc, home, &known)?
        }
        "android" => {
            let play = Play::connect(&a.project, p, api)?;
            if a.push {
                let base = |locale: &str| db.live_listing(&project, "android", locale);
                play_push(&play, p, home, &rows, base)?;
            }
            play_pull(&play, p, home)?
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

pub(crate) fn hex(bytes: &[u8]) -> String {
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

/// A version localization's screenshot sets launchbay edits: display type -> (set id, screenshots
/// in store order).
fn asc_sets(asc: &Asc, loc: &str) -> Result<BTreeMap<String, (String, Vec<Value>)>> {
    let sets = asc.get(
        &format!("/v1/appStoreVersionLocalizations/{loc}/appScreenshotSets?limit=50"),
        "listing screenshot sets",
    )?;
    let mut out = BTreeMap::new();
    for set in ids(&sets) {
        let (Some(id), Some(kind)) = (
            set["id"].as_str(),
            set["attributes"]["screenshotDisplayType"].as_str(),
        ) else {
            continue;
        };
        if !ASC_SCREENSHOTS.contains(&kind) {
            println!("(leaving the {kind} screenshots alone: launchbay edits {ASC_SCREENSHOTS:?})");
            continue;
        }
        let shots = asc.get(
            &format!("/v1/appScreenshotSets/{id}/appScreenshots?limit=50"),
            "listing screenshots",
        )?;
        let shots = ids(&shots).into_iter().cloned().collect();
        out.insert(kind.to_string(), (id.to_string(), shots));
    }
    Ok(out)
}

/// A screenshot as a blob: the one just uploaded if we know it (Apple may still be processing
/// it), else Apple's rendering at full size.
fn asc_shot(shot: &Value, home: &Path, known: &HashMap<String, String>) -> Result<Option<String>> {
    if let Some(hash) = shot["id"].as_str().and_then(|id| known.get(id)) {
        return Ok(Some(hash.clone()));
    }
    let asset = &shot["attributes"]["imageAsset"];
    let (Some(template), Some(w), Some(h)) = (
        asset["templateUrl"].as_str(),
        asset["width"].as_u64(),
        asset["height"].as_u64(),
    ) else {
        return Ok(None);
    };
    let url = template
        .replace("{w}", &w.to_string())
        .replace("{h}", &h.to_string())
        .replace("{f}", "png");
    Ok(Some(put_blob(home, &download(&url)?)?))
}

/// `known`: screenshot id -> blob hash of what a push just uploaded.
fn ios_pull(asc: &Asc, home: &Path, known: &HashMap<String, String>) -> Result<Vec<Live>> {
    let (info, version) = asc_targets(asc)?;
    let (info_locs, version_locs) = asc_localizations(asc, &info, &version)?;
    let mut shots: BTreeMap<String, Map> = BTreeMap::new();
    for l in ids(&version_locs) {
        let (Some(id), Some(locale)) = (l["id"].as_str(), l["attributes"]["locale"].as_str())
        else {
            continue;
        };
        let images = shots.entry(locale.into()).or_default();
        for (kind, (_, list)) in asc_sets(asc, id)? {
            let mut n = 0;
            for shot in &list {
                if let Some(hash) = asc_shot(shot, home, known)? {
                    n += 1;
                    images.insert(format!("{kind}.{n}"), hash);
                }
            }
        }
    }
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
        .map(|(locale, fields)| {
            let mut images = images.clone();
            images.extend(shots.remove(&locale).unwrap_or_default());
            Live {
                locale,
                fields,
                images,
            }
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

/// Writes each snapshot's changed fields to its locale, creating the locale if the store lacks it,
/// then its changed screenshot sets. Returns the ids of uploaded screenshots with their hashes.
fn ios_push(
    asc: &Asc,
    home: &Path,
    rows: &[Listing],
    base: impl Fn(&str) -> Result<Option<Listing>>,
) -> Result<HashMap<String, String>> {
    let (info, version) = asc_targets(asc)?;
    let (info_locs, version_locs) = asc_localizations(asc, &info, &version)?;
    let mut known = HashMap::new();
    for r in rows {
        let mut version_loc = ids(&version_locs)
            .into_iter()
            .find(|l| l["attributes"]["locale"] == r.locale.as_str())
            .and_then(|l| l["id"].as_str())
            .map(String::from);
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
                    let created = asc.post(
                        &format!("/v1/{kind}"),
                        json!({ "data": { "type": kind, "attributes": attributes,
                            "relationships": { parent: { "data": { "type": parent_kind, "id": parent_id } } } } }),
                        &format!("adding {kind} {}", r.locale),
                    )?;
                    if kind == "appStoreVersionLocalizations" {
                        version_loc = created["data"]["id"].as_str().map(String::from);
                    }
                    created
                }
            };
        }
        let before = base(&r.locale)?.map(|l| l.images).unwrap_or_default();
        let (old, new) = (by_kind(&before), by_kind(&r.images));
        let changed: Vec<&str> = ASC_SCREENSHOTS
            .into_iter()
            .filter(|k| old.get(k) != new.get(k))
            .collect();
        if changed.is_empty() {
            continue;
        }
        let loc = match version_loc {
            Some(id) => id,
            None => asc
                .post(
                    "/v1/appStoreVersionLocalizations",
                    json!({ "data": { "type": "appStoreVersionLocalizations",
                        "attributes": { "locale": r.locale },
                        "relationships": { "appStoreVersion": { "data": { "type": "appStoreVersions", "id": version } } } } }),
                    &format!("adding appStoreVersionLocalizations {}", r.locale),
                )?["data"]["id"]
                .as_str()
                .context("App Store Connect returned a localization without an id")?
                .to_string(),
        };
        let mut live = asc_sets(asc, &loc)?;
        for kind in changed {
            let empty = Vec::new();
            let (old, new) = (
                old.get(kind).unwrap_or(&empty),
                new.get(kind).unwrap_or(&empty),
            );
            let (set, shots) = live.remove(kind).unzip();
            let shots = shots.unwrap_or_default();
            let mut live_ids: Vec<Option<&str>> = shots.iter().map(|s| s["id"].as_str()).collect();
            if live_ids.len() != old.len() {
                bail!(
                    "the store's {kind} screenshots for {} changed since the last pull; pull, then edit again",
                    r.locale
                );
            }
            println!("==> {} {kind}: {} screenshots", r.locale, new.len());
            let set = match set {
                Some(id) => id,
                None => asc
                    .post(
                        "/v1/appScreenshotSets",
                        json!({ "data": { "type": "appScreenshotSets",
                            "attributes": { "screenshotDisplayType": kind },
                            "relationships": { "appStoreVersionLocalization": { "data": { "type": "appStoreVersionLocalizations", "id": loc } } } } }),
                        &format!("adding the {} {kind} set", r.locale),
                    )?["data"]["id"]
                    .as_str()
                    .context("App Store Connect returned a screenshot set without an id")?
                    .to_string(),
            };
            // Keep what the store already has (matched by the hash pulled for it), upload the rest.
            let mut order = Vec::new();
            for (n, hash) in new.iter().enumerate() {
                let reused = old
                    .iter()
                    .zip(live_ids.iter_mut())
                    .find(|(h, id)| *h == hash && id.is_some())
                    .and_then(|(_, id)| id.take());
                let id = match reused {
                    Some(id) => id.to_string(),
                    None => {
                        let id = asc_upload(asc, home, &set, hash, &format!("{kind}-{}", n + 1))?;
                        known.insert(id.clone(), hash.to_string());
                        id
                    }
                };
                order.push(id);
            }
            for id in live_ids.into_iter().flatten() {
                asc.delete(&format!("/v1/appScreenshots/{id}"), "removing a screenshot")?;
            }
            if order.is_empty() {
                asc.delete(
                    &format!("/v1/appScreenshotSets/{set}"),
                    "removing an emptied set",
                )?;
            } else {
                let data: Vec<Value> = order
                    .iter()
                    .map(|id| json!({ "type": "appScreenshots", "id": id }))
                    .collect();
                asc.patch(
                    &format!("/v1/appScreenshotSets/{set}/relationships/appScreenshots"),
                    json!({ "data": data }),
                    "ordering screenshots",
                )?;
            }
        }
    }
    Ok(known)
}

/// Uploads one screenshot into a set: reserve it, send the bytes as Apple's upload operations
/// say, then mark it uploaded with its MD5. Returns the screenshot's id.
fn asc_upload(asc: &Asc, home: &Path, set: &str, hash: &str, name: &str) -> Result<String> {
    use md5::Digest as _;
    let path =
        blob_path(home, hash).with_context(|| format!("image {hash} is not in the blob store"))?;
    let bytes = fs::read(path)?;
    let ext = if image_type(&bytes) == "image/png" {
        "png"
    } else {
        "jpg"
    };
    let reserved = asc.post(
        "/v1/appScreenshots",
        json!({ "data": { "type": "appScreenshots",
            "attributes": { "fileName": format!("{name}.{ext}"), "fileSize": bytes.len() },
            "relationships": { "appScreenshotSet": { "data": { "type": "appScreenshotSets", "id": set } } } } }),
        "reserving a screenshot",
    )?;
    let id = reserved["data"]["id"]
        .as_str()
        .context("App Store Connect returned a screenshot without an id")?
        .to_string();
    for op in reserved["data"]["attributes"]["uploadOperations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let offset = op["offset"].as_u64().unwrap_or(0) as usize;
        let length = op["length"].as_u64().unwrap_or(bytes.len() as u64) as usize;
        let part = bytes
            .get(offset..offset + length)
            .context("an upload operation is outside the file")?;
        let mut req = ureq::http::Request::builder()
            .method(op["method"].as_str().unwrap_or("PUT"))
            .uri(
                op["url"]
                    .as_str()
                    .context("an upload operation has no url")?,
            );
        for h in op["requestHeaders"].as_array().into_iter().flatten() {
            if let (Some(k), Some(v)) = (h["name"].as_str(), h["value"].as_str()) {
                req = req.header(k, v);
            }
        }
        let res = asc.http.run(req.body(part.to_vec())?);
        read(res, "uploading a screenshot")?;
    }
    let md5 = hex(&md5::Md5::digest(&bytes));
    asc.patch(
        &format!("/v1/appScreenshots/{id}"),
        json!({ "data": { "type": "appScreenshots", "id": id,
            "attributes": { "uploaded": true, "sourceFileChecksum": md5 } } }),
        "committing a screenshot",
    )?;
    Ok(id)
}

// ---- Google Play ----

/// The submit profile's track and its newest release (by version code), if it has one.
fn newest_release(play: &Play, id: &str, p: &Value) -> Result<(String, Value, Option<usize>)> {
    let track = p["track"].as_str().unwrap_or("internal").to_string();
    let t = play.get(id, &format!("tracks/{track}"))?;
    let newest = t["releases"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .max_by_key(|(_, r)| max_code(r))
        .map(|(i, _)| i);
    Ok((track, t, newest))
}

fn play_pull(play: &Play, p: &Value, home: &Path) -> Result<Vec<Live>> {
    let id = play.create_edit()?;
    let result = (|| {
        let (_, track, newest) = newest_release(play, &id, p)?;
        let notes: Map = newest
            .map(|i| &track["releases"][i]["releaseNotes"])
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|n| Some((n["language"].as_str()?.into(), n["text"].as_str()?.into())))
            .collect();
        let listings = play.get(&id, "listings")?;
        let mut out = Vec::new();
        for l in listings["listings"].as_array().into_iter().flatten() {
            let locale = l["language"]
                .as_str()
                .context("Play returned a listing without a language")?;
            let mut fields: Map = PLAY_FIELDS
                .iter()
                .filter_map(|k| Some((k.to_string(), l[k].as_str()?.to_string())))
                .collect();
            // shortcut: notes in a language with no listing aren't shown; add the listing first.
            if let Some(text) = notes.get(locale) {
                fields.insert(RELEASE_NOTES.into(), text.clone());
            }
            let mut images = Map::new();
            for kind in PLAY_IMAGES {
                let list = play.get(&id, &format!("listings/{locale}/{kind}"))?;
                if let Some(url) = list["images"][0]["url"].as_str() {
                    images.insert(kind.to_string(), put_blob(home, &download(url)?)?);
                }
            }
            for kind in PLAY_SCREENSHOTS {
                let list = play.get(&id, &format!("listings/{locale}/{kind}"))?;
                let urls = list["images"].as_array().into_iter().flatten();
                for (n, url) in urls.filter_map(|i| i["url"].as_str()).enumerate() {
                    let hash = put_blob(home, &download(url)?)?;
                    images.insert(format!("{kind}.{}", n + 1), hash);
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

/// One edit for every snapshot: the listing text, then each image type that differs from the last
/// pulled or pushed one (a changed screenshot set is replaced whole, in order), then the release
/// notes if any changed, then a commit. A failure drops the edit, so nothing half-lands.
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
        let mut notes: Vec<(&str, &str)> = Vec::new();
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
            let before = base(lang)?;
            let text = r.fields.get(RELEASE_NOTES).map_or("", String::as_str);
            let was = before
                .as_ref()
                .and_then(|l| l.fields.get(RELEASE_NOTES))
                .map_or("", String::as_str);
            if text != was {
                notes.push((lang, text));
            }
            let before = before.map(|l| l.images).unwrap_or_default();
            let (old, new) = (by_kind(&before), by_kind(&r.images));
            for kind in PLAY_IMAGES.iter().chain(&PLAY_SCREENSHOTS) {
                let hashes = new.get(kind).cloned().unwrap_or_default();
                let screenshots = PLAY_SCREENSHOTS.contains(kind);
                // The icon and feature graphic can't be removed, only replaced.
                if old.get(kind).cloned().unwrap_or_default() == hashes
                    || (hashes.is_empty() && !screenshots)
                {
                    continue;
                }
                println!("==> {lang}: {kind}");
                // Deletes every image of the type, so a screenshot set lands in the new order.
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
                for hash in hashes {
                    let path = blob_path(home, hash)
                        .with_context(|| format!("image {hash} is not in the blob store"))?;
                    let bytes = fs::read(path)?;
                    let kind_header = image_type(&bytes);
                    send(
                        "POST",
                        &upload,
                        Some((bytes, kind_header)),
                        &format!("uploading the {lang} {kind}"),
                    )?;
                }
            }
        }
        if !notes.is_empty() {
            let (track, mut t, newest) = newest_release(play, &id, p)?;
            let i = newest.with_context(|| {
                format!("track {track:?} has no release to put release notes on")
            })?;
            let release = &mut t["releases"][i];
            let mut all: Vec<Value> = release["releaseNotes"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for (lang, text) in &notes {
                all.retain(|n| n["language"] != *lang);
                if !text.is_empty() {
                    all.push(json!({ "language": lang, "text": text }));
                }
            }
            release["releaseNotes"] = json!(all);
            println!(
                "==> release notes for version code {} on {track}",
                max_code(release)
            );
            send(
                "PUT",
                &format!("{}/{id}/tracks/{track}", play.edits),
                Some((t.to_string().into_bytes(), "application/json")),
                &format!("updating the release notes on {track}"),
            )?;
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
                    ("GET", p) if p.ends_with("/listings/en-US/phoneScreenshots") => ok(json!({ "images": [
                        { "url": format!("{me}/img/s1.png") }, { "url": format!("{me}/img/s2.png") },
                    ] })),
                    ("GET", "/img/icon.png") => (StatusCode::OK, PNG.to_vec()),
                    ("GET", "/img/s1.png") => (StatusCode::OK, b"\x89PNG\r\n\x1a\ns1".to_vec()),
                    ("GET", "/img/s2.png") => (StatusCode::OK, b"\x89PNG\r\n\x1a\ns2".to_vec()),
                    ("GET", p) if p.ends_with("/e1/tracks/beta") => ok(json!({ "track": "beta", "releases": [
                        { "versionCodes": ["7"], "status": "completed", "releaseNotes": [
                            { "language": "en-US", "text": "Fixes" }, { "language": "de-DE", "text": "Korrekturen" },
                        ] },
                        { "versionCodes": ["6"], "status": "completed" },
                    ] })),
                    ("PUT", p) if p.ends_with("/e1/tracks/beta") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["releases"][0]["releaseNotes"], json!([
                            { "language": "de-DE", "text": "Korrekturen" },
                            { "language": "en-US", "text": "New notes" },
                        ]));
                        assert_eq!(v["releases"][1], json!({ "versionCodes": ["6"], "status": "completed" }));
                        ok(v)
                    }
                    ("POST", p) if p.starts_with("/upload/") && p.ends_with("/phoneScreenshots?uploadType=media") => {
                        assert_eq!(&body[..], b"\x89PNG\r\n\x1a\ns2", "only the kept screenshot is re-sent");
                        ok(json!({}))
                    }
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
                    ("GET", p) if p.starts_with("/v1/appStoreVersionLocalizations/vl1/appScreenshotSets") => ok(json!({ "data": [
                        { "id": "set67", "attributes": { "screenshotDisplayType": "APP_IPHONE_67" } },
                        { "id": "setw", "attributes": { "screenshotDisplayType": "APP_WATCH_ULTRA" } },
                    ] })),
                    ("GET", p) if p.starts_with("/v1/appScreenshotSets/set67/appScreenshots") => ok(json!({ "data": [
                        { "id": "sA", "attributes": { "imageAsset": { "templateUrl": format!("{me}/img/{{w}}x{{h}}A.{{f}}"), "width": 1290, "height": 2796 } } },
                        { "id": "sB", "attributes": { "imageAsset": { "templateUrl": format!("{me}/img/{{w}}x{{h}}B.{{f}}"), "width": 1290, "height": 2796 } } },
                    ] })),
                    ("GET", "/img/1290x2796A.png") => (StatusCode::OK, b"\x89PNG\r\n\x1a\nA".to_vec()),
                    ("GET", "/img/1290x2796B.png") => (StatusCode::OK, b"\x89PNG\r\n\x1a\nB".to_vec()),
                    ("POST", "/v1/appScreenshotSets") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["attributes"]["screenshotDisplayType"], "APP_IPAD_PRO_3GEN_129");
                        assert_eq!(v["data"]["relationships"]["appStoreVersionLocalization"]["data"]["id"], "vl1");
                        ok(json!({ "data": { "id": "setpad" } }))
                    }
                    ("POST", "/v1/appScreenshots") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        let name = v["data"]["attributes"]["fileName"].as_str().unwrap().to_string();
                        let size = v["data"]["attributes"]["fileSize"].as_u64().unwrap();
                        ok(json!({ "data": { "id": name, "attributes": { "uploadOperations": [{
                            "method": "PUT", "url": format!("{me}/upload/{name}"), "offset": 0, "length": size,
                            "requestHeaders": [{ "name": "Content-Type", "value": "image/png" }],
                        }] } } }))
                    }
                    ("PUT", p) if p.starts_with("/upload/") => {
                        assert_eq!(parts.headers["content-type"], "image/png");
                        assert!(&body[..] == b"\x89PNG\r\n\x1a\nC" || &body[..] == b"\x89PNG\r\n\x1a\nA");
                        ok(json!({}))
                    }
                    ("PATCH", p) if p.starts_with("/v1/appScreenshots/") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(v["data"]["attributes"]["uploaded"], true);
                        assert_eq!(v["data"]["attributes"]["sourceFileChecksum"].as_str().unwrap().len(), 32);
                        ok(v)
                    }
                    ("PATCH", "/v1/appScreenshotSets/set67/relationships/appScreenshots") => {
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        let order: Vec<&str> = v["data"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
                        assert_eq!(order, ["sB", "APP_IPHONE_67-2.png"], "kept sB first, then the new upload");
                        ok(json!({}))
                    }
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
    fn screenshot_keys_are_numbered_one_to_eight() {
        for ok in [
            "icon",
            "featureGraphic",
            "phoneScreenshots.1",
            "tenInchScreenshots.8",
        ] {
            assert!(editable_image("android", ok), "{ok}");
        }
        for bad in [
            "phoneScreenshots",
            "phoneScreenshots.0",
            "phoneScreenshots.9",
            "phoneScreenshots.01",
            "tvBanner",
        ] {
            assert!(!editable_image("android", bad), "{bad}");
        }
        assert!(!editable_image("ios", "icon"));
        assert!(editable_image("ios", "APP_IPHONE_67.10"));
        assert!(
            !editable_image("ios", "APP_IPHONE_67.11")
                && !editable_image("android", "APP_IPHONE_67.1")
        );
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
        assert_eq!(
            pulled.fields["releaseNotes"], "Fixes",
            "from the newest release on the track"
        );
        assert_eq!(pulled.images["icon"], put_blob(&home.0, PNG).unwrap());
        let s2 = put_blob(&home.0, b"\x89PNG\r\n\x1a\ns2").unwrap();
        assert_eq!(pulled.images["phoneScreenshots.2"], s2);
        assert!(pulled.images.contains_key("phoneScreenshots.1"));
        assert!(
            calls.lock().unwrap().last().unwrap().starts_with("DELETE"),
            "a pull drops its edit"
        );

        // Edit the title and notes, add a feature graphic and a tablet screenshot, drop the first
        // phone screenshot; the unchanged icon isn't re-uploaded.
        let mut fields = pulled.fields.clone();
        fields.insert("title".into(), "New title".into());
        fields.insert("releaseNotes".into(), "New notes".into());
        let mut images = pulled.images.clone();
        images.insert(
            "featureGraphic".into(),
            put_blob(&home.0, b"\x89PNG\r\n\x1a\nnew").unwrap(),
        );
        images.remove("phoneScreenshots.2");
        images.insert("phoneScreenshots.1".into(), s2.clone());
        images.insert("tenInchScreenshots.1".into(), s2);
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
                &format!("DELETE {e}/e1/listings/en-US/phoneScreenshots"),
                &format!("POST /upload{e}/e1/listings/en-US/phoneScreenshots?uploadType=media"),
                &format!("DELETE {e}/e1/listings/en-US/tenInchScreenshots"),
                &format!("POST /upload{e}/e1/listings/en-US/tenInchScreenshots?uploadType=media"),
                &format!("PUT {e}/e1/tracks/beta"),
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
                &live.images,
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
    fn ios_screenshots_keep_reused_upload_new_and_delete_dropped() {
        let (base, calls, _rt) = fake();
        let (dir, p) = asc_fixture();
        eas(&dir.0, "ios", &p);
        let home = tempdir::Dir::new();
        run_with(&home.0, &base, &args(&dir.0, "ios", false, vec![])).unwrap();
        let db = Db::open(&home.0.join("launchbay.db")).unwrap();
        let project = dir.0.to_string_lossy();
        let live = db.live_listing(&project, "ios", "en-US").unwrap().unwrap();
        let a = put_blob(&home.0, b"\x89PNG\r\n\x1a\nA").unwrap();
        let b = put_blob(&home.0, b"\x89PNG\r\n\x1a\nB").unwrap();
        assert_eq!(live.images["APP_IPHONE_67.1"], a);
        assert_eq!(live.images["APP_IPHONE_67.2"], b);
        assert!(
            !live.images.keys().any(|k| k.starts_with("APP_WATCH")),
            "other display types are left alone"
        );

        // Drop A, keep B first, add C; start an iPad set with A.
        let c = put_blob(&home.0, b"\x89PNG\r\n\x1a\nC").unwrap();
        let mut images = live.images.clone();
        images.insert("APP_IPHONE_67.1".into(), b);
        images.insert("APP_IPHONE_67.2".into(), c);
        images.insert("APP_IPAD_PRO_3GEN_129.1".into(), a);
        let en = db
            .insert_listing(
                &project,
                "ios",
                "en-US",
                "edited",
                &live.fields,
                &images,
                None,
                1,
            )
            .unwrap();
        calls.lock().unwrap().clear();
        run_with(&home.0, &base, &args(&dir.0, "ios", true, vec![en.id])).unwrap();
        let calls = calls.lock().unwrap();
        let writes: Vec<&String> = calls.iter().filter(|c| !c.starts_with("GET")).collect();
        assert_eq!(
            writes,
            vec![
                "POST /v1/appScreenshots",
                "PUT /upload/APP_IPHONE_67-2.png",
                "PATCH /v1/appScreenshots/APP_IPHONE_67-2.png",
                "DELETE /v1/appScreenshots/sA",
                "PATCH /v1/appScreenshotSets/set67/relationships/appScreenshots",
                "POST /v1/appScreenshotSets",
                "POST /v1/appScreenshots",
                "PUT /upload/APP_IPAD_PRO_3GEN_129-1.png",
                "PATCH /v1/appScreenshots/APP_IPAD_PRO_3GEN_129-1.png",
                "PATCH /v1/appScreenshotSets/setpad/relationships/appScreenshots",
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
