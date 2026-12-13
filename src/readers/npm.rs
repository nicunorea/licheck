//! Reader for npm projects: `package-lock.json` (or `npm-shrinkwrap.json`)
//! plus the installed packages in the project's `node_modules`. pnpm
//! projects (`pnpm-lock.yaml`) are read by the `pnpm` module, Yarn
//! projects (`yarn.lock`) by the `yarn` module.
//!
//! npm's own cache (`~/.npm/_cacache`) holds compressed tarballs, not
//! readable folders, so the readable copy of each package is the one
//! `npm ci` or `npm install` put in `node_modules`. The lockfile's own
//! `license` field is not used: lockfiles are rarely reviewed, so a change
//! to it could go unnoticed.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::model::{DeclaredLicense, Ecosystem, RawDependency};
use crate::platform::{Platform, PlatformRequirement};
use crate::readers::{
    EcosystemReader, ReadError, Reading, parse_error, read_json, read_limited, relative_inside,
};

mod packages;
mod pnpm;
mod yarn;
mod yarn_classic;

/// An installed `package.json` far larger than this is not a manifest.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Reads npm projects. Unlike the Cargo and NuGet readers it needs no cache
/// folder: installed packages live inside the project, in `node_modules`.
/// Only Yarn 1 projects also use Yarn's cache, for packages that aren't
/// installed.
#[derive(Debug)]
pub struct NpmReader {
    /// The platform `node_modules` was installed for, to tell packages for
    /// other platforms from missing ones. `None` if unknown: then no package
    /// is taken to be for another platform.
    platform: Option<Platform>,
    /// Yarn 1's cache folder (its `v6` folder), if any.
    yarn_cache: Option<PathBuf>,
}

impl Default for NpmReader {
    fn default() -> Self {
        Self::new()
    }
}

impl NpmReader {
    /// A reader for projects installed on this machine.
    pub fn new() -> Self {
        Self::for_platform(Platform::current())
    }

    /// A reader for projects installed on `platform`. Tests use this, so
    /// their results don't depend on the machine they run on.
    pub fn for_platform(platform: Option<Platform>) -> Self {
        Self {
            platform,
            yarn_cache: None,
        }
    }

    /// Also reads Yarn 1 packages that aren't installed from Yarn's cache
    /// at `folder` (its `v6` folder). Tests pass a fixture folder here;
    /// real use passes `default_yarn_cache()`.
    pub fn with_yarn_cache(mut self, folder: Option<PathBuf>) -> Self {
        self.yarn_cache = folder;
        self
    }

    /// Where Yarn 1 keeps its cache on this machine: `YARN_CACHE_FOLDER` if
    /// set, else Yarn's default for the system. `None` if there is none to
    /// read, which only means Yarn 1 packages that aren't installed can't
    /// be read.
    pub fn default_yarn_cache() -> Option<PathBuf> {
        yarn_classic::cache_folder(
            std::env::var_os("YARN_CACHE_FOLDER"),
            std::env::home_dir(),
            std::env::var_os("LOCALAPPDATA"),
            std::env::var_os("XDG_CACHE_HOME"),
        )
    }
}

