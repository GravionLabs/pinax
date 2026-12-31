//! The requests to GitHub: conditional REST reads and GraphQL queries.
//!
//! GraphQL cost, as GitHub computes it from the connections of a query: a page
//! of the full sync (100 issues, four connections each) about 4 points, a batch
//! of 50 changed issues about 2 points, a further page of one connection 1 point.
//! The Projects of the issues add 1 point to a page of the full sync. A token
//! without the scope for them costs one more query per refresh that reads issues.
//! Pull requests are asked in queries of their own, with two connections each:
//! a page of the full sync and a batch of changed ones about 2 points each.
//! A page of the daily check, 100 numbers of each kind and the number of comments
//! of each issue, costs 1 point.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use super::account::{Api, Token};
use super::limit::Wait;
use super::{Cost, Count, Error, Result, names_rate_limit};
use crate::report::{Charged, Route};
use crate::store::{
    Actor, BlockerState, Comment, Issue, IssueMilestone, IssueRef, Label, MilestoneInfo,
    ProjectItem, PullRequest, PullRequestState, RepositoryInfo, State,
};

const TIMEOUT: Duration = Duration::from_secs(30);
/// The last second of the year 9999, the latest one a time of the logs can be.
const LAST_TIME: u64 = 253_402_300_799;
/// For the name of the server, and again for the connection to it.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const BODY_LIMIT: u64 = 64 * 1024 * 1024;
/// Changed issues per GraphQL query.
const BATCH: usize = 50;

const LABEL: &str = "id name color description";
const ASSIGNEE: &str = "__typename id login name";
/// Every kind of author is a node; only a user has a name.
const AUTHOR: &str = "__typename login ... on Node { id } ... on User { name }";
const LINK: &str = "number repository { name owner { login } }";
/// What `gh repo view` prints of the repository itself; it adds no points.
const REPOSITORY: &str = "id name nameWithOwner url owner { id login } defaultBranchRef { name }";
/// The connections of an issue and the fields of their nodes.
const CONNECTIONS: [(&str, &str); 4] = [
    ("labels", LABEL),
    ("assignees", ASSIGNEE),
    ("subIssues", LINK),
    ("blockedBy", LINK),
];
/// The connection of an issue to its Projects, asked only when the Project
/// Status is on, and what it reads of each: of the fields of a Project only
/// `Status`, and only as a single select.
const PROJECT_ITEMS: (&str, &str) = (
    "projectItems",
    "project { number owner { ... on Organization { login } ... on User { login } } }
    fieldValueByName(name: \"Status\") { ... on ProjectV2ItemFieldSingleSelectValue { name } }",
);
/// The connections of a pull request and the fields of their nodes.
const PULL_REQUEST_CONNECTIONS: [(&str, &str); 2] =
    [("labels", LABEL), ("closingIssuesReferences", LINK)];

/// The GraphQL field of an issue or a pull request, by number.
#[derive(Clone, Copy)]
enum Kind {
    Issue,
    PullRequest,
}

impl Kind {
    fn field(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::PullRequest => "pullRequest",
        }
    }
}

/// The answer to a conditional REST read.
pub(super) enum Page {
    NotModified,
    Modified {
        items: Vec<Value>,
        etag: Option<String>,
        next: Option<String>,
    },
}

/// The newest `updatedAt` of an issue, asked beside a page of a full resync.
const NEWEST: &str = "newest: issues(first: 1, orderBy: {field: UPDATED_AT, direction: DESC}) {
  nodes { updatedAt }
}";

/// The answer to [`Client::all_pull_requests`].
pub(super) struct AllPullRequests {
    pub(super) pull_requests: Vec<PullRequest>,
    /// The newest `updatedAt` of an issue when the first page was answered;
    /// `None` without one.
    pub(super) newest: Option<String>,
}

/// What the daily check lists.
#[derive(Default)]
pub(super) struct Listing {
    /// Of all issues and pull requests.
    pub(super) numbers: BTreeSet<u64>,
    /// How many comments each issue has, by its number.
    pub(super) comments: BTreeMap<u64, u64>,
}

/// The answer to [`Client::all_issues`].
pub(super) struct AllIssues {
    pub(super) issues: Vec<Issue>,
    /// The newest `updatedAt` of an issue; `None` without one.
    pub(super) newest: Option<String>,
    pub(super) repository: Option<RepositoryInfo>,
}

/// The first rate-limit answer of a refresh, and the time each one named.
struct Refused {
    status: u16,
    url: String,
    message: String,
    waits: Vec<Wait>,
}

pub(super) struct Client<'a> {
    agent: ureq::Agent,
    api: Api,
    token: Token,
    owner: &'a str,
    repo: &'a str,
    pub(super) cost: Cost,
    /// The REST requests of [`Client::cost`] that were not answered with `304`,
    /// by route.
    pub(super) charged: Charged,
    /// Whether a request was sent, which [`Client::cost`] does not tell: it
    /// leaves out `GET /rate_limit`.
    pub(super) sent: bool,
    /// The longest `X-Poll-Interval` GitHub sent, in seconds.
    pub(super) poll_interval: Option<u64>,
    /// Whether the queries for issues ask for their Projects.
    projects: bool,
    /// Whether the token lacks the scope for the Projects; `None` until a query
    /// asked for them.
    pub(super) project_scope_missing: Option<bool>,
    /// Shared with the siblings: after a rate-limit answer none of them sends
    /// another request.
    refused: Arc<Mutex<Option<Refused>>>,
}

