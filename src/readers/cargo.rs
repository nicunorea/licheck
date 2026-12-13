//! Reads Rust dependencies from `Cargo.lock` and the local Cargo cache.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::model::{DeclaredLicense, Ecosystem, RawDependency};
use crate::readers::{EcosystemReader, ReadError, Reading};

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
    /// otherwise `~/.cargo`. An error, with the reason, if `CARGO_HOME` is a
    /// relative path or there is no home folder.
    pub fn default_cargo_home() -> Result<PathBuf, String> {
        super::cache_root(
            "CARGO_HOME",
            std::env::var_os("CARGO_HOME"),
            std::env::home_dir(),
            &[".cargo"],
        )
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

    /// Every checkout folder `<cargo_home>/git/checkouts/<repo>-<hash>/<short id>/`,
    /// sorted. If `git/checkouts` doesn't exist, there are none: an empty list,
    /// not an error.
    fn git_checkout_dirs(&self) -> Result<Vec<PathBuf>, ReadError> {
        let root = self.cargo_home.join("git").join("checkouts");
        let repos = match fs::read_dir(&root) {
            Ok(repos) => repos,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(ReadError::Io { path: root, source }),
        };
        let mut dirs = Vec::new();
        for repo in repos.flatten() {
            let Ok(revisions) = fs::read_dir(repo.path()) else {
                continue;
            };
            for revision in revisions.flatten() {
                if revision.path().is_dir() {
                    dirs.push(revision.path());
                }
            }
        }
        dirs.sort();
        Ok(dirs)
    }
}

impl EcosystemReader for CargoReader {
    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Cargo
    }

    fn detect(&self, project: &Path) -> bool {
        project.join("Cargo.toml").is_file()
    }

    fn read(&self, project: &Path) -> Result<Reading, ReadError> {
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
        let checkouts = self.git_checkout_dirs()?;

        let mut deps = Vec::new();
        for package in lockfile.package {
            let declared = match classify(package.source.as_deref()) {
                Source::Local if own.contains(&package.name) => continue,
                Source::Local => DeclaredLicense::LocalPath,
                Source::Registry { url } => match registry_folder_hosts(&url) {
                    Some(hosts) => {
                        registry_license(&folders_for_hosts(&registries, &hosts), &package)
                    }
                    None => DeclaredLicense::Unreadable(format!(
                        "registry URL in Cargo.lock has no host: {url}"
                    )),
                },
                Source::Git { url, commit } => git_license(&checkouts, &package, &url, &commit),
                Source::Unknown(raw) => {
                    DeclaredLicense::Unreadable(format!("unknown source kind in Cargo.lock: {raw}"))
                }
            };
            deps.push(RawDependency {
                name: package.name,
                version: package.version,
                ecosystem: Ecosystem::Cargo,
                source: package.source,
                declared,
            });
        }
        Ok(deps.into())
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
    /// A package registry such as crates.io. `url` is the index URL from the
    /// `source` line, without the `registry+` / `sparse+` prefix.
    Registry { url: String },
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
    if let Some(url) = source
        .strip_prefix("registry+")
        .or_else(|| source.strip_prefix("sparse+"))
    {
        Source::Registry {
            url: url.to_string(),
        }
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

/// The crates.io index as `Cargo.lock` names it, whichever protocol Cargo
/// used to download from it.
const CRATES_IO_INDEX: &str = "https://github.com/rust-lang/crates.io-index";

/// Host names a registry's cache folders can start with. Cargo names each
/// folder `<host>-<hash>`, e.g. `index.crates.io-1949cf8c6b5b557f`. The hash
/// is ignored on purpose: it is a Cargo internal and has changed between
/// Cargo versions. `None` if the URL has no `://`.
fn registry_folder_hosts(index_url: &str) -> Option<Vec<String>> {
    if index_url == CRATES_IO_INDEX {
        // The sparse index (Cargo's default since 1.70), or the older git index.
        return Some(vec![
            "index.crates.io".to_string(),
            "github.com".to_string(),
        ]);
    }
    url_host(index_url).map(|host| vec![host])
}

/// The host of a URL such as `https://user@Host.example:8080/path`, lowercased
/// (`host.example`). A URL without a host (`file:///...`) gives `_empty`, the
/// name Cargo uses for it. `None` if the text has no `://`.
fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host_port.strip_prefix('[') {
        // An IPv6 address such as `[::1]:8080` keeps its brackets.
        Some(v6) => format!("[{}]", v6.split(']').next().unwrap_or("")),
        None => host_port.split(':').next().unwrap_or("").to_string(),
    };
    Some(if host.is_empty() {
        "_empty".to_string()
    } else {
        host.to_lowercase()
    })
}

/// The registry folders named `<one of hosts>-<hash>`. Splits at the last
/// dash, so hosts that contain dashes still match.
fn folders_for_hosts(registry_dirs: &[PathBuf], hosts: &[String]) -> Vec<PathBuf> {
    registry_dirs
        .iter()
        .filter(|dir| {
            dir.file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.rsplit_once('-'))
                .is_some_and(|(host, _)| hosts.iter().any(|h| h == host))
        })
        .cloned()
        .collect()
}

