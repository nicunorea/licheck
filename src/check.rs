//! Runs a full check of one project folder: every reader that recognizes
//! it, license normalization, and the project's policy. The result is a
//! `Report`, plain data that can be shown as text or sent as JSON.
//!
//! The top line, `outcome`, is what people and AI clients act on, so it can
//! only say "pass" when every package was checked and passed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Serialize;

use crate::license::{LicenseStatus, Note, normalize};
use crate::model::{Ecosystem, RawDependency, is_public_source};
use crate::policy::{POLICY_FILE, Policy, PolicyError, UnusedException, Verdict, non_spdx_reason};
use crate::readers::EcosystemReader;

/// Ends every report.
pub const DISCLAIMER: &str = "License information, not legal advice.";

/// Choices for one check.
#[derive(Debug, Clone, Copy, Default)]
pub struct CheckOptions {
    /// List every passed package, not only counts per license.
    pub list_passed: bool,
}

/// Why no report could be made at all.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// `found_below` names projects in subfolders, so the user can check one
    /// of those instead. licheck never picks one itself: it could be a
    /// sample or a test fixture.
    #[error(
        "no supported project found in {} (looked for Cargo, NuGet and npm projects){}",
        .path.display(),
        below_text(.found_below)
    )]
    NoSupportedProject {
        path: PathBuf,
        found_below: Vec<ProjectBelow>,
    },
    /// An invalid policy file stops the check: falling back to "no policy"
    /// would hide that the team's policy is broken.
    #[error(transparent)]
    Policy(#[from] PolicyError),
}

/// The result of one check.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Report {
    pub outcome: Outcome,
    /// The outcome in words and what it means, e.g. why there are no
    /// verdicts. The same text opens `to_text()`. Some clients show the
    /// model only this structured report, so the explanation is here too.
    pub summary: String,
    pub project: PathBuf,
    /// The policy file used, or `None` when there is none.
    pub policy_file: Option<PathBuf>,
    /// Packages read per ecosystem.
    pub ecosystems: Vec<EcosystemSummary>,
    /// Readers that failed, so part of the project was not checked.
    pub errors: Vec<ReaderFailure>,
    pub denied: Vec<PackageResult>,
    /// Not provably allowed; a human has to decide.
    pub needs_decision: Vec<PackageResult>,
    /// The license could not be determined, e.g. not downloaded.
    pub could_not_check: Vec<PackageResult>,
    /// npm packages built for other platforms, which npm never installs on
    /// this one, so their licenses couldn't be read. They block a pass: they
    /// may run where the project is deployed.
    pub not_installed_here: Vec<PackageResult>,
    /// What to do next about packages that could not be checked, one per
    /// ecosystem. Hints never change the outcome.
    pub hints: Vec<Hint>,
    /// Facts about the reading that don't change the outcome, e.g. projects
    /// skipped because they use no packages.
    pub notes: Vec<ReaderNote>,
    pub passed: PassedSummary,
    /// npm packages only for platforms that `[npm] platforms` in the policy
    /// doesn't list. Their licenses are unknown, but they don't run where the
    /// project does, so they don't block a pass.
    pub not_on_your_platforms: Vec<PackageResult>,
    /// SPDX expressions found and how many packages declare each. Filled
    /// only when there is no policy, as a starting point for writing one.
    pub licenses_found: Vec<LicenseCount>,
    pub unused_exceptions: Vec<UnusedException>,
    pub disclaimer: &'static str,
}

/// The top line of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Every package was checked and passed.
    Pass,
    /// At least one package's license is on the deny list.
    Denied,
    /// A reader failed, so part of the project was not checked at all.
    Incomplete,
    /// At least one package needs a human decision or couldn't be checked.
    NeedsReview,
    /// No policy file: licenses are listed without verdicts.
    NoPolicy,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EcosystemSummary {
    pub ecosystem: Ecosystem,
    pub packages: usize,
}

/// A suggested next step for one ecosystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Hint {
    pub ecosystem: Ecosystem,
    pub message: String,
}

