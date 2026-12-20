//! Marks the issues a `gh` call wrote as stale in their store, so that the next
//! refresh reads them again although the copy is young.
//!
//! The wrapper knows these writes: `gh issue create|edit|close|reopen`,
//! `gh pr merge` and `gh api` with `POST`, `PATCH` or `DELETE` on an issue
//! route. A call whose issues it cannot name marks the whole repository.
//! Marking never changes the call: an error goes to `gh-calls/errors.log`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::process::{Command, ExitStatus, Stdio};
use std::time::SystemTime;

use super::{Gh, log};
use crate::store::{self, Mirror};
use crate::sync::rfc3339;

const DEFAULT_HOST: &str = "github.com";
/// The URL `gh issue create` prints is at the end of this much output.
const KEPT_OUTPUT: usize = 64 * 1024;

/// A call that changes issues when it succeeds.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Write {
    /// `gh issue create`: the number is in the output.
    Create { repo: Option<String> },
    /// `gh issue edit|close|reopen`: the issues named, and those linked by flags.
    Issues {
        repo: Option<String>,
        issues: Vec<String>,
        linked: Vec<String>,
    },
    /// `gh pr merge`: it closes issues the call does not name.
    Merge {
        repo: Option<String>,
        pull: Option<String>,
    },
    /// `gh api` on an issue route.
    Api {
        hostname: Option<String>,
        route: String,
    },
}

/// The write a call makes, if it is one the wrapper knows.
pub(super) fn write_of(args: &[OsString]) -> Option<Write> {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    match args.split_first()? {
        (&"api", rest) => api_write(&args, rest),
        (&"issue", rest) => issue_write(rest),
        (&"pr", rest) => {
            let booleans = [
                "admin",
                "auto",
                "disable-auto",
                "delete-branch",
                "merge",
                "rebase",
                "squash",
            ];
            let parsed = parse(rest, &booleans, &['d', 'm', 'r', 's']);
            let (&command, pulls) = parsed.words.split_first()?;
            (command == "merge" && !parsed.help).then(|| Write::Merge {
                repo: parsed.last(&["repo", "R"]),
                pull: pulls.first().map(|&pull| pull.to_owned()),
            })
        }
        _ => None,
    }
}

fn issue_write(args: &[&str]) -> Option<Write> {
    // The subcommand decides which flags take no value.
    let command = *parse(args, &[], &[]).words.first()?;
    let (booleans, short): (&[&str], &[char]) = match command {
        "create" | "new" => (&["web", "editor"], &['w', 'e']),
        "edit" => (&["remove-milestone", "remove-parent", "remove-type"], &[]),
        "close" | "reopen" => (&[], &[]),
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
        issues: parsed
            .words
            .iter()
            .skip(1)
            .map(|&word| word.to_owned())
            .collect(),
        linked: parsed
            .flags
            .iter()
            .filter(|(name, _)| linked.contains(name))
            .flat_map(|(_, value)| value.split(','))
            .map(str::to_owned)
            .collect(),
    })
}

fn api_write(args: &[&str], rest: &[&str]) -> Option<Write> {
    let (method, call) = log::method_and_call(args);
    if !["POST", "PATCH", "DELETE"]
        .iter()
        .any(|write| method.eq_ignore_ascii_case(write))
    {
        return None;
    }
    let route = call.strip_prefix("api ")?;
    repository_route(route)?;
    let hostname = rest.iter().enumerate().find_map(|(index, arg)| {
        if *arg == "--hostname" {
            rest.get(index + 1).copied()
        } else {
            arg.strip_prefix("--hostname=")
        }
    });
    Some(Write::Api {
        hostname: hostname.map(str::to_owned),
        route: route.to_owned(),
    })
}

/// Owner, repository and the rest of a route below the issues of a repository.
fn repository_route(route: &str) -> Option<(&str, &str, Vec<&str>)> {
    let path = match route.split_once("://") {
        Some((_, address)) => address.split_once('/')?.1,
        None => route,
    };
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    // GitHub Enterprise Server has `api/v3` in front.
    segments.find(|segment| *segment == "repos")?;
    let owner = segments.next()?;
    let repo = segments.next()?;
    (segments.next()? == "issues").then(|| (owner, repo, segments.collect()))
}

