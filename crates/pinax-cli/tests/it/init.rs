//! `pinax init` and `pinax config` against a fake server, a temporary home and
//! fake `gh`, `claude`, `codex`, `copilot` and `opencode`, the only programs on
//! `PATH`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

#[cfg(unix)]
use crate::common::executable;
use crate::fixture::{Fixture, check, without_first_sync};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

const PINAX: &str = env!("CARGO_BIN_EXE_pinax");

/// A fake harness: it records its calls, knows the server once it was added and
/// fails to add it next to a file `<itself>.broken`. As Claude Code, a `claude`
/// that adds without `--scope user` knows it only in the directory of the call.
/// Its `mcp add --help` and `mcp list` are those `OpenCode` needs.
#[cfg(unix)]
const HARNESS: &str = r#"#!/bin/sh
echo "$*" >> "$0.calls"
if [ "$3" = --help ]; then echo "--url --env" >&2; exit; fi
if [ "$2" = list ]; then
  if [ -f "$0.added" ]; then echo "●  ✓ pinax connected"; fi
  exit
fi
if [ "$2" = get ]; then
  if [ -f "$0.added" ]; then exit; fi
  [ -f "$0.local" ] && read -r directory < "$0.local" && [ "$directory" = "$(pwd -P)" ]
  exit
fi
if [ -f "$0.broken" ]; then echo "harness broke" >&2; exit 3; fi
case "$0" in
  *claude) if [ "$3" != --scope ]; then pwd -P > "$0.local"; exit; fi ;;
esac
: > "$0.added"
"#;

// `cmd` loses its place at a label in a file with LF endings or with characters
// outside ASCII: it is written with CRLF, and the bullet of `mcp list` is in a
// file of its own.
#[cfg(windows)]
const HARNESS: &str = r#"@echo off
echo %*>>"%~f0.calls"
if "%3"=="--help" goto help
if "%2"=="list" goto list
if "%2"=="get" goto get
if exist "%~f0.broken" (echo harness broke 1>&2& exit /b 3)
if /i not "%~n0"=="claude" goto user
if "%3"=="--scope" goto user
cd > "%~f0.local"
exit /b 0
:user
type nul > "%~f0.added"
exit /b 0
:help
echo --url --env
exit /b 0
:list
if exist "%~f0.added" type "%~f0.listing"
exit /b 0
:get
if exist "%~f0.added" exit /b 0
if not exist "%~f0.local" exit /b 1
set /p directory=<"%~f0.local"
if /i "%directory%"=="%CD%" exit /b 0
exit /b 1
"#;

struct Machine(Fixture);

