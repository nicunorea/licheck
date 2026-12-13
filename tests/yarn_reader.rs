//! Tests for Yarn projects, read by the npm reader. They use only the
//! hand-made projects and cache under `tests/fixtures/yarn/`, never a real
//! node_modules or Yarn cache.

use std::path::PathBuf;

use licheck::model::{DeclaredLicense, Ecosystem, RawDependency};
use licheck::platform::{Platform, PlatformRequirement};
use licheck::readers::npm::NpmReader;
use licheck::readers::{EcosystemReader, ReadError, Reading};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/yarn")
}

fn project(name: &str) -> PathBuf {
    fixtures().join("projects").join(name)
}

/// A reader for darwin-arm64, so results don't depend on the machine
/// running the tests, with the fixture Yarn cache.
fn reader() -> NpmReader {
    NpmReader::for_platform(Some(Platform::parse("darwin-arm64").expect("platform")))
        .with_yarn_cache(Some(fixtures().join("cache/v6")))
}

fn read(name: &str) -> Result<Reading, ReadError> {
    reader().read(&project(name))
}

fn read_ok(name: &str) -> Vec<RawDependency> {
    read(name)
        .expect("fixture project should be readable")
        .dependencies
}

fn names(deps: &[RawDependency]) -> Vec<(&str, &str)> {
    let mut names: Vec<(&str, &str)> = deps
        .iter()
        .map(|dep| (dep.name.as_str(), dep.version.as_str()))
        .collect();
    names.sort();
    names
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

fn unsupported_reason(name: &str) -> &'static str {
    match read(name) {
        Err(ReadError::Unsupported { reason, .. }) => reason,
        other => panic!("{name}: expected Unsupported, got {other:?}"),
    }
}

// --- Yarn 2 to 4 -------------------------------------------------------------

#[test]
fn reads_every_package_but_not_the_workspaces() {
    let deps = read_ok("berry");
    assert_eq!(
        names(&deps),
        [
            ("@esbuild/darwin-arm64", "0.28.2"),
            ("@esbuild/linux-x64", "0.28.2"),
            ("@scope/b", "2.0.0"),
            ("a", "1.0.0"),
            ("esb", "0.28.2"),
            ("git-dep", "1.0.0"),
            ("local-dep", "0.0.0-use.local"),
            ("m-dep", "1.0.0"),
            ("missing", "1.0.0"),
            ("needs-linux", "1.0.0"),
            ("orphan", "1.0.0"),
            ("shared-rt", "1.0.0"),
            ("typescript", "6.0.3"),
            ("wasm-build", "1.0.0"),
            ("wasm-direct", "1.0.0"),
            ("wasm-rt", "1.0.0"),
        ]
    );
    assert!(
        deps.iter().all(|dep| dep.ecosystem == Ecosystem::Npm),
        "Yarn packages are npm packages"
    );
}

