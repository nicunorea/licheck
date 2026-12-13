//! Tests for the Cargo reader. They use only the hand-made fixtures under
//! `tests/fixtures/cargo/`, never the real Cargo cache.

use std::path::PathBuf;

use licheck::model::{DeclaredLicense, Ecosystem, RawDependency};
use licheck::readers::cargo::CargoReader;
use licheck::readers::{EcosystemReader, ReadError};

/// `tests/fixtures/cargo/`, found from the crate root so tests work from any folder.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cargo")
}

/// The crates.io folder inside the fake Cargo home.
fn crates_io_dir() -> PathBuf {
    fixtures().join("home/registry/src/index.crates.io-1949cf8c6b5b557f")
}

/// A reader whose cache root is the fake Cargo home.
fn reader() -> CargoReader {
    CargoReader::new(fixtures().join("home"))
}

/// Reads one fixture project; fails the test if the whole read fails.
fn read_project(name: &str) -> Vec<RawDependency> {
    reader()
        .read(&fixtures().join("projects").join(name))
        .expect("fixture project should be readable")
        .dependencies
}

/// The declared license of one package. Fails the test unless the package is
/// listed exactly once.
fn declared(deps: &[RawDependency], name: &str) -> DeclaredLicense {
    let found: Vec<&RawDependency> = deps.iter().filter(|dep| dep.name == name).collect();
    assert_eq!(
        found.len(),
        1,
        "expected {name} exactly once, found {}",
        found.len()
    );
    found[0].declared.clone()
}

/// The reason text of an `Unreadable` status. Fails the test for any other status.
fn unreadable_reason(declared: DeclaredLicense) -> String {
    match declared {
        DeclaredLicense::Unreadable(reason) => reason,
        other => panic!("expected Unreadable, got {other:?}"),
    }
}

#[test]
fn expression_is_reported_as_written() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-expression"),
        DeclaredLicense::Expression("MIT OR Apache-2.0".to_string())
    );
}

#[test]
fn slash_syntax_is_not_normalized_by_reader() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-slash"),
        DeclaredLicense::Expression("MIT/Apache-2.0".to_string())
    );
}

#[test]
fn deprecated_id_is_passed_through() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-deprecated"),
        DeclaredLicense::Expression("GPL-2.0".to_string())
    );
}

#[test]
fn license_file_only() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-file-only"),
        DeclaredLicense::File(crates_io_dir().join("fx-file-only-1.0.0/LICENSE-CUSTOM"))
    );
}

#[test]
fn license_wins_over_license_file() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-both"),
        DeclaredLicense::Expression("MIT".to_string())
    );
}

#[test]
fn no_license_fields_is_missing() {
    let deps = read_project("registry");
    assert_eq!(declared(&deps, "fx-missing"), DeclaredLicense::Missing);
}

#[test]
fn empty_license_is_missing() {
    let deps = read_project("registry");
    assert_eq!(declared(&deps, "fx-empty"), DeclaredLicense::Missing);
}

#[test]
fn corrupt_manifest_is_unreadable_and_the_rest_is_still_read() {
    let deps = read_project("registry");
    let reason = unreadable_reason(declared(&deps, "fx-corrupt"));
    assert!(reason.contains("could not parse"), "reason: {reason}");
    // 18 locked packages minus the project itself.
    assert_eq!(deps.len(), 17);
}

#[test]
fn crate_without_cargo_ok_is_not_in_cache() {
    // The manifest is readable and declares MIT, but Cargo never finished
    // unpacking the crate, so licheck doesn't trust it.
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-unfinished"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn package_absent_from_cache_is_not_in_cache() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-not-cached"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn identical_copies_in_two_registries_are_fine() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-same-twice"),
        DeclaredLicense::Expression("MIT".to_string())
    );
}

#[test]
fn different_copies_in_two_registries_are_unreadable() {
    let deps = read_project("registry");
    let reason = unreadable_reason(declared(&deps, "fx-conflict"));
    assert!(
        reason.contains("different license fields"),
        "reason: {reason}"
    );
}

#[test]
fn alternative_registry_package_is_read() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-private"),
        DeclaredLicense::Expression("LicenseRef-Acme".to_string())
    );
}

/// Locked from a private registry, but only a same-named crate from crates.io
/// is cached. Its license must not be reported for the private one.
#[test]
fn package_cached_only_in_another_registry_is_not_in_cache() {
    let deps = read_project("registry");
    assert_eq!(declared(&deps, "fx-shadowed"), DeclaredLicense::NotInCache);
}

