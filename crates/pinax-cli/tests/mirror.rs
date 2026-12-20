//! `refresh`, `status` and the queries of the binary against a local fake server.

mod common;

use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::{env, fs, process, thread};

use common::validate;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

const TOKEN: &str = "fake-token";
const TIME: &str = "2026-12-01T00:00:00Z";

fn issue(number: u64, title: &str, state: &str, blocked_by: &[u64], sub_issues: &[u64]) -> Value {
    let list = |nodes: Vec<Value>| json!({ "nodes": nodes, "pageInfo": { "hasNextPage": false } });
    let links = |numbers: &[u64]| {
        list(
            numbers
                .iter()
                .map(|number| {
                    json!({ "number": number,
                            "repository": { "name": "r", "owner": { "login": "o" } } })
                })
                .collect(),
        )
    };
    json!({
        "number": number,
        "title": title,
        "body": format!("body {number}\nsecond\u{1b}[31m line"),
        "state": state,
        "stateReason": null,
        "createdAt": TIME,
        "updatedAt": TIME,
        "closedAt": null,
        "author": { "login": "octocat" },
        "milestone": { "title": "M001 first" },
        "labels": list(vec![json!({ "name": "ready" })]),
        "assignees": list(vec![json!({ "login": "hubot" })]),
        "subIssues": links(sub_issues),
        "blockedBy": links(blocked_by),
    })
}

/// Issue 1 is a Feature with the sub-issues 2 and 3; 3 is blocked by 2.
fn issues() -> Value {
    json!([
        issue(1, "[Feature] one", "OPEN", &[], &[2, 3]),
        issue(2, "[PBI] two", "OPEN", &[], &[]),
        issue(3, "[PBI] three", "OPEN", &[2], &[]),
    ])
}

fn comment(id: u64, second: u64) -> Value {
    json!({
        "id": id,
        "html_url": format!("https://github.com/o/r/issues/2#issuecomment-{id}"),
        "user": { "login": "octocat" },
        "author_association": "MEMBER",
        "created_at": format!("2026-12-01T00:00:{second:02}Z"),
        "updated_at": format!("2026-12-01T00:00:{second:02}Z"),
        "body": format!("comment {id}"),
    })
}

/// The method and path of each request.
type Requests = Arc<Mutex<Vec<String>>>;

fn serve(stream: TcpStream, requests: &Requests) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let (mut length, mut access) = (0, false);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let Some((name, value)) = header.trim_end().split_once(": ") else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap_or(0);
        }
        if name.eq_ignore_ascii_case("authorization") {
            access = value == format!("Bearer {TOKEN}");
        }
    }
    reader.read_exact(&mut vec![0; length])?;
    let request = line.rsplit_once(' ').map_or("", |(request, _)| request);
    requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(request.to_owned());

    let answer = if !access {
        json!({ "message": "Bad credentials" })
    } else if request.starts_with("POST /graphql") {
        json!({ "data": { "rateLimit": { "cost": 1 }, "repository": {
            "newest": { "nodes": [{ "updatedAt": TIME }] },
            "issues": { "nodes": issues(), "pageInfo": { "hasNextPage": false } },
        } } })
    } else if request.contains("/issues/comments") {
        // Newest first, as GitHub answers.
        json!([comment(12, 2), comment(11, 1)])
    } else {
        json!([])
    };
    let status = if access { 200 } else { 401 };
    let answer = answer.to_string();
    write!(
        reader.get_mut(),
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    )
}

/// A state directory, a current directory and a fake server, removed on drop.
struct Fixture {
    root: PathBuf,
    url: String,
    requests: Requests,
}

