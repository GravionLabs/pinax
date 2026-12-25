//! Marks the issues and pull requests a `gh` call wrote as stale in their store,
//! so that the next refresh reads them again although the copy is young.
//!
//! The wrapper knows these writes: the writing `gh issue` subcommands,
//! the writing `gh pr` subcommands, `gh api` with `POST`, `PATCH`, `PUT` or `DELETE` on an issue
//! route, `gh api -X PUT` on the merge route of a pull request and GraphQL
//! mutations through `gh api graphql`. A merge also marks the issues the pull
//! request closes, as the mirror knows them before the call. A call whose
//! targets it cannot name marks the whole repository. Marking never changes the
//! call: an error goes to `gh-calls/errors.log`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::process::{Command, ExitStatus, Stdio};
use std::time::SystemTime;

use super::mirror::{self, Selector};
use super::{Gh, log};
use crate::store::{self, Mirror, PullRequestState};
use crate::sync::rfc3339;

const DEFAULT_HOST: &str = "github.com";
/// The URL `gh issue create` or `gh pr create` prints is at the end of this much
/// output.
const KEPT_OUTPUT: usize = 64 * 1024;

/// A call that changes issues when it succeeds.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Write {
    /// `gh issue create` or `gh pr create`: the number is in the output.
    Create { repo: Option<String> },
    /// Another writing `gh issue` subcommand: the issues named, those linked
    /// by flags and the repository an issue is transferred to.
    Issues {
        repo: Option<String>,
        issues: Vec<String>,
        linked: Vec<String>,
        destination: Option<String>,
    },
    /// Another writing `gh pr` subcommand: `merge`, `edit`, `close`, `reopen`,
    /// `ready` or `comment`.
    Pull {
        repo: Option<String>,
        /// A number, URL or branch; `None` for the branch that is checked out.
        pull: Option<String>,
        /// Whether every flag is a known one: the value of an unknown flag and
        /// the pull request are not told apart.
        certain: bool,
        merges: bool,
    },
    /// `gh api` on an issue or merge route.
    Api {
        hostname: Option<String>,
        route: String,
        /// The ID of the issue comment the call edits.
        edited_comment: Option<u64>,
    },
    /// `gh api graphql` with a mutation, or with a body that had to be read
    /// from stdin to see that it is none.
    Graphql {
        hostname: Option<String>,
        /// Owner and name, when the variables of the call hold them.
        repo: Option<(String, String)>,
        mutation: bool,
        /// What was read from stdin, for `gh` to read again.
        stdin: Option<Vec<u8>>,
    },
}

/// The write a call makes, if it is one the wrapper knows.
pub(super) fn write_of(args: &[OsString]) -> Option<Write> {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    match args.split_first()? {
        (&"api", rest) => api_write(&args, rest),
        (&"issue", rest) => issue_write(rest),
        (&"pr", rest) => pull_write(rest),
        _ => None,
    }
}

fn pull_write(args: &[&str]) -> Option<Write> {
    // The subcommand decides which flags take no value.
    let command = *parse(args, &[], &[]).words.first()?;
    // The flags without a value, their short forms and the flags with one.
    let (booleans, short, valued): (&[&str], &[char], &[&str]) = match command {
        "create" | "new" => (
            &[
                "draft",
                "dry-run",
                "editor",
                "fill",
                "fill-first",
                "fill-verbose",
                "no-maintainer-edit",
                "web",
            ],
            &['d', 'e', 'f', 'w'],
            &[],
        ),
        "merge" => (
            &[
                "admin",
                "auto",
                "delete-branch",
                "disable-auto",
                "merge",
                "rebase",
                "squash",
            ],
            &['d', 'm', 'r', 's'],
            &[
                "author-email",
                "A",
                "body",
                "b",
                "body-file",
                "F",
                "match-head-commit",
                "subject",
                "t",
            ],
        ),
        "edit" => (
            &["remove-milestone"],
            &[],
            &[
                "add-assignee",
                "add-label",
                "add-project",
                "add-reviewer",
                "attach",
                "base",
                "B",
                "body",
                "b",
                "body-file",
                "F",
                "milestone",
                "m",
                "remove-assignee",
                "remove-label",
                "remove-project",
                "remove-reviewer",
                "title",
                "t",
            ],
        ),
        "close" => (&["delete-branch"], &['d'], &["comment", "c"]),
        "reopen" => (&[], &[], &["comment", "c"]),
        "ready" => (&["undo"], &[], &[]),
        "comment" => (
            &[
                "create-if-none",
                "delete-last",
                "edit-last",
                "editor",
                "web",
                "yes",
            ],
            &['e', 'w'],
            &["attach", "body", "b", "body-file", "F"],
        ),
        _ => return None,
    };
    let parsed = parse(args, booleans, short);
    if parsed.help {
        return None;
    }
    let repo = parsed.last(&["repo", "R"]);
    if matches!(command, "create" | "new") {
        return Some(Write::Create { repo });
    }
    Some(Write::Pull {
        repo,
        pull: parsed.words.get(1).map(|&pull| pull.to_owned()),
        // A flag without a value has one in the form `--squash=true`.
        certain: parsed.flags.iter().all(|(name, _)| {
            matches!(*name, "repo" | "R") || valued.contains(name) || booleans.contains(name)
        }),
        merges: command == "merge",
    })
}

