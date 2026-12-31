//! Brings the store up to date with as little API quota as possible (ADR 0001).
//!
//! A refresh asks for the issues and the comments changed since their watermarks
//! and for the issue events, each with its `ETag`: a `304` costs no quota. The
//! events name the changes that do not bump `updatedAt` (sub-issues, blockers,
//! the Status in a Project).
//!
//! A watermark stays while the answer of its list is one page, so that the next
//! refresh asks the same URL and its `ETag` still applies. What the list names
//! again is known by then. It moves with a second page and at a full resync.
//! Every 7 days all issues and comments are read again, which also covers what
//! these requests do not report. While less than a fifth of the quota is left,
//! that full read waits, for 9 days after the last one at most, and the refresh
//! is incremental.
//!
//! In between, an incremental refresh lists the numbers of all issues and pull
//! requests once a day: one the store holds and GitHub no longer lists may be
//! deleted or transferred. The comments of an issue are read again when GitHub
//! counts more or fewer than the store holds: one may be deleted. The
//! time of this check is a file beside the database (see `check`).
//!
//! A deleted or transferred issue leaves the copy earlier when a refresh asks
//! for its number and GraphQL does not know it. Either way the number is
//! confirmed over REST before it is removed, and the issues linked to a removed
//! one are read again.
//!
//! A full resync reads the issues, the pull requests and the comments at the
//! same time, after the events. The five lists of an incremental refresh are
//! asked at the same time, then the changed issues and the changed pull
//! requests. The blockers in other repositories are asked for up to
//! `BLOCKER_READS` at once. All these threads end before the refresh does.
//!
//! The milestones and the labels are short lists, asked for in full by every
//! refresh of the lists, with the `ETag` of each page. A changed label is
//! changed in the stored issues and pull requests: nothing else reports it.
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
//!
//! After a rate-limit answer no refresh with that token sends a request to that
//! host before the time the answer named (see `limit`).
//!
//! A refresh of a filled copy that fails after a request leaves its time and
//! reason beside the database until one succeeds (see `failure`).
//!
//! After a refresh that could not reach the host, or got a server error, only a
//! forced refresh sends a request to that host during a pause, which each
//! further such failure doubles.

mod account;
mod check;
mod failure;
mod github;
mod limit;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fmt, io, panic, thread};

use serde_json::Value;

pub use account::{Api, Environment, System, Token};
pub(crate) use account::{LOGIN, gh_token_of, variable_kind};
pub(crate) use failure::read as last_failure;
use github::{AllIssues, AllPullRequests, Client, Page};
pub(crate) use limit::waiting;

use crate::config::{self, Key, Setting};
use crate::query::ReadyFilter;
use crate::report::{Charged, Route, Trigger};
use crate::store::{
    self, BlockerState, Comment, Issue, IssueRef, Label, MilestoneInfo, Mirror, ProjectScope,
    PullRequest, PullRequestState, RefreshLock, RefreshState, Stale, State, SyncState, Update,
};

/// How long a refresh that ran without the lock waits for another process to
/// finish removing an unfilled store.
const REMOVAL_WAIT: Duration = Duration::from_millis(500);
const DEFAULT_MIN_AGE: Duration = Duration::from_secs(30);
/// A full resync is due this long after the last one.
pub const FULL_RESYNC_AFTER: Duration = Duration::from_hours(7 * 24);
/// A due full resync waits for quota no longer than this after the last one.
pub const FULL_RESYNC_LATEST: Duration = Duration::from_hours(9 * 24);
/// A check for removed issues, pull requests and comments is due this long after
/// the last one, or after the last full resync.
const CHECK_AFTER: Duration = Duration::from_hours(24);
/// The page of the events and of the changed issues. With 100 entries they are
/// the slowest requests of a refresh, also when the answer is `304`.
const CHANGE_PAGE: usize = 30;
/// More new events than these pages hold, about 1,000, are caught up by a full
/// resync.
const EVENT_PAGES: usize = 1000_usize.div_ceil(CHANGE_PAGE);
/// The page of the milestones and of the labels.
const SHORT_LIST_PAGE: usize = 100;
/// The most blockers in other repositories asked for at once.
const BLOCKER_READS: usize = 4;

/// How [`Mirror::refresh`] behaves.
#[derive(Debug, Clone)]
pub struct RefreshOptions {
    /// The `gh` account to use (`--account`).
    pub account: Option<String>,
    /// Read all issues again.
    pub full: bool,
    /// Ask GitHub although the last refresh is younger than `min_age`, and
    /// although the host is paused after an outage.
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

/// The quota a refresh used, and how GitHub counted it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    /// REST requests, including those answered with `304`.
    pub rest_calls: u64,
    /// Those of [`Cost::rest_calls`] answered with `304`: GitHub does not
    /// charge them.
    pub rest_not_modified: u64,
    pub graphql_points: u64,
    /// The REST resource `core`; `None` without an answer that states it.
    pub core: Option<Count>,
    /// The GraphQL resource; `None` without an answer that states it.
    pub graphql: Option<Count>,
}

/// One quota of a token as the last answer of GitHub stated it: it holds for
/// one window, and counts every user of the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    pub limit: u64,
    pub used: u64,
    pub remaining: u64,
    /// When the window ends, in seconds since the Unix epoch.
    pub reset: u64,
}

impl Count {
    /// Of two counts of one refresh the later one: that of the later window,
    /// and in one window that with more used. Parallel answers come in any
    /// order.
    fn later(one: Option<Self>, other: Option<Self>) -> Option<Self> {
        one.into_iter()
            .chain(other)
            .max_by_key(|count| (count.reset, count.used))
    }

