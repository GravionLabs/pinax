//! `refresh`, `status` and the queries of the binary against a local fake server.

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Output;

use crate::fixture::{FIRST_SYNC, Fixture, TOKEN, check, unordered_milestones, without_first_sync};
use pinax::Mirror;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

trait Cli {
    fn pinax(&self, args: &[&str]) -> std::io::Result<Output>;
    fn origin(&self, url: &str) -> TestResult;
    fn text(&self, args: &[&str]) -> Result<String, Box<dyn Error>>;
    fn json(&self, name: &str, args: &[&str]) -> Result<Value, Box<dyn Error>>;
}

impl Cli for Fixture {
    fn pinax(&self, args: &[&str]) -> std::io::Result<Output> {
        self.command(env!("CARGO_BIN_EXE_pinax"))
            .args(args)
            .output()
    }

    fn origin(&self, url: &str) -> TestResult {
        for args in [&["init", "-q"][..], &["remote", "add", "origin", url]] {
            assert!(self.command("git").args(args).status()?.success());
        }
        Ok(())
    }

    /// The output of a command that has to succeed and may only have said
    /// that it started a first sync.
    fn text(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.pinax(args)?;
        assert_eq!(without_first_sync(&out.stderr), "", "{args:?}");
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        Ok(String::from_utf8(out.stdout)?)
    }

    /// The JSON of a command, checked against the schema `name`.
    fn json(&self, name: &str, args: &[&str]) -> Result<Value, Box<dyn Error>> {
        let text = self.text(&[args, &["--repo", "o/r", "--json"]].concat())?;
        let value: Value = serde_json::from_str(&text)?;
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../schema")
            .join(format!("{name}.schema.json"));
        let schema: Value = serde_json::from_str(&fs::read_to_string(file)?)?;
        check(&value, &schema)?;
        Ok(value)
    }
}

#[test]
fn show_returns_body_links_and_all_comments_of_an_issue() -> TestResult {
    let fixture = Fixture::new()?;

    let shown = fixture.json("show", &["show", "3"])?;
    let result = &shown["result"];
    assert_eq!(result["title"], "[PBI] three");
    assert_eq!(result["level"], "PBI");
    assert_eq!(result["body"], "body 3\nsecond\u{1b}[31m line");
    assert_eq!(result["blocked_by"], json!([{ "repo": "r", "number": 2 }]));
    assert_eq!(result["parent"], json!({ "repo": "r", "number": 1 }));
    assert!(
        fixture
            .text(&["show", "3", "--repo", "o/r"])?
            .contains("\nparent: #1\n")
    );
    let root = fixture.json("show", &["show", "1"])?;
    assert_eq!(root["result"]["parent"], Value::Null);

    let commented = fixture.json("show", &["show", "2"])?;
    let bodies: Vec<_> = commented["result"]["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|comment| comment["body"].clone())
        .collect();
    assert_eq!(bodies, ["comment 11", "comment 12"]);
    Ok(())
}

#[test]
fn each_query_answers_with_json_of_its_schema() -> TestResult {
    let fixture = Fixture::new()?;

    let ready = fixture.json("ready", &["ready"])?;
    assert_eq!(ready["result"][0]["number"], 2);
    assert_eq!(ready["result"].as_array().map(Vec::len), Some(2));

    let blocked = fixture.json("blocked", &["blocked"])?;
    assert_eq!(
        blocked["result"][0]["blockers"],
        json!([{ "issue": "o/r#2", "state": "open" }])
    );

    let tree = fixture.json("tree", &["tree", "1"])?;
    assert_eq!(tree["result"]["sub_issues"][1]["issue"], "o/r#3");

    let milestone = fixture.json("milestone", &["milestone", "M1"])?;
    assert_eq!(milestone["result"]["title"], "M001 first");
    assert_eq!(
        milestone["result"]["issues"].as_array().map(Vec::len),
        Some(3)
    );
    Ok(())
}

#[test]
fn ready_takes_the_label_and_the_milestone_alone_or_together() -> TestResult {
    let fixture = Fixture::new()?;
    let numbers = |args: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
        let answer = fixture.json("ready", &[&["ready"][..], args].concat())?;
        Ok(answer["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|issue| issue["number"].as_u64())
            .collect())
    };

    assert_eq!(numbers(&[])?, [2, 4], "the answer without options");
    assert_eq!(numbers(&["--labeled-ready"])?, [2]);
    assert_eq!(numbers(&["--milestone", "M1"])?, [2]);
    assert_eq!(numbers(&["--milestone", "M2"])?, [4]);
    assert_eq!(numbers(&["--milestone", "M002 second"])?, [4]);
    assert_eq!(
        numbers(&["--labeled-ready", "--milestone", "M2"])?,
        Vec::<u64>::new()
    );
    assert_eq!(numbers(&["--labeled-ready", "--milestone", "M1"])?, [2]);
    Ok(())
}

#[test]
fn ready_blocked_and_milestone_name_assignees_and_leave_them_out_on_request() -> TestResult {
    let fixture = with_blockers(&json!({
        "2": { "assignees": [] },
        "4": { "updatedAt": "2026-12-01T12:00:00Z" },
    }))?;

    let free = fixture.json("ready", &["ready", "--unassigned"])?;
    assert_eq!(numbers(&free), [2]);
    let all = fixture.json("ready", &["ready"])?;
    assert_eq!(numbers(&all), [2, 4]);
    assert_eq!(all["result"][1]["assignees"], json!(["hubot"]));
    assert_eq!(all["result"][1]["updated_at"], "2026-12-01T12:00:00Z");

    let blocked = fixture.json("blocked", &["blocked"])?;
    let issue = &blocked["result"][0]["issue"];
    assert_eq!(issue["assignees"], json!(["hubot"]));
    assert_eq!(issue["updated_at"], "2026-12-01T00:00:00Z");

    let milestone = fixture.json("milestone", &["milestone", "M1"])?;
    let issue = &milestone["result"]["issues"][1];
    assert_eq!(issue["assignees"], json!([]));
    assert_eq!(issue["updated_at"], "2026-12-01T00:00:00Z");
    Ok(())
}

#[test]
fn ready_with_an_unknown_milestone_exits_1() -> TestResult {
    let fixture = Fixture::new()?;
    let out = fixture.pinax(&["ready", "--milestone", "M9", "--repo", "o/r"])?;
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, Vec::<u8>::new());
    assert_eq!(
        without_first_sync(&out.stderr),
        "pinax: no milestone \"M9\"\n"
    );
    Ok(())
}

/// Issue 4 blocks 3, which blocks 1; issue 2 blocks nothing.
fn with_a_chain() -> Result<Fixture, Box<dyn Error>> {
    with_blockers(&json!({
        "1": { "blockedBy": [3] },
        "3": { "blockedBy": [4] },
    }))
}

fn with_blockers(changed: &Value) -> Result<Fixture, Box<dyn Error>> {
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("changed.json"), changed.to_string())?;
    Ok(fixture)
}

/// The number and `unblocks` of each issue of an answer.
fn unblocks(answer: &Value) -> Vec<(u64, Option<u64>)> {
    answer["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| Some((issue["number"].as_u64()?, issue["unblocks"].as_u64())))
        .collect()
}

#[test]
fn ready_sorted_by_unblocks_lists_first_what_most_issues_wait_for() -> TestResult {
    let fixture = with_a_chain()?;

    let sorted = fixture.json("ready", &["ready", "--sort", "unblocks"])?;
    assert_eq!(unblocks(&sorted), [(4, Some(2)), (2, Some(0))]);
    let text = fixture.text(&["ready", "--sort", "unblocks", "--repo", "o/r"])?;
    assert_eq!(
        text,
        "#4  open  [PBI] four  (unblocks 2)\n#2  open  [PBI] two\n    closed by: #10, #11 (draft)\n"
    );

    for args in [&["ready"][..], &["ready", "--sort", "number"]] {
        assert_eq!(
            unblocks(&fixture.json("ready", args)?),
            [(2, None), (4, None)],
            "{args:?}"
        );
        assert_eq!(
            fixture.text(&[args, &["--repo", "o/r"]].concat())?,
            "#2  open  [PBI] two\n    closed by: #10, #11 (draft)\n#4  open  [PBI] four\n",
            "{args:?}"
        );
    }
    Ok(())
}

#[test]
fn unblocks_counts_each_open_issue_once_and_ends_at_a_cycle() -> TestResult {
    for (changed, expected, case) in [
        (
            json!({ "1": { "blockedBy": [3, 4] }, "3": { "blockedBy": [4] } }),
            2,
            "two paths",
        ),
        (
            json!({ "3": { "blockedBy": [4] }, "5": { "blockedBy": [4] },
                    "1": { "blockedBy": [5] } }),
            1,
            "a closed issue neither counts nor leads on",
        ),
        (
            json!({ "1": { "blockedBy": [3, 4] }, "3": { "blockedBy": [1] } }),
            2,
            "a cycle",
        ),
    ] {
        let fixture = with_blockers(&changed)?;
        let sorted = fixture.json("ready", &["ready", "--sort", "unblocks"])?;
        assert_eq!(
            unblocks(&sorted),
            [(4, Some(expected)), (2, Some(0))],
            "{case}"
        );
    }
    Ok(())
}

#[test]
fn ready_sorted_by_unblocks_takes_the_label_milestone_and_owner() -> TestResult {
    let fixture = with_a_chain()?;
    let sorted = |args: &[&str]| {
        let args = [&["ready", "--sort", "unblocks"][..], args].concat();
        Ok::<_, Box<dyn Error>>(unblocks(&fixture.json("ready", &args)?))
    };

    assert_eq!(sorted(&["--labeled-ready"])?, [(2, Some(0))]);
    assert_eq!(
        sorted(&["--milestone", "M2"])?,
        [(4, Some(2))],
        "those that wait are of another milestone"
    );

    fixture.text(&["refresh", "--repo", "o/r2"])?;
    let args = ["ready", "--owner", "o", "--sort", "unblocks"];
    let across = owner_json(&fixture, "ready", &args)?;
    // The issues of `r2` wait for those of `r`, which does not count for `r2`.
    let expected: Vec<(String, u64)> = [("o/r", 4), ("o/r", 2), ("o/r2", 2), ("o/r2", 4)]
        .map(|(repo, number)| (repo.to_owned(), number))
        .into();
    assert_eq!(pairs(&across), expected);
    assert_eq!(
        unblocks(&across),
        [(4, Some(2)), (2, Some(0)), (2, Some(0)), (4, Some(0))]
    );
    let text = fixture.text(&args)?;
    assert!(
        text.starts_with("o/r#4  open  [PBI] four  (unblocks 2)\no/r#2  open  [PBI] two\n"),
        "{text}"
    );
    Ok(())
}

#[test]
fn ready_with_an_unknown_order_exits_2() -> TestResult {
    let fixture = Fixture::new()?;
    let out = fixture.pinax(&["ready", "--sort", "size", "--repo", "o/r"])?;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, Vec::<u8>::new());
    Ok(())
}

#[test]
fn refresh_and_status_report_the_store_and_the_cost() -> TestResult {
    let fixture = Fixture::new()?;

    let new = fixture.json("status", &["status"])?;
    assert_eq!(new["last_refresh"], Value::Null);
    assert_eq!(new["last_cost"], Value::Null);
    assert_eq!(fixture.requests().len(), 0, "status asks nothing");

    let first = fixture.json("refresh", &["refresh"])?;
    assert_eq!(first["outcome"], "full");
    assert_eq!(first["rest_calls"], 4);
    // The issues and the pull requests, one query each.
    assert_eq!(first["graphql_points"], 2);

    let status = fixture.json("status", &["status"])?;
    assert_eq!(status["repository"], "github.com/o/r");
    assert!(
        status["store"]
            .as_str()
            .is_some_and(|path| PathBuf::from(path).is_file())
    );
    assert!(status["age_seconds"].as_u64().is_some_and(|age| age < 60));
    assert!(status["last_full_resync"].is_string());
    assert_eq!(status["last_cost"]["rest_calls"], 4);
    assert_eq!(status["last_cost"]["graphql_points"], 2);

    // Forced although the copy is new.
    assert_eq!(
        fixture.json("refresh", &["refresh"])?["outcome"],
        "incremental"
    );
    assert_eq!(
        fixture.json("refresh", &["refresh", "--full"])?["outcome"],
        "full"
    );
    Ok(())
}

#[test]
fn status_shows_what_github_left_of_each_quota_at_the_last_refresh() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    let status = || fixture.text(&["status", "--repo", "o/r"]);
    assert!(!status()?.contains("quota left"), "no count stated");
    // Newer than every line of this run.
    let log = fixture.root.join("pinax/refresh/2999-01-01.tsv");
    let line = "2999-01-01T00:00:00Z\tgithub.com/o/r\t4\t1\t4\t-\tlogin\t5000\t345\t4655\t\
                2999-01-01T01:00:00Z\t5000\t64\t4936\t2999-01-01T01:00:00Z\n";
    fs::write(&log, line)?;

    let text = status()?;
    let left = "quota left: core 4655 of 5000, graphql 4936 of 5000 at 2999-01-01T00:00:00Z";
    assert!(text.contains(left), "{text}");

    let json = fixture.json("status", &["status"])?;
    assert_eq!(
        json["last_cost"]["core"],
        serde_json::json!({"limit": 5000, "used": 345, "remaining": 4655,
                           "reset": "2999-01-01T01:00:00Z"})
    );

    // A refresh without a GraphQL answer states `core` alone.
    let line = "2999-01-01T00:00:00Z\tgithub.com/o/r\t4\t0\t4\t-\tlogin\t5000\t346\t4654\t\
                2999-01-01T01:00:00Z\t\t\t\t\n";
    fs::write(&log, line)?;
    let text = status()?;
    let left = "quota left: core 4654 of 5000 at 2999-01-01T00:00:00Z";
    assert!(text.contains(left), "{text}");
    Ok(())
}

#[test]
fn status_says_that_a_full_resync_is_deferred_7_days_after_the_last_one() -> TestResult {
    let fixture = Fixture::new()?;
    let status = || fixture.text(&["status", "--repo", "o/r"]);
    let deferred = "full resync: deferred";
    assert!(!status()?.contains(deferred), "never refreshed");
    fixture.text(&["refresh", "--repo", "o/r"])?;
    assert!(!status()?.contains(deferred), "just read in full");

    // As after incremental refreshes since a full resync long ago.
    let mut mirror = Mirror::open_in(&fixture.root.join("pinax"), "github.com", "o", "r")?;
    let mut state = mirror.sync_state()?;
    state.last_full_resync = Some("2026-11-01T00:00:00Z".to_owned());
    mirror.write_sync_state(&state)?;

    let text = status()?;
    assert!(text.contains(deferred), "{text}");
    assert!(text.contains("until 9 days after the last one"), "{text}");
    Ok(())
}

