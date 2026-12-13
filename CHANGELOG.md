# Changelog

What changed in each licheck release. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versions follow
[Semantic Versioning](https://semver.org/); before 1.0, a minor version may
change the `licheck.toml` format or the report's structured output, and the
notes will say how.

## [0.2.0] - 2026-12-13

Reads pnpm and Yarn projects, and the release archives now include the
licenses of the crates built into licheck. The `licheck.toml` format and the
report's structured output are unchanged.

### Added

- **pnpm:** reads `pnpm-lock.yaml` (lockfile format 9.0, from pnpm 9 to 12)
  and the installed packages in `node_modules`, in pnpm's own layout or the
  hoisted one. Packages are reported as npm packages, so npm exceptions and
  `[npm] platforms` apply. A package needed only by builds for one other
  platform (such as a WebAssembly build's runtime) gets their platform. pnpm
  8 and older lockfiles, and pnpm 13's new format, are reported as not
  supported yet.
- **Yarn:** reads `yarn.lock` and the installed packages in `node_modules`.
  Yarn 2 to 4 projects are read with `nodeLinker: node-modules` (or `pnpm`);
  Plug'n'Play installs and Yarn 6's new lockfile format are reported as not
  supported yet. For Yarn 1, packages that aren't installed, such as builds
  for other platforms, are read from Yarn's cache when it holds the exact
  tarball the lockfile names. `registry.yarnpkg.com` counts as the public npm
  registry.
- A folder with lockfiles of two package managers (npm, pnpm or Yarn) is an
  error, and a workspace package without its own lockfile points to the
  workspace's.
- Release archives include `THIRD-PARTY-LICENSES.txt`, with the license
  texts of the Rust crates built into licheck. The 0.1.0 archives lacked it.

### Changed

- licheck now depends on `serde-saphyr` to read YAML. Its dependency
  `encoding_rs` adds BSD-3-Clause (for WHATWG-derived data) to licheck's
  own dependency licenses.

## [0.1.0] - 2026-12-13

The first release: an MCP server with one tool, `check_licenses`, that checks
the licenses of a project's dependencies against your team's policy, offline.
Binaries for Windows x64, macOS (Apple silicon and Intel) and Linux x64
(glibc).

### Added

- **Cargo:** reads `Cargo.lock` and the local Cargo cache, for registry
  (crates.io and private registries) and git dependencies.
- **NuGet:** reads `packages.lock.json`, `project.assets.json` (including the
  `UseArtifactsOutput` layout) or a legacy `packages.config`, for a project
  or a whole solution, with every target framework and runtime. Each project
  is read on its own; old-style projects that use no packages are skipped and
  named in a note.
- **npm:** reads `package-lock.json` or `npm-shrinkwrap.json` (lockfile
  version 2 or 3) and the installed packages in `node_modules`. Optional
  packages built for other platforms are reported apart.
- **License text** is normalized to SPDX expressions where that can be done
  exactly, and never guessed.
- **Policy** in `licheck.toml`: allow and deny lists, package exceptions pinned
  to a version (and optionally a source), and `[npm] platforms` for where the
  project runs.
- **Report:** one outcome (pass, denied, incomplete, needs review, or no
  policy), packages grouped by what to do next, hints on how to download
  what's missing, and the full report as structured data.
- When a folder has no project of its own, the error names projects found in
  its subfolders.

### Known limitations

- pnpm and Yarn lockfiles, and npm 6 lockfiles, are reported as not supported
  yet.
- What a `packages.config` restore leaves on disk on Windows hasn't been
  verified on a real machine; packages that are only in a solution's
  `packages/` folder show as not in cache.
- The binaries aren't code-signed yet, so macOS and Windows warn before the
  first run. The README says how to check a download and get past the
  warning.
- licheck reports license information. It is not legal advice.

[0.2.0]: https://github.com/nicunorea/licheck/releases/tag/v0.2.0
[0.1.0]: https://github.com/nicunorea/licheck/releases/tag/v0.1.0
