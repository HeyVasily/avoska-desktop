//! The file tree of one folder: directories are loaded one level at a time when they are opened
//! and freed when they are closed. Only the rows on screen are ever turned into UI data.

use crate::changes::original;
use crate::display;
use crate::gen_ui::{Size, TreeNote, TreeRow};
use crate::selection::{Rules, is_expressible};
use crate::types::BrowseEntry;
use slint::{Model, ModelNotify, ModelTracker};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

type NodeId = u32;
const ROOT: NodeId = 0;

struct Node {
    name: Box<str>,
    parent: NodeId,
    depth: u16,
    size: u64,
    /// Not known to Syncthing, only to a rule: shown so that the rule can be removed.
    only_rule: bool,
    content: Content,
}

enum Content {
    File,
    Closed,
    /// Waits for the answer to the request with this number.
    Loading(u64),
    Open(Box<[NodeId]>),
    Failed,
}

/// What the caller has to do to open a directory.
#[derive(Debug, PartialEq, Eq)]
pub struct Load {
    pub prefix: String,
    pub request: u64,
}

#[derive(Default)]
struct Inner {
    nodes: Vec<Node>,
    free: Vec<NodeId>,
    rows: Vec<NodeId>,
    rules: Rules,
    escape: char,
    /// Why the checkboxes are disabled.
    read_only: bool,
    /// Requests for directories that stay as they are until the answer comes.
    reloads: HashMap<u64, NodeId>,
}

#[derive(Default)]
pub struct Tree {
    inner: RefCell<Inner>,
    /// Never repeated, also not after `clear`: a late answer must not reach another folder.
    requests: std::cell::Cell<u64>,
    notify: ModelNotify,
}

impl Inner {
    fn path(&self, mut id: NodeId) -> String {
        let mut names = Vec::new();
        while id != ROOT {
            let node = &self.nodes[id as usize];
            names.push(&*node.name);
            id = node.parent;
        }
        names.reverse();
        names.join("/")
    }

    fn add(&mut self, node: Node) -> NodeId {
        if let Some(id) = self.free.pop() {
            self.nodes[id as usize] = node;
            return id;
        }
        self.nodes.push(node);
        (self.nodes.len() - 1) as NodeId
    }

    /// Frees everything below the node and marks it with `content`.
    fn close(&mut self, id: NodeId, content: Content) {
        let old = std::mem::replace(&mut self.nodes[id as usize].content, content);
        self.reloads.retain(|_, reloading| *reloading != id);
        let mut pending = vec![old];
        while let Some(content) = pending.pop() {
            let Content::Open(children) = content else { continue };
            for child in children {
                let node = &mut self.nodes[child as usize];
                node.name = Box::default();
                let content = std::mem::replace(&mut node.content, Content::File);
                if matches!(content, Content::Open(_)) {
                    self.reloads.retain(|_, reloading| *reloading != child);
                }
                pending.push(content);
                self.free.push(child);
            }
        }
    }

    /// Gives the memory of a big folder back when only the root is left.
    fn trim(&mut self) {
        if self.free.len() + 1 == self.nodes.len() {
            self.nodes.truncate(1);
            self.nodes.shrink_to_fit();
            self.free = Vec::new();
        }
    }

