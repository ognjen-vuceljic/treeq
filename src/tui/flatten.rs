use super::node_sort::{NodeSort, Sorts, sort_json, sort_xml};
use super::state::Line;
use crate::color::Color as TqColor;
use crate::json_tree::{JsonNode, JsonScalar, escape_display_str};
use crate::xml_tree::{TEXT_NODE_NAME, XmlNode, child_segments};
use std::collections::HashSet;

/// Case-insensitive order, capitals first among equals.
fn folded(s: &str) -> (String, String) {
    (s.to_lowercase(), s.to_string())
}

fn plural_suffix(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn json_type_label(node: &JsonNode) -> String {
    match node {
        JsonNode::Object(fields) => {
            format!(
                "object ({} field{})",
                fields.len(),
                plural_suffix(fields.len())
            )
        }
        JsonNode::Array(items) => {
            format!("array ({} item{})", items.len(), plural_suffix(items.len()))
        }
        JsonNode::Scalar(JsonScalar::Str(s)) => {
            let len = s.chars().count();
            format!("string ({len} char{})", plural_suffix(len))
        }
        JsonNode::Scalar(JsonScalar::Number(_)) => "number".to_string(),
        JsonNode::Scalar(JsonScalar::Bool(_)) => "boolean".to_string(),
        JsonNode::Scalar(JsonScalar::Null) => "null".to_string(),
    }
}

fn xml_type_label(node: &XmlNode) -> String {
    if !node.children.is_empty() {
        let n = node.children.len();
        let word = if n == 1 { "child" } else { "children" };
        format!("element ({n} {word})")
    } else if let Some(text) = &node.text {
        let len = text.chars().count();
        format!("string ({len} char{})", plural_suffix(len))
    } else {
        "empty element".to_string()
    }
}

const ARRAY_PREVIEW_LIMIT: usize = 200;

/// Cosmetic only — `Line::is_array_summary`, not this text, is what
/// `keys::handle_key` checks, so a real key spelled the same way can't collide.
const ARRAY_TRUNCATION_LABEL: &str = "\u{2026}more";

/// How to order what gets listed: `s` (every object) and `S` (chosen nodes).
#[derive(Clone, Copy)]
pub(super) struct Order<'a> {
    pub(super) keys: bool,
    pub(super) nodes: &'a Sorts,
}

pub(super) fn flatten_json(
    node: &JsonNode,
    path: &[String],
    depth: usize,
    collapsed: &HashSet<Vec<String>>,
    array_overrides: &HashSet<Vec<String>>,
    sorted: bool,
    out: &mut Vec<Line>,
) {
    let order = Order {
        keys: sorted,
        nodes: &Sorts::new(),
    };
    flatten_json_in(node, path, depth, collapsed, array_overrides, order, out);
}

pub(super) fn flatten_json_in(
    node: &JsonNode,
    path: &[String],
    depth: usize,
    collapsed: &HashSet<Vec<String>>,
    array_overrides: &HashSet<Vec<String>>,
    order: Order,
    out: &mut Vec<Line>,
) {
    let is_array = matches!(node, JsonNode::Array(_));
    let mut entries: Vec<(String, &JsonNode)> = match node {
        JsonNode::Object(fields) => fields.iter().map(|(k, v)| (k.clone(), v)).collect(),
        JsonNode::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("[{i}]"), v))
            .collect(),
        JsonNode::Scalar(_) => return,
    };
    if order.keys && !is_array {
        entries.sort_by_cached_key(|e| folded(&e.0)); // stable; arrays keep their order
    }
    if let Some(sort) = order.nodes.get(path) {
        sort_json(&mut entries, sort);
    }
    let total = entries.len();
    let visible = if is_array && !array_overrides.contains(path) {
        ARRAY_PREVIEW_LIMIT.min(total)
    } else {
        total
    };
    let truncated = total - visible;
    for (label, child) in entries.into_iter().take(visible) {
        let mut child_path = path.to_vec();
        child_path.push(label.clone());
        // An empty object/array has nothing to expand into, so show its
        // (empty) shape as a value instead of a bare key indistinguishable
        // from a collapsed container (issue #122).
        let (value, has_children) = match child {
            JsonNode::Scalar(s) => (Some((s.display(), s.color())), false),
            JsonNode::Object(f) if f.is_empty() => {
                (Some(("{}".to_string(), TqColor::Structural)), false)
            }
            JsonNode::Array(items) if items.is_empty() => {
                (Some(("[]".to_string(), TqColor::Structural)), false)
            }
            _ => (None, true),
        };
        let count_label = match child {
            JsonNode::Object(f) if !f.is_empty() => Some(format!("{{{}}}", f.len())),
            JsonNode::Array(items) if !items.is_empty() => Some(format!("[{}]", items.len())),
            _ => None,
        };
        let count_label = marked(count_label, order.nodes.get(&child_path));
        out.push(Line {
            depth,
            key: escape_display_str(&label),
            value,
            path: child_path.clone(),
            has_children,
            is_array_summary: false,
            count_label,
            type_label: json_type_label(child),
        });
        if has_children && !collapsed.contains(&child_path) {
            flatten_json_in(
                child,
                &child_path,
                depth + 1,
                collapsed,
                array_overrides,
                order,
                out,
            );
        }
    }
    if truncated > 0 {
        let mut marker_path = path.to_vec();
        marker_path.push(ARRAY_TRUNCATION_LABEL.to_string());
        out.push(Line {
            depth,
            key: ARRAY_TRUNCATION_LABEL.to_string(),
            value: Some((
                format!("{truncated} more (Tab to show all)"),
                TqColor::Structural,
            )),
            path: marker_path,
            has_children: false,
            is_array_summary: true,
            count_label: None,
            type_label: "array preview marker".to_string(),
        });
    }
}

