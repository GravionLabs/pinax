//! The record of the last failed refresh of a copy, for `status`.
//!
//! It is the file `last-failure.json` next to the database, not a column of it:
//! a new schema version would lock out programs that embed an older pinax. It is
//! written outside the transaction of a refresh, and a successful one removes
//! it.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::account::Token;
use super::rfc3339;
use crate::store::create_private;

const FILE: &str = "last-failure.json";
/// The longest reason that is kept, in characters.
const LONGEST: usize = 500;

/// Later versions read it: a field may be added, none renamed.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Failure {
    /// As RFC 3339.
    pub(crate) time: String,
    /// Without the token and without URL parameters.
    pub(crate) reason: String,
}

fn path(store: &Path) -> PathBuf {
    store.with_file_name(FILE)
}

/// The record beside the database `store`; `None` without one and for one that
/// cannot be read, which must not fail `status`.
pub(crate) fn read(store: &Path) -> Option<Failure> {
    serde_json::from_slice(&fs::read(path(store)).ok()?).ok()
}

/// Replaces the record, in one step and for the owner only. Creates no
/// directory.
pub(super) fn write(
    store: &Path,
    now: SystemTime,
    error: &super::Error,
    token: &Token,
) -> io::Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let failure = Failure {
        time: rfc3339(now),
        reason: reason(&error.to_string(), token),
    };
    let text = serde_json::to_vec(&failure)?;
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let new = store.with_file_name(format!("{FILE}.{}.{count}", std::process::id()));
    let written = create_private(&new)
        .and_then(|mut file| {
            // Maybe left by a process that was killed.
            file.set_len(0)?;
            file.write_all(&text)
        })
        .and_then(|()| fs::rename(&new, path(store)));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

/// Removes the record, if there is one.
pub(super) fn remove(store: &Path) {
    // One that stays has its time, which is before the last refresh.
    let _ = fs::remove_file(path(store));
}

/// `message` as one line of at most [`LONGEST`] characters, without the token
/// and without the parameters and credentials of its URLs.
fn reason(message: &str, token: &Token) -> String {
    let message = match token.secret() {
        "" => message.to_owned(),
        secret => message.replace(secret, "<token>"),
    };
    let words: Vec<String> = message
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .map(without_parameters)
        .collect();
    words.join(" ").chars().take(LONGEST).collect()
}

/// A word that is a URL or a path without its query, fragment and user.
fn without_parameters(word: &str) -> String {
    if !word.contains("://") && !word.contains('/') {
        return word.to_owned();
    }
    let end = word.find(['?', '#']).unwrap_or(word.len());
    let mut url = word[..end].to_owned();
    if let Some(scheme) = url.find("://") {
        let host = scheme + 3;
        let path = url[host..]
            .find('/')
            .map_or(url.len(), |found| host + found);
        if let Some(at) = url[host..path].rfind('@') {
            url.replace_range(host..=host + at, "");
        }
    }
    // The colon of `<url>: <reason>` stays.
    if end < word.len() && word.ends_with(':') {
        url.push(':');
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_has_no_token_parameter_or_user_and_one_short_line() {
        let token = Token::new("s3cret");
        for (message, expected) in [
            (
                "https://api.github.com/repos/o/r/issues?since=2026&per_page=100: refused",
                "https://api.github.com/repos/o/r/issues: refused",
            ),
            (
                "see (http://jdoe:pw@proxy:8080/a#part) and /repos/o/r?page=2",
                "see (http://proxy:8080/a and /repos/o/r",
            ),
            (
                "bad token s3cret\r\nfor\tyou?",
                "bad token <token> for you?",
            ),
        ] {
            assert_eq!(reason(message, &token), expected);
        }
        assert_eq!(reason(&"ä".repeat(600), &token), "ä".repeat(LONGEST));
        assert_eq!(reason("as it is", &Token::new("")), "as it is");
    }
}
