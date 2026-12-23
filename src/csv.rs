//! CSV/TSV input (RFC 4180 quoting). The document is `{"rows": [...]}`, one
//! object per record keyed by the header, so the table view opens on `rows`.

use crate::convert::typed;
use crate::json_tree::JsonNode;

/// The delimiter the header line uses most outside quotes.
fn delimiter(input: &str) -> char {
    let mut quoted = false;
    let mut counts = [(',', 0), (';', 0), ('\t', 0)];
    for c in input.chars() {
        if c == '\n' && !quoted {
            break;
        }
        quoted ^= c == '"';
        if let Some(entry) = counts.iter_mut().find(|e| e.0 == c && !quoted) {
            entry.1 += 1;
        }
    }
    // `rev` makes the comma win a tie.
    counts.iter().rev().max_by_key(|e| e.1).map_or(',', |e| e.0)
}

fn records(input: &str, delimiter: char) -> Result<Vec<Vec<String>>, String> {
    let mut all = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => field.push(chars.next().unwrap_or('"')),
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            c if quoted => field.push(c),
            c if c == delimiter => record.push(std::mem::take(&mut field)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                record.push(std::mem::take(&mut field));
                all.push(std::mem::take(&mut record));
            }
            c => field.push(c),
        }
    }
    if quoted {
        return Err(format!(
            "error: invalid CSV: unterminated quote in record {}",
            all.len() + 1
        ));
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        all.push(record);
    }
    all.retain(|r| r.len() > 1 || !r[0].is_empty());
    Ok(all)
}

/// Unique column names: blanks and repeats get a number.
fn columns(header: &[String], width: usize) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    (0..width)
        .map(|i| {
            let base = match header.get(i).map(|h| h.trim()) {
                Some(h) if !h.is_empty() => h.to_string(),
                _ => format!("column{}", i + 1),
            };
            let mut name = base.clone();
            let mut n = 2;
            while !seen.insert(name.clone()) {
                name = format!("{base}_{n}");
                n += 1;
            }
            name
        })
        .collect()
}

pub fn parse_csv_tree(input: &str) -> Result<JsonNode, String> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let records = records(input, delimiter(input))?;
    let Some((header, body)) = records.split_first() else {
        return Err("error: empty input".to_string());
    };
    let width = records.iter().map(Vec::len).max().unwrap_or(0);
    let names = columns(header, width);
    let rows = body
        .iter()
        .map(|r| {
            let cell = |(name, v): (&String, &String)| (name.clone(), JsonNode::Scalar(typed(v)));
            JsonNode::Object(names.iter().zip(r).map(cell).collect())
        })
        .collect();
    Ok(JsonNode::Object(vec![(
        "rows".to_string(),
        JsonNode::Array(rows),
    )]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_tree::to_compact_json;

    fn parsed(input: &str) -> String {
        to_compact_json(&parse_csv_tree(input).unwrap())
    }

    #[test]
    fn quotes_delimiters_newlines_and_types() {
        let out = parsed("\u{feff}id,name,code\r\n1,\"a, \"\"b\"\"\nc\",007\r\n\r\n");
        assert_eq!(
            out,
            r#"{"rows":[{"id":1,"name":"a, \"b\"\nc","code":"007"}]}"#
        );
    }

    #[test]
    fn semicolons_and_tabs_are_detected() {
        assert_eq!(parsed("a;b\n1;2\n"), r#"{"rows":[{"a":1,"b":2}]}"#);
        assert_eq!(parsed("a\tb\n1\t2"), r#"{"rows":[{"a":1,"b":2}]}"#);
    }

    #[test]
    fn ragged_rows_and_repeated_or_blank_headers() {
        let out = parsed("a,a,\n1\n1,2,3,4\n");
        assert_eq!(
            out,
            r#"{"rows":[{"a":1},{"a":1,"a_2":2,"column3":3,"column4":4}]}"#
        );
    }

    #[test]
    fn an_unterminated_quote_is_an_error_and_so_is_nothing() {
        assert!(parse_csv_tree("a\n\"x").unwrap_err().contains("record 2"));
        assert!(parse_csv_tree("\n").is_err());
    }
}
