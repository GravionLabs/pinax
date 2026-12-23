---
title: Refresh and freshness
description: When pinax asks GitHub, what it costs and how fresh an answer is.
---

GitHub is the only source of truth; pinax never writes through its copy. There is no daemon or timer: the copy is refreshed on demand, when a command needs it.

## When a query refreshes

A query refreshes first when the last refresh is older than `--max-age` seconds (default 30). When GitHub asks for a longer pause with `X-Poll-Interval`, that one wins. A copy with [stale marks](/gh-wrapper#writes-mark-the-mirror-stale) is refreshed however young it is: it reads the marked issues and pull requests, or everything when the whole repository is marked. A marked number the copy does not know is asked for as an issue and as a pull request.

`pinax refresh` always asks GitHub, and fails when GitHub cannot answer.

## When GitHub cannot answer

A query answers from the copy as it is when its refresh fails with an outage and the copy was refreshed before:

- GitHub cannot be reached, which includes a name lookup or a connection that takes more than 5 seconds;
- GitHub answers with a server error (5xx);
- the quota is spent (403 or 429 for a rate limit, or `RATE_LIMITED` of GraphQL).

The exit code is 0. The JSON has `"stale": true` beside `as_of`, and stderr says why and how old the answer is:

```text
pinax: answered from the copy of 2026-12-22T04:32:54Z (12 min old): https://api.github.com/graphql answered 429 API rate limit exceeded
```

A caller that needs current data has to check `stale`: the exit code does not tell. There is no limit on the age of such an answer. The copy, its age and its stale marks stay as they were, so the next query asks GitHub again.

Every other failure answers nothing and exits 1: no token, an unknown account, a refused token (401), a missing permission (403), a missing repository (404), a store or configuration that cannot be read, and a repository that was never refreshed. The [`gh` wrapper](/gh-wrapper) never answers this way: it runs the real `gh`.

## Concurrent refreshes

When several processes need to refresh the same copy at once, one asks GitHub while the others wait for it, up to 60 seconds, and use its result (`pinax refresh` asks again after the wait).

## What a refresh reads

The first refresh reads every issue, issue comment, pull request and milestone. Later ones ask four conditional REST requests (changed issues, issue events, changed comments and all milestones, one per 100), which cost no quota when all answer `304` (plus one per [blocker in another repository](#blockers-in-other-repositories)), and fetch only the changed issues and pull requests with GraphQL.

## Pull requests

GitHub lists pull requests among the changed issues and names them in the issue events. A refresh reads those with a GraphQL query of their own, one per 50 pull requests, whose points count in the cost like those of the issues: number, title, state (open, closed or merged), draft flag, head and base branch, author, review decision, URL, node id, the times of creation, update, close and merge, labels, and the issues it closes. A full resync reads all of them with one more query per 100.

Pull requests are kept apart from the issues: no issue query (`ready`, `list`, `show` and the others) answers one. Their comments, reviews, checks and files are not mirrored.

## Project Status

A refresh reads the Projects each issue is in, up to the field `Status` of each: the owner and number of the Project and the name of the option. Other fields are not mirrored, and pinax writes none. [`show` and `list`](/commands) print the Status and `list --status <name>` filters by it; `ready` and `blocked` ignore it.

The token needs the scope `read:project`, which the default `gh auth login` token does not have; add it with `gh auth refresh -s read:project`. Without it the refresh still succeeds, the Status stays unknown, `pinax status` says so once in its text and sets `project_scope_missing` in its JSON. Turn the reading off with [`project-status = false`](/configuration#configuration-file).

A change of a Status does not change the `updatedAt` of the issue; a refresh learns of it from the issue events. After the scope is added, the Status of unchanged issues fills in with the next full resync (`pinax refresh --full`).

## Full resync

All issues, comments and pull requests are read again once a day, with `pinax refresh --full`, or when a [write of the wrapper](/gh-wrapper#writes-mark-the-mirror-stale) marked the whole repository. This removes deleted and transferred issues, deleted comments and pull requests, and picks up renamed labels. It also reads the repository itself: its names, URL, owner and default branch. A default branch the token cannot read stays unknown; the refresh does not fail for it. A store of an older pinax gets a full resync with its next refresh when the new version keeps more.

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
