//! `refresh --missing`: the first refresh of the repositories the wrapper was
//! often asked for without a copy.

use std::io::Write as _;
use std::process::ExitCode;

use pinax::report::{self, Missing, RepoCount};
use pinax::{Mirror, RefreshOptions};
use serde::Serialize;

use crate::mirror::{Failure, line, refresh, render};

/// What `refresh --missing --json` prints.
#[derive(Default, Serialize)]
struct Done {
    created: Vec<Created>,
    skipped: Vec<Skipped>,
    failed: Vec<Failed>,
}

#[derive(Serialize)]
struct Created {
    repo: String,
    calls: u64,
    rest_calls: u64,
    graphql_points: u64,
}

#[derive(Serialize)]
struct Skipped {
    repo: String,
    calls: u64,
}

#[derive(Serialize)]
struct Failed {
    repo: String,
    calls: u64,
    error: String,
}

/// Creates the copies one after the other. Without `json` each repository has
/// its line as soon as it is done, a failed one on standard error. A failed one
/// makes the exit code 1.
pub(crate) fn run(
    day: Option<&str>,
    json: bool,
    account: Option<&str>,
) -> Result<ExitCode, Failure> {
    let Missing {
        day,
        create,
        skipped,
    } = report::missing(day).map_err(|error| match error {
        report::Error::NotADate(_) => Failure::Usage(error.to_string()),
        report::Error::Io(_) => Failure::Error(error.to_string()),
    })?;
    let nothing = create.is_empty() && skipped.is_empty();
    let mut done = Done::default();
    for RepoCount { repo, calls } in skipped {
        if !json {
            say(&format!(
                "{repo}: {calls} calls, not created: its owner has no copy here; \
                 pinax refresh --repo {repo} creates one"
            ));
        }
        done.skipped.push(Skipped { repo, calls });
    }
    for RepoCount { repo, calls } in create {
        match first_refresh(&repo, account) {
            Ok(refreshed) => {
                let (rest_calls, graphql_points) =
                    (refreshed.cost.rest_calls, refreshed.cost.graphql_points);
                if !json {
                    say(&format!(
                        "{repo}: {calls} calls, created: REST calls {rest_calls}, \
                         GraphQL points {graphql_points}"
                    ));
                }
                done.created.push(Created {
                    repo,
                    calls,
                    rest_calls,
                    graphql_points,
                });
            }
            Err(Failure::Usage(error) | Failure::Error(error)) => {
                if !json {
                    let mut text = String::new();
                    line(
                        &mut text,
                        &format!("{repo}: {calls} calls, failed: {error}"),
                    );
                    eprint!("pinax: {text}");
                }
                done.failed.push(Failed { repo, calls, error });
            }
        }
    }
    let code = if done.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    if json {
        let text = render(true, &done, String::new)?;
        let printed = crate::print(Ok(text));
        return Ok(if done.failed.is_empty() {
            printed
        } else {
            code
        });
    }
    if nothing {
        say(&format!(
            "nothing to create: no repository without a copy had {} calls on {day} (UTC)",
            report::MISSING_CALLS
        ));
    }
    Ok(code)
}

/// The copy of `<owner>/<repo>` on github.com; a failure leaves none behind.
fn first_refresh(repo: &str, account: Option<&str>) -> Result<pinax::Refresh, Failure> {
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| Failure::Error("expected owner/repo".to_owned()))?;
    let mut mirror = Mirror::open("github.com", owner, name)?;
    let options = RefreshOptions {
        account: account.map(str::to_owned),
        force: true,
        ..RefreshOptions::default()
    };
    let refreshed = refresh(&mut mirror, &options);
    if refreshed.is_err()
        && let Err(error) = mirror.discard_unfilled()
    {
        // The error of the refresh matters more.
        eprintln!("pinax: {repo}: cannot remove the empty store: {error}");
    }
    refreshed
}

/// One line on standard output. A reader that went away does not stop the rest.
fn say(content: &str) {
    let mut text = String::new();
    line(&mut text, content);
    let _ = std::io::stdout().write_all(text.as_bytes());
}
