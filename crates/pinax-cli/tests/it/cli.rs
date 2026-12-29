use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::process::{Command, Output, Stdio};

use crate::common::isolate;
use pinax::Mirror;

use crate::fixture::{FIRST_SYNC, Fixture, check, without_first_sync};
use serde_json::{Value, json};

/// The general help and the help of each command, as `tests/help.txt` keeps
/// them; `site/tests/docs.spec.ts` reads the names and options from that file.
const HELP: &[&str] = &[
    "",
    "list",
    "ready",
    "blocked",
    "show",
    "tree",
    "graph",
    "milestone",
    "search",
    "pr",
    "prs",
    "refresh",
    "status",
    "remove",
    "mcp",
    "init",
    "config",
    "config list",
    "config get",
    "config set",
    "config unset",
    "config path",
    "report",
    "setup-wrapper",
    "remove-wrapper",
    "wrapper-status",
    "completions",
];

const SHELLS: [&str; 5] = ["bash", "zsh", "fish", "powershell", "elvish"];

fn pinax(args: &[&str]) -> std::io::Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pinax"));
    isolate(&mut command, &std::env::temp_dir().join("pinax-no-home"))
        .args(args)
        .output()
}

#[test]
fn version_prints_name_and_version() -> std::io::Result<()> {
    let out = pinax(&["--version"])?;
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        text.trim_end(),
        concat!("pinax ", env!("CARGO_PKG_VERSION"))
    );
    Ok(())
}

#[test]
fn short_version_flag_prints_the_same() -> std::io::Result<()> {
    assert_eq!(pinax(&["-V"])?.stdout, pinax(&["--version"])?.stdout);
    Ok(())
}

#[test]
fn no_argument_is_a_usage_error() -> std::io::Result<()> {
    let out = pinax(&[])?;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, Vec::<u8>::new());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Usage: pinax"));
    Ok(())
}

#[test]
fn unknown_or_extra_arguments_are_usage_errors() -> std::io::Result<()> {
    for args in [&["--nope"][..], &["--version", "extra"][..]] {
        assert_eq!(pinax(args)?.status.code(), Some(2), "{args:?}");
    }
    Ok(())
}

fn help(args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let out = pinax(args)?;
    assert_eq!(out.status.code(), Some(0), "{args:?}");
    assert!(out.stderr.is_empty(), "{args:?}");
    Ok(String::from_utf8(out.stdout)?)
}

/// After a change of a help text: `PINAX_UPDATE_HELP=1 cargo test -p pinax-cli --test it cli::`.
#[test]
fn the_help_of_each_command_is_the_kept_file() -> Result<(), Box<dyn std::error::Error>> {
    let mut text = String::new();
    for command in HELP {
        let words: Vec<&str> = command.split_whitespace().collect();
        let flag = [words.as_slice(), &["--help"]].concat();
        let shown = help(&flag)?;
        assert_eq!(help(&[words.as_slice(), &["-h"]].concat())?, shown);
        assert_eq!(help(&[&["help"], words.as_slice()].concat())?, shown);
        write!(text, "$ pinax {}\n{shown}\n", flag.join(" "))?;
    }
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/help.txt");
    if std::env::var_os("PINAX_UPDATE_HELP").is_some() {
        std::fs::write(file, &text)?;
    }
    // A checkout on Windows may end the lines of the file with CR LF.
    assert_eq!(text, std::fs::read_to_string(file)?.replace("\r\n", "\n"));
    Ok(())
}

#[test]
fn the_general_help_names_every_command() -> Result<(), Box<dyn std::error::Error>> {
    let text = help(&["--help"])?;
    let listed: Vec<&str> = text
        .lines()
        .skip_while(|line| *line != "Commands:")
        .skip(1)
        .map_while(|line| line.split_whitespace().next())
        .collect();
    let commands = HELP
        .iter()
        .filter(|command| !command.is_empty() && !command.contains(' '));
    for command in commands.chain(&["gh", "help"]) {
        assert!(listed.contains(command), "{command}: {text}");
    }
    Ok(())
}

