//! Yarn projects: `yarn.lock` plus the installed packages in the project's
//! `node_modules`. Used by the npm reader when it finds a Yarn lockfile;
//! the packages are npm packages, so they are reported as such.
//!
//! Yarn 1 and Yarn 2 to 4 write different lockfile formats under the same
//! name: Yarn 1's own text format is read by the `yarn_classic` module,
//! the later YAML format here. Neither records licenses, so as with npm
//! the license comes from each installed `package.json`.
//!
//! Yarn 2 to 4 install into `node_modules` only with `nodeLinker:
//! node-modules` (or `pnpm`) in `.yarnrc.yml`. Their default, Plug'n'Play,
//! keeps packages in zip archives instead, which licheck doesn't read yet.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::packages::{Entry, normalize, resolve, split_key, yaml_options};
use super::yarn_classic;
use crate::platform::{Platform, PlatformRequirement};
use crate::readers::{ReadError, Reading, parse_error, read_limited};

/// A lockfile far larger than this is not one Yarn wrote.
const MAX_LOCKFILE_BYTES: u64 = 256 * 1024 * 1024;

/// The lockfile versions of Yarn 2 to 4 (`__metadata: version`).
const SUPPORTED_VERSIONS: std::ops::RangeInclusive<u32> = 4..=10;

const PLUG_N_PLAY: &str = "Yarn's Plug'n'Play installs are not supported yet; licheck reads \
    projects with `nodeLinker: node-modules` in .yarnrc.yml";

const NO_LINKER: &str = "there is no node_modules folder and no `nodeLinker` setting in \
    .yarnrc.yml, so Yarn uses Plug'n'Play, which licheck doesn't support yet; with \
    `nodeLinker: node-modules`, run `yarn install` and check again";

/// Reads a Yarn project whose lockfile is at `lock_path`. `yarn_cache` is
/// Yarn 1's cache folder, if there is one.
pub(super) fn read(
    project: &Path,
    lock_path: &Path,
    platform: Option<&Platform>,
    yarn_cache: Option<&Path>,
) -> Result<Reading, ReadError> {
    let text = read_limited(lock_path, MAX_LOCKFILE_BYTES)
        .map_err(|reason| parse_error(lock_path, reason))?;
    let text = normalize(&text);
    match format(&text) {
        Format::Classic => yarn_classic::read(project, lock_path, &text, yarn_cache),
        Format::Next => Err(ReadError::Unsupported {
            path: lock_path.to_path_buf(),
            reason: "the Yarn 6 lockfile format is not supported yet",
        }),
        Format::Unknown => Err(parse_error(
            lock_path,
            "not a lockfile licheck knows: no `# yarn lockfile v1` line and no \
             `__metadata` section"
                .to_string(),
        )),
        Format::Berry => {
            check_linker(project)?;
            let lockfile: BTreeMap<String, LockEntry> =
                serde_saphyr::from_str_with_options(&text, yaml_options(text.len()))
                    .map_err(|error| parse_error(lock_path, error.to_string()))?;
            check_version(&lockfile, lock_path)?;
            Ok(resolve(project, &entries(&lockfile), platform).into())
        }
    }
}

/// Which Yarn wrote the lockfile.
#[derive(Debug, PartialEq)]
enum Format {
    /// Yarn 1.
    Classic,
    /// Yarn 2 to 4.
    Berry,
    /// Yarn 6, written as JSON.
    Next,
    Unknown,
}

fn format(text: &str) -> Format {
    if text.trim_start().starts_with('{') {
        return Format::Next;
    }
    // Yarn 1 writes the marker in its opening comment.
    let classic = text
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with('#'))
        .any(|line| line.trim() == "# yarn lockfile v1");
    if classic {
        Format::Classic
    } else if text.lines().any(|line| line.trim_end() == "__metadata:") {
        Format::Berry
    } else {
        Format::Unknown
    }
}

