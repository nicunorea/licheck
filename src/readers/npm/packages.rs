//! What the pnpm and Yarn readers share once a lockfile is parsed: finding
//! each package's installed copy in `node_modules`, comparing copies, and
//! giving packages needed only by builds for another platform that
//! platform.
//!
//! Each lockfile format is parsed into a list of `Entry` values; `resolve`
//! turns them into dependencies. Keeping these steps in one place keeps
//! the safety rules the same for every package manager.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{MAX_MANIFEST_BYTES, license_from_manifest, skipped_for_platform};
use crate::model::{DeclaredLicense, Ecosystem, RawDependency};
use crate::platform::{Platform, PlatformRequirement};
use crate::readers::read_limited;

/// How deep `node_modules` folders may nest. pnpm's own layout needs two
/// levels; npm-style layouts rarely need more than a handful.
const MAX_NESTING: usize = 32;

/// One package from a lockfile, as the shared steps need it.
#[derive(Debug, Default)]
pub(super) struct Entry {
    pub(super) name: String,
    /// Empty if the lockfile gives none: the package is then unreadable.
    pub(super) version: String,
    /// The lockfile's own name for the package, for messages.
    pub(super) key: String,
    pub(super) source: Option<String>,
    /// A local folder: the project's own code, which licheck doesn't read,
    /// like a Cargo path dependency.
    pub(super) local: bool,
    /// The platforms the package is for, if the lockfile says.
    pub(super) requirement: PlatformRequirement,
    /// Used only as an optional dependency, directly or through other
    /// optional ones. Package managers skip those when they don't fit the
    /// platform.
    pub(super) optional: bool,
    /// The project or a workspace package depends on it directly: such a
    /// package is used wherever the project runs.
    pub(super) direct: bool,
    /// The entries this one depends on, by position in the list.
    pub(super) needs: BTreeSet<usize>,
    /// A copy outside `node_modules` to read if none is installed (Yarn 1's
    /// cache).
    pub(super) cached: Option<PathBuf>,
}

/// The lockfile's entries as dependencies, in the same order.
pub(super) fn resolve(
    project: &Path,
    entries: &[Entry],
    platform: Option<&Platform>,
) -> Vec<RawDependency> {
    let installed = installed_packages(project);
    let mut dependencies: Vec<RawDependency> = entries
        .iter()
        .map(|entry| dependency(entry, &installed, platform))
        .collect();
    inherit_platforms(entries, &mut dependencies);
    dependencies
}

/// One entry as a dependency.
fn dependency(entry: &Entry, installed: &Installed, platform: Option<&Platform>) -> RawDependency {
    let declared = if entry.version.is_empty() {
        DeclaredLicense::Unreadable(format!("no version for {} in the lockfile", entry.key))
    } else if entry.local {
        DeclaredLicense::LocalPath
    } else if let Some(folders) = installed.get(&(entry.name.clone(), entry.version.clone())) {
        license_of(folders, &entry.name, &entry.version)
    } else if let Some(cached) = &entry.cached {
        license_of(std::slice::from_ref(cached), &entry.name, &entry.version)
    } else {
        skipped_for_platform(platform, entry.optional, entry.requirement.clone(), None)
            .unwrap_or(DeclaredLicense::NotInCache)
    };
    RawDependency {
        name: entry.name.clone(),
        version: entry.version.clone(),
        ecosystem: Ecosystem::Npm,
        source: entry.source.clone(),
        declared,
    }
}

/// Gives packages skipped along with a build for another platform the
/// status of that build. Such a package, e.g. the runtime of a WebAssembly
/// build, declares no platform itself, so on its own it would look missing,
/// and installing again could never fix that.
///
/// A package qualifies only if it isn't installed, is optional, declares no
/// platform, isn't a direct dependency of the project, and every package
/// that needs it is for another platform with the same requirement,
/// directly or through other such packages. Anything else, e.g. dependents
/// for different platforms, leaves it "not in cache": one requirement can't
/// say "either", and guessing could hide a package the project does use.
fn inherit_platforms(entries: &[Entry], dependencies: &mut [RawDependency]) {
    let graph = Graph::new(entries, dependencies);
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

/// Who needs whom, by position in the entry list.
struct Graph<'a> {
    entries: &'a [Entry],
    dependencies: &'a [RawDependency],
    dependents: BTreeMap<usize, BTreeSet<usize>>,
}

impl<'a> Graph<'a> {
    fn new(entries: &'a [Entry], dependencies: &'a [RawDependency]) -> Self {
        let mut dependents: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for (parent, entry) in entries.iter().enumerate() {
            for &child in &entry.needs {
                dependents.entry(child).or_default().insert(parent);
            }
        }
        Self {
            entries,
            dependencies,
            dependents,
        }
    }

