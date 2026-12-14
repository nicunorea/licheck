# licheck

**Can you ship it?** licheck checks your dependencies' licenses against your
team's policy, offline.

It's an MCP server, so your AI assistant can run the check for you.

licheck reads license data from the package caches already on your machine
(`~/.cargo/registry`, `~/.nuget/packages`, a project's `node_modules`), so
your code and dependency list never leave it. It ships as a single binary with
no Node or Python runtime.

## Status

Version 0.2. The MCP server has one tool, `check_licenses`, that checks a
Cargo, NuGet, npm, pnpm or Yarn project against your team's policy (see
[Use it](#use-it)). Until 1.0, a minor version may change the `licheck.toml`
format or the report's structured output; the changelog says how. What
licheck can't read yet, such as Yarn Plug'n'Play, it reports instead of
skipping.

A check has these parts. Three **readers** each read a project's exact
dependency list and the local package cache, and report what each dependency
declares about its license:

- a license expression, as written (e.g. `MIT OR Apache-2.0`)
- a license file only
- a license URL only (older NuGet packages)
- missing: no license information
- not in cache: locked, but never downloaded
- not installed on this platform: an optional npm package built for other
  platforms
- local path, not checked: a path dependency outside the workspace (Cargo)
- unreadable, with the reason (e.g. a corrupt manifest, or two cached copies
  that disagree)

**Cargo:** reads `Cargo.lock` and the Cargo cache. It handles registry
dependencies (crates.io and private registries) and git dependencies. The
workspace's own packages are left out.

**NuGet:** point it at a solution or project folder. It reads every project
file below that folder, each on its own. For each project it reads
`packages.lock.json`, or else `project.assets.json` from the last
`dotnet restore` (in `obj/`, or in `artifacts/obj/<project>/` when the repo
uses `UseArtifactsOutput`), and looks packages up in the NuGet packages folder.
Every target framework and runtime is included, and the solution's own
projects are left out. Legacy .NET Framework projects with a `packages.config`
are read from that file, which already lists every package at an exact
version; their licenses come from the same NuGet packages folder. An
old-style project with no `packages.config` and no sign of NuGet packages (no
`PackageReference`, no `HintPath` into a `packages` folder, nothing in a
`Directory.Build.props` or `.targets`) uses none, so it is skipped and named
in a note. A project that can't be read is reported, and the other projects
are still checked. This was tried on a real legacy solution; what a Windows
`packages.config` restore leaves on disk is not verified yet, and a package
that is only in the solution's `packages/` folder shows as not in cache.

**npm:** reads `package-lock.json` (or `npm-shrinkwrap.json`, lockfile version
2 or 3) and the installed packages in the project's `node_modules`, so run
`npm ci` first. Each installed `package.json` must match the version the
lockfile locks. The lockfile's own copy of the license is not used, since
lockfiles are rarely reviewed. `"UNLICENSED"` is npm's word for proprietary
and goes to review; it is never read as the Unlicense. Optional packages built
for other platforms (such as `@esbuild/linux-x64` on a Mac) are never
installed, so their licenses can't be read: they are listed as not installed
on this platform, with the lockfile's license as an unverified clue, and they
block a pass unless `[npm] platforms` in the policy rules them out (see
[Policy file](#policy-file)). npm 6 lockfiles are reported as not supported
yet.

**pnpm:** reads `pnpm-lock.yaml` (lockfile format 9.0, written by pnpm 9 to
12) and the installed packages in `node_modules`, so run `pnpm install
--frozen-lockfile` first. pnpm packages are npm packages, so they are reported
as npm, and the npm rules above apply, `[npm] platforms` included. Each
package's license comes from an installed folder whose `package.json` has the
locked name and version; links are not followed, so pnpm's opt-in global
virtual store, which keeps packages outside the project, isn't read. A
package that declares no platform but is needed only by builds for one other
platform (such as a WebAssembly build's runtime) is skipped by pnpm along with
them, so it gets their platform and names the build that needs it.
Every workspace package in the lockfile is included; a workspace's package
folder has no lockfile of its own, so check the workspace folder. The
lockfile's first document, which records pnpm itself, is left out with a
note. pnpm doesn't record which registry a package came from, so registry
packages have no source. Older formats (pnpm 8 and earlier) and pnpm 13's
new format are reported as not supported yet. A folder with lockfiles of two
package managers (npm, pnpm or Yarn) is an error, since one of them is out of
date.

**Yarn:** reads `yarn.lock` and the installed packages in `node_modules`, so
run `yarn install --immutable` (with Yarn 1, `yarn install --frozen-lockfile`)
first. As with pnpm, packages are reported as npm and matched by the
`package.json` of an installed folder, without following links. Yarn 2 to 4
(lockfile versions 4 to 10) are read when `.yarnrc.yml` sets `nodeLinker:
node-modules` or `nodeLinker: pnpm`; Yarn's default, Plug'n'Play, keeps
packages in zip archives and is reported as not supported yet, as is Yarn 6's
new lockfile format. Builds for other platforms, and packages needed only by
them, are handled as for pnpm, from the lockfile's `conditions`. A patched
package (such as TypeScript, which Yarn patches itself) counts as the package
it patches. Workspaces are the project's own code and aren't listed. Yarn 1's
lockfile records no platforms, but Yarn 1 downloads every package, builds for
other platforms included, into its cache and keeps it unpacked there. For a
package that isn't installed, licheck reads that copy if it is the exact
tarball the lockfile names, so those builds get their real license. The cache
is found through `YARN_CACHE_FOLDER` or Yarn's default folder; a
`cache-folder` setting in `.yarnrc` isn't read. Yarn 1 records Yarn's address
for the public npm registry, `registry.yarnpkg.com`, which counts as public.

**License text:** what a package declares is turned into an SPDX expression
where that can be done exactly. Letter case is corrected (`mit` becomes
`MIT`) and `/` becomes `OR` (`MIT/Apache-2.0` becomes `MIT OR Apache-2.0`),
both noted in the result. Deprecated ids such as `GPL-2.0` are kept as
written and flagged. Text that only resembles a license, such as
`Apache 2.0` or `BSD`, is reported as not SPDX rather than guessed.

**Policy:** each team writes its own policy in a `licheck.toml` in the project
folder, and every dependency gets a verdict: pass, denied, or review (with the
reason). licheck ships no default list of acceptable licenses; that decision
belongs to the team, so without the file there are no verdicts. Nothing passes
without an explicit allow: an unlisted license, license text that isn't SPDX,
a license file or URL only, or a package that isn't in the cache all go to
review. See [Policy file](#policy-file) for the format.

**Report:** a check runs every reader that recognizes the folder, applies the
policy, and gives one result whose top line is pass only when every package
was checked and passed. Otherwise it names the most serious problem: denied,
then incomplete (part of the project couldn't be read, e.g. a .NET project
that was never restored; the rest is still reported), then needs review.
Packages are grouped by what to do next: denied, needs a decision, could not
check, or not installed on this platform. npm packages only for platforms the
project doesn't run on are listed apart and don't block a pass. Notes say
what was skipped and why, e.g. .NET projects that use no packages.
Exceptions in `licheck.toml` that no longer match any package are listed, so
they can be cleaned up after upgrades. The result comes as a short text
summary and as structured data. Without a policy file, it lists the licenses
your dependencies declare, as a starting point for writing one.

Next: Yarn's Plug'n'Play installs.

A guiding rule: an unknown or guessed license is never passed silently. When
licheck can't tell, it says so.

## Install

Download the archive for your platform from the
[latest release](https://github.com/nicunorea/licheck/releases/latest):

| Platform | Archive |
|---|---|
| Windows x64 (also runs on Windows on Arm) | `licheck-<version>-windows-x64.zip` |
| macOS, Apple silicon | `licheck-<version>-macos-arm64.tar.gz` |
| macOS, Intel | `licheck-<version>-macos-x64.tar.gz` |
| Linux x64 (glibc 2.34 or later, e.g. Ubuntu 22.04+, Debian 12+, RHEL 9+) | `licheck-<version>-linux-x64.tar.gz` |

**Check the download** (optional, recommended). `SHA256SUMS` in the release
lists each archive's checksum:

    shasum -a 256 -c SHA256SUMS --ignore-missing          # macOS
    sha256sum -c SHA256SUMS --ignore-missing              # Linux
    Get-FileHash licheck-<version>-windows-x64.zip        # Windows, compare by eye

With the [GitHub CLI](https://cli.github.com/), you can also check that an
archive was built by this repository's release workflow:

    gh attestation verify licheck-<version>-macos-arm64.tar.gz --repo nicunorea/licheck

**Unpack it** anywhere and keep the folder: it holds the `licheck` binary
(`licheck.exe` on Windows), this README, the changelog and the licenses:
licheck's own, and in `THIRD-PARTY-LICENSES.txt` those of the Rust crates
built into it.

The binaries aren't code-signed yet, so the first run may be blocked:

- **macOS** refuses to run a downloaded binary from an unknown developer.
  Remove the download mark once, after checking the download:

      xattr -d com.apple.quarantine /path/to/licheck

- **Windows** may warn about a file from the internet. In the file's
  Properties, tick **Unblock**, or in PowerShell:

      Unblock-File C:\path\to\licheck.exe

licheck doesn't update itself; download a new release to upgrade.

## Build from source

    cargo build --release

The binary ends up in `target/release/licheck`.

## Use it

licheck runs as a local MCP server over stdio. For Claude Code, run this
once, with the path to your `licheck` binary (from a release, or
`target/release/licheck` if you built it):

    claude mcp add licheck -- /path/to/licheck

For Claude Desktop, add this to `claude_desktop_config.json` (quit the app
first):

    "mcpServers": {
      "licheck": { "command": "/path/to/licheck" }
    }

Then ask, for example, "check the licenses of /path/to/my/project". The tool,
`check_licenses`, takes:

- `path`: the project folder's absolute path. A relative path, or one that
  isn't a folder, is an error. If the folder has no project of its own but
  its subfolders do (e.g. a .NET solution in `src/`), the error names up to
  five of them, so you can check the right one; licheck never picks one for
  you.
- `list_passed` (optional): list every passed package instead of counts per
  license.

It returns a summary like

    licheck: NEEDS REVIEW (5 packages: cargo 5)
    1 package needs a decision and 1 could not be checked; nothing passes
    without an explicit allow.

followed by the packages to look at, and the full report as structured data.
The structured report's `outcome` is one of `denied`, `incomplete`,
`needs_review`, `pass` or `no_policy`. Each package listed has its ecosystem,
name, version, source, license and the reason it is listed.

If packages are reported as not in the cache, the report says how to get
them: `cargo fetch --locked` downloads crates for every platform (Cargo
skips the ones your machine doesn't need), `dotnet restore` fills the
NuGet packages folder (for `packages.config` projects, `nuget restore` or
`msbuild -t:restore -p:RestorePackagesConfig=true`), and `npm ci` fills
`node_modules`. licheck itself never downloads anything.

After upgrading or rebuilding licheck, restart the client so it starts the
new binary. A
conversation that was already open may keep the old tool description; start
a new one to see the current one.

## Policy file

`licheck.toml` in the project folder:

    [licenses]
    allow = ["MIT", "Apache-2.0", "BSD-3-Clause"]
    deny = ["AGPL-3.0-only"]

    [[exception]]
    ecosystem = "cargo"        # or "nuget", "npm"
    name = "ring"
    version = "0.17.8"
    reason = "License text reviewed by hand on 2026-12-01"

    [[exception]]
    ecosystem = "cargo"
    name = "acme-auth"
    version = "2.1.0"
    source = "sparse+https://crates.acme.example/index/"
    reason = "Our own internal crate"

    [npm]
    platforms = ["darwin-arm64", "linux-x64"]   # where the project runs

- Licenses are SPDX ids in their official spelling. A misspelled or unknown
  id is an error, not a silent mismatch.
- `OR` passes if any choice is allowed; `AND` needs every part allowed.
- An exception accepts one package at one exact version, with the reason on
  record. When the package is upgraded, it comes back to review.
- `source` pins an exception to where the package comes from, as the report
  shows it. Pin your private packages: otherwise a same-named package from a
  public registry would pass on their exception. The report names a
  package's source whenever it isn't crates.io, nuget.org or npmjs.org.
- `[npm] platforms` lists where the project runs, in Node's names: `os-cpu`
  or `os-cpu-libc`, such as `win32-x64` or `linux-x64-musl`. npm packages
  built only for other platforms are then listed as not used on your
  platforms and don't block a pass. A package for a listed platform that
  isn't installed on this machine still needs checking: run the check on
  that platform too, for example in CI. Without the setting, every package
  for another platform blocks a pass.

`check_licenses` reads `licheck.toml` from the folder you check. An invalid
file is reported as an error, never ignored.

## Try the readers on their own

    cargo run --example read_deps -- /path/to/a/project

This runs every reader that recognizes the folder, without a policy, and
prints one line per dependency to stderr: what the package declares, and what
licheck makes of it, e.g.

    cargo fx-slash 1.0.0  declared: MIT/Apache-2.0  ->  SPDX: MIT OR Apache-2.0
      (`/` read as OR)

It reads the same local data as the server (`CARGO_HOME` or `~/.cargo`,
`NUGET_PACKAGES` or `~/.nuget/packages`, the project's `node_modules`) and
makes no network calls. Expect some "not in cache" lines until you run
`cargo fetch --locked`, `dotnet restore` or `npm ci`; see [Use it](#use-it).

## Development

    cargo test

Tests use hand-made fixtures under `tests/fixtures/`, never your real package
caches.

licheck checks its own dependencies too: its [`licheck.toml`](licheck.toml)
allows exactly the licenses they use today, and CI runs

    cargo run --example check_project -- .

which prints the full report and fails unless every package passes.

After changing dependencies, regenerate the licenses of the crates built
into the release binaries, which the release archives include:

    cargo run --example third_party_licenses

It writes [`THIRD-PARTY-LICENSES.txt`](THIRD-PARTY-LICENSES.txt), and fails if
a crate ships no license file. CI runs it with `--check` and fails if the
committed file is out of date.

## Disclaimer

licheck reports license information. It is not legal advice.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option. The binaries also contain other
open-source crates under their own licenses; see
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).
