//! One issue of an old copy, confirmed by a conditional REST read through the
//! `ETag` cache instead of a refresh of the repository: an unchanged issue
//! (`304`) costs no quota. The answer comes from the copy, as REST lacks values
//! `gh` prints (the name of the author), so it is given only when every value
//! both hold is equal. An issue that differs is marked stale.

use serde_json::Value;

use super::mirror::Reason;
use super::pull::is_name;
use super::{Gh, cache, stale};
use crate::store::{Actor, Issue, Mirror, State};

/// The read that confirms `issue` of the copy. [`Reason::Changed`] when GitHub
/// has other values, and the issue is then marked stale; [`Reason::Read`] when
/// the read fails, and nothing is marked.
pub(super) fn confirm(
    gh: &Gh,
    mirror: &mut Mirror,
    (host, owner, repo): (&str, &str, &str),
    issue: &Issue,
) -> Result<cache::Answer, Reason> {
    if !(is_name(owner) && is_name(repo)) {
        return Err(Reason::Other);
    }
    let route = format!("repos/{owner}/{repo}/issues/{}", issue.number);
    let read = cache::fetch(gh, &cache::Read::of(&route, host)).map_err(|_| Reason::Read)?;
    let found: Value = serde_json::from_slice(&read.stdout).map_err(|_| Reason::Read)?;
    if same(&found, issue).ok_or(Reason::Read)? {
        return Ok(read);
    }
    if let Err(error) = mirror.mark_stale(&[issue.number]) {
        stale::report(&format!("{host}/{owner}/{repo}: {error}"));
    }
    Err(Reason::Changed)
}

/// Whether the REST answer and the copy agree on every value both hold. `None`
/// for an answer that is not an issue: it says nothing about the copy.
fn same(found: &Value, issue: &Issue) -> Option<bool> {
    let text = |name: &str| found.get(name)?.as_str();
    let optional = |value: &Value, name: &str| match value.get(name)? {
        Value::Null => Some(None),
        value => value.as_str().map(|text| Some(text.to_owned())),
    };
    let state = match issue.state {
        State::Open => "open",
        State::Closed => "closed",
    };
    let values = found.get("number")?.as_u64()? == issue.number
        && text("title")? == issue.title
        && optional(found, "body")?.unwrap_or_default() == issue.body
        && text("state")? == state
        && optional(found, "state_reason")?.map(|reason| reason.to_ascii_lowercase())
            == issue.state_reason
        && text("created_at")? == issue.created_at
        && text("updated_at")? == issue.updated_at
        && optional(found, "closed_at")? == issue.closed_at
        && issue
            .node_id
            .as_deref()
            .is_none_or(|id| text("node_id") == Some(id));
    // Each is asked, so that an incomplete answer is told apart.
    let labels = same_labels(found.get("labels")?.as_array()?, issue)?;
    let milestone = same_milestone(found.get("milestone")?, issue)?;
    let assignees = same_assignees(found.get("assignees")?.as_array()?, issue)?;
    let author = match &issue.author {
        Some(login) => same_actor(found.get("user")?, login, issue.author_details.as_ref())?,
        None => true,
    };
    Some(values && labels && milestone && assignees && author)
}

/// The same names, and for each label of the copy with details the same ones.
fn same_labels(found: &[Value], issue: &Issue) -> Option<bool> {
    let mut names = Vec::with_capacity(found.len());
    let mut same = true;
    for label in found {
        let name = label.get("name")?.as_str()?;
        names.push(name);
        if let Some(stored) = issue.label_details.iter().find(|have| have.name == name) {
            same &= label.get("node_id")?.as_str()? == stored.id
                && label.get("color")?.as_str()? == stored.color
                && label.get("description")?.as_str().unwrap_or_default()
                    == stored.description.as_deref().unwrap_or_default();
        }
    }
    names.sort_unstable();
    let mut stored: Vec<&str> = issue.labels.iter().map(String::as_str).collect();
    stored.sort_unstable();
    Some(same && names == stored)
}

fn same_milestone(found: &Value, issue: &Issue) -> Option<bool> {
    let Some(title) = &issue.milestone else {
        return Some(found.is_null());
    };
    if found.is_null() {
        return Some(false);
    }
    let mut same = found.get("title")?.as_str()? == title;
    if let Some(stored) = &issue.milestone_details {
        same &= found.get("number")?.as_u64()? == stored.number
            && found.get("description")?.as_str().unwrap_or_default()
                == stored.description.as_deref().unwrap_or_default()
            && found.get("due_on")?.as_str() == stored.due_on.as_deref();
    }
    Some(same)
}

/// Each assignee of the copy is one of the answer, and there is no other.
fn same_assignees(found: &[Value], issue: &Issue) -> Option<bool> {
    let mut same = found.len() == issue.assignees.len();
    for login in &issue.assignees {
        let details = issue
            .assignee_details
            .iter()
            .find(|actor| actor.login == *login);
        let mut listed = false;
        for actor in found {
            // Only the id and login: `type` is no value `gh` prints of them.
            listed |= match details {
                Some(details) if actor.get("type")?.as_str()? == "Bot" => {
                    actor.get("node_id")?.as_str()? == details.id
                }
                Some(details) => {
                    actor.get("node_id")?.as_str()? == details.id
                        && actor.get("login")?.as_str()? == login
                }
                None => actor.get("login")?.as_str()? == login,
            };
        }
        same &= listed;
    }
    Some(same)
}

