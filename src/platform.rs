//! Platforms in Node's terms, for npm packages built for one platform, such
//! as `@esbuild/linux-x64`.
//!
//! npm installs an optional package only if its `os`, `cpu` and `libc`
//! fields allow the current machine, so on a Mac the Linux builds are never
//! in `node_modules`. licheck can't read their licenses there, but it can
//! tell them apart from packages that are simply missing.

use std::fmt;

/// Values of Node's `process.platform`, as used in a package's `os` field.
const OS_NAMES: [&str; 12] = [
    "aix",
    "android",
    "cygwin",
    "darwin",
    "freebsd",
    "haiku",
    "linux",
    "netbsd",
    "openbsd",
    "openharmony",
    "sunos",
    "win32",
];

/// Values of Node's `process.arch`, as used in a package's `cpu` field, and
/// `mips64el`, which esbuild publishes a build for.
const CPU_NAMES: [&str; 13] = [
    "arm", "arm64", "ia32", "loong64", "mips", "mips64el", "mipsel", "ppc", "ppc64", "riscv64",
    "s390", "s390x", "x64",
];

/// Names people often write for a Node name, and the Node name.
const COMMON_MISTAKES: [(&str, &str); 7] = [
    ("macos", "darwin"),
    ("osx", "darwin"),
    ("windows", "win32"),
    ("win", "win32"),
    ("x86_64", "x64"),
    ("amd64", "x64"),
    ("aarch64", "arm64"),
];

/// One platform: an OS, a CPU and, on Linux, optionally a C library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    pub os: String,
    pub cpu: String,
    /// `glibc` or `musl`. `None` means not known, and then a package that
    /// needs a specific C library may still be for this platform.
    pub libc: Option<String>,
}

impl Platform {
    /// Parses `os-cpu` or `os-cpu-libc` in Node's names, such as
    /// `darwin-arm64` or `linux-x64-musl`. The error says what is wrong and,
    /// for a common mistake such as `macos`, what to write instead.
    pub fn parse(text: &str) -> Result<Platform, String> {
        let parts: Vec<&str> = text.split('-').collect();
        let (os, cpu, libc) = match parts.as_slice() {
            [os, cpu] => (*os, *cpu, None),
            [os, cpu, libc] => (*os, *cpu, Some(*libc)),
            _ => {
                return Err(format!(
                    "{text:?} is not a platform; write os-cpu or os-cpu-libc in Node's \
                     names, such as \"darwin-arm64\" or \"linux-x64-musl\""
                ));
            }
        };
        check_name(text, "OS", os, &OS_NAMES)?;
        check_name(text, "CPU", cpu, &CPU_NAMES)?;
        if let Some(libc) = libc {
            if os != "linux" {
                return Err(format!(
                    "{text:?}: a C library (here {libc:?}) can only be given for linux"
                ));
            }
            if libc != "glibc" && libc != "musl" {
                return Err(format!(
                    "{text:?}: the C library must be \"glibc\" or \"musl\", not {libc:?}"
                ));
            }
        }
        Ok(Platform {
            os: os.to_string(),
            cpu: cpu.to_string(),
            libc: libc.map(str::to_string),
        })
    }

    /// The machine licheck runs on, in Node's names, or `None` if it has no
    /// Node name licheck knows. The C library is the one licheck itself was
    /// built for, which on Linux is almost always the system's.
    pub fn current() -> Option<Platform> {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            "solaris" | "illumos" => "sunos",
            name @ ("linux" | "freebsd" | "openbsd" | "netbsd" | "android" | "aix") => name,
            _ => return None,
        };
        let cpu = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "ia32",
            "loongarch64" => "loong64",
            "powerpc64" => "ppc64",
            name @ ("arm" | "riscv64" | "s390x") => name,
            _ => return None,
        };
        let libc = if os != "linux" {
            None
        } else if cfg!(target_env = "gnu") {
            Some("glibc")
        } else if cfg!(target_env = "musl") {
            Some("musl")
        } else {
            None
        };
        Some(Platform {
            os: os.to_string(),
            cpu: cpu.to_string(),
            libc: libc.map(str::to_string),
        })
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.os, self.cpu)?;
        if let Some(libc) = &self.libc {
            write!(f, "-{libc}")?;
        }
        Ok(())
    }
}

fn check_name(text: &str, kind: &str, name: &str, known: &[&str]) -> Result<(), String> {
    if known.contains(&name) {
        return Ok(());
    }
    let suggestion = COMMON_MISTAKES
        .iter()
        .find(|(mistake, _)| name.eq_ignore_ascii_case(mistake))
        .map(|(_, node_name)| format!(" (Node calls it {node_name:?})"))
        .unwrap_or_default();
    Err(format!(
        "{text:?}: {name:?} is not an {kind} name Node uses{suggestion}; known: {}",
        known.join(", ")
    ))
}

/// The platforms a package is for: its `os`, `cpu` and `libc` fields. An
/// empty list allows anything. Entries starting with `!` exclude.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlatformRequirement {
    pub os: Vec<String>,
    pub cpu: Vec<String>,
    pub libc: Vec<String>,
}

impl PlatformRequirement {
    /// True if the package names no platform at all.
    pub fn is_empty(&self) -> bool {
        self.os.is_empty() && self.cpu.is_empty() && self.libc.is_empty()
    }

