//! Terminal markdown colouring for streamed assistant text.
//!
//! `cavesson chat` and `cavesson run` receive assistant text as raw markdown
//! deltas. This module keeps every original markdown character (no markers are
//! stripped, replaced or re-aligned) and only adds ANSI colours so headings,
//! tables, code, bold/italic, quotes and bullets are easier to read.
//!
//! Output is line-buffered: table blocks wait until the block ends so the
//! header/separator rows can be identified. When colours are disabled
//! (`NO_COLOR`, non-TTY, `--json`) output is passed through unchanged.

use unicode_width::UnicodeWidthStr;

const RESET: &str = "\x1b[0m";

/// 256-colour palette (close to the TUI/GUI theme, works on modern terminals).
const C_ACCENT: &str = "38;5;214";
const C_CODE: &str = "38;5;150";
const C_BOLD_ACCENT: &str = "1;38;5;214";
const C_BOLD_CYAN: &str = "1;38;5;117";
const C_MARKER: &str = "38;5;245";
const C_DIM: &str = "2";
const C_LINK: &str = "4;38;5;117";
const C_OK: &str = "38;5;77";

fn paint(codes: &str, text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let codes = codes.trim_matches(';');
    if codes.is_empty() {
        text.to_string()
    } else {
        format!("\x1b[{}m{}{}", codes, text, RESET)
    }
}

fn join_codes(base: &str, extra: &str) -> String {
    match (base.is_empty(), extra.is_empty()) {
        (true, true) => String::new(),
        (true, false) => extra.to_string(),
        (false, true) => base.to_string(),
        (false, false) => format!("{};{}", base.trim_matches(';'), extra),
    }
}

/// Visible width of a string, ignoring ANSI SGR escapes.
pub fn visible_width(s: &str) -> usize {
    UnicodeWidthStr::width(strip_ansi(s).as_str())
}