/// Something one ecosystem's reader wants known, such as skipped projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ReaderNote {
    pub ecosystem: Ecosystem,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ReaderFailure {
    pub ecosystem: Ecosystem,
    pub message: String,
}

/// One package in a report section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PackageResult {
    pub ecosystem: Ecosystem,
    pub name: String,
    pub version: String,
    /// Where the package came from, as the tool recorded it.
    pub source: Option<String>,
    /// The license as normalized, or a short description when there is none.
    pub license: String,
    /// Notes from normalizing, e.g. a deprecated id.
    pub notes: Vec<String>,
    /// Why the package is in this section. For a package passed by a
    /// package exception, the exception's reason.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct PassedSummary {
    pub count: usize,
    /// Packages passed by the allow list, counted per license.
    pub by_license: Vec<LicenseCount>,
    /// Packages passed by a package exception. Always listed, since each is
    /// a human decision worth seeing.
    pub by_exception: Vec<PackageResult>,
    /// Every package passed by the allow list, only if asked for.
    pub packages: Option<Vec<PackageResult>>,
}

/// How many packages declare one license. Alternatives joined only by OR
/// count as one license in any order ("MIT OR Apache-2.0" and "Apache-2.0
/// OR MIT"), shown in the spelling most of them use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct LicenseCount {
    pub license: String,
    pub packages: usize,
}

/// A project in a subfolder of a folder that has none itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBelow {
    /// Relative to the checked folder.
    pub path: PathBuf,
    pub ecosystems: Vec<Ecosystem>,
}

/// How many folder levels below the checked folder are searched for
/// projects to suggest. A .NET solution in `src/managed/` is two.
const SEARCH_DEPTH: usize = 3;

/// The search stops after this many projects, and the message names the
/// first `NAMED_PROJECTS`.
const MAX_FOUND: usize = 20;
const NAMED_PROJECTS: usize = 5;

/// The suggestion part of the "no supported project" message.
fn below_text(found: &[ProjectBelow]) -> String {
    if found.is_empty() {
        return String::new();
    }
    let named: Vec<String> = found
        .iter()
        .take(NAMED_PROJECTS)
        .map(|project| {
            let ecosystems: Vec<&str> = project
                .ecosystems
                .iter()
                .map(|ecosystem| ecosystem_name(*ecosystem))
                .collect();
            format!("{} ({})", project.path.display(), ecosystems.join(", "))
        })
        .collect();
    let more = match found.len().saturating_sub(NAMED_PROJECTS) {
        0 => String::new(),
        n if found.len() >= MAX_FOUND => format!(", and {n} or more others"),
        n => format!(", and {n} more"),
    };
    format!(
        ". Found below it: {}{more}. Check one of those folders instead, giving its \
         absolute path.",
        named.join(", ")
    )
}

