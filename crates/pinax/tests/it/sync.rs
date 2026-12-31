//! `Mirror::refresh` against a local fake server.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, process, thread};

use pinax::sync::{Api, Environment, Token};
use pinax::{
    Actor, Comment, Cost, Count, IssueMilestone, IssueRef, IssuesFilter, Label, MilestoneInfo,
    Mirror, Outcome, ProjectItem, PullRequest, PullRequestState, PullRequestStateFilter,
    PullRequestsFilter, ReadyFilter, Refresh, RefreshOptions, RepositoryInfo, SearchFilter, State,
    StateFilter,
};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error + Send + Sync>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = env::temp_dir().join(format!(
            "pinax-sync-test-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct FakeIssue {
    title: String,
    body: String,
    updated_at: String,
    labels: Vec<String>,
    parent: Option<(String, u64)>,
    sub_issues: Vec<(String, u64)>,
    blocked_by: Vec<(String, u64)>,
    /// Closed as not planned otherwise.
    open: bool,
    /// A bot wrote it, not a user.
    bot_author: bool,
    /// Owner, number and Status of each Project it is in.
    projects: Vec<(&'static str, u64, Option<&'static str>)>,
}

/// How GitHub refuses the Projects of the issues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// A classic token without the scope: no data at all.
    Query,
    /// The same error next to the data, without the Projects.
    FieldScope,
    /// A token without the permission: the data, without the Projects.
    Field,
    /// Only the first item of each issue.
    Item,
    /// The same, because its organization asks for single sign-on.
    ItemSignOn,
}

fn fake_issue(number: u64) -> FakeIssue {
    FakeIssue {
        title: format!("[PBI] issue {number}"),
        body: format!("body {number}"),
        updated_at: format!("2026-12-01T00:00:{number:02}Z"),
        labels: vec!["a".to_owned(), "b".to_owned()],
        parent: None,
        sub_issues: Vec::new(),
        blocked_by: Vec::new(),
        open: false,
        bot_author: false,
        projects: Vec::new(),
    }
}

#[derive(Clone)]
struct FakePullRequest {
    /// `OPEN`, `CLOSED` or `MERGED`.
    state: &'static str,
    updated_at: String,
    labels: Vec<String>,
    closes: Vec<(String, u64)>,
}

fn fake_pull_request(updated_at: &str) -> FakePullRequest {
    FakePullRequest {
        state: "OPEN",
        updated_at: updated_at.to_owned(),
        labels: vec!["a".to_owned(), "b".to_owned()],
        closes: vec![("r".to_owned(), 1), ("stranger/r".to_owned(), 5)],
    }
}

#[derive(Clone)]
struct FakeComment {
    issue: u64,
    body: String,
    updated_at: String,
    pull_request: bool,
}

fn fake_comment(issue: u64, second: u64) -> FakeComment {
    FakeComment {
        issue,
        body: format!("comment {second}"),
        updated_at: format!("2026-12-01T00:00:{second:02}Z"),
        pull_request: false,
    }
}

#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    authorization: String,
    if_none_match: Option<String>,
    status: u16,
    body: String,
}

/// A change of an answer.
type Change = fn(&mut Value);

#[derive(Default)]
struct Data {
    /// The only token with access to the repository.
    token: String,
    issues: BTreeMap<u64, FakeIssue>,
    /// Numbered apart from the issues, as on GitHub.
    pull_requests: BTreeMap<u64, FakePullRequest>,
    /// Older states that the queries by number answer with, although the lists
    /// have the newer ones.
    issues_behind: BTreeMap<u64, FakeIssue>,
    pull_requests_behind: BTreeMap<u64, FakePullRequest>,
    /// Numbers that the queries by number do not know, although the lists have
    /// them.
    unknown: BTreeSet<u64>,
    /// Numbers the list of all numbers leaves out, although GitHub has them.
    unlisted: BTreeSet<u64>,
    /// How many numbers of each kind a page of that list has; all when `0`.
    listing_page: usize,
    /// Changes the answer with a page of that list.
    listing_change: Option<Change>,
    /// The status of `GET /repos/o/r/issues/n` for a number GitHub no longer
    /// has: `410` deleted, `301` transferred.
    gone: BTreeMap<u64, u16>,
    /// (id, issue or pull request number), oldest first.
    events: Vec<(u64, u64)>,
    events_per_page: usize,
    /// By id, which also gives the order of creation.
    comments: BTreeMap<u64, FakeComment>,
    comments_per_page: usize,
    /// Of the list of changed issues.
    issues_per_page: usize,
    /// By the route of the list.
    poll_intervals: BTreeMap<&'static str, u64>,
    /// Replaces the `Link` header of the list with this route.
    next_link: Option<(&'static str, String)>,
    /// The server the lists redirect to with `301`, as after a rename.
    moved_to: Option<String>,
    /// What GraphQL names the repository when asked for its name alone; `None`
    /// when it does not know the old one.
    new_name: Option<&'static str>,
    /// The lists that answer `500`, by their route.
    broken: Vec<&'static str>,
    /// Holds back some of the answers.
    pace: Option<Arc<Pace>>,
    /// Holds back requests until enough of them are there at once.
    meeting: Option<Arc<Meeting>>,
    /// Made once, right after a page of all pull requests has its answer; the
    /// pages of all issues are answered after it.
    after_pull_requests: Option<fn(&mut Data)>,
    /// A request with this text in its path or body is answered this much later.
    slow_request: Option<(&'static str, Duration)>,
    requests: Vec<Request>,
    /// Issues of other repositories by their route, `owner/repo/issues/n`, with
    /// the state and its reason; any other one answers 404.
    elsewhere: BTreeMap<String, (&'static str, Option<&'static str>)>,
    /// The status and message of every request for one of those.
    elsewhere_refusal: Option<(u16, &'static str)>,
    /// The REST list of milestones.
    milestones: Vec<Value>,
    /// The labels of the REST list by the name they were created with, which is
    /// also what [`FakeIssue::labels`] holds.
    labels: Vec<String>,
    /// The fields of a label that changed since, by that name.
    label_changes: BTreeMap<&'static str, Value>,
    /// The fields of the repository itself; without them GitHub sends none.
    repository: Option<Value>,
    /// The errors next to the data of every page of the full sync of issues.
    page_errors: Vec<Value>,
    /// Applies to a query that asks for `projectItems`.
    projects_refused: Option<Refusal>,
    /// The answers to paths that end with this have no `ETag`.
    without_etag: Option<&'static str>,
    /// How long every answer takes.
    delay: Duration,
    /// The first one whose text is in the path of a request refuses it.
    refusals: Vec<Refused>,
    /// A list that answers this much later.
    slow: Option<(&'static str, Duration)>,
    /// The answer to `GET /rate_limit`; `404` without one.
    rate_limit: Option<Value>,
    /// Every answer states its quota: used counts the requests of its method
    /// so far, those of GraphQL from 100 on.
    counted: bool,
    /// Further header lines of every answer.
    headers: String,
}

/// A refusal: of the requests with `path` in their path or body, with this status, these
/// header lines and `message`. With the status `200` it is a GraphQL answer
/// whose error has the type `message`.
#[derive(Clone)]
struct Refused {
    path: &'static str,
    status: u16,
    headers: String,
    message: &'static str,
}

impl Refused {
    fn new(path: &'static str, status: u16, headers: &str, message: &'static str) -> Self {
        Self {
            path,
            status,
            headers: headers.to_owned(),
            message,
        }
    }
}

/// The lists an incremental refresh asks for, by their route.
const LISTS: [&str; 5] = ["events", "issues", "comments", "milestones", "labels"];

/// The list a path asks for; `None` for any other request.
fn list(path: &str) -> Option<&'static str> {
    let route = path.strip_prefix("/repos/o/r/")?.split_once('?')?.0;
    LISTS
        .into_iter()
        .find(|list| route.trim_start_matches("issues/") == *list)
}

/// In which order the lists are answered.
enum Order {
    /// None before all of them have been asked for.
    Together,
    /// The second list only after the first, with this change in between.
    ChangeBetween(&'static str, &'static str, fn(&mut Data)),
}

struct Pace {
    order: Order,
    /// The lists that were asked for, or answered with `ChangeBetween`.
    seen: Mutex<Vec<&'static str>>,
    more: Condvar,
}

impl Pace {
    fn new(order: Order) -> Arc<Self> {
        Arc::new(Self {
            order,
            seen: Mutex::default(),
            more: Condvar::new(),
        })
    }

    fn add(&self, list: &'static str) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.push(list);
        self.more.notify_all();
    }

    /// Waits until `list` may be answered; an error when that takes too long,
    /// which breaks the connection.
    fn wait(&self, list: &'static str) -> std::io::Result<()> {
        let needed: &[_] = match &self.order {
            Order::Together => {
                self.add(list);
                &LISTS
            }
            Order::ChangeBetween(first, second, _) if *second == list => &[*first],
            Order::ChangeBetween(..) => return Ok(()),
        };
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let (_seen, waited) = self
            .more
            .wait_timeout_while(seen, Duration::from_secs(5), |seen| {
                !needed.iter().all(|list| seen.contains(list))
            })
            .unwrap_or_else(PoisonError::into_inner);
        if waited.timed_out() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    /// `list` has its answer: makes the change that follows it.
    fn answered(&self, list: &'static str, data: &mut Data) {
        if let Order::ChangeBetween(first, _, change) = &self.order
            && *first == list
        {
            change(data);
            self.add(list);
        }
    }
}

/// Holds the requests `holds` picks, by method and path, until `of` of them are
/// there at once, and counts how many there were at most.
struct Meeting {
    holds: fn(&str, &str) -> bool,
    of: usize,
    /// How many arrived, are there now and were there at most.
    counts: Mutex<(usize, usize, usize)>,
    more: Condvar,
}

impl Meeting {
    fn new(of: usize, holds: fn(&str, &str) -> bool) -> Arc<Self> {
        Arc::new(Self {
            holds,
            of,
            counts: Mutex::default(),
            more: Condvar::new(),
        })
    }

    fn counts(&self) -> MutexGuard<'_, (usize, usize, usize)> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An error when the others do not come, which breaks the connection.
    fn arrive(&self) -> std::io::Result<()> {
        let mut counts = self.counts();
        counts.0 += 1;
        counts.1 += 1;
        counts.2 = counts.2.max(counts.1);
        self.more.notify_all();
        let (counts, waited) = self
            .more
            .wait_timeout_while(counts, Duration::from_secs(5), |counts| counts.0 < self.of)
            .unwrap_or_else(PoisonError::into_inner);
        drop(counts);
        if waited.timed_out() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        // Long enough for one too many to be counted.
        thread::sleep(Duration::from_millis(100));
        Ok(())
    }

    fn leave(&self) {
        self.counts().1 -= 1;
    }

    fn most(&self) -> usize {
        self.counts().2
    }
}

struct FakeGitHub {
    url: String,
    data: Arc<Mutex<Data>>,
}

impl FakeGitHub {
    fn start(token: &str) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let data = Arc::new(Mutex::new(Data {
            token: token.to_owned(),
            events_per_page: 100,
            comments_per_page: 100,
            issues_per_page: 100,
            labels: vec!["a".to_owned(), "b".to_owned()],
            ..Data::default()
        }));
        let (base, shared) = (url.clone(), Arc::clone(&data));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (base, shared) = (base.clone(), Arc::clone(&shared));
                // A broken connection shows as a failed request in the test.
                thread::spawn(move || serve(stream, &base, &shared));
            }
        });
        Ok(Self { url, data })
    }

    fn data(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// In the order they came, but those for the five lists, which come at the
    /// same time, in the order of [`LISTS`].
    fn take_requests(&self) -> Vec<Request> {
        let mut requests = std::mem::take(&mut self.data().requests);
        let lists = requests
            .iter()
            .take_while(|request| list(&request.path).is_some())
            .count();
        requests[..lists].sort_by_key(|request| {
            let asked = list(&request.path);
            LISTS.iter().position(|list| Some(*list) == asked)
        });
        requests
    }
}

fn serve(stream: TcpStream, base: &str, data: &Mutex<Data>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace().map(str::to_owned);
    let (method, path) = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    let headers = read_headers(&mut reader)?;
    let length = headers
        .get("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let list = list(&path);
    let locked = || data.lock().unwrap_or_else(PoisonError::into_inner);
    let pacing = locked().pace.clone();
    if let (Some(pace), Some(list)) = (&pacing, list) {
        pace.wait(list)?;
    }
    let meeting = locked().meeting.clone();
    let meeting = meeting.filter(|meeting| (meeting.holds)(&method, &path));
    if let Some(meeting) = &meeting {
        meeting.arrive()?;
    }
    let body = String::from_utf8_lossy(&body).into_owned();
    if body.contains("issues(first: 100") {
        let waited = Instant::now();
        while locked().after_pull_requests.is_some() {
            if waited.elapsed() > Duration::from_secs(5) {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    let mut data = locked();
    let authorization = headers.get("authorization").cloned().unwrap_or_default();
    let if_none_match = headers.get("if-none-match").cloned();
    let access = authorization == format!("Bearer {}", data.token);
    let (mut status, mut answer, mut extra) = route(&data, base, (&method, &path, &body), access);
    if let Some((_, link)) = data.next_link.as_ref().filter(|next| Some(next.0) == list) {
        extra = format!("Link: {link}\r\n");
    }
    let has_etag = data.without_etag.is_none_or(|end| !path.ends_with(end));
    if method == "GET" && status == 200 && has_etag {
        let etag = format!("\"{}\"", checksum(&answer));
        extra = format!("{extra}ETag: {etag}\r\n");
        if if_none_match.as_ref() == Some(&etag) {
            status = 304;
            answer.clear();
        }
    }
    if let Some(interval) = list.and_then(|list| data.poll_intervals.get(list)) {
        extra = format!("{extra}X-Poll-Interval: {interval}\r\n");
    }
    if data.counted {
        let (resource, before) = if method == "POST" {
            ("graphql", 100)
        } else {
            ("core", 0)
        };
        let same = data.requests.iter().filter(|past| past.method == method);
        let used = before + 1 + same.count() as u64;
        extra = format!("{extra}{}", quota_headers(resource, used));
    }
    extra.push_str(&data.headers);
    if body.contains("pullRequests(first")
        && let Some(change) = data.after_pull_requests.take()
    {
        change(&mut data);
    }
    let slow_request = data
        .slow_request
        .filter(|slow| path.contains(slow.0) || body.contains(slow.0));
    data.requests.push(Request {
        method,
        path,
        authorization,
        if_none_match,
        status,
        body,
    });
    if let (Some(pace), Some(list)) = (&pacing, list) {
        pace.answered(list, &mut data);
    }
    let slow = data.slow.filter(|slow| Some(slow.0) == list);
    let delay = data.delay + slow.map_or(Duration::ZERO, |slow| slow.1);
    drop(data);
    thread::sleep(delay + slow_request.map_or(Duration::ZERO, |slow| slow.1));
    // Before the answer: the client may send its next request right after it.
    if let Some(meeting) = &meeting {
        meeting.leave();
    }
    let length = answer.len();
    write!(
        reader.get_mut(),
        "HTTP/1.1 {status} X\r\n{extra}Content-Length: {length}\r\nConnection: close\r\n\r\n{answer}"
    )
}

/// The window ends 2026-12-23T04:26:40Z.
fn quota_headers(resource: &str, used: u64) -> String {
    format!(
        "x-ratelimit-resource: {resource}\r\nx-ratelimit-limit: 5000\r\n\
         x-ratelimit-used: {used}\r\nx-ratelimit-remaining: {}\r\n\
         x-ratelimit-reset: 1798000000\r\n",
        5000 - used
    )
}

/// The last columns of a line of the refresh log whose answers stated no quota,
/// with the token of `GH_TOKEN`.
const UNCOUNTED: &str = "\tlogin-env\t\t\t\t\t\t\t\t";

/// The status, body and further header lines of the answer to a request.
fn route(
    data: &Data,
    base: &str,
    (method, path, body): (&str, &str, &str),
    access: bool,
) -> (u16, String, String) {
    let list = list(path);
    let mut extra = String::new();
    let (status, answer) = if let Some(refused) = refusal(data, path, body) {
        extra = refused.0;
        (refused.1, refused.2)
    } else if method == "POST" && body.contains("{ nameWithOwner }") {
        let repository = data.new_name.map(|name| json!({ "nameWithOwner": name }));
        let answer = json!({ "data": { "rateLimit": { "cost": 1 }, "repository": repository } });
        (200, answer.to_string())
    } else if method == "POST" {
        (200, graphql(data, access, body.as_bytes()).to_string())
    } else if !access {
        (404, json!({ "message": "Not Found" }).to_string())
    } else if path == "/rate_limit" {
        match &data.rate_limit {
            Some(answer) => (200, answer.to_string()),
            None => (404, json!({ "message": "Not Found" }).to_string()),
        }
    } else if let (Some(_), Some(target)) = (list, &data.moved_to) {
        extra = format!("Location: {target}/repositories/1/moved\r\n");
        (301, json!({ "message": "Moved Permanently" }).to_string())
    } else if list.is_some_and(|list| data.broken.contains(&list)) {
        (500, json!({ "message": "broken" }).to_string())
    } else if path.contains("/issues/events") {
        let (body, header) = paged(base, path, events(data, path));
        extra = header;
        (200, body)
    } else if path.contains("/issues/comments") || commented_issue(path).is_some() {
        let (body, header) = paged(base, path, comments(data, path));
        extra = header;
        (200, body)
    } else if path.contains("/milestones?") {
        (200, page_of_100(path, &data.milestones))
    } else if path.contains("/labels?") {
        let labels: Vec<_> = data
            .labels
            .iter()
            .map(|name| {
                let mut label = fake_label(data, name);
                label["node_id"] = label["id"].take();
                label["id"] = json!(1);
                label
            })
            .collect();
        (200, page_of_100(path, &labels))
    } else if !path.contains('?') {
        single(data, path)
    } else {
        let (body, header) = paged(base, path, listed(data, path));
        extra = header;
        (200, body)
    };
    (status, answer, extra)
}

/// The page of `items` that `path` asks for.
fn page_of_100(path: &str, items: &[Value]) -> String {
    let page: usize = parameter(path, "page")
        .and_then(|page| page.parse().ok())
        .unwrap_or(1);
    let items = items.iter().skip((page - 1) * 100).take(100);
    Value::Array(items.cloned().collect()).to_string()
}

/// The headers of a request, by their name in lower case.
fn read_headers(reader: &mut impl BufRead) -> std::io::Result<BTreeMap<String, String>> {
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let Some((name, value)) = header.trim_end().split_once(": ") else {
            return Ok(headers);
        };
        headers.insert(name.to_ascii_lowercase(), value.to_owned());
    }
}

/// The header lines, status and body of the refusal of `path`, when
/// [`Data::refusals`] has one.
fn refusal(data: &Data, path: &str, body: &str) -> Option<(String, u16, String)> {
    let refused = data
        .refusals
        .iter()
        .find(|refused| path.contains(refused.path) || body.contains(refused.path))?;
    let answer = if refused.status == 200 {
        json!({ "errors": [{ "type": refused.message, "message": "the quota is spent" }] })
    } else {
        json!({ "message": refused.message })
    };
    Some((refused.headers.clone(), refused.status, answer.to_string()))
}

/// The body of one page of a list, and its `Link` header when `next` names one.
fn paged(base: &str, path: &str, (items, next): (Value, Option<usize>)) -> (String, String) {
    let first = path.split("&page=").next().unwrap_or_default();
    let link = next.map(|page| format!("Link: <{base}{first}&page={page}>; rel=\"next\"\r\n"));
    (items.to_string(), link.unwrap_or_default())
}

fn checksum(text: &str) -> u64 {
    text.bytes()
        .fold(17, |sum, byte| sum.wrapping_mul(31) + u64::from(byte))
}

/// One issue of another repository.
fn single(data: &Data, path: &str) -> (u16, String) {
    if let Some((status, message)) = data.elsewhere_refusal {
        return (status, json!({ "message": message }).to_string());
    }
    if let Some(number) = path.strip_prefix("/repos/o/r/issues/") {
        let number = number.parse().unwrap_or(0);
        if let Some(&status) = data.gone.get(&number) {
            return (status, json!({ "message": "gone" }).to_string());
        }
        if data.issues.contains_key(&number) || data.pull_requests.contains_key(&number) {
            return (200, json!({ "number": number }).to_string());
        }
    }
    match data.elsewhere.get(path.trim_start_matches("/repos/")) {
        Some((state, reason)) => {
            let updated_at = "2026-12-01T00:00:00Z";
            let issue = json!({ "state": state, "state_reason": reason, "updated_at": updated_at });
            (200, issue.to_string())
        }
        None => (404, json!({ "message": "Not Found" }).to_string()),
    }
}

fn events(data: &Data, path: &str) -> (Value, Option<usize>) {
    let page: usize = path
        .split_once("&page=")
        .and_then(|(_, page)| page.parse().ok())
        .unwrap_or(1);
    let per_page = page_size(path, data.events_per_page);
    let items: Vec<_> = data
        .events
        .iter()
        .rev()
        .skip((page - 1) * per_page)
        .take(per_page)
        .map(|(id, number)| {
            let mut issue = json!({ "number": number });
            if data.pull_requests.contains_key(number) {
                issue["pull_request"] = json!({});
            }
            json!({ "id": id, "issue": issue })
        })
        .collect();
    let next = (page * per_page < data.events.len()).then_some(page + 1);
    (Value::Array(items), next)
}

fn parameter<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    path.split(['?', '&'])
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
}

/// The size of a page of `path`: what it asks for, or the smaller `limit` of a
/// test.
fn page_size(path: &str, limit: usize) -> usize {
    parameter(path, "per_page")
        .and_then(|size| size.parse().ok())
        .map_or(limit, |size: usize| size.min(limit))
}

/// The issue whose comments alone `path` asks for.
fn commented_issue(path: &str) -> Option<u64> {
    let (number, _) = path
        .strip_prefix("/repos/o/r/issues/")?
        .split_once("/comments?")?;
    number.parse().ok()
}

fn comments(data: &Data, path: &str) -> (Value, Option<usize>) {
    let page: usize = parameter(path, "page")
        .and_then(|page| page.parse().ok())
        .unwrap_or(1);
    let since = parameter(path, "since").unwrap_or("");
    let mut comments: Vec<_> = data
        .comments
        .iter()
        .rev()
        .filter(|(_, comment)| comment.updated_at.as_str() >= since)
        .filter(|(_, comment)| commented_issue(path).is_none_or(|issue| comment.issue == issue))
        .collect();
    if parameter(path, "sort") == Some("updated") {
        comments.sort_by(|a, b| b.1.updated_at.cmp(&a.1.updated_at));
    }
    let per_page = data.comments_per_page;
    let next = (page * per_page < comments.len()).then_some(page + 1);
    let items = comments
        .into_iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .map(|(id, comment)| {
            let kind = if comment.pull_request {
                "pull"
            } else {
                "issues"
            };
            json!({
                "id": id,
                "html_url": format!(
                    "https://github.com/o/r/{kind}/{}#issuecomment-{id}", comment.issue
                ),
                "user": { "login": "octocat" },
                "author_association": "MEMBER",
                "created_at": format!("2026-11-01T00:00:{:02}Z", id % 60),
                "updated_at": comment.updated_at,
                "body": comment.body,
            })
        })
        .collect();
    (Value::Array(items), next)
}

fn listed(data: &Data, path: &str) -> (Value, Option<usize>) {
    let page: usize = parameter(path, "page")
        .and_then(|page| page.parse().ok())
        .unwrap_or(1);
    let since = parameter(path, "since").unwrap_or("");
    let mut issues: Vec<_> = data
        .issues
        .iter()
        .filter(|(_, issue)| issue.updated_at.as_str() >= since)
        .collect();
    issues.sort_by(|a, b| b.1.updated_at.cmp(&a.1.updated_at));
    let mut items: Vec<_> = issues
        .iter()
        .map(|(number, issue)| {
            (
                issue.updated_at.clone(),
                json!({ "number": number, "updated_at": issue.updated_at }),
            )
        })
        .collect();
    // The REST list holds pull requests too.
    items.extend(
        data.pull_requests
            .iter()
            .filter(|(_, pull_request)| pull_request.updated_at.as_str() >= since)
            .map(|(number, pull_request)| {
                let item = json!({
                    "number": number, "updated_at": pull_request.updated_at, "pull_request": {},
                });
                (pull_request.updated_at.clone(), item)
            }),
    );
    items.sort_by(|a, b| b.0.cmp(&a.0));
    let per_page = page_size(path, data.issues_per_page);
    let next = (page * per_page < items.len()).then_some(page + 1);
    let items = items
        .into_iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .map(|(_, item)| item)
        .collect();
    (Value::Array(items), next)
}

/// One issue per page and one label per page, to exercise the pagination.
fn graphql(data: &Data, access: bool, body: &[u8]) -> Value {
    let request: Value = serde_json::from_slice(body).unwrap_or_default();
    let query = request["query"].as_str().unwrap_or_default();
    let variables = &request["variables"];
    let rate_limit = json!({ "cost": 1 });
    if !access {
        return json!({
            "data": { "rateLimit": rate_limit, "repository": null },
            "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve to a Repository" }],
        });
    }
    if query.contains(LISTING_QUERY) {
        let mut answer = json!({
            "data": { "rateLimit": rate_limit, "repository": listing_page(data, query, variables) },
        });
        if let Some(change) = data.listing_change {
            change(&mut answer);
        }
        return answer;
    }
    let refusal = data
        .projects_refused
        .filter(|_| query.contains("projectItems("));
    if refusal == Some(Refusal::Query) {
        return json!({ "data": null, "errors": [insufficient_scopes()] });
    }
    let mut errors: Vec<_> = refusal.map(refusal_error).into_iter().collect();
    let repository = if query.contains("issues(first: 100") {
        errors.extend(data.page_errors.iter().cloned());
        issue_page(data, query, variables)
    } else if query.contains("pullRequests(") {
        let nodes: Vec<_> = data
            .pull_requests
            .iter()
            .map(|(number, pull_request)| pull_request_node(data, *number, pull_request))
            .collect();
        let mut repository =
            json!({ "pullRequests": { "nodes": nodes, "pageInfo": { "hasNextPage": false } } });
        if query.contains("newest:") {
            repository["newest"] = newest(data);
        }
        repository
    } else if query.contains("page: ") {
        further_page(data, query, variables)
    } else {
        let (field, alias) = if query.contains("pullRequest(number: ") {
            ("pullRequest(number: ", 'p')
        } else {
            ("issue(number: ", 'i')
        };
        let mut repository = serde_json::Map::new();
        for part in query.split(field).skip(1) {
            let number: u64 = part
                .split_once(')')
                .and_then(|(number, _)| number.parse().ok())
                .unwrap_or(0);
            let value = if alias == 'p' {
                let behind = data.pull_requests_behind.get(&number);
                let pull_request = behind.or_else(|| data.pull_requests.get(&number));
                pull_request
                    .filter(|_| !data.unknown.contains(&number))
                    .map(|pull_request| pull_request_node(data, number, pull_request))
            } else {
                let behind = data.issues_behind.get(&number);
                let issue = behind.or_else(|| data.issues.get(&number));
                issue
                    .filter(|_| !data.unknown.contains(&number))
                    .map(|issue| node(data, number, issue, query))
            };
            if value.is_none() {
                errors.push(json!({ "type": "NOT_FOUND", "message": "no such number" }));
            }
            repository.insert(format!("{alias}{number}"), json!(value));
        }
        Value::Object(repository)
    };
    json!({ "data": { "rateLimit": rate_limit, "repository": repository }, "errors": errors })
}

/// What only the query for the numbers of all issues and pull requests has.
const LISTING_QUERY: &str = "number } pageInfo";

/// A page of the numbers of each kind the query asks for.
fn listing_page(data: &Data, query: &str, variables: &Value) -> Value {
    let mut repository = serde_json::Map::new();
    let issues: Vec<u64> = data.issues.keys().copied().collect();
    let pull_requests: Vec<u64> = data.pull_requests.keys().copied().collect();
    for (name, numbers) in [("issues", issues), ("pullRequests", pull_requests)] {
        if !query.contains(&format!("{name}(first: 100")) {
            continue;
        }
        let numbers: Vec<_> = numbers
            .into_iter()
            .filter(|number| !data.unlisted.contains(number))
            .collect();
        let start: usize = variables[name]
            .as_str()
            .and_then(|after| after.parse().ok())
            .unwrap_or(0);
        let size = if data.listing_page == 0 {
            100
        } else {
            data.listing_page
        };
        let end = numbers.len().min(start + size);
        let nodes: Vec<_> = numbers[start..end]
            .iter()
            .map(|number| {
                let mut node = json!({ "number": number });
                if name == "issues" && query.contains("comments { totalCount }") {
                    let comments = data.comments.values();
                    let count = comments.filter(|comment| comment.issue == *number).count();
                    node["comments"] = json!({ "totalCount": count });
                }
                node
            })
            .collect();
        let page = json!({ "hasNextPage": end < numbers.len(), "endCursor": end.to_string() });
        repository.insert(name.to_owned(), json!({ "nodes": nodes, "pageInfo": page }));
    }
    Value::Object(repository)
}

/// The newest `updatedAt` of an issue, as the queries of a full sync ask it.
fn newest(data: &Data) -> Value {
    let newest = data.issues.values().map(|issue| &issue.updated_at).max();
    let nodes: Vec<_> = newest
        .map(|at| json!({ "updatedAt": at }))
        .into_iter()
        .collect();
    json!({ "nodes": nodes })
}

/// A page of the full sync of issues.
fn issue_page(data: &Data, query: &str, variables: &Value) -> Value {
    let after = cursor(variables);
    let nodes: Vec<_> = data
        .issues
        .iter()
        .skip(after)
        .take(1)
        .map(|(number, issue)| node(data, *number, issue, query))
        .collect();
    let mut repository = json!({
        "newest": newest(data),
        "issues": {
            "nodes": nodes,
            "pageInfo": {
                "hasNextPage": after + 1 < data.issues.len(),
                "endCursor": (after + 1).to_string(),
            },
        },
    });
    // Only what the query asks for.
    if let Some(Value::Object(fields)) = &data.repository {
        for (field, value) in fields {
            if query.contains(field.as_str()) {
                repository[field] = value.clone();
            }
        }
    }
    repository
}

/// A further page of the labels or the Projects of one number.
fn further_page(data: &Data, query: &str, variables: &Value) -> Value {
    let number = variables["number"].as_u64().unwrap_or(0);
    let after = cursor(variables);
    let page = if query.contains("page: projectItems") {
        project_page(&data.issues[&number].projects, after)
    } else if query.contains("item: pullRequest(") {
        label_page(data, &data.pull_requests[&number].labels, after)
    } else {
        label_page(data, &data.issues[&number].labels, after)
    };
    json!({ "item": { "page": page } })
}

fn cursor(variables: &Value) -> usize {
    variables["after"]
        .as_str()
        .and_then(|after| after.parse().ok())
        .unwrap_or(0)
}

fn refusal_error(refusal: Refusal) -> Value {
    let item = json!([
        "repository",
        "issues",
        "nodes",
        0,
        "projectItems",
        "nodes",
        0
    ]);
    match refusal {
        Refusal::Query | Refusal::FieldScope => insufficient_scopes(),
        Refusal::Field => forbidden(&json!(["repository", "i1", "projectItems"])),
        Refusal::Item => forbidden(&item),
        Refusal::ItemSignOn => {
            let mut error = forbidden(&item);
            error["extensions"]["saml_failure"] = json!(true);
            error
        }
    }
}

fn insufficient_scopes() -> Value {
    json!({
        "type": "INSUFFICIENT_SCOPES",
        "locations": [{ "line": 4, "column": 5 }],
        "message": "Your token has not been granted the required scopes to execute this query. \
                    The 'projectItems' field requires one of the following scopes: \
                    ['read:project'], but your token has only been granted the: ['repo'] scopes.",
    })
}

/// One Project per page, to exercise the pagination.
fn project_page(projects: &[(&str, u64, Option<&str>)], after: usize) -> Value {
    let nodes: Vec<_> = projects
        .iter()
        .skip(after)
        .take(1)
        .map(|(owner, number, status)| {
            json!({
                "project": { "number": number, "owner": { "login": owner } },
                "fieldValueByName": status.map(|name| json!({ "name": name })),
            })
        })
        .collect();
    json!({
        "nodes": nodes,
        "pageInfo": {
            "hasNextPage": after + 1 < projects.len(),
            "endCursor": (after + 1).to_string(),
        },
    })
}

/// The label created as `name`, as GraphQL answers it.
fn fake_label(data: &Data, name: &str) -> Value {
    let mut label = json!({
        "id": format!("LA_{name}"),
        "name": name,
        "color": "ededed",
        "description": (name == "a").then_some("The first"),
    });
    let changes = data.label_changes.get(name).and_then(Value::as_object);
    for (field, value) in changes.into_iter().flatten() {
        label[field] = value.clone();
    }
    label
}

fn label_page(data: &Data, labels: &[String], after: usize) -> Value {
    let nodes: Vec<_> = labels
        .iter()
        .skip(after)
        .take(1)
        .map(|name| fake_label(data, name))
        .collect();
    json!({
        "nodes": nodes,
        "pageInfo": {
            "hasNextPage": after + 1 < labels.len(),
            "endCursor": (after + 1).to_string(),
        },
    })
}

/// The issue as `query` asks for it.
fn node(data: &Data, number: u64, issue: &FakeIssue, query: &str) -> Value {
    let link = |(name, number): &(String, u64)| {
        let (owner, repo) = name.split_once('/').unwrap_or(("o", name));
        json!({ "number": number, "repository": { "name": repo, "owner": { "login": owner } } })
    };
    let links = |links: &[(String, u64)]| {
        let nodes: Vec<_> = links.iter().map(link).collect();
        json!({ "nodes": nodes, "pageInfo": { "hasNextPage": false } })
    };
    let author = if issue.bot_author {
        json!({ "__typename": "Bot", "login": "dependabot", "id": "BOT_1" })
    } else {
        json!({ "__typename": "User", "login": "octocat", "id": "U_1", "name": "The Octocat" })
    };
    let hubot = json!({ "__typename": "User", "id": "U_2", "login": "hubot", "name": null });
    let mut node = json!({
        "id": format!("I_{number}"),
        "number": number,
        "title": issue.title,
        "body": issue.body,
        "state": if issue.open { "OPEN" } else { "CLOSED" },
        "stateReason": (!issue.open).then_some("NOT_PLANNED"),
        "createdAt": "2026-11-01T00:00:00Z",
        "updatedAt": issue.updated_at,
        "closedAt": "2026-11-02T00:00:00Z",
        "author": author,
        "milestone": {
            "number": 1,
            "title": "M001",
            "description": "First release",
            "dueOn": "2027-01-31T00:00:00Z",
        },
        "labels": label_page(data, &issue.labels, 0),
        "assignees": { "nodes": [hubot], "pageInfo": { "hasNextPage": false } },
        "parent": issue.parent.as_ref().map(link),
        "subIssues": links(&issue.sub_issues),
        "blockedBy": links(&issue.blocked_by),
    });
    if query.contains("projectItems(") {
        node["projectItems"] = project_page(&issue.projects, 0);
        match data.projects_refused {
            Some(Refusal::Item | Refusal::ItemSignOn) => {
                if let Some(item) = node["projectItems"]["nodes"].get_mut(0) {
                    *item = Value::Null;
                }
            }
            Some(_) => node["projectItems"] = Value::Null,
            None => {}
        }
    }
    node
}

fn link(name: &str, number: u64) -> Value {
    let (owner, repo) = name.split_once('/').unwrap_or(("o", name));
    json!({ "number": number, "repository": { "name": repo, "owner": { "login": owner } } })
}

fn pull_request_node(data: &Data, number: u64, pull_request: &FakePullRequest) -> Value {
    let closes: Vec<_> = pull_request
        .closes
        .iter()
        .map(|(name, number)| link(name, *number))
        .collect();
    let done = pull_request.state != "OPEN";
    json!({
        "id": format!("PR_{number}"),
        "number": number,
        "title": format!("feat: pull request {number}"),
        "state": pull_request.state,
        "isDraft": false,
        "headRefName": format!("feat/{number}-x"),
        "baseRefName": "main",
        "reviewDecision": "APPROVED",
        "url": format!("https://github.com/o/r/pull/{number}"),
        "createdAt": "2026-11-01T00:00:00Z",
        "updatedAt": pull_request.updated_at,
        "closedAt": done.then_some(&pull_request.updated_at),
        "mergedAt": (pull_request.state == "MERGED").then_some(&pull_request.updated_at),
        "author": { "__typename": "User", "login": "octocat", "id": "U_1", "name": "The Octocat" },
        "labels": label_page(data, &pull_request.labels, 0),
        "closingIssuesReferences": { "nodes": closes, "pageInfo": { "hasNextPage": false } },
    })
}

#[derive(Clone)]
struct FakeEnvironment {
    variables: BTreeMap<String, String>,
    /// (host, account or `None` for the active one) to token.
    gh: BTreeMap<(String, Option<String>), String>,
    gh_calls: RefCell<Vec<(String, Option<String>)>>,
    config: PathBuf,
    servers: BTreeMap<String, String>,
    now: Cell<SystemTime>,
    /// How far each look at the clock moves it.
    tick: Duration,
    refresh_wait: Duration,
    /// What it is instead from the second time it is asked on.
    later_wait: Option<Duration>,
    waits_asked: Cell<usize>,
    /// Told when a refresh is about to ask GitHub.
    asking: Option<mpsc::Sender<()>>,
}

impl FakeEnvironment {
    fn new(directory: &Path, servers: &[(&str, &FakeGitHub)]) -> Self {
        Self {
            variables: BTreeMap::new(),
            gh: BTreeMap::new(),
            gh_calls: RefCell::default(),
            config: directory.join("config.toml"),
            servers: servers
                .iter()
                .map(|(host, server)| ((*host).to_owned(), server.url.clone()))
                .collect(),
            // 2026-12-20T00:00:00Z
            now: Cell::new(UNIX_EPOCH + Duration::from_hours(499_368)),
            tick: Duration::ZERO,
            refresh_wait: Duration::from_mins(1),
            later_wait: None,
            waits_asked: Cell::new(0),
            asking: None,
        }
    }