#[test]
fn status_names_a_missing_project_scope_once() -> TestResult {
    let fixture = Fixture::new()?;
    let status = || fixture.text(&["status", "--repo", "o/r"]);
    let refresh = || fixture.text(&["refresh", "--full", "--repo", "o/r"]);
    let scope = fixture.root.join("no-project-scope");
    refresh()?;
    assert!(!status()?.contains("read:project"), "the scope is there");

    fs::write(&scope, "")?;
    refresh()?;
    // The JSON has the flag but does not count as said.
    let json = fixture.json("status", &["status"])?;
    assert_eq!(json["project_scope_missing"], true);
    let first = status()?;
    assert_eq!(
        first
            .lines()
            .filter(|line| line.contains("lacks the scope read:project"))
            .count(),
        1,
        "{first}"
    );
    assert!(!status()?.contains("read:project"), "said before");
    refresh()?;
    assert!(!status()?.contains("read:project"), "still missing");

    fs::remove_file(&scope)?;
    refresh()?;
    assert!(!status()?.contains("read:project"), "the scope is back");
    let json = fixture.json("status", &["status"])?;
    assert_eq!(json["project_scope_missing"], false);
    Ok(())
}

#[test]
fn status_does_not_name_the_project_scope_with_the_project_status_off() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("no-project-scope"), "")?;
    fixture.text(&["refresh", "--repo", "o/r"])?;

    // The switch counts at once, not only after the next refresh.
    fixture.text(&["config", "set", "project-status", "false"])?;
    let status = || fixture.text(&["status", "--repo", "o/r"]);
    assert!(!status()?.contains("read:project"));
    fixture.text(&["refresh", "--full", "--repo", "o/r"])?;
    assert!(!status()?.contains("read:project"));
    Ok(())
}

#[test]
fn config_takes_true_or_false_for_the_project_status() -> TestResult {
    let fixture = Fixture::new()?;
    let set = |value: &str| -> Result<Value, Box<dyn Error>> {
        let text = fixture.text(&["config", "set", "project-status", value, "--json"])?;
        let schema = include_str!("../../../../schema/config.schema.json");
        let answer: Value = serde_json::from_str(&text)?;
        check(&answer, &serde_json::from_str(schema)?)?;
        Ok(answer["settings"][0].clone())
    };

    for value in [true, false] {
        assert_eq!(
            set(&value.to_string())?,
            json!({ "key": "project-status", "value": value })
        );
    }
    fixture.text(&["config", "set", "max-age", "60"])?;
    for value in ["off", "0", ""] {
        let out = fixture.pinax(&["config", "set", "project-status", value])?;
        assert_eq!(out.status.code(), Some(1), "{value:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("invalid value for project-status: expected true or false"),
            "{value:?}"
        );
    }
    assert_eq!(
        fixture.text(&["config", "list"])?,
        "max-age = 60\nproject-status = false\n"
    );
    Ok(())
}

#[test]
fn config_takes_a_whole_number_of_mib_for_the_cache_size() -> TestResult {
    let fixture = Fixture::new()?;
    let config = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
        let text = fixture.text(&[&["config"], args, &["--json"]].concat())?;
        let answer: Value = serde_json::from_str(&text)?;
        let schema = include_str!("../../../../schema/config.schema.json");
        check(&answer, &serde_json::from_str(schema)?)?;
        Ok(answer["settings"].clone())
    };
    let set = json!([{ "key": "cache-size", "value": 1 }]);

    assert_eq!(config(&["set", "cache-size", "1"])?, set);
    assert_eq!(config(&["get", "cache-size"])?, set);
    assert_eq!(config(&["list"])?, set);
    for value in ["0", "1.5", "big", ""] {
        let out = fixture.pinax(&["config", "set", "cache-size", value])?;
        assert_eq!(out.status.code(), Some(1), "{value:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("invalid value for cache-size: expected a whole number of MiB from 1 up"),
            "{value:?}"
        );
    }
    assert_eq!(fixture.text(&["config", "list"])?, "cache-size = 1\n");
    assert_eq!(
        config(&["unset", "cache-size"])?,
        json!([{ "key": "cache-size", "value": null }])
    );
    assert_eq!(fixture.text(&["config", "list"])?, "");
    Ok(())
}

#[test]
fn ready_lists_the_kinds_of_the_settings() -> TestResult {
    let fixture = Fixture::new()?;
    // 2 is a PBI below the Feature 1, 3 is blocked by 2.
    fs::write(
        fixture.root.join("changed.json"),
        r#"{ "3": { "title": "[Task] three" }, "4": { "title": "four", "labels": ["Task"] } }"#,
    )?;
    let ready = || Ok::<_, Box<dyn Error>>(numbers(&fixture.json("ready", &["ready"])?));
    assert_eq!(ready()?, [2], "without settings");

    fixture.text(&["config", "set", "ready-kinds", "task"])?;
    assert_eq!(ready()?, [4]);
    fixture.text(&["config", "set", "ready-kinds", "PBI,task"])?;
    assert_eq!(ready()?, [2, 4]);
    fixture.text(&["config", "set", "ready-kinds", "feature"])?;
    assert_eq!(
        ready()?,
        [1],
        "a kind the user names has no rule for parents"
    );

    fixture.text(&["config", "set", "ready-kinds", ""])?;
    assert_eq!(ready()?, [2, 4], "1 has open sub-issues");
    fixture.text(&["config", "set", "hold-labels", "task"])?;
    assert_eq!(ready()?, [2], "a hold label counts for every kind");
    Ok(())
}

#[test]
fn ready_leaves_out_the_hold_labels_of_the_settings() -> TestResult {
    let fixture = Fixture::new()?;
    let labels = |two: &str, four: &str| {
        let changed = json!({ "2": { "labels": [two] }, "4": { "labels": [four] } });
        fs::write(fixture.root.join("changed.json"), changed.to_string())
    };
    let ready = || -> Result<Vec<u64>, Box<dyn Error>> {
        fixture.text(&["refresh", "--full", "--repo", "o/r"])?;
        Ok(numbers(&fixture.json("ready", &["ready"])?))
    };
    labels("Interactive", "blocked:legal")?;
    assert_eq!(ready()?, [4], "without settings");

    fixture.text(&["config", "set", "hold-labels", "wip,blocked:*"])?;
    assert_eq!(ready()?, [2]);
    labels("WIP", "blocked")?;
    assert_eq!(ready()?, [4]);
    fixture.text(&["config", "set", "hold-labels", ""])?;
    assert_eq!(ready()?, [2, 4]);
    Ok(())
}

#[test]
fn ready_over_an_owner_follows_the_settings() -> TestResult {
    let fixture = two_repositories()?;
    fixture.text(&["config", "set", "ready-kinds", "feature"])?;
    let ready = owner_json(&fixture, "ready", &["ready", "--owner", "o"])?;
    let features = [("o/r".to_owned(), 1), ("o/r2".to_owned(), 1)];
    assert_eq!(pairs(&ready), features);

    fixture.text(&["config", "set", "hold-labels", "ready"])?;
    let ready = owner_json(&fixture, "ready", &["ready", "--owner", "o"])?;
    assert_eq!(pairs(&ready), []);
    Ok(())
}

#[test]
fn config_keeps_the_rest_of_the_file_around_the_lists_of_ready() -> TestResult {
    let fixture = Fixture::new()?;
    let file = fixture.root.join("pinax/config.toml");
    let kept = "# mine\nmax-age = 60 # short\n\n[accounts]\n\"github.com/o\" = \"jdoe\" # work\n";
    fs::create_dir_all(fixture.root.join("pinax"))?;
    fs::write(&file, kept)?;
    let config = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
        let text = fixture.text(&[&["config"], args, &["--json"]].concat())?;
        let answer: Value = serde_json::from_str(&text)?;
        let schema = include_str!("../../../../schema/config.schema.json");
        check(&answer, &serde_json::from_str(schema)?)?;
        Ok(answer["settings"].clone())
    };

    assert_eq!(
        config(&["set", "ready-kinds", "bug,task"])?,
        json!([{ "key": "ready-kinds", "value": ["bug", "task"] }])
    );
    config(&["set", "hold-labels", ""])?;
    let text = fs::read_to_string(&file)?;
    for line in kept
        .lines()
        .chain(["ready-kinds = [\"bug\", \"task\"]", "hold-labels = []"])
    {
        assert!(text.lines().any(|kept| kept == line), "{line}: {text}");
    }

    assert_eq!(
        config(&["list"])?,
        json!([
            { "key": "max-age", "value": 60 },
            { "key": "ready-kinds", "value": ["bug", "task"] },
            { "key": "hold-labels", "value": [] },
            { "key": "accounts.github.com/o", "value": "jdoe" },
        ])
    );
    assert_eq!(
        config(&["get", "hold-labels"])?,
        json!([{ "key": "hold-labels", "value": [] }])
    );
    assert_eq!(
        fixture.text(&["config", "get", "ready-kinds"])?,
        "bug,task\n"
    );

    for key in ["ready-kinds", "hold-labels"] {
        assert_eq!(
            config(&["unset", key])?,
            json!([{ "key": key, "value": null }])
        );
    }
    assert_eq!(fs::read_to_string(&file)?, kept);
    Ok(())
}

#[test]
fn a_list_of_ready_of_the_wrong_type_exits_1_and_names_the_key() -> TestResult {
    let fixture = two_repositories()?;
    fs::create_dir_all(fixture.root.join("pinax"))?;
    for key in ["ready-kinds", "hold-labels"] {
        fs::write(
            fixture.root.join("pinax/config.toml"),
            format!("{key} = 5\n"),
        )?;
        for args in [
            &["ready", "--repo", "o/r"][..],
            &["ready", "--owner", "o"],
            &["config", "get", key],
            &["config", "list"],
        ] {
            let out = fixture.pinax(args)?;
            assert_eq!(out.status.code(), Some(1), "{args:?}");
            assert!(out.stdout.is_empty(), "{args:?}");
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(said.contains(key), "{args:?}: {said}");
        }
        // The other queries do not need it.
        fixture.text(&["blocked", "--repo", "o/r"])?;
    }
    Ok(())
}

#[test]
fn a_query_refreshes_only_a_copy_older_than_max_age() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.json("ready", &["ready"])?;
    let first = fixture.requests().len();

    fixture.json("ready", &["ready"])?;
    assert_eq!(fixture.requests().len(), first);

    fixture.json("ready", &["ready", "--max-age", "0"])?;
    assert!(fixture.requests().len() > first);
    assert_eq!(fixture.writes(), Vec::<String>::new());
    Ok(())
}

#[test]
fn without_json_a_short_table_without_control_characters() -> TestResult {
    let fixture = Fixture::new()?;

    assert_eq!(
        fixture.text(&["ready", "--repo", "o/r"])?,
        "#2  open  [PBI] two\n    closed by: #10, #11 (draft)\n#4  open  [PBI] four\n"
    );
    assert_eq!(
        fixture.text(&["blocked", "--repo", "o/r"])?,
        "#3  [PBI] three  <- #2 (open)\n"
    );
    assert_eq!(
        fixture.text(&["tree", "1", "--repo", "o/r"])?,
        "#1  open  [Feature] one\n  #2  open  [PBI] two\n  #3  open  [PBI] three\n"
    );
    let shown = fixture.text(&["show", "2", "--repo", "o/r"])?;
    assert!(shown.starts_with("#2  [PBI] two\nstate: open\n"), "{shown}");
    assert!(shown.contains("second [31m line\n"), "{shown}");
    assert!(shown.ends_with("comment 12\n"), "{shown}");
    Ok(())
}

#[test]
fn the_repository_is_taken_from_origin() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.origin("git@github.com:o/r.git")?;

    let status: Value = serde_json::from_str(&fixture.text(&["status", "--json"])?)?;

    assert_eq!(status["repository"], "github.com/o/r");
    Ok(())
}

#[test]
fn without_a_repository_a_command_exits_2() -> TestResult {
    let fixture = Fixture::new()?;
    for args in [&["ready"][..], &["show", "1"], &["refresh"], &["status"]] {
        let out = fixture.pinax(args)?;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--repo"),
            "{args:?}"
        );
    }
    assert_eq!(fixture.requests().len(), 0);
    Ok(())
}

#[test]
fn what_the_store_does_not_have_exits_1() -> TestResult {
    let fixture = Fixture::new()?;
    for (args, message) in [
        (&["show", "99"][..], "pinax: no issue #99\n"),
        (&["tree", "99"], "pinax: no issue #99\n"),
        (&["pr", "99"], "pinax: no pull request #99\n"),
        (
            &["pr", "2"],
            "pinax: #2 is an issue, not a pull request: see `pinax show 2`\n",
        ),
        (&["milestone", "M9"], "pinax: no milestone \"M9\"\n"),
    ] {
        let out = fixture.pinax(&[args, &["--repo", "o/r", "--json"]].concat())?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(without_first_sync(&out.stderr), message);
    }
    Ok(())
}

#[test]
fn a_refused_refresh_exits_1_without_the_token() -> TestResult {
    let fixture = Fixture::new()?;
    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["ready", "--repo", "o/r"])
        .env("GH_TOKEN", "wrong-token")
        .output()?;

    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, Vec::<u8>::new());
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains("401"), "{message}");
    assert!(!message.contains("wrong-token"), "{message}");
    Ok(())
}

#[test]
fn status_shows_why_the_last_refresh_failed_until_one_succeeds() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    let json = fixture.json("status", &["status"])?;
    assert_eq!(json["last_failure_at"], Value::Null);
    assert_eq!(json["last_failure_reason"], Value::Null);
    assert!(
        !fixture
            .text(&["status", "--repo", "o/r"])?
            .contains("failed")
    );

    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["refresh", "--repo", "o/r"])
        .env("GH_TOKEN", "wrong-token")
        .output()?;
    assert_eq!(out.status.code(), Some(1));

    let json = fixture.json("status", &["status"])?;
    let at = json["last_failure_at"].as_str().ok_or("no time")?;
    let reason = json["last_failure_reason"].as_str().ok_or("no reason")?;
    assert!(reason.contains("401"), "{reason}");
    assert!(
        !reason.contains("wrong-token") && !reason.contains('?'),
        "{reason}"
    );
    let text = fixture.text(&["status", "--repo", "o/r"])?;
    let line = format!("last failed refresh: {at}: {reason}");
    assert!(text.lines().any(|found| found == line), "{text}");

    fixture.text(&["refresh", "--repo", "o/r"])?;
    let json = fixture.json("status", &["status"])?;
    assert_eq!(json["last_failure_at"], Value::Null);
    assert_eq!(json["last_failure_reason"], Value::Null);
    Ok(())
}

/// Runs a query on `o/r` that has to refresh first.
fn aged(fixture: &Fixture, args: &[&str]) -> std::io::Result<Output> {
    fixture.pinax(&[args, &["--repo", "o/r", "--max-age", "0"]].concat())
}

/// From now on GitHub refuses every connection.
fn disconnect(fixture: &Fixture) -> std::io::Result<()> {
    fs::write(fixture.root.join("unreachable"), "")
}

/// What the reason of a refused connection names on every system.
const NOWHERE: &str = "http://127.0.0.1:";

/// The JSON of an answer from the copy, checked against the schema `name`. It
/// is marked, and stderr has one line with the time of the copy and `reason`.
fn stale_json(out: &Output, name: &str, reason: &str) -> Result<Value, Box<dyn Error>> {
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{name}: {said}");
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema")
        .join(format!("{name}.schema.json"));
    check(&answer, &serde_json::from_str(&fs::read_to_string(file)?)?)?;
    assert_eq!(answer["stale"], true, "{name}");
    let as_of = answer["as_of"].as_str().ok_or("no as_of")?;
    let start = format!("pinax: answered from the copy of {as_of} (");
    assert!(said.starts_with(&start), "{name}: {said}");
    assert!(said.contains(" s old): "), "{name}: {said}");
    assert!(said.contains(reason), "{name}: {said}");
    assert_eq!(said.lines().count(), 1, "{name}: {said}");
    assert!(!said.contains(TOKEN), "{name}: {said}");
    assert!(!said.contains('\u{1b}'), "{name}: {said}");
    Ok(answer)
}