    /// Fills the directory. An entry that was there before keeps its node, and with it what is
    /// open below.
    fn open(&mut self, id: NodeId, entries: Vec<BrowseEntry>) {
        let depth = if id == ROOT { 0 } else { self.nodes[id as usize].depth + 1 };
        let missing = self.missing(id, &entries);
        let mut known = HashMap::new();
        if let Content::Open(old) = &self.nodes[id as usize].content {
            for child in old {
                let node = &self.nodes[*child as usize];
                let is_dir = !matches!(node.content, Content::File);
                known.insert((node.name.clone(), is_dir, node.only_rule), *child);
            }
        }
        let mut children = Vec::with_capacity(entries.len() + missing.len());
        let entries = entries.into_iter().map(|entry| (entry, false));
        for (entry, only_rule) in entries.chain(missing.into_iter().map(|entry| (entry, true))) {
            let key = (entry.name.into_boxed_str(), entry.is_dir, only_rule);
            if let Some(child) = known.remove(&key) {
                self.nodes[child as usize].size = entry.size;
                children.push(child);
                continue;
            }
            children.push(self.add(Node {
                name: key.0,
                parent: id,
                depth,
                size: entry.size,
                only_rule,
                content: if entry.is_dir { Content::Closed } else { Content::File },
            }));
        }
        self.nodes[id as usize].content = Content::Open(children.into());
        for child in known.into_values() {
            self.close(child, Content::File);
            self.nodes[child as usize].name = Box::default();
            self.free.push(child);
        }
        self.trim();
    }

    /// Entries for rules right below the directory that have none in the answer.
    fn missing(&self, id: NodeId, entries: &[BrowseEntry]) -> Vec<BrowseEntry> {
        let path = self.path(id);
        let mut rules = self.rules.below(&path).peekable();
        if rules.peek().is_none() {
            return Vec::new();
        }
        let known: HashSet<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        let mut missing: Vec<BrowseEntry> = Vec::new();
        for rule in rules {
            let (name, is_dir) =
                rule.split_once('/').map_or((rule, false), |(name, _)| (name, true));
            if known.contains(name) {
                continue;
            }
            match missing.iter_mut().find(|entry| entry.name == name) {
                Some(entry) => entry.is_dir |= is_dir,
                None => missing.push(BrowseEntry { name: name.into(), size: 0, is_dir }),
            }
        }
        missing
    }

    fn rebuild_rows(&mut self) {
        let mut rows = std::mem::take(&mut self.rows);
        rows.clear();
        let mut pending = vec![ROOT];
        while let Some(id) = pending.pop() {
            if id != ROOT {
                rows.push(id);
            }
            if let Content::Open(children) = &self.nodes[id as usize].content {
                pending.extend(children.iter().rev());
            }
        }
        rows.shrink_to_fit();
        self.rows = rows;
    }

    fn row(&self, row: usize) -> Option<TreeRow> {
        let id = *self.rows.get(row)?;
        let node = &self.nodes[id as usize];
        let path = self.path(id);
        let expressible = is_expressible(&path, self.escape);
        let note = match node.content {
            Content::Failed => TreeNote::Failed,
            _ if !expressible => TreeNote::UnusableName,
            _ if node.only_rule => TreeNote::NotElsewhere,
            Content::File if original(&node.name).is_some() => TreeNote::ConflictCopy,
            _ => TreeNote::None,
        };
        let has_size = matches!(node.content, Content::File) && !node.only_rule;
        Some(TreeRow {
            name: display::line(&node.name).into(),
            depth: node.depth.into(),
            is_dir: !matches!(node.content, Content::File),
            expanded: matches!(node.content, Content::Open(_)),
            loading: matches!(node.content, Content::Loading(_)),
            check: match (self.rules.is_mixed(&path), self.rules.is_included(&path)) {
                (true, _) => 2,
                (false, included) => included.into(),
            },
            enabled: expressible && !self.read_only,
            note,
            has_size,
            size: if has_size { size(node.size) } else { Size::default() },
        })
    }
}

impl Tree {
    /// Empties the tree and starts to load the top level of a folder.
    pub fn start(&self, rules: Rules, escape: char, read_only: bool) -> Load {
        self.clear();
        let mut inner = self.inner.borrow_mut();
        inner.rules = rules;
        inner.escape = escape;
        inner.read_only = read_only;
        inner.nodes.push(Node {
            name: Box::default(),
            parent: ROOT,
            depth: 0,
            size: 0,
            only_rule: false,
            content: Content::Loading(self.next_request()),
        });
        Load { prefix: String::new(), request: self.requests.get() }
    }