impl<'a> Client<'a> {
    /// With `projects` the issues are read with their Projects.
    pub(super) fn new(
        api: Api,
        token: Token,
        owner: &'a str,
        repo: &'a str,
        projects: bool,
    ) -> Self {
        // A redirect is not followed: the token goes to the API of its host only.
        // The proxy comes from the variables `ureq` reads (`ALL_PROXY`,
        // `HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY`), the default of the config.
        let agent = ureq::Agent::config_builder()
            .tls_config(tls_config())
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_global(Some(TIMEOUT))
            .timeout_resolve(Some(CONNECT_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .user_agent(concat!("pinax/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            api,
            token,
            owner,
            repo,
            cost: Cost::default(),
            charged: Charged::default(),
            sent: false,
            poll_interval: None,
            projects,
            project_scope_missing: None,
            refused: Arc::default(),
        }
    }

    /// A client for another thread, with the connections of this one and a cost
    /// of its own; [`Client::join`] adds it up.
    pub(super) fn sibling(&self) -> Self {
        Self {
            agent: self.agent.clone(),
            api: self.api.clone(),
            token: self.token.clone(),
            cost: Cost::default(),
            charged: Charged::default(),
            sent: false,
            poll_interval: None,
            refused: Arc::clone(&self.refused),
            ..*self
        }
    }

    /// Takes over what a [`Client::sibling`] spent, and the longest interval.
    pub(super) fn join(&mut self, sibling: &Self) {
        self.sent |= sibling.sent;
        self.cost.rest_calls += sibling.cost.rest_calls;
        self.cost.rest_not_modified += sibling.cost.rest_not_modified;
        self.cost.graphql_points += sibling.cost.graphql_points;
        self.cost.core = Count::later(self.cost.core, sibling.cost.core);
        self.cost.graphql = Count::later(self.cost.graphql, sibling.cost.graphql);
        self.charged.join(sibling.charged);
        self.poll_interval = self.poll_interval.max(sibling.poll_interval);
    }

    /// The times the rate-limit answers of this client and its siblings named.
    pub(super) fn waits(&self) -> Vec<Wait> {
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        refused
            .as_ref()
            .map_or_default(|refused| refused.waits.clone())
    }

    /// Called before each request, and notes that it is sent. After a
    /// rate-limit answer it is that answer again, instead of a further request.
    fn may_ask(&mut self) -> Result<()> {
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        match &*refused {
            None => {
                self.sent = true;
                Ok(())
            }
            Some(refused) => Err(Error::Http {
                status: refused.status,
                url: refused.url.clone(),
                message: refused.message.clone(),
            }),
        }
    }

    fn refuse(&self, status: u16, url: &str, message: &str, wait: Wait) {
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        refused
            .get_or_insert_with(|| Refused {
                status,
                url: url.to_owned(),
                message: message.to_owned(),
                waits: Vec::new(),
            })
            .waits
            .push(wait);
    }

    /// [`read_json`], which also keeps the wait of a rate-limit answer.
    fn read(
        &self,
        url: &str,
        status: u16,
        response: ureq::http::Response<ureq::Body>,
    ) -> Result<Value> {
        let wait = wait_of(&response);
        let answer = read_json(url, status, response);
        match &answer {
            Err(Error::Http {
                status, message, ..
            }) if *status == 429 || *status == 403 && names_rate_limit(message) => {
                self.refuse(*status, url, message, wait);
            }
            // A spent GraphQL quota has the status `200`.
            Ok(json) => {
                let errors = json["errors"].as_array();
                if let Some(error) = errors.into_iter().flatten().find(|e| is_rate_limit(e)) {
                    let message = error["message"].as_str().unwrap_or_default();
                    self.refuse(429, url, message, wait);
                }
            }
            Err(_) => {}
        }
        answer
    }

    /// The URL of `path` below the repository.
    pub(super) fn repository_url(&self, path: &str) -> String {
        format!(
            "{}/repos/{}/{}/{path}",
            self.api.rest, self.owner, self.repo
        )
    }

    /// A conditional REST read. The `route` is what the cost log counts it as.
    fn request(
        &mut self,
        route: Route,
        url: &str,
        etag: Option<&str>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let mut request = self
            .agent
            .get(url)
            .header("Authorization", format!("Bearer {}", self.token.secret()))
            .header("Accept", "application/vnd.github+json");
        if let Some(etag) = etag {
            request = request.header("If-None-Match", etag);
        }
        self.may_ask()?;
        self.cost.rest_calls += 1;
        // Counted as charged until GitHub says otherwise, also when no answer comes.
        *self.charged.of_mut(route) += 1;
        let response = request.call().map_err(|error| transport(url, &error))?;
        let interval = header(&response, "x-poll-interval").and_then(|value| value.parse().ok());
        self.poll_interval = self.poll_interval.max(interval);
        if response.status().as_u16() == 304 {
            self.cost.rest_not_modified += 1;
            *self.charged.of_mut(route) -= 1;
        }
        self.count(&response);
        Ok(response)
    }

    /// Keeps the count of the quota the headers of an answer state, when they
    /// state all of it.
    fn count(&mut self, response: &ureq::http::Response<ureq::Body>) {
        let kept = match header(response, "x-ratelimit-resource").as_deref() {
            Some("core") => &mut self.cost.core,
            Some("graphql") => &mut self.cost.graphql,
            _ => return,
        };
        let number = |name| header(response, name)?.parse::<u64>().ok();
        let count = || {
            Some(Count {
                limit: number("x-ratelimit-limit")?,
                used: number("x-ratelimit-used")?,
                remaining: number("x-ratelimit-remaining")?,
                reset: number("x-ratelimit-reset").filter(|&reset| reset <= LAST_TIME)?,
            })
        };
        *kept = Count::later(*kept, count());
    }

    /// Whether less than a fifth of the limit of `core` or of `graphql` is
    /// left. False for an answer without these values, as the `404` of a host
    /// without rate limits. GitHub does not count the request, nor does
    /// [`Client::cost`].
    pub(super) fn is_quota_low(&mut self) -> Result<bool> {
        let url = format!("{}/rate_limit", self.api.rest);
        self.may_ask()?;
        let response = self
            .agent
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.token.secret()))
            .header("Accept", "application/vnd.github+json")
            .call()
            .map_err(|error| transport(&url, &error))?;
        let status = response.status().as_u16();
        // A rate-limit answer is kept: the refresh then sends nothing more.
        let Ok(answer) = self.read(&url, status, response) else {
            return Ok(false);
        };
        Ok(["core", "graphql"].into_iter().any(|name| {
            let resource = &answer["resources"][name];
            let (limit, remaining) = (&resource["limit"], &resource["remaining"]);
            limit
                .as_u64()
                .zip(remaining.as_u64())
                .is_some_and(|(limit, remaining)| remaining.saturating_mul(5) < limit)
        }))
    }

    /// A conditional read of a list.
    pub(super) fn get(&mut self, route: Route, url: &str, etag: Option<&str>) -> Result<Page> {
        let response = self.request(route, url, etag)?;
        let status = response.status().as_u16();
        if status == 304 {
            return Ok(Page::NotModified);
        }
        let etag = header(&response, "etag");
        let next = header(&response, "link").and_then(|link| next_link(&link));
        // The next page gets the token too, so it has to be on the same API.
        if let Some(next) = &next
            && !next.starts_with(&format!("{}/", self.api.rest))
        {
            return Err(Error::Response(format!(
                "the next page of {url} is on another server"
            )));
        }
        match self.read(url, status, response)? {
            Value::Array(items) => Ok(Page::Modified { items, etag, next }),
            _ => Err(Error::Response(format!("{url} did not return a list"))),
        }
    }

    /// `error`, and for a `301` of a list of the repository one that says the
    /// repository moved. The redirect is not followed, and its `Location`
    /// names an id only: the new name is asked of GraphQL at the API of the
    /// host, which follows a rename. Without an answer the error has no name.
    pub(super) fn name_move(&mut self, error: Error) -> Error {
        let Error::Http {
            status: 301, url, ..
        } = error
        else {
            return error;
        };
        let query = "query($owner: String!, $repo: String!) {
              rateLimit { cost }
              repository(owner: $owner, name: $repo) { nameWithOwner }
            }";
        let variables = json!({ "owner": self.owner, "repo": self.repo });
        let old = format!("{}/{}", self.owner, self.repo);
        let new = self
            .graphql(query, &variables)
            .ok()
            .and_then(|(data, _)| text(&data["repository"], "nameWithOwner"))
            .filter(|new| !new.eq_ignore_ascii_case(&old));
        let mut message = "the repository was renamed or transferred".to_owned();
        if let Some(new) = new {
            message = format!("{message} to {new}");
        }
        Error::Http {
            status: 301,
            url,
            message,
        }
    }

