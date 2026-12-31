//! Who uses the quota: one UTC day of the call log of the wrapper and of the
//! refresh log of the mirror, as `github-quota report` shows the former, and
//! with the query log what the mirror answered for that cost, and from the
//! `errors.log` of the wrapper the writes it could not mark stale.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use serde::Serialize;

use crate::status::LoggedCount;
use crate::store::{Mirror, state_directory, store_names};
use crate::sync::rfc3339;
use crate::wrapper;

/// Subcommands `gh` serves with GraphQL.
const GRAPHQL_CALLS: [&str; 6] = [
    "pr view",
    "pr list",
    "pr checks",
    "issue view",
    "issue list",
    "repo view",
];
/// Command groups `gh` serves with REST, besides `api <route>`.
const REST_GROUPS: [&str; 3] = ["run", "release", "label"];
/// What the call log writes for an empty column: no agent, no process name.
const EMPTY: &str = "-";

/// From how many calls of one day without a copy a repository gets one.
pub const MISSING_CALLS: u64 = 5;
/// The call log has no host: its repositories are taken to be of this one.
const MISSING_HOST: &str = "github.com";

/// Why there is no report.
#[derive(Debug)]
pub enum Error {
    /// Not a day of the form `YYYY-MM-DD`.
    NotADate(String),
    /// A log is there but cannot be read.
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADate(day) => write!(f, "not a date: {day}"),
            Self::Io(error) => write!(f, "log file: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::NotADate(_) => None,
        }
    }
}

/// One UTC day. Its [`fmt::Display`] is the text report; `schema/report.schema.json`
/// describes its JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub day: String,
    pub calls: Calls,
    pub mirror: Refreshes,
    /// The windows the refreshes of the day saw, by the kind of the token, the
    /// resource and the reset time.
    pub windows: Vec<Window>,
    pub answers: Answers,
    /// What each repository cost and answered, by name; the `gh` answers
    /// without a recorded repository last.
    pub repositories: Vec<RepositoryUse>,
    /// The refreshes of the day by why they ran, in the order of [`Trigger`],
    /// those without a known trigger last.
    pub triggers: Vec<TriggerUse>,
    pub not_mirrored: NotMirrored,
    pub not_cached: NotCached,
    pub not_marked: NotMarked,
    /// The hours with a call, a refresh or an answer, in order.
    pub hours: Vec<Hour>,
}

/// The `gh` calls by the quota they draw on. The mirror is not in them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Calls {
    pub total: u64,
    pub rest: u64,
    pub graphql: u64,
    pub other: u64,
    pub cache: CacheResults,
    pub quota: Quota,
    pub saved: Saved,
}

/// The quota the calls cost, estimated from the call log: a `hit`, `mirror` or
/// `revalidated` call and `api rate_limit` cost nothing, any other call of a class costs 1. The real GraphQL cost
/// of a call is not in the log, so its points are a floor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Quota {
    /// REST requests against the core limit, search requests excluded.
    pub rest_requests: u64,
    /// GraphQL points, at least 1 per call (an estimate).
    pub graphql_points: u64,
    /// Requests against the separate search limit.
    pub search_requests: u64,
}

/// The calls that cost no quota thanks to the cache or the mirror.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Saved {
    pub calls: u64,
    pub cache_hit: u64,
    pub mirror: u64,
    pub revalidated: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CacheResults {
    pub hit: u64,
    pub miss: u64,
    pub pass: u64,
    /// Answered from the mirror, without asking GitHub.
    pub mirror: u64,
    /// Conditional reads of the caller that GitHub answered with `304`.
    pub revalidated: u64,
}

/// What the refreshes of the mirror used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Refreshes {
    pub refreshes: u64,
    pub rest_calls: u64,
    /// Those of `rest_calls` answered with `304`, which cost no quota; 0 for
    /// the refreshes of an older pinax, which did not log them.
    pub rest_not_modified: u64,
    pub graphql_points: u64,
    /// The charged REST requests by route, of the refreshes that logged them.
    pub charged: Charged,
    /// The refreshes of an older pinax, which did not log the routes: their
    /// requests are not in `charged`.
    pub charged_unknown: u64,
}

/// One window of one quota of a kind of token, as GitHub counted it for the
/// refreshes of the day: every user of the token is in it, not the calls of the
/// call log only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Window {
    /// `login`, `login-env` or `app`, as in the call log.
    pub token: String,
    /// `core` or `graphql`.
    pub resource: String,
    /// As RFC 3339: when the window ends.
    pub reset: String,
    /// The highest count a refresh of the day saw.
    pub used: u64,
    pub limit: u64,
}

/// Why a refresh ran: the last column of the refresh log. The variants from
/// [`Trigger::FirstSync`] on are the causes of a full resync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Trigger {
    /// The copy was older than `max-age`.
    MaxAge,
    /// Entries were marked stale.
    Marked,
    /// The caller asked GitHub whatever the age.
    Forced,
    /// The copy had no full resync yet: a new one, or one a new version of
    /// pinax reads again.
    FirstSync,
    /// The last full resync was too old.
    ResyncDue,
    /// The whole repository was marked stale.
    AllMarked,
    /// The issue events did not reach the last one seen.
    IncompleteEvents,
    /// The caller asked for it (`--full`).
    Full,
}

impl Trigger {
    const ALL: [Self; 8] = [
        Self::MaxAge,
        Self::Marked,
        Self::Forced,
        Self::FirstSync,
        Self::ResyncDue,
        Self::AllMarked,
        Self::IncompleteEvents,
        Self::Full,
    ];

    /// As in the refresh log and the report.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::MaxAge => "max-age",
            Self::Marked => "marked",
            Self::Forced => "forced",
            Self::FirstSync => "full:first-sync",
            Self::ResyncDue => "full:due",
            Self::AllMarked => "full:all-marked",
            Self::IncompleteEvents => "full:incomplete-events",
            Self::Full => "full:requested",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|trigger| trigger.name() == name)
    }
}

