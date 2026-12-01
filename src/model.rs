//! Shared types passed between the readers and the rest of licheck.

use std::path::PathBuf;

/// A package ecosystem licheck can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

/// One package as a reader found it, before any normalizing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDependency {
    pub name: String,
    pub version: String,
    pub ecosystem: Ecosystem,
    pub declared: DeclaredLicense,
}
