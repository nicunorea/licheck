//! Tests for the NuGet reader. They use only the hand-made fixtures under
//! `tests/fixtures/nuget/`, never the real NuGet packages folder.

use std::path::PathBuf;

use licheck::model::{DeclaredLicense, Ecosystem, RawDependency};
use licheck::readers::nuget::NuGetReader;
use licheck::readers::{EcosystemReader, ReadError};

/// `tests/fixtures/nuget/`, found from the crate root so tests work from any folder.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nuget")
}

/// A reader whose packages folder is the fake one.
fn reader() -> NuGetReader {
    NuGetReader::new(fixtures().join("packages"))
}

fn project(name: &str) -> PathBuf {
    fixtures().join("projects").join(name)
}

/// Reads one fixture project; fails the test if the whole read fails.
fn read_project(name: &str) -> Vec<RawDependency> {
    reader()
        .read(&project(name))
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

// --- license fields --------------------------------------------------------

#[test]
fn expression_wins_over_license_url() {
    let deps = read_project("lockfile");
    assert_eq!(
        declared(&deps, "Fx.Expression"),
        DeclaredLicense::Expression("MIT OR Apache-2.0".to_string())
    );
}

#[test]
fn license_file_is_inside_the_package_folder() {
    let deps = read_project("lockfile");
    assert_eq!(
        declared(&deps, "Fx.File"),
        DeclaredLicense::File(fixtures().join("packages/fx.file/1.0.0/docs/LICENSE.txt"))
    );
}

#[test]
fn license_url_only_is_reported_as_written() {
    let deps = read_project("lockfile");
    assert_eq!(
        declared(&deps, "Fx.UrlOnly"),
        DeclaredLicense::Url("https://example.com/fx-urlonly/LICENSE".to_string())
    );
}

#[test]
fn no_license_information_is_missing() {
    let deps = read_project("lockfile");
    assert_eq!(declared(&deps, "Fx.Missing"), DeclaredLicense::Missing);
}

#[test]
fn short_version_in_nuspec_still_matches() {
    // The nuspec says 1.0; NuGet's folder and the lock file say 1.0.0.
    let deps = read_project("lockfile");
    assert_eq!(
        declared(&deps, "Fx.ShortVersion"),
        DeclaredLicense::Expression("MIT".to_string())
    );
}

// --- not in cache ----------------------------------------------------------

#[test]
fn package_absent_from_cache_is_not_in_cache() {
    let deps = read_project("lockfile");
    assert_eq!(declared(&deps, "Fx.NotCached"), DeclaredLicense::NotInCache);
}

#[test]
fn unfinished_extraction_is_not_in_cache() {
    let deps = read_project("lockfile");
    assert_eq!(
        declared(&deps, "Fx.Unfinished"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn empty_packages_folder_means_not_in_cache() {
    let reader = NuGetReader::new(fixtures().join("no-such-packages-folder"));
    let deps = reader
        .read(&project("solution"))
        .expect("a missing packages folder is not an error")
        .dependencies;
    for dep in &deps {
        assert_eq!(dep.declared, DeclaredLicense::NotInCache, "{}", dep.name);
    }
}

// --- unreadable ------------------------------------------------------------

#[test]
fn missing_nuspec_is_unreadable() {
    let deps = read_project("lockfile");
    let reason = unreadable_reason(declared(&deps, "Fx.NoNuspec"));
    assert!(reason.contains("no fx.nonuspec.nuspec"), "reason: {reason}");
}

#[test]
fn nuspec_with_dtd_is_unreadable_not_expanded() {
    let deps = read_project("lockfile");
    let reason = unreadable_reason(declared(&deps, "Fx.Laughs"));
    assert!(reason.contains("could not parse"), "reason: {reason}");
}

#[test]
fn nuspec_for_another_package_is_unreadable() {
    let deps = read_project("lockfile");
    let reason = unreadable_reason(declared(&deps, "Fx.WrongId"));
    assert!(reason.contains("declares id"), "reason: {reason}");
}

#[test]
fn license_file_outside_the_package_is_unreadable() {
    let deps = read_project("lockfile");
    let reason = unreadable_reason(declared(&deps, "Fx.Escape"));
    assert!(
        reason.contains("leaves the package folder"),
        "reason: {reason}"
    );
}

#[test]
fn unknown_license_type_is_unreadable() {
    let deps = read_project("lockfile");
    let reason = unreadable_reason(declared(&deps, "Fx.OddType"));
    assert!(reason.contains("unknown license type"), "reason: {reason}");
}

// --- which file, which packages --------------------------------------------

#[test]
fn lock_file_wins_over_assets_file_and_project_entries_are_left_out() {
    let deps = read_project("lockfile");
    assert!(deps.iter().all(|dep| dep.name != "Fx.AssetsOnly"));
    assert!(deps.iter().all(|dep| dep.name != "fx.lib"));
    assert!(deps.iter().all(|dep| dep.ecosystem == Ecosystem::NuGet));
    // 13 lock file entries minus the project reference.
    assert_eq!(deps.len(), 12);
}

#[test]
fn assets_file_is_used_without_a_lock_file() {
    let deps = read_project("assets-only");
    assert_eq!(
        declared(&deps, "Fx.Expression"),
        DeclaredLicense::Expression("MIT OR Apache-2.0".to_string())
    );
    assert_eq!(declared(&deps, "Fx.Missing"), DeclaredLicense::Missing);
    assert!(deps.iter().all(|dep| dep.name != "Tool.Lib"));
    assert_eq!(deps.len(), 2);
}

#[test]
fn restore_output_in_the_artifacts_layout_is_read() {
    // UseArtifactsOutput: restore wrote artifacts/obj/Fx.Artifacts/ at the
    // repo root, two folders above the project, and no obj/ next to it.
    let deps = read_project("artifacts");
    assert_eq!(
        declared(&deps, "Fx.Expression"),
        DeclaredLicense::Expression("MIT OR Apache-2.0".to_string())
    );
    assert_eq!(declared(&deps, "Fx.Missing"), DeclaredLicense::Missing);
    assert_eq!(deps.len(), 2);
}

#[test]
fn artifacts_folder_above_the_checked_folder_is_not_used() {
    // Checking only src/: the artifacts folder is one level up, outside
    // what was asked for, so it isn't read.
    match reader().read(&project("artifacts").join("src")) {
        Err(ReadError::MissingLockfile { hint, .. }) => {
            assert!(
                hint.contains("artifacts/obj/<project>/project.assets.json"),
                "{hint}"
            );
        }
        other => panic!("expected MissingLockfile, got {other:?}"),
    }
}

#[test]
fn assets_file_written_for_another_project_is_an_error() {
    match reader().read(&project("assets-renamed")) {
        Err(error @ ReadError::Parse { .. }) => {
            let message = error.to_string();
            assert!(
                message.contains("written for project OldName, not Renamed"),
                "{message}"
            );
        }
        other => panic!("expected a parse error, got {other:?}"),
    }
}

// --- solution --------------------------------------------------------------

#[test]
fn solution_reads_every_framework_and_runtime() {
    let deps = read_project("solution");
    assert_eq!(
        declared(&deps, "Fx.Net8Only"),
        DeclaredLicense::Expression("Apache-2.0".to_string())
    );
    assert_eq!(
        declared(&deps, "Fx.Runtime.Osx"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn package_used_by_two_projects_is_listed_once() {
    // App spells it "Fx.Shared", Lib "fx.shared". The first spelling seen wins.
    let deps = read_project("solution");
    assert_eq!(
        declared(&deps, "Fx.Shared"),
        DeclaredLicense::Expression("MIT".to_string())
    );
    assert!(deps.iter().all(|dep| dep.name != "fx.shared"));
    assert_eq!(deps.len(), 3);
}

#[test]
fn project_files_in_bin_and_hidden_folders_are_not_read() {
    // Decoy.csproj and Hidden.csproj are SDK projects without restore
    // output. If either were read, it would be a failure.
    let reading = reader()
        .read(&project("solution"))
        .expect("solution should be readable");
    assert!(reading.failures.is_empty(), "{:?}", reading.failures);
    assert!(reading.notes.is_empty(), "{:?}", reading.notes);
}

// --- projects without packages, and partial reads ---------------------------

#[test]
fn legacy_project_without_packages_is_skipped_with_a_note() {
    let reading = reader()
        .read(&project("legacy-solution"))
        .expect("legacy solution should be readable");
    assert!(reading.failures.is_empty(), "{:?}", reading.failures);
    let names: Vec<&str> = reading
        .dependencies
        .iter()
        .map(|dep| dep.name.as_str())
        .collect();
    assert_eq!(names, ["Fx.Expression"]);
    let skipped = PathBuf::from("NoPackages").join("NoPackages.csproj");
    assert_eq!(reading.notes.len(), 1);
    assert!(
        reading.notes[0].starts_with(&format!(
            "1 project uses no NuGet packages and was skipped: {}.",
            skipped.display()
        )),
        "{}",
        reading.notes[0]
    );
    assert!(
        reading.notes[0].contains("Files they import aren't checked"),
        "{}",
        reading.notes[0]
    );
}

#[test]
fn only_projects_without_packages_read_as_empty_not_as_an_error() {
    let reading = reader()
        .read(&project("legacy-solution").join("NoPackages"))
        .expect("a project without packages is not an error");
    assert!(reading.dependencies.is_empty());
    assert!(reading.failures.is_empty());
    assert_eq!(reading.notes.len(), 1);
}

#[test]
fn one_unrestored_project_does_not_hide_the_others() {
    let reading = reader()
        .read(&project("legacy-mixed"))
        .expect("the readable project should still be read");
    let names: Vec<&str> = reading
        .dependencies
        .iter()
        .map(|dep| dep.name.as_str())
        .collect();
    assert_eq!(names, ["Fx.Expression"]);
    assert_eq!(reading.failures.len(), 1);
    match &reading.failures[0] {
        ReadError::MissingLockfile { path, .. } => assert_eq!(
            path,
            &project("legacy-mixed").join("Unrestored/packages.lock.json")
        ),
        other => panic!("expected MissingLockfile, got {other:?}"),
    }
    assert!(reading.notes.is_empty(), "{:?}", reading.notes);
}

#[test]
fn projects_that_may_use_packages_are_never_skipped() {
    // Each is one old-style project without restore output: a
    // PackageReference, a HintPath into a packages folder, a
    // PackageReference in a Directory.Build.props above it, SDK imports, or
    // a project file that can't be parsed.
    for name in [
        "legacy-package-reference",
        "legacy-hint-path",
        "legacy-directory-build",
        "legacy-sdk-import",
        "legacy-unparsable",
    ] {
        match reader().read(&project(name)) {
            Err(ReadError::MissingLockfile { .. }) => {}
            other => panic!("{name}: expected MissingLockfile, got {other:?}"),
        }
    }
}

// --- detect and whole-read errors ------------------------------------------

#[test]
fn detect_needs_a_project_or_solution_file() {
    assert!(reader().detect(&project("lockfile")));
    assert!(reader().detect(&project("solution")));
    assert!(!reader().detect(&project("solution/src")));
}

#[test]
fn unrestored_project_is_an_error() {
    match reader().read(&project("no-restore")) {
        Err(ReadError::MissingLockfile { path, hint }) => {
            assert_eq!(path, project("no-restore").join("packages.lock.json"));
            assert!(hint.contains("dotnet restore"), "hint: {hint}");
        }
        other => panic!("expected MissingLockfile, got {other:?}"),
    }
}

#[test]
fn packages_config_lists_every_package_as_written() {
    let deps = read_project("packages-config");
    let listed: Vec<(&str, &str)> = deps
        .iter()
        .map(|dep| (dep.name.as_str(), dep.version.as_str()))
        .collect();
    // Development dependencies are included; versions are kept as written.
    assert_eq!(
        listed,
        [
            ("Fx.Expression", "1.0.0.0"),
            ("Fx.File", "1.0.0"),
            ("Fx.NotRestored", "1.0.0"),
        ]
    );
}

#[test]
fn packages_config_licenses_come_from_the_global_packages_folder() {
    let deps = read_project("packages-config");
    // "1.0.0.0" is found in NuGet's normalized folder, fx.expression/1.0.0.
    assert_eq!(
        declared(&deps, "Fx.Expression"),
        DeclaredLicense::Expression("MIT OR Apache-2.0".into())
    );
    assert!(matches!(
        declared(&deps, "Fx.File"),
        DeclaredLicense::File(_)
    ));
    assert_eq!(
        declared(&deps, "Fx.NotRestored"),
        DeclaredLicense::NotInCache
    );
}

#[test]
fn restore_output_wins_over_a_leftover_packages_config() {
    // The leftover packages.config lists only Fx.UrlOnly.
    let deps = read_project("packages-config-migrated");
    let names: Vec<&str> = deps.iter().map(|dep| dep.name.as_str()).collect();
    assert_eq!(names, ["Fx.Expression", "Fx.Missing"]);
}

#[test]
fn a_malformed_packages_config_fails_the_read_naming_the_file() {
    for (name, expected) in [
        ("packages-config-broken", "without an id or version"),
        ("packages-config-range", "version range"),
        ("packages-config-wrong-root", "expected <packages>"),
    ] {
        match reader().read(&project(name)) {
            Err(ReadError::Parse { path, message }) => {
                assert_eq!(path, project(name).join("packages.config"), "{name}");
                assert!(message.contains(expected), "{name}: {message}");
            }
            other => panic!("{name}: expected Parse, got {other:?}"),
        }
    }
}

#[test]
fn solution_without_projects_is_an_error() {
    assert!(reader().detect(&project("no-projects")));
    match reader().read(&project("no-projects")) {
        Err(ReadError::NoProjects { path }) => assert_eq!(path, project("no-projects")),
        other => panic!("expected NoProjects, got {other:?}"),
    }
}

#[test]
fn unknown_lock_file_version_is_an_error() {
    match reader().read(&project("bad-lock-version")) {
        Err(ReadError::Parse { message, .. }) => {
            assert!(message.contains("version 99"), "message: {message}");
        }
        other => panic!("expected Parse, got {other:?}"),
    }
}

#[test]
fn feed_is_read_from_nupkg_metadata() {
    let deps = read_project("lockfile");
    let source = |name: &str| {
        deps.iter()
            .find(|dep| dep.name == name)
            .map(|dep| dep.source.clone())
            .expect(name)
    };
    assert_eq!(
        source("Fx.Expression").as_deref(),
        Some("https://api.nuget.org/v3/index.json")
    );
    // Not in the cache: the feed isn't known.
    assert_eq!(source("Fx.NotCached"), None);
}
