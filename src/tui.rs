mod export;
mod flatten;
mod history;
mod keys;
mod node_sort;
mod render;
mod state;
mod table;

use crate::json_tree::JsonNode;
use crate::xml_tree::XmlNode;
use crossterm::ExecutableCommand;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use flatten::{
    collect_container_paths_json, collect_container_paths_xml, flatten_json, flatten_xml,
};
use keys::handle_key;
use ratatui::prelude::*;
use render::render as render_frame;
use state::{AppState, rebuild_json_lines, rebuild_xml_lines};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io;

/// Best-effort terminal restore: raw mode off, and `LeaveAlternateScreen`
/// written straight to `/dev/tty` (not `out`, which the panic hook below
/// doesn't have access to, and which is the same terminal in both pick and
/// normal mode -- pick mode is the one case `out` differs from it, and pick
/// mode renders over `/dev/tty` for exactly this reason). Errors are
/// swallowed: this only ever runs while already unwinding an error or a
/// panic, and a second error here must not shadow or block that.
/// UI state carried across an `r` reload, matched by path: whatever no longer
/// exists in the new tree is dropped.
#[derive(Default)]
pub struct SavedUi {
    collapsed: HashSet<Vec<String>>,
    array_overrides: HashSet<Vec<String>>,
    tags: HashMap<Vec<String>, u8>,
    cursor_path: Option<Vec<String>>,
    sort_keys: bool,
    node_sorts: node_sort::Sorts,
    /// Shown in the status bar on the next start (e.g. a reload error).
    pub message: Option<String>,
}

pub enum TuiExit {
    Done(Option<String>),
    Reload(Box<SavedUi>),
}

pub struct TuiOpts {
    pub use_color: bool,
    pub pick: bool,
    pub mouse: bool,
    /// `r` reloads (only offered when the input is a file).
    pub reload_ok: bool,
    pub saved: Option<SavedUi>,
    /// `--path` in the TUI: the cursor starts there (the whole document stays
    /// visible) instead of the path becoming the root.
    pub start_path: Option<String>,
    /// One-off status-bar message shown on open (e.g. duplicate-key warning).
    pub notice: Option<String>,
    /// `--watch`: reload when this file's modification time changes.
    pub watch: Option<std::path::PathBuf>,
    /// CSV: start in the table view.
    pub table_first: bool,
}

fn save_ui(state: &AppState) -> SavedUi {
    SavedUi {
        collapsed: state.collapsed.clone(),
        array_overrides: state.array_overrides.clone(),
        tags: state.tags.clone(),
        cursor_path: state.lines.get(state.cursor).map(|l| {
            if l.is_array_summary {
                keys::array_path_for_summary_line(&l.path).to_vec()
            } else {
                l.path.clone()
            }
        }),
        sort_keys: state.sort_keys,
        node_sorts: state.node_sort.map.clone(),
        message: None,
    }
}

/// The saved sets that still make sense for the new tree.
fn restored(
    saved: &SavedUi,
    containers: &HashSet<Vec<String>>,
) -> (HashSet<Vec<String>>, HashSet<Vec<String>>) {
    let keep = |set: &HashSet<Vec<String>>| set.intersection(containers).cloned().collect();
    (keep(&saved.collapsed), keep(&saved.array_overrides))
}

fn finish_restore(state: &mut AppState, saved: SavedUi) {
    state.sort_keys = saved.sort_keys;
    state.node_sort.map = saved.node_sorts;
    match state.source {
        state::Source::Json(node) => rebuild_json_lines(state, node),
        state::Source::Xml(node) => state::rebuild_xml_lines(state, node),
        state::Source::None => {}
    }
    if !saved.tags.is_empty() {
        state::ensure_all_paths(state);
    }
    let known: HashSet<&Vec<String>> = state.all_paths.iter().map(|(p, _)| p).collect();
    state.tags = saved
        .tags
        .into_iter()
        .filter(|(p, _)| known.contains(p))
        .collect();
    if let Some(p) = saved.cursor_path {
        keys::move_cursor_to_path(state, &p);
    }
    state.status_message = saved.message;
}

fn restore_terminal_best_effort() {
    let _ = disable_raw_mode();
    if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
        let _ = tty.execute(DisableMouseCapture);
        let _ = tty.execute(LeaveAlternateScreen);
    }
}

/// Installs a panic hook that restores the terminal before the default
/// hook prints the panic message -- otherwise a panic anywhere in the loop
/// (a `render`/`handle_key` bug, not just an `io::Result` `?`) leaves the
/// terminal in raw mode on the alternate screen with no visible message
/// and no working shell until the user runs `reset` (issue #127). Installs
/// only once per process; a second TUI session in the same run (there
/// isn't one today, but nothing prevents it) doesn't stack duplicate hooks.
fn install_panic_restore_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_best_effort();
            previous(info);
        }));
    });
}

const WATCH_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// Remembers the file's modification time (`None` while it is missing, as
/// during an editor's atomic replace) and says when it differs.
struct Watcher {
    path: std::path::PathBuf,
    seen: Option<std::time::SystemTime>,
}

impl Watcher {
    fn new(path: std::path::PathBuf) -> Self {
        let seen = modified(&path);
        Watcher { path, seen }
    }

    fn changed(&self) -> bool {
        modified(&self.path) != self.seen
    }
}

fn modified(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

enum Next {
    Event(Event),
    FileChanged,
}

/// Blocks for the next terminal event; with a watcher it wakes every
/// `WATCH_POLL` to check the file. A change reloads through the same path as
/// `r` (so a half-written file just keeps the old view, and the next write
/// reloads again).
fn next_event(watcher: Option<&mut Watcher>) -> io::Result<Next> {
    let Some(w) = watcher else {
        return Ok(Next::Event(event::read()?));
    };
    loop {
        if event::poll(WATCH_POLL)? {
            return Ok(Next::Event(event::read()?));
        }
        if w.changed() {
            return Ok(Next::FileChanged);
        }
    }
}

/// Renders over `/dev/tty` in pick mode rather than stdout, since pick
/// mode's whole point is capturing stdout (`$(treeq --pick file.json)` or
/// a pipe into `tmux load-buffer`) -- the UI must stay off that stream.
fn run_loop<W, F>(
    mut state: AppState,
    mut rebuild: F,
    out: W,
    mouse: bool,
    reload_ok: bool,
    watch: Option<std::path::PathBuf>,
) -> io::Result<TuiExit>
where
    W: io::Write,
    F: FnMut(&mut AppState),
{
    install_panic_restore_hook();
    enable_raw_mode()?;
    let mut out = out;
    if let Err(e) = out.execute(EnterAlternateScreen) {
        let _ = disable_raw_mode();
        return Err(e);
    }
    if mouse {
        let _ = out.execute(EnableMouseCapture);
    }
    let backend = CrosstermBackend::new(out);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(e) => {
            let _ = disable_raw_mode();
            return Err(e);
        }
    };

    // However the loop below ends -- a clean quit, or an `io::Result` `?`
    // propagating out of `draw`/`event::read` -- the terminal must be
    // restored on every path, not just the success one (issue #127).
    let result = (|| -> io::Result<TuiExit> {
        let mut picked = None;
        let mut watcher = watch.map(Watcher::new);
        loop {
            terminal.draw(|f| render_frame(f, &state))?;
            // Non-key events (notably `Resize`) just fall through to the redraw
            // at the top of the loop; key releases are dropped so Windows
            // doesn't see every key twice (issue #125).
            let event = match next_event(watcher.as_mut())? {
                Next::Event(e) => e,
                Next::FileChanged => return Ok(TuiExit::Reload(Box::new(save_ui(&state)))),
            };
            if let Event::Mouse(m) = event {
                handle_mouse(&mut state, m);
                if matches!(m.kind, MouseEventKind::Down(_)) || state.pending_cursor_path.is_some()
                {
                    rebuild(&mut state);
                }
            } else if let Event::Key(key) = event
                && key.kind == KeyEventKind::Press
            {
                if reload_ok
                    && key.code == KeyCode::Char('r')
                    && key.modifiers.is_empty()
                    && !modal_active(&state)
                {
                    return Ok(TuiExit::Reload(Box::new(save_ui(&state))));
                }
                let quit = handle_key_event(&mut state, key);
                if key_may_change_lines(&state, &key) {
                    rebuild(&mut state);
                }
                if state.pick_result.is_some() {
                    picked = state.pick_result.take();
                }
                if quit {
                    break;
                }
            }
        }
        Ok(TuiExit::Done(picked))
    })();

    let _ = disable_raw_mode();
    if mouse {
        let _ = terminal.backend_mut().execute(DisableMouseCapture);
    }
    let _ = terminal.backend_mut().execute(LeaveAlternateScreen);
    result
}

/// Routes one key press; `true` means quit. `handle_key` only sees
/// `key.code`, so a Ctrl chord used to arrive as its bare letter: Ctrl+C ran
/// `c` (collapse all, issue #125) and Ctrl+E ran `e` (expand all). Now Ctrl+C
/// quits, Ctrl+d/u page (issue #88), and every other Ctrl chord is ignored.
/// Ctrl+Alt is skipped: on some layouts AltGr reports as Ctrl+Alt and is how
/// `[`, `{`, `@` etc. are typed, into the search box included.
fn handle_key_event(state: &mut AppState, key: KeyEvent) -> bool {
    let from = history::before(state, &key);
    let quit = dispatch_key_event(state, key);
    if let Some(from) = from {
        history::record(state, from);
    }
    quit
}

