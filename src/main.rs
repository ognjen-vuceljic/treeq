// Tree nodes and keys are millions of small allocations; mimalloc cuts parse/
// render time ~25% and peak memory ~1/3 on a 21 MB file (issue #147).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod clipboard;
mod color;
mod convert;
mod csv;
mod detect;
mod diff;
mod error_context;
mod json_tree;
mod jsonc;
mod ndjson;
mod paths;
mod render;
mod schema;
mod stats;
mod toml_tree;

mod top;
mod tui;
mod xml_tree;

use clap::Parser;
use detect::{Format, detect_format};
use error_context::{json_error_context, xml_error_context};
use json_tree::{JsonNode, find_json_path};
use ndjson::parse_ndjson;
use paths::{json_paths, xml_paths};
use render::{render_json, render_json_to, render_xml, render_xml_to};
use schema::{json_schema, xml_schema};
use stats::{JsonStats, XmlStats, json_stats, xml_stats};
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::{fs, io, process};
use xml_tree::{
    MAX_XML_ATTRIBUTES_PER_ELEMENT, MAX_XML_DEPTH, XmlNode, find_xml_path_or_attr,
    xml_attribute_count_exceeds, xml_nesting_exceeds,
};

#[derive(clap::ValueEnum, Clone, Copy)]
enum FormatArg {
    Json,
    Xml,
    Yaml,
    Toml,
    Jsonc,
    Csv,
}

#[derive(clap::ValueEnum, Clone, Copy, PartialEq)]
enum ToArg {
    Json,
    Xml,
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum ThemeArg {
    Dark,
    Light,
}

#[derive(Parser)]
#[command(name = "treeq", version)]
struct Args {
    file: Option<PathBuf>,
    #[arg(long)]
    path: Option<String>,
    #[arg(long)]
    depth: Option<usize>,
    #[arg(long)]
    array_limit: Option<usize>,
    #[arg(long)]
    r#static: bool,
    #[arg(long, value_enum)]
    format: Option<FormatArg>,
    // Mutually exclusive: each of these picks a different one-shot output
    // mode, and `run_json_tree`/`run_xml_tree` only ever check them in one
    // fixed order, so combining them used to silently pick whichever came
    // first in that order instead of erroring (issue #129).
    #[arg(long, conflicts_with_all = ["paths", "schema", "agent", "top"])]
    stats: bool,
    #[arg(long, conflicts_with_all = ["schema", "agent", "top"])]
    paths: bool,
    #[arg(long, conflicts_with_all = ["schema", "top"])]
    agent: bool,
    /// List the N largest nodes by serialized bytes (`--json` for machine output).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..), conflicts_with = "schema")]
    top: Option<u64>,

    /// With --paths: keep only paths matching this regex (exit 1 when none do).
    #[arg(long, value_name = "REGEX", requires = "paths", value_parser = parse_grep)]
    grep: Option<regex::Regex>,