    /// The four columns of the refresh log, empty without a count.
    fn columns(count: Option<Self>) -> String {
        count.map_or_else(
            || "\t\t\t".to_owned(),
            |count| {
                format!(
                    "{}\t{}\t{}\t{}",
                    count.limit,
                    count.used,
                    count.remaining,
                    rfc3339_of(count.reset)
                )
            },
        )
    }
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

/// Why a refresh failed. The data of the store is then unchanged.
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
    /// GitHub could not be reached, or may not be asked before the time a
    /// rate-limit answer named or the pause after an outage ends.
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
    /// server error or the quota is spent, also while a refresh waits for the
    /// time a rate-limit answer named or for the end of a pause. A caller may then answer from the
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

/// Whether a refresh that failed with `error` pauses its host: it could not be
/// reached or had a server error.
fn starts_pause(error: &Error) -> bool {
    matches!(
        error,
        Error::Transport { .. }
            | Error::Http {
                status: 500..=599,
                ..
            }
    )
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

/// `cache-size` of the configuration file of `environment`, in MiB; `None`
/// without a file or without the setting.
pub(crate) fn configured_cache_size(environment: &dyn Environment) -> Result<Option<u64>> {
    Ok(match configured(environment, &Key::CacheSize)? {
        Some(Setting::Mebibytes(size)) => Some(size),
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

    /// Whether the last refresh is younger than the age
    /// [`Mirror::refresh_by_age_in`] accepts, whatever is marked stale.
    pub(crate) fn is_young_in(&self, environment: &dyn Environment) -> Result<bool> {
        let max_age = configured_max_age(environment)?.unwrap_or(DEFAULT_MAX_AGE);
        let min_age = Duration::from_secs(max_age);
        Ok(is_recent(
            &self.refresh_state()?,
            environment.now(),
            min_age,
        ))
    }
}

impl Mirror {
    /// Brings the store up to date with GitHub and appends the cost to
    /// `refresh/<UTC day>.tsv` in the state directory.
    ///
    /// One refresh of a store asks GitHub at a time. Another one waits for it,
    /// up to [`Environment::refresh_wait`], and is [`Outcome::Skipped`] when the
    /// store is then recent enough. A first refresh that did not get its turn in
    /// that time may wait half a second more before it returns.
    ///
    /// # Errors
    ///
    /// Fails without a token, when GitHub cannot be reached or refuses a
    /// request, until the time a rate-limit answer named, during the pause
    /// after an outage (unless [`RefreshOptions::force`] is set), and when the
    /// store or the log cannot be written. The data of the store is then
    /// unchanged. When the store was filled before and a request was sent,
    /// [`Mirror::status`] names the time and the reason of the failure until a
    /// refresh succeeds.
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
        let lock = self.lock_on_disk(environment.refresh_wait())?;
        // Another refresh may have done the work meanwhile. The time is read
        // again too, else a refresh that began during the wait is in the future.
        let now = environment.now();
        let Some(stale) = self.due(options, now)? else {
            return Ok(skipped);
        };

        // Only a store that was never filled can be removed as unfilled.
        let first = !self.is_refreshed()?;

        let (host, owner, repo) = self.names();
        let (host, owner, repo) = (host.to_owned(), owner.to_owned(), repo.to_owned());
        let project_status = configured_project_status(environment)?;
        let (token, kind) = account::token(environment, options.account.as_deref(), &host, &owner)?;
        // Read under the lock: the refresh that was waited for may have been
        // refused.
        let record = limit::Record::new(self.root(), &host, &token);
        let api = environment.api(&host);
        if let Some(until) = record.until(environment.now()) {
            return Err(Error::Transport {
                url: api.rest,
                reason: format!("rate limit: no request before {}", rfc3339_of(until)),
            });
        }
        // Also read under the lock, for the same reason.
        let asked = environment.now();
        let pause = limit::Pause::read(self.root(), &host, asked);
        if !options.force
            && let Some(until) = pause.until(asked)
        {
            return Err(Error::Transport {
                url: api.rest,
                reason: format!("outage: no attempt before {}", rfc3339_of(until)),
            });
        }
        let alone = self.reads_marked_alone(options, &stale, now)?;
        let check = !alone && self.needs_check(now)?;
        let mut client = Client::new(api, token.clone(), &owner, &repo, project_status);
        let last_full = self.sync_state()?.last_full_resync;
        let mut trigger = trigger_of(options, &stale, last_full.as_deref());
        let fetched = if alone {
            self.fetch_marked(&mut client, stale)
        } else {
            self.fetch(&mut client, options.full, check, stale, &mut trigger, now)
        };
        let fetched = self.complete(&mut client, fetched);
        // A record that cannot be written changes nothing else.
        let waits = client.waits();
        let answered = environment.now();
        if let Some(until) = waits.iter().map(|wait| wait.end(answered)).max() {
            let _ = record.add(until);
        }
        // A rate-limit answer names its own time.
        if waits.is_empty() && fetched.as_ref().is_err_and(starts_pause) {
            let _ = pause.failed(answered);
        }
        // A failed refresh used quota too; its own error matters more.
        // A refused query costs no points, and the lists that would have were
        // not asked.
        let logged = if client.cost == Cost::default() && !(alone && client.sent) {
            Ok(())
        } else {
            self.log_cost(client.cost, client.charged, kind, trigger, now)
        };
        let applied = fetched.and_then(|(outcome, mut update)| {
            logged.map_err(Error::Log)?;
            if update.lists {
                update.refresh.last_refresh = Some(unix_seconds(now));
                update.refresh.poll_interval = client.poll_interval;
            }
            if !project_status {
                update.refresh.project_scope = ProjectScope::Present;
            } else if let Some(missing) = client.project_scope_missing {
                update.refresh.project_scope = update.refresh.project_scope.after(missing);
            }
            self.apply(&update)?;
            Ok(outcome)
        });
        let outcome = match applied {
            Ok(outcome) => outcome,
            Err(error) => {
                // A first refresh that fails leaves nothing behind, and one that
                // sent no request is not recorded. A record that cannot be
                // written changes nothing else.
                if !first && client.sent {
                    let _ = failure::write(self.path(), environment.now(), &error, &token);
                }
                return Err(error);
            }
        };
        failure::remove(self.path());
        // A full resync has its time in the store. Without the record the next
        // refresh checks again.
        if check && outcome == Outcome::Incremental {
            let _ = check::write(self.path(), now);
        }
        record.remove_passed(environment.now());
        pause.end();
        // Without the lock, a first refresh that failed may be removing this
        // store just now: that takes a moment, and the lock is free when it is
        // done. The limit was waited for already, so no second full wait.
        let _late = match lock {
            None if first => self.lock_refresh(environment.refresh_wait().min(REMOVAL_WAIT)),
            _ => None,
        };
        if !self.is_on_disk() {
            return Err(removed().into());
        }
        Ok(Refresh {
            outcome,
            cost: client.cost,
        })
    }

    /// Adds what every refresh reads after `fetched`, and says of a `301` that
    /// the repository moved. That may ask GitHub once more, so the waits and
    /// the cost of `client` are read afterwards.
    fn complete(
        &self,
        client: &mut Client<'_>,
        fetched: Result<(Outcome, Update)>,
    ) -> Result<(Outcome, Update)> {
        fetched
            .and_then(|(outcome, mut update)| {
                update.blockers = self.read_blockers(client, &update)?;
                if update.replace_all {
                    let etags = &mut update.state.etags;
                    update.milestones = read_milestones(client, &BTreeMap::new(), 0, etags)?;
                    update.labels = read_labels(client, &BTreeMap::new(), etags)?;
                }
                Ok((outcome, update))
            })
            .map_err(|error| client.name_move(error))
    }

    /// The refresh lock, waited for up to `wait`, of the store that is on disk:
    /// a first refresh that failed removes it, and it is then created again.
    fn lock_on_disk(&mut self, wait: Duration) -> Result<Option<RefreshLock>> {
        // Each further turn needs another removal in between.
        for _ in 0..3 {
            let lock = self.lock_refresh(wait);
            if self.is_on_disk() {
                return Ok(lock);
            }
            drop(lock);
            let (host, owner, repo) = self.names();
            *self = Self::open_in(self.root(), host, owner, repo)?;
        }
        Err(removed().into())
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

    /// Whether a refresh of the lists at `now` looks for removed issues and
    /// comments too.
    fn needs_check(&self, now: SystemTime) -> Result<bool> {
        let last_full = self.sync_state()?.last_full_resync;
        let last_check = check::read(self.path());
        Ok(is_check_due(
            last_check.as_deref(),
            last_full.as_deref(),
            now,
        ))
    }

    /// Whether a refresh at `now` reads the marked numbers alone: the marks
    /// are all that makes it due, and they name numbers. A copy that is young
    /// got its lists short enough ago.
    fn reads_marked_alone(
        &self,
        options: &RefreshOptions,
        marks: &Stale,
        now: SystemTime,
    ) -> Result<bool> {
        if options.force || options.full || marks.all {
            return Ok(false);
        }
        let last = self.sync_state()?.last_full_resync;
        Ok(is_recent(&self.refresh_state()?, now, options.min_age)
            && !is_full_resync_due(last.as_deref(), now))
    }

    /// Reads the marked issues and pull requests without the lists, so that the
    /// next refresh of those asks for every change since the last one that did;
    /// writes nothing.
    fn fetch_marked(&self, client: &mut Client<'_>, marks: Stale) -> Result<(Outcome, Update)> {
        let mut changed = Changed::default();
        self.add_marked(&marks, &mut changed)?;
        let Read {
            issues,
            pull_requests,
            removed,
        } = self.read_with_closed(client, &changed, &marks, &BTreeSet::new())?;
        let update = Update {
            issues,
            comments: Vec::new(),
            pull_requests,
            recounted: BTreeSet::new(),
            removed,
            milestones: None,
            labels: None,
            repository: None,
            blockers: BTreeMap::new(),
            replace_all: false,
            lists: false,
            state: self.sync_state()?,
            refresh: self.refresh_state()?,
            stale: marks,
        };
        Ok((Outcome::Incremental, update))
    }

    /// Adds the marked numbers as what the store knows them to be; one it does
    /// not know may be a new issue or a new pull request.
    fn add_marked(&self, marks: &Stale, changed: &mut Changed) -> Result<()> {
        for &number in &marks.numbers {
            let pull_request = self.pull_request_updated_at(number)?.is_some();
            if !pull_request {
                changed.issues.insert(number);
            }
            if pull_request || self.updated_at(number)?.is_none() {
                changed.pull_requests.insert(number);
            }
        }
        Ok(())
    }

    /// Reads the `changed` issues and pull requests, and the issues that a
    /// marked pull request that is merged closes: the merge of one the store
    /// did not have marks its number alone, the issues it closed are known just
    /// now, and an event may not name them yet. Also finds what GitHub no
    /// longer has of them and of the `unlisted` numbers, and reads the issues
    /// linked to that.
    fn read_with_closed(
        &self,
        client: &mut Client<'_>,
        changed: &Changed,
        marks: &Stale,
        unlisted: &BTreeSet<u64>,
    ) -> Result<Read> {
        let (mut issues, pull_requests) = read_listed(client, changed)?;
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
        issues.extend(client.issues(&closed.iter().copied().collect::<Vec<_>>())?);

        let mut asked: BTreeSet<u64> = closed;
        asked.extend(&changed.issues);
        asked.extend(&changed.pull_requests);
        asked.extend(unlisted);
        let read: BTreeSet<u64> = issues
            .iter()
            .map(|issue| issue.number)
            .chain(pull_requests.iter().map(|pull| pull.number))
            .collect();
        let removed = self.find_removed(client, asked.difference(&read))?;
        // Their links changed on GitHub, which may not have told otherwise.
        let mut linked = self.linked_to(&removed)?;
        linked.retain(|number| !removed.contains(number) && !read.contains(number));
        issues.extend(client.issues(&linked.into_iter().collect::<Vec<_>>())?);
        Ok(Read {
            issues,
            pull_requests,
            removed,
        })
    }

    /// Which of the `unread` numbers, which GraphQL did not know or not list,
    /// the store holds and GitHub no longer has. A number the store does not hold
    /// may be a new one, and is not asked for.
    fn find_removed<'a>(
        &self,
        client: &mut Client<'_>,
        unread: impl Iterator<Item = &'a u64>,
    ) -> Result<BTreeSet<u64>> {
        let mut removed = BTreeSet::new();
        for &number in unread {
            let held = self.updated_at(number)?.is_some()
                || self.pull_request_updated_at(number)?.is_some();
            if held && client.is_gone(number)? {
                removed.insert(number);
            }
        }
        Ok(removed)
    }

    /// Compares the store, with the `changed` comments this refresh will add to
    /// it, with what GitHub lists.
    fn check(&self, client: &mut Client<'_>, changed: &[Comment]) -> Result<Differences> {
        // Before the listing: a number stored meanwhile may be newer than it.
        let held = self.numbers()?;
        let comments = self.comment_issues()?;
        let listing = client.listing()?;
        Ok(Differences {
            unlisted: unlisted(&held, &listing.numbers),
            recounted: recounted(comments, changed, &listing.comments),
        })
    }

    /// Reads what changed, and with `check` also looks for removed issues, pull
    /// requests and comments unless everything is read; writes nothing. Sets
    /// `trigger` when a full resync runs for a cause that [`trigger_of`] cannot
    /// know.
    fn fetch(
        &self,
        client: &mut Client<'_>,
        full: bool,
        check: bool,
        marks: Stale,
        trigger: &mut Trigger,
        now: SystemTime,
    ) -> Result<(Outcome, Update)> {
        let state = self.sync_state()?;
        let refresh = self.refresh_state()?;
        let last = state.last_full_resync.as_deref();
        // The quota is asked for only when the age alone calls for a full resync.
        let asked_for = full || marks.all;
        if asked_for
            || is_full_resync_due(last, now) && !(may_wait(last, now) && client.is_quota_low()?)
        {
            // A first sync and one that was asked for keep their cause.
            if !asked_for && last.is_some() {
                *trigger = Trigger::ResyncDue;
            }
            let events = ask(client, |client, etags| {
                read_events(client, &state, refresh.last_event_id, true, etags)
            });
            client.join(&events.client);
            return fetch_all(client, &events.answer?, events.etags, &refresh, marks, now);
        }
        let known_milestones = self.stored_milestones()?.len();
        let lists = read_lists(client, &state, &refresh, known_milestones)?;
        if !lists.events.complete {
            // The other lists are read again, in full.
            *trigger = Trigger::IncompleteEvents;
            return fetch_all(
                client,
                &lists.events,
                lists.event_etags,
                &refresh,
                marks,
                now,
            );
        }

        let mut comments = lists.comments;
        let Differences {
            unlisted,
            recounted,
        } = if check {
            self.check(client, &comments)?
        } else {
            Differences::default()
        };
        // What the list had of these is older than what is read now, and may
        // name a comment deleted since.
        comments.retain(|comment| !recounted.contains(&comment.issue));
        for &number in &recounted {
            comments.extend(issue_comments(&client.comments_of(number)?)?);
        }
        let mut changed = lists.events.changed;
        self.add_differing(&lists.issues.items, &mut changed)?;
        // A marked number is read even when neither request names it.
        self.add_marked(&marks, &mut changed)?;
        let Read {
            issues,
            pull_requests,
            removed,
        } = self.read_with_closed(client, &changed, &marks, &unlisted)?;
        let mut etags = lists.event_etags;
        etags.extend(lists.other_etags);
        // GraphQL may answer with an older state than the list had, or not
        // know a listed number yet. The next refresh must get the list again,
        // not a 304, to read it once more.
        let read = issues
            .iter()
            .map(|issue| (issue.number, false, issue.updated_at.as_str()))
            .chain(
                pull_requests
                    .iter()
                    .map(|pull| (pull.number, true, pull.updated_at.as_str())),
            );
        if is_behind(&changed, read, &lists.issues.items) {
            etags.remove(&lists.issues.url);
        }
        let update = Update {
            issues,
            comments,
            pull_requests,
            recounted,
            removed,
            milestones: lists.milestones,
            labels: lists.labels,
            repository: None,
            blockers: BTreeMap::new(),
            replace_all: false,
            lists: true,
            state: SyncState {
                since: lists.issues.since,
                etags,
                last_full_resync: state.last_full_resync,
            },
            refresh: RefreshState {
                last_event_id: lists.events.last_id,
                comments_since: lists.comments_since,
                ..refresh
            },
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
            let replaced = update
                .issues
                .iter()
                .map(|issue| issue.number)
                .chain(update.removed.iter().copied())
                .collect();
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
        // A read of marked numbers asks for the blockers of the issues it read;
        // the others keep their state until the next refresh of the lists.
        let of_read: BTreeSet<&IssueRef> = update
            .issues
            .iter()
            .filter(|issue| issue.state == State::Open)
            .flat_map(|issue| &issue.blocked_by)
            .collect();
        let mut kept = BTreeMap::new();
        let wanted = wanted
            .into_iter()
            .filter_map(|blocker| {
                let previous = stored.remove(&blocker);
                if update.lists || of_read.contains(&blocker) {
                    return Some((blocker, previous));
                }
                kept.extend(previous.map(|state| (blocker, state)));
                None
            })
            .collect();
        let mut states = read_blocker_states(client, wanted)?;
        states.extend(kept);
        Ok(states)
    }

    /// Adds the listed issues and pull requests that differ from their copy.
    fn add_differing(&self, listed: &[Listed], changed: &mut Changed) -> Result<()> {
        for item in listed {
            let updated_at = Some(item.updated_at.as_str());
            if item.pull_request {
                if self.pull_request_updated_at(item.number)?.as_deref() != updated_at {
                    changed.pull_requests.insert(item.number);
                }
            } else if self.updated_at(item.number)?.as_deref() != updated_at {
                changed.issues.insert(item.number);
            }
        }
        Ok(())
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
        let time = rfc3339(SystemTime::now());
        let _ = self.append_log("query", &time, &format!("{interface}\t{name}"));
    }

    /// Appends the `gh` call `command` that the wrapper answered from this copy
    /// to the query log, with the interface `gh`. `time` is that of its line in
    /// the call log. A log that cannot be written is skipped.
    pub(crate) fn log_gh_answer(&self, time: &str, command: &str) {
        let _ = self.append_log("query", time, &format!("gh\t{command}"));
    }

    fn log_cost(
        &self,
        cost: Cost,
        charged: Charged,
        kind: &str,
        trigger: Trigger,
        now: SystemTime,
    ) -> io::Result<()> {
        // New columns come last: the columns before keep their meaning.
        let columns = format!(
            "{}\t{}\t{}\t{}\t{kind}\t{}\t{}\t{}",
            cost.rest_calls,
            cost.graphql_points,
            cost.rest_not_modified,
            charged.column(),
            Count::columns(cost.core),
            Count::columns(cost.graphql),
            trigger.name()
        );
        self.append_log("refresh", &rfc3339(now), &columns)
    }

    /// Appends the time, the repository and `columns` to `<log>/<UTC day>.tsv`
    /// in the state directory, in one write, so that parallel lines do not mix.
    fn append_log(&self, log: &str, time: &str, columns: &str) -> io::Result<()> {
        let (host, owner, repo) = self.names();
        let directory = self.root().join(log);
        fs::create_dir_all(&directory)?;
        let line = format!("{time}\t{host}/{owner}/{repo}\t{columns}\n");
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(directory.join(format!("{}.tsv", &time[..10])))?
            .write_all(line.as_bytes())
    }
}

/// The store was removed while it was refreshed.
fn removed() -> crate::store::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "the store was removed during the refresh",
    )
    .into()
}

/// The numbers to read again.
#[derive(Default)]
struct Changed {
    issues: BTreeSet<u64>,
    pull_requests: BTreeSet<u64>,
}

/// How the store differs from what the daily check listed.
#[derive(Default)]
struct Differences {
    /// Numbers the store holds and GitHub does not list.
    unlisted: BTreeSet<u64>,
    /// Issues that have another number of comments than the store holds.
    recounted: BTreeSet<u64>,
}

/// What [`Mirror::read_with_closed`] found.
struct Read {
    issues: Vec<Issue>,
    pull_requests: Vec<PullRequest>,
    /// Numbers the store holds and GitHub no longer has.
    removed: BTreeSet<u64>,
}

/// An issue or pull request of the REST list.
struct Listed {
    number: u64,
    updated_at: String,
    pull_request: bool,
}

struct ChangedIssues {
    /// Under which its `ETag` is kept.
    url: String,
    items: Vec<Listed>,
    /// The new watermark.
    since: Option<String>,
}

struct Events {
    /// The issues and pull requests the new events name.
    changed: Changed,
    last_id: Option<u64>,
    /// Whether every event since the last refresh was read.
    complete: bool,
}

/// What the five requests of an incremental refresh answered.
struct Lists {
    events: Events,
    event_etags: BTreeMap<String, String>,
    issues: ChangedIssues,
    comments: Vec<Comment>,
    comments_since: Option<String>,
    /// `None` when they did not change.
    milestones: Option<Vec<MilestoneInfo>>,
    /// `None` when they did not change.
    labels: Option<Vec<Label>>,
    /// Of every list but the events.
    other_etags: BTreeMap<String, String>,
}

/// Reads the events, the changed issues, the changed comments, the milestones
/// and the labels at the same time. When some fail, all are waited for and the
/// first error in this order is returned; `client` has the cost of all.
///
/// A change made while they run may be in one answer and not in another. None is
/// lost: each watermark comes from the answer of its own list alone, so what a
/// list did not have yet, the next refresh gets from it.
fn read_lists(
    client: &mut Client<'_>,
    state: &SyncState,
    refresh: &RefreshState,
    known_milestones: usize,
) -> Result<Lists> {
    let shared = &*client;
    let (events, issues, comments, milestones, labels) = thread::scope(|scope| {
        let issues =
            scope.spawn(|| ask(shared, |client, etags| read_changed(client, state, etags)));
        let comments = scope.spawn(|| {
            ask(shared, |client, etags| {
                read_changed_comments(client, state, refresh.comments_since.as_deref(), etags)
            })
        });
        let milestones = scope.spawn(|| {
            ask(shared, |client, etags| {
                read_milestones(client, &state.etags, known_milestones, etags)
            })
        });
        let labels = scope.spawn(|| {
            ask(shared, |client, etags| {
                read_labels(client, &state.etags, etags)
            })
        });
        let events = ask(shared, |client, etags| {
            read_events(client, state, refresh.last_event_id, false, etags)
        });
        (
            events,
            joined(issues),
            joined(comments),
            joined(milestones),
            joined(labels),
        )
    });
    // The cost of all counts, also when one of them failed.
    client.join(&events.client);
    client.join(&issues.client);
    client.join(&comments.client);
    client.join(&milestones.client);
    client.join(&labels.client);

    let event_answer = events.answer?;
    let issue_answer = issues.answer?;
    let (comment_answer, comments_since) = comments.answer?;
    let milestone_answer = milestones.answer?;
    let label_answer = labels.answer?;
    let mut other_etags = issues.etags;
    other_etags.extend(comments.etags);
    other_etags.extend(milestones.etags);
    other_etags.extend(labels.etags);
    Ok(Lists {
        events: event_answer,
        event_etags: events.etags,
        issues: issue_answer,
        comments: comment_answer,
        comments_since,
        milestones: milestone_answer,
        labels: label_answer,
        other_etags,
    })
}

/// Reads the `changed` issues and pull requests at the same time. When one
/// fails, the other one is waited for, and the error of the issues comes first;
/// `client` has the cost of both.
fn read_listed(
    client: &mut Client<'_>,
    changed: &Changed,
) -> Result<(Vec<Issue>, Vec<PullRequest>)> {
    let issue_numbers: Vec<u64> = changed.issues.iter().copied().collect();
    let pull_numbers: Vec<u64> = changed.pull_requests.iter().copied().collect();
    let mut other = client.sibling();
    // The issues are read with `client` itself: it keeps what their queries
    // learn about the scope for the Projects.
    let (issues, pull_requests) = thread::scope(|scope| {
        let pull_requests = scope.spawn(|| other.pull_requests(&pull_numbers));
        (client.issues(&issue_numbers), joined(pull_requests))
    });
    client.join(&other);
    Ok((issues?, pull_requests?))
}

/// Asks for the state of each of the `wanted` blockers, given with the stored
/// one, up to [`BLOCKER_READS`] at once; one the token cannot read is left out.
/// After a failure no further one is asked for, those asked already are waited
/// for, and the error of the first one in the order of `wanted` is returned;
/// `client` has the cost of all.
fn read_blocker_states<'a>(
    client: &mut Client<'a>,
    wanted: Vec<(IssueRef, Option<BlockerState>)>,
) -> Result<BTreeMap<IssueRef, BlockerState>> {
    let threads = wanted.len().min(BLOCKER_READS);
    let queue = Mutex::new(wanted.into_iter().enumerate());
    let failed = AtomicBool::new(false);
    let work = |mut client: Client<'a>| {
        let mut answers = Vec::new();
        while !failed.load(Ordering::SeqCst) {
            // A statement of its own: the queue is free during the request.
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((index, (blocker, previous))) = next else {
                break;
            };
            let answer = client.blocker_state(&blocker, previous);
            failed.fetch_or(answer.is_err(), Ordering::SeqCst);
            answers.push((index, blocker, answer));
        }
        (client, answers)
    };
    let done: Vec<_> = thread::scope(|scope| {
        let threads: Vec<_> = (0..threads)
            .map(|_| {
                let sibling = client.sibling();
                scope.spawn(|| work(sibling))
            })
            .collect();
        threads.into_iter().map(joined).collect()
    });
    let mut answers = Vec::new();
    for (sibling, more) in done {
        client.join(&sibling);
        answers.extend(more);
    }
    answers.sort_by_key(|(index, ..)| *index);
    let mut states = BTreeMap::new();
    for (_, blocker, answer) in answers {
        states.extend(answer?.map(|state| (blocker, state)));
    }
    Ok(states)
}

