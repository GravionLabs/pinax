//! Installs, removes and checks the wrapper: a `sh` script `gh` that runs
//! `pinax gh`, on Windows a copy of the binary as `gh.exe`. Only files the
//! wrapper wrote (and, to replace it, the `github-quota` script) are touched;
//! no shell profile and no `PATH` setting is changed.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use super::{GH, Kind, MARKER, SIDECAR, find_real, home, kind, log, sha256};

/// `~/.local/bin`, on Windows `%LOCALAPPDATA%\pinax\bin`.
#[must_use]
pub fn default_directory() -> Option<PathBuf> {
    if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .filter(|data| !data.is_empty())
            .map(|data| PathBuf::from(data).join("pinax").join("bin"))
    } else {
        home().map(|home| home.join(".local").join("bin"))
    }
}

/// Whose file `target` is; `None` when there is none. Stricter than [`kind`]:
/// a link is never ours, and a Windows copy has to have the recorded hash.
fn owner(target: &Path) -> Option<Kind> {
    let metadata = fs::symlink_metadata(target).ok()?;
    if !metadata.is_file() {
        return Some(Kind::Foreign);
    }
    let found = kind(target);
    if found != Kind::Pinax || !cfg!(windows) {
        return Some(found);
    }
    let same = fs::read_to_string(target.with_file_name(SIDECAR))
        .ok()
        .zip(fs::read(target).ok())
        .is_some_and(|(recorded, bytes)| recorded.trim() == record(&bytes));
    Some(if same { Kind::Pinax } else { Kind::Foreign })
}

/// Whether the wrapper of pinax is in `directory`.
#[must_use]
pub fn is_installed(directory: &Path) -> bool {
    owner(&directory.join(GH)) == Some(Kind::Pinax)
}

fn record(bytes: &[u8]) -> String {
    format!("{} {}", bytes.len(), sha256(bytes))
}

fn script(binary: &str) -> String {
    let quoted = binary.replace('\'', r"'\''");
    format!(
        "#!/bin/sh\n{MARKER}\n# Written by `pinax setup-wrapper`; `pinax remove-wrapper` or deleting this file undoes it.\n\
         exec '{quoted}' gh \"$@\"\n"
    )
}

fn failed(what: &str, path: &Path, error: &io::Error) -> String {
    format!("cannot {what} {}: {error}", path.display())
}

/// Writes the new `gh` beside `target`.
fn write_new(new: &Path) -> Result<(), String> {
    let binary = env::current_exe().map_err(|error| format!("cannot find pinax: {error}"))?;
    if cfg!(windows) {
        fs::copy(&binary, new).map_err(|error| failed("write", new, &error))?;
    } else {
        let binary = binary.to_str().ok_or("the path of pinax is not UTF-8")?;
        fs::write(new, script(binary)).map_err(|error| failed("write", new, &error))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(new, fs::Permissions::from_mode(0o755))
                .map_err(|error| failed("make executable", new, &error))?;
        }
    }
    Ok(())
}