impl EcosystemReader for NpmReader {
    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Npm
    }

    fn detect(&self, project: &Path) -> bool {
        project.join("package.json").is_file()
    }

    fn read(&self, project: &Path) -> Result<Reading, ReadError> {
        let lock_path = match lockfile_path(project)? {
            Lock::Npm(path) => path,
            Lock::Pnpm(path) => return pnpm::read(project, &path, self.platform.as_ref()),
            Lock::Yarn(path) => {
                return yarn::read(
                    project,
                    &path,
                    self.platform.as_ref(),
                    self.yarn_cache.as_deref(),
                );
            }
        };
        let lockfile: Lockfile = read_json(&lock_path)?;
        match lockfile.lockfile_version {
            2 | 3 => {}
            1 => {
                return Err(ReadError::Unsupported {
                    path: lock_path,
                    reason: "lockfile version 1 (npm 6) is not supported; \
                             running `npm install` with npm 7 or later upgrades it",
                });
            }
            other => {
                return Err(parse_error(
                    &lock_path,
                    format!("unsupported lockfile version {other}"),
                ));
            }
        }

        let mut deps = Vec::new();
        for (key, entry) in lockfile.packages {
            // "" is the project itself. A key without node_modules/ is a
            // workspace folder, and a link points to one: the project's own
            // code, not a dependency.
            let Some(derived_name) = name_from_key(&key) else {
                continue;
            };
            if entry.link {
                continue;
            }
            let name = entry
                .name
                .clone()
                .unwrap_or_else(|| derived_name.to_string());
            let Some(version) = entry.version.clone() else {
                deps.push(RawDependency {
                    name,
                    version: String::new(),
                    ecosystem: Ecosystem::Npm,
                    source: entry.resolved,
                    declared: DeclaredLicense::Unreadable(format!(
                        "no version for {key} in the lockfile"
                    )),
                });
                continue;
            };
            let mut declared = installed_license(project, &key, &name, &version);
            if declared == DeclaredLicense::NotInCache {
                let requirement = PlatformRequirement {
                    os: string_list(entry.os.as_ref()),
                    cpu: string_list(entry.cpu.as_ref()),
                    libc: string_list(entry.libc.as_ref()),
                };
                let lockfile_license = entry
                    .license
                    .as_ref()
                    .and_then(Value::as_str)
                    .map(str::to_string);
                declared = skipped_for_platform(
                    self.platform.as_ref(),
                    entry.optional,
                    requirement,
                    lockfile_license,
                )
                .unwrap_or(declared);
            }
            deps.push(RawDependency {
                name,
                version,
                ecosystem: Ecosystem::Npm,
                source: entry.resolved,
                declared,
            });
        }
        Ok(deps.into())
    }
}

/// For a package that isn't installed: `OtherPlatform` if it is optional
/// and its `os`, `cpu` and `libc` fields rule out `platform`, so npm or
/// pnpm skipped it on purpose. `None` otherwise, so it stays "not in cache"
/// and gets the install hint. `lockfile_license` is what the lockfile
/// records, if anything.
fn skipped_for_platform(
    platform: Option<&Platform>,
    optional: bool,
    requirement: PlatformRequirement,
    lockfile_license: Option<String>,
) -> Option<DeclaredLicense> {
    let platform = platform?;
    // A required package that doesn't fit the platform makes the install
    // fail, so only optional ones are skipped silently.
    if !optional || requirement.is_empty() || requirement.allows(platform) {
        return None;
    }
    Some(DeclaredLicense::OtherPlatform {
        requirement,
        lockfile_license,
        needed_by: None,
    })
}

/// An `os`, `cpu` or `libc` field: a list of strings, or one string. Anything
/// else counts as not given, which keeps the package "not in cache".
fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Which lockfile a project has.
enum Lock {
    Npm(PathBuf),
    Pnpm(PathBuf),
    Yarn(PathBuf),
}

/// The lockfiles licheck reads, in the order npm prefers its own.
const LOCKFILES: [&str; 4] = [
    "npm-shrinkwrap.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
];

/// The project's lockfile: `npm-shrinkwrap.json` if present (npm prefers
/// it), else `package-lock.json`, or `pnpm-lock.yaml`, or `yarn.lock`.
/// Lockfiles of two package managers are an error: one is out of date, and
/// licheck can't tell which.
fn lockfile_path(project: &Path) -> Result<Lock, ReadError> {
    let npm = LOCKFILES[..2]
        .iter()
        .map(|name| project.join(name))
        .find(|path| path.is_file())
        .map(Lock::Npm);
    let file = |name: &str| Some(project.join(name)).filter(|path| path.is_file());
    let pnpm = file("pnpm-lock.yaml").map(Lock::Pnpm);
    let yarn = file("yarn.lock").map(Lock::Yarn);
    let mut found = [npm, pnpm, yarn].into_iter().flatten();
    match (found.next(), found.next()) {
        (Some(first), Some(second)) => {
            return Err(ReadError::SeveralLockfiles {
                first: first.into_path(),
                second: second.into_path(),
            });
        }
        (Some(lock), None) => return Ok(lock),
        _ => {}
    }
    // A workspace package has no lockfile of its own: the workspace's is in
    // a folder above it.
    for folder in project.ancestors().skip(1) {
        if let Some(lockfile) = LOCKFILES
            .iter()
            .map(|name| folder.join(name))
            .find(|path| path.is_file())
        {
            return Err(ReadError::LockfileAbove {
                path: project.to_path_buf(),
                lockfile,
            });
        }
    }
    Err(ReadError::MissingLockfile {
        path: project.join("package-lock.json"),
        hint: "run `npm install` (or `pnpm install` or `yarn install`) to create it",
    })
}