fn issue_write(args: &[&str]) -> Option<Write> {
    // The subcommand decides which flags take no value.
    let command = *parse(args, &[], &[]).words.first()?;
    let (booleans, short): (&[&str], &[char]) = match command {
        "create" | "new" => (&["web", "editor"], &['w', 'e']),
        "edit" => (&["remove-milestone", "remove-parent", "remove-type"], &[]),
        "comment" => (
            &[
                "create-if-none",
                "delete-last",
                "edit-last",
                "editor",
                "web",
                "yes",
            ],
            &['e', 'w'],
        ),
        "delete" => (&["confirm", "yes"], &[]),
        "develop" => (&["checkout", "list"], &['c', 'l']),
        "artifact" => (&["yes"], &[]),
        "close" | "reopen" | "lock" | "unlock" | "pin" | "unpin" | "transfer" => (&[], &[]),
        _ => return None,
    };
    let parsed = parse(args, booleans, short);
    let lists = command == "develop"
        && (parsed
            .switches
            .iter()
            .any(|&name| name == "list" || name == "l")
            || parsed.last(&["list", "l"]).as_deref() == Some("true"));
    if parsed.help || lists {
        return None;
    }
    let repo = parsed.last(&["repo", "R"]);
    if matches!(command, "create" | "new") {
        return Some(Write::Create { repo });
    }
    let mut words = parsed.words.iter().skip(1).map(|&word| word.to_owned());
    let mut destination = None;
    let issues = match command {
        "artifact" => {
            if !matches!(words.next()?.as_str(), "create" | "new" | "edit" | "delete") {
                return None;
            }
            // What follows the issue are files or artifact numbers.
            words.take(1).collect()
        }
        "transfer" => {
            let issue = words.next();
            destination = words.next();
            issue.into_iter().collect()
        }
        _ => words.collect(),
    };
    let linked = [
        "parent",
        "add-sub-issue",
        "remove-sub-issue",
        "add-blocked-by",
        "remove-blocked-by",
        "add-blocking",
        "remove-blocking",
        "duplicate-of",
    ];
    Some(Write::Issues {
        repo,
        issues,
        linked: parsed
            .flags
            .iter()
            .filter(|(name, _)| linked.contains(name))
            .flat_map(|(_, value)| value.split(','))
            .map(str::to_owned)
            .collect(),
        destination,
    })
}

fn api_write(args: &[&str], rest: &[&str]) -> Option<Write> {
    let (method, call) = log::method_and_call(args);
    let route = call.strip_prefix("api ")?;
    let hostname = rest
        .iter()
        .enumerate()
        .find_map(|(index, arg)| {
            if *arg == "--hostname" {
                rest.get(index + 1).copied()
            } else {
                arg.strip_prefix("--hostname=")
            }
        })
        .map(str::to_owned);
    // The call of a GraphQL query carries its operation name after the route.
    let graphql_route = route.split(' ').next().unwrap_or(route);
    if graphql_route.trim_start_matches('/') == "graphql" {
        return graphql(rest, hostname);
    }
    let is = |name: &str| method.eq_ignore_ascii_case(name);
    let (_, _, section, below) = repository_route(route)?;
    let writes = match section {
        "issues" => ["POST", "PATCH", "PUT", "DELETE"].into_iter().any(is),
        "pulls" => is("PUT") && matches!(below.as_slice(), [_, "merge"]),
        _ => false,
    };
    // A refresh reads an edited comment, but does not notice a deleted one.
    let edited_comment = match below.as_slice() {
        ["comments", id] if section == "issues" && is("PATCH") => id.parse().ok(),
        _ => None,
    };
    writes.then(|| Write::Api {
        hostname,
        route: route.to_owned(),
        edited_comment,
    })
}