/// Finds a registry package's `Cargo.toml` in the cache and turns its license
/// fields into a `DeclaredLicense`. `registry_dirs` must hold only the cache
/// folders of the registry the package was locked from, so a same-named
/// package from another registry is never used.
fn registry_license(registry_dirs: &[PathBuf], package: &LockedPackage) -> DeclaredLicense {
    let folder = format!("{}-{}", package.name, package.version);
    let mut copies = Vec::new();
    for registry in registry_dirs {
        let package_dir = registry.join(&folder);
        let manifest = package_dir.join("Cargo.toml");
        // Cargo writes `.cargo-ok` after unpacking a crate. Without it the
        // unpacking didn't finish, so the copy doesn't count. Any content is
        // accepted: older Cargo versions wrote an empty file or "ok".
        if manifest.is_file() && package_dir.join(".cargo-ok").is_file() {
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
            "{folder} is cached in {} folders of its registry with different license fields",
            copies.len()
        ));
    }
    declared_from(
        fields.license.as_deref(),
        fields.license_file.as_deref(),
        package_dir,
    )
}

/// Turns `license` / `license-file` into a `DeclaredLicense`. If both are set,
/// `license` wins. An empty value counts as not set. `file_base` is the folder
/// the license file path is relative to.
fn declared_from(
    license: Option<&str>,
    license_file: Option<&str>,
    file_base: &Path,
) -> DeclaredLicense {
    let license = license.filter(|l| !l.trim().is_empty());
    let license_file = license_file.filter(|f| !f.trim().is_empty());
    match (license, license_file) {
        (Some(expression), _) => DeclaredLicense::Expression(expression.to_string()),
        (None, Some(file)) => DeclaredLicense::File(file_base.join(file)),
        (None, None) => DeclaredLicense::Missing,
    }
}

/// Finds a git package in its checkout and turns its license fields into a
/// `DeclaredLicense`, following `license.workspace = true` to the workspace root.
fn git_license(
    checkouts: &[PathBuf],
    package: &LockedPackage,
    url: &str,
    commit: &str,
) -> DeclaredLicense {
    // A checkout folder is named after the start of the commit ID (7+ characters).
    // Without `.cargo-ok`, Cargo didn't finish the checkout, so it doesn't count.
    let matching: Vec<&PathBuf> = checkouts
        .iter()
        .filter(|dir| {
            dir.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|short| short.len() >= 7 && commit.starts_with(short))
                && dir.join(".cargo-ok").is_file()
        })
        .collect();
    if matching.is_empty() {
        return DeclaredLicense::NotInCache;
    }

    let mut results = Vec::new();
    for checkout in matching {
        let mut manifests = Vec::new();
        find_manifests(checkout, &mut manifests);
        for manifest_path in manifests {
            let Ok(manifest) = read_toml::<GitManifest>(&manifest_path) else {
                continue;
            };
            let Some(found) = manifest.package else {
                continue;
            };
            if found.name != package.name {
                continue;
            }
            let crate_dir = manifest_path.parent().unwrap_or(checkout);
            let root = workspace_root(crate_dir, checkout);
            // Cargo only builds a crate whose version matches the lockfile, so a copy
            // with another version (e.g. a vendored one) can't be it. A version
            // licheck can't work out keeps the copy in the running.
            if git_version(&found, root.as_ref()).is_some_and(|version| version != package.version)
            {
                continue;
            }
            results.push(git_declared(&found, crate_dir, root.as_ref()));
        }
    }

    match results.as_slice() {
        [] => DeclaredLicense::Unreadable(format!(
            "no readable crate named {} {} in the checkout of {url} at {commit}",
            package.name, package.version
        )),
        [first, rest @ ..] if rest.iter().all(|other| other == first) => first.clone(),
        _ => DeclaredLicense::Unreadable(format!(
            "{} crates named {} in the checkout of {url}, with different license fields",
            results.len(),
            package.name
        )),
    }
}

