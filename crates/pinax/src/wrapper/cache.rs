//! The `ETag` cache: a plain REST read (`gh api <route>`, GET, no field) is
//! revalidated with `If-None-Match`, so an unchanged answer (`304`) costs no
//! quota. With `--paginate` it answers only for an answer without a further
//! page. A `4xx` or `5xx` answer of GitHub to such a read is passed on as the
//! one run of `gh` gave it, and never stored. Anything else or a `jq` error
//! gives no answer here but the reason for the log, and the caller runs the
//! real `gh` with the call unchanged. A broken cache is a miss.
//! `rate_limit` is never cached: its answer changes with every other request,
//! so no revalidation would give a `304`.
//!
//! Entries live in `${XDG_STATE_HOME:-~/.local/state}/gh-cache`, one file per
//! host, token (hashed, never stored), route and headers, mode 0600. They are
//! bounded by age and total size (`cache-size`) and pruned by a store, at most
//! once a minute per directory, so in between they may exceed the size.

use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use serde::de::IgnoredAny;
use serde_json::{Value, json};

use super::mirror::{Reason, split_flag};
use super::{Gh, log, sha256, stale, state_home};
use crate::report::is_rate_limit;
use crate::sync::{Environment, configured_cache_size};

const MAX_AGE: Duration = Duration::from_hours(7 * 24);
/// How long a file of an interrupted store stays.
const MAX_TEMPORARY_AGE: Duration = Duration::from_secs(3600);
/// The limit of the cache without `cache-size`, in MiB.
const DEFAULT_CACHE_MIB: u64 = 256;
/// What follows the ref in the route of a list of a commit.
const COMMIT_LISTS: [&str; 7] = [
    "branches-where-head",
    "check-runs",
    "check-suites",
    "comments",
    "pulls",
    "status",
    "statuses",
];
const MAX_ENTRY_BYTES: usize = 8 * 1024 * 1024;
/// How long after a pruning the next one waits.
const PRUNE_INTERVAL: Duration = Duration::from_secs(60);
/// Its modification time is that of the last pruning. No entry: it is neither
/// removed nor counted.
const PRUNE_MARKER: &str = ".pruned";

/// A cacheable call.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Read<'a> {
    route: &'a str,
    /// `None`: the host `gh api` takes.
    host: Option<&'a str>,
    headers: Vec<&'a str>,
    jq: Option<&'a str>,
    silent: bool,
    paginate: bool,
    /// The body inside one more array; only with `paginate`.
    slurp: bool,
}

impl<'a> Read<'a> {
    /// The read of a route on a host, with no header of its own.
    pub(super) fn of(route: &'a str, host: &'a str) -> Self {
        Self {
            route,
            host: Some(host),
            ..Self::default()
        }
    }
}

/// What a call prints when the cache answers it.
pub(super) struct Answer {
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) hit: bool,
    /// Set for an error answer of GitHub.
    pub(super) refused: Option<Refused>,
}

/// The status and the exit code of `gh` for a `4xx` or `5xx` answer.
#[derive(Debug, Clone, Copy)]
pub(super) struct Refused {
    pub(super) status: u16,
    pub(super) code: i32,
}

