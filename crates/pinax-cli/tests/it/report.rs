//! `pinax report` on log fixtures; the call log tests are those of
//! `github-quota report`.

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::common::{isolate, validate};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

const SCHEMA: &str = include_str!("../../../../schema/report.schema.json");
const DAY: &str = "2026-12-19";

const EXPECTED: &str =
    "2026-12-19 (UTC): 8 calls: REST 3, GraphQL 4, other 1; cache: hit 1, miss 1, pass 1
estimated quota: REST core 2, GraphQL points 4 (at least), search 0
saved: 1 calls (cache hit 1, mirror 0, revalidated 0)

07:00 UTC: 7 calls: REST 3, GraphQL 4, other 0; cache: hit 1, miss 1, pass 1
  estimated quota: REST core 2, GraphQL points 4 (at least), search 0
  saved: 1 calls (cache hit 1, mirror 0, revalidated 0)
  by directory and agent:
     5  /w/a  claude
     2  /w/b  - (zsh > node)
  by call:
     3  graphql  pr checks
     2  rest     api repos/o/r/pulls
     1  graphql  api graphql
     1  rest     run watch
  polls (same call, same directory):
     3  pr checks  /w/a  shortest gap 30 s
     2  api repos/o/r/pulls  /w/a  shortest gap 60 s

09:00 UTC: 1 call: REST 0, GraphQL 0, other 1
  estimated quota: REST core 0, GraphQL points 0 (at least), search 0
  saved: 0 calls (cache hit 0, mirror 0, revalidated 0)
  by directory and agent:
     1  /w/b  - (zsh > node)
  by call:
     1  other    auth status
  polls: none
";

/// A state directory of its own, removed on drop.
struct State(PathBuf);

impl State {
    fn new(name: &str) -> std::io::Result<Self> {
        let root = std::env::temp_dir().join(format!("pinax-report-{}-{name}", std::process::id()));
        fs::create_dir_all(root.join("gh-calls"))?;
        fs::create_dir_all(root.join("pinax").join("refresh"))?;
        fs::create_dir_all(root.join("pinax").join("query"))?;
        Ok(Self(root))
    }

    fn calls(&self, day: &str) -> PathBuf {
        self.0.join("gh-calls").join(format!("{day}.tsv"))
    }

    fn refreshes(&self, day: &str) -> PathBuf {
        self.0
            .join("pinax")
            .join("refresh")
            .join(format!("{day}.tsv"))
    }

    fn queries(&self, day: &str) -> PathBuf {
        self.0
            .join("pinax")
            .join("query")
            .join(format!("{day}.tsv"))
    }

    fn errors(&self) -> PathBuf {
        self.0.join("gh-calls").join("errors.log")
    }

    fn report(&self, args: &[&str]) -> std::io::Result<Output> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pinax"));
        isolate(&mut command, &self.0)
            .arg("report")
            .args(args)
            .output()
    }

    fn text(&self, day: &str) -> Result<String, Box<dyn Error>> {
        let out = self.report(&["--day", day])?;
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        assert_eq!(out.status.code(), Some(0));
        Ok(String::from_utf8(out.stdout)?)
    }

    fn json(&self, day: &str) -> Result<Value, Box<dyn Error>> {
        let out = self.report(&["--json", "--day", day])?;
        assert_eq!(out.status.code(), Some(0));
        Ok(serde_json::from_slice(&out.stdout)?)
    }
}

impl Drop for State {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line(time: &str, cwd: &str, agent: &str, method: &str, call: &str, cache: &str) -> String {
    let mut line = [time, "node", "zsh", cwd, "-", agent, "login", method, call].join("\t");
    // Older lines lack the cache column.
    if !cache.is_empty() {
        line = format!("{line}\t{cache}");
    }
    line
}

/// The log fixture of the `github-quota` report tests.
fn call_log() -> String {
    let pulls = "api repos/o/r/pulls";
    [
        line(
            "2026-12-19T07:00:00Z",
            "/w/a",
            "claude",
            "-",
            "pr checks",
            "",
        ),
        line(
            "2026-12-19T07:00:30Z",
            "/w/a",
            "claude",
            "-",
            "pr checks",
            "pass",
        ),
        line(
            "2026-12-19T07:01:40Z",
            "/w/a",
            "claude",
            "-",
            "pr checks",
            "",
        ),
        line(
            "2026-12-19T07:10:00Z",
            "/w/a",
            "claude",
            "GET",
            pulls,
            "hit",
        ),
        line(
            "2026-12-19T07:11:00Z",
            "/w/a",
            "claude",
            "GET",
            pulls,
            "miss",
        ),
        line(
            "2026-12-19T07:20:00Z",
            "/w/b",
            "-",
            "POST",
            "api graphql",
            "",
        ),
        line("2026-12-19T07:30:00Z", "/w/b", "-", "-", "run watch", ""),
        "a broken line".to_owned(),
        line("2026-12-19T09:05:00Z", "/w/b", "-", "-", "auth status", ""),
        String::new(),
    ]
    .join("\n")
}

const REFRESH_LOG: &str = "2026-12-19T07:05:00Z\tgithub.com/o/r\t2\t1
2026-12-19T07:06:00Z\tgithub.com/o/s\t2\t0
a broken line
2026-12-19T11:00:00Z\tgithub.com/o/r\t3\t5
";

#[test]
fn lists_hours_callers_calls_and_polls_of_a_day_from_a_fixed_log() -> TestResult {
    let state = State::new("day")?;
    fs::write(state.calls(DAY), call_log())?;
    assert_eq!(state.text(DAY)?, EXPECTED);
    Ok(())
}

/// Rows without an agent: a parent and its parent, a parent alone, nothing
/// known, and a row with an agent that names no process.
fn agentless_log() -> String {
    [
        "2026-12-19T07:00:00Z\tnode\tlaunchd\t/w/a\t-\t-\tlogin\tGET\tapi repos/o/r/pulls",
        "2026-12-19T07:10:00Z\tzsh\t-\t/w/a\t-\t-\tlogin\tGET\trun watch",
        "2026-12-19T07:20:00Z\t-\t-\t/w/b\t-\t-\tlogin\tGET\tapi repos/o/r/pulls",
        "2026-12-19T07:30:00Z\tnode\tlaunchd\t/w/c\t-\tclaude\tlogin\tGET\trun watch",
    ]
    .join("\n")
}

#[test]
fn agentless_rows_name_their_processes_in_text_and_json() -> TestResult {
    let state = State::new("processes")?;
    fs::write(state.calls(DAY), agentless_log())?;
    assert_eq!(
        state.text(DAY)?,
        "2026-12-19 (UTC): 4 calls: REST 4, GraphQL 0, other 0
estimated quota: REST core 4, GraphQL points 0 (at least), search 0
saved: 0 calls (cache hit 0, mirror 0, revalidated 0)

07:00 UTC: 4 calls: REST 4, GraphQL 0, other 0
  estimated quota: REST core 4, GraphQL points 0 (at least), search 0
  saved: 0 calls (cache hit 0, mirror 0, revalidated 0)
  by directory and agent:
     1  /w/a  - (launchd > node)
     1  /w/a  - (zsh)
     1  /w/b  -
     1  /w/c  claude
  by call:
     2  rest     api repos/o/r/pulls
     2  rest     run watch
  polls: none
"
    );

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["hours"][0]["by_directory_and_agent"],
        json!([
            {"cwd": "/w/a", "agent": "-", "calls": 1, "parent": "node", "grandparent": "launchd"},
            {"cwd": "/w/a", "agent": "-", "calls": 1, "parent": "zsh", "grandparent": null},
            {"cwd": "/w/b", "agent": "-", "calls": 1, "parent": null, "grandparent": null},
            {"cwd": "/w/c", "agent": "claude", "calls": 1}
        ])
    );
    Ok(())
}