    fn set(mut self, name: &str, value: &str) -> Self {
        self.variables.insert(name.to_owned(), value.to_owned());
        self
    }

    fn account(mut self, host: &str, name: Option<&str>, token: &str) -> Self {
        let key = (host.to_owned(), name.map(str::to_owned));
        self.gh.insert(key, token.to_owned());
        self
    }

    fn wait(&self, seconds: u64) {
        self.now.set(self.now.get() + Duration::from_secs(seconds));
    }
}

impl Environment for FakeEnvironment {
    fn var(&self, name: &str) -> Option<String> {
        self.variables.get(name).cloned()
    }

    fn gh_token(&self, host: &str, user: Option<&str>) -> Result<Token, String> {
        let key = (host.to_owned(), user.map(str::to_owned));
        self.gh_calls.borrow_mut().push(key.clone());
        self.gh
            .get(&key)
            .map(Token::new)
            .ok_or_else(|| "no oauth token found".to_owned())
    }

    fn config_file(&self) -> Option<PathBuf> {
        Some(self.config.clone())
    }

    fn api(&self, host: &str) -> Api {
        if let Some(asking) = &self.asking {
            // Nobody listens any more after the first refresh.
            let _ = asking.send(());
        }
        // An unknown host has an address nothing listens on.
        let url = self
            .servers
            .get(host)
            .map_or("http://127.0.0.1:1", String::as_str);
        Api {
            rest: url.to_owned(),
            graphql: format!("{url}/graphql"),
        }
    }

    fn now(&self) -> SystemTime {
        let now = self.now.get();
        self.now.set(now + self.tick);
        now
    }

    fn refresh_wait(&self) -> Duration {
        let before = self.waits_asked.replace(self.waits_asked.get() + 1);
        self.later_wait
            .filter(|_| before > 0)
            .unwrap_or(self.refresh_wait)
    }
}

/// A repository `o/r` on a fake github.com with the issues 1 to 3.
struct Fixture {
    root: TempDir,
    server: FakeGitHub,
    environment: FakeEnvironment,
}

impl Fixture {
    fn new() -> std::io::Result<Self> {
        let root = TempDir::new()?;
        let server = FakeGitHub::start("secret-token")?;
        for number in 1..=3 {
            server.data().issues.insert(number, fake_issue(number));
        }
        server.data().events.push((10, 1));
        let environment = FakeEnvironment::new(&root.0, &[("github.com", &server)])
            .set("GH_TOKEN", "secret-token");
        Ok(Self {
            root,
            server,
            environment,
        })
    }

    fn mirror(&self) -> pinax::Result<Mirror> {
        Mirror::open_in(&self.root.0, "github.com", "o", "r")
    }

    /// A refresh more than N seconds after the last one.
    fn refresh(&self) -> Result<Refresh, Box<dyn Error + Send + Sync>> {
        self.environment.wait(31);
        let mut mirror = self.mirror()?;
        Ok(mirror.refresh_in(&self.environment, &RefreshOptions::default())?)
    }

    /// The first sync and the refresh that learns the `ETag` of the issues.
    fn synced() -> Result<Self, Box<dyn Error + Send + Sync>> {
        let fixture = Self::new()?;
        fixture.refresh()?;
        fixture.refresh()?;
        fixture.server.take_requests();
        Ok(fixture)
    }
}

fn reference(repo: &str, number: u64) -> IssueRef {
    IssueRef {
        repo: repo.to_owned(),
        number,
    }
}

fn methods(requests: &[Request]) -> Vec<(&str, u16)> {
    requests
        .iter()
        .map(|request| (request.method.as_str(), request.status))
        .collect()
}

#[test]
fn the_first_refresh_stores_every_issue_with_its_links() -> TestResult {
    let fixture = Fixture::new()?;
    if let Some(issue) = fixture.server.data().issues.get_mut(&2) {
        issue.sub_issues = vec![("r".to_owned(), 3), ("o/Other".to_owned(), 4)];
        issue.blocked_by = vec![("r".to_owned(), 1), ("stranger/r".to_owned(), 5)];
    }

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Full);
    let mirror = fixture.mirror()?;
    assert!(mirror.issue(1)?.is_some() && mirror.issue(3)?.is_some());
    let issue = mirror.issue(2)?.ok_or("issue 2 is missing")?;
    assert_eq!(issue.body, "body 2");
    assert_eq!(issue.author.as_deref(), Some("octocat"));
    assert_eq!(issue.state, State::Closed);
    assert_eq!(issue.state_reason.as_deref(), Some("not_planned"));
    assert_eq!(issue.milestone.as_deref(), Some("M001"));
    assert_eq!(issue.labels, ["a", "b"]);
    assert_eq!(issue.assignees, ["hubot"]);
    assert_eq!(issue.created_at, "2026-11-01T00:00:00Z");
    assert_eq!(issue.closed_at.as_deref(), Some("2026-11-02T00:00:00Z"));
    assert_eq!(issue.sub_issues, [reference("other", 4), reference("r", 3)]);
    assert_eq!(
        issue.blocked_by,
        [reference("r", 1), reference("stranger/r", 5)]
    );
    Ok(())
}

fn label(name: &str, color: &str, description: Option<&str>) -> Label {
    Label {
        id: format!("LA_{name}"),
        name: name.to_owned(),
        color: color.to_owned(),
        description: description.map(str::to_owned),
    }
}

#[test]
fn a_refresh_stores_the_details_gh_prints() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.server.data().label_changes = [("b", json!({ "color": "d73a4a" }))].into();

    fixture.refresh()?;

    let shown = fixture
        .mirror()?
        .show(2)?
        .result
        .ok_or("issue 2 is missing")?;
    let issue = shown.issue;
    assert_eq!(issue.node_id.as_deref(), Some("I_2"));
    assert_eq!(
        issue.author_details,
        Some(Actor {
            id: "U_1".to_owned(),
            login: "octocat".to_owned(),
            name: Some("The Octocat".to_owned()),
            is_bot: false,
        })
    );
    assert_eq!(
        issue.milestone_details,
        Some(IssueMilestone {
            number: 1,
            title: "M001".to_owned(),
            description: Some("First release".to_owned()),
            due_on: Some("2027-01-31T00:00:00Z".to_owned()),
        })
    );
    // The second label comes from a further page.
    assert_eq!(
        issue.label_details,
        [
            label("a", "ededed", Some("The first")),
            label("b", "d73a4a", None)
        ]
    );
    assert_eq!(
        issue.assignee_details,
        [Actor {
            id: "U_2".to_owned(),
            login: "hubot".to_owned(),
            name: None,
            is_bot: false,
        }]
    );
    Ok(())
}

#[test]
fn an_author_that_is_a_bot_has_the_bot_flag() -> TestResult {
    let fixture = Fixture::new()?;
    if let Some(issue) = fixture.server.data().issues.get_mut(&1) {
        issue.bot_author = true;
    }

    fixture.refresh()?;

    let issue = fixture.mirror()?.issue(1)?.ok_or("issue 1 is missing")?;
    assert_eq!(issue.author.as_deref(), Some("dependabot"));
    assert_eq!(
        issue.author_details,
        Some(Actor {
            id: "BOT_1".to_owned(),
            login: "dependabot".to_owned(),
            name: None,
            is_bot: true,
        })
    );
    Ok(())
}

#[test]
fn a_change_on_a_page_of_labels_that_came_without_an_etag_is_seen() -> TestResult {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        // "a" and "b" are on the second page.
        data.labels = (1..=100).map(|number| format!("l{number}")).collect();
        data.labels.extend(["a".to_owned(), "b".to_owned()]);
        data.without_etag = Some("/labels?per_page=100&page=2");
    }
    fixture.refresh()?;
    fixture.server.data().label_changes = [("a", json!({ "color": "0e8a16" }))].into();

    fixture.refresh()?;

    let issue = fixture.mirror()?.issue(1)?.ok_or("issue 1 is missing")?;
    assert_eq!(issue.label_details[0].color, "0e8a16");
    Ok(())
}

/// The labels of issue 1 and of pull request 4.
fn stored_labels(fixture: &Fixture) -> Result<[Vec<Label>; 2], Box<dyn Error + Send + Sync>> {
    let mirror = fixture.mirror()?;
    let issue = mirror.issue(1)?.ok_or("issue 1 is missing")?;
    let names: Vec<_> = issue
        .label_details
        .iter()
        .map(|label| &label.name)
        .collect();
    assert_eq!(issue.labels.iter().collect::<Vec<_>>(), names);
    let pull_request = mirror.pull_request(4)?.result;
    let pull_request = pull_request.ok_or("pull request 4 is missing")?;
    Ok([issue.label_details, pull_request.labels])
}

/// A synced fixture whose pull request 4 has the labels of the issues.
fn synced_with_labels() -> Result<Fixture, Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::new()?;
    fixture
        .server
        .data()
        .pull_requests
        .insert(4, fake_pull_request("2026-12-01T00:00:00Z"));
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    Ok(fixture)
}

/// The status of each request for the labels.
fn label_requests(fixture: &Fixture) -> Vec<u16> {
    fixture
        .server
        .take_requests()
        .iter()
        .filter(|request| request.path.contains("/labels?"))
        .map(|request| request.status)
        .collect()
}

#[test]
fn a_renamed_recolored_and_redescribed_label_shows_after_the_next_refresh() -> TestResult {
    let fixture = synced_with_labels()?;
    let before = [
        label("a", "ededed", Some("The first")),
        label("b", "ededed", None),
    ];
    assert_eq!(stored_labels(&fixture)?, [before.clone(), before]);
    // A label change does not move `updated_at` of its issues.
    fixture.server.data().label_changes = [
        ("a", json!({ "name": "z", "description": null })),
        (
            "b",
            json!({ "color": "0e8a16", "description": "The second" }),
        ),
    ]
    .into();

    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

    let requests = fixture.server.take_requests();
    assert_eq!(
        methods(&requests),
        [
            ("GET", 304),
            ("GET", 304),
            ("GET", 304),
            ("GET", 304),
            ("GET", 200)
        ]
    );
    let after = [
        label("b", "0e8a16", Some("The second")),
        Label {
            name: "z".to_owned(),
            ..label("a", "ededed", None)
        },
    ];
    assert_eq!(stored_labels(&fixture)?, [after.clone(), after.clone()]);
    fixture.refresh()?;
    assert_eq!(label_requests(&fixture), [304]);
    assert_eq!(stored_labels(&fixture)?, [after.clone(), after]);
    Ok(())
}

#[test]
fn two_labels_that_swap_their_names_are_both_changed() -> TestResult {
    let fixture = synced_with_labels()?;
    fixture.server.data().label_changes =
        [("a", json!({ "name": "b" })), ("b", json!({ "name": "a" }))].into();

    fixture.refresh()?;

    let swapped = [
        Label {
            name: "a".to_owned(),
            ..label("b", "ededed", None)
        },
        Label {
            name: "b".to_owned(),
            ..label("a", "ededed", Some("The first"))
        },
    ];
    assert_eq!(stored_labels(&fixture)?, [swapped.clone(), swapped]);
    Ok(())
}

#[test]
fn a_label_takes_the_name_of_one_whose_id_is_unknown_or_deleted() -> TestResult {
    for id in ["NULL", "'LA_deleted'"] {
        let fixture = synced_with_labels()?;
        let path = fixture.mirror()?.path().to_owned();
        rusqlite::Connection::open(path)?.execute_batch(&format!(
            "UPDATE issue_label SET id = {id} WHERE name = 'b'"
        ))?;
        {
            let mut data = fixture.server.data();
            data.labels = vec!["a".to_owned()];
            data.label_changes = [("a", json!({ "name": "b" }))].into();
        }

        fixture.refresh()?;

        let issue = fixture.mirror()?.issue(1)?.ok_or("issue 1 is missing")?;
        assert_eq!(issue.labels, ["b"], "{id}");
        assert_eq!(issue.label_details[0].id, "LA_a", "{id}");
    }
    Ok(())
}

#[test]
fn a_label_renamed_during_a_full_resync_is_stored_with_its_new_name() -> TestResult {
    let fixture = synced_with_labels()?;
    // The pull request is answered with the old name, the issues and the list of
    // the labels with the new one.
    fixture.server.data().after_pull_requests = Some(|data| {
        data.label_changes = [("a", json!({ "name": "z" }))].into();
    });
    fixture.environment.wait(7 * 24 * 60 * 60);

    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);

    for labels in stored_labels(&fixture)? {
        let names: Vec<_> = labels.iter().map(|label| label.name.as_str()).collect();
        assert_eq!(names, ["b", "z"]);
    }
    // The full resync kept the `ETag` of the labels.
    fixture.server.take_requests();
    fixture.refresh()?;
    assert_eq!(label_requests(&fixture), [304]);
    Ok(())
}

#[test]
fn a_failed_refresh_leaves_a_renamed_label_to_the_next_one() -> TestResult {
    let fixture = synced_with_labels()?;
    {
        let mut data = fixture.server.data();
        data.label_changes = [("a", json!({ "name": "z" }))].into();
        data.broken = vec!["comments"];
    }
    assert!(fixture.refresh().is_err());
    assert_eq!(stored_labels(&fixture)?[0][0].name, "a");

    fixture.server.data().broken.clear();
    forced(&fixture, &fixture.environment, "r")?;

    assert_eq!(stored_labels(&fixture)?[0][1].name, "z");
    Ok(())
}

#[test]
fn labels_over_several_pages_are_asked_for_by_page_and_a_later_one_is_seen() -> TestResult {
    let fixture = Fixture::new()?;
    // With "a" and "b" a full page, which the empty one follows.
    let more = (3..=100).map(|number| format!("l{number}"));
    fixture.server.data().labels.extend(more);
    fixture.refresh()?;
    assert_eq!(label_requests(&fixture), [200, 200]);

    fixture.refresh()?;
    assert_eq!(label_requests(&fixture), [304, 304]);

    // The first page stays as it was.
    fixture.server.data().labels.push("c".to_owned());
    fixture.refresh()?;
    assert_eq!(label_requests(&fixture), [304, 200, 200, 200]);
    fixture.refresh()?;
    assert_eq!(label_requests(&fixture), [304, 304]);
    Ok(())
}

fn fake_repository(default_branch: Option<&str>) -> Value {
    json!({
        "id": "R_kgDOWab3Tw",
        "name": "R",
        "nameWithOwner": "O/R",
        "url": "https://github.com/O/R",
        "owner": { "id": "MDQ6VXNlcjE=", "login": "O" },
        "defaultBranchRef": default_branch.map(|name| json!({ "name": name })),
    })
}

fn repository_info(default_branch: Option<&str>) -> RepositoryInfo {
    RepositoryInfo {
        id: "R_kgDOWab3Tw".to_owned(),
        name: "R".to_owned(),
        name_with_owner: "O/R".to_owned(),
        url: "https://github.com/O/R".to_owned(),
        owner_id: "MDQ6VXNlcjE=".to_owned(),
        owner_login: "O".to_owned(),
        default_branch: default_branch.map(str::to_owned),
    }
}

#[test]
fn a_full_resync_stores_the_repository_and_an_incremental_refresh_keeps_it() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.server.data().repository = Some(fake_repository(Some("main")));
    assert_eq!(fixture.mirror()?.repository()?, None);

    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);
    let main = Some(repository_info(Some("main")));
    assert_eq!(fixture.mirror()?.repository()?, main);

    // A renamed default branch is seen by the next full resync only.
    fixture.server.data().repository = Some(fake_repository(Some("trunk")));
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(fixture.mirror()?.repository()?, main);

    fixture.environment.wait(7 * 24 * 60 * 60);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);
    let trunk = Some(repository_info(Some("trunk")));
    assert_eq!(fixture.mirror()?.repository()?, trunk);
    Ok(())
}

#[test]
fn a_repository_without_a_branch_is_stored_and_an_incomplete_answer_is_not() -> TestResult {
    let fixture = Fixture::new()?;
    let mut incomplete = fake_repository(Some("main"));
    incomplete["owner"] = Value::Null;
    fixture.server.data().repository = Some(incomplete);
    // The issues are stored all the same.
    fixture.refresh()?;
    assert_eq!(fixture.mirror()?.repository()?, None);
    assert!(fixture.mirror()?.issue(1)?.is_some());

    fixture.server.data().repository = Some(fake_repository(None));
    fixture.environment.wait(7 * 24 * 60 * 60);
    fixture.refresh()?;
    assert_eq!(fixture.mirror()?.repository()?, Some(repository_info(None)));
    Ok(())
}

/// What GitHub answers a token without `Contents: read` for a private
/// repository: the data, and this error for the default branch.
fn forbidden(path: &Value) -> Value {
    json!({
        "type": "FORBIDDEN",
        "path": path,
        "extensions": { "saml_failure": false },
        "message": "Resource not accessible by personal access token",
    })
}

#[test]
fn a_default_branch_the_token_cannot_read_does_not_fail_the_full_resync() -> TestResult {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        data.repository = Some(fake_repository(None));
        data.page_errors = vec![forbidden(&json!(["repository", "defaultBranchRef"]))];
    }

    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);

    let mirror = fixture.mirror()?;
    // One issue per page: each page came with the error.
    assert!(mirror.issue(1)?.is_some());
    assert!(mirror.issue(2)?.is_some());
    assert_eq!(mirror.repository()?, Some(repository_info(None)));
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    Ok(())
}

#[test]
fn an_error_of_another_field_still_fails_the_full_resync() -> TestResult {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        data.repository = Some(fake_repository(None));
        data.page_errors = vec![
            forbidden(&json!(["repository", "defaultBranchRef"])),
            forbidden(&json!(["repository", "issues", "nodes", 0, "blockedBy"])),
        ];
    }
    assert!(fixture.refresh().is_err());
    assert!(fixture.mirror()?.issue(1)?.is_none());

    // An error that names no field may be about any of them.
    fixture.server.data().page_errors = vec![json!({ "message": "Something went wrong" })];
    assert!(fixture.refresh().is_err());
    Ok(())
}

#[test]
fn a_store_of_schema_version_10_gets_the_repository_with_its_next_refresh() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().repository = Some(fake_repository(Some("main")));
    let path = fixture.mirror()?.path().to_owned();
    rusqlite::Connection::open(path)?.execute_batch(
        "DROP TABLE project_items;
         ALTER TABLE refresh_state DROP COLUMN project_scope;
         DROP TABLE repository;
         PRAGMA user_version = 10;",
    )?;

    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);

    let main = Some(repository_info(Some("main")));
    assert_eq!(fixture.mirror()?.repository()?, main);
    Ok(())
}

/// Takes a store of version 12 back to version 7, before it kept the details,
/// the search index, the pull requests, the repository and the Projects.
const TO_VERSION_7: &str = "
    DROP TABLE project_items;
    ALTER TABLE refresh_state DROP COLUMN project_scope;
    DROP TABLE repository;
    DROP TABLE closes;
    DROP TABLE pull_request_label;
    DROP TABLE pull_request;
    DROP TABLE issue_search;
    ALTER TABLE issue DROP COLUMN node_id;
    ALTER TABLE issue DROP COLUMN author_id;
    ALTER TABLE issue DROP COLUMN author_name;
    ALTER TABLE issue DROP COLUMN author_is_bot;
    ALTER TABLE issue DROP COLUMN milestone_number;
    ALTER TABLE issue DROP COLUMN milestone_description;
    ALTER TABLE issue DROP COLUMN milestone_due_on;
    ALTER TABLE issue_label DROP COLUMN id;
    ALTER TABLE issue_label DROP COLUMN color;
    ALTER TABLE issue_label DROP COLUMN description;
    ALTER TABLE issue_assignee DROP COLUMN id;
    ALTER TABLE issue_assignee DROP COLUMN name;
    ALTER TABLE issue_assignee DROP COLUMN is_bot;
    PRAGMA user_version = 7;";