impl Serialize for Trigger {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// What the refreshes of one trigger cost on the day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TriggerUse {
    /// `None` for the refreshes an older pinax logged, and for a trigger this
    /// one does not know.
    pub trigger: Option<Trigger>,
    pub refreshes: u64,
    /// REST requests that GitHub charged: those not answered with `304`.
    pub rest_charged: u64,
    pub graphql_points: u64,
}

impl TriggerUse {
    fn add(&mut self, rest_charged: u64, graphql_points: u64) {
        self.refreshes += 1;
        self.rest_charged = self.rest_charged.saturating_add(rest_charged);
        self.graphql_points = self.graphql_points.saturating_add(graphql_points);
    }
}

/// The route of a REST request of a refresh.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Route {
    Issues,
    Events,
    Comments,
    Milestones,
    Labels,
    Blockers,
}

impl Route {
    /// In the order of the column of the refresh log.
    const ALL: [Self; 6] = [
        Self::Issues,
        Self::Events,
        Self::Comments,
        Self::Milestones,
        Self::Labels,
        Self::Blockers,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Issues => "issues",
            Self::Events => "events",
            Self::Comments => "comments",
            Self::Milestones => "milestones",
            Self::Labels => "labels",
            Self::Blockers => "blockers",
        }
    }
}

/// REST requests GitHub charged, those not answered with `304`, by route. A
/// further page of a list counts for its list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Charged {
    /// The list of the issues.
    pub issues: u64,
    /// The issue events.
    pub events: u64,
    /// The list of the issue comments.
    pub comments: u64,
    pub milestones: u64,
    /// The labels of the repository.
    pub labels: u64,
    /// Blockers in other repositories, one request each.
    pub blockers: u64,
}

impl Charged {
    fn of(self, route: Route) -> u64 {
        match route {
            Route::Issues => self.issues,
            Route::Events => self.events,
            Route::Comments => self.comments,
            Route::Milestones => self.milestones,
            Route::Labels => self.labels,
            Route::Blockers => self.blockers,
        }
    }

    pub(crate) fn of_mut(&mut self, route: Route) -> &mut u64 {
        match route {
            Route::Issues => &mut self.issues,
            Route::Events => &mut self.events,
            Route::Comments => &mut self.comments,
            Route::Milestones => &mut self.milestones,
            Route::Labels => &mut self.labels,
            Route::Blockers => &mut self.blockers,
        }
    }

    pub(crate) fn join(&mut self, other: Self) {
        for route in Route::ALL {
            let count = self.of_mut(route);
            *count = count.saturating_add(other.of(route));
        }
    }

    /// The column of the refresh log: `<route>:<count>` joined by `,`, without
    /// the routes with no request; `-` without any.
    pub(crate) fn column(self) -> String {
        let counts: Vec<String> = Route::ALL
            .into_iter()
            .filter(|&route| self.of(route) > 0)
            .map(|route| format!("{}:{}", route.name(), self.of(route)))
            .collect();
        if counts.is_empty() {
            EMPTY.to_owned()
        } else {
            counts.join(",")
        }
    }

    /// [`Charged::column`] read again; `None` when it is not one.
    fn parse(column: &str) -> Option<Self> {
        let mut charged = Self::default();
        if column == EMPTY {
            return Some(charged);
        }
        for part in column.split(',') {
            let (name, count) = part.split_once(':')?;
            let route = Route::ALL.into_iter().find(|route| route.name() == name)?;
            *charged.of_mut(route) = count.parse().ok()?;
        }
        Some(charged)
    }
}

/// What the mirror answered, by who asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Answers {
    /// `gh` calls the wrapper answered from the mirror.
    pub gh: u64,
    /// Queries of the command line.
    pub cli: u64,
    /// Tool calls of the MCP server.
    pub mcp: u64,
    pub total: u64,
}

/// What the refreshes of one repository cost and what its copy answered on the
/// day.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RepositoryUse {
    /// `<host>/<owner>/<repo>`; `None` for the `gh` answers whose repository
    /// was not recorded.
    pub repo: Option<String>,
    pub refreshes: u64,
    /// REST requests of the refreshes that GitHub charged: those not answered
    /// with `304`.
    pub rest_charged: u64,
    pub graphql_points: u64,
    pub answers: Answers,
}

/// The reads of the day, other than `gh api`, that the call log gives a reason
/// for: why the mirror did not answer them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NotMirrored {
    pub calls: u64,
    /// The most frequent first, then by name.
    pub reasons: Vec<ReasonCount>,
    /// The repositories without a copy, the most frequent first, then by name.
    pub without_mirror: Vec<RepoCount>,
    /// The repositories whose refresh failed, the most frequent first, then by
    /// name; a log of an older pinax does not name them.
    pub failed_refresh: Vec<RepoCount>,
}

/// The `gh api` GETs of the day that the call log gives a reason for: why the
/// `ETag` cache did not answer them, an error answer of GitHub included.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NotCached {
    pub calls: u64,
    /// The most frequent first, then by name.
    pub reasons: Vec<ReasonCount>,
}