fn dispatch_key_event(state: &mut AppState, key: KeyEvent) -> bool {
    let ctrl =
        key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
    if !ctrl {
        return handle_key(state, key.code);
    }
    match key.code {
        KeyCode::Char('c') => return true,
        KeyCode::Char('d') => keys::half_page_down(state),
        KeyCode::Char('u') => keys::half_page_up(state),
        KeyCode::Char('o') => history::step(state, history::Dir::Back),
        _ => {}
    }
    false
}

/// Wheel moves the cursor three rows; a left click selects the row, and
/// clicking the row that is already selected toggles it. Ignored while a
/// modal (help, popup, inspect, text entry) owns the keyboard.
/// Plain navigation can't change which lines exist, so skip the full
/// re-flatten for it (issue #132) -- unless a search/goto left a cursor
/// target to resolve, or filter text is being typed.
fn key_may_change_lines(state: &AppState, key: &KeyEvent) -> bool {
    if state.pending_cursor_path.is_some() || state.filter_typing {
        return true;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return false; // Ctrl+d/u paging; every other chord is ignored
    }
    !matches!(
        key.code,
        KeyCode::Down
            | KeyCode::Up
            | KeyCode::PageDown
            | KeyCode::PageUp
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Char('j' | 'k' | 'G' | 'H' | 'M' | 'L' | 'i' | 'y' | 'Y' | 'v' | '?')
    )
}

fn modal_active(state: &AppState) -> bool {
    state.help_visible
        || state.popup_visible
        || state.inspect_visible
        || state.searching
        || state.filter_typing
        || state.goto_input.is_some()
        || state.export.is_some()
        || state.node_sort.prompt.is_some()
        || state.table.is_some()
        || state.awaiting_depth
        || state.visual_anchor.is_some()
}

fn handle_mouse(state: &mut AppState, m: MouseEvent) {
    if modal_active(state) {
        return;
    }
    match m.kind {
        MouseEventKind::ScrollDown => (0..3).for_each(|_| {
            handle_key(state, KeyCode::Down);
        }),
        MouseEventKind::ScrollUp => (0..3).for_each(|_| {
            handle_key(state, KeyCode::Up);
        }),
        MouseEventKind::Down(MouseButton::Left) => {
            // Row 0 is the tree's top border.
            let Some(row) = (m.row as usize).checked_sub(1) else {
                return;
            };
            if row >= state.viewport_height.get() {
                return;
            }
            let idx = state.scroll_offset.get() + row;
            if idx >= state.lines.len() {
                return;
            }
            if idx == state.cursor {
                handle_key(state, KeyCode::Tab);
            } else {
                state.cursor = idx;
            }
        }
        _ => {}
    }
}

fn open_tty() -> io::Result<std::fs::File> {
    OpenOptions::new().read(true).write(true).open("/dev/tty")
}

/// Every field's starting value, in one place: adding an `AppState` field
/// is one edit here instead of one per entry point.
#[allow(clippy::too_many_arguments)]
fn initial_state<'a>(
    lines: Vec<state::Line>,
    collapsed: HashSet<Vec<String>>,
    all_container_paths: HashSet<Vec<String>>,
    array_overrides: HashSet<Vec<String>>,
    all_paths: Vec<(Vec<String>, String)>,
    is_json: bool,
    use_color: bool,
    pick: bool,
    source: state::Source<'a>,
) -> AppState<'a> {
    AppState {
        lines,
        collapsed,
        all_container_paths,
        array_overrides,
        tags: HashMap::new(),
        cursor: 0,
        search: String::new(),
        searching: false,
        use_color,
        status_message: None,
        help_visible: false,
        help_scroll: Default::default(),
        is_json,
        scroll_offset: std::cell::Cell::new(0),
        viewport_height: std::cell::Cell::new(0),
        all_paths,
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
        pick_mode: pick,
        pick_result: None,
        visual_anchor: None,
        goto_input: None,
        filter: None,
        filter_typing: false,
        all_paths_built: false,
        popup_cache: Default::default(),
        source,
    }
}

pub fn run_json_tui(node: &JsonNode, opts: TuiOpts) -> io::Result<TuiExit> {
    let mut all_container_paths = HashSet::new();
    collect_container_paths_json(node, &[], &mut all_container_paths);
    let (collapsed, array_overrides) = match &opts.saved {
        Some(saved) => restored(saved, &all_container_paths),
        None => Default::default(),
    };
    let mut lines = Vec::new();
    flatten_json(
        node,
        &[],
        0,
        &collapsed,
        &array_overrides,
        false,
        &mut lines,
    );
    let mut state = initial_state(
        lines,
        collapsed,
        all_container_paths,
        array_overrides,
        Vec::new(),
        true,
        opts.use_color,
        opts.pick,
        state::Source::Json(node),
    );
    if let Some(saved) = opts.saved {
        finish_restore(&mut state, saved);
    }
    state.status_message = state.status_message.or(opts.notice);
    if opts.table_first {
        table::open(&mut state);
    }
    let rebuild = |s: &mut AppState| rebuild_json_lines(s, node);
    if let Some(p) = &opts.start_path {
        state::ensure_all_paths(&mut state);
        keys::goto_typed_path(&mut state, p);
        rebuild(&mut state);
    }
    if opts.pick {
        run_loop(
            state,
            rebuild,
            open_tty()?,
            opts.mouse,
            opts.reload_ok,
            opts.watch,
        )
    } else {
        run_loop(
            state,
            rebuild,
            io::stdout(),
            opts.mouse,
            opts.reload_ok,
            opts.watch,
        )
    }
}