/// The answer to one read, with its `ETag`s and the client that has its cost.
struct Asked<'a, T> {
    answer: Result<T>,
    etags: BTreeMap<String, String>,
    client: Client<'a>,
}

/// Runs `read` with a client and `ETag`s of its own.
fn ask<'a, T>(
    client: &Client<'a>,
    read: impl FnOnce(&mut Client<'a>, &mut BTreeMap<String, String>) -> Result<T>,
) -> Asked<'a, T> {
    let mut client = client.sibling();
    let mut etags = BTreeMap::new();
    let answer = read(&mut client, &mut etags);
    Asked {
        answer,
        etags,
        client,
    }
}

/// The result of a thread; a panic in it goes on in this one.
fn joined<T>(thread: thread::ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|payload| panic::resume_unwind(payload))
}

/// Reads all issues, pull requests and comments. The `events` were read before
/// them, so that a change in between is seen next time.
fn fetch_all(
    client: &mut Client<'_>,
    events: &Events,
    etags: BTreeMap<String, String>,
    refresh: &RefreshState,
    marks: Stale,
    now: SystemTime,
) -> Result<(Outcome, Update)> {
    let All {
        issues: all,
        pull_requests,
        comments,
        comments_since,
    } = read_all(client)?;
    // The next refresh lists the pull requests with this watermark too, so it
    // must not be newer than the start of their read. `None`, no issue yet, is
    // the oldest.
    let since = all.newest.min(pull_requests.newest);
    let update = Update {
        issues: all.issues,
        comments,
        pull_requests: pull_requests.pull_requests,
        recounted: BTreeSet::new(),
        removed: BTreeSet::new(),
        milestones: None,
        labels: None,
        repository: all.repository,
        blockers: BTreeMap::new(),
        replace_all: true,
        lists: true,
        state: SyncState {
            since,
            etags,
            last_full_resync: Some(rfc3339(now)),
        },
        refresh: RefreshState {
            last_event_id: events.last_id,
            comments_since,
            ..*refresh
        },
        stale: marks,
    };
    Ok((Outcome::Full, update))
}

