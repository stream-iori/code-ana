//! Compare complete, normalized declarations supplied by language workers.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Declaration {
    pub scope: Vec<String>,
    pub kind: String,
    pub name: String,
    pub header: String,
    pub line: u32,
}

pub struct DeclarationChange {
    pub change: &'static str,
    pub before: Option<Declaration>,
    pub after: Option<Declaration>,
}

type DeclarationGroups = BTreeMap<(Vec<String>, String, String), Vec<Declaration>>;

pub fn differences(before: Vec<Declaration>, after: Vec<Declaration>) -> Vec<DeclarationChange> {
    fn group(declarations: Vec<Declaration>) -> DeclarationGroups {
        let mut map = BTreeMap::<_, Vec<_>>::new();
        for declaration in declarations {
            map.entry((
                declaration.scope.clone(),
                declaration.kind.clone(),
                declaration.name.clone(),
            ))
            .or_default()
            .push(declaration);
        }
        map
    }
    let mut before = group(before);
    let mut after = group(after);
    let keys = before
        .keys()
        .chain(after.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut changes = Vec::new();
    for key in keys {
        let mut old = before.remove(&key).unwrap_or_default();
        let new = after.remove(&key).unwrap_or_default();
        // Match repeated headers once each, independent of line and source order.
        let mut matches = BTreeMap::<&str, Vec<usize>>::new();
        for (index, declaration) in new.iter().enumerate().rev() {
            matches.entry(&declaration.header).or_default().push(index);
        }
        let mut paired = vec![false; new.len()];
        old.retain(|d| {
            if let Some(index) = matches.get_mut(d.header.as_str()).and_then(Vec::pop) {
                paired[index] = true;
                false
            } else {
                true
            }
        });
        let mut new = new
            .into_iter()
            .zip(paired)
            .filter_map(|(d, paired)| (!paired).then_some(d))
            .collect::<Vec<_>>();
        if old.len() == 1 && new.len() == 1 {
            changes.push(DeclarationChange {
                change: "header_changed",
                before: old.pop(),
                after: new.pop(),
            });
        } else {
            changes.extend(old.into_iter().map(|before| DeclarationChange {
                change: "removed",
                before: Some(before),
                after: None,
            }));
            changes.extend(new.into_iter().map(|after| DeclarationChange {
                change: "added",
                before: None,
                after: Some(after),
            }));
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(scope: &str, header: &str, line: u32) -> Declaration {
        Declaration {
            scope: vec![scope.into()],
            kind: "method".into(),
            name: "f".into(),
            header: header.into(),
            line,
        }
    }

    #[test]
    fn lines_and_order_do_not_affect_matching() {
        assert!(
            differences(
                vec![item("C", "f()", 1), item("C", "f(int)", 2)],
                vec![item("C", "f(int)", 5), item("C", "f()", 7)]
            )
            .is_empty()
        );
    }

    #[test]
    fn repeated_headers_cancel_one_at_a_time() {
        let changes = differences(
            vec![item("C", "f()", 1), item("C", "f()", 2)],
            vec![item("C", "f()", 3), item("C", "f(int)", 4)],
        );
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].change, "header_changed");
        assert_eq!(changes[0].before.as_ref().unwrap().line, 2);
    }

    #[test]
    fn ambiguous_overloads_and_other_scopes_are_never_paired() {
        let changes = differences(
            vec![item("C", "f()", 1), item("C", "f(int)", 2)],
            vec![item("C", "f(long)", 3), item("D", "f()", 4)],
        );
        assert_eq!(
            changes.iter().map(|c| c.change).collect::<Vec<_>>(),
            ["removed", "removed", "added", "added"]
        );
    }
}