/// The call of `gh api graphql`, if it has a mutation or its stdin was read.
fn graphql(args: &[&str], hostname: Option<String>) -> Option<Write> {
    // The fields by name, and whether `@` names a file in the value.
    let mut fields = BTreeMap::new();
    let mut input = None;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        let (flag, attached) = if arg.starts_with("--") {
            match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value)),
                None => (arg, None),
            }
        } else if let Some((flag, value)) = arg.split_at_checked(2)
            && flag.starts_with('-')
        {
            let value = value.strip_prefix('=').unwrap_or(value);
            (flag, Some(value).filter(|value| !value.is_empty()))
        } else {
            (arg, None)
        };
        let typed = matches!(flag, "-F" | "--field");
        match flag {
            "-f" | "--raw-field" | "-F" | "--field" => {
                if let Some((name, value)) = attached
                    .or_else(|| args.next())
                    .and_then(|field| field.split_once('='))
                {
                    fields.insert(name, (typed, value));
                }
            }
            "--input" => input = attached.or_else(|| args.next()),
            "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--hostname" | "--cache"
            | "-p" | "--preview" | "-X" | "--method"
                if attached.is_none() =>
            {
                args.next();
            }
            _ => {}
        }
    }
    let mut stdin = None;
    // `None`: a body that can only be read once, so it may be a mutation.
    let (document, variables) = if let Some(path) = input {
        match body(path, &mut stdin) {
            Some(text) => {
                let body: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                let variables = ["owner", "name", "repo"]
                    .into_iter()
                    .filter_map(|name| {
                        let value = body["variables"][name].as_str()?;
                        Some((name, value.to_owned()))
                    })
                    .collect::<BTreeMap<_, _>>();
                let query = body["query"].as_str().unwrap_or_default().to_owned();
                (Some(query), variables)
            }
            None => (None, BTreeMap::new()),
        }
    } else {
        let document = match fields.get("query") {
            Some(&(true, value)) if value.starts_with('@') => body(&value[1..], &mut stdin),
            Some(&(_, value)) => Some(value.to_owned()),
            None => Some(String::new()),
        };
        let variables = fields
            .iter()
            .map(|(&name, &(_, value))| (name, value.to_owned()))
            .collect();
        (document, variables)
    };
    let mutation = document.is_none_or(|document| is_mutation(&document));
    // A placeholder or a file stands for a value only `gh` fills in.
    let variable = |name: &str| {
        variables
            .get(name)
            .filter(|value| !value.is_empty() && !value.starts_with(['{', '@']))
            .cloned()
    };
    let repo = variable("owner").zip(variable("name").or_else(|| variable("repo")));
    (mutation || stdin.is_some()).then_some(Write::Graphql {
        hostname,
        repo,
        mutation,
        stdin,
    })
}

/// The text of a file `gh` is going to read. Stdin is read into `stdin`, to be
/// passed on; `None` for another pipe or device, which is left to `gh`.
fn body(path: &str, stdin: &mut Option<Vec<u8>>) -> Option<String> {
    if matches!(path, "-" | "/dev/stdin") {
        let mut read = Vec::new();
        // After an error `gh` gets what there was.
        let _ = std::io::stdin().read_to_end(&mut read);
        let text = String::from_utf8_lossy(&read).into_owned();
        *stdin = Some(read);
        return Some(text);
    }
    match fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() => None,
        // A file that is missing fails the call.
        _ => Some(fs::read_to_string(path).unwrap_or_default()),
    }
}

/// Whether a GraphQL document has a mutation: the word `mutation` where an
/// operation starts, outside of comments, strings and brackets.
fn is_mutation(document: &str) -> bool {
    let mut rest = document;
    let mut depth = 0_usize;
    let mut starts = true;
    while let Some(next) = rest.chars().next() {
        let mut length = next.len_utf8();
        match next {
            '#' => length = rest.find(['\n', '\r']).unwrap_or(rest.len()),
            '"' => length = string_length(rest),
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => {
                depth = depth.saturating_sub(1);
                starts |= depth == 0 && next == '}';
            }
            _ if next.is_ascii_alphabetic() || next == '_' => {
                length = rest
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(rest.len());
                if depth == 0 && starts {
                    if &rest[..length] == "mutation" {
                        return true;
                    }
                    starts = false;
                }
            }
            _ => {}
        }
        rest = &rest[length..];
    }
    false
}

/// The length of the string or block string at the start of `text`.
fn string_length(text: &str) -> usize {
    let quote = if text.starts_with("\"\"\"") {
        "\"\"\""
    } else {
        "\""
    };
    let mut escaped = false;
    for (index, next) in text.char_indices().skip(quote.len()) {
        if !escaped && text[index..].starts_with(quote) {
            return index + quote.len();
        }
        escaped = !escaped && next == '\\';
    }
    text.len()
}