#[test]
fn calls_answered_from_the_mirror_are_counted_as_mirror() -> TestResult {
    let state = State::new("answered")?;
    let view = "issue view";
    let log = [
        line(
            "2026-12-19T07:00:00Z",
            "/w/a",
            "claude",
            "-",
            view,
            "mirror",
        ),
        line(
            "2026-12-19T07:01:00Z",
            "/w/a",
            "claude",
            "-",
            view,
            "mirror",
        ),
        line("2026-12-19T07:02:00Z", "/w/a", "claude", "-", view, "pass"),
    ]
    .join("\n");
    fs::write(state.calls(DAY), log)?;

    assert!(state.text(DAY)?.starts_with(
        "2026-12-19 (UTC): 3 calls: REST 0, GraphQL 3, other 0; cache: hit 0, miss 0, pass 1, mirror 2\n"
    ));
    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["calls"]["cache"],
        json!({"hit": 0, "miss": 0, "pass": 1, "mirror": 2, "revalidated": 0})
    );
    Ok(())
}

#[test]
fn estimates_the_quota_per_resource_and_the_calls_saved() -> TestResult {
    let state = State::new("quota")?;
    let rows = [
        ("07:00:00", "api repos/o/r/pulls", "miss"),
        ("07:01:00", "api repos/o/r/pulls", "pass"),
        ("07:02:00", "api repos/o/r/pulls", "hit"),
        ("07:03:00", "api repos/o/r/pulls", "hit"),
        ("07:04:00", "api search/issues", "miss"),
        ("07:05:00", "api search/code", "hit"),
        ("07:06:00", "search prs", "pass"),
        ("07:07:00", "issue view", "mirror"),
        ("07:08:00", "issue view", "pass"),
        ("07:09:00", "api graphql", "pass"),
        ("08:00:00", "issue list", "mirror"),
        ("08:01:00", "auth status", "-"),
    ];
    let log = rows
        .map(|(time, call, cache)| {
            line(
                &format!("{DAY}T{time}Z"),
                "/w/a",
                "claude",
                "-",
                call,
                cache,
            )
        })
        .join("\n");
    fs::write(state.calls(DAY), log)?;

    let text = state.text(DAY)?;
    assert!(
        text.starts_with(
            "2026-12-19 (UTC): 12 calls: REST 6, GraphQL 4, other 2; cache: hit 3, miss 2, pass 4, mirror 2
estimated quota: REST core 2, GraphQL points 2 (at least), search 2
saved: 5 calls (cache hit 3, mirror 2, revalidated 0)
mirror: 2 answers (gh 2, cli 0, mcp 0) for REST calls 0 (0 free), GraphQL points 0
by repository:
  repository unknown: 2 answers (gh 2)

07:00 UTC: 10 calls"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "08:00 UTC: 2 calls: REST 0, GraphQL 1, other 1; cache: hit 0, miss 0, pass 0, mirror 1
  estimated quota: REST core 0, GraphQL points 0 (at least), search 0
  saved: 1 calls (cache hit 0, mirror 1, revalidated 0)
  mirror: 1 answer (gh 1, cli 0, mcp 0) for REST calls 0 (0 free), GraphQL points 0
"
        ),
        "{text}"
    );

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["calls"]["quota"],
        json!({"rest_requests": 2, "graphql_points": 2, "search_requests": 2})
    );
    assert_eq!(
        report["calls"]["saved"],
        json!({"calls": 5, "cache_hit": 3, "mirror": 2, "revalidated": 0})
    );
    assert_eq!(
        report["hours"][0]["calls"]["quota"],
        json!({"rest_requests": 2, "graphql_points": 2, "search_requests": 2})
    );
    assert_eq!(
        report["hours"][1]["calls"]["saved"],
        json!({"calls": 1, "cache_hit": 0, "mirror": 1, "revalidated": 0})
    );
    Ok(())
}

/// `gh pr view` read by the wrapper through its `ETag` cache.
#[test]
fn a_miss_of_pr_view_is_a_rest_request() -> TestResult {
    let state = State::new("live-pull")?;
    let log = [
        ("07:00:00", "miss"),
        ("07:01:00", "hit"),
        ("07:02:00", "pass"),
    ]
    .map(|(time, cache)| {
        let time = format!("{DAY}T{time}Z");
        line(&time, "/w/a", "claude", "-", "pr view", cache)
    })
    .join("\n");
    fs::write(state.calls(DAY), log)?;
    let report = state.json(DAY)?;
    assert_eq!(
        report["calls"]["quota"],
        json!({"rest_requests": 1, "graphql_points": 1, "search_requests": 0})
    );
    assert_eq!(report["calls"]["saved"]["cache_hit"], 1);
    Ok(())
}

