//! The `gh` wrapper: `pinax gh …` logs one line per call, answers
//! `gh issue view --json` from the mirror when it can do so exactly, revalidates
//! plain REST reads, `gh pr view --json` and the comments of `gh issue view`
//! with an `ETag` cache (a `304` costs no quota) and runs every other call of
//! the real `gh` unchanged. An error answer to a plain REST read is passed on
//! from that one request. Of a read the caller revalidates itself (`-i` with
//! an `If-*` header) it reads the status on the way through.
//!
//! It never chooses an account and never sends a token itself: `gh` does both,
//! and the refresh of the mirror takes its token from `gh`. Every cached read
//! asks GitHub, so the cache never answers on its own. The mirror answers a
//! view of one issue of an old copy only after a read of the issue through the
//! same cache.

mod cache;
mod comments;
mod issue;
mod log;
mod mirror;
mod pull;
mod setup;
mod stale;

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::store::Mirror;
use crate::sync::{Environment, System};

pub use setup::{default_directory, is_installed, remove, setup, status};

/// The directory of the call log.
pub(crate) fn log_directory() -> Option<PathBuf> {
    log::directory()
}

/// The `errors.log` of the call log in `directory`, empty when there is none.
pub(crate) fn read_errors(directory: &Path) -> std::io::Result<String> {
    log::read_errors(directory)
}

/// What a line of `errors.log` about a write starts with, behind its time.
pub(crate) const NOT_MARKED: &str = stale::NOT_MARKED;

/// Removes what of a log is older than its retention: daily files, and lines of
/// an `errors.log`.
pub(crate) fn prune_logs(directory: &Path, now: std::time::SystemTime) {
    log::prune_in(directory, now);
}

/// Line 2 of the shim `setup-wrapper` writes.
const MARKER: &str =
    "# pinax gh wrapper: runs pinax gh, which logs each call and runs the next gh on PATH";
/// Line 2 of the `github-quota` wrapper, which this one replaces.
const GITHUB_QUOTA_MARKER: &str =
    "# github-quota gh wrapper: logs one line per call, then runs the next gh on PATH unchanged";
/// Line 2 of the hand-made wrapper `github-quota` replaced.
const PREDECESSOR_MARKER: &str = "# gh wrapper: writes one line per call to ~/.local/state/gh-calls/<day>.tsv, then runs the real gh.";
/// Next to a Windows copy of the binary: its length and hash.
const SIDECAR: &str = "gh.exe.pinax";

/// The process that chose the real `gh`, and the files it chose: a wrapper
/// behind this one that runs `gh` again must not get back to the same file.
const PID: &str = "PINAX_GH_PID";
const SKIP: &str = "PINAX_GH_SKIP";

const GH: &str = if cfg!(windows) { "gh.exe" } else { "gh" };

/// Runs one `gh` call and returns its exit code. A write of issues is awaited,
/// and marks them stale in the store when it succeeded. On Unix any other call
/// that is not answered from the mirror or the cache replaces this process with
/// the real `gh`, except a logged conditional read, which is awaited for its
/// status.
#[must_use]
pub fn run(args: &[OsString]) -> i32 {
    run_in(args, &System)
}

