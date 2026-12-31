//! The command line: every command and its help, `gh` for the help only.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use clap::{Args, CommandFactory as _, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use pinax::sync::{
    Api, Environment, FULL_RESYNC_AFTER, FULL_RESYNC_LATEST, System, Token,
    configured_project_status,
};
use pinax::{
    Across, Answer, BlockedIn, Failed, Graph, GraphFilter, InRepo, Interface, IssueDetail,
    IssueSummary, IssuesFilter, ListedIssue, MilestoneAcross, MilestoneInfo, Mirror, Outcome,
    PullRequest, PullRequestState, PullRequestStateFilter, PullRequestsFilter, ReadyFilter,
    ReadyOrder, RefreshOptions, Removal, SearchFilter, SearchHit, State, StateFilter, Status,
    TreeNode, blocked_across, issues_across, milestone_across, milestones_across,
    pull_requests_across, query_of_words, ready_across, report, search_across,
    search_across_unmarked, wrapper,
};
use serde::{Deserialize, Serialize};

use crate::{config, init, mcp, since};

// clap is built without color, and without wrapping the help is the same text
// on every system.
#[derive(Parser)]
#[command(
    name = "pinax",
    about = "Local read mirror of GitHub issues",
    override_usage = "pinax <COMMAND>\n       pinax --version",
    term_width = 0,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    /// Print the version
    #[arg(short = 'V', long)]
    version: bool,
    #[command(subcommand)]
    command: Option<Verb>,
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
        /// Only issues with this Project Status, in any case and any Project
        #[arg(long, value_name = "NAME")]
        status: Option<String>,
        #[command(flatten)]
        narrow: Narrow,
        #[command(flatten)]
        scope: Scope,
        #[command(flatten)]
        query: Query,
    },
    /// Open PBIs and Bugs that nothing holds back
    #[command(
        after_help = "`ready-kinds` and `hold-labels` of the configuration file change what counts"
    )]
    Ready {
        #[command(flatten)]
        options: ReadyOptions,
        #[command(flatten)]
        scope: Scope,
        #[command(flatten)]
        query: Query,
    },
    /// Open issues with an open or unknown blocker
    Blocked {
        #[command(flatten)]
        scope: Scope,
        #[command(flatten)]
        query: Query,
    },
    /// One issue with body, links and comments
    Show {
        /// The number of the issue
        nr: u64,
        #[command(flatten)]
        query: Query,
    },
    /// An issue and its sub-issues
    Tree {
        /// The number of the issue
        nr: u64,
        #[command(flatten)]
        query: Query,
    },
    /// Which open issue blocks which, as a Mermaid flowchart
    Graph(GraphOptions),
    /// One milestone with its issues, or all milestones without a title
    Milestone {
        /// The title, `M<n>` or the version of the milestone
        title: Option<String>,
        /// Which milestones the list without a title holds, by their state
        #[arg(long, value_enum, default_value_t = ListState::All, conflicts_with = "title")]
        state: ListState,
        #[command(flatten)]
        scope: Scope,
        #[command(flatten)]
        query: Query,
    },
    /// Issues whose title, body or comments match the words, the best first;
    /// with --owner the most recently updated first
    Search {
        /// Plain words, all of which must occur
        #[arg(required = true, value_name = "TERMS")]
        terms: Vec<String>,
        /// Read the terms as FTS5 query syntax: "phrases", OR, NOT, prefixes word*
        #[arg(long)]
        fts: bool,
        #[arg(long, value_enum, default_value_t)]
        state: ListState,
        /// At most this many, the best; with --owner the most recently updated
        /// of the best of each repository
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: usize,
        #[command(flatten)]
        scope: Scope,
        #[command(flatten)]
        query: Query,
    },
    /// One pull request with the issues it closes
    Pr {
        /// The number of the pull request
        nr: u64,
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
        narrow: PrNarrow,
        #[command(flatten)]
        scope: Scope,
        #[command(flatten)]
        query: Query,
    },
    /// Bring the copy up to date now
    Refresh {
        /// Read all issues again
        #[arg(long)]
        full: bool,
        /// Create the copies of github.com that 5 or more calls of one day lacked
        #[arg(long, conflicts_with_all = ["repo", "full"])]
        missing: bool,
        /// With --missing: the day of the calls in UTC [default: today]
        #[arg(long, value_name = "YYYY-MM-DD")]
        day: Option<String>,
        /// Every copy of this owner instead of one
        #[arg(
            long,
            value_name = "[HOST/]OWNER",
            value_parser = Owner::parse,
            conflicts_with_all = ["repo", "missing", "full"]
        )]
        owner: Option<Owner>,
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        account: Account,
    },
    /// Store path, age, last full resync, last quota cost and rate-limit wait
    Status {
        #[command(flatten)]
        target: Target,
        /// Every copy of this owner instead of one, without a request to GitHub
        #[arg(
            long,
            value_name = "[HOST/]OWNER",
            value_parser = Owner::parse,
            conflicts_with = "repo"
        )]
        owner: Option<Owner>,
    },
    /// Delete the copy of a repository
    Remove {
        /// The repository; never taken from the current directory
        #[arg(long, value_name = "[HOST/]OWNER/REPO", value_parser = Repository::parse)]
        repo: Repository,
    },
    /// Serve the queries over MCP on stdio until stdin closes
    Mcp {
        /// Default: the git remote `origin` of the current directory; without
        /// one, each tool call names its `repo` or `owner`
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
    /// Run `gh` through the wrapper
    #[command(disable_help_flag = true)]
    Gh {
        /// Everything after `pinax gh` goes to `gh` unchanged
        #[arg(
            value_name = "GH_ARGUMENT",
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        args: Vec<OsString>,
    },
    /// Who uses the quota on one UTC day
    Report {
        /// The day in UTC [default: today]
        #[arg(long, value_name = "YYYY-MM-DD")]
        day: Option<String>,
        /// Print one JSON object
        #[arg(long, overrides_with = "json")]
        json: bool,
    },
    /// Place a gh wrapper
    SetupWrapper(WrapperDirectory),
    /// Delete the wrapper
    RemoveWrapper(WrapperDirectory),
    /// Say whether the wrapper is in use
    WrapperStatus(WrapperDirectory),
    /// Print the completion script of a shell
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
}

/// What narrows and orders `ready`.
#[derive(Args)]
struct ReadyOptions {
    /// Only issues with the label `ready`
    #[arg(long)]
    labeled_ready: bool,
    /// Only issues without an assignee
    #[arg(long)]
    unassigned: bool,
    /// Only issues of this milestone, found as by `milestone`
    #[arg(long, value_name = "TITLE")]
    milestone: Option<String>,
    /// The order: by number, or what most open issues wait for first
    #[arg(long, value_enum, default_value_t)]
    sort: ReadySort,
}

/// What `graph` draws and reads; it has no `--json`.
#[derive(Args)]
struct GraphOptions {
    /// Only what blocks the issues of this milestone, taken as by `ready`
    #[arg(long, value_name = "TITLE")]
    milestone: Option<String>,
    /// Only what blocks the issues below this one
    #[arg(long, value_name = "NR")]
    parent: Option<u64>,
    /// Default: the git remote `origin` of the current directory
    #[arg(long, value_name = "[HOST/]OWNER/REPO", value_parser = Repository::parse)]
    repo: Option<Repository>,
    #[command(flatten)]
    account: Account,
    /// Refresh first when the copy is older, in seconds [default: `max-age`
    /// of the configuration file, else 30]
    #[arg(long, value_name = "S")]
    max_age: Option<u64>,
}

/// The filters of `list` beside its state, Status and limit.
#[derive(Args)]
struct Narrow {
    /// Only issues with this label, in any case; repeat for all of several
    #[arg(long = "label", value_name = "NAME")]
    labels: Vec<String>,
    /// Only issues that have this milestone, found as by `milestone`
    #[arg(long, value_name = "TITLE")]
    milestone: Option<String>,
    /// Only issues assigned to this login, in any case
    #[arg(long, value_name = "LOGIN")]
    assignee: Option<String>,
    /// Only the direct sub-issues of this issue
    #[arg(long, value_name = "NR", conflicts_with = "owner")]
    parent: Option<u64>,
    /// Only issues updated since: <n>m, <n>h, <n>d ago, YYYY-MM-DD or RFC 3339
    #[arg(long, value_name = "TIME", value_parser = since::parse)]
    updated_since: Option<SystemTime>,
}

