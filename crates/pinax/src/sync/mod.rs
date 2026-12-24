//! Brings the store up to date with as little API quota as possible (ADR 0001).
//!
//! A refresh asks for the issues and the comments changed since their watermarks
//! and for the issue events, each with its `ETag`: a `304` costs no quota. The
//! events name the changes that do not bump `updatedAt` (sub-issues, blockers,
//! the Status in a Project).
//! Once a day all issues and comments are read again, which also covers what
//! these requests do not report (deletions, transfers and renamed labels).
//!
//! The milestones are a short list, asked for in full by every refresh, with
//! the `ETag` of each page.
//!
//! The pull requests these requests list are read too, with GraphQL queries of
//! their own; their comments are not.
//!
//! The Projects of an issue are read with it (ADR 0002). A token without the
//! scope for them gets the issues all the same, and the store keeps that it was
//! missing.
//!
//! An event of a blocker is one of its own repository, so every refresh asks for
//! the state of each blocker an open issue has in another repository.

mod account;
mod github;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fmt, io};

use serde_json::Value;

pub(crate) use account::gh_token_of;
pub use account::{Api, Environment, System, Token};
use github::{Client, Page};

use crate::config::{self, Key, Setting};
use crate::query::ReadyFilter;
use crate::store::{
    self, BlockerState, Comment, IssueRef, MilestoneInfo, Mirror, ProjectScope, PullRequestState,
    RefreshState, Stale, State, SyncState, Update,
};

const DEFAULT_MIN_AGE: Duration = Duration::from_secs(30);
const FULL_RESYNC_AFTER: Duration = Duration::from_hours(24);
/// More new events than this many pages of 100 are caught up by a full resync.
const EVENT_PAGES: usize = 10;
const MILESTONE_PAGE: usize = 100;

/// How [`Mirror::refresh`] behaves.
#[derive(Debug, Clone)]
pub struct RefreshOptions {
    /// The `gh` account to use (`--account`).
    pub account: Option<String>,
    /// Read all issues again.
    pub full: bool,
    /// Ask GitHub although the last refresh is younger than `min_age`.
    pub force: bool,
    /// N of the ADR.
    pub min_age: Duration,
}

impl Default for RefreshOptions {
    fn default() -> Self {
        Self {
            account: None,
            full: false,
            force: false,
            min_age: DEFAULT_MIN_AGE,
        }
    }
}

/// Who a query was asked through, for [`Mirror::log_query`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interface {
    /// The command line.
    Cli,
    /// A tool of the MCP server.
    Mcp,
}

/// The quota a refresh used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    /// REST requests, including those answered with `304`.
    pub rest_calls: u64,
    /// Those of [`Cost::rest_calls`] answered with `304`: GitHub does not
    /// charge them.
    pub rest_not_modified: u64,
    pub graphql_points: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The last refresh is recent enough; nothing was asked.
    Skipped,
    /// Only what changed was read.
    Incremental,
    /// All issues were read.
    Full,
}

/// What a refresh did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refresh {
    pub outcome: Outcome,
    pub cost: Cost,
}

/// Why a refresh failed. The store is then unchanged.
#[derive(Debug)]
pub enum Error {
    Store(store::Error),
    /// The configuration file cannot be read.
    Config {
        path: PathBuf,
        reason: String,
    },
    /// `gh` has no token for the named account.
    Account {
        host: String,
        name: String,
        reason: String,
    },
    /// No source has a token for the host.
    NoToken {
        host: String,
        reason: String,
    },
    /// GitHub refused a request.
    Http {
        status: u16,
        url: String,
        message: String,
    },
    /// GitHub could not be reached.
    Transport {
        url: String,
        reason: String,
    },
    /// GitHub answered with something unexpected.
    Response(String),
    /// The cost log cannot be written.
    Log(io::Error),
}

