//! `pinax mcp` over stdio against a local fake server.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::fixture::{Fixture, check, unordered_milestones};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

/// A running `pinax mcp`, killed on drop.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    last: u64,
}

impl Server {
    fn start(fixture: &Fixture, args: &[&str], api: Option<&str>) -> Result<Self, Box<dyn Error>> {
        let mut command = fixture.command(env!("CARGO_BIN_EXE_pinax"));
        command
            .arg("mcp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(api) = api {
            command.env("PINAX_TEST_API", api);
        }
        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
            last: 0,
        })
    }

    fn send(&mut self, line: &str) -> TestResult {
        let stdin = self.stdin.as_mut().ok_or("stdin closed")?;
        writeln!(stdin, "{line}")?;
        Ok(stdin.flush()?)
    }

    fn receive(&mut self) -> Result<Value, Box<dyn Error>> {
        let mut line = String::new();
        self.stdout.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }

    fn request(&mut self, method: &str, params: &Value) -> Result<Value, Box<dyn Error>> {
        self.last += 1;
        let id = self.last;
        self.send(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string(),
        )?;
        let response = self.receive()?;
        assert_eq!(response["id"], id, "{response}");
        Ok(response)
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, Box<dyn Error>> {
        let response = self.request(
            "tools/call",
            &json!({ "name": name, "arguments": arguments }),
        )?;
        Ok(response["result"].clone())
    }

    /// Closes stdin and returns how long the process took to end.
    fn close(&mut self) -> Result<Duration, Box<dyn Error>> {
        let closed = Instant::now();
        drop(self.stdin.take());
        while closed.elapsed() < Duration::from_secs(5) {
            if let Some(status) = self.child.try_wait()? {
                assert_eq!(status.code(), Some(0));
                return Ok(closed.elapsed());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err("pinax mcp did not end".into())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const REPOSITORY: [&str; 2] = ["--repo", "o/r"];

/// What `show` and `tree` answer for the pull request 12 of the fixture.
const PULL_REQUEST_12: &str = "#12 is a pull request, not an issue: see `pinax prs --state all`";

#[test]
fn each_tool_answers_from_the_store_with_as_of_and_writes_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let initialized = server.request(
        "initialize",
        &json!({ "protocolVersion": "2025-06-18", "capabilities": {},
                 "clientInfo": { "name": "test", "version": "1" } }),
    )?;
    assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(initialized["result"]["serverInfo"]["name"], "pinax");
    server.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let names: Vec<_> = tools.iter().map(|tool| tool["name"].clone()).collect();
    assert_eq!(
        names,
        [
            "ready",
            "blocked",
            "show",
            "tree",
            "milestone",
            "refresh",
            "status",
            "list",
            "graph",
            "search",
            "prs",
            "pr"
        ]
    );

    let mut answers = Vec::new();
    for tool in tools {
        let name = tool["name"].as_str().ok_or("no name")?;
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{name}");
        let arguments = match name {
            "show" => json!({ "nr": 2 }),
            "tree" => json!({ "nr": 1 }),
            "milestone" => json!({ "title": "M1" }),
            "refresh" => json!({ "full": true }),
            "search" => json!({ "query": "comment" }),
            "pr" => json!({ "nr": 10 }),
            _ => json!({}),
        };
        let result = server.call(name, &arguments)?;
        assert_eq!(result["isError"], Value::Null, "{name}: {result}");
        let answer = result["structuredContent"].clone();
        check(&answer, &tool["outputSchema"])?;
        assert!(answer["as_of"].is_string(), "{name}: {answer}");
        let text = result["content"][0]["text"].as_str().ok_or("no text")?;
        assert_eq!(serde_json::from_str::<Value>(text)?, answer, "{name}");
        answers.push(answer);
    }
    assert_eq!(answers[0]["result"][0]["number"], 2);
    assert_eq!(answers[1]["result"][0]["issue"]["number"], 3);
    assert_eq!(
        answers[2]["result"]["body"],
        "body 2\nsecond\u{1b}[31m line"
    );
    assert_eq!(answers[2]["result"]["comments"][0]["body"], "comment 11");
    let todo = json!([{ "owner": "o", "number": 17, "status": "Todo" }]);
    assert_eq!(answers[2]["result"]["project_items"], todo);
    assert_eq!(answers[7]["result"][0]["project_items"], todo);
    assert_eq!(answers[3]["result"]["sub_issues"][1]["issue"], "o/r#3");
    assert_eq!(answers[4]["result"]["title"], "M001 first");
    assert_eq!(answers[5]["outcome"], "full");
    assert_eq!(answers[6]["repository"], "github.com/o/r");
    assert_eq!(answers[7]["result"][0]["number"], 4);
    assert_eq!(answers[8]["result"]["nodes"][1]["number"], 3);
    assert_eq!(answers[9]["result"][0]["number"], 2);
    assert_eq!(answers[10]["result"][0]["number"], 10);
    assert_eq!(answers[11]["result"]["number"], 10);

    assert_ne!(fixture.requests(), Vec::<String>::new());
    assert_eq!(fixture.writes(), Vec::<String>::new());
    Ok(())
}

#[test]
fn milestone_lists_by_title_and_takes_its_state_argument() -> TestResult {
    let fixture = Fixture::new()?;
    unordered_milestones(&fixture)?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "milestone")
        .ok_or("no milestone")?;
    assert_eq!(
        tool["inputSchema"]["properties"]["state"]["enum"],
        json!(["open", "closed", "all"])
    );

    let titles = |result: &Value| -> Vec<String> {
        result["structuredContent"]["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|milestone| Some(milestone["title"].as_str()?.to_owned()))
            .collect()
    };
    let all = ["M001 first", "M001.1 inserted", "M002 second", "Backlog"];
    let open = ["M001 first", "M002 second", "Backlog"];
    for owner in [None, Some("o")] {
        for (state, expected) in [
            (None, &all[..]),
            (Some("all"), &all),
            (Some("open"), &open),
            (Some("closed"), &["M001.1 inserted"]),
        ] {
            let mut arguments = json!({});
            if let Some(owner) = owner {
                arguments["owner"] = json!(owner);
            }
            if let Some(state) = state {
                arguments["state"] = json!(state);
            }
            let answer = server.call("milestone", &arguments)?;
            assert_eq!(titles(&answer), expected, "{arguments}");
        }
    }

    for arguments in [
        json!({ "title": "M1", "state": "open" }),
        json!({ "title": "M1", "state": "all", "owner": "o" }),
        json!({ "state": "merged" }),
    ] {
        let answer = server.call("milestone", &arguments)?;
        assert_eq!(answer["isError"], true, "{arguments}");
    }
    Ok(())
}

#[test]
fn ready_takes_its_label_and_milestone_arguments() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let numbers = |result: &Value| -> Vec<u64> {
        result["structuredContent"]["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|issue| issue["number"].as_u64())
            .collect()
    };

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let ready = tools
        .iter()
        .find(|tool| tool["name"] == "ready")
        .ok_or("no ready")?;
    let properties = &ready["inputSchema"]["properties"];
    assert_eq!(properties["labeled_ready"]["type"], "boolean");
    assert_eq!(properties["milestone"]["type"], "string");
    assert_eq!(properties["unassigned"]["type"], "boolean");
    assert_eq!(ready["inputSchema"]["required"], json!([]));

    assert_eq!(numbers(&server.call("ready", &json!({}))?), [2, 4]);
    assert_eq!(
        numbers(&server.call("ready", &json!({ "labeled_ready": true }))?),
        [2]
    );
    assert_eq!(
        numbers(&server.call("ready", &json!({ "milestone": "M2" }))?),
        [4]
    );
    let both = server.call(
        "ready",
        &json!({ "labeled_ready": true, "milestone": "M2" }),
    )?;
    assert_eq!(numbers(&both), Vec::<u64>::new());
    assert_eq!(both["isError"], Value::Null);

    let free = server.call("ready", &json!({ "unassigned": true }))?;
    assert_eq!(numbers(&free), Vec::<u64>::new());

    let unknown = server.call("ready", &json!({ "milestone": "M9" }))?;
    assert_eq!(unknown["isError"], true);
    let text = unknown["content"][0]["text"].as_str().ok_or("no text")?;
    assert_eq!(text, "no milestone \"M9\"");
    Ok(())
}

#[test]
fn ready_takes_its_sort_argument() -> TestResult {
    let fixture = Fixture::new()?;
    // Issue 4 blocks 3.
    std::fs::write(
        fixture.root.join("changed.json"),
        json!({ "3": { "blockedBy": [4] } }).to_string(),
    )?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let ready = tools
        .iter()
        .find(|tool| tool["name"] == "ready")
        .ok_or("no ready")?;
    assert_eq!(
        ready["inputSchema"]["properties"]["sort"],
        json!({
            "type": "string",
            "enum": ["number", "unblocks"],
            "description": "number (default), or unblocks: what most open issues wait for first",
        })
    );

    let schema: Value = serde_json::from_str(include_str!("../../../../schema/ready.schema.json"))?;
    let unblocks = |result: &Value| -> Vec<(Option<u64>, Option<u64>)> {
        result["structuredContent"]["result"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|issue| (issue["number"].as_u64(), issue["unblocks"].as_u64()))
            .collect()
    };
    for arguments in [
        json!({ "sort": "unblocks" }),
        json!({ "sort": "unblocks", "owner": "o" }),
    ] {
        let sorted = server.call("ready", &arguments)?;
        assert_eq!(
            unblocks(&sorted),
            [(Some(4), Some(1)), (Some(2), Some(0))],
            "{arguments}"
        );
        check(&sorted["structuredContent"], &schema)?;
    }
    assert_eq!(
        unblocks(&server.call("ready", &json!({ "sort": "number" }))?),
        [(Some(2), None), (Some(4), None)]
    );

    let unknown = server.call("ready", &json!({ "sort": "size" }))?;
    assert_eq!(unknown["isError"], true);
    Ok(())
}

#[test]
fn ready_follows_the_settings_as_they_are_at_the_call() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let mut ready = |settings: &str, arguments: Value| -> Result<Value, Box<dyn Error>> {
        std::fs::create_dir_all(fixture.root.join("pinax"))?;
        std::fs::write(fixture.root.join("pinax/config.toml"), settings)?;
        server.call("ready", &arguments)
    };
    let numbers = |result: &Value| -> Vec<u64> {
        result["structuredContent"]["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|issue| issue["number"].as_u64())
            .collect()
    };

    assert_eq!(numbers(&ready("", json!({}))?), [2, 4]);
    let features = "ready-kinds = [\"feature\"]\n";
    assert_eq!(numbers(&ready(features, json!({}))?), [1]);
    assert_eq!(numbers(&ready(features, json!({ "owner": "o" }))?), [1]);
    // Issue 4 alone lacks the label `ready`.
    let held = "hold-labels = [\"READ*\"]\n";
    assert_eq!(numbers(&ready(held, json!({}))?), [4]);

    let wrong = ready("hold-labels = 5\n", json!({}))?;
    assert_eq!(wrong["isError"], true);
    let text = wrong["content"][0]["text"].as_str().ok_or("no text")?;
    assert!(text.contains("hold-labels"), "{text}");
    Ok(())
}

#[test]
fn list_answers_as_the_command_with_its_state_and_limit_arguments() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let list = tools
        .iter()
        .find(|tool| tool["name"] == "list")
        .ok_or("no list")?;
    let properties = &list["inputSchema"]["properties"];
    assert_eq!(
        properties["state"]["enum"],
        json!(["open", "closed", "all"])
    );
    assert_eq!(properties["limit"]["type"], "integer");
    assert_eq!(list["inputSchema"]["required"], json!([]));

    for (arguments, options) in [
        (json!({}), &[][..]),
        (json!({ "state": "closed" }), &["--state", "closed"]),
        (json!({ "state": "all" }), &["--state", "all"]),
        (json!({ "limit": 2 }), &["--limit", "2"]),
        (
            json!({ "state": "all", "limit": 1 }),
            &["--state", "all", "--limit", "1"],
        ),
    ] {
        let result = server.call("list", &arguments)?;
        check(&result["structuredContent"], &list["outputSchema"])?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(["list", "--repo", "o/r", "--json"])
            .args(options)
            .output()?;
        assert_eq!(
            result["structuredContent"],
            serde_json::from_slice::<Value>(&out.stdout)?,
            "{arguments}"
        );
    }

    for arguments in [json!({ "state": "x" }), json!({ "limit": -1 })] {
        let result = server.call("list", &arguments)?;
        assert_eq!(result["isError"], true, "{arguments}");
    }
    Ok(())
}

#[test]
fn list_answers_as_the_command_with_each_filter_argument() -> TestResult {
    let fixture = Fixture::new()?;
    let changed = json!({
        "3": { "labels": ["cli", "ready"], "assignees": ["Octocat"] },
        "4": { "updatedAt": "2026-12-01T12:00:00Z" },
    });
    std::fs::write(fixture.root.join("changed.json"), changed.to_string())?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let list = tools
        .iter()
        .find(|tool| tool["name"] == "list")
        .ok_or("no list")?;
    let properties = &list["inputSchema"]["properties"];
    assert_eq!(properties["labels"]["type"], "array");
    assert_eq!(properties["labels"]["items"]["type"], "string");
    for name in ["milestone", "assignee", "updated_since"] {
        assert_eq!(properties[name]["type"], "string", "{name}");
    }
    assert_eq!(properties["parent"]["type"], "integer");

    for (arguments, options, expected) in [
        (
            json!({ "labels": ["CLI", "ready"] }),
            &["--label", "CLI", "--label", "ready"][..],
            &[3][..],
        ),
        (json!({ "milestone": "M2" }), &["--milestone", "M2"], &[4]),
        (
            json!({ "assignee": "octocat" }),
            &["--assignee", "octocat"],
            &[3],
        ),
        (json!({ "parent": 1 }), &["--parent", "1"], &[3, 2]),
        (
            json!({ "updated_since": "2026-12-01T12:00:00Z" }),
            &["--updated-since", "2026-12-01T12:00:00Z"],
            &[4],
        ),
    ] {
        let result = server.call("list", &arguments)?;
        check(&result["structuredContent"], &list["outputSchema"])?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(["list", "--repo", "o/r", "--json"])
            .args(options)
            .output()?;
        assert_eq!(
            result["structuredContent"],
            serde_json::from_slice::<Value>(&out.stdout)?,
            "{arguments}"
        );
        let numbers: Vec<u64> = result["structuredContent"]["result"]
            .as_array()
            .ok_or("no result")?
            .iter()
            .filter_map(|issue| issue["number"].as_u64())
            .collect();
        assert_eq!(numbers, expected, "{arguments}");
    }

    for (arguments, message) in [
        (json!({ "milestone": "M9" }), "no milestone \"M9\""),
        (json!({ "parent": 99 }), "no issue #99"),
        (
            json!({ "updated_since": "yesterday" }),
            "invalid updated_since",
        ),
        (json!({ "labels": "cli" }), "invalid type"),
    ] {
        let result = server.call("list", &arguments)?;
        assert_eq!(result["isError"], true, "{arguments}");
        let text = result["content"][0]["text"].as_str().ok_or("no text")?;
        assert!(text.contains(message), "{arguments}: {text}");
    }
    Ok(())
}

#[test]
fn list_takes_a_status_and_answers_as_the_command() -> TestResult {
    let fixture = Fixture::new()?;
    // Issues 4 and 5 keep the Status `Todo` of the fixture; 5 is closed.
    let item = |status: Value| {
        json!({ "project": { "number": 17, "owner": { "login": "o" } },
                "fieldValueByName": status })
    };
    fs::write(
        fixture.root.join("projects.json"),
        json!({ "1": [], "2": [item(json!({ "name": "In Progress" }))], "3": [item(Value::Null)] })
            .to_string(),
    )?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let list = tools
        .iter()
        .find(|tool| tool["name"] == "list")
        .ok_or("no list")?;
    assert_eq!(
        list["inputSchema"]["properties"]["status"]["type"],
        "string"
    );

    // The name counts in any case.
    for (status, expected) in [("in progress", &[2][..]), ("Todo", &[4]), ("Done", &[])] {
        let result = server.call("list", &json!({ "status": status }))?;
        check(&result["structuredContent"], &list["outputSchema"])?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(["list", "--repo", "o/r", "--json", "--status", status])
            .output()?;
        assert_eq!(
            result["structuredContent"],
            serde_json::from_slice::<Value>(&out.stdout)?,
            "{status}"
        );
        let numbers: Vec<u64> = result["structuredContent"]["result"]
            .as_array()
            .ok_or("no result")?
            .iter()
            .filter_map(|issue| issue["number"].as_u64())
            .collect();
        assert_eq!(numbers, expected, "{status}");
    }
    Ok(())
}

#[test]
fn graph_answers_the_nodes_and_edges_with_its_milestone_and_parent_arguments() -> TestResult {
    let fixture = Fixture::new()?;
    // Issue 4, of the milestone M2 and below no issue, waits for 2.
    fs::write(
        fixture.root.join("changed.json"),
        json!({ "3": { "blockedBy": [4] }, "4": { "blockedBy": [2] } }).to_string(),
    )?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let graph = tools
        .iter()
        .find(|tool| tool["name"] == "graph")
        .ok_or("no graph")?;
    let properties = &graph["inputSchema"]["properties"];
    assert_eq!(properties["milestone"]["type"], "string");
    assert_eq!(properties["parent"]["type"], "integer");
    assert_eq!(graph["inputSchema"]["required"], json!([]));

    let node = |number: u64, title: &str, ready: bool| json!({ "repo": null, "number": number, "title": title, "ready": ready });
    let edge = |blocker: u64, blocked: u64| json!({ "blocker": blocker, "blocked": blocked });
    let (two, three, four) = (
        node(2, "two", true),
        node(3, "three", false),
        node(4, "four", false),
    );
    for (arguments, expected) in [
        (
            json!({}),
            json!({ "nodes": [two, three, four], "edges": [edge(0, 2), edge(2, 1)] }),
        ),
        (
            json!({ "milestone": "M2" }),
            json!({ "nodes": [two, four], "edges": [edge(0, 1)] }),
        ),
        (
            json!({ "parent": 1 }),
            json!({ "nodes": [three, four], "edges": [edge(1, 0)] }),
        ),
        (
            json!({ "milestone": "M2", "parent": 1 }),
            json!({ "nodes": [], "edges": [] }),
        ),
    ] {
        let result = server.call("graph", &arguments)?;
        assert_eq!(result["isError"], Value::Null, "{arguments}: {result}");
        let answer = &result["structuredContent"];
        check(answer, &graph["outputSchema"])?;
        assert!(answer["as_of"].is_string(), "{arguments}");
        assert_eq!(answer["result"], expected, "{arguments}");
    }

    for (arguments, message) in [
        (json!({ "milestone": "M9" }), "no milestone \"M9\""),
        (json!({ "parent": 99 }), "no issue #99"),
        (json!({ "parent": -1 }), "invalid value"),
        (json!({ "owner": "o" }), "unknown field"),
    ] {
        let text = server.call("graph", &arguments)?;
        let text = error_of(&text)?;
        assert!(text.contains(message), "{arguments}: {text}");
    }
    Ok(())
}

#[test]
fn every_argument_of_every_tool_has_a_description() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    assert_eq!(tools.len(), EACH.len());
    for tool in tools {
        let properties = tool["inputSchema"]["properties"]
            .as_object()
            .ok_or("no properties")?;
        for (argument, property) in properties {
            assert!(
                property["description"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty()),
                "{} {argument}: {property}",
                tool["name"]
            );
        }
    }
    Ok(())
}

#[test]
fn prs_answers_as_the_command_with_its_state_and_limit_arguments() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let prs = tools
        .iter()
        .find(|tool| tool["name"] == "prs")
        .ok_or("no prs")?;
    let properties = &prs["inputSchema"]["properties"];
    assert_eq!(
        properties["state"]["enum"],
        json!(["open", "closed", "merged", "all"])
    );
    assert_eq!(properties["limit"]["type"], "integer");
    assert_eq!(properties["labels"]["items"]["type"], "string");
    assert_eq!(properties["draft"]["type"], "boolean");
    assert_eq!(properties["closes"]["type"], "integer");
    assert_eq!(prs["inputSchema"]["required"], json!([]));

    for (arguments, options) in [
        (json!({}), &[][..]),
        (json!({ "state": "closed" }), &["--state", "closed"]),
        (json!({ "state": "merged" }), &["--state", "merged"]),
        (
            json!({ "state": "all", "limit": 3 }),
            &["--state", "all", "--limit", "3"],
        ),
        (
            json!({ "state": "all", "labels": ["bug", "ready"] }),
            &["--state", "all", "--label", "bug", "--label", "ready"],
        ),
        (
            json!({ "state": "all", "base": "release/next" }),
            &["--state", "all", "--base", "release/next"],
        ),
        (json!({ "head": "feat/11-x" }), &["--head", "feat/11-x"]),
        (json!({ "author": "hubot" }), &["--author", "hubot"]),
        (json!({ "draft": false }), &["--draft=false"]),
        (json!({ "closes": 2 }), &["--closes", "2"]),
    ] {
        let result = server.call("prs", &arguments)?;
        check(&result["structuredContent"], &prs["outputSchema"])?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(["prs", "--repo", "o/r", "--json"])
            .args(options)
            .output()?;
        assert_eq!(
            result["structuredContent"],
            serde_json::from_slice::<Value>(&out.stdout)?,
            "{arguments}"
        );
    }
    let merged = server.call("prs", &json!({ "state": "merged" }))?;
    assert_eq!(merged["structuredContent"]["result"][0]["number"], 12);

    for arguments in [json!({ "state": "x" }), json!({ "limit": -1 })] {
        let result = server.call("prs", &arguments)?;
        assert_eq!(result["isError"], true, "{arguments}");
    }

    let shown = server.call("show", &json!({ "nr": 2 }))?;
    assert_eq!(
        shown["structuredContent"]["result"]["pull_requests"][0]["number"],
        10
    );
    Ok(())
}

