# licheck

An MCP server that checks the licenses of your project's dependencies, offline.

licheck reads license data from the package caches already on your machine
(`~/.cargo/registry`, and later `~/.nuget/packages`), so your code and
dependency list never leave it. It ships as a single binary with no Node or
Python runtime.

## Status

Early, and not yet usable as a license checker: the MCP server still only has
a `hello` tool that proves the wiring works.

What exists so far is the **Cargo reader** (library code, not yet exposed as
an MCP tool). It reads `Cargo.lock` and the local Cargo cache, and reports
what each dependency declares about its license:

- a license expression, as written (e.g. `MIT OR Apache-2.0`)
- a license file only
- missing: no license information
- not in cache: locked, but never downloaded
- local path, not checked: a path dependency outside the workspace
- unreadable, with the reason (e.g. a corrupt `Cargo.toml`, or two cached
  copies that disagree)

It handles registry dependencies (crates.io and private registries) and git
dependencies. The workspace's own packages are left out.

Next: a NuGet reader, shared license normalization (SPDX), policy and a
report, then an MCP tool that runs it all. npm after that.

A guiding rule: an unknown or guessed license is never passed silently. When
licheck can't tell, it says so.

## Build

    cargo build --release

The binary ends up in `target/release/licheck`.

## Try the Cargo reader

    cargo run --example read_cargo -- /path/to/a/rust/project

It reads the Cargo cache in `CARGO_HOME` (or `~/.cargo`), makes no network
calls, and prints one line per dependency to stderr.

Expect some "not in cache" lines: `Cargo.lock` lists dependencies for every
platform, but Cargo only downloads the ones your machine needs.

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