    /// The state of the issue `blocker`, asked with the `ETag` of `previous`;
    /// `None` when the token cannot read it, or it is no longer there.
    pub(super) fn blocker_state(
        &mut self,
        blocker: &IssueRef,
        previous: Option<BlockerState>,
    ) -> Result<Option<BlockerState>> {
        let repository = if blocker.repo.contains('/') {
            blocker.repo.clone()
        } else {
            format!("{}/{}", self.owner, blocker.repo)
        };
        let url = format!(
            "{}/repos/{repository}/issues/{}",
            self.api.rest, blocker.number
        );
        let etag = previous.as_ref().and_then(|state| state.etag.as_deref());
        let response = self.request(Route::Blockers, &url, etag)?;
        let status = response.status().as_u16();
        match status {
            304 => return Ok(previous),
            // A redirect leads to a transferred issue or a renamed repository:
            // a full resync brings the new link.
            301 | 302 | 307 | 404 | 410 | 451 => return Ok(None),
            _ => {}
        }
        let etag = header(&response, "etag");
        let issue = match self.read(&url, status, response) {
            // A spent quota is a failure of the refresh, not a missing permission.
            Err(error @ Error::Http { status: 403, .. }) if !error.is_outage() => {
                return Ok(None);
            }
            answer => answer?,
        };
        let incomplete = || Error::Response(format!("{url} did not return an issue"));
        Ok(Some(BlockerState {
            state: match issue["state"].as_str().ok_or_else(incomplete)? {
                "open" => State::Open,
                _ => State::Closed,
            },
            state_reason: issue["state_reason"].as_str().map(str::to_owned),
            updated_at: issue["updated_at"]
                .as_str()
                .ok_or_else(incomplete)?
                .to_owned(),
            etag,
        }))
    }

    /// Adds the items of the page `next` and of every page after it.
    pub(super) fn rest_of(
        &mut self,
        route: Route,
        items: &mut Vec<Value>,
        mut next: Option<String>,
    ) -> Result<()> {
        while let Some(page) = next {
            let Page::Modified {
                items: more,
                next: following,
                ..
            } = self.get(route, &page, None)?
            else {
                return Err(Error::Response(format!("{page} answered 304 unasked")));
            };
            items.extend(more);
            next = following;
        }
        Ok(())
    }

    /// Runs a query; returns its data and errors. Without the repository in the
    /// data it fails.
    fn graphql(&mut self, query: &str, variables: &Value) -> Result<(Value, Vec<Value>)> {
        let (data, errors) = self.graphql_answer(query, variables)?;
        if !data["repository"].is_object() {
            return Err(self.graphql_error(&errors));
        }
        Ok((data, errors))
    }

