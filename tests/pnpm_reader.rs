//! Tests for pnpm projects, read by the npm reader. They use only the
//! hand-made projects under `tests/fixtures/pnpm/projects/`, never a real
//! node_modules or pnpm store.

use std::path::PathBuf;

use licheck::model::{DeclaredLicense, Ecosystem, RawDependency};
use licheck::platform::{Platform, PlatformRequirement};
use licheck::readers::npm::NpmReader;
use licheck::readers::{EcosystemReader, ReadError, Reading};

fn project(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pnpm/projects")
        .join(name)
}

/// Reads a fixture project as installed on darwin-arm64, so results don't
/// depend on the machine running the tests.
fn read(name: &str) -> Result<Reading, ReadError> {
    NpmReader::for_platform(Some(Platform::parse("darwin-arm64").expect("platform")))
        .read(&project(name))
}

fn read_ok(name: &str) -> Reading {
    read(name).expect("fixture project should be readable")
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

fn declared(deps: &[RawDependency], name: &str, version: &str) -> DeclaredLicense {
    dep(deps, name, version).declared.clone()
}

fn expression(text: &str) -> DeclaredLicense {
    DeclaredLicense::Expression(text.to_string())
}

#[test]
fn reads_every_package_of_the_project_but_not_pnpm_itself() {
    let reading = read_ok("basic");
    let mut names: Vec<(&str, &str)> = reading
        .dependencies
        .iter()
        .map(|dep| (dep.name.as_str(), dep.version.as_str()))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ("@esbuild/darwin-arm64", "0.28.2"),
            ("@esbuild/linux-x64", "0.28.2"),
            ("@scope/b", "2.0.0"),
            ("a", "1.0.0"),
            ("c", "1.0.0"),
            ("d", "1.0.0"),
            ("e", "1.0.0"),
            ("f", "1.0.0"),
            ("git-dep", "1.0.0"),
            ("local-dep", "1.0.0"),
            ("missing", "1.0.0"),
            ("needs-linux", "1.0.0"),
            ("tar-dep", "1.0.0"),
        ]
    );
    assert!(
        reading
            .dependencies
            .iter()
            .all(|dep| dep.ecosystem == Ecosystem::Npm),
        "pnpm packages are npm packages"
    );
    assert!(reading.failures.is_empty(), "{:?}", reading.failures);
    assert_eq!(reading.notes.len(), 1, "{:?}", reading.notes);
    assert!(
        reading.notes[0].contains("package manager"),
        "{:?}",
        reading.notes
    );
}

#[test]
fn licenses_come_from_the_installed_packages_in_the_virtual_store() {
    let deps = read_ok("basic").dependencies;
    assert_eq!(declared(&deps, "a", "1.0.0"), expression("MIT"));
    assert_eq!(
        declared(&deps, "@scope/b", "2.0.0"),
        expression("Apache-2.0")
    );
    // In a folder whose name carries the peer: found by its package.json.
    assert_eq!(declared(&deps, "c", "1.0.0"), expression("ISC"));
    assert_eq!(declared(&deps, "tar-dep", "1.0.0"), expression("MIT"));
    assert_eq!(
        declared(&deps, "git-dep", "1.0.0"),
        expression("BSD-3-Clause")
    );
}

#[test]
fn see_license_in_points_to_the_file_in_the_package() {
    let deps = read_ok("basic").dependencies;
    assert_eq!(
        declared(&deps, "e", "1.0.0"),
        DeclaredLicense::File(
            project("basic").join("node_modules/.pnpm/e@1.0.0/node_modules/e/LICENSE.md")
        )
    );
}

#[test]
fn copies_that_disagree_are_not_guessed() {
    let deps = read_ok("basic").dependencies;
    match declared(&deps, "d", "1.0.0") {
        DeclaredLicense::Unreadable(reason) => {
            assert!(reason.contains("different licenses"), "{reason}")
        }
        other => panic!("expected Unreadable, got {other:?}"),
    }
}

#[test]
fn links_and_tool_folders_are_never_read() {
    let deps = read_ok("basic").dependencies;
    // node_modules/missing links to a folder outside the project, and
    // node_modules/.ignored is a decoy "a" under another license.
    assert_eq!(
        declared(&deps, "missing", "1.0.0"),
        DeclaredLicense::NotInCache
    );
    assert_eq!(declared(&deps, "a", "1.0.0"), expression("MIT"));
}

#[test]
fn an_out_of_date_install_is_not_in_cache() {
    let deps = read_ok("basic").dependencies;
    // f 0.9.0 is installed, but the lockfile locks 1.0.0.
    assert_eq!(declared(&deps, "f", "1.0.0"), DeclaredLicense::NotInCache);
}

#[test]
fn a_local_folder_is_not_checked() {
    let deps = read_ok("basic").dependencies;
    assert_eq!(
        declared(&deps, "local-dep", "1.0.0"),
        DeclaredLicense::LocalPath
    );
    assert_eq!(dep(&deps, "local-dep", "1.0.0").source, None);
}

#[test]
fn source_is_the_tarball_or_git_url_and_unknown_for_registry_packages() {
    let deps = read_ok("basic").dependencies;
    assert_eq!(
        dep(&deps, "tar-dep", "1.0.0").source.as_deref(),
        Some("https://example.com/tar-dep-1.0.0.tgz")
    );
    assert_eq!(
        dep(&deps, "git-dep", "1.0.0").source.as_deref(),
        Some("git+https://git.example.com/git-dep.git#abc123")
    );
    assert_eq!(dep(&deps, "a", "1.0.0").source, None);
}

