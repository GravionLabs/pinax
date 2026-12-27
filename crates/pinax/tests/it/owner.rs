//! The queries over the copies of an owner.

use std::path::Path;

use pinax::{
    Across, Failed, InRepo, Issue, IssueRef, Mirror, ReadyFilter, ReadyOrder, State,
    blocked_across, milestone_across, milestones_across, ready_across,
};
use rusqlite::Connection;

use crate::store::{TempDir, TestResult};

const OLDER: (u64, &str) = (1_700_000_000, "2023-11-14T22:13:20Z");
const NEWER: u64 = 1_800_000_000;

fn issue(number: u64, milestone: Option<&str>, blocked_by: &[(&str, u64)]) -> Issue {
    Issue {
        number,
        title: format!("[PBI] feat: {number}"),
        body: String::new(),
        author: None,
        state: State::Open,
        state_reason: None,
        milestone: milestone.map(str::to_owned),
        labels: Vec::new(),
        assignees: Vec::new(),
        created_at: "2026-12-01T10:00:00Z".to_owned(),
        updated_at: "2026-12-01T10:00:00Z".to_owned(),
        closed_at: None,
        parent: None,
        sub_issues: Vec::new(),
        blocked_by: blocked_by
            .iter()
            .map(|&(repo, number)| IssueRef {
                repo: repo.to_owned(),
                number,
            })
            .collect(),
        node_id: None,
        author_details: None,
        milestone_details: None,
        label_details: Vec::new(),
        assignee_details: Vec::new(),
        project_items: Vec::new(),
    }
}

/// Creates the copy `o/<name>` with `issues`; `refreshed` is when, in seconds
/// since the Unix epoch.
fn copy(
    root: &Path,
    name: &str,
    refreshed: Option<u64>,
    issues: &[Issue],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut mirror = Mirror::open_in(root, "github.com", "o", name)?;
    for issue in issues {
        mirror.write_issue(issue)?;
    }
    if let Some(seconds) = refreshed {
        Connection::open(mirror.path())?.execute(
            "INSERT OR REPLACE INTO refresh_state (id, last_refresh) VALUES (1, ?1)",
            [i64::try_from(seconds)?],
        )?;
    }
    Ok(())
}

/// Stores the milestone `M001` of a copy, as a refresh does.
fn store_milestone(root: &Path, name: &str, number: u64, open: u64) -> TestResult {
    let mirror = Mirror::open_in(root, "github.com", "o", name)?;
    Connection::open(mirror.path())?.execute(
        "INSERT INTO milestone (number, title, state, html_url, open_issues, closed_issues)
         VALUES (?1, 'M001', 'open', ?2, ?3, 1)",
        (
            i64::try_from(number)?,
            format!("https://github.com/o/{name}/milestone/{number}"),
            i64::try_from(open)?,
        ),
    )?;
    Ok(())
}

fn mirrors(root: &Path) -> pinax::Result<Vec<Mirror>> {
    Mirror::all_of_in(root, "github.com", "o")
}

fn names<T>(items: &[InRepo<T>], number: impl Fn(&T) -> u64) -> Vec<String> {
    items
        .iter()
        .map(|item| format!("{}#{}", item.repo, number(&item.item)))
        .collect()
}

/// `o/a` is the newer copy, `o/b` the older one, `o/never` was never
/// refreshed and is no copy.
fn owner() -> Result<TempDir, Box<dyn std::error::Error + Send + Sync>> {
    let root = TempDir::new()?;
    copy(
        root.path(),
        "a",
        Some(NEWER),
        &[issue(2, Some("M001"), &[]), issue(3, None, &[("o/a", 2)])],
    )?;
    copy(
        root.path(),
        "b",
        Some(OLDER.0),
        &[
            issue(1, None, &[]),
            issue(4, None, &[("o/b", 1)]),
            issue(5, None, &[("o/b", 1)]),
        ],
    )?;
    copy(root.path(), "never", None, &[issue(9, Some("M001"), &[])])?;
    Ok(root)
}

/// Makes the copy `o/<name>` fail to answer.
fn break_copy(root: &Path, name: &str) -> TestResult {
    let mirror = Mirror::open_in(root, "github.com", "o", name)?;
    Connection::open(mirror.path())?.execute_batch("DROP TABLE issue")?;
    Ok(())
}

fn failed_repos(failed: &[Failed]) -> Vec<&str> {
    failed.iter().map(|failed| failed.repo.as_str()).collect()
}

#[test]
fn ready_over_an_owner_merges_the_copies_with_the_age_of_the_oldest() -> TestResult {
    let root = owner()?;

    let answer = ready_across(&mirrors(root.path())?, &ReadyFilter::default());

    assert_eq!(names(&answer.result, |i| i.number), ["o/a#2", "o/b#1"]);
    assert_eq!(answer.as_of.as_deref(), Some(OLDER.1));
    assert_eq!(answer.answered, ["o/a", "o/b"]);
    assert_eq!(answer.failed, []);

    let filter = ReadyFilter {
        order: ReadyOrder::Unblocks,
        ..ReadyFilter::default()
    };
    let answer = ready_across(&mirrors(root.path())?, &filter);
    assert_eq!(names(&answer.result, |i| i.number), ["o/b#1", "o/a#2"]);
    Ok(())
}

