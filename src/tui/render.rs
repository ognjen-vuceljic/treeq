use super::flatten::display_path;
use super::keys::{
    array_path_for_summary_line, fuzzy_match_char_indices, is_array_index_segment,
    line_search_text, popup_match_entries,
};
use super::state::{
    AppState, HELP_LEGEND, Line, Source, depth_tint_color, ratatui_color, tag_color,
};
use crate::color::Color as TqColor;
use ratatui::prelude::*;
use ratatui::text::Line as RtLine;
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph};

/// Splits `text` into spans, adding `Modifier::UNDERLINED` on top of
/// `base_style` for exactly the char positions in `highlight` -- lets a
/// fuzzy/non-contiguous match (from `fuzzy_match_char_indices`) underline
/// the individual matched characters instead of the whole span.
/// Cursor row background in color mode: a soft tint that keeps each span's
/// syntax color, instead of `REVERSED` inverting them all into one harsh
/// block (issue #140). `REVERSED` stays the no-color fallback, where a
/// background tint would be the only thing a NO_COLOR user can't rely on.
const CURSOR_BG: Color = Color::Rgb(55, 62, 80);
const CURSOR_BG_LIGHT: Color = Color::Rgb(222, 228, 240);

fn is_light() -> bool {
    crate::color::theme() == crate::color::Theme::Light
}

fn cursor_bg() -> Color {
    if is_light() {
        CURSOR_BG_LIGHT
    } else {
        CURSOR_BG
    }
}

fn cursor_style(use_color: bool) -> Style {
    if use_color {
        Style::default().bg(cursor_bg())
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    }
}

/// Rounded border shared by every block; popups also get a `Key`-colored
/// border in color mode so they read as floating cards (issue #144).
fn rounded_block<'a>(accent: bool, use_color: bool) -> Block<'a> {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded);
    if accent && use_color {
        block.border_style(Style::default().fg(ratatui_color(TqColor::Key)))
    } else {
        block
    }
}

fn highlighted_spans(
    text: &str,
    base_style: Style,
    highlight: &[usize],
    use_color: bool,
) -> Vec<Span<'static>> {
    if highlight.is_empty() {
        return vec![Span::styled(text.to_string(), base_style)];
    }
    let highlighted: std::collections::HashSet<usize> = highlight.iter().copied().collect();
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut run_is_highlighted = false;
    for (i, ch) in text.chars().enumerate() {
        let is_highlighted = highlighted.contains(&i);
        if !run.is_empty() && is_highlighted != run_is_highlighted {
            spans.push(styled_run(
                std::mem::take(&mut run),
                base_style,
                run_is_highlighted,
                use_color,
            ));
        }
        run.push(ch);
        run_is_highlighted = is_highlighted;
    }
    if !run.is_empty() {
        spans.push(styled_run(run, base_style, run_is_highlighted, use_color));
    }
    spans
}

/// Background for a search-matched character in color mode (issue #140): an
/// underline alone is easy to miss, so matches get a fzf-style amber block
/// with bright bold text (white keeps enough contrast against the amber
/// whatever syntax color the character had).
const MATCH_BG: Color = Color::Rgb(150, 110, 0);
const MATCH_BG_LIGHT: Color = Color::Rgb(255, 224, 110);

fn styled_run(
    text: String,
    base_style: Style,
    highlighted: bool,
    use_color: bool,
) -> Span<'static> {
    let style = match (highlighted, use_color) {
        (false, _) => base_style,
        (true, true) => base_style
            .bg(if is_light() { MATCH_BG_LIGHT } else { MATCH_BG })
            .fg(if is_light() {
                Color::Black
            } else {
                Color::White
            })
            .add_modifier(Modifier::BOLD),
        // No color to lean on (`NO_COLOR`): underline stays the cue.
        (true, false) => base_style.add_modifier(Modifier::UNDERLINED),
    };
    Span::styled(text, style)
}

/// A scalar value's style: its color, plus an underline for URLs so they
/// read as links.
fn value_style(color: TqColor, use_color: bool) -> Style {
    if !use_color {
        return Style::default();
    }
    let style = Style::default().fg(ratatui_color(color));
    if color == TqColor::Url {
        style.add_modifier(Modifier::UNDERLINED)
    } else {
        style
    }
}

/// The dimmed style shared by `: ` separators and `[N]` array indices
/// (issue #143), matching the static renderer's `Structural` dimming.
fn dim_style(use_color: bool) -> Style {
    if use_color {
        Style::default().fg(ratatui_color(TqColor::Structural))
    } else {
        Style::default()
    }
}

fn line_spans(line: &Line, open: bool, use_color: bool, search: &str) -> Vec<Span<'static>> {
    let indent = "  ".repeat(line.depth);
    // Leaves are padded to the marker's width so nesting reads as columns.
    let marker = match (line.has_children, open) {
        (true, true) => "▾ ",
        (true, false) => "▸ ",
        (false, _) => "  ",
    };
    let structural_style = if use_color {
        Style::default().fg(depth_tint_color(line.depth))
    } else {
        Style::default()
    };
    let key_style = if !use_color {
        Style::default()
    } else if is_array_index_segment(&line.key) {
        // `[N]` is position, not a name: dim it so real keys stand out.
        dim_style(use_color)
    } else {
        // Bold distinguishes a key from its value by weight, not just hue.
        let hue = if line.type_label.starts_with("attribute") {
            TqColor::Attr
        } else {
            TqColor::Key
        };
        Style::default()
            .fg(ratatui_color(hue))
            .add_modifier(Modifier::BOLD)
    };
    let (key_highlight, value_highlight) = search_highlight_ranges(line, search);
    let mut spans = vec![Span::styled(format!("{indent}{marker}"), structural_style)];
    spans.extend(highlighted_spans(
        &line.key,
        key_style,
        &key_highlight,
        use_color,
    ));
    if let Some(count) = &line.count_label {
        spans.push(Span::styled(format!(" {count}"), dim_style(use_color)));
    }
    if let Some((text, color)) = &line.value {
        spans.push(Span::styled(": ", dim_style(use_color)));
        spans.extend(highlighted_spans(
            text,
            value_style(*color, use_color),
            &value_highlight,
            use_color,
        ));
    }
    spans
}

/// Maps `fuzzy_match_char_indices`' positions (found against the line's
/// full dotted-path-plus-value search text) back onto what's actually
/// rendered on this row: `line.key` is only the *last* path segment, so a
/// match inside an ancestor segment earlier in the dotted path has nothing
/// to highlight here and is silently dropped (the whole document's match
/// list, `F`, shows the full path and highlights those positions instead).
fn search_highlight_ranges(line: &Line, search: &str) -> (Vec<usize>, Vec<usize>) {
    if search.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let full_text = line_search_text(line);
    let Some(indices) = fuzzy_match_char_indices(&full_text, search) else {
        return (Vec::new(), Vec::new());
    };
    let path_len = display_path(&line.path).chars().count();
    let key_len = line.key.chars().count();
    let key_start = path_len.saturating_sub(key_len);
    let value_start = path_len + 2; // ": " separator
    let key_highlight: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| i >= key_start && i < path_len)
        .map(|i| i - key_start)
        .collect();
    let value_highlight: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| i >= value_start)
        .map(|i| i - value_start)
        .collect();
    if key_highlight.is_empty() && value_highlight.is_empty() {
        // The match's characters all landed in an ancestor path segment
        // this row doesn't display (e.g. `line.key` is a child under a
        // matching parent) -- with no precise position to show, fall back
        // to underlining the whole key rather than a matching row landing
        // the cursor there with zero visual indication anything matched.
        return ((0..key_len).collect(), Vec::new());
    }
    (key_highlight, value_highlight)
}

pub(super) fn render(frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    if state.help_visible {
        render_help(frame, area, state.use_color, &state.help_scroll);
        return;
    }
    render_tree(frame, area, state);
    if state.popup_visible {
        // Floating card over the tree, not a full-screen replacement.
        let popup_area = centered_rect(90, 70, area);
        frame.render_widget(Clear, popup_area);
        render_search_popup(frame, popup_area, state);
    }
    if state.inspect_visible {
        let popup_area = inspect_popup_rect(state, area);
        frame.render_widget(Clear, popup_area);
        render_inspect_popup(frame, popup_area, state);
    }
    if state.table.is_some() {
        let popup_area = centered_rect(96, 90, area);
        frame.render_widget(Clear, popup_area);
        render_table_popup(frame, popup_area, state);
    }
}

/// The selected table cell: brighter than the row tint so it stands out.
fn cell_bg() -> Color {
    if is_light() {
        Color::Rgb(196, 208, 232)
    } else {
        Color::Rgb(84, 96, 128)
    }
}

fn table_cell_style(color: Option<TqColor>, use_color: bool) -> Style {
    match color {
        Some(c) if use_color => {
            let style = Style::default().fg(ratatui_color(c));
            if c == TqColor::Url {
                style.add_modifier(Modifier::UNDERLINED)
            } else {
                style
            }
        }
        _ => Style::default(),
    }
}