/// REST names a bot `<name>[bot]` or otherwise than GraphQL does, so a bot with
/// details is told by its id.
fn same_actor(found: &Value, login: &str, details: Option<&Actor>) -> Option<bool> {
    if found.is_null() {
        return Some(false);
    }
    let name = found.get("login")?.as_str()?;
    let bot = found.get("type")?.as_str()? == "Bot";
    let Some(details) = details else {
        let name = if bot {
            name.strip_suffix("[bot]").unwrap_or(name)
        } else {
            name
        };
        return Some(name == login);
    };
    Some(
        found.get("node_id")?.as_str()? == details.id
            && bot == details.is_bot
            && (bot || name == login),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::store::{IssueMilestone, Label};

    fn actor(id: &str, login: &str, is_bot: bool) -> Actor {
        Actor {
            id: id.to_owned(),
            login: login.to_owned(),
            name: Some("Name".to_owned()),
            is_bot,
        }
    }

    fn stored() -> Issue {
        Issue {
            number: 7,
            title: "t".to_owned(),
            body: String::new(),
            author: Some("renovate".to_owned()),
            state: State::Closed,
            state_reason: Some("duplicate".to_owned()),
            milestone: Some("M1".to_owned()),
            labels: vec!["bug".to_owned()],
            assignees: vec!["hubot".to_owned()],
            created_at: "c".to_owned(),
            updated_at: "u".to_owned(),
            closed_at: Some("x".to_owned()),
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: Vec::new(),
            node_id: Some("I".to_owned()),
            author_details: Some(actor("B", "renovate", true)),
            milestone_details: Some(IssueMilestone {
                number: 1,
                title: "M1".to_owned(),
                description: None,
                due_on: Some("d".to_owned()),
            }),
            label_details: vec![Label {
                id: "L".to_owned(),
                name: "bug".to_owned(),
                color: "d73a4a".to_owned(),
                description: None,
            }],
            assignee_details: vec![actor("U", "hubot", false)],
            project_items: Vec::new(),
        }
    }

    fn answer() -> Value {
        json!({
            "number": 7, "node_id": "I", "title": "t", "body": null,
            "state": "closed", "state_reason": "duplicate",
            "created_at": "c", "updated_at": "u", "closed_at": "x",
            "user": {"node_id": "B", "login": "renovate[bot]", "type": "Bot"},
            "labels": [{"node_id": "L", "name": "bug", "color": "d73a4a", "description": ""}],
            "milestone": {"number": 1, "title": "M1", "description": "", "due_on": "d"},
            "assignees": [{"node_id": "U", "login": "hubot", "type": "User"}],
        })
    }

    #[test]
    fn every_value_both_hold_is_compared() {
        assert_eq!(same(&answer(), &stored()), Some(true));
        for (pointer, value) in [
            ("/number", json!(8)),
            ("/node_id", json!("J")),
            ("/title", json!("other")),
            ("/body", json!("other")),
            ("/state", json!("open")),
            ("/state_reason", json!("completed")),
            ("/state_reason", json!(null)),
            ("/created_at", json!("other")),
            ("/updated_at", json!("other")),
            ("/closed_at", json!(null)),
            ("/user/node_id", json!("C")),
            ("/user/type", json!("User")),
            ("/user", json!(null)),
            ("/labels/0/node_id", json!("M")),
            ("/labels/0/name", json!("feature")),
            ("/labels/0/color", json!("000000")),
            ("/labels/0/description", json!("new")),
            ("/labels", json!([])),
            ("/milestone/number", json!(2)),
            ("/milestone/title", json!("M2")),
            ("/milestone/description", json!("new")),
            ("/milestone/due_on", json!(null)),
            ("/milestone", json!(null)),
            ("/assignees/0/node_id", json!("V")),
            ("/assignees/0/login", json!("other")),
            ("/assignees", json!([])),
        ] {
            let mut found = answer();
            if let Some(slot) = found.pointer_mut(pointer) {
                *slot = value.clone();
            }
            assert_ne!(found, answer(), "{pointer}");
            assert_eq!(same(&found, &stored()), Some(false), "{pointer} {value}");
        }
    }

    #[test]
    fn what_only_one_side_holds_is_not_compared() {
        let without_details = Issue {
            node_id: None,
            author_details: None,
            milestone_details: None,
            label_details: Vec::new(),
            assignee_details: Vec::new(),
            ..stored()
        };
        assert_eq!(same(&answer(), &without_details), Some(true));

        // A deleted account: the copy names no author, REST the user `ghost`.
        let unnamed = Issue {
            author: None,
            author_details: None,
            ..stored()
        };
        assert_eq!(same(&answer(), &unnamed), Some(true));
    }

    #[test]
    fn a_bot_is_told_by_its_id_under_the_names_of_rest() {
        let assigned = Issue {
            assignees: vec!["copilot-swe-agent".to_owned()],
            assignee_details: vec![actor("U", "copilot-swe-agent", false)],
            ..stored()
        };
        let mut found = answer();
        found["assignees"] = json!([{"node_id": "U", "login": "Copilot", "type": "Bot"}]);
        assert_eq!(same(&found, &assigned), Some(true));
    }

    #[test]
    fn an_answer_that_is_no_issue_says_nothing() {
        for name in [
            "number",
            "title",
            "body",
            "labels",
            "milestone",
            "assignees",
            "user",
        ] {
            let mut found = answer();
            if let Some(found) = found.as_object_mut() {
                found.remove(name);
            }
            assert_eq!(same(&found, &stored()), None, "{name}");
        }
        assert_eq!(same(&json!({"message": "Moved"}), &stored()), None);
    }
}
