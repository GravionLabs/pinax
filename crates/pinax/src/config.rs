//! The configuration file, read and edited so that every other entry and the
//! comments stay as they are. It holds account names, never a token.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::{fmt, fs, io, process};

use serde::Serialize;
use toml_edit::{Array, Document, DocumentMut, Item, Table, TableLike, value};

const MAX_AGE: &str = "max-age";
const CACHE_SIZE: &str = "cache-size";
const PROJECT_STATUS: &str = "project-status";
const READY_KINDS: &str = "ready-kinds";
const HOLD_LABELS: &str = "hold-labels";
const ACCOUNTS: &str = "accounts";

/// Why the configuration cannot be read or changed.
#[derive(Debug)]
pub enum Error {
    /// Not `max-age`, `cache-size`, `project-status`, `ready-kinds`,
    /// `hold-labels`, `accounts.<host>` or `accounts.<host>/<owner>`.
    UnknownKey(String),
    /// A value the key cannot have.
    InvalidValue { key: String, reason: &'static str },
    /// The file cannot be read, parsed or written.
    File { path: PathBuf, reason: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey(key) => write!(
                f,
                "unknown key {key:?}: use max-age, cache-size, project-status, ready-kinds, \
                 hold-labels, accounts.<host> or accounts.<host>/<owner>"
            ),
            Self::InvalidValue { key, reason } => write!(f, "invalid value for {key}: {reason}"),
            Self::File { path, reason } => {
                write!(f, "configuration {}: {reason}", path.display())
            }
        }
    }
}

impl std::error::Error for Error {}

/// A setting of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// The default of `--max-age`, in seconds.
    MaxAge,
    /// The limit of the `ETag` cache of the `gh` wrapper, in MiB.
    CacheSize,
    /// Whether a refresh reads the Project Status of issues.
    ProjectStatus,
    /// The kinds of issues `ready` lists; every kind when empty.
    ReadyKinds,
    /// The labels that hold an issue back from `ready`.
    HoldLabels,
    /// The `gh` account of a host, or of one owner on it.
    Account { host: String, owner: Option<String> },
}

impl Key {
    /// The name of the entry inside its table.
    fn entry(&self) -> String {
        match self {
            Self::MaxAge => MAX_AGE.to_owned(),
            Self::CacheSize => CACHE_SIZE.to_owned(),
            Self::ProjectStatus => PROJECT_STATUS.to_owned(),
            Self::ReadyKinds => READY_KINDS.to_owned(),
            Self::HoldLabels => HOLD_LABELS.to_owned(),
            Self::Account { host, owner: None } => host.clone(),
            Self::Account {
                host,
                owner: Some(owner),
            } => format!("{host}/{owner}"),
        }
    }
}

impl FromStr for Key {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        match text {
            MAX_AGE => return Ok(Self::MaxAge),
            CACHE_SIZE => return Ok(Self::CacheSize),
            PROJECT_STATUS => return Ok(Self::ProjectStatus),
            READY_KINDS => return Ok(Self::ReadyKinds),
            HOLD_LABELS => return Ok(Self::HoldLabels),
            _ => {}
        }
        let unknown = || Error::UnknownKey(text.to_owned());
        let name = text.strip_prefix("accounts.").ok_or_else(unknown)?;
        let (host, owner) = match name.split_once('/') {
            Some((host, owner)) => (host, Some(owner)),
            None => (name, None),
        };
        let valid = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if !valid(host) || !owner.is_none_or(valid) {
            return Err(unknown());
        }
        Ok(Self::Account {
            host: host.to_owned(),
            owner: owner.map(str::to_owned),
        })
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Account { .. } => write!(f, "{ACCOUNTS}.{}", self.entry()),
            _ => f.write_str(&self.entry()),
        }
    }
}

/// The value of a setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Setting {
    Seconds(u64),
    /// From 1 up.
    Mebibytes(u64),
    Switch(bool),
    Names(Vec<String>),
    Account(String),
}