/// The read of a `gh api` call on the allow-list: `-X GET`, `-H`, `--jq`,
/// `--silent`, `--paginate` and `--slurp` (with `--paginate`, without `--jq`,
/// as `gh` takes it), no own `If-*` header, no placeholder and no GraphQL. Else the
/// reason: the first flag off the list, then the route.
fn parse_read<'a>(args: &[&'a str]) -> Result<Read<'a>, Reason> {
    let Some((&"api", rest)) = args.split_first() else {
        return Err(Reason::Other);
    };
    let mut read = Read::default();
    let mut rest = rest.iter().copied();
    let mut routes = 0;
    while let Some(arg) = rest.next() {
        let mut value = || rest.next().ok_or(Reason::Other);
        let filter = |jq: &'a str| Some(jq).filter(|jq| !jq.is_empty()).ok_or(Reason::Other);
        match arg {
            "-X" | "--method" => {
                if value()? != "GET" {
                    return Err(Reason::Other);
                }
            }
            "-XGET" | "--method=GET" => {}
            "-H" | "--header" => read.headers.push(value()?),
            "-q" | "--jq" => read.jq = Some(filter(value()?)?),
            "--silent" => read.silent = true,
            "--paginate" => read.paginate = true,
            "--slurp" => read.slurp = true,
            _ => {
                if let Some(header) = arg
                    .strip_prefix("--header=")
                    .or_else(|| arg.strip_prefix("-H"))
                {
                    read.headers.push(header);
                } else if let Some(jq) =
                    arg.strip_prefix("--jq=").or_else(|| arg.strip_prefix("-q"))
                {
                    read.jq = Some(filter(jq)?);
                } else if arg.starts_with('-') {
                    // Only the name: an attached value is not logged.
                    return Err(
                        split_flag(arg).map_or(Reason::Flag(None), |(name, _)| Reason::flag(name))
                    );
                } else {
                    read.route = arg;
                    routes += 1;
                }
            }
        }
    }
    if read.slurp && (!read.paginate || read.jq.is_some()) {
        return Err(Reason::flag("--slurp"));
    }
    let route = read.route;
    if routes != 1
        || route.is_empty()
        || route == "graphql"
        || route.contains(['{', '}'])
        || route.contains("://")
    {
        return Err(Reason::Route);
    }
    if read.paginate && pages_differently(route) {
        return Err(Reason::flag("--paginate"));
    }
    let conditional = read
        .headers
        .iter()
        .any(|header| header.to_ascii_lowercase().starts_with("if-"));
    if conditional {
        return Err(Reason::Other);
    }
    Ok(read)
}

/// The path and the `per_page` of the query of a route.
fn split_per_page(route: &str) -> (&str, Option<&str>) {
    let (path, query) = route.split_once('?').unwrap_or((route, ""));
    let per_page = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("per_page="))
        .filter(|value| !value.is_empty());
    (path, per_page)
}

/// Whether `gh --paginate`, which adds `per_page=100` to a route without one,
/// asks for other data than the route as written: its `page` starts at another
/// item, and a commit and a comparison have one page of up to 300 files or 250
/// commits, but several with that `per_page`.
fn pages_differently(route: &str) -> bool {
    let (path, per_page) = split_per_page(route);
    if per_page.is_some() {
        return false;
    }
    let numbered = route
        .split_once('?')
        .is_some_and(|(_, query)| query.split('&').any(|pair| pair.starts_with("page=")));
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    numbered
        || match parts.as_slice() {
            // A ref may hold slashes (`heads/main`): else a list of a commit.
            ["repos", _, _, "commits", _] | ["repos", _, _, "compare", ..] => true,
            ["repos", _, _, "commits", .., last] => !COMMIT_LISTS.contains(last),
            _ => false,
        }
}

/// Whether a body is a list as long as its page: a further page may follow it
/// later while the first one, and so its `ETag`, stays the same.
fn is_full_page(route: &str, body: &[u8]) -> bool {
    let per_page = split_per_page(route)
        .1
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|per_page| *per_page > 0)
        .map_or(30, |per_page| per_page.min(100));
    serde_json::from_slice::<Vec<IgnoredAny>>(body).is_ok_and(|list| list.len() >= per_page)
}

/// Whether a `gh api` call asks for `rate_limit`, whatever its flags.
pub(super) fn reads_rate_limit(args: &[&str]) -> bool {
    is_rate_limit(&log::method_and_call(args).1)
}

/// The answer to a call from a revalidated, a new or an error response, else
/// why the call is not answered. Nothing is printed here. The body of an error
/// is not filtered by `--jq`, as with `gh`.
pub(super) fn answer(gh: &Gh, args: &[OsString]) -> Result<Answer, Reason> {
    let words: Option<Vec<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    // Before anything else: the reason is `route` whatever the flags, the
    // terminal and `GITHUB_QUOTA_CACHE`.
    if words.as_deref().is_some_and(reads_rate_limit) {
        return Err(Reason::Route);
    }
    may_answer()?;
    let args = words.ok_or(Reason::Other)?;
    let read = parse_read(&args)?;
    // Asked before the request, so a missing `jq` does not cost quota twice.
    let jq = match read.jq {
        Some(filter) => Some((find_jq().ok_or(Reason::Jq)?, filter)),
        None => None,
    };
    let answer = request(gh, &read)?;
    let jq = jq.filter(|_| answer.refused.is_none());
    let mut stdout = match jq {
        Some((jq, filter)) => apply_jq(&jq, filter, &answer.stdout).ok_or(Reason::Jq)?,
        None if read.slurp => [b"[", answer.stdout.as_slice(), b"]"].concat(),
        None => answer.stdout,
    };
    if read.silent {
        stdout.clear();
    }
    Ok(Answer { stdout, ..answer })
}

