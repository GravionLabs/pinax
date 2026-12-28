use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Barrier;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, UNIX_EPOCH};
use std::{env, fs, process, thread};

use pinax::{
    Actor, Issue, IssueMilestone, IssueRef, IssuesFilter, Label, Mirror, ProjectItem,
    PullRequestStateFilter, PullRequestsFilter, SearchFilter, State, StateFilter, SyncState,
};

pub(crate) type TestResult = Result<(), Box<dyn Error + Send + Sync>>;

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = env::temp_dir().join(format!(
            "pinax-test-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(root: &Path) -> pinax::Result<Mirror> {
    Mirror::open_in(root, "github.com", "GravionLabs", "pinax")
}

fn reference(repo: &str, number: u64) -> IssueRef {
    IssueRef {
        repo: repo.to_owned(),
        number,
    }
}

fn issue(number: u64) -> Issue {
    Issue {
        number,
        title: "[PBI] feat(store): a store".to_owned(),
        body: "## Overview\n\nText with ümlauts.".to_owned(),
        author: Some("octocat".to_owned()),
        state: State::Closed,
        state_reason: Some("completed".to_owned()),
        milestone: Some("M001".to_owned()),
        labels: vec!["area:store".to_owned(), "size:S".to_owned()],
        assignees: vec!["hubot".to_owned(), "octocat".to_owned()],
        created_at: "2026-12-01T10:00:00Z".to_owned(),
        updated_at: "2026-12-03T10:00:00Z".to_owned(),
        closed_at: Some("2026-12-02T10:00:00Z".to_owned()),
        parent: Some(reference("skills", 2)),
        sub_issues: vec![reference("pinax", 7), reference("poimen", 7)],
        blocked_by: vec![reference("pinax", 3), reference("skills", 12)],
        node_id: Some(format!("I_kw{number}")),
        author_details: Some(actor("U_1", "octocat", Some("The Octocat"), false)),
        milestone_details: Some(IssueMilestone {
            number: 1,
            title: "M001".to_owned(),
            description: Some("First release".to_owned()),
            due_on: Some("2027-01-31T00:00:00Z".to_owned()),
        }),
        label_details: vec![
            Label {
                id: "LA_1".to_owned(),
                name: "area:store".to_owned(),
                color: "d73a4a".to_owned(),
                description: Some("The store".to_owned()),
            },
            Label {
                id: "LA_2".to_owned(),
                name: "size:S".to_owned(),
                color: "ededed".to_owned(),
                description: None,
            },
        ],
        assignee_details: vec![
            actor("BOT_1", "hubot", None, true),
            actor("U_1", "octocat", Some("The Octocat"), false),
        ],
        project_items: vec![
            project_item("GravionLabs", 7, Some("In Progress")),
            project_item("GravionLabs", 17, None),
            project_item("octocat", 7, Some("Todo")),
        ],
    }
}

fn project_item(owner: &str, number: u64, status: Option<&str>) -> ProjectItem {
    ProjectItem {
        owner: owner.to_owned(),
        number,
        status: status.map(str::to_owned),
    }
}

/// Issue `number` as a store has it that did not keep the Projects before.
fn issue_without_projects(number: u64) -> Issue {
    Issue {
        project_items: Vec::new(),
        ..issue(number)
    }
}

fn actor(id: &str, login: &str, name: Option<&str>, is_bot: bool) -> Actor {
    Actor {
        id: id.to_owned(),
        login: login.to_owned(),
        name: name.map(str::to_owned),
        is_bot,
    }
}

#[test]
fn an_issue_is_read_back_after_reopening_the_store() -> TestResult {
    let root = TempDir::new()?;
    open(root.path())?.write_issue(&issue(5))?;

    let mirror = open(root.path())?;

    assert_eq!(mirror.issue(5)?, Some(issue(5)));
    assert_eq!(mirror.issue(6)?, None);
    Ok(())
}

#[test]
fn writing_an_issue_again_replaces_its_lists_and_links() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = open(root.path())?;
    mirror.write_issue(&issue(5))?;
    let changed = Issue {
        title: "No level".to_owned(),
        body: String::new(),
        author: None,
        state: State::Open,
        state_reason: None,
        milestone: None,
        labels: Vec::new(),
        assignees: Vec::new(),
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
        ..issue(5)
    };

    mirror.write_issue(&changed)?;

    assert_eq!(mirror.issue(5)?, Some(changed));
    Ok(())
}