impl Fixture {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = env::temp_dir().join(format!(
            "pinax-mirror-test-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("work"))?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let requests = Requests::default();
        let shared = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                // A broken connection shows as a failed request in the test.
                let _ = serve(stream, &shared);
            }
        });
        Ok(Self {
            root,
            url,
            requests,
        })
    }

    /// `program` in the current directory of the fixture, without anything of
    /// the machine that could reach another store, account or repository.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.current_dir(self.root.join("work"));
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            command.env_remove(name);
        }
        for name in [
            "HOME",
            "XDG_STATE_HOME",
            "XDG_CONFIG_HOME",
            "LOCALAPPDATA",
            "APPDATA",
        ] {
            command.env(name, &self.root);
        }
        command
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GH_TOKEN", TOKEN)
            .env("PINAX_TEST_API", &self.url);
        command
    }

    fn pinax(&self, args: &[&str]) -> std::io::Result<Output> {
        self.command(env!("CARGO_BIN_EXE_pinax"))
            .args(args)
            .output()
    }

    fn origin(&self, url: &str) -> TestResult {
        for args in [&["init", "-q"][..], &["remote", "add", "origin", url]] {
            assert!(self.command("git").args(args).status()?.success());
        }
        Ok(())
    }

    /// The output of a command that has to succeed.
    fn text(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.pinax(args)?;
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        Ok(String::from_utf8(out.stdout)?)
    }

    /// The JSON of a command, checked against the schema `name`.
    fn json(&self, name: &str, args: &[&str]) -> Result<Value, Box<dyn Error>> {
        let text = self.text(&[args, &["--repo", "o/r", "--json"]].concat())?;
        let value: Value = serde_json::from_str(&text)?;
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../schema")
            .join(format!("{name}.schema.json"));
        let schema: Value = serde_json::from_str(&fs::read_to_string(file)?)?;
        validate(&value, &schema, &schema, "$")?;
        Ok(value)
    }

    fn requests(&self) -> usize {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn show_returns_body_links_and_all_comments_of_an_issue() -> TestResult {
    let fixture = Fixture::new()?;

    let shown = fixture.json("show", &["show", "3"])?;
    let result = &shown["result"];
    assert_eq!(result["title"], "[PBI] three");
    assert_eq!(result["level"], "PBI");
    assert_eq!(result["body"], "body 3\nsecond\u{1b}[31m line");
    assert_eq!(result["blocked_by"], json!([{ "repo": "r", "number": 2 }]));

    let commented = fixture.json("show", &["show", "2"])?;
    let bodies: Vec<_> = commented["result"]["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|comment| comment["body"].clone())
        .collect();
    assert_eq!(bodies, ["comment 11", "comment 12"]);
    Ok(())
}

#[test]
fn each_query_answers_with_json_of_its_schema() -> TestResult {
    let fixture = Fixture::new()?;

    let ready = fixture.json("ready", &["ready"])?;
    assert_eq!(ready["result"][0]["number"], 2);
    assert_eq!(ready["result"].as_array().map(Vec::len), Some(1));

    let blocked = fixture.json("blocked", &["blocked"])?;
    assert_eq!(
        blocked["result"][0]["blockers"],
        json!([{ "issue": "o/r#2", "state": "open" }])
    );

    let tree = fixture.json("tree", &["tree", "1"])?;
    assert_eq!(tree["result"]["sub_issues"][1]["issue"], "o/r#3");

    let milestone = fixture.json("milestone", &["milestone", "M1"])?;
    assert_eq!(milestone["result"]["title"], "M001 first");
    assert_eq!(
        milestone["result"]["issues"].as_array().map(Vec::len),
        Some(3)
    );
    Ok(())
}

#[test]
fn refresh_and_status_report_the_store_and_the_cost() -> TestResult {
    let fixture = Fixture::new()?;

    let new = fixture.json("status", &["status"])?;
    assert_eq!(new["last_refresh"], Value::Null);
    assert_eq!(new["last_cost"], Value::Null);
    assert_eq!(fixture.requests(), 0, "status asks nothing");

    let first = fixture.json("refresh", &["refresh"])?;
    assert_eq!(first["outcome"], "full");
    assert_eq!(first["rest_calls"], 2);
    assert_eq!(first["graphql_points"], 1);

    let status = fixture.json("status", &["status"])?;
    assert_eq!(status["repository"], "github.com/o/r");
    assert!(
        status["store"]
            .as_str()
            .is_some_and(|path| PathBuf::from(path).is_file())
    );
    assert!(status["age_seconds"].as_u64().is_some_and(|age| age < 60));
    assert!(status["last_full_resync"].is_string());
    assert_eq!(status["last_cost"]["rest_calls"], 2);
    assert_eq!(status["last_cost"]["graphql_points"], 1);

    // Forced although the copy is new.
    assert_eq!(
        fixture.json("refresh", &["refresh"])?["outcome"],
        "incremental"
    );
    assert_eq!(
        fixture.json("refresh", &["refresh", "--full"])?["outcome"],
        "full"
    );
    Ok(())
}

#[test]
fn a_query_refreshes_only_a_copy_older_than_max_age() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.json("ready", &["ready"])?;
    let first = fixture.requests();

    fixture.json("ready", &["ready"])?;
    assert_eq!(fixture.requests(), first);

    fixture.json("ready", &["ready", "--max-age", "0"])?;
    assert!(fixture.requests() > first);
    Ok(())
}

#[test]
fn without_json_a_short_table_without_control_characters() -> TestResult {
    let fixture = Fixture::new()?;

    assert_eq!(
        fixture.text(&["ready", "--repo", "o/r"])?,
        "#2  open  [PBI] two\n"
    );
    assert_eq!(
        fixture.text(&["blocked", "--repo", "o/r"])?,
        "#3  [PBI] three  <- o/r#2 (open)\n"
    );
    assert_eq!(
        fixture.text(&["tree", "1", "--repo", "o/r"])?,
        "o/r#1  open  [Feature] one\n  o/r#2  open  [PBI] two\n  o/r#3  open  [PBI] three\n"
    );
    let shown = fixture.text(&["show", "2", "--repo", "o/r"])?;
    assert!(shown.starts_with("#2  [PBI] two\nstate: open\n"), "{shown}");
    assert!(shown.contains("second [31m line\n"), "{shown}");
    assert!(shown.ends_with("comment 12\n"), "{shown}");
    Ok(())
}

#[test]
fn the_repository_is_taken_from_origin() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.origin("git@github.com:o/r.git")?;

    let status: Value = serde_json::from_str(&fixture.text(&["status", "--json"])?)?;

    assert_eq!(status["repository"], "github.com/o/r");
    Ok(())
}

