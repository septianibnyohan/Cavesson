//! Text helpers: word wrapping, clipping and light inline markdown.

use crate::theme::CODE;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Word-wrap `text` to `width` display columns (hard-breaks over-long words,
/// keeps indentation and blank lines).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for logical in text.split('\n') {
        if logical.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cw = 0usize;
        let mut first = true;
        for word in logical.split(' ') {
            let ww = UnicodeWidthStr::width(word);
            if first {
                first = false;
            } else if cw + 1 + ww <= width {
                cur.push(' ');
                cw += 1;
            } else {
                out.push(std::mem::take(&mut cur));
                cw = 0;
            }
            if ww > width {
                for ch in word.chars() {
                    let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                    if cw + w > width && cw > 0 {
                        out.push(std::mem::take(&mut cur));
                        cw = 0;
                    }
                    cur.push(ch);
                    cw += w;
                }
            } else {
                cur.push_str(word);
                cw += ww;
            }
        }
        out.push(cur);
    }
    out
}

/// Cut `s` to at most `width` columns, adding `…` when shortened.
pub fn clip(s: &str, width: usize) -> String {
    if UnicodeWidthStr::width(s) <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Style `` `code` `` and `**bold**` inside one already-wrapped line. A marker
/// that is not paired on the line is printed literally.
pub fn inline_spans(line: &str, base: Style) -> Vec<Span<'static>> {
    let ticks = line.matches('`').count();
    let stars = line.matches("**").count();
    let code_ok = ticks >= 2 && ticks.is_multiple_of(2);
    let bold_ok = stars >= 2 && stars.is_multiple_of(2);
    if !code_ok && !bold_ok {
        return vec![Span::styled(line.to_string(), base)];
    }
    let mut spans = Vec::new();
    let mut buf = String::new();
    let (mut in_code, mut in_bold) = (false, false);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let flush = |buf: &mut String, spans: &mut Vec<Span<'static>>, code: bool, bold: bool| {
        if buf.is_empty() {
            return;
        }
        let mut st = base;
        if code {
            st = Style::new().fg(CODE);
        }
        if bold {
            st = st.add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(std::mem::take(buf), st));
    };
    while i < chars.len() {
        if code_ok && chars[i] == '`' {
            flush(&mut buf, &mut spans, in_code, in_bold);
            in_code = !in_code;
            i += 1;
        } else if bold_ok && !in_code && chars[i] == '*' && chars.get(i + 1) == Some(&'*') {
            flush(&mut buf, &mut spans, in_code, in_bold);
            in_bold = !in_bold;
            i += 2;
        } else {
            buf.push(chars[i]);
            i += 1;
        }
    }
    flush(&mut buf, &mut spans, in_code, in_bold);
    spans
}
