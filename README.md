# treeq

[![CI](https://github.com/ognjen-vuceljic/treeq/actions/workflows/ci.yml/badge.svg)](https://github.com/ognjen-vuceljic/treeq/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**A keyboard-driven tree view for JSON and XML, in your terminal.** Built
for humans who are tired of squinting at minified blobs, and for coding
agents that need to explore a large document without dumping the whole
thing into a tool result.

![treeq interactive TUI demo: navigating a service config, showing typed empty containers ([]/{}) and the soft cursor tint, tagging a node, the rounded-border inspect popup showing its type and path, the fzf-style search popup jumping to a match, incremental / search, then collapsing the whole tree](assets/demo.gif)

## Contents

- [Why treeq](#why-treeq)
- [Install](#install)
- [Usage](#usage)
- [Features](#features)
- [TUI keybindings](#tui-keybindings)
- [tmux integration](#tmux-integration)
- [Roadmap](#roadmap)
- [Contributing](#contributing)
- [License](#license)

## Why treeq

Minified, deeply-nested API responses and config files are hard to read in
a plain terminal. `treeq` parses JSON or XML and gives you a real,
navigable tree — either a static, scriptable render, or a fast interactive
TUI — instead of a wall of brackets.

`jq` is the tool for *transforming and extracting* JSON; `treeq` solves the
step before that: "what does this even look like?" — seeing the shape of
an unfamiliar payload before you write the `jq` filter that extracts what
you need. Think of it as `jq`'s companion, not its replacement, in the
niche also occupied by tools like `jless` or `otree` — but covering JSON
*and* XML in one tool, with CLI flags (`--path`, `--depth`, `--stats`,
`--agent`) built so a coding agent can explore a large document in bounded
slices instead of dumping the whole thing into a tool result.

## Install

**Homebrew:**

```sh
brew tap ognjen-vuceljic/treeq
brew install treeq
```

**From source** (requires a recent stable Rust toolchain, edition 2024):

```sh
git clone https://github.com/ognjen-vuceljic/treeq.git
cd treeq
cargo build --release
./target/release/treeq --help
```

## Usage

```sh
treeq file.json                       # interactive TUI in a terminal
cat file.json | treeq --static        # plain tree, for piping/scripting
treeq file.json --path user.address   # only that subtree (in the TUI: opens with the cursor there)
treeq file.json --depth 2             # truncate deep nesting
treeq file.json --stats               # size/shape summary, no full dump
treeq file.json --paths --grep '^user\.'  # only paths matching a regex (exit 1 if none)

treeq a.json --diff b.json            # structural diff (+ added, - removed, ~ changed); exit 1 if different
treeq file.json --stats --json        # machine-readable (also --paths/--schema/--agent)
treeq config.yaml                     # YAML, TOML and NDJSON are auto-detected

treeq tsconfig.jsonc                  # JSON with comments / trailing commas

treeq file.json --top 10              # the 10 largest nodes by bytes ("where is the bulk?")
treeq file.json --stats --json        # machine-readable (also --paths/--schema/--agent/--top)
treeq config.yaml                     # YAML and NDJSON are auto-detected
treeq file.json --watch              # reload automatically when the file changes (TUI)
treeq file.json --no-mouse            # leave mouse to the terminal (wheel/click are on by default)
treeq file.json --theme light         # palette for light terminals (auto via COLORFGBG)
treeq file.json --agent               # stats + shallow tree, in one call
treeq file.xml                        # XML works the same way
treeq --pick file.json                # Enter prints the selected path, then exits
treeq --generate zsh > ~/.zfunc/_treeq  # shell completions (zsh/bash/fish)
```

```sh
$ treeq --static sample.json
root
├── user
│   ├── name: "Alice"
│   ├── roles
│   │   ├── [0]: "admin"
│   │   └── [1]: "editor"
│   └── address
│       ├── city: "London"
│       └── zip: "E1 6AN"
└── active: true
```

In a real terminal, output is colorized by type (keys, strings, numbers,
`true`/`false`, null each a distinct color; URLs underlined and ISO dates
highlighted; `:` separators and `[N]` array indices dimmed so keys and values
stand out), and dropping `--static` opens the
interactive TUI instead.

### XML in action

XML works the same way as JSON, all through the same keybindings:

![treeq XML demo: navigating a catalog of books, inspecting a price field's type and path, fuzzy-searching for "price" and cycling through matches with Tab, tagging a node, then collapsing and expanding the whole tree](assets/xml-demo.gif)

### What's new in v0.4.0

Vim-style navigation (`h`/`j`/`k`/`l`, `gg`/`G`), a `--pick` mode for
scripting and [tmux integration](#tmux-integration), depth-tinted guide
lines, precise search-match highlighting, and a truecolor palette:

![treeq v0.4.0 demo: navigating a nested deployment config with j/k and gg/G, expanding and collapsing with l/h, fuzzy-searching for "cpu" with the matched characters underlined, collapsing and expanding the whole tree to show depth-tinted guide lines in truecolor, then tagging a node](assets/v0.4-demo.gif)

## Features

- **JSON and XML**, auto-detected, plus YAML, TOML (`.toml`, or sniffed), JSONC (comments and trailing commas, `.jsonc` or sniffed), NDJSON and CSV/TSV (`.csv`/`.tsv` or `--format csv`; opens as a table, document is `{"rows": [...]}`).
- **Convert** with `--to json` or `--to xml` (also with `--path`): XML attributes are `@name`, text `#text`, repeated elements arrays. Comments and mixed-text order are not carried; XML values stay strings.

- **Search** — incremental fuzzy search (`/`, e.g. "nme" finds "name") for
  quick jumps, plus an fzf-style popup (`F`) listing *every* match across
  the whole document — including collapsed subtrees and truncated arrays —
  matching on key, value, or a fragment spanning both.
- **Fast navigation** — count-prefixed jumps (`g20↓`), collapse/expand one
  node, an ancestor chain, or everything at once.
- **8-color node tagging** (`1`-`8`) for marking spots mid-investigation,
  clearable in bulk (`x`).
- **Copy what you're looking at** — yank the current path (`y`, via OSC 52)
  or a ready-to-run jq filter (`Y`).
- **Inspect mode** (`i`) — a node's type, size, full path, and tag.
- **Pick mode** (`--pick`) — Enter prints the selected path (a jq filter for
  JSON, the dotted path otherwise) to stdout and exits, instead of leaving
  the TUI a dead end. The natural hook for
  [tmux integration](#tmux-integration) and scripting:
  `selected="$(treeq --pick file.json)"`.
- **Agent-friendly flags** — `--path`, `--depth`, `--stats`, `--paths`,
  `--top`, `--schema`, and `--agent` (bundles stats + a shallow tree in one
  non-interactive call) for exploring a document in bounded slices instead
  of dumping it whole. `--paths` pairs naturally with
  [`fzf`](https://github.com/junegunn/fzf):
  ```sh
  treeq --path "$(treeq --paths file.json | fzf)" file.json
  ```
- **Type-aware colors**, auto-disabled when output isn't a terminal or
  `NO_COLOR` is set — and type stays recoverable from plain text alone
  (strings quoted, numbers/booleans/null bare), for piped output,
  colorblind users, and agents reading color-stripped text.
- **Shell completions** — `treeq --generate zsh|bash|fish` prints a
  completion script to stdout.

## TUI keybindings

| Key | Action |
|---|---|
| `↑` / `↓` | Move cursor |
| `j` / `k` | Move cursor (vim alias) |
| `g` | Count-prefixed jump: type digits, then `↑`/`↓` to move that many lines |
| `gg` / `G` | Jump to the first / last line (`g5g` or `g5G` jumps to an absolute line) |
| `Tab` / `Space` | Collapse/expand current node (`▾` marks an open node, `▸` a closed one) |
| `h` / `l` | Collapse current node (or jump to its parent if already collapsed) / expand current node (vim alias) |
| `Backspace` | Collapse nearest parent, move cursor there |
| `Shift+C` | Collapse every ancestor up to the root |
| `c` | Collapse all |
| `e` | Expand all |
| `S` | Sort only the children of the node under the cursor (a leaf uses its parent): `←`/`→` pick name, value, `@attribute` or child field, `↑` moves to the parent, `Enter` cycles ascending, descending, off. Numbers sort as numbers, missing values last. View only, XML and JSON; the node shows e.g. `↑@price`, and sorts survive reload. Mixed XML text is not reordered |
| `s` | Toggle alphabetical order for object keys, or XML attributes and elements by name (view only; arrays and mixed-content elements keep their order; the cursor stays on its node) |
| `V` | Enter visual-line select mode: `j`/`k` extend the selection; `l`/`h`/`c`/`e` apply to every selected line, `Y` copies one jq filter for all of them (siblings of one array become `.a[0,2]`, anything else `.a, .b.c`), then return to normal mode; `Esc`/`V` cancels |
| `H` / `M` / `L` | Jump to the top / middle / bottom of the visible viewport |
| `PgUp` / `PgDn` | Move the cursor by one viewport height |
| `Ctrl+d` / `Ctrl+u` | Move the cursor by half a viewport height |
| `z1-9` | Expand to depth N: show N levels, collapse everything deeper (`z2` = top level and its children) |
| `/` | Incremental fuzzy search |
| `n` / `N` | Repeat the last search forward / backward |
| `F` | Open an fzf-style popup listing every match across the whole document (`Tab`/`Shift+Tab` cycles, `Enter` jumps, `Esc` closes) |
| `i` | Inspect the current node: type, size, full path, tag, and its full value (wrapped; `j`/`k` scroll long ones) |
| `1-8` | Tag/untag current node with a highlight color |
| `x` | Clear every active tag at once |
| `y` | Yank current node's dotted path to clipboard (OSC 52) |
| `v` | Yank the node's value (compact JSON, or the element's XML, indented, with inline spacing, comments and CDATA kept; max 100 KB) |
| `&` | Filter: show only lines matching the query (and their ancestors); `Enter` keeps it, `Esc` clears |
| mouse | Wheel scrolls, click selects, click the selected row to toggle (`--no-mouse` disables) |
| `r` | Reload the file from disk, keeping folds, tags and cursor (file input only; errors keep the old view) |
| `:` | Jump to a typed path (`user.tags.0`, `book.@id`); `Enter` jumps, `Esc` cancels |
| `[` / `]` | Jump history: back / forward through where search, `:`, `F`, `gg`/`G` and `g<n>` jumps came from (`Ctrl+o` is also back; `Ctrl+i` can't be told apart from `Tab` in a terminal) |
| `t` | Table view of the array under the cursor (every element must be an object): one row per element, columns in order of first appearance, values coloured by type, nested values as compact JSON, missing keys blank. A cell cursor moves with `h`/`j`/`k`/`l` or the arrows (`0`/`$`: first/last column, `g`/`G`/`PgUp`/`PgDn`: rows) and the columns scroll sideways to follow it; the selected column widens (up to 60 characters) to show more of its value; the pane below shows the selected cell's full value (nothing is cut off there). `s` sorts the rows by the selected column (ascending, descending, off; numbers numerically, jq type order, missing values last, ties keep their order; the index column keeps the original row numbers) and `S` orders the columns by name (ascending, descending, off); `y` copies the cell; `Esc` or `t` closes; for XML, the rows are the most repeated child elements of the node (attributes as `@name`, numbers sorted as numbers); CSV opens here directly |
| `w` | Write the node under the cursor to a file: prompts for a name (default `<node>.json`/`.xml`), Enter writes, an existing file needs a second Enter. Pretty JSON for JSON/YAML/TOML/NDJSON/JSONC/CSV input, the element's XML for XML; a name ending `.xml` or `.json` converts to that format; no size cap |
| `Y` | Yank current node as a jq filter, e.g. `.user.tags[0]` (JSON/YAML only) |
| `?` | Toggle the in-app keybinding help overlay |
| `q` / `Esc` | Quit |

The status bar shows a `?: help` hint whenever it isn't displaying a
search prompt or a status message, so you don't need to remember this
table while using the TUI.

## tmux integration

`--pick` makes treeq a natural fit as a tmux popup: pop it up over the
current pane, pick a path, and hand it straight back to whatever you were
doing — no separate window, no copy-pasting from a scrollback.

Add a binding like this to `~/.tmux.conf` (prefix `T` opens the popup on
the file `treeq.json` in the current directory; adjust the path/binding to
taste):

```tmux
bind-key T display-popup -E -w 80% -h 80% \
  "treeq --pick treeq.json > /tmp/treeq-picked || true"
```

`display-popup -E` runs the command in a real pty over the current pane
and closes the popup when it exits, so treeq's own `/dev/tty` rendering
(see [Pick mode](#features)) works exactly as it would in a normal
terminal — the popup's foreground process just happens to be `treeq`
instead of your shell.

Since `display-popup` doesn't hand a command's stdout back to the
invoking pane directly, redirect `--pick`'s output to a file (or a tmux
buffer) and consume it from a second binding once the popup closes:

```tmux
# Send the last picked path to the active pane as if it were typed.
bind-key P run-shell 'tmux send-keys -t "#{pane_id}" "$(cat /tmp/treeq-picked 2>/dev/null)"'

# Or load it straight into the tmux paste buffer instead.
bind-key T display-popup -E -w 80% -h 80% \
  "treeq --pick treeq.json | tmux load-buffer - || true"
```

The second popup binding above pipes `--pick`'s stdout directly into
`tmux load-buffer -`, which works because the pipe (not the popup's tty)
is what treeq's `/dev/tty`-based rendering leaves untouched — paste it
back into any pane with tmux's normal paste-buffer binding (`prefix ]`).

## Roadmap

Open design/feature ideas are tracked as
[GitHub issues](https://github.com/ognjen-vuceljic/treeq/issues) — covering
TUI ergonomics, agent-friendliness, and format support. Contributions and
issue discussion welcome.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for code style and conventions.
`cargo fmt` and `cargo clippy --all-targets -- -D warnings` must be clean,
and `cargo test` must pass — CI enforces both on every PR.

## License

[MIT](LICENSE)
