//! The queries on stores built here. A module of the crate, because only a
//! refresh sets the age of a store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::{env, fs, process};

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use serde_json::{Value, json};

use super::*;
use crate::store::{
    BlockerState, Label, PullRequest, PullRequestState, RefreshState, Stale, SyncState, Update,
};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

/// 2026-12-20T10:00:00Z and a day before.
const NOW: u64 = 1_797_760_800;
const YESTERDAY: u64 = NOW - 86_400;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = env::temp_dir().join(format!(
            "pinax-query-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn store(root: &Path, repo: &str, refreshed: Option<u64>, issues: Vec<Issue>) -> Result<Mirror> {
    let mut mirror = Mirror::open_in(root, "github.com", "GravionLabs", repo)?;
    mirror.apply(&Update {
        milestones: None,
        labels: None,
        repository: None,
        issues,
        comments: Vec::new(),
        pull_requests: Vec::new(),
        blockers: BTreeMap::new(),
        replace_all: true,
        recounted: std::collections::BTreeSet::new(),
        removed: std::collections::BTreeSet::new(),
        lists: true,
        state: SyncState::default(),
        refresh: RefreshState {
            last_refresh: refreshed,
            ..RefreshState::default()
        },
        stale: Stale::default(),
    })?;
    Ok(mirror)
}

fn issue(number: u64, title: &str) -> Issue {
    Issue {
        number,
        title: title.to_owned(),
        body: String::new(),
        author: None,
        state: State::Open,
        state_reason: None,
        milestone: None,
        labels: Vec::new(),
        assignees: Vec::new(),
        created_at: "2026-12-01T10:00:00Z".to_owned(),
        updated_at: "2026-12-01T10:00:00Z".to_owned(),
        closed_at: None,
        parent: None,
        sub_issues: Vec::new(),
        blocked_by: Vec::new(),
        node_id: None,
        author_details: None,
        milestone_details: None,
        label_details: Vec::new(),
        assignee_details: Vec::new(),
        project_items: Vec::new(),
    }
}

fn pbi(number: u64) -> Issue {
    issue(number, "[PBI] feat: work")
}

fn closed(mut issue: Issue, reason: &str) -> Issue {
    issue.state = State::Closed;
    issue.state_reason = Some(reason.to_owned());
    issue
}

fn labeled(mut issue: Issue, labels: &[&str]) -> Issue {
    issue.labels = labels.iter().map(|&label| label.to_owned()).collect();
    issue
}

fn in_milestone(mut issue: Issue, title: &str) -> Issue {
    issue.milestone = Some(title.to_owned());
    issue
}

fn reference(repo: &str, number: u64) -> IssueRef {
    IssueRef {
        repo: repo.to_owned(),
        number,
    }
}

fn blocked_by(mut issue: Issue, blockers: &[(&str, u64)]) -> Issue {
    issue.blocked_by = blockers
        .iter()
        .map(|&(repo, number)| reference(repo, number))
        .collect();
    issue
}

fn numbers(issues: &[IssueSummary]) -> Vec<u64> {
    issues.iter().map(|issue| issue.number).collect()
}

/// The open issues of `GravionLabs/skills` on 2026-12-20 with their blockers,
/// also those in `GravionLabs/pinax`; number, title, state, labels and links.
fn fixture(root: &Path) -> std::result::Result<Mirror, Box<dyn std::error::Error>> {
    let entries: Vec<Value> = serde_json::from_str(include_str!("fixtures/skills.json"))?;
    let mut repos: BTreeMap<String, Vec<Issue>> = BTreeMap::new();
    for entry in &entries {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let number = entry["number"].as_u64().ok_or("no number")?;
        let mut issue = issue(number, &text(&entry["title"]));
        if entry["state"] == "closed" {
            issue.state = State::Closed;
        }
        issue.state_reason = entry["state_reason"].as_str().map(str::to_owned);
        for label in entry["labels"].as_array().ok_or("no labels")? {
            issue.labels.push(text(label));
        }
        for link in entry["blocked_by"].as_array().ok_or("no links")? {
            let number = link["number"].as_u64().ok_or("no number")?;
            issue
                .blocked_by
                .push(reference(&text(&link["repo"]), number));
        }
        repos.entry(text(&entry["repo"])).or_default().push(issue);
    }
    let mut own = |repo: &str| repos.remove(repo).ok_or("a repository is missing");
    store(root, "pinax", Some(YESTERDAY), own("pinax")?)?;
    Ok(store(root, "skills", Some(NOW), own("skills")?)?)
}

#[test]
fn ready_matches_the_loop_rules_on_a_real_repository() -> TestResult {
    let root = TempDir::new()?;
    let mirror = fixture(&root.0)?;

    // The literals are what `holdLabel` and `blockerState` of the deliver loop
    // select from the fixture.
    let all = mirror.ready(&ReadyFilter::default())?;
    assert_eq!(numbers(&all.result), [933, 1544, 1565, 1763, 1852]);

    let marked = mirror.ready(&ReadyFilter {
        ready_label: true,
        ..ReadyFilter::default()
    })?;
    assert_eq!(numbers(&marked.result), [1544, 1565, 1852]);
    Ok(())
}

#[test]
fn an_issue_summary_carries_the_assignees_and_the_update_time() {
    let mut taken = updated(pbi(1), 9);
    taken.assignees = vec!["hubot".to_owned(), "octocat".to_owned()];

    let summary = IssueSummary::from(&taken);
    let free = IssueSummary::from(&pbi(2));

    assert_eq!(summary.assignees, ["hubot", "octocat"]);
    assert_eq!(summary.updated_at, "2026-12-09T10:00:00Z");
    assert_eq!(free.assignees, Vec::<String>::new());
}

#[test]
fn ready_leaves_out_assigned_issues_only_when_asked() -> TestResult {
    let root = TempDir::new()?;
    let mut taken = pbi(1);
    taken.assignees = vec!["hubot".to_owned()];
    let mirror = store(&root.0, "pinax", Some(NOW), vec![taken, pbi(2)])?;

    let all = mirror.ready(&ReadyFilter::default())?;
    let free = mirror.ready(&ReadyFilter {
        unassigned: true,
        ..ReadyFilter::default()
    })?;

    assert_eq!(numbers(&all.result), [1, 2]);
    assert_eq!(numbers(&free.result), [2]);
    Ok(())
}

#[test]
fn blocked_names_open_blockers_of_every_repository() -> TestResult {
    let root = TempDir::new()?;
    let answer = fixture(&root.0)?.blocked()?;

    let listed: Vec<u64> = answer.result.iter().map(|b| b.issue.number).collect();
    assert_eq!(
        listed,
        [
            1395, 1789, 1790, 1791, 1853, 1882, 1883, 1884, 1886, 1887, 1888
        ]
    );
    let blockers = |number| {
        answer
            .result
            .iter()
            .find(|b| b.issue.number == number)
            .map(|b| {
                b.blockers
                    .iter()
                    .map(|b| b.issue.as_str())
                    .collect::<Vec<_>>()
            })
    };
    // Its two other blockers are closed.
    assert_eq!(blockers(1395), Some(vec!["gravionlabs/skills#1394"]));
    assert_eq!(
        blockers(1888),
        Some(vec!["gravionlabs/pinax#9", "gravionlabs/pinax#11"])
    );
    // The older of the two stores it read.
    assert_eq!(answer.as_of.as_deref(), Some("2026-12-19T10:00:00Z"));
    Ok(())
}

#[test]
fn a_blocker_holds_until_it_is_closed_as_completed() -> TestResult {
    let root = TempDir::new()?;
    store(
        &root.0,
        "poimen",
        Some(NOW),
        vec![closed(pbi(1), "completed"), pbi(2)],
    )?;
    let mirror = store(
        &root.0,
        "pinax",
        Some(NOW),
        vec![
            closed(pbi(1), "completed"),
            closed(pbi(2), "not_planned"),
            closed(pbi(3), "duplicate"),
            blocked_by(pbi(11), &[("pinax", 1), ("poimen", 1)]),
            blocked_by(pbi(12), &[("pinax", 2)]),
            blocked_by(pbi(13), &[("pinax", 3)]),
            blocked_by(pbi(14), &[("poimen", 2)]),
            // Neither an issue nor a store that pinax knows.
            blocked_by(pbi(15), &[("pinax", 99)]),
            blocked_by(pbi(16), &[("elsewhere", 1)]),
        ],
    )?;

    let ready = mirror.ready(&ReadyFilter::default())?;
    let blocked = mirror.blocked()?;

    assert_eq!(numbers(&ready.result), [11]);
    let open: Vec<_> = blocked
        .result
        .iter()
        .map(|b| (b.issue.number, b.blockers[0].state))
        .collect();
    assert_eq!(open, [(14, Some(State::Open)), (15, None), (16, None)]);
    // A query creates no store.
    assert!(!root.0.join("github.com/gravionlabs/elsewhere").exists());
    Ok(())
}

#[test]
fn the_newer_of_the_read_state_and_the_other_store_wins() -> TestResult {
    let root = TempDir::new()?;
    let at = |mut issue: Issue, day: u8| {
        issue.updated_at = format!("2026-12-{day:02}T10:00:00Z");
        issue
    };
    store(
        &root.0,
        "poimen",
        Some(YESTERDAY),
        vec![at(closed(pbi(1), "completed"), 10), at(pbi(2), 1)],
    )?;
    let mut parent = issue(20, "[Feature] parent");
    parent.sub_issues = vec![reference("poimen", 2)];
    let mut mirror = store(
        &root.0,
        "pinax",
        Some(NOW),
        vec![
            blocked_by(pbi(11), &[("poimen", 1)]),
            blocked_by(pbi(12), &[("poimen", 2)]),
            parent,
        ],
    )?;
    let read = |state, day: u8| BlockerState {
        state,
        state_reason: None,
        updated_at: format!("2026-12-{day:02}T10:00:00Z"),
        etag: None,
    };
    mirror.apply(&Update {
        milestones: None,
        labels: None,
        repository: None,
        issues: Vec::new(),
        comments: Vec::new(),
        pull_requests: Vec::new(),
        blockers: BTreeMap::from([
            (reference("poimen", 1), read(State::Open, 5)),
            (reference("poimen", 2), read(State::Closed, 5)),
        ]),
        replace_all: false,
        recounted: std::collections::BTreeSet::new(),
        removed: std::collections::BTreeSet::new(),
        lists: true,
        state: SyncState::default(),
        refresh: RefreshState {
            last_refresh: Some(NOW),
            ..RefreshState::default()
        },
        stale: Stale::default(),
    })?;

    assert_eq!(
        numbers(&mirror.ready(&ReadyFilter::default())?.result),
        [11, 12]
    );
    assert_eq!(mirror.blocked()?.result, []);
    let tree = mirror.tree(20)?.result.ok_or("no tree")?;
    assert_eq!(tree.sub_issues[0].state, Some(State::Closed));
    Ok(())
}

#[test]
fn ready_takes_pbis_and_bugs_without_a_hold_label() -> TestResult {
    let root = TempDir::new()?;
    let mirror = store(
        &root.0,
        "pinax",
        Some(NOW),
        vec![
            pbi(1),
            issue(2, "[Bug] fix: crash"),
            labeled(issue(3, "no level"), &["Bug"]),
            issue(4, "[Feature] a capability"),
            labeled(pbi(5), &["needs-decision"]),
            labeled(pbi(6), &["needs-refinement"]),
            labeled(pbi(7), &["Interactive"]),
            labeled(pbi(8), &["release-test"]),
            labeled(pbi(9), &["Decision:store"]),
            closed(pbi(10), "completed"),
            labeled(pbi(11), &["agent:handover"]),
        ],
    )?;

    let ready = mirror.ready(&ReadyFilter::default())?;

    assert_eq!(numbers(&ready.result), [1, 2, 3, 11]);
    Ok(())
}

#[test]
fn ready_without_kinds_leaves_out_a_parent_with_an_open_or_unknown_sub_issue() -> TestResult {
    let root = TempDir::new()?;
    let parent = |number, children: &[(&str, u64)]| {
        let mut parent = issue(number, "a parent");
        parent.sub_issues = children
            .iter()
            .map(|&(repo, number)| reference(repo, number))
            .collect();
        parent
    };
    store(
        &root.0,
        "poimen",
        Some(YESTERDAY),
        vec![closed(pbi(1), "completed"), pbi(2)],
    )?;
    let mirror = store(
        &root.0,
        "pinax",
        Some(NOW),
        vec![
            closed(pbi(1), "completed"),
            closed(pbi(2), "not_planned"),
            issue(3, "no level"),
            parent(11, &[("pinax", 1), ("pinax", 2), ("poimen", 1)]),
            parent(12, &[("pinax", 1), ("pinax", 3)]),
            parent(13, &[("poimen", 2)]),
            parent(14, &[("elsewhere", 1)]),
        ],
    )?;

    let ready = mirror.ready(&ReadyFilter {
        kinds: Vec::new(),
        ..ReadyFilter::default()
    })?;

    assert_eq!(numbers(&ready.result), [3, 11]);
    // The older of the two stores it read.
    assert_eq!(ready.as_of.as_deref(), Some("2026-12-19T10:00:00Z"));
    Ok(())
}

#[test]
fn ready_of_a_milestone_includes_the_work_below_its_open_features() -> TestResult {
    let root = TempDir::new()?;
    let mut feature = in_milestone(issue(1, "[Feature] mirror"), "M011 Mirror");
    feature.sub_issues = vec![reference("pinax", 2), reference("poimen", 3)];
    let mirror = store(
        &root.0,
        "pinax",
        Some(NOW),
        vec![
            feature,
            pbi(2),
            pbi(3),
            in_milestone(pbi(4), "M011 Mirror"),
            in_milestone(pbi(5), "M012"),
        ],
    )?;
    let of = |name: &str| {
        mirror.ready(&ReadyFilter {
            milestone: Some(name.to_owned()),
            ..ReadyFilter::default()
        })
    };

    assert_eq!(numbers(&of("M11")?.result), [2, 4]);
    assert_eq!(numbers(&of("M13")?.result), [0_u64; 0]);
    Ok(())
}

fn milestone_info(number: u64, title: &str) -> MilestoneInfo {
    MilestoneInfo {
        number,
        title: title.to_owned(),
        description: None,
        state: State::Open,
        due_on: None,
        html_url: format!("https://github.com/GravionLabs/pinax/milestone/{number}"),
        open_issues: 0,
        closed_issues: 0,
    }
}

#[test]
fn milestones_are_listed_by_title_with_the_numbers_read_as_numbers() -> TestResult {
    let root = TempDir::new()?;
    let ordered = [
        "M2 (0.3.0)",
        "M048",
        "M048.1 (0.78.0)",
        "M048.2",
        "M048.10",
        "M049 Alpha",
        "M051",
        "0.1.0",
        "Backlog",
        "Mobile",
    ];
    let mut mirror = store(&root.0, "pinax", Some(NOW), Vec::new())?;
    mirror.apply(&Update {
        // The numbers run against the order of the titles.
        labels: None,
        milestones: Some(
            (1..)
                .zip(ordered.iter().rev())
                .map(|(number, title)| milestone_info(number, title))
                .collect(),
        ),
        repository: None,
        issues: Vec::new(),
        comments: Vec::new(),
        pull_requests: Vec::new(),
        blockers: BTreeMap::new(),
        replace_all: false,
        recounted: std::collections::BTreeSet::new(),
        removed: std::collections::BTreeSet::new(),
        lists: true,
        state: SyncState::default(),
        refresh: RefreshState {
            last_refresh: Some(NOW),
            ..RefreshState::default()
        },
        stale: Stale::default(),
    })?;

    let titles = |milestones: Vec<MilestoneInfo>| -> Vec<String> {
        milestones.into_iter().map(|info| info.title).collect()
    };
    assert_eq!(titles(mirror.milestones()?.result), ordered);
    let across = milestones_across(std::slice::from_ref(&mirror));
    let across = across.result.into_iter().map(|found| found.item);
    assert_eq!(titles(across.collect()), ordered);
    Ok(())
}

#[test]
fn a_milestone_is_found_as_github_milestone_finds_it() -> TestResult {
    let root = TempDir::new()?;
    let titles = [
        "M001 (0.2.0)",
        "M001.1",
        "M011 Market data",
        "M012 Terminal (0.2.0)",
        "0.1.0",
    ];
    let issues = (1..)
        .zip(titles)
        .map(|(number, title)| in_milestone(closed(pbi(number), "completed"), title))
        .collect();
    let mirror = store(&root.0, "pinax", Some(NOW), issues)?;

    for (name, title) in [
        ("M1", Some("M001 (0.2.0)")),
        ("M1.1", Some("M001.1")),
        ("M11", Some("M011 Market data")),
        ("M0011", Some("M011 Market data")),
        ("M11 Other topic", Some("M011 Market data")),
        ("m011 market data", Some("M011 Market data")),
        ("M12", Some("M012 Terminal (0.2.0)")),
        ("v0.2.0", Some("M001 (0.2.0)")),
        ("0.1.0", Some("0.1.0")),
        ("M11 (9.9.9)", None),
        ("M2", None),
        ("Market data", None),
        ("", None),
    ] {
        let answer = mirror.milestone(name)?;
        let found = answer.result.map(|milestone| milestone.title);
        assert_eq!(found.as_deref(), title, "{name}");
    }
    let found = mirror.milestone("M11")?.result.ok_or("no milestone")?;
    assert_eq!(numbers(&found.issues), [3]);
    Ok(())
}

#[test]
fn the_tree_follows_sub_issues_into_other_stores() -> TestResult {
    let root = TempDir::new()?;
    let mut child = issue(2, "[Feature] child");
    child.sub_issues = vec![reference("poimen", 7), reference("elsewhere", 8)];
    let mut parent = issue(1, "[Epic] parent");
    parent.sub_issues = vec![reference("pinax", 2)];
    let mut looping = closed(issue(7, "[PBI] far"), "completed");
    looping.sub_issues = vec![reference("pinax", 1)];
    store(&root.0, "poimen", None, vec![looping])?;
    let mirror = store(&root.0, "pinax", Some(NOW), vec![parent, child])?;

    let answer = mirror.tree(1)?;

    let expected = json!({
        "issue": "gravionlabs/pinax#1", "title": "[Epic] parent", "level": "Epic", "state": "open",
        "sub_issues": [{
            "issue": "gravionlabs/pinax#2", "title": "[Feature] child", "level": "Feature",
            "state": "open",
            "sub_issues": [
                {
                    "issue": "gravionlabs/elsewhere#8", "title": null, "level": null,
                    "state": null, "sub_issues": [],
                },
                {
                    "issue": "gravionlabs/poimen#7", "title": "[PBI] far", "level": "PBI",
                    "state": "closed",
                    "sub_issues": [{
                        "issue": "gravionlabs/pinax#1", "title": "[Epic] parent", "level": "Epic",
                        "state": "open", "sub_issues": [],
                    }],
                },
            ],
        }],
    });
    assert_eq!(serde_json::to_value(&answer.result)?, expected);
    // The other store was never refreshed, so the answer has no age.
    assert_eq!(answer.as_of, None);
    assert_eq!(mirror.tree(99)?.result, None);
    Ok(())
}

#[test]
fn every_answer_carries_the_age_of_the_store() -> TestResult {
    let root = TempDir::new()?;
    let mirror = store(&root.0, "pinax", Some(NOW), vec![pbi(1)])?;
    let as_of = json!("2026-12-20T10:00:00Z");

    for answer in [
        serde_json::to_value(mirror.ready(&ReadyFilter::default())?)?,
        serde_json::to_value(mirror.blocked()?)?,
        serde_json::to_value(mirror.tree(1)?)?,
        serde_json::to_value(mirror.milestone("M1")?)?,
    ] {
        assert_eq!(answer["as_of"], as_of);
    }

    let never = store(&root.0, "new", None, Vec::new())?;
    assert_eq!(never.blocked()?.as_of, None);
    Ok(())
}

fn updated(mut issue: Issue, day: u8) -> Issue {
    issue.updated_at = format!("2026-12-{day:02}T10:00:00Z");
    issue
}

fn listed_numbers(mirror: &Mirror, state: StateFilter, limit: Option<usize>) -> Result<Vec<u64>> {
    let answer = mirror.issues(&IssuesFilter {
        state,
        limit,
        ..IssuesFilter::default()
    })?;
    Ok(answer.result.iter().map(|issue| issue.number).collect())
}

#[test]
fn issues_are_filtered_by_state_and_limited_newest_first() -> TestResult {
    let root = TempDir::new()?;
    let mirror = store(
        &root.0,
        "pinax",
        Some(NOW),
        vec![
            updated(pbi(1), 5),
            updated(closed(pbi(2), "completed"), 9),
            updated(pbi(3), 7),
            updated(pbi(4), 5),
            updated(closed(pbi(5), "not_planned"), 2),
        ],
    )?;

    assert_eq!(listed_numbers(&mirror, StateFilter::Open, None)?, [3, 4, 1]);
    assert_eq!(listed_numbers(&mirror, StateFilter::Closed, None)?, [2, 5]);
    assert_eq!(
        listed_numbers(&mirror, StateFilter::All, None)?,
        [2, 3, 4, 1, 5]
    );
    assert_eq!(listed_numbers(&mirror, StateFilter::All, Some(2))?, [2, 3]);
    assert_eq!(
        listed_numbers(&mirror, StateFilter::Open, Some(9))?,
        [3, 4, 1]
    );
    assert_eq!(
        listed_numbers(&mirror, StateFilter::All, Some(0))?,
        Vec::<u64>::new()
    );
    let defaults = mirror.issues(&IssuesFilter::default())?;
    assert_eq!(defaults.result.len(), 3);
    assert_eq!(defaults.as_of.as_deref(), Some("2026-12-20T10:00:00Z"));
    Ok(())
}

#[test]
fn issues_of_an_empty_store_are_none_and_of_no_age() -> TestResult {
    let root = TempDir::new()?;
    let mirror = store(&root.0, "pinax", None, Vec::new())?;

    let answer = mirror.issues(&IssuesFilter::default())?;

    assert_eq!(answer.result, []);
    assert_eq!(answer.as_of, None);
    Ok(())
}

#[test]
fn issues_carry_their_fields_parent_sub_issue_counts_and_blockers() -> TestResult {
    let root = TempDir::new()?;
    let mut done = closed(pbi(20), "completed");
    done.updated_at = "2026-12-02T10:00:00Z".to_owned();
    store(&root.0, "skills", Some(YESTERDAY), vec![done])?;
    let mut feature = labeled(issue(1, "[Feature] feat: lists"), &["ready", "cli"]);
    feature.body = "text".to_owned();
    feature.author = Some("octocat".to_owned());
    feature.assignees = vec!["hubot".to_owned()];
    feature.milestone = Some("M1".to_owned());
    feature.parent = Some(reference("skills", 7));
    feature.sub_issues = vec![
        reference("pinax", 2),
        reference("pinax", 3),
        reference("pinax", 4),
        reference("skills", 20),
        reference("skills", 99),
    ];
    let feature = blocked_by(
        updated(feature, 9),
        &[
            ("pinax", 2),
            ("pinax", 4),
            ("skills", 99),
            ("other/tool", 5),
        ],
    );
    let mirror = store(
        &root.0,
        "pinax",
        Some(NOW),
        vec![
            feature,
            closed(pbi(2), "completed"),
            closed(pbi(3), "not_planned"),
            pbi(4),
        ],
    )?;

    let answer = mirror.issues(&IssuesFilter {
        state: StateFilter::Open,
        limit: Some(1),
        ..IssuesFilter::default()
    })?;

    assert_eq!(
        serde_json::to_value(&answer.result)?,
        json!([{
            "number": 1,
            "title": "[Feature] feat: lists",
            "level": "Feature",
            "author": "octocat",
            "state": "open",
            "state_reason": null,
            "milestone": "M1",
            "labels": ["cli", "ready"],
            "assignees": ["hubot"],
            "created_at": "2026-12-01T10:00:00Z",
            "updated_at": "2026-12-09T10:00:00Z",
            "closed_at": null,
            "parent": {"repo": "skills", "number": 7},
            "sub_issues": [
                {"repo": "pinax", "number": 2},
                {"repo": "pinax", "number": 3},
                {"repo": "pinax", "number": 4},
                {"repo": "skills", "number": 20},
                {"repo": "skills", "number": 99}
            ],
            "sub_issues_total": 5,
            "sub_issues_completed": 2,
            "blocked_by": [
                {"issue": "other/tool#5", "state": null},
                {"issue": "gravionlabs/pinax#2", "state": "closed"},
                {"issue": "gravionlabs/pinax#4", "state": "open"},
                {"issue": "gravionlabs/skills#99", "state": null}
            ],
            "project_items": []
        }])
    );
    // It read a sub-issue from the older store.
    assert_eq!(answer.as_of.as_deref(), Some("2026-12-19T10:00:00Z"));
    Ok(())
}

#[test]
fn issues_are_read_without_one_query_per_issue() -> TestResult {
    let root = TempDir::new()?;
    let issues = (1..=2000)
        .map(|number| blocked_by(labeled(pbi(number), &["ready"]), &[("pinax", 1)]))
        .collect();
    let mut mirror = store(&root.0, "pinax", Some(NOW), issues)?;
    let statements = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&statements);
    mirror.connection_mut().trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |_: TraceEvent<'_>| {
            counted.fetch_add(1, Ordering::Relaxed);
        }),
    )?;

    let answer = mirror.issues(&IssuesFilter::default())?;

    assert_eq!(answer.result.len(), 2000);
    let statements = statements.load(Ordering::Relaxed);
    assert!((1..20).contains(&statements), "{statements} statements");
    Ok(())
}

