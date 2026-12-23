#[derive(Debug, Clone, PartialEq)]
pub struct XmlNode {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub text: Option<String>,
    pub children: Vec<XmlNode>,
    /// Namespaces declared on this element itself, `(prefix, uri)`; the
    /// default namespace has an empty prefix.
    pub xmlns: Vec<(String, String)>,
    /// The element's inner XML exactly as written, kept only where
    /// re-serializing from the fields above would change it (inline spacing,
    /// comments, CDATA, `xml:space="preserve"`). Export writes it verbatim.
    pub raw: Option<String>,
}

/// Matches serde_json's default recursion limit. Also empirically verified
/// safe for `from_element`'s own recursion on the smaller stack `cargo
/// test` runs worker threads on (500 was not: see git history) --
/// `accepts_xml_nested_exactly_at_the_max_depth` is the regression guard.
pub const MAX_XML_DEPTH: usize = 128;

/// Finds the `>` that actually ends the tag starting at `bytes[start]`
/// (`bytes[start] == b'<'`), skipping over any `>` inside a quoted
/// attribute value (e.g. `<a attr="/>">`) so it isn't mistaken for the
/// tag's own close.
fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 1;
    let mut quote: Option<u8> = None;
    while j < bytes.len() {
        let c = bytes[j];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return Some(j),
            None => {}
        }
        j += 1;
    }
    None
}

/// A lightweight lexical scan for element nesting depth, run *before*
/// handing input to roxmltree: roxmltree's own parser recurses natively per
/// nested element with no depth guard, so it overflows the stack on deeply
/// nested (but otherwise well-formed) input before `XmlNode::from_document`
/// ever gets a chance to run its own check. Not a real XML parser -- a `<`
/// or `>` inside a CDATA section's payload can still throw off the count,
/// but that's fine here: on anything it can't confidently count, the worst
/// case is roxmltree's own parser then reports the real syntax error.
pub fn xml_nesting_exceeds(input: &str, max_depth: usize) -> bool {
    let bytes = input.as_bytes();
    let mut depth: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(end) = find_tag_end(bytes, i) else {
            break;
        };
        let tag = &input[i..=end];
        if tag.starts_with("<!") || tag.starts_with("<?") {
            // comment / doctype / processing instruction: no depth change
        } else if tag.starts_with("</") {
            depth = depth.saturating_sub(1);
        } else {
            let self_closing = bytes[..end]
                .iter()
                .rposition(|&b| !b.is_ascii_whitespace())
                .is_some_and(|p| bytes[p] == b'/');
            if !self_closing {
                depth += 1;
                if depth > max_depth {
                    return true;
                }
            }
        }
        i = end + 1;
    }
    false
}

/// A cap on any single element's attribute count, checked lexically before
/// handing input to roxmltree: roxmltree's attribute parsing is quadratic in
/// the number of attributes on one element (empirically, 500,000 attributes
/// on a single tag hangs for well over a minute), so a document that would
/// trigger that needs to be rejected before roxmltree ever sees it, the same
/// way `xml_nesting_exceeds` pre-empts its unguarded recursion.
pub const MAX_XML_ATTRIBUTES_PER_ELEMENT: usize = 10_000;

/// Counts `=` followed by a quote character (optionally with whitespace in
/// between, since XML's grammar allows `Eq ::= S? '=' S?`), a proxy for
/// attribute assignments that doesn't require a real parser. A quote
/// *inside* an attribute value can make this overcount (e.g. `attr='a="b"'`
/// counts 2, not 1), but must never undercount -- the failure mode of a
/// proxy check like this must be "reject a few more documents than
/// strictly necessary", not "let a genuinely oversized element slip
/// through" (an earlier version that required the quote immediately after
/// `=` did exactly that for `a = "v"`-style spacing).
fn count_attributes(tag: &str) -> usize {
    let bytes = tag.as_bytes();
    let mut count = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'=' {
            continue;
        }
        let after_ws = bytes[i + 1..]
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .map(|offset| i + 1 + offset);
        if let Some(j) = after_ws
            && (bytes[j] == b'"' || bytes[j] == b'\'')
        {
            count += 1;
        }
    }
    count
}

