//! The accessibility tree (#671): one node model for both platforms, and the logic around it.
//!
//! The readers differ: Android's are `uiautomator dump` (`uiautomator.rs`) and simee's own
//! UiAutomation server (`wire.rs`, #2104), iOS's is the
//! AccessibilityPlatformTranslation tree the simulator service answers (`ax.rs`). Each converts
//! into [`A11yNode`], so the API, the CLI and the inspector see one schema. A field a platform
//! can't fill is `None` (JSON null); `docs/api.md` "a11y_tree" says which.
//!
//! Everything here is pure: reading order and ids ([`finish`]), hit-testing ([`hit`]), trimming a
//! tree to a node budget deepest first ([`trim`]), the interactive-only filter and the flat form.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod ax;
pub mod ios_ax;
pub mod uiautomator;
pub mod watch;
pub mod wire;

/// A box in `screen` pixels, the space `tap` takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Bounds {
    /// The box between two corners (right and bottom exclusive).
    pub fn from_corners(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { x: left, y: top, width: right.saturating_sub(left).max(0), height: bottom.saturating_sub(top).max(0) }
    }

    /// The pixel `tap` hits to activate the element: the middle of the box.
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    /// Whether the pixel is inside (the right and bottom edges aren't).
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.width > 0 && self.height > 0 && x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    pub fn area(&self) -> i64 {
        i64::from(self.width) * i64::from(self.height)
    }
}

/// What an element is, in terms both platforms share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Application,
    Group,
    Button,
    Text,
    Image,
    TextField,
    Switch,
    Checkbox,
    Radio,
    Slider,
    Heading,
    Link,
    List,
    ListItem,
    Tab,
    ScrollView,
    Web,
    Other,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Application => "application",
            Role::Group => "group",
            Role::Button => "button",
            Role::Text => "text",
            Role::Image => "image",
            Role::TextField => "text_field",
            Role::Switch => "switch",
            Role::Checkbox => "checkbox",
            Role::Radio => "radio",
            Role::Slider => "slider",
            Role::Heading => "heading",
            Role::Link => "link",
            Role::List => "list",
            Role::ListItem => "list_item",
            Role::Tab => "tab",
            Role::ScrollView => "scroll_view",
            Role::Web => "web",
            Role::Other => "other",
        }
    }

    /// Roles a person operates (a control), whatever its actions say.
    pub fn is_control(self) -> bool {
        matches!(self, Role::Button | Role::TextField | Role::Switch | Role::Checkbox | Role::Radio | Role::Slider | Role::Link | Role::Tab)
    }
}

/// One element of the screen's accessibility tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct A11yNode {
    /// The element's path in the tree as read: `0`, `0.2`, `0.2.1`. Stable for one tree, and
    /// kept when [`trim`] or a filter removes other nodes.
    pub id: String,
    pub role: Role,
    pub label: Option<String>,
    pub value: Option<String>,
    pub hint: Option<String>,
    /// The developer's identifier (Android's `resource-id`, iOS's `accessibilityIdentifier`).
    pub identifier: Option<String>,
    /// Null when the platform gave the element no box.
    pub bounds: Option<Bounds>,
    pub enabled: Option<bool>,
    pub focusable: Option<bool>,
    /// Input focus.
    pub focused: Option<bool>,
    pub selected: Option<bool>,
    /// A switch, checkbox or radio's state; null for an element that has none.
    pub checked: Option<bool>,
    /// Null where the platform doesn't say (uiautomator's dump has no heading flag).
    pub heading: Option<bool>,
    /// What the element does when asked: `click`, `long_click`, `scroll`, `press`, `increment`...
    pub actions: Vec<String>,
    /// Position in reading order, from 0 over the whole tree.
    pub order: u32,
    /// The platform's own fields (class, resource-id, package, AX role and subrole...).
    #[serde(default)]
    pub native: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<A11yNode>,
}