#[test]
fn a_store_of_schema_version_7_gets_the_details_with_its_next_refresh() -> TestResult {
    let fixture = Fixture::synced()?;
    let path = fixture.mirror()?.path().to_owned();
    rusqlite::Connection::open(path)?.execute_batch(TO_VERSION_7)?;

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Full);
    let issue = fixture.mirror()?.issue(2)?.ok_or("issue 2 is missing")?;
    assert_eq!(issue.node_id.as_deref(), Some("I_2"));
    Ok(())
}

#[test]
fn nothing_changed_costs_five_conditional_calls_and_no_query() -> TestResult {
    let fixture = Fixture::synced()?;

    let refresh = fixture.refresh()?;

    let requests = fixture.server.take_requests();
    assert_eq!(methods(&requests), [("GET", 304); 5]);
    assert!(
        requests
            .iter()
            .all(|request| request.if_none_match.is_some())
    );
    assert!(requests[0].path.starts_with("/repos/o/r/issues/events?"));
    assert!(
        requests[1].path.starts_with("/repos/o/r/issues?state=all&")
            && requests[1].path.ends_with("&since=2026-12-01T00:00:03Z"),
        "{}",
        requests[1].path
    );
    assert!(
        requests[2].path.starts_with("/repos/o/r/issues/comments?"),
        "{}",
        requests[2].path
    );
    assert_eq!(
        requests[3].path,
        "/repos/o/r/milestones?state=all&per_page=100&page=1"
    );
    assert_eq!(requests[4].path, "/repos/o/r/labels?per_page=100&page=1");
    assert_eq!(refresh.outcome, Outcome::Incremental);
    assert_eq!(
        refresh.cost,
        Cost {
            rest_calls: 5,
            rest_not_modified: 5,
            graphql_points: 0,
            ..Cost::default()
        }
    );
    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    assert!(
        log.ends_with(&format!(
            "\tgithub.com/o/r\t5\t0\t5\t-{UNCOUNTED}\tmax-age\n"
        )),
        "unexpected log: {log}"
    );
    Ok(())
}

#[test]
fn two_changed_issues_cost_five_calls_and_one_query() -> TestResult {
    let fixture = Fixture::synced()?;
    for number in [1, 2] {
        if let Some(issue) = fixture.server.data().issues.get_mut(&number) {
            issue.body = format!("new {number}");
            issue.updated_at = format!("2026-12-10T00:00:0{number}Z");
            issue.labels = vec!["c".to_owned()];
            issue.blocked_by = vec![("r".to_owned(), 3)];
        }
    }

    let refresh = fixture.refresh()?;

    let requests = fixture.server.take_requests();
    assert_eq!(
        methods(&requests),
        [
            ("GET", 304),
            ("GET", 200),
            ("GET", 304),
            ("GET", 304),
            ("GET", 304),
            ("POST", 200)
        ]
    );
    assert_eq!(
        refresh.cost,
        Cost {
            rest_calls: 5,
            rest_not_modified: 4,
            graphql_points: 1,
            ..Cost::default()
        }
    );
    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    assert!(
        log.ends_with(&format!(
            "\tgithub.com/o/r\t5\t1\t4\tissues:1{UNCOUNTED}\tmax-age\n"
        )),
        "unexpected log: {log}"
    );
    let mirror = fixture.mirror()?;
    for number in [1, 2] {
        let issue = mirror.issue(number)?.ok_or("an issue is missing")?;
        assert_eq!(issue.body, format!("new {number}"));
        assert_eq!(issue.labels, ["c"]);
        assert_eq!(issue.blocked_by, [reference("r", 3)]);
    }
    // One page: the watermark stays.
    assert_eq!(
        mirror.sync_state()?.since.as_deref(),
        Some("2026-12-01T00:00:03Z")
    );
    Ok(())
}

#[test]
fn the_counts_of_the_last_answers_follow_the_other_columns_of_the_log() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        data.counted = true;
        if let Some(issue) = data.issues.get_mut(&1) {
            issue.body = "new".to_owned();
            issue.updated_at = "2026-12-10T00:00:01Z".to_owned();
        }
    }

    let refresh = fixture.refresh()?;

    // Five lists, whichever is answered last, then the query of the issue and
    // that of its further labels.
    let count = |used, remaining| {
        Some(Count {
            limit: 5000,
            used,
            remaining,
            reset: 1_798_000_000,
        })
    };
    assert_eq!(refresh.cost.core, count(5, 4995));
    assert_eq!(refresh.cost.graphql, count(102, 4898));
    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    let columns = "\tissues:1\tlogin-env\t5000\t5\t4995\t2026-12-23T04:26:40Z\
                   \t5000\t102\t4898\t2026-12-23T04:26:40Z\tmax-age\n";
    assert!(log.ends_with(columns), "{log}");
    let cost = fixture.mirror()?.status()?.last_cost.ok_or("no cost")?;
    assert_eq!(cost.core.map(|core| core.remaining), Some(4995));
    assert_eq!(cost.graphql.map(|graphql| graphql.remaining), Some(4898));
    Ok(())
}

#[test]
fn a_refused_refresh_logs_the_count_of_the_refusal() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().refusals = vec![Refused::new(
        "/issues/events",
        403,
        &quota_headers("core", 5000),
        "API rate limit exceeded for user ID 1",
    )];

    assert!(fixture.refresh().is_err());

    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    let columns = "\tlogin-env\t5000\t5000\t0\t2026-12-23T04:26:40Z\t\t\t\t\tmax-age\n";
    assert!(log.ends_with(columns), "{log}");
    Ok(())
}

#[test]
fn headers_that_state_no_whole_count_leave_the_columns_empty() -> TestResult {
    let without_used = "x-ratelimit-resource: core\r\nx-ratelimit-limit: 5000\r\n\
                        x-ratelimit-remaining: 4999\r\nx-ratelimit-reset: 1798000000\r\n";
    // After the year 9999, no time of a log.
    let far = quota_headers("core", 1).replace("1798000000", "300000000000");
    for headers in [
        without_used.to_owned(),
        far,
        quota_headers("search", 1),
        quota_headers("core", 1).replace("limit: 5000", "limit: many"),
    ] {
        let fixture = Fixture::synced()?;
        fixture.server.data().headers.clone_from(&headers);

        let refresh = fixture.refresh()?;

        assert_eq!((refresh.cost.core, refresh.cost.graphql), (None, None));
        let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
        assert!(
            log.ends_with(&format!("{UNCOUNTED}\tmax-age\n")),
            "{headers}: {log}"
        );
    }
    Ok(())
}

#[test]
fn the_log_names_the_kind_of_the_token_and_never_the_token() -> TestResult {
    for (variable, token, kind) in [
        (Some("GH_TOKEN"), "ghs_installation", "app"),
        (Some("GITHUB_TOKEN"), "ghp_personal", "login-env"),
        (None, "gho_of_gh", "login"),
    ] {
        let root = TempDir::new()?;
        let server = FakeGitHub::start(token)?;
        server.data().issues.insert(1, fake_issue(1));
        let environment = FakeEnvironment::new(&root.0, &[("github.com", &server)]);
        let environment = match variable {
            Some(variable) => environment.set(variable, token),
            None => environment.account("github.com", None, token),
        };
        let mut mirror = Mirror::open_in(&root.0, "github.com", "o", "r")?;

        mirror.refresh_in(&environment, &RefreshOptions::default())?;

        let log = fs::read_to_string(root.0.join("refresh/2026-12-20.tsv"))?;
        assert_eq!(log.split('\t').nth(6), Some(kind), "{log}");
        assert!(!log.contains(token), "{log}");
    }
    Ok(())
}

#[test]
fn status_reads_the_last_cost_from_a_line_with_four_five_six_and_sixteen_columns() -> TestResult {
    let fixture = Fixture::new()?;
    let directory = fixture.root.0.join("refresh");
    fs::create_dir_all(&directory)?;
    let mirror = fixture.mirror()?;

    for (columns, rest_calls) in [
        ("4\t1", 4),
        ("6\t1\t2", 6),
        ("8\t1\t2\tissues:6", 8),
        ("9\t1\t2\t-\tlogin\t\t\t\t\t\t\t\t\tmarked", 9),
    ] {
        fs::write(
            directory.join("2026-12-20.tsv"),
            format!("2026-12-20T00:00:00Z\tgithub.com/o/r\t{columns}\n"),
        )?;

        let cost = mirror.status()?.last_cost.ok_or("no cost")?;

        assert_eq!((cost.rest_calls, cost.graphql_points), (rest_calls, 1));
        // A line of an older pinax has no counts of GitHub.
        assert_eq!((cost.core, cost.graphql), (None, None));
    }
    Ok(())
}

#[test]
fn a_link_change_that_only_shows_in_the_events_is_read() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        if let Some(issue) = data.issues.get_mut(&1) {
            issue.sub_issues = vec![("r".to_owned(), 2)];
        }
        data.events.push((11, 1));
    }

    fixture.refresh()?;

    let issue = fixture.mirror()?.issue(1)?.ok_or("issue 1 is missing")?;
    assert_eq!(issue.sub_issues, [reference("r", 2)]);
    Ok(())
}

#[test]
fn a_parent_in_the_same_or_another_repository_is_stored() -> TestResult {
    let fixture = Fixture::new()?;
    for (number, parent) in [(1, "r"), (2, "o/Other"), (3, "stranger/r")] {
        if let Some(issue) = fixture.server.data().issues.get_mut(&number) {
            issue.parent = Some((parent.to_owned(), 7));
        }
    }

    fixture.refresh()?;

    let mirror = fixture.mirror()?;
    for (number, parent) in [(1, "r"), (2, "other"), (3, "stranger/r")] {
        let issue = mirror.issue(number)?.ok_or("an issue is missing")?;
        assert_eq!(issue.parent, Some(reference(parent, 7)));
    }
    Ok(())
}

#[test]
fn a_parent_added_and_removed_is_read_from_the_events() -> TestResult {
    let fixture = Fixture::synced()?;
    // Neither change moves `updated_at`: only the event of the child names it.
    let change = |event: u64, parent: Option<(String, u64)>| {
        let mut data = fixture.server.data();
        if let Some(issue) = data.issues.get_mut(&2) {
            issue.parent = parent;
        }
        data.events.push((event, 2));
    };
    let parent = || -> Result<Option<IssueRef>, Box<dyn Error + Send + Sync>> {
        let issue = fixture.mirror()?.issue(2)?.ok_or("issue 2 is missing")?;
        Ok(issue.parent)
    };

    change(11, Some(("r".to_owned(), 1)));
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(parent()?, Some(reference("r", 1)));

    change(12, None);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(parent()?, None);
    Ok(())
}

#[test]
fn a_store_of_schema_version_5_gets_the_parents_with_its_next_refresh() -> TestResult {
    let fixture = Fixture::synced()?;
    if let Some(issue) = fixture.server.data().issues.get_mut(&2) {
        issue.parent = Some(("r".to_owned(), 1));
    }
    let path = fixture.mirror()?.path().to_owned();
    let connection = rusqlite::Connection::open(path)?;
    connection.execute_batch(TO_VERSION_7)?;
    connection.execute_batch(
        "DROP TABLE milestone;
         ALTER TABLE issue DROP COLUMN parent_repo;
         ALTER TABLE issue DROP COLUMN parent_number;
         PRAGMA user_version = 5;",
    )?;

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Full);
    let issue = fixture.mirror()?.issue(2)?.ok_or("issue 2 is missing")?;
    assert_eq!(issue.parent, Some(reference("r", 1)));
    Ok(())
}

#[test]
fn new_events_are_read_over_pages_down_to_the_last_one_seen() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        data.events_per_page = 1;
        data.events.extend([(11, 2), (12, 3)]);
        for number in [2, 3] {
            if let Some(issue) = data.issues.get_mut(&number) {
                issue.body = "by event".to_owned();
            }
        }
    }

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    // Three event pages, down to event 10, the issues, the comments, the
    // milestones and the labels.
    assert_eq!(refresh.cost.rest_calls, 7);
    let mirror = fixture.mirror()?;
    for number in [2, 3] {
        assert_eq!(mirror.issue(number)?.ok_or("missing")?.body, "by event");
    }
    Ok(())
}

#[test]
fn new_events_beyond_one_page_of_30_are_all_read() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        if let Some(issue) = data.issues.get_mut(&2) {
            issue.body = "by event".to_owned();
        }
        // The oldest new event, which alone names issue 2, is the 31st.
        data.events.push((11, 2));
        data.events.extend((12..=41).map(|id| (id, 1)));
    }

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    let pages: Vec<_> = fixture
        .server
        .take_requests()
        .into_iter()
        .filter(|request| list(&request.path) == Some("events"))
        .map(|request| request.path)
        .collect();
    assert_eq!(
        pages,
        [
            "/repos/o/r/issues/events?per_page=30",
            "/repos/o/r/issues/events?per_page=30&page=2"
        ]
    );
    let issue = fixture.mirror()?.issue(2)?.ok_or("issue 2 is missing")?;
    assert_eq!(issue.body, "by event");
    Ok(())
}

#[test]
fn about_1000_new_events_are_read_and_more_than_34_pages_are_not() -> TestResult {
    for (new, outcome) in [(1000, Outcome::Incremental), (1021, Outcome::Full)] {
        let fixture = Fixture::synced()?;
        let events = (11..11 + new).map(|id| (id, 1));
        fixture.server.data().events.extend(events);

        assert_eq!(fixture.refresh()?.outcome, outcome, "{new}");

        let pages = fixture
            .server
            .take_requests()
            .iter()
            .filter(|request| list(&request.path) == Some("events"))
            .count();
        assert_eq!(pages, 34, "{new}");
    }
    Ok(())
}

#[test]
fn changed_issues_beyond_one_page_of_30_are_all_read() -> TestResult {
    // The list also names the issue of the watermark: 30 and 31 entries.
    for (new, second_page, since) in [
        (29, false, "2026-12-01T00:00:03Z"),
        (30, true, "2026-12-10T00:00:33Z"),
    ] {
        let fixture = Fixture::synced()?;
        let numbers = 4..4 + new;
        {
            let mut data = fixture.server.data();
            for number in numbers.clone() {
                data.issues.insert(number, fake_issue(number));
                update_issue(&mut data, number, &format!("2026-12-10T00:00:{number:02}Z"));
            }
        }

        fixture.refresh()?;

        let pages: Vec<_> = fixture
            .server
            .take_requests()
            .into_iter()
            .filter(|request| list(&request.path) == Some("issues"))
            .map(|request| request.path)
            .collect();
        assert_eq!(pages.len(), 1 + usize::from(second_page), "{pages:?}");
        assert!(pages[0].contains("&per_page=30&"), "{pages:?}");
        let mirror = fixture.mirror()?;
        for number in numbers {
            assert!(mirror.issue(number)?.is_some(), "{new}: {number}");
        }
        assert_eq!(mirror.sync_state()?.since.as_deref(), Some(since), "{new}");
    }
    Ok(())
}

#[test]
fn a_store_with_the_etags_of_pages_of_100_refreshes_incrementally() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut mirror = fixture.mirror()?;
        let mut state = mirror.sync_state()?;
        state.etags = state
            .etags
            .into_iter()
            .map(|(url, etag)| {
                let old = if url.contains("/milestones?") {
                    url
                } else {
                    url.replace("per_page=30", "per_page=100")
                };
                (old, etag)
            })
            .collect();
        mirror.write_sync_state(&state)?;
    }

    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    let first = fixture.server.take_requests();
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    let second = fixture.server.take_requests();

    for name in ["events", "issues"] {
        let request = asked_list(&first, name)?;
        assert!(request.path.contains("per_page=30"), "{}", request.path);
        assert_eq!(request.if_none_match, None, "{name}");
        assert_eq!(asked_list(&second, name)?.status, 304, "{name}");
    }
    Ok(())
}

/// The trigger of the last line of the refresh log.
fn last_trigger(fixture: &Fixture) -> Result<String, Box<dyn Error + Send + Sync>> {
    let log = refresh_log(fixture)?;
    let line = log.lines().last().ok_or("an empty log")?;
    let (_, trigger) = line.rsplit_once('\t').ok_or("a line without columns")?;
    Ok(trigger.to_owned())
}

/// Of several causes a full resync wins over forced, forced over marked and
/// marked over the age. Each copy here is older than `max-age`.
#[test]
fn each_refresh_logs_its_trigger() -> TestResult {
    let options = |force, full| RefreshOptions {
        force,
        full,
        ..RefreshOptions::default()
    };
    // The options, a mark of an issue, one of the repository, a full resync
    // that is due.
    for (options, marked, all, due, trigger) in [
        (options(false, false), false, false, false, "max-age"),
        (options(false, false), true, false, false, "marked"),
        (options(true, false), true, false, false, "forced"),
        (options(true, true), true, false, false, "full:requested"),
        (options(true, false), true, true, false, "full:all-marked"),
        (options(true, false), true, false, true, "full:due"),
        (options(false, false), false, false, true, "full:due"),
    ] {
        let fixture = Fixture::synced()?;
        let mut mirror = fixture.mirror()?;
        if marked {
            mirror.mark_stale(&[2])?;
        }
        if all {
            mirror.mark_all_stale()?;
        }
        if due {
            let mut state = mirror.sync_state()?;
            state.last_full_resync = Some("2026-12-01T00:00:00Z".to_owned());
            mirror.write_sync_state(&state)?;
        }
        fixture.environment.wait(31);

        mirror.refresh_in(&fixture.environment, &options)?;

        assert_eq!(last_trigger(&fixture)?, trigger);
    }
    Ok(())
}

#[test]
fn too_many_new_events_cause_a_full_resync() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        change_everything(&mut data);
        data.issues.remove(&3);
        data.events_per_page = 1;
        data.events.extend((12..=50).map(|id| (id, 1)));
    }

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Full);
    // 34 pages of events and the four lists that are dropped, then the
    // comments, the milestones and the labels in full.
    assert_eq!(refresh.cost.rest_calls, 41);
    assert_eq!(last_trigger(&fixture)?, "full:incomplete-events");
    assert_changed(&fixture)?;
    let mirror = fixture.mirror()?;
    assert_eq!(mirror.issue(3)?, None);
    let state = mirror.sync_state()?;
    assert_eq!(state.since.as_deref(), Some("2026-12-10T00:00:00Z"));
    assert_eq!(
        state.last_full_resync.as_deref(),
        Some("2026-12-20T00:01:33Z")
    );
    Ok(())
}

/// Issue 1 is edited and gets a comment, issue 2 gets a sub-issue, which only
/// an event tells, and there is a first milestone.
fn change_everything(data: &mut Data) {
    if let Some(issue) = data.issues.get_mut(&1) {
        "edited".clone_into(&mut issue.body);
        "2026-12-10T00:00:00Z".clone_into(&mut issue.updated_at);
    }
    if let Some(issue) = data.issues.get_mut(&2) {
        issue.sub_issues = vec![("r".to_owned(), 1)];
    }
    data.events.push((11, 2));
    data.comments.insert(1, fake_comment(1, 4));
    data.milestones = vec![fake_milestone(1, "M001")];
    data.label_changes = [("b", json!({ "color": "0e8a16" }))].into();
}

/// The copy has all of [`change_everything`].
fn assert_changed(fixture: &Fixture) -> TestResult {
    let mirror = fixture.mirror()?;
    assert_eq!(mirror.issue(1)?.ok_or("no issue 1")?.body, "edited");
    let parent = mirror.issue(2)?.ok_or("no issue 2")?;
    assert_eq!(parent.sub_issues, [reference("r", 1)]);
    // Of the issues only the list of the labels tells it, and a test may remove
    // the one that is not read again.
    if let Some(unread) = mirror.issue(3)? {
        assert_eq!(unread.label_details[1].color, "0e8a16");
    }
    assert_eq!(bodies(fixture, 1)?, ["comment 4"]);
    assert_eq!(milestones(fixture)?, [(1, "M001".to_owned(), State::Open)]);
    Ok(())
}

#[test]
fn an_incremental_refresh_asks_for_its_five_lists_at_the_same_time() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        change_everything(&mut data);
        data.pace = Some(Pace::new(Order::Together));
    }

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    assert_eq!(refresh.cost.rest_calls, 5);
    assert_changed(&fixture)
}

#[test]
fn a_change_between_two_of_the_lists_is_read_now_or_by_the_next_refresh() -> TestResult {
    for first in LISTS {
        for second in LISTS.into_iter().filter(|second| *second != first) {
            let fixture = Fixture::synced()?;
            let order = Order::ChangeBetween(first, second, change_everything);
            fixture.server.data().pace = Some(Pace::new(order));

            fixture
                .refresh()
                .map_err(|error| format!("{first}, {second}: {error}"))?;
            fixture.server.data().pace = None;
            let next = fixture.refresh()?;

            assert_eq!(next.outcome, Outcome::Incremental);
            assert_changed(&fixture).map_err(|error| format!("{first}, {second}: {error}"))?;
        }
    }
    Ok(())
}

#[test]
fn an_issue_keeps_a_milestone_that_the_list_did_not_have_yet() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        data.milestones = vec![fake_milestone(2, "M002")];
        let order = Order::ChangeBetween("milestones", "issues", |data| {
            change_everything(data);
            data.milestones.push(fake_milestone(2, "M002"));
        });
        data.pace = Some(Pace::new(order));
    }
    let milestone = || -> Result<Option<String>, Box<dyn Error + Send + Sync>> {
        Ok(fixture.mirror()?.issue(1)?.ok_or("no issue 1")?.milestone)
    };
    let (one, two) = (
        (1, "M001".to_owned(), State::Open),
        (2, "M002".to_owned(), State::Open),
    );

    fixture.refresh()?;
    assert_eq!(milestones(&fixture)?, std::slice::from_ref(&two));
    assert_eq!(milestone()?.as_deref(), Some("M001"));

    fixture.server.data().pace = None;
    fixture.refresh()?;
    assert_eq!(milestones(&fixture)?, [one, two]);
    assert_eq!(milestone()?.as_deref(), Some("M001"));
    Ok(())
}

#[test]
fn one_list_that_fails_leaves_the_copy_and_logs_all_five_requests() -> TestResult {
    for broken in LISTS {
        let fixture = Fixture::synced()?;
        {
            let mut data = fixture.server.data();
            change_everything(&mut data);
            data.broken = vec![broken];
        }
        let copy = || -> Result<_, Box<dyn Error + Send + Sync>> {
            let mirror = fixture.mirror()?;
            Ok((
                mirror.sync_state()?,
                mirror.issue(1)?,
                mirror.issue(2)?,
                mirror.issue(3)?,
                bodies(&fixture, 1)?,
                mirror.milestones()?.result,
            ))
        };
        let before = copy()?;

        assert!(fixture.refresh().is_err(), "{broken}");

        assert_eq!(copy()?, before, "{broken}");
        assert_eq!(fixture.server.take_requests().len(), 5, "{broken}");
        let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
        let columns =
            "\tgithub.com/o/r\t5\t0\t0\tissues:1,events:1,comments:1,milestones:1,labels:1";
        assert!(
            log.ends_with(&format!("{columns}{UNCOUNTED}\tmax-age\n")),
            "{log}"
        );
        // The watermarks of the events and the comments did not move either.
        fixture.server.data().broken.clear();
        fixture.refresh()?;
        assert_changed(&fixture)?;
    }
    Ok(())
}

#[test]
fn of_several_failed_lists_the_first_one_is_reported() -> TestResult {
    let fixture = Fixture::synced()?;
    for (first, path) in [
        "/issues/events?",
        "/issues?",
        "/issues/comments?",
        "/milestones?",
        "/labels?",
    ]
    .into_iter()
    .enumerate()
    {
        fixture.server.data().broken = LISTS[first..].to_vec();

        // Forced: each failure pauses the host.
        let Err(error) = forced(&fixture, &fixture.environment, "r") else {
            return Err("a refresh with a broken list succeeded".into());
        };

        assert!(error.to_string().contains(path), "{path}: {error}");
    }
    Ok(())
}

#[test]
fn a_full_resync_removes_an_issue_the_server_no_longer_returns() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().issues.remove(&2);
    let full = RefreshOptions {
        full: true,
        ..RefreshOptions::default()
    };

    let refresh = fixture.mirror()?.refresh_in(&fixture.environment, &full)?;

    assert_eq!(refresh.outcome, Outcome::Full);
    let mirror = fixture.mirror()?;
    assert_eq!(mirror.issue(2)?, None);
    assert!(mirror.issue(1)?.is_some() && mirror.issue(3)?.is_some());
    Ok(())
}

#[test]
fn a_full_resync_runs_every_7_days() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().issues.remove(&2);

    fixture.environment.wait((7 * 24 - 1) * 60 * 60);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    fixture.environment.wait(60 * 60);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);

    assert_eq!(fixture.mirror()?.issue(2)?, None);
    Ok(())
}

#[test]
fn a_refresh_within_n_seconds_makes_no_call() -> TestResult {
    let mut fixture = Fixture::synced()?;
    // Without the variable, a refresh that asks would have to run gh.
    fixture.environment.variables.clear();
    fixture.environment.wait(29);

    let refresh = fixture
        .mirror()?
        .refresh_in(&fixture.environment, &RefreshOptions::default())?;

    assert_eq!(refresh.outcome, Outcome::Skipped);
    assert_eq!(refresh.cost, Cost::default());
    assert!(fixture.server.take_requests().is_empty());
    assert!(fixture.environment.gh_calls.borrow().is_empty());
    Ok(())
}

#[test]
fn force_and_a_shorter_n_ask_again_at_once() -> TestResult {
    let fixture = Fixture::synced()?;

    for options in [
        RefreshOptions {
            force: true,
            ..RefreshOptions::default()
        },
        RefreshOptions {
            min_age: Duration::ZERO,
            ..RefreshOptions::default()
        },
    ] {
        let refresh = fixture
            .mirror()?
            .refresh_in(&fixture.environment, &options)?;

        assert_eq!(refresh.outcome, Outcome::Incremental);
    }
    Ok(())
}

#[test]
fn the_poll_interval_of_github_is_respected() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().poll_intervals = BTreeMap::from([("issues", 60), ("comments", 120)]);
    fixture.refresh()?;

    assert_eq!(fixture.refresh()?.outcome, Outcome::Skipped);
    fixture.environment.wait(120);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    Ok(())
}

#[test]
fn the_cost_of_each_run_is_appended_to_the_log_of_the_day() -> TestResult {
    let fixture = Fixture::new()?;

    fixture.refresh()?;
    fixture.refresh()?;

    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    // Full: the events, the comments, the milestones and the labels, three pages
    // of issues, three further pages of their labels and one page of pull
    // requests.
    assert_eq!(
        log,
        format!(
            "2026-12-20T00:00:31Z\tgithub.com/o/r\t4\t7\t0\tevents:1,comments:1,milestones:1,labels:1{UNCOUNTED}\tfull:first-sync\n\
             2026-12-20T00:01:02Z\tgithub.com/o/r\t5\t0\t3\tissues:1,comments:1{UNCOUNTED}\tmax-age\n"
        )
    );
    Ok(())
}

/// The charged requests of the last line of the refresh log, after checking
/// that their counts add up to what `cost` says GitHub charged.
fn charged(fixture: &Fixture, cost: Cost) -> Result<String, Box<dyn Error + Send + Sync>> {
    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    let column = log
        .lines()
        .last()
        .and_then(|line| line.split('\t').nth(5))
        .ok_or("no sixth column")?;
    let mut sum = 0;
    for part in column.split(',') {
        let (_, count) = part.split_once(':').ok_or("not a count")?;
        sum += count.parse::<u64>()?;
    }
    assert_eq!(sum, cost.rest_calls - cost.rest_not_modified, "{column}");
    Ok(column.to_owned())
}

/// Every list has more than one page, and issue 1 has a blocker elsewhere.
fn paged_and_blocked(data: &mut Data) {
    (
        data.issues_per_page,
        data.events_per_page,
        data.comments_per_page,
    ) = (1, 1, 1);
    data.comments.insert(2, fake_comment(2, 5));
    if let Some(issue) = data.issues.get_mut(&1) {
        issue.open = true;
        issue.blocked_by = vec![("other".to_owned(), 7)];
    }
    data.elsewhere
        .insert("o/other/issues/7".to_owned(), ("open", None));
}

#[test]
fn the_log_names_the_charged_requests_of_an_incremental_refresh() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        change_everything(&mut data);
        paged_and_blocked(&mut data);
        data.events.push((12, 1));
        if let Some(issue) = data.issues.get_mut(&2) {
            "2026-12-10T00:00:01Z".clone_into(&mut issue.updated_at);
        }
    }

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    // Two issues, two new events and two comments, one on each page.
    assert_eq!(
        charged(&fixture, refresh.cost)?,
        "issues:3,events:3,comments:2,milestones:1,labels:1,blockers:1"
    );
    Ok(())
}

#[test]
fn the_log_names_the_charged_requests_of_a_full_resync() -> TestResult {
    let fixture = Fixture::new()?;
    paged_and_blocked(&mut fixture.server.data());
    fixture.server.data().comments.insert(1, fake_comment(1, 4));

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Full);
    // The events of a full resync are their first page alone; the issues come
    // with GraphQL.
    assert_eq!(
        charged(&fixture, refresh.cost)?,
        "events:1,comments:2,milestones:1,labels:1,blockers:1"
    );
    Ok(())
}

