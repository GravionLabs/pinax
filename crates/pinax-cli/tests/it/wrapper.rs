//! `pinax gh` with a fake real `gh` and a fake server: the cases of the
//! `github-quota` wrapper, and `gh issue view` answered from the mirror.

use std::collections::HashMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use pinax::Mirror;

use crate::common::isolate;

type Outcome = Result<(), Box<dyn Error>>;
type Routes = Arc<Mutex<HashMap<String, (String, String)>>>;

const PINAX: &str = env!("CARGO_BIN_EXE_pinax");
const GH: &str = if cfg!(windows) { "gh.exe" } else { "gh" };

/// A home, a state directory, the fake `gh` and the fake server.
struct Sandbox {
    root: PathBuf,
    routes: Routes,
    server: String,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn serve(listener: &TcpListener, routes: &Routes) {
    for stream in listener.incoming().flatten() {
        let mut lines = BufReader::new(&stream).lines();
        let (Some(Ok(route)), Some(Ok(condition))) = (lines.next(), lines.next()) else {
            continue;
        };
        let found = routes
            .lock()
            .ok()
            .and_then(|routes| routes.get(&route).cloned());
        let answer = match found {
            // An etag `!<status>` is an error with that status.
            Some((etag, body)) if etag.starts_with('!') => {
                format!("{}\n\n\n{body}", etag.trim_start_matches('!'))
            }
            // An etag `><etag>` is an answer with a further page. As from
            // GitHub, its `304` has no `Link` header.
            Some((etag, body)) => {
                let (etag, link) = match etag.strip_prefix('>') {
                    Some(etag) => (etag, "<https://api.github.com/x?page=2>; rel=\"next\""),
                    None => (etag.as_str(), ""),
                };
                if etag == condition {
                    format!("304 Not Modified\n{etag}\n\n")
                } else {
                    format!("200 OK\n{etag}\n{link}\n{body}")
                }
            }
            None => "404 Not Found\n\n\n{\"message\":\"Not Found\"}".to_owned(),
        };
        let _ = (&stream).write_all(answer.as_bytes());
    }
}

/// Links, not copies, on Unix: a file a test process still writes to cannot be
/// run on Linux.
#[cfg(unix)]
fn link(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(from, to)
}

#[cfg(not(unix))]
fn link(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::copy(from, to).map(drop)
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|file| file.is_file())
}

impl Sandbox {
    fn new() -> Result<Self, Box<dyn Error>> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "pinax-wrapper-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("fake"))?;
        let examples = Path::new(PINAX).with_file_name("examples");
        let fake = format!("fake_gh{}", std::env::consts::EXE_SUFFIX);
        link(&examples.join(fake), &root.join("fake").join(GH))?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let server = listener.local_addr()?.to_string();
        let routes = Routes::default();
        let shared = Arc::clone(&routes);
        std::thread::spawn(move || serve(&listener, &shared));
        let sandbox = Self {
            root,
            routes,
            server,
        };
        sandbox.upstream("repos/o/r/milestones", "W/\"e1\"", "[{\"title\":\"M1\"}]");
        Ok(sandbox)
    }

    fn upstream(&self, route: &str, etag: &str, body: &str) {
        if let Ok(mut routes) = self.routes.lock() {
            routes.insert(route.to_owned(), (etag.to_owned(), body.to_owned()));
        }
    }

    fn path(&self, directories: &[&str]) -> OsString {
        std::env::join_paths(directories.iter().map(|name| self.root.join(name)))
            .unwrap_or_default()
    }

    /// A command with nothing of the environment of the test that matters.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        isolate(&mut command, &self.root)
            .current_dir(&self.root)
            .env("XDG_STATE_HOME", self.root.join("state"))
            // Where the store is on Windows: the same directory.
            .env("LOCALAPPDATA", self.root.join("state"))
            .env("FAKE_GH_CALLS", self.root.join("calls"))
            .env("FAKE_GH_SERVER", &self.server)
            .env("PATH", self.path(&["fake"]));
        command
    }

    fn gh(&self, args: &[&str], variables: &[(&str, &str)]) -> std::io::Result<Output> {
        self.command(PINAX)
            .arg("gh")
            .args(args)
            .envs(variables.iter().copied())
            .output()
    }

    /// The arguments of the calls the fake `gh` got.
    fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.root.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// The `api` calls after the first `since`.
    fn api_calls(&self, since: usize) -> Vec<Vec<String>> {
        let calls = self.calls().into_iter().skip(since);
        calls
            .filter(|args| args.first().is_some_and(|arg| arg == "api"))
            .collect()
    }

    fn log(&self) -> Vec<Vec<String>> {
        let Ok(days) = fs::read_dir(self.root.join("state").join("gh-calls")) else {
            return Vec::new();
        };
        days.flatten()
            .filter(|day| day.path().extension().is_some_and(|kind| kind == "tsv"))
            .map(|day| fs::read_to_string(day.path()).unwrap_or_default())
            .collect::<String>()
            .lines()
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect()
    }

    /// The `cache` column of the last line.
    fn outcome(&self) -> String {
        self.log()
            .pop()
            .and_then(|line| line.get(9).cloned())
            .unwrap_or_default()
    }

    /// The files of the cache but the marker of its pruning.
    fn cache_files(&self) -> Vec<PathBuf> {
        fs::read_dir(self.cache()).map_or_default(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|file| !file.ends_with(".pruned"))
                .collect()
        })
    }

    fn cache(&self) -> PathBuf {
        self.root.join("state").join("gh-cache")
    }

    /// A file of the cache of `size` bytes, last used `age` ago.
    fn cached(&self, name: &str, size: u64, age: Duration) -> std::io::Result<PathBuf> {
        fs::create_dir_all(self.cache())?;
        let path = self.cache().join(name);
        let file = File::create(&path)?;
        file.set_len(size)?;
        file.set_modified(SystemTime::now() - age)?;
        Ok(path)
    }

    /// Makes the last pruning `age` old.
    fn pruned(&self, age: Duration) -> std::io::Result<()> {
        File::options()
            .write(true)
            .open(self.cache().join(".pruned"))?
            .set_modified(SystemTime::now() - age)
    }

    /// A read that stores a new entry or a new answer.
    fn store_again(&self, etag: &str) -> std::io::Result<Output> {
        self.upstream("repos/o/r/milestones", etag, "[]");
        self.gh(&["api", "repos/o/r/milestones"], &[])
    }
}

/// stdout, stderr and the exit code.
fn printed(output: &Output) -> (String, String, Option<i32>) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code(),
    )
}

fn ok(stdout: &str) -> (String, String, Option<i32>) {
    (stdout.to_owned(), String::new(), Some(0))
}

#[test]
fn help_arguments_of_gh_reach_gh() -> Outcome {
    let sandbox = Sandbox::new()?;
    sandbox.gh(&["--help"], &[])?;
    sandbox.gh(&["help"], &[])?;
    assert_eq!(sandbox.calls(), [["--help"], ["help"]]);
    Ok(())
}

#[test]
fn a_304_prints_the_stored_answer_and_logs_hit() -> Outcome {
    let sandbox = Sandbox::new()?;
    let args = ["api", "repos/o/r/milestones"];
    let token = [("GH_TOKEN", "ghp_one")];
    for outcome in ["miss", "hit"] {
        let output = sandbox.gh(&args, &token)?;
        assert_eq!(printed(&output), ok("[{\"title\":\"M1\"}]"), "{outcome}");
        assert_eq!(sandbox.outcome(), outcome);
    }
    assert_eq!(
        sandbox.api_calls(0),
        [
            &["api", "repos/o/r/milestones", "-i"][..],
            &[
                "api",
                "repos/o/r/milestones",
                "-i",
                "-H",
                "If-None-Match: W/\"e1\""
            ],
        ]
    );
    assert_eq!(sandbox.log().len(), 2);
    Ok(())
}

#[test]
fn a_conditional_read_passes_through_and_logs_its_status() -> Outcome {
    let sandbox = Sandbox::new()?;
    // What the fake `gh` prints when nobody is between.
    let direct = |args: &[&str]| {
        sandbox
            .command(sandbox.root.join("fake").join(GH))
            .args(args)
            .output()
    };
    for (condition, outcome, code) in [
        ("If-None-Match: W/\"e1\"", "revalidated", 1),
        ("If-None-Match: W/\"old\"", "pass", 0),
    ] {
        let args = ["api", "repos/o/r/milestones", "-i", "-H", condition];
        let expected = direct(&args)?;
        let output = sandbox.gh(&args, &[])?;
        assert_eq!(output.stdout, expected.stdout, "{outcome}");
        assert_eq!(output.stderr, expected.stderr, "{outcome}");
        assert_eq!(output.status.code(), Some(code), "{outcome}");
        assert_eq!(expected.status.code(), Some(code), "{outcome}");
        assert_eq!(sandbox.outcome(), outcome);
    }
    assert_eq!(sandbox.log().len(), 2);
    assert_eq!(sandbox.cache_files(), Vec::<PathBuf>::new());
    Ok(())
}

#[test]
fn a_200_with_a_new_etag_replaces_the_stored_answer() -> Outcome {
    let sandbox = Sandbox::new()?;
    let token = [("GH_TOKEN", "ghp_change")];
    sandbox.upstream("repos/o/r/c", "\"c1\"", "{\"v\":1}");
    sandbox.gh(&["api", "repos/o/r/c"], &token)?;
    sandbox.upstream("repos/o/r/c", "\"c2\"", "{\"v\":2}");
    for outcome in ["miss", "hit"] {
        let output = sandbox.gh(&["api", "repos/o/r/c"], &token)?;
        assert_eq!(printed(&output), ok("{\"v\":2}"));
        assert_eq!(sandbox.outcome(), outcome);
    }
    Ok(())
}

