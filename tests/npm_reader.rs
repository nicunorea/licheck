//! Tests for the npm reader. They use only the hand-made projects under
//! `tests/fixtures/npm/projects/`, never a real node_modules.

use std::path::PathBuf;

use licheck::model::{DeclaredLicense, Ecosystem, RawDependency};
use licheck::platform::{Platform, PlatformRequirement};
use licheck::readers::npm::NpmReader;
use licheck::readers::{EcosystemReader, ReadError};

fn project(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/npm/projects")
        .join(name)
}

/// A reader for projects installed on `platform`, e.g. "darwin-arm64", or
/// on an unknown platform for `None`.
fn reader_on(platform: Option<&str>) -> NpmReader {
    NpmReader::for_platform(platform.map(|text| Platform::parse(text).expect("valid platform")))
}

/// Reads a fixture project as installed on darwin-arm64, so results don't
/// depend on the machine running the tests.
fn read_project(name: &str) -> Vec<RawDependency> {
    read_on(name, Some("darwin-arm64"))
}

fn read_on(name: &str, platform: Option<&str>) -> Vec<RawDependency> {
    reader_on(platform)
        .read(&project(name))
        .expect("fixture project should be readable")
        .dependencies
}

/// The one dependency with this name and version.
fn dep<'a>(deps: &'a [RawDependency], name: &str, version: &str) -> &'a RawDependency {
    let found: Vec<&RawDependency> = deps
        .iter()
        .filter(|dep| dep.name == name && dep.version == version)
        .collect();
    assert_eq!(found.len(), 1, "{name} {version}: {found:?}");
    found[0]
}

fn declared(deps: &[RawDependency], name: &str) -> DeclaredLicense {
    dep(deps, name, "1.0.0").declared.clone()
}

fn unreadable_reason(declared: DeclaredLicense) -> String {
    match declared {
        DeclaredLicense::Unreadable(reason) => reason,
        other => panic!("expected Unreadable, got {other:?}"),
    }
}

#[test]
fn detects_a_folder_with_package_json() {
    assert!(NpmReader::new().detect(&project("basic")));
    assert!(!NpmReader::new().detect(&project("basic").join("node_modules/fx-mit/missing")));
}

#[test]
fn reads_every_locked_package_except_the_projects_own() {
    let deps = read_project("basic");
    let mut names: Vec<(&str, &str)> = deps
        .iter()
        .map(|dep| (dep.name.as_str(), dep.version.as_str()))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ("@fx/scoped", "1.0.0"),
            ("fx-dev", "1.0.0"),
            ("fx-list-two", "1.0.0"),
            ("fx-mit", "1.0.0"),
            ("fx-nested", "1.0.0"),
            ("fx-nested", "2.0.0"),
            ("fx-none", "1.0.0"),
            ("fx-not-installed", "1.0.0"),
            ("fx-object", "1.0.0"),
            ("fx-outdated", "1.1.0"),
            ("fx-parent", "1.0.0"),
            ("fx-real", "1.0.0"),
            ("fx-see-file", "1.0.0"),
            ("fx-unlicensed", "1.0.0"),
        ]
    );
    // The root, the workspace folder and its link are the project's own.
    assert!(
        deps.iter()
            .all(|dep| dep.name != "fx-app" && dep.name != "fx-npm-basic")
    );
    assert!(deps.iter().all(|dep| dep.ecosystem == Ecosystem::Npm));
}

#[test]
fn license_fields_are_read_from_the_installed_package_json() {
    let deps = read_project("basic");
    assert_eq!(
        declared(&deps, "fx-mit"),
        DeclaredLicense::Expression("MIT".into())
    );
    assert_eq!(
        declared(&deps, "fx-object"),
        DeclaredLicense::Expression("ISC".into())
    );
    assert_eq!(declared(&deps, "fx-none"), DeclaredLicense::Missing);
    // Dev dependencies are included.
    assert_eq!(
        declared(&deps, "fx-dev"),
        DeclaredLicense::Expression("MIT".into())
    );
    // UNLICENSED is passed on as written; normalization reports it as
    // proprietary.
    assert_eq!(
        declared(&deps, "fx-unlicensed"),
        DeclaredLicense::Expression("UNLICENSED".into())
    );
}

#[test]
fn see_license_in_points_to_the_file_in_the_package() {
    let deps = read_project("basic");
    assert_eq!(
        declared(&deps, "fx-see-file"),
        DeclaredLicense::File(project("basic").join("node_modules/fx-see-file/LICENSE.txt"))
    );
}

#[test]
fn several_licenses_without_an_operator_are_not_guessed() {
    let deps = read_project("basic");
    let reason = unreadable_reason(declared(&deps, "fx-list-two"));
    assert!(reason.contains("without AND or OR"), "{reason}");
}

#[test]
fn nested_copies_are_read_from_their_own_folder() {
    let deps = read_project("basic");
    assert_eq!(
        dep(&deps, "fx-nested", "1.0.0").declared,
        DeclaredLicense::Expression("MIT".into())
    );
    assert_eq!(
        dep(&deps, "fx-nested", "2.0.0").declared,
        DeclaredLicense::Expression("Apache-2.0".into())
    );
}

#[test]
fn an_alias_is_reported_under_the_real_package_name() {
    // "fx-alias": "npm:fx-real@1.0.0" installs fx-real in node_modules/fx-alias.
    let deps = read_project("basic");
    assert_eq!(
        declared(&deps, "fx-real"),
        DeclaredLicense::Expression("BSD-3-Clause".into())
    );
}