pub fn xml_attribute_count_exceeds(input: &str, max_attributes: usize) -> bool {
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(end) = find_tag_end(bytes, i) else {
            break;
        };
        let tag = &input[i..=end];
        let is_element_tag =
            !tag.starts_with("<!") && !tag.starts_with("<?") && !tag.starts_with("</");
        if is_element_tag && count_attributes(tag) > max_attributes {
            return true;
        }
        i = end + 1;
    }
    false
}

impl XmlNode {
    pub fn from_document(doc: &roxmltree::Document) -> Result<XmlNode, String> {
        Self::from_element(doc.root_element(), 0)
    }

    /// `prefix:local` as written in the source when `namespace` is bound to
    /// a prefix in scope, plain `local` otherwise (no namespace, or the
    /// default namespace, which has no prefix). roxmltree's `name()` is the
    /// *local* name only, so without this `x:type` and `type` collided
    /// (issue #119).
    fn qualified(el: roxmltree::Node, namespace: Option<&str>, local: &str) -> String {
        match namespace.and_then(|ns| el.lookup_prefix(ns)) {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}:{local}"),
            _ => local.to_string(),
        }
    }

    fn from_element(el: roxmltree::Node, depth: usize) -> Result<XmlNode, String> {
        if depth > MAX_XML_DEPTH {
            return Err(format!("XML nesting exceeds max depth ({MAX_XML_DEPTH})"));
        }
        let attributes = el
            .attributes()
            .map(|a| {
                (
                    Self::qualified(el, a.namespace(), a.name()),
                    a.value().to_string(),
                )
            })
            .collect();
        let mixed = Self::is_mixed(el);
        let children = Self::children_of(el, depth, mixed)?;
        let text = if mixed { None } else { Self::own_text(el) };
        Ok(XmlNode {
            name: Self::qualified(el, el.tag_name().namespace(), el.tag_name().name()),
            attributes,
            text,
            children,
            xmlns: Self::declared(el),
            raw: None,
        }
        .with_raw(el, mixed))
    }

    fn with_raw(mut self, el: roxmltree::Node, mixed: bool) -> Self {
        let preserve = self
            .attributes
            .iter()
            .any(|(k, v)| k == "xml:space" && v == "preserve");
        let has_elements = el.children().any(|n| n.is_element());
        if !(preserve || mixed || !has_elements) {
            return self;
        }
        let plain = escape_xml(self.text.as_deref().unwrap_or(""));
        self.raw = inner_xml(el)
            .filter(|inner| preserve || mixed || *inner != plain)
            .map(str::to_string);
        self
    }

    /// What `el` adds to (or changes in) its parent's namespace scope.
    /// Allocates only for real declarations: most elements have none.
    fn declared(el: roxmltree::Node) -> Vec<(String, String)> {
        let parent = el.parent_element();
        let inherited = || parent.iter().flat_map(|p| p.namespaces());
        let mut declared: Vec<_> = el
            .namespaces()
            .filter(|n| n.name() != Some("xml"))
            .filter(|n| !inherited().any(|p| p.name() == n.name() && p.uri() == n.uri()))
            .map(|n| (n.name().unwrap_or("").to_string(), n.uri().to_string()))
            .collect();
        let undeclares_default =
            inherited().any(|p| p.name().is_none()) && !el.namespaces().any(|n| n.name().is_none());
        if undeclares_default {
            declared.push((String::new(), String::new()));
        }
        declared
    }

    /// The text runs of a mixed-content element, joined: what a truncated
    /// view shows in place of the hidden `#text` rows.
    pub fn mixed_text(&self) -> Option<String> {
        let runs: Vec<&str> = self
            .children
            .iter()
            .filter(|c| c.name == TEXT_NODE_NAME)
            .filter_map(|c| c.text.as_deref())
            .collect();
        (!runs.is_empty()).then(|| runs.join(" "))
    }

    /// Element children plus non-blank text. Only then does text order
    /// matter; text-only and element-only parents keep the compact form.
    fn is_mixed(el: roxmltree::Node) -> bool {
        el.children().any(|n| n.is_element()) && Self::own_text(el).is_some()
    }

    fn own_text(el: roxmltree::Node) -> Option<String> {
        let text = el
            .children()
            .filter(|n| n.is_text())
            .filter_map(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        (!text.is_empty()).then_some(text)
    }

    /// In mixed content each non-blank text run becomes a `#text` child in
    /// document order (`#` can't start an XML name, so no collision). Text
    /// split only by a comment or processing instruction is one run.
    fn children_of(el: roxmltree::Node, depth: usize, mixed: bool) -> Result<Vec<XmlNode>, String> {
        let mut out = Vec::new();
        let mut run = String::new();
        for n in el.children() {
            if n.is_element() {
                Self::flush_run(&mut run, &mut out);
                out.push(Self::from_element(n, depth + 1)?);
            } else if let Some(text) = n.text().filter(|_| mixed && n.is_text()) {
                run.push_str(text);
            }
        }
        Self::flush_run(&mut run, &mut out);
        Ok(out)
    }

    fn flush_run(run: &mut String, out: &mut Vec<XmlNode>) {
        let text = run.trim();
        if !text.is_empty() {
            out.push(XmlNode {
                name: TEXT_NODE_NAME.to_string(),
                attributes: Vec::new(),
                text: Some(text.to_string()),
                children: Vec::new(),
                xmlns: Vec::new(),
                raw: None,
            });
        }
        run.clear();
    }
}

