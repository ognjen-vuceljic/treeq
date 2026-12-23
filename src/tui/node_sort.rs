//! `S`: sort the children of one node, by name, value, attribute or child field.
//! View only: paths are computed before sorting, so they never change.

use super::keys::{json_at, real_path};
use super::state::{AppState, Source};
use crate::json_tree::{JsonNode, JsonScalar, escape_display_str};
use crate::xml_tree::{TEXT_NODE_NAME, XmlNode, child_segments};
use crossterm::event::KeyCode;
use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum SortBy {
    Name,
    Value,
    Attr(String),
    Field(String),
}

impl SortBy {
    pub(super) fn label(&self) -> String {
        match self {
            SortBy::Name => "name".to_string(),
            SortBy::Value => "value".to_string(),
            SortBy::Attr(a) => format!("@{}", escape_display_str(a)),
            SortBy::Field(f) => escape_display_str(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct NodeSort {
    pub(super) by: SortBy,
    pub(super) desc: bool,
}

impl NodeSort {
    pub(super) fn marker(&self) -> String {
        let arrow = if self.desc { "↓" } else { "↑" };
        format!("{arrow}{}", self.by.label())
    }
}

/// Per-node sorts, keyed by the node's path (`[]` is the root).
pub(super) type Sorts = HashMap<Vec<String>, NodeSort>;

#[derive(Default)]
pub(super) struct NodeSorts {
    pub(super) map: Sorts,
    pub(super) prompt: Option<Prompt>,
}

pub(super) struct Prompt {
    path: Vec<String>,
    choices: Vec<SortBy>,
    at: usize,
}

impl Prompt {
    pub(super) fn text(&self, sorts: &Sorts) -> String {
        let by = &self.choices[self.at];
        let next = match sorts.get(&self.path) {
            Some(s) if s.by == *by && !s.desc => "descending",
            Some(s) if s.by == *by => "off",
            _ => "ascending",
        };
        let node = self.path.last().map_or("root", String::as_str);
        format!(
            "sort {} by ‹{}› {}/{}  (←→ choose, ↑ parent, Enter: {next}, Esc)",
            escape_display_str(node),
            by.label(),
            self.at + 1,
            self.choices.len()
        )
    }
}

/// A comparable value: finite numbers first, then text. One total order, so
/// mixed columns sort consistently.
#[derive(PartialEq)]
enum Key<'a> {
    Number(f64),
    Text(&'a str),
    Json(&'a JsonNode),
}

impl<'a> Key<'a> {
    fn text(s: &'a str) -> Self {
        match s.trim().parse::<f64>() {
            Ok(n) if n.is_finite() => Key::Number(n),
            _ => Key::Text(s),
        }
    }

    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Key::Number(a), Key::Number(b)) => a.total_cmp(b),
            (Key::Number(_), _) => Ordering::Less,
            (_, Key::Number(_)) => Ordering::Greater,
            (Key::Text(a), Key::Text(b)) => a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)),
            (Key::Json(a), Key::Json(b)) => super::table::compare_values(a, b),
            (Key::Text(_), Key::Json(_)) => Ordering::Less,
            (Key::Json(_), Key::Text(_)) => Ordering::Greater,
        }
    }
}

/// Stable; entries without a key go last in both directions.
fn order_by<T>(entries: &mut [T], desc: bool, key: impl for<'a> Fn(&'a T) -> Option<Key<'a>>) {
    entries.sort_by(|a, b| match (key(a), key(b)) {
        (Some(a), Some(b)) if desc => b.cmp(&a),
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
}

fn is_container(node: &JsonNode) -> bool {
    matches!(node, JsonNode::Object(_) | JsonNode::Array(_))
}

pub(super) fn sort_json(entries: &mut [(String, &JsonNode)], sort: &NodeSort) {
    order_by(entries, sort.desc, |(label, child)| match &sort.by {
        SortBy::Name => Some(Key::Text(label)),
        SortBy::Value => (!is_container(child)).then_some(Key::Json(child)),
        SortBy::Field(f) | SortBy::Attr(f) => field(child, f).map(Key::Json),
    });
}

fn field<'a>(node: &'a JsonNode, name: &str) -> Option<&'a JsonNode> {
    match node {
        JsonNode::Object(fields) => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v),
        _ => None,
    }
}

pub(super) fn sort_xml(children: &mut [(&XmlNode, String)], sort: &NodeSort) {
    order_by(children, sort.desc, |(node, _)| match &sort.by {
        SortBy::Name => Some(Key::Text(&node.name)),
        SortBy::Value => node.text.as_deref().map(Key::text),
        SortBy::Attr(a) => node
            .attributes
            .iter()
            .find(|(k, _)| k == a)
            .map(|(_, v)| Key::text(v)),
        SortBy::Field(f) => node
            .children
            .iter()
            .find(|c| c.name == *f)
            .and_then(|c| c.text.as_deref())
            .map(Key::text),
    });
}

fn push_new(out: &mut Vec<SortBy>, by: SortBy) {
    if !out.contains(&by) {
        out.push(by);
    }
}