#[test]
fn ready_over_an_owner_leaves_out_the_copies_without_the_milestone() -> TestResult {
    let root = owner()?;
    let filter = |title: &str| ReadyFilter {
        milestone: Some(title.to_owned()),
        ..ReadyFilter::default()
    };

    let answer = ready_across(&mirrors(root.path())?, &filter("M001"));
    assert_eq!(names(&answer.result, |i| i.number), ["o/a#2"]);
    assert_eq!(answer.answered, ["o/a"]);
    assert_eq!(answer.as_of.as_deref(), Some("2027-01-15T08:00:00Z"));

    let answer = ready_across(&mirrors(root.path())?, &filter("M002"));
    assert_eq!((answer.result, answer.as_of), (Vec::new(), None));
    assert_eq!(answer.answered, Vec::<String>::new());
    Ok(())
}

#[test]
fn blocked_over_an_owner_names_the_repository_of_each_issue() -> TestResult {
    let root = owner()?;

    let answer = blocked_across(&mirrors(root.path())?);

    let blocked: Vec<_> = answer
        .result
        .iter()
        .map(|blocked| {
            (
                blocked.issue.repo.as_str(),
                blocked.issue.item.number,
                blocked.blockers[0].issue.as_str(),
            )
        })
        .collect();
    assert_eq!(
        blocked,
        [
            ("o/a", 3, "o/a#2"),
            ("o/b", 4, "o/b#1"),
            ("o/b", 5, "o/b#1")
        ]
    );
    assert_eq!(answer.as_of.as_deref(), Some(OLDER.1));
    Ok(())
}

#[test]
fn a_milestone_over_an_owner_is_merged_from_every_copy_that_has_it() -> TestResult {
    let root = owner()?;
    copy(
        root.path(),
        "c",
        Some(NEWER),
        &[issue(7, Some("M001"), &[])],
    )?;
    store_milestone(root.path(), "a", 1, 2)?;
    store_milestone(root.path(), "c", 8, 3)?;

    let answer = milestone_across(&mirrors(root.path())?, "M001");

    let milestone = answer.result.ok_or("no milestone")?;
    assert_eq!(milestone.number, Some(1));
    assert_eq!(
        (milestone.open_issues, milestone.closed_issues),
        (Some(5), Some(2))
    );
    assert_eq!(names(&milestone.issues, |i| i.number), ["o/a#2", "o/c#7"]);
    assert_eq!(answer.answered, ["o/a", "o/c"]);
    assert_eq!(answer.as_of.as_deref(), Some("2027-01-15T08:00:00Z"));

    let all = milestones_across(&mirrors(root.path())?);
    assert_eq!(names(&all.result, |m| m.number), ["o/a#1", "o/c#8"]);
    assert_eq!(all.answered, ["o/a", "o/b", "o/c"]);
    assert_eq!(all.as_of.as_deref(), Some(OLDER.1));

    let unknown = milestone_across(&mirrors(root.path())?, "M002");
    assert_eq!((unknown.result, unknown.as_of), (None, None));
    assert_eq!(unknown.failed, []);
    Ok(())
}

fn assert_only_b_answered<T>(answer: &Across<T>) {
    assert_eq!(failed_repos(&answer.failed), ["o/a"]);
    assert!(answer.failed[0].error.contains("issue"));
    assert_eq!(answer.answered, ["o/b"]);
    assert_eq!(answer.as_of.as_deref(), Some(OLDER.1));
}

#[test]
fn a_copy_that_cannot_answer_is_listed_as_failed_beside_the_others() -> TestResult {
    let root = owner()?;
    let mirrors = mirrors(root.path())?;
    break_copy(root.path(), "a")?;

    let ready = ready_across(&mirrors, &ReadyFilter::default());
    assert_eq!(names(&ready.result, |i| i.number), ["o/b#1"]);
    assert_only_b_answered(&ready);
    assert_only_b_answered(&blocked_across(&mirrors));
    assert_only_b_answered(&milestones_across(&mirrors));
    let milestone = milestone_across(&mirrors, "M001");
    // `o/b` answers that it has no such milestone.
    assert_eq!(failed_repos(&milestone.failed), ["o/a"]);
    assert_eq!(milestone.result, None);
    Ok(())
}

#[test]
fn no_copies_give_an_empty_answer_without_an_age() {
    let answer = ready_across(&[], &ReadyFilter::default());

    assert_eq!((answer.result, answer.as_of), (Vec::new(), None));
    assert_eq!(answer.failed, []);
}
