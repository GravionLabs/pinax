//! A state directory, a current directory and a fake GitHub for the tests of
//! the binary.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;
use std::{env, fs, process, thread};

use serde_json::{Value, json};

use crate::common::{isolate, validate};

pub const TOKEN: &str = "fake-token";
const TIME: &str = "2026-12-01T00:00:00Z";
const EDITED: &str = "2026-12-02T00:00:00Z";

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
        "projectItems": list(vec![json!({
            "project": { "number": 17, "owner": { "login": "o" } },
            "fieldValueByName": { "name": "Todo" },
        })]),
    })
}

/// Issue 1 is a Feature with the sub-issues 2 and 3; 3 is blocked by 2. Issue 4
/// is a PBI of milestone `M002 second` without the label `ready`. Issue 5 is
/// closed, without a milestone, and was updated before the others. An edited
/// issue has its new body and was updated at [`EDITED`]. A number of
/// [`added_pull_requests`] is no issue. The file `changed.json` of the fixture
/// root, `{"<number>": {"title": "<title>", "labels": ["<name>"],
/// "assignees": ["<login>"], "updatedAt": "<time>", "blockedBy": [<n>],
/// "subIssues": [<n>]}}`, has other titles, labels, assignees, times of the
/// last change, blockers and sub-issues. A link is a number in `r`, or
/// `"<repo>#<n>"` in another repository of `o`, or `"<owner>/<repo>#<n>"` in
/// one of another owner.
fn issues(root: &Path, edits: &BTreeMap<u64, String>) -> Value {
    let mut issues = original_issues();
    let added = added_pull_requests(root);
    if let Some(issues) = issues.as_array_mut() {
        issues.retain(|issue| !added.contains_key(&issue["number"].to_string()));
    }
    let projects = projects(root);
    let changed = changed(root);
    for issue in issues.as_array_mut().into_iter().flatten() {
        if let Some(nodes) = projects.get(&issue["number"].to_string()) {
            issue["projectItems"]["nodes"] = nodes.clone();
        }
        if let Some(changed) = changed.get(&issue["number"].to_string()) {
            if changed["title"].is_string() {
                issue["title"] = changed["title"].clone();
            }
            if let Some(labels) = changed["labels"].as_array() {
                issue["labels"]["nodes"] =
                    labels.iter().map(|name| json!({ "name": name })).collect();
            }
            if let Some(logins) = changed["assignees"].as_array() {
                issue["assignees"]["nodes"] = logins
                    .iter()
                    .map(|login| json!({ "login": login }))
                    .collect();
            }
            if changed["updatedAt"].is_string() {
                issue["updatedAt"] = changed["updatedAt"].clone();
            }
            for key in ["blockedBy", "subIssues"] {
                if let Some(links) = changed[key].as_array() {
                    issue[key]["nodes"] = links.iter().map(link).collect();
                }
            }
        }
        if let Some(body) = issue["number"]
            .as_u64()
            .and_then(|number| edits.get(&number))
        {
            issue["body"] = json!(body);
            issue["updatedAt"] = json!(EDITED);
        }
    }
    issues
}

/// A link of `changed.json`, see [`issues`].
fn link(link: &Value) -> Value {
    let (name, number) = link
        .as_str()
        .and_then(|text| text.split_once('#'))
        .map_or_else(
            || ("r", link.clone()),
            |(name, number)| (name, json!(number.parse::<u64>().ok())),
        );
    let (owner, name) = name.split_once('/').unwrap_or(("o", name));
    json!({ "number": number, "repository": { "name": name, "owner": { "login": owner } } })
}

fn original_issues() -> Value {
    let child = |mut issue: Value| {
        issue["parent"] =
            json!({ "number": 1, "repository": { "name": "r", "owner": { "login": "o" } } });
        issue
    };
    let mut four = issue(4, "[PBI] four", "OPEN", &[], &[]);
    four["labels"] = json!({ "nodes": [], "pageInfo": { "hasNextPage": false } });
    four["milestone"] = json!({ "title": "M002 second" });
    let mut five = issue(5, "[Bug] five", "CLOSED", &[], &[]);
    five["milestone"] = Value::Null;
    five["updatedAt"] = json!("2026-11-01T00:00:00Z");
    five["closedAt"] = five["updatedAt"].clone();
    five["stateReason"] = json!("COMPLETED");
    json!([
        issue(1, "[Feature] one", "OPEN", &[], &[2, 3]),
        child(issue(2, "[PBI] two", "OPEN", &[], &[])),
        child(issue(3, "[PBI] three", "OPEN", &[2], &[])),
        four,
        five,
    ])
}

