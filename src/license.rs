//! Turns what a package declares about its license into an SPDX expression
//! where that can be done exactly, and says plainly when it can't.
//!
//! Nothing here guesses. Text that only resembles a license ("Apache 2.0",
//! "BSD") is reported as not SPDX, never mapped to the license it probably
//! means.

use std::path::PathBuf;

use spdx::ParseMode;
use spdx::expression::Expression;
use spdx::identifiers::{EXCEPTIONS, LICENSES};

use crate::model::DeclaredLicense;
use crate::platform::PlatformRequirement;

/// A package's license after normalizing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseStatus {
    /// A valid SPDX expression. `notes` say what was changed or is worth
    /// knowing, e.g. a deprecated id.
    Spdx {
        expression: String,
        notes: Vec<Note>,
    },
    /// License text that is not a valid SPDX expression, as written.
    NotSpdx { raw: String, reason: String },
    /// Only a license file. Its text has not been checked.
    FileOnly(PathBuf),
    /// Only a license URL that licheck can't read back exactly.
    UrlOnly(String),
    /// No license information.
    Missing,
    /// The package is not in the local cache.
    NotInCache,
    /// An optional npm package for other platforms, never installed on this
    /// one. `lockfile_license` is an unverified clue, never a verdict;
    /// `needed_by` names the package that needs it, if it has no platform
    /// of its own.
    OtherPlatform {
        requirement: PlatformRequirement,
        lockfile_license: Option<String>,
        needed_by: Option<String>,
    },
    /// A local path dependency licheck does not read.
    LocalPath,
    /// The package's metadata could not be read. Holds the reason.
    Unreadable(String),
}

/// Something about an SPDX expression a reader of the report should know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// The package wrote `/` where SPDX uses `OR` (e.g. "MIT/Apache-2.0").
    SlashSyntax,
    /// An id was written in other letter case (e.g. "mit"). SPDX ids match
    /// case-insensitively, and no two ids differ only by case.
    CaseCorrected,
    /// The expression uses an id SPDX has deprecated, e.g. "GPL-2.0".
    /// Kept as written: the package author's intent is for a human to judge.
    Deprecated(String),
    /// Read back from a `https://licenses.nuget.org/...` license URL, which
    /// NuGet generates from the expression.
    FromLicenseUrl,
}

/// NuGet's license URL prefix. The rest of the URL is the expression.
const NUGET_LICENSE_URL: &str = "https://licenses.nuget.org/";

/// Strict SPDX parsing, except that deprecated ids are accepted so they can
/// be reported. `/` is turned into `OR` before parsing, and the imprecise
/// names table (which maps e.g. "bsd" to "BSD-2-Clause") is never used.
///
/// `allow_postfix_plus_on_gpl` is on only so the deprecated SPDX ids that end
/// in `+` (e.g. "GPL-2.0+") parse: the crate splits off the `+`. Any other
/// `+` after a GNU id is rejected in `official_spelling` before parsing.
pub(crate) const PARSE_MODE: ParseMode = ParseMode {
    allow_slash_as_or_operator: false,
    allow_imprecise_license_names: false,
    allow_postfix_plus_on_gpl: true,
    allow_deprecated: true,
    allow_unknown: false,
};

/// Normalizes what a reader found.
pub fn normalize(declared: &DeclaredLicense) -> LicenseStatus {
    match declared {
        DeclaredLicense::Expression(raw) => expression_status(raw),
        DeclaredLicense::File(path) => LicenseStatus::FileOnly(path.clone()),
        DeclaredLicense::Url(url) => url_status(url),
        DeclaredLicense::Missing => LicenseStatus::Missing,
        DeclaredLicense::NotInCache => LicenseStatus::NotInCache,
        DeclaredLicense::OtherPlatform {
            requirement,
            lockfile_license,
            needed_by,
        } => LicenseStatus::OtherPlatform {
            requirement: requirement.clone(),
            lockfile_license: lockfile_license.clone(),
            needed_by: needed_by.clone(),
        },
        DeclaredLicense::LocalPath => LicenseStatus::LocalPath,
        DeclaredLicense::Unreadable(reason) => LicenseStatus::Unreadable(reason.clone()),
    }
}

