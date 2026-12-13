//! Reads .NET dependencies from NuGet lock or restore files and the local
//! NuGet packages folder.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::model::{DeclaredLicense, Ecosystem, RawDependency};
use crate::readers::{
    EcosystemReader, ReadError, Reading, parse_error, read_json, read_limited, relative_inside,
};

/// Real `.nuspec` files are a few KB. Larger ones are not read.
const MAX_NUSPEC_BYTES: u64 = 1024 * 1024;

/// `.nupkg.metadata` is a few hundred bytes; anything far larger is not one.
const MAX_METADATA_BYTES: u64 = 64 * 1024;

/// A `packages.config` far larger than this is not a package list.
const MAX_PACKAGES_CONFIG_BYTES: u64 = 1024 * 1024;

/// Project files and `Directory.Build.*` files are rarely over a few hundred
/// KB. Larger ones are not read, and the project is reported, not skipped.
const MAX_PROJECT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// File extensions of the project types NuGet restores.
const PROJECT_EXTENSIONS: [&str; 3] = ["csproj", "fsproj", "vbproj"];

/// File extensions of solution files.
const SOLUTION_EXTENSIONS: [&str; 2] = ["sln", "slnx"];

/// Reads a .NET solution's or project's NuGet dependencies and what each one
/// declares about its license, using only lock or restore files and the local
/// NuGet packages folder.
#[derive(Debug, Clone)]
pub struct NuGetReader {
    /// NuGet's global packages folder, e.g. `~/.nuget/packages`.
    packages_root: PathBuf,
}

impl NuGetReader {
    /// Creates a reader that looks for packages under `packages_root`.
    /// Tests pass a fixture folder here; real use passes `default_packages_root()`.
    pub fn new(packages_root: PathBuf) -> Self {
        Self { packages_root }
    }

    /// Where NuGet keeps its packages on this machine: `NUGET_PACKAGES` if
    /// set, otherwise `~/.nuget/packages`. An error, with the reason, if
    /// `NUGET_PACKAGES` is a relative path or there is no home folder.
    /// A `globalPackagesFolder` setting in `nuget.config` is not read.
    pub fn default_packages_root() -> Result<PathBuf, String> {
        super::cache_root(
            "NUGET_PACKAGES",
            std::env::var_os("NUGET_PACKAGES"),
            std::env::home_dir(),
            &[".nuget", "packages"],
        )
    }

    /// Finds one package in the packages folder and turns its `.nuspec` into
    /// a `DeclaredLicense`.
    /// Also returns the feed the package was downloaded from, if known.
    fn package_license(&self, id: &str, version: &str) -> (DeclaredLicense, Option<String>) {
        if !is_plain_name(id) || !is_plain_name(version) {
            let reason = format!("package id or version is not a plain name: {id} {version}");
            return (DeclaredLicense::Unreadable(reason), None);
        }
        // NuGet names folders with the lowercase id and the normalized
        // version, so "1.2.3.0" in a packages.config is in "1.2.3".
        let id_lower = id.to_lowercase();
        let package_dir = self
            .packages_root
            .join(&id_lower)
            .join(normalize_version(version));
        // NuGet writes `.nupkg.metadata` last. Without it, the package was
        // never fully extracted, so it doesn't count.
        let metadata_path = package_dir.join(".nupkg.metadata");
        if !metadata_path.is_file() {
            return (DeclaredLicense::NotInCache, None);
        }
        let source = read_limited(&metadata_path, MAX_METADATA_BYTES)
            .ok()
            .and_then(|text| metadata_source(&text));
        let nuspec_path = package_dir.join(format!("{id_lower}.nuspec"));
        let declared = match read_limited(&nuspec_path, MAX_NUSPEC_BYTES) {
            Ok(text) => declared_from_nuspec(&text, id, version, &package_dir),
            Err(reason) => DeclaredLicense::Unreadable(reason),
        };
        (declared, source)
    }
}

