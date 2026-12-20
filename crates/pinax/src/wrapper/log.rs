//! The log of the wrapper: one tab-separated line per call in
//! `${XDG_STATE_HOME:-~/.local/state}/gh-calls/<UTC day>.tsv`, with the
//! columns of `github-quota`: time, parent, grandparent, cwd, run, agent,
//! token, method, call and cache.
//!
//! It holds no token, header or field value: only the command words, the API
//! route and the kind of token. A log that cannot be written is skipped.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::state_home;
use crate::sync::rfc3339;

const RETENTION: Duration = Duration::from_hours(14 * 24);

pub(super) fn directory() -> Option<PathBuf> {
    state_home().map(|state| state.join("gh-calls"))
}

/// The line of a call without its last column.
pub(super) fn line(args: &[OsString]) -> String {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let (method, call) = method_and_call(&args);
    let variable = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
    let token = match variable("GH_TOKEN").or_else(|| variable("GITHUB_TOKEN")) {
        None => "login",
        Some(token) if token.to_string_lossy().starts_with("ghs_") => "app",
        Some(_) => "login-env",
    };
    let agent = if variable("CLAUDECODE").is_some() {
        "claude"
    } else if variable("OPENCODE").is_some() {
        "opencode"
    } else {
        "-"
    };
    let run =
        variable("DELIVER_RUN").map_or_else(String::new, |run| run.to_string_lossy().into_owned());
    let (parent, grandparent) = parents();
    let columns = [
        rfc3339(SystemTime::now()),
        parent,
        grandparent,
        working_directory(),
        run,
        agent.to_owned(),
        token.to_owned(),
        method,
        call,
    ];
    columns.map(|value| column(&value)).join("\t")
}

fn column(value: &str) -> String {
    if value.is_empty() {
        "-".to_owned()
    } else {
        value.replace(['\t', '\n', '\r'], " ")
    }
}

/// Appends the line with its cache column.
pub(super) fn append(line: &str, cache: &str) {
    let Some(directory) = directory() else { return };
    // The day of the file is the day of the line.
    let Some(day) = line.get(..10) else { return };
    let _ = fs::create_dir_all(&directory);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(format!("{day}.tsv")));
    if let Ok(mut file) = file {
        // One write, so lines of parallel calls do not mix.
        let _ = file.write_all(format!("{line}\t{cache}\n").as_bytes());
    }
}

/// Removes the daily files of the call log older than 14 days.
pub(super) fn prune(now: SystemTime) {
    if let Some(directory) = directory() {
        prune_in(&directory, now);
    }
}

