//! `refresh`, `status` and the queries on the command line.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::process::{Command, ExitCode};

use clap::{Args, Parser, Subcommand, ValueEnum};
use pinax::sync::{Api, Environment, System, Token};
use pinax::{
    Answer, IssueDetail, IssueSummary, IssuesFilter, ListedIssue, Mirror, Outcome, PullRequest,
    PullRequestState, PullRequestStateFilter, PullRequestsFilter, ReadyFilter, RefreshOptions,
    SearchFilter, SearchHit, State, StateFilter, Status, TreeNode,
};
use serde::{Deserialize, Serialize};

use crate::{config, init, mcp};

const COMMANDS: [&str; 13] = [
    "list",
    "ready",
    "blocked",
    "show",
    "tree",
    "milestone",
    "search",
    "prs",
    "refresh",
    "status",
    "mcp",
    "init",
    "config",
];

#[derive(Parser)]
#[command(name = "pinax", about = "Local read mirror of GitHub issues")]
struct Cli {
    #[command(subcommand)]
    command: Verb,
}

#[derive(Subcommand)]
enum Verb {
    /// All issues, the most recently updated first
    List {
        #[arg(long, value_enum, default_value_t)]
        state: ListState,
        /// At most this many, the most recently updated [default: all]
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        #[command(flatten)]
        query: Query,
    },
    /// Open PBIs and Bugs that nothing holds back
    Ready {
        /// Only issues with the label `ready`
        #[arg(long)]
        labeled_ready: bool,
        /// Only issues of this milestone, found as by `milestone`
        #[arg(long, value_name = "TITLE")]
        milestone: Option<String>,
        #[command(flatten)]
        query: Query,
    },
    /// Open issues with an open or unknown blocker
    Blocked(Query),
    /// One issue with body, links and comments
    Show {
        nr: u64,
        #[command(flatten)]
        query: Query,
    },
    /// An issue and its sub-issues
    Tree {
        nr: u64,
        #[command(flatten)]
        query: Query,
    },
    /// One milestone with its issues, or all milestones without a title
    Milestone {
        title: Option<String>,
        #[command(flatten)]
        query: Query,
    },
    /// Issues whose title, body or comments match the words, the best first
    Search {
        /// FTS5 query syntax: words, "phrases", OR, NOT, prefixes word*
        #[arg(required = true, value_name = "TERMS")]
        terms: Vec<String>,
        #[arg(long, value_enum, default_value_t)]
        state: ListState,
        /// At most this many, the best
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: usize,
        #[command(flatten)]
        query: Query,
    },
    /// Pull requests, the most recently updated first
    Prs {
        #[arg(long, value_enum, default_value_t)]
        state: PrState,
        /// At most this many, the most recently updated [default: all]
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        #[command(flatten)]
        query: Query,
    },
    /// Bring the copy up to date now
    Refresh {
        /// Read all issues again
        #[arg(long)]
        full: bool,
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        account: Account,
    },
    /// Store path, age, last full resync and last quota cost
    Status(Target),
    /// Serve the queries over MCP on stdio until stdin closes
    Mcp {
        /// Default: the git remote `origin` of the current directory
        #[arg(long, value_name = "[HOST/]OWNER/REPO", value_parser = Repository::parse)]
        repo: Option<Repository>,
        #[command(flatten)]
        account: Account,
    },
    /// Set up pinax for a repository: first sync, gh wrapper, MCP server
    Init {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        account: Account,
        /// Install the gh wrapper without asking
        #[arg(long)]
        wrapper: bool,
        /// Register the MCP server without asking
        #[arg(long)]
        mcp: bool,
        /// Register the MCP server for the user, not for this project
        #[arg(short, long)]
        global: bool,
        /// Register only with these harnesses [default: all found]
        #[arg(long, value_enum, value_delimiter = ',', value_name = "NAME")]
        harness: Vec<init::Harness>,
    },
    /// Read and change the configuration file
    Config {
        #[command(subcommand)]
        action: config::Action,
    },
}

/// Which issues `list` shows by their state, on the command line and over MCP.
#[derive(Clone, Copy, Default, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ListState {
    #[default]
    Open,
    Closed,
    All,
}

impl From<ListState> for StateFilter {
    fn from(state: ListState) -> Self {
        match state {
            ListState::Open => Self::Open,
            ListState::Closed => Self::Closed,
            ListState::All => Self::All,
        }
    }
}

