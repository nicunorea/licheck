//! Tests for a full check. They use only fixtures: the projects under
//! `tests/fixtures/check/` and the Cargo and NuGet fixture caches.

use std::path::PathBuf;

use licheck::check::{CheckError, CheckOptions, Outcome, Report, check};
use licheck::model::Ecosystem;
use licheck::platform::Platform;
use licheck::readers::EcosystemReader;
use licheck::readers::cargo::CargoReader;
use licheck::readers::npm::NpmReader;
use licheck::readers::nuget::NuGetReader;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn readers() -> Vec<Box<dyn EcosystemReader>> {
    vec![
        Box::new(CargoReader::new(fixtures().join("cargo/home"))),
        Box::new(NuGetReader::new(fixtures().join("nuget/packages"))),
        // Pinned, so npm packages for other platforms read the same everywhere.
        Box::new(NpmReader::for_platform(Some(
            Platform::parse("darwin-arm64").expect("valid platform"),
        ))),
    ]
}

fn run(project: &str, options: CheckOptions) -> Result<Report, CheckError> {
    check(&fixtures().join("check").join(project), &readers(), options)
}

fn report(project: &str) -> Report {
    run(project, CheckOptions::default()).expect("the check should produce a report")
}

fn names(packages: &[licheck::check::PackageResult]) -> Vec<&str> {
    packages
        .iter()
        .map(|package| package.name.as_str())
        .collect()
}

#[test]
fn everything_allowed_is_pass() {
    let report = report("pass");
    assert_eq!(report.outcome, Outcome::Pass);
    assert_eq!(report.passed.count, 2);
    assert!(report.denied.is_empty() && report.needs_decision.is_empty());
    assert!(
        report.passed.packages.is_none(),
        "passed packages are counts unless asked"
    );
    assert!(
        report
            .to_text()
            .starts_with("licheck: PASS (2 packages: cargo 2)")
    );
}

#[test]
fn passed_packages_are_listed_when_asked() {
    let report = run("pass", CheckOptions { list_passed: true }).expect("report");
    let packages = report.passed.packages.expect("listed");
    assert_eq!(names(&packages), ["fx-expression", "fx-slash"]);
    // The slash in "MIT/Apache-2.0" was normalized, and that is noted.
    assert_eq!(packages[1].license, "MIT OR Apache-2.0");
    assert_eq!(packages[1].notes, ["`/` read as OR"]);
}

#[test]
fn packages_are_grouped_by_what_to_do() {
    let report = report("review");
    assert_eq!(report.outcome, Outcome::NeedsReview);
    assert_eq!(names(&report.needs_decision), ["fx-file-only"]);
    assert_eq!(names(&report.could_not_check), ["fx-not-cached"]);
    assert_eq!(report.passed.count, 3);
    assert_eq!(names(&report.passed.by_exception), ["fx-missing"]);
    assert_eq!(
        report.passed.by_exception[0].reason.as_deref(),
        Some("Checked with the author: MIT, metadata fix pending")
    );
}

#[test]
fn unused_exceptions_are_listed_for_ecosystems_that_were_read() {
    // fx-old 0.9.0 matches nothing. The NuGet exception isn't reported:
    // this project has no NuGet part, so NuGet wasn't read.
    let report = report("review");
    let unused: Vec<(Ecosystem, &str)> = report
        .unused_exceptions
        .iter()
        .map(|exception| (exception.ecosystem, exception.name.as_str()))
        .collect();
    assert_eq!(unused, [(Ecosystem::Cargo, "fx-old")]);
}

#[test]
fn a_denied_package_makes_the_outcome_denied() {
    let report = report("denied");
    assert_eq!(report.outcome, Outcome::Denied);
    assert_eq!(names(&report.denied), ["fx-deprecated"]);
    assert_eq!(report.denied[0].notes, ["deprecated SPDX id GPL-2.0"]);
}