impl Setting {
    /// The value of `key` as written on a command line.
    ///
    /// # Errors
    ///
    /// The text is no value of this key.
    pub fn parse(key: &Key, text: &str) -> Result<Self, Error> {
        let invalid = |reason| Error::InvalidValue {
            key: key.to_string(),
            reason,
        };
        match key {
            Key::MaxAge => text
                .parse::<i64>()
                .ok()
                .and_then(|seconds| u64::try_from(seconds).ok())
                .map(Self::Seconds)
                .ok_or_else(|| invalid("expected a number of seconds")),
            Key::CacheSize => text
                .parse::<i64>()
                .ok()
                .and_then(mebibytes)
                .ok_or_else(|| invalid("expected a whole number of MiB from 1 up")),
            Key::ProjectStatus => text
                .parse()
                .map(Self::Switch)
                .map_err(|_| invalid("expected true or false")),
            Key::ReadyKinds | Key::HoldLabels => {
                if text.is_empty() {
                    return Ok(Self::Names(Vec::new()));
                }
                let names: Vec<String> =
                    text.split(',').map(|name| name.trim().to_owned()).collect();
                if !names.iter().all(|name| is_name(name)) {
                    return Err(invalid("expected names separated by commas"));
                }
                Ok(Self::Names(names))
            }
            Key::Account { .. } => {
                if text.is_empty() || text.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return Err(invalid("expected the name of a gh account"));
                }
                Ok(Self::Account(text.to_owned()))
            }
        }
    }

    fn item(&self) -> Item {
        match self {
            // `parse` and `read` keep the number within an integer of TOML.
            Self::Seconds(number) | Self::Mebibytes(number) => {
                value(i64::try_from(*number).unwrap_or(i64::MAX))
            }
            Self::Switch(on) => value(*on),
            Self::Names(names) => value(names.iter().map(String::as_str).collect::<Array>()),
            Self::Account(name) => value(name.as_str()),
        }
    }
}

impl fmt::Display for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Seconds(number) | Self::Mebibytes(number) => number.fmt(f),
            Self::Switch(on) => on.fmt(f),
            Self::Names(names) => f.write_str(&names.join(",")),
            Self::Account(name) => f.write_str(name),
        }
    }
}

/// The setting of a number of MiB, which is 1 or more.
fn mebibytes(number: i64) -> Option<Setting> {
    let number = u64::try_from(number).ok().filter(|number| *number > 0)?;
    Some(Setting::Mebibytes(number))
}

/// Whether `name` can be the name of a kind or a label.
fn is_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(char::is_control)
}

/// The configuration file and its text.
#[derive(Debug)]
pub struct Config {
    path: PathBuf,
    text: String,
}

