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

/// What narrows [`Mirror::pull_requests`]; a pull request has to meet every
/// filter that is set.
#[derive(Debug, Clone, Default)]
pub struct PullRequestsFilter {
    pub state: PullRequestStateFilter,
    /// Only pull requests with every one of these labels, in any case.
    pub labels: Vec<String>,
    /// Only pull requests that merge into this branch, as it is written.
    pub base: Option<String>,
    /// Only pull requests of this branch, as it is written.
    pub head: Option<String>,
    /// Only pull requests of this login, in any case.
    pub author: Option<String>,
    /// Only drafts with `true`, only others with `false`.
    pub draft: Option<bool>,
    /// Only pull requests that close this issue of the repository.
    pub closes: Option<u64>,
    /// At most this many of those the other filters leave, the newest; all
    /// without one.
    pub limit: Option<usize>,
}

impl PullRequestsFilter {
    /// Whether `pull_request` of the repository `repository`, as
    /// [`IssueRef::repo`](crate::IssueRef::repo) names it, meets every filter;
    /// the `limit` is none.
    pub(super) fn matches(&self, pull_request: &PullRequest, repository: &str) -> bool {
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        self.state.matches(pull_request.state)
            && self
                .labels
                .iter()
                .all(|wanted| pull_request.labels.iter().any(|l| same(&l.name, wanted)))
            && self
                .base
                .as_ref()
                .is_none_or(|base| pull_request.base_ref_name == *base)
            && self
                .head
                .as_ref()
                .is_none_or(|head| pull_request.head_ref_name == *head)
            && self.author.as_ref().is_none_or(|wanted| {
                pull_request
                    .author
                    .as_ref()
                    .is_some_and(|author| same(author, wanted))
            })
            && self
                .draft
                .is_none_or(|draft| pull_request.is_draft == draft)
            && self.closes.is_none_or(|number| {
                pull_request
                    .closes
                    .iter()
                    .any(|issue| issue.repo == repository && issue.number == number)
            })
    }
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
            .filter(|pull_request| filter.matches(pull_request, self.names().2))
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
