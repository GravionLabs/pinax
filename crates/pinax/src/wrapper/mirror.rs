//! Answers `gh issue view <n> --json <fields>` from the mirror, so the most
//! frequent read costs no quota. The store is refreshed by `max-age` first, as
//! the queries of the CLI do.
//!
//! Only output that is exactly that of `gh` is printed: the fields of
//! [`FIELDS`], with the keys and values as `gh` prints them. Any other field or
//! flag, an issue missing from the store, a detail the store lacks or a failed
//! refresh gives no answer here, and the caller runs the real `gh`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::SystemTime;

use super::{Gh, cache, stale};
use crate::store::{self, Actor, Issue, Mirror, State};
use crate::sync::{Api, Environment, Token, gh_token_of};

/// The fields of `gh issue view --json` the store holds.
const FIELDS: [&str; 15] = [
    "number",
    "title",
    "body",
    "state",
    "stateReason",
    "closed",
    "url",
    "createdAt",
    "updatedAt",
    "closedAt",
    "labels",
    "milestone",
    "author",
    "assignees",
    "id",
];

/// A `gh issue view` call the mirror can answer.
#[derive(Debug, PartialEq, Eq)]
struct View<'a> {
    number: u64,
    repo: Option<&'a str>,
    fields: Vec<&'a str>,
    jq: Option<&'a str>,
}

/// The call, when it is `gh issue view <n> --json <fields>` with only `--jq`
/// and `-R` beside, each once, and every field one of [`FIELDS`].
fn parse_view<'a>(args: &[&'a str]) -> Option<View<'a>> {
    let ["issue", "view", rest @ ..] = args else {
        return None;
    };
    let (mut number, mut repo, mut fields, mut jq) = (None, None, None, None);
    let mut rest = rest.iter().copied();
    while let Some(arg) = rest.next() {
        if !arg.starts_with('-') {
            let number_text = arg.strip_prefix('#').unwrap_or(arg);
            once(&mut number, number_text.parse::<u64>().ok()?)?;
            continue;
        }
        // `--name=value`, `-Nvalue`, `-N=value` or the value in the next word.
        let (name, attached) = if arg.starts_with("--") {
            match arg.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (arg, None),
            }
        } else {
            let (name, value) = arg.split_at_checked(2)?;
            let value = value.strip_prefix('=').unwrap_or(value);
            (name, Some(value).filter(|value| !value.is_empty()))
        };
        let slot = match name {
            "--json" => &mut fields,
            "-q" | "--jq" => &mut jq,
            "-R" | "--repo" => &mut repo,
            _ => return None,
        };
        let value = match attached {
            Some(value) => value,
            None => rest.next()?,
        };
        once(slot, value)?;
    }
    let fields: Vec<&str> = fields?.split(',').collect();
    if !fields.iter().all(|field| FIELDS.contains(field)) {
        return None;
    }
    Some(View {
        number: number?,
        repo,
        fields,
        jq: match jq {
            Some("") => return None,
            jq => jq,
        },
    })
}

/// Sets `slot`; `None` when it was set before.
fn once<T>(slot: &mut Option<T>, value: T) -> Option<()> {
    slot.is_none().then(|| *slot = Some(value))
}

/// What the call prints, from the store of its repository refreshed by
/// `max-age`; `None` when the mirror cannot answer it exactly.
pub(super) fn answer(gh: &Gh, args: &[OsString], environment: &dyn Environment) -> Option<Vec<u8>> {
    if !cache::may_answer() {
        return None;
    }
    let args: Vec<&str> = args.iter().map(|arg| arg.to_str()).collect::<Option<_>>()?;
    let view = parse_view(&args)?;
    // Asked before the refresh, so a missing `jq` costs nothing.
    let jq = match view.jq {
        Some(filter) => Some((cache::find_jq()?, filter)),
        None => None,
    };
    let (host, owner, repo) = stale::repository(view.repo)?;
    let root = store::state_directory().ok()?;
    if !Mirror::exists_in(&root, &host, &owner, &repo) {
        return None;
    }
    let mut mirror = Mirror::open_in(&root, &host, &owner, &repo).ok()?;
    let environment = Through { environment, gh };
    mirror.refresh_by_age_in(&environment, None, None).ok()?;
    let issue = mirror.issue(view.number).ok()??;
    let url = if view.fields.contains(&"url") {
        Some(issue_url(&mirror, &host, &owner, &repo, issue.number)?)
    } else {
        None
    };
    let json = render(&issue, &view.fields, url.as_deref())?;
    match jq {
        Some((jq, filter)) => cache::apply_jq(&jq, filter, json.as_bytes()),
        None => Some(json.into_bytes()),
    }
}