/// Owner, repository, section (`issues`, `pulls`, …) and the rest of a route
/// below a repository.
fn repository_route(route: &str) -> Option<(&str, &str, &str, Vec<&str>)> {
    let path = match route.split_once("://") {
        Some((_, address)) => address.split_once('/')?.1,
        None => route,
    };
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    // GitHub Enterprise Server has `api/v3` in front.
    segments.find(|segment| *segment == "repos")?;
    let owner = segments.next()?;
    let repo = segments.next()?;
    let section = segments.next()?;
    Some((owner, repo, section, segments.collect()))
}

/// The arguments of a `gh` command.
#[derive(Default)]
struct Parsed<'a> {
    words: Vec<&'a str>,
    /// The flags with a value, by name without dashes.
    flags: Vec<(&'a str, &'a str)>,
    /// The flags without a value that were set.
    switches: Vec<&'a str>,
    help: bool,
}

impl Parsed<'_> {
    fn last(&self, names: &[&str]) -> Option<String> {
        self.flags
            .iter()
            .rev()
            .find(|(name, _)| names.contains(name))
            .map(|(_, value)| (*value).to_owned())
    }
}

/// Splits words from flags; a flag not named in `booleans` or `short` takes a
/// value.
fn parse<'a>(args: &[&'a str], booleans: &[&str], short: &[char]) -> Parsed<'a> {
    let mut parsed = Parsed::default();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if arg == "--" {
            parsed.words.extend(args.by_ref());
        } else if arg == "--help" || arg == "-h" {
            parsed.help = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            if let Some((name, value)) = long.split_once('=') {
                parsed.flags.push((name, value));
            } else if booleans.contains(&long) {
                parsed.switches.push(long);
            } else if let Some(value) = args.next() {
                parsed.flags.push((long, value));
            }
        } else if let Some(cluster) = arg.strip_prefix('-').filter(|rest| !rest.is_empty()) {
            // `-ds` is two booleans, `-Ro/r` a flag and its value.
            for (index, flag) in cluster.char_indices() {
                if short.contains(&flag) {
                    parsed
                        .switches
                        .push(&cluster[index..index + flag.len_utf8()]);
                    continue;
                }
                let (name, value) = cluster[index..].split_at(flag.len_utf8());
                let value = value.strip_prefix('=').unwrap_or(value);
                let value = Some(value)
                    .filter(|value| !value.is_empty())
                    .or_else(|| args.next());
                parsed.flags.extend(value.map(|value| (name, value)));
                break;
            }
        } else {
            parsed.words.push(arg);
        }
    }
    parsed
}

impl Write {
    /// Runs the call, then marks what it wrote; returns the exit code of `gh`.
    pub(super) fn run(&self, gh: &Gh, args: &[OsString]) -> i32 {
        // Before the call: `gh pr merge --delete-branch` leaves the branch.
        let stored = self.pull_targets().or_else(|| self.comment_targets());
        let mut command = gh.command();
        command.args(args);
        // `gh` asks questions on a terminal, so its output is only read without.
        let capture = matches!(self, Self::Create { .. }) && !std::io::stdout().is_terminal();
        let result = match self {
            Self::Graphql {
                stdin: Some(input), ..
            } => feed(&mut command, input).map(|status| (status, Vec::new())),
            _ if capture => {
                let mut kept = Vec::new();
                let status = tee(&mut command, |chunk| {
                    kept.extend_from_slice(chunk);
                    kept.drain(..kept.len().saturating_sub(KEPT_OUTPUT));
                });
                status.map(|status| (status, kept))
            }
            _ => command.status().map(|status| (status, Vec::new())),
        };
        match result {
            Ok((status, output)) => {
                if status.success() {
                    self.mark(stored, &String::from_utf8_lossy(&output));
                }
                exit_code(status)
            }
            Err(error) => {
                eprintln!("gh: cannot run {}: {error}", gh.path.display());
                126
            }
        }
    }

    /// `stored` is what the mirror knows of the targets.
    fn mark(&self, stored: Option<Targets>, output: &str) {
        let targets = stored.unwrap_or_else(|| self.targets(output));
        for ((host, owner, repo), numbers) in targets {
            if let Err(error) = mark(&host, &owner, &repo, numbers.as_ref()) {
                report(&format!("{host}/{owner}/{repo}: {error}"));
            }
        }
    }