    /// Loads the top level and all open directories again, and those that could not be loaded.
    /// What is shown stays until the answers are there. Nothing while such requests are under way.
    pub fn reload(&self) -> Vec<Load> {
        if !self.is_started() || self.is_reloading() {
            return Vec::new();
        }
        let mut inner = self.inner.borrow_mut();
        let ids: Vec<NodeId> = std::iter::once(ROOT).chain(inner.rows.iter().copied()).collect();
        let mut loads = Vec::new();
        for id in ids {
            let node = &inner.nodes[id as usize];
            let failed = matches!(node.content, Content::Failed);
            if node.only_rule || !(failed || matches!(node.content, Content::Open(_))) {
                continue;
            }
            let request = self.next_request();
            if failed {
                inner.nodes[id as usize].content = Content::Loading(request);
            } else {
                inner.reloads.insert(request, id);
            }
            loads.push(Load { prefix: inner.path(id), request });
        }
        drop(inner);
        self.notify.reset();
        loads
    }

    /// Whether a folder is shown, in whatever state its top level is.
    pub fn is_started(&self) -> bool {
        !self.inner.borrow().nodes.is_empty()
    }

    /// Whether the top level is being loaded or anything is being loaded again.
    pub fn is_reloading(&self) -> bool {
        let inner = self.inner.borrow();
        let root = inner.nodes.first().map(|root| &root.content);
        !inner.reloads.is_empty() || matches!(root, Some(Content::Loading(_)))
    }

    /// Whether the top level was loaded and Syncthing knew nothing in it.
    pub fn root_is_empty(&self) -> bool {
        let inner = self.inner.borrow();
        match inner.nodes.first().map(|root| &root.content) {
            Some(Content::Open(all)) => all.iter().all(|id| inner.nodes[*id as usize].only_rule),
            _ => false,
        }
    }

    pub fn clear(&self) {
        *self.inner.borrow_mut() = Inner::default();
        self.notify.reset();
    }

    fn next_request(&self) -> u64 {
        self.requests.set(self.requests.get() + 1);
        self.requests.get()
    }

    /// Opens or closes the directory in the row; a returned request has to be sent.
    pub fn toggle_expand(&self, row: usize) -> Option<Load> {
        let mut inner = self.inner.borrow_mut();
        let id = *inner.rows.get(row)?;
        let node = &inner.nodes[id as usize];
        let (only_rule, was_open) = match node.content {
            Content::File => return None,
            Content::Open(_) | Content::Loading(_) => (node.only_rule, true),
            Content::Closed | Content::Failed => (node.only_rule, false),
        };
        let mut load = None;
        if was_open {
            inner.close(id, Content::Closed);
            inner.trim();
        } else if only_rule {
            inner.open(id, Vec::new());
        } else {
            let request = self.next_request();
            inner.nodes[id as usize].content = Content::Loading(request);
            load = Some(Load { prefix: inner.path(id), request });
            drop(inner);
            self.notify.row_changed(row);
            return load;
        }
        inner.rebuild_rows();
        drop(inner);
        self.notify.reset();
        load.take()
    }

    /// Puts the answer into the tree, unless the directory was closed meanwhile. Returns where
    /// the row `current` is now.
    pub fn loaded(
        &self,
        request: u64,
        answer: Result<Vec<BrowseEntry>, ()>,
        current: usize,
    ) -> Option<usize> {
        let mut inner = self.inner.borrow_mut();
        let waiting =
            |node: &Node| matches!(node.content, Content::Loading(number) if number == request);
        let id = match inner.reloads.remove(&request) {
            Some(id) => id,
            None => inner.nodes.iter().position(waiting)? as NodeId,
        };
        let current_node = inner.rows.get(current).copied();
        match answer {
            Ok(entries) => inner.open(id, entries),
            // The old content stays when only the update has failed.
            Err(()) if matches!(inner.nodes[id as usize].content, Content::Open(_)) => {}
            Err(()) => inner.nodes[id as usize].content = Content::Failed,
        }
        inner.rebuild_rows();
        let moved = current_node.and_then(|id| inner.rows.iter().position(|row| *row == id));
        drop(inner);
        self.notify.reset();
        Some(moved.unwrap_or(0))
    }

