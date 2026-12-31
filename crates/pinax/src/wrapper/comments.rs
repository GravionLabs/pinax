//! `gh issue view <n> --comments` and `gh issue view <n> --json …,comments`
//! read live from the REST API through the `ETag` cache. The copy keeps a
//! deleted comment until the next daily check and lacks values `gh` prints.
//! GitHub confirms every answer, and unchanged comments cost no quota. Further
//! fields come from the mirror, which may confirm them with one more read.
//!
//! As in the mirror, only output that is exactly that of `gh` is printed.
//! Anything else gives no answer, and the caller runs the real `gh`.

use std::collections::BTreeMap;
use std::ffi::OsString;

use serde_json::Value;

use super::mirror::{self, Reason, Target, join, object, parse_issue, string};
use super::pull::is_name;
use super::{Gh, cache, stale};
use crate::sync::Environment;

pub(super) const COMMENTS: &str = "comments";
/// The most comments one page has. A full page may have a second one.
const PAGE: usize = 100;

/// What the call prints, from revalidated or new REST answers. `unconfirmed`
/// is set when the read of the further fields gives the reason for `None`.
pub(super) fn answer(
    gh: &Gh,
    args: &[OsString],
    environment: &dyn Environment,
    unconfirmed: &mut Option<Reason>,
) -> Option<cache::Answer> {
    cache::may_answer().ok()?;
    let mut args: Vec<&str> = args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
    let flag = args.iter().position(|arg| is_comments_flag(arg));
    if let Some(flag) = flag {
        args.remove(flag);
        // The other flags are those of a call for this one field. A `--json` or
        // a second `--comments` of the caller is one too many.
        args.extend(["--json", COMMENTS]);
    }
    let call = parse_issue(&args, |field| field == COMMENTS || mirror::holds(field)).ok()?;
    let Target::View(number) = call.target else {
        return None;
    };
    let raw = flag.is_some();
    if !call.fields.contains(&COMMENTS) || raw && call.jq.is_some() {
        return None;
    }
    // Asked before any request, so a missing `jq` costs nothing.
    let jq = match call.jq {
        Some(filter) => Some((cache::find_jq()?, filter)),
        None => None,
    };
    let (host, owner, repo) = stale::repository(call.repo)?;
    if !(is_name(&owner) && is_name(&repo)) {
        return None;
    }
    let further: Vec<&str> = call
        .fields
        .into_iter()
        .filter(|field| *field != COMMENTS)
        .collect();
    // Before the comments: without a copy nothing is read.
    let (mut members, confirmed) = if further.is_empty() {
        (BTreeMap::new(), None)
    } else {
        let repository = (host.as_str(), owner.as_str(), repo.as_str());
        match mirror::issue_members(gh, environment, repository, number, &further) {
            Ok((members, confirmed, _)) => (members, confirmed),
            Err(reason) => {
                if matches!(reason, Reason::Changed | Reason::Read) {
                    *unconfirmed = Some(reason);
                }
                return None;
            }
        }
    };

    let route = format!("repos/{owner}/{repo}/issues/{number}/comments?per_page={PAGE}");
    let mut read = cache::fetch(gh, &cache::Read::of(&route, &host)).ok()?;
    let listed: Vec<Value> = serde_json::from_slice(&read.stdout).ok()?;
    if listed.len() >= PAGE {
        return None;
    }
    let comments: Vec<Comment<'_>> = listed.iter().map(Comment::of).collect::<Option<_>>()?;
    if raw {
        // For the number of a pull request `gh` prints an error in this form.
        if comments.is_empty() {
            let route = format!("repos/{owner}/{repo}/issues/{number}");
            let issue = cache::fetch(gh, &cache::Read::of(&route, &host)).ok()?;
            let found: Value = serde_json::from_slice(&issue.stdout).ok()?;
            if !found.is_object() || found.get("pull_request").is_some() {
                return None;
            }
            read.hit &= issue.hit;
            read.stderr.extend(issue.stderr);
        } else if comments.iter().any(|comment| !comment.of_issue()) {
            return None;
        }
        read.stdout = comments
            .iter()
            .map(Comment::raw)
            .collect::<String>()
            .into_bytes();
        return Some(read);
    }

    let mut viewer = None;
    if !comments.is_empty() {
        let user = cache::fetch(gh, &cache::Read::of("user", &host)).ok()?;
        let account: Value = serde_json::from_slice(&user.stdout).ok()?;
        viewer = Some(account.get("login")?.as_str()?.to_owned());
        read.hit &= user.hit;
        read.stderr.extend(user.stderr);
    }
    let objects: Vec<String> = comments
        .iter()
        .map(|comment| comment.json(viewer.as_deref()))
        .collect();
    members.insert(COMMENTS, format!("[{}]", objects.join(",")));
    if let Some(confirmed) = confirmed {
        read.hit &= confirmed.hit;
        read.stderr.extend(confirmed.stderr);
    }
    let json = join(&members) + "\n";
    read.stdout = match jq {
        Some((jq, filter)) => cache::apply_jq(&jq, filter, json.as_bytes())?,
        None => json.into_bytes(),
    };
    Some(read)
}

