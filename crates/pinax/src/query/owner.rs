//! The questions over the copies of an owner, merged from the answers of each.

use std::cmp::Reverse;

use serde::Serialize;

use super::{Answer, Blocked, Blocker, IssueSummary, Milestone, ReadyFilter, ReadyOrder};
use crate::store::{MilestoneInfo, Mirror, Result, State};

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
