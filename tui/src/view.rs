//! Rendering: turns an [`App`] into ratatui widgets.

use crate::app::{App, ApprovalPrompt, Item, ToolState};
use crate::text::{clip, inline_spans, wrap};
use crate::theme::{dim, ACCENT, BAD, CODE, OK, WARN};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

impl App {
    /// Render the whole conversation to wrapped terminal lines.
    pub(crate) fn conversation(&self, width: usize) -> Vec<Line<'static>> {
        let w = width.saturating_sub(2).max(10);
        let mut out: Vec<Line<'static>> = Vec::new();
        for item in &self.items {
            match item {
                Item::User(t) => {
                    out.push(Line::default());
                    for (i, row) in wrap(t, w).into_iter().enumerate() {
                        let prefix = if i == 0 { "❯ " } else { "  " };
                        out.push(Line::from(vec![
                            Span::styled(
                                prefix,
                                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(row, Style::new().add_modifier(Modifier::BOLD)),
                        ]));
                    }
                }
                Item::Assistant(t) => {
                    out.push(Line::default());
                    let mut in_code = false;
                    for logical in t.split('\n') {
                        let trimmed = logical.trim_start();
                        if trimmed.starts_with("```") {
                            in_code = !in_code;
                            out.push(Line::from(Span::styled(
                                format!("  {}", clip(trimmed, w)),
                                dim(),
                            )));
                            continue;
                        }
                        if in_code {
                            for row in wrap(logical, w.saturating_sub(2)) {
                                out.push(Line::from(vec![
                                    Span::styled("│ ", dim()),
                                    Span::styled(row, Style::new().fg(CODE)),
                                ]));
                            }
                            continue;
                        }
                        let (text, style, indent) = if let Some(h) = trimmed.strip_prefix("### ") {
                            (h.to_string(), Style::new().add_modifier(Modifier::BOLD), 0)
                        } else if let Some(h) = trimmed
                            .strip_prefix("## ")
                            .or_else(|| trimmed.strip_prefix("# "))
                        {
                            (
                                h.to_string(),
                                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                                0,
                            )
                        } else if let Some(b) = trimmed
                            .strip_prefix("- ")
                            .or_else(|| trimmed.strip_prefix("* "))
                        {
                            let lead = logical.len() - trimmed.len();
                            (format!("{}• {}", " ".repeat(lead), b), Style::new(), 2)
                        } else {
                            (logical.to_string(), Style::new(), 0)
                        };
                        for (i, row) in wrap(&text, w).into_iter().enumerate() {
                            let mut spans = vec![Span::raw("  ")];
                            if i > 0 && indent > 0 {
                                spans.push(Span::raw(" ".repeat(indent)));
                            }
                            spans.extend(inline_spans(&row, style));
                            out.push(Line::from(spans));
                        }
                    }
                }
                Item::Tool {
                    name,
                    summary,
                    state,
                } => {
                    out.push(Line::from(vec![
                        Span::styled("  ▸ ", Style::new().fg(WARN)),
                        Span::styled(clip(name, w), Style::new().add_modifier(Modifier::BOLD)),
                        Span::styled(
                            format!("  {}", clip(summary, w.saturating_sub(name.width() + 6))),
                            dim(),
                        ),
                    ]));
                    match state {
                        ToolState::Running => out.push(Line::from(Span::styled(
                            format!("    {} running", self.spinner()),
                            Style::new().fg(WARN),
                        ))),
                        ToolState::Ok(0) => {}
                        ToolState::Ok(ms) => out.push(Line::from(Span::styled(
                            format!("    ✓ ok · {} ms", ms),
                            Style::new().fg(OK),
                        ))),
                        ToolState::Failed(d) => {
                            for (i, row) in wrap(d, w.saturating_sub(4)).into_iter().enumerate() {
                                let p = if i == 0 { "    ✗ " } else { "      " };
                                out.push(Line::from(Span::styled(
                                    format!("{}{}", p, row),
                                    Style::new().fg(WARN),
                                )));
                            }
                        }
                    }
                }
                Item::Notice(t) => {
                    if t.is_empty() {
                        out.push(Line::default());
                        continue;
                    }
                    for row in wrap(t, w) {
                        out.push(Line::from(Span::styled(format!("  {}", row), dim())));
                    }
                }
                Item::Error(t) => {
                    out.push(Line::default());
                    for (i, row) in wrap(t, w.saturating_sub(2)).into_iter().enumerate() {
                        let p = if i == 0 { "✗ " } else { "  " };
                        out.push(Line::from(Span::styled(
                            format!("{}{}", p, row),
                            Style::new().fg(BAD).add_modifier(Modifier::BOLD),
                        )));
                    }
                }
            }
        }
        if self.busy && self.approval.is_none() {
            let label = match self.turn {
                Some((t, m)) => format!("  {} working · turn {}/{}", self.spinner(), t, m),
                None => format!("  {} working", self.spinner()),
            };
            out.push(Line::from(Span::styled(label, Style::new().fg(ACCENT))));
        }
        out
    }

