//! licheck: an MCP server that checks dependency licenses locally.
//!
//! One tool, `check_licenses`, runs a full check of a project folder and
//! returns the report as a text summary and as structured data.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use licheck::check::{CheckOptions, Report, check};
use licheck::readers::EcosystemReader;
use licheck::readers::cargo::CargoReader;
use licheck::readers::npm::NpmReader;
use licheck::readers::nuget::NuGetReader;
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::{common::schema_for_output, router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ContentBlock, Implementation, JsonObject, ServerCapabilities, ServerConfig,
    },
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

/// The report's output schema. Its descriptions come from doc comments,
/// which are wrapped at 80 columns; clients show those line breaks as they
/// are, so each description is joined into one line per paragraph.
fn report_schema() -> Arc<JsonObject> {
    let mut schema = (*schema_for_output::<Report>()).clone();
    schema.values_mut().for_each(join_description_lines);
    Arc::new(schema)
}

/// Joins the lines of every `description` string in a schema, keeping
/// blank lines between paragraphs.
fn join_description_lines(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                match child {
                    Value::String(text) if key == "description" => {
                        *text = text
                            .split("\n\n")
                            .map(|paragraph| paragraph.split('\n').collect::<Vec<_>>().join(" "))
                            .collect::<Vec<_>>()
                            .join("\n\n");
                    }
                    _ => join_description_lines(child),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(join_description_lines),
        _ => {}
    }
}

/// The input the `check_licenses` tool accepts.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct CheckRequest {
    /// The project folder. The description is one string so clients don't
    /// show the doc comment's line breaks.
    #[schemars(
        description = "Absolute path of the project folder: a Cargo project or \
                       workspace, a folder with a .NET solution or project file, or an \
                       npm, pnpm or Yarn project with package-lock.json, pnpm-lock.yaml or \
                       yarn.lock."
    )]
    pub path: String,
    /// Also list every passed package, not only counts per license.
    #[serde(default)]
    pub list_passed: bool,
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

    /// The one tool. Its description is one string, not this doc comment,
    /// so clients don't show the comment's line breaks.
    #[tool(
        name = "check_licenses",
        description = "Checks the licenses of a project's dependencies against the \
                       project's licheck.toml policy, offline: it reads the lockfiles \
                       and the local package caches, and never uses the network. \
                       Supports Cargo, NuGet, npm, pnpm and Yarn. Give an absolute folder path. The \
                       result is license information, not legal advice.",
        output_schema = report_schema(),
        annotations(
            title = "Check dependency licenses",
            read_only_hint = true,
            open_world_hint = false
        )
    )]
    async fn check_licenses(
        &self,
        Parameters(request): Parameters<CheckRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let path = PathBuf::from(&request.path);
        if !path.is_absolute() {
            return Ok(tool_error(format!(
                "{:?} is not an absolute path. Give the full path of the project folder.",
                request.path
            )));
        }
        if !path.is_dir() {
            return Ok(tool_error(format!("{} is not a folder.", path.display())));
        }
        let options = CheckOptions {
            list_passed: request.list_passed,
        };
        // The check reads files with blocking calls, so it runs on a thread
        // meant for that, not on the async runtime's threads.
        let result = tokio::task::spawn_blocking(move || run_check(&path, options))
            .await
            .map_err(|error| {
                ErrorData::internal_error(format!("the check failed: {error}"), None)
            })?;
        let report = match result {
            Ok(report) => report,
            Err(message) => return Ok(tool_error(message)),
        };
        let structured = serde_json::to_value(&report).map_err(|error| {
            ErrorData::internal_error(format!("could not serialize the report: {error}"), None)
        })?;
        let mut tool_result = CallToolResult::success(vec![ContentBlock::text(report.to_text())]);
        tool_result.structured_content = Some(structured);
        Ok(tool_result)
    }
}

/// Builds the readers for this call and runs the check. The readers are
/// built per call, so a cache folder that can't be found (no home folder,
/// or a relative CARGO_HOME or NUGET_PACKAGES) is a clear tool error rather
/// than a server that won't start.
fn run_check(project: &Path, options: CheckOptions) -> Result<Report, String> {
    let cargo_home = CargoReader::default_cargo_home()?;
    let nuget_root = NuGetReader::default_packages_root()?;
    let readers: Vec<Box<dyn EcosystemReader>> = vec![
        Box::new(CargoReader::new(cargo_home)),
        Box::new(NuGetReader::new(nuget_root)),
        Box::new(NpmReader::new().with_yarn_cache(NpmReader::default_yarn_cache())),
    ];
    check(project, &readers, options).map_err(|error| error.to_string())
}

/// A tool result the client shows as an error, with the message for the user.
fn tool_error(message: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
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