/// What the three reads of a full resync answered.
struct All {
    issues: AllIssues,
    pull_requests: AllPullRequests,
    comments: Vec<Comment>,
    comments_since: Option<String>,
}

/// Reads all issues, pull requests and comments at the same time. When some
/// fail, all are waited for and the first error in this order is returned;
/// `client` has the cost of all.
fn read_all(client: &mut Client<'_>) -> Result<All> {
    let mut pulls = client.sibling();
    let mut others = client.sibling();
    // The issues are read with `client` itself: it keeps what their queries
    // learn about the scope for the Projects.
    let (issues, pull_requests, comments) = thread::scope(|scope| {
        let pull_requests = scope.spawn(|| pulls.all_pull_requests());
        let comments = scope.spawn(|| all_comments(&mut others));
        (client.all_issues(), joined(pull_requests), joined(comments))
    });
    // The cost of all counts, also when one of them failed.
    client.join(&pulls);
    client.join(&others);
    let issues = issues?;
    let pull_requests = pull_requests?;
    let (comments, comments_since) = comments?;
    Ok(All {
        issues,
        pull_requests,
        comments,
        comments_since,
    })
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
    let url = client.repository_url(&format!("issues/events?per_page={CHANGE_PAGE}"));
    let stored = state.etags.get(&url);
    let mut events = Events {
        changed: Changed::default(),
        last_id,
        complete: true,
    };
    let mut page = client.get(Route::Events, &url, stored.map(String::as_str))?;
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
                page = client.get(Route::Events, &next, None)?;
            }
            next => {
                events.complete = reached || next.is_none();
                break;
            }
        }
    }
    Ok(events)
}

