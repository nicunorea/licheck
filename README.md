# licheck

An MCP server that checks the licenses of your project's dependencies, offline.

licheck reads license data from the package caches already on your machine
(`~/.cargo/registry`, `~/.nuget/packages`), so your code and dependency list
never leave it. It ships as a single binary with no Node or Python runtime.

## Status

Early, and not yet usable as a license checker: the MCP server still only has
a `hello` tool that proves the wiring works.

What exists so far are two **readers** (library code, not yet exposed as an
MCP tool). Each reads a project's exact dependency list and the local package
cache, and reports what each dependency declares about its license:

- a license expression, as written (e.g. `MIT OR Apache-2.0`)
- a license file only
- a license URL only (older NuGet packages)
- missing: no license information
- not in cache: locked, but never downloaded
- local path, not checked: a path dependency outside the workspace (Cargo)
- unreadable, with the reason (e.g. a corrupt manifest, or two cached copies
  that disagree)

**Cargo:** reads `Cargo.lock` and the Cargo cache. It handles registry
dependencies (crates.io and private registries) and git dependencies. The
workspace's own packages are left out.

**NuGet:** point it at a solution or project folder. For each project it reads
`packages.lock.json`, or else `obj/project.assets.json` from the last
`dotnet restore`, and looks packages up in the NuGet packages folder. Every
target framework and runtime is included, and the solution's own projects are
left out. Legacy `packages.config` projects are not supported yet; licheck
reports them instead of skipping them.

**License text:** what a package declares is turned into an SPDX expression
where that can be done exactly. Letter case is corrected (`mit` becomes
`MIT`) and `/` becomes `OR` (`MIT/Apache-2.0` becomes `MIT OR Apache-2.0`),
both noted in the result. Deprecated ids such as `GPL-2.0` are kept as
written and flagged. Text that only resembles a license, such as
`Apache 2.0` or `BSD`, is reported as not SPDX rather than guessed.

Next: policy and a report, then an MCP tool that runs it all. npm after
that.

A guiding rule: an unknown or guessed license is never passed silently. When
licheck can't tell, it says so.

## Build

    cargo build --release

The binary ends up in `target/release/licheck`.

## Try the readers

    cargo run --example read_cargo -- /path/to/a/rust/project
    cargo run --example read_nuget -- /path/to/a/dotnet/solution

They read the local caches (`CARGO_HOME` or `~/.cargo`; `NUGET_PACKAGES` or
`~/.nuget/packages`), make no network calls, and print one line per
dependency to stderr.

Expect some "not in cache" lines: lock files list dependencies for every
platform or runtime, but only the ones your machine needs get downloaded.
If the NuGet reader says a project has no lock file, run `dotnet restore`
in it first.

## Use with Claude Desktop

Add this to `claude_desktop_config.json` (quit the app first), using your own path:

    "mcpServers": {
      "licheck": { "command": "/path/to/licheck/target/release/licheck" }
    }

## Development

    cargo test

Tests use hand-made fixtures under `tests/fixtures/`, never your real package
caches.

## Disclaimer

licheck reports license information. It is not legal advice.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
