//! A stand-in for the real `gh` in the tests of the wrapper; `cargo test`
//! builds it. It records each call in `FAKE_GH_CALLS` and reads `api` routes
//! from the fake server at `FAKE_GH_SERVER`, printing like `gh`.

use std::error::Error;
use std::fs::OpenOptions;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::process::ExitCode;

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(calls) = std::env::var_os("FAKE_GH_CALLS") {
        let mut file = OpenOptions::new().create(true).append(true).open(calls)?;
        writeln!(file, "{}", serde_json::to_string(&args)?)?;
    }
    let mut stdout = std::io::stdout();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--version"] => writeln!(stdout, "gh version 9.9.9")?,
        ["auth", "token", .., "--user", "nobody"] => {
            eprintln!("no oauth token found for nobody");
            return Ok(ExitCode::FAILURE);
        }
        ["auth", "token", ..] => writeln!(stdout, "gho_login1")?,
        _ if std::env::var_os("FAKE_GH_FAIL").is_some() => {
            eprintln!("boom");
            return Ok(ExitCode::from(7));
        }
        ["issue", "create", ..] => writeln!(stdout, "https://github.com/o/r/issues/42")?,
        // What `gh pr create` prints when it is not told to open a browser.
        ["pr", "create", ..] if std::env::var_os("FAKE_GH_PULL").is_some() => {
            writeln!(stdout, "{}", std::env::var("FAKE_GH_PULL")?)?;
        }
        // `--delete-branch` leaves the branch it deletes.
        ["pr", "merge", ..] if args.iter().any(|arg| arg == "--delete-branch") => {
            let status = std::process::Command::new("git")
                .args(["symbolic-ref", "HEAD", "refs/heads/main"])
                .status()?;
            writeln!(stdout, "write ok")?;
            return Ok(ExitCode::from(u8::from(!status.success())));
        }
        ["fail"] => {
            eprintln!("boom");
            return Ok(ExitCode::from(7));
        }
        // A shell alias: the real `gh` starts `gh` again in a child shell.
        ["co"] => {
            let status = std::process::Command::new("/bin/sh")
                .args(["-c", "gh pr view 1"])
                .status()?;
            return Ok(ExitCode::from(u8::from(!status.success())));
        }
        ["api", "graphql", ..] => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            write!(stdout, "graphql {input}")?;
        }
        ["api", route, rest @ ..]
            if !route.starts_with('-') && !rest.iter().any(|arg| *arg == "-X" || *arg == "-f") =>
        {
            return read(route, rest);
        }
        _ => writeln!(stdout, "write ok")?,
    }
    Ok(ExitCode::SUCCESS)
}

fn read(route: &str, rest: &[&str]) -> Result<ExitCode, Box<dyn Error>> {
    let include = rest.contains(&"-i");
    let condition = rest
        .iter()
        .find_map(|arg| arg.strip_prefix("If-None-Match: "))
        .unwrap_or_default();
    let mut stream = TcpStream::connect(std::env::var("FAKE_GH_SERVER")?)?;
    write!(stream, "{route}\n{condition}\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    let mut parts = answer.splitn(4, '\n');
    let (Some(status), Some(etag), Some(link), Some(body)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("a broken answer of the fake server".into());
    };
    let mut stdout = std::io::stdout();
    if include {
        write!(stdout, "HTTP/2.0 {status}\nEtag: {etag}\r\n")?;
        if !link.is_empty() {
            write!(stdout, "Link: {link}\r\n")?;
        }
        write!(stdout, "\r\n")?;
    }
    if status.starts_with("304") {
        eprintln!("gh: HTTP 304");
        return Ok(ExitCode::FAILURE);
    }
    write!(stdout, "{body}")?;
    if status.starts_with(['4', '5']) {
        let (code, text) = status.split_once(' ').unwrap_or((status, ""));
        eprintln!("gh: {text} (HTTP {code})");
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}
