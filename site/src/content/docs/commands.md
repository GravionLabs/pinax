---
title: Commands and JSON output
description: Every command and option of pinax, its output and its exit codes.
---

## Commands

```sh
pinax list [--state open|closed|all] [--limit <n>] [--status <name>]
                             # all issues, most recently updated first
pinax ready [--labeled-ready] [--milestone <title>] [--owner <owner>]
                             # open PBIs and Bugs that nothing holds back
pinax blocked [--owner <owner>]
                             # open issues with an open or unknown blocker
pinax show <nr>              # one issue with body, links and comments
pinax tree <nr>              # an issue and its sub-issues
pinax milestone [<title>] [--owner <owner>]
                             # one milestone with its issues, or all milestones
pinax search <terms>... [--state open|closed|all] [--limit <n>]
                             # issues whose title, body or comments match, best first
pinax prs [--state open|closed|merged|all] [--limit <n>]
                             # pull requests, the most recently updated first
pinax refresh [--full]       # bring the copy up to date now
pinax status                 # store path, age, last full resync, last quota cost
pinax mcp                    # serve the queries over MCP on stdio
pinax init [-g] [--harness <name>[,<name>]]
                             # first sync, then gh wrapper and MCP server
pinax config list            # the settings of the configuration file
pinax config get <key>       # one setting
pinax config set <key> <value>
pinax config unset <key>
pinax config path            # where the configuration file is
pinax gh [<gh argument>...]  # run gh through the wrapper
pinax report                 # who uses the quota on one day
pinax setup-wrapper          # place a gh wrapper
pinax wrapper-status         # say whether the wrapper is in use
pinax remove-wrapper         # delete the wrapper
pinax --version              # pinax <version>; also -V
```

`pinax` without arguments prints the usage and exits 2. The mirror commands (`ready` to `config`) print their own help with `--help` or `-h`.