#[test]
fn the_level_is_the_title_prefix_in_brackets() {
    let level = |title: &str| {
        Issue {
            title: title.to_owned(),
            ..issue(1)
        }
        .level()
        .map(str::to_owned)
    };

    assert_eq!(level("[Epic] a"), Some("Epic".to_owned()));
    assert_eq!(level("[PBI] feat(x): y"), Some("PBI".to_owned()));
    assert_eq!(level("fix [PBI]"), None);
    assert_eq!(level("[] empty"), None);
    assert_eq!(level("[open"), None);
}

#[test]
fn the_sync_state_is_empty_at_first_and_then_replaced() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = open(root.path())?;
    assert_eq!(mirror.sync_state()?, SyncState::default());
    let mut state = SyncState {
        since: Some("2026-12-20T00:00:00Z".to_owned()),
        etags: [("issues".to_owned(), "\"a\"".to_owned())].into(),
        last_full_resync: Some("2026-12-19T00:00:00Z".to_owned()),
    };
    mirror.write_sync_state(&state)?;
    state.etags = [("events".to_owned(), "\"b\"".to_owned())].into();

    mirror.write_sync_state(&state)?;

    assert_eq!(open(root.path())?.sync_state()?, state);
    Ok(())
}

#[test]
fn names_that_differ_in_case_share_one_store() -> TestResult {
    let root = TempDir::new()?;
    let upper = Mirror::open_in(root.path(), "GitHub.com", "GRAVIONLABS", "Pinax")?;

    assert_eq!(upper.path(), open(root.path())?.path());
    Ok(())
}

#[test]
fn a_name_that_leaves_the_store_directory_is_refused() -> TestResult {
    let root = TempDir::new()?;

    for name in ["", ".", "..", "a/b", "a\\b", "c:"] {
        let result = Mirror::open_in(root.path(), "github.com", "GravionLabs", name);

        assert!(
            matches!(result, Err(pinax::Error::InvalidName(_))),
            "{name:?}: {result:?}"
        );
    }
    Ok(())
}

#[test]
fn a_newer_schema_is_refused_and_names_both_versions() -> TestResult {
    let root = TempDir::new()?;
    let path = open(root.path())?.path().to_owned();
    rusqlite::Connection::open(&path)?.pragma_update(None, "user_version", 13)?;

    let result = open(root.path());

    let Err(error) = result else {
        return Err("a newer store was opened".into());
    };
    assert_eq!(
        error.to_string(),
        "the store has schema version 13, this pinax supports up to version 12; update pinax"
    );
    Ok(())
}

/// Takes a store back to version 11, before it kept the Projects of an issue.
const TO_VERSION_11: &str = "
    DROP TABLE project_items;
    ALTER TABLE refresh_state DROP COLUMN project_scope;
    PRAGMA user_version = 11;";

#[test]
fn a_store_of_version_11_keeps_its_issues_and_is_due_for_a_full_resync() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = open(root.path())?;
    let path = mirror.path().to_owned();
    mirror.write_issue(&issue(5))?;
    mirror.write_sync_state(&SyncState {
        since: Some("2026-12-20T00:00:00Z".to_owned()),
        etags: [("issues".to_owned(), "\"a\"".to_owned())].into(),
        last_full_resync: Some("2026-12-19T00:00:00Z".to_owned()),
    })?;
    drop(mirror);
    let connection = rusqlite::Connection::open(&path)?;
    connection.execute_batch(TO_VERSION_11)?;
    connection.execute_batch("INSERT INTO refresh_state (id, last_event_id) VALUES (1, 10);")?;
    drop(connection);

    let mut mirror = open(root.path())?;

    assert_eq!(mirror.issue(5)?, Some(issue_without_projects(5)));
    assert!(!mirror.status()?.project_scope_missing);
    let state = mirror.sync_state()?;
    assert_eq!(state.since.as_deref(), Some("2026-12-20T00:00:00Z"));
    assert_eq!(state.last_full_resync, None);
    // The new table takes the items of the resync.
    mirror.write_issue(&issue(5))?;
    assert_eq!(mirror.issue(5)?, Some(issue(5)));
    Ok(())
}