fn xml_attributes(node: &XmlNode, sorted: bool) -> Vec<&(String, String)> {
    let mut attributes: Vec<_> = node.attributes.iter().collect();
    if sorted {
        attributes.sort_by_cached_key(|a| folded(&a.0));
    }
    attributes
}

/// Children with their path segments, ordered by name when `sorted`. The
/// sort is stable and segments are taken first, so `item[1]` stays `item[1]`.
/// Mixed content keeps document order: moving its text would change it.
fn xml_children(node: &XmlNode, sorted: bool) -> Vec<(&XmlNode, String)> {
    let mut children: Vec<_> = node.children.iter().zip(child_segments(node)).collect();
    if sorted && !node.children.iter().any(|c| c.name == TEXT_NODE_NAME) {
        children.sort_by_cached_key(|c| folded(&c.0.name));
    }
    children
}

/// A sorted node says so next to its child count.
fn marked(count: Option<String>, sort: Option<&NodeSort>) -> Option<String> {
    match (count, sort) {
        (Some(count), Some(sort)) => Some(format!("{count} {}", sort.marker())),
        (count, _) => count,
    }
}

pub(super) fn flatten_xml(
    node: &XmlNode,
    path: &[String],
    depth: usize,
    collapsed: &HashSet<Vec<String>>,
    sorted: bool,
    out: &mut Vec<Line>,
) {
    let order = Order {
        keys: sorted,
        nodes: &Sorts::new(),
    };
    flatten_xml_in(node, path, depth, collapsed, order, out);
}

pub(super) fn flatten_xml_in(
    node: &XmlNode,
    path: &[String],
    depth: usize,
    collapsed: &HashSet<Vec<String>>,
    order: Order,
    out: &mut Vec<Line>,
) {
    for (name, value) in xml_attributes(node, order.keys) {
        let segment = format!("@{name}");
        let mut attr_path = path.to_vec();
        attr_path.push(segment.clone());
        let len = value.chars().count();
        out.push(Line {
            depth,
            key: escape_display_str(&segment),
            value: Some((escape_display_str(value), TqColor::Str)),
            path: attr_path,
            has_children: false,
            is_array_summary: false,
            count_label: None,
            type_label: format!("attribute ({len} char{})", plural_suffix(len)),
        });
    }
    let mut children = xml_children(node, order.keys);
    if let Some(sort) = order.nodes.get(path) {
        sort_xml(&mut children, sort);
    }
    for (child, segment) in children {
        let mut child_path = path.to_vec();
        child_path.push(segment.clone());
        let has_children = !child.children.is_empty() || !child.attributes.is_empty();
        let value = child
            .text
            .as_deref()
            .map(|t| (escape_display_str(t), TqColor::Str));
        out.push(Line {
            depth,
            // The last path segment (`book[1]` for a repeated tag), not the
            // bare name: `render::search_highlight_ranges` assumes `key` is
            // exactly the path's final displayed segment.
            key: escape_display_str(&segment),
            value,
            path: child_path.clone(),
            has_children,
            is_array_summary: false,
            count_label: marked(
                (!child.children.is_empty()).then(|| format!("({})", child.children.len())),
                order.nodes.get(&child_path),
            ),
            type_label: xml_type_label(child),
        });
        if has_children && !collapsed.contains(&child_path) {
            flatten_xml_in(child, &child_path, depth + 1, collapsed, order, out);
        }
    }
}