    /// The same rows with other checkboxes. A reset would make new rows out of all that are in
    /// view, and a screen reader would lose its place.
    fn checks_changed(&self) {
        let rows = self.inner.borrow().rows.len();
        for row in 0..rows {
            self.notify.row_changed(row);
        }
    }

    /// Changes the selection of the row. A partly selected directory becomes selected.
    pub fn toggle_check(&self, row: usize) -> bool {
        let Some(current) = self.row_data(row).filter(|row| row.enabled) else { return false };
        let mut inner = self.inner.borrow_mut();
        let path = inner.path(inner.rows[row]);
        inner.rules.set(&path, current.check != 1);
        drop(inner);
        self.checks_changed();
        true
    }

    pub fn set_rules(&self, rules: Rules, escape: char, read_only: bool) {
        let mut inner = self.inner.borrow_mut();
        inner.rules = rules;
        inner.escape = escape;
        inner.read_only = read_only;
        drop(inner);
        self.checks_changed();
    }

    pub fn rules(&self) -> Rules {
        self.inner.borrow().rules.clone()
    }

    /// Whether the top level is loaded.
    pub fn is_open(&self) -> bool {
        matches!(self.inner.borrow().nodes.first(), Some(Node { content: Content::Open(_), .. }))
    }

    pub fn root_has_failed(&self) -> bool {
        matches!(self.inner.borrow().nodes.first(), Some(Node { content: Content::Failed, .. }))
    }

    /// The row of the directory that contains the row, or -1 at the top level.
    pub fn parent_row(&self, row: usize) -> i32 {
        let inner = self.inner.borrow();
        let Some(id) = inner.rows.get(row) else { return -1 };
        let parent = inner.nodes[*id as usize].parent;
        inner.rows[..row].iter().rposition(|id| *id == parent).map_or(-1, |row| row as i32)
    }
}

impl Model for Tree {
    type Data = TreeRow;

    fn row_count(&self) -> usize {
        self.inner.borrow().rows.len()
    }

