//! Yarn 1 projects: its own lockfile format (not YAML), plus the installed
//! packages in `node_modules` and, for packages that aren't there, Yarn's
//! cache.
//!
//! The lockfile records no platforms, so a build for another platform
//! can't be told from a missing package. But Yarn 1 downloads every
//! package, builds for other platforms included, into its cache before it
//! decides what to install, and keeps each one unpacked there. So for a
//! package that isn't installed, licheck reads the cached copy, if it is
//! the exact tarball the lockfile names.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::packages::{Entry, read_manifest, resolve, split_key};
use crate::readers::{ReadError, Reading, parse_error, relative_inside};

/// Yarn 1's cache layout version: its cache is in a `v6` folder.
const CACHE_VERSION: &str = "v6";

/// Reads a Yarn 1 project. `text` is its lockfile, already normalized.
pub(super) fn read(
    project: &Path,
    lock_path: &Path,
    text: &str,
    cache: Option<&Path>,
) -> Result<Reading, ReadError> {
    let lock_entries = parse(text).map_err(|message| parse_error(lock_path, message))?;
    let mut seen = BTreeSet::new();
    let entries: Vec<Entry> = lock_entries
        .iter()
        .map(|lock_entry| entry(lock_entry, cache))
        // An alias and the package's own name can resolve to the same
        // tarball: one dependency.
        .filter(|entry| {
            seen.insert((
                entry.name.clone(),
                entry.version.clone(),
                entry.source.clone(),
            ))
        })
        .collect();
    // No platforms in the lockfile, so nothing to inherit: `resolve` keeps
    // every missing package "not in cache".
    Ok(resolve(project, &entries, None).into())
}

/// Yarn 1's cache folder: `YARN_CACHE_FOLDER` if set, else Yarn's default
/// for the system. `None` if `YARN_CACHE_FOLDER` is relative or there is no
/// home folder: then no cached copies are read. A `cache-folder` setting in
/// `.yarnrc` is not read.
///
/// The values are parameters, not read here, so tests don't have to change
/// the process environment.
pub(crate) fn cache_folder(
    yarn_cache_folder: Option<OsString>,
    home: Option<PathBuf>,
    local_app_data: Option<OsString>,
    xdg_cache_home: Option<OsString>,
) -> Option<PathBuf> {
    let set = |value: Option<OsString>| value.filter(|value| !value.is_empty()).map(PathBuf::from);
    let root = if let Some(folder) = set(yarn_cache_folder) {
        folder
    } else if cfg!(windows) {
        match set(local_app_data) {
            Some(folder) => folder.join("Yarn").join("Cache"),
            None => home?
                .join("AppData")
                .join("Local")
                .join("Yarn")
                .join("Cache"),
        }
    } else if let Some(folder) = set(xdg_cache_home) {
        folder.join("yarn")
    } else if cfg!(target_os = "macos") {
        home?.join("Library").join("Caches").join("Yarn")
    } else {
        home?.join(".cache").join("yarn")
    };
    root.is_absolute().then(|| root.join(CACHE_VERSION))
}

/// One lockfile entry: the keys (requested ranges) and the fields licheck
/// needs.
#[derive(Debug, Default, PartialEq)]
struct LockEntry {
    keys: Vec<String>,
    version: Option<String>,
    resolved: Option<String>,
    integrity: bool,
}

fn entry(lock_entry: &LockEntry, cache: Option<&Path>) -> Entry {
    let key = lock_entry
        .keys
        .first()
        .map(String::as_str)
        .unwrap_or_default();
    let name = package_name(key).to_string();
    let version = lock_entry.version.clone().unwrap_or_default();
    // A registry tarball's URL ends with "#" and the tarball's SHA-1, which
    // isn't part of where it came from. A git URL's "#" part is the commit,
    // which is.
    let resolved = lock_entry.resolved.as_deref();
    let (source, hash) = match resolved.and_then(|url| url.split_once('#')) {
        Some((url, hash)) if url.ends_with(".tgz") => (Some(url.to_string()), Some(hash)),
        _ => (resolved.map(str::to_string), None),
    };
    // A local folder has no resolved URL.
    let local = source.is_none()
        && lock_entry.keys.iter().any(|key| {
            split_key(key)
                .is_some_and(|(_, range)| range.starts_with("file:") || range.starts_with("link:"))
        });
    let cached = match (cache, &source) {
        (Some(cache), Some(_)) if !local && !version.is_empty() => {
            cached_copy(cache, &name, &version, hash, lock_entry.integrity)
        }
        _ => None,
    };
    Entry {
        name,
        version,
        key: key.to_string(),
        source,
        local,
        cached,
        ..Entry::default()
    }
}