/// Projects in subfolders of `root`, up to `SEARCH_DEPTH` levels down, by
/// each reader's own `detect`. Hidden folders, symbolic links and build or
/// package folders are skipped, and so are the subfolders of a project
/// found. Sorted by path, so the message is the same every time.
fn projects_below(root: &Path, readers: &[&dyn EcosystemReader]) -> Vec<ProjectBelow> {
    let mut found = Vec::new();
    let mut level = vec![root.to_path_buf()];
    for _ in 0..SEARCH_DEPTH {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut subdirs: Vec<PathBuf> = entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .filter(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    !name.starts_with('.')
                        && !["node_modules", "bin", "obj", "target"].contains(&name.as_ref())
                })
                .map(|entry| entry.path())
                .collect();
            subdirs.sort();
            for subdir in subdirs {
                let ecosystems: Vec<Ecosystem> = readers
                    .iter()
                    .filter(|reader| reader.detect(&subdir))
                    .map(|reader| reader.ecosystem())
                    .collect();
                if ecosystems.is_empty() {
                    next.push(subdir);
                    continue;
                }
                found.push(ProjectBelow {
                    path: subdir.strip_prefix(root).unwrap_or(&subdir).to_path_buf(),
                    ecosystems,
                });
                if found.len() >= MAX_FOUND {
                    found.sort_by(|a, b| a.path.cmp(&b.path));
                    return found;
                }
            }
        }
        level = next;
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Checks the project in `project` with every reader that recognizes it.
pub fn check(
    project: &Path,
    readers: &[Box<dyn EcosystemReader>],
    options: CheckOptions,
) -> Result<Report, CheckError> {
    let detected: Vec<&dyn EcosystemReader> = readers
        .iter()
        .map(|reader| reader.as_ref())
        .filter(|reader| reader.detect(project))
        .collect();
    if detected.is_empty() {
        let all: Vec<&dyn EcosystemReader> = readers.iter().map(|reader| reader.as_ref()).collect();
        return Err(CheckError::NoSupportedProject {
            path: project.to_path_buf(),
            found_below: projects_below(project, &all),
        });
    }
    let policy = Policy::load(project)?;

    let mut report = Report {
        outcome: Outcome::Pass,
        summary: String::new(),
        project: project.to_path_buf(),
        policy_file: policy.as_ref().map(|_| project.join(POLICY_FILE)),
        ecosystems: Vec::new(),
        errors: Vec::new(),
        denied: Vec::new(),
        needs_decision: Vec::new(),
        could_not_check: Vec::new(),
        not_installed_here: Vec::new(),
        hints: Vec::new(),
        notes: Vec::new(),
        passed: PassedSummary::default(),
        not_on_your_platforms: Vec::new(),
        licenses_found: Vec::new(),
        unused_exceptions: Vec::new(),
        disclaimer: DISCLAIMER,
    };

    let mut all_deps: Vec<RawDependency> = Vec::new();
    let mut read_ecosystems = Vec::new();
    for reader in detected {
        match reader.read(project) {
            Ok(reading) => {
                let ecosystem = reader.ecosystem();
                report.ecosystems.push(EcosystemSummary {
                    ecosystem,
                    packages: reading.dependencies.len(),
                });
                // Only a complete reading can tell an exception is unused:
                // its package may be in the part that failed.
                if reading.failures.is_empty() {
                    read_ecosystems.push(ecosystem);
                }
                report
                    .errors
                    .extend(reading.failures.iter().map(|failure| ReaderFailure {
                        ecosystem,
                        message: failure.to_string(),
                    }));
                report.notes.extend(
                    reading
                        .notes
                        .into_iter()
                        .map(|message| ReaderNote { ecosystem, message }),
                );
                all_deps.extend(reading.dependencies);
            }
            Err(error) => report.errors.push(ReaderFailure {
                ecosystem: reader.ecosystem(),
                message: error.to_string(),
            }),
        }
    }
    all_deps.sort_by(|a, b| {
        (a.ecosystem, &a.name, &a.version, &a.source).cmp(&(
            b.ecosystem,
            &b.name,
            &b.version,
            &b.source,
        ))
    });

    let mut passed_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut found_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut passed_packages = Vec::new();
    // Ecosystems with a package in "could not check" because it isn't in
    // the cache: those get a hint on how to download it.
    let mut not_cached: BTreeSet<Ecosystem> = BTreeSet::new();
    for dep in &all_deps {
        let status = normalize(&dep.declared);
        let could_not_check = matches!(
            status,
            LicenseStatus::NotInCache | LicenseStatus::LocalPath | LicenseStatus::Unreadable(_)
        );
        let Some(policy) = &policy else {
            // No policy: no verdicts, only facts.
            match &status {
                LicenseStatus::Spdx { expression, .. } => {
                    *found_counts.entry(expression.clone()).or_default() += 1;
                }
                other => {
                    let entry = package_result(dep, &status, non_spdx_reason(other));
                    if matches!(status, LicenseStatus::OtherPlatform { .. }) {
                        report.not_installed_here.push(entry);
                    } else if could_not_check {
                        if matches!(status, LicenseStatus::NotInCache) {
                            not_cached.insert(dep.ecosystem);
                        }
                        report.could_not_check.push(entry);
                    } else {
                        report.needs_decision.push(entry);
                    }
                }
            }
            continue;
        };
        match policy.judge(
            dep.ecosystem,
            &dep.name,
            &dep.version,
            dep.source.as_deref(),
            &status,
        ) {
            Verdict::Pass { exception: None } => {
                report.passed.count += 1;
                let entry = package_result(dep, &status, None);
                *passed_counts.entry(entry.license.clone()).or_default() += 1;
                if options.list_passed {
                    passed_packages.push(entry);
                }
            }
            Verdict::Pass {
                exception: Some(reason),
            } => {
                report.passed.count += 1;
                report
                    .passed
                    .by_exception
                    .push(package_result(dep, &status, Some(reason)));
            }
            Verdict::Denied { reason } => {
                report
                    .denied
                    .push(package_result(dep, &status, Some(reason)));
            }
            Verdict::NotUsed { reason } => {
                report
                    .not_on_your_platforms
                    .push(package_result(dep, &status, Some(reason)));
            }
            Verdict::Review { reason } => {
                let entry = package_result(dep, &status, Some(reason));
                if matches!(status, LicenseStatus::OtherPlatform { .. }) {
                    report.not_installed_here.push(entry);
                } else if could_not_check {
                    if matches!(status, LicenseStatus::NotInCache) {
                        not_cached.insert(dep.ecosystem);
                    }
                    report.could_not_check.push(entry);
                } else {
                    report.needs_decision.push(entry);
                }
            }
        }
    }
    report.passed.by_license = counts(passed_counts);
    report.passed.packages = options.list_passed.then_some(passed_packages);
    report.licenses_found = counts(found_counts);
    report.hints = not_cached
        .into_iter()
        .map(|ecosystem| Hint {
            ecosystem,
            message: download_hint(ecosystem).to_string(),
        })
        .collect();
    if !report.not_installed_here.is_empty() {
        let has_platforms = policy
            .as_ref()
            .is_some_and(|policy| policy.npm_platforms().is_some());
        report.hints.push(Hint {
            ecosystem: Ecosystem::Npm,
            message: other_platform_hint(has_platforms),
        });
    }
    if let Some(policy) = &policy {
        report.unused_exceptions = policy.unused_exceptions(
            &read_ecosystems,
            all_deps.iter().map(|dep| {
                (
                    dep.ecosystem,
                    dep.name.as_str(),
                    dep.version.as_str(),
                    dep.source.as_deref(),
                )
            }),
        );
    }
    report.outcome = outcome(&report, policy.is_some());
    report.summary = report.summary_text();
    Ok(report)
}

