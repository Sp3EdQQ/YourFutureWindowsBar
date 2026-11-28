//! App groups on the dock: apps dropped onto one another share one button, collapsed, with a
//! count badge; its flyout lists them (after opentaskbar's DockAppGroup, which forms groups from a
//! menu; here a drag held over another button forms one). Groups live in the apps widget's config
//! (`groups`), their members by their key in the dock's own order (`order`), where the group takes
//! the place of the button it was formed on.

use serde::{Deserialize, Serialize};

/// What marks a group's key in the dock's order.
pub const PREFIX: &str = "group:";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppGroup {
    pub id: String,
    /// Order keys of the apps in it, in the order the flyout lists them.
    pub members: Vec<String>,
}

pub fn group_key(id: &str) -> String {
    format!("{PREFIX}{id}")
}

/// The group a key names, if it is a group's.
fn group_index(groups: &[AppGroup], key: &str) -> Option<usize> {
    let id = key.strip_prefix(PREFIX)?;
    groups.iter().position(|g| g.id == id)
}

/// The group an app is in.
pub fn group_of<'a>(groups: &'a [AppGroup], member: &str) -> Option<&'a AppGroup> {
    groups.iter().find(|g| g.members.iter().any(|m| m == member))
}

/// One button of the row: an app (its index in the list), or a group with the indexes of its
/// apps that are on the dock now.
#[derive(Clone, Debug, PartialEq)]
pub enum Slot {
    One(usize),
    Group(usize, Vec<usize>),
}

/// The row's buttons from the apps' keys: each group with two or more of its apps here takes the
/// place of the first of them; with fewer, its app stands alone.
pub fn collapse(keys: &[String], groups: &[AppGroup]) -> Vec<Slot> {
    let present = |g: &AppGroup| -> Vec<usize> {
        g.members
            .iter()
            .filter_map(|m| keys.iter().position(|k| k == m))
            .collect()
    };
    let shown: Vec<(usize, Vec<usize>)> = groups
        .iter()
        .enumerate()
        .map(|(i, g)| (i, present(g)))
        .filter(|(_, members)| members.len() >= 2)
        .collect();
    let mut slots = Vec::new();
    for i in 0..keys.len() {
        match shown.iter().find(|(_, members)| members.contains(&i)) {
            Some((g, members)) => {
                if members.iter().min() == Some(&i) {
                    slots.push(Slot::Group(*g, members.clone()));
                }
            }
            None => slots.push(Slot::One(i)),
        }
    }
    slots
}

fn members_of(groups: &[AppGroup], key: &str) -> Vec<String> {
    match group_index(groups, key) {
        Some(i) => groups[i].members.clone(),
        None => vec![key.to_string()],
    }
}

/// `source` (an app's key or a group's) dropped and held on `target`: one group of both, where
/// `target` was in `order` (the dock's order as shown). A group dropped on another joins it.
/// Returns the new groups and order.
pub fn join(
    groups: &[AppGroup],
    order: &[String],
    source: &str,
    target: &str,
    new_id: &str,
) -> (Vec<AppGroup>, Vec<String>) {
    let mut groups = groups.to_vec();
    if source == target {
        return (groups, order.to_vec());
    }
    let mut members = members_of(&groups, target);
    for m in members_of(&groups, source) {
        if !members.contains(&m) {
            members.push(m);
        }
    }
    // An app leaves any other group it was in.
    for g in groups.iter_mut() {
        g.members.retain(|m| !members.contains(m));
    }
    let id = target
        .strip_prefix(PREFIX)
        .filter(|id| groups.iter().any(|g| &g.id == id))
        .unwrap_or(new_id)
        .to_string();
    let key = group_key(&id);
    let source_group = group_index(&groups, source).map(|i| groups[i].id.clone());
    groups.retain(|g| !g.members.is_empty() || g.id == id);
    if let Some(sid) = source_group.filter(|s| *s != id) {
        groups.retain(|g| g.id != sid);
    }
    match groups.iter_mut().find(|g| g.id == id) {
        Some(g) => g.members = members.clone(),
        None => groups.push(AppGroup {
            id: id.clone(),
            members: members.clone(),
        }),
    }
    let mut order: Vec<String> = order.to_vec();
    match order.iter().position(|k| k == target) {
        Some(at) => order[at] = key.clone(),
        None => order.push(key.clone()),
    }
    order.retain(|k| k == &key || (k != source && !members.contains(k)));
    order.dedup();
    (groups, order)
}

