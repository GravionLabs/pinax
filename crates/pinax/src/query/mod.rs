//! The questions agents ask, answered from the store without a request to GitHub.
//!
//! An answer may be stale: each carries the age of its data in
//! [`Answer::as_of`], and a read that decides a write reads GitHub live
//! (ADR 0001).
//!
//! A link into another repository is followed into the store of that
//! repository, when there is one. The state of a blocker there is also read by a
//! refresh of this repository; the newer of the two wins. Without either it is
//! unknown, and an unknown blocker counts as open.

mod graph;
mod milestone;
mod owner;
mod pull_request;
#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

pub use graph::{Graph, GraphEdge, GraphFilter, GraphNode};
pub use owner::{
    Across, BlockedIn, Failed, InRepo, MilestoneAcross, blocked_across, issues_across,
    milestone_across, milestones_across, pull_requests_across, ready_across, search_across,
    search_across_unmarked,
};
pub use pull_request::{ClosingPullRequest, PullRequestStateFilter, PullRequestsFilter};

use crate::store::{
    Comment, Issue, IssueRef, MilestoneInfo, Mirror, ProjectItem, Result, Snapshot, State,
};
use crate::sync::rfc3339;

/// The kinds `ready` lists by default, as the deliver loop does.
const READY_KINDS: [&str; 2] = ["pbi", "bug"];
/// Labels that hold an issue back by default, as in the deliver loop.
const HOLD_LABELS: [&str; 5] = [
    "needs-decision",
    "needs-refinement",
    "interactive",
    "release-test",
    "decision:*",
];
const READY_LABEL: &str = "ready";

/// An answer and the age of the data it is based on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Answer<T> {
    /// When the oldest store the answer read was last refreshed, as RFC 3339;
    /// `None` when one of them was never refreshed.
    pub as_of: Option<String>,
    pub result: T,
}

/// An issue of this repository, without its text and links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueSummary {
    pub number: u64,
    pub title: String,
    /// The level of a `[Level] …` title.
    pub level: Option<String>,
    pub state: State,
    pub labels: Vec<String>,
    pub milestone: Option<String>,
    /// The logins it is assigned to.
    pub assignees: Vec<String>,
    /// When it was last updated, as RFC 3339.
    pub updated_at: String,
    /// The open pull requests that close it; only [`Mirror::ready`] reads
    /// them, and the field is left out of the JSON when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pull_requests: Vec<ClosingPullRequest>,
    /// The open issues of the repository that wait for it, directly or through
    /// other open issues; only [`Mirror::ready`] with [`ReadyOrder::Unblocks`]
    /// counts them, and the field is left out of the JSON otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unblocks: Option<usize>,
}

impl From<&Issue> for IssueSummary {
    fn from(issue: &Issue) -> Self {
        Self {
            number: issue.number,
            title: issue.title.clone(),
            level: issue.level().map(str::to_owned),
            state: issue.state,
            labels: issue.labels.clone(),
            milestone: issue.milestone.clone(),
            assignees: issue.assignees.clone(),
            updated_at: issue.updated_at.clone(),
            pull_requests: Vec::new(),
            unblocks: None,
        }
    }
}

/// The order of [`Mirror::ready`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReadyOrder {
    #[default]
    Number,
    /// The issues that the most open issues wait for first, then by number.
    Unblocks,
}

/// What [`Mirror::ready`] lists. The default is the rules of the deliver loop;
/// [`crate::sync::configured_ready_filter`] has those of the user.
#[derive(Debug, Clone)]
pub struct ReadyFilter {
    /// Only issues with the label `ready`.
    pub ready_label: bool,
    /// Only issues of this milestone, and those below its open Features. The
    /// title is found as by [`Mirror::milestone`].
    pub milestone: Option<String>,
    /// Only issues of these kinds: the title starts with `[<kind>]` or a label
    /// has the name, in any case. Empty: every issue without an open sub-issue,
    /// since a parent is done through its children; one of unknown state counts
    /// as open.
    pub kinds: Vec<String>,
    /// An issue with one of these labels, in any case, is left out; a `*` at
    /// the end matches any rest. Empty: no label holds an issue back.
    pub hold_labels: Vec<String>,
    /// Only issues without an assignee.
    pub unassigned: bool,
    pub order: ReadyOrder,
}