impl EcosystemReader for NuGetReader {
    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::NuGet
    }

    fn detect(&self, project: &Path) -> bool {
        let Ok(entries) = fs::read_dir(project) else {
            return false;
        };
        entries.flatten().any(|entry| {
            let path = entry.path();
            path.is_file()
                && (has_extension(&path, &PROJECT_EXTENSIONS)
                    || has_extension(&path, &SOLUTION_EXTENSIONS))
        })
    }

    fn read(&self, project: &Path) -> Result<Reading, ReadError> {
        let mut project_files = Vec::new();
        find_project_files(project, &mut project_files);
        if project_files.is_empty() {
            return Err(ReadError::NoProjects {
                path: project.to_path_buf(),
            });
        }
        project_files.sort();

        // NuGet ids and versions are case-insensitive, and "1.2.3.0" is
        // "1.2.3". The first spelling seen wins.
        let mut seen = HashSet::new();
        let mut reading = Reading::default();
        let mut skipped = Vec::new();
        let mut any_read = false;
        // One project that can't be read doesn't hide the others: its error
        // is reported with whatever the other projects declare.
        for project_file in &project_files {
            let packages = match locked_packages(project_file, project) {
                Ok(Some(packages)) => packages,
                Ok(None) => {
                    skipped.push(project_file);
                    continue;
                }
                Err(error) => {
                    reading.failures.push(error);
                    continue;
                }
            };
            any_read = true;
            for (id, version) in packages {
                if !seen.insert((id.to_lowercase(), normalize_version(&version))) {
                    continue;
                }
                let (declared, source) = self.package_license(&id, &version);
                reading.dependencies.push(RawDependency {
                    name: id,
                    version,
                    ecosystem: Ecosystem::NuGet,
                    source,
                    declared,
                });
            }
        }
        // Nothing else to show: the one error is the whole result.
        if !any_read && skipped.is_empty() && reading.failures.len() == 1 {
            return Err(reading.failures.remove(0));
        }
        if !skipped.is_empty() {
            reading.notes.push(skipped_note(&skipped, project));
        }
        Ok(reading)
    }
}

/// The note for projects skipped because they use no NuGet packages, naming
/// each one relative to the checked folder.
fn skipped_note(skipped: &[&PathBuf], root: &Path) -> String {
    let names: Vec<String> = skipped
        .iter()
        .map(|path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        })
        .collect();
    let (count, verb) = match names.len() {
        1 => ("1 project uses".to_string(), "was"),
        n => (format!("{n} projects use"), "were"),
    };
    format!(
        "{count} no NuGet packages and {verb} skipped: {}. These are old-style \
         projects with no packages.config, no PackageReference and no HintPath into \
         a packages folder. Files they import aren't checked, except \
         Directory.Build.props and Directory.Build.targets.",
        names.join(", ")
    )
}

/// Every project file under `dir`. Skips `bin`, `obj`, `node_modules`,
/// hidden folders and symbolic links.
fn find_project_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // `file_type` does not follow symbolic links, so links are skipped.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.') && !["bin", "obj", "node_modules"].contains(&name.as_ref()) {
                find_project_files(&path, found);
            }
        } else if file_type.is_file() && has_extension(&path, &PROJECT_EXTENSIONS) {
            found.push(path);
        }
    }
}

/// The feed a package was downloaded from, from its `.nupkg.metadata`.
/// `None` if the file isn't valid JSON or has no `source`: the source is
/// shown for information only, so a missing one isn't an error.
fn metadata_source(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Metadata {
        source: Option<String>,
    }
    serde_json::from_str::<Metadata>(text)
        .ok()
        .and_then(|metadata| metadata.source)
        .filter(|source| !source.trim().is_empty())
}

