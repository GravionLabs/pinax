use std::fmt::Write as _;
use std::process::{Command, Output};

/// The general help and the help of each command, as `tests/help.txt` keeps
/// them; `site/tests/docs.spec.ts` reads the names and options from that file.
const HELP: &[&str] = &[
    "",
    "list",
    "ready",
    "blocked",
    "show",
    "tree",
    "milestone",
    "search",
    "prs",
    "refresh",
    "status",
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
];

fn pinax(args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_pinax"))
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
    assert!(out.stdout.is_empty());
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

/// After a change of a help text: `PINAX_UPDATE_HELP=1 cargo test --test cli`.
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
        let out = Command::new(env!("CARGO_BIN_EXE_pinax"))
            .args([command, "--help"])
            .current_dir(&root)
            .env("HOME", &root)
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