fn pull_request(number: u64, state: PullRequestState, updated_at: &str) -> PullRequest {
    PullRequest {
        number,
        node_id: format!("PR_{number}"),
        title: format!("pull request {number}"),
        state,
        is_draft: false,
        head_ref_name: "feat/x".to_owned(),
        base_ref_name: "main".to_owned(),
        author: None,
        author_details: None,
        review_decision: None,
        url: format!("https://github.com/GravionLabs/pinax/pull/{number}"),
        created_at: "2026-12-01T00:00:00Z".to_owned(),
        updated_at: updated_at.to_owned(),
        closed_at: None,
        merged_at: None,
        labels: Vec::new(),
        closes: Vec::new(),
    }
}

#[test]
fn pull_requests_are_filtered_by_state_and_listed_newest_first() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = store(&root.0, "pinax", Some(NOW), Vec::new())?;
    mirror.apply(&Update {
        milestones: None,
        labels: None,
        repository: None,
        issues: Vec::new(),
        comments: Vec::new(),
        pull_requests: vec![
            pull_request(1, PullRequestState::Open, "2026-12-03T00:00:00Z"),
            pull_request(2, PullRequestState::Closed, "2026-12-02T00:00:00Z"),
            pull_request(3, PullRequestState::Merged, "2026-12-04T00:00:00Z"),
            pull_request(4, PullRequestState::Open, "2026-12-03T00:00:00Z"),
        ],
        blockers: BTreeMap::new(),
        replace_all: false,
        recounted: std::collections::BTreeSet::new(),
        removed: std::collections::BTreeSet::new(),
        lists: true,
        state: SyncState::default(),
        refresh: RefreshState {
            last_refresh: Some(NOW),
            ..RefreshState::default()
        },
        stale: Stale::default(),
    })?;
    let numbers = |state, limit| -> Result<Vec<u64>> {
        let filter = PullRequestsFilter {
            state,
            limit,
            ..PullRequestsFilter::default()
        };
        let answer = mirror.pull_requests(&filter)?;
        assert_eq!(answer.as_of.as_deref(), Some("2026-12-20T10:00:00Z"));
        Ok(answer.result.iter().map(|found| found.number).collect())
    };

    assert_eq!(numbers(PullRequestStateFilter::Open, None)?, [4, 1]);
    assert_eq!(numbers(PullRequestStateFilter::Closed, None)?, [3, 2]);
    assert_eq!(numbers(PullRequestStateFilter::Merged, None)?, [3]);
    assert_eq!(numbers(PullRequestStateFilter::All, None)?, [3, 4, 1, 2]);
    assert_eq!(numbers(PullRequestStateFilter::All, Some(2))?, [3, 4]);
    assert_eq!(
        numbers(PullRequestStateFilter::default(), Some(0))?,
        Vec::<u64>::new()
    );
    Ok(())
}

