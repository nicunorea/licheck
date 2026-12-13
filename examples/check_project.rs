//! Runs a full check of one project, as the MCP tool does, and prints the
//! text report to stderr. Exits with 0 only if the outcome is pass: no
//! policy, needs review, incomplete and denied all exit with 1.
//!
//! CI uses it to check licheck's own dependencies against its licheck.toml.
//! It is a development tool, not part of the MCP server.
//!
//! Usage: cargo run --example check_project -- [project folder]

use std::path::PathBuf;
use std::process::exit;

use licheck::check::{CheckOptions, Outcome, check};
use licheck::readers::EcosystemReader;
use licheck::readers::cargo::CargoReader;
use licheck::readers::npm::NpmReader;
use licheck::readers::nuget::NuGetReader;

fn main() {
    let project = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    // The report names the project; an absolute path reads better than ".".
    let project = std::path::absolute(&project).unwrap_or(project);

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

    match check(&project, &readers, CheckOptions::default()) {
        Ok(report) => {
            eprint!("{}", report.to_text());
            if report.outcome != Outcome::Pass {
                exit(1);
            }
        }
        Err(error) => {
            eprintln!("error: {error}");
            exit(1);
        }
    }
}
