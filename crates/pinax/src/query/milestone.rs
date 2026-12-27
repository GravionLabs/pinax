//! The lookup rules of the skill `github-milestone`.

use std::collections::BTreeSet;

/// A title `M<n>[.<m>] [Topic] [(x.y.z)]`.
struct Numbered<'a> {
    /// `M011.1` is `[11, 1]`.
    number: Vec<u32>,
    version: Option<&'a str>,
}

fn numbered(title: &str) -> Option<Numbered<'_>> {
    let rest = title.strip_prefix('M')?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    let (id, rest) = rest.split_at(end);
    let number = id
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<Vec<u32>>>()?;
    let (topic, version) = match rest
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
    {
        Some((topic, version)) if is_version(version) => (topic, Some(version)),
        _ => (rest, None),
    };
    let is_topic = topic
        .strip_prefix(' ')
        .is_some_and(|topic| !topic.is_empty() && !topic.contains(['(', ')']));
    (topic.is_empty() || is_topic).then_some(Numbered { number, version })
}

/// `x.y.z`.
fn is_version(text: &str) -> bool {
    text.split('.').count() == 3
        && text
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// What the list of milestones is ordered by: the numbered titles by their
/// number parts, then the other ones, each tie by the title.
pub(super) fn order(title: &str) -> (bool, Vec<u32>, &str) {
    let number = numbered(title).map(|title| title.number);
    (number.is_none(), number.unwrap_or_default(), title)
}

/// The title `name` means: the exact one, else by the number of `M<n>`, else by
/// the version. Of several milestones of one release the lowest number wins.
pub(super) fn find<'a>(titles: &BTreeSet<&'a str>, name: &str) -> Option<&'a str> {
    let bare = name
        .strip_prefix('v')
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(name);
    let mut all = titles.iter().copied();
    if let Some(title) =
        all.find(|title| title.eq_ignore_ascii_case(name) || title.eq_ignore_ascii_case(bare))
    {
        return Some(title);
    }
    let parsed = || {
        titles
            .iter()
            .filter_map(|title| Some((*title, numbered(title)?)))
    };
    if let Some(Numbered {
        number,
        version: None,
    }) = numbered(bare)
    {
        return parsed()
            .find(|(_, title)| title.number == number)
            .map(|(title, _)| title);
    }
    if is_version(bare) {
        return parsed()
            .filter(|(_, title)| title.version == Some(bare))
            .min_by(|(_, a), (_, b)| a.number.cmp(&b.number))
            .map(|(title, _)| title);
    }
    None
}