/// The filters of `prs` beside its state and limit.
#[derive(Args)]
struct PrNarrow {
    /// Only pull requests with this label, in any case; repeat for all of
    /// several
    #[arg(long = "label", value_name = "NAME")]
    labels: Vec<String>,
    /// Only pull requests that merge into this branch
    #[arg(long, value_name = "BRANCH")]
    base: Option<String>,
    /// Only pull requests of this branch
    #[arg(long, value_name = "BRANCH")]
    head: Option<String>,
    /// Only pull requests of this login, in any case
    #[arg(long, value_name = "LOGIN")]
    author: Option<String>,
    /// Only drafts; with --draft=false only the others
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    draft: Option<bool>,
    /// Only pull requests that close this issue
    #[arg(long, value_name = "NR", conflicts_with = "owner")]
    closes: Option<u64>,
}

impl PrNarrow {
    fn filter(self, state: PrState, limit: Option<usize>) -> PullRequestsFilter {
        PullRequestsFilter {
            state: state.into(),
            labels: self.labels,
            base: self.base,
            head: self.head,
            author: self.author,
            draft: self.draft,
            closes: self.closes,
            limit,
        }
    }
}

#[derive(Args)]
struct WrapperDirectory {
    /// The directory of the wrapper
    #[arg(long, value_name = "DIR", allow_hyphen_values = true)]
    dir: Option<OsString>,
}

/// Which issues `list` and which milestones `milestone` show by their state,
/// on the command line and over MCP.
#[derive(Clone, Copy, Default, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ListState {
    #[default]
    Open,
    Closed,
    All,
}

impl ListState {
    fn holds(self, state: State) -> bool {
        match self {
            Self::Open => state == State::Open,
            Self::Closed => state == State::Closed,
            Self::All => true,
        }
    }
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

/// The order of `ready`, on the command line and over MCP.
#[derive(Clone, Copy, Default, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ReadySort {
    #[default]
    Number,
    Unblocks,
}

impl From<ReadySort> for ReadyOrder {
    fn from(sort: ReadySort) -> Self {
        match sort {
            ReadySort::Number => Self::Number,
            ReadySort::Unblocks => Self::Unblocks,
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

/// For the queries that can answer over all repositories of an owner.
#[derive(Args)]
struct Scope {
    /// Every mirrored repository of this owner instead of one; each is
    /// refreshed by `max-age`, and each item carries its `repo`
    #[arg(
        long,
        value_name = "[HOST/]OWNER",
        value_parser = Owner::parse,
        conflicts_with = "repo"
    )]
    owner: Option<Owner>,
}

/// Whether `part` can name a host, an owner or a repository.
fn valid_name(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The owner whose repositories a query reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    pub(crate) host: String,
    pub(crate) owner: String,
}

impl Owner {
    /// `[host/]owner`; the host is github.com when it is left out.
    fn parse(text: &str) -> Result<Self, String> {
        match *text.split('/').collect::<Vec<_>>().as_slice() {
            [owner] => Self::of("github.com", owner),
            [host, owner] => Self::of(host, owner),
            _ => Err("expected [host/]owner".to_owned()),
        }
    }