/// The group's apps back on the dock one by one, where the group was.
pub fn ungroup(groups: &[AppGroup], order: &[String], id: &str) -> (Vec<AppGroup>, Vec<String>) {
    let key = group_key(id);
    let members = groups
        .iter()
        .find(|g| g.id == id)
        .map(|g| g.members.clone())
        .unwrap_or_default();
    let mut out = Vec::new();
    for k in order {
        if *k == key {
            out.extend(members.iter().cloned());
        } else if !members.contains(k) {
            out.push(k.clone());
        }
    }
    let groups = groups.iter().filter(|g| g.id != id).cloned().collect();
    (groups, out)
}

/// One app out of its group, right after it; a group left with one app is no group.
pub fn remove_member(groups: &[AppGroup], order: &[String], member: &str) -> (Vec<AppGroup>, Vec<String>) {
    let Some(group) = group_of(groups, member).cloned() else {
        return (groups.to_vec(), order.to_vec());
    };
    if group.members.len() <= 2 {
        return ungroup(groups, order, &group.id);
    }
    let key = group_key(&group.id);
    let groups = groups
        .iter()
        .map(|g| {
            let mut g = g.clone();
            if g.id == group.id {
                g.members.retain(|m| m != member);
            }
            g
        })
        .collect();
    let mut order: Vec<String> = order.iter().filter(|k| *k != member).cloned().collect();
    match order.iter().position(|k| *k == key) {
        Some(at) => order.insert(at + 1, member.to_string()),
        None => order.push(member.to_string()),
    }
    (groups, order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn group(id: &str, members: &[&str]) -> AppGroup {
        AppGroup {
            id: id.into(),
            members: keys(members),
        }
    }

    #[test]
    fn a_group_takes_the_place_of_its_first_app() {
        let row = keys(&["a", "b", "c", "d"]);
        let groups = vec![group("g", &["d", "b"])];
        assert_eq!(
            collapse(&row, &groups),
            vec![Slot::One(0), Slot::Group(0, vec![3, 1]), Slot::One(2)]
        );
        // Only one of its apps here: that app stands alone.
        let row = keys(&["a", "b"]);
        assert_eq!(collapse(&row, &groups), vec![Slot::One(0), Slot::One(1)]);
    }

    #[test]
    fn dropping_an_app_on_another_groups_them_there() {
        let order = keys(&["a", "b", "c"]);
        let (groups, order) = join(&[], &order, "c", "a", "n1");
        assert_eq!(groups, vec![group("n1", &["a", "c"])]);
        assert_eq!(order, keys(&["group:n1", "b"]));
        // A third app joins the group; a group dropped on an app takes it in.
        let (groups, order) = join(&groups, &order, "b", "group:n1", "n2");
        assert_eq!(groups, vec![group("n1", &["a", "c", "b"])]);
        assert_eq!(order, keys(&["group:n1"]));
        let (groups, order) = join(&groups, &keys(&["x", "group:n1"]), "group:n1", "x", "n3");
        assert_eq!(groups, vec![group("n3", &["x", "a", "c", "b"])]);
        assert_eq!(order, keys(&["group:n3"]));
    }

    #[test]
    fn an_app_moves_from_one_group_to_another() {
        let groups = vec![group("g1", &["a", "b", "c"]), group("g2", &["x", "y"])];
        let order = keys(&["group:g1", "group:g2"]);
        let (groups, order) = join(&groups, &order, "c", "group:g2", "n");
        assert_eq!(groups, vec![group("g1", &["a", "b"]), group("g2", &["x", "y", "c"])]);
        assert_eq!(order, keys(&["group:g1", "group:g2"]));
        assert_eq!(join(&groups, &order, "a", "a", "n"), (groups.clone(), order.clone()));
    }

    #[test]
    fn ungrouping_puts_the_apps_back_in_place() {
        let groups = vec![group("g", &["a", "c"])];
        let (left, order) = ungroup(&groups, &keys(&["x", "group:g", "y"]), "g");
        assert!(left.is_empty());
        assert_eq!(order, keys(&["x", "a", "c", "y"]));
        // Leaving a group of three: right after it; of two: no group left.
        let groups = vec![group("g", &["a", "b", "c"])];
        let (groups, order) = remove_member(&groups, &keys(&["group:g", "y"]), "b");
        assert_eq!(groups, vec![group("g", &["a", "c"])]);
        assert_eq!(order, keys(&["group:g", "b", "y"]));
        let (groups, order) = remove_member(&groups, &order, "a");
        assert!(groups.is_empty());
        assert_eq!(order, keys(&["a", "c", "b", "y"]));
    }
}