/// The issues and pull requests listed since the watermark, and the new one.
fn read_changed(
    client: &mut Client<'_>,
    state: &SyncState,
    etags: &mut BTreeMap<String, String>,
) -> Result<ChangedIssues> {
    // Newest first: any change shows on the first page, which has the ETag.
    let mut path = format!("issues?state=all&sort=updated&direction=desc&per_page={CHANGE_PAGE}");
    if let Some(since) = &state.since {
        path.push_str("&since=");
        path.push_str(since);
    }
    let url = client.repository_url(&path);
    let stored = state.etags.get(&url);
    let mut changed = ChangedIssues {
        url: url.clone(),
        items: Vec::new(),
        since: state.since.clone(),
    };
    let (mut items, etag, next) =
        match client.get(Route::Issues, &url, stored.map(String::as_str))? {
            Page::NotModified => {
                etags.extend(stored.map(|etag| (url, etag.clone())));
                return Ok(changed);
            }
            Page::Modified { items, etag, next } => (items, etag, next),
        };
    let paged = next.is_some();
    client.rest_of(Route::Issues, &mut items, next)?;
    for item in &items {
        let (Some(number), Some(updated_at)) =
            (item["number"].as_u64(), item["updated_at"].as_str())
        else {
            return Err(Error::Response(format!("{url} listed an incomplete issue")));
        };
        changed.items.push(Listed {
            number,
            updated_at: updated_at.to_owned(),
            pull_request: is_pull_request(item),
        });
    }
    changed.since = watermark(state.since.as_deref(), &items, paged).map(str::to_owned);
    // An ETag belongs to one URL: a moved watermark asks another one.
    if changed.since == state.since {
        etags.extend(etag.map(|etag| (url, etag)));
    }
    Ok(changed)
}

