//! The SQLite store of one repository, shared by all checkouts and worktrees.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::{fmt, io, process, thread};

use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Params, Row, Transaction,
    TransactionBehavior, params,
};
use serde::Serialize;

use crate::labels::{StoredLabel, changed_labels};

const DATABASE_FILE: &str = "store.db";
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
/// Next to the database; a refresh that asks GitHub holds a lock on it.
const REFRESH_LOCK_FILE: &str = "refresh.lock";
const REFRESH_LOCK_POLL: Duration = Duration::from_millis(50);

/// One entry per schema version: entry `n` migrates version `n` to `n + 1`.
/// A released entry never changes; a schema change appends a new one.
const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE issue (
        number       INTEGER PRIMARY KEY,
        title        TEXT NOT NULL,
        level        TEXT,
        body         TEXT NOT NULL,
        author       TEXT,
        state        TEXT NOT NULL CHECK (state IN ('open', 'closed')),
        state_reason TEXT,
        milestone    TEXT,
        created_at   TEXT NOT NULL,
        updated_at   TEXT NOT NULL,
        closed_at    TEXT
    );
    CREATE TABLE issue_label (
        number INTEGER NOT NULL REFERENCES issue ON DELETE CASCADE,
        name   TEXT NOT NULL,
        PRIMARY KEY (number, name)
    );
    CREATE TABLE issue_assignee (
        number INTEGER NOT NULL REFERENCES issue ON DELETE CASCADE,
        login  TEXT NOT NULL,
        PRIMARY KEY (number, login)
    );
    -- Either end of a link may be an issue of another repository of the same owner.
    CREATE TABLE sub_issue (
        parent_repo   TEXT NOT NULL,
        parent_number INTEGER NOT NULL,
        child_repo    TEXT NOT NULL,
        child_number  INTEGER NOT NULL,
        PRIMARY KEY (parent_repo, parent_number, child_repo, child_number)
    );
    CREATE TABLE blocked_by (
        repo           TEXT NOT NULL,
        number         INTEGER NOT NULL,
        blocker_repo   TEXT NOT NULL,
        blocker_number INTEGER NOT NULL,
        PRIMARY KEY (repo, number, blocker_repo, blocker_number)
    );
    CREATE TABLE sync_state (
        id               INTEGER PRIMARY KEY CHECK (id = 1),
        since            TEXT,
        last_full_resync TEXT
    );
    CREATE TABLE etag (
        url  TEXT PRIMARY KEY,
        etag TEXT NOT NULL
    );
",
    "
    CREATE TABLE refresh_state (
        id            INTEGER PRIMARY KEY CHECK (id = 1),
        last_refresh  INTEGER,
        poll_interval INTEGER,
        last_event_id INTEGER
    );
",
    "
    -- No reference to the issue: storing an issue again deletes and inserts its row.
    CREATE TABLE comment (
        id                 INTEGER PRIMARY KEY,
        issue              INTEGER NOT NULL,
        author             TEXT,
        author_association TEXT NOT NULL,
        created_at         TEXT NOT NULL,
        updated_at         TEXT NOT NULL,
        body               TEXT NOT NULL
    );
    CREATE INDEX comment_of_issue ON comment (issue, created_at, id);
    ALTER TABLE refresh_state ADD COLUMN comments_since TEXT;
    -- The next refresh is a full resync, which reads the comments.
    UPDATE sync_state SET last_full_resync = NULL;
",
    "
    -- Issues written through `gh` since they were read; number 0 is all of them.
    -- Ids are never reused, so a refresh removes only the marks it has seen.
    CREATE TABLE stale (
        id     INTEGER PRIMARY KEY AUTOINCREMENT,
        number INTEGER NOT NULL
    );
",
    "
    -- The blockers that open issues have in other repositories, as GitHub
    -- answered. One the token cannot read has no row.
    CREATE TABLE blocker_state (
        repo         TEXT NOT NULL,
        number       INTEGER NOT NULL,
        state        TEXT NOT NULL CHECK (state IN ('open', 'closed')),
        state_reason TEXT,
        updated_at   TEXT NOT NULL,
        etag         TEXT,
        PRIMARY KEY (repo, number)
    );
    -- The next refresh is a full resync, which reads the blockers of other
    -- owners: they were not kept before.
    UPDATE sync_state SET last_full_resync = NULL;
",
    "
    -- Both are NULL for an issue without a parent, which may be an issue of
    -- another repository.
    ALTER TABLE issue ADD COLUMN parent_repo TEXT;
    ALTER TABLE issue ADD COLUMN parent_number INTEGER;
    -- The next refresh is a full resync, which reads the parents.
    UPDATE sync_state SET last_full_resync = NULL;
",
    "
    -- Every refresh asks for the milestones; a new table has no ETag yet.
    CREATE TABLE milestone (
        number        INTEGER PRIMARY KEY,
        title         TEXT NOT NULL,
        description   TEXT,
        state         TEXT NOT NULL CHECK (state IN ('open', 'closed')),
        due_on        TEXT,
        html_url      TEXT NOT NULL,
        open_issues   INTEGER NOT NULL,
        closed_issues INTEGER NOT NULL
    );
",
    "
    -- The details `gh` prints; NULL until a refresh reads them.
    ALTER TABLE issue ADD COLUMN node_id TEXT;
    ALTER TABLE issue ADD COLUMN author_id TEXT;
    ALTER TABLE issue ADD COLUMN author_name TEXT;
    ALTER TABLE issue ADD COLUMN author_is_bot INTEGER;
    ALTER TABLE issue ADD COLUMN milestone_number INTEGER;
    ALTER TABLE issue ADD COLUMN milestone_description TEXT;
    ALTER TABLE issue ADD COLUMN milestone_due_on TEXT;
    ALTER TABLE issue_label ADD COLUMN id TEXT;
    ALTER TABLE issue_label ADD COLUMN color TEXT;
    ALTER TABLE issue_label ADD COLUMN description TEXT;
    ALTER TABLE issue_assignee ADD COLUMN id TEXT;
    ALTER TABLE issue_assignee ADD COLUMN name TEXT;
    ALTER TABLE issue_assignee ADD COLUMN is_bot INTEGER;
    -- The next refresh is a full resync, which reads them.
    UPDATE sync_state SET last_full_resync = NULL;
",
    "
    -- The words of each issue, keyed by its number: its comments are one text,
    -- oldest first. Kept in step with `issue` and `comment` by every write.
    CREATE VIRTUAL TABLE issue_search USING fts5 (title, body, comments);
    INSERT INTO issue_search (rowid, title, body, comments)
        SELECT number, title, body,
            coalesce((SELECT group_concat(c.body, char(10) ORDER BY c.created_at, c.id)
                      FROM comment c WHERE c.issue = issue.number), '')
        FROM issue;
",
    "
    -- Pull requests are kept apart from issues: no issue query reads them.
    CREATE TABLE pull_request (
        number          INTEGER PRIMARY KEY,
        node_id         TEXT NOT NULL,
        title           TEXT NOT NULL,
        state           TEXT NOT NULL CHECK (state IN ('open', 'closed', 'merged')),
        is_draft        INTEGER NOT NULL,
        head_ref_name   TEXT NOT NULL,
        base_ref_name   TEXT NOT NULL,
        author          TEXT,
        author_id       TEXT,
        author_name     TEXT,
        author_is_bot   INTEGER,
        review_decision TEXT,
        url             TEXT NOT NULL,
        created_at      TEXT NOT NULL,
        updated_at      TEXT NOT NULL,
        closed_at       TEXT,
        merged_at       TEXT
    );
    CREATE TABLE pull_request_label (
        number      INTEGER NOT NULL REFERENCES pull_request ON DELETE CASCADE,
        name        TEXT NOT NULL,
        id          TEXT NOT NULL,
        color       TEXT NOT NULL,
        description TEXT,
        PRIMARY KEY (number, name)
    );
    -- The issues a pull request closes when it is merged; the issue may be one
    -- of another repository.
    CREATE TABLE closes (
        number       INTEGER NOT NULL REFERENCES pull_request ON DELETE CASCADE,
        issue_repo   TEXT NOT NULL,
        issue_number INTEGER NOT NULL,
        PRIMARY KEY (number, issue_repo, issue_number)
    );
    -- The next refresh is a full resync, which reads the pull requests.
    UPDATE sync_state SET last_full_resync = NULL;
",
    "
    -- The repository itself, in the case GitHub writes its names.
    CREATE TABLE repository (
        id              INTEGER PRIMARY KEY CHECK (id = 1),
        node_id         TEXT NOT NULL,
        name            TEXT NOT NULL,
        name_with_owner TEXT NOT NULL,
        url             TEXT NOT NULL,
        owner_id        TEXT NOT NULL,
        owner_login     TEXT NOT NULL,
        default_branch  TEXT
    );
    -- The next refresh is a full resync, which reads it.
    UPDATE sync_state SET last_full_resync = NULL;
",
    "
    -- The Projects an issue is in; the status is NULL for an item without one.
    CREATE TABLE project_items (
        number  INTEGER NOT NULL REFERENCES issue ON DELETE CASCADE,
        owner   TEXT NOT NULL,
        project INTEGER NOT NULL,
        status  TEXT,
        PRIMARY KEY (number, owner, project)
    );
    -- Whether the token lacks the scope for them: 0 no, 1 yes, 2 yes and
    -- `pinax status` has said so.
    ALTER TABLE refresh_state ADD COLUMN project_scope INTEGER NOT NULL DEFAULT 0;
    -- The next refresh is a full resync, which reads the items.
    UPDATE sync_state SET last_full_resync = NULL;
",
];

/// Adds the stored issues to the search index, as the last migration does; a
/// `WHERE` clause appended narrows them.
const INDEX_ISSUES: &str = "
    INSERT INTO issue_search (rowid, title, body, comments)
        SELECT number, title, body,
            coalesce((SELECT group_concat(c.body, char(10) ORDER BY c.created_at, c.id)
                      FROM comment c WHERE c.issue = issue.number), '')
        FROM issue";

/// Why the store could not be opened, read or written.
#[derive(Debug)]
pub enum Error {
    /// A host, owner or repository name that cannot be part of the store path.
    InvalidName(String),
    /// Neither the state directory variable nor a home directory is set.
    NoStateDirectory,
    /// The store was written by a newer pinax.
    NewerSchema {
        found: i64,
        supported: i64,
    },
    /// A search query that is not valid FTS5 query syntax, with the reason.
    InvalidQuery(String),
    Io(io::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => {
                write!(f, "invalid host, owner or repository name: {name:?}")
            }
            Self::NoStateDirectory => f.write_str("no state directory for the store"),
            Self::NewerSchema { found, supported } => write!(
                f,
                "the store has schema version {found}, this pinax supports up to version \
                 {supported}; update pinax"
            ),
            Self::InvalidQuery(reason) => write!(f, "invalid search query: {reason}"),
            Self::Io(error) => write!(f, "store file: {error}"),
            Self::Sqlite(error) => write!(f, "store database: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::InvalidName(_)
            | Self::NoStateDirectory
            | Self::NewerSchema { .. }
            | Self::InvalidQuery(_) => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Open,
    Closed,
}

/// An issue of this or another repository.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct IssueRef {
    /// The repository name without the owner; `owner/name` for a blocker of
    /// another owner. Stored in lower case.
    pub repo: String,
    pub number: u64,
}

/// An issue with its links. Timestamps are kept as GitHub sends them (RFC 3339).
/// Lists are read back sorted and without duplicates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: String,
    /// `None` when GitHub names no author.
    pub author: Option<String>,
    pub state: State,
    pub state_reason: Option<String>,
    pub milestone: Option<String>,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub parent: Option<IssueRef>,
    pub sub_issues: Vec<IssueRef>,
    pub blocked_by: Vec<IssueRef>,
    /// The GraphQL node id; `None` until a refresh reads it.
    pub node_id: Option<String>,
    /// The details of `author`, whose login it repeats; `None` without an
    /// author and until a refresh reads them.
    pub author_details: Option<Actor>,
    /// The details of `milestone`, whose title it repeats; `None` without a
    /// milestone and until a refresh reads them.
    pub milestone_details: Option<IssueMilestone>,
    /// The details of `labels` by name; a label without them is left out, one
    /// not in `labels` is not stored.
    pub label_details: Vec<Label>,
    /// The details of `assignees` by login; an assignee without them is left
    /// out, one not in `assignees` is not stored.
    pub assignee_details: Vec<Actor>,
    /// The Projects it is in, by owner and number; empty when the token of the
    /// refresh could not read them.
    pub project_items: Vec<ProjectItem>,
}

/// An issue as an item of a GitHub Project.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ProjectItem {
    /// The login of the user or organization the Project belongs to.
    pub owner: String,
    /// The number of the Project, unique per owner.
    pub number: u64,
    /// The option of the field `Status`; `None` when none is set.
    pub status: Option<String>,
}

/// A label of an issue, as GitHub describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Label {
    /// The GraphQL node id.
    pub id: String,
    pub name: String,
    /// Six hexadecimal digits without `#`, for example `d73a4a`.
    pub color: String,
    pub description: Option<String>,
}

/// A user or bot, as GitHub describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Actor {
    /// The GraphQL node id.
    pub id: String,
    pub login: String,
    /// `None` for a bot and a user without a name.
    pub name: Option<String>,
    pub is_bot: bool,
}

/// The milestone of an issue, as GitHub describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueMilestone {
    pub number: u64,
    pub title: String,
    pub description: Option<String>,
    /// RFC 3339; `None` without a due date.
    pub due_on: Option<String>,
}

impl Issue {
    /// The level of a `[Level] …` title, for example `PBI`.
    #[must_use]
    pub fn level(&self) -> Option<&str> {
        let (level, _) = self.title.strip_prefix('[')?.split_once(']')?;
        (!level.is_empty()).then_some(level)
    }
}

