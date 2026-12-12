# licheck: notes for AI assistants

## What this is
An MCP server (Rust, `rmcp` SDK, stdio transport) that reports dependency
licenses offline by reading local package caches.

## Rules
- stdout is reserved for MCP protocol messages. Log to stderr only
  (`eprintln!`), never `println!`.
- No network calls for license lookups. Read local caches only.
- Output is license information, never legal advice.

## Architecture
- A shared core with an ecosystem "reader" per package manager
  (`src/readers/`): Cargo (Cargo.lock + ~/.cargo/registry), NuGet
  (packages.lock.json or project.assets.json + ~/.nuget/packages), npm
  (package-lock.json + the project's node_modules).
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
