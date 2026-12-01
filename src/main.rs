//! licheck: an MCP server that checks dependency licenses locally.
//! Hello-world stage: one tool that proves the full loop works.

use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::Deserialize;

/// The input the `hello` tool accepts.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct HelloRequest {
    /// Who to greet.
    pub name: String,
}

/// The server itself. It holds a router that knows which tools exist.
#[derive(Debug, Clone)]
pub struct Licheck {
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Licheck {
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }

    /// Say hello. Used to check that the server is wired up correctly.
    #[tool(name = "hello")]
    async fn hello(&self, Parameters(HelloRequest { name }): Parameters<HelloRequest>) -> String {
        format!(
            "Hello, {name}! licheck v{} is running.",
            env!("CARGO_PKG_VERSION")
        )
    }
}

impl Default for Licheck {
    fn default() -> Self {
        Self::new()
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Licheck {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("licheck", env!("CARGO_PKG_VERSION")))
            .with_instructions("Checks the licenses of a project's dependencies, offline.")
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // stdout carries the MCP protocol, so messages for humans go to stderr.
    eprintln!("licheck v{} starting on stdio", env!("CARGO_PKG_VERSION"));
    let service = Licheck::new().serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