/// True if `path` ends in one of `extensions`, ignoring case.
fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// The `(id, version)` of every package one project depends on, from its
/// `packages.lock.json`, its restore output `project.assets.json`, or its
/// `packages.config`. The project's own project references are left out.
/// `None` if the project can't use NuGet packages at all (see
/// `uses_no_packages`). `root` is the folder being checked: the artifacts
/// folder is looked for up to it, not beyond.
fn locked_packages(
    project_file: &Path,
    root: &Path,
) -> Result<Option<Vec<(String, String)>>, ReadError> {
    let dir = project_file.parent().unwrap_or(Path::new("."));
    let lock_path = dir.join("packages.lock.json");
    if lock_path.is_file() {
        return lock_file_packages(&lock_path).map(Some);
    }
    let project_name = project_file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let candidates = [
        Some(dir.join("obj").join("project.assets.json")),
        artifacts_assets_file(dir, root, project_name),
    ];
    if let Some(assets_path) = newest_file(candidates.into_iter().flatten()) {
        return assets_file_packages(&assets_path, project_name).map(Some);
    }
    // Legacy .NET Framework projects. Checked last, so a project moved to
    // PackageReference is read from its restore output even if an old
    // packages.config was left behind.
    let config_path = dir.join("packages.config");
    if config_path.is_file() {
        return packages_config_packages(&config_path).map(Some);
    }
    if uses_no_packages(project_file) {
        return Ok(None);
    }
    Err(ReadError::MissingLockfile {
        path: lock_path,
        hint: "run `dotnet restore`; licheck reads obj/project.assets.json, \
               artifacts/obj/<project>/project.assets.json (UseArtifactsOutput), \
               or a packages.lock.json next to the project",
    })
}

/// The restore output in the .NET artifacts layout (`UseArtifactsOutput`):
/// `artifacts/obj/<project name>/project.assets.json`, where `artifacts` sits
/// next to the `Directory.Build.props` that turned it on. Looks in the
/// project's folder and each parent up to `root`, nearest first. A custom
/// `ArtifactsPath` elsewhere is not found.
fn artifacts_assets_file(dir: &Path, root: &Path, project_name: &str) -> Option<PathBuf> {
    if project_name.is_empty() {
        return None;
    }
    for folder in dir.ancestors() {
        let candidate = folder
            .join("artifacts")
            .join("obj")
            .join(project_name)
            .join("project.assets.json");
        if candidate.is_file() {
            return Some(candidate);
        }
        if folder == root || !folder.starts_with(root) {
            break;
        }
    }
    None
}

/// The most recently written of the files that exist. Restore rewrites its
/// output each time, so after a switch to the artifacts layout the old
/// `obj` copy is the older one. On a tie, or if a date can't be read, the
/// first file wins.
fn newest_file(paths: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    let mut newest: Option<(PathBuf, Option<std::time::SystemTime>)> = None;
    for path in paths.filter(|path| path.is_file()) {
        let modified = fs::metadata(&path).and_then(|meta| meta.modified()).ok();
        let newer = match &newest {
            None => true,
            Some((_, best)) => matches!((modified, best), (Some(this), Some(best)) if this > *best),
        };
        if newer {
            newest = Some((path, modified));
        }
    }
    newest.map(|(path, _)| path)
}

/// `packages.lock.json`: target framework (or "framework/runtime") → package id → entry.
#[derive(Debug, Deserialize)]
struct LockFile {
    version: u32,
    #[serde(default)]
    dependencies: BTreeMap<String, BTreeMap<String, LockEntry>>,
}

#[derive(Debug, Deserialize)]
struct LockEntry {
    #[serde(rename = "type")]
    kind: String,
    resolved: Option<String>,
}

fn lock_file_packages(path: &Path) -> Result<Vec<(String, String)>, ReadError> {
    let lock: LockFile = read_json(path)?;
    if !matches!(lock.version, 1 | 2) {
        return Err(parse_error(
            path,
            format!("unsupported lock file version {}", lock.version),
        ));
    }
    let mut packages = Vec::new();
    for entries in lock.dependencies.into_values() {
        for (id, entry) in entries {
            // "Project" is one of the solution's own projects. Every other
            // type (Direct, Transitive, CentralTransitive, or one added
            // later) is a package.
            if entry.kind.eq_ignore_ascii_case("project") {
                continue;
            }
            let Some(version) = entry.resolved else {
                return Err(parse_error(path, format!("{id} has no resolved version")));
            };
            packages.push((id, version));
        }
    }
    Ok(packages)
}

/// `project.assets.json`: the parts licheck needs.
#[derive(Debug, Deserialize)]
struct AssetsFile {
    version: u32,
    #[serde(default)]
    libraries: BTreeMap<String, AssetsLibrary>,
    #[serde(default)]
    project: Option<AssetsProject>,
}

#[derive(Debug, Deserialize)]
struct AssetsProject {
    restore: Option<AssetsRestore>,
}

