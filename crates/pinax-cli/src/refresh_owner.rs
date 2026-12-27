//! `refresh --owner`: the refresh of every copy of an owner.

use std::process::ExitCode;

use pinax::{Failed, Mirror, RefreshOptions};
use serde::Serialize;

use crate::mirror::{Failure, Owner, Refreshed, line, refresh, render};
use crate::missing::say;

/// What `refresh --owner --json` prints.
#[derive(Serialize)]
struct Done {
    /// `host/owner`.
    owner: String,
    /// By repository name.
    refreshed: Vec<One>,
    /// By repository name.
    failed: Vec<Failed>,
}

#[derive(Serialize)]
struct One {
    repo: String,
    #[serde(flatten)]
    refreshed: Refreshed,
}

/// Refreshes the copies of `owner` one after the other. Without `json` each
/// repository has its line as soon as it is done, a failed one on standard
/// error. A failed one makes the exit code 1. A store that was never refreshed
/// is no copy, and is left as it is.
pub(crate) fn run(owner: &Owner, json: bool, account: Option<&str>) -> Result<ExitCode, Failure> {
    let mut done = Done {
        // As the copies name it.
        owner: owner.to_string().to_ascii_lowercase(),
        refreshed: Vec::new(),
        failed: Vec::new(),
    };
    for (repo, opened) in Mirror::each_of(&owner.host, &owner.owner)? {
        match opened
            .map_err(Failure::from)
            .and_then(|mirror| again(mirror, account))
        {
            Ok(Some(refreshed)) => {
                if !json {
                    say(&format!("{repo}: {}", refreshed.summary()));
                }
                done.refreshed.push(One { repo, refreshed });
            }
            Ok(None) => {}
            Err(Failure::Usage(error) | Failure::Error(error)) => {
                if !json {
                    let mut text = String::new();
                    line(&mut text, &format!("{repo}: failed: {error}"));
                    eprint!("pinax: {text}");
                }
                done.failed.push(Failed { repo, error });
            }
        }
    }
    let code = if done.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    if json {
        let printed = crate::print(Ok(render(true, &done, String::new)?));
        return Ok(if done.failed.is_empty() {
            printed
        } else {
            code
        });
    }
    if done.refreshed.is_empty() && done.failed.is_empty() {
        say(&format!("nothing to refresh: no copy of {}", done.owner));
    }
    Ok(code)
}

/// The refresh of one store, as `refresh --repo` does it; `None` for a store
/// that is no copy.
fn again(mirror: Mirror, account: Option<&str>) -> Result<Option<Refreshed>, Failure> {
    if !mirror.is_refreshed()? {
        return Ok(None);
    }
    let options = RefreshOptions {
        account: account.map(str::to_owned),
        force: true,
        ..RefreshOptions::default()
    };
    let (_, done) = refresh(mirror, &options)?;
    Ok(Some(done.into()))
}