#[test]
fn without_a_repository_a_command_exits_2() -> TestResult {
    let fixture = Fixture::new()?;
    for args in [&["ready"][..], &["show", "1"], &["refresh"], &["status"]] {
        let out = fixture.pinax(args)?;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--repo"),
            "{args:?}"
        );
    }
    assert_eq!(fixture.requests(), 0);
    Ok(())
}

#[test]
fn what_the_store_does_not_have_exits_1() -> TestResult {
    let fixture = Fixture::new()?;
    for (args, message) in [
        (&["show", "99"][..], "pinax: no issue #99\n"),
        (&["tree", "99"], "pinax: no issue #99\n"),
        (&["milestone", "M9"], "pinax: no milestone \"M9\"\n"),
    ] {
        let out = fixture.pinax(&[args, &["--repo", "o/r", "--json"]].concat())?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), message);
    }
    Ok(())
}

#[test]
fn a_refused_refresh_exits_1_without_the_token() -> TestResult {
    let fixture = Fixture::new()?;
    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["ready", "--repo", "o/r"])
        .env("GH_TOKEN", "wrong-token")
        .output()?;

    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains("401"), "{message}");
    assert!(!message.contains("wrong-token"), "{message}");
    Ok(())
}

#[test]
fn wrong_arguments_exit_2() -> TestResult {
    let fixture = Fixture::new()?;
    for args in [
        &["show"][..],
        &["show", "x"],
        &["ready", "--repo", "r"],
        &["ready", "--repo", "../r"],
        &["ready", "--max-age", "-1"],
        &["status", "--max-age", "1"],
    ] {
        assert_eq!(fixture.pinax(args)?.status.code(), Some(2), "{args:?}");
    }
    Ok(())
}
