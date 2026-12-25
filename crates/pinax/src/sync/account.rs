//! Which token a refresh uses, and which hosts it may go to.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use std::{fmt, fs, io};

use super::{Error, Result};

const GITHUB: &str = "github.com";

/// Variables `gh` would answer from instead of the account it is asked for.
const TOKEN_VARIABLES: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// What the logs call a token of `gh` itself.
pub(crate) const LOGIN: &str = "login";

/// What the logs call the token a variable names; never the token.
pub(crate) fn variable_kind(token: &str) -> &'static str {
    // The prefix of the installation token of a GitHub App.
    if token.starts_with("ghs_") {
        "app"
    } else {
        "login-env"
    }
}

/// An access token. It is never printed or stored.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    pub(super) fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// The API endpoints of a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Api {
    /// The REST base URL, without a trailing slash.
    pub rest: String,
    /// The GraphQL URL.
    pub graphql: String,
}

impl Api {
    /// github.com, or a GitHub Enterprise Server host.
    #[must_use]
    pub fn for_host(host: &str) -> Self {
        if host == GITHUB {
            Self {
                rest: "https://api.github.com".to_owned(),
                graphql: "https://api.github.com/graphql".to_owned(),
            }
        } else {
            Self {
                rest: format!("https://{host}/api/v3"),
                graphql: format!("https://{host}/api/graphql"),
            }
        }
    }
}

/// What a refresh takes from the machine it runs on. [`System`] is the real one.
pub trait Environment {
    /// An environment variable.
    fn var(&self, name: &str) -> Option<String>;

    /// The token `gh` holds for `host`: of the account `user`, else of the
    /// active account.
    ///
    /// # Errors
    ///
    /// Says why `gh` has no such token.
    fn gh_token(&self, host: &str, user: Option<&str>) -> std::result::Result<Token, String>;

    /// The configuration file; it does not have to exist.
    fn config_file(&self) -> Option<PathBuf>;

    /// Where the token of `host` is sent.
    fn api(&self, host: &str) -> Api {
        Api::for_host(host)
    }

    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    /// How long a refresh waits for another one of the same store before it
    /// asks GitHub all the same.
    fn refresh_wait(&self) -> Duration {
        Duration::from_mins(1)
    }
}

/// The environment of this process.
#[derive(Debug, Clone, Copy, Default)]
pub struct System;

impl Environment for System {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn gh_token(&self, host: &str, user: Option<&str>) -> std::result::Result<Token, String> {
        gh_token_of(Command::new("gh"), host, user)
    }

    fn config_file(&self) -> Option<PathBuf> {
        config_directory().map(|directory| directory.join("pinax").join("config.toml"))
    }
}

/// The token `command`, a `gh`, prints for `host` and `user`.
pub(crate) fn gh_token_of(
    command: Command,
    host: &str,
    user: Option<&str>,
) -> std::result::Result<Token, String> {
    let output = gh_command(command, host, user)
        .output()
        .map_err(|error| format!("cannot run gh: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if token.is_empty() {
        return Err("gh printed no token".to_owned());
    }
    Ok(Token(token))
}

fn gh_command(mut command: Command, host: &str, user: Option<&str>) -> Command {
    command.args(["auth", "token", "--hostname", host]);
    if let Some(user) = user {
        command.args(["--user", user]);
    }
    for variable in TOKEN_VARIABLES {
        command.env_remove(variable);
    }
    command
}

#[cfg(not(windows))]
fn config_directory() -> Option<PathBuf> {
    // The XDG specification ignores an empty or relative value.
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
        .filter(|path| path.is_absolute())
}

#[cfg(windows)]
fn config_directory() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// The token for `owner` on `host`, both in lower case, and what the logs call
/// it. In this order: the account the caller names, the token variable of the
/// host, the account of the configuration file, the active `gh` account of the
/// host.
pub(super) fn token(
    environment: &dyn Environment,
    account: Option<&str>,
    host: &str,
    owner: &str,
) -> Result<(Token, &'static str)> {
    // A named account that is unknown is an error, never another account.
    let of_account = |name: String| {
        environment
            .gh_token(host, Some(&name))
            .map(|token| (token, LOGIN))
            .map_err(|reason| Error::Account {
                host: host.to_owned(),
                name,
                reason,
            })
    };
    if let Some(name) = account {
        return of_account(name.to_owned());
    }
    let variables: &[&str] = if host == GITHUB {
        &["GH_TOKEN", "GITHUB_TOKEN"]
    } else {
        &["GH_ENTERPRISE_TOKEN"]
    };
    let from_variable = variables
        .iter()
        .filter_map(|name| environment.var(name))
        .find(|value| !value.is_empty());
    if let Some(value) = from_variable {
        let kind = variable_kind(&value);
        return Ok((Token(value), kind));
    }
    if let Some(file) = environment.config_file()
        && let Some(name) = configured_account(&file, host, owner)?
    {
        return of_account(name);
    }
    environment
        .gh_token(host, None)
        .map(|token| (token, LOGIN))
        .map_err(|reason| Error::NoToken {
            host: host.to_owned(),
            reason,
        })
}

/// The account of `[accounts]` for `<host>/<owner>`, else for `<host>`.
fn configured_account(file: &Path, host: &str, owner: &str) -> Result<Option<String>> {
    let invalid = |reason: String| Error::Config {
        path: file.to_owned(),
        reason,
    };
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(invalid(error.to_string())),
    };
    let config: toml::Table = toml::from_str(&text).map_err(|error| invalid(error.to_string()))?;
    let Some(accounts) = config.get("accounts") else {
        return Ok(None);
    };
    let accounts = accounts
        .as_table()
        .ok_or_else(|| invalid("accounts is not a table".to_owned()))?;
    for wanted in [format!("{host}/{owner}"), host.to_owned()] {
        let found = accounts
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&wanted));
        if let Some((key, value)) = found {
            return value
                .as_str()
                .filter(|name| !name.is_empty())
                .map(|name| Some(name.to_owned()))
                .ok_or_else(|| invalid(format!("the account of {key:?} is not a name")));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn gh_is_asked_for_the_named_account_without_the_token_variables() {
        let command = gh_command(Command::new("gh"), "github.com", Some("jdoe"));

        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "auth",
                "token",
                "--hostname",
                "github.com",
                "--user",
                "jdoe"
            ]
        );
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name)
            .collect();
        for variable in TOKEN_VARIABLES {
            assert!(removed.contains(&OsStr::new(variable)), "{variable}");
        }
    }

    #[test]
    fn a_token_is_not_printed() {
        assert_eq!(format!("{:?}", Token::new("secret")), "Token(<redacted>)");
    }

    #[test]
    fn each_host_has_its_own_endpoints() {
        assert_eq!(
            Api::for_host("github.com").graphql,
            "https://api.github.com/graphql"
        );
        assert_eq!(
            Api::for_host("ghe.example.com").rest,
            "https://ghe.example.com/api/v3"
        );
    }
}
