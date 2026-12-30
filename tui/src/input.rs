//! Multi-line text input with a cursor measured in characters.

use unicode_width::UnicodeWidthChar;

/// Multi-line text input with a cursor measured in characters.
#[derive(Debug, Default, Clone)]
pub struct Input {
    text: String,
    cursor: usize,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    pub fn set(&mut self, s: &str) {
        self.text = s.to_string();
        self.cursor = self.text.chars().count();
    }
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }
    fn byte(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }
    fn len(&self) -> usize {
        self.text.chars().count()
    }
    pub fn insert(&mut self, c: char) {
        let b = self.byte(self.cursor);
        self.text.insert(b, c);
        self.cursor += 1;
    }
    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let b = self.byte(self.cursor);
        self.text.insert_str(b, &s);
        self.cursor += s.chars().count();
    }
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let b = self.byte(self.cursor - 1);
        self.text.remove(b);
        self.cursor -= 1;
    }
    pub fn delete(&mut self) {
        if self.cursor >= self.len() {
            return;
        }
        let b = self.byte(self.cursor);
        self.text.remove(b);
    }
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }
    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }
    fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }
    /// Start index (in chars) of the line containing the cursor.
    fn line_start(&self) -> usize {
        let c = self.chars();
        let mut i = self.cursor;
        while i > 0 && c[i - 1] != '\n' {
            i -= 1;
        }
        i
    }
    fn line_end(&self) -> usize {
        let c = self.chars();
        let mut i = self.cursor;
        while i < c.len() && c[i] != '\n' {
            i += 1;
        }
        i
    }
    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }
    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }
    pub fn delete_word_back(&mut self) {
        let c = self.chars();
        let mut i = self.cursor;
        while i > 0 && c[i - 1].is_whitespace() && c[i - 1] != '\n' {
            i -= 1;
        }
        while i > 0 && !c[i - 1].is_whitespace() {
            i -= 1;
        }
        let (a, b) = (self.byte(i), self.byte(self.cursor));
        self.text.replace_range(a..b, "");
        self.cursor = i;
    }
    /// Zero-based line of the cursor and the number of lines.
    pub fn line_info(&self) -> (usize, usize) {
        let before: String = self.text.chars().take(self.cursor).collect();
        (
            before.matches('\n').count(),
            self.text.matches('\n').count() + 1,
        )
    }
    /// Move one line up/down keeping the column. Returns false at the edge.
    pub fn move_line(&mut self, up: bool) -> bool {
        let (line, total) = self.line_info();
        if (up && line == 0) || (!up && line + 1 >= total) {
            return false;
        }
        let col = self.cursor - self.line_start();
        let c = self.chars();
        if up {
            let prev_end = self.line_start() - 1; // the '\n' before this line
            let mut ps = prev_end;
            while ps > 0 && c[ps - 1] != '\n' {
                ps -= 1;
            }
            self.cursor = ps + col.min(prev_end - ps);
        } else {
            let ns = self.line_end() + 1;
            let mut ne = ns;
            while ne < c.len() && c[ne] != '\n' {
                ne += 1;
            }
            self.cursor = ns + col.min(ne - ns);
        }
        true
    }

    /// Hard-wrap into display rows; returns the rows and the cursor's
    /// (row, column) in that layout.
    pub(crate) fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(1);
        let mut rows = vec![String::new()];
        let (mut col, mut cur) = (0usize, (0usize, 0usize));
        for (i, ch) in self.text.chars().enumerate() {
            if i == self.cursor {
                cur = (rows.len() - 1, col);
            }
            if ch == '\n' {
                rows.push(String::new());
                col = 0;
                continue;
            }
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if col + w > width {
                rows.push(String::new());
                col = 0;
                if i == self.cursor {
                    cur = (rows.len() - 1, 0);
                }
            }
            rows.last_mut().unwrap().push(ch);
            col += w;
        }
        if self.cursor >= self.len() {
            if col >= width {
                rows.push(String::new());
                col = 0;
            }
            cur = (rows.len() - 1, col);
        }
        (rows, cur)
    }
}