#[test]
fn the_missing_scope_is_kept_and_told_once() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = open(root.path())?;
    assert!(!mirror.status()?.project_scope_missing);
    assert!(!mirror.take_project_scope_notice()?);
    // As a refresh without the scope leaves it.
    rusqlite::Connection::open(mirror.path())?
        .execute_batch("INSERT INTO refresh_state (id, project_scope) VALUES (1, 1);")?;

    assert!(open(root.path())?.status()?.project_scope_missing);
    assert!(open(root.path())?.take_project_scope_notice()?);
    assert!(!open(root.path())?.take_project_scope_notice()?);
    assert!(open(root.path())?.status()?.project_scope_missing);
    Ok(())
}

/// A store as pinax wrote it before it kept the repository itself.
fn store_of_version_10(root: &Path) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    let mut mirror = open(root)?;
    let path = mirror.path().to_owned();
    mirror.write_issue(&issue(5))?;
    mirror.write_sync_state(&SyncState {
        since: Some("2026-12-20T00:00:00Z".to_owned()),
        etags: [("issues".to_owned(), "\"a\"".to_owned())].into(),
        last_full_resync: Some("2026-12-19T00:00:00Z".to_owned()),
    })?;
    drop(mirror);
    let connection = rusqlite::Connection::open(&path)?;
    connection.execute_batch(TO_VERSION_11)?;
    connection.execute_batch("DROP TABLE repository; PRAGMA user_version = 10;")?;
    Ok(path)
}

#[test]
fn a_store_of_version_10_keeps_its_issues_and_is_due_for_a_full_resync() -> TestResult {
    let root = TempDir::new()?;
    store_of_version_10(root.path())?;

    let mirror = open(root.path())?;

    assert_eq!(mirror.issue(5)?, Some(issue_without_projects(5)));
    assert_eq!(mirror.repository()?, None);
    let state = mirror.sync_state()?;
    assert_eq!(state.since.as_deref(), Some("2026-12-20T00:00:00Z"));
    assert_eq!(state.last_full_resync, None);
    Ok(())
}

#[test]
fn a_failed_migration_of_version_10_changes_nothing() -> TestResult {
    let root = TempDir::new()?;
    let path = store_of_version_10(root.path())?;
    // The migration creates this table and fails.
    rusqlite::Connection::open(&path)?.execute_batch("CREATE TABLE repository (x);")?;

    let result = open(root.path());

    assert!(result.is_err(), "{result:?}");
    let connection = rusqlite::Connection::open(&path)?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    assert_eq!(version, 10);
    let resync: String =
        connection.query_row("SELECT last_full_resync FROM sync_state", [], |row| {
            row.get(0)
        })?;
    assert_eq!(resync, "2026-12-19T00:00:00Z");
    Ok(())
}

/// Takes a store back to version 9, before it kept the pull requests.
const TO_VERSION_9: &str = "
    DROP TABLE project_items;
    ALTER TABLE refresh_state DROP COLUMN project_scope;
    DROP TABLE repository;
    DROP TABLE closes;
    DROP TABLE pull_request_label;
    DROP TABLE pull_request;
    PRAGMA user_version = 9;";