/// Name given to the synthetic child that carries a text run in mixed content.
pub const TEXT_NODE_NAME: &str = "#text";

/// Path segments for `node`'s children, in order: the plain element name
/// when it's unique among its siblings, `name[k]` (`k` = 0-based rank among
/// same-named siblings) when it repeats. Without the index, sibling
/// elements sharing a tag name shared one path -- `--paths` printed
/// duplicates, `--path` could only ever reach the first, and the TUI's
/// collapse/tag state (keyed by path) hit every same-named sibling at once
/// (issue #118). `[` isn't a legal XML name character, so `name[k]` can
/// never collide with a real element name. Computed for all children in one
/// pass so a wide parent (10k `<item>`s) stays linear, not quadratic.
pub fn child_segments(node: &XmlNode) -> Vec<String> {
    let mut totals: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for child in &node.children {
        *totals.entry(child.name.as_str()).or_default() += 1;
    }
    let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    node.children
        .iter()
        .map(|child| {
            if totals[child.name.as_str()] == 1 {
                return child.name.clone();
            }
            let rank = seen.entry(child.name.as_str()).or_default();
            let segment = format!("{}[{}]", child.name, rank);
            *rank += 1;
            segment
        })
        .collect()
}

/// Splits a trailing `[k]` sibling index off a path segment, if present.
fn split_sibling_index(segment: &str) -> (&str, Option<usize>) {
    segment
        .strip_suffix(']')
        .and_then(|s| s.rsplit_once('['))
        .and_then(|(name, k)| k.parse::<usize>().ok().map(|k| (name, Some(k))))
        .unwrap_or((segment, None))
}

/// A bare `name` still resolves to the first same-named child (unchanged
/// behavior for every existing script); `name[k]` picks the k-th.
/// Serializes an element back to XML text (names, namespaces, attributes,
/// text, children).
pub fn to_xml_string(node: &XmlNode) -> String {
    to_xml_string_in_scope(node, &node.xmlns)
}

/// Adds `inner`'s declarations to `scope`, the nearer one winning per prefix.
pub fn merge_xmlns(scope: &mut Vec<(String, String)>, inner: &[(String, String)]) {
    for (prefix, uri) in inner {
        scope.retain(|(p, _)| p != prefix);
        scope.push((prefix.clone(), uri.clone()));
    }
}

/// `to_xml_string` with `xmlns` declared on the top element, so a subtree cut
/// out of a document still parses. Elements are indented, except where
/// whitespace means something (then the source is written as it was).
pub fn to_xml_string_in_scope(node: &XmlNode, xmlns: &[(String, String)]) -> String {
    if node.name == TEXT_NODE_NAME {
        return escape_xml(node.text.as_deref().unwrap_or(""));
    }
    let mut out = String::new();
    write_element(node, xmlns, 0, &mut out);
    out
}

