mod config;
mod init;
mod mcp;
mod mirror;

use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pinax::{report, wrapper};

const USAGE: &str = "usage: pinax --version
       pinax ready [--labeled-ready] [--milestone <title>]
             [--repo [host/]owner/repo] [--account <name>] [--max-age <s>] [--json]
       pinax list [--state open|closed|all] [--limit <n>]
             [--repo [host/]owner/repo] [--account <name>] [--max-age <s>] [--json]
       pinax search <terms>... [--fts] [--state open|closed|all] [--limit <n>]
             [--repo [host/]owner/repo] [--account <name>] [--max-age <s>] [--json]
       pinax prs [--state open|closed|merged|all] [--limit <n>]
             [--repo [host/]owner/repo] [--account <name>] [--max-age <s>] [--json]
       pinax blocked|show <nr>|tree <nr>|milestone [<title>]
             [--repo [host/]owner/repo] [--account <name>] [--max-age <s>] [--json]
       pinax refresh [--full] [--repo [host/]owner/repo] [--account <name>] [--json]
       pinax status [--repo [host/]owner/repo] [--json]
       pinax mcp [--repo [host/]owner/repo] [--account <name>]
       pinax init [--repo [host/]owner/repo] [--account <name>]
             [--wrapper] [--mcp] [-g|--global] [--json]
             [--harness claude|codex|copilot|opencode[,...]]
       pinax config list [--json]
       pinax config get <key> [--json]
       pinax config set <key> <value> [--json]
       pinax config unset <key> [--json]
       pinax config path [--json]
       pinax gh [<gh argument>...]
       pinax report [--day <YYYY-MM-DD>] [--json]
       pinax setup-wrapper|remove-wrapper|wrapper-status [--dir <dir>]";

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_default();
    let args: Vec<OsString> = args.collect();
    // A copy or link named `gh` is the wrapper itself.
    if is_gh(Path::new(&program)) || std::env::current_exe().is_ok_and(|file| is_gh(&file)) {
        run_gh(&args);
    }
    match args.split_first() {
        Some((command, rest)) if command == "gh" => run_gh(rest),
        Some((command, [])) if command == "--version" || command == "-V" => {
            println!("pinax {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some((command, rest)) if command == "report" => report_command(rest),
        Some((command, _)) if mirror::is_command(command) => mirror::run(&args),
        Some((command, rest)) => wrapper_command(command, rest),
        None => usage(),
    }
}

fn is_gh(program: &Path) -> bool {
    program
        .file_stem()
        .is_some_and(|name| name.eq_ignore_ascii_case("gh"))
}

/// The exit code of `gh` may be any number, which `ExitCode` cannot hold.
fn run_gh(args: &[OsString]) -> ! {
    std::process::exit(wrapper::run_in(args, &mirror::Process))
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn report_command(mut rest: &[OsString]) -> ExitCode {
    let mut day = None;
    let mut json = false;
    loop {
        match rest {
            [] => break,
            [flag, tail @ ..] if flag == "--json" => {
                json = true;
                rest = tail;
            }
            [flag, value, tail @ ..] if flag == "--day" && day.is_none() => {
                day = Some(value.to_string_lossy());
                rest = tail;
            }
            _ => return usage(),
        }
    }
    let report = match report::report(day.as_deref()) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("pinax: {error}");
            return match error {
                report::Error::NotADate(_) => ExitCode::from(2),
                report::Error::Io(_) => ExitCode::FAILURE,
            };
        }
    };
    let text = if json {
        report.to_json().map(|json| json + "\n")
    } else {
        Ok(report.to_string())
    };
    print(text.map_err(std::io::Error::from))
}

/// Writes the answer of a command to stdout.
fn print(text: std::io::Result<String>) -> ExitCode {
    let written = text.and_then(|text| std::io::stdout().write_all(text.as_bytes()));
    match written {
        // A reader such as `head` may stop early.
        Err(error) if error.kind() != ErrorKind::BrokenPipe => {
            eprintln!("pinax: {error}");
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    }
}

fn wrapper_command(command: &OsStr, rest: &[OsString]) -> ExitCode {
    let action: fn(&Path) -> Result<String, String> = match command.to_str() {
        Some("setup-wrapper") => wrapper::setup,
        Some("remove-wrapper") => wrapper::remove,
        Some("wrapper-status") => |directory| Ok(wrapper::status(directory)),
        _ => return usage(),
    };
    let directory: Option<PathBuf> = match rest {
        [] => wrapper::default_directory(),
        [flag, directory] if flag == "--dir" => std::path::absolute(directory).ok(),
        _ => return usage(),
    };
    let result = directory
        .ok_or_else(|| "no directory for the wrapper: name one with --dir".to_owned())
        .and_then(|directory| action(&directory));
    match result {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("pinax: {reason}");
            ExitCode::FAILURE
        }
    }
}