#[test]
fn a_failed_reader_makes_the_outcome_incomplete_never_pass() {
    // Every Cargo package passes, but the NuGet project was never restored.
    let report = report("incomplete");
    assert_eq!(report.outcome, Outcome::Incomplete);
    assert_eq!(report.passed.count, 1);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].ecosystem, Ecosystem::NuGet);
    assert!(report.errors[0].message.contains("dotnet restore"));
    let text = report.to_text();
    assert!(text.starts_with("licheck: INCOMPLETE"), "{text}");
    assert!(text.contains("Not checked (1):"), "{text}");
}

#[test]
fn without_a_policy_there_are_no_verdicts() {
    let report = report("no-policy");
    assert_eq!(report.outcome, Outcome::NoPolicy);
    assert!(report.policy_file.is_none());
    assert_eq!(report.passed.count, 0);
    let found: Vec<(&str, usize)> = report
        .licenses_found
        .iter()
        .map(|count| (count.license.as_str(), count.packages))
        .collect();
    assert_eq!(found, [("MIT OR Apache-2.0", 2)]);
    // Facts that need attention are still shown.
    assert_eq!(names(&report.needs_decision), ["fx-file-only"]);
    assert_eq!(names(&report.could_not_check), ["fx-not-cached"]);
    assert!(report.to_text().contains("so there are no verdicts"));
}

#[test]
fn an_invalid_policy_stops_the_check() {
    match run("bad-policy", CheckOptions::default()) {
        Err(CheckError::Policy(error)) => {
            assert!(error.to_string().contains("spelled \"MIT\""), "{error}");
        }
        other => panic!("expected a policy error, got {other:?}"),
    }
}

#[test]
fn a_folder_with_no_project_is_an_error() {
    match run("unsupported", CheckOptions::default()) {
        Err(error @ CheckError::NoSupportedProject { .. }) => {
            let message = error.to_string();
            assert!(
                message.ends_with("(looked for Cargo, NuGet and npm projects)"),
                "{message}"
            );
        }
        other => panic!("expected NoSupportedProject, got {other:?}"),
    }
}

#[test]
fn projects_in_subfolders_are_suggested_never_checked() {
    // Found: src/managed (a solution) and tools/site (package.json). Not
    // found: node_modules and .hidden are skipped, a/b/c/deep is four levels
    // down, and src/managed/sub is inside a project already found.
    match run("nested", CheckOptions::default()) {
        Err(error @ CheckError::NoSupportedProject { .. }) => {
            let CheckError::NoSupportedProject { found_below, .. } = &error else {
                unreachable!()
            };
            let found: Vec<(PathBuf, Vec<Ecosystem>)> = found_below
                .iter()
                .map(|project| (project.path.clone(), project.ecosystems.clone()))
                .collect();
            let managed = PathBuf::from("src").join("managed");
            let site = PathBuf::from("tools").join("site");
            assert_eq!(
                found,
                [
                    (managed.clone(), vec![Ecosystem::NuGet]),
                    (site.clone(), vec![Ecosystem::Npm]),
                ]
            );
            let message = error.to_string();
            assert!(
                message.contains(&format!(
                    "Found below it: {} (nuget), {} (npm). Check one of those folders",
                    managed.display(),
                    site.display()
                )),
                "{message}"
            );
        }
        other => panic!("expected NoSupportedProject, got {other:?}"),
    }
}

#[test]
fn at_most_five_suggestions_are_named() {
    match run("many", CheckOptions::default()) {
        Err(error @ CheckError::NoSupportedProject { .. }) => {
            let message = error.to_string();
            assert!(message.contains("p5 (npm), and 2 more."), "{message}");
            assert!(!message.contains("p6"), "{message}");
        }
        other => panic!("expected NoSupportedProject, got {other:?}"),
    }
}

#[test]
fn every_report_ends_with_the_disclaimer() {
    for project in ["pass", "review", "denied", "incomplete", "no-policy"] {
        let report = report(project);
        assert_eq!(report.disclaimer, "License information, not legal advice.");
        assert!(
            report
                .to_text()
                .trim_end()
                .ends_with("License information, not legal advice."),
            "{project}"
        );
    }
}

