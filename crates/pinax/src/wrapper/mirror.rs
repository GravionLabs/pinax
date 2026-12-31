//! Answers `gh issue view <n> --json <fields>`, `gh issue list --json
//! <fields>`, `gh pr view [<n>|<branch>] --json <fields>`, `gh pr list --json
//! <fields>` and `gh repo view [<owner/repo>] --json <fields>` from the mirror, so
//! the most frequent reads cost no quota. The store is refreshed by `max-age`
//! first, as the queries of the CLI do; for a view of one issue of an old store
//! the issue alone is confirmed instead (see [`super::issue`]).
//!
//! Only output that is exactly that of `gh` is printed: the fields of
//! [`FIELDS`], [`PULL_FIELDS`] and [`REPOSITORY_FIELDS`], with the keys and
//! values as `gh` prints them. Any other field or flag, an issue or pull
//! request missing from the store, a detail the store lacks, a failed refresh or
//! an issue that is not confirmed
//! gives no answer here, and the caller runs the real `gh`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

use super::{Gh, cache, comments, issue, pull, stale};
use crate::store::{self, Actor, Issue, Label, Mirror, PullRequest, PullRequestState, State};
use crate::store::{MilestoneInfo, RepositoryInfo, Snapshot};
use crate::sync::{Api, Environment, Token, gh_token_of};

/// The fields of `gh issue view --json` the store holds.
const FIELDS: [&str; 15] = [
    "number",
    "title",
    "body",
    "state",
    "stateReason",
    "closed",
    "url",
    "createdAt",
    "updatedAt",
    "closedAt",
    "labels",
    "milestone",
    "author",
    "assignees",
    "id",
];

/// The fields of `gh pr view --json` and `gh pr list --json` the store holds.
const PULL_FIELDS: [&str; 16] = [
    "number",
    "title",
    "state",
    "isDraft",
    "headRefName",
    "baseRefName",
    "url",
    "author",
    "createdAt",
    "updatedAt",
    "closedAt",
    "mergedAt",
    "labels",
    "reviewDecision",
    "id",
    "closingIssuesReferences",
];

/// The fields of `gh repo view --json` the store holds.
const REPOSITORY_FIELDS: [&str; 6] = [
    "id",
    "name",
    "nameWithOwner",
    "url",
    "owner",
    "defaultBranchRef",
];

/// A `gh issue view|list`, `gh pr view|list` or `gh repo view` call the mirror can
/// answer.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Call<'a> {
    pub(super) target: Target<'a>,
    pub(super) repo: Option<&'a str>,
    pub(super) fields: Vec<&'a str>,
    pub(super) jq: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Target<'a> {
    View(u64),
    List(List<'a>),
    PullView(Selector<'a>),
    PullList(PullList<'a>),
    /// The repository named; `None`: the one of the git remote.
    Repository(Option<&'a str>),
}

/// The pull request a `gh pr` call names.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Selector<'a> {
    Number(u64),
    Branch(&'a str),
    /// None: the branch that is checked out.
    Current,
}

/// What `gh pr list` selects: the pull requests of a state with all the
/// labels, the head and base branch and the author (and drafts only), the
/// newest first, at most `limit`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PullList<'a> {
    state: PullFilter,
    labels: Vec<&'a str>,
    head: Option<&'a str>,
    base: Option<&'a str>,
    author: Option<&'a str>,
    draft: bool,
    limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PullFilter {
    Open,
    /// Closed, and merged: `gh` lists both.
    Closed,
    Merged,
    All,
}

/// What `gh issue list` selects: the issues of a state with all the labels, the
/// milestone, assignee and author, the newest first, at most `limit`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct List<'a> {
    state: StateFilter,
    labels: Vec<&'a str>,
    milestone: Option<&'a str>,
    assignee: Option<&'a str>,
    author: Option<&'a str>,
    limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateFilter {
    Open,
    Closed,
    All,
}

/// The `--limit` of `gh issue list` when none is given.
const DEFAULT_LIMIT: usize = 30;

/// Why the mirror does not answer a read, or the `ETag` cache a `gh api` GET:
/// the last column of its log line. The
/// name of a field or flag is kept only when it is made of letters, digits and
/// `-`, that of a repository also with `_` and `.`, and no value of a flag is
/// kept; of a search only the names of its qualifiers from [`QUALIFIERS`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reason {
    /// `GITHUB_QUOTA_CACHE=off`.
    Off,
    Tty,
    NoJson,
    /// `<owner>/<repo>` without a copy.
    NoStore(String),
    Field(Option<String>),
    Flag(Option<String>),
    /// The `--search` of a list: what [`qualifiers`] names of it.
    Search(String),
    /// The issue of an `issue view` is not in the copy.
    Missing,
    /// The pull request of a `pr view` is not in the copy, by what the call
    /// names; the number or branch itself is not kept.
    MissingNumber,
    MissingBranch,
    MissingCurrent,
    /// The copy lacks a detail `gh` prints.
    Detail,
    /// The refresh of the copy of `<owner>/<repo>` failed.
    Refresh(Option<String>),
    /// GitHub has other values of the issue than the copy.
    Changed,
    /// The read of the issue failed.
    Read,
    /// No `jq` on `PATH`, or its filter failed.
    Jq,
    /// The status GitHub answered the read of the cache with.
    Status(u16),
    /// A route the cache does not take.
    Route,
    /// The answer to a `--paginate` read of the cache has a further page.
    Paged,
    Other,
}

impl Reason {
    fn field(name: &str) -> Self {
        Self::Field(loggable(name))
    }

    pub(super) fn flag(name: &str) -> Self {
        Self::Flag(loggable(name))
    }

    /// The reason of a list whose first flag the copy does not serve is
    /// `--search` or `-S`, from the value attached to that flag and the words
    /// after it. Of a repeated search the last counts, as for `gh`.
    fn search<'a>(attached: Option<&'a str>, mut rest: impl Iterator<Item = &'a str>) -> Self {
        let mut search = attached.or_else(|| rest.next());
        while let Some(arg) = rest.next() {
            let Some((name, attached)) = arg.starts_with('-').then(|| split_flag(arg)).flatten()
            else {
                continue;
            };
            let found = matches!(name, "-S" | "--search");
            if !found && !VALUE_FLAGS.contains(&name) {
                continue;
            }
            // The value of another flag is stepped over: it is no search.
            let value = attached.or_else(|| rest.next());
            if found {
                search = value;
            }
        }
        Self::Search(qualifiers(search.unwrap_or_default()))
    }

    fn no_store(owner: &str, repo: &str) -> Self {
        plain_repository(owner, repo).map_or(Self::Other, Self::NoStore)
    }

    fn refresh(owner: &str, repo: &str) -> Self {
        Self::Refresh(plain_repository(owner, repo))
    }
}

/// The flags of `gh issue list` and `gh pr list` that take a value, but for
/// `--search`.
const VALUE_FLAGS: [&str; 24] = [
    "-s",
    "--state",
    "-l",
    "--label",
    "-m",
    "--milestone",
    "-a",
    "--assignee",
    "-A",
    "--author",
    "-L",
    "--limit",
    "-H",
    "--head",
    "-B",
    "--base",
    "--json",
    "-q",
    "--jq",
    "-R",
    "--repo",
    "--app",
    "--mention",
    "--template",
];

/// The qualifiers of a search that are logged by their name.
const QUALIFIERS: [&str; 25] = [
    "is",
    "state",
    "label",
    "milestone",
    "assignee",
    "author",
    "no",
    "sort",
    "in",
    "type",
    "linked",
    "created",
    "updated",
    "closed",
    "involves",
    "mentions",
    "repo",
    "org",
    "user",
    "project",
    "reason",
    "draft",
    "review",
    "head",
    "base",
];

/// The names of the qualifiers of a search in the order of their first use,
/// each once, joined by `+`: a name of [`QUALIFIERS`] or `other`, with the `-`
/// of an excluding one, and `text` for a word without a qualifier. No part of a
/// value is in it.
fn qualifiers(search: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    for word in words(search) {
        // A `:` within quotes belongs to a phrase.
        let unquoted = word.split('"').next().unwrap_or_default();
        let name = match unquoted.split_once(':') {
            Some((qualifier, _)) => {
                let (minus, qualifier) = match qualifier.strip_prefix('-') {
                    Some(qualifier) => ("-", qualifier),
                    None => ("", qualifier),
                };
                let known = QUALIFIERS.iter().find(|known| **known == qualifier);
                format!("{minus}{}", known.unwrap_or(&"other"))
            }
            None => "text".to_owned(),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join("+")
}

/// The words of a search: split at white space outside double quotes. Within
/// quotes `\` keeps the next character from ending them.
fn words(search: &str) -> impl Iterator<Item = &str> {
    let (mut quoted, mut escaped) = (false, false);
    search
        .split(move |character: char| {
            if escaped {
                escaped = false;
            } else if character == '"' {
                quoted = !quoted;
            } else if character == '\\' {
                escaped = quoted;
            }
            !quoted && character.is_whitespace()
        })
        .filter(|word| !word.is_empty())
}

/// `<owner>/<repo>`, when both names can be logged.
fn plain_repository(owner: &str, repo: &str) -> Option<String> {
    let plain = |name: &str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    };
    (plain(owner) && plain(repo)).then(|| format!("{owner}/{repo}"))
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, name) = match self {
            Self::Status(status) => return write!(f, "status:{status}"),
            Self::Jq => ("jq", None),
            Self::Route => ("route", None),
            Self::Paged => ("paged", None),
            Self::Off => ("off", None),
            Self::Tty => ("tty", None),
            Self::NoJson => ("no-json", None),
            Self::NoStore(repository) => ("no-store", Some(repository)),
            Self::Field(name) => ("field", name.as_ref()),
            Self::Flag(name) => ("flag", name.as_ref()),
            Self::Search(names) => ("search", Some(names)),
            Self::Missing => ("missing", None),
            Self::MissingNumber => ("missing:number", None),
            Self::MissingBranch => ("missing:branch", None),
            Self::MissingCurrent => ("missing:current", None),
            Self::Detail => ("detail", None),
            Self::Refresh(repository) => ("refresh", repository.as_ref()),
            Self::Changed => ("changed", None),
            Self::Read => ("read", None),
            Self::Other => ("other", None),
        };
        match name {
            Some(name) => write!(f, "{kind}:{name}"),
            None => f.write_str(kind),
        }
    }
}

fn loggable(name: &str) -> Option<String> {
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    plain.then(|| name.to_owned())
}

/// Whether the call is one whose log line says why the mirror did not answer:
/// `gh issue view|list` or `gh pr view|list`.
pub(super) fn is_read(args: &[OsString]) -> bool {
    matches!(
        args,
        [group, command, ..]
            if matches!(group.to_str(), Some("issue" | "pr"))
                && matches!(command.to_str(), Some("view" | "list"))
    )
}

/// Whether the store holds this field of an issue.
pub(super) fn holds(field: &str) -> bool {
    FIELDS.contains(&field)
}