/// What `gh --version` prints through the new file.
fn check(new: &Path) -> Result<String, String> {
    let mut command = Command::new(new);
    // A copy of the binary under its temporary name is not yet `gh`.
    if cfg!(windows) {
        command.arg("gh");
    }
    let output = command
        .arg("--version")
        .output()
        .map_err(|error| format!("gh --version failed through the wrapper: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "gh --version failed through the wrapper:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().next().unwrap_or_default().to_owned())
}

/// Where `directory` and the real `gh` are on `PATH`.
fn is_in_front(path: &OsStr, directory: &Path, real: &Path) -> bool {
    let same = |a: &Path, b: &Path| {
        fs::canonicalize(a).unwrap_or_else(|_| a.to_owned())
            == fs::canonicalize(b).unwrap_or_else(|_| b.to_owned())
    };
    let entries: Vec<_> = env::split_paths(path).collect();
    let ours = entries.iter().position(|entry| same(entry, directory));
    let theirs = entries.iter().position(|entry| entry.join(GH) == real);
    ours.is_some_and(|ours| theirs.is_none_or(|theirs| ours < theirs))
}

fn path_hint(directory: &Path, real: &Path) -> String {
    let (directory, real) = (directory.display(), real.display());
    if cfg!(windows) {
        format!(
            "{directory} is not on PATH before {real}. No setting was changed; for one shell:\n\
             PowerShell: $env:Path = '{directory};' + $env:Path\n\
             cmd: set \"PATH={directory};%PATH%\"\n\
             To keep it, put {directory} first in the system Path: the user Path comes after it."
        )
    } else {
        format!(
            "{directory} is not on PATH before {real}. Add this line to your shell profile (setup changes none):\n\
             export PATH=\"{directory}:$PATH\""
        )
    }
}

/// Places the wrapper in `directory` and returns what to tell the user.
///
/// # Errors
///
/// Says why nothing was installed: the file there is not the wrapper's, there
/// is no `gh`, or `gh --version` fails through the new file.
pub fn setup(directory: &Path) -> Result<String, String> {
    let target = directory.join(GH);
    if owner(&target) == Some(Kind::Foreign) {
        return Err(format!(
            "{} was not written by pinax: refusing to overwrite it",
            target.display()
        ));
    }
    let path = env::var_os("PATH").unwrap_or_default();
    let real = find_real(&path, std::slice::from_ref(&target))
        .ok_or("no gh on PATH: install the GitHub CLI first")?;
    fs::create_dir_all(directory).map_err(|error| failed("create", directory, &error))?;
    let new = directory.join(if cfg!(windows) {
        "gh-pinax-new.exe"
    } else {
        "gh-pinax-new"
    });
    // Checked before it takes the place of `gh`, so a failure changes nothing.
    let installed = write_new(&new).and_then(|()| {
        let version = check(&new)?;
        fs::rename(&new, &target).map_err(|error| failed("replace", &target, &error))?;
        Ok(version)
    });
    if installed.is_err() {
        let _ = fs::remove_file(&new);
    }
    let version = installed?;
    if cfg!(windows) {
        let sidecar = directory.join(SIDECAR);
        fs::read(&target)
            .and_then(|bytes| fs::write(&sidecar, record(&bytes)))
            .map_err(|error| failed("write", &sidecar, &error))?;
    }
    log::prune(SystemTime::now());
    let mut report = format!(
        "installed: {}, in front of {}\ngh --version through it: {version}",
        target.display(),
        real.display()
    );
    if !is_in_front(&path, directory, &real) {
        report.push('\n');
        report.push_str(&path_hint(directory, &real));
    }
    report.push_str("\nlog: ");
    report.push_str(&log_directory());
    Ok(report)
}

/// Deletes the wrapper of pinax from `directory`; the log stays.
///
/// # Errors
///
/// The file there is not the wrapper of pinax, or it cannot be deleted.
pub fn remove(directory: &Path) -> Result<String, String> {
    let target = directory.join(GH);
    match owner(&target) {
        None => Ok(format!("not installed: {}", target.display())),
        Some(Kind::Pinax) => {
            fs::remove_file(&target).map_err(|error| failed("delete", &target, &error))?;
            if cfg!(windows) {
                let _ = fs::remove_file(directory.join(SIDECAR));
            }
            Ok(format!(
                "removed: {} (the log stays in {})",
                target.display(),
                log_directory()
            ))
        }
        Some(_) => Err(format!(
            "{} is not the pinax wrapper: refusing to delete it",
            target.display()
        )),
    }
}

/// The line of [`status`] for a Windows copy of another build than the running
/// binary; `None` when they are the same or one of them cannot be read.
fn other_build(directory: &Path) -> Option<String> {
    let target = directory.join(GH);
    let running = env::current_exe().ok()?;
    if fs::read(&target).ok()? == fs::read(&running).ok()? {
        return None;
    }
    // `setup-wrapper` without `--dir` would leave a copy elsewhere as it is.
    let dir = if default_directory().as_deref() == Some(directory) {
        String::new()
    } else {
        format!(" --dir \"{}\"", directory.display())
    };
    Some(format!(
        "outdated: {} differs from the running pinax ({}): run `pinax setup-wrapper{dir}`",
        target.display(),
        running.display()
    ))
}

/// Whether the wrapper is in `directory` and the first `gh` on `PATH`, and on
/// Windows, in a further line, whether it is another build than this binary.
#[must_use]
pub fn status(directory: &Path) -> String {
    let target = directory.join(GH);
    let path = env::var_os("PATH").unwrap_or_default();
    let installed = owner(&target);
    let label = match installed {
        Some(Kind::Pinax) => "installed",
        Some(Kind::GithubQuota) => "is the github-quota wrapper (setup-wrapper replaces it)",
        Some(Kind::Foreign) | None => "not installed",
    };
    let first = env::split_paths(&path)
        .map(|entry| entry.join(GH))
        .find(|file| super::is_executable(file));
    let is_first = installed == Some(Kind::Pinax)
        && first.as_ref().and_then(|file| fs::canonicalize(file).ok())
            == fs::canonicalize(&target).ok();
    let name = |file: Option<PathBuf>, none: &str| {
        file.map_or_else(|| none.to_owned(), |file| file.display().to_string())
    };
    let mut report = format!(
        "wrapper: {} {label}\nfirst on PATH: {} (gh runs {})\nreal gh: {}\nlog: {}",
        target.display(),
        if is_first { "yes" } else { "no" },
        name(first, "nothing"),
        name(find_real(&path, std::slice::from_ref(&target)), "none"),
        log_directory()
    );
    // Last, so the other lines keep their place. On Unix the wrapper is a
    // script that runs the installed binary.
    if cfg!(windows)
        && installed == Some(Kind::Pinax)
        && let Some(line) = other_build(directory)
    {
        report.push('\n');
        report.push_str(&line);
    }
    report
}

fn log_directory() -> String {
    log::directory().map_or_else(
        || "none (no home directory)".to_owned(),
        |directory| directory.display().to_string(),
    )
}
