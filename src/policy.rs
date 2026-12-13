//! Decides, per dependency, whether its license passes the project's policy.
//!
//! The policy is the team's, read from `licheck.toml` in the project. licheck
//! has no built-in list of acceptable licenses: deciding that would be legal
//! advice. Without a policy file there are no verdicts at all.
//!
//! Nothing passes without an explicit allow or a package exception. Every
//! status that isn't a valid SPDX expression goes to review.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use spdx::expression::{ExprNode, Expression, Operator};

use crate::license::{LicenseStatus, PARSE_MODE, find_id};
use crate::model::Ecosystem;
use crate::platform::{Platform, PlatformRequirement};

/// The policy file's name, looked for in the project folder.
pub const POLICY_FILE: &str = "licheck.toml";

/// The outcome for one dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Allowed. `exception` holds the reason when a package exception, not
    /// the allow list, let it pass.
    Pass { exception: Option<String> },
    /// The license you would end up with is on the deny list.
    Denied { reason: String },
    /// Not provably allowed: a human has to look.
    Review { reason: String },
    /// An npm package only for platforms the policy doesn't list, so not
    /// used where the project runs. Not a pass: its license is unknown, and
    /// the report says so.
    NotUsed { reason: String },
}

/// Why a policy file could not be used.
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("could not read {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not parse {}: {message}", .path.display())]
    Parse { path: PathBuf, message: String },
    #[error("invalid policy in {}: {message}", .path.display())]
    Invalid { path: PathBuf, message: String },
}

/// A project's license policy.
#[derive(Debug, Clone)]
pub struct Policy {
    allow: Vec<String>,
    deny: Vec<String>,
    exceptions: Vec<PackageException>,
    /// The platforms the project's npm packages run on, if the policy lists
    /// them.
    npm_platforms: Option<Vec<Platform>>,
}

/// One package a human has reviewed and accepted, pinned to its version.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageException {
    ecosystem: EcosystemName,
    name: String,
    version: String,
    /// If given, the exception applies only to the package from this source,
    /// as the report shows it. Pin private packages, so a same-named package
    /// from a public registry doesn't pass on their exception.
    #[serde(default)]
    source: Option<String>,
    reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum EcosystemName {
    Cargo,
    Nuget,
    Npm,
}