#[test]
fn a_store_of_version_9_keeps_its_issues_and_is_due_for_a_full_resync() -> TestResult {
    let root = TempDir::new()?;
    let path = open(root.path())?.path().to_owned();
    let mut mirror = open(root.path())?;
    mirror.write_issue(&issue(5))?;
    mirror.write_sync_state(&SyncState {
        since: Some("2026-12-20T00:00:00Z".to_owned()),
        etags: [("issues".to_owned(), "\"a\"".to_owned())].into(),
        last_full_resync: Some("2026-12-19T00:00:00Z".to_owned()),
    })?;
    drop(mirror);
    rusqlite::Connection::open(&path)?.execute_batch(TO_VERSION_9)?;

    let mirror = open(root.path())?;

    assert_eq!(mirror.issue(5)?, Some(issue_without_projects(5)));
    let all = PullRequestsFilter {
        state: PullRequestStateFilter::All,
        ..PullRequestsFilter::default()
    };
    assert_eq!(mirror.pull_requests(&all)?.result, []);
    let state = mirror.sync_state()?;
    assert_eq!(state.since.as_deref(), Some("2026-12-20T00:00:00Z"));
    assert_eq!(state.last_full_resync, None);
    Ok(())
}

/// A store as pinax wrote it before it kept the details `gh` prints.
fn store_of_version_7(root: &Path) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    let path = open(root)?.path().to_owned();
    let mut mirror = open(root)?;
    mirror.write_issue(&issue(5))?;
    mirror.write_sync_state(&SyncState {
        since: Some("2026-12-20T00:00:00Z".to_owned()),
        etags: [("issues".to_owned(), "\"a\"".to_owned())].into(),
        last_full_resync: Some("2026-12-19T00:00:00Z".to_owned()),
    })?;
    drop(mirror);
    rusqlite::Connection::open(&path)?.execute_batch(TO_VERSION_9)?;
    rusqlite::Connection::open(&path)?.execute_batch(
        "DROP TABLE issue_search;
         ALTER TABLE issue DROP COLUMN node_id;
         ALTER TABLE issue DROP COLUMN author_id;
         ALTER TABLE issue DROP COLUMN author_name;
         ALTER TABLE issue DROP COLUMN author_is_bot;
         ALTER TABLE issue DROP COLUMN milestone_number;
         ALTER TABLE issue DROP COLUMN milestone_description;
         ALTER TABLE issue DROP COLUMN milestone_due_on;
         ALTER TABLE issue_label DROP COLUMN id;
         ALTER TABLE issue_label DROP COLUMN color;
         ALTER TABLE issue_label DROP COLUMN description;
         ALTER TABLE issue_assignee DROP COLUMN id;
         ALTER TABLE issue_assignee DROP COLUMN name;
         ALTER TABLE issue_assignee DROP COLUMN is_bot;
         PRAGMA user_version = 7;",
    )?;
    Ok(path)
}

#[test]
fn a_store_of_version_7_keeps_its_issues_and_is_due_for_a_full_resync() -> TestResult {
    let root = TempDir::new()?;
    store_of_version_7(root.path())?;

    let mirror = open(root.path())?;

    let without_details = Issue {
        node_id: None,
        author_details: None,
        milestone_details: None,
        label_details: Vec::new(),
        assignee_details: Vec::new(),
        project_items: Vec::new(),
        ..issue(5)
    };
    assert_eq!(mirror.issue(5)?, Some(without_details));
    let state = mirror.sync_state()?;
    assert_eq!(state.since.as_deref(), Some("2026-12-20T00:00:00Z"));
    assert_eq!(state.last_full_resync, None);
    Ok(())
}

fn searched(mirror: &Mirror, query: &str) -> pinax::Result<Vec<(u64, String)>> {
    let filter = SearchFilter {
        state: StateFilter::All,
        limit: None,
    };
    Ok(mirror
        .search(query, &filter)?
        .result
        .into_iter()
        .map(|hit| (hit.number, hit.snippet))
        .collect())
}