/// Whether the store holds this field of a pull request.
pub(super) fn holds_pull(field: &str) -> bool {
    PULL_FIELDS.contains(&field)
}

/// The error of the first field `known` does not serve.
fn served(fields: &[&str], known: impl Fn(&str) -> bool) -> Result<(), Reason> {
    match fields.iter().find(|field| !known(field)) {
        Some(field) => Err(Reason::field(field)),
        None => Ok(()),
    }
}

/// The call, when it is `gh issue view <n> --json <fields>` or `gh issue list
/// --json <fields>` with only the filters of the list, `--jq` and `-R` beside,
/// each once (`--label` as often as wanted), and every field one of
/// [`FIELDS`].
fn parse<'a>(args: &[&'a str]) -> Result<Call<'a>, Reason> {
    match args {
        ["pr", ..] => parse_pull(args, |field| PULL_FIELDS.contains(&field)),
        ["repo", ..] => parse_repository(args).ok_or(Reason::Other),
        _ => parse_issue(args, holds),
    }
}

/// The reason of a call the copy does not answer. A view of one pull request
/// (by number, branch or the current branch) or of one issue number is read
/// live by its command as well (the pull request of [`pull::FIELDS`], the
/// comments of an issue): then the reason is the first field that neither the
/// copy nor that read serves. When each field is served by one of the two, it
/// stays the first field the copy does not hold.
fn view_reason(args: &[&str], reason: Reason) -> Reason {
    if !matches!(reason, Reason::Field(_)) {
        return reason;
    }
    let (read_live, served_by_both) = match args {
        ["pr", ..] => (
            matches!(
                parse_pull(args, |_| true),
                Ok(Call {
                    target: Target::PullView(_),
                    ..
                })
            ),
            parse_pull(args, |field| {
                PULL_FIELDS.contains(&field) || pull::FIELDS.contains(&field)
            })
            .err(),
        ),
        ["issue", ..] => (
            matches!(
                parse_issue(args, |_| true),
                Ok(Call {
                    target: Target::View(_),
                    ..
                })
            ),
            parse_issue(args, |field| holds(field) || field == comments::COMMENTS).err(),
        ),
        _ => return reason,
    };
    match served_by_both {
        Some(named @ Reason::Field(_)) if read_live => named,
        _ => reason,
    }
}

pub(super) fn parse_issue<'a>(
    args: &[&'a str],
    known: impl Fn(&str) -> bool,
) -> Result<Call<'a>, Reason> {
    let ["issue", command @ ("view" | "list"), rest @ ..] = args else {
        return Err(Reason::Other);
    };
    let view = *command == "view";
    let (mut number, mut repo, mut fields, mut jq) = (None, None, None, None);
    let (mut state, mut milestone, mut assignee, mut author, mut limit) =
        (None, None, None, None, None);
    let mut labels = Vec::new();
    let mut rest = rest.iter().copied();
    while let Some(arg) = rest.next() {
        if !arg.starts_with('-') {
            if !view {
                return Err(Reason::Other);
            }
            let number_text = arg.strip_prefix('#').unwrap_or(arg);
            number_text
                .parse::<u64>()
                .ok()
                .and_then(|found| once(&mut number, found))
                .ok_or(Reason::Other)?;
            continue;
        }
        let (name, attached) = split_flag(arg).ok_or(Reason::Flag(None))?;
        let unsupported = || Reason::flag(name);
        let list_only = matches!(
            name,
            "-s" | "--state"
                | "-l"
                | "--label"
                | "-m"
                | "--milestone"
                | "-a"
                | "--assignee"
                | "-A"
                | "--author"
                | "-L"
                | "--limit"
        );
        let shared = matches!(name, "--json" | "-q" | "--jq" | "-R" | "--repo");
        if !(shared || list_only && !view) {
            if !view && matches!(name, "-S" | "--search") {
                return Err(Reason::search(attached, rest));
            }
            return Err(unsupported());
        }
        let value = match attached {
            Some(value) => value,
            None => rest.next().ok_or_else(unsupported)?,
        };
        match name {
            "--json" => once(&mut fields, value),
            "-q" | "--jq" => filled(value).and_then(|value| once(&mut jq, value)),
            "-R" | "--repo" => once(&mut repo, value),
            "-s" | "--state" => match value {
                "open" => Some(StateFilter::Open),
                "closed" => Some(StateFilter::Closed),
                "all" => Some(StateFilter::All),
                _ => None,
            }
            .and_then(|value| once(&mut state, value)),
            // A comma separates labels for `gh`; leave that to it.
            "-l" | "--label" => filled(value)
                .filter(|value| !value.contains(','))
                .map(|value| labels.push(value)),
            "-m" | "--milestone" => plain(value).and_then(|value| once(&mut milestone, value)),
            "-a" | "--assignee" => plain(value).and_then(|value| once(&mut assignee, value)),
            "-A" | "--author" => plain(value).and_then(|value| once(&mut author, value)),
            "-L" | "--limit" => count(value).and_then(|value| once(&mut limit, value)),
            _ => None,
        }
        .ok_or_else(unsupported)?;
    }
    let fields: Vec<&str> = fields.ok_or(Reason::NoJson)?.split(',').collect();
    if let Some(field) = fields.iter().find(|field| !known(field)) {
        return Err(Reason::field(field));
    }
    let target = if view {
        Target::View(number.ok_or(Reason::Other)?)
    } else {
        Target::List(List {
            state: state.unwrap_or(StateFilter::Open),
            labels,
            milestone,
            assignee,
            author,
            limit: limit.unwrap_or(DEFAULT_LIMIT),
        })
    };
    Ok(Call {
        target,
        repo,
        fields,
        jq,
    })
}

/// The call, when it is `gh pr view [<n>|<branch>] --json <fields>` or `gh pr
/// list --json <fields>` with only the filters of the list, `--jq` and `-R`
/// beside, each once (`--label` as often as wanted), and every field `known`.
pub(super) fn parse_pull<'a>(
    args: &[&'a str],
    known: impl Fn(&str) -> bool,
) -> Result<Call<'a>, Reason> {
    let ["pr", command @ ("view" | "list"), rest @ ..] = args else {
        return Err(Reason::Other);
    };
    let view = *command == "view";
    let (mut selector, mut repo, mut fields, mut jq) = (None, None, None, None);
    let (mut state, mut head, mut base, mut author, mut limit) = (None, None, None, None, None);
    let (mut draft, mut labels) = (false, Vec::new());
    let mut rest = rest.iter().copied();
    while let Some(arg) = rest.next() {
        if !arg.starts_with('-') {
            if !view {
                return Err(Reason::Other);
            }
            selector_of(arg)
                .and_then(|found| once(&mut selector, found))
                .ok_or(Reason::Other)?;
            continue;
        }
        let (name, attached) = split_flag(arg).ok_or(Reason::Flag(None))?;
        let unsupported = || Reason::flag(name);
        if matches!(name, "-d" | "--draft") {
            // A switch: no value, and not `--draft=false`.
            if view || attached.is_some() || draft {
                return Err(unsupported());
            }
            draft = true;
            continue;
        }
        let list_only = matches!(
            name,
            "-s" | "--state"
                | "-H"
                | "--head"
                | "-B"
                | "--base"
                | "-l"
                | "--label"
                | "-A"
                | "--author"
                | "-L"
                | "--limit"
        );
        let shared = matches!(name, "--json" | "-q" | "--jq" | "-R" | "--repo");
        if !(shared || list_only && !view) {
            if !view && matches!(name, "-S" | "--search") {
                return Err(Reason::search(attached, rest));
            }
            return Err(unsupported());
        }
        let value = match attached {
            Some(value) => value,
            None => rest.next().ok_or_else(unsupported)?,
        };
        match name {
            "--json" => once(&mut fields, value),
            "-q" | "--jq" => filled(value).and_then(|value| once(&mut jq, value)),
            "-R" | "--repo" => once(&mut repo, value),
            "-s" | "--state" => match value {
                "open" => Some(PullFilter::Open),
                "closed" => Some(PullFilter::Closed),
                "merged" => Some(PullFilter::Merged),
                "all" => Some(PullFilter::All),
                _ => None,
            }
            .and_then(|value| once(&mut state, value)),
            // A comma separates labels for `gh`; leave that to it.
            "-l" | "--label" => filled(value)
                .filter(|value| !value.contains(','))
                .map(|value| labels.push(value)),
            "-H" | "--head" => branch(value).and_then(|value| once(&mut head, value)),
            "-B" | "--base" => branch(value).and_then(|value| once(&mut base, value)),
            "-A" | "--author" => plain(value).and_then(|value| once(&mut author, value)),
            "-L" | "--limit" => count(value).and_then(|value| once(&mut limit, value)),
            _ => None,
        }
        .ok_or_else(unsupported)?;
    }
    let fields: Vec<&str> = fields.ok_or(Reason::NoJson)?.split(',').collect();
    served(&fields, known)?;
    let target = if view {
        // `gh pr view -R o/r` without a selector is an error of `gh`.
        let current = repo.is_none().then_some(Selector::Current);
        Target::PullView(selector.or(current).ok_or(Reason::Other)?)
    } else {
        Target::PullList(PullList {
            state: state.unwrap_or(PullFilter::Open),
            labels,
            head,
            base,
            author,
            draft,
            limit: limit.unwrap_or(DEFAULT_LIMIT),
        })
    };
    Ok(Call {
        target,
        repo,
        fields,
        jq,
    })
}

/// The call, when it is `gh repo view [[<host>/]<owner>/<repo>] --json <fields>`
/// with at most `--jq` beside, each once, and every field one of
/// [`REPOSITORY_FIELDS`]. The command has no `-R`; a URL and a name without its
/// owner are left to `gh`.
fn parse_repository<'a>(args: &[&'a str]) -> Option<Call<'a>> {
    let ["repo", "view", rest @ ..] = args else {
        return None;
    };
    let (mut named, mut fields, mut jq) = (None, None, None);
    let mut rest = rest.iter().copied();
    while let Some(arg) = rest.next() {
        if !arg.starts_with('-') {
            if !arg.contains('/') || arg.contains(':') {
                return None;
            }
            once(&mut named, arg)?;
            continue;
        }
        let (name, attached) = split_flag(arg)?;
        let slot = match name {
            "--json" => &mut fields,
            "-q" | "--jq" => &mut jq,
            _ => return None,
        };
        let value = match attached {
            Some(value) => value,
            None => rest.next()?,
        };
        once(slot, value)?;
    }
    let fields: Vec<&str> = fields?.split(',').collect();
    if !fields.iter().all(|field| REPOSITORY_FIELDS.contains(field)) {
        return None;
    }
    Some(Call {
        target: Target::Repository(named),
        repo: None,
        fields,
        jq: match jq {
            Some("") => return None,
            jq => jq,
        },
    })
}

