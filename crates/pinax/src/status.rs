//! How old the copy of a repository is, what its last refresh cost and why the
//! last one failed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::report::is_time;
use crate::store::{Mirror, ProjectScope, Result, state_directory, store_path};
use crate::sync::{Environment, last_failure, rfc3339, rfc3339_of, waiting};

/// The state of one store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `host/owner/repo`.
    pub repository: String,
    /// The database file.
    pub store: PathBuf,
    /// As RFC 3339; `None` before the first refresh.
    pub last_refresh: Option<String>,
    pub age_seconds: Option<u64>,
    pub last_full_resync: Option<String>,
    /// `None` when no refresh is in the cost log, which keeps 14 days.
    pub last_cost: Option<LoggedCost>,
    /// The token of the last refresh that read issues lacks the scope
    /// `read:project`, so their Project Status is not known.
    pub project_scope_missing: bool,
    /// As RFC 3339: the time before which no refresh with the token asks
    /// GitHub, after a rate-limit answer. `None` without a wait, and until
    /// [`Status::read_rate_limit_in`] looked for one.
    pub rate_limited_until: Option<String>,
    /// As RFC 3339: when the last refresh failed. `None` without a record: no
    /// refresh that sent a request failed since the last successful one, or the
    /// store was never filled.
    pub last_failure_at: Option<String>,
    /// Why it failed, without the token and without URL parameters; `None`
    /// exactly when [`Status::last_failure_at`] is.
    pub last_failure_reason: Option<String>,
}

/// A line of the cost log: the quota of one refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoggedCost {
    pub time: String,
    pub rest_calls: u64,
    pub graphql_points: u64,
    /// The REST resource `core` as GitHub counted it; `None` without an answer
    /// that stated it, and for a line of an older pinax.
    pub core: Option<LoggedCount>,
    /// The GraphQL resource, likewise.
    pub graphql: Option<LoggedCount>,
}

/// One quota of a token in the cost log, as GitHub stated it: see
/// [`Count`](crate::sync::Count).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoggedCount {
    pub limit: u64,
    pub used: u64,
    pub remaining: u64,
    /// As RFC 3339: when the window ends.
    pub reset: String,
}

impl LoggedCount {
    /// The four columns of one count, `None` when all are empty, and an error
    /// when they are not a count.
    pub(crate) fn parse(columns: &[&str]) -> std::result::Result<Option<Self>, ()> {
        let number = |column: &str| column.parse().map_err(|_| ());
        match *columns {
            ["", "", "", ""] => Ok(None),
            [limit, used, remaining, reset] if is_time(reset) => Ok(Some(Self {
                limit: number(limit)?,
                used: number(used)?,
                remaining: number(remaining)?,
                reset: reset.to_owned(),
            })),
            _ => Err(()),
        }
    }
}

impl Status {
    /// The state of a repository without a store, as that of a new one; no file
    /// or directory is created.
    ///
    /// # Errors
    ///
    /// Fails for an invalid name, without a state directory and when the cost
    /// log cannot be read.
    pub fn without_store(host: &str, owner: &str, repo: &str) -> Result<Self> {
        let root = state_directory()?;
        let (repository, store) = store_path(&root, host, owner, repo)?;
        Ok(Self {
            store,
            last_refresh: None,
            age_seconds: None,
            last_full_resync: None,
            last_cost: last_cost(&root.join("refresh"), &repository)?,
            project_scope_missing: false,
            rate_limited_until: None,
            last_failure_at: None,
            last_failure_reason: None,
            repository,
        })
    }

    /// Sets [`Status::rate_limited_until`] for the token a refresh of the
    /// repository would use in `environment`, with the `gh` account `account`
    /// when one is named. Asks GitHub nothing, and `gh` for the token only when
    /// the host has a record of a wait.
    pub fn read_rate_limit_in(&mut self, environment: &dyn Environment, account: Option<&str>) {
        // The store is `<root>/<host>/<owner>/<repo>/store.db`.
        let mut names = self.repository.split('/');
        let (Some(root), Some(host), Some(owner)) =
            (self.store.ancestors().nth(4), names.next(), names.next())
        else {
            return;
        };
        self.rate_limited_until =
            waiting(root, (host, owner), environment, account).map(rfc3339_of);
    }
}

impl Mirror {
    /// The state of this store, without a request to GitHub.
    ///
    /// # Errors
    ///
    /// Fails when the store or the cost log cannot be read.
    pub fn status(&self) -> Result<Status> {
        let (host, owner, repo) = self.names();
        let repository = format!("{host}/{owner}/{repo}");
        let refresh = self.refresh_state()?;
        let last_refresh = refresh.last_refresh;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        let (last_failure_at, last_failure_reason) = last_failure(self.path())
            .map(|failure| (failure.time, failure.reason))
            .unzip();
        Ok(Status {
            store: self.path().to_owned(),
            last_refresh: last_refresh
                .map(|seconds| rfc3339(UNIX_EPOCH + std::time::Duration::from_secs(seconds))),
            age_seconds: last_refresh.map(|seconds| now.saturating_sub(seconds)),
            last_full_resync: self.sync_state()?.last_full_resync,
            last_cost: last_cost(&self.root().join("refresh"), &repository)?,
            project_scope_missing: refresh.project_scope != ProjectScope::Present,
            rate_limited_until: None,
            last_failure_at,
            last_failure_reason,
            repository,
        })
    }
}

/// The newest line of `repository` in the daily files of `directory`.
fn last_cost(directory: &Path, repository: &str) -> io::Result<Option<LoggedCost>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut days = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    days.retain(|file| file.extension().is_some_and(|extension| extension == "tsv"));
    // The files are named after their day, the lines appended in order.
    days.sort();
    for day in days.iter().rev() {
        let text = String::from_utf8_lossy(&fs::read(day)?).into_owned();
        let found = text.lines().rev().find_map(|line| parse(line, repository));
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

fn parse(line: &str, repository: &str) -> Option<LoggedCost> {
    let values: Vec<&str> = line.split('\t').collect();
    let [time, of, rest_calls, graphql_points, ref more @ ..] = *values.as_slice() else {
        return None;
    };
    if of != repository {
        return None;
    }
    // After the free requests, the routes and the kind of the token.
    let count = |columns| LoggedCount::parse(more.get(columns)?).ok()?;
    Some(LoggedCost {
        time: time.to_owned(),
        rest_calls: rest_calls.parse().ok()?,
        graphql_points: graphql_points.parse().ok()?,
        core: count(3..7),
        graphql: count(7..11),
    })
}