#[test]
fn pr_answers_as_the_command_with_its_number() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let pr = tools
        .iter()
        .find(|tool| tool["name"] == "pr")
        .ok_or("no pr")?;
    assert_eq!(pr["inputSchema"]["properties"]["nr"]["type"], "integer");
    assert_eq!(pr["inputSchema"]["required"], json!(["nr"]));
    let schema: Value = serde_json::from_str(include_str!("../../../../schema/pr.schema.json"))?;

    for number in [10, 12] {
        let result = server.call("pr", &json!({ "nr": number }))?;
        check(&result["structuredContent"], &pr["outputSchema"])?;
        check(&result["structuredContent"], &schema)?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(["pr", &number.to_string(), "--repo", "o/r", "--json"])
            .output()?;
        assert_eq!(
            result["structuredContent"],
            serde_json::from_slice::<Value>(&out.stdout)?,
            "#{number}"
        );
    }
    Ok(())
}

#[test]
fn search_answers_as_the_command_with_its_query_state_and_limit_arguments() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let search = tools
        .iter()
        .find(|tool| tool["name"] == "search")
        .ok_or("no search")?;
    let properties = &search["inputSchema"]["properties"];
    assert_eq!(properties["query"]["type"], "string");
    assert_eq!(
        properties["state"]["enum"],
        json!(["open", "closed", "all"])
    );
    assert_eq!(properties["limit"]["type"], "integer");
    assert_eq!(search["inputSchema"]["required"], json!(["query"]));

    for (arguments, options) in [
        (json!({ "query": "comment" }), &["comment"][..]),
        (json!({ "query": "body" }), &["body"]),
        (
            json!({ "query": "body", "state": "closed" }),
            &["body", "--state", "closed"],
        ),
        (
            json!({ "query": "body", "state": "all", "limit": 3 }),
            &["body", "--state", "all", "--limit", "3"],
        ),
        (
            json!({ "query": "four OR fiv*", "state": "all", "fts": true }),
            &["four OR fiv*", "--state", "all", "--fts"],
        ),
    ] {
        let result = server.call("search", &arguments)?;
        check(&result["structuredContent"], &search["outputSchema"])?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(["search", "--repo", "o/r", "--json"])
            .args(options)
            .output()?;
        assert_eq!(
            result["structuredContent"],
            serde_json::from_slice::<Value>(&out.stdout)?,
            "{arguments}"
        );
        assert!(
            result["structuredContent"]["result"]
                .as_array()
                .is_some_and(|hits| !hits.is_empty()),
            "{arguments}"
        );
    }

    assert_eq!(properties["fts"]["type"], "boolean");
    // The same query: its words, then FTS5 query syntax.
    for (fts, expected) in [(false, vec![]), (true, vec![4, 5])] {
        let arguments = json!({ "query": "four OR five", "state": "all", "fts": fts });
        let result = server.call("search", &arguments)?;
        let numbers: Vec<u64> = result["structuredContent"]["result"]
            .as_array()
            .ok_or("no result")?
            .iter()
            .filter_map(|hit| hit["number"].as_u64())
            .collect();
        assert_eq!(numbers, expected, "{arguments}");
    }

    for (arguments, message) in [
        (
            json!({ "query": "\"body", "fts": true }),
            "invalid search query: ",
        ),
        (json!({ "query": "+++" }), "no word to search for"),
        (json!({}), "missing field `query`"),
        (json!({ "query": "x", "state": "x" }), "unknown variant"),
        (json!({ "query": "x", "limit": -1 }), "invalid value"),
    ] {
        let result = server.call("search", &arguments)?;
        assert_eq!(result["isError"], true, "{arguments}");
        let text = result["content"][0]["text"].as_str().ok_or("no text")?;
        assert!(text.contains(message), "{arguments}: {text}");
    }
    Ok(())
}