/// Like [`run`], with the refresh of the mirror in `environment`; the token
/// comes from the real `gh` all the same.
#[must_use]
pub fn run_in(args: &[OsString], environment: &dyn Environment) -> i32 {
    let path = env::var_os("PATH").unwrap_or_default();
    let mut skip: Vec<PathBuf> = if reentered() {
        env::var_os(SKIP).map_or_else(Vec::new, |value| env::split_paths(&value).collect())
    } else {
        Vec::new()
    };
    let mut logged = skip.is_empty();
    let mut real = find_real(&path, &skip);
    // A `gh` the real `gh` starts in a child shell (a shell alias) looks like
    // a wrapper behind this one. With nothing left, it is a new call.
    if real.is_none() && !skip.is_empty() {
        skip.clear();
        logged = true;
        real = find_real(&path, &skip);
    }
    let Some(real) = real else {
        eprintln!("gh: no gh on PATH after the pinax wrapper");
        return 127;
    };
    let line = logged.then(|| log::line(args));
    skip.push(real.clone());
    let gh = Gh {
        path: real,
        skip: env::join_paths(&skip).unwrap_or_default(),
        environment,
    };
    let reason = match mirror::answer(&gh, args, environment) {
        Ok(mirror::Answer::Copy(stdout, copy)) => {
            if let Some(line) = &line {
                log::append(line, "mirror", None);
                log_repository(&copy, line, args);
            }
            print(&stdout);
            return 0;
        }
        // From the copy, but confirmed: logged as the read.
        Ok(mirror::Answer::Confirmed(confirmed)) => {
            return answered(line.as_deref(), &confirmed);
        }
        Err(reason) => reason,
    };
    let mut unconfirmed = None;
    let answer = pull::answer(&gh, args, environment)
        .or_else(|| comments::answer(&gh, args, environment, &mut unconfirmed))
        .map_or_else(|| cache::answer(&gh, args), Ok);
    let uncached = match answer {
        Ok(answer) => return answered(line.as_deref(), &answer),
        Err(uncached) => uncached,
    };
    let reason = if mirror::is_read(args) {
        Some(unconfirmed.unwrap_or(reason))
    } else {
        is_uncached_get(args).then_some(uncached)
    };
    let reason = reason.map(|reason| reason.to_string());
    let route = route(args, logged, std::io::stdout().is_terminal());
    if route == Route::Conditional {
        // Logged after the call, which tells the outcome.
        let (code, status) = gh.observe(args);
        if let Some(line) = &line {
            let outcome = if status == Some(304) {
                "revalidated"
            } else {
                "pass"
            };
            log::append(line, outcome, None);
        }
        return code;
    }
    if let Some(line) = &line {
        log::append(line, "pass", reason.as_deref());
    }
    match route {
        Route::Write(write) => write.run(&gh, args),
        Route::Conditional | Route::Exec => gh.pass(args),
    }
}

/// Records in the query log which repository answered the call of `line`: the
/// call log does not name it. Only the two command words are logged.
fn log_repository(copy: &Mirror, line: &str, args: &[OsString]) {
    let words: Vec<_> = args
        .iter()
        .take(2)
        .map(|arg| arg.to_string_lossy())
        .collect();
    if let Some((time, _)) = line.split_once('\t') {
        copy.log_gh_answer(time, &words.join(" "));
    }
}

/// Logs and prints an answer of the cache and returns the exit code.
fn answered(line: Option<&str>, answer: &cache::Answer) -> i32 {
    if let Some(line) = line {
        let reason = answer
            .refused
            .map(|refused| mirror::Reason::Status(refused.status).to_string());
        log::append(
            line,
            if answer.hit { "hit" } else { "miss" },
            reason.as_deref(),
        );
    }
    // Like `gh`, a closed pipe is not worth a message.
    let _ = std::io::stderr().write_all(&answer.stderr);
    print(&answer.stdout);
    answer.refused.map_or(0, |refused| refused.code)
}

fn print(bytes: &[u8]) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(bytes);
    let _ = stdout.flush();
}

/// How a call the wrapper does not answer itself reaches the real `gh`.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// Awaited, then marks what it wrote as stale.
    Write(stale::Write),
    /// Awaited, for the status the log needs.
    Conditional,
    /// Replaces this process.
    Exec,
}

/// A wrapper behind the first (`logged` is false) leaves the marking and the
/// log to it. On a terminal `gh` formats its output, so it keeps the terminal.
fn route(args: &[OsString], logged: bool, terminal: bool) -> Route {
    if !logged {
        return Route::Exec;
    }
    if let Some(write) = stale::write_of(args) {
        Route::Write(write)
    } else if !terminal && is_conditional_read(args) {
        Route::Conditional
    } else {
        Route::Exec
    }
}

/// A `gh api` call with the method GET; GraphQL is a POST.
fn is_api_get(args: &[&str]) -> bool {
    args.first() == Some(&"api") && log::method_and_call(args).0.eq_ignore_ascii_case("GET")
}

/// A call whose log line says why the `ETag` cache did not answer it: a `gh
/// api` GET that is no conditional read of the caller, on a terminal too.
fn is_uncached_get(args: &[OsString]) -> bool {
    let words: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let words: Vec<&str> = words.iter().map(AsRef::as_ref).collect();
    is_api_get(&words) && !is_conditional_read(args)
}

