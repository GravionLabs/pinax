//! `pinax mcp`: the queries of the mirror over the Model Context Protocol.
//!
//! The stdio transport is one JSON-RPC message per line. No tool writes to
//! GitHub. The server ends when stdin closes.

use std::io::{BufRead as _, ErrorKind, Write as _};
use std::sync::mpsc;
use std::time::Duration;
use std::{io, process, thread};

use pinax::{Interface, IssuesFilter, Mirror, PullRequestsFilter, RefreshOptions};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::mirror::{
    Current, Failure, ListState, Owner, PrState, ReadySort, Refreshed, Repository, Sought,
    blocked_of_owner, copy_of, current, dependencies, found, found_issue, found_pull_request,
    issues, issues_of_owner, milestone_of_owner, milestones, milestones_of_owner, open, prs,
    prs_of_owner, ready_filter, ready_of_owner, refresh, search, search_of_owner, status_across,
    status_of,
};
use crate::since;

/// The protocol revisions this server speaks, the newest first.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// How long a call in progress may still run after stdin has closed.
const GRACE: Duration = Duration::from_millis(500);

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

/// One argument of a tool.
struct Argument {
    name: &'static str,
    kind: &'static str,
    required: bool,
    description: &'static str,
}

const fn optional(name: &'static str, kind: &'static str, description: &'static str) -> Argument {
    Argument {
        name,
        kind,
        required: false,
        description,
    }
}

const fn required(name: &'static str, kind: &'static str, description: &'static str) -> Argument {
    Argument {
        required: true,
        ..optional(name, kind, description)
    }
}

const OWNER: Argument = optional(
    "owner",
    "string",
    "A user or organization on the host of the server: answer over every mirrored \
     repository of it; not together with repo",
);

const NUMBER: Argument = required("nr", "integer", "The number of the issue");

const STATE: Argument = optional(
    "state",
    "string",
    "Which issues by their state; open when left out",
);

struct Tool {
    name: &'static str,
    description: &'static str,
    /// Its arguments beside `repo`.
    arguments: &'static [Argument],
    /// The file of `schema/` its answer follows.
    schema: &'static str,
    /// The schema of its other form, when its `result` may also be that.
    other: Option<&'static str>,
    /// The schema of the answer with `owner`, when that is another object.
    across: Option<&'static str>,
}