/// The package's real name from a key: "b" for "a@npm:b@^1.0.0", an alias.
fn package_name(key: &str) -> &str {
    match split_key(key) {
        Some((_, range)) if range.starts_with("npm:") => {
            let target = &range["npm:".len()..];
            split_key(target).map_or(target, |(name, _)| name)
        }
        Some((name, _)) => name,
        None => key,
    }
}

/// The cached copy of a registry package, if it is the tarball the
/// lockfile names. Yarn 1 keeps it in
/// `<cache>/npm-<name>-<version>-<sha1>[-integrity]/node_modules/<name>`
/// and writes `.yarn-metadata.json` into the package folder once it is
/// fully unpacked.
fn cached_copy(
    cache: &Path,
    name: &str,
    version: &str,
    hash: Option<&str>,
    integrity: bool,
) -> Option<PathBuf> {
    let name_path = relative_inside(name).filter(|_| !name.is_empty())?;
    let plain = |text: &str| !text.is_empty() && !text.contains(['/', '\\']) && text != "..";
    if !plain(version) || !hash.is_none_or(plain) {
        return None;
    }
    let mut folder_name = format!("npm-{}-{version}", slug(name));
    if let Some(hash) = hash {
        folder_name.push('-');
        folder_name.push_str(hash);
    }
    let with_integrity = format!("{folder_name}-integrity");
    let candidates = if integrity {
        [with_integrity, folder_name]
    } else {
        [folder_name, with_integrity]
    };
    candidates.into_iter().find_map(|candidate| {
        let package = cache.join(candidate).join("node_modules").join(&name_path);
        if !package.join(".yarn-metadata.json").is_file() {
            return None;
        }
        let manifest = read_manifest(&package.join("package.json")).ok()?;
        let matches = manifest.get("name").and_then(Value::as_str) == Some(name)
            && manifest.get("version").and_then(Value::as_str) == Some(version);
        matches.then_some(package)
    })
}

/// A package name as Yarn 1 puts it in a cache folder name: every run of
/// characters other than `@`, `a`-`z` and `0`-`9` becomes one `-`, without
/// a leading or trailing `-`.
fn slug(name: &str) -> String {
    let mut slug = String::new();
    for character in name.chars() {
        if character == '@' || character.is_ascii_lowercase() || character.is_ascii_digit() {
            slug.push(character);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

/// Parses a Yarn 1 lockfile:
///
/// ```text
/// "a@^1.0.0", a@^1.1.0:
///   version "1.2.0"
///   resolved "https://registry.yarnpkg.com/a/-/a-1.2.0.tgz#<sha1>"
///   integrity sha512-...
///   dependencies:
///     b "^2.0.0"
/// ```
///
/// Only top-level entries and their own fields are kept; nested sections
/// such as `dependencies` are skipped. Anything that doesn't fit the format
/// is an error naming the line.
fn parse(text: &str) -> Result<Vec<LockEntry>, String> {
    let mut entries: Vec<LockEntry> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let content = line.trim_start_matches(' ');
        if content.trim().is_empty() || content.starts_with('#') {
            continue;
        }
        let indent = line.len() - content.len();
        let content = content.trim_end();
        let error = |what: &str| format!("line {number}: {what}");
        match indent {
            0 => {
                let keys = content
                    .strip_suffix(':')
                    .ok_or_else(|| error("expected a package entry ending with `:`"))?;
                let keys = tokens(keys, ',').map_err(|reason| error(&reason))?;
                if keys.is_empty() {
                    return Err(error("an entry without a name"));
                }
                entries.push(LockEntry {
                    keys,
                    ..LockEntry::default()
                });
            }
            2 => {
                let current = entries
                    .last_mut()
                    .ok_or_else(|| error("a field before the first entry"))?;
                if content.ends_with(':') && !content.contains(' ') {
                    // A section such as `dependencies:`; its lines follow,
                    // indented further.
                    continue;
                }
                let parts = tokens(content, ' ').map_err(|reason| error(&reason))?;
                let [field, value] = parts.as_slice() else {
                    return Err(error("expected a field and a value"));
                };
                match field.as_str() {
                    "version" => current.version = Some(value.clone()),
                    "resolved" => current.resolved = Some(value.clone()),
                    "integrity" => current.integrity = true,
                    _ => {}
                }
            }
            _ if indent >= 4 && indent % 2 == 0 && !entries.is_empty() => {}
            _ => return Err(error("unexpected indentation")),
        }
    }
    Ok(entries)
}

/// Splits `text` at `separator` into strings, each either quoted (with
/// JSON escapes) or bare. Spaces around a comma are ignored.
fn tokens(text: &str, separator: char) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let (token, after) = if rest.starts_with('"') {
            let end = closing_quote(rest).ok_or("a quoted string without its closing quote")?;
            let token: String = serde_json::from_str(&rest[..=end])
                .map_err(|_| "a quoted string that isn't valid".to_string())?;
            (token, &rest[end + 1..])
        } else {
            let end = rest.find([separator, ' ']).unwrap_or(rest.len());
            (rest[..end].to_string(), &rest[end..])
        };
        found.push(token);
        let after = after.trim_start();
        rest = match after.strip_prefix(separator) {
            Some(next) => next.trim_start(),
            None if after.is_empty() || separator == ' ' => after,
            None => return Err(format!("expected `{separator}` between names")),
        };
    }
    Ok(found)
}