#[test]
fn during_an_outage_ready_answers_from_the_copy_and_says_so() -> TestResult {
    for (failure, reason) in [
        (None, NOWHERE),
        (Some("502"), "answered 502"),
        (Some("403 x-ratelimit-remaining: 0"), "rate limit"),
        (Some("403 retry-after: 60"), "rate limit"),
        (Some("429"), "answered 429"),
        (Some("RATE_LIMITED"), "API quota is spent"),
    ] {
        let fixture = Fixture::new()?;
        let fresh = fixture.json("ready", &["ready"])?;
        assert_eq!(fresh.get("stale"), None, "a fresh answer");
        let table = fixture.text(&["ready", "--repo", "o/r"])?;
        // Something to read with GraphQL.
        fs::write(fixture.root.join("edits.json"), r#"{ "2": "new" }"#)?;
        match failure {
            Some(failure) => {
                fs::write(fixture.root.join("broken"), format!("r {failure}\n"))?;
            }
            None => disconnect(&fixture)?,
        }

        let out = aged(&fixture, &["ready", "--json"])?;
        let answer = stale_json(&out, "ready", reason)?;
        assert_eq!(answer["result"], fresh["result"], "{failure:?}");
        assert_eq!(answer["as_of"], fresh["as_of"], "{failure:?}");

        let out = aged(&fixture, &["ready"])?;
        assert_eq!(out.status.code(), Some(0), "{failure:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), table, "{failure:?}");
    }
    Ok(())
}

#[test]
fn during_an_outage_every_query_answers_with_json_of_its_schema() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    disconnect(&fixture)?;
    for (name, args) in [
        ("list", &["list"][..]),
        ("ready", &["ready"]),
        ("blocked", &["blocked"]),
        ("show", &["show", "2"]),
        ("tree", &["tree", "1"]),
        ("milestone", &["milestone", "M1"]),
        ("milestones", &["milestone"]),
        ("search", &["search", "comment"]),
        ("prs", &["prs"]),
        ("pr", &["pr", "10"]),
    ] {
        let out = aged(&fixture, &[args, &["--json"]].concat())?;
        stale_json(&out, name, NOWHERE)?;
    }

    let graph = aged(&fixture, &["graph"])?;
    assert_eq!(graph.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&graph.stdout).starts_with("flowchart LR\n"));
    assert!(String::from_utf8_lossy(&graph.stderr).contains("answered from the copy of "));

    // A refresh that was asked for still fails.
    let refresh = fixture.pinax(&["refresh", "--repo", "o/r"])?;
    assert_eq!(refresh.status.code(), Some(1));
    assert_eq!(refresh.stdout, Vec::<u8>::new());
    Ok(())
}

#[test]
fn a_refusal_or_a_missing_copy_is_an_error_and_no_answer_from_the_copy() -> TestResult {
    let fixture = Fixture::new()?;
    let fails = |out: &Output, reason: &str| {
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{reason}: {said}");
        assert!(out.stdout.is_empty(), "{reason}");
        assert!(said.contains(reason), "{reason}: {said}");
        assert!(!said.contains("from the copy"), "{reason}: {said}");
    };
    disconnect(&fixture)?;
    // The first query makes the store and leaves it without a refresh.
    for _ in 0..2 {
        fails(&aged(&fixture, &["ready"])?, NOWHERE);
    }
    fs::remove_file(fixture.root.join("unreachable"))?;

    fixture.text(&["refresh", "--repo", "o/r"])?;
    for status in ["401", "403", "404"] {
        fs::write(fixture.root.join("broken"), format!("r {status}\n"))?;
        fails(&aged(&fixture, &["ready"])?, status);
    }
    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["ready", "--repo", "o/r", "--max-age", "0"])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        // No `gh` that could know a token of this machine.
        .env("PATH", &fixture.root)
        .output()?;
    fails(&out, "no token for github.com");
    Ok(())
}

#[test]
fn during_the_pause_after_an_outage_only_a_forced_refresh_asks_github() -> TestResult {
    for (failure, reason) in [(None, NOWHERE), (Some("r 502\n"), "answered 502")] {
        let fixture = Fixture::new()?;
        fixture.text(&["refresh", "--repo", "o/r"])?;
        match failure {
            Some(failure) => fs::write(fixture.root.join("broken"), failure)?,
            None => disconnect(&fixture)?,
        }
        stale_json(&aged(&fixture, &["ready", "--json"])?, "ready", reason)?;
        // GitHub would answer again.
        fs::remove_file(fixture.root.join(match failure {
            Some(_) => "broken",
            None => "unreachable",
        }))?;
        let requests = fixture.requests();

        let out = aged(&fixture, &["ready", "--json"])?;
        stale_json(&out, "ready", "outage: no attempt before 2")?;
        assert_eq!(fixture.requests(), requests, "{failure:?}");

        fixture.text(&["refresh", "--repo", "o/r"])?;
        assert_ne!(fixture.requests(), requests, "{failure:?}");
        // Its success ended the pause.
        let out = aged(&fixture, &["ready", "--json"])?;
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{failure:?}");
    }
    Ok(())
}

#[test]
fn an_outage_keeps_the_marks_and_the_age_of_the_copy() -> TestResult {
    let fixture = Fixture::new()?;
    let fresh = fixture.json("ready", &["ready"])?;
    let open = || Mirror::open_in(&fixture.root.join("pinax"), "github.com", "o", "r");
    open()?.mark_stale(&[2])?;

    // The copy is young: only its mark asks for the refresh.
    disconnect(&fixture)?;
    let out = fixture.pinax(&["ready", "--repo", "o/r", "--max-age", "3600", "--json"])?;
    let answer = stale_json(&out, "ready", NOWHERE)?;

    assert_eq!(answer["as_of"], fresh["as_of"]);
    assert_eq!(
        open()?.stale()?.numbers.into_iter().collect::<Vec<_>>(),
        [2]
    );
    assert_eq!(
        open()?.status()?.last_refresh.as_deref(),
        fresh["as_of"].as_str()
    );
    Ok(())
}

#[test]
fn wrong_arguments_exit_2() -> TestResult {
    let fixture = Fixture::new()?;
    for args in [
        &["show"][..],
        &["show", "x"],
        &["ready", "--repo", "r"],
        &["ready", "--repo", "../r"],
        &["ready", "--max-age", "-1"],
        &["status", "--max-age", "1"],
        &["milestone", "M1", "--state", "open"],
        &["milestone", "M1", "--owner", "o", "--state", "all"],
        &["milestone", "--state", "merged"],
    ] {
        assert_eq!(fixture.pinax(args)?.status.code(), Some(2), "{args:?}");
    }
    Ok(())
}

#[test]
fn milestone_answers_one_with_its_fields_or_lists_all() -> TestResult {
    let fixture = Fixture::new()?;

    let empty = fixture.json("milestone", &["milestone", "M3"])?;
    assert_eq!(empty["result"]["title"], "M003 empty");
    assert_eq!(empty["result"]["number"], 3);
    assert_eq!(empty["result"]["state"], "open");
    assert_eq!(empty["result"]["issues"], json!([]));
    // Only the issues name it: its fields are unknown.
    let named = fixture.json("milestone", &["milestone", "M2"])?;
    assert_eq!(named["result"]["number"], Value::Null);

    let all = fixture.json("milestones", &["milestone"])?;
    assert_eq!(
        all["result"][1],
        json!({
            "number": 3,
            "title": "M003 empty",
            "description": null,
            "state": "open",
            "due_on": null,
            "html_url": "https://github.com/o/r/milestone/3",
            "open_issues": 0,
            "closed_issues": 0,
        })
    );
    assert_eq!(
        fixture.text(&["milestone", "--repo", "o/r"])?,
        "1  open  M001 first  (open 3, closed 0)\n3  open  M003 empty  (open 0, closed 0)\n"
    );
    assert_eq!(
        fixture.text(&["milestone", "M3", "--repo", "o/r"])?,
        "M003 empty\nnumber: 3\nstate: open\n\
         url: https://github.com/o/r/milestone/3\nopen: 0\nclosed: 0\n"
    );
    Ok(())
}

#[test]
fn the_text_names_an_issue_of_another_repository_with_owner_and_name() -> TestResult {
    let fixture = with_blockers(&json!({
        "1": { "subIssues": [2, "r2#7"] },
        "3": { "blockedBy": [2, "r2#9", "p/x#8"] },
    }))?;
    // The case of `--repo` does not make the own repository another one.
    let text = |args: &[&str]| fixture.text(&[args, &["--repo", "O/R"]].concat());

    let blocked = text(&["blocked"])?;
    for name in [" #2 (open)", " o/r2#9 (", " p/x#8 ("] {
        assert!(blocked.contains(name), "{name}: {blocked}");
    }
    let tree = text(&["tree", "1"])?;
    let names: Vec<&str> = tree
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert_eq!(names, ["#1", "#2", "o/r2#7"], "{tree}");
    let shown = text(&["show", "1"])?;
    let line = |start: &str| shown.lines().find(|line| line.starts_with(start));
    let children = line("sub-issues: ").unwrap_or_default();
    for name in [" #2", "o/r2#7"] {
        assert!(children.contains(name), "{name}: {shown}");
    }
    assert!(!children.contains("r#2"), "{shown}");
    let shown = text(&["show", "3"])?;
    assert!(shown.contains("\nparent: #1\n"), "{shown}");
    for name in ["#2", "o/r2#9", "p/x#8"] {
        let row = shown.lines().find(|line| line.starts_with("blocked by: "));
        assert!(row.unwrap_or_default().contains(name), "{name}: {shown}");
    }
    Ok(())
}

#[test]
fn search_keeps_the_stars_of_the_text_itself() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.root.join("edits.json"),
        json!({ "3": "a **bold** pelican" }).to_string(),
    )?;

    assert_eq!(
        fixture.text(&["search", "pelican", "--repo", "o/r"])?,
        "#3  open  [PBI] three\n    a **bold** pelican\n"
    );
    Ok(())
}

/// The command succeeds, prints nothing and says `sentence` on stderr.
fn assert_says(fixture: &Fixture, args: &[&str], sentence: &str) -> TestResult {
    let out = fixture.pinax(args)?;
    assert_eq!(out.status.code(), Some(0), "{args:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{args:?}");
    let expected = format!("pinax: {sentence}\n");
    assert_eq!(without_first_sync(&out.stderr), expected, "{args:?}");
    Ok(())
}

#[test]
fn a_query_without_a_result_says_so_on_stderr_and_not_with_json() -> TestResult {
    // The only blocked issue is no longer blocked.
    let fixture = with_blockers(&json!({ "3": { "blockedBy": [] } }))?;
    fs::write(fixture.root.join("no-milestones"), "")?;
    // A first sync says so on stderr, too.
    fixture.text(&["refresh", "--repo", "o/r"])?;

    let none_ready = &["ready", "--labeled-ready", "--milestone", "M2"][..];
    for (args, sentence) in [
        (none_ready, "no ready issues"),
        (&["blocked"], "no blocked issues"),
        (&["list", "--label", "nope"], "no issues to list"),
        (&["search", "pelican"], "no issue matches"),
        (&["prs", "--limit", "0"], "no pull requests to list"),
        (&["milestone"], "no milestones"),
        (&["graph"], "no dependencies between open issues"),
    ] {
        assert_says(&fixture, &[args, &["--repo", "o/r"]].concat(), sentence)?;
        // `text` also asserts that nothing is said on stderr.
        if args != ["graph"] {
            let json = fixture.text(&[args, &["--repo", "o/r", "--json"]].concat())?;
            let answer: Value = serde_json::from_str(&json)?;
            assert_eq!(answer["result"], json!([]), "{args:?}");
        }
    }
    Ok(())
}

#[test]
fn a_query_over_an_owner_without_a_result_says_so_on_stderr() -> TestResult {
    let fixture = with_blockers(&json!({ "3": { "blockedBy": [] } }))?;
    fs::write(fixture.root.join("no-milestones"), "")?;
    for repo in ["o/r", "o/r2"] {
        fixture.text(&["refresh", "--repo", repo])?;
    }

    let none_ready = &["ready", "--labeled-ready", "--milestone", "M2"][..];
    for (args, sentence) in [
        (none_ready, "no ready issues"),
        (&["blocked"], "no blocked issues"),
        (&["milestone"], "no milestones"),
        (&["list", "--label", "nope"], "no issues to list"),
        (&["search", "nowhere"], "no issue matches"),
        (&["prs", "--limit", "0"], "no pull requests to list"),
    ] {
        let args = [args, &["--owner", "o"]].concat();
        assert_says(&fixture, &args, sentence)?;
        let answer: Value =
            serde_json::from_str(&fixture.text(&[&args[..], &["--json"]].concat())?)?;
        assert_eq!(answer["result"], json!([]), "{args:?}");
    }

    // A failed repository may hold what is missing: the sentence says so.
    fs::write(fixture.root.join("broken"), "r2 404\n")?;
    let out = fixture.pinax(&["blocked", "--owner", "o", "--max-age", "0"])?;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.starts_with("pinax: o/r2: "), "{said}");
    assert!(
        said.ends_with("\npinax: no blocked issues in the repositories that answered\n"),
        "{said}"
    );
    Ok(())
}

fn numbers(answer: &Value) -> Vec<u64> {
    answer["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| issue["number"].as_u64())
        .collect()
}

#[test]
fn list_takes_the_state_and_the_limit_alone_or_together() -> TestResult {
    let fixture = Fixture::new()?;
    let listed = |args: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
        let answer = fixture.json("list", &[&["list"][..], args].concat())?;
        Ok(numbers(&answer))
    };

    assert_eq!(listed(&[])?, [4, 3, 2, 1], "open without a limit");
    assert_eq!(listed(&["--state", "open"])?, [4, 3, 2, 1]);
    assert_eq!(listed(&["--state", "closed"])?, [5]);
    assert_eq!(listed(&["--state", "all"])?, [4, 3, 2, 1, 5]);
    assert_eq!(listed(&["--limit", "2"])?, [4, 3]);
    assert_eq!(listed(&["--limit", "0"])?, Vec::<u64>::new());
    assert_eq!(listed(&["--limit", "99"])?, [4, 3, 2, 1]);
    assert_eq!(listed(&["--state", "closed", "--limit", "3"])?, [5]);
    Ok(())
}

/// 2 and 3 have the label `cli`, 3 is also assigned to `Octocat`, and 4 changed
/// half a day after the others.
fn with_differences() -> Result<Fixture, Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let changed = json!({
        "2": { "labels": ["ready", "cli"] },
        "3": { "labels": ["CLI"], "assignees": ["hubot", "Octocat"] },
        "4": { "updatedAt": "2026-12-01T12:00:00Z" },
    });
    fs::write(fixture.root.join("changed.json"), changed.to_string())?;
    Ok(fixture)
}