fn is_comments_flag(arg: &str) -> bool {
    matches!(arg, "--comments" | "-c")
}

/// A comment `gh` prints with nothing but these values.
struct Comment<'a> {
    id: &'a str,
    /// As REST names the account: a bot with `[bot]`.
    account: &'a str,
    /// As `gh` names it.
    login: &'a str,
    association: &'a str,
    body: &'a str,
    created_at: &'a str,
    edited: bool,
    url: &'a str,
}

impl<'a> Comment<'a> {
    /// `None` for a comment that is hidden or has a reaction, or whose author
    /// is neither a user nor a bot with the usual name: `gh` prints those.
    fn of(comment: &'a Value) -> Option<Self> {
        let text = |name: &str| comment.get(name)?.as_str();
        // A server that does not tell whether it is hidden is not trusted.
        let hidden = !comment.get("minimized")?.is_null();
        let reactions = comment.pointer("/reactions/total_count")?.as_u64()?;
        if hidden || reactions > 0 {
            return None;
        }
        let account = comment.pointer("/user/login")?.as_str()?;
        let login = match comment.pointer("/user/type")?.as_str()? {
            "User" => account,
            "Bot" => account.strip_suffix("[bot]")?,
            _ => return None,
        };
        let created_at = text("created_at")?;
        Some(Self {
            id: text("node_id")?,
            account,
            login,
            association: text("author_association")?,
            body: text("body")?,
            created_at,
            edited: text("updated_at")? != created_at,
            url: text("html_url")?,
        })
    }

    /// Whether it is one of an issue, not of a pull request.
    fn of_issue(&self) -> bool {
        self.url.contains("/issues/")
    }

    /// What `gh issue view --comments` prints without a terminal.
    fn raw(&self) -> String {
        format!(
            "author:\t{}\nassociation:\t{}\nedited:\t{}\nstatus:\tnone\n--\n{}\n--\n",
            self.login,
            self.association.to_lowercase(),
            self.edited,
            self.body
        )
    }

    fn json(&self, viewer: Option<&str>) -> String {
        object(&[
            ("id", string(self.id)),
            ("author", object(&[("login", string(self.login))])),
            ("authorAssociation", string(self.association)),
            ("body", string(self.body)),
            ("createdAt", string(self.created_at)),
            ("includesCreatedEdit", self.edited.to_string()),
            ("isMinimized", false.to_string()),
            ("minimizedReason", string("")),
            ("reactionGroups", "[]".to_owned()),
            ("url", string(self.url)),
            (
                "viewerDidAuthor",
                (viewer == Some(self.account)).to_string(),
            ),
        ])
    }
}