/// The environment of the refresh: that of the caller, with the token of the
/// real `gh`, so the wrapper does not run itself.
struct Through<'a> {
    environment: &'a dyn Environment,
    gh: &'a Gh,
}

impl Environment for Through<'_> {
    fn var(&self, name: &str) -> Option<String> {
        self.environment.var(name)
    }

    fn gh_token(&self, host: &str, user: Option<&str>) -> Result<Token, String> {
        gh_token_of(self.gh.command(), host, user)
    }

    fn config_file(&self) -> Option<PathBuf> {
        self.environment.config_file()
    }

    fn api(&self, host: &str) -> Api {
        self.environment.api(host)
    }

    fn now(&self) -> SystemTime {
        self.environment.now()
    }
}

/// The URL of an issue, in the case GitHub writes the repository: the store
/// keeps its names in lower case, the URL of a milestone does not.
fn issue_url(mirror: &Mirror, host: &str, owner: &str, repo: &str, number: u64) -> Option<String> {
    let expected = format!("https://{host}/{owner}/{repo}");
    let milestones = mirror.milestones().ok()?.result;
    milestones.iter().find_map(|milestone| {
        let (base, _) = milestone.html_url.rsplit_once("/milestone/")?;
        base.eq_ignore_ascii_case(&expected)
            .then(|| format!("{base}/issues/{number}"))
    })
}

/// The JSON `gh issue view --json <fields>` prints for the issue: compact, the
/// keys of the top level sorted, then a new line. `None` when the store lacks a
/// detail of a field.
fn render(issue: &Issue, fields: &[&str], url: Option<&str>) -> Option<String> {
    let mut values = BTreeMap::new();
    for &field in fields {
        let value = match field {
            "number" => issue.number.to_string(),
            "title" => string(&issue.title),
            "body" => string(&issue.body),
            "state" => string(state(issue.state)),
            "stateReason" => string(
                &issue
                    .state_reason
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_uppercase(),
            ),
            "closed" => (issue.state == State::Closed).to_string(),
            "url" => string(url?),
            "createdAt" => string(&issue.created_at),
            "updatedAt" => string(&issue.updated_at),
            "closedAt" => issue.closed_at.as_deref().map_or_else(null, string),
            "labels" => labels(issue)?,
            "milestone" => milestone(issue)?,
            "author" => author(issue)?,
            "assignees" => assignees(issue)?,
            "id" => string(issue.node_id.as_deref()?),
            _ => return None,
        };
        values.insert(field, value);
    }
    let members: Vec<String> = values
        .iter()
        .map(|(field, value)| format!("{}:{value}", string(field)))
        .collect();
    Some(format!("{{{}}}\n", members.join(",")))
}

fn state(state: State) -> &'static str {
    match state {
        State::Open => "OPEN",
        State::Closed => "CLOSED",
    }
}

fn null() -> String {
    "null".to_owned()
}