#[test]
fn milestone_without_a_title_lists_all_as_the_command() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "milestone")
        .ok_or("no milestone")?;
    assert_eq!(tool["inputSchema"]["required"], json!([]));

    let result = server.call("milestone", &json!({}))?;
    check(&result["structuredContent"], &tool["outputSchema"])?;
    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["milestone", "--repo", "o/r", "--json"])
        .output()?;
    assert_eq!(
        result["structuredContent"],
        serde_json::from_slice::<Value>(&out.stdout)?
    );
    Ok(())
}

#[test]
fn closing_stdin_ends_the_process_within_one_second() -> TestResult {
    let fixture = Fixture::new()?;
    let mut idle = Server::start(&fixture, &REPOSITORY, None)?;
    idle.request("ping", &json!({}))?;
    assert!(idle.close()? < Duration::from_secs(1));

    // A server that never answers keeps the call in progress.
    let silent = TcpListener::bind("127.0.0.1:0")?;
    let api = format!("http://{}", silent.local_addr()?);
    let mut busy = Server::start(&fixture, &REPOSITORY, Some(&api))?;
    busy.send(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ready"}}"#)?;
    let _request = silent.accept()?;
    assert!(busy.close()? < Duration::from_secs(1));
    Ok(())
}

#[test]
fn what_cannot_be_answered_is_an_error_and_the_server_goes_on() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    for (name, arguments, message) in [
        ("show", json!({ "nr": 99 }), "no issue #99"),
        ("tree", json!({ "nr": 99 }), "no issue #99"),
        ("show", json!({ "nr": 12 }), PULL_REQUEST_12),
        ("tree", json!({ "nr": 12 }), PULL_REQUEST_12),
        ("milestone", json!({ "title": "M9" }), "no milestone \"M9\""),
        ("show", json!({}), "missing field `nr`"),
        ("pr", json!({ "nr": 99 }), "no pull request #99"),
        (
            "pr",
            json!({ "nr": 2 }),
            "#2 is an issue, not a pull request: see `pinax show 2`",
        ),
        ("pr", json!({}), "missing field `nr`"),
        ("show", json!({ "nr": -1 }), "invalid value"),
        ("ready", json!({ "label": "x" }), "unknown field `label`"),
    ] {
        let result = server.call(name, &arguments)?;
        assert_eq!(result["isError"], true, "{name} {arguments}");
        let text = result["content"][0]["text"].as_str().ok_or("no text")?;
        assert!(text.contains(message), "{name} {arguments}: {text}");
    }

    let unknown = server.request("tools/call", &json!({ "name": "close" }))?;
    assert_eq!(unknown["error"]["code"], -32602);
    let method = server.request("resources/list", &json!({}))?;
    assert_eq!(method["error"]["code"], -32601);
    server.send("not json")?;
    assert_eq!(server.receive()?["error"]["code"], -32700);
    server.send("[]")?;
    assert_eq!(server.receive()?["error"]["code"], -32600);
    server.send(r#"[{"jsonrpc":"2.0","id":"a","method":"ping"}]"#)?;
    assert_eq!(server.receive()?[0]["id"], "a");
    let newer = server.request("initialize", &json!({ "protocolVersion": "2999-01-01" }))?;
    assert_eq!(newer["result"]["protocolVersion"], "2025-11-25");
    Ok(())
}

#[test]
fn a_refused_refresh_is_an_error_without_the_token() -> TestResult {
    let fixture = Fixture::new()?;
    let mut command = fixture.command(env!("CARGO_BIN_EXE_pinax"));
    let mut child = command
        .args(["mcp", "--repo", "o/r"])
        .env("GH_TOKEN", "wrong-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"ready"}}}}"#
    )?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().ok_or("no stdout")?).read_line(&mut line)?;
    drop(stdin);
    child.wait()?;

    assert!(line.contains("\"isError\":true"), "{line}");
    assert!(line.contains("401"), "{line}");
    assert!(!line.contains("wrong-token"), "{line}");
    Ok(())
}

