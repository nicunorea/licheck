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
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use super::{MAX_MANIFEST_BYTES, license_from_manifest, skipped_for_platform};
use crate::model::{DeclaredLicense, Ecosystem, RawDependency};
use crate::platform::{Platform, PlatformRequirement};
use crate::readers::{ReadError, Reading, parse_error, read_limited};

/// A lockfile far larger than this is not one pnpm wrote.
const MAX_LOCKFILE_BYTES: u64 = 256 * 1024 * 1024;

/// How deep `node_modules` folders may nest. pnpm's own layout needs two
/// levels; npm-style layouts rarely need more than a handful.
const MAX_NESTING: usize = 32;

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
    let lockfile: Lockfile = serde_saphyr::from_str_with_options(main, parse_options(main.len()))
        .map_err(|error| parse_error(lock_path, error.to_string()))?;

    let optional = optional_packages(&lockfile.snapshots);
    let installed = installed_packages(project);
    let mut dependencies: Vec<RawDependency> = lockfile
        .packages
        .iter()
        .map(|(key, package)| dependency(key, package, &optional, &installed, platform))
        .collect();
    inherit_platforms(&lockfile, &optional, &mut dependencies);
    reading.dependencies = dependencies;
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

/// One lockfile entry as a dependency.
fn dependency(
    key: &str,
    package: &Package,
    optional: &BTreeSet<&str>,
    installed: &Installed,
    platform: Option<&Platform>,
) -> RawDependency {
    let key = without_suffix(key);
    let (key_name, key_version) = split_key(key).unwrap_or((key, ""));
    let name = package.name.clone().unwrap_or_else(|| key_name.to_string());
    let version = package
        .version
        .clone()
        .unwrap_or_else(|| key_version.to_string());
    let resolution = &package.resolution;

    let declared = if version.is_empty() {
        DeclaredLicense::Unreadable(format!("no version for {key} in the lockfile"))
    } else if resolution.directory.is_some() || resolution.kind.as_deref() == Some("directory") {
        // A local folder: the project's own code, which licheck doesn't
        // read, like a Cargo path dependency.
        DeclaredLicense::LocalPath
    } else {
        match installed.get(&(name.clone(), version.clone())) {
            Some(folders) => license_of(folders, &name, &version),
            None => {
                let requirement = PlatformRequirement {
                    os: package.os.clone(),
                    cpu: package.cpu.clone(),
                    libc: package.libc.clone(),
                };
                skipped_for_platform(platform, optional.contains(key), requirement, None)
                    .unwrap_or(DeclaredLicense::NotInCache)
            }
        }
    };
    RawDependency {
        name,
        version,
        ecosystem: Ecosystem::Npm,
        source: source_of(resolution),
        declared,
    }
}

/// Gives packages pnpm skipped along with a build for another platform the
/// status of that build. Such a package, e.g. the runtime of a WebAssembly
/// build, declares no platform itself, so on its own it would look missing,
/// and `pnpm install` could never fix that.
///
/// A package qualifies only if it isn't installed, is optional, declares no
/// platform, isn't a direct dependency of the project, and every package
/// that needs it is for another platform with
/// the same requirement, directly or through other such packages. Anything
/// else, e.g. dependents for different platforms, leaves it "not in cache":
/// one requirement can't say "either", and guessing could hide a package
/// the project does use.
fn inherit_platforms(
    lockfile: &Lockfile,
    optional: &BTreeSet<&str>,
    dependencies: &mut [RawDependency],
) {
    let graph = Graph::new(lockfile, optional, dependencies);
    // Decide everything from the original statuses, then apply.
    let inherited: Vec<(usize, Inherited)> = (0..dependencies.len())
        .filter(|&index| graph.qualifies(index))
        .filter_map(|index| {
            graph
                .inherited(index, &mut BTreeSet::from([index]))
                .map(|found| (index, found))
        })
        .collect();
    for (index, (requirement, needed_by)) in inherited {
        dependencies[index].declared = DeclaredLicense::OtherPlatform {
            requirement,
            lockfile_license: None,
            needed_by: Some(needed_by.into_iter().collect::<Vec<_>>().join(", ")),
        };
    }
}

