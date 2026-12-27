//! The questions over the copies of an owner, merged from the answers of each.

use std::cell::RefCell;
use std::cmp::Reverse;

use serde::Serialize;

use super::{
    Answer, Blocked, Blocker, IssueSummary, IssuesFilter, ListedIssue, Milestone,
    PullRequestsFilter, ReadyFilter, ReadyOrder, SearchFilter, SearchHit,
};
use crate::store::{Error, MilestoneInfo, Mirror, PullRequest, Result, State};

/// The answer over the copies of an owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Across<T> {
    /// The oldest [`Answer::as_of`] of the copies in `answered`; `None` when
    /// there is none, or when one of them was never refreshed.
    pub as_of: Option<String>,
    pub result: T,
    /// The copies that could not answer, in the order they were given.
    pub failed: Vec<Failed>,
    /// The repositories whose answer is in `result`, as `owner/repo`; one
    /// with nothing to list is among them. Not part of the JSON.
    #[serde(skip)]
    pub answered: Vec<String>,
}

/// A repository of an owner that could not answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failed {
    /// `owner/repo`.
    pub repo: String,
    pub error: String,
}

/// An item of one repository, in the answer over many.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InRepo<T> {
    /// `owner/repo`.
    pub repo: String,
    #[serde(flatten)]
    pub item: T,
}

/// An open issue and what blocks it, with its repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockedIn {
    pub issue: InRepo<IssueSummary>,
    pub blockers: Vec<Blocker>,
}

/// A milestone of the same title read in every repository that has one: the
/// fields of the first, the counts of all, the issues of all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MilestoneAcross {
    pub title: String,
    pub number: Option<u64>,
    pub description: Option<String>,
    pub state: Option<State>,
    pub due_on: Option<String>,
    pub html_url: Option<String>,
    pub open_issues: Option<u64>,
    pub closed_issues: Option<u64>,
    pub issues: Vec<InRepo<IssueSummary>>,
}

/// Asks each copy. A store that was never refreshed is no copy and is left
/// out, as is one `ask` returns `None` for; one that cannot be read is listed
/// as failed.
fn gather<T>(
    mirrors: &[Mirror],
    ask: impl Fn(&Mirror) -> Result<Option<Answer<T>>>,
) -> Across<Vec<(String, T)>> {
    let (mut parts, mut failed, mut answered) = (Vec::new(), Vec::new(), Vec::new());
    let mut as_ofs = Vec::new();
    for mirror in mirrors {
        let repo = mirror.full_name();
        let asked = mirror.is_refreshed().and_then(
            |refreshed| {
                if refreshed { ask(mirror) } else { Ok(None) }
            },
        );
        match asked {
            Ok(Some(answer)) => {
                as_ofs.push(answer.as_of);
                answered.push(repo.clone());
                parts.push((repo, answer.result));
            }
            Ok(None) => {}
            Err(error) => failed.push(Failed {
                repo,
                error: error.to_string(),
            }),
        }
    }
    // RFC 3339 in UTC sorts as time does; one never refreshed makes it unknown.
    let as_of = as_ofs.into_iter().collect::<Option<Vec<String>>>();
    Across {
        as_of: as_of.and_then(|as_ofs| as_ofs.into_iter().min()),
        result: parts,
        failed,
        answered,
    }
}

impl<T> Across<T> {
    fn map<R>(self, merge: impl FnOnce(T) -> R) -> Across<R> {
        Across {
            as_of: self.as_of,
            result: merge(self.result),
            failed: self.failed,
            answered: self.answered,
        }
    }
}

fn in_repo<T, U>(parts: Vec<(String, Vec<T>)>, wrap: impl Fn(String, T) -> U) -> Vec<U> {
    let wrap = &wrap;
    parts
        .into_iter()
        .flat_map(|(repo, items)| items.into_iter().map(move |item| wrap(repo.clone(), item)))
        .collect()
}

