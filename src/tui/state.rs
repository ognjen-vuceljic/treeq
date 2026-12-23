use super::flatten::{Order, flatten_json_in, flatten_xml_in};
use crate::color::Color as TqColor;
use crate::json_tree::JsonNode;
use crate::xml_tree::XmlNode;
use ratatui::style::Color;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

/// Dim/dark tints rather than raw ANSI hues: a full-saturation background
/// washes out the foreground text layered on top of it. Kept at roughly the
/// same luminance so no tag stands out as brighter or dimmer than another.
const TAG_PALETTE: [Color; 8] = [
    Color::Rgb(90, 30, 30), // red
    Color::Rgb(30, 45, 90), // blue
    Color::Rgb(85, 30, 85), // magenta
    Color::Rgb(30, 80, 45), // green
    Color::Rgb(90, 80, 25), // yellow
    Color::Rgb(25, 80, 85), // cyan
    Color::Rgb(85, 85, 85), // white/light gray
    Color::Rgb(60, 60, 60), // gray
];

/// Pale pastels for light terminals, where the dark tints would be muddy.
const TAG_PALETTE_LIGHT: [Color; 8] = [
    Color::Rgb(255, 214, 214),
    Color::Rgb(214, 226, 255),
    Color::Rgb(242, 214, 255),
    Color::Rgb(214, 245, 222),
    Color::Rgb(255, 245, 200),
    Color::Rgb(207, 242, 245),
    Color::Rgb(225, 225, 225),
    Color::Rgb(205, 205, 205),
];

/// `tag` is 1-based; out-of-range values wrap rather than panic.
pub(super) fn tag_color(tag: u8) -> Color {
    let idx = (tag.saturating_sub(1) as usize) % TAG_PALETTE.len();
    if crate::color::theme() == crate::color::Theme::Light {
        TAG_PALETTE_LIGHT[idx]
    } else {
        TAG_PALETTE[idx]
    }
}

/// Cycled by nesting depth for a line's indent+marker span, so the eye can
/// track "which level am I at" the way editor indent-guides do -- the same
/// structural cue as `render.rs`'s `paint_depth`, just as ratatui `Color`s
/// instead of raw ANSI codes. Depth 0 matches `ratatui_color(Structural)`'s
/// existing `DarkGray` exactly, so a flat/shallow document looks unchanged.
const DEPTH_TINT_PALETTE: [Color; 6] = [
    Color::DarkGray,
    Color::Rgb(70, 90, 130),  // dim blue
    Color::Rgb(60, 110, 110), // dim cyan
    Color::Rgb(70, 105, 70),  // dim green
    Color::Rgb(110, 70, 110), // dim magenta
    Color::Rgb(115, 100, 60), // dim yellow
];

const DEPTH_TINT_PALETTE_LIGHT: [Color; 6] = [
    Color::Rgb(160, 161, 167),
    Color::Rgb(120, 150, 205),
    Color::Rgb(100, 170, 170),
    Color::Rgb(120, 170, 120),
    Color::Rgb(180, 120, 180),
    Color::Rgb(185, 160, 90),
];

pub(super) fn depth_tint_color(depth: usize) -> Color {
    let palette = if crate::color::theme() == crate::color::Theme::Light {
        &DEPTH_TINT_PALETTE_LIGHT
    } else {
        &DEPTH_TINT_PALETTE
    };
    palette[depth % palette.len()]
}

pub(super) struct Line {
    pub(super) depth: usize,
    pub(super) key: String,
    pub(super) value: Option<(String, TqColor)>,
    pub(super) path: Vec<String>,
    pub(super) has_children: bool,
    /// True only for the synthetic "N more (Tab to show all)" line, so a
    /// real key spelled the same way is never mistaken for it.
    pub(super) is_array_summary: bool,
    /// `[3]` / `{2}` / `(4)`: how many children a container has, shown dim
    /// after its key (issue #134). `None` for scalars and empty containers.
    pub(super) count_label: Option<String>,
    /// Human-readable type/size, e.g. "object (3 fields)", "string (5 chars)".
    pub(super) type_label: String,
}

