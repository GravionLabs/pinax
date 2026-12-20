//! `pinax config`: the settings of the configuration file.

use clap::Subcommand;
use pinax::config::{Config, Key, Setting};
use pinax::sync::Environment as _;
use serde::Serialize;

use crate::mirror::{Failure, Process, render};

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Every setting of the file
    List {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// The value of one key
    Get {
        key: String,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Set one key: `max-age`, `accounts.<host>` or `accounts.<host>/<owner>`
    Set {
        key: String,
        value: String,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Remove one key
    Unset {
        key: String,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Where the file is
    Path {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
}

/// What `config --json` prints.
#[derive(Serialize)]
struct Answer {
    path: String,
    /// `None` for `path`.
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<Vec<Entry>>,
}

#[derive(Serialize)]
struct Entry {
    key: String,
    /// `None` after `unset`.
    value: Option<Setting>,
}

impl From<pinax::config::Error> for Failure {
    fn from(error: pinax::config::Error) -> Self {
        Self::Error(error.to_string())
    }
}

fn load() -> Result<Config, Failure> {
    let path = Process
        .config_file()
        .ok_or_else(|| Failure::Error("no directory for the configuration file".to_owned()))?;
    Ok(Config::load(path)?)
}

/// `max-age` of the file.
pub(crate) fn max_age() -> Result<Option<u64>, Failure> {
    let Some(path) = Process.config_file() else {
        return Ok(None);
    };
    Ok(match Config::load(path)?.get(&Key::MaxAge)? {
        Some(Setting::Seconds(seconds)) => Some(seconds),
        _ => None,
    })
}

/// An account `gh` does not know is not written. The token is dropped at once.
fn check_account(key: &Key, setting: &Setting) -> Result<(), Failure> {
    let (Key::Account { host, .. }, Setting::Account(name)) = (key, setting) else {
        return Ok(());
    };
    Process
        .gh_token(host, Some(name))
        .map(drop)
        .map_err(|reason| {
            let error = pinax::sync::Error::Account {
                host: host.clone(),
                name: name.clone(),
                reason,
            };
            Failure::Error(error.to_string())
        })
}

pub(crate) fn run(action: Action) -> Result<String, Failure> {
    // `get` prints the value alone, for scripts.
    let bare = matches!(action, Action::Get { .. });
    let (json, path_only, settings) = match action {
        Action::List { json } => {
            let entries = load()?
                .list()?
                .into_iter()
                .map(|(key, value)| Entry {
                    key: key.to_string(),
                    value: Some(value),
                })
                .collect();
            (json, false, entries)
        }
        Action::Get { key, json } => {
            let key: Key = key.parse()?;
            let value = load()?
                .get(&key)?
                .ok_or_else(|| Failure::Error(format!("{key} is not set")))?;
            let entry = Entry {
                key: key.to_string(),
                value: Some(value),
            };
            (json, false, vec![entry])
        }
        Action::Set { key, value, json } => {
            let key: Key = key.parse()?;
            let value = Setting::parse(&key, &value)?;
            check_account(&key, &value)?;
            let mut config = load()?;
            config.set(&key, &value)?;
            config.save()?;
            let entry = Entry {
                key: key.to_string(),
                value: Some(value),
            };
            (json, false, vec![entry])
        }
        Action::Unset { key, json } => {
            let key: Key = key.parse()?;
            let mut config = load()?;
            if config.unset(&key)? {
                config.save()?;
            }
            let entry = Entry {
                key: key.to_string(),
                value: None,
            };
            (json, false, vec![entry])
        }
        Action::Path { json } => (json, true, Vec::new()),
    };
    let answer = Answer {
        path: load_path()?,
        settings: (!path_only).then_some(settings),
    };
    render(json, &answer, || match &answer.settings {
        None => format!("{}\n", answer.path),
        Some(entries) => entries
            .iter()
            .filter_map(|entry| Some((&entry.key, entry.value.as_ref()?)))
            .map(|(key, value)| {
                if bare {
                    format!("{value}\n")
                } else {
                    format!("{key} = {value}\n")
                }
            })
            .collect(),
    })
}

/// The path, also of a file that cannot be parsed.
fn load_path() -> Result<String, Failure> {
    Process
        .config_file()
        .map(|path| path.display().to_string())
        .ok_or_else(|| Failure::Error("no directory for the configuration file".to_owned()))
}