/// Removes the daily files older than 14 days in `directory`.
pub(super) fn prune_in(directory: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let Some(cutoff) = now.checked_sub(RETENTION).map(rfc3339) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let day = name.to_str().and_then(|name| name.strip_suffix(".tsv"));
        let is_day = day.is_some_and(|day| {
            day.len() == 10 && day.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        });
        if is_day && day < cutoff.get(..10) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The method of an `api` call (else `-`) and the call: at most two command
/// words, or `api <route>` without its query string.
pub(super) fn method_and_call(args: &[&str]) -> (String, String) {
    let Some((&"api", rest)) = args.split_first() else {
        let call = match args {
            [first @ ("--version" | "--help" | "-h"), ..] => (*first).to_owned(),
            [] => String::new(),
            [first, ..] if first.is_empty() || first.starts_with('-') => String::new(),
            [first, second, ..] if !second.is_empty() && !second.starts_with('-') => {
                format!("{first} {second}")
            }
            [first, ..] => (*first).to_owned(),
        };
        return ("-".to_owned(), call);
    };
    let mut method = None;
    let mut route = "";
    let mut fields = false;
    let mut rest = rest.iter();
    while let Some(&arg) = rest.next() {
        match arg {
            "-X" | "--method" => method = Some(rest.next().copied().unwrap_or_default()),
            "-f" | "-F" | "--field" | "--raw-field" | "--input" => {
                fields = true;
                rest.next();
            }
            "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--hostname" | "--cache"
            | "-p" | "--preview" => {
                rest.next();
            }
            _ if arg.starts_with("-X") => method = arg.strip_prefix("-X"),
            _ if arg.starts_with("--method=") => method = arg.strip_prefix("--method="),
            _ if ["-f", "-F", "--field=", "--raw-field=", "--input="]
                .iter()
                .any(|flag| arg.starts_with(flag)) =>
            {
                fields = true;
            }
            _ if arg.starts_with('-') => {}
            _ if route.is_empty() => route = arg,
            _ => {}
        }
    }
    let route = route.split('?').next().unwrap_or_default();
    let method = match method {
        _ if route == "graphql" => "POST",
        Some(method) if !method.is_empty() && method.bytes().all(|b| b.is_ascii_alphabetic()) => {
            method
        }
        Some(_) => "?",
        None if fields => "POST",
        None => "GET",
    };
    let call = if route.is_empty() {
        "api".to_owned()
    } else {
        format!("api {route}")
    };
    (method.to_owned(), call)
}

/// `$PWD` as a shell shows it, when it names the working directory.
fn working_directory() -> String {
    let Ok(current) = env::current_dir() else {
        return String::new();
    };
    let logical = env::var_os("PWD").map(PathBuf::from).filter(|logical| {
        logical.is_absolute() && fs::canonicalize(logical).ok() == fs::canonicalize(&current).ok()
    });
    logical.unwrap_or(current).to_string_lossy().into_owned()
}

/// The command names of the parent process and of its parent.
#[cfg(unix)]
fn parents() -> (String, String) {
    let Some((grandparent, parent)) = process(std::os::unix::process::parent_id()) else {
        return (String::new(), String::new());
    };
    let grandparent = process(grandparent).map_or_else(String::new, |(_, name)| name);
    (parent, grandparent)
}

/// Windows has no safe way to ask for the parent process.
#[cfg(not(unix))]
fn parents() -> (String, String) {
    (String::new(), String::new())
}

/// The parent and the command name of a process.
#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(u32, String)> {
    // `<pid> (<name>) <state> <ppid> …`; the name may hold spaces and `)`.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (head, tail) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1.to_owned();
    let parent = tail.split_whitespace().nth(1)?.parse().ok()?;
    Some((parent, name))
}

/// The parent and the command name of a process.
#[cfg(all(unix, not(target_os = "linux")))]
fn process(pid: u32) -> Option<(u32, String)> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "ppid=", "-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let (parent, name) = text.trim().split_once(' ')?;
    let name = name.trim();
    let name = name.rsplit('/').next().unwrap_or(name);
    Some((parent.parse().ok()?, name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::method_and_call;

    #[test]
    fn a_call_is_logged_as_command_words_and_route_only() {
        for (args, method, call) in [
            (
                &["api", "repos/o/r/pulls", "--paginate"][..],
                "GET",
                "api repos/o/r/pulls",
            ),
            (
                &[
                    "api",
                    "repos/o/r/issues?token=q1",
                    "-f",
                    "title=f1",
                    "-F",
                    "n=f2",
                    "--raw-field=f3",
                    "-H",
                    "Authorization: token h1",
                    "--method",
                    "PATCH",
                ],
                "PATCH",
                "api repos/o/r/issues",
            ),
            (
                &[
                    "api",
                    "-H",
                    "X: h1",
                    "repos/o/r/labels",
                    "--field",
                    "name=f1",
                ],
                "POST",
                "api repos/o/r/labels",
            ),
            (&["api", "graphql", "--input", "-"], "POST", "api graphql"),
            (&["api", "-XDELETE", "repos/o/r"], "DELETE", "api repos/o/r"),
            (&["api", "r", "-X"], "?", "api r"),
            (&["api"], "GET", "api"),
            (&["pr", "list", "--state", "open"], "-", "pr list"),
            (
                &["secret", "set", "NAME", "--body", "f1"],
                "-",
                "secret set",
            ),
            (&["auth", "login", "--with-token"], "-", "auth login"),
            (&["--version"], "-", "--version"),
            (&["--repo", "o/r"], "-", ""),
            (&[], "-", ""),
        ] {
            assert_eq!(
                method_and_call(args),
                (method.to_owned(), call.to_owned()),
                "{args:?}"
            );
        }
    }
}
