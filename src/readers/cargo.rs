//! Reads Rust dependencies from `Cargo.lock` and the local Cargo cache.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::model::{DeclaredLicense, Ecosystem, RawDependency};
use crate::readers::{EcosystemReader, ReadError};

/// Reads a Cargo project's dependencies and what each one declares about its
/// license, using only `Cargo.lock` and the local Cargo cache.
#[derive(Debug, Clone)]
pub struct CargoReader {
    /// Cargo's home folder, e.g. `~/.cargo`. Holds `registry/` and `git/`.
    cargo_home: PathBuf,
}

impl CargoReader {
    /// Creates a reader that looks for cached packages under `cargo_home`.
    /// Tests pass a fixture folder here; real use passes `default_cargo_home()`.
    pub fn new(cargo_home: PathBuf) -> Self {
        Self { cargo_home }
    }

    /// Where Cargo keeps its cache on this machine: `CARGO_HOME` if set,
    /// otherwise `~/.cargo`. `None` if neither can be determined.
    pub fn default_cargo_home() -> Option<PathBuf> {
        match std::env::var_os("CARGO_HOME") {
            Some(home) if !home.is_empty() => Some(PathBuf::from(home)),
            _ => std::env::home_dir().map(|home| home.join(".cargo")),
        }
    }

    /// Every registry folder under `<cargo_home>/registry/src/`, sorted.
    /// If `registry/src` doesn't exist, nothing is cached yet: an empty list,
    /// not an error.
    fn registry_dirs(&self) -> Result<Vec<PathBuf>, ReadError> {
        let src = self.cargo_home.join("registry").join("src");
        let entries = match fs::read_dir(&src) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(ReadError::Io { path: src, source }),
        };
        let mut dirs = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|source| ReadError::Io {
                    path: src.clone(),
                    source,
                })?
                .path();
            if path.is_dir() {
                dirs.push(path);
            }
        }
        dirs.sort();
        Ok(dirs)
    }

    /// Looks up a git dependency in the cache.
    fn git_license(&self, _package: &LockedPackage, _url: &str, _commit: &str) -> DeclaredLicense {
        DeclaredLicense::Unreadable("git lookup not written yet (piece 4)".to_string())
    }
}

impl EcosystemReader for CargoReader {
    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Cargo
    }

    fn detect(&self, project: &Path) -> bool {
        project.join("Cargo.toml").is_file()
    }

    fn read(&self, project: &Path) -> Result<Vec<RawDependency>, ReadError> {
        let lock_path = project.join("Cargo.lock");
        if !lock_path.is_file() {
            return Err(ReadError::MissingLockfile {
                path: lock_path,
                hint: "run `cargo generate-lockfile` to create it",
            });
        }
        let lockfile: Lockfile = read_toml(&lock_path)?;
        let own = own_package_names(project)?;
        let registries = self.registry_dirs()?;

        let mut deps = Vec::new();
        for package in lockfile.package {
            let declared = match classify(package.source.as_deref()) {
                Source::Local if own.contains(&package.name) => continue,
                Source::Local => DeclaredLicense::LocalPath,
                Source::Registry => registry_license(&registries, &package),
                Source::Git { url, commit } => self.git_license(&package, &url, &commit),
                Source::Unknown(raw) => {
                    DeclaredLicense::Unreadable(format!("unknown source kind in Cargo.lock: {raw}"))
                }
            };
            deps.push(RawDependency {
                name: package.name,
                version: package.version,
                ecosystem: Ecosystem::Cargo,
                declared,
            });
        }
        Ok(deps)
    }
}

/// The parts of `Cargo.lock` licheck needs. Other fields are ignored.
#[derive(Debug, Deserialize)]
struct Lockfile {
    #[serde(default)]
    package: Vec<LockedPackage>,
}

/// One `[[package]]` entry in `Cargo.lock`.
#[derive(Debug, Deserialize)]
struct LockedPackage {
    name: String,
    version: String,
    source: Option<String>,
}

/// Where a locked package comes from, according to its `source` line.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    /// A package registry such as crates.io.
    Registry,
    /// A git repository. `commit` is the full commit ID Cargo locked.
    Git { url: String, commit: String },
    /// No `source` line: a workspace member or a path dependency.
    Local,
    /// A source kind licheck doesn't know. Holds the raw text.
    Unknown(String),
}

/// Sorts a `source` value from `Cargo.lock` into a `Source`.
fn classify(source: Option<&str>) -> Source {
    let Some(source) = source else {
        return Source::Local;
    };
    if source.starts_with("registry+") || source.starts_with("sparse+") {
        Source::Registry
    } else if let Some(rest) = source.strip_prefix("git+") {
        match rest.rsplit_once('#') {
            Some((url, commit)) => Source::Git {
                url: url.to_string(),
                commit: commit.to_string(),
            },
            None => Source::Unknown(source.to_string()),
        }
    } else {
        Source::Unknown(source.to_string())
    }
}