impl Error {
    /// Whether GitHub could not answer at all: it cannot be reached, has a
    /// server error or the quota is spent. A caller may then answer from the
    /// copy, which is unchanged. A refusal (no token, a missing permission, an
    /// unknown repository) is none.
    #[must_use]
    pub fn is_outage(&self) -> bool {
        match self {
            Self::Transport { .. } => true,
            Self::Http {
                status, message, ..
            } => match status {
                // GitHub refuses a request beyond the quota with either status.
                403 => names_rate_limit(message),
                429 | 500..=599 => true,
                _ => false,
            },
            _ => false,
        }
    }
}

/// Whether the message of a `403` is about the quota, not about a permission.
fn names_rate_limit(message: &str) -> bool {
    message.to_ascii_lowercase().contains("rate limit")
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => error.fmt(f),
            Self::Config { path, reason } => {
                write!(f, "configuration {}: {reason}", path.display())
            }
            Self::Account { host, name, reason } => {
                write!(f, "no token for the account {name:?} on {host}: {reason}")
            }
            Self::NoToken { host, reason } => write!(f, "no token for {host}: {reason}"),
            Self::Http {
                status,
                url,
                message,
            } => write!(f, "{url} answered {status} {message}"),
            Self::Transport { url, reason } => write!(f, "{url}: {reason}"),
            Self::Response(reason) => f.write_str(reason),
            Self::Log(error) => write!(f, "cost log: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::Log(error) => Some(error),
            _ => None,
        }
    }
}