/// The writes through the wrapper after which the copy could not be marked
/// stale, one for each repository of a `gh` call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NotMarked {
    pub writes: u64,
    /// The most frequent first, then by repository and reason.
    pub groups: Vec<MarkFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MarkFailure {
    /// `<host>/<owner>/<repo>`; `None` when the wrapper could not name one.
    pub repo: Option<String>,
    pub reason: String,
    pub writes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReasonCount {
    /// As in the log, `no-store` and `refresh` without their repository.
    pub reason: String,
    pub calls: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoCount {
    /// `<owner>/<repo>`.
    pub repo: String,
    pub calls: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hour {
    pub hour: u8,
    pub calls: Calls,
    pub mirror: Refreshes,
    pub answers: Answers,
    pub by_directory_and_agent: Vec<Caller>,
    pub by_call: Vec<CallCount>,
    pub polls: Vec<Poll>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Caller {
    pub cwd: String,
    pub agent: String,
    pub calls: u64,
    /// The processes behind a call without an agent; absent for the others.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub processes: Option<Processes>,
}

/// The command names of the processes that ran `gh`; `None` when not known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Processes {
    pub parent: Option<String>,
    pub grandparent: Option<String>,
}

impl Caller {
    /// The agent, or for a call without one the processes behind it, as
    /// `(grandparent > parent)`.
    fn label(&self) -> String {
        let Some(Processes {
            parent: Some(parent),
            grandparent,
        }) = &self.processes
        else {
            return self.agent.clone();
        };
        match grandparent {
            Some(grandparent) => format!("{} ({grandparent} > {parent})", self.agent),
            None => format!("{} ({parent})", self.agent),
        }
    }
}

/// The quota a call draws on; the variants are in the order of their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    Graphql,
    Other,
    Rest,
}

impl Class {
    fn of(call: &str) -> Self {
        let mut words = call.split(' ');
        let first = words.next().unwrap_or_default();
        let second = words.next();
        if first == "api" {
            return if second == Some("graphql") {
                Self::Graphql
            } else {
                Self::Rest
            };
        }
        let command = second.map_or_else(|| first.to_owned(), |second| format!("{first} {second}"));
        if GRAPHQL_CALLS.contains(&command.as_str()) {
            Self::Graphql
        } else if REST_GROUPS.contains(&first) {
            Self::Rest
        } else {
            Self::Other
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Graphql => "graphql",
            Self::Other => "other",
            Self::Rest => "rest",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallCount {
    pub class: Class,
    pub call: String,
    pub calls: u64,
}

/// The same call from the same directory more than once in an hour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Poll {
    pub call: String,
    pub cwd: String,
    pub calls: u64,
    pub shortest_gap_seconds: u64,
}

/// A line of the call log.
struct Entry<'a> {
    time: &'a str,
    parent: &'a str,
    grandparent: &'a str,
    cwd: &'a str,
    agent: &'a str,
    call: &'a str,
    cache: &'a str,
    /// Why the mirror, or for `api` the cache, did not answer the read, when
    /// the line says so.
    reason: Option<&'a str>,
}

impl<'a> Entry<'a> {
    /// The columns of the log; older lines lack `cache`, and only a read the
    /// mirror or the cache did not answer has the reason behind it.
    fn parse(line: &'a str) -> Option<Self> {
        let values: Vec<&str> = line.split('\t').collect();
        let (&[time, parent, grandparent, cwd, _, agent, _, _, call], rest) =
            values.split_first_chunk()?;
        let (cache, reason) = match *rest {
            [] => (EMPTY, None),
            [cache] => (cache, None),
            [cache, reason] => (cache, Some(reason)),
            _ => return None,
        };
        is_time(time).then_some(Self {
            time,
            parent,
            grandparent,
            cwd,
            agent,
            call,
            cache,
            reason,
        })
    }

    /// The key of the caller: the processes count only for a call without an agent.
    fn caller_key(&self) -> (&'a str, &'a str, &'a str, &'a str) {
        if self.agent == EMPTY {
            (self.cwd, self.agent, self.parent, self.grandparent)
        } else {
            (self.cwd, self.agent, "", "")
        }
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn is_time(time: &str) -> bool {
    has_shape(time, "0000-00-00T00:00:00Z")
}

/// Whether `text` has a digit where `shape` has a `0` and is equal elsewhere.
fn has_shape(text: &str, shape: &str) -> bool {
    text.len() == shape.len()
        && text.bytes().zip(shape.bytes()).all(|(byte, expected)| {
            if expected == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == expected
            }
        })
}

/// The number of the two digits at `start` of a time.
fn two_digits(time: &str, start: usize) -> u8 {
    time.get(start..start + 2)
        .and_then(|digits| digits.parse().ok())
        .unwrap_or_default()
}

fn second_of_day(time: &str) -> u64 {
    u64::from(two_digits(time, 11)) * 3600
        + u64::from(two_digits(time, 14)) * 60
        + u64::from(two_digits(time, 17))
}

fn is_day(day: &str) -> bool {
    if !has_shape(day, "0000-00-00") {
        return false;
    }
    let year: u32 = day[..4].parse().unwrap_or_default();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match two_digits(day, 5) {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&two_digits(day, 8))
}

/// The report of `day` (`None`: today, UTC). Then removes the daily files of
/// the three logs that are older than 14 days, and the lines of that age of
/// `errors.log`.
///
/// # Errors
///
/// Fails for a day that is not a date and for a log that cannot be read.
pub fn report(day: Option<&str>) -> Result<Report, Error> {
    let now = SystemTime::now();
    let day = day.map_or_else(|| today(now), str::to_owned);
    if !is_day(&day) {
        return Err(Error::NotADate(day));
    }
    let calls = wrapper::log_directory();
    let state = state_directory().ok();
    let refreshes = state.as_ref().map(|state| state.join("refresh"));
    let queries = state.map(|state| state.join("query"));
    let call_log = read_day(calls.as_deref(), &day).map_err(Error::Io)?;
    let refresh_log = read_day(refreshes.as_deref(), &day).map_err(Error::Io)?;
    let query_log = read_day(queries.as_deref(), &day).map_err(Error::Io)?;
    let errors = calls
        .as_deref()
        .map_or_else(|| Ok(String::new()), wrapper::read_errors)
        .map_err(Error::Io)?;
    for directory in [calls, refreshes, queries].into_iter().flatten() {
        wrapper::prune_logs(&directory, now);
    }
    Ok(Report::new(
        day,
        &call_log,
        &refresh_log,
        &query_log,
        &errors,
    ))
}

/// The repositories of one UTC day that were asked for at least
/// [`MISSING_CALLS`] times without a copy, and still have none. Both lists have
/// the most calls first, then by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Missing {
    pub day: String,
    /// Those of an owner with a copy of another repository.
    pub create: Vec<RepoCount>,
    /// Those of an owner without any copy.
    pub skipped: Vec<RepoCount>,
}

/// The repositories of github.com that lack a copy, by the call log of `day`
/// (`None`: today, UTC). Asks GitHub nothing.
///
/// # Errors
///
/// Fails for a day that is not a date, and when the call log or the stores
/// cannot be read.
pub fn missing(day: Option<&str>) -> Result<Missing, Error> {
    let day = day.map_or_else(|| today(SystemTime::now()), str::to_owned);
    if !is_day(&day) {
        return Err(Error::NotADate(day));
    }
    let other = |error: crate::store::Error| Error::Io(io::Error::other(error.to_string()));
    let call_log = read_day(wrapper::log_directory().as_deref(), &day).map_err(Error::Io)?;
    // GitHub ignores case in these names, so its spellings count as one.
    let mut calls: BTreeMap<String, u64> = BTreeMap::new();
    for count in NotMirrored::of(&entries(&call_log, &day)).without_mirror {
        *calls.entry(count.repo.to_ascii_lowercase()).or_default() += count.calls;
    }
    let mut wanted: Vec<RepoCount> = calls
        .into_iter()
        .filter(|&(_, calls)| calls >= MISSING_CALLS)
        .map(|(repo, calls)| RepoCount { repo, calls })
        .collect();
    // Stable: equal counts stay by name.
    wanted.sort_by_key(|count| std::cmp::Reverse(count.calls));
    let mut missing = Missing {
        day,
        ..Missing::default()
    };
    if wanted.is_empty() {
        return Ok(missing);
    }
    let root = state_directory().map_err(other)?;
    for count in wanted {
        let Some((owner, repo)) = count.repo.split_once('/') else {
            continue;
        };
        if Mirror::has_copy_in(&root, MISSING_HOST, owner, repo) {
            continue;
        }
        let others = store_names(&root, MISSING_HOST, owner).map_err(other)?;
        if others
            .iter()
            .any(|name| Mirror::has_copy_in(&root, MISSING_HOST, owner, name))
        {
            missing.create.push(count);
        } else {
            missing.skipped.push(count);
        }
    }
    Ok(missing)
}

fn today(now: SystemTime) -> String {
    rfc3339(now)[..10].to_owned()
}

/// The calls of `day` in a call log.
fn entries<'a>(call_log: &'a str, day: &str) -> Vec<Entry<'a>> {
    call_log
        .split('\n')
        .filter_map(Entry::parse)
        .filter(|entry| entry.time.starts_with(day))
        .collect()
}

/// The file of a day, empty when there is none.
fn read_day(directory: Option<&Path>, day: &str) -> io::Result<String> {
    let Some(directory) = directory else {
        return Ok(String::new());
    };
    match fs::read(directory.join(format!("{day}.tsv"))) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

impl Report {
    fn new(day: String, call_log: &str, refresh_log: &str, query_log: &str, errors: &str) -> Self {
        let not_marked = NotMarked::of(errors, &day);
        let entries = entries(call_log, &day);
        let mut hours: BTreeMap<u8, Vec<&Entry>> = BTreeMap::new();
        for entry in &entries {
            hours
                .entry(two_digits(entry.time, 11))
                .or_default()
                .push(entry);
        }
        let Mirrored {
            day: mirror,
            hours: mirror_hours,
            windows,
            mut repositories,
            triggers,
        } = Mirrored::of(refresh_log, &day);
        let mut answers = Answers::default();
        let mut answer_hours: BTreeMap<u8, Answers> = BTreeMap::new();
        for line in query_log.lines() {
            let values: Vec<&str> = line.split('\t').collect();
            let [time, repository, interface, _name] = *values.as_slice() else {
                continue;
            };
            let count: fn(&mut Answers) = match interface {
                "gh" => |answers| answers.gh += 1,
                "cli" => |answers| answers.cli += 1,
                "mcp" => |answers| answers.mcp += 1,
                _ => continue,
            };
            if !is_time(time) || !time.starts_with(&day) {
                continue;
            }
            let of_repository = &mut repositories.entry(repository).or_default().answers;
            count(of_repository);
            of_repository.total += 1;
            // The `gh` answers of the day and its hours are counted from the
            // call log, which has those of an older pinax too.
            if interface != "gh" {
                let hour = answer_hours.entry(two_digits(time, 11)).or_default();
                for answers in [&mut answers, hour] {
                    count(answers);
                    answers.total += 1;
                }
            }
        }
        for entry in entries.iter().filter(|entry| entry.cache == "mirror") {
            let hour = answer_hours.entry(two_digits(entry.time, 11)).or_default();
            for answers in [&mut answers, hour] {
                answers.gh += 1;
                answers.total += 1;
            }
        }
        let repositories = by_repository(repositories, answers.gh);
        let all: BTreeSet<u8> = hours
            .keys()
            .chain(mirror_hours.keys())
            .chain(answer_hours.keys())
            .copied()
            .collect();
        let hours = all
            .into_iter()
            .map(|hour| {
                let entries = hours.get(&hour).map_or(&[][..], Vec::as_slice);
                Hour {
                    hour,
                    calls: Calls::of(entries),
                    mirror: mirror_hours.get(&hour).copied().unwrap_or_default(),
                    answers: answer_hours.get(&hour).copied().unwrap_or_default(),
                    by_directory_and_agent: callers(entries),
                    by_call: call_counts(entries),
                    polls: polls(entries),
                }
            })
            .collect();
        Self {
            calls: Calls::of(&entries.iter().collect::<Vec<_>>()),
            mirror,
            windows,
            answers,
            repositories,
            triggers,
            not_mirrored: NotMirrored::of(&entries),
            not_cached: NotCached::of(&entries),
            not_marked,
            hours,
            day,
        }
    }

    /// The report as one JSON document.
    ///
    /// # Errors
    ///
    /// Fails when the report cannot be serialized.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }
}

/// The named repositories, then the `gh` answers of the day (`gh` of them in
/// all) that none of these has.
fn by_repository(named: BTreeMap<&str, RepositoryUse>, gh: u64) -> Vec<RepositoryUse> {
    let recorded: u64 = named.values().map(|used| used.answers.gh).sum();
    let mut repositories: Vec<RepositoryUse> = named
        .into_iter()
        .map(|(repo, used)| RepositoryUse {
            repo: Some(repo.to_owned()),
            ..used
        })
        .collect();
    let unknown = gh.saturating_sub(recorded);
    if unknown > 0 {
        repositories.push(RepositoryUse {
            answers: Answers {
                gh: unknown,
                total: unknown,
                ..Answers::default()
            },
            ..RepositoryUse::default()
        });
    }
    repositories
}

/// What the refresh log says of one day.
struct Mirrored<'a> {
    /// The cost of the refreshes by repository; no answers yet.
    repositories: BTreeMap<&'a str, RepositoryUse>,
    day: Refreshes,
    hours: BTreeMap<u8, Refreshes>,
    windows: Vec<Window>,
    triggers: Vec<TriggerUse>,
}

impl<'a> Mirrored<'a> {
    fn of(refresh_log: &'a str, day: &str) -> Self {
        let mut mirror = Refreshes::default();
        let mut mirror_hours: BTreeMap<u8, Refreshes> = BTreeMap::new();
        // By kind of token, resource and reset time: the used count and limit.
        let mut windows: BTreeMap<(&str, &str, String), (u64, u64)> = BTreeMap::new();
        let mut repositories: BTreeMap<&str, RepositoryUse> = BTreeMap::new();
        // Keyed so that the refreshes without a known trigger come last.
        let mut triggers: BTreeMap<(bool, Option<Trigger>), TriggerUse> = BTreeMap::new();
        for line in refresh_log.lines() {
            let mut values: Vec<&str> = line.split('\t').collect();
            // A line of an older pinax lacks the trigger, the counts of GitHub,
            // the free requests or the routes.
            let trigger = if values.len() == 16 {
                values.pop().and_then(Trigger::parse)
            } else {
                None
            };
            let (values, counted) =
                values.split_at(if values.len() == 15 { 6 } else { values.len() });
            let Some(counted) = counts(counted) else {
                continue;
            };
            let (time, repository, rest, points, free, charged) = match *values {
                [time, repo, rest, points] => (time, repo, rest, points, "0", None),
                [time, repo, rest, points, free] => (time, repo, rest, points, free, None),
                [time, repo, rest, points, free, charged] => {
                    let Some(charged) = Charged::parse(charged) else {
                        continue;
                    };
                    (time, repo, rest, points, free, Some(charged))
                }
                _ => continue,
            };
            let (Ok(rest), Ok(points), Ok(free)) =
                (rest.parse::<u64>(), points.parse(), free.parse())
            else {
                continue;
            };
            if is_time(time) && time.starts_with(day) {
                mirror.add(rest, free, points, charged);
                let used = repositories.entry(repository).or_default();
                used.refreshes += 1;
                used.rest_charged = used.rest_charged.saturating_add(rest.saturating_sub(free));
                used.graphql_points = used.graphql_points.saturating_add(points);
                triggers
                    .entry((trigger.is_none(), trigger))
                    .or_insert(TriggerUse {
                        trigger,
                        ..TriggerUse::default()
                    })
                    .add(rest.saturating_sub(free), points);
                mirror_hours
                    .entry(two_digits(time, 11))
                    .or_default()
                    .add(rest, free, points, charged);
                for (token, resource, count) in counted {
                    let seen = (count.used, count.limit);
                    let window = windows
                        .entry((token, resource, count.reset))
                        .or_insert(seen);
                    *window = seen.max(*window);
                }
            }
        }
        let windows = windows
            .into_iter()
            .map(|((token, resource, reset), (used, limit))| Window {
                token: token.to_owned(),
                resource: resource.to_owned(),
                reset,
                used,
                limit,
            })
            .collect();
        Self {
            repositories,
            day: mirror,
            hours: mirror_hours,
            windows,
            triggers: triggers.into_values().collect(),
        }
    }
}

/// The counts of GitHub behind the routes of a line of the refresh log: the kind
/// of the token, then four columns each of `core` and `graphql`. Empty for a
/// line without them, `None` when they cannot be read.
fn counts<'a>(columns: &[&'a str]) -> Option<Vec<(&'a str, &'static str, LoggedCount)>> {
    let [token, ref values @ ..] = *columns else {
        return Some(Vec::new());
    };
    let mut counts = Vec::new();
    for (resource, values) in ["core", "graphql"].into_iter().zip(values.chunks(4)) {
        if let Some(count) = LoggedCount::parse(values).ok()? {
            counts.push((token, resource, count));
        }
    }
    Some(counts)
}