impl Default for ReadyFilter {
    fn default() -> Self {
        Self {
            ready_label: false,
            milestone: None,
            kinds: READY_KINDS.map(str::to_owned).into(),
            hold_labels: HOLD_LABELS.map(str::to_owned).into(),
            unassigned: false,
            order: ReadyOrder::Number,
        }
    }
}

/// Which issues [`Mirror::issues`] lists by their state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StateFilter {
    #[default]
    Open,
    Closed,
    All,
}

impl StateFilter {
    fn matches(self, state: State) -> bool {
        match self {
            Self::Open => state == State::Open,
            Self::Closed => state == State::Closed,
            Self::All => true,
        }
    }
}

/// What narrows [`Mirror::issues`].
#[derive(Debug, Clone, Default)]
pub struct IssuesFilter {
    pub state: StateFilter,
    /// Only issues with a Project item whose Status has this name, in any
    /// case and in any Project.
    pub status: Option<String>,
    /// Only issues with every one of these labels, in any case.
    pub labels: Vec<String>,
    /// Only issues that have this milestone themselves; the title is found as
    /// by [`Mirror::milestone`]. None are listed for an unknown one.
    pub milestone: Option<String>,
    /// Only issues assigned to this login, in any case.
    pub assignee: Option<String>,
    /// Only the direct sub-issues of this issue of the repository.
    pub parent: Option<u64>,
    /// Only issues last updated at this time or later.
    pub updated_since: Option<SystemTime>,
    /// At most this many, the newest; all without one.
    pub limit: Option<usize>,
}

/// What narrows [`Mirror::search`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchFilter {
    pub state: StateFilter,
    /// At most this many, the best; all without one.
    pub limit: Option<usize>,
}

/// The query for [`Mirror::search`] that finds plain words: `words` is split at
/// white space, and each term is searched as it stands, all of them in one
/// issue. No character or word has a meaning of its own, so `gh-wrapper` finds
/// `gh` next to `wrapper`. A term without a letter or digit is left out; `None`
/// when none is left.
#[must_use]
pub fn query_of_words(words: &str) -> Option<String> {
    let terms: Vec<String> = words
        // FTS5 ends a query at a NUL.
        .split(|c: char| c.is_whitespace() || c == '\0')
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// An issue whose text matches a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub number: u64,
    pub title: String,
    pub state: State,
    pub labels: Vec<String>,
    /// The words around the match in the title, body or comments, the matched
    /// ones between `**`, without a mark from [`Mirror::search_unmarked`].
    pub snippet: String,
}

/// An issue of this repository with its links, without its body and comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedIssue {
    pub number: u64,
    pub title: String,
    /// The level of a `[Level] …` title.
    pub level: Option<String>,
    /// `None` when GitHub names no author.
    pub author: Option<String>,
    pub state: State,
    pub state_reason: Option<String>,
    pub milestone: Option<String>,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub parent: Option<IssueRef>,
    pub sub_issues: Vec<IssueRef>,
    pub sub_issues_total: usize,
    /// The sub-issues known to be closed as completed, not as not planned or as
    /// a duplicate.
    pub sub_issues_completed: usize,
    /// Every blocker, closed ones included.
    pub blocked_by: Vec<Blocker>,
    /// The Projects it is in with their Status, as in [`Issue`].
    pub project_items: Vec<ProjectItem>,
}

/// A blocker of an issue and its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocker {
    /// `owner/repo#n`.
    pub issue: String,
    /// `None` when no store knows the state.
    pub state: Option<State>,
}

/// An open issue and what blocks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocked {
    pub issue: IssueSummary,
    pub blockers: Vec<Blocker>,
}

/// An issue and its sub-issues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TreeNode {
    /// `owner/repo#n`.
    pub issue: String,
    /// `None`, as is `level`, when no store has the issue; `state` is then
    /// known only for a blocker.
    pub title: Option<String>,
    pub level: Option<String>,
    pub state: Option<State>,
    pub sub_issues: Vec<TreeNode>,
}