#[test]
fn no_argument_prints_the_general_help_to_stderr() -> Result<(), Box<dyn std::error::Error>> {
    let out = pinax(&[])?;
    assert_eq!(String::from_utf8(out.stderr)?, help(&["--help"])?);
    Ok(())
}

#[test]
fn each_shell_gets_a_script_with_the_commands_and_options() -> Result<(), Box<dyn std::error::Error>>
{
    for shell in SHELLS {
        let script = help(&["completions", shell])?;
        // fish names a long option without its dashes: `-l labeled-ready`.
        let option = if shell == "fish" {
            "-l labeled-ready"
        } else {
            "--labeled-ready"
        };
        for name in ["ready", "report", option] {
            assert!(script.contains(name), "{shell}: {name}");
        }
        // The `--owner` of `refresh`, not only that of `status` and the
        // queries: bash has no descriptions, the others do.
        let of_refresh = if shell == "bash" {
            script
                .lines()
                .any(|line| line.contains("--missing") && line.contains("--owner"))
        } else {
            let text = "Every copy of this owner instead of one";
            script.contains(&format!("{text}'")) || script.contains(&format!("{text}]"))
        };
        assert!(of_refresh, "{shell}: refresh --owner");
    }
    Ok(())
}

#[test]
fn the_fixed_values_of_options_are_completed() -> Result<(), Box<dyn std::error::Error>> {
    let script = help(&["completions", "bash"])?;
    for values in ["open closed merged all", "claude codex copilot opencode"] {
        assert!(script.contains(values), "{values}");
    }
    Ok(())
}

#[test]
fn an_unknown_shell_is_a_usage_error_that_names_the_shells() -> std::io::Result<()> {
    let out = pinax(&["completions", "tcsh"])?;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, Vec::<u8>::new());
    let error = String::from_utf8_lossy(&out.stderr);
    for shell in SHELLS {
        assert!(error.contains(shell), "{shell}: {error}");
    }
    Ok(())
}

/// Passes without a check where `bash` does not run.
#[test]
fn bash_accepts_the_bash_script() -> Result<(), Box<dyn std::error::Error>> {
    // On Windows `bash` can be the launcher of WSL without a distribution.
    let bash = || {
        let mut command = Command::new("bash");
        isolate(&mut command, &std::env::temp_dir().join("pinax-no-home"));
        command
    };
    let available = bash()
        .args(["-c", "exit 0"])
        .output()
        .is_ok_and(|out| out.status.success());
    if !available {
        return Ok(());
    }
    let script = help(&["completions", "bash"])?;
    let mut bash = bash()
        .arg("-n")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    bash.stdin
        .take()
        .ok_or("no stdin of bash")?
        .write_all(script.as_bytes())?;
    let out = bash.wait_with_output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn help_of_report_and_the_wrapper_commands_changes_nothing() -> std::io::Result<()> {
    let root = std::env::temp_dir().join(format!("pinax-help-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    for command in [
        "report",
        "setup-wrapper",
        "remove-wrapper",
        "wrapper-status",
    ] {
        let mut pinax = Command::new(env!("CARGO_BIN_EXE_pinax"));
        let out = isolate(&mut pinax, &root)
            .args([command, "--help"])
            .current_dir(&root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("LOCALAPPDATA", root.join("local"))
            .env("APPDATA", root.join("roaming"))
            .output()?;
        assert_eq!(out.status.code(), Some(0), "{command}");
        assert_eq!(std::fs::read_dir(&root)?.count(), 0, "{command}");
    }
    std::fs::remove_dir_all(&root)
}

type TestResult = Result<(), Box<dyn Error>>;

/// Not today, which is the default.
const DAY: &str = "2026-01-15";

fn run(fixture: &Fixture, args: &[&str]) -> std::io::Result<Output> {
    fixture
        .command(env!("CARGO_BIN_EXE_pinax"))
        .args(args)
        .output()
}

/// The fixture with a copy of `o/r`.
fn with_a_copy() -> Result<Fixture, Box<dyn Error>> {
    let fixture = Fixture::new()?;
    let out = run(&fixture, &["refresh", "--repo", "o/r"])?;
    assert_eq!(out.status.code(), Some(0));
    Ok(fixture)
}

/// The call log of `day` with so many reads of each repository without a copy.
fn log_calls(fixture: &Fixture, day: &str, repositories: &[(&str, usize)]) -> TestResult {
    let mut text = String::new();
    for &(repo, calls) in repositories {
        for _ in 0..calls {
            writeln!(
                text,
                "{day}T10:00:00Z\tzsh\t-\t/w\t-\tclaude\t-\t-\tissue view\tpass\tno-store:{repo}"
            )?;
        }
    }
    let directory = fixture.root.join("gh-calls");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join(format!("{day}.tsv")), text)?;
    Ok(())
}

fn has_store(fixture: &Fixture, repo: &str) -> bool {
    fixture.root.join("pinax/github.com").join(repo).exists()
}

/// The names at the start of the lines.
fn named(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.split_once(": ").map(|(repo, _)| repo.to_owned()))
        .collect()
}

#[test]
fn missing_creates_those_with_5_calls_the_most_asked_first() -> TestResult {
    let fixture = with_a_copy()?;
    log_calls(&fixture, DAY, &[("o/a", 5), ("o/b", 4), ("O/c", 6)])?;

    let out = run(&fixture, &["refresh", "--missing", "--day", DAY])?;

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!("pinax: o/c{FIRST_SYNC}\npinax: o/a{FIRST_SYNC}\n")
    );
    assert_eq!(named(&out), ["o/c", "o/a"]);
    let text = String::from_utf8(out.stdout)?;
    assert!(
        text.starts_with("o/c: 6 calls, created: REST calls "),
        "{text}"
    );
    assert!(text.contains(", GraphQL points "), "{text}");
    assert!(has_store(&fixture, "o/a") && has_store(&fixture, "o/c"));
    assert!(!has_store(&fixture, "o/b"));
    assert_eq!(fixture.writes(), Vec::<String>::new());
    Ok(())
}

