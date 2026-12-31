---
title: Commands and JSON output
description: Every command and option of pinax, its output and its exit codes.
---

## Commands

| Command | What it does |
| --- | --- |
| [`pinax list`](#list) | All issues, the most recently updated first |
| [`pinax ready`](#ready) | Open PBIs and Bugs that nothing holds back |
| [`pinax blocked`](#blocked) | Open issues with an open or unknown blocker |
| [`pinax show <nr>`](#show) | One issue with body, links and comments |
| [`pinax tree <nr>`](#tree) | An issue and its sub-issues |
| [`pinax graph`](#graph) | Which open issue blocks which, as a Mermaid flowchart |
| [`pinax milestone [<title>]`](#milestone) | One milestone with its issues, or all milestones |
| [`pinax search <terms>...`](#search) | Issues whose title, body or comments match, the best first |
| [`pinax pr <nr>`](#pr) | One pull request with the issues it closes |
| [`pinax prs`](#prs) | Pull requests, the most recently updated first |
| [`pinax refresh`](#refresh-and-status) | Bring the copy up to date now |
| [`pinax refresh --missing [--day <YYYY-MM-DD>]`](#create-the-missing-copies) | Create the copies that calls of one day lacked |
| [`pinax refresh --owner <[host/]owner>`](#refresh-every-copy-of-an-owner) | Bring every copy of an owner up to date |
| [`pinax status`](#refresh-and-status) | Store path, age, last full resync, last quota cost and what was left, rate-limit wait, last failed refresh |
| [`pinax remove --repo <[host/]owner/repo>`](#remove-a-copy) | Delete the copy of a repository |
| [`pinax init`](#init) | First sync, then gh wrapper and MCP server |
| [`pinax mcp`](/mcp) | Serve the queries over MCP on stdio |
| [`pinax config list`](/configuration#configuration-file) | The settings of the configuration file |
| [`pinax config get <key>`](/configuration#configuration-file) | One setting |
| [`pinax config set <key> <value>`](/configuration#configuration-file) | Change a setting |
| [`pinax config unset <key>`](/configuration#configuration-file) | Remove a setting |
| [`pinax config path`](/configuration#configuration-file) | Where the configuration file is |
| [`pinax gh [<gh argument>...]`](/gh-wrapper) | Run `gh` through the wrapper |
| [`pinax setup-wrapper`](/gh-wrapper#set-up) | Place a gh wrapper |
| [`pinax wrapper-status`](/gh-wrapper#set-up) | Say whether the wrapper is in use |
| [`pinax remove-wrapper`](/gh-wrapper#set-up) | Delete the wrapper |
| [`pinax report [--day <YYYY-MM-DD>]`](/report) | Who uses the quota on one UTC day (default: today) |
| [`pinax completions <shell>`](#completions) | Print the completion script of a shell |
| `pinax --version`, `-V` | `pinax <version>` |

`pinax --help`, `-h` and `help` list every command and exit 0. `pinax <command> --help` and `pinax help <command>` show the help of one command; everything after `pinax gh` goes to `gh` unchanged. `pinax` without arguments prints the list to stderr and exits 2, as do unknown commands and wrong arguments, with a hint.

## Common options

| Option | Commands | Meaning |
| --- | --- | --- |
| `--repo [host/]owner/repo` | queries, `refresh`, `status`, `remove`, `mcp`, `init` | The repository; the host is github.com when left out. Default: the git remote `origin` of the current directory, except for [`remove`](#remove-a-copy), which requires the option. `mcp` also starts without one, and its tools take a [`repo`](/mcp#repositories) per call. |
| `--account <name>` | queries, `refresh`, `mcp`, `init` | The `gh` account, see [Accounts](/configuration#accounts). |
| `--max-age <s>` | queries | Refresh first when the copy is older, in seconds (default: [`max-age`](/configuration#configuration-file), else 30), see [Refresh and freshness](/refresh). |
| `--json` | queries except `graph`, `refresh`, `status`, `report`, `init`, `config` | Print one JSON object instead of text. |
| `--dir <dir>` | `setup-wrapper`, `wrapper-status`, `remove-wrapper` | The directory of the wrapper. |

## Queries

The queries are `list`, `ready`, `blocked`, `show`, `tree`, `graph`, `milestone`, `search`, `pr` and `prs`. Each one refreshes the copy first when it is older than `--max-age`. When GitHub cannot be reached or the quota is spent, it answers from the copy, marked as [`stale`](/refresh#when-github-cannot-be-reached); when the refresh fails for another reason, it answers nothing and exits 1.

In the text output, control characters in text from GitHub are replaced by spaces. An issue of the queried repository is named `#<nr>`, one of another repository `owner/repo#<nr>`; with [`--owner`](#across-repositories) every issue is named with its repository.

In the text output of `list`, `ready`, `blocked`, `search`, `prs`, `milestone` without a title and `graph`, a query without a result prints nothing on stdout, says so in one sentence on stderr and exits 0. With `--json` an empty result is the usual object and nothing is said on stderr.

### list

The issues of the repository, the most recently updated first; of two updated at the same time, the higher number first.

```sh
pinax list --state all --limit 20
```

| Option | Meaning |
| --- | --- |
| `--state open\|closed\|all` | Which issues by their state (default: `open`). |
| `--limit <n>` | At most this many, the most recently updated (default: all). |
| `--status <name>` | Only issues with this [Project Status](/refresh#project-status), in any case and in any Project. |
| `--label <name>` | Only issues with this label, in any case; repeat it to ask for every one of several. |
| `--milestone <title>` | Only issues that have this milestone themselves, found as by [`milestone`](#milestone); an unknown one exits 1. |
| `--assignee <login>` | Only issues assigned to this login, in any case. |
| `--parent <nr>` | Only the direct sub-issues of issue `<nr>` of this repository; an unknown number exits 1. |
| `--updated-since <time>` | Only issues last updated at that time or later: `<n>m`, `<n>h` or `<n>d` before now, a date `YYYY-MM-DD` (UTC) or an RFC 3339 time; anything else exits 2. |
| `--owner <[host/]owner>` | Every mirrored repository of this owner instead of one, see [Across repositories](#across-repositories). |

- The filters combine: an issue has to meet all of them, and `--limit` counts those that are left. A filter without a match gives an [empty result](#queries) and exit 0.
- In JSON each issue has its fields without body and comments: title, level, author, state, state reason, milestone, labels, assignees, timestamps, parent, sub-issues with their total and the number completed, and every blocker with its state (`null`: unknown).
- `project_items` lists the Projects of the issue with `owner`, `number` and `status` (`null`: none set), empty in no Project. The text line ends with them, as `(owner/17: Todo)`, `-` for no Status; an issue in no Project has nothing there.
- `--status` with an unknown name gives an empty result. `ready` and `blocked` ignore the Status, so they can disagree with `list --status`.

### ready

The open PBIs and Bugs without a hold label and without a blocker that holds, see [Quick start](/quick-start#which-issues-are-ready). The settings [`ready-kinds` and `hold-labels`](/configuration#what-ready-lists) change the kinds and the labels.

```sh
pinax ready --labeled-ready --milestone M3
```

| Option | Meaning |
| --- | --- |
| `--labeled-ready` | Only the issues with the label `ready`. |
| `--unassigned` | Only the issues without an assignee. |
| `--milestone <title>` | Only the issues of that milestone and those below its open Features. The milestone is found as by [`milestone`](#milestone); an unknown one exits 1. |
| `--sort <number\|unblocks>` | The order, `number` by default. `unblocks` lists first the issues that the most open issues wait for, then by number. |
| `--owner <[host/]owner>` | Every mirrored repository of this owner instead of one, see [Across repositories](#across-repositories). |

- With `--sort unblocks`, each issue has in `unblocks` the number of open issues of its repository that wait for it, directly or through other open issues, each counted once; a cycle of blockers ends the count. The text line ends with `(unblocks <n>)` when it is not 0. With `--owner` the order is over all repositories. `--milestone` narrows the list, not the count.
- It checks neither the label `ready` nor `Requires:` lines.
- `--labeled-ready`, `--unassigned` and `--milestone` together keep the issues that meet all of them.
- Without `--unassigned` an assigned issue is listed too. In JSON, each issue of `ready`, `blocked` and `milestone <title>` names its `assignees` and its `updated_at`.
- An issue that an open pull request closes stays in the list and carries `pull_requests` as `show` does, so that nobody starts it twice.

### blocked

The open issues that have an open or unknown blocker, with those blockers.

```sh
pinax blocked
```

| Option | Meaning |
| --- | --- |
| `--owner <[host/]owner>` | Every mirrored repository of this owner instead of one, see [Across repositories](#across-repositories). |

A blocker closed as not planned or as a duplicate is not listed here, but it still keeps its issue out of `ready`.

### show

One issue: title, state, labels, milestone, assignees, author, timestamps, parent, sub-issues, blockers, body and comments (oldest first).

```sh
pinax show 12 --json
```

- In JSON, `parent` is `{"repo", "number"}`, also for a parent in another repository, or `null` without one; `repo` is the name, or `owner/name` for another owner. A changed parent arrives with a [refresh](/refresh), at the latest with the next [full resync](/refresh#full-resync), every 7 days.
- The JSON also holds `node_id`, `author_details`, `milestone_details`, `label_details` and `assignee_details`, the [details](/library#issue-details) `gh` prints for them.
- When open pull requests close the issue, `pull_requests` lists them by number with `number`, `title`, `is_draft` and `head_ref_name`; the field is left out when there are none.
- `project_items` and the text line `project status:` show the Projects and their Status as for `list`; the text has no line for an issue in no Project.
- A blocker of another owner is named `owner/name` in `repo`.

### tree

The issue and its sub-issues, all levels, with their state.

```sh
pinax tree 12
```

### graph

A [Mermaid](https://mermaid.js.org/syntax/flowchart.html) `flowchart LR` of the dependencies between open issues, for an issue, a pull request or a page: one node per open issue that blocks or is blocked by another, one arrow from the blocker to the blocked issue. On GitHub, put it in a code block of the language `mermaid`.

```sh
pinax graph --milestone M3
```

| Option | Meaning |
| --- | --- |
| `--milestone <title>` | Only what blocks the issues `ready --milestone` looks at; an unknown one exits 1. |
| `--parent <nr>` | Only what blocks the issues of this repository below issue `<nr>`, at any depth; an unknown number exits 1. |

- With both options an issue has to meet both. A blocker outside of them is shown too, but not what blocks it in turn.
- A node shows `#<nr>` and the title without its `[Level]` prefix. A blocker of another repository shows `owner/repo#<nr>`, with the title when a local copy has it.
- A blocker of unknown state counts as open, as in [`blocked`](#blocked).
- An issue that [`ready`](#ready) lists has the class `ready` and is green.
- Titles stay text: what Mermaid would read in them is written as entity codes.
- Without a dependency it prints nothing, says so on stderr and exits 0, see [Queries](#queries).
- There is no `--json`; the MCP tool [`graph`](/mcp#tools) answers the nodes and edges as JSON.

### milestone

With a title: number, title, description, state, due date, URL, the open and closed counts and the open and closed issues of the milestone. Without one: all milestones, open and closed, by title, with the same fields and without the issues; `--state` narrows the list. Titles `M<n>[.<m>] [Topic] [(x.y.z)]` come first, their number parts read as numbers (`M048`, `M048.1`, `M049`), then the other titles.

```sh
pinax milestone M3
pinax milestone --state open
```

| Option | Meaning |
| --- | --- |
| `--state open\|closed\|all` | Which milestones the list holds, by their state (default: `all`). With a title it exits 2. |
| `--owner <[host/]owner>` | Every mirrored repository of this owner instead of one, see [Across repositories](#across-repositories). |

- The argument is the full title (in any case), `M<n>` for a title such as `M<n> Topic (x.y.z)`, or the version `x.y.z` in the parentheses of such a title; a leading `v` is allowed.
- A milestone without issues has an empty list. The counts are those of GitHub, which include pull requests.
- The fields other than the title and the issues are `null` while only the issues name the milestone, which is the case in a copy of an older pinax until its next refresh.

### search

The issues whose title, body or comments contain the terms, without a request to GitHub search and its quota. The best match comes first, ranked by `bm25`.

```sh
pinax search gh-wrapper max-age
pinax search --fts '"release PR" NOT draft' --state all
```

| Option | Meaning |
| --- | --- |
| `--fts` | Read the terms as [FTS5 query syntax](https://sqlite.org/fts5.html#full_text_query_syntax) instead of plain words. |
| `--state open\|closed\|all` | Which issues by their state (default: `open`). |
| `--limit <n>` | At most this many, the best matches (default: 20); with `--owner`, see below. |
| `--owner <[host/]owner>` | Every mirrored repository of this owner instead of one, see [Across repositories](#across-repositories). |

- With `--owner` the hits of all repositories are ordered by update time, the most recently updated first, not by rank: each repository has its own index, so the ranks of two do not compare. Each gives its best matches up to `--limit`, and of all of them the most recently updated `--limit` are listed.
- Each issue has its number, title, state, labels and a snippet of the match. In JSON the matched words of the snippet are between `**`; the text has no mark.
- The terms are plain words, split at white space. Each one is searched as it stands, and all must occur in an issue: `gh-wrapper` finds the words `gh` and `wrapper` next to each other. `OR`, `NOT`, `AND`, `NEAR`, quotes, `*`, `:` and brackets have no special meaning. Case and diacritics are ignored.
- A term without a letter or digit is left out. When none is left, the command exits 2 with `no word to search for`.
- With `--fts` the terms are joined with spaces and passed on in FTS5 query syntax: words that must all occur, `"a phrase"`, `OR`, `NOT`, a prefix `word*` and a column `title:`, `body:` or `comments:`. Quote the query for the shell. A query that is no valid FTS5 syntax exits 2 with the reason.
- Pull requests and the syntax of GitHub search are not supported.

### pr

One pull request of the repository: number, title, state (`draft`, `open`, `closed` without a merge, or `merged`), head and base branch, author, labels, review decision, URL, the times it was created, updated, closed and merged, and the issues it closes. A `-` stands for what it does not have.

```sh
pinax pr 34 --json
```

- In JSON, `result` is the pull request as an item of [`prs`](#prs) has it: `state` is `open` for a draft, and `is_draft` says so.
- A number the copy has no pull request for exits 1 with a message that names it, also the number of an issue, which names `pinax show <nr>`.
- Comments, reviews, checks and files are not mirrored.

### prs

The pull requests of the repository, the most recently updated first; of two updated at the same time, the higher number first.

```sh
pinax prs --state merged --limit 10
pinax prs --base release/next --label bug
pinax prs --state all --closes 7
```

| Option | Meaning |
| --- | --- |
| `--state open\|closed\|merged\|all` | Which pull requests by their state (default: `open`); `closed` includes the merged ones, as `gh pr list --state closed`. |
| `--label <name>` | Only pull requests with this label, in any case; repeat it for all of several. |
| `--base <branch>` | Only pull requests that merge into this branch, as it is written. |
| `--head <branch>` | Only pull requests of this branch, as it is written. |
| `--author <login>` | Only pull requests of this login, in any case. |
| `--draft`, `--draft=false` | Only drafts, or only the others (default: both). |
| `--closes <nr>` | Only pull requests that close this issue of the repository; not with `--owner`. |
| `--limit <n>` | At most this many of those the filters leave, the most recently updated (default: all). |
| `--owner <[host/]owner>` | Every mirrored repository of this owner instead of one, see [Across repositories](#across-repositories). |

A pull request is listed when it matches every filter that is set.

In JSON each pull request has its number, node id, title, state (`open`, `closed` without a merge, or `merged`), draft flag, head and base branch, author, review decision (`null`: none required), URL, timestamps, labels and the issues it closes. Comments, reviews and checks are not mirrored.

### Across repositories

`list`, `ready`, `blocked`, `milestone`, `search` and `prs` take `--owner <[host/]owner>` instead of `--repo` (together they exit 2) and answer over every mirrored repository of the owner, found by its `store.db` below the state directory.

- A repository without a [copy](#copies) is not part of it, also not in `failed`, and none at all exits 1.
- Each is refreshed by `max-age` as for one repository, up to 4 at the same time (so up to 16 requests at once, see [What a refresh reads](/refresh#what-a-refresh-reads)), which can spend the quota of all of them, and the answers are merged: each item carries `repo` (`owner/name`) and the text lines read `owner/name#<nr>`.
- `list`, `search` and `prs` are ordered by update time over all repositories, the most recently updated first (of two updated at the same time, the higher number first), and `--limit` counts over all.
- The filters of `list` work with `--owner`, except `--parent`: a number names an issue of one repository, so the two together exit 2. The filters of `prs` work with `--owner` too, except `--closes`, for the same reason. `--milestone` is found in each repository; one without it is left out, and none with it exits 1.
- `milestone <title>` merges the milestones of that title: the fields of the first, the counts added up, the issues of all; a repository without it is left out.
- A repository whose refresh or read fails is listed in `failed` (`{"repo", "error"}`; each also on stderr), and the others still answer with exit 0.
- A repository that [cannot be reached](/refresh#when-github-cannot-be-reached) answers from its copy and is not in `failed`; `stale` is then `true` for the whole answer, and stderr names the repository.
- `as_of` is that of the oldest copy. Without `--owner` the output has neither `repo` nor `failed`.
- `show`, `tree`, `graph` and the branches do not take `--owner`. [`status --owner`](#refresh-and-status) lists the copies without refreshing them, and [`refresh --owner`](#refresh-every-copy-of-an-owner) refreshes all of them.

### Links to other repositories

A sub-issue in another repository of the same owner is looked up in the local copy of that repository; without one it is unknown. A [blocker in another repository](/refresh#blockers-in-other-repositories) has the state a refresh read from GitHub, or the newer one of the local copy of that repository. Without either it is unknown, and an unknown blocker counts as open.

## Copies

A repository has a copy once a refresh of it succeeded. The first one reads the whole repository, so a query, `refresh` (also with `--missing`), `init` or an MCP tool that finds no finished one writes one line to stderr before it asks GitHub, `pinax: owner/name: first sync, this can take a while`; stdout and the JSON output are the same as without it. A refresh of a copy writes no such line, its weekly [full resync](/refresh#full-resync) included, and [`pinax gh`](/gh-wrapper) never does. A query, an MCP tool, `refresh` or `init` whose first refresh fails leaves no store behind; its error and exit code stay those of the refresh. An older pinax could leave an empty store: the next `status`, query or `refresh` of that repository that does not fill it removes it, but never while another process refreshes it. A store that cannot be removed is named in one line on stderr and changes nothing else. A store with a finished refresh is removed only by [`pinax remove`](#remove-a-copy).

## Refresh and status

`refresh` always asks GitHub and prints what it did (`full` or `incremental`) with the REST calls and GraphQL points it cost. With `--full` it reads all issues and comments again.

```sh
pinax refresh --full
```

`status` asks nothing and creates nothing: without a copy it says `age: never` (`last_refresh: null`) and exits 0. It prints the repository, the database file, the age of the copy, the last full resync and the last quota cost. When that refresh saw [what GitHub counted](/refresh#what-github-counted), a line `quota left: core <remaining> of <limit>, graphql <remaining> of <limit> at <time>` follows, with the time of the refresh; in JSON they are `last_cost.core` and `last_cost.graphql` (`limit`, `used`, `remaining`, `reset`), `null` without one. When the last refresh is more than 7 days after the last full resync, the text also says that [a full resync is deferred](/refresh#the-quota-reserve). In JSON, `project_scope_missing` says whether the token of the last refresh that read issues lacks the [scope `read:project`](/refresh#project-status).

After a rate-limit answer `status` also shows the time before which [no refresh asks GitHub](/refresh#after-a-rate-limit-answer), as the line `rate limit: no refresh before <time>` and in JSON as `rate_limited_until`, `null` when there is none. It is the time of the token a refresh of the repository would use (the MCP tool `status` takes the `--account` of its server). To find the token it may run `gh auth token`; it still sends no request.

`status --owner <[host/]owner>` prints the same block for every copy of the owner, ordered by repository name, with an empty line between two; together with `--repo` it exits 2. It asks GitHub nothing and changes no copy (a store of an older schema is upgraded when it is opened, as by every command), so it leaves out the once-only text notice about the scope `read:project` (`project_scope_missing` in JSON still says it). A store that was never refreshed is no copy and is left out. One that cannot be read (a newer schema, a broken file) is named with its error on stderr while the others are printed, and the exit code stays 0. An owner without a copy prints nothing and exits 0. `--json` prints `{"owner", "copies", "failed"}`: `owner` as `host/owner`, each of `copies` as `status --json` prints one repository, and `failed` with `repo` (`owner/name`) and `error`; its schema is [`statuses`](https://github.com/GravionLabs/pinax/blob/main/schema/statuses.schema.json).

When the last refresh of a copy failed, `status` shows when and why, as the line `last failed refresh: <time>: <reason>` and in JSON as `last_failure_at` and `last_failure_reason`, both `null` otherwise. So a copy that is old because every refresh fails (a token without access, a renamed repository) can be told from one nobody asked for. See [What a failed refresh leaves](/refresh#what-a-failed-refresh-leaves).

### Refresh every copy of an owner

`refresh --owner <[host/]owner>` refreshes every [copy](#copies) of the owner, one after the other by repository name, each as `refresh --repo` does it: it always asks GitHub.

```sh
pinax refresh --owner gravionlabs
```

```text
gravionlabs/ci: incremental: REST calls 5, GraphQL points 0
gravionlabs/pinax: full: REST calls 24, GraphQL points 71
```

- Each repository has its line with the outcome (`incremental` or `full`) and the cost as soon as it is done. This can take minutes for many or large repositories.
- A repository that fails, also one whose store cannot be read, is named with its reason on stderr and the others are still refreshed. Its copy stays as [a failed refresh leaves it](/refresh#what-a-failed-refresh-leaves). The exit code is then 1, else 0.
- A store that was never refreshed is no copy and is left out. An owner without a copy is nothing to do, which one line says, with exit 0. No copy is created: that is [`--missing`](#create-the-missing-copies) or `--repo`.
- `--owner` with `--repo`, `--missing` or `--full` exits 2: a full resync stays a call per repository.
- `--account` applies as for one repository.
- `--json` prints `{"owner", "refreshed", "failed"}`: `owner` as `host/owner`, each of `refreshed` with `repo` (`owner/name`), `outcome`, `rest_calls` and `graphql_points`, and `failed` with `repo` and `error`; its schema is [`refresh-owner`](https://github.com/GravionLabs/pinax/blob/main/schema/refresh-owner.schema.json).

### Create the missing copies

The [gh wrapper](/gh-wrapper) never creates a copy. `refresh --missing` creates those that were missed most: it reads the [call log](/gh-wrapper#log) of one UTC day and takes each repository with at least 5 calls of the reason `no-store:<owner>/<repo>`.

```sh
pinax refresh --missing
pinax refresh --missing --day 2026-01-15
```

| Option | Meaning |
| --- | --- |
| `--missing` | Create the missing copies; with `--repo` or `--full` it exits 2. |
| `--day <YYYY-MM-DD>` | The day of the calls (default: today, UTC); without `--missing` it exits 2. |

- A repository that has a copy by now is left out. One whose owner has no copy of any repository on this machine is not created, but named with the command that creates it, so that a look at a large foreign repository does not read it all.
- The others get their first refresh one after the other, those with the most calls first. Each has one line with its calls and cost as soon as it is done. This can take minutes for large repositories.
- A repository that fails is named with its error on stderr, leaves no copy behind, and the others go on. The exit code is then 1, else 0, also when there is nothing to do, which one line says.
- The log has no host: the repositories are taken to be on github.com. One of another host is created with `--repo <host>/<owner>/<repo>`.
- `--account` applies as for one repository.

## Remove a copy

`remove` deletes the copy of one repository, for example of one that was archived or renamed, so that queries with `--owner` no longer refresh and list it. It asks GitHub nothing.

```sh
pinax remove --repo gravionlabs/pinax
```

- `--repo` is required, also in a clone of the repository: without it the command exits 2.
- It deletes the [directory of the store](/configuration#where-the-data-is) with every file in it and prints its path. That includes a store that was never refreshed or cannot be read. The logs, the pauses and the [cache of the gh wrapper](/gh-wrapper#cache) stay.
- While another process refreshes the copy, it removes nothing and exits 1. On Windows the same holds while another process has the store open.
- A repository without a copy exits 1, and nothing is created.
- The next query or `refresh` of the repository creates the copy again, with a first sync that reads all of it.

## Init

`pinax init` sets up pinax for one repository. It is optional: a query [syncs by itself](/refresh). It asks GitHub for the repository, which checks the access, and runs the first sync. Then it offers two things that change files outside pinax:

- the [gh wrapper](/gh-wrapper), as `pinax setup-wrapper` installs it. It is installed once per machine and serves all repositories;
- the [MCP server](/mcp), with `claude mcp add`, `codex mcp add`, `copilot mcp add` and `opencode mcp add` for those found on `PATH`. OpenCode is registered this way when the help of `opencode mcp add` shows that it takes a local server from its arguments (as 1.19.5 does); else `init` prints the lines to add.

| Option | Meaning |
| --- | --- |
| `--wrapper` | Install the gh wrapper without asking. |
| `--mcp` | Register the MCP server without asking. |
| `-g`, `--global` | Register the MCP server for the user, see [Scope](#scope). It does not answer whether to register. |
| `--harness <name>[,<name>]` | Only these harnesses: `claude`, `codex`, `copilot`, `opencode`; may be repeated (default: all found). An unknown name exits 2. |

`--harness` limits the registration and the printed lines to the named harnesses. A named one that is not on `PATH` gets its lines printed.

### Scope

| Harness | Without `--global` | With `--global` |
| --- | --- | --- |
| Claude Code | `local`: only the project `init` runs in | `--scope user`: all projects |
| Codex | the user configuration | the same |
| Copilot CLI | the user configuration | the same |
| OpenCode | 1.19.5: the user configuration; printed lines are for `opencode.json` of the project | the user configuration (`~/.config/opencode/`) |

With `--global` the registered command has no `--repo`, so the server takes the repository of the directory it starts in, and outside a clone each call [names its repository](/mcp#repositories); only a registration for the user counts as present.

On a terminal it asks before each of the two and installs nothing without a yes. Without a terminal, or with `--json`, it asks nothing and prints the commands. `--wrapper` and `--mcp` answer with yes, for scripts.

Running it again is safe: what is installed already stays as it is. A wrapper or a harness call that fails is reported with the commands to run; the sync stays and the exit code is 0. With `--json`, check the `state` of each entry. Without `--global`, when `--repo` names another repository than the `origin` of the current directory, the registered server gets `--repo` too. `--account` is used for this run only; `init` prints the `pinax config set` call that keeps it.

## Completions

`pinax completions <shell>` prints the completion script of `bash`, `zsh`, `fish`, `powershell` or `elvish` to stdout; another name exits 2 with these names. The script completes commands, options and the fixed values of options such as `--state` and `--harness`, not issue numbers or milestones.

[Homebrew](/install#homebrew) installs the scripts for bash, zsh and fish. Without it, add the line of your shell yourself: pinax writes no file and no shell profile. The line loads the script of the installed version each time the shell starts.

| Shell | File | Line |
| --- | --- | --- |
| bash | `~/.bashrc` | `eval "$(pinax completions bash)"` |
| zsh | `~/.zshrc`, after `compinit` | `eval "$(pinax completions zsh)"` |
| fish | `~/.config/fish/config.fish` | `pinax completions fish \| source` |
| PowerShell | the file `$PROFILE` names | `pinax completions powershell \| Out-String \| Invoke-Expression` |
| Elvish | `~/.config/elvish/rc.elv` | `eval (pinax completions elvish \| slurp)` |

Without `compinit` in `~/.zshrc`, add `autoload -Uz compinit && compinit` before the line.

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
| `pr` | [`pr`](https://github.com/GravionLabs/pinax/blob/main/schema/pr.schema.json) | `{"as_of", "result": {"number", "title", "state", "is_draft", "head_ref_name", "closes", …}}` |
| `prs` | [`prs`](https://github.com/GravionLabs/pinax/blob/main/schema/prs.schema.json) | `{"as_of", "result": [{"number", "title", "state", "is_draft", "head_ref_name", "closes", …}, …]}` |
| `refresh` | [`refresh`](https://github.com/GravionLabs/pinax/blob/main/schema/refresh.schema.json) | `{"outcome", "rest_calls", "graphql_points"}` |
| `refresh --missing` | [`refresh-missing`](https://github.com/GravionLabs/pinax/blob/main/schema/refresh-missing.schema.json) | `{"created": [{"repo", "calls", "rest_calls", "graphql_points"}, …], "skipped": [{"repo", "calls"}, …], "failed": [{"repo", "calls", "error"}, …]}` |
| `refresh --owner` | [`refresh-owner`](https://github.com/GravionLabs/pinax/blob/main/schema/refresh-owner.schema.json) | `{"owner", "refreshed": [{"repo", "outcome", "rest_calls", "graphql_points"}, …], "failed": [{"repo", "error"}, …]}` |
| `status --owner` | [`statuses`](https://github.com/GravionLabs/pinax/blob/main/schema/statuses.schema.json) | `{"owner", "copies", "failed"}` |
| `status` | [`status`](https://github.com/GravionLabs/pinax/blob/main/schema/status.schema.json) | `{"repository", "store", "last_refresh", "age_seconds", "last_full_resync", "last_cost", "project_scope_missing", "rate_limited_until", "last_failure_at", "last_failure_reason"}` |
| `init` | [`init`](https://github.com/GravionLabs/pinax/blob/main/schema/init.schema.json) | `{"repository", "sync", "wrapper", "mcp", "hints"}` |
| `config` | [`config`](https://github.com/GravionLabs/pinax/blob/main/schema/config.schema.json) | `{"path", "settings": [{"key", "value"}, …]}`; `path` has no `settings` |
| `report` | [`report`](https://github.com/GravionLabs/pinax/blob/main/schema/report.schema.json) | `{"day", "calls", "mirror", "repositories", "hours"}` |

With `--owner`, `list`, `ready`, `blocked`, `milestone`, `search` and `prs` add `repo` to each item and `failed` to the object, see [Across repositories](#across-repositories).

`as_of` is the time of the last refresh of the oldest copy the answer read (`null`: never refreshed). The queries add `"stale": true` when GitHub [could not be reached](/refresh#when-github-cannot-be-reached) and the answer is from the copy; the field is left out otherwise. For example:

```json
{"as_of":"2026-01-15T09:30:00Z","result":[{"number":12,"title":"[PBI] feat: an example","level":"PBI","state":"open","labels":[],"milestone":null,"assignees":[],"updated_at":"2026-01-14T17:05:00Z"}]}
```

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | ok; also a query answered from the copy because GitHub [cannot be reached](/refresh#when-github-cannot-be-reached), see `stale`. |
| 1 | Error, with a message on stderr (`refresh --missing --json` and `refresh --owner --json` name it in `failed`); also an unknown issue, pull request or milestone, a `remove` that removed nothing, an unknown or unset key, an invalid value and an unknown account. |
| 2 | Usage error; also no `--repo` outside a repository with an `origin`, `remove` without `--repo`, a `--day` that is no date, a `search` without a word, and a `search --fts` query that is no valid FTS5 syntax. |

`pinax gh` exits with the code of `gh`, see [gh wrapper](/gh-wrapper#exit-code).