#[test]
fn list_filters_by_label_milestone_assignee_parent_and_change_time() -> TestResult {
    let fixture = with_differences()?;
    let listed = |args: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
        Ok(numbers(
            &fixture.json("list", &[&["list"][..], args].concat())?,
        ))
    };

    assert_eq!(listed(&["--label", "Cli"])?, [3, 2]);
    assert_eq!(listed(&["--label", "cli", "--label", "ready"])?, [2]);
    assert_eq!(listed(&["--milestone", "M1"])?, [3, 2, 1]);
    assert_eq!(listed(&["--milestone", "M002 second"])?, [4]);
    assert_eq!(listed(&["--assignee", "OCTOCAT"])?, [3]);
    assert_eq!(listed(&["--parent", "1"])?, [3, 2]);
    // Exactly at the time of 1, 2 and 3.
    assert_eq!(
        listed(&["--updated-since", "2026-12-01T00:00:00Z"])?,
        [4, 3, 2, 1]
    );
    assert_eq!(listed(&["--updated-since", "2026-12-01T00:00:01Z"])?, [4]);
    assert_eq!(
        listed(&["--updated-since", "2026-12-01T01:00:00+01:00"])?,
        [4, 3, 2, 1]
    );
    assert_eq!(listed(&["--updated-since", "100000d"])?, [4, 3, 2, 1]);
    assert_eq!(
        listed(&["--state", "closed", "--updated-since", "2026-11-01"])?,
        [5]
    );

    let all = [
        "--state",
        "all",
        "--status",
        "todo",
        "--label",
        "cli",
        "--milestone",
        "M1",
        "--assignee",
        "Hubot",
        "--parent",
        "1",
        "--updated-since",
        "2026-12-01",
    ];
    assert_eq!(listed(&all)?, [3, 2]);
    assert_eq!(listed(&[&all[..], &["--limit", "1"]].concat())?, [3]);
    Ok(())
}

#[test]
fn list_without_a_match_is_empty_and_exits_0() -> TestResult {
    let fixture = with_differences()?;
    for args in [
        &["--label", "nothing"][..],
        &["--milestone", "M3"],
        &["--assignee", "nobody"],
        &["--parent", "2"],
        &["--updated-since", "0m"],
    ] {
        let args = [&["list"][..], args].concat();
        assert_eq!(
            fixture.json("list", &args)?["result"],
            json!([]),
            "{args:?}"
        );
        let args = [&args[..], &["--repo", "o/r"]].concat();
        assert_says(&fixture, &args, "no issues to list")?;
    }
    Ok(())
}

#[test]
fn list_with_an_unknown_milestone_or_parent_exits_1_and_a_wrong_time_2() -> TestResult {
    let fixture = Fixture::new()?;
    for (args, message) in [
        (&["--milestone", "M9"][..], "pinax: no milestone \"M9\"\n"),
        (&["--parent", "99"], "pinax: no issue #99\n"),
    ] {
        let out = fixture.pinax(&[&["list", "--repo", "o/r"][..], args].concat())?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(without_first_sync(&out.stderr), message);
    }
    for args in [
        &["--updated-since", "yesterday"][..],
        &["--parent", "x"],
        &["--label"],
    ] {
        let out = fixture.pinax(&[&["list", "--repo", "o/r"][..], args].concat())?;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    Ok(())
}

#[test]
fn list_prints_the_links_as_json_and_a_short_table_without() -> TestResult {
    let fixture = Fixture::new()?;

    let answer = fixture.json("list", &["list", "--state", "all"])?;
    let three = &answer["result"][1];
    assert_eq!(three["parent"], json!({ "repo": "r", "number": 1 }));
    assert_eq!(
        three["blocked_by"],
        json!([{ "issue": "o/r#2", "state": "open" }])
    );
    assert_eq!(three.get("body"), None);
    assert_eq!(answer["result"][3]["sub_issues_total"], 2);
    assert_eq!(answer["result"][4]["state_reason"], "completed");

    assert_eq!(
        fixture.text(&["list", "--state", "all", "--limit", "2", "--repo", "o/r"])?,
        "#4  open  [PBI] four  (o/17: Todo)\n#3  open  [PBI] three  (o/17: Todo)\n"
    );
    Ok(())
}

#[test]
fn list_takes_the_repository_the_account_and_the_max_age() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.origin("git@github.com:o/r.git")?;

    let out = fixture.pinax(&["list", "--account", "nobody"])?;
    assert_eq!(out.status.code(), Some(1));
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        message.contains("no token for the account \"nobody\""),
        "{message}"
    );

    fixture.text(&["list"])?;
    let first = fixture.requests().len();
    fixture.text(&["list"])?;
    assert_eq!(fixture.requests().len(), first);
    fixture.text(&["list", "--max-age", "0"])?;
    assert!(fixture.requests().len() > first);
    assert_eq!(fixture.writes(), Vec::<String>::new());

    for args in [&["list", "--state", "x"][..], &["list", "--limit", "-1"]] {
        assert_eq!(fixture.pinax(args)?.status.code(), Some(2), "{args:?}");
    }
    Ok(())
}

#[test]
fn search_finds_a_word_only_in_a_comment_and_an_edited_body_after_a_refresh() -> TestResult {
    let fixture = Fixture::new()?;

    let commented = fixture.json("search", &["search", "comment"])?;
    assert_eq!(
        commented["result"],
        json!([{
            "number": 2,
            "title": "[PBI] two",
            "state": "open",
            "labels": ["ready"],
            "snippet": "**comment** 11\n**comment** 12",
        }])
    );
    assert_eq!(
        fixture.text(&["search", "comment", "--repo", "o/r"])?,
        "#2  open  [PBI] two\n    comment 11 comment 12\n"
    );

    fs::write(
        fixture.root.join("edits.json"),
        json!({ "3": "now about a pelican" }).to_string(),
    )?;
    assert_eq!(
        numbers(&fixture.json("search", &["search", "pelican"])?),
        Vec::<u64>::new()
    );
    assert_eq!(
        fixture.json("refresh", &["refresh"])?["outcome"],
        "incremental"
    );
    assert_eq!(
        numbers(&fixture.json("search", &["search", "pelican"])?),
        [3]
    );
    assert_eq!(
        numbers(&fixture.json("search", &["search", "second"])?),
        [1, 4, 2],
        "the old body is no longer found"
    );
    Ok(())
}

#[test]
fn search_takes_the_state_the_limit_and_fts5_query_syntax() -> TestResult {
    let fixture = Fixture::new()?;
    let found = |args: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
        Ok(numbers(&fixture.json(
            "search",
            &[&["search", "--fts"][..], args].concat(),
        )?))
    };

    // The comments make issue 2 longer: bm25 ranks it below the others.
    assert_eq!(found(&["body"])?, [1, 3, 4, 2], "open by default");
    assert_eq!(found(&["body", "--state", "open"])?, [1, 3, 4, 2]);
    assert_eq!(found(&["body", "--state", "closed"])?, [5]);
    assert_eq!(found(&["body", "--state", "all"])?, [1, 3, 4, 5, 2]);
    assert_eq!(found(&["body", "--limit", "2"])?, [1, 3]);
    assert_eq!(
        found(&["body", "--state", "all", "--limit", "0"])?,
        Vec::<u64>::new()
    );
    assert_eq!(found(&["\"body 3\""])?, [3], "a phrase");
    assert_eq!(found(&["four", "OR", "five", "--state", "all"])?, [4, 5]);
    assert_eq!(found(&["fou*"])?, [4], "a prefix");
    assert_eq!(found(&["body", "NOT", "two"])?, [1, 3, 4]);
    // The word in the title ranks above the same word in a comment.
    assert_eq!(found(&["two", "OR", "comment"])?, [2]);
    Ok(())
}

#[test]
fn search_takes_punctuation_and_fts5_syntax_in_a_term_as_text() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.root.join("edits.json"),
        json!({
            "3": "gh-wrapper max-age #91 wrapper/stale.rs C++ don't ready: say \"hi\"",
            // The words of two terms above, apart or in another order.
            "4": "wrapper gh, age max",
        })
        .to_string(),
    )?;

    for term in [
        "gh-wrapper",
        "max-age",
        "#91",
        "wrapper/stale.rs",
        "C++",
        "don't",
        "ready:",
        "say \"hi\"",
    ] {
        assert_eq!(
            numbers(&fixture.json("search", &["search", term])?),
            [3],
            "{term}"
        );
    }
    Ok(())
}

#[test]
fn search_needs_every_word_and_knows_no_operator() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.root.join("edits.json"),
        json!({
            "1": "beta before alpha",
            "3": "alpha is not beta",
            "4": "alpha alone",
        })
        .to_string(),
    )?;
    let found = |args: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
        let mut found = numbers(&fixture.json("search", &[&["search"][..], args].concat())?);
        found.sort_unstable();
        Ok(found)
    };

    assert_eq!(found(&["alpha", "beta"])?, [1, 3]);
    assert_eq!(found(&["beta alpha"])?, [1, 3], "split at white space");
    assert_eq!(found(&["alpha", "NOT", "beta"])?, [3]);
    assert_eq!(found(&["alpha", "OR", "beta"])?, Vec::<u64>::new());
    assert_eq!(found(&["alon*"])?, Vec::<u64>::new(), "no prefix");
    assert_eq!(found(&["+++", "alone"])?, [4], "no word, left out");
    Ok(())
}

#[test]
fn search_without_a_word_exits_2() -> TestResult {
    let fixture = Fixture::new()?;

    let out = fixture.pinax(&["search", "+++", "\"", "--repo", "o/r"])?;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, Vec::<u8>::new());
    assert_eq!(
        without_first_sync(&out.stderr),
        "pinax: no word to search for\n"
    );
    Ok(())
}

#[test]
fn search_with_an_invalid_query_or_without_terms_exits_2() -> TestResult {
    let fixture = Fixture::new()?;

    let out = fixture.pinax(&["search", "--fts", "\"body", "--repo", "o/r", "--json"])?;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, Vec::<u8>::new());
    let message = without_first_sync(&out.stderr);
    assert!(
        message.starts_with("pinax: invalid search query: "),
        "{message}"
    );

    for args in [
        &["search", "--repo", "o/r"][..],
        &["search", "x", "--state", "x", "--repo", "o/r"],
        &["search", "x", "--limit", "-1", "--repo", "o/r"],
    ] {
        assert_eq!(fixture.pinax(args)?.status.code(), Some(2), "{args:?}");
    }
    Ok(())
}

#[test]
fn prs_lists_each_state_as_json_of_its_schema() -> TestResult {
    let fixture = Fixture::new()?;
    let numbers = |args: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
        let answer = fixture.json("prs", &[&["prs"][..], args].concat())?;
        assert!(answer["as_of"].is_string(), "{answer}");
        Ok(numbers(&answer))
    };

    assert_eq!(numbers(&[])?, [10, 11], "open is the default");
    assert_eq!(numbers(&["--state", "open"])?, [10, 11]);
    assert_eq!(numbers(&["--state", "closed"])?, [12, 13]);
    assert_eq!(numbers(&["--state", "merged"])?, [12]);
    assert_eq!(numbers(&["--state", "all"])?, [10, 11, 12, 13]);
    assert_eq!(numbers(&["--state", "all", "--limit", "3"])?, [10, 11, 12]);
    assert_eq!(numbers(&["--limit", "0"])?, Vec::<u64>::new());

    let all = fixture.json("prs", &["prs", "--state", "all"])?;
    let first = &all["result"][0];
    assert_eq!(first["title"], "feat: pull request 10");
    assert_eq!(first["state"], "open");
    assert_eq!(first["is_draft"], false);
    assert_eq!(first["head_ref_name"], "feat/10-x");
    assert_eq!(first["closes"], json!([{ "repo": "r", "number": 2 }]));
    assert_eq!(all["result"][1]["is_draft"], true);
    assert_eq!(all["result"][2]["state"], "merged");
    assert_eq!(all["result"][3]["state"], "closed");
    Ok(())
}

#[test]
fn prs_narrows_by_each_option() -> TestResult {
    let fixture = Fixture::new()?;
    for (options, expected) in [
        (&["--label", "BUG"][..], &[10, 13][..]),
        (&["--label", "bug", "--label", "ready"], &[10]),
        (&["--base", "release/next"], &[13]),
        (&["--head", "feat/11-x"], &[11]),
        (&["--author", "OctoCat"], &[10, 11, 12, 13]),
        (&["--author", "hubot"], &[]),
        (&["--draft"], &[11]),
        (&["--draft=false"], &[10, 12, 13]),
        (&["--closes", "2"], &[10, 11]),
        // Pull request 11 closes issue 4 of another repository.
        (&["--closes", "4"], &[13]),
        (&["--label", "bug", "--limit", "1"], &[10]),
    ] {
        let args = [&["prs", "--state", "all"][..], options].concat();
        let answer = fixture.json("prs", &args)?;
        assert_eq!(numbers(&answer), expected, "{options:?}");
    }
    Ok(())
}

#[test]
fn prs_prints_a_short_table_and_rejects_a_wrong_state() -> TestResult {
    let fixture = Fixture::new()?;
    assert_eq!(
        fixture.text(&["prs", "--repo", "o/r", "--state", "all"])?,
        "#10  open  feat: pull request 10  (feat/10-x)\n\
         #11  draft  feat: pull request 11  (feat/11-x)\n\
         #12  merged  feat: pull request 12  (feat/12-x)\n\
         #13  closed  feat: pull request 13  (feat/13-x)\n"
    );
    for args in [&["prs", "--state", "x"][..], &["prs", "--limit", "-1"]] {
        assert_eq!(fixture.pinax(args)?.status.code(), Some(2), "{args:?}");
    }
    Ok(())
}

#[test]
fn pr_answers_one_as_prs_lists_it() -> TestResult {
    let fixture = Fixture::new()?;
    let all = fixture.json("prs", &["prs", "--state", "all"])?;
    for (index, number) in ["10", "11", "12", "13"].into_iter().enumerate() {
        let one = fixture.json("pr", &["pr", number])?;
        assert!(one["as_of"].is_string(), "{one}");
        assert_eq!(one["result"], all["result"][index], "#{number}");
    }
    Ok(())
}

#[test]
fn pr_prints_every_field_of_the_pull_request() -> TestResult {
    let fixture = Fixture::new()?;
    let all = fixture.json("prs", &["prs", "--state", "all"])?;
    // So that the rows of the labels and the review decision are not all `-`.
    assert_eq!(all["result"][0]["labels"].as_array().map(Vec::len), Some(2));
    assert_eq!(all["result"][2]["review_decision"], "APPROVED");
    for (index, number, state) in [
        (0, 10, "open"),
        (1, 11, "draft"),
        (2, 12, "merged"),
        (3, 13, "closed"),
    ] {
        let listed = &all["result"][index];
        let text = |name: &str| listed[name].as_str().unwrap_or("-").to_owned();
        let joined = |values: Vec<String>| match values.join(", ") {
            joined if joined.is_empty() => "-".to_owned(),
            joined => joined,
        };
        let items = |name: &str| listed[name].as_array().cloned().unwrap_or_default();
        let labels = items("labels")
            .iter()
            .filter_map(|label| label["name"].as_str().map(str::to_owned))
            .collect();
        let closes = items("closes")
            .iter()
            .map(|link| match link["repo"].as_str().unwrap_or_default() {
                "r" => format!("#{}", link["number"]),
                other => format!("o/{other}#{}", link["number"]),
            })
            .collect();
        let expected = format!(
            "#{number}  feat: pull request {number}\n\
             state: {state}\n\
             head: feat/{number}-x\n\
             base: {}\n\
             author: {}\n\
             labels: {}\n\
             review decision: {}\n\
             url: {}\n\
             created: {}\n\
             updated: {}\n\
             closed: {}\n\
             merged: {}\n\
             closes: {}\n",
            text("base_ref_name"),
            text("author"),
            joined(labels),
            text("review_decision"),
            text("url"),
            text("created_at"),
            text("updated_at"),
            text("closed_at"),
            text("merged_at"),
            joined(closes),
        );
        assert_eq!(
            fixture.text(&["pr", &number.to_string(), "--repo", "o/r"])?,
            expected
        );
    }
    Ok(())
}