#[test]
fn ready_answers_from_the_copy_with_stale_when_github_cannot_be_reached() -> TestResult {
    let fixture = Fixture::new()?;
    let mut online = Server::start(&fixture, &REPOSITORY, None)?;
    let fresh = online.call("ready", &json!({}))?["structuredContent"].clone();
    assert_eq!(fresh.get("stale"), None);

    std::fs::write(fixture.root.join("pinax/config.toml"), "max-age = 0\n")?;
    std::fs::write(fixture.root.join("unreachable"), "")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let schema: Value = serde_json::from_str(include_str!("../../../../schema/ready.schema.json"))?;
    for arguments in [json!({}), json!({ "owner": "o" })] {
        let result = server.call("ready", &arguments)?;
        assert_eq!(result["isError"], Value::Null, "{result}");
        let answer = &result["structuredContent"];
        check(answer, &schema)?;
        assert_eq!(answer["stale"], true, "{arguments}");
        assert_eq!(answer["as_of"], fresh["as_of"], "{arguments}");
        assert_eq!(answer["result"][0]["number"], 2, "{arguments}");
        assert_eq!(answer["result"][1]["number"], 4, "{arguments}");
    }

    let refreshed = server.call("refresh", &json!({}))?;
    assert_eq!(refreshed["isError"], true);
    Ok(())
}