pub(super) fn collect_container_paths_json(
    node: &JsonNode,
    path: &[String],
    out: &mut HashSet<Vec<String>>,
) {
    let entries: Vec<(String, &JsonNode)> = match node {
        JsonNode::Object(fields) => fields.iter().map(|(k, v)| (k.clone(), v)).collect(),
        JsonNode::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("[{i}]"), v))
            .collect(),
        JsonNode::Scalar(_) => return,
    };
    for (label, child) in entries {
        if matches!(child, JsonNode::Scalar(_)) {
            continue;
        }
        let mut child_path = path.to_vec();
        child_path.push(label);
        out.insert(child_path.clone());
        collect_container_paths_json(child, &child_path, out);
    }
}

pub(super) fn collect_container_paths_xml(
    node: &XmlNode,
    path: &[String],
    out: &mut HashSet<Vec<String>>,
) {
    for (child, segment) in node.children.iter().zip(child_segments(node)) {
        if child.children.is_empty() && child.attributes.is_empty() {
            continue;
        }
        let mut child_path = path.to_vec();
        child_path.push(segment);
        out.insert(child_path.clone());
        collect_container_paths_xml(child, &child_path, out);
    }
}

/// A dotted path built *only* for display (status bar, inspect popup, ...).
/// The real `Vec<String>` path used for lookups/clipboard/jq-filter output
/// must stay raw -- this is never that, it's a copy specifically for
/// putting untrusted key/element names on screen safely.
pub(super) fn display_path(path: &[String]) -> String {
    path.iter()
        .map(|s| escape_display_str(s))
        .collect::<Vec<_>>()
        .join(".")
}

/// `path` segments are always raw, untrusted key/element names, so each is
/// escaped here; `value` is passed in whatever form the caller already
/// wants displayed (e.g. `JsonScalar::display()`'s output, itself already
/// escaped) and is used as-is to avoid double-escaping.
pub(super) fn search_text(path: &[String], value: Option<&str>) -> String {
    let joined = display_path(path);
    match value {
        Some(v) => format!("{joined}: {v}"),
        None => joined,
    }
}

pub(super) fn collect_all_paths_json(
    node: &JsonNode,
    path: &[String],
    out: &mut Vec<(Vec<String>, String)>,
) {
    let entries: Vec<(String, &JsonNode)> = match node {
        JsonNode::Object(fields) => fields.iter().map(|(k, v)| (k.clone(), v)).collect(),
        JsonNode::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("[{i}]"), v))
            .collect(),
        JsonNode::Scalar(_) => return,
    };
    for (label, child) in entries {
        let mut child_path = path.to_vec();
        child_path.push(label);
        let value = match child {
            JsonNode::Scalar(s) => Some(s.display()),
            _ => None,
        };
        out.push((
            child_path.clone(),
            search_text(&child_path, value.as_deref()),
        ));
        collect_all_paths_json(child, &child_path, out);
    }
}