#[test]
fn a_miss_of_issue_view_is_a_rest_request() -> TestResult {
    let state = State::new("live-comments")?;
    let time = format!("{DAY}T07:00:00Z");
    let log = line(&time, "/w/a", "claude", "-", "issue view", "miss");
    fs::write(state.calls(DAY), log)?;
    assert_eq!(
        state.json(DAY)?["calls"]["quota"],
        json!({"rest_requests": 1, "graphql_points": 0, "search_requests": 0})
    );
    Ok(())
}

#[test]
fn a_revalidated_call_costs_nothing_and_is_saved() -> TestResult {
    let state = State::new("revalidated")?;
    let log = [
        ("07:00:00", "api repos/o/r/pulls", "revalidated"),
        ("07:01:00", "api repos/o/r/pulls", "revalidated"),
        ("07:02:00", "api repos/o/r/pulls", "pass"),
    ]
    .map(|(time, call, cache)| {
        line(
            &format!("{DAY}T{time}Z"),
            "/w/a",
            "claude",
            "GET",
            call,
            cache,
        )
    })
    .join("\n");
    fs::write(state.calls(DAY), log)?;

    let text = state.text(DAY)?;
    assert!(
        text.starts_with(
            "2026-12-19 (UTC): 3 calls: REST 3, GraphQL 0, other 0; cache: hit 0, miss 0, pass 1, revalidated 2
estimated quota: REST core 1, GraphQL points 0 (at least), search 0
saved: 2 calls (cache hit 0, mirror 0, revalidated 2)
"
        ),
        "{text}"
    );
    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["calls"]["cache"],
        json!({"hit": 0, "miss": 0, "pass": 1, "mirror": 0, "revalidated": 2})
    );
    assert_eq!(
        report["calls"]["quota"],
        json!({"rest_requests": 1, "graphql_points": 0, "search_requests": 0})
    );
    assert_eq!(
        report["calls"]["saved"],
        json!({"calls": 2, "cache_hit": 0, "mirror": 0, "revalidated": 2})
    );
    Ok(())
}

/// GitHub does not charge `GET /rate_limit`.
#[test]
fn api_rate_limit_is_a_call_that_costs_and_saves_nothing() -> TestResult {
    let state = State::new("rate-limit")?;
    let log = [
        ("07:00:00", "api rate_limit", "miss"),
        ("07:01:00", "api rate_limit", "pass"),
        ("07:02:00", "api rate_limit", "hit"),
        ("07:03:00", "api rate_limit", "revalidated"),
        ("07:04:00", "api /rate_limit", "pass"),
        ("07:05:00", "api /rate_limit", "hit"),
    ]
    .map(|(time, call, cache)| {
        let time = format!("{DAY}T{time}Z");
        line(&time, "/w/a", "claude", "GET", call, cache)
    })
    .join("\n");
    fs::write(state.calls(DAY), log)?;

    let text = state.text(DAY)?;
    for expected in [
        "     4  rest     api rate_limit\n",
        "     2  rest     api /rate_limit\n",
    ] {
        assert!(text.contains(expected), "{expected:?} not in {text}");
    }
    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    for calls in [&report["calls"], &report["hours"][0]["calls"]] {
        assert_eq!(calls["rest"], 6);
        assert_eq!(
            calls["quota"],
            json!({"rest_requests": 0, "graphql_points": 0, "search_requests": 0})
        );
        assert_eq!(
            calls["saved"],
            json!({"calls": 0, "cache_hit": 0, "mirror": 0, "revalidated": 0})
        );
    }
    Ok(())
}

/// The fifth column, the requests answered with `304`, is not in the lines of
/// an older pinax.
#[test]
fn sums_refresh_lines_of_four_and_five_columns() -> TestResult {
    let state = State::new("free-requests")?;
    let log = "2026-12-19T07:00:00Z\tgithub.com/o/r\t4\t0\t4
2026-12-19T07:01:00Z\tgithub.com/o/r\t5\t2
2026-12-19T07:02:00Z\tgithub.com/o/r\t6\t7\t3
2026-12-19T07:03:00Z\tgithub.com/o/r\t9\t9\tmany
";
    fs::write(state.refreshes(DAY), log)?;

    let text = state.text(DAY)?;
    for expected in [
        "\nmirror refreshes: 3, REST calls 15 (7 free), GraphQL points 9\n",
        "\nmirror: 0 answers (gh 0, cli 0, mcp 0) for REST calls 15 (7 free), GraphQL points 9\n",
    ] {
        assert!(text.contains(expected), "{expected:?} not in {text}");
    }
    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    for mirror in [&report["mirror"], &report["hours"][0]["mirror"]] {
        assert_eq!(
            *mirror,
            json!({"refreshes": 3, "rest_calls": 15, "rest_not_modified": 7, "graphql_points": 9,
                   "charged": no_charged(), "charged_unknown": 3})
        );
    }
    Ok(())
}

/// The counts of a report whose refreshes name no request.
fn no_charged() -> Value {
    json!({"issues": 0, "events": 0, "comments": 0, "milestones": 0, "labels": 0, "blockers": 0})
}