#[test]
fn during_the_pause_after_an_outage_a_tool_answers_from_the_copy_without_a_request() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    server.call("ready", &json!({}))?;
    std::fs::write(fixture.root.join("broken"), "r 502\n")?;
    let refused = server.call("refresh", &json!({}))?;
    assert_eq!(refused["isError"], true, "{refused}");
    std::fs::remove_file(fixture.root.join("broken"))?;
    std::fs::write(fixture.root.join("pinax/config.toml"), "max-age = 0\n")?;
    let requests = fixture.requests();

    // Its stderr is what is read here.
    let mut child = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["mcp", "--repo", "o/r"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "ready", "arguments": {} } });
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    writeln!(stdin, "{call}")?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().ok_or("no stdout")?).read_line(&mut line)?;
    // Only now: the end of stdin also ends a call in progress.
    drop(stdin);
    let out = child.wait_with_output()?;

    let response: Value = serde_json::from_str(&line)?;
    let answer = &response["result"]["structuredContent"];
    assert_eq!(answer["stale"], true, "{response}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("outage: no attempt before 2"), "{said}");
    assert_eq!(fixture.requests(), requests);

    // The tool `refresh` ignores the pause.
    let refreshed = server.call("refresh", &json!({}))?;
    assert_eq!(refreshed["isError"], Value::Null, "{refreshed}");
    assert_ne!(fixture.requests(), requests);
    Ok(())
}