/// The state of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestState {
    Open,
    /// Closed without being merged.
    Closed,
    Merged,
}

/// A pull request of the repository, without its comments, reviews and checks.
/// Timestamps are kept as GitHub sends them (RFC 3339).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullRequest {
    pub number: u64,
    /// The GraphQL node id.
    pub node_id: String,
    pub title: String,
    pub state: PullRequestState,
    pub is_draft: bool,
    /// The branch the changes are on.
    pub head_ref_name: String,
    /// The branch it merges into.
    pub base_ref_name: String,
    /// `None` when GitHub names no author.
    pub author: Option<String>,
    /// The details of `author`, whose login it repeats; `None` without them.
    pub author_details: Option<Actor>,
    /// As GitHub names it: `APPROVED`, `CHANGES_REQUESTED` or
    /// `REVIEW_REQUIRED`; `None` when no review is required.
    pub review_decision: Option<String>,
    pub url: String,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    /// By name.
    pub labels: Vec<Label>,
    /// The issues it closes when merged, named as [`IssueRef::repo`] says;
    /// sorted.
    pub closes: Vec<IssueRef>,
}

/// A milestone of the repository, as GitHub describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MilestoneInfo {
    pub number: u64,
    pub title: String,
    pub description: Option<String>,
    pub state: State,
    /// RFC 3339; `None` without a due date.
    pub due_on: Option<String>,
    pub html_url: String,
    /// As GitHub counts them, with pull requests.
    pub open_issues: u64,
    pub closed_issues: u64,
}

/// The repository, with its names in the case GitHub writes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepositoryInfo {
    /// The GraphQL node id.
    pub id: String,
    pub name: String,
    /// `<owner>/<name>`.
    pub name_with_owner: String,
    pub url: String,
    /// The GraphQL node id of the user or organization.
    pub owner_id: String,
    pub owner_login: String,
    /// `None` for a repository without a branch, or when the token of the
    /// refresh could not read it (it lacks `Contents: read`).
    pub default_branch: Option<String>,
}

/// A comment of an issue. Timestamps are kept as GitHub sends them (RFC 3339).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comment {
    pub id: u64,
    /// The number of the issue.
    pub issue: u64,
    /// `None` when GitHub names no author.
    pub author: Option<String>,
    /// What GitHub says the author is to the repository, for example `MEMBER`.
    pub author_association: String,
    pub created_at: String,
    pub updated_at: String,
    pub body: String,
}

/// How far the copy has followed GitHub.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncState {
    pub since: Option<String>,
    /// `ETag` per request URL.
    pub etags: BTreeMap<String, String>,
    pub last_full_resync: Option<String>,
}

/// What a refresh remembers beside the [`SyncState`].
#[derive(Debug, Clone, Default)]
pub(crate) struct RefreshState {
    /// Seconds since the Unix epoch.
    pub(crate) last_refresh: Option<u64>,
    /// Seconds GitHub asked to wait between requests.
    pub(crate) poll_interval: Option<u64>,
    pub(crate) last_event_id: Option<u64>,
    /// The newest `updated_at` of the comments read.
    pub(crate) comments_since: Option<String>,
    pub(crate) project_scope: ProjectScope,
}

/// Whether the token of the last refresh that read issues could read their
/// Projects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ProjectScope {
    /// It could, or nothing was asked yet.
    #[default]
    Present,
    Missing,
    /// Missing, and the user was told.
    MissingAndTold,
}

impl ProjectScope {
    fn from_sql(value: i64) -> Self {
        match value {
            0 => Self::Present,
            1 => Self::Missing,
            _ => Self::MissingAndTold,
        }
    }

    fn to_sql(self) -> i64 {
        match self {
            Self::Present => 0,
            Self::Missing => 1,
            Self::MissingAndTold => 2,
        }
    }

    /// What a refresh that found the scope `missing`, or not, makes of it: the
    /// user is told again only after the scope was there in between.
    pub(crate) fn after(self, missing: bool) -> Self {
        match (missing, self) {
            (false, _) => Self::Present,
            (true, Self::Present) => Self::Missing,
            (true, known) => known,
        }
    }
}

/// The issues marked as changed since they were last read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stale {
    /// The whole repository is marked.
    pub all: bool,
    pub numbers: BTreeSet<u64>,
    /// The newest mark this holds; 0 without one.
    up_to: i64,
}

impl Stale {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.all && self.numbers.is_empty()
    }
}

/// The state of a blocker in another repository, as a refresh read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockerState {
    pub(crate) state: State,
    pub(crate) state_reason: Option<String>,
    pub(crate) updated_at: String,
    /// Of the request that read it.
    pub(crate) etag: Option<String>,
}

/// What a refresh writes, all or nothing.
#[derive(Debug)]
pub(crate) struct Update {
    pub(crate) issues: Vec<Issue>,
    pub(crate) comments: Vec<Comment>,
    /// With `replace_all` all there are, as `issues`.
    pub(crate) pull_requests: Vec<PullRequest>,
    /// Issues whose `comments` are all there are: every other stored comment of
    /// them is removed.
    pub(crate) recounted: BTreeSet<u64>,
    /// Issues and pull requests GitHub no longer has: their copies are removed,
    /// also what this update holds of them.
    pub(crate) removed: BTreeSet<u64>,
    /// All there are, or `None` when they did not change.
    pub(crate) milestones: Option<Vec<MilestoneInfo>>,
    /// All labels of the repository, or `None` when they did not change.
    pub(crate) labels: Option<Vec<Label>>,
    /// Read with `replace_all` only; `None` keeps the copy.
    pub(crate) repository: Option<RepositoryInfo>,
    /// All there are: every other one is removed.
    pub(crate) blockers: BTreeMap<IssueRef, BlockerState>,
    /// `issues`, `comments` and `pull_requests` are all there are: every other
    /// copy is removed.
    pub(crate) replace_all: bool,
    /// The lists were asked for: only then are `state` and the time, the pause
    /// and the event of `refresh` written.
    pub(crate) lists: bool,
    pub(crate) state: SyncState,
    pub(crate) refresh: RefreshState,
    /// The marks read before the requests, which this update answers.
    pub(crate) stale: Stale,
}

/// Every issue of a store as one point in time.
#[derive(Debug)]
pub(crate) struct Snapshot {
    pub(crate) issues: BTreeMap<u64, Issue>,
    pub(crate) blockers: BTreeMap<IssueRef, BlockerState>,
    /// By number.
    pub(crate) milestones: Vec<MilestoneInfo>,
    /// Seconds since the Unix epoch.
    pub(crate) last_refresh: Option<u64>,
}

/// What [`Mirror::remove`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// The store is gone, with this directory that held all its files.
    Removed(PathBuf),
    /// The repository has no store.
    NoStore,
    /// Nothing was removed: another process refreshes the store.
    Refreshing,
    /// Nothing was removed: another process has the database open, which
    /// keeps Windows from removing it.
    InUse,
}

/// The local copy of one repository.
#[derive(Debug)]
pub struct Mirror {
    connection: Connection,
    root: PathBuf,
    host: String,
    owner: String,
    repo: String,
    path: PathBuf,
    /// Of the database file that was opened, see [`Mirror::is_on_disk`].
    identity: Identity,
}

/// Tells a file from another one at the same path. SQLite holds the database
/// open, so its number is not given to a new file meanwhile.
#[cfg(unix)]
type Identity = (u64, u64);
/// Windows does not remove a file SQLite holds open: it is the same one.
#[cfg(not(unix))]
#[derive(Debug, PartialEq, Eq)]
struct Identity;

