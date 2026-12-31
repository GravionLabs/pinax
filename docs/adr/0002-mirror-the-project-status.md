# ADR 0002: Mirror the Project Status of issues

- Status: Accepted
- Confirmed: by the owner on 2026-12-25
- Date: 2026-12-22
- Issues: #74
- Builds on: [ADR 0001](0001-pinax-is-a-one-way-read-mirror-of-github-issues.md)

## Context

ADR 0001 left the Status of a GitHub Project out of v1. The loop and the people who plan work now read the Status next to the labels: an issue can be in a Project with Status `Todo` while it carries the label `ready`, and the two can disagree. A copy that answers "what is the Status of #12" must hold the Status itself.

The spike of ADR 0001 (2026-12-20) showed that a Status change does not bump `updatedAt` of the issue. It writes `project_v2_item_status_changed` to `issues/events`, together with `added_to_project_v2` and `removed_from_project_v2`. So the events feed that pinax already reads can carry the Status changes too.

Today the GraphQL fields of an issue (`issue_fields` in `crates/pinax/src/sync/github.rs`) have no `projectItems`. A GraphQL error other than `NOT_FOUND` fails the refresh (`Client::issues`), so adding a Project field that the token may not read would break every refresh.

## Decision

The four decisions of the owner's answer of 2026-12-22 are confirmed as written. Each point below names its alternatives.

### 1. Projects and fields

- Every Project that the issue is in is mirrored, not one configured Project.
- Only the single-select field named `Status` is mirrored, not all single-select fields.
- Each item is stored as the Project owner, the Project number and the option name of the Status.

Alternatives:

- **One configured Project per repository or owner** (a config key): needs the key to be set, and misses an issue that sits in another Project.
- **All single-select fields:** more data for every query, and none of it is in the scope of v1.

### 2. Detection of changes

- The three Project events of `issues/events` (`project_v2_item_status_changed`, `added_to_project_v2`, `removed_from_project_v2`) name the issue. The issue is read again by GraphQL like any other changed issue. No extra REST call is made.
- The full resync reads `projectItems` of all issues, which catches a change that no event reports (for example a Project deleted by its owner).

Alternatives:

- **A GraphQL read of every Project on each refresh:** more cost, and it cannot tell which issue changed.
- **Webhooks:** rejected in ADR 0001 (they need a reachable endpoint).

### 3. GraphQL cost and token scope

- The fields are `projectItems(first: 10)` per issue, with `fieldValueByName(name: "Status")` on each item. The page size of 10 is a first guess; #75 checks how many Projects an issue can be in and whether a page beyond it must be read.
- The token needs the scope `read:project`. The default `gh auth login` token does not have it.
- Without `read:project` the Status stays empty, the issue sync succeeds, and `pinax status` says once that the scope is missing.
- Switch: config key `project-status = false` turns the Status off (no `projectItems` is read).
- Until a user adds `read:project`, the Status of unchanged issues stays empty: no event fires for them, so it fills in at the next weekly full resync, at most 7 days later (see [ADR 0001's amendment](0001-pinax-is-a-one-way-read-mirror-of-github-issues.md#amendment-2026-12-31-daily-check-and-weekly-full-resync)), or at a forced resync.

Measured on 2026-12-22 in `GravionLabs/delivery-sandbox` (read-only queries, no change made). `rateLimit.cost` of one query:

| Query | Issues | Cost (points) |
| --- | --- | --- |
| Issues of the repository, as `all_issues` reads them (current fields, `issues(first: 100)`, labels and subIssues and blockedBy `first: 100`, assignees `first: 20`) | 47 | 4 |
| The same, with `projectItems(first: 10)` and `fieldValueByName(name: "Status")` per issue | 47 | 5 |
| Eight issues by alias, with `projectItems(first: 10)` and `fieldValueByName(name: "Status")` | 8 | 1 |

The first two rows show that Status adds one point on the single page of 100 issues; a repository with more than 100 issues reads more pages, and their cost is not measured.

Limits of the measurement:

- The sandbox had no Project items at the time (the temporary Project of ADR 0001 was deleted), so `projectItems` came back empty. The points count the requests, not the Project rows read; Consequences has the cost with populated Projects.
- The eight-issue row asked for issues 1 to 8; issues 5, 6 and 7 do not exist in the sandbox and came back `NOT_FOUND`, which the query still counts as one point.
- The token used has the scope `project`, so the case without `read:project` was not measured. Consequences has the cost of a token that lacks the scope.

Alternatives:

- **Fail the refresh without the scope:** breaks every current user.
- **Turn the Status off by default:** the owner chose the Status on, with `project-status = false` as the switch to turn it off.

### 4. Store and library shape

- A table `project_items` keyed by the issue, with the Project owner, the Project number and the option name. A migration adds it by bumping `user_version` (`crates/pinax/src/store.rs`, migrations by `user_version`).
- The migration leaves the table empty. The first refresh after it is a full resync, which fills the table for every issue.
- The library `Issue` gets a list of its Project items, each with owner, number and an optional Status name. An item with no Status holds none.
- `show` prints the Status of each Project item. `list --status <name>` keeps the issues with a matching Status in any of their Projects. The status line of `pinax status` (`crates/pinax/src/status.rs`) reports the missing scope.

Alternatives:

- **A column on the issue row:** cannot hold several Projects.
- **Store the Status in the events log only:** the copy would lose the Status on every full resync.

### 5. Use by queries

- `show` and `list` print the Status.
- `list --status <name>` filters.
- `ready` and `blocked` stay based on labels and links, and ignore the Status in v1. The loop reads labels too.

Alternative: **`ready` also requires a Status.** Revisit it once the mirror has held the Status for a while.

## Consequences

- A refresh costs more points: with populated Projects, the Projects of the issues add 1 point to a page of the full sync (100 issues). A token without `read:project` costs one more query per refresh that reads issues.
- The copy holds Project Status, which can be up to 30 s old like everything else in the copy.
- Without `read:project` the Status is empty and `pinax status` says so. Nothing else changes.
- `ready` and `blocked` can disagree with `list --status` in v1; the docs must say so.
- The store holds the Project owner, number and Status option name of private repositories' issues, like the comment text (ADR 0001).

## Alternatives

Each alternative is named under the point it replaces above. The one not covered there: **a mirror of every field of every Project.** It costs more, stores data nobody reads, and the owner chose Status only.

## Implementation

The implementation is #75. It follows the decisions above.