/// A milestone and its issues, open and closed. The fields of
/// [`MilestoneInfo`] are `None` for a milestone only the issues name: the store
/// has not read the milestones yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Milestone {
    /// The full title, which may differ from the name asked for.
    pub title: String,
    pub number: Option<u64>,
    pub description: Option<String>,
    pub state: Option<State>,
    /// RFC 3339; `None` also without a due date.
    pub due_on: Option<String>,
    pub html_url: Option<String>,
    /// As GitHub counts them, with pull requests.
    pub open_issues: Option<u64>,
    pub closed_issues: Option<u64>,
    pub issues: Vec<IssueSummary>,
}

/// Everything the store holds about one issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueDetail {
    #[serde(flatten)]
    pub issue: Issue,
    /// The level of a `[Level] …` title.
    pub level: Option<String>,
    /// Oldest first.
    pub comments: Vec<Comment>,
    /// The open pull requests that close it, by number; left out of the JSON
    /// when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pull_requests: Vec<ClosingPullRequest>,
}

impl Mirror {
    /// The issues the `filter` selects, the most recently updated first; of two
    /// updated at the same time, the higher number first.
    ///
    /// # Errors
    ///
    /// Fails when a store cannot be read.
    pub fn issues(&self, filter: &IssuesFilter) -> Result<Answer<Vec<ListedIssue>>> {
        let mut stores = Stores::new(self)?;
        let status = filter.status.as_deref().map(str::to_lowercase);
        let labels: Vec<String> = filter.labels.iter().map(|l| l.to_lowercase()).collect();
        let assignee = filter.assignee.as_deref().map(str::to_lowercase);
        // `None` inside: the store knows no milestone of that name.
        let milestone = filter
            .milestone
            .as_deref()
            .map(|name| stores.milestone_title(name));
        let parent = filter.parent.map(|number| IssueRef {
            repo: self.names().2.to_owned(),
            number,
        });
        // The stored times are whole seconds: a fraction counts as the next one.
        let since = filter.updated_since.map(|time| {
            let fraction = time
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|duration| duration.subsec_nanos() > 0);
            rfc3339(time + Duration::from_secs(u64::from(fraction)))
        });
        let mut selected: Vec<&Issue> = stores
            .own
            .issues
            .values()
            .filter(|issue| filter.state.matches(issue.state))
            .filter(|issue| {
                status
                    .as_deref()
                    .is_none_or(|status| has_status(issue, status))
            })
            .filter(|issue| {
                labels
                    .iter()
                    .all(|wanted| issue.labels.iter().any(|l| l.to_lowercase() == *wanted))
            })
            .filter(|issue| {
                milestone.is_none_or(|title| title.is_some() && issue.milestone.as_deref() == title)
            })
            .filter(|issue| {
                assignee
                    .as_deref()
                    .is_none_or(|wanted| issue.assignees.iter().any(|a| a.to_lowercase() == wanted))
            })
            .filter(|issue| parent.is_none() || issue.parent == parent)
            // Timestamps of one format sort as text.
            .filter(|issue| {
                since
                    .as_ref()
                    .is_none_or(|since| issue.updated_at >= *since)
            })
            .collect();
        selected.sort_by(|a, b| (&b.updated_at, b.number).cmp(&(&a.updated_at, a.number)));
        selected.truncate(filter.limit.unwrap_or(usize::MAX));
        let selected: Vec<Issue> = selected.into_iter().cloned().collect();
        let mut issues = Vec::with_capacity(selected.len());
        for issue in selected {
            issues.push(stores.listed(issue)?);
        }
        Ok(stores.answer(issues))
    }

    /// The issues whose title, body or comments match `query`, in FTS5 query
    /// syntax (words, `"phrases"`, `OR`, `NOT`, prefixes `word*`), the best
    /// match by `bm25` first.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidQuery`](crate::Error::InvalidQuery) for a query that is
    /// not valid FTS5 syntax; fails when the store cannot be read.
    pub fn search(&self, query: &str, filter: &SearchFilter) -> Result<Answer<Vec<SearchHit>>> {
        self.hits(query, filter, "**")
    }

    /// [`Mirror::search`] with no mark around the matched words of a snippet,
    /// for a text a person reads. A `**` of the issue itself stays.
    ///
    /// # Errors
    ///
    /// As [`Mirror::search`].
    pub fn search_unmarked(
        &self,
        query: &str,
        filter: &SearchFilter,
    ) -> Result<Answer<Vec<SearchHit>>> {
        self.hits(query, filter, "")
    }

    fn hits(
        &self,
        query: &str,
        filter: &SearchFilter,
        mark: &str,
    ) -> Result<Answer<Vec<SearchHit>>> {
        let state = match filter.state {
            StateFilter::Open => Some(State::Open),
            StateFilter::Closed => Some(State::Closed),
            StateFilter::All => None,
        };
        let found = self.search_index(query, state, filter.limit, mark)?;
        let stores = Stores::new(self)?;
        // An issue removed by a write in between is left out.
        let hits = found
            .into_iter()
            .filter_map(|(number, snippet)| {
                let issue = stores.own.issues.get(&number)?;
                Some(SearchHit {
                    number,
                    title: issue.title.clone(),
                    state: issue.state,
                    labels: issue.labels.clone(),
                    snippet,
                })
            })
            .collect();
        Ok(stores.answer(hits))
    }

    /// Issue `number` with its links and comments; `None` when the store has no
    /// such issue.
    ///
    /// # Errors
    ///
    /// Fails when the store cannot be read.
    pub fn show(&self, number: u64) -> Result<Answer<Option<IssueDetail>>> {
        let stores = Stores::new(self)?;
        let detail = match stores.own.issues.get(&number) {
            Some(issue) => Some(IssueDetail {
                level: issue.level().map(str::to_owned),
                comments: self.comments(number)?,
                pull_requests: self
                    .closing_pull_requests()?
                    .remove(&number)
                    .unwrap_or_default(),
                issue: issue.clone(),
            }),
            None => None,
        };
        Ok(stores.answer(detail))
    }

    /// The open issues of the kinds of `filter` (PBIs and Bugs by default)
    /// without a hold label and without a blocker that holds, in the order of
    /// `filter`. A
    /// blocker holds until it is closed as completed: one closed as not planned
    /// or as a duplicate still holds, as in the deliver loop. The ready mark and
    /// `Requires:` lines are not checked.
    ///
    /// # Errors
    ///
    /// Fails when a store cannot be read.
    pub fn ready(&self, filter: &ReadyFilter) -> Result<Answer<Vec<IssueSummary>>> {
        let mut stores = Stores::new(self)?;
        let mut closing = self.closing_pull_requests()?;
        let issues = &stores.own.issues;
        let in_milestone = filter.milestone.as_deref().map(|name| stores.planned(name));
        let candidates: Vec<Issue> = issues
            .values()
            .filter(|issue| {
                issue.state == State::Open
                    && (filter.kinds.is_empty()
                        || filter.kinds.iter().any(|kind| is_kind(issue, kind)))
                    && !is_held(issue, &filter.hold_labels)
                    && (!filter.ready_label || has_ready_label(issue))
                    && (!filter.unassigned || issue.assignees.is_empty())
                    && in_milestone
                        .as_ref()
                        .is_none_or(|numbers| numbers.contains(&issue.number))
            })
            .cloned()
            .collect();
        let mut ready = Vec::new();
        'candidates: for issue in &candidates {
            if filter.kinds.is_empty() {
                for child in &issue.sub_issues {
                    if stores
                        .state(child)?
                        .is_none_or(|known| known.state == State::Open)
                    {
                        continue 'candidates;
                    }
                }
            }
            for blocker in &issue.blocked_by {
                if !stores
                    .state(blocker)?
                    .is_some_and(|known| known.is_completed())
                {
                    continue 'candidates;
                }
            }
            let mut summary = IssueSummary::from(issue);
            summary.pull_requests = closing.remove(&issue.number).unwrap_or_default();
            ready.push(summary);
        }
        if filter.order == ReadyOrder::Unblocks {
            let waiting = stores.waiting();
            for summary in &mut ready {
                summary.unblocks = Some(count_waiting(&waiting, summary.number));
            }
            // Stable: issues with the same count stay by number.
            ready.sort_by_key(|summary| Reverse(summary.unblocks));
        }
        Ok(stores.answer(ready))
    }

    /// The open issues with a blocker that is open or unknown, by number.
    ///
    /// # Errors
    ///
    /// Fails when a store cannot be read.
    pub fn blocked(&self) -> Result<Answer<Vec<Blocked>>> {
        let mut stores = Stores::new(self)?;
        let open: Vec<Issue> = stores
            .own
            .issues
            .values()
            .filter(|issue| issue.state == State::Open && !issue.blocked_by.is_empty())
            .cloned()
            .collect();
        let mut blocked = Vec::new();
        for issue in &open {
            let mut blockers = Vec::new();
            for reference in &issue.blocked_by {
                let state = stores.state(reference)?.map(|known| known.state);
                if state != Some(State::Closed) {
                    blockers.push(Blocker {
                        issue: stores.name(reference),
                        state,
                    });
                }
            }
            if !blockers.is_empty() {
                blocked.push(Blocked {
                    issue: issue.into(),
                    blockers,
                });
            }
        }
        Ok(stores.answer(blocked))
    }

    /// Issue `number` and its sub-issues, recursively; `None` when the store has
    /// no such issue.
    ///
    /// # Errors
    ///
    /// Fails when a store cannot be read.
    pub fn tree(&self, number: u64) -> Result<Answer<Option<TreeNode>>> {
        let mut stores = Stores::new(self)?;
        let tree = if stores.own.issues.contains_key(&number) {
            let root = IssueRef {
                repo: self.names().2.to_owned(),
                number,
            };
            Some(stores.node(&root, &mut BTreeSet::new())?)
        } else {
            None
        };
        Ok(stores.answer(tree))
    }

    /// The issues of the milestone `name`, found as the skill `github-milestone`
    /// finds it: by its title, by `M<n>` with or without topic, version and
    /// leading zeros, or by the version in the parentheses. `None` when there
    /// is no such milestone.
    ///
    /// # Errors
    ///
    /// Fails when the store cannot be read.
    pub fn milestone(&self, name: &str) -> Result<Answer<Option<Milestone>>> {
        let stores = Stores::new(self)?;
        let milestone = stores.milestone_title(name).map(|title| {
            let info = stores
                .own
                .milestones
                .iter()
                .find(|milestone| milestone.title == title);
            Milestone {
                title: title.to_owned(),
                number: info.map(|info| info.number),
                description: info.and_then(|info| info.description.clone()),
                state: info.map(|info| info.state),
                due_on: info.and_then(|info| info.due_on.clone()),
                html_url: info.map(|info| info.html_url.clone()),
                open_issues: info.map(|info| info.open_issues),
                closed_issues: info.map(|info| info.closed_issues),
                issues: stores
                    .own
                    .issues
                    .values()
                    .filter(|issue| issue.milestone.as_deref() == Some(title))
                    .map(IssueSummary::from)
                    .collect(),
            }
        });
        Ok(stores.answer(milestone))
    }

    /// Every milestone of the repository, open and closed, by title: those
    /// named `M<n>[.<m>] [Topic] [(x.y.z)]` first, their number parts read as
    /// numbers, then the other ones.
    ///
    /// # Errors
    ///
    /// Fails when the store cannot be read.
    pub fn milestones(&self) -> Result<Answer<Vec<MilestoneInfo>>> {
        let stores = Stores::new(self)?;
        let mut milestones = stores.own.milestones.clone();
        milestones.sort_by(|a, b| milestone::order(&a.title).cmp(&milestone::order(&b.title)));
        Ok(stores.answer(milestones))
    }
}