/// A JSON string as Go writes it without HTML escaping: like `serde_json`, and
/// the line and paragraph separators escaped.
fn string(text: &str) -> String {
    let json = serde_json::Value::from(text).to_string();
    json.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// An object with its keys in the order given.
fn object(members: &[(&str, String)]) -> String {
    let members: Vec<String> = members
        .iter()
        .map(|(name, value)| format!("{}:{value}", string(name)))
        .collect();
    format!("{{{}}}", members.join(","))
}

/// The labels in the order of their creation, as GitHub lists them.
fn labels(issue: &Issue) -> Option<String> {
    if issue.label_details.len() != issue.labels.len() {
        return None;
    }
    let mut labels = Vec::new();
    for label in &issue.label_details {
        let created = database_id(&label.id, "LA_", "Label")?;
        let value = object(&[
            ("id", string(&label.id)),
            ("name", string(&label.name)),
            (
                "description",
                string(label.description.as_deref().unwrap_or_default()),
            ),
            ("color", string(&label.color)),
        ]);
        labels.push((created, value));
    }
    labels.sort();
    let labels: Vec<String> = labels.into_iter().map(|(_, value)| value).collect();
    Some(format!("[{}]", labels.join(",")))
}

fn milestone(issue: &Issue) -> Option<String> {
    let Some(title) = &issue.milestone else {
        return Some(null());
    };
    let details = issue
        .milestone_details
        .as_ref()
        .filter(|details| details.title == *title)?;
    Some(object(&[
        ("number", details.number.to_string()),
        ("title", string(&details.title)),
        (
            "description",
            string(details.description.as_deref().unwrap_or_default()),
        ),
        ("dueOn", details.due_on.as_deref().map_or_else(null, string)),
    ]))
}

/// `gh` asks for the id and name of a user only: anything else is a bot to it.
fn author(issue: &Issue) -> Option<String> {
    let login = issue.author.as_deref()?;
    let actor = issue
        .author_details
        .as_ref()
        .filter(|actor| actor.login == login)?;
    if actor.is_bot {
        return Some(object(&[
            ("is_bot", "true".to_owned()),
            ("login", string(&format!("app/{login}"))),
        ]));
    }
    database_id(&actor.id, "U_", "User")?;
    Some(object(&[
        ("id", string(&actor.id)),
        ("is_bot", "false".to_owned()),
        ("login", string(&actor.login)),
        ("name", string(actor.name.as_deref().unwrap_or_default())),
    ]))
}

/// At most one assignee: the store does not keep the order GitHub lists them in.
fn assignees(issue: &Issue) -> Option<String> {
    let actors: &[Actor] = &issue.assignee_details;
    if actors.len() != issue.assignees.len() || actors.len() > 1 {
        return None;
    }
    let mut assignees = Vec::new();
    for actor in actors {
        let database = database_id(&actor.id, "U_", "User")?;
        assignees.push(object(&[
            ("id", string(&actor.id)),
            ("login", string(&actor.login)),
            ("name", string(actor.name.as_deref().unwrap_or_default())),
            ("databaseId", database.to_string()),
        ]));
    }
    Some(format!("[{}]", assignees.join(",")))
}

/// The database id in a GraphQL node id of a type: the prefix and the base64 of
/// a `MessagePack` array with the id last, or the legacy base64 of
/// `<n>:<kind><id>`. `None` for a node of another type.
fn database_id(node_id: &str, prefix: &str, kind: &str) -> Option<u64> {
    if let Some(packed) = node_id.strip_prefix(prefix) {
        return last_packed_integer(&base64(packed)?);
    }
    let legacy = String::from_utf8(base64(node_id)?).ok()?;
    let (_, typed) = legacy.split_once(':')?;
    let digits = typed.strip_prefix(kind)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Standard or URL-safe base64, padded or not.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0_u32, 0_u32);
    for character in text.trim_end_matches('=').bytes() {
        let value = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }
    Some(bytes)
}