    /// Structural diff against FILE: `+` added, `-` removed, `~` changed.
    /// Exit 0 identical, 1 different, 2 error. Not available for XML.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["stats", "paths", "schema", "agent", "pick"])]
    diff: Option<PathBuf>,
    /// Reload automatically when FILE changes (interactive TUI only).
    #[arg(long, conflicts_with_all = ["static", "stats", "paths", "schema", "agent", "top", "diff", "pick"])]
    watch: bool,
    #[arg(long)]
    ndjson: bool,
    /// Machine-readable output for --stats, --paths, --schema and --agent.
    #[arg(long)]
    json: bool,
    #[arg(long)]
    schema: bool,
    /// Convert to JSON or XML on stdout (XML attributes are `@name`, text `#text`).
    #[arg(long, value_enum, conflicts_with_all = ["stats", "paths", "schema", "agent", "top", "diff", "pick", "watch"])]
    to: Option<ToArg>,
    /// Interactive picker: Enter prints the selected path (a jq filter for
    /// JSON, the dotted path otherwise) to stdout and exits, instead of
    /// leaving the TUI a dead end. Renders over /dev/tty so stdout stays
    /// clean for piping/command substitution.
    #[arg(long)]
    pick: bool,
    /// Don't capture the mouse (keeps native text selection in the terminal).
    #[arg(long)]
    no_mouse: bool,
    /// Colour palette: `dark` or `light` (default: guessed from COLORFGBG, else dark).
    #[arg(long, value_enum)]
    theme: Option<ThemeArg>,
    /// Print a completion script for the given shell to stdout and exit.
    #[arg(long, value_enum)]
    generate: Option<clap_complete::Shell>,
}

const AGENT_DEFAULT_DEPTH: usize = 3;

fn read_input(file: &Option<PathBuf>) -> io::Result<String> {
    let buf = match file {
        Some(path) => fs::read_to_string(path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?,
        None => {
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            buf
        }
    };
    // A leading UTF-8 BOM isn't whitespace, so it would otherwise defeat
    // format detection and every parser (issue #121).
    Ok(match buf.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => buf,
    })
}

/// Buffered, so large `--paths` output isn't one `write(2)` per line
/// (issue #128). A closed pipe (`treeq --paths f | head`) exits quietly.
fn print_lines(lines: Vec<String>) {
    use std::io::Write;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let res = lines
        .iter()
        .try_for_each(|l| writeln!(out, "{l}"))
        .and_then(|()| out.flush());
    if let Err(e) = res
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

/// `print!` panics on a closed pipe (`treeq --static f | head`); this exits
/// quietly like `print_lines`.
fn print_text(text: &str) {
    use std::io::Write;
    let mut out = io::stdout().lock();
    if let Err(e) = out.write_all(text.as_bytes()).and_then(|()| out.flush())
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

const PROGRESS_MIN_BYTES: usize = 5 * 1024 * 1024;

/// "parsing 44 MB…" for big inputs, so the blank wait before the TUI opens
/// doesn't look like a hang (issue #149).
fn progress_message(len: usize) -> Option<String> {
    (len >= PROGRESS_MIN_BYTES).then(|| format!("parsing {} MB…", len / (1024 * 1024)))
}

fn show_progress(input_len: usize, args: &Args) {
    let tui_mode = !args.r#static
        && !(args.stats
            || args.paths
            || args.schema
            || args.agent
            || args.top.is_some()
            || args.diff.is_some())
        && (args.pick || io::stdout().is_terminal());
    if tui_mode
        && io::stderr().is_terminal()
        && let Some(msg) = progress_message(input_len)
    {
        eprint!("{msg}");
    }
}

/// Wipes the message `show_progress` wrote, before the alternate screen opens.
fn clear_progress(input_len: usize) {
    if progress_message(input_len).is_some() && io::stderr().is_terminal() {
        eprint!("\r\x1b[K");
    }
}

/// Runs a renderer straight into buffered stdout. The first write error
/// (a closed pipe, normally) stops further output and exits quietly, like
/// `print_text`.
fn stream_text(render: impl FnOnce(&mut dyn FnMut(&str))) {
    use std::io::Write;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut failed: Option<io::Error> = None;
    render(&mut |chunk: &str| {
        if failed.is_none()
            && let Err(e) = out.write_all(chunk.as_bytes())
        {
            failed = Some(e);
        }
    });
    let res = match failed {
        Some(e) => Err(e),
        None => out.flush(),
    };
    if let Err(e) = res
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn use_color() -> bool {
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn json_stat_pairs(s: &JsonStats, input_len: usize) -> Vec<(&'static str, usize)> {
    let mut pairs = vec![
        ("file_bytes", input_len),
        ("max_depth", s.max_depth),
        ("objects", s.objects),
        ("arrays", s.arrays),
        ("scalars", s.scalars),
    ];
    // Only when present, so existing output is unchanged for clean documents.
    let dups = json_tree::duplicate_keys();
    if dups > 0 {
        pairs.push(("duplicate_keys", dups));
    }
    pairs
}

fn duplicate_keys_notice() -> Option<String> {
    let n = json_tree::duplicate_keys();
    (n > 0).then(|| format!("{n} duplicate key(s): last value wins"))
}

fn xml_stat_pairs(s: &XmlStats, input_len: usize) -> Vec<(&'static str, usize)> {
    vec![
        ("file_bytes", input_len),
        ("max_depth", s.max_depth),
        ("elements", s.elements),
        ("attributes", s.attributes),
        ("text_nodes", s.text_nodes),
    ]
}

fn stats_json(pairs: &[(&'static str, usize)]) -> serde_json::Value {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), (*v).into()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn print_stats(pairs: &[(&'static str, usize)], json: bool) {
    if json {
        print_text(&format!("{}\n", stats_json(pairs)));
    } else {
        for (k, v) in pairs {
            print_text(&format!("{k}: {v}\n"));
        }
    }
}

fn print_schema(text: String, json: bool) {
    if json {
        print_text(&format!("{}\n", serde_json::json!({ "schema": text })));
    } else {
        print_text(&text);
    }
}

fn print_agent(pairs: &[(&'static str, usize)], tree: String, json: bool) {
    if json {
        print_text(&format!(
            "{}
",
            serde_json::json!({ "stats": stats_json(pairs), "tree": tree })
        ));
    } else {
        print_stats(pairs, false);
        print_text("\n");
        print_text(&tree);
    }
}

fn agent_color(args: &Args) -> color::ColorMode {
    if args.json {
        color::ColorMode::Off
    } else {
        color::ColorMode::detect(use_color())
    }
}

fn print_top(entries: &[top::Entry], json: bool) {
    if json {
        let rows: Vec<_> = entries
            .iter()
            .map(|e| serde_json::json!({ "path": e.path, "bytes": e.bytes }))
            .collect();
        print_text(&format!("{}\n", serde_json::Value::from(rows)));
    } else {
        print_lines(
            entries
                .iter()
                .map(|e| format!("{}\t{}", e.bytes, e.path))
                .collect(),
        );
    }
}

fn parse_grep(pattern: &str) -> Result<regex::Regex, String> {
    regex::Regex::new(pattern).map_err(|e| e.to_string())
}

/// `--grep` filters the listing; like grep(1), no match exits 1 (after
/// printing the empty result, `[]` for `--json`).
fn emit_paths(lines: Vec<String>, args: &Args) {
    let lines: Vec<String> = match &args.grep {
        Some(re) => lines.into_iter().filter(|l| re.is_match(l)).collect(),
        None => lines,
    };
    let no_match = args.grep.is_some() && lines.is_empty();
    print_paths(lines, args.json);
    if no_match {
        process::exit(1);
    }
}

fn print_paths(lines: Vec<String>, json: bool) {
    if json {
        print_text(&format!("{}\n", serde_json::json!(lines)));
    } else {
        print_lines(lines);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Dialect {
    Json,
    Ndjson,
    Jsonc,
}

fn parse_json_tree(input: &str, dialect: Dialect) -> Result<JsonNode, String> {
    json_tree::reset_duplicate_keys();
    match dialect {
        Dialect::Ndjson => {
            let value = parse_ndjson(input).map_err(|e| format!("error: invalid NDJSON: {e}"))?;
            Ok(JsonNode::from_value(&value))
        }
        Dialect::Json => {
            serde_json::from_str::<JsonNode>(input).map_err(|e| json_error_context(input, &e))
        }
        // Blanking keeps byte positions, so errors still point into `input`.
        Dialect::Jsonc => serde_json::from_str::<JsonNode>(&jsonc::strip(input))
            .map_err(|e| json_error_context(input, &e)),
    }
}

type Reload<'a, T> = Option<&'a dyn Fn() -> Result<T, String>>;

fn read_for_reload(args: &Args) -> Result<String, String> {
    read_input(&args.file).map_err(|e| e.to_string())
}

fn die(msg: String) -> ! {
    eprintln!("{msg}");
    process::exit(1);
}

fn run_json(input: String, args: &Args, dialect: Dialect) {
    let tree = parse_json_tree(&input, dialect).unwrap_or_else(|e| die(e));
    let input_len = input.len();
    drop(input); // the tree is all that's needed from here (issue #133)
    let reload = || parse_json_tree(&read_for_reload(args)?, dialect);
    run_json_tree(
        &tree,
        input_len,
        args,
        args.file.is_some().then_some(&reload),
    );
}

/// Multi-document YAML (`---` separated) becomes an array of documents, like
/// NDJSON. Detected by matching serde_yaml's error text (its structural
/// `Deserializer::count()` hangs on some malformed input in 0.9), then split
/// on `---` lines. `multi_document_yaml_becomes_an_array_of_documents` guards
/// against a wording change breaking the detection.
fn parse_yaml_documents(input: &str) -> Result<serde_yaml::Value, String> {
    let single = serde_yaml::from_str::<serde_yaml::Value>(input);
    let err = match single {
        Ok(v) => return Ok(v),
        Err(e) => e.to_string(),
    };
    if !err.contains("more than one document") {
        return Err(err);
    }
    let mut docs = Vec::new();
    let mut chunk = String::new();
    for line in input.lines().chain(std::iter::once("---")) {
        if line == "---" || line.starts_with("--- ") {
            if !chunk.trim().is_empty() {
                docs.push(serde_yaml::from_str(&chunk).map_err(|e| e.to_string())?);
            }
            chunk.clear();
            if let Some(rest) = line.strip_prefix("--- ") {
                chunk.push_str(rest);
                chunk.push('\n');
            }
        } else {
            chunk.push_str(line);
            chunk.push('\n');
        }
    }
    Ok(serde_yaml::Value::Sequence(docs))
}

fn parse_yaml_tree(input: &str) -> Result<JsonNode, String> {
    let value = parse_yaml_documents(input).map_err(|e| format!("error: invalid YAML: {e}"))?;
    Ok(JsonNode::from_yaml_value(&value))
}

fn run_yaml(input: String, args: &Args) {
    let tree = parse_yaml_tree(&input).unwrap_or_else(|e| die(e));
    let input_len = input.len();
    drop(input);
    let reload = || parse_yaml_tree(&read_for_reload(args)?);
    run_json_tree(
        &tree,
        input_len,
        args,
        args.file.is_some().then_some(&reload),
    );
}

fn run_toml(input: String, args: &Args) {
    let tree = toml_tree::parse_toml_tree(&input).unwrap_or_else(|e| die(e));
    let input_len = input.len();
    drop(input);
    let reload = || toml_tree::parse_toml_tree(&read_for_reload(args)?);
    run_json_tree(
        &tree,
        input_len,
        args,
        args.file.is_some().then_some(&reload),
    );
}

/// `--watch` only applies to a real file: stdin has nothing to re-read.
fn is_csv(args: &Args) -> bool {
    let ext = args.file.as_deref().and_then(|f| f.extension());
    matches!(args.format, Some(FormatArg::Csv))
        || ext.is_some_and(|e| e.eq_ignore_ascii_case("csv") || e.eq_ignore_ascii_case("tsv"))
}

fn watch_path(args: &Args) -> Option<PathBuf> {
    args.file.clone().filter(|_| args.watch)
}

fn format_of(arg: FormatArg) -> Format {
    match arg {
        FormatArg::Json => Format::Json,
        FormatArg::Xml => Format::Xml,
        FormatArg::Yaml => Format::Yaml,
        FormatArg::Toml => Format::Toml,
        FormatArg::Jsonc => Format::Jsonc,
        FormatArg::Csv => Format::Csv,
    }
}

fn diff_tree(input: &str, file: Option<&std::path::Path>, args: &Args) -> Result<JsonNode, String> {
    let format = if args.ndjson {
        Some(Format::Ndjson)
    } else {
        args.format
            .map(format_of)
            .or_else(|| detect_format(input, file))
    };
    let tree = match format.ok_or("error: empty input")? {
        Format::Json => parse_json_tree(input, Dialect::Json)?,
        Format::Jsonc => parse_json_tree(input, Dialect::Jsonc)?,
        Format::Ndjson => parse_json_tree(input, Dialect::Ndjson)?,
        Format::Toml => toml_tree::parse_toml_tree(input)?,
        Format::Yaml => parse_yaml_tree(input)?,
        Format::Csv => csv::parse_csv_tree(input)?,
        Format::Xml => return Err("error: --diff does not support XML".to_string()),
    };
    match &args.path {
        Some(p) => find_json_path(&tree, p)
            .cloned()
            .map_err(|e| format!("error: {}", e.message())),
        None => Ok(tree),
    }
}

/// Exit codes follow diff(1): 0 identical, 1 different; 2 means it could not
/// compare (unreadable or invalid input).
fn run_diff(input: &str, other: &std::path::Path, args: &Args) -> ! {
    let load = || -> Result<(JsonNode, JsonNode), String> {
        let a = diff_tree(input, args.file.as_deref(), args)?;
        let text = read_input(&Some(other.to_path_buf())).map_err(|e| format!("error: {e}"))?;
        Ok((a, diff_tree(&text, Some(other), args)?))
    };
    let (a, b) = load().unwrap_or_else(|e| {
        eprintln!("{e}");
        process::exit(2);
    });
    let changes = diff::diff(&a, &b);
    if args.json {
        let rows: Vec<_> = changes.iter().map(diff::to_json).collect();
        print_text(&format!("{}\n", serde_json::Value::from(rows)));
    } else {
        print_lines(changes.iter().map(diff::text_line).collect());
    }
    process::exit(i32::from(!changes.is_empty()));
}

fn run_csv(input: String, args: &Args) {
    let tree = csv::parse_csv_tree(&input).unwrap_or_else(|e| die(e));
    let input_len = input.len();
    drop(input);
    let reload = || csv::parse_csv_tree(&read_for_reload(args)?);
    run_json_tree(
        &tree,
        input_len,
        args,
        args.file.is_some().then_some(&reload),
    );
}

fn converted(input: &str, to: ToArg, format: Format, args: &Args) -> Result<String, String> {
    if matches!(format, Format::Xml) {
        let root = parse_xml_tree(input)?;
        let node = match &args.path {
            Some(p) => {
                find_xml_path_or_attr(&root, p).map_err(|e| format!("error: {}", e.message()))?
            }
            None => std::borrow::Cow::Borrowed(&root),
        };
        return Ok(match to {
            ToArg::Xml => xml_tree::to_xml_string(&node),
            ToArg::Json => pretty_json(&convert::xml_to_json(&node)),
        });
    }
    let tree = diff_tree(input, args.file.as_deref(), args)?;
    Ok(match to {
        ToArg::Json => pretty_json(&tree),
        ToArg::Xml => xml_tree::to_xml_string(&convert::json_to_xml(&tree)),
    })
}

fn pretty_json(node: &JsonNode) -> String {
    let compact = json_tree::to_compact_json(node);
    serde_json::from_str::<serde_json::Value>(&compact)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or(compact)
}

fn convert_to(input: &str, to: ToArg, format: Format, args: &Args) {
    let text = converted(input, to, format, args).unwrap_or_else(|e| die(e));
    print_text(&format!("{text}\n"));
}

fn run_json_tree(tree: &JsonNode, input_len: usize, args: &Args, reload: Reload<'_, JsonNode>) {
    let target = match &args.path {
        Some(p) => match find_json_path(tree, p) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("error: {}", e.message());
                process::exit(1);
            }
        },
        None => tree,
    };
    if args.agent {
        let s = json_stats(target);
        let depth = args.depth.or(Some(AGENT_DEFAULT_DEPTH));
        let tree = render_json(target, "root", depth, args.array_limit, agent_color(args));
        print_agent(&json_stat_pairs(&s, input_len), tree, args.json);
        return;
    }
    if let Some(n) = args.top {
        print_top(&top::json_top(target, n as usize), args.json);
        return;
    }
    if args.paths {
        emit_paths(json_paths(target), args);
        return;
    }
    if args.stats {
        let s = json_stats(target);
        print_stats(&json_stat_pairs(&s, input_len), args.json);
        return;
    }
    if args.schema {
        print_schema(json_schema(target), args.json);
        return;
    }
    if !args.r#static && (args.pick || io::stdout().is_terminal()) {
        // Renders over /dev/tty in pick mode, so stdout's own terminal-ness
        // doesn't gate whether color looks right there.
        let use_color = if args.pick {
            std::env::var_os("NO_COLOR").is_none()
        } else {
            use_color()
        };
        clear_progress(input_len);
        let mut owned: Option<JsonNode> = None;
        let mut saved = None;
        let mut first = true;
        loop {
            let cur = owned.as_ref().unwrap_or(tree);
            let opts = tui::TuiOpts {
                use_color,
                pick: args.pick,
                mouse: !args.no_mouse,
                reload_ok: reload.is_some() && !args.pick,
                start_path: args.path.clone().filter(|_| first),
                saved: saved.take(),
                notice: duplicate_keys_notice(),
                watch: watch_path(args),
                table_first: is_csv(args),
            };
            first = false;
            match tui::run_json_tui(cur, opts) {
                Ok(tui::TuiExit::Done(Some(picked))) => println!("{picked}"),
                Ok(tui::TuiExit::Done(None)) => {}
                Ok(tui::TuiExit::Reload(mut ui)) => {
                    let result = reload.map_or(Err("no file to reload".to_string()), |r| r());
                    ui.message = Some(match result {
                        Ok(t)
                            if args
                                .path
                                .as_ref()
                                .is_none_or(|p| find_json_path(&t, p).is_ok()) =>
                        {
                            owned = Some(t);
                            "reloaded".to_string()
                        }
                        Ok(_) => "reload kept the old view: --path no longer exists".to_string(),
                        Err(e) => format!("reload failed: {}", e.lines().next().unwrap_or("")),
                    });
                    saved = Some(*ui);
                    continue;
                }
                Err(e) => die(format!("error: {e}")),
            }
            break;
        }
    } else {
        stream_text(|sink| {
            render_json_to(
                target,
                "root",
                args.depth,
                args.array_limit,
                color::ColorMode::detect(use_color()),
                sink,
            )
        });
    }
}

fn parse_xml_tree(input: &str) -> Result<XmlNode, String> {
    if xml_nesting_exceeds(input, MAX_XML_DEPTH) {
        return Err(format!(
            "error: XML nesting exceeds max depth ({MAX_XML_DEPTH})"
        ));
    }
    if xml_attribute_count_exceeds(input, MAX_XML_ATTRIBUTES_PER_ELEMENT) {
        return Err(format!(
            "error: an XML element exceeds the max attribute count ({MAX_XML_ATTRIBUTES_PER_ELEMENT})"
        ));
    }
    let doc = roxmltree::Document::parse(input).map_err(|e| xml_error_context(input, &e))?;
    XmlNode::from_document(&doc).map_err(|e| format!("error: {e}"))
}

fn run_xml(input: String, args: &Args) {
    let tree = parse_xml_tree(&input).unwrap_or_else(|e| die(e));
    let input_len = input.len();
    drop(input);
    let reload = || parse_xml_tree(&read_for_reload(args)?);
    let reload: Reload<'_, XmlNode> = args.file.is_some().then_some(&reload);
    let target = match &args.path {
        Some(p) => match find_xml_path_or_attr(&tree, p) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("error: {}", e.message());
                process::exit(1);
            }
        },
        None => std::borrow::Cow::Borrowed(&tree),
    };
    let target: &XmlNode = &target;
    if args.agent {
        let s = xml_stats(target);
        let depth = args.depth.or(Some(AGENT_DEFAULT_DEPTH));
        let tree = render_xml(target, depth, agent_color(args));
        print_agent(&xml_stat_pairs(&s, input_len), tree, args.json);
        return;
    }
    if let Some(n) = args.top {
        print_top(&top::xml_top(target, n as usize), args.json);
        return;
    }
    if args.paths {
        emit_paths(xml_paths(target), args);
        return;
    }
    if args.stats {
        let s = xml_stats(target);
        print_stats(&xml_stat_pairs(&s, input_len), args.json);
        return;
    }
    if args.schema {
        print_schema(xml_schema(target), args.json);
        return;
    }
    if !args.r#static && (args.pick || io::stdout().is_terminal()) {
        let use_color = if args.pick {
            std::env::var_os("NO_COLOR").is_none()
        } else {
            use_color()
        };
        clear_progress(input_len);
        let mut owned: Option<XmlNode> = None;
        let mut saved = None;
        let mut first = true;
        loop {
            let cur = owned.as_ref().unwrap_or(&tree);
            let opts = tui::TuiOpts {
                use_color,
                pick: args.pick,
                mouse: !args.no_mouse,
                reload_ok: reload.is_some() && !args.pick,
                start_path: args.path.clone().filter(|_| first),
                saved: saved.take(),
                notice: None,
                watch: watch_path(args),
                table_first: is_csv(args),
            };
            first = false;
            match tui::run_xml_tui(cur, opts) {
                Ok(tui::TuiExit::Done(Some(picked))) => println!("{picked}"),
                Ok(tui::TuiExit::Done(None)) => {}
                Ok(tui::TuiExit::Reload(mut ui)) => {
                    let result = reload.map_or(Err("no file to reload".to_string()), |r| r());
                    ui.message = Some(match result {
                        Ok(t)
                            if args
                                .path
                                .as_ref()
                                .is_none_or(|p| find_xml_path_or_attr(&t, p).is_ok()) =>
                        {
                            owned = Some(t);
                            "reloaded".to_string()
                        }
                        Ok(_) => "reload kept the old view: --path no longer exists".to_string(),
                        Err(e) => format!("reload failed: {}", e.lines().next().unwrap_or("")),
                    });
                    saved = Some(*ui);
                    continue;
                }
                Err(e) => die(format!("error: {e}")),
            }
            break;
        }
    } else {
        stream_text(|sink| {
            render_xml_to(
                target,
                args.depth,
                color::ColorMode::detect(use_color()),
                sink,
            )
        });
    }
}

fn main() {
    let args = Args::parse();
    if let Some(shell) = args.generate {
        let mut cmd = <Args as clap::CommandFactory>::command();
        let name = cmd.get_name().to_string();
        clap_complete::generate(shell, &mut cmd, name, &mut io::stdout());
        return;
    }
    color::set_theme(color::resolve_theme(
        args.theme.map(|t| match t {
            ThemeArg::Dark => color::Theme::Dark,
            ThemeArg::Light => color::Theme::Light,
        }),
        std::env::var("COLORFGBG").ok().as_deref(),
    ));
    if args.ndjson && matches!(args.format, Some(FormatArg::Xml)) {
        eprintln!("error: --ndjson is not supported with --format xml");
        process::exit(1);
    }
    if args.json
        && !(args.stats
            || args.paths
            || args.schema
            || args.agent
            || args.top.is_some()
            || args.diff.is_some())
    {
        eprintln!(
            "error: --json needs one of --stats, --paths, --schema, --agent, --top or --diff"
        );
        process::exit(1);
    }
    if args.pick && args.r#static {
        eprintln!("error: --pick is not supported with --static");
        process::exit(1);
    }
    if args.watch && args.file.is_none() {
        eprintln!("error: --watch needs a file (stdin cannot be re-read)");
        process::exit(1);
    }
    if args.watch && !io::stdout().is_terminal() {
        eprintln!("error: --watch needs an interactive terminal");
        process::exit(1);
    }
    let input = read_input(&args.file).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        process::exit(1);
    });
    show_progress(input.len(), &args);
    if let Some(other) = &args.diff {
        run_diff(&input, other, &args);
    }
    if args.ndjson {
        run_json(input, &args, Dialect::Ndjson);
        return;
    }
    let format = args
        .format
        .map(format_of)
        .or_else(|| detect_format(&input, args.file.as_deref()))
        .unwrap_or_else(|| {
            eprintln!("error: empty input");
            process::exit(1);
        });
    if args.array_limit.is_some() && matches!(format, Format::Xml) {
        eprintln!("error: --array-limit is not supported for XML input");
        process::exit(1);
    }
    if let Some(to) = args.to {
        convert_to(&input, to, format, &args);
        return;
    }
    match format {
        Format::Csv => run_csv(input, &args),
        Format::Json => run_json(input, &args, Dialect::Json),
        Format::Jsonc => run_json(input, &args, Dialect::Jsonc),
        Format::Xml => run_xml(input, &args),
        Format::Yaml => run_yaml(input, &args),
        Format::Toml => run_toml(input, &args),
        Format::Ndjson => run_json(input, &args, Dialect::Ndjson),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_message_only_for_large_inputs() {
        assert_eq!(progress_message(1024), None);
        assert_eq!(
            progress_message(44 * 1024 * 1024 + 5).as_deref(),
            Some("parsing 44 MB…")
        );
    }
}