/// A number or `#<n>`, else a branch name; a URL and `<owner>:<branch>` are
/// left to `gh`.
pub(super) fn selector_of(word: &str) -> Option<Selector<'_>> {
    let number = word.strip_prefix('#').unwrap_or(word);
    if let Ok(number) = number.parse::<u64>() {
        return Some(Selector::Number(number));
    }
    if word.starts_with('#') {
        return None;
    }
    branch(word).map(Selector::Branch)
}

/// A branch name: not empty, without the `<owner>:` of a fork.
fn branch(value: &str) -> Option<&str> {
    (!value.is_empty() && !value.contains(':')).then_some(value)
}

/// A value that is not empty.
fn filled(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

/// The number of a `--limit`: at least 1.
fn count(value: &str) -> Option<usize> {
    value.parse().ok().filter(|number| *number > 0)
}

/// A value of a filter that names one thing: not empty, no `@me`, no `app/bot`.
fn plain(value: &str) -> Option<&str> {
    (!value.is_empty() && !value.starts_with('@') && !value.contains('/')).then_some(value)
}

/// `--name=value`, `-Nvalue`, `-N=value` or the value in the next word: the
/// name and the value when it is attached.
pub(super) fn split_flag(arg: &str) -> Option<(&str, Option<&str>)> {
    if arg.starts_with("--") {
        return Some(match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        });
    }
    let (name, value) = arg.split_at_checked(2)?;
    let value = value.strip_prefix('=').unwrap_or(value);
    Some((name, Some(value).filter(|value| !value.is_empty())))
}

/// Sets `slot`; `None` when it was set before.
fn once<T>(slot: &mut Option<T>, value: T) -> Option<()> {
    slot.is_none().then(|| *slot = Some(value))
}

/// What the mirror prints for a call.
pub(super) enum Answer {
    /// From the copy alone, which is the one of the repository of the call.
    Copy(Vec<u8>, Mirror),
    /// From the copy, confirmed by a read.
    Confirmed(cache::Answer),
}

/// What the call prints, from the store of its repository refreshed by
/// `max-age` or, for one issue, confirmed by a read; the reason when the mirror
/// cannot answer it exactly.
pub(super) fn answer(
    gh: &Gh,
    args: &[OsString],
    environment: &dyn Environment,
) -> Result<Answer, Reason> {
    cache::may_answer()?;
    let args: Vec<&str> = args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<_>>()
        .ok_or(Reason::Other)?;
    let call = parse(&args).map_err(|reason| view_reason(&args, reason))?;
    // Asked before the refresh, so a missing `jq` costs nothing.
    let jq = match call.jq {
        Some(filter) => Some((cache::find_jq().ok_or(Reason::Other)?, filter)),
        None => None,
    };
    // Also before the refresh: the branch that is checked out.
    let current = match call.target {
        Target::PullView(Selector::Current) => Some(current_branch().ok_or(Reason::Other)?),
        _ => None,
    };
    let (host, owner, repo) = match call.target {
        Target::Repository(named) => stale::viewed_repository(named),
        _ => stale::repository(call.repo),
    }
    .ok_or(Reason::Other)?;
    let repository = (host.as_str(), owner.as_str(), repo.as_str());
    let wants_url = call.fields.contains(&"url");
    let mut read = None;
    let (json, mirror) = match call.target {
        Target::View(number) => {
            let (members, confirmed, mirror) =
                issue_members(gh, environment, repository, number, &call.fields)?;
            read = confirmed;
            (join(&members) + "\n", mirror)
        }
        Target::Repository(_) => {
            let mirror = refreshed(gh, environment, repository)?;
            let repository = mirror.repository().ok().flatten().ok_or(Reason::Other)?;
            let json = render_repository(&repository, &call.fields).ok_or(Reason::Other)?;
            (json + "\n", mirror)
        }
        Target::PullView(selector) => {
            // By the call: below, the current branch becomes a named one.
            let missing = match selector {
                Selector::Number(_) => Reason::MissingNumber,
                Selector::Branch(_) => Reason::MissingBranch,
                Selector::Current => Reason::MissingCurrent,
            };
            let mirror = refreshed(gh, environment, repository)?;
            let pulls = stored_pull_requests(&mirror).ok_or(Reason::Other)?;
            let selector = match (&selector, &current) {
                (Selector::Current, Some(branch)) => Selector::Branch(branch),
                _ => selector,
            };
            let pull =
                find_pull(&pulls, &selector).ok_or_else(|| unfound(&pulls, &selector, missing))?;
            let json = render_pull(pull, &call.fields).ok_or(Reason::Detail)?;
            (json + "\n", mirror)
        }
        Target::PullList(list) => {
            let mirror = refreshed(gh, environment, repository)?;
            let pulls = stored_pull_requests(&mirror).ok_or(Reason::Other)?;
            let selected = select_pulls(&pulls, &list).ok_or(Reason::Other)?;
            let mut objects = Vec::with_capacity(selected.len());
            for pull in selected {
                objects.push(render_pull(pull, &call.fields).ok_or(Reason::Detail)?);
            }
            (format!("[{}]\n", objects.join(",")), mirror)
        }
        Target::List(list) => {
            let mirror = refreshed(gh, environment, repository)?;
            let snapshot = mirror.snapshot().map_err(|_| Reason::Other)?;
            let issues = select(&snapshot, &list).ok_or(Reason::Other)?;
            let milestones = &snapshot.milestones;
            let mut objects = Vec::with_capacity(issues.len());
            for issue in issues {
                let url = if wants_url {
                    let url = issue_url(milestones, &host, &owner, &repo, issue.number);
                    Some(url.ok_or(Reason::Detail)?)
                } else {
                    None
                };
                let object = render_object(issue, &call.fields, url.as_deref());
                objects.push(object.ok_or(Reason::Detail)?);
            }
            (format!("[{}]\n", objects.join(",")), mirror)
        }
    };
    let stdout = match jq {
        Some((jq, filter)) => cache::apply_jq(&jq, filter, json.as_bytes()).ok_or(Reason::Other)?,
        None => json.into_bytes(),
    };
    Ok(match read {
        Some(read) => Answer::Confirmed(cache::Answer { stdout, ..read }),
        None => Answer::Copy(stdout, mirror),
    })
}

/// The copy of a repository, as it is.
fn opened((host, owner, repo): (&str, &str, &str)) -> Result<Mirror, Reason> {
    let root = store::state_directory().map_err(|_| Reason::Other)?;
    let mirror = Mirror::existing_in(&root, host, owner, repo).map_err(|_| Reason::Other)?;
    match mirror {
        // One that was never refreshed is no copy: the call creates none.
        Some(mirror) if mirror.is_refreshed().map_err(|_| Reason::Other)? => Ok(mirror),
        _ => Err(Reason::no_store(owner, repo)),
    }
}

fn refresh(
    mirror: &mut Mirror,
    gh: &Gh,
    environment: &dyn Environment,
    (_, owner, repo): (&str, &str, &str),
) -> Result<(), Reason> {
    mirror
        .refresh_by_age_in(&Through { environment, gh }, None, None)
        .map_err(|_| Reason::refresh(owner, repo))?;
    Ok(())
}

/// The copy of a repository, refreshed by `max-age`.
fn refreshed(
    gh: &Gh,
    environment: &dyn Environment,
    repository: (&str, &str, &str),
) -> Result<Mirror, Reason> {
    let mut mirror = opened(repository)?;
    refresh(&mut mirror, gh, environment, repository)?;
    Ok(mirror)
}

/// The issue of an old copy that is confirmed by a read of its own: the copy
/// holds it and no stale mark is for it.
fn to_confirm(
    mirror: &Mirror,
    environment: &dyn Environment,
    (_, owner, repo): (&str, &str, &str),
    number: u64,
) -> Result<Option<Issue>, Reason> {
    let marks = mirror.stale().map_err(|_| Reason::Other)?;
    if marks.all || marks.numbers.contains(&number) {
        return Ok(None);
    }
    if mirror
        .is_young_in(environment)
        .map_err(|_| Reason::refresh(owner, repo))?
    {
        return Ok(None);
    }
    mirror.issue(number).map_err(|_| Reason::Other)
}

/// The JSON value of each field.
type Members<'a> = BTreeMap<&'a str, String>;

/// The fields of an issue as JSON values, from the copy: refreshed by
/// `max-age`, or for an old copy confirmed by a read of the issue alone, which
/// is then returned too. Beside them the copy.
pub(super) fn issue_members<'a>(
    gh: &Gh,
    environment: &dyn Environment,
    repository: (&str, &str, &str),
    number: u64,
    fields: &[&'a str],
) -> Result<(Members<'a>, Option<cache::Answer>, Mirror), Reason> {
    let mut mirror = opened(repository)?;
    if let Some(issue) = to_confirm(&mirror, environment, repository, number)? {
        // Before the read: without the details `gh` answers all the same.
        let members = members_of(&mirror, repository, &issue, fields)?;
        let read = issue::confirm(gh, &mut mirror, repository, &issue)?;
        return Ok((members, Some(read), mirror));
    }
    refresh(&mut mirror, gh, environment, repository)?;
    let issue = mirror
        .issue(number)
        .map_err(|_| Reason::Other)?
        .ok_or(Reason::Missing)?;
    let members = members_of(&mirror, repository, &issue, fields)?;
    Ok((members, None, mirror))
}

fn members_of<'a>(
    mirror: &Mirror,
    (host, owner, repo): (&str, &str, &str),
    issue: &Issue,
    fields: &[&'a str],
) -> Result<BTreeMap<&'a str, String>, Reason> {
    let url = if fields.contains(&"url") {
        let milestones = mirror.milestones().map_err(|_| Reason::Other)?.result;
        let url = issue_url(&milestones, host, owner, repo, issue.number);
        Some(url.ok_or(Reason::Detail)?)
    } else {
        None
    };
    render_members(issue, fields, url.as_deref()).ok_or(Reason::Detail)
}

/// Why [`find_pull`] found none: there is none (`missing`), or `gh` has to
/// choose.
fn unfound(pulls: &BTreeMap<u64, PullRequest>, selector: &Selector<'_>, missing: Reason) -> Reason {
    let present = match selector {
        Selector::Number(number) => pulls.contains_key(number),
        Selector::Branch(name) => pulls
            .values()
            .any(|pull| pull.head_ref_name.eq_ignore_ascii_case(name)),
        Selector::Current => true,
    };
    if present { Reason::Other } else { missing }
}

/// The number of the one pull request of the copy, refreshed by `max-age`, that
/// has the branch as head, under the rule of [`find_pull`].
pub(super) fn branch_pull_number(
    gh: &Gh,
    environment: &dyn Environment,
    repository: (&str, &str, &str),
    branch: &str,
) -> Option<u64> {
    let mirror = refreshed(gh, environment, repository).ok()?;
    let pulls = stored_pull_requests(&mirror)?;
    find_pull(&pulls, &Selector::Branch(branch)).map(|pull| pull.number)
}

