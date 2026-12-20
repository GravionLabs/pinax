//! A local, one-way read mirror of the issues of a GitHub repository.
//!
//! See `docs/adr/0001-pinax-is-a-one-way-read-mirror-of-github-issues.md`.

pub mod store;
pub mod sync;

pub use store::{Error, Issue, IssueRef, Mirror, Result, State, SyncState};
pub use sync::{Cost, Outcome, Refresh, RefreshOptions};