    /// The pull request the call writes and, for a merge, the issues it closes;
    /// `None` for another call and when the mirror cannot tell.
    fn pull_targets(&self) -> Option<Targets> {
        let (repository, selector, merges) = match self {
            Self::Pull {
                repo,
                pull,
                certain: true,
                merges,
            } => {
                let (repository, selector) = match pull.as_deref() {
                    Some(pull) => match issue_url(pull) {
                        Some((repository, number)) => (repository, Selector::Number(number)),
                        None => (repository(repo.as_deref())?, mirror::selector_of(pull)?),
                    },
                    // With `-R` and no pull request `gh` fails.
                    None if repo.is_some() => return None,
                    None => (repository(None)?, Selector::Current),
                };
                (repository, selector, *merges)
            }
            Self::Api {
                hostname, route, ..
            } => {
                let (owner, repo, section, below) = repository_route(route)?;
                if section != "pulls" {
                    return None;
                }
                let number = below.first()?.parse().ok()?;
                let repository = api_repository(hostname.as_deref(), owner, repo);
                (repository, Selector::Number(number), true)
            }
            _ => return None,
        };
        let mut targets = Targets::new();
        if let (Selector::Number(number), false) = (&selector, merges) {
            add(&mut targets, repository, Some(*number));
            return Some(targets);
        }
        // An error is no answer here: marking the repository reports it.
        let (host, owner, repo) = &repository;
        let root = store::state_directory().ok()?;
        if !Mirror::exists_in(&root, host, owner, repo) {
            return None;
        }
        let mirror = Mirror::open_in(&root, host, owner, repo).ok()?;
        let pulls = mirror::stored_pull_requests(&mirror);
        if let Selector::Number(number) = &selector
            && pulls
                .as_ref()
                .is_none_or(|pulls| !pulls.contains_key(number))
        {
            // The refresh that stores a new pull request may still run. The one
            // that answers this mark reads the issues it closes as well.
            add(&mut targets, repository, Some(*number));
            return Some(targets);
        }
        let mut pulls = pulls?;
        let branch = match &selector {
            Selector::Number(_) => None,
            Selector::Branch(branch) => Some((*branch).to_owned()),
            Selector::Current => Some(mirror::current_branch()?),
        };
        let selector = match &branch {
            Some(branch) => {
                // A mark the copy knows nothing of may be a new pull request of
                // the same branch.
                for number in mirror.stale().ok()?.numbers {
                    if !pulls.contains_key(&number) && mirror.updated_at(number).ok()?.is_none() {
                        return None;
                    }
                }
                pulls.retain(|_, pull| pull.state == PullRequestState::Open);
                Selector::Branch(branch)
            }
            None => selector,
        };
        let pull = mirror::find_pull(&pulls, &selector)?;
        for issue in pull.closes.iter().filter(|_| merges) {
            // The name without an owner is one of the same owner.
            let closed = match issue.repo.split_once('/') {
                Some((owner, repo)) => (host.clone(), owner.to_owned(), repo.to_owned()),
                None if issue.repo.eq_ignore_ascii_case(repo) => repository.clone(),
                None => (host.clone(), owner.clone(), issue.repo.clone()),
            };
            add(&mut targets, closed, Some(issue.number));
        }
        add(&mut targets, repository, Some(pull.number));
        Some(targets)
    }

    /// The issue of the comment the call edits; `None` for another call and when
    /// the mirror does not have the comment.
    fn comment_targets(&self) -> Option<Targets> {
        let Self::Api {
            hostname,
            route,
            edited_comment: Some(id),
        } = self
        else {
            return None;
        };
        let (owner, repo, ..) = repository_route(route)?;
        let repository = api_repository(hostname.as_deref(), owner, repo);
        let (host, owner, repo) = &repository;
        let root = store::state_directory().ok()?;
        if !Mirror::exists_in(&root, host, owner, repo) {
            return None;
        }
        let mirror = Mirror::open_in(&root, host, owner, repo).ok()?;
        let issue = mirror.issue_of_comment(*id).ok()??;
        let mut targets = Targets::new();
        add(&mut targets, repository, Some(issue));
        Some(targets)
    }