/// The environment of the refresh: that of the caller, with the token of the
/// real `gh`, so the wrapper does not run itself.
struct Through<'a> {
    environment: &'a dyn Environment,
    gh: &'a Gh<'a>,
}

impl Environment for Through<'_> {
    fn var(&self, name: &str) -> Option<String> {
        self.environment.var(name)
    }

    fn gh_token(&self, host: &str, user: Option<&str>) -> Result<Token, String> {
        gh_token_of(self.gh.command(), host, user)
    }

    fn config_file(&self) -> Option<PathBuf> {
        self.environment.config_file()
    }

    fn api(&self, host: &str) -> Api {
        self.environment.api(host)
    }

    fn now(&self) -> SystemTime {
        self.environment.now()
    }

    fn refresh_wait(&self) -> Duration {
        self.environment.refresh_wait()
    }
}

/// The URL of an issue, in the case GitHub writes the repository: the store
/// keeps its names in lower case, the URL of a milestone does not.
fn issue_url(
    milestones: &[MilestoneInfo],
    host: &str,
    owner: &str,
    repo: &str,
    number: u64,
) -> Option<String> {
    let expected = format!("https://{host}/{owner}/{repo}");
    milestones.iter().find_map(|milestone| {
        let (base, _) = milestone.html_url.rsplit_once("/milestone/")?;
        base.eq_ignore_ascii_case(&expected)
            .then(|| format!("{base}/issues/{number}"))
    })
}

/// The JSON object `gh issue view --json <fields>` prints for the issue, without
/// the new line. `None` when the store lacks a detail of a field.
fn render_object(issue: &Issue, fields: &[&str], url: Option<&str>) -> Option<String> {
    Some(join(&render_members(issue, fields, url)?))
}

/// An object with the keys sorted, as `gh` prints the top level.
pub(super) fn join(members: &BTreeMap<&str, String>) -> String {
    let members: Vec<String> = members
        .iter()
        .map(|(field, value)| format!("{}:{value}", string(field)))
        .collect();
    format!("{{{}}}", members.join(","))
}

/// The fields of [`render_object`] with their JSON values.
fn render_members<'a>(
    issue: &Issue,
    fields: &[&'a str],
    url: Option<&str>,
) -> Option<BTreeMap<&'a str, String>> {
    let mut values = BTreeMap::new();
    for &field in fields {
        let value = match field {
            "number" => issue.number.to_string(),
            "title" => string(&issue.title),
            "body" => string(&issue.body),
            "state" => string(state(issue.state)),
            "stateReason" => string(
                &issue
                    .state_reason
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_uppercase(),
            ),
            "closed" => (issue.state == State::Closed).to_string(),
            "url" => string(url?),
            "createdAt" => string(&issue.created_at),
            "updatedAt" => string(&issue.updated_at),
            "closedAt" => issue.closed_at.as_deref().map_or_else(null, string),
            "labels" => labels(issue)?,
            "milestone" => milestone(issue)?,
            "author" => author(issue)?,
            "assignees" => assignees(issue)?,
            "id" => string(issue.node_id.as_deref()?),
            _ => return None,
        };
        values.insert(field, value);
    }
    Some(values)
}

/// The issues `gh issue list` prints for the call: by creation, the newest
/// first (the higher number first within a second), at most the limit. `None`
/// when `gh` could read a filter another way than the copy does: a name that
/// differs from one of the copy in case only, a bot, an unknown or a number
/// that names no milestone.
fn select<'a>(snapshot: &'a Snapshot, list: &List<'_>) -> Option<Vec<&'a Issue>> {
    let issues = snapshot.issues.values();
    for label in &list.labels {
        let names = issues.clone().flat_map(|issue| &issue.labels);
        if differs_in_case(label, names.map(String::as_str)) {
            return None;
        }
    }
    if let Some(wanted) = list.assignee {
        let names = issues.clone().flat_map(|issue| &issue.assignees);
        if differs_in_case(wanted, names.map(String::as_str)) {
            return None;
        }
    }
    if let Some(wanted) = list.author {
        let names = issues.clone().filter_map(|issue| issue.author.as_deref());
        if differs_in_case(wanted, names) {
            return None;
        }
        // The filter of `gh` and GitHub for a bot is not known.
        let bot = issues.clone().any(|issue| {
            issue
                .author_details
                .as_ref()
                .is_some_and(|actor| actor.is_bot && actor.login.eq_ignore_ascii_case(wanted))
        });
        if bot {
            return None;
        }
    }
    let milestone = match list.milestone {
        Some(wanted) => Some(milestone_title(&snapshot.milestones, wanted)?),
        None => None,
    };
    let mut selected: Vec<&Issue> = issues
        .filter(|issue| match list.state {
            StateFilter::Open => issue.state == State::Open,
            StateFilter::Closed => issue.state == State::Closed,
            StateFilter::All => true,
        })
        .filter(|issue| {
            list.labels
                .iter()
                .all(|label| issue.labels.iter().any(|name| name == label))
        })
        .filter(|issue| milestone.is_none_or(|title| issue.milestone.as_deref() == Some(title)))
        .filter(|issue| {
            list.assignee
                .is_none_or(|wanted| issue.assignees.iter().any(|login| login == wanted))
        })
        .filter(|issue| {
            list.author
                .is_none_or(|wanted| issue.author.as_deref() == Some(wanted))
        })
        .collect();
    selected.sort_by(|a, b| (&b.created_at, b.number).cmp(&(&a.created_at, a.number)));
    selected.truncate(list.limit);
    Some(selected)
}

/// Every pull request of the store. `None` for a store that has not had a full
/// resync since pull requests were mirrored: it may lack them all.
pub(super) fn stored_pull_requests(mirror: &Mirror) -> Option<BTreeMap<u64, PullRequest>> {
    mirror.sync_state().ok()?.last_full_resync?;
    Some(mirror.pull_request_snapshot().ok()?.0)
}

/// The branch that is checked out, as `gh pr view` without an argument takes
/// it. `None` when HEAD is detached or the branch follows a branch of another
/// name, which `gh` would look up instead.
pub(super) fn current_branch() -> Option<String> {
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        Some((output.status.success(), text.trim().to_owned()))
    };
    let (found, name) = git(&["branch", "--show-current"])?;
    if !found || name.is_empty() {
        return None;
    }
    let (configured, merge) = git(&["config", "--get", &format!("branch.{name}.merge")])?;
    // Exit code 1: no such key.
    if configured && merge != format!("refs/heads/{name}") {
        return None;
    }
    Some(name)
}

/// The pull request `gh pr view` finds. A branch is answered only when exactly
/// one pull request has it as head: with more, `gh` prefers an open one, and a
/// fork or a name in another case is not told apart here.
pub(super) fn find_pull<'a>(
    pulls: &'a BTreeMap<u64, PullRequest>,
    selector: &Selector<'_>,
) -> Option<&'a PullRequest> {
    match selector {
        Selector::Number(number) => pulls.get(number),
        Selector::Branch(name) => {
            if differs_in_case(name, pulls.values().map(|pull| pull.head_ref_name.as_str())) {
                return None;
            }
            let mut found = pulls.values().filter(|pull| pull.head_ref_name == *name);
            let first = found.next()?;
            found.next().is_none().then_some(first)
        }
        Selector::Current => None,
    }
}

/// The pull requests `gh pr list` prints for the call: by creation, the newest
/// first (the higher number first within a second), at most the limit. `None`
/// when `gh` could read a filter another way than the copy does: a name that
/// differs from one of the copy in case only, or a bot.
fn select_pulls<'a>(
    pulls: &'a BTreeMap<u64, PullRequest>,
    list: &PullList<'_>,
) -> Option<Vec<&'a PullRequest>> {
    let all = pulls.values();
    for label in &list.labels {
        let names = all
            .clone()
            .flat_map(|pull| pull.labels.iter().map(|label| label.name.as_str()));
        if differs_in_case(label, names) {
            return None;
        }
    }
    if let Some(wanted) = list.head
        && differs_in_case(wanted, all.clone().map(|pull| pull.head_ref_name.as_str()))
    {
        return None;
    }
    if let Some(wanted) = list.base
        && differs_in_case(wanted, all.clone().map(|pull| pull.base_ref_name.as_str()))
    {
        return None;
    }
    if let Some(wanted) = list.author {
        if differs_in_case(
            wanted,
            all.clone().filter_map(|pull| pull.author.as_deref()),
        ) {
            return None;
        }
        // The filter of `gh` and GitHub for a bot is not known.
        let bot = all.clone().any(|pull| {
            pull.author_details
                .as_ref()
                .is_some_and(|actor| actor.is_bot && actor.login.eq_ignore_ascii_case(wanted))
        });
        if bot {
            return None;
        }
    }
    let mut selected: Vec<&PullRequest> = all
        .filter(|pull| match list.state {
            PullFilter::Open => pull.state == PullRequestState::Open,
            PullFilter::Closed => pull.state != PullRequestState::Open,
            PullFilter::Merged => pull.state == PullRequestState::Merged,
            PullFilter::All => true,
        })
        .filter(|pull| !list.draft || pull.is_draft)
        .filter(|pull| {
            list.labels
                .iter()
                .all(|label| pull.labels.iter().any(|have| have.name == *label))
        })
        .filter(|pull| list.head.is_none_or(|wanted| pull.head_ref_name == wanted))
        .filter(|pull| list.base.is_none_or(|wanted| pull.base_ref_name == wanted))
        .filter(|pull| {
            list.author
                .is_none_or(|wanted| pull.author.as_deref() == Some(wanted))
        })
        .collect();
    selected.sort_by(|a, b| (&b.created_at, b.number).cmp(&(&a.created_at, a.number)));
    selected.truncate(list.limit);
    Some(selected)
}

/// The JSON object `gh pr view --json <fields>` prints for the pull request,
/// without the new line: the keys sorted. `None` when the store lacks a detail
/// of a field.
fn render_pull(pull: &PullRequest, fields: &[&str]) -> Option<String> {
    let mut values = BTreeMap::new();
    for &field in fields {
        let value = match field {
            "number" => pull.number.to_string(),
            "title" => string(&pull.title),
            "state" => string(match pull.state {
                PullRequestState::Open => "OPEN",
                PullRequestState::Closed => "CLOSED",
                PullRequestState::Merged => "MERGED",
            }),
            "isDraft" => pull.is_draft.to_string(),
            "headRefName" => string(&pull.head_ref_name),
            "baseRefName" => string(&pull.base_ref_name),
            "url" => string(&pull.url),
            "author" => actor_object(pull.author.as_deref(), pull.author_details.as_ref())?,
            "createdAt" => string(&pull.created_at),
            "updatedAt" => string(&pull.updated_at),
            "closedAt" => pull.closed_at.as_deref().map_or_else(null, string),
            "mergedAt" => pull.merged_at.as_deref().map_or_else(null, string),
            "labels" => label_list(&pull.labels)?,
            "reviewDecision" => string(pull.review_decision.as_deref().unwrap_or_default()),
            "id" => string(&pull.node_id),
            // `gh` prints the ids of the repository and its owner too, which
            // the store does not keep: only none can be answered.
            "closingIssuesReferences" if pull.closes.is_empty() => "[]".to_owned(),
            _ => return None,
        };
        values.insert(field, value);
    }
    let members: Vec<String> = values
        .iter()
        .map(|(field, value)| format!("{}:{value}", string(field)))
        .collect();
    Some(format!("{{{}}}", members.join(",")))
}