#[test]
fn during_the_wait_of_a_rate_limit_the_tools_ask_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    server.call("ready", &json!({}))?;
    std::fs::write(fixture.root.join("broken"), "r 429 retry-after: 120\n")?;
    let refused = server.call("refresh", &json!({}))?;
    assert_eq!(refused["isError"], true, "{refused}");
    std::fs::remove_file(fixture.root.join("broken"))?;
    std::fs::write(fixture.root.join("pinax/config.toml"), "max-age = 0\n")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let requests = fixture.requests();

    let status = server.call("status", &json!({}))?["structuredContent"].clone();
    let until = status["rate_limited_until"].as_str().ok_or("no time")?;
    let ready = server.call("ready", &json!({}))?;
    assert_eq!(ready["structuredContent"]["stale"], true, "{ready}");
    let refreshed = server.call("refresh", &json!({}))?;
    assert_eq!(refreshed["isError"], true, "{refreshed}");
    let text = refreshed["content"][0]["text"].as_str().ok_or("no text")?;
    assert!(text.contains(until), "{text}");
    assert_eq!(fixture.requests(), requests);
    Ok(())
}

#[test]
fn the_repository_is_taken_from_origin() -> TestResult {
    let fixture = Fixture::new()?;
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "git@github.com:o/r.git"],
    ] {
        assert!(fixture.command("git").args(args).status()?.success());
    }
    let mut server = Server::start(&fixture, &[], None)?;
    let status = server.call("status", &json!({}))?;
    assert_eq!(status["structuredContent"]["repository"], "github.com/o/r");
    assert_eq!(status["structuredContent"]["as_of"], Value::Null);
    Ok(())
}

#[test]
fn status_and_a_failed_first_refresh_leave_no_store() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("broken"), "r 404\n")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let status = server.call("status", &json!({}))?;
    assert_eq!(status["structuredContent"]["last_refresh"], Value::Null);
    assert!(!fixture.root.join("pinax").exists());

    for tool in ["list", "refresh"] {
        let answer = server.call(tool, &json!({}))?;
        assert_eq!(answer["isError"], true, "{tool}: {answer}");
        assert!(
            !fixture.root.join("pinax/github.com/o/r").exists(),
            "{tool}"
        );
    }
    Ok(())
}

#[test]
fn ready_blocked_and_milestone_take_an_owner_of_the_host_of_the_repository() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    // The stores of two repositories of the owner, made by their first call.
    server.call("ready", &json!({}))?;
    let mut other = Server::start(&fixture, &["--repo", "o/r2"], None)?;
    other.call("ready", &json!({}))?;
    drop(other);
    let pairs = |result: &Value| -> Vec<(String, u64)> {
        result["structuredContent"]["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|issue| {
                let issue = issue.get("issue").unwrap_or(issue);
                Some((
                    issue["repo"].as_str()?.to_owned(),
                    issue["number"].as_u64()?,
                ))
            })
            .collect()
    };

    let listed = server.request("tools/list", &json!({}))?;
    for name in ["ready", "blocked", "milestone"] {
        let tool = listed["result"]["tools"]
            .as_array()
            .and_then(|tools| tools.iter().find(|tool| tool["name"] == name))
            .ok_or("no tool")?;
        assert_eq!(tool["inputSchema"]["properties"]["owner"]["type"], "string");
        assert_eq!(tool["inputSchema"]["required"], json!([]), "{name}");
        let output = &tool["outputSchema"]["properties"]["failed"];
        assert_eq!(output["type"], "array", "{name}");
    }

    let ready = server.call("ready", &json!({ "owner": "o" }))?;
    let expected: Vec<(String, u64)> = [("o/r", 2), ("o/r", 4), ("o/r2", 2), ("o/r2", 4)]
        .map(|(repo, number)| (repo.to_owned(), number))
        .into();
    assert_eq!(pairs(&ready), expected);
    assert_eq!(ready["structuredContent"]["failed"], json!([]));
    let schema: Value = serde_json::from_str(include_str!("../../../../schema/ready.schema.json"))?;
    check(&ready["structuredContent"], &schema)?;

    let labeled = server.call("ready", &json!({ "owner": "o", "labeled_ready": true }))?;
    assert_eq!(pairs(&labeled).len(), 2);
    let blocked = server.call("blocked", &json!({ "owner": "o" }))?;
    assert_eq!(
        pairs(&blocked),
        [("o/r".to_owned(), 3), ("o/r2".to_owned(), 3)]
    );
    let milestone = server.call("milestone", &json!({ "owner": "o", "title": "M1" }))?;
    assert_eq!(
        milestone["structuredContent"]["result"]["issues"][3]["repo"],
        "o/r2"
    );
    let all = server.call("milestone", &json!({ "owner": "o" }))?;
    assert_eq!(all["structuredContent"]["result"][2]["repo"], "o/r2");

    let none = server.call("ready", &json!({ "owner": "nobody" }))?;
    assert_eq!(none["isError"], true);
    let invalid = server.call("ready", &json!({ "owner": "a/b" }))?;
    assert_eq!(invalid["isError"], true);
    // Without an owner the answer is that of one repository.
    let single = server.call("ready", &json!({}))?;
    assert_eq!(single["structuredContent"].get("failed"), None);
    Ok(())
}

#[test]
fn list_search_and_prs_take_an_owner_and_answer_as_the_command() -> TestResult {
    let fixture = Fixture::new()?;
    filled(&fixture, "o/r")?;
    filled(&fixture, "o/r2")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let listed = server.request("tools/list", &json!({}))?;
    for (name, arguments, command) in [
        (
            "list",
            json!({ "owner": "o", "limit": 3 }),
            &["list", "--limit", "3"][..],
        ),
        (
            "search",
            json!({ "owner": "o", "query": "body", "limit": 3 }),
            &["search", "body", "--limit", "3"],
        ),
        ("prs", json!({ "owner": "o" }), &["prs"]),
    ] {
        let tool = listed["result"]["tools"]
            .as_array()
            .and_then(|tools| tools.iter().find(|tool| tool["name"] == name))
            .ok_or("no tool")?;
        assert_eq!(tool["inputSchema"]["properties"]["owner"]["type"], "string");
        let result = server.call(name, &arguments)?;
        assert_eq!(result["isError"], Value::Null, "{name}: {result}");
        check(&result["structuredContent"], &tool["outputSchema"])?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(command)
            .args(["--owner", "o", "--json"])
            .output()?;
        let command: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(result["structuredContent"], command, "{name}");
        assert!(
            command["result"][0]["repo"].is_string(),
            "{name}: {command}"
        );
        assert_eq!(command["failed"], json!([]), "{name}");
    }

    let both = server.call("list", &json!({ "owner": "o", "parent": 1 }))?;
    let text = error_of(&both)?;
    assert!(text.contains("either `parent` or `owner`"), "{text}");
    let both = server.call("prs", &json!({ "owner": "o", "closes": 2 }))?;
    let text = error_of(&both)?;
    assert!(text.contains("either `closes` or `owner`"), "{text}");
    Ok(())
}