/// The issues of the file `changed.json`, see [`issues`].
fn changed(root: &Path) -> serde_json::Map<String, Value> {
    fs::read_to_string(root.join("changed.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The Project items of the file `projects.json` of the fixture root, when
/// there is one: `{"<number>": [<item node>]}`. An issue it does not name is in
/// Project 17 of `o` with the Status `Todo`.
fn projects(root: &Path) -> serde_json::Map<String, Value> {
    fs::read_to_string(root.join("projects.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The pull requests of the file `pulls.json` of the fixture root, when there is
/// one: `{"<number>": {"head": "<branch>", "state": "OPEN", "closes": [<n>]}}`.
/// The list of changed issues does not name them.
fn added_pull_requests(root: &Path) -> serde_json::Map<String, Value> {
    fs::read_to_string(root.join("pulls.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Pull request 10 is open and closes issue 2, 11 is an open draft that closes
/// issue 2 and 4 of another repository, 12 is merged and closes issue 3, 13 was
/// closed without a merge and closes issue 4. The higher the number, the older
/// the update. With the file `no-closes` in the fixture root none of them closes
/// an issue. Those of [`added_pull_requests`] follow. Only 12 has a review
/// decision: it is approved.
fn pull_requests(root: &Path) -> Value {
    let node = |number: u64, state: &str, draft: bool, closes: Value, updated: &str| {
        json!({
            "id": format!("PR_{number}"),
            "number": number,
            "title": format!("feat: pull request {number}"),
            "state": state,
            "isDraft": draft,
            "headRefName": format!("feat/{number}-x"),
            "baseRefName": "main",
            "reviewDecision": (number == 12).then_some("APPROVED"),
            "url": format!("https://github.com/o/r/pull/{number}"),
            "createdAt": TIME,
            "updatedAt": updated,
            "closedAt": (state != "OPEN").then_some(updated),
            "mergedAt": (state == "MERGED").then_some(updated),
            "author": { "__typename": "User", "login": "octocat",
                        "id": "MDQ6VXNlcjU4MzIzMQ==", "name": "The Octocat" },
            "labels": { "nodes": [], "pageInfo": { "hasNextPage": false } },
            "closingIssuesReferences": { "nodes": closes, "pageInfo": { "hasNextPage": false } },
        })
    };
    // Pull request 10 has `bug` and `ready`, created in the opposite order;
    // 13 has `bug` and merges into another branch.
    let labeled = |mut node: Value, names: &[&str]| {
        let label = |name: &str| match name {
            "ready" => json!({ "id": "LA_kwDOWab3T88AAAADJ7t1_g", "name": "ready",
                               "color": "0e8a16", "description": "Accepted for unattended work" }),
            _ => json!({ "id": "LA_kwDOWab3T88AAAADJ7t2Bg", "name": "bug",
                         "color": "d73a4a", "description": null }),
        };
        node["labels"]["nodes"] = names.iter().map(|name| label(name)).collect();
        node
    };
    let link = |repo: &str, number: u64| json!({ "number": number, "repository": { "name": repo, "owner": { "login": "o" } } });
    let mut closed = labeled(
        node(
            13,
            "CLOSED",
            false,
            json!([link("r", 4)]),
            "2026-12-02T00:00:00Z",
        ),
        &["bug"],
    );
    closed["baseRefName"] = json!("release/next");
    let mut pulls = json!([
        labeled(
            node(
                10,
                "OPEN",
                false,
                json!([link("r", 2)]),
                "2026-12-05T00:00:00Z"
            ),
            &["bug", "ready"],
        ),
        node(
            11,
            "OPEN",
            true,
            json!([link("r", 2), link("other", 4)]),
            "2026-12-04T00:00:00Z"
        ),
        node(
            12,
            "MERGED",
            false,
            json!([link("r", 3)]),
            "2026-12-03T00:00:00Z"
        ),
        closed,
    ]);
    if root.join("no-closes").exists() {
        for pull in pulls.as_array_mut().into_iter().flatten() {
            pull["closingIssuesReferences"]["nodes"] = json!([]);
        }
    }
    for (number, added) in added_pull_requests(root) {
        let issues = added["closes"].as_array().into_iter().flatten();
        let links = issues.filter_map(Value::as_u64).map(|n| link("r", n));
        let mut pull = node(
            number.parse().unwrap_or(0),
            added["state"].as_str().unwrap_or("OPEN"),
            false,
            links.collect(),
            TIME,
        );
        pull["headRefName"] = added["head"].clone();
        if let Some(pulls) = pulls.as_array_mut() {
            pulls.push(pull);
        }
    }
    pulls
}

/// A comment of issue 2. The file `comments.json` of the fixture root,
/// `{"<id>": "<body>"}`, has the new body of each edited one.
fn comment(root: &Path, id: u64, second: u64) -> Value {
    let edited = fs::read_to_string(root.join("comments.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<BTreeMap<u64, String>>(&text).ok())
        .and_then(|mut bodies| bodies.remove(&id));
    let created = format!("2026-12-01T00:00:{second:02}Z");
    json!({
        "id": id,
        "html_url": format!("https://github.com/o/r/issues/2#issuecomment-{id}"),
        "user": { "login": "octocat" },
        "author_association": "MEMBER",
        "created_at": created,
        "updated_at": if edited.is_some() { EDITED } else { &created },
        "body": edited.clone().unwrap_or_else(|| format!("comment {id}")),
    })
}

pub fn milestone(number: u64, title: &str, open: u64) -> Value {
    json!({
        "number": number,
        "title": title,
        "description": null,
        "state": "open",
        "due_on": null,
        "html_url": format!("https://github.com/o/r/milestone/{number}"),
        "open_issues": open,
        "closed_issues": 0,
    })
}

/// Those of the repository; the file `milestones.json` in the fixture root
/// replaces them.
fn milestones(root: &Path) -> Value {
    fs::read_to_string(root.join("milestones.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!([milestone(1, "M001 first", 3), milestone(3, "M003 empty", 0)]))
}

#[derive(Default)]
struct Log {
    /// The method and path of each request.
    requests: Vec<String>,
    /// Those that could change something on GitHub.
    writes: Vec<String>,
    /// The repositories with a request held back by the file `together`.
    held: BTreeSet<String>,
    /// How many of them there were when the first one was answered.
    together: Option<usize>,
}

/// The new body of each issue edited on the fake GitHub, read from the file
/// `edits.json` of the fixture root, `{"<number>": "<body>"}`, when there is one.
fn edits(root: &Path) -> BTreeMap<u64, String> {
    fs::read_to_string(root.join("edits.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// How GitHub fails a request for a repository named in the file `broken` of the
/// fixture root, one `<name> <failure>` per line. The failure is a status, with
/// a header behind it or not (`403 x-ratelimit-remaining: 0`), or
/// `RATE_LIMITED`, which fails the GraphQL queries alone.
fn broken(root: &Path, request: &str, body: &[u8]) -> Option<String> {
    let body = String::from_utf8_lossy(body);
    fs::read_to_string(root.join("broken"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(name, failure)| {
            let queried = body.contains(&format!("\"repo\":\"{name}\""));
            queried || *failure != "RATE_LIMITED" && request.contains(&format!("/repos/o/{name}/"))
        })
        .map(|(_, failure)| failure.to_owned())
}

/// Whether the request asks for Projects and the token lacks `read:project`: the
/// file `no-project-scope` in the fixture root says so.
fn lacks_project_scope(root: &Path, body: &[u8]) -> bool {
    root.join("no-project-scope").exists() && String::from_utf8_lossy(body).contains("projectItems")
}

/// Anything but a `GET` and a GraphQL query is a write.
fn is_write(request: &str, body: &[u8]) -> bool {
    if request.starts_with("GET ") {
        return false;
    }
    let query = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|body| body["query"].as_str().map(str::to_owned));
    request != "POST /graphql" || query.is_none_or(|query| !query.trim_start().starts_with("query"))
}

/// The repository a request reads: the one of its path, else the one its
/// GraphQL query names.
fn repository_of(request: &str, body: &[u8]) -> Option<String> {
    let name = |text: &str, end: char| text.split(end).next().map(str::to_owned);
    match request.split_once("/repos/o/") {
        Some((_, path)) => name(path, '/'),
        None => name(
            String::from_utf8_lossy(body).split_once("\"repo\":\"")?.1,
            '"',
        ),
    }
}

/// With the file `together` in the fixture root, which holds a number, no
/// request for a repository is answered before those of that many repositories
/// have arrived. `false` when they did not arrive in time.
fn held_back((log_of, arrived): &Shared, root: &Path, repo: Option<String>) -> bool {
    let count = fs::read_to_string(root.join("together"))
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok());
    let (Some(wanted), Some(repo)) = (count, repo) else {
        return true;
    };
    let mut log = log_of.lock().unwrap_or_else(PoisonError::into_inner);
    log.held.insert(repo);
    arrived.notify_all();
    let (guard, timeout) = arrived
        .wait_timeout_while(log, Duration::from_secs(10), |log| log.held.len() < wanted)
        .unwrap_or_else(PoisonError::into_inner);
    if timeout.timed_out() {
        return false;
    }
    let first = guard.together.is_none();
    drop(guard);
    if first {
        // Time for one more than wanted to arrive, when nothing holds it back.
        thread::sleep(Duration::from_millis(500));
        let mut log = log_of.lock().unwrap_or_else(PoisonError::into_inner);
        let held = log.held.len();
        log.together.get_or_insert(held);
    }
    true
}

/// The delays of one request: that of the file `slow` in the fixture root,
/// which holds the name of a repository whose answers take a while, then that
/// of [`held_back`].
fn delayed(shared: &Shared, root: &Path, repo: Option<String>) -> bool {
    if fs::read_to_string(root.join("slow")).is_ok_and(|slow| Some(slow.trim()) == repo.as_deref())
    {
        thread::sleep(Duration::from_millis(500));
    }
    held_back(shared, root, repo)
}

/// The first line of a request, its body, and whether it has the token.
fn read_request(reader: &mut BufReader<TcpStream>) -> std::io::Result<(String, Vec<u8>, bool)> {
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
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok((line, body, access))
}

/// The log of the requests, and the signal that one more is held back.
type Shared = (Mutex<Log>, Condvar);

fn serve(stream: TcpStream, shared: &Shared, root: &Path) -> std::io::Result<()> {
    let log = &shared.0;
    let mut reader = BufReader::new(stream);
    let (line, body, access) = read_request(&mut reader)?;
    let request = line.rsplit_once(' ').map_or("", |(request, _)| request);
    let write = is_write(request, &body);
    {
        let mut log = log.lock().unwrap_or_else(PoisonError::into_inner);
        log.requests.push(request.to_owned());
        if write {
            log.writes.push(request.to_owned());
        }
    }
    if !delayed(shared, root, repository_of(request, &body)) {
        return fail(reader.get_mut(), "500");
    }
    let edits = edits(root);
    if access && let Some(failure) = broken(root, request, &body) {
        return fail(reader.get_mut(), &failure);
    }

    let answer = if !access {
        json!({ "message": "Bad credentials" })
    } else if lacks_project_scope(root, &body) {
        json!({ "data": null, "errors": [{ "type": "INSUFFICIENT_SCOPES", "message": "scope" }] })
    } else if request.starts_with("POST /graphql") {
        let newest = if edits.is_empty() { TIME } else { EDITED };
        // The names in another case than the callers write them.
        let mut repository = json!({
            "id": "R_kgDOWab3Tw",
            "name": "R",
            "nameWithOwner": "O/R",
            "url": "https://github.com/O/R",
            "owner": { "id": "MDQ6VXNlcjE=", "login": "O" },
            "defaultBranchRef": { "name": "main" },
            "newest": { "nodes": [{ "updatedAt": newest }] },
            "issues": { "nodes": issues(root, &edits), "pageInfo": { "hasNextPage": false } },
            "pullRequests": { "nodes": pull_requests(root), "pageInfo": { "hasNextPage": false } },
        });
        // With the file `no-repository` in the fixture root the copy gets no
        // record of the repository, as a migrated one before its full resync.
        if root.join("no-repository").exists() {
            repository["id"] = Value::Null;
        }
        // With the file `no-contents` the token cannot read the contents of the
        // repository, and so not its default branch.
        let mut errors = Vec::new();
        if root.join("no-contents").exists()
            && String::from_utf8_lossy(&body).contains("defaultBranchRef")
        {
            repository["defaultBranchRef"] = Value::Null;
            errors.push(json!({
                "type": "FORBIDDEN",
                "path": ["repository", "defaultBranchRef"],
                "message": "Resource not accessible by personal access token",
            }));
        }
        // The answers to the aliases `i<n>` and `p<n>` of a query for single
        // issues or pull requests.
        for issue in issues(root, &edits).as_array().into_iter().flatten() {
            repository[format!("i{}", issue["number"])] = issue.clone();
        }
        for pull in pull_requests(root).as_array().into_iter().flatten() {
            repository[format!("p{}", pull["number"])] = pull.clone();
        }
        json!({
            "data": { "rateLimit": { "cost": 1 }, "repository": repository },
            "errors": errors,
        })
    } else if let Some(number) = request
        .strip_prefix("GET /repos/")
        .and_then(|path| path.split_once("/issues/"))
        .and_then(|(_, number)| number.parse::<u64>().ok())
    {
        // A blocker, read from the other repositories of the owner.
        json!({ "number": number, "state": "open", "state_reason": null, "updated_at": TIME })
    } else if request.contains("/issues?") {
        // The issues updated since the watermark: only edited ones are newer.
        let edited: Vec<Value> = edits
            .keys()
            .map(|number| json!({ "number": number, "updated_at": EDITED }))
            .collect();
        json!(edited)
    } else if request.contains("/issues/comments") {
        // Newest first, as GitHub answers.
        json!([comment(root, 12, 2), comment(root, 11, 1)])
    } else if request.contains("/milestones?") && !root.join("no-milestones").exists() {
        milestones(root)
    } else {
        json!([])
    };
    let status = match (write, access) {
        (true, _) => "500",
        (false, true) => "200",
        (false, false) => "401",
    };
    respond(reader.get_mut(), status, "", &answer)
}

fn respond(
    stream: &mut TcpStream,
    status: &str,
    header: &str,
    answer: &Value,
) -> std::io::Result<()> {
    let answer = answer.to_string();
    write!(
        stream,
        "HTTP/1.1 {status} X\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    )
}

/// Answers a request with a failure of [`broken`].
fn fail(stream: &mut TcpStream, failure: &str) -> std::io::Result<()> {
    if failure == "RATE_LIMITED" {
        let error = json!({ "type": failure, "message": "API quota is spent" });
        return respond(stream, "200", "", &json!({ "errors": [error] }));
    }
    let (status, header) = failure
        .split_once(' ')
        .map_or((failure, String::new()), |(status, header)| {
            (status, format!("{header}\r\n"))
        });
    let answer = json!({ "message": "It\u{1b}[31m failed" });
    respond(stream, status, &header, &answer)
}

/// Removed on drop.
pub struct Fixture {
    pub root: PathBuf,
    url: String,
    log: Arc<Shared>,
}

impl Fixture {
    pub fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = env::temp_dir().join(format!(
            "pinax-fixture-{}-{}-{}",
            env!("CARGO_CRATE_NAME"),
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("work"))?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let log = Arc::<Shared>::default();
        let (shared, server_root) = (Arc::clone(&log), root.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = Arc::clone(&shared);
                let root = server_root.clone();
                // A thread each: one that is held back stops no other.
                thread::spawn(move || {
                    // A broken connection shows as a failed request in the test.
                    let _ = serve(stream, &shared, &root);
                });
            }
        });
        Ok(Self { root, url, log })
    }

    /// The URL of the fake GitHub; with the file `unreachable` in the fixture
    /// root one that refuses every connection.
    fn api(&self) -> String {
        if self.root.join("unreachable").exists() {
            // The port is free again when the listener is dropped.
            let address = TcpListener::bind("127.0.0.1:0").and_then(|free| free.local_addr());
            if let Ok(address) = address {
                return format!("http://{address}");
            }
        }
        self.url.clone()
    }

    /// `program` in the current directory of the fixture, without anything of
    /// the machine that could reach another store, account or repository.
    pub fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        isolate(&mut command, &self.root).current_dir(self.root.join("work"));
        command
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env("GH_TOKEN", TOKEN)
            .env("PINAX_TEST_API", self.api());
        command
    }

    pub fn requests(&self) -> Vec<String> {
        self.log
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .requests
            .clone()
    }

    /// How many repositories had a request waiting when the file `together`
    /// let the first one go; `None` before that.
    pub fn together(&self) -> Option<usize> {
        self.log
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .together
    }

    pub fn writes(&self) -> Vec<String> {
        self.log
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .writes
            .clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Checks `value` against `schema`, the root of its references.
pub fn check(value: &Value, schema: &Value) -> Result<(), Box<dyn Error>> {
    validate(value, schema, schema, "$")?;
    Ok(())
}

/// Milestones whose numbers run against the order of their titles, one of them
/// closed.
pub fn unordered_milestones(fixture: &Fixture) -> Result<(), Box<dyn Error>> {
    let mut inserted = milestone(8, "M001.1 inserted", 0);
    inserted["state"] = json!("closed");
    let all = json!([
        milestone(1, "Backlog", 0),
        milestone(3, "M002 second", 0),
        inserted,
        milestone(9, "M001 first", 3),
    ]);
    fs::write(fixture.root.join("milestones.json"), all.to_string())?;
    Ok(())
}

/// What follows the repository in the line of a first sync.
pub(crate) const FIRST_SYNC: &str = ": first sync, this can take a while";

/// The standard error of a command without the lines of a first sync, for the
/// tests of what else it says.
pub(crate) fn without_first_sync(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .split_inclusive('\n')
        .filter(|line| !line.trim_end().ends_with(FIRST_SYNC))
        .collect()
}