fn write_element(node: &XmlNode, xmlns: &[(String, String)], depth: usize, out: &mut String) {
    out.push_str(&format!("<{}", node.name));
    for (prefix, uri) in xmlns {
        let colon = if prefix.is_empty() { "" } else { ":" };
        out.push_str(&format!(" xmlns{colon}{prefix}=\"{}\"", escape_xml(uri)));
    }
    for (k, v) in &node.attributes {
        out.push_str(&format!(" {k}=\"{}\"", escape_xml(v)));
    }
    if node.raw.is_none() && node.text.is_none() && node.children.is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    write_content(node, depth, out);
    out.push_str(&format!("</{}>", node.name));
}

fn write_content(node: &XmlNode, depth: usize, out: &mut String) {
    if let Some(raw) = &node.raw {
        out.push_str(raw);
    } else if let Some(t) = &node.text {
        out.push_str(&escape_xml(t));
    } else if node.children.iter().any(|c| c.name == TEXT_NODE_NAME) {
        for c in &node.children {
            out.push_str(&to_xml_string_in_scope(c, &c.xmlns));
        }
    } else {
        for c in &node.children {
            out.push_str(&format!("\n{}", "  ".repeat(depth + 1)));
            write_element(c, &c.xmlns, depth + 1, out);
        }
        out.push_str(&format!("\n{}", "  ".repeat(depth)));
    }
}

/// The source between `el`'s start and end tags.
fn inner_xml<'a>(el: roxmltree::Node<'a, '_>) -> Option<&'a str> {
    let source = &el.document().input_text()[el.range()];
    let start = find_tag_end(source.as_bytes(), 0)? + 1;
    let end = source.rfind("</")?;
    (start < end).then(|| &source[start..end])
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Like `find_xml_path`, but a final `@name` segment resolves to a synthetic
/// leaf holding that attribute's value (what the TUI shows for it).
pub fn find_xml_path_or_attr<'a>(
    node: &'a XmlNode,
    path: &str,
) -> Result<std::borrow::Cow<'a, XmlNode>, crate::json_tree::PathError> {
    let mut segments = crate::json_tree::split_path_segments(path);
    let attr = segments
        .last()
        .and_then(|s| s.strip_prefix('@'))
        .map(str::to_string);
    let Some(attr) = attr else {
        return find_xml_path(node, path).map(std::borrow::Cow::Borrowed);
    };
    segments.pop();
    let parent = find_xml_path(node, &segments.join("."))?;
    match parent.attributes.iter().find(|(k, _)| *k == attr) {
        Some((k, v)) => Ok(std::borrow::Cow::Owned(XmlNode {
            name: format!("@{k}"),
            attributes: vec![],
            text: Some(v.clone()),
            children: vec![],
            xmlns: vec![],
            raw: None,
        })),
        None => Err(crate::json_tree::PathError {
            segment: format!("@{attr}"),
            available: parent
                .attributes
                .iter()
                .map(|(k, _)| format!("@{k}"))
                .collect(),
            array_len: None,
        }),
    }
}