    /// The owner `owner` of `host`.
    pub(crate) fn of(host: &str, owner: &str) -> Result<Self, String> {
        if !valid_name(host) || !valid_name(owner) {
            return Err("expected [host/]owner".to_owned());
        }
        Ok(Self {
            host: host.to_owned(),
            owner: owner.to_owned(),
        })
    }
}

impl std::fmt::Display for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.host, self.owner)
    }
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
        Self::parse_on(text, "github.com")
    }

    /// `[host/]owner/repo`; the host is `default_host` when it is left out.
    pub(crate) fn parse_on(text: &str, default_host: &str) -> Result<Self, String> {
        let parts: Vec<&str> = text.split('/').collect();
        let (host, owner, name) = match *parts.as_slice() {
            [owner, name] => (default_host, owner, name),
            [host, owner, name] => (host, owner, name),
            _ => return Err("expected [host/]owner/repo".to_owned()),
        };
        if ![host, owner, name].into_iter().all(valid_name) {
            return Err("expected [host/]owner/repo".to_owned());
        }
        Ok(Self {
            host: host.to_owned(),
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// The host, to name an owner on the same server.
    pub(crate) fn host(&self) -> &str {
        &self.host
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

    fn refresh_wait(&self) -> Duration {
        // For tests of a lock that is held.
        #[cfg(debug_assertions)]
        if let Some(wait) = System
            .var("PINAX_TEST_REFRESH_WAIT_MS")
            .and_then(|text| text.parse().ok())
        {
            return Duration::from_millis(wait);
        }
        System.refresh_wait()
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

/// Parses and runs a command line; `args` are without the program name.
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
    if cli.version {
        return crate::print(Ok(format!("pinax {}\n", env!("CARGO_PKG_VERSION"))));
    }
    let Some(command) = cli.command else {
        eprint!("{}", Cli::command().render_help());
        return ExitCode::from(2);
    };
    let done = match command {
        // Prints as it goes, and fails after its output.
        Verb::Refresh {
            missing: true,
            day,
            target,
            account,
            ..
        } => crate::missing::run(day.as_deref(), target.json, account.account.as_deref()),
        // `--day` falls through to its usage error.
        Verb::Refresh {
            owner: Some(owner),
            day: None,
            target,
            account,
            ..
        } => crate::refresh_owner::run(&owner, target.json, account.account.as_deref()),
        command => answer(command).map(|text| crate::print(Ok(text))),
    };
    match done {
        Ok(code) => code,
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

/// The repository of `--repo`, else of `origin`.
fn named(repository: Option<&Repository>) -> Result<Repository, Failure> {
    match repository {
        Some(repository) => Ok(repository.clone()),
        None => Repository::of_origin().map_err(|reason| Failure::Usage(reason.to_owned())),
    }
}

pub(crate) fn open(repository: Option<&Repository>) -> Result<Mirror, Failure> {
    let repository = named(repository)?;
    Ok(Mirror::open(
        &repository.host,
        &repository.owner,
        &repository.name,
    )?)
}

/// The copy of a repository a call names. Nothing is created for one that has
/// none.
pub(crate) fn copy_of(repository: &Repository) -> Result<Mirror, Failure> {
    let Repository { host, owner, name } = repository;
    match Mirror::existing(host, owner, name)? {
        Some(mirror) if mirror.is_refreshed()? => Ok(mirror),
        _ => Err(Failure::Error(format!(
            "no copy of {repository}: create one with `pinax refresh --repo {repository}`"
        ))),
    }
}

/// Says on standard error that the refresh of a store no refresh ever filled
/// is about to start: it reads the whole repository, with no other output.
fn announce_first_sync(mirror: &Mirror) {
    if matches!(mirror.is_refreshed(), Ok(false)) {
        // The MCP server goes on when nobody reads its stderr.
        let _ = writeln!(
            std::io::stderr(),
            "pinax: {}: first sync, this can take a while",
            mirror.full_name()
        );
    }
}

/// Refreshes the store. A first refresh that fails leaves none behind.
pub(crate) fn refresh(
    mut mirror: Mirror,
    options: &RefreshOptions,
) -> Result<(Mirror, pinax::Refresh), Failure> {
    announce_first_sync(&mirror);
    match mirror.refresh_in(&Process, options) {
        Ok(done) => Ok((mirror, done)),
        Err(error) => {
            discard_unfilled(mirror);
            Err(Failure::Error(error.to_string()))
        }
    }
}

/// Removes a store no refresh ever filled. One that cannot be removed is said
/// on standard error and changes nothing else.
fn discard_unfilled(mirror: Mirror) {
    let repo = mirror.full_name();
    if let Err(error) = mirror.discard_unfilled() {
        // The MCP server goes on when nobody reads its stderr.
        let _ = writeln!(
            std::io::stderr(),
            "pinax: {repo}: cannot remove the empty store: {error}"
        );
    }
}

/// The state of a repository, and its store when it is a copy. No store is
/// created, and an empty one is removed.
pub(crate) fn status_of(
    repository: Option<&Repository>,
    account: Option<&str>,
) -> Result<(Status, Option<Mirror>), Failure> {
    let Repository { host, owner, name } = &named(repository)?;
    let Some(mirror) = Mirror::existing(host, owner, name)? else {
        let mut status = Status::without_store(host, owner, name)?;
        status.read_rate_limit_in(&Process, account);
        return Ok((status, None));
    };
    let mut status = mirror.status()?;
    status.read_rate_limit_in(&Process, account);
    if mirror.is_refreshed()? {
        return Ok((status, Some(mirror)));
    }
    discard_unfilled(mirror);
    Ok((status, None))
}

/// The store a query reads.
pub(crate) struct Current {
    pub(crate) mirror: Mirror,
    /// Its refresh failed because GitHub could not answer.
    pub(crate) stale: bool,
}

/// The answer to a query of one repository, as `--json` prints it.
#[derive(Debug, Serialize)]
struct Answered<T> {
    as_of: Option<String>,
    /// See [`Current::stale`].
    #[serde(skip_serializing_if = "is_false")]
    stale: bool,
    result: T,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_false(value: &bool) -> bool {
    !value
}

/// The store, refreshed first when it is older than `--max-age`. During an
/// outage of GitHub it is the copy as it is, when there is one, and stderr says
/// so; `repo` names the repository there, for a call that chose it.
pub(crate) fn current(
    mirror: Mirror,
    account: Option<String>,
    max_age: Option<u64>,
    repo: Option<&str>,
) -> Result<Current, Failure> {
    let (current, said) = current_unsaid(mirror, account, max_age, repo)?;
    say(said.as_deref());
    Ok(current)
}

/// The lines of [`current_unsaid`] on standard error.
fn say(said: Option<&str>) {
    if let Some(text) = said {
        // The MCP server goes on when nobody reads its stderr.
        let _ = std::io::stderr().write_all(text.as_bytes());
    }
}

/// [`current`], with the line of an answer from the copy returned instead of
/// written.
fn current_unsaid(
    mut mirror: Mirror,
    account: Option<String>,
    max_age: Option<u64>,
    repo: Option<&str>,
) -> Result<(Current, Option<String>), Failure> {
    announce_first_sync(&mirror);
    let Err(error) = mirror.refresh_by_age_in(&Process, account, max_age) else {
        let current = Current {
            mirror,
            stale: false,
        };
        return Ok((current, None));
    };
    if error.is_outage() {
        let status = mirror.status()?;
        if let (Some(time), Some(seconds)) = (status.last_refresh, status.age_seconds) {
            let mut text = String::from("pinax: ");
            if let Some(repo) = repo {
                text.push_str(repo);
                text.push_str(": ");
            }
            let age = age(seconds);
            line(
                &mut text,
                &format!("answered from the copy of {time} ({age} old): {error}"),
            );
            let current = Current {
                mirror,
                stale: true,
            };
            return Ok((current, Some(text)));
        }
    }
    discard_unfilled(mirror);
    Err(Failure::Error(error.to_string()))
}

/// `12 min`, in the largest unit that has at least two of it.
fn age(seconds: u64) -> String {
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86_400);
    if days > 1 {
        format!("{days} d")
    } else if hours > 1 {
        format!("{hours} h")
    } else if minutes > 1 {
        format!("{minutes} min")
    } else {
        format!("{seconds} s")
    }
}

/// The store of a query, up to date.
fn of(query: &Query) -> Result<Current, Failure> {
    let mirror = open(query.target.repo.as_ref())?;
    current(mirror, query.account.account.clone(), query.max_age, None)
}

/// What `ask` reads from the store of a query; an answer is logged as `name`.
fn asked<T>(
    query: &Query,
    name: &str,
    ask: impl FnOnce(&Mirror) -> Result<Answer<T>, Failure>,
) -> Result<Answered<T>, Failure> {
    let Current { mirror, stale } = of(query)?;
    let Answer { as_of, result } = ask(&mirror)?;
    mirror.log_query(Interface::Cli, name);
    Ok(Answered {
        as_of,
        stale,
        result,
    })
}

/// What `ready` lists by the settings of the user, narrowed and ordered by its
/// options.
pub(crate) fn ready_filter(
    labeled_ready: bool,
    unassigned: bool,
    milestone: Option<String>,
    sort: ReadySort,
) -> Result<ReadyFilter, Failure> {
    let configured = pinax::sync::configured_ready_filter(&Process)
        .map_err(|error| Failure::Error(error.to_string()))?;
    Ok(ReadyFilter {
        ready_label: labeled_ready,
        unassigned,
        milestone,
        order: sort.into(),
        ..configured
    })
}

/// `ready` of one repository or of those of an owner.
fn ready_command(query: &Query, scope: Scope, options: ReadyOptions) -> Result<String, Failure> {
    let filter = ready_filter(
        options.labeled_ready,
        options.unassigned,
        options.milestone,
        options.sort,
    )?;
    match scope.owner {
        Some(owner) => print_ready(&owner, query, &filter),
        None => ready(query, &filter),
    }
}

/// `ready` with its filter; an unknown milestone is an error.
fn ready(query: &Query, filter: &ReadyFilter) -> Result<String, Failure> {
    let answer = asked(query, "ready", |mirror| {
        if let Some(title) = &filter.milestone {
            found(mirror.milestone(title)?, || {
                format!("no milestone {title:?}")
            })?;
        }
        Ok(mirror.ready(filter)?)
    })?;
    render(query.target.json, &answer, || {
        or_say(summaries(&answer.result), "no ready issues")
    })
}

/// `milestone` of one repository or of those of an owner.
fn milestone_command(
    query: &Query,
    scope: Scope,
    title: Option<&str>,
    state: ListState,
) -> Result<String, Failure> {
    match (scope.owner, title) {
        (Some(owner), title) => print_milestone(&owner, query, title, state),
        (None, Some(title)) => milestone(query, title),
        (None, None) => print_milestone_list(query, state),
    }
}

/// `milestone <title>`: its fields, then its issues.
fn milestone(query: &Query, title: &str) -> Result<String, Failure> {
    let answer = asked(query, "milestone", |mirror| {
        found(mirror.milestone(title)?, || {
            format!("no milestone {title:?}")
        })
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

/// The answer of `milestone` without a title and of the MCP tool.
pub(crate) fn milestones(
    mirror: &Mirror,
    state: ListState,
) -> Result<Answer<Vec<MilestoneInfo>>, Failure> {
    let mut answer = mirror.milestones()?;
    answer
        .result
        .retain(|milestone| state.holds(milestone.state));
    Ok(answer)
}

/// `milestone` without a title.
fn print_milestone_list(query: &Query, state: ListState) -> Result<String, Failure> {
    let answer = asked(query, "milestone", |mirror| milestones(mirror, state))?;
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
        or_say(text, "no milestones")
    })
}

/// The answer of `list` and of the MCP tool; an unknown milestone or parent is
/// an error.
pub(crate) fn issues(
    mirror: &Mirror,
    filter: &IssuesFilter,
) -> Result<Answer<Vec<ListedIssue>>, Failure> {
    if let Some(title) = &filter.milestone {
        found(mirror.milestone(title)?, || {
            format!("no milestone {title:?}")
        })?;
    }
    if let Some(nr) = filter.parent
        && mirror.issue(nr)?.is_none()
    {
        return Err(Failure::Error(format!("no issue #{nr}")));
    }
    Ok(mirror.issues(filter)?)
}

/// `list` with its filter, of one repository or of those of an owner.
fn list(query: &Query, scope: Scope, filter: &IssuesFilter) -> Result<String, Failure> {
    if let Some(owner) = scope.owner {
        return print_list(&owner, query, filter);
    }
    let answer = asked(query, "list", |mirror| issues(mirror, filter))?;
    render(query.target.json, &answer, || {
        or_say(listed(&answer.result), "no issues to list")
    })
}

/// The answer of `prs` and of the MCP tool.
pub(crate) fn prs(
    mirror: &Mirror,
    filter: &PullRequestsFilter,
) -> Result<Answer<Vec<PullRequest>>, Failure> {
    Ok(mirror.pull_requests(filter)?)
}

/// `pr`: one pull request with all its fields.
fn pr_command(query: &Query, nr: u64) -> Result<String, Failure> {
    let mut own = String::new();
    let answer = asked(query, "pr", |mirror| {
        own = mirror.full_name();
        found_pull_request(mirror, nr, mirror.pull_request(nr)?)
    })?;
    render(query.target.json, &answer, || {
        pull_request_detail(&own, &answer.result)
    })
}

/// The state of a pull request in a text; an open draft is `draft`.
fn pull_request_state(pull_request: &PullRequest) -> &'static str {
    match pull_request.state {
        PullRequestState::Open if pull_request.is_draft => "draft",
        PullRequestState::Open => "open",
        PullRequestState::Closed => "closed",
        PullRequestState::Merged => "merged",
    }
}

/// The text of `pr`; `own` is the `owner/repo` of the pull request.
fn pull_request_detail(own: &str, pull_request: &PullRequest) -> String {
    let or_none = |value: Option<&str>| value.unwrap_or("-").to_owned();
    let list = |values: Vec<String>| {
        if values.is_empty() {
            "-".to_owned()
        } else {
            values.join(", ")
        }
    };
    let labels = pull_request.labels.iter().map(|label| label.name.clone());
    let closes = pull_request.closes.iter().map(|link| linked(own, link));
    let mut text = String::new();
    for row in [
        format!("#{}  {}", pull_request.number, pull_request.title),
        format!("state: {}", pull_request_state(pull_request)),
        format!("head: {}", pull_request.head_ref_name),
        format!("base: {}", pull_request.base_ref_name),
        format!("author: {}", or_none(pull_request.author.as_deref())),
        format!("labels: {}", list(labels.collect())),
        format!(
            "review decision: {}",
            or_none(pull_request.review_decision.as_deref())
        ),
        format!("url: {}", pull_request.url),
        format!("created: {}", pull_request.created_at),
        format!("updated: {}", pull_request.updated_at),
        format!("closed: {}", or_none(pull_request.closed_at.as_deref())),
        format!("merged: {}", or_none(pull_request.merged_at.as_deref())),
        format!("closes: {}", list(closes.collect())),
    ] {
        line(&mut text, &row);
    }
    text
}

/// `prs`: one line per pull request.
fn prs_command(
    query: &Query,
    scope: Scope,
    filter: &PullRequestsFilter,
) -> Result<String, Failure> {
    if let Some(owner) = scope.owner {
        return print_prs(&owner, query, filter);
    }
    let answer = asked(query, "prs", |mirror| prs(mirror, filter))?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for pull_request in &answer.result {
            pull_request_line(&mut text, pull_request);
        }
        or_say(text, "no pull requests to list")
    })
}

/// `#n  state  title  (branch)`.
fn pull_request_line(text: &mut String, pull_request: &PullRequest) {
    let name = pull_request_state(pull_request);
    line(
        text,
        &format!(
            "#{}  {name}  {}  ({})",
            pull_request.number, pull_request.title, pull_request.head_ref_name
        ),
    );
}

/// The answer of `search` and of the MCP tool: `terms` are plain words, or with
/// `fts` a query in FTS5 syntax. An invalid query and one without a word are
/// usage errors.
pub(crate) fn search(
    mirror: &Mirror,
    terms: &str,
    fts: bool,
    state: ListState,
    limit: usize,
    marked: bool,
) -> Result<Answer<Vec<SearchHit>>, Failure> {
    let filter = SearchFilter {
        state: state.into(),
        limit: Some(limit),
    };
    let query = fts_query(terms, fts)?;
    let found = if marked {
        mirror.search(&query, &filter)
    } else {
        mirror.search_unmarked(&query, &filter)
    };
    found.map_err(search_failure)
}

/// The FTS5 query for `terms`; plain words without one are a usage error.
fn fts_query(terms: &str, fts: bool) -> Result<String, Failure> {
    if fts {
        return Ok(terms.to_owned());
    }
    query_of_words(terms).ok_or_else(|| Failure::Usage("no word to search for".to_owned()))
}

fn search_failure(error: pinax::Error) -> Failure {
    match error {
        pinax::Error::InvalidQuery(_) => Failure::Usage(error.to_string()),
        error => error.into(),
    }
}

/// `search`: one line per issue with its snippet below.
fn search_command(query: &Query, scope: Scope, sought: Sought<'_>) -> Result<String, Failure> {
    if let Some(owner) = scope.owner {
        return print_search(&owner, query, sought);
    }
    let Sought {
        terms,
        fts,
        state,
        limit,
    } = sought;
    let answer = asked(query, "search", |mirror| {
        // The marks are part of the JSON; the text has none.
        let json = query.target.json;
        search(mirror, terms, fts, state, limit, json)
    })?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for hit in &answer.result {
            hit_lines(&mut text, hit);
        }
        or_say(text, "no issue matches")
    })
}

/// The line of a hit and its snippet below.
fn hit_lines(text: &mut String, hit: &SearchHit) {
    summary(text, hit.number, hit.state, &hit.title);
    line(text, &format!("    {}", hit.snippet));
}

/// `blocked`, each issue with what blocks it.
fn blocked(query: &Query) -> Result<String, Failure> {
    let mut own = String::new();
    let answer = asked(query, "blocked", |mirror| {
        own = mirror.full_name();
        Ok(mirror.blocked()?)
    })?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for blocked in &answer.result {
            let blockers: Vec<String> = blocked
                .blockers
                .iter()
                .map(|blocker| {
                    let name = short(&own, &blocker.issue);
                    format!("{name} ({})", state_name(blocker.state))
                })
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
        or_say(text, "no blocked issues")
    })
}

/// The answer over the repositories of an owner, as `--json` prints it.
#[derive(Debug, Serialize)]
pub(crate) struct Merged<T> {
    as_of: Option<String>,
    /// Whether [`Current::stale`] holds for at least one repository.
    #[serde(skip_serializing_if = "is_false")]
    stale: bool,
    result: T,
    /// The repositories that did not answer, by name.
    failed: Vec<Failed>,
}

/// How many copies of an owner are refreshed at once: as many as one refresh
/// reads blockers at once.
const OWNER_REFRESHES: usize = 4;

/// What [`current_unsaid`] returns for one store of an owner.
type Unsaid = Result<(Current, Option<String>), Failure>;

/// [`current_unsaid`] of each store, up to [`OWNER_REFRESHES`] at once, each
/// with the name of its repository and in the order of `mirrors`.
fn current_of_each(
    mirrors: Vec<Mirror>,
    account: Option<&str>,
    max_age: Option<u64>,
) -> Vec<(String, Unsaid)> {
    let threads = mirrors.len().min(OWNER_REFRESHES);
    // A store is not `Sync`: each goes to the one thread that takes it.
    let queue = Mutex::new(mirrors.into_iter().enumerate());
    let mut done: Vec<_> = thread::scope(|scope| {
        let threads: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        // The queue is free again before the refresh.
                        let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                        let Some((at, mirror)) = next else {
                            return done;
                        };
                        let repo = mirror.full_name();
                        let account = account.map(str::to_owned);
                        let current = current_unsaid(mirror, account, max_age, Some(&repo));
                        done.push((at, repo, current));
                    }
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    done.sort_by_key(|&(at, ..)| at);
    done.into_iter()
        .map(|(_, repo, current)| (repo, current))
        .collect()
}

/// Refreshes each store of `owner` by `max_age`, several at once, then asks them
/// together. Each
/// answer is logged as `name`, asked through `interface`. A store that fails to
/// refresh or to answer is listed as failed; an error of `ask` itself fails the
/// whole query. Returns also whether no
/// repository answered or failed.
fn over<T>(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    (interface, name): (Interface, &str),
    ask: impl FnOnce(&[Mirror]) -> Result<Across<T>, Failure>,
) -> Result<(Merged<T>, bool), Failure> {
    let mut mirrors = Mirror::all_of(&owner.host, &owner.owner)?;
    // One that was never refreshed is no copy. One that cannot be read stays,
    // to be listed as failed.
    mirrors.retain(|mirror| !matches!(mirror.is_refreshed(), Ok(false)));
    if mirrors.is_empty() {
        return Err(Failure::Error(format!(
            "no mirrored repository of {owner}: refresh one with --repo"
        )));
    }
    let (mut copies, mut stale, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for (repo, current) in current_of_each(mirrors, account, max_age) {
        match current {
            Ok((current, said)) => {
                // Here, not in the threads: in the order of the repositories.
                say(said.as_deref());
                if current.stale {
                    stale.push(repo);
                }
                copies.push(current.mirror);
            }
            Err(Failure::Usage(error) | Failure::Error(error)) => {
                failed.push(Failed { repo, error });
            }
        }
    }
    let answer = ask(&copies)?;
    for mirror in &copies {
        if answer.answered.contains(&mirror.full_name()) {
            mirror.log_query(interface, name);
        }
    }
    // Also without an answer: the copy may lack what was added since.
    let stale = stale
        .iter()
        .any(|repo| !answer.failed.iter().any(|failed| failed.repo == *repo));
    failed.extend(answer.failed);
    // By name, as the stores are: those of the refresh and of the answer.
    failed.sort_by(|a, b| a.repo.cmp(&b.repo));
    let silent = answer.answered.is_empty() && failed.is_empty();
    let merged = Merged {
        as_of: answer.as_of,
        stale,
        result: answer.result,
        failed,
    };
    Ok((merged, silent))
}

/// `ready` over the repositories of an owner; a repository without the
/// milestone is left out, and no repository with it is an error.
pub(crate) fn ready_of_owner(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    interface: Interface,
    filter: &ReadyFilter,
) -> Result<Merged<Vec<InRepo<IssueSummary>>>, Failure> {
    let (answer, silent) = over(owner, account, max_age, (interface, "ready"), |mirrors| {
        Ok(ready_across(mirrors, filter))
    })?;
    match &filter.milestone {
        Some(title) if silent => Err(Failure::Error(format!("no milestone {title:?}"))),
        _ => Ok(answer),
    }
}

/// `blocked` over the repositories of an owner.
pub(crate) fn blocked_of_owner(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    interface: Interface,
) -> Result<Merged<Vec<BlockedIn>>, Failure> {
    let (answer, _) = over(owner, account, max_age, (interface, "blocked"), |mirrors| {
        Ok(blocked_across(mirrors))
    })?;
    Ok(answer)
}

/// `milestone <title>` over the repositories of an owner.
pub(crate) fn milestone_of_owner(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    interface: Interface,
    title: &str,
) -> Result<Merged<MilestoneAcross>, Failure> {
    let (answer, silent) = over(
        owner,
        account,
        max_age,
        (interface, "milestone"),
        |mirrors| Ok(milestone_across(mirrors, title)),
    )?;
    match answer.result {
        Some(result) => Ok(Merged {
            as_of: answer.as_of,
            stale: answer.stale,
            result,
            failed: answer.failed,
        }),
        None if silent => Err(Failure::Error(format!("no milestone {title:?}"))),
        // Every repository that has it failed: there is nothing to merge.
        None => Err(Failure::Error(format!(
            "no milestone {title:?} answered: {}",
            failed_names(&answer.failed)
        ))),
    }
}

/// `milestone` without a title over the repositories of an owner.
pub(crate) fn milestones_of_owner(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    interface: Interface,
    state: ListState,
) -> Result<Merged<Vec<InRepo<MilestoneInfo>>>, Failure> {
    let (mut answer, _) = over(
        owner,
        account,
        max_age,
        (interface, "milestone"),
        |mirrors| Ok(milestones_across(mirrors)),
    )?;
    answer
        .result
        .retain(|milestone| state.holds(milestone.item.state));
    Ok(answer)
}

/// `list` over the repositories of an owner; a repository without the
/// milestone is left out, and no repository with it is an error.
pub(crate) fn issues_of_owner(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    interface: Interface,
    filter: &IssuesFilter,
) -> Result<Merged<Vec<InRepo<ListedIssue>>>, Failure> {
    let (answer, silent) = over(owner, account, max_age, (interface, "list"), |mirrors| {
        Ok(issues_across(mirrors, filter))
    })?;
    match &filter.milestone {
        Some(title) if silent => Err(Failure::Error(format!("no milestone {title:?}"))),
        _ => Ok(answer),
    }
}

/// `prs` over the repositories of an owner.
pub(crate) fn prs_of_owner(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    interface: Interface,
    filter: &PullRequestsFilter,
) -> Result<Merged<Vec<InRepo<PullRequest>>>, Failure> {
    let (answer, _) = over(owner, account, max_age, (interface, "prs"), |mirrors| {
        Ok(pull_requests_across(mirrors, filter))
    })?;
    Ok(answer)
}

/// What `search` asks, of one repository or of those of an owner.
#[derive(Clone, Copy)]
pub(crate) struct Sought<'a> {
    pub(crate) terms: &'a str,
    pub(crate) fts: bool,
    pub(crate) state: ListState,
    pub(crate) limit: usize,
}

/// `search` over the repositories of an owner.
pub(crate) fn search_of_owner(
    owner: &Owner,
    account: Option<&str>,
    max_age: Option<u64>,
    interface: Interface,
    sought: Sought<'_>,
    marked: bool,
) -> Result<Merged<Vec<InRepo<SearchHit>>>, Failure> {
    // Before any refresh: without a word there is nothing to ask.
    let query = fts_query(sought.terms, sought.fts)?;
    let filter = SearchFilter {
        state: sought.state.into(),
        limit: Some(sought.limit),
    };
    let (answer, _) = over(owner, account, max_age, (interface, "search"), |mirrors| {
        let found = if marked {
            search_across(mirrors, &query, &filter)
        } else {
            search_across_unmarked(mirrors, &query, &filter)
        };
        found.map_err(search_failure)
    })?;
    Ok(answer)
}

fn print_list(owner: &Owner, query: &Query, filter: &IssuesFilter) -> Result<String, Failure> {
    let answer = issues_of_owner(
        owner,
        query.account.account.as_deref(),
        query.max_age,
        Interface::Cli,
        filter,
    )?;
    report_failed(&answer.failed);
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for InRepo { repo, item } in &answer.result {
            // `repo#n`: the line of one repository starts with the `#`.
            text.push_str(repo);
            listed_line(&mut text, item);
        }
        or_say_across(text, "no issues to list", &answer.failed)
    })
}