const TOOLS: [Tool; 12] = [
    Tool {
        name: "ready",
        description: "Open PBIs and Bugs that nothing holds back; the user may have configured \
                      other kinds and hold labels; by number, or with sort unblocks what most \
                      open issues wait for first; replaces `gh issue list --label ready` \
                      and a read of each blocker",
        arguments: &[
            optional(
                "labeled_ready",
                "boolean",
                "Only the issues with the label ready",
            ),
            optional(
                "unassigned",
                "boolean",
                "Only the issues without an assignee",
            ),
            optional(
                "milestone",
                "string",
                "Only the issues of this milestone (title, M<n> or version) and those below its open Features",
            ),
            OWNER,
            optional(
                "sort",
                "string",
                "number (default), or unblocks: what most open issues wait for first",
            ),
        ],
        schema: include_str!("../../../schema/ready.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "blocked",
        description: "Open issues with an open or unknown blocker; replaces `gh issue list` and \
                      a read of each blocker",
        arguments: &[OWNER],
        schema: include_str!("../../../schema/blocked.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "show",
        description: "One issue with body, links and comments; replaces `gh issue view`",
        arguments: &[NUMBER],
        schema: include_str!("../../../schema/show.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "tree",
        description: "An issue and its sub-issues; replaces \
                      `gh api repos/{owner}/{repo}/issues/{nr}/sub_issues`",
        arguments: &[NUMBER],
        schema: include_str!("../../../schema/tree.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "milestone",
        description: "The fields and issues of a milestone, found by title, M<n> or version; \
                      all milestones by title without one, \
                      state is all unless named; replaces \
                      `gh api repos/{owner}/{repo}/milestones`",
        arguments: &[
            optional(
                "title",
                "string",
                "The title, M<n> or version of the milestone; all milestones when left out",
            ),
            optional(
                "state",
                "string",
                "Which milestones of the list by their state; all when left out; not with title",
            ),
            OWNER,
        ],
        schema: include_str!("../../../schema/milestone.schema.json"),
        other: Some(include_str!("../../../schema/milestones.schema.json")),
        across: None,
    },
    Tool {
        name: "refresh",
        description: "Bring the local copy up to date now; full reads all issues again; replaces \
                      reading them anew with `gh issue list`",
        arguments: &[optional(
            "full",
            "boolean",
            "Read all issues and comments again",
        )],
        schema: include_str!("../../../schema/refresh.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "status",
        description: "Store path, age, last full resync, last quota cost and rate-limit wait; \
                      with owner those of every copy of the owner; replaces `gh api rate_limit`",
        arguments: &[OWNER],
        schema: include_str!("../../../schema/status.schema.json"),
        other: None,
        across: Some(include_str!("../../../schema/statuses.schema.json")),
    },
    Tool {
        name: "list",
        description: "All issues with parent and blockers, the most recently updated first; \
                      state is open unless named; only those with the Project Status, every \
                      one of the labels, the milestone, the assignee, the parent issue and a change since \
                      updated_since (<n>m, <n>h or <n>d ago, YYYY-MM-DD or RFC 3339); \
                      with owner those of every copy of the owner, without parent; \
                      replaces `gh issue list`",
        arguments: &[
            STATE,
            optional(
                "status",
                "string",
                "Only issues with this Project Status, in any case and any Project",
            ),
            optional(
                "limit",
                "integer",
                "At most this many, the most recently updated; all when left out",
            ),
            optional(
                "labels",
                "array",
                "Only issues with every one of these labels, in any case",
            ),
            optional(
                "milestone",
                "string",
                "Only issues that have this milestone themselves (title, M<n> or version)",
            ),
            optional(
                "assignee",
                "string",
                "Only issues assigned to this login, in any case",
            ),
            optional(
                "parent",
                "integer",
                "Only the direct sub-issues of this issue",
            ),
            optional(
                "updated_since",
                "string",
                "Only issues updated since: <n>m, <n>h or <n>d ago, YYYY-MM-DD or RFC 3339",
            ),
            OWNER,
        ],
        schema: include_str!("../../../schema/list.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "graph",
        description: "Which open issue blocks which: the nodes and the edges, an edge as \
                      indexes into the nodes; replaces a read of the blockers of each \
                      issue of `gh issue list`",
        arguments: &[
            optional(
                "milestone",
                "string",
                "Only what blocks the issues of this milestone (title, M<n> or version) \
                 and those below its open Features",
            ),
            optional(
                "parent",
                "integer",
                "Only what blocks the issues below this one, at any depth",
            ),
        ],
        schema: include_str!("../../../schema/graph.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "search",
        description: "Issues whose title, body or comments match the query, the best first; \
                      the query is plain words, all of which must occur; with fts true it is \
                      FTS5 query syntax: \"phrases\", OR, NOT, prefixes word*; \
                      state is open unless named, limit 20 unless named; with owner over every \
                      copy of the owner, the most recently updated first; \
                      replaces `gh search issues`",
        arguments: &[
            required(
                "query",
                "string",
                "What to search for: plain words, all of which must occur, unless fts is true",
            ),
            optional(
                "fts",
                "boolean",
                "Read query as FTS5 query syntax: phrases, OR, NOT, prefixes word*",
            ),
            STATE,
            optional(
                "limit",
                "integer",
                "At most this many, the best; 20 when left out",
            ),
            OWNER,
        ],
        schema: include_str!("../../../schema/search.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "prs",
        description: "Pull requests with the issues they close, the most recently updated \
                      first; state is open unless named; only those with every one of the \
                      labels, the base and head branch, the author, draft or not and the \
                      issue they close; with owner those of every copy of the owner, \
                      without closes; replaces `gh pr list`",
        arguments: &[
            optional(
                "state",
                "string",
                "Which pull requests by their state; open when left out",
            ),
            optional(
                "labels",
                "array",
                "Only pull requests with every one of these labels, in any case",
            ),
            optional(
                "base",
                "string",
                "Only pull requests that merge into this branch",
            ),
            optional("head", "string", "Only pull requests of this branch"),
            optional(
                "author",
                "string",
                "Only pull requests of this login, in any case",
            ),
            optional(
                "draft",
                "boolean",
                "Only drafts with true, only the others with false; both when left out",
            ),
            optional(
                "closes",
                "integer",
                "Only pull requests that close this issue",
            ),
            optional(
                "limit",
                "integer",
                "At most this many, the most recently updated; all when left out",
            ),
            OWNER,
        ],
        schema: include_str!("../../../schema/prs.schema.json"),
        other: None,
        across: None,
    },
    Tool {
        name: "pr",
        description: "One pull request with the issues it closes; replaces `gh pr view`, \
                      but without comments, reviews, checks and files",
        arguments: &[required("nr", "integer", "The number of the pull request")],
        schema: include_str!("../../../schema/pr.schema.json"),
        other: None,
        across: None,
    },
];

impl Tool {
    /// The entry of `tools/list`.
    fn definition(&self) -> Result<Value, serde_json::Error> {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for &Argument {
            name,
            kind,
            required: needed,
            description,
        } in self.arguments
        {
            let mut property = json!({ "type": kind, "description": description });
            if kind == "integer" {
                property["minimum"] = json!(0);
            }
            if kind == "array" {
                property["items"] = json!({ "type": "string" });
            }
            if name == "sort" {
                property["enum"] = json!(["number", "unblocks"]);
            }
            if name == "state" {
                property["enum"] = if self.name == "prs" {
                    json!(["open", "closed", "merged", "all"])
                } else {
                    json!(["open", "closed", "all"])
                };
            }
            properties.insert(name.to_owned(), property);
            if needed {
                required.push(name);
            }
        }
        properties.insert(
            "repo".to_owned(),
            json!({
                "type": "string",
                "description": "[host/]owner/repo of a mirrored repository; without it, \
                                the repository of the server",
            }),
        );
        let mut output: Value = serde_json::from_str(self.schema)?;
        if let Some(other) = self.other {
            let other: Value = serde_json::from_str(other)?;
            let result = &mut output["properties"]["result"];
            *result = json!({ "anyOf": [result.take(), other["properties"]["result"]] });
        }
        if let Some(schema) = output.as_object_mut() {
            // Some clients reject a dialect or an id they do not know.
            schema.remove("$schema");
            schema.remove("$id");
        }
        // The queries have `as_of`; the answers of the other two get it here.
        if output["properties"]["as_of"].is_null() {
            output["properties"]["as_of"] = json!({
                "type": ["string", "null"],
                "description": "When the store was last refreshed, RFC 3339.",
            });
            if let Some(required) = output["required"].as_array_mut() {
                required.push("as_of".into());
            }
        }
        if let Some(across) = self.across {
            output = either(output, serde_json::from_str(across)?);
        }
        Ok(json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "outputSchema": output,
            "annotations": { "readOnlyHint": true },
        }))
    }
}

/// The schema of an answer that follows `one` or `other`. Their references
/// stay valid: the `$defs` of both move to the root.
fn either(mut one: Value, mut other: Value) -> Value {
    let mut definitions = serde_json::Map::new();
    for schema in [&mut one, &mut other] {
        if let Some(schema) = schema.as_object_mut() {
            schema.remove("$schema");
            schema.remove("$id");
            if let Some(Value::Object(more)) = schema.remove("$defs") {
                definitions.extend(more);
            }
        }
    }
    json!({ "type": "object", "anyOf": [one, other], "$defs": definitions })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Number {
    nr: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadyArguments {
    #[serde(default)]
    labeled_ready: bool,
    #[serde(default)]
    unassigned: bool,
    milestone: Option<String>,
    owner: Option<String>,
    #[serde(default)]
    sort: ReadySort,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerArguments {
    owner: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    #[serde(default)]
    state: ListState,
    status: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    labels: Vec<String>,
    milestone: Option<String>,
    assignee: Option<String>,
    parent: Option<u64>,
    updated_since: Option<String>,
    owner: Option<String>,
}

impl ListArguments {
    fn filter(self) -> Result<IssuesFilter, Failure> {
        let updated_since = self
            .updated_since
            .map(|text| since::parse(&text))
            .transpose()
            .map_err(|reason| Failure::Usage(format!("invalid updated_since: {reason}")))?;
        Ok(IssuesFilter {
            state: self.state.into(),
            status: self.status,
            labels: self.labels,
            milestone: self.milestone,
            assignee: self.assignee,
            parent: self.parent,
            updated_since,
            limit: self.limit,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphArguments {
    milestone: Option<String>,
    parent: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrsArguments {
    #[serde(default)]
    state: PrState,
    #[serde(default)]
    labels: Vec<String>,
    base: Option<String>,
    head: Option<String>,
    author: Option<String>,
    draft: Option<bool>,
    closes: Option<u64>,
    limit: Option<usize>,
    owner: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArguments {
    query: String,
    #[serde(default)]
    fts: bool,
    #[serde(default)]
    state: ListState,
    #[serde(default = "default_search_limit")]
    limit: usize,
    owner: Option<String>,
}

/// As on the command line.
fn default_search_limit() -> usize {
    20
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MilestoneArguments {
    title: Option<String>,
    state: Option<ListState>,
    owner: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Full {
    #[serde(default)]
    full: bool,
}

/// The repository of this server, when it has one, and its account.
struct Server {
    repository: Option<Repository>,
    account: Option<String>,
}

impl Server {
    /// The answer of one tool; `None` for a tool this server does not have.
    fn call(&self, name: &str, mut arguments: Value) -> Option<Result<Value, Failure>> {
        if !TOOLS.iter().any(|tool| tool.name == name) {
            return None;
        }
        // Taken out here: every tool has it.
        let repo = match self.named(&mut arguments) {
            Ok(repo) => repo,
            Err(failure) => return Some(Err(failure)),
        };
        let repo = repo.as_ref();
        Some(match name {
            "list" => arguments_of(arguments).and_then(|asked| self.list(repo, asked)),
            "prs" => arguments_of(arguments).and_then(|asked| self.prs(repo, asked)),
            "pr" => arguments_of(arguments).and_then(|Number { nr }| {
                self.asked(name, repo, |mirror| {
                    value(&found_pull_request(mirror, nr, mirror.pull_request(nr)?)?)
                })
            }),
            "graph" => arguments_of(arguments).and_then(|GraphArguments { milestone, parent }| {
                self.asked(name, repo, |mirror| {
                    value(&dependencies(mirror, milestone, parent)?)
                })
            }),
            "search" => arguments_of(arguments).and_then(|asked| self.search(repo, &asked)),
            "ready" => arguments_of(arguments).and_then(
                |ReadyArguments {
                     labeled_ready,
                     unassigned,
                     milestone,
                     owner,
                     sort,
                 }| {
                    let filter = ready_filter(labeled_ready, unassigned, milestone, sort)?;
                    if let Some(owner) = owner {
                        return value(&ready_of_owner(
                            &self.owner(&owner)?,
                            self.account.as_deref(),
                            None,
                            Interface::Mcp,
                            &filter,
                        )?);
                    }
                    self.asked(name, repo, |mirror| {
                        if let Some(title) = &filter.milestone {
                            found(mirror.milestone(title)?, || {
                                format!("no milestone {title:?}")
                            })?;
                        }
                        value(&mirror.ready(&filter)?)
                    })
                },
            ),
            "blocked" => arguments_of(arguments).and_then(|OwnerArguments { owner }| match owner {
                Some(owner) => value(&blocked_of_owner(
                    &self.owner(&owner)?,
                    self.account.as_deref(),
                    None,
                    Interface::Mcp,
                )?),
                None => self.asked(name, repo, |mirror| value(&mirror.blocked()?)),
            }),
            "show" => arguments_of(arguments).and_then(|Number { nr }| {
                self.asked(name, repo, |mirror| {
                    value(&found_issue(mirror, nr, mirror.show(nr)?)?)
                })
            }),
            "tree" => arguments_of(arguments).and_then(|Number { nr }| {
                self.asked(name, repo, |mirror| {
                    value(&found_issue(mirror, nr, mirror.tree(nr)?)?)
                })
            }),
            "milestone" => arguments_of(arguments).and_then(|asked| self.milestone(repo, asked)),
            "refresh" => arguments_of(arguments).and_then(|Full { full }| self.refresh(repo, full)),
            "status" => arguments_of(arguments)
                .and_then(|OwnerArguments { owner }| self.status(repo, owner.as_deref())),
            _ => return None,
        })
    }

    /// The tool `milestone`: one milestone, or without a title the list.
    fn milestone(
        &self,
        repo: Option<&Repository>,
        MilestoneArguments {
            title,
            state,
            owner,
        }: MilestoneArguments,
    ) -> Result<Value, Failure> {
        // As on the command line: it narrows the list only.
        if title.is_some() && state.is_some() {
            return Err(Failure::Usage(
                "state narrows the list of milestones: leave out title".to_owned(),
            ));
        }
        let state = state.unwrap_or(ListState::All);
        if let Some(owner) = owner {
            let (owner, account) = (self.owner(&owner)?, self.account.as_deref());
            return match title {
                Some(title) => value(&milestone_of_owner(
                    &owner,
                    account,
                    None,
                    Interface::Mcp,
                    &title,
                )?),
                None => value(&milestones_of_owner(
                    &owner,
                    account,
                    None,
                    Interface::Mcp,
                    state,
                )?),
            };
        }
        self.asked("milestone", repo, |mirror| match title {
            Some(title) => value(&found(mirror.milestone(&title)?, || {
                format!("no milestone {title:?}")
            })?),
            None => value(&milestones(mirror, state)?),
        })
    }

    /// The state of one copy, or with `owner` of every copy of the owner.
    fn status(&self, repo: Option<&Repository>, owner: Option<&str>) -> Result<Value, Failure> {
        let account = self.account.as_deref();
        if let Some(owner) = owner {
            return value(&status_across(&self.owner(owner)?, account)?);
        }
        let repository = match repo {
            // Says so when there is none, and creates nothing.
            Some(repo) => copy_of(repo).map(|_| repo)?,
            None => self.own()?,
        };
        let (status, _) = status_of(Some(repository), account)?;
        let mut answer = value(&status)?;
        answer["as_of"] = json!(status.last_refresh);
        Ok(answer)
    }

    fn list(
        &self,
        repo: Option<&Repository>,
        mut arguments: ListArguments,
    ) -> Result<Value, Failure> {
        let owner = arguments.owner.take();
        if owner.is_some() && arguments.parent.is_some() {
            return Err(Failure::Usage(
                "invalid arguments: name either `parent` or `owner`".to_owned(),
            ));
        }
        let filter = arguments.filter()?;
        if let Some(owner) = owner {
            return value(&issues_of_owner(
                &self.owner(&owner)?,
                self.account.as_deref(),
                None,
                Interface::Mcp,
                &filter,
            )?);
        }
        self.asked("list", repo, |mirror| value(&issues(mirror, &filter)?))
    }

    fn prs(&self, repo: Option<&Repository>, arguments: PrsArguments) -> Result<Value, Failure> {
        let PrsArguments {
            state,
            labels,
            base,
            head,
            author,
            draft,
            closes,
            limit,
            owner,
        } = arguments;
        if owner.is_some() && closes.is_some() {
            return Err(Failure::Usage(
                "invalid arguments: name either `closes` or `owner`".to_owned(),
            ));
        }
        let filter = PullRequestsFilter {
            state: state.into(),
            labels,
            base,
            head,
            author,
            draft,
            closes,
            limit,
        };
        if let Some(owner) = owner {
            return value(&prs_of_owner(
                &self.owner(&owner)?,
                self.account.as_deref(),
                None,
                Interface::Mcp,
                &filter,
            )?);
        }
        self.asked("prs", repo, |mirror| value(&prs(mirror, &filter)?))
    }

    fn search(
        &self,
        repo: Option<&Repository>,
        arguments: &SearchArguments,
    ) -> Result<Value, Failure> {
        let &SearchArguments {
            ref query,
            fts,
            state,
            limit,
            ref owner,
        } = arguments;
        if let Some(owner) = owner {
            let sought = Sought {
                terms: query,
                fts,
                state,
                limit,
            };
            return value(&search_of_owner(
                &self.owner(owner)?,
                self.account.as_deref(),
                None,
                Interface::Mcp,
                sought,
                true,
            )?);
        }
        self.asked("search", repo, |mirror| {
            value(&search(mirror, query, fts, state, limit, true)?)
        })
    }

    /// The host of an `owner`, and of a `repo` that names none.
    fn host(&self) -> &str {
        self.repository
            .as_ref()
            .map_or("github.com", Repository::host)
    }

    /// Takes the argument `repo` out of the arguments of a call.
    fn named(&self, arguments: &mut Value) -> Result<Option<Repository>, Failure> {
        let repo = arguments
            .as_object_mut()
            .and_then(|arguments| arguments.remove("repo"));
        let Some(repo) = repo.filter(|repo| !repo.is_null()) else {
            return Ok(None);
        };
        if !arguments["owner"].is_null() {
            return Err(Failure::Usage(
                "invalid arguments: name either `repo` or `owner`".to_owned(),
            ));
        }
        let repo: String = arguments_of(repo)?;
        Repository::parse_on(&repo, self.host())
            .map(Some)
            .map_err(|reason| Failure::Usage(format!("invalid repo: {reason}")))
    }

    /// An owner of the host of this server.
    fn owner(&self, owner: &str) -> Result<Owner, Failure> {
        Owner::of(self.host(), owner).map_err(Failure::Usage)
    }

    /// The repository of a call without `repo`.
    fn own(&self) -> Result<&Repository, Failure> {
        self.repository.as_ref().ok_or_else(|| {
            Failure::Usage(
                "this server has no repository of its own: name one with the argument `repo`"
                    .to_owned(),
            )
        })
    }

    /// The store of `repo`, which has to be a copy, else that of the
    /// repository of this server, which is created when it is missing.
    fn open(&self, repo: Option<&Repository>) -> Result<Mirror, Failure> {
        match repo {
            Some(repo) => copy_of(repo),
            None => open(Some(self.own()?)),
        }
    }

    fn current(&self, repo: Option<&Repository>) -> Result<Current, Failure> {
        let mirror = self.open(repo)?;
        let named = repo.map(|_| mirror.full_name());
        // The age of the copy that needs a refresh is that of the command line.
        current(mirror, self.account.clone(), None, named.as_deref())
    }

    /// What `ask` reads from the current store; an answer is logged as the
    /// call of the tool `name`.
    fn asked(
        &self,
        name: &str,
        repo: Option<&Repository>,
        ask: impl FnOnce(&Mirror) -> Result<Value, Failure>,
    ) -> Result<Value, Failure> {
        let Current { mirror, stale } = self.current(repo)?;
        let mut answer = ask(&mirror)?;
        if stale {
            answer["stale"] = json!(true);
        }
        mirror.log_query(Interface::Mcp, name);
        Ok(answer)
    }

    fn refresh(&self, repo: Option<&Repository>, full: bool) -> Result<Value, Failure> {
        let options = RefreshOptions {
            account: self.account.clone(),
            full,
            force: true,
            ..RefreshOptions::default()
        };
        let (mirror, done) = refresh(self.open(repo)?, &options)?;
        let done = Refreshed::from(done);
        let mut answer = value(&done)?;
        answer["as_of"] = json!(mirror.status()?.last_refresh);
        Ok(answer)
    }

    /// The response to one message; `None` when it wants none.
    fn respond(&self, message: &Value) -> Option<Value> {
        let id = message.get("id");
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // A response of the client: this server asks it nothing.
            if message.get("result").is_some() || message.get("error").is_some() {
                return None;
            }
            return Some(error(&Value::Null, INVALID_REQUEST, "invalid request"));
        };
        // A notification has no id and gets no answer.
        let id = id?;
        let params = &message["params"];
        let result = match method {
            "initialize" => initialize(params),
            "ping" => json!({}),
            "tools/list" => match TOOLS.iter().map(Tool::definition).collect() {
                Ok::<Vec<_>, _>(tools) => json!({ "tools": tools }),
                Err(reason) => return Some(error(id, -32603, &reason.to_string())),
            },
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                let arguments = match &params["arguments"] {
                    Value::Null => json!({}),
                    arguments => arguments.clone(),
                };
                match self.call(name, arguments) {
                    Some(answer) => tool_result(answer),
                    None => return Some(error(id, INVALID_PARAMS, "unknown tool")),
                }
            }
            _ => return Some(error(id, METHOD_NOT_FOUND, "method not found")),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    /// The response to one line: a message or, before 2025-06-18, a batch.
    fn line(&self, line: &[u8]) -> Option<Value> {
        match serde_json::from_slice(line) {
            Err(_) => Some(error(&Value::Null, PARSE_ERROR, "parse error")),
            Ok(Value::Array(batch)) if !batch.is_empty() => {
                let responses: Vec<Value> = batch
                    .iter()
                    .filter_map(|message| self.respond(message))
                    .collect();
                (!responses.is_empty()).then_some(Value::Array(responses))
            }
            Ok(message) => self.respond(&message),
        }
    }
}

fn initialize(params: &Value) -> Value {
    // A revision this server does not speak gets the newest one it does.
    let version = VERSIONS
        .into_iter()
        .find(|version| params["protocolVersion"] == *version)
        .unwrap_or(VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "pinax", "version": env!("CARGO_PKG_VERSION") },
    })
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A tool that fails says so in its result, where the model reads it.
fn tool_result(answer: Result<Value, Failure>) -> Value {
    match answer {
        Ok(answer) => json!({
            "content": [{ "type": "text", "text": answer.to_string() }],
            "structuredContent": answer,
        }),
        Err(Failure::Usage(reason) | Failure::Error(reason)) => json!({
            "content": [{ "type": "text", "text": reason }],
            "isError": true,
        }),
    }
}

fn arguments_of<T: DeserializeOwned>(arguments: Value) -> Result<T, Failure> {
    serde_json::from_value(arguments)
        .map_err(|error| Failure::Usage(format!("invalid arguments: {error}")))
}

fn value(answer: &impl serde::Serialize) -> Result<Value, Failure> {
    serde_json::to_value(answer).map_err(|error| Failure::Error(error.to_string()))
}

/// The lines of stdin. The process ends at most [`GRACE`] after stdin does,
/// also when a call still waits for GitHub; the store is transactional.
fn stdin_lines() -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            match stdin.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if sender.send(line).is_err() => break,
                Ok(_) => {}
            }
        }
        drop(sender);
        thread::sleep(GRACE);
        process::exit(0);
    });
    receiver
}

/// Serves until stdin closes. Without `repository` it takes that of `origin`;
/// without one there too, each call has to name its repository or owner.
pub(crate) fn serve(
    repository: Option<Repository>,
    account: Option<String>,
) -> Result<(), Failure> {
    let server = Server {
        repository: repository.or_else(|| Repository::of_origin().ok()),
        account,
    };
    let mut stdout = io::stdout().lock();
    for line in stdin_lines() {
        if line.trim_ascii().is_empty() {
            continue;
        }
        let Some(response) = server.line(&line) else {
            continue;
        };
        match writeln!(stdout, "{response}").and_then(|()| stdout.flush()) {
            Ok(()) => {}
            // The client is gone.
            Err(error) if error.kind() == ErrorKind::BrokenPipe => break,
            Err(error) => return Err(Failure::Error(error.to_string())),
        }
    }
    Ok(())
}