#[test]
fn each_token_has_its_own_entry_and_none_holds_it() -> Outcome {
    let sandbox = Sandbox::new()?;
    let route = ["api", "repos/o/r/milestones"];
    sandbox.gh(&route, &[("GH_TOKEN", "ghp_tokenA")])?;
    sandbox.gh(&route, &[("GH_TOKEN", "ghp_tokenB")])?;
    sandbox.gh(&route, &[])?; // the stored login: gh auth token
    sandbox.gh(&route, &[("GITHUB_TOKEN", "ghp_tokenA")])?;

    let conditional: Vec<bool> = sandbox
        .api_calls(0)
        .iter()
        .map(|args| args.iter().any(|arg| arg == "-H"))
        .collect();
    assert_eq!(conditional, [false, false, false, true]);
    let files = sandbox.cache_files();
    assert_eq!(files.len(), 3);
    for file in files {
        let text = fs::read_to_string(&file)?;
        assert!(!text.contains("ghp_token") && !text.contains("gho_login1"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
            let directory = sandbox.root.join("state").join("gh-cache");
            assert_eq!(fs::metadata(directory)?.permissions().mode() & 0o777, 0o700);
        }
    }
    Ok(())
}

#[test]
fn jq_gives_the_output_of_gh_on_a_miss_and_on_a_hit() -> Outcome {
    let name = if cfg!(windows) { "jq.exe" } else { "jq" };
    let Some(jq) = which(name) else {
        eprintln!("skipped: no jq");
        return Ok(());
    };
    let sandbox = Sandbox::new()?;
    // Output of the real gh 2.108.0 on this body, recorded once by hand.
    sandbox.upstream(
        "repos/o/r/jq",
        "\"j1\"",
        "[{\"name\":\"M1 <a&b>\",\"number\":1,\"open\":true,\"due\":null,\"labels\":{\"z\":1,\"a\":[2,3],\"10\":0,\"9\":0}},\
         {\"name\":\"M2\",\"number\":2,\"open\":false,\"due\":\"2026-12-31\",\"labels\":{}}]",
    );
    let directory = jq.parent().ok_or("jq has no directory")?;
    let path = std::env::join_paths([sandbox.root.join("fake"), directory.to_owned()])?;
    let path = path.to_str().ok_or("PATH is not UTF-8")?;
    for (filter, expected) in [
        (".[0].name", "M1 <a&b>\n"),
        (".[0].number", "1\n"),
        ("[.[].number]", "[1,2]\n"),
        (
            ".[0]",
            "{\"due\":null,\"labels\":{\"10\":0,\"9\":0,\"a\":[2,3],\"z\":1},\"name\":\"M1 \\u003ca\\u0026b\\u003e\",\"number\":1,\"open\":true}\n",
        ),
        (".[] | .name", "M1 <a&b>\nM2\n"),
        ("length", "2\n"),
        (".[0].labels | to_entries[0].key", "10\n"),
        ("[.[0].labels[]]", "[0,0,[2,3],1]\n"),
        (".[0].due", "\n"),
    ] {
        let token = format!("ghp_jq_{filter}");
        let variables = [("GH_TOKEN", token.as_str()), ("PATH", path)];
        for (flag, outcome) in [("--jq", "miss"), ("-q", "hit")] {
            let output = sandbox.gh(&["api", "repos/o/r/jq", flag, filter], &variables)?;
            assert_eq!(printed(&output), ok(expected), "{filter} {outcome}");
            assert_eq!(sandbox.outcome(), outcome, "{filter}");
        }
    }
    let silent = ["api", "repos/o/r/jq", "--silent", "--jq", ".[0]"];
    let output = sandbox.gh(&silent, &[("PATH", path)])?;
    assert_eq!(printed(&output), ok(""));
    Ok(())
}

/// What the real `gh` 2.91.0 printed for `gh api
/// repos/octocat/Hello-World/branches --paginate`, one page: the same bytes as
/// without `--paginate`.
const ONE_PAGE: &str = r#"[{"name":"master","commit":{"sha":"7fd1a60b01f91b314f59955a4e4d4e80d8edf11d","url":"https://api.github.com/repos/octocat/Hello-World/commits/7fd1a60b01f91b314f59955a4e4d4e80d8edf11d"},"protected":false},{"name":"octocat-patch-1","commit":{"sha":"b1b3f9723831141a31a1a7252a213e216ea76e56","url":"https://api.github.com/repos/octocat/Hello-World/commits/b1b3f9723831141a31a1a7252a213e216ea76e56"},"protected":false},{"name":"test","commit":{"sha":"b3cbd5bbd7e81436d2eee04537ea2b4c0cad4cdf","url":"https://api.github.com/repos/octocat/Hello-World/commits/b3cbd5bbd7e81436d2eee04537ea2b4c0cad4cdf"},"protected":false}]"#;

/// The same with `--paginate --slurp`, recorded from that `gh`.
const ONE_PAGE_SLURPED: &str = r#"[[{"name":"master","commit":{"sha":"7fd1a60b01f91b314f59955a4e4d4e80d8edf11d","url":"https://api.github.com/repos/octocat/Hello-World/commits/7fd1a60b01f91b314f59955a4e4d4e80d8edf11d"},"protected":false},{"name":"octocat-patch-1","commit":{"sha":"b1b3f9723831141a31a1a7252a213e216ea76e56","url":"https://api.github.com/repos/octocat/Hello-World/commits/b1b3f9723831141a31a1a7252a213e216ea76e56"},"protected":false},{"name":"test","commit":{"sha":"b3cbd5bbd7e81436d2eee04537ea2b4c0cad4cdf","url":"https://api.github.com/repos/octocat/Hello-World/commits/b3cbd5bbd7e81436d2eee04537ea2b4c0cad4cdf"},"protected":false}]]"#;

const BRANCHES: &str = "repos/octocat/Hello-World/branches";

/// Whether each `api` call after the first `since` was conditional.
fn conditions(sandbox: &Sandbox, since: usize) -> Vec<bool> {
    let calls = sandbox.api_calls(since);
    calls
        .iter()
        .map(|args| args.iter().any(|arg| arg.starts_with("If-None-Match")))
        .collect()
}

#[test]
fn paginate_of_one_page_is_answered_like_gh_and_shares_the_entry() -> Outcome {
    let sandbox = Sandbox::new()?;
    let token = [("GH_TOKEN", "ghp_page")];
    sandbox.upstream(BRANCHES, "\"b1\"", ONE_PAGE);
    for (flags, expected, outcome) in [
        (&["--paginate"][..], ONE_PAGE, "miss"),
        (&["--paginate"], ONE_PAGE, "hit"),
        (&["--paginate", "--slurp"], ONE_PAGE_SLURPED, "hit"),
        (&[], ONE_PAGE, "hit"),
        (&["--paginate", "--silent"], "", "hit"),
        (&["--paginate", "--slurp", "--silent"], "", "hit"),
    ] {
        let args = [&["api", BRANCHES][..], flags].concat();
        let output = sandbox.gh(&args, &token)?;
        assert_eq!(printed(&output), ok(expected), "{flags:?}");
        assert_eq!(sandbox.outcome(), outcome, "{flags:?}");
    }
    assert_eq!(
        conditions(&sandbox, 0),
        [false, true, true, true, true, true]
    );
    assert_eq!(sandbox.cache_files().len(), 1);
    Ok(())
}

#[test]
fn paginate_takes_jq() -> Outcome {
    let name = if cfg!(windows) { "jq.exe" } else { "jq" };
    let Some(jq) = which(name) else {
        eprintln!("skipped: no jq");
        return Ok(());
    };
    let sandbox = Sandbox::new()?;
    sandbox.upstream(BRANCHES, "\"b1\"", ONE_PAGE);
    let directory = jq.parent().ok_or("jq has no directory")?;
    let path = std::env::join_paths([sandbox.root.join("fake"), directory.to_owned()])?;
    let path = path.to_str().ok_or("PATH is not UTF-8")?;
    let args = ["api", BRANCHES, "--paginate", "--jq", ".[].name"];
    for outcome in ["miss", "hit"] {
        let output = sandbox.gh(&args, &[("GH_TOKEN", "ghp_jq"), ("PATH", path)])?;
        assert_eq!(printed(&output), ok("master\noctocat-patch-1\ntest\n"));
        assert_eq!(sandbox.outcome(), outcome);
    }
    Ok(())
}

#[test]
fn an_answer_with_a_further_page_runs_gh_and_is_not_asked_again() -> Outcome {
    let sandbox = Sandbox::new()?;
    let token = [("GH_TOKEN", "ghp_paged")];
    sandbox.upstream("repos/o/r/labels", ">\"p1\"", "[1]");
    let args = ["api", "repos/o/r/labels", "--paginate", "--slurp"];
    // The read of the wrapper, then `gh`; later `gh` at once.
    for calls in [2, 1] {
        let since = sandbox.calls().len();
        let output = sandbox.gh(&args, &token)?;
        assert_eq!(printed(&output), ok("[1]"));
        let api = sandbox.api_calls(since);
        assert_eq!(api.len(), calls);
        assert_eq!(
            api.last().map(Vec::as_slice),
            Some(&args.map(str::to_owned)[..])
        );
        let line = sandbox.log().pop().ok_or("no log line")?;
        assert_eq!(line[9..], ["pass", "paged"]);
    }
    // Without `--paginate` the first page is answered from the same entry.
    let output = sandbox.gh(&["api", "repos/o/r/labels"], &token)?;
    assert_eq!(printed(&output), ok("[1]"));
    assert_eq!(sandbox.outcome(), "hit");
    Ok(())
}

#[test]
fn a_read_without_paginate_records_a_further_page() -> Outcome {
    let sandbox = Sandbox::new()?;
    let token = [("GH_TOKEN", "ghp_first")];
    sandbox.upstream("repos/o/r/labels", ">\"p1\"", "[1]");
    sandbox.gh(&["api", "repos/o/r/labels"], &token)?;
    let args = ["api", "repos/o/r/labels", "--paginate"];
    let since = sandbox.calls().len();
    sandbox.gh(&args, &token)?;
    assert_eq!(sandbox.api_calls(since), [args]);
    Ok(())
}

#[test]
fn an_entry_of_an_older_pinax_is_asked_once_without_a_condition() -> Outcome {
    let sandbox = Sandbox::new()?;
    let token = [("GH_TOKEN", "ghp_old")];
    sandbox.upstream(BRANCHES, "\"b1\"", ONE_PAGE);
    sandbox.gh(&["api", BRANCHES], &token)?;
    let file = sandbox.cache_files().pop().ok_or("no entry")?;
    let entry = fs::read_to_string(&file)?;
    let older = entry.replacen(",\"paged\":false", "", 1);
    assert_ne!(older, entry);
    fs::write(&file, older)?;

    let since = sandbox.calls().len();
    // A read without `--paginate` does not need to know.
    sandbox.gh(&["api", BRANCHES], &token)?;
    for outcome in ["miss", "hit"] {
        let output = sandbox.gh(&["api", BRANCHES, "--paginate"], &token)?;
        assert_eq!(printed(&output), ok(ONE_PAGE));
        assert_eq!(sandbox.outcome(), outcome);
    }
    assert_eq!(conditions(&sandbox, since), [true, false, true]);
    Ok(())
}

#[test]
fn a_full_page_is_asked_anew_for_paginate() -> Outcome {
    let sandbox = Sandbox::new()?;
    let token = [("GH_TOKEN", "ghp_full")];
    let route = "repos/o/r/labels?per_page=2";
    sandbox.upstream(route, "\"f1\"", "[1,2]");
    let args = ["api", route, "--paginate"];
    sandbox.gh(&args, &token)?;
    // A third item came: the first page and its `ETag` are the same.
    sandbox.upstream(route, ">\"f1\"", "[1,2]");
    let since = sandbox.calls().len();
    sandbox.gh(&args, &token)?;
    assert_eq!(conditions(&sandbox, since), [false, false]);
    let line = sandbox.log().pop().ok_or("no log line")?;
    assert_eq!(line[9..], ["pass", "paged"]);
    Ok(())
}

#[test]
fn every_other_call_passes_through_unchanged_and_logs_pass() -> Outcome {
    let sandbox = Sandbox::new()?;
    let labels = "repos/o/r/labels";
    for args in [
        &["api", labels, "-f", "name=x"][..],
        &["api", "-X", "POST", labels],
        &["api", labels, "--slurp"],
        &["api", "repos/{owner}/{repo}/milestones", "-X", "GET"],
        &["pr", "list", "--state", "open"],
        &["issue", "comment", "12", "--body", "a b\"c"],
    ] {
        let before = sandbox.calls().len();
        sandbox.gh(args, &[("GH_TOKEN", "ghp_pass")])?;
        let calls: Vec<_> = sandbox.calls().split_off(before);
        assert_eq!(calls, [args], "{args:?}");
        assert_eq!(sandbox.outcome(), "pass", "{args:?}");
    }
    let output = sandbox.gh(&["api", "-X", "POST", labels], &[])?;
    assert_eq!(printed(&output), ok("write ok\n"));
    // Without jq on PATH a --jq read is not cached and asks only once.
    let before = sandbox.calls().len();
    sandbox.gh(&["api", "repos/o/r/milestones", "--jq", ".[0]"], &[])?;
    assert_eq!(sandbox.calls().len(), before + 1);
    assert_eq!(sandbox.outcome(), "pass");
    Ok(())
}

#[test]
fn a_gh_api_get_that_reaches_gh_logs_why() -> Outcome {
    let sandbox = Sandbox::new()?;
    let route = "repos/o/r/milestones";
    let token = ("GH_TOKEN", "ghp_why");
    for (args, variable, reason) in [
        (&["api", route][..], ("GITHUB_QUOTA_CACHE", "off"), "off"),
        (&["api", route], ("GH_FORCE_TTY", "1"), "tty"),
        (&["api", route, "--slurp"], token, "flag:--slurp"),
        (
            &["api", route, "--template=hidden1"],
            token,
            "flag:--template",
        ),
        (&["api", route, "-thidden2"], token, "flag:-t"),
        (&["api", route, "--hidden_3"], token, "flag"),
        // The fake `gh` is alone on `PATH`.
        (&["api", route, "--jq", ".hidden4"], token, "jq"),
        (
            &["api", "-XGET", "repos/{owner}/{repo}/labels"],
            token,
            "route",
        ),
        (&["api", "https://example.com/hidden6"], token, "route"),
        (
            &["api", route, "-H", "If-None-Match: hidden7"],
            token,
            "other",
        ),
    ] {
        sandbox.gh(args, &[variable])?;
        let line = sandbox.log().pop().ok_or("no log line")?;
        assert_eq!(line[9..], ["pass", reason], "{args:?}");
        assert!(!line.join("\t").contains("hidden_"), "{args:?}");
        for value in ["hidden1", "hidden2", "hidden4", "hidden7", "ghp_why"] {
            assert!(!line.join("\t").contains(value), "{args:?}");
        }
    }
    Ok(())
}

#[test]
fn a_failed_jq_filter_logs_jq() -> Outcome {
    let name = if cfg!(windows) { "jq.exe" } else { "jq" };
    let Some(jq) = which(name) else {
        eprintln!("skipped: no jq");
        return Ok(());
    };
    let sandbox = Sandbox::new()?;
    let directory = jq.parent().ok_or("jq has no directory")?;
    let path = std::env::join_paths([sandbox.root.join("fake"), directory.to_owned()])?;
    let path = path.to_str().ok_or("PATH is not UTF-8")?;
    let args = ["api", "repos/o/r/milestones", "--jq", ".[0] | error"];
    sandbox.gh(&args, &[("PATH", path)])?;
    let line = sandbox.log().pop().ok_or("no log line")?;
    assert_eq!(line[9..], ["pass", "jq"]);
    assert_eq!(sandbox.calls().pop().unwrap_or_default(), args);
    Ok(())
}

#[test]
fn a_read_of_the_rate_limit_runs_gh_without_the_cache() -> Outcome {
    let sandbox = Sandbox::new()?;
    let condition = "If-None-Match: W/\"r1\"";
    for route in ["rate_limit", "/rate_limit"] {
        sandbox.upstream(route, "W/\"r1\"", "{\"rate\":1}");
    }
    let token = ("GH_TOKEN", "ghp_rate");
    for (args, variable) in [
        (&["api", "rate_limit"][..], token),
        (&["api", "/rate_limit"], token),
        (&["api", "--silent", "rate_limit"], token),
        (&["api", "rate_limit", "--jq", ".rate"], token),
        (&["api", "rate_limit", "--paginate", "--slurp"], token),
        (&["api", "rate_limit", "--template", "x"], token),
        (&["api", "rate_limit", "-i", "-H", condition], token),
        (&["api", "rate_limit"], ("GITHUB_QUOTA_CACHE", "off")),
        (&["api", "rate_limit"], ("GH_FORCE_TTY", "1")),
    ] {
        let before = sandbox.calls().len();
        sandbox.gh(args, &[variable])?;
        // One call, as written: no token is asked for and no `-i` added.
        let calls: Vec<_> = sandbox.calls().split_off(before);
        assert_eq!(calls, [args], "{args:?}");
        let line = sandbox.log().pop().ok_or("no log line")?;
        assert_eq!(line[9..], ["pass", "route"], "{args:?} {variable:?}");
        assert!(sandbox.cache_files().is_empty(), "{args:?}");
    }
    let output = sandbox.gh(&["api", "rate_limit"], &[token])?;
    assert_eq!(printed(&output), ok("{\"rate\":1}"));
    Ok(())
}

#[test]
fn an_unused_entry_of_the_rate_limit_is_pruned() -> Outcome {
    let sandbox = Sandbox::new()?;
    sandbox.upstream("rate_limit", "W/\"r1\"", "{}");
    // What an older pinax stored: a read does not use it any more.
    let old = sandbox.cached("rate-limit.cache", 1, 8 * DAY)?;
    let used = fs::metadata(&old)?.modified()?;
    sandbox.gh(&["api", "rate_limit"], &[])?;
    assert_eq!(fs::metadata(&old)?.modified()?, used);
    sandbox.store_again("W/\"e1\"")?;
    assert!(!old.exists());
    Ok(())
}

#[test]
fn graphql_another_method_and_a_conditional_read_log_no_reason() -> Outcome {
    let sandbox = Sandbox::new()?;
    let route = "repos/o/r/milestones";
    let condition = "If-None-Match: W/\"e1\"";
    for (args, variables) in [
        (&["api", "graphql", "-f", "query={a}"][..], &[][..]),
        (&["api", "-X", "POST", route], &[]),
        (&["api", "-XHEAD", route], &[]),
        (&["api", route, "-f", "name=x"], &[]),
        (&["api", route, "-i", "-H", condition], &[]),
        (
            &["api", route, "-i", "-H", condition],
            &[("GITHUB_QUOTA_CACHE", "off")],
        ),
    ] {
        sandbox.gh(args, variables)?;
        let line = sandbox.log().pop().ok_or("no log line")?;
        assert_eq!(line.len(), 10, "{args:?} {variables:?}");
    }
    Ok(())
}

#[test]
fn stdin_stderr_and_the_exit_code_are_those_of_gh() -> Outcome {
    let sandbox = Sandbox::new()?;
    let failing = sandbox.gh(&["fail"], &[])?;
    assert_eq!(
        printed(&failing),
        (String::new(), "boom\n".to_owned(), Some(7))
    );
    let mut child = sandbox
        .command(PINAX)
        .args(["gh", "api", "graphql", "--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(b"{\"query\":\"{a}\"}")?;
    let output = child.wait_with_output()?;
    assert_eq!(printed(&output), ok("graphql {\"query\":\"{a}\"}"));
    Ok(())
}

#[test]
fn a_graphql_call_is_logged_with_its_operation_name_and_no_argument() -> Outcome {
    let sandbox = Sandbox::new()?;
    sandbox.gh(
        &[
            "api",
            "graphql",
            "-f",
            "query={ search(query: \"secret\") { issueCount } }",
        ],
        &[],
    )?;
    let log = sandbox.log();
    let line = log.last().ok_or("no log line")?;
    assert_eq!(line[7..9], ["POST", "api graphql search"]);
    assert!(!log.concat().concat().contains("secret"));
    Ok(())
}

#[test]
fn the_cache_can_be_turned_off() -> Outcome {
    let sandbox = Sandbox::new()?;
    let args = ["api", "repos/o/r/milestones"];
    sandbox.gh(&args, &[("GITHUB_QUOTA_CACHE", "off")])?;
    assert_eq!(sandbox.calls(), [args]);
    assert_eq!(sandbox.outcome(), "pass");

    Ok(())
}

/// The lines of the log end in `miss` and `status:<code>`.
fn refused(sandbox: &Sandbox, code: &str) -> Outcome {
    let line = sandbox.log().pop().ok_or("no log line")?;
    assert_eq!(line[9..], ["miss", &format!("status:{code}")]);
    Ok(())
}

#[test]
fn an_error_of_a_read_is_that_of_gh_from_one_request() -> Outcome {
    let sandbox = Sandbox::new()?;
    let route = "repos/o/r/issues/1/parent";
    for (status, code) in [
        ("404 Not Found", "404"),
        ("403 Forbidden", "403"),
        ("502 Bad Gateway", "502"),
    ] {
        sandbox.upstream(route, &format!("!{status}"), "{\"message\":\"No\"}");
        // What `gh api <route>` itself prints.
        let gh = sandbox
            .command(sandbox.root.join("fake").join(GH))
            .args(["api", route])
            .output()?;
        assert_eq!(gh.status.code(), Some(1));

        let before = sandbox.calls().len();
        let output = sandbox.gh(&["api", route], &[("GH_TOKEN", "ghp_error")])?;

        assert_eq!(output.stdout, gh.stdout, "{status}");
        assert_eq!(output.stderr, gh.stderr, "{status}");
        assert_eq!(output.status.code(), gh.status.code(), "{status}");
        assert_eq!(sandbox.api_calls(before), [["api", route, "-i"]]);
        assert_eq!(sandbox.calls().len(), before + 1, "{status}");
        assert_eq!(sandbox.cache_files(), Vec::<PathBuf>::new(), "{status}");
        refused(&sandbox, code)?;
    }
    Ok(())
}

#[test]
fn an_error_is_not_filtered_and_silent_prints_nothing_of_it() -> Outcome {
    let sandbox = Sandbox::new()?;
    // Never run for an error: a `jq` that would fail is enough to be found.
    let jq = if cfg!(windows) { "jq.exe" } else { "jq" };
    link(
        &sandbox.root.join("fake").join(GH),
        &sandbox.root.join("fake").join(jq),
    )?;
    let route = "repos/o/r/missing";
    let body = "{\"message\":\"Not Found\"}";
    for (flags, stdout) in [
        (&["--jq", ".message"][..], body.to_owned()),
        (&["--silent"], String::new()),
        (&["--jq", ".message", "--silent"], String::new()),
        (&["--paginate"], body.to_owned()),
        (&["--paginate", "--slurp"], format!("[{body}]")),
    ] {
        let before = sandbox.calls().len();
        let args = [&["api", route][..], flags].concat();
        let output = sandbox.gh(&args, &[("GH_TOKEN", "ghp_error")])?;
        let stderr = "gh: Not Found (HTTP 404)\n".to_owned();
        assert_eq!(printed(&output), (stdout, stderr, Some(1)), "{flags:?}");
        assert_eq!(sandbox.calls().len(), before + 1, "{flags:?}");
        refused(&sandbox, "404")?;
    }
    Ok(())
}

#[test]
fn an_answer_without_a_status_line_runs_gh() -> Outcome {
    let sandbox = Sandbox::new()?;
    let args = ["api", "repos/o/r/milestones"];
    // No connection: the request fails, and so does the call of `gh`.
    let output = sandbox.gh(
        &args,
        &[("GH_TOKEN", "ghp_off"), ("FAKE_GH_SERVER", "127.0.0.1:0")],
    )?;
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(
        sandbox.api_calls(0),
        [&["api", args[1], "-i"][..], &args[..]]
    );
    assert_eq!(sandbox.outcome(), "pass");
    Ok(())
}

const DAY: Duration = Duration::from_hours(24);
const MIB: u64 = 1024 * 1024;

#[test]
fn a_store_prunes_at_most_once_a_minute() -> Outcome {
    let sandbox = Sandbox::new()?;
    sandbox.store_again("W/\"e1\"")?;
    let old = sandbox.cached("old.cache", 1, 8 * DAY)?;

    sandbox.store_again("W/\"e2\"")?;
    assert!(old.exists(), "pruned a second time within the minute");

    sandbox.pruned(Duration::from_secs(61))?;
    sandbox.store_again("W/\"e3\"")?;
    assert!(!old.exists(), "not pruned after a minute");

    // The marker says when, and no pruning removes it, however old.
    let old = sandbox.cached("old.cache", 1, 8 * DAY)?;
    sandbox.pruned(30 * DAY)?;
    sandbox.store_again("W/\"e4\"")?;
    assert!(!old.exists());
    let marked = fs::metadata(sandbox.cache().join(".pruned"))?.modified()?;
    assert!(marked.elapsed()? < Duration::from_secs(60));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let file = fs::metadata(sandbox.cache().join(".pruned"))?;
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }
    Ok(())
}

#[test]
fn the_cache_holds_256_mib_without_a_setting() -> Outcome {
    let sandbox = Sandbox::new()?;
    let older = sandbox.cached("older.cache", 100 * MIB, 2 * DAY)?;
    let newer = sandbox.cached("newer.cache", 200 * MIB, DAY)?;

    sandbox.store_again("W/\"e1\"")?;

    assert!(!older.exists(), "above the limit");
    assert!(newer.exists(), "below the limit");
    Ok(())
}

#[test]
fn cache_size_sets_the_limit_of_the_cache() -> Outcome {
    let sandbox = Sandbox::new()?;
    let set = sandbox
        .command(PINAX)
        .args(["config", "set", "cache-size", "1"])
        .output()?;
    assert_eq!(set.status.code(), Some(0), "{set:?}");
    let older = sandbox.cached("older.cache", MIB / 2 + 1, 2 * DAY)?;
    let newer = sandbox.cached("newer.cache", MIB / 2, DAY)?;

    sandbox.store_again("W/\"e1\"")?;

    assert!(!older.exists(), "the least recently used goes first");
    assert!(newer.exists());
    assert_eq!(sandbox.cache_files().len(), 2, "with the new entry");
    Ok(())
}

#[test]
fn an_invalid_cache_size_leaves_the_call_and_the_default_limit() -> Outcome {
    let sandbox = Sandbox::new()?;
    // Where the configuration file is, on Windows too.
    let directory = sandbox.root.join("pinax");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("config.toml"), "cache-size = 0\n")?;
    let entry = sandbox.cached("kept.cache", 100 * MIB, DAY)?;

    let output = sandbox.store_again("W/\"e1\"")?;

    assert_eq!(printed(&output), ok("[]"));
    assert!(entry.exists());
    Ok(())
}

#[test]
fn a_broken_entry_is_a_miss_and_an_unwritable_cache_still_answers() -> Outcome {
    let sandbox = Sandbox::new()?;
    let args = ["api", "repos/o/r/milestones"];
    sandbox.gh(&args, &[])?;
    for file in sandbox.cache_files() {
        fs::write(file, "{not json")?;
    }
    let before = sandbox.calls().len();
    let output = sandbox.gh(&args, &[])?;
    assert_eq!(printed(&output), ok("[{\"title\":\"M1\"}]"));
    assert_eq!(sandbox.outcome(), "miss");
    assert_eq!(
        sandbox.api_calls(before),
        [["api", "repos/o/r/milestones", "-i"]]
    );

    let blocked = sandbox.root.join("blocked");
    fs::write(&blocked, "a file, not a directory")?;
    let blocked = blocked.to_str().ok_or("not UTF-8")?;
    let output = sandbox.gh(&args, &[("XDG_STATE_HOME", blocked)])?;
    assert_eq!(printed(&output), ok("[{\"title\":\"M1\"}]"));
    Ok(())
}

#[test]
fn a_line_has_the_columns_of_github_quota_and_no_secret() -> Outcome {
    let sandbox = Sandbox::new()?;
    sandbox.gh(
        &[
            "api",
            "repos/o/r/issues?token=q1",
            "-f",
            "title=f1",
            "-H",
            "Authorization: token h1",
        ],
        &[
            ("GH_TOKEN", "ghs_app1"),
            ("CLAUDECODE", "1"),
            ("DELIVER_RUN", "run\t7"),
        ],
    )?;
    sandbox.gh(
        &["run", "list"],
        &[("GITHUB_TOKEN", "ghp_tok1"), ("OPENCODE", "1")],
    )?;

    let log = sandbox.log();
    let tail: Vec<Vec<&str>> = log
        .iter()
        .map(|line| line.iter().skip(4).map(String::as_str).collect())
        .collect();
    assert_eq!(
        tail,
        [
            [
                "run 7",
                "claude",
                "app",
                "POST",
                "api repos/o/r/issues",
                "pass"
            ],
            ["-", "opencode", "login-env", "-", "run list", "pass"],
        ]
    );
    for line in &log {
        assert_eq!(line.len(), 10);
        assert!(line[0].len() == 20 && line[0].ends_with('Z'), "{}", line[0]);
        #[cfg(unix)]
        assert_ne!(line[1], "-", "the parent");
        assert_eq!(
            fs::canonicalize(&line[3])?,
            fs::canonicalize(&sandbox.root)?
        );
        let text = line.join("\t");
        for secret in ["ghs_app1", "ghp_tok1", "f1", "h1", "q1", "Authorization"] {
            assert!(!line[7..].join("\t").contains(secret), "{secret}: {text}");
        }
    }
    Ok(())
}

#[test]
fn no_gh_on_path_is_127() -> Outcome {
    let sandbox = Sandbox::new()?;
    let output = sandbox
        .command(PINAX)
        .args(["gh", "--version"])
        .env("PATH", sandbox.path(&["none"]))
        .output()?;
    assert_eq!(output.status.code(), Some(127));
    assert!(printed(&output).1.contains("no gh on PATH"));
    Ok(())
}

/// A store of `github.com/o/<repo>`, as a refresh would have made it.
fn store(sandbox: &Sandbox, repo: &str) -> pinax::Result<Mirror> {
    Mirror::open_in(
        &sandbox.root.join("state").join("pinax"),
        "github.com",
        "o",
        repo,
    )
}

/// The numbers marked, `None` for the whole repository.
fn marked(mirror: &Mirror) -> pinax::Result<Option<Vec<u64>>> {
    let stale = mirror.stale()?;
    Ok((!stale.all).then(|| stale.numbers.into_iter().collect()))
}

#[test]
#[expect(clippy::too_many_lines, reason = "a table of the forms")]
fn each_write_marks_the_issues_it_names() -> Outcome {
    for (args, expected) in [
        (
            &["issue", "edit", "3", "4", "--title", "9", "-R", "o/r"][..],
            Some(vec![3, 4]),
        ),
        (
            &["issue", "edit", "3", "--add-blocked-by", "5,#6", "-Ro/r"],
            Some(vec![3, 5, 6]),
        ),
        (
            &["issue", "close", "#7", "-r", "completed", "--repo=o/r"],
            Some(vec![7]),
        ),
        (
            &["issue", "reopen", "https://github.com/o/r/issues/8"],
            Some(vec![8]),
        ),
        (&["issue", "create", "-t", "x", "-R", "o/r"], Some(vec![42])),
        (&["issue", "close", "a-branch", "-R", "o/r"], None),
        (
            &["pr", "merge", "12", "-sd", "-R", "github.com/o/r"],
            Some(vec![12]),
        ),
        (&["pr", "create", "--fill", "-R", "o/r"], None),
        (
            &["pr", "edit", "5", "--add-label", "x", "-R", "o/r"],
            Some(vec![5]),
        ),
        (&["pr", "edit", "-m", "3", "5", "-R", "o/r"], Some(vec![5])),
        (&["pr", "close", "5", "-R", "o/r"], Some(vec![5])),
        (
            &["pr", "close", "-dc", "3", "#5", "-R", "o/r"],
            Some(vec![5]),
        ),
        (&["pr", "reopen", "5", "-R", "o/r"], Some(vec![5])),
        (&["pr", "ready", "5", "-R", "o/r"], Some(vec![5])),
        (&["pr", "ready", "--undo", "5", "-R", "o/r"], Some(vec![5])),
        (
            &["pr", "comment", "5", "-b", "x", "-R", "o/r"],
            Some(vec![5]),
        ),
        (
            &["pr", "comment", "https://github.com/o/r/pull/5", "-bx"],
            Some(vec![5]),
        ),
        // An unknown flag: 5 may be its value or the pull request.
        (&["pr", "edit", "--new", "5", "6", "-R", "o/r"], None),
        (&["pr", "edit", "a-branch", "-R", "o/r"], None),
        (&["pr", "close", "me:a-branch", "-R", "o/r"], None),
        (&["pr", "comment", "-b", "x", "-R", "o/r"], None),
        (
            &["pr", "merge", "https://github.com/O/R/pull/12"],
            Some(vec![12]),
        ),
        // An unknown flag: 12 may be its value.
        (&["pr", "merge", "--new", "12", "-R", "o/r"], None),
        (
            &["pr", "merge", "--squash", "https://github.com/o/r/pull/12"],
            Some(vec![12]),
        ),
        (
            &["pr", "merge", "--rebase", "https://github.com/o/r/pull/12"],
            Some(vec![12]),
        ),
        (&["api", "-X", "PATCH", "repos/o/r/issues/9"], Some(vec![9])),
        (
            &["api", "-XDELETE", "/repos/o/r/issues/10/labels/a"],
            Some(vec![10]),
        ),
        (
            &["api", "repos/o/r/issues/11/comments", "-f", "body=x"],
            Some(vec![11]),
        ),
        (&["api", "--method=POST", "repos/o/r/issues"], None),
        (
            &["api", "-X", "DELETE", "repos/o/r/issues/comments/5"],
            None,
        ),
        // The copy has no comment 5.
        (&["api", "-X", "PATCH", "repos/o/r/issues/comments/5"], None),
        (
            &["issue", "comment", "13", "-b", "x", "-R", "o/r"],
            Some(vec![13]),
        ),
        (
            &["issue", "comment", "--edit-last", "14", "-Ro/r"],
            Some(vec![14]),
        ),
        (
            &["issue", "delete", "--yes", "15", "-R", "o/r"],
            Some(vec![15]),
        ),
        (
            &["issue", "lock", "16", "-r", "spam", "-R", "o/r"],
            Some(vec![16]),
        ),
        (&["issue", "unlock", "17", "-R", "o/r"], Some(vec![17])),
        (&["issue", "pin", "18", "-R", "o/r"], Some(vec![18])),
        (&["issue", "unpin", "19", "-R", "o/r"], Some(vec![19])),
        (
            &["issue", "develop", "-c", "20", "-R", "o/r"],
            Some(vec![20]),
        ),
        (
            &["issue", "artifact", "create", "21", "7.md", "-R", "o/r"],
            Some(vec![21]),
        ),
        (
            &["issue", "artifact", "edit", "22", "2", "-b", "x", "-Ro/r"],
            Some(vec![22]),
        ),
        (
            &["issue", "artifact", "delete", "23", "2", "--yes", "-Ro/r"],
            Some(vec![23]),
        ),
        (
            &["issue", "transfer", "24", "o/other", "-R", "o/r"],
            Some(vec![24]),
        ),
        (&["issue", "transfer", "24", "o/r", "-R", "o/other"], None),
        (
            &["api", "-X", "PUT", "repos/o/r/issues/25/labels"],
            Some(vec![25]),
        ),
        (
            &["api", "-X", "PUT", "repos/o/r/pulls/26/merge"],
            Some(vec![26]),
        ),
    ] {
        let sandbox = Sandbox::new()?;
        let mirror = store(&sandbox, "r")?;
        let output = sandbox.gh(args, &[])?;
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(marked(&mirror)?, expected, "{args:?}");
        assert_eq!(sandbox.calls(), [args], "{args:?}");
    }
    Ok(())
}

#[test]
#[expect(clippy::too_many_lines, reason = "a table of the forms")]
fn a_graphql_mutation_marks_its_repository_and_a_query_nothing() -> Outcome {
    let mutation = "mutation($id: ID!) { closeIssue(input: {issueId: $id}) { clientMutationId } }";
    let query = "query { viewer { login } }";
    let inline = |document: &str| format!("query={document}");
    let body = |document: &str, variables: &str| {
        format!("{{\"query\":\"{document}\",\"variables\":{variables}}}")
    };
    // The arguments, stdin, `GH_REPO` and whether the repository is marked.
    for (args, stdin, repository, expected) in [
        (vec!["-f".to_owned(), inline(mutation)], "", "o/r", true),
        (vec![format!("-F{}", inline(mutation))], "", "o/r", true),
        (
            vec![format!("--raw-field={}", inline(mutation))],
            "",
            "o/r",
            true,
        ),
        (
            vec!["-F".to_owned(), "query=@mutation.graphql".to_owned()],
            "",
            "o/r",
            true,
        ),
        (
            vec!["-F".to_owned(), "query=@-".to_owned()],
            mutation,
            "o/r",
            true,
        ),
        (
            vec!["--input".to_owned(), "mutation.json".to_owned()],
            "",
            "o/other",
            true,
        ),
        (
            vec!["--input".to_owned(), "-".to_owned()],
            &body("mutation { a }", "{}"),
            "o/r",
            true,
        ),
        (
            vec![
                "-f".to_owned(),
                inline(mutation),
                "-f".to_owned(),
                "owner=o".to_owned(),
                "-F".to_owned(),
                "name=r".to_owned(),
            ],
            "",
            "o/other",
            true,
        ),
        (vec!["-f".to_owned(), inline(query)], "", "o/r", false),
        (
            vec!["-F".to_owned(), "query=@query.graphql".to_owned()],
            "",
            "o/r",
            false,
        ),
        (
            vec!["-F".to_owned(), "query=@-".to_owned()],
            query,
            "o/r",
            false,
        ),
        (
            vec!["--input=-".to_owned()],
            &body(query, "{}"),
            "o/r",
            false,
        ),
        (
            vec![
                "--hostname".to_owned(),
                "ghe.example.com".to_owned(),
                "-f".to_owned(),
                inline(mutation),
            ],
            "",
            "github.com/o/r",
            false,
        ),
    ] {
        let sandbox = Sandbox::new()?;
        let mirror = store(&sandbox, "r")?;
        fs::write(sandbox.root.join("mutation.graphql"), mutation)?;
        fs::write(sandbox.root.join("query.graphql"), query)?;
        fs::write(
            sandbox.root.join("mutation.json"),
            body("mutation { a }", "{\"owner\":\"o\",\"repo\":\"r\"}"),
        )?;
        let mut child = sandbox
            .command(PINAX)
            .args(["gh", "api", "graphql"])
            .args(&args)
            .env("GH_REPO", repository)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("no stdin")?
            .write_all(stdin.as_bytes())?;
        let output = child.wait_with_output()?;
        assert_eq!(
            printed(&output),
            ok(&format!("graphql {stdin}")),
            "{args:?}"
        );
        assert_eq!(mirror.stale()?.all, expected, "{args:?}");
        assert!(mirror.stale()?.numbers.is_empty(), "{args:?}");
    }
    Ok(())
}

#[test]
fn the_repository_comes_from_the_environment_or_the_git_remote() -> Outcome {
    let sandbox = Sandbox::new()?;
    let (named, remote) = (store(&sandbox, "named")?, store(&sandbox, "remote")?);
    let git = which(if cfg!(windows) { "git.exe" } else { "git" }).ok_or("no git")?;
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", "git@github.com:o/remote.git"],
    ] {
        let status = sandbox.command(&git).args(args).status()?;
        assert!(status.success());
    }
    let path = std::env::join_paths([
        sandbox.root.join("fake"),
        git.parent().ok_or("git has no directory")?.to_owned(),
    ])?;
    let path = path.to_str().ok_or("PATH is not UTF-8")?;

    sandbox.gh(&["issue", "close", "1"], &[("PATH", path)])?;
    let placeholders = ["api", "-X", "PATCH", "repos/{owner}/{repo}/issues/2"];
    sandbox.gh(&placeholders, &[("PATH", path)])?;
    sandbox.gh(&["issue", "close", "3"], &[("GH_REPO", "o/named")])?;
    let elsewhere = ["api", "-XPATCH", "repos/o/named/issues/4", "--hostname"];
    sandbox.gh(&[&elsewhere[..], &["ghe.example.com"]].concat(), &[])?;
    sandbox.gh(&["issue", "close", "5"], &[("GH_HOST", "ghe.example.com")])?;

    assert_eq!(marked(&remote)?, Some(vec![1, 2]));
    assert_eq!(marked(&named)?, Some(vec![3]));
    // A repository without a store gets none.
    assert!(
        !sandbox
            .root
            .join("state")
            .join("pinax")
            .join("ghe.example.com")
            .exists()
    );
    Ok(())
}