/// Finds a registry package's `Cargo.toml` in the cache and turns its license
/// fields into a `DeclaredLicense`.
fn registry_license(registry_dirs: &[PathBuf], package: &LockedPackage) -> DeclaredLicense {
    let folder = format!("{}-{}", package.name, package.version);
    let mut copies = Vec::new();
    for registry in registry_dirs {
        let package_dir = registry.join(&folder);
        let manifest = package_dir.join("Cargo.toml");
        if manifest.is_file() {
            match read_toml::<PackageManifest>(&manifest) {
                Ok(parsed) => copies.push((package_dir, parsed.package)),
                Err(error) => return DeclaredLicense::Unreadable(error.to_string()),
            }
        }
    }
    let Some((package_dir, fields)) = copies.first() else {
        return DeclaredLicense::NotInCache;
    };
    if copies.iter().any(|(_, other)| other != fields) {
        return DeclaredLicense::Unreadable(format!(
            "{folder} is cached in {} registries with different license fields",
            copies.len()
        ));
    }
    declared_from_fields(package_dir, fields)
}

/// Turns `license` / `license-file` into a `DeclaredLicense`. If both are set,
/// `license` wins. An empty value counts as not set.
fn declared_from_fields(package_dir: &Path, fields: &LicenseFields) -> DeclaredLicense {
    let license = fields.license.as_deref().filter(|l| !l.trim().is_empty());
    let license_file = fields
        .license_file
        .as_deref()
        .filter(|f| !f.trim().is_empty());
    match (license, license_file) {
        (Some(expression), _) => DeclaredLicense::Expression(expression.to_string()),
        (None, Some(file)) => DeclaredLicense::File(package_dir.join(file)),
        (None, None) => DeclaredLicense::Missing,
    }
}

/// The parts of a cached package's `Cargo.toml` that carry its license.
#[derive(Debug, Deserialize)]
struct PackageManifest {
    package: LicenseFields,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct LicenseFields {
    license: Option<String>,
    #[serde(rename = "license-file")]
    license_file: Option<String>,
}

/// The parts of a `Cargo.toml` needed to find the workspace's own packages.
#[derive(Debug, Deserialize)]
struct Manifest {
    package: Option<ManifestPackage>,
    workspace: Option<ManifestWorkspace>,
}

#[derive(Debug, Deserialize)]
struct ManifestPackage {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ManifestWorkspace {
    #[serde(default)]
    members: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
}

/// Names of the project's own packages: the root package plus every
/// `[workspace].members` entry licheck can find. These are left out of the report.
fn own_package_names(project: &Path) -> Result<HashSet<String>, ReadError> {
    let root: Manifest = read_toml(&project.join("Cargo.toml"))?;
    let mut names = HashSet::new();
    if let Some(package) = root.package {
        names.insert(package.name);
    }
    let Some(workspace) = root.workspace else {
        return Ok(names);
    };

    let excluded: Vec<PathBuf> = workspace.exclude.iter().map(|e| project.join(e)).collect();
    for pattern in &workspace.members {
        for dir in expand_member(project, pattern) {
            if excluded.contains(&dir) {
                continue;
            }
            // A member that can't be read stays out of `names`. It is then
            // reported as a local package instead of being hidden.
            if let Ok(Manifest {
                package: Some(package),
                ..
            }) = read_toml(&dir.join("Cargo.toml"))
            {
                names.insert(package.name);
            }
        }
    }
    Ok(names)
}

/// Turns one `[workspace].members` entry into folders. Supports plain paths
/// and one `*` in the last part, e.g. "crates/*" or "crates/lib-*". Any other
/// pattern finds nothing, so those packages are reported, not hidden.
fn expand_member(project: &Path, pattern: &str) -> Vec<PathBuf> {
    let (parent, last) = match pattern.rsplit_once('/') {
        Some((parent, last)) => (parent, last),
        None => ("", pattern),
    };
    if !last.contains('*') {
        return vec![project.join(pattern)];
    }
    let Some((prefix, suffix)) = last.split_once('*') else {
        return Vec::new();
    };
    if parent.contains('*') || suffix.contains('*') {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(project.join(parent)) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.len() >= prefix.len() + suffix.len()
                        && name.starts_with(prefix)
                        && name.ends_with(suffix)
                })
        })
        .collect()
}

/// Reads a TOML file into `T`, turning failures into `ReadError`.
fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<T, ReadError> {
    let text = fs::read_to_string(path).map_err(|source| ReadError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&text).map_err(|error| ReadError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })
}
