//! The log of the wrapper: one tab-separated line per call in
//! `${XDG_STATE_HOME:-~/.local/state}/gh-calls/<UTC day>.tsv`, with the
//! columns of `github-quota`: time, parent, grandparent, cwd, run, agent,
//! token, method, call and cache. A `gh issue|pr view|list` call the mirror did
//! not answer and a `gh api` GET the `ETag` cache did not answer have an 11th
//! column, the reason.
//!
//! `errors.log` beside them is one file for all days: one line per write that
//! could not be marked stale, its time first. [`prune`] removes its old lines.
//!
//! It holds no token, header or field value: only the command words, the API
//! route, the operation name of a GraphQL query and the kind of token. A log that cannot be written is skipped.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::state_home;
use crate::report::is_time;
use crate::sync::{LOGIN, rfc3339, variable_kind};

const RETENTION: Duration = Duration::from_hours(14 * 24);
const ERRORS: &str = "errors.log";
/// The most bytes of a query file that are read for its name.
const QUERY_LIMIT: u64 = 1 << 20;

pub(super) fn directory() -> Option<PathBuf> {
    state_home().map(|state| state.join("gh-calls"))
}

/// The line of a call without its last column.
pub(super) fn line(args: &[OsString]) -> String {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let (method, call) = method_and_call(&args);
    let variable = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
    let token = match variable("GH_TOKEN").or_else(|| variable("GITHUB_TOKEN")) {
        None => LOGIN,
        Some(token) => variable_kind(&token.to_string_lossy()),
    };
    let agent = if variable("CLAUDECODE").is_some() {
        "claude"
    } else if variable("OPENCODE").is_some() {
        "opencode"
    } else {
        "-"
    };
    let run =
        variable("DELIVER_RUN").map_or_else(String::new, |run| run.to_string_lossy().into_owned());
    let (parent, grandparent) = parents();
    let columns = [
        rfc3339(SystemTime::now()),
        parent,
        grandparent,
        working_directory(),
        run,
        agent.to_owned(),
        token.to_owned(),
        method,
        call,
    ];
    columns.map(|value| column(&value)).join("\t")
}

fn column(value: &str) -> String {
    if value.is_empty() {
        "-".to_owned()
    } else {
        value.replace(['\t', '\n', '\r'], " ")
    }
}

/// Appends the line with its cache column and, for a read the mirror or the
/// cache did not answer, the reason.
pub(super) fn append(line: &str, cache: &str, reason: Option<&str>) {
    let Some(directory) = directory() else { return };
    // The day of the file is the day of the line.
    let Some(day) = line.get(..10) else { return };
    let _ = fs::create_dir_all(&directory);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(format!("{day}.tsv")));
    if let Ok(mut file) = file {
        // One write, so lines of parallel calls do not mix.
        let reason = reason.map_or_else(String::new, |reason| format!("\t{reason}"));
        let _ = file.write_all(format!("{line}\t{cache}{reason}\n").as_bytes());
    }
}

/// Appends `<time>\t<message>` to `errors.log`, on one line. Like the call log,
/// a file that cannot be written is skipped.
pub(super) fn append_error(message: &str) {
    let Some(directory) = directory() else { return };
    let _ = fs::create_dir_all(&directory);
    // Not append only: Windows locks no such file.
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(directory.join(ERRORS));
    if let Ok(mut file) = file {
        let line = error_line(&rfc3339(SystemTime::now()), message);
        // Not while the old lines are removed. A lock that fails loses nothing.
        let _ = file.lock();
        let _ = file.write_all(line.as_bytes());
    }
}

/// A line of `errors.log`; a message of several lines, as of an SQL error, would
/// have lines without a time.
fn error_line(time: &str, message: &str) -> String {
    format!("{time}\t{}\n", message.replace(['\n', '\r'], " "))
}

/// `errors.log` of `directory`, empty when there is none.
pub(super) fn read_errors(directory: &Path) -> io::Result<String> {
    let mut file = match fs::File::open(directory.join(ERRORS)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error),
    };
    // Not in the middle of a pruning.
    let _ = file.lock_shared();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Removes the lines of `errors.log` whose time is before `cutoff`; a line