    /// The issues written per repository; `None` for a whole repository.
    fn targets(&self, output: &str) -> Targets {
        let mut targets = Targets::new();
        match self {
            Self::Create { repo } => {
                let created = output.split_whitespace().rev().find_map(issue_url);
                match created {
                    Some((repository, number)) => add(&mut targets, repository, Some(number)),
                    None => add_all(&mut targets, repo.as_deref()),
                }
            }
            Self::Issues {
                repo,
                issues,
                linked,
                destination,
            } => {
                let base = repository(repo.as_deref());
                if issues.is_empty() {
                    add_all(&mut targets, repo.as_deref());
                }
                for issue in issues.iter().chain(linked) {
                    if let Some((other, number)) = issue_url(issue) {
                        add(&mut targets, other, Some(number));
                    } else if let Some(base) = &base {
                        let number = issue.strip_prefix('#').unwrap_or(issue).parse().ok();
                        add(&mut targets, base.clone(), number);
                    } else {
                        report("no repository for an issue of a gh call");
                    }
                }
                if let Some(destination) = destination {
                    let source = targets.keys().next().map(|(host, ..)| host.clone());
                    match named_repository(destination) {
                        // Without a host of its own it is on that of the issue.
                        Some((host, owner, repo)) => {
                            let host = source
                                .filter(|_| destination.split('/').count() == 2)
                                .unwrap_or(host);
                            add(&mut targets, (host, owner, repo), None);
                        }
                        None => report("no repository for a transferred issue"),
                    }
                }
            }
            // What `pull_targets` could not name.
            Self::Pull { repo, pull, .. } => match pull.as_deref().and_then(issue_url) {
                Some((repository, _)) => add(&mut targets, repository, None),
                None => add_all(&mut targets, repo.as_deref()),
            },
            Self::Api {
                hostname, route, ..
            } => {
                if let Some((owner, repo, section, rest)) = repository_route(route) {
                    // A merge comes here when the mirror cannot be read, a
                    // comment when the mirror does not have it.
                    let number = rest
                        .first()
                        .filter(|_| section == "issues")
                        .and_then(|number| number.parse().ok());
                    let repository = api_repository(hostname.as_deref(), owner, repo);
                    add(&mut targets, repository, number);
                }
            }
            // A mutation names nodes by their ID: the whole repository.
            Self::Graphql {
                hostname,
                repo,
                mutation: true,
                ..
            } => {
                let host = api_host(hostname.as_deref());
                let repository = match repo {
                    Some((owner, repo)) => Some((host, owner.clone(), repo.clone())),
                    None => {
                        repository(None).filter(|(current, ..)| current.eq_ignore_ascii_case(&host))
                    }
                };
                match repository {
                    Some(repository) => add(&mut targets, repository, None),
                    None => report("no repository for a GraphQL mutation"),
                }
            }
            Self::Graphql { .. } => {}
        }
        targets
    }
}

/// Host, owner and repository.
pub(crate) type Repository = (String, String, String);
type Targets = BTreeMap<Repository, Option<BTreeSet<u64>>>;

/// Adds an issue, or with `None` the whole repository.
fn add(targets: &mut Targets, repository: Repository, number: Option<u64>) {
    let numbers = targets
        .entry(repository)
        .or_insert_with(|| Some(BTreeSet::new()));
    match number {
        Some(number) => {
            if let Some(numbers) = numbers {
                numbers.insert(number);
            }
        }
        None => *numbers = None,
    }
}

fn add_all(targets: &mut Targets, named: Option<&str>) {
    match repository(named) {
        Some(repository) => add(targets, repository, None),
        None => report("no repository for a gh call"),
    }
}

/// The repository and number of `https://host/owner/repo/issues/n` or `pull/n`.
fn issue_url(url: &str) -> Option<(Repository, u64)> {
    let (scheme, address) = url.split_once("://")?;
    if !matches!(scheme, "https" | "http") {
        return None;
    }
    let mut segments = address.split('/');
    let host = host_of(segments.next()?);
    let owner = segments.next()?.to_owned();
    let repo = segments.next()?.to_owned();
    if !matches!(segments.next()?, "issues" | "pull") {
        return None;
    }
    let number = segments.next()?;
    let number = number.split(['#', '?']).next()?.parse().ok()?;
    Some(((host, owner, repo), number))
}

/// Without the user, which may be a token, and the port.
fn host_of(authority: &str) -> String {
    let host = authority.rsplit('@').next().unwrap_or_default();
    host.split(':').next().unwrap_or_default().to_owned()
}

/// The repository of a route of `gh api`, with its placeholders filled in as
/// `gh` does.
fn api_repository(hostname: Option<&str>, owner: &str, repo: &str) -> Repository {
    let placeholder = |name: &str| name.starts_with(['{', ':']);
    let current = (placeholder(owner) || placeholder(repo))
        .then(|| repository(None))
        .flatten();
    let owner = match &current {
        Some((_, current, _)) if placeholder(owner) => current,
        _ => owner,
    };
    let repo = match &current {
        Some((_, _, current)) if placeholder(repo) => current,
        _ => repo,
    };
    (api_host(hostname), owner.to_owned(), repo.to_owned())
}

/// The host `gh api` asks.
fn api_host(named: Option<&str>) -> String {
    named
        .map(str::to_owned)
        .or_else(|| variable("GH_HOST"))
        .unwrap_or_else(|| DEFAULT_HOST.to_owned())
}

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// The repository of a command: `-R`, else `GH_REPO`, else a git remote.
pub(crate) fn repository(named: Option<&str>) -> Option<Repository> {
    match named.map(str::to_owned).or_else(|| variable("GH_REPO")) {
        Some(name) => named_repository(&name),
        None => remote_repository(),
    }
}