#[test]
fn show_and_ready_list_the_open_pull_requests_that_close_an_issue() -> TestResult {
    let fixture = Fixture::new()?;
    let closing = json!([
        { "number": 10, "title": "feat: pull request 10", "is_draft": false,
          "head_ref_name": "feat/10-x" },
        { "number": 11, "title": "feat: pull request 11", "is_draft": true,
          "head_ref_name": "feat/11-x" },
    ]);

    let shown = fixture.json("show", &["show", "2"])?;
    assert_eq!(shown["result"]["pull_requests"], closing);
    // A merged or closed pull request, and one that closes another repository's
    // issue, are not listed.
    for number in ["3", "4"] {
        let shown = fixture.json("show", &["show", number])?;
        assert_eq!(shown["result"].get("pull_requests"), None, "#{number}");
    }
    assert!(
        fixture
            .text(&["show", "2", "--repo", "o/r"])?
            .contains("\npull requests: #10 feat/10-x, #11 feat/11-x (draft)\n")
    );

    let ready = fixture.json("ready", &["ready"])?;
    assert_eq!(
        numbers(&ready),
        [2, 4],
        "ready keeps an issue with a pull request"
    );
    assert_eq!(ready["result"][0]["pull_requests"], closing);
    assert_eq!(ready["result"][1].get("pull_requests"), None);
    assert!(
        fixture
            .text(&["ready", "--repo", "o/r"])?
            .contains("#2  open  [PBI] two\n    closed by: #10, #11 (draft)\n")
    );
    Ok(())
}

#[test]
fn show_and_tree_of_a_pull_request_say_so() -> TestResult {
    let fixture = Fixture::new()?;
    // Open, draft, merged and closed.
    for number in ["10", "11", "12", "13"] {
        let message = format!(
            "pinax: #{number} is a pull request, not an issue: see `pinax prs --state all`\n"
        );
        for command in ["show", "tree"] {
            let out = fixture.pinax(&[command, number, "--repo", "o/r", "--json"])?;
            assert_eq!(out.status.code(), Some(1), "{command} {number}");
            assert!(out.stdout.is_empty(), "{command} {number}");
            assert_eq!(without_first_sync(&out.stderr), message);
        }
    }
    Ok(())
}

/// The JSON of a query over an owner, checked against the schema `name`.
fn owner_json(fixture: &Fixture, name: &str, args: &[&str]) -> Result<Value, Box<dyn Error>> {
    let text = fixture.text(&[args, &["--json"]].concat())?;
    let value: Value = serde_json::from_str(&text)?;
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema")
        .join(format!("{name}.schema.json"));
    let schema: Value = serde_json::from_str(&fs::read_to_string(file)?)?;
    check(&value, &schema)?;
    Ok(value)
}

/// Two mirrored repositories of the owner `o`, and one of the owner `p`.
fn two_repositories() -> Result<Fixture, Box<dyn Error>> {
    let fixture = Fixture::new()?;
    for repo in ["o/r", "o/r2", "p/r"] {
        fixture.text(&["refresh", "--repo", repo])?;
    }
    Ok(fixture)
}

fn pairs(answer: &Value) -> Vec<(String, u64)> {
    answer["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| {
            let issue = issue.get("issue").unwrap_or(issue);
            Some((
                issue["repo"].as_str()?.to_owned(),
                issue["number"].as_u64()?,
            ))
        })
        .collect()
}

/// The titles of the JSON list, each with its repository when it names one.
fn listed_titles(answer: &Value) -> Vec<String> {
    answer["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|milestone| {
            let title = milestone["title"].as_str()?;
            Some(match milestone["repo"].as_str() {
                Some(repo) => format!("{repo} {title}"),
                None => title.to_owned(),
            })
        })
        .collect()
}

#[test]
fn milestone_lists_by_title_and_narrows_by_state() -> TestResult {
    let fixture = Fixture::new()?;
    unordered_milestones(&fixture)?;

    let all = ["M001 first", "M001.1 inserted", "M002 second", "Backlog"];
    let open = ["M001 first", "M002 second", "Backlog"];
    for (state, expected) in [
        (&[][..], &all[..]),
        (&["--state", "all"], &all),
        (&["--state", "open"], &open),
        (&["--state", "closed"], &["M001.1 inserted"]),
    ] {
        let args = [&["milestone"], state].concat();
        let answer = fixture.json("milestones", &args)?;
        assert_eq!(listed_titles(&answer), expected, "{state:?}");
    }
    assert_eq!(
        fixture.text(&["milestone", "--state", "closed", "--repo", "o/r"])?,
        "8  closed  M001.1 inserted  (open 0, closed 0)\n"
    );
    assert_eq!(
        fixture.text(&["milestone", "--repo", "o/r"])?,
        "9  open  M001 first  (open 3, closed 0)\n\
         8  closed  M001.1 inserted  (open 0, closed 0)\n\
         3  open  M002 second  (open 0, closed 0)\n\
         1  open  Backlog  (open 0, closed 0)\n"
    );
    Ok(())
}

#[test]
fn milestone_over_an_owner_lists_by_title_and_narrows_by_state() -> TestResult {
    let fixture = Fixture::new()?;
    unordered_milestones(&fixture)?;
    for repo in ["o/r", "o/r2"] {
        fixture.text(&["refresh", "--repo", repo])?;
    }

    let closed = owner_json(
        &fixture,
        "milestones",
        &["milestone", "--owner", "o", "--state", "closed"],
    )?;
    assert_eq!(
        listed_titles(&closed),
        ["o/r M001.1 inserted", "o/r2 M001.1 inserted"]
    );
    let open = owner_json(
        &fixture,
        "milestones",
        &["milestone", "--owner", "o", "--state", "open"],
    )?;
    let expected: Vec<String> = ["o/r", "o/r2"]
        .into_iter()
        .flat_map(|repo| {
            ["M001 first", "M002 second", "Backlog"].map(|title| format!("{repo} {title}"))
        })
        .collect();
    assert_eq!(listed_titles(&open), expected);
    assert_eq!(
        fixture.text(&["milestone", "--owner", "o", "--state", "closed"])?,
        "o/r  8  closed  M001.1 inserted  (open 0, closed 0)\n\
         o/r2  8  closed  M001.1 inserted  (open 0, closed 0)\n"
    );
    Ok(())
}

#[test]
fn ready_over_an_owner_lists_the_issues_of_each_repository_with_its_name() -> TestResult {
    let fixture = two_repositories()?;

    let ready = owner_json(&fixture, "ready", &["ready", "--owner", "o"])?;
    let expected: Vec<(String, u64)> = [("o/r", 2), ("o/r", 4), ("o/r2", 2), ("o/r2", 4)]
        .map(|(repo, number)| (repo.to_owned(), number))
        .into();
    assert_eq!(pairs(&ready), expected, "the owner p is left out");
    assert_eq!(ready["failed"], json!([]));
    assert!(ready["as_of"].is_string());

    let labeled = owner_json(
        &fixture,
        "ready",
        &["ready", "--owner", "github.com/o", "--labeled-ready"],
    )?;
    assert_eq!(pairs(&labeled).len(), 2);
    let milestone = owner_json(
        &fixture,
        "ready",
        &["ready", "--owner", "o", "--milestone", "M2"],
    )?;
    assert_eq!(pairs(&milestone).len(), 2);

    let text = fixture.text(&["ready", "--owner", "o"])?;
    assert!(text.contains("o/r2#4  open  [PBI] four\n"), "{text}");
    Ok(())
}

#[test]
fn a_repository_that_fails_shows_in_failed_and_the_others_answer() -> TestResult {
    let fixture = two_repositories()?;
    fs::write(fixture.root.join("broken"), "r2 404\n")?;

    let out = fixture.pinax(&["ready", "--owner", "o", "--max-age", "0", "--json"])?;
    assert_eq!(out.status.code(), Some(0));
    let ready: Value = serde_json::from_slice(&out.stdout)?;
    let repos: Vec<String> = pairs(&ready).into_iter().map(|(repo, _)| repo).collect();
    assert_eq!(repos, ["o/r", "o/r"]);
    assert_eq!(ready["failed"].as_array().map(Vec::len), Some(1));
    assert_eq!(ready["failed"][0]["repo"], "o/r2");
    assert!(
        ready["failed"][0]["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty())
    );

    let out = fixture.pinax(&["ready", "--owner", "o", "--max-age", "0"])?;
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("o/r2: "));
    assert!(String::from_utf8_lossy(&out.stdout).contains("o/r#2"));
    Ok(())
}

#[test]
fn an_unreachable_repository_of_an_owner_answers_from_its_copy() -> TestResult {
    let fixture = two_repositories()?;
    fs::write(fixture.root.join("broken"), "r2 502\n")?;
    // The pause of the host after the failure would hold `o/r` back too.
    let end_pause = || match fs::remove_dir_all(fixture.root.join("pinax/outage")) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };

    for (name, args, count) in [
        ("ready", &["ready"][..], 4),
        ("blocked", &["blocked"], 2),
        ("milestones", &["milestone"], 4),
        ("milestone", &["milestone", "M1"], 6),
        ("ready", &["ready", "--milestone", "M2"], 2),
    ] {
        let args = [args, &["--owner", "o", "--max-age", "0", "--json"]].concat();
        end_pause()?;
        let out = fixture.pinax(&args)?;
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let answer: Value = serde_json::from_slice(&out.stdout)?;
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../schema")
            .join(format!("{name}.schema.json"));
        check(&answer, &serde_json::from_str(&fs::read_to_string(file)?)?)?;
        assert_eq!(answer["stale"], true, "{args:?}");
        assert_eq!(answer["failed"], json!([]), "{args:?}");
        let result = &answer["result"];
        let items = result.get("issues").unwrap_or(result);
        assert_eq!(items.as_array().map(Vec::len), Some(count), "{args:?}");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(
            said.starts_with("pinax: o/r2: answered from the copy of "),
            "{args:?}: {said}"
        );
        assert_eq!(said.lines().count(), 1, "{args:?}: {said}");
    }

    fs::remove_file(fixture.root.join("broken"))?;
    end_pause()?;
    let fresh = owner_json(&fixture, "ready", &["ready", "--owner", "o"])?;
    assert_eq!(fresh.get("stale"), None);
    Ok(())
}

#[test]
fn a_query_over_an_owner_refreshes_its_copies_at_the_same_time() -> TestResult {
    for args in [
        &["ready"][..],
        &["blocked"],
        &["milestone"],
        &["milestone", "M1"],
    ] {
        let fixture = two_repositories()?;
        // One after the other, the first refresh would wait in vain and fail.
        fs::write(fixture.root.join("together"), "2")?;

        let args = [args, &["--owner", "o", "--max-age", "0", "--json"]].concat();
        let answer: Value = serde_json::from_str(&fixture.text(&args)?)?;

        assert_eq!(answer.get("stale"), None, "{args:?}");
        assert_eq!(answer["failed"], json!([]), "{args:?}");
        assert_eq!(fixture.together(), Some(2), "{args:?}");
    }
    Ok(())
}

#[test]
fn a_query_over_an_owner_refreshes_at_most_four_copies_at_once() -> TestResult {
    let fixture = two_repositories()?;
    for repo in ["o/r3", "o/r4", "o/r5"] {
        fixture.text(&["refresh", "--repo", repo])?;
    }
    fs::write(fixture.root.join("together"), "4")?;

    let args = ["ready", "--owner", "o", "--max-age", "0"];
    let answer = owner_json(&fixture, "ready", &args)?;

    assert_eq!(fixture.together(), Some(4));
    assert_eq!(answer["failed"], json!([]));
    let repos: Vec<String> = pairs(&answer).into_iter().map(|(repo, _)| repo).collect();
    let expected: Vec<String> = ["o/r", "o/r2", "o/r3", "o/r4", "o/r5"]
        .iter()
        .flat_map(|repo| [(*repo).to_owned(), (*repo).to_owned()])
        .collect();
    assert_eq!(repos, expected, "the order of the repositories");
    Ok(())
}

#[test]
fn the_lines_of_an_outage_over_an_owner_are_whole_and_in_the_order_of_the_names() -> TestResult {
    let fixture = two_repositories()?;
    fs::write(fixture.root.join("broken"), "r 502\nr2 502\n")?;
    // The first by name fails last.
    fs::write(fixture.root.join("slow"), "r")?;

    let out = fixture.pinax(&["ready", "--owner", "o", "--max-age", "0", "--json"])?;

    assert_eq!(out.status.code(), Some(0));
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(answer["stale"], true);
    assert_eq!(answer["failed"], json!([]));
    let said = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 2, "{said}");
    for (line, repo) in lines.iter().zip(["o/r", "o/r2"]) {
        let start = format!("pinax: {repo}: answered from the copy of ");
        assert!(line.starts_with(&start), "{said}");
    }
    Ok(())
}