fn print_prs(owner: &Owner, query: &Query, filter: &PullRequestsFilter) -> Result<String, Failure> {
    let answer = prs_of_owner(
        owner,
        query.account.account.as_deref(),
        query.max_age,
        Interface::Cli,
        filter,
    )?;
    report_failed(&answer.failed);
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for InRepo { repo, item } in &answer.result {
            text.push_str(repo);
            pull_request_line(&mut text, item);
        }
        or_say_across(text, "no pull requests to list", &answer.failed)
    })
}

fn print_search(owner: &Owner, query: &Query, sought: Sought<'_>) -> Result<String, Failure> {
    let answer = search_of_owner(
        owner,
        query.account.account.as_deref(),
        query.max_age,
        Interface::Cli,
        sought,
        // The marks are part of the JSON; the text has none.
        query.target.json,
    )?;
    report_failed(&answer.failed);
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for InRepo { repo, item } in &answer.result {
            text.push_str(repo);
            hit_lines(&mut text, item);
        }
        or_say_across(text, "no issue matches", &answer.failed)
    })
}

fn failed_names(failed: &[Failed]) -> String {
    failed
        .iter()
        .map(|failed| failed.repo.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// What an answer over many repositories prints besides its result: the
/// failed ones, on standard error.
fn report_failed(failed: &[Failed]) {
    for failed in failed {
        let mut text = String::new();
        line(&mut text, &format!("{}: {}", failed.repo, failed.error));
        eprint!("pinax: {text}");
    }
}

/// `repo#n  state  title`, and the pull requests that close it.
fn in_repo_summaries(issues: &[InRepo<IssueSummary>]) -> String {
    let mut text = String::new();
    for InRepo { repo, item } in issues {
        line(
            &mut text,
            &format!(
                "{repo}#{}  {}  {}{}",
                item.number,
                state_name(Some(item.state)),
                item.title,
                unblocking(item.unblocks)
            ),
        );
        if !item.pull_requests.is_empty() {
            line(&mut text, &format!("    {}", closing(&item.pull_requests)));
        }
    }
    text
}

fn print_ready(owner: &Owner, query: &Query, filter: &ReadyFilter) -> Result<String, Failure> {
    let answer = ready_of_owner(
        owner,
        query.account.account.as_deref(),
        query.max_age,
        Interface::Cli,
        filter,
    )?;
    report_failed(&answer.failed);
    render(query.target.json, &answer, || {
        let text = in_repo_summaries(&answer.result);
        or_say_across(text, "no ready issues", &answer.failed)
    })
}

fn print_blocked(owner: &Owner, query: &Query) -> Result<String, Failure> {
    let answer = blocked_of_owner(
        owner,
        query.account.account.as_deref(),
        query.max_age,
        Interface::Cli,
    )?;
    report_failed(&answer.failed);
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
                    "{}#{}  {}  <- {}",
                    blocked.issue.repo,
                    blocked.issue.item.number,
                    blocked.issue.item.title,
                    blockers.join(", ")
                ),
            );
        }
        or_say_across(text, "no blocked issues", &answer.failed)
    })
}