fn render_table_popup(frame: &mut Frame, area: Rect, state: &AppState) {
    use super::table::{self, GridRow};
    let Some(view) = state.table.as_ref() else {
        return;
    };
    let Some(items) = table::items_at(state, &view.path) else {
        return;
    };
    let use_color = state.use_color;
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let detail_h = match inner.height {
        0..=7 => 0,
        8..=11 => 4,
        _ => 6,
    };
    let grid_h = inner.height.saturating_sub(detail_h);
    let grid = table::build(
        view,
        items,
        grid_h.saturating_sub(2) as usize,
        inner.width as usize,
    );

    let left = if grid.first_col > 0 {
        format!(" ‹{}", grid.first_col)
    } else {
        String::new()
    };
    let right = if grid.hidden_right > 0 {
        format!(" {}›", grid.hidden_right)
    } else {
        String::new()
    };
    let arrow = |desc: bool| if desc { '↓' } else { '↑' };
    let sorted = view
        .sort
        .as_ref()
        .map(|(name, desc)| format!(" {}{name}", arrow(*desc)))
        .unwrap_or_default();
    let col_sorted = view
        .col_sort
        .map(|d| format!(" cols{}", arrow(d)))
        .unwrap_or_default();
    let title = format!(
        "Table {} {}×{} r{} c{}{sorted}{col_sorted}{left}{right}",
        display_path(&view.path),
        view.rows,
        view.columns.len(),
        view.row + 1,
        view.col + 1,
    );
    frame.render_widget(rounded_block(true, use_color).title(title), area);

    let dim = table_cell_style(Some(TqColor::Structural), use_color);
    let sep = Span::styled(" │ ", dim);
    let head_style = if use_color {
        Style::default()
            .fg(ratatui_color(TqColor::Key))
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let mut lines: Vec<RtLine> = Vec::new();
    let mut header = vec![Span::styled(format!("{:>1$}", "#", grid.index_width), dim)];
    for (i, h) in grid.header.iter().enumerate() {
        let style = if grid.first_col + i == view.col {
            head_style.add_modifier(Modifier::UNDERLINED)
        } else {
            head_style
        };
        header.push(sep.clone());
        header.push(Span::styled(h.clone(), style));
    }
    let rule_len: usize = header.iter().map(|s| s.content.chars().count()).sum();
    lines.push(RtLine::from(header));
    lines.push(RtLine::from(Span::styled("─".repeat(rule_len), dim)));
    for GridRow { pos, index, cells } in &grid.rows {
        let selected_row = *pos == view.row;
        let row_style = if selected_row {
            cursor_style(use_color)
        } else {
            Style::default()
        };
        let mut spans = vec![Span::styled(
            format!("{:>1$}", index, grid.index_width),
            dim.patch(row_style),
        )];
        for (i, cell) in cells.iter().enumerate() {
            spans.push(Span::styled(" │ ", dim.patch(row_style)));
            let mut style = table_cell_style(cell.color, use_color).patch(row_style);
            if selected_row && grid.first_col + i == view.col {
                style = if use_color {
                    style.bg(cell_bg()).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                };
            }
            spans.push(Span::styled(cell.text.clone(), style));
        }
        lines.push(RtLine::from(spans));
    }
    let grid_area = Rect {
        height: grid_h,
        ..inner
    };
    frame.render_widget(Paragraph::new(lines), grid_area);

    if detail_h > 0 {
        let detail_area = Rect {
            y: inner.y + grid_h,
            height: detail_h,
            ..inner
        };
        render_table_detail(frame, detail_area, state, head_style);
    }
}

/// Full value of the selected cell, wrapped; the table itself truncates.
fn render_table_detail(frame: &mut Frame, area: Rect, state: &AppState, head_style: Style) {
    let block = Block::default()
        .borders(Borders::TOP)
        .title("hjkl move · s sort rows · S sort cols · y copy cell · Esc closes");
    let body = block.inner(area);
    frame.render_widget(block, area);
    let Some((column, kind, text)) = super::table::selected_detail(state) else {
        return;
    };
    let mut lines = vec![RtLine::from(vec![
        Span::styled(column, head_style),
        Span::raw(format!("  ({kind})")),
    ])];
    let room = body.height.saturating_sub(1) as usize;
    let mut wrapped = wrap_text(&text, body.width as usize);
    if wrapped.len() > room {
        wrapped.truncate(room);
        if let Some(last) = wrapped.last_mut() {
            last.push('…');
        }
    }
    lines.extend(wrapped.into_iter().map(RtLine::from));
    frame.render_widget(Paragraph::new(lines), body);
}

/// Greedy word wrap into lines of at most `width` chars, hard-breaking any
/// single word longer than a line. Done by hand (not `Paragraph::wrap`) so
/// the exact row count is known up front -- the popup's height and its
/// scroll clamp both depend on it, and an estimate that under-counts would
/// leave the tail of a long value unreachable.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_len = 0;
    for word in text.split(' ') {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() > width {
            if current_len > 0 {
                lines.push(std::mem::take(&mut current));
            }
            let mut chunks = chars.chunks(width).map(|c| c.iter().collect::<String>());
            let last = chunks.next_back().unwrap_or_default();
            lines.extend(chunks);
            current_len = last.chars().count();
            current = last;
        } else if current_len == 0 {
            current = word.to_string();
            current_len = chars.len();
        } else if current_len + 1 + chars.len() <= width {
            current.push(' ');
            current.push_str(word);
            current_len += 1 + chars.len();
        } else {
            lines.push(std::mem::take(&mut current));
            current = word.to_string();
            current_len = chars.len();
        }
    }
    lines.push(current);
    lines
}

/// Width of the `value: ` / `type:  ` label column in the inspect popup.
const INSPECT_LABEL_WIDTH: usize = 7;

/// The inspect popup's rows for the node under the cursor, with the value
/// (issue #150) wrapped to `inner_width`.
fn inspect_lines(state: &AppState, inner_width: usize) -> Vec<RtLine<'static>> {
    let use_color = state.use_color;
    let label_style = Style::default().add_modifier(Modifier::BOLD);
    let path_style = if use_color {
        label_style.fg(ratatui_color(TqColor::Key))
    } else {
        label_style
    };
    let Some(line) = state.lines.get(state.cursor) else {
        return vec![RtLine::from("no node under the cursor")];
    };
    let real_path = if line.is_array_summary {
        array_path_for_summary_line(&line.path)
    } else {
        &line.path
    };
    // A container's type has no inherent scalar color; a leaf's type
    // reuses the exact color already computed for its value line, so
    // this can't drift out of sync with how the tree colors that
    // value (see the JSON/XML value-color mismatch this avoided in
    // issue #51's `infer_json_value_color`).
    let type_style = match (use_color, &line.value) {
        (true, Some((_, color))) => Style::default().fg(ratatui_color(*color)),
        (true, None) => Style::default().fg(ratatui_color(TqColor::Structural)),
        (false, _) => Style::default(),
    };
    let (tag_text, tag_style) = match state.tags.get(real_path) {
        Some(tag) => (
            format!("{tag}"),
            if use_color {
                Style::default().fg(tag_color(*tag))
            } else {
                Style::default()
            },
        ),
        None => ("none".to_string(), Style::default()),
    };
    let mut rows = vec![
        RtLine::from(vec![
            Span::styled("type:  ", label_style),
            Span::styled(line.type_label.clone(), type_style),
        ]),
        RtLine::from(vec![
            Span::styled("path:  ", label_style),
            Span::styled(display_path(real_path), path_style),
        ]),
        RtLine::from(vec![
            Span::styled("tag:   ", label_style),
            Span::styled(tag_text, tag_style),
        ]),
    ];
    // The array-preview marker's "N more" text is UI chrome, not a value.
    if let (Some((text, color)), false) = (&line.value, line.is_array_summary) {
        let style = value_style(*color, use_color);
        let wrapped = wrap_text(text, inner_width.saturating_sub(INSPECT_LABEL_WIDTH));
        for (i, chunk) in wrapped.into_iter().enumerate() {
            let label = if i == 0 { "value: " } else { "       " };
            rows.push(RtLine::from(vec![
                Span::styled(label, label_style),
                Span::styled(chunk, style),
            ]));
        }
    }
    rows
}

/// Sized to the content (capped at 80% of the screen) rather than a fixed
/// fraction, so a short value doesn't float in a big empty card and a long
/// one gets room before it needs to scroll.
fn inspect_popup_rect(state: &AppState, area: Rect) -> Rect {
    let width = (area.width as u32 * 60 / 100).max(40.min(area.width as u32)) as u16;
    let rows = inspect_lines(state, width.saturating_sub(2) as usize).len() as u16;
    let max_height = (area.height as u32 * 80 / 100) as u16;
    let height = (rows + 2).min(max_height).max(5.min(area.height));
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width.min(area.width),
        height.min(area.height),
    )
}