/// Which pull requests `prs` shows by their state, on the command line and
/// over MCP.
#[derive(Clone, Copy, Default, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PrState {
    #[default]
    Open,
    Closed,
    Merged,
    All,
}

impl From<PrState> for PullRequestStateFilter {
    fn from(state: PrState) -> Self {
        match state {
            PrState::Open => Self::Open,
            PrState::Closed => Self::Closed,
            PrState::Merged => Self::Merged,
            PrState::All => Self::All,
        }
    }
}

#[derive(Args)]
struct Target {
    /// Default: the git remote `origin` of the current directory
    #[arg(long, value_name = "[HOST/]OWNER/REPO", value_parser = Repository::parse)]
    repo: Option<Repository>,
    /// Print one JSON object
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Account {
    /// The `gh` account to use
    #[arg(long, value_name = "NAME")]
    account: Option<String>,
}

#[derive(Args)]
struct Query {
    #[command(flatten)]
    target: Target,
    #[command(flatten)]
    account: Account,
    /// Refresh first when the copy is older, in seconds [default: `max-age`
    /// of the configuration file, else 30]
    #[arg(long, value_name = "S")]
    max_age: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Repository {
    host: String,
    owner: String,
    name: String,
}

impl Repository {
    /// `[host/]owner/repo`; the host is github.com when it is left out.
    fn parse(text: &str) -> Result<Self, String> {
        let parts: Vec<&str> = text.split('/').collect();
        let (host, owner, name) = match *parts.as_slice() {
            [owner, name] => ("github.com", owner, name),
            [host, owner, name] => (host, owner, name),
            _ => return Err("expected [host/]owner/repo".to_owned()),
        };
        let valid = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if ![host, owner, name].into_iter().all(valid) {
            return Err("expected [host/]owner/repo".to_owned());
        }
        Ok(Self {
            host: host.to_owned(),
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// The repository of a remote URL, as git writes it for a server.
    fn of_remote(url: &str) -> Option<Self> {
        let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
            let (authority, path) = rest.split_once('/')?;
            let host = authority.rsplit('@').next()?;
            match scheme {
                "https" | "http" => (host, path),
                // The port of SSH is not the port of the API.
                "ssh" | "git" | "git+ssh" => (host.split(':').next()?, path),
                _ => return None,
            }
        } else {
            // `[user@]host:path`; a single letter is a Windows drive.
            let (authority, path) = url.split_once(':')?;
            if authority.len() < 2 || authority.contains(['/', '\\']) {
                return None;
            }
            (authority.rsplit('@').next()?, path)
        };
        // GitHub serves SSH on port 443 under a host of its own.
        let host = if host.eq_ignore_ascii_case("ssh.github.com") {
            "github.com"
        } else {
            host
        };
        let path = path.trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        // Without this, `host/owner` would read as `owner/repo`.
        path.split_once('/')?;
        Self::parse(&format!("{host}/{path}")).ok()
    }

    /// The repository of `origin` in the current directory. The URL is never
    /// printed: it may hold a token.
    pub(crate) fn of_origin() -> Result<Self, &'static str> {
        let output = Command::new("git")
            .args(["remote", "get-url", "origin"])
            .output()
            .map_err(|_| "cannot run git: name the repository with --repo")?;
        if !output.status.success() {
            return Err("no git remote origin here: name the repository with --repo");
        }
        Self::of_remote(String::from_utf8_lossy(&output.stdout).trim())
            .ok_or("origin names no owner/repo: name the repository with --repo")
    }
}

#[cfg(test)]
impl std::str::FromStr for Repository {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        Self::parse(text)
    }
}

/// `host/owner/repo`.
impl std::fmt::Display for Repository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}/{}", self.host, self.owner, self.name)
    }
}

/// Why a command fails.
pub(crate) enum Failure {
    /// The command line does not say what to do: exit 2.
    Usage(String),
    /// Exit 1.
    Error(String),
}

impl From<pinax::Error> for Failure {
    fn from(error: pinax::Error) -> Self {
        Self::Error(error.to_string())
    }
}

/// [`System`], in a debug build with a fake server for the tests.
pub(crate) struct Process;

impl Environment for Process {
    fn var(&self, name: &str) -> Option<String> {
        System.var(name)
    }

    fn gh_token(&self, host: &str, user: Option<&str>) -> Result<Token, String> {
        System.gh_token(host, user)
    }

    fn config_file(&self) -> Option<std::path::PathBuf> {
        System.config_file()
    }

