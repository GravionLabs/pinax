---
title: Refresh and freshness
description: When pinax asks GitHub, what it costs and how fresh an answer is.
---

GitHub is the only source of truth; pinax never writes through its copy. There is no daemon or timer: the copy is refreshed on demand, when a command needs it.

## When a query refreshes

A query refreshes first when the last refresh is older than `--max-age` seconds (default 30). When GitHub asks for a longer pause with `X-Poll-Interval`, that one wins. A copy with [stale marks](/gh-wrapper#writes-mark-the-mirror-stale) is refreshed however young it is: it reads the marked issues and pull requests, or everything when the whole repository is marked. A marked number the copy does not know is asked for as an issue and as a pull request.

### A young copy with marked numbers

When the marks are all that makes a refresh due (the copy is younger than `--max-age`, no full resync is due, and only numbers are marked), it reads the marked issues and pull requests with GraphQL and asks for [none of the lists](#what-a-refresh-reads), so that several writes of one agent do not pay for the lists each time. The issues a marked, merged pull request closes are read too, and the [blockers in other repositories](#blockers-in-other-repositories) of the issues it read.

A due [check for removed issues and comments](#the-daily-check) does not make it read the lists; the next refresh of the lists does that check.

Such a read does not move the time of the last refresh (`as_of` of a query stays), the watermarks, the `ETag`s or the last event, so the next refresh of the lists sees every change since the last one that asked them. Until then, what only the lists carry is as old as that refresh:

- **comments**, also one just written through the wrapper: `show`, `search` and the MCP tools do not have it yet. `gh issue view --comments` and `--json comments` read [comments live](/gh-wrapper#issue-comments-read-live) and have it,
- the other end of a changed link, such as the sub-issues of a new parent, the counts of a milestone, and a renamed, recolored or redescribed label,
- changes others made.

`pinax refresh` brings the copy up to date at once.

The [`gh` wrapper](/gh-wrapper) refreshes in the same way, with one exception: for `gh issue view` of an issue an old copy holds and has no stale mark for, it [reads that issue alone](/gh-wrapper#an-old-copy-one-read-of-the-issue) through its `ETag` cache. Such a read is not a refresh: the copy and its age stay as they are, and it is in the call log, not in the refresh log.

`pinax refresh` always asks GitHub, also during [the pause after an outage](#after-a-failed-connection), and fails when GitHub does.

When several processes need to refresh the same copy at once, one asks GitHub while the others wait for it, up to 60 seconds, and use its result (`pinax refresh` asks again after the wait).

## When GitHub cannot be reached

When the refresh of a query fails because of an outage, the query answers from the copy as of its last refresh and exits 0. An outage is:

- no connection to GitHub, also one that is not established after 5 seconds,
- a server error (HTTP 5xx),
- a spent quota (HTTP 403 or 429 for the rate limit, GraphQL `RATE_LIMITED`).

Such an answer is always marked. The JSON has `"stale": true` beside `as_of` (the field is left out otherwise), and stderr says why and how old the copy is; the text on stdout is the same as ever:

```text
pinax: answered from the copy of 2026-12-22T04:32:54Z (12 min old): <reason>
```

The copy, its age and its [stale marks](/gh-wrapper#writes-mark-the-mirror-stale) stay as they are, so a later query tries again: after a rate-limit answer once [the wait](#after-a-rate-limit-answer) is over, after a failed connection or a server error once [the pause](#after-a-failed-connection) is. A script that must not act on old data has to read `stale`: exit code 0 alone does not say that GitHub answered.

Every other failure exits 1 without an answer: no token, an unknown account, HTTP 401 or 404, [a renamed or transferred repository](#a-renamed-or-transferred-repository), a missing permission, a store or configuration that cannot be read, and a repository that was never refreshed. `pinax refresh` fails during an outage too, and the [`gh` wrapper](/gh-wrapper) runs the real `gh`.

## A renamed or transferred repository

GitHub answers the REST requests for the old name of a repository that was renamed or transferred with a redirect (HTTP 301). pinax does not follow it, so that the token goes to the API of its host only. The refresh fails, and so does a query that needs it:

```text
<url> answered 301 the repository was renamed or transferred to <new owner>/<new repo>
```

Query the repository under its new name, for example with `--repo <new owner>/<new repo>`; in a clone, point the remote at it with `git remote set-url origin <URL>`. The copy under the new name is read in full by its first refresh. The copy under the old name stays as it is, and [`pinax status`](/commands#refresh-and-status) shows the reason for it. [`pinax remove`](/commands#remove-a-copy) deletes it.

The new name is asked of GraphQL, which follows a rename, with one query of the host's own API. When it gives none, the message ends after `transferred`.

## After a failed connection

A refresh that could not reach the host, or got a server error (HTTP 5xx), pauses that host: for 30 seconds no refresh of any of its repositories sends a request. Each further failure in a row doubles the pause, up to 15 minutes, and a successful refresh ends it. Refreshes that fail at the same time count as one failure.

During the pause:

- a query of the command line and of the [MCP server](/mcp) answers from the copy with `"stale": true`, and stderr says until when no attempt is made (`outage: no attempt before <time>`), also for a repository that did not fail itself. A [query over an owner](/commands#across-repositories) refreshes up to 4 copies at once: those that already ask when one of them fails still ask, and one of them that GitHub then answers ends the pause,
- a first query without a copy fails and names the time,
- the [`gh` wrapper](/gh-wrapper) runs the real `gh` for a read that needs a refresh. The [read of one issue](/gh-wrapper#an-old-copy-one-read-of-the-issue) of an old copy is no refresh and stays as it is,
- `pinax refresh` (also `--full`, `--missing` and `--owner`), [`pinax init`](/commands) and the MCP tool `refresh` ignore the pause and ask GitHub.

No other failure starts a pause: no token, HTTP 401 or 404, a missing permission, or a [rate-limit answer](#after-a-rate-limit-answer), which names its own time. The pause is per host, whatever the token; another host is not held back. Where the record is: [Where the data is](/configuration#where-the-data-is).

## After a rate-limit answer

A refresh remembers the time GitHub named, per host and token, and no refresh of any repository of that host with that token sends a request before it. The refreshes of the other copies that a [query over an owner](/commands#across-repositories) has already started by then, up to 3, still send theirs. A rate-limit answer is:

- HTTP 429,
- HTTP 403 with `retry-after`, with `x-ratelimit-remaining: 0` or with a message that names the rate limit,
- a GraphQL `RATE_LIMITED` or `RATE_LIMIT`.

The time is that of `retry-after`, else that of `x-ratelimit-reset` when `x-ratelimit-remaining` is `0`; an answer that names neither means 60 seconds. When several parallel requests of one refresh are refused, the latest time counts, and the refresh sends no further request after the first refusal. A wait is at most one hour from the answer. A 403 without a sign of a rate limit starts no wait.

Until then:

- a query of the command line and of the [MCP server](/mcp) answers from the copy with `"stale": true`, and stderr names the time,
- `pinax refresh` (also `--full`, `--missing` and `--owner`) and a first query without a copy fail and name the time,
- the [`gh` wrapper](/gh-wrapper) runs the real `gh` for a read that needs a refresh. The [read of one issue](/gh-wrapper#an-old-copy-one-read-of-the-issue) of an old copy is no refresh and stays as it is,
- [`pinax status`](/commands#refresh-and-status) shows the time.

The first query after that time refreshes again, and a successful refresh removes the record. Another token of the host, and the same token on another host, are not held back. Where the record is: [Where the data is](/configuration#where-the-data-is).

## What a refresh reads

The first refresh reads every issue, issue comment, pull request, milestone and label. Later ones ask five conditional REST requests (changed issues, issue events, changed comments, all milestones and all labels of the repository, the last two one per 100), which cost no quota when all answer `304` (plus one per [blocker in another repository](#blockers-in-other-repositories)), and fetch only the changed issues and pull requests with GraphQL. The issue events and the changed issues come in pages of 30, the changed comments, the milestones and the labels in pages of 100. New events are read over further pages down to the last one seen; when 34 pages (1,020 events) do not reach it, a full resync runs instead.

The five lists are asked for at the same time; the further pages of one list follow each other. A [full resync](#full-resync) reads the issues, the pull requests and the comments at the same time, after the first page of the events. The GraphQL queries come after the lists: those for the changed issues and those for the changed pull requests run at the same time, and the issues closed by a merged pull request the copy did not have are read after both. A change on GitHub while they run may be missing from one of the answers; the next refresh reads it. When one request fails, the refresh waits for the others that are running, and its cost has all of them.

### When the watermark moves

The changed issues and the changed comments are asked for with `since=<watermark>`, and each list has a watermark of its own. It stays where it is while the list is one page (up to 30 changed issues, up to 100 changed comments), so that the next refresh asks the same URL with its `ETag` and pays nothing when nothing changed. An issue or pull request the list names again with the `updatedAt` of the copy is not fetched again, and a comment listed again replaces its copy. When GraphQL does not know a listed number yet, or answers with an older state than the list had, the `ETag` of the issue list is not kept, so that the next refresh gets the list again and reads it.

The watermark moves to the newest `updated_at` of the list when the answer has a second page, and every [full resync](#full-resync) sets it anew. The one of the changed issues, which also name the pull requests, is then the newest `updatedAt` of an issue when the read of the issues or that of the pull requests started, the older of the two.

### The token and the `ETag`s

The free check holds for the token that stored the `ETag`s. The copy keeps them by URL, whichever token got them, and GitHub does not confirm an `ETag` for another token. A refresh with another token than the one before therefore pays for every list once, and for the read of each [blocker in another repository](#blockers-in-other-repositories), although nothing changed. It stores its own `ETag`s, so the next refresh with the first token pays all of that once more.

The token of a refresh comes from the first of these, the order of [Accounts](/configuration#accounts): the account the caller names (`--account`), the token variable of the host (such as `GH_TOKEN`), the account of the configuration file, the active `gh` account. A refresh of the [`gh` wrapper](/gh-wrapper) has no named account and takes the rest of that order. So two tokens meet on one copy when, for example, one shell sets `GH_TOKEN` and another does not, or one caller names an account.

Measured on 2026-12-25 with gh 2.108.0 and two tokens of one machine for the same host, the one of `GH_TOKEN` and the one `gh` keeps, on `GET repos/cli/cli/labels?per_page=1`:

- the two bodies were identical and the two `ETag`s differed,
- the second token with the `ETag` of the first got `200`, and each token with its own `ETag` got `304`,
- the `Vary` header of the answer names `Authorization`.

Both were tokens of a user. A GitHub App installation token was not measured.

## Pull requests

GitHub lists pull requests among the changed issues and names them in the issue events. A refresh reads those with a GraphQL query of their own, one per 50 pull requests, whose points count in the cost like those of the issues: number, title, state (open, closed or merged), draft flag, head and base branch, author, review decision, URL, node id, the times of creation, update, close and merge, labels, and the issues it closes. A full resync reads all of them with one more query per 100.

Pull requests are kept apart from the issues: no issue query (`ready`, `list`, `show` and the others) answers one. Their comments, reviews, checks and files are not mirrored.

## Project Status

A refresh reads the Projects each issue is in, up to the field `Status` of each: the owner and number of the Project and the name of the option. Other fields are not mirrored, and pinax writes none. [`show` and `list`](/commands) print the Status and `list --status <name>` filters by it; `ready` and `blocked` ignore it.

The token needs the scope `read:project`, which the default `gh auth login` token does not have; add it with `gh auth refresh -s read:project`. Without it the refresh still succeeds, the Status stays unknown, `pinax status` says so once in its text and sets `project_scope_missing` in its JSON. Turn the reading off with [`project-status = false`](/configuration#configuration-file).

A change of a Status does not change the `updatedAt` of the issue; a refresh learns of it from the issue events. After the scope is added, the Status of unchanged issues fills in with the next [full resync](#full-resync), which can take 7 days; `pinax refresh --full` runs it at once.

## Deleted and transferred issues

A deleted or transferred issue leaves the copy with the first refresh that asks for its number: after `gh issue delete` or `gh issue transfer` through the [wrapper](/gh-wrapper#writes-mark-the-mirror-stale), which mark it, or when an issue event or the list of the changed issues names it. Otherwise the [daily check](#the-daily-check) finds it. The same holds for a pull request the copy has.

GraphQL does not know such a number, and neither does it know a new one for a moment. So for a number the copy holds, the refresh asks `GET /repos/{owner}/{repo}/issues/{number}`: `410` (deleted) and `301` (transferred) remove it, with its comments, its links and its entry in the search index. The issues that were linked to it are read again. Every other answer keeps it, or fails the refresh as for any request. `404` keeps it too: GitHub answers that for a number it does not know, and also for an issue that was moved to, or deleted from, a repository the token cannot read.

One that answered `404` leaves with the next [full resync](#full-resync).

### The daily check

24 hours after the last check or full resync, the next refresh of the lists also lists the numbers of all issues and pull requests and the number of comments of each issue, with one GraphQL query per 100 issues and 100 pull requests (1 point each). A number the copy held before and GitHub does not list is asked for over REST as above, and removed only when the answer is `410` or `301`; one that still answers is kept.

When GitHub counts more or fewer comments of an issue than the copy has, all comments of that issue are read again, with one REST request per 100 (`GET /repos/{owner}/{repo}/issues/{number}/comments`), and replace those of the copy. So a deleted comment is gone after the check, also from the search. An issue with the same number of comments is not read again.

The check runs also while [the quota is low](#the-quota-reserve).

When a page of the listing fails or lacks anything, or a read of comments fails, the refresh fails like for any other request: nothing is removed, and the next refresh checks again. The time of the last check is in the file `last-check` beside `store.db`.

## Full resync

All issues, comments and pull requests are read again, [at the same time](#what-a-refresh-reads), every 7 days (later while [the quota is low](#the-quota-reserve)), with `pinax refresh --full`, or when a [write of the wrapper](/gh-wrapper#writes-mark-the-mirror-stale) marked the whole repository. This removes deleted and transferred issues and pull requests (those [an earlier refresh did not remove](#deleted-and-transferred-issues)) and deleted comments (those the [daily check](#the-daily-check) did not find yet). It also reads the repository itself: its names, URL, owner and default branch. A default branch the token cannot read stays unknown; the refresh does not fail for it. A store of an older pinax gets a full resync with its next refresh when the new version keeps more.

Every refresh reads the milestones, also one without issues. A renamed or deleted milestone is changed in the stored issues at once.

Every refresh that asks for the lists also reads the labels of the repository. A renamed, recolored or redescribed label, which changes no issue on GitHub and writes no event, is changed in the stored issues and pull requests at once; it is matched by its id. A label the copy has without an id stays as it is until its issue is read again.

A failed refresh leaves the copy unchanged.

### The quota reserve

A full resync is the most expensive refresh. When it is due only because 7 days have passed, the refresh first asks `GET /rate_limit`, which GitHub does not count against the quota and which is not in the cost. No other refresh asks it. When less than 20 % of the limit of `core` or of `graphql` remains, the refresh is incremental and the full resync stays due: it runs with the first refresh after both are at 20 % or more again. A full resync more than 9 days after the last one runs whatever is left. There is no setting for either value.

Until it runs, the copy lacks [what only a full resync finds](#how-long-a-change-can-stay-unseen). [`pinax status`](/commands#refresh-and-status) says that a full resync is deferred when the last refresh is more than 7 days after the last full resync.

The full resync does not wait for the first refresh of a copy, the one a new version of pinax forces, a full read because the issue events no longer reach the last one seen, `pinax refresh --full` or a whole-repository stale mark. Nor does it wait when the answer has no such values, as on a host without rate limits, which answers `404`.

## What a failed refresh leaves

The issues, comments, watermarks and stale marks stay as they are. Beside `store.db`, the file `last-failure.json` gets the time and the reason, readable by its owner only; [`pinax status`](/commands#refresh-and-status) shows both. The reason is one line of at most 500 characters, without the token and without the parameters of a URL. A successful refresh removes the file.

Nothing is recorded:

- when the refresh sent no request: during [a rate-limit wait](#after-a-rate-limit-answer) or [the pause after an outage](#after-a-failed-connection), without a token or with a configuration that cannot be read,
- when the first refresh of a repository fails, which leaves no file and no directory.

A file that cannot be written changes neither the error nor the exit code of the refresh. A program that embeds an older pinax refreshes without removing the file, so a failure older than the last refresh can still show.

## Blockers in other repositories

A refresh also reads the state of each blocker that an open issue has in another repository, of the same or another owner, with one conditional REST request each (`GET /repos/{owner}/{repo}/issues/{number}`), up to 4 at the same time, and keeps it in the copy of the refreshed repository. An unchanged one answers `304` and costs no quota.

`ready`, `blocked` and `tree` use that state. When the local copy of the other repository has a newer one, that one wins. A blocker the token cannot read stays unknown and counts as open; the refresh does not fail for it. A spent rate limit fails the refresh. After a failed request no further blocker is asked for.

## How fresh an answer is

Each query answers with `as_of`, the time of the last refresh of the oldest copy it read (`null`: never refreshed). This includes the copy of another repository that a link led into; a query does not refresh that one.

A read that decides a write, for example claiming an issue, should read GitHub live.

### How long a change can stay unseen

Nothing runs without a reader, so each time below is that of the first refresh after it. "Next refresh" means one that [reads the lists](#what-a-refresh-reads).

| Change on GitHub | Seen by | Stays in the copy at most |
| --- | --- | --- |
| New or edited issue, pull request or comment | next refresh | `max-age` (30 seconds) |
| Changed parent, sub-issue, blocker or Project Status | next refresh, from the issue events | `max-age` |
| Renamed, changed or deleted milestone; renamed, recolored or redescribed label | next refresh | `max-age` |
| Deleted or transferred issue or pull request | next refresh when something [asks for its number](#deleted-and-transferred-issues), else the [daily check](#the-daily-check) | 24 hours |
| Deleted or transferred issue that answers `404` | [full resync](#full-resync) | 7 days |
| Deleted comment | [daily check](#the-daily-check) | 24 hours |
| A change whose issue event was missed | full resync | 7 days |
| Project Status of unchanged issues after the scope was added | full resync | 7 days |
| Renamed user, repository data such as the default branch | full resync | 7 days |

The 7 days are up to 9 while [the quota is low](#the-quota-reserve). `pinax refresh --full` brings all of it at once.

## Cost

Each refresh that asks GitHub appends its cost to `refresh/<UTC day>.tsv` in the [state directory](/configuration#where-the-data-is): time, `host/owner/repo`, REST calls, GraphQL points, the REST calls answered with `304`, which GitHub does not charge, the charged requests by kind, the [counts of GitHub](#what-github-counted) and [why the refresh ran](#why-a-refresh-ran). [`pinax status`](/commands#refresh-and-status) shows the last one and [`pinax report`](/report) sums them per hour.

The sixth column has `<kind>:<count>` for each kind with a charged request, joined by `,`, in this order, and `-` when none was charged:

| Kind | Requests |
| --- | --- |
| `issues` | the list of the issues, and one issue per confirmation of a [deleted or transferred](#deleted-and-transferred-issues) one |
| `events` | `issues/events` |
| `comments` | `issues/comments`, and the comments of one issue in the [daily check](#the-daily-check) |
| `milestones` | the milestones |
| `labels` | the labels of the repository |
| `blockers` | one issue of another repository per [blocker](#blockers-in-other-repositories) |

```text
2026-12-25T07:00:00Z	github.com/o/r	5	2	3	issues:1,blockers:1
```

The kind is the route of the request, in an incremental refresh and in a full resync alike, and a further page of a list counts for its list. The counts add up to the REST calls minus those answered with `304`; a request that got no answer counts as charged, as it is among the REST calls. `GET /rate_limit` and the GraphQL queries are in none.

### What GitHub counted

Behind those columns come the counts GitHub stated with its answers, nine columns: the kind of the token, as the [call log](/gh-wrapper#log) names it (`login`, `login-env` or `app`; never the token), then limit, used, remaining and reset time of the REST resource `core`, then the same four of the GraphQL resource. The four of a resource are empty when no answer of the refresh stated them.

```text
2026-12-25T07:00:00Z	github.com/o/r	5	2	3	issues:1,blockers:1	login-env	5000	345	4655	2026-12-25T07:40:00Z	5000	64	4936	2026-12-25T07:52:00Z	max-age
```

The counts come from the `x-ratelimit-*` headers of the answers, so no request is sent for them. Of the answers of one refresh, the one with the latest window and the most used counts. A count holds for one token until its reset time and includes everything that used the token, also other machines and programs.

### Why a refresh ran

The 16th and last column names what made the refresh run:

| Trigger | The refresh ran because |
| --- | --- |
| `max-age` | the copy was older than [`max-age`](#when-a-query-refreshes) |
| `marked` | entries were [marked stale](/gh-wrapper#writes-mark-the-mirror-stale) |
| `forced` | the caller asked GitHub whatever the age, as `pinax refresh` does |
| `full:first-sync` | the copy had no [full resync](#full-resync) yet: a new one, or one a new version of pinax reads again |
| `full:due` | the last full resync was too old |
| `full:all-marked` | the whole repository was marked stale |
| `full:incomplete-events` | the issue events no longer reached the last one seen |
| `full:requested` | `pinax refresh --full` |

With several causes, a full resync wins over `forced`, `forced` over `marked` and `marked` over `max-age`. A full resync that [waits for quota](#the-quota-reserve) does not count. Of the causes of a full resync, `full:first-sync` wins over `full:requested`, that over `full:all-marked` and that over `full:due`. A refresh that fails has the trigger it had reached.

[`pinax report`](/report) of an older pinax skips a line with this column (0.23 and older also one with the counts of GitHub, 0.22 and older also one with the charged requests), so its sums miss the refreshes of a newer pinax on the same machine.