/// The body of a revalidated or a new response, before `--slurp`, `--jq` and
/// `--silent`. With `--paginate` an answer with a further page is none. An
/// error answer of GitHub is none either, with its status as the reason: for a
/// live read the real `gh` prints the message of its own command.
pub(super) fn fetch(gh: &Gh, read: &Read<'_>) -> Result<Answer, Reason> {
    let answer = request(gh, read)?;
    match answer.refused {
        Some(refused) => Err(Reason::Status(refused.status)),
        None => Ok(answer),
    }
}

/// Like [`fetch`], but a `4xx` or `5xx` answer is one too, with what `gh`
/// printed for it.
fn request(gh: &Gh, read: &Read<'_>) -> Result<Answer, Reason> {
    let host = match read.host {
        Some(host) => host.to_owned(),
        None => env::var("GH_HOST")
            .ok()
            .filter(|host| !host.is_empty())
            .unwrap_or_else(|| "github.com".to_owned()),
    };
    let token = token(gh, &host).ok_or(Reason::Other)?;
    let directory = state_home().ok_or(Reason::Other)?.join("gh-cache");
    let id = entry_id(&host, &token, read);
    let entry = match read_entry(&directory, &id) {
        Some(entry) if read.paginate && entry.paged == Some(true) => return Err(Reason::Paged),
        // A `304` does not tell whether a further page follows: asked anew when
        // the entry does not know it, or one may have come since.
        Some(entry)
            if read.paginate
                && (entry.paged.is_none() || is_full_page(read.route, &entry.body)) =>
        {
            None
        }
        entry => entry,
    };

    let mut request = gh.command();
    request.args(["api", read.route]);
    for header in &read.headers {
        request.args(["-H", header]);
    }
    if let Some(host) = read.host {
        request.args(["--hostname", host]);
    }
    request.arg("-i");
    if let Some(entry) = &entry {
        request.args(["-H", &format!("If-None-Match: {}", entry.etag)]);
    }
    let output = request
        .stdin(Stdio::null())
        .output()
        .map_err(|_| Reason::Other)?;
    let response = parse_include(&output.stdout).ok_or(Reason::Other)?;
    let (body, hit) = match entry {
        Some(entry) if response.status == 304 => {
            // Used now, so it is pruned later.
            if let Ok(file) = File::options().write(true).open(&entry.file) {
                let _ = file.set_modified(SystemTime::now());
            }
            (entry.body, true)
        }
        _ if output.status.success() && (200..300).contains(&response.status) => {
            if response.status == 200
                && let Some(etag) = response.etag
            {
                store_entry(&directory, &id, etag, &response, gh.environment);
            }
            if read.paginate && response.paged {
                return Err(Reason::Paged);
            }
            (response.body.to_vec(), false)
        }
        _ if (200..300).contains(&response.status) => return Err(Reason::Other),
        _ if (400..600).contains(&response.status) => {
            return Ok(Answer {
                stdout: response.body.to_vec(),
                refused: Some(Refused {
                    status: response.status,
                    code: stale::exit_code(output.status),
                }),
                stderr: output.stderr,
                hit: false,
            });
        }
        _ => return Err(Reason::Status(response.status)),
    };
    Ok(Answer {
        stdout: body,
        stderr: if hit { Vec::new() } else { output.stderr },
        hit,
        refused: None,
    })
}

/// Whether a call may be answered without the real `gh`: not with
/// `GITHUB_QUOTA_CACHE=off`, and not for a terminal, for which `gh` formats.
pub(super) fn may_answer() -> Result<(), Reason> {
    if env::var_os("GITHUB_QUOTA_CACHE").is_some_and(|value| value == "off") {
        return Err(Reason::Off);
    }
    let terminal = env::var_os("GH_FORCE_TTY").is_some_and(|value| !value.is_empty())
        || std::io::stdout().is_terminal();
    if terminal {
        return Err(Reason::Tty);
    }
    Ok(())
}

/// The token `gh` will use, only to keep the entries of accounts apart.
fn token(gh: &Gh, host: &str) -> Option<String> {
    if host == "github.com" {
        let variable = ["GH_TOKEN", "GITHUB_TOKEN"]
            .iter()
            .filter_map(|name| env::var(name).ok())
            .find(|value| !value.is_empty());
        if variable.is_some() {
            return variable;
        }
    }
    let output = gh
        .command()
        .args(["auth", "token", "--hostname", host])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let token = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !token.is_empty()).then_some(token)
}