    fn api(&self, host: &str) -> Api {
        #[cfg(debug_assertions)]
        if let Some(api) = System.var("PINAX_TEST_API").and_then(|url| test_api(&url)) {
            return api;
        }
        System.api(host)
    }
}

/// Only a port of this machine: a token must not leave it for another server.
#[cfg(debug_assertions)]
fn test_api(url: &str) -> Option<Api> {
    url.strip_prefix("http://127.0.0.1:")?.parse::<u16>().ok()?;
    Some(Api {
        rest: url.to_owned(),
        graphql: format!("{url}/graphql"),
    })
}

pub(crate) fn is_command(argument: &OsStr) -> bool {
    COMMANDS.iter().any(|command| argument == *command)
}

/// Runs one of [`COMMANDS`]; `args` are without the program name.
pub(crate) fn run(args: &[OsString]) -> ExitCode {
    let program = OsString::from("pinax");
    let cli = match Cli::try_parse_from(std::iter::once(&program).chain(args)) {
        Ok(cli) => cli,
        Err(error) => {
            // `--help` is an "error" with exit code 0.
            let _ = error.print();
            return ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2));
        }
    };
    match answer(cli.command) {
        Ok(text) => crate::print(Ok(text)),
        Err(Failure::Usage(reason)) => {
            eprintln!("pinax: {reason}");
            ExitCode::from(2)
        }
        Err(Failure::Error(reason)) => {
            eprintln!("pinax: {reason}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn open(repository: Option<&Repository>) -> Result<Mirror, Failure> {
    let repository = match repository {
        Some(repository) => repository.clone(),
        None => Repository::of_origin().map_err(|reason| Failure::Usage(reason.to_owned()))?,
    };
    Ok(Mirror::open(
        &repository.host,
        &repository.owner,
        &repository.name,
    )?)
}

pub(crate) fn refresh(
    mirror: &mut Mirror,
    options: &RefreshOptions,
) -> Result<pinax::Refresh, Failure> {
    mirror
        .refresh_in(&Process, options)
        .map_err(|error| Failure::Error(error.to_string()))
}

/// The store, refreshed first when it is older than `--max-age`.
pub(crate) fn current(
    mut mirror: Mirror,
    account: Option<String>,
    max_age: Option<u64>,
) -> Result<Mirror, Failure> {
    mirror
        .refresh_by_age_in(&Process, account, max_age)
        .map_err(|error| Failure::Error(error.to_string()))?;
    Ok(mirror)
}

/// The store of a query, up to date.
fn of(query: &Query) -> Result<Mirror, Failure> {
    let mirror = open(query.target.repo.as_ref())?;
    current(mirror, query.account.account.clone(), query.max_age)
}

/// `ready` with its two filters; an unknown milestone is an error.
fn ready(query: &Query, labeled_ready: bool, milestone: Option<String>) -> Result<String, Failure> {
    let mirror = of(query)?;
    if let Some(title) = &milestone {
        found(mirror.milestone(title)?, || {
            format!("no milestone {title:?}")
        })?;
    }
    let filter = ReadyFilter {
        ready_label: labeled_ready,
        milestone,
    };
    let answer = mirror.ready(&filter)?;
    render(query.target.json, &answer, || summaries(&answer.result))
}

/// `milestone <title>`: its fields, then its issues.
fn milestone(query: &Query, title: &str) -> Result<String, Failure> {
    let answer = found(of(query)?.milestone(title)?, || {
        format!("no milestone {title:?}")
    })?;
    render(query.target.json, &answer, || {
        let milestone = &answer.result;
        let mut text = String::new();
        line(&mut text, &milestone.title);
        let number = |value: Option<u64>| value.map(|value| value.to_string());
        for (name, value) in [
            ("number", number(milestone.number)),
            (
                "state",
                milestone
                    .state
                    .map(|state| state_name(Some(state)).to_owned()),
            ),
            ("due", milestone.due_on.clone()),
            ("url", milestone.html_url.clone()),
            ("open", number(milestone.open_issues)),
            ("closed", number(milestone.closed_issues)),
            ("description", milestone.description.clone()),
        ] {
            if let Some(value) = value {
                line(&mut text, &format!("{name}: {value}"));
            }
        }
        text + &summaries(&milestone.issues)
    })
}

/// `milestone` without a title.
fn milestones(query: &Query) -> Result<String, Failure> {
    let answer = of(query)?.milestones()?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for milestone in &answer.result {
            line(
                &mut text,
                &format!(
                    "{}  {}  {}  (open {}, closed {})",
                    milestone.number,
                    state_name(Some(milestone.state)),
                    milestone.title,
                    milestone.open_issues,
                    milestone.closed_issues
                ),
            );
        }
        text
    })
}

