# licheck: notes for AI assistants

## What this is
An MCP server (Rust, `rmcp` SDK, stdio transport) that reports dependency
licences offline by reading local package caches.

## Rules
- stdout is reserved for MCP protocol messages. Log to stderr only
  (`eprintln!`), never `println!`.
- No network calls for licence lookups. Read local caches only.
- Output is licence information, never legal advice.

## Architecture (planned)
- A shared core with an ecosystem "reader" per package manager.
- v1 readers: Cargo (Cargo.lock + ~/.cargo/registry), NuGet
  (lock/project files + ~/.nuget/packages). npm later.
- Licences normalised to SPDX expressions.

## Commands
- Build: `cargo build --release`
- Lint: `cargo clippy`
- Format: `cargo fmt`