/// The arguments of a `gh` command.
#[derive(Default)]
struct Parsed<'a> {
    words: Vec<&'a str>,
    /// The flags with a value, by name without dashes.
    flags: Vec<(&'a str, &'a str)>,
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
            } else if !booleans.contains(&long)
                && let Some(value) = args.next()
            {
                parsed.flags.push((long, value));
            }
        } else if let Some(cluster) = arg.strip_prefix('-').filter(|rest| !rest.is_empty()) {
            // `-ds` is two booleans, `-Ro/r` a flag and its value.
            for (index, flag) in cluster.char_indices() {
                if short.contains(&flag) {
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
        let mut command = gh.command();
        command.args(args);
        // `gh` asks questions on a terminal, so its output is only read without.
        let capture = matches!(self, Self::Create { .. }) && !std::io::stdout().is_terminal();
        let result = if capture {
            tee(&mut command)
        } else {
            command.status().map(|status| (status, Vec::new()))
        };
        match result {
            Ok((status, output)) => {
                if status.success() {
                    self.mark(&String::from_utf8_lossy(&output));
                }
                exit_code(status)
            }
            Err(error) => {
                eprintln!("gh: cannot run {}: {error}", gh.path.display());
                126
            }
        }
    }

    fn mark(&self, output: &str) {
        for ((host, owner, repo), numbers) in self.targets(output) {
            if let Err(error) = mark(&host, &owner, &repo, numbers.as_ref()) {
                report(&format!("{host}/{owner}/{repo}: {error}"));
            }
        }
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
            }
            Self::Merge { repo, pull } => match pull.as_deref().and_then(issue_url) {
                Some((repository, _)) => add(&mut targets, repository, None),
                None => add_all(&mut targets, repo.as_deref()),
            },
            Self::Api { hostname, route } => {
                if let Some((owner, repo, rest)) = repository_route(route) {
                    let placeholder = |name: &str| name.starts_with(['{', ':']);
                    let current = (placeholder(owner) || placeholder(repo))
                        .then(|| repository(None))
                        .flatten();
                    let host = hostname
                        .clone()
                        .or_else(|| variable("GH_HOST"))
                        .unwrap_or_else(|| DEFAULT_HOST.to_owned());
                    let owner = match &current {
                        Some((_, current, _)) if placeholder(owner) => current,
                        _ => owner,
                    };
                    let repo = match &current {
                        Some((_, _, current)) if placeholder(repo) => current,
                        _ => repo,
                    };
                    let number = rest.first().and_then(|number| number.parse().ok());
                    add(
                        &mut targets,
                        (host, owner.to_owned(), repo.to_owned()),
                        number,
                    );
                }
            }
        }
        targets
    }
}

/// Host, owner and repository.
type Repository = (String, String, String);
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

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// The repository of a command: `-R`, else `GH_REPO`, else a git remote.
fn repository(named: Option<&str>) -> Option<Repository> {
    match named.map(str::to_owned).or_else(|| variable("GH_REPO")) {
        Some(name) => named_repository(&name),
        None => remote_repository(),
    }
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
fn report(message: &str) {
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

/// Runs the command, passing its output on and keeping the end of it.
fn tee(command: &mut Command) -> std::io::Result<(ExitStatus, Vec<u8>)> {
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    let mut kept = Vec::new();
    if let Some(mut output) = child.stdout.take() {
        let mut stdout = std::io::stdout();
        let mut buffer = [0; 8192];
        while let Ok(length @ 1..) = output.read(&mut buffer) {
            let chunk = &buffer[..length];
            kept.extend_from_slice(chunk);
            kept.drain(..kept.len().saturating_sub(KEPT_OUTPUT));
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
    Ok((child.wait()?, kept))
}

/// As a shell reports it, also for a `gh` ended by a signal.
fn exit_code(status: ExitStatus) -> i32 {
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
            &["repo", "view"],
            &[],
        ] {
            let args: Vec<OsString> = args.iter().map(Into::into).collect();
            assert_eq!(write_of(&args), None, "{args:?}");
        }
    }
}