#[test]
fn a_store_of_version_8_is_migrated_with_its_issues_and_comments_in_the_index() -> TestResult {
    let root = TempDir::new()?;
    let path = open(root.path())?.path().to_owned();
    let mut mirror = open(root.path())?;
    mirror.write_issue(&issue(5))?;
    mirror.write_issue(&Issue {
        title: "[Bug] fix(sync): lost pages".to_owned(),
        body: "Paging stops early.".to_owned(),
        ..issue(6)
    })?;
    drop(mirror);
    rusqlite::Connection::open(&path)?.execute_batch(TO_VERSION_9)?;
    rusqlite::Connection::open(&path)?.execute_batch(
        "DROP TABLE issue_search;
         INSERT INTO comment VALUES
             (2, 6, 'hubot', 'MEMBER', '2026-12-04T10:00:00Z', '2026-12-04T10:00:00Z',
              'Seen with a zebra repository.'),
             (1, 6, 'octocat', 'MEMBER', '2026-12-03T10:00:00Z', '2026-12-03T10:00:00Z',
              'First comment.');
         PRAGMA user_version = 8;",
    )?;

    let mirror = open(root.path())?;

    assert_eq!(
        searched(&mirror, "zebra")?,
        [(
            6,
            "First comment.\nSeen with a **zebra** repository.".to_owned()
        )]
    );
    assert_eq!(
        searched(&mirror, "umlauts")?,
        [(5, "## Overview\n\nText with **ümlauts**.".to_owned())]
    );
    assert_eq!(
        searched(&mirror, "store")?,
        [(5, "[PBI] feat(**store**): a **store**".to_owned())]
    );
    assert_eq!(searched(&mirror, "missing")?, []);
    Ok(())
}

#[test]
fn a_query_that_is_no_fts5_syntax_is_an_invalid_query() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = open(root.path())?;
    mirror.write_issue(&issue(5))?;

    for query in ["\"open", "store AND", "nosuchcolumn: store"] {
        let result = searched(&mirror, query);

        assert!(
            matches!(&result, Err(pinax::Error::InvalidQuery(reason)) if !reason.is_empty()),
            "{query}: {result:?}"
        );
    }
    Ok(())
}