fn render_inspect_popup(frame: &mut Frame, area: Rect, state: &AppState) {
    let inner_width = area.width.saturating_sub(2) as usize;
    let visible = area.height.saturating_sub(2) as usize;
    let rows = inspect_lines(state, inner_width);
    // Clamp here, where the real row count is known, and write it back so
    // holding `j` past the end doesn't bank invisible scroll.
    let max_scroll = rows.len().saturating_sub(visible);
    let scroll = state.inspect_scroll.get().min(max_scroll);
    state.inspect_scroll.set(scroll);
    let title = if max_scroll > 0 {
        "Inspect (j/k: scroll)"
    } else {
        "Inspect"
    };
    let paragraph = Paragraph::new(rows)
        .scroll((scroll as u16, 0))
        .block(rounded_block(true, state.use_color).title(title));
    frame.render_widget(paragraph, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(vertical[1])[1]
}

fn match_spans(
    path: &[String],
    text: &str,
    is_json: bool,
    use_color: bool,
    query: &str,
) -> Vec<Span<'static>> {
    // `path` is always raw, untrusted segments (unlike `text`, which the
    // caller already built via `flatten::search_text` with each segment
    // escaped) -- escaping here too keeps this span in sync with `text`'s
    // prefix and stops a malicious key/element name from reaching the
    // terminal unescaped through this rendering path specifically.
    let path_text = display_path(path);
    let value_text = text.strip_prefix(&format!("{path_text}: "));
    let path_style = if use_color {
        Style::default()
            .fg(ratatui_color(TqColor::Key))
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    // `text` (not `path_text`/`value` separately) is exactly what decided
    // this is a match, so indices are computed against it once and split
    // by the same `path_len` boundary used to strip `value_text` above.
    let indices = fuzzy_match_char_indices(text, query).unwrap_or_default();
    let path_len = path_text.chars().count();
    let path_highlight: Vec<usize> = indices.iter().copied().filter(|&i| i < path_len).collect();
    let mut spans = highlighted_spans(&path_text, path_style, &path_highlight, use_color);
    if let Some(value) = value_text {
        let color = if is_json {
            infer_json_value_color(value)
        } else {
            TqColor::Str
        };
        let value_style = value_style(color, use_color);
        let value_start = path_len + 2; // ": " separator
        let value_highlight: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| i >= value_start)
            .map(|i| i - value_start)
            .collect();
        spans.push(Span::styled(": ", dim_style(use_color)));
        spans.extend(highlighted_spans(
            value,
            value_style,
            &value_highlight,
            use_color,
        ));
    }
    spans
}

/// Guesses type from already-rendered display text: strings are quoted,
/// bools/null are fixed literals, everything else is a number. XML text is
/// always plain, so callers must not use this for XML.
fn infer_json_value_color(value: &str) -> TqColor {
    match value {
        "true" => TqColor::True,
        "false" => TqColor::False,
        "null" => TqColor::Null,
        // Same URL/date detection as the tree's own lines
        // (`JsonScalar::color`), on the string minus its surrounding quotes
        // -- the closing one matters: a date must end right after its last
        // digit (or at a `T`/space), so `2026-09-29"` wouldn't match.
        v if v.starts_with('"') => {
            let inner = &v[1..];
            crate::json_tree::semantic_str_color(inner.strip_suffix('"').unwrap_or(inner))
        }
        _ => TqColor::Number,
    }
}

fn render_search_popup(frame: &mut Frame, area: Rect, state: &AppState) {
    let entries = popup_match_entries(state);
    let title = if state.popup_query.is_empty() {
        "Search results (Enter: jump, Tab: cycle, Esc: close)".to_string()
    } else {
        let count = entries.len();
        let noun = if count == 1 { "match" } else { "matches" };
        format!("Search results ({count} {noun}) (Enter: jump, Tab: cycle, Esc: close)")
    };
    let block = rounded_block(true, state.use_color).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).split(inner);
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!("/{}", state.popup_query),
            Style::default().add_modifier(Modifier::BOLD),
        )),
        chunks[0],
    );

    if state.popup_query.is_empty() {
        frame.render_widget(
            Paragraph::new("type to search the whole document"),
            chunks[1],
        );
        return;
    }
    if entries.is_empty() {
        frame.render_widget(Paragraph::new("no matches"), chunks[1]);
        return;
    }

    let items: Vec<ListItem> = entries
        .iter()
        .map(|(path, text)| {
            ListItem::new(RtLine::from(match_spans(
                path,
                text,
                state.is_json,
                state.use_color,
                &state.popup_query,
            )))
        })
        .collect();
    let mut list_state = ListState::default()
        .with_offset(state.popup_scroll_offset.get())
        .with_selected(Some(state.popup_selected));
    frame.render_stateful_widget(
        List::new(items).highlight_style(cursor_style(state.use_color)),
        chunks[1],
        &mut list_state,
    );
    state.popup_scroll_offset.set(list_state.offset());
}

/// Background for a visual-line-selected row, distinct from tag colors and
/// depth tints so a selection is never mistaken for either.
const VISUAL_SELECTION_BG: Color = Color::Rgb(45, 50, 80);
const VISUAL_SELECTION_BG_LIGHT: Color = Color::Rgb(208, 218, 240);

fn selected_range(state: &AppState) -> Option<(usize, usize)> {
    let anchor = state.visual_anchor?;
    let last = state.lines.len().saturating_sub(1);
    let anchor = anchor.min(last);
    let cursor = state.cursor.min(last);
    Some(if anchor <= cursor {
        (anchor, cursor)
    } else {
        (cursor, anchor)
    })
}

/// XML's root element is not a row, so the border names it, ahead of the
/// cursor's ancestors.
fn tree_title(state: &AppState, max_width: usize) -> Option<String> {
    let Source::Xml(root) = state.source else {
        return breadcrumb(state, max_width);
    };
    let root = crate::json_tree::escape_display_str(&root.name);
    let room = max_width.saturating_sub(root.chars().count() + 3);
    match breadcrumb(state, room).filter(|_| room > 1) {
        Some(crumb) => Some(format!("{root} › {crumb}")),
        None => Some(root.to_string()),
    }
}

/// The cursor node's ancestors, e.g. `users › [1843] › addr` (issue #151),
/// cut from the *left* with `…` when too wide: the nearest ancestors are the
/// ones that say where you are. `None` for a top-level node.
fn breadcrumb(state: &AppState, max_width: usize) -> Option<String> {
    let line = state.lines.get(state.cursor)?;
    let path = if line.is_array_summary {
        array_path_for_summary_line(&line.path)
    } else {
        &line.path
    };
    let ancestors = path.get(..path.len().checked_sub(1)?)?;
    if ancestors.is_empty() {
        return None;
    }
    let text = ancestors
        .iter()
        .map(|s| crate::json_tree::escape_display_str(s))
        .collect::<Vec<_>>()
        .join(" › ");
    let len = text.chars().count();
    if len <= max_width {
        return Some(text);
    }
    let keep = max_width.saturating_sub(1);
    let tail: String = text.chars().skip(len - keep).collect();
    Some(format!("…{tail}"))
}

