# licheck: notes for AI assistants

## What this is
An MCP server (Rust, `rmcp` SDK, stdio transport) that reports dependency
licenses offline by reading local package caches.

## Rules
- stdout is reserved for MCP protocol messages. Log to stderr only
  (`eprintln!`), never `println!`.
- No network calls for license lookups. Read local caches only.
- Output is license information, never legal advice.

## CI
CI (`.github/workflows/ci.yml`) runs only when started by hand, to save
GitHub Actions minutes. Never start it without asking first: no
`gh workflow run`, and no workflow change that would trigger it on its own.

Running it is still vital, so suggest it whenever it matters. It is the only
place licheck is built and tested on Windows and Linux. Path handling,
environment variables (`USERPROFILE`, `CARGO_HOME`, `NUGET_PACKAGES`) and
file layouts differ there, and a Mac-only test run can pass while Windows
fails: the first CI run found exactly that. NuGet users are mostly on
Windows, so a Windows bug hits the target users first.

When asking, say why this change needs it (e.g. it touches paths, readers
or environment handling) and which platforms to run (`all`, `windows`,
`macos` or `linux`; Windows alone is often enough after a change tested on
the Mac). Docs-only changes don't need it.

## Release
`.github/workflows/release.yml` builds the binaries for one pushed tag and
creates a draft GitHub Release. Like CI, it runs only when started by hand:
never push a tag or run it (`gh workflow run release.yml`) without asking.
Before a release: CI green on all platforms on that commit (CI also checks
THIRD-PARTY-LICENSES.txt is up to date), a CHANGELOG.md section for the
version, the version in Cargo.toml matching the tag, and the version in
README.md's Status section. The
user reviews the draft and publishes it; never publish it for them.

## Architecture
- A shared core with an ecosystem "reader" per package manager
  (`src/readers/`): Cargo (Cargo.lock + ~/.cargo/registry), NuGet
  (packages.lock.json or project.assets.json + ~/.nuget/packages), npm
  (package-lock.json, pnpm-lock.yaml or yarn.lock + the project's
  node_modules; Yarn 1 also its cache).
- Licenses normalized to SPDX expressions (`src/license.rs`), judged against
  the project's `licheck.toml` (`src/policy.rs`), and combined into one
  report (`src/check.rs`).
- One MCP tool, `check_licenses` (`src/main.rs`).
- Tests use hand-made fixtures under `tests/fixtures/`, never real caches.

## Commands
- Build: `cargo build --release`
- Lint: `cargo clippy`
- Format: `cargo fmt`
- Test: `cargo test`
- After changing dependencies: `cargo run --example third_party_licenses`
  (rewrites THIRD-PARTY-LICENSES.txt for the release archives)