impl From<store::Error> for Error {
    fn from(error: store::Error) -> Self {
        Self::Store(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// N of the ADR, in seconds, when neither the caller nor the configuration file
/// names another one.
pub const DEFAULT_MAX_AGE: u64 = 30;

/// `max-age` of the configuration file of `environment`; `None` without a file
/// or without the setting.
///
/// # Errors
///
/// Fails when the file cannot be read or holds no number of seconds.
pub fn configured_max_age(environment: &dyn Environment) -> Result<Option<u64>> {
    Ok(match configured(environment, &Key::MaxAge)? {
        Some(Setting::Seconds(seconds)) => Some(seconds),
        _ => None,
    })
}

/// `project-status` of the configuration file of `environment`: whether a
/// refresh reads the Project Status of issues. True without a file or without
/// the setting.
///
/// # Errors
///
/// Fails when the file cannot be read or holds neither `true` nor `false`.
pub fn configured_project_status(environment: &dyn Environment) -> Result<bool> {
    Ok(match configured(environment, &Key::ProjectStatus)? {
        Some(Setting::Switch(on)) => on,
        _ => true,
    })
}

/// The default [`ReadyFilter`] with `ready-kinds` and `hold-labels` of the
/// configuration file of `environment`, where it has them.
///
/// # Errors
///
/// Fails when the file cannot be read or one of the two is no list of names.
pub fn configured_ready_filter(environment: &dyn Environment) -> Result<ReadyFilter> {
    let mut filter = ReadyFilter::default();
    if let Some(Setting::Names(kinds)) = configured(environment, &Key::ReadyKinds)? {
        filter.kinds = kinds;
    }
    if let Some(Setting::Names(labels)) = configured(environment, &Key::HoldLabels)? {
        filter.hold_labels = labels;
    }
    Ok(filter)
}

fn configured(environment: &dyn Environment, key: &Key) -> Result<Option<Setting>> {
    let Some(path) = environment.config_file() else {
        return Ok(None);
    };
    config::Config::load(&path)
        .and_then(|config| config.get(key))
        .map_err(|error| Error::Config {
            path,
            reason: match error {
                config::Error::File { reason, .. } => reason,
                other => other.to_string(),
            },
        })
}

impl Mirror {
    /// Refreshes the store when it is older than `max_age` seconds, else than
    /// `max-age` of the configuration file, else than [`DEFAULT_MAX_AGE`]; a
    /// store with issues marked stale is refreshed at any age.
    ///
    /// # Errors
    ///
    /// See [`configured_max_age`] and [`Mirror::refresh`].
    pub fn refresh_by_age_in(
        &mut self,
        environment: &dyn Environment,
        account: Option<String>,
        max_age: Option<u64>,
    ) -> Result<Refresh> {
        let max_age = match max_age {
            Some(seconds) => seconds,
            None => configured_max_age(environment)?.unwrap_or(DEFAULT_MAX_AGE),
        };
        let options = RefreshOptions {
            account,
            min_age: Duration::from_secs(max_age),
            ..RefreshOptions::default()
        };
        self.refresh_in(environment, &options)
    }
}

impl Mirror {
    /// Brings the store up to date with GitHub and appends the cost to
    /// `refresh/<UTC day>.tsv` in the state directory.
    ///
    /// One refresh of a store asks GitHub at a time. Another one waits for it,
    /// up to [`Environment::refresh_wait`], and is [`Outcome::Skipped`] when the
    /// store is then recent enough.
    ///
    /// # Errors
    ///
    /// Fails without a token, when GitHub cannot be reached or refuses a
    /// request, and when the store or the log cannot be written. The store is
    /// then unchanged.
    pub fn refresh(&mut self, options: &RefreshOptions) -> Result<Refresh> {
        self.refresh_in(&System, options)
    }

    /// Like [`Mirror::refresh`], in `environment` instead of this process.
    ///
    /// # Errors
    ///
    /// See [`Mirror::refresh`].
    pub fn refresh_in(
        &mut self,
        environment: &dyn Environment,
        options: &RefreshOptions,
    ) -> Result<Refresh> {
        let skipped = Refresh {
            outcome: Outcome::Skipped,
            cost: Cost::default(),
        };
        if self.due(options, environment.now())?.is_none() {
            return Ok(skipped);
        }
        // Held until this function returns. Without it the refresh runs all the
        // same: it may then repeat the requests of another one.
        let _lock = self.lock_refresh(environment.refresh_wait());
        // Another refresh may have done the work meanwhile. The time is read
        // again too, else a refresh that began during the wait is in the future.
        let now = environment.now();
        let Some(stale) = self.due(options, now)? else {
            return Ok(skipped);
        };

        let (host, owner, repo) = self.names();
        let (host, owner, repo) = (host.to_owned(), owner.to_owned(), repo.to_owned());
        let project_status = configured_project_status(environment)?;
        let token = account::token(environment, options.account.as_deref(), &host, &owner)?;
        let mut client = Client::new(environment.api(&host), token, &owner, &repo, project_status);
        let fetched =
            self.fetch(&mut client, options.full, stale, now)
                .and_then(|(outcome, mut update)| {
                    update.blockers = self.read_blockers(&mut client, &update)?;
                    update.milestones = self.read_milestones(
                        &mut client,
                        update.replace_all,
                        &mut update.state.etags,
                    )?;
                    Ok((outcome, update))
                });
        // A failed refresh used quota too; its own error matters more.
        let logged = self.log_cost(client.cost, now);
        let (outcome, mut update) = fetched?;
        logged.map_err(Error::Log)?;

        update.refresh.last_refresh = Some(unix_seconds(now));
        update.refresh.poll_interval = client.poll_interval;
        if !project_status {
            update.refresh.project_scope = ProjectScope::Present;
        } else if let Some(missing) = client.project_scope_missing {
            update.refresh.project_scope = update.refresh.project_scope.after(missing);
        }
        self.apply(&update)?;
        Ok(Refresh {
            outcome,
            cost: client.cost,
        })
    }

    /// The marks a refresh at `now` has to answer, maybe none; `None` when the
    /// store needs no refresh.
    fn due(&self, options: &RefreshOptions, now: SystemTime) -> Result<Option<Stale>> {
        let refresh = self.refresh_state()?;
        // Read before the requests: a mark set while they run stays.
        let stale = self.stale()?;
        let due = options.force
            || options.full
            || !stale.is_empty()
            || !is_recent(&refresh, now, options.min_age);
        Ok(due.then_some(stale))
    }

    /// Reads what changed; writes nothing.
    fn fetch(
        &self,
        client: &mut Client<'_>,
        full: bool,
        marks: Stale,
        now: SystemTime,
    ) -> Result<(Outcome, Update)> {
        let state = self.sync_state()?;
        let mut refresh = self.refresh_state()?;
        let full = full || marks.all || is_full_resync_due(state.last_full_resync.as_deref(), now);
        let mut etags = BTreeMap::new();

        // Before the issues, so that a change in between is seen next time.
        let events = read_events(client, &state, refresh.last_event_id, full, &mut etags)?;
        refresh.last_event_id = events.last_id;

        if full || !events.complete {
            let all = client.all_issues()?;
            let pull_requests = client.all_pull_requests()?;
            let (comments, comments_since) = all_comments(client)?;
            refresh.comments_since = comments_since;
            let update = Update {
                issues: all.issues,
                comments,
                pull_requests,
                milestones: None,
                repository: all.repository,
                blockers: BTreeMap::new(),
                replace_all: true,
                state: SyncState {
                    since: all.newest,
                    etags,
                    last_full_resync: Some(rfc3339(now)),
                },
                refresh,
                stale: marks,
            };
            return Ok((Outcome::Full, update));
        }

        let mut changed = events.changed;
        let since = self.read_changed(client, &state, &mut changed, &mut etags)?;
        // A marked number is read even when neither request names it. One the
        // store does not know may be a new issue or a new pull request.
        for &number in &marks.numbers {
            let pull_request = self.pull_request_updated_at(number)?.is_some();
            if !pull_request {
                changed.issues.insert(number);
            }
            if pull_request || self.updated_at(number)?.is_none() {
                changed.pull_requests.insert(number);
            }
        }
        let numbers: Vec<u64> = changed.issues.iter().copied().collect();
        let mut issues = client.issues(&numbers)?;
        let numbers: Vec<u64> = changed.pull_requests.into_iter().collect();
        let pull_requests = client.pull_requests(&numbers)?;
        // The merge of a pull request the store did not have marks its number
        // alone: the issues it closed are known just now, and an event may not
        // name them yet.
        let (_, _, repo) = self.names();
        let closed: BTreeSet<u64> = pull_requests
            .iter()
            .filter(|pull| {
                pull.state == PullRequestState::Merged && marks.numbers.contains(&pull.number)
            })
            .flat_map(|pull| &pull.closes)
            .filter(|issue| {
                issue.repo.eq_ignore_ascii_case(repo) && !changed.issues.contains(&issue.number)
            })
            .map(|issue| issue.number)
            .collect();
        issues.extend(client.issues(&closed.into_iter().collect::<Vec<_>>())?);
        let comments = read_changed_comments(client, &state, &mut refresh, &mut etags)?;
        let update = Update {
            issues,
            comments,
            pull_requests,
            milestones: None,
            repository: None,
            blockers: BTreeMap::new(),
            replace_all: false,
            state: SyncState {
                since,
                etags,
                last_full_resync: state.last_full_resync,
            },
            refresh,
            stale: marks,
        };
        Ok((Outcome::Incremental, update))
    }

    /// The state of each blocker that an issue which is open after `update` has
    /// in another repository; one the token cannot read is left out.
    fn read_blockers(
        &self,
        client: &mut Client<'_>,
        update: &Update,
    ) -> Result<BTreeMap<IssueRef, BlockerState>> {
        let mut wanted = if update.replace_all {
            BTreeSet::new()
        } else {
            let replaced = update.issues.iter().map(|issue| issue.number).collect();
            self.open_blockers(&replaced)?
        };
        wanted.extend(
            update
                .issues
                .iter()
                .filter(|issue| issue.state == State::Open)
                .flat_map(|issue| issue.blocked_by.iter().cloned()),
        );
        let repo = self.names().2;
        wanted.retain(|blocker| blocker.repo != repo);
        let mut stored = self.blocker_states()?;
        let mut states = BTreeMap::new();
        for blocker in wanted {
            let state = client.blocker_state(&blocker, stored.remove(&blocker))?;
            states.extend(state.map(|state| (blocker, state)));
        }
        Ok(states)
    }

    /// All milestones, or `None` when every page of the stored ones is
    /// unchanged; with `full` they are read without `ETag`s.
    fn read_milestones(
        &self,
        client: &mut Client<'_>,
        full: bool,
        etags: &mut BTreeMap<String, String>,
    ) -> Result<Option<Vec<MilestoneInfo>>> {
        let stored = self.sync_state()?.etags;
        // A full page is followed by another one, so that one added after it is
        // seen although no earlier page changes.
        let pages = self.stored_milestones()?.len() / MILESTONE_PAGE + 1;
        let mut conditional = !full;
        let mut items = Vec::new();
        let mut page = 1;
        loop {
            let url = client.repository_url(&format!(
                "milestones?state=all&per_page={MILESTONE_PAGE}&page={page}"
            ));
            let etag = stored.get(&url).filter(|_| conditional);
            match client.get(&url, etag.map(String::as_str))? {
                Page::NotModified => {
                    let Some(etag) = etag else {
                        return Err(Error::Response(format!("{url} answered 304 unasked")));
                    };
                    etags.insert(url, etag.clone());
                    if page >= pages {
                        return Ok(None);
                    }
                }
                // The unchanged pages before this one are needed too.
                Page::Modified { .. } if conditional && page > 1 => {
                    conditional = false;
                    page = 1;
                    continue;
                }
                Page::Modified {
                    items: more, etag, ..
                } => {
                    conditional = false;
                    etags.extend(etag.map(|etag| (url, etag)));
                    let last = more.len() < MILESTONE_PAGE;
                    items.extend(more);
                    if last {
                        let milestones = items.iter().map(github::milestone).collect::<Result<_>>();
                        return milestones.map(Some);
                    }
                }
            }
            page += 1;
        }
    }

    /// Adds the issues and pull requests listed since the watermark that differ
    /// from their copy, and returns the new watermark.
    fn read_changed(
        &self,
        client: &mut Client<'_>,
        state: &SyncState,
        changed: &mut Changed,
        etags: &mut BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        // Newest first: any change shows on the first page, which has the ETag.
        let mut path = "issues?state=all&sort=updated&direction=desc&per_page=100".to_owned();
        if let Some(since) = &state.since {
            path.push_str("&since=");
            path.push_str(since);
        }
        let url = client.repository_url(&path);
        let stored = state.etags.get(&url);
        let mut since = state.since.clone();
        let (mut items, etag, next) = match client.get(&url, stored.map(String::as_str))? {
            Page::NotModified => {
                etags.extend(stored.map(|etag| (url, etag.clone())));
                return Ok(since);
            }
            Page::Modified { items, etag, next } => (items, etag, next),
        };
        client.rest_of(&mut items, next)?;
        for item in &items {
            let (Some(number), Some(updated_at)) =
                (item["number"].as_u64(), item["updated_at"].as_str())
            else {
                return Err(Error::Response(format!("{url} listed an incomplete issue")));
            };
            if is_pull_request(item) {
                if self.pull_request_updated_at(number)?.as_deref() != Some(updated_at) {
                    changed.pull_requests.insert(number);
                }
            } else if self.updated_at(number)?.as_deref() != Some(updated_at) {
                changed.issues.insert(number);
            }
            if since.as_deref().is_none_or(|since| since < updated_at) {
                since = Some(updated_at.to_owned());
            }
        }
        // An ETag belongs to one URL: a moved watermark asks another one.
        if since == state.since {
            etags.extend(etag.map(|etag| (url, etag)));
        }
        Ok(since)
    }

    /// Appends the query `name`, answered through `interface`, to
    /// `query/<UTC day>.tsv` in the state directory. No argument of the query is
    /// logged, and a log that cannot be written is skipped.
    pub fn log_query(&self, interface: Interface, name: &str) {
        let interface = match interface {
            Interface::Cli => "cli",
            Interface::Mcp => "mcp",
        };
        // The query has its answer: a log that fails must not take it away.
        let _ = self.append_log("query", SystemTime::now(), &format!("{interface}\t{name}"));
    }

    fn log_cost(&self, cost: Cost, now: SystemTime) -> io::Result<()> {
        if cost == Cost::default() {
            return Ok(());
        }
        // The free requests come last: the columns before keep their meaning.
        let columns = format!(
            "{}\t{}\t{}",
            cost.rest_calls, cost.graphql_points, cost.rest_not_modified
        );
        self.append_log("refresh", now, &columns)
    }

    /// Appends the time, the repository and `columns` to `<log>/<UTC day>.tsv`
    /// in the state directory, in one write, so that parallel lines do not mix.
    fn append_log(&self, log: &str, now: SystemTime, columns: &str) -> io::Result<()> {
        let (host, owner, repo) = self.names();
        let directory = self.root().join(log);
        fs::create_dir_all(&directory)?;
        let time = rfc3339(now);
        let line = format!("{time}\t{host}/{owner}/{repo}\t{columns}\n");
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(directory.join(format!("{}.tsv", &time[..10])))?
            .write_all(line.as_bytes())
    }
}

/// The numbers to read again.
#[derive(Default)]
struct Changed {
    issues: BTreeSet<u64>,
    pull_requests: BTreeSet<u64>,
}

struct Events {
    /// The issues and pull requests the new events name.
    changed: Changed,
    last_id: Option<u64>,
    /// Whether every event since the last refresh was read.
    complete: bool,
}

/// Reads the events newer than `last_id`; for a full resync only the first
/// page, to know where the next refresh stops.
fn read_events(
    client: &mut Client<'_>,
    state: &SyncState,
    last_id: Option<u64>,
    full: bool,
    etags: &mut BTreeMap<String, String>,
) -> Result<Events> {
    let url = client.repository_url("issues/events?per_page=100");
    let stored = state.etags.get(&url);
    let mut events = Events {
        changed: Changed::default(),
        last_id,
        complete: true,
    };
    let mut page = client.get(&url, stored.map(String::as_str))?;
    if matches!(page, Page::NotModified) {
        etags.extend(stored.map(|etag| (url, etag.clone())));
        return Ok(events);
    }
    for count in 1.. {
        let Page::Modified { items, etag, next } = page else {
            return Err(Error::Response("events answered 304 unasked".to_owned()));
        };
        if count == 1 {
            etags.extend(etag.map(|etag| (url.clone(), etag)));
        }
        let mut reached = false;
        for event in &items {
            let id = event["id"]
                .as_u64()
                .ok_or_else(|| Error::Response("an event without an id".to_owned()))?;
            if last_id.is_some_and(|last| id <= last) {
                reached = true;
                continue;
            }
            events.last_id = events.last_id.max(Some(id));
            let issue = &event["issue"];
            let numbers = if is_pull_request(issue) {
                &mut events.changed.pull_requests
            } else {
                &mut events.changed.issues
            };
            numbers.extend(issue["number"].as_u64());
        }
        match next {
            Some(next) if !reached && !full && count < EVENT_PAGES => {
                page = client.get(&next, None)?;
            }
            next => {
                events.complete = reached || next.is_none();
                break;
            }
        }
    }
    Ok(events)
}

/// All comments of the issues, and the watermark for the next refresh.
fn all_comments(client: &mut Client<'_>) -> Result<(Vec<Comment>, Option<String>)> {
    // Newest first, so that a comment written meanwhile shifts none past a page.
    let url = client.repository_url("issues/comments?sort=created&direction=desc&per_page=100");
    let Page::Modified {
        mut items, next, ..
    } = client.get(&url, None)?
    else {
        return Err(Error::Response(format!("{url} answered 304 unasked")));
    };
    // Of the first page only: a later page may hold an edit made during the
    // listing, and a newer watermark would skip other edits made until then.
    let since = newest_update(&items).map(str::to_owned);
    client.rest_of(&mut items, next)?;
    Ok((issue_comments(&items)?, since))
}

/// The comments written or edited since the watermark, which it moves.
fn read_changed_comments(
    client: &mut Client<'_>,
    state: &SyncState,
    refresh: &mut RefreshState,
    etags: &mut BTreeMap<String, String>,
) -> Result<Vec<Comment>> {
    // Newest first: any change shows on the first page, which has the ETag.
    let mut path = "issues/comments?sort=updated&direction=desc&per_page=100".to_owned();
    if let Some(since) = &refresh.comments_since {
        path.push_str("&since=");
        path.push_str(since);
    }
    let url = client.repository_url(&path);
    let stored = state.etags.get(&url);
    let (mut items, etag, next) = match client.get(&url, stored.map(String::as_str))? {
        Page::NotModified => {
            etags.extend(stored.map(|etag| (url, etag.clone())));
            return Ok(Vec::new());
        }
        Page::Modified { items, etag, next } => (items, etag, next),
    };
    client.rest_of(&mut items, next)?;
    let newest = newest_update(&items);
    if newest > refresh.comments_since.as_deref() {
        // An ETag belongs to one URL: a moved watermark asks another one.
        refresh.comments_since = newest.map(str::to_owned);
    } else {
        etags.extend(etag.map(|etag| (url, etag)));
    }
    issue_comments(&items)
}

fn newest_update(items: &[Value]) -> Option<&str> {
    items
        .iter()
        .filter_map(|item| item["updated_at"].as_str())
        .max()
}

/// The comments of `items`, without those of pull requests.
fn issue_comments(items: &[Value]) -> Result<Vec<Comment>> {
    items
        .iter()
        .filter_map(|item| github::comment(item).transpose())
        .collect()
}

fn is_pull_request(issue: &Value) -> bool {
    !issue["pull_request"].is_null()
}

fn is_recent(refresh: &RefreshState, now: SystemTime, min_age: Duration) -> bool {
    let wait = min_age.as_secs().max(refresh.poll_interval.unwrap_or(0));
    // A time in the future is a clock that was set back: ask again.
    refresh
        .last_refresh
        .and_then(|last| unix_seconds(now).checked_sub(last))
        .is_some_and(|age| age < wait)
}

fn is_full_resync_due(last: Option<&str>, now: SystemTime) -> bool {
    let Some(last) = last else {
        return true;
    };
    let oldest = rfc3339(now.checked_sub(FULL_RESYNC_AFTER).unwrap_or(UNIX_EPOCH));
    // Timestamps of one format sort as text.
    last <= oldest.as_str() || last > rfc3339(now).as_str()
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// `YYYY-MM-DDTHH:MM:SSZ`, the form GitHub uses.
pub(crate) fn rfc3339(time: SystemTime) -> String {
    let seconds = unix_seconds(time);
    let (day, second) = (seconds / 86_400, seconds % 86_400);
    // The civil date from the day number, in eras of 400 years that start on
    // March 1 (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
    let shifted = day + 719_468;
    let (era, day_of_era) = (shifted / 146_097, shifted % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_utc_in_the_form_of_github() {
        let at = |seconds| rfc3339(UNIX_EPOCH + Duration::from_secs(seconds));

        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_827_696), "2000-02-29T12:34:56Z");
        assert_eq!(at(1_798_761_599), "2026-12-31T23:59:59Z");
    }
}