/// The position of the quote that closes the string `text` starts with.
fn closing_quote(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, character) in text.char_indices().skip(1) {
        match character {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(index),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_and_their_fields_are_parsed() {
        let text = "# yarn lockfile v1\n\n\
            \"@s/a@^1.0.0\", \"@s/a@^1.1.0\":\n  version \"1.2.0\"\n  resolved \"https://r/a.tgz#abc\"\n  integrity sha512-x\n  dependencies:\n    b \"^2.0.0\"\n\n\
            b@^2.0.0:\n  version \"2.0.1\"\n";
        assert_eq!(
            parse(text).unwrap(),
            vec![
                LockEntry {
                    keys: vec!["@s/a@^1.0.0".into(), "@s/a@^1.1.0".into()],
                    version: Some("1.2.0".into()),
                    resolved: Some("https://r/a.tgz#abc".into()),
                    integrity: true,
                },
                LockEntry {
                    keys: vec!["b@^2.0.0".into()],
                    version: Some("2.0.1".into()),
                    ..LockEntry::default()
                },
            ]
        );
    }

    #[test]
    fn what_does_not_fit_the_format_names_the_line() {
        assert_eq!(
            parse("a@^1:\n  version \"1\"\n<<<<<<< HEAD\n").unwrap_err(),
            "line 3: expected a package entry ending with `:`"
        );
        assert_eq!(
            parse("  version \"1\"\n").unwrap_err(),
            "line 1: a field before the first entry"
        );
        assert_eq!(
            parse("a@^1:\n   version \"1\"\n").unwrap_err(),
            "line 2: unexpected indentation"
        );
        assert_eq!(
            parse("\"a@^1:\n").unwrap_err(),
            "line 1: a quoted string without its closing quote"
        );
    }

    #[test]
    fn quoted_strings_keep_escapes_and_commas() {
        assert_eq!(
            tokens(r#""a, b", c ,"d\"e""#, ',').unwrap(),
            ["a, b", "c", "d\"e"]
        );
        assert_eq!(
            tokens(r#"resolved "x y""#, ' ').unwrap(),
            ["resolved", "x y"]
        );
    }

    #[test]
    fn aliases_name_the_real_package() {
        assert_eq!(
            package_name("string-width-cjs@npm:string-width@^4.2.0"),
            "string-width"
        );
        assert_eq!(package_name("x@npm:@s/y@^1"), "@s/y");
        assert_eq!(package_name("@s/a@^1.0.0"), "@s/a");
    }

    #[test]
    fn cache_folder_names_follow_yarn() {
        assert_eq!(slug("@babel/code-frame"), "@babel-code-frame");
        // Yarn doesn't lowercase first, so capitals become a dash.
        assert_eq!(slug("JSONStream"), "tream");
        assert_eq!(slug("lodash.merge"), "lodash-merge");
    }

    #[test]
    fn the_cache_folder_follows_the_environment() {
        let home = || {
            Some(PathBuf::from(if cfg!(windows) {
                r"C:\Users\u"
            } else {
                "/home/u"
            }))
        };
        let absolute = if cfg!(windows) { r"D:\yc" } else { "/yc" };
        assert_eq!(
            cache_folder(Some(absolute.into()), home(), None, None),
            Some(Path::new(absolute).join("v6"))
        );
        assert_eq!(
            cache_folder(Some("relative".into()), home(), None, None),
            None
        );
        assert_eq!(cache_folder(None, None, None, None), None);
        let default = cache_folder(None, home(), None, None).unwrap();
        assert!(default.starts_with(home().unwrap()));
        assert!(default.ends_with("v6"));
    }
}