pub fn run_xml_tui(node: &XmlNode, opts: TuiOpts) -> io::Result<TuiExit> {
    let mut all_container_paths = HashSet::new();
    collect_container_paths_xml(node, &[], &mut all_container_paths);
    let (collapsed, _) = match &opts.saved {
        Some(saved) => restored(saved, &all_container_paths),
        None => Default::default(),
    };
    let mut lines = Vec::new();
    flatten_xml(node, &[], 0, &collapsed, false, &mut lines);
    let mut state = initial_state(
        lines,
        collapsed,
        all_container_paths,
        HashSet::new(),
        Vec::new(),
        false,
        opts.use_color,
        opts.pick,
        state::Source::Xml(node),
    );
    if let Some(saved) = opts.saved {
        finish_restore(&mut state, saved);
    }
    let rebuild = |s: &mut AppState| rebuild_xml_lines(s, node);
    if let Some(p) = &opts.start_path {
        state::ensure_all_paths(&mut state);
        keys::goto_typed_path(&mut state, p);
        rebuild(&mut state);
    }
    if opts.pick {
        run_loop(
            state,
            rebuild,
            open_tty()?,
            opts.mouse,
            opts.reload_ok,
            opts.watch,
        )
    } else {
        run_loop(
            state,
            rebuild,
            io::stdout(),
            opts.mouse,
            opts.reload_ok,
            opts.watch,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_for(json: &str) -> AppState<'static> {
        let node = JsonNode::from_value(&serde_json::from_str(json).unwrap());
        let mut lines = Vec::new();
        flatten_json(
            &node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut lines,
        );
        let mut containers = HashSet::new();
        collect_container_paths_json(&node, &[], &mut containers);
        initial_state(
            lines,
            HashSet::new(),
            containers,
            HashSet::new(),
            Vec::new(),
            true,
            false,
            false,
            state::Source::None,
        )
    }

    fn press(state: &mut AppState, code: KeyCode, modifiers: KeyModifiers) -> bool {
        handle_key_event(state, KeyEvent::new(code, modifiers))
    }

    #[test]
    fn ctrl_c_quits_but_plain_c_collapses_all() {
        let mut state = state_for(r#"{"a":{"b":1}}"#);
        assert!(press(&mut state, KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(
            state.collapsed.is_empty(),
            "Ctrl+C must not run collapse-all"
        );
        assert!(!press(&mut state, KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(!state.collapsed.is_empty(), "plain c is still collapse-all");
    }

    #[test]
    fn other_ctrl_chords_are_ignored_instead_of_acting_as_their_bare_letter() {
        // Ctrl+E used to run `e` (expand all); Ctrl+X ran `x` (clear tags).
        let mut state = state_for(r#"{"a":{"b":1}}"#);
        state.collapsed.insert(vec!["a".to_string()]);
        state.tags.insert(vec!["a".to_string()], 1);
        assert!(!press(
            &mut state,
            KeyCode::Char('e'),
            KeyModifiers::CONTROL
        ));
        assert!(!press(
            &mut state,
            KeyCode::Char('x'),
            KeyModifiers::CONTROL
        ));
        assert_eq!(state.collapsed.len(), 1);
        assert_eq!(state.tags.len(), 1);
    }

    #[test]
    fn ctrl_d_and_ctrl_u_move_half_a_viewport() {
        // Issue #88.
        let many: Vec<String> = (0..100).map(|i| format!("\"k{i}\":{i}")).collect();
        let mut state = state_for(&format!("{{{}}}", many.join(",")));
        state.viewport_height.set(20);
        press(&mut state, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(state.cursor, 10);
        press(&mut state, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(state.cursor, 20);
        press(&mut state, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(state.cursor, 10);
        for _ in 0..5 {
            press(&mut state, KeyCode::Char('u'), KeyModifiers::CONTROL);
        }
        assert_eq!(state.cursor, 0, "clamps at the top");
        state.cursor = 95;
        for _ in 0..3 {
            press(&mut state, KeyCode::Char('d'), KeyModifiers::CONTROL);
        }
        assert_eq!(state.cursor, 99, "clamps at the last line");
    }

    #[test]
    fn half_page_is_at_least_one_line_before_the_first_frame_sets_a_height() {
        let mut state = state_for(r#"{"a":1,"b":2,"c":3}"#);
        press(&mut state, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(state.cursor, 1);
    }

    #[test]
    fn altgr_typed_characters_reach_the_search_box() {
        // Some layouts report AltGr as Ctrl+Alt; `[` must still type.
        let mut state = state_for(r#"{"a":1}"#);
        state.searching = true;
        press(
            &mut state,
            KeyCode::Char('['),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(state.search, "[");
    }

    /// Regression guard for issue #127: `run_json_tui`/`run_xml_tui` call
    /// this on every invocation, so installing it more than once (as a
    /// panic hook, a process-wide resource) must be safe and a no-op past
    /// the first call. Doesn't drive an actual panic through it: the panic
    /// hook is process-global, and replacing it here would also intercept
    /// unrelated `#[should_panic]`/`catch_unwind` tests running
    /// concurrently in the same test binary.
    #[test]
    fn panic_restore_hook_installs_idempotently() {
        install_panic_restore_hook();
        install_panic_restore_hook();
    }

    #[test]
    fn mouse_wheel_moves_the_cursor_and_clicks_select_then_toggle() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        let mut state = state_for(r#"{"a": {"x": 1}, "b": 2, "c": 3}"#);
        state.viewport_height.set(10);
        let ev = |kind, row| MouseEvent {
            kind,
            column: 2,
            row,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut state, ev(MouseEventKind::ScrollDown, 3));
        assert_eq!(state.cursor, 3.min(state.lines.len() - 1));
        // click row 1 (first tree row) selects line 0, a second click collapses it
        handle_mouse(&mut state, ev(MouseEventKind::Down(MouseButton::Left), 1));
        assert_eq!(state.cursor, 0);
        let before = state.collapsed.len();
        handle_mouse(&mut state, ev(MouseEventKind::Down(MouseButton::Left), 1));
        assert_ne!(state.collapsed.len(), before);
        // clicks past the content or on the border do nothing
        handle_mouse(&mut state, ev(MouseEventKind::Down(MouseButton::Left), 0));
        assert_eq!(state.cursor, 0);
    }

    #[test]
    fn reload_state_keeps_what_still_exists_and_drops_the_rest() {
        let mut state = state_for(r#"{"a": {"x": 1}, "b": {"y": 2}}"#);
        state.collapsed.insert(vec!["a".to_string()]);
        state.collapsed.insert(vec!["gone".to_string()]);
        state.tags.insert(vec!["b".to_string(), "y".to_string()], 3);
        state.tags.insert(vec!["gone".to_string()], 1);
        state.all_paths = vec![(vec!["b".to_string(), "y".to_string()], String::new())];
        state.cursor = 2;
        let saved = save_ui(&state);
        assert_eq!(saved.cursor_path.as_deref(), Some(&["b".to_string()][..]));

        let new_containers: HashSet<Vec<String>> =
            [vec!["a".to_string()], vec!["b".to_string()]].into();
        let (collapsed, _) = restored(&saved, &new_containers);
        assert_eq!(collapsed, [vec!["a".to_string()]].into());

        let mut fresh = state_for(r#"{"a": {"x": 1}, "b": {"y": 2}}"#);
        fresh.all_paths = state.all_paths.clone();
        finish_restore(&mut fresh, saved);
        assert_eq!(fresh.tags.len(), 1);
        assert_eq!(fresh.cursor, 2);
    }

    #[test]
    fn plain_navigation_skips_the_rebuild_but_structural_keys_and_pending_targets_do_not() {
        let mut state = state_for(r#"{"a": {"x": 1}}"#);
        let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
        assert!(!key_may_change_lines(&state, &key(KeyCode::Char('j'))));
        assert!(!key_may_change_lines(&state, &key(KeyCode::Down)));
        assert!(key_may_change_lines(&state, &key(KeyCode::Tab)));
        assert!(key_may_change_lines(&state, &key(KeyCode::Char('e'))));
        state.filter_typing = true;
        assert!(key_may_change_lines(&state, &key(KeyCode::Char('j'))));
        state.filter_typing = false;
        state.pending_cursor_path = Some(vec!["a".to_string()]);
        assert!(key_may_change_lines(&state, &key(KeyCode::Char('j'))));
    }

    const SORT_DOC: &str = r#"{"b": {"z": 1, "a": 2}, "a": [3, 1, 2], "c": 0}"#;

    fn sort_fixture() -> (AppState<'static>, JsonNode) {
        let node = JsonNode::from_value(&serde_json::from_str(SORT_DOC).unwrap());
        (state_for(SORT_DOC), node)
    }

    fn press_s(state: &mut AppState, node: &JsonNode) {
        press(state, KeyCode::Char('s'), KeyModifiers::NONE);
        rebuild_json_lines(state, node);
    }

    fn keys_in_order(state: &AppState) -> Vec<String> {
        state.lines.iter().map(|l| l.key.clone()).collect()
    }

    #[test]
    fn s_sorts_object_keys_at_every_depth_and_leaves_arrays_alone() {
        let (mut state, node) = sort_fixture();
        press_s(&mut state, &node);
        assert_eq!(
            keys_in_order(&state),
            ["a", "[0]", "[1]", "[2]", "b", "a", "z", "c"]
        );
        assert_eq!(state.status_message.as_deref(), Some("keys sorted"));
    }

    #[test]
    fn s_twice_restores_the_original_order() {
        let (mut state, node) = sort_fixture();
        let before = keys_in_order(&state);
        press_s(&mut state, &node);
        press_s(&mut state, &node);
        assert_eq!(keys_in_order(&state), before);
        assert_eq!(state.status_message.as_deref(), Some("original key order"));
    }

    #[test]
    fn the_cursor_stays_on_the_same_node_when_sorting() {
        let (mut state, node) = sort_fixture();
        state.cursor = state
            .lines
            .iter()
            .position(|l| l.path == ["b", "z"])
            .unwrap();
        press_s(&mut state, &node);
        assert_eq!(state.lines[state.cursor].path, ["b", "z"]);
        press_s(&mut state, &node);
        assert_eq!(state.lines[state.cursor].path, ["b", "z"]);
    }

    #[test]
    fn folds_and_tags_survive_sorting() {
        let (mut state, node) = sort_fixture();
        state.collapsed.insert(vec!["b".to_string()]);
        state.tags.insert(vec!["c".to_string()], 3);
        rebuild_json_lines(&mut state, &node);
        press_s(&mut state, &node);
        assert!(state.collapsed.contains(&vec!["b".to_string()]));
        assert_eq!(state.tags.get(&vec!["c".to_string()]), Some(&3));
        assert_eq!(keys_in_order(&state), ["a", "[0]", "[1]", "[2]", "b", "c"]);
    }

    const SORT_XML: &str = r#"<r z="1" a="2"><item n="1"/><beta>b</beta><item n="0"/><note>x <zz/> y <aa/></note></r>"#;

    fn sorted_xml_state() -> (AppState<'static>, &'static XmlNode) {
        let doc = roxmltree::Document::parse(SORT_XML).unwrap();
        let node: &'static XmlNode = Box::leak(Box::new(XmlNode::from_document(&doc).unwrap()));
        let mut lines = Vec::new();
        flatten::flatten_xml(node, &[], 0, &HashSet::new(), false, &mut lines);
        let state = initial_state(
            lines,
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
            Vec::new(),
            false,
            false,
            false,
            state::Source::Xml(node),
        );
        (state, node)
    }

    fn press_s_xml(state: &mut AppState, node: &XmlNode) {
        press(state, KeyCode::Char('s'), KeyModifiers::NONE);
        state::rebuild_xml_lines(state, node);
    }

    #[test]
    fn s_sorts_xml_attributes_and_elements_by_name_keeping_their_indexes() {
        let (mut state, node) = sorted_xml_state();
        let before = keys_in_order(&state);
        press_s_xml(&mut state, node);
        assert_eq!(
            keys_in_order(&state),
            [
                "@a", "@z", "beta", "item[0]", "@n", "item[1]", "@n", "note", "#text[0]", "zz",
                "#text[1]", "aa"
            ],
            "mixed content in note keeps document order"
        );
        assert_eq!(state.status_message.as_deref(), Some("keys sorted"));
        press_s_xml(&mut state, node);
        assert_eq!(keys_in_order(&state), before);
    }

    #[test]
    fn the_cursor_stays_on_the_same_xml_element_when_sorting() {
        let (mut state, node) = sorted_xml_state();
        state.cursor = state
            .lines
            .iter()
            .position(|l| l.path == ["item[1]"])
            .unwrap();
        press_s_xml(&mut state, node);
        assert_eq!(state.lines[state.cursor].path, ["item[1]"]);
    }

    #[test]
    fn s_is_a_structural_key_so_the_event_loop_rebuilds_after_it() {
        let state = state_for(SORT_DOC);
        let key = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
        assert!(key_may_change_lines(&state, &key));
    }

    #[test]
    fn typing_s_in_search_does_not_toggle_sorting() {
        let (mut state, _node) = sort_fixture();
        press(&mut state, KeyCode::Char('/'), KeyModifiers::NONE);
        press(&mut state, KeyCode::Char('s'), KeyModifiers::NONE);
        assert!(!state.sort_keys);
        assert_eq!(state.search, "s");
    }

    #[test]
    fn sorting_a_large_object_orders_every_key() {
        let body: String = (0..5_000)
            .rev()
            .map(|i| format!("\"k{i:05}\": {i},"))
            .collect();
        let doc = format!("{{{body}\"a\": 0}}");
        let node = JsonNode::from_value(&serde_json::from_str(&doc).unwrap());
        let mut state = state_for(&doc);
        press_s(&mut state, &node);
        let keys = keys_in_order(&state);
        assert_eq!(keys[0], "a");
        assert!(keys[1..].windows(2).all(|w| w[0] <= w[1]));
    }

    const HIST_DOC: &str = r#"{"a": {"x": 1, "y": 2}, "b": [1, 2, 3], "c": {"d": {"e": 5}}}"#;

    fn hist_fixture() -> (AppState<'static>, &'static JsonNode) {
        // Leaked so the state can borrow it as its `Source`: history checks
        // its targets against the search index, which is built from there.
        let node: &'static JsonNode = Box::leak(Box::new(JsonNode::from_value(
            &serde_json::from_str(HIST_DOC).unwrap(),
        )));
        let mut lines = Vec::new();
        flatten_json(
            node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut lines,
        );
        let mut containers = HashSet::new();
        collect_container_paths_json(node, &[], &mut containers);
        let state = initial_state(
            lines,
            HashSet::new(),
            containers,
            HashSet::new(),
            Vec::new(),
            true,
            false,
            false,
            state::Source::Json(node),
        );
        (state, node)
    }

    /// One pass of the real event loop: handle the key, then rebuild if needed.
    fn tap(state: &mut AppState, node: &JsonNode, code: KeyCode, mods: KeyModifiers) {
        let key = KeyEvent::new(code, mods);
        handle_key_event(state, key);
        if key_may_change_lines(state, &key) {
            rebuild_json_lines(state, node);
        }
    }

    fn tap_char(state: &mut AppState, node: &JsonNode, c: char) {
        tap(state, node, KeyCode::Char(c), KeyModifiers::NONE);
    }

    fn at(state: &AppState) -> Vec<String> {
        state.lines[state.cursor].path.clone()
    }

    #[test]
    fn bracket_goes_back_to_where_a_big_jump_started_and_forward_again() {
        let (mut state, node) = hist_fixture();
        tap_char(&mut state, node, 'G');
        let last = at(&state);
        assert_ne!(last, ["a"]);
        tap_char(&mut state, node, '[');
        assert_eq!(at(&state), ["a"]);
        tap_char(&mut state, node, ']');
        assert_eq!(at(&state), last);
    }

    #[test]
    fn ctrl_o_is_an_alias_for_back() {
        let (mut state, node) = hist_fixture();
        tap_char(&mut state, node, 'G');
        tap(&mut state, node, KeyCode::Char('o'), KeyModifiers::CONTROL);
        assert_eq!(at(&state), ["a"]);
    }

    #[test]
    fn single_line_steps_are_not_recorded() {
        let (mut state, node) = hist_fixture();
        tap_char(&mut state, node, 'j');
        tap_char(&mut state, node, 'k');
        tap_char(&mut state, node, '[');
        assert_eq!(state.status_message.as_deref(), Some("no older jump"));
    }

    #[test]
    fn empty_history_reports_both_ends() {
        let (mut state, node) = hist_fixture();
        tap_char(&mut state, node, ']');
        assert_eq!(state.status_message.as_deref(), Some("no newer jump"));
        tap_char(&mut state, node, '[');
        assert_eq!(state.status_message.as_deref(), Some("no older jump"));
        assert_eq!(state.cursor, 0);
    }

    #[test]
    fn a_new_jump_after_going_back_discards_the_forward_stack() {
        let (mut state, node) = hist_fixture();
        tap_char(&mut state, node, 'G');
        tap_char(&mut state, node, '[');
        tap_char(&mut state, node, 'G');
        tap_char(&mut state, node, ']');
        assert_eq!(state.status_message.as_deref(), Some("no newer jump"));
    }

    #[test]
    fn goto_path_is_recorded_and_hidden_targets_are_revealed_on_return() {
        let (mut state, node) = hist_fixture();
        tap_char(&mut state, node, 'c'); // collapse everything
        tap_char(&mut state, node, ':');
        for ch in "c.d.e".chars() {
            tap_char(&mut state, node, ch);
        }
        tap(&mut state, node, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(at(&state), ["c", "d", "e"]);
        tap_char(&mut state, node, '[');
        assert_eq!(at(&state), ["a"]);
        tap_char(&mut state, node, 'c'); // hide the target again
        tap_char(&mut state, node, ']');
        assert_eq!(at(&state), ["c", "d", "e"]);
    }

    #[test]
    fn history_is_bounded_to_one_hundred_entries() {
        let (mut state, node) = hist_fixture();
        for _ in 0..150 {
            tap_char(&mut state, node, 'G');
            tap_char(&mut state, node, 'g');
            tap_char(&mut state, node, 'g');
        }
        let mut steps = 0;
        loop {
            state.status_message = None;
            tap_char(&mut state, node, '[');
            if state.status_message.as_deref() == Some("no older jump") {
                break;
            }
            steps += 1;
            assert!(steps <= 200, "unbounded history");
        }
        assert_eq!(steps, 100);
    }

    #[test]
    fn typing_brackets_into_search_is_not_history_navigation() {
        let (mut state, node) = hist_fixture();
        tap_char(&mut state, node, 'G');
        tap_char(&mut state, node, '/');
        tap_char(&mut state, node, '[');
        assert_eq!(state.search, "[");
        assert_ne!(state.status_message.as_deref(), Some("no older jump"));
    }

    const EXPORT_DOC: &str =
        r#"{"user": {"name": "A", "big": 12345678901234567890123, "tags": ["x", "y"]}, "n": 1}"#;

    fn export_fixture(doc: &str) -> (AppState<'static>, &'static JsonNode) {
        let node: &'static JsonNode = Box::leak(Box::new(JsonNode::from_value(
            &serde_json::from_str(doc).unwrap(),
        )));
        let mut lines = Vec::new();
        flatten_json(
            node,
            &[],
            0,
            &HashSet::new(),
            &HashSet::new(),
            false,
            &mut lines,
        );
        let mut containers = HashSet::new();
        collect_container_paths_json(node, &[], &mut containers);
        let state = initial_state(
            lines,
            HashSet::new(),
            containers,
            HashSet::new(),
            Vec::new(),
            true,
            false,
            false,
            state::Source::Json(node),
        );
        (state, node)
    }

    fn xml_export_fixture(xml: &str) -> (AppState<'static>, &'static crate::xml_tree::XmlNode) {
        let doc = roxmltree::Document::parse(xml).unwrap();
        let node: &'static crate::xml_tree::XmlNode = Box::leak(Box::new(
            crate::xml_tree::XmlNode::from_document(&doc).unwrap(),
        ));
        let mut lines = Vec::new();
        flatten::flatten_xml(node, &[], 0, &HashSet::new(), false, &mut lines);
        let mut containers = HashSet::new();
        flatten::collect_container_paths_xml(node, &[], &mut containers);
        let state = initial_state(
            lines,
            HashSet::new(),
            containers,
            HashSet::new(),
            Vec::new(),
            false,
            false,
            false,
            state::Source::Xml(node),
        );
        (state, node)
    }

    fn tmp_file(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("treeq-export-{}-{n}-{tag}", std::process::id()))
    }

    /// Clears the suggested name and types `name` into the open prompt.
    fn type_name(state: &mut AppState, name: &str) {
        for _ in 0..80 {
            handle_key(state, KeyCode::Backspace);
        }
        for c in name.chars() {
            handle_key(state, KeyCode::Char(c));
        }
    }

    fn prompt(state: &AppState) -> String {
        state
            .export
            .as_ref()
            .map(|e| e.prompt_text())
            .unwrap_or_default()
    }

    fn go_to(state: &mut AppState, path: &[&str]) {
        let p: Vec<String> = path.iter().map(|s| s.to_string()).collect();
        state.cursor = state.lines.iter().position(|l| l.path == p).unwrap();
    }

    #[test]
    fn w_opens_a_prompt_suggesting_the_node_name_and_esc_cancels() {
        let (mut state, _n) = export_fixture(EXPORT_DOC);
        go_to(&mut state, &["user", "tags"]);
        handle_key(&mut state, KeyCode::Char('w'));
        assert_eq!(prompt(&state), "write to: tags.json");
        handle_key(&mut state, KeyCode::Esc);
        assert!(state.export.is_none());
    }

    #[test]
    fn enter_writes_the_subtree_as_pretty_json_with_full_number_precision() {
        let (mut state, _n) = export_fixture(EXPORT_DOC);
        go_to(&mut state, &["user"]);
        handle_key(&mut state, KeyCode::Char('w'));
        let file = tmp_file("user.json");
        type_name(&mut state, &file.to_string_lossy());
        handle_key(&mut state, KeyCode::Enter);
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).ok();
        assert!(text.contains("\n  \"name\": \"A\""), "not pretty: {text}");
        assert!(
            text.contains("12345678901234567890123"),
            "lost precision: {text}"
        );
        assert!(text.ends_with("}\n"));
        assert!(state.export.is_none());
        assert!(state.status_message.unwrap().starts_with("wrote "));
    }

    #[test]
    fn an_existing_file_needs_a_second_enter_and_typing_resets_the_confirmation() {
        let (mut state, _n) = export_fixture(EXPORT_DOC);
        go_to(&mut state, &["n"]);
        let file = tmp_file("n.json");
        std::fs::write(&file, "old").unwrap();
        handle_key(&mut state, KeyCode::Char('w'));
        type_name(&mut state, &file.to_string_lossy());
        handle_key(&mut state, KeyCode::Enter);
        assert!(prompt(&state).contains("exists: Enter overwrites"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        handle_key(&mut state, KeyCode::Backspace);
        assert!(!prompt(&state).contains("exists"));
        handle_key(&mut state, KeyCode::Char('n'));
        handle_key(&mut state, KeyCode::Enter);
        assert!(
            prompt(&state).contains("exists"),
            "confirmation must restart"
        );
        handle_key(&mut state, KeyCode::Enter);
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).ok();
        assert_eq!(text, "1\n");
    }

    #[test]
    fn there_is_no_size_cap_unlike_the_value_yank() {
        let big = format!(r#"{{"s": "{}"}}"#, "x".repeat(300_000));
        let (mut state, _n) = export_fixture(&big);
        go_to(&mut state, &["s"]);
        handle_key(&mut state, KeyCode::Char('w'));
        let file = tmp_file("s.json");
        type_name(&mut state, &file.to_string_lossy());
        handle_key(&mut state, KeyCode::Enter);
        let len = std::fs::metadata(&file).unwrap().len();
        std::fs::remove_file(&file).ok();
        assert_eq!(len, 300_003); // quotes + newline
    }

    #[test]
    fn an_empty_name_or_an_unwritable_path_reports_instead_of_crashing() {
        let (mut state, _n) = export_fixture(EXPORT_DOC);
        handle_key(&mut state, KeyCode::Char('w'));
        type_name(&mut state, "");
        handle_key(&mut state, KeyCode::Enter);
        assert_eq!(
            state.status_message.as_deref(),
            Some("write cancelled: no file name")
        );
        handle_key(&mut state, KeyCode::Char('w'));
        type_name(&mut state, "/no/such/dir/x.json");
        handle_key(&mut state, KeyCode::Enter);
        assert!(state.status_message.unwrap().starts_with("write failed"));
        assert!(state.export.is_none());
    }

    #[test]
    fn suggested_names_are_filesystem_safe() {
        let s = |p: &[&str], e| {
            export::suggested_name(&p.iter().map(|x| x.to_string()).collect::<Vec<_>>(), e)
        };
        assert_eq!(s(&["a", "tags"], "json"), "tags.json");
        assert_eq!(s(&["book[1]"], "xml"), "book_1_.xml");
        assert_eq!(s(&["b", "@id"], "txt"), "id.txt");
        assert_eq!(s(&["a/b"], "json"), "a_b.json");
        assert_eq!(s(&["@"], "txt"), "export.txt");
    }

    #[test]
    fn xml_elements_export_as_xml_and_attributes_as_text() {
        let (mut state, _n) = xml_export_fixture(r#"<r><b id="7">t&amp;</b></r>"#);
        go_to(&mut state, &["b"]);
        handle_key(&mut state, KeyCode::Char('w'));
        assert_eq!(prompt(&state), "write to: b.xml");
        let file = tmp_file("b.xml");
        type_name(&mut state, &file.to_string_lossy());
        handle_key(&mut state, KeyCode::Enter);
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).ok();
        assert_eq!(text, "<b id=\"7\">t&amp;</b>\n");
        go_to(&mut state, &["b", "@id"]);
        handle_key(&mut state, KeyCode::Char('w'));
        assert_eq!(prompt(&state), "write to: id.txt");
    }

    #[test]
    fn pick_mode_refuses_to_write_files() {
        let (mut state, _n) = export_fixture(EXPORT_DOC);
        state.pick_mode = true;
        handle_key(&mut state, KeyCode::Char('w'));
        assert!(state.export.is_none());
        assert_eq!(
            state.status_message.as_deref(),
            Some("write: not available in pick mode")
        );
    }

    #[test]
    fn keys_typed_into_the_prompt_do_not_trigger_other_commands() {
        let (mut state, _n) = export_fixture(EXPORT_DOC);
        handle_key(&mut state, KeyCode::Char('w'));
        for c in "qxcs".chars() {
            handle_key(&mut state, KeyCode::Char(c));
        }
        assert!(state.export.is_some());
        assert!(!state.sort_keys && state.tags.is_empty());
        assert!(prompt(&state).ends_with("qxcs"));
    }

    #[test]
    fn the_prompt_counts_as_a_modal_so_the_mouse_is_ignored() {
        let (mut state, _n) = export_fixture(EXPORT_DOC);
        handle_key(&mut state, KeyCode::Char('w'));
        assert!(modal_active(&state));
    }

    const TABLE_DOC: &str = r#"{"people": [{"id": 1, "name": "Alice", "tags": ["a"]}, {"id": 2, "age": 30}], "plain": [1, 2], "obj": {"k": 1}}"#;

    fn table_state(doc: &str) -> AppState<'static> {
        export_fixture(doc).0
    }

    fn grid(buffer: &ratatui::buffer::Buffer) -> String {
        let a = buffer.area;
        (0..a.height)
            .map(|y| {
                (0..a.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn drawn(state: &AppState, w: u16, h: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render_frame(f, state)).unwrap();
        grid(terminal.backend().buffer())
    }

    #[test]
    fn t_opens_a_table_for_an_array_of_objects_and_esc_closes_it() {
        let mut state = table_state(TABLE_DOC);
        go_to(&mut state, &["people"]);
        handle_key(&mut state, KeyCode::Char('t'));
        let view = state.table.as_ref().expect("table should open");
        assert_eq!(view.columns, ["id", "name", "tags", "age"]);
        assert_eq!(view.rows, 2);
        assert!(modal_active(&state));
        handle_key(&mut state, KeyCode::Esc);
        assert!(state.table.is_none());
    }

    #[test]
    fn t_on_anything_else_explains_instead_of_opening() {
        let mut state = table_state(TABLE_DOC);
        for path in [&["plain"][..], &["obj"][..], &["people", "[0]"][..]] {
            go_to(&mut state, path);
            handle_key(&mut state, KeyCode::Char('t'));
            assert!(state.table.is_none(), "{path:?}");
            assert_eq!(
                state.status_message.as_deref(),
                Some("table: needs an array of objects")
            );
        }
    }

    #[test]
    fn t_tables_an_xml_elements_children_and_sorts_numbers_as_numbers() {
        let (mut state, _) = xml_export_fixture(ITEMS_XML);
        press_on(&mut state, &["items"], &[KeyCode::Char('t')]);
        let text = drawn(&state, 100, 24);
        assert!(text.contains("@price") && text.contains("title"), "{text}");
        handle_key(&mut state, KeyCode::Char('s'));
        assert_eq!(
            shown_order(&state),
            [1, 0, 2],
            "9.99 before 120, missing last"
        );
        handle_key(&mut state, KeyCode::Esc);
        press_on(
            &mut state,
            &["items", "item[0]", "title"],
            &[KeyCode::Char('t')],
        );
        assert!(state.table.is_none());
        assert_eq!(
            state.status_message.as_deref(),
            Some("table: needs an element with child elements")
        );
    }

    #[test]
    fn the_table_renders_header_rows_title_and_blank_missing_cells() {
        let mut state = table_state(TABLE_DOC);
        go_to(&mut state, &["people"]);
        handle_key(&mut state, KeyCode::Char('t'));
        let text = drawn(&state, 100, 24);
        assert!(text.contains("Table people 2×4"), "{text}");
        assert!(text.contains("id") && text.contains("name") && text.contains("age"));
        assert!(text.contains("\"Alice\""));
        assert!(text.contains(r#"["a"]"#), "nested value as compact JSON");
        assert!(text.contains("30"));
    }

    fn open_table(doc: &str, path: &[&str]) -> AppState<'static> {
        let mut state = table_state(doc);
        go_to(&mut state, path);
        handle_key(&mut state, KeyCode::Char('t'));
        assert!(state.table.is_some());
        state
    }

    fn buffer_of(state: &AppState, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render_frame(f, state)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// Position of the first cell of `needle` on any row.
    fn find(buffer: &ratatui::buffer::Buffer, needle: &str) -> (u16, u16) {
        for y in 0..buffer.area.height {
            let row: Vec<String> = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect();
            let line = row.concat();
            if let Some(byte) = line.find(needle) {
                return (line[..byte].chars().count() as u16, y);
            }
        }
        panic!("{needle:?} not on screen:\n{}", grid(buffer));
    }

    #[test]
    fn a_narrow_terminal_marks_the_hidden_columns_in_the_title() {
        let state = open_table(TABLE_DOC, &["people"]);
        let text = drawn(&state, 30, 14);
        assert!(text.contains('›'), "{text}");
        assert!(!text.contains('‹'), "nothing is hidden on the left yet");
    }

    #[test]
    fn l_and_h_move_the_cell_cursor_and_clamp_and_0_and_dollar_jump_to_the_ends() {
        let mut state = open_table(TABLE_DOC, &["people"]);
        let col = |s: &AppState| s.table.as_ref().unwrap().col;
        handle_key(&mut state, KeyCode::Char('l'));
        handle_key(&mut state, KeyCode::Right);
        assert_eq!(col(&state), 2);
        handle_key(&mut state, KeyCode::Char('h'));
        assert_eq!(col(&state), 1);
        handle_key(&mut state, KeyCode::Char('$'));
        assert_eq!(col(&state), 3);
        handle_key(&mut state, KeyCode::Char('l'));
        assert_eq!(col(&state), 3, "cannot move past the last column");
        handle_key(&mut state, KeyCode::Char('0'));
        handle_key(&mut state, KeyCode::Left);
        assert_eq!(col(&state), 0, "cannot move before the first column");
    }

    #[test]
    fn every_column_can_be_reached_by_scrolling_sideways_in_a_narrow_terminal() {
        let mut state = open_table(TABLE_DOC, &["people"]);
        assert!(
            !drawn(&state, 30, 14).contains("age"),
            "off-screen at first"
        );
        handle_key(&mut state, KeyCode::Char('$'));
        let text = drawn(&state, 30, 14);
        assert!(text.contains("age"), "{text}");
        assert!(
            text.contains('‹'),
            "the title shows columns hidden on the left: {text}"
        );
        handle_key(&mut state, KeyCode::Char('0'));
        let text = drawn(&state, 30, 14);
        assert!(text.contains("id") && !text.contains('‹'), "{text}");
    }

    #[test]
    fn j_k_page_and_g_move_the_row_cursor_and_clamp() {
        let rows = (0..50)
            .map(|i| format!("{{\"i\": {i}}}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut state = open_table(&format!(r#"{{"rows": [{rows}]}}"#), &["rows"]);
        let row = |s: &AppState| s.table.as_ref().unwrap().row;
        handle_key(&mut state, KeyCode::Char('j'));
        assert_eq!(row(&state), 1);
        handle_key(&mut state, KeyCode::Char('k'));
        handle_key(&mut state, KeyCode::Char('k'));
        assert_eq!(row(&state), 0, "cannot go above the first row");
        handle_key(&mut state, KeyCode::Char('G'));
        assert_eq!(row(&state), 49);
        handle_key(&mut state, KeyCode::Char('j'));
        assert_eq!(row(&state), 49, "cannot go past the last row");
        assert!(drawn(&state, 80, 20).contains("49"));
        handle_key(&mut state, KeyCode::Char('g'));
        assert_eq!(row(&state), 0);
        handle_key(&mut state, KeyCode::PageDown);
        assert!(row(&state) > 1);
    }

    #[test]
    fn the_row_cursor_scrolls_the_window_so_its_row_is_always_visible() {
        let rows = (0..200)
            .map(|i| format!("{{\"i\": {i}}}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut state = open_table(&format!(r#"{{"rows": [{rows}]}}"#), &["rows"]);
        for _ in 0..120 {
            handle_key(&mut state, KeyCode::Char('j'));
        }
        let text = drawn(&state, 60, 16);
        assert!(text.contains("120"), "{text}");
    }

    #[test]
    fn cells_are_drawn_in_their_type_colours_when_colour_is_on() {
        let mut state = open_table(TABLE_DOC, &["people"]);
        state.use_color = true;
        let buf = drawn_buffer(&state, 100, 24);
        let (x, y) = find(&buf, "Alice");
        assert_eq!(
            buf[(x, y)].fg,
            state::ratatui_color(crate::color::Color::Str)
        );
        let (x, y) = find(&buf, "30");
        assert_eq!(
            buf[(x, y)].fg,
            state::ratatui_color(crate::color::Color::Number)
        );
        let (x, y) = find(&buf, "name");
        assert_eq!(
            buf[(x, y)].fg,
            state::ratatui_color(crate::color::Color::Key)
        );
        let (x, y) = find(&buf, "[\"a\"]");
        assert_eq!(
            buf[(x, y)].fg,
            state::ratatui_color(crate::color::Color::Structural)
        );
    }

    fn drawn_buffer(state: &AppState, w: u16, h: u16) -> ratatui::buffer::Buffer {
        buffer_of(state, w, h)
    }

    #[test]
    fn the_selected_cell_stands_out_from_its_row_and_other_cells() {
        let mut state = open_table(TABLE_DOC, &["people"]);
        state.use_color = true;
        handle_key(&mut state, KeyCode::Char('l')); // name column, row 0
        let buf = drawn_buffer(&state, 100, 24);
        let (x, y) = find(&buf, "Alice");
        let cell_bg = buf[(x, y)].bg;
        let (ix, _) = find(&buf, "\"Alice\"");
        let other_in_row = buf[(ix.saturating_sub(6), y)].bg; // the id column's cell
        let (tx, ty) = find(&buf, "30"); // another row entirely
        assert_ne!(
            cell_bg, other_in_row,
            "selected cell differs from its row tint"
        );
        assert_ne!(other_in_row, buf[(tx, ty)].bg, "the selected row is tinted");
    }

    #[test]
    fn without_colour_the_selected_cell_is_reversed_and_nothing_is_coloured() {
        let mut state = open_table(TABLE_DOC, &["people"]);
        state.use_color = false;
        let buf = drawn_buffer(&state, 100, 24);
        let (x, y) = find(&buf, "id");
        assert_eq!(buf[(x, y + 2)].fg, ratatui::style::Color::Reset);
        let (cx, cy) = find(&buf, "1  ");
        assert!(
            buf[(cx, cy)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        );
    }

    #[test]
    fn the_detail_pane_shows_the_whole_value_that_the_cell_truncates() {
        let long = format!("{}TAIL-MARKER", "abcdefghij".repeat(15));
        let doc = format!(r#"{{"rows": [{{"id": 1, "token": "{long}"}}]}}"#);
        let mut state = open_table(&doc, &["rows"]);
        handle_key(&mut state, KeyCode::Char('l')); // token
        let text = drawn(&state, 80, 24);
        assert!(
            text.contains("TAIL-MARKER"),
            "the detail pane has the end: {text}"
        );
        assert!(
            text.contains("token") && text.contains("string, 161 chars"),
            "{text}"
        );
        assert!(
            text.contains('…'),
            "the cell itself is still truncated: {text}"
        );
    }

    #[test]
    fn the_detail_pane_describes_nested_and_missing_cells() {
        let mut state = open_table(TABLE_DOC, &["people"]);
        handle_key(&mut state, KeyCode::Char('$')); // age: missing in row 0
        assert!(drawn(&state, 100, 24).contains("(missing)"));
        handle_key(&mut state, KeyCode::Char('0'));
        handle_key(&mut state, KeyCode::Char('l'));
        handle_key(&mut state, KeyCode::Char('l')); // tags: ["a"]
        let text = drawn(&state, 100, 24);
        assert!(text.contains("array, 1 items"), "{text}");
    }

    #[test]
    fn a_short_terminal_drops_the_detail_pane_but_still_draws_the_table() {
        let state = open_table(TABLE_DOC, &["people"]);
        let text = drawn(&state, 100, 9);
        assert!(text.contains("Alice"), "{text}");
        assert!(
            !text.contains("y copy cell"),
            "no room for the pane: {text}"
        );
    }

    #[test]
    fn y_copies_the_selected_cell() {
        let mut state = open_table(TABLE_DOC, &["people"]);
        handle_key(&mut state, KeyCode::Char('l')); // "Alice"
        handle_key(&mut state, KeyCode::Char('y'));
        assert_eq!(
            state.status_message.as_deref(),
            Some("copied cell (5 bytes)")
        );
        handle_key(&mut state, KeyCode::Char('$')); // age missing in row 0
        handle_key(&mut state, KeyCode::Char('y'));
        assert_eq!(
            state.status_message.as_deref(),
            Some("nothing to copy (missing cell)")
        );
        assert!(state.table.is_some(), "y does not close the table");
    }

    #[test]
    fn keys_inside_the_table_do_not_leak_to_the_tree() {
        let mut state = table_state(TABLE_DOC);
        go_to(&mut state, &["people"]);
        let cursor = state.cursor;
        handle_key(&mut state, KeyCode::Char('t'));
        for c in "sxcw/".chars() {
            handle_key(&mut state, KeyCode::Char(c));
        }
        assert!(state.table.is_some());
        assert!(!state.sort_keys && state.export.is_none() && !state.searching);
        assert_eq!(state.cursor, cursor);
    }

    #[test]
    fn t_works_on_an_array_summary_line_for_long_arrays() {
        let rows = (0..300)
            .map(|i| format!("{{\"i\": {i}}}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut state = table_state(&format!(r#"{{"rows": [{rows}]}}"#));
        let summary = state.lines.iter().position(|l| l.is_array_summary).unwrap();
        state.cursor = summary;
        handle_key(&mut state, KeyCode::Char('t'));
        assert_eq!(state.table.as_ref().unwrap().rows, 300);
    }

    fn watch_file(tag: &str, text: &str) -> std::path::PathBuf {
        let file = tmp_file(tag);
        std::fs::write(&file, text).unwrap();
        file
    }

    fn bump_mtime(file: &std::path::Path, secs: u64) {
        let f = std::fs::OpenOptions::new().write(true).open(file).unwrap();
        let later = std::fs::metadata(file).unwrap().modified().unwrap()
            + std::time::Duration::from_secs(secs);
        f.set_modified(later).unwrap();
    }

    #[test]
    fn the_watcher_is_quiet_until_the_modification_time_changes() {
        let file = watch_file("w1.json", "{}");
        let w = Watcher::new(file.clone());
        assert!(!w.changed());
        assert!(!w.changed(), "polling must not consume the change state");
        bump_mtime(&file, 5);
        assert!(w.changed());
        std::fs::remove_file(&file).ok();
    }

    #[test]
    fn a_rewrite_with_a_new_mtime_is_seen_again_by_a_fresh_watcher_only() {
        let file = watch_file("w2.json", "{}");
        let first = Watcher::new(file.clone());
        bump_mtime(&file, 5);
        assert!(first.changed());
        let second = Watcher::new(file.clone());
        assert!(
            !second.changed(),
            "a new run_loop starts from the current mtime"
        );
        std::fs::remove_file(&file).ok();
    }

    #[test]
    fn a_vanished_file_counts_as_changed_and_its_return_does_too() {
        let file = watch_file("w3.json", "{}");
        let w = Watcher::new(file.clone());
        std::fs::remove_file(&file).unwrap();
        assert!(w.changed(), "atomic-replace editors remove the file first");
        let gone = Watcher::new(file.clone());
        assert!(!gone.changed(), "still missing: nothing new to reload");
        std::fs::write(&file, "{}").unwrap();
        assert!(gone.changed(), "the file coming back reloads");
        std::fs::remove_file(&file).ok();
    }

    #[test]
    fn watching_a_file_that_never_existed_does_not_panic() {
        let w = Watcher::new(tmp_file("never-created"));
        assert!(!w.changed());
    }

    #[test]
    fn the_selected_column_expands_in_place_and_the_pane_is_still_there() {
        let long = "abcdefghij".repeat(5); // 50 chars
        let doc = format!(r#"{{"rows": [{{"id": 1, "token": "{long}", "other": "{long}"}}]}}"#);
        let mut state = open_table(&doc, &["rows"]);
        let before = drawn(&state, 140, 24);
        assert!(
            !before.contains(&long[..40]),
            "unselected columns stay capped: {before}"
        );
        handle_key(&mut state, KeyCode::Char('l')); // token
        let after = drawn(&state, 140, 24);
        let table_rows: String = after.lines().take(8).collect::<Vec<_>>().join("\n");
        assert!(
            table_rows.contains(&long[..40]),
            "selected column shows more: {after}"
        );
        assert!(
            after.contains("y copy cell"),
            "the full-value pane stays: {after}"
        );
        handle_key(&mut state, KeyCode::Char('l')); // other: token shrinks back
        let moved = drawn(&state, 140, 24);
        let rows_only: String = moved.lines().take(8).collect::<Vec<_>>().join("\n");
        assert_eq!(
            rows_only.matches(&long[..30]).count(),
            1,
            "only one column is expanded: {moved}"
        );
    }

    const SORT_TABLE_DOC: &str = r#"{"rows": [{"n": 10, "s": "b", "z": 1}, {"n": 2, "s": "c", "a": 5}, {"n": 33, "z": 3}, {"n": 2, "s": "a"}]}"#;

    fn cell_col(state: &mut AppState, name: &str) {
        let at = state
            .table
            .as_ref()
            .unwrap()
            .columns
            .iter()
            .position(|c| c == name)
            .unwrap();
        state.table.as_mut().unwrap().col = at;
    }

    fn shown_order(state: &AppState) -> Vec<usize> {
        let view = state.table.as_ref().unwrap();
        (0..view.rows).map(|p| table::item_index(view, p)).collect()
    }

    #[test]
    fn s_sorts_rows_by_the_selected_column_ascending_then_descending_then_off() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        assert_eq!(shown_order(&state), [0, 1, 2, 3]);
        handle_key(&mut state, KeyCode::Char('s'));
        assert_eq!(shown_order(&state), [1, 3, 0, 2], "2, 2, 10, 33");
        let text = drawn(&state, 100, 24);
        assert!(text.contains("↑n"), "title shows the sort: {text}");
        assert!(text.contains("n ▲"), "header shows the arrow: {text}");
        handle_key(&mut state, KeyCode::Char('s'));
        assert_eq!(shown_order(&state), [2, 0, 1, 3], "33, 10, 2, 2");
        let text = drawn(&state, 100, 24);
        assert!(text.contains("↓n") && text.contains("n ▼"), "{text}");
        handle_key(&mut state, KeyCode::Char('s'));
        assert_eq!(shown_order(&state), [0, 1, 2, 3], "third press restores");
        let text = drawn(&state, 100, 24);
        assert!(!text.contains('▲') && !text.contains('▼'));
    }

    #[test]
    fn sorted_rows_keep_their_original_row_numbers() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        handle_key(&mut state, KeyCode::Char('s'));
        let buf = buffer_of(&state, 100, 24);
        let (_, y2) = find(&buf, "33");
        let (_, y1) = find(&buf, " 10 ");
        assert!(y1 < y2, "10 is above 33 when ascending");
        let line = |y: u16| {
            (0..100)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        };
        assert!(line(y2).contains("2 │ 33"), "33 is element 2: {}", line(y2));
        assert!(line(y1).contains("0 │ 10"), "10 is element 0: {}", line(y1));
    }

    #[test]
    fn the_cursor_stays_on_the_same_element_when_sorting() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        handle_key(&mut state, KeyCode::Char('j')); // element 1 (n=2)
        handle_key(&mut state, KeyCode::Char('s'));
        assert_eq!(
            state.table.as_ref().unwrap().row,
            0,
            "element 1 sorts first"
        );
        handle_key(&mut state, KeyCode::Char('s'));
        assert_eq!(
            state.table.as_ref().unwrap().row,
            2,
            "descending: [2, 0, 1, 3]"
        );
        handle_key(&mut state, KeyCode::Char('s'));
        assert_eq!(state.table.as_ref().unwrap().row, 1);
    }

    #[test]
    fn sorting_another_column_starts_ascending_again() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        handle_key(&mut state, KeyCode::Char('s'));
        handle_key(&mut state, KeyCode::Char('s')); // n descending
        cell_col(&mut state, "s");
        handle_key(&mut state, KeyCode::Char('s'));
        let view = state.table.as_ref().unwrap();
        assert_eq!(view.sort, Some(("s".to_string(), false)));
        let text = drawn(&state, 100, 24);
        assert!(text.contains("↑s") && text.contains("s ▲"), "{text}");
        assert!(!text.contains("n ▼"));
    }

    #[test]
    fn rows_with_a_missing_value_sink_to_the_bottom_when_sorting() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        cell_col(&mut state, "s");
        handle_key(&mut state, KeyCode::Char('s'));
        let order: Vec<usize> = (0..4)
            .map(|p| table::item_index(state.table.as_ref().unwrap(), p))
            .collect();
        assert_eq!(order, [3, 0, 1, 2], "a, b, c then the row without s");
        handle_key(&mut state, KeyCode::Char('s'));
        let order: Vec<usize> = (0..4)
            .map(|p| table::item_index(state.table.as_ref().unwrap(), p))
            .collect();
        assert_eq!(order, [1, 0, 3, 2], "c, b, a, still missing last");
    }

    #[test]
    fn the_detail_pane_and_copy_follow_the_sorted_row() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        handle_key(&mut state, KeyCode::Char('s')); // top row is now element 1 (n=2)
        handle_key(&mut state, KeyCode::Char('G')); // bottom row: element 2 (n=33)
        let (column, _, text) = table::selected_detail(&state).unwrap();
        assert_eq!((column.as_str(), text.as_str()), ("n", "33"));
        handle_key(&mut state, KeyCode::Char('y'));
        assert_eq!(
            state.status_message.as_deref(),
            Some("copied cell (2 bytes)")
        );
    }

    #[test]
    fn capital_s_orders_columns_by_name_ascending_then_descending_then_off() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        let columns = |s: &AppState| s.table.as_ref().unwrap().columns.clone();
        assert_eq!(columns(&state), ["n", "s", "z", "a"]);
        handle_key(&mut state, KeyCode::Char('S'));
        assert_eq!(columns(&state), ["a", "n", "s", "z"]);
        assert!(drawn(&state, 100, 24).contains("cols↑"));
        handle_key(&mut state, KeyCode::Char('S'));
        assert_eq!(columns(&state), ["z", "s", "n", "a"]);
        assert!(drawn(&state, 100, 24).contains("cols↓"));
        handle_key(&mut state, KeyCode::Char('S'));
        assert_eq!(
            columns(&state),
            ["n", "s", "z", "a"],
            "third press restores the order"
        );
        let text = drawn(&state, 100, 24);
        assert!(!text.contains("cols↑") && !text.contains("cols↓"));
    }

    #[test]
    fn the_cursor_stays_on_the_same_column_when_columns_are_sorted() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        cell_col(&mut state, "z");
        handle_key(&mut state, KeyCode::Char('S'));
        let view = state.table.as_ref().unwrap();
        assert_eq!(view.columns[view.col], "z");
        handle_key(&mut state, KeyCode::Char('S'));
        let view = state.table.as_ref().unwrap();
        assert_eq!(view.columns[view.col], "z");
    }

    #[test]
    fn column_names_sort_case_insensitively() {
        let doc = r#"{"rows": [{"b": 1, "A": 2, "a": 3, "B": 4}]}"#;
        let mut state = open_table(doc, &["rows"]);
        handle_key(&mut state, KeyCode::Char('S'));
        assert_eq!(state.table.as_ref().unwrap().columns, ["A", "a", "B", "b"]);
    }

    #[test]
    fn row_sort_survives_a_column_sort_because_it_tracks_the_column_by_name() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        cell_col(&mut state, "s");
        handle_key(&mut state, KeyCode::Char('s'));
        handle_key(&mut state, KeyCode::Char('S'));
        let text = drawn(&state, 100, 24);
        assert!(text.contains("↑s") && text.contains("s ▲"), "{text}");
        let view = state.table.as_ref().unwrap();
        assert_eq!(view.columns[view.col], "s");
        assert_eq!(table::item_index(view, 0), 3);
    }

    #[test]
    fn closing_and_reopening_the_table_starts_unsorted() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        handle_key(&mut state, KeyCode::Char('s'));
        handle_key(&mut state, KeyCode::Char('S'));
        handle_key(&mut state, KeyCode::Esc);
        handle_key(&mut state, KeyCode::Char('t'));
        let view = state.table.as_ref().unwrap();
        assert!(view.sort.is_none() && view.col_sort.is_none());
        assert_eq!(view.columns, ["n", "s", "z", "a"]);
    }

    #[test]
    fn sort_keys_in_the_table_do_not_touch_the_trees_sort() {
        let mut state = open_table(SORT_TABLE_DOC, &["rows"]);
        handle_key(&mut state, KeyCode::Char('s'));
        handle_key(&mut state, KeyCode::Char('S'));
        assert!(
            !state.sort_keys,
            "the tree's key sort is a separate setting"
        );
    }

    #[test]
    fn the_xml_root_element_is_named_in_the_tree_title() {
        let (mut state, _node) =
            xml_export_fixture(r#"<o:orders xmlns:o="urn:o"><a><b>1</b></a></o:orders>"#);
        let title = |s: &AppState| drawn(s, 60, 10).lines().next().unwrap().to_string();
        assert!(title(&state).contains(" o:orders "), "{}", title(&state));
        state.cursor = 1;
        assert!(
            title(&state).contains(" o:orders › a "),
            "{}",
            title(&state)
        );
    }

    const ITEMS_XML: &str = r#"<o><items><item price="120.00"><title>b</title></item><item price="9.99"><title>c</title></item><item><title>a</title></item></items><note>x <b/> y <a/></note></o>"#;

    /// `keys` pressed with the cursor on `path`, rebuilding like the loop does.
    fn press_on(state: &mut AppState, path: &[&str], keys: &[KeyCode]) {
        let at = |l: &state::Line| l.path.iter().map(String::as_str).eq(path.iter().copied());
        state.cursor = state.lines.iter().position(at).unwrap();
        for key in keys {
            handle_key(state, *key);
            match state.source {
                state::Source::Json(n) => rebuild_json_lines(state, n),
                state::Source::Xml(n) => state::rebuild_xml_lines(state, n),
                state::Source::None => {}
            }
        }
    }

    fn child_order(state: &AppState, parent: &str) -> Vec<String> {
        state
            .lines
            .iter()
            .filter(|l| l.path.len() == 2 && l.path[0] == parent)
            .map(|l| l.path[1].clone())
            .collect()
    }

    const S: KeyCode = KeyCode::Char('S');

    #[test]
    fn capital_s_sorts_one_nodes_children_by_attribute_up_down_off() {
        let (mut state, _) = xml_export_fixture(ITEMS_XML);
        // choices for items: name, @price, title
        let by_price = [S, KeyCode::Right, KeyCode::Enter];
        press_on(&mut state, &["items"], &by_price);
        assert_eq!(
            child_order(&state, "items"),
            ["item[1]", "item[0]", "item[2]"]
        );
        assert!(drawn(&state, 60, 30).contains("items (3) ↑@price"));
        assert_eq!(state.lines[state.cursor].path, ["items"]);
        press_on(&mut state, &["items"], &[S, KeyCode::Enter]);
        assert_eq!(
            child_order(&state, "items"),
            ["item[0]", "item[1]", "item[2]"]
        );
        press_on(&mut state, &["items"], &[S, KeyCode::Enter]);
        assert_eq!(
            child_order(&state, "items"),
            ["item[0]", "item[1]", "item[2]"]
        );
        assert!(state.node_sort.map.is_empty());
    }

    #[test]
    fn a_leaf_opens_its_parents_sort_and_child_fields_are_choices() {
        let (mut state, _) = xml_export_fixture(ITEMS_XML);
        let by_title = [S, KeyCode::Left, KeyCode::Enter];
        press_on(&mut state, &["items", "item[0]", "title"], &[S]);
        assert!(state.node_sort.prompt.is_none() || state.node_sort.map.is_empty());
        handle_key(&mut state, KeyCode::Esc);
        press_on(&mut state, &["items"], &by_title);
        assert_eq!(
            child_order(&state, "items"),
            ["item[2]", "item[0]", "item[1]"]
        );
    }

    #[test]
    fn mixed_content_is_not_reordered() {
        let (mut state, _) = xml_export_fixture(ITEMS_XML);
        press_on(&mut state, &["note"], &[S]);
        assert!(state.node_sort.prompt.is_none());
        assert_eq!(
            state.status_message.as_deref(),
            Some("sort: mixed text keeps document order")
        );
    }

    #[test]
    fn up_in_the_prompt_sorts_the_parent_including_the_root() {
        let (mut state, _) = xml_export_fixture("<r><b><x/><y/></b><a/></r>");
        press_on(&mut state, &["b"], &[S, KeyCode::Up, KeyCode::Enter]);
        assert_eq!(state.lines[0].path, ["a"]);
    }

    #[test]
    fn json_arrays_sort_by_field_before_the_preview_limit() {
        let items: Vec<String> = (0..250).map(|i| format!(r#"{{"n":{i}}}"#)).collect();
        let mut state = table_state(&format!(r#"{{"a":[{}]}}"#, items.join(",")));
        press_on(&mut state, &["a"], &[S, KeyCode::Enter]);
        press_on(&mut state, &["a"], &[S, KeyCode::Enter]);
        assert_eq!(
            child_order(&state, "a")[0],
            "[249]",
            "descending over all 250"
        );
    }

    #[test]
    fn node_and_key_sorts_survive_a_reload() {
        let mut state = table_state(r#"{"b":1,"a":[2,1]}"#);
        press_on(&mut state, &["a"], &[KeyCode::Char('s'), S, KeyCode::Enter]);
        let before: Vec<_> = state.lines.iter().map(|l| l.path.clone()).collect();
        let saved = save_ui(&state);
        let mut fresh = table_state(r#"{"b":1,"a":[2,1]}"#);
        finish_restore(&mut fresh, saved);
        let after: Vec<_> = fresh.lines.iter().map(|l| l.path.clone()).collect();
        assert_eq!(before, after);
        assert_eq!(after[1], ["a", "[1]"]);
    }

    #[test]
    fn an_element_with_only_attributes_can_be_folded() {
        let (mut state, _) = xml_export_fixture(r#"<r><a k="1">t</a></r>"#);
        assert!(drawn(&state, 40, 8).contains("▾ a: t"));
        press_on(&mut state, &["a"], &[KeyCode::Char(' ')]);
        assert!(drawn(&state, 40, 8).contains("▸ a: t"));
        assert_eq!(state.lines.len(), 1);
    }

    #[test]
    fn s_ignores_letter_case() {
        let mut state = table_state(r#"{"b":1,"C":2,"a":3}"#);
        press_on(&mut state, &["b"], &[KeyCode::Char('s')]);
        assert_eq!(keys_in_order(&state), ["a", "b", "C"]);
    }

    #[test]
    fn the_export_extension_converts_between_xml_and_json() {
        let written = |mut state: AppState, path: &[&str], ext: &str| {
            let file = tmp_file(&format!("conv.{ext}"));
            press_on(&mut state, path, &[KeyCode::Char('w')]);
            for _ in 0..60 {
                handle_key(&mut state, KeyCode::Backspace);
            }
            for c in file.to_str().unwrap().chars() {
                handle_key(&mut state, KeyCode::Char(c));
            }
            handle_key(&mut state, KeyCode::Enter);
            let out = std::fs::read_to_string(&file).unwrap();
            std::fs::remove_file(file).ok();
            out
        };
        let (state, _) = xml_export_fixture(r#"<r><a k="1"><b>x</b></a></r>"#);
        let json = written(state, &["a"], "json");
        assert!(json.contains("\"@k\": \"1\""), "{json}");
        let state = table_state(r#"{"a":{"b":[1,2]}}"#);
        assert_eq!(
            written(state, &["a"], "xml"),
            "<root>\n  <b>1</b>\n  <b>2</b>\n</root>\n"
        );
    }

    #[test]
    fn the_help_overlay_scrolls_when_it_does_not_fit() {
        let mut state = table_state("{}");
        handle_key(&mut state, KeyCode::Char('?'));
        let first = drawn(&state, 60, 12);
        assert!(
            first.contains("Keybindings") && first.contains("scroll"),
            "{first}"
        );
        for _ in 0..100 {
            handle_key(&mut state, KeyCode::Char('j'));
        }
        let last = drawn(&state, 60, 12);
        assert!(
            last.contains("quit") && !last.contains("Keybindings"),
            "{last}"
        );
        handle_key(&mut state, KeyCode::Esc);
        assert_eq!(state.help_scroll.get(), 0);
    }
}