impl Lock {
    fn into_path(self) -> PathBuf {
        match self {
            Lock::Npm(path) | Lock::Pnpm(path) | Lock::Yarn(path) => path,
        }
    }
}

/// `package-lock.json`: the parts licheck needs.
#[derive(Debug, Deserialize)]
struct Lockfile {
    #[serde(rename = "lockfileVersion")]
    lockfile_version: u32,
    #[serde(default)]
    packages: BTreeMap<String, LockEntry>,
}

#[derive(Debug, Deserialize)]
struct LockEntry {
    version: Option<String>,
    resolved: Option<String>,
    /// Set for an alias (`"x": "npm:real-name@1.0.0"`): the real name.
    name: Option<String>,
    #[serde(default)]
    link: bool,
    /// npm installs an optional package only where it fits the platform.
    #[serde(default)]
    optional: bool,
    os: Option<Value>,
    cpu: Option<Value>,
    libc: Option<Value>,
    /// Shown as an unverified clue for packages not installed here; never
    /// used for a verdict.
    license: Option<Value>,
}

/// The package name in a lockfile key: the part after the last
/// `node_modules/`, e.g. "b" in "node_modules/a/node_modules/b" or
/// "@scope/c" in "node_modules/@scope/c". `None` for the project itself and
/// for workspace folders.
fn name_from_key(key: &str) -> Option<&str> {
    let (_, name) = key.rsplit_once("node_modules/")?;
    (!name.is_empty()).then_some(name)
}

/// Reads the installed `package.json` for one lockfile entry and turns its
/// license fields into a `DeclaredLicense`.
fn installed_license(project: &Path, key: &str, name: &str, version: &str) -> DeclaredLicense {
    // The key is a path under the project. Refuse anything that could leave it.
    let key_path = Path::new(key);
    if !key_path
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return DeclaredLicense::Unreadable(format!("lockfile key is not a plain path: {key}"));
    }
    let package_dir = project.join(key_path);
    let manifest_path = package_dir.join("package.json");
    if !manifest_path.is_file() {
        return DeclaredLicense::NotInCache;
    }
    let text = match read_limited(&manifest_path, MAX_MANIFEST_BYTES) {
        Ok(text) => text,
        Err(reason) => return DeclaredLicense::Unreadable(reason),
    };
    let manifest: Value = match serde_json::from_str(&text) {
        Ok(manifest) => manifest,
        Err(error) => {
            return DeclaredLicense::Unreadable(format!(
                "could not parse {key}/package.json: {error}"
            ));
        }
    };
    // node_modules can be out of date with the lockfile, e.g. after a pull
    // without `npm ci`. Its license would then be another version's.
    let installed_name = manifest.get("name").and_then(Value::as_str);
    let installed_version = manifest.get("version").and_then(Value::as_str);
    if installed_name != Some(name) || installed_version != Some(version) {
        return DeclaredLicense::Unreadable(format!(
            "node_modules has {} {}, but the lockfile locks {name} {version}; run `npm ci`",
            installed_name.unwrap_or("(no name)"),
            installed_version.unwrap_or("(no version)")
        ));
    }
    license_from_manifest(&manifest, &package_dir)
}