    /// Like [`Client::graphql`], for the query that `query` makes of the fields
    /// of an issue. When the token may not read the Projects, the issues are
    /// read without them, in this query and every later one.
    fn graphql_of_issues(
        &mut self,
        query: impl Fn(&str) -> String,
        variables: &Value,
    ) -> Result<(Value, Vec<Value>)> {
        if self.projects {
            let (data, mut errors) = self.graphql_answer(&query(&issue_fields(true)), variables)?;
            let missing = errors.iter().any(is_project_scope_missing);
            self.project_scope_missing =
                Some(missing || self.project_scope_missing.unwrap_or(false));
            // GitHub may refuse the whole query, and then sends no issues.
            if !errors.iter().any(is_projects_refusal) {
                if !data["repository"].is_object() {
                    return Err(self.graphql_error(&errors));
                }
                // What is left names single items, which the answer leaves out.
                errors.retain(|error| !is_project_forbidden(error));
                return Ok((data, errors));
            }
            self.projects = false;
        }
        self.graphql(&query(&issue_fields(false)), variables)
    }

    /// Runs a query; returns its data, which may be `null`, and errors.
    fn graphql_answer(&mut self, query: &str, variables: &Value) -> Result<(Value, Vec<Value>)> {
        let url = self.api.graphql.clone();
        let request = json!({ "query": query, "variables": variables }).to_string();
        self.may_ask()?;
        let response = self
            .agent
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.token.secret()))
            .header("Content-Type", "application/json")
            .send(request)
            .map_err(|error| transport(&url, &error))?;
        let status = response.status().as_u16();
        self.count(&response);
        let mut answer = self.read(&url, status, response)?;
        let data = answer["data"].take();
        let errors = match answer["errors"].take() {
            Value::Array(errors) => errors,
            _ => Vec::new(),
        };
        self.cost.graphql_points += data["rateLimit"]["cost"].as_u64().unwrap_or(0);
        Ok((data, errors))
    }

    /// A spent quota has the status `200` and says so in the type of its error.
    fn graphql_error(&self, errors: &[Value]) -> Error {
        let messages: Vec<_> = errors
            .iter()
            .filter_map(|error| error["message"].as_str())
            .collect();
        let message = messages.join("; ");
        if errors.iter().any(is_rate_limit) {
            return Error::Http {
                status: 429,
                url: self.api.graphql.clone(),
                message,
            };
        }
        Error::Response(format!("GraphQL: {message}"))
    }

    /// All issues with their links, and the newest `updatedAt` and the
    /// repository at the start.
    pub(super) fn all_issues(&mut self) -> Result<AllIssues> {
        let query = |fields: &str| {
            format!(
                "query($owner: String!, $repo: String!, $after: String) {{
                  rateLimit {{ cost }}
                  repository(owner: $owner, name: $repo) {{
                    {REPOSITORY}
                    {NEWEST}
                    issues(first: 100, after: $after, orderBy: {{field: CREATED_AT, direction: ASC}}) {{
                      nodes {{ {fields} }}
                      pageInfo {{ hasNextPage endCursor }}
                    }}
                  }}
                }}"
            )
        };
        let mut issues = Vec::new();
        let (mut newest, mut info) = (None, None);
        let mut after: Option<String> = None;
        loop {
            let variables = json!({ "owner": self.owner, "repo": self.repo, "after": after });
            let (data, mut errors) = self.graphql_of_issues(query, &variables)?;
            // A token without `Contents: read` cannot read the default branch
            // of a private repository; the issues are complete all the same.
            errors.retain(|error| !is_repository_field(error));
            if !errors.is_empty() {
                return Err(self.graphql_error(&errors));
            }
            let repository = &data["repository"];
            if after.is_none() {
                newest = newest_of(repository);
                info = repository_info(repository);
            }
            for node in nodes(&repository["issues"])? {
                issues.push(self.issue(node)?);
            }
            after = next_cursor(&repository["issues"]);
            if after.is_none() {
                return Ok(AllIssues {
                    issues,
                    newest,
                    repository: info,
                });
            }
        }
    }

    /// The numbers of all issues and pull requests and how many comments each
    /// issue has, with one query per 100 of each. A page that lacks anything is
    /// an error: a number left out of the answer would look like a removed one.
    pub(super) fn listing(&mut self) -> Result<Listing> {
        let mut listing = Listing::default();
        // The lists with a page left, and the cursor before it.
        let mut left: Vec<(&str, Option<String>)> = vec![("issues", None), ("pullRequests", None)];
        while !left.is_empty() {
            let mut parameters = String::new();
            let mut lists = String::new();
            let mut variables = json!({ "owner": self.owner, "repo": self.repo });
            for (name, after) in &left {
                let fields = if *name == "issues" {
                    "comments { totalCount } number"
                } else {
                    "number"
                };
                // Writing to a String cannot fail.
                let _ = write!(parameters, ", ${name}: String");
                let _ = writeln!(
                    lists,
                    "{name}(first: 100, after: ${name}, orderBy: {{field: CREATED_AT, direction: ASC}}) {{
                      nodes {{ {fields} }} pageInfo {{ hasNextPage endCursor }}
                    }}"
                );
                variables[*name] = json!(after);
            }
            let query = format!(
                "query($owner: String!, $repo: String!{parameters}) {{
                  rateLimit {{ cost }}
                  repository(owner: $owner, name: $repo) {{ {lists} }}
                }}"
            );
            let (data, errors) = self.graphql(&query, &variables)?;
            if !errors.is_empty() {
                return Err(self.graphql_error(&errors));
            }
            let mut further = Vec::new();
            for (name, _) in left {
                let incomplete =
                    || Error::Response(format!("GraphQL: the list of the {name} is incomplete"));
                let list = &data["repository"][name];
                for node in nodes(list)? {
                    let number = node["number"].as_u64().ok_or_else(incomplete)?;
                    listing.numbers.insert(number);
                    if name == "issues" {
                        let count = node["comments"]["totalCount"].as_u64();
                        listing
                            .comments
                            .insert(number, count.ok_or_else(incomplete)?);
                    }
                }
                if list["pageInfo"]["hasNextPage"] != false {
                    let cursor = next_cursor(list).ok_or_else(incomplete)?;
                    further.push((name, Some(cursor)));
                }
            }
            left = further;
        }
        Ok(listing)
    }

    /// The items of all comments of the issue `number`, as REST lists them.
    pub(super) fn comments_of(&mut self, number: u64) -> Result<Vec<Value>> {
        let url = self.repository_url(&format!("issues/{number}/comments?per_page=100"));
        let mut items = Vec::new();
        self.rest_of(Route::Comments, &mut items, Some(url))?;
        Ok(items)
    }

    /// Whether GitHub says that the repository no longer has the issue or pull
    /// request `number`: REST answers `410` for a deleted and `301` for a
    /// transferred one. `404` also is the answer for a number GitHub never had,
    /// so it says nothing.
    pub(super) fn is_gone(&mut self, number: u64) -> Result<bool> {
        let url = self.repository_url(&format!("issues/{number}"));
        let response = self.request(Route::Issues, &url, None)?;
        let status = response.status().as_u16();
        match status {
            301 | 410 => Ok(true),
            200 | 404 | 451 => Ok(false),
            _ => match self.read(&url, status, response) {
                // As for a blocker: a missing permission tells nothing, a spent
                // quota is a failure of the refresh.
                Err(error @ Error::Http { status: 403, .. }) if !error.is_outage() => Ok(false),
                answer => answer.map(|_| false),
            },
        }
    }

    /// The issues `numbers`; a number GraphQL does not know is left out.
    pub(super) fn issues(&mut self, numbers: &[u64]) -> Result<Vec<Issue>> {
        let mut issues = Vec::new();
        for batch in numbers.chunks(BATCH) {
            let query = |fields: &str| {
                let mut aliases = String::new();
                for number in batch {
                    // Writing to a String cannot fail.
                    let _ = writeln!(aliases, "i{number}: issue(number: {number}) {{ {fields} }}");
                }
                format!(
                    "query($owner: String!, $repo: String!) {{
                      rateLimit {{ cost }}
                      repository(owner: $owner, name: $repo) {{ {aliases} }}
                    }}"
                )
            };
            let variables = json!({ "owner": self.owner, "repo": self.repo });
            let (data, errors) = self.graphql_of_issues(query, &variables)?;
            if errors.iter().any(|error| error["type"] != "NOT_FOUND") {
                return Err(self.graphql_error(&errors));
            }
            for number in batch {
                let node = &data["repository"][format!("i{number}")];
                if node.is_object() {
                    issues.push(self.issue(node)?);
                }
            }
        }
        Ok(issues)
    }

    fn issue(&mut self, node: &Value) -> Result<Issue> {
        let number = node["number"]
            .as_u64()
            .ok_or_else(|| Error::Response("an issue without a number".to_owned()))?;
        let text = |field: &str| {
            node[field]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::Response(format!("issue {number} has no {field}")))
        };
        let [labels, assignees, sub_issues, blocked_by] = CONNECTIONS;
        let labels = self.connection(Kind::Issue, node, number, labels)?;
        let assignees = self.connection(Kind::Issue, node, number, assignees)?;
        let sub_issues = self.connection(Kind::Issue, node, number, sub_issues)?;
        let blocked_by = self.connection(Kind::Issue, node, number, blocked_by)?;
        let project_items = if self.projects {
            self.connection(Kind::Issue, node, number, PROJECT_ITEMS)?
        } else {
            Vec::new()
        };
        Ok(Issue {
            number,
            title: text("title")?,
            body: text("body")?,
            author: node["author"]["login"].as_str().map(str::to_owned),
            state: if text("state")? == "OPEN" {
                State::Open
            } else {
                State::Closed
            },
            state_reason: node["stateReason"].as_str().map(str::to_ascii_lowercase),
            milestone: node["milestone"]["title"].as_str().map(str::to_owned),
            labels: names(&labels, "name"),
            assignees: names(&assignees, "login"),
            node_id: node["id"].as_str().map(str::to_owned),
            author_details: actor(&node["author"]),
            milestone_details: issue_milestone(&node["milestone"]),
            label_details: labels.iter().filter_map(label).collect(),
            assignee_details: assignees.iter().filter_map(actor).collect(),
            project_items: project_items.iter().filter_map(project_item).collect(),
            created_at: text("createdAt")?,
            updated_at: text("updatedAt")?,
            closed_at: node["closedAt"].as_str().map(str::to_owned),
            parent: self.links(std::slice::from_ref(&node["parent"])).pop(),
            // The store keeps sub-issues of repositories of the same owner only.
            sub_issues: self
                .links(&sub_issues)
                .into_iter()
                .filter(|link| !link.repo.contains('/'))
                .collect(),
            blocked_by: self.links(&blocked_by),
        })
    }

    /// All pull requests with the issues they close, and the newest
    /// `updatedAt` of an issue at the start.
    pub(super) fn all_pull_requests(&mut self) -> Result<AllPullRequests> {
        let query = format!(
            "query($owner: String!, $repo: String!, $after: String) {{
              rateLimit {{ cost }}
              repository(owner: $owner, name: $repo) {{
                {NEWEST}
                pullRequests(first: 100, after: $after, orderBy: {{field: CREATED_AT, direction: ASC}}) {{
                  nodes {{ {} }}
                  pageInfo {{ hasNextPage endCursor }}
                }}
              }}
            }}",
            pull_request_fields()
        );
        let mut pull_requests = Vec::new();
        let mut newest = None;
        let mut after: Option<String> = None;
        loop {
            let variables = json!({ "owner": self.owner, "repo": self.repo, "after": after });
            let (data, errors) = self.graphql(&query, &variables)?;
            if !errors.is_empty() {
                return Err(self.graphql_error(&errors));
            }
            if after.is_none() {
                newest = newest_of(&data["repository"]);
            }
            let connection = &data["repository"]["pullRequests"];
            for node in nodes(connection)? {
                pull_requests.push(self.pull_request(node)?);
            }
            after = next_cursor(connection);
            if after.is_none() {
                return Ok(AllPullRequests {
                    pull_requests,
                    newest,
                });
            }
        }
    }

    /// The pull requests `numbers`; a number that is no pull request is left
    /// out.
    pub(super) fn pull_requests(&mut self, numbers: &[u64]) -> Result<Vec<PullRequest>> {
        let mut pull_requests = Vec::new();
        for batch in numbers.chunks(BATCH) {
            let mut aliases = String::new();
            for number in batch {
                // Writing to a String cannot fail.
                let _ = writeln!(
                    aliases,
                    "p{number}: pullRequest(number: {number}) {{ {} }}",
                    pull_request_fields()
                );
            }
            let query = format!(
                "query($owner: String!, $repo: String!) {{
                  rateLimit {{ cost }}
                  repository(owner: $owner, name: $repo) {{ {aliases} }}
                }}"
            );
            let variables = json!({ "owner": self.owner, "repo": self.repo });
            let (data, errors) = self.graphql(&query, &variables)?;
            if errors.iter().any(|error| error["type"] != "NOT_FOUND") {
                return Err(self.graphql_error(&errors));
            }
            for number in batch {
                let node = &data["repository"][format!("p{number}")];
                if node.is_object() {
                    pull_requests.push(self.pull_request(node)?);
                }
            }
        }
        Ok(pull_requests)
    }

    fn pull_request(&mut self, node: &Value) -> Result<PullRequest> {
        let number = node["number"]
            .as_u64()
            .ok_or_else(|| Error::Response("a pull request without a number".to_owned()))?;
        let text = |field: &str| {
            node[field]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::Response(format!("pull request {number} has no {field}")))
        };
        let [labels, closes] = PULL_REQUEST_CONNECTIONS;
        let labels = self.connection(Kind::PullRequest, node, number, labels)?;
        let closes = self.connection(Kind::PullRequest, node, number, closes)?;
        let mut closes = self.links(&closes);
        closes.sort();
        closes.dedup();
        let mut labels: Vec<Label> = labels.iter().filter_map(label).collect();
        labels.sort_by(|a, b| a.name.cmp(&b.name));
        labels.dedup_by(|a, b| a.name == b.name);
        Ok(PullRequest {
            number,
            node_id: text("id")?,
            title: text("title")?,
            state: match text("state")?.as_str() {
                "OPEN" => PullRequestState::Open,
                "MERGED" => PullRequestState::Merged,
                _ => PullRequestState::Closed,
            },
            is_draft: node["isDraft"] == true,
            head_ref_name: text("headRefName")?,
            base_ref_name: text("baseRefName")?,
            author: node["author"]["login"].as_str().map(str::to_owned),
            author_details: actor(&node["author"]),
            review_decision: node["reviewDecision"].as_str().map(str::to_owned),
            url: text("url")?,
            created_at: text("createdAt")?,
            updated_at: text("updatedAt")?,
            closed_at: node["closedAt"].as_str().map(str::to_owned),
            merged_at: node["mergedAt"].as_str().map(str::to_owned),
            labels,
            closes,
        })
    }

    /// Every node of a connection of the issue or pull request, reading
    /// further pages.
    fn connection(
        &mut self,
        kind: Kind,
        item: &Value,
        number: u64,
        (name, fields): (&str, &str),
    ) -> Result<Vec<Value>> {
        let mut all = nodes(&item[name])?.clone();
        let mut after = next_cursor(&item[name]);
        let field = kind.field();
        while let Some(cursor) = after {
            let query = format!(
                "query($owner: String!, $repo: String!, $number: Int!, $after: String!) {{
                  rateLimit {{ cost }}
                  repository(owner: $owner, name: $repo) {{
                    item: {field}(number: $number) {{
                      page: {name}(first: 100, after: $after) {{
                        nodes {{ {fields} }} pageInfo {{ hasNextPage endCursor }}
                      }}
                    }}
                  }}
                }}"
            );
            let variables = json!({
                "owner": self.owner, "repo": self.repo, "number": number, "after": cursor,
            });
            let (data, mut errors) = self.graphql(&query, &variables)?;
            if name == PROJECT_ITEMS.0 {
                // As on the first page: an item the token cannot read is left out.
                errors.retain(|error| error["type"] != "FORBIDDEN");
            }
            if !errors.is_empty() {
                return Err(self.graphql_error(&errors));
            }
            let page = &data["repository"]["item"]["page"];
            all.extend(nodes(page)?.iter().cloned());
            after = next_cursor(page);
        }
        Ok(all)
    }

    /// The linked issues, named as [`IssueRef::repo`] says.
    fn links(&self, nodes: &[Value]) -> Vec<IssueRef> {
        nodes
            .iter()
            .filter_map(|node| {
                let owner = node["repository"]["owner"]["login"].as_str()?;
                let name = node["repository"]["name"].as_str()?;
                let repo = if owner.eq_ignore_ascii_case(self.owner) {
                    name.to_owned()
                } else {
                    format!("{owner}/{name}")
                };
                Some(IssueRef {
                    repo: repo.to_ascii_lowercase(),
                    number: node["number"].as_u64()?,
                })
            })
            .collect()
    }
}