#[cfg(unix)]
fn identity(metadata: &fs::Metadata) -> Identity {
    use std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

#[cfg(not(unix))]
fn identity(_: &fs::Metadata) -> Identity {
    Identity
}

/// The `refresh.lock` of a store, held until this is dropped.
pub(crate) struct RefreshLock(File);

impl Drop for RefreshLock {
    fn drop(&mut self) {
        // Closing is not enough: a process that is being spawned has the file
        // too, for a moment, also one that fails to start.
        let _ = self.0.unlock();
    }
}

impl Mirror {
    /// Opens or creates the store below the state directory of the user:
    /// `$XDG_STATE_HOME/pinax` (default `~/.local/state/pinax`) on Unix,
    /// `%LOCALAPPDATA%\pinax` on Windows.
    ///
    /// # Errors
    ///
    /// Fails for an invalid name, without a state directory, for a store with a
    /// newer schema and when the file or database cannot be used.
    pub fn open(host: &str, owner: &str, repo: &str) -> Result<Self> {
        Self::open_in(&state_directory()?, host, owner, repo)
    }

    /// Whether the repository has a store below `root`.
    pub(crate) fn exists_in(root: &Path, host: &str, owner: &str, repo: &str) -> bool {
        let names = (path_segment(host), path_segment(owner), path_segment(repo));
        let (Ok(host), Ok(owner), Ok(repo)) = names else {
            return false;
        };
        root.join(host)
            .join(owner)
            .join(repo)
            .join(DATABASE_FILE)
            .is_file()
    }

    /// Like [`Mirror::open`], with `root` instead of the `pinax` state directory.
    ///
    /// # Errors
    ///
    /// See [`Mirror::open`].
    pub fn open_in(root: &Path, host: &str, owner: &str, repo: &str) -> Result<Self> {
        // GitHub ignores case in these names, so one repository has one store.
        let host = path_segment(host)?;
        let owner = path_segment(owner)?;
        let repo = path_segment(repo)?;
        let directory = root.join(&host).join(&owner).join(&repo);
        fs::create_dir_all(&directory)?;
        let path = directory.join(DATABASE_FILE);
        let identity = identity(&create_private(&path)?.metadata()?);
        Self::connect(root, (host, owner, repo), path, identity)
    }

    /// Opens the store of the repository when it has one, and creates nothing.
    ///
    /// # Errors
    ///
    /// See [`Mirror::open`].
    pub fn existing(host: &str, owner: &str, repo: &str) -> Result<Option<Self>> {
        Self::existing_in(&state_directory()?, host, owner, repo)
    }

    /// Like [`Mirror::existing`], with `root` instead of the `pinax` state
    /// directory.
    ///
    /// # Errors
    ///
    /// See [`Mirror::open`].
    pub fn existing_in(root: &Path, host: &str, owner: &str, repo: &str) -> Result<Option<Self>> {
        let (_, path) = store_path(root, host, owner, repo)?;
        let names = (
            path_segment(host)?,
            path_segment(owner)?,
            path_segment(repo)?,
        );
        let metadata = match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match Self::connect(root, names, path.clone(), identity(&metadata)) {
            // Removed meanwhile.
            Err(_) if !path.is_file() => Ok(None),
            opened => opened.map(Some),
        }
    }

    /// Opens the database file `path`, which exists.
    fn connect(
        root: &Path,
        (host, owner, repo): (String, String, String),
        path: PathBuf,
        identity: Identity,
    ) -> Result<Self> {
        // Never created here: it would not be private.
        let flags = OpenFlags::default().difference(OpenFlags::SQLITE_OPEN_CREATE);
        let mut connection = Connection::open_with_flags(&path, flags)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        // Before anything is changed: a newer store is left as it is.
        supported_version(&connection)?;
        enable_wal(&connection)?;
        connection.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut connection)?;
        Ok(Self {
            connection,
            root: root.to_owned(),
            host,
            owner,
            repo,
            path,
            identity,
        })
    }

    /// Every store below `<state>/<host>/<owner>/` that has a `store.db`, by
    /// repository name. An owner without a store gives none.
    ///
    /// # Errors
    ///
    /// Fails for an invalid name, without a state directory and when a store
    /// cannot be opened.
    pub fn all_of(host: &str, owner: &str) -> Result<Vec<Self>> {
        Self::all_of_in(&state_directory()?, host, owner)
    }

    /// Like [`Mirror::all_of`], with `root` instead of the `pinax` state
    /// directory.
    ///
    /// # Errors
    ///
    /// See [`Mirror::all_of`].
    pub fn all_of_in(root: &Path, host: &str, owner: &str) -> Result<Vec<Self>> {
        store_names(root, host, owner)?
            .iter()
            .filter_map(|name| Self::existing_in(root, host, owner, name).transpose())
            .collect()
    }

    /// Like [`Mirror::all_of`], but each store is opened on its own: one that
    /// cannot be opened is its error instead of that of the whole call. Each
    /// comes with its [`Mirror::full_name`].
    ///
    /// # Errors
    ///
    /// Fails for an invalid name, without a state directory and when the
    /// directory of the owner cannot be read.
    pub fn each_of(host: &str, owner: &str) -> Result<Vec<(String, Result<Self>)>> {
        let root = state_directory()?;
        let owner_segment = path_segment(owner)?;
        Ok(store_names(&root, host, owner)?
            .into_iter()
            .filter_map(|name| {
                let opened = Self::existing_in(&root, host, owner, &name).transpose()?;
                Some((format!("{owner_segment}/{name}"), opened))
            })
            .collect())
    }

    /// Whether a refresh ever filled the store. One that was never refreshed
    /// is no copy of its repository.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read.
    pub fn is_refreshed(&self) -> Result<bool> {
        Ok(self.refresh_state()?.last_refresh.is_some())
    }

    /// Whether the repository has a copy below `root`: a store that was
    /// refreshed, or one that cannot be read and so must not count as empty.
    pub(crate) fn has_copy_in(root: &Path, host: &str, owner: &str, repo: &str) -> bool {
        if !Self::exists_in(root, host, owner, repo) {
            return false;
        }
        let refreshed = Self::existing_in(root, host, owner, repo)
            .and_then(|mirror| mirror.map(|mirror| mirror.is_refreshed()).transpose());
        !matches!(refreshed, Ok(None | Some(false)))
    }

    /// Whether the database file at [`Mirror::path`] is still the one that is
    /// open, and not removed or replaced.
    pub(crate) fn is_on_disk(&self) -> bool {
        fs::metadata(&self.path)
            .is_ok_and(|metadata| metadata.is_file() && identity(&metadata) == self.identity)
    }

    /// Removes the store when no refresh ever filled it, so that a first
    /// refresh that failed leaves no copy behind. It is left as it is while
    /// another refresh holds its `refresh.lock`.
    ///
    /// # Errors
    ///
    /// Fails when the store cannot be read or removed.
    pub fn discard_unfilled(self) -> Result<()> {
        // Asked first without the lock: a filled store is not locked at all.
        if self.is_refreshed()? {
            return Ok(());
        }
        // Held until the store is gone.
        let Some(_lock) = self.lock_refresh(Duration::ZERO) else {
            return Ok(());
        };
        // Another process may have filled or removed it meanwhile.
        if !self.is_on_disk() || self.is_refreshed()? {
            return Ok(());
        }
        let Self {
            connection, path, ..
        } = self;
        // Windows cannot remove an open file.
        drop(connection);
        Ok(remove_store(&path)?)
    }

    /// Removes the store of a repository with all its files, filled or not.
    /// The database is not opened, so a store that cannot be read is removed
    /// too. One that a refresh holds the `refresh.lock` of stays as it is.
    ///
    /// # Errors
    ///
    /// Fails for an invalid name, without a state directory and when a file
    /// cannot be locked or removed. A later call removes what is left then.
    pub fn remove(host: &str, owner: &str, repo: &str) -> Result<Removal> {
        Self::remove_in(&state_directory()?, host, owner, repo)
    }

    /// Like [`Mirror::remove`], with `root` instead of the `pinax` state
    /// directory.
    ///
    /// # Errors
    ///
    /// See [`Mirror::remove`].
    pub fn remove_in(root: &Path, host: &str, owner: &str, repo: &str) -> Result<Removal> {
        let (_, path) = store_path(root, host, owner, repo)?;
        let lock_path = path.with_file_name(REFRESH_LOCK_FILE);
        // The lock without a database is what an interrupted removal left. Any
        // other directory at this place is not a store.
        if !path.is_file() && !lock_path.is_file() {
            return Ok(Removal::NoStore);
        }
        // Held until the store is gone.
        let lock = match lock_file(&lock_path, Duration::ZERO) {
            Ok(Some(lock)) => lock,
            Ok(None) => return Ok(Removal::Refreshing),
            // Another process removed the store meanwhile.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Removal::NoStore),
            Err(error) => return Err(error.into()),
        };
        // Another process removed the store meanwhile, and a refresh may have
        // created it again: that one has a lock of its own.
        let held = identity(&lock.0.metadata()?);
        if !fs::metadata(&lock_path).is_ok_and(|metadata| identity(&metadata) == held) {
            return Ok(Removal::Refreshing);
        }
        match remove_store(&path) {
            Ok(()) => {
                let directory = path.parent().unwrap_or(&path);
                Ok(Removal::Removed(directory.to_owned()))
            }
            Err(error) if is_open_elsewhere(&error) && path.is_file() => Ok(Removal::InUse),
            Err(error) => Err(error.into()),
        }
    }

    /// `owner/repo`, in lower case.
    #[must_use]
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// The database file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stores `issue`, replacing an earlier copy with its parent, labels, assignees,
    /// Project items, sub-issues and blockers.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be written.
    pub fn write_issue(&mut self, issue: &Issue) -> Result<()> {
        let repo = self.repo.clone();
        let transaction = self.write_transaction()?;
        insert_issue(&transaction, &repo, issue)?;
        reindex(&transaction, issue.number)?;
        Ok(transaction.commit()?)
    }

    /// The stored copy of issue `number`, if there is one.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read.
    pub fn issue(&self, number: u64) -> Result<Option<Issue>> {
        // One transaction, so that no writer changes the issue between the queries.
        let transaction = self.connection.unchecked_transaction()?;
        read_issue(&transaction, &self.repo, number)
    }

    /// The stored comments of issue `number`, oldest first.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read.
    pub fn comments(&self, number: u64) -> Result<Vec<Comment>> {
        let comments = self
            .connection
            .prepare(
                "SELECT id, author, author_association, created_at, updated_at, body
                 FROM comment WHERE issue = ?1 ORDER BY created_at, id",
            )?
            .query_map([sql_number(number)?], |row| {
                let id: i64 = row.get(0)?;
                Ok(Comment {
                    id: id.unsigned_abs(),
                    issue: number,
                    author: row.get(1)?,
                    author_association: row.get(2)?,
                    created_at: row.get(3)?,
                    updated_at: row.get(4)?,
                    body: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(comments)
    }

    /// The numbers of the issues whose title, body or comments match the FTS5
    /// `query`, best first by `bm25`, each with a snippet of the match with
    /// `mark` around the matched words; only those in `state` when there is one, at most `limit`.
    pub(crate) fn search_index(
        &self,
        query: &str,
        state: Option<State>,
        limit: Option<usize>,
        mark: &str,
    ) -> Result<Vec<(u64, String)>> {
        let limit = limit.map_or(Ok(-1), |limit| {
            i64::try_from(limit).map_err(|error| {
                Error::from(rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
            })
        })?;
        let mut statement = self.connection.prepare(
            "SELECT s.rowid, snippet(issue_search, -1, ?4, ?4, '…', 16)
             FROM issue_search s JOIN issue i ON i.number = s.rowid
             WHERE issue_search MATCH ?1 AND (?2 IS NULL OR i.state = ?2)
             ORDER BY bm25(issue_search), s.rowid
             LIMIT ?3",
        )?;
        let hits = statement
            .query_map(params![query, state.map(state_name), limit, mark], |row| {
                Ok((row.get::<_, i64>(0)?.unsigned_abs(), row.get(1)?))
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>());
        // The statement is fixed: an error of SQL is one of the query.
        hits.map_err(|error| match error {
            rusqlite::Error::SqliteFailure(failure, Some(reason))
                if failure.code == ErrorCode::Unknown =>
            {
                Error::InvalidQuery(reason)
            }
            error => error.into(),
        })
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot> {
        let transaction = self.connection.unchecked_transaction()?;
        Ok(Snapshot {
            issues: read_issues(&transaction, &self.repo)?,
            blockers: read_blocker_states(&transaction)?,
            milestones: read_milestones(&transaction)?,
            last_refresh: read_last_refresh(&transaction)?,
        })
    }

    /// The stored milestones, by number.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read.
    pub(crate) fn stored_milestones(&self) -> Result<Vec<MilestoneInfo>> {
        read_milestones(&self.connection)
    }

    /// The repository as the last full resync read it; `None` before that.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read.
    pub fn repository(&self) -> Result<Option<RepositoryInfo>> {
        Ok(self
            .connection
            .query_row(
                "SELECT node_id, name, name_with_owner, url, owner_id, owner_login,
                     default_branch
                 FROM repository WHERE id = 1",
                [],
                |row| {
                    Ok(RepositoryInfo {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        name_with_owner: row.get(2)?,
                        url: row.get(3)?,
                        owner_id: row.get(4)?,
                        owner_login: row.get(5)?,
                        default_branch: row.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    /// Replaces the sync state.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be written.
    pub fn write_sync_state(&mut self, state: &SyncState) -> Result<()> {
        let transaction = self.write_transaction()?;
        replace_sync_state(&transaction, state)?;
        Ok(transaction.commit()?)
    }

    /// The sync state; empty for a new store.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read.
    pub fn sync_state(&self) -> Result<SyncState> {
        let transaction = self.connection.unchecked_transaction()?;
        let (since, last_full_resync) = transaction
            .query_row(
                "SELECT since, last_full_resync FROM sync_state WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let etags = transaction
            .prepare("SELECT url, etag FROM etag")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(SyncState {
            since,
            etags,
            last_full_resync,
        })
    }

    /// Marks the issues and pull requests `numbers` as changed on GitHub: the
    /// next refresh reads them again, however young the copy is.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be written.
    pub fn mark_stale(&mut self, numbers: &[u64]) -> Result<()> {
        let transaction = self.write_transaction()?;
        for number in numbers {
            transaction.execute(
                "INSERT INTO stale (number) VALUES (?1)",
                [sql_number(*number)?],
            )?;
        }
        Ok(transaction.commit()?)
    }

    /// Marks the whole repository: the next refresh reads all issues.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be written.
    pub fn mark_all_stale(&mut self) -> Result<()> {
        self.mark_stale(&[0])
    }

    /// The marks no refresh has answered yet.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read.
    pub fn stale(&self) -> Result<Stale> {
        let mut stale = Stale::default();
        let mut statement = self.connection.prepare("SELECT id, number FROM stale")?;
        let marks = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?.unsigned_abs()))
        })?;
        for mark in marks {
            let (id, number) = mark?;
            stale.up_to = stale.up_to.max(id);
            if number == 0 {
                stale.all = true;
            } else {
                stale.numbers.insert(number);
            }
        }
        Ok(stale)
    }

    /// The state directory, and the names of the repository in lower case.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Waits up to `limit` for the lock that one refresh of this store holds at
    /// a time, until the result is dropped or its process dies. `None` when
    /// another one still holds it then, or when the file cannot be used.
    pub(crate) fn lock_refresh(&self, limit: Duration) -> Option<RefreshLock> {
        lock_file(&self.path.with_file_name(REFRESH_LOCK_FILE), limit)
            .ok()
            .flatten()
    }

    /// To watch the statements a query runs.
    #[cfg(test)]
    pub(crate) fn connection_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }

    pub(crate) fn names(&self) -> (&str, &str, &str) {
        (&self.host, &self.owner, &self.repo)
    }

    pub(crate) fn refresh_state(&self) -> Result<RefreshState> {
        let number = |row: &rusqlite::Row<'_>, column| {
            let value: Option<i64> = row.get(column)?;
            Ok::<_, rusqlite::Error>(value.map(i64::unsigned_abs))
        };
        let state = self
            .connection
            .query_row(
                "SELECT last_refresh, poll_interval, last_event_id, comments_since,
                     project_scope
                 FROM refresh_state WHERE id = 1",
                [],
                |row| {
                    Ok(RefreshState {
                        last_refresh: number(row, 0)?,
                        poll_interval: number(row, 1)?,
                        last_event_id: number(row, 2)?,
                        comments_since: row.get(3)?,
                        project_scope: ProjectScope::from_sql(row.get(4)?),
                    })
                },
            )
            .optional()?;
        Ok(state.unwrap_or_default())
    }

    /// Whether to tell the user that the token lacks the scope for the Project
    /// Status: true for the first call after a refresh found it missing, and
    /// again only when it was there in between.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be written.
    pub fn take_project_scope_notice(&mut self) -> Result<bool> {
        let told = self.connection.execute(
            "UPDATE refresh_state SET project_scope = ?1 WHERE project_scope = ?2",
            [
                ProjectScope::MissingAndTold.to_sql(),
                ProjectScope::Missing.to_sql(),
            ],
        )?;
        Ok(told > 0)
    }

    /// The `updated_at` of the stored copy of issue `number`.
    pub(crate) fn updated_at(&self, number: u64) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row(
                "SELECT updated_at FROM issue WHERE number = ?1",
                [sql_number(number)?],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The number of the issue whose stored comments include the one with `id`.
    pub(crate) fn issue_of_comment(&self, id: u64) -> Result<Option<u64>> {
        let issue: Option<i64> = self
            .connection
            .query_row(
                "SELECT issue FROM comment WHERE id = ?1",
                [sql_number(id)?],
                |row| row.get(0),
            )
            .optional()?;
        Ok(issue.map(i64::unsigned_abs))
    }

    /// The `updated_at` of the stored copy of pull request `number`.
    pub(crate) fn pull_request_updated_at(&self, number: u64) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row(
                "SELECT updated_at FROM pull_request WHERE number = ?1",
                [sql_number(number)?],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The number of every stored issue and pull request.
    pub(crate) fn numbers(&self) -> Result<BTreeSet<u64>> {
        let mut statement = self
            .connection
            .prepare("SELECT number FROM issue UNION SELECT number FROM pull_request")?;
        let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
        rows.map(|row| Ok(row?.unsigned_abs())).collect()
    }

    /// The issue of every stored comment, by the id of the comment.
    pub(crate) fn comment_issues(&self) -> Result<BTreeMap<u64, u64>> {
        let mut statement = self.connection.prepare("SELECT id, issue FROM comment")?;
        let rows = statement.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get(1)?)))?;
        rows.map(|row| {
            let (id, issue): (i64, i64) = row?;
            Ok((id.unsigned_abs(), issue.unsigned_abs()))
        })
        .collect()
    }

    /// Every stored pull request by number, and the last refresh in seconds
    /// since the Unix epoch, as one point in time.
    pub(crate) fn pull_request_snapshot(
        &self,
    ) -> Result<(BTreeMap<u64, PullRequest>, Option<u64>)> {
        let transaction = self.connection.unchecked_transaction()?;
        Ok((
            read_pull_requests(&transaction)?,
            read_last_refresh(&transaction)?,
        ))
    }

    pub(crate) fn blocker_states(&self) -> Result<BTreeMap<IssueRef, BlockerState>> {
        read_blocker_states(&self.connection)
    }

    /// The blockers of the open issues, without those of the issues `except`.
    pub(crate) fn open_blockers(&self, except: &BTreeSet<u64>) -> Result<BTreeSet<IssueRef>> {
        let mut statement = self.connection.prepare(
            "SELECT b.number, b.blocker_repo, b.blocker_number
             FROM blocked_by b JOIN issue i ON i.number = b.number
             WHERE b.repo = ?1 AND i.state = 'open'",
        )?;
        let links = statement.query_map([&self.repo], |row| {
            let (number, blocker): (i64, i64) = (row.get(0)?, row.get(2)?);
            let reference = IssueRef {
                repo: row.get(1)?,
                number: blocker.unsigned_abs(),
            };
            Ok((number.unsigned_abs(), reference))
        })?;
        let mut blockers = BTreeSet::new();
        for link in links {
            let (number, blocker) = link?;
            if !except.contains(&number) {
                blockers.insert(blocker);
            }
        }
        Ok(blockers)
    }

    /// The stored issues that are linked to one of the issues `numbers`: as
    /// parent, sub-issue or blocked by it.
    pub(crate) fn linked_to(&self, numbers: &BTreeSet<u64>) -> Result<BTreeSet<u64>> {
        let mut statement = self.connection.prepare(
            "SELECT number FROM issue WHERE number IN (
                 SELECT number FROM blocked_by
                     WHERE repo = ?1 AND blocker_repo = ?1 AND blocker_number = ?2
                 UNION SELECT parent_number FROM sub_issue
                     WHERE parent_repo = ?1 AND child_repo = ?1 AND child_number = ?2
                 UNION SELECT child_number FROM sub_issue
                     WHERE parent_repo = ?1 AND parent_number = ?2 AND child_repo = ?1
                 UNION SELECT number FROM issue
                     WHERE parent_repo = ?1 AND parent_number = ?2
             )",
        )?;
        let mut linked = BTreeSet::new();
        for &number in numbers {
            let rows = statement.query_map(params![self.repo, sql_number(number)?], |row| {
                row.get::<_, i64>(0)
            })?;
            for row in rows {
                linked.insert(row?.unsigned_abs());
            }
        }
        Ok(linked)
    }

    pub(crate) fn apply(&mut self, update: &Update) -> Result<()> {
        let repo = self.repo.clone();
        let transaction = self.write_transaction()?;
        if update.replace_all {
            transaction.execute("DELETE FROM issue", [])?;
            transaction.execute("DELETE FROM comment", [])?;
            transaction.execute("DELETE FROM sub_issue WHERE parent_repo = ?1", [&repo])?;
            transaction.execute("DELETE FROM blocked_by WHERE repo = ?1", [&repo])?;
            // The cascade removes their labels and closed issues.
            transaction.execute("DELETE FROM pull_request", [])?;
        }
        // Before the issues: those just read name the current titles.
        if let Some(milestones) = &update.milestones {
            replace_milestones(&transaction, milestones)?;
        }
        if let Some(repository) = &update.repository {
            replace_repository(&transaction, repository)?;
        }
        // What was read last wins. An incremental refresh reads the labels
        // before the issues, a full resync after them.
        let labels = update.labels.as_deref().unwrap_or_default();
        if !update.replace_all {
            change_labels(&transaction, labels)?;
        }
        for issue in &update.issues {
            insert_issue(&transaction, &repo, issue)?;
        }
        for pull_request in &update.pull_requests {
            insert_pull_request(&transaction, pull_request)?;
        }
        if update.replace_all {
            change_labels(&transaction, labels)?;
        }
        for &number in &update.recounted {
            transaction.execute(DELETE_COMMENTS, [sql_number(number)?])?;
        }
        for comment in &update.comments {
            insert_comment(&transaction, comment)?;
        }
        // After all of the above, which may still name a removed one.
        for &number in &update.removed {
            remove(&transaction, &repo, number)?;
        }
        // After the comments, which are part of the text of their issue.
        if update.replace_all {
            transaction.execute("DELETE FROM issue_search", [])?;
            transaction.execute(INDEX_ISSUES, [])?;
        } else {
            let changed: BTreeSet<u64> = update
                .issues
                .iter()
                .map(|issue| issue.number)
                .chain(update.comments.iter().map(|comment| comment.issue))
                .chain(update.recounted.iter().copied())
                .chain(update.removed.iter().copied())
                .collect();
            for number in changed {
                reindex(&transaction, number)?;
            }
        }
        replace_blocker_states(&transaction, &update.blockers)?;
        if update.lists {
            replace_sync_state(&transaction, &update.state)?;
            let number = |value: Option<u64>| value.map(sql_number).transpose();
            transaction.execute(
                "INSERT OR REPLACE INTO refresh_state
                     (id, last_refresh, poll_interval, last_event_id, comments_since,
                      project_scope)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5)",
                params![
                    number(update.refresh.last_refresh)?,
                    number(update.refresh.poll_interval)?,
                    number(update.refresh.last_event_id)?,
                    update.refresh.comments_since,
                    update.refresh.project_scope.to_sql(),
                ],
            )?;
        } else {
            transaction.execute(
                "UPDATE refresh_state SET project_scope = ?1",
                [update.refresh.project_scope.to_sql()],
            )?;
        }
        transaction.execute("DELETE FROM stale WHERE id <= ?1", [update.stale.up_to])?;
        Ok(transaction.commit()?)
    }

    /// Takes the write lock at once: the busy timeout does not cover a later
    /// upgrade from reading to writing.
    fn write_transaction(&mut self) -> Result<Transaction<'_>> {
        Ok(self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

const SELECT_ISSUE: &str = "SELECT number, title, body, author, state, state_reason,
    milestone, created_at, updated_at, closed_at, parent_repo, parent_number, node_id,
    author_id, author_name, author_is_bot, milestone_number, milestone_description,
    milestone_due_on FROM issue";

/// An issue without its labels, assignees and links to other issues but the
/// parent, from a row of [`SELECT_ISSUE`].
fn issue_from_row(row: &Row<'_>) -> rusqlite::Result<Issue> {
    let author: Option<String> = row.get(3)?;
    let author_details = match (&author, row.get::<_, Option<String>>(13)?) {
        (Some(login), Some(id)) => Some(Actor {
            id,
            login: login.clone(),
            name: row.get(14)?,
            is_bot: row.get::<_, Option<bool>>(15)?.unwrap_or(false),
        }),
        _ => None,
    };
    let milestone: Option<String> = row.get(6)?;
    let milestone_details = match (&milestone, row.get::<_, Option<i64>>(16)?) {
        (Some(title), Some(number)) => Some(IssueMilestone {
            number: number.unsigned_abs(),
            title: title.clone(),
            description: row.get(17)?,
            due_on: row.get(18)?,
        }),
        _ => None,
    };
    Ok(Issue {
        number: row.get::<_, i64>(0)?.unsigned_abs(),
        title: row.get(1)?,
        body: row.get(2)?,
        author,
        state: if row.get::<_, String>(4)? == "open" {
            State::Open
        } else {
            State::Closed
        },
        state_reason: row.get(5)?,
        milestone,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        closed_at: row.get(9)?,
        parent: row
            .get::<_, Option<String>>(10)?
            .zip(row.get::<_, Option<i64>>(11)?)
            .map(|(repo, number)| IssueRef {
                repo,
                number: number.unsigned_abs(),
            }),
        labels: Vec::new(),
        assignees: Vec::new(),
        sub_issues: Vec::new(),
        blocked_by: Vec::new(),
        node_id: row.get(12)?,
        author_details,
        milestone_details,
        label_details: Vec::new(),
        assignee_details: Vec::new(),
        project_items: Vec::new(),
    })
}

const SELECT_LABELS: &str = "SELECT number, name, id, color, description FROM issue_label";
const SELECT_ASSIGNEES: &str = "SELECT number, login, id, name, is_bot FROM issue_assignee";
const SELECT_PROJECT_ITEMS: &str = "SELECT number, owner, project, status FROM project_items";

/// Adds a row of [`SELECT_LABELS`] to `issue`.
fn add_label(issue: &mut Issue, row: &Row<'_>) -> rusqlite::Result<()> {
    let name: String = row.get(1)?;
    if let (Some(id), Some(color)) = (row.get(2)?, row.get(3)?) {
        issue.label_details.push(Label {
            id,
            name: name.clone(),
            color,
            description: row.get(4)?,
        });
    }
    issue.labels.push(name);
    Ok(())
}

/// Adds a row of [`SELECT_ASSIGNEES`] to `issue`.
fn add_assignee(issue: &mut Issue, row: &Row<'_>) -> rusqlite::Result<()> {
    let login: String = row.get(1)?;
    if let Some(id) = row.get(2)? {
        issue.assignee_details.push(Actor {
            id,
            login: login.clone(),
            name: row.get(3)?,
            is_bot: row.get::<_, Option<bool>>(4)?.unwrap_or(false),
        });
    }
    issue.assignees.push(login);
    Ok(())
}

/// Adds a row of [`SELECT_PROJECT_ITEMS`] to `issue`.
fn add_project_item(issue: &mut Issue, row: &Row<'_>) -> rusqlite::Result<()> {
    issue.project_items.push(ProjectItem {
        owner: row.get(1)?,
        number: row.get::<_, i64>(2)?.unsigned_abs(),
        status: row.get(3)?,
    });
    Ok(())
}

/// Every stored issue of the repository `repo`, with one query per table.
fn read_issues(transaction: &Transaction<'_>, repo: &str) -> Result<BTreeMap<u64, Issue>> {
    let mut issues: BTreeMap<u64, Issue> = transaction
        .prepare(SELECT_ISSUE)?
        .query_map([], issue_from_row)?
        .map(|issue| issue.map(|issue| (issue.number, issue)))
        .collect::<rusqlite::Result<_>>()?;
    for_each_of_issue(
        transaction,
        &format!("{SELECT_LABELS} ORDER BY number, name"),
        [],
        &mut issues,
        add_label,
    )?;
    for_each_of_issue(
        transaction,
        &format!("{SELECT_ASSIGNEES} ORDER BY number, login"),
        [],
        &mut issues,
        add_assignee,
    )?;
    for_each_of_issue(
        transaction,
        &format!("{SELECT_PROJECT_ITEMS} ORDER BY number, owner, project"),
        [],
        &mut issues,
        add_project_item,
    )?;
    for_each_of_issue(
        transaction,
        "SELECT parent_number, child_repo, child_number FROM sub_issue
         WHERE parent_repo = ?1 ORDER BY 1, 2, 3",
        [repo],
        &mut issues,
        |issue, row| {
            issue.sub_issues.push(link_from_row(row, 1)?);
            Ok(())
        },
    )?;
    for_each_of_issue(
        transaction,
        "SELECT number, blocker_repo, blocker_number FROM blocked_by
         WHERE repo = ?1 ORDER BY 1, 2, 3",
        [repo],
        &mut issues,
        |issue, row| {
            issue.blocked_by.push(link_from_row(row, 1)?);
            Ok(())
        },
    )?;
    Ok(issues)
}

/// Hands each row of `query`, which starts with an issue number, to `add` with
/// that issue; a row of an issue that is not stored is skipped.
fn for_each_of_issue(
    transaction: &Transaction<'_>,
    query: &str,
    parameters: impl Params,
    issues: &mut BTreeMap<u64, Issue>,
    add: impl Fn(&mut Issue, &Row<'_>) -> rusqlite::Result<()>,
) -> Result<()> {
    let mut statement = transaction.prepare(query)?;
    let mut rows = statement.query(parameters)?;
    while let Some(row) = rows.next()? {
        let number: i64 = row.get(0)?;
        if let Some(issue) = issues.get_mut(&number.unsigned_abs()) {
            add(issue, row)?;
        }
    }
    Ok(())
}

/// The issue named by the repository in `column` and the number after it.
fn link_from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<IssueRef> {
    let number: i64 = row.get(column + 1)?;
    Ok(IssueRef {
        repo: row.get(column)?,
        number: number.unsigned_abs(),
    })
}

/// The stored copy of issue `number` of the repository `repo`.
fn read_issue(transaction: &Transaction<'_>, repo: &str, number: u64) -> Result<Option<Issue>> {
    let key = sql_number(number)?;
    let issue = transaction
        .query_row(
            &format!("{SELECT_ISSUE} WHERE number = ?1"),
            [key],
            issue_from_row,
        )
        .optional()?;
    let Some(mut issue) = issue else {
        return Ok(None);
    };
    for (query, add) in [
        (
            format!("{SELECT_LABELS} WHERE number = ?1 ORDER BY name"),
            add_label as fn(&mut Issue, &Row<'_>) -> rusqlite::Result<()>,
        ),
        (
            format!("{SELECT_ASSIGNEES} WHERE number = ?1 ORDER BY login"),
            add_assignee,
        ),
        (
            format!("{SELECT_PROJECT_ITEMS} WHERE number = ?1 ORDER BY owner, project"),
            add_project_item,
        ),
    ] {
        let mut statement = transaction.prepare(&query)?;
        let mut rows = statement.query([key])?;
        while let Some(row) = rows.next()? {
            add(&mut issue, row)?;
        }
    }
    issue.sub_issues = read_links(
        transaction,
        "SELECT child_repo, child_number FROM sub_issue
         WHERE parent_repo = ?1 AND parent_number = ?2 ORDER BY 1, 2",
        (repo, key),
    )?;
    issue.blocked_by = read_links(
        transaction,
        "SELECT blocker_repo, blocker_number FROM blocked_by
         WHERE repo = ?1 AND number = ?2 ORDER BY 1, 2",
        (repo, key),
    )?;
    Ok(Some(issue))
}

/// Seconds since the Unix epoch; `None` before the first refresh.
fn read_last_refresh(connection: &Connection) -> Result<Option<u64>> {
    let last_refresh: Option<i64> = connection
        .query_row(
            "SELECT last_refresh FROM refresh_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(last_refresh.map(i64::unsigned_abs))
}

fn pull_request_state_name(state: PullRequestState) -> &'static str {
    match state {
        PullRequestState::Open => "open",
        PullRequestState::Closed => "closed",
        PullRequestState::Merged => "merged",
    }
}

/// Every stored pull request with its labels and closed issues, by number.
fn read_pull_requests(connection: &Connection) -> Result<BTreeMap<u64, PullRequest>> {
    let mut pull_requests: BTreeMap<u64, PullRequest> = connection
        .prepare(
            "SELECT number, node_id, title, state, is_draft, head_ref_name, base_ref_name,
                 author, author_id, author_name, author_is_bot, review_decision, url,
                 created_at, updated_at, closed_at, merged_at
             FROM pull_request",
        )?
        .query_map([], |row| {
            let author: Option<String> = row.get(7)?;
            let author_details = match (&author, row.get::<_, Option<String>>(8)?) {
                (Some(login), Some(id)) => Some(Actor {
                    id,
                    login: login.clone(),
                    name: row.get(9)?,
                    is_bot: row.get::<_, Option<bool>>(10)?.unwrap_or(false),
                }),
                _ => None,
            };
            let number = row.get::<_, i64>(0)?.unsigned_abs();
            let pull_request = PullRequest {
                number,
                node_id: row.get(1)?,
                title: row.get(2)?,
                state: match row.get::<_, String>(3)?.as_str() {
                    "open" => PullRequestState::Open,
                    "merged" => PullRequestState::Merged,
                    _ => PullRequestState::Closed,
                },
                is_draft: row.get(4)?,
                head_ref_name: row.get(5)?,
                base_ref_name: row.get(6)?,
                author,
                author_details,
                review_decision: row.get(11)?,
                url: row.get(12)?,
                created_at: row.get(13)?,
                updated_at: row.get(14)?,
                closed_at: row.get(15)?,
                merged_at: row.get(16)?,
                labels: Vec::new(),
                closes: Vec::new(),
            };
            Ok((number, pull_request))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut statement = connection.prepare(
        "SELECT number, name, id, color, description FROM pull_request_label
         ORDER BY number, name",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(pull_request) = pull_requests.get_mut(&row.get::<_, i64>(0)?.unsigned_abs()) {
            pull_request.labels.push(Label {
                name: row.get(1)?,
                id: row.get(2)?,
                color: row.get(3)?,
                description: row.get(4)?,
            });
        }
    }
    let mut statement = connection
        .prepare("SELECT number, issue_repo, issue_number FROM closes ORDER BY 1, 2, 3")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(pull_request) = pull_requests.get_mut(&row.get::<_, i64>(0)?.unsigned_abs()) {
            pull_request.closes.push(link_from_row(row, 1)?);
        }
    }
    Ok(pull_requests)
}

/// Stores `pull_request` in place of an earlier copy.
fn insert_pull_request(transaction: &Transaction<'_>, pull_request: &PullRequest) -> Result<()> {
    let number = sql_number(pull_request.number)?;
    // The cascade removes the labels and closed issues of the earlier copy.
    transaction.execute("DELETE FROM pull_request WHERE number = ?1", [number])?;
    let author = pull_request
        .author
        .as_ref()
        .and(pull_request.author_details.as_ref());
    transaction.execute(
        "INSERT INTO pull_request (number, node_id, title, state, is_draft, head_ref_name,
             base_ref_name, author, author_id, author_name, author_is_bot, review_decision,
             url, created_at, updated_at, closed_at, merged_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            number,
            pull_request.node_id,
            pull_request.title,
            pull_request_state_name(pull_request.state),
            pull_request.is_draft,
            pull_request.head_ref_name,
            pull_request.base_ref_name,
            pull_request.author,
            author.map(|author| &author.id),
            author.and_then(|author| author.name.as_ref()),
            author.map(|author| author.is_bot),
            pull_request.review_decision,
            pull_request.url,
            pull_request.created_at,
            pull_request.updated_at,
            pull_request.closed_at,
            pull_request.merged_at,
        ],
    )?;
    for label in &pull_request.labels {
        transaction.execute(
            "INSERT OR IGNORE INTO pull_request_label (number, name, id, color, description)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![number, label.name, label.id, label.color, label.description],
        )?;
    }
    for issue in &pull_request.closes {
        transaction.execute(
            "INSERT OR IGNORE INTO closes (number, issue_repo, issue_number) VALUES (?1, ?2, ?3)",
            params![
                number,
                issue.repo.to_ascii_lowercase(),
                sql_number(issue.number)?
            ],
        )?;
    }
    Ok(())
}

fn read_blocker_states(connection: &Connection) -> Result<BTreeMap<IssueRef, BlockerState>> {
    let states = connection
        .prepare("SELECT repo, number, state, state_reason, updated_at, etag FROM blocker_state")?
        .query_map([], |row| {
            let number: i64 = row.get(1)?;
            let reference = IssueRef {
                repo: row.get(0)?,
                number: number.unsigned_abs(),
            };
            let state = BlockerState {
                state: if row.get::<_, String>(2)? == "open" {
                    State::Open
                } else {
                    State::Closed
                },
                state_reason: row.get(3)?,
                updated_at: row.get(4)?,
                etag: row.get(5)?,
            };
            Ok((reference, state))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(states)
}

fn replace_blocker_states(
    transaction: &Transaction<'_>,
    states: &BTreeMap<IssueRef, BlockerState>,
) -> Result<()> {
    transaction.execute("DELETE FROM blocker_state", [])?;
    for (reference, blocker) in states {
        transaction.execute(
            "INSERT INTO blocker_state (repo, number, state, state_reason, updated_at, etag)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                reference.repo,
                sql_number(reference.number)?,
                state_name(blocker.state),
                blocker.state_reason,
                blocker.updated_at,
                blocker.etag,
            ],
        )?;
    }
    Ok(())
}

fn read_milestones(connection: &Connection) -> Result<Vec<MilestoneInfo>> {
    let milestones = connection
        .prepare(
            "SELECT number, title, description, state, due_on, html_url, open_issues,
                 closed_issues
             FROM milestone ORDER BY number",
        )?
        .query_map([], |row| {
            Ok(MilestoneInfo {
                number: row.get::<_, i64>(0)?.unsigned_abs(),
                title: row.get(1)?,
                description: row.get(2)?,
                state: if row.get::<_, String>(3)? == "open" {
                    State::Open
                } else {
                    State::Closed
                },
                due_on: row.get(4)?,
                html_url: row.get(5)?,
                open_issues: row.get::<_, i64>(6)?.unsigned_abs(),
                closed_issues: row.get::<_, i64>(7)?.unsigned_abs(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(milestones)
}

/// Stores `milestones` in place of all others. The stored issues name their
/// milestone by title, so a renamed or deleted one is changed in them too: a
/// rename does not change the issues themselves.
fn replace_milestones(transaction: &Transaction<'_>, milestones: &[MilestoneInfo]) -> Result<()> {
    let titles: BTreeMap<u64, &str> = milestones
        .iter()
        .map(|milestone| (milestone.number, milestone.title.as_str()))
        .collect();
    // All issues are looked up before any is changed: titles may be swapped.
    let mut changes = Vec::new();
    for old in read_milestones(transaction)? {
        let title = titles.get(&old.number).copied();
        if title == Some(old.title.as_str()) {
            continue;
        }
        let numbers = transaction
            .prepare("SELECT number FROM issue WHERE milestone = ?1")?
            .query_map([&old.title], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        changes.push((numbers, title));
    }
    for (numbers, title) in changes {
        for number in numbers {
            transaction.execute(
                "UPDATE issue SET milestone = ?1 WHERE number = ?2",
                params![title, number],
            )?;
        }
    }
    transaction.execute("DELETE FROM milestone", [])?;
    for milestone in milestones {
        // An issue that knows the number of its milestone follows it by number.
        transaction.execute(
            "UPDATE issue SET milestone = ?2, milestone_description = ?3, milestone_due_on = ?4
             WHERE milestone_number = ?1",
            params![
                sql_number(milestone.number)?,
                milestone.title,
                milestone.description,
                milestone.due_on,
            ],
        )?;
        transaction.execute(
            "INSERT OR REPLACE INTO milestone (number, title, description, state, due_on,
                 html_url, open_issues, closed_issues)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                sql_number(milestone.number)?,
                milestone.title,
                milestone.description,
                state_name(milestone.state),
                milestone.due_on,
                milestone.html_url,
                sql_number(milestone.open_issues)?,
                sql_number(milestone.closed_issues)?,
            ],
        )?;
    }
    transaction.execute(
        "UPDATE issue SET milestone = NULL, milestone_number = NULL,
             milestone_description = NULL, milestone_due_on = NULL
         WHERE milestone IS NULL
             OR milestone_number NOT IN (SELECT number FROM milestone)",
        [],
    )?;
    Ok(())
}

/// Gives the labels of the stored issues and pull requests the values of
/// `listed`: a renamed, recolored or redescribed label does not change the
/// issues themselves.
fn change_labels(transaction: &Transaction<'_>, listed: &[Label]) -> Result<()> {
    for table in ["issue_label", "pull_request_label"] {
        let stored = transaction
            .prepare(&format!(
                "SELECT DISTINCT id, name, color, description FROM {table}"
            ))?
            .query_map([], |row| {
                Ok(StoredLabel {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    color: row.get(2)?,
                    description: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // The name is part of the key and names may be swapped, so every
        // changed row is taken out before one is written.
        let mut rows = Vec::new();
        for label in changed_labels(listed, &stored) {
            let numbers = transaction
                .prepare(&format!(
                    "DELETE FROM {table} WHERE id = ?1 RETURNING number"
                ))?
                .query_map([&label.id], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.extend(numbers.into_iter().map(|number| (number, label)));
        }
        for (number, label) in rows {
            // A row that still has the name is of a label that lost it.
            transaction.execute(
                &format!(
                    "INSERT OR REPLACE INTO {table} (number, name, id, color, description)
                     VALUES (?1, ?2, ?3, ?4, ?5)"
                ),
                params![number, label.name, label.id, label.color, label.description],
            )?;
        }
    }
    Ok(())
}

fn replace_repository(transaction: &Transaction<'_>, repository: &RepositoryInfo) -> Result<()> {
    transaction.execute(
        "INSERT OR REPLACE INTO repository
             (id, node_id, name, name_with_owner, url, owner_id, owner_login, default_branch)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            repository.id,
            repository.name,
            repository.name_with_owner,
            repository.url,
            repository.owner_id,
            repository.owner_login,
            repository.default_branch,
        ],
    )?;
    Ok(())
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Open => "open",
        State::Closed => "closed",
    }
}

/// Stores `issue` of the repository `repo` in place of an earlier copy.
fn insert_issue(transaction: &Transaction<'_>, repo: &str, issue: &Issue) -> Result<()> {
    let number = sql_number(issue.number)?;
    // The cascade removes the labels, assignees and Project items of the
    // earlier copy.
    transaction.execute("DELETE FROM issue WHERE number = ?1", [number])?;
    let author = issue.author.as_ref().and(issue.author_details.as_ref());
    let milestone = issue
        .milestone
        .as_ref()
        .and(issue.milestone_details.as_ref());
    transaction.execute(
        "INSERT INTO issue (number, title, level, body, author, state, state_reason,
             milestone, created_at, updated_at, closed_at, parent_repo, parent_number,
             node_id, author_id, author_name, author_is_bot, milestone_number,
             milestone_description, milestone_due_on)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
             ?17, ?18, ?19, ?20)",
        params![
            number,
            issue.title,
            issue.level(),
            issue.body,
            issue.author,
            state_name(issue.state),
            issue.state_reason,
            issue.milestone,
            issue.created_at,
            issue.updated_at,
            issue.closed_at,
            issue
                .parent
                .as_ref()
                .map(|parent| parent.repo.to_ascii_lowercase()),
            issue
                .parent
                .as_ref()
                .map(|parent| sql_number(parent.number))
                .transpose()?,
            issue.node_id,
            author.map(|author| &author.id),
            author.and_then(|author| author.name.as_ref()),
            author.map(|author| author.is_bot),
            milestone
                .map(|milestone| sql_number(milestone.number))
                .transpose()?,
            milestone.and_then(|milestone| milestone.description.as_ref()),
            milestone.and_then(|milestone| milestone.due_on.as_ref()),
        ],
    )?;
    for name in &issue.labels {
        let label = issue.label_details.iter().find(|label| &label.name == name);
        transaction.execute(
            "INSERT OR IGNORE INTO issue_label (number, name, id, color, description)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                number,
                name,
                label.map(|label| &label.id),
                label.map(|label| &label.color),
                label.and_then(|label| label.description.as_ref()),
            ],
        )?;
    }
    for login in &issue.assignees {
        let assignee = issue
            .assignee_details
            .iter()
            .find(|assignee| &assignee.login == login);
        transaction.execute(
            "INSERT OR IGNORE INTO issue_assignee (number, login, id, name, is_bot)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                number,
                login,
                assignee.map(|assignee| &assignee.id),
                assignee.and_then(|assignee| assignee.name.as_ref()),
                assignee.map(|assignee| assignee.is_bot),
            ],
        )?;
    }
    for item in &issue.project_items {
        transaction.execute(
            "INSERT OR IGNORE INTO project_items (number, owner, project, status)
             VALUES (?1, ?2, ?3, ?4)",
            params![number, item.owner, sql_number(item.number)?, item.status],
        )?;
    }
    write_links(
        transaction,
        "DELETE FROM sub_issue WHERE parent_repo = ?1 AND parent_number = ?2",
        "INSERT OR IGNORE INTO sub_issue VALUES (?1, ?2, ?3, ?4)",
        (repo, number),
        &issue.sub_issues,
    )?;
    write_links(
        transaction,
        "DELETE FROM blocked_by WHERE repo = ?1 AND number = ?2",
        "INSERT OR IGNORE INTO blocked_by VALUES (?1, ?2, ?3, ?4)",
        (repo, number),
        &issue.blocked_by,
    )?;
    Ok(())
}

/// Removes the comments of one issue.
const DELETE_COMMENTS: &str = "DELETE FROM comment WHERE issue = ?1";

/// Removes the issue or pull request `number` of the repository `repo`, with
/// its comments and every link from or to it. Its entry in the search index
/// goes with [`reindex`].
fn remove(transaction: &Transaction<'_>, repo: &str, number: u64) -> Result<()> {
    let number = sql_number(number)?;
    // The cascades remove the labels, assignees, Project items and closed issues.
    for delete in [
        "DELETE FROM issue WHERE number = ?1",
        "DELETE FROM pull_request WHERE number = ?1",
        DELETE_COMMENTS,
    ] {
        transaction.execute(delete, [number])?;
    }
    for delete in [
        "DELETE FROM sub_issue WHERE parent_repo = ?1 AND parent_number = ?2",
        "DELETE FROM sub_issue WHERE child_repo = ?1 AND child_number = ?2",
        "DELETE FROM blocked_by WHERE repo = ?1 AND number = ?2",
        "DELETE FROM blocked_by WHERE blocker_repo = ?1 AND blocker_number = ?2",
        "DELETE FROM closes WHERE issue_repo = ?1 AND issue_number = ?2",
        "UPDATE issue SET parent_repo = NULL, parent_number = NULL
         WHERE parent_repo = ?1 AND parent_number = ?2",
    ] {
        transaction.execute(delete, params![repo, number])?;
    }
    Ok(())
}

/// Replaces the entry of issue `number` in the search index with its stored
/// copy; without one the entry is removed.
fn reindex(transaction: &Transaction<'_>, number: u64) -> Result<()> {
    let number = sql_number(number)?;
    transaction.execute("DELETE FROM issue_search WHERE rowid = ?1", [number])?;
    transaction.execute(&format!("{INDEX_ISSUES} WHERE number = ?1"), [number])?;
    Ok(())
}

/// Stores `comment` in place of an earlier copy.
fn insert_comment(transaction: &Transaction<'_>, comment: &Comment) -> Result<()> {
    transaction.execute(
        "INSERT OR REPLACE INTO comment
             (id, issue, author, author_association, created_at, updated_at, body)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            sql_number(comment.id)?,
            sql_number(comment.issue)?,
            comment.author,
            comment.author_association,
            comment.created_at,
            comment.updated_at,
            comment.body,
        ],
    )?;
    Ok(())
}

fn replace_sync_state(transaction: &Transaction<'_>, state: &SyncState) -> Result<()> {
    transaction.execute(
        "INSERT OR REPLACE INTO sync_state (id, since, last_full_resync) VALUES (1, ?1, ?2)",
        params![state.since, state.last_full_resync],
    )?;
    transaction.execute("DELETE FROM etag", [])?;
    for (url, etag) in &state.etags {
        transaction.execute("INSERT INTO etag (url, etag) VALUES (?1, ?2)", [url, etag])?;
    }
    Ok(())
}

/// Replaces the links that start at the issue `from`.
fn write_links(
    transaction: &Transaction<'_>,
    delete: &str,
    insert: &str,
    from: (&str, i64),
    targets: &[IssueRef],
) -> Result<()> {
    transaction.execute(delete, params![from.0, from.1])?;
    for target in targets {
        transaction.execute(
            insert,
            params![
                from.0,
                from.1,
                target.repo.to_ascii_lowercase(),
                sql_number(target.number)?
            ],
        )?;
    }
    Ok(())
}

fn read_links(
    transaction: &Transaction<'_>,
    query: &str,
    from: (&str, i64),
) -> Result<Vec<IssueRef>> {
    let links = transaction
        .prepare(query)?
        .query_map(params![from.0, from.1], |row| link_from_row(row, 0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(links)
}

/// SQLite integers are signed.
fn sql_number(number: u64) -> Result<i64> {
    i64::try_from(number)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)).into())
}

/// The names of the repositories of `owner` with a store below `root`, sorted.
/// Opens none of them.
pub(crate) fn store_names(root: &Path, host: &str, owner: &str) -> Result<Vec<String>> {
    let host = path_segment(host)?;
    let owner = path_segment(owner)?;
    let entries = match fs::read_dir(root.join(host).join(owner)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        // A directory that no repository name could have made is not ours.
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if path_segment(&name).is_ok_and(|segment| segment == name)
            && entry.path().join(DATABASE_FILE).is_file()
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// `host/owner/repo` in lower case, and the database file of its store below
/// `root`.
pub(crate) fn store_path(
    root: &Path,
    host: &str,
    owner: &str,
    repo: &str,
) -> Result<(String, PathBuf)> {
    let (host, owner, repo) = (
        path_segment(host)?,
        path_segment(owner)?,
        path_segment(repo)?,
    );
    let path = root
        .join(&host)
        .join(&owner)
        .join(&repo)
        .join(DATABASE_FILE);
    Ok((format!("{host}/{owner}/{repo}"), path))
}

/// Waits up to `limit` for the lock on the file `path`, which is created when
/// it is missing. `None` when another process still holds it then.
fn lock_file(path: &Path, limit: Duration) -> io::Result<Option<RefreshLock>> {
    let file = create_private(path)?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(RefreshLock(file))),
            Err(TryLockError::WouldBlock) => {
                let left = limit.saturating_sub(started.elapsed());
                if left.is_zero() {
                    return Ok(None);
                }
                thread::sleep(left.min(REFRESH_LOCK_POLL));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Removes the database file `path` and the directory of its store. The caller
/// holds the refresh lock and has no connection open.
fn remove_store(path: &Path) -> io::Result<()> {
    // The database first: when another process has it open on Windows, nothing
    // else is removed.
    match fs::remove_file(path) {
        // An interrupted removal got this far.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        removed => removed?,
    }
    path.parent().map_or(Ok(()), fs::remove_dir_all)
}

/// Whether a file could not be removed because a process has it open, which
/// only Windows refuses.
fn is_open_elsewhere(error: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

/// A name as one directory of the store path, in lower case.
fn path_segment(name: &str) -> Result<String> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name == "." || name == ".." || !name.chars().all(allowed) {
        return Err(Error::InvalidName(name.to_owned()));
    }
    Ok(name.to_ascii_lowercase())
}

#[cfg(not(windows))]
pub(crate) fn state_directory() -> Result<PathBuf> {
    // The XDG specification ignores an empty or relative value.
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local").join("state")))
        .filter(|path| path.is_absolute())
        .map(|path| path.join("pinax"))
        .ok_or(Error::NoStateDirectory)
}

#[cfg(windows)]
pub(crate) fn state_directory() -> Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("pinax"))
        .ok_or(Error::NoStateDirectory)
}

/// Opens or creates a file for the owner only. The database is created this way
/// before SQLite would do it with the default mode; SQLite gives the WAL files
/// the mode of the database.
pub(crate) fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Replaces the file `path` with `content`, in one step and for the owner only.
/// Creates no directory.
pub(crate) fn replace_private(path: &Path, content: &[u8]) -> io::Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.{count}", process::id()));
    let new = path.with_file_name(name);
    let written = create_private(&new)
        .and_then(|mut file| {
            // Maybe left by a process that was killed.
            file.set_len(0)?;
            file.write_all(content)
        })
        .and_then(|()| fs::rename(&new, path));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

/// The switch to WAL reports a busy database at once instead of waiting, so two
/// processes that create a store together have to retry.
fn enable_wal(connection: &Connection) -> Result<()> {
    let started = Instant::now();
    loop {
        match connection.pragma_update(None, "journal_mode", "WAL") {
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && started.elapsed() < BUSY_TIMEOUT =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            result => return Ok(result?),
        }
    }
}

/// The schema version of the store, refused when this code does not know it.
fn supported_version(connection: &Connection) -> Result<usize> {
    let found: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let supported = MIGRATIONS.len();
    usize::try_from(found)
        .ok()
        .filter(|version| *version <= supported)
        .ok_or(Error::NewerSchema {
            found,
            supported: i64::try_from(supported).unwrap_or(i64::MAX),
        })
}

fn migrate(connection: &mut Connection) -> Result<()> {
    if supported_version(connection)? == MIGRATIONS.len() {
        return Ok(());
    }
    // Read the version again under the write lock: another process may have migrated.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = supported_version(&transaction)?;
    for (target, migration) in (1_i64..).zip(MIGRATIONS).skip(version) {
        transaction.execute_batch(migration)?;
        transaction.pragma_update(None, "user_version", target)?;
    }
    Ok(transaction.commit()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(number: u64, title: &str, body: &str) -> Issue {
        Issue {
            number,
            title: title.to_owned(),
            body: body.to_owned(),
            author: None,
            state: State::Open,
            state_reason: None,
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            updated_at: "2026-12-01T00:00:00Z".to_owned(),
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

    fn comment(id: u64, issue: u64, created_at: &str, body: &str) -> Comment {
        Comment {
            id,
            issue,
            author: None,
            author_association: "NONE".to_owned(),
            created_at: created_at.to_owned(),
            updated_at: created_at.to_owned(),
            body: body.to_owned(),
        }
    }

    fn update(issues: Vec<Issue>, comments: Vec<Comment>, replace_all: bool) -> Update {
        Update {
            issues,
            comments,
            pull_requests: Vec::new(),
            milestones: None,
            labels: None,
            repository: None,
            blockers: BTreeMap::new(),
            replace_all,
            recounted: BTreeSet::new(),
            removed: BTreeSet::new(),
            lists: true,
            state: SyncState::default(),
            refresh: RefreshState::default(),
            stale: Stale::default(),
        }
    }

    /// Every entry of the search index: number, title, body and comments.
    fn index(mirror: &Mirror) -> rusqlite::Result<Vec<(i64, String, String, String)>> {
        mirror
            .connection
            .prepare("SELECT rowid, title, body, comments FROM issue_search ORDER BY rowid")?
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect()
    }

    fn entry(
        number: i64,
        title: &str,
        body: &str,
        comments: &str,
    ) -> (i64, String, String, String) {
        (
            number,
            title.to_owned(),
            body.to_owned(),
            comments.to_owned(),
        )
    }

    #[test]
    fn all_of_lists_the_stores_of_an_owner_by_name_and_ignores_the_rest()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("pinax-all-of-{}", std::process::id()));
        for name in ["Zeta", "alpha"] {
            Mirror::open_in(&root, "github.com", "O", name)?;
        }
        Mirror::open_in(&root, "github.com", "other", "r")?;
        // Without a database, and a file instead of a directory.
        fs::create_dir_all(root.join("github.com").join("o").join("empty"))?;
        fs::write(root.join("github.com").join("o").join("note.txt"), "x")?;

        let names: Vec<String> = Mirror::all_of_in(&root, "GitHub.com", "O")?
            .iter()
            .map(Mirror::full_name)
            .collect();
        assert_eq!(names, ["o/alpha", "o/zeta"]);
        assert!(Mirror::all_of_in(&root, "github.com", "nobody")?.is_empty());
        assert!(Mirror::all_of_in(&root, "github.com", "../x").is_err());
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn after_every_apply_the_index_holds_exactly_the_issues_and_comments_of_the_store()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("pinax-index-{}", std::process::id()));
        let mut mirror = Mirror::open_in(&root, "github.com", "o", "r")?;

        mirror.apply(&update(
            vec![issue(1, "one", "first body"), issue(2, "two", "")],
            vec![
                comment(11, 1, "2026-12-02T00:00:00Z", "later"),
                comment(10, 1, "2026-12-01T00:00:00Z", "earlier"),
            ],
            true,
        ))?;
        assert_eq!(
            index(&mirror)?,
            [
                entry(1, "one", "first body", "earlier\nlater"),
                entry(2, "two", "", "")
            ]
        );

        // An edited body, a comment of an issue not read again, a new issue.
        mirror.apply(&update(
            vec![issue(1, "one", "edited body"), issue(3, "three", "x")],
            vec![comment(12, 2, "2026-12-03T00:00:00Z", "new comment")],
            false,
        ))?;
        assert_eq!(
            index(&mirror)?,
            [
                entry(1, "one", "edited body", "earlier\nlater"),
                entry(2, "two", "", "new comment"),
                entry(3, "three", "x", "")
            ]
        );

        // An edited comment, and one of an issue the store does not have.
        mirror.apply(&update(
            Vec::new(),
            vec![
                comment(11, 1, "2026-12-02T00:00:00Z", "changed"),
                comment(13, 9, "2026-12-03T00:00:00Z", "orphan"),
            ],
            false,
        ))?;
        assert_eq!(
            index(&mirror)?,
            [
                entry(1, "one", "edited body", "earlier\nchanged"),
                entry(2, "two", "", "new comment"),
                entry(3, "three", "x", "")
            ]
        );

        // All comments of an issue: the others of it go, also when none is left.
        let mut all = update(
            Vec::new(),
            vec![comment(10, 1, "2026-12-01T00:00:00Z", "earlier")],
            false,
        );
        all.recounted = BTreeSet::from([1, 2]);
        mirror.apply(&all)?;
        assert_eq!(
            index(&mirror)?,
            [
                entry(1, "one", "edited body", "earlier"),
                entry(2, "two", "", ""),
                entry(3, "three", "x", "")
            ]
        );

        // A full resync removes what GitHub no longer has.
        mirror.apply(&update(
            vec![issue(3, "three", "y")],
            vec![comment(14, 3, "2026-12-04T00:00:00Z", "only")],
            true,
        ))?;
        assert_eq!(index(&mirror)?, [entry(3, "three", "y", "only")]);

        mirror.write_issue(&issue(3, "renamed", "z"))?;
        assert_eq!(index(&mirror)?, [entry(3, "renamed", "z", "only")]);
        drop(mirror);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_store_of_version_2_keeps_its_issues_and_is_due_for_a_full_resync()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("pinax-migration-{}", std::process::id()));
        let directory = root.join("github.com/o/r");
        fs::create_dir_all(&directory)?;
        let old = Connection::open(directory.join(DATABASE_FILE))?;
        for migration in &MIGRATIONS[..2] {
            old.execute_batch(migration)?;
        }
        old.execute_batch(
            "INSERT INTO issue (number, title, body, state, created_at, updated_at)
             VALUES (7, 'kept', 'text', 'open', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z');
             INSERT INTO sync_state VALUES
                 (1, '2026-12-01T00:00:00Z', '2026-12-19T00:00:00Z');
             PRAGMA user_version = 2;",
        )?;
        drop(old);

        let mirror = Mirror::open_in(&root, "github.com", "o", "r")?;

        assert_eq!(
            mirror.issue(7)?.map(|issue| issue.title),
            Some("kept".to_owned())
        );
        assert_eq!(mirror.comments(7)?, []);
        let state = mirror.sync_state()?;
        assert_eq!(state.since.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert_eq!(state.last_full_resync, None);
        drop(mirror);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_store_of_version_6_keeps_its_issues_and_has_no_milestones_yet()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("pinax-migration-6-{}", std::process::id()));
        let directory = root.join("github.com/o/r");
        fs::create_dir_all(&directory)?;
        let old = Connection::open(directory.join(DATABASE_FILE))?;
        for migration in &MIGRATIONS[..6] {
            old.execute_batch(migration)?;
        }
        old.execute_batch(
            "INSERT INTO issue (number, title, body, state, milestone, created_at, updated_at)
             VALUES (7, 'kept', 'text', 'open', 'M1', '2026-12-01T00:00:00Z',
                 '2026-12-01T00:00:00Z');
             PRAGMA user_version = 6;",
        )?;
        drop(old);

        let mirror = Mirror::open_in(&root, "github.com", "o", "r")?;

        assert_eq!(
            mirror.issue(7)?.and_then(|issue| issue.milestone),
            Some("M1".to_owned())
        );
        assert_eq!(mirror.stored_milestones()?, []);
        drop(mirror);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_store_of_version_4_is_migrated_and_due_for_a_full_resync()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("pinax-migration-4-{}", std::process::id()));
        let directory = root.join("github.com/o/r");
        fs::create_dir_all(&directory)?;
        let old = Connection::open(directory.join(DATABASE_FILE))?;
        for migration in &MIGRATIONS[..4] {
            old.execute_batch(migration)?;
        }
        old.execute_batch(
            "INSERT INTO issue (number, title, body, state, created_at, updated_at)
             VALUES (7, 'kept', 'text', 'open', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z');
             INSERT INTO blocked_by VALUES ('r', 7, 'other', 3);
             INSERT INTO sync_state VALUES
                 (1, '2026-12-01T00:00:00Z', '2026-12-19T00:00:00Z');
             PRAGMA user_version = 4;",
        )?;
        drop(old);

        let mirror = Mirror::open_in(&root, "github.com", "o", "r")?;

        assert_eq!(
            mirror.issue(7)?.map(|issue| issue.blocked_by),
            Some(vec![IssueRef {
                repo: "other".to_owned(),
                number: 3
            }])
        );
        assert_eq!(mirror.blocker_states()?, BTreeMap::new());
        assert_eq!(mirror.sync_state()?.last_full_resync, None);
        drop(mirror);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    /// Generated sequences of updates, checked against a model of what
    /// [`Mirror::apply`] promises.
    ///
    /// proptest records a failing case below
    /// `crates/pinax/proptest-regressions/` and runs it again first: commit
    /// that file.
    mod properties {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, UNIX_EPOCH};

        use proptest::collection::{btree_map, btree_set, vec};
        use proptest::option;
        use proptest::prelude::*;
        use proptest::sample::select;

        use super::*;
        use crate::query::{IssuesFilter, ReadyFilter, ReadyOrder, StateFilter};

        /// Few, so that the test run stays about as long as without them.
        const CASES: u32 = 32;
        /// The repository of the mirror under test.
        const REPO: &str = "r";

        /// A state directory, removed when dropped, also by a failing case.
        struct Root(PathBuf);

        impl Root {
            fn new() -> Self {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                let next = NEXT.fetch_add(1, Ordering::Relaxed);
                let name = format!("pinax-properties-{}-{next}", std::process::id());
                Self(std::env::temp_dir().join(name))
            }

            fn open(&self, repo: &str) -> Result<Mirror> {
                Mirror::open_in(&self.0, "github.com", "o", repo)
            }
        }

        impl Drop for Root {
            fn drop(&mut self) {
                // Best effort: it is below the temporary directory.
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        // Numbers and names come from small sets, so that updates meet what
        // earlier ones stored.

        fn number() -> impl Strategy<Value = u64> {
            1..=6_u64
        }

        fn text() -> impl Strategy<Value = String> {
            "[a-c \n'\"%*é]{0,6}"
        }

        fn word(words: &'static [&'static str]) -> impl Strategy<Value = String> {
            select(words).prop_map(str::to_owned)
        }

        fn time() -> impl Strategy<Value = String> {
            (1..=3_u32).prop_map(|day| format!("2026-12-0{day}T00:00:00Z"))
        }

        fn state() -> impl Strategy<Value = State> {
            select(&[State::Open, State::Closed][..])
        }

        fn reason() -> impl Strategy<Value = Option<String>> {
            option::of(word(&["completed", "not_planned", "duplicate"]))
        }

        fn title() -> impl Strategy<Value = String> {
            let level = word(&["", "[PBI] ", "[Bug] ", "[Feature] ", "[] "]);
            (level, text()).prop_map(|(level, text)| level + &text)
        }

        fn label_name() -> impl Strategy<Value = String> {
            word(&[
                "bug",
                "pbi",
                "ready",
                "needs-decision",
                "decision:x",
                "Ready",
            ])
        }

        fn login() -> impl Strategy<Value = String> {
            word(&["ann", "bob", "Cem"])
        }

        fn milestone_title() -> impl Strategy<Value = String> {
            word(&["M1", "M2 topic", "M003 (v3)"])
        }

        /// The own repository, one with a store, one without and one of another
        /// owner, also in capitals.
        fn issue_ref() -> impl Strategy<Value = IssueRef> {
            let repo = word(&[REPO, "R", "other", "absent", "o2/x"]);
            (repo, number()).prop_map(|(repo, number)| IssueRef { repo, number })
        }

        fn label() -> impl Strategy<Value = Label> {
            (label_name(), text(), option::of(text())).prop_map(|(name, id, description)| Label {
                id,
                name,
                color: "d73a4a".to_owned(),
                description,
            })
        }

        fn actor() -> impl Strategy<Value = Actor> {
            (login(), text(), option::of(text()), any::<bool>()).prop_map(
                |(login, id, name, is_bot)| Actor {
                    id,
                    login,
                    name,
                    is_bot,
                },
            )
        }

        fn project_item() -> impl Strategy<Value = ProjectItem> {
            let status = option::of(word(&["Todo", "Done"]));
            (login(), 1..=2_u64, status).prop_map(|(owner, number, status)| ProjectItem {
                owner,
                number,
                status,
            })
        }

        fn issue_milestone() -> impl Strategy<Value = IssueMilestone> {
            let description = option::of(text());
            (
                1..=3_u64,
                milestone_title(),
                description,
                option::of(time()),
            )
                .prop_map(|(number, title, description, due_on)| IssueMilestone {
                    number,
                    title,
                    description,
                    due_on,
                })
        }

        fn issue() -> impl Strategy<Value = Issue> {
            let content = (
                number(),
                title(),
                text(),
                option::of(login()),
                state(),
                reason(),
                option::of(milestone_title()),
                (time(), time(), option::of(time())),
            );
            let links = (
                option::of(issue_ref()),
                vec(issue_ref(), 0..3),
                vec(issue_ref(), 0..3),
            );
            let lists = (
                vec(label_name(), 0..3),
                vec(login(), 0..3),
                vec(label(), 0..3),
                vec(actor(), 0..3),
                vec(project_item(), 0..3),
            );
            let details = (
                option::of(text()),
                option::of(actor()),
                option::of(issue_milestone()),
            );
            (content, links, lists, details).prop_map(|(content, links, lists, details)| {
                let (number, title, body, author, state, state_reason, milestone, times) = content;
                let (created_at, updated_at, closed_at) = times;
                let (parent, sub_issues, blocked_by) = links;
                let (labels, assignees, label_details, assignee_details, project_items) = lists;
                let (node_id, author_details, milestone_details) = details;
                Issue {
                    number,
                    title,
                    body,
                    author,
                    state,
                    state_reason,
                    milestone,
                    labels,
                    assignees,
                    created_at,
                    updated_at,
                    closed_at,
                    parent,
                    sub_issues,
                    blocked_by,
                    node_id,
                    author_details,
                    milestone_details,
                    label_details,
                    assignee_details,
                    project_items,
                }
            })
        }

        /// A comment stays with its issue, as on GitHub: the id names it.
        fn any_comment() -> impl Strategy<Value = Comment> {
            let association = word(&["MEMBER", "NONE"]);
            let author = option::of(login());
            (
                number(),
                0..3_u64,
                author,
                association,
                time(),
                time(),
                text(),
            )
                .prop_map(
                    |(issue, nth, author, author_association, created_at, updated_at, body)| {
                        Comment {
                            id: issue * 10 + nth,
                            issue,
                            author,
                            author_association,
                            created_at,
                            updated_at,
                            body,
                        }
                    },
                )
        }

        fn pull_request() -> impl Strategy<Value = PullRequest> {
            let states = [
                PullRequestState::Open,
                PullRequestState::Closed,
                PullRequestState::Merged,
            ];
            let content = (
                number(),
                text(),
                title(),
                select(states.to_vec()),
                any::<bool>(),
                (text(), text(), text()),
            );
            let people = (
                option::of(login()),
                option::of(actor()),
                option::of(word(&["APPROVED", "REVIEW_REQUIRED"])),
            );
            let times = (time(), time(), option::of(time()), option::of(time()));
            let lists = (vec(label(), 0..3), vec(issue_ref(), 0..3));
            (content, people, times, lists).prop_map(|(content, people, times, lists)| {
                let (number, node_id, title, state, is_draft, names) = content;
                let (head_ref_name, base_ref_name, url) = names;
                let (author, author_details, review_decision) = people;
                let (created_at, updated_at, closed_at, merged_at) = times;
                let (labels, closes) = lists;
                PullRequest {
                    number,
                    node_id,
                    title,
                    state,
                    is_draft,
                    head_ref_name,
                    base_ref_name,
                    author,
                    author_details,
                    review_decision,
                    url,
                    created_at,
                    updated_at,
                    closed_at,
                    merged_at,
                    labels,
                    closes,
                }
            })
        }

        fn milestone_info() -> impl Strategy<Value = MilestoneInfo> {
            (issue_milestone(), state(), text(), 0..9_u64, 0..9_u64).prop_map(
                |(milestone, state, html_url, open_issues, closed_issues)| MilestoneInfo {
                    number: milestone.number,
                    title: milestone.title,
                    description: milestone.description,
                    state,
                    due_on: milestone.due_on,
                    html_url,
                    open_issues,
                    closed_issues,
                },
            )
        }

        fn repository() -> impl Strategy<Value = RepositoryInfo> {
            (text(), text(), option::of(text())).prop_map(|(id, name, default_branch)| {
                RepositoryInfo {
                    id,
                    name_with_owner: format!("o/{name}"),
                    url: name.clone(),
                    name,
                    owner_id: "1".to_owned(),
                    owner_login: "o".to_owned(),
                    default_branch,
                }
            })
        }

        fn blocker_state() -> impl Strategy<Value = BlockerState> {
            (state(), reason(), time(), option::of(text())).prop_map(
                |(state, state_reason, updated_at, etag)| BlockerState {
                    state,
                    state_reason,
                    updated_at,
                    etag,
                },
            )
        }

        fn sync_state() -> impl Strategy<Value = SyncState> {
            let etags = btree_map(text(), text(), 0..3);
            (option::of(time()), etags, option::of(time())).prop_map(
                |(since, etags, last_full_resync)| SyncState {
                    since,
                    etags,
                    last_full_resync,
                },
            )
        }

        fn refresh_state() -> impl Strategy<Value = RefreshState> {
            let scopes = [
                ProjectScope::Present,
                ProjectScope::Missing,
                ProjectScope::MissingAndTold,
            ];
            let number = || option::of(0..100_u64);
            let since = option::of(time());
            (number(), number(), number(), since, select(scopes.to_vec())).prop_map(
                |(last_refresh, poll_interval, last_event_id, comments_since, project_scope)| {
                    RefreshState {
                        last_refresh,
                        poll_interval,
                        last_event_id,
                        comments_since,
                        project_scope,
                    }
                },
            )
        }

        fn stale() -> impl Strategy<Value = Stale> {
            (any::<bool>(), btree_set(number(), 0..3), 0..5_i64).prop_map(
                |(all, numbers, up_to)| Stale {
                    all,
                    numbers,
                    up_to,
                },
            )
        }

        fn any_update(replace_all: impl Strategy<Value = bool>) -> impl Strategy<Value = Update> {
            (
                vec(issue(), 0..4),
                vec(any_comment(), 0..5),
                vec(pull_request(), 0..3),
                (btree_set(number(), 0..3), btree_set(number(), 0..3)),
                option::of(vec(milestone_info(), 0..3)),
                option::of(repository()),
                btree_map(issue_ref(), blocker_state(), 0..3),
                replace_all,
                any::<bool>(),
                sync_state(),
                refresh_state(),
                stale(),
            )
                .prop_map(
                    |(
                        issues,
                        comments,
                        pull_requests,
                        (recounted, removed),
                        milestones,
                        repository,
                        blockers,
                        replace_all,
                        lists,
                        state,
                        refresh,
                        stale,
                    )| Update {
                        issues,
                        comments,
                        pull_requests,
                        recounted,
                        removed,
                        milestones,
                        labels: None,
                        repository,
                        blockers,
                        replace_all,
                        lists,
                        state,
                        refresh,
                        stale,
                    },
                )
        }

        fn updates(count: std::ops::Range<usize>) -> impl Strategy<Value = Vec<Update>> {
            vec(any_update(prop::bool::weighted(0.2)), count)
        }

        /// What the store must hold after the updates it was given.
        #[derive(Debug, Default)]
        struct Model {
            issues: BTreeMap<u64, Issue>,
            comments: BTreeMap<u64, Comment>,
            pull_requests: BTreeMap<u64, PullRequest>,
            milestones: BTreeMap<u64, MilestoneInfo>,
            repository: Option<RepositoryInfo>,
            blockers: BTreeMap<IssueRef, BlockerState>,
            state: SyncState,
            /// `None` until an update with the lists.
            refresh: Option<RefreshState>,
        }

        impl Model {
            fn apply(&mut self, update: &Update) {
                if update.replace_all {
                    self.issues.clear();
                    self.comments.clear();
                    self.pull_requests.clear();
                }
                if let Some(milestones) = &update.milestones {
                    self.replace_milestones(milestones);
                }
                for issue in &update.issues {
                    self.issues.insert(issue.number, stored_issue(issue));
                }
                for pull_request in &update.pull_requests {
                    self.pull_requests
                        .insert(pull_request.number, stored_pull_request(pull_request));
                }
                self.comments
                    .retain(|_, comment| !update.recounted.contains(&comment.issue));
                for comment in &update.comments {
                    self.comments.insert(comment.id, comment.clone());
                }
                for &number in &update.removed {
                    self.remove(number);
                }
                if let Some(repository) = &update.repository {
                    self.repository = Some(repository.clone());
                }
                self.blockers.clone_from(&update.blockers);
                if update.lists {
                    self.state = update.state.clone();
                    self.refresh = Some(update.refresh.clone());
                } else if let Some(refresh) = &mut self.refresh {
                    refresh.project_scope = update.refresh.project_scope;
                }
            }

            /// The stored issues follow their milestone by its earlier title
            /// and by its number; one without a milestone left loses it.
            fn replace_milestones(&mut self, milestones: &[MilestoneInfo]) {
                let new: BTreeMap<u64, MilestoneInfo> = milestones
                    .iter()
                    .map(|milestone| (milestone.number, milestone.clone()))
                    .collect();
                let before: Vec<(u64, Option<String>)> = self
                    .issues
                    .values()
                    .map(|issue| (issue.number, issue.milestone.clone()))
                    .collect();
                for old in self.milestones.values() {
                    let title = new.get(&old.number).map(|milestone| &milestone.title);
                    if title == Some(&old.title) {
                        continue;
                    }
                    for (number, milestone) in &before {
                        if milestone.as_ref() == Some(&old.title)
                            && let Some(issue) = self.issues.get_mut(number)
                        {
                            issue.milestone = title.cloned();
                        }
                    }
                }
                for milestone in milestones {
                    for issue in self.issues.values_mut() {
                        if let Some(details) = &mut issue.milestone_details
                            && details.number == milestone.number
                        {
                            issue.milestone = Some(milestone.title.clone());
                            details.description.clone_from(&milestone.description);
                            details.due_on.clone_from(&milestone.due_on);
                        }
                    }
                }
                for issue in self.issues.values_mut() {
                    let gone = match &issue.milestone_details {
                        Some(details) => !new.contains_key(&details.number),
                        None => new.is_empty(),
                    };
                    if gone {
                        issue.milestone = None;
                    }
                    match (&issue.milestone, &mut issue.milestone_details) {
                        (Some(title), Some(details)) => details.title.clone_from(title),
                        _ => issue.milestone_details = None,
                    }
                }
                self.milestones = new;
            }

            fn remove(&mut self, number: u64) {
                let removed = IssueRef {
                    repo: REPO.to_owned(),
                    number,
                };
                self.issues.remove(&number);
                self.pull_requests.remove(&number);
                self.comments.retain(|_, comment| comment.issue != number);
                for issue in self.issues.values_mut() {
                    issue.sub_issues.retain(|link| *link != removed);
                    issue.blocked_by.retain(|link| *link != removed);
                    if issue.parent.as_ref() == Some(&removed) {
                        issue.parent = None;
                    }
                }
                for pull_request in self.pull_requests.values_mut() {
                    pull_request.closes.retain(|link| *link != removed);
                }
            }

            /// The search index the store must have.
            fn index(&self) -> Vec<(i64, String, String, String)> {
                self.issues
                    .values()
                    .map(|issue| {
                        let mut comments: Vec<&Comment> = self
                            .comments
                            .values()
                            .filter(|comment| comment.issue == issue.number)
                            .collect();
                        comments.sort_by_key(|comment| (&comment.created_at, comment.id));
                        let bodies: Vec<&str> =
                            comments.iter().map(|comment| &*comment.body).collect();
                        entry(
                            issue.number.cast_signed(),
                            &issue.title,
                            &issue.body,
                            &bodies.join("\n"),
                        )
                    })
                    .collect()
            }
        }

        fn stored_links(links: &[IssueRef]) -> Vec<IssueRef> {
            let links: BTreeSet<IssueRef> = links.iter().map(stored_link).collect();
            links.into_iter().collect()
        }

        fn stored_link(link: &IssueRef) -> IssueRef {
            IssueRef {
                repo: link.repo.to_ascii_lowercase(),
                number: link.number,
            }
        }

        /// The first of each key, in the order of the keys.
        fn first_by<T: Clone, K: Ord>(items: &[T], key: impl Fn(&T) -> K) -> Vec<T> {
            let mut first = BTreeMap::new();
            for item in items {
                first.entry(key(item)).or_insert_with(|| item.clone());
            }
            first.into_values().collect()
        }

        /// `issue` as the store gives it back.
        fn stored_issue(issue: &Issue) -> Issue {
            let mut stored = issue.clone();
            stored.labels = first_by(&issue.labels, String::clone);
            stored.assignees = first_by(&issue.assignees, String::clone);
            stored.label_details = stored
                .labels
                .iter()
                .filter_map(|name| issue.label_details.iter().find(|l| l.name == *name))
                .cloned()
                .collect();
            stored.assignee_details = stored
                .assignees
                .iter()
                .filter_map(|login| issue.assignee_details.iter().find(|a| a.login == *login))
                .cloned()
                .collect();
            stored.project_items = first_by(&issue.project_items, |item| {
                (item.owner.clone(), item.number)
            });
            stored.parent = issue.parent.as_ref().map(stored_link);
            stored.sub_issues = stored_links(&issue.sub_issues);
            stored.blocked_by = stored_links(&issue.blocked_by);
            stored.author_details = issue.author.as_ref().and_then(|author| {
                issue.author_details.clone().map(|details| Actor {
                    login: author.clone(),
                    ..details
                })
            });
            stored.milestone_details = issue.milestone.as_ref().and_then(|title| {
                issue
                    .milestone_details
                    .clone()
                    .map(|details| IssueMilestone {
                        title: title.clone(),
                        ..details
                    })
            });
            stored
        }

        /// `pull_request` as the store gives it back.
        fn stored_pull_request(pull_request: &PullRequest) -> PullRequest {
            let mut stored = pull_request.clone();
            stored.labels = first_by(&pull_request.labels, |label| label.name.clone());
            stored.closes = stored_links(&pull_request.closes);
            stored.author_details = pull_request.author.as_ref().and_then(|author| {
                pull_request.author_details.clone().map(|details| Actor {
                    login: author.clone(),
                    ..details
                })
            });
            stored
        }

        /// Every row of the comment table.
        fn comment_rows(mirror: &Mirror) -> rusqlite::Result<Vec<Comment>> {
            mirror
                .connection
                .prepare(
                    "SELECT id, issue, author, author_association, created_at, updated_at, body
                     FROM comment ORDER BY id",
                )?
                .query_map([], |row| {
                    Ok(Comment {
                        id: row.get::<_, i64>(0)?.unsigned_abs(),
                        issue: row.get::<_, i64>(1)?.unsigned_abs(),
                        author: row.get(2)?,
                        author_association: row.get(3)?,
                        created_at: row.get(4)?,
                        updated_at: row.get(5)?,
                        body: row.get(6)?,
                    })
                })?
                .collect()
        }

        /// The tables with a row that no stored issue or pull request owns.
        fn tables_with_orphans(mirror: &Mirror) -> rusqlite::Result<Vec<&'static str>> {
            let issue = "number NOT IN (SELECT number FROM issue)";
            let pull_request = "number NOT IN (SELECT number FROM pull_request)";
            let parent = "parent_repo <> 'r' OR parent_number NOT IN (SELECT number FROM issue)";
            let blocked = "repo <> 'r' OR number NOT IN (SELECT number FROM issue)";
            let mut tables = Vec::new();
            for (table, orphan) in [
                ("issue_label", issue),
                ("issue_assignee", issue),
                ("project_items", issue),
                ("sub_issue", parent),
                ("blocked_by", blocked),
                ("pull_request_label", pull_request),
                ("closes", pull_request),
            ] {
                let query = format!("SELECT count(*) FROM {table} WHERE {orphan}");
                let count: i64 = mirror.connection.query_row(&query, [], |row| row.get(0))?;
                if count > 0 {
                    tables.push(table);
                }
            }
            Ok(tables)
        }

        /// The store holds what `model` says, and nothing else.
        fn check(mirror: &Mirror, model: &Model) -> std::result::Result<(), TestCaseError> {
            prop_assert_eq!(&mirror.snapshot()?.issues, &model.issues);
            // All numbers that are generated, stored or not.
            for number in 1..=6 {
                let issue = mirror.issue(number)?;
                prop_assert_eq!(issue.as_ref(), model.issues.get(&number));
            }
            prop_assert_eq!(tables_with_orphans(mirror)?, Vec::<&str>::new());
            prop_assert_eq!(index(mirror)?, model.index());
            let comments: Vec<Comment> = model.comments.values().cloned().collect();
            prop_assert_eq!(comment_rows(mirror)?, comments);
            prop_assert_eq!(&mirror.pull_request_snapshot()?.0, &model.pull_requests);
            let milestones: Vec<MilestoneInfo> = model.milestones.values().cloned().collect();
            prop_assert_eq!(mirror.stored_milestones()?, milestones);
            prop_assert_eq!(&mirror.repository()?, &model.repository);
            prop_assert_eq!(&mirror.blocker_states()?, &model.blockers);
            prop_assert_eq!(&mirror.sync_state()?, &model.state);
            let fields = |state: RefreshState| {
                (
                    state.last_refresh,
                    state.poll_interval,
                    state.last_event_id,
                    state.comments_since,
                    state.project_scope,
                )
            };
            let refresh = model.refresh.clone().unwrap_or_default();
            prop_assert_eq!(fields(mirror.refresh_state()?), fields(refresh));
            Ok(())
        }

        fn issues_filter() -> impl Strategy<Value = IssuesFilter> {
            let states = [StateFilter::Open, StateFilter::Closed, StateFilter::All];
            let since = option::of((0..2_000_000_000_u64, 0..2_u32));
            (
                select(states.to_vec()),
                option::of(word(&["todo", "Done"])),
                vec(label_name(), 0..2),
                option::of(word(&["M1", "M3", "v3", "none"])),
                option::of(login()),
                option::of(number()),
                since,
                option::of(0..4_usize),
            )
                .prop_map(
                    |(state, status, labels, milestone, assignee, parent, since, limit)| {
                        IssuesFilter {
                            state,
                            status,
                            labels,
                            milestone,
                            assignee,
                            parent,
                            updated_since: since
                                .map(|(seconds, nanos)| UNIX_EPOCH + Duration::new(seconds, nanos)),
                            limit,
                        }
                    },
                )
        }

        fn ready_filter() -> impl Strategy<Value = ReadyFilter> {
            let orders = [ReadyOrder::Number, ReadyOrder::Unblocks];
            (
                any::<bool>(),
                option::of(word(&["M1", "M2", "v3", "none"])),
                vec(word(&["pbi", "bug", "feature"]), 0..3),
                vec(word(&["needs-decision", "decision:*"]), 0..3),
                any::<bool>(),
                select(orders.to_vec()),
            )
                .prop_map(
                    |(ready_label, milestone, kinds, hold_labels, unassigned, order)| ReadyFilter {
                        ready_label,
                        milestone,
                        kinds,
                        hold_labels,
                        unassigned,
                        order,
                    },
                )
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(CASES))]

            #[test]
            fn after_any_updates_the_store_holds_what_they_wrote(updates in updates(1..6)) {
                let root = Root::new();
                let mut mirror = root.open(REPO)?;
                let mut model = Model::default();
                for update in &updates {
                    mirror.apply(update)?;
                    model.apply(update);
                    check(&mirror, &model)?;
                }
            }

            #[test]
            fn after_a_full_replacement_the_store_holds_exactly_what_it_brought(
                earlier in updates(1..4),
                full in any_update(Just(true)),
            ) {
                let root = Root::new();
                let mut mirror = root.open(REPO)?;
                for update in &earlier {
                    mirror.apply(update)?;
                }
                mirror.apply(&full)?;

                // A model that knows nothing of the earlier updates, but for
                // what a full replacement may keep.
                let mut model = Model::default();
                if full.milestones.is_none() {
                    let kept = earlier.iter().rev().find_map(|u| u.milestones.as_ref());
                    model.replace_milestones(kept.map_or(&[], Vec::as_slice));
                }
                if full.repository.is_none() {
                    model.repository = earlier.iter().rev().find_map(|u| u.repository.clone());
                }
                if !full.lists {
                    for update in earlier.iter().filter(|update| update.lists) {
                        model.state = update.state.clone();
                    }
                    let mut refresh = Model::default();
                    for update in &earlier {
                        refresh.apply(update);
                    }
                    model.refresh = refresh.refresh;
                }
                model.apply(&full);
                check(&mirror, &model)?;
            }

            #[test]
            fn the_queries_answer_for_any_store(
                own in updates(0..4),
                other in updates(0..3),
                issues in issues_filter(),
                ready in ready_filter(),
            ) {
                let root = Root::new();
                let mut mirror = root.open(REPO)?;
                for update in &own {
                    mirror.apply(update)?;
                }
                let mut linked = root.open("other")?;
                for update in &other {
                    linked.apply(update)?;
                }
                mirror.issues(&issues)?;
                mirror.ready(&ready)?;
                mirror.blocked()?;
            }
        }
    }
}