/// A requirement, and the packages for other platforms it comes from.
type Inherited = (PlatformRequirement, BTreeSet<String>);

/// Who needs whom, by position in the lockfile's package list.
struct Graph<'a> {
    dependencies: &'a [RawDependency],
    /// For each package: is it optional and declares no platform.
    platformless_optional: Vec<bool>,
    dependents: BTreeMap<usize, BTreeSet<usize>>,
    /// Packages the project or a workspace package depends on directly:
    /// those are used wherever the project runs.
    direct: BTreeSet<usize>,
}

impl<'a> Graph<'a> {
    fn new(
        lockfile: &Lockfile,
        optional: &BTreeSet<&str>,
        dependencies: &'a [RawDependency],
    ) -> Self {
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
        let platformless_optional = lockfile
            .packages
            .values()
            .zip(&keys)
            .map(|(package, key)| {
                optional.contains(key)
                    && package.os.is_empty()
                    && package.cpu.is_empty()
                    && package.libc.is_empty()
            })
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
        let mut dependents: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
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
                    dependents.entry(child).or_default().insert(parent);
                }
            }
        }
        let direct = lockfile
            .importers
            .values()
            .flat_map(|importer| {
                importer
                    .dependencies
                    .iter()
                    .chain(&importer.dev_dependencies)
                    .chain(&importer.optional_dependencies)
            })
            .filter_map(|(name, dependency)| find(name, &dependency.version))
            .collect();
        Self {
            dependencies,
            platformless_optional,
            dependents,
            direct,
        }
    }

    /// Not installed, optional, no platform of its own, and not a direct
    /// dependency of the project.
    fn qualifies(&self, index: usize) -> bool {
        self.dependencies[index].declared == DeclaredLicense::NotInCache
            && self.platformless_optional[index]
            && !self.direct.contains(&index)
    }

    /// The requirement every dependent of `index` agrees on, if any.
    /// `visiting` guards against cycles: a cycle gives no answer.
    fn inherited(&self, index: usize, visiting: &mut BTreeSet<usize>) -> Option<Inherited> {
        let parents = self.dependents.get(&index)?;
        let mut agreed: Option<Inherited> = None;
        for &parent in parents {
            let found = match &self.dependencies[parent].declared {
                DeclaredLicense::OtherPlatform { requirement, .. } => {
                    let package = &self.dependencies[parent];
                    let name = format!("{} {}", package.name, package.version);
                    (requirement.clone(), BTreeSet::from([name]))
                }
                _ if self.qualifies(parent) && visiting.insert(parent) => {
                    let found = self.inherited(parent, visiting);
                    visiting.remove(&parent);
                    found?
                }
                _ => return None,
            };
            match &mut agreed {
                None => agreed = Some(found),
                Some((requirement, names)) if *requirement == found.0 => names.extend(found.1),
                Some(_) => return None,
            }
        }
        agreed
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

/// The license of an installed package. Copies of one version are
/// normally identical (pnpm links them from one store), but a version from
/// a registry and a same-named tarball could differ: then nothing is
/// guessed.
fn license_of(folders: &[PathBuf], name: &str, version: &str) -> DeclaredLicense {
    let mut first: Option<(DeclaredLicense, Value)> = None;
    for folder in folders {
        let manifest = match read_manifest(&folder.join("package.json")) {
            Ok(manifest) => manifest,
            Err(reason) => return DeclaredLicense::Unreadable(reason),
        };
        let fields = license_fields(&manifest);
        match &first {
            None => first = Some((license_from_manifest(&manifest, folder), fields)),
            Some((_, first_fields)) if *first_fields == fields => {}
            Some(_) => {
                return DeclaredLicense::Unreadable(format!(
                    "node_modules has {} copies of {name} {version} that declare \
                     different licenses",
                    folders.len()
                ));
            }
        }
    }
    first.map_or(DeclaredLicense::NotInCache, |(declared, _)| declared)
}

/// The `license` and `licenses` fields, to compare copies.
fn license_fields(manifest: &Value) -> Value {
    Value::Array(vec![
        manifest.get("license").cloned().unwrap_or(Value::Null),
        manifest.get("licenses").cloned().unwrap_or(Value::Null),
    ])
}

fn read_manifest(path: &Path) -> Result<Value, String> {
    let text = read_limited(path, MAX_MANIFEST_BYTES)?;
    serde_json::from_str(&text)
        .map_err(|error| format!("could not parse {}: {error}", path.display()))
}

/// Installed package folders by name and version.
type Installed = BTreeMap<(String, String), Vec<PathBuf>>;

/// Every real package folder under the project's `node_modules`, found by
/// reading folders only. Links are not followed: in pnpm's layout the
/// top-level entries are links into `.pnpm`, and a link could point
/// anywhere.
fn installed_packages(project: &Path) -> Installed {
    let mut found = Installed::new();
    add_node_modules(&project.join("node_modules"), 0, &mut found);
    found
}

/// The packages in one `node_modules` folder.
fn add_node_modules(folder: &Path, depth: usize, found: &mut Installed) {
    if depth > MAX_NESTING {
        return;
    }
    for entry in real_folders(folder) {
        let name = entry.file_name().unwrap_or_default().to_string_lossy();
        if name == ".pnpm" {
            // pnpm's virtual store: one folder per package and peer set,
            // each with its own node_modules.
            for store_entry in real_folders(&entry) {
                add_node_modules(&store_entry.join("node_modules"), depth + 1, found);
            }
        } else if name.starts_with('.') {
            // .bin, .cache and other tool folders.
        } else if name.starts_with('@') {
            for package in real_folders(&entry) {
                add_package(&package, depth, found);
            }
        } else {
            add_package(&entry, depth, found);
        }
    }
}

fn add_package(folder: &Path, depth: usize, found: &mut Installed) {
    if let Ok(manifest) = read_manifest(&folder.join("package.json")) {
        let name = manifest.get("name").and_then(Value::as_str);
        let version = manifest.get("version").and_then(Value::as_str);
        if let (Some(name), Some(version)) = (name, version) {
            found
                .entry((name.to_string(), version.to_string()))
                .or_default()
                .push(folder.to_path_buf());
        }
    }
    add_node_modules(&folder.join("node_modules"), depth + 1, found);
}

/// The folders directly in `folder`, sorted, without links (Windows
/// junctions count as links). Nothing if `folder` can't be read.
fn real_folders(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders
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

/// "name@version" split at the `@` that ends the name; a scoped name
/// starts with its own `@`.
fn split_key(key: &str) -> Option<(&str, &str)> {
    let at = key.get(1..)?.find('@')? + 1;
    Some((&key[..at], &key[at + 1..]))
}

/// The lockfile as pnpm reads it: without a byte-order mark, with LF line
/// endings (a Windows checkout may have CRLF).
fn normalize(text: &str) -> String {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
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

/// Parser limits that grow with the document, as pnpm's own do: every YAML
/// node or event takes at least one byte, so a real lockfile never hits
/// them, while the other default limits stay as safety caps.
fn parse_options(document_len: usize) -> serde_saphyr::Options {
    let mut budget = serde_saphyr::Budget::default();
    budget.max_events = budget.max_events.max(document_len);
    budget.max_nodes = budget.max_nodes.max(document_len);
    budget.max_total_scalar_bytes = budget.max_total_scalar_bytes.max(document_len);
    // Peer suffixes can make a key longer than YAML's usual 1,024 characters.
    budget.simple_key_max_lookahead = 1024 * 1024;
    let mut options = serde_saphyr::Options::default();
    options.budget = Some(budget);
    // Error messages name the line and column; no lockfile excerpts.
    options.with_snippet = false;
    options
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
    fn keys_split_after_the_name() {
        assert_eq!(split_key("a@1.0.0"), Some(("a", "1.0.0")));
        assert_eq!(split_key("@s/b@2.0.0"), Some(("@s/b", "2.0.0")));
        assert_eq!(
            split_key("c@https://example.com/c.tgz"),
            Some(("c", "https://example.com/c.tgz"))
        );
        assert_eq!(split_key("no-version"), None);
        assert_eq!(split_key("@s/no-version"), None);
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
    fn crlf_and_a_byte_order_mark_are_normalized() {
        assert_eq!(
            normalize("\u{feff}---\r\nenv: 1\r\n---\r\nmain: 2\r\n"),
            "---\nenv: 1\n---\nmain: 2\n"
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