/// A milestone of the REST list of a repository.
pub(super) fn milestone(item: &Value) -> Result<MilestoneInfo> {
    let incomplete = || Error::Response("an incomplete milestone was listed".to_owned());
    let text = |field: &str| {
        item[field]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(incomplete)
    };
    let number = |field: &str| item[field].as_u64().ok_or_else(incomplete);
    Ok(MilestoneInfo {
        number: number("number")?,
        title: text("title")?,
        description: item["description"].as_str().map(str::to_owned),
        state: match text("state")?.as_str() {
            "open" => State::Open,
            _ => State::Closed,
        },
        due_on: item["due_on"].as_str().map(str::to_owned),
        html_url: text("html_url")?,
        open_issues: number("open_issues")?,
        closed_issues: number("closed_issues")?,
    })
}

/// A label of the REST list of a repository; its `node_id` is the `id` of
/// GraphQL.
pub(super) fn listed_label(item: &Value) -> Result<Label> {
    let field = |name: &str| {
        text(item, name).ok_or_else(|| Error::Response("an incomplete label was listed".to_owned()))
    };
    Ok(Label {
        id: field("node_id")?,
        name: field("name")?,
        color: field("color")?,
        description: text(item, "description"),
    })
}

/// A comment of the REST list of a repository; `None` for one of a pull request.
pub(super) fn comment(item: &Value) -> Result<Option<Comment>> {
    let incomplete = || Error::Response("an incomplete comment was listed".to_owned());
    let text = |field: &str| {
        item[field]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(incomplete)
    };
    // `…/issues/<n>#issuecomment-<id>`, or `…/pull/<n>#…` for a pull request.
    let page = text("html_url")?;
    let mut segments = page.split('#').next().unwrap_or_default().rsplit('/');
    let number = segments.next().and_then(|number| number.parse().ok());
    if segments.next() == Some("pull") {
        return Ok(None);
    }
    Ok(Some(Comment {
        id: item["id"].as_u64().ok_or_else(incomplete)?,
        issue: number.ok_or_else(incomplete)?,
        author: item["user"]["login"].as_str().map(str::to_owned),
        author_association: text("author_association")?,
        created_at: text("created_at")?,
        updated_at: text("updated_at")?,
        body: text("body")?,
    }))
}