/// `licheck.toml` as written. Unknown keys are errors, so a typo such as
/// `alow` can't quietly leave the allow list empty.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    #[serde(default)]
    licenses: LicenseLists,
    #[serde(default, rename = "exception")]
    exceptions: Vec<PackageException>,
    #[serde(default)]
    npm: NpmSettings,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct NpmSettings {
    /// Where the project runs, in Node's names, e.g. "linux-x64". npm
    /// packages built only for other platforms are then reported as not
    /// used instead of blocking a pass.
    platforms: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LicenseLists {
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

impl Policy {
    /// Reads `licheck.toml` from `project`. `Ok(None)` if there is no such
    /// file: then there is no policy, and no verdicts.
    pub fn load(project: &Path) -> Result<Option<Policy>, PolicyError> {
        let path = project.join(POLICY_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(PolicyError::Io { path, source }),
        };
        Policy::parse(&text).map(Some).map_err(|error| match error {
            ParseFailure::Toml(message) => PolicyError::Parse { path, message },
            ParseFailure::Invalid(message) => PolicyError::Invalid { path, message },
        })
    }

    /// Parses and checks the contents of a policy file.
    fn parse(text: &str) -> Result<Policy, ParseFailure> {
        let file: PolicyFile =
            toml::from_str(text).map_err(|error| ParseFailure::Toml(error.to_string()))?;
        for (list, entries) in [
            ("allow", &file.licenses.allow),
            ("deny", &file.licenses.deny),
        ] {
            for entry in entries {
                check_license_entry(list, entry).map_err(ParseFailure::Invalid)?;
            }
        }
        if let Some(both) = file
            .licenses
            .allow
            .iter()
            .find(|entry| file.licenses.deny.contains(entry))
        {
            return Err(ParseFailure::Invalid(format!(
                "{both} is in both allow and deny"
            )));
        }
        for exception in &file.exceptions {
            if exception.reason.trim().is_empty() {
                return Err(ParseFailure::Invalid(format!(
                    "the exception for {} {} has an empty reason",
                    exception.name, exception.version
                )));
            }
            if exception
                .source
                .as_deref()
                .is_some_and(|source| source.trim().is_empty())
            {
                return Err(ParseFailure::Invalid(format!(
                    "the exception for {} {} has an empty source; leave it out to match any source",
                    exception.name, exception.version
                )));
            }
        }
        let npm_platforms = match file.npm.platforms {
            None => None,
            // An empty list would mark every platform package as not used.
            Some(list) if list.is_empty() => {
                return Err(ParseFailure::Invalid(
                    "[npm] platforms is empty; list at least one platform, or leave it out"
                        .to_string(),
                ));
            }
            Some(list) => Some(
                list.iter()
                    .map(|text| {
                        Platform::parse(text).map_err(|message| {
                            ParseFailure::Invalid(format!("[npm] platforms: {message}"))
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        };
        Ok(Policy {
            allow: file.licenses.allow,
            deny: file.licenses.deny,
            exceptions: file.exceptions,
            npm_platforms,
        })
    }

    /// The verdict for one dependency with the given normalized license.
    pub fn judge(
        &self,
        ecosystem: Ecosystem,
        name: &str,
        version: &str,
        source: Option<&str>,
        status: &LicenseStatus,
    ) -> Verdict {
        // A package exception is a human decision about this exact version,
        // so it wins over everything else, the deny list included.
        if let Some(exception) = self
            .exceptions
            .iter()
            .find(|exception| exception.matches(ecosystem, name, version, source))
        {
            return Verdict::Pass {
                exception: Some(exception.reason.clone()),
            };
        }
        match status {
            LicenseStatus::Spdx { expression, .. } => self.judge_expression(expression),
            LicenseStatus::OtherPlatform {
                requirement,
                needed_by,
                ..
            } => {
                let reason = non_spdx_reason(status).unwrap_or_default();
                let Some(platforms) = &self.npm_platforms else {
                    return review(reason);
                };
                let used_on: Vec<String> = platforms
                    .iter()
                    .filter(|platform| requirement.allows(platform))
                    .map(Platform::to_string)
                    .collect();
                if used_on.is_empty() {
                    Verdict::NotUsed {
                        reason: format!(
                            "{}, which isn't one of the platforms in {POLICY_FILE}",
                            platform_text(requirement, needed_by.as_deref())
                        ),
                    }
                } else {
                    review(format!(
                        "{reason}; {POLICY_FILE} lists {}, so check on that platform",
                        used_on.join(", ")
                    ))
                }
            }
            other => review(non_spdx_reason(other).unwrap_or_default()),
        }
    }

    /// The platforms in `[npm] platforms`, if the policy lists them.
    pub fn npm_platforms(&self) -> Option<&[Platform]> {
        self.npm_platforms.as_deref()
    }

    /// The package exceptions that match none of `packages`, e.g. because
    /// the package was upgraded. Only exceptions for the given ecosystems are
    /// considered, so an ecosystem that wasn't read doesn't make its
    /// exceptions look unused.
    pub fn unused_exceptions<'a>(
        &self,
        ecosystems: &[Ecosystem],
        packages: impl IntoIterator<Item = (Ecosystem, &'a str, &'a str, Option<&'a str>)> + Clone,
    ) -> Vec<UnusedException> {
        self.exceptions
            .iter()
            .filter(|exception| ecosystems.contains(&exception.ecosystem.into()))
            .filter(|exception| {
                !packages
                    .clone()
                    .into_iter()
                    .any(|(ecosystem, name, version, source)| {
                        exception.matches(ecosystem, name, version, source)
                    })
            })
            .map(|exception| UnusedException {
                ecosystem: exception.ecosystem.into(),
                name: exception.name.clone(),
                version: exception.version.clone(),
                source: exception.source.clone(),
                reason: exception.reason.clone(),
            })
            .collect()
    }

    /// Evaluates an SPDX expression term by term. The expression comes from
    /// `license::normalize`, so it parses with the same mode.
    fn judge_expression(&self, expression: &str) -> Verdict {
        let parsed = match Expression::parse_mode(expression, PARSE_MODE) {
            Ok(parsed) => parsed,
            Err(error) => {
                return review(format!(
                    "could not evaluate {expression:?}: {}",
                    error.reason
                ));
            }
        };
        // The expression is stored in postfix order: terms, then the
        // operator that joins the last two results.
        let mut stack: Vec<Verdict> = Vec::new();
        for node in parsed.iter() {
            match node {
                ExprNode::Req(requirement) => {
                    let term = written_term(expression, &requirement.span);
                    stack.push(self.judge_term(&term));
                }
                ExprNode::Op(operator) => {
                    let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                        return review(format!("could not evaluate {expression:?}"));
                    };
                    stack.push(combine(*operator, left, right));
                }
            }
        }
        match (stack.pop(), stack.is_empty()) {
            (Some(verdict), true) => verdict,
            _ => review(format!("could not evaluate {expression:?}")),
        }
    }

    /// The verdict for one license term as written, e.g. "MIT", "Apache-1.1+"
    /// or "GPL-2.0+". Exact matches only, so a deprecated id matches only
    /// itself. A trailing `+` ("this version or later") also passes if the
    /// base version is allowed, but is not denied by a denied base, since a
    /// later version could be chosen.
    fn judge_term(&self, term: &str) -> Verdict {
        if self.deny.iter().any(|entry| entry == term) {
            return Verdict::Denied {
                reason: format!("{term} is on the deny list"),
            };
        }
        if self.allow.iter().any(|entry| entry == term) {
            return Verdict::Pass { exception: None };
        }
        if let Some(base) = term.strip_suffix('+')
            && self.allow.iter().any(|entry| entry == base)
        {
            return Verdict::Pass { exception: None };
        }
        review(format!("{term} is not on the allow list"))
    }
}

/// A package exception in the policy file that matched no package.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct UnusedException {
    pub ecosystem: Ecosystem,
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    pub reason: String,
}

impl From<EcosystemName> for Ecosystem {
    fn from(name: EcosystemName) -> Self {
        match name {
            EcosystemName::Cargo => Ecosystem::Cargo,
            EcosystemName::Nuget => Ecosystem::NuGet,
            EcosystemName::Npm => Ecosystem::Npm,
        }
    }
}

/// Why a status that isn't a valid SPDX expression can't pass, in words.
/// `None` for an SPDX expression.
pub(crate) fn non_spdx_reason(status: &LicenseStatus) -> Option<String> {
    Some(match status {
        LicenseStatus::Spdx { .. } => return None,
        LicenseStatus::NotSpdx { raw, reason } => {
            format!("not an SPDX expression: {raw:?} ({reason})")
        }
        LicenseStatus::FileOnly(path) => format!("see {}", path.display()),
        LicenseStatus::UrlOnly(url) => format!("see {url}"),
        LicenseStatus::Missing => "no license information".to_string(),
        LicenseStatus::NotInCache => "not in the local cache".to_string(),
        LicenseStatus::OtherPlatform {
            requirement,
            lockfile_license,
            needed_by,
        } => {
            let clue = match lockfile_license {
                Some(license) => format!(" (the lockfile says {license}, not verified)"),
                None => String::new(),
            };
            format!(
                "{}; npm, pnpm and Yarn don't install it on this platform{clue}",
                platform_text(requirement, needed_by.as_deref())
            )
        }
        LicenseStatus::LocalPath => "local path dependency, not checked".to_string(),
        LicenseStatus::Unreadable(reason) => format!("license metadata unreadable: {reason}"),
    })
}

/// "for linux-x64", or "for wasm32, needed only by x" when the package has
/// no platform of its own.
fn platform_text(requirement: &PlatformRequirement, needed_by: Option<&str>) -> String {
    match needed_by {
        Some(package) => format!("for {requirement}, needed only by {package}"),
        None => format!("for {requirement}"),
    }
}

/// Internal split between TOML errors and checks that failed.
enum ParseFailure {
    Toml(String),
    Invalid(String),
}

impl PackageException {
    /// NuGet ids and versions are case-insensitive; Cargo's and npm's are not.
    /// Without a `source` in the exception, any source matches.
    fn matches(
        &self,
        ecosystem: Ecosystem,
        name: &str,
        version: &str,
        source: Option<&str>,
    ) -> bool {
        match (self.ecosystem, ecosystem) {
            // Cargo and npm names are case-sensitive.
            (EcosystemName::Cargo, Ecosystem::Cargo) | (EcosystemName::Npm, Ecosystem::Npm) => {
                self.name == name
                    && self.version == version
                    && self.source.as_deref().is_none_or(|pin| Some(pin) == source)
            }
            (EcosystemName::Nuget, Ecosystem::NuGet) => {
                self.name.eq_ignore_ascii_case(name)
                    && self.version.eq_ignore_ascii_case(version)
                    && self.source.as_deref().is_none_or(|pin| {
                        source.is_some_and(|source| pin.eq_ignore_ascii_case(source))
                    })
            }
            _ => false,
        }
    }
}

/// An allow or deny entry must be an SPDX license id in its official
/// spelling, or a `LicenseRef-` id. A wrong spelling is an error rather than
/// a silent non-match.
fn check_license_entry(list: &str, entry: &str) -> Result<(), String> {
    if entry.starts_with("LicenseRef-") && entry.len() > "LicenseRef-".len() {
        return Ok(());
    }
    match find_id(entry) {
        Some(official) if official == entry && spdx::license_id(entry).is_some() => Ok(()),
        Some(official) if spdx::license_id(official).is_some() => Err(format!(
            "{list} entry {entry:?} is spelled {official:?} in SPDX"
        )),
        _ => Err(format!("{list} entry {entry:?} is not an SPDX license id")),
    }
}

/// The license term as written in `expression`: the text at the term's span,
/// plus a `+` right after it. The `spdx` crate rewrites some terms (e.g.
/// "GPL-2.0+" becomes GPL-2.0-or-later), so the written form is what is
/// matched against the lists.
fn written_term(expression: &str, span: &std::ops::Range<u32>) -> String {
    let (start, end) = (span.start as usize, span.end as usize);
    let mut term = expression.get(start..end).unwrap_or("").to_string();
    if expression.get(end..end + 1) == Some("+") {
        term.push('+');
    }
    term
}

/// Combines two verdicts. `OR`: the best one wins, because either license
/// may be chosen. `AND`: the worst one wins, because both apply.
fn combine(operator: Operator, left: Verdict, right: Verdict) -> Verdict {
    let rank = |verdict: &Verdict| match verdict {
        Verdict::Pass { .. } => 0,
        // Never the verdict for a license term; ranked as safely as review.
        Verdict::Review { .. } | Verdict::NotUsed { .. } => 1,
        Verdict::Denied { .. } => 2,
    };
    let (best, worst) = if rank(&left) <= rank(&right) {
        (left, right)
    } else {
        (right, left)
    };
    match operator {
        Operator::Or => match (best, worst) {
            (pass @ Verdict::Pass { .. }, _) => pass,
            (Verdict::Review { reason: a }, Verdict::Review { reason: b }) => review(join(&a, &b)),
            (Verdict::Denied { reason: a }, Verdict::Denied { reason: b }) => Verdict::Denied {
                reason: join(&a, &b),
            },
            (best, _) => best,
        },
        Operator::And => match (worst, best) {
            (Verdict::Denied { reason: a }, Verdict::Denied { reason: b }) => Verdict::Denied {
                reason: join(&a, &b),
            },
            (Verdict::Review { reason: a }, Verdict::Review { reason: b }) => review(join(&a, &b)),
            (worst, _) => worst,
        },
    }
}

fn join(a: &str, b: &str) -> String {
    format!("{a}; {b}")
}

fn review(reason: String) -> Verdict {
    Verdict::Review { reason }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::normalize;
    use crate::model::DeclaredLicense;

    const POLICY: &str = r#"
[licenses]
allow = ["MIT", "Apache-2.0", "Apache-1.1", "Unicode-3.0", "GPL-2.0", "LicenseRef-Acme"]
deny = ["AGPL-3.0-only", "MPL-1.1"]

[[exception]]
ecosystem = "cargo"
name = "ring"
version = "0.17.8"
reason = "Custom ISC-style license, reviewed 2026-12-01"

[[exception]]
ecosystem = "nuget"
name = "Acme.Widgets"
version = "2.0.0"
reason = "Commercial license, contract 42"
"#;

    fn policy() -> Policy {
        Policy::parse(POLICY).unwrap_or_else(|_| panic!("test policy should parse"))
    }

    /// The verdict for a Cargo package named "pkg" declaring `raw`.
    fn verdict(raw: &str) -> Verdict {
        let status = normalize(&DeclaredLicense::Expression(raw.to_string()));
        policy().judge(Ecosystem::Cargo, "pkg", "1.0.0", None, &status)
    }

    fn is_pass(verdict: &Verdict) -> bool {
        matches!(verdict, Verdict::Pass { exception: None })
    }

    fn review_reason(verdict: Verdict) -> String {
        match verdict {
            Verdict::Review { reason } => reason,
            other => panic!("expected Review, got {other:?}"),
        }
    }

    fn denied_reason(verdict: Verdict) -> String {
        match verdict {
            Verdict::Denied { reason } => reason,
            other => panic!("expected Denied, got {other:?}"),
        }
    }

    #[test]
    fn allowed_licenses_pass() {
        assert!(is_pass(&verdict("MIT")));
        assert!(is_pass(&verdict("MIT OR Apache-2.0")));
        assert!(is_pass(&verdict("(MIT OR Apache-2.0) AND Unicode-3.0")));
        assert!(is_pass(&verdict("LicenseRef-Acme")));
        // Normalized first: slash and case are corrected before judging.
        assert!(is_pass(&verdict("mit/apache-2.0")));
    }

    #[test]
    fn license_not_on_allow_list_goes_to_review() {
        assert!(
            review_reason(verdict("BSD-3-Clause"))
                .contains("BSD-3-Clause is not on the allow list")
        );
    }

    #[test]
    fn or_passes_when_any_branch_is_allowed() {
        assert!(is_pass(&verdict("BSD-3-Clause OR MIT")));
        assert!(is_pass(&verdict("AGPL-3.0-only OR MIT")));
    }

    #[test]
    fn and_needs_every_part() {
        assert!(review_reason(verdict("MIT AND BSD-3-Clause")).contains("BSD-3-Clause"));
        assert!(denied_reason(verdict("MIT AND AGPL-3.0-only")).contains("AGPL-3.0-only"));
    }

    #[test]
    fn denied_only_when_no_better_choice() {
        assert!(denied_reason(verdict("AGPL-3.0-only")).contains("deny list"));
        // Review beats Denied in an OR: the reviewed branch might be fine.
        let reason = review_reason(verdict("AGPL-3.0-only OR BSD-3-Clause"));
        assert!(reason.contains("BSD-3-Clause"), "reason: {reason}");
        // Denied beats Review in an AND: the denied part applies regardless.
        assert!(denied_reason(verdict("AGPL-3.0-only AND BSD-3-Clause")).contains("AGPL"));
    }

    #[test]
    fn exception_passes_on_its_base_license() {
        assert!(is_pass(&verdict("Apache-2.0 WITH LLVM-exception")));
    }

    #[test]
    fn plus_passes_on_its_base_version() {
        assert!(is_pass(&verdict("Apache-1.1+")));
        // A denied base doesn't deny "or later": a later version may be chosen.
        assert!(review_reason(verdict("MPL-1.1+")).contains("MPL-1.1+"));
    }

    #[test]
    fn deprecated_ids_match_exactly() {
        // GPL-2.0 is allowed as written, and GPL-2.0+ passes on that base.
        assert!(is_pass(&verdict("GPL-2.0")));
        assert!(is_pass(&verdict("GPL-2.0+")));
        // GPL-2.0-only means the same in SPDX, but is not what was allowed.
        assert!(review_reason(verdict("GPL-2.0-only")).contains("GPL-2.0-only"));
    }

    #[test]
    fn every_non_spdx_status_goes_to_review() {
        let policy = policy();
        for declared in [
            DeclaredLicense::Expression("Apache 2.0".to_string()),
            DeclaredLicense::File(PathBuf::from("LICENSE")),
            DeclaredLicense::Url("https://example.com/LICENSE".to_string()),
            DeclaredLicense::Missing,
            DeclaredLicense::NotInCache,
            DeclaredLicense::LocalPath,
            DeclaredLicense::Unreadable("broken".to_string()),
            linux_x64_package(),
        ] {
            let verdict = policy.judge(
                Ecosystem::Cargo,
                "pkg",
                "1.0.0",
                None,
                &normalize(&declared),
            );
            assert!(
                matches!(verdict, Verdict::Review { .. }),
                "{declared:?}: {verdict:?}"
            );
        }
    }

    #[test]
    fn package_exception_wins_for_its_exact_version_only() {
        let policy = policy();
        let missing = LicenseStatus::Missing;
        assert_eq!(
            policy.judge(Ecosystem::Cargo, "ring", "0.17.8", None, &missing),
            Verdict::Pass {
                exception: Some("Custom ISC-style license, reviewed 2026-12-01".to_string())
            }
        );
        assert!(matches!(
            policy.judge(Ecosystem::Cargo, "ring", "0.17.9", None, &missing),
            Verdict::Review { .. }
        ));
        // Same name, other ecosystem: no match.
        assert!(matches!(
            policy.judge(Ecosystem::NuGet, "ring", "0.17.8", None, &missing),
            Verdict::Review { .. }
        ));
        // NuGet names and versions match case-insensitively.
        assert!(matches!(
            policy.judge(Ecosystem::NuGet, "acme.widgets", "2.0.0", None, &missing),
            Verdict::Pass { exception: Some(_) }
        ));
        // Cargo names do not.
        assert!(matches!(
            policy.judge(Ecosystem::Cargo, "Ring", "0.17.8", None, &missing),
            Verdict::Review { .. }
        ));
    }

    #[test]
    fn unused_exceptions_are_listed_for_read_ecosystems_only() {
        let policy = policy();
        // ring 0.17.9 was read, so the 0.17.8 exception is unused. NuGet
        // wasn't read, so its exception is not reported.
        let unused = policy.unused_exceptions(
            &[Ecosystem::Cargo],
            [(Ecosystem::Cargo, "ring", "0.17.9", None)],
        );
        assert_eq!(unused.len(), 1);
        assert_eq!(
            (unused[0].name.as_str(), unused[0].version.as_str()),
            ("ring", "0.17.8")
        );
        let unused = policy.unused_exceptions(
            &[Ecosystem::Cargo, Ecosystem::NuGet],
            [
                (Ecosystem::Cargo, "ring", "0.17.8", None),
                (Ecosystem::NuGet, "ACME.WIDGETS", "2.0.0", None),
            ],
        );
        assert!(unused.is_empty(), "{unused:?}");
    }

    #[test]
    fn exception_with_a_source_matches_only_that_source() {
        let policy = Policy::parse(
            "[[exception]]\necosystem = \"cargo\"\nname = \"acme-auth\"\nversion = \"1.0.0\"\n\
             source = \"sparse+https://crates.acme.example/index/\"\nreason = \"internal\"\n\n\
             [[exception]]\necosystem = \"nuget\"\nname = \"Acme.Auth\"\nversion = \"1.0.0\"\n\
             source = \"https://pkgs.acme.example/nuget/v3/index.json\"\nreason = \"internal\"",
        )
        .unwrap_or_else(|_| panic!("policy should parse"));
        let missing = LicenseStatus::Missing;
        let passes = |ecosystem, name, source| {
            matches!(
                policy.judge(ecosystem, name, "1.0.0", source, &missing),
                Verdict::Pass { .. }
            )
        };
        assert!(passes(
            Ecosystem::Cargo,
            "acme-auth",
            Some("sparse+https://crates.acme.example/index/")
        ));
        // The same name from crates.io, or with no source, doesn't pass.
        assert!(!passes(
            Ecosystem::Cargo,
            "acme-auth",
            Some("registry+https://github.com/rust-lang/crates.io-index")
        ));
        assert!(!passes(Ecosystem::Cargo, "acme-auth", None));
        // NuGet compares the feed case-insensitively, like ids.
        assert!(passes(
            Ecosystem::NuGet,
            "acme.auth",
            Some("https://PKGS.acme.example/nuget/v3/index.json")
        ));
        assert!(!passes(
            Ecosystem::NuGet,
            "Acme.Auth",
            Some("https://api.nuget.org/v3/index.json")
        ));
    }

    #[test]
    fn exception_with_an_empty_source_is_rejected() {
        let text = "[[exception]]\necosystem = \"cargo\"\nname = \"x\"\nversion = \"1.0.0\"\nsource = \" \"\nreason = \"r\"";
        assert!(invalid(text).contains("empty source"));
    }

    fn invalid(text: &str) -> String {
        match Policy::parse(text) {
            Err(ParseFailure::Invalid(message)) => message,
            Err(ParseFailure::Toml(message)) => {
                panic!("expected Invalid, got TOML error: {message}")
            }
            Ok(_) => panic!("expected Invalid, got a policy"),
        }
    }

    fn toml_error(text: &str) -> String {
        match Policy::parse(text) {
            Err(ParseFailure::Toml(message)) => message,
            Err(ParseFailure::Invalid(message)) => {
                panic!("expected TOML error, got Invalid: {message}")
            }
            Ok(_) => panic!("expected a TOML error, got a policy"),
        }
    }

    #[test]
    fn misspelled_or_unknown_ids_are_rejected() {
        assert!(invalid("[licenses]\nallow = [\"mit\"]").contains("spelled \"MIT\""));
        assert!(invalid("[licenses]\nallow = [\"Apache 2.0\"]").contains("not an SPDX license id"));
        // An exception id is not a license.
        assert!(
            invalid("[licenses]\nallow = [\"LLVM-exception\"]").contains("not an SPDX license id")
        );
        assert!(invalid("[licenses]\ndeny = [\"LicenseRef-\"]").contains("not an SPDX license id"));
    }

    #[test]
    fn same_license_in_allow_and_deny_is_rejected() {
        assert!(invalid("[licenses]\nallow = [\"MIT\"]\ndeny = [\"MIT\"]").contains("both"));
    }

    #[test]
    fn exception_needs_a_reason() {
        let text = "[[exception]]\necosystem = \"cargo\"\nname = \"x\"\nversion = \"1.0.0\"\nreason = \" \"";
        assert!(invalid(text).contains("empty reason"));
        let text = "[[exception]]\necosystem = \"cargo\"\nname = \"x\"\nversion = \"1.0.0\"";
        assert!(toml_error(text).contains("reason"));
    }

    #[test]
    fn typos_in_keys_are_errors() {
        assert!(toml_error("[licenses]\nalow = [\"MIT\"]").contains("alow"));
        assert!(
            toml_error(
                "[[exception]]\necosystem = \"pip\"\nname = \"x\"\nversion = \"1\"\nreason = \"r\""
            )
            .contains("pip")
        );
    }

    #[test]
    fn empty_policy_sends_everything_to_review() {
        let policy = Policy::parse("").unwrap_or_else(|_| panic!("empty file should parse"));
        let status = normalize(&DeclaredLicense::Expression("MIT".to_string()));
        assert!(matches!(
            policy.judge(Ecosystem::Cargo, "pkg", "1.0.0", None, &status),
            Verdict::Review { .. }
        ));
    }

    /// An optional npm package for linux-x64 that isn't installed here.
    fn linux_x64_package() -> DeclaredLicense {
        DeclaredLicense::OtherPlatform {
            requirement: crate::platform::PlatformRequirement {
                os: vec!["linux".to_string()],
                cpu: vec!["x64".to_string()],
                libc: vec![],
            },
            lockfile_license: Some("MIT".to_string()),
            needed_by: None,
        }
    }

    #[test]
    fn a_package_needed_only_by_another_platform_build_says_so() {
        let package = DeclaredLicense::OtherPlatform {
            requirement: crate::platform::PlatformRequirement {
                os: vec![],
                cpu: vec!["wasm32".to_string()],
                libc: vec![],
            },
            lockfile_license: None,
            needed_by: Some("wasm-build 1.0.0".to_string()),
        };
        let reason = review_reason(judge_npm("", &package));
        assert!(
            reason.starts_with("for cpu wasm32, needed only by wasm-build 1.0.0;"),
            "{reason}"
        );
        match judge_npm("[npm]\nplatforms = [\"darwin-arm64\"]", &package) {
            Verdict::NotUsed { reason } => assert!(
                reason.starts_with("for cpu wasm32, needed only by wasm-build 1.0.0, which isn't"),
                "{reason}"
            ),
            other => panic!("expected NotUsed, got {other:?}"),
        }
    }

    fn judge_npm(policy_text: &str, declared: &DeclaredLicense) -> Verdict {
        let policy =
            Policy::parse(policy_text).unwrap_or_else(|_| panic!("test policy should parse"));
        policy.judge(Ecosystem::Npm, "fx", "1.0.0", None, &normalize(declared))
    }

    #[test]
    fn other_platform_packages_are_judged_by_the_listed_platforms() {
        let package = linux_x64_package();
        // Not listed: not used where the project runs.
        let verdict = judge_npm("[npm]\nplatforms = [\"darwin-arm64\"]", &package);
        match verdict {
            Verdict::NotUsed { reason } => {
                assert!(reason.contains("for linux-x64"), "{reason}");
            }
            other => panic!("expected NotUsed, got {other:?}"),
        }
        // Listed: it runs there, so a human has to look.
        let reason = review_reason(judge_npm(
            "[npm]\nplatforms = [\"darwin-arm64\", \"linux-x64-glibc\"]",
            &package,
        ));
        assert!(reason.contains("lists linux-x64-glibc"), "{reason}");
        assert!(
            reason.contains("the lockfile says MIT, not verified"),
            "{reason}"
        );
        // No setting: review, with the clue.
        let reason = review_reason(judge_npm("", &package));
        assert!(
            reason.contains("npm, pnpm and Yarn don't install it on this platform"),
            "{reason}"
        );
    }

    #[test]
    fn an_exception_still_wins_for_a_package_for_another_platform() {
        let text = "[npm]\nplatforms = [\"linux-x64\"]\n\n[[exception]]\necosystem = \"npm\"\nname = \"fx\"\nversion = \"1.0.0\"\nreason = \"Checked in CI\"";
        assert_eq!(
            judge_npm(text, &linux_x64_package()),
            Verdict::Pass {
                exception: Some("Checked in CI".to_string())
            }
        );
    }

    #[test]
    fn npm_platforms_must_be_node_names() {
        let error = invalid("[npm]\nplatforms = [\"macos-arm64\"]");
        assert!(error.contains("\"darwin\""), "{error}");
        assert!(invalid("[npm]\nplatforms = []").contains("empty"));
        assert!(invalid("[npm]\nplatforms = [\"linux\"]").contains("os-cpu"));
        assert!(toml_error("[npm]\nplatform = [\"linux-x64\"]").contains("platform"));
    }
}