#[test]
fn a_request_without_an_answer_counts_as_charged() -> TestResult {
    let mut fixture = Fixture::synced()?;
    fixture
        .environment
        .servers
        .insert("github.com".to_owned(), "http://127.0.0.1:1".to_owned());

    assert!(fixture.refresh().is_err());

    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    let columns = "\tgithub.com/o/r\t5\t0\t0\tissues:1,events:1,comments:1,milestones:1,labels:1";
    assert!(
        log.ends_with(&format!("{columns}{UNCOUNTED}\tmax-age\n")),
        "{log}"
    );
    Ok(())
}

fn files(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files(&path)?);
        } else {
            found.push(path);
        }
    }
    Ok(found)
}

#[test]
fn no_token_appears_in_the_store_or_the_log() -> TestResult {
    let fixture = Fixture::new()?;
    let mut mirror = fixture.mirror()?;

    mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;

    // The mirror is still open, so the WAL is checked too.
    let files = files(&fixture.root.0)?;
    assert!(files.iter().any(|path| path.ends_with("store.db-wal")));
    assert!(files.iter().any(|path| path.ends_with("2026-12-20.tsv")));
    for file in files {
        let content = fs::read(&file)?;
        assert!(
            !content.windows(12).any(|part| part == b"secret-token"),
            "{}",
            file.display()
        );
    }
    Ok(())
}

/// Refreshes `o/r` on `host` against a new server that accepts `token` only.
fn refresh_with(
    host: &str,
    token: &str,
    account: Option<&str>,
    config: &str,
    environment: impl FnOnce(FakeEnvironment) -> FakeEnvironment,
) -> TestResult {
    let root = TempDir::new()?;
    let server = FakeGitHub::start(token)?;
    let environment = environment(FakeEnvironment::new(&root.0, &[(host, &server)]));
    fs::write(&environment.config, config)?;
    let options = RefreshOptions {
        account: account.map(str::to_owned),
        ..RefreshOptions::default()
    };

    Mirror::open_in(&root.0, host, "O", "r")?.refresh_in(&environment, &options)?;

    let requests = server.take_requests();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|request| request.authorization == format!("Bearer {token}"))
    );
    Ok(())
}

/// Each host with a variable that holds its token.
const HOST_VARIABLES: [(&str, &str); 3] = [
    ("github.com", "GH_TOKEN"),
    ("github.com", "GITHUB_TOKEN"),
    ("ghe.test", "GH_ENTERPRISE_TOKEN"),
];

#[test]
fn the_account_of_the_caller_wins_over_every_other_source() -> TestResult {
    for (host, variable) in HOST_VARIABLES {
        let config = format!("[accounts]\n\"{host}\" = \"configured\"\n");
        refresh_with(host, "of-caller", Some("caller"), &config, |environment| {
            environment
                .set(variable, "of-variable")
                .account(host, Some("caller"), "of-caller")
                .account(host, Some("configured"), "of-config")
                .account(host, None, "of-active")
        })?;
    }
    Ok(())
}

#[test]
fn a_token_variable_wins_over_the_configured_account() -> TestResult {
    for (host, variable) in HOST_VARIABLES {
        let config = format!("[accounts]\n\"{host}\" = \"configured\"\n");
        refresh_with(host, "of-variable", None, &config, |environment| {
            environment
                .set(variable, "of-variable")
                .account(host, Some("configured"), "of-config")
                .account(host, None, "of-active")
        })?;
    }
    Ok(())
}

#[test]
fn the_configured_account_wins_over_the_active_account() -> TestResult {
    for (host, other_host_variable) in [
        ("github.com", "GH_ENTERPRISE_TOKEN"),
        ("ghe.test", "GH_TOKEN"),
    ] {
        let config = format!("[accounts]\n\"{host}\" = \"configured\"\n");
        refresh_with(host, "of-config", None, &config, |environment| {
            environment
                // Variables of other hosts do not count.
                .set(other_host_variable, "of-variable")
                .account(host, Some("configured"), "of-config")
                .account(host, None, "of-active")
        })?;
    }
    Ok(())
}

#[test]
fn the_more_specific_config_key_wins() -> TestResult {
    refresh_with(
        "github.com",
        "of-owner",
        None,
        "[accounts]\n\"github.com\" = \"host\"\n\"github.com/o\" = \"owner\"\n",
        |environment| {
            environment
                .account("github.com", Some("host"), "of-host")
                .account("github.com", Some("owner"), "of-owner")
        },
    )
}

#[test]
fn the_token_variables_win_over_the_active_account() -> TestResult {
    let other = "[accounts]\n\"elsewhere\" = \"configured\"\n";
    for (host, variable) in HOST_VARIABLES {
        refresh_with(host, "of-variable", None, other, |environment| {
            environment
                .set(variable, "of-variable")
                .account(host, None, "of-active")
        })?;
    }
    Ok(())
}

#[test]
fn the_active_account_is_the_last_source() -> TestResult {
    refresh_with("github.com", "of-active", None, "", |environment| {
        environment
            // Variables of other hosts and empty ones do not count.
            .set("GH_ENTERPRISE_TOKEN", "of-enterprise")
            .set("GH_TOKEN", "")
            .account("github.com", None, "of-active")
    })
}

#[test]
fn an_unknown_account_is_an_error_without_a_fallback() -> TestResult {
    let fixture = Fixture::new()?;
    let options = RefreshOptions {
        account: Some("nobody".to_owned()),
        ..RefreshOptions::default()
    };

    let result = fixture.mirror()?.refresh_in(&fixture.environment, &options);

    let Err(error) = result else {
        return Err("an unknown account was accepted".into());
    };
    assert_eq!(
        error.to_string(),
        "no token for the account \"nobody\" on github.com: no oauth token found"
    );
    assert!(fixture.server.take_requests().is_empty());
    Ok(())
}

#[test]
fn a_broken_config_file_is_an_error_without_a_fallback() -> TestResult {
    let mut fixture = Fixture::new()?;
    fixture.environment.variables.clear();
    fs::write(&fixture.environment.config, "[accounts]\nbroken")?;

    let result = fixture.refresh();

    assert!(result.is_err());
    assert!(fixture.server.take_requests().is_empty());
    Ok(())
}

#[test]
fn a_token_of_one_host_is_never_sent_to_another() -> TestResult {
    let root = TempDir::new()?;
    let github = FakeGitHub::start("of-github")?;
    let enterprise = FakeGitHub::start("of-enterprise")?;
    let environment = FakeEnvironment::new(
        &root.0,
        &[("github.com", &github), ("ghe.test", &enterprise)],
    )
    .set("GH_TOKEN", "of-github")
    .set("GITHUB_TOKEN", "of-github")
    .account("ghe.test", None, "of-enterprise");
    for host in ["github.com", "ghe.test"] {
        Mirror::open_in(&root.0, host, "o", "r")?
            .refresh_in(&environment, &RefreshOptions::default())?;
    }

    for (server, token) in [(&github, "of-github"), (&enterprise, "of-enterprise")] {
        let requests = server.take_requests();
        assert!(!requests.is_empty());
        for request in requests {
            assert_eq!(request.authorization, format!("Bearer {token}"));
        }
    }
    assert_eq!(
        *environment.gh_calls.borrow(),
        [("ghe.test".to_owned(), None)]
    );
    Ok(())
}

#[test]
fn a_next_page_on_another_server_gets_no_request() -> TestResult {
    for list in LISTS {
        let fixture = Fixture::synced()?;
        let other = FakeGitHub::start("secret-token")?;
        {
            let mut data = fixture.server.data();
            change_everything(&mut data);
            data.next_link = Some((list, format!("<{}/more>; rel=\"next\"", other.url)));
        }

        let result = fixture.refresh();

        assert!(result.is_err(), "{list}");
        assert!(other.take_requests().is_empty(), "{list}");
    }
    Ok(())
}

/// A server on `https://127.0.0.1` with a certificate no system trusts. The
/// thread answers with the bytes it read after the handshake.
#[expect(
    deprecated,
    reason = "the ring provider, as pinax uses it, lacks post-quantum key exchange"
)]
fn untrusted_tls_server() -> std::io::Result<(String, thread::JoinHandle<Vec<u8>>)> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let invalid = |error: &dyn std::fmt::Display| std::io::Error::other(error.to_string());
    let certificate = CertificateDer::from_pem_slice(include_bytes!("../tls/untrusted.crt.pem"))
        .map_err(|error| invalid(&error))?;
    let key = PrivateKeyDer::from_pem_slice(include_bytes!("../tls/untrusted.key.pem"))
        .map_err(|error| invalid(&error))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| invalid(&error))?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .map_err(|error| invalid(&error))?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("https://{}", listener.local_addr()?);
    let handle = thread::spawn(move || {
        let mut received = Vec::new();
        if let Ok((stream, _)) = listener.accept()
            && let Ok(connection) = rustls::ServerConnection::new(Arc::new(config))
        {
            let mut tls = rustls::StreamOwned::new(connection, stream);
            // The handshake fails when the client refuses the certificate.
            let _ = tls.read_to_end(&mut received);
        }
        received
    });
    Ok((url, handle))
}

#[test]
fn a_certificate_the_system_does_not_trust_is_refused() -> TestResult {
    let root = TempDir::new()?;
    let (url, server) = untrusted_tls_server()?;
    let mut environment = FakeEnvironment::new(&root.0, &[]).set("GH_TOKEN", "secret-token");
    environment.servers.insert("github.com".to_owned(), url);

    let result = Mirror::open_in(&root.0, "github.com", "o", "r")?
        .refresh_in(&environment, &RefreshOptions::default());

    let Err(error) = result else {
        return Err("a refresh against an untrusted certificate succeeded".into());
    };
    assert!(error.to_string().contains("certificate"), "{error}");
    let received = server.join().map_err(|_| "the server panicked")?;
    assert!(received.is_empty(), "the server read a request");
    Ok(())
}

#[test]
fn a_connection_not_established_after_5_s_is_an_outage() -> TestResult {
    let root = TempDir::new()?;
    // It takes the connection and never answers the TLS handshake.
    let silent = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("https://{}", silent.local_addr()?);
    let mut environment = FakeEnvironment::new(&root.0, &[]).set("GH_TOKEN", "secret-token");
    environment.servers.insert("github.com".to_owned(), url);

    let started = std::time::Instant::now();
    let result = Mirror::open_in(&root.0, "github.com", "o", "r")?
        .refresh_in(&environment, &RefreshOptions::default());

    let Err(error) = result else {
        return Err("a refresh without a connection succeeded".into());
    };
    assert!(error.is_outage(), "{error}");
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(4), "{waited:?}: {error}");
    // The limit of the connection ended it, not the longer one of the request.
    assert!(error.to_string().contains("timeout: connect"), "{error}");
    Ok(())
}

#[test]
fn an_account_without_access_changes_nothing() -> TestResult {
    let mut fixture = Fixture::synced()?;
    fixture.server.data().issues.remove(&2);
    let before = fixture.mirror()?.sync_state()?;
    let stored = fixture.mirror()?.issue(2)?;
    fixture
        .environment
        .variables
        .insert("GH_TOKEN".to_owned(), "other".to_owned());

    for full in [false, true] {
        fixture.environment.wait(31);
        let options = RefreshOptions {
            full,
            ..RefreshOptions::default()
        };
        let result = fixture.mirror()?.refresh_in(&fixture.environment, &options);

        let Err(error) = result else {
            return Err("a refresh without access succeeded".into());
        };
        assert!(error.to_string().contains("404"), "{error}");
    }

    let mirror = fixture.mirror()?;
    assert_eq!(mirror.sync_state()?, before);
    assert_eq!(mirror.issue(2)?, stored);
    assert!(stored.is_some());
    Ok(())
}

#[test]
fn a_marked_issue_is_read_again_although_the_copy_is_young() -> TestResult {
    let fixture = Fixture::new()?;
    let mut mirror = fixture.mirror()?;
    mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;
    // A blocker does not move `updatedAt`, and no event is added here.
    fixture
        .server
        .data()
        .issues
        .get_mut(&2)
        .ok_or("no 2")?
        .title = "[PBI] written".to_owned();
    mirror.mark_stale(&[2])?;

    let refresh = mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    assert_eq!(mirror.issue(2)?.ok_or("no 2")?.title, "[PBI] written");
    assert!(mirror.stale()?.is_empty());
    let again = mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;
    assert_eq!(again.outcome, Outcome::Skipped);
    Ok(())
}

/// Which of the queries for single issues and pull requests ask for `number`.
fn asked(requests: &[Request], number: u64) -> (bool, bool) {
    let any = |field: &str| {
        let field = format!(": {field}(number: {number})");
        requests.iter().any(|request| request.body.contains(&field))
    };
    (any("issue"), any("pullRequest"))
}

#[test]
fn a_marked_number_is_read_as_what_the_store_knows_it_to_be() -> TestResult {
    let fixture = Fixture::new()?;
    let old = "2026-12-01T00:00:00Z";
    let insert = |number| {
        let pull_request = fake_pull_request(old);
        let mut data = fixture.server.data();
        data.pull_requests.insert(number, pull_request);
    };
    insert(4);
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    // Older than the watermark and without an event: only the marks name them.
    if let Some(pull_request) = fixture.server.data().pull_requests.get_mut(&4) {
        pull_request.state = "MERGED";
    }
    insert(5);
    let mut new_issue = fake_issue(6);
    new_issue.updated_at = old.to_owned();
    fixture.server.data().issues.insert(6, new_issue);
    // GitHub does not have 99.
    fixture.mirror()?.mark_stale(&[2, 4, 5, 6, 99])?;

    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

    let requests = fixture.server.take_requests();
    assert_eq!(asked(&requests, 2), (true, false), "a stored issue");
    assert_eq!(asked(&requests, 4), (false, true), "a stored pull request");
    for unknown in [5, 6, 99] {
        assert_eq!(asked(&requests, unknown), (true, true), "{unknown}");
    }
    assert_eq!(
        pull_requests(&fixture)?,
        [(4, PullRequestState::Merged), (5, PullRequestState::Open)]
    );
    let mirror = fixture.mirror()?;
    assert!(mirror.issue(6)?.is_some());
    assert!(mirror.issue(99)?.is_none());
    assert!(mirror.stale()?.is_empty());
    Ok(())
}

#[test]
fn a_marked_pull_request_that_was_merged_brings_the_issues_it_closes() -> TestResult {
    let old = "2026-12-01T00:00:00Z";
    for (state, title) in [("MERGED", "[PBI] closed by 4"), ("OPEN", "[PBI] issue 2")] {
        let fixture = Fixture::new()?;
        fixture.refresh()?;
        fixture.refresh()?;
        fixture.server.take_requests();
        {
            // Neither the watermark nor an event names one of them.
            let mut data = fixture.server.data();
            let mut pull_request = fake_pull_request(old);
            pull_request.state = state;
            pull_request.closes = vec![
                ("r".to_owned(), 2),
                ("other".to_owned(), 3),
                ("stranger/r".to_owned(), 1),
            ];
            data.pull_requests.insert(4, pull_request);
            data.issues.get_mut(&2).ok_or("no 2")?.title = "[PBI] closed by 4".to_owned();
        }
        fixture.mirror()?.mark_stale(&[4])?;

        assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental, "{state}");

        let requests = fixture.server.take_requests();
        let merged = state == "MERGED";
        assert_eq!(asked(&requests, 2), (merged, false), "{state}");
        for elsewhere in [1, 3] {
            assert_eq!(asked(&requests, elsewhere), (false, false), "{state}");
        }
        let mirror = fixture.mirror()?;
        assert_eq!(mirror.issue(2)?.ok_or("no 2")?.title, title, "{state}");
        assert!(mirror.stale()?.is_empty(), "{state}");
    }
    Ok(())
}

#[test]
fn a_closed_issue_that_was_read_already_is_not_asked_twice() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    let mut pull_request = fake_pull_request("2026-12-01T00:00:00Z");
    pull_request.state = "MERGED";
    pull_request.closes = vec![("r".to_owned(), 2)];
    fixture.server.data().pull_requests.insert(4, pull_request);
    fixture.mirror()?.mark_stale(&[2, 4])?;

    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

    let requests = fixture.server.take_requests();
    let asking = requests
        .iter()
        .filter(|request| request.body.contains(": issue(number: 2)"))
        .count();
    assert_eq!(asking, 1);
    Ok(())
}

#[test]
fn a_marked_repository_is_read_in_full() -> TestResult {
    let fixture = Fixture::new()?;
    let mut mirror = fixture.mirror()?;
    mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;
    fixture.server.data().issues.remove(&3);
    mirror.mark_all_stale()?;

    let refresh = mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;

    assert_eq!(refresh.outcome, Outcome::Full);
    assert!(mirror.issue(3)?.is_none());
    assert!(mirror.stale()?.is_empty());
    Ok(())
}

/// A refresh at the age of the last one: the copy is young.
fn young_refresh(fixture: &Fixture) -> Result<Refresh, Box<dyn Error + Send + Sync>> {
    let mut mirror = fixture.mirror()?;
    Ok(mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?)
}

fn refresh_log(fixture: &Fixture) -> std::io::Result<String> {
    fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))
}

#[test]
fn a_young_copy_with_marked_numbers_reads_those_alone() -> TestResult {
    let fixture = Fixture::synced()?;
    let state = fixture.mirror()?.sync_state()?;
    let as_of = fixture.mirror()?.status()?.last_refresh;
    {
        let mut data = fixture.server.data();
        data.issues.get_mut(&2).ok_or("no 2")?.title = "[PBI] written".to_owned();
        let other = data.issues.get_mut(&3).ok_or("no 3")?;
        other.title = "[PBI] by somebody else".to_owned();
        other.updated_at = "2026-12-10T00:00:00Z".to_owned();
        data.events.push((11, 3));
        data.comments.insert(7, fake_comment(2, 5));
    }
    fixture.mirror()?.mark_stale(&[2])?;

    let refresh = young_refresh(&fixture)?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    let requests = fixture.server.take_requests();
    assert!(
        requests.iter().all(|request| request.method == "POST"),
        "{requests:?}"
    );
    assert_eq!(refresh.cost.rest_calls, 0);
    let line = format!(
        "\tgithub.com/o/r\t0\t{}\t0\t-{UNCOUNTED}\tmarked\n",
        refresh.cost.graphql_points
    );
    let log = refresh_log(&fixture)?;
    assert!(log.ends_with(&line), "{log}");
    let mirror = fixture.mirror()?;
    assert_eq!(mirror.issue(2)?.ok_or("no 2")?.title, "[PBI] written");
    assert_eq!(mirror.issue(3)?.ok_or("no 3")?.title, "[PBI] issue 3");
    assert!(mirror.stale()?.is_empty());
    assert_eq!(mirror.sync_state()?, state);
    assert_eq!(mirror.status()?.last_refresh, as_of);
    // A comment comes with the list of the comments alone.
    assert_eq!(mirror.comments(2)?, []);

    // The next refresh of the lists sees every change since the last one.
    fixture.refresh()?;

    let mirror = fixture.mirror()?;
    let other = mirror.issue(3)?.ok_or("no 3")?;
    assert_eq!(other.title, "[PBI] by somebody else");
    assert_eq!(mirror.comments(2)?.len(), 1);
    Ok(())
}

#[test]
fn a_young_copy_reads_a_marked_merge_with_the_issues_it_closes() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        let mut pull_request = fake_pull_request("2026-12-01T00:00:00Z");
        pull_request.state = "MERGED";
        pull_request.closes = vec![("r".to_owned(), 2)];
        data.pull_requests.insert(4, pull_request);
        data.issues.get_mut(&2).ok_or("no 2")?.title = "[PBI] closed by 4".to_owned();
    }
    fixture.mirror()?.mark_stale(&[4])?;

    young_refresh(&fixture)?;

    let requests = fixture.server.take_requests();
    assert!(
        requests.iter().all(|request| request.method == "POST"),
        "{requests:?}"
    );
    // A number the store does not know is asked for as both.
    assert_eq!(asked(&requests, 4), (true, true));
    assert_eq!(asked(&requests, 2), (true, false));
    assert_eq!(pull_requests(&fixture)?, [(4, PullRequestState::Merged)]);
    let mirror = fixture.mirror()?;
    assert_eq!(mirror.issue(2)?.ok_or("no 2")?.title, "[PBI] closed by 4");
    assert!(mirror.stale()?.is_empty());
    Ok(())
}

#[test]
fn a_marked_read_asks_the_blockers_of_what_it_read_and_keeps_the_others() -> TestResult {
    let fixture = blocked_elsewhere()?;
    fixture.refresh()?;
    let before = blockers(&fixture)?;
    fixture.server.take_requests();
    if let Some(blocker) = fixture
        .server
        .data()
        .elsewhere
        .get_mut("stranger/x/issues/8")
    {
        *blocker = ("closed", Some("completed"));
    }
    let asked_elsewhere = |fixture: &Fixture| -> Vec<String> {
        let requests = fixture.server.take_requests().into_iter();
        requests
            .filter(|request| request.method == "GET" && !request.path.starts_with("/repos/o/r/"))
            .map(|request| request.path)
            .collect()
    };

    // Issue 1 has a blocker of its own: that of issue 2 is not asked for.
    fixture.mirror()?.mark_stale(&[1])?;
    young_refresh(&fixture)?;

    assert_eq!(asked_elsewhere(&fixture), ["/repos/o/other/issues/7"]);
    assert_eq!(blockers(&fixture)?, before);

    fixture.mirror()?.mark_stale(&[2])?;
    young_refresh(&fixture)?;

    assert_eq!(asked_elsewhere(&fixture), ["/repos/stranger/x/issues/8"]);
    // The completed blocker of issue 1 kept its state: 1 is not blocked.
    assert_eq!(blockers(&fixture)?, [(3, "o/other#9".to_owned(), None)]);
    Ok(())
}

#[test]
fn whatever_asks_for_more_than_marked_numbers_reads_the_lists() -> TestResult {
    let forced = RefreshOptions {
        force: true,
        ..RefreshOptions::default()
    };
    let full = RefreshOptions {
        full: true,
        ..RefreshOptions::default()
    };
    // The options, a mark of the repository, a full resync that is due.
    for (options, all, due, outcome) in [
        (forced, false, false, Outcome::Incremental),
        (full, false, false, Outcome::Full),
        (RefreshOptions::default(), true, false, Outcome::Full),
        (RefreshOptions::default(), false, true, Outcome::Full),
    ] {
        let fixture = Fixture::synced()?;
        let mut mirror = fixture.mirror()?;
        mirror.mark_stale(&[2])?;
        if all {
            mirror.mark_all_stale()?;
        }
        if due {
            let mut state = mirror.sync_state()?;
            state.last_full_resync = Some("2026-12-01T00:00:00Z".to_owned());
            mirror.write_sync_state(&state)?;
        }

        let refresh = mirror.refresh_in(&fixture.environment, &options)?;

        assert_eq!(refresh.outcome, outcome, "{options:?} {all} {due}");
        let requests = fixture.server.take_requests();
        assert!(
            requests.iter().any(|request| list(&request.path).is_some()),
            "{options:?} {all} {due}: {requests:?}"
        );
    }
    Ok(())
}

#[test]
fn a_refused_marked_read_keeps_the_mark_starts_the_wait_and_is_logged() -> TestResult {
    let fixture = Fixture::synced()?;
    let lines = refresh_log(&fixture)?.lines().count();
    fixture.server.data().refusals = vec![Refused::new(
        ISSUE_QUERY,
        429,
        "retry-after: 600\r\n",
        "slow down",
    )];
    fixture.mirror()?.mark_stale(&[2])?;

    assert!(young_refresh(&fixture).is_err());

    let marked = fixture.mirror()?.stale()?.numbers;
    assert_eq!(marked.into_iter().collect::<Vec<_>>(), [2]);
    assert_eq!(records(&fixture, "github.com")?.len(), 1);
    let log = refresh_log(&fixture)?;
    assert_eq!(log.lines().count(), lines + 1, "{log}");
    let line = format!("\tgithub.com/o/r\t0\t0\t0\t-{UNCOUNTED}\tmarked\n");
    assert!(log.ends_with(&line), "{log}");
    fixture.server.take_requests();
    assert!(young_refresh(&fixture).is_err());
    assert!(fixture.server.take_requests().is_empty());
    Ok(())
}

#[test]
fn a_mark_set_during_a_marked_read_stays() -> TestResult {
    let fixture = Fixture::synced()?;
    let mut mirror = fixture.mirror()?;
    mirror.mark_stale(&[2])?;

    mirror.refresh_in(&WriteMeanwhile(&fixture), &RefreshOptions::default())?;

    assert!(
        fixture
            .server
            .take_requests()
            .iter()
            .all(|request| request.method == "POST")
    );
    assert_eq!(mirror.stale()?.numbers.into_iter().collect::<Vec<_>>(), [1]);
    Ok(())
}

/// Marks an issue while the refresh talks to GitHub.
struct WriteMeanwhile<'a>(&'a Fixture);

impl Environment for WriteMeanwhile<'_> {
    fn var(&self, name: &str) -> Option<String> {
        self.0.environment.var(name)
    }

    fn gh_token(&self, host: &str, user: Option<&str>) -> Result<Token, String> {
        self.0.environment.gh_token(host, user)
    }

    fn config_file(&self) -> Option<PathBuf> {
        self.0.environment.config_file()
    }

    fn api(&self, host: &str) -> Api {
        let marked = self
            .0
            .mirror()
            .and_then(|mut mirror| mirror.mark_stale(&[1]));
        assert!(marked.is_ok());
        self.0.environment.api(host)
    }

    fn now(&self) -> SystemTime {
        self.0.environment.now()
    }
}

#[test]
fn a_mark_set_during_a_refresh_stays() -> TestResult {
    let fixture = Fixture::new()?;
    let mut mirror = fixture.mirror()?;

    mirror.refresh_in(&WriteMeanwhile(&fixture), &RefreshOptions::default())?;

    assert_eq!(mirror.stale()?.numbers.into_iter().collect::<Vec<_>>(), [1]);
    Ok(())
}

/// Two refreshes that start together, each with a `Mirror` of its own, against
/// a server that answers slowly.
fn refresh_together(fixture: &Fixture) -> Result<[Refresh; 2], Box<dyn Error + Send + Sync>> {
    fixture.server.data().delay = Duration::from_millis(50);
    let root = &fixture.root.0;
    let start = Barrier::new(2);
    let refresh = |environment: FakeEnvironment| -> Result<Refresh, Box<dyn Error + Send + Sync>> {
        let mirror = Mirror::open_in(root, "github.com", "o", "r");
        start.wait();
        Ok(mirror?.refresh_in(&environment, &RefreshOptions::default())?)
    };
    thread::scope(|scope| {
        let environment = fixture.environment.clone();
        let other = scope.spawn(|| refresh(environment));
        let one = refresh(fixture.environment.clone());
        Ok([one?, other.join().map_err(|_| "a refresh panicked")??])
    })
}

/// Runs `second` while a refresh in `environment` waits for the slow server.
/// The first result is that of this refresh.
fn refresh_during<T>(
    fixture: &Fixture,
    mut environment: FakeEnvironment,
    second: impl FnOnce() -> T,
) -> Result<(pinax::sync::Result<Refresh>, T), Box<dyn Error + Send + Sync>> {
    fixture.server.data().delay = Duration::from_millis(50);
    let (sender, asking) = mpsc::channel();
    environment.asking = Some(sender);
    let mut mirror = fixture.mirror()?;
    thread::scope(|scope| {
        let first =
            scope.spawn(move || mirror.refresh_in(&environment, &RefreshOptions::default()));
        asking.recv()?;
        let second = second();
        Ok((first.join().map_err(|_| "a refresh panicked")?, second))
    })
}

fn refresh_lock(fixture: &Fixture) -> PathBuf {
    fixture.root.0.join("github.com/o/r/refresh.lock")
}

fn count(outcomes: [Refresh; 2], outcome: Outcome) -> usize {
    let same = |refresh: &&Refresh| refresh.outcome == outcome;
    outcomes.iter().filter(same).count()
}

#[test]
fn two_refreshes_of_a_marked_store_read_it_once() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.mirror()?.mark_all_stale()?;
    let log = fixture.root.0.join("refresh/2026-12-20.tsv");
    let before = fs::read_to_string(&log)?.lines().count();

    let refreshes = refresh_together(&fixture)?;

    assert_eq!(count(refreshes, Outcome::Full), 1, "{refreshes:?}");
    assert_eq!(count(refreshes, Outcome::Skipped), 1, "{refreshes:?}");
    for refresh in refreshes {
        let free = refresh.cost == Cost::default();
        assert_eq!(free, refresh.outcome == Outcome::Skipped, "{refresh:?}");
    }
    // Only a full resync lists the comments by their creation.
    let requests = fixture.server.take_requests();
    let full = |request: &&Request| request.path.contains("comments?sort=created");
    assert_eq!(requests.iter().filter(full).count(), 1);
    assert_eq!(fs::read_to_string(&log)?.lines().count(), before + 1);
    assert!(fixture.mirror()?.stale()?.is_empty());
    Ok(())
}

