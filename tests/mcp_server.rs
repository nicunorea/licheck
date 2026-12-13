//! Tests the MCP server end to end: starts the licheck binary, speaks MCP
//! over stdin and stdout, and checks the replies. CARGO_HOME and
//! NUGET_PACKAGES point at the fixture caches, never the real ones.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// A running server with an initialized MCP session.
struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Server {
    fn start() -> Server {
        Server::start_with_cargo_home(fixtures().join("cargo/home").as_os_str())
    }

    fn start_with_cargo_home(cargo_home: &OsStr) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_licheck"))
            .env("CARGO_HOME", cargo_home)
            .env("NUGET_PACKAGES", fixtures().join("nuget/packages"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the licheck binary should start");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut server = Server {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        server.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "licheck-test", "version": "0" }
            }),
        );
        server.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").expect("write to the server");
        self.stdin.flush().expect("flush");
    }

    /// Sends a request and returns its `result`.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            let read = self
                .stdout
                .read_line(&mut line)
                .expect("read from the server");
            assert!(read > 0, "the server closed stdout");
            let message: Value = serde_json::from_str(&line).expect("each line is JSON");
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }

    fn call(&mut self, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": "check_licenses", "arguments": arguments }),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text_of(result: &Value) -> &str {
    result["content"][0]["text"].as_str().expect("a text block")
}

#[test]
fn only_check_licenses_is_offered_and_it_is_read_only() {
    let mut server = Server::start();
    let tools = server.request("tools/list", json!({}));
    let tools = tools["tools"].as_array().expect("a tool list");
    assert_eq!(tools.len(), 1, "{tools:?}");
    let tool = &tools[0];
    assert_eq!(tool["name"], "check_licenses");
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    assert_eq!(tool["inputSchema"]["required"], json!(["path"]));
    assert!(tool["outputSchema"]["properties"]["outcome"].is_object());
    let description = tool["description"].as_str().expect("a description");
    assert!(description.contains("offline") && description.contains("not legal advice"));
}

#[test]
fn schema_descriptions_have_no_wrapped_lines() {
    let mut server = Server::start();
    let tools = server.request("tools/list", json!({}));
    let mut descriptions = Vec::new();
    collect_descriptions(&tools["tools"][0], &mut descriptions);
    assert!(descriptions.len() > 20, "{descriptions:?}");
    for description in descriptions {
        // A blank line between paragraphs is fine; a single line break is
        // a doc comment's wrapping.
        assert!(
            !description.replace("\n\n", "").contains('\n'),
            "{description:?}"
        );
    }
}

fn collect_descriptions<'a>(value: &'a Value, found: &mut Vec<&'a str>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                match child {
                    Value::String(text) if key == "description" => found.push(text),
                    _ => collect_descriptions(child, found),
                }
            }
        }
        Value::Array(items) => items
            .iter()
            .for_each(|item| collect_descriptions(item, found)),
        _ => {}
    }
}

#[test]
fn a_check_returns_text_and_structured_report() {
    let mut server = Server::start();
    let path = fixtures().join("check/review");
    let result = server.call(json!({ "path": path }));
    assert_eq!(result["isError"], false);
    assert!(text_of(&result).starts_with("licheck: NEEDS REVIEW"));
    let report = &result["structuredContent"];
    assert_eq!(report["outcome"], "needs_review");
    // The explanation is in the structured report too, for clients that
    // show the model only that.
    assert!(
        report["summary"]
            .as_str()
            .expect("a summary")
            .contains("needs a decision")
    );
    assert_eq!(report["could_not_check"][0]["name"], "fx-not-cached");
    assert_eq!(
        report["disclaimer"],
        "License information, not legal advice."
    );
    assert!(report["passed"]["packages"].is_null());
}

#[test]
fn list_passed_lists_every_passed_package() {
    let mut server = Server::start();
    let path = fixtures().join("check/pass");
    let result = server.call(json!({ "path": path, "list_passed": true }));
    assert_eq!(result["structuredContent"]["outcome"], "pass");
    let packages = result["structuredContent"]["passed"]["packages"]
        .as_array()
        .expect("listed");
    assert_eq!(packages.len(), 2);
}

#[test]
fn problems_come_back_as_tool_errors_with_a_message() {
    let mut server = Server::start();
    for (arguments, expected) in [
        (json!({ "path": "relative/folder" }), "not an absolute path"),
        (
            json!({ "path": fixtures().join("check/does-not-exist") }),
            "is not a folder",
        ),
        (
            json!({ "path": fixtures().join("check/unsupported") }),
            "no supported project found",
        ),
        (
            json!({ "path": fixtures().join("check/bad-policy") }),
            "spelled \"MIT\"",
        ),
    ] {
        let result = server.call(arguments.clone());
        assert_eq!(result["isError"], true, "{arguments}");
        assert!(
            text_of(&result).contains(expected),
            "{arguments}: {}",
            text_of(&result)
        );
    }
}

#[test]
fn a_relative_cargo_home_is_a_tool_error_naming_it() {
    let mut server = Server::start_with_cargo_home(OsStr::new("relative/cargo"));
    let result = server.call(json!({ "path": fixtures().join("check/pass") }));
    assert_eq!(result["isError"], true);
    let text = text_of(&result);
    assert!(
        text.contains("CARGO_HOME is a relative path (relative/cargo)"),
        "{text}"
    );
}