fn entry_id(host: &str, token: &str, read: &Read<'_>) -> String {
    let mut headers: Vec<String> = read
        .headers
        .iter()
        .map(|header| match header.split_once(':') {
            Some((name, value)) => {
                format!("{}:{}", name.trim().to_ascii_lowercase(), value.trim())
            }
            None => header.trim().to_owned(),
        })
        .collect();
    headers.sort();
    let key = json!(["v1", host, sha256(token.as_bytes()), read.route, headers]);
    sha256(key.to_string().as_bytes())
}

struct Entry {
    etag: String,
    /// Whether the answer had a further page; an older pinax did not store it.
    paged: Option<bool>,
    body: Vec<u8>,
    file: PathBuf,
}

fn is_etag(etag: &str) -> bool {
    !etag.is_empty() && etag.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

/// An entry is a line of JSON and then the body as it came. A missing or
/// broken one is a miss.
fn read_entry(directory: &Path, id: &str) -> Option<Entry> {
    let file = directory.join(format!("{id}.cache"));
    let mut bytes = fs::read(&file).ok()?;
    let end = bytes.iter().position(|byte| *byte == b'\n')?;
    let header: Value = serde_json::from_slice(bytes.get(..end)?).ok()?;
    let etag = header.get("etag")?.as_str()?.to_owned();
    let whole = header.get("length")?.as_u64() == u64::try_from(bytes.len() - end - 1).ok();
    if header.get("id")?.as_str()? != id || !is_etag(&etag) || !whole {
        return None;
    }
    let paged = header.get("paged").and_then(Value::as_bool);
    let body = bytes.split_off(end + 1);
    Some(Entry {
        etag,
        paged,
        body,
        file,
    })
}

/// A cache that cannot be written only costs the next `304`.
fn store_entry(
    directory: &Path,
    id: &str,
    etag: &str,
    response: &Response<'_>,
    environment: &dyn Environment,
) {
    let body = response.body;
    if body.len() > MAX_ENTRY_BYTES || !is_etag(etag) {
        return;
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    if builder.create(directory).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).is_err() {
            return;
        }
    }
    let temporary = directory.join(format!(".{id}.{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let header = json!({
        "id": id,
        "etag": etag,
        "length": body.len(),
        "paged": response.paged,
    });
    let written = options.open(&temporary).and_then(|mut file| {
        writeln!(file, "{header}")?;
        file.write_all(body)
    });
    if written.is_ok() && fs::rename(&temporary, directory.join(format!("{id}.cache"))).is_ok() {
        let now = SystemTime::now();
        if claim_pruning(directory, now) {
            prune(directory, now, max_total(environment));
        }
    } else {
        let _ = fs::remove_file(&temporary);
    }
}

/// Whether this process prunes now: the last pruning is a minute or more away,
/// also in the future, after the clock was set back. Of processes that store at
/// the same time, one gets the claim.
fn claim_pruning(directory: &Path, now: SystemTime) -> bool {
    let marker = directory.join(PRUNE_MARKER);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(&marker) {
        // Never pruned.
        Ok(_) => return true,
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return false,
        Err(_) => {}
    }
    let Ok(file) = File::options().write(true).open(&marker) else {
        return false;
    };
    // Held until the new time is set. A file system without locks goes on.
    if matches!(file.try_lock(), Err(TryLockError::WouldBlock)) {
        return false;
    }
    let due = file
        .metadata()
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|last| {
            now.duration_since(last)
                .unwrap_or_else(|future| future.duration())
                >= PRUNE_INTERVAL
        });
    due && file.set_modified(now).is_ok()
}

/// The limit in bytes. A configuration that cannot be read gives the default:
/// the call of `gh` does not fail for it.
fn max_total(environment: &dyn Environment) -> u64 {
    configured_cache_size(environment)
        .ok()
        .flatten()
        .unwrap_or(DEFAULT_CACHE_MIB)
        .saturating_mul(1024 * 1024)
}