/// The state of an issue and why it has it.
struct Known {
    state: State,
    reason: Option<String>,
}

impl Known {
    /// Closed as completed: only then a blocker no longer holds.
    fn is_completed(&self) -> bool {
        self.state == State::Closed
            && !matches!(self.reason.as_deref(), Some("not_planned" | "duplicate"))
    }
}

/// The stores one query reads, each loaded once.
struct Stores<'a> {
    mirror: &'a Mirror,
    own: Snapshot,
    /// The stores of other repositories of the owner; `None` without one.
    others: BTreeMap<String, Option<Snapshot>>,
    /// The other stores the answer took an issue from.
    used: BTreeSet<String>,
}

impl<'a> Stores<'a> {
    fn new(mirror: &'a Mirror) -> Result<Self> {
        Ok(Self {
            mirror,
            own: mirror.snapshot()?,
            others: BTreeMap::new(),
            used: BTreeSet::new(),
        })
    }

    /// The stored copy of the issue `reference`.
    fn issue(&mut self, reference: &IssueRef) -> Result<Option<&Issue>> {
        if reference.repo == self.mirror.names().2 {
            return Ok(self.own.issues.get(&reference.number));
        }
        self.load(&reference.repo)?;
        let issue = other_issue(&self.others, reference);
        if issue.is_some() {
            self.used.insert(reference.repo.clone());
        }
        Ok(issue)
    }