impl Calls {
    fn of(entries: &[&Entry]) -> Self {
        let mut calls = Self::default();
        for entry in entries {
            calls.total += 1;
            match Class::of(entry.call) {
                Class::Graphql => calls.graphql += 1,
                Class::Other => calls.other += 1,
                Class::Rest => calls.rest += 1,
            }
            match entry.cache {
                "hit" => calls.cache.hit += 1,
                "miss" => calls.cache.miss += 1,
                "pass" => calls.cache.pass += 1,
                "mirror" => calls.cache.mirror += 1,
                "revalidated" => calls.cache.revalidated += 1,
                _ => {}
            }
            if is_rate_limit(entry.call) {
                continue;
            }
            match entry.cache {
                "hit" => calls.saved.cache_hit += 1,
                "mirror" => calls.saved.mirror += 1,
                "revalidated" => calls.saved.revalidated += 1,
                _ => {}
            }
            if matches!(entry.cache, "hit" | "mirror" | "revalidated") {
                calls.saved.calls += 1;
                continue;
            }
            if is_search(entry.call) {
                calls.quota.search_requests += 1;
                continue;
            }
            match Class::of(entry.call) {
                // Only a REST read of the `ETag` cache is a miss, also for a
                // call of `gh` that asks GraphQL without the wrapper.
                Class::Graphql if entry.cache == "miss" => calls.quota.rest_requests += 1,
                Class::Graphql => calls.quota.graphql_points += 1,
                Class::Rest => calls.quota.rest_requests += 1,
                Class::Other => {}
            }
        }
        calls
    }
}