/// Removes entries unused for 7 days, then the least recently used until the
/// rest fits `max_total`.
fn prune(directory: &Path, now: SystemTime, max_total: u64) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut kept = Vec::new();
    for entry in entries.flatten() {
        if entry.file_name() == PRUNE_MARKER {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let temporary = entry.file_name().to_string_lossy().ends_with(".tmp");
        let max_age = if temporary {
            MAX_TEMPORARY_AGE
        } else {
            MAX_AGE
        };
        if now.duration_since(modified).is_ok_and(|age| age > max_age) {
            let _ = fs::remove_file(entry.path());
        } else if !temporary {
            kept.push((modified, metadata.len(), entry.path()));
        }
    }
    let mut total: u64 = kept.iter().map(|(_, size, _)| size).sum();
    kept.sort();
    for (_, size, path) in kept {
        if total <= max_total {
            break;
        }
        let _ = fs::remove_file(path);
        total -= size;
    }
}

struct Response<'a> {
    status: u16,
    etag: Option<&'a str>,
    /// Whether its `Link` header names a further page.
    paged: bool,
    body: &'a [u8],
}

/// The status of `HTTP/x.y <code> …`.
pub(super) fn status_of_line(line: &[u8]) -> Option<u16> {
    let mut words = std::str::from_utf8(line).ok()?.trim_end().split(' ');
    if !words.next()?.starts_with("HTTP/") {
        return None;
    }
    words.next()?.parse().ok()
}

/// The output of `gh api -i`: a status line, headers, an empty line, the body.
fn parse_include(output: &[u8]) -> Option<Response<'_>> {
    let end = output.windows(4).position(|window| window == b"\r\n\r\n")?;
    let head = output.get(..end)?;
    let mut lines = head
        .split(|byte| *byte == b'\n')
        .map(|line| std::str::from_utf8(line).map_or("", str::trim_end));
    let status = status_of_line(lines.next()?.as_bytes())?;
    let (mut etag, mut paged) = (None, false);
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        if name.eq_ignore_ascii_case("etag") {
            etag = etag.or(Some(value.trim()).filter(|etag| !etag.is_empty()));
        } else if name.eq_ignore_ascii_case("link") {
            paged |= value.contains("rel=\"next\"");
        }
    }
    Some(Response {
        status,
        etag,
        paged,
        body: output.get(end + 4..)?,
    })
}

pub(super) fn find_jq() -> Option<PathBuf> {
    let name = if cfg!(windows) { "jq.exe" } else { "jq" };
    env::split_paths(&env::var_os("PATH")?)
        .filter(|directory| !directory.as_os_str().is_empty())
        .map(|directory| directory.join(name))
        .find(|file| super::is_executable(file))
}

fn run_jq(jq: &Path, args: &[&str], input: &[u8]) -> Option<String> {
    let mut child = Command::new(jq)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    // Written beside the read, so a large body cannot fill both pipes.
    let output = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input));
        child.wait_with_output()
    })
    .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// The output of `gh api --jq <filter>` for a body, by the `jq` binary.
pub(super) fn apply_jq(jq: &Path, filter: &str, body: &[u8]) -> Option<Vec<u8>> {
    // `gh` runs the filter with gojq, which walks and prints the keys of an
    // object sorted; `-S` does the same, before and after the filter.
    let sorted = run_jq(jq, &["-S", "-c", "."], body)?;
    let result = run_jq(jq, &["-S", "-c", filter], sorted.as_bytes())?;
    let mut out = String::new();
    for line in result.lines() {
        if line.starts_with('"') {
            out.push_str(&serde_json::from_str::<String>(line).ok()?);
        } else if line != "null" {
            out.push_str(&like_gh(line));
        }
        out.push('\n');
    }
    Some(out.into_bytes())
}