fn expression_status(raw: &str) -> LicenseStatus {
    // npm's way of saying "no license granted". It is not the Unlicense,
    // which grants everything, so it must never be read as that.
    if raw.trim().eq_ignore_ascii_case("UNLICENSED") {
        return LicenseStatus::NotSpdx {
            raw: raw.to_string(),
            reason: "UNLICENSED means the author grants no license (proprietary); \
                     it is not the Unlicense"
                .to_string(),
        };
    }
    match parse_expression(raw) {
        Ok((expression, notes)) => LicenseStatus::Spdx { expression, notes },
        Err(reason) => LicenseStatus::NotSpdx {
            raw: raw.to_string(),
            reason,
        },
    }
}

fn url_status(url: &str) -> LicenseStatus {
    let Some(encoded) = url.trim().strip_prefix(NUGET_LICENSE_URL) else {
        return LicenseStatus::UrlOnly(url.to_string());
    };
    let Some(decoded) = percent_decode(encoded) else {
        return LicenseStatus::NotSpdx {
            raw: url.to_string(),
            reason: "the license URL is not valid percent-encoded text".to_string(),
        };
    };
    match parse_expression(&decoded) {
        Ok((expression, mut notes)) => {
            notes.push(Note::FromLicenseUrl);
            LicenseStatus::Spdx { expression, notes }
        }
        Err(reason) => LicenseStatus::NotSpdx {
            raw: url.to_string(),
            reason,
        },
    }
}

/// Parses `raw` as an SPDX expression. On success, returns the expression in
/// canonical form (official id spelling, `OR` for `/`, uppercase operators,
/// single spaces) and the notes. On failure, returns the reason.
pub fn parse_expression(raw: &str) -> Result<(String, Vec<Note>), String> {
    let mut notes = Vec::new();
    let canonical = canonicalize(raw, &mut notes)?;
    if canonical.is_empty() {
        return Err("the license text is empty".to_string());
    }
    Expression::parse_mode(&canonical, PARSE_MODE)
        .map_err(|error| format!("not a valid SPDX expression: {}", error.reason))?;
    Ok((canonical, notes))
}

/// Rewrites `raw` token by token: ids get their official spelling, `/`
/// becomes `OR`, operators become uppercase. Deprecated ids are noted here,
/// as written, before the parser can rewrite them. Anything unrecognized is
/// left as it is, so the strict parse that follows rejects it.
fn canonicalize(raw: &str, notes: &mut Vec<Note>) -> Result<String, String> {
    let mut out = String::new();
    for token in tokenize(raw) {
        let text = match token {
            "(" | ")" => token.to_string(),
            "/" => {
                if !notes.contains(&Note::SlashSyntax) {
                    notes.push(Note::SlashSyntax);
                }
                "OR".to_string()
            }
            word if ["and", "or", "with"]
                .iter()
                .any(|op| word.eq_ignore_ascii_case(op)) =>
            {
                word.to_uppercase()
            }
            word => {
                let (official, deprecated) = official_spelling(word)?;
                if official != word && !notes.contains(&Note::CaseCorrected) {
                    notes.push(Note::CaseCorrected);
                }
                if deprecated && !notes.contains(&Note::Deprecated(official.clone())) {
                    notes.push(Note::Deprecated(official.clone()));
                }
                official
            }
        };
        // One space between tokens, none just inside parentheses.
        let needs_space = !out.is_empty() && !out.ends_with('(') && text != ")";
        if needs_space {
            out.push(' ');
        }
        out.push_str(&text);
    }
    Ok(out)
}

