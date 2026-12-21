//! The `gh` wrapper: `pinax gh …` logs one line per call, answers
//! `gh issue view --json` from the mirror when it can do so exactly, revalidates
//! plain REST reads with an `ETag` cache (a `304` costs no quota) and runs every
//! other call of the real `gh` unchanged.
//!
//! It never chooses an account and never sends a token itself: `gh` does both,
//! and the refresh of the mirror takes its token from `gh`. Every cached read
//! asks GitHub, so the cache never answers on its own.

mod cache;
mod log;
mod mirror;
mod setup;
mod stale;

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::sync::{Environment, System};

pub use setup::{default_directory, is_installed, remove, setup, status};

/// The directory of the call log.
pub(crate) fn log_directory() -> Option<PathBuf> {
    log::directory()
}

/// Removes the daily files of a log that are older than its retention.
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
/// the real `gh`.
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
    };
    if let Some(stdout) = mirror::answer(&gh, args, environment) {
        if let Some(line) = &line {
            log::append(line, "mirror");
        }
        let mut out = std::io::stdout();
        let _ = out.write_all(&stdout);
        let _ = out.flush();
        return 0;
    }
    if let Some(answer) = cache::answer(&gh, args) {
        if let Some(line) = &line {
            log::append(line, if answer.hit { "hit" } else { "miss" });
        }
        // Like `gh`, a closed pipe is not worth a message.
        let _ = std::io::stderr().write_all(&answer.stderr);
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(&answer.stdout);
        let _ = stdout.flush();
        return 0;
    }
    if let Some(line) = &line {
        log::append(line, "pass");
    }
    // A wrapper behind this one leaves the marking to the first.
    match logged.then(|| stale::write_of(args)).flatten() {
        Some(write) => write.run(&gh, args),
        None => gh.pass(args),
    }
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
struct Gh {
    path: PathBuf,
    skip: OsString,
}

impl Gh {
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

fn sha256(bytes: &[u8]) -> String {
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
