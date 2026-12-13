//! pnpm projects: `pnpm-lock.yaml` plus the installed packages in the
//! project's `node_modules`. Used by the npm reader when it finds a pnpm
//! lockfile; the packages are npm packages, so they are reported as such.
//!
//! The lockfile records no licenses, so as with npm the license comes from
//! each installed `package.json`. pnpm installs a package into
//! `node_modules/.pnpm/<folder>/node_modules/<name>`, where the folder name
//! follows pnpm's own rules (peer suffixes, a hash for long names, other
//! limits on Windows). Rather than recompute those names, licheck looks
//! through `node_modules` for real package folders and matches each
//! lockfile entry by the name and version in its `package.json`. That also
//! covers pnpm's npm-style "hoisted" layout.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use super::packages::{Entry, normalize, resolve, split_key, yaml_options};
use crate::platform::{Platform, PlatformRequirement};
use crate::readers::{ReadError, Reading, parse_error, read_limited};

/// A lockfile far larger than this is not one pnpm wrote.
const MAX_LOCKFILE_BYTES: u64 = 256 * 1024 * 1024;

/// Shown when the lockfile starts with pnpm's own document.
const ENV_DOCUMENT_NOTE: &str = "pnpm-lock.yaml also records the package manager \
    itself (pnpm and its config dependencies); only the project's dependencies \
    are checked";

/// Reads a pnpm project whose lockfile is at `lock_path`.
pub(super) fn read(
    project: &Path,
    lock_path: &Path,
    platform: Option<&Platform>,
) -> Result<Reading, ReadError> {
    let text = read_limited(lock_path, MAX_LOCKFILE_BYTES)
        .map_err(|reason| parse_error(lock_path, reason))?;
    let text = normalize(&text);
    let documents = split_documents(&text);

    let mut reading = Reading::default();
    if documents.has_env {
        reading.notes.push(ENV_DOCUMENT_NOTE.to_string());
    }
    // Only pnpm's own document: a project without dependencies.
    let Some(main) = documents.main else {
        return Ok(reading);
    };
    check_version(main, lock_path)?;
    let lockfile: Lockfile = serde_saphyr::from_str_with_options(main, yaml_options(main.len()))
        .map_err(|error| parse_error(lock_path, error.to_string()))?;
    reading.dependencies = resolve(project, &entries(&lockfile), platform);
    Ok(reading)
}