/// `list` with its state and limit.
fn list(query: &Query, state: ListState, limit: Option<usize>) -> Result<String, Failure> {
    let filter = IssuesFilter {
        state: state.into(),
        limit,
    };
    let answer = of(query)?.issues(&filter)?;
    render(query.target.json, &answer, || listed(&answer.result))
}

/// The answer of `prs` and of the MCP tool.
pub(crate) fn prs(
    mirror: &Mirror,
    state: PrState,
    limit: Option<usize>,
) -> Result<Answer<Vec<PullRequest>>, Failure> {
    let filter = PullRequestsFilter {
        state: state.into(),
        limit,
    };
    Ok(mirror.pull_requests(&filter)?)
}

/// `prs`: one line per pull request.
fn prs_command(query: &Query, state: PrState, limit: Option<usize>) -> Result<String, Failure> {
    let answer = prs(&of(query)?, state, limit)?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for pull_request in &answer.result {
            let name = match pull_request.state {
                PullRequestState::Open if pull_request.is_draft => "draft",
                PullRequestState::Open => "open",
                PullRequestState::Closed => "closed",
                PullRequestState::Merged => "merged",
            };
            line(
                &mut text,
                &format!(
                    "#{}  {name}  {}  ({})",
                    pull_request.number, pull_request.title, pull_request.head_ref_name
                ),
            );
        }
        text
    })
}

/// The answer of `search` and of the MCP tool; an invalid query is a usage error.
pub(crate) fn search(
    mirror: &Mirror,
    terms: &str,
    state: ListState,
    limit: usize,
) -> Result<Answer<Vec<SearchHit>>, Failure> {
    let filter = SearchFilter {
        state: state.into(),
        limit: Some(limit),
    };
    mirror.search(terms, &filter).map_err(|error| match error {
        pinax::Error::InvalidQuery(_) => Failure::Usage(error.to_string()),
        error => error.into(),
    })
}

/// `search`: one line per issue with its snippet below.
fn search_command(
    query: &Query,
    terms: &[String],
    state: ListState,
    limit: usize,
) -> Result<String, Failure> {
    let answer = search(&of(query)?, &terms.join(" "), state, limit)?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for hit in &answer.result {
            summary(&mut text, hit.number, hit.state, &hit.title);
            line(&mut text, &format!("    {}", hit.snippet));
        }
        text
    })
}

/// `blocked`, each issue with what blocks it.
fn blocked(query: &Query) -> Result<String, Failure> {
    let answer = of(query)?.blocked()?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for blocked in &answer.result {
            let blockers: Vec<String> = blocked
                .blockers
                .iter()
                .map(|blocker| format!("{} ({})", blocker.issue, state_name(blocker.state)))
                .collect();
            line(
                &mut text,
                &format!(
                    "#{}  {}  <- {}",
                    blocked.issue.number,
                    blocked.issue.title,
                    blockers.join(", ")
                ),
            );
        }
        text
    })
}

/// The text a command prints.
fn answer(command: Verb) -> Result<String, Failure> {
    match command {
        Verb::List {
            state,
            limit,
            query,
        } => list(&query, state, limit),
        Verb::Ready {
            labeled_ready,
            milestone,
            query,
        } => ready(&query, labeled_ready, milestone),
        Verb::Blocked(query) => blocked(&query),
        Verb::Show { nr, query } => {
            let answer = found(of(&query)?.show(nr)?, || format!("no issue #{nr}"))?;
            render(query.target.json, &answer, || detail(&answer.result))
        }
        Verb::Tree { nr, query } => {
            let answer = found(of(&query)?.tree(nr)?, || format!("no issue #{nr}"))?;
            render(query.target.json, &answer, || {
                let mut text = String::new();
                node(&mut text, &answer.result, 0);
                text
            })
        }
        Verb::Milestone { title, query } => match title {
            Some(title) => milestone(&query, &title),
            None => milestones(&query),
        },
        Verb::Search {
            terms,
            state,
            limit,
            query,
        } => search_command(&query, &terms, state, limit),
        Verb::Prs {
            state,
            limit,
            query,
        } => prs_command(&query, state, limit),
        Verb::Refresh {
            full,
            target,
            account,
        } => {
            let options = RefreshOptions {
                account: account.account,
                full,
                force: true,
                ..RefreshOptions::default()
            };
            let done = refresh(&mut open(target.repo.as_ref())?, &options)?;
            let done = Refreshed::from(done);
            render(target.json, &done, || done.summary() + "\n")
        }
        Verb::Status(target) => {
            let status = open(target.repo.as_ref())?.status()?;
            render(target.json, &status, || status_table(&status))
        }
        Verb::Mcp { repo, account } => {
            mcp::serve(repo, account.account)?;
            Ok(String::new())
        }
        Verb::Init {
            target,
            account,
            wrapper,
            mcp,
            global,
            harness,
        } => {
            let options = init::Options {
                repository: match target.repo {
                    Some(repository) => repository,
                    None => Repository::of_origin()
                        .map_err(|reason| Failure::Usage(reason.to_owned()))?,
                },
                account: account.account,
                wrapper,
                mcp,
                global,
                harnesses: harness,
                json: target.json,
            };
            let done = init::run(&options)?;
            render(target.json, &done, || done.to_string())
        }
        Verb::Config { action } => config::run(action),
    }
}