impl Machine {
    fn new() -> Result<Self, Box<dyn Error>> {
        let fixture = Fixture::new()?;
        let bin = fixture.root.join("bin");
        fs::create_dir_all(&bin)?;
        let suffix = std::env::consts::EXE_SUFFIX;
        let fake = Path::new(PINAX)
            .with_file_name("examples")
            .join(format!("fake_gh{suffix}"));
        let gh = bin.join(format!("gh{suffix}"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(fake, gh)?;
        #[cfg(not(unix))]
        fs::copy(fake, gh)?;
        Ok(Self(fixture))
    }

    fn harness_file(&self, name: &str) -> PathBuf {
        let extension = if cfg!(windows) { ".cmd" } else { "" };
        self.0.root.join("bin").join(format!("{name}{extension}"))
    }

    /// Puts the fake harness `name` on `PATH`.
    fn harness(&self, name: &str) -> TestResult {
        let file = self.harness_file(name);
        #[cfg(windows)]
        {
            fs::write(&file, HARNESS.replace('\n', "\r\n"))?;
            fs::write(self.beside(name, ".listing"), "• pinax connected\r\n")?;
        }
        #[cfg(unix)]
        {
            executable(&file, HARNESS)?;
        }
        Ok(())
    }

    fn beside(&self, name: &str, what: &str) -> PathBuf {
        let mut file = self.harness_file(name).into_os_string();
        file.push(what);
        file.into()
    }

    fn calls(&self, name: &str) -> Vec<String> {
        fs::read_to_string(self.beside(name, ".calls"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_owned())
            .collect()
    }

    /// The calls of `name` that add the server.
    fn added(&self, name: &str) -> Vec<String> {
        self.calls(name)
            .into_iter()
            .filter(|call| call.starts_with("mcp add") && !call.ends_with("--help"))
            .collect()
    }

    fn wrapper(&self) -> PathBuf {
        if cfg!(windows) {
            self.0.root.join("pinax").join("bin").join("gh.exe")
        } else {
            self.0.root.join(".local").join("bin").join("gh")
        }
    }

    fn config_file(&self) -> PathBuf {
        self.0.root.join("config").join("pinax").join("config.toml")
    }

    fn pinax(&self, args: &[&str]) -> std::io::Result<Output> {
        self.0
            .command(PINAX)
            .args(args)
            .env("PATH", self.0.root.join("bin"))
            .env("XDG_CONFIG_HOME", self.0.root.join("config"))
            .env("APPDATA", self.0.root.join("config"))
            .output()
    }

    /// The output of a command that has to succeed.
    fn text(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.pinax(args)?;
        assert_eq!(without_first_sync(&out.stderr), "", "{args:?}");
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        Ok(String::from_utf8(out.stdout)?)
    }

    /// The JSON of a command, checked against the schema `name`.
    fn json(&self, name: &str, args: &[&str]) -> Result<Value, Box<dyn Error>> {
        let value: Value = serde_json::from_str(&self.text(&[args, &["--json"]].concat())?)?;
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../schema")
            .join(format!("{name}.schema.json"));
        check(&value, &serde_json::from_str(&fs::read_to_string(file)?)?)?;
        Ok(value)
    }
}

const INIT: [&str; 3] = ["init", "--repo", "o/r"];

/// The value of `field` of each registration.
fn each(done: &Value, field: &str) -> Vec<String> {
    done["mcp"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|one| one[field].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn init_without_a_terminal_syncs_and_only_prints_the_commands() -> TestResult {
    let machine = Machine::new()?;
    for harness in ["claude", "codex", "opencode"] {
        machine.harness(harness)?;
    }

    let done = machine.json("init", &INIT)?;

    assert_eq!(done["repository"], "github.com/o/r");
    assert_eq!(done["sync"]["outcome"], "full");
    assert_eq!(done["wrapper"]["state"], "manual");
    assert_eq!(done["wrapper"]["commands"], json!(["pinax setup-wrapper"]));
    assert_eq!(
        done["mcp"][0]["commands"],
        json!(["claude mcp add pinax -- pinax mcp --repo github.com/o/r"])
    );
    assert_eq!(
        done["mcp"][1]["commands"],
        json!(["codex mcp add pinax -- pinax mcp --repo github.com/o/r"])
    );
    let opencode = done["mcp"][2]["commands"][0].as_str().unwrap_or_default();
    assert!(
        opencode.contains(r#"["pinax","mcp","--repo","github.com/o/r"]"#),
        "{opencode}"
    );
    let text = machine.text(&INIT)?;
    assert!(text.contains("    pinax setup-wrapper\n"), "{text}");
    for harness in ["claude", "codex", "opencode"] {
        assert_eq!(machine.calls(harness), Vec::<String>::new(), "{harness}");
    }
    assert!(!machine.wrapper().exists());
    assert!(!machine.config_file().exists());
    assert_eq!(fs::read_dir(machine.0.root.join("work"))?.count(), 0);
    assert_eq!(machine.0.writes(), Vec::<String>::new());
    Ok(())
}

#[test]
fn init_with_both_flags_installs_once() -> TestResult {
    let machine = Machine::new()?;
    machine.harness("claude")?;
    machine.harness("codex")?;
    let args = [&INIT[..], &["--wrapper", "--mcp"]].concat();

    let first = machine.json("init", &args)?;
    assert_eq!(first["wrapper"]["state"], "installed");
    assert!(machine.wrapper().is_file());
    let states = |done: &Value| {
        done["mcp"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|one| one["state"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(states(&first), ["installed", "installed"]);

    let second = machine.json("init", &args)?;
    assert_eq!(second["wrapper"]["state"], "present");
    assert_eq!(states(&second), ["present", "present"]);
    for harness in ["claude", "codex"] {
        let added: Vec<_> = machine
            .calls(harness)
            .into_iter()
            .filter(|call| call.starts_with("mcp add"))
            .collect();
        assert_eq!(added, ["mcp add pinax -- pinax mcp --repo github.com/o/r"]);
    }
    Ok(())
}

#[test]
fn init_global_registers_for_the_user_without_the_repository() -> TestResult {
    let machine = Machine::new()?;
    for harness in ["claude", "codex"] {
        machine.harness(harness)?;
    }
    let args = [&INIT[..], &["--mcp", "--global"]].concat();

    let done = machine.json("init", &args)?;

    assert_eq!(each(&done, "state"), ["installed", "installed"]);
    assert_eq!(
        machine.added("claude"),
        ["mcp add --scope user pinax -- pinax mcp"]
    );
    assert_eq!(machine.added("codex"), ["mcp add pinax -- pinax mcp"]);
    Ok(())
}

#[test]
fn init_global_adds_the_user_registration_beside_one_of_the_project() -> TestResult {
    let machine = Machine::new()?;
    machine.harness("claude")?;
    let project = [&INIT[..], &["--mcp"]].concat();
    let global = [&INIT[..], &["--mcp", "-g"]].concat();
    assert_eq!(
        each(&machine.json("init", &project)?, "state"),
        ["installed"]
    );
    assert_eq!(each(&machine.json("init", &project)?, "state"), ["present"]);

    let first = machine.json("init", &global)?;
    let second = machine.json("init", &global)?;

    assert_eq!(each(&first, "state"), ["installed"]);
    assert_eq!(each(&second, "state"), ["present"]);
    assert_eq!(
        machine.added("claude"),
        [
            "mcp add pinax -- pinax mcp --repo github.com/o/r",
            "mcp add --scope user pinax -- pinax mcp"
        ]
    );
    Ok(())
}

#[test]
fn init_global_prints_the_commands_of_the_user_scope() -> TestResult {
    let machine = Machine::new()?;

    let done = machine.json("init", &[&INIT[..], &["--global"]].concat())?;

    assert_eq!(
        each(&done, "harness"),
        ["claude", "codex", "copilot", "opencode"]
    );
    assert_eq!(
        done["mcp"][0]["commands"],
        json!(["claude mcp add --scope user pinax -- pinax mcp"])
    );
    assert_eq!(
        done["mcp"][2]["commands"],
        json!(["copilot mcp add pinax -- pinax mcp"])
    );
    let opencode = done["mcp"][3]["commands"][0].as_str().unwrap_or_default();
    assert!(
        opencode.starts_with("# in ~/.config/opencode/opencode.json\n"),
        "{opencode}"
    );
    assert!(opencode.contains(r#"["pinax","mcp"]"#), "{opencode}");
    Ok(())
}

#[test]
fn init_registers_with_the_named_harnesses_only() -> TestResult {
    let machine = Machine::new()?;
    for harness in ["claude", "codex"] {
        machine.harness(harness)?;
    }
    let init = [&INIT[..], &["--mcp", "--harness"]].concat();

    let one = machine.json("init", &[&init[..], &["codex"]].concat())?;
    assert_eq!(each(&one, "harness"), ["codex"]);
    assert_eq!(each(&one, "state"), ["installed"]);
    assert_eq!(machine.calls("claude"), Vec::<String>::new());

    // `copilot` is not on PATH: its command is printed.
    let several = machine.json(
        "init",
        &[&init[..], &["copilot,claude", "--harness", "codex"]].concat(),
    )?;
    assert_eq!(each(&several, "harness"), ["claude", "codex", "copilot"]);
    assert_eq!(each(&several, "state"), ["installed", "present", "manual"]);
    assert_eq!(
        several["mcp"][2]["commands"],
        json!(["copilot mcp add pinax -- pinax mcp --repo github.com/o/r"])
    );

    let unknown = machine.pinax(&[&init[..], &["claude,vim"]].concat())?;
    assert_eq!(unknown.status.code(), Some(2));
    assert_eq!(unknown.stdout, Vec::<u8>::new());
    let said = String::from_utf8_lossy(&unknown.stderr);
    assert!(said.contains("vim"), "{said}");
    Ok(())
}

#[test]
fn init_registers_copilot_and_opencode_once() -> TestResult {
    let machine = Machine::new()?;
    for harness in ["copilot", "opencode"] {
        machine.harness(harness)?;
    }
    let args = [&INIT[..], &["--mcp"]].concat();

    let first = machine.json("init", &args)?;
    let second = machine.json("init", &args)?;

    assert_eq!(each(&first, "state"), ["installed", "installed"]);
    assert_eq!(each(&second, "state"), ["present", "present"]);
    for harness in ["copilot", "opencode"] {
        assert_eq!(
            machine.added(harness),
            ["mcp add pinax -- pinax mcp --repo github.com/o/r"],
            "{harness}"
        );
    }
    Ok(())
}

#[test]
fn a_failing_harness_is_reported_and_the_sync_stays() -> TestResult {
    let machine = Machine::new()?;
    machine.harness("claude")?;
    fs::write(machine.beside("claude", ".broken"), "")?;

    let done = machine.json("init", &[&INIT[..], &["--mcp"]].concat())?;

    assert_eq!(done["mcp"][0]["state"], "failed");
    let message = done["mcp"][0]["message"].as_str().unwrap_or_default();
    assert!(message.contains("harness broke"), "{message}");
    assert_eq!(
        done["mcp"][0]["commands"],
        json!(["claude mcp add pinax -- pinax mcp --repo github.com/o/r"])
    );
    assert_eq!(done["wrapper"]["state"], "manual");
    let status: Value =
        serde_json::from_str(&machine.text(&["status", "--repo", "o/r", "--json"])?)?;
    assert!(status["last_full_resync"].is_string());
    Ok(())
}

#[test]
fn init_refuses_an_unknown_account_and_names_how_to_keep_a_known_one() -> TestResult {
    let machine = Machine::new()?;

    let refused = machine.pinax(&[&INIT[..], &["--account", "nobody", "--mcp"]].concat())?;
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(refused.stdout, Vec::<u8>::new());

    // The fake server knows only one token, the fake gh prints another.
    let known = machine.pinax(&[&INIT[..], &["--account", "jdoe"]].concat())?;
    let message = String::from_utf8_lossy(&known.stderr);
    assert!(message.contains("401"), "{message}");
    assert!(!message.contains("gho_login1"), "{message}");
    Ok(())
}

#[test]
fn init_whose_first_sync_fails_leaves_no_store() -> TestResult {
    let machine = Machine::new()?;
    fs::write(machine.0.root.join("broken"), "r 404\n")?;

    let out = machine.pinax(&INIT)?;

    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("404"));
    assert!(!machine.0.root.join("pinax/github.com/o/r").exists());
    Ok(())
}

#[test]
fn config_creates_the_file_and_keeps_what_it_holds() -> TestResult {
    let machine = Machine::new()?;
    let file = machine.config_file();

    assert_eq!(machine.text(&["config", "list"])?, "");
    machine.json("config", &["config", "unset", "max-age"])?;
    assert!(!file.exists());

    machine.text(&["config", "set", "accounts.github.com/o", "jdoe"])?;
    assert_eq!(
        fs::read_to_string(&file)?,
        "[accounts]\n\"github.com/o\" = \"jdoe\"\n"
    );
    let kept = "# mine\n[accounts]\n\"github.com/o\" = \"jdoe\" # work\n";
    fs::write(&file, kept)?;

    let set = machine.json("config", &["config", "set", "max-age", "60"])?;
    assert_eq!(set["settings"], json!([{ "key": "max-age", "value": 60 }]));
    let listed = machine.json("config", &["config", "list"])?;
    assert_eq!(
        listed["settings"],
        json!([
            { "key": "max-age", "value": 60 },
            { "key": "accounts.github.com/o", "value": "jdoe" },
        ])
    );
    assert_eq!(machine.text(&["config", "get", "max-age"])?, "60\n");
    assert_eq!(
        machine.text(&["config", "list"])?,
        "max-age = 60\naccounts.github.com/o = jdoe\n"
    );

    let unset = machine.json("config", &["config", "unset", "max-age"])?;
    assert_eq!(
        unset["settings"],
        json!([{ "key": "max-age", "value": null }])
    );
    assert_eq!(fs::read_to_string(&file)?, kept);
    let path = machine.json("config", &["config", "path"])?;
    assert_eq!(path["path"].as_str().map(PathBuf::from), Some(file));
    Ok(())
}

#[test]
fn config_refuses_what_it_cannot_set() -> TestResult {
    let machine = Machine::new()?;
    for (args, message) in [
        (&["get", "max-age"][..], "max-age is not set"),
        (&["get", "color"], "unknown key"),
        (&["set", "color", "red"], "unknown key"),
        (&["unset", "accounts"], "unknown key"),
        (&["set", "max-age", "soon"], "invalid value"),
        (
            &["set", "accounts.github.com", "nobody"],
            "no token for the account \"nobody\"",
        ),
    ] {
        let out = machine.pinax(&[&["config"], args].concat())?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains(message), "{args:?}: {said}");
    }
    assert!(!machine.config_file().exists());
    Ok(())
}

#[test]
fn a_query_without_max_age_uses_the_one_of_the_file() -> TestResult {
    let machine = Machine::new()?;
    let ready = ["ready", "--repo", "o/r"];
    machine.text(&ready)?;
    let first = machine.0.requests().len();
    machine.text(&ready)?;
    assert_eq!(machine.0.requests().len(), first, "30 s without a file");

    machine.text(&["config", "set", "max-age", "0"])?;
    machine.text(&ready)?;
    let second = machine.0.requests().len();
    assert!(second > first);

    machine.text(&[&ready[..], &["--max-age", "3600"]].concat())?;
    assert_eq!(machine.0.requests().len(), second, "the flag wins");
    Ok(())
}
