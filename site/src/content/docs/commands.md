---
title: Commands and JSON output
description: Every command and option of pinax, its output and its exit codes.
---

## Commands

```sh
pinax ready                  # open PBIs and Bugs that nothing holds back
pinax blocked                # open issues with an open or unknown blocker
pinax show <nr>              # one issue with body, links and comments
pinax tree <nr>              # an issue and its sub-issues
pinax milestone <title>      # the issues of a milestone
pinax refresh [--full]       # bring the copy up to date now
pinax status                 # store path, age, last full resync, last quota cost
pinax mcp                    # serve the queries over MCP on stdio
pinax gh [<gh argument>...]  # run gh through the wrapper
pinax report                 # who uses the quota on one day
pinax setup-wrapper          # place a gh wrapper
pinax wrapper-status         # say whether the wrapper is in use
pinax remove-wrapper         # delete the wrapper
pinax --version              # pinax <version>; also -V
```

`pinax` without arguments prints the usage and exits 2. The mirror commands (`ready` to `mcp`) print their own help with `--help` or `-h`.

The queries are `ready`, `blocked`, `show`, `tree` and `milestone`. `mcp` is described under [MCP server](/mcp), `gh` and the wrapper commands under [gh wrapper](/gh-wrapper) and `report` under [Report](/report).

## Options

| Option | Commands | Meaning |
| --- | --- | --- |
| `--repo [host/]owner/repo` | queries, `refresh`, `status`, `mcp` | The repository; the host is github.com when left out. Default: the git remote `origin` of the current directory. |
| `--account <name>` | queries, `refresh`, `mcp` | The `gh` account, see [Accounts](/configuration#accounts). |
| `--max-age <s>` | queries | Refresh first when the copy is older, in seconds (default 30), see [Refresh and freshness](/refresh). |
| `--json` | queries, `refresh`, `status`, `report` | Print one JSON object instead of text. |
| `--full` | `refresh` | Read all issues and comments again. |
| `--day <YYYY-MM-DD>` | `report` | The UTC day of the report (default: today). |
| `--dir <dir>` | `setup-wrapper`, `wrapper-status`, `remove-wrapper` | The directory of the wrapper. |

## Queries

Each query refreshes the copy first when it is older than `--max-age`. A query whose refresh fails answers nothing and exits 1.

- `ready` lists the open PBIs and Bugs without a hold label and without a blocker that holds, see [Quick start](/quick-start#which-issues-are-ready). It checks neither the label `ready` nor `Requires:` lines.
- `blocked` lists the open issues that have an open or unknown blocker, with those blockers. A blocker closed as not planned or as a duplicate is not listed here, but it still keeps its issue out of `ready`.
- `show <nr>` prints title, state, labels, milestone, assignees, author, timestamps, sub-issues, blockers, body and comments (oldest first).
- `tree <nr>` prints the issue and its sub-issues, all levels, with their state.
- `milestone <title>` prints the open and closed issues of a milestone. The argument is the full title (in any case), `M<n>` for a title such as `M<n> Topic (x.y.z)`, or the version `x.y.z` in the parentheses of such a title; a leading `v` is allowed.

A blocker or sub-issue in another repository of the same owner is looked up in the local copy of that repository. Without one it is unknown, and an unknown blocker counts as open.

In the text output, control characters in text from GitHub are replaced by spaces.

## Refresh and status

`refresh` always asks GitHub and prints what it did (`full` or `incremental`) with the REST calls and GraphQL points it cost. `status` asks nothing; it prints the repository, the database file, the age of the copy, the last full resync and the last quota cost.

## JSON output

With `--json` a command prints one JSON object. Each one follows a schema in [`schema/`](https://github.com/GravionLabs/pinax/tree/main/schema):

| Command | Schema | Shape |
| --- | --- | --- |
| `ready` | [`ready`](https://github.com/GravionLabs/pinax/blob/main/schema/ready.schema.json) | `{"as_of", "result": [issue, …]}` |
| `blocked` | [`blocked`](https://github.com/GravionLabs/pinax/blob/main/schema/blocked.schema.json) | `{"as_of", "result": [{"issue", "blockers"}, …]}` |
| `show` | [`show`](https://github.com/GravionLabs/pinax/blob/main/schema/show.schema.json) | `{"as_of", "result": issue with body, links and comments}` |
| `tree` | [`tree`](https://github.com/GravionLabs/pinax/blob/main/schema/tree.schema.json) | `{"as_of", "result": {"issue", "title", "level", "state", "sub_issues"}}` |
| `milestone` | [`milestone`](https://github.com/GravionLabs/pinax/blob/main/schema/milestone.schema.json) | `{"as_of", "result": {"title", "issues"}}` |
| `refresh` | [`refresh`](https://github.com/GravionLabs/pinax/blob/main/schema/refresh.schema.json) | `{"outcome", "rest_calls", "graphql_points"}` |
| `status` | [`status`](https://github.com/GravionLabs/pinax/blob/main/schema/status.schema.json) | `{"repository", "store", "last_refresh", "age_seconds", "last_full_resync", "last_cost"}` |
| `report` | [`report`](https://github.com/GravionLabs/pinax/blob/main/schema/report.schema.json) | `{"day", "calls", "mirror", "hours"}` |

`as_of` is the time of the last refresh of the oldest copy the answer read (`null`: never refreshed). For example:

```json
{"as_of":"2026-01-15T09:30:00Z","result":[{"number":12,"title":"[PBI] feat: an example","level":"PBI","state":"open","labels":[],"milestone":null}]}
```

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | ok |
| 1 | Error, with a message on stderr; also an unknown issue or milestone. |
| 2 | Usage error; also no `--repo` outside a repository with an `origin`, and a `--day` that is no date. |

`pinax gh` exits with the code of `gh`, see [gh wrapper](/gh-wrapper#exit-code).