    /// The newest known state of the issue `reference`: of the store of its
    /// repository, or as the last refresh of this one read it.
    fn state(&mut self, reference: &IssueRef) -> Result<Option<Known>> {
        let own = reference.repo == self.mirror.names().2;
        let issue = if own {
            self.own.issues.get(&reference.number)
        } else {
            self.load(&reference.repo)?;
            other_issue(&self.others, reference)
        };
        let read = self.own.blockers.get(reference);
        if let Some(read) = read
            && issue.is_none_or(|issue| issue.updated_at <= read.updated_at)
        {
            return Ok(Some(Known {
                state: read.state,
                reason: read.state_reason.clone(),
            }));
        }
        let known = issue.map(|issue| Known {
            state: issue.state,
            reason: issue.state_reason.clone(),
        });
        if !own && known.is_some() {
            self.used.insert(reference.repo.clone());
        }
        Ok(known)
    }

    /// Loads the store of the repository `repo`, once.
    fn load(&mut self, repo: &str) -> Result<()> {
        if self.others.contains_key(repo) {
            return Ok(());
        }
        let (host, owner, _) = self.mirror.names();
        let (owner, name) = repo.split_once('/').unwrap_or((owner, repo));
        let root = self.mirror.root();
        // Only a store that exists is opened: a query creates none.
        let snapshot = if Mirror::exists_in(root, host, owner, name) {
            Some(Mirror::open_in(root, host, owner, name)?.snapshot()?)
        } else {
            None
        };
        self.others.insert(repo.to_owned(), snapshot);
        Ok(())
    }

