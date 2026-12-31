//! Which labels of a copy differ from the list of the repository.

use std::collections::BTreeMap;

use crate::store::Label;

/// A label as the copy holds it on an issue or a pull request. One without an
/// `id` came without its details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredLabel {
    pub(crate) id: Option<String>,
    pub(crate) name: String,
    pub(crate) color: Option<String>,
    pub(crate) description: Option<String>,
}

/// Those of the `listed` labels that a `stored` one with the same id differs
/// from, each once, by id. A stored label without an id is not matched: its
/// name may belong to another label by now.
pub(crate) fn changed_labels<'a>(listed: &'a [Label], stored: &[StoredLabel]) -> Vec<&'a Label> {
    let listed: BTreeMap<&str, &Label> = listed
        .iter()
        .map(|label| (label.id.as_str(), label))
        .collect();
    let changed: BTreeMap<&str, &Label> = stored
        .iter()
        .filter_map(|have| {
            let (id, label) = listed.get_key_value(have.id.as_deref()?)?;
            (!is_same(label, have)).then_some((*id, *label))
        })
        .collect();
    changed.into_values().collect()
}

fn is_same(label: &Label, have: &StoredLabel) -> bool {
    // REST and GraphQL may differ in how they say that there is none.
    let description = |text: &Option<String>| text.clone().unwrap_or_default();
    label.name == have.name
        && Some(&label.color) == have.color.as_ref()
        && description(&label.description) == description(&have.description)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [&Label; 0] = [];

    fn listed(id: &str, name: &str, color: &str, description: Option<&str>) -> Label {
        Label {
            id: id.to_owned(),
            name: name.to_owned(),
            color: color.to_owned(),
            description: description.map(str::to_owned),
        }
    }

    fn stored(id: &str, name: &str, color: &str, description: Option<&str>) -> StoredLabel {
        StoredLabel {
            id: Some(id.to_owned()),
            name: name.to_owned(),
            color: Some(color.to_owned()),
            description: description.map(str::to_owned),
        }
    }

    #[test]
    fn a_label_with_the_stored_values_is_not_changed() {
        let list = [
            listed("L1", "bug", "d73a4a", Some("Broken")),
            listed("L2", "new", "ededed", None),
            listed("L3", "unused", "ededed", None),
        ];
        let have = [
            stored("L1", "bug", "d73a4a", Some("Broken")),
            stored("L2", "new", "ededed", Some("")),
        ];

        assert_eq!(changed_labels(&list, &have), NONE);
        assert_eq!(changed_labels(&[], &have), NONE);
        assert_eq!(changed_labels(&list, &[]), NONE);
    }

    #[test]
    fn a_renamed_recolored_or_redescribed_label_is_changed() {
        let have = [stored("L1", "bug", "d73a4a", Some("Broken"))];
        for label in [
            listed("L1", "defect", "d73a4a", Some("Broken")),
            listed("L1", "Bug", "d73a4a", Some("Broken")),
            listed("L1", "bug", "0e8a16", Some("Broken")),
            listed("L1", "bug", "d73a4a", Some("Fails")),
            listed("L1", "bug", "d73a4a", None),
        ] {
            assert_eq!(
                changed_labels(std::slice::from_ref(&label), &have),
                [&label]
            );
        }
    }

    #[test]
    fn both_labels_of_a_swap_are_changed() {
        let list = [
            listed("L1", "b", "ededed", None),
            listed("L2", "a", "ededed", None),
        ];
        let have = [
            stored("L1", "a", "ededed", None),
            stored("L2", "b", "ededed", None),
        ];

        assert_eq!(changed_labels(&list, &have), [&list[0], &list[1]]);
    }

    #[test]
    fn a_label_stored_with_an_old_and_the_new_name_is_changed_once() {
        let list = [listed("L1", "new", "ededed", None)];
        let have = [
            stored("L1", "new", "ededed", None),
            stored("L1", "old", "ededed", None),
            stored("L1", "older", "ededed", None),
        ];

        assert_eq!(changed_labels(&list, &have), [&list[0]]);
    }

    #[test]
    fn a_stored_label_without_an_id_or_not_in_the_list_is_left_alone() {
        let list = [listed("L1", "bug", "d73a4a", None)];
        let without_id = StoredLabel {
            id: None,
            name: "bug".to_owned(),
            color: None,
            description: None,
        };
        let have = [without_id, stored("L2", "gone", "ededed", None)];

        assert_eq!(changed_labels(&list, &have), NONE);
    }
}