/// The sixth column, the charged requests by route, is not in the lines of an
/// older pinax. A line with a column that cannot be read is skipped.
#[test]
fn sums_the_charged_requests_per_route_and_counts_the_unknown_refreshes() -> TestResult {
    let state = State::new("charged")?;
    let log = "2026-12-19T07:00:00Z\tgithub.com/o/r\t6\t0\t1\tissues:2,events:1,blockers:2
2026-12-19T07:01:00Z\tgithub.com/o/r\t4\t0\t4\t-
2026-12-19T07:02:00Z\tgithub.com/o/r\t5\t2
2026-12-19T08:00:00Z\tgithub.com/o/s\t5\t0\t0\tissues:1,comments:1,milestones:1,labels:2
2026-12-19T08:01:00Z\tgithub.com/o/r\t2\t0\t1
2026-12-19T08:02:00Z\tgithub.com/o/r\t9\t0\t0\tpulls:9
2026-12-19T08:03:00Z\tgithub.com/o/r\t9\t0\t0\tissues:many
2026-12-19T08:04:00Z\tgithub.com/o/r\t9\t0\t0\t
";
    fs::write(state.refreshes(DAY), log)?;

    let text = state.text(DAY)?;
    let expected = "\nmirror refreshes: 5, REST calls 22 (6 free), GraphQL points 2\n\
                    charged REST requests: issues 3, events 1, comments 1, milestones 1, \
                    labels 2, blockers 2; unknown for 2 refreshes\n";
    assert!(text.contains(expected), "{expected:?} not in {text}");
    assert_eq!(
        text.matches("\ncharged REST requests:").count(),
        1,
        "{text}"
    );

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["mirror"]["charged"],
        json!({"issues": 3, "events": 1, "comments": 1, "milestones": 1, "labels": 2, "blockers": 2})
    );
    assert_eq!(report["mirror"]["charged_unknown"], 2);
    assert_eq!(report["hours"][1]["mirror"]["charged"]["comments"], 1);
    assert_eq!(report["hours"][1]["mirror"]["charged_unknown"], 1);

    let known = "2026-12-19T07:00:00Z\tgithub.com/o/r\t1\t0\t0\tevents:1\n";
    fs::write(state.refreshes(DAY), known)?;
    let text = state.text(DAY)?;
    assert!(
        text.contains("milestones 0, labels 0, blockers 0\n"),
        "{text}"
    );
    Ok(())
}

/// One refresh per trigger, two of one, a line of an older pinax with 15
/// columns and one with a trigger this pinax does not know.
fn triggered_log() -> String {
    let counted = "login-env\t\t\t\t\t\t\t\t";
    let line = |rest: u64, points: u64, more: &str| {
        format!("2026-12-19T07:00:00Z\tgithub.com/o/r\t{rest}\t{points}\t1\t-\t{counted}{more}\n")
    };
    [
        line(2, 1, "\tfull:requested"),
        line(3, 0, "\tmarked"),
        line(4, 2, ""),
        line(2, 0, "\tmax-age"),
        line(3, 1, "\tmax-age"),
        line(2, 0, "\tforced"),
        line(5, 3, "\tfull:first-sync"),
        line(5, 3, "\tfull:due"),
        line(5, 3, "\tfull:all-marked"),
        line(5, 3, "\tfull:incomplete-events"),
        line(2, 1, "\tsomething-newer"),
    ]
    .concat()
}

#[test]
fn shows_the_refreshes_and_their_cost_per_trigger() -> TestResult {
    let state = State::new("triggers")?;
    fs::write(state.refreshes(DAY), triggered_log())?;
    // Name, refreshes, charged REST requests, GraphQL points.
    let used = [
        (Some("max-age"), 2, 3, 1),
        (Some("marked"), 1, 2, 0),
        (Some("forced"), 1, 1, 0),
        (Some("full:first-sync"), 1, 4, 3),
        (Some("full:due"), 1, 4, 3),
        (Some("full:all-marked"), 1, 4, 3),
        (Some("full:incomplete-events"), 1, 4, 3),
        (Some("full:requested"), 1, 1, 1),
        (None, 2, 4, 3),
    ];

    let text = state.text(DAY)?;
    let lines: String = used
        .iter()
        .map(|&(trigger, refreshes, rest, points)| {
            let name = trigger.unwrap_or("trigger unknown");
            let plural = if refreshes == 1 { "" } else { "es" };
            format!(
                "  {name}: {refreshes} refresh{plural}, charged REST requests {rest}, GraphQL points {points}\n"
            )
        })
        .collect();
    let block = format!("by trigger:\n{lines}");
    assert!(text.contains(&block), "{text}");

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    let triggers: Vec<Value> = used
        .iter()
        .map(|&(trigger, refreshes, rest, points)| {
            json!({"trigger": trigger, "refreshes": refreshes, "rest_charged": rest,
                   "graphql_points": points})
        })
        .collect();
    assert_eq!(report["triggers"], Value::from(triggers));
    Ok(())
}

/// Refreshes of two kinds of token in two windows of `core`, one of an older
/// pinax and one whose counts cannot be read.
const COUNTED: &str = "\
2026-12-19T07:00:00Z\tgithub.com/o/r\t4\t0\t4\t-\tlogin-env\t5000\t100\t4900\t2026-12-19T07:50:00Z\t5000\t10\t4990\t2026-12-19T07:55:00Z
2026-12-19T07:01:00Z\tgithub.com/o/r\t4\t1\t0\tissues:4\tlogin-env\t5000\t140\t4860\t2026-12-19T07:50:00Z\t\t\t\t
2026-12-19T08:00:00Z\tgithub.com/o/r\t4\t0\t4\t-\tlogin-env\t5000\t30\t4970\t2026-12-19T08:50:00Z\t\t\t\t
2026-12-19T08:01:00Z\tgithub.com/o/s\t4\t0\t4\t-\tapp\t15000\t7\t14993\t2026-12-19T08:10:00Z\t\t\t\t
2026-12-19T08:02:00Z\tgithub.com/o/r\t3\t0\t3\t-
2026-12-19T08:03:00Z\tgithub.com/o/r\t9\t9\t0\t-\tlogin\t5000\tmany\t1\t2026-12-19T09:00:00Z\t\t\t\t
";

#[test]
fn shows_the_fullest_window_of_github_per_token_and_resource() -> TestResult {
    let state = State::new("counted")?;
    fs::write(state.refreshes(DAY), COUNTED)?;

    let text = state.text(DAY)?;
    let fullest = "counted by GitHub: core 7 of 15000 used (token app, reset 2026-12-19T08:10:00Z)
counted by GitHub: core 140 of 5000 used (token login-env, reset 2026-12-19T07:50:00Z)
counted by GitHub: graphql 10 of 5000 used (token login-env, reset 2026-12-19T07:55:00Z)
";
    assert!(
        text.starts_with(&format!("{DAY} (UTC): no calls logged\n{fullest}")),
        "{text}"
    );
    assert_eq!(text.matches("counted by GitHub").count(), 3, "{text}");
    assert!(text.contains("\nmirror refreshes: 5, "), "{text}");

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    let window = |token: &str, resource: &str, reset: &str, used: u64, limit: u64| {
        json!({"token": token, "resource": resource, "reset": format!("2026-12-19T{reset}Z"),
               "used": used, "limit": limit})
    };
    assert_eq!(
        report["windows"],
        json!([
            window("app", "core", "08:10:00", 7, 15000),
            window("login-env", "core", "07:50:00", 140, 5000),
            window("login-env", "core", "08:50:00", 30, 5000),
            window("login-env", "graphql", "07:55:00", 10, 5000),
        ])
    );

    // With calls the lines stand under the estimate.
    fs::write(state.calls(DAY), call_log())?;
    let text = state.text(DAY)?;
    let under = format!("search 0\n{fullest}saved: 1 calls");
    assert!(text.contains(&under), "{text}");
    assert_eq!(text.matches("counted by GitHub").count(), 3, "{text}");
    Ok(())
}