/// The parsed document, for the few actions (yank value) that need more than
/// the flattened lines.
#[derive(Clone, Copy, Default)]
pub(super) enum Source<'a> {
    #[default]
    None,
    Json(&'a JsonNode),
    Xml(&'a XmlNode),
}

pub(super) struct AppState<'a> {
    /// Active `&` filter: only matching lines (and their ancestors) show.
    pub(super) filter: Option<String>,
    /// `all_paths` is built on first use (search, filter, goto, popup), not at
    /// startup: it holds a path and a string per node, which is most of the
    /// TUI's memory (issue #133).
    pub(super) all_paths_built: bool,
    /// Popup matches (indices into `all_paths`) for the query they were
    /// computed for, so a redraw doesn't re-run the fuzzy match over every node.
    pub(super) popup_cache: std::cell::RefCell<Option<(String, Vec<usize>)>>,
    /// True while the filter's text is being typed.
    pub(super) filter_typing: bool,
    /// `Some` while typing a `:` jump-to-path.
    pub(super) goto_input: Option<String>,
    pub(super) source: Source<'a>,
    pub(super) lines: Vec<Line>,
    pub(super) collapsed: HashSet<Vec<String>>,
    pub(super) all_container_paths: HashSet<Vec<String>>,
    /// Arrays expanded past the default preview limit. Collapsing an
    /// array's own line clears its entry, so re-expanding it starts
    /// truncated again.
    pub(super) array_overrides: HashSet<Vec<String>>,
    /// Tagged nodes, keyed by path; in-memory only.
    pub(super) tags: HashMap<Vec<String>, u8>,
    pub(super) cursor: usize,
    pub(super) search: String,
    pub(super) searching: bool,
    pub(super) use_color: bool,
    pub(super) status_message: Option<String>,
    pub(super) help_visible: bool,
    /// First legend row shown; `render` clamps it to the content.
    pub(super) help_scroll: Cell<usize>,
    /// False for XML. Gates the `Y` (yank as jq path) binding.
    pub(super) is_json: bool,
    /// `Cell` so `render()` can update it without needing `&mut AppState`.
    pub(super) scroll_offset: Cell<usize>,
    /// Number of tree rows visible inside the list's border, set by
    /// `render_tree` on every frame; read by `H`/`M`/`L` and PgUp/PgDn to
    /// know the current viewport's extent. `0` until the first frame draws.
    pub(super) viewport_height: Cell<usize>,
    /// Every node's path and search text (dotted path plus `: value` for a
    /// leaf), independent of collapse state, so search can reach collapsed
    /// subtrees and match key/value combos.
    pub(super) all_paths: Vec<(Vec<String>, String)>,
    /// A search match found outside the visible lines: consumed by
    /// `rebuild_json_lines`/`rebuild_xml_lines` once `lines` is rebuilt.
    pub(super) pending_cursor_path: Option<Vec<String>>,
    /// Which occurrence (0-based) of `pending_cursor_path` to land on, for
    /// the rare case multiple lines share the exact same path -- XML
    /// sibling elements with the same tag name have no per-instance
    /// disambiguation the way a JSON array's `[N]` index segment does, so
    /// `["book"]` can identify several distinct lines at once. Ignored
    /// (i.e. always the first occurrence) by every caller except
    /// `cycle_search_match`, which is the one place cycling through
    /// several same-path matches actually needs to land on a *specific*
    /// one rather than always the first (see issue #75's regression: a
    /// naive first-match resolution got Tab-cycling permanently stuck on
    /// one line whenever matches shared a path).
    pub(super) pending_cursor_occurrence: usize,
    /// Digits typed so far for a pending count-prefixed jump (`g` + digits
    /// + arrow). Capped at 6 digits to stay a safely parseable `usize`.
    pub(super) count_buffer: Option<String>,
    /// True while the whole-document search popup (`F`) is open.
    pub(super) popup_visible: bool,
    /// Separate from `search` so opening the popup doesn't clobber it.
    pub(super) popup_query: String,
    pub(super) popup_selected: usize,
    pub(super) inspect_visible: bool,
    /// First visible row of the inspect popup's (possibly wrapped) content;
    /// a `Cell` so `render` can clamp it to the real content height.
    pub(super) inspect_scroll: Cell<usize>,
    /// `z` was pressed: the next digit picks an expand-to-depth level.
    pub(super) awaiting_depth: bool,
    pub(super) popup_scroll_offset: Cell<usize>,
    /// `--pick`: Enter prints the current path and exits, instead of doing
    /// nothing.
    pub(super) pick_mode: bool,
    /// Set by `handle_key` when `pick_mode` and Enter is pressed;
    /// `tui.rs`'s `run_loop` reads and prints it after leaving the
    /// alternate screen.
    pub(super) pick_result: Option<String>,
    /// Line index where `V` (visual-line select) was pressed. `Some` means
    /// visual mode is active; the selected range is
    /// `min(anchor, cursor)..=max(anchor, cursor)`.
    pub(super) visual_anchor: Option<usize>,
    /// `s`: show object keys alphabetically (view only; JSON/YAML/TOML).
    pub(super) sort_keys: bool,
    /// `S`: sorts applied to single nodes, and the prompt choosing one.
    pub(super) node_sort: super::node_sort::NodeSorts,

    /// `[` / `]` / `Ctrl+o`: where big cursor jumps came from.
    pub(super) history: super::history::JumpHistory,
    /// `Some` while the `w` (write subtree to file) prompt is open.
    pub(super) export: Option<super::export::ExportPrompt>,
    /// `Some` while the `t` table view is open.
    pub(super) table: Option<super::table::TableView>,
}