/// Only projects whose packages are in `node_modules` can be read.
fn check_linker(project: &Path) -> Result<(), ReadError> {
    let unsupported = |reason| ReadError::Unsupported {
        path: project.to_path_buf(),
        reason,
    };
    if [".pnp.cjs", ".pnp.js"]
        .iter()
        .any(|name| project.join(name).is_file())
    {
        return Err(unsupported(PLUG_N_PLAY));
    }
    match node_linker(project).as_deref() {
        Some("pnp") => Err(unsupported(PLUG_N_PLAY)),
        Some(_) => Ok(()),
        // The setting may come from a .yarnrc.yml in the home folder; an
        // installed node_modules shows it does.
        None if project.join("node_modules").is_dir() => Ok(()),
        None => Err(unsupported(NO_LINKER)),
    }
}

/// The `nodeLinker` setting in the project's `.yarnrc.yml`, if any. Read
/// line by line: the file is small and only this top-level key matters.
fn node_linker(project: &Path) -> Option<String> {
    let text = fs::read_to_string(project.join(".yarnrc.yml")).ok()?;
    text.lines().find_map(|line| {
        let value = line.strip_prefix("nodeLinker:")?;
        let value = value.split(" #").next().unwrap_or_default();
        Some(value.trim().trim_matches(['\'', '"']).to_string())
    })
}

fn check_version(
    lockfile: &BTreeMap<String, LockEntry>,
    lock_path: &Path,
) -> Result<(), ReadError> {
    let version = lockfile
        .get("__metadata")
        .and_then(|metadata| metadata.version.as_deref())
        .ok_or_else(|| parse_error(lock_path, "no __metadata version".to_string()))?;
    match version.parse::<u32>() {
        Ok(number) if SUPPORTED_VERSIONS.contains(&number) => Ok(()),
        Ok(number) if number > *SUPPORTED_VERSIONS.end() => Err(ReadError::Unsupported {
            path: lock_path.to_path_buf(),
            reason: "this lockfile version is newer than the Yarn 2 to 4 formats licheck reads",
        }),
        _ => Err(parse_error(
            lock_path,
            format!("unsupported lockfile version {version}"),
        )),
    }
}

/// One `yarn.lock` entry, keyed by the descriptors that resolve to it,
/// e.g. "a@npm:^1.0.0, a@npm:^1.2.0". `__metadata` has only `version`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LockEntry {
    version: Option<String>,
    /// The locator: name, protocol and reference, e.g. "a@npm:1.2.3".
    resolution: Option<String>,
    /// Name to descriptor range, e.g. "npm:^2.0.0".
    dependencies: BTreeMap<String, String>,
    #[serde(rename = "dependenciesMeta")]
    dependencies_meta: BTreeMap<String, DependencyMeta>,
    /// The package's platforms, e.g. "os=linux & cpu=x64".
    conditions: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct DependencyMeta {
    optional: bool,
}

impl LockEntry {
    /// True if this entry marks its dependency `name` as optional. Yarn
    /// keys the setting by name, or by name and version.
    fn marks_optional(&self, name: &str) -> bool {
        self.dependencies_meta.iter().any(|(key, meta)| {
            meta.optional
                && (key == name || split_key(key).is_some_and(|(key_name, _)| key_name == name))
        })
    }
}

/// A node of the dependency graph: a package entry, or a workspace (the
/// project's own code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Package(usize),
    Workspace(usize),
}