#[test]
fn the_tools_over_an_owner_refresh_its_copies_at_the_same_time() -> TestResult {
    for (name, arguments) in [
        ("ready", json!({ "owner": "o" })),
        ("blocked", json!({ "owner": "o" })),
        ("milestone", json!({ "owner": "o" })),
        ("milestone", json!({ "owner": "o", "title": "M1" })),
    ] {
        let fixture = Fixture::new()?;
        filled(&fixture, "o/r")?;
        filled(&fixture, "o/r2")?;
        let out = fixture
            .command(env!("CARGO_BIN_EXE_pinax"))
            .args(["config", "set", "max-age", "0"])
            .output()?;
        assert!(out.status.success());
        // One after the other, the first refresh would wait in vain and fail.
        fs::write(fixture.root.join("together"), "2")?;
        let mut server = Server::start(&fixture, &REPOSITORY, None)?;

        let result = server.call(name, &arguments)?;

        let answer = &result["structuredContent"];
        assert_eq!(answer["failed"], json!([]), "{name}: {result}");
        assert_eq!(answer.get("stale"), None, "{name}");
        assert_eq!(fixture.together(), Some(2), "{name} {arguments}");
    }
    Ok(())
}

#[test]
fn status_takes_an_owner_and_answers_as_the_command() -> TestResult {
    let fixture = Fixture::new()?;
    filled(&fixture, "o/r")?;
    filled(&fixture, "o/r2")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let listed = server.request("tools/list", &json!({}))?;
    let tool = listed["result"]["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == "status"))
        .ok_or("no tool")?;
    assert_eq!(tool["inputSchema"]["properties"]["owner"]["type"], "string");
    assert_eq!(tool["inputSchema"]["required"], json!([]));

    let result = server.call("status", &json!({ "owner": "o" }))?;
    assert_eq!(result["isError"], Value::Null, "{result}");
    let mut answer = result["structuredContent"].clone();
    check(&answer, &tool["outputSchema"])?;
    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["status", "--owner", "o", "--json"])
        .output()?;
    let command: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(answer["copies"].as_array().map(Vec::len), Some(2));
    for (index, copy) in command["copies"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        answer["copies"][index]["age_seconds"] = copy["age_seconds"].clone();
    }
    assert_eq!(answer, command);

    let none = server.call("status", &json!({ "owner": "nobody" }))?;
    assert_eq!(none["structuredContent"]["copies"], json!([]), "{none}");
    check(&none["structuredContent"], &tool["outputSchema"])?;
    let both = server.call("status", &json!({ "owner": "o", "repo": "o/r" }))?;
    assert_eq!(both["isError"], true, "{both}");
    Ok(())
}

#[test]
fn a_tool_call_that_answers_appends_a_line_with_mcp() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    for (name, arguments) in [
        ("show", json!({ "nr": 2 })),
        ("search", json!({ "query": "comment" })),
        ("ready", json!({ "owner": "o" })),
        ("graph", json!({})),
        // Neither of these appends a line.
        ("show", json!({ "nr": 99 })),
        ("status", json!({})),
        ("refresh", json!({})),
    ] {
        server.call(name, &arguments)?;
    }
    server.close()?;

    let mut lines = Vec::new();
    for entry in std::fs::read_dir(fixture.root.join("pinax").join("query"))? {
        for line in std::fs::read_to_string(entry?.path())?.lines() {
            let (_time, rest) = line.split_once('\t').ok_or("no columns")?;
            lines.push(rest.to_owned());
        }
    }
    assert_eq!(
        lines,
        ["show", "search", "ready", "graph"].map(|name| format!("github.com/o/r\tmcp\t{name}"))
    );
    Ok(())
}