/// Splits license text into words, parentheses and slashes.
fn tokenize(raw: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (index, ch) in raw.char_indices() {
        let is_separator = ch.is_whitespace() || matches!(ch, '(' | ')' | '/');
        if is_separator {
            if let Some(begin) = start.take() {
                tokens.push(&raw[begin..index]);
            }
            if !ch.is_whitespace() {
                tokens.push(&raw[index..index + ch.len_utf8()]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        tokens.push(&raw[begin..]);
    }
    tokens
}

/// The official spelling of a license or exception id that equals `word`
/// ignoring case, and whether SPDX has deprecated it. A trailing `+` is kept
/// ("apache-2.0+" becomes "Apache-2.0+"), except after a GNU id, where SPDX
/// uses `-or-later` instead: that is an error unless the whole word is itself
/// an SPDX id, as the deprecated "GPL-2.0+" is. `LicenseRef-` style ids and
/// unknown words are returned unchanged.
fn official_spelling(word: &str) -> Result<(String, bool), String> {
    let lower = word.to_ascii_lowercase();
    if ["licenseref-", "documentref-", "additionref-"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return Ok((word.to_string(), false));
    }
    if let Some(name) = find_id(word) {
        return Ok((name.to_string(), is_deprecated(name)));
    }
    if let Some(base) = word.strip_suffix('+')
        && let Some(name) = find_id(base)
    {
        if spdx::license_id(name).is_some_and(|id| id.is_gnu()) {
            return Err(format!("{word}: GNU licenses use -or-later, not a `+`"));
        }
        return Ok((format!("{name}+"), is_deprecated(name)));
    }
    Ok((word.to_string(), false))
}

/// The license or exception id equal to `word` ignoring case.
pub(crate) fn find_id(word: &str) -> Option<&'static str> {
    LICENSES
        .iter()
        .map(|license| license.name)
        .chain(EXCEPTIONS.iter().map(|exception| exception.name))
        .find(|name| name.eq_ignore_ascii_case(word))
}

/// True if `name`, an official license or exception id, is deprecated.
fn is_deprecated(name: &str) -> bool {
    spdx::license_id(name).is_some_and(|id| id.is_deprecated())
        || spdx::exception_id(name).is_some_and(|id| id.is_deprecated())
}

/// Decodes `%XX` escapes. `None` if an escape is malformed or the result is
/// not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlicensed_is_proprietary_never_the_unlicense() {
        for raw in ["UNLICENSED", "unlicensed", " UNLICENSED "] {
            match normalize(&DeclaredLicense::Expression(raw.to_string())) {
                LicenseStatus::NotSpdx { reason, .. } => {
                    assert!(reason.contains("proprietary"), "{raw}: {reason}")
                }
                other => panic!("{raw}: expected NotSpdx, got {other:?}"),
            }
        }
        // The Unlicense itself is still a valid SPDX license.
        assert!(matches!(
            normalize(&DeclaredLicense::Expression("Unlicense".to_string())),
            LicenseStatus::Spdx { .. }
        ));
    }

    fn spdx(raw: &str) -> (String, Vec<Note>) {
        parse_expression(raw).unwrap_or_else(|reason| panic!("{raw}: {reason}"))
    }

    fn not_spdx(raw: &str) -> String {
        match parse_expression(raw) {
            Err(reason) => reason,
            Ok(result) => panic!("{raw} should not be SPDX, got {result:?}"),
        }
    }

    #[test]
    fn valid_expressions_are_kept_as_written() {
        for raw in [
            "MIT",
            "MIT OR Apache-2.0",
            "Apache-2.0 OR MIT",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "Zlib OR Apache-2.0 OR MIT",
            "Apache-2.0 WITH LLVM-exception",
            "LicenseRef-Acme",
            "GPL-3.0-or-later",
        ] {
            assert_eq!(spdx(raw), (raw.to_string(), vec![]), "{raw}");
        }
    }

    #[test]
    fn slash_becomes_or_and_is_noted() {
        assert_eq!(
            spdx("MIT/Apache-2.0"),
            ("MIT OR Apache-2.0".to_string(), vec![Note::SlashSyntax])
        );
        assert_eq!(
            spdx("MIT / Apache-2.0"),
            ("MIT OR Apache-2.0".to_string(), vec![Note::SlashSyntax])
        );
    }

    #[test]
    fn id_case_is_corrected_and_noted() {
        assert_eq!(
            spdx("mit or apache-2.0"),
            ("MIT OR Apache-2.0".to_string(), vec![Note::CaseCorrected])
        );
    }

    #[test]
    fn operator_case_alone_is_not_noted() {
        assert_eq!(
            spdx("MIT or Apache-2.0"),
            ("MIT OR Apache-2.0".to_string(), vec![])
        );
    }

    #[test]
    fn deprecated_ids_are_kept_and_noted() {
        assert_eq!(
            spdx("GPL-2.0"),
            (
                "GPL-2.0".to_string(),
                vec![Note::Deprecated("GPL-2.0".to_string())]
            )
        );
        assert_eq!(
            spdx("gpl-2.0+"),
            (
                "GPL-2.0+".to_string(),
                vec![
                    Note::CaseCorrected,
                    Note::Deprecated("GPL-2.0+".to_string())
                ]
            )
        );
    }

    #[test]
    fn plus_follows_spdx_rules() {
        // A non-GNU license with `+` means "this version or later".
        assert_eq!(spdx("Apache-1.1+"), ("Apache-1.1+".to_string(), vec![]));
        assert_eq!(
            spdx("LGPL-2.1+"),
            (
                "LGPL-2.1+".to_string(),
                vec![Note::Deprecated("LGPL-2.1+".to_string())]
            )
        );
        assert!(not_spdx("GPL-2.0-only+").contains("-or-later"));
        not_spdx("GPL-3.0-or-later+");
    }

    #[test]
    fn deprecated_exception_is_noted() {
        assert_eq!(
            spdx("LGPL-2.1-only WITH Nokia-Qt-exception-1.1"),
            (
                "LGPL-2.1-only WITH Nokia-Qt-exception-1.1".to_string(),
                vec![Note::Deprecated("Nokia-Qt-exception-1.1".to_string())]
            )
        );
    }

    #[test]
    fn whitespace_and_parentheses_are_tidied() {
        assert_eq!(
            spdx("  ( MIT  OR\tApache-2.0 )  AND Unicode-3.0 "),
            ("(MIT OR Apache-2.0) AND Unicode-3.0".to_string(), vec![])
        );
    }

    #[test]
    fn imprecise_names_are_never_guessed() {
        // The spdx crate's lax mode would map these to a specific license.
        for raw in ["BSD", "Apache 2.0", "gpl", "gnu gpl v2", "MIT License"] {
            not_spdx(raw);
        }
    }

    #[test]
    fn broken_syntax_is_not_spdx() {
        for raw in ["MIT AND", "(MIT", "MIT OR OR Apache-2.0", "MIT WITH MIT"] {
            not_spdx(raw);
        }
        assert!(not_spdx("   ").contains("empty"));
    }

    #[test]
    fn nuget_license_url_is_read_back() {
        assert_eq!(
            normalize(&DeclaredLicense::Url(
                "https://licenses.nuget.org/MIT%20OR%20Apache-2.0".to_string()
            )),
            LicenseStatus::Spdx {
                expression: "MIT OR Apache-2.0".to_string(),
                notes: vec![Note::FromLicenseUrl],
            }
        );
    }

    #[test]
    fn other_urls_stay_url_only() {
        for url in [
            "https://example.com/LICENSE",
            "https://opensource.org/licenses/MIT",
            "http://licenses.nuget.org/MIT",
        ] {
            assert_eq!(
                normalize(&DeclaredLicense::Url(url.to_string())),
                LicenseStatus::UrlOnly(url.to_string()),
                "{url}"
            );
        }
    }

    #[test]
    fn bad_nuget_license_url_is_not_spdx() {
        let url = "https://licenses.nuget.org/Not%20A%20License";
        assert!(matches!(
            normalize(&DeclaredLicense::Url(url.to_string())),
            LicenseStatus::NotSpdx { .. }
        ));
        assert_eq!(percent_decode("MIT%2"), None);
        assert_eq!(percent_decode("%FF"), None);
    }

    #[test]
    fn other_statuses_pass_through() {
        let path = PathBuf::from("LICENSE");
        assert_eq!(
            normalize(&DeclaredLicense::File(path.clone())),
            LicenseStatus::FileOnly(path)
        );
        assert_eq!(normalize(&DeclaredLicense::Missing), LicenseStatus::Missing);
        assert_eq!(
            normalize(&DeclaredLicense::NotInCache),
            LicenseStatus::NotInCache
        );
        assert_eq!(
            normalize(&DeclaredLicense::LocalPath),
            LicenseStatus::LocalPath
        );
        assert_eq!(
            normalize(&DeclaredLicense::Unreadable("x".to_string())),
            LicenseStatus::Unreadable("x".to_string())
        );
    }

    #[test]
    fn no_two_spdx_ids_differ_only_by_case() {
        // The case correction relies on this. A new SPDX list could break it.
        let mut seen = std::collections::HashSet::new();
        for name in LICENSES
            .iter()
            .map(|license| license.name)
            .chain(EXCEPTIONS.iter().map(|exception| exception.name))
        {
            assert!(seen.insert(name.to_ascii_lowercase()), "{name}");
        }
    }
}