/// The lockfile's packages as entries, with who needs whom.
///
/// A patched package (`patch:` protocol, e.g. Yarn's built-in fix for
/// TypeScript) is the same package as the one it patches, so both lockfile
/// entries make one entry. Workspaces are the project's own packages: they
/// are not entries, only where the graph starts.
fn entries(lockfile: &BTreeMap<String, LockEntry>) -> Vec<Entry> {
    let lock_entries: Vec<(&str, &LockEntry)> = lockfile
        .iter()
        .filter(|(key, _)| *key != "__metadata")
        .map(|(key, entry)| (key.as_str(), entry))
        .collect();

    let mut entries: Vec<Entry> = Vec::new();
    let mut by_locator: BTreeMap<String, usize> = BTreeMap::new();
    let mut workspaces = 0;
    let nodes: Vec<Node> = lock_entries
        .iter()
        .map(|(key, lock_entry)| {
            let resolution = lock_entry.resolution.as_deref().unwrap_or(key);
            let locator = without_patch(resolution);
            let (_, reference) = split_key(&locator).unwrap_or((&locator, ""));
            if reference.starts_with("workspace:") {
                workspaces += 1;
                return Node::Workspace(workspaces - 1);
            }
            let index = *by_locator.entry(locator.clone()).or_insert_with(|| {
                entries.push(entry(key, &locator));
                entries.len() - 1
            });
            // The patched entry and the original agree on these; keep any
            // the first one lacked.
            let target = &mut entries[index];
            if target.version.is_empty() {
                target.version = lock_entry.version.clone().unwrap_or_default();
            }
            if target.requirement.is_empty() {
                target.requirement = lock_entry
                    .conditions
                    .as_deref()
                    .map(requirement)
                    .unwrap_or_default();
            }
            Node::Package(index)
        })
        .collect();

    // Every descriptor in a key leads to that key's entry.
    let mut by_descriptor: BTreeMap<&str, usize> = BTreeMap::new();
    for (position, (key, _)) in lock_entries.iter().enumerate() {
        for descriptor in key.split(", ") {
            by_descriptor.insert(descriptor, position);
        }
    }
    // Edges between nodes: (from, to, optional).
    let mut edges: BTreeMap<Node, Vec<(Node, bool)>> = BTreeMap::new();
    for (position, (_, lock_entry)) in lock_entries.iter().enumerate() {
        for (name, range) in &lock_entry.dependencies {
            let Some(&target) = by_descriptor.get(format!("{name}@{range}").as_str()) else {
                continue;
            };
            let edge = (nodes[target], lock_entry.marks_optional(name));
            edges.entry(nodes[position]).or_default().push(edge);
        }
    }

    let roots: Vec<Node> = (0..workspaces).map(Node::Workspace).collect();
    let reached = reachable(&roots, &edges, true);
    let required = reachable(&roots, &edges, false);
    for (from, targets) in &edges {
        for (to, _) in targets {
            let Node::Package(child) = *to else { continue };
            match *from {
                Node::Package(parent) => {
                    entries[parent].needs.insert(child);
                }
                Node::Workspace(_) => entries[child].direct = true,
            }
        }
    }
    for (index, entry) in entries.iter_mut().enumerate() {
        let node = Node::Package(index);
        // An entry nothing leads to stays required: guessing it optional
        // could hide it.
        entry.optional = reached.contains(&node) && !required.contains(&node);
    }
    entries
}

/// The nodes reachable from `roots`, through optional edges too if
/// `through_optional`.
fn reachable(
    roots: &[Node],
    edges: &BTreeMap<Node, Vec<(Node, bool)>>,
    through_optional: bool,
) -> BTreeSet<Node> {
    let mut seen: BTreeSet<Node> = roots.iter().copied().collect();
    let mut queue: VecDeque<Node> = roots.iter().copied().collect();
    while let Some(node) = queue.pop_front() {
        for &(next, optional) in edges.get(&node).into_iter().flatten() {
            if (through_optional || !optional) && seen.insert(next) {
                queue.push_back(next);
            }
        }
    }
    seen
}

/// An entry for the package at `locator` (patches already removed).
fn entry(key: &str, locator: &str) -> Entry {
    let (name, reference) = split_key(locator).unwrap_or((locator, ""));
    let protocol = reference
        .split_once(':')
        .map_or("", |(protocol, _)| protocol);
    Entry {
        name: name.to_string(),
        key: key.to_string(),
        // A registry package's registry is set in .yarnrc.yml, not in the
        // lockfile; a git or tarball reference names where it came from.
        source: (protocol != "npm").then(|| reference.to_string()),
        local: matches!(protocol, "link" | "portal"),
        ..Entry::default()
    }
}