The queries are `list`, `ready`, `blocked`, `show`, `tree`, `milestone`, `search` and `prs`. `mcp` is described under [MCP server](/mcp), `gh` and the wrapper commands under [gh wrapper](/gh-wrapper) `report` under [Report](/report) and `config` under [Configuration](/configuration#configuration-file). `init` is described [below](#init).

## Options

| Option | Commands | Meaning |
| --- | --- | --- |
| `--repo [host/]owner/repo` | queries, `refresh`, `status`, `mcp`, `init` | The repository; the host is github.com when left out. Default: the git remote `origin` of the current directory. |
| `--account <name>` | queries, `refresh`, `mcp`, `init` | The `gh` account, see [Accounts](/configuration#accounts). |
| `--max-age <s>` | queries | Refresh first when the copy is older, in seconds (default: [`max-age`](/configuration#configuration-file), else 30), see [Refresh and freshness](/refresh). |
| `--state open\|closed\|all` | `list`, `search` | Which issues by their state (default: `open`). |
| `--state open\|closed\|merged\|all` | `prs` | Which pull requests by their state (default: `open`); `closed` includes the merged ones, as `gh pr list --state closed`. |
| `--status <name>` | `list` | Only issues with this [Project Status](/refresh#project-status), in any case and in any Project. |
| `--limit <n>` | `list`, `prs`, `search` | At most this many: for `list` and `prs` the most recently updated (default: all), for `search` the best matches (default: 20). |
| `--json` | queries, `refresh`, `status`, `report`, `init`, `config` | Print one JSON object instead of text. |
| `--wrapper` | `init` | Install the gh wrapper without asking. |
| `--mcp` | `init` | Register the MCP server without asking. |
| `-g`, `--global` | `init` | Register the MCP server for the user, see [Init](#init). It does not answer whether to register. |
| `--harness <name>[,<name>]` | `init` | Only these harnesses: `claude`, `codex`, `copilot`, `opencode`; may be repeated (default: all found). An unknown name exits 2. |
| `--full` | `refresh` | Read all issues and comments again. |
| `--day <YYYY-MM-DD>` | `report` | The UTC day of the report (default: today). |
| `--dir <dir>` | `setup-wrapper`, `wrapper-status`, `remove-wrapper` | The directory of the wrapper. |

## Queries

Each query refreshes the copy first when it is older than `--max-age`. A query whose refresh fails answers nothing and exits 1.

- `list` lists the issues of the repository, the most recently updated first; of two updated at the same time, the higher number first. `--state` selects `open` (default), `closed` or `all`, and `--limit <n>` keeps the first `n`. In JSON each issue has its fields without body and comments: title, level, author, state, state reason, milestone, labels, assignees, timestamps, parent, sub-issues with their total and the number completed, and every blocker with its state (`null`: unknown). `project_items` lists the Projects of the issue with `owner`, `number` and `status` (`null`: none set), empty in no Project. The text line ends with them, as `(owner/17: Todo)`, `-` for no Status; an issue in no Project has nothing there. `--status <name>` keeps the issues with that [Project Status](/refresh#project-status) in any Project; an unknown name gives an empty list. `ready` and `blocked` ignore the Status, so they can disagree with `list --status`.
- `ready` lists the open PBIs and Bugs without a hold label and without a blocker that holds, see [Quick start](/quick-start#which-issues-are-ready). It checks neither the label `ready` nor `Requires:` lines. Two options narrow the list: `--labeled-ready` keeps only the issues with the label `ready`, and `--milestone <title>` keeps only the issues of that milestone and those below its open Features. The milestone is found as by `milestone`; an unknown one exits 1. Both options together keep the issues that meet both. An issue that an open pull request closes stays in the list and carries `pull_requests` as `show` does, so that nobody starts it twice.
- `blocked` lists the open issues that have an open or unknown blocker, with those blockers. A blocker closed as not planned or as a duplicate is not listed here, but it still keeps its issue out of `ready`.
- `--owner <[host/]owner>` (`ready`, `blocked` and `milestone`, instead of `--repo`; together they exit 2) answers over every mirrored repository of the owner, found by its `store.db` below the state directory. A repository never initialized is not part of it, and none at all exits 1. Each is refreshed by `max-age` as for one repository, which can spend the quota of all of them, and the answers are merged: each issue carries `repo` (`owner/name`) and the text lines read `owner/name#<nr>`. `milestone <title>` merges the milestones of that title: the fields of the first, the counts added up, the issues of all; a repository without it is left out. A repository whose refresh or read fails is listed in `failed` (`{"repo", "error"}`; each also on stderr), and the others still answer with exit 0. `as_of` is that of the oldest copy. Without `--owner` the output has neither `repo` nor `failed`. Branches and the other queries do not take `--owner`.
- `show <nr>` prints title, state, labels, milestone, assignees, author, timestamps, parent, sub-issues, blockers, body and comments (oldest first). In JSON, `parent` is `{\"repo\", \"number\"}`, also for a parent in another repository, or `null` without one; `repo` is the name, or `owner/name` for another owner. A changed parent arrives with a [refresh](/refresh), at the latest with the daily full resync. The JSON also holds `node_id`, `author_details`, `milestone_details`, `label_details` and `assignee_details`, the [details](/library#issue-details) `gh` prints for them. When open pull requests close the issue, `pull_requests` lists them by number with `number`, `title`, `is_draft` and `head_ref_name`; the field is left out when there are none. `project_items` and the text line `project status:` show the Projects and their Status as for `list`; the text has no line for an issue in no Project.
- `tree <nr>` prints the issue and its sub-issues, all levels, with their state.
- `milestone <title>` prints number, title, description, state, due date, URL, the open and closed counts and the open and closed issues of a milestone. A milestone without issues has an empty list. The counts are those of GitHub, which include pull requests. The argument is the full title (in any case), `M<n>` for a title such as `M<n> Topic (x.y.z)`, or the version `x.y.z` in the parentheses of such a title; a leading `v` is allowed. The fields other than the title and the issues are `null` while only the issues name the milestone, which is the case in a copy of an older pinax until its next refresh.
- `milestone` without a title lists all milestones, open and closed, by number, with the same fields and without the issues.
- `search <terms>...` finds the issues whose title, body or comments contain the terms, without a request to GitHub search and its quota. The best match comes first, ranked by `bm25`; each issue has its number, title, state, labels and a snippet of the match with the matched words between `**`. The terms are joined with spaces and passed on in [FTS5 query syntax](https://sqlite.org/fts5.html#full_text_query_syntax): words that must all occur, `"a phrase"`, `OR`, `NOT`, a prefix `word*` and a column `title:`, `body:` or `comments:`. Case and diacritics are ignored. Quote the terms for the shell. A query that is no valid FTS5 syntax exits 2 with the reason. `--state` and `--limit` work as for `list`, with at most 20 issues by default. Pull requests and the syntax of GitHub search are not supported.
- `prs` lists the pull requests of the repository, the most recently updated first; of two updated at the same time, the higher number first. `--state` selects `open` (default), `closed` (closed or merged), `merged` or `all`, and `--limit <n>` keeps the first `n`. In JSON each pull request has its number, node id, title, state (`open`, `closed` without a merge, or `merged`), draft flag, head and base branch, author, review decision (`null`: none required), URL, timestamps, labels and the issues it closes. Comments, reviews and checks are not mirrored.

A sub-issue in another repository of the same owner is looked up in the local copy of that repository; without one it is unknown. A [blocker in another repository](/refresh#blockers-in-other-repositories) has the state a refresh read from GitHub, or the newer one of the local copy of that repository. Without either it is unknown, and an unknown blocker counts as open. `show` names a blocker of another owner as `owner/name` in `repo`.

In the text output, control characters in text from GitHub are replaced by spaces.

## Refresh and status

`refresh` always asks GitHub and prints what it did (`full` or `incremental`) with the REST calls and GraphQL points it cost. `status` asks nothing; it prints the repository, the database file, the age of the copy, the last full resync and the last quota cost. In JSON, `project_scope_missing` says whether the token of the last refresh that read issues lacks the [scope `read:project`](/refresh#project-status).

## Init

`pinax init` sets up pinax for one repository. It is optional: a query [syncs by itself](/refresh). It asks GitHub for the repository, which checks the access, and runs the first sync. Then it offers two things that change files outside pinax:

- the [gh wrapper](/gh-wrapper), as `pinax setup-wrapper` installs it. It is installed once per machine and serves all repositories;
- the [MCP server](/mcp), with `claude mcp add`, `codex mcp add`, `copilot mcp add` and `opencode mcp add` for those found on `PATH`. OpenCode is registered this way when the help of `opencode mcp add` shows that it takes a local server from its arguments (as 1.19.5 does); else `init` prints the lines to add.

`--harness` limits the registration and the printed lines to the named harnesses. A named one that is not on `PATH` gets its lines printed.

### Scope

| Harness | Without `--global` | With `--global` |
| --- | --- | --- |
| Claude Code | `local`: only the project `init` runs in | `--scope user`: all projects |
| Codex | the user configuration | the same |
| Copilot CLI | the user configuration | the same |
| OpenCode | 1.19.5: the user configuration; printed lines are for `opencode.json` of the project | the user configuration (`~/.config/opencode/`) |

With `--global` the registered command has no `--repo`, so the server serves the repository of the directory it starts in, and only a registration for the user counts as present.

On a terminal it asks before each of the two and installs nothing without a yes. Without a terminal, or with `--json`, it asks nothing and prints the commands. `--wrapper` and `--mcp` answer with yes, for scripts.

Running it again is safe: what is installed already stays as it is. A wrapper or a harness call that fails is reported with the commands to run; the sync stays and the exit code is 0. With `--json`, check the `state` of each entry. Without `--global`, when `--repo` names another repository than the `origin` of the current directory, the registered server gets `--repo` too. `--account` is used for this run only; `init` prints the `pinax config set` call that keeps it.

## JSON output

With `--json` a command prints one JSON object. Each one follows a schema in [`schema/`](https://github.com/GravionLabs/pinax/tree/main/schema):

| Command | Schema | Shape |
| --- | --- | --- |
| `list` | [`list`](https://github.com/GravionLabs/pinax/blob/main/schema/list.schema.json) | `{"as_of", "result": [issue with parent, links and blockers, …]}` |
| `ready` | [`ready`](https://github.com/GravionLabs/pinax/blob/main/schema/ready.schema.json) | `{"as_of", "result": [issue, …]}` |
| `blocked` | [`blocked`](https://github.com/GravionLabs/pinax/blob/main/schema/blocked.schema.json) | `{"as_of", "result": [{"issue", "blockers"}, …]}` |
| `show` | [`show`](https://github.com/GravionLabs/pinax/blob/main/schema/show.schema.json) | `{"as_of", "result": issue with body, parent, links and comments}` |
| `tree` | [`tree`](https://github.com/GravionLabs/pinax/blob/main/schema/tree.schema.json) | `{"as_of", "result": {"issue", "title", "level", "state", "sub_issues"}}` |
| `milestone <title>` | [`milestone`](https://github.com/GravionLabs/pinax/blob/main/schema/milestone.schema.json) | `{"as_of", "result": {"title", "number", "description", "state", "due_on", "html_url", "open_issues", "closed_issues", "issues"}}` |
| `milestone` | [`milestones`](https://github.com/GravionLabs/pinax/blob/main/schema/milestones.schema.json) | `{"as_of", "result": [milestone without issues, …]}` |
| `search` | [`search`](https://github.com/GravionLabs/pinax/blob/main/schema/search.schema.json) | `{"as_of", "result": [{"number", "title", "state", "labels", "snippet"}, …]}` |
| `prs` | [`prs`](https://github.com/GravionLabs/pinax/blob/main/schema/prs.schema.json) | `{"as_of", "result": [{"number", "title", "state", "is_draft", "head_ref_name", "closes", …}, …]}` |
| `refresh` | [`refresh`](https://github.com/GravionLabs/pinax/blob/main/schema/refresh.schema.json) | `{"outcome", "rest_calls", "graphql_points"}` |
| `status` | [`status`](https://github.com/GravionLabs/pinax/blob/main/schema/status.schema.json) | `{"repository", "store", "last_refresh", "age_seconds", "last_full_resync", "last_cost", "project_scope_missing"}` |
| `init` | [`init`](https://github.com/GravionLabs/pinax/blob/main/schema/init.schema.json) | `{"repository", "sync", "wrapper", "mcp", "hints"}` |
| `config` | [`config`](https://github.com/GravionLabs/pinax/blob/main/schema/config.schema.json) | `{"path", "settings": [{"key", "value"}, …]}`; `path` has no `settings` |
| `report` | [`report`](https://github.com/GravionLabs/pinax/blob/main/schema/report.schema.json) | `{"day", "calls", "mirror", "hours"}` |

`as_of` is the time of the last refresh of the oldest copy the answer read (`null`: never refreshed). For example:

```json
{"as_of":"2026-01-15T09:30:00Z","result":[{"number":12,"title":"[PBI] feat: an example","level":"PBI","state":"open","labels":[],"milestone":null}]}
```

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | ok |
| 1 | Error, with a message on stderr; also an unknown issue or milestone, an unknown or unset key, an invalid value and an unknown account. |
| 2 | Usage error; also no `--repo` outside a repository with an `origin`, a `--day` that is no date, and a `search` query that is no valid FTS5 syntax. |

`pinax gh` exits with the code of `gh`, see [gh wrapper](/gh-wrapper#exit-code).