/// Source of truth for the in-app help overlay; cross-checked by a test
/// against README.md's keybindings table.
pub(super) const HELP_LEGEND: &[(&str, &str)] = &[
    ("↑ / ↓", "move cursor (or j/k)"),
    ("g", "count-jump: digits+↑/↓; gg/G: first/last"),
    ("Tab / Space", "open ▾ / close ▸ a node (or h/l)"),
    ("Backspace", "collapse parent (Shift+C: all ancestors)"),
    ("S", "sort this node's children by a key"),
    ("/", "fuzzy search (Tab: cycle; n/N: repeat)"),
    ("F / : / &", "search popup / jump to path / filter"),
    ("i", "inspect node (type, path, tag, full value)"),
    ("z1-9", "expand to depth N"),
    ("1-8 / x", "tag / untag node / clear all tags"),
    ("r", "reload file (keeps folds, tags, cursor)"),
    ("y / Y / v / w", "yank path / jq path / value / write file"),
    ("c / e / s / t", "collapse / expand all / sort keys / table"),
    ("V", "visual select (j/k extend; l/h/c/e/Y apply)"),
    ("H / M / L", "jump to top/middle/bottom of viewport"),
    ("PgUp / PgDn", "page up / down (Ctrl+d/u: half)"),
    ("[ / ]", "jump history back / forward (Ctrl+o: back)"),
    ("? / q", "toggle this help / quit (Esc too)"),
];

fn apply_pending_cursor_path(state: &mut AppState) {
    if let Some(path) = state.pending_cursor_path.take() {
        let occurrence = std::mem::take(&mut state.pending_cursor_occurrence);
        super::keys::move_cursor_to_nth_path(state, &path, occurrence);
    }
}

/// Builds the search index the first time something needs it.
pub(super) fn ensure_all_paths(state: &mut AppState) {
    if state.all_paths_built {
        return;
    }
    state.all_paths_built = true;
    match state.source {
        Source::Json(node) => {
            super::flatten::collect_all_paths_json(node, &[], &mut state.all_paths)
        }
        Source::Xml(node) => super::flatten::collect_all_paths_xml(node, &[], &mut state.all_paths),
        Source::None => {}
    }
}

/// Hides lines that neither match the `&` filter nor sit on the way to (or
/// under) a match. Matching reuses the search index (`all_paths`).
fn apply_filter(state: &mut AppState) {
    let Some(filter) = state.filter.as_deref().filter(|f| !f.is_empty()) else {
        return;
    };
    let (matches, ancestors) = filter_sets(state, filter);
    state.lines.retain(|l| {
        ancestors.contains(&l.path) || (0..=l.path.len()).any(|n| matches.contains(&l.path[..n]))
    });
}

fn filter_sets(state: &AppState, filter: &str) -> (HashSet<Vec<String>>, HashSet<Vec<String>>) {
    let mut matches = HashSet::new();
    let mut ancestors = HashSet::new();
    for (path, text) in &state.all_paths {
        if super::keys::fuzzy_matches(text, filter) {
            for n in 1..=path.len() {
                ancestors.insert(path[..n].to_vec());
            }
            matches.insert(path.clone());
        }
    }
    (matches, ancestors)
}