/// The JSON object `gh repo view --json <fields>` prints for the repository,
/// without the new line: the keys sorted. `None` when the store lacks a detail
/// of a field.
fn render_repository(repository: &RepositoryInfo, fields: &[&str]) -> Option<String> {
    let mut values = BTreeMap::new();
    for &field in fields {
        let value = match field {
            "id" => string(&repository.id),
            "name" => string(&repository.name),
            "nameWithOwner" => string(&repository.name_with_owner),
            "url" => string(&repository.url),
            "owner" => object(&[
                ("id", string(&repository.owner_id)),
                ("login", string(&repository.owner_login)),
            ]),
            "defaultBranchRef" => {
                object(&[("name", string(repository.default_branch.as_deref()?))])
            }
            _ => return None,
        };
        values.insert(field, value);
    }
    let members: Vec<(&str, String)> = values.into_iter().collect();
    Some(object(&members))
}

/// Whether one of `names` is `wanted` in another case.
fn differs_in_case<'a>(wanted: &str, mut names: impl Iterator<Item = &'a str>) -> bool {
    names.any(|name| name != wanted && name.eq_ignore_ascii_case(wanted))
}

/// The title of the milestone `gh` finds for a number or a title: the number
/// when the text is one, else the exact title. `None` when there is none, and
/// `gh` fails.
fn milestone_title<'a>(milestones: &'a [MilestoneInfo], wanted: &str) -> Option<&'a str> {
    let found = match wanted.parse::<u64>() {
        Ok(number) => milestones
            .iter()
            .find(|milestone| milestone.number == number),
        Err(_) => milestones
            .iter()
            .find(|milestone| milestone.title == wanted),
    };
    found.map(|milestone| milestone.title.as_str())
}

fn state(state: State) -> &'static str {
    match state {
        State::Open => "OPEN",
        State::Closed => "CLOSED",
    }
}

pub(super) fn null() -> String {
    "null".to_owned()
}

/// A JSON string as Go writes it without HTML escaping: like `serde_json`, and
/// the line and paragraph separators escaped.
pub(super) fn string(text: &str) -> String {
    let json = serde_json::Value::from(text).to_string();
    json.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// An object with its keys in the order given.
pub(super) fn object(members: &[(&str, String)]) -> String {
    let members: Vec<String> = members
        .iter()
        .map(|(name, value)| format!("{}:{value}", string(name)))
        .collect();
    format!("{{{}}}", members.join(","))
}

/// The labels in the order of their creation, as GitHub lists them.
fn labels(issue: &Issue) -> Option<String> {
    if issue.label_details.len() != issue.labels.len() {
        return None;
    }
    label_list(&issue.label_details)
}

/// The labels in the order of their creation, as GitHub lists them.
fn label_list(details: &[Label]) -> Option<String> {
    let mut labels = Vec::new();
    for label in details {
        let created = database_id(&label.id, "LA_", "Label")?;
        let value = object(&[
            ("id", string(&label.id)),
            ("name", string(&label.name)),
            (
                "description",
                string(label.description.as_deref().unwrap_or_default()),
            ),
            ("color", string(&label.color)),
        ]);
        labels.push((created, value));
    }
    labels.sort();
    let labels: Vec<String> = labels.into_iter().map(|(_, value)| value).collect();
    Some(format!("[{}]", labels.join(",")))
}

fn milestone(issue: &Issue) -> Option<String> {
    let Some(title) = &issue.milestone else {
        return Some(null());
    };
    let details = issue
        .milestone_details
        .as_ref()
        .filter(|details| details.title == *title)?;
    Some(object(&[
        ("number", details.number.to_string()),
        ("title", string(&details.title)),
        (
            "description",
            string(details.description.as_deref().unwrap_or_default()),
        ),
        ("dueOn", details.due_on.as_deref().map_or_else(null, string)),
    ]))
}

/// `gh` asks for the id and name of a user only: anything else is a bot to it.
fn author(issue: &Issue) -> Option<String> {
    actor_object(issue.author.as_deref(), issue.author_details.as_ref())
}

fn actor_object(login: Option<&str>, details: Option<&Actor>) -> Option<String> {
    let login = login?;
    let actor = details.filter(|actor| actor.login == login)?;
    if actor.is_bot {
        return Some(object(&[
            ("is_bot", "true".to_owned()),
            ("login", string(&format!("app/{login}"))),
        ]));
    }
    database_id(&actor.id, "U_", "User")?;
    Some(object(&[
        ("id", string(&actor.id)),
        ("is_bot", "false".to_owned()),
        ("login", string(&actor.login)),
        ("name", string(actor.name.as_deref().unwrap_or_default())),
    ]))
}

/// At most one assignee: the store does not keep the order GitHub lists them in.
fn assignees(issue: &Issue) -> Option<String> {
    let actors: &[Actor] = &issue.assignee_details;
    if actors.len() != issue.assignees.len() || actors.len() > 1 {
        return None;
    }
    let mut assignees = Vec::new();
    for actor in actors {
        let database = database_id(&actor.id, "U_", "User")?;
        assignees.push(object(&[
            ("id", string(&actor.id)),
            ("login", string(&actor.login)),
            ("name", string(actor.name.as_deref().unwrap_or_default())),
            ("databaseId", database.to_string()),
        ]));
    }
    Some(format!("[{}]", assignees.join(",")))
}

/// The database id in a GraphQL node id of a type: the prefix and the base64 of
/// a `MessagePack` array with the id last, or the legacy base64 of
/// `<n>:<kind><id>`. `None` for a node of another type.
fn database_id(node_id: &str, prefix: &str, kind: &str) -> Option<u64> {
    if let Some(packed) = node_id.strip_prefix(prefix) {
        return last_packed_integer(&base64(packed)?);
    }
    let legacy = String::from_utf8(base64(node_id)?).ok()?;
    let (_, typed) = legacy.split_once(':')?;
    let digits = typed.strip_prefix(kind)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Standard or URL-safe base64, padded or not.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0_u32, 0_u32);
    for character in text.trim_end_matches('=').bytes() {
        let value = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }
    Some(bytes)
}

