---
title: gh wrapper
description: An optional gh wrapper that answers issue, pull request and repository reads from the mirror, with an ETag cache and a call log.
---

`pinax gh <argument>…` runs a `gh` call and writes one log line for it. A call is answered without the real `gh` only when the output is exactly the same; every other call runs unchanged. `gh` chooses the account of a call: the `[accounts]` of the [configuration](/configuration) do not apply to it. They do apply to [the token of a refresh](/refresh#the-token-and-the-etags) the wrapper makes.

## What is answered

| Call | Answered from the mirror or the cache | Goes to `gh` |
| --- | --- | --- |
| `gh issue view <n>` | [From the mirror](#issue-view-from-the-mirror) with `--json` and fields of the copy, an old copy [confirmed by a read of the issue](#an-old-copy-one-read-of-the-issue); [read live](#issue-comments-read-live) with `--comments` or the field `comments` | No `--json` and no `--comments`, `--web`, `--template`, other fields such as `parent` |
| `gh issue list` | [From the mirror](#issue-list-from-the-mirror) with `--json`, `--state`, `--label`, `--milestone`, `--assignee`, `--author`, `--limit` | `--search`, `--app`, `--mention`, `@me`, no `--json` |
| `gh pr view` | [From the mirror](#pull-requests-from-the-mirror) with `--json` and fields of the copy; with `headRefOid`, `body` or `mergeCommit` it is [read live](#pull-request-read-live) | `statusCheckRollup`, `mergeable`, `reviews`, `files`, `--comments`, no `--json` |
| `gh pr list` | [From the mirror](#pull-requests-from-the-mirror) with `--json`, `--state`, `--head`, `--base`, `--label`, `--author`, `--draft`, `--limit` | `--search`, `@me`, fields the copy does not hold, no `--json` |
| `gh repo view` | [From the mirror](#repository-view-from-the-mirror) with `--json` and `id`, `name`, `nameWithOwner`, `url`, `owner`, `defaultBranchRef` | Other fields, `--web`, `--branch`, `--template`, no `--json` |
| `gh api <route>` | A plain `GET` from the [`ETag` cache](#cache) | Writes, GraphQL, `--paginate` of [several pages](#cache), fields, `{placeholder}`, [`rate_limit`](#the-rate-limit-is-not-cached); a [conditional read](#conditional-reads-of-the-caller) is logged with its status |

- **From the mirror**: the local copy answers, refreshed first when it is older than `max-age`. The log says `mirror`. For [`issue view` of an old copy](#an-old-copy-one-read-of-the-issue) one read of the issue takes the place of the refresh, and the log says `hit` or `miss`.
- **Read live** and **from the cache**: GitHub is asked with an `ETag`, and an unchanged answer (`304`) costs no quota. The log says `hit` or `miss`.
- For all of them, a terminal as output and `GITHUB_QUOTA_CACHE=off` run the real `gh`, and `--jq` needs `jq` on `PATH`.

The exact conditions and the special cases are in the sections below.

No `gh` call creates a copy or waits for one: [`pinax refresh --missing`](/commands#create-the-missing-copies) creates those that calls lacked most.

## Set up

To send every `gh` call through pinax, place a `gh` in front of the real one:

```sh
pinax setup-wrapper [--dir <dir>]   # places a gh in <dir>
pinax wrapper-status [--dir <dir>]  # is it installed and first on PATH?
pinax remove-wrapper [--dir <dir>]  # delete it; the log stays
```

- macOS and Linux: `<dir>` is `~/.local/bin`; the `gh` there is a `sh` script that calls this `pinax`. Run `setup-wrapper` again when the binary moves.
- Windows: `<dir>` is `%LOCALAPPDATA%\pinax\bin`; the `gh.exe` there is a copy of the binary. Run `setup-wrapper` again after an update. When the copy differs from the `pinax` that runs `wrapper-status`, it says so in a last line, which names `pinax setup-wrapper` (with `--dir` for a `<dir>` other than this one).
- `setup-wrapper` needs a real `gh` on `PATH`. It overwrites only its own file and the wrapper of the `github-quota` skill, which it replaces.
- It changes no shell profile or `PATH` setting: when `<dir>` is not before the real `gh`, it prints what to do.

## Issue view from the mirror

`gh issue view <n> --json <fields>` is answered from the local copy when all of these hold:

- the repository has a copy: the one of `-R`, else `GH_REPO`, else the git remote `gh` takes, on the host of `GH_HOST` (default github.com)
- every field is one of `number`, `title`, `body`, `state`, `stateReason`, `closed`, `url`, `createdAt`, `updatedAt`, `closedAt`, `labels`, `milestone`, `author`, `assignees` and `id`
- the only other flags are `--jq` (`jq` must be on `PATH`) and `-R`, each once; the issue is a number or `#<n>`
- stdout is not a terminal and `GITHUB_QUOTA_CACHE` is not `off`
- the copy holds the issue and every detail `gh` prints for the fields

A copy younger than `max-age` answers without asking GitHub; an old one is [confirmed or refreshed](#an-old-copy-one-read-of-the-issue) first. The output is that of `gh` byte for byte: the keys as `gh` orders them, labels in the order of their creation, `null` for a missing milestone or close date. Some fields need more than the copy has, and then the call goes to GitHub:

- `url`: the copy keeps the repository name in lower case, so the URL takes its case from a milestone of the repository; without a milestone it is not answered
- `assignees`: answered for at most one assignee, as the copy does not keep the order GitHub lists them in
- `author`: answered for a user or a bot, not for a mannequin or a deleted account

Comments are [read live](#issue-comments-read-live). Any other field (such as `parent`), flag (`--web`, `--template`), an issue the copy does not have, a failed refresh or read, an issue that differs or a failed `jq` filter runs the real `gh`. The log line of an answered call has the cache result `mirror`, after a read of the issue `hit` or `miss`.

### An old copy: one read of the issue

When the copy is older than `max-age`, holds the issue and has no [stale mark](#writes-mark-the-mirror-stale) for it (nor one for the whole repository), the repository is not refreshed. The issue alone is read with `gh api repos/<owner>/<repo>/issues/<n>` through the [`ETag` cache](#cache): an unchanged issue (`304`) costs no quota, a changed one or the first read with a token one REST request.

The answer still comes from the copy, as REST lacks values `gh` prints, such as the name of the author. It is given only when every value that both the REST answer and the copy hold is equal: number, node id, title, body, state and its reason, the dates, the labels with their colors and descriptions, the milestone, the assignees and the author. This holds for a `304` too, where the answer is the cached one. An equal `updatedAt` alone is not enough: a renamed label or milestone may not move it. REST names a bot otherwise than `gh` does, so a bot is compared by its node id.

- An equal issue is printed from the copy; the log says `hit` (`304`) or `miss`.
- An issue that differs is marked stale in the copy, the real `gh` runs with the call unchanged and the log says `pass` with the reason `changed`. The next call for it refreshes the copy.
- A failed read (network, `403`, `404`, `410`) or an answer that is no issue runs the real `gh`, marks nothing and gives the reason `read`.
- When the copy lacks a detail `gh` prints, no read is made: the real `gh` runs with the reason `detail`.

An issue the copy does not hold and an issue with a stale mark are refreshed for as before, and so are `issue list`, `pr view`, `pr list` and `repo view`.

## Issue comments read live

`gh issue view <n> --comments` and `gh issue view <n> --json …,comments` are read with `gh api repos/<owner>/<repo>/issues/<n>/comments` through the [`ETag` cache](#cache). GitHub confirms every answer, so a new, edited or deleted comment is seen although the copy is young. Unchanged comments (`304`) cost no quota, changed or new ones cost one REST request instead of a GraphQL point. The output is that of `gh` byte for byte.

- `--comments` takes only `-R` beside. It prints the raw form `gh` prints without a terminal and needs no copy. For the number of a pull request `gh` runs, which prints an error in this form.
- `--json comments` takes `--jq` (`jq` must be on `PATH`) and `-R` beside, and needs no copy. A second read, `gh api user`, tells `viewerDidAuthor`; it is cached the same way.
- Further fields in `--json` come [from the mirror](#issue-view-from-the-mirror) under its conditions, so they need a copy. For an old copy they are [confirmed by a read of the issue](#an-old-copy-one-read-of-the-issue), not by a refresh.
- A hidden comment, a comment with a reaction, an author that is neither a user nor a bot named `<name>[bot]`, and an issue with 100 comments or more run `gh`. So do any other field or flag, a terminal, `GITHUB_QUOTA_CACHE=off` and a failed read.

The log line of an answered call has the cache result `hit` (every read a `304`) or `miss`.

## Issue list from the mirror

`gh issue list --json <fields>` is answered from the copy under the conditions of `issue view`, with the same fields and output per issue. The call may have these flags, each once (`--label` as often as wanted), beside `--jq` and `-R`:

- `--state open|closed|all` (default `open`)
- `--label`: every label must match; one name per flag, a comma in it runs `gh`
- `--milestone`: a title or a number of a milestone of the copy
- `--assignee` and `--author`: a login, not `@me` and not `app/<bot>`
- `--limit` (default 30, at least 1)

The output is an array as `gh` prints it: the issues ordered by creation, the newest first, `[]` when none match. A name that differs from a name of the copy in case only, a bot as author, a milestone the copy does not know, `--search`, `--app`, `--mention`, `--web`, `--template`, a call without `--json` and any other flag run the real `gh`. The log line of an answered call has the cache result `mirror`.

## Pull requests from the mirror

`gh pr view [<n>|<branch>] --json <fields>` and `gh pr list --json <fields>` are answered from the copy under the conditions of `issue view` (a copy, no terminal, `GITHUB_QUOTA_CACHE` not `off`, refreshed by `max-age` first). The fields are `number`, `title`, `state`, `isDraft`, `headRefName`, `baseRefName`, `url`, `author`, `createdAt`, `updatedAt`, `closedAt`, `mergedAt`, `labels`, `reviewDecision`, `id` and `closingIssuesReferences`; the output is that of `gh` byte for byte, `""` for no `reviewDecision`, `null` for a missing close or merge date.

- `pr view` takes a number, `#<n>` or a branch name. Without one it takes the branch that `git branch --show-current` names, and looks it up by `headRefName`. A branch is answered when exactly one pull request has it as head; with two, `gh` decides (it prefers an open one). A detached HEAD, a branch whose `branch.<name>.merge` is another branch, a URL and `<owner>:<branch>` run `gh`.
- `pr list` takes `--state open|closed|merged|all` (default `open`; `closed` lists the merged ones too, as `gh` does), `--head`, `--base`, `--label` (as often as wanted, every label must match), `--author`, `--draft` and `--limit` (default 30), each once, beside `--jq` and `-R`. The output is an array ordered by creation, the newest first.
- A name that differs from one of the copy in case only, a bot as author, `@me`, `app/<bot>`, `--search`, `--web`, `--template` and any other flag run `gh`. So does any other field (`statusCheckRollup`, `reviews`, `files`, …), except those [read live](#pull-request-read-live).
- `closingIssuesReferences` is answered when the pull request closes no issue. `gh` prints the ids of the repository and its owner for each issue, which the copy does not keep, so a pull request that closes one runs `gh`.
- The copy keeps no repository of a head branch, so a pull request from a fork that shares its branch name with another is not told apart: with two pull requests of one head, `gh` answers.
- A copy that has not had a full resync since pull requests were mirrored (it is migrated, not yet read again) may lack them all: it runs `gh` until the next refresh.

The copy is as young as `max-age`. A change that no `gh pr` write of the wrapper made (a close on the web, a review, a push) is seen after the next refresh; `GITHUB_QUOTA_CACHE=off` reads live. The log line of an answered call has the cache result `mirror`.

## Pull request read live

`gh pr view [<n>|<branch>] --json <fields>` that the mirror does not answer is read with `gh api repos/<owner>/<repo>/pulls/<n>` through the [`ETag` cache](#cache). GitHub confirms every answer, so it does not depend on `max-age`. GitHub itself needs a second or two to show a pushed commit, for this read as for `gh`. An unchanged pull request (`304`) costs no quota, a changed or new one costs one REST request instead of a GraphQL point.

- The fields are `number`, `title`, `state`, `isDraft`, `headRefName`, `headRefOid`, `baseRefName`, `url`, `body`, `createdAt`, `updatedAt`, `closedAt`, `mergedAt`, `mergeCommit` and `id`; the output is that of `gh` byte for byte.
- `mergeCommit` is `{"oid":"…"}` for a merged pull request and `null` for any other one: REST names a test merge commit for those, which is not printed. A merged one for which REST names no commit runs `gh`.
- The pull request is a number, `#<n>`, a branch name or none, for the branch that is checked out. A URL and `<owner>:<branch>` run `gh`.
- The only other flags are `--jq` (`jq` must be on `PATH`) and `-R`, each once; `-R` needs a number or a branch. The repository is found as for the mirror. A number needs no copy.
- A branch needs the copy, which gives the number, [refreshed](#pull-requests-from-the-mirror) by `max-age` first: exactly one pull request of it has that head, and a detached HEAD or a branch that follows another one runs `gh`. The answer is given only when the REST answer names the same head branch, in the repository itself (not a fork), and the pull request is open or the branch is not the default one; else `gh` runs. A pull request opened for the branch outside the wrapper is seen after the next refresh.
- `mergeable`, `mergeStateStatus` and any other field run `gh`. So do a terminal, `GITHUB_QUOTA_CACHE=off` and a failed read, such as a `404`.

The log line of an answered call has the cache result `hit` (`304`) or `miss`.

## Repository view from the mirror

`gh repo view [<owner>/<repo>] --json <fields>` is answered from the copy under the conditions of `issue view` (a copy, no terminal, `GITHUB_QUOTA_CACHE` not `off`, refreshed by `max-age` first). The fields are `id`, `name`, `nameWithOwner`, `url`, `owner` and `defaultBranchRef`; the output is that of `gh` byte for byte, with the names in the case GitHub writes them.

- The repository is the one named, `<owner>/<repo>` or `<host>/<owner>/<repo>`, else the git remote `gh` takes. As in `gh`, this command does not read `GH_REPO` and has no `-R`.
- The only other flag is `--jq` (`jq` must be on `PATH`). Any other field (`description`, `isPrivate`, …) or flag (`--web`, `--branch`, `--template`), a URL and a name without its owner run `gh`.
- The copy reads the repository with each [full resync](/refresh#full-resync), so a renamed repository or default branch is seen after the next one, which can take 7 days; `GITHUB_QUOTA_CACHE=off` reads live. A copy of an older pinax runs `gh` until its next refresh.
- `defaultBranchRef` runs `gh` when the copy has no default branch: the repository has no branch, or the token of the refresh could not read it (a private repository and a token without `Contents: read`).

The log line of an answered call has the cache result `mirror`.

## Cache

A call is cached when it is `gh api <route>` with `GET`, with at most the flags `-X GET`, `-H`, `--jq`, `--silent`, `--paginate` and `--slurp`, no `If-*` header of its own, no `{placeholder}` and no full URL, and when stdout is not a terminal. `gh api rate_limit` (also `/rate_limit`) is [not cached](#the-rate-limit-is-not-cached). `--jq` needs `jq` on `PATH`. Anything else, and an error of the filter, runs the real `gh`; the [log](#log) says why.

An error answer of GitHub (`4xx` or `5xx`) is passed on from the one request, so GitHub is not asked a second time: the body on stdout, the lines of `gh` on stderr as they came, and the exit code of `gh`. It is the output of `gh api <route>` byte for byte, and nothing of it is stored. As with `gh`, `--jq` does not filter the body of an error, `--slurp` puts it inside one more array and `--silent` prints nothing on stdout. The log line has the cache result `miss` and the reason `status:<code>`. An answer without a status line (no connection, no token) runs the real `gh`. So does an error of a live read ([issue](#an-old-copy-one-read-of-the-issue), [comments](#issue-comments-read-live), [pull request](#pull-request-read-live)), which prints the message of its own command.

`--paginate` is answered when the answer has one page, that is no `Link` header with `rel="next"`. The output is that of `gh` byte for byte, with `--slurp` the body inside one more array. A call with and a call without `--paginate` share the entry of their route.

- The route is asked as written, so without `per_page` GitHub gives 30 items a page, where `gh --paginate` asks for 100: a list of more than 30 items runs `gh`.
- An answer with a further page runs `gh`, with the reason `paged`. The entry records it, and a later `--paginate` call of the route runs `gh` at once, without a request of the wrapper. A list that shrank to one page is noticed after a read without `--paginate` stored the entry anew.
- A `304` does not say whether a further page follows. So two entries are asked once more without `If-None-Match` for `--paginate`, which costs a request: one that an older pinax stored, and one whose list is as long as its page, after which a further page may have come.
- A commit (`repos/<owner>/<repo>/commits/<ref>`) and a comparison (`…/compare/…`) without `per_page` run `gh`: they have fewer pages without the `per_page=100` that `gh` adds.
- A route with `page` and without `per_page` runs `gh`: with the `per_page=100` that `gh` adds, the page starts at another item.
- `--slurp` without `--paginate` or with `--jq` runs `gh`, which refuses it.

`GITHUB_QUOTA_CACHE=off` turns the cache off.

### The rate limit is not cached

The answer of `rate_limit` holds the remaining quota and changes with every other request, so it would never give a `304`. `gh api rate_limit` and `gh api /rate_limit`, with any flags, also those of a [conditional read](#conditional-reads-of-the-caller), run the real `gh` unchanged; on macOS and Linux it replaces the process. The wrapper reads no entry for the call and stores none; an entry an older pinax stored goes as any unused one. The log line has the cache result `pass` and the reason `route`, also with `GITHUB_QUOTA_CACHE=off` and on a terminal. GitHub does not charge the call, and [`pinax report`](/report) counts it as free.

The entries are in `${XDG_STATE_HOME:-~/.local/state}/gh-cache`: mode 0600, never the token. A later store removes an entry that was unused for 7 days, and the least recently used ones while the cache is larger than 256 MiB. The setting [`cache-size`](/configuration#configuration-file) changes that limit:

```sh
pinax config set cache-size 1024   # in MiB
```

A store prunes at most once a minute per cache directory (the file `.pruned` in it holds the time), so between two prunings the cache may be above its limit by what was stored in that minute. With a configuration file that cannot be read or an invalid `cache-size`, the limit is 256 MiB.

## Conditional reads of the caller

A caller with its own `ETag` cache of another route than [`rate_limit`](#the-rate-limit-is-not-cached) sends `gh api <route> -i -H 'If-None-Match: …'` (or `If-Modified-Since`). The wrapper does not cache such a GET: it runs the real `gh` as a child, passes its output on as it comes and reads the status line. The log line, written after the call, has the cache result `revalidated` for a `304` and `pass` otherwise; the exit code is that of `gh`. On a terminal the call runs unchanged and is logged as `pass`.

## Log

The log is `${XDG_STATE_HOME:-~/.local/state}/gh-calls/<UTC day>.tsv`, on Windows below the user directory too. Each line holds time, parent, grandparent, working directory, `DELIVER_RUN`, agent, kind of token, method, call and cache (`hit`, `miss`, `pass`, `mirror` or `revalidated`). It holds no token, header or field value, and no repository: for a call answered from the mirror, the [query log](/report#the-query-log) names it. The call of `gh api graphql` carries the name of the operation (`api graphql Issues`); an anonymous query shows its root fields joined by `+`, with the first field below `repository` (`api graphql repository.issue+rateLimit`). The name is read from `-f query=…`, `-F query=…` and `-F query=@file`, never from `--input` or stdin, and no argument or variable is logged. On Windows the two process names are `-`. `setup-wrapper` and [`pinax report`](/report) remove files older than 14 days, and the lines of `errors.log` older than that.

A `gh issue view`, `issue list`, `pr view` or `pr list` call that reaches `gh` has an 11th column with one reason:

| Reason | The call reached `gh` because |
|---|---|
| `off` | `GITHUB_QUOTA_CACHE=off` |
| `tty` | the output goes to a terminal |
| `no-json` | it has no `--json` |
| `no-store:<owner>/<repo>` | the repository has no copy (a store that was never refreshed is none); [`pinax refresh --missing`](/commands#create-the-missing-copies) creates those asked for often |
| `field:<name>` | the first field that neither the copy nor the live read of the command serves ([pull request](#pull-request-read-live), [comments](#issue-comments-read-live)); when each field is served by one of the two but no single read answers the call, the first field the copy does not hold. A `pr list` is never read live, so its reason is the first field the copy does not hold |
| `flag:<name>` | this flag, or its value, is not supported, the first such one, and the call was not read live |
| `search:<names>` | that first flag is `--search` or `-S` of an `issue list` or `pr list`; the names say what was [searched by](#searches) |
| `missing` | the issue of an `issue view` is not in the copy |
| `missing:number`, `missing:branch`, `missing:current` | the pull request of a `pr view` is not in the copy; the call named a number (or `#<n>`), a branch, or nothing (the branch that is checked out). Neither the number nor the branch is logged |
| `detail` | the copy lacks a detail `gh` prints |
| `refresh:<owner>/<repo>` | the refresh of the copy failed; [`pinax report`](/report#reads-not-answered-from-the-mirror) names these repositories |
| `changed` | GitHub has other values of the issue than the copy ([old copy](#an-old-copy-one-read-of-the-issue)) |
| `read` | the read of the issue failed |
| `other` | anything else |

A field or flag name is logged only when it consists of letters, digits and `-`, else the reason is `field` or `flag`. A repository that failed to refresh is logged only when its names consist of letters, digits, `-`, `_` and `.`, else the reason is `refresh`, which is also what an older pinax wrote for every failed refresh. No value of a flag is logged, of a search only the names of its qualifiers (see [Searches](#searches)). Every other call but the following has 10 columns.

A `gh api` call with the method `GET` that reaches `gh`, or that is answered with an error of GitHub, has one reason in the 11th column too:

| Reason | The cache did not answer because |
|---|---|
| `off` | `GITHUB_QUOTA_CACHE=off` |
| `tty` | the output goes to a terminal |
| `flag:<name>` | the first flag off the list of the [cache](#cache), such as `flag:--template` |
| `route` | the route is [`rate_limit`](#the-rate-limit-is-not-cached), has a `{placeholder}`, is a full URL or is another one the cache does not take (none, or more than one) |
| `jq` | there is no `jq` on `PATH`, or the filter failed |
| `paged` | `--paginate` of an answer with a [further page](#cache) |
| `status:<code>` | GitHub answered the read with this status; a `4xx` or `5xx` is [passed on](#cache) and logged as `miss`, any other such answer runs `gh` |
| `other` | anything else, such as an `If-*` header without `-i` |

Except for [`rate_limit`](#the-rate-limit-is-not-cached), whose reason is always `route`, it is the first that applies, from the top: with `off` or a terminal the call is not looked at, and a flag comes before the route. The flag name is logged under the same rule, without its value, else the reason is `flag`. `gh api graphql`, a call with another method and a [conditional read](#conditional-reads-of-the-caller) have 10 columns.

A pinax before this column, and the report of the former `github-quota` wrapper, skip the lines with 11 columns. The report of pinax 0.22 and older counts a `gh api` line with a reason among the [reads the mirror did not answer](/report#reads-not-answered-from-the-mirror).

### Searches

The names of a `search:<names>` reason are those of the qualifiers of the search, in the order of their first use, each once, joined by `+`: `gh issue list --search 'label:bug -label:wontfix crash'` is `search:label+-label+text`.

- A word without a qualifier, a quoted phrase too, counts as `text`; a qualifier with `-` before it keeps the `-`.
- Only these names are logged: `is`, `state`, `label`, `milestone`, `assignee`, `author`, `no`, `sort`, `in`, `type`, `linked`, `created`, `updated`, `closed`, `involves`, `mentions`, `repo`, `org`, `user`, `project`, `reason`, `draft`, `review`, `head` and `base`. Any other qualifier counts as `other`. No value is logged.
- A quoted value with spaces, such as `label:"good first issue"`, belongs to its qualifier. An empty search is `search:`.
- Of a repeated `--search` the last counts, as for `gh`.

## Writes mark the mirror stale

When a call that writes issues or pull requests succeeds, the wrapper marks them in the local copy, so that the next refresh reads them again although the copy is young (a young copy [reads the marked numbers alone](/refresh#a-young-copy-with-marked-numbers), without comments):

- the writing `gh issue` subcommands: `create`, `edit`, `close`, `reopen`, `comment`, `delete`, `lock`, `unlock`, `pin`, `unpin`, `transfer` (also the destination repository), `develop` (not with `--list`) and `artifact create`, `edit` and `delete`
- `gh pr merge`: the pull request and the issues it closes, also those of another repository with a copy
- `gh pr create`: the pull request whose URL it prints
- `gh pr edit`, `close`, `reopen`, `ready` and `comment`: the pull request
- `gh api` with `POST`, `PATCH`, `PUT` or `DELETE` on a route below `repos/<owner>/<repo>/issues`; a `PATCH` of `issues/comments/<id>` marks the issue of the comment
- `gh api -X PUT` on `repos/<owner>/<repo>/pulls/<n>/merge`: as `gh pr merge`
- a GraphQL mutation through `gh api graphql`, from a field, a file or stdin

A `gh pr` call names its pull request by number, URL or branch, or means the branch that is checked out. A branch is looked up among the open pull requests of the copy before `gh` runs, and the issues a merge closes are those the copy knows at that time. An issue the copy does not list there is read when a later refresh finds it in the issue events.

A pull request merged by number or URL may be missing in the copy, for example right after `gh pr create`. Then its number is marked, and the refresh that reads it as merged also reads the issues of the same repository it closes.

A GraphQL mutation names its targets by ID, so it marks the whole repository: the one of the variables `owner` and `name` (or `repo`), else `GH_REPO` or the git remote, when it is on the host of the call. A GraphQL query marks nothing. A query or body that can only be read once, such as a process substitution, counts as a mutation.

A call whose targets the wrapper cannot name marks the whole repository, and the next refresh is a [full resync](/refresh#full-resync). For `gh api` that is also an edited comment the copy does not have and every deleted one. For `gh pr` it is a branch without exactly one open pull request in the copy or while a new pull request is still unread, `<owner>:<branch>`, a flag the wrapper does not know, and `gh pr create` that prints no URL (on a terminal or with `--web`). A repository without a local copy is left alone. A mark that fails does not change the call; it is noted in `gh-calls/errors.log`, and [`pinax report`](/report#writes-not-marked-stale) counts it.

## Exit code

`pinax gh` returns the exit code of `gh`. It returns 127 when there is no `gh` on `PATH` and 126 when `gh` cannot be run.
