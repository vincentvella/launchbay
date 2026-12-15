//! `launchbay secret`: build secrets kept out of git. Each value lives in the login keychain
//! (service `launchbay`, account `<app dir>#<NAME>`); builds of that app get them as environment
//! variables. Only the names are written to disk, in `~/.launchbay/secrets.json`, so `ls` and
//! builds know what to ask the keychain for.
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    fs,
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const SERVICE: &str = "launchbay";

type Index = BTreeMap<String, Vec<String>>;

fn index_path(home: &Path) -> PathBuf {
    home.join("secrets.json")
}

fn read_index(home: &Path) -> Index {
    fs::read(index_path(home))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_index(home: &Path, index: &Index) -> Result<()> {
    fs::create_dir_all(home)?;
    let tmp = index_path(home).with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(index)?)?;
    fs::rename(&tmp, index_path(home))?;
    Ok(())
}

/// The key an app's secrets are filed under: its canonical directory.
fn project_key(project: &Path) -> Result<String> {
    let p = fs::canonicalize(project).with_context(|| format!("{}", project.display()))?;
    let s = p
        .to_str()
        .context("the app's path isn't UTF-8")?
        .to_string();
    // The account goes inside double quotes on `security -i`'s command line.
    if s.contains(['"', '\n', '\\']) {
        bail!("the app's path can't contain quotes, backslashes or newlines: {s}");
    }
    Ok(s)
}

/// An environment variable name.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn account(key: &str, name: &str) -> String {
    format!("{key}#{name}")
}

/// The value from stdin: typed without echo at a terminal, else read whole (a pipe or a file).
pub fn read_value() -> Result<String> {
    read_hidden("value")
}

/// Like `read_value`, prompting for `what`.
pub fn read_hidden(what: &str) -> Result<String> {
    let mut value = String::new();
    if std::io::stdin().is_terminal() {
        eprint!("{what} (not shown): ");
        let tty = || fs::File::open("/dev/tty");
        let _ = Command::new("stty").arg("-echo").stdin(tty()?).status();
        let read = std::io::stdin().read_line(&mut value);
        let _ = Command::new("stty").arg("echo").stdin(tty()?).status();
        eprintln!();
        read?;
    } else {
        std::io::stdin().read_to_string(&mut value)?;
    }
    let value = value.strip_suffix('\n').unwrap_or(&value).to_string();
    if value.is_empty() {
        bail!("no value given");
    }
    Ok(value)
}

pub fn set(home: &Path, project: &Path, name: &str, value: &str) -> Result<()> {
    if !valid_name(name) {
        bail!(
            "{name:?} isn't an environment variable name (letters, digits and _, not starting with a digit)"
        );
    }
    let key = project_key(project)?;
    // Through `security -i` on stdin, and as hex: the value never appears in argv (or `ps`).
    let mut child = Command::new("security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("could not run security")?;
    writeln!(
        child.stdin.take().context("no stdin")?,
        "add-generic-password -U -s {SERVICE} -a \"{}\" -X {}",
        account(&key, name),
        hex(value.as_bytes())
    )?;
    if !child.wait()?.success() {
        bail!("security could not store {name}");
    }
    let mut index = read_index(home);
    let names = index.entry(key).or_default();
    if !names.iter().any(|n| n == name) {
        names.push(name.to_string());
        names.sort();
    }
    write_index(home, &index)
}

pub fn remove(home: &Path, project: &Path, name: &str) -> Result<()> {
    let key = project_key(project)?;
    let mut index = read_index(home);
    let names = index.entry(key.clone()).or_default();
    if !names.iter().any(|n| n == name) {
        bail!("no secret {name} for {key}");
    }
    names.retain(|n| n != name);
    if names.is_empty() {
        index.remove(&key);
    }
    // Gone from the keychain already is fine: the index is what was out of date.
    let _ = Command::new("security")
        .args([
            "delete-generic-password",
            "-s",
            SERVICE,
            "-a",
            &account(&key, name),
        ])
        .output();
    write_index(home, &index)
}

pub fn names(home: &Path, project: &Path) -> Result<Vec<String>> {
    Ok(read_index(home)
        .remove(&project_key(project)?)
        .unwrap_or_default())
}

/// Every secret of the app, read from the keychain, for a build's environment.
pub fn values(home: &Path, project: &Path) -> Result<Vec<(String, String)>> {
    let key = project_key(project)?;
    let mut out = Vec::new();
    for name in read_index(home).remove(&key).unwrap_or_default() {
        let found = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                SERVICE,
                "-a",
                &account(&key, &name),
                "-w",
            ])
            .output()
            .context("could not run security")?;
        if !found.status.success() {
            bail!(
                "secret {name} is listed but not in the keychain; set it again with `launchbay secret set {name}`"
            );
        }
        let value = String::from_utf8(found.stdout)?;
        out.push((name, value.strip_suffix('\n').unwrap_or(&value).to_string()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_environment_variable_names() {
        for ok in ["SENTRY_AUTH_TOKEN", "_X", "a1"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "1X", "A-B", "A B", "A=B"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn values_go_to_security_as_hex() {
        assert_eq!(hex(b"a \"b\"\n"), "6120226222".to_string() + "0a");
    }

    #[test]
    fn the_index_keeps_names_per_app_and_never_values() {
        let home = crate::submit::tests::tempdir::Dir::new();
        let app = crate::submit::tests::tempdir::Dir::new();
        let key = project_key(&app.0).unwrap();
        let mut index = Index::new();
        index.insert(key.clone(), vec!["A".into(), "B".into()]);
        write_index(&home.0, &index).unwrap();
        assert_eq!(names(&home.0, &app.0).unwrap(), ["A", "B"]);
        let other = crate::submit::tests::tempdir::Dir::new();
        assert!(names(&home.0, &other.0).unwrap().is_empty());
    }
}
