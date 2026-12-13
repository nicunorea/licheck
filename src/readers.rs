//! The interface every package-manager reader implements.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use crate::model::{Ecosystem, RawDependency};

pub mod cargo;
pub mod npm;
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
    /// reported through `DeclaredLicense`, not as an error. A part of the
    /// project that can't be read, such as one project of a solution, goes
    /// in `Reading::failures`. An error means the whole read failed and
    /// there are no results.
    fn read(&self, project: &Path) -> Result<Reading, ReadError>;
}

/// What a reader found in a project.
#[derive(Debug, Default)]
pub struct Reading {
    /// Every dependency read, with its declared license.
    pub dependencies: Vec<RawDependency>,
    /// Parts of the project that couldn't be read, e.g. one project of a
    /// solution without restore output. Their packages are missing from
    /// `dependencies`, so the check is incomplete.
    pub failures: Vec<ReadError>,
    /// Facts worth showing that don't change the outcome, e.g. projects
    /// skipped because they use no packages.
    pub notes: Vec<String>,
}

impl From<Vec<RawDependency>> for Reading {
    /// A complete reading: every dependency, no failures, no notes.
    fn from(dependencies: Vec<RawDependency>) -> Self {
        Self {
            dependencies,
            ..Self::default()
        }
    }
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
    /// More than one package manager's lockfile, so which one is current
    /// is unknown.
    #[error(
        "found both {} and {}; one of them is out of date, and licheck can't tell \
         which, so remove that one",
        .first.display(),
        .second.display()
    )]
    SeveralLockfiles { first: PathBuf, second: PathBuf },
    /// No lockfile in the project, but one in a folder above it, as in a
    /// workspace package.
    #[error(
        "no lockfile in {}, but there is {}; if this folder is part of that \
         workspace, check the workspace folder instead",
        .path.display(),
        .lockfile.display()
    )]
    LockfileAbove { path: PathBuf, lockfile: PathBuf },
    /// The folder looked like a project, but no project files were found in it.
    #[error("no project files found under {}", .path.display())]
    NoProjects { path: PathBuf },
}

/// Reads a text file, refusing files larger than `limit` bytes. The error is
/// the reason, ready for `DeclaredLicense::Unreadable`.
pub(crate) fn read_limited(path: &Path, limit: u64) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => format!("no {} in the package folder", file_name(path)),
        _ => format!("could not read {}: {error}", path.display()),
    })?;
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if text.len() as u64 > limit {
        return Err(format!("{} is larger than {limit} bytes", file_name(path)));
    }
    Ok(text)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A license file path written in package metadata (a `.nuspec`, a
/// `package.json`) as a relative path, if it stays inside the package folder. Backslashes count as separators, because
/// packages built on Windows may use them.
pub(crate) fn relative_inside(value: &str) -> Option<PathBuf> {
    let unified = value.replace('\\', "/");
    let path = Path::new(&unified);
    let inside = path
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    inside.then(|| path.to_path_buf())
}

/// Reads a JSON file into `T`, turning failures into `ReadError`.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ReadError> {
    let text = fs::read_to_string(path).map_err(|source| ReadError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|error| parse_error(path, error.to_string()))
}

/// A `ReadError::Parse` for `path`.
pub(crate) fn parse_error(path: &Path, message: String) -> ReadError {
    ReadError::Parse {
        path: path.to_path_buf(),
        message,
    }
}

/// Where a package cache lives: the environment variable `variable` if it is
/// set (its value is `value`), otherwise the `default` folders under `home`.
/// An empty value counts as not set.
///
/// A relative value is an error, not resolved: Cargo resolves it against the
/// folder `cargo` ran in, but an MCP client starts licheck in a folder the
/// user doesn't choose, so any guess could quietly read the wrong cache.
///
/// The values are parameters, not read here, so tests don't have to change
/// the process environment.
pub(crate) fn cache_root(
    variable: &str,
    value: Option<OsString>,
    home: Option<PathBuf>,
    default: &[&str],
) -> Result<PathBuf, String> {
    match value {
        Some(value) if !value.is_empty() => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                Ok(path)
            } else if cfg!(windows) && path.has_root() {
                // "\opt\cargo" or "/opt/cargo": rooted, but on whichever
                // drive is current. Calling it relative would puzzle a
                // Windows user, so say what is missing.
                Err(format!(
                    "{variable} has no drive letter ({}); set it to an absolute path \
                     that starts with one, such as C:\\",
                    path.display()
                ))
            } else {
                Err(format!(
                    "{variable} is a relative path ({}); set it to an absolute path",
                    path.display()
                ))
            }
        }
        _ => {
            let home = home.ok_or_else(|| {
                format!("could not find the home folder; set {variable} to an absolute path")
            })?;
            Ok(default.iter().fold(home, |path, part| path.join(part)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(value: Option<&str>, home: Option<&str>) -> Result<PathBuf, String> {
        cache_root(
            "CARGO_HOME",
            value.map(OsString::from),
            home.map(PathBuf::from),
            &[".cargo"],
        )
    }

    #[test]
    fn an_absolute_value_is_used_as_is() {
        let absolute = if cfg!(windows) {
            r"C:\cargo"
        } else {
            "/opt/cargo"
        };
        assert_eq!(
            root(Some(absolute), Some("/home/me")),
            Ok(PathBuf::from(absolute))
        );
    }

    /// On Windows, "/opt/cargo" has no drive letter, so it depends on the
    /// current drive. It is rejected, and the message says what is missing.
    #[cfg(windows)]
    #[test]
    fn a_path_without_a_drive_is_rejected_on_windows() {
        for no_drive in ["/opt/cargo", r"\opt\cargo"] {
            let error = root(Some(no_drive), Some(r"C:\Users\me")).expect_err(no_drive);
            assert!(error.contains("CARGO_HOME has no drive letter"), "{error}");
            assert!(error.contains(no_drive), "{error}");
        }
    }

    #[test]
    fn without_a_value_the_default_under_home_is_used() {
        assert_eq!(
            root(None, Some("/home/me")),
            Ok(PathBuf::from("/home/me/.cargo"))
        );
        // Empty counts as not set.
        assert_eq!(
            root(Some(""), Some("/home/me")),
            Ok(PathBuf::from("/home/me/.cargo"))
        );
    }

    #[test]
    fn a_relative_value_is_an_error_naming_the_variable() {
        for relative in [".cargo-cache", "cache/cargo", "./cargo", "../cargo"] {
            let error = root(Some(relative), Some("/home/me")).expect_err(relative);
            assert!(error.contains("CARGO_HOME is a relative path"), "{error}");
            assert!(error.contains(relative), "{error}");
        }
    }

    #[test]
    fn no_value_and_no_home_is_an_error() {
        let error = root(None, None).expect_err("no home");
        assert!(
            error.contains("set CARGO_HOME to an absolute path"),
            "{error}"
        );
    }
}