/// `milestone` over an owner, with or without a title.
fn print_milestone(
    owner: &Owner,
    query: &Query,
    title: Option<&str>,
    state: ListState,
) -> Result<String, Failure> {
    let Some(title) = title else {
        return print_milestones(owner, query, state);
    };
    let answer = milestone_of_owner(
        owner,
        query.account.account.as_deref(),
        query.max_age,
        Interface::Cli,
        title,
    )?;
    report_failed(&answer.failed);
    render(query.target.json, &answer, || {
        let milestone = &answer.result;
        let mut text = String::new();
        line(&mut text, &milestone.title);
        let number = |value: Option<u64>| value.map(|value| value.to_string());
        for (name, value) in [
            (
                "state",
                milestone
                    .state
                    .map(|state| state_name(Some(state)).to_owned()),
            ),
            ("due", milestone.due_on.clone()),
            ("open", number(milestone.open_issues)),
            ("closed", number(milestone.closed_issues)),
        ] {
            if let Some(value) = value {
                line(&mut text, &format!("{name}: {value}"));
            }
        }
        text + &in_repo_summaries(&milestone.issues)
    })
}

fn print_milestones(owner: &Owner, query: &Query, state: ListState) -> Result<String, Failure> {
    let answer = milestones_of_owner(
        owner,
        query.account.account.as_deref(),
        query.max_age,
        Interface::Cli,
        state,
    )?;
    report_failed(&answer.failed);
    render(query.target.json, &answer, || {
        let mut text = String::new();
        for InRepo { repo, item } in &answer.result {
            line(
                &mut text,
                &format!(
                    "{repo}  {}  {}  {}  (open {}, closed {})",
                    item.number,
                    state_name(Some(item.state)),
                    item.title,
                    item.open_issues,
                    item.closed_issues
                ),
            );
        }
        or_say_across(text, "no milestones", &answer.failed)
    })
}