/// Expands every ancestor of a filter match so matches inside collapsed
/// subtrees are reachable.
pub(super) fn expand_filter_matches(state: &mut AppState) {
    let Some(filter) = state.filter.clone().filter(|f| !f.is_empty()) else {
        return;
    };
    let (_, ancestors) = filter_sets(state, &filter);
    for path in ancestors {
        state.collapsed.remove(&path);
        state.array_overrides.insert(path);
    }
}

pub(super) fn rebuild_json_lines(state: &mut AppState, node: &JsonNode) {
    let mut lines = Vec::new();
    flatten_json_in(
        node,
        &[],
        0,
        &state.collapsed,
        &state.array_overrides,
        Order {
            keys: state.sort_keys,
            nodes: &state.node_sort.map,
        },
        &mut lines,
    );
    state.lines = lines;
    apply_filter(state);
    apply_pending_cursor_path(state);
    state.cursor = state.cursor.min(state.lines.len().saturating_sub(1));
}

pub(super) fn rebuild_xml_lines(state: &mut AppState, node: &XmlNode) {
    let mut lines = Vec::new();
    let order = Order {
        keys: state.sort_keys,
        nodes: &state.node_sort.map,
    };
    flatten_xml_in(node, &[], 0, &state.collapsed, order, &mut lines);
    state.lines = lines;
    apply_filter(state);
    apply_pending_cursor_path(state);
    state.cursor = state.cursor.min(state.lines.len().saturating_sub(1));
}

