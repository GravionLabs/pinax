//! Which open issue blocks which.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::{Answer, Mirror, ReadyFilter, Stores};
use crate::store::{Issue, IssueRef, Result, State};

/// What [`Mirror::graph`] draws.
#[derive(Debug, Clone, Default)]
pub struct GraphFilter {
    /// Only the blockers of the issues [`Mirror::ready`] looks at for this
    /// milestone. There are none for an unknown one.
    pub milestone: Option<String>,
    /// Only the blockers of the issues of the repository below this one, at
    /// any depth.
    pub parent: Option<u64>,
    /// What marks a node as ready; its milestone is not read.
    pub ready: ReadyFilter,
}

/// The open issues with a dependency between them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Graph {
    /// Those of this repository by number, then the others by repository and
    /// number.
    pub nodes: Vec<GraphNode>,
    /// In the order of the nodes, by blocker first.
    pub edges: Vec<GraphEdge>,
}

/// An issue that blocks or is blocked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphNode {
    /// `owner/repo` for an issue of another repository.
    pub repo: Option<String>,
    pub number: u64,
    /// Without its `[Level]` prefix; `None` when no store has the issue.
    pub title: Option<String>,
    /// Whether [`Mirror::ready`] lists it.
    pub ready: bool,
}

/// A dependency, as indexes into [`Graph::nodes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct GraphEdge {
    pub blocker: usize,
    pub blocked: usize,
}

/// A node before it has an index; the own repository (`None`) sorts first.
type Key = (Option<String>, u64);

impl Mirror {
    /// The dependencies of the open issues of the repository that `filter`
    /// selects. A blocker holds as for [`Mirror::blocked`]: it is open or its
    /// state is unknown. A blocker outside the selection is a node too.
    ///
    /// # Errors
    ///
    /// Fails when a store cannot be read.
    pub fn graph(&self, filter: &GraphFilter) -> Result<Answer<Graph>> {
        let ready: BTreeSet<u64> = self
            .ready(&ReadyFilter {
                milestone: None,
                ..filter.ready.clone()
            })?
            .result
            .iter()
            .map(|issue| issue.number)
            .collect();
        let mut stores = Stores::new(self)?;
        let in_milestone = filter.milestone.as_deref().map(|name| stores.planned(name));
        let below = filter.parent.map(|number| stores.below(number));
        let selected: Vec<Issue> = stores
            .own
            .issues
            .values()
            .filter(|issue| {
                issue.state == State::Open
                    && [&in_milestone, &below].into_iter().all(|numbers| {
                        numbers
                            .as_ref()
                            .is_none_or(|numbers| numbers.contains(&issue.number))
                    })
            })
            .cloned()
            .collect();

        let mut nodes = BTreeMap::<Key, IssueRef>::new();
        let mut links = Vec::new();
        let own = self.names().2;
        let key = |stores: &Stores, reference: &IssueRef| {
            let repo = (reference.repo != own).then(|| {
                let name = stores.name(reference);
                name.rsplit_once('#')
                    .map_or(name.clone(), |(repo, _)| repo.to_owned())
            });
            (repo, reference.number)
        };
        for issue in &selected {
            let blocked = IssueRef {
                repo: own.to_owned(),
                number: issue.number,
            };
            for blocker in &issue.blocked_by {
                if stores
                    .state(blocker)?
                    .is_some_and(|known| known.state == State::Closed)
                {
                    continue;
                }
                let (from, to) = (key(&stores, blocker), key(&stores, &blocked));
                nodes.insert(from.clone(), blocker.clone());
                nodes.insert(to.clone(), blocked.clone());
                links.push((from, to));
            }
        }

        let index: BTreeMap<&Key, usize> = nodes.keys().zip(0..).collect();
        let mut edges: Vec<GraphEdge> = links
            .iter()
            .map(|(from, to)| GraphEdge {
                blocker: index[from],
                blocked: index[to],
            })
            .collect();
        edges.sort_unstable();
        let mut listed = Vec::with_capacity(nodes.len());
        for ((repo, number), reference) in nodes {
            let ready = repo.is_none() && ready.contains(&number);
            listed.push(GraphNode {
                title: stores.issue(&reference)?.map(without_level),
                repo,
                number,
                ready,
            });
        }
        Ok(stores.answer(Graph {
            nodes: listed,
            edges,
        }))
    }
}

impl Stores<'_> {
    /// The numbers of the issues of the repository below `number`, at any
    /// depth; links that loop back are followed once.
    fn below(&self, number: u64) -> BTreeSet<u64> {
        let repo = self.mirror.names().2;
        let mut below = BTreeSet::new();
        let mut next = vec![number];
        while let Some(parent) = next.pop() {
            let children = self.own.issues.get(&parent).map(|issue| &issue.sub_issues);
            for child in children.into_iter().flatten() {
                if child.repo == repo && below.insert(child.number) {
                    next.push(child.number);
                }
            }
        }
        below
    }
}

fn without_level(issue: &Issue) -> String {
    let title = issue.title.as_str();
    match issue.level() {
        // The level is between brackets at the start.
        Some(level) => title[level.len() + 2..].trim_start().to_owned(),
        None => title.to_owned(),
    }
}