#[test]
fn two_refreshes_of_an_old_copy_send_one_set_of_conditional_requests() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);

    let refreshes = refresh_together(&fixture)?;

    assert_eq!(count(refreshes, Outcome::Incremental), 1, "{refreshes:?}");
    assert_eq!(count(refreshes, Outcome::Skipped), 1, "{refreshes:?}");
    assert_eq!(
        methods(&fixture.server.take_requests()),
        [("GET", 304); 5],
        "the events, the issues, the comments, the milestones and the labels"
    );
    Ok(())
}

#[test]
fn a_refresh_that_began_during_the_wait_is_not_in_the_future() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    let first = fixture.environment.clone();
    first.wait(5);
    // Its clock is before the first refresh when it starts, and after it later.
    let mut second = fixture.environment.clone();
    second.tick = Duration::from_secs(10);

    let (first, second) = refresh_during(&fixture, first, || {
        fixture
            .mirror()?
            .refresh_in(&second, &RefreshOptions::default())
    })?;

    assert_eq!(first?.outcome, Outcome::Incremental);
    assert_eq!(second?.outcome, Outcome::Skipped);
    Ok(())
}

#[test]
fn force_and_full_ask_github_after_the_wait() -> TestResult {
    let force = RefreshOptions {
        force: true,
        ..RefreshOptions::default()
    };
    let full = RefreshOptions {
        full: true,
        ..RefreshOptions::default()
    };
    for (options, outcome) in [(force, Outcome::Incremental), (full, Outcome::Full)] {
        // Never synced: without the wait, `force` would be a full resync too.
        let fixture = Fixture::new()?;

        let (first, second) = refresh_during(&fixture, fixture.environment.clone(), || {
            fixture.mirror()?.refresh_in(&fixture.environment, &options)
        })?;

        assert_eq!(first?.outcome, Outcome::Full);
        let second = second?;
        assert_eq!(second.outcome, outcome);
        assert!(second.cost.rest_calls > 0);
    }
    Ok(())
}

#[test]
fn a_mark_set_during_a_refresh_is_answered_by_the_waiting_one() -> TestResult {
    let fixture = Fixture::new()?;

    let (first, second) = refresh_during(&fixture, fixture.environment.clone(), || {
        let mut mirror = fixture.mirror()?;
        mirror.mark_stale(&[2])?;
        mirror.refresh_in(&fixture.environment, &RefreshOptions::default())
    })?;

    assert_eq!(first?.outcome, Outcome::Full);
    assert_eq!(second?.outcome, Outcome::Incremental);
    assert!(asked(&fixture.server.take_requests(), 2).0);
    assert!(fixture.mirror()?.stale()?.is_empty());
    Ok(())
}

#[test]
fn a_failed_refresh_releases_the_lock_and_the_waiting_one_asks_itself() -> TestResult {
    let fixture = Fixture::new()?;
    let refused = fixture.environment.clone().set("GH_TOKEN", "other");

    let (first, second) = refresh_during(&fixture, refused.clone(), || {
        fixture
            .mirror()?
            .refresh_in(&fixture.environment, &RefreshOptions::default())
    })?;

    assert!(first.is_err());
    assert_eq!(second?.outcome, Outcome::Full);

    refused.wait(31);
    let mut mirror = fixture.mirror()?;
    let failed = mirror.refresh_in(&refused, &RefreshOptions::default());
    assert!(failed.is_err());
    // The mirror is still open.
    fs::File::open(refresh_lock(&fixture))?.try_lock()?;
    Ok(())
}

/// Unix only: Windows does not remove a store that is open.
#[cfg(unix)]
#[test]
fn a_refresh_of_a_removed_store_creates_it_again() -> TestResult {
    let fixture = Fixture::new()?;
    let mut mirror = fixture.mirror()?;
    fixture.mirror()?.discard_unfilled()?;
    assert!(!mirror.path().exists());

    let refresh = mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;

    assert_eq!(refresh.outcome, Outcome::Full);
    assert!(fixture.mirror()?.issue(1)?.is_some());
    Ok(())
}

/// Unix only, see above.
#[cfg(unix)]
#[test]
fn a_refresh_that_waited_while_the_store_was_removed_creates_it_again() -> TestResult {
    let fixture = Fixture::new()?;
    let mut mirror = fixture.mirror()?;
    let directory = fixture.root.0.join("github.com/o/r");
    let lock = fs::File::create(refresh_lock(&fixture))?;
    lock.try_lock()?;

    let refresh = thread::scope(|scope| -> Result<_, Box<dyn Error + Send + Sync>> {
        let environment = fixture.environment.clone();
        let waiting =
            scope.spawn(move || mirror.refresh_in(&environment, &RefreshOptions::default()));
        // Long enough that it waits; if not, it finds the store gone before.
        thread::sleep(Duration::from_millis(200));
        fs::remove_dir_all(&directory)?;
        drop(lock);
        Ok(waiting.join().map_err(|_| "a refresh panicked")??)
    })?;

    assert_eq!(refresh.outcome, Outcome::Full);
    assert!(fixture.mirror()?.issue(1)?.is_some());
    Ok(())
}

/// Unix only, see above.
#[cfg(unix)]
#[test]
fn a_store_removed_during_a_refresh_is_not_reported_as_refreshed() -> TestResult {
    let fixture = Fixture::new()?;
    let directory = fixture.root.0.join("github.com/o/r");

    let (refresh, removed) = refresh_during(&fixture, fixture.environment.clone(), || {
        fs::remove_dir_all(&directory)
    })?;

    removed?;
    assert!(refresh.is_err(), "{refresh:?}");
    Ok(())
}

/// A refresh while the caller holds the refresh lock, and how often it asked
/// how long to wait for it. Every wait after the first one is allowed an hour,
/// so a refresh that returns did not take that: one that does fails here.
fn refresh_beside_the_lock(
    fixture: &mut Fixture,
) -> Result<(Refresh, usize), Box<dyn Error + Send + Sync>> {
    fixture.environment.later_wait = Some(Duration::from_hours(1));
    fixture.environment.wait(31);
    fixture.environment.waits_asked.set(0);
    let environment = fixture.environment.clone();
    let mut mirror = fixture.mirror()?;
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let refresh = mirror.refresh_in(&environment, &RefreshOptions::default());
        // Nobody listens any more once the test gave up.
        let _ = done.send((refresh, environment.waits_asked.get()));
    });
    // Ends a hang; it says nothing about how fast a refresh is.
    let (refresh, asked) = result
        .recv_timeout(Duration::from_mins(1))
        .map_err(|_| "the refresh still waits for the lock")?;
    Ok((refresh?, asked))
}

#[test]
fn a_lock_held_longer_than_the_limit_does_not_fail_the_refresh() -> TestResult {
    let mut fixture = Fixture::synced()?;
    fixture.environment.refresh_wait = Duration::from_secs(2);
    let lock = fs::File::open(refresh_lock(&fixture))?;
    lock.try_lock()?;
    let started = Instant::now();

    let (refresh, asked) = refresh_beside_the_lock(&mut fixture)?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    // One wait, not a second one after the store is written.
    assert_eq!(asked, 1);
    Ok(())
}

#[test]
fn a_first_refresh_waits_only_briefly_after_the_limit() -> TestResult {
    let mut fixture = Fixture::new()?;
    fixture.environment.refresh_wait = Duration::from_secs(2);
    fixture.mirror()?;
    let lock = fs::File::create(refresh_lock(&fixture))?;
    lock.try_lock()?;
    let started = Instant::now();

    let (refresh, asked) = refresh_beside_the_lock(&mut fixture)?;

    assert_eq!(refresh.outcome, Outcome::Full);
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    // It asked again after the store was written, was allowed an hour and did
    // not take it.
    assert_eq!(asked, 2);
    Ok(())
}

#[test]
fn a_young_copy_is_answered_without_the_lock() -> TestResult {
    let mut fixture = Fixture::synced()?;
    fixture.environment.refresh_wait = Duration::from_secs(5);
    let lock = fs::File::open(refresh_lock(&fixture))?;
    lock.try_lock()?;
    let asked = fixture.environment.waits_asked.get();

    let refresh = fixture
        .mirror()?
        .refresh_in(&fixture.environment, &RefreshOptions::default())?;

    assert_eq!(refresh.outcome, Outcome::Skipped);
    // It never asked how long to wait for the lock.
    assert_eq!(fixture.environment.waits_asked.get(), asked);
    Ok(())
}

#[test]
fn a_lock_file_that_cannot_be_used_does_not_fail_the_refresh() -> TestResult {
    let fixture = Fixture::synced()?;
    fs::remove_file(refresh_lock(&fixture))?;
    fs::create_dir(refresh_lock(&fixture))?;

    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    Ok(())
}

#[cfg(unix)]
#[test]
fn the_lock_file_is_for_the_owner_only() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::synced()?;

    let mode = fs::metadata(refresh_lock(&fixture))?.permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    Ok(())
}

/// The bodies of the stored comments of issue `number`.
fn bodies(fixture: &Fixture, number: u64) -> pinax::Result<Vec<String>> {
    let comments = fixture.mirror()?.comments(number)?;
    Ok(comments.into_iter().map(|comment| comment.body).collect())
}

#[test]
fn the_first_refresh_stores_the_comments_of_the_issues_oldest_first() -> TestResult {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        data.comments_per_page = 1;
        data.comments.insert(1, fake_comment(2, 9));
        data.comments.insert(2, fake_comment(2, 5));
        data.comments.insert(3, fake_comment(3, 7));
    }

    fixture.refresh()?;

    let mirror = fixture.mirror()?;
    assert_eq!(
        mirror.comments(2)?.first(),
        Some(&Comment {
            id: 1,
            issue: 2,
            author: Some("octocat".to_owned()),
            author_association: "MEMBER".to_owned(),
            created_at: "2026-11-01T00:00:01Z".to_owned(),
            updated_at: "2026-12-01T00:00:09Z".to_owned(),
            body: "comment 9".to_owned(),
        })
    );
    assert_eq!(bodies(&fixture, 2)?, ["comment 9", "comment 5"]);
    assert_eq!(bodies(&fixture, 3)?, ["comment 7"]);
    assert_eq!(mirror.comments(1)?, []);
    Ok(())
}

#[test]
fn new_and_edited_comments_are_read_and_a_deleted_one_goes_with_a_full_resync() -> TestResult {
    let fixture = Fixture::new()?;
    fixture
        .server
        .data()
        .comments
        .extend([(1, fake_comment(1, 1)), (2, fake_comment(1, 2))]);
    fixture.refresh()?;

    {
        let mut data = fixture.server.data();
        data.comments_per_page = 1;
        if let Some(comment) = data.comments.get_mut(&1) {
            comment.body = "edited".to_owned();
            comment.updated_at = "2026-12-10T00:00:01Z".to_owned();
        }
        let new = FakeComment {
            updated_at: "2026-12-10T00:00:02Z".to_owned(),
            ..fake_comment(1, 3)
        };
        data.comments.insert(3, new);
    }
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(bodies(&fixture, 1)?, ["edited", "comment 2", "comment 3"]);

    fixture.server.data().comments.remove(&2);
    fixture.refresh()?;
    assert_eq!(bodies(&fixture, 1)?, ["edited", "comment 2", "comment 3"]);
    let full = RefreshOptions {
        full: true,
        ..RefreshOptions::default()
    };
    fixture.mirror()?.refresh_in(&fixture.environment, &full)?;

    assert_eq!(bodies(&fixture, 1)?, ["edited", "comment 3"]);
    Ok(())
}

#[test]
fn a_comment_of_a_pull_request_is_not_stored() -> TestResult {
    let fixture = Fixture::new()?;
    let of_pull_request = |second| FakeComment {
        pull_request: true,
        ..fake_comment(900, second)
    };
    fixture.server.data().comments.insert(1, of_pull_request(1));
    fixture.refresh()?;
    fixture.server.data().comments.insert(2, of_pull_request(2));

    fixture.refresh()?;

    assert_eq!(fixture.mirror()?.comments(900)?, []);
    Ok(())
}

fn all_pull_requests() -> PullRequestsFilter {
    PullRequestsFilter {
        state: PullRequestStateFilter::All,
        ..PullRequestsFilter::default()
    }
}

/// The numbers and states of the stored pull requests, by number.
fn pull_requests(fixture: &Fixture) -> pinax::Result<Vec<(u64, PullRequestState)>> {
    let mut stored: Vec<_> = fixture
        .mirror()?
        .pull_requests(&all_pull_requests())?
        .result
        .into_iter()
        .map(|pull_request| (pull_request.number, pull_request.state))
        .collect();
    stored.sort_unstable_by_key(|(number, _)| *number);
    Ok(stored)
}

#[test]
fn a_listed_pull_request_is_stored_with_its_closing_issues_and_later_as_merged() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture
        .server
        .data()
        .pull_requests
        .insert(4, fake_pull_request("2026-12-10T00:00:00Z"));

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    let requests = fixture.server.take_requests();
    assert_eq!(
        methods(&requests),
        [
            ("GET", 304),
            ("GET", 200),
            ("GET", 304),
            ("GET", 304),
            ("GET", 304),
            ("POST", 200),
            ("POST", 200)
        ]
    );
    // The batch of pull requests and the further page of its second label.
    assert_eq!(refresh.cost.graphql_points, 2);
    let answer = fixture.mirror()?.pull_request(4)?;
    assert!(answer.as_of.is_some());
    assert_eq!(
        answer.result,
        Some(PullRequest {
            number: 4,
            node_id: "PR_4".to_owned(),
            title: "feat: pull request 4".to_owned(),
            state: PullRequestState::Open,
            is_draft: false,
            head_ref_name: "feat/4-x".to_owned(),
            base_ref_name: "main".to_owned(),
            author: Some("octocat".to_owned()),
            author_details: Some(Actor {
                id: "U_1".to_owned(),
                login: "octocat".to_owned(),
                name: Some("The Octocat".to_owned()),
                is_bot: false,
            }),
            review_decision: Some("APPROVED".to_owned()),
            url: "https://github.com/o/r/pull/4".to_owned(),
            created_at: "2026-11-01T00:00:00Z".to_owned(),
            updated_at: "2026-12-10T00:00:00Z".to_owned(),
            closed_at: None,
            merged_at: None,
            labels: vec![
                label("a", "ededed", Some("The first")),
                label("b", "ededed", None)
            ],
            closes: vec![reference("r", 1), reference("stranger/r", 5)],
        })
    );

    if let Some(pull_request) = fixture.server.data().pull_requests.get_mut(&4) {
        pull_request.state = "MERGED";
        pull_request.updated_at = "2026-12-11T00:00:00Z".to_owned();
    }
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

    let merged = fixture
        .mirror()?
        .pull_request(4)?
        .result
        .ok_or("pull request 4 is missing")?;
    assert_eq!(merged.state, PullRequestState::Merged);
    assert_eq!(merged.merged_at.as_deref(), Some("2026-12-11T00:00:00Z"));
    Ok(())
}

#[test]
fn a_pull_request_named_only_by_an_event_is_read_again() -> TestResult {
    let fixture = Fixture::new()?;
    fixture
        .server
        .data()
        .pull_requests
        .insert(4, fake_pull_request("2026-12-01T00:00:00Z"));
    fixture.refresh()?;
    fixture.refresh()?;
    {
        // A change that does not move `updated_at`.
        let mut data = fixture.server.data();
        if let Some(pull_request) = data.pull_requests.get_mut(&4) {
            pull_request.closes = vec![("r".to_owned(), 2)];
        }
        data.events.push((11, 4));
    }

    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

    let pull_request = fixture
        .mirror()?
        .pull_request(4)?
        .result
        .ok_or("pull request 4 is missing")?;
    assert_eq!(pull_request.closes, [reference("r", 2)]);
    Ok(())
}

#[test]
fn a_full_resync_reads_all_pull_requests_and_removes_one_github_no_longer_has() -> TestResult {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        data.pull_requests
            .insert(4, fake_pull_request("2026-12-01T00:00:00Z"));
        let closed = FakePullRequest {
            state: "CLOSED",
            ..fake_pull_request("2026-12-01T00:00:00Z")
        };
        data.pull_requests.insert(5, closed);
    }

    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);
    assert_eq!(
        pull_requests(&fixture)?,
        [(4, PullRequestState::Open), (5, PullRequestState::Closed)]
    );

    fixture.server.data().pull_requests.remove(&4);
    fixture.environment.wait(7 * 24 * 60 * 60);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);

    assert_eq!(pull_requests(&fixture)?, [(5, PullRequestState::Closed)]);
    Ok(())
}

#[test]
fn the_filters_of_the_issue_list_make_no_request() -> TestResult {
    let fixture = Fixture::synced()?;
    let mirror = fixture.mirror()?;
    let all = || IssuesFilter {
        state: StateFilter::All,
        ..IssuesFilter::default()
    };

    for filter in [
        IssuesFilter {
            labels: vec!["a".to_owned()],
            ..all()
        },
        IssuesFilter {
            milestone: Some("M1".to_owned()),
            ..all()
        },
        IssuesFilter {
            assignee: Some("hubot".to_owned()),
            ..all()
        },
        IssuesFilter {
            parent: Some(1),
            ..all()
        },
        IssuesFilter {
            updated_since: Some(UNIX_EPOCH),
            ..all()
        },
    ] {
        mirror.issues(&filter)?;
    }

    assert_eq!(fixture.server.take_requests().len(), 0);
    Ok(())
}

#[test]
fn no_issue_query_answers_a_pull_request_and_no_pull_request_query_an_issue() -> TestResult {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        if let Some(issue) = data.issues.get_mut(&1) {
            issue.open = true;
        }
        data.pull_requests
            .insert(4, fake_pull_request("2026-12-01T00:00:00Z"));
        data.events.push((11, 4));
    }
    fixture.refresh()?;
    fixture.refresh()?;

    let mirror = fixture.mirror()?;
    let ready: Vec<u64> = mirror
        .ready(&ReadyFilter::default())?
        .result
        .iter()
        .map(|issue| issue.number)
        .collect();
    assert_eq!(ready, [1]);
    let listed: Vec<u64> = mirror
        .issues(&IssuesFilter {
            state: StateFilter::All,
            ..IssuesFilter::default()
        })?
        .result
        .iter()
        .map(|issue| issue.number)
        .collect();
    assert_eq!(listed, [3, 2, 1]);
    assert_eq!(mirror.show(4)?.result, None);
    assert_eq!(mirror.issue(4)?, None);
    assert_eq!(pull_requests(&fixture)?, [(4, PullRequestState::Open)]);
    assert_eq!(mirror.pull_request(1)?.result, None);
    Ok(())
}

#[test]
fn a_refresh_without_a_comment_change_asks_since_the_last_one_and_gets_304() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.server.data().comments.insert(1, fake_comment(1, 4));
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();

    let refresh = fixture.refresh()?;

    let requests = fixture.server.take_requests();
    let comments = requests
        .iter()
        .find(|request| request.path.contains("/issues/comments?"))
        .ok_or("the comments were not asked")?;
    assert!(
        comments.path.ends_with("&since=2026-12-01T00:00:04Z"),
        "{}",
        comments.path
    );
    assert!(comments.if_none_match.is_some());
    assert_eq!(comments.status, 304);
    assert_eq!(refresh.cost.graphql_points, 0);
    Ok(())
}

/// The open issues 1 to 3 of `o/r`, each blocked by one issue elsewhere: 1 by a
/// completed one, 2 by an open one and 3 by one the token cannot read.
fn blocked_elsewhere() -> Result<Fixture, Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        for (number, blocker) in [(1, ("other", 7)), (2, ("Stranger/x", 8)), (3, ("other", 9))] {
            let issue = data.issues.get_mut(&number).ok_or("no issue")?;
            issue.open = true;
            issue.blocked_by = vec![(blocker.0.to_owned(), blocker.1)];
        }
        data.elsewhere = BTreeMap::from([
            ("o/other/issues/7".to_owned(), ("closed", Some("completed"))),
            ("stranger/x/issues/8".to_owned(), ("open", None)),
        ]);
    }
    Ok(fixture)
}

fn ready(fixture: &Fixture) -> pinax::Result<Vec<u64>> {
    let answer = fixture.mirror()?.ready(&ReadyFilter::default())?;
    Ok(answer.result.iter().map(|issue| issue.number).collect())
}

/// Each blocked issue with its first blocker and the state of that one.
fn blockers(fixture: &Fixture) -> pinax::Result<Vec<(u64, String, Option<State>)>> {
    let answer = fixture.mirror()?.blocked()?;
    Ok(answer
        .result
        .into_iter()
        .map(|blocked| {
            let blocker = &blocked.blockers[0];
            (blocked.issue.number, blocker.issue.clone(), blocker.state)
        })
        .collect())
}

#[test]
fn a_blocker_in_another_repository_has_its_state_without_a_store_of_it() -> TestResult {
    let fixture = blocked_elsewhere()?;

    fixture.refresh()?;

    assert_eq!(ready(&fixture)?, [1]);
    assert_eq!(
        blockers(&fixture)?,
        [
            (2, "stranger/x#8".to_owned(), Some(State::Open)),
            (3, "o/other#9".to_owned(), None),
        ]
    );
    Ok(())
}

#[test]
fn a_blocker_that_closes_later_is_seen_and_an_unchanged_one_answers_304() -> TestResult {
    let fixture = blocked_elsewhere()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    if let Some(blocker) = fixture
        .server
        .data()
        .elsewhere
        .get_mut("stranger/x/issues/8")
    {
        *blocker = ("closed", Some("completed"));
    }

    fixture.refresh()?;

    let requests = fixture.server.take_requests();
    let status = |path: &str| {
        requests
            .iter()
            .find(|request| request.path == path)
            .map(|request| request.status)
    };
    assert_eq!(status("/repos/o/other/issues/7"), Some(304));
    assert_eq!(status("/repos/stranger/x/issues/8"), Some(200));
    assert_eq!(ready(&fixture)?, [1, 2]);
    Ok(())
}

#[test]
fn a_blocker_that_is_forbidden_is_unknown_but_a_spent_quota_fails_the_refresh() -> TestResult {
    let fixture = blocked_elsewhere()?;
    fixture.refresh()?;

    fixture.server.data().elsewhere_refusal = Some((403, "API rate limit exceeded"));
    assert!(fixture.refresh().is_err());
    assert_eq!(ready(&fixture)?, [1]);

    fixture.server.data().elsewhere_refusal =
        Some((403, "Resource protected by organization SAML enforcement."));
    // Past the wait of a rate-limit answer that names no time.
    fixture.environment.wait(60);
    fixture.refresh()?;
    assert_eq!(ready(&fixture)?, [0_u64; 0]);
    Ok(())
}

const ISSUE_QUERY: &str = "issue(number: ";
const PULL_REQUEST_QUERY: &str = "pullRequest(number: ";

fn is_query(method: &str, _: &str) -> bool {
    method == "POST"
}

fn is_blocker(_: &str, path: &str) -> bool {
    path.starts_with("/repos/o/other/")
}

/// A synced repository in which issue 1 changed and pull request 4 is new, with
/// the two queries for them held until both have arrived.
fn one_issue_and_one_pull_request_changed() -> Result<Fixture, Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        let issue = data.issues.get_mut(&1).ok_or("no issue 1")?;
        "[PBI] changed".clone_into(&mut issue.title);
        "2026-12-02T00:00:00Z".clone_into(&mut issue.updated_at);
        data.pull_requests
            .insert(4, fake_pull_request("2026-12-02T00:00:00Z"));
        data.events.extend([(11, 1), (12, 4)]);
        data.meeting = Some(Meeting::new(2, is_query));
    }
    Ok(fixture)
}

fn queries(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|request| request.method == "POST")
        .count()
}

#[test]
fn the_changed_issues_and_pull_requests_are_read_at_the_same_time() -> TestResult {
    let fixture = one_issue_and_one_pull_request_changed()?;

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    assert_eq!(refresh.cost.rest_calls, 5);
    // Each of the two has a further page of labels.
    assert_eq!(refresh.cost.graphql_points, 4);
    assert_eq!(queries(&fixture.server.take_requests()), 4);
    let issue = fixture.mirror()?.issue(1)?.ok_or("no issue 1")?;
    assert_eq!(issue.title, "[PBI] changed");
    assert_eq!(pull_requests(&fixture)?, [(4, PullRequestState::Open)]);
    Ok(())
}

#[test]
fn a_failed_query_of_the_two_is_waited_for_and_the_one_of_the_issues_comes_first() -> TestResult {
    let issues = Refused::new(ISSUE_QUERY, 500, "", "no issues");
    let pulls = Refused::new(PULL_REQUEST_QUERY, 500, "", "no pull requests");
    // The refused queries, the error that is returned, and the queries sent and
    // points spent: the other one reads its further page too.
    for (refused, message, sent, points) in [
        (vec![pulls.clone(), issues.clone()], "no issues", 2, "0"),
        (vec![issues], "no issues", 3, "2"),
        (vec![pulls], "no pull requests", 3, "2"),
    ] {
        let fixture = one_issue_and_one_pull_request_changed()?;
        {
            let mut data = fixture.server.data();
            data.refusals = refused;
            // The error of the issues comes last.
            data.slow_request = Some((ISSUE_QUERY, Duration::from_millis(200)));
        }
        let copy = || -> Result<_, Box<dyn Error + Send + Sync>> {
            let mirror = fixture.mirror()?;
            let state = mirror.sync_state()?;
            Ok((state, mirror.issue(1)?, pull_requests(&fixture)?))
        };
        let before = copy()?;

        let Err(error) = fixture.refresh() else {
            return Err("the refresh did not fail".into());
        };

        assert!(error.to_string().ends_with(message), "{error}");
        assert_eq!(copy()?, before, "{message}");
        assert_eq!(queries(&fixture.server.take_requests()), sent, "{message}");
        let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
        let last = log.lines().last().ok_or("an empty log")?;
        assert_eq!(last.split('\t').nth(3), Some(points), "{log}");
    }
    Ok(())
}

#[test]
fn a_rate_limit_answer_to_one_of_the_two_queries_starts_the_wait() -> TestResult {
    for query in [ISSUE_QUERY, PULL_REQUEST_QUERY] {
        let fixture = one_issue_and_one_pull_request_changed()?;
        fixture.server.data().refusals = vec![Refused::new(
            query,
            429,
            "retry-after: 600\r\n",
            "slow down",
        )];

        assert!(fixture.refresh().is_err(), "{query}");
        fixture.server.take_requests();
        assert!(fixture.refresh().is_err(), "{query}");

        assert_eq!(fixture.server.take_requests().len(), 0, "{query}");
    }
    Ok(())
}

/// Issue 1 is open and blocked by the issues 10 to 19 of `o/other`, all open;
/// their reads are held until four have arrived.
fn block_by_ten(fixture: &Fixture) -> Result<Arc<Meeting>, Box<dyn Error + Send + Sync>> {
    let meeting = Meeting::new(4, is_blocker);
    let mut data = fixture.server.data();
    let issue = data.issues.get_mut(&1).ok_or("no issue 1")?;
    issue.open = true;
    issue.blocked_by = (10..20)
        .map(|number| ("other".to_owned(), number))
        .collect();
    "2026-12-02T00:00:00Z".clone_into(&mut issue.updated_at);
    data.elsewhere = (10..20)
        .map(|number| (format!("o/other/issues/{number}"), ("open", None)))
        .collect();
    data.events.push((11, 1));
    data.meeting = Some(Arc::clone(&meeting));
    Ok(meeting)
}

fn blocker_requests(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|request| is_blocker(&request.method, &request.path))
        .count()
}

#[test]
fn the_blockers_in_other_repositories_are_read_four_at_once() -> TestResult {
    let fixture = Fixture::synced()?;
    let meeting = block_by_ten(&fixture)?;

    let refresh = fixture.refresh()?;

    assert_eq!(meeting.most(), 4);
    // The five lists and each blocker once.
    assert_eq!(refresh.cost.rest_calls, 15);
    assert_eq!(blocker_requests(&fixture.server.take_requests()), 10);
    let answer = fixture.mirror()?.blocked()?;
    let blocked = answer.result.first().ok_or("nothing is blocked")?;
    assert_eq!(blocked.blockers.len(), 10);
    assert!(
        blocked
            .blockers
            .iter()
            .all(|blocker| blocker.state == Some(State::Open))
    );
    Ok(())
}

#[test]
fn after_a_failed_blocker_read_no_further_one_starts_and_the_first_is_reported() -> TestResult {
    let fixture = Fixture::synced()?;
    block_by_ten(&fixture)?;
    {
        let mut data = fixture.server.data();
        data.refusals = vec![
            Refused::new("/o/other/issues/10", 500, "", "the first is broken"),
            Refused::new("/o/other/issues/", 500, "", "broken"),
        ];
        // The first one is answered last.
        data.slow_request = Some(("/o/other/issues/10", Duration::from_millis(200)));
    }
    let before = fixture.mirror()?.issue(1)?;

    let Err(error) = fixture.refresh() else {
        return Err("the refresh did not fail".into());
    };

    assert!(
        error.to_string().ends_with("the first is broken"),
        "{error}"
    );
    assert_eq!(fixture.mirror()?.issue(1)?, before);
    let requests = fixture.server.take_requests();
    assert_eq!(blocker_requests(&requests), 4);
    // Five lists and four blockers, and the two queries of the issue.
    let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
    assert!(
        log.ends_with(&format!(
            "\tgithub.com/o/r\t9\t2\t3\tissues:1,events:1,blockers:4{UNCOUNTED}\tmax-age\n"
        )),
        "{log}"
    );
    Ok(())
}