/// Whether one of the `listed` is older in `read` (number, pull request,
/// `updated_at`) than the list said, or was `asked` for and is not in it.
fn is_behind<'a>(
    asked: &Changed,
    read: impl Iterator<Item = (u64, bool, &'a str)>,
    listed: &[Listed],
) -> bool {
    let read: BTreeMap<_, _> = read
        .map(|(number, pull_request, updated_at)| ((number, pull_request), updated_at))
        .collect();
    listed.iter().any(|item| {
        match read.get(&(item.number, item.pull_request)) {
            // Timestamps of one format sort as text.
            Some(updated_at) => *updated_at < item.updated_at.as_str(),
            None if item.pull_request => asked.pull_requests.contains(&item.number),
            None => asked.issues.contains(&item.number),
        }
    })
}

/// All milestones, or `None` when every page of the stored ones is
/// unchanged since the `ETag`s `stored`, when the copy had `known` of them.
fn read_milestones(
    client: &mut Client<'_>,
    stored: &BTreeMap<String, String>,
    known: usize,
    etags: &mut BTreeMap<String, String>,
) -> Result<Option<Vec<MilestoneInfo>>> {
    let url = |client: &Client<'_>, page| {
        client.repository_url(&format!(
            "milestones?state=all&per_page={SHORT_LIST_PAGE}&page={page}"
        ))
    };
    // A full page is followed by another one, so that one added after it is
    // seen although no earlier page changes.
    let pages = known / SHORT_LIST_PAGE + 1;
    let items = read_short_list(client, Route::Milestones, url, stored, pages, etags)?;
    items
        .map(|items| items.iter().map(github::milestone).collect())
        .transpose()
}

