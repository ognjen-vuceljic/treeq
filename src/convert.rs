//! XML <-> JSON. Attributes are `@name`, text `#text`, repeated elements
//! arrays. Lossy by nature: comments and the order of mixed text are dropped,
//! and XML values stay strings.

use crate::json_tree::{JsonNode, JsonScalar};
use crate::xml_tree::{TEXT_NODE_NAME, XmlNode};

fn string(s: &str) -> JsonNode {
    JsonNode::Scalar(JsonScalar::Str(s.to_string()))
}

pub fn xml_to_json(root: &XmlNode) -> JsonNode {
    JsonNode::Object(vec![(root.name.clone(), element(root))])
}

fn element(node: &XmlNode) -> JsonNode {
    let mut fields: Vec<(String, JsonNode)> = Vec::new();
    for (prefix, uri) in &node.xmlns {
        let colon = if prefix.is_empty() { "" } else { ":" };
        fields.push((format!("@xmlns{colon}{prefix}"), string(uri)));
    }
    for (name, value) in &node.attributes {
        fields.push((format!("@{name}"), string(value)));
    }
    if fields.is_empty() && node.children.is_empty() {
        return node
            .text
            .as_deref()
            .map_or(JsonNode::Scalar(JsonScalar::Null), string);
    }
    let text = node.text.clone().or_else(|| node.mixed_text());
    if let Some(text) = text {
        fields.push((TEXT_NODE_NAME.to_string(), string(&text)));
    }
    fields.extend(grouped(node));
    JsonNode::Object(fields)
}

/// Child elements by name, in first-appearance order; repeats become arrays.
fn grouped(node: &XmlNode) -> Vec<(String, JsonNode)> {
    let mut groups: Vec<(String, Vec<JsonNode>)> = Vec::new();
    let mut at = std::collections::HashMap::new();
    for child in node.children.iter().filter(|c| c.name != TEXT_NODE_NAME) {
        let i = *at.entry(child.name.as_str()).or_insert_with(|| {
            groups.push((child.name.clone(), Vec::new()));
            groups.len() - 1
        });
        groups[i].1.push(element(child));
    }
    groups
        .into_iter()
        .map(|(name, mut values)| match values.len() {
            1 => (name, values.remove(0)),
            _ => (name, JsonNode::Array(values)),
        })
        .collect()
}

/// A single non-array key is the root element; anything else goes in `<root>`.
pub fn json_to_xml(node: &JsonNode) -> XmlNode {
    match node {
        JsonNode::Object(f) if f.len() == 1 && !matches!(f[0].1, JsonNode::Array(_)) => {
            build(&f[0].0, &f[0].1, &[])
        }
        _ => build("root", node, &[]),
    }
}

fn empty(name: String) -> XmlNode {
    XmlNode {
        name,
        attributes: Vec::new(),
        text: None,
        children: Vec::new(),
        xmlns: Vec::new(),
        raw: None,
    }
}

fn scalar_text(s: &JsonScalar) -> Option<String> {
    let text = match s {
        JsonScalar::Str(s) | JsonScalar::Number(s) => s.clone(),
        JsonScalar::Bool(b) => b.to_string(),
        JsonScalar::Null => return None,
    };
    // Characters XML 1.0 cannot carry at all.
    Some(
        text.chars()
            .filter(|&c| {
                matches!(c, '\t' | '\n' | '\r') || (' '..'\u{fffe}').contains(&c) || c > '\u{ffff}'
            })
            .collect(),
    )
}

/// A usable element or attribute name; a `:` is kept only for a declared prefix.
fn xml_name(key: &str, prefixes: &[String]) -> String {
    let declared = |p: &str| p == "xml" || prefixes.iter().any(|d| d == p);
    let keep_colon = matches!(key.split_once(':'), Some((p, l)) if declared(p) && !l.is_empty());
    let mut name: String = key
        .chars()
        .map(|c| match c {
            ':' if keep_colon => c,
            c if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') => c,
            _ => '_',
        })
        .collect();
    if !name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
        name.insert(0, '_');
    }
    name
}

fn namespace_key(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("@xmlns")?;
    if rest.is_empty() {
        return Some("");
    }
    rest.strip_prefix(':')
}

fn build(name: &str, value: &JsonNode, outer: &[String]) -> XmlNode {
    let mut prefixes = outer.to_vec();
    let mut xmlns = Vec::new();
    if let JsonNode::Object(fields) = value {
        for (key, v) in fields {
            if let (Some(prefix), JsonNode::Scalar(s)) = (namespace_key(key), v) {
                xmlns.push((prefix.to_string(), scalar_text(s).unwrap_or_default()));
                prefixes.push(prefix.to_string());
            }
        }
    }
    let mut node = empty(xml_name(name, &prefixes));
    node.xmlns = xmlns;
    match value {
        JsonNode::Scalar(s) => node.text = scalar_text(s),
        JsonNode::Array(items) => {
            node.children = items.iter().map(|i| build("item", i, &prefixes)).collect();
        }
        JsonNode::Object(fields) => fill(&mut node, fields, &prefixes),
    }
    node
}