/// The last element of a `MessagePack` array of unsigned integers.
fn last_packed_integer(bytes: &[u8]) -> Option<u64> {
    let (&header, mut rest) = bytes.split_first()?;
    if !(0x91..=0x9f).contains(&header) {
        return None;
    }
    let mut last = None;
    for _ in 0..header - 0x90 {
        let (&marker, tail) = rest.split_first()?;
        let width = match marker {
            0x00..=0x7f => 0,
            0xcc => 1,
            0xcd => 2,
            0xce => 4,
            0xcf => 8,
            _ => return None,
        };
        let (digits, tail) = tail.split_at_checked(width)?;
        last = Some(if width == 0 {
            u64::from(marker)
        } else {
            digits
                .iter()
                .fold(0, |value, byte| (value << 8) | u64::from(*byte))
        });
        rest = tail;
    }
    rest.is_empty().then_some(last).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{IssueMilestone, Label};

    #[test]
    fn only_a_view_of_known_fields_with_jq_and_repo_is_answered() {
        assert_eq!(
            parse_view(&["issue", "view", "#7", "--json", "title,labels", "-Ro/r"]),
            Some(View {
                number: 7,
                repo: Some("o/r"),
                fields: vec!["title", "labels"],
                jq: None,
            })
        );
        assert_eq!(
            parse_view(&[
                "issue",
                "view",
                "--jq=.title",
                "7",
                "--json=title",
                "-R",
                "o/r"
            ]),
            Some(View {
                number: 7,
                repo: Some("o/r"),
                fields: vec!["title"],
                jq: Some(".title"),
            })
        );
        for args in [
            &["issue", "view", "7"][..],
            &["issue", "view", "7", "--json", "title,comments"],
            &["issue", "view", "7", "--json", "title", "--comments"],
            &["issue", "view", "7", "--json", "title", "-c"],
            &["issue", "view", "7", "--json", "title", "--web"],
            &["issue", "view", "7", "--json", "title", "-w"],
            &["issue", "view", "7", "--json", "title", "-t", "{{.title}}"],
            &["issue", "view", "7", "--json", "title", "--jq", ""],
            &["issue", "view", "7", "--json", "title", "--json", "body"],
            &["issue", "view", "7", "8", "--json", "title"],
            &[
                "issue",
                "view",
                "https://github.com/o/r/issues/7",
                "--json",
                "title",
            ],
            &["issue", "view", "7", "--json", ""],
            &["issue", "view", "7", "--json"],
            &["issue", "view", "--json", "title"],
            &["issue", "view", "7", "--json", "title", "--", "x"],
            &["issue", "list", "--json", "title"],
            &["pr", "view", "7", "--json", "title"],
        ] {
            assert_eq!(parse_view(args), None, "{args:?}");
        }
    }

    #[test]
    fn node_ids_give_their_database_ids() {
        // Recorded from `gh issue view --json assignees` and GitHub.
        assert_eq!(database_id("U_kgDOB2EpqA", "U_", "User"), Some(123_808_168));
        assert_eq!(
            database_id("MDQ6VXNlcjM5NDg0MjAz", "U_", "User"),
            Some(39_484_203)
        );
        assert_eq!(
            database_id("MDQ6VXNlcjUwNDczNjU=", "U_", "User"),
            Some(5_047_365)
        );
        // A bot and a mannequin are no users.
        assert_eq!(database_id("BOT_kgDOBb1Ilw", "U_", "User"), None);
        assert_eq!(database_id("MDM6Qm90MjM=", "U_", "User"), None);
        assert_eq!(database_id("", "U_", "User"), None);
        assert_eq!(database_id("U_!!", "U_", "User"), None);
        let older = database_id("LA_kwDOWab3T88AAAADJ7t1_g", "LA_", "Label");
        let newer = database_id("LA_kwDOWab3T88AAAADJ7t2Bg", "LA_", "Label");
        assert!(older.is_some() && older < newer, "{older:?} {newer:?}");
    }

    fn issue() -> Issue {
        let user = |id: &str, login: &str, name: Option<&str>| Actor {
            id: id.to_owned(),
            login: login.to_owned(),
            name: name.map(str::to_owned),
            is_bot: false,
        };
        Issue {
            number: 7,
            title: "a <b> & \u{2028}\"c\"".to_owned(),
            body: "line\r\n\tend\u{1}".to_owned(),
            author: Some("octocat".to_owned()),
            state: State::Closed,
            state_reason: Some("not_planned".to_owned()),
            milestone: Some("M1".to_owned()),
            labels: vec!["b".to_owned(), "a".to_owned()],
            assignees: vec!["hubot".to_owned()],
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            updated_at: "2026-12-02T00:00:00Z".to_owned(),
            closed_at: Some("2026-12-03T00:00:00Z".to_owned()),
            parent: None,
            sub_issues: Vec::new(),
            blocked_by: Vec::new(),
            node_id: Some("I_kwDOA".to_owned()),
            author_details: Some(user("MDQ6VXNlcjUwNDczNjU=", "octocat", None)),
            milestone_details: Some(IssueMilestone {
                number: 1,
                title: "M1".to_owned(),
                description: None,
                due_on: Some("2027-01-04T00:00:00Z".to_owned()),
            }),
            // Sorted by name; `b` was created first.
            label_details: vec![
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t2Bg".to_owned(),
                    name: "a".to_owned(),
                    color: "0e8a16".to_owned(),
                    description: Some("first".to_owned()),
                },
                Label {
                    id: "LA_kwDOWab3T88AAAADJ7t1_g".to_owned(),
                    name: "b".to_owned(),
                    color: "d73a4a".to_owned(),
                    description: None,
                },
            ],
            assignee_details: vec![user("U_kgDOB2EpqA", "hubot", Some("Hu Bot"))],
        }
    }

    #[test]
    fn renders_the_fields_as_gh_prints_them() {
        let fields = FIELDS.to_vec();
        let url = Some("https://github.com/O/R/issues/7");
        assert_eq!(
            render(&issue(), &fields, url).as_deref(),
            Some(concat!(
                r#"{"assignees":[{"id":"U_kgDOB2EpqA","login":"hubot","name":"Hu Bot","databaseId":123808168}],"#,
                r#""author":{"id":"MDQ6VXNlcjUwNDczNjU=","is_bot":false,"login":"octocat","name":""},"#,
                r#""body":"line\r\n\tend\u0001","closed":true,"closedAt":"2026-12-03T00:00:00Z","#,
                r#""createdAt":"2026-12-01T00:00:00Z","id":"I_kwDOA","#,
                r#""labels":[{"id":"LA_kwDOWab3T88AAAADJ7t1_g","name":"b","description":"","color":"d73a4a"},"#,
                r#"{"id":"LA_kwDOWab3T88AAAADJ7t2Bg","name":"a","description":"first","color":"0e8a16"}],"#,
                r#""milestone":{"number":1,"title":"M1","description":"","dueOn":"2027-01-04T00:00:00Z"},"#,
                r#""number":7,"state":"CLOSED","stateReason":"NOT_PLANNED","#,
                r#""title":"a <b> & \u2028\"c\"","updatedAt":"2026-12-02T00:00:00Z","#,
                r#""url":"https://github.com/O/R/issues/7"}"#,
                "\n"
            ))
        );
    }

    #[test]
    fn renders_absent_values_and_a_bot_as_gh_does() {
        let mut open = issue();
        open.state = State::Open;
        open.state_reason = None;
        open.closed_at = None;
        open.milestone = None;
        open.milestone_details = None;
        open.labels.clear();
        open.label_details.clear();
        open.assignees.clear();
        open.assignee_details.clear();
        open.author = Some("renovate".to_owned());
        open.author_details = Some(Actor {
            id: "BOT_kgDOBb1Ilw".to_owned(),
            login: "renovate".to_owned(),
            name: None,
            is_bot: true,
        });
        let fields = [
            "state",
            "stateReason",
            "closed",
            "closedAt",
            "milestone",
            "labels",
            "assignees",
            "author",
        ];
        assert_eq!(
            render(&open, &fields, None).as_deref(),
            Some(concat!(
                r#"{"assignees":[],"author":{"is_bot":true,"login":"app/renovate"},"#,
                r#""closed":false,"closedAt":null,"labels":[],"milestone":null,"#,
                r#""state":"OPEN","stateReason":""}"#,
                "\n"
            ))
        );
    }

    #[test]
    fn a_detail_the_store_lacks_is_no_answer() {
        type Lack = fn(&mut Issue);
        let lacks: [(&str, Lack); 9] = [
            ("labels", |issue| issue.label_details.truncate(1)),
            ("assignees", |issue| issue.assignee_details.clear()),
            ("assignees", |issue| {
                issue.assignees.push("second".to_owned());
                issue
                    .assignee_details
                    .push(issue.assignee_details[0].clone());
            }),
            ("author", |issue| issue.author_details = None),
            ("author", |issue| issue.author = None),
            // A mannequin is no user and no bot.
            ("author", |issue| {
                if let Some(actor) = &mut issue.author_details {
                    actor.id = "MDk6TWFubmVxdWluMQ==".to_owned();
                }
            }),
            ("milestone", |issue| issue.milestone_details = None),
            ("id", |issue| issue.node_id = None),
            ("url", |_| {}),
        ];
        for (field, lack) in lacks {
            let mut lacking = issue();
            lack(&mut lacking);
            assert_eq!(render(&lacking, &[field], None), None, "{field}");
        }
    }
}