    /// True if npm could install the package on `platform`, by npm's rules.
    /// An unknown C library counts as allowed, so this errs toward "may be
    /// used".
    pub fn allows(&self, platform: &Platform) -> bool {
        if !list_allows(&self.os, &platform.os) || !list_allows(&self.cpu, &platform.cpu) {
            return false;
        }
        if self.libc.is_empty() {
            return true;
        }
        // npm checks the C library only on Linux; elsewhere a package that
        // needs one is never installed.
        if platform.os != "linux" {
            return false;
        }
        match &platform.libc {
            Some(libc) => list_allows(&self.libc, libc),
            None => true,
        }
    }
}

impl fmt::Display for PlatformRequirement {
    /// `linux-x64-glibc` for the usual one OS and one CPU; otherwise the
    /// fields, such as `os linux, darwin; cpu !ia32`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plain = |list: &[String]| list.len() == 1 && !list[0].starts_with('!');
        if plain(&self.os) && plain(&self.cpu) && (self.libc.is_empty() || plain(&self.libc)) {
            write!(f, "{}-{}", self.os[0], self.cpu[0])?;
            if let Some(libc) = self.libc.first() {
                write!(f, "-{libc}")?;
            }
            return Ok(());
        }
        let parts: Vec<String> = [("os", &self.os), ("cpu", &self.cpu), ("libc", &self.libc)]
            .into_iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(name, list)| format!("{name} {}", list.join(", ")))
            .collect();
        write!(f, "{}", parts.join("; "))
    }
}

/// npm's rule for one field: an excluded value (`!value`) never matches; if
/// any value is listed without `!`, `value` must be one of them.
fn list_allows(list: &[String], value: &str) -> bool {
    let mut listed = false;
    let mut found = false;
    for entry in list {
        match entry.strip_prefix('!') {
            Some(excluded) if excluded == value => return false,
            Some(_) => {}
            None => {
                listed = true;
                found |= entry == value;
            }
        }
    }
    !listed || found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requirement(os: &[&str], cpu: &[&str], libc: &[&str]) -> PlatformRequirement {
        let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        PlatformRequirement {
            os: owned(os),
            cpu: owned(cpu),
            libc: owned(libc),
        }
    }

    fn platform(text: &str) -> Platform {
        Platform::parse(text).expect("valid platform")
    }

    #[test]
    fn platforms_parse_in_node_names() {
        assert_eq!(platform("darwin-arm64").to_string(), "darwin-arm64");
        assert_eq!(platform("linux-x64-musl").libc.as_deref(), Some("musl"));
        assert_eq!(platform("win32-x64").libc, None);
    }

    #[test]
    fn common_mistakes_are_errors_that_name_the_node_name() {
        for (text, hint) in [
            ("macos-arm64", "\"darwin\""),
            ("windows-x64", "\"win32\""),
            ("linux-x86_64", "\"x64\""),
            ("linux-aarch64", "\"arm64\""),
        ] {
            let error = Platform::parse(text).expect_err(text);
            assert!(error.contains(hint), "{text}: {error}");
        }
    }

    #[test]
    fn malformed_platforms_are_errors() {
        for text in [
            "linux",
            "linux-x64-glibc-extra",
            "darwin-arm64-musl",
            "linux-x64-uclibc",
            "",
        ] {
            assert!(Platform::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_current_platform_is_known_on_the_platforms_licheck_is_tested_on() {
        let current = Platform::current().expect("a known platform");
        let expected_os = if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(windows) {
            "win32"
        } else {
            "linux"
        };
        assert_eq!(current.os, expected_os);
        assert!(CPU_NAMES.contains(&current.cpu.as_str()), "{current}");
    }

    #[test]
    fn os_and_cpu_must_both_match() {
        let esbuild_linux_x64 = requirement(&["linux"], &["x64"], &[]);
        assert!(esbuild_linux_x64.allows(&platform("linux-x64")));
        assert!(!esbuild_linux_x64.allows(&platform("linux-arm64")));
        assert!(!esbuild_linux_x64.allows(&platform("darwin-x64")));
    }

    #[test]
    fn excluded_values_never_match_and_empty_lists_allow_anything() {
        let not_windows = requirement(&["!win32"], &[], &[]);
        assert!(not_windows.allows(&platform("linux-arm64")));
        assert!(!not_windows.allows(&platform("win32-x64")));
        assert!(requirement(&[], &[], &[]).allows(&platform("win32-ia32")));
        let several = requirement(&["linux", "darwin"], &["x64", "arm64"], &[]);
        assert!(several.allows(&platform("darwin-arm64")));
        assert!(!several.allows(&platform("win32-arm64")));
    }

    #[test]
    fn an_unknown_c_library_counts_as_allowed() {
        let musl_only = requirement(&["linux"], &["x64"], &["musl"]);
        assert!(musl_only.allows(&platform("linux-x64")));
        assert!(musl_only.allows(&platform("linux-x64-musl")));
        assert!(!musl_only.allows(&platform("linux-x64-glibc")));
        // npm never installs a package that needs a C library off Linux.
        assert!(!requirement(&[], &["x64"], &["glibc"]).allows(&platform("win32-x64")));
    }

    #[test]
    fn requirements_display_in_node_names() {
        assert_eq!(
            requirement(&["linux"], &["x64"], &["glibc"]).to_string(),
            "linux-x64-glibc"
        );
        assert_eq!(
            requirement(&["linux", "darwin"], &["!ia32"], &[]).to_string(),
            "os linux, darwin; cpu !ia32"
        );
        assert_eq!(requirement(&["win32"], &[], &[]).to_string(), "os win32");
    }
}