/// Colour inline markdown while preserving every marker character:
/// `` `code` ``, `**bold**`, `*italic*`, `__bold__`, `_italic_`, `~~strike~~`,
/// `[label](url)`. `base` is a style kept on plain text (e.g. `1` inside a
/// heading, `2` inside a quote).
pub fn inline(text: &str, base: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut plain = String::new();
    let mut i = 0;

    let marker = |base: &str| join_codes(base, C_MARKER);

    let flush = |out: &mut String, plain: &mut String| {
        if !plain.is_empty() {
            out.push_str(&paint(base, plain));
            plain.clear();
        }
    };

    while i < chars.len() {
        let c = chars[i];
        // `code`
        if c == '`' {
            if let Some(end) = find_run(&chars, i + 1, '`', 1) {
                flush(&mut out, &mut plain);
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str(&paint(&marker(base), "`"));
                out.push_str(&paint(&join_codes(base, C_CODE), &inner));
                out.push_str(&paint(&marker(base), "`"));
                i = end + 1;
                continue;
            }
        }
        // **bold**
        if c == '*' && chars.get(i + 1) == Some(&'*') {
            if let Some(end) = find_run(&chars, i + 2, '*', 2) {
                flush(&mut out, &mut plain);
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str(&paint(&marker(base), "**"));
                out.push_str(&inline(&inner, &join_codes(base, "1")));
                out.push_str(&paint(&marker(base), "**"));
                i = end + 2;
                continue;
            }
        }
        // __bold__
        if c == '_' && chars.get(i + 1) == Some(&'_') && underscore_open_ok(&chars, i) {
            if let Some(end) = find_underscore_run(&chars, i + 2, 2) {
                flush(&mut out, &mut plain);
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str(&paint(&marker(base), "__"));
                out.push_str(&inline(&inner, &join_codes(base, "1")));
                out.push_str(&paint(&marker(base), "__"));
                i = end + 2;
                continue;
            }
        }
        // _italic_
        if c == '_' && chars.get(i + 1) != Some(&'_') && underscore_open_ok(&chars, i) {
            if let Some(end) = find_underscore_italic(&chars, i + 1) {
                flush(&mut out, &mut plain);
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str(&paint(&marker(base), "_"));
                out.push_str(&inline(&inner, &join_codes(base, "3")));
                out.push_str(&paint(&marker(base), "_"));
                i = end + 1;
                continue;
            }
        }
        // ~~strike~~
        if c == '~' && chars.get(i + 1) == Some(&'~') {
            if let Some(end) = find_run(&chars, i + 2, '~', 2) {
                flush(&mut out, &mut plain);
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str(&paint(&marker(base), "~~"));
                out.push_str(&inline(&inner, &join_codes(base, "9")));
                out.push_str(&paint(&marker(base), "~~"));
                i = end + 2;
                continue;
            }
        }
        // *italic*
        if c == '*' && chars.get(i + 1) != Some(&'*') {
            if let Some(end) = find_single_star(&chars, i + 1) {
                flush(&mut out, &mut plain);
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str(&paint(&marker(base), "*"));
                out.push_str(&inline(&inner, &join_codes(base, "3")));
                out.push_str(&paint(&marker(base), "*"));
                i = end + 1;
                continue;
            }
        }
        // [label](url)
        if c == '[' {
            if let Some((label, url, next)) = parse_link(&chars, i) {
                flush(&mut out, &mut plain);
                out.push_str(&paint(&marker(base), "["));
                out.push_str(&paint(&join_codes(base, C_LINK), &label));
                out.push_str(&paint(&marker(base), "]("));
                out.push_str(&paint(&join_codes(base, C_DIM), &url));
                out.push_str(&paint(&marker(base), ")"));
                i = next;
                continue;
            }
        }
        // escaped punctuation
        if c == '\\' && i + 1 < chars.len() && "`*_~[]()\\".contains(chars[i + 1]) {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        plain.push(c);
        i += 1;
    }
    flush(&mut out, &mut plain);
    out
}

fn find_run(chars: &[char], from: usize, needle: char, run: usize) -> Option<usize> {
    let mut i = from;
    while i + run <= chars.len() {
        if chars[i] == needle && chars[i..i + run].iter().all(|&c| c == needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_single_star(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == '*' {
            if chars.get(i + 1) == Some(&'*') {
                if let Some(end) = find_run(chars, i + 2, '*', 2) {
                    i = end + 2;
                    continue;
                }
                return None;
            }
            if i > from && !chars[i - 1].is_whitespace() {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn underscore_open_ok(chars: &[char], i: usize) -> bool {
    let prev_ok = i == 0 || !chars[i - 1].is_alphanumeric();
    let next = chars.get(i + 1).copied();
    let next_ok = matches!(next, Some(c) if !c.is_whitespace() && c != '_');
    prev_ok && (next_ok || chars.get(i + 1) == Some(&'_'))
}

fn find_underscore_run(chars: &[char], from: usize, run: usize) -> Option<usize> {
    let mut i = from;
    while i + run <= chars.len() {
        if chars[i..i + run].iter().all(|&c| c == '_') {
            let after = chars.get(i + run).copied();
            let boundary = !matches!(after, Some(c) if c.is_alphanumeric());
            if boundary && i > from && !chars[i - 1].is_whitespace() {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_underscore_italic(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == '_' {
            if chars.get(i + 1) == Some(&'_') {
                i += 2;
                continue;
            }
            let prev = chars[i - 1];
            let after = chars.get(i + 1).copied();
            let boundary = !matches!(after, Some(c) if c.is_alphanumeric());
            if !prev.is_whitespace() && boundary && i > from {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn parse_link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    let mut i = start + 1;
    let mut label = String::new();
    while i < chars.len() && chars[i] != ']' {
        label.push(chars[i]);
        i += 1;
    }
    if i >= chars.len() || chars.get(i + 1) != Some(&'(') {
        return None;
    }
    i += 2;
    let mut url = String::new();
    while i < chars.len() && chars[i] != ')' {
        url.push(chars[i]);
        i += 1;
    }
    if i >= chars.len() {
        return None;
    }
    Some((label, url, i + 1))
}

fn is_table_row(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.matches('|').count() >= 2
}

fn table_cells(line: &str) -> Vec<&str> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    t.split('|').map(str::trim).collect()
}

fn is_separator_row(cells: &[&str]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim();
            !c.is_empty()
                && c.contains('-')
                && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
        })
}

fn is_rule(line: &str) -> bool {
    let t = line.trim();
    if t.len() < 3 {
        return false;
    }
    let mut seen = None;
    for c in t.chars() {
        if c == ' ' {
            continue;
        }
        if !matches!(c, '-' | '*' | '_') {
            return false;
        }
        match seen {
            None => seen = Some(c),
            Some(s) if s == c => {}
            _ => return false,
        }
    }
    seen.is_some()
}

/// Returns `(indent, hashes, rest)` when the line is an ATX heading.
fn heading_parts(line: &str) -> Option<(&str, &str, &str)> {
    let trimmed = line.trim_start();
    let indent = &line[..line.len() - trimmed.len()];
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.is_empty() || rest.starts_with(' ') {
        Some((indent, &trimmed[..hashes], rest))
    } else {
        None
    }
}

fn list_parts(line: &str) -> Option<(&str, &str, &str)> {
    let trimmed = line.trim_start();
    let indent = &line[..line.len() - trimmed.len()];
    for marker in ["-", "*", "+"] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            if rest.starts_with(' ') {
                return Some((indent, marker, rest));
            }
        }
    }
    let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=4).contains(&digits) {
        let marker_end = digits + 1;
        if let Some(marker) = trimmed.get(..marker_end) {
            if (marker.ends_with('.') || marker.ends_with(')'))
                && trimmed[marker_end..].starts_with(' ')
            {
                return Some((indent, marker, &trimmed[marker_end..]));
            }
        }
    }
    None
}

/// Streaming markdown colouriser. Feed deltas via [`MdStream::push`] and call
/// [`MdStream::finish`] when the assistant message ends (after each LLM turn).
pub struct MdStream {
    color: bool,
    line: String,
    table: Vec<String>,
    code_lang: Option<String>,
    touched: bool,
}

impl MdStream {
    pub fn new(color: bool) -> Self {
        Self {
            color,
            line: String::new(),
            table: Vec::new(),
            code_lang: None,
            touched: false,
        }
    }

    /// Feed a raw delta, returning the text that is ready to print now.
    pub fn push(&mut self, delta: &str) -> String {
        if !self.color {
            return delta.to_string();
        }
        if !delta.is_empty() {
            self.touched = true;
        }
        self.line.push_str(delta);
        let mut out = String::new();
        while let Some(idx) = self.line.find('\n') {
            let raw: String = self.line.drain(..=idx).collect();
            let line = raw.trim_end_matches('\n').trim_end_matches('\r');
            self.process_line(line, &mut out);
        }
        out
    }

    /// Flush buffered lines/table/code fence at the end of a message.
    pub fn finish(&mut self) -> String {
        if !self.color {
            return String::new();
        }
        if !self.touched {
            return "\n".to_string();
        }
        self.touched = false;
        let mut out = String::new();
        let had_pending = !self.line.is_empty();
        if had_pending {
            let line = std::mem::take(&mut self.line);
            let line = line.trim_end_matches('\r');
            self.process_line(line, &mut out);
        }
        let mut flushed_block = false;
        if !self.table.is_empty() {
            self.flush_table(&mut out);
            flushed_block = true;
        }
        self.code_lang = None;
        if had_pending && !flushed_block && out.ends_with('\n') {
            out.pop();
        }
        out
    }

    fn process_line(&mut self, line: &str, out: &mut String) {
        // Inside a fenced code block: only a closing fence ends it.
        if self.code_lang.is_some() {
            let t = line.trim_start();
            if t.starts_with("```") || t.starts_with("~~~") {
                self.code_lang = None;
                out.push_str(&paint(C_MARKER, line));
                out.push('\n');
            } else {
                out.push_str(&paint(C_CODE, line));
                out.push('\n');
            }
            return;
        }

        if is_table_row(line) {
            self.table.push(line.to_string());
            return;
        }
        if !self.table.is_empty() {
            self.flush_table(out);
        }

        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            let lang = t.trim_start_matches('`').trim_start_matches('~').trim();
            out.push_str(&paint(C_MARKER, line));
            out.push('\n');
            self.code_lang = Some(lang.to_string());
            return;
        }

        if let Some((indent, hashes, rest)) = heading_parts(line) {
            let style = if hashes.len() <= 2 {
                C_BOLD_ACCENT
            } else {
                C_BOLD_CYAN
            };
            out.push_str(indent);
            out.push_str(&paint(C_ACCENT, hashes));
            let spaces = rest.len() - rest.trim_start().len();
            out.push_str(&paint(style, &rest[..spaces]));
            out.push_str(&inline(rest.trim_start(), style));
            out.push('\n');
            return;
        }

        if is_rule(line) {
            out.push_str(&paint(C_MARKER, line));
            out.push('\n');
            return;
        }

        // blockquote: colour leading `>` markers, keep every character
        if t.starts_with('>') {
            let indent_len = line.len() - t.len();
            let mut idx = indent_len;
            let bytes = line.as_bytes();
            while idx < line.len() {
                let quote_marker =
                    bytes[idx] == b'>' || (bytes[idx] == b' ' && line[..idx].ends_with('>'));
                if quote_marker {
                    idx += 1;
                } else {
                    break;
                }
            }
            let markers = &line[..idx];
            let rest = &line[idx..];
            out.push_str(&paint(C_DIM, markers));
            out.push_str(&inline(rest, C_DIM));
            out.push('\n');
            return;
        }

        if let Some((indent, marker, rest)) = list_parts(line) {
            out.push_str(indent);
            // task-list checkboxes get a colour too, markers stay intact
            if rest.starts_with(" [x] ") || rest.starts_with(" [X] ") {
                out.push_str(&paint(C_ACCENT, marker));
                out.push_str(&paint(C_OK, " [x]"));
                out.push_str(&inline(&rest[4..], ""));
            } else if rest.starts_with(" [ ] ") {
                out.push_str(&paint(C_ACCENT, marker));
                out.push_str(&paint(C_MARKER, " [ ]"));
                out.push_str(&inline(&rest[4..], ""));
            } else {
                out.push_str(&paint(C_ACCENT, marker));
                out.push_str(&inline(rest, ""));
            }
            out.push('\n');
            return;
        }

        // paragraph / blank line
        if line.trim().is_empty() {
            out.push('\n');
        } else {
            out.push_str(&inline(line, ""));
            out.push('\n');
        }
    }

    fn flush_table(&mut self, out: &mut String) {
        let rows: Vec<String> = std::mem::take(&mut self.table);
        let parsed: Vec<Vec<&str>> = rows.iter().map(|l| table_cells(l)).collect();
        let sep_index = parsed.iter().position(|r| is_separator_row(r));
        for (ri, row) in rows.iter().enumerate() {
            if Some(ri) == sep_index || is_separator_row(&parsed[ri]) {
                out.push_str(&paint(C_MARKER, row));
                out.push('\n');
                continue;
            }
            let header = ri == 0 && sep_index.is_some();
            let base = if header { C_BOLD_ACCENT } else { "" };
            // Split/join on `|` preserves the original spacing and pipes.
            let styled: Vec<String> = row
                .split('|')
                .map(|segment| inline(segment, base))
                .collect();
            let pipe = paint(C_MARKER, "|");
            out.push_str(&styled.join(&pipe));
            out.push('\n');
        }
    }
}

/// Strip ANSI SGR escapes (helper for tests and width-sensitive callers).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Render a complete markdown string (used by tests and one-shot rendering).
pub fn render(text: &str, color: bool) -> String {
    let mut s = MdStream::new(color);
    let mut out = s.push(text);
    out.push_str(&s.finish());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_when_color_disabled() {
        let src = "# Title\n**bold** `code`\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        assert_eq!(render(src, false), src);
    }

    #[test]
    fn inline_keeps_markers_and_colours() {
        let src = "some `code` and **bold** and *italic*";
        let s = inline(src, "");
        assert_eq!(strip_ansi(&s), src);
        assert!(s.contains("\x1b[38;5;150mcode"));
        assert!(s.contains("\x1b[1mbold"));
        assert!(s.contains("\x1b[3mitalic"));
        assert!(s.contains("\x1b[38;5;245m**"));
    }

    #[test]
    fn unpaired_markers_stay_literal() {
        assert_eq!(strip_ansi(&inline("2 * 3 = 6", "")), "2 * 3 = 6");
        assert_eq!(strip_ansi(&inline("a ` b", "")), "a ` b");
        // identifiers with underscores are not italicised
        let ident = "see harness_v2 and foo_bar";
        assert_eq!(strip_ansi(&inline(ident, "")), ident);
        assert_eq!(
            strip_ansi(&inline("__bold__ and _it_", "")),
            "__bold__ and _it_"
        );
    }

    #[test]
    fn heading_symbols_are_preserved() {
        let src = "# Summary\n\n- one\n- `two`\n1. first\n";
        let out = render(src, true);
        assert_eq!(strip_ansi(&out), src);
        assert!(out.contains("\x1b[1;38;5;214mSummary"));
    }

    #[test]
    fn table_keeps_pipes_and_spacing() {
        let src = "| Suite | Result |\n|---|---:|\n| unittests `src/lib.rs` | 70 passed |\n| total | 120 passed |\n";
        let out = render(src, true);
        assert_eq!(strip_ansi(&out), src);
        assert!(out.contains("\x1b[1;38;5;214m Suite"));
        assert!(out.contains("\x1b[38;5;245m|"));
        assert!(out.contains("\x1b[38;5;150msrc/lib.rs"));
    }

    #[test]
    fn code_fence_symbols_are_preserved() {
        let src = "before\n```rust\nlet x = 1;\n```\nafter\n";
        let out = render(src, true);
        assert_eq!(strip_ansi(&out), src);
        assert!(out.contains("\x1b[38;5;150mlet x = 1;"));
        assert!(out.contains("\x1b[38;5;245m```rust"));
    }

    #[test]
    fn streaming_chunk_boundaries_match_whole() {
        let src = "# Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nSome **bold** `code`.\n";
        let whole = strip_ansi(&render(src, true));
        let mut s = MdStream::new(true);
        let mut streamed = String::new();
        for ch in src.chars() {
            streamed.push_str(&s.push(&ch.to_string()));
        }
        streamed.push_str(&s.finish());
        assert_eq!(strip_ansi(&streamed), whole);
        assert_eq!(whole, src);
    }

    #[test]
    fn width_ignores_ansi() {
        let styled = paint(C_BOLD_ACCENT, "Suite");
        assert_eq!(visible_width(&styled), 5);
    }
}