/// without a time stays. In place under the lock, so that a line appended at the
/// same time is not lost with a replaced file.
fn prune_errors(path: &Path, cutoff: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    file.lock()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let old = |line: &[u8]| {
        line.split(|&byte| byte == b'\t')
            .next()
            .and_then(|time| std::str::from_utf8(time).ok())
            .is_some_and(|time| is_time(time) && time < cutoff)
    };
    let kept: Vec<u8> = bytes
        .split_inclusive(|&byte| byte == b'\n')
        .filter(|line| !old(line))
        .flatten()
        .copied()
        .collect();
    if kept.len() == bytes.len() {
        return Ok(());
    }
    file.rewind()?;
    file.write_all(&kept)?;
    file.set_len(kept.len() as u64)
}

/// Removes the daily files of the call log older than 14 days, and the lines of
/// that age of `errors.log`.
pub(super) fn prune(now: SystemTime) {
    if let Some(directory) = directory() {
        prune_in(&directory, now);
    }
}

/// Removes the daily files older than 14 days in `directory`, and the lines of
/// that age of its `errors.log`, if it has one.
pub(super) fn prune_in(directory: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let Some(cutoff) = now.checked_sub(RETENTION).map(rfc3339) else {
        return;
    };
    let _ = prune_errors(&directory.join(ERRORS), &cutoff);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let day = name.to_str().and_then(|name| name.strip_suffix(".tsv"));
        let is_day = day.is_some_and(|day| {
            day.len() == 10 && day.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        });
        if is_day && day < cutoff.get(..10) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The method of an `api` call (else `-`) and the call: at most two command
/// words, or `api <route>` without its query string.
pub(super) fn method_and_call(args: &[&str]) -> (String, String) {
    let Some((&"api", rest)) = args.split_first() else {
        let call = match args {
            [first @ ("--version" | "--help" | "-h"), ..] => (*first).to_owned(),
            [] => String::new(),
            [first, ..] if first.is_empty() || first.starts_with('-') => String::new(),
            [first, second, ..] if !second.is_empty() && !second.starts_with('-') => {
                format!("{first} {second}")
            }
            [first, ..] => (*first).to_owned(),
        };
        return ("-".to_owned(), call);
    };
    let mut method = None;
    let mut route = "";
    let mut fields = false;
    // The `query` field: its value and whether `-F` typed it (`@file` reads).
    let mut query: Option<(bool, &str)> = None;
    let mut input = false;
    let mut rest = rest.iter();
    while let Some(&arg) = rest.next() {
        match arg {
            "-X" | "--method" => method = Some(rest.next().copied().unwrap_or_default()),
            "-f" | "-F" | "--field" | "--raw-field" => {
                fields = true;
                let typed = matches!(arg, "-F" | "--field");
                query = query_field(typed, rest.next().copied()).or(query);
            }
            "--input" => {
                fields = true;
                input = true;
                rest.next();
            }
            "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--hostname" | "--cache"
            | "-p" | "--preview" => {
                rest.next();
            }
            _ if arg.starts_with("-X") => method = arg.strip_prefix("-X"),
            _ if arg.starts_with("--method=") => method = arg.strip_prefix("--method="),
            _ if arg.starts_with("--input=") => {
                fields = true;
                input = true;
            }
            _ if ["-f", "-F", "--field=", "--raw-field="]
                .iter()
                .any(|flag| arg.starts_with(flag)) =>
            {
                fields = true;
                let typed = arg.starts_with("-F") || arg.starts_with("--field=");
                let value = ["--field=", "--raw-field="]
                    .iter()
                    .find_map(|flag| arg.strip_prefix(flag))
                    .or_else(|| arg.get(2..).map(|v| v.strip_prefix('=').unwrap_or(v)));
                query = query_field(typed, value).or(query);
            }
            _ if arg.starts_with('-') => {}
            _ if route.is_empty() => route = arg,
            _ => {}
        }
    }
    let route = route.split('?').next().unwrap_or_default();
    let method = match method {
        _ if route == "graphql" => "POST",
        Some(method) if !method.is_empty() && method.bytes().all(|b| b.is_ascii_alphabetic()) => {
            method
        }
        Some(_) => "?",
        None if fields => "POST",
        None => "GET",
    };
    let call = if route.is_empty() {
        "api".to_owned()
    } else {
        format!("api {route}")
    };
    let name = match query {
        Some((typed, value)) if route == "graphql" && !input => {
            query_text(typed, value).and_then(|text| operation(&text))
        }
        _ => None,
    };
    let call = name.map_or(call.clone(), |name| format!("{call} {name}"));
    (method.to_owned(), call)
}

/// The value of a `name=value` field when it is the `query` field.
fn query_field(typed: bool, field: Option<&str>) -> Option<(bool, &str)> {
    let value = field?.strip_prefix("query=")?;
    Some((typed, value))
}

/// The query text: the value, or with `-F` and `@path` the regular file. Stdin
/// and other pipes are never read, as the call needs them.
fn query_text(typed: bool, value: &str) -> Option<String> {
    let Some(path) = value.strip_prefix('@').filter(|_| typed) else {
        return Some(value.to_owned());
    };
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(QUERY_LIMIT)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// A token of a GraphQL document that matters here; strings, numbers and
/// comments are dropped, so no value can reach the log.
#[derive(PartialEq)]
enum Token<'a> {
    Name(&'a str),
    Punct(char),
    Value,
}

fn tokens(text: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        match c {
            '#' => while chars.next_if(|&(_, c)| c != '\n' && c != '\r').is_some() {},
            '"' if text[start..].starts_with("\"\"\"") => {
                // A block string ends at an unescaped `"""`.
                let bytes = text.as_bytes();
                let mut at = start + 3;
                while at < bytes.len() && !bytes[at..].starts_with(b"\"\"\"") {
                    at += if bytes[at..].starts_with(b"\\\"\"\"") {
                        4
                    } else {
                        1
                    };
                }
                let end = (at + 3).min(bytes.len());
                while chars.next_if(|&(i, _)| i < end).is_some() {}
                tokens.push(Token::Value);
            }
            '"' => {
                while let Some((_, c)) = chars.next() {
                    match c {
                        '\\' => {
                            chars.next();
                        }
                        '"' | '\n' | '\r' => break,
                        _ => {}
                    }
                }
                tokens.push(Token::Value);
            }
            c if c.is_whitespace() || c == ',' || c == '\u{feff}' => {}
            c if c.is_ascii_alphanumeric() || c == '_' => {
                let mut end = start + 1;
                while let Some((i, _)) =
                    chars.next_if(|&(_, c)| c.is_ascii_alphanumeric() || c == '_')
                {
                    end = i + 1;
                }
                // A word that starts with a digit is a number.
                tokens.push(if c.is_ascii_digit() {
                    Token::Value
                } else {
                    Token::Name(&text[start..end])
                });
            }
            c => tokens.push(Token::Punct(c)),
        }
    }
    tokens
}

/// The most root fields and characters of a name that reach the log.
const MAX_FIELDS: usize = 8;
const MAX_NAME: usize = 64;

/// The operation name of a query text, else its root fields joined by `+`
/// (`repository.issue+rateLimit`). Only names of the document are returned.
fn operation(text: &str) -> Option<String> {
    let tokens = tokens(text);
    let mut at = 0;
    while let Some(token) = tokens.get(at) {
        match token {
            Token::Name("query" | "mutation" | "subscription") => {
                if let Some(Token::Name(name)) = tokens.get(at + 1) {
                    return Some(name.chars().take(MAX_NAME).collect());
                }
                at = skip_to_selection(&tokens, at + 1);
                return root_fields(&tokens, at);
            }
            Token::Punct('{') => return root_fields(&tokens, at),
            Token::Name("fragment") => {
                at = skip_to_selection(&tokens, at + 1);
                at = skip_group(&tokens, at);
            }
            _ => return None,
        }
    }
    None
}

/// The index after the group that opens at `at` (`(`, `[` or `{`), or `at`
/// when no group opens there.
fn skip_group(tokens: &[Token], at: usize) -> usize {
    if !matches!(tokens.get(at), Some(Token::Punct('(' | '[' | '{'))) {
        return at;
    }
    let mut depth = 0_usize;
    for (index, token) in tokens.iter().enumerate().skip(at) {
        match token {
            Token::Punct('(' | '[' | '{') => depth += 1,
            Token::Punct(')' | ']' | '}') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return index + 1;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

/// The index of the `{` of the selection, after variables and directives.
fn skip_to_selection(tokens: &[Token], mut at: usize) -> usize {
    while at < tokens.len() && tokens[at] != Token::Punct('{') {
        let next = skip_group(tokens, at);
        at = if next == at { at + 1 } else { next };
    }
    at
}

/// The index after what follows a field: arguments, directives, selection.
fn skip_field_tail(tokens: &[Token], mut at: usize) -> usize {
    at = skip_group(tokens, at);
    while tokens.get(at) == Some(&Token::Punct('@')) {
        at += 2;
        at = skip_group(tokens, at);
    }
    skip_group(tokens, at)
}

/// The name of a field at `at`, behind its alias, and the index after it.
fn field_name<'a>(tokens: &[Token<'a>], at: usize) -> Option<(&'a str, usize)> {
    let Some(Token::Name(first)) = tokens.get(at) else {
        return None;
    };
    if tokens.get(at + 1) == Some(&Token::Punct(':')) {
        let Some(Token::Name(name)) = tokens.get(at + 2) else {
            return None;
        };
        return Some((name, at + 3));
    }
    Some((first, at + 1))
}

/// The root fields of the selection that opens at `at`; the first field below
/// `repository` follows it after a dot.
fn root_fields(tokens: &[Token], at: usize) -> Option<String> {
    if tokens.get(at) != Some(&Token::Punct('{')) {
        return None;
    }
    let mut at = at + 1;
    let mut names: Vec<String> = Vec::new();
    while let Some(token) = tokens.get(at) {
        if *token == Token::Punct('}') || names.len() == MAX_FIELDS {
            break;
        }
        if let Some((name, after)) = field_name(tokens, at) {
            let mut name = name.chars().take(MAX_NAME).collect::<String>();
            let selection = skip_group(tokens, after);
            let mut tail = selection;
            while tokens.get(tail) == Some(&Token::Punct('@')) {
                tail = skip_group(tokens, tail + 2);
            }
            if name == "repository"
                && tokens.get(tail) == Some(&Token::Punct('{'))
                && let Some((nested, _)) = field_name(tokens, tail + 1)
            {
                name = format!(
                    "{name}.{}",
                    nested.chars().take(MAX_NAME).collect::<String>()
                );
            }
            names.push(name);
            at = skip_field_tail(tokens, after);
        } else if *token == Token::Punct('.') {
            // A spread: `...Name`, `... on Type` or `... {`.
            while tokens.get(at) == Some(&Token::Punct('.')) {
                at += 1;
            }
            if tokens.get(at) == Some(&Token::Name("on")) {
                at += 1;
            }
            if matches!(tokens.get(at), Some(Token::Name(_))) {
                at += 1;
            }
            at = skip_field_tail(tokens, at);
        } else {
            at += 1;
        }
    }
    (!names.is_empty()).then(|| names.join("+"))
}

/// `$PWD` as a shell shows it, when it names the working directory.
fn working_directory() -> String {
    let Ok(current) = env::current_dir() else {
        return String::new();
    };
    let logical = env::var_os("PWD").map(PathBuf::from).filter(|logical| {
        logical.is_absolute() && fs::canonicalize(logical).ok() == fs::canonicalize(&current).ok()
    });
    logical.unwrap_or(current).to_string_lossy().into_owned()
}

/// The command names of the parent process and of its parent.
#[cfg(unix)]
fn parents() -> (String, String) {
    let Some((grandparent, parent)) = process(std::os::unix::process::parent_id()) else {
        return (String::new(), String::new());
    };
    let grandparent = process(grandparent).map_or_else(String::new, |(_, name)| name);
    (parent, grandparent)
}

/// Windows has no safe way to ask for the parent process.
#[cfg(not(unix))]
fn parents() -> (String, String) {
    (String::new(), String::new())
}

/// The parent and the command name of a process.
#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(u32, String)> {
    // `<pid> (<name>) <state> <ppid> …`; the name may hold spaces and `)`.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (head, tail) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1.to_owned();
    let parent = tail.split_whitespace().nth(1)?.parse().ok()?;
    Some((parent, name))
}

/// The parent and the command name of a process.
#[cfg(all(unix, not(target_os = "linux")))]
fn process(pid: u32) -> Option<(u32, String)> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "ppid=", "-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let (parent, name) = text.trim().split_once(' ')?;
    let name = name.trim();
    let name = name.rsplit('/').next().unwrap_or(name);
    Some((parent.parse().ok()?, name.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::{error_line, method_and_call, prune_errors};

    #[test]
    fn an_error_of_several_lines_is_one_line() {
        assert_eq!(
            error_line("2026-12-19T07:00:00Z", "a\r\nb\nc"),
            "2026-12-19T07:00:00Z\ta  b c\n"
        );
    }

    #[test]
    fn pruning_waits_for_a_line_that_is_being_appended() -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("pinax-errors-{}", std::process::id()));
        std::fs::write(&path, "2026-01-01T00:00:00Z\told\n")?;
        let mut held = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)?;
        held.lock()?;
        let pruned = path.clone();
        let pruning = std::thread::spawn(move || prune_errors(&pruned, "2026-12-01T00:00:00Z"));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!pruning.is_finished(), "pruned under the lock of another");
        held.write_all(b"2026-12-19T00:00:00Z\tnew\n")?;
        drop(held);
        pruning.join().map_err(|_| "pruning panicked")??;
        assert_eq!(
            std::fs::read_to_string(&path)?,
            "2026-12-19T00:00:00Z\tnew\n"
        );
        std::fs::remove_file(&path)?;
        Ok(())
    }

    #[test]
    fn a_call_is_logged_as_command_words_and_route_only() {
        for (args, method, call) in [
            (
                &["api", "repos/o/r/pulls", "--paginate"][..],
                "GET",
                "api repos/o/r/pulls",
            ),
            (
                &[
                    "api",
                    "repos/o/r/issues?token=q1",
                    "-f",
                    "title=f1",
                    "-F",
                    "n=f2",
                    "--raw-field=f3",
                    "-H",
                    "Authorization: token h1",
                    "--method",
                    "PATCH",
                ],
                "PATCH",
                "api repos/o/r/issues",
            ),
            (
                &[
                    "api",
                    "-H",
                    "X: h1",
                    "repos/o/r/labels",
                    "--field",
                    "name=f1",
                ],
                "POST",
                "api repos/o/r/labels",
            ),
            (&["api", "graphql", "--input", "-"], "POST", "api graphql"),
            (&["api", "-XDELETE", "repos/o/r"], "DELETE", "api repos/o/r"),
            (&["api", "r", "-X"], "?", "api r"),
            (&["api"], "GET", "api"),
            (&["pr", "list", "--state", "open"], "-", "pr list"),
            (
                &["secret", "set", "NAME", "--body", "f1"],
                "-",
                "secret set",
            ),
            (&["auth", "login", "--with-token"], "-", "auth login"),
            (&["--version"], "-", "--version"),
            (&["--repo", "o/r"], "-", ""),
            (&[], "-", ""),
        ] {
            assert_eq!(
                method_and_call(args),
                (method.to_owned(), call.to_owned()),
                "{args:?}"
            );
        }
    }

    fn graphql(query: &str) -> String {
        let args = ["api", "graphql", "-f", &format!("query={query}")];
        method_and_call(&args).1
    }

    #[test]
    fn a_named_query_and_a_named_mutation_log_their_operation_name() {
        assert_eq!(
            graphql(
                "query Issues($n: Int!) { repository(owner: \"o\") { issue(number: $n) { id } } }"
            ),
            "api graphql Issues"
        );
        assert_eq!(
            graphql(
                "# note\nmutation  AddLabel($id: ID!) { addLabels(input: {}) { clientMutationId } }"
            ),
            "api graphql AddLabel"
        );
        assert_eq!(
            graphql("fragment F on Issue { id }\nquery Later { rateLimit { cost } }"),
            "api graphql Later"
        );
    }

    #[test]
    fn an_anonymous_query_logs_its_root_fields() {
        assert_eq!(
            graphql(
                "{ repository(owner: \"o\", name: \"r\") { issue(number: 5) { id } } rateLimit { cost } }"
            ),
            "api graphql repository.issue+rateLimit"
        );
        assert_eq!(graphql("query { viewer { login } }"), "api graphql viewer");
        assert_eq!(
            graphql("query ($n: [Int] = [1]) @dir(a: \"}\") { a: rateLimit { cost } }"),
            "api graphql rateLimit"
        );
        assert_eq!(
            graphql("{ repository(owner: \"o\") { id } }"),
            "api graphql repository.id"
        );
        assert_eq!(graphql("{ ...Spread }"), "api graphql");
    }

    #[test]
    fn a_query_argument_is_never_logged() {
        for query in [
            "{ repository(owner: \"secret\", name: \"x\") { issue(number: 5) { id } } }",
            "{ search(query: \"secret } { token\", type: ISSUE) { issueCount } }",
            "{ search(query: \"\"\"secret \\\"\"\" } \"\"\") { issueCount } }",
            "{ node(id: \"secret\") { id } } # secret",
            "# secret\n{ viewer { login } }",
        ] {
            let call = graphql(query);
            assert!(!call.contains("secret") && !call.contains('5'), "{call}");
            assert!(call.starts_with("api graphql"), "{call}");
        }
        assert_eq!(
            graphql("{ search(query: \"secret\", type: ISSUE) { issueCount } }"),
            "api graphql search"
        );
        assert_eq!(graphql("{ issue(number: 5) { id } }"), "api graphql issue");
    }

    #[test]
    fn a_typed_query_field_reads_the_file_and_input_stays_plain()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = std::env::temp_dir().join(format!("pinax-log-{}", std::process::id()));
        std::fs::create_dir_all(&directory)?;
        let file = directory.join("q.graphql");
        std::fs::write(&file, "query FromFile { rateLimit { cost } }")?;
        let path = file.to_str().ok_or("path")?;
        let attached = format!("query=@{path}");
        let call = |args: &[&str]| method_and_call(args).1;
        assert_eq!(
            call(&["api", "graphql", "-F", &attached]),
            "api graphql FromFile"
        );
        assert_eq!(
            call(&["api", "graphql", "--field", &attached]),
            "api graphql FromFile"
        );
        assert_eq!(
            call(&["api", "graphql", &format!("--field={attached}")]),
            "api graphql FromFile"
        );
        // A raw field is the literal text; a missing file and stdin name nothing.
        assert_eq!(call(&["api", "graphql", "-f", &attached]), "api graphql");
        assert_eq!(
            call(&["api", "graphql", "-F", "query=@/no/such/file"]),
            "api graphql"
        );
        assert_eq!(call(&["api", "graphql", "-F", "query=@-"]), "api graphql");
        assert_eq!(call(&["api", "graphql", "--input", "-"]), "api graphql");
        assert_eq!(
            call(&["api", "graphql", "--input=q.json", "-f", "query={ a }"]),
            "api graphql"
        );
        assert_eq!(
            call(&[
                "api",
                "graphql",
                "-f",
                "owner=o",
                "-fquery={ viewer { id } }"
            ]),
            "api graphql viewer"
        );
        // Only a graphql route carries a name.
        assert_eq!(
            call(&["api", "repos/o/r", "-f", "query={ a }"]),
            "api repos/o/r"
        );
        std::fs::remove_dir_all(&directory)?;
        Ok(())
    }
}