impl NotMirrored {
    fn of(entries: &[Entry]) -> Self {
        let reasons = reasons(entries, false);
        let kinds = reasons.iter().map(|reason| match reason.split_once(':') {
            Some((kind @ ("no-store" | "refresh"), _)) => kind,
            _ => reason,
        });
        Self {
            calls: reasons.len() as u64,
            reasons: reason_counts(kinds),
            without_mirror: repositories(&reasons, "no-store:"),
            failed_refresh: repositories(&reasons, "refresh:"),
        }
    }
}

impl NotCached {
    fn of(entries: &[Entry]) -> Self {
        let reasons = reasons(entries, true);
        Self {
            calls: reasons.len() as u64,
            reasons: reason_counts(reasons.into_iter()),
        }
    }
}

impl NotMarked {
    /// The lines of `errors.log` of `day` about a write.
    fn of(errors: &str, day: &str) -> Self {
        let failures = errors.lines().filter_map(|line| {
            let (time, message) = line.split_once('\t')?;
            if !is_time(time) || !time.starts_with(day) {
                return None;
            }
            let message = message.strip_prefix(wrapper::NOT_MARKED)?;
            Some(match message.split_once(": ") {
                Some((repo, reason)) if repo.split('/').count() == 3 && !repo.contains(' ') => {
                    (Some(repo), reason)
                }
                _ => (None, message),
            })
        });
        let groups: Vec<MarkFailure> = tally(failures, |(repo, reason)| {
            format!("{}  {reason}", repo.unwrap_or_default())
        })
        .into_iter()
        .map(|((repo, reason), writes)| MarkFailure {
            repo: repo.map(str::to_owned),
            reason: reason.to_owned(),
            writes,
        })
        .collect();
        Self {
            writes: groups.iter().map(|group| group.writes).sum(),
            groups,
        }
    }
}