#[test]
fn says_so_for_a_day_without_a_log() -> TestResult {
    let state = State::new("empty")?;
    assert_eq!(
        state.text("2026-12-18")?,
        "2026-12-18 (UTC): no calls logged\n"
    );
    Ok(())
}

#[test]
fn mirror_refreshes_are_their_own_row_and_leave_the_call_numbers() -> TestResult {
    let state = State::new("mirror")?;
    fs::write(state.calls(DAY), call_log())?;
    fs::write(state.refreshes(DAY), REFRESH_LOG)?;
    let expected = EXPECTED
        .replacen(
            "revalidated 0)\n\n07:00",
            "revalidated 0)\nmirror refreshes: 3, REST calls 7 (0 free), GraphQL points 6\n\
             charged REST requests: issues 0, events 0, comments 0, milestones 0, labels 0, blockers 0; unknown for 3 refreshes\n\
             mirror: 0 answers (gh 0, cli 0, mcp 0) for REST calls 7 (0 free), GraphQL points 6\n\
             by repository:\n  \
             github.com/o/r: 2 refreshes, charged REST requests 5, GraphQL points 6; 0 answers (gh 0, cli 0, mcp 0)\n  \
             github.com/o/s: 1 refresh, charged REST requests 2, GraphQL points 0; 0 answers (gh 0, cli 0, mcp 0)\n\
             by trigger:\n  \
             trigger unknown: 3 refreshes, charged REST requests 7, GraphQL points 6\n\n07:00",
            1,
        )
        .replacen(
            "revalidated 0)\n  by directory",
            "revalidated 0)\n  mirror refreshes: 2, REST calls 4 (0 free), GraphQL points 1\n  \
             mirror: 0 answers (gh 0, cli 0, mcp 0) for REST calls 4 (0 free), GraphQL points 1\n  by directory",
            1,
        )
        + "
11:00 UTC: 0 calls: REST 0, GraphQL 0, other 0
  mirror refreshes: 1, REST calls 3 (0 free), GraphQL points 5
  mirror: 0 answers (gh 0, cli 0, mcp 0) for REST calls 3 (0 free), GraphQL points 5
";
    assert_eq!(state.text(DAY)?, expected);
    Ok(())
}

#[test]
fn a_day_with_refreshes_only_shows_them() -> TestResult {
    let state = State::new("refreshes")?;
    fs::write(state.refreshes(DAY), REFRESH_LOG)?;
    assert!(state.text(DAY)?.starts_with(
        "2026-12-19 (UTC): no calls logged\nmirror refreshes: 3, REST calls 7 (0 free), GraphQL points 6\n"
    ));
    Ok(())
}

#[test]
fn json_holds_the_numbers_and_matches_the_schema() -> TestResult {
    let state = State::new("json")?;
    fs::write(state.calls(DAY), call_log())?;
    fs::write(state.refreshes(DAY), REFRESH_LOG)?;
    let report = state.json(DAY)?;

    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    validate(&state.json("2026-12-18")?, &schema, &schema, "$")?;

    assert_eq!(report["day"], DAY);
    assert_eq!(
        report["calls"],
        json!({"total": 8, "rest": 3, "graphql": 4, "other": 1,
               "cache": {"hit": 1, "miss": 1, "pass": 1, "mirror": 0, "revalidated": 0},
               "quota": {"rest_requests": 2, "graphql_points": 4, "search_requests": 0},
               "saved": {"calls": 1, "cache_hit": 1, "mirror": 0, "revalidated": 0}})
    );
    assert_eq!(
        report["mirror"],
        json!({"refreshes": 3, "rest_calls": 7, "rest_not_modified": 0, "graphql_points": 6,
               "charged": no_charged(), "charged_unknown": 3})
    );
    let hour = &report["hours"][0];
    assert_eq!(hour["hour"], 7);
    assert_eq!(
        hour["by_directory_and_agent"][0],
        json!({"cwd": "/w/a", "agent": "claude", "calls": 5})
    );
    assert_eq!(
        hour["by_call"][0],
        json!({"class": "graphql", "call": "pr checks", "calls": 3})
    );
    assert_eq!(
        hour["polls"][0],
        json!({"call": "pr checks", "cwd": "/w/a", "calls": 3, "shortest_gap_seconds": 30})
    );
    Ok(())
}

#[test]
fn the_schema_check_refuses_what_the_schema_does_not_describe() -> TestResult {
    let schema: Value = serde_json::from_str(SCHEMA)?;
    let empty = State::new("schema")?.json(DAY)?;
    for (field, value) in [("extra", json!(1)), ("day", json!(1))] {
        let mut report = empty.clone();
        report[field] = value;
        assert!(validate(&report, &schema, &schema, "$").is_err(), "{field}");
    }
    Ok(())
}

const QUERY_LOG: &str = "2026-12-19T07:00:00Z\tgithub.com/o/r\tcli\tready
2026-12-19T07:00:01Z\tgithub.com/o/r\tmcp\tshow
2026-12-19T07:00:02Z\tgithub.com/o/s\tcli\tlist
a broken line
2026-12-19T07:00:03Z\tgithub.com/o/r\tweb\tlist
2026-12-18T07:00:00Z\tgithub.com/o/r\tcli\tlist
2026-12-19T12:00:00Z\tgithub.com/o/r\tmcp\tsearch
";