    /// `owner/repo#n`.
    fn name(&self, reference: &IssueRef) -> String {
        let (_, owner, _) = self.mirror.names();
        if reference.repo.contains('/') {
            format!("{}#{}", reference.repo, reference.number)
        } else {
            format!("{owner}/{}#{}", reference.repo, reference.number)
        }
    }

    /// `issue` of this repository with the states of its links.
    fn listed(&mut self, issue: Issue) -> Result<ListedIssue> {
        let mut completed = 0;
        for child in &issue.sub_issues {
            if self.state(child)?.is_some_and(|known| known.is_completed()) {
                completed += 1;
            }
        }
        let mut blocked_by = Vec::with_capacity(issue.blocked_by.len());
        for reference in &issue.blocked_by {
            blocked_by.push(Blocker {
                state: self.state(reference)?.map(|known| known.state),
                issue: self.name(reference),
            });
        }
        Ok(ListedIssue {
            level: issue.level().map(str::to_owned),
            sub_issues_total: issue.sub_issues.len(),
            sub_issues_completed: completed,
            blocked_by,
            number: issue.number,
            title: issue.title,
            author: issue.author,
            state: issue.state,
            state_reason: issue.state_reason,
            milestone: issue.milestone,
            labels: issue.labels,
            assignees: issue.assignees,
            created_at: issue.created_at,
            updated_at: issue.updated_at,
            closed_at: issue.closed_at,
            parent: issue.parent,
            sub_issues: issue.sub_issues,
            project_items: issue.project_items,
        })
    }

    fn node(&mut self, reference: &IssueRef, seen: &mut BTreeSet<IssueRef>) -> Result<TreeNode> {
        let name = self.name(reference);
        let first = seen.insert(reference.clone());
        let state = self.state(reference)?.map(|known| known.state);
        let Some(issue) = self.issue(reference)? else {
            return Ok(TreeNode {
                issue: name,
                title: None,
                level: None,
                state,
                sub_issues: Vec::new(),
            });
        };
        let mut node = TreeNode {
            issue: name,
            title: Some(issue.title.clone()),
            level: issue.level().map(str::to_owned),
            state,
            sub_issues: Vec::new(),
        };
        // Links that loop back are not followed again.
        if first {
            for child in issue.sub_issues.clone() {
                node.sub_issues.push(self.node(&child, seen)?);
            }
        }
        Ok(node)
    }

