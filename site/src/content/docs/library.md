---
title: Rust library
description: Embed the mirror in another tool.
---

The CLI is a thin shell over the library `pinax`, which other tools embed.

```sh
cargo add pinax --git https://github.com/GravionLabs/pinax
```

pinax needs Rust 1.100.1 or newer. Cargo refuses to build it with an older compiler and names that version.

## What pinax is and is not

pinax is a read copy of the issues of GitHub repositories, with a [`gh` wrapper](/gh-wrapper), for one machine. It is no service: nothing runs while nobody asks. It is no dispatcher: it hands out no work and starts no agent.

Two projects use it:

- [poimen](https://github.com/GravionLabs/poimen) embeds the library, at a pinned version.
- [partition](https://github.com/GravionLabs/partition) can run the `pinax` CLI as its reader of candidate issues, with a [state directory](/configuration#where-the-data-is) of its own.

A second state directory on a machine means a second copy of a repository, with its own refreshes.

## A shared store

Every pinax on a machine uses the same store of a repository: the CLI, the `gh` wrapper and the programs that embed the library, each at its own version. Only a different [state directory](/configuration#where-the-data-is) keeps them apart. For a program that embeds pinax this means:

- A release with a new migration of the store makes every older pinax on the machine refuse the store: as soon as a newer one has opened it, the older one cannot open it and fails with `Error::NewerSchema` ("the store has schema version N, this pinax supports up to version M; update pinax"). A program that embeds the library therefore has to update with such a release. The [changelog](https://github.com/GravionLabs/pinax/blob/main/CHANGELOG.md) marks a change with a new migration as **Breaking**.
- The same schema does not mean the same behavior. An older library on a shared store refreshes it by its older rules, and no error shows it. For example, a library older than v0.22.0 moves the [watermark](/refresh#when-the-watermark-moves) and asks GitHub after [a rate-limit answer](/refresh#after-a-rate-limit-answer) by its old rules, which can undo part of what a newer pinax saves.

## Example

```rust
use pinax::{Mirror, ReadyFilter, RefreshOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mirror = Mirror::open("github.com", "GravionLabs", "pinax")?;
    mirror.refresh(&RefreshOptions::default())?;

    let filter = ReadyFilter {
        ready_label: true,
        ..ReadyFilter::default()
    };
    let answer = mirror.ready(&filter)?;
    println!("as of {:?}", answer.as_of);
    for issue in answer.result {
        println!("#{}  {}", issue.number, issue.title);
    }
    Ok(())
}
```

## Mirror

`Mirror` is the local copy of one repository. `Mirror::open` uses the [state directory](/configuration#where-the-data-is) of the user, `Mirror::open_in` a directory you choose. Both create the store when there is none; `Mirror::existing` and `Mirror::existing_in` give `None` then and create nothing.

A store that was never refreshed is no copy, `Mirror::is_refreshed` tells. `Mirror::discard_unfilled` removes such a store, for example after a first refresh that failed, but leaves it while a refresh holds its `refresh.lock`. A `refresh` of a store removed that way creates it again, or fails when it is removed while the refresh runs. `Mirror::remove` and `Mirror::remove_in` remove the store of a repository, filled or not, without opening it; the `Removal` they return says whether it is gone, was not there, or stays because another process refreshes it or, on Windows, has it open. `Status::without_store` is the status of a repository without a store.

| Method | Answer |
| --- | --- |
| `refresh` | Brings the copy up to date, see [Refresh and freshness](/refresh). Returns the outcome and the cost. |
| `ready` | The open PBIs and Bugs that nothing holds back. `ReadyFilter` narrows them to the label `ready`, to issues without an assignee (`unassigned`, `false` by default) and to a milestone (with the work below its open Features); its `kinds` and `hold_labels` replace what counts as such. `pinax::sync::configured_ready_filter` returns the filter with the [settings of the user](/configuration#what-ready-lists). |
| `blocked` | Open issues with their open or unknown blockers, as `owner/repo#n`. |
| `show` | One issue with links, comments and the [details](#issue-details) of author, milestone, labels and assignees. `parent` is the `IssueRef` of its parent, also in another repository, or `None`. |
| `tree` | An issue and its sub-issues with state and level. |
| `milestone` | A milestone with its fields and issues, found by title, `M<n>` or version. |
| `milestones` | All milestones, open and closed, by title: those named `M<n>[.<m>] [Topic] [(x.y.z)]` first, their number parts read as numbers, then the other ones. |
| `issues` | The stored issues of the repository, the most recently updated first, see [List the issues](#list-the-issues). |
| `status` | Store path, age, last full resync, last quota cost and `project_scope_missing`, see [Project Status](/refresh#project-status). Its `rate_limited_until` is `None` until `Status::read_rate_limit_in(environment, account)` looks for [a wait](/refresh#after-a-rate-limit-answer). `last_failure_at` and `last_failure_reason` hold the time and reason of the [last failed refresh](/refresh#what-a-failed-refresh-leaves), both `None` without a record. |
| `pull_requests`, `pull_request` | The stored pull requests, or one, see [Pull requests](#pull-requests). |
| `issue`, `comments` | One stored issue; its comments, oldest first. |
| `repository` | The `RepositoryInfo` of the last full resync: node id, name, `name_with_owner`, URL, owner and default branch, in the case GitHub writes them. `None` before the first one. `default_branch` is `None` without a branch or when the token could not read it. |
| `mark_stale`, `mark_all_stale` | The next refresh reads these issues and pull requests, or all, again. |

The queries answer from the copy alone: unlike the CLI, they do not refresh first. Each of `ready`, `blocked`, `show`, `tree`, `milestone`, `milestones` and `issues` returns an `Answer` with `as_of` and `result`; the result of `show`, `tree` and `milestone` is `None` when there is no such issue or milestone.

## The copies of an owner

`ready_across`, `blocked_across`, `milestone_across`, `milestones_across`, `issues_across`, `search_across` and `pull_requests_across` answer `ready`, `blocked`, one milestone, all milestones, `list`, `search` and `prs` over several copies, as the `--owner` option of the CLI does. They take the mirrors, usually those of `Mirror::all_of`, and like the other queries they refresh none: refresh each first, as you need it.

```rust
use pinax::{Mirror, ReadyFilter, ready_across};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mirrors = Mirror::all_of("github.com", "GravionLabs")?;
    for mirror in &mut mirrors {
        // By age; a copy that cannot be refreshed is asked as it is.
        if let Err(error) = mirror.refresh_by_age_in(&pinax::sync::System, None, None) {
            eprintln!("{}: {error}", mirror.full_name());
        }
    }
    let answer = ready_across(&mirrors, &ReadyFilter::default());
    println!("as of {:?}", answer.as_of);
    for issue in answer.result {
        println!("{}#{}  {}", issue.repo, issue.item.number, issue.item.title);
    }
    for failed in answer.failed {
        eprintln!("{}: {}", failed.repo, failed.error);
    }
    Ok(())
}
```

Each returns an `Across`:

- `result`: the items, each an `InRepo` with its `repo` (`owner/repo`) and the `item`; those of `blocked_across` are `BlockedIn` with an `issue` of that kind and its `blockers`. They are in the order of the mirrors, then by number, those of `milestones_across` then by title as `milestones`; `ready_across` with `ReadyOrder::Unblocks` puts the issues that the most wait for first, counted within each repository. `milestone_across` gives one `Option<MilestoneAcross>` of all copies that have the milestone: the fields of the first, the summed counts and the issues of all; `None` when no copy that answered has it. `issues_across`, `pull_requests_across` and `search_across` order their items by update time over all copies, the most recently updated first, then the higher number, and the limit of the filter counts over all. `search_across_unmarked` is `search_across` without the `**` around the matched words of a snippet. `search_across` takes the best hits of each copy up to the limit first, since the ranks of two indexes do not compare, and returns `Error::InvalidQuery` for a query that is not valid FTS5 syntax. Leave `IssuesFilter::parent` `None` for `issues_across` and `PullRequestsFilter::closes` `None` for `pull_requests_across`: a number names an issue of one repository.
- `as_of`: that of the oldest copy in `answered`.
- `failed`: the copies that could not be read, each a `Failed` with `repo` and `error`. The others still answer.
- `answered`: the repositories whose answer is in `result`. With a milestone, `ready_across` and `issues_across` leave out the copies without it.

A store that was never refreshed is no copy and is left out. A refresh that fails is not part of the answer: `failed` holds only what could not answer. `Mirror::all_of` fails as a whole for a store that cannot be opened; `Mirror::each_of` opens each on its own.

## Issue details

Beside the names in `author`, `milestone`, `labels` and `assignees`, an `Issue` holds the details `gh issue view --json` prints for them:

| Field | Type | Holds |
| --- | --- | --- |
| `node_id` | `Option<String>` | The GraphQL node id of the issue (`id` in `gh`). |
| `author_details` | `Option<Actor>` | `id`, `login`, `name` (`None` for a bot or a user without one) and `is_bot`. |
| `milestone_details` | `Option<IssueMilestone>` | `number`, `title`, `description` and `due_on` (RFC 3339). |
| `label_details` | `Vec<Label>` | Per label `id`, `name`, `color` (six hexadecimal digits without `#`) and `description`, by name. |
| `assignee_details` | `Vec<Actor>` | Per assignee as for the author, by login. |

They are `None` or empty until a refresh reads them; a store of an older pinax reads them with its next refresh, a full resync. A recolored or redescribed label does not change its issues on GitHub, but the copy shows it after the next refresh that [reads the lists](/refresh#what-a-refresh-reads), as it does a changed milestone.

## List the issues

`Mirror::issues` answers a list view in one call. It reads one snapshot of the store, however many issues there are.

```rust
use pinax::{IssuesFilter, Mirror, StateFilter};

fn list(mirror: &Mirror) -> pinax::Result<()> {
    let filter = IssuesFilter {
        state: StateFilter::All,
        status: Some("In Progress".to_owned()),
        limit: Some(50),
        ..IssuesFilter::default()
    };
    for issue in mirror.issues(&filter)?.result {
        println!(
            "#{}  {}  {}/{}",
            issue.number, issue.title, issue.sub_issues_completed, issue.sub_issues_total
        );
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mirror = Mirror::open("github.com", "GravionLabs", "pinax")?;
    list(&mirror)?;
    Ok(())
}
```

`IssuesFilter` holds the `state` (`StateFilter::Open`, the default, `Closed` or `All`), the `status` (only issues with a Project item of this [Status](/refresh#project-status), in any case and Project; default `None`) and the `limit`, the number of the newest issues to keep (default `None`: all).

It also holds, each empty or `None` by default:

- `labels`: only issues with every one of these labels, in any case.
- `milestone`: only issues that have this milestone themselves, found as by `Mirror::milestone`. An unknown one gives an empty list.
- `assignee`: only issues assigned to this login, in any case.
- `parent`: only the direct sub-issues of this issue of the repository.
- `updated_since`: only issues last updated at this `SystemTime` or later.

An issue has to meet every filter that is set, and the `limit` counts those that are left. Name `..IssuesFilter::default()` in a literal, so that new fields do not break it.

Each `ListedIssue` has the fields of an `Issue` without body, comments and details, and:

- `level`: the level of a `[Level] …` title.
- `parent`: the `IssueRef` of its parent, also in another repository, or `None`.
- `sub_issues_total` and `sub_issues_completed`: the sub-issues, and those known to be closed as completed (not as not planned or as a duplicate).
- `blocked_by`: every blocker, closed ones included, as `owner/repo#n` with its `state`; `None` when the copy does not know it.
- `project_items`: the Projects it is in, each a `ProjectItem` with the `owner` and `number` of the Project and the `status`, `None` when none is set. An `Issue` has the same field.

## Pull requests

`Mirror::pull_requests(&PullRequestsFilter)` lists the stored pull requests, the most recently updated first. `PullRequestsFilter` holds the `state` (`PullRequestStateFilter::Open`, the default, `Closed`, which includes merged ones as in `gh pr list`, `Merged` or `All`), `labels` (every one must match, in any case; default none), `base` and `head` (a branch as it is written), `author` (a login, in any case), `draft` (`Some(true)`: only drafts, `Some(false)`: only the others), `closes` (only those that close this issue of the repository) and the `limit`, the number of the newest to keep. All but the `state` are empty by default. A pull request has to meet every filter that is set, and the `limit` counts those that are left. Name `..PullRequestsFilter::default()` in a literal: a literal without it does not compile when a field is added. The struct is not `Copy`. `Mirror::pull_request(n)` answers one, `None` when the copy has no pull request `n`. Both return an `Answer` with `as_of`. An issue is never in their answer, and a pull request never in that of an issue query.

A `PullRequest` holds:

| Field | Type | Holds |
| --- | --- | --- |
| `number`, `title`, `url` | | As on GitHub. |
| `node_id` | `String` | The GraphQL node id. |
| `state` | `PullRequestState` | `Open`, `Closed` (without merge) or `Merged`. |
| `is_draft` | `bool` | Whether it is a draft. |
| `head_ref_name`, `base_ref_name` | `String` | The branch of the changes and the one it merges into. |
| `author`, `author_details` | `Option<String>`, `Option<Actor>` | As for an issue. |
| `review_decision` | `Option<String>` | `APPROVED`, `CHANGES_REQUESTED` or `REVIEW_REQUIRED`; `None` when no review is required. |
| `created_at`, `updated_at`, `closed_at`, `merged_at` | | RFC 3339. |
| `labels` | `Vec<Label>` | By name. |
| `closes` | `Vec<IssueRef>` | The issues it closes when merged, also in other repositories. |

Comments, reviews, checks and files are not mirrored. See [Pull requests](/refresh#pull-requests) for how a refresh reads them.

## Search the text

`Mirror::search(query, &SearchFilter)` finds the issues whose title, body or comments match `query`, in [FTS5 query syntax](https://sqlite.org/fts5.html#full_text_query_syntax), the best match by `bm25` first. `SearchFilter` holds the `state`, as for `issues`, and the `limit`, the number of the best matches to keep (default `None`: all). Each `SearchHit` has `number`, `title`, `state`, `labels` and a `snippet` of the match with the matched words between `**`; `Mirror::search_unmarked` gives the same hits with a snippet without a mark. A query that is no valid FTS5 syntax fails with `Error::InvalidQuery` and the reason.

`query_of_words(words)` turns plain words into such a query, as `pinax search` does: each term between white space is searched as it stands, all must occur, and a term without a letter or digit is left out. It returns `None` when no term is left.

The store keeps the index in step with every write and fills it when a store of an older pinax is opened.

## Refresh options

`RefreshOptions` holds the `account`, `full`, `force` (ask GitHub although the copy is young) and `min_age` (default 30 seconds).

A refresh is a [full resync](/refresh#full-resync) `pinax::sync::FULL_RESYNC_AFTER` (7 days) after the last one; while the quota is low it waits until `pinax::sync::FULL_RESYNC_LATEST` (9 days) after the last one at most. In between, a refresh [checks once a day](/refresh#the-daily-check) for deleted and transferred issues and pull requests, and for deleted comments.

`Mirror::refresh_by_age_in(environment, account, max_age)` refreshes as the queries of the command line do: when the copy is older than `max_age` seconds, else than `max-age` of the [configuration file](/configuration) (`pinax::sync::configured_max_age`), else than `pinax::sync::DEFAULT_MAX_AGE` (30). The `gh` wrapper uses it too. When it fails, `pinax::sync::Error::is_outage` tells whether GitHub could not answer (no connection, a server error or a spent quota); the copy is unchanged and can still be asked.

After [a rate-limit answer](/refresh#after-a-rate-limit-answer) every refresh with that token, of any repository of the host and also `Mirror::refresh`, sends no request before the named time and fails with `Error::Transport`, whose reason names the time. The record is below the root of the store (`rate-limit/`), so mirrors opened with `Mirror::open_in` in one directory share it.

After a refresh that could not reach the host or got a server error, a refresh of any repository of that host fails with `Error::Transport` and sends no request during [the pause](/refresh#after-a-failed-connection), unless `RefreshOptions::force` is set. Its record is below the root of the store too (`outage/`).

## Token and environment

`refresh` chooses the token by the [account rules](/configuration#accounts). `Mirror::refresh_in` takes an implementation of `pinax::sync::Environment` instead of the process environment: variables, `gh` tokens, the configuration file, the API endpoints and the clock.

The free check of a refresh holds only for [the token that stored the `ETag`s](/refresh#the-token-and-the-etags), so a program that refreshes a shared copy with another token than the refresh before pays for every list once, and the token after it pays again.

## Other modules

- `pinax::report::report`: the [report](/report) of one day.
- `pinax::wrapper`: run, set up, remove and check the [gh wrapper](/gh-wrapper).
