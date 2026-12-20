//! `pinax init`: the first sync of a repository, then the gh wrapper and the
//! MCP server. Both change files outside pinax, so each needs a yes: on a
//! terminal, or with its flag. Running it again changes nothing that is there.
//! `--harness` and `--global` say where the server is registered.

use std::fmt;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::ValueEnum;
use pinax::config::{Config, Key, Setting};
use pinax::sync::Environment as _;
use pinax::{RefreshOptions, wrapper};
use serde::Serialize;

use crate::mirror::{Failure, Process, Refreshed, Repository, line, open, refresh};

/// The harnesses that `init` knows, in the order it names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Harness {
    Claude,
    Codex,
    Copilot,
    Opencode,
}

impl Harness {
    const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Copilot, Self::Opencode];

    /// The name of its program.
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Copilot => "copilot",
            Self::Opencode => "opencode",
        }
    }
}

// One for each flag of the command line.
#[expect(clippy::struct_excessive_bools, reason = "they are flags")]
pub(crate) struct Options {
    pub repository: Repository,
    pub account: Option<String>,
    pub wrapper: bool,
    pub mcp: bool,
    /// Register the MCP server for the user, not for a project.
    pub global: bool,
    /// The harnesses to register with; all that are found when empty.
    pub harnesses: Vec<Harness>,
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    /// Done by this run.
    Installed,
    /// Was there before.
    Present,
    /// Tried, and it did not work.
    Failed,
    /// Left to the user.
    Manual,
}

/// The wrapper, or the MCP server in one harness.
#[derive(Serialize)]
struct Step {
    state: State,
    /// What the installation or its failure said.
    message: Option<String>,
    /// What to run or to add by hand.
    commands: Vec<String>,
}

impl Step {
    fn new(state: State) -> Self {
        Self {
            state,
            message: None,
            commands: Vec::new(),
        }
    }

    fn manual(commands: Vec<String>) -> Self {
        Self {
            commands,
            ..Self::new(State::Manual)
        }
    }
}

#[derive(Serialize)]
struct Registration {
    harness: &'static str,
    #[serde(flatten)]
    step: Step,
}

/// What `init --json` prints.
#[derive(Serialize)]
pub(crate) struct Done {
    repository: String,
    sync: Refreshed,
    wrapper: Step,
    mcp: Vec<Registration>,
    /// Further commands worth running.
    hints: Vec<String>,
}

impl fmt::Display for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = String::new();
        line(
            &mut text,
            &format!("{}: {}", self.repository, self.sync.summary()),
        );
        let steps = std::iter::once(("gh wrapper".to_owned(), &self.wrapper)).chain(
            self.mcp
                .iter()
                .map(|one| (format!("MCP server ({})", one.harness), &one.step)),
        );
        for (name, step) in steps {
            let state = match step.state {
                State::Installed => "installed",
                State::Present => "already installed",
                State::Failed => "failed",
                State::Manual => "not installed",
            };
            line(&mut text, &format!("{name}: {state}"));
            for row in step.message.iter().flat_map(|message| message.lines()) {
                line(&mut text, &format!("  {row}"));
            }
            if !step.commands.is_empty() {
                line(&mut text, "  to install it:");
            }
            for row in step.commands.iter().flat_map(|command| command.lines()) {
                line(&mut text, &format!("    {row}"));
            }
        }
        for hint in &self.hints {
            line(&mut text, hint);
        }
        f.write_str(&text)
    }
}

pub(crate) fn run(options: &Options) -> Result<Done, Failure> {
    let repository = &options.repository;
    // Forced: it is also the check of the access.
    let sync = refresh(
        &mut open(Some(repository))?,
        &RefreshOptions {
            account: options.account.clone(),
            force: true,
            ..RefreshOptions::default()
        },
    )?;
    let ask = !options.json && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    Ok(Done {
        repository: repository.to_string(),
        sync: sync.into(),
        wrapper: install_wrapper(options.wrapper, ask),
        mcp: register_mcp(options, ask),
        hints: hints(options)?,
    })
}

