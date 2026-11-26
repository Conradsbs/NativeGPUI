use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui::SharedString;

use super::{SidebarIcon, SidebarItem};

fn key_of(parent: Option<u64>, id: &str, occurrence: usize) -> u64 {
    let mut hasher = DefaultHasher::new();
    parent.hash(&mut hasher);
    id.hash(&mut hasher);
    if occurrence > 0 {
        occurrence.hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) struct Node {
    pub(super) key: u64,
    pub(super) id: SharedString,
    pub(super) title: SharedString,
    pub(super) icon: Option<SidebarIcon>,
    pub(super) badge: Option<i64>,
    pub(super) progress: Option<f64>,
    pub(super) eject: bool,
    pub(super) drops: bool,
    pub(super) muted: bool,
    pub(super) group: bool,
    pub(super) parent: Option<usize>,
    pub(super) children: Vec<usize>,
}

fn progress_bucket(progress: Option<f64>) -> Option<i16> {
    progress.map(|p| {
        if p < 0.0 {
            -1
        } else {
            (p.clamp(0.0, 1.0) * 100.0).round() as i16
        }
    })
}

impl Node {
    pub(super) fn content(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.title.hash(&mut hasher);
        self.icon.hash(&mut hasher);
        self.badge.hash(&mut hasher);
        progress_bucket(self.progress).hash(&mut hasher);
        self.eject.hash(&mut hasher);
        self.drops.hash(&mut hasher);
        self.muted.hash(&mut hasher);
        self.group.hash(&mut hasher);
        self.children.is_empty().hash(&mut hasher);
        hasher.finish()
    }
}

#[derive(Default)]
pub(super) struct Model {
    pub(super) nodes: Vec<Node>,
    pub(super) roots: Vec<usize>,
    by_key: HashMap<u64, usize>,
    by_id: HashMap<SharedString, Vec<u64>>,
}

impl Model {
    pub(super) fn build(items: &[SidebarItem]) -> Self {
        let mut model = Model::default();
        model.roots = model.push_all(items, None);
        model
    }

    fn push_all(&mut self, items: &[SidebarItem], parent: Option<usize>) -> Vec<usize> {
        let parent_key = parent.map(|p| self.nodes[p].key);
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let index = self.nodes.len();
            // Scope keys by parent so the same logical id in two groups (e.g. Favorites
            // and Locations) gets distinct NSOutlineView items and never corrupts AppKit.
            let mut occurrence = 0usize;
            let mut key = key_of(parent_key, &item.id, occurrence);
            while self.by_key.contains_key(&key) {
                occurrence += 1;
                key = key_of(parent_key, &item.id, occurrence);
            }
            self.nodes.push(Node {
                key,
                id: item.id.clone(),
                title: item.title.clone(),
                icon: item.icon.clone(),
                badge: item.badge,
                progress: item.progress,
                eject: item.eject,
                drops: item.drops,
                muted: item.muted,
                group: item.group,
                parent,
                children: Vec::new(),
            });
            self.by_key.insert(key, index);
            self.by_id.entry(item.id.clone()).or_default().push(key);
            let children = self.push_all(&item.children, Some(index));
            self.nodes[index].children = children;
            out.push(index);
        }
        out
    }

    pub(super) fn node(&self, key: u64) -> Option<&Node> {
        self.by_key.get(&key).map(|&i| &self.nodes[i])
    }

    pub(super) fn children_of(&self, parent: Option<u64>) -> &[usize] {
        match parent {
            None => &self.roots,
            Some(key) => self
                .node(key)
                .map(|node| node.children.as_slice())
                .unwrap_or_default(),
        }
    }

    pub(super) fn child_keys(&self, parent: Option<u64>) -> impl Iterator<Item = u64> + '_ {
        self.children_of(parent).iter().map(|&i| self.nodes[i].key)
    }

    pub(super) fn parent_key(&self, key: u64) -> Option<u64> {
        self.node(key)?.parent.map(|p| self.nodes[p].key)
    }

    pub(super) fn move_child(&mut self, parent: Option<u64>, from: usize, to: usize) -> bool {
        let list = match parent {
            None => &mut self.roots,
            Some(key) => match self.by_key.get(&key) {
                Some(&index) => &mut self.nodes[index].children,
                None => return false,
            },
        };
        if from >= list.len() || to >= list.len() {
            return false;
        }
        let moved = list.remove(from);
        list.insert(to, moved);
        true
    }

    pub(super) fn preorder(&self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<usize> = self.roots.iter().rev().copied().collect();
        while let Some(index) = stack.pop() {
            out.push(self.nodes[index].key);
            stack.extend(self.nodes[index].children.iter().rev());
        }
        out
    }

    pub(super) fn id_for(&self, key: u64) -> Option<SharedString> {
        self.node(key).map(|n| n.id.clone())
    }

    pub(super) fn key_for_id(&self, id: &str) -> Option<u64> {
        self.by_id.get(id)?.first().copied()
    }

    pub(super) fn keys_for_id(&self, id: &str) -> &[u64] {
        self.by_id.get(id).map_or(&[], Vec::as_slice)
    }

    pub(super) fn contains_key(&self, key: u64) -> bool {
        self.by_key.contains_key(&key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chrome::sidebar::diff::{Plan, plan_diff};
    use crate::chrome::sidebar::{sidebar_group, sidebar_item};

    #[test]
    fn duplicate_ids_in_different_groups_get_distinct_keys() {
        let items = vec![
            sidebar_group("g-favorites", "Favorites").children([sidebar_item("/Users/me", "me")]),
            sidebar_group("g-locations", "Locations").children([sidebar_item("/Users/me", "me")]),
        ];
        let model = Model::build(&items);
        let keys = model.keys_for_id("/Users/me");
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        assert!(model.node(keys[0]).is_some());
        assert!(model.node(keys[1]).is_some());
    }

    #[test]
    fn plan_diff_keeps_content_changes_alongside_structural_edits() {
        let old = Model::build(&[sidebar_group("g-fav", "Favorites").children([
            sidebar_item("a", "Alpha").icon(SidebarIcon::Symbol("folder".into())),
            sidebar_item("b", "Beta"),
        ])]);
        let new = Model::build(&[sidebar_group("g-fav", "Favorites").children([
            sidebar_item("a", "Alpha").icon(SidebarIcon::Symbol("star".into())),
            sidebar_item("b", "Beta"),
            sidebar_item("c", "Gamma"),
        ])]);
        let a_key = new.key_for_id("a").unwrap();
        match plan_diff(&old, &new) {
            Plan::Structural { content, .. } => {
                assert!(
                    content.contains(&a_key),
                    "surviving node whose icon changed must be reloaded alongside structural edits"
                );
            }
            _ => panic!("expected Plan::Structural"),
        }
    }
}