/// The lines under the totals of the day, none without such a write.
impl fmt::Display for NotMarked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.writes == 0 {
            return Ok(());
        }
        let plural = if self.writes == 1 { "" } else { "s" };
        writeln!(f, "not marked stale: {} write{plural}", self.writes)?;
        for MarkFailure {
            repo,
            reason,
            writes,
        } in &self.groups
        {
            match repo {
                Some(repo) => writeln!(f, "{writes:>6}  {repo}: {reason}")?,
                None => writeln!(f, "{writes:>6}  {reason}")?,
            }
        }
        Ok(())
    }
}

/// The reasons of the `api` lines, or of all the others.
fn reasons<'a>(entries: &[Entry<'a>], api: bool) -> Vec<&'a str> {
    entries
        .iter()
        .filter(|entry| (entry.call.split(' ').next() == Some("api")) == api)
        .filter_map(|entry| entry.reason)
        .collect()
}

/// The calls per reason, the most frequent first, then by name.
fn reason_counts<'a>(reasons: impl Iterator<Item = &'a str>) -> Vec<ReasonCount> {
    tally(reasons, |reason| (*reason).to_owned())
        .into_iter()
        .map(|(reason, calls)| ReasonCount {
            reason: reason.to_owned(),
            calls,
        })
        .collect()
}

/// `<title>: <n> calls: <reason> <calls>, …`
fn write_reasons(
    f: &mut fmt::Formatter<'_>,
    title: &str,
    calls: u64,
    reasons: &[ReasonCount],
) -> fmt::Result {
    let plural = if calls == 1 { "" } else { "s" };
    let reasons: Vec<String> = reasons
        .iter()
        .map(|count| format!("{} {}", count.reason, count.calls))
        .collect();
    writeln!(f, "{title}: {calls} call{plural}: {}", reasons.join(", "))
}

/// The line under the totals of the day, none without a reason.
impl fmt::Display for NotCached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.calls == 0 {
            return Ok(());
        }
        write_reasons(f, "not from the cache", self.calls, &self.reasons)
    }
}

/// The repositories the reasons with `prefix` name, the most frequent first,
/// then by name.
fn repositories(reasons: &[&str], prefix: &str) -> Vec<RepoCount> {
    let named = reasons
        .iter()
        .filter_map(|reason| reason.strip_prefix(prefix));
    tally(named, |repo| (*repo).to_owned())
        .into_iter()
        .map(|(repo, calls)| RepoCount {
            repo: repo.to_owned(),
            calls,
        })
        .collect()
}

/// `<owner>/<repo> <calls>`, separated by commas.
fn counted(repositories: &[RepoCount]) -> String {
    let counted: Vec<String> = repositories
        .iter()
        .map(|count| format!("{} {}", count.repo, count.calls))
        .collect();
    counted.join(", ")
}

/// The lines under the totals of the day, none without a reason.
impl fmt::Display for NotMirrored {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.calls == 0 {
            return Ok(());
        }
        write_reasons(f, "not from the mirror", self.calls, &self.reasons)?;
        if !self.failed_refresh.is_empty() {
            writeln!(f, "failed refresh: {}", counted(&self.failed_refresh))?;
        }
        if self.without_mirror.is_empty() {
            return Ok(());
        }
        writeln!(
            f,
            "without a mirror: {} (pinax refresh --repo <owner/repo> creates one, \
             pinax refresh --missing those with {MISSING_CALLS} calls or more)",
            counted(&self.without_mirror)
        )
    }
}