#[test]
fn blocked_and_milestone_over_an_owner_name_the_repository_of_each_issue() -> TestResult {
    let fixture = two_repositories()?;

    let blocked = owner_json(&fixture, "blocked", &["blocked", "--owner", "o"])?;
    assert_eq!(
        pairs(&blocked),
        [("o/r".to_owned(), 3), ("o/r2".to_owned(), 3)]
    );
    assert_eq!(blocked["result"][1]["blockers"][0]["issue"], "o/r#2");

    let milestone = owner_json(&fixture, "milestone", &["milestone", "M1", "--owner", "o"])?;
    assert_eq!(milestone["result"]["title"], "M001 first");
    assert_eq!(milestone["result"]["open_issues"], 6);
    assert_eq!(
        milestone["result"]["issues"].as_array().map(Vec::len),
        Some(6)
    );
    assert_eq!(milestone["result"]["issues"][3]["repo"], "o/r2");
    assert_eq!(milestone["failed"], json!([]));

    let all = owner_json(&fixture, "milestones", &["milestone", "--owner", "o"])?;
    let titles: Vec<(&str, &str)> = all["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m["repo"].as_str()?, m["title"].as_str()?)))
        .collect();
    assert_eq!(
        titles,
        [
            ("o/r", "M001 first"),
            ("o/r", "M003 empty"),
            ("o/r2", "M001 first"),
            ("o/r2", "M003 empty")
        ]
    );
    Ok(())
}

#[test]
fn an_owner_with_a_repository_or_without_a_store_or_a_milestone_is_an_error() -> TestResult {
    let fixture = two_repositories()?;
    for args in [
        &["ready", "--owner", "o", "--repo", "o/r"][..],
        &["blocked", "--owner", "o", "--repo", "o/r"],
        &["milestone", "--owner", "o", "--repo", "o/r"],
        &["ready", "--owner", "a/b/c"],
        &["list", "--owner", "o", "--repo", "o/r"],
        &["list", "--owner", "o", "--parent", "1"],
        &["search", "comment", "--owner", "o", "--repo", "o/r"],
        &["search", "\"", "--fts", "--owner", "o"],
        &["search", "-", "--owner", "o"],
        &["prs", "--owner", "o", "--repo", "o/r"],
        &["prs", "--owner", "o", "--closes", "2"],
    ] {
        let out = fixture.pinax(args)?;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    for args in [
        &["ready", "--owner", "nobody"][..],
        &["ready", "--owner", "o", "--milestone", "M9"],
        &["list", "--owner", "o", "--milestone", "M9"],
        &["search", "comment", "--owner", "nobody"],
        &["milestone", "M9", "--owner", "o"],
    ] {
        let out = fixture.pinax(args)?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    Ok(())
}

#[test]
fn without_owner_the_output_has_no_repo_and_no_failed() -> TestResult {
    let fixture = two_repositories()?;
    for (name, args) in [
        ("ready", &["ready"][..]),
        ("blocked", &["blocked"]),
        ("milestone", &["milestone", "M1"]),
        ("list", &["list"]),
        ("search", &["search", "comment"]),
        ("prs", &["prs"]),
    ] {
        let answer = fixture.json(name, args)?;
        assert!(answer.get("failed").is_none(), "{name}");
        assert!(!answer.to_string().contains("\"repo\":\"o/"), "{name}");
    }
    Ok(())
}

/// Sets when an issue or a pull request of the copy of `o/<repo>` was last
/// updated, as `2026-12-<day>`.
fn updated(fixture: &Fixture, repo: &str, table: &str, number: u32, day: u8) -> TestResult {
    let file = fixture.root.join("pinax/github.com/o").join(repo);
    let changed = rusqlite::Connection::open(file.join("store.db"))?.execute(
        &format!("UPDATE {table} SET updated_at = ?1 WHERE number = ?2"),
        rusqlite::params![format!("2026-12-{day:02}T00:00:00Z"), number],
    )?;
    assert_eq!(changed, 1, "{repo} {table} #{number}");
    Ok(())
}

/// [`two_repositories`], the update times of the issues and the pull requests
/// alternating between `o/r` and `o/r2`.
fn interleaved() -> Result<Fixture, Box<dyn Error>> {
    let fixture = two_repositories()?;
    for (repo, table, number, day) in [
        ("r", "issue", 1, 3),
        ("r", "issue", 2, 9),
        ("r", "issue", 3, 5),
        ("r", "issue", 4, 1),
        ("r2", "issue", 1, 8),
        ("r2", "issue", 2, 4),
        ("r2", "issue", 3, 10),
        ("r2", "issue", 4, 2),
        ("r", "pull_request", 10, 2),
        ("r", "pull_request", 11, 4),
        ("r2", "pull_request", 10, 3),
        ("r2", "pull_request", 11, 1),
    ] {
        updated(&fixture, repo, table, number, day)?;
    }
    Ok(fixture)
}

fn in_order(expected: &[(&str, u64)]) -> Vec<(String, u64)> {
    expected
        .iter()
        .map(|&(repo, number)| (repo.to_owned(), number))
        .collect()
}

#[test]
fn list_and_prs_over_an_owner_are_ordered_and_limited_over_all_repositories() -> TestResult {
    let fixture = interleaved()?;

    let listed = owner_json(&fixture, "list", &["list", "--owner", "o"])?;
    let expected = in_order(&[
        ("o/r2", 3),
        ("o/r", 2),
        ("o/r2", 1),
        ("o/r", 3),
        ("o/r2", 2),
        ("o/r", 1),
        ("o/r2", 4),
        ("o/r", 4),
    ]);
    assert_eq!(pairs(&listed), expected);
    assert_eq!(listed["failed"], json!([]));
    assert!(listed["as_of"].is_string());
    let limited = owner_json(&fixture, "list", &["list", "--owner", "o", "--limit", "3"])?;
    assert_eq!(pairs(&limited), expected[..3]);

    let prs = owner_json(&fixture, "prs", &["prs", "--owner", "o"])?;
    let expected = in_order(&[("o/r", 11), ("o/r2", 10), ("o/r", 10), ("o/r2", 11)]);
    assert_eq!(pairs(&prs), expected);
    assert_eq!(prs["failed"], json!([]));
    let limited = owner_json(&fixture, "prs", &["prs", "--owner", "o", "--limit", "2"])?;
    assert_eq!(pairs(&limited), expected[..2]);

    let text = fixture.text(&["list", "--owner", "o", "--limit", "2"])?;
    assert_eq!(
        text,
        "o/r2#3  open  [PBI] three  (o/17: Todo)\no/r#2  open  [PBI] two  (o/17: Todo)\n"
    );
    let text = fixture.text(&["prs", "--owner", "o", "--limit", "1"])?;
    assert_eq!(text, "o/r#11  draft  feat: pull request 11  (feat/11-x)\n");
    let drafts = owner_json(&fixture, "prs", &["prs", "--owner", "o", "--draft"])?;
    assert_eq!(pairs(&drafts), in_order(&[("o/r", 11), ("o/r2", 11)]));
    Ok(())
}

#[test]
fn list_over_an_owner_takes_the_filters_and_finds_the_milestone_in_each() -> TestResult {
    let fixture = interleaved()?;
    // Only `o/r` has the milestone under this title.
    let file = fixture.root.join("pinax/github.com/o/r/store.db");
    rusqlite::Connection::open(file)?.execute_batch(
        "UPDATE milestone SET title = 'M007 own' WHERE title = 'M001 first';
         UPDATE issue SET milestone = 'M007 own' WHERE milestone = 'M001 first';",
    )?;
    let list = |args: &[&str]| -> Result<Vec<(String, u64)>, Box<dyn Error>> {
        let args = [&["list", "--owner", "o"][..], args].concat();
        Ok(pairs(&owner_json(&fixture, "list", &args)?))
    };
    // Every filter answers as it does for each repository alone.
    for args in [
        &["--state", "closed"][..],
        &["--state", "all"],
        &["--label", "ready"],
        &["--milestone", "M1"],
        &["--milestone", "M7"],
        &["--assignee", "nobody"],
        &["--status", "todo"],
        &["--updated-since", "2026-12-04"],
    ] {
        let mut expected = Vec::new();
        for repo in ["o/r", "o/r2"] {
            let out = fixture.pinax(&[&["list", "--repo", repo, "--json"][..], args].concat())?;
            if out.status.success() {
                let answer: Value = serde_json::from_slice(&out.stdout)?;
                let numbers = numbers(&answer).into_iter();
                expected.extend(numbers.map(|number| (repo.to_owned(), number)));
            }
        }
        let mut all = list(args)?;
        all.sort();
        expected.sort();
        assert_eq!(all, expected, "{args:?}");
    }
    let own = list(&["--milestone", "M7"])?;
    assert_ne!(own, in_order(&[]));
    assert!(own.iter().all(|(repo, _)| repo == "o/r"), "{own:?}");
    Ok(())
}

#[test]
fn search_over_an_owner_is_ordered_by_update_time_and_limited_over_all() -> TestResult {
    let fixture = interleaved()?;
    let search = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
        let args = [&["search", "body", "--owner", "o"][..], args].concat();
        owner_json(&fixture, "search", &args)
    };

    let all = search(&[])?;
    let expected = in_order(&[
        ("o/r2", 3),
        ("o/r", 2),
        ("o/r2", 1),
        ("o/r", 3),
        ("o/r2", 2),
        ("o/r", 1),
        ("o/r2", 4),
        ("o/r", 4),
    ]);
    assert_eq!(pairs(&all), expected);
    assert_eq!(all["failed"], json!([]));
    assert!(
        all["result"][0]["snippet"]
            .as_str()
            .is_some_and(|s| s.contains("**body**"))
    );

    // Each repository gives its best up to the limit; of those the newest stay.
    let mut best = Vec::new();
    for repo in ["o/r", "o/r2"] {
        let args = ["search", "body", "--limit", "2", "--repo", repo, "--json"];
        let answer: Value = serde_json::from_str(&fixture.text(&args)?)?;
        let numbers = numbers(&answer).into_iter();
        best.extend(numbers.map(|number| (repo.to_owned(), number)));
    }
    let mut expected_best = expected;
    expected_best.retain(|hit| best.contains(hit));
    expected_best.truncate(2);
    assert_eq!(pairs(&search(&["--limit", "2"])?), expected_best);

    let text = fixture.text(&["search", "body", "--owner", "o", "--limit", "1"])?;
    assert!(text.starts_with("o/r"), "{text}");
    // The marks are part of the JSON; the text has none.
    assert!(!text.contains("**"), "{text}");
    assert!(text.contains("\n    "), "{text}");
    Ok(())
}

#[test]
fn a_repository_that_fails_shows_in_failed_of_list_search_and_prs() -> TestResult {
    let fixture = two_repositories()?;
    fs::write(fixture.root.join("broken"), "r2 404\n")?;
    for (name, args) in [
        ("list", &["list"][..]),
        ("search", &["search", "body"]),
        ("prs", &["prs"]),
    ] {
        let args = [args, &["--owner", "o", "--max-age", "0", "--json"]].concat();
        let out = fixture.pinax(&args)?;
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let answer: Value = serde_json::from_slice(&out.stdout)?;
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../schema")
            .join(format!("{name}.schema.json"));
        check(&answer, &serde_json::from_str(&fs::read_to_string(file)?)?)?;
        let repos: Vec<String> = pairs(&answer).into_iter().map(|(repo, _)| repo).collect();
        assert!(!repos.is_empty(), "{name}");
        assert!(repos.iter().all(|repo| repo == "o/r"), "{name}: {repos:?}");
        assert_eq!(answer["failed"][0]["repo"], "o/r2", "{name}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("o/r2: "));
    }
    Ok(())
}

/// The lines of the query log without their time, which has to be one.
fn query_log(fixture: &Fixture) -> Result<Vec<String>, Box<dyn Error>> {
    let directory = fixture.root.join("pinax").join("query");
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let mut lines = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        for line in fs::read_to_string(entry.path())?.lines() {
            let (time, rest) = line.split_once('\t').ok_or("no columns")?;
            assert_eq!(time.len(), "2026-12-19T07:00:00Z".len(), "{line}");
            assert_eq!(name, format!("{}.tsv", &time[..10]));
            lines.push(rest.to_owned());
        }
    }
    Ok(lines)
}

#[test]
fn each_query_appends_one_line_and_no_argument() -> TestResult {
    let fixture = Fixture::new()?;
    for args in [
        &["list"][..],
        &["ready"],
        &["blocked"],
        &["show", "2"],
        &["tree", "1"],
        &["milestone"],
        &["milestone", "M1"],
        &["search", "comment"],
        &["prs"],
        &["pr", "10"],
    ] {
        fixture.text(&[args, &["--repo", "o/r"]].concat())?;
    }

    let expected = [
        "list",
        "ready",
        "blocked",
        "show",
        "tree",
        "milestone",
        "milestone",
        "search",
        "prs",
        "pr",
    ]
    .map(|name| format!("github.com/o/r\tcli\t{name}"));
    assert_eq!(query_log(&fixture)?, expected);
    Ok(())
}

#[test]
fn status_refresh_and_a_failed_query_append_no_line() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    fixture.text(&["status", "--repo", "o/r"])?;
    for args in [
        &["show", "99"][..],
        &["tree", "99"],
        &["milestone", "M9"],
        &["ready", "--milestone", "M9"],
        &["search", "\""],
    ] {
        let out = fixture.pinax(&[args, &["--repo", "o/r"]].concat())?;
        assert_ne!(out.status.code(), Some(0), "{args:?}");
    }
    assert_eq!(query_log(&fixture)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_query_over_an_owner_appends_a_line_per_repository_that_answered() -> TestResult {
    let fixture = two_repositories()?;
    for args in [
        &["ready"][..],
        &["blocked"],
        &["milestone", "M1"],
        &["milestone"],
        &["list"],
        &["search", "comment"],
        &["prs"],
    ] {
        fixture.text(&[args, &["--owner", "o"]].concat())?;
    }
    fs::write(fixture.root.join("broken"), "r2 404\n")?;
    let out = fixture.pinax(&["ready", "--owner", "o", "--max-age", "0"])?;
    assert_eq!(out.status.code(), Some(0));

    let mut expected: Vec<String> = [
        "ready",
        "blocked",
        "milestone",
        "milestone",
        "list",
        "search",
        "prs",
    ]
    .iter()
    .flat_map(|name| ["r", "r2"].map(|repo| format!("github.com/o/{repo}\tcli\t{name}")))
    .collect();
    expected.push("github.com/o/r\tcli\tready".to_owned());
    assert_eq!(query_log(&fixture)?, expected);
    Ok(())
}

#[test]
fn a_query_log_that_cannot_be_written_does_not_fail_the_query() -> TestResult {
    let fixture = Fixture::new()?;
    fs::create_dir_all(fixture.root.join("pinax"))?;
    // A file where the directory of the log belongs.
    fs::write(fixture.root.join("pinax").join("query"), "")?;

    let shown = fixture.json("show", &["show", "2"])?;
    assert_eq!(shown["result"]["title"], "[PBI] two");
    Ok(())
}

/// An item node of Project `project` of `o`.
fn item(project: u64, status: Option<&str>) -> Value {
    json!({
        "project": { "number": project, "owner": { "login": "o" } },
        "fieldValueByName": status.map(|name| json!({ "name": name })),
    })
}

/// Issue 1 is in no Project, 2 in two, 3 in one without a Status; the others
/// keep the Status `Todo` of the fixture.
fn with_projects() -> Result<Fixture, Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let projects = json!({
        "1": [],
        "2": [item(17, Some("In Progress")), item(18, Some("Done"))],
        "3": [item(17, None)],
    });
    fs::write(fixture.root.join("projects.json"), projects.to_string())?;
    Ok(fixture)
}

#[test]
fn show_and_list_print_the_project_status() -> TestResult {
    let fixture = with_projects()?;
    let project =
        |number: u64, status: Value| json!({ "owner": "o", "number": number, "status": status });
    let two = json!([
        project(17, json!("In Progress")),
        project(18, json!("Done"))
    ]);

    let shown = fixture.json("show", &["show", "2"])?;
    assert_eq!(shown["result"]["project_items"], two);
    let none = fixture.json("show", &["show", "1"])?;
    assert_eq!(none["result"]["project_items"], json!([]));
    let listed = fixture.json("list", &["list"])?;
    assert_eq!(numbers(&listed), [4, 3, 2, 1]);
    assert_eq!(
        listed["result"][1]["project_items"],
        json!([project(17, Value::Null)])
    );
    assert_eq!(listed["result"][2]["project_items"], two);
    assert_eq!(listed["result"][3]["project_items"], json!([]));

    let shown = fixture.text(&["show", "2", "--repo", "o/r"])?;
    assert!(
        shown.contains("\nproject status: o/17: In Progress, o/18: Done\n\nbody 2\n"),
        "{shown}"
    );
    let none = fixture.text(&["show", "1", "--repo", "o/r"])?;
    assert!(!none.contains("project status"), "{none}");
    assert_eq!(
        fixture.text(&["list", "--repo", "o/r"])?,
        "#4  open  [PBI] four  (o/17: Todo)\n\
         #3  open  [PBI] three  (o/17: -)\n\
         #2  open  [PBI] two  (o/17: In Progress, o/18: Done)\n\
         #1  open  [Feature] one\n"
    );
    Ok(())
}

#[test]
fn list_keeps_the_issues_with_the_status() -> TestResult {
    let fixture = with_projects()?;
    let listed = |args: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
        let answer = fixture.json("list", &[&["list"][..], args].concat())?;
        Ok(numbers(&answer))
    };

    assert_eq!(listed(&["--status", "Todo"])?, [4]);
    assert_eq!(listed(&["--status", "in progress"])?, [2]);
    assert_eq!(listed(&["--status", "DONE"])?, [2], "the second Project");
    assert_eq!(listed(&["--status", "todo", "--state", "all"])?, [4, 5]);
    assert_eq!(
        listed(&["--status", "todo", "--state", "all", "--limit", "1"])?,
        [4]
    );
    assert_eq!(listed(&["--status", "Blocked"])?, Vec::<u64>::new());
    assert_says(
        &fixture,
        &["list", "--status", "Blocked", "--repo", "o/r"],
        "no issues to list",
    )?;
    Ok(())
}

#[test]
fn ready_and_blocked_ignore_the_project_status() -> TestResult {
    let with = Fixture::new()?;
    let without = Fixture::new()?;
    let none = json!({ "1": [], "2": [], "3": [], "4": [], "5": [] });
    fs::write(without.root.join("projects.json"), none.to_string())?;
    assert_eq!(
        without.json("show", &["show", "2"])?["result"]["project_items"],
        json!([])
    );

    for command in ["ready", "blocked"] {
        assert_eq!(
            with.json(command, &[command])?["result"],
            without.json(command, &[command])?["result"],
            "{command}"
        );
        assert_eq!(
            with.text(&[command, "--repo", "o/r"])?,
            without.text(&[command, "--repo", "o/r"])?,
            "{command}"
        );
    }
    Ok(())
}

const CLASS: &str = "    classDef ready fill:#1a7f37,stroke:#4ac26b,color:#ffffff\n";

/// Without a dependency `graph` says so and prints nothing.
fn assert_empty_graph(fixture: &Fixture, args: &[&str]) -> TestResult {
    let out = fixture.pinax(&[&["graph", "--repo", "o/r"][..], args].concat())?;
    assert_eq!(out.status.code(), Some(0), "{args:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{args:?}");
    assert_eq!(
        without_first_sync(&out.stderr),
        "pinax: no dependencies between open issues\n",
        "{args:?}"
    );
    Ok(())
}

#[test]
fn graph_draws_a_chain_and_a_blocker_of_another_repository() -> TestResult {
    // 1 has no links.
    let fixture = with_blockers(&json!({ "2": { "blockedBy": [4, "r2#9"] } }))?;
    let expected = format!(
        "flowchart LR\n\
         \x20   i2[\"#35;2 two\"]\n\
         \x20   i3[\"#35;3 three\"]\n\
         \x20   i4[\"#35;4 four\"]\n\
         \x20   x3[\"o/r2#35;9\"]\n\
         \x20   i2 --> i3\n\
         \x20   i4 --> i2\n\
         \x20   x3 --> i2\n\
         {CLASS}\
         \x20   class i4 ready\n"
    );
    assert_eq!(fixture.text(&["graph", "--repo", "o/r"])?, expected);
    assert_eq!(fixture.text(&["graph", "--repo", "o/r"])?, expected);
    Ok(())
}

#[test]
fn graph_takes_the_title_of_another_repository_from_its_copy() -> TestResult {
    let fixture = with_blockers(&json!({ "3": { "blockedBy": ["r2#4"] } }))?;
    fixture.text(&["refresh", "--repo", "o/r2"])?;
    assert_eq!(
        fixture.text(&["graph", "--repo", "o/r"])?,
        "flowchart LR\n    i3[\"#35;3 three\"]\n    x1[\"o/r2#35;4 four\"]\n    x1 --> i3\n"
    );
    Ok(())
}

#[test]
fn graph_keeps_the_text_of_a_title_inside_its_label() -> TestResult {
    let title = "[PBI] \"a\"] <br> #quot; `c` & %%{init: {}}%% $x$ \\n\r\ni9 --> i2";
    let fixture = with_blockers(&json!({ "2": { "title": title } }))?;
    let text = fixture.text(&["graph", "--repo", "o/r"])?;
    assert_eq!(
        text.lines().nth(1),
        Some(concat!(
            "    i2[\"#35;2 #quot;a#quot;] #lt;br#gt; #35;quot; #96;c#96; #38; ",
            "#37;#37;{init#58; {}}#37;#37; #36;x#36; #92;n  i9 --#gt; i2\"]"
        ))
    );
    assert_eq!(text.lines().count(), 6, "{text}");
    Ok(())
}

#[test]
fn graph_takes_a_milestone_and_a_parent() -> TestResult {
    // 4 is a sub-issue of 3, which is one of 1.
    let fixture = with_blockers(&json!({
        "3": { "subIssues": [4] },
        "4": { "blockedBy": [2] },
    }))?;
    let graph = |args: &[&str]| fixture.text(&[&["graph", "--repo", "o/r"][..], args].concat());
    let both = format!(
        "flowchart LR\n    i2[\"#35;2 two\"]\n    i3[\"#35;3 three\"]\n    i4[\"#35;4 four\"]\n    \
         i2 --> i3\n    i2 --> i4\n{CLASS}    class i2 ready\n"
    );
    let only = |number: u64, name: &str| {
        format!(
            "flowchart LR\n    i2[\"#35;2 two\"]\n    i{number}[\"#35;{number} {name}\"]\n    \
             i2 --> i{number}\n{CLASS}    class i2 ready\n"
        )
    };

    assert_eq!(graph(&[])?, both);
    assert_eq!(graph(&["--parent", "1"])?, both, "all levels below");
    assert_eq!(
        graph(&["--parent", "3"])?,
        only(4, "four"),
        "the blocker is outside"
    );
    assert_eq!(graph(&["--milestone", "M2"])?, only(4, "four"));
    assert_eq!(
        graph(&["--milestone", "M2", "--parent", "3"])?,
        only(4, "four")
    );
    assert_empty_graph(&fixture, &["--parent", "2"])?;
    assert_empty_graph(&fixture, &["--milestone", "M2", "--parent", "2"])?;
    assert_empty_graph(&fixture, &["--milestone", "M3"])?;

    for (args, error) in [
        (["--milestone", "M9"], "pinax: no milestone \"M9\"\n"),
        (["--parent", "99"], "pinax: no issue #99\n"),
    ] {
        let out = fixture.pinax(&[&["graph", "--repo", "o/r"][..], &args].concat())?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), error);
    }
    Ok(())
}