/// What `refresh --json` prints.
#[derive(Serialize)]
pub(crate) struct Refreshed {
    outcome: &'static str,
    rest_calls: u64,
    graphql_points: u64,
}

impl Refreshed {
    pub(crate) fn summary(&self) -> String {
        format!(
            "{}: REST calls {}, GraphQL points {}",
            self.outcome, self.rest_calls, self.graphql_points
        )
    }
}

impl From<pinax::Refresh> for Refreshed {
    fn from(done: pinax::Refresh) -> Self {
        Self {
            outcome: match done.outcome {
                Outcome::Skipped => "skipped",
                Outcome::Incremental => "incremental",
                Outcome::Full => "full",
            },
            rest_calls: done.cost.rest_calls,
            graphql_points: done.cost.graphql_points,
        }
    }
}

/// An answer without a result is an error.
pub(crate) fn found<T>(
    answer: Answer<Option<T>>,
    missing: impl FnOnce() -> String,
) -> Result<Answer<T>, Failure> {
    match answer.result {
        Some(result) => Ok(Answer {
            as_of: answer.as_of,
            result,
        }),
        None => Err(Failure::Error(missing())),
    }
}

pub(crate) fn render(
    json: bool,
    value: &impl Serialize,
    table: impl FnOnce() -> String,
) -> Result<String, Failure> {
    if json {
        serde_json::to_string(value)
            .map(|json| json + "\n")
            .map_err(|error| Failure::Error(error.to_string()))
    } else {
        Ok(table())
    }
}

/// Appends one line. Text from GitHub must not steer the terminal.
pub(crate) fn line(text: &mut String, content: &str) {
    text.extend(
        content
            .chars()
            .map(|c| if c.is_control() && c != '\t' { ' ' } else { c }),
    );
    text.push('\n');
}

fn state_name(state: Option<State>) -> &'static str {
    match state {
        Some(State::Open) => "open",
        Some(State::Closed) => "closed",
        None => "unknown",
    }
}

fn summaries(issues: &[IssueSummary]) -> String {
    let mut text = String::new();
    for issue in issues {
        summary(&mut text, issue.number, issue.state, &issue.title);
        if !issue.pull_requests.is_empty() {
            line(&mut text, &format!("    {}", closing(&issue.pull_requests)));
        }
    }
    text
}

/// `closed by: #12 (draft), #14`.
fn closing(pull_requests: &[pinax::ClosingPullRequest]) -> String {
    let names: Vec<String> = pull_requests
        .iter()
        .map(|pull_request| {
            let draft = if pull_request.is_draft {
                " (draft)"
            } else {
                ""
            };
            format!("#{}{draft}", pull_request.number)
        })
        .collect();
    format!("closed by: {}", names.join(", "))
}

fn listed(issues: &[ListedIssue]) -> String {
    let mut text = String::new();
    for issue in issues {
        summary(&mut text, issue.number, issue.state, &issue.title);
    }
    text
}

/// The line of one issue in a list.
fn summary(text: &mut String, number: u64, state: State, title: &str) {
    line(
        text,
        &format!("#{number}  {}  {title}", state_name(Some(state))),
    );
}

fn node(text: &mut String, tree: &TreeNode, depth: usize) {
    let mut row = format!(
        "{}{}  {}",
        "  ".repeat(depth),
        tree.issue,
        state_name(tree.state)
    );
    if let Some(title) = &tree.title {
        // Writing to a String cannot fail.
        let _ = write!(row, "  {title}");
    }
    line(text, &row);
    for child in &tree.sub_issues {
        node(text, child, depth + 1);
    }
}