#[test]
fn a_failed_write_marks_nothing() -> Outcome {
    let sandbox = Sandbox::new()?;
    let mirror = store(&sandbox, "r")?;
    for args in [
        &["issue", "close", "1", "-R", "o/r"][..],
        &["issue", "create", "-R", "o/r"],
    ] {
        let output = sandbox.gh(args, &[("FAKE_GH_FAIL", "1")])?;
        assert_eq!(
            printed(&output),
            (String::new(), "boom\n".to_owned(), Some(7))
        );
    }
    assert!(mirror.stale()?.is_empty());
    Ok(())
}

#[test]
fn a_failing_store_write_leaves_the_call_as_it_was() -> Outcome {
    let sandbox = Sandbox::new()?;
    let path = store(&sandbox, "r")?.path().to_owned();
    for file in ["store.db-wal", "store.db-shm"] {
        let _ = fs::remove_file(path.with_file_name(file));
    }
    fs::write(
        &path,
        "not a database, but long enough to be read as a header",
    )?;

    for (args, stdout) in [
        (&["issue", "close", "1", "-R", "o/r"][..], "write ok\n"),
        (&["issue", "comment", "1", "-R", "o/r"], "write ok\n"),
        (
            &["api", "-X", "PUT", "repos/o/r/pulls/1/merge"],
            "write ok\n",
        ),
        (
            &[
                "api",
                "graphql",
                "-f",
                "query=mutation { a }",
                "-f",
                "owner=o",
                "-f",
                "name=r",
            ],
            "graphql ",
        ),
        (
            &["issue", "create", "-R", "o/r"],
            "https://github.com/o/r/issues/42\n",
        ),
    ] {
        assert_eq!(printed(&sandbox.gh(args, &[])?), ok(stdout));
    }
    let errors = fs::read_to_string(sandbox.root.join("state/gh-calls/errors.log"))?;
    assert_eq!(errors.lines().count(), 5, "{errors}");
    assert!(errors.contains("github.com/o/r"), "{errors}");
    // The report reads what the wrapper wrote; a call may end after midnight.
    let mut writes = 0;
    let mut repositories = Vec::new();
    let days: std::collections::BTreeSet<&str> =
        errors.lines().filter_map(|line| line.get(..10)).collect();
    for day in days {
        let output = sandbox
            .command(PINAX)
            .args(["report", "--json", "--day", day])
            .output()?;
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        writes += report["not_marked"]["writes"].as_u64().ok_or("writes")?;
        let groups = report["not_marked"]["groups"].as_array().ok_or("groups")?;
        repositories.extend(groups.iter().map(|group| group["repo"].clone()));
    }
    assert_eq!(writes, 5);
    assert!(repositories.contains(&"github.com/o/r".into()), "{errors}");
    Ok(())
}

/// `gh issue view` against a mirror of `o/r` that a refresh from the fake
/// GitHub of [`fixture`] made, with issue 7 and its details written beside.
mod issue_view {
    use pinax::{Actor, Issue, IssueMilestone, Label, State};
    use serde_json::Value;

    use super::*;
    use crate::fixture::{Fixture, check};

    /// Issue 7 in `--json title,labels`: the labels in the order they were
    /// created, not by name.
    const TITLE_AND_LABELS: &str = concat!(
        r#"{"labels":[{"id":"LA_kwDOWab3T88AAAADJ7t1_g","name":"ready","description":"Accepted for unattended work","color":"0e8a16"},"#,
        r#"{"id":"LA_kwDOWab3T88AAAADJ7t2Bg","name":"bug","description":"","color":"d73a4a"}],"#,
        r#""title":"[PBI] seven <b> & co"}"#,
        "\n"
    );

    pub(super) struct Mirrored {
        fixture: Fixture,
        /// The fake `gh`, and `jq` when the machine has it.
        path: OsString,
        /// The fake `gh` alone.
        without_jq: OsString,
    }