#[test]
fn graph_without_a_dependency_prints_nothing_and_has_no_json() -> TestResult {
    // The only blocker is closed.
    let fixture = with_blockers(&json!({ "3": { "blockedBy": [5] } }))?;
    assert_empty_graph(&fixture, &[])?;
    let out = fixture.pinax(&["graph", "--json", "--repo", "o/r"])?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}

/// The database file of the store of `o/<name>`.
fn database(fixture: &Fixture, name: &str) -> PathBuf {
    // Part by part: `status` prints it with the separator of the system.
    fixture
        .root
        .join("pinax")
        .join("github.com")
        .join("o")
        .join(name)
        .join("store.db")
}

/// A store of `o/<name>` that no refresh filled, as an older pinax left it.
fn empty_store(fixture: &Fixture, name: &str) -> TestResult {
    Mirror::open_in(&fixture.root.join("pinax"), "github.com", "o", name)?;
    Ok(())
}

/// The stderr of a command that fails with exit code 1.
fn failure(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn status_of_a_repository_without_a_copy_creates_nothing() -> TestResult {
    let fixture = Fixture::new()?;

    let status = fixture.json("status", &["status"])?;
    let text = fixture.text(&["status", "--repo", "O/R"])?;

    assert!(!fixture.root.join("pinax").exists(), "status created files");
    let store = database(&fixture, "r");
    assert_eq!(
        status,
        json!({
            "repository": "github.com/o/r",
            "store": store,
            "last_refresh": null,
            "age_seconds": null,
            "last_full_resync": null,
            "last_cost": null,
            "project_scope_missing": false,
            "rate_limited_until": null,
            "last_failure_at": null,
            "last_failure_reason": null,
        })
    );
    assert!(text.contains("never"), "{text}");
    // The same text as of a new store.
    empty_store(&fixture, "r")?;
    assert_eq!(fixture.text(&["status", "--repo", "o/r"])?, text);
    Ok(())
}

#[test]
fn only_a_first_sync_says_on_stderr_that_it_starts() -> TestResult {
    let line = format!("pinax: o/r{FIRST_SYNC}\n");
    let said = |out: &Output| String::from_utf8_lossy(&out.stderr).into_owned();
    for args in [&["list", "--json"][..], &["refresh", "--json"], &["graph"]] {
        let fixture = Fixture::new()?;
        let args = [args, &["--repo", "o/r"]].concat();

        let first = fixture.pinax(&args)?;
        assert_eq!(first.status.code(), Some(0), "{args:?}");
        assert_eq!(said(&first), line, "{args:?}");
        if args.contains(&"--json") {
            serde_json::from_slice::<Value>(&first.stdout)?;
        } else {
            assert!(!String::from_utf8_lossy(&first.stdout).contains("first sync"));
        }

        // A filled copy whose full resync is due.
        let long_ago = "2026-11-01T00:00:00Z";
        let mut mirror = Mirror::open_in(&fixture.root.join("pinax"), "github.com", "o", "r")?;
        let mut state = mirror.sync_state()?;
        state.last_full_resync = Some(long_ago.to_owned());
        mirror.write_sync_state(&state)?;
        let resync = fixture.pinax(&["list", "--max-age", "0", "--repo", "o/r"])?;
        assert_eq!(resync.status.code(), Some(0), "{args:?}");
        assert_eq!(said(&resync), "", "{args:?}");
        let resynced = mirror.sync_state()?.last_full_resync;
        assert_ne!(resynced.as_deref(), Some(long_ago), "{args:?}");

        // And every other refresh of it.
        for again in [&["refresh"][..], &["refresh", "--full"]] {
            let out = fixture.pinax(&[again, &["--repo", "o/r"]].concat())?;
            assert_eq!(out.status.code(), Some(0), "{again:?}");
            assert_eq!(said(&out), "", "{args:?} {again:?}");
        }
    }
    Ok(())
}

#[test]
fn a_first_refresh_that_fails_leaves_no_store() -> TestResult {
    let fixture = Fixture::new()?;
    let commands: [&[&str]; 3] = [&["list"], &["refresh"], &["graph"]];
    let check = |variables: &[(&str, &str)], reason: &str| -> TestResult {
        for args in commands {
            let out = fixture
                .command(env!("CARGO_BIN_EXE_pinax"))
                .args(args)
                .args(["--repo", "o/r"])
                .envs(variables.iter().copied())
                .output()?;
            let error = failure(&out);
            assert!(error.contains(reason), "{args:?} {error}");
            // The line of the first sync, then the reason.
            let (first, rest) = error.split_once('\n').unwrap_or_default();
            assert_eq!(first, format!("pinax: o/r{FIRST_SYNC}"), "{error}");
            assert_eq!(rest.lines().count(), 1, "{error}");
            assert!(
                !fixture.root.join("pinax/github.com/o/r").exists(),
                "{args:?} {reason:?} {error} {:?}",
                fs::read_dir(fixture.root.join("pinax/github.com/o/r")).map(|entries| entries
                    .flatten()
                    .map(|entry| entry.file_name())
                    .collect::<Vec<_>>())
            );
        }
        Ok(())
    };

    // No token: none in the environment, and no `gh` to ask.
    check(&[("GH_TOKEN", ""), ("PATH", "")], "token")?;
    check(&[("GH_TOKEN", "other")], "401")?;
    fs::write(fixture.root.join("broken"), "r 404\n")?;
    check(&[], "404")?;
    fs::remove_file(fixture.root.join("broken"))?;
    fs::write(fixture.root.join("unreachable"), "")?;
    check(&[], "")?;
    Ok(())
}

#[test]
fn an_empty_store_is_removed_by_the_next_command_that_does_not_fill_it() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(fixture.root.join("broken"), "r 404\n")?;
    for args in [&["status"][..], &["list"], &["refresh"]] {
        empty_store(&fixture, "r")?;

        fixture.pinax(&[args, &["--repo", "o/r"]].concat())?;

        assert!(
            !fixture.root.join("pinax/github.com/o/r").exists(),
            "{args:?}"
        );
    }
    Ok(())
}

#[test]
fn a_filled_store_stays_when_its_refresh_fails() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    fs::write(fixture.root.join("broken"), "r 404\n")?;

    failure(&fixture.pinax(&["refresh", "--repo", "o/r"])?);
    failure(&fixture.pinax(&["list", "--repo", "o/r", "--max-age", "0"])?);
    let status = fixture.json("status", &["status"])?;

    assert!(status["last_refresh"].is_string());
    assert!(database(&fixture, "r").is_file());
    Ok(())
}

#[test]
fn a_first_refresh_of_another_process_is_not_disturbed() -> TestResult {
    let fixture = Fixture::new()?;
    empty_store(&fixture, "r")?;
    // As the process that refreshes holds it.
    let lock = fs::File::create(database(&fixture, "r").with_file_name("refresh.lock"))?;
    lock.try_lock()?;

    fixture.json("status", &["status"])?;
    let out = fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(["list", "--repo", "o/r"])
        .env("GH_TOKEN", "other")
        .env("PINAX_TEST_REFRESH_WAIT_MS", "0")
        .output()?;

    assert!(failure(&out).contains("401"));
    assert!(database(&fixture, "r").is_file());
    lock.unlock()?;
    fixture.json("status", &["status"])?;
    assert!(!database(&fixture, "r").exists());
    Ok(())
}

#[test]
fn an_owner_query_leaves_out_a_store_that_was_never_refreshed() -> TestResult {
    let fixture = Fixture::new()?;
    empty_store(&fixture, "empty")?;
    let alone = fixture.pinax(&["blocked", "--owner", "o", "--json"])?;
    assert_eq!(
        failure(&alone),
        "pinax: no mirrored repository of github.com/o: refresh one with --repo\n"
    );
    assert_eq!(fixture.requests().len(), 0, "no first sync of it");

    fixture.text(&["refresh", "--repo", "o/r"])?;
    let out = fixture.pinax(&["blocked", "--owner", "o", "--json"])?;

    assert_eq!(out.status.code(), Some(0));
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(answer["failed"], json!([]));
    assert!(answer["as_of"].is_string());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("o/empty"));
    Ok(())
}

/// Unix only: a directory that cannot be written cannot be removed from.
#[cfg(unix)]
#[test]
fn a_store_that_cannot_be_removed_is_one_line_and_the_same_exit_code() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new()?;
    empty_store(&fixture, "r")?;
    let owner = fixture.root.join("pinax/github.com/o");
    fs::set_permissions(&owner, fs::Permissions::from_mode(0o500))?;

    let out = fixture.pinax(&["status", "--repo", "o/r"]);
    fs::set_permissions(&owner, fs::Permissions::from_mode(0o700))?;
    let out = out?;

    assert_eq!(out.status.code(), Some(0));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.starts_with("pinax: o/r: cannot remove the empty store: "),
        "{error}"
    );
    assert_eq!(error.lines().count(), 1, "{error}");
    Ok(())
}

