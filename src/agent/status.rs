//! OSC 7501 program-status reporter: makes cavesson visible as an agent in
//! terminal orchestrators (Herdr's agents list, herdr-core, the Herdr TUI).
//!
//! Protocol (open, observed from herdr-core and https://herdr.dev):
//! - report: `ESC ] 7501 ; state=<s>[:k=v]... ESC \`
//!   fields (all optional except state):
//!   - `state`: idle | working | done | blocked | error | clear
//!   - `kind`: permission | question | auth (blocked only)
//!   - `progress`: 0..100
//!   - `app`: agent identity, e.g. "cavesson" (orchestrators match on it)
//!   - `title`, `msg`: base64 (must be escape-code-safe ASCII)
//!   - `id`: sub-task record id (root report has none)
//! - query: `ESC ] 7501 ;? ESC \` lists the states/kinds a program supports;
//!   replying once with a `state=` report answers it.
//!
//! A report *replaces* the previous record; `state=clear` removes it. Only
//! reports that change state (or the app identity) are written, so an idle
//! chat session emits nothing after its first report.

use std::io::Write;
use std::sync::Mutex;

/// Identity reported in the `app=` field.
pub const APP_NAME: &str = "cavesson";

/// One status word a cavesson run can be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    /// Waiting for the next prompt (chat sessions between episodes).
    Idle,
    /// An episode is in flight (planning, LLM streaming or tools running).
    Working,
    /// The run finished with a final answer.
    Done,
    /// A tool needs the user's approval.
    Blocked,
    /// The run stopped with an error.
    Error,
}

impl StatusState {
    fn word(self) -> &'static str {
        match self {
            StatusState::Idle => "idle",
            StatusState::Working => "working",
            StatusState::Done => "done",
            StatusState::Blocked => "blocked",
            StatusState::Error => "error",
        }
    }
}

/// Why a [`StatusState::Blocked`] report is blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedKind {
    Permission,
    Question,
    Auth,
}

impl BlockedKind {
    fn word(self) -> &'static str {
        match self {
            BlockedKind::Permission => "permission",
            BlockedKind::Question => "question",
            BlockedKind::Auth => "auth",
        }
    }
}

/// Emits OSC 7501 status reports on stdout. Terminal orchestrators read them
/// to show cavesson's live state; plain terminals ignore the sequences.
#[derive(Default)]
pub struct StatusReporter {
    /// Last report written: `(state, kind, app)`. `None` = nothing reported.
    last: Mutex<Option<(&'static str, &'static str, String)>>,
    /// Only report when stdout is a terminal: piped output (JSON mode, tests)
    /// must stay free of escape sequences.
    enabled: bool,
}

impl StatusReporter {
    /// A reporter for the current stdout.
    pub fn new() -> Self {
        use std::io::IsTerminal;
        Self::with_enabled(std::io::stdout().is_terminal())
    }

    /// A reporter with an explicit on/off switch (embedders and tests), so the
    /// behaviour does not depend on what stdout happens to be attached to.
    pub fn with_enabled(enabled: bool) -> Self {
        Self {
            last: Mutex::new(None),
            enabled,
        }
    }

    /// Report a state change. No-op when the state (and kind/app) did not
    /// change since the last report. `title`/`msg` ride along on every report
    /// (they are display hints, not identity).
    pub fn report(
        &self,
        state: StatusState,
        kind: Option<BlockedKind>,
        app: &str,
        title: Option<&str>,
        msg: Option<&str>,
    ) {
        let mut out = std::io::stdout();
        self.report_to(&mut out, state, kind, app, title, msg);
    }

    /// [`Self::report`] against an arbitrary sink: the testable core.
    fn report_to<W: Write>(
        &self,
        out: &mut W,
        state: StatusState,
        kind: Option<BlockedKind>,
        app: &str,
        title: Option<&str>,
        msg: Option<&str>,
    ) {
        let (sw, kw) = (state.word(), kind.map(|k| k.word()).unwrap_or(""));
        {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if last
                .as_ref()
                .is_some_and(|(s, k, a)| *s == sw && *k == kw && a == app)
            {
                return;
            }
            *last = Some((sw, kw, app.to_string()));
        }
        if !self.enabled {
            return;
        }
        let report = render_report(state, kind, app, title, msg);
        let _ = out.write_all(report.as_bytes());
        let _ = out.flush();
    }