impl Config {
    /// Reads `path`; a file that does not exist is empty.
    ///
    /// # Errors
    ///
    /// The file cannot be read or is no TOML.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(file_error(&path, error.to_string())),
        };
        let config = Self { path, text };
        config.document()?;
        Ok(config)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The value of `key`; host and owner in any case, as a refresh reads them.
    ///
    /// # Errors
    ///
    /// The entry has a value of the wrong kind.
    pub fn get(&self, key: &Key) -> Result<Option<Setting>, Error> {
        let document = self.document()?;
        let Some(table) = self.table(&document, key)? else {
            return Ok(None);
        };
        let wanted = key.entry();
        table
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&wanted))
            .map(|(_, item)| self.read(key, item))
            .transpose()
    }

    /// Every setting of the file that pinax knows: `max-age`, `cache-size`,
    /// `project-status`, `ready-kinds`, `hold-labels`, then the accounts.
    ///
    /// # Errors
    ///
    /// An entry has a value of the wrong kind.
    pub fn list(&self) -> Result<Vec<(Key, Setting)>, Error> {
        let document = self.document()?;
        let mut all = Vec::new();
        for key in [
            Key::MaxAge,
            Key::CacheSize,
            Key::ProjectStatus,
            Key::ReadyKinds,
            Key::HoldLabels,
        ] {
            if let Some(setting) = self.get(&key)? {
                all.push((key, setting));
            }
        }
        let any = Key::Account {
            host: String::new(),
            owner: None,
        };
        for (name, item) in self
            .table(&document, &any)?
            .into_iter()
            .flat_map(TableLike::iter)
        {
            // An entry a refresh can never match is not a setting.
            if let Ok(key) = format!("{ACCOUNTS}.{name}").parse::<Key>() {
                let setting = self.read(&key, item)?;
                all.push((key, setting));
            }
        }
        Ok(all)
    }

    /// Sets `key`, in the text only until [`Config::save`].
    ///
    /// # Errors
    ///
    /// `accounts` is no table, or the entry is a table.
    pub fn set(&mut self, key: &Key, setting: &Setting) -> Result<(), Error> {
        let document = self.document()?;
        let wanted = key.entry();
        let mut spans = Vec::new();
        if let Some(table) = self.table(&document, key)? {
            for (name, item) in table.iter() {
                if name.eq_ignore_ascii_case(&wanted) {
                    spans.push(
                        item.as_value()
                            .and_then(toml_edit::Value::span)
                            .ok_or_else(|| self.error(format!("{key} is a table")))?,
                    );
                }
            }
        }
        if spans.is_empty() {
            return self.insert(key, setting);
        }
        // From the end, so that the earlier spans stay where they are.
        spans.sort_by_key(|span| std::cmp::Reverse(span.start));
        let new = setting.item().to_string();
        for span in spans {
            self.text.replace_range(span, new.trim());
        }
        Ok(())
    }

    /// Removes `key`, in the text only until [`Config::save`]; says whether it
    /// was there.
    ///
    /// # Errors
    ///
    /// `accounts` is no table, or the entry is a table.
    pub fn unset(&mut self, key: &Key) -> Result<bool, Error> {
        let wanted = key.entry();
        let mut removed = false;
        loop {
            let document = self.document()?;
            let Some(table) = self.table(&document, key)? else {
                return Ok(removed);
            };
            let Some(name) = table
                .iter()
                .map(|(name, _)| name)
                .find(|name| name.eq_ignore_ascii_case(&wanted))
                .map(str::to_owned)
            else {
                return Ok(removed);
            };
            let inline = matches!(key, Key::Account { .. })
                && document
                    .get(ACCOUNTS)
                    .is_some_and(|item| item.as_inline_table().is_some());
            if inline {
                let mut document = self.document_mut()?;
                if let Some(table) = document.get_mut(ACCOUNTS).and_then(Item::as_table_like_mut) {
                    table.remove(&name);
                }
                self.text = document.to_string();
            } else {
                // Only the line of the entry goes: the comments around it stay.
                let (start, end) = table
                    .get_key_value(&name)
                    .and_then(|(entry, item)| {
                        Some((entry.span()?.start, item.as_value()?.span()?.end))
                    })
                    .ok_or_else(|| self.error(format!("{key} is a table")))?;
                let start = self.text[..start].rfind('\n').map_or(0, |at| at + 1);
                let end = self.text[end..]
                    .find('\n')
                    .map_or(self.text.len(), |at| end + at + 1);
                self.text.replace_range(start..end, "");
            }
            removed = true;
        }
    }

    /// Writes the file, creating it when missing. A link stays a link, and a
    /// failure leaves the old file.
    ///
    /// # Errors
    ///
    /// The file cannot be written.
    pub fn save(&self) -> Result<(), Error> {
        let write = || -> io::Result<()> {
            let target = fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
            if let Some(directory) = target.parent() {
                fs::create_dir_all(directory)?;
            }
            let new = target.with_extension(format!("toml.{}.new", process::id()));
            let written = fs::write(&new, &self.text).and_then(|()| {
                if let Ok(old) = fs::metadata(&target) {
                    fs::set_permissions(&new, old.permissions())?;
                }
                fs::rename(&new, &target)
            });
            if written.is_err() {
                let _ = fs::remove_file(&new);
            }
            written
        };
        write().map_err(|error| self.error(error.to_string()))
    }

    fn insert(&mut self, key: &Key, setting: &Setting) -> Result<(), Error> {
        let mut document = self.document_mut()?;
        // Comments alone belong to no entry; a new one goes after them.
        let only_comments = document.as_table().is_empty();
        if only_comments {
            document = DocumentMut::new();
        }
        match key {
            Key::MaxAge
            | Key::CacheSize
            | Key::ProjectStatus
            | Key::ReadyKinds
            | Key::HoldLabels => {
                document.insert(&key.entry(), setting.item());
            }
            Key::Account { .. } => {
                document
                    .entry(ACCOUNTS)
                    .or_insert_with(|| Item::Table(Table::new()))
                    .as_table_like_mut()
                    .ok_or_else(|| self.error("accounts is not a table".to_owned()))?
                    .insert(&key.entry(), setting.item());
            }
        }
        if only_comments {
            if !self.text.is_empty() && !self.text.ends_with('\n') {
                self.text.push('\n');
            }
            self.text.push_str(&document.to_string());
        } else {
            self.text = document.to_string();
        }
        Ok(())
    }

    /// The table that holds `key`, when the file has it.
    fn table<'a>(
        &self,
        document: &'a Document<String>,
        key: &Key,
    ) -> Result<Option<&'a dyn TableLike>, Error> {
        match key {
            Key::MaxAge
            | Key::CacheSize
            | Key::ProjectStatus
            | Key::ReadyKinds
            | Key::HoldLabels => Ok(Some(document.as_table())),
            Key::Account { .. } => document
                .get(ACCOUNTS)
                .map(|item| {
                    item.as_table_like()
                        .ok_or_else(|| self.error("accounts is not a table".to_owned()))
                })
                .transpose(),
        }
    }

    fn read(&self, key: &Key, item: &Item) -> Result<Setting, Error> {
        match key {
            Key::MaxAge => item
                .as_integer()
                .and_then(|seconds| u64::try_from(seconds).ok())
                .map(Setting::Seconds)
                .ok_or_else(|| self.error("max-age is not a number of seconds".to_owned())),
            Key::CacheSize => item.as_integer().and_then(mebibytes).ok_or_else(|| {
                self.error("cache-size is not a whole number of MiB from 1 up".to_owned())
            }),
            Key::ProjectStatus => item
                .as_bool()
                .map(Setting::Switch)
                .ok_or_else(|| self.error("project-status is not true or false".to_owned())),
            Key::ReadyKinds | Key::HoldLabels => item
                .as_array()
                .and_then(|names| {
                    names
                        .iter()
                        .map(|name| name.as_str().filter(|name| is_name(name)))
                        .map(|name| name.map(str::to_owned))
                        .collect()
                })
                .map(Setting::Names)
                .ok_or_else(|| self.error(format!("{key} is not a list of names"))),
            Key::Account { .. } => item
                .as_str()
                .filter(|name| !name.is_empty())
                .map(|name| Setting::Account(name.to_owned()))
                .ok_or_else(|| self.error(format!("the account of {key} is not a name"))),
        }
    }

    fn document(&self) -> Result<Document<String>, Error> {
        Document::parse(self.text.clone()).map_err(|error| self.error(error.to_string()))
    }

    fn document_mut(&self) -> Result<DocumentMut, Error> {
        self.text
            .parse()
            .map_err(|error: toml_edit::TomlError| self.error(error.to_string()))
    }

    fn error(&self, reason: String) -> Error {
        file_error(&self.path, reason)
    }
}