#[test]
fn sets_the_answers_of_the_mirror_against_the_cost_of_its_refreshes() -> TestResult {
    let state = State::new("balance")?;
    let view = |time: &str, cache: &str| line(time, "/w/a", "claude", "-", "issue view", cache);
    let calls = [
        view("2026-12-19T07:00:00Z", "mirror"),
        view("2026-12-19T07:00:01Z", "mirror"),
        view("2026-12-19T07:00:02Z", "pass"),
    ];
    fs::write(state.calls(DAY), calls.join("\n"))?;
    fs::write(state.refreshes(DAY), REFRESH_LOG)?;
    fs::write(state.queries(DAY), QUERY_LOG)?;

    let text = state.text(DAY)?;
    for expected in [
        "\nmirror: 6 answers (gh 2, cli 2, mcp 2) for REST calls 7 (0 free), GraphQL points 6\n",
        "\n  mirror: 5 answers (gh 2, cli 2, mcp 1) for REST calls 4 (0 free), GraphQL points 1\n",
        "\n  mirror: 0 answers (gh 0, cli 0, mcp 0) for REST calls 3 (0 free), GraphQL points 5\n",
        // An hour with a query only.
        "\n12:00 UTC: 0 calls: REST 0, GraphQL 0, other 0\n  \
         mirror: 1 answer (gh 0, cli 0, mcp 1) for REST calls 0 (0 free), GraphQL points 0\n",
    ] {
        assert!(text.contains(expected), "{expected:?} not in {text}");
    }

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["answers"],
        json!({"gh": 2, "cli": 2, "mcp": 2, "total": 6})
    );
    assert_eq!(
        report["hours"][0]["answers"],
        json!({"gh": 2, "cli": 2, "mcp": 1, "total": 5})
    );
    Ok(())
}

#[test]
fn shows_what_each_repository_cost_and_answered() -> TestResult {
    let state = State::new("repositories")?;
    let view = |second: &str| {
        let time = format!("{DAY}T07:00:{second}Z");
        line(&time, "/w/a", "claude", "-", "issue view", "mirror")
    };
    // Three answers, of which the query log names the repository of one.
    let calls = [view("00"), view("01"), view("02")].join("\n");
    fs::write(state.calls(DAY), calls)?;
    // `o/s` has a refresh of an older pinax and no answer.
    let refreshes = "2026-12-19T07:00:00Z\tgithub.com/o/r\t6\t2\t4\t-
2026-12-19T08:00:00Z\tgithub.com/o/r\t3\t5\t0\t-
2026-12-19T09:00:00Z\tgithub.com/o/s\t2\t1
2026-12-18T09:00:00Z\tgithub.com/o/old\t2\t1
";
    fs::write(state.refreshes(DAY), refreshes)?;
    let queries = "2026-12-19T07:00:00Z\tgithub.com/o/r\tgh\tissue view
2026-12-19T07:00:01Z\tgithub.com/o/r\tcli\tlist
2026-12-19T07:00:02Z\tgithub.com/o/q\tmcp\tshow
2026-12-18T07:00:00Z\tgithub.com/o/old\tgh\tissue view
";
    fs::write(state.queries(DAY), queries)?;

    let text = state.text(DAY)?;
    let block = "
by repository:
  github.com/o/q: 0 refreshes, charged REST requests 0, GraphQL points 0; 1 answer (gh 0, cli 0, mcp 1)
  github.com/o/r: 2 refreshes, charged REST requests 5, GraphQL points 7; 2 answers (gh 1, cli 1, mcp 0)
  github.com/o/s: 1 refresh, charged REST requests 2, GraphQL points 1; 0 answers (gh 0, cli 0, mcp 0)
  repository unknown: 2 answers (gh 2)
by trigger:
  trigger unknown: 3 refreshes, charged REST requests 7, GraphQL points 8

07:00 UTC";
    assert!(text.contains(block), "{text}");

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    let used = |repo: Option<&str>, cost: [u64; 3], [gh, cli, mcp]: [u64; 3]| {
        json!({"repo": repo, "refreshes": cost[0], "rest_charged": cost[1],
               "graphql_points": cost[2],
               "answers": {"gh": gh, "cli": cli, "mcp": mcp, "total": gh + cli + mcp}})
    };
    assert_eq!(
        report["repositories"],
        json!([
            used(Some("github.com/o/q"), [0, 0, 0], [0, 0, 1]),
            used(Some("github.com/o/r"), [2, 5, 7], [1, 1, 0]),
            used(Some("github.com/o/s"), [1, 2, 1], [0, 0, 0]),
            used(None, [0, 0, 0], [2, 0, 0]),
        ])
    );
    // The `gh` lines of the query log add nothing to the totals.
    assert_eq!(
        report["answers"],
        json!({"gh": 3, "cli": 1, "mcp": 1, "total": 5})
    );
    Ok(())
}