/// The repository of `gh repo view`: the one named, else a git remote. Unlike the
/// other commands it does not read `GH_REPO`.
pub(super) fn viewed_repository(named: Option<&str>) -> Option<Repository> {
    named.map_or_else(remote_repository, named_repository)
}

/// `[host/]owner/repo` or a URL.
fn named_repository(name: &str) -> Option<Repository> {
    if name.contains("://") || name.starts_with("git@") {
        return url_repository(name);
    }
    let default = || variable("GH_HOST").unwrap_or_else(|| DEFAULT_HOST.to_owned());
    match *name.split('/').collect::<Vec<_>>().as_slice() {
        [owner, repo] => Some((default(), owner.to_owned(), repo.to_owned())),
        [host, owner, repo] => Some((host.to_owned(), owner.to_owned(), repo.to_owned())),
        _ => None,
    }
}

/// The repository of a remote URL, also in the `user@host:path` form.
fn url_repository(url: &str) -> Option<Repository> {
    let (authority, path) = match url.split_once("://") {
        Some(("file", _)) => return None,
        Some((_, address)) => address.split_once('/')?,
        None => url.split_once(':')?,
    };
    let mut host = host_of(authority);
    if host == "ssh.github.com" {
        DEFAULT_HOST.clone_into(&mut host);
    } else if !host.contains('.') {
        // An alias of the SSH configuration.
        host = variable("GH_HOST").unwrap_or_else(|| DEFAULT_HOST.to_owned());
    }
    let path = path.trim_matches('/');
    let (owner, repo) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    Some((host, owner.to_owned(), repo.to_owned()))
}

/// The remote `gh` takes: the one `gh repo set-default` chose, else `upstream`,
/// `github`, `origin` and then any.
fn remote_repository() -> Option<Repository> {
    let output = Command::new("git")
        .args(["config", "--get-regexp", r"^remote\..*\.(url|gh-resolved)$"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    chosen_remote(
        &String::from_utf8_lossy(&output.stdout),
        variable("GH_HOST").as_deref(),
    )
}

fn chosen_remote(config: &str, only_host: Option<&str>) -> Option<Repository> {
    let mut urls = BTreeMap::new();
    let mut resolved = BTreeMap::new();
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Some(key) = key.strip_prefix("remote.") else {
            continue;
        };
        if let Some(name) = key.strip_suffix(".url") {
            urls.insert(name, value);
        } else if let Some(name) = key.strip_suffix(".gh-resolved") {
            resolved.insert(name, value);
        }
    }
    let mut remotes: Vec<(usize, Repository)> = urls
        .iter()
        .filter_map(|(name, url)| {
            let (host, owner, repo) = url_repository(url)?;
            if only_host.is_some_and(|only| !only.eq_ignore_ascii_case(&host)) {
                return None;
            }
            let rank = match (resolved.get(name), *name) {
                (Some(&"base"), _) => 0,
                // `owner/repo`: another repository than that of the remote.
                (Some(other), _) => {
                    let (owner, repo) = other.split_once('/')?;
                    return Some((0, (host, owner.to_owned(), repo.to_owned())));
                }
                (None, "upstream") => 1,
                (None, "github") => 2,
                (None, "origin") => 3,
                (None, _) => 4,
            };
            Some((rank, (host, owner, repo)))
        })
        .collect();
    remotes.sort_by_key(|(rank, _)| *rank);
    remotes.into_iter().next().map(|(_, repository)| repository)
}

/// Marks in the store of the repository; without one there is no copy to mark.
fn mark(host: &str, owner: &str, repo: &str, numbers: Option<&BTreeSet<u64>>) -> store::Result<()> {
    let root = store::state_directory()?;
    if !Mirror::exists_in(&root, host, owner, repo) {
        return Ok(());
    }
    let mut mirror = Mirror::open_in(&root, host, owner, repo)?;
    match numbers {
        Some(numbers) => mirror.mark_stale(&numbers.iter().copied().collect::<Vec<_>>()),
        None => mirror.mark_all_stale(),
    }
}

/// Not on stderr: the output of the call stays that of `gh`.
pub(super) fn report(message: &str) {
    let Some(directory) = log::directory() else {
        return;
    };
    let _ = fs::create_dir_all(&directory);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("errors.log"));
    if let Ok(mut file) = file {
        let time = rfc3339(SystemTime::now());
        let _ = writeln!(file, "{time}\tnot marked stale: {message}");
    }
}