/// Every `Cargo.toml` under `dir`. Skips hidden folders (such as `.git`),
/// `target`, and symbolic links, so the search never leaves the checkout.
fn find_manifests(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // `file_type` does not follow symbolic links: a link is neither a
        // plain folder nor a plain file here, so it is skipped.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if file_type.is_dir() {
            if !name.starts_with('.') && name != "target" {
                find_manifests(&entry.path(), found);
            }
        } else if file_type.is_file() && name == "Cargo.toml" {
            found.push(entry.path());
        }
    }
}

/// A git crate's version, following `version.workspace = true` to the
/// workspace root. No `version` field means "0.0.0", as in Cargo 1.75 and
/// later. `None` if the version can't be worked out.
fn git_version(package: &GitPackage, root: Option<&WorkspaceRoot>) -> Option<String> {
    match &package.version {
        None => Some("0.0.0".to_string()),
        Some(MaybeInherited::Value(version)) => Some(version.clone()),
        Some(MaybeInherited::Inherited { workspace: true }) => {
            root.and_then(|root| root.version.clone())
        }
        Some(MaybeInherited::Inherited { workspace: false }) => None,
    }
}

/// Resolves a git crate's license fields, taking inherited values from the
/// workspace root, then applies the same rules as for registry packages.
fn git_declared(
    package: &GitPackage,
    crate_dir: &Path,
    root: Option<&WorkspaceRoot>,
) -> DeclaredLicense {
    let license = match &package.license {
        None => None,
        Some(MaybeInherited::Value(value)) => Some(value.clone()),
        Some(MaybeInherited::Inherited { workspace: true }) => {
            match root.and_then(|root| root.license.clone()) {
                Some(value) => Some(value),
                None => {
                    return DeclaredLicense::Unreadable(
                        "license.workspace = true, but no workspace root with a license was found"
                            .to_string(),
                    );
                }
            }
        }
        Some(MaybeInherited::Inherited { workspace: false }) => {
            return DeclaredLicense::Unreadable("license has workspace = false".to_string());
        }
    };

    let (license_file, file_base) = match &package.license_file {
        None => (None, crate_dir.to_path_buf()),
        Some(MaybeInherited::Value(file)) => (Some(file.clone()), crate_dir.to_path_buf()),
        Some(MaybeInherited::Inherited { workspace: true }) => match root {
            Some(WorkspaceRoot {
                dir,
                license_file: Some(file),
                ..
            }) => (Some(file.clone()), dir.clone()),
            _ => {
                return DeclaredLicense::Unreadable(
                    "license-file.workspace = true, but no workspace root with a license-file was found"
                        .to_string(),
                );
            }
        },
        Some(MaybeInherited::Inherited { workspace: false }) => {
            return DeclaredLicense::Unreadable("license-file has workspace = false".to_string());
        }
    };

    declared_from(license.as_deref(), license_file.as_deref(), &file_base)
}

/// The values a workspace root shares through `[workspace.package]`.
struct WorkspaceRoot {
    dir: PathBuf,
    version: Option<String>,
    license: Option<String>,
    license_file: Option<String>,
}

/// The nearest `Cargo.toml` with a `[workspace]` table, starting at `crate_dir`
/// and walking up, but never above `checkout`.
fn workspace_root(crate_dir: &Path, checkout: &Path) -> Option<WorkspaceRoot> {
    let mut dir = crate_dir;
    loop {
        if let Ok(GitManifest {
            workspace: Some(workspace),
            ..
        }) = read_toml::<GitManifest>(&dir.join("Cargo.toml"))
        {
            let shared = workspace.package.unwrap_or_default();
            return Some(WorkspaceRoot {
                dir: dir.to_path_buf(),
                version: shared.version,
                license: shared.license,
                license_file: shared.license_file,
            });
        }
        if dir == checkout {
            return None;
        }
        dir = dir.parent()?;
    }
}

/// A version or license field in a `Cargo.toml` that Cargo has not
/// normalized: either a value, or `{ workspace = true }` meaning "use the
/// workspace root's value".
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MaybeInherited {
    Value(String),
    Inherited { workspace: bool },
}

/// The parts of a `Cargo.toml` in a git checkout that licheck needs.
#[derive(Debug, Deserialize)]
struct GitManifest {
    package: Option<GitPackage>,
    workspace: Option<GitWorkspace>,
}

#[derive(Debug, Deserialize)]
struct GitPackage {
    name: String,
    version: Option<MaybeInherited>,
    license: Option<MaybeInherited>,
    #[serde(rename = "license-file")]
    license_file: Option<MaybeInherited>,
}

#[derive(Debug, Deserialize)]
struct GitWorkspace {
    package: Option<WorkspacePackage>,
}