/// The answer of `graph` and of the MCP tool; an unknown milestone or parent
/// is an error.
pub(crate) fn dependencies(
    mirror: &Mirror,
    milestone: Option<String>,
    parent: Option<u64>,
) -> Result<Answer<Graph>, Failure> {
    if let Some(title) = &milestone {
        found(mirror.milestone(title)?, || {
            format!("no milestone {title:?}")
        })?;
    }
    if let Some(nr) = parent
        && mirror.issue(nr)?.is_none()
    {
        return Err(Failure::Error(format!("no issue #{nr}")));
    }
    let filter = GraphFilter {
        milestone,
        parent,
        ready: ready_filter(false, false, None, ReadySort::Number)?,
    };
    Ok(mirror.graph(&filter)?)
}

/// `graph`; without a dependency it says so on standard error and prints
/// nothing. An unknown milestone or parent is an error.
fn graph(options: GraphOptions) -> Result<String, Failure> {
    let GraphOptions {
        milestone,
        parent,
        repo,
        account,
        max_age,
    } = options;
    let mirror = current(open(repo.as_ref())?, account.account, max_age, None)?.mirror;
    let graph = dependencies(&mirror, milestone, parent)?.result;
    mirror.log_query(Interface::Cli, "graph");
    if graph.edges.is_empty() {
        let none = "no dependencies between open issues";
        return Ok(or_say(String::new(), none));
    }
    Ok(flowchart(&graph))
}

/// `graph` as a Mermaid flowchart. A node is `i<number>`, one of another
/// repository `x<index>`: no text of an issue is part of an id.
fn flowchart(graph: &Graph) -> String {
    let ids: Vec<String> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| match node.repo {
            None => format!("i{}", node.number),
            Some(_) => format!("x{index}"),
        })
        .collect();
    let mut text = String::from("flowchart LR\n");
    for (node, id) in graph.nodes.iter().zip(&ids) {
        let mut name = format!("{}#{}", node.repo.as_deref().unwrap_or(""), node.number);
        if let Some(title) = &node.title {
            name = format!("{name} {title}");
        }
        line(&mut text, &format!("    {id}[\"{}\"]", label(&name)));
    }
    for edge in &graph.edges {
        let (from, to) = (&ids[edge.blocker], &ids[edge.blocked]);
        line(&mut text, &format!("    {from} --> {to}"));
    }
    let ready: Vec<&str> = graph
        .nodes
        .iter()
        .zip(&ids)
        .filter(|(node, _)| node.ready)
        .map(|(_, id)| id.as_str())
        .collect();
    if !ready.is_empty() {
        // A fill with its own text color reads on a light and on a dark page.
        line(
            &mut text,
            "    classDef ready fill:#1a7f37,stroke:#4ac26b,color:#ffffff",
        );
        line(&mut text, &format!("    class {} ready", ready.join(",")));
    }
    text
}

/// `text` for a label between quotes. What Mermaid reads inside one is written
/// as an entity code: the quote, HTML, other entity codes, Markdown, math,
/// icons (`fa:`) and `%%{…}%%` directives, which count anywhere in a diagram.
fn label(text: &str) -> String {
    let mut label = String::new();
    for c in text.chars() {
        match c {
            '"' => label.push_str("#quot;"),
            '<' => label.push_str("#lt;"),
            '>' => label.push_str("#gt;"),
            '#' | '&' | '`' | '%' | '$' | ':' | '\\' => {
                // Writing to a String cannot fail.
                let _ = write!(label, "#{};", u32::from(c));
            }
            c if c.is_control() || c.is_whitespace() => label.push(' '),
            c => label.push(c),
        }
    }
    label
}

fn show(query: &Query, nr: u64) -> Result<String, Failure> {
    let mut own = String::new();
    let answer = asked(query, "show", |mirror| {
        own = mirror.full_name();
        found_issue(mirror, nr, mirror.show(nr)?)
    })?;
    render(query.target.json, &answer, || detail(&own, &answer.result))
}

fn tree(query: &Query, nr: u64) -> Result<String, Failure> {
    let mut own = String::new();
    let answer = asked(query, "tree", |mirror| {
        own = mirror.full_name();
        found_issue(mirror, nr, mirror.tree(nr)?)
    })?;
    render(query.target.json, &answer, || {
        let mut text = String::new();
        node(&mut text, &own, &answer.result, 0);
        text
    })
}