    pub fn draw(&self, f: &mut Frame) {
        let area = f.area();
        let comps = self.completions();
        let hint_h = if comps.is_empty() { 0 } else { 1 };

        let inner_w = area.width.saturating_sub(4) as usize; // border + "❯ "
        let (rows, _) = self.input.layout(inner_w.max(1));
        let input_rows = rows.len().clamp(1, 6) as u16;

        let [header, body, hint, input, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(hint_h),
            Constraint::Length(input_rows + 2),
            Constraint::Length(1),
        ])
        .areas(area);

        self.draw_header(f, header);
        self.draw_body(f, body);
        if hint_h > 0 {
            let text: Vec<Span> = comps
                .iter()
                .take(6)
                .flat_map(|(c, d)| {
                    vec![
                        Span::styled(c.trim_end().to_string(), Style::new().fg(ACCENT)),
                        Span::styled(format!(" {}   ", d), dim()),
                    ]
                })
                .collect();
            f.render_widget(Paragraph::new(Line::from(text)), hint);
        }
        self.draw_input(f, input, inner_w.max(1));
        self.draw_footer(f, footer);
        if let Some(ap) = &self.approval {
            self.draw_approval(f, area, ap);
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let mut spans = vec![Span::styled(
            " cavesson ",
            Style::new()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        )];
        if let Some(i) = &self.info {
            let mode_color = match i.mode.as_str() {
                "yolo" => BAD,
                "trusted" => WARN,
                _ => OK,
            };
            spans.push(Span::styled(format!("  {}", i.session_id), dim()));
            spans.push(Span::styled("  ·  ", dim()));
            spans.push(Span::styled(i.mode.clone(), Style::new().fg(mode_color)));
            spans.push(Span::styled("  ·  ", dim()));
            spans.push(Span::raw(format!("{}:{}", i.provider, i.model)));
            spans.push(Span::styled("  ·  ", dim()));
            let repo = i.repo_root.rsplit('/').next().unwrap_or(&i.repo_root);
            spans.push(Span::styled(repo.to_string(), dim()));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn draw_body(&self, f: &mut Frame, area: Rect) {
        let width = area.width as usize;
        let h = area.height as usize;
        let mut lines = self.conversation(width);
        if lines.is_empty() {
            lines = welcome();
        }
        let total = lines.len();
        let max_scroll = total.saturating_sub(h);
        let scroll = self.scroll.min(max_scroll);
        let start = total.saturating_sub(h).saturating_sub(scroll);
        let visible: Vec<Line> = lines.into_iter().skip(start).take(h).collect();
        f.render_widget(Paragraph::new(visible), area);
        if scroll > 0 && area.height > 0 {
            let tag = format!(" ↓ {} more · PgDn ", scroll);
            let w = tag.width() as u16;
            if area.width > w {
                let r = Rect::new(area.x + area.width - w, area.y + area.height - 1, w, 1);
                f.render_widget(
                    Paragraph::new(Span::styled(tag, Style::new().fg(Color::Black).bg(ACCENT))),
                    r,
                );
            }
        }
    }

    fn draw_input(&self, f: &mut Frame, area: Rect, text_w: usize) {
        let title = if self.busy {
            Line::from(vec![
                Span::styled(
                    format!(" {} working ", self.spinner()),
                    Style::new().fg(ACCENT),
                ),
                Span::styled("· Esc cancels ", dim()),
            ])
        } else {
            Line::from(Span::styled(" message ", dim()))
        };
        let border = if self.busy {
            dim()
        } else {
            Style::new().fg(ACCENT)
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(title);
        let inner = block.inner(area);
        f.render_widget(block, area);

        let (rows, (crow, ccol)) = self.input.layout(text_w);
        let visible = inner.height as usize;
        let first = (crow + 1).saturating_sub(visible);
        let lines: Vec<Line> = rows
            .iter()
            .enumerate()
            .skip(first)
            .take(visible)
            .map(|(i, r)| {
                let prefix = if i == 0 {
                    Span::styled("❯ ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
                } else {
                    Span::raw("  ")
                };
                Line::from(vec![prefix, Span::raw(r.clone())])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
        if self.approval.is_none() && inner.width > 0 && inner.height > 0 {
            let x = (inner.x as usize + 2 + ccol).min((inner.x + inner.width - 1) as usize);
            let y = (inner.y as usize + crow.saturating_sub(first))
                .min((inner.y + inner.height - 1) as usize);
            f.set_cursor_position((x as u16, y as u16));
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let usage = match &self.info {
            Some(i) => format!(
                " {} turn(s) · {} in / {} out · ${:.4}",
                i.turns, i.input_tokens, i.output_tokens, i.cost_usd
            ),
            None => String::new(),
        };
        let keys = "Enter send · Ctrl+J newline · PgUp/PgDn scroll · Ctrl+D quit ";
        let w = area.width as usize;
        let pad = w.saturating_sub(usage.width() + keys.width());
        let line = if pad > 0 {
            Line::from(vec![
                Span::styled(usage, Style::new().fg(Color::Gray)),
                Span::raw(" ".repeat(pad)),
                Span::styled(keys, dim()),
            ])
        } else {
            Line::from(Span::styled(clip(&usage, w), dim()))
        };
        f.render_widget(Paragraph::new(line), area);
    }

    fn draw_approval(&self, f: &mut Frame, area: Rect, ap: &ApprovalPrompt) {
        let w = area.width.saturating_sub(6).clamp(20, 90);
        let text_w = w.saturating_sub(4) as usize;
        let mut lines: Vec<Line> = vec![Line::from(vec![
            Span::styled("Approve ", Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(
                ap.tool.clone(),
                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("   mode: {}", ap.mode), dim()),
        ])];
        if ap.ambiguous {
            lines.push(Line::from(Span::styled(
                "⚠ interrupted before — it may already have run",
                Style::new().fg(WARN),
            )));
        }
        lines.push(Line::default());
        for row in wrap(&ap.summary, text_w).into_iter().take(8) {
            lines.push(Line::from(Span::styled(row, Style::new().fg(CODE))));
        }
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("[y]", Style::new().fg(OK).add_modifier(Modifier::BOLD)),
            Span::raw(" approve   "),
            Span::styled("[a]", Style::new().fg(WARN).add_modifier(Modifier::BOLD)),
            Span::raw(format!(" always allow `{}`   ", ap.tool)),
            Span::styled("[n]", Style::new().fg(BAD).add_modifier(Modifier::BOLD)),
            Span::raw(" deny"),
        ]));
        let h = (lines.len() as u16 + 2).min(area.height);
        let r = Rect::new(
            area.x + (area.width.saturating_sub(w)) / 2,
            area.y + (area.height.saturating_sub(h)) / 2,
            w.min(area.width),
            h,
        );
        f.render_widget(Clear, r);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(WARN))
            .title(" approval required ")
            .title_alignment(Alignment::Left);
        let inner = block.inner(r);
        f.render_widget(block, r);
        f.render_widget(Paragraph::new(lines), inner);
    }
}

fn welcome() -> Vec<Line<'static>> {
    vec![
        Line::default(),
        Line::from(Span::styled(
            "  Welcome to cavesson",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "  Type a request and press Enter. Commands start with `/` (Tab completes).",
            dim(),
        )),
        Line::from(Span::styled(
            "  Ctrl+J adds a new line · Esc cancels a running turn · /help lists everything.",
            dim(),
        )),
    ]
}