/// How to get packages that aren't in the cache. The user runs the command,
/// so licheck itself stays offline.
fn download_hint(ecosystem: Ecosystem) -> &'static str {
    match ecosystem {
        Ecosystem::Cargo => {
            "Some crates aren't downloaded, often because they are only for other \
             platforms. Run `cargo fetch --locked` in the project to download them, \
             then check again."
        }
        Ecosystem::NuGet => {
            "Some packages aren't in the NuGet packages folder. Run `dotnet restore` \
             (for packages.config projects, `nuget restore` or \
             `msbuild -t:restore -p:RestorePackagesConfig=true`), then check again."
        }
        Ecosystem::Npm => {
            "Some packages aren't installed in node_modules. Run `npm ci` in the \
             project (for pnpm, `pnpm install --frozen-lockfile`; for Yarn, \
             `yarn install --immutable`, or `yarn install --frozen-lockfile` with \
             Yarn 1), then check again."
        }
    }
}

/// What to do about npm packages for other platforms. With `[npm]
/// platforms` in the policy, the ones left are for a listed platform.
fn other_platform_hint(has_platforms: bool) -> String {
    if has_platforms {
        format!(
            "Some packages are for a platform listed in {POLICY_FILE}, but npm, pnpm and \
             Yarn install only this platform's builds. Run the check on that platform, e.g. in CI, to \
             read their licenses."
        )
    } else {
        format!(
            "Some optional packages are builds for other platforms, which npm, pnpm \
             and Yarn never install here, so their licenses can't be read. If the project runs only on \
             some platforms, list them in {POLICY_FILE}, e.g. [npm] platforms = \
             [\"linux-x64\", \"darwin-arm64\"]; packages only for other platforms then \
             don't block a pass."
        )
    }
}