fn render_tree(frame: &mut Frame, area: Rect, state: &AppState) {
    let selection = selected_range(state);
    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    // Only the rows on screen are built (issue #132): the offset is resolved
    // here, the way `List` would, so cost follows the viewport, not the
    // document. The block's border takes one row top and bottom.
    let height = chunks[0].height.saturating_sub(2) as usize;
    let mut offset = state
        .scroll_offset
        .get()
        .min(state.lines.len().saturating_sub(1));
    if state.cursor < offset {
        offset = state.cursor;
    } else if height > 0 && state.cursor >= offset + height {
        offset = state.cursor + 1 - height;
    }
    let end = (offset + height).min(state.lines.len());
    let items: Vec<ListItem> = state.lines[offset..end]
        .iter()
        .enumerate()
        .map(|(row, line)| {
            let i = offset + row;
            let search = if state.searching {
                state.search.as_str()
            } else {
                ""
            };
            let open = !state.collapsed.contains(&line.path);
            let spans = line_spans(line, open, state.use_color, search);
            let is_selected = selection.is_some_and(|(lo, hi)| (lo..=hi).contains(&i));
            let mut style = Style::default();
            if i == state.cursor {
                // The cursor's own reversed-video highlight takes priority
                // over both a selection and a tag background.
                style = cursor_style(state.use_color);
            } else if is_selected {
                style = style.bg(if is_light() {
                    VISUAL_SELECTION_BG_LIGHT
                } else {
                    VISUAL_SELECTION_BG
                });
            } else if state.use_color
                && !line.is_array_summary
                && let Some(&tag) = state.tags.get(&line.path)
            {
                style = style.bg(tag_color(tag));
            }
            ListItem::new(RtLine::from(spans)).style(style)
        })
        .collect();
    let mut list_state = ListState::default().with_selected(state.cursor.checked_sub(offset));
    let mut tree_block = rounded_block(false, state.use_color);
    if let Some(crumb) = tree_title(state, chunks[0].width.saturating_sub(6) as usize) {
        tree_block = tree_block.title(format!(" {crumb} "));
    }
    frame.render_stateful_widget(
        List::new(items).block(tree_block),
        chunks[0],
        &mut list_state,
    );
    state.scroll_offset.set(offset);
    state.viewport_height.set(height);
    let status_line = if state.filter_typing {
        RtLine::from(format!("&{}", state.filter.as_deref().unwrap_or("")))
    } else if let Some(input) = &state.goto_input {
        RtLine::from(format!(":{input}"))
    } else if let Some(e) = &state.export {
        RtLine::from(e.prompt_text())
    } else if let Some(p) = &state.node_sort.prompt {
        RtLine::from(p.text(&state.node_sort.map))
    } else if state.searching {
        RtLine::from(format!("/{}", state.search))
    } else if let Some(f) = state
        .filter
        .as_deref()
        .filter(|_| state.status_message.is_none())
    {
        RtLine::from(format!("filter: {f}  (Esc: clear)"))
    } else if let Some(buf) = &state.count_buffer {
        RtLine::from(format!("g{buf}"))
    } else if state.awaiting_depth {
        RtLine::from("z (1-9: expand to depth)")
    } else if let Some(msg) = &state.status_message {
        RtLine::from(msg.clone())
    } else {
        let path = state
            .lines
            .get(state.cursor)
            .map(|l| display_path(&l.path))
            .unwrap_or_default();
        let path_style = if state.use_color {
            Style::default()
                .fg(ratatui_color(TqColor::Key))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        RtLine::from(vec![
            Span::styled(path, path_style),
            Span::raw("  (?: help)"),
        ])
    };
    let (pill, pill_bg) = if state.pick_mode {
        ("PICK", Color::Rgb(198, 120, 221))
    } else if state.node_sort.prompt.is_some() {
        ("SORT", Color::Rgb(229, 192, 123))
    } else if state.export.is_some() {
        ("WRITE", Color::Rgb(229, 192, 123))
    } else if state.searching || state.goto_input.is_some() || state.filter_typing {
        ("SEARCH", Color::Rgb(229, 192, 123))
    } else if state.visual_anchor.is_some() {
        ("VISUAL", Color::Rgb(97, 175, 239))
    } else {
        ("NORMAL", Color::Rgb(152, 195, 121))
    };
    let pill_style = if state.use_color {
        Style::default()
            .bg(pill_bg)
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let position = format!("{}/{} ", state.cursor + 1, state.lines.len());
    let cols = Layout::horizontal([
        Constraint::Length(pill.len() as u16 + 2),
        Constraint::Min(0),
        Constraint::Length(position.len() as u16),
    ])
    .split(chunks[1]);
    frame.render_widget(
        Paragraph::new(Span::styled(format!(" {pill} "), pill_style)),
        cols[0],
    );
    frame.render_widget(Paragraph::new(status_line), cols[1]);
    frame.render_widget(
        Paragraph::new(position).alignment(ratatui::layout::Alignment::Right),
        cols[2],
    );
}

fn help_entry_spans(key: &str, desc: &str, use_color: bool) -> Vec<Span<'static>> {
    let key_style = if use_color {
        Style::default()
            .fg(ratatui_color(TqColor::Key))
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    vec![
        Span::styled(format!("{key:<14}"), key_style),
        Span::raw(desc.to_string()),
    ]
}

fn render_help(frame: &mut Frame, area: Rect, use_color: bool, scroll: &std::cell::Cell<usize>) {
    let title_style = if use_color {
        Style::default()
            .fg(ratatui_color(TqColor::Str))
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let footer_style = if use_color {
        Style::default().fg(ratatui_color(TqColor::Structural))
    } else {
        Style::default()
    };
    let border_style = if use_color {
        Style::default().fg(ratatui_color(TqColor::Key))
    } else {
        Style::default()
    };

    let mut lines: Vec<RtLine> = vec![
        RtLine::from(Span::styled("Keybindings", title_style)),
        RtLine::from(""),
    ];
    for (key, desc) in HELP_LEGEND {
        lines.push(RtLine::from(help_entry_spans(key, desc, use_color)));
    }
    lines.push(RtLine::from(""));
    lines.push(RtLine::from(Span::styled(
        "press ? or Esc to close",
        footer_style,
    )));
    let hidden = lines
        .len()
        .saturating_sub(area.height.saturating_sub(2) as usize);
    scroll.set(scroll.get().min(hidden));
    let title = if hidden > 0 {
        "Help (↑/↓ scroll)"
    } else {
        "Help"
    };
    let paragraph = Paragraph::new(lines)
        .scroll((scroll.get() as u16, 0))
        .block(
            rounded_block(false, use_color)
                .title(title)
                .border_style(border_style),
        );
    frame.render_widget(paragraph, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::collections::{HashMap, HashSet};

    fn line(
        key: &str,
        has_children: bool,
        value: Option<(&str, TqColor)>,
        depth: usize,
        path: &[&str],
    ) -> Line {
        Line {
            depth,
            key: key.to_string(),
            value: value.map(|(v, c)| (v.to_string(), c)),
            path: path.iter().map(|s| s.to_string()).collect(),
            has_children,
            is_array_summary: false,
            count_label: None,
            type_label: if has_children {
                "object (0 fields)".to_string()
            } else {
                "string (0 chars)".to_string()
            },
        }
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let area = buffer.area;
        let mut out = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn state_with(lines: Vec<Line>, cursor: usize) -> AppState<'static> {
        AppState {
            lines,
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

    fn json_lines(value: serde_json::Value) -> Vec<Line> {
        let node = crate::json_tree::JsonNode::from_value(&value);
        let mut lines = Vec::new();
        super::super::flatten::flatten_json(
            &node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut lines,
        );
        lines
    }

    fn screen_text(buffer: &Buffer) -> String {
        let area = buffer.area;
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn draw(state: &AppState, w: u16, h: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, state)).unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn containers_show_their_child_count_next_to_the_key() {
        // Issue #134.
        let lines = json_lines(serde_json::json!(
            {"tags": ["a", "b", "c"], "address": {"x": 1, "y": 2}, "s": "str", "e": []}
        ));
        let text = screen_text(&draw(&state_with(lines, 0), 50, 12));
        assert!(text.contains("tags [3]"), "{text}");
        assert!(text.contains("address {2}"), "{text}");
        let scalar_row = text.lines().find(|l| l.contains("\"str\"")).unwrap();
        assert!(
            !scalar_row.contains('[') && !scalar_row.contains('{'),
            "scalars get no count: {scalar_row}"
        );
        assert!(
            !text.contains("e [0]"),
            "an empty container shows `[]`, not a count"
        );
    }

    #[test]
    fn xml_elements_with_children_show_a_child_count() {
        let doc = roxmltree::Document::parse("<r><book><t>1</t><t>2</t></book><x/></r>").unwrap();
        let node = crate::xml_tree::XmlNode::from_document(&doc).unwrap();
        let mut lines = Vec::new();
        super::super::flatten::flatten_xml(&node, &[], 0, &HashSet::new(), false, &mut lines);
        let mut state = state_with(lines, 0);
        state.is_json = false;
        let text = screen_text(&draw(&state, 50, 12));
        assert!(text.contains("book (2)"), "{text}");
    }

    #[test]
    fn inspect_popup_shows_the_whole_value_wrapped_not_just_type_and_path() {
        // Issue #150: a long string cut off at the terminal edge couldn't be
        // read anywhere.
        let long: String = (0..30).map(|i| format!("word{i} ")).collect();
        let lines = json_lines(serde_json::json!({ "msg": long.trim_end() }));
        let mut state = state_with(lines, 0);
        state.inspect_visible = true;
        let text = screen_text(&draw(&state, 70, 24));
        assert!(text.contains("word0"), "{text}");
        assert!(
            text.contains("word29"),
            "the tail must be readable too: {text}"
        );
    }

    #[test]
    fn inspect_popup_scrolls_when_the_value_is_taller_than_the_popup() {
        let long: String = (0..400).map(|i| format!("w{i:03} ")).collect();
        let lines = json_lines(serde_json::json!({ "msg": long.trim_end() }));
        let mut state = state_with(lines, 0);
        state.inspect_visible = true;
        let before = screen_text(&draw(&state, 60, 14));
        assert!(
            before.contains("w000") && !before.contains("w399"),
            "{before}"
        );
        for _ in 0..500 {
            super::super::keys::handle_key(&mut state, crossterm::event::KeyCode::Char('j'));
        }
        let after = screen_text(&draw(&state, 60, 14));
        assert!(
            after.contains("w399"),
            "scrolling must reach the end: {after}"
        );
        assert!(
            state.inspect_visible,
            "j inside inspect scrolls, it doesn't close it"
        );
    }

    #[test]
    fn the_tree_border_title_is_a_breadcrumb_of_the_cursors_ancestors() {
        // Issue #151.
        let lines = json_lines(serde_json::json!({"users": [{"addr": {"city": "X"}}]}));
        let city = lines.iter().position(|l| l.key == "city").unwrap();
        let text = screen_text(&draw(&state_with(lines, city), 60, 12));
        let top = text.lines().next().unwrap();
        assert!(top.contains("users › [0] › addr"), "{top}");
    }

    #[test]
    fn a_too_long_breadcrumb_is_truncated_from_the_left_keeping_the_nearest_ancestors() {
        let lines = json_lines(serde_json::json!(
            {"aaaaaaaaaa": {"bbbbbbbbbb": {"cccccccccc": {"dddddddddd": {"leaf": 1}}}}}
        ));
        let leaf = lines.iter().position(|l| l.key == "leaf").unwrap();
        let text = screen_text(&draw(&state_with(lines, leaf), 30, 12));
        let top = text.lines().next().unwrap();
        assert!(top.contains('…') && top.contains("dddddddddd"), "{top}");
        assert!(!top.contains("aaaaaaaaaa"), "{top}");
    }

    #[test]
    fn tui_value_colors_distinguish_true_false_urls_and_dates_from_plain_values() {
        // Issue #145: at the line level, so it doesn't depend on rendering.
        let lines = json_lines(serde_json::json!(
            {"t": true, "f": false, "u": "https://x.io", "d": "2026-09-29", "s": "plain"}
        ));
        let color_of = |k: &str| {
            lines
                .iter()
                .find(|l| l.key == k)
                .and_then(|l| l.value.as_ref())
                .map(|(_, c)| *c)
                .unwrap()
        };
        assert_ne!(color_of("t"), color_of("f"), "true and false must differ");
        assert_ne!(
            color_of("u"),
            color_of("s"),
            "a URL must differ from a plain string"
        );
        assert_ne!(
            color_of("d"),
            color_of("s"),
            "a date must differ from a plain string"
        );
        assert_ne!(color_of("u"), color_of("d"));
    }

    #[test]
    fn tui_underlines_url_values_in_color_mode_only() {
        let lines = json_lines(serde_json::json!({"u": "https://x.io", "s": "plain"}));
        let mut state = state_with(lines, 1);
        state.use_color = true;
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        let url_row = row_containing(buffer, "https").expect("url row");
        let plain_row = row_containing(buffer, "plain").expect("plain row");
        let col_of = |row: u16, needle: char| {
            (0..buffer.area.width)
                .find(|&x| buffer[(x, row)].symbol() == needle.to_string())
                .unwrap()
        };
        let h = col_of(url_row, 'h');
        assert!(buffer[(h, url_row)].modifier.contains(Modifier::UNDERLINED));
        let p = col_of(plain_row, 'p');
        assert!(
            !buffer[(p, plain_row)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
    }

    #[test]
    fn tui_dims_the_colon_separator_and_array_index_keys_in_color_mode() {
        // Issue #143.
        let index_line = line(
            "[0]",
            false,
            Some(("7", TqColor::Number)),
            0,
            &["list", "[0]"],
        );
        let spans = line_spans(&index_line, false, true, "");
        let dim = Some(ratatui_color(TqColor::Structural));
        let key = spans.iter().find(|s| s.content.as_ref() == "[0]").unwrap();
        assert_eq!(key.style.fg, dim, "array index label dims");
        assert!(!key.style.add_modifier.contains(Modifier::BOLD));
        let sep = spans.iter().find(|s| s.content.as_ref() == ": ").unwrap();
        assert_eq!(sep.style.fg, dim, "separator dims");

        let obj_line = line("name", false, Some(("7", TqColor::Number)), 0, &["name"]);
        let spans = line_spans(&obj_line, false, true, "");
        let key = spans.iter().find(|s| s.content.as_ref() == "name").unwrap();
        assert_eq!(key.style.fg, Some(ratatui_color(TqColor::Key)));
        assert!(key.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn color_mode_search_matches_get_a_background_highlight_not_just_an_underline() {
        // Issue #140: an underline alone is easy to miss.
        let path = vec!["ab".to_string()];
        let spans = match_spans(&path, "ab: xyz", true, true, "az");
        assert_eq!(spans[0].content.as_ref(), "a");
        assert!(spans[0].style.bg.is_some(), "matched char needs a bg");
        assert_eq!(spans[0].style.fg, Some(Color::White));
        assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert!(spans[1].style.bg.is_none(), "unmatched 'b' stays plain");
        // No-color mode has no color to lean on: underline stays the cue.
        let plain = match_spans(&path, "ab: xyz", true, false, "az");
        assert!(plain[0].style.add_modifier.contains(Modifier::UNDERLINED));
        assert!(plain[0].style.bg.is_none());
    }

    #[test]
    fn infer_value_color_covers_every_json_scalar_kind() {
        assert_eq!(infer_json_value_color("\"hi\""), TqColor::Str);
        assert_eq!(infer_json_value_color("42"), TqColor::Number);
        assert_eq!(infer_json_value_color("-1.5"), TqColor::Number);
        assert_eq!(infer_json_value_color("true"), TqColor::True);
        assert_eq!(infer_json_value_color("false"), TqColor::False);
        assert_eq!(infer_json_value_color("null"), TqColor::Null);
        // Same URL/date detection as the tree's own lines.
        assert_eq!(infer_json_value_color("\"https://x.io\""), TqColor::Url);
        assert_eq!(infer_json_value_color("\"2026-09-29\""), TqColor::Date);
    }

    #[test]
    fn match_spans_splits_path_and_value_with_a_colon_only_when_a_value_exists() {
        let path = vec!["a".to_string(), "b".to_string()];
        let with_value = match_spans(&path, "a.b: \"x\"", true, true, "");
        assert_eq!(with_value.len(), 3);
        assert_eq!(with_value[0].content.as_ref(), "a.b");
        assert_eq!(with_value[1].content.as_ref(), ": ");
        assert_eq!(with_value[2].content.as_ref(), "\"x\"");

        let without_value = match_spans(&path, "a.b", true, true, "");
        assert_eq!(without_value.len(), 1);
        assert_eq!(without_value[0].content.as_ref(), "a.b");
    }

    #[test]
    fn match_spans_underlines_only_the_matched_characters_in_path_and_value() {
        let path = vec!["ab".to_string()];
        // "az" matches 'a' (path index 0) and 'z' (inside the value, after
        // the ": " separator) -- neither 'b' nor the earlier value chars.
        let spans = match_spans(&path, "ab: xyz", true, false, "az");
        // path "ab": 'a' highlighted, 'b' not -> two spans.
        assert_eq!(spans[0].content.as_ref(), "a");
        assert!(spans[0].style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(spans[1].content.as_ref(), "b");
        assert!(!spans[1].style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(spans[2].content.as_ref(), ": ");
        // value "xyz": 'xy' not highlighted, 'z' highlighted -> two spans.
        assert_eq!(spans[3].content.as_ref(), "xy");
        assert!(!spans[3].style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(spans[4].content.as_ref(), "z");
        assert!(spans[4].style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn xml_values_are_always_treated_as_strings_never_json_scalar_types() {
        let path = vec!["active".to_string()];
        let spans = match_spans(&path, "active: true", false, true, "");
        assert_eq!(spans[2].style.fg, Some(ratatui_color(TqColor::Str)));
    }

    #[test]
    fn line_spans_for_a_container_has_no_value_segment() {
        let l = line("user", true, None, 0, &["user"]);
        let spans = line_spans(&l, false, false, "");
        assert_eq!(spans.len(), 2);
        assert!(spans[0].content.as_ref().contains('▸'));
        assert_eq!(spans[1].content.as_ref(), "user");
    }

    #[test]
    fn line_spans_for_a_leaf_includes_value_segment() {
        let l = line(
            "name",
            false,
            Some(("Alice", TqColor::Str)),
            1,
            &["user", "name"],
        );
        let spans = line_spans(&l, false, false, "");
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[1].content.as_ref(), "name");
        assert_eq!(spans[2].content.as_ref(), ": ");
        assert_eq!(spans[3].content.as_ref(), "Alice");
    }

    #[test]
    fn the_marker_shows_open_or_closed_and_leaves_are_padded_to_match() {
        let parent = line("user", true, None, 1, &["user"]);
        let leaf = line("name", false, Some(("A", TqColor::Str)), 1, &["name"]);
        let first = |l, open| line_spans(l, open, false, "")[0].content.to_string();
        assert_eq!(first(&parent, true), "  ▾ ");
        assert_eq!(first(&parent, false), "  ▸ ");
        assert_eq!(first(&leaf, true), "    ");
    }

    #[test]
    fn line_spans_indent_scales_with_depth() {
        let l = line("x", false, Some(("1", TqColor::Number)), 3, &["x"]);
        let spans = line_spans(&l, false, false, "");
        assert!(spans[0].content.as_ref().starts_with("      "));
    }

    #[test]
    fn key_span_is_bold_when_color_is_enabled_but_not_when_disabled() {
        let l = line("user", true, None, 0, &["user"]);
        let colored = line_spans(&l, false, true, "");
        assert!(colored[1].style.add_modifier.contains(Modifier::BOLD));
        let plain = line_spans(&l, false, false, "");
        assert!(!plain[1].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn tagged_node_renders_with_the_tags_background_color() {
        // Cursor is off this line (index 1) so the tag background isn't
        // masked by the reversed-cursor style.
        let mut state = state_with(
            vec![
                line("root", true, None, 0, &["root"]),
                line("user", true, None, 0, &["user"]),
            ],
            0,
        );
        state.use_color = true;
        state.tags.insert(vec!["user".to_string()], 2);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        // +1 on both axes: the list widget's border occupies row/col 0.
        assert_eq!(buffer[(1, 2)].bg, tag_color(2));
    }

    #[test]
    fn selected_lines_render_with_the_visual_selection_background() {
        let mut state = state_with(
            vec![
                line("root", true, None, 0, &["root"]),
                line("user", true, None, 0, &["user"]),
                line("age", false, Some(("1", TqColor::Number)), 0, &["age"]),
            ],
            1, // cursor on "user"
        );
        state.visual_anchor = Some(0);
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        // Row 1 ("root", index 0) is selected but not the cursor line.
        assert_eq!(buffer[(1, 1)].bg, VISUAL_SELECTION_BG);
        // Row 3 ("age", index 2) is outside the anchor(0)..=cursor(1) range.
        assert_ne!(buffer[(1, 3)].bg, VISUAL_SELECTION_BG);
    }

    #[test]
    fn a_non_selected_lines_tag_background_is_unaffected_by_an_unrelated_selection() {
        let mut state = state_with(
            vec![
                line("root", true, None, 0, &["root"]),
                line("user", true, None, 0, &["user"]),
            ],
            1,
        );
        state.use_color = true;
        state.tags.insert(vec!["root".to_string()], 2);
        // Selection covers only "user" (index 1), not the tagged "root".
        state.visual_anchor = Some(1);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 1)].bg, tag_color(2));
    }

    #[test]
    fn a_tagged_lines_key_is_still_bold_alongside_the_tag_background() {
        let mut state = state_with(
            vec![
                line("root", true, None, 0, &["root"]),
                line("user", true, None, 0, &["user"]),
            ],
            0,
        );
        state.use_color = true;
        state.tags.insert(vec!["user".to_string()], 2);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        // Row 2 is "▸ user": col 1 is the border, col 2-3 the marker "▸ ",
        // col 4 the start of the key text "user".
        assert_eq!(buffer[(1, 2)].bg, tag_color(2));
        assert!(buffer[(4, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(4, 2)].bg, tag_color(2));
    }

    #[test]
    fn a_tag_is_skipped_on_the_cursors_own_line_to_avoid_clashing_with_reversed_video() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.use_color = true;
        state.tags.insert(vec!["user".to_string()], 2);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_ne!(buffer[(1, 1)].bg, tag_color(2));
    }

    #[test]
    fn every_fuzzy_search_match_is_underlined_not_just_the_cursors() {
        let mut state = state_with(
            vec![
                line("name", false, Some(("Alice", TqColor::Str)), 0, &["name"]),
                line(
                    "nickname",
                    false,
                    Some(("Al", TqColor::Str)),
                    0,
                    &["nickname"],
                ),
                line("age", false, Some(("30", TqColor::Number)), 0, &["age"]),
            ],
            0,
        );
        state.searching = true;
        state.search = "name".to_string();
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        // +1 on both axes: the list widget's border occupies row/col 0.
        assert!(buffer[(3, 1)].modifier.contains(Modifier::UNDERLINED));
        assert!(buffer[(3, 2)].modifier.contains(Modifier::UNDERLINED));
        assert!(!buffer[(3, 3)].modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn search_underlines_only_the_matched_characters_not_the_whole_key() {
        let mut state = state_with(vec![line("name", false, None, 0, &["name"])], 0);
        state.searching = true;
        state.search = "nm".to_string(); // matches 'n' (col 3) and 'm' (col 5), skipping 'a'/'e'
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert!(
            buffer[(3, 1)].modifier.contains(Modifier::UNDERLINED),
            "'n'"
        );
        assert!(
            !buffer[(4, 1)].modifier.contains(Modifier::UNDERLINED),
            "'a' did not match and must stay plain"
        );
        assert!(
            buffer[(5, 1)].modifier.contains(Modifier::UNDERLINED),
            "'m'"
        );
        assert!(
            !buffer[(6, 1)].modifier.contains(Modifier::UNDERLINED),
            "'e' did not match and must stay plain"
        );
    }

    #[test]
    fn a_match_confined_to_an_ancestor_segment_falls_back_to_underlining_the_whole_key() {
        // The pattern only exists in the parent segment ("parent_qux_x"),
        // not in "child" or its value -- without a fallback, this row
        // would render with zero underline despite genuinely matching
        // (and despite the cursor/Tab-cycling landing right on it).
        let mut state = state_with(
            vec![line(
                "child",
                false,
                Some(("1", TqColor::Number)),
                1,
                &["parent_qux_x", "child"],
            )],
            0,
        );
        state.searching = true;
        state.search = "qux".to_string();
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        // depth 1 -> 2 leading indent columns, then "child" starts at col 5.
        for col in 5..10 {
            assert!(
                buffer[(col, 1)].modifier.contains(Modifier::UNDERLINED),
                "col {col} of \"child\" must be underlined as a fallback"
            );
        }
    }

    #[test]
    fn a_key_value_spanning_query_underlines_the_matching_line() {
        let mut state = state_with(
            vec![
                line(
                    "author",
                    false,
                    Some(("\"user0\"", TqColor::Str)),
                    0,
                    &["author"],
                ),
                line("id", false, Some(("\"c7-0\"", TqColor::Str)), 0, &["id"]),
            ],
            0,
        );
        state.searching = true;
        state.search = "author: \"user".to_string();
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert!(buffer[(3, 1)].modifier.contains(Modifier::UNDERLINED));
        assert!(!buffer[(3, 2)].modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn render_draws_lines_and_status_bar() {
        let state = state_with(
            vec![
                line("user", true, None, 0, &["user"]),
                line(
                    "name",
                    false,
                    Some(("Alice", TqColor::Str)),
                    1,
                    &["user", "name"],
                ),
            ],
            1,
        );
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("user"));
        assert!(text.contains("Alice"));
        assert!(text.contains("user.name"));
    }

    fn row_containing(buffer: &Buffer, needle: &str) -> Option<u16> {
        let area = buffer.area;
        for y in 0..area.height {
            let mut row = String::new();
            for x in 0..area.width {
                row.push_str(buffer[(x, y)].symbol());
            }
            if row.contains(needle) {
                return Some(y);
            }
        }
        None
    }

    fn tall_list(len: usize) -> Vec<Line> {
        (0..len)
            .map(|i| line(&format!("item{i}"), false, None, 0, &["item"]))
            .collect()
    }

    #[test]
    fn render_sets_viewport_height_from_the_lists_bordered_area() {
        let state = state_with(tall_list(200), 0);
        // 10 total rows minus: 1 for the status bar, 2 for the list's own
        // top/bottom border -> 7 visible item rows.
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        assert_eq!(state.viewport_height.get(), 7);
    }

    #[test]
    fn viewport_scrolls_to_keep_a_cursor_far_down_a_tall_list_visible() {
        let state = state_with(tall_list(200), 150);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("item150"),
            "the selected line must be visible on screen: {text}"
        );
        assert!(
            !text.contains("item0"),
            "the viewport must have scrolled past the very first line: {text}"
        );
    }

    #[test]
    fn viewport_shows_the_top_of_the_list_when_cursor_is_at_the_first_line() {
        let state = state_with(tall_list(200), 0);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("item0"),
            "top of list must be visible: {text}"
        );
    }

    #[test]
    fn viewport_shows_the_bottom_of_the_list_when_cursor_is_at_the_last_line() {
        let state = state_with(tall_list(200), 199);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("item199"),
            "bottom of list must be visible: {text}"
        );
    }

    #[test]
    fn render_does_not_panic_on_an_empty_document() {
        let state = state_with(vec![], 0);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
    }

    #[test]
    fn color_mode_cursor_row_is_tinted_not_reversed_and_borders_are_rounded() {
        let mut state = state_with(tall_list(20), 3);
        state.use_color = true;
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        let y = row_containing(buffer, "item3").expect("cursor line must be on screen");
        assert_eq!(buffer[(1, y)].bg, CURSOR_BG);
        assert!(!buffer[(1, y)].modifier.contains(Modifier::REVERSED));
        assert_eq!(buffer[(0, 0)].symbol(), "╭");
    }

    #[test]
    fn scrolled_cursor_line_still_gets_the_reversed_cursor_style() {
        let state = state_with(tall_list(200), 150);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        let y = row_containing(buffer, "item150").expect("cursor line must be on screen");
        assert!(buffer[(1, y)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn tag_background_and_search_highlight_still_work_after_scrolling() {
        let mut lines = tall_list(200);
        lines[180] = line("findme", false, None, 0, &["item", "findme"]);
        let mut state = state_with(lines, 185);
        state.use_color = true;
        state
            .tags
            .insert(vec!["item".to_string(), "findme".to_string()], 3);
        state.searching = true;
        state.search = "findme".to_string();
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        let y = row_containing(buffer, "findme").expect("tagged line must be on screen");
        // The row keeps its tag background where nothing matched, and the
        // matched characters get the search highlight on top of it.
        assert_eq!(buffer[(30, y)].bg, tag_color(3));
        assert_eq!(buffer[(3, y)].bg, MATCH_BG);
    }

    #[test]
    fn scroll_offset_persists_across_frames_instead_of_resetting_to_zero() {
        // Rebuilding ListState from offset 0 every frame would re-pin the
        // cursor to the viewport's last row on every render past one
        // screenful, instead of letting it move within a scrolled window.
        let mut state = state_with(tall_list(200), 150);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let offset_at_150 = state.scroll_offset.get();

        state.cursor = 149;
        terminal.draw(|f| render(f, &state)).unwrap();
        let offset_at_149 = state.scroll_offset.get();

        assert_eq!(
            offset_at_150, offset_at_149,
            "moving the cursor up by one within an already-scrolled viewport \
             must not reset the scroll offset"
        );
    }

    #[test]
    fn render_shows_search_prompt_when_searching() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.searching = true;
        state.search = "ali".to_string();
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("/ali"));
    }

    #[test]
    fn status_bar_shows_the_mode_pill_and_cursor_position() {
        let lines = vec![
            line("a", false, Some(("1", TqColor::Number)), 0, &["a"]),
            line("b", false, Some(("2", TqColor::Number)), 0, &["b"]),
        ];
        let draw = |state: &AppState| {
            let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
            terminal.draw(|f| render(f, state)).unwrap();
            buffer_text(terminal.backend().buffer())
        };
        let mut state = state_with(lines, 1);
        let text = draw(&state);
        assert!(text.contains("NORMAL") && text.contains("2/2"), "{text}");
        state.visual_anchor = Some(0);
        assert!(draw(&state).contains("VISUAL"));
        state.visual_anchor = None;
        state.searching = true;
        assert!(draw(&state).contains("SEARCH"));
        state.searching = false;
        state.pick_mode = true;
        assert!(draw(&state).contains("PICK"));
    }

    #[test]
    fn render_shows_the_pending_count_buffer_in_the_status_bar() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.count_buffer = Some("12".to_string());
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("g12"));
    }

    #[test]
    fn popup_renders_as_a_centered_card_over_the_tree_not_a_full_replacement() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.popup_query = "user".to_string();
        state.all_paths = vec![(vec!["user".to_string()], "user".to_string())];
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("Search results"));
        assert!(text.contains("/user"));
        assert!(
            text.contains("user"),
            "tree content must still be visible behind/around the popup"
        );
    }

    #[test]
    fn popup_title_shows_no_count_before_anything_is_typed() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.all_paths = vec![(vec!["user".to_string()], "user".to_string())];
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(!text.contains("match"));
    }

    #[test]
    fn popup_title_shows_a_singular_match_count() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.popup_query = "user".to_string();
        state.all_paths = vec![(vec!["user".to_string()], "user".to_string())];
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("Search results (1 match)"));
    }

    #[test]
    fn popup_title_shows_a_plural_match_count() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.popup_query = "e".to_string();
        state.all_paths = vec![
            (vec!["one".to_string()], "one".to_string()),
            (vec!["extra".to_string()], "extra".to_string()),
            (vec!["else".to_string()], "else".to_string()),
        ];
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("Search results (3 matches)"));
    }

    #[test]
    fn popup_title_shows_a_zero_count_for_no_matches() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.popup_query = "zzz".to_string();
        state.all_paths = vec![(vec!["user".to_string()], "user".to_string())];
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("Search results (0 matches)"));
        assert!(text.contains("no matches"));
    }

    #[test]
    fn popup_shows_a_hint_instead_of_the_whole_document_when_query_is_empty() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.all_paths = vec![
            (vec!["user".to_string()], "user".to_string()),
            (vec!["other".to_string()], "other".to_string()),
        ];
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("type to search"));
    }

    #[test]
    fn popup_shows_no_matches_for_an_unmatched_query() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.popup_query = "zzz".to_string();
        state.all_paths = vec![(vec!["user".to_string()], "user".to_string())];
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("no matches"));
    }

    #[test]
    fn popup_scrolls_to_keep_a_far_down_selection_visible() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.popup_query = "item".to_string();
        state.all_paths = (0..30)
            .map(|i| (vec![format!("item{i}")], format!("item{i}")))
            .collect();
        state.popup_selected = 25;
        let mut terminal = Terminal::new(TestBackend::new(60, 15)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("item25"));
        assert!(!text.contains("item0"));
    }

    #[test]
    fn popup_scrolls_back_up_after_selection_returns_to_the_top() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.popup_visible = true;
        state.popup_query = "item".to_string();
        state.all_paths = (0..30)
            .map(|i| (vec![format!("item{i}")], format!("item{i}")))
            .collect();
        state.popup_selected = 25;
        let mut terminal = Terminal::new(TestBackend::new(60, 15)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();

        state.popup_selected = 0;
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("item0"),
            "scrolling the selection back to the top must bring item0 back into view"
        );
    }

    /// Cell-by-cell, not `String::find` on a joined row: a multi-byte
    /// symbol (borders, "▸") would throw off a byte-offset column lookup.
    fn find_match_row_fg(buffer: &Buffer, expected_text: &str) -> Color {
        let expected: Vec<char> = expected_text.chars().collect();
        let area = buffer.area;
        for y in 0..area.height {
            let row: Vec<char> = (0..area.width)
                .map(|x| buffer[(x, y)].symbol().chars().next().unwrap_or(' '))
                .collect();
            if let Some(start) = row
                .windows(expected.len())
                .position(|window| window == expected.as_slice())
            {
                return buffer[(start as u16, y)].fg;
            }
        }
        panic!("no row contained {expected_text:?}");
    }

    #[test]
    fn popup_matches_are_plain_without_color() {
        let mut state = state_with(vec![line("root", true, None, 0, &["root"])], 0);
        state.use_color = false;
        state.popup_visible = true;
        state.popup_query = "zq".to_string();
        state.all_paths = vec![(
            vec!["zqx".to_string(), "leaf".to_string()],
            "zqx.leaf".to_string(),
        )];
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        assert_eq!(
            find_match_row_fg(terminal.backend().buffer(), "zqx.leaf"),
            Color::Reset
        );
    }

    #[test]
    fn popup_matches_are_colored_when_color_is_enabled() {
        let mut state = state_with(vec![line("root", true, None, 0, &["root"])], 0);
        state.use_color = true;
        state.popup_visible = true;
        state.popup_query = "zq".to_string();
        state.all_paths = vec![(
            vec!["zqx".to_string(), "leaf".to_string()],
            "zqx.leaf".to_string(),
        )];
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        // "leaf" is past the matched "zq", so it shows the path's own color
        // (matched characters get the search highlight instead).
        assert_eq!(
            find_match_row_fg(terminal.backend().buffer(), "leaf"),
            ratatui_color(TqColor::Key)
        );
    }

    #[test]
    fn popup_match_value_is_colored_by_its_inferred_type() {
        let mut state = state_with(vec![line("root", true, None, 0, &["root"])], 0);
        state.use_color = true;
        state.popup_visible = true;
        state.popup_query = "zq".to_string();
        state.all_paths = vec![
            (vec!["zq1".to_string()], "zq1: \"hello\"".to_string()),
            (vec!["zq2".to_string()], "zq2: 42".to_string()),
            (vec!["zq3".to_string()], "zq3: true".to_string()),
            (vec!["zq4".to_string()], "zq4: null".to_string()),
        ];
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(
            find_match_row_fg(buffer, "\"hello\""),
            ratatui_color(TqColor::Str)
        );
        assert_eq!(
            find_match_row_fg(buffer, "42"),
            ratatui_color(TqColor::Number)
        );
        assert_eq!(
            find_match_row_fg(buffer, "true"),
            ratatui_color(TqColor::True)
        );
        assert_eq!(
            find_match_row_fg(buffer, "null"),
            ratatui_color(TqColor::Null)
        );
    }

    #[test]
    fn popup_for_an_xml_document_colors_numeric_looking_text_as_a_string() {
        let mut state = state_with(vec![line("root", true, None, 0, &["root"])], 0);
        state.is_json = false;
        state.use_color = true;
        state.popup_visible = true;
        state.popup_query = "zq".to_string();
        state.all_paths = vec![(vec!["zqcount".to_string()], "zqcount: 42".to_string())];
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        assert_eq!(
            find_match_row_fg(terminal.backend().buffer(), "42"),
            ratatui_color(TqColor::Str),
            "XML text must render as a string color, matching the tree, not a guessed JSON type"
        );
    }

    #[test]
    fn popup_shows_a_long_match_line_in_full_without_truncation() {
        let mut state = state_with(vec![line("root", true, None, 0, &["root"])], 0);
        state.use_color = true;
        state.popup_visible = true;
        state.popup_query = "zq".to_string();
        let long_value = "\"a fairly long value that used to get cut off by a narrow popup\"";
        state.all_paths = vec![(vec!["zqlong".to_string()], format!("zqlong: {long_value}"))];
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains(&long_value.replace('"', "")),
            "the full match line must fit without being cut off: {text}"
        );
    }

    #[test]
    fn popup_match_without_a_value_shows_only_the_path() {
        let mut state = state_with(vec![line("root", true, None, 0, &["root"])], 0);
        state.use_color = true;
        state.popup_visible = true;
        state.popup_query = "zq".to_string();
        state.all_paths = vec![(vec!["zqcontainer".to_string()], "zqcontainer".to_string())];
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("zqcontainer"));
        assert!(!text.contains("zqcontainer:"));
    }

    #[test]
    fn inspect_popup_renders_as_a_centered_card_showing_type_path_and_tag() {
        let mut state = state_with(
            vec![line(
                "name",
                false,
                Some(("\"Alice\"", TqColor::Str)),
                0,
                &["user", "name"],
            )],
            0,
        );
        state.inspect_visible = true;
        state
            .tags
            .insert(vec!["user".to_string(), "name".to_string()], 3);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("Inspect"));
        assert!(text.contains("string (0 chars)"));
        assert!(text.contains("user.name"));
        assert!(text.contains("3"));
    }

    #[test]
    fn inspect_popup_on_an_array_summary_line_uses_the_arrays_real_path_and_tag() {
        let summary = Line {
            depth: 0,
            key: "…more".to_string(),
            value: Some(("3 more (Tab to show all)".to_string(), TqColor::Structural)),
            path: vec!["tags".to_string(), "…more".to_string()],
            has_children: false,
            is_array_summary: true,
            count_label: None,
            type_label: "array preview marker".to_string(),
        };
        let mut state = state_with(vec![summary], 0);
        state.inspect_visible = true;
        state.tags.insert(vec!["tags".to_string()], 5);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            !text.contains("path:  tags.…more"),
            "inspect popup must show the array's real path, not the synthetic marker segment"
        );
        assert!(text.contains("path:  tags"));
        assert!(text.contains("5"));
    }

    #[test]
    fn inspect_popup_is_plain_without_color() {
        let mut state = state_with(
            vec![line(
                "name",
                false,
                Some(("\"Alice\"", TqColor::Str)),
                0,
                &["user", "name"],
            )],
            0,
        );
        state.inspect_visible = true;
        state.use_color = false;
        state
            .tags
            .insert(vec!["user".to_string(), "name".to_string()], 3);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(find_match_row_fg(buffer, "user.name"), Color::Reset);
        assert_eq!(find_match_row_fg(buffer, "string (0 chars)"), Color::Reset);
    }

    #[test]
    fn inspect_popup_colors_the_path_like_the_search_popup_and_the_type_like_its_value() {
        let mut state = state_with(
            vec![line(
                "name",
                false,
                Some(("\"Alice\"", TqColor::Str)),
                0,
                &["user", "name"],
            )],
            0,
        );
        state.inspect_visible = true;
        state.use_color = true;
        state
            .tags
            .insert(vec!["user".to_string(), "name".to_string()], 3);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(
            find_match_row_fg(buffer, "user.name"),
            ratatui_color(TqColor::Key)
        );
        assert_eq!(
            find_match_row_fg(buffer, "string (0 chars)"),
            ratatui_color(TqColor::Str)
        );
        assert_eq!(find_match_row_fg(buffer, "3"), tag_color(3));
    }

    #[test]
    fn inspect_popup_escapes_control_bytes_in_the_path() {
        // `key` is what `flatten.rs` would already have escaped by
        // construction; `path` stays the real, unescaped segments, which is
        // what the inspect popup itself must escape when displaying it.
        let mut state = state_with(
            vec![line(
                "before\\u001bafter",
                false,
                Some(("\"x\"", TqColor::Str)),
                0,
                &["before\u{1b}after"],
            )],
            0,
        );
        state.inspect_visible = true;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(!text.contains('\u{1b}'));
        assert!(text.contains("before\\u001bafter"));
    }

    #[test]
    fn status_bar_hint_escapes_control_bytes_in_the_current_path() {
        // `key` is what `flatten.rs` would already have escaped by
        // construction; `path` stays the real, unescaped segments, which is
        // what the status bar itself must escape when displaying it.
        let state = state_with(
            vec![line(
                "before\\u001bafter",
                false,
                Some(("\"x\"", TqColor::Str)),
                0,
                &["before\u{1b}after"],
            )],
            0,
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(!text.contains('\u{1b}'));
        assert!(text.contains("before\\u001bafter"));
    }

    #[test]
    fn status_bar_hint_colors_the_path_like_the_inspect_and_search_popups_do() {
        let mut state = state_with(
            vec![line("author", false, None, 0, &["replies", "1", "author"])],
            0,
        );
        state.use_color = true;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(
            find_match_row_fg(buffer, "replies.1.author"),
            ratatui_color(TqColor::Key)
        );
    }

    #[test]
    fn status_bar_hint_is_plain_when_color_is_disabled() {
        let mut state = state_with(
            vec![line("author", false, None, 0, &["replies", "1", "author"])],
            0,
        );
        state.use_color = false;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(find_match_row_fg(buffer, "replies.1.author"), Color::Reset);
    }

    #[test]
    fn inspect_popup_colors_a_container_type_as_structural_since_it_has_no_scalar_value() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.inspect_visible = true;
        state.use_color = true;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(
            find_match_row_fg(buffer, "object (0 fields)"),
            ratatui_color(TqColor::Structural)
        );
    }

    #[test]
    fn inspect_popup_shows_none_when_the_node_has_no_tag() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.inspect_visible = true;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("none"));
    }

    #[test]
    fn render_shows_status_message_over_path_when_present() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.status_message = Some("copied: user".to_string());
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("copied: user"));
    }

    #[test]
    fn status_bar_hints_at_the_help_key() {
        let state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("?: help"));
    }

    #[test]
    fn render_shows_help_overlay_with_every_keybinding_when_visible() {
        let mut state = state_with(vec![line("user", true, None, 0, &["user"])], 0);
        state.help_visible = true;
        // 24 rows is the classic default terminal: the whole legend *and*
        // the "press ? or Esc to close" footer must fit, not just the rows.
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("Keybindings"));
        assert!(
            text.contains("press ? or Esc to close"),
            "footer cut off: {text}"
        );
        for (key, desc) in HELP_LEGEND {
            assert!(
                text.contains(key.split(' ').next().unwrap()),
                "missing key '{key}' in help overlay: {text}"
            );
            assert!(
                text.contains(desc),
                "missing description '{desc}' in help overlay: {text}"
            );
        }
        assert!(!text.contains("user"));
    }

    #[test]
    fn help_entry_key_column_is_bold_and_plain_without_color() {
        let spans = help_entry_spans("q / Esc", "quit", false);
        assert_eq!(spans.len(), 2);
        assert!(spans[0].content.starts_with("q / Esc"));
        assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[0].style.fg, None);
        assert_eq!(spans[1].content.as_ref(), "quit");
        assert_eq!(spans[1].style.fg, None);
    }

    #[test]
    fn help_entry_key_column_is_colored_when_color_is_enabled() {
        let spans = help_entry_spans("q / Esc", "quit", true);
        assert_eq!(spans[0].style.fg, Some(ratatui_color(TqColor::Key)));
        assert_eq!(spans[1].style.fg, None);
    }

    #[test]
    fn help_overlay_uses_a_distinct_border_and_title_color_when_enabled() {
        let mut state = state_with(vec![], 0);
        state.help_visible = true;
        state.use_color = true;
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 0)].fg, ratatui_color(TqColor::Key));
    }

    #[test]
    fn every_help_legend_key_is_documented_in_the_readme() {
        let readme =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
        for (key, _) in HELP_LEGEND {
            let first_key = key.split(" / ").next().unwrap();
            // Every table row starts with a backtick-wrapped key, either alone
            // ("| `x` | ...") or paired ("| `↑` / `↓` | ..."), so anchoring on
            // that instead of a bare substring avoids a single-character key
            // like "x" trivially matching unrelated README prose ("explore",
            // "extracting", ...) even if its row were deleted.
            let solo_cell = format!("| `{first_key}` |");
            let paired_cell = format!("| `{first_key}` / ");
            assert!(
                readme.contains(&solo_cell) || readme.contains(&paired_cell),
                "README's keybindings table appears to be missing key '{key}' \
                 (HELP_LEGEND and the README have drifted apart)"
            );
        }
    }
}