    pub(super) fn seven() -> Issue {
        Issue {
            number: 7,
            title: "[PBI] seven <b> & co".to_owned(),
            body: "line\r\nnext \u{2028}".to_owned(),
            author: Some("octocat".to_owned()),
            state: State::Closed,
            state_reason: Some("completed".to_owned()),
            milestone: Some("M001 first".to_owned()),
            labels: vec!["bug".to_owned(), "ready".to_owned()],
            assignees: vec!["hubot".to_owned()],
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            updated_at: "2026-12-02T00:00:00Z".to_owned(),
            closed_at: Some("2026-12-02T00:00:00Z".to_owned()),
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: Vec::new(),
            node_id: Some("I_kwDOWab3T88AAAABqiNVFw".to_owned()),
            author_details: Some(Actor {
                id: "MDQ6VXNlcjU4MzIzMQ==".to_owned(),
                login: "octocat".to_owned(),
                name: Some("The Octocat".to_owned()),
                is_bot: false,
            }),
            milestone_details: Some(IssueMilestone {
                number: 1,
                title: "M001 first".to_owned(),
                description: None,
                due_on: None,
            }),
            label_details: vec![
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t2Bg".to_owned(),
                    name: "bug".to_owned(),
                    color: "d73a4a".to_owned(),
                    description: None,
                },
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t1_g".to_owned(),
                    name: "ready".to_owned(),
                    color: "0e8a16".to_owned(),
                    description: Some("Accepted for unattended work".to_owned()),
                },
            ],
            assignee_details: vec![Actor {
                id: "MDQ6VXNlcjQ4MDkzOA==".to_owned(),
                login: "hubot".to_owned(),
                name: None,
                is_bot: false,
            }],
            project_items: Vec::new(),
        }
    }

    impl Mirrored {
        fn new() -> Result<Self, Box<dyn Error>> {
            Self::started(false)
        }

        /// With `no_closes` no pull request of the fake GitHub closes an issue.
        pub(super) fn started(no_closes: bool) -> Result<Self, Box<dyn Error>> {
            let files: &[_] = if no_closes { &[("no-closes", "")] } else { &[] };
            let mirrored = Self::with_files(files)?;
            mirrored.mirror()?.write_issue(&seven())?;
            Ok(mirrored)
        }

        /// The copy as the first refresh makes it, with `files` in the root of
        /// the fixture.
        pub(super) fn with_files(files: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
            let fixture = Fixture::new()?;
            for (name, text) in files {
                fs::write(fixture.root.join(name), text)?;
            }
            let fake = fixture.root.join("fake");
            fs::create_dir_all(&fake)?;
            let examples = Path::new(PINAX).with_file_name("examples");
            let fake_gh = format!("fake_gh{}", std::env::consts::EXE_SUFFIX);
            link(&examples.join(fake_gh), &fake.join(GH))?;
            let jq = which(if cfg!(windows) { "jq.exe" } else { "jq" });
            // `git` too: `gh pr view` without a number asks it for the branch.
            let git = which(if cfg!(windows) { "git.exe" } else { "git" });
            let directories = std::iter::once(fake.clone()).chain(
                [jq, git]
                    .into_iter()
                    .flatten()
                    .filter_map(|program| Some(program.parent()?.to_owned())),
            );
            let path = std::env::join_paths(directories)?;
            let without_jq = std::env::join_paths([fake])?;
            // The first refresh, as `pinax init` makes it.
            let refresh = fixture
                .command(PINAX)
                .args(["refresh", "--repo", "o/r"])
                .output()?;
            assert_eq!(refresh.status.code(), Some(0), "{:?}", printed(&refresh));
            Ok(Self {
                fixture,
                path,
                without_jq,
            })
        }

        pub(super) fn mirror(&self) -> pinax::Result<Mirror> {
            Mirror::open_in(&self.fixture.root.join("pinax"), "github.com", "o", "r")
        }

        fn git(&self, args: &[&str]) -> Outcome {
            let output = self.fixture.command("git").args(args).output()?;
            let code = output.status.code();
            assert_eq!(code, Some(0), "{args:?} {:?}", printed(&output));
            Ok(())
        }

        /// The outcome `pinax refresh` prints.
        fn refresh(&self) -> Result<String, Box<dyn Error>> {
            let mut command = self.fixture.command(PINAX);
            let output = command.args(["refresh", "--repo", "o/r"]).output()?;
            let (stdout, ..) = printed(&output);
            let (outcome, _) = stdout.split_once(':').ok_or("no outcome")?;
            Ok(outcome.to_owned())
        }

        pub(super) fn gh(
            &self,
            args: &[&str],
            variables: &[(&str, &str)],
        ) -> std::io::Result<Output> {
            let mut command = self.fixture.command(PINAX);
            command
                .arg("gh")
                .args(args)
                .env("PATH", &self.path)
                .env("FAKE_GH_CALLS", self.fixture.root.join("calls"))
                .envs(variables.iter().copied())
                .output()
        }

        /// The file that makes the fake GitHub of a refresh fail.
        pub(super) fn broken(&self) -> PathBuf {
            self.fixture.root.join("broken")
        }

        /// The requests to the fake GitHub a refresh asks.
        pub(super) fn requests(&self) -> usize {
            self.fixture.requests().len()
        }

        pub(super) fn configure(&self, text: &str) -> std::io::Result<()> {
            fs::write(self.fixture.root.join("pinax").join("config.toml"), text)
        }

        /// What `pinax report --json` prints.
        pub(super) fn report(&self) -> Result<Value, Box<dyn Error>> {
            let mut command = self.fixture.command(PINAX);
            let output = command.args(["report", "--json"]).output()?;
            Ok(serde_json::from_slice(&output.stdout)?)
        }

        /// The routes the fake `gh` was asked for after the first `since`
        /// calls.
        pub(super) fn routes(&self, since: usize) -> Vec<String> {
            fs::read_to_string(self.fixture.root.join("calls"))
                .unwrap_or_default()
                .lines()
                .skip(since)
                .filter_map(|line| serde_json::from_str::<Vec<String>>(line).ok())
                .filter(|args| args.first().is_some_and(|arg| arg == "api"))
                .filter_map(|args| args.get(1).cloned())
                .collect()
        }

        /// The reads of one pull request the fake `gh` was asked for.
        pub(super) fn pull_reads(&self) -> usize {
            fs::read_to_string(self.fixture.root.join("calls"))
                .unwrap_or_default()
                .lines()
                .filter(|line| line.contains("repos/o/r/pulls/"))
                .count()
        }

        /// A directory for `git`: the one the wrapper runs in.
        pub(super) fn run_git(&self, args: &[&str]) -> Outcome {
            self.git(args)
        }

        /// The calls the fake `gh` got.
        pub(super) fn calls(&self) -> usize {
            fs::read_to_string(self.fixture.root.join("calls"))
                .unwrap_or_default()
                .lines()
                .count()
        }

        /// The calls after the first `since` without those the wrapper makes to
        /// read live: `gh auth token` and `gh api … -i`.
        pub(super) fn runs(&self, since: usize) -> usize {
            fs::read_to_string(self.fixture.root.join("calls"))
                .unwrap_or_default()
                .lines()
                .skip(since)
                .filter_map(|line| serde_json::from_str::<Vec<String>>(line).ok())
                .filter(|args| {
                    let own = args.starts_with(&["auth".to_owned(), "token".to_owned()])
                        || args.first().is_some_and(|arg| arg == "api")
                            && args.iter().any(|arg| arg == "-i");
                    !own
                })
                .count()
        }

        fn log(&self) -> String {
            let day = fs::read_dir(self.fixture.root.join("gh-calls"))
                .into_iter()
                .flatten()
                .flatten()
                .find(|day| day.path().extension().is_some_and(|kind| kind == "tsv"));
            day.map_or_default(|day| fs::read_to_string(day.path()).unwrap_or_default())
        }

        /// The columns of the last line from `cache` on.
        pub(super) fn tail(&self) -> Vec<String> {
            let log = self.log();
            let last = log.lines().last().unwrap_or_default();
            last.split('\t').skip(9).map(str::to_owned).collect()
        }

        pub(super) fn outcome(&self) -> String {
            self.tail().into_iter().next().unwrap_or_default()
        }

        /// The arguments of the last call the fake `gh` got.
        pub(super) fn last_call(&self) -> Vec<String> {
            let calls = fs::read_to_string(self.fixture.root.join("calls")).unwrap_or_default();
            serde_json::from_str(calls.lines().last().unwrap_or_default()).unwrap_or_default()
        }

        /// A store that was never refreshed, as an older pinax left it.
        fn empty_store(&self, repo: &str) -> pinax::Result<Mirror> {
            Mirror::open_in(&self.fixture.root.join("pinax"), "github.com", "o", repo)
        }

        /// The call reaches `gh` unchanged and its line ends with `reason`.
        fn passes_for(&self, args: &[&str], variables: &[(&str, &str)], reason: &str) -> Outcome {
            let before = self.calls();
            let output = self.gh(args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?} {variables:?}");
            assert_eq!(self.runs(before), 1, "{args:?} {variables:?}");
            assert_eq!(self.last_call(), args, "{variables:?}");
            assert_eq!(self.tail(), ["pass", reason], "{args:?} {variables:?}");
            Ok(())
        }
    }

    /// The call log names no repository: the query log does, however the call
    /// named it.
    #[test]
    fn an_answer_from_the_mirror_is_reported_under_its_repository() -> Outcome {
        let mirrored = Mirrored::new()?;
        let view = ["issue", "view", "7", "--json", "title"];
        for (args, variables) in [
            (&["-R", "o/r"][..], &[][..]),
            (&["--repo=O/R"], &[]),
            (&[], &[("GH_REPO", "o/r")]),
        ] {
            let output = mirrored.gh(&[&view[..], args].concat(), variables)?;
            assert_eq!(output.status.code(), Some(0), "{:?}", printed(&output));
            assert_eq!(mirrored.tail(), ["mirror"], "{args:?} {variables:?}");
        }

        let report = mirrored.report()?;
        let repositories = report["repositories"].as_array().ok_or("no repositories")?;
        assert_eq!(repositories.len(), 1, "{repositories:?}");
        assert_eq!(repositories[0]["repo"], "github.com/o/r");
        assert_eq!(repositories[0]["refreshes"], 1);
        assert_eq!(repositories[0]["answers"]["gh"], 3);
        Ok(())
    }

    #[test]
    fn a_read_of_a_store_that_was_never_refreshed_runs_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        let empty = mirrored.empty_store("other")?;
        let requests = mirrored.requests();

        for args in [
            &["issue", "view", "7", "--json", "title", "-R", "o/other"][..],
            &["issue", "list", "--json", "title", "-R", "o/other"],
        ] {
            mirrored.passes_for(args, &[], "no-store:o/other")?;
        }

        assert_eq!(mirrored.requests(), requests, "no refresh");
        assert!(!empty.is_refreshed()?);
        let report = mirrored.report()?;
        assert_eq!(
            report["not_mirrored"]["without_mirror"][0]["repo"],
            "o/other"
        );
        Ok(())
    }

    #[test]
    fn a_read_the_mirror_does_not_answer_logs_why() -> Outcome {
        let mirrored = Mirrored::new()?;
        let view = ["issue", "view", "7", "--json", "title", "-R", "o/r"];
        mirrored.passes_for(&view, &[("GITHUB_QUOTA_CACHE", "off")], "off")?;
        mirrored.passes_for(&view, &[("GH_FORCE_TTY", "1")], "tty")?;
        for (args, reason) in [
            (&["issue", "view", "7", "-R", "o/r"][..], "no-json"),
            (&["pr", "list", "-R", "o/r"], "no-json"),
            (
                &["issue", "list", "--json", "title", "-R", "o/other"],
                "no-store:o/other",
            ),
            (
                &["pr", "view", "10", "--json", "number,files", "-R", "o/r"],
                "field:files",
            ),
            (&["issue", "view", "7", "--web", "-R", "o/r"], "flag:--web"),
            (
                &["issue", "view", "99", "--json", "title", "-R", "o/r"],
                "missing",
            ),
            (
                &["pr", "view", "99", "--json", "title", "-R", "o/r"],
                "missing:number",
            ),
            (
                &["pr", "view", "feat/99-x", "--json", "title", "-R", "o/r"],
                "missing:branch",
            ),
            (
                &["issue", "list", "--json", "author", "-R", "o/r"],
                "detail",
            ),
            (
                &[
                    "pr",
                    "view",
                    "10",
                    "--json",
                    "closingIssuesReferences",
                    "-R",
                    "o/r",
                ],
                "detail",
            ),
        ] {
            mirrored.passes_for(args, &[], reason)?;
        }

        let config = mirrored.fixture.root.join("pinax").join("config.toml");
        fs::write(&config, "max-age = 0\n")?;
        fs::write(mirrored.fixture.root.join("broken"), "r 404\n")?;
        let list = ["issue", "list", "--json", "title", "-R", "o/r"];
        mirrored.passes_for(&list, &[], "refresh:o/r")
    }

    #[test]
    fn a_pr_view_the_copy_lacks_logs_the_kind_of_its_selector_only() -> Outcome {
        let mirrored = Mirrored::new()?;
        mirrored.run_git(&["init", "-q", "-b", "feat/424242-x"])?;
        let repo = [("GH_REPO", "o/r")];
        for (args, reason) in [
            (
                &["pr", "view", "424242", "--json", "title"][..],
                "missing:number",
            ),
            (
                &["pr", "view", "#424242", "--json", "title"],
                "missing:number",
            ),
            (
                &["pr", "view", "feat/424242-x", "--json", "title"],
                "missing:branch",
            ),
            (&["pr", "view", "--json", "title"], "missing:current"),
            (&["issue", "view", "424242", "--json", "title"], "missing"),
        ] {
            mirrored.passes_for(args, &repo, reason)?;
        }
        assert!(!mirrored.log().contains("424242"), "{}", mirrored.log());

        let report = mirrored.report()?;
        assert_eq!(
            report["not_mirrored"]["reasons"],
            serde_json::json!([
                {"reason": "missing:number", "calls": 2},
                {"reason": "missing", "calls": 1},
                {"reason": "missing:branch", "calls": 1},
                {"reason": "missing:current", "calls": 1}
            ])
        );
        Ok(())
    }

    #[test]
    fn during_the_wait_of_a_rate_limit_a_read_runs_gh_without_a_request() -> Outcome {
        let mirrored = Mirrored::new()?;
        let config = mirrored.fixture.root.join("pinax").join("config.toml");
        fs::write(&config, "max-age = 0\n")?;
        fs::write(mirrored.fixture.root.join("broken"), "r 429\n")?;
        let list = ["issue", "list", "--json", "title", "-R", "o/r"];
        mirrored.passes_for(&list, &[], "refresh:o/r")?;
        fs::remove_file(mirrored.fixture.root.join("broken"))?;
        let requests = mirrored.requests();

        mirrored.passes_for(&list, &[], "refresh:o/r")?;

        assert_eq!(mirrored.requests(), requests);
        Ok(())
    }

    #[test]
    fn an_unreachable_server_leaves_the_read_to_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        let config = mirrored.fixture.root.join("pinax").join("config.toml");
        fs::write(&config, "max-age = 0\n")?;
        let list = ["issue", "list", "--json", "title", "-R", "o/r"];
        fs::write(mirrored.fixture.root.join("unreachable"), "")?;
        mirrored.passes_for(&list, &[], "refresh:o/r")?;
        // An issue the copy lacks is refreshed for, not confirmed by a read.
        let view = ["issue", "view", "99", "--json", "title", "-R", "o/r"];
        mirrored.passes_for(&view, &[], "refresh:o/r")
    }

    #[test]
    fn the_reason_holds_no_value_of_the_call() -> Outcome {
        let mirrored = Mirrored::new()?;
        let token = [("GH_TOKEN", "ghp_hidden")];
        for (flags, reason) in [
            (&["--json", "hidden\tone"][..], "field"),
            (&["--json", "hidden two"], "field"),
            (&["--json", "title,hidden_three"], "field"),
            (
                &["--json", "title", "--search", "hidden four"],
                "search:text",
            ),
            (
                &["--json", "title", "--search=label:\"hidden five\""],
                "search:label",
            ),
            (
                &["--json", "title", "-Shidden:six -hidden_six:x"],
                "search:other+-other",
            ),
            (&["--json", "title", "--hidden_seven"], "flag"),
            (
                &["--json", "title", "--state", "hidden-eight"],
                "flag:--state",
            ),
        ] {
            let args = [&["issue", "list", "-R", "o/r"], flags].concat();
            mirrored.passes_for(&args, &token, reason)?;
        }
        let log = mirrored.log();
        assert!(!log.contains("hidden"), "{log}");
        assert_eq!(log.lines().count(), 8, "{log}");
        Ok(())
    }

    #[test]
    fn a_search_that_reaches_gh_is_logged_and_reported_by_its_qualifiers() -> Outcome {
        let mirrored = Mirrored::new()?;
        let issues = ["issue", "list", "--json", "title", "-R", "o/r"];
        let labeled = [&issues[..], &["--search", "label:a -no:assignee"]].concat();
        mirrored.passes_for(&labeled, &[], "search:label+-no")?;
        let pulls = ["pr", "list", "-R", "o/r", "-S", "label:b -no:label x"];
        mirrored.passes_for(&pulls, &[], "search:label+-no+text")?;
        mirrored.passes_for(&labeled, &[], "search:label+-no")?;

        let report = mirrored.report()?;
        assert_eq!(
            report["not_mirrored"]["reasons"],
            serde_json::json!([
                {"reason": "search:label+-no", "calls": 2},
                {"reason": "search:label+-no+text", "calls": 1},
            ])
        );
        Ok(())
    }

    #[test]
    fn only_a_read_that_is_not_answered_has_an_11th_column() -> Outcome {
        let mirrored = Mirrored::new()?;
        mirrored.gh(&["issue", "view", "7", "--json", "title", "-R", "o/r"], &[])?;
        assert_eq!(mirrored.tail(), ["mirror"]);
        for args in [
            &["issue", "status"][..],
            &["pr", "checks", "10", "-R", "o/r"],
            &["repo", "view", "o/other", "--json", "name"],
            &["issue", "edit", "7", "-R", "o/r"],
        ] {
            mirrored.gh(args, &[])?;
            assert_eq!(mirrored.tail(), ["pass"], "{args:?}");
        }
        Ok(())
    }

    #[test]
    fn the_mirror_answers_without_gh_and_logs_mirror() -> Outcome {
        let mirrored = Mirrored::new()?;
        let output = mirrored.gh(
            &["issue", "view", "7", "--json", "title,labels", "-R", "o/r"],
            &[],
        )?;
        assert_eq!(printed(&output), ok(TITLE_AND_LABELS));
        assert_eq!(mirrored.calls(), 0);
        assert_eq!(mirrored.outcome(), "mirror");
        assert_eq!(mirrored.fixture.writes(), Vec::<String>::new());

        let report = mirrored
            .fixture
            .command(PINAX)
            .args(["report", "--json"])
            .output()?;
        let report: Value = serde_json::from_slice(&report.stdout)?;
        check(
            &report,
            &serde_json::from_str(include_str!("../../../../schema/report.schema.json"))?,
        )?;
        assert_eq!(report["calls"]["cache"]["mirror"], 1);
        Ok(())
    }

    #[test]
    fn every_supported_field_is_printed_as_gh_prints_it() -> Outcome {
        let mirrored = Mirrored::new()?;
        let fields = "number,title,body,state,stateReason,closed,url,createdAt,updatedAt,\
                      closedAt,labels,milestone,author,assignees,id";
        let output = mirrored.gh(
            &["issue", "view", "#7", "--json", fields],
            &[("GH_REPO", "o/r")],
        )?;
        let expected = concat!(
            r#"{"assignees":[{"id":"MDQ6VXNlcjQ4MDkzOA==","login":"hubot","name":"","databaseId":480938}],"#,
            r#""author":{"id":"MDQ6VXNlcjU4MzIzMQ==","is_bot":false,"login":"octocat","name":"The Octocat"},"#,
            r#""body":"line\r\nnext \u2028","closed":true,"closedAt":"2026-12-02T00:00:00Z","#,
            r#""createdAt":"2026-12-01T00:00:00Z","id":"I_kwDOWab3T88AAAABqiNVFw","#,
            r#""labels":[{"id":"LA_kwDOWab3T88AAAADJ7t1_g","name":"ready","description":"Accepted for unattended work","color":"0e8a16"},"#,
            r#"{"id":"LA_kwDOWab3T88AAAADJ7t2Bg","name":"bug","description":"","color":"d73a4a"}],"#,
            r#""milestone":{"number":1,"title":"M001 first","description":"","dueOn":null},"#,
            r#""number":7,"state":"CLOSED","stateReason":"COMPLETED","#,
            r#""title":"[PBI] seven <b> & co","updatedAt":"2026-12-02T00:00:00Z","#,
            r#""url":"https://github.com/o/r/issues/7"}"#,
            "\n"
        );
        assert_eq!(printed(&output), ok(expected));
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    #[test]
    fn jq_is_applied_as_gh_applies_it() -> Outcome {
        if which(if cfg!(windows) { "jq.exe" } else { "jq" }).is_none() {
            eprintln!("skipped: no jq");
            return Ok(());
        }
        let mirrored = Mirrored::new()?;
        for (filter, expected) in [
            (".labels[].name", "ready\nbug\n"),
            (".title", "[PBI] seven <b> & co\n"),
            (
                ".labels[1]",
                "{\"color\":\"d73a4a\",\"description\":\"\",\"id\":\"LA_kwDOWab3T88AAAADJ7t2Bg\",\"name\":\"bug\"}\n",
            ),
        ] {
            let args = [
                "issue",
                "view",
                "7",
                "--json",
                "title,labels",
                "-R",
                "o/r",
                "--jq",
                filter,
            ];
            let output = mirrored.gh(&args, &[])?;
            assert_eq!(printed(&output), ok(expected), "{filter}");
            assert_eq!(mirrored.outcome(), "mirror");
        }
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    #[test]
    fn what_the_mirror_cannot_answer_goes_to_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        let view = ["issue", "view", "7", "--json", "title,labels", "-R", "o/r"];
        let without_jq = mirrored.without_jq.to_str().ok_or("PATH is not UTF-8")?;
        for (args, variables) in [
            (
                &[
                    "issue",
                    "view",
                    "7",
                    "--json",
                    "title,comments",
                    "-R",
                    "o/r",
                ][..],
                &[][..],
            ),
            (&["issue", "view", "7", "--web", "-R", "o/r"], &[]),
            (&["issue", "view", "7", "-R", "o/r"], &[]),
            (&view, &[("GH_FORCE_TTY", "1")]),
            (&view, &[("GITHUB_QUOTA_CACHE", "off")]),
            // No mirror of the repository, no such issue in it.
            (
                &["issue", "view", "7", "--json", "title", "-R", "o/other"],
                &[],
            ),
            (
                &["issue", "view", "99", "--json", "title", "-R", "o/r"],
                &[],
            ),
            (
                &[
                    "issue", "view", "7", "--json", "title", "-R", "o/r", "-q", ".title",
                ],
                &[("PATH", without_jq)],
            ),
        ] {
            let before = mirrored.calls();
            let output = mirrored.gh(args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?} {variables:?}");
            assert_eq!(mirrored.runs(before), 1, "{args:?} {variables:?}");
            assert_eq!(mirrored.outcome(), "pass", "{args:?} {variables:?}");
        }
        Ok(())
    }

    #[test]
    fn the_mirror_is_refreshed_by_max_age_first() -> Outcome {
        let mirrored = Mirrored::new()?;
        let view = ["issue", "view", "7", "--json", "title,labels", "-R", "o/r"];
        let requests = mirrored.fixture.requests().len();
        mirrored.gh(&view, &[])?;
        assert_eq!(mirrored.fixture.requests().len(), requests, "young enough");

        let config = mirrored.fixture.root.join("pinax").join("config.toml");
        fs::write(&config, "max-age = 0\n")?;
        let list = ["issue", "list", "--json", "number", "-R", "o/r"];
        let (.., code) = printed(&mirrored.gh(&list, &[])?);
        assert_eq!(code, Some(0));
        assert!(mirrored.fixture.requests().len() > requests);
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    /// The numbers `gh issue list --json number` prints, as a JSON array.
    fn numbers(list: &[u64]) -> String {
        let objects: Vec<String> = list
            .iter()
            .map(|number| format!(r#"{{"number":{number}}}"#))
            .collect();
        format!("[{}]\n", objects.join(","))
    }

    /// Issues 1 to 4 are open, 5 and 7 closed; all were created in the same
    /// second, so the higher number comes first. Issues 1 to 3, 5 and 7 have
    /// the label `ready`, 4 none; 7 also has `bug`. 1 to 3 and 7 are in `M001
    /// first`; all are assigned to `hubot` and by `octocat`.
    #[test]
    fn a_list_is_answered_with_each_filter_without_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        for (filters, expected) in [
            (&[][..], &[4, 3, 2, 1][..]),
            (&["--state", "open"], &[4, 3, 2, 1]),
            (&["-s", "closed"], &[7, 5]),
            (&["--state=all"], &[7, 5, 4, 3, 2, 1]),
            (&["--label", "ready"], &[3, 2, 1]),
            (&["-s", "all", "-l", "ready", "-l", "bug"], &[7]),
            (&["-s", "all", "--label=bug"], &[7]),
            (&["-m", "M001 first"], &[3, 2, 1]),
            (&["--milestone", "1", "-s", "all"], &[7, 3, 2, 1]),
            (
                &["--assignee", "hubot", "--state", "all"],
                &[7, 5, 4, 3, 2, 1],
            ),
            (&["-a", "nobody"], &[]),
            (&["--author", "octocat", "-s", "closed"], &[7, 5]),
            (&["-A", "someone"], &[]),
            (&["-L", "2"], &[4, 3]),
            (&["--limit=1", "-s", "all", "-l", "ready"], &[7]),
            (&["-l", "nothing"], &[]),
            (
                &[
                    "-s", "all", "-l", "ready", "-a", "hubot", "-A", "octocat", "-L", "3",
                ],
                &[7, 5, 3],
            ),
        ] {
            let mut args = vec!["issue", "list", "--json", "number", "-R", "o/r"];
            args.extend_from_slice(filters);
            let output = mirrored.gh(&args, &[])?;
            assert_eq!(printed(&output), ok(&numbers(expected)), "{filters:?}");
            assert_eq!(mirrored.outcome(), "mirror", "{filters:?}");
        }
        assert_eq!(mirrored.calls(), 0);
        assert_eq!(mirrored.fixture.writes(), Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn a_list_has_at_most_30_issues_by_default() -> Outcome {
        let mirrored = Mirrored::new()?;
        let root = mirrored.fixture.root.join("pinax");
        let mut store = Mirror::open_in(&root, "github.com", "o", "r")?;
        for number in 100..135 {
            let mut issue = seven();
            issue.number = number;
            issue.state = State::Open;
            issue.created_at = format!("2026-12-{:02}T00:00:00Z", number - 90);
            store.write_issue(&issue)?;
        }
        let list = |extra: &[&str]| -> Result<Vec<u64>, Box<dyn Error>> {
            let mut args = vec!["issue", "list", "--json", "number", "-R", "o/r"];
            args.extend_from_slice(extra);
            let output = mirrored.gh(&args, &[])?;
            let (stdout, _, code) = printed(&output);
            assert_eq!(code, Some(0));
            let value: Value = serde_json::from_str(&stdout)?;
            Ok(value
                .as_array()
                .ok_or("no array")?
                .iter()
                .filter_map(|issue| issue["number"].as_u64())
                .collect())
        };
        // The 35 new ones were created after the older ones, in the order of
        // their numbers.
        assert_eq!(list(&[])?, (105..135).rev().collect::<Vec<u64>>());
        assert_eq!(list(&["-L", "35"])?, (100..135).rev().collect::<Vec<u64>>());
        assert_eq!(
            list(&["-L", "37"])?,
            (100..135).rev().chain([4, 3]).collect::<Vec<u64>>()
        );
        assert_eq!(mirrored.calls(), 0);
        assert_eq!(mirrored.outcome(), "mirror");
        Ok(())
    }

    #[test]
    fn a_list_prints_every_field_as_view_does() -> Outcome {
        let mirrored = Mirrored::new()?;
        let fields = "number,title,body,state,stateReason,closed,url,createdAt,updatedAt,\
                      closedAt,labels,milestone,author,assignees,id";
        let (list, view) = (
            mirrored.gh(
                &[
                    "issue", "list", "--json", fields, "-R", "o/r", "-s", "all", "-l", "bug",
                ],
                &[],
            )?,
            mirrored.gh(&["issue", "view", "7", "--json", fields, "-R", "o/r"], &[])?,
        );
        let view = String::from_utf8(view.stdout)?;
        let view = view.trim_end();
        assert!(view.starts_with("{\"assignees\":[{\"id\""), "{view}");
        assert_eq!(printed(&list), ok(&format!("[{view}]\n")));
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    #[test]
    fn jq_is_applied_to_a_list() -> Outcome {
        if which(if cfg!(windows) { "jq.exe" } else { "jq" }).is_none() {
            eprintln!("skipped: no jq");
            return Ok(());
        }
        let mirrored = Mirrored::new()?;
        let args = [
            "issue",
            "list",
            "--json",
            "number",
            "-R",
            "o/r",
            "-q",
            ".[].number",
        ];
        let output = mirrored.gh(&args, &[])?;
        assert_eq!(printed(&output), ok("4\n3\n2\n1\n"));
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    #[test]
    fn what_a_list_cannot_answer_goes_to_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        let list = ["issue", "list", "-R", "o/r"];
        for (extra, variables) in [
            // Out of scope and unknown flags.
            (&["--json", "number", "--search", "ready"][..], &[][..]),
            (&["--json", "number", "-S", "ready"], &[]),
            (&["--json", "number", "--app", "renovate"], &[]),
            (&["--json", "number", "--mention", "octocat"], &[]),
            (&["--json", "number", "--web"], &[]),
            (&["--json", "number", "--template", "{{.number}}"], &[]),
            (&["--json", "number", "--state", "merged"], &[]),
            // Not `--json`, an unsupported field, a detail the copy lacks.
            (&[], &[]),
            (&["--json", "number,comments"], &[]),
            (&["--json", "number,author"], &[]),
            // Names that `gh` may read in another way.
            (&["--json", "number", "--label", "READY"], &[]),
            (&["--json", "number", "--label", "ready,bug"], &[]),
            (&["--json", "number", "--assignee", "@me"], &[]),
            (&["--json", "number", "--author", "OCTOCAT"], &[]),
            (&["--json", "number", "--milestone", "no such"], &[]),
            (&["--json", "number", "--milestone", "9"], &[]),
            (&["--json", "number", "--limit", "0"], &[]),
            (&["--json", "number"], &[("GH_FORCE_TTY", "1")]),
            (&["--json", "number"], &[("GITHUB_QUOTA_CACHE", "off")]),
        ] {
            let mut args = list.to_vec();
            args.extend_from_slice(extra);
            let before = mirrored.calls();
            let output = mirrored.gh(&args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?} {variables:?}");
            assert_eq!(mirrored.calls(), before + 1, "{args:?} {variables:?}");
            assert_eq!(mirrored.outcome(), "pass", "{args:?} {variables:?}");
        }
        // No copy of the repository.
        let before = mirrored.calls();
        let output = mirrored.gh(&["issue", "list", "--json", "number", "-R", "o/other"], &[])?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(mirrored.calls(), before + 1);
        Ok(())
    }

    /// Pull requests 10 to 13 of the fake GitHub, created in the same second, so
    /// the higher number comes first: 10 and 11 are open, 11 a draft, 12 merged
    /// and 13 closed. 10 has `bug` and `ready`, 13 has `bug`; 13 merges into
    /// `release/next`, the others into `main`. All are by `octocat`.
    fn pull_numbers(mirrored: &Mirrored, filters: &[&str]) -> Result<Vec<u64>, Box<dyn Error>> {
        let mut args = vec!["pr", "list", "--json", "number", "-R", "o/r"];
        args.extend_from_slice(filters);
        let output = mirrored.gh(&args, &[])?;
        let (stdout, stderr, code) = printed(&output);
        assert_eq!((stderr.as_str(), code), ("", Some(0)), "{filters:?}");
        assert_eq!(mirrored.outcome(), "mirror", "{filters:?}");
        let value: Value = serde_json::from_str(&stdout)?;
        Ok(value
            .as_array()
            .ok_or("no array")?
            .iter()
            .filter_map(|pull| pull["number"].as_u64())
            .collect())
    }

    const PULL_FIELDS: &str = "number,title,state,isDraft,headRefName,baseRefName,url,author,\
                               createdAt,updatedAt,closedAt,mergedAt,labels,reviewDecision,id,\
                               closingIssuesReferences";

    const PULL_10: &str = concat!(
        r#"{"author":{"id":"MDQ6VXNlcjU4MzIzMQ==","is_bot":false,"login":"octocat","name":"The Octocat"},"#,
        r#""baseRefName":"main","closedAt":null,"closingIssuesReferences":[],"#,
        r#""createdAt":"2026-12-01T00:00:00Z","headRefName":"feat/10-x","id":"PR_10","isDraft":false,"#,
        r#""labels":[{"id":"LA_kwDOWab3T88AAAADJ7t1_g","name":"ready","description":"Accepted for unattended work","color":"0e8a16"},"#,
        r#"{"id":"LA_kwDOWab3T88AAAADJ7t2Bg","name":"bug","description":"","color":"d73a4a"}],"#,
        r#""mergedAt":null,"number":10,"reviewDecision":"","state":"OPEN","#,
        r#""title":"feat: pull request 10","updatedAt":"2026-12-05T00:00:00Z","#,
        r#""url":"https://github.com/o/r/pull/10"}"#,
    );

    #[test]
    fn a_pull_request_is_viewed_by_number_and_by_branch_without_gh() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        let expected = ok(&format!("{PULL_10}\n"));
        for selector in ["10", "#10", "feat/10-x"] {
            let args = ["pr", "view", selector, "--json", PULL_FIELDS, "-R", "o/r"];
            let output = mirrored.gh(&args, &[])?;
            assert_eq!(printed(&output), expected, "{selector}");
            assert_eq!(mirrored.outcome(), "mirror", "{selector}");
        }
        let merged = mirrored.gh(
            &[
                "pr",
                "view",
                "12",
                "--json",
                "state,mergedAt,closedAt,isDraft",
            ],
            &[("GH_REPO", "o/r")],
        )?;
        let expected = concat!(
            r#"{"closedAt":"2026-12-03T00:00:00Z","isDraft":false,"#,
            r#""mergedAt":"2026-12-03T00:00:00Z","state":"MERGED"}"#,
            "\n"
        );
        assert_eq!(printed(&merged), ok(expected));
        assert_eq!(mirrored.calls(), 0);
        assert_eq!(mirrored.fixture.writes(), Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn a_pull_request_without_a_number_is_the_one_of_the_current_branch() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        let work = mirrored.fixture.root.join("work");
        let git = |args: &[&str]| mirrored.git(args);
        let view = ["pr", "view", "--json", "number,headRefName"];
        let env = [("GH_REPO", "o/r")];

        // Not a repository, then a branch without a pull request.
        let output = mirrored.gh(&view, &env)?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(mirrored.outcome(), "pass");
        git(&["init", "-q", "-b", "feat/11-x"])?;
        let output = mirrored.gh(&view, &env)?;
        assert_eq!(
            printed(&output),
            ok("{\"headRefName\":\"feat/11-x\",\"number\":11}\n")
        );
        assert_eq!(mirrored.outcome(), "mirror");
        git(&["symbolic-ref", "HEAD", "refs/heads/feat/10-x"])?;
        let output = mirrored.gh(&view, &env)?;
        assert_eq!(
            printed(&output),
            ok("{\"headRefName\":\"feat/10-x\",\"number\":10}\n")
        );
        assert_eq!(mirrored.outcome(), "mirror");
        assert_eq!(mirrored.calls(), 1, "only the call outside a repository");

        // No such pull request, a branch that follows another one.
        git(&["symbolic-ref", "HEAD", "refs/heads/feat/99-x"])?;
        let before = mirrored.calls();
        let output = mirrored.gh(&view, &env)?;
        assert_eq!(printed(&output), ok("write ok\n"), "no pull request");
        assert_eq!(mirrored.calls(), before + 1);
        git(&["symbolic-ref", "HEAD", "refs/heads/feat/10-x"])?;
        git(&["config", "branch.feat/10-x.merge", "refs/heads/feat/11-x"])?;
        let before = mirrored.calls();
        let output = mirrored.gh(&view, &env)?;
        assert_eq!(printed(&output), ok("write ok\n"), "other upstream");
        assert_eq!(mirrored.calls(), before + 1);
        git(&["config", "branch.feat/10-x.merge", "refs/heads/feat/10-x"])?;
        let output = mirrored.gh(&view, &env)?;
        assert_eq!(printed(&output).2, Some(0));
        assert_eq!(mirrored.outcome(), "mirror", "its own upstream");
        let commit = ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q"];
        git(&[&commit[..], &["--allow-empty", "-m", "x"]].concat())?;
        git(&["checkout", "-q", "--detach"])?;
        let before = mirrored.calls();
        let output = mirrored.gh(&view, &env)?;
        assert_eq!(printed(&output), ok("write ok\n"), "detached HEAD");
        assert_eq!(mirrored.calls(), before + 1);
        assert!(work.join(".git").exists());
        Ok(())
    }

    #[test]
    fn a_pull_request_list_is_answered_with_each_filter_without_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        for (filters, expected) in [
            (&[][..], &[11, 10][..]),
            (&["--state", "open"], &[11, 10]),
            (&["-s", "closed"], &[13, 12]),
            (&["--state=merged"], &[12]),
            (&["-s", "all"], &[13, 12, 11, 10]),
            (&["--draft"], &[11]),
            (&["-d", "-s", "merged"], &[]),
            (&["-s", "all", "--label", "bug"], &[13, 10]),
            (&["-l", "bug", "-l", "ready", "-s", "all"], &[10]),
            (&["-l", "ready"], &[10]),
            (&["-l", "nothing"], &[]),
            (&["-s", "all", "--base", "release/next"], &[13]),
            (&["-B", "main", "-s", "all"], &[12, 11, 10]),
            (&["-H", "feat/10-x"], &[10]),
            (&["--head=feat/12-x"], &[]),
            (&["--head", "feat/12-x", "-s", "all"], &[12]),
            (&["--author", "octocat", "-s", "closed"], &[13, 12]),
            (&["-A", "someone", "-s", "all"], &[]),
            (&["-L", "1"], &[11]),
            (&["--limit=3", "-s", "all"], &[13, 12, 11]),
            (
                &[
                    "-s", "all", "-l", "bug", "-B", "main", "-A", "octocat", "-L", "5",
                ],
                &[10],
            ),
        ] {
            let found = pull_numbers(&mirrored, filters)?;
            assert_eq!(found, expected, "{filters:?}");
        }
        assert_eq!(mirrored.calls(), 0);
        assert_eq!(mirrored.fixture.writes(), Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn a_pull_request_list_prints_every_field_as_view_does() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        let output = mirrored.gh(
            &[
                "pr",
                "list",
                "--json",
                PULL_FIELDS,
                "-R",
                "o/r",
                "-L",
                "2",
                "-l",
                "bug",
            ],
            &[],
        )?;
        let (stdout, ..) = printed(&output);
        assert!(stdout.starts_with(&format!("[{PULL_10}]")), "{stdout}");
        assert_eq!(stdout.matches("\"number\"").count(), 1, "{stdout}");
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    #[test]
    fn jq_is_applied_to_pull_requests() -> Outcome {
        if which(if cfg!(windows) { "jq.exe" } else { "jq" }).is_none() {
            eprintln!("skipped: no jq");
            return Ok(());
        }
        let mirrored = Mirrored::new()?;
        for (args, expected) in [
            (
                &[
                    "pr",
                    "list",
                    "--json",
                    "number",
                    "-s",
                    "all",
                    "-q",
                    ".[].number",
                ][..],
                "13\n12\n11\n10\n",
            ),
            (
                &["pr", "view", "11", "--json", "isDraft", "--jq", ".isDraft"],
                "true\n",
            ),
        ] {
            let mut args = args.to_vec();
            args.extend_from_slice(&["-R", "o/r"]);
            let output = mirrored.gh(&args, &[])?;
            assert_eq!(printed(&output), ok(expected), "{args:?}");
            assert_eq!(mirrored.outcome(), "mirror");
        }
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    #[test]
    fn what_a_pull_request_read_cannot_answer_goes_to_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        let without_jq = mirrored.without_jq.to_str().ok_or("PATH is not UTF-8")?;
        for (args, variables) in [
            // Fields and flags the copy does not hold or `gh` has to decide.
            (
                &["pr", "view", "10", "--json", "statusCheckRollup"][..],
                &[][..],
            ),
            (&["pr", "view", "10", "--json", "number,reviews"], &[]),
            (&["pr", "view", "10", "--json", "files"], &[]),
            (&["pr", "view", "10", "--web"], &[]),
            (&["pr", "view", "10"], &[]),
            (&["pr", "view", "10", "--json", "number", "--comments"], &[]),
            (&["pr", "list", "--json", "number", "--search", "x"], &[]),
            (&["pr", "list", "--json", "number", "--web"], &[]),
            (&["pr", "list", "--json", "number", "--assignee", "x"], &[]),
            (&["pr", "list", "--json", "number", "--author", "@me"], &[]),
            (
                &["pr", "list", "--json", "number", "--head", "fork:feat"],
                &[],
            ),
            (&["pr", "list", "--json", "number", "--label", "BUG"], &[]),
            (&["pr", "list", "--json", "number", "--base", "MAIN"], &[]),
            (&["pr", "list", "--json", "number", "--limit", "0"], &[]),
            (&["pr", "list", "--json", "statusCheckRollup"], &[]),
            // The ids of the repository and its owner are not in the copy.
            (
                &["pr", "view", "10", "--json", "closingIssuesReferences"],
                &[],
            ),
            (&["pr", "list", "--json", "closingIssuesReferences"], &[]),
            // No such pull request or branch, or a pull request that is an issue.
            (&["pr", "view", "99", "--json", "number"], &[]),
            (&["pr", "view", "7", "--json", "number"], &[]),
            (&["pr", "view", "feat/99-x", "--json", "number"], &[]),
            (&["pr", "view", "FEAT/10-X", "--json", "number"], &[]),
            (&["pr", "view", "o:feat/10-x", "--json", "number"], &[]),
            (
                &[
                    "pr",
                    "view",
                    "https://github.com/o/r/pull/10",
                    "--json",
                    "number",
                ],
                &[],
            ),
            // Not as agents run it, or switched off.
            (
                &["pr", "view", "10", "--json", "number"],
                &[("GH_FORCE_TTY", "1")],
            ),
            (
                &["pr", "list", "--json", "number"],
                &[("GITHUB_QUOTA_CACHE", "off")],
            ),
            (
                &["pr", "list", "--json", "number", "-q", ".[0]"],
                &[("PATH", without_jq)],
            ),
        ] {
            let mut args = args.to_vec();
            args.extend_from_slice(&["-R", "o/r"]);
            let before = mirrored.calls();
            let output = mirrored.gh(&args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?} {variables:?}");
            assert_eq!(mirrored.runs(before), 1, "{args:?} {variables:?}");
            assert_eq!(mirrored.outcome(), "pass", "{args:?} {variables:?}");
        }
        // No copy of the repository.
        let before = mirrored.calls();
        let output = mirrored.gh(&["pr", "list", "--json", "number", "-R", "o/other"], &[])?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(mirrored.calls(), before + 1);
        Ok(())
    }

    #[test]
    fn a_pull_request_read_right_after_a_pull_request_write_is_not_from_the_copy() -> Outcome {
        for write in ["create", "edit", "close", "reopen", "ready", "comment"] {
            let mirrored = Mirrored::started(true)?;
            let read = ["pr", "view", "10", "--json", "isDraft", "-R", "o/r"];
            let output = mirrored.gh(&read, &[])?;
            assert_eq!(printed(&output), ok("{\"isDraft\":false}\n"), "{write}");
            assert_eq!(mirrored.calls(), 0, "{write}");
            let young = mirrored.fixture.requests().len();
            mirrored.gh(&read, &[])?;
            assert_eq!(mirrored.fixture.requests().len(), young, "{write}");

            let output = mirrored.gh(&["pr", write, "10", "-R", "o/r"], &[])?;
            assert_eq!(printed(&output), ok("write ok\n"), "{write}");
            // A young copy is read as it is; the write makes it refresh first.
            let before = mirrored.fixture.requests().len();
            let output = mirrored.gh(&read, &[])?;
            assert_eq!(printed(&output), ok("{\"isDraft\":false}\n"), "{write}");
            assert!(mirrored.fixture.requests().len() > before, "{write}");
        }
        Ok(())
    }

    #[test]
    fn a_copy_without_a_full_resync_since_pull_requests_is_not_trusted() -> Outcome {
        let mirrored = Mirrored::new()?;
        let root = mirrored.fixture.root.join("pinax");
        // As a store made before the pull requests were mirrored is after its
        // migration: young, but with no full resync yet.
        let mut store = Mirror::open_in(&root, "github.com", "o", "r")?;
        let mut state = store.sync_state()?;
        state.last_full_resync = None;
        store.write_sync_state(&state)?;
        drop(store);
        let args = ["pr", "list", "--json", "number", "-R", "o/r"];
        let output = mirrored.gh(&args, &[])?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(mirrored.calls(), 1);
        assert_eq!(mirrored.outcome(), "pass");
        Ok(())
    }

    #[test]
    fn a_repository_view_is_answered_as_gh_prints_it() -> Outcome {
        let mirrored = Mirrored::new()?;
        mirrored.git(&["init", "-q"])?;
        mirrored.git(&["remote", "add", "origin", "git@github.com:o/r.git"])?;
        let three = concat!(
            r#"{"defaultBranchRef":{"name":"main"},"nameWithOwner":"O/R","#,
            r#""owner":{"id":"MDQ6VXNlcjE=","login":"O"}}"#,
            "\n"
        );
        let all = concat!(
            r#"{"defaultBranchRef":{"name":"main"},"id":"R_kgDOWab3Tw","name":"R","#,
            r#""nameWithOwner":"O/R","owner":{"id":"MDQ6VXNlcjE=","login":"O"},"#,
            r#""url":"https://github.com/O/R"}"#,
            "\n"
        );
        let three_fields = "nameWithOwner,owner,defaultBranchRef";
        let all_fields = "id,name,nameWithOwner,url,owner,defaultBranchRef";
        for (args, variables, expected) in [
            (&["--json", three_fields][..], &[][..], three),
            // `gh repo view` does not read `GH_REPO`.
            (
                &["--json", three_fields],
                &[("GH_REPO", "o/other")][..],
                three,
            ),
            (&["o/r", "--json", all_fields], &[], all),
            (&["--json", all_fields, "github.com/O/r"], &[], all),
        ] {
            let args = [&["repo", "view"], args].concat();
            let output = mirrored.gh(&args, variables)?;
            assert_eq!(printed(&output), ok(expected), "{args:?}");
            assert_eq!(mirrored.outcome(), "mirror", "{args:?}");
        }
        assert_eq!(mirrored.calls(), 0);
        assert_eq!(mirrored.fixture.writes(), Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn jq_is_applied_to_a_repository_view() -> Outcome {
        if which(if cfg!(windows) { "jq.exe" } else { "jq" }).is_none() {
            eprintln!("skipped: no jq");
            return Ok(());
        }
        let mirrored = Mirrored::new()?;
        for (fields, filter, expected) in [
            ("nameWithOwner", ".nameWithOwner", "O/R\n"),
            ("defaultBranchRef", ".defaultBranchRef.name", "main\n"),
        ] {
            let args = ["repo", "view", "o/r", "--json", fields, "--jq", filter];
            let output = mirrored.gh(&args, &[])?;
            assert_eq!(printed(&output), ok(expected), "{filter}");
            assert_eq!(mirrored.outcome(), "mirror", "{filter}");
        }
        assert_eq!(mirrored.calls(), 0);
        Ok(())
    }

    #[test]
    fn what_a_repository_view_cannot_answer_goes_to_gh() -> Outcome {
        let mirrored = Mirrored::new()?;
        let passes = |args: &[&str], variables: &[(&str, &str)]| -> Outcome {
            let before = mirrored.calls();
            let output = mirrored.gh(args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?} {variables:?}");
            assert_eq!(mirrored.calls(), before + 1, "{args:?} {variables:?}");
            assert_eq!(mirrored.outcome(), "pass", "{args:?} {variables:?}");
            Ok(())
        };
        let name = ["repo", "view", "o/r", "--json", "name"];
        passes(&["repo", "view", "o/r", "--json", "description"], &[])?;
        passes(&["repo", "view", "o/r", "--json", "name,isPrivate"], &[])?;
        passes(&["repo", "view", "o/r", "--web"], &[])?;
        passes(&["repo", "view", "o/r"], &[])?;
        passes(&["repo", "view", "o/other", "--json", "name"], &[])?;
        // No git remote, and `GH_REPO` names none for this command.
        passes(&["repo", "view", "--json", "name"], &[("GH_REPO", "o/r")])?;
        passes(&name, &[("GH_FORCE_TTY", "1")])?;
        passes(&name, &[("GITHUB_QUOTA_CACHE", "off")])
    }

    #[test]
    fn a_copy_without_the_repository_record_leaves_the_view_to_gh() -> Outcome {
        let mirrored = Mirrored::with_files(&[("no-repository", "")])?;
        let output = mirrored.gh(&["repo", "view", "o/r", "--json", "name"], &[])?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(mirrored.calls(), 1);
        assert_eq!(mirrored.outcome(), "pass");
        Ok(())
    }

    #[test]
    fn a_default_branch_the_token_cannot_read_is_left_to_gh() -> Outcome {
        let mirrored = Mirrored::with_files(&[("no-contents", "")])?;
        let view = |fields| mirrored.gh(&["repo", "view", "o/r", "--json", fields], &[]);

        let output = view("nameWithOwner,defaultBranchRef")?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(mirrored.calls(), 1);
        assert_eq!(mirrored.outcome(), "pass");

        // The other fields are known.
        let output = view("nameWithOwner")?;
        assert_eq!(printed(&output), ok("{\"nameWithOwner\":\"O/R\"}\n"));
        assert_eq!(mirrored.calls(), 1);
        assert_eq!(mirrored.outcome(), "mirror");
        Ok(())
    }

    /// Pull request 5 of the branch `feat/x` closes issue 2.
    const OPEN_5: &str = r#"{"5": {"head": "feat/x", "state": "OPEN", "closes": [2]}}"#;
    const MERGED_5: &str = r#"{"5": {"head": "feat/x", "state": "MERGED", "closes": [2]}}"#;

    #[test]
    fn a_merge_marks_its_pull_request_and_the_issues_it_closes() -> Outcome {
        for args in [
            &["pr", "merge", "5"][..],
            &["pr", "merge", "5", "--squash", "-R", "o/r"],
            &["pr", "merge", "-s", "https://github.com/o/r/pull/5"],
            &["pr", "merge", "feat/x"],
            &["pr", "merge"],
            &["pr", "merge", "--squash", "--delete-branch"],
            &["api", "-X", "PUT", "repos/{owner}/{repo}/pulls/5/merge"],
        ] {
            let mirrored = Mirrored::with_files(&[("pulls.json", OPEN_5)])?;
            mirrored.git(&["init", "-q", "-b", "feat/x"])?;

            let output = mirrored.gh(args, &[("GH_REPO", "o/r")])?;

            assert_eq!(printed(&output), ok("write ok\n"), "{args:?}");
            let mirror = mirrored.mirror()?;
            assert_eq!(marked(&mirror)?, Some(vec![2, 5]), "{args:?}");
            let root = &mirrored.fixture.root;
            fs::write(root.join("pulls.json"), MERGED_5)?;
            fs::write(root.join("edits.json"), r#"{"2": "closed by 5"}"#)?;
            assert_eq!(mirrored.refresh()?, "incremental", "{args:?}");
            let pull = mirror.pull_request(5)?.result.ok_or("no 5")?;
            assert_eq!(pull.state, pinax::PullRequestState::Merged, "{args:?}");
            assert_eq!(mirror.issue(2)?.ok_or("no 2")?.body, "closed by 5");
            assert!(mirror.stale()?.is_empty(), "{args:?}");
        }
        Ok(())
    }

    #[test]
    fn a_merge_marks_the_closed_issue_of_another_repository_too() -> Outcome {
        let mirrored = Mirrored::new()?;
        let root = mirrored.fixture.root.join("pinax");
        let other = Mirror::open_in(&root, "github.com", "o", "other")?;

        mirrored.gh(&["pr", "merge", "11", "-R", "o/r"], &[])?;

        assert_eq!(marked(&mirrored.mirror()?)?, Some(vec![2, 11]));
        assert_eq!(marked(&other)?, Some(vec![4]));
        Ok(())
    }

    #[test]
    fn a_pull_request_the_mirror_cannot_tell_marks_the_repository() -> Outcome {
        let twice = r#"{"5": {"head": "feat/x", "state": "OPEN", "closes": [2]},
                        "6": {"head": "feat/x", "state": "OPEN", "closes": []}}"#;
        for (pulls, args) in [
            // Not in the copy.
            (OPEN_5, &["pr", "merge", "feat/y"][..]),
            // A branch of a merged one, of two and in another case.
            (MERGED_5, &["pr", "merge", "feat/x"]),
            (twice, &["pr", "merge", "feat/x"]),
            (twice, &["pr", "edit"]),
            (OPEN_5, &["pr", "merge", "FEAT/X"]),
        ] {
            let mirrored = Mirrored::with_files(&[("pulls.json", pulls)])?;
            mirrored.git(&["init", "-q", "-b", "feat/x"])?;
            let output = mirrored.gh(args, &[("GH_REPO", "o/r")])?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?}");
            assert_eq!(marked(&mirrored.mirror()?)?, None, "{args:?}");
        }
        Ok(())
    }

    #[test]
    fn a_merge_of_a_pull_request_the_copy_does_not_have_marks_its_number() -> Outcome {
        for args in [
            &["pr", "merge", "99", "--auto", "--squash"][..],
            &["pr", "merge", "https://github.com/o/r/pull/99"],
            &["api", "-X", "PUT", "repos/o/r/pulls/99/merge"],
        ] {
            // As right after `gh pr create`, before a refresh has stored it.
            let mirrored = Mirrored::with_files(&[("pulls.json", OPEN_5)])?;

            let output = mirrored.gh(args, &[("GH_REPO", "o/r")])?;

            assert_eq!(printed(&output), ok("write ok\n"), "{args:?}");
            let mirror = mirrored.mirror()?;
            assert_eq!(marked(&mirror)?, Some(vec![99]), "{args:?}");
            fs::write(
                mirrored.fixture.root.join("pulls.json"),
                r#"{"99": {"head": "feat/y", "state": "MERGED", "closes": [2]}}"#,
            )?;
            assert_eq!(mirrored.refresh()?, "incremental", "{args:?}");
            let pull = mirror.pull_request(99)?.result.ok_or("no 99")?;
            assert_eq!(pull.state, pinax::PullRequestState::Merged, "{args:?}");
            assert!(mirror.stale()?.is_empty(), "{args:?}");
        }
        Ok(())
    }

    #[test]
    fn an_edit_of_a_stored_comment_marks_its_issue() -> Outcome {
        let route = "repos/o/r/issues/comments/11";
        let mirrored = Mirrored::new()?;
        let mirror = mirrored.mirror()?;

        let edit = ["api", "-X", "PATCH", route, "-f", "body=edited"];
        let output = mirrored.gh(&edit, &[])?;

        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(marked(&mirror)?, Some(vec![2]));
        fs::write(
            mirrored.fixture.root.join("comments.json"),
            r#"{"11": "edited"}"#,
        )?;
        assert_eq!(mirrored.refresh()?, "incremental");
        let bodies: Vec<_> = mirror
            .comments(2)?
            .into_iter()
            .map(|comment| comment.body)
            .collect();
        assert_eq!(bodies, ["edited", "comment 12"]);

        // A deleted comment marks nothing: the daily check finds it.
        mirrored.gh(&["api", "-X", "DELETE", route], &[])?;
        assert_eq!(marked(&mirror)?, None);
        Ok(())
    }

    #[test]
    fn a_created_pull_request_is_read_by_the_next_refresh() -> Outcome {
        let mirrored = Mirrored::with_files(&[("pulls.json", OPEN_5)])?;
        let url = "https://github.com/o/r/pull/7";
        let create = ["pr", "create", "--fill", "-R", "o/r"];

        let output = mirrored.gh(&create, &[("FAKE_GH_PULL", url)])?;

        assert_eq!(printed(&output), ok(&format!("{url}\n")));
        let mirror = mirrored.mirror()?;
        assert_eq!(marked(&mirror)?, Some(vec![7]));
        let created = r#"{"7": {"head": "feat/x", "state": "OPEN", "closes": [3]}}"#;
        fs::write(mirrored.fixture.root.join("pulls.json"), created)?;
        assert_eq!(mirrored.refresh()?, "incremental");
        let pull = mirror.pull_request(7)?.result.ok_or("no 7")?;
        assert_eq!(pull.head_ref_name, "feat/x");

        // Without a URL.
        mirrored.gh(&create, &[])?;
        assert_eq!(marked(&mirror)?, None);
        Ok(())
    }

    #[test]
    fn a_branch_is_not_looked_up_while_a_new_pull_request_is_unread() -> Outcome {
        // 5 was merged elsewhere, and 7 is new for the same branch.
        let mirrored = Mirrored::with_files(&[("pulls.json", OPEN_5)])?;
        let url = "https://github.com/o/r/pull/7";
        mirrored.gh(&["pr", "create", "-R", "o/r"], &[("FAKE_GH_PULL", url)])?;

        mirrored.gh(&["pr", "merge", "feat/x", "-R", "o/r"], &[])?;

        assert_eq!(marked(&mirrored.mirror()?)?, None);
        Ok(())
    }

    #[test]
    fn a_write_of_the_current_branch_marks_its_pull_request_alone() -> Outcome {
        for command in ["edit", "close", "reopen", "ready", "comment"] {
            let mirrored = Mirrored::with_files(&[("pulls.json", OPEN_5)])?;
            mirrored.git(&["init", "-q", "-b", "feat/x"])?;
            mirrored.gh(&["pr", command], &[("GH_REPO", "o/r")])?;
            assert_eq!(marked(&mirrored.mirror()?)?, Some(vec![5]), "{command}");
        }
        Ok(())
    }
}

/// `gh pr view [<n>|<branch>] --json` read live with the `ETag` cache.
mod live_pull {
    use super::issue_view::Mirrored;
    use super::{Outcome, Sandbox, ok, printed, which};
    use serde_json::{Value, json};
    use std::fs;

    const ROUTE: &str = "repos/o/r/pulls/10";
    const FIELDS: &str = "number,title,state,isDraft,headRefName,headRefOid,baseRefName,url,body,\
                          createdAt,updatedAt,closedAt,mergedAt,id";
    const VIEW: [&str; 7] = ["pr", "view", "10", "--json", "headRefOid", "-R", "o/r"];

    /// The part of a REST answer that matters, and more that does not.
    fn pull(head: &str) -> Value {
        json!({
            "url": "https://api.github.com/repos/O/r/pulls/10",
            "html_url": "https://github.com/O/r/pull/10",
            "node_id": "PR_kwDOWab3T88AAAABZIu78A",
            "number": 10,
            "state": "open",
            "draft": true,
            "title": "feat: <b> & co",
            "body": "line\r\nnext \u{2028}",
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-05T00:00:00Z",
            "closed_at": null,
            "merged_at": null,
            "merged": false,
            "merge_commit_sha": "test-merge",
            "mergeable": true,
            "head": { "ref": "feat/10-x", "sha": head, "label": "O:feat/10-x" },
            "base": { "ref": "main", "sha": "b0", "label": "O:main" },
        })
    }

    fn with(changes: &[(&str, Value)]) -> String {
        let mut pull = pull("c1");
        for (name, value) in changes {
            pull[*name] = value.clone();
        }
        pull.to_string()
    }

    #[test]
    fn every_field_is_printed_as_gh_prints_it() -> Outcome {
        let sandbox = Sandbox::new()?;
        let at = "2026-12-06T00:00:00Z";
        let open = concat!(
            r#"{"baseRefName":"main","body":"line\r\nnext \u2028","closedAt":null,"#,
            r#""createdAt":"2026-12-01T00:00:00Z","headRefName":"feat/10-x","headRefOid":"c1","#,
            r#""id":"PR_kwDOWab3T88AAAABZIu78A","isDraft":true,"mergedAt":null,"number":10,"#,
            r#""state":"OPEN","title":"feat: <b> & co","#,
            r#""updatedAt":"2026-12-05T00:00:00Z","url":"https://github.com/O/r/pull/10"}"#,
            "\n"
        );
        sandbox.upstream(ROUTE, "W/\"open\"", &with(&[]));
        for selector in ["10", "#10"] {
            let args = ["pr", "view", selector, "--json", FIELDS, "-R", "o/r"];
            assert_eq!(printed(&sandbox.gh(&args, &[])?), ok(open), "{selector}");
        }

        let states = ["pr", "view", "10", "--json", "state,closedAt,mergedAt,body"];
        for (etag, changes, expected) in [
            (
                "W/\"closed\"",
                &[("state", json!("closed")), ("closed_at", json!(at))][..],
                r#"{"body":"line\r\nnext \u2028","closedAt":"2026-12-06T00:00:00Z","mergedAt":null,"state":"CLOSED"}"#,
            ),
            (
                "W/\"merged\"",
                &[
                    ("state", json!("closed")),
                    ("closed_at", json!(at)),
                    ("merged_at", json!(at)),
                    ("body", Value::Null),
                ],
                r#"{"body":"","closedAt":"2026-12-06T00:00:00Z","mergedAt":"2026-12-06T00:00:00Z","state":"MERGED"}"#,
            ),
        ] {
            sandbox.upstream(ROUTE, etag, &with(changes));
            let output = sandbox.gh(&states, &[("GH_REPO", "o/r")])?;
            assert_eq!(printed(&output), ok(&format!("{expected}\n")), "{etag}");
        }
        Ok(())
    }

    #[test]
    fn the_merge_commit_is_that_of_a_merged_pull_request_alone() -> Outcome {
        let sandbox = Sandbox::new()?;
        let at = json!("2026-12-06T00:00:00Z");
        let closed = [("state", json!("closed")), ("closed_at", at.clone())];
        let merged = [
            &closed[..],
            &[("merged_at", at), ("merge_commit_sha", json!("m1"))],
        ]
        .concat();
        let alone = ["pr", "view", "10", "--json", "mergeCommit", "-R", "o/r"];
        let fields = "state,mergedAt,mergeCommit";
        let among = ["pr", "view", "10", "--json", fields, "-R", "o/r"];
        for (etag, changes, only, others) in [
            (
                "W/\"open\"",
                &[][..],
                r#"{"mergeCommit":null}"#,
                r#"{"mergeCommit":null,"mergedAt":null,"state":"OPEN"}"#,
            ),
            (
                "W/\"closed\"",
                &closed[..],
                r#"{"mergeCommit":null}"#,
                r#"{"mergeCommit":null,"mergedAt":null,"state":"CLOSED"}"#,
            ),
            (
                "W/\"merged\"",
                &merged[..],
                r#"{"mergeCommit":{"oid":"m1"}}"#,
                r#"{"mergeCommit":{"oid":"m1"},"mergedAt":"2026-12-06T00:00:00Z","state":"MERGED"}"#,
            ),
        ] {
            sandbox.upstream(ROUTE, etag, &with(changes));
            for (args, expected, outcome) in [
                (alone, only, "miss"),
                (alone, only, "hit"),
                (among, others, "hit"),
            ] {
                let output = sandbox.gh(&args, &[])?;
                assert_eq!(printed(&output), ok(&format!("{expected}\n")), "{etag}");
                assert_eq!(sandbox.outcome(), outcome, "{etag}");
            }
        }
        // `gh pr view` itself never ran.
        assert!(sandbox.calls().iter().all(|args| args[0] != "pr"));
        Ok(())
    }

    #[test]
    fn a_merged_pull_request_without_its_merge_commit_runs_gh() -> Outcome {
        let sandbox = Sandbox::new()?;
        let merged = with(&[
            ("state", json!("closed")),
            ("merged_at", json!("2026-12-06T00:00:00Z")),
            ("merge_commit_sha", Value::Null),
        ]);
        sandbox.upstream(ROUTE, "W/\"1\"", &merged);
        let args = ["pr", "view", "10", "--json", "mergeCommit", "-R", "o/r"];
        let output = sandbox.gh(&args, &[])?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(sandbox.calls().pop().unwrap_or_default(), args);
        assert_eq!(sandbox.outcome(), "pass");
        Ok(())
    }

    #[test]
    fn an_unchanged_pull_request_is_a_hit_and_a_new_commit_is_seen() -> Outcome {
        let sandbox = Sandbox::new()?;
        sandbox.upstream(ROUTE, "W/\"1\"", &pull("c1").to_string());
        for (head, etag, outcome) in [
            ("c1", "W/\"1\"", "miss"),
            ("c1", "W/\"1\"", "hit"),
            ("c2", "W/\"2\"", "miss"),
            ("c2", "W/\"2\"", "hit"),
        ] {
            sandbox.upstream(ROUTE, etag, &pull(head).to_string());
            let output = sandbox.gh(&VIEW, &[])?;
            let expected = format!("{{\"headRefOid\":\"{head}\"}}\n");
            assert_eq!(printed(&output), ok(&expected), "{head} {outcome}");
            let line = sandbox.log().pop().unwrap_or_default();
            assert_eq!(
                line.get(8..),
                Some(&["pr view".to_owned(), outcome.to_owned()][..])
            );
        }
        // `gh pr view` itself never ran.
        assert!(sandbox.calls().iter().all(|args| args[0] != "pr"));
        assert_eq!(sandbox.api_calls(0).len(), 4);
        Ok(())
    }

    #[test]
    fn the_entry_is_that_of_gh_api_and_the_host_is_the_one_named() -> Outcome {
        let sandbox = Sandbox::new()?;
        sandbox.upstream(ROUTE, "W/\"1\"", &pull("c1").to_string());
        sandbox.gh(&["api", ROUTE], &[])?;
        sandbox.gh(&VIEW, &[])?;
        assert_eq!(sandbox.outcome(), "hit");

        let mut other = VIEW;
        other[6] = "ghe.example.com/o/r";
        let output = sandbox.gh(&other, &[])?;
        assert_eq!(printed(&output), ok("{\"headRefOid\":\"c1\"}\n"));
        // Another host is another entry.
        assert_eq!(sandbox.outcome(), "miss");
        let call = sandbox.api_calls(0).pop().unwrap_or_default();
        let host = call.windows(2).find(|pair| pair[0] == "--hostname");
        assert_eq!(host.map(|pair| pair[1].as_str()), Some("ghe.example.com"));
        Ok(())
    }

    #[test]
    fn jq_gives_the_bare_commit() -> Outcome {
        let Some(jq) = which(if cfg!(windows) { "jq.exe" } else { "jq" }) else {
            return Ok(());
        };
        let sandbox = Sandbox::new()?;
        sandbox.upstream(ROUTE, "W/\"1\"", &pull("c1").to_string());
        let directory = jq.parent().ok_or("jq has no directory")?.to_owned();
        let path = std::env::join_paths([sandbox.root.join("fake"), directory])?;
        let path = path.to_str().ok_or("PATH is not UTF-8")?;
        let args = [&VIEW[..], &["--jq", ".headRefOid"]].concat();
        let output = sandbox.gh(&args, &[("PATH", path)])?;
        assert_eq!(printed(&output), ok("c1\n"));
        // As `gh` does, nothing but the line break for the `null`.
        let args = ["pr", "view", "10", "--json", "mergeCommit", "-R", "o/r"];
        let args = [&args[..], &["--jq", ".mergeCommit.oid"]].concat();
        let output = sandbox.gh(&args, &[("PATH", path)])?;
        assert_eq!(printed(&output), ok("\n"));
        Ok(())
    }

    #[test]
    fn what_it_cannot_read_runs_gh_unchanged_with_its_reason() -> Outcome {
        let sandbox = Sandbox::new()?;
        sandbox.upstream(ROUTE, "W/\"1\"", &pull("c1").to_string());
        for (args, variables, reason, reads) in [
            // Neither the copy nor the live read serves `mergeable`.
            (
                &["pr", "view", "10", "--json", "headRefOid,mergeable"][..],
                &[][..],
                "field:mergeable",
                0,
            ),
            (
                &["pr", "view", "10", "--json", "headRefOid,statusCheckRollup"][..],
                &[][..],
                "field:statusCheckRollup",
                0,
            ),
            (
                &["pr", "view", "10", "--json", "body,mergeable,headRefOid"][..],
                &[][..],
                "field:mergeable",
                0,
            ),
            // Each field is served by one of the two, but no read answers both.
            (
                &["pr", "view", "10", "--json", "headRefOid,labels"][..],
                &[][..],
                "field:headRefOid",
                0,
            ),
            // Without a number `-R` is an error of `gh`: nothing is read live.
            (
                &["pr", "view", "--json", "headRefOid,mergeable"][..],
                &[][..],
                "field:headRefOid",
                0,
            ),
            (
                &["pr", "list", "--json", "body,mergeable"][..],
                &[][..],
                "field:body",
                0,
            ),
            // No copy of the repository, so none has the number of a branch.
            (
                &["pr", "view", "feat/10-x", "--json", "headRefOid"],
                &[],
                "field:headRefOid",
                0,
            ),
            (
                &["pr", "view", "--json", "headRefOid"],
                &[],
                "field:headRefOid",
                0,
            ),
            (
                &["pr", "view", "10", "--json", "headRefOid", "--comments"],
                &[],
                "flag:--comments",
                0,
            ),
            (
                &["pr", "list", "--json", "headRefOid"],
                &[],
                "field:headRefOid",
                0,
            ),
            (
                &["pr", "view", "10", "--json", "headRefOid"],
                &[("GITHUB_QUOTA_CACHE", "off")],
                "off",
                0,
            ),
            (
                &["pr", "view", "10", "--json", "headRefOid"],
                &[("GH_FORCE_TTY", "1")],
                "tty",
                0,
            ),
            // No `jq` on PATH: known before anything is read.
            (
                &["pr", "view", "10", "--json", "headRefOid", "--jq", "."],
                &[],
                "field:headRefOid",
                0,
            ),
            // A 404: `gh` says what is wrong.
            (
                &["pr", "view", "99", "--json", "headRefOid"],
                &[],
                "field:headRefOid",
                1,
            ),
        ] {
            let args = [args, &["-R", "o/r"]].concat();
            let before = sandbox.calls().len();
            let output = sandbox.gh(&args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?} {variables:?}");
            assert_eq!(sandbox.api_calls(before).len(), reads, "{args:?}");
            assert_eq!(sandbox.calls().pop().unwrap_or_default(), args);
            let line = sandbox.log().pop().unwrap_or_default();
            let tail = ["pass".to_owned(), reason.to_owned()];
            assert_eq!(line.get(9..), Some(&tail[..]), "{args:?} {variables:?}");
        }
        Ok(())
    }

    /// The REST answer as for a pull request whose head is in its own
    /// repository, with `changes` on top.
    fn of_branch(changes: &[(&str, Value)]) -> String {
        let mut pull = pull("c1");
        pull["head"]["repo"] = json!({ "full_name": "O/r" });
        pull["base"]["repo"] = json!({ "full_name": "O/r", "default_branch": "main" });
        for (name, value) in changes {
            match pull.pointer_mut(name) {
                Some(slot) => *slot = value.clone(),
                None => return String::new(),
            }
        }
        pull.to_string()
    }

    const ON_BRANCH: [&str; 7] = [
        "pr",
        "view",
        "feat/10-x",
        "--json",
        "number,headRefOid",
        "-R",
        "o/r",
    ];

    #[test]
    fn a_branch_is_read_live_under_the_number_of_the_copy() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        let sandbox = Sandbox::new()?;
        let server = [("FAKE_GH_SERVER", sandbox.server.as_str())];
        sandbox.upstream(ROUTE, "W/\"1\"", &of_branch(&[]));
        let expected = ok("{\"headRefOid\":\"c1\",\"number\":10}\n");
        for outcome in ["miss", "hit"] {
            let output = mirrored.gh(&ON_BRANCH, &server)?;
            assert_eq!(printed(&output), expected, "{outcome}");
            assert_eq!(mirrored.outcome(), outcome);
        }

        // Every field, byte for byte as for the number.
        let by_number = mirrored.gh(
            &["pr", "view", "10", "--json", FIELDS, "-R", "o/r"],
            &server,
        )?;
        let by_branch = mirrored.gh(
            &["pr", "view", "feat/10-x", "--json", FIELDS, "-R", "o/r"],
            &server,
        )?;
        assert_eq!(printed(&by_number).2, Some(0));
        assert_eq!(printed(&by_branch), printed(&by_number));

        // The branch that is checked out.
        mirrored.run_git(&["init", "-q", "-b", "feat/10-x"])?;
        let current = ["pr", "view", "--json", "number,headRefOid"];
        let env = [server[0], ("GH_REPO", "o/r")];
        let output = mirrored.gh(&current, &env)?;
        assert_eq!(printed(&output), expected);
        assert_eq!(mirrored.outcome(), "hit");
        // No `gh pr view` ran.
        assert_eq!(mirrored.runs(0), 0);

        // The copy is refreshed by `max-age` before it is asked.
        mirrored.configure("max-age = 0\n")?;
        let requests = mirrored.requests();
        let output = mirrored.gh(&ON_BRANCH, &server)?;
        assert_eq!(printed(&output), expected);
        assert!(mirrored.requests() > requests, "no refresh");

        // A pull request of the default branch is found while it is open.
        sandbox.upstream(
            ROUTE,
            "W/\"default\"",
            &of_branch(&[("/base/repo/default_branch", json!("feat/10-x"))]),
        );
        let output = mirrored.gh(&ON_BRANCH, &server)?;
        assert_eq!(printed(&output), expected);
        Ok(())
    }

    #[test]
    fn a_rest_answer_that_is_not_of_the_branch_runs_gh() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        let sandbox = Sandbox::new()?;
        let server = [("FAKE_GH_SERVER", sandbox.server.as_str())];
        for (etag, answer) in [
            (
                "W/\"renamed\"",
                of_branch(&[("/head/ref", json!("feat/other"))]),
            ),
            (
                "W/\"fork\"",
                of_branch(&[("/head/repo/full_name", json!("x/r"))]),
            ),
            ("W/\"gone\"", of_branch(&[("/head/repo", Value::Null)])),
            // `gh` finds no closed pull request of the default branch.
            (
                "W/\"default\"",
                of_branch(&[
                    ("/state", json!("closed")),
                    ("/base/repo/default_branch", json!("feat/10-x")),
                ]),
            ),
        ] {
            sandbox.upstream(ROUTE, etag, &answer);
            let before = mirrored.calls();
            let output = mirrored.gh(&ON_BRANCH, &server)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{etag}");
            assert_eq!(mirrored.runs(before), 1, "{etag}");
            assert_eq!(mirrored.last_call(), ON_BRANCH, "{etag}");
            assert_eq!(mirrored.tail(), ["pass", "field:headRefOid"], "{etag}");
        }
        assert_eq!(mirrored.pull_reads(), 4);
        Ok(())
    }

    #[test]
    fn a_branch_the_copy_cannot_tell_runs_gh_without_a_read() -> Outcome {
        // Pull requests 11 and 14 have one head.
        let mirrored = Mirrored::with_files(&[
            ("no-closes", ""),
            ("pulls.json", r#"{"14": {"head": "feat/11-x"}}"#),
        ])?;
        let view = |selector: &'static str| ["pr", "view", selector, "--json", "headRefOid"];
        let env = [("GH_REPO", "o/r")];
        for (selector, reason) in [
            ("feat/99-x", "field:headRefOid"),
            ("feat/11-x", "field:headRefOid"),
            ("o:feat/10-x", "other"),
            ("https://github.com/o/r/pull/10", "other"),
        ] {
            let args = view(selector);
            let before = mirrored.calls();
            let output = mirrored.gh(&args, &env)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{selector}");
            assert_eq!(mirrored.runs(before), 1, "{selector}");
            assert_eq!(mirrored.tail(), ["pass", reason], "{selector}");
        }

        // The rule for the reason is that of a number.
        mirrored.run_git(&["init", "-q", "-b", "feat/10-x"])?;
        for (args, reason) in [
            (
                &["pr", "view", "feat/10-x", "--json", "headRefOid,mergeable"][..],
                "field:mergeable",
            ),
            (
                &["pr", "view", "--json", "number,body,mergeable"],
                "field:mergeable",
            ),
            (
                &["pr", "view", "feat/10-x", "--json", "headRefOid,labels"],
                "field:headRefOid",
            ),
            (&["pr", "view", "--json", "labels,body"], "field:body"),
        ] {
            let before = mirrored.calls();
            let output = mirrored.gh(args, &env)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?}");
            assert_eq!(mirrored.runs(before), 1, "{args:?}");
            assert_eq!(mirrored.tail(), ["pass", reason], "{args:?}");
        }

        // Detached, and a repository without a copy.
        let commit = ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q"];
        mirrored.run_git(&[&commit[..], &["--allow-empty", "-m", "x"]].concat())?;
        mirrored.run_git(&["checkout", "-q", "--detach"])?;
        for (args, variables) in [
            (&["pr", "view", "--json", "headRefOid"][..], &env),
            (
                &["pr", "view", "feat/10-x", "--json", "headRefOid"],
                &[("GH_REPO", "o/other")],
            ),
        ] {
            let before = mirrored.calls();
            let output = mirrored.gh(args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?}");
            assert_eq!(mirrored.runs(before), 1, "{args:?}");
            assert_eq!(mirrored.tail(), ["pass", "field:headRefOid"], "{args:?}");
        }
        assert_eq!(mirrored.pull_reads(), 0);
        Ok(())
    }

    #[test]
    fn a_failed_refresh_is_not_repeated_for_fields_the_copy_holds() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        mirrored.configure("max-age = 0\n")?;
        fs::write(mirrored.broken(), "r 404\n")?;
        let requests_of = |args: &[&str]| -> Result<usize, Box<dyn std::error::Error>> {
            let before = mirrored.requests();
            let output = mirrored.gh(args, &[("GH_REPO", "o/r")])?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?}");
            assert_eq!(mirrored.tail(), ["pass", "refresh:o/r"], "{args:?}");
            Ok(mirrored.requests() - before)
        };
        let once = requests_of(&["pr", "list", "--json", "number"])?;
        assert!(once > 0);
        let view = ["pr", "view", "feat/10-x", "--json", "number"];
        assert_eq!(requests_of(&view)?, once);
        Ok(())
    }

    #[test]
    fn the_copy_still_answers_what_it_holds() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        let sandbox = Sandbox::new()?;
        sandbox.upstream(ROUTE, "W/\"1\"", &pull("c1").to_string());
        let server = [("FAKE_GH_SERVER", sandbox.server.as_str())];
        let args = ["pr", "view", "10", "--json", "number,isDraft", "-R", "o/r"];
        let output = mirrored.gh(&args, &server)?;
        assert_eq!(printed(&output), ok("{\"isDraft\":false,\"number\":10}\n"));
        assert_eq!(mirrored.outcome(), "mirror");
        assert_eq!(mirrored.calls(), 0);

        // The copy is young, and the commit is that of the server all the same.
        for head in ["c1", "c2"] {
            sandbox.upstream(ROUTE, &format!("W/\"{head}\""), &pull(head).to_string());
            let output = mirrored.gh(&VIEW, &server)?;
            let expected = format!("{{\"headRefOid\":\"{head}\"}}\n");
            assert_eq!(printed(&output), ok(&expected));
            assert_eq!(mirrored.outcome(), "miss");
        }
        Ok(())
    }
}

mod live_comments {
    use super::issue_view::Mirrored;
    use super::{Outcome, Sandbox, ok, printed, which};
    use serde_json::{Value, json};

    const ROUTE: &str = "repos/o/r/issues/7/comments?per_page=100";
    const RAW: [&str; 6] = ["issue", "view", "7", "--comments", "-R", "o/r"];
    const JSON: [&str; 7] = ["issue", "view", "7", "--json", "comments", "-R", "o/r"];

    /// The part of a REST answer that matters, and more that does not.
    fn comment(id: u64, login: &str, kind: &str, body: &str) -> Value {
        json!({
            "id": id,
            "node_id": format!("IC_{id}"),
            "html_url": format!("https://github.com/O/r/issues/7#issuecomment-{id}"),
            "user": { "login": login, "type": kind },
            "author_association": "OWNER",
            "body": body,
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-01T00:00:00Z",
            "minimized": null,
            "reactions": { "total_count": 0, "+1": 0 },
        })
    }

    fn three() -> Value {
        let mut edited = comment(2, "octocat", "User", "a < b & c\r\nnext \u{2028}");
        edited["updated_at"] = json!("2026-12-02T00:00:00Z");
        edited["author_association"] = json!("CONTRIBUTOR");
        json!([
            comment(1, "me", "User", "first"),
            edited,
            comment(3, "github-actions[bot]", "Bot", "<!-- mark -->"),
        ])
    }

    fn sandbox(comments: &Value) -> Result<Sandbox, Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new()?;
        sandbox.upstream("user", "W/\"me\"", "{\"login\":\"me\"}");
        sandbox.upstream("repos/o/r/issues/7", "W/\"i\"", "{\"number\":7}");
        sandbox.upstream(ROUTE, "W/\"1\"", &comments.to_string());
        Ok(sandbox)
    }

    #[test]
    fn the_raw_form_is_that_of_gh() -> Outcome {
        let one = json!([comment(1, "me", "User", "first")]);
        let first =
            "author:\tme\nassociation:\towner\nedited:\tfalse\nstatus:\tnone\n--\nfirst\n--\n";
        let rest = concat!(
            "author:\toctocat\nassociation:\tcontributor\nedited:\ttrue\nstatus:\tnone\n",
            "--\na < b & c\r\nnext \u{2028}\n--\n",
            "author:\tgithub-actions\nassociation:\towner\nedited:\tfalse\nstatus:\tnone\n",
            "--\n<!-- mark -->\n--\n"
        );
        for (comments, expected) in [
            (json!([]), String::new()),
            (one, first.to_owned()),
            (three(), format!("{first}{rest}")),
        ] {
            let sandbox = sandbox(&comments)?;
            for args in [
                &RAW[..],
                &["issue", "view", "#7", "-c", "-R", "o/r"],
                &["issue", "view", "-R=o/r", "--comments", "7"],
            ] {
                assert_eq!(printed(&sandbox.gh(args, &[])?), ok(&expected), "{args:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn the_json_form_is_that_of_gh() -> Outcome {
        let expected = concat!(
            r#"{"comments":[{"id":"IC_1","author":{"login":"me"},"authorAssociation":"OWNER","#,
            r#""body":"first","createdAt":"2026-12-01T00:00:00Z","includesCreatedEdit":false,"#,
            r#""isMinimized":false,"minimizedReason":"","reactionGroups":[],"#,
            r#""url":"https://github.com/O/r/issues/7#issuecomment-1","viewerDidAuthor":true},"#,
            r#"{"id":"IC_2","author":{"login":"octocat"},"authorAssociation":"CONTRIBUTOR","#,
            r#""body":"a < b & c\r\nnext \u2028","createdAt":"2026-12-01T00:00:00Z","#,
            r#""includesCreatedEdit":true,"#,
            r#""isMinimized":false,"minimizedReason":"","reactionGroups":[],"#,
            r#""url":"https://github.com/O/r/issues/7#issuecomment-2","viewerDidAuthor":false},"#,
            r#"{"id":"IC_3","author":{"login":"github-actions"},"authorAssociation":"OWNER","#,
            r#""body":"<!-- mark -->","createdAt":"2026-12-01T00:00:00Z","#,
            r#""includesCreatedEdit":false,"#,
            r#""isMinimized":false,"minimizedReason":"","reactionGroups":[],"#,
            r#""url":"https://github.com/O/r/issues/7#issuecomment-3","viewerDidAuthor":false}]}"#,
            "\n"
        );
        assert_eq!(printed(&sandbox(&three())?.gh(&JSON, &[])?), ok(expected));
        let output = sandbox(&json!([]))?.gh(&JSON, &[])?;
        assert_eq!(printed(&output), ok("{\"comments\":[]}\n"));
        Ok(())
    }

    /// `gh` prints an error for it in the raw form, and the comments as JSON.
    #[test]
    fn the_raw_form_of_a_pull_request_is_left_to_gh() -> Outcome {
        let mut comment = comment(1, "me", "User", "first");
        comment["html_url"] = json!("https://github.com/O/r/pull/7#issuecomment-1");
        for comments in [json!([comment]), json!([])] {
            let sandbox = sandbox(&comments)?;
            let pull = "{\"number\":7,\"pull_request\":{}}";
            sandbox.upstream("repos/o/r/issues/7", "W/\"p\"", pull);
            assert_eq!(printed(&sandbox.gh(&RAW, &[])?), ok("write ok\n"));
            assert_eq!(sandbox.outcome(), "pass");
            sandbox.gh(&JSON, &[])?;
            assert_ne!(sandbox.outcome(), "pass");
        }
        Ok(())
    }

    #[test]
    fn unchanged_comments_are_a_hit_and_a_change_is_seen() -> Outcome {
        for args in [&RAW[..], &JSON[..]] {
            let sandbox = sandbox(&three())?;
            let deleted = json!([comment(1, "me", "User", "first")]);
            let mut bodies = Vec::new();
            for (comments, etag, outcome) in [
                (three(), "W/\"1\"", "miss"),
                (three(), "W/\"1\"", "hit"),
                (deleted, "W/\"2\"", "miss"),
            ] {
                sandbox.upstream(ROUTE, etag, &comments.to_string());
                let (stdout, ..) = printed(&sandbox.gh(args, &[])?);
                let line = sandbox.log().pop().unwrap_or_default();
                let tail = ["issue view".to_owned(), outcome.to_owned()];
                assert_eq!(line.get(8..), Some(&tail[..]), "{args:?}");
                bodies.push(stdout);
            }
            assert_eq!(bodies[0], bodies[1]);
            assert!(bodies[1].contains("mark") && !bodies[2].contains("mark"));
            // `gh issue view` itself never ran.
            assert!(sandbox.calls().iter().all(|args| args[0] != "issue"));
        }
        Ok(())
    }

    #[test]
    fn both_reads_go_to_the_host_named() -> Outcome {
        let sandbox = sandbox(&three())?;
        let mut args = JSON;
        args[6] = "ghe.example.com/o/r";
        sandbox.gh(&args, &[])?;
        assert_eq!(sandbox.outcome(), "miss");
        let calls = sandbox.api_calls(0);
        assert_eq!(calls.len(), 2);
        for call in calls {
            let host = call.windows(2).find(|pair| pair[0] == "--hostname");
            assert_eq!(host.map(|pair| pair[1].as_str()), Some("ghe.example.com"));
        }
        Ok(())
    }

    #[test]
    fn jq_gives_the_bare_bodies() -> Outcome {
        let Some(jq) = which(if cfg!(windows) { "jq.exe" } else { "jq" }) else {
            return Ok(());
        };
        let two = json!([
            comment(1, "me", "User", "first"),
            comment(2, "me", "User", "<b>"),
        ]);
        let sandbox = sandbox(&two)?;
        let directory = jq.parent().ok_or("jq has no directory")?.to_owned();
        let path = std::env::join_paths([sandbox.root.join("fake"), directory])?;
        let path = path.to_str().ok_or("PATH is not UTF-8")?;
        let args = [&JSON[..], &["--jq", ".comments[].body"]].concat();
        let output = sandbox.gh(&args, &[("PATH", path)])?;
        assert_eq!(printed(&output), ok("first\n<b>\n"));
        Ok(())
    }

    #[test]
    fn further_fields_come_from_the_copy() -> Outcome {
        let mirrored = Mirrored::started(true)?;
        let sandbox = sandbox(&json!([comment(1, "me", "User", "first")]))?;
        let server = [("FAKE_GH_SERVER", sandbox.server.as_str())];
        let args = [
            "issue",
            "view",
            "7",
            "--json",
            "title,comments,body",
            "-R",
            "o/r",
        ];
        let (stdout, _, code) = printed(&mirrored.gh(&args, &server)?);
        assert_eq!(code, Some(0));
        let start = r#"{"body":"line\r\nnext \u2028","comments":[{"id":"IC_1","#;
        let end = concat!(
            r#""viewerDidAuthor":true}],"title":"[PBI] seven <b> & co"}"#,
            "\n"
        );
        assert!(stdout.starts_with(start), "{stdout}");
        assert!(stdout.ends_with(end), "{stdout}");
        assert_eq!(mirrored.outcome(), "miss");

        // The copy is young, and the comments are those of the server all the same.
        sandbox.upstream(ROUTE, "W/\"2\"", "[]");
        let output = mirrored.gh(&args, &server)?;
        let expected =
            r#"{"body":"line\r\nnext \u2028","comments":[],"title":"[PBI] seven <b> & co"}"#;
        assert_eq!(printed(&output), ok(&format!("{expected}\n")));
        Ok(())
    }

    #[test]
    fn what_it_cannot_read_runs_gh_unchanged_with_its_reason() -> Outcome {
        let changed = |name: &str, value: Value| {
            let mut comment = comment(1, "me", "User", "first");
            comment[name] = value;
            json!([comment])
        };
        let full: Vec<Value> = (0..100).map(|id| comment(id, "me", "User", "x")).collect();
        let off = &[("GITHUB_QUOTA_CACHE", "off")][..];
        for (comments, args, variables, reason) in [
            (
                changed("minimized", json!({"reason": "spam"})),
                &["7", "--comments"][..],
                &[][..],
                "flag:--comments",
            ),
            (
                changed("reactions", json!({"total_count": 1})),
                &["7", "--json", "comments"],
                &[],
                "field:comments",
            ),
            (
                changed("user", Value::Null),
                &["7", "--comments"],
                &[],
                "flag:--comments",
            ),
            // Its name in `gh` is another one.
            (
                changed("user", json!({"login": "Copilot", "type": "Bot"})),
                &["7", "--comments"],
                &[],
                "flag:--comments",
            ),
            (
                Value::from(full),
                &["7", "--comments"],
                &[],
                "flag:--comments",
            ),
            (three(), &["7", "--comments"], off, "off"),
            (
                three(),
                &["7", "--comments"],
                &[("GH_FORCE_TTY", "1")],
                "tty",
            ),
            // A 404: `gh` says what is wrong.
            (three(), &["99", "--comments"], &[], "flag:--comments"),
            (
                three(),
                &["7", "--comments", "--json", "comments"],
                &[],
                "flag:--comments",
            ),
            (
                three(),
                &["7", "--comments", "--web"],
                &[],
                "flag:--comments",
            ),
            (three(), &["--comments"], &[], "flag:--comments"),
            // Neither the copy nor the comments serve `parent` or `projectItems`.
            (
                three(),
                &["7", "--json", "comments,parent"],
                &[],
                "field:parent",
            ),
            (
                three(),
                &["7", "--json", "comments,projectItems"],
                &[],
                "field:projectItems",
            ),
            // No copy for the further field.
            (
                three(),
                &["7", "--json", "comments,title"],
                &[],
                "field:comments",
            ),
            // No `jq` on PATH: known before anything is read.
            (
                three(),
                &["7", "--json", "comments", "--jq", "."],
                &[],
                "field:comments",
            ),
        ] {
            let sandbox = sandbox(&comments)?;
            let args = [&["issue", "view"][..], args, &["-R", "o/r"]].concat();
            let output = sandbox.gh(&args, variables)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{args:?} {variables:?}");
            assert_eq!(sandbox.calls().pop().unwrap_or_default(), args);
            let line = sandbox.log().pop().unwrap_or_default();
            let tail = ["pass".to_owned(), reason.to_owned()];
            assert_eq!(line.get(9..), Some(&tail[..]), "{args:?} {variables:?}");
        }
        Ok(())
    }
}

/// `gh issue view` of an old copy: one issue is confirmed by a conditional
/// REST read, and the repository is not refreshed.
mod confirmed_issue {
    use pinax::Issue;
    use serde_json::{Value, json};

    use super::issue_view::{Mirrored, seven};
    use super::*;

    const ROUTE: &str = "repos/o/r/issues/7";
    const VIEW: [&str; 7] = ["issue", "view", "7", "--json", "title", "-R", "o/r"];
    const TITLE: &str = "{\"title\":\"[PBI] seven <b> & co\"}\n";

    /// Issue 7 of the copy as REST answers it.
    fn rest() -> Value {
        let user = |id: &str, login: &str| json!({"node_id": id, "login": login, "type": "User"});
        json!({
            "number": 7,
            "node_id": "I_kwDOWab3T88AAAABqiNVFw",
            "title": "[PBI] seven <b> & co",
            "body": "line\r\nnext \u{2028}",
            "state": "closed",
            "state_reason": "completed",
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-02T00:00:00Z",
            "closed_at": "2026-12-02T00:00:00Z",
            "user": user("MDQ6VXNlcjU4MzIzMQ==", "octocat"),
            "labels": [
                {"node_id": "LA_kwDOWab3T88AAAADJ7t2Bg", "name": "bug",
                 "color": "d73a4a", "description": null},
                {"node_id": "LA_kwDOWab3T88AAAADJ7t1_g", "name": "ready",
                 "color": "0e8a16", "description": "Accepted for unattended work"},
            ],
            "milestone": {"number": 1, "title": "M001 first", "description": null, "due_on": null},
            "assignees": [user("MDQ6VXNlcjQ4MDkzOA==", "hubot")],
        })
    }

    /// A copy that is older than `max-age`, and the server of the reads.
    struct Old {
        mirrored: Mirrored,
        sandbox: Sandbox,
    }

    impl Old {
        fn new() -> Result<Self, Box<dyn Error>> {
            let mirrored = Mirrored::started(true)?;
            mirrored.configure("max-age = 0\n")?;
            let sandbox = Sandbox::new()?;
            sandbox.upstream(ROUTE, "W/\"1\"", &rest().to_string());
            Ok(Self { mirrored, sandbox })
        }

        fn gh(&self, args: &[&str]) -> std::io::Result<Output> {
            let server = [("FAKE_GH_SERVER", self.sandbox.server.as_str())];
            self.mirrored.gh(args, &server)
        }

        /// The call prints `stdout` with one read of the issue, no refresh
        /// and no other call of `gh`, and is logged as `outcome`.
        fn confirmed(&self, args: &[&str], stdout: &str, outcome: &str) -> Outcome {
            let (calls, requests) = (self.mirrored.calls(), self.mirrored.requests());
            assert_eq!(printed(&self.gh(args)?), ok(stdout), "{args:?}");
            assert_eq!(self.mirrored.routes(calls), [ROUTE], "{args:?}");
            assert_eq!(self.mirrored.requests(), requests, "no refresh");
            assert_eq!(self.mirrored.runs(calls), 0);
            assert_eq!(self.mirrored.tail(), [outcome], "{args:?}");
            Ok(())
        }

        /// One read, no refresh, then `gh` with the call unchanged.
        fn left_to_gh(&self, args: &[&str], reason: &str) -> Outcome {
            let (calls, requests) = (self.mirrored.calls(), self.mirrored.requests());
            assert_eq!(printed(&self.gh(args)?), ok("write ok\n"), "{args:?}");
            assert_eq!(self.mirrored.routes(calls), [ROUTE], "{args:?}");
            assert_eq!(self.mirrored.requests(), requests, "no refresh");
            assert_eq!(self.mirrored.runs(calls), 1);
            assert_eq!(self.mirrored.last_call(), args);
            assert_eq!(self.mirrored.tail(), ["pass", reason], "{args:?}");
            Ok(())
        }

        fn marks(&self) -> pinax::Result<Vec<u64>> {
            let stale = self.mirrored.mirror()?.stale()?;
            assert!(!stale.all);
            Ok(stale.numbers.into_iter().collect())
        }

        /// The number of calls and requests a call adds: the routes read and
        /// whether the repository was refreshed.
        fn reads(&self, args: &[&str]) -> Result<(Vec<String>, bool), Box<dyn Error>> {
            let (calls, requests) = (self.mirrored.calls(), self.mirrored.requests());
            self.gh(args)?;
            let refreshed = self.mirrored.requests() > requests;
            Ok((self.mirrored.routes(calls), refreshed))
        }
    }

    #[test]
    fn the_first_read_is_a_miss_and_a_304_a_hit() -> Outcome {
        let old = Old::new()?;
        old.confirmed(&VIEW, TITLE, "miss")?;
        old.confirmed(&VIEW, TITLE, "hit")?;
        assert_eq!(old.marks()?, Vec::<u64>::new());
        assert_eq!(old.mirrored.report()?["calls"]["saved"]["cache_hit"], 1);
        Ok(())
    }

    #[test]
    fn the_wait_of_a_rate_limit_leaves_the_read_of_one_issue() -> Outcome {
        let old = Old::new()?;
        let broken = old.mirrored.broken();
        fs::write(&broken, "r 429\n")?;
        old.gh(&["issue", "list", "--json", "title", "-R", "o/r"])?;
        assert_eq!(old.mirrored.outcome(), "pass");

        old.confirmed(&VIEW, TITLE, "miss")
    }

    #[test]
    fn a_200_that_equals_the_copy_is_answered_from_it() -> Outcome {
        let old = Old::new()?;
        old.confirmed(&VIEW, TITLE, "miss")?;
        // Another ETag for values `gh` does not print.
        let mut issue = rest();
        issue["comments"] = json!(3);
        old.sandbox.upstream(ROUTE, "W/\"2\"", &issue.to_string());
        old.confirmed(&VIEW, TITLE, "miss")
    }

    #[test]
    fn a_changed_issue_is_marked_stale_and_left_to_gh() -> Outcome {
        let old = Old::new()?;
        let mut issue = rest();
        issue["title"] = json!("renamed");
        issue["updated_at"] = json!("2026-12-03T00:00:00Z");
        old.sandbox.upstream(ROUTE, "W/\"2\"", &issue.to_string());
        old.left_to_gh(&VIEW, "changed")?;
        assert_eq!(old.marks()?, [7]);
        let reasons = &old.mirrored.report()?["not_mirrored"]["reasons"];
        assert_eq!(*reasons, json!([{"reason": "changed", "calls": 1}]));

        // With the mark the repository is refreshed, as before.
        let (routes, refreshed) = old.reads(&VIEW)?;
        assert!(routes.is_empty() && refreshed, "{routes:?}");
        Ok(())
    }

    #[test]
    fn a_cache_entry_newer_than_the_copy_is_not_answered_from_the_copy() -> Outcome {
        let old = Old::new()?;
        let newer = Issue {
            title: "newer".to_owned(),
            ..seven()
        };
        old.mirrored.mirror()?.write_issue(&newer)?;
        let mut issue = rest();
        issue["title"] = json!("newer");
        old.sandbox.upstream(ROUTE, "W/\"2\"", &issue.to_string());
        old.confirmed(&VIEW, "{\"title\":\"newer\"}\n", "miss")?;

        // The copy falls behind the entry, and the server answers 304.
        old.mirrored.mirror()?.write_issue(&seven())?;
        old.left_to_gh(&VIEW, "changed")?;
        assert_eq!(old.marks()?, [7]);
        Ok(())
    }

    #[test]
    fn a_renamed_label_or_milestone_with_the_same_updated_at_is_seen() -> Outcome {
        for (pointer, value) in [
            ("/labels/0/name", "defect"),
            ("/milestone/title", "M001 renamed"),
        ] {
            let old = Old::new()?;
            let mut issue = rest();
            *issue.pointer_mut(pointer).ok_or("no such value")? = json!(value);
            old.sandbox.upstream(ROUTE, "W/\"2\"", &issue.to_string());
            old.left_to_gh(&VIEW, "changed")?;
            assert_eq!(old.marks()?, [7], "{pointer}");
        }
        Ok(())
    }

    #[test]
    fn a_failed_read_leaves_the_call_to_gh_and_marks_nothing() -> Outcome {
        let old = Old::new()?;
        for status in ["403 Forbidden", "404 Not Found", "410 Gone"] {
            old.sandbox.upstream(ROUTE, &format!("!{status}"), "{}");
            old.left_to_gh(&VIEW, "read")?;
        }
        // An answer that is not an issue says nothing either.
        old.sandbox.upstream(ROUTE, "W/\"2\"", "{}");
        old.left_to_gh(&VIEW, "read")?;
        // The network: nobody listens.
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.to_string();
        let before = old.mirrored.calls();
        let output = old.mirrored.gh(&VIEW, &[("FAKE_GH_SERVER", &port)])?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(old.mirrored.runs(before), 1);
        assert_eq!(old.mirrored.tail(), ["pass", "read"]);
        assert_eq!(old.marks()?, Vec::<u64>::new());
        Ok(())
    }

    #[test]
    fn an_issue_missing_from_the_copy_is_refreshed_for() -> Outcome {
        let old = Old::new()?;
        let (routes, refreshed) =
            old.reads(&["issue", "view", "99", "--json", "title", "-R", "o/r"])?;
        assert!(routes.is_empty() && refreshed, "{routes:?}");
        assert_eq!(old.mirrored.tail(), ["pass", "missing"]);
        Ok(())
    }

    #[test]
    fn a_young_copy_and_the_other_reads_are_as_before() -> Outcome {
        let old = Old::new()?;
        old.mirrored.configure("max-age = 3600\n")?;
        let calls = old.mirrored.calls();
        assert_eq!(printed(&old.gh(&VIEW)?), ok(TITLE));
        assert_eq!(old.mirrored.calls(), calls);
        assert_eq!(old.mirrored.outcome(), "mirror");

        old.mirrored.configure("max-age = 0\n")?;
        for args in [
            &["issue", "list", "--json", "title", "-R", "o/r"][..],
            &["pr", "view", "10", "--json", "title", "-R", "o/r"],
            &["repo", "view", "o/r", "--json", "name"],
        ] {
            let (routes, refreshed) = old.reads(args)?;
            assert!(routes.is_empty() && refreshed, "{args:?} {routes:?}");
        }
        Ok(())
    }

    #[test]
    fn a_detail_the_copy_lacks_costs_no_request() -> Outcome {
        let old = Old::new()?;
        old.mirrored.mirror()?.write_issue(&Issue {
            node_id: None,
            ..seven()
        })?;
        let (routes, refreshed) =
            old.reads(&["issue", "view", "7", "--json", "id", "-R", "o/r"])?;
        assert!(routes.is_empty() && !refreshed, "{routes:?}");
        assert_eq!(old.mirrored.tail(), ["pass", "detail"]);
        Ok(())
    }

    #[test]
    fn further_fields_beside_comments_are_confirmed_the_same_way() -> Outcome {
        const COMMENTS: &str = "repos/o/r/issues/7/comments?per_page=100";
        const BOTH: [&str; 7] = [
            "issue",
            "view",
            "7",
            "--json",
            "title,comments",
            "-R",
            "o/r",
        ];
        let old = Old::new()?;
        old.sandbox.upstream(COMMENTS, "W/\"c\"", "[]");
        let expected = "{\"comments\":[],\"title\":\"[PBI] seven <b> & co\"}\n";
        for outcome in ["miss", "hit"] {
            let (calls, requests) = (old.mirrored.calls(), old.mirrored.requests());
            assert_eq!(printed(&old.gh(&BOTH)?), ok(expected));
            assert_eq!(old.mirrored.routes(calls), [ROUTE, COMMENTS]);
            assert_eq!(old.mirrored.requests(), requests, "no refresh");
            assert_eq!(old.mirrored.tail(), [outcome]);
        }

        // Unchanged comments, but a new answer for the issue: a miss.
        let mut issue = rest();
        issue["comments"] = json!(3);
        old.sandbox.upstream(ROUTE, "W/\"2\"", &issue.to_string());
        assert_eq!(printed(&old.gh(&BOTH)?), ok(expected));
        assert_eq!(old.mirrored.outcome(), "miss");

        issue["title"] = json!("renamed");
        old.sandbox.upstream(ROUTE, "W/\"3\"", &issue.to_string());
        old.left_to_gh(&BOTH, "changed")?;
        assert_eq!(old.marks()?, [7]);
        Ok(())
    }
}

#[cfg(unix)]
mod shim {
    use super::*;
    use crate::common::executable;

    fn setup(sandbox: &Sandbox, command: &str, path: &[&str]) -> std::io::Result<Output> {
        sandbox
            .command(PINAX)
            .args([command, "--dir"])
            .arg(sandbox.root.join("bin"))
            .env("PATH", sandbox.path(path))
            .output()
    }

    fn script(sandbox: &Sandbox, directory: &str, text: &str) -> std::io::Result<()> {
        let directory = sandbox.root.join(directory);
        fs::create_dir_all(&directory)?;
        executable(&directory.join("gh"), text)
    }

    /// Runs `gh` as a caller would, found on `path`.
    fn gh(sandbox: &Sandbox, args: &[&str], path: &[&str]) -> std::io::Result<Output> {
        sandbox
            .command("/bin/sh")
            .args(["-c", "gh \"$@\"", "sh"])
            .args(args)
            .env("PATH", sandbox.path(path))
            .output()
    }

    const PATH: [&str; 2] = ["bin", "fake"];

    #[test]
    fn setup_status_and_remove() -> Outcome {
        let sandbox = Sandbox::new()?;
        let logs = sandbox.root.join("state").join("gh-calls");
        fs::create_dir_all(&logs)?;
        fs::write(logs.join("2000-01-01.tsv"), "")?;

        let installed = setup(&sandbox, "setup-wrapper", &PATH)?;
        let (out, err, code) = printed(&installed);
        assert_eq!((err.as_str(), code), ("", Some(0)));
        assert!(out.contains("gh version 9.9.9"), "{out}");
        assert!(!out.contains("export PATH"), "{out}");
        assert!(!logs.join("2000-01-01.tsv").exists());

        let before = sandbox.log().len();
        let output = gh(&sandbox, &["pr", "view", "1"], &PATH)?;
        assert_eq!(printed(&output), ok("write ok\n"));
        assert_eq!(sandbox.log().len(), before + 1);

        let status = printed(&setup(&sandbox, "wrapper-status", &PATH)?).0;
        let bin = sandbox.root.join("bin").join("gh");
        assert!(status.starts_with(&format!(
            "wrapper: {} installed\nfirst on PATH: yes",
            bin.display()
        )));

        assert_eq!(
            setup(&sandbox, "remove-wrapper", &PATH)?.status.code(),
            Some(0)
        );
        assert!(!bin.exists());
        assert!(logs.exists());
        Ok(())
    }

    #[test]
    fn setup_names_the_path_line_when_the_directory_is_behind_gh() -> Outcome {
        let sandbox = Sandbox::new()?;
        let out = printed(&setup(&sandbox, "setup-wrapper", &["fake", "bin"])?).0;
        let bin = sandbox.root.join("bin");
        let line = format!("export PATH=\"{}:$PATH\"", bin.display());
        assert!(out.lines().any(|found| found == line), "{out}");
        Ok(())
    }

    #[test]
    fn setup_replaces_the_github_quota_wrapper_and_no_other_file() -> Outcome {
        let sandbox = Sandbox::new()?;
        let marker = "# github-quota gh wrapper: logs one line per call, then runs the next gh on PATH unchanged";
        script(&sandbox, "bin", &format!("#!/bin/sh\n{marker}\nexit 3\n"))?;
        assert_eq!(
            setup(&sandbox, "setup-wrapper", &PATH)?.status.code(),
            Some(0)
        );
        assert_eq!(gh(&sandbox, &["--version"], &PATH)?.status.code(), Some(0));

        script(&sandbox, "bin", "#!/bin/sh\necho mine\n")?;
        for command in ["setup-wrapper", "remove-wrapper"] {
            let output = setup(&sandbox, command, &PATH)?;
            assert_eq!(output.status.code(), Some(1), "{command}");
            assert!(printed(&output).1.contains("refusing"), "{command}");
        }
        let kept = fs::read_to_string(sandbox.root.join("bin").join("gh"))?;
        assert_eq!(kept, "#!/bin/sh\necho mine\n");
        Ok(())
    }

    #[test]
    fn setup_without_gh_installs_nothing() -> Outcome {
        let sandbox = Sandbox::new()?;
        let output = setup(&sandbox, "setup-wrapper", &["bin"])?;
        assert_eq!(output.status.code(), Some(1));
        assert!(!sandbox.root.join("bin").join("gh").exists());
        Ok(())
    }

    #[test]
    fn copies_and_other_wrappers_do_not_loop_or_log_twice() -> Outcome {
        let sandbox = Sandbox::new()?;
        setup(&sandbox, "setup-wrapper", &PATH)?;
        let copy = fs::read_to_string(sandbox.root.join("bin").join("gh"))?;
        script(&sandbox, "copy", &copy)?;
        let other = sandbox.root.join("other");
        script(
            &sandbox,
            "other",
            &format!(
                "#!/bin/sh\n# a foreign wrapper\nIFS=:\nfor d in $PATH; do [ \"$d\" = '{}' ] && continue; [ -x \"$d/gh\" ] && exec \"$d/gh\" \"$@\"; done\n",
                other.display()
            ),
        )?;
        for path in [
            &["bin", "bin", "copy", "fake"][..],
            &["bin", "other", "fake"],
        ] {
            let before = sandbox.log().len();
            let output = gh(&sandbox, &["repo", "view"], path)?;
            assert_eq!(printed(&output), ok("write ok\n"), "{path:?}");
            assert_eq!(sandbox.log().len(), before + 1, "{path:?}");
        }
        Ok(())
    }

    #[test]
    fn a_gh_started_by_a_shell_alias_of_gh_runs_and_is_logged() -> Outcome {
        let sandbox = Sandbox::new()?;
        setup(&sandbox, "setup-wrapper", &PATH)?;
        let before = sandbox.log().len();
        let output = gh(&sandbox, &["co"], &PATH)?;
        assert_eq!(printed(&output), ok("write ok\n"));
        let calls: Vec<String> = sandbox
            .log()
            .split_off(before)
            .iter()
            .map(|line| line[8].clone())
            .collect();
        assert_eq!(calls, ["co", "pr view"]);
        Ok(())
    }

    #[test]
    fn a_link_named_gh_acts_as_the_wrapper() -> Outcome {
        let sandbox = Sandbox::new()?;
        fs::create_dir_all(sandbox.root.join("bin"))?;
        link(Path::new(PINAX), &sandbox.root.join("bin").join("gh"))?;
        let output = gh(&sandbox, &["--version"], &PATH)?;
        assert_eq!(printed(&output), ok("gh version 9.9.9\n"));
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    #[test]
    fn wrapper_status_says_when_gh_exe_is_another_build() -> Outcome {
        let sandbox = Sandbox::new()?;
        let bin = sandbox.root.join("bin");
        let run = |pinax: &Path, command: &str| {
            sandbox
                .command(pinax)
                .args([command, "--dir"])
                .arg(&bin)
                .env("PATH", sandbox.path(&["bin", "fake"]))
                .output()
        };
        let installed = run(Path::new(PINAX), "setup-wrapper")?;
        assert_eq!(installed.status.code(), Some(0), "{installed:?}");

        let same = printed(&run(Path::new(PINAX), "wrapper-status")?).0;
        assert!(same.contains(" installed\n"), "{same}");
        assert!(!same.contains("differs"), "{same}");
        assert!(!same.contains("setup-wrapper"), "{same}");

        // As after an update: a binary of other bytes, which still runs.
        let updated = sandbox.root.join("updated");
        fs::create_dir_all(&updated)?;
        let updated = updated.join("pinax.exe");
        fs::copy(PINAX, &updated)?;
        File::options()
            .append(true)
            .open(&updated)?
            .write_all(b"another build")?;
        let other = printed(&run(&updated, "wrapper-status")?).0;
        let last = other.lines().last().unwrap_or_default();
        let gh = bin.join(GH);
        assert!(
            last.starts_with(&format!(
                "outdated: {} differs from the running pinax",
                gh.display()
            )),
            "{other}"
        );
        assert!(last.contains("`pinax setup-wrapper --dir "), "{other}");
        // The other lines are as before.
        assert_eq!(other.lines().count(), same.lines().count() + 1, "{other}");

        let fixed = run(&updated, "setup-wrapper")?;
        assert_eq!(fixed.status.code(), Some(0), "{fixed:?}");
        let fixed = printed(&run(&updated, "wrapper-status")?).0;
        assert!(!fixed.contains("differs"), "{fixed}");
        Ok(())
    }

    #[test]
    fn gh_from_powershell_cmd_and_node_each_write_one_line() -> Outcome {
        let sandbox = Sandbox::new()?;
        let bin = sandbox.root.join("bin");
        let output = sandbox
            .command(PINAX)
            .args(["setup-wrapper", "--dir"])
            .arg(&bin)
            .output()?;
        assert_eq!(output.status.code(), Some(0), "{:?}", printed(&output));

        // The test process finds the shells on its own PATH; they find `gh`
        // on the one of the sandbox.
        let mut path = sandbox.path(&["bin", "fake"]);
        path.push(";");
        path.push(std::env::var_os("SystemRoot").unwrap_or_default());
        path.push("\\System32");
        let node = which("node.exe").ok_or("CI has node")?;
        let script = "require('child_process').execFileSync('gh',['api','repos/o/r/milestones'],{stdio:'inherit'})";
        for (program, args) in [
            (
                which("pwsh.exe").ok_or("CI has pwsh")?,
                &["-NoProfile", "-Command", "gh api repos/o/r/milestones"][..],
            ),
            (node, &["-e", script]),
            (
                which("cmd.exe").ok_or("Windows has cmd")?,
                &["/C", "gh api repos/o/r/milestones"],
            ),
        ] {
            let before = sandbox.log().len();
            let output = sandbox
                .command(&program)
                .args(args)
                .env("PATH", &path)
                .output()?;
            assert_eq!(output.status.code(), Some(0), "{:?}", printed(&output));
            assert!(printed(&output).0.contains("M1"), "{program:?}");
            assert_eq!(sandbox.log().len(), before + 1, "{program:?}");
        }

        let output = sandbox
            .command(PINAX)
            .args(["remove-wrapper", "--dir"])
            .arg(&bin)
            .output()?;
        assert_eq!(output.status.code(), Some(0), "{:?}", printed(&output));
        assert!(!bin.join("gh.exe").exists());
        Ok(())
    }
}