/// Each tool with arguments it answers.
const EACH: [(&str, &str); 12] = [
    ("list", "{}"),
    ("graph", "{}"),
    ("ready", "{}"),
    ("blocked", "{}"),
    ("show", r#"{"nr":2}"#),
    ("tree", r#"{"nr":1}"#),
    ("milestone", r#"{"title":"M1"}"#),
    ("search", r#"{"query":"comment"}"#),
    ("prs", "{}"),
    ("pr", r#"{"nr":10}"#),
    ("refresh", "{}"),
    ("status", "{}"),
];

/// The arguments of [`EACH`] with `repo`.
fn with_repo(arguments: &str, repo: &str) -> Result<Value, Box<dyn Error>> {
    let mut arguments: Value = serde_json::from_str(arguments)?;
    arguments["repo"] = json!(repo);
    Ok(arguments)
}

fn filled(fixture: &Fixture, repo: &str) -> TestResult {
    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["refresh", "--repo", repo])
        .output()?;
    assert!(out.status.success(), "{out:?}");
    Ok(())
}

/// Every file and directory below `directory`.
fn entries(directory: &Path) -> Result<BTreeSet<PathBuf>, Box<dyn Error>> {
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.extend(entries(&entry.path())?);
        }
        found.insert(entry.path());
    }
    Ok(found)
}

fn error_of(result: &Value) -> Result<&str, Box<dyn Error>> {
    assert_eq!(result["isError"], true, "{result}");
    Ok(result["content"][0]["text"].as_str().ok_or("no text")?)
}

#[test]
fn each_tool_takes_a_repo_and_answers_for_that_copy() -> TestResult {
    let fixture = Fixture::new()?;
    filled(&fixture, "o/r")?;
    let retitle = |title: &str| {
        fs::write(
            fixture.root.join("changed.json"),
            json!({ "2": { "title": title } }).to_string(),
        )
    };
    retitle("[PBI] of the other")?;
    filled(&fixture, "o/other")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;

    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    assert_eq!(tools.len(), EACH.len());
    for tool in tools {
        assert_eq!(tool["inputSchema"]["properties"]["repo"]["type"], "string");
    }

    for (name, arguments) in EACH {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .ok_or("no tool")?;
        let result = server.call(name, &with_repo(arguments, "O/Other")?)?;
        assert_eq!(result["isError"], Value::Null, "{name}: {result}");
        check(&result["structuredContent"], &tool["outputSchema"])?;
    }
    let title = |server: &mut Server, arguments: Value| -> Result<Value, Box<dyn Error>> {
        Ok(server.call("show", &arguments)?["structuredContent"]["result"]["title"].clone())
    };
    let other = json!({ "nr": 2, "repo": "github.com/o/other" });
    assert_eq!(title(&mut server, other.clone())?, "[PBI] of the other");
    assert_eq!(title(&mut server, json!({ "nr": 2 }))?, "[PBI] two");
    // `null` is as no `repo`.
    let null = json!({ "nr": 2, "repo": null });
    assert_eq!(title(&mut server, null)?, "[PBI] two");
    let status = server.call("status", &json!({ "repo": "o/other" }))?;
    let repository = &status["structuredContent"]["repository"];
    assert_eq!(repository, "github.com/o/other");

    retitle("[PBI] retitled")?;
    server.call("refresh", &json!({ "repo": "o/other", "full": true }))?;
    assert_eq!(title(&mut server, other)?, "[PBI] retitled");
    assert_eq!(title(&mut server, json!({ "nr": 2 }))?, "[PBI] two");
    Ok(())
}

#[test]
fn a_repo_without_a_copy_is_an_error_that_creates_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    filled(&fixture, "o/r")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let before = entries(&fixture.root)?;
    let requests = fixture.requests();
    for (name, arguments) in EACH {
        let result = server.call(name, &with_repo(arguments, "o/none")?)?;
        let text = error_of(&result)?;
        assert!(
            text.contains("`pinax refresh --repo github.com/o/none`"),
            "{name}: {text}"
        );
    }
    assert_eq!(entries(&fixture.root)?, before);
    assert_eq!(fixture.requests(), requests);
    Ok(())
}

#[test]
fn a_repo_that_is_wrong_or_comes_with_an_owner_is_an_error() -> TestResult {
    let fixture = Fixture::new()?;
    filled(&fixture, "o/r")?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    for name in ["ready", "blocked", "milestone", "list", "search", "prs"] {
        let result = server.call(name, &json!({ "repo": "o/r", "owner": "o" }))?;
        let text = error_of(&result)?;
        assert!(text.contains("either `repo` or `owner`"), "{name}: {text}");
    }
    for (repo, message) in [
        (json!("r"), "invalid repo"),
        (json!("o/.."), "invalid repo"),
        (json!(5), "invalid type"),
    ] {
        let result = server.call("ready", &json!({ "repo": repo }))?;
        let text = error_of(&result)?;
        assert!(text.contains(message), "{repo}: {text}");
    }
    Ok(())
}

#[test]
fn outside_a_clone_each_call_names_its_repository_or_owner() -> TestResult {
    let fixture = Fixture::new()?;
    filled(&fixture, "o/r")?;
    let mut server = Server::start(&fixture, &[], None)?;
    let before = entries(&fixture.root)?;
    for (name, arguments) in EACH {
        let result = server.call(name, &serde_json::from_str(arguments)?)?;
        let text = error_of(&result)?;
        assert!(text.contains("argument `repo`"), "{name}: {text}");
    }
    assert_eq!(entries(&fixture.root)?, before);

    for (name, arguments) in EACH {
        let result = server.call(name, &with_repo(arguments, "o/r")?)?;
        assert_eq!(result["isError"], Value::Null, "{name}: {result}");
    }
    let status = server.call("status", &json!({ "repo": "o/r" }))?;
    let repository = &status["structuredContent"]["repository"];
    assert_eq!(repository, "github.com/o/r");
    for name in ["ready", "blocked", "milestone"] {
        let result = server.call(name, &json!({ "owner": "o" }))?;
        assert_eq!(result["isError"], Value::Null, "{name}: {result}");
    }
    server.close()?;
    Ok(())
}

#[test]
fn a_repo_without_a_host_is_on_the_host_of_the_server() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &["--repo", "ghe.example.com/o/r"], None)?;
    let result = server.call("list", &json!({ "repo": "o/none" }))?;
    let text = error_of(&result)?;
    assert!(text.contains("--repo ghe.example.com/o/none`"), "{text}");
    Ok(())
}

#[test]
fn each_description_names_the_gh_command_it_replaces() -> TestResult {
    let fixture = Fixture::new()?;
    let mut server = Server::start(&fixture, &REPOSITORY, None)?;
    let listed = server.request("tools/list", &json!({}))?;
    let tools = listed["result"]["tools"].as_array().ok_or("no tools")?;
    let replaced = [
        ("list", "`gh issue list`"),
        ("graph", "`gh issue list`"),
        ("ready", "`gh issue list --label ready`"),
        ("blocked", "`gh issue list`"),
        ("show", "`gh issue view`"),
        (
            "tree",
            "`gh api repos/{owner}/{repo}/issues/{nr}/sub_issues`",
        ),
        ("milestone", "`gh api repos/{owner}/{repo}/milestones`"),
        ("search", "`gh search issues`"),
        ("prs", "`gh pr list`"),
        ("pr", "`gh pr view`"),
        ("refresh", "`gh issue list`"),
        ("status", "`gh api rate_limit`"),
    ];
    assert_eq!(tools.len(), replaced.len());
    for (name, command) in replaced {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .ok_or("no tool")?;
        let description = tool["description"].as_str().ok_or("no description")?;
        let (_, said) = description.split_once("replaces ").ok_or(name)?;
        assert!(said.contains(command), "{name}: {description}");
    }
    Ok(())
}

#[test]
fn a_stale_answer_for_a_repo_says_on_stderr_which_one() -> TestResult {
    let fixture = Fixture::new()?;
    filled(&fixture, "o/r")?;
    fs::write(fixture.root.join("pinax/config.toml"), "max-age = 0\n")?;
    fs::write(fixture.root.join("unreachable"), "")?;
    // Its stderr is what is read here.
    let mut child = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "ready", "arguments": { "repo": "o/r" } } });
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    writeln!(stdin, "{call}")?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().ok_or("no stdout")?).read_line(&mut line)?;
    drop(stdin);
    let out = child.wait_with_output()?;

    let response: Value = serde_json::from_str(&line)?;
    assert_eq!(response["result"]["structuredContent"]["stale"], true);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("pinax: o/r: answered from"), "{said}");
    Ok(())
}