/// The license fields of a `package.json`. `license` wins over the older
/// `licenses` list.
fn license_from_manifest(manifest: &Value, package_dir: &Path) -> DeclaredLicense {
    match manifest.get("license") {
        Some(Value::String(text)) => return license_text(text, package_dir),
        // The old object form: {"type": "MIT", "url": "..."}.
        Some(Value::Object(object)) => {
            return match object.get("type").and_then(Value::as_str) {
                Some(kind) => license_text(kind, package_dir),
                None => {
                    DeclaredLicense::Unreadable("\"license\" object without a type".to_string())
                }
            };
        }
        Some(Value::Null) | None => {}
        Some(_) => {
            return DeclaredLicense::Unreadable(
                "\"license\" is neither text nor an object".to_string(),
            );
        }
    }
    match manifest.get("licenses") {
        Some(Value::Array(list)) => match list.as_slice() {
            [] => DeclaredLicense::Missing,
            [only] => match only.get("type").and_then(Value::as_str).or(only.as_str()) {
                Some(kind) => license_text(kind, package_dir),
                None => {
                    DeclaredLicense::Unreadable("\"licenses\" entry without a type".to_string())
                }
            },
            // Several licenses, but nothing says whether all apply or one may
            // be chosen. Guessing either could be wrong.
            _ => DeclaredLicense::Unreadable(format!(
                "{} licenses in a \"licenses\" list, without AND or OR",
                list.len()
            )),
        },
        Some(Value::Null) | None => DeclaredLicense::Missing,
        Some(_) => DeclaredLicense::Unreadable("\"licenses\" is not a list".to_string()),
    }
}

/// One license value. "SEE LICENSE IN <file>" points to a file in the
/// package; anything else is an expression, checked later (npm's
/// "UNLICENSED" included, which normalization reports as proprietary).
fn license_text(text: &str, package_dir: &Path) -> DeclaredLicense {
    let text = text.trim();
    if text.is_empty() {
        return DeclaredLicense::Missing;
    }
    if let Some(file) = text.strip_prefix("SEE LICENSE IN ") {
        return match relative_inside(file.trim()) {
            Some(relative) => DeclaredLicense::File(package_dir.join(relative)),
            None => DeclaredLicense::Unreadable(format!(
                "license file path leaves the package folder: {}",
                file.trim()
            )),
        };
    }
    DeclaredLicense::Expression(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_from_key_takes_the_last_node_modules_part() {
        assert_eq!(name_from_key("node_modules/a"), Some("a"));
        assert_eq!(name_from_key("node_modules/a/node_modules/b"), Some("b"));
        assert_eq!(name_from_key("node_modules/@scope/c"), Some("@scope/c"));
        assert_eq!(name_from_key(""), None);
        assert_eq!(name_from_key("packages/app"), None);
    }

    #[test]
    fn license_fields_follow_the_agreed_rules() {
        let dir = Path::new("/pkg");
        let read =
            |json: &str| license_from_manifest(&serde_json::from_str(json).expect("json"), dir);
        assert_eq!(
            read(r#"{"license":"MIT"}"#),
            DeclaredLicense::Expression("MIT".into())
        );
        assert_eq!(
            read(r#"{"license":{"type":"ISC","url":"x"}}"#),
            DeclaredLicense::Expression("ISC".into())
        );
        assert_eq!(
            read(r#"{"licenses":[{"type":"BSD-2-Clause"}]}"#),
            DeclaredLicense::Expression("BSD-2-Clause".into())
        );
        assert!(matches!(
            read(r#"{"licenses":[{"type":"MIT"},{"type":"Apache-2.0"}]}"#),
            DeclaredLicense::Unreadable(reason) if reason.contains("without AND or OR")
        ));
        assert_eq!(
            read(r#"{"license":"SEE LICENSE IN LICENSE.txt"}"#),
            DeclaredLicense::File(dir.join("LICENSE.txt"))
        );
        assert!(matches!(
            read(r#"{"license":"SEE LICENSE IN ../../secret"}"#),
            DeclaredLicense::Unreadable(reason) if reason.contains("leaves the package folder")
        ));
        assert_eq!(read(r#"{"license":"  "}"#), DeclaredLicense::Missing);
        assert_eq!(read(r#"{"name":"x"}"#), DeclaredLicense::Missing);
        // `license` wins over `licenses`.
        assert_eq!(
            read(r#"{"license":"MIT","licenses":[{"type":"GPL-3.0-only"}]}"#),
            DeclaredLicense::Expression("MIT".into())
        );
    }
}