#[test]
fn missing_leaves_out_a_copy_and_an_owner_without_one_and_asks_nothing() -> TestResult {
    let fixture = with_a_copy()?;
    log_calls(&fixture, DAY, &[("o/r", 9), ("p/x", 5)])?;
    let before = fixture.requests();

    let out = run(&fixture, &["refresh", "--missing", "--day", DAY])?;

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout)?,
        "p/x: 5 calls, not created: its owner has no copy here; \
         pinax refresh --repo p/x creates one\n"
    );
    assert_eq!(fixture.requests(), before);
    assert!(!has_store(&fixture, "p/x"));
    Ok(())
}

#[test]
fn missing_takes_a_store_that_was_never_refreshed_for_no_copy() -> TestResult {
    let fixture = with_a_copy()?;
    let root = fixture.root.join("pinax");
    // One of an owner with a copy, one of an owner that has nothing else.
    Mirror::open_in(&root, "github.com", "o", "a")?;
    Mirror::open_in(&root, "github.com", "p", "y")?;
    log_calls(&fixture, DAY, &[("o/a", 6), ("p/x", 5)])?;

    let out = run(&fixture, &["refresh", "--missing", "--day", DAY])?;

    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout)?;
    assert!(text.contains("o/a: 6 calls, created: "), "{text}");
    assert!(text.contains("p/x: 5 calls, not created: "), "{text}");
    let status = run(&fixture, &["status", "--repo", "o/a", "--json"])?;
    let status: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    assert!(status["last_refresh"].is_string());
    Ok(())
}

#[test]
fn missing_names_a_failed_repository_leaves_no_store_and_goes_on() -> TestResult {
    let fixture = with_a_copy()?;
    log_calls(&fixture, DAY, &[("o/gone", 7), ("o/a", 5)])?;
    fs::write(fixture.root.join("broken"), "gone 404\n")?;

    let out = run(&fixture, &["refresh", "--missing", "--day", DAY])?;

    assert_eq!(out.status.code(), Some(1));
    let error = without_first_sync(&out.stderr);
    assert!(
        error.starts_with("pinax: o/gone: 7 calls, failed: "),
        "{error}"
    );
    assert_eq!(named(&out), ["o/a"]);
    assert!(!has_store(&fixture, "o/gone"));
    assert!(has_store(&fixture, "o/a"));
    Ok(())
}

