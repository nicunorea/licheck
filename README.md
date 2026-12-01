# licheck

An MCP server that checks the licenses of your project's dependencies, offline.

licheck reads license data from the package caches already on your machine
(`~/.cargo/registry`, `~/.nuget/packages`), so your code and dependency list
never leave it. It ships as a single binary with no Node or Python runtime.

**Status:** early. Right now it only has a `hello` tool that proves the MCP
wiring works. Cargo and NuGet support are next, npm after that.

## Build

    cargo build --release

The binary ends up in `target/release/licheck`.

## Use with Claude Desktop

Add this to `claude_desktop_config.json` (quit the app first), using your own path:

    "mcpServers": {
      "licheck": { "command": "/path/to/licheck/target/release/licheck" }
    }

## Disclaimer

licheck reports license information. It is not legal advice.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