/// `GET /rate_limit`, which GitHub does not charge.
pub(crate) fn is_rate_limit(call: &str) -> bool {
    matches!(call, "api rate_limit" | "api /rate_limit")
}

/// `api search/…` and `gh search …`: GitHub counts them apart from the core limit.
fn is_search(call: &str) -> bool {
    let mut words = call.split(' ');
    match (words.next(), words.next()) {
        (Some("api"), Some(route)) => route == "search" || route.starts_with("search/"),
        (Some("search"), _) => true,
        _ => false,
    }
}

impl Calls {
    /// The lines under the calls: the estimated quota, what GitHub counted in
    /// the fullest of the `windows` and what was saved.
    fn write_quota(
        &self,
        f: &mut fmt::Formatter<'_>,
        indent: &str,
        windows: &[Window],
    ) -> fmt::Result {
        let Quota {
            rest_requests,
            graphql_points,
            search_requests,
        } = self.quota;
        let Saved {
            calls,
            cache_hit,
            mirror,
            revalidated,
        } = self.saved;
        writeln!(
            f,
            "{indent}estimated quota: REST core {rest_requests}, GraphQL points {graphql_points} (at least), search {search_requests}"
        )?;
        write_fullest(f, windows)?;
        writeln!(
            f,
            "{indent}saved: {calls} calls (cache hit {cache_hit}, mirror {mirror}, revalidated {revalidated})"
        )
    }
}

impl Refreshes {
    fn add(
        &mut self,
        rest_calls: u64,
        rest_not_modified: u64,
        graphql_points: u64,
        charged: Option<Charged>,
    ) {
        self.refreshes += 1;
        self.rest_calls = self.rest_calls.saturating_add(rest_calls);
        self.rest_not_modified = self.rest_not_modified.saturating_add(rest_not_modified);
        self.graphql_points = self.graphql_points.saturating_add(graphql_points);
        match charged {
            Some(charged) => self.charged.join(charged),
            None => self.charged_unknown += 1,
        }
    }

    /// The line of the day with the charged requests by route.
    fn write_charged(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let counts: Vec<String> = Route::ALL
            .into_iter()
            .map(|route| format!("{} {}", route.name(), self.charged.of(route)))
            .collect();
        write!(f, "charged REST requests: {}", counts.join(", "))?;
        match self.charged_unknown {
            0 => writeln!(f),
            1 => writeln!(f, "; unknown for 1 refresh"),
            unknown => writeln!(f, "; unknown for {unknown} refreshes"),
        }
    }
}

/// One line per kind of token and resource: its window with the highest used
/// count, the later one of two with the same.
fn write_fullest(f: &mut fmt::Formatter<'_>, windows: &[Window]) -> fmt::Result {
    let mut fullest: BTreeMap<(&str, &str), &Window> = BTreeMap::new();
    for window in windows {
        let kept = fullest
            .entry((&window.token, &window.resource))
            .or_insert(window);
        if (window.used, &window.reset) > (kept.used, &kept.reset) {
            *kept = window;
        }
    }
    for Window {
        token,
        resource,
        reset,
        used,
        limit,
    } in fullest.values()
    {
        writeln!(
            f,
            "counted by GitHub: {resource} {used} of {limit} used (token {token}, reset {reset})"
        )?;
    }
    Ok(())
}

/// The answers of the mirror against the cost of its refreshes; nothing when
/// there is neither.
fn write_balance(
    f: &mut fmt::Formatter<'_>,
    indent: &str,
    answers: Answers,
    cost: Refreshes,
) -> fmt::Result {
    let Answers {
        gh,
        cli,
        mcp,
        total,
    } = answers;
    if total == 0 && cost.refreshes == 0 {
        return Ok(());
    }
    let plural = if total == 1 { "" } else { "s" };
    writeln!(
        f,
        "{indent}mirror: {total} answer{plural} (gh {gh}, cli {cli}, mcp {mcp}) for REST calls {} ({} free), GraphQL points {}",
        cost.rest_calls, cost.rest_not_modified, cost.graphql_points
    )
}

/// A block with one line per repository, none without any.
fn write_repositories(f: &mut fmt::Formatter<'_>, repositories: &[RepositoryUse]) -> fmt::Result {
    if repositories.is_empty() {
        return Ok(());
    }
    writeln!(f, "by repository:")?;
    for RepositoryUse {
        repo,
        refreshes,
        rest_charged,
        graphql_points,
        answers,
    } in repositories
    {
        let Answers {
            gh,
            cli,
            mcp,
            total,
        } = *answers;
        let plural = if total == 1 { "" } else { "s" };
        let Some(repo) = repo else {
            writeln!(f, "  repository unknown: {total} answer{plural} (gh {gh})")?;
            continue;
        };
        let refreshed = if *refreshes == 1 { "" } else { "es" };
        writeln!(
            f,
            "  {repo}: {refreshes} refresh{refreshed}, charged REST requests {rest_charged}, GraphQL points {graphql_points}; {total} answer{plural} (gh {gh}, cli {cli}, mcp {mcp})"
        )?;
    }
    Ok(())
}

/// A block with one line per trigger, none without a refresh.
fn write_triggers(f: &mut fmt::Formatter<'_>, triggers: &[TriggerUse]) -> fmt::Result {
    if triggers.is_empty() {
        return Ok(());
    }
    writeln!(f, "by trigger:")?;
    for TriggerUse {
        trigger,
        refreshes,
        rest_charged,
        graphql_points,
    } in triggers
    {
        let name = trigger.map_or("trigger unknown", Trigger::name);
        let plural = if *refreshes == 1 { "" } else { "es" };
        writeln!(
            f,
            "  {name}: {refreshes} refresh{plural}, charged REST requests {rest_charged}, GraphQL points {graphql_points}"
        )?;
    }
    Ok(())
}