fn detail(detail: &IssueDetail) -> String {
    let issue = &detail.issue;
    let or_none = |value: Option<&str>| value.unwrap_or("-").to_owned();
    let list = |values: &[String]| {
        if values.is_empty() {
            "-".to_owned()
        } else {
            values.join(", ")
        }
    };
    let links = |links: &[pinax::IssueRef]| {
        list(
            &links
                .iter()
                .map(|link| format!("{}#{}", link.repo, link.number))
                .collect::<Vec<_>>(),
        )
    };
    let mut text = String::new();
    for row in [
        format!("#{}  {}", issue.number, issue.title),
        format!("state: {}", state_name(Some(issue.state))),
        format!("labels: {}", list(&issue.labels)),
        format!("milestone: {}", or_none(issue.milestone.as_deref())),
        format!("assignees: {}", list(&issue.assignees)),
        format!("author: {}", or_none(issue.author.as_deref())),
        format!("created: {}", issue.created_at),
        format!("updated: {}", issue.updated_at),
        format!("closed: {}", or_none(issue.closed_at.as_deref())),
        format!("parent: {}", links(issue.parent.as_slice())),
        format!("sub-issues: {}", links(&issue.sub_issues)),
        format!("blocked by: {}", links(&issue.blocked_by)),
        format!(
            "pull requests: {}",
            list(
                &detail
                    .pull_requests
                    .iter()
                    .map(|pull_request| format!(
                        "#{} {}{}",
                        pull_request.number,
                        pull_request.head_ref_name,
                        if pull_request.is_draft {
                            " (draft)"
                        } else {
                            ""
                        }
                    ))
                    .collect::<Vec<_>>()
            )
        ),
        String::new(),
    ] {
        line(&mut text, &row);
    }
    for row in issue.body.lines() {
        line(&mut text, row);
    }
    for comment in &detail.comments {
        line(&mut text, "");
        line(
            &mut text,
            &format!(
                "--- {} at {}",
                or_none(comment.author.as_deref()),
                comment.created_at
            ),
        );
        for row in comment.body.lines() {
            line(&mut text, row);
        }
    }
    text
}

fn status_table(status: &Status) -> String {
    let never = || "never".to_owned();
    let mut text = String::new();
    for row in [
        format!("repository: {}", status.repository),
        format!("store: {}", status.store.display()),
        format!(
            "age: {}",
            status
                .age_seconds
                .map_or_else(never, |age| format!("{age} s"))
        ),
        format!(
            "last full resync: {}",
            status.last_full_resync.clone().unwrap_or_else(never)
        ),
        format!(
            "last quota cost: {}",
            status.last_cost.as_ref().map_or_else(
                || "-".to_owned(),
                |cost| format!(
                    "REST calls {}, GraphQL points {} at {}",
                    cost.rest_calls, cost.graphql_points, cost.time
                )
            )
        ),
    ] {
        line(&mut text, &row);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_url_names_host_owner_and_repository() {
        for (url, expected) in [
            ("https://github.com/o/r.git", "github.com/o/r"),
            ("https://user:secret@github.com/o/r", "github.com/o/r"),
            ("git@github.com:o/r.git", "github.com/o/r"),
            ("ssh://git@ssh.github.com:443/o/r.git", "github.com/o/r"),
            ("ssh://git@ghe.example.com:22/o/r/", "ghe.example.com/o/r"),
        ] {
            assert_eq!(
                Repository::of_remote(url),
                Repository::parse(expected).ok(),
                "{url}"
            );
        }
    }

    #[test]
    fn a_remote_that_is_no_server_repository_names_none() {
        for url in [
            "/srv/git/r.git",
            "../r",
            "C:\\repos\\r",
            "file:///srv/o/r",
            "https://github.com/o",
            "git@github.com:group/sub/r.git",
            "",
        ] {
            assert_eq!(Repository::of_remote(url), None, "{url}");
        }
    }

    #[test]
    fn the_test_server_has_to_be_on_this_machine() {
        assert!(test_api("http://127.0.0.1:8080").is_some());
        for url in [
            "http://127.0.0.1:80@example.com",
            "http://127.0.0.1.example.com:80",
            "https://example.com",
        ] {
            assert_eq!(test_api(url), None, "{url}");
        }
    }
}