/// The top line. Pass only when nothing failed, nothing was denied and
/// nothing needs review. An incomplete check outranks "needs review",
/// because the part not checked could hold anything.
fn outcome(report: &Report, has_policy: bool) -> Outcome {
    if !report.denied.is_empty() {
        Outcome::Denied
    } else if !report.errors.is_empty() {
        Outcome::Incomplete
    } else if !has_policy {
        Outcome::NoPolicy
    } else if !report.needs_decision.is_empty()
        || !report.could_not_check.is_empty()
        || !report.not_installed_here.is_empty()
    {
        Outcome::NeedsReview
    } else {
        Outcome::Pass
    }
}

fn package_result(
    dep: &RawDependency,
    status: &LicenseStatus,
    reason: Option<String>,
) -> PackageResult {
    let (license, notes) = describe(status);
    PackageResult {
        ecosystem: dep.ecosystem,
        name: dep.name.clone(),
        version: dep.version.clone(),
        source: dep.source.clone(),
        license,
        notes,
        reason,
    }
}

/// A short license description and the notes, in words.
fn describe(status: &LicenseStatus) -> (String, Vec<String>) {
    match status {
        LicenseStatus::Spdx { expression, notes } => {
            (expression.clone(), notes.iter().map(note_text).collect())
        }
        LicenseStatus::NotSpdx { raw, .. } => (raw.clone(), vec![]),
        LicenseStatus::FileOnly(_) => ("license file only".to_string(), vec![]),
        LicenseStatus::UrlOnly(_) => ("license URL only".to_string(), vec![]),
        LicenseStatus::Missing => ("none declared".to_string(), vec![]),
        LicenseStatus::NotInCache => ("unknown".to_string(), vec![]),
        LicenseStatus::OtherPlatform { .. } => ("unknown".to_string(), vec![]),
        LicenseStatus::LocalPath => ("unknown".to_string(), vec![]),
        LicenseStatus::Unreadable(_) => ("unknown".to_string(), vec![]),
    }
}

fn note_text(note: &Note) -> String {
    match note {
        Note::SlashSyntax => "`/` read as OR".to_string(),
        Note::CaseCorrected => "id letter case corrected".to_string(),
        Note::Deprecated(id) => format!("deprecated SPDX id {id}"),
        Note::FromLicenseUrl => "read from the NuGet license URL".to_string(),
    }
}

/// Counts per license, sorted by most packages first, then by license.
/// Spellings that differ only in the order of OR alternatives are added
/// together under the spelling with the most packages (on a tie, the first
/// alphabetically).
fn counts(map: BTreeMap<String, usize>) -> Vec<LicenseCount> {
    // Grouping key -> (total, spelling shown, packages with that spelling).
    let mut groups: BTreeMap<String, (usize, String, usize)> = BTreeMap::new();
    for (license, packages) in map {
        let group = groups
            .entry(or_order_key(&license))
            .or_insert_with(|| (0, license.clone(), 0));
        group.0 += packages;
        if packages > group.2 {
            group.1 = license;
            group.2 = packages;
        }
    }
    let mut list: Vec<LicenseCount> = groups
        .into_values()
        .map(|(packages, license, _)| LicenseCount { license, packages })
        .collect();
    list.sort_by(|a, b| {
        b.packages
            .cmp(&a.packages)
            .then_with(|| a.license.cmp(&b.license))
    });
    list
}

/// The same key for expressions that differ only in the order of their OR
/// alternatives. Anything with AND or parentheses is kept as written:
/// reordering there is easy to get wrong, and a separate line is harmless.
fn or_order_key(expression: &str) -> String {
    if expression.contains(['(', ')']) || expression.contains(" AND ") {
        return expression.to_string();
    }
    let mut alternatives: Vec<&str> = expression.split(" OR ").map(str::trim).collect();
    alternatives.sort_unstable();
    alternatives.join(" OR ")
}