/// A yes to `question` on the terminal; anything else is a no.
fn confirm(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer).is_ok() && is_yes(&answer)
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn install_wrapper(yes: bool, ask: bool) -> Step {
    let Some(directory) = wrapper::default_directory() else {
        return Step {
            message: Some("no directory for the wrapper".to_owned()),
            ..Step::manual(vec!["pinax setup-wrapper --dir <dir>".to_owned()])
        };
    };
    if wrapper::is_installed(&directory) {
        return Step::new(State::Present);
    }
    let commands = vec!["pinax setup-wrapper".to_owned()];
    if !(yes || ask && confirm("Install the gh wrapper?")) {
        return Step::manual(commands);
    }
    match wrapper::setup(&directory) {
        Ok(report) => Step {
            message: Some(report),
            ..Step::new(State::Installed)
        },
        Err(reason) => Step {
            message: Some(reason),
            commands,
            ..Step::new(State::Failed)
        },
    }
}

/// The executable `name` on `PATH`. On Windows npm installs `.cmd` files.
fn on_path(name: &str) -> Option<PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|directory| !directory.as_os_str().is_empty())
        .flat_map(|directory| {
            extensions
                .iter()
                .map(move |extension| directory.join(format!("{name}{extension}")))
        })
        .find(|file| {
            std::fs::metadata(file).is_ok_and(|metadata| {
                #[cfg(unix)]
                let executable =
                    std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0;
                #[cfg(not(unix))]
                let executable = true;
                metadata.is_file() && executable
            })
        })
        // A harness may be run in another directory than this one.
        .and_then(|file| std::path::absolute(file).ok())
}

/// The command of the server, as the harness starts it. It finds the repository
/// in the directory it is started in; another one has to be named, except for a
/// server of the user, which serves whatever directory it is started in.
fn server_command(repository: &Repository, global: bool) -> Vec<String> {
    let mut command = vec!["pinax".to_owned(), "mcp".to_owned()];
    if global {
        return command;
    }
    let here = Repository::of_origin().ok();
    if !here.is_some_and(|here| {
        here.to_string()
            .eq_ignore_ascii_case(&repository.to_string())
    }) {
        command.extend(["--repo".to_owned(), repository.to_string()]);
    }
    command
}

/// The arguments that add `server` to `harness`.
fn add_args(harness: Harness, global: bool, server: &[String]) -> Vec<String> {
    let mut args = vec!["mcp", "add"];
    // The other harnesses write the configuration of the user anyway.
    if global && harness == Harness::Claude {
        args.extend(["--scope", "user"]);
    }
    args.extend(["pinax", "--"]);
    args.into_iter()
        .map(str::to_owned)
        .chain(server.iter().cloned())
        .collect()
}

/// What to add by hand for `harness`.
fn lines_for(harness: Harness, global: bool, server: &[String]) -> String {
    if harness == Harness::Opencode {
        let file = if global {
            "~/.config/opencode/opencode.json"
        } else {
            "opencode.json"
        };
        format!(
            "# in {file}\n\"mcp\": {{\n  \"pinax\": {{ \"type\": \"local\", \"command\": {}, \"enabled\": true }}\n}}",
            serde_json::Value::from(server.to_vec())
        )
    } else {
        format!(
            "{} {}",
            harness.name(),
            add_args(harness, global, server).join(" ")
        )
    }
}

/// Runs a harness without input. Returns what it printed; the error of a failed
/// run says what it printed to stderr.
fn call(program: &Path, args: &[&str], directory: Option<&Path>) -> Result<String, String> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let output = command
        .output()
        .map_err(|error| format!("cannot run {}: {error}", program.display()))?;
    let said = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        return Ok(format!(
            "{}\n{said}",
            String::from_utf8_lossy(&output.stdout)
        ));
    }
    Err(format!("{}: {}", output.status, said.trim()))
}

/// Whether `harness` knows a server `pinax`.
fn is_registered(harness: Harness, program: &Path, global: bool) -> bool {
    // For `--global` a registration of a project does not count: the root
    // directory belongs to none.
    let directory = global.then(|| Path::new("/"));
    if harness == Harness::Opencode {
        // It has no `get`. A server has a line with a bullet and its name.
        call(program, &["mcp", "list"], directory).is_ok_and(|said| {
            said.lines().any(|line| {
                line.contains(['●', '•']) && line.split_whitespace().any(|word| word == "pinax")
            })
        })
    } else {
        call(program, &["mcp", "get", "pinax"], directory).is_ok()
    }
}