    /// Not installed, optional, no platform of its own, and not a direct
    /// dependency of the project.
    fn qualifies(&self, index: usize) -> bool {
        let entry = &self.entries[index];
        self.dependencies[index].declared == DeclaredLicense::NotInCache
            && entry.optional
            && entry.requirement.is_empty()
            && !entry.direct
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

/// The license of an installed package. Copies of one version are
/// normally identical, but a version from a registry and a same-named
/// tarball could differ: then nothing is guessed.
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

pub(super) fn read_manifest(path: &Path) -> Result<Value, String> {
    let text = read_limited(path, MAX_MANIFEST_BYTES)?;
    serde_json::from_str(&text)
        .map_err(|error| format!("could not parse {}: {error}", path.display()))
}

/// Installed package folders by name and version.
type Installed = BTreeMap<(String, String), Vec<PathBuf>>;

/// Every real package folder under the project's `node_modules`, found by
/// reading folders only. Links are not read as packages: in pnpm's layout
/// the top-level entries are links into `.pnpm`, workspace packages are
/// links to the project's own folders, and a link could point anywhere.
///
/// A link to a workspace package still leads to that package's own
/// `node_modules`: Yarn and pnpm's hoisted layout install some packages
/// there. Only links to folders inside the project count, and none inside
/// a `node_modules`.
fn installed_packages(project: &Path) -> Installed {
    let mut walk = Walk {
        project: fs::canonicalize(project).ok(),
        workspaces: BTreeSet::new(),
        found: Installed::new(),
    };
    walk.node_modules(&project.join("node_modules"), 0);
    walk.found
}

struct Walk {
    /// The project folder with links resolved; `None` if that failed,
    /// and then no workspace folder is read.
    project: Option<PathBuf>,
    /// Workspace folders already read, so links can't loop.
    workspaces: BTreeSet<PathBuf>,
    found: Installed,
}

impl Walk {
    /// The packages in one `node_modules` folder.
    fn node_modules(&mut self, folder: &Path, depth: usize) {
        if depth > MAX_NESTING {
            return;
        }
        let (folders, links) = entries(folder);
        for link in links {
            self.workspace(&link, depth);
        }
        for entry in folders {
            let name = entry.file_name().unwrap_or_default().to_string_lossy();
            if name == ".pnpm" {
                // pnpm's virtual store: one folder per package and peer
                // set, each with its own node_modules.
                for store_entry in entries(&entry).0 {
                    self.node_modules(&store_entry.join("node_modules"), depth + 1);
                }
            } else if name == ".store" {
                // Yarn's pnpm-style layout: the package in `package`, its
                // dependencies in `node_modules`.
                for store_entry in entries(&entry).0 {
                    self.package(&store_entry.join("package"), depth + 1);
                    self.node_modules(&store_entry.join("node_modules"), depth + 1);
                }
            } else if name.starts_with('.') {
                // .bin, .cache and other tool folders.
            } else if name.starts_with('@') {
                let (packages, links) = entries(&entry);
                for link in links {
                    self.workspace(&link, depth);
                }
                for package in packages {
                    self.package(&package, depth);
                }
            } else {
                self.package(&entry, depth);
            }
        }
    }

    fn package(&mut self, folder: &Path, depth: usize) {
        if let Ok(manifest) = read_manifest(&folder.join("package.json")) {
            let name = manifest.get("name").and_then(Value::as_str);
            let version = manifest.get("version").and_then(Value::as_str);
            if let (Some(name), Some(version)) = (name, version) {
                self.found
                    .entry((name.to_string(), version.to_string()))
                    .or_default()
                    .push(folder.to_path_buf());
            }
        }
        self.node_modules(&folder.join("node_modules"), depth + 1);
    }

    /// The `node_modules` of the folder `link` points to, if that is a
    /// workspace package: inside the project, not inside a `node_modules`.
    fn workspace(&mut self, link: &Path, depth: usize) {
        let Some(project) = &self.project else {
            return;
        };
        let Ok(target) = fs::canonicalize(link) else {
            return;
        };
        let Ok(inside) = target.strip_prefix(project) else {
            return;
        };
        if inside.as_os_str().is_empty()
            || inside
                .components()
                .any(|part| part.as_os_str() == "node_modules")
            || !self.workspaces.insert(target.clone())
        {
            return;
        }
        self.node_modules(&target.join("node_modules"), depth + 1);
    }
}

/// The folders directly in `folder`, sorted, and apart from them the links
/// (Windows junctions count as links). Nothing if `folder` can't be read.
fn entries(folder: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(folder) else {
        return (Vec::new(), Vec::new());
    };
    let mut folders = Vec::new();
    let mut links = Vec::new();
    for entry in read.flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folders.push(entry.path()),
            Ok(kind) if kind.is_symlink() => links.push(entry.path()),
            _ => {}
        }
    }
    folders.sort();
    links.sort();
    (folders, links)
}

/// "name@version" split at the `@` that ends the name; a scoped name
/// starts with its own `@`.
pub(super) fn split_key(key: &str) -> Option<(&str, &str)> {
    let at = key.get(1..)?.find('@')? + 1;
    Some((&key[..at], &key[at + 1..]))
}

/// A lockfile as its package manager reads it: without a byte-order mark,
/// with LF line endings (a Windows checkout may have CRLF).
pub(super) fn normalize(text: &str) -> String {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
}

/// Parser limits that grow with the document: every YAML node or event
/// takes at least one byte, so a real lockfile never hits them, while the
/// other default limits stay as safety caps.
pub(super) fn yaml_options(document_len: usize) -> serde_saphyr::Options {
    let mut budget = serde_saphyr::Budget::default();
    budget.max_events = budget.max_events.max(document_len);
    budget.max_nodes = budget.max_nodes.max(document_len);
    budget.max_total_scalar_bytes = budget.max_total_scalar_bytes.max(document_len);
    // Peer suffixes and descriptor lists can make a key longer than YAML's
    // usual 1,024 characters.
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
    fn crlf_and_a_byte_order_mark_are_normalized() {
        assert_eq!(
            normalize("\u{feff}---\r\nenv: 1\r\n---\r\nmain: 2\r\n"),
            "---\nenv: 1\n---\nmain: 2\n"
        );
    }
}