/// The same palette the static renderer's truecolor tier uses
/// (`color::rgb_for`), so the two can't drift. `Structural` is the flat
/// `DarkGray` on a dark theme (a gray that still reads on light backgrounds
/// on the light one).
pub(super) fn ratatui_color(color: TqColor) -> Color {
    let theme = crate::color::theme();
    match crate::color::rgb_for(color, theme) {
        Some((r, g, b)) => Color::Rgb(r, g, b),
        None if theme == crate::color::Theme::Light => Color::Rgb(160, 161, 167),
        None => Color::DarkGray,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_each_type_color_to_a_distinct_truecolor_ratatui_color() {
        let colors = [
            ratatui_color(TqColor::Key),
            ratatui_color(TqColor::Str),
            ratatui_color(TqColor::Number),
            ratatui_color(TqColor::True),
            ratatui_color(TqColor::False),
            ratatui_color(TqColor::Null),
            ratatui_color(TqColor::Url),
            ratatui_color(TqColor::Date),
        ];
        let unique: HashSet<Color> = colors.into_iter().collect();
        assert_eq!(unique.len(), 8, "every semantic color must be distinct");
        for c in colors {
            assert!(
                matches!(c, Color::Rgb(..)),
                "expected a truecolor Rgb value, got {c:?}"
            );
        }
    }

    #[test]
    fn structural_stays_the_original_flat_dark_gray() {
        assert_eq!(ratatui_color(TqColor::Structural), Color::DarkGray);
    }

    #[test]
    fn all_8_tags_get_distinct_colors() {
        let colors: HashSet<Color> = (1..=8).map(tag_color).collect();
        assert_eq!(
            colors.len(),
            8,
            "the expanded 1-8 tag palette must not repeat a color"
        );
    }

    #[test]
    fn tag_colors_are_dim_rgb_tints_not_harsh_ansi_blocks() {
        for tag in 1..=8 {
            match tag_color(tag) {
                Color::Rgb(r, g, b) => {
                    let max_channel = r.max(g).max(b);
                    assert!(
                        (50..=100).contains(&max_channel),
                        "tag {tag}'s peak channel must stay in a consistent dim band, got rgb({r}, {g}, {b})"
                    );
                }
                other => panic!("tag {tag}'s color must be Rgb, got {other:?}"),
            }
        }
    }

    #[test]
    fn tag_color_wraps_instead_of_panicking_outside_the_palette() {
        assert_eq!(tag_color(0), tag_color(1));
        assert_eq!(tag_color(9), tag_color(1));
    }

    #[test]
    fn depth_tint_colors_cycle_through_one_full_palette_without_repeats() {
        let colors: HashSet<Color> = (0..DEPTH_TINT_PALETTE.len())
            .map(depth_tint_color)
            .collect();
        assert_eq!(colors.len(), DEPTH_TINT_PALETTE.len());
    }

    #[test]
    fn depth_tint_wraps_around_past_the_palette_length() {
        assert_eq!(
            depth_tint_color(0),
            depth_tint_color(DEPTH_TINT_PALETTE.len())
        );
    }

    #[test]
    fn depth_zero_matches_the_original_structural_dark_gray() {
        assert_eq!(depth_tint_color(0), Color::DarkGray);
    }

    fn state_with_cursor(cursor: usize) -> AppState<'static> {
        AppState {
            lines: Vec::new(),
            collapsed: HashSet::new(),
            all_container_paths: HashSet::new(),
            array_overrides: HashSet::new(),
            tags: HashMap::new(),
            cursor,
            search: String::new(),
            searching: false,
            use_color: false,
            status_message: None,
            help_visible: false,
            help_scroll: Default::default(),
            is_json: true,
            scroll_offset: std::cell::Cell::new(0),
            viewport_height: std::cell::Cell::new(0),
            all_paths: Vec::new(),
            pending_cursor_path: None,
            sort_keys: false,

            history: Default::default(),

            export: None,

            table: None,
            node_sort: Default::default(),
            pending_cursor_occurrence: 0,
            awaiting_depth: false,
            inspect_scroll: std::cell::Cell::new(0),
            count_buffer: None,
            popup_visible: false,
            popup_query: String::new(),
            popup_selected: 0,
            inspect_visible: false,
            popup_scroll_offset: std::cell::Cell::new(0),
            pick_mode: false,
            pick_result: None,
            visual_anchor: None,
            goto_input: None,
            filter: None,
            filter_typing: false,
            all_paths_built: false,
            popup_cache: Default::default(),
            source: Default::default(),
        }
    }

    #[test]
    fn rebuild_json_lines_repopulates_lines_from_the_tree() {
        let node = JsonNode::from_value(&serde_json::json!({"a": 1, "b": 2}));
        let mut state = state_with_cursor(0);
        rebuild_json_lines(&mut state, &node);
        assert_eq!(state.lines.len(), 2);
    }

    #[test]
    fn rebuild_json_lines_clamps_cursor_when_collapsing_shrinks_the_list() {
        let node = JsonNode::from_value(&serde_json::json!({"a": {"b": 1}}));
        let mut state = state_with_cursor(1);
        rebuild_json_lines(&mut state, &node);
        assert_eq!(state.lines.len(), 2);
        state.collapsed.insert(vec!["a".to_string()]);
        state.cursor = 1;
        rebuild_json_lines(&mut state, &node);
        assert_eq!(state.lines.len(), 1);
        assert_eq!(state.cursor, 0);
    }

    #[test]
    fn rebuild_xml_lines_repopulates_lines_from_the_tree() {
        let doc = roxmltree::Document::parse("<root><a/><b/></root>").unwrap();
        let node = XmlNode::from_document(&doc).unwrap();
        let mut state = state_with_cursor(5);
        rebuild_xml_lines(&mut state, &node);
        assert_eq!(state.lines.len(), 2);
        assert_eq!(state.cursor, 1);
    }

    #[test]
    fn rebuild_resolves_a_pending_cursor_path_to_its_new_index() {
        let node = JsonNode::from_value(&serde_json::json!({"a": {"b": 1}, "c": 2}));
        let mut state = state_with_cursor(0);
        state.pending_cursor_path = Some(vec!["c".to_string()]);
        rebuild_json_lines(&mut state, &node);
        assert_eq!(state.lines[state.cursor].path, vec!["c".to_string()]);
        assert!(
            state.pending_cursor_path.is_none(),
            "a resolved pending path must be cleared"
        );
    }

    #[test]
    fn rebuild_leaves_cursor_alone_when_the_pending_path_is_not_present() {
        let node = JsonNode::from_value(&serde_json::json!({"a": 1}));
        let mut state = state_with_cursor(0);
        state.pending_cursor_path = Some(vec!["missing".to_string()]);
        rebuild_json_lines(&mut state, &node);
        assert_eq!(state.cursor, 0);
        assert!(state.pending_cursor_path.is_none());
    }
}
