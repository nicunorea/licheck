//! Writes THIRD-PARTY-LICENSES.txt: the license files of every crate built
//! into the release binaries, for the release archives. For development and
//! CI; not part of the MCP server.
//!
//! Usage:
//!   cargo run --example third_party_licenses            write the file
//!   cargo run --example third_party_licenses -- --check  fail if it is out of date
//!
//! The crates come from `cargo tree`, once per release platform, run
//! offline: normal and build dependencies, but not dev-dependencies, which
//! are only used by tests, with features resolved as `cargo build
//! --release` resolves them. (`cargo metadata` would also list some crates
//! of features the build doesn't turn on.) `cargo metadata` then gives each
//! crate's folder, where its license files are read. A crate without one is
//! an error, so the file can't quietly miss a license.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};

use serde_json::Value;

/// The platforms the release workflow builds (`.github/workflows/release.yml`).
const TARGETS: [&str; 4] = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "x86_64-unknown-linux-gnu",
];

const OUTPUT: &str = "THIRD-PARTY-LICENSES.txt";

/// File names that hold license terms, compared in lowercase.
const LICENSE_PREFIXES: [&str; 5] = ["license", "licence", "copying", "unlicense", "notice"];

/// A license file far larger than this is not one.
const MAX_LICENSE_BYTES: u64 = 1024 * 1024;

fn main() {
    let check = match std::env::args().nth(1).as_deref() {
        None => false,
        Some("--check") => true,
        Some(other) => fail(&format!(
            "unknown argument {other:?}; use --check or nothing"
        )),
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = match crates(root).and_then(|crates| render(&crates)) {
        Ok(text) => text,
        Err(message) => fail(&message),
    };
    let path = root.join(OUTPUT);
    if check {
        let current = fs::read_to_string(&path).unwrap_or_default();
        if current.replace("\r\n", "\n") != text {
            fail(&format!(
                "{OUTPUT} is out of date; run `cargo run --example third_party_licenses` \
                 and commit the result"
            ));
        }
        eprintln!("{OUTPUT} is up to date");
    } else {
        if let Err(error) = fs::write(&path, &text) {
            fail(&format!("could not write {}: {error}", path.display()));
        }
        eprintln!("wrote {}", path.display());
    }
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    exit(1);
}

/// One crate built into a release binary.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Crate {
    name: String,
    version: String,
    /// The `license` field of its Cargo.toml, if any.
    license: Option<String>,
    folder: PathBuf,
    /// A `license-file` its Cargo.toml names, if any.
    license_file: Option<PathBuf>,
}

/// Every crate built into a release binary for any of `TARGETS`, sorted.
fn crates(root: &Path) -> Result<BTreeSet<Crate>, String> {
    let mut shipped = BTreeSet::new();
    for target in TARGETS {
        shipped.extend(tree(root, target)?);
    }
    let metadata = serde_json::from_slice::<Value>(&cargo(
        root,
        &["metadata", "--format-version", "1", "--locked", "--offline"],
    )?)
    .map_err(|error| format!("could not parse cargo metadata: {error}"))?;
    let packages: BTreeMap<(&str, &str), &Value> = metadata["packages"]
        .as_array()
        .ok_or("cargo metadata gave no packages")?
        .iter()
        .filter_map(|package| {
            Some((
                (package["name"].as_str()?, package["version"].as_str()?),
                package,
            ))
        })
        .collect();
    shipped
        .iter()
        .map(|(name, version)| {
            let package = packages
                .get(&(name.as_str(), version.as_str()))
                .ok_or_else(|| format!("cargo metadata has no package {name} {version}"))?;
            to_crate(package)
        })
        .collect()
}

/// The crates, by name and version, that a release build for `target`
/// compiles, without licheck itself.
fn tree(root: &Path, target: &str) -> Result<BTreeSet<(String, String)>, String> {
    let output = cargo(
        root,
        &[
            "tree",
            "--locked",
            "--offline",
            "--edges",
            "normal,build",
            "--target",
            target,
            "--prefix",
            "none",
            "--format",
            "{p}",
        ],
    )?;
    let text = String::from_utf8(output).map_err(|_| "cargo tree gave text that isn't UTF-8")?;
    let mut found = BTreeSet::new();
    // Lines like "serde v1.0.228" or "serde_derive v1.0.228 (proc-macro)".
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(version)) = (parts.next(), parts.next()) else {
            return Err(format!("unexpected cargo tree line: {line}"));
        };
        let version = version
            .strip_prefix('v')
            .ok_or_else(|| format!("unexpected cargo tree line: {line}"))?;
        if name != env!("CARGO_PKG_NAME") {
            found.insert((name.to_string(), version.to_string()));
        }
    }
    Ok(found)
}

