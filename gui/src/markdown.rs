//! Small, safe markdown parser for rendering assistant messages: block level
//! (headings, paragraphs, lists, quotes, fenced code) plus inline spans
//! (bold, italic, inline code, links). Unknown syntax stays as plain text.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading(u8, String),
    Para(String),
    ListItem { marker: String, text: String },
    Quote(String),
    Code { lang: String, text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineKind {
    Text,
    Bold,
    Italic,
    Code,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineRun {
    pub text: String,
    pub kind: InlineKind,
}

/// Parse the block structure of a markdown document.
pub fn parse(src: &str) -> Vec<MdBlock> {
    let src = src.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = src.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];

        // Fenced code block: ```lang ... ```
        if let Some(lang) = fence_lang(line) {
            i += 1;
            let mut code: Vec<&str> = Vec::new();
            while i < lines.len() && !is_fence_close(lines[i]) {
                code.push(lines[i]);
                i += 1;
            }
            i += 1; // closing fence (or end of a still-streaming block)
            out.push(MdBlock::Code {
                lang,
                text: code.join("\n"),
            });
            continue;
        }

        let trimmed = line.trim_start();
        if let Some(rest) = heading(line) {
            out.push(MdBlock::Heading(rest.0, rest.1));
        } else if let Some(rest) = trimmed.strip_prefix("- ") {
            out.push(MdBlock::ListItem {
                marker: "• ".into(),
                text: rest.to_string(),
            });
        } else if let Some(rest) = trimmed
            .strip_prefix("* ")
            .or_else(|| trimmed.strip_prefix("• "))
        {
            out.push(MdBlock::ListItem {
                marker: "• ".into(),
                text: rest.to_string(),
            });
        } else if let Some((marker, rest)) = ordered_item(trimmed) {
            out.push(MdBlock::ListItem {
                marker,
                text: rest.to_string(),
            });
        } else if let Some(rest) = trimmed.strip_prefix('>') {
            out.push(MdBlock::Quote(
                rest.strip_prefix(' ').unwrap_or(rest).to_string(),
            ));
        } else if line.trim().is_empty() {
            // paragraph break
        } else {
            // Consecutive plain lines form one paragraph.
            let mut para: Vec<&str> = vec![line];
            while i + 1 < lines.len()
                && !lines[i + 1].trim().is_empty()
                && !starts_block(lines[i + 1])
            {
                i += 1;
                para.push(lines[i]);
            }
            out.push(MdBlock::Para(para.join("\n")));
        }
        i += 1;
    }
    out
}

fn fence_lang(line: &str) -> Option<String> {
    let t = line.trim_start();
    let rest = t.strip_prefix("```")?;
    let lang = rest.trim();
    if lang
        .chars()
        .all(|c| c.is_alphanumeric() || "+#.-_".contains(c))
    {
        Some(lang.to_string())
    } else {
        None
    }
}

fn is_fence_close(line: &str) -> bool {
    line.trim() == "```"
}

fn heading(line: &str) -> Option<(u8, String)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=3).contains(&hashes) {
        let rest = &line[hashes..];
        if let Some(rest) = rest.strip_prefix(' ') {
            return Some((hashes as u8, rest.trim_end().to_string()));
        }
    }
    None
}

fn ordered_item(trimmed: &str) -> Option<(String, &str)> {
    let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let rest = &trimmed[digits..];
    for sep in [". ", ") "] {
        if let Some(body) = rest.strip_prefix(sep) {
            return Some((format!("{}{} ", &trimmed[..digits], &sep[0..1]), body));
        }
    }
    None
}

fn starts_block(line: &str) -> bool {
    let trimmed = line.trim_start();
    fence_lang(line).is_some()
        || heading(line).is_some()
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("• ")
        || trimmed.starts_with('>')
        || ordered_item(trimmed).is_some()
}

