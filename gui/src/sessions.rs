//! Sidebar session list: a custom-drawn, scrollable list of the repository's
//! chat sessions. Clicking a row asks the app to `/resume` that session.

use crate::theme::{self, ACCENT, MUTED, PANEL, PANEL2, TEXT};
use crate::Msg;
use fltk::enums::{Event, FrameType};
use fltk::group::Group;
use fltk::prelude::*;
use fltk::{app, draw};
use std::cell::RefCell;
use std::rc::Rc;

const ROW_H: i32 = 54;
const ROW_GAP: i32 = 4;
const PAD: i32 = 4;

#[derive(Debug, Clone)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub meta: String,
}

struct State {
    rows: Vec<SessionRow>,
    active: Option<String>,
    scroll: i32,
    hover: Option<usize>,
    locked: bool,
}

#[derive(Clone)]
pub struct SessionList {
    pub group: Group,
    state: Rc<RefCell<State>>,
}

fn elide(text: &str, font: fltk::enums::Font, size: i32, max_w: i32) -> String {
    draw::set_font(font, size);
    if draw::width(text).ceil() as i32 <= max_w {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        probe.push('…');
        draw::set_font(font, size);
        if draw::width(&probe).ceil() as i32 > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn row_y(i: usize, scroll: i32) -> i32 {
    PAD + i as i32 * (ROW_H + ROW_GAP) - scroll
}

fn hit_row(state: &State, local_y: i32) -> Option<usize> {
    if state.rows.is_empty() {
        return None;
    }
    let content_h = PAD + state.rows.len() as i32 * (ROW_H + ROW_GAP) + PAD;
    let y = local_y + state.scroll;
    if y < PAD || y >= content_h - PAD {
        return None;
    }
    let rel = y - PAD;
    let idx = (rel / (ROW_H + ROW_GAP)) as usize;
    if idx < state.rows.len() && rel - (idx as i32 * (ROW_H + ROW_GAP)) < ROW_H {
        Some(idx)
    } else {
        None
    }
}

fn max_scroll(state: &State, view_h: i32) -> i32 {
    let content_h = PAD + state.rows.len() as i32 * (ROW_H + ROW_GAP) + PAD;
    (content_h - view_h).max(0)
}

fn draw_list(g: &mut Group, st: &mut State) {
    let w = g.w();
    let h = g.h();
    if w <= 0 || h <= 0 {
        return;
    }
    let ox = g.x();
    let oy = g.y();
    draw::set_draw_color(PANEL);
    draw::draw_rect_fill(ox, oy, w, h, PANEL);

    st.scroll = st.scroll.clamp(0, max_scroll(st, h));

    if st.rows.is_empty() {
        draw::set_font(theme::BODY, 13);
        draw::set_draw_color(MUTED);
        draw::draw_text("No sessions yet", ox + 12, oy + PAD + 22);
        return;
    }

    draw::push_clip(ox, oy, w, h);
    for (i, row) in st.rows.iter().enumerate() {
        let ry = oy + row_y(i, st.scroll);
        if ry + ROW_H < oy || ry > oy + h {
            continue;
        }
        let rx = ox + PAD;
        let rw = w - 2 * PAD;
        let is_active = st.active.as_deref() == Some(row.id.as_str());
        if is_active {
            draw::set_draw_color(PANEL2);
            draw::draw_rounded_rectf(rx, ry, rw, ROW_H, 8);
            draw::set_draw_color(ACCENT);
            draw::draw_rounded_rect(rx, ry, rw, ROW_H, 8);
        } else if st.hover == Some(i) && !st.locked {
            draw::set_draw_color(PANEL2);
            draw::draw_rounded_rectf(rx, ry, rw, ROW_H, 8);
        }

        let text_w = rw - 22;
        let title = elide(&row.title, theme::BODY_BOLD, 13, text_w.max(20));
        draw::set_font(theme::BODY_BOLD, 13);
        draw::set_draw_color(if st.locked { MUTED } else { TEXT });
        draw::draw_text(&title, rx + 10, ry + 21);

        let meta = elide(&row.meta, theme::BODY, 12, text_w.max(20));
        draw::set_font(theme::BODY, 12);
        draw::set_draw_color(MUTED);
        draw::draw_text(&meta, rx + 10, ry + 40);
    }
    draw::pop_clip();
}

impl SessionList {
    pub fn new(x: i32, y: i32, w: i32, h: i32, tx: app::Sender<Msg>) -> Self {
        let mut group = Group::new(x, y, w, h, None);
        group.end();
        group.set_frame(FrameType::NoBox);
        group.set_color(PANEL);
        group.super_draw(false);
        let state = Rc::new(RefCell::new(State {
            rows: Vec::new(),
            active: None,
            scroll: 0,
            hover: None,
            locked: false,
        }));

        let draw_state = state.clone();
        group.draw(move |g| {
            let mut st = draw_state.borrow_mut();
            draw_list(g, &mut st);
        });

        let ev_state = state.clone();
        group.super_handle_first(false);
        group.handle(move |g, ev| match ev {
            Event::MouseWheel => {
                let dy = app::event_dy_value();
                if dy == 0 {
                    return false;
                }
                {
                    let mut st = ev_state.borrow_mut();
                    let step = if dy.abs() > 4 { dy.signum() * 3 } else { dy };
                    let max = max_scroll(&st, g.h());
                    st.scroll = (st.scroll - step * 30).clamp(0, max);
                }
                g.redraw();
                true
            }
            Event::Move => {
                let my = app::event_y() - g.y();
                let hit = {
                    let st = ev_state.borrow();
                    hit_row(&st, my)
                };
                {
                    let mut st = ev_state.borrow_mut();
                    if st.hover != hit {
                        st.hover = hit;
                        drop(st);
                        g.redraw();
                    }
                }
                false
            }
            Event::Leave => {
                let mut st = ev_state.borrow_mut();
                if st.hover.take().is_some() {
                    drop(st);
                    g.redraw();
                }
                false
            }
            Event::Push => {
                let my = app::event_y() - g.y();
                let hit = {
                    let st = ev_state.borrow();
                    if st.locked {
                        None
                    } else {
                        hit_row(&st, my)
                    }
                };
                if let Some(i) = hit {
                    let id = {
                        let st = ev_state.borrow();
                        st.rows.get(i).map(|r| r.id.clone())
                    };
                    if let Some(id) = id {
                        if ev_state.borrow().active.as_deref() != Some(id.as_str()) {
                            tx.send(Msg::SessionClick(id));
                            return true;
                        }
                    }
                }
                false
            }
            _ => false,
        });

        Self { group, state }
    }

    pub fn set_rows(&self, rows: Vec<SessionRow>, active: Option<String>) {
        {
            let mut st = self.state.borrow_mut();
            st.rows = rows;
            st.active = active;
            st.hover = None;
            let h = self.group.h();
            st.scroll = st.scroll.clamp(0, max_scroll(&st, h));
        }
        let mut g = self.group.clone();
        g.redraw();
    }

    pub fn set_locked(&self, locked: bool) {
        {
            let mut st = self.state.borrow_mut();
            st.locked = locked;
        }
        let mut g = self.group.clone();
        g.redraw();
    }
}
