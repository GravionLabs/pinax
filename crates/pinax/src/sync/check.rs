//! The record of the last check for removed issues, pull requests and
//! comments of a copy.
//!
//! It is the file `last-check` next to the database, not a column of it, for
//! the reason of `failure`: a new schema version would lock out programs that
//! embed an older pinax. It holds the time as RFC 3339.

use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{fs, io};

use super::rfc3339;
use crate::store::replace_private;

const FILE: &str = "last-check";

fn path(store: &Path) -> PathBuf {
    store.with_file_name(FILE)
}

/// The time of the last check of the database `store`; `None` without a record
/// and for one that cannot be read, which makes a check due.
pub(super) fn read(store: &Path) -> Option<String> {
    let text = fs::read_to_string(path(store)).ok()?;
    Some(text.trim().to_owned())
}

/// Replaces the record.
pub(super) fn write(store: &Path, now: SystemTime) -> io::Result<()> {
    replace_private(&path(store), rfc3339(now).as_bytes())
}