/// [`Mirror::ready`] over `mirrors`, the copies of an owner as
/// [`Mirror::all_of`] opens them. It refreshes none.
///
/// The issues are in the order of `mirrors`, then by number; with
/// [`ReadyOrder::Unblocks`] those that the most issues wait for come first,
/// then by number. With a milestone, a copy without it is left out, and
/// [`Across::answered`] is empty when no copy has it.
#[must_use]
pub fn ready_across(mirrors: &[Mirror], filter: &ReadyFilter) -> Across<Vec<InRepo<IssueSummary>>> {
    let gathered = gather(mirrors, |mirror| {
        if let Some(title) = &filter.milestone
            && mirror.milestone(title)?.result.is_none()
        {
            return Ok(None);
        }
        mirror.ready(filter).map(Some)
    });
    gathered.map(|parts| {
        let mut issues = in_repo(parts, |repo, item| InRepo { repo, item });
        if filter.order == ReadyOrder::Unblocks {
            // Stable: the same count and number stay by repository.
            issues.sort_by_key(|issue| (Reverse(issue.item.unblocks), issue.item.number));
        }
        issues
    })
}

/// [`Mirror::blocked`] over `mirrors`, in their order, then by number. It
/// refreshes none.
#[must_use]
pub fn blocked_across(mirrors: &[Mirror]) -> Across<Vec<BlockedIn>> {
    gather(mirrors, |mirror| mirror.blocked().map(Some)).map(|parts| {
        in_repo(parts, |repo, Blocked { issue, blockers }| BlockedIn {
            issue: InRepo { repo, item: issue },
            blockers,
        })
    })
}

/// [`Mirror::milestone`] over `mirrors`: the milestone of every copy that has
/// one for `name`, merged; the fields and the title are those of the first.
/// `None` when no copy that answered has it: [`Across::failed`] then tells
/// whether one could not be asked. It refreshes none.
#[must_use]
pub fn milestone_across(mirrors: &[Mirror], name: &str) -> Across<Option<MilestoneAcross>> {
    let gathered = gather(mirrors, |mirror| {
        let Answer { as_of, result } = mirror.milestone(name)?;
        Ok(result.map(|result| Answer { as_of, result }))
    });
    gathered.map(|parts| {
        let mut merged: Option<MilestoneAcross> = None;
        for (repo, milestone) in parts {
            let Milestone {
                title,
                number,
                description,
                state,
                due_on,
                html_url,
                open_issues,
                closed_issues,
                issues,
            } = milestone;
            let issues = issues.into_iter().map(|item| InRepo {
                repo: repo.clone(),
                item,
            });
            match &mut merged {
                None => {
                    merged = Some(MilestoneAcross {
                        title,
                        number,
                        description,
                        state,
                        due_on,
                        html_url,
                        open_issues,
                        closed_issues,
                        issues: issues.collect(),
                    });
                }
                Some(first) => {
                    let sum = |a: Option<u64>, b: Option<u64>| match (a, b) {
                        (Some(a), Some(b)) => Some(a + b),
                        (a, b) => a.or(b),
                    };
                    first.open_issues = sum(first.open_issues, open_issues);
                    first.closed_issues = sum(first.closed_issues, closed_issues);
                    first.issues.extend(issues);
                }
            }
        }
        merged
    })
}

/// [`Mirror::milestones`] over `mirrors`, in their order, then by title as
/// there. It refreshes none.
#[must_use]
pub fn milestones_across(mirrors: &[Mirror]) -> Across<Vec<InRepo<MilestoneInfo>>> {
    gather(mirrors, |mirror| mirror.milestones().map(Some))
        .map(|parts| in_repo(parts, |repo, item| InRepo { repo, item }))
}

/// [`Mirror::issues`] over `mirrors`: the most recently updated first over all
/// of them; of two updated at the same time, the higher number first, then in
/// the order of `mirrors`. The limit counts over all. With a milestone, a copy
/// without it is left out, and [`Across::answered`] is empty when no copy has
/// it. [`IssuesFilter::parent`] names an issue of one repository by its number:
/// leave it `None`. It refreshes none.
#[must_use]
pub fn issues_across(
    mirrors: &[Mirror],
    filter: &IssuesFilter,
) -> Across<Vec<InRepo<ListedIssue>>> {
    let gathered = gather(mirrors, |mirror| {
        if let Some(title) = &filter.milestone
            && mirror.milestone(title)?.result.is_none()
        {
            return Ok(None);
        }
        mirror.issues(filter).map(Some)
    });
    gathered.map(|parts| {
        newest(
            in_repo(parts, |repo, item| InRepo { repo, item }),
            |issue| (issue.item.updated_at.clone(), issue.item.number),
            filter.limit,
        )
    })
}