/// The UTC day `ago` days before today.
fn day_before_today(ago: u64) -> Result<String, Box<dyn Error>> {
    // Days since 1970-01-01, turned into a date by counting.
    let mut days = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() / 86_400 - ago;
    let mut year = 1970;
    let leap =
        |year: u64| year.is_multiple_of(4) && !year.is_multiple_of(100) || year.is_multiple_of(400);
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let february = 28 + u64::from(leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    Ok(format!("{year:04}-{month:02}-{:02}", days + 1))
}

#[test]
fn lines_of_9_10_and_11_columns_are_all_counted() -> TestResult {
    let state = State::new("columns")?;
    let read = |second: &str, cache: &str| {
        let time = format!("2026-12-19T07:00:{second}Z");
        line(&time, "/w/a", "claude", "-", "pr view", cache)
    };
    let lines = [
        read("00", ""),
        read("01", "mirror"),
        format!("{}\tfield:files", read("02", "pass")),
    ];
    fs::write(state.calls("2026-12-19"), lines.join("\n") + "\n")?;

    let report = state.json("2026-12-19")?;

    assert_eq!(report["calls"]["total"], 3);
    assert_eq!(report["calls"]["cache"]["mirror"], 1);
    assert_eq!(report["calls"]["cache"]["pass"], 1);
    Ok(())
}

/// Reads the mirror did not answer, one for each reason, and a call without one.
fn passed_log() -> String {
    [
        (7, "no-json"),
        (7, "no-store:o/b"),
        (7, "no-store:o/c"),
        (7, "tty"),
        (7, "field:comments"),
        (8, "no-store:o/a"),
        (8, "no-store:o/c"),
        (8, "no-json"),
        (8, ""),
    ]
    .map(|(hour, reason)| {
        let time = format!("{DAY}T{hour:02}:00:00Z");
        let line = line(&time, "/w/a", "claude", "-", "issue view", "pass");
        if reason.is_empty() {
            line
        } else {
            format!("{line}\t{reason}")
        }
    })
    .join("\n")
}

#[test]
fn names_the_reasons_and_the_repositories_without_a_mirror() -> TestResult {
    let state = State::new("reasons")?;
    fs::write(state.calls(DAY), passed_log())?;
    fs::write(state.refreshes(DAY), REFRESH_LOG)?;

    let text = state.text(DAY)?;
    assert!(
        text.contains(
            "mirror refreshes: 3, REST calls 7 (0 free), GraphQL points 6
charged REST requests: issues 0, events 0, comments 0, milestones 0, labels 0, blockers 0; unknown for 3 refreshes
mirror: 0 answers (gh 0, cli 0, mcp 0) for REST calls 7 (0 free), GraphQL points 6
by repository:
  github.com/o/r: 2 refreshes, charged REST requests 5, GraphQL points 6; 0 answers (gh 0, cli 0, mcp 0)
  github.com/o/s: 1 refresh, charged REST requests 2, GraphQL points 0; 0 answers (gh 0, cli 0, mcp 0)
by trigger:
  trigger unknown: 3 refreshes, charged REST requests 7, GraphQL points 6
not from the mirror: 8 calls: no-store 4, no-json 2, field:comments 1, tty 1
without a mirror: o/c 2, o/a 1, o/b 1 (pinax refresh --repo <owner/repo> creates one, pinax refresh --missing those with 5 calls or more)

07:00 UTC"
        ),
        "{text}"
    );
    // Only under the totals of the day.
    assert_eq!(text.matches("not from the mirror").count(), 1, "{text}");
    assert_eq!(text.matches("without a mirror").count(), 1, "{text}");

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["not_mirrored"],
        json!({
            "calls": 8,
            "reasons": [
                {"reason": "no-store", "calls": 4},
                {"reason": "no-json", "calls": 2},
                {"reason": "field:comments", "calls": 1},
                {"reason": "tty", "calls": 1}
            ],
            "without_mirror": [
                {"repo": "o/c", "calls": 2},
                {"repo": "o/a", "calls": 1},
                {"repo": "o/b", "calls": 1}
            ],
            "failed_refresh": []
        })
    );
    Ok(())
}

#[test]
fn counts_each_kind_of_missing_under_its_name() -> TestResult {
    let state = State::new("missing-kinds")?;
    let log = [
        "missing:branch",
        "missing",
        "missing:current",
        "missing:number",
        "missing:current",
    ]
    .map(|reason| {
        let time = format!("{DAY}T07:00:00Z");
        let line = line(&time, "/w/a", "claude", "-", "pr view", "pass");
        format!("{line}\t{reason}")
    })
    .join("\n");
    fs::write(state.calls(DAY), log)?;

    let text = state.text(DAY)?;
    assert!(
        text.contains(
            "not from the mirror: 5 calls: missing:current 2, missing 1, missing:branch 1, missing:number 1"
        ),
        "{text}"
    );
    assert_eq!(
        state.json(DAY)?["not_mirrored"]["reasons"],
        json!([
            {"reason": "missing:current", "calls": 2},
            {"reason": "missing", "calls": 1},
            {"reason": "missing:branch", "calls": 1},
            {"reason": "missing:number", "calls": 1}
        ])
    );
    Ok(())
}

/// The plain `refresh` is what an older pinax logged.
#[test]
fn names_the_repositories_whose_refresh_failed() -> TestResult {
    let state = State::new("failed-refresh")?;
    let log = [
        "refresh:o/b",
        "refresh:o/c",
        "refresh",
        "refresh:o/c",
        "refresh:o/a",
        "no-store:o/d",
    ]
    .map(|reason| {
        let time = format!("{DAY}T07:00:00Z");
        let line = line(&time, "/w/a", "claude", "-", "issue view", "pass");
        format!("{line}\t{reason}")
    })
    .join("\n");
    fs::write(state.calls(DAY), log)?;

    let text = state.text(DAY)?;
    assert!(
        text.contains(
            "\nnot from the mirror: 6 calls: refresh 5, no-store 1
failed refresh: o/c 2, o/a 1, o/b 1
without a mirror: o/d 1 ("
        ),
        "{text}"
    );
    assert_eq!(text.matches("failed refresh").count(), 1, "{text}");

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["not_mirrored"]["reasons"],
        json!([{"reason": "refresh", "calls": 5}, {"reason": "no-store", "calls": 1}])
    );
    assert_eq!(
        report["not_mirrored"]["failed_refresh"],
        json!([
            {"repo": "o/c", "calls": 2},
            {"repo": "o/a", "calls": 1},
            {"repo": "o/b", "calls": 1}
        ])
    );
    Ok(())
}

#[test]
fn reasons_without_a_missing_mirror_print_one_line() -> TestResult {
    let state = State::new("one-reason")?;
    let read = line(
        "2026-12-19T07:00:00Z",
        "/w/a",
        "claude",
        "-",
        "pr view",
        "pass",
    );
    fs::write(state.calls(DAY), format!("{read}\ttty\n"))?;

    let text = state.text(DAY)?;
    assert!(
        text.contains("\nnot from the mirror: 1 call: tty 1\n\n07:00 UTC"),
        "{text}"
    );
    assert!(!text.contains("without a mirror"), "{text}");
    assert!(!text.contains("failed refresh"), "{text}");
    Ok(())
}