pub(super) fn collect_all_paths_xml(
    node: &XmlNode,
    path: &[String],
    out: &mut Vec<(Vec<String>, String)>,
) {
    for (name, value) in &node.attributes {
        let mut attr_path = path.to_vec();
        attr_path.push(format!("@{name}"));
        let text = escape_display_str(value);
        out.push((attr_path.clone(), search_text(&attr_path, Some(&text))));
    }
    for (child, segment) in node.children.iter().zip(child_segments(node)) {
        let mut child_path = path.to_vec();
        child_path.push(segment);
        let text = child.text.as_deref().map(escape_display_str);
        out.push((
            child_path.clone(),
            search_text(&child_path, text.as_deref()),
        ));
        collect_all_paths_xml(child, &child_path, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn path(segments: &[&str]) -> Vec<String> {
        segments.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn display_path_escapes_control_bytes_but_search_text_keeps_the_path_argument_raw() {
        let raw_path = path(&["before\u{1b}after"]);
        assert_eq!(display_path(&raw_path), "before\\u001bafter");
        // Callers keep the un-escaped Vec<String> for lookups/clipboard;
        // only the returned display string is escaped.
        let text = search_text(&raw_path, None);
        assert!(!text.contains('\u{1b}'));
        assert_eq!(text, "before\\u001bafter");
    }

    #[test]
    fn flatten_json_escapes_control_bytes_in_a_key_but_keeps_the_real_path_raw() {
        let value = json!({"before\u{1b}after": 1});
        let node = JsonNode::from_value(&value);
        let mut out = Vec::new();
        flatten_json(
            &node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut out,
        );
        assert_eq!(out[0].key, "before\\u001bafter");
        // The path used for tag/collapse lookups must stay the real key.
        assert_eq!(out[0].path, path(&["before\u{1b}after"]));
    }

    #[test]
    fn flattens_nested_json_when_expanded() {
        let value = json!({"user": {"name": "Alice", "tags": ["admin", "user"]}});
        let node = JsonNode::from_value(&value);
        let mut out = Vec::new();
        flatten_json(
            &node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut out,
        );

        // "user" + "name" + "tags" + the array's own two elements, since
        // flattening recurses into an expanded array just like an object.
        assert_eq!(out.len(), 5);
        assert_eq!(out[0].key, "user");
        assert_eq!(out[0].path, path(&["user"]));
        assert!(out[0].has_children);
        assert!(out[0].value.is_none());

        assert_eq!(out[1].key, "name");
        assert_eq!(out[1].path, path(&["user", "name"]));
        assert!(!out[1].has_children);
        assert_eq!(out[1].value.as_ref().unwrap().0, "\"Alice\"");

        assert_eq!(out[2].key, "tags");
        assert_eq!(out[2].path, path(&["user", "tags"]));

        assert_eq!(out[3].key, "[0]");
        assert_eq!(out[3].path, path(&["user", "tags", "[0]"]));
        assert_eq!(out[3].value.as_ref().unwrap().0, "\"admin\"");

        assert_eq!(out[4].key, "[1]");
        assert_eq!(out[4].path, path(&["user", "tags", "[1]"]));
        assert_eq!(out[4].value.as_ref().unwrap().0, "\"user\"");
    }

    #[test]
    fn does_not_recurse_into_collapsed_json_containers() {
        let value = json!({"user": {"name": "Alice"}});
        let node = JsonNode::from_value(&value);
        let mut collapsed = HashSet::new();
        collapsed.insert(path(&["user"]));
        let mut out = Vec::new();
        flatten_json(&node, &[], 0, &collapsed, &HashSet::new(), false, &mut out);

        // The collapsed container's own line is still shown, just not its children.
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, "user");
        assert!(out[0].has_children);
    }

    #[test]
    fn truncates_a_large_array_with_a_summary_line() {
        let items: Vec<serde_json::Value> = (0..ARRAY_PREVIEW_LIMIT + 5)
            .map(|i| serde_json::json!(i))
            .collect();
        let value = json!({ "tags": items });
        let node = JsonNode::from_value(&value);
        let mut out = Vec::new();
        flatten_json(
            &node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut out,
        );

        // "tags" + ARRAY_PREVIEW_LIMIT visible elements + 1 summary line.
        assert_eq!(out.len(), 1 + ARRAY_PREVIEW_LIMIT + 1);
        let summary = out.last().unwrap();
        assert_eq!(summary.key, ARRAY_TRUNCATION_LABEL);
        assert!(!summary.has_children);
        assert!(summary.is_array_summary);
        assert_eq!(
            summary.value.as_ref().unwrap().0,
            "5 more (Tab to show all)"
        );
        assert_eq!(summary.path, path(&["tags", ARRAY_TRUNCATION_LABEL]));
    }

    #[test]
    fn array_override_shows_every_element_and_no_summary_line() {
        let items: Vec<serde_json::Value> = (0..ARRAY_PREVIEW_LIMIT + 5)
            .map(|i| serde_json::json!(i))
            .collect();
        let value = json!({ "tags": items });
        let node = JsonNode::from_value(&value);
        let mut array_overrides = HashSet::new();
        array_overrides.insert(path(&["tags"]));
        let mut out = Vec::new();
        flatten_json(
            &node,
            &[],
            0,
            &HashSet::new(),
            &array_overrides,
            false,
            &mut out,
        );

        // "tags" + every element, no summary line.
        assert_eq!(out.len(), 1 + ARRAY_PREVIEW_LIMIT + 5);
        assert!(out.iter().all(|l| !l.is_array_summary));
    }

    #[test]
    fn small_arrays_are_never_truncated() {
        let value = json!({"tags": ["a", "b"]});
        let node = JsonNode::from_value(&value);
        let mut out = Vec::new();
        flatten_json(
            &node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut out,
        );

        assert_eq!(out.len(), 3); // "tags" + 2 elements, no summary line
        assert!(out.iter().all(|l| !l.is_array_summary));
    }

    #[test]
    fn flattens_xml_elements_with_text_children() {
        let xml = r#"<root><user><name>Alice</name></user></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut out = Vec::new();
        flatten_xml(&node, &[], 0, &HashSet::new(), false, &mut out);

        assert_eq!(out.len(), 2);
        assert_eq!(out[0].key, "user");
        assert!(out[0].has_children);
        assert_eq!(out[1].key, "name");
        assert_eq!(out[1].value.as_ref().unwrap().0, "Alice");
        assert_eq!(out[1].path, path(&["user", "name"]));
    }

    #[test]
    fn flatten_xml_escapes_control_bytes_in_text_and_element_names_but_keeps_the_real_path_raw() {
        let xml = "<root><ok>text&#x7f;here</ok></root>";
        let doc = roxmltree::Document::parse(xml).unwrap();
        let mut node = XmlNode::from_document(&doc).unwrap();
        node.children[0].name = "before\u{1b}after".to_string();
        let mut out = Vec::new();
        flatten_xml(&node, &[], 0, &HashSet::new(), false, &mut out);

        assert_eq!(out[0].key, "before\\u001bafter");
        assert_eq!(out[0].path, path(&["before\u{1b}after"]));
        assert_eq!(out[0].value.as_ref().unwrap().0, "text\\u007fhere");
    }

    #[test]
    fn xml_attributes_become_leaf_lines_before_children() {
        let xml = r#"<root><user id="1" role="admin"><name>A</name></user></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut out = Vec::new();
        flatten_xml(&node, &[], 0, &HashSet::new(), false, &mut out);

        let keys: Vec<&str> = out.iter().map(|l| l.key.as_str()).collect();
        assert_eq!(keys, ["user", "@id", "@role", "name"]);
        assert_eq!(out[1].path, path(&["user", "@id"]));
        assert_eq!(out[1].depth, 1);
        assert_eq!(out[1].value.as_ref().unwrap().0, "1");
        assert!(!out[1].has_children);
        assert!(out[1].type_label.starts_with("attribute"));
    }

    #[test]
    fn attribute_only_element_shows_its_attributes() {
        let xml = r#"<root><user id="1"/></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut out = Vec::new();
        flatten_xml(&node, &[], 0, &HashSet::new(), false, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].key, "@id");
    }

    #[test]
    fn search_paths_include_xml_attributes() {
        let xml = r#"<root><user id="42"/></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut out = Vec::new();
        collect_all_paths_xml(&node, &[], &mut out);
        assert!(
            out.iter()
                .any(|(p, text)| p == &path(&["user", "@id"]) && text.contains("42"))
        );
    }

    #[test]
    fn does_not_recurse_into_collapsed_xml_containers() {
        let xml = r#"<root><user><name>Alice</name></user></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut collapsed = HashSet::new();
        collapsed.insert(path(&["user"]));
        let mut out = Vec::new();
        flatten_xml(&node, &[], 0, &collapsed, false, &mut out);

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, "user");
    }

    #[test]
    fn collects_all_json_container_paths_regardless_of_collapse_state() {
        let value = json!({"user": {"name": "Alice", "tags": ["admin"]}, "flag": true});
        let node = JsonNode::from_value(&value);
        let mut out = HashSet::new();
        collect_container_paths_json(&node, &[], &mut out);

        assert_eq!(out.len(), 2);
        assert!(out.contains(&path(&["user"])));
        assert!(out.contains(&path(&["user", "tags"])));
        assert!(!out.contains(&path(&["user", "name"])));
        assert!(!out.contains(&path(&["flag"])));
    }

    #[test]
    fn collects_all_xml_container_paths() {
        let xml = r#"<root><user><name>Alice</name></user><flag>true</flag></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut out = HashSet::new();
        collect_container_paths_xml(&node, &[], &mut out);

        assert_eq!(out.len(), 1);
        assert!(out.contains(&path(&["user"])));
        assert!(!out.contains(&path(&["user", "name"])));
        assert!(!out.contains(&path(&["flag"])));
    }

    #[test]
    fn collects_every_json_node_path_including_leaves() {
        let value = json!({"user": {"name": "Alice", "tags": ["admin"]}, "flag": true});
        let node = JsonNode::from_value(&value);
        let mut out = Vec::new();
        collect_all_paths_json(&node, &[], &mut out);
        let paths: Vec<_> = out.iter().map(|(p, _)| p.clone()).collect();

        assert!(paths.contains(&path(&["user"])));
        assert!(paths.contains(&path(&["user", "name"])));
        assert!(paths.contains(&path(&["user", "tags"])));
        assert!(paths.contains(&path(&["user", "tags", "[0]"])));
        assert!(paths.contains(&path(&["flag"])));
    }

    #[test]
    fn collects_every_json_leafs_search_text_includes_its_value() {
        let value = json!({"author": "user0"});
        let node = JsonNode::from_value(&value);
        let mut out = Vec::new();
        collect_all_paths_json(&node, &[], &mut out);

        let (_, text) = out
            .iter()
            .find(|(p, _)| p == &path(&["author"]))
            .expect("author path must be collected");
        assert_eq!(text, "author: \"user0\"");
    }

    #[test]
    fn collects_every_xml_node_path_including_leaves() {
        let xml = r#"<root><user><name>Alice</name></user><flag>true</flag></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut out = Vec::new();
        collect_all_paths_xml(&node, &[], &mut out);
        let paths: Vec<_> = out.iter().map(|(p, _)| p.clone()).collect();

        assert!(paths.contains(&path(&["user"])));
        assert!(paths.contains(&path(&["user", "name"])));
        assert!(paths.contains(&path(&["flag"])));
    }

    #[test]
    fn collects_every_xml_leafs_search_text_includes_its_text() {
        let xml = r#"<root><author>user0</author></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut out = Vec::new();
        collect_all_paths_xml(&node, &[], &mut out);

        let (_, text) = out
            .iter()
            .find(|(p, _)| p == &path(&["author"]))
            .expect("author path must be collected");
        assert_eq!(text, "author: user0");
    }

    #[test]
    fn json_type_label_describes_each_kind_of_node() {
        assert_eq!(
            json_type_label(&JsonNode::from_value(&json!({"a": 1, "b": 2}))),
            "object (2 fields)"
        );
        assert_eq!(
            json_type_label(&JsonNode::from_value(&json!({"a": 1}))),
            "object (1 field)"
        );
        assert_eq!(
            json_type_label(&JsonNode::from_value(&json!([1, 2, 3]))),
            "array (3 items)"
        );
        assert_eq!(
            json_type_label(&JsonNode::from_value(&json!("hello"))),
            "string (5 chars)"
        );
        assert_eq!(json_type_label(&JsonNode::from_value(&json!(42))), "number");
        assert_eq!(
            json_type_label(&JsonNode::from_value(&json!(true))),
            "boolean"
        );
        assert_eq!(json_type_label(&JsonNode::from_value(&json!(null))), "null");
    }

    #[test]
    fn xml_type_label_describes_each_kind_of_node() {
        let with_children = roxmltree::Document::parse("<a><b/><c/></a>").unwrap();
        assert_eq!(
            xml_type_label(&XmlNode::from_document(&with_children).unwrap()),
            "element (2 children)"
        );

        let with_text = roxmltree::Document::parse("<a>hello</a>").unwrap();
        assert_eq!(
            xml_type_label(&XmlNode::from_document(&with_text).unwrap()),
            "string (5 chars)"
        );

        let empty = roxmltree::Document::parse("<a/>").unwrap();
        assert_eq!(
            xml_type_label(&XmlNode::from_document(&empty).unwrap()),
            "empty element"
        );
    }
}