/// `blocked`, over one repository or an owner.
fn blocked_command(query: &Query, scope: Scope) -> Result<String, Failure> {
    match scope.owner {
        Some(owner) => print_blocked(&owner, query),
        None => blocked(query),
    }
}

/// The text a command prints.
fn answer(command: Verb) -> Result<String, Failure> {
    match command {
        Verb::List {
            state,
            limit,
            status,
            narrow,
            scope,
            query,
        } => {
            let filter = IssuesFilter {
                state: state.into(),
                status,
                labels: narrow.labels,
                milestone: narrow.milestone,
                assignee: narrow.assignee,
                parent: narrow.parent,
                updated_since: narrow.updated_since,
                limit,
            };
            list(&query, scope, &filter)
        }
        Verb::Ready {
            options,
            scope,
            query,
        } => ready_command(&query, scope, options),
        Verb::Blocked { scope, query } => blocked_command(&query, scope),
        Verb::Show { nr, query } => show(&query, nr),
        Verb::Tree { nr, query } => tree(&query, nr),
        Verb::Graph(options) => graph(options),
        Verb::Milestone {
            title,
            state,
            scope,
            query,
        } => milestone_command(&query, scope, title.as_deref(), state),
        Verb::Search {
            terms,
            fts,
            state,
            limit,
            scope,
            query,
        } => {
            let sought = Sought {
                terms: &terms.join(" "),
                fts,
                state,
                limit,
            };
            search_command(&query, scope, sought)
        }
        Verb::Pr { nr, query } => pr_command(&query, nr),
        Verb::Prs {
            state,
            limit,
            narrow,
            scope,
            query,
        } => prs_command(&query, scope, &narrow.filter(state, limit)),
        Verb::Refresh {
            full,
            day,
            target,
            account,
            ..
        } => refresh_command(full, day.as_deref(), &target, account),
        Verb::Status { target, owner } => match owner {
            Some(owner) => status_of_owner(&owner, target.json),
            None => status_command(&target),
        },
        Verb::Remove { repo } => remove_command(&repo),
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
        } => init_command(target, |repository, json| init::Options {
            repository,
            account: account.account,
            wrapper,
            mcp,
            global,
            harnesses: harness,
            json,
        }),
        Verb::Config { action } => config::run(action),
        Verb::Gh { args } => crate::run_gh(&args),
        Verb::Report { day, json } => report_of(day.as_deref(), json),
        Verb::SetupWrapper(at) => wrapper_of(at, wrapper::setup),
        Verb::RemoveWrapper(at) => wrapper_of(at, wrapper::remove),
        Verb::WrapperStatus(at) => wrapper_of(at, |directory| Ok(wrapper::status(directory))),
        Verb::Completions { shell } => completions(shell),
    }
}

/// `refresh` of one repository; `--missing` and `--owner` run apart, see [`run`].
fn refresh_command(
    full: bool,
    day: Option<&str>,
    target: &Target,
    account: Account,
) -> Result<String, Failure> {
    // Not by clap, which waives `requires` beside `--repo`.
    if day.is_some() {
        return Err(Failure::Usage("--day goes with --missing".to_owned()));
    }
    let options = RefreshOptions {
        account: account.account,
        full,
        force: true,
        ..RefreshOptions::default()
    };
    let (_, done) = refresh(open(target.repo.as_ref())?, &options)?;
    let done = Refreshed::from(done);
    render(target.json, &done, || done.summary() + "\n")
}

/// `remove`: deletes the store of `repository` and names its directory.
fn remove_command(repository: &Repository) -> Result<String, Failure> {
    let Repository { host, owner, name } = repository;
    let reason = match Mirror::remove(host, owner, name)? {
        Removal::Removed(directory) => {
            return Ok(format!(
                "removed the copy of {repository}: {}\n",
                directory.display()
            ));
        }
        Removal::NoStore => format!("no copy of {repository}"),
        Removal::Refreshing => format!(
            "the copy of {repository} is being refreshed by another process: nothing was removed"
        ),
        Removal::InUse => {
            format!("the copy of {repository} is open in another process: nothing was removed")
        }
    };
    Err(Failure::Error(reason))
}

/// The completion script of `shell`, of the commands of [`Cli`].
fn completions(shell: Shell) -> Result<String, Failure> {
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "pinax", &mut script);
    String::from_utf8(script).map_err(|error| Failure::Error(error.to_string()))
}

/// `init`, for the repository of `--repo` or of `origin`.
fn init_command(
    target: Target,
    options: impl FnOnce(Repository, bool) -> init::Options,
) -> Result<String, Failure> {
    let repository = match target.repo {
        Some(repository) => repository,
        None => Repository::of_origin().map_err(|reason| Failure::Usage(reason.to_owned()))?,
    };
    let done = init::run(&options(repository, target.json))?;
    render(target.json, &done, || done.to_string())
}

/// `report`; a day that is no date is a usage error.
fn report_of(day: Option<&str>, json: bool) -> Result<String, Failure> {
    let report = report::report(day).map_err(|error| match error {
        report::Error::NotADate(_) => Failure::Usage(error.to_string()),
        report::Error::Io(_) => Failure::Error(error.to_string()),
    })?;
    if json {
        report
            .to_json()
            .map(|json| json + "\n")
            .map_err(|error| Failure::Error(std::io::Error::from(error).to_string()))
    } else {
        Ok(report.to_string())
    }
}

/// One of the wrapper commands, on the directory of `--dir` or the default one.
fn wrapper_of<R: std::fmt::Display>(
    at: WrapperDirectory,
    action: impl FnOnce(&Path) -> Result<R, String>,
) -> Result<String, Failure> {
    let directory: Option<PathBuf> = match at.dir {
        Some(directory) => std::path::absolute(directory).ok(),
        None => wrapper::default_directory(),
    };
    let directory = directory.ok_or_else(|| {
        Failure::Error("no directory for the wrapper: name one with --dir".to_owned())
    })?;
    let report = action(&directory).map_err(Failure::Error)?;
    Ok(format!("{report}\n"))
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

/// [`found`] for `show` and `tree` of `nr`: the number of a pull request of the
/// copy is named as one, with the command that lists it in every state.
pub(crate) fn found_issue<T>(
    mirror: &Mirror,
    nr: u64,
    answer: Answer<Option<T>>,
) -> Result<Answer<T>, Failure> {
    if answer.result.is_none() && mirror.pull_request(nr)?.result.is_some() {
        return Err(Failure::Error(format!(
            "#{nr} is a pull request, not an issue: see `pinax prs --state all`"
        )));
    }
    found(answer, || format!("no issue #{nr}"))
}

/// [`found`] for `pr` of `nr`: the number of an issue of the copy is named as
/// one, with the command that shows it.
pub(crate) fn found_pull_request(
    mirror: &Mirror,
    nr: u64,
    answer: Answer<Option<PullRequest>>,
) -> Result<Answer<PullRequest>, Failure> {
    if answer.result.is_none() && mirror.show(nr)?.result.is_some() {
        return Err(Failure::Error(format!(
            "#{nr} is an issue, not a pull request: see `pinax show {nr}`"
        )));
    }
    found(answer, || format!("no pull request #{nr}"))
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
        let title = format!("{}{}", issue.title, unblocking(issue.unblocks));
        summary(&mut text, issue.number, issue.state, &title);
        if !issue.pull_requests.is_empty() {
            line(&mut text, &format!("    {}", closing(&issue.pull_requests)));
        }
    }
    text
}

/// The end of the line of an issue that others wait for.
fn unblocking(count: Option<usize>) -> String {
    match count {
        Some(count) if count > 0 => format!("  (unblocks {count})"),
        _ => String::new(),
    }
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
        listed_line(&mut text, issue);
    }
    text
}

/// The line of one issue of `list`.
fn listed_line(text: &mut String, issue: &ListedIssue) {
    let mut title = issue.title.clone();
    if !issue.project_items.is_empty() {
        // Writing to a String cannot fail.
        let _ = write!(title, "  ({})", statuses(&issue.project_items));
    }
    summary(text, issue.number, issue.state, &title);
}

