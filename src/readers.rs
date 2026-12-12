//! The interface every package-manager reader implements.

use std::path::{Path, PathBuf};

use crate::model::{Ecosystem, RawDependency};

pub mod cargo;
pub mod nuget;

/// Reads one ecosystem's lockfile and local cache and reports what each
/// package declares about its license.
pub trait EcosystemReader: Send + Sync {
    /// Which ecosystem this reader handles.
    fn ecosystem(&self) -> Ecosystem;

    /// True if `project` looks like a project of this ecosystem,
    /// e.g. it contains a `Cargo.toml`. Must be cheap and must not fail.
    /// Detect on the project file, not the lockfile: a project without a
    /// lockfile must still be detected, so `read` can report it instead of
    /// it being skipped silently.
    fn detect(&self, project: &Path) -> bool;

    /// Lists every dependency with its declared license.
    ///
    /// A problem with one package (not in cache, no license field) is
    /// reported through `DeclaredLicense`, not as an error. An error means
    /// the whole read failed and there are no results.
    fn read(&self, project: &Path) -> Result<Vec<RawDependency>, ReadError>;
}

/// Why a reader could not produce any results for a project.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// A file the reader needs could not be read.
    #[error("could not read {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// A file was read, but its contents are not what the reader expected.
    #[error("could not parse {}: {message}", .path.display())]
    Parse { path: PathBuf, message: String },
    /// The project has no lockfile, so its exact dependencies are unknown.
    #[error("no lockfile at {}; {hint}", .path.display())]
    MissingLockfile { path: PathBuf, hint: &'static str },
    /// The project uses a format licheck does not read yet.
    #[error("{} is not supported: {reason}", .path.display())]
    Unsupported { path: PathBuf, reason: &'static str },
    /// The folder looked like a project, but no project files were found in it.
    #[error("no project files found under {}", .path.display())]
    NoProjects { path: PathBuf },
}