impl A11yNode {
    /// A node with only a role; readers fill the rest.
    pub fn new(role: Role) -> Self {
        Self {
            id: String::new(),
            role,
            label: None,
            value: None,
            hint: None,
            identifier: None,
            bounds: None,
            enabled: None,
            focusable: None,
            focused: None,
            selected: None,
            checked: None,
            heading: None,
            actions: Vec::new(),
            order: 0,
            native: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    /// Whether a person can operate the element: a control role, or an action it answers to.
    pub fn is_interactive(&self) -> bool {
        self.role.is_control() || !self.actions.is_empty()
    }

    /// The node without its children.
    pub fn without_children(&self) -> A11yNode {
        A11yNode { children: Vec::new(), ..self.clone() }
    }

    /// Nodes in this subtree, itself included.
    pub fn count(&self) -> usize {
        1 + self.children.iter().map(A11yNode::count).sum::<usize>()
    }
}

/// Puts a freshly read tree in reading order and numbers it.
///
/// `sort` orders siblings top to bottom then left to right, which is how Android's own traversal
/// orders a view group's children (uiautomator lists them in view order); iOS already answers in
/// its accessibility order, so its reader keeps it. Ids are paths, and `order` counts the pre-order
/// walk (a container before its children).
pub fn finish(root: &mut A11yNode, sort: bool) {
    if sort {
        sort_siblings(root);
    }
    let mut next = 0;
    number(root, "0".to_string(), &mut next);
}

/// [`finish`] for a root whose children are windows in stacking order (bottom first): each
/// window's tree is put in reading order, the windows keep theirs, so a later window stays on top.
pub fn finish_windows(root: &mut A11yNode) {
    for window in &mut root.children {
        sort_siblings(window);
    }
    let mut next = 0;
    number(root, "0".to_string(), &mut next);
}

fn sort_siblings(node: &mut A11yNode) {
    // A stable sort, so ties keep the order they were read in; a level with an element that has
    // no box stays as read, since there is nothing to place it by.
    if node.children.iter().all(|c| c.bounds.is_some()) {
        node.children.sort_by_key(|c| c.bounds.map_or((0, 0), |b| (b.y, b.x)));
    }
    for child in &mut node.children {
        sort_siblings(child);
    }
}

fn number(node: &mut A11yNode, id: String, next: &mut u32) {
    node.id = id;
    node.order = *next;
    *next += 1;
    for (i, child) in node.children.iter_mut().enumerate() {
        number(child, format!("{}.{i}", node.id), next);
    }
}

/// The deepest element holding the pixel and its ancestors, outermost first (the element is
/// last). Among siblings that overlap, the later one is on top, as drawn. `None` when the pixel
/// is outside the root.
pub fn hit(root: &A11yNode, x: i32, y: i32) -> Option<Vec<&A11yNode>> {
    let mut path = Vec::new();
    descend(root, x, y, &mut path).then_some(path)
}

fn descend<'a>(node: &'a A11yNode, x: i32, y: i32, path: &mut Vec<&'a A11yNode>) -> bool {
    // A node without a box (a grouping container) neither claims the pixel nor hides its children.
    let inside = node.bounds.is_none_or(|b| b.contains(x, y));
    if !inside {
        return false;
    }
    path.push(node);
    for child in node.children.iter().rev() {
        if descend(child, x, y, path) {
            return true;
        }
    }
    // A box-less node with no hit below doesn't count as the answer.
    if node.bounds.is_none() {
        path.pop();
        return false;
    }
    true
}

/// Trims the tree to at most `max` nodes, removing the deepest nodes first (later siblings before
/// earlier ones at one depth). Returns how many were removed.
pub fn trim(root: &mut A11yNode, max: usize) -> usize {
    let max = max.max(1);
    let total = root.count();
    let mut excess = total.saturating_sub(max);
    let removed = excess;
    while excess > 0 {
        let depth = max_depth(root);
        if depth == 0 {
            break;
        }
        let before = excess;
        prune_leaves(root, 0, depth, &mut excess);
        if excess == before {
            break;
        }
    }
    removed - excess
}

fn max_depth(node: &A11yNode) -> usize {
    node.children.iter().map(|c| 1 + max_depth(c)).max().unwrap_or(0)
}

/// Removes leaves at `target` depth, last first, while `budget` lasts.
fn prune_leaves(node: &mut A11yNode, depth: usize, target: usize, budget: &mut usize) {
    if depth + 1 == target {
        while *budget > 0 && node.children.last().is_some_and(|c| c.children.is_empty()) {
            node.children.pop();
            *budget -= 1;
        }
        return;
    }
    for child in node.children.iter_mut().rev() {
        if *budget == 0 {
            return;
        }
        prune_leaves(child, depth + 1, target, budget);
    }
}

/// Keeps the interactive elements and the ancestors that lead to them. `false` when nothing in
/// the subtree is interactive (the caller drops it).
pub fn retain_interactive(node: &mut A11yNode) -> bool {
    node.children.retain_mut(retain_interactive);
    node.is_interactive() || !node.children.is_empty()
}

/// An element as the flat form lists it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FlatNode {
    #[serde(flatten)]
    pub node: A11yNode,
    /// The enclosing element's id; null for the root.
    pub parent: Option<String>,
    pub depth: usize,
}

/// The tree as a list in reading order, each node without children.
pub fn flatten(root: &A11yNode) -> Vec<FlatNode> {
    fn walk(node: &A11yNode, parent: Option<&str>, depth: usize, out: &mut Vec<FlatNode>) {
        out.push(FlatNode { node: node.without_children(), parent: parent.map(str::to_string), depth });
        for child in &node.children {
            walk(child, Some(&node.id), depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(root, None, 0, &mut out);
    out
}

/// Keeps the windows of `package` (the dump's window roots carry `native.package`) and renumbers.
/// When none belongs to it, the packages that are on screen.
pub fn retain_package(root: &mut A11yNode, package: &str) -> Result<(), Vec<String>> {
    let package_of = |n: &A11yNode| n.native.get("package").and_then(Value::as_str).map(str::to_string);
    if !root.children.iter().any(|c| package_of(c).as_deref() == Some(package)) {
        let mut seen: Vec<String> = root.children.iter().filter_map(package_of).collect();
        seen.dedup();
        return Err(seen);
    }
    root.children.retain(|c| package_of(c).as_deref() == Some(package));
    finish(root, false);
    Ok(())
}

/// The element with `id`, wherever it is.
pub fn find<'a>(root: &'a A11yNode, id: &str) -> Option<&'a A11yNode> {
    if root.id == id {
        return Some(root);
    }
    root.children.iter().find_map(|c| find(c, id))
}

#[cfg(test)]
mod tests;