#[test]
fn a_rate_limit_answer_to_one_of_the_parallel_blockers_starts_the_wait() -> TestResult {
    let fixture = Fixture::synced()?;
    block_by_ten(&fixture)?;
    fixture.server.data().refusals = vec![Refused::new(
        "/o/other/issues/12",
        429,
        "retry-after: 600\r\n",
        "slow down",
    )];

    assert!(fixture.refresh().is_err());
    fixture.server.take_requests();
    assert!(fixture.refresh().is_err());

    assert_eq!(fixture.server.take_requests().len(), 0);
    Ok(())
}

/// The first request of each of the three lists of a full resync: the query for
/// the issues, the one for the pull requests and the comments.
fn is_full_read(method: &str, path: &str) -> bool {
    method == "POST" || path.contains("/issues/comments?")
}

/// A synced repository with [`change_everything`], in which the issues and the
/// comments have two pages or more, and the first requests of the three lists of
/// a full resync are held until all three have arrived.
fn changed_before_a_full_resync() -> Result<(Fixture, Arc<Meeting>), Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::synced()?;
    let meeting = Meeting::new(3, is_full_read);
    {
        let mut data = fixture.server.data();
        change_everything(&mut data);
        data.comments.insert(2, fake_comment(2, 5));
        data.comments_per_page = 1;
        data.meeting = Some(Arc::clone(&meeting));
    }
    Ok((fixture, meeting))
}

fn full_resync(fixture: &Fixture) -> Result<Refresh, Box<dyn Error + Send + Sync>> {
    let full = RefreshOptions {
        full: true,
        force: true,
        ..RefreshOptions::default()
    };
    Ok(fixture.mirror()?.refresh_in(&fixture.environment, &full)?)
}

#[test]
fn a_full_resync_reads_its_three_lists_at_the_same_time() -> TestResult {
    let (fixture, meeting) = changed_before_a_full_resync()?;

    let refresh = full_resync(&fixture)?;

    assert_eq!(refresh.outcome, Outcome::Full);
    // No list has two pages under way.
    assert_eq!(meeting.most(), 3);
    // The events, two pages of comments, the milestones and the labels; three
    // pages of issues, their three further pages of labels and the pull
    // requests.
    assert_eq!(refresh.cost.rest_calls, 5);
    assert_eq!(refresh.cost.graphql_points, 7);
    assert_changed_but_comments(&fixture)?;
    assert_eq!(bodies(&fixture, 1)?, ["comment 4"]);
    assert_eq!(bodies(&fixture, 2)?, ["comment 5"]);
    Ok(())
}

/// The issues and milestones of [`change_everything`] are in the copy.
fn assert_changed_but_comments(fixture: &Fixture) -> TestResult {
    let mirror = fixture.mirror()?;
    assert_eq!(mirror.issue(1)?.ok_or("no issue 1")?.body, "edited");
    let parent = mirror.issue(2)?.ok_or("no issue 2")?;
    assert_eq!(parent.sub_issues, [reference("r", 1)]);
    assert_eq!(milestones(fixture)?, [(1, "M001".to_owned(), State::Open)]);
    Ok(())
}

#[test]
fn a_pull_request_changed_during_a_full_resync_is_read_by_the_next_refresh() -> TestResult {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        data.pull_requests
            .insert(7, fake_pull_request("2026-12-01T00:00:00Z"));
        data.after_pull_requests = Some(|data| {
            if let Some(pull_request) = data.pull_requests.get_mut(&7) {
                pull_request.state = "CLOSED";
                "2026-12-10T00:00:00Z".clone_into(&mut pull_request.updated_at);
            }
            update_issue(data, 1, "2026-12-10T00:00:01Z");
        });
    }
    full_resync(&fixture)?;
    // The page was answered before the change.
    assert_eq!(pull_requests(&fixture)?, [(7, PullRequestState::Open)]);

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    assert_eq!(pull_requests(&fixture)?, [(7, PullRequestState::Closed)]);
    Ok(())
}

#[test]
fn a_failed_read_of_a_full_resync_waits_for_the_others_and_the_first_is_reported() -> TestResult {
    let issues = Refused::new("issues(first: 100", 500, "", "no issues");
    let pulls = Refused::new("pullRequests(", 500, "", "no pull requests");
    let comments = Refused::new("/issues/comments?", 500, "", "no comments");
    // The refused reads, the error that is returned, and the REST calls and
    // GraphQL points of all of them: those that do not fail read all pages.
    for (refused, message, calls, points) in [
        (
            vec![comments.clone(), pulls.clone(), issues.clone()],
            "no issues",
            2,
            0,
        ),
        (
            vec![comments.clone(), pulls.clone()],
            "no pull requests",
            2,
            6,
        ),
        (vec![issues], "no issues", 3, 1),
        (vec![pulls], "no pull requests", 3, 6),
        (vec![comments], "no comments", 2, 7),
    ] {
        let (fixture, _) = changed_before_a_full_resync()?;
        {
            let mut data = fixture.server.data();
            data.refusals = refused;
            // The issues are answered last.
            data.slow_request = Some(("issues(first: 100", Duration::from_millis(200)));
        }
        let copy = || -> Result<_, Box<dyn Error + Send + Sync>> {
            let mirror = fixture.mirror()?;
            Ok((
                mirror.sync_state()?,
                mirror.issue(1)?,
                mirror.issue(2)?,
                bodies(&fixture, 1)?,
                pull_requests(&fixture)?,
            ))
        };
        let before = copy()?;

        let Err(error) = full_resync(&fixture) else {
            return Err("the refresh did not fail".into());
        };

        assert!(error.to_string().ends_with(message), "{error}");
        assert_eq!(copy()?, before, "{message}");
        let log = fs::read_to_string(fixture.root.0.join("refresh/2026-12-20.tsv"))?;
        let last = log.lines().last().ok_or("an empty log")?;
        let columns: Vec<_> = last.split('\t').skip(2).take(2).collect();
        assert_eq!(columns, [calls.to_string(), points.to_string()], "{log}");
    }
    Ok(())
}

#[test]
fn a_rate_limit_answer_to_one_read_of_a_full_resync_stops_the_others() -> TestResult {
    for refused in ["issues(first: 100", "pullRequests(", "/issues/comments?"] {
        let (fixture, _) = changed_before_a_full_resync()?;
        {
            let mut data = fixture.server.data();
            data.refusals = vec![Refused::new(
                refused,
                429,
                "retry-after: 600\r\n",
                "slow down",
            )];
            // The others have their answers after the refusal, and further
            // pages to read.
            if refused != "issues(first: 100" {
                data.slow_request = Some(("issues(first: 100", Duration::from_millis(200)));
            }
            if refused != "/issues/comments?" {
                data.slow = Some(("comments", Duration::from_millis(200)));
            }
        }
        fixture.server.take_requests();

        assert!(full_resync(&fixture).is_err(), "{refused}");

        // The events and the first page of each of the three.
        assert_eq!(fixture.server.take_requests().len(), 4, "{refused}");
        assert!(full_resync(&fixture).is_err(), "{refused}");
        assert_eq!(fixture.server.take_requests().len(), 0, "{refused}");
    }
    Ok(())
}

fn fake_milestone(number: u64, title: &str) -> Value {
    json!({
        "number": number,
        "title": title,
        "description": format!("about {number}"),
        "state": "open",
        "due_on": "2027-01-31T08:00:00Z",
        "html_url": format!("https://github.com/o/r/milestone/{number}"),
        "open_issues": 2,
        "closed_issues": 1,
    })
}

/// The number, title and state of each stored milestone.
fn milestones(fixture: &Fixture) -> pinax::Result<Vec<(u64, String, State)>> {
    let answer = fixture.mirror()?.milestones()?;
    Ok(answer
        .result
        .into_iter()
        .map(|milestone| (milestone.number, milestone.title, milestone.state))
        .collect())
}

/// The status of each request for the milestones.
fn milestone_requests(fixture: &Fixture) -> Vec<u16> {
    fixture
        .server
        .take_requests()
        .iter()
        .filter(|request| request.path.contains("/milestones?"))
        .map(|request| request.status)
        .collect()
}

#[test]
fn a_new_changed_closed_and_deleted_milestone_is_followed() -> TestResult {
    let fixture = Fixture::synced()?;
    let open = |number, title: &str| (number, title.to_owned(), State::Open);

    fixture.server.data().milestones = vec![fake_milestone(1, "M001")];
    fixture.refresh()?;
    assert_eq!(milestone_requests(&fixture), [200]);
    assert_eq!(
        fixture.mirror()?.milestones()?.result,
        [MilestoneInfo {
            number: 1,
            title: "M001".to_owned(),
            description: Some("about 1".to_owned()),
            state: State::Open,
            due_on: Some("2027-01-31T08:00:00Z".to_owned()),
            html_url: "https://github.com/o/r/milestone/1".to_owned(),
            open_issues: 2,
            closed_issues: 1,
        }]
    );

    fixture.refresh()?;
    assert_eq!(milestone_requests(&fixture), [304]);
    assert_eq!(milestones(&fixture)?, [open(1, "M001")]);

    // A rename changes no issue on GitHub, but the stored ones follow it.
    fixture.server.data().milestones = vec![fake_milestone(1, "M001 renamed")];
    fixture.refresh()?;
    assert_eq!(milestones(&fixture)?, [open(1, "M001 renamed")]);
    let renamed = fixture.mirror()?.milestone("M001 renamed")?.result;
    assert_eq!(renamed.ok_or("not found")?.issues.len(), 3);

    fixture.server.data().milestones[0]["state"] = json!("closed");
    fixture.refresh()?;
    assert_eq!(
        milestones(&fixture)?,
        [(1, "M001 renamed".to_owned(), State::Closed)]
    );

    fixture.server.data().milestones.clear();
    fixture.refresh()?;
    assert_eq!(milestones(&fixture)?, []);
    assert_eq!(fixture.mirror()?.milestone("M001 renamed")?.result, None);
    assert_eq!(
        fixture.mirror()?.issue(1)?.ok_or("no issue")?.milestone,
        None
    );
    Ok(())
}

#[test]
fn the_milestone_details_of_the_issues_follow_a_changed_and_deleted_milestone() -> TestResult {
    let fixture = Fixture::synced()?;
    let details = || -> Result<Option<IssueMilestone>, Box<dyn Error + Send + Sync>> {
        let issue = fixture.mirror()?.issue(1)?.ok_or("issue 1 is missing")?;
        Ok(issue.milestone_details)
    };

    // Neither change moves `updated_at` of the issues.
    fixture.server.data().milestones = vec![fake_milestone(1, "M001 renamed")];
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(
        details()?,
        Some(IssueMilestone {
            number: 1,
            title: "M001 renamed".to_owned(),
            description: Some("about 1".to_owned()),
            due_on: Some("2027-01-31T08:00:00Z".to_owned()),
        })
    );

    fixture.server.data().milestones.clear();
    fixture.refresh()?;
    assert_eq!(details()?, None);
    Ok(())
}

#[test]
fn a_milestone_without_issues_is_found() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.server.data().milestones = vec![fake_milestone(2, "M002 empty (1.2.0)")];

    fixture.refresh()?;

    let found = fixture.mirror()?.milestone("M2")?.result;
    let found = found.ok_or("not found")?;
    assert_eq!(found.title, "M002 empty (1.2.0)");
    assert_eq!(found.number, Some(2));
    assert_eq!(found.issues, []);
    Ok(())
}

#[test]
fn milestones_over_several_pages_are_all_read_and_a_later_one_is_seen() -> TestResult {
    let fixture = Fixture::new()?;
    let add = |numbers: std::ops::RangeInclusive<u64>| {
        let more = numbers.map(|number| fake_milestone(number, &format!("M{number}")));
        fixture.server.data().milestones.extend(more);
    };
    let count = || -> pinax::Result<usize> { Ok(milestones(&fixture)?.len()) };
    add(1..=100);
    fixture.refresh()?;
    assert_eq!(count()?, 100);
    fixture.server.take_requests();

    fixture.refresh()?;
    assert_eq!(milestone_requests(&fixture), [304, 304]);

    // The first page stays as it was.
    add(101..=101);
    fixture.refresh()?;
    assert_eq!(count()?, 101);
    fixture.server.take_requests();

    fixture.server.data().milestones[100]["title"] = json!("changed");
    fixture.refresh()?;
    assert_eq!(milestone_requests(&fixture), [304, 200, 200, 200]);
    assert_eq!(count()?, 101);
    assert_eq!(milestones(&fixture)?[100].1, "changed");
    Ok(())
}

#[test]
fn a_store_of_schema_version_6_gets_the_milestones_with_its_next_refresh() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.server.data().milestones = vec![fake_milestone(1, "M001")];
    fixture.refresh()?;
    let path = fixture.mirror()?.path().to_owned();
    // A store of that version has no `ETag` of the milestones.
    let connection = rusqlite::Connection::open(path)?;
    connection.execute_batch(TO_VERSION_7)?;
    connection.execute_batch(
        "DROP TABLE milestone;
         DELETE FROM etag WHERE url LIKE '%/milestones?%';
         PRAGMA user_version = 6;",
    )?;

    // Migration 8 makes it a full resync, which reads the issue details.
    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);

    assert_eq!(milestones(&fixture)?, [(1, "M001".to_owned(), State::Open)]);
    Ok(())
}

fn project_item(owner: &str, number: u64, status: Option<&str>) -> ProjectItem {
    ProjectItem {
        owner: owner.to_owned(),
        number,
        status: status.map(str::to_owned),
    }
}

/// Puts issue `number` into `projects`, which only an event of it shows.
fn move_to_projects(
    fixture: &Fixture,
    number: u64,
    projects: &[(&'static str, u64, Option<&'static str>)],
) {
    let mut data = fixture.server.data();
    if let Some(issue) = data.issues.get_mut(&number) {
        issue.projects = projects.to_vec();
    }
    let id = data.events.last().map_or(1, |(id, _)| id + 1);
    data.events.push((id, number));
}

fn project_items(
    fixture: &Fixture,
    number: u64,
) -> Result<Vec<ProjectItem>, Box<dyn Error + Send + Sync>> {
    let issue = fixture.mirror()?.issue(number)?;
    Ok(issue.ok_or("the issue is missing")?.project_items)
}

fn full_refresh(fixture: &Fixture) -> Result<Refresh, Box<dyn Error + Send + Sync>> {
    let full = RefreshOptions {
        full: true,
        ..RefreshOptions::default()
    };
    Ok(fixture.mirror()?.refresh_in(&fixture.environment, &full)?)
}

#[test]
fn the_projects_of_an_issue_are_stored_and_followed_by_its_events() -> TestResult {
    let fixture = Fixture::new()?;
    move_to_projects(
        &fixture,
        2,
        &[("o", 17, Some("Todo")), ("Stranger", 3, None)],
    );
    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);
    assert_eq!(
        project_items(&fixture, 2)?,
        [
            project_item("Stranger", 3, None),
            project_item("o", 17, Some("Todo"))
        ]
    );
    assert_eq!(project_items(&fixture, 1)?, []);

    // `project_v2_item_status_changed`
    move_to_projects(
        &fixture,
        2,
        &[("o", 17, Some("Done")), ("Stranger", 3, None)],
    );
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(
        project_items(&fixture, 2)?,
        [
            project_item("Stranger", 3, None),
            project_item("o", 17, Some("Done"))
        ]
    );

    // `removed_from_project_v2`
    move_to_projects(&fixture, 2, &[("Stranger", 3, None)]);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(
        project_items(&fixture, 2)?,
        [project_item("Stranger", 3, None)]
    );
    Ok(())
}

#[test]
fn without_the_scope_the_issues_are_stored_and_the_store_says_so_until_it_is_there() -> TestResult {
    for refusal in [Refusal::Query, Refusal::FieldScope, Refusal::Field] {
        let fixture = Fixture::new()?;
        let missing =
            || -> pinax::Result<bool> { Ok(fixture.mirror()?.status()?.project_scope_missing) };
        move_to_projects(&fixture, 2, &[("o", 17, Some("Todo"))]);
        fixture.server.data().projects_refused = Some(refusal);

        assert_eq!(fixture.refresh()?.outcome, Outcome::Full, "{refusal:?}");
        for number in 1..=3 {
            assert_eq!(project_items(&fixture, number)?, [], "{refusal:?}");
        }
        assert!(missing()?, "{refusal:?}");

        // An incremental refresh succeeds too, and stores what changed.
        if let Some(issue) = fixture.server.data().issues.get_mut(&2) {
            issue.body = "edited".to_owned();
        }
        move_to_projects(&fixture, 2, &[("o", 17, Some("Done"))]);
        assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
        let issue = fixture.mirror()?.issue(2)?.ok_or("issue 2 is missing")?;
        assert_eq!(issue.body, "edited", "{refusal:?}");
        assert_eq!(issue.project_items, [], "{refusal:?}");
        assert!(missing()?, "{refusal:?}");

        // A refresh that reads no issue learns nothing about the scope.
        fixture.server.data().projects_refused = None;
        fixture.refresh()?;
        assert!(missing()?, "{refusal:?}");

        move_to_projects(&fixture, 2, &[("o", 17, Some("Done"))]);
        fixture.refresh()?;
        assert!(!missing()?, "{refusal:?}");
        assert_eq!(
            project_items(&fixture, 2)?,
            [project_item("o", 17, Some("Done"))],
            "{refusal:?}"
        );
    }
    Ok(())
}

#[test]
fn a_missing_scope_is_told_again_only_after_it_was_there() -> TestResult {
    let fixture = Fixture::new()?;
    let refresh = |refused: Option<Refusal>| -> Result<bool, Box<dyn Error + Send + Sync>> {
        fixture.server.data().projects_refused = refused;
        full_refresh(&fixture)?;
        Ok(fixture.mirror()?.take_project_scope_notice()?)
    };

    assert!(refresh(Some(Refusal::Query))?);
    assert!(!refresh(Some(Refusal::Query))?);
    assert!(!refresh(None)?);
    assert!(refresh(Some(Refusal::Query))?);
    Ok(())
}

#[test]
fn a_project_the_token_cannot_read_leaves_out_only_that_item() -> TestResult {
    for (refusal, missing) in [(Refusal::Item, true), (Refusal::ItemSignOn, false)] {
        let fixture = Fixture::new()?;
        let projects = [("closed", 1, Some("Todo")), ("o", 17, Some("Todo"))];
        move_to_projects(&fixture, 1, &projects);
        fixture.server.data().projects_refused = Some(refusal);

        fixture.refresh()?;

        assert_eq!(
            project_items(&fixture, 1)?,
            [project_item("o", 17, Some("Todo"))],
            "{refusal:?}"
        );
        assert!(fixture.mirror()?.issue(3)?.is_some(), "{refusal:?}");
        let status = fixture.mirror()?.status()?;
        assert_eq!(status.project_scope_missing, missing, "{refusal:?}");
    }
    Ok(())
}

#[test]
fn a_scope_missing_for_another_field_still_fails_the_refresh() -> TestResult {
    let fixture = Fixture::new()?;
    // Also the query without the Projects gets it.
    fixture.server.data().page_errors = vec![insufficient_scopes()];

    assert!(fixture.refresh().is_err());

    assert_eq!(fixture.mirror()?.issue(1)?, None);
    assert!(!fixture.mirror()?.status()?.project_scope_missing);
    Ok(())
}

#[test]
fn with_the_project_status_off_nothing_is_asked_and_a_full_resync_deletes_the_items() -> TestResult
{
    let fixture = Fixture::new()?;
    move_to_projects(&fixture, 2, &[("o", 17, Some("Todo"))]);
    fixture.refresh()?;
    fixture.server.data().projects_refused = Some(Refusal::Query);
    move_to_projects(&fixture, 1, &[]);
    fixture.refresh()?;
    assert!(fixture.mirror()?.status()?.project_scope_missing);
    fixture.server.take_requests();
    fs::write(&fixture.environment.config, "project-status = false\n")?;

    // An issue that did not change keeps its item until the full resync.
    move_to_projects(&fixture, 3, &[]);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);
    assert_eq!(
        project_items(&fixture, 2)?,
        [project_item("o", 17, Some("Todo"))]
    );
    full_refresh(&fixture)?;

    assert_eq!(project_items(&fixture, 2)?, []);
    assert!(!fixture.mirror()?.status()?.project_scope_missing);
    let requests = fixture.server.take_requests();
    assert!(
        requests
            .iter()
            .any(|request| request.body.contains("issue(number: 3)"))
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.body.contains("projectItems"))
    );
    Ok(())
}

#[test]
fn a_project_status_that_is_no_switch_is_an_error() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(&fixture.environment.config, "project-status = \"off\"\n")?;

    let error = fixture.refresh().err().ok_or("the refresh went on")?;

    assert!(error.to_string().contains("project-status"), "{error}");
    assert!(fixture.server.take_requests().is_empty());
    Ok(())
}

fn update_issue(data: &mut Data, number: u64, updated_at: &str) {
    if let Some(issue) = data.issues.get_mut(&number) {
        issue.body = format!("new {number}");
        updated_at.clone_into(&mut issue.updated_at);
    }
}

/// The request for the list `name` among `requests`.
fn asked_list<'a>(requests: &'a [Request], name: &str) -> Result<&'a Request, String> {
    requests
        .iter()
        .find(|request| list(&request.path) == Some(name))
        .ok_or_else(|| format!("the {name} were not asked"))
}

/// The watermarks of the issues and of the comments.
fn watermarks(fixture: &Fixture) -> Result<[Option<String>; 2], Box<dyn Error + Send + Sync>> {
    let mirror = fixture.mirror()?;
    let issues = mirror.sync_state()?.since;
    // The comment watermark shows only in the URL the next refresh asks.
    fixture.server.take_requests();
    fixture.environment.wait(31);
    let mut mirror = fixture.mirror()?;
    mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;
    let comments = fixture
        .server
        .take_requests()
        .iter()
        .find(|request| list(&request.path) == Some("comments"))
        .and_then(|request| parameter(&request.path, "since").map(str::to_owned));
    Ok([issues, comments])
}

fn times(issues: &str, comments: &str) -> [Option<String>; 2] {
    [issues, comments].map(|time| Some(time.to_owned()))
}

/// A synced fixture with one comment, whose lists have their `ETag`s.
fn synced_with_a_comment() -> Result<Fixture, Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::new()?;
    fixture.server.data().comments.insert(1, fake_comment(1, 4));
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    Ok(fixture)
}

#[test]
fn after_a_change_the_next_refresh_asks_the_same_lists_for_free() -> TestResult {
    let fixture = synced_with_a_comment()?;
    {
        let mut data = fixture.server.data();
        update_issue(&mut data, 1, "2026-12-10T00:00:00Z");
        let comment = FakeComment {
            updated_at: "2026-12-10T00:00:00Z".to_owned(),
            ..fake_comment(1, 5)
        };
        data.comments.insert(2, comment);
    }

    fixture.refresh()?;
    let first = fixture.server.take_requests();
    let second_refresh = fixture.refresh()?;
    let second = fixture.server.take_requests();

    assert_eq!(bodies(&fixture, 1)?, ["comment 4", "comment 5"]);
    for name in ["issues", "comments"] {
        let (before, after) = (asked_list(&first, name)?, asked_list(&second, name)?);
        assert_eq!(before.path, after.path);
        assert!(after.if_none_match.is_some(), "{name}");
        assert_eq!(after.status, 304, "{name}");
        let charged = first
            .iter()
            .chain(&second)
            .filter(|request| list(&request.path) == Some(name) && request.status != 304)
            .count();
        assert_eq!(charged, 1, "{name}");
    }
    assert_eq!(second_refresh.cost.graphql_points, 0);
    Ok(())
}

#[test]
fn a_watermark_moves_with_a_second_page_and_with_a_full_resync_only() -> TestResult {
    let fixture = synced_with_a_comment()?;
    {
        let mut data = fixture.server.data();
        data.issues_per_page = 2;
        data.comments_per_page = 2;
        // Two entries each: the newest of before and one more, on one page.
        update_issue(&mut data, 1, "2026-12-10T00:00:01Z");
        data.comments.insert(2, fake_comment(1, 5));
    }
    fixture.refresh()?;
    assert_eq!(
        watermarks(&fixture)?,
        times("2026-12-01T00:00:03Z", "2026-12-01T00:00:04Z")
    );

    {
        let mut data = fixture.server.data();
        update_issue(&mut data, 2, "2026-12-10T00:00:02Z");
        data.comments.insert(3, fake_comment(1, 6));
    }
    fixture.refresh()?;
    assert_eq!(
        watermarks(&fixture)?,
        times("2026-12-10T00:00:02Z", "2026-12-01T00:00:06Z")
    );

    {
        let mut data = fixture.server.data();
        data.issues_per_page = 100;
        data.comments_per_page = 100;
        update_issue(&mut data, 3, "2026-12-10T00:00:03Z");
        data.comments.insert(4, fake_comment(1, 7));
    }
    let full = RefreshOptions {
        full: true,
        ..RefreshOptions::default()
    };
    fixture.mirror()?.refresh_in(&fixture.environment, &full)?;
    assert_eq!(
        watermarks(&fixture)?,
        times("2026-12-10T00:00:03Z", "2026-12-01T00:00:07Z")
    );
    Ok(())
}

#[test]
fn an_issue_or_pull_request_listed_again_unchanged_is_not_queried_again() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        update_issue(&mut data, 1, "2026-12-10T00:00:01Z");
        let pull_request = fake_pull_request("2026-12-10T00:00:02Z");
        data.pull_requests.insert(7, pull_request);
    }
    fixture.refresh()?;
    fixture.server.take_requests();
    update_issue(&mut fixture.server.data(), 2, "2026-12-10T00:00:03Z");

    fixture.refresh()?;

    let requests = fixture.server.take_requests();
    // The list names all three again, and only issue 2 is new to the copy.
    assert!(
        asked_list(&requests, "issues")?
            .path
            .ends_with("&since=2026-12-01T00:00:03Z")
    );
    assert_eq!(asked(&requests, 2), (true, false));
    assert_eq!(asked(&requests, 1), (false, false));
    assert_eq!(asked(&requests, 7), (false, false));
    Ok(())
}

#[test]
fn a_comment_listed_again_is_stored_once_and_reads_no_issue() -> TestResult {
    let fixture = synced_with_a_comment()?;
    fixture.server.data().comments.insert(2, fake_comment(1, 5));
    fixture.refresh()?;
    fixture.server.take_requests();
    // A deleted comment changes the list, which then has only known ones.
    fixture.server.data().comments.remove(&2);

    let refresh = fixture.refresh()?;

    let requests = fixture.server.take_requests();
    let comments = asked_list(&requests, "comments")?;
    assert!(
        comments.path.ends_with("&since=2026-12-01T00:00:04Z"),
        "{}",
        comments.path
    );
    assert_eq!(comments.status, 200);
    assert!(requests.iter().all(|request| request.method == "GET"));
    assert_eq!(refresh.cost.graphql_points, 0);
    // Listed by two refreshes; the deleted one stays until a full resync.
    assert_eq!(bodies(&fixture, 1)?, ["comment 4", "comment 5"]);
    Ok(())
}

#[test]
fn an_issue_changed_while_the_lists_are_read_is_read_and_then_costs_nothing() -> TestResult {
    let fixture = Fixture::synced()?;
    // After the issue list has its answer, which does not have the change.
    let order = Order::ChangeBetween("issues", "comments", |data| {
        update_issue(data, 1, "2026-12-10T00:00:00Z");
    });
    fixture.server.data().pace = Some(Pace::new(order));
    fixture.refresh()?;
    fixture.server.data().pace = None;
    let body = || -> Result<String, Box<dyn Error + Send + Sync>> {
        Ok(fixture.mirror()?.issue(1)?.ok_or("no issue 1")?.body)
    };
    assert_eq!(body()?, "body 1");

    fixture.refresh()?;
    assert_eq!(body()?, "new 1");
    fixture.server.take_requests();
    fixture.refresh()?;

    let requests = fixture.server.take_requests();
    assert_eq!(asked_list(&requests, "issues")?.status, 304);
    Ok(())
}

#[test]
fn a_listed_issue_or_pull_request_that_graphql_does_not_know_yet_is_read_again() -> TestResult {
    let fixture = Fixture::synced()?;
    for pull_request in [false, true] {
        let number = if pull_request { 9 } else { 8 };
        {
            let mut data = fixture.server.data();
            if pull_request {
                let new = fake_pull_request("2026-12-10T00:00:02Z");
                data.pull_requests.insert(number, new);
            } else {
                data.issues.insert(number, fake_issue(number));
                update_issue(&mut data, number, "2026-12-10T00:00:01Z");
            }
            data.unknown.insert(number);
        }
        fixture.refresh()?;
        fixture.server.data().unknown.clear();
        fixture.server.take_requests();

        fixture.refresh()?;
        let caught_up = fixture.server.take_requests();
        fixture.refresh()?;
        let unchanged = fixture.server.take_requests();

        assert_eq!(asked_list(&caught_up, "issues")?.status, 200);
        assert_eq!(asked_list(&unchanged, "issues")?.status, 304);
        if pull_request {
            assert_eq!(pull_requests(&fixture)?, [(number, PullRequestState::Open)]);
        } else {
            assert!(fixture.mirror()?.issue(number)?.is_some());
        }
    }
    Ok(())
}

