//! Shared types passed between the readers and the rest of licheck.

use std::path::PathBuf;

use crate::platform::PlatformRequirement;

/// A package ecosystem licheck can read. Ordered Cargo, NuGet, npm, for
/// sorting reports; written as "cargo" / "nuget" / "npm" in structured
/// output and policy files.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Ecosystem {
    Cargo,
    NuGet,
    Npm,
}

/// What a package says about its license, exactly as found in its metadata.
/// Readers only fill this in. Normalizing and policy happen later, in shared code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredLicense {
    /// Raw license text, e.g. "MIT OR Apache-2.0" or "MIT/Apache-2.0". Not checked yet.
    Expression(String),
    /// The package points to a license file instead of naming a license.
    File(PathBuf),
    /// NuGet `licenseUrl` only.
    Url(String),
    /// The metadata has no license information.
    Missing,
    /// The package is in the lockfile but not downloaded to the local cache.
    NotInCache,
    /// An optional npm package built for other platforms, which npm and
    /// pnpm never install on this one, so its license can't be read here.
    /// `lockfile_license` is what the lockfile records, shown as a clue
    /// only: it is never used for a verdict. `needed_by` is set when the
    /// package declares no platform itself but is needed only by a package
    /// for `requirement`, e.g. a WebAssembly build's runtime.
    OtherPlatform {
        requirement: PlatformRequirement,
        lockfile_license: Option<String>,
        needed_by: Option<String>,
    },
    /// A path dependency outside the workspace. licheck does not read these
    /// yet, so its license is unknown.
    LocalPath,
    /// The package is in the cache, but its license could not be determined.
    /// Holds the reason, e.g. "Cargo.toml could not be parsed: ...".
    Unreadable(String),
}

/// One package as a reader found it, before any normalizing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDependency {
    pub name: String,
    pub version: String,
    pub ecosystem: Ecosystem,
    /// Where the package came from, exactly as the tool recorded it: the
    /// `source` line in Cargo.lock (e.g.
    /// `registry+https://github.com/rust-lang/crates.io-index`), or the feed
    /// in NuGet's `.nupkg.metadata`. `None` for path dependencies and for
    /// NuGet packages that aren't in the cache.
    pub source: Option<String>,
    pub declared: DeclaredLicense,
}

/// The public registries, as they appear in `RawDependency::source`. A
/// report mentions a package's source only when it isn't one of these, so
/// an unusual source stands out.
const PUBLIC_SOURCES: [(Ecosystem, &str); 3] = [
    (
        Ecosystem::Cargo,
        "registry+https://github.com/rust-lang/crates.io-index",
    ),
    (Ecosystem::Cargo, "sparse+https://index.crates.io/"),
    (Ecosystem::NuGet, "https://api.nuget.org/v3/index.json"),
];

/// npm records each package's tarball URL, so the public registry is a
/// prefix rather than a whole value. Yarn 1 records Yarn's address for the
/// same registry.
const NPM_PUBLIC_REGISTRIES: [&str; 2] = [
    "https://registry.npmjs.org/",
    "https://registry.yarnpkg.com/",
];

/// True if `source` is the public registry of `ecosystem`.
pub fn is_public_source(ecosystem: Ecosystem, source: &str) -> bool {
    if ecosystem == Ecosystem::Npm {
        return NPM_PUBLIC_REGISTRIES
            .iter()
            .any(|registry| source.starts_with(registry));
    }
    PUBLIC_SOURCES.iter().any(|(public_ecosystem, public)| {
        *public_ecosystem == ecosystem && public.eq_ignore_ascii_case(source)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_sources_are_recognized_per_ecosystem() {
        assert!(is_public_source(
            Ecosystem::Cargo,
            "registry+https://github.com/rust-lang/crates.io-index"
        ));
        assert!(is_public_source(
            Ecosystem::Cargo,
            "sparse+https://index.crates.io/"
        ));
        assert!(is_public_source(
            Ecosystem::NuGet,
            "https://api.nuget.org/v3/index.json"
        ));
        assert!(!is_public_source(
            Ecosystem::Cargo,
            "sparse+https://example.com/index/"
        ));
        assert!(is_public_source(
            Ecosystem::Npm,
            "https://registry.yarnpkg.com/a/-/a-1.0.0.tgz"
        ));
        assert!(!is_public_source(
            Ecosystem::Npm,
            "https://registry.yarnpkg.com.example.com/a/-/a-1.0.0.tgz"
        ));
        // nuget.org is not a Cargo registry.
        assert!(!is_public_source(
            Ecosystem::Cargo,
            "https://api.nuget.org/v3/index.json"
        ));
    }
}
