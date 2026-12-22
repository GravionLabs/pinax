---
title: Report
description: Who uses the GitHub quota on one day.
---

```sh
pinax report [--day <YYYY-MM-DD>] [--json]   # default: today, UTC
```

The report reads two logs: the call log of the [gh wrapper](/gh-wrapper#log) and the cost log of the [refreshes](/refresh#cost) of the mirror. It asks GitHub nothing.

Per UTC hour it shows:

- the `gh` calls split into REST, GraphQL and other, and by cache result (`hit`, `miss`, `pass`, `mirror`, `revalidated`)
- the calls per working directory and agent; a call without an agent names the process that ran it, as `(grandparent > parent)` (`(parent)` when the grandparent is not known), and `--json` carries `parent` and `grandparent` on such rows
- the calls per command or route
- the polls: the same call from the same directory more than once, with the shortest gap between two

## Reads not answered from the mirror

Under the totals of the day, not of each hour, the report says why `gh issue view|list` and `gh pr view|list` calls were not answered from the mirror, and names the repositories that have no copy:

```text
not from the mirror: 104 calls: no-store 41, no-json 30, field:comments 21, tty 12
without a mirror: gravionlabs/partition 37, gravionlabs/ci 4 (pinax refresh --repo <owner/repo> creates one)
```

The reasons are those of the [call log](/gh-wrapper#log), ordered by number of calls, then by name. `no-store:<owner>/<repo>` counts as `no-store` in the first line and by repository in the second. A day without reasons has neither line. `--json` has the same as `not_mirrored`: `calls`, `reasons` (`reason`, `calls`) and `without_mirror` (`repo`, `calls`), with empty lists on such a day.

## Estimated quota

Under the calls of the day and of each hour the report adds two lines, also in `--json` as `calls.quota` and `calls.saved`:

```text
estimated quota: REST core 2, GraphQL points 4 (at least), search 1
saved: 3 calls (cache hit 2, mirror 1, revalidated 0)
```

The numbers come from the call log, not from GitHub, so they are estimates:

- **REST core**: a REST call with the cache result `miss`, `pass` or none costs 1, a `hit` or `revalidated` costs 0. Search calls are not in it.
- **GraphQL points**: 1 per GraphQL call, a floor. GitHub charges by the size of the query, and the log does not know it, so the real cost is higher or equal. A call served from the cache (`hit`) or the mirror costs 0.
- **search**: calls of `api search/…` and `gh search`, which GitHub counts against a separate limit; a `hit` or `revalidated` costs 0.
- **saved**: the calls that cost no quota: the cache `hit`s, the calls answered from the `mirror` and the `revalidated` ones, which [asked GitHub and got a `304`](/gh-wrapper#conditional-reads-of-the-caller).

The refreshes of the mirror are the exception: their REST calls and GraphQL points are the real cost, as the refresh logs them.

The refreshes of the mirror, with their REST calls and GraphQL points, are a row of their own and not part of the calls.

`--json` follows [`schema/report.schema.json`](https://github.com/GravionLabs/pinax/blob/main/schema/report.schema.json).

Each run removes the files of both logs that are older than 14 days.
