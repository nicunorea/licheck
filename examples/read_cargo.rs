//! Runs the Cargo reader once and prints what it found. For manual checks
//! during development; not part of the MCP server.
//!
//! Usage: cargo run --example read_cargo -- [project folder]

use std::path::PathBuf;
use std::process::exit;

use licheck::model::DeclaredLicense;
use licheck::readers::EcosystemReader;
use licheck::readers::cargo::CargoReader;

fn main() {
    let project = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let cargo_home = match CargoReader::default_cargo_home() {
        Ok(cargo_home) => cargo_home,
        Err(message) => {
            eprintln!("{message}");
            exit(1);
        }
    };
    let reader = CargoReader::new(cargo_home);
    if !reader.detect(&project) {
        eprintln!("no Cargo.toml in {}", project.display());
        exit(1);
    }
    let deps = match reader.read(&project) {
        Ok(deps) => deps,
        Err(error) => {
            eprintln!("error: {error}");
            exit(1);
        }
    };

    for dep in &deps {
        let status = match &dep.declared {
            DeclaredLicense::Expression(text) => format!("expression    {text}"),
            DeclaredLicense::File(path) => format!("license file  {}", path.display()),
            DeclaredLicense::Url(url) => format!("url           {url}"),
            DeclaredLicense::Missing => "missing".to_string(),
            DeclaredLicense::NotInCache => "not in cache".to_string(),
            DeclaredLicense::LocalPath => "local path, not checked".to_string(),
            DeclaredLicense::Unreadable(reason) => format!("unreadable    {reason}"),
        };
        eprintln!("{:<30} {:<26} {status}", dep.name, dep.version);
    }
    eprintln!("{} dependencies", deps.len());
}
