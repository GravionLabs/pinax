//! The wait GitHub asked for after a rate-limit answer, per host and token.
//!
//! The record is the directory `rate-limit/<host>/<SHA-256 of the token>` below
//! the state directory, with one empty file per refused refresh, named after the
//! Unix time the wait ends. Creating a file is atomic, the latest time of all
//! files counts, and removing the passed ones cannot take away a later one that
//! another process just recorded.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::account::{self, Environment, Token};
use crate::store::create_private;
use crate::wrapper::sha256;

/// The longest wait, in seconds from the answer. A record further ahead comes
/// from a wrong clock and counts as none.
const LONGEST: u64 = 3600;
/// The wait after a rate-limit answer that names no time, in seconds.
const UNNAMED: u64 = 60;

/// The time a rate-limit answer names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wait {
    /// `retry-after`, in seconds.
    After(u64),
    /// `x-ratelimit-reset` of a spent quota, as Unix time.
    At(u64),
    Unnamed,
}

impl Wait {
    /// What the headers of a refused request name; `retry-after` counts first.
    pub(super) fn named(
        retry_after: Option<&str>,
        remaining: Option<&str>,
        reset: Option<&str>,
    ) -> Self {
        let number = |value: Option<&str>| value.and_then(|value| value.trim().parse().ok());
        if let Some(seconds) = number(retry_after) {
            return Self::After(seconds);
        }
        match number(reset) {
            Some(time) if remaining == Some("0") => Self::At(time),
            _ => Self::Unnamed,
        }
    }

    /// The Unix time the wait of an answer received at `now` ends.
    pub(super) fn end(self, now: SystemTime) -> u64 {
        let now = seconds_up(now);
        let end = match self {
            Self::After(seconds) => now.saturating_add(seconds),
            Self::At(time) => time,
            Self::Unnamed => now.saturating_add(UNNAMED),
        };
        end.min(now.saturating_add(LONGEST))
    }
}

/// The Unix time of `now`, rounded up, so that no wait ends early.
fn seconds_up(now: SystemTime) -> u64 {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_secs() + u64::from(since.subsec_nanos() > 0)
}

fn host_directory(root: &Path, host: &str) -> PathBuf {
    root.join("rate-limit").join(host)
}

/// Where the waits of one token on one host are.
#[derive(Debug)]
pub(super) struct Record(PathBuf);

impl Record {
    /// The token itself is not stored, only its hash.
    pub(super) fn new(root: &Path, host: &str, token: &Token) -> Self {
        Self(host_directory(root, host).join(sha256(token.secret().as_bytes())))
    }

    /// The recorded times; none for a record that cannot be read.
    fn times(&self) -> impl Iterator<Item = (u64, PathBuf)> {
        fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let time = entry.file_name().to_str()?.parse().ok()?;
                Some((time, entry.path()))
            })
    }

    /// The time before which no request may be sent; `None` without a wait.
    pub(super) fn until(&self, now: SystemTime) -> Option<u64> {
        let latest = seconds_up(now).saturating_add(LONGEST);
        let since = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        self.times()
            .map(|(time, _)| time)
            .filter(|&time| time > since && time <= latest)
            .max()
    }

    /// Records a wait that ends at the Unix time `until`, for the user alone.
    pub(super) fn add(&self, until: u64) -> io::Result<()> {
        let mut directory = fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            directory.mode(0o700);
        }
        directory.create(&self.0)?;
        create_private(&self.0.join(until.to_string())).map(drop)
    }

    /// Removes the waits that have passed at `now`. One that cannot be removed
    /// stays and is passed all the same.
    pub(super) fn remove_passed(&self, now: SystemTime) {
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        for (_, path) in self.times().filter(|&(time, _)| time <= now) {
            let _ = fs::remove_file(path);
        }
    }
}

/// The wait for the token a refresh of a repository of `owner` on `host` would
/// use. Without a record of the host no token is asked for.
pub(crate) fn waiting(
    root: &Path,
    (host, owner): (&str, &str),
    environment: &dyn Environment,
    account: Option<&str>,
) -> Option<u64> {
    if !host_directory(root, host).is_dir() {
        return None;
    }
    let token = account::token(environment, account, host, owner).ok()?;
    Record::new(root, host, &token).until(environment.now())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn retry_after_counts_before_the_reset_and_a_wait_is_at_most_an_hour() {
        let named = Wait::named(Some("5"), Some("0"), Some("2000"));
        assert_eq!(named.end(at(1000)), 1005);
        assert_eq!(
            Wait::named(None, Some("0"), Some("2000")).end(at(1000)),
            2000
        );
        assert_eq!(
            Wait::named(None, Some("7"), Some("2000")).end(at(1000)),
            1060
        );
        assert_eq!(Wait::named(None, None, None).end(at(1000)), 1060);
        assert_eq!(Wait::After(u64::MAX).end(at(1000)), 4600);
        assert_eq!(Wait::At(u64::MAX).end(at(1000)), 4600);
        // A part of a second is a whole one.
        assert_eq!(
            Wait::After(5).end(at(1000) + Duration::from_millis(1)),
            1006
        );
    }

    #[test]
    fn removing_the_passed_waits_keeps_a_later_one() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("pinax-limit-test-{}", std::process::id()));
        let record = Record::new(&root, "github.com", &Token::new("t"));
        record.add(1000)?;
        // As another process records it meanwhile.
        record.add(1500)?;

        record.remove_passed(at(1000));

        let left: Vec<_> = record.times().map(|(time, _)| time).collect();
        fs::remove_dir_all(root)?;
        assert_eq!(left, [1500]);
        Ok(())
    }
}
