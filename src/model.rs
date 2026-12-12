//! Shared types passed between the readers and the rest of licheck.

use std::path::PathBuf;

/// A package ecosystem licheck can read. Ordered Cargo before NuGet, for
/// sorting reports; written as "cargo" / "nuget" in structured output.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Ecosystem {
    Cargo,
    NuGet,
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
    pub declared: DeclaredLicense,
}