impl Report {
    /// Two lines: the outcome with package counts, then what it means.
    fn summary_text(&self) -> String {
        let total: usize = self.ecosystems.iter().map(|e| e.packages).sum();
        let per_ecosystem: Vec<String> = self
            .ecosystems
            .iter()
            .map(|e| format!("{} {}", ecosystem_name(e.ecosystem), e.packages))
            .collect();
        let headline = format!(
            "licheck: {} ({total} {}: {})",
            outcome_text(self.outcome),
            plural(total, "package", "packages"),
            per_ecosystem.join(", ")
        );
        let meaning = match self.outcome {
            Outcome::Pass => format!("Every package was checked and passes {POLICY_FILE}."),
            Outcome::Denied => format!(
                "{} {} a license on the deny list.",
                self.denied.len(),
                plural(self.denied.len(), "package has", "packages have")
            ),
            Outcome::Incomplete => "Part of the project couldn't be read (see errors), \
                                    so this is not a pass."
                .to_string(),
            Outcome::NeedsReview => format!(
                "{} {} a decision and {} could not be checked; nothing passes without \
                 an explicit allow.",
                self.needs_decision.len(),
                plural(self.needs_decision.len(), "package needs", "packages need"),
                self.could_not_check.len() + self.not_installed_here.len()
            ),
            Outcome::NoPolicy => format!(
                "No {POLICY_FILE} found, so there are no verdicts. These are the \
                 licenses your dependencies declare."
            ),
        };
        format!("{headline}\n{meaning}")
    }

    /// The report as short, readable text. Empty sections are left out.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}", self.summary);
        if let Some(path) = &self.policy_file {
            let _ = writeln!(out, "Policy: {}", path.display());
        }

        if !self.errors.is_empty() {
            let _ = writeln!(out, "\nNot checked ({}):", self.errors.len());
            for failure in &self.errors {
                let _ = writeln!(
                    out,
                    "  {}: {}",
                    ecosystem_name(failure.ecosystem),
                    failure.message
                );
            }
        }
        section(&mut out, "Denied", &self.denied);
        section(&mut out, "Needs a decision", &self.needs_decision);
        section(&mut out, "Could not check", &self.could_not_check);
        section(
            &mut out,
            "Not installed on this platform",
            &self.not_installed_here,
        );
        for hint in &self.hints {
            let _ = writeln!(
                out,
                "  Hint ({}): {}",
                ecosystem_name(hint.ecosystem),
                hint.message
            );
        }

        if self.policy_file.is_some() && self.passed.count > 0 {
            let _ = writeln!(out, "\nPassed ({}):", self.passed.count);
            for count in &self.passed.by_license {
                let _ = writeln!(out, "  {} x{}", count.license, count.packages);
            }
            for package in &self.passed.by_exception {
                let _ = writeln!(
                    out,
                    "  {} by exception: {}",
                    package_label(package),
                    package.reason.as_deref().unwrap_or("")
                );
            }
            if let Some(packages) = &self.passed.packages {
                for package in packages {
                    let _ = writeln!(out, "  {}  {}", package_label(package), package.license);
                }
            }
        }
        section(
            &mut out,
            "Not used on your platforms",
            &self.not_on_your_platforms,
        );
        if !self.licenses_found.is_empty() {
            let _ = writeln!(out, "\nLicenses found:");
            for count in &self.licenses_found {
                let _ = writeln!(out, "  {} x{}", count.license, count.packages);
            }
        }
        if !self.unused_exceptions.is_empty() {
            let _ = writeln!(
                out,
                "\nUnused exceptions in {POLICY_FILE} ({}), matching no package:",
                self.unused_exceptions.len()
            );
            for exception in &self.unused_exceptions {
                let _ = write!(
                    out,
                    "  {} {} {}",
                    ecosystem_name(exception.ecosystem),
                    exception.name,
                    exception.version
                );
                if let Some(source) = &exception.source {
                    let _ = write!(out, " (from {source})");
                }
                out.push('\n');
            }
        }
        if !self.notes.is_empty() {
            let _ = writeln!(out, "\nNotes:");
            for note in &self.notes {
                let _ = writeln!(
                    out,
                    "  {}: {}",
                    ecosystem_name(note.ecosystem),
                    note.message
                );
            }
        }
        let _ = writeln!(out, "\n{DISCLAIMER}");
        out
    }
}