#[derive(Debug, Deserialize)]
struct AssetsRestore {
    #[serde(rename = "projectName")]
    project_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AssetsLibrary {
    #[serde(rename = "type")]
    kind: String,
}

/// Reads an assets file, checking it was written for `project_name`: a file
/// left from another project (e.g. a renamed one) is an error, not read.
fn assets_file_packages(
    path: &Path,
    project_name: &str,
) -> Result<Vec<(String, String)>, ReadError> {
    let assets: AssetsFile = read_json(path)?;
    if assets.version != 3 {
        return Err(parse_error(
            path,
            format!("unsupported assets file version {}", assets.version),
        ));
    }
    let recorded = assets
        .project
        .and_then(|project| project.restore)
        .and_then(|restore| restore.project_name);
    if let Some(recorded) = recorded
        && !recorded.eq_ignore_ascii_case(project_name)
    {
        return Err(parse_error(
            path,
            format!("written for project {recorded}, not {project_name}; run `dotnet restore`"),
        ));
    }
    let mut packages = Vec::new();
    for (key, library) in assets.libraries {
        if library.kind.eq_ignore_ascii_case("project") {
            continue;
        }
        let Some((id, version)) = key.rsplit_once('/') else {
            return Err(parse_error(
                path,
                format!("library key without a version: {key}"),
            ));
        };
        packages.push((id.to_string(), version.to_string()));
    }
    Ok(packages)
}

/// Reads a legacy `packages.config`. It lists every package the project
/// uses, transitive ones included, each at an exact version, so it needs no
/// restore output. Development dependencies are included, like everywhere
/// else. Anything malformed fails the read, naming the file.
fn packages_config_packages(path: &Path) -> Result<Vec<(String, String)>, ReadError> {
    let text = read_limited(path, MAX_PACKAGES_CONFIG_BYTES)
        .map_err(|message| parse_error(path, message))?;
    let document =
        roxmltree::Document::parse(&text).map_err(|error| parse_error(path, error.to_string()))?;
    let root = document.root_element();
    if root.tag_name().name() != "packages" {
        return Err(parse_error(
            path,
            format!("expected <packages>, found <{}>", root.tag_name().name()),
        ));
    }
    let mut packages = Vec::new();
    for element in root.children().filter(|node| node.is_element()) {
        if element.tag_name().name() != "package" {
            continue;
        }
        let attribute = |name: &str| element.attribute(name).map(str::trim).unwrap_or("");
        let (id, version) = (attribute("id"), attribute("version"));
        if id.is_empty() || version.is_empty() {
            return Err(parse_error(
                path,
                format!("a <package> without an id or version (id \"{id}\")"),
            ));
        }
        // NuGet allows only exact versions here; a range has no single
        // version to look up.
        if version.contains(['[', ']', '(', ')', ',']) {
            return Err(parse_error(
                path,
                format!("{id} has a version range ({version}), not an exact version"),
            ));
        }
        packages.push((id.to_string(), version.to_string()));
    }
    Ok(packages)
}

/// True if a project without restore output or `packages.config` can't use
/// NuGet packages, so there is nothing to read. That holds for an old-style
/// project (no `Sdk`) with no `PackageReference` and no `HintPath` into a
/// `packages` folder, when no `Directory.Build.props` or
/// `Directory.Build.targets` in its folder or above mentions
/// `PackageReference`. SDK-style projects always restore, even with no
/// packages listed, so they are never skipped. Other imported files aren't
/// followed. Anything unclear, such as a file that can't be read or parsed,
/// counts as "may use packages", so the project is reported, not skipped.
fn uses_no_packages(project_file: &Path) -> bool {
    let Ok(text) = read_limited(project_file, MAX_PROJECT_FILE_BYTES) else {
        return false;
    };
    let Ok(document) = roxmltree::Document::parse(&text) else {
        return false;
    };
    for node in document.descendants().filter(|node| node.is_element()) {
        let name = node.tag_name().name();
        // `<Project Sdk="...">`, `<Import Sdk="...">` or an `<Sdk>` element.
        let sdk = name.eq_ignore_ascii_case("Sdk")
            || node
                .attributes()
                .any(|attribute| attribute.name().eq_ignore_ascii_case("Sdk"));
        let package_reference = name.eq_ignore_ascii_case("PackageReference");
        let hint_into_packages = name.eq_ignore_ascii_case("HintPath")
            && node.text().is_some_and(|path| {
                let path = path.to_ascii_lowercase();
                path.contains("packages\\") || path.contains("packages/")
            });
        if sdk || package_reference || hint_into_packages {
            return false;
        }
    }
    // MSBuild imports the nearest Directory.Build.props/.targets above the
    // project, and those may import ones further up, so every folder up to
    // the top of the drive is checked.
    let start = project_file.parent().unwrap_or(Path::new("."));
    for dir in start.ancestors() {
        for name in ["Directory.Build.props", "Directory.Build.targets"] {
            let path = dir.join(name);
            if !path.exists() {
                continue;
            }
            match read_limited(&path, MAX_PROJECT_FILE_BYTES) {
                Ok(text) if !text.to_ascii_lowercase().contains("packagereference") => {}
                _ => return false,
            }
        }
    }
    true
}

/// True if `name` can be used as one folder name: not empty, not `.` or
/// `..`, and without path separators. Stops a tampered lock file from
/// pointing outside the packages folder.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

/// Turns a `.nuspec` into a `DeclaredLicense`. `<license>` wins over
/// `<licenseUrl>`; empty values count as not set.
fn declared_from_nuspec(
    text: &str,
    id: &str,
    version: &str,
    package_dir: &Path,
) -> DeclaredLicense {
    // `Document::parse` skips the UTF-8 byte order mark real .nuspec files
    // start with, and refuses any DTD, so entity tricks such as
    // "billion laughs" fail here instead of expanding.
    let doc = match roxmltree::Document::parse(text) {
        Ok(doc) => doc,
        Err(error) => {
            return DeclaredLicense::Unreadable(format!("could not parse the .nuspec: {error}"));
        }
    };
    // Tags are matched by local name only, because nuspec files use several
    // XML namespace versions.
    let root = doc.root_element();
    let Some(metadata) = root
        .has_tag_name("package")
        .then(|| child(root, "metadata"))
        .flatten()
    else {
        return DeclaredLicense::Unreadable("the .nuspec has no <package><metadata>".to_string());
    };

    let declared_id = child_text(metadata, "id");
    if !declared_id.eq_ignore_ascii_case(id) {
        return DeclaredLicense::Unreadable(format!(
            "the .nuspec declares id {declared_id:?}, expected {id}"
        ));
    }
    let declared_version = child_text(metadata, "version");
    if normalize_version(declared_version) != normalize_version(version) {
        return DeclaredLicense::Unreadable(format!(
            "the .nuspec declares version {declared_version:?}, expected {version}"
        ));
    }

    if let Some(license) = child(metadata, "license") {
        let value = license.text().unwrap_or("").trim();
        if !value.is_empty() {
            return match license.attribute("type") {
                Some("expression") => DeclaredLicense::Expression(value.to_string()),
                Some("file") => match relative_inside(value) {
                    Some(relative) => DeclaredLicense::File(package_dir.join(relative)),
                    None => DeclaredLicense::Unreadable(format!(
                        "license file path leaves the package folder: {value}"
                    )),
                },
                other => DeclaredLicense::Unreadable(format!(
                    "unknown license type {:?}",
                    other.unwrap_or("")
                )),
            };
        }
    }
    let url = child_text(metadata, "licenseUrl");
    if !url.is_empty() {
        return DeclaredLicense::Url(url.to_string());
    }
    DeclaredLicense::Missing
}

/// The first child element of `node` with the local name `name`.
fn child<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    name: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    node.children()
        .find(|child| child.is_element() && child.has_tag_name(name))
}