/// How often each key is there, the most frequent first.
fn tally<K: Ord>(keys: impl Iterator<Item = K>, text: impl Fn(&K) -> String) -> Vec<(K, u64)> {
    let mut counts = BTreeMap::new();
    for key in keys {
        *counts.entry(key).or_insert(0) += 1;
    }
    let mut counts: Vec<(K, u64)> = counts.into_iter().collect();
    counts.sort_by_cached_key(|(key, count)| (std::cmp::Reverse(*count), text(key)));
    counts
}

fn callers(entries: &[&Entry]) -> Vec<Caller> {
    tally(
        entries.iter().map(|entry| entry.caller_key()),
        |(cwd, agent, parent, grandparent)| format!("{cwd}  {agent}  {parent}  {grandparent}"),
    )
    .into_iter()
    .map(|((cwd, agent, parent, grandparent), calls)| Caller {
        cwd: cwd.to_owned(),
        agent: agent.to_owned(),
        calls,
        processes: (agent == EMPTY).then(|| Processes {
            parent: known(parent),
            grandparent: known(grandparent),
        }),
    })
    .collect()
}

/// The name of a process, `None` when the log does not know it.
fn known(process: &str) -> Option<String> {
    (process != EMPTY).then(|| process.to_owned())
}

fn call_counts(entries: &[&Entry]) -> Vec<CallCount> {
    tally(
        entries
            .iter()
            .map(|entry| (Class::of(entry.call), entry.call)),
        |(class, call)| format!("{}  {call}", class.name()),
    )
    .into_iter()
    .map(|((class, call), calls)| CallCount {
        class,
        call: call.to_owned(),
        calls,
    })
    .collect()
}

fn polls(entries: &[&Entry]) -> Vec<Poll> {
    // In the order of the first call, which decides between equal polls.
    let mut groups: Vec<((&str, &str), Vec<u64>)> = Vec::new();
    let mut index = HashMap::new();
    for entry in entries {
        let key = (entry.call, entry.cwd);
        let at = *index.entry(key).or_insert_with(|| {
            groups.push((key, Vec::new()));
            groups.len() - 1
        });
        groups[at].1.push(second_of_day(entry.time));
    }
    let mut polls: Vec<Poll> = groups
        .into_iter()
        .filter_map(|((call, cwd), mut times)| {
            times.sort_unstable();
            let gap = times.windows(2).map(|pair| pair[1] - pair[0]).min()?;
            Some(Poll {
                call: call.to_owned(),
                cwd: cwd.to_owned(),
                calls: times.len() as u64,
                shortest_gap_seconds: gap,
            })
        })
        .collect();
    polls.sort_by(|a, b| {
        b.calls
            .cmp(&a.calls)
            .then(a.shortest_gap_seconds.cmp(&b.shortest_gap_seconds))
            .then_with(|| a.call.cmp(&b.call))
    });
    polls
}

impl fmt::Display for Calls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            total,
            rest,
            graphql,
            other,
            cache:
                CacheResults {
                    hit,
                    miss,
                    pass,
                    mirror,
                    revalidated,
                },
            ..
        } = *self;
        let plural = if total == 1 { "" } else { "s" };
        write!(
            f,
            "{total} call{plural}: REST {rest}, GraphQL {graphql}, other {other}"
        )?;
        if hit + miss + pass + mirror + revalidated > 0 {
            write!(f, "; cache: hit {hit}, miss {miss}, pass {pass}")?;
            if mirror > 0 {
                write!(f, ", mirror {mirror}")?;
            }
            if revalidated > 0 {
                write!(f, ", revalidated {revalidated}")?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for Refreshes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "mirror refreshes: {}, REST calls {} ({} free), GraphQL points {}",
            self.refreshes, self.rest_calls, self.rest_not_modified, self.graphql_points
        )
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.calls.total == 0 {
            writeln!(f, "{} (UTC): no calls logged", self.day)?;
            write_fullest(f, &self.windows)?;
        } else {
            writeln!(f, "{} (UTC): {}", self.day, self.calls)?;
            self.calls.write_quota(f, "", &self.windows)?;
        }
        if self.mirror.refreshes > 0 {
            writeln!(f, "{}", self.mirror)?;
            self.mirror.write_charged(f)?;
        }
        write_balance(f, "", self.answers, self.mirror)?;
        write_repositories(f, &self.repositories)?;
        write_triggers(f, &self.triggers)?;
        write!(
            f,
            "{}{}{}",
            self.not_mirrored, self.not_cached, self.not_marked
        )?;
        for hour in &self.hours {
            writeln!(f, "\n{:02}:00 UTC: {}", hour.hour, hour.calls)?;
            if hour.calls.total > 0 {
                hour.calls.write_quota(f, "  ", &[])?;
            }
            if hour.mirror.refreshes > 0 {
                writeln!(f, "  {}", hour.mirror)?;
            }
            write_balance(f, "  ", hour.answers, hour.mirror)?;
            if hour.calls.total == 0 {
                continue;
            }
            writeln!(f, "  by directory and agent:")?;
            for caller in &hour.by_directory_and_agent {
                writeln!(f, "{:>6}  {}  {}", caller.calls, caller.cwd, caller.label())?;
            }
            writeln!(f, "  by call:")?;
            for count in &hour.by_call {
                writeln!(
                    f,
                    "{:>6}  {:<7}  {}",
                    count.calls,
                    count.class.name(),
                    count.call
                )?;
            }
            if hour.polls.is_empty() {
                writeln!(f, "  polls: none")?;
            } else {
                writeln!(f, "  polls (same call, same directory):")?;
            }
            for poll in &hour.polls {
                writeln!(
                    f,
                    "{:>6}  {}  {}  shortest gap {} s",
                    poll.calls, poll.call, poll.cwd, poll.shortest_gap_seconds
                )?;
            }
        }
        Ok(())
    }
}