    /// For each blocker of the repository, the open issues of the repository
    /// that it blocks.
    fn waiting(&self) -> BTreeMap<u64, Vec<u64>> {
        let repo = self.mirror.names().2;
        let mut waiting = BTreeMap::<u64, Vec<u64>>::new();
        for issue in self.own.issues.values() {
            if issue.state != State::Open {
                continue;
            }
            for blocker in &issue.blocked_by {
                if blocker.repo == repo {
                    waiting
                        .entry(blocker.number)
                        .or_default()
                        .push(issue.number);
                }
            }
        }
        waiting
    }

    fn milestone_title(&self, name: &str) -> Option<&str> {
        let listed = self
            .own
            .milestones
            .iter()
            .map(|milestone| milestone.title.as_str());
        let named = self
            .own
            .issues
            .values()
            .filter_map(|issue| issue.milestone.as_deref());
        let titles = listed.chain(named).collect();
        milestone::find(&titles, name)
    }

    /// The numbers planned for the milestone `name`: its issues and the
    /// sub-issues of its open Features, as the deliver loop selects them.
    fn planned(&self, name: &str) -> BTreeSet<u64> {
        let repo = self.mirror.names().2;
        let Some(title) = self.milestone_title(name) else {
            return BTreeSet::new();
        };
        let mut numbers = BTreeSet::new();
        for issue in self.own.issues.values() {
            if issue.milestone.as_deref() != Some(title) {
                continue;
            }
            numbers.insert(issue.number);
            if issue.state == State::Open && is_kind(issue, "feature") {
                numbers.extend(
                    issue
                        .sub_issues
                        .iter()
                        .filter(|child| child.repo == repo)
                        .map(|child| child.number),
                );
            }
        }
        numbers
    }

    fn answer<T>(&self, result: T) -> Answer<T> {
        let others = self
            .used
            .iter()
            .filter_map(|repo| self.others.get(repo).and_then(Option::as_ref));
        let oldest = std::iter::once(&self.own)
            .chain(others)
            .map(|snapshot| snapshot.last_refresh)
            // `None` is the smallest: a store never refreshed has no age.
            .min()
            .flatten();
        Answer {
            as_of: oldest.map(|seconds| rfc3339(UNIX_EPOCH + Duration::from_secs(seconds))),
            result,
        }
    }
}

/// How many issues wait for `number`, directly or through others; each counts
/// once, so a cycle ends.
fn count_waiting(waiting: &BTreeMap<u64, Vec<u64>>, number: u64) -> usize {
    let mut seen = BTreeSet::from([number]);
    let mut next = vec![number];
    while let Some(blocker) = next.pop() {
        for &issue in waiting.get(&blocker).into_iter().flatten() {
            if seen.insert(issue) {
                next.push(issue);
            }
        }
    }
    seen.len() - 1
}

/// The issue `reference` in the loaded stores of other repositories.
fn other_issue<'a>(
    others: &'a BTreeMap<String, Option<Snapshot>>,
    reference: &IssueRef,
) -> Option<&'a Issue> {
    others
        .get(&reference.repo)?
        .as_ref()?
        .issues
        .get(&reference.number)
}

/// Whether an item of `issue` has the Status `lowercase`.
fn has_status(issue: &Issue, lowercase: &str) -> bool {
    issue
        .project_items
        .iter()
        .filter_map(|item| item.status.as_deref())
        .any(|status| status.to_lowercase() == lowercase)
}

/// Whether the title or a label names the kind, as in the deliver loop.
fn is_kind(issue: &Issue, kind: &str) -> bool {
    let kind = kind.to_lowercase();
    issue
        .level()
        .into_iter()
        .chain(issue.labels.iter().map(String::as_str))
        .any(|name| name.to_lowercase() == kind)
}

/// Whether a label of `issue` is one of `hold_labels`, where a `*` at the end
/// matches any rest.
fn is_held(issue: &Issue, hold_labels: &[String]) -> bool {
    issue.labels.iter().any(|label| {
        let label = label.to_lowercase();
        hold_labels.iter().any(|held| {
            let held = held.to_lowercase();
            held.strip_suffix('*')
                .map_or(label == held, |prefix| label.starts_with(prefix))
        })
    })
}

fn has_ready_label(issue: &Issue) -> bool {
    issue
        .labels
        .iter()
        .any(|label| label.eq_ignore_ascii_case(READY_LABEL))
}