    fn row_data(&self, row: usize) -> Option<TreeRow> {
        self.inner.borrow().row(row)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Three digits and the unit; a KB has 1000 bytes.
pub fn size(bytes: u64) -> Size {
    let mut value = bytes as f64;
    let mut unit = 0;
    // 999.5 would be shown as 1000.
    while value >= 999.5 && unit < 4 {
        value /= 1000.0;
        unit += 1;
    }
    let scale = if unit == 0 || value >= 99.95 {
        1.0
    } else if value >= 9.995 {
        10.0
    } else {
        100.0
    };
    Size { value: ((value * scale).round() / scale) as f32, unit }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool) -> BrowseEntry {
        BrowseEntry { name: name.into(), size: 1, is_dir }
    }

    fn names(tree: &Tree) -> Vec<String> {
        let rows = (0..tree.row_count()).map(|row| tree.row_data(row).unwrap());
        rows.map(|row| format!("{}{}", " ".repeat(row.depth as usize), row.name)).collect()
    }

    fn tree(rules: Rules) -> Tree {
        let tree = Tree::default();
        let load = tree.start(rules, '\\', false);
        assert_eq!(load.prefix, "");
        tree.loaded(
            load.request,
            Ok(vec![entry("a", true), entry("b", true), entry("f", false)]),
            0,
        );
        tree
    }

    #[test]
    fn directories_open_and_close() {
        let tree = tree(Rules::default());
        let load = tree.toggle_expand(0).unwrap();
        assert_eq!(load.prefix, "a");
        assert!(tree.row_data(0).unwrap().loading);
        // The keyboard is on "b", which moves down when "a" is filled.
        let current = tree.loaded(load.request, Ok(vec![entry("x", true)]), 1);
        assert_eq!(current, Some(2));
        assert_eq!(names(&tree), ["a", " x", "b", "f"]);
        assert_eq!((tree.parent_row(1), tree.parent_row(2)), (0, -1));
        assert_eq!(tree.toggle_expand(1).unwrap().prefix, "a/x");
        assert_eq!(tree.toggle_expand(0), None);
        assert_eq!(names(&tree), ["a", "b", "f"]);
        assert_eq!(tree.inner.borrow().free.len(), 1);
    }

    #[test]
    fn late_answers_are_dropped() {
        let tree = tree(Rules::default());
        let load = tree.toggle_expand(0).unwrap();
        tree.toggle_expand(0);
        assert_eq!(tree.loaded(load.request, Ok(vec![entry("x", false)]), 0), None);
        let load = tree.toggle_expand(0).unwrap();
        tree.start(Rules::default(), '\\', false);
        assert_eq!(tree.loaded(load.request, Ok(vec![entry("x", false)]), 0), None);
        assert_eq!(tree.row_count(), 0);
    }

    #[test]
    fn failed_directory_can_be_opened_again() {
        let tree = tree(Rules::default());
        let load = tree.toggle_expand(0).unwrap();
        tree.loaded(load.request, Err(()), 0);
        assert_ne!(tree.row_data(0).unwrap().note, TreeNote::None);
        assert!(tree.toggle_expand(0).is_some());
    }

    #[test]
    fn checks_follow_the_rules() {
        let tree = tree(Rules::default());
        let load = tree.toggle_expand(0).unwrap();
        tree.loaded(load.request, Ok(vec![entry("x", false), entry("y", false)]), 0);
        let checks =
            |tree: &Tree| (0..4).map(|row| tree.row_data(row).unwrap().check).collect::<Vec<_>>();
        tree.toggle_check(1);
        assert_eq!(checks(&tree), [2, 0, 1, 1]);
        tree.toggle_check(0);
        assert_eq!(checks(&tree), [1, 1, 1, 1]);
        tree.toggle_check(0);
        assert_eq!(checks(&tree), [0, 0, 0, 1]);
    }

    #[test]
    fn rules_without_an_entry_stay_reachable() {
        let mut rules = Rules::default();
        rules.set("gone/deep/file", false);
        rules.set("lost", false);
        rules.set("a/known", false);
        let tree = tree(rules);
        assert_eq!(names(&tree), ["a", "b", "f", "gone", "lost"]);
        assert_eq!(tree.toggle_expand(3), None);
        assert_eq!(tree.toggle_expand(4), None);
        assert_eq!(names(&tree), ["a", "b", "f", "gone", " deep", "  file", "lost"]);
        assert!(tree.toggle_check(5));
        assert!(tree.rules().is_included("gone/deep/file"));
    }

    #[test]
    fn unusable_names_and_read_only_folders_have_no_working_checkbox() {
        let tree = Tree::default();
        let load = tree.start(Rules::default(), '\\', false);
        tree.loaded(load.request, Ok(vec![entry("trailing ", false), entry("ok", false)]), 0);
        assert!(!tree.toggle_check(0));
        assert_ne!(tree.row_data(0).unwrap().note, TreeNote::None);
        tree.set_rules(Rules::default(), '\\', true);
        assert!(!tree.toggle_check(1));
        assert!(tree.rules().is_empty());
    }

    #[test]
    fn sizes() {
        let shown = |bytes| {
            let size = size(bytes);
            (size.value, size.unit)
        };
        assert_eq!(shown(0), (0.0, 0));
        assert_eq!(shown(999), (999.0, 0));
        assert_eq!(shown(1536), (1.54, 1));
        assert_eq!(shown(48_260_000_000), (48.3, 3));
        assert_eq!(shown(999_600), (1.0, 2));
        assert_eq!(shown(1 << 60), (1_152_922.0, 4));
    }
}
