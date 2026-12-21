//! The pull requests of the repository, apart from its issues.

use std::time::{Duration, UNIX_EPOCH};

use std::collections::BTreeMap;

use serde::Serialize;

use super::Answer;
use crate::store::{Mirror, PullRequest, PullRequestState, Result};
use crate::sync::rfc3339;

/// An open pull request that closes an issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClosingPullRequest {
    pub number: u64,
    pub title: String,
    pub is_draft: bool,
    pub head_ref_name: String,
}

/// Which pull requests [`Mirror::pull_requests`] lists by their state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PullRequestStateFilter {
    #[default]
    Open,
    /// Closed, merged or not, as `gh pr list --state closed`.
    Closed,
    Merged,
    All,
}

impl PullRequestStateFilter {
    fn matches(self, state: PullRequestState) -> bool {
        match self {
            Self::Open => state == PullRequestState::Open,
            Self::Closed => state != PullRequestState::Open,
            Self::Merged => state == PullRequestState::Merged,
            Self::All => true,
        }
    }
}

/// What narrows [`Mirror::pull_requests`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PullRequestsFilter {
    pub state: PullRequestStateFilter,
    /// At most this many, the newest; all without one.
    pub limit: Option<usize>,
}

impl Mirror {
    /// The pull requests the `filter` selects, the most recently updated first;
    /// of two updated at the same time, the higher number first.
    ///
    /// # Errors
    ///
    /// Fails when the store cannot be read.
    pub fn pull_requests(&self, filter: &PullRequestsFilter) -> Result<Answer<Vec<PullRequest>>> {
        let (pull_requests, last_refresh) = self.pull_request_snapshot()?;
        let mut selected: Vec<PullRequest> = pull_requests
            .into_values()
            .filter(|pull_request| filter.state.matches(pull_request.state))
            .collect();
        selected.sort_by(|a, b| (&b.updated_at, b.number).cmp(&(&a.updated_at, a.number)));
        selected.truncate(filter.limit.unwrap_or(usize::MAX));
        Ok(answer(last_refresh, selected))
    }

    /// Pull request `number` with its labels and the issues it closes; `None`
    /// when the store has no such pull request.
    ///
    /// # Errors
    ///
    /// Fails when the store cannot be read.
    pub fn pull_request(&self, number: u64) -> Result<Answer<Option<PullRequest>>> {
        let (mut pull_requests, last_refresh) = self.pull_request_snapshot()?;
        Ok(answer(last_refresh, pull_requests.remove(&number)))
    }
}

impl Mirror {
    /// The open pull requests that close an issue of this repository, by issue
    /// number, each list by pull request number.
    pub(super) fn closing_pull_requests(&self) -> Result<BTreeMap<u64, Vec<ClosingPullRequest>>> {
        let (pull_requests, _) = self.pull_request_snapshot()?;
        let repository = self.names().2;
        let mut closing: BTreeMap<u64, Vec<ClosingPullRequest>> = BTreeMap::new();
        for pull_request in pull_requests.values() {
            if pull_request.state != PullRequestState::Open {
                continue;
            }
            for issue in pull_request.closes.iter().filter(|c| c.repo == repository) {
                closing
                    .entry(issue.number)
                    .or_default()
                    .push(ClosingPullRequest {
                        number: pull_request.number,
                        title: pull_request.title.clone(),
                        is_draft: pull_request.is_draft,
                        head_ref_name: pull_request.head_ref_name.clone(),
                    });
            }
        }
        Ok(closing)
    }
}

fn answer<T>(last_refresh: Option<u64>, result: T) -> Answer<T> {
    Answer {
        as_of: last_refresh.map(|seconds| rfc3339(UNIX_EPOCH + Duration::from_secs(seconds))),
        result,
    }
}