/// Runs the command, passing its output on as it comes and showing each piece
/// of it to `seen`.
pub(super) fn tee(
    command: &mut Command,
    mut seen: impl FnMut(&[u8]),
) -> std::io::Result<ExitStatus> {
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    if let Some(mut output) = child.stdout.take() {
        let mut stdout = std::io::stdout();
        let mut buffer = [0; 8192];
        while let Ok(length @ 1..) = output.read(&mut buffer) {
            let chunk = &buffer[..length];
            seen(chunk);
            // A closed pipe: dropping ours closes that of `gh` too.
            if stdout
                .write_all(chunk)
                .and_then(|()| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    }
    child.wait()
}

/// Runs the command with `input` on its stdin.
fn feed(command: &mut Command, input: &[u8]) -> std::io::Result<ExitStatus> {
    let mut child = command.stdin(Stdio::piped()).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        // `gh` may end without reading all of it.
        let _ = stdin.write_all(input);
    }
    child.wait()
}

/// As a shell reports it, also for a `gh` ended by a signal.
pub(super) fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(host: &str, owner: &str, name: &str) -> Repository {
        (host.to_owned(), owner.to_owned(), name.to_owned())
    }

    #[test]
    fn a_remote_url_names_its_repository_without_the_token() {
        for url in [
            "https://github.com/o/r.git",
            "https://x-access-token:secret@github.com/o/r",
            "ssh://git@ssh.github.com:443/o/r.git",
            "git@github.com:o/r.git",
            "git@work:o/r",
        ] {
            assert_eq!(
                url_repository(url),
                Some(repo("github.com", "o", "r")),
                "{url}"
            );
        }
        for url in ["/srv/git/r", "file:///srv/o/r", "https://github.com/o"] {
            assert_eq!(url_repository(url), None, "{url}");
        }
    }

    #[test]
    fn the_remote_is_the_one_gh_takes() {
        let config = "remote.origin.url git@github.com:me/r.git\n\
                      remote.upstream.url https://github.com/o/r\n\
                      remote.ghe.url https://ghe.example.com/e/r\n";
        assert_eq!(
            chosen_remote(config, None),
            Some(repo("github.com", "o", "r"))
        );
        assert_eq!(
            chosen_remote(config, Some("ghe.example.com")),
            Some(repo("ghe.example.com", "e", "r"))
        );
        for (resolved, owner) in [("base", "me"), ("chosen/r", "chosen")] {
            let config = format!("{config}remote.origin.gh-resolved {resolved}\n");
            assert_eq!(
                chosen_remote(&config, None),
                Some(repo("github.com", owner, "r"))
            );
        }
        assert_eq!(chosen_remote("", None), None);
    }

    #[test]
    fn a_read_or_help_is_no_write() {
        for args in [
            &["issue", "list"][..],
            &["issue", "view", "1"],
            &["issue", "edit", "--help"],
            &["pr", "view", "1"],
            &["pr", "merge", "-h"],
            &["api", "repos/o/r/issues"],
            &["api", "-X", "GET", "repos/o/r/issues", "-f", "state=all"],
            &["api", "-X", "POST", "repos/o/r/labels"],
            &["api", "graphql", "-f", "query=x"],
            &["api", "graphql", "-f", "query={ mutation }"],
            &["api", "-X", "PUT", "repos/o/r/pulls/1/update-branch"],
            &["api", "repos/o/r/pulls/1/merge"],
            &["issue", "status"],
            &["issue", "develop", "1", "--list"],
            &["issue", "develop", "-l", "1"],
            &["issue", "artifact", "list", "1"],
            &["repo", "view"],
            &[],
        ] {
            let args: Vec<OsString> = args.iter().map(Into::into).collect();
            assert_eq!(write_of(&args), None, "{args:?}");
        }
    }

    #[test]
    fn only_a_document_with_a_mutation_operation_is_one() {
        for document in [
            "mutation { a }",
            "mutation($id: ID!) { a(id: $id) }",
            "# close it\n  mutation Close { a }",
            "fragment F on Issue { id } mutation { a { ...F } }",
            "query($v: I = {a: \"}\"}) { a } mutation { b }",
        ] {
            assert!(is_mutation(document), "{document}");
        }
        for document in [
            "",
            "{ a }",
            "query mutation { a }",
            "query { mutation }",
            "# mutation\n{ a }",
            "{ a(q: \"} mutation \\\" {\") }",
            "{ a(q: \"\"\"\n} \" mutation\n\"\"\") }",
            "query($v: I = {mutation: 1}) { a }",
        ] {
            assert!(!is_mutation(document), "{document}");
        }
    }
}