/// pnpm-lock.yaml: the parts licheck needs.
#[derive(Debug, Deserialize)]
struct Lockfile {
    /// Every package, keyed `name@version`.
    #[serde(default)]
    packages: BTreeMap<String, Package>,
    /// How each package is used, keyed `name@version` plus a suffix per set
    /// of peer dependencies.
    #[serde(default)]
    snapshots: BTreeMap<String, Snapshot>,
    /// The project and its workspace packages, keyed by folder, with what
    /// each depends on directly.
    #[serde(default)]
    importers: BTreeMap<String, Importer>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Importer {
    dependencies: BTreeMap<String, ImporterDependency>,
    #[serde(rename = "devDependencies")]
    dev_dependencies: BTreeMap<String, ImporterDependency>,
    #[serde(rename = "optionalDependencies")]
    optional_dependencies: BTreeMap<String, ImporterDependency>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ImporterDependency {
    version: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Package {
    resolution: Resolution,
    /// Set when the key doesn't hold the name, e.g. for a tarball URL.
    name: Option<String>,
    /// Set when the key doesn't hold the version, e.g. for a git commit.
    version: Option<String>,
    os: Vec<String>,
    cpu: Vec<String>,
    libc: Vec<String>,
}

/// Where pnpm got the package. A registry package has only an integrity
/// hash: the registry itself is set in `.npmrc`, not in the lockfile.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Resolution {
    tarball: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    repo: Option<String>,
    commit: Option<String>,
    directory: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Snapshot {
    optional: bool,
    /// What this package needs: name to version, the version with its own
    /// peer suffix, or `real-name@version` for an alias.
    dependencies: BTreeMap<String, String>,
    #[serde(rename = "optionalDependencies")]
    optional_dependencies: BTreeMap<String, String>,
}

/// The lockfile's packages as entries, with who needs whom.
fn entries(lockfile: &Lockfile) -> Vec<Entry> {
    let optional = optional_packages(&lockfile.snapshots);
    let keys: Vec<&str> = lockfile
        .packages
        .keys()
        .map(|key| without_suffix(key))
        .collect();
    let position: BTreeMap<&str, usize> = keys
        .iter()
        .enumerate()
        .map(|(index, key)| (*key, index))
        .collect();
    let mut entries: Vec<Entry> = lockfile
        .packages
        .values()
        .zip(&keys)
        .map(|(package, key)| entry(key, package, optional.contains(key)))
        .collect();

    // The package a dependency entry points to. An alias's value is
    // "real-name@version".
    let find = |name: &str, version: &str| -> Option<usize> {
        let version = without_suffix(version);
        position
            .get(format!("{name}@{version}").as_str())
            .or_else(|| position.get(version))
            .copied()
    };
    for (key, snapshot) in &lockfile.snapshots {
        let Some(&parent) = position.get(without_suffix(key)) else {
            continue;
        };
        let needs = snapshot
            .dependencies
            .iter()
            .chain(&snapshot.optional_dependencies);
        for (name, version) in needs {
            if let Some(child) = find(name, version) {
                entries[parent].needs.insert(child);
            }
        }
    }
    let direct = lockfile.importers.values().flat_map(|importer| {
        importer
            .dependencies
            .iter()
            .chain(&importer.dev_dependencies)
            .chain(&importer.optional_dependencies)
    });
    for (name, dependency) in direct {
        if let Some(index) = find(name, &dependency.version) {
            entries[index].direct = true;
        }
    }
    entries
}

/// One lockfile package as an entry. `key` is without its suffixes.
fn entry(key: &str, package: &Package, optional: bool) -> Entry {
    let (key_name, key_version) = split_key(key).unwrap_or((key, ""));
    let resolution = &package.resolution;
    Entry {
        name: package.name.clone().unwrap_or_else(|| key_name.to_string()),
        version: package
            .version
            .clone()
            .unwrap_or_else(|| key_version.to_string()),
        key: key.to_string(),
        source: source_of(resolution),
        local: resolution.directory.is_some() || resolution.kind.as_deref() == Some("directory"),
        requirement: PlatformRequirement {
            os: package.os.clone(),
            cpu: package.cpu.clone(),
            libc: package.libc.clone(),
        },
        optional,
        ..Entry::default()
    }
}

/// The source as the lockfile records it: the tarball URL, or the git
/// repository and commit. `None` for a registry package, whose registry the
/// lockfile doesn't name, and for a local folder.
fn source_of(resolution: &Resolution) -> Option<String> {
    if let Some(tarball) = &resolution.tarball {
        return Some(tarball.clone());
    }
    match (&resolution.repo, &resolution.commit) {
        (Some(repo), Some(commit)) => Some(format!("git+{repo}#{commit}")),
        (Some(repo), None) => Some(format!("git+{repo}")),
        _ => None,
    }
}

/// The package keys used only as optional dependencies: every snapshot of
/// the package says `optional: true`. pnpm skips those when they don't fit
/// the platform.
fn optional_packages(snapshots: &BTreeMap<String, Snapshot>) -> BTreeSet<&str> {
    let mut seen: BTreeMap<&str, bool> = BTreeMap::new();
    for (key, snapshot) in snapshots {
        let all_optional = seen.entry(without_suffix(key)).or_insert(true);
        *all_optional &= snapshot.optional;
    }
    seen.into_iter()
        .filter_map(|(key, optional)| optional.then_some(key))
        .collect()
}

/// A lockfile key without its peer and patch suffixes: "c@1.0.0" for
/// "c@1.0.0(a@2.0.0)(patch_hash=x)". Groups can nest.
fn without_suffix(key: &str) -> &str {
    let mut key = key;
    while key.ends_with(')') {
        let mut depth = 0usize;
        let mut start = None;
        for (index, character) in key.char_indices().rev() {
            match character {
                ')' => depth += 1,
                '(' => {
                    depth -= 1;
                    if depth == 0 {
                        start = Some(index);
                        break;
                    }
                }
                _ => {}
            }
        }
        match start {
            Some(index) => key = &key[..index],
            None => break,
        }
    }
    key
}

/// The documents in a lockfile.
#[derive(Debug, PartialEq)]
struct Documents<'a> {
    /// The file starts with pnpm's own document (pnpm 10 and later, when
    /// the project pins a pnpm version or uses config dependencies).
    has_env: bool,
    /// The project's lockfile, if any.
    main: Option<&'a str>,
}

/// Splits a lockfile the way pnpm does: a file that starts with `---`
/// holds pnpm's own document first, then, after the next `---` line, the
/// project's. Without a second part the project has no dependencies.
fn split_documents(text: &str) -> Documents<'_> {
    let Some(rest) = text.strip_prefix("---\n") else {
        return Documents {
            has_env: false,
            main: Some(text),
        };
    };
    Documents {
        has_env: true,
        main: rest.split_once("\n---\n").map(|(_, main)| main),
    }
}

/// Only lockfile format 9 (pnpm 9 to 12) is read. pnpm writes
/// `lockfileVersion` first, so it is found without parsing the document,
/// whose layout differs between formats.
fn check_version(main: &str, lock_path: &Path) -> Result<(), ReadError> {
    if main.trim_start().starts_with('{') {
        // pnpm 13's format is written in JSON style.
        return Err(next_format(lock_path));
    }
    let version = main
        .lines()
        .find_map(|line| line.strip_prefix("lockfileVersion:"))
        .map(|value| value.trim().trim_matches(['\'', '"']))
        .ok_or_else(|| parse_error(lock_path, "no lockfileVersion".to_string()))?;
    match version.split('.').next() {
        Some("9") => Ok(()),
        Some("5" | "6") => Err(ReadError::Unsupported {
            path: lock_path.to_path_buf(),
            reason: "lockfile version 6 or older (pnpm 8 and earlier) is not supported; \
                     running `pnpm install` with pnpm 9 or later upgrades it",
        }),
        Some("13") => Err(next_format(lock_path)),
        _ => Err(parse_error(
            lock_path,
            format!("unsupported lockfile version {version}"),
        )),
    }
}

fn next_format(lock_path: &Path) -> ReadError {
    ReadError::Unsupported {
        path: lock_path.to_path_buf(),
        reason: "the pnpm 13 lockfile format is not supported yet",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffixes_are_removed_even_when_nested() {
        assert_eq!(without_suffix("a@1.0.0"), "a@1.0.0");
        assert_eq!(without_suffix("a@1.0.0(b@2.0.0)(c@3.0.0)"), "a@1.0.0");
        assert_eq!(without_suffix("a@1.0.0(b@2.0.0(c@3.0.0))"), "a@1.0.0");
        assert_eq!(without_suffix("a@1.0.0(patch_hash=abc)"), "a@1.0.0");
        // Unbalanced: left as it is.
        assert_eq!(without_suffix("a@1.0.0)"), "a@1.0.0)");
    }

    #[test]
    fn documents_split_like_pnpm() {
        assert_eq!(
            split_documents("lockfileVersion: '9.0'\n"),
            Documents {
                has_env: false,
                main: Some("lockfileVersion: '9.0'\n")
            }
        );
        assert_eq!(
            split_documents("---\nenv: 1\n\n---\nmain: 2\n"),
            Documents {
                has_env: true,
                main: Some("main: 2\n")
            }
        );
        assert_eq!(
            split_documents("---\nenv: 1\n"),
            Documents {
                has_env: true,
                main: None
            }
        );
    }

    #[test]
    fn a_package_is_optional_only_if_every_snapshot_is() {
        let snapshots: BTreeMap<String, Snapshot> = [
            ("a@1.0.0(x@1.0.0)", true),
            ("a@1.0.0(x@2.0.0)", true),
            ("b@1.0.0(x@1.0.0)", true),
            ("b@1.0.0(x@2.0.0)", false),
            ("c@1.0.0", false),
        ]
        .into_iter()
        .map(|(key, optional)| {
            (
                key.to_string(),
                Snapshot {
                    optional,
                    ..Snapshot::default()
                },
            )
        })
        .collect();
        assert_eq!(optional_packages(&snapshots), BTreeSet::from(["a@1.0.0"]));
    }

    #[test]
    fn git_and_tarball_sources_are_kept_registry_ones_are_unknown() {
        let tarball = Resolution {
            tarball: Some("https://example.com/c.tgz".into()),
            ..Resolution::default()
        };
        assert_eq!(
            source_of(&tarball).as_deref(),
            Some("https://example.com/c.tgz")
        );
        let git = Resolution {
            kind: Some("git".into()),
            repo: Some("https://github.com/o/r.git".into()),
            commit: Some("abc123".into()),
            ..Resolution::default()
        };
        assert_eq!(
            source_of(&git).as_deref(),
            Some("git+https://github.com/o/r.git#abc123")
        );
        assert_eq!(source_of(&Resolution::default()), None);
    }
}