/// `None` when there is nothing to sort here.
fn json_choices(node: &JsonNode) -> Option<Vec<SortBy>> {
    let children: Vec<&JsonNode> = match node {
        JsonNode::Object(fields) => fields.iter().map(|(_, v)| v).collect(),
        JsonNode::Array(items) => items.iter().collect(),
        JsonNode::Scalar(_) => return None,
    };
    let mut out = Vec::new();
    if matches!(node, JsonNode::Object(_)) {
        out.push(SortBy::Name);
    }
    if children
        .iter()
        .any(|c| matches!(c, JsonNode::Scalar(s) if *s != JsonScalar::Null))
    {
        out.push(SortBy::Value);
    }
    for child in &children {
        if let JsonNode::Object(fields) = child {
            fields
                .iter()
                .for_each(|(k, _)| push_new(&mut out, SortBy::Field(k.clone())));
        }
    }
    (children.len() > 1 && !out.is_empty()).then_some(out)
}

fn is_mixed(node: &XmlNode) -> bool {
    node.children.iter().any(|c| c.name == TEXT_NODE_NAME)
}

fn xml_choices(node: &XmlNode) -> Option<Vec<SortBy>> {
    let mut out = vec![SortBy::Name];
    if node.children.iter().any(|c| c.text.is_some()) {
        out.push(SortBy::Value);
    }
    for child in &node.children {
        for (name, _) in &child.attributes {
            push_new(&mut out, SortBy::Attr(name.clone()));
        }
    }
    for leaf in node.children.iter().flat_map(|c| &c.children) {
        if leaf.text.is_some() && leaf.children.is_empty() && leaf.name != TEXT_NODE_NAME {
            push_new(&mut out, SortBy::Field(leaf.name.clone()));
        }
    }
    (node.children.len() > 1).then_some(out)
}

pub(super) fn xml_at<'a>(root: &'a XmlNode, path: &[String]) -> Option<&'a XmlNode> {
    path.iter().try_fold(root, |node, segment| {
        let at = child_segments(node).iter().position(|s| s == segment)?;
        Some(&node.children[at])
    })
}

fn choices_at(source: Source, path: &[String]) -> Result<Vec<SortBy>, &'static str> {
    let nothing = "sort: fewer than two children to sort here";
    match source {
        Source::Json(root) => json_at(root, path).and_then(json_choices).ok_or(nothing),
        Source::Xml(root) => {
            let node = xml_at(root, path).ok_or(nothing)?;
            if is_mixed(node) {
                return Err("sort: mixed text keeps document order");
            }
            xml_choices(node).ok_or(nothing)
        }
        Source::None => Err(nothing),
    }
}

fn prompt_for(state: &AppState, path: Vec<String>) -> Result<Prompt, &'static str> {
    let choices = choices_at(state.source, &path)?;
    let at = state
        .node_sort
        .map
        .get(&path)
        .and_then(|s| choices.iter().position(|c| *c == s.by))
        .unwrap_or(0);
    Ok(Prompt { path, choices, at })
}

/// Opens on the node under the cursor, or on its parent when it has nothing
/// to sort (a leaf, an attribute).
pub(super) fn open(state: &mut AppState) {
    let Some(line) = state.lines.get(state.cursor) else {
        return;
    };
    let mut path = real_path(line).to_vec();
    let mut prompt = prompt_for(state, path.clone());
    if prompt.is_err() && line.count_label.is_none() && path.pop().is_some() {
        prompt = prompt_for(state, path);
    }
    match prompt {
        Ok(p) => state.node_sort.prompt = Some(p),
        Err(why) => state.status_message = Some(why.to_string()),
    }
}

fn apply(state: &mut AppState, path: Vec<String>, by: SortBy) {
    let next = match state.node_sort.map.get(&path) {
        Some(s) if s.by == by && !s.desc => Some(true),
        Some(s) if s.by == by => None,
        _ => Some(false),
    };
    state.pending_cursor_path = state.lines.get(state.cursor).map(|l| l.path.clone());
    state.status_message = Some(match next {
        Some(desc) => {
            let sort = NodeSort { by, desc };
            let message = format!("sorted {}", sort.marker());
            state.node_sort.map.insert(path, sort);
            message
        }
        None => {
            state.node_sort.map.remove(&path);
            "original order".to_string()
        }
    });
}

/// Keys while the prompt is open. Never quits.
pub(super) fn handle(state: &mut AppState, key: KeyCode) -> bool {
    let Some(mut prompt) = state.node_sort.prompt.take() else {
        return false;
    };
    let n = prompt.choices.len();
    match key {
        KeyCode::Esc | KeyCode::Char('q') => return false,
        KeyCode::Enter => {
            let by = prompt.choices.swap_remove(prompt.at);
            apply(state, prompt.path, by);
            return false;
        }
        KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => prompt.at = (prompt.at + 1) % n,
        KeyCode::Left | KeyCode::Char('h') => prompt.at = (prompt.at + n - 1) % n,
        KeyCode::Up | KeyCode::Char('k') => {
            let mut parent = prompt.path.clone();
            if parent.pop().is_some()
                && let Ok(p) = prompt_for(state, parent)
            {
                prompt = p;
            }
        }
        _ => {}
    }
    state.node_sort.prompt = Some(prompt);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(values: &[&str], desc: bool) -> Vec<String> {
        let mut v: Vec<String> = values.iter().map(|s| s.to_string()).collect();
        order_by(&mut v, desc, |s| (!s.is_empty()).then(|| Key::text(s)));
        v
    }

    #[test]
    fn text_sorts_numbers_by_value_then_words_with_missing_last() {
        let values = ["120.00", "b", "", "9.99", "NaN", "0.50", "a"];
        assert_eq!(
            numbers(&values, false),
            ["0.50", "9.99", "120.00", "a", "b", "NaN", ""]
        );
        assert_eq!(
            numbers(&values, true),
            ["NaN", "b", "a", "120.00", "9.99", "0.50", ""]
        );
    }
}