/// A `gh api` GET with `-i` and an `If-None-Match` or `If-Modified-Since`
/// header: the caller has its own cache and may get a free `304`. A read of
/// `rate_limit` is none: it gets no `304`.
fn is_conditional_read(args: &[OsString]) -> bool {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let Some((_, rest)) = args
        .split_first()
        .filter(|_| is_api_get(&args) && !cache::reads_rate_limit(&args))
    else {
        return false;
    };
    let (mut include, mut conditional) = (false, false);
    let mut rest = rest.iter().copied();
    while let Some(arg) = rest.next() {
        let header = match arg {
            "-i" | "--include" | "--include=true" => {
                include = true;
                None
            }
            "-H" | "--header" => rest.next(),
            // The value of another flag is not a flag.
            "-X" | "--method" | "-q" | "--jq" | "-t" | "--template" | "-f" | "-F" | "--field"
            | "--raw-field" | "--input" | "--hostname" | "--cache" | "-p" | "--preview" => {
                rest.next();
                None
            }
            _ => arg.strip_prefix("--header=").or_else(|| {
                let value = arg.strip_prefix("-H")?;
                Some(value.strip_prefix('=').unwrap_or(value))
            }),
        };
        conditional |= header
            .and_then(|header| header.split_once(':'))
            .is_some_and(|(name, _)| {
                ["if-none-match", "if-modified-since"]
                    .iter()
                    .any(|condition| name.trim().eq_ignore_ascii_case(condition))
            });
    }
    include && conditional
}

#[cfg(unix)]
fn reentered() -> bool {
    env::var(PID)
        .ok()
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(|pid| pid == std::process::id() || pid == std::os::unix::process::parent_id())
}

/// Windows has no safe way to ask for the parent process.
#[cfg(not(unix))]
fn reentered() -> bool {
    false
}

/// The real `gh` and what its children have to know.
struct Gh<'a> {
    path: PathBuf,
    skip: OsString,
    /// Where the settings of the wrapper come from.
    environment: &'a dyn Environment,
}

impl Gh<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        command
            .env(PID, std::process::id().to_string())
            .env(SKIP, &self.skip);
        command
    }

    /// Runs the call unchanged: same arguments, streams and exit code.
    fn pass(&self, args: &[OsString]) -> i32 {
        let mut command = self.command();
        command.args(args);
        #[cfg(unix)]
        let error = std::os::unix::process::CommandExt::exec(&mut command);
        #[cfg(not(unix))]
        let error = match command.status() {
            Ok(status) => return status.code().unwrap_or(1),
            Err(error) => error,
        };
        eprintln!("gh: cannot run {}: {error}", self.path.display());
        126
    }

    /// Runs the call as a child, passing its output on as it comes; returns
    /// its exit code and the HTTP status of its first line.
    fn observe(&self, args: &[OsString]) -> (i32, Option<u16>) {
        // Enough for `HTTP/2.0 304 Not Modified`.
        const STATUS_LINE: usize = 64;
        let mut command = self.command();
        command.args(args);
        let mut head = Vec::with_capacity(STATUS_LINE);
        let result = stale::tee(&mut command, |chunk| {
            let room = STATUS_LINE - head.len();
            head.extend(chunk.iter().take(room));
        });
        match result {
            Ok(status) => {
                let line = head.split(|byte| *byte == b'\n').next();
                (
                    stale::exit_code(status),
                    line.and_then(cache::status_of_line),
                )
            }
            Err(error) => {
                eprintln!("gh: cannot run {}: {error}", self.path.display());
                (126, None)
            }
        }
    }
}

/// The first `gh` on `path` that is neither a wrapper nor this binary.
fn find_real(path: &OsStr, skip: &[PathBuf]) -> Option<PathBuf> {
    let myself = env::current_exe().and_then(fs::canonicalize).ok();
    env::split_paths(path)
        .filter(|directory| !directory.as_os_str().is_empty())
        .map(|directory| directory.join(GH))
        .find(|file| {
            is_executable(file)
                && !skip.contains(file)
                && kind(file) == Kind::Foreign
                && (myself.is_none() || fs::canonicalize(file).ok() != myself)
        })
}