/// The last element of a `MessagePack` array of unsigned integers.
fn last_packed_integer(bytes: &[u8]) -> Option<u64> {
    let (&header, mut rest) = bytes.split_first()?;
    if !(0x91..=0x9f).contains(&header) {
        return None;
    }
    let mut last = None;
    for _ in 0..header - 0x90 {
        let (&marker, tail) = rest.split_first()?;
        let width = match marker {
            0x00..=0x7f => 0,
            0xcc => 1,
            0xcd => 2,
            0xce => 4,
            0xcf => 8,
            _ => return None,
        };
        let (digits, tail) = tail.split_at_checked(width)?;
        last = Some(if width == 0 {
            u64::from(marker)
        } else {
            digits
                .iter()
                .fold(0, |value, byte| (value << 8) | u64::from(*byte))
        });
        rest = tail;
    }
    rest.is_empty().then_some(last).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `gh issue view` prints, with the new line.
    fn rendered(issue: &Issue, fields: &[&str], url: Option<&str>) -> Option<String> {
        Some(render_object(issue, fields, url)? + "\n")
    }
    use crate::store::{IssueMilestone, Label};

    #[test]
    fn only_a_view_of_known_fields_with_jq_and_repo_is_answered() {
        assert_eq!(
            parse(&["issue", "view", "#7", "--json", "title,labels", "-Ro/r"]).ok(),
            Some(Call {
                target: Target::View(7),
                repo: Some("o/r"),
                fields: vec!["title", "labels"],
                jq: None,
            })
        );
        assert_eq!(
            parse(&[
                "issue",
                "view",
                "--jq=.title",
                "7",
                "--json=title",
                "-R",
                "o/r"
            ])
            .ok(),
            Some(Call {
                target: Target::View(7),
                repo: Some("o/r"),
                fields: vec!["title"],
                jq: Some(".title"),
            })
        );
        for args in [
            &["issue", "view", "7"][..],
            &["issue", "view", "7", "--json", "title,comments"],
            &["issue", "view", "7", "--json", "title", "--comments"],
            &["issue", "view", "7", "--json", "title", "-c"],
            &["issue", "view", "7", "--json", "title", "--web"],
            &["issue", "view", "7", "--json", "title", "-w"],
            &["issue", "view", "7", "--json", "title", "-t", "{{.title}}"],
            &["issue", "view", "7", "--json", "title", "--jq", ""],
            &["issue", "view", "7", "--json", "title", "--json", "body"],
            &["issue", "view", "7", "8", "--json", "title"],
            &[
                "issue",
                "view",
                "https://github.com/o/r/issues/7",
                "--json",
                "title",
            ],
            &["issue", "view", "7", "--json", ""],
            &["issue", "view", "7", "--json"],
            &["issue", "view", "--json", "title"],
            &["issue", "view", "7", "--json", "title", "--", "x"],
            // The filters of a list are no flags of a view.
            &["issue", "view", "7", "--json", "title", "--state", "all"],
            &["issue", "view", "7", "--json", "title", "-L", "5"],
            &["pr", "checks", "7", "--json", "name"],
            &["pr", "status", "--json", "title"],
        ] {
            assert_eq!(parse(args).ok(), None, "{args:?}");
        }
    }

    #[test]
    fn a_reason_names_the_first_field_or_flag_and_no_value() {
        for (args, reason) in [
            (&["issue", "view", "7"][..], "no-json"),
            (&["pr", "view", "-R", "o/r"], "no-json"),
            (&["issue", "view", "7", "--web"], "flag:--web"),
            (&["issue", "list", "--search=text", "--web"], "search:text"),
            (&["issue", "view", "7", "--search", "x"], "flag:--search"),
            (&["pr", "view", "7", "-S", "x"], "flag:-S"),
            (&["issue", "list", "--web", "--search", "x"], "flag:--web"),
            (&["pr", "list", "--state", "x", "-S", "y"], "flag:--state"),
            (&["issue", "view", "7", "-L", "5"], "flag:-L"),
            (&["pr", "list", "--state", "text"], "flag:--state"),
            (&["pr", "view", "7", "-d"], "flag:-d"),
            (&["issue", "view", "7", "--a_b=text"], "flag"),
            (&["issue", "view", "7", "--json"], "flag:--json"),
            (&["pr", "list", "--json", "title,files,x"], "field:files"),
            (&["issue", "view", "7", "--json", "a b"], "field"),
            (&["issue", "view", "7", "--json", "a\tb"], "field"),
            (&["issue", "view", "7", "--json", "ghp_x"], "field"),
            (&["issue", "view", "7", "--json", ""], "field"),
            (&["issue", "view", "--json", "title"], "other"),
            (&["issue", "list", "7", "--json", "title"], "other"),
        ] {
            let found = parse(args).map_err(|reason| reason.to_string());
            assert_eq!(found, Err(reason.to_owned()), "{args:?}");
        }
    }

    #[test]
    fn a_search_reason_names_each_qualifier_once_and_no_value() {
        for (search, reason) in [
            ("", "search:"),
            (" \t\n", "search:"),
            ("crash on start", "search:text"),
            (
                "label:a sort:updated-desc label:b no:assignee",
                "search:label+sort+no",
            ),
            (
                "-label:a label:b -author:x word",
                "search:-label+label+-author+text",
            ),
            (r#"label:"good first issue" is:open"#, "search:label+is"),
            (
                r#"milestone:"M 1 \" still M" no:label"#,
                "search:milestone+no",
            ),
            (r#""an exact: phrase""#, "search:text"),
            (r#"label:"not closed"#, "search:label"),
            ("secret:x -token:y Label:z :w", "search:other+-other"),
            ("-word -", "search:text"),
        ] {
            let args = ["issue", "list", "--search", search];
            let found = parse(&args).map_err(|reason| reason.to_string());
            assert_eq!(found, Err(reason.to_owned()), "{search:?}");
        }
    }

    #[test]
    fn a_search_reason_is_that_of_the_search_gh_uses() {
        for (args, reason) in [
            (&["--search"][..], "search:"),
            (&["-S"], "search:"),
            (&["--search="], "search:"),
            (&["-Sis:open"], "search:is"),
            (&["-S=is:open"], "search:is"),
            (&["--search=is:open x"], "search:is+text"),
            (&["--search", "is:open", "-S", "label:a"], "search:label"),
            (&["--search", "is:open", "--search=no:label"], "search:no"),
            (&["--search", "is:open", "--jq", "-Sx"], "search:is"),
            (&["--search", "is:open", "--web", "-Sno:label"], "search:no"),
        ] {
            for group in ["issue", "pr"] {
                let args = [&[group, "list"], args].concat();
                let found = parse(&args).map_err(|reason| reason.to_string());
                assert_eq!(found, Err(reason.to_owned()), "{args:?}");
            }
        }
    }

    #[test]
    fn a_repository_name_that_is_not_plain_is_not_logged() {
        assert_eq!(
            Reason::no_store("O-1", ".github_x").to_string(),
            "no-store:O-1/.github_x"
        );
        assert_eq!(
            Reason::refresh("O-1", ".github_x").to_string(),
            "refresh:O-1/.github_x"
        );
        for (owner, repo) in [("o", "r?token=x"), ("a b", "r"), ("o", "")] {
            assert_eq!(Reason::no_store(owner, repo), Reason::Other);
            assert_eq!(Reason::refresh(owner, repo).to_string(), "refresh");
        }
    }

    #[test]
    fn a_repository_view_takes_known_fields_jq_and_a_name_with_its_owner() {
        let view = |named: Option<&'static str>, jq: Option<&'static str>| {
            Some(Call {
                target: Target::Repository(named),
                repo: None,
                fields: vec!["nameWithOwner", "owner"],
                jq,
            })
        };
        for (args, expected) in [
            (&["--json", "nameWithOwner,owner"][..], view(None, None)),
            (
                &["O/r", "--json=nameWithOwner,owner", "-q", ".url"],
                view(Some("O/r"), Some(".url")),
            ),
            (
                &["--json", "nameWithOwner,owner", "--jq=.x", "ghe.dev/o/r"],
                view(Some("ghe.dev/o/r"), Some(".x")),
            ),
        ] {
            let args = [&["repo", "view"], args].concat();
            assert_eq!(parse(&args).ok(), expected, "{args:?}");
        }
        for args in [
            &["view"][..],
            &["view", "o/r"],
            &["view", "--json"],
            &["view", "--json", ""],
            &["view", "--json", "name,description"],
            &["view", "--json", "isPrivate"],
            &["view", "--json", "name", "--json", "url"],
            &["view", "--json", "name", "--jq", ""],
            &["view", "--json", "name", "--web"],
            &["view", "--json", "name", "-w"],
            &["view", "--json", "name", "--branch", "main"],
            &["view", "--json", "name", "-t", "{{.name}}"],
            // An error of `gh`: the command has no such flag.
            &["view", "--json", "name", "-R", "o/r"],
            &["view", "o/r", "o/r", "--json", "name"],
            // The owner is the user of the token, or part of a URL.
            &["view", "r", "--json", "name"],
            &["view", "", "--json", "name"],
            &["view", "https://github.com/o/r", "--json", "name"],
            &["view", "git@github.com:o/r", "--json", "name"],
            &["list", "--json", "name"],
        ] {
            let args = [&["repo"], args].concat();
            assert_eq!(parse(&args).ok(), None, "{args:?}");
        }
    }

    fn pull_call<'a>(args: &[&'a str]) -> Option<Call<'a>> {
        let mut call = vec!["pr"];
        call.extend_from_slice(args);
        parse(&call).ok()
    }

    #[test]
    fn a_pull_request_view_names_a_number_a_branch_or_the_current_one() {
        let view = |selector: Selector<'static>| {
            Some(Call {
                target: Target::PullView(selector),
                repo: Some("o/r"),
                fields: vec!["title", "isDraft"],
                jq: None,
            })
        };
        let tail = ["--json", "title,isDraft", "-Ro/r"];
        for (words, selector) in [
            (&["view", "7"][..], Selector::Number(7)),
            (&["view", "#7"], Selector::Number(7)),
            (&["view", "feat/7-x"], Selector::Branch("feat/7-x")),
        ] {
            let mut args = words.to_vec();
            args.extend_from_slice(&tail);
            assert_eq!(pull_call(&args), view(selector), "{args:?}");
        }
        // Without `-R` the current branch is the one; with it `gh` refuses.
        assert_eq!(
            pull_call(&["view", "--json", "title"]),
            Some(Call {
                target: Target::PullView(Selector::Current),
                repo: None,
                fields: vec!["title"],
                jq: None,
            })
        );
        for args in [
            &["view", "--json", "title", "-Ro/r"][..],
            &["view", "--json", "title", "--repo", "o/r"],
            &["view", "7", "--json", "title", "--json", "url"][..],
            &["view", "7", "8", "--json", "title"],
            &["view", "https://github.com/o/r/pull/7", "--json", "title"],
            &["view", "fork:feat", "--json", "title"],
            &["view", "#feat", "--json", "title"],
            &["view", "7", "--json", "statusCheckRollup"],
            &["view", "7", "--json", "reviews,title"],
            &["view", "7", "--json", "files"],
            &["view", "7", "--json", "title", "--web"],
            &["view", "7", "--json", "title", "--comments"],
            &["view", "7", "--json", "title", "--jq", ""],
            &["view", "7", "--json", "title", "--state", "all"],
            &["view", "7", "--json", "title", "-d"],
            &["view", "7"],
            &["view", "--json", "title", "--search", "x"],
        ] {
            assert_eq!(pull_call(args), None, "{args:?}");
        }
    }

    fn pull_list<'a>(args: &[&'a str]) -> Option<PullList<'a>> {
        let mut call = vec!["pr", "list", "--json", "title"];
        call.extend_from_slice(args);
        match parse(&call).ok()?.target {
            Target::PullList(list) => Some(list),
            _ => None,
        }
    }

    #[test]
    fn a_pull_request_list_takes_the_filters_agents_use() {
        assert_eq!(
            pull_list(&[]),
            Some(PullList {
                state: PullFilter::Open,
                labels: vec![],
                head: None,
                base: None,
                author: None,
                draft: false,
                limit: 30,
            })
        );
        assert_eq!(
            pull_list(&[
                "-s",
                "merged",
                "--label=a",
                "-lb",
                "-H",
                "feat/x",
                "--base=main",
                "-A=octocat",
                "--draft",
                "-L",
                "5",
            ]),
            Some(PullList {
                state: PullFilter::Merged,
                labels: vec!["a", "b"],
                head: Some("feat/x"),
                base: Some("main"),
                author: Some("octocat"),
                draft: true,
                limit: 5,
            })
        );
        assert_eq!(
            pull_list(&["-d", "--state=closed"]).map(|list| (list.draft, list.state)),
            Some((true, PullFilter::Closed))
        );
    }

    #[test]
    fn a_pull_request_list_with_any_other_flag_or_value_is_not_answered() {
        for args in [
            &["--search", "x"][..],
            &["-S", "x"],
            &["--app", "x"],
            &["--web"],
            &["--template", "x"],
            &["7"],
            &["--state", "OPEN"],
            &["--state", "open", "--state", "closed"],
            &["--limit", "0"],
            &["--limit", "x"],
            &["--limit", "1", "--limit", "2"],
            &["--label", ""],
            &["--label", "a,b"],
            &["--head", "fork:feat"],
            &["--head", ""],
            &["--head", "a", "--head", "b"],
            &["--base", "a", "-B", "b"],
            &["--author", "app/renovate"],
            &["--author", "@me"],
            &["--draft=false"],
            &["--draft", "--draft"],
            &["-dl", "x"],
            &["--assignee", "x"],
            &["--milestone", "x"],
            &["--label"],
        ] {
            assert_eq!(pull_list(args), None, "{args:?}");
        }
    }

    fn list<'a>(args: &[&'a str]) -> Option<List<'a>> {
        let mut call = vec!["issue", "list", "--json", "title"];
        call.extend_from_slice(args);
        match parse(&call).ok()?.target {
            Target::List(list) => Some(list),
            Target::View(_) | Target::PullView(_) | Target::PullList(_) | Target::Repository(_) => {
                None
            }
        }
    }

    #[test]
    fn a_list_takes_the_filters_agents_use() {
        assert_eq!(
            list(&[]),
            Some(List {
                state: StateFilter::Open,
                labels: vec![],
                milestone: None,
                assignee: None,
                author: None,
                limit: 30,
            })
        );
        assert_eq!(
            list(&[
                "-s",
                "all",
                "--label=a",
                "-lb",
                "-m",
                "M1",
                "--assignee",
                "hubot",
                "-A=octocat",
                "-L",
                "5",
            ]),
            Some(List {
                state: StateFilter::All,
                labels: vec!["a", "b"],
                milestone: Some("M1"),
                assignee: Some("hubot"),
                author: Some("octocat"),
                limit: 5,
            })
        );
        assert_eq!(
            list(&["--state=closed"]).map(|list| list.state),
            Some(StateFilter::Closed)
        );
    }

    #[test]
    fn a_list_with_any_other_flag_or_value_is_not_answered() {
        for args in [
            &["--search", "x"][..],
            &["-S", "x"],
            &["--app", "x"],
            &["--mention", "x"],
            &["--web"],
            &["--template", "x"],
            &["7"],
            &["--state", "merged"],
            &["--state", "OPEN"],
            &["--state", "open", "--state", "closed"],
            &["--limit", "0"],
            &["--limit", "-1"],
            &["--limit", "x"],
            &["--limit", "1", "--limit", "2"],
            &["--label", ""],
            &["--label", "a,b"],
            &["--milestone", ""],
            &["--milestone", "1", "-m", "2"],
            &["--assignee", "@me"],
            &["--assignee", ""],
            &["--assignee", "a", "--assignee", "b"],
            &["--author", "app/renovate"],
            &["--author", "@me"],
            &["--label"],
        ] {
            assert_eq!(list(args), None, "{args:?}");
        }
    }

    #[test]
    fn node_ids_give_their_database_ids() {
        // Recorded from `gh issue view --json assignees` and GitHub.
        assert_eq!(database_id("U_kgDOB2EpqA", "U_", "User"), Some(123_808_168));
        assert_eq!(
            database_id("MDQ6VXNlcjM5NDg0MjAz", "U_", "User"),
            Some(39_484_203)
        );
        assert_eq!(
            database_id("MDQ6VXNlcjUwNDczNjU=", "U_", "User"),
            Some(5_047_365)
        );
        // A bot and a mannequin are no users.
        assert_eq!(database_id("BOT_kgDOBb1Ilw", "U_", "User"), None);
        assert_eq!(database_id("MDM6Qm90MjM=", "U_", "User"), None);
        assert_eq!(database_id("", "U_", "User"), None);
        assert_eq!(database_id("U_!!", "U_", "User"), None);
        let older = database_id("LA_kwDOWab3T88AAAADJ7t1_g", "LA_", "Label");
        let newer = database_id("LA_kwDOWab3T88AAAADJ7t2Bg", "LA_", "Label");
        assert!(older.is_some() && older < newer, "{older:?} {newer:?}");
    }

    fn issue() -> Issue {
        let user = |id: &str, login: &str, name: Option<&str>| Actor {
            id: id.to_owned(),
            login: login.to_owned(),
            name: name.map(str::to_owned),
            is_bot: false,
        };
        Issue {
            number: 7,
            title: "a <b> & \u{2028}\"c\"".to_owned(),
            body: "line\r\n\tend\u{1}".to_owned(),
            author: Some("octocat".to_owned()),
            state: State::Closed,
            state_reason: Some("not_planned".to_owned()),
            milestone: Some("M1".to_owned()),
            labels: vec!["b".to_owned(), "a".to_owned()],
            assignees: vec!["hubot".to_owned()],
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            updated_at: "2026-12-02T00:00:00Z".to_owned(),
            closed_at: Some("2026-12-03T00:00:00Z".to_owned()),
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: Vec::new(),
            node_id: Some("I_kwDOA".to_owned()),
            author_details: Some(user("MDQ6VXNlcjUwNDczNjU=", "octocat", None)),
            milestone_details: Some(IssueMilestone {
                number: 1,
                title: "M1".to_owned(),
                description: None,
                due_on: Some("2027-01-04T00:00:00Z".to_owned()),
            }),
            // Sorted by name; `b` was created first.
            label_details: vec![
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t2Bg".to_owned(),
                    name: "a".to_owned(),
                    color: "0e8a16".to_owned(),
                    description: Some("first".to_owned()),
                },
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t1_g".to_owned(),
                    name: "b".to_owned(),
                    color: "d73a4a".to_owned(),
                    description: None,
                },
            ],
            assignee_details: vec![user("U_kgDOB2EpqA", "hubot", Some("Hu Bot"))],
            project_items: Vec::new(),
        }
    }

    #[test]
    fn renders_the_fields_as_gh_prints_them() {
        let fields = FIELDS.to_vec();
        let url = Some("https://github.com/O/R/issues/7");
        assert_eq!(
            rendered(&issue(), &fields, url).as_deref(),
            Some(concat!(
                r#"{"assignees":[{"id":"U_kgDOB2EpqA","login":"hubot","name":"Hu Bot","databaseId":123808168}],"#,
                r#""author":{"id":"MDQ6VXNlcjUwNDczNjU=","is_bot":false,"login":"octocat","name":""},"#,
                r#""body":"line\r\n\tend\u0001","closed":true,"closedAt":"2026-12-03T00:00:00Z","#,
                r#""createdAt":"2026-12-01T00:00:00Z","id":"I_kwDOA","#,
                r#""labels":[{"id":"LA_kwDOWab3T88AAAADJ7t1_g","name":"b","description":"","color":"d73a4a"},"#,
                r#"{"id":"LA_kwDOWab3T88AAAADJ7t2Bg","name":"a","description":"first","color":"0e8a16"}],"#,
                r#""milestone":{"number":1,"title":"M1","description":"","dueOn":"2027-01-04T00:00:00Z"},"#,
                r#""number":7,"state":"CLOSED","stateReason":"NOT_PLANNED","#,
                r#""title":"a <b> & \u2028\"c\"","updatedAt":"2026-12-02T00:00:00Z","#,
                r#""url":"https://github.com/O/R/issues/7"}"#,
                "\n"
            ))
        );
    }

    #[test]
    fn renders_absent_values_and_a_bot_as_gh_does() {
        let mut open = issue();
        open.state = State::Open;
        open.state_reason = None;
        open.closed_at = None;
        open.milestone = None;
        open.milestone_details = None;
        open.labels.clear();
        open.label_details.clear();
        open.assignees.clear();
        open.assignee_details.clear();
        open.author = Some("renovate".to_owned());
        open.author_details = Some(Actor {
            id: "BOT_kgDOBb1Ilw".to_owned(),
            login: "renovate".to_owned(),
            name: None,
            is_bot: true,
        });
        let fields = [
            "state",
            "stateReason",
            "closed",
            "closedAt",
            "milestone",
            "labels",
            "assignees",
            "author",
        ];
        assert_eq!(
            rendered(&open, &fields, None).as_deref(),
            Some(concat!(
                r#"{"assignees":[],"author":{"is_bot":true,"login":"app/renovate"},"#,
                r#""closed":false,"closedAt":null,"labels":[],"milestone":null,"#,
                r#""state":"OPEN","stateReason":""}"#,
                "\n"
            ))
        );
    }

    #[test]
    fn a_detail_the_store_lacks_is_no_answer() {
        type Lack = fn(&mut Issue);
        let lacks: [(&str, Lack); 9] = [
            ("labels", |issue| issue.label_details.truncate(1)),
            ("assignees", |issue| issue.assignee_details.clear()),
            ("assignees", |issue| {
                issue.assignees.push("second".to_owned());
                issue
                    .assignee_details
                    .push(issue.assignee_details[0].clone());
            }),
            ("author", |issue| issue.author_details = None),
            ("author", |issue| issue.author = None),
            // A mannequin is no user and no bot.
            ("author", |issue| {
                if let Some(actor) = &mut issue.author_details {
                    actor.id = "MDk6TWFubmVxdWluMQ==".to_owned();
                }
            }),
            ("milestone", |issue| issue.milestone_details = None),
            ("id", |issue| issue.node_id = None),
            ("url", |_| {}),
        ];
        for (field, lack) in lacks {
            let mut lacking = issue();
            lack(&mut lacking);
            assert_eq!(rendered(&lacking, &[field], None), None, "{field}");
        }
    }

    /// Issues 1 to 5: `created` is the day of December 2026 each was opened.
    fn snapshot() -> Snapshot {
        let milestone = |number: u64, title: &str| MilestoneInfo {
            number,
            title: title.to_owned(),
            description: None,
            state: State::Open,
            due_on: None,
            html_url: format!("https://github.com/o/r/milestone/{number}"),
            open_issues: 0,
            closed_issues: 0,
        };
        let make = |number: u64,
                    day: u8,
                    state: State,
                    labels: &[&str],
                    milestone: Option<&str>,
                    assignee: Option<&str>,
                    author: &str| {
            let mut issue = issue();
            issue.number = number;
            issue.state = state;
            issue.created_at = format!("2026-12-{day:02}T00:00:00Z");
            issue.labels = labels.iter().map(|label| (*label).to_owned()).collect();
            issue.milestone = milestone.map(str::to_owned);
            issue.assignees = assignee.iter().map(|login| (*login).to_owned()).collect();
            issue.author = Some(author.to_owned());
            issue
        };
        let issues = [
            make(
                1,
                1,
                State::Closed,
                &["a"],
                Some("M1"),
                Some("hubot"),
                "octocat",
            ),
            make(2, 3, State::Open, &["a", "b"], Some("M1"), None, "octocat"),
            make(3, 3, State::Open, &["b"], None, Some("hubot"), "mona"),
            make(4, 2, State::Closed, &[], Some("M2"), None, "mona"),
            make(
                5,
                4,
                State::Open,
                &["a", "b"],
                Some("M2"),
                Some("hubot"),
                "mona",
            ),
        ];
        Snapshot {
            issues: issues
                .into_iter()
                .map(|issue| (issue.number, issue))
                .collect(),
            blockers: BTreeMap::new(),
            milestones: vec![milestone(1, "M1"), milestone(2, "M2")],
            last_refresh: None,
        }
    }

    fn selected(args: &[&str]) -> Option<Vec<u64>> {
        let list = list(args)?;
        let snapshot = snapshot();
        let issues = select(&snapshot, &list)?;
        Some(issues.iter().map(|issue| issue.number).collect())
    }

    #[test]
    fn a_list_is_ordered_by_creation_newest_first() {
        // Open by default; 3 and 2 were created in the same second, the
        // higher number first.
        assert_eq!(selected(&[]), Some(vec![5, 3, 2]));
        assert_eq!(selected(&["-s", "closed"]), Some(vec![4, 1]));
        assert_eq!(selected(&["-s", "all"]), Some(vec![5, 3, 2, 4, 1]));
    }

    #[test]
    fn a_list_is_cut_at_the_limit_after_the_order() {
        assert_eq!(selected(&["-s", "all", "-L", "2"]), Some(vec![5, 3]));
        assert_eq!(
            selected(&["-s", "all", "-L", "99"]),
            Some(vec![5, 3, 2, 4, 1])
        );
    }

    #[test]
    fn every_label_must_match() {
        assert_eq!(selected(&["-s", "all", "-l", "a"]), Some(vec![5, 2, 1]));
        assert_eq!(
            selected(&["-s", "all", "-l", "a", "-l", "b"]),
            Some(vec![5, 2])
        );
        assert_eq!(selected(&["-l", "none"]), Some(vec![]));
        // `gh` may match another case: it decides.
        assert_eq!(selected(&["-l", "A"]), None);
    }

    #[test]
    fn a_milestone_is_found_by_number_or_title() {
        assert_eq!(selected(&["-s", "all", "-m", "M1"]), Some(vec![2, 1]));
        assert_eq!(selected(&["-s", "all", "-m", "2"]), Some(vec![5, 4]));
        // No such milestone: `gh` fails.
        assert_eq!(selected(&["-m", "3"]), None);
        assert_eq!(selected(&["-m", "M3"]), None);
        assert_eq!(selected(&["-m", "m1"]), None);
    }

    #[test]
    fn assignee_and_author_match_a_login() {
        assert_eq!(selected(&["-s", "all", "-a", "hubot"]), Some(vec![5, 3, 1]));
        assert_eq!(selected(&["-s", "all", "-A", "mona"]), Some(vec![5, 3, 4]));
        assert_eq!(
            selected(&["-s", "all", "-a", "hubot", "-A", "mona", "-l", "b"]),
            Some(vec![5, 3])
        );
        assert_eq!(selected(&["-a", "nobody"]), Some(vec![]));
        assert_eq!(selected(&["-a", "HUBOT"]), None);
        assert_eq!(selected(&["-A", "Mona"]), None);
    }

    #[test]
    fn a_bot_author_is_left_to_gh() {
        let mut snapshot = snapshot();
        if let Some(issue) = snapshot.issues.get_mut(&3) {
            issue.author = Some("renovate".to_owned());
            issue.author_details = Some(Actor {
                id: "BOT_kgDOBb1Ilw".to_owned(),
                login: "renovate".to_owned(),
                name: None,
                is_bot: true,
            });
        }
        let list = list(&["-A", "renovate"]);
        assert_eq!(list.and_then(|list| select(&snapshot, &list)), None);
    }

    fn pull() -> PullRequest {
        PullRequest {
            number: 9,
            node_id: "PR_kwDOA".to_owned(),
            title: "feat: nine <b>".to_owned(),
            state: PullRequestState::Merged,
            is_draft: false,
            head_ref_name: "feat/9-x".to_owned(),
            base_ref_name: "main".to_owned(),
            author: Some("octocat".to_owned()),
            author_details: Some(Actor {
                id: "MDQ6VXNlcjUwNDczNjU=".to_owned(),
                login: "octocat".to_owned(),
                name: Some("The Octocat".to_owned()),
                is_bot: false,
            }),
            review_decision: None,
            url: "https://github.com/O/R/pull/9".to_owned(),
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            updated_at: "2026-12-02T00:00:00Z".to_owned(),
            closed_at: Some("2026-12-02T00:00:00Z".to_owned()),
            merged_at: Some("2026-12-02T00:00:00Z".to_owned()),
            // Sorted by name; `b` was created first.
            labels: vec![
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t2Bg".to_owned(),
                    name: "a".to_owned(),
                    color: "0e8a16".to_owned(),
                    description: Some("first".to_owned()),
                },
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t1_g".to_owned(),
                    name: "b".to_owned(),
                    color: "d73a4a".to_owned(),
                    description: None,
                },
            ],
            closes: Vec::new(),
        }
    }

    #[test]
    fn renders_a_pull_request_as_gh_prints_it() {
        let fields = PULL_FIELDS.to_vec();
        assert_eq!(
            render_pull(&pull(), &fields).as_deref(),
            Some(concat!(
                r#"{"author":{"id":"MDQ6VXNlcjUwNDczNjU=","is_bot":false,"login":"octocat","name":"The Octocat"},"#,
                r#""baseRefName":"main","closedAt":"2026-12-02T00:00:00Z","closingIssuesReferences":[],"#,
                r#""createdAt":"2026-12-01T00:00:00Z","headRefName":"feat/9-x","id":"PR_kwDOA","isDraft":false,"#,
                r#""labels":[{"id":"LA_kwDOWab3T88AAAADJ7t1_g","name":"b","description":"","color":"d73a4a"},"#,
                r#"{"id":"LA_kwDOWab3T88AAAADJ7t2Bg","name":"a","description":"first","color":"0e8a16"}],"#,
                r#""mergedAt":"2026-12-02T00:00:00Z","number":9,"reviewDecision":"","state":"MERGED","#,
                r#""title":"feat: nine <b>","updatedAt":"2026-12-02T00:00:00Z","url":"https://github.com/O/R/pull/9"}"#,
            ))
        );
        let mut open = pull();
        open.state = PullRequestState::Open;
        open.is_draft = true;
        open.closed_at = None;
        open.merged_at = None;
        open.review_decision = Some("APPROVED".to_owned());
        assert_eq!(
            render_pull(
                &open,
                &["state", "isDraft", "closedAt", "mergedAt", "reviewDecision"]
            )
            .as_deref(),
            Some(concat!(
                r#"{"closedAt":null,"isDraft":true,"mergedAt":null,"#,
                r#""reviewDecision":"APPROVED","state":"OPEN"}"#
            ))
        );
        let mut closed = pull();
        closed.state = PullRequestState::Closed;
        assert_eq!(
            render_pull(&closed, &["state"]).as_deref(),
            Some(r#"{"state":"CLOSED"}"#)
        );
    }

    #[test]
    fn a_pull_request_detail_the_store_lacks_is_no_answer() {
        type Lack = fn(&mut PullRequest);
        let lacks: [(&str, Lack); 5] = [
            ("author", |pull| pull.author_details = None),
            ("author", |pull| pull.author = None),
            // A mannequin is no user and no bot.
            ("author", |pull| {
                if let Some(actor) = &mut pull.author_details {
                    actor.id = "MDk6TWFubmVxdWluMQ==".to_owned();
                }
            }),
            ("labels", |pull| pull.labels[0].id = "x".to_owned()),
            // `gh` prints the ids of the repository and its owner.
            ("closingIssuesReferences", |pull| {
                pull.closes.push(crate::store::IssueRef {
                    repo: "r".to_owned(),
                    number: 2,
                });
            }),
        ];
        for (field, lack) in lacks {
            let mut lacking = pull();
            lack(&mut lacking);
            assert_eq!(render_pull(&lacking, &[field]), None, "{field}");
        }
    }

    /// Pull requests 1 to 5, created on the days 1 to 4 of December 2026.
    fn pulls() -> BTreeMap<u64, PullRequest> {
        use PullRequestState::{Closed, Merged, Open};
        let make = |number: u64,
                    day: u8,
                    state: PullRequestState,
                    draft: bool,
                    labels: &[&str],
                    base: &str,
                    author: &str| {
            let mut pull = pull();
            pull.number = number;
            pull.state = state;
            pull.is_draft = draft;
            pull.created_at = format!("2026-12-{day:02}T00:00:00Z");
            pull.head_ref_name = format!("feat/{number}-x");
            pull.base_ref_name = base.to_owned();
            pull.author = Some(author.to_owned());
            pull.labels
                .retain(|label| labels.contains(&label.name.as_str()));
            pull
        };
        [
            make(1, 1, Merged, false, &["a"], "main", "octocat"),
            make(2, 3, Open, false, &["a", "b"], "main", "octocat"),
            make(3, 3, Open, true, &["b"], "next", "mona"),
            make(4, 2, Closed, false, &[], "next", "mona"),
            make(5, 4, Open, true, &["a", "b"], "main", "mona"),
        ]
        .into_iter()
        .map(|pull| (pull.number, pull))
        .collect()
    }

    fn selected_pulls(args: &[&str]) -> Option<Vec<u64>> {
        let list = pull_list(args)?;
        let pulls = pulls();
        let selected = select_pulls(&pulls, &list)?;
        Some(selected.iter().map(|pull| pull.number).collect())
    }

    #[test]
    fn pull_requests_are_selected_by_state_newest_first() {
        // 3 and 2 were created in the same second, the higher number first.
        assert_eq!(selected_pulls(&[]), Some(vec![5, 3, 2]));
        // `gh` lists the merged ones as closed.
        assert_eq!(selected_pulls(&["-s", "closed"]), Some(vec![4, 1]));
        assert_eq!(selected_pulls(&["-s", "merged"]), Some(vec![1]));
        assert_eq!(selected_pulls(&["-s", "all"]), Some(vec![5, 3, 2, 4, 1]));
        assert_eq!(selected_pulls(&["-s", "all", "-L", "2"]), Some(vec![5, 3]));
    }

    #[test]
    fn pull_requests_are_selected_by_each_filter() {
        assert_eq!(selected_pulls(&["--draft"]), Some(vec![5, 3]));
        assert_eq!(selected_pulls(&["-l", "a"]), Some(vec![5, 2]));
        assert_eq!(selected_pulls(&["-l", "a", "-l", "b"]), Some(vec![5, 2]));
        assert_eq!(
            selected_pulls(&["-s", "all", "-l", "a"]),
            Some(vec![5, 2, 1])
        );
        assert_eq!(selected_pulls(&["-l", "none"]), Some(vec![]));
        assert_eq!(selected_pulls(&["-B", "next"]), Some(vec![3]));
        assert_eq!(
            selected_pulls(&["-s", "all", "-B", "next"]),
            Some(vec![3, 4])
        );
        assert_eq!(selected_pulls(&["-H", "feat/2-x"]), Some(vec![2]));
        assert_eq!(selected_pulls(&["-H", "feat/4-x"]), Some(vec![]));
        assert_eq!(
            selected_pulls(&["-s", "all", "-A", "mona"]),
            Some(vec![5, 3, 4])
        );
        assert_eq!(
            selected_pulls(&["-A", "mona", "-d", "-B", "main"]),
            Some(vec![5])
        );
    }

    #[test]
    fn a_name_in_another_case_or_a_bot_author_is_left_to_gh() {
        for args in [
            &["-l", "A"][..],
            &["-H", "FEAT/2-x"],
            &["-B", "Main"],
            &["-A", "Mona"],
        ] {
            assert_eq!(selected_pulls(args), None, "{args:?}");
        }
        let mut pulls = pulls();
        if let Some(pull) = pulls.get_mut(&3) {
            pull.author = Some("renovate".to_owned());
            pull.author_details = Some(Actor {
                id: "BOT_kgDOBb1Ilw".to_owned(),
                login: "renovate".to_owned(),
                name: None,
                is_bot: true,
            });
        }
        let list = pull_list(&["-A", "renovate"]);
        assert_eq!(list.and_then(|list| select_pulls(&pulls, &list)), None);
    }

    #[test]
    fn a_view_finds_a_number_or_the_only_pull_request_of_a_branch() {
        let mut pulls = pulls();
        let number = |selector| find_pull(&pulls, &selector).map(|pull| pull.number);
        assert_eq!(number(Selector::Number(4)), Some(4));
        assert_eq!(number(Selector::Number(99)), None);
        assert_eq!(number(Selector::Branch("feat/3-x")), Some(3));
        assert_eq!(number(Selector::Branch("feat/99-x")), None);
        assert_eq!(number(Selector::Branch("FEAT/3-x")), None);
        assert_eq!(number(Selector::Current), None);
        // Two with one head: `gh` decides, an open one first.
        if let Some(pull) = pulls.get_mut(&4) {
            pull.head_ref_name = "feat/3-x".to_owned();
        }
        assert_eq!(find_pull(&pulls, &Selector::Branch("feat/3-x")), None);
    }
}