fn section(out: &mut String, title: &str, packages: &[PackageResult]) {
    if packages.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{title} ({}):", packages.len());
    for package in packages {
        let _ = write!(out, "  {}  {}", package_label(package), package.license);
        if let Some(reason) = &package.reason {
            let _ = write!(out, ": {reason}");
        }
        if !package.notes.is_empty() {
            let _ = write!(out, " [{}]", package.notes.join("; "));
        }
        out.push('\n');
    }
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

/// "cargo name version", plus "(from <source>)" when the source isn't the
/// ecosystem's public registry.
fn package_label(package: &PackageResult) -> String {
    let mut label = format!(
        "{} {} {}",
        ecosystem_name(package.ecosystem),
        package.name,
        package.version
    );
    if let Some(source) = &package.source
        && !is_public_source(package.ecosystem, source)
    {
        label.push_str(&format!(" (from {source})"));
    }
    label
}

fn ecosystem_name(ecosystem: Ecosystem) -> &'static str {
    match ecosystem {
        Ecosystem::Cargo => "cargo",
        Ecosystem::NuGet => "nuget",
        Ecosystem::Npm => "npm",
    }
}

fn outcome_text(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Pass => "PASS",
        Outcome::Denied => "DENIED",
        Outcome::Incomplete => "INCOMPLETE",
        Outcome::NeedsReview => "NEEDS REVIEW",
        Outcome::NoPolicy => "NO POLICY",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_list(entries: &[(&str, usize)]) -> Vec<(String, usize)> {
        let map = entries
            .iter()
            .map(|(license, packages)| (license.to_string(), *packages))
            .collect();
        counts(map)
            .into_iter()
            .map(|count| (count.license, count.packages))
            .collect()
    }

    #[test]
    fn or_alternatives_in_another_order_count_together() {
        assert_eq!(
            count_list(&[
                ("MIT OR Apache-2.0", 60),
                ("Apache-2.0 OR MIT", 8),
                ("MIT", 17)
            ]),
            [
                ("MIT OR Apache-2.0".to_string(), 68),
                ("MIT".to_string(), 17)
            ]
        );
        // WITH stays part of its alternative.
        assert_eq!(
            count_list(&[
                ("Apache-2.0 WITH LLVM-exception OR MIT", 1),
                ("MIT OR Apache-2.0 WITH LLVM-exception", 2),
            ]),
            [("MIT OR Apache-2.0 WITH LLVM-exception".to_string(), 3)]
        );
    }

    #[test]
    fn and_and_parentheses_are_never_regrouped() {
        assert_eq!(
            count_list(&[
                ("(MIT OR Apache-2.0) AND Unicode-3.0", 2),
                ("Unicode-3.0 AND (Apache-2.0 OR MIT)", 1),
                ("MIT AND Zlib", 1),
                ("Zlib AND MIT", 1),
            ]),
            [
                ("(MIT OR Apache-2.0) AND Unicode-3.0".to_string(), 2),
                ("MIT AND Zlib".to_string(), 1),
                ("Unicode-3.0 AND (Apache-2.0 OR MIT)".to_string(), 1),
                ("Zlib AND MIT".to_string(), 1),
            ]
        );
    }

    #[test]
    fn on_a_tie_the_first_spelling_alphabetically_is_shown() {
        assert_eq!(
            count_list(&[("MIT OR Apache-2.0", 3), ("Apache-2.0 OR MIT", 3)]),
            [("Apache-2.0 OR MIT".to_string(), 6)]
        );
    }
}
