//! Shared types passed between the readers and the rest of licheck.

use std::path::PathBuf;

/// A package ecosystem licheck can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ecosystem {
    Cargo,
    NuGet,
}

/// What a package says about its licence, exactly as found in its metadata.
/// Readers only fill this in. Normalising and policy happen later, in shared code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredLicense {
    /// Raw licence text, e.g. "MIT OR Apache-2.0" or "MIT/Apache-2.0". Not checked yet.
    Expression(String),
    /// The package points to a licence file instead of naming a licence.
    File(PathBuf),
    /// NuGet `licenseUrl` only.
    Url(String),
    /// The metadata has no licence information.
    Missing,
    /// The package is in the lockfile but not downloaded to the local cache.
    NotInCache,
}

/// One package as a reader found it, before any normalising.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDependency {
    pub name: String,
    pub version: String,
    pub ecosystem: Ecosystem,
    pub declared: DeclaredLicense,
}