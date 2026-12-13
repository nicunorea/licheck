//! Runs every reader that recognizes a project folder and prints, for each
//! dependency, what it declares and what licheck makes of it. For manual
//! checks during development; not part of the MCP server.
//!
//! Usage: cargo run --example read_deps -- [project folder]

use std::path::PathBuf;
use std::process::exit;

use licheck::license::{LicenseStatus, Note, normalize};
use licheck::model::DeclaredLicense;
use licheck::readers::EcosystemReader;
use licheck::readers::cargo::CargoReader;
use licheck::readers::npm::NpmReader;
use licheck::readers::nuget::NuGetReader;

fn main() {
    let project = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let (cargo_home, nuget_root) = match (
        CargoReader::default_cargo_home(),
        NuGetReader::default_packages_root(),
    ) {
        (Ok(cargo_home), Ok(nuget_root)) => (cargo_home, nuget_root),
        (Err(message), _) | (_, Err(message)) => {
            eprintln!("{message}");
            exit(1);
        }
    };
    let readers: Vec<Box<dyn EcosystemReader>> = vec![
        Box::new(CargoReader::new(cargo_home)),
        Box::new(NuGetReader::new(nuget_root)),
        Box::new(NpmReader::new().with_yarn_cache(NpmReader::default_yarn_cache())),
    ];

    let mut found = false;
    for reader in readers.iter().filter(|reader| reader.detect(&project)) {
        found = true;
        let ecosystem = format!("{:?}", reader.ecosystem()).to_lowercase();
        let reading = match reader.read(&project) {
            Ok(reading) => reading,
            Err(error) => {
                eprintln!("{ecosystem}: error: {error}");
                continue;
            }
        };
        for failure in &reading.failures {
            eprintln!("{ecosystem}: not read: {failure}");
        }
        for note in &reading.notes {
            eprintln!("{ecosystem}: note: {note}");
        }
        let deps = reading.dependencies;
        for dep in &deps {
            eprintln!(
                "{ecosystem} {} {}  declared: {}  ->  {}",
                dep.name,
                dep.version,
                declared_text(&dep.declared),
                status_text(&normalize(&dep.declared))
            );
        }
        eprintln!("{ecosystem}: {} dependencies", deps.len());
    }
    if !found {
        eprintln!("no Cargo, NuGet or npm project in {}", project.display());
        exit(1);
    }
}

/// What the package declares, as the reader found it.
fn declared_text(declared: &DeclaredLicense) -> String {
    match declared {
        DeclaredLicense::Expression(text) => text.clone(),
        DeclaredLicense::File(path) => format!("file {}", path.display()),
        DeclaredLicense::Url(url) => format!("url {url}"),
        DeclaredLicense::Missing => "nothing".to_string(),
        DeclaredLicense::NotInCache => "? (not in cache)".to_string(),
        DeclaredLicense::OtherPlatform { requirement, .. } => {
            format!("? (for {requirement}, not installed here)")
        }
        DeclaredLicense::LocalPath => "? (local path)".to_string(),
        DeclaredLicense::Unreadable(_) => "? (unreadable)".to_string(),
    }
}

/// What normalization makes of it, with the exact reason where there is one.
fn status_text(status: &LicenseStatus) -> String {
    match status {
        LicenseStatus::Spdx { expression, notes } if notes.is_empty() => {
            format!("SPDX: {expression}")
        }
        LicenseStatus::Spdx { expression, notes } => {
            let notes: Vec<String> = notes.iter().map(note_text).collect();
            format!("SPDX: {expression} ({})", notes.join("; "))
        }
        LicenseStatus::NotSpdx { reason, .. } => format!("not SPDX: {reason}"),
        LicenseStatus::FileOnly(_) => "license file only".to_string(),
        LicenseStatus::UrlOnly(_) => "license URL only".to_string(),
        LicenseStatus::Missing => "missing".to_string(),
        LicenseStatus::NotInCache => "not in cache".to_string(),
        LicenseStatus::OtherPlatform {
            requirement,
            lockfile_license,
            ..
        } => format!(
            "for {requirement}, not installed here (lockfile says {})",
            lockfile_license.as_deref().unwrap_or("nothing")
        ),
        LicenseStatus::LocalPath => "local path, not checked".to_string(),
        LicenseStatus::Unreadable(reason) => format!("unreadable: {reason}"),
    }
}

fn note_text(note: &Note) -> String {
    match note {
        Note::SlashSyntax => "`/` read as OR".to_string(),
        Note::CaseCorrected => "letter case corrected".to_string(),
        Note::Deprecated(id) => format!("{id} is deprecated"),
        Note::FromLicenseUrl => "read from the license URL".to_string(),
    }
}