/// Compact JSON of `jq` as `gh` prints it: `<`, `>`, `&` and the line
/// separators escaped like Go, and fractions in their shortest form. Integers
/// keep their digits.
fn like_gh(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut number = String::new();
    let (mut in_string, mut escaped) = (false, false);
    for c in json.chars() {
        if in_string {
            match c {
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                _ => out.push(c),
            }
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if c.is_ascii_digit()
            || c == '-'
            || (!number.is_empty() && matches!(c, '.' | '+' | 'e' | 'E'))
        {
            number.push(c);
        } else {
            push_number(&mut out, &mut number);
            in_string = c == '"';
            out.push(c);
        }
    }
    push_number(&mut out, &mut number);
    out
}

fn push_number(out: &mut String, number: &mut String) {
    let fraction = number.contains(['.', 'e', 'E']);
    match number.parse::<f64>() {
        Ok(value) if fraction && value.is_finite() => {
            if value != 0.0 && !(1e-6..1e21).contains(&value.abs()) {
                let text = format!("{value:e}");
                if text.contains("e-") {
                    out.push_str(&text);
                } else {
                    out.push_str(&text.replace('e', "e+"));
                }
            } else {
                out.push_str(&value.to_string());
            }
        }
        _ => out.push_str(number),
    }
    number.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pruning_is_claimed_once_a_minute_by_one_process() -> std::io::Result<()> {
        let directory = env::temp_dir().join(format!("pinax-claim-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory)?;
        let now = SystemTime::now();
        let marker = || {
            File::options()
                .write(true)
                .open(directory.join(PRUNE_MARKER))
        };

        assert!(claim_pruning(&directory, now), "never pruned");
        marker()?.set_modified(now)?;
        assert!(!claim_pruning(&directory, now + Duration::from_secs(59)));
        // The clock was set back.
        marker()?.set_modified(now + Duration::from_hours(1))?;
        assert!(claim_pruning(&directory, now));

        let held = marker()?;
        held.lock()?;
        assert!(!claim_pruning(&directory, now + PRUNE_INTERVAL), "another");
        drop(held);
        assert!(claim_pruning(&directory, now + PRUNE_INTERVAL));

        fs::remove_dir_all(&directory)
    }

    #[test]
    fn only_a_plain_read_is_cached() {
        let plain = parse_read(&[
            "api",
            "-X",
            "GET",
            "repos/o/r",
            "-HAccept: a",
            "--jq=.x",
            "--silent",
        ]);
        assert_eq!(
            plain,
            Ok(Read {
                route: "repos/o/r",
                host: None,
                headers: vec!["Accept: a"],
                jq: Some(".x"),
                silent: true,
                paginate: false,
                slurp: false,
            })
        );
        for (args, reason) in [
            (&["pr", "list"][..], "other"),
            (&["api"], "route"),
            (&["api", "r", "--slurp"], "flag:--slurp"),
            (
                &["api", "r", "--paginate", "--slurp", "--jq", "."],
                "flag:--slurp",
            ),
            (&["api", "r", "--paginate=true"], "flag:--paginate"),
            (
                &["api", "repos/o/r/commits/a", "--paginate"],
                "flag:--paginate",
            ),
            (
                &["api", "repos/o/r/commits/heads/main", "--paginate"],
                "flag:--paginate",
            ),
            (&["api", "r?page=4", "--paginate"], "flag:--paginate"),
            (
                &["api", "r?state=all&page=1", "--paginate"],
                "flag:--paginate",
            ),
            (
                &["api", "/repos/o/r/compare/a...b", "--paginate"],
                "flag:--paginate",
            ),
            (&["api", "r", "--paginate", "-f", "a=b"], "flag:-f"),
            (&["api", "r", "--template", "{{.}}"], "flag:--template"),
            (&["api", "r", "-t", "{{.}}"], "flag:-t"),
            (&["api", "r", "-i"], "flag:-i"),
            (&["api", "r", "--include"], "flag:--include"),
            (&["api", "r", "-f", "name=x"], "flag:-f"),
            (&["api", "r", "-fname=x"], "flag:-f"),
            (&["api", "r", "--raw-field=name=x"], "flag:--raw-field"),
            (&["api", "r", "-F", "n=1", "-X", "GET"], "flag:-F"),
            (&["api", "r", "--input", "-"], "flag:--input"),
            (&["api", "r", "--x_y=1"], "flag"),
            (&["api", "r", "-"], "flag"),
            (&["api", "{owner}", "--paginate"], "route"),
            (&["api", "-X", "POST", "r"], "other"),
            (&["api", "-XPOST", "r"], "flag:-X"),
            (&["api", "--method=PATCH", "r"], "flag:--method"),
            (&["api", "graphql"], "route"),
            (&["api", "repos/{owner}/{repo}/milestones"], "route"),
            (&["api", "https://example.com/x"], "route"),
            (&["api", "r", "s"], "route"),
            (&["api", ""], "route"),
            (&["api", "r", "-H", "If-None-Match: \"x\""], "other"),
            (&["api", "r", "--header=if-modified-since: x"], "other"),
            (&["api", "r", "--jq"], "other"),
            (&["api", "r", "-q", ""], "other"),
        ] {
            let found = parse_read(args).map_err(|reason| reason.to_string());
            assert_eq!(found, Err(reason.to_owned()), "{args:?}");
        }
    }

    #[test]
    fn paginate_is_read_for_a_route_asked_as_gh_asks_it() {
        for (args, paginate, slurp) in [
            (&["api", "r", "--paginate"][..], true, false),
            (&["api", "r", "--slurp", "--paginate"], true, true),
            (&["api", "repos/o/r/commits", "--paginate"], true, false),
            (
                &["api", "repos/o/r/commits/a/pulls", "--paginate"],
                true,
                false,
            ),
            (
                &["api", "repos/o/r/commits/a?per_page=100", "--paginate"],
                true,
                false,
            ),
            (
                &["api", "repos/o/r/commits/heads/main/pulls", "--paginate"],
                true,
                false,
            ),
            (&["api", "r?page=4&per_page=30", "--paginate"], true, false),
            (&["api", "r?page=4"], false, false),
            (&["api", "repos/o/r/commits/a"], false, false),
        ] {
            let read = parse_read(args).map(|read| (read.paginate, read.slurp));
            assert_eq!(read.ok(), Some((paginate, slurp)), "{args:?}");
        }
    }

    #[test]
    fn a_list_as_long_as_its_page_is_full() {
        let list = |length| serde_json::to_vec(&vec![0; length]).unwrap_or_default();
        for (route, length, full) in [
            ("r", 29, false),
            ("r", 30, true),
            ("r?per_page=2", 1, false),
            ("r?state=all&per_page=2", 2, true),
            ("r?per_page=500", 100, true),
            ("r?per_page=0", 30, true),
        ] {
            assert_eq!(is_full_page(route, &list(length)), full, "{route} {length}");
        }
        assert!(!is_full_page("r?per_page=1", b"{\"a\":1}"), "no list");
    }

    #[test]
    fn a_next_page_is_named_by_the_link_header() {
        for (link, paged) in [
            ("", false),
            ("Link: <u>; rel=\"prev\", <u>; rel=\"first\"\r\n", false),
            ("Link: <u>; rel=\"next\", <u>; rel=\"last\"\r\n", true),
            ("link: <u>; rel=\"next\"\r\n", true),
        ] {
            let output = format!("HTTP/2.0 200 OK\nEtag: \"a\"\r\n{link}\r\n[]");
            let response = parse_include(output.as_bytes());
            assert_eq!(response.map(|found| found.paged), Some(paged), "{link}");
        }
    }

    #[test]
    fn each_host_token_route_and_header_has_its_own_entry() {
        let read = |route, headers| Read {
            route,
            headers,
            ..Read::default()
        };
        let base = entry_id("h", "t", &read("r", vec!["Accept: a"]));

        assert_eq!(base, entry_id("h", "t", &read("r", vec!["accept:a"])));
        for other in [
            entry_id("g", "t", &read("r", vec!["Accept: a"])),
            entry_id("h", "u", &read("r", vec!["Accept: a"])),
            entry_id("h", "t", &read("s", vec!["Accept: a"])),
            entry_id("h", "t", &read("r", vec!["Accept: b"])),
        ] {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn values_are_printed_like_gh() {
        assert_eq!(
            like_gh(r#"{"a":"M1 <a&b> \" 1.50","b":[1.50,1e3,1e-7,-2,9007199254740993]}"#),
            r#"{"a":"M1 \u003ca\u0026b\u003e \" 1.50","b":[1.5,1000,1e-7,-2,9007199254740993]}"#
        );
    }

    #[test]
    fn prunes_old_entries_and_then_the_least_recently_used() -> std::io::Result<()> {
        let directory = env::temp_dir().join(format!("pinax-prune-{}", std::process::id()));
        fs::create_dir_all(&directory)?;
        let now = SystemTime::now();
        for (name, size, days) in [
            ("old.cache", 10, 8),
            ("lru.cache", 60, 3),
            ("mid.cache", 30, 2),
            ("new.cache", 30, 1),
        ] {
            let file = File::create(directory.join(name))?;
            file.set_len(size)?;
            file.set_modified(now - Duration::from_secs(days * 86_400))?;
        }

        prune(&directory, now, 70);

        let mut left = fs::read_dir(&directory)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        left.sort();
        fs::remove_dir_all(&directory)?;
        assert_eq!(left, ["mid.cache", "new.cache"]);
        Ok(())
    }
}
