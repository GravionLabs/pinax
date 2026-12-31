---
title: Report
description: Who uses the GitHub quota on one day.
---

```sh
pinax report [--day <YYYY-MM-DD>] [--json]   # default: today, UTC
```

The report reads three logs: the call log of the [gh wrapper](/gh-wrapper#log), the cost log of the [refreshes](/refresh#cost) of the mirror and the [query log](#the-query-log), and the [`errors.log`](#writes-not-marked-stale) of the wrapper. It asks GitHub nothing.

Per UTC hour it shows:

- the `gh` calls split into REST, GraphQL and other, and by cache result (`hit`, `miss`, `pass`, `mirror`, `revalidated`)
- the calls per working directory and agent; a call without an agent names the process that ran it, as `(grandparent > parent)` (`(parent)` when the grandparent is not known), and `--json` carries `parent` and `grandparent` on such rows
- the calls per command or route
- the polls: the same call from the same directory more than once, with the shortest gap between two

## What the mirror answered

Under the calls of the day and of each hour, one line sets all answers of the mirror against the cost of its refreshes:

```text
mirror: 212 answers (gh 69, cli 120, mcp 23) for REST calls 576 (502 free), GraphQL points 1163
```

`gh` are the calls the wrapper answered from the mirror (cache result `mirror`; a view [confirmed by a read of its issue](/gh-wrapper#an-old-copy-one-read-of-the-issue) is a `hit` or `miss` and not among them), `cli` the queries of the command line and `mcp` the tool calls of the MCP server. An hour or day with neither an answer nor a refresh has no such line. `--json` has the counts as `answers` (`gh`, `cli`, `mcp`, `total`).

### Per repository

Under that line of the day, the report shows for each repository what its refreshes cost and how many queries its copy answered, ordered by name:

```text
by repository:
  github.com/gravionlabs/ci: 0 refreshes, charged REST requests 0, GraphQL points 0; 4 answers (gh 4, cli 0, mcp 0)
  github.com/gravionlabs/pinax: 3 refreshes, charged REST requests 74, GraphQL points 1163; 208 answers (gh 65, cli 120, mcp 23)
  repository unknown: 2 answers (gh 2)
```

The charged REST requests are those not answered with `304`; for a refresh an older pinax logged, which did not count these, all of its requests. A repository has a line when it had a refresh or an answer on the day, and a day with neither has no block. `repository unknown` are the `gh` answers of the call log that the query log names no repository for, as those of an older pinax. `--json` has the same as `repositories`: `repo` (`<host>/<owner>/<repo>`, `null` when unknown), `refreshes`, `rest_charged`, `graphql_points` and `answers` (`gh`, `cli`, `mcp`, `total`).

### Per trigger

Under the repositories, again only for the whole day, the report shows why the refreshes ran and what each reason cost:

```text
by trigger:
  max-age: 2 refreshes, charged REST requests 3, GraphQL points 5
  full:due: 1 refresh, charged REST requests 71, GraphQL points 1158
  trigger unknown: 4 refreshes, charged REST requests 12, GraphQL points 0
```

The triggers are those of the [cost log](/refresh#why-a-refresh-ran), in the order of its table. `trigger unknown` are the refreshes an older pinax logged, and those with a trigger this pinax does not know; it comes last. A day without a refresh has no such block. `--json` has the same as `triggers`: `trigger` (`null` when unknown), `refreshes`, `rest_charged` and `graphql_points`.

### The query log

The query log is `query/<UTC day>.tsv` in the [state directory](/configuration#where-the-data-is). Each `list`, `ready`, `blocked`, `show`, `tree`, `graph`, `milestone`, `search`, `pr` and `prs` of the command line, and each call of the MCP tool of the same name, that gets an answer appends one line: time, `host/owner/repo`, `cli` or `mcp`, name of the query. With `--owner`, each repository that answered has its line. A call the wrapper answered from the mirror appends such a line too, with `gh` and the command (`issue view`), for the repository that answered, however it was named (git remote, `-R`, `--repo` or `GH_REPO`). No argument, title or search text is logged, and a log that cannot be written never fails a query. Programs that embed the library are not counted.

## Reads not answered from the mirror

Under the totals of the day, not of each hour, the report says why `gh issue view|list` and `gh pr view|list` calls were not answered from the mirror, and names the repositories whose refresh failed and those that have no copy:

```text
not from the mirror: 107 calls: no-store 41, no-json 30, field:comments 21, tty 12, refresh 3
failed refresh: gravionlabs/pinax 3
without a mirror: gravionlabs/partition 37, gravionlabs/ci 4 (pinax refresh --repo <owner/repo> creates one, pinax refresh --missing those with 5 calls or more)
```

The reasons are those of the [call log](/gh-wrapper#log), ordered by number of calls, then by name. `no-store:<owner>/<repo>` counts as `no-store` in the first line and by repository in the `without a mirror` line; `refresh:<owner>/<repo>` counts as `refresh` and by repository in the `failed refresh` line, most calls first. A [`search:<names>`](/gh-wrapper#searches) reason is counted like any other, one for each combination of names. A day without such calls has no such line. A call an older pinax logged with the plain reason `refresh` is counted, but names no repository. [`pinax refresh --missing`](/commands#create-the-missing-copies) creates the copies of the repositories with 5 calls or more. A day without reasons has none of these lines. `--json` has the same as `not_mirrored`: `calls`, `reasons` (`reason`, `calls`), `without_mirror` and `failed_refresh` (`repo`, `calls`), with empty lists on such a day.

## Reads not answered from the cache

In a line of its own under those, again only for the whole day, the report says why `gh api` GETs were not answered from the [`ETag` cache](/gh-wrapper#cache), including the [errors of GitHub](/gh-wrapper#cache) the wrapper passed on (`status:<code>`):

```text
not from the cache: 1012 calls: paged 954, status:404 31, jq 20, off 7
```

The reasons are those of the [call log](/gh-wrapper#log), the most frequent first, then by name. A reason on an `api` line counts here, any other for the mirror. A `gh api` GET an older pinax logged without a reason counts for neither. A day without such reasons has no such line. `--json` has the same as `not_cached`: `calls` and `reasons` (`reason`, `calls`), with an empty list on such a day.

## Writes not marked stale

After a write through the wrapper, the written issues are [marked stale](/gh-wrapper#writes-mark-the-mirror-stale) so that the next refresh reads them again. When that fails, the copy answers with the state before the write until it is older than `max-age`. The wrapper notes each failure in `gh-calls/errors.log`, and under those lines of the day the report counts them by repository and reason, the most frequent first:

```text
not marked stale: 43 writes
    42  github.com/GravionLabs/pinax: the store has schema version 10, this pinax supports up to version 7; update pinax
     1  no repository for a gh call
```

A `gh` call that writes to several repositories counts once for each that failed. A failure without a named repository has its reason only. A day without such a failure has no such lines. `--json` has the same as `not_marked`: `writes` and `groups` (`repo`, `null` without a named repository, `reason`, `writes`), with an empty list on such a day.

## Estimated quota

Under the calls of the day and of each hour the report adds two lines, also in `--json` as `calls.quota` and `calls.saved`:

```text
estimated quota: REST core 2, GraphQL points 4 (at least), search 1
saved: 3 calls (cache hit 2, mirror 1, revalidated 0)
```

### What GitHub counted

Under the estimate of the day, one line per kind of token and resource shows what GitHub itself counted, for the fullest window of the day:

```text
estimated quota: REST core 970, GraphQL points 754 (at least), search 0
counted by GitHub: core 4926 of 5000 used (token login-env, reset 2026-12-25T07:40:00Z)
counted by GitHub: graphql 871 of 5000 used (token login-env, reset 2026-12-25T07:52:00Z)
```

The two answer different questions. The estimate adds up the calls of this machine's call log, one per call and over the whole day or hour. GitHub's count is that of one token in one window of an hour, and includes what the report cannot see: other machines, programs that do not go through the `gh` wrapper, workflows, and calls that send more than one request. A count far above the estimate means that most of the quota went elsewhere.

The counts are those the [refreshes](/refresh#what-github-counted) of this machine saw, so a day without a refresh has no such line, and a window that filled up after the last refresh shows less than it reached. `--json` has every window of the day as `windows`: `token`, `resource`, `reset`, `used` (the highest seen) and `limit`.

### How the estimate counts

The numbers of the estimate come from the call log, not from GitHub:

- **REST core**: a REST call with the cache result `miss`, `pass` or none costs 1, a `hit` or `revalidated` costs 0. A `pr view` or `issue view` with `miss` was read live ([pull request](/gh-wrapper#pull-request-read-live), [comments](/gh-wrapper#issue-comments-read-live), [one issue of an old copy](/gh-wrapper#an-old-copy-one-read-of-the-issue)) and costs 1 here. Search calls are not in it, and neither is `api rate_limit`, which GitHub does not charge.
- **GraphQL points**: 1 per GraphQL call that is not a `miss`, a floor. GitHub charges by the size of the query, and the log does not know it, so the real cost is higher or equal. A call served from the cache (`hit`) or the mirror costs 0.
- **search**: calls of `api search/…` and `gh search`, which GitHub counts against a separate limit; a `hit` or `revalidated` costs 0.
- **saved**: the calls that cost no quota thanks to the cache or the mirror (`api rate_limit` is never in it): the cache `hit`s, the calls answered from the `mirror` and the `revalidated` ones, which [asked GitHub and got a `304`](/gh-wrapper#conditional-reads-of-the-caller).

The refreshes of the mirror are the exception: their numbers are those the refresh logs, not estimates. Of their REST calls, GitHub charges only those not answered with `304`, which the report shows as free:

```text
mirror refreshes: 3, REST calls 15 (12 free), GraphQL points 9
charged REST requests: issues 1, events 1, comments 0, milestones 0, labels 0, blockers 1; unknown for 1 refresh
```

A refresh logged by an older pinax has no count of free requests, so they count as 0. `--json` has the free requests as `mirror.rest_not_modified`.

The second line sums the [charged requests by kind](/refresh#cost) of the day; the text has it for the day only. A refresh logged by an older pinax does not say them: the line names how many such refreshes there were (`unknown for <n> refreshes`), and their requests are in no kind. `--json` has the sums as `mirror.charged` (`issues`, `events`, `comments`, `milestones`, `labels`, `blockers`) and that number as `mirror.charged_unknown`, both also for each hour. A line of the refresh log whose last column cannot be read is left out like any other broken line.

The refreshes of the mirror, with their REST calls and GraphQL points, are a row of their own and not part of the calls.

`--json` follows [`schema/report.schema.json`](https://github.com/GravionLabs/pinax/blob/main/schema/report.schema.json).

Each run removes the files of the three logs that are older than 14 days. `errors.log` stays one file; each run removes its lines that are older than 14 days, by the time at their start.