/// [`Mirror::pull_requests`] over `mirrors`, ordered and limited as
/// [`issues_across`] orders and limits issues. It refreshes none.
#[must_use]
pub fn pull_requests_across(
    mirrors: &[Mirror],
    filter: &PullRequestsFilter,
) -> Across<Vec<InRepo<PullRequest>>> {
    gather(mirrors, |mirror| mirror.pull_requests(filter).map(Some)).map(|parts| {
        newest(
            in_repo(parts, |repo, item| InRepo { repo, item }),
            |pull_request| {
                (
                    pull_request.item.updated_at.clone(),
                    pull_request.item.number,
                )
            },
            filter.limit,
        )
    })
}

/// [`Mirror::search`] over `mirrors`. Each copy has its own index, so the ranks
/// of two copies do not compare: each gives its best hits up to the limit, and
/// all of them are ordered and limited as [`issues_across`] orders and limits
/// issues. It refreshes none.
///
/// # Errors
///
/// [`Error::InvalidQuery`] for a query that is not valid FTS5 syntax. A copy
/// that cannot be read is in [`Across::failed`] instead.
pub fn search_across(
    mirrors: &[Mirror],
    query: &str,
    filter: &SearchFilter,
) -> Result<Across<Vec<InRepo<SearchHit>>>> {
    hits_across(mirrors, query, filter, Mirror::search)
}

/// [`search_across`] with the snippets of [`Mirror::search_unmarked`].
///
/// # Errors
///
/// As [`search_across`].
pub fn search_across_unmarked(
    mirrors: &[Mirror],
    query: &str,
    filter: &SearchFilter,
) -> Result<Across<Vec<InRepo<SearchHit>>>> {
    hits_across(mirrors, query, filter, Mirror::search_unmarked)
}

/// [`Mirror::search`] or [`Mirror::search_unmarked`].
type Search = fn(&Mirror, &str, &SearchFilter) -> Result<Answer<Vec<SearchHit>>>;

fn hits_across(
    mirrors: &[Mirror],
    query: &str,
    filter: &SearchFilter,
    search: Search,
) -> Result<Across<Vec<InRepo<SearchHit>>>> {
    let invalid = RefCell::new(None);
    let gathered = gather(mirrors, |mirror| {
        let Answer { as_of, result } = match search(mirror, query, filter) {
            Err(Error::InvalidQuery(reason)) => {
                invalid.replace(Some(reason));
                return Ok(None);
            }
            answer => answer?,
        };
        let mut hits = Vec::with_capacity(result.len());
        for hit in result {
            // An issue removed by a write in between is left out.
            if let Some(issue) = mirror.issue(hit.number)? {
                hits.push((issue.updated_at, hit));
            }
        }
        Ok(Some(Answer {
            as_of,
            result: hits,
        }))
    });
    if let Some(reason) = invalid.into_inner() {
        return Err(Error::InvalidQuery(reason));
    }
    Ok(gathered.map(|parts| {
        let hits = in_repo(parts, |repo, (updated_at, item)| {
            (updated_at, InRepo { repo, item })
        });
        newest(
            hits,
            |(updated_at, hit)| (updated_at.clone(), hit.item.number),
            filter.limit,
        )
        .into_iter()
        .map(|(_, hit)| hit)
        .collect()
    }))
}

/// The items with the greatest `key`, an update time and a number, first; at
/// most `limit`. Timestamps of one format sort as text.
fn newest<T>(mut items: Vec<T>, key: impl Fn(&T) -> (String, u64), limit: Option<usize>) -> Vec<T> {
    // Stable: the same time and number stay by repository.
    items.sort_by_cached_key(|item| Reverse(key(item)));
    items.truncate(limit.unwrap_or(usize::MAX));
    items
}