#[test]
fn optional_packages_for_other_platforms_are_told_apart_from_missing_ones() {
    let deps = read_ok("basic").dependencies;
    assert_eq!(
        declared(&deps, "@esbuild/darwin-arm64", "0.28.2"),
        expression("MIT")
    );
    assert_eq!(
        declared(&deps, "@esbuild/linux-x64", "0.28.2"),
        DeclaredLicense::OtherPlatform {
            requirement: PlatformRequirement {
                os: vec!["linux".into()],
                cpu: vec!["x64".into()],
                libc: vec![],
            },
            lockfile_license: None,
            needed_by: None,
        }
    );
    // Not optional: pnpm would have failed, so it is simply missing.
    assert_eq!(
        declared(&deps, "needs-linux", "1.0.0"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn the_hoisted_layout_is_read_too() {
    let deps = read_ok("hoisted").dependencies;
    assert_eq!(declared(&deps, "a", "1.0.0"), expression("MIT"));
    assert_eq!(declared(&deps, "b", "1.0.0"), expression("ISC"));
    assert_eq!(declared(&deps, "b", "2.0.0"), expression("0BSD"));
    assert_eq!(deps.len(), 3);
}

#[test]
fn a_lockfile_with_only_pnpm_itself_has_no_dependencies() {
    let reading = read_ok("env-only");
    assert!(
        reading.dependencies.is_empty(),
        "{:?}",
        reading.dependencies
    );
    assert_eq!(reading.notes.len(), 1, "{:?}", reading.notes);
}

#[test]
fn older_and_newer_lockfile_formats_are_reported_as_unsupported() {
    for (name, expected) in [("v6", "pnpm 9 or later"), ("next-format", "pnpm 13")] {
        match read(name) {
            Err(ReadError::Unsupported { path, reason }) => {
                assert!(reason.contains(expected), "{name}: {reason}");
                assert_eq!(path, project(name).join("pnpm-lock.yaml"));
            }
            other => panic!("{name}: expected Unsupported, got {other:?}"),
        }
    }
}

#[test]
fn a_broken_lockfile_is_a_parse_error_naming_the_file() {
    for (name, expected) in [("broken", ""), ("no-version", "no lockfileVersion")] {
        match read(name) {
            Err(ReadError::Parse { path, message }) => {
                assert_eq!(path, project(name).join("pnpm-lock.yaml"));
                assert!(message.contains(expected), "{name}: {message}");
            }
            other => panic!("{name}: expected Parse, got {other:?}"),
        }
    }
}

#[test]
fn an_npm_and_a_pnpm_lockfile_together_are_an_error() {
    match read("both") {
        Err(error @ ReadError::SeveralLockfiles { .. }) => {
            let text = error.to_string();
            assert!(text.contains("package-lock.json"), "{text}");
            assert!(text.contains("pnpm-lock.yaml"), "{text}");
        }
        other => panic!("expected SeveralLockfiles, got {other:?}"),
    }
}

#[test]
fn a_workspace_package_points_to_the_workspace_lockfile() {
    let package = project("workspace").join("packages/app");
    match read("workspace/packages/app") {
        Err(ReadError::LockfileAbove { path, lockfile }) => {
            assert_eq!(path, package);
            assert_eq!(lockfile, project("workspace").join("pnpm-lock.yaml"));
        }
        other => panic!("expected LockfileAbove, got {other:?}"),
    }
}

// --- packages skipped along with builds for other platforms ----------------

fn wasm32() -> PlatformRequirement {
    PlatformRequirement {
        os: vec![],
        cpu: vec!["wasm32".into()],
        libc: vec![],
    }
}

fn needed_only_by(deps: &[RawDependency], name: &str) -> Option<String> {
    match declared(deps, name, "1.0.0") {
        DeclaredLicense::OtherPlatform {
            requirement,
            lockfile_license: None,
            needed_by,
        } if requirement == wasm32() => needed_by,
        other => panic!("{name}: expected OtherPlatform for wasm32, got {other:?}"),
    }
}

#[test]
fn a_package_needed_only_by_a_build_for_another_platform_gets_its_platform() {
    let deps = read_ok("skipped-chain").dependencies;
    // The build itself has its own platform, so no "needed by".
    assert_eq!(needed_only_by(&deps, "wasm-build"), None);
    for name in ["runtime", "real-rt"] {
        assert_eq!(
            needed_only_by(&deps, name).as_deref(),
            Some("wasm-build 1.0.0"),
            "{name}"
        );
    }
    // Through another skipped package: named after the build at the end.
    assert_eq!(
        needed_only_by(&deps, "core").as_deref(),
        Some("wasm-build 1.0.0")
    );
    // Two builds with the same platform: both named.
    assert_eq!(
        needed_only_by(&deps, "helper").as_deref(),
        Some("twin-a 1.0.0, twin-b 1.0.0")
    );
}

#[test]
fn anything_used_elsewhere_or_unclear_stays_not_in_cache() {
    let deps = read_ok("skipped-chain").dependencies;
    for (name, why) in [
        ("shared", "needed by builds for different platforms"),
        ("direct", "a direct dependency of the project"),
        ("needed-by-installed", "needed by an installed package"),
        ("lonely", "needed by nothing"),
        ("required-rt", "not optional, so pnpm must install it"),
        ("loop-a", "in a cycle"),
        ("loop-b", "in a cycle"),
    ] {
        assert_eq!(
            declared(&deps, name, "1.0.0"),
            DeclaredLicense::NotInCache,
            "{name}: {why}"
        );
    }
    assert_eq!(declared(&deps, "installed", "1.0.0"), expression("MIT"));
}