#[test]
fn structured_output_uses_plain_names() {
    let json = serde_json::to_value(report("review")).expect("serializable");
    assert_eq!(json["outcome"], "needs_review");
    assert_eq!(json["needs_decision"][0]["ecosystem"], "cargo");
    assert_eq!(json["passed"]["count"], 3);
}

#[test]
fn packages_missing_from_the_cache_get_a_download_hint() {
    let report = report("review");
    assert_eq!(report.hints.len(), 1);
    assert_eq!(report.hints[0].ecosystem, Ecosystem::Cargo);
    assert!(report.hints[0].message.contains("cargo fetch --locked"));
    assert!(
        report
            .to_text()
            .contains("  Hint (cargo): Some crates aren't downloaded")
    );
    // A hint never changes the outcome.
    assert_eq!(report.outcome, Outcome::NeedsReview);
}

#[test]
fn a_partly_read_solution_is_incomplete_but_shows_what_was_read() {
    // WithPackages passes, Unrestored can't be read, NoPackages is skipped.
    let report = report("partial-nuget");
    assert_eq!(report.outcome, Outcome::Incomplete);
    assert_eq!(report.passed.count, 1);
    assert_eq!(report.errors.len(), 1);
    assert!(
        report.errors[0].message.contains("Unrestored"),
        "{}",
        report.errors[0].message
    );
    assert_eq!(report.notes.len(), 1);
    assert_eq!(report.notes[0].ecosystem, Ecosystem::NuGet);
    // Its package may be in the part that failed, so it isn't "unused".
    assert!(
        report.unused_exceptions.is_empty(),
        "{:?}",
        report.unused_exceptions
    );
    let text = report.to_text();
    assert!(text.starts_with("licheck: INCOMPLETE"), "{text}");
    assert!(
        text.contains("\nNotes:\n  nuget: 1 project uses no NuGet packages"),
        "{text}"
    );
}

#[test]
fn nuget_packages_missing_from_the_cache_get_a_restore_hint() {
    // The NuGet reader's own fixture project has Fx.NotCached.
    let report = check(
        &fixtures().join("nuget/projects/lockfile"),
        &readers(),
        CheckOptions::default(),
    )
    .expect("report");
    assert_eq!(report.hints.len(), 1);
    assert_eq!(report.hints[0].ecosystem, Ecosystem::NuGet);
    assert!(report.hints[0].message.contains("dotnet restore"));
}

#[test]
fn no_hint_when_every_package_is_in_the_cache() {
    assert!(report("pass").hints.is_empty());
    assert!(report("denied").hints.is_empty());
}

#[test]
fn the_summary_explains_the_outcome() {
    let expected = [
        (
            "pass",
            "licheck: PASS (2 packages: cargo 2)\nEvery package was checked",
        ),
        ("denied", "1 package has a license on the deny list."),
        ("incomplete", "so this is not a pass."),
        (
            "review",
            "1 package needs a decision and 1 could not be checked",
        ),
        ("no-policy", "so there are no verdicts."),
    ];
    for (project, text) in expected {
        let report = report(project);
        assert!(
            report.summary.contains(text),
            "{project}: {}",
            report.summary
        );
        assert!(report.to_text().starts_with(&report.summary), "{project}");
    }
}

#[test]
fn an_exception_pinned_to_a_source_passes_only_that_package() {
    let report = report("dual-source");
    // The private crate passes on its pinned exception, and the report says
    // where it came from, since that isn't crates.io.
    assert_eq!(report.passed.by_exception.len(), 1);
    let private = &report.passed.by_exception[0];
    assert_eq!(
        private.source.as_deref(),
        Some("sparse+https://example.com/index/")
    );
    // The same-named public crate doesn't: MIT isn't allowed here.
    assert_eq!(names(&report.needs_decision), ["fx-dual"]);
    assert_eq!(
        report.needs_decision[0].source.as_deref(),
        Some("registry+https://github.com/rust-lang/crates.io-index")
    );
    let text = report.to_text();
    assert!(
        text.contains("cargo fx-dual 1.0.0 (from sparse+https://example.com/index/) by exception"),
        "{text}"
    );
    // A crates.io package is shown without its source.
    assert!(
        text.contains("  cargo fx-dual 1.0.0  MIT: MIT is not on the allow list"),
        "{text}"
    );
    // The exception pinned to the old registry matches nothing.
    assert_eq!(report.unused_exceptions.len(), 1);
    assert!(
        text.contains("cargo fx-dual 1.0.0 (from sparse+https://old.example.com/index/)"),
        "{text}"
    );
}