#[test]
fn licenses_come_from_node_modules_and_links_are_never_read() {
    let deps = read_ok("berry");
    // An alias of "a" is the same package; the GPL copies behind links and
    // in a tool folder are not read.
    assert_eq!(declared(&deps, "a", "1.0.0"), expression("MIT"));
    // Two copies, one nested, that agree.
    assert_eq!(
        declared(&deps, "@scope/b", "2.0.0"),
        expression("Apache-2.0")
    );
    // Installed only in the workspace package's own node_modules; the GPL
    // copies behind links outside the project or into a node_modules are
    // not read.
    assert_eq!(
        declared(&deps, "m-dep", "1.0.0"),
        expression("BSD-2-Clause")
    );
    assert_eq!(
        declared(&deps, "missing", "1.0.0"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn a_patched_package_is_the_package_it_patches() {
    let deps = read_ok("berry");
    let typescript = dep(&deps, "typescript", "6.0.3");
    assert_eq!(typescript.declared, expression("Apache-2.0"));
    assert_eq!(typescript.source, None);
}

#[test]
fn source_is_kept_for_git_and_unknown_for_registry_packages() {
    let deps = read_ok("berry");
    assert_eq!(
        dep(&deps, "git-dep", "1.0.0").source.as_deref(),
        Some("https://github.com/o/git-dep.git#commit=abc123")
    );
    assert_eq!(dep(&deps, "a", "1.0.0").source, None);
    assert_eq!(
        declared(&deps, "local-dep", "0.0.0-use.local"),
        DeclaredLicense::LocalPath
    );
}

fn requirement(os: &[&str], cpu: &[&str]) -> PlatformRequirement {
    PlatformRequirement {
        os: os.iter().map(|value| value.to_string()).collect(),
        cpu: cpu.iter().map(|value| value.to_string()).collect(),
        libc: Vec::new(),
    }
}

#[test]
fn optional_builds_for_other_platforms_are_told_apart_from_missing_ones() {
    let deps = read_ok("berry");
    assert_eq!(
        declared(&deps, "@esbuild/darwin-arm64", "0.28.2"),
        expression("MIT")
    );
    assert_eq!(
        declared(&deps, "@esbuild/linux-x64", "0.28.2"),
        DeclaredLicense::OtherPlatform {
            requirement: requirement(&["linux"], &["x64"]),
            lockfile_license: None,
            needed_by: None,
        }
    );
    // Required, so Yarn would have failed instead of skipping it; and a
    // package nothing leads to isn't taken to be optional.
    assert_eq!(
        declared(&deps, "needs-linux", "1.0.0"),
        DeclaredLicense::NotInCache
    );
    assert_eq!(
        declared(&deps, "orphan", "1.0.0"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn a_package_needed_only_by_a_build_for_another_platform_gets_its_platform() {
    let deps = read_ok("berry");
    assert_eq!(
        declared(&deps, "wasm-rt", "1.0.0"),
        DeclaredLicense::OtherPlatform {
            requirement: requirement(&[], &["wasm32"]),
            lockfile_license: None,
            needed_by: Some("wasm-build 1.0.0".to_string()),
        }
    );
    // Needed by builds for two different platforms, or by the project
    // itself: not guessed.
    assert_eq!(
        declared(&deps, "shared-rt", "1.0.0"),
        DeclaredLicense::NotInCache
    );
    assert_eq!(
        declared(&deps, "wasm-direct", "1.0.0"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn yarns_pnpm_style_layout_is_read_too() {
    let deps = read_ok("berry-store");
    assert_eq!(names(&deps), [("a", "1.0.0"), ("c", "1.0.0")]);
    assert_eq!(declared(&deps, "a", "1.0.0"), expression("MIT"));
    assert_eq!(declared(&deps, "c", "1.0.0"), expression("ISC"));
}

#[test]
fn plug_n_play_is_reported_as_unsupported() {
    for name in ["pnp", "pnp-setting"] {
        let reason = unsupported_reason(name);
        assert!(reason.contains("Plug'n'Play"), "{name}: {reason}");
        assert!(
            reason.contains("nodeLinker: node-modules"),
            "{name}: {reason}"
        );
        assert!(
            !reason.contains("no node_modules folder"),
            "{name}: {reason}"
        );
    }
    // Without a setting or an install, Yarn's default is Plug'n'Play.
    let reason = unsupported_reason("no-linker");
    assert!(reason.contains("no node_modules folder"), "{reason}");
}

#[test]
fn other_lockfile_versions_and_yarn_6_are_reported() {
    assert!(unsupported_reason("too-new").contains("newer"));
    assert!(unsupported_reason("next").contains("Yarn 6"));
    for name in ["too-old", "unknown", "berry-broken"] {
        match read(name) {
            Err(ReadError::Parse { path, .. }) => {
                assert!(path.ends_with("yarn.lock"), "{name}: {}", path.display())
            }
            other => panic!("{name}: expected Parse, got {other:?}"),
        }
    }
}

// --- Yarn 1 --------------------------------------------------------------------

#[test]
fn yarn_1_lockfiles_are_read() {
    let deps = read_ok("classic");
    assert_eq!(
        names(&deps),
        [
            ("@scope/b", "2.0.0"),
            ("@scope/plat", "1.0.0"),
            ("a", "1.0.0"),
            ("cache-incomplete", "1.0.0"),
            ("cache-other-hash", "1.0.0"),
            ("cache-wrong-version", "1.0.0"),
            ("fsevents", "2.3.3"),
            ("git-dep", "1.0.0"),
            ("local-dep", "1.0.0"),
            ("missing", "1.0.0"),
            ("nested-dep", "1.0.0"),
            ("old-plat", "1.0.0"),
            // Two aliases and its own name: one package.
            ("sw", "1.0.0"),
        ]
    );
    assert_eq!(declared(&deps, "a", "1.0.0"), expression("MIT"));
    assert_eq!(declared(&deps, "sw", "1.0.0"), expression("MIT"));
    assert_eq!(
        declared(&deps, "local-dep", "1.0.0"),
        DeclaredLicense::LocalPath
    );
}

#[test]
fn yarn_1_sources_drop_the_tarball_hash_but_keep_git_commits() {
    let deps = read_ok("classic");
    assert_eq!(
        dep(&deps, "a", "1.0.0").source.as_deref(),
        Some("https://registry.yarnpkg.com/a/-/a-1.0.0.tgz")
    );
    assert_eq!(
        dep(&deps, "git-dep", "1.0.0").source.as_deref(),
        Some("https://github.com/o/git-dep.git#abc123")
    );
    assert_eq!(dep(&deps, "local-dep", "1.0.0").source, None);
}

#[test]
fn packages_not_installed_are_read_from_yarns_cache_if_exactly_the_same() {
    let deps = read_ok("classic");
    assert_eq!(declared(&deps, "fsevents", "2.3.3"), expression("MIT"));
    assert_eq!(declared(&deps, "@scope/plat", "1.0.0"), expression("0BSD"));
    // An older lockfile without integrity: a cache folder without the suffix.
    assert_eq!(declared(&deps, "old-plat", "1.0.0"), expression("Zlib"));
    // Not fully unpacked, another tarball, another version: not used.
    for name in [
        "cache-incomplete",
        "cache-other-hash",
        "cache-wrong-version",
        "missing",
    ] {
        assert_eq!(
            declared(&deps, name, "1.0.0"),
            DeclaredLicense::NotInCache,
            "{name}"
        );
    }
}

#[test]
fn without_a_cache_packages_not_installed_are_not_in_cache() {
    let deps = NpmReader::for_platform(None)
        .read(&project("classic"))
        .expect("readable")
        .dependencies;
    assert_eq!(
        declared(&deps, "fsevents", "2.3.3"),
        DeclaredLicense::NotInCache
    );
    assert_eq!(declared(&deps, "a", "1.0.0"), expression("MIT"));
    // Installed in a workspace package's own node_modules, not cached.
    assert_eq!(declared(&deps, "nested-dep", "1.0.0"), expression("MIT"));
}

#[test]
fn a_broken_yarn_1_lockfile_names_the_line() {
    match read("classic-broken") {
        Err(ReadError::Parse { path, message }) => {
            assert!(path.ends_with("yarn.lock"), "{}", path.display());
            assert!(message.contains("line 6"), "{message}");
        }
        other => panic!("expected Parse, got {other:?}"),
    }
}

// --- lockfiles ---------------------------------------------------------------

#[test]
fn a_yarn_and_another_lockfile_together_are_an_error() {
    for (name, other) in [
        ("with-npm", "package-lock.json"),
        ("with-pnpm", "pnpm-lock.yaml"),
    ] {
        match read(name) {
            Err(ReadError::SeveralLockfiles { first, second }) => {
                assert!(first.ends_with(other), "{name}: {}", first.display());
                assert!(
                    second.ends_with("yarn.lock"),
                    "{name}: {}",
                    second.display()
                );
            }
            other => panic!("{name}: expected SeveralLockfiles, got {other:?}"),
        }
    }
}

#[test]
fn a_workspace_package_points_to_the_yarn_lockfile() {
    match reader().read(&project("workspace").join("packages/app")) {
        Err(ReadError::LockfileAbove { lockfile, .. }) => {
            assert_eq!(lockfile, project("workspace").join("yarn.lock"))
        }
        other => panic!("expected LockfileAbove, got {other:?}"),
    }
}
