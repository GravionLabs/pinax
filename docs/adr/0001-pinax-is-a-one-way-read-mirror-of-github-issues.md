# ADR 0001: pinax is a one-way read mirror of GitHub issues

- Status: Accepted; amended 2026-12-31 (implemented but for deleted comments): see [Amendment: daily check and weekly full resync](#amendment-2026-12-31-daily-check-and-weekly-full-resync)
- Date: 2026-12-20
- Issues: #3, #270

## Context

Coding agents ask GitHub the same questions again and again: which issues are ready, what blocks what, what belongs to a milestone. Each question costs API quota. A local copy answers most of them for free, but only if it is clear which side is right, how the copy learns about changes, and when it must not be used.

pinax runs next to short-lived agent sessions, often several checkouts and worktrees of one repository at once, on macOS, Linux and Windows. [poimen](https://github.com/GravionLabs/poimen) embeds it.

## Decision

### Source of truth

GitHub is the only source of truth. pinax never writes through its copy; every write goes to GitHub.

### Change detection by pull

A refresh does this:

1. Ask `GET /repos/{owner}/{repo}/issues?state=all&since=<watermark>` and `GET /repos/{owner}/{repo}/issues/events` with their stored ETags. A `304` costs no quota. pinax respects `X-Poll-Interval` when GitHub sends it; these two endpoints did not send it on 2026-12-20.
2. Read all changed issues (those listed and those named by new events) with one GraphQL query.
3. Ask `GET /repos/{owner}/{repo}/issues/comments?since=<comment watermark>` with its stored ETag and store what it lists. Comments of pull requests are left out.

A full resync runs once a day, or on `--full`, reads all issues and all comments, and so catches deletions, transfers and every change that these requests do not report. When only its age makes it due, it waits while less than 20 % of the quota is left, for 72 hours after the last one at most (#180).

pinax uses no webhooks: they need a reachable endpoint or a running process.

### Refresh on demand only

A read checks GitHub when the last check is older than N = 30 s (configurable); otherwise it answers from the copy. Without a reader nothing happens: nothing is scheduled and there is no daemon. The daily full resync therefore runs with the first read after it is due.

A write through the `gh` wrapper (`gh issue create|edit|close|reopen`, `gh pr merge`, `gh api -X POST|PATCH|DELETE` on an issue route) marks the written issues stale in the store, or the whole repository when the call does not name them. The next read checks GitHub although the copy is younger than N, and reads the marked issues again; a marked repository gets a full resync.

A read that decides a write (a claim, a milestone assignment, a ready mark) reads GitHub live, not the copy.

### Implementation

- pinax is written in Rust, so poimen can embed it as a library.
- The store is SQLite, through `rusqlite` with the bundled build.
- There is one store per repository, shared by all checkouts and worktrees, never inside `.git/`:
  - macOS and Linux: `${XDG_STATE_HOME:-~/.local/state}/pinax/<host>/<owner>/<repo>`
  - Windows: `%LOCALAPPDATA%\pinax\<host>\<owner>\<repo>`
- The store key and the sync take a host. Only github.com is tested in v1.
- macOS, Linux and Windows are supported from the start.
- Project fields (Project #17 Status) are not mirrored in v1. [ADR 0002](0002-mirror-the-project-status.md) decides how they are mirrored.

## Consequences

- Reads are cheap and can be up to 30 s old. A caller that cannot accept that reads live.
- There is nothing to install, keep running or expose to the network.
- A change that only shows in events must be picked up from `issues/events`: the `since=` list alone misses sub-issue and blocked-by changes.
- Renaming a label or a milestone shows in neither request, so a refresh also reads the lists of both (see Open points).
- Deletions and transfers of comments stay visible in the copy until the next full resync, and so do those of issues whose number no refresh asks for. A number a refresh asks for, that the copy holds and GraphQL does not know, is confirmed with `GET /repos/{owner}/{repo}/issues/{number}`; `410` and `301` remove it (#243).
- The store holds the comment text of private repositories; its files are readable by their owner only.
- Several processes share one store, so the store must handle concurrent access.
- GitHub Enterprise Server may work, but nothing promises it in v1.

## Amendment 2026-12-31: daily check and weekly full resync

- Status: decided on 2026-12-31 by the owner (option C of #270); **implemented** by #324, except that the daily check does not find deleted comments yet: it lists the numbers alone, and deleted comments stay until the next full read. Where the text above names a full resync once a day or a wait of 72 hours (#180), this amendment holds.
- Scope: this amends the full resync in "Change detection by pull" and "Refresh on demand only", and the Consequences that name the daily full resync. It does not change the rest of the decision.

### Decision

A refresh runs two kinds of read:

1. **Daily check (every 24 hours):** a cheap pass that lists the numbers, `updatedAt` and comment counts of all issues and pull requests of the repository, and removes from the copy what GitHub no longer lists. It catches:
   - deleted issues and pull requests;
   - transferred issues and pull requests;
   - deleted comments, by a comment count that is lower than the stored one.
2. **Full read (every 7 days):** the full resync as it is today, which reads all issues, pull requests and comments. It is the repair for what the daily check and the change reads cannot see. It waits for:
   - missed events;
   - the Project Status after the Project scope was added (see [ADR 0002](0002-mirror-the-project-status.md));
   - renamed users;
   - repository data.

A due full read waits while less than 20 % of the quota is left, for 9 days after the last one at most (replacing the 72 hours of #180).

### Cost measured

One GraphQL point reads 100 issues and 100 pull requests, comment counts included. The daily check uses this read.

### Intervals

- Daily check: every 24 hours.
- Full read: every 7 days.
- Waiting for quota: no longer than 9 days after the last full read.

A deleted or transferred item stays in the copy for at most 24 hours, unless GitHub answers `404` for it: that one is kept until the next full read. A missed event or a renamed user stays until the next full read, at most 7 days (9 days while the quota is low).

## Alternatives

- **Webhooks:** fresher, but need a reachable endpoint or a running process.
- **A daemon that polls:** fresher for the first read, but spends effort with no reader and is one more thing to run on three platforms.
- **Write-through or two-way sync:** needs conflict handling and gives the copy a say in what is true.
- **A store in the checkout's `.git/`:** every clone would sync on its own.

## Spike: which changes bump `updatedAt`

Measured on 2026-12-20 in `GravionLabs/delivery-sandbox` with two test issues, A (#72) and B (#73). Both were closed afterwards; the temporary label, milestone and Project were deleted. The Project rows use a temporary Project, not Project #17.

`updatedAt` was read before each change and 8 s after it. "Events" lists the new entries of `GET /repos/{owner}/{repo}/issues/events`.

| Change | Bumps `updatedAt` | Events |
| --- | --- | --- |
| Nothing (control) | no | none |
| Title edited (control) | yes | `renamed` |
| Comment added, edited, deleted | yes | none |
| Label added | yes | `labeled` |
| Label removed | yes | `unlabeled` |
| Label deleted from the repository while on the issue | yes | `unlabeled` |
| Label renamed in the repository | **no** | **none** |
| Assignee added, removed | yes | `assigned`, `unassigned` |
| Milestone set | yes | `milestoned` |
| Milestone removed | yes | `demilestoned` |
| Milestone renamed | **no** | **none** |
| Sub-issue added (parent and child) | **no** | `sub_issue_added` on the parent, `parent_issue_added` on the child |
| Sub-issue removed (parent and child) | **no** | `sub_issue_removed`, `parent_issue_removed` |
| Blocked-by added (both issues) | **no** | `blocked_by_added`, `blocking_added` |
| Blocked-by removed (both issues) | **no** | `blocked_by_removed`, `blocking_removed` |
| Added to a Project | **no** | `added_to_project_v2`, `project_v2_item_status_changed` |
| Project field (Status) changed | **no** | `project_v2_item_status_changed` |
| Removed from the Project | **no** | `removed_from_project_v2` |
| Blocker or child B closed, reopened: on B | yes | `closed`, `reopened` |
| Blocker or child B closed, reopened: on A, which it blocks and is a child of | **no** | none on A |

Only the Status field of a Project was measured. Sub-issues and dependencies across repositories, deletions and transfers were not measured.

Conditional requests on the same day: with `If-None-Match`, both endpoints answered `304` three times in a row, `X-RateLimit-Used` did not move, and neither response had `X-Poll-Interval`.

### Commands

`R=repos/GravionLabs/delivery-sandbox`; `$A`, `$B` are issue numbers, `$B_ID` is B's database id (`id` of the REST issue), `$M` a milestone number.

```sh
# read updatedAt (before and after each change)
gh api graphql -f query='query { repository(owner: "GravionLabs", name: "delivery-sandbox") {
  a: issue(number: 72) { updatedAt } b: issue(number: 73) { updatedAt } } }'
# read events
gh api "$R/issues/events?per_page=40"

# setup
gh api $R/issues -f title="pinax spike A" -f body="Test issue"    # same for B
gh api -X POST $R/labels -f name=pinax-spike -f color=ededed
gh api $R/milestones -f title="pinax spike"
gh project create --owner GravionLabs --title "pinax spike (temporary)" --format json

# title, comments
gh api -X PATCH $R/issues/$A -f title="pinax spike A edited"
gh api $R/issues/$A/comments -f body=spike
gh api -X PATCH $R/issues/comments/$COMMENT_ID -f body="spike edited"
gh api -X DELETE $R/issues/comments/$COMMENT_ID

# labels
gh api $R/issues/$A/labels -f "labels[]=pinax-spike"
gh api -X PATCH $R/labels/pinax-spike -f new_name=pinax-spike-2
gh api -X DELETE $R/issues/$A/labels/pinax-spike-2
gh api $R/issues/$A/labels -f "labels[]=pinax-spike-2"
gh api -X DELETE $R/labels/pinax-spike-2

# assignee, milestone
gh api $R/issues/$A/assignees -f "assignees[]=GravionLabs"
gh api -X DELETE $R/issues/$A/assignees -f "assignees[]=GravionLabs"
gh api -X PATCH $R/issues/$A -F milestone=$M
gh api -X PATCH $R/milestones/$M -f title="pinax spike renamed"
gh api -X PATCH $R/issues/$A -F milestone=null

# sub-issue, blocked-by
gh api $R/issues/$A/sub_issues -F sub_issue_id=$B_ID
gh api -X DELETE $R/issues/$A/sub_issue -F sub_issue_id=$B_ID
gh api $R/issues/$A/dependencies/blocked_by -F issue_id=$B_ID
gh api -X DELETE $R/issues/$A/dependencies/blocked_by/$B_ID

# Project
gh project item-add $PROJECT --owner GravionLabs --url $A_URL --format json
gh project field-list $PROJECT --owner GravionLabs --format json
gh project item-edit --project-id $PROJECT_ID --id $ITEM_ID --field-id $FIELD_ID --single-select-option-id $OPTION_ID
gh project item-delete $PROJECT --owner GravionLabs --id $ITEM_ID

# close and reopen B (after adding sub-issue and blocked-by again)
gh api -X PATCH $R/issues/$B -f state=closed
gh api -X PATCH $R/issues/$B -f state=open

# conditional requests
gh api -i "$R/issues?state=all&since=2026-12-20T00:00:00Z"
gh api -i "$R/issues?state=all&since=2026-12-20T00:00:00Z" -H "If-None-Match: $ETAG"
gh api -i $R/issues/events
gh api -i $R/issues/events -H "If-None-Match: $ETAG"

# cleanup
gh api -X PATCH $R/issues/$A -f state=closed -f state_reason=not_planned    # same for B
gh api -X DELETE $R/milestones/$M
gh project delete $PROJECT --owner GravionLabs
```

## Open points

Found while writing; each has a recommendation and is not yet decided unless it says that it is decided or implemented.

1. **Label and milestone renames reach neither request.** Recommendation: store labels and milestones by id, and also list the repository's labels and milestones with an ETag on each refresh. Until then the daily full resync covers them. **Implemented:** every refresh that asks for the lists reads the milestones (`read_milestones` in `crates/pinax/src/sync/mod.rs`) and the labels (`read_labels`, #322), each page with its ETag. A renamed, recolored or redescribed label is matched by its id and changed in the stored issues and pull requests; there is no table of the labels.
2. **`issues/events` has no `since=`.** Recommendation: read pages newest first down to the last event id seen; if it is not within a fixed number of pages, run a full resync. **Implemented:** `read_events` in `crates/pinax/src/sync/mod.rs`, with the bound `EVENT_PAGES`.
3. **An ETag belongs to one URL, and `since=` is part of it.** Recommendation: move the watermark only when a response holds changes, to the newest `updated_at` received. **Implemented:** `read_changed` in `crates/pinax/src/sync/mod.rs`; [Refresh and freshness](https://gravionlabs.github.io/pinax/refresh) has the current rule.
4. **A check fails (offline, rate limit).** Recommendation: a normal read answers from the copy and reports its age; a live read fails. **Decided by #108:** during an outage (GitHub cannot be reached, a server error or a spent quota) a query of the CLI and the MCP server answers from the copy by default, marked with `stale` in the JSON and a line on stderr. Any other failure stays an error, and so does a repository never refreshed.
5. **Concurrent access to the store.** Recommendation: SQLite in WAL mode with a busy timeout. **Implemented:** `enable_wal` and `BUSY_TIMEOUT` in `crates/pinax/src/store.rs`.
6. **Letter case in the store key.** GitHub ignores case in owner and repository names. Recommendation: lower-case host, owner and repository. **Implemented:** `path_segment` in `crates/pinax/src/store.rs`.
7. **Sub-issues and blockers in another repository.** Recommendation: keep them as references; a read that decides a write reads them live. **Implemented:** a refresh reads the state of each blocker that an open issue has in another repository (`Mirror::read_blockers` in `crates/pinax/src/sync/mod.rs`, `Client::blocker_state` in `crates/pinax/src/sync/github.rs`).