/// The locator a patch applies to: "typescript@npm:6.0.3" for
/// "typescript@patch:typescript@npm%3A6.0.3#optional!builtin<compat/...>".
/// Patches can wrap patches.
fn without_patch(locator: &str) -> String {
    let mut locator = locator.to_string();
    loop {
        let Some((_, reference)) = split_key(&locator) else {
            return locator;
        };
        let Some(inner) = reference.strip_prefix("patch:") else {
            return locator;
        };
        let inner = inner.split('#').next().unwrap_or_default();
        locator = percent_decode(inner);
    }
}

/// Undoes `%XX` escapes. An escape that isn't valid stays as it is.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = bytes
            .get(index + 1..index + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (bytes[index], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                index += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// A `conditions` value as a requirement: "os=linux & cpu=x64",
/// "(os=darwin | os=linux)", "!os=win32". Anything else gives no
/// requirement, which keeps a missing package "not in cache".
fn requirement(conditions: &str) -> PlatformRequirement {
    let mut requirement = PlatformRequirement::default();
    for field in conditions.split(" & ") {
        let field = field.trim();
        let field = field
            .strip_prefix('(')
            .and_then(|inner| inner.strip_suffix(')'))
            .unwrap_or(field);
        for token in field.split(" | ") {
            let (negated, token) = match token.trim().strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, token.trim()),
            };
            let Some((name, value)) = token.split_once('=') else {
                return PlatformRequirement::default();
            };
            let value = if negated {
                format!("!{value}")
            } else {
                value.to_string()
            };
            match name {
                "os" => requirement.os.push(value),
                "cpu" => requirement.cpu.push(value),
                "libc" => requirement.libc.push(value),
                _ => return PlatformRequirement::default(),
            }
        }
    }
    requirement
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_format_is_told_by_its_markers() {
        assert_eq!(
            format("# THIS IS AN AUTOGENERATED FILE.\n# yarn lockfile v1\n\n\na@^1:\n"),
            Format::Classic
        );
        assert_eq!(
            format("# This file is generated\n\n__metadata:\n  version: 10\n"),
            Format::Berry
        );
        assert_eq!(format("{\n  \"__metadata\": {}\n}"), Format::Next);
        assert_eq!(format("lockfileVersion: '9.0'\n"), Format::Unknown);
        // The marker counts only in the opening comment.
        assert_eq!(
            format("__metadata:\n  version: 10\n\"a@npm:1\":\n  x: \"# yarn lockfile v1\"\n"),
            Format::Berry
        );
    }

    #[test]
    fn conditions_become_a_requirement() {
        let parsed = requirement("os=linux & cpu=x64 & libc=glibc");
        assert_eq!(parsed.os, ["linux"]);
        assert_eq!(parsed.cpu, ["x64"]);
        assert_eq!(parsed.libc, ["glibc"]);
        let parsed = requirement("(os=darwin | os=linux) & !cpu=ia32");
        assert_eq!(parsed.os, ["darwin", "linux"]);
        assert_eq!(parsed.cpu, ["!ia32"]);
        assert!(requirement("invalid").is_empty());
        assert!(requirement("os=linux & arch=x64").is_empty());
    }

    #[test]
    fn patches_lead_to_the_package_they_patch() {
        assert_eq!(
            without_patch(
                "typescript@patch:typescript@npm%3A6.0.3#optional!builtin<compat/typescript>::version=6.0.3&hash=5786d5"
            ),
            "typescript@npm:6.0.3"
        );
        assert_eq!(
            without_patch("a@patch:a@patch%3Aa@npm%253A1.0.0%23./x.patch#./y.patch"),
            "a@npm:1.0.0"
        );
        assert_eq!(without_patch("a@npm:1.0.0"), "a@npm:1.0.0");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%41"), "%zzA");
    }

    #[test]
    fn registry_packages_have_no_source_others_keep_theirs() {
        assert_eq!(entry("k", "a@npm:1.0.0").source, None);
        assert_eq!(
            entry("k", "b@https://github.com/o/b.git#commit=abc")
                .source
                .as_deref(),
            Some("https://github.com/o/b.git#commit=abc")
        );
        assert!(entry("k", "c@link:../c").local);
        assert!(entry("k", "d@portal:../d").local);
        assert!(!entry("k", "e@file:./e.tgz").local);
    }
}
