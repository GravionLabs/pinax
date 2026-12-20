//! `pinax report` on log fixtures; the call log tests are those of
//! `github-quota report`.

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

const SCHEMA: &str = include_str!("../../../schema/report.schema.json");
const DAY: &str = "2026-12-19";

const EXPECTED: &str =
    "2026-12-19 (UTC): 8 calls: REST 3, GraphQL 4, other 1; cache: hit 1, miss 1, pass 1

07:00 UTC: 7 calls: REST 3, GraphQL 4, other 0; cache: hit 1, miss 1, pass 1
  by directory and agent:
     5  /w/a  claude
     2  /w/b  -
  by call:
     3  graphql  pr checks
     2  rest     api repos/o/r/pulls
     1  graphql  api graphql
     1  rest     run watch
  polls (same call, same directory):
     3  pr checks  /w/a  shortest gap 30 s
     2  api repos/o/r/pulls  /w/a  shortest gap 60 s

09:00 UTC: 1 call: REST 0, GraphQL 0, other 1
  by directory and agent:
     1  /w/b  -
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

    fn report(&self, args: &[&str]) -> std::io::Result<Output> {
        Command::new(env!("CARGO_BIN_EXE_pinax"))
            .arg("report")
            .args(args)
            .env("XDG_STATE_HOME", &self.0)
            // Where the mirror keeps its state on Windows.
            .env("LOCALAPPDATA", &self.0)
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

/// The keywords of JSON Schema the report schema uses; any other one fails, so
/// that no part of the schema goes unchecked.
fn validate(value: &Value, schema: &Value, root: &Value, at: &str) -> Result<(), String> {
    let keywords = schema
        .as_object()
        .ok_or_else(|| format!("{at}: no schema"))?;
    for (keyword, rule) in keywords {
        let holds = match keyword.as_str() {
            "$schema" | "$id" | "$defs" | "title" | "description" => true,
            "$ref" => {
                let pointer = rule.as_str().and_then(|name| name.strip_prefix('#'));
                let target = pointer
                    .and_then(|pointer| root.pointer(pointer))
                    .ok_or_else(|| format!("{at}: unknown reference {rule}"))?;
                validate(value, target, root, at)?;
                true
            }
            "type" => match rule.as_str() {
                Some("object") => value.is_object(),
                Some("array") => value.is_array(),
                Some("string") => value.is_string(),
                Some("integer") => value.is_u64() || value.is_i64(),
                _ => return Err(format!("{at}: unknown type {rule}")),
            },
            "minimum" => value.as_i64() >= rule.as_i64(),
            "enum" => rule.as_array().is_some_and(|all| all.contains(value)),
            "required" => rule.as_array().is_some_and(|names| {
                names
                    .iter()
                    .all(|name| name.as_str().is_some_and(|name| value.get(name).is_some()))
            }),
            "additionalProperties" => {
                rule == &Value::Bool(false)
                    && value.as_object().is_none_or(|object| {
                        object
                            .keys()
                            .all(|name| schema["properties"].get(name).is_some())
                    })
            }
            "properties" => {
                for (name, property) in rule.as_object().into_iter().flatten() {
                    if let Some(value) = value.get(name) {
                        validate(value, property, root, &format!("{at}.{name}"))?;
                    }
                }
                true
            }
            "items" => {
                for (index, item) in value.as_array().into_iter().flatten().enumerate() {
                    validate(item, rule, root, &format!("{at}[{index}]"))?;
                }
                true
            }
            _ => return Err(format!("{at}: unknown keyword {keyword}")),
        };
        if !holds {
            return Err(format!("{at}: {value} breaks {keyword} {rule}"));
        }
    }
    Ok(())
}

#[test]
fn lists_hours_callers_calls_and_polls_of_a_day_from_a_fixed_log() -> TestResult {
    let state = State::new("day")?;
    fs::write(state.calls(DAY), call_log())?;
    assert_eq!(state.text(DAY)?, EXPECTED);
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
            "pass 1\n\n",
            "pass 1\nmirror refreshes: 3, REST calls 7, GraphQL points 6\n\n",
            1,
        )
        .replacen(
            "pass 1\n  by directory",
            "pass 1\n  mirror refreshes: 2, REST calls 4, GraphQL points 1\n  by directory",
            1,
        )
        + "
11:00 UTC: 0 calls: REST 0, GraphQL 0, other 0
  mirror refreshes: 1, REST calls 3, GraphQL points 5
";
    assert_eq!(state.text(DAY)?, expected);
    Ok(())
}

#[test]
fn a_day_with_refreshes_only_shows_them() -> TestResult {
    let state = State::new("refreshes")?;
    fs::write(state.refreshes(DAY), REFRESH_LOG)?;
    assert!(state.text(DAY)?.starts_with(
        "2026-12-19 (UTC): no calls logged\nmirror refreshes: 3, REST calls 7, GraphQL points 6\n"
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
               "cache": {"hit": 1, "miss": 1, "pass": 1}})
    );
    assert_eq!(
        report["mirror"],
        json!({"refreshes": 3, "rest_calls": 7, "graphql_points": 6})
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
fn removes_log_files_older_than_14_days_and_keeps_the_others() -> TestResult {
    let state = State::new("prune")?;
    for ago in [20, 15, 14, 3] {
        let day = day_before_today(ago)?;
        fs::write(state.calls(&day), "")?;
        fs::write(state.refreshes(&day), "")?;
    }
    state.text(&day_before_today(3)?)?;
    for (ago, kept) in [(20, false), (15, false), (14, true), (3, true)] {
        let day = day_before_today(ago)?;
        assert_eq!(state.calls(&day).exists(), kept, "calls {ago}");
        assert_eq!(state.refreshes(&day).exists(), kept, "refreshes {ago}");
    }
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