#[test]
fn an_issue_or_pull_request_that_graphql_answers_older_is_read_again() -> TestResult {
    let fixture = Fixture::synced()?;
    let old = fake_pull_request("2026-12-10T00:00:00Z");
    fixture.server.data().pull_requests.insert(7, old.clone());
    fixture.refresh()?;
    let body = || -> Result<String, Box<dyn Error + Send + Sync>> {
        Ok(fixture.mirror()?.issue(1)?.ok_or("no issue 1")?.body)
    };
    // The list has the change of one of them, GraphQL not yet.
    for pull_request in [false, true] {
        {
            let mut data = fixture.server.data();
            if pull_request {
                let newer = FakePullRequest {
                    state: "CLOSED",
                    ..fake_pull_request("2026-12-10T00:00:02Z")
                };
                data.pull_requests.insert(7, newer);
                data.pull_requests_behind.insert(7, old.clone());
            } else {
                update_issue(&mut data, 1, "2026-12-10T00:00:01Z");
                data.issues_behind.insert(1, fake_issue(1));
            }
        }
        fixture.refresh()?;
        {
            let mut data = fixture.server.data();
            data.issues_behind.clear();
            data.pull_requests_behind.clear();
        }
        fixture.server.take_requests();

        fixture.refresh()?;
        let caught_up = fixture.server.take_requests();
        fixture.refresh()?;
        let unchanged = fixture.server.take_requests();

        assert_eq!(asked_list(&caught_up, "issues")?.status, 200);
        assert_eq!(asked_list(&unchanged, "issues")?.status, 304);
        assert_eq!(body()?, "new 1");
        let state = if pull_request {
            PullRequestState::Closed
        } else {
            PullRequestState::Open
        };
        assert_eq!(pull_requests(&fixture)?, [(7, state)]);
    }
    Ok(())
}

/// `2026-12-20T00:00:00Z`, when the clock of [`FakeEnvironment`] starts.
const START: u64 = 499_368 * 3600;

fn clock(environment: &FakeEnvironment) -> u64 {
    let now = environment.now.get().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

/// `START + seconds`, within the first day, as pinax prints a time.
fn printed(seconds: u64) -> String {
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    format!("2026-12-20T{hours:02}:{minutes:02}:{:02}Z", seconds % 60)
}

/// A refresh of `repo`, whatever its age.
fn forced(
    fixture: &Fixture,
    environment: &FakeEnvironment,
    repo: &str,
) -> Result<Refresh, pinax::sync::Error> {
    let mut mirror = Mirror::open_in(&fixture.root.0, "github.com", "o", repo)?;
    let options = RefreshOptions {
        force: true,
        ..RefreshOptions::default()
    };
    mirror.refresh_in(environment, &options)
}

/// The names of the recorded waits of `host`, each with its token directory.
fn records(fixture: &Fixture, host: &str) -> std::io::Result<Vec<(String, String)>> {
    let directory = fixture.root.0.join("rate-limit").join(host);
    let mut records = Vec::new();
    if !directory.is_dir() {
        return Ok(records);
    }
    for token in fs::read_dir(directory)? {
        let token = token?;
        for time in fs::read_dir(token.path())? {
            records.push((
                token.file_name().to_string_lossy().into_owned(),
                time?.file_name().to_string_lossy().into_owned(),
            ));
        }
    }
    records.sort();
    Ok(records)
}

/// Refuses as `refused` says, then expects no request until `seconds` after the
/// answer and a full refresh from then on.
fn waits(refused: Refused, seconds: u64) -> TestResult {
    let fixture = Fixture::synced()?;
    let case = format!(
        "{} {:?} {}",
        refused.status, refused.headers, refused.message
    );
    // Something to read with GraphQL.
    update_issue(&mut fixture.server.data(), 1, "2026-12-10T00:00:01Z");
    fixture.environment.wait(31);
    let answered = clock(&fixture.environment) - START;
    fixture.server.data().refusals = vec![refused];
    let error = forced(&fixture, &fixture.environment, "r")
        .err()
        .ok_or("no error")?;
    assert!(error.is_outage(), "{case}: {error}");
    fixture.server.data().refusals.clear();
    fixture.server.take_requests();

    fixture.environment.wait(seconds - 1);
    for repo in ["r", "other"] {
        let error = forced(&fixture, &fixture.environment, repo)
            .err()
            .ok_or("no error")?;
        assert!(error.is_outage(), "{case}: {error}");
        let until = printed(answered + seconds);
        assert!(error.to_string().contains(&until), "{case}: {error}");
    }
    assert!(fixture.server.take_requests().is_empty(), "{case}");

    fixture.environment.wait(1);
    forced(&fixture, &fixture.environment, "r")?;
    assert!(!fixture.server.take_requests().is_empty(), "{case}");
    assert!(records(&fixture, "github.com")?.is_empty(), "{case}");
    Ok(())
}

#[test]
fn no_refresh_asks_before_the_time_a_rate_limit_answer_named() -> TestResult {
    let reset =
        |seconds: u64| format!("x-ratelimit-remaining: 0\r\nx-ratelimit-reset: {seconds}\r\n");
    // The answer comes 93 seconds after the start.
    let in_ten_minutes = reset(START + 93 + 600);
    let after = "retry-after: 120\r\n".to_owned();
    let both = format!("{after}{in_ten_minutes}");
    let quota = "API rate limit exceeded";
    for (path, status, headers, message, seconds) in [
        ("/issues/events", 403, &after, "slow down", 120),
        ("/issues/events", 429, &after, "slow down", 120),
        ("/issues/events", 403, &in_ten_minutes, "spent", 600),
        ("/issues/events", 429, &in_ten_minutes, "spent", 600),
        ("/issues/events", 403, &both, "spent", 120),
        ("/graphql", 200, &after, "RATE_LIMITED", 120),
        ("/graphql", 200, &in_ten_minutes, "RATE_LIMIT", 600),
        // Without a time.
        ("/graphql", 200, &String::new(), "RATE_LIMITED", 60),
        ("/issues/events", 429, &String::new(), "too many", 60),
        ("/issues/events", 403, &String::new(), quota, 60),
        // A reset that is not the one of a spent quota.
        (
            "/issues/events",
            429,
            &format!(
                "x-ratelimit-remaining: 5\r\nx-ratelimit-reset: {}\r\n",
                START + 900
            ),
            "too many",
            60,
        ),
        // At most one hour.
        ("/issues/events", 403, &reset(START + 36_000), "spent", 3600),
        (
            "/issues/events",
            429,
            &"retry-after: 7200\r\n".to_owned(),
            "x",
            3600,
        ),
    ] {
        waits(Refused::new(path, status, headers, message), seconds)?;
    }
    Ok(())
}

#[test]
fn a_refused_blocker_starts_the_wait_too() -> TestResult {
    let fixture = blocked_elsewhere()?;
    fixture.refresh()?;
    fixture.server.data().refusals = vec![Refused::new(
        "/repos/stranger/",
        403,
        "retry-after: 120\r\n",
        "slow down",
    )];
    assert!(fixture.refresh().is_err());

    assert_eq!(records(&fixture, "github.com")?.len(), 1);
    Ok(())
}

#[test]
fn a_403_without_a_sign_of_a_rate_limit_starts_no_wait() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().refusals = vec![Refused::new(
        "/issues/events",
        403,
        "x-ratelimit-remaining: 4999\r\nx-ratelimit-reset: 1798000000\r\n",
        "Resource not accessible by personal access token",
    )];
    assert!(fixture.refresh().is_err());
    fixture.server.data().refusals.clear();

    assert_eq!(
        records(&fixture, "github.com")?,
        Vec::<(String, String)>::new()
    );
    forced(&fixture, &fixture.environment, "r")?;
    Ok(())
}

#[test]
fn the_latest_time_of_parallel_refusals_is_kept() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    let answered = clock(&fixture.environment);
    {
        let mut data = fixture.server.data();
        // All of them are asked for before the first is answered.
        data.pace = Some(Pace::new(Order::Together));
        data.refusals = [
            ("/issues/events", "retry-after: 100\r\n"),
            ("/issues?", "retry-after: 300\r\n"),
            ("/issues/comments", "retry-after: 200\r\n"),
            ("/milestones", "retry-after: 50\r\n"),
            ("/labels", "retry-after: 40\r\n"),
        ]
        .into_iter()
        .map(|(path, headers)| Refused::new(path, 429, headers, "too many"))
        .collect();
    }

    assert!(forced(&fixture, &fixture.environment, "r").is_err());

    let times: Vec<_> = records(&fixture, "github.com")?
        .into_iter()
        .map(|(_, time)| time)
        .collect();
    assert_eq!(times, [(answered + 300).to_string()]);
    Ok(())
}

#[test]
fn a_refused_refresh_sends_no_further_page() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        data.issues_per_page = 1;
        // Each is changed, so that the list has three pages.
        for number in 1..=3 {
            update_issue(&mut data, number, "2026-12-10T00:00:01Z");
        }
        // The first page is asked for before the refusal, and answered after it.
        data.pace = Some(Pace::new(Order::Together));
        data.slow = Some(("issues", Duration::from_millis(500)));
        data.refusals = vec![Refused::new("/issues/comments", 429, "", "too many")];
    }

    assert!(fixture.refresh().is_err());

    let requests = fixture.server.take_requests();
    let pages = requests
        .iter()
        .filter(|request| list(&request.path) == Some("issues"));
    assert_eq!(pages.count(), 1, "{requests:?}");
    Ok(())
}

#[test]
fn a_refresh_that_waited_for_a_refused_one_sends_nothing() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        data.delay = Duration::from_secs(1);
        data.refusals = vec![Refused::new("/", 429, "", "too many")];
    }
    let root = fixture.root.0.clone();
    let server = fixture.server.url.clone();
    let first = thread::spawn(move || {
        let mut environment = FakeEnvironment::new(&root, &[]).set("GH_TOKEN", "secret-token");
        environment.servers.insert("github.com".to_owned(), server);
        // The time of the second one.
        environment.wait(93);
        let options = RefreshOptions {
            force: true,
            ..RefreshOptions::default()
        };
        Mirror::open_in(&root, "github.com", "o", "r")
            .map_err(pinax::sync::Error::from)
            .and_then(|mut mirror| mirror.refresh_in(&environment, &options))
            .is_err()
    });
    // It holds the lock while its requests wait for their answers.
    let started = Instant::now();
    while fixture.server.data().requests.is_empty() {
        assert!(started.elapsed() < Duration::from_secs(10), "no request");
        thread::sleep(Duration::from_millis(10));
    }

    fixture.environment.wait(31);
    let second = forced(&fixture, &fixture.environment, "r");

    assert!(first.join().map_err(|_| "the first refresh panicked")?);
    assert!(second.is_err(), "{second:?}");
    // The five lists of the first one alone.
    assert_eq!(fixture.server.take_requests().len(), 5);
    Ok(())
}

#[test]
fn another_token_and_another_host_are_not_held_back() -> TestResult {
    let mut fixture = Fixture::synced()?;
    let enterprise = FakeGitHub::start("secret-token")?;
    fixture
        .environment
        .servers
        .insert("ghe.example.com".to_owned(), enterprise.url.clone());
    let variables = &mut fixture.environment.variables;
    variables.insert("GH_ENTERPRISE_TOKEN".to_owned(), "secret-token".to_owned());
    fixture.server.data().refusals = vec![Refused::new("/", 429, "", "too many")];
    assert!(fixture.refresh().is_err());
    fixture.server.data().refusals.clear();
    fixture.server.take_requests();

    let mut mirror = Mirror::open_in(&fixture.root.0, "ghe.example.com", "o", "r")?;
    mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;
    assert!(!enterprise.take_requests().is_empty());

    "second-token".clone_into(&mut fixture.server.data().token);
    let variables = &mut fixture.environment.variables;
    variables.insert("GH_TOKEN".to_owned(), "second-token".to_owned());
    forced(&fixture, &fixture.environment, "r")?;
    assert!(!fixture.server.take_requests().is_empty());
    // The wait of the first token stays.
    assert_eq!(records(&fixture, "github.com")?.len(), 1);
    Ok(())
}

#[test]
fn the_record_is_private_holds_no_token_and_is_no_store() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().refusals = vec![Refused::new("/", 429, "", "too many")];
    assert!(fixture.refresh().is_err());

    let records = records(&fixture, "github.com")?;
    let [(token, time)] = records.as_slice() else {
        return Err(format!("{records:?}").into());
    };
    assert_eq!(token.len(), 64, "{token}");
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()), "{token}");
    let path = fixture.root.0.join("rate-limit/github.com").join(token);
    assert_eq!(fs::read(path.join(time))?, b"");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).map(|found| found.permissions().mode() & 0o777);
        assert_eq!(mode(&path)?, 0o700);
        assert_eq!(mode(&path.join(time))?, 0o600);
    }
    for (host, owner) in [("rate-limit", "github.com"), ("github.com", "rate-limit")] {
        assert!(Mirror::all_of_in(&fixture.root.0, host, owner)?.is_empty());
    }
    Ok(())
}

#[test]
fn a_record_of_a_wrong_clock_or_a_damaged_one_counts_as_none() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().refusals = vec![Refused::new("/", 429, "", "too many")];
    assert!(fixture.refresh().is_err());
    fixture.server.data().refusals.clear();
    let [(token, time)] = &records(&fixture, "github.com")?[..] else {
        return Err("no record".into());
    };
    let directory = fixture.root.0.join("rate-limit/github.com").join(token);

    // Further ahead than one hour.
    let far = clock(&fixture.environment) + 3601;
    fs::rename(directory.join(time), directory.join(far.to_string()))?;
    forced(&fixture, &fixture.environment, "r")?;
    fs::remove_file(directory.join(far.to_string()))?;

    fs::write(directory.join("soon"), "")?;
    forced(&fixture, &fixture.environment, "r")?;

    fs::remove_dir_all(&directory)?;
    fs::write(&directory, "99999999999")?;
    forced(&fixture, &fixture.environment, "r")?;
    Ok(())
}

#[test]
fn a_record_that_cannot_be_written_does_not_change_the_error() -> TestResult {
    let fixture = Fixture::synced()?;
    fs::write(fixture.root.0.join("rate-limit"), "a file")?;
    fixture.server.data().refusals = vec![Refused::new("/", 429, "", "too many")];

    let error = forced(&fixture, &fixture.environment, "r")
        .err()
        .ok_or("no error")?;

    assert!(
        matches!(error, pinax::sync::Error::Http { status: 429, .. }),
        "{error}"
    );
    Ok(())
}

#[test]
fn the_status_names_the_wait_of_the_token_a_refresh_would_use() -> TestResult {
    let mut fixture = Fixture::synced()?;
    fixture.environment = fixture
        .environment
        .account("github.com", Some("jdoe"), "other-token");
    let read = |fixture: &Fixture, account: Option<&str>| {
        let mut status = fixture.mirror()?.status()?;
        status.read_rate_limit_in(&fixture.environment, account);
        Ok::<_, pinax::Error>(status.rate_limited_until)
    };
    assert_eq!(read(&fixture, Some("jdoe"))?, None);
    // No record, no question to `gh`.
    assert!(fixture.environment.gh_calls.borrow().is_empty());

    fixture.environment.wait(31);
    let until = printed(clock(&fixture.environment) - START + 60);
    fixture.server.data().refusals = vec![Refused::new("/", 429, "", "too many")];
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    fixture.server.take_requests();

    assert_eq!(read(&fixture, None)?, Some(until));
    assert_eq!(read(&fixture, Some("jdoe"))?, None);
    assert_eq!(fixture.mirror()?.status()?.rate_limited_until, None);
    assert!(fixture.server.take_requests().is_empty());

    fixture.environment.wait(60);
    assert_eq!(read(&fixture, None)?, None);
    Ok(())
}

/// The record of the last failed refresh, beside the database.
fn failure_record(fixture: &Fixture) -> PathBuf {
    fixture.root.0.join("github.com/o/r/last-failure.json")
}

/// What `status` says of the last failed refresh.
fn last_failure(fixture: &Fixture) -> pinax::Result<(Option<String>, Option<String>)> {
    let status = fixture.mirror()?.status()?;
    Ok((status.last_failure_at, status.last_failure_reason))
}

#[test]
fn a_failed_refresh_is_recorded_until_one_succeeds() -> TestResult {
    let fixture = Fixture::synced()?;
    assert_eq!(last_failure(&fixture)?, (None, None));
    fixture.server.data().issues.insert(4, fake_issue(4));
    fixture.server.data().events.push((11, 4));
    fixture.mirror()?.mark_stale(&[1])?;
    let copy = |fixture: &Fixture| -> pinax::Result<_> {
        let mirror = fixture.mirror()?;
        let status = mirror.status()?;
        let issues: Vec<_> = (1..=4)
            .map(|number| mirror.issue(number))
            .collect::<pinax::Result<_>>()?;
        let comments = mirror.comments(1)?;
        Ok((
            issues,
            comments,
            mirror.sync_state()?,
            mirror.stale()?,
            status.last_refresh,
        ))
    };
    let before = copy(&fixture)?;

    fixture.server.data().refusals = vec![Refused::new("/", 401, "", "Bad secret-token")];
    fixture.environment.wait(31);
    let time = printed(clock(&fixture.environment) - START);
    let error = forced(&fixture, &fixture.environment, "r")
        .err()
        .ok_or("no error")?;

    assert_eq!(copy(&fixture)?, before);
    let (at, reason) = last_failure(&fixture)?;
    assert_eq!(at, Some(time));
    let reason = reason.ok_or("no reason")?;
    assert!(reason.contains("401 Bad <token>"), "{reason}");
    assert!(!reason.contains('?'), "{reason}");
    assert!(error.to_string().contains('?'), "{error}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(failure_record(&fixture))?.permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // A later failure replaces the record.
    fixture.server.data().refusals = vec![Refused::new("/", 404, "", "Not Found")];
    fixture.environment.wait(31);
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    let (at, reason) = last_failure(&fixture)?;
    assert_eq!(at, Some(printed(clock(&fixture.environment) - START)));
    assert!(reason.ok_or("no reason")?.contains("404 Not Found"));

    fixture.server.data().refusals.clear();
    forced(&fixture, &fixture.environment, "r")?;
    assert_eq!(last_failure(&fixture)?, (None, None));
    assert!(!failure_record(&fixture).exists());
    Ok(())
}

#[test]
fn a_refresh_that_sends_no_request_records_nothing() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.server.data().refusals = vec![Refused::new("/", 429, "", "too many")];
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    let recorded = last_failure(&fixture)?;
    assert!(recorded.0.is_some());
    fixture.server.take_requests();

    // During the wait, and without a token.
    fixture.environment.wait(1);
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    let nobody = FakeEnvironment::new(&fixture.root.0, &[("github.com", &fixture.server)]);
    assert!(forced(&fixture, &nobody, "r").is_err());

    assert!(fixture.server.take_requests().is_empty());
    assert_eq!(last_failure(&fixture)?, recorded);
    Ok(())
}

#[test]
fn a_failed_first_refresh_records_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.server.data().refusals = vec![Refused::new("/", 401, "", "Bad credentials")];
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    assert!(!failure_record(&fixture).exists());

    fixture.mirror()?.discard_unfilled()?;
    assert!(!fixture.root.0.join("github.com/o/r").exists());

    // The same failure of a filled copy is recorded.
    fixture.server.data().refusals.clear();
    forced(&fixture, &fixture.environment, "r")?;
    fixture.server.data().refusals = vec![Refused::new("/", 401, "", "Bad credentials")];
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    assert!(failure_record(&fixture).is_file());
    Ok(())
}

#[test]
fn a_failure_record_that_cannot_be_written_does_not_change_the_error() -> TestResult {
    let fixture = Fixture::synced()?;
    // A directory where the file belongs.
    fs::create_dir_all(failure_record(&fixture).join("in-the-way"))?;
    fixture.server.data().refusals = vec![Refused::new("/", 401, "", "Bad credentials")];

    let error = forced(&fixture, &fixture.environment, "r")
        .err()
        .ok_or("no error")?;

    assert!(
        matches!(error, pinax::sync::Error::Http { status: 401, .. }),
        "{error}"
    );
    assert_eq!(last_failure(&fixture)?, (None, None));
    let names: Vec<_> = fs::read_dir(fixture.root.0.join("github.com/o/r"))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<_>>()?;
    assert!(
        !names
            .iter()
            .any(|name| name.to_string_lossy().starts_with("last-failure.json.")),
        "{names:?}"
    );

    fixture.server.data().refusals.clear();
    forced(&fixture, &fixture.environment, "r")?;
    Ok(())
}

/// An answer of `GET /rate_limit` with this much of 5000 left of each.
fn quota(core: u64, graphql: u64) -> Value {
    let resource = |remaining| json!({ "limit": 5000, "remaining": remaining });
    json!({ "resources": { "core": resource(core), "graphql": resource(graphql) } })
}

fn asks_the_quota(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|request| request.path == "/rate_limit")
        .count()
}

/// A synced copy whose full resync is `hours` old at the next refresh, with
/// issue 2 gone on GitHub, which answers `404` for it: only a full resync removes
/// it then.
fn aged_resync(hours: u64) -> Result<Fixture, Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::synced()?;
    let last = fixture
        .mirror()?
        .sync_state()?
        .last_full_resync
        .ok_or("no full resync")?;
    assert_eq!(last, printed(31));
    // `Fixture::refresh` waits 31 s before it refreshes.
    let now = clock(&fixture.environment) - START;
    fixture.environment.wait(hours * 60 * 60 - now);
    fixture.server.data().issues.remove(&2);
    Ok(fixture)
}

#[test]
fn a_due_full_resync_waits_while_a_quota_is_below_a_fifth() -> TestResult {
    for (core, graphql) in [(999, 5000), (5000, 999), (0, 0)] {
        let case = format!("core {core}, graphql {graphql}");
        let fixture = aged_resync(7 * 24)?;
        fixture.server.data().rate_limit = Some(quota(core, graphql));
        let before = fixture.mirror()?.sync_state()?.last_full_resync;

        let refresh = fixture.refresh()?;

        assert_eq!(refresh.outcome, Outcome::Incremental, "{case}");
        // The five lists and the confirmation of issue 2, which the check that
        // is due too does not find; the question for the quota is free.
        assert_eq!(refresh.cost.rest_calls, 6, "{case}");
        assert_eq!(asks_the_quota(&fixture.server.take_requests()), 1, "{case}");
        assert_eq!(last_trigger(&fixture)?, "max-age", "{case}");
        let mirror = fixture.mirror()?;
        assert!(mirror.issue(2)?.is_some(), "{case}");
        assert_eq!(mirror.sync_state()?.last_full_resync, before, "{case}");

        // A fifth of both is enough again.
        fixture.server.data().rate_limit = Some(quota(1000, 1000));
        assert_eq!(fixture.refresh()?.outcome, Outcome::Full, "{case}");
        assert_eq!(fixture.mirror()?.issue(2)?, None, "{case}");
    }
    Ok(())
}

#[test]
fn a_full_resync_more_than_9_days_old_runs_whatever_is_left() -> TestResult {
    for (seconds_more, expected) in [(0, Outcome::Incremental), (1, Outcome::Full)] {
        let fixture = aged_resync(9 * 24)?;
        fixture.environment.wait(seconds_more);
        fixture.server.data().rate_limit = Some(quota(0, 0));

        assert_eq!(fixture.refresh()?.outcome, expected, "{seconds_more}");
    }
    Ok(())
}

#[test]
fn an_answer_without_the_quota_does_not_hold_the_full_resync_back() -> TestResult {
    for answer in [
        None,
        Some(json!({})),
        Some(json!({ "resources": { "core": { "limit": 5000 } } })),
        Some(json!("no quota")),
    ] {
        let case = format!("{answer:?}");
        let fixture = aged_resync(7 * 24)?;
        fixture.server.data().rate_limit = answer;

        let refresh = fixture.refresh()?;

        assert_eq!(refresh.outcome, Outcome::Full, "{case}");
        assert_eq!(asks_the_quota(&fixture.server.take_requests()), 1, "{case}");
    }
    Ok(())
}

#[test]
fn a_refused_question_for_the_quota_fails_the_refresh_and_sends_no_more() -> TestResult {
    let fixture = aged_resync(7 * 24)?;
    fixture.server.data().refusals = vec![Refused::new("/rate_limit", 429, "", "too many")];

    assert!(fixture.refresh().is_err());

    assert_eq!(fixture.server.take_requests().len(), 1);
    assert_eq!(records(&fixture, "github.com")?.len(), 1);
    let (at, reason) = last_failure(&fixture)?;
    // 7 days and 31 s after the start of the first day.
    assert_eq!(at.as_deref(), Some("2026-12-27T00:00:31Z"));
    let reason = reason.ok_or("no reason")?;
    assert!(reason.contains("429 too many"), "{reason}");
    Ok(())
}

#[test]
fn a_due_full_resync_that_cannot_ask_for_the_quota_is_recorded() -> TestResult {
    let mut fixture = aged_resync(7 * 24 + 1)?;
    // Nothing listens there once the listener is dropped.
    let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    fixture
        .environment
        .servers
        .insert("github.com".to_owned(), format!("http://{closed}"));

    assert!(fixture.refresh().is_err());

    let (at, reason) = last_failure(&fixture)?;
    // 7 days, an hour and 31 s after the start of the first day.
    assert_eq!(at.as_deref(), Some("2026-12-27T01:00:31Z"));
    let reason = reason.ok_or("no reason")?;
    assert!(reason.contains("/rate_limit"), "{reason}");
    Ok(())
}

#[test]
fn a_full_resync_that_was_not_due_by_age_alone_does_not_wait_for_quota() -> TestResult {
    let low = |fixture: &Fixture| fixture.server.data().rate_limit = Some(quota(0, 0));
    let options = |full| RefreshOptions {
        full,
        force: true,
        ..RefreshOptions::default()
    };

    // The first refresh of a copy.
    let fixture = Fixture::new()?;
    low(&fixture);
    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);
    assert_eq!(asks_the_quota(&fixture.server.take_requests()), 0);

    // `--full`, a whole-repository mark and a migration, which all leave the
    // age aside.
    for case in ["--full", "mark", "migration"] {
        let fixture = aged_resync(7 * 24)?;
        low(&fixture);
        fixture.environment.wait(31);
        let mut mirror = fixture.mirror()?;
        if case == "mark" {
            mirror.mark_all_stale()?;
        }
        if case == "migration" {
            let mut state = mirror.sync_state()?;
            state.last_full_resync = None;
            mirror.write_sync_state(&state)?;
        }

        let refresh = mirror.refresh_in(&fixture.environment, &options(case == "--full"))?;

        assert_eq!(refresh.outcome, Outcome::Full, "{case}");
        assert_eq!(asks_the_quota(&fixture.server.take_requests()), 0, "{case}");
    }

    // The events no longer reach the last one seen.
    let fixture = aged_resync(7 * 24)?;
    low(&fixture);
    {
        let mut data = fixture.server.data();
        data.events_per_page = 1;
        data.events.extend((12..=50).map(|id| (id, 1)));
    }
    assert_eq!(fixture.refresh()?.outcome, Outcome::Full);
    assert_eq!(fixture.mirror()?.issue(2)?, None);
    Ok(())
}

#[test]
fn a_refresh_without_a_due_full_resync_does_not_ask_for_the_quota() -> TestResult {
    let fixture = aged_resync(7 * 24 - 1)?;

    assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

    assert_eq!(asks_the_quota(&fixture.server.take_requests()), 0);
    Ok(())
}

/// A refresh of `repo` as a query asks for it.
fn unforced(fixture: &Fixture, repo: &str) -> Result<Refresh, pinax::sync::Error> {
    let mut mirror = Mirror::open_in(&fixture.root.0, "github.com", "o", repo)?;
    mirror.refresh_in(&fixture.environment, &RefreshOptions::default())
}