fn file_error(path: &Path, reason: String) -> Error {
    Error::File {
        path: path.to_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Result = std::result::Result<(), Error>;

    fn config(text: &str) -> Config {
        Config {
            path: PathBuf::from("config.toml"),
            text: text.to_owned(),
        }
    }

    fn set(config: &mut Config, key: &str, text: &str) -> Result {
        let key = key.parse()?;
        let setting = Setting::parse(&key, text)?;
        config.set(&key, &setting)
    }

    const FILE: &str = "# mine

# seconds
max-age = 5 # short
other = true

[accounts] # by owner
# work
\"github.com/Work\" = \"worker\" # keep
\"ghe.example.com\" = \"jdoe\"
";

    #[test]
    fn set_changes_only_the_value_and_appends_a_new_entry() -> Result {
        let mut file = config(FILE);

        set(&mut file, "accounts.github.com/work", "boss")?;
        set(&mut file, "max-age", "60")?;
        set(&mut file, "accounts.github.com", "me")?;

        assert_eq!(
            file.text,
            FILE.replace("\"worker\"", "\"boss\"")
                .replace("max-age = 5", "max-age = 60")
                + "\"github.com\" = \"me\"\n"
        );
        Ok(())
    }

    #[test]
    fn unset_removes_only_the_line_of_the_entry() -> Result {
        let mut file = config(FILE);

        assert!(file.unset(&Key::MaxAge)?);
        assert!(file.unset(&"accounts.github.com/work".parse()?)?);
        assert!(!file.unset(&"accounts.github.com".parse()?)?);

        assert_eq!(
            file.text,
            FILE.replace("max-age = 5 # short\n", "")
                .replace("\"github.com/Work\" = \"worker\" # keep\n", "")
        );
        Ok(())
    }

    #[test]
    fn a_list_over_several_lines_is_replaced_and_removed_as_a_whole() -> Result {
        let list = "[\n  \"wip\",\n  \"blocked:*\",\n]";
        let text = format!("# mine\nhold-labels = {list} # held\nmax-age = 5\n");
        let mut file = config(&text);
        assert_eq!(
            file.get(&Key::HoldLabels)?,
            Some(Setting::Names(vec![
                "wip".to_owned(),
                "blocked:*".to_owned()
            ]))
        );

        set(&mut file, "hold-labels", "a, b c")?;
        assert_eq!(file.text, text.replace(list, "[\"a\", \"b c\"]"));

        let mut file = config(&text);
        assert!(file.unset(&Key::HoldLabels)?);
        assert_eq!(file.text, "# mine\nmax-age = 5\n");
        Ok(())
    }

    #[test]
    fn an_inline_table_keeps_its_other_entries() -> Result {
        let mut file = config("accounts = { \"a.example\" = \"x\", \"b.example\" = \"y\" }\n");

        assert!(file.unset(&"accounts.a.example".parse()?)?);

        assert_eq!(
            file.list()?,
            [(
                "accounts.b.example".parse()?,
                Setting::Account("y".to_owned())
            )]
        );
        Ok(())
    }

    #[test]
    fn a_new_entry_goes_after_comments_that_stand_alone() -> Result {
        let mut file = config("# nothing yet");

        set(&mut file, "accounts.github.com", "me")?;

        assert_eq!(
            file.text,
            "# nothing yet\n[accounts]\n\"github.com\" = \"me\"\n"
        );
        Ok(())
    }

    #[test]
    fn unknown_keys_and_invalid_values_are_refused() {
        for key in [
            "",
            "maxage",
            "accounts",
            "accounts.",
            "accounts./o",
            "accounts.h/",
            "accounts.h/o/r",
        ] {
            assert!(key.parse::<Key>().is_err(), "{key}");
        }
        for text in ["", "1", "yes", "True"] {
            assert!(Setting::parse(&Key::ProjectStatus, text).is_err(), "{text}");
        }
        for text in [",", "bug,", "bug,,task", " ", "a\nb"] {
            assert!(Setting::parse(&Key::ReadyKinds, text).is_err(), "{text:?}");
        }
        for text in ["", "-1", "1.5", "soon", "9223372036854775808"] {
            assert!(Setting::parse(&Key::MaxAge, text).is_err(), "{text}");
        }
        assert!(
            Setting::parse(
                &Key::Account {
                    host: "github.com".to_owned(),
                    owner: None
                },
                "two words"
            )
            .is_err()
        );
    }

    #[test]
    fn cache_size_is_a_whole_number_of_mib_from_1_up() -> Result {
        let mut file = config("max-age = 5\n");
        for text in ["", "0", "-1", "1.5", "64MiB", "9223372036854775808"] {
            assert!(set(&mut file, "cache-size", text).is_err(), "{text}");
        }
        set(&mut file, "cache-size", "1")?;
        assert_eq!(
            file.list()?,
            [
                (Key::MaxAge, Setting::Seconds(5)),
                (Key::CacheSize, Setting::Mebibytes(1))
            ]
        );
        assert!(file.unset(&Key::CacheSize)?);
        assert_eq!(file.text, "max-age = 5\n");
        for value in ["0", "-1", "1.5", "\"1\""] {
            let file = config(&format!("cache-size = {value}"));
            assert!(file.get(&Key::CacheSize).is_err(), "{value}");
        }
        Ok(())
    }

    #[test]
    fn a_value_of_the_wrong_kind_in_the_file_is_an_error() {
        assert!(config("max-age = \"5\"").get(&Key::MaxAge).is_err());
        assert!(config("max-age = -5").get(&Key::MaxAge).is_err());
        assert!(
            config("project-status = \"false\"")
                .get(&Key::ProjectStatus)
                .is_err()
        );
        for value in ["1", "\"bug\"", "[1]", "[\"bug\", 1]", "[\"\"]", "{}"] {
            assert!(
                config(&format!("ready-kinds = {value}"))
                    .get(&Key::ReadyKinds)
                    .is_err(),
                "{value}"
            );
        }
        assert!(config("accounts = 1").list().is_err());
    }
}