    /// Remove the reported status entirely (session closed / process done).
    pub fn clear(&self) {
        let mut out = std::io::stdout();
        self.clear_to(&mut out);
    }

    fn clear_to<W: Write>(&self, out: &mut W) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if !self.enabled {
            return;
        }
        let _ = out.write_all(CLEAR_SEQUENCE.as_bytes());
        let _ = out.flush();
    }
}

/// The OSC 7501 report for one state (without writing it):
/// `ESC ] 7501 ; state=<s>[:kind=<k>][:app=<a>][:title=<b64>][:msg=<b64>] ESC \`.
fn render_report(
    state: StatusState,
    kind: Option<BlockedKind>,
    app: &str,
    title: Option<&str>,
    msg: Option<&str>,
) -> String {
    let mut report = String::from("\x1b]7501;state=");
    report.push_str(state.word());
    if let Some(k) = kind {
        report.push_str(":kind=");
        report.push_str(k.word());
    }
    if !app.is_empty() {
        report.push_str(":app=");
        report.push_str(app);
    }
    if let Some(t) = title {
        report.push_str(":title=");
        report.push_str(&base64(t.as_bytes()));
    }
    if let Some(m) = msg {
        report.push_str(":msg=");
        report.push_str(&base64(m.as_bytes()));
    }
    report.push_str("\x1b\\");
    report
}

/// `ESC ] 7501 ; state=clear ESC \` — removes the reported status.
const CLEAR_SEQUENCE: &str = "\x1b]7501;state=clear\x1b\\";

/// Base64 (standard alphabet, padded) — the OSC 7501 encoding for `title`/`msg`
/// so payloads stay escape-code-safe ASCII.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                TABLE[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_protocol_encoding() {
        assert_eq!(base64(b"Apply?"), "QXBwbHk/");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b""), "");
    }

    #[test]
    fn render_report_uses_the_osc_7501_wire_format() {
        assert_eq!(
            render_report(StatusState::Working, None, APP_NAME, None, None),
            "\x1b]7501;state=working:app=cavesson\x1b\\"
        );
        assert_eq!(
            render_report(
                StatusState::Blocked,
                Some(BlockedKind::Permission),
                APP_NAME,
                Some("t"),
                Some("m"),
            ),
            "\x1b]7501;state=blocked:kind=permission:app=cavesson:title=dA==:msg=bQ==\x1b\\"
        );
        assert_eq!(
            render_report(StatusState::Idle, None, "", None, None),
            "\x1b]7501;state=idle\x1b\\"
        );
    }

    #[test]
    fn a_disabled_reporter_writes_nothing() {
        // `enabled` is decided by the caller (`StatusReporter::new`), so this
        // does not depend on whether `cargo test` runs in a terminal.
        let r = StatusReporter::with_enabled(false);
        let mut buf: Vec<u8> = Vec::new();
        r.report_to(&mut buf, StatusState::Working, None, APP_NAME, None, None);
        r.report_to(
            &mut buf,
            StatusState::Blocked,
            Some(BlockedKind::Permission),
            APP_NAME,
            Some("t"),
            None,
        );
        r.clear_to(&mut buf);
        assert!(
            buf.is_empty(),
            "unexpected output: {:?}",
            String::from_utf8_lossy(&buf)
        );
    }

    #[test]
    fn an_enabled_reporter_writes_each_change_once() {
        let r = StatusReporter::with_enabled(true);
        let mut buf: Vec<u8> = Vec::new();
        r.report_to(&mut buf, StatusState::Working, None, APP_NAME, None, None);
        // unchanged state: no second report
        r.report_to(&mut buf, StatusState::Working, None, APP_NAME, None, None);
        r.report_to(&mut buf, StatusState::Done, None, APP_NAME, None, None);
        r.clear_to(&mut buf);
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "\x1b]7501;state=working:app=cavesson\x1b\\\
             \x1b]7501;state=done:app=cavesson\x1b\\\
             \x1b]7501;state=clear\x1b\\"
        );
    }
}