#[test]
fn a_package_that_isnt_installed_is_not_in_cache() {
    // A required package that isn't installed: `npm ci` wasn't run.
    let deps = read_project("basic");
    assert_eq!(
        declared(&deps, "fx-not-installed"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn an_installed_version_other_than_the_locked_one_is_unreadable() {
    let deps = read_project("basic");
    let reason = unreadable_reason(dep(&deps, "fx-outdated", "1.1.0").declared.clone());
    assert!(
        reason.contains("node_modules has fx-outdated 1.0.0"),
        "{reason}"
    );
    assert!(reason.contains("npm ci"), "{reason}");
}

#[test]
fn source_is_the_resolved_url() {
    let deps = read_project("basic");
    assert_eq!(
        dep(&deps, "fx-mit", "1.0.0").source.as_deref(),
        Some("https://registry.npmjs.org/fx-mit/-/fx-mit-1.0.0.tgz")
    );
    assert_eq!(
        dep(&deps, "@fx/scoped", "1.0.0").source.as_deref(),
        Some("https://npm.acme.example/@fx/scoped/-/scoped-1.0.0.tgz")
    );
}

#[test]
fn shrinkwrap_wins_over_package_lock() {
    let deps = read_project("shrinkwrap");
    let names: Vec<&str> = deps.iter().map(|dep| dep.name.as_str()).collect();
    assert_eq!(names, ["fx-from-shrinkwrap"]);
}

#[test]
fn lockfile_version_1_is_reported_as_unsupported() {
    match NpmReader::new().read(&project("v1")) {
        Err(ReadError::Unsupported { reason, .. }) => {
            assert!(reason.contains("npm 6"), "{reason}")
        }
        other => panic!("expected Unsupported, got {other:?}"),
    }
}

#[test]
fn yarn_and_pnpm_projects_are_reported_as_unsupported() {
    for (name, expected) in [("yarn-only", "yarn"), ("pnpm-only", "pnpm")] {
        match NpmReader::new().read(&project(name)) {
            Err(ReadError::Unsupported { reason, .. }) => {
                assert!(reason.contains(expected), "{name}: {reason}")
            }
            other => panic!("{name}: expected Unsupported, got {other:?}"),
        }
    }
}

#[test]
fn no_lockfile_is_reported_with_a_hint() {
    match NpmReader::new().read(&project("no-lock")) {
        Err(ReadError::MissingLockfile { hint, .. }) => {
            assert!(hint.contains("npm install"), "{hint}")
        }
        other => panic!("expected MissingLockfile, got {other:?}"),
    }
}

// --- packages for other platforms -------------------------------------------

fn other_platform(
    os: &[&str],
    cpu: &[&str],
    libc: &[&str],
    license: Option<&str>,
) -> DeclaredLicense {
    let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
    DeclaredLicense::OtherPlatform {
        requirement: PlatformRequirement {
            os: owned(os),
            cpu: owned(cpu),
            libc: owned(libc),
        },
        lockfile_license: license.map(str::to_string),
    }
}

#[test]
fn optional_packages_for_other_platforms_are_told_apart_from_missing_ones() {
    let deps = read_project("platforms");
    assert_eq!(
        declared(&deps, "fx-linux-x64"),
        other_platform(&["linux"], &["x64"], &["glibc"], Some("MIT"))
    );
    assert_eq!(
        declared(&deps, "fx-linux-x64-musl"),
        other_platform(&["linux"], &["x64"], &["musl"], Some("MIT"))
    );
    // A single string instead of a list, as package.json allows.
    assert_eq!(
        declared(&deps, "fx-win32-string"),
        other_platform(&["win32"], &["x64"], &[], Some("Apache-2.0"))
    );
    // No license in the lockfile: no clue, still the same status.
    assert_eq!(
        declared(&deps, "fx-no-clue"),
        other_platform(&["win32"], &["arm64"], &[], None)
    );
    // The build for this platform is read as usual.
    assert_eq!(
        declared(&deps, "fx-darwin-arm64-installed"),
        DeclaredLicense::Expression("MIT".to_string())
    );
}

#[test]
fn packages_this_platform_should_have_stay_not_in_cache() {
    let deps = read_project("platforms");
    for name in [
        // For this platform, so it should be installed.
        "fx-darwin-arm64-missing",
        // "!win32" allows darwin.
        "fx-not-windows",
        // Not optional: npm ci would fail rather than skip it.
        "fx-required-linux",
        // An os field licheck can't read is treated as not given.
        "fx-bad-os-field",
    ] {
        assert_eq!(declared(&deps, name), DeclaredLicense::NotInCache, "{name}");
    }
}

#[test]
fn the_c_library_decides_on_linux() {
    let deps = read_on("platforms", Some("linux-x64-glibc"));
    // The glibc build should be here, so it's missing; the musl one isn't for this machine.
    assert_eq!(declared(&deps, "fx-linux-x64"), DeclaredLicense::NotInCache);
    assert!(matches!(
        declared(&deps, "fx-linux-x64-musl"),
        DeclaredLicense::OtherPlatform { .. }
    ));
    assert!(matches!(
        declared(&deps, "fx-darwin-arm64-missing"),
        DeclaredLicense::OtherPlatform { .. }
    ));
}

#[test]
fn on_an_unknown_platform_nothing_is_for_another_platform() {
    let deps = read_on("platforms", None);
    for name in ["fx-linux-x64", "fx-win32-string", "fx-darwin-arm64-missing"] {
        assert_eq!(declared(&deps, name), DeclaredLicense::NotInCache, "{name}");
    }
}
