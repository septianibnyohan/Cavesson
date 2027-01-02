//! Custom-drawn chat transcript widget: scrolling message list with light
//! markdown rendering, tool cards, approval-aware notices, a slash-command
//! popup and a "new messages" jump button. Pure FLTK drawing, no webview.

use crate::markdown::{self, InlineKind, MdBlock};
use crate::theme::{
    self, ACCENT, ACCENT_INK, BAD, BG, CODE, ERROR_BG, ERROR_LINE, FAIL_LINE, LINE, MUTED, OK,
    PANEL, PANEL2, TEXT, WARN,
};
use fltk::enums::{Align, Color, Event, Font, FrameType};
use fltk::group::Group;
use fltk::prelude::*;
use fltk::text::TextEditor;
use fltk::{app, draw};
use std::cell::RefCell;
use std::rc::Rc;

const SCROLLBAR_W: i32 = 10;
const MAX_CONTENT_W: i32 = 860;
const PAD_X: i32 = 22;
const TOP_PAD: i32 = 16;
const BOTTOM_PAD: i32 = 16;
const GAP: i32 = 12;
const BODY_SIZE: i32 = 14;
const BODY_LINE_H: i32 = 21;
const MAX_MENU_ROWS: usize = 9;

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Ok(u64),
    Fail(String),
    Done,
}

#[derive(Debug, Clone)]
pub enum ChatItem {
    User(String),
    Assistant(String),
    Tool {
        name: String,
        summary: String,
        status: ToolStatus,
    },
    Notice(String),
    Error(String),
    Divider(String),
}

#[derive(Debug, Clone)]
struct DrawRun {
    text: String,
    font: Font,
    size: i32,
    color: Color,
    bg: Option<Color>,
    underline: bool,
}

#[derive(Debug, Clone)]
struct VLine {
    dy: i32,
    h: i32,
    x: i32,
    runs: Vec<DrawRun>,
    /// Full-width line background (code blocks).
    bg: Option<Color>,
}

#[derive(Debug, Clone)]
enum LaidKind {
    User { bubble_x: i32, bubble_w: i32 },
    Assistant,
    Tool { fail: bool },
    Notice,
    Error,
    Divider,
}

#[derive(Debug, Clone)]
struct LaidItem {
    y: i32,
    h: i32,
    kind: LaidKind,
    lines: Vec<VLine>,
}

struct Cache {
    width: i32,
    laid: Vec<LaidItem>,
    total_h: i32,
    content_left: i32,
    content_w: i32,
}

pub struct SlashMenu {
    pub items: Vec<(String, String)>,
    pub sel: usize,
}

pub struct ChatState {
    items: Vec<ChatItem>,
    stream_idx: Option<usize>,
    streamed_episode: bool,
    scroll: i32,
    stick: bool,
    dirty: bool,
    cache: Option<Cache>,
    menu: Option<SlashMenu>,
    commands: Vec<(String, String)>,
    input: Option<TextEditor>,
    jump_rect: Option<(i32, i32, i32, i32)>,
    menu_rects: Vec<(i32, i32, i32, i32)>,
}

impl ChatState {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            stream_idx: None,
            streamed_episode: false,
            scroll: 0,
            stick: true,
            dirty: true,
            cache: None,
            menu: None,
            commands: Vec::new(),
            input: None,
            jump_rect: None,
            menu_rects: Vec::new(),
        }
    }
}

#[derive(Clone)]
pub struct ChatView {
    pub group: Group,
    pub state: Rc<RefCell<ChatState>>,
}

// ---------------------------------------------------------------------------
// Text measuring / wrapping
// ---------------------------------------------------------------------------

fn text_w(s: &str, font: Font, size: i32) -> i32 {
    draw::set_font(font, size);
    draw::width(s).ceil() as i32
}

fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_space: Option<bool> = None;
    for ch in text.chars() {
        let sp = ch.is_whitespace();
        let ch = if sp { ' ' } else { ch };
        if cur_space.is_some_and(|s| s != sp) && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur_space = Some(sp);
        cur.push(ch);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn push_run(line: &mut Vec<DrawRun>, run: &DrawRun, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = line.last_mut() {
        if last.font == run.font
            && last.size == run.size
            && last.color == run.color
            && last.bg == run.bg
            && last.underline == run.underline
        {
            last.text.push_str(text);
            return;
        }
    }
    line.push(DrawRun {
        text: text.to_string(),
        ..run.clone()
    });
}

/// Word-wrap styled runs to `max_w` pixels. Long words are hard-split.
fn wrap_runs(runs: &[DrawRun], max_w: i32) -> Vec<Vec<DrawRun>> {
    let max_w = max_w.max(48);
    let mut lines: Vec<Vec<DrawRun>> = Vec::new();
    let mut cur: Vec<DrawRun> = Vec::new();
    let mut cur_w = 0i32;

    for run in runs {
        for token in tokens(&run.text) {
            let tw = text_w(&token, run.font, run.size);
            let is_space = token.trim().is_empty();
            if cur.is_empty() && is_space {
                continue;
            }
            if cur_w + tw > max_w && !cur.is_empty() && !is_space {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            if cur.is_empty() && tw > max_w && !is_space {
                // hard-split a word that cannot fit on a single line
                let mut chunk = String::new();
                for ch in token.chars() {
                    let mut probe = chunk.clone();
                    probe.push(ch);
                    if text_w(&probe, run.font, run.size) > max_w && !chunk.is_empty() {
                        push_run(&mut cur, run, &chunk);
                        lines.push(std::mem::take(&mut cur));
                        chunk.clear();
                    }
                    chunk.push(ch);
                }
                if !chunk.is_empty() {
                    cur_w = text_w(&chunk, run.font, run.size);
                    push_run(&mut cur, run, &chunk);
                }
                continue;
            }
            push_run(&mut cur, run, &token);
            cur_w += tw;
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

struct Lay {
    lines: Vec<VLine>,
    y: i32,
}

impl Lay {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            y: 0,
        }
    }
    fn gap(&mut self, g: i32) {
        self.y += g;
    }
    fn push_line(&mut self, x: i32, h: i32, runs: Vec<DrawRun>, bg: Option<Color>) {
        self.lines.push(VLine {
            dy: self.y,
            h,
            x,
            runs,
            bg,
        });
        self.y += h;
    }
    fn push_wrapped(
        &mut self,
        runs: &[DrawRun],
        max_w: i32,
        x: i32,
        line_h: i32,
        bg: Option<Color>,
    ) {
        for line in wrap_runs(runs, max_w) {
            self.push_line(x, line_h, line, bg);
        }
    }
}

fn inline_draw(runs: &[markdown::InlineRun], base_size: i32, base_color: Color) -> Vec<DrawRun> {
    runs.iter()
        .map(|r| match r.kind {
            InlineKind::Text => DrawRun {
                text: r.text.clone(),
                font: theme::BODY,
                size: base_size,
                color: base_color,
                bg: None,
                underline: false,
            },
            InlineKind::Bold => DrawRun {
                text: r.text.clone(),
                font: theme::BODY_BOLD,
                size: base_size,
                color: base_color,
                bg: None,
                underline: false,
            },
            InlineKind::Italic => DrawRun {
                text: r.text.clone(),
                font: theme::BODY_ITALIC,
                size: base_size,
                color: base_color,
                bg: None,
                underline: false,
            },
            InlineKind::Code => DrawRun {
                text: format!(" {} ", r.text),
                font: theme::MONO,
                size: base_size - 1,
                color: CODE,
                bg: Some(PANEL2),
                underline: false,
            },
            InlineKind::Link => DrawRun {
                text: r.text.clone(),
                font: theme::BODY,
                size: base_size,
                color: ACCENT,
                bg: None,
                underline: true,
            },
        })
        .collect()
}

fn heading_draw(text: &str, size: i32, color: Color) -> Vec<DrawRun> {
    markdown::inline(text)
        .into_iter()
        .map(|r| match r.kind {
            InlineKind::Code => DrawRun {
                text: format!(" {} ", r.text),
                font: theme::MONO_BOLD,
                size: size - 1,
                color: CODE,
                bg: Some(PANEL2),
                underline: false,
            },
            InlineKind::Link => DrawRun {
                text: r.text,
                font: theme::BODY_BOLD,
                size,
                color: ACCENT,
                bg: None,
                underline: true,
            },
            _ => DrawRun {
                text: r.text,
                font: theme::BODY_BOLD,
                size,
                color,
                bg: None,
                underline: false,
            },
        })
        .collect()
}

fn plain_runs(text: &str, font: Font, size: i32, color: Color) -> Vec<DrawRun> {
    vec![DrawRun {
        text: text.to_string(),
        font,
        size,
        color,
        bg: None,
        underline: false,
    }]
}

fn layout_assistant(src: &str, inner_w: i32) -> (Vec<VLine>, i32) {
    let mut b = Lay::new();
    let blocks = markdown::parse(src);
    for (idx, block) in blocks.iter().enumerate() {
        match block {
            MdBlock::Heading(level, text) => {
                let (size, color) = match level {
                    1 => (20, ACCENT),
                    2 => (17, ACCENT),
                    _ => (15, TEXT),
                };
                if idx > 0 {
                    b.gap(8);
                }
                let runs = heading_draw(text, size, color);
                b.push_wrapped(&runs, inner_w, 0, size + 7, None);
                b.gap(2);
            }
            MdBlock::Para(text) => {
                if idx > 0 {
                    b.gap(4);
                }
                let runs = inline_draw(&markdown::inline(text), BODY_SIZE, TEXT);
                b.push_wrapped(&runs, inner_w, 0, BODY_LINE_H, None);
            }
            MdBlock::ListItem { marker, text } => {
                if idx > 0 {
                    b.gap(1);
                }
                let mut runs = vec![DrawRun {
                    text: marker.clone(),
                    font: theme::BODY,
                    size: BODY_SIZE,
                    color: MUTED,
                    bg: None,
                    underline: false,
                }];
                runs.extend(inline_draw(&markdown::inline(text), BODY_SIZE, TEXT));
                b.push_wrapped(&runs, inner_w - 16, 16, BODY_LINE_H, None);
            }
            MdBlock::Quote(text) => {
                if idx > 0 {
                    b.gap(3);
                }
                let mut runs = vec![DrawRun {
                    text: "▎ ".to_string(),
                    font: theme::BODY,
                    size: BODY_SIZE,
                    color: LINE,
                    bg: None,
                    underline: false,
                }];
                runs.extend(inline_draw(&markdown::inline(text), BODY_SIZE, MUTED));
                b.push_wrapped(&runs, inner_w - 10, 8, BODY_LINE_H, None);
            }
            MdBlock::Code { lang, text } => {
                if idx > 0 {
                    b.gap(5);
                }
                b.push_line(8, 4, Vec::new(), Some(PANEL));
                if !lang.is_empty() {
                    let runs = plain_runs(&lang.to_uppercase(), theme::BODY_BOLD, 11, MUTED);
                    b.push_line(12, 16, runs, Some(PANEL));
                }
                for line in text.split('\n') {
                    let runs = plain_runs(line, theme::MONO, 13, CODE);
                    b.push_line(12, 19, runs, Some(PANEL));
                }
                b.push_line(8, 4, Vec::new(), Some(PANEL));
                b.gap(4);
            }
        }
    }
    let h = b.y;
    (b.lines, h)
}

fn layout_user(text: &str, inner_w: i32) -> (Vec<VLine>, i32, i32, i32) {
    let max_text_w = ((inner_w * 82) / 100 - 26).max(80);
    let mut b = Lay::new();
    b.gap(9);
    let mut max_line_w = 0;
    // preserve explicit newlines from the user's message
    for part in text.split('\n') {
        let part_runs = plain_runs(part, theme::BODY, BODY_SIZE, TEXT);
        for line in wrap_runs(&part_runs, max_text_w) {
            let w: i32 = line.iter().map(|r| text_w(&r.text, r.font, r.size)).sum();
            max_line_w = max_line_w.max(w);
            b.push_line(13, BODY_LINE_H, line, None);
        }
    }
    b.gap(9);
    let bubble_w = (max_line_w + 26).clamp(70, inner_w);
    let bubble_x = (inner_w - bubble_w).max(0);
    for l in &mut b.lines {
        l.x += bubble_x;
    }
    (b.lines, b.y, bubble_x, bubble_w)
}

fn layout_tool(name: &str, summary: &str, status: &ToolStatus, inner_w: i32) -> (Vec<VLine>, i32) {
    let (icon, icon_color) = match status {
        ToolStatus::Running => ("●", WARN),
        ToolStatus::Ok(_) => ("✓", OK),
        ToolStatus::Fail(_) => ("✗", WARN),
        ToolStatus::Done => ("▸", MUTED),
    };
    let mut b = Lay::new();
    b.gap(7);
    let mut runs = vec![
        DrawRun {
            text: icon.to_string(),
            font: theme::BODY,
            size: 13,
            color: icon_color,
            bg: None,
            underline: false,
        },
        DrawRun {
            text: "  ".to_string(),
            font: theme::BODY,
            size: 13,
            color: TEXT,
            bg: None,
            underline: false,
        },
        DrawRun {
            text: name.to_string(),
            font: theme::BODY_BOLD,
            size: 13,
            color: TEXT,
            bg: None,
            underline: false,
        },
    ];
    if !summary.is_empty() {
        runs.push(DrawRun {
            text: "  ".to_string(),
            font: theme::BODY,
            size: 13,
            color: TEXT,
            bg: None,
            underline: false,
        });
        runs.push(DrawRun {
            text: summary.to_string(),
            font: theme::MONO,
            size: 13,
            color: MUTED,
            bg: None,
            underline: false,
        });
    }
    b.push_wrapped(&runs, inner_w - 24, 12, 19, None);
    match status {
        ToolStatus::Running => {
            b.gap(2);
            let runs = plain_runs("running…", theme::BODY, 12, WARN);
            b.push_line(28, 17, runs, None);
        }
        ToolStatus::Ok(ms) => {
            b.gap(2);
            let runs = plain_runs(&format!("{} ms", ms), theme::BODY, 12, OK);
            b.push_line(28, 17, runs, None);
        }
        ToolStatus::Fail(detail) => {
            b.gap(2);
            let runs = plain_runs(
                &format!("{} — the agent will retry", detail),
                theme::BODY,
                12,
                WARN,
            );
            b.push_wrapped(&runs, inner_w - 40, 28, 17, None);
        }
        ToolStatus::Done => {}
    }
    b.gap(7);
    (b.lines, b.y)
}

fn layout_notice(text: &str, inner_w: i32) -> (Vec<VLine>, i32) {
    let mut b = Lay::new();
    b.gap(2);
    let runs = plain_runs(text, theme::MONO, 13, MUTED);
    b.push_wrapped(&runs, inner_w - 12, 10, 20, None);
    b.gap(2);
    (b.lines, b.y)
}

fn layout_error(text: &str, inner_w: i32) -> (Vec<VLine>, i32) {
    let mut b = Lay::new();
    b.gap(9);
    let runs = plain_runs(text, theme::BODY_BOLD, BODY_SIZE, BAD);
    b.push_wrapped(&runs, inner_w - 26, 13, BODY_LINE_H, None);
    b.gap(9);
    (b.lines, b.y)
}

fn layout_divider(text: &str, inner_w: i32) -> (Vec<VLine>, i32) {
    let runs = plain_runs(text, theme::BODY, 12, MUTED);
    let w: i32 = runs.iter().map(|r| text_w(&r.text, r.font, r.size)).sum();
    let x = ((inner_w - w) / 2).max(0);
    (
        vec![VLine {
            dy: 0,
            h: 22,
            x,
            runs,
            bg: None,
        }],
        22,
    )
}

fn layout_all(items: &[ChatItem], width: i32) -> Cache {
    let avail = (width - SCROLLBAR_W).max(160);
    let inner_w = (avail - 2 * PAD_X).clamp(120, MAX_CONTENT_W - 2 * PAD_X);
    let content_left = ((avail - inner_w) / 2).max(4);

    let mut laid = Vec::new();
    let mut y = 0i32;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            y += GAP;
        }
        let (kind, lines, h) = match item {
            ChatItem::User(text) => {
                let (lines, h, bx, bw) = layout_user(text, inner_w);
                (
                    LaidKind::User {
                        bubble_x: bx,
                        bubble_w: bw,
                    },
                    lines,
                    h,
                )
            }
            ChatItem::Assistant(text) => {
                let (lines, h) = layout_assistant(text, inner_w);
                (LaidKind::Assistant, lines, h)
            }
            ChatItem::Tool {
                name,
                summary,
                status,
            } => {
                let (lines, h) = layout_tool(name, summary, status, inner_w);
                (
                    LaidKind::Tool {
                        fail: matches!(status, ToolStatus::Fail(_)),
                    },
                    lines,
                    h,
                )
            }
            ChatItem::Notice(text) => {
                let (lines, h) = layout_notice(text, inner_w);
                (LaidKind::Notice, lines, h)
            }
            ChatItem::Error(text) => {
                let (lines, h) = layout_error(text, inner_w);
                (LaidKind::Error, lines, h)
            }
            ChatItem::Divider(text) => {
                let (lines, h) = layout_divider(text, inner_w);
                (LaidKind::Divider, lines, h)
            }
        };
        laid.push(LaidItem { y, h, kind, lines });
        y += h;
    }
    let total_h = if laid.is_empty() {
        0
    } else {
        y + TOP_PAD + BOTTOM_PAD
    };
    Cache {
        width,
        laid,
        total_h,
        content_left,
        content_w: inner_w,
    }
}

// ---------------------------------------------------------------------------
// Drawing (FLTK draws in window coordinates: every call adds the widget
// origin `ox`/`oy`; all layout numbers below are widget-local)
// ---------------------------------------------------------------------------

fn ensure_layout(st: &mut ChatState, w: i32, h: i32) {
    let stale = st.dirty || st.cache.as_ref().is_none_or(|c| c.width != w);
    if stale {
        st.cache = Some(layout_all(&st.items, w));
        st.dirty = false;
    }
    let total = st.cache.as_ref().map(|c| c.total_h).unwrap_or(0);
    let max_scroll = (total - h).max(0);
    if st.stick {
        st.scroll = max_scroll;
    } else {
        st.scroll = st.scroll.clamp(0, max_scroll);
    }
}

fn draw_items(
    laid: &[LaidItem],
    content_left: i32,
    inner_w: i32,
    scroll: i32,
    view_h: i32,
    ox: i32,
    oy: i32,
) {
    for it in laid {
        let top = TOP_PAD + it.y - scroll;
        if top > view_h || top + it.h < 0 {
            continue;
        }
        let sy = oy + top;
        let sx = ox + content_left;
        // decoration
        match &it.kind {
            LaidKind::User { bubble_x, bubble_w } => {
                let x = sx + *bubble_x;
                draw::set_draw_color(PANEL2);
                draw::draw_rounded_rectf(x, sy, *bubble_w, it.h, 10);
                draw::set_draw_color(LINE);
                draw::draw_rounded_rect(x, sy, *bubble_w, it.h, 10);
            }
            LaidKind::Assistant => {}
            LaidKind::Tool { fail } => {
                draw::set_draw_color(PANEL);
                draw::draw_rounded_rectf(sx, sy, inner_w, it.h, 8);
                draw::set_draw_color(if *fail { FAIL_LINE } else { LINE });
                draw::draw_rounded_rect(sx, sy, inner_w, it.h, 8);
            }
            LaidKind::Notice => {
                draw::set_draw_color(LINE);
                draw::draw_rect_fill(sx, sy + 2, 2, (it.h - 4).max(1), LINE);
            }
            LaidKind::Error => {
                draw::set_draw_color(ERROR_BG);
                draw::draw_rounded_rectf(sx, sy, inner_w, it.h, 8);
                draw::set_draw_color(ERROR_LINE);
                draw::draw_rounded_rect(sx, sy, inner_w, it.h, 8);
            }
            LaidKind::Divider => {
                if let Some(line) = it.lines.first() {
                    let lw: i32 = line
                        .runs
                        .iter()
                        .map(|r| text_w(&r.text, r.font, r.size))
                        .sum();
                    let cy = sy + it.h / 2;
                    let gap = 10;
                    let lx1 = sx;
                    let lx2 = sx + (inner_w - lw) / 2 - gap;
                    let rx1 = sx + (inner_w + lw) / 2 + gap;
                    let rx2 = sx + inner_w;
                    draw::set_draw_color(LINE);
                    if lx2 > lx1 {
                        draw::draw_line(lx1, cy, lx2, cy);
                    }
                    if rx2 > rx1 {
                        draw::draw_line(rx1, cy, rx2, cy);
                    }
                }
            }
        }

        // lines (clipped to the content column)
        draw::push_clip(sx, sy, inner_w, it.h);
        for line in &it.lines {
            let ly = sy + line.dy;
            if ly > oy + view_h || ly + line.h < oy {
                continue;
            }
            if let Some(bg) = line.bg {
                draw::set_draw_color(bg);
                draw::draw_rect_fill(sx, ly, inner_w, line.h, bg);
            }
            let mut x = sx + line.x;
            for run in &line.runs {
                if run.text.is_empty() {
                    continue;
                }
                draw::set_font(run.font, run.size);
                let fh = draw::height();
                let ascent = fh - draw::descent();
                let baseline = ly + (line.h - fh) / 2 + ascent;
                let w = draw::width(&run.text).ceil() as i32;
                if let Some(bg) = run.bg {
                    draw::set_draw_color(bg);
                    draw::draw_rect_fill(x, ly + 2, w, line.h - 4, bg);
                }
                draw::set_draw_color(run.color);
                draw::draw_text(&run.text, x, baseline);
                if run.underline {
                    draw::draw_line(x, baseline + 1, x + w, baseline + 1);
                }
                x += w;
            }
        }
        draw::pop_clip();
    }
}

fn draw_empty(view_w: i32, view_h: i32, ox: i32, oy: i32) {
    let heading = "What should we work on?";
    let hw = text_w(heading, theme::BODY_BOLD, 24);
    let hy = oy + view_h / 3;
    draw::set_font(theme::BODY_BOLD, 24);
    draw::set_draw_color(TEXT);
    draw::draw_text2(
        heading,
        ox + (view_w - hw) / 2,
        hy,
        hw + 4,
        34,
        Align::Left | Align::Center,
    );

    let l1 = "Describe a task and press Enter. Commands start with / — try /help";
    let w1 = text_w(l1, theme::BODY, BODY_SIZE);
    draw::set_font(theme::BODY, BODY_SIZE);
    draw::set_draw_color(MUTED);
    draw::draw_text(l1, ox + (view_w - w1) / 2, hy + 52);
    let l2 = "Shift+Enter adds a new line · Esc stops a running turn";
    let w2 = text_w(l2, theme::BODY, BODY_SIZE);
    draw::set_font(theme::BODY, BODY_SIZE);
    draw::set_draw_color(MUTED);
    draw::draw_text(l2, ox + (view_w - w2) / 2, hy + 76);
}

fn draw_scrollbar(w: i32, h: i32, scroll: i32, total_h: i32, ox: i32, oy: i32) {
    if total_h <= h || h <= 0 {
        return;
    }
    let track_x = ox + w - 8;
    let thumb_h = ((h as f64 * h as f64) / total_h as f64).round() as i32;
    let thumb_h = thumb_h.clamp(30, h);
    let max_scroll = (total_h - h).max(1);
    let thumb_y = ((h - thumb_h) as f64 * scroll as f64 / max_scroll as f64).round() as i32;
    draw::set_draw_color(LINE);
    draw::draw_rounded_rectf(track_x, oy + thumb_y.max(0), 6, thumb_h, 3);
}

fn draw_menu(
    st_menu: &Option<SlashMenu>,
    rects: &mut Vec<(i32, i32, i32, i32)>,
    w: i32,
    h: i32,
    ox: i32,
    oy: i32,
) {
    rects.clear();
    let Some(menu) = st_menu.as_ref() else { return };
    if menu.items.is_empty() {
        return;
    }
    let rows = menu.items.len().min(MAX_MENU_ROWS);
    let row_h = 28;
    let menu_w = (w - 40).clamp(160, 840);
    let menu_h = rows as i32 * row_h + 8;
    let mx = ox + (w - menu_w) / 2;
    let my = oy + (h - menu_h - 8).max(8);

    draw::set_draw_color(PANEL);
    draw::draw_rounded_rectf(mx, my, menu_w, menu_h, 10);
    draw::set_draw_color(LINE);
    draw::draw_rounded_rect(mx, my, menu_w, menu_h, 10);

    for (i, (cmd, desc)) in menu.items.iter().take(rows).enumerate() {
        let ry = my + 4 + i as i32 * row_h;
        if i == menu.sel {
            draw::set_draw_color(PANEL2);
            draw::draw_rounded_rectf(mx + 4, ry, menu_w - 8, row_h, 6);
        }
        let cmd_txt = cmd.trim();
        draw::set_font(theme::MONO, 14);
        let fh = draw::height();
        let baseline = ry + (row_h - fh) / 2 + fh - draw::descent();
        let cw = draw::width(cmd_txt).ceil() as i32;
        draw::set_draw_color(ACCENT);
        draw::draw_text(cmd_txt, mx + 14, baseline);
        draw::set_font(theme::BODY, 13);
        let desc_max_w = menu_w - 14 - cw - 24;
        let desc_txt = elide(desc, 13, theme::BODY, desc_max_w.max(20));
        let fh = draw::height();
        let dbase = ry + (row_h - fh) / 2 + fh - draw::descent();
        draw::set_draw_color(MUTED);
        draw::draw_text(&desc_txt, mx + 14 + cw + 16, dbase);
        rects.push((mx, ry, menu_w, row_h));
    }
}

fn elide(text: &str, size: i32, font: Font, max_w: i32) -> String {
    if text_w(text, font, size) <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        probe.push('…');
        if text_w(&probe, font, size) > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn draw_chat(g: &mut Group, st: &mut ChatState) {
    let w = g.w();
    let h = g.h();
    if w <= 0 || h <= 0 {
        return;
    }
    let ox = g.x();
    let oy = g.y();
    draw::set_draw_color(BG);
    draw::draw_rect_fill(ox, oy, w, h, BG);

    ensure_layout(st, w, h);

    let ChatState {
        cache,
        jump_rect,
        menu_rects,
        menu,
        stick,
        scroll,
        ..
    } = &mut *st;
    *jump_rect = None;

    let Some(cache) = cache.as_ref() else { return };
    let (laid, total_h, content_left, content_w) = (
        &cache.laid,
        cache.total_h,
        cache.content_left,
        cache.content_w,
    );
    let scroll = *scroll;

    if laid.is_empty() {
        draw_empty(w, h, ox, oy);
    } else {
        draw_items(laid, content_left, content_w, scroll, h, ox, oy);
        draw_scrollbar(w, h, scroll, total_h, ox, oy);

        if !*stick && total_h > h {
            let label = "↓ New messages";
            let tw = text_w(label, theme::BODY_BOLD, 13);
            let bw = tw + 30;
            let bh = 30;
            let bx = ox + w - SCROLLBAR_W - bw - 12;
            let by = oy + h - bh - 12;
            draw::set_draw_color(ACCENT);
            draw::draw_rounded_rectf(bx, by, bw, bh, 15);
            draw::set_font(theme::BODY_BOLD, 13);
            draw::set_draw_color(ACCENT_INK);
            draw::draw_text(
                label,
                bx + 15,
                by + (bh - draw::height()) / 2 + draw::height() - draw::descent(),
            );
            *jump_rect = Some((bx, by, bw, bh));
        }
    }

    draw_menu(menu, menu_rects, w, h, ox, oy);
}

// ---------------------------------------------------------------------------
// Widget
// ---------------------------------------------------------------------------

impl ChatView {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        let mut group = Group::new(x, y, w, h, None);
        group.end();
        group.set_frame(FrameType::NoBox);
        group.set_color(BG);
        group.super_draw(false);
        let state = Rc::new(RefCell::new(ChatState::new()));

        let draw_state = state.clone();
        group.draw(move |g| {
            let mut st = draw_state.borrow_mut();
            draw_chat(g, &mut st);
        });

        let ev_state = state.clone();
        group.super_handle_first(false);
        group.handle(move |g, ev| match ev {
            Event::MouseWheel => {
                let dy = app::event_dy_value();
                if dy == 0 {
                    return false;
                }
                let max_scroll = ev_state
                    .borrow()
                    .cache
                    .as_ref()
                    .map(|c| (c.total_h - g.h()).max(0))
                    .unwrap_or(0);
                {
                    let mut st = ev_state.borrow_mut();
                    let step = if dy.abs() > 4 { dy.signum() * 3 } else { dy };
                    st.scroll = (st.scroll - step * 44).clamp(0, max_scroll);
                    st.stick = st.scroll >= max_scroll - 2;
                }
                g.redraw();
                true
            }
            Event::Push => {
                let mx = app::event_x() - g.x();
                let my = app::event_y() - g.y();
                let inside = |r: (i32, i32, i32, i32)| {
                    mx >= r.0 && mx < r.0 + r.2 && my >= r.1 && my < r.1 + r.3
                };
                let jump = ev_state.borrow().jump_rect;
                if let Some(r) = jump {
                    if inside(r) {
                        {
                            let mut st = ev_state.borrow_mut();
                            st.stick = true;
                            if let Some(c) = st.cache.as_ref() {
                                st.scroll = (c.total_h - g.h()).max(0);
                            }
                        }
                        g.redraw();
                        return true;
                    }
                }
                let menu_hit = {
                    let st = ev_state.borrow();
                    st.menu_rects.iter().position(|r| inside(*r))
                };
                if let Some(i) = menu_hit {
                    let (picked, editor) = {
                        let mut st = ev_state.borrow_mut();
                        let picked = st
                            .menu
                            .as_ref()
                            .and_then(|m| m.items.get(i))
                            .map(|(c, _)| c.trim().to_string());
                        st.menu = None;
                        st.menu_rects.clear();
                        (picked, st.input.clone())
                    };
                    if let (Some(cmd), Some(mut ed)) = (picked, editor) {
                        if let Some(mut buf) = ed.buffer() {
                            buf.set_text(&cmd);
                        }
                        ed.set_insert_position(cmd.len() as i32);
                        let _ = ed.take_focus();
                    }
                    g.redraw();
                    return true;
                }
                false
            }
            Event::Resize => {
                ev_state.borrow_mut().dirty = true;
                g.redraw();
                false
            }
            _ => false,
        });

        Self { group, state }
    }

    pub fn redraw(&self) {
        let mut g = self.group.clone();
        g.redraw();
    }

    pub fn set_commands(&self, commands: Vec<(String, String)>) {
        self.state.borrow_mut().commands = commands;
    }

    pub fn set_input(&self, editor: TextEditor) {
        self.state.borrow_mut().input = Some(editor);
    }

    // ---- content ---------------------------------------------------------

    fn mutate<F: FnOnce(&mut ChatState)>(&self, f: F) {
        {
            let mut st = self.state.borrow_mut();
            f(&mut st);
            st.dirty = true;
        }
        self.redraw();
    }

    pub fn clear(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.items.clear();
            st.stream_idx = None;
            st.streamed_episode = false;
            st.scroll = 0;
            st.stick = true;
            st.dirty = true;
        }
        self.redraw();
    }

    pub fn push_user(&self, text: &str) {
        self.mutate(|st| {
            st.items.push(ChatItem::User(text.to_string()));
            st.stick = true;
        });
    }

    pub fn push_assistant(&self, text: &str) {
        self.mutate(|st| st.items.push(ChatItem::Assistant(text.to_string())));
    }

    pub fn push_notice(&self, text: &str) {
        self.mutate(|st| st.items.push(ChatItem::Notice(text.to_string())));
    }

    pub fn push_error(&self, text: &str) {
        self.mutate(|st| st.items.push(ChatItem::Error(text.to_string())));
    }

    pub fn push_divider(&self, text: &str) {
        self.mutate(|st| st.items.push(ChatItem::Divider(text.to_string())));
    }

    pub fn push_tool_done(&self, name: &str, summary: &str) {
        self.mutate(|st| {
            st.items.push(ChatItem::Tool {
                name: name.to_string(),
                summary: summary.to_string(),
                status: ToolStatus::Done,
            });
        });
    }

    pub fn push_tool(&self, name: &str, summary: &str) {
        self.mutate(|st| {
            st.items.push(ChatItem::Tool {
                name: name.to_string(),
                summary: summary.to_string(),
                status: ToolStatus::Running,
            });
        });
    }

    pub fn finish_tool(&self, name: &str, ok: bool, ms: u64, detail: &str) {
        self.mutate(|st| {
            if let Some(pos) = st.items.iter().rposition(|it| {
                matches!(it, ChatItem::Tool { name: n, status: ToolStatus::Running, .. } if n == name)
            }) {
                if let ChatItem::Tool { status, .. } = &mut st.items[pos] {
                    *status = if ok {
                        ToolStatus::Ok(ms)
                    } else {
                        ToolStatus::Fail(detail.to_string())
                    };
                }
            }
        });
    }

    pub fn stream_delta(&self, text: &str) {
        {
            let mut st = self.state.borrow_mut();
            st.streamed_episode = true;
            match st.stream_idx {
                Some(i) => {
                    if let Some(ChatItem::Assistant(s)) = st.items.get_mut(i) {
                        s.push_str(text);
                    }
                }
                None => {
                    st.items.push(ChatItem::Assistant(text.to_string()));
                    st.stream_idx = Some(st.items.len() - 1);
                }
            }
            st.dirty = true;
        }
        self.redraw();
    }

    pub fn end_stream(&self) {
        let mut st = self.state.borrow_mut();
        if st.stream_idx.take().is_some() {
            st.dirty = true;
            drop(st);
            self.redraw();
        }
    }

    pub fn episode_started(&self) {
        self.mutate(|st| {
            st.streamed_episode = false;
            st.stream_idx = None;
        });
    }

    pub fn streamed_this_episode(&self) -> bool {
        self.state.borrow().streamed_episode
    }

    /// Any tool still marked running becomes "done" (used at episode end).
    pub fn settle_running_tools(&self) {
        let has_running = self.state.borrow().items.iter().any(|it| {
            matches!(
                it,
                ChatItem::Tool {
                    status: ToolStatus::Running,
                    ..
                }
            )
        });
        if has_running {
            self.mutate(|st| {
                for it in &mut st.items {
                    if let ChatItem::Tool { status, .. } = it {
                        if matches!(status, ToolStatus::Running) {
                            *status = ToolStatus::Done;
                        }
                    }
                }
            });
        }
    }

    // ---- slash menu ------------------------------------------------------

    pub fn update_menu(&self, text: &str) {
        let mut st = self.state.borrow_mut();
        let open = text.starts_with('/') && !text.chars().any(|c| c.is_whitespace());
        let items: Vec<(String, String)> = if open {
            st.commands
                .iter()
                .filter(|(cmd, _)| cmd.starts_with(text))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        if items.is_empty() || (items.len() == 1 && items[0].0 == text) {
            let was_open = st.menu.is_some();
            st.menu = None;
            st.menu_rects.clear();
            drop(st);
            if was_open {
                self.redraw();
            }
            return;
        }
        let sel = st
            .menu
            .as_ref()
            .map(|m| m.sel.min(items.len() - 1))
            .unwrap_or(0);
        st.menu = Some(SlashMenu { items, sel });
        drop(st);
        self.redraw();
    }

    pub fn menu_open(&self) -> bool {
        self.state.borrow().menu.is_some()
    }

    pub fn menu_move(&self, delta: i32) {
        {
            let mut st = self.state.borrow_mut();
            if let Some(m) = st.menu.as_mut() {
                let n = m.items.len() as i32;
                if n > 0 {
                    m.sel = ((m.sel as i32 + delta).rem_euclid(n)) as usize;
                }
            }
        }
        self.redraw();
    }

    pub fn menu_selected_cmd(&self) -> Option<String> {
        self.state
            .borrow()
            .menu
            .as_ref()
            .and_then(|m| m.items.get(m.sel).map(|(c, _)| c.trim().to_string()))
    }

    pub fn menu_pick(&self) -> Option<String> {
        let cmd = {
            let mut st = self.state.borrow_mut();
            let cmd = st
                .menu
                .as_ref()
                .and_then(|m| m.items.get(m.sel).map(|(c, _)| c.trim().to_string()));
            st.menu = None;
            st.menu_rects.clear();
            cmd
        };
        if cmd.is_some() {
            self.redraw();
        }
        cmd
    }

    pub fn menu_hide(&self) {
        let was = {
            let mut st = self.state.borrow_mut();
            let was = st.menu.is_some();
            st.menu = None;
            st.menu_rects.clear();
            was
        };
        if was {
            self.redraw();
        }
    }
}