/// The names of the recorded pauses of github.com.
fn pauses(fixture: &Fixture) -> std::io::Result<Vec<String>> {
    let directory = fixture.root.0.join("outage/github.com");
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// Fails one refresh with a `status`, after which GitHub answers again.
fn fail_once(
    fixture: &Fixture,
    status: u16,
) -> Result<pinax::sync::Error, Box<dyn Error + Send + Sync>> {
    fixture.server.data().refusals = vec![Refused::new("/issues/events", status, "", "down")];
    let error = forced(fixture, &fixture.environment, "r")
        .err()
        .ok_or("no error")?;
    fixture.server.data().refusals.clear();
    fixture.server.take_requests();
    Ok(error)
}

/// No refresh of the host sends a request until `seconds` from now.
fn paused_for(fixture: &Fixture, seconds: u64) -> TestResult {
    let until = printed(clock(&fixture.environment) - START + seconds);
    fixture.environment.wait(seconds - 1);
    for repo in ["r", "other"] {
        let error = unforced(fixture, repo).err().ok_or("no error")?;
        assert!(
            matches!(error, pinax::sync::Error::Transport { .. }),
            "{error}"
        );
        assert!(error.is_outage(), "{error}");
        let reason = format!("no attempt before {until}");
        assert!(error.to_string().contains(&reason), "{error}");
    }
    assert!(fixture.server.take_requests().is_empty(), "{seconds}");
    fixture.environment.wait(1);
    Ok(())
}

#[test]
fn each_failure_in_a_row_doubles_the_pause_up_to_15_minutes() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    for seconds in [30, 60, 120, 240, 480, 900, 900] {
        fail_once(&fixture, 502)?;
        paused_for(&fixture, seconds)?;
        assert_eq!(pauses(&fixture)?.len(), 1, "{seconds}");
    }

    // The pause is over: a refresh asks, and its success ends the count.
    unforced(&fixture, "r")?;
    assert!(!fixture.server.take_requests().is_empty());
    assert_eq!(pauses(&fixture)?, Vec::<String>::new());
    fixture.environment.wait(31);
    fail_once(&fixture, 500)?;
    paused_for(&fixture, 30)
}

#[test]
fn a_query_that_fails_after_the_pause_doubles_it() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    fixture.server.data().refusals = vec![Refused::new("/issues/events", 503, "", "down")];
    assert!(unforced(&fixture, "r").is_err());
    fixture.server.take_requests();
    paused_for(&fixture, 30)?;

    assert!(unforced(&fixture, "r").is_err());
    assert!(!fixture.server.take_requests().is_empty());
    paused_for(&fixture, 60)
}

#[test]
fn a_host_that_cannot_be_reached_pauses_its_repositories_alone() -> TestResult {
    let mut fixture = Fixture::synced()?;
    let url = fixture.server.url.clone();
    // Nothing listens there.
    fixture
        .environment
        .servers
        .insert("github.com".to_owned(), "http://127.0.0.1:1".to_owned());
    fixture.environment.wait(31);
    assert!(unforced(&fixture, "r").is_err());
    fixture
        .environment
        .servers
        .insert("github.com".to_owned(), url);
    let enterprise = FakeGitHub::start("secret-token")?;
    fixture
        .environment
        .servers
        .insert("ghe.example.com".to_owned(), enterprise.url.clone());
    let variables = &mut fixture.environment.variables;
    variables.insert("GH_ENTERPRISE_TOKEN".to_owned(), "secret-token".to_owned());

    let mut mirror = Mirror::open_in(&fixture.root.0, "ghe.example.com", "o", "r")?;
    mirror.refresh_in(&fixture.environment, &RefreshOptions::default())?;
    assert!(!enterprise.take_requests().is_empty());

    paused_for(&fixture, 30)
}

#[test]
fn a_forced_refresh_ignores_the_pause_and_its_success_ends_it() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    fail_once(&fixture, 502)?;
    assert_eq!(pauses(&fixture)?.len(), 1);

    forced(&fixture, &fixture.environment, "r")?;

    assert!(!fixture.server.take_requests().is_empty());
    assert_eq!(pauses(&fixture)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_failure_that_is_no_outage_starts_no_pause() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    for status in [401, 403, 404] {
        fail_once(&fixture, status)?;
        assert_eq!(pauses(&fixture)?, Vec::<String>::new(), "{status}");
    }
    let no_token = FakeEnvironment::new(&fixture.root.0, &[("github.com", &fixture.server)]);
    assert!(forced(&fixture, &no_token, "r").is_err());
    assert_eq!(pauses(&fixture)?, Vec::<String>::new());

    // Neither a rate-limit answer nor the refusal of its wait, and neither an
    // answer of the same refresh that has a server error.
    fixture.server.data().refusals = vec![
        Refused::new("/issues/events", 502, "", "down"),
        Refused::new("/", 429, "", "too many"),
    ];
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    assert!(forced(&fixture, &fixture.environment, "r").is_err());
    assert_eq!(pauses(&fixture)?, Vec::<String>::new());

    // A server error alone, after that wait, does start one.
    fixture.environment.wait(60);
    fail_once(&fixture, 502)?;
    assert_eq!(pauses(&fixture)?.len(), 1);
    Ok(())
}

#[test]
fn a_record_of_a_pause_further_ahead_than_15_minutes_counts_as_none() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    fail_once(&fixture, 502)?;
    let directory = fixture.root.0.join("outage/github.com");
    let [name] = &pauses(&fixture)?[..] else {
        return Err("no record".into());
    };
    fs::remove_file(directory.join(name))?;
    fs::write(directory.join("soon"), "")?;
    let far = clock(&fixture.environment) + 901;
    fs::write(directory.join(format!("{far}-900")), "")?;

    unforced(&fixture, "r")?;
    assert!(!fixture.server.take_requests().is_empty());
    fixture.environment.wait(31);

    // Nor does it count for the length of the next pause.
    fs::write(directory.join(format!("{}-900", far + 60)), "")?;
    fail_once(&fixture, 502)?;
    paused_for(&fixture, 30)
}

#[test]
fn the_record_of_a_pause_is_private_holds_no_token_and_is_no_store() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(31);
    let end = clock(&fixture.environment) + 30;
    fail_once(&fixture, 502)?;

    assert_eq!(pauses(&fixture)?, [format!("{end}-30")]);
    let path = fixture.root.0.join("outage/github.com");
    let file = path.join(format!("{end}-30"));
    assert_eq!(fs::read(&file)?, b"");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).map(|found| found.permissions().mode() & 0o777);
        assert_eq!(mode(&path)?, 0o700);
        assert_eq!(mode(&file)?, 0o600);
    }
    for (host, owner) in [("outage", "github.com"), ("github.com", "outage")] {
        assert!(Mirror::all_of_in(&fixture.root.0, host, owner)?.is_empty());
    }
    Ok(())
}

#[test]
fn a_pause_that_cannot_be_recorded_does_not_change_the_error() -> TestResult {
    let fixture = Fixture::synced()?;
    fs::write(fixture.root.0.join("outage"), "a file")?;
    fixture.environment.wait(31);

    let error = fail_once(&fixture, 502)?;

    assert!(
        matches!(error, pinax::sync::Error::Http { status: 502, .. }),
        "{error}"
    );
    // Without a record nothing is held back.
    unforced(&fixture, "r")?;

    fs::remove_file(fixture.root.0.join("outage"))?;
    fixture.environment.wait(31);
    fail_once(&fixture, 502)?;
    paused_for(&fixture, 30)
}

#[test]
fn a_moved_repository_fails_the_refresh_and_names_the_new_one() -> TestResult {
    // GraphQL may answer with the new name, with none or with the old one.
    for (new_name, hint) in [
        (Some("new-owner/new-repo"), " to new-owner/new-repo"),
        (None, ""),
        (Some("O/R"), ""),
    ] {
        for full in [false, true] {
            let fixture = Fixture::synced()?;
            let target = FakeGitHub::start("secret-token")?;
            {
                let mut data = fixture.server.data();
                data.moved_to = Some(target.url.clone());
                data.new_name = new_name;
            }
            let before = fixture.mirror()?.sync_state()?;
            fixture.environment.wait(31);
            let options = RefreshOptions {
                full,
                ..RefreshOptions::default()
            };

            let error = fixture
                .mirror()?
                .refresh_in(&fixture.environment, &options)
                .err()
                .ok_or("the refresh succeeded")?;

            assert!(!error.is_outage(), "{error}");
            let reason = error.to_string();
            let said = format!("answered 301 the repository was renamed or transferred{hint}");
            assert!(reason.ends_with(&said), "{reason}");
            let status = fixture.mirror()?.status()?;
            // The record leaves out the parameters of the URL.
            let recorded = status.last_failure_reason.ok_or("no reason")?;
            assert!(recorded.ends_with(&said), "{recorded}");
            assert_eq!(fixture.mirror()?.sync_state()?, before);
            let requests = fixture.server.take_requests();
            let asked = requests.iter().filter(|request| request.method == "POST");
            assert_eq!(asked.count(), 1, "{requests:?}");
            assert!(target.take_requests().is_empty());
        }
    }
    Ok(())
}

/// The requests that confirm over REST whether the repository still has `number`.
fn confirmations(requests: &[Request], number: u64) -> usize {
    let path = format!("/repos/o/r/issues/{number}");
    requests
        .iter()
        .filter(|request| request.path == path)
        .count()
}

/// The open issue 2 with a comment, a parent, a sub-issue and an issue it blocks.
fn linked_issue() -> Result<Fixture, Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        for (number, issue) in &mut data.issues {
            issue.open = true;
            issue.parent = None;
            issue.sub_issues = Vec::new();
            issue.blocked_by = Vec::new();
            if *number == 1 {
                issue.sub_issues = vec![("r".to_owned(), 2)];
                issue.blocked_by = vec![("r".to_owned(), 2)];
            } else if *number == 2 {
                issue.parent = Some(("r".to_owned(), 1));
                issue.sub_issues = vec![("r".to_owned(), 3)];
            } else if *number == 3 {
                issue.parent = Some(("r".to_owned(), 2));
            }
        }
        data.comments.insert(20, fake_comment(2, 20));
        let mut pull_request = fake_pull_request("2026-12-01T00:00:00Z");
        pull_request.closes = vec![("r".to_owned(), 2)];
        data.pull_requests.insert(4, pull_request);
    }
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    Ok(fixture)
}

/// What GitHub makes of the repository when issue 2 leaves it.
fn remove_issue_2(data: &mut Data, status: u16) {
    data.issues.remove(&2);
    data.comments.remove(&20);
    data.gone.insert(2, status);
    for (number, issue) in &mut data.issues {
        issue.sub_issues.retain(|link| link.1 != 2);
        issue.blocked_by.retain(|link| link.1 != 2);
        if *number == 3 {
            issue.parent = None;
        }
    }
}

fn assert_issue_2_is_gone(fixture: &Fixture) -> TestResult {
    let mirror = fixture.mirror()?;
    assert!(mirror.issue(2)?.is_none());
    assert_eq!(mirror.comments(2)?.len(), 0);
    let first = mirror.issue(1)?.ok_or("no 1")?;
    assert!(first.sub_issues.is_empty(), "{:?}", first.sub_issues);
    assert!(first.blocked_by.is_empty(), "{:?}", first.blocked_by);
    assert_eq!(mirror.issue(3)?.ok_or("no 3")?.parent, None);
    let pulls = mirror.pull_requests(&all_pull_requests())?.result;
    assert!(pulls.iter().all(|pull| pull.closes.is_empty()));
    assert!(!ready(fixture)?.contains(&2));
    for text in ["\"comment 20\"", "\"body 2\""] {
        assert!(
            mirror
                .search(text, &SearchFilter::default())?
                .result
                .is_empty(),
            "{text}"
        );
    }
    assert!(mirror.stale()?.is_empty());
    Ok(())
}

#[test]
fn a_marked_issue_that_was_deleted_or_transferred_leaves_the_copy() -> TestResult {
    // `410` for a deleted issue, `301` for a transferred one.
    for status in [410, 301] {
        let fixture = linked_issue()?;
        for text in ["\"comment 20\"", "\"body 2\""] {
            let found = fixture
                .mirror()?
                .search(text, &SearchFilter::default())?
                .result;
            assert_eq!(found.len(), 1, "{status} {text}");
        }
        remove_issue_2(&mut fixture.server.data(), status);
        fixture.mirror()?.mark_stale(&[2])?;

        assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

        assert_issue_2_is_gone(&fixture)?;
        let requests = fixture.server.take_requests();
        assert_eq!(confirmations(&requests, 2), 1, "{status}");
        // The issues that linked to it are read again.
        assert_eq!(asked(&requests, 1), (true, false), "{status}");
        assert_eq!(asked(&requests, 3), (true, false), "{status}");
    }
    Ok(())
}

#[test]
fn a_removed_issue_that_an_event_names_leaves_the_copy() -> TestResult {
    let fixture = linked_issue()?;
    {
        let mut data = fixture.server.data();
        remove_issue_2(&mut data, 410);
        data.events.push((900, 2));
        // The list of the comments still has one, in the same refresh.
        data.comments.insert(20, fake_comment(2, 20));
    }

    forced(&fixture, &fixture.environment, "r")?;

    assert_issue_2_is_gone(&fixture)
}

#[test]
fn links_to_a_removed_issue_go_although_the_reread_issues_still_name_them() -> TestResult {
    let fixture = linked_issue()?;
    {
        let mut data = fixture.server.data();
        data.issues.remove(&2);
        data.gone.insert(2, 410);
    }
    fixture.mirror()?.mark_stale(&[2])?;

    fixture.refresh()?;

    let mirror = fixture.mirror()?;
    let first = mirror.issue(1)?.ok_or("no 1")?;
    assert!(first.sub_issues.is_empty(), "{:?}", first.sub_issues);
    assert!(first.blocked_by.is_empty(), "{:?}", first.blocked_by);
    assert_eq!(mirror.issue(3)?.ok_or("no 3")?.parent, None);
    Ok(())
}

#[test]
fn a_stored_issue_stays_unless_github_says_it_is_gone() -> TestResult {
    // GraphQL does not know it; REST still has it, or answers `404`.
    for status in [200, 404] {
        let fixture = linked_issue()?;
        {
            let mut data = fixture.server.data();
            data.unknown.insert(2);
            if status == 404 {
                data.issues.remove(&2);
            }
        }
        fixture.mirror()?.mark_stale(&[2])?;

        fixture.refresh()?;

        let mirror = fixture.mirror()?;
        assert!(mirror.issue(2)?.is_some(), "{status}");
        assert_eq!(mirror.comments(2)?.len(), 1, "{status}");
        let requests = fixture.server.take_requests();
        assert_eq!(confirmations(&requests, 2), 1, "{status}");
    }
    Ok(())
}

#[test]
fn a_failed_confirmation_leaves_the_copy_and_the_mark() -> TestResult {
    let fixture = linked_issue()?;
    {
        let mut data = fixture.server.data();
        remove_issue_2(&mut data, 500);
    }
    fixture.mirror()?.mark_stale(&[2])?;

    assert!(fixture.refresh().is_err());

    let mirror = fixture.mirror()?;
    assert!(mirror.issue(2)?.is_some());
    assert!(!mirror.stale()?.is_empty());
    Ok(())
}

#[test]
fn a_new_number_that_graphql_does_not_know_is_not_confirmed_and_is_read_again() -> TestResult {
    let fixture = Fixture::synced()?;
    {
        let mut data = fixture.server.data();
        data.issues.insert(8, fake_issue(8));
        update_issue(&mut data, 8, "2026-12-10T00:00:01Z");
        data.unknown.insert(8);
    }
    fixture.refresh()?;
    let requests = fixture.server.take_requests();
    assert_eq!(confirmations(&requests, 8), 0);
    fixture.server.data().unknown.clear();

    fixture.refresh()?;

    assert!(fixture.mirror()?.issue(8)?.is_some());
    Ok(())
}

#[test]
fn a_stored_pull_request_github_no_longer_has_leaves_the_copy() -> TestResult {
    let fixture = Fixture::new()?;
    let pull_request = fake_pull_request("2026-12-01T00:00:00Z");
    fixture.server.data().pull_requests.insert(4, pull_request);
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    assert_eq!(pull_requests(&fixture)?, [(4, PullRequestState::Open)]);
    {
        let mut data = fixture.server.data();
        data.pull_requests.remove(&4);
        data.gone.insert(4, 410);
    }
    fixture.mirror()?.mark_stale(&[4])?;

    fixture.refresh()?;

    assert_eq!(pull_requests(&fixture)?, []);
    assert!(fixture.mirror()?.stale()?.is_empty());
    let requests = fixture.server.take_requests();
    assert_eq!(confirmations(&requests, 4), 1);
    Ok(())
}

/// How many queries listed the numbers of all issues and pull requests.
fn listings(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|request| request.body.contains(LISTING_QUERY))
        .count()
}

/// The seconds of `hours`, less the 31 that [`Fixture::refresh`] waits.
fn until_refresh_after(hours: u64) -> u64 {
    hours * 60 * 60 - 31
}

#[test]
fn an_issue_that_was_deleted_or_transferred_is_gone_after_the_next_check() -> TestResult {
    for status in [410, 301] {
        let fixture = linked_issue()?;
        remove_issue_2(&mut fixture.server.data(), status);
        fixture.refresh()?;
        assert!(fixture.mirror()?.issue(2)?.is_some(), "no check is due");
        assert_eq!(listings(&fixture.server.take_requests()), 0);
        fixture.environment.wait(until_refresh_after(24));

        assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

        assert_issue_2_is_gone(&fixture)?;
        assert!(fixture.mirror()?.issue(1)?.is_some());
        let requests = fixture.server.take_requests();
        assert_eq!(listings(&requests), 1, "{status}");
        assert_eq!(confirmations(&requests, 2), 1, "{status}");
        // By REST only the five lists of every refresh and the confirmation.
        let gets = requests.iter().filter(|request| request.method == "GET");
        assert_eq!(gets.count(), 6, "{status}");
    }
    Ok(())
}

/// How many requests asked for the comments of issue `number` alone.
fn comment_reads(requests: &[Request], number: u64) -> usize {
    requests
        .iter()
        .filter(|request| commented_issue(&request.path) == Some(number))
        .count()
}

/// The issues found by the words `text`.
fn found(fixture: &Fixture, text: &str) -> Result<Vec<u64>, Box<dyn Error + Send + Sync>> {
    let found = fixture.mirror()?.search(text, &SearchFilter::default())?;
    Ok(found.result.iter().map(|issue| issue.number).collect())
}

/// A copy with the comments 20 to 22 of issue 2 and 30 of issue 3, all issues
/// open: a search finds only those.
fn commented() -> Result<Fixture, Box<dyn Error + Send + Sync>> {
    let fixture = Fixture::new()?;
    {
        let mut data = fixture.server.data();
        for issue in data.issues.values_mut() {
            issue.open = true;
        }
        data.comments.extend([
            (20, fake_comment(2, 20)),
            (21, fake_comment(2, 21)),
            (22, fake_comment(2, 22)),
            (30, fake_comment(3, 30)),
        ]);
    }
    fixture.refresh()?;
    fixture.refresh()?;
    fixture.server.take_requests();
    Ok(fixture)
}

#[test]
fn a_deleted_comment_is_gone_after_the_next_check_also_from_the_search() -> TestResult {
    let fixture = commented()?;
    assert_eq!(found(&fixture, "\"comment 21\"")?, [2]);
    fixture.server.data().comments.remove(&21);
    fixture.refresh()?;
    assert_eq!(bodies(&fixture, 2)?.len(), 3, "no check is due");
    fixture.server.take_requests();
    fixture.environment.wait(until_refresh_after(24));

    let refresh = fixture.refresh()?;

    assert_eq!(refresh.outcome, Outcome::Incremental);
    assert_eq!(bodies(&fixture, 2)?, ["comment 20", "comment 22"]);
    assert_eq!(found(&fixture, "\"comment 21\"")?, [0; 0]);
    assert_eq!(found(&fixture, "\"comment 22\"")?, [2]);
    assert_eq!(refresh.cost.graphql_points, 1);
    let requests = fixture.server.take_requests();
    assert_eq!(comment_reads(&requests, 2), 1);
    // The number of comments of issue 3 is unchanged.
    assert_eq!(comment_reads(&requests, 3), 0);
    assert_eq!(bodies(&fixture, 3)?, ["comment 30"]);
    Ok(())
}

#[test]
fn the_only_comment_of_an_issue_is_gone_after_the_next_check() -> TestResult {
    let fixture = commented()?;
    assert_eq!(found(&fixture, "\"comment 30\"")?, [3]);
    fixture.server.data().comments.remove(&30);
    fixture.environment.wait(until_refresh_after(24));

    fixture.refresh()?;

    assert_eq!(bodies(&fixture, 3)?.len(), 0);
    assert_eq!(found(&fixture, "\"comment 30\"")?, [0; 0]);
    assert!(fixture.mirror()?.issue(3)?.is_some());
    Ok(())
}

#[test]
fn a_check_with_the_same_numbers_of_comments_reads_none_again() -> TestResult {
    let fixture = commented()?;
    {
        let mut data = fixture.server.data();
        // The comments of a pull request are not in the copy and not compared.
        let pull_request = fake_pull_request("2026-12-01T00:00:00Z");
        data.pull_requests.insert(4, pull_request);
        let of_pull_request = FakeComment {
            pull_request: true,
            ..fake_comment(4, 40)
        };
        data.comments.insert(40, of_pull_request);
        // A new comment comes with the list of the changed ones.
        let new = FakeComment {
            updated_at: "2026-12-10T00:00:02Z".to_owned(),
            ..fake_comment(3, 31)
        };
        data.comments.insert(31, new);
    }
    fixture.environment.wait(until_refresh_after(24));

    fixture.refresh()?;

    assert_eq!(bodies(&fixture, 3)?, ["comment 30", "comment 31"]);
    let requests = fixture.server.take_requests();
    assert_eq!(listings(&requests), 1);
    for number in 1..=4 {
        assert_eq!(comment_reads(&requests, number), 0, "{number}");
    }
    Ok(())
}

#[test]
fn a_deleted_comment_is_found_although_a_new_one_makes_up_the_number() -> TestResult {
    let fixture = commented()?;
    {
        let mut data = fixture.server.data();
        data.comments.remove(&21);
        let new = FakeComment {
            updated_at: "2026-12-10T00:00:02Z".to_owned(),
            ..fake_comment(2, 23)
        };
        data.comments.insert(23, new);
    }
    fixture.environment.wait(until_refresh_after(24));

    fixture.refresh()?;

    assert_eq!(
        bodies(&fixture, 2)?,
        ["comment 20", "comment 22", "comment 23"]
    );
    Ok(())
}

#[test]
fn every_page_of_the_comments_of_an_issue_is_read() -> TestResult {
    let fixture = commented()?;
    {
        let mut data = fixture.server.data();
        data.comments.remove(&20);
        data.comments_per_page = 1;
    }
    fixture.environment.wait(until_refresh_after(24));

    fixture.refresh()?;

    assert_eq!(bodies(&fixture, 2)?, ["comment 21", "comment 22"]);
    assert_eq!(comment_reads(&fixture.server.take_requests(), 2), 2);
    Ok(())
}

#[test]
fn a_failed_read_of_the_comments_removes_none_and_the_check_stays_due() -> TestResult {
    let fixture = commented()?;
    {
        let mut data = fixture.server.data();
        data.comments.remove(&21);
        data.refusals = vec![Refused::new("/issues/2/comments", 500, "", "down")];
    }
    fixture.environment.wait(until_refresh_after(24));

    assert!(fixture.refresh().is_err());

    assert_eq!(bodies(&fixture, 2)?.len(), 3);
    fixture.server.data().refusals.clear();
    forced(&fixture, &fixture.environment, "r")?;
    assert_eq!(bodies(&fixture, 2)?, ["comment 20", "comment 22"]);
    Ok(())
}

#[test]
fn a_pull_request_github_no_longer_has_is_gone_after_the_next_check() -> TestResult {
    let fixture = linked_issue()?;
    {
        let mut data = fixture.server.data();
        data.pull_requests.remove(&4);
        data.gone.insert(4, 410);
    }
    fixture.environment.wait(until_refresh_after(24));

    fixture.refresh()?;

    assert_eq!(pull_requests(&fixture)?, []);
    assert!(fixture.mirror()?.issue(2)?.is_some());
    Ok(())
}

#[test]
fn a_number_that_is_only_missing_from_the_list_is_kept() -> TestResult {
    let fixture = linked_issue()?;
    fixture.server.data().unlisted = BTreeSet::from([2, 4]);
    fixture.environment.wait(until_refresh_after(24));

    fixture.refresh()?;

    assert_eq!(fixture.mirror()?.comments(2)?.len(), 1);
    assert!(fixture.mirror()?.issue(2)?.is_some());
    assert_eq!(pull_requests(&fixture)?, [(4, PullRequestState::Open)]);
    let requests = fixture.server.take_requests();
    assert_eq!(confirmations(&requests, 2), 1);
    assert_eq!(confirmations(&requests, 4), 1);
    Ok(())
}

#[test]
fn a_check_reads_every_page_and_a_list_that_ended_is_not_asked_again() -> TestResult {
    let fixture = linked_issue()?;
    {
        let mut data = fixture.server.data();
        // Issues 1 to 3 and pull request 4.
        data.listing_page = 1;
    }
    fixture.environment.wait(until_refresh_after(24));

    let refresh = fixture.refresh()?;

    let requests = fixture.server.take_requests();
    let asked: Vec<bool> = requests
        .iter()
        .filter(|request| request.body.contains(LISTING_QUERY))
        .map(|request| request.body.contains("pullRequests("))
        .collect();
    assert_eq!(asked, [true, false, false]);
    assert_eq!(refresh.cost.graphql_points, 3);
    for number in 1..=4 {
        assert_eq!(confirmations(&requests, number), 0, "{number}");
    }
    Ok(())
}

#[test]
fn a_check_that_finds_nothing_runs_again_after_24_hours_only() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(until_refresh_after(24));
    for (hours, expected) in [(0, 1), (0, 0), (23, 0), (1, 1), (0, 0)] {
        fixture.environment.wait(hours * 60 * 60);

        assert_eq!(fixture.refresh()?.outcome, Outcome::Incremental);

        let requests = fixture.server.take_requests();
        assert_eq!(listings(&requests), expected, "{hours}");
    }
    Ok(())
}

#[test]
fn a_full_resync_counts_as_a_check() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(until_refresh_after(24));
    full_refresh(&fixture)?;
    assert_eq!(listings(&fixture.server.take_requests()), 0);

    fixture.refresh()?;

    assert_eq!(listings(&fixture.server.take_requests()), 0);
    Ok(())
}

#[test]
fn a_failed_or_partial_listing_removes_nothing_and_the_check_stays_due() -> TestResult {
    let refused = |status| Refused::new(LISTING_QUERY, status, "", "down");
    let changes: [(&str, Change); 7] = [
        ("an error beside the data", |answer| {
            answer["errors"] = json!([{ "type": "INTERNAL", "message": "timeout" }]);
        }),
        ("a node without a number", |answer| {
            answer["data"]["repository"]["issues"]["nodes"][0] = Value::Null;
        }),
        ("an issue without its number of comments", |answer| {
            answer["data"]["repository"]["issues"]["nodes"][0]["comments"] = Value::Null;
        }),
        ("no list of pull requests", |answer| {
            answer["data"]["repository"]["pullRequests"] = Value::Null;
        }),
        ("no nodes", |answer| {
            answer["data"]["repository"]["issues"]["nodes"] = Value::Null;
        }),
        ("a further page without a cursor", |answer| {
            answer["data"]["repository"]["issues"]["pageInfo"] = json!({ "hasNextPage": true });
        }),
        ("no word on a further page", |answer| {
            answer["data"]["repository"]["issues"]["pageInfo"] = Value::Null;
        }),
    ];
    let failures = [("500", Some(refused(500)), None)]
        .into_iter()
        .chain(changes.map(|(case, change)| (case, None, Some(change))));
    for (case, refusal, change) in failures {
        let fixture = linked_issue()?;
        remove_issue_2(&mut fixture.server.data(), 410);
        {
            let mut data = fixture.server.data();
            data.refusals = refusal.into_iter().collect();
            data.listing_change = change;
        }
        fixture.environment.wait(until_refresh_after(24));

        assert!(fixture.refresh().is_err(), "{case}");

        assert!(fixture.mirror()?.issue(2)?.is_some(), "{case}");
        let requests = fixture.server.take_requests();
        assert_eq!(confirmations(&requests, 2), 0, "{case}");

        {
            let mut data = fixture.server.data();
            data.refusals.clear();
            data.listing_change = None;
        }
        forced(&fixture, &fixture.environment, "r")?;
        assert_issue_2_is_gone(&fixture)?;
    }
    Ok(())
}

#[test]
fn a_young_copy_with_marked_numbers_leaves_a_due_check_to_the_next_refresh() -> TestResult {
    let fixture = Fixture::synced()?;
    fixture.environment.wait(until_refresh_after(24) - 10);
    fixture.refresh()?;
    fixture.server.take_requests();
    // The copy is 11 s old and the last full resync 24 hours and more.
    fixture.environment.wait(11);
    fixture.mirror()?.mark_stale(&[2])?;
    let last_check = fixture.root.0.join("github.com/o/r/last-check");
    // As if the refresh before had not checked.
    fs::remove_file(&last_check)?;

    young_refresh(&fixture)?;

    let requests = fixture.server.take_requests();
    assert_eq!(asked(&requests, 2), (true, false));
    assert_eq!(listings(&requests), 0);
    assert!(requests.iter().all(|request| list(&request.path).is_none()));
    assert!(!last_check.exists());

    fixture.refresh()?;

    assert_eq!(listings(&fixture.server.take_requests()), 1);
    assert_eq!(fs::read_to_string(&last_check)?.len(), 20);
    Ok(())
}