/// Runs cargo for licheck's manifest and returns what it printed.
fn cargo(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(args)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .output()
        .map_err(|error| format!("could not run cargo {}: {error}", args[0]))?;
    if !output.status.success() {
        return Err(format!(
            "cargo {} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

fn to_crate(package: &Value) -> Result<Crate, String> {
    let text = |field: &str| package[field].as_str().map(str::to_string);
    let name = text("name").ok_or("a package without a name")?;
    let manifest = text("manifest_path").ok_or_else(|| format!("{name}: no manifest path"))?;
    let folder = Path::new(&manifest)
        .parent()
        .ok_or_else(|| format!("{name}: no folder"))?
        .to_path_buf();
    Ok(Crate {
        version: text("version").ok_or_else(|| format!("{name}: no version"))?,
        license: text("license"),
        license_file: text("license_file").map(PathBuf::from),
        folder,
        name,
    })
}

/// The license files in a crate's folder, by file name, sorted, with
/// their text. LF line endings, so the file is the same on every system.
fn license_files(krate: &Crate) -> Result<Vec<(String, String)>, String> {
    let label = format!("{} {}", krate.name, krate.version);
    let entries = fs::read_dir(&krate.folder).map_err(|error| {
        format!(
            "{label}: could not read {}: {error}",
            krate.folder.display()
        )
    })?;
    let mut paths: BTreeSet<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let name = name.to_lowercase();
            LICENSE_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    if let Some(file) = &krate.license_file {
        // Relative to the crate's folder.
        paths.insert(krate.folder.join(file));
    }
    let mut files = Vec::new();
    for path in paths {
        let size = fs::metadata(&path)
            .map_err(|error| format!("{label}: could not read {}: {error}", path.display()))?
            .len();
        if size > MAX_LICENSE_BYTES {
            return Err(format!("{label}: {} is too large", path.display()));
        }
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("{label}: could not read {}: {error}", path.display()))?;
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let text = text.replace("\r\n", "\n");
        files.push((name, format!("{}\n", text.trim_end())));
    }
    if files.is_empty() {
        return Err(format!(
            "{label} has no license file in {}; add its license text by hand before shipping",
            krate.folder.display()
        ));
    }
    Ok(files)
}

/// The whole file. Each license text appears once, numbered in the order
/// the sorted crates first use it, with the crates and file names that
/// use it.
fn render(crates: &BTreeSet<Crate>) -> Result<String, String> {
    let mut texts: Vec<String> = Vec::new();
    let mut users: Vec<Vec<String>> = Vec::new();
    let mut lines = Vec::new();
    for krate in crates {
        let mut numbers = Vec::new();
        for (file, text) in license_files(krate)? {
            let number = match texts.iter().position(|known| *known == text) {
                Some(index) => index,
                None => {
                    texts.push(text);
                    users.push(Vec::new());
                    texts.len() - 1
                }
            };
            users[number].push(format!("{} {} ({file})", krate.name, krate.version));
            numbers.push(format!("[{}]", number + 1));
        }
        lines.push(format!(
            "{} {}: {}; {}",
            krate.name,
            krate.version,
            krate.license.as_deref().unwrap_or("no license field"),
            numbers.join(" ")
        ));
    }

    let rule = "=".repeat(78);
    let mut out = String::new();
    out.push_str("Third-party licenses\n");
    out.push_str(&format!("{rule}\n\n"));
    out.push_str(
        "licheck is licensed under MIT OR Apache-2.0 (see LICENSE-MIT and\n\
         LICENSE-APACHE). Its binaries also contain the Rust crates listed below,\n\
         under their own licenses. Each line gives a crate, the license its\n\
         Cargo.toml declares, and the numbers of its license files, whose full\n\
         texts follow.\n\n\
         This file is generated by `cargo run --example third_party_licenses`;\n\
         do not edit it by hand.\n\n",
    );
    out.push_str(&format!(
        "Crates ({})\n{}\n\n",
        crates.len(),
        "-".repeat(78)
    ));
    for line in &lines {
        out.push_str(line);
        out.push('\n');
    }
    for (index, text) in texts.iter().enumerate() {
        out.push_str(&format!("\n\n{rule}\n[{}] Used by:\n", index + 1));
        for user in &users[index] {
            out.push_str(&format!("  {user}\n"));
        }
        out.push_str(&format!("{rule}\n\n{text}"));
    }
    Ok(out)
}