#[test]
fn a_failed_migration_leaves_the_store_at_its_old_version() -> TestResult {
    let root = TempDir::new()?;
    let path = store_of_version_7(root.path())?;
    // Migration 8 adds this column again and fails.
    rusqlite::Connection::open(&path)?
        .execute_batch("ALTER TABLE issue_assignee ADD COLUMN is_bot INTEGER;")?;

    let result = open(root.path());

    assert!(result.is_err(), "{result:?}");
    let connection = rusqlite::Connection::open(&path)?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    assert_eq!(version, 7);
    let added: i64 = connection.query_row(
        "SELECT count(*) FROM pragma_table_info('issue') WHERE name = 'node_id'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(added, 0);
    Ok(())
}

#[test]
fn an_empty_older_store_is_migrated() -> TestResult {
    let root = TempDir::new()?;
    let directory = root.path().join("github.com/gravionlabs/pinax");
    fs::create_dir_all(&directory)?;
    rusqlite::Connection::open(directory.join("store.db"))?.execute_batch("VACUUM")?;

    open(root.path())?.write_issue(&issue(1))?;

    assert_eq!(open(root.path())?.issue(1)?, Some(issue(1)));
    Ok(())
}

#[test]
fn two_writers_that_create_the_store_together_lose_no_row() -> TestResult {
    const ROWS: u64 = 50;
    // Several rounds, because the race is in creating the store.
    for _ in 0..10 {
        let root = TempDir::new()?;
        let barrier = Barrier::new(2);

        thread::scope(|scope| {
            let writers = [0, ROWS].map(|first| {
                let (root, barrier) = (root.path(), &barrier);
                scope.spawn(move || -> pinax::Result<()> {
                    barrier.wait();
                    let mut mirror = open(root)?;
                    for number in first..first + ROWS {
                        mirror.write_issue(&issue(number))?;
                    }
                    Ok(())
                })
            });
            writers.map(thread::ScopedJoinHandle::join)
        })
        .into_iter()
        .try_for_each(|joined| -> TestResult {
            joined.map_err(|_| "a writer panicked")??;
            Ok(())
        })?;

        let mirror = open(root.path())?;
        for number in 0..2 * ROWS {
            assert_eq!(mirror.issue(number)?, Some(issue(number)));
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn the_store_files_are_for_the_owner_only() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new()?;
    let mut mirror = open(root.path())?;
    mirror.write_issue(&issue(1))?;

    for suffix in ["", "-wal", "-shm"] {
        let mut file = mirror.path().as_os_str().to_owned();
        file.push(suffix);
        let mode = fs::metadata(&file)?.permissions().mode();

        assert_eq!(mode & 0o777, 0o600, "{}", file.display());
    }
    Ok(())
}

/// `Mirror::open` reads the environment, which a test cannot change for its own
/// process without `unsafe`: the test below runs this one in a child process.
#[test]
#[ignore = "run by open_uses_the_state_directory_of_the_user"]
fn open_in_child_process() -> TestResult {
    Mirror::open("github.com", "GravionLabs", "pinax")?;
    Ok(())
}

#[test]
fn open_uses_the_state_directory_of_the_user() -> TestResult {
    let root = TempDir::new()?;
    let variable = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "XDG_STATE_HOME"
    };

    let mut child = Command::new(env::current_exe()?);
    // The child inherits nothing that names a store or an account of the machine.
    for (name, _) in env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if ["PINAX_", "GH_", "GITHUB_", "POIMEN_", "HERDR_"]
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        {
            child.env_remove(&name);
        }
    }
    let status = child
        .args(["--exact", "store::open_in_child_process", "--ignored"])
        .env("HOME", root.path())
        .env(variable, root.path())
        .status()?;

    assert!(status.success());
    let store = root
        .path()
        .join("pinax/github.com/gravionlabs/pinax/store.db");
    assert!(store.is_file(), "{}", store.display());
    Ok(())
}

/// Issues 1 to 3: 2 and 3 are sub-issues of 1, and each differs from the others
/// in labels, milestone, assignees and the time of its last change.
fn filtered_store(root: &Path) -> Result<Mirror, Box<dyn Error + Send + Sync>> {
    let mut mirror = open(root)?;
    let one = Issue {
        parent: None,
        labels: vec!["Bug".to_owned()],
        milestone: Some("M001 first".to_owned()),
        assignees: vec!["Octocat".to_owned()],
        updated_at: "2026-12-01T10:00:00Z".to_owned(),
        ..issue(1)
    };
    let two = Issue {
        parent: Some(reference("pinax", 1)),
        labels: vec!["bug".to_owned(), "cli".to_owned()],
        milestone: Some("M002 second".to_owned()),
        assignees: vec!["hubot".to_owned()],
        updated_at: "2026-12-02T10:00:00Z".to_owned(),
        ..issue(2)
    };
    // Its parent is issue 1 of another repository.
    let three = Issue {
        parent: Some(reference("skills", 1)),
        labels: vec!["cli".to_owned()],
        milestone: None,
        assignees: Vec::new(),
        updated_at: "2026-12-03T10:00:00Z".to_owned(),
        ..issue(3)
    };
    for issue in [one, two, three] {
        mirror.write_issue(&issue)?;
    }
    Ok(mirror)
}

#[test]
fn issues_are_filtered_by_label_milestone_assignee_parent_and_change_time() -> TestResult {
    let root = TempDir::new()?;
    let mirror = filtered_store(root.path())?;
    let numbers = |filter: IssuesFilter| -> pinax::Result<Vec<u64>> {
        let filter = IssuesFilter {
            state: StateFilter::All,
            ..filter
        };
        let answer = mirror.issues(&filter)?;
        Ok(answer.result.iter().map(|issue| issue.number).collect())
    };
    let labels = |labels: &[&str]| IssuesFilter {
        labels: labels.iter().map(|&label| label.to_owned()).collect(),
        ..IssuesFilter::default()
    };
    let milestone = |name: &str| IssuesFilter {
        milestone: Some(name.to_owned()),
        ..IssuesFilter::default()
    };
    let assignee = |login: &str| IssuesFilter {
        assignee: Some(login.to_owned()),
        ..IssuesFilter::default()
    };
    let parent = |number| IssuesFilter {
        parent: Some(number),
        ..IssuesFilter::default()
    };
    // 2026-12-02T10:00:00Z
    let second = UNIX_EPOCH + Duration::from_hours(498_946);
    let since = |time| IssuesFilter {
        updated_since: Some(time),
        ..IssuesFilter::default()
    };

    assert_eq!(numbers(labels(&["BUG"]))?, [2, 1]);
    assert_eq!(numbers(labels(&["bug", "Cli"]))?, [2]);
    assert_eq!(numbers(milestone("M1"))?, [1]);
    assert_eq!(numbers(milestone("m002 SECOND"))?, [2]);
    assert_eq!(numbers(milestone("M9"))?, Vec::<u64>::new());
    assert_eq!(numbers(assignee("octocat"))?, [1]);
    assert_eq!(numbers(assignee("nobody"))?, Vec::<u64>::new());
    assert_eq!(numbers(parent(1))?, [2]);
    assert_eq!(numbers(parent(99))?, Vec::<u64>::new());
    assert_eq!(numbers(since(second))?, [3, 2], "exactly at the time");
    assert_eq!(numbers(since(second + Duration::from_millis(1)))?, [3]);
    assert_eq!(numbers(since(second - Duration::from_millis(1)))?, [3, 2]);
    let limited = IssuesFilter {
        limit: Some(1),
        ..labels(&["bug"])
    };
    assert_eq!(numbers(limited)?, [2], "the limit counts what is left");
    Ok(())
}

#[test]
fn issues_with_a_status_filter_are_those_with_a_matching_item() -> TestResult {
    let root = TempDir::new()?;
    let mut mirror = open(root.path())?;
    for (number, status) in [(1, Some("Todo")), (2, Some("Überfällig")), (3, None)] {
        mirror.write_issue(&Issue {
            project_items: vec![project_item("GravionLabs", 17, status)],
            ..issue(number)
        })?;
    }
    mirror.write_issue(&issue_without_projects(4))?;

    let numbers = |status: &str| -> pinax::Result<Vec<u64>> {
        let filter = IssuesFilter {
            state: StateFilter::All,
            status: Some(status.to_owned()),
            ..IssuesFilter::default()
        };
        let answer = mirror.issues(&filter)?;
        Ok(answer.result.iter().map(|issue| issue.number).collect())
    };
    assert_eq!(numbers("tODO")?, [1]);
    assert_eq!(numbers("überfällig")?, [2]);
    assert_eq!(numbers("Done")?, Vec::<u64>::new());
    assert_eq!(numbers("")?, Vec::<u64>::new());
    Ok(())
}

#[test]
fn existing_opens_a_store_and_creates_none() -> TestResult {
    let root = TempDir::new()?;
    let existing = || Mirror::existing_in(root.path(), "github.com", "GravionLabs", "pinax");

    assert!(existing()?.is_none());
    assert_eq!(fs::read_dir(root.path())?.count(), 0);

    let path = open(root.path())?.path().to_owned();
    let found = existing()?.ok_or("the store is there")?;
    assert_eq!(found.path(), path);
    assert!(!found.is_refreshed()?);
    Ok(())
}

#[test]
fn a_store_whose_refresh_lock_is_held_is_not_discarded() -> TestResult {
    let root = TempDir::new()?;
    let path = open(root.path())?.path().to_owned();
    let lock = fs::File::create(path.with_file_name("refresh.lock"))?;
    lock.try_lock()?;

    open(root.path())?.discard_unfilled()?;
    assert!(path.is_file());

    lock.unlock()?;
    open(root.path())?.discard_unfilled()?;
    assert!(!path.parent().is_some_and(Path::exists));
    Ok(())
}