/// A pull request that has something for every filter to match.
fn narrowable(number: u64) -> PullRequest {
    PullRequest {
        is_draft: true,
        author: Some("Octocat".to_owned()),
        labels: ["Bug", "ready"]
            .map(|name| Label {
                id: name.to_owned(),
                name: name.to_owned(),
                color: "000000".to_owned(),
                description: None,
            })
            .to_vec(),
        closes: vec![
            IssueRef {
                repo: "other".to_owned(),
                number: 8,
            },
            IssueRef {
                repo: "pinax".to_owned(),
                number: 7,
            },
        ],
        ..pull_request(number, PullRequestState::Open, "2026-12-03T00:00:00Z")
    }
}

#[test]
fn a_pull_request_matches_when_it_meets_every_filter_that_is_set() {
    let found = narrowable(1);
    let all = PullRequestsFilter::default;
    let labels = |names: &[&str]| PullRequestsFilter {
        labels: names.iter().map(|&name| name.to_owned()).collect(),
        ..all()
    };
    let base = |base: &str| PullRequestsFilter {
        base: Some(base.to_owned()),
        ..all()
    };
    let head = |head: &str| PullRequestsFilter {
        head: Some(head.to_owned()),
        ..all()
    };
    let author = |login: &str| PullRequestsFilter {
        author: Some(login.to_owned()),
        ..all()
    };
    let draft = |draft| PullRequestsFilter {
        draft: Some(draft),
        ..all()
    };
    let closes = |number| PullRequestsFilter {
        closes: Some(number),
        ..all()
    };
    let matches = |filter: PullRequestsFilter| filter.matches(&found, "pinax");

    assert!(matches(all()));
    assert!(matches(labels(&["bug"])));
    assert!(matches(labels(&["BUG", "Ready"])));
    assert!(!matches(labels(&["bug", "docs"])));
    assert!(matches(base("main")));
    assert!(!matches(base("Main")));
    assert!(matches(head("feat/x")));
    assert!(!matches(head("feat/X")));
    assert!(matches(author("octocat")));
    assert!(!matches(author("hubot")));
    assert!(matches(draft(true)));
    assert!(!matches(draft(false)));
    assert!(matches(closes(7)));
    // Issue 8 is one of another repository.
    assert!(!matches(closes(8)));
    let unnamed = PullRequest {
        author: None,
        ..narrowable(2)
    };
    assert!(!author("octocat").matches(&unnamed, "pinax"));

    let together = PullRequestsFilter {
        labels: vec!["bug".to_owned()],
        base: Some("main".to_owned()),
        head: Some("feat/x".to_owned()),
        author: Some("octocat".to_owned()),
        draft: Some(true),
        closes: Some(7),
        ..all()
    };
    assert!(matches(together.clone()));
    assert!(!matches(PullRequestsFilter {
        state: PullRequestStateFilter::Merged,
        ..together.clone()
    }));
    assert!(!matches(PullRequestsFilter {
        base: Some("dev".to_owned()),
        ..together
    }));
}

#[test]
fn the_limit_counts_the_pull_requests_the_filters_leave() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = store(&root.0, "pinax", Some(NOW), Vec::new())?;
    let newer = pull_request(1, PullRequestState::Open, "2026-12-04T00:00:00Z");
    mirror.apply(&Update {
        milestones: None,
        labels: None,
        repository: None,
        issues: Vec::new(),
        comments: Vec::new(),
        pull_requests: vec![newer, narrowable(2), narrowable(3)],
        blockers: BTreeMap::new(),
        replace_all: false,
        recounted: std::collections::BTreeSet::new(),
        removed: std::collections::BTreeSet::new(),
        lists: true,
        state: SyncState::default(),
        refresh: RefreshState::default(),
        stale: Stale::default(),
    })?;

    let answer = mirror.pull_requests(&PullRequestsFilter {
        closes: Some(7),
        limit: Some(1),
        ..PullRequestsFilter::default()
    })?;

    let numbers: Vec<u64> = answer.result.iter().map(|found| found.number).collect();
    assert_eq!(numbers, [3]);
    Ok(())
}