/// The call tells the mirror's reasons and the cache's apart.
#[test]
fn counts_the_reasons_of_gh_api_reads_apart_from_those_of_the_mirror() -> TestResult {
    let state = State::new("not-cached")?;
    let log = [
        ("api repos/o/r/issues", "status:404"),
        ("api repos/o/r/issues/1/comments", "flag:--paginate"),
        ("api repos/o/r/pulls", "flag:--paginate"),
        ("api", "route"),
        ("issue view", "tty"),
        // An older pinax gave an `api` line no reason.
        ("api repos/o/r", ""),
    ]
    .map(|(call, reason)| {
        let time = format!("{DAY}T07:00:00Z");
        let line = line(&time, "/w/a", "claude", "GET", call, "pass");
        if reason.is_empty() {
            line
        } else {
            format!("{line}\t{reason}")
        }
    })
    .join("\n");
    fs::write(state.calls(DAY), log)?;

    let text = state.text(DAY)?;
    assert!(
        text.contains(
            "\nnot from the mirror: 1 call: tty 1
not from the cache: 4 calls: flag:--paginate 2, route 1, status:404 1

07:00 UTC"
        ),
        "{text}"
    );
    assert_eq!(text.matches("not from the cache").count(), 1, "{text}");

    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["not_cached"],
        json!({
            "calls": 4,
            "reasons": [
                {"reason": "flag:--paginate", "calls": 2},
                {"reason": "route", "calls": 1},
                {"reason": "status:404", "calls": 1}
            ]
        })
    );
    assert_eq!(report["not_mirrored"]["calls"], 1);
    assert_eq!(
        report["not_mirrored"]["reasons"],
        json!([{"reason": "tty", "calls": 1}])
    );
    Ok(())
}

#[test]
fn a_log_without_reasons_has_empty_lists() -> TestResult {
    let state = State::new("no-reasons")?;
    fs::write(state.calls(DAY), call_log())?;

    assert_eq!(state.text(DAY)?, EXPECTED);
    let report = state.json(DAY)?;
    let schema: Value = serde_json::from_str(SCHEMA)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["not_mirrored"],
        json!({"calls": 0, "reasons": [], "without_mirror": [], "failed_refresh": []})
    );
    assert_eq!(report["not_cached"], json!({"calls": 0, "reasons": []}));
    Ok(())
}

#[test]
fn removes_log_files_older_than_14_days_and_keeps_the_others() -> TestResult {
    let state = State::new("prune")?;
    for ago in [20, 15, 14, 3] {
        let day = day_before_today(ago)?;
        fs::write(state.calls(&day), "")?;
        fs::write(state.refreshes(&day), "")?;
        fs::write(state.queries(&day), "")?;
    }
    state.text(&day_before_today(3)?)?;
    for (ago, kept) in [(20, false), (15, false), (14, true), (3, true)] {
        let day = day_before_today(ago)?;
        assert_eq!(state.calls(&day).exists(), kept, "calls {ago}");
        assert_eq!(state.refreshes(&day).exists(), kept, "refreshes {ago}");
        assert_eq!(state.queries(&day).exists(), kept, "queries {ago}");
    }
    Ok(())
}

#[test]
fn writes_not_marked_stale_are_counted_by_repository_and_reason() -> TestResult {
    let state = State::new("not-marked")?;
    fs::write(state.calls(DAY), call_log())?;
    let old = "github.com/o/r: the store has schema version 10; update pinax";
    let errors: String = [
        (DAY, "github.com/o/s: database is locked"),
        (DAY, old),
        (DAY, "no repository for a gh call"),
        (DAY, old),
        ("2026-12-18", old),
    ]
    .map(|(day, message)| format!("{day}T23:59:59Z\tnot marked stale: {message}\n"))
    .concat();
    fs::write(state.errors(), errors + "a broken line\n")?;

    let text = state.text(DAY)?;
    assert!(
        text.contains(
            "\nnot marked stale: 4 writes
     2  github.com/o/r: the store has schema version 10; update pinax
     1  no repository for a gh call
     1  github.com/o/s: database is locked

07:00 UTC"
        ),
        "{text}"
    );
    assert_eq!(text.matches("not marked stale").count(), 1, "{text}");
    Ok(())
}

#[test]
fn json_has_the_writes_not_marked_stale() -> TestResult {
    let state = State::new("not-marked-json")?;
    let time = format!("{DAY}T07:00:00Z");
    fs::write(
        state.errors(),
        format!(
            "{time}\tnot marked stale: github.com/o/r: locked\n\
             {time}\tnot marked stale: no repository for a gh call\n\
             {time}\tnot marked stale: github.com/o/r: locked\n"
        ),
    )?;
    let schema: Value = serde_json::from_str(SCHEMA)?;

    let report = state.json(DAY)?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(
        report["not_marked"],
        json!({"writes": 3, "groups": [
            {"repo": "github.com/o/r", "reason": "locked", "writes": 2},
            {"repo": null, "reason": "no repository for a gh call", "writes": 1}
        ]})
    );
    // The day has no call, and another day has no write.
    assert!(
        state
            .text(DAY)?
            .contains("no calls logged\nnot marked stale: 3 writes\n")
    );
    let report = state.json("2026-12-18")?;
    validate(&report, &schema, &schema, "$")?;
    assert_eq!(report["not_marked"], json!({"writes": 0, "groups": []}));
    Ok(())
}

#[test]
fn removes_lines_of_errors_log_older_than_14_days_and_keeps_the_others() -> TestResult {
    let state = State::new("prune-errors")?;
    let line = |ago| -> Result<String, Box<dyn Error>> {
        let day = day_before_today(ago)?;
        Ok(format!("{day}T23:59:59Z\tnot marked stale: x{ago}\n"))
    };
    let (old, older) = (line(15)?, line(20)?);
    let kept = [line(13)?, "without a time\n".to_owned(), line(0)?].concat();
    fs::write(state.errors(), format!("{older}{old}{kept}"))?;

    state.text(&day_before_today(0)?)?;
    assert_eq!(fs::read_to_string(state.errors())?, kept);
    // Nothing old any more: the file stays as it is.
    state.text(&day_before_today(0)?)?;
    assert_eq!(fs::read_to_string(state.errors())?, kept);
    Ok(())
}

#[test]
fn without_a_day_the_report_is_of_today() -> TestResult {
    let state = State::new("today")?;
    let before = day_before_today(0)?;
    let out = state.report(&[])?;
    let after = day_before_today(0)?;
    let text = String::from_utf8(out.stdout)?;
    assert!(
        [before, after]
            .iter()
            .any(|day| text == format!("{day} (UTC): no calls logged\n")),
        "{text}"
    );
    Ok(())
}

#[test]
fn rejects_what_is_not_a_day_or_a_flag_with_exit_2() -> TestResult {
    let state = State::new("usage")?;
    for args in [
        &["--day", "19.12.2026"][..],
        &["--day", "2026-02-30"],
        &["--day"],
        &["--week"],
    ] {
        let out = state.report(args)?;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    Ok(())
}
