---
title: Refresh and freshness
description: When pinax asks GitHub, what it costs and how fresh an answer is.
---

GitHub is the only source of truth; pinax never writes through its copy. There is no daemon or timer: the copy is refreshed on demand, when a command needs it.

## When a query refreshes

A query refreshes first when the last refresh is older than `--max-age` seconds (default 30). When GitHub asks for a longer pause with `X-Poll-Interval`, that one wins. A copy with [stale marks](/gh-wrapper#writes-mark-the-mirror-stale) is refreshed however young it is.

`pinax refresh` always asks GitHub. When the refresh of a query fails, the query answers nothing.

## What a refresh reads

The first refresh reads every issue, issue comment and milestone. Later ones ask four conditional REST requests (changed issues, issue events, changed comments and all milestones, one per 100), which cost no quota when all answer `304` (plus one per [blocker in another repository](#blockers-in-other-repositories)), and fetch only the changed issues with GraphQL. Comments of pull requests are not mirrored.

All issues and comments are read again once a day, or with `pinax refresh --full`. This removes deleted and transferred issues and deleted comments, and picks up renamed labels.

Every refresh reads the milestones, also one without issues. A renamed or deleted milestone is changed in the stored issues at once.

A failed refresh leaves the copy unchanged.

## Blockers in other repositories

A refresh also reads the state of each blocker that an open issue has in another repository, of the same or another owner, with one conditional REST request each (`GET /repos/{owner}/{repo}/issues/{number}`), and keeps it in the copy of the refreshed repository. An unchanged one answers `304` and costs no quota.

`ready`, `blocked` and `tree` use that state. When the local copy of the other repository has a newer one, that one wins. A blocker the token cannot read stays unknown and counts as open; the refresh does not fail for it. A spent rate limit fails the refresh.

## How fresh an answer is

Each query answers with `as_of`, the time of the last refresh of the oldest copy it read (`null`: never refreshed). This includes the copy of another repository that a link led into; a query does not refresh that one.

A read that decides a write, for example claiming an issue, should read GitHub live.

## Cost

Each refresh that asks GitHub appends its cost to `refresh/<UTC day>.tsv` in the [state directory](/configuration#where-the-data-is): time, `host/owner/repo`, REST calls, GraphQL points. [`pinax status`](/commands#refresh-and-status) shows the last one and [`pinax report`](/report) sums them per hour.
