//! `pinax init`: the first sync of a repository, then the gh wrapper and the
//! MCP server. Both change files outside pinax, so each needs a yes: on a
//! terminal, or with its flag. Running it again changes nothing that is there.

use std::fmt;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use pinax::config::{Config, Key, Setting};
use pinax::sync::Environment as _;
use pinax::{RefreshOptions, wrapper};
use serde::Serialize;

use crate::mirror::{Failure, Process, Refreshed, Repository, line, open, refresh};

const OPENCODE: &str = "opencode";

pub(crate) struct Options {
    pub repository: Repository,
    pub account: Option<String>,
    pub wrapper: bool,
    pub mcp: bool,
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
        mcp: register_mcp(repository, options.mcp, ask),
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
}

/// The command of the server, as the harness starts it. It finds the repository
/// in the directory it is started in; another one has to be named.
fn server_command(repository: &Repository) -> Vec<String> {
    let mut command = vec!["pinax".to_owned(), "mcp".to_owned()];
    let here = Repository::of_origin().ok();
    if !here.is_some_and(|here| {
        here.to_string()
            .eq_ignore_ascii_case(&repository.to_string())
    }) {
        command.extend(["--repo".to_owned(), repository.to_string()]);
    }
    command
}

/// What to add by hand for `harness`.
fn lines_for(harness: &str, server: &[String]) -> String {
    if harness == OPENCODE {
        format!(
            "# in opencode.json\n\"mcp\": {{\n  \"pinax\": {{ \"type\": \"local\", \"command\": {}, \"enabled\": true }}\n}}",
            serde_json::Value::from(server.to_vec())
        )
    } else {
        format!("{harness} mcp add pinax -- {}", server.join(" "))
    }
}

/// Runs a harness without its streams; the error says what it printed.
fn call(program: &PathBuf, args: &[&str]) -> Result<(), String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run {}: {error}", program.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(format!("{}: {}", output.status, said.trim()))
}

fn register_mcp(repository: &Repository, yes: bool, ask: bool) -> Vec<Registration> {
    let server = server_command(repository);
    let found: Vec<(&str, PathBuf)> = ["claude", "codex", OPENCODE]
        .into_iter()
        .filter_map(|harness| Some((harness, on_path(harness)?)))
        .collect();
    if found.is_empty() {
        // Nothing to call: show the way for each.
        return ["claude", "codex", OPENCODE]
            .into_iter()
            .map(|harness| Registration {
                harness,
                step: Step::manual(vec![lines_for(harness, &server)]),
            })
            .collect();
    }
    // A harness is run only with a yes or a terminal to ask on.
    let present: Vec<bool> = found
        .iter()
        .map(|(harness, program)| {
            (yes || ask) && *harness != OPENCODE && call(program, &["mcp", "get", "pinax"]).is_ok()
        })
        .collect();
    let open_ones = found
        .iter()
        .zip(&present)
        .any(|((harness, _), present)| *harness != OPENCODE && !present);
    let install = open_ones && (yes || ask && confirm("Register the MCP server?"));
    found
        .iter()
        .zip(present)
        .map(|((harness, program), present)| {
            let harness = *harness;
            let commands = vec![lines_for(harness, &server)];
            let step = if present {
                Step::new(State::Present)
            } else if !install || harness == OPENCODE {
                Step::manual(commands)
            } else {
                let mut args = vec!["mcp", "add", "pinax", "--"];
                args.extend(server.iter().map(String::as_str));
                match call(program, &args) {
                    Ok(()) => Step::new(State::Installed),
                    Err(reason) => Step {
                        message: Some(reason),
                        commands,
                        ..Step::new(State::Failed)
                    },
                }
            };
            Registration { harness, step }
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