/// The trimmed text of the child element `name`, or "" if there is none.
fn child_text<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> &'a str {
    child(node, name)
        .and_then(|child| child.text())
        .unwrap_or("")
        .trim()
}

/// A NuGet version in the form NuGet uses for folder names, so "1.0",
/// "1.0.0.0" and "1.00.0+build" all compare equal to "1.0.0". Text that is
/// not a version is only lowercased, so it can still be compared.
fn normalize_version(version: &str) -> String {
    let version = version.trim().to_lowercase();
    let without_build = version.split('+').next().unwrap_or("");
    let (release, prerelease) = match without_build.split_once('-') {
        Some((release, prerelease)) => (release, Some(prerelease)),
        None => (without_build, None),
    };
    let Ok(mut parts) = release
        .split('.')
        .map(|part| part.parse::<u64>())
        .collect::<Result<Vec<u64>, _>>()
    else {
        return version;
    };
    if parts.is_empty() || parts.len() > 4 {
        return version;
    }
    while parts.len() < 3 {
        parts.push(0);
    }
    if parts.len() == 4 && parts[3] == 0 {
        parts.pop();
    }
    let mut normalized = parts
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".");
    if let Some(prerelease) = prerelease {
        normalized.push('-');
        normalized.push_str(prerelease);
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_source_reads_the_feed_or_nothing() {
        let metadata =
            r#"{"version":2,"contentHash":"x","source":"https://api.nuget.org/v3/index.json"}"#;
        assert_eq!(
            metadata_source(metadata).as_deref(),
            Some("https://api.nuget.org/v3/index.json")
        );
        assert_eq!(metadata_source(r#"{"version":2,"contentHash":"x"}"#), None);
        assert_eq!(metadata_source(r#"{"source":"  "}"#), None);
        assert_eq!(metadata_source("not json"), None);
    }

    #[test]
    fn newest_file_picks_the_most_recently_written() {
        use std::time::{Duration, SystemTime};
        // Dates can't be kept in git, so this test makes its own files in a
        // fresh temporary folder instead of using fixtures.
        let dir = std::env::temp_dir().join(format!("licheck-newest-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp folder");
        let older = dir.join("obj.json");
        let newer = dir.join("artifacts.json");
        let missing = dir.join("missing.json");
        let now = SystemTime::now();
        for (path, age) in [(&older, 3600), (&newer, 60)] {
            fs::write(path, "{}").expect("write");
            fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(now - Duration::from_secs(age)))
                .expect("set date");
        }
        let pick = |paths: Vec<&PathBuf>| newest_file(paths.into_iter().cloned());
        assert_eq!(pick(vec![&older, &newer]), Some(newer.clone()));
        assert_eq!(pick(vec![&newer, &older]), Some(newer.clone()));
        assert_eq!(pick(vec![&missing, &older]), Some(older.clone()));
        assert_eq!(pick(vec![&missing]), None);
        fs::remove_dir_all(&dir).expect("clean up");
    }

    #[test]
    fn normalize_version_matches_nuget_folder_names() {
        assert_eq!(normalize_version("1.0"), "1.0.0");
        assert_eq!(normalize_version("1.0.0.0"), "1.0.0");
        assert_eq!(normalize_version("1.2.3.4"), "1.2.3.4");
        assert_eq!(normalize_version("01.002.0"), "1.2.0");
        assert_eq!(normalize_version("1.0.0+build.5"), "1.0.0");
        assert_eq!(normalize_version("2.0.0-Preview.1"), "2.0.0-preview.1");
        assert_eq!(normalize_version("not-a-version"), "not-a-version");
    }

    #[test]
    fn plain_names_reject_paths() {
        assert!(is_plain_name("Newtonsoft.Json"));
        assert!(is_plain_name("13.0.3"));
        assert!(!is_plain_name(""));
        assert!(!is_plain_name(".."));
        assert!(!is_plain_name("../evil"));
        assert!(!is_plain_name("a\\b"));
    }

    #[test]
    fn license_file_paths_must_stay_inside() {
        assert_eq!(
            relative_inside("LICENSE.txt"),
            Some(PathBuf::from("LICENSE.txt"))
        );
        assert_eq!(
            relative_inside("docs\\LICENSE.txt"),
            Some(PathBuf::from("docs/LICENSE.txt"))
        );
        assert_eq!(relative_inside("../LICENSE"), None);
        assert_eq!(relative_inside("/etc/passwd"), None);
    }

    #[test]
    fn read_limited_refuses_large_files() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let reason = read_limited(&path, 10).expect_err("Cargo.toml is over 10 bytes");
        assert!(reason.contains("larger than 10 bytes"), "reason: {reason}");
        assert!(read_limited(&path, MAX_NUSPEC_BYTES).is_ok());
    }
}