fn header(response: &ureq::http::Response<ureq::Body>, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// The fields of an issue, with its Projects when `projects` says so.
fn issue_fields(projects: bool) -> String {
    let mut fields = format!(
        "id number title body state stateReason createdAt updatedAt closedAt
        author {{ {AUTHOR} }} milestone {{ number title description dueOn }}"
    );
    let _ = write!(fields, " parent {{ {LINK} }}");
    for (name, node) in CONNECTIONS
        .into_iter()
        .chain(projects.then_some(PROJECT_ITEMS))
    {
        // GitHub allows 10 assignees; few issues are in more than one Project.
        let size = match name {
            "assignees" => 20,
            "projectItems" => 10,
            _ => 100,
        };
        let _ = write!(
            fields,
            " {name}(first: {size}) {{ nodes {{ {node} }} pageInfo {{ hasNextPage endCursor }} }}"
        );
    }
    fields
}

fn pull_request_fields() -> String {
    let mut fields = format!(
        "id number title state isDraft headRefName baseRefName reviewDecision url
        createdAt updatedAt closedAt mergedAt author {{ {AUTHOR} }}"
    );
    for (name, node) in PULL_REQUEST_CONNECTIONS {
        let _ = write!(
            fields,
            " {name}(first: 100) {{ nodes {{ {node} }} pageInfo {{ hasNextPage endCursor }} }}"
        );
    }
    fields
}

/// What [`NEWEST`] answered.
fn newest_of(repository: &Value) -> Option<String> {
    repository["newest"]["nodes"][0]["updatedAt"]
        .as_str()
        .map(str::to_owned)
}

fn nodes(connection: &Value) -> Result<&Vec<Value>> {
    connection["nodes"]
        .as_array()
        .ok_or_else(|| Error::Response("a list is missing in the GraphQL answer".to_owned()))
}

fn next_cursor(connection: &Value) -> Option<String> {
    let page = &connection["pageInfo"];
    (page["hasNextPage"] == true)
        .then(|| page["endCursor"].as_str().map(str::to_owned))
        .flatten()
}

fn names(nodes: &[Value], field: &str) -> Vec<String> {
    nodes
        .iter()
        .filter_map(|node| node[field].as_str().map(str::to_owned))
        .collect()
}

fn text(node: &Value, field: &str) -> Option<String> {
    node[field].as_str().map(str::to_owned)
}

/// A label node of [`LABEL`]; `None` when it lacks a detail.
fn label(node: &Value) -> Option<Label> {
    Some(Label {
        id: text(node, "id")?,
        name: text(node, "name")?,
        color: text(node, "color")?,
        description: text(node, "description"),
    })
}

/// An actor node of [`AUTHOR`] or [`ASSIGNEE`]; `None` when it lacks a detail.
fn actor(node: &Value) -> Option<Actor> {
    Some(Actor {
        id: text(node, "id")?,
        login: text(node, "login")?,
        name: text(node, "name"),
        is_bot: node["__typename"] == "Bot",
    })
}

/// A milestone node of an issue; `None` without one.
fn issue_milestone(node: &Value) -> Option<IssueMilestone> {
    Some(IssueMilestone {
        number: node["number"].as_u64()?,
        title: text(node, "title")?,
        description: text(node, "description"),
        due_on: text(node, "dueOn"),
    })
}

/// An item node of [`PROJECT_ITEMS`]; `None` for one the token cannot read.
fn project_item(node: &Value) -> Option<ProjectItem> {
    let project = &node["project"];
    Some(ProjectItem {
        owner: text(&project["owner"], "login")?,
        number: project["number"].as_u64()?,
        status: text(&node["fieldValueByName"], "name"),
    })
}

fn is_rate_limit(error: &Value) -> bool {
    error["type"] == "RATE_LIMITED" || error["type"] == "RATE_LIMIT"
}

/// The time the headers of an answer name, when it is a rate-limit answer.
fn wait_of(response: &ureq::http::Response<ureq::Body>) -> Wait {
    Wait::named(
        header(response, "retry-after").as_deref(),
        header(response, "x-ratelimit-remaining").as_deref(),
        header(response, "x-ratelimit-reset").as_deref(),
    )
}

/// Whether a GraphQL error refuses `projectItems` as a whole, not one item: a
/// token without a scope of the query gets `INSUFFICIENT_SCOPES`, one without
/// the permission `FORBIDDEN`. If another field needs the scope, the query
/// without `projectItems` fails too.
fn is_projects_refusal(error: &Value) -> bool {
    error["type"] == "INSUFFICIENT_SCOPES"
        || is_project_forbidden(error)
            && error["path"]
                .as_array()
                .and_then(|path| path.last())
                .is_some_and(|field| field == PROJECT_ITEMS.0)
}

/// Whether a GraphQL error says that the token may not read `projectItems` or
/// an item of it.
fn is_project_forbidden(error: &Value) -> bool {
    error["type"] == "FORBIDDEN"
        && error["path"]
            .as_array()
            .is_some_and(|path| path.iter().any(|field| field == PROJECT_ITEMS.0))
}

/// Whether the token needs another scope for the Projects; for an organization
/// that asks for single sign-on it does not.
fn is_project_scope_missing(error: &Value) -> bool {
    (is_projects_refusal(error) || is_project_forbidden(error))
        && error["extensions"]["saml_failure"] != true
}

/// Whether a GraphQL error is about a field of [`REPOSITORY`] only.
fn is_repository_field(error: &Value) -> bool {
    error["path"][0] == "repository"
        && error["path"][1]
            .as_str()
            .is_some_and(|field| REPOSITORY.split_whitespace().any(|word| word == field))
}

/// The fields of [`REPOSITORY`]; `None` when one other than the default branch
/// is missing.
fn repository_info(node: &Value) -> Option<RepositoryInfo> {
    Some(RepositoryInfo {
        id: text(node, "id")?,
        name: text(node, "name")?,
        name_with_owner: text(node, "nameWithOwner")?,
        url: text(node, "url")?,
        owner_id: text(&node["owner"], "id")?,
        owner_login: text(&node["owner"], "login")?,
        default_branch: text(&node["defaultBranchRef"], "name"),
    })
}

/// The `rel="next"` URL of a `Link` header.
fn next_link(header: &str) -> Option<String> {
    header.split(',').find_map(|link| {
        let (url, parameters) = link.split_once(';')?;
        parameters.contains("rel=\"next\"").then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

/// TLS with the crypto of `ring` that trusts what the system trusts.
#[expect(
    deprecated,
    reason = "ring has no post-quantum key exchange; aws-lc-rs, which has it, needs cmake"
)]
fn tls_config() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build()
}

fn transport(url: &str, error: &ureq::Error) -> Error {
    Error::Transport {
        url: url.to_owned(),
        reason: error.to_string(),
    }
}

fn read_json(url: &str, status: u16, response: ureq::http::Response<ureq::Body>) -> Result<Value> {
    let limited = header(&response, "retry-after").is_some()
        || header(&response, "x-ratelimit-remaining").as_deref() == Some("0");
    let body = response
        .into_body()
        .with_config()
        .limit(BODY_LIMIT)
        .read_to_string()
        .map_err(|error| transport(url, &error))?;
    let json: std::result::Result<Value, _> = serde_json::from_str(&body);
    if status != 200 {
        let mut message = json
            .ok()
            .and_then(|json| json["message"].as_str().map(str::to_owned))
            .unwrap_or_default();
        // The headers are gone after this, so the message has to say it.
        if status == 403 && limited && !names_rate_limit(&message) {
            message.push_str(" (rate limit)");
        }
        return Err(Error::Http {
            status,
            url: url.to_owned(),
            message,
        });
    }
    json.map_err(|error| Error::Response(format!("{url} did not return JSON: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No test can bound from above how long a connection took on a loaded
    /// machine, so the limit itself is checked.
    #[test]
    fn a_connection_has_5_s_to_be_established() {
        let api = Api::for_host("github.com");
        let client = Client::new(api, Token::new("secret-token"), "o", "r", false);

        let timeouts = client.agent.config().timeouts();

        assert_eq!(timeouts.connect, Some(Duration::from_secs(5)));
        assert_eq!(timeouts.resolve, Some(Duration::from_secs(5)));
    }
}