/// All labels of the repository, or `None` when every page is unchanged since
/// the `ETag`s `stored`. The store has no list of them, so the `ETag`s say how
/// many pages there were.
fn read_labels(
    client: &mut Client<'_>,
    stored: &BTreeMap<String, String>,
    etags: &mut BTreeMap<String, String>,
) -> Result<Option<Vec<Label>>> {
    let url = |client: &Client<'_>, page| {
        client.repository_url(&format!("labels?per_page={SHORT_LIST_PAGE}&page={page}"))
    };
    let pages = (1..=stored.len())
        .take_while(|&page| stored.contains_key(&url(client, page)))
        .count();
    let items = read_short_list(client, Route::Labels, url, stored, pages, etags)?;
    items
        .map(|items| items.iter().map(github::listed_label).collect())
        .transpose()
}

/// Every item of a list without a watermark, whose page `n` has the address
/// `url(n)`, or `None` when its `pages` pages are unchanged since the `ETag`s
/// `stored`. It ends with a page that is not full, maybe an empty one.
fn read_short_list<'a>(
    client: &mut Client<'a>,
    route: Route,
    url: impl Fn(&Client<'a>, usize) -> String,
    stored: &BTreeMap<String, String>,
    pages: usize,
    etags: &mut BTreeMap<String, String>,
) -> Result<Option<Vec<Value>>> {
    let mut conditional = true;
    let mut items = Vec::new();
    // The `ETag` of each page, `None` for a page that came without one.
    let mut answered = BTreeMap::new();
    let mut page = 1;
    let changed = loop {
        let url = url(client, page);
        let etag = stored.get(&url).filter(|_| conditional);
        match client.get(route, &url, etag.map(String::as_str))? {
            Page::NotModified => {
                let Some(etag) = etag else {
                    return Err(Error::Response(format!("{url} answered 304 unasked")));
                };
                answered.insert(url, Some(etag.clone()));
                if page >= pages {
                    break None;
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
                answered.insert(url, etag);
                let last = more.len() < SHORT_LIST_PAGE;
                items.extend(more);
                if last {
                    break Some(items);
                }
            }
        }
        page += 1;
    };
    // All or none: a page without one would not be asked for again while the
    // pages before it are unchanged.
    let answered: Option<BTreeMap<_, _>> = answered
        .into_iter()
        .map(|(url, etag)| Some((url, etag?)))
        .collect();
    etags.extend(answered.into_iter().flatten());
    Ok(changed)
}

/// All comments of the issues, and the watermark for the next refresh.
fn all_comments(client: &mut Client<'_>) -> Result<(Vec<Comment>, Option<String>)> {
    // Newest first, so that a comment written meanwhile shifts none past a page.
    let url = client.repository_url("issues/comments?sort=created&direction=desc&per_page=100");
    let Page::Modified {
        mut items, next, ..
    } = client.get(Route::Comments, &url, None)?
    else {
        return Err(Error::Response(format!("{url} answered 304 unasked")));
    };
    // Of the first page only: a later page may hold an edit made during the
    // listing, and a newer watermark would skip other edits made until then.
    let since = newest_update(&items).map(str::to_owned);
    client.rest_of(Route::Comments, &mut items, next)?;
    Ok((issue_comments(&items)?, since))
}

/// The comments written or edited since the watermark `since`, and the new one.
fn read_changed_comments(
    client: &mut Client<'_>,
    state: &SyncState,
    since: Option<&str>,
    etags: &mut BTreeMap<String, String>,
) -> Result<(Vec<Comment>, Option<String>)> {
    // Newest first: any change shows on the first page, which has the ETag.
    let mut path = "issues/comments?sort=updated&direction=desc&per_page=100".to_owned();
    if let Some(since) = since {
        path.push_str("&since=");
        path.push_str(since);
    }
    let url = client.repository_url(&path);
    let stored = state.etags.get(&url);
    let (mut items, etag, next) =
        match client.get(Route::Comments, &url, stored.map(String::as_str))? {
            Page::NotModified => {
                etags.extend(stored.map(|etag| (url, etag.clone())));
                return Ok((Vec::new(), since.map(str::to_owned)));
            }
            Page::Modified { items, etag, next } => (items, etag, next),
        };
    let paged = next.is_some();
    client.rest_of(Route::Comments, &mut items, next)?;
    let newest = watermark(since, &items, paged);
    if newest == since {
        // An ETag belongs to one URL: a moved watermark asks another one.
        etags.extend(etag.map(|etag| (url, etag)));
    }
    Ok((issue_comments(&items)?, newest.map(str::to_owned)))
}

/// The watermark of a list after its answer `items`. It moves only when the
/// answer had a second page: else the next refresh asks the same URL, whose
/// `ETag` answers for free when nothing changed.
fn watermark<'a>(since: Option<&'a str>, items: &'a [Value], paged: bool) -> Option<&'a str> {
    if paged {
        newest_update(items).max(since)
    } else {
        since
    }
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

/// Why a refresh runs, as far as it is known before GitHub is asked: with
/// several causes, a full resync wins over forced, forced over marked and
/// marked over age. A copy without a full resync, a new one or one a migration
/// reset, gets its first sync.
fn trigger_of(options: &RefreshOptions, marks: &Stale, last_full: Option<&str>) -> Trigger {
    if last_full.is_none() {
        Trigger::FirstSync
    } else if options.full {
        Trigger::Full
    } else if marks.all {
        Trigger::AllMarked
    } else if options.force {
        Trigger::Forced
    } else if !marks.is_empty() {
        Trigger::Marked
    } else {
        Trigger::MaxAge
    }
}

fn is_full_resync_due(last: Option<&str>, now: SystemTime) -> bool {
    let Some(last) = last else {
        return true;
    };
    // Timestamps of one format sort as text.
    last <= before(now, FULL_RESYNC_AFTER).as_str() || last > rfc3339(now).as_str()
}

/// Whether a check for removed issues, pull requests and comments is due:
/// neither the last check nor the last full resync, which finds them too, is
/// younger than [`CHECK_AFTER`]. A time in the future is a clock that was set back.
fn is_check_due(last_check: Option<&str>, last_full: Option<&str>, now: SystemTime) -> bool {
    let (oldest, newest) = (before(now, CHECK_AFTER), rfc3339(now));
    // Timestamps of one format sort as text.
    !last_check
        .into_iter()
        .chain(last_full)
        .any(|last| last > oldest.as_str() && last <= newest.as_str())
}

/// The numbers of the copy, `held` before GitHub was asked, that are not among
/// those it `listed`: the candidates for a removal.
fn unlisted(held: &BTreeSet<u64>, listed: &BTreeSet<u64>) -> BTreeSet<u64> {
    held.difference(listed).copied().collect()
}

/// The issues that GitHub `listed` with another number of comments than the copy
/// has once the `changed` ones are in it. `held` has the issue of each stored
/// comment by the id of the comment.
fn recounted(
    mut held: BTreeMap<u64, u64>,
    changed: &[Comment],
    listed: &BTreeMap<u64, u64>,
) -> BTreeSet<u64> {
    held.extend(changed.iter().map(|comment| (comment.id, comment.issue)));
    let mut counts: BTreeMap<u64, u64> = BTreeMap::new();
    for issue in held.into_values() {
        *counts.entry(issue).or_default() += 1;
    }
    listed
        .iter()
        .filter(|(issue, count)| counts.get(issue).copied().unwrap_or(0) != **count)
        .map(|(&issue, _)| issue)
        .collect()
}

/// Whether a due full resync may wait for quota. Not the first one, not the one
/// a migration forces (both have no `last`), not after the clock was set back,
/// and not when the last one is more than [`FULL_RESYNC_LATEST`] old.
fn may_wait(last: Option<&str>, now: SystemTime) -> bool {
    last.is_some_and(|last| {
        last >= before(now, FULL_RESYNC_LATEST).as_str() && last <= rfc3339(now).as_str()
    })
}

/// The time `age` before `now`, as pinax prints it.
fn before(now: SystemTime, age: Duration) -> String {
    rfc3339(now.checked_sub(age).unwrap_or(UNIX_EPOCH))
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// [`rfc3339`] of a Unix time.
pub(crate) fn rfc3339_of(seconds: u64) -> String {
    rfc3339(UNIX_EPOCH + Duration::from_secs(seconds))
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

    /// 2026-12-20T12:00:00Z
    fn noon() -> SystemTime {
        UNIX_EPOCH + Duration::from_hours(499_380)
    }

    #[test]
    fn a_full_resync_is_due_after_7_days_and_waits_until_9() {
        for (last, due, waits) in [
            (None, true, false),
            (Some("2026-12-20T12:00:00Z"), false, true),
            (Some("2026-12-13T12:00:01Z"), false, true),
            (Some("2026-12-13T12:00:00Z"), true, true),
            (Some("2026-12-11T12:00:00Z"), true, true),
            (Some("2026-12-11T11:59:59Z"), true, false),
            // A clock that was set back.
            (Some("2026-12-20T12:00:01Z"), true, false),
        ] {
            assert_eq!(is_full_resync_due(last, noon()), due, "{last:?}");
            assert_eq!(may_wait(last, noon()), waits, "{last:?}");
        }
    }

    #[test]
    fn a_check_is_due_24_hours_after_the_last_check_or_full_resync() {
        let old = Some("2026-12-15T00:00:00Z");
        let day = Some("2026-12-19T12:00:00Z");
        let young = Some("2026-12-19T12:00:01Z");
        let future = Some("2026-12-20T12:00:01Z");
        for (check, full, due) in [
            (None, None, true),
            (None, young, false),
            (None, day, true),
            (young, old, false),
            (day, old, true),
            (old, young, false),
            (future, old, true),
            (future, young, false),
            // A damaged record.
            (Some(""), old, true),
            (Some("not a time"), old, true),
        ] {
            assert_eq!(is_check_due(check, full, noon()), due, "{check:?} {full:?}");
        }
    }

    #[test]
    fn only_held_numbers_that_are_not_listed_are_candidates() {
        let set = |numbers: &[u64]| numbers.iter().copied().collect::<BTreeSet<_>>();

        assert_eq!(unlisted(&set(&[1, 2, 3]), &set(&[1, 3, 9])), set(&[2]));
        assert_eq!(unlisted(&set(&[1, 2]), &set(&[1, 2])), set(&[]));
        assert_eq!(unlisted(&set(&[]), &set(&[1])), set(&[]));
        assert_eq!(unlisted(&set(&[1, 2]), &set(&[])), set(&[1, 2]));
    }

    #[test]
    fn an_issue_is_recounted_when_its_number_of_comments_differs() {
        let changed = |id, issue| Comment {
            id,
            issue,
            author: None,
            author_association: "NONE".to_owned(),
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            updated_at: "2026-12-01T00:00:00Z".to_owned(),
            body: String::new(),
        };
        // Issue 1 has the comments 10 and 11, issue 2 has 20.
        let held = [(10, 1), (11, 1), (20, 2)];
        for (case, changed, listed, expected) in [
            ("the same", vec![], vec![(1, 2), (2, 1), (3, 0)], vec![]),
            ("one deleted", vec![], vec![(1, 1), (2, 1)], vec![1]),
            ("all deleted", vec![], vec![(1, 0), (2, 0)], vec![1, 2]),
            ("one unseen", vec![], vec![(1, 2), (2, 1), (3, 1)], vec![3]),
            ("a new one", vec![changed(12, 1)], vec![(1, 3)], vec![]),
            ("an edited one", vec![changed(11, 1)], vec![(1, 2)], vec![]),
            (
                "one deleted and one new",
                vec![changed(12, 1)],
                vec![(1, 2)],
                vec![1],
            ),
            ("an issue that is not listed", vec![], vec![(2, 1)], vec![]),
        ] {
            assert_eq!(
                recounted(held.into(), &changed, &listed.into_iter().collect()),
                expected.into_iter().collect(),
                "{case}"
            );
        }
    }
}