fn fill(node: &mut XmlNode, fields: &[(String, JsonNode)], prefixes: &[String]) {
    let mut text = None;
    for (key, value) in fields.iter().filter(|(k, _)| namespace_key(k).is_none()) {
        match (key.strip_prefix('@'), value) {
            (Some(attr), JsonNode::Scalar(s)) => node
                .attributes
                .push((xml_name(attr, prefixes), scalar_text(s).unwrap_or_default())),
            (_, JsonNode::Scalar(s)) if key == TEXT_NODE_NAME => text = scalar_text(s),
            (_, JsonNode::Array(items)) => node
                .children
                .extend(items.iter().map(|i| build(key, i, prefixes))),
            _ => node.children.push(build(key, value, prefixes)),
        }
    }
    match text {
        Some(t) if node.children.is_empty() => node.text = Some(t),
        Some(t) => {
            let mut run = empty(TEXT_NODE_NAME.to_string());
            run.text = Some(t);
            node.children.insert(0, run);
        }
        None => {}
    }
}

/// Numbers as numbers (so they sort as numbers); `007` stays text.
pub fn typed(text: &str) -> JsonScalar {
    let number = text.trim() == text && serde_json::from_str::<serde_json::Number>(text).is_ok();
    if number {
        JsonScalar::Number(text.to_string())
    } else {
        JsonScalar::Str(text.to_string())
    }
}

fn retype(node: JsonNode) -> JsonNode {
    match node {
        JsonNode::Scalar(JsonScalar::Str(s)) => JsonNode::Scalar(typed(&s)),
        JsonNode::Object(f) => {
            JsonNode::Object(f.into_iter().map(|(k, v)| (k, retype(v))).collect())
        }
        JsonNode::Array(a) => JsonNode::Array(a.into_iter().map(retype).collect()),
        other => other,
    }
}

/// Table rows for an XML element: its most repeated child elements, one object
/// each. `None` when it has no element children.
pub fn xml_rows(node: &XmlNode) -> Option<Vec<JsonNode>> {
    let elements = || node.children.iter().filter(|c| c.name != TEXT_NODE_NAME);
    let mut counts = std::collections::HashMap::new();
    elements().for_each(|c| *counts.entry(c.name.as_str()).or_insert(0) += 1);
    let most = *counts.values().max()?;
    let name = elements()
        .find(|c| counts[c.name.as_str()] == most)?
        .name
        .clone();
    let row = |c: &XmlNode| match retype(element(c)) {
        JsonNode::Object(f) => JsonNode::Object(f),
        value => JsonNode::Object(vec![("value".to_string(), value)]),
    };
    Some(elements().filter(|c| c.name == name).map(row).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_tree::to_compact_json;
    use crate::xml_tree::to_xml_string;

    fn xml(src: &str) -> XmlNode {
        XmlNode::from_document(&roxmltree::Document::parse(src).unwrap()).unwrap()
    }

    fn json(src: &str) -> JsonNode {
        serde_json::from_str(src).unwrap()
    }

    fn parses(node: &XmlNode) -> String {
        let out = to_xml_string(node);
        roxmltree::Document::parse(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        out
    }

    #[test]
    fn xml_becomes_json_with_attributes_text_and_arrays() {
        let out = xml_to_json(&xml(
            r#"<o id="7"><i>a</i><i>007</i><e/><p k="v">t</p></o>"#,
        ));
        assert_eq!(
            to_compact_json(&out),
            r##"{"o":{"@id":"7","i":["a","007"],"e":null,"p":{"@k":"v","#text":"t"}}}"##
        );
    }

    #[test]
    fn namespaced_xml_round_trips_through_json() {
        let src = r#"<o:a xmlns:o="urn:o"><o:b x="1">t</o:b><o:b x="2"/></o:a>"#;
        let back = json_to_xml(&xml_to_json(&xml(src)));
        parses(&back);
        assert_eq!(back, xml(src));
    }

    #[test]
    fn json_with_hostile_keys_and_values_still_makes_valid_xml() {
        let node =
            json(r##"{"1 bad key":"<&>","p:q":"\u0001x","@a b":"\"","#text":"t","n":null}"##);
        let out = parses(&json_to_xml(&node));
        assert!(
            out.contains("<_1_bad_key>&lt;&amp;&gt;</_1_bad_key>"),
            "{out}"
        );
        assert!(
            out.contains("<p_q>x</p_q>") && out.contains("<n/>"),
            "{out}"
        );
    }

    #[test]
    fn a_top_level_array_is_wrapped() {
        let out = parses(&json_to_xml(&json("[1,[2]]")));
        assert_eq!(
            out,
            "<root>\n  <item>1</item>\n  <item>\n    <item>2</item>\n  </item>\n</root>"
        );
    }

    #[test]
    fn rows_are_the_most_repeated_children_with_numbers_typed() {
        let rows = xml_rows(&xml(r#"<a><h/><i q="10">x</i><i q="007"/></a>"#)).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(to_compact_json(&rows[0]), r##"{"@q":10,"#text":"x"}"##);
        assert_eq!(to_compact_json(&rows[1]), r#"{"@q":"007"}"#);
        assert!(xml_rows(&xml("<a>t</a>")).is_none());
    }
}