#[test]
fn missing_during_the_wait_of_a_rate_limit_fails_without_a_request() -> TestResult {
    let fixture = with_a_copy()?;
    log_calls(&fixture, DAY, &[("o/a", 5)])?;
    fs::write(fixture.root.join("broken"), "r 429\n")?;
    let refused = run(&fixture, &["refresh", "--repo", "o/r"])?;
    assert_eq!(refused.status.code(), Some(1));
    let requests = fixture.requests();

    let out = run(&fixture, &["refresh", "--missing", "--day", DAY])?;

    assert_eq!(out.status.code(), Some(1));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("rate limit: no request before "), "{error}");
    assert_eq!(fixture.requests(), requests);
    assert!(!has_store(&fixture, "o/a"));
    Ok(())
}

#[test]
fn missing_without_a_repository_over_the_limit_says_so_and_asks_nothing() -> TestResult {
    let fixture = Fixture::new()?;
    for calls in [0, 4] {
        if calls > 0 {
            log_calls(&fixture, DAY, &[("o/a", calls)])?;
        }
        let out = run(&fixture, &["refresh", "--missing", "--day", DAY])?;
        assert_eq!(out.status.code(), Some(0), "{calls}");
        assert_eq!(
            String::from_utf8(out.stdout)?,
            "nothing to create: no repository without a copy had 5 calls on 2026-01-15 (UTC)\n"
        );
    }
    assert_eq!(fixture.requests(), Vec::<String>::new());
    Ok(())
}

#[test]
fn missing_reads_the_log_of_the_day_or_of_today() -> TestResult {
    let fixture = with_a_copy()?;
    let report = run(&fixture, &["report", "--json"])?;
    let report: Value = serde_json::from_slice(&report.stdout)?;
    let today = report["day"].as_str().ok_or("no day")?.to_owned();
    log_calls(&fixture, DAY, &[("o/a", 5)])?;
    log_calls(&fixture, &today, &[("o/c", 5)])?;

    let out = run(&fixture, &["refresh", "--missing"])?;
    assert_eq!(named(&out), ["o/c"]);
    let out = run(&fixture, &["refresh", "--missing", "--day", DAY])?;
    assert_eq!(named(&out), ["o/a"]);
    Ok(())
}

#[test]
fn missing_with_an_invalid_day_or_an_excluded_option_exits_2() -> TestResult {
    let fixture = Fixture::new()?;
    for args in [
        &["--missing", "--day", "2026-02-30"][..],
        &["--missing", "--repo", "o/r"],
        &["--missing", "--full"],
        &["--day", DAY],
        &["--day", DAY, "--repo", "o/r"],
    ] {
        let out = run(&fixture, &[&["refresh"], args].concat())?;
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    assert_eq!(fixture.requests(), Vec::<String>::new());
    Ok(())
}

#[test]
fn missing_as_json_follows_its_schema() -> TestResult {
    let fixture = with_a_copy()?;
    log_calls(&fixture, DAY, &[("o/gone", 7), ("o/a", 6), ("p/x", 5)])?;
    fs::write(fixture.root.join("broken"), "gone 404\n")?;

    let out = run(&fixture, &["refresh", "--missing", "--day", DAY, "--json"])?;

    assert_eq!(out.status.code(), Some(1));
    assert_eq!(without_first_sync(&out.stderr), "");
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../schema/refresh-missing.schema.json"
    ))?;
    check(&answer, &schema)?;
    assert_eq!(answer["created"][0]["repo"], "o/a");
    assert_eq!(answer["created"][0]["calls"], 6);
    assert!(answer["created"][0]["rest_calls"].as_u64() > Some(0));
    assert!(answer["created"][0]["graphql_points"].as_u64() > Some(0));
    assert_eq!(answer["skipped"], json!([{ "repo": "p/x", "calls": 5 }]));
    assert_eq!(answer["failed"][0]["repo"], "o/gone");
    assert_eq!(answer["failed"][0]["calls"], 7);
    assert!(answer["failed"][0]["error"].is_string());
    Ok(())
}
