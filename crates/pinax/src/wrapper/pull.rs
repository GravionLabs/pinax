//! `gh pr view [<n>|<branch>] --json <fields>` read live from the REST API through the
//! `ETag` cache, for fields the mirror does not hold: a push does not go
//! through the wrapper, so the head commit of a copy may be an old one. GitHub
//! confirms every answer, and an unchanged pull request costs no quota. For a
//! branch the copy, refreshed by `max-age`, gives the number.
//!
//! As in the mirror, only output that is exactly that of `gh` is printed.
//! Anything else gives no answer, and the caller runs the real `gh`.

use std::collections::BTreeMap;
use std::ffi::OsString;

use serde_json::Value;

use super::mirror::{self, Selector, Target, null, parse_pull, string};
use super::{Gh, cache, stale};
use crate::sync::Environment;

/// The fields of `gh pr view --json` the REST answer has as `gh` prints them.
/// `mergeable` and `mergeStateStatus` are left out: GitHub computes them later,
/// and a merge is decided with them.
pub(super) const FIELDS: [&str; 15] = [
    "number",
    "title",
    "state",
    "isDraft",
    "headRefName",
    "headRefOid",
    "baseRefName",
    "url",
    "body",
    "createdAt",
    "updatedAt",
    "closedAt",
    "mergedAt",
    "mergeCommit",
    "id",
];

/// What the call prints, from a revalidated or a new REST answer.
pub(super) fn answer(
    gh: &Gh,
    args: &[OsString],
    environment: &dyn Environment,
) -> Option<cache::Answer> {
    cache::may_answer().ok()?;
    let args: Vec<&str> = args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
    let call = parse_pull(&args, |field| FIELDS.contains(&field)).ok()?;
    let Target::PullView(selector) = call.target else {
        return None;
    };
    // A branch whose fields the copy all holds is the mirror's to answer: it
    // found no answer, and looking again would only refresh again.
    let by_branch = !matches!(selector, Selector::Number(_));
    if by_branch && call.fields.iter().all(|field| mirror::holds_pull(field)) {
        return None;
    }
    // Asked before the refresh and the request, so a missing `jq` costs nothing.
    let jq = match call.jq {
        Some(filter) => Some((cache::find_jq()?, filter)),
        None => None,
    };
    let branch = match selector {
        Selector::Number(_) => None,
        Selector::Branch(name) => Some(name.to_owned()),
        Selector::Current => Some(mirror::current_branch()?),
    };
    let (host, owner, repo) = stale::repository(call.repo)?;
    if !(is_name(&owner) && is_name(&repo)) {
        return None;
    }
    let number = match (selector, &branch) {
        (Selector::Number(number), _) => number,
        (_, Some(branch)) => {
            let repository = (host.as_str(), owner.as_str(), repo.as_str());
            mirror::branch_pull_number(gh, environment, repository, branch)?
        }
        (_, None) => return None,
    };
    let route = format!("repos/{owner}/{repo}/pulls/{number}");
    let read = cache::fetch(gh, &cache::Read::of(&route, &host)).ok()?;
    let pull: Value = serde_json::from_slice(&read.stdout).ok()?;
    if let Some(branch) = &branch
        && !is_head(&pull, branch)
    {
        return None;
    }
    let json = render(&pull, &call.fields)? + "\n";
    let stdout = match jq {
        Some((jq, filter)) => cache::apply_jq(&jq, filter, json.as_bytes())?,
        None => json.into_bytes(),
    };
    Some(cache::Answer { stdout, ..read })
}

/// Whether `gh pr view` takes the pull request of the REST answer for the
/// branch: it has that head in the repository itself (`gh` names the head of a
/// fork `<owner>:<branch>`), and it is open or the branch is not the default
/// one.
fn is_head(pull: &Value, branch: &str) -> bool {
    let text = |path: &str| pull.pointer(path).and_then(Value::as_str);
    text("/head/ref") == Some(branch)
        && text("/head/repo/full_name")
            .is_some_and(|head| Some(head) == text("/base/repo/full_name"))
        && (text("/state") == Some("open")
            || text("/base/repo/default_branch").is_some_and(|default| default != branch))
}

/// A name that is one segment of a route.
pub(super) fn is_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

/// The JSON object `gh pr view --json <fields>` prints, without the new line:
/// the keys sorted. `None` when the answer lacks a field.
fn render(pull: &Value, fields: &[&str]) -> Option<String> {
    let text = |value: &Value| value.as_str().map(string);
    let date = |name: &str| match pull.get(name)? {
        Value::Null => Some(null()),
        value => text(value),
    };
    let mut values = BTreeMap::new();
    for &field in fields {
        let value = match field {
            "number" => pull.get("number")?.as_u64()?.to_string(),
            "title" => text(pull.get("title")?)?,
            "state" => string(
                match (pull.get("state")?.as_str()?, pull.get("merged_at")?) {
                    ("open", _) => "OPEN",
                    ("closed", Value::Null) => "CLOSED",
                    ("closed", _) => "MERGED",
                    _ => return None,
                },
            ),
            "isDraft" => pull.get("draft")?.as_bool()?.to_string(),
            "headRefName" => text(pull.pointer("/head/ref")?)?,
            "headRefOid" => text(pull.pointer("/head/sha")?)?,
            "baseRefName" => text(pull.pointer("/base/ref")?)?,
            "url" => text(pull.get("html_url")?)?,
            "body" => match pull.get("body")? {
                Value::Null => string(""),
                body => text(body)?,
            },
            "createdAt" => text(pull.get("created_at")?)?,
            "updatedAt" => text(pull.get("updated_at")?)?,
            "closedAt" => date("closed_at")?,
            "mergedAt" => date("merged_at")?,
            // Until the merge, `merge_commit_sha` of REST names the test merge
            // commit, which `gh` does not print.
            "mergeCommit" => match pull.get("merged_at")? {
                Value::Null => null(),
                _ => format!("{{\"oid\":{}}}", text(pull.get("merge_commit_sha")?)?),
            },
            "id" => text(pull.get("node_id")?)?,
            _ => return None,
        };
        values.insert(field, value);
    }
    let members: Vec<String> = values
        .iter()
        .map(|(field, value)| format!("{}:{value}", string(field)))
        .collect();
    Some(format!("{{{}}}", members.join(",")))
}