#[test]
fn an_npm_project_is_checked_with_its_own_hint() {
    let report = check(
        &fixtures().join("npm/projects/basic"),
        &readers(),
        CheckOptions::default(),
    )
    .expect("report");
    assert_eq!(report.ecosystems.len(), 1);
    assert_eq!(report.ecosystems[0].ecosystem, Ecosystem::Npm);
    assert_eq!(report.ecosystems[0].packages, 14);
    // UNLICENSED goes to "needs a decision" with the proprietary reason.
    let unlicensed = report
        .needs_decision
        .iter()
        .find(|package| package.name == "fx-unlicensed")
        .expect("fx-unlicensed");
    assert!(
        unlicensed
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("proprietary")
    );
    // The package that isn't installed gets the npm ci hint.
    assert_eq!(report.hints.len(), 1);
    assert!(report.hints[0].message.contains("npm ci"));
    // A package from npmjs.org is listed without its source.
    let text = report.to_text();
    assert!(
        text.contains("npm fx-not-installed 1.0.0  unknown"),
        "{text}"
    );
}

// --- npm packages for other platforms ----------------------------------------

#[test]
fn without_npm_platforms_other_platform_builds_block_a_pass() {
    let report = report("npm-platforms-unset");
    assert_eq!(report.outcome, Outcome::NeedsReview);
    assert_eq!(report.passed.count, 1);
    assert_eq!(
        names(&report.not_installed_here),
        ["fx-tool-linux-x64", "fx-tool-win32-x64"]
    );
    let reason = report.not_installed_here[0].reason.as_deref().unwrap_or("");
    assert!(reason.contains("for linux-x64"), "{reason}");
    assert!(
        reason.contains("the lockfile says MIT, not verified"),
        "{reason}"
    );
    // Its own hint, not "run npm ci", which can't install them.
    assert_eq!(report.hints.len(), 1);
    assert!(report.hints[0].message.contains("[npm] platforms"));
    assert!(!report.hints[0].message.contains("npm ci"));
    let text = report.to_text();
    assert!(
        text.contains("Not installed on this platform (2):"),
        "{text}"
    );
    assert!(text.contains("2 could not be checked"), "{text}");
}

#[test]
fn builds_only_for_unlisted_platforms_do_not_block_a_pass() {
    let report = report("npm-platforms-mine");
    assert_eq!(report.outcome, Outcome::Pass);
    assert!(report.not_installed_here.is_empty());
    assert!(report.hints.is_empty(), "{:?}", report.hints);
    assert_eq!(
        names(&report.not_on_your_platforms),
        ["fx-tool-linux-x64", "fx-tool-win32-x64"]
    );
    let text = report.to_text();
    assert!(text.contains("Not used on your platforms (2):"), "{text}");
}

#[test]
fn a_build_for_a_listed_platform_still_needs_checking_there() {
    let report = report("npm-platforms-deployed");
    assert_eq!(report.outcome, Outcome::NeedsReview);
    assert_eq!(names(&report.not_installed_here), ["fx-tool-linux-x64"]);
    assert_eq!(names(&report.not_on_your_platforms), ["fx-tool-win32-x64"]);
    let reason = report.not_installed_here[0].reason.as_deref().unwrap_or("");
    assert!(reason.contains("licheck.toml lists linux-x64"), "{reason}");
    assert_eq!(report.hints.len(), 1);
    assert!(report.hints[0].message.contains("e.g. in CI"));
}