fn is_executable(file: &Path) -> bool {
    fs::metadata(file).is_ok_and(|metadata| {
        #[cfg(unix)]
        let executable =
            std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0;
        #[cfg(not(unix))]
        let executable = true;
        metadata.is_file() && executable
    })
}

/// Whose `gh` a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Written by `setup-wrapper`.
    Pinax,
    /// The `github-quota` wrapper or its predecessor.
    GithubQuota,
    Foreign,
}

fn kind(file: &Path) -> Kind {
    let mut head = Vec::with_capacity(512);
    if let Ok(opened) = File::open(file) {
        let _ = opened.take(512).read_to_end(&mut head);
    }
    let mut lines = head.split(|byte| *byte == b'\n');
    if lines.next() == Some(b"#!/bin/sh") {
        return match lines.next() {
            Some(line) if line == MARKER.as_bytes() => Kind::Pinax,
            Some(line)
                if line == GITHUB_QUOTA_MARKER.as_bytes()
                    || line == PREDECESSOR_MARKER.as_bytes() =>
            {
                Kind::GithubQuota
            }
            _ => Kind::Foreign,
        };
    }
    // Only the length here, as this runs on every call; `setup` compares the
    // hash before it overwrites or deletes.
    let length = fs::metadata(file).map(|metadata| metadata.len()).ok();
    let recorded = fs::read_to_string(file.with_file_name(SIDECAR))
        .ok()
        .and_then(|text| text.split(' ').next()?.parse::<u64>().ok());
    if recorded.is_some() && recorded == length {
        Kind::Pinax
    } else {
        Kind::Foreign
    }
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    digest.as_ref().iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(env::home_dir)
}

/// `${XDG_STATE_HOME:-~/.local/state}`, on Windows too, so the log stays
/// where the reports look for it.
fn state_home() -> Option<PathBuf> {
    env::var_os("XDG_STATE_HOME")
        .filter(|state| !state.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|home| home.join(".local").join("state")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routed(args: &[&str], logged: bool, terminal: bool) -> Route {
        let args: Vec<OsString> = args.iter().map(Into::into).collect();
        route(&args, logged, terminal)
    }

    #[test]
    fn only_a_logged_conditional_get_with_its_headers_shown_is_awaited() {
        let etag = "If-None-Match: \"x\"";
        for args in [
            &["api", "r", "-i", "-H", etag][..],
            &["api", "--include", "r", "--header=if-modified-since: x"],
            &["api", "-XGET", "r", "-i", "-HIf-None-Match: x"],
        ] {
            assert_eq!(routed(args, true, false), Route::Conditional, "{args:?}");
            assert_eq!(routed(args, false, false), Route::Exec, "{args:?}");
            assert_eq!(routed(args, true, true), Route::Exec, "{args:?}");
        }
        for args in [
            &["api", "r"][..],
            &["api", "r", "-i"],
            &["api", "r", "-H", etag],
            &["api", "r", "-i", "-H", "Accept: If-None-Match"],
            &["api", "rate_limit", "-i", "-H", etag],
            &["api", "r", "--jq", "-i", "-H", etag],
            &["api", "r", "-i", "-H", etag, "-f", "a=b"],
            &["api", "-X", "HEAD", "r", "-i", "-H", etag],
            &["api", "graphql", "-i", "-H", etag],
            &["run", "view", "-i", "-H", etag],
        ] {
            assert_eq!(routed(args, true, false), Route::Exec, "{args:?}");
        }
    }

    #[test]
    fn only_a_get_that_is_no_conditional_read_is_uncached() {
        let uncached = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(Into::into).collect();
            is_uncached_get(&args)
        };
        let conditional = ["api", "r", "-i", "-H", "If-None-Match: \"x\""];
        assert!(!uncached(&conditional), "conditional read");
        assert!(uncached(&["api", "r"]), "plain GET");
        assert!(!uncached(&["api", "-X", "POST", "r"]), "POST");
        assert!(!uncached(&["api", "graphql", "-f", "query={a}"]), "graphql");
    }
}