/// Split one line of markdown into inline styled runs. Never panics on
/// partial markup (e.g. while streaming).
pub fn inline(text: &str) -> Vec<InlineRun> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<InlineRun> = Vec::new();
    let mut buf = String::new();
    let mut i = 0;

    fn flush(out: &mut Vec<InlineRun>, buf: &mut String) {
        if !buf.is_empty() {
            out.push(InlineRun {
                text: std::mem::take(buf),
                kind: InlineKind::Text,
            });
        }
    }

    while i < chars.len() {
        let c = chars[i];
        match c {
            '`' => {
                if let Some(end) = find_char(&chars, i + 1, '`') {
                    flush(&mut out, &mut buf);
                    out.push(InlineRun {
                        text: chars[i + 1..end].iter().collect(),
                        kind: InlineKind::Code,
                    });
                    i = end + 1;
                } else {
                    buf.push(c);
                    i += 1;
                }
            }
            '*' if chars.get(i + 1) == Some(&'*') => {
                if let Some(end) = find_pair(&chars, i + 2, '*', '*') {
                    flush(&mut out, &mut buf);
                    out.push(InlineRun {
                        text: chars[i + 2..end].iter().collect(),
                        kind: InlineKind::Bold,
                    });
                    i = end + 2;
                } else {
                    buf.push(c);
                    i += 1;
                }
            }
            '*' => {
                if let Some(end) = find_char(&chars, i + 1, '*') {
                    if end > i + 1 {
                        flush(&mut out, &mut buf);
                        out.push(InlineRun {
                            text: chars[i + 1..end].iter().collect(),
                            kind: InlineKind::Italic,
                        });
                        i = end + 1;
                        continue;
                    }
                }
                buf.push(c);
                i += 1;
            }
            '[' => {
                // [label](url) -> show the label as a link-styled span
                if let Some(close) = find_char(&chars, i + 1, ']') {
                    if chars.get(close + 1) == Some(&'(') {
                        if let Some(paren) = find_char(&chars, close + 2, ')') {
                            flush(&mut out, &mut buf);
                            out.push(InlineRun {
                                text: chars[i + 1..close].iter().collect(),
                                kind: InlineKind::Link,
                            });
                            i = paren + 1;
                            continue;
                        }
                    }
                }
                buf.push(c);
                i += 1;
            }
            _ => {
                buf.push(c);
                i += 1;
            }
        }
    }
    flush(&mut out, &mut buf);
    out
}

fn find_char(chars: &[char], from: usize, needle: char) -> Option<usize> {
    (from..chars.len()).find(|&i| chars[i] == needle)
}

fn find_pair(chars: &[char], from: usize, a: char, b: char) -> Option<usize> {
    (from..chars.len().saturating_sub(1)).find(|&i| chars[i] == a && chars[i + 1] == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_basic() {
        let md = "# Title\n\nHello **world**\n\n- one\n- two\n\n```rust\nfn x() {}\n```\n";
        let blocks = parse(md);
        assert_eq!(blocks[0], MdBlock::Heading(1, "Title".into()));
        assert_eq!(blocks[1], MdBlock::Para("Hello **world**".into()));
        assert_eq!(
            blocks[2],
            MdBlock::ListItem {
                marker: "• ".into(),
                text: "one".into()
            }
        );
        assert_eq!(
            blocks[4],
            MdBlock::Code {
                lang: "rust".into(),
                text: "fn x() {}".into()
            }
        );
    }

    #[test]
    fn inline_styles() {
        let runs = inline("a `code` **b** *i* [x](http://y)");
        assert!(runs
            .iter()
            .any(|r| r.kind == InlineKind::Code && r.text == "code"));
        assert!(runs
            .iter()
            .any(|r| r.kind == InlineKind::Bold && r.text == "b"));
        assert!(runs
            .iter()
            .any(|r| r.kind == InlineKind::Italic && r.text == "i"));
        assert!(runs
            .iter()
            .any(|r| r.kind == InlineKind::Link && r.text == "x"));
    }

    #[test]
    fn streaming_partial_fence() {
        let blocks = parse("look:\n```sh\necho hi");
        assert!(
            matches!(&blocks[1], MdBlock::Code { lang, text } if lang == "sh" && text == "echo hi")
        );
    }
}
