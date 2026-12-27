mod config;
mod init;
mod mcp;
mod mirror;
mod missing;
mod refresh_owner;
mod since;

use std::ffi::OsString;
use std::io::{ErrorKind, Write as _};
use std::path::Path;
use std::process::ExitCode;

use pinax::wrapper;

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_default();
    let args: Vec<OsString> = args.collect();
    // A copy or link named `gh` is the wrapper itself.
    if is_gh(Path::new(&program)) || std::env::current_exe().is_ok_and(|file| is_gh(&file)) {
        run_gh(&args);
    }
    match args.split_first() {
        // Before clap: every argument of `gh`, `--help` too, is its own.
        Some((command, rest)) if command == "gh" => run_gh(rest),
        _ => mirror::run(&args),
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