/// `[workspace.package]`: values member crates can inherit.
#[derive(Debug, Default, Deserialize)]
struct WorkspacePackage {
    version: Option<String>,
    license: Option<String>,
    #[serde(rename = "license-file")]
    license_file: Option<String>,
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
    if !pattern.contains('*') {
        return vec![project.join(pattern)];
    }
    let (parent, last) = match pattern.rsplit_once('/') {
        Some((parent, last)) => (parent, last),
        None => ("", pattern),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_no_source_is_local() {
        assert_eq!(classify(None), Source::Local);
    }

    #[test]
    fn classify_registries() {
        assert_eq!(
            classify(Some(
                "registry+https://github.com/rust-lang/crates.io-index"
            )),
            Source::Registry {
                url: CRATES_IO_INDEX.to_string()
            }
        );
        assert_eq!(
            classify(Some("sparse+https://example.com/index/")),
            Source::Registry {
                url: "https://example.com/index/".to_string()
            }
        );
    }

    #[test]
    fn url_host_handles_common_shapes() {
        let host = |url| url_host(url).expect("has a host part");
        assert_eq!(host("https://example.com/index/"), "example.com");
        assert_eq!(host("https://user@Example.COM:8080/x"), "example.com");
        assert_eq!(host("ssh://git@example.com/repo.git"), "example.com");
        assert_eq!(host("https://example.com?x=1"), "example.com");
        assert_eq!(host("https://[::1]:8080/index"), "[::1]");
        assert_eq!(host("file:///srv/index"), "_empty");
        assert_eq!(url_host("not a url"), None);
    }

    #[test]
    fn crates_io_maps_to_sparse_and_git_index_folders() {
        assert_eq!(
            registry_folder_hosts(CRATES_IO_INDEX),
            Some(vec![
                "index.crates.io".to_string(),
                "github.com".to_string()
            ])
        );
        assert_eq!(
            registry_folder_hosts("https://example.com/index/"),
            Some(vec!["example.com".to_string()])
        );
    }

    #[test]
    fn folders_for_hosts_matches_host_before_last_dash() {
        let dirs = [
            PathBuf::from("src/my-registry.example-0123456789abcdef"),
            PathBuf::from("src/registry.example-0123456789abcdef"),
            PathBuf::from("src/index.crates.io-1949cf8c6b5b557f"),
        ];
        assert_eq!(
            folders_for_hosts(&dirs, &["my-registry.example".to_string()]),
            [PathBuf::from("src/my-registry.example-0123456789abcdef")]
        );
        assert!(folders_for_hosts(&dirs, &["example".to_string()]).is_empty());
    }

    #[test]
    fn classify_git_keeps_query_in_url_and_splits_commit() {
        assert_eq!(
            classify(Some("git+https://example.com/repo?branch=main#abc1234def")),
            Source::Git {
                url: "https://example.com/repo?branch=main".to_string(),
                commit: "abc1234def".to_string(),
            }
        );
    }

    #[test]
    fn classify_git_without_commit_is_unknown() {
        assert_eq!(
            classify(Some("git+https://example.com/repo")),
            Source::Unknown("git+https://example.com/repo".to_string())
        );
    }

    #[test]
    fn classify_other_prefix_is_unknown() {
        assert_eq!(
            classify(Some("svn+https://example.com/x")),
            Source::Unknown("svn+https://example.com/x".to_string())
        );
    }

    /// The workspace fixture project, which has `crates/{a,b,excluded}`,
    /// `tools/cli` and `extras/deep/extra`.
    fn workspace_fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cargo/projects/workspace")
    }

    /// `expand_member` results as folder names relative to the project, sorted.
    fn expand(pattern: &str) -> Vec<String> {
        let project = workspace_fixture();
        let mut dirs: Vec<String> = expand_member(&project, pattern)
            .iter()
            .map(|dir| {
                dir.strip_prefix(&project)
                    .expect("result is inside the project")
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        dirs.sort();
        dirs
    }

    #[test]
    fn expand_plain_path_is_returned_as_is() {
        assert_eq!(expand("tools/cli"), ["tools/cli"]);
    }

    #[test]
    fn expand_star_lists_folders() {
        assert_eq!(
            expand("crates/*"),
            ["crates/a", "crates/b", "crates/excluded"]
        );
    }

    #[test]
    fn expand_star_with_prefix_and_suffix() {
        assert_eq!(expand("crates/ex*ed"), ["crates/excluded"]);
        assert_eq!(expand("tools/c*"), ["tools/cli"]);
    }

    #[test]
    fn expand_unsupported_patterns_find_nothing() {
        assert!(expand("extras/**").is_empty());
        assert!(expand("*/cli").is_empty());
        assert!(expand("crates/*/*").is_empty());
    }

    #[test]
    fn expand_missing_folder_finds_nothing() {
        assert!(expand("nowhere/*").is_empty());
    }
}