/// The arguments of the registration, if `harness` can do it without asking.
/// `OpenCode` can when the help of its `mcp add` shows the options for it.
fn registration_args(
    harness: Harness,
    program: &Path,
    global: bool,
    server: &[String],
) -> Option<Vec<String>> {
    let mut args = add_args(harness, global, server);
    if harness == Harness::Opencode {
        let help = call(program, &["mcp", "add", "--help"], None).ok()?;
        if !help.contains("--env") {
            return None;
        }
        // A version with this option writes the project configuration without it.
        if global && help.contains("--global") {
            args.insert(2, "--global".to_owned());
        }
    }
    Some(args)
}

/// What `init` found out about a harness before it changes anything.
enum Found {
    Present,
    /// Can be added by running the program with these arguments.
    Addable(PathBuf, Vec<String>),
    Manual,
}

fn register_mcp(options: &Options, ask: bool) -> Vec<Registration> {
    let global = options.global;
    let server = server_command(&options.repository, global);
    let mut harnesses: Vec<(Harness, Option<PathBuf>)> = Harness::ALL
        .into_iter()
        .filter(|harness| options.harnesses.is_empty() || options.harnesses.contains(harness))
        .map(|harness| (harness, on_path(harness.name())))
        .collect();
    // Without `--harness` only those found; when there is none, the way for each.
    if options.harnesses.is_empty() && harnesses.iter().any(|(_, program)| program.is_some()) {
        harnesses.retain(|(_, program)| program.is_some());
    }
    // A harness is run only with a yes or a terminal to ask on.
    let found: Vec<(Harness, Found)> = harnesses
        .into_iter()
        .map(|(harness, program)| {
            let found = match program {
                Some(program) if options.mcp || ask => {
                    if is_registered(harness, &program, global) {
                        Found::Present
                    } else {
                        registration_args(harness, &program, global, &server)
                            .map_or(Found::Manual, |args| Found::Addable(program, args))
                    }
                }
                _ => Found::Manual,
            };
            (harness, found)
        })
        .collect();
    let addable = found
        .iter()
        .any(|(_, found)| matches!(found, Found::Addable(..)));
    let install = addable && (options.mcp || ask && confirm("Register the MCP server?"));
    found
        .into_iter()
        .map(|(harness, found)| {
            let commands = vec![lines_for(harness, global, &server)];
            let step = match found {
                Found::Present => Step::new(State::Present),
                Found::Addable(program, args) if install => {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    match call(&program, &args, None) {
                        Ok(_) => Step::new(State::Installed),
                        Err(reason) => Step {
                            message: Some(reason),
                            commands,
                            ..Step::new(State::Failed)
                        },
                    }
                }
                Found::Addable(..) | Found::Manual => Step::manual(commands),
            };
            Registration {
                harness: harness.name(),
                step,
            }
        })
        .collect()
}

/// `--account` is for this run only: say how to keep it.
fn hints(options: &Options) -> Result<Vec<String>, Failure> {
    let (Some(account), Some(path)) = (&options.account, Process.config_file()) else {
        return Ok(Vec::new());
    };
    let key = options.repository.account_key()?;
    if Config::load(path)?.get(&key)? == Some(Setting::Account(account.clone())) {
        return Ok(Vec::new());
    }
    Ok(vec![format!(
        "later runs: pinax config set {key} {account}"
    )])
}

impl Repository {
    fn account_key(&self) -> Result<Key, Failure> {
        let name = self.to_string();
        let owner = name.rsplit_once('/').map_or("", |(owner, _)| owner);
        Ok(format!("accounts.{owner}").parse()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_of_a_repository_is_kept_for_its_owner() -> Result<(), String> {
        let repository: Repository = "ghe.example.com/o/r".parse()?;
        let key = repository.account_key().map_err(|_| "no key")?;

        assert_eq!(key.to_string(), "accounts.ghe.example.com/o");
        Ok(())
    }

    #[test]
    fn only_a_yes_is_a_yes() {
        for answer in ["y\n", "Y", "yes\r\n"] {
            assert!(is_yes(answer), "{answer:?}");
        }
        for answer in ["", "\n", "n", "yess", "j"] {
            assert!(!is_yes(answer), "{answer:?}");
        }
    }
}