#[test]
fn during_the_wait_of_a_rate_limit_nothing_asks_github() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    let status = fixture.json("status", &["status"])?;
    assert_eq!(status["rate_limited_until"], Value::Null);
    fs::write(fixture.root.join("broken"), "r 429 retry-after: 120\n")?;
    stale_json(
        &aged(&fixture, &["ready", "--json"])?,
        "ready",
        "answered 429",
    )?;
    // GitHub would answer again.
    fs::remove_file(fixture.root.join("broken"))?;
    let requests = fixture.requests();

    let status = fixture.json("status", &["status"])?;
    let until = status["rate_limited_until"].as_str().ok_or("no time")?;
    let text = fixture.text(&["status", "--repo", "o/r"])?;
    assert!(
        text.contains(&format!("rate limit: no refresh before {until}\n")),
        "{text}"
    );
    // Also of a repository without a copy.
    let other = fixture.text(&["status", "--repo", "o/other"])?;
    assert!(other.contains(until), "{other}");

    let reason = format!("rate limit: no request before {until}");
    stale_json(&aged(&fixture, &["ready", "--json"])?, "ready", &reason)?;
    for args in [
        &["refresh", "--repo", "o/r"][..],
        &["refresh", "--full", "--repo", "o/r"],
        &["list", "--repo", "o/other"],
        &["refresh", "--repo", "o/other"],
    ] {
        let out = fixture.pinax(args)?;
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {said}");
        assert!(said.contains(&reason), "{args:?}: {said}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    assert!(!fixture.root.join("pinax/github.com/o/other").exists());
    assert_eq!(fixture.requests(), requests);
    Ok(())
}

#[test]
fn status_over_an_owner_lists_every_copy_by_name() -> TestResult {
    let fixture = two_repositories()?;
    fixture.text(&["refresh", "--repo", "o/a"])?;

    let answer = owner_json(&fixture, "statuses", &["status", "--owner", "O"])?;
    assert_eq!(answer["owner"], "github.com/o");
    assert_eq!(answer["failed"], json!([]));
    let copies = answer["copies"].as_array().ok_or("no copies")?;
    let names: Vec<&str> = copies
        .iter()
        .filter_map(|copy| copy["repository"].as_str())
        .collect();
    assert_eq!(
        names,
        ["github.com/o/a", "github.com/o/r", "github.com/o/r2"]
    );
    for copy in copies {
        let repo = copy["repository"].as_str().ok_or("no name")?;
        let mut one: Value =
            serde_json::from_str(&fixture.text(&["status", "--repo", repo, "--json"])?)?;
        // The age may have grown by a second in between.
        one["age_seconds"] = copy["age_seconds"].clone();
        assert_eq!(copy, &one);
    }

    let text = fixture.text(&["status", "--owner", "o"])?;
    let blocks: Vec<&str> = text.split("\n\n").collect();
    assert_eq!(blocks.len(), 3, "{text}");
    for (block, name) in blocks.iter().zip(&names) {
        assert!(
            block.starts_with(&format!("repository: {name}\nstore: ")),
            "{text}"
        );
        for field in ["\nage: ", "\nlast full resync: ", "\nlast quota cost: "] {
            assert!(block.contains(field), "{field}: {text}");
        }
    }
    Ok(())
}

#[test]
fn status_over_an_owner_names_what_it_cannot_read_and_changes_nothing() -> TestResult {
    let fixture = two_repositories()?;
    fixture.text(&["refresh", "--repo", "o/newer"])?;
    let owner = fixture.root.join("pinax/github.com/o");
    // `user_version`, the schema of a store, is at byte 60 of its header.
    let newer = owner.join("newer/store.db");
    let mut header = fs::read(&newer)?;
    header[60..64].copy_from_slice(&10_000_u32.to_be_bytes());
    fs::write(&newer, &header)?;
    for (name, content) in [("broken", "not a database, only some text"), ("empty", "")] {
        fs::create_dir_all(owner.join(name))?;
        fs::write(owner.join(name).join("store.db"), content.repeat(10))?;
    }
    // A refresh that fails answers from the copy with exit 0, so only the
    // count of requests and the state of the copies show one.
    fs::write(fixture.root.join("broken"), "r 500\nr2 500\n")?;
    let state = || -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        ["o/r", "o/r2"]
            .iter()
            .map(|repo| {
                let mut status: Value =
                    serde_json::from_str(&fixture.text(&["status", "--repo", repo, "--json"])?)?;
                // The age grows by itself.
                status["age_seconds"] = Value::Null;
                Ok(status)
            })
            .collect()
    };
    let before = state()?;
    let requests = fixture.requests();

    let out = fixture.pinax(&["status", "--owner", "o", "--json"])?;
    assert_eq!(out.status.code(), Some(0));
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(
        answer["copies"].as_array().map(Vec::len),
        Some(2),
        "{answer}"
    );
    let failed = answer["failed"].as_array().ok_or("no failed")?;
    let repos: Vec<&str> = failed
        .iter()
        .filter_map(|one| one["repo"].as_str())
        .collect();
    assert_eq!(repos, ["o/broken", "o/newer"], "{answer}");

    let out = fixture.pinax(&["status", "--owner", "o"])?;
    assert_eq!(out.status.code(), Some(0));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("pinax: o/broken: "), "{said}");
    assert!(said.contains("pinax: o/newer: "), "{said}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("repository: github.com/o/r2\n"), "{text}");
    assert_eq!(fixture.requests(), requests);
    assert_eq!(state()?, before);
    assert!(owner.join("empty/store.db").is_file(), "not removed");
    assert_eq!(fs::read(&newer)?, header);
    Ok(())
}

#[test]
fn status_over_an_owner_without_a_copy_is_empty_and_with_a_repository_exits_2() -> TestResult {
    let fixture = Fixture::new()?;

    let answer = owner_json(&fixture, "statuses", &["status", "--owner", "nobody"])?;
    assert_eq!(
        answer,
        json!({ "owner": "github.com/nobody", "copies": [], "failed": [] })
    );
    assert_eq!(fixture.text(&["status", "--owner", "nobody"])?, "");
    assert!(!fixture.root.join("pinax/github.com/nobody").exists());

    let out = fixture.pinax(&["status", "--owner", "o", "--repo", "o/r"])?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}

fn refreshed_names(answer: &Value) -> Vec<&str> {
    answer["refreshed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|one| one["repo"].as_str())
        .collect()
}

#[test]
fn refresh_over_an_owner_refreshes_every_copy_by_name() -> TestResult {
    let fixture = two_repositories()?;
    fixture.text(&["refresh", "--repo", "o/a"])?;
    empty_store(&fixture, "empty")?;
    let requests = fixture.requests().len();

    let text = fixture.text(&["refresh", "--owner", "O"])?;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    for (line, repo) in lines.iter().zip(["o/a", "o/r", "o/r2"]) {
        assert!(
            line.starts_with(&format!("{repo}: incremental: REST calls ")),
            "{text}"
        );
        assert!(line.contains(", GraphQL points "), "{text}");
    }
    let asked = fixture.requests().split_off(requests);
    assert_ne!(asked, Vec::<String>::new());
    assert!(
        !asked
            .iter()
            .any(|one| one.contains("/o/empty") || one.contains("/p/")),
        "{asked:?}"
    );
    assert!(database(&fixture, "empty").is_file(), "not removed");

    let answer = owner_json(
        &fixture,
        "refresh-owner",
        &["refresh", "--owner", "github.com/o"],
    )?;
    assert_eq!(answer["owner"], "github.com/o");
    assert_eq!(answer["failed"], json!([]));
    assert_eq!(refreshed_names(&answer), ["o/a", "o/r", "o/r2"]);
    assert_eq!(answer["refreshed"][0]["outcome"], "incremental");
    assert!(answer["refreshed"][0]["rest_calls"].as_u64() > Some(0));
    Ok(())
}

#[test]
fn refresh_over_an_owner_names_what_failed_refreshes_the_others_and_exits_1() -> TestResult {
    let fixture = two_repositories()?;
    fixture.text(&["refresh", "--repo", "o/a"])?;
    let broken = database(&fixture, "broken");
    fs::create_dir_all(broken.parent().ok_or("no parent")?)?;
    fs::write(&broken, "not a database, only some text".repeat(10))?;
    fs::write(fixture.root.join("broken"), "r 404\n")?;

    let out = fixture.pinax(&["refresh", "--owner", "o"])?;
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    let repos: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split_once(": ").map(|(repo, _)| repo))
        .collect();
    assert_eq!(repos, ["o/a", "o/r2"], "{text}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("pinax: o/broken: failed: "), "{said}");
    assert!(said.contains("pinax: o/r: failed: "), "{said}");
    assert!(said.contains("404"), "{said}");
    assert!(database(&fixture, "r").is_file(), "the copy stays");

    let out = fixture.pinax(&["refresh", "--owner", "o", "--json"])?;
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    let schema: Value =
        serde_json::from_str(include_str!("../../../../schema/refresh-owner.schema.json"))?;
    check(&answer, &schema)?;
    assert_eq!(refreshed_names(&answer), ["o/a", "o/r2"]);
    assert_eq!(answer["failed"][0]["repo"], "o/broken");
    assert_eq!(answer["failed"][1]["repo"], "o/r");
    assert!(
        answer["failed"][1]["error"]
            .as_str()
            .is_some_and(|error| error.contains("404"))
    );
    Ok(())
}

#[test]
fn refresh_over_an_owner_without_a_copy_says_so_and_creates_nothing() -> TestResult {
    let fixture = Fixture::new()?;

    assert_eq!(
        fixture.text(&["refresh", "--owner", "nobody"])?,
        "nothing to refresh: no copy of github.com/nobody\n"
    );
    let answer = owner_json(&fixture, "refresh-owner", &["refresh", "--owner", "nobody"])?;
    assert_eq!(
        answer,
        json!({ "owner": "github.com/nobody", "refreshed": [], "failed": [] })
    );
    assert!(!fixture.root.join("pinax/github.com/nobody").exists());
    assert_eq!(fixture.requests(), Vec::<String>::new());
    Ok(())
}

#[test]
fn refresh_over_an_owner_with_an_excluded_option_exits_2() -> TestResult {
    let fixture = Fixture::new()?;
    for (option, named) in [
        (&["--repo", "o/r"][..], "--repo"),
        (&["--missing"], "--missing"),
        (&["--full"], "--full"),
        (&["--day", "2026-01-15"], "--day"),
    ] {
        let out = fixture.pinax(&[&["refresh", "--owner", "o"], option].concat())?;
        assert_eq!(out.status.code(), Some(2), "{option:?}");
        assert!(out.stdout.is_empty(), "{option:?}");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains(named), "{option:?}: {said}");
    }
    assert_eq!(fixture.requests(), Vec::<String>::new());
    Ok(())
}

/// The names of the files of the store of `o/<name>`, sorted.
fn store_files(fixture: &Fixture, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let database = database(fixture, name);
    let mut names = Vec::new();
    for entry in fs::read_dir(database.parent().ok_or("no directory")?)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

#[test]
fn remove_deletes_every_file_of_one_copy_and_nothing_else() -> TestResult {
    let fixture = two_repositories()?;
    for repo in ["o/r", "o/s"] {
        fixture.text(&["refresh", "--repo", repo])?;
    }
    let store = database(&fixture, "r");
    for name in ["store.db-wal", "store.db-shm", "last-failure.json"] {
        fs::write(store.with_file_name(name), "")?;
    }
    let mut kept = vec![database(&fixture, "s")];
    for directory in ["gh-calls", "gh-cache", "pinax/refresh"] {
        let file = fixture.root.join(directory).join("kept");
        fs::create_dir_all(fixture.root.join(directory))?;
        fs::write(&file, "")?;
        kept.push(file);
    }
    let directory = store.parent().ok_or("no directory")?;

    let said = fixture.text(&["remove", "--repo", "O/R"])?;

    assert_eq!(
        said,
        format!(
            "removed the copy of github.com/O/R: {}\n",
            directory.display()
        )
    );
    assert!(!directory.exists());
    for file in kept {
        assert!(file.is_file(), "{}", file.display());
    }
    Ok(())
}

#[test]
fn remove_takes_a_store_that_cannot_be_read_and_the_rest_of_an_interrupted_removal() -> TestResult {
    let fixture = Fixture::new()?;
    for file in ["store.db", "refresh.lock"] {
        let path = database(&fixture, "r").with_file_name(file);
        let directory = path.parent().ok_or("no directory")?;
        fs::create_dir_all(directory)?;
        fs::write(&path, "no database")?;

        fixture.text(&["remove", "--repo", "o/r"])?;

        assert!(!directory.exists(), "{file}");
    }
    Ok(())
}

#[test]
fn remove_without_repo_exits_2_and_does_not_take_the_origin() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.origin("https://github.com/o/r.git")?;
    fixture.text(&["refresh"])?;

    let out = fixture.pinax(&["remove"])?;

    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--repo"));
    assert!(database(&fixture, "r").is_file());
    Ok(())
}

#[test]
fn remove_during_a_refresh_of_another_process_removes_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    // As the process that refreshes holds it.
    let lock = fs::File::create(database(&fixture, "r").with_file_name("refresh.lock"))?;
    lock.try_lock()?;
    let before = store_files(&fixture, "r")?;

    let out = fixture.pinax(&["remove", "--repo", "o/r"])?;

    assert_eq!(
        failure(&out),
        "pinax: the copy of github.com/o/r is being refreshed by another process: \
         nothing was removed\n"
    );
    assert_eq!(store_files(&fixture, "r")?, before);
    Ok(())
}

#[test]
fn remove_of_a_repository_without_a_copy_exits_1_and_creates_nothing() -> TestResult {
    let fixture = Fixture::new()?;

    let out = fixture.pinax(&["remove", "--repo", "o/r"])?;

    assert_eq!(failure(&out), "pinax: no copy of github.com/o/r\n");
    assert!(!fixture.root.join("pinax").exists());
    Ok(())
}

/// A directory of the state that three valid names reach, but no store.
#[test]
fn remove_leaves_a_directory_that_is_no_store() -> TestResult {
    let fixture = Fixture::new()?;
    let record = fixture.root.join("pinax/rate-limit/github.com/abc/1");
    fs::create_dir_all(record.parent().ok_or("no directory")?)?;
    fs::write(&record, "")?;

    failure(&fixture.pinax(&["remove", "--repo", "rate-limit/github.com/abc"])?);

    assert!(record.is_file());
    Ok(())
}

/// Windows only: elsewhere an open file can be removed.
#[cfg(windows)]
#[test]
fn remove_of_a_store_another_process_has_open_removes_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.text(&["refresh", "--repo", "o/r"])?;
    let open = Mirror::open_in(&fixture.root.join("pinax"), "github.com", "o", "r")?;
    let before = store_files(&fixture, "r")?;

    let out = fixture.pinax(&["remove", "--repo", "o/r"])?;

    assert_eq!(
        failure(&out),
        "pinax: the copy of github.com/o/r is open in another process: nothing was removed\n"
    );
    assert_eq!(store_files(&fixture, "r")?, before);
    drop(open);
    fixture.text(&["remove", "--repo", "o/r"])?;
    assert!(!database(&fixture, "r").exists());
    Ok(())
}