/// `owner/17: Todo, owner/18: -`, `-` for an item without a Status.
fn statuses(items: &[pinax::ProjectItem]) -> String {
    let names: Vec<String> = items
        .iter()
        .map(|item| {
            let status = item.status.as_deref().unwrap_or("-");
            format!("{}/{}: {status}", item.owner, item.number)
        })
        .collect();
    names.join(", ")
}

/// `issue`, an `owner/repo#n`, as the text names it: `#n` for one of the
/// repository `own`. GitHub ignores the case of the names.
fn short<'a>(own: &str, issue: &'a str) -> &'a str {
    match issue.find('#') {
        Some(at) if issue[..at].eq_ignore_ascii_case(own) => &issue[at..],
        _ => issue,
    }
}

/// [`short`] for a link, whose `repo` lacks the owner when it is that of `own`.
fn linked(own: &str, link: &pinax::IssueRef) -> String {
    let pinax::IssueRef { repo, number } = link;
    let name = match own.split_once('/') {
        Some((owner, _)) if !repo.contains('/') => format!("{owner}/{repo}#{number}"),
        _ => format!("{repo}#{number}"),
    };
    short(own, &name).to_owned()
}

/// `text`, and when it is empty one sentence on standard error that says so.
fn or_say(text: String, none: &str) -> String {
    if text.is_empty() {
        eprintln!("pinax: {none}");
    }
    text
}

/// [`or_say`] over an owner: a failed repository may hold what is missing.
fn or_say_across(text: String, none: &str, failed: &[Failed]) -> String {
    if failed.is_empty() {
        or_say(text, none)
    } else {
        or_say(text, &format!("{none} in the repositories that answered"))
    }
}

/// The line of one issue in a list.
fn summary(text: &mut String, number: u64, state: State, title: &str) {
    line(
        text,
        &format!("#{number}  {}  {title}", state_name(Some(state))),
    );
}

fn node(text: &mut String, own: &str, tree: &TreeNode, depth: usize) {
    let mut row = format!(
        "{}{}  {}",
        "  ".repeat(depth),
        short(own, &tree.issue),
        state_name(tree.state)
    );
    if let Some(title) = &tree.title {
        // Writing to a String cannot fail.
        let _ = write!(row, "  {title}");
    }
    line(text, &row);
    for child in &tree.sub_issues {
        node(text, own, child, depth + 1);
    }
}

/// The text of `show`; `own` is the `owner/repo` of the issue.
fn detail(own: &str, detail: &IssueDetail) -> String {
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
                .map(|link| linked(own, link))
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
    ] {
        line(&mut text, &row);
    }
    if !issue.project_items.is_empty() {
        let row = format!("project status: {}", statuses(&issue.project_items));
        line(&mut text, &row);
    }
    line(&mut text, "");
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

fn status_command(target: &Target) -> Result<String, Failure> {
    let (status, mut mirror) = status_of(target.repo.as_ref(), None)?;
    // Only the text says it, so only the text counts as having said it.
    let scope_notice = !target.json
        && status.project_scope_missing
        && configured_project_status(&Process)
            .map_err(|error| Failure::Error(error.to_string()))?
        && match &mut mirror {
            Some(mirror) => mirror.take_project_scope_notice()?,
            None => false,
        };
    render(target.json, &status, || {
        let mut text = status_table(&status);
        if scope_notice {
            line(&mut text, SCOPE_NOTICE);
        }
        text
    })
}

/// The state of every copy of an owner, as `status --owner --json` prints it.
#[derive(Debug, Serialize)]
pub(crate) struct Statuses {
    /// `host/owner`.
    owner: String,
    /// By repository name.
    copies: Vec<Status>,
    /// The repositories whose store cannot be read, by name.
    failed: Vec<Failed>,
}

/// The state of every copy of `owner`. Asks GitHub nothing. A store that was
/// never refreshed is no copy, and is left where it is.
pub(crate) fn status_across(owner: &Owner, account: Option<&str>) -> Result<Statuses, Failure> {
    let (mut copies, mut failed) = (Vec::new(), Vec::new());
    for (repo, opened) in Mirror::each_of(&owner.host, &owner.owner)? {
        let read = opened.and_then(|mirror| {
            if mirror.is_refreshed()? {
                mirror.status().map(Some)
            } else {
                Ok(None)
            }
        });
        match read {
            Ok(Some(mut status)) => {
                status.read_rate_limit_in(&Process, account);
                copies.push(status);
            }
            Ok(None) => {}
            Err(error) => failed.push(Failed {
                repo,
                error: error.to_string(),
            }),
        }
    }
    Ok(Statuses {
        // As the copies name it.
        owner: owner.to_string().to_ascii_lowercase(),
        copies,
        failed,
    })
}

/// `status --owner`: the block of each copy, an empty line between two. The
/// notice of a missing scope is left out: saying it once is a write to the copy.
fn status_of_owner(owner: &Owner, json: bool) -> Result<String, Failure> {
    let answer = status_across(owner, None)?;
    report_failed(&answer.failed);
    render(json, &answer, || {
        let blocks: Vec<String> = answer.copies.iter().map(status_table).collect();
        blocks.join("\n")
    })
}

/// What `pinax status` says once when the refreshes lack the scope.
const SCOPE_NOTICE: &str = "project status: not read, the token lacks the scope read:project; \
    add it with `gh auth refresh -s read:project`, or turn the project status off with \
    `pinax config set project-status false`";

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
    if let Some(cost) = &status.last_cost {
        let left: Vec<String> = [("core", &cost.core), ("graphql", &cost.graphql)]
            .into_iter()
            .filter_map(|(resource, count)| {
                let count = count.as_ref()?;
                Some(format!("{resource} {} of {}", count.remaining, count.limit))
            })
            .collect();
        if !left.is_empty() {
            let left = left.join(", ");
            line(&mut text, &format!("quota left: {left} at {}", cost.time));
        }
    }
    if is_full_resync_deferred(status) {
        line(
            &mut text,
            &format!(
                "full resync: deferred while less than 20 % of the quota is left, \
                 until {} days after the last one at most",
                FULL_RESYNC_LATEST.as_secs() / 86_400
            ),
        );
    }
    if let Some(until) = &status.rate_limited_until {
        line(&mut text, &format!("rate limit: no refresh before {until}"));
    }
    if let (Some(at), Some(reason)) = (&status.last_failure_at, &status.last_failure_reason) {
        line(&mut text, &format!("last failed refresh: {at}: {reason}"));
    }
    text
}

/// Whether the last refresh is more than [`FULL_RESYNC_AFTER`] after the last
/// full resync: it then found one due and left it for later.
fn is_full_resync_deferred(status: &Status) -> bool {
    let time = |text: &Option<String>| since::parse(text.as_deref()?).ok();
    let (Some(refresh), Some(full)) = (time(&status.last_refresh), time(&status.last_full_resync))
    else {
        return false;
    };
    refresh
        .duration_since(full)
        .is_ok_and(|age| age > FULL_RESYNC_AFTER)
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
    fn a_full_resync_is_deferred_more_than_7_days_after_the_last_one() {
        let mut status = Status {
            repository: "github.com/o/r".to_owned(),
            store: PathBuf::new(),
            last_refresh: None,
            age_seconds: None,
            last_full_resync: Some("2026-12-01T10:00:00Z".to_owned()),
            last_cost: None,
            project_scope_missing: false,
            rate_limited_until: None,
            last_failure_at: None,
            last_failure_reason: None,
        };
        assert!(!is_full_resync_deferred(&status), "never refreshed");
        for (refresh, expected) in [
            ("2026-12-08T10:00:00Z", false),
            ("2026-12-08T10:00:01Z", true),
            // A clock that was set back.
            ("2026-11-01T10:00:00Z", false),
        ] {
            status.last_refresh = Some(refresh.to_owned());
            assert_eq!(is_full_resync_deferred(&status), expected, "{refresh}");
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