/// The reverse: locked from crates.io, but only cached from a private registry.
#[test]
fn crates_io_package_cached_only_in_private_registry_is_not_in_cache() {
    let deps = read_project("registry");
    assert_eq!(
        declared(&deps, "fx-public-only"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn unknown_source_kind_is_unreadable() {
    let deps = read_project("registry");
    let reason = unreadable_reason(declared(&deps, "fx-odd-source"));
    assert!(
        reason.contains("svn+https://example.com/fx-odd-source"),
        "reason: {reason}"
    );
}

#[test]
fn registry_url_without_host_is_unreadable() {
    let deps = read_project("registry");
    let reason = unreadable_reason(declared(&deps, "fx-bad-registry-url"));
    assert!(reason.contains("no host"), "reason: {reason}");
}

#[test]
fn project_itself_is_left_out_and_all_are_cargo() {
    let deps = read_project("registry");
    assert!(deps.iter().all(|dep| dep.name != "fx-registry-project"));
    assert!(deps.iter().all(|dep| dep.ecosystem == Ecosystem::Cargo));
}

#[test]
fn detect_needs_cargo_toml() {
    assert!(reader().detect(&fixtures().join("projects/registry")));
    assert!(!reader().detect(&fixtures().join("projects")));
}

#[test]
fn empty_cargo_home_means_not_in_cache() {
    let reader = CargoReader::new(fixtures().join("no-such-cargo-home"));
    let deps = reader
        .read(&fixtures().join("projects/registry"))
        .expect("a missing cache is not an error")
        .dependencies;
    let unreadable_anyway = ["fx-odd-source", "fx-bad-registry-url"];
    for dep in deps
        .iter()
        .filter(|dep| !unreadable_anyway.contains(&dep.name.as_str()))
    {
        assert_eq!(dep.declared, DeclaredLicense::NotInCache, "{}", dep.name);
    }
}

// --- workspace -----------------------------------------------------------

#[test]
fn own_workspace_members_are_left_out() {
    let deps = read_project("workspace");
    for own in ["fx-ws-root", "fx-ws-a", "fx-ws-b", "fx-ws-cli"] {
        assert!(
            deps.iter().all(|dep| dep.name != own),
            "{own} should be left out"
        );
    }
}

#[test]
fn excluded_member_and_outside_path_dep_are_local() {
    let deps = read_project("workspace");
    assert_eq!(
        declared(&deps, "fx-ws-excluded"),
        DeclaredLicense::LocalPath
    );
    assert_eq!(declared(&deps, "fx-shared"), DeclaredLicense::LocalPath);
}

#[test]
fn unsupported_member_pattern_is_reported_not_hidden() {
    // `extras/**` is not expanded, so its crate counts as a path dependency.
    let deps = read_project("workspace");
    assert_eq!(declared(&deps, "fx-ws-extra"), DeclaredLicense::LocalPath);
}

#[test]
fn workspace_registry_dependency_is_still_read() {
    let deps = read_project("workspace");
    assert_eq!(
        declared(&deps, "fx-expression"),
        DeclaredLicense::Expression("MIT OR Apache-2.0".to_string())
    );
    assert_eq!(deps.len(), 4);
}

// --- missing lockfile ----------------------------------------------------

#[test]
fn missing_lockfile_is_an_error() {
    let project = fixtures().join("projects/no-lockfile");
    assert!(reader().detect(&project));
    match reader().read(&project) {
        Err(ReadError::MissingLockfile { path, .. }) => {
            assert_eq!(path, project.join("Cargo.lock"));
        }
        other => panic!("expected MissingLockfile, got {other:?}"),
    }
}

// --- git -----------------------------------------------------------------

/// The finished `fx-repo` checkout inside the fake Cargo home.
fn fx_repo_checkout() -> PathBuf {
    fixtures().join("home/git/checkouts/fx-repo-0123456789abcdef/abc1234")
}

#[test]
fn git_license_is_inherited_from_workspace() {
    let deps = read_project("git");
    assert_eq!(
        declared(&deps, "fx-git-inherits"),
        DeclaredLicense::Expression("Apache-2.0".to_string())
    );
}

#[test]
fn git_license_file_is_relative_to_workspace_root() {
    let deps = read_project("git");
    assert_eq!(
        declared(&deps, "fx-git-file"),
        DeclaredLicense::File(fx_repo_checkout().join("LICENSE-WS"))
    );
}

#[test]
fn git_search_skips_hidden_and_target_folders() {
    // Decoys in `.github/` and `target/` have the same name but another
    // license. If either were read, the result would be Unreadable.
    let deps = read_project("git");
    assert_eq!(
        declared(&deps, "fx-git-own"),
        DeclaredLicense::Expression("MIT".to_string())
    );
}

#[test]
fn unfinished_git_checkout_is_not_in_cache() {
    let deps = read_project("git");
    assert_eq!(
        declared(&deps, "fx-git-unfinished"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn git_commit_without_checkout_is_not_in_cache() {
    let deps = read_project("git");
    assert_eq!(declared(&deps, "fx-git-gone"), DeclaredLicense::NotInCache);
}

#[test]
fn crate_missing_from_its_checkout_is_unreadable() {
    let deps = read_project("git");
    let reason = unreadable_reason(declared(&deps, "fx-git-absent"));
    assert!(
        reason.contains("no readable crate named fx-git-absent"),
        "reason: {reason}"
    );
}

#[test]
fn git_inheritance_without_root_license_is_unreadable() {
    let deps = read_project("git");
    let reason = unreadable_reason(declared(&deps, "fx-git-orphan"));
    assert!(
        reason.contains("license.workspace = true"),
        "reason: {reason}"
    );
}

#[test]
fn same_named_crates_with_different_licenses_in_checkout_are_unreadable() {
    // `crates/` and `vendor/` both hold an `fx-git-twice` 0.3.0. licheck
    // can't tell which one Cargo built, so it must not pick one.
    let deps = read_project("git");
    let reason = unreadable_reason(declared(&deps, "fx-git-twice"));
    assert!(
        reason.contains("different license fields"),
        "reason: {reason}"
    );
}

#[test]
fn git_license_with_workspace_false_is_unreadable() {
    let deps = read_project("git");
    let reason = unreadable_reason(declared(&deps, "fx-git-noinherit"));
    assert!(reason.contains("workspace = false"), "reason: {reason}");
}

#[test]
fn vendored_copy_with_other_version_is_ignored() {
    // `crates/` has fx-git-vendored 0.3.0 (inherited from the workspace),
    // `vendor/` an older 0.1.0 with another license. The lockfile asks for 0.3.0.
    let deps = read_project("git");
    assert_eq!(
        declared(&deps, "fx-git-vendored"),
        DeclaredLicense::Expression("MIT".to_string())
    );
}

#[test]
fn sources_are_kept_as_written_in_the_lockfile() {
    let deps = read_project("registry");
    let source = |name: &str| {
        deps.iter()
            .find(|dep| dep.name == name)
            .and_then(|dep| dep.source.clone())
    };
    assert_eq!(
        source("fx-expression").as_deref(),
        Some("registry+https://github.com/rust-lang/crates.io-index")
    );
    assert_eq!(
        source("fx-private").as_deref(),
        Some("sparse+https://example.com/index/")
    );
    // A path dependency has no source line.
    let workspace = read_project("workspace");
    let shared = workspace
        .iter()
        .find(|dep| dep.name == "fx-shared")
        .expect("fx-shared");
    assert_eq!(shared.source, None);
    // A git dependency keeps its full source, commit included.
    let git = read_project("git");
    assert!(git.iter().any(|dep| {
        dep.source
            .as_deref()
            .is_some_and(|source| source.starts_with("git+") && source.contains('#'))
    }));
}

#[test]
fn same_crate_from_two_registries_is_two_dependencies() {
    let deps = read_project("dual-source");
    let mut dual: Vec<(Option<&str>, &DeclaredLicense)> = deps
        .iter()
        .filter(|dep| dep.name == "fx-dual")
        .map(|dep| (dep.source.as_deref(), &dep.declared))
        .collect();
    dual.sort_by_key(|(source, _)| *source);
    assert_eq!(
        dual,
        [
            (
                Some("registry+https://github.com/rust-lang/crates.io-index"),
                &DeclaredLicense::Expression("MIT".to_string())
            ),
            (
                Some("sparse+https://example.com/index/"),
                &DeclaredLicense::Expression("LicenseRef-Acme-Internal".to_string())
            ),
        ]
    );
}