pub fn find_xml_path<'a>(
    node: &'a XmlNode,
    path: &str,
) -> Result<&'a XmlNode, crate::json_tree::PathError> {
    let mut current = node;
    for segment in crate::json_tree::split_path_segments(path) {
        let (name, index) = split_sibling_index(&segment);
        let found = current
            .children
            .iter()
            .filter(|c| c.name == name)
            .nth(index.unwrap_or(0));
        current = found.ok_or_else(|| {
            let mut available: Vec<String> = Vec::new();
            for c in &current.children {
                if !available.contains(&c.name) {
                    available.push(c.name.clone());
                }
            }
            crate::json_tree::PathError {
                segment,
                available,
                array_len: None,
            }
        })?;
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_element_with_attributes_text_and_children() {
        let xml = r#"<person id="1"><name>Alice</name></person>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        assert_eq!(
            node,
            XmlNode {
                name: "person".to_string(),
                attributes: vec![("id".to_string(), "1".to_string())],
                text: None,
                xmlns: vec![],
                raw: None,
                children: vec![XmlNode {
                    raw: None,
                    xmlns: vec![],
                    name: "name".to_string(),
                    attributes: vec![],
                    text: Some("Alice".to_string()),
                    children: vec![],
                }],
            }
        );
    }

    fn parse(xml: &str) -> XmlNode {
        XmlNode::from_document(&roxmltree::Document::parse(xml).unwrap()).unwrap()
    }

    fn shape(n: &XmlNode) -> Vec<(&str, Option<&str>)> {
        n.children
            .iter()
            .map(|c| (c.name.as_str(), c.text.as_deref()))
            .collect()
    }

    #[test]
    fn mixed_content_keeps_text_runs_in_document_order() {
        let n = parse("<r>lead<b/>mid<c>x</c>tail</r>");
        assert_eq!(n.text, None);
        assert_eq!(
            shape(&n),
            [
                ("#text", Some("lead")),
                ("b", None),
                ("#text", Some("mid")),
                ("c", Some("x")),
                ("#text", Some("tail")),
            ]
        );
    }

    #[test]
    fn mixed_content_handles_leading_only_and_trailing_only_text() {
        assert_eq!(
            shape(&parse("<r>a<b/></r>")),
            [("#text", Some("a")), ("b", None)]
        );
        assert_eq!(
            shape(&parse("<r><b/>z</r>")),
            [("b", None), ("#text", Some("z"))]
        );
    }

    #[test]
    fn whitespace_between_elements_is_not_mixed_content() {
        let n = parse("<r>\n  <a/>\n  <b/>\n</r>");
        assert_eq!(n.text, None);
        assert_eq!(shape(&n), [("a", None), ("b", None)]);
    }

    #[test]
    fn text_only_and_element_only_parents_keep_the_compact_form() {
        let leaf = parse("<r>a b</r>");
        assert_eq!(leaf.text.as_deref(), Some("a b"));
        assert!(leaf.children.is_empty());
        let split = parse("<r>a<!--c-->b</r>");
        assert_eq!(split.text.as_deref(), Some("a b"));
        assert!(split.children.is_empty());
    }

    #[test]
    fn cdata_counts_as_text_in_mixed_content_and_text_is_trimmed() {
        let n = parse("<r>  <![CDATA[raw <x>]]>  <b/></r>");
        assert_eq!(shape(&n), [("#text", Some("raw <x>")), ("b", None)]);
    }

    #[test]
    fn nested_mixed_content_and_attributes_survive() {
        let n = parse(r#"<r a="1">t<s k="v">u<i/></s></r>"#);
        assert_eq!(n.attributes, [("a".to_string(), "1".to_string())]);
        let s = &n.children[1];
        assert_eq!(s.attributes, [("k".to_string(), "v".to_string())]);
        assert_eq!(shape(s), [("#text", Some("u")), ("i", None)]);
    }

    #[test]
    fn mixed_text_joins_the_text_runs() {
        assert_eq!(parse("<r>a<b/>c</r>").mixed_text().as_deref(), Some("a c"));
        assert_eq!(parse("<r><b/></r>").mixed_text(), None);
        assert_eq!(parse("<r>a</r>").mixed_text(), None);
    }

    #[test]
    fn repeated_text_runs_get_indexed_path_segments() {
        let n = parse("<r>a<b/>c<b/>d</r>");
        assert_eq!(
            child_segments(&n),
            ["#text[0]", "b[0]", "#text[1]", "b[1]", "#text[2]"]
        );
    }

    #[test]
    fn wide_mixed_content_converts_every_run() {
        let body: String = (0..10_000).map(|i| format!("t{i}<e/>")).collect();
        let n = parse(&format!("<r>{body}</r>"));
        assert_eq!(n.children.len(), 20_000);
        assert_eq!(n.children[19_998].text.as_deref(), Some("t9999"));
    }

    #[test]
    fn finds_nested_path() {
        let xml = r#"<root><user><name>Alice</name></user></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let found = find_xml_path(&node, "user.name").unwrap();
        assert_eq!(found.text, Some("Alice".to_string()));
    }

    #[test]
    fn reports_first_unmatched_segment() {
        let xml = r#"<root><user><name>Alice</name></user></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let err = find_xml_path(&node, "user.missing.deeper").unwrap_err();
        assert_eq!(err.segment, "missing");
    }

    #[test]
    fn resolves_an_element_name_containing_a_literal_dot_when_it_is_backslash_escaped() {
        // XML's Name grammar allows `.` as a NameChar, so `<a.b>` is a
        // legitimate element name -- the same `--path` ambiguity as a
        // dotted JSON key (issue #61).
        let xml = r#"<root><a.b>hi</a.b></root>"#;
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let found = find_xml_path(&node, "a\\.b").unwrap();
        assert_eq!(found.text, Some("hi".to_string()));
    }

    #[test]
    fn rejects_xml_nested_past_the_max_depth_instead_of_overflowing_the_stack() {
        let depth = MAX_XML_DEPTH + 10;
        let xml = format!("{}leaf{}", "<a>".repeat(depth), "</a>".repeat(depth));
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let err = XmlNode::from_document(&doc).unwrap_err();
        assert!(err.contains("max depth"));
    }

    #[test]
    fn accepts_xml_nested_exactly_at_the_max_depth() {
        let depth = MAX_XML_DEPTH;
        let xml = format!("{}leaf{}", "<a>".repeat(depth), "</a>".repeat(depth));
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert!(XmlNode::from_document(&doc).is_ok());
    }

    #[test]
    fn nesting_precheck_rejects_input_far_too_deep_for_roxmltree_to_even_parse() {
        let depth = 50_000;
        let xml = format!("{}leaf{}", "<a>".repeat(depth), "</a>".repeat(depth));
        assert!(xml_nesting_exceeds(&xml, MAX_XML_DEPTH));
    }

    #[test]
    fn nesting_precheck_does_not_miscount_self_closing_siblings_as_depth() {
        let flat = "<a/>".repeat(MAX_XML_DEPTH * 2);
        assert!(!xml_nesting_exceeds(&flat, MAX_XML_DEPTH));
    }

    #[test]
    fn nesting_precheck_ignores_comments_and_doctypes() {
        let xml = format!(
            "<!DOCTYPE root><!-- a comment --><root>{}</root>",
            "<a>".repeat(MAX_XML_DEPTH - 2)
        );
        assert!(!xml_nesting_exceeds(&xml, MAX_XML_DEPTH));
    }

    #[test]
    fn nesting_precheck_accepts_shallow_wide_documents() {
        let wide = "<item>x</item>".repeat(10_000);
        assert!(!xml_nesting_exceeds(&wide, MAX_XML_DEPTH));
    }

    #[test]
    fn nesting_precheck_is_not_fooled_by_a_quoted_attribute_ending_in_slash_gt() {
        // A naive `tag.ends_with("/>")` check would misread this as
        // self-closing (the quoted attribute value itself ends in "/>"),
        // undercounting real depth and letting a deep document slip past
        // the guard straight into roxmltree's unguarded parser.
        let depth = MAX_XML_DEPTH + 10;
        let open = "<a attr=\"/>\">".repeat(depth);
        let close = "</a>".repeat(depth);
        let xml = format!("{open}leaf{close}");
        assert!(xml_nesting_exceeds(&xml, MAX_XML_DEPTH));

        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(doc.root_element().attribute("attr"), Some("/>"));
    }

    #[test]
    fn attribute_count_precheck_rejects_an_element_with_too_many_attributes() {
        let attrs: String = (0..MAX_XML_ATTRIBUTES_PER_ELEMENT + 10)
            .map(|i| format!(" a{i}=\"v\""))
            .collect();
        let xml = format!("<root{attrs}/>");
        assert!(xml_attribute_count_exceeds(
            &xml,
            MAX_XML_ATTRIBUTES_PER_ELEMENT
        ));
    }

    #[test]
    fn attribute_count_precheck_is_not_fooled_by_whitespace_around_the_equals_sign() {
        // XML's grammar allows `Eq ::= S? '=' S?`, so `a = "v"` is just as
        // valid as `a="v"`; a version that required the quote immediately
        // after `=` undercounted this form and let it slip past the guard.
        let attrs: String = (0..MAX_XML_ATTRIBUTES_PER_ELEMENT + 10)
            .map(|i| format!(" a{i} = \"v\""))
            .collect();
        let xml = format!("<root{attrs}/>");
        assert!(xml_attribute_count_exceeds(
            &xml,
            MAX_XML_ATTRIBUTES_PER_ELEMENT
        ));
    }

    #[test]
    fn attribute_count_precheck_accepts_an_element_at_exactly_the_limit() {
        let attrs: String = (0..MAX_XML_ATTRIBUTES_PER_ELEMENT)
            .map(|i| format!(" a{i}=\"v\""))
            .collect();
        let xml = format!("<root{attrs}/>");
        assert!(!xml_attribute_count_exceeds(
            &xml,
            MAX_XML_ATTRIBUTES_PER_ELEMENT
        ));
    }

    #[test]
    fn attribute_count_precheck_sums_per_element_not_across_the_whole_document() {
        // Many elements each with a normal attribute count must not trip
        // the guard just because the document as a whole has many attributes.
        let xml: String = (0..MAX_XML_ATTRIBUTES_PER_ELEMENT * 2)
            .map(|i| format!("<item a=\"{i}\"/>"))
            .collect();
        let xml = format!("<root>{xml}</root>");
        assert!(!xml_attribute_count_exceeds(
            &xml,
            MAX_XML_ATTRIBUTES_PER_ELEMENT
        ));
    }

    /// Every element written from `xml` must parse on its own.
    fn exported(xml: &str, path: &str) -> String {
        let root = parse(xml);
        let mut scope = root.xmlns.clone();
        let mut segments = Vec::new();
        for segment in path.split('.').filter(|s| !s.is_empty()) {
            segments.push(segment);
            let node = find_xml_path(&root, &segments.join(".")).unwrap();
            merge_xmlns(&mut scope, &node.xmlns);
        }
        let out = to_xml_string_in_scope(find_xml_path(&root, path).unwrap(), &scope);
        roxmltree::Document::parse(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        out
    }

    const NS: &str = r#"<o:a xmlns:o="urn:o" xmlns="urn:d" xmlns:x="urn:x?a=1&amp;b=2"><o:b x:k="v"><c><o:d/></c></o:b></o:a>"#;

    #[test]
    fn a_cut_out_subtree_declares_the_namespaces_it_inherited() {
        let out = exported(NS, "o:b.c");
        assert!(out.contains(r#"xmlns:o="urn:o""#), "{out}");
        assert!(out.contains(r#"xmlns="urn:d""#), "{out}");
        assert!(out.contains("urn:x?a=1&amp;b=2"), "{out}");
    }

    #[test]
    fn the_whole_document_round_trips_with_each_declaration_once() {
        let out = to_xml_string(&parse(NS));
        assert_eq!(out.matches("xmlns").count(), 3, "{out}");
        assert_eq!(parse(&out), parse(NS));
    }

    #[test]
    fn redeclared_and_undeclared_namespaces_survive() {
        let xml =
            r#"<a xmlns="urn:1" xmlns:p="urn:p1"><b xmlns="" xmlns:p="urn:p2"><p:c/></b></a>"#;
        assert_eq!(parse(&to_xml_string(&parse(xml))), parse(xml));
        let out = exported(xml, "b");
        assert!(out.contains("urn:p2") && !out.contains("urn:p1"), "{out}");
    }

    #[test]
    fn mixed_content_and_its_text_rows_are_written_as_text() {
        let root = parse("<p>Hi <b>there</b> &amp; bye</p>");
        let out = to_xml_string(&root);
        assert!(!out.contains("#text"), "{out}");
        roxmltree::Document::parse(&out).unwrap();
        assert_eq!(to_xml_string(&root.children[2]), "&amp; bye");
    }

    #[test]
    fn export_keeps_inline_spacing_comments_and_cdata() {
        for xml in [
            "<p>Deliver <b>now</b>, ring <i>twice</i> please.</p>",
            "<p><b>a</b> <i>b</i> c</p>",
            "<s><![CDATA[a < b && c]]></s>",
            "<a>  padded  </a>",
            "<a><!-- why --></a>",
            "<a xml:space=\"preserve\"> <b/> </a>",
        ] {
            assert_eq!(to_xml_string(&parse(xml)), xml);
        }
    }

    #[test]
    fn export_indents_element_only_content() {
        let out = to_xml_string(&parse("<a><b><c>1</c></b><d/></a>"));
        assert_eq!(out, "<a>\n  <b>\n    <c>1</c>\n  </b>\n  <d/>\n</a>");
        assert_eq!(parse(&out), parse("<a><b><c>1</c></b><d/></a>"));
    }

    #[test]
    fn a_comment_does_not_split_a_text_run() {
        let root = parse("<p><b/>one <!-- x --> two</p>");
        let texts: Vec<_> = root
            .children
            .iter()
            .filter_map(|c| c.text.clone())
            .collect();
        assert_eq!(texts, ["one  two"]);
    }
}
