//! Keeps the docs' Settings page honest: every profile field, credentials.json field and
//! LAUNCHBAY_* variable the code reads has to be listed there.
use std::{collections::BTreeSet, fs, path::Path};

/// Files whose `p[..]`, `raw[..]` and `submit[..]` are build or submit profiles.
const PROFILE_FILES: [&str; 3] = ["build.rs", "submit.rs", "listing.rs"];
/// Set by the daemon for its own jobs (or for a tool it runs), not by users.
const INTERNAL_ENV: [&str; 4] = [
    "LAUNCHBAY_JOB_ID",
    "LAUNCHBAY_TEST_SHARED_BUILD",
    // Hands keytool a new keystore's password without putting it on the command line.
    "LAUNCHBAY_KEYSTORE_PW",
    // An opt-in test against the real EAS (android_keys.rs).
    "LAUNCHBAY_TEST_EAS_APP",
];

/// The leaf key of each `p["a"]["b"]`-style read (`b`), skipping the `ios`/`android` tables.
fn profile_reads(src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for var in ["p[", "raw[", "submit["] {
        for (i, _) in src.match_indices(var) {
            let before = src[..i].chars().last();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let mut rest = &src[i + var.len() - 1..];
            let mut leaf = None;
            // A chain of ["key"] or [ident] subscripts.
            while let Some(inner) = rest.strip_prefix('[') {
                let Some(end) = inner.find(']') else { break };
                let key = &inner[..end];
                leaf = key
                    .strip_prefix('"')
                    .and_then(|k| k.strip_suffix('"'))
                    .or(leaf);
                rest = &inner[end + 1..];
            }
            if let Some(k) = leaf.filter(|k| !["ios", "android"].contains(k)) {
                out.insert(k.to_string());
            }
        }
    }
    out
}

/// The credentials.json keystore fields: the `field("..")` reads in the function that looks up
/// `["keystore"]` (other functions use `field` for other files).
fn keystore_reads(src: &str) -> BTreeSet<String> {
    let Some(start) = src.find("[\"keystore\"]") else {
        return BTreeSet::new();
    };
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
    body.match_indices("field(\"")
        .filter_map(|(i, m)| body[i + m.len()..].split('"').next())
        .map(String::from)
        .collect()
}

/// Every whole `"LAUNCHBAY_..."` name in `src` (a prefix ending in `_` is not one).
fn env_reads(src: &str) -> BTreeSet<String> {
    src.match_indices("\"LAUNCHBAY_")
        .filter_map(|(i, _)| src[i + 1..].split('"').next())
        .filter(|n| n.chars().all(|c| c.is_ascii_uppercase() || c == '_') && !n.ends_with('_'))
        .map(String::from)
        .collect()
}

/// Listed on the page: in backticks, as a dotted path's last part, or as a JSON key.
fn documented(page: &str, name: &str) -> bool {
    [
        format!("`{name}`"),
        format!(".{name}`"),
        format!("\"{name}\""),
    ]
    .iter()
    .any(|form| page.contains(form.as_str()))
}

#[test]
fn the_settings_page_lists_every_setting_the_code_reads() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let page = fs::read_to_string(root.join("website/content/docs/settings.mdx")).unwrap();
    let read = |f: &str| fs::read_to_string(root.join("src").join(f)).unwrap();
    let mut missing = BTreeSet::new();
    for file in PROFILE_FILES {
        let src = read(file);
        for name in profile_reads(&src).into_iter().chain(keystore_reads(&src)) {
            if !documented(&page, &name) {
                missing.insert(format!("{name} (src/{file})"));
            }
        }
    }
    for entry in fs::read_dir(root.join("src")).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().to_string();
        if !file.ends_with(".rs") || file == "settings_doc.rs" {
            continue;
        }
        for name in env_reads(&fs::read_to_string(&path).unwrap()) {
            if !INTERNAL_ENV.contains(&name.as_str()) && !documented(&page, &name) {
                missing.insert(format!("{name} (src/{file})"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "website/content/docs/settings.mdx doesn't list: {missing:#?}"
    );
}

#[test]
fn the_scanner_finds_reads_and_skips_lookalikes() {
    let src = r#"let a = p["ios"]["scheme"]; let b = raw[platform]["autoIncrement"]; let c = &p["ios"];
        let d = tmp["nope"]; let e = j["keystore"]; let f2 = field("keyAlias");
}
fn other() { let t = field("team"); let f = "LAUNCHBAY_PORT"; let g = "LAUNCHBAY_";"#;
    assert_eq!(
        profile_reads(src),
        BTreeSet::from(["scheme".to_string(), "autoIncrement".to_string()])
    );
    assert_eq!(
        keystore_reads(src),
        BTreeSet::from(["keyAlias".to_string()])
    );
    assert_eq!(
        env_reads(src),
        BTreeSet::from(["LAUNCHBAY_PORT".to_string()])
    );
    assert!(documented("| `ios.scheme` |", "scheme"));
    assert!(!documented("schemes everywhere", "scheme"));
}
