//! The input field: text, cursor and history.

use super::screen::char_width;

#[derive(Default)]
pub struct Input {
    chars: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    /// Position in the history while browsing it.
    recalled: Option<usize>,
}

impl Input {
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        self.chars = text.chars().collect();
        self.cursor = self.chars.len();
        self.recalled = None;
    }

    /// Empties the field and returns its text, which joins the history.
    pub fn take(&mut self) -> String {
        let text = self.text().trim().to_string();
        self.set("");
        if !text.is_empty() && self.history.last() != Some(&text) {
            self.history.push(text.clone());
        }
        text
    }

    pub fn insert(&mut self, text: &str) {
        for c in text.chars() {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }

    pub fn delete_word(&mut self) {
        let end = self.cursor;
        self.word_left();
        self.chars.drain(self.cursor..end);
    }

    pub fn delete_to_start(&mut self) {
        let end = self.cursor;
        self.home();
        self.chars.drain(self.cursor..end);
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.chars.len());
    }

    pub fn word_left(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        while self.cursor > 0 && !self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
    }

    pub fn word_right(&mut self) {
        let len = self.chars.len();
        while self.cursor < len && self.chars[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        while self.cursor < len && !self.chars[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
    }

    /// Start of the current line.
    pub fn home(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1] != '\n' {
            self.cursor -= 1;
        }
    }

    /// End of the current line.
    pub fn end(&mut self) {
        while self.cursor < self.chars.len() && self.chars[self.cursor] != '\n' {
            self.cursor += 1;
        }
    }

    /// Moves to the line above or below; false if there is none.
    pub fn vertical(&mut self, down: bool) -> bool {
        let before = self.cursor;
        self.home();
        let column = before - self.cursor;
        if down {
            self.end();
            if self.cursor == self.chars.len() {
                self.cursor = before;
                return false;
            }
            self.cursor += 1;
        } else {
            if self.cursor == 0 {
                self.cursor = before;
                return false;
            }
            self.cursor -= 1;
            self.home();
        }
        let start = self.cursor;
        self.end();
        self.cursor = self.cursor.min(start + column);
        true
    }

    /// Replaces the text with an older or newer entry of the history.
    pub fn recall(&mut self, older: bool) {
        let len = self.history.len();
        let next = match self.recalled {
            None if older => len.checked_sub(1),
            Some(i) if older => Some(i.saturating_sub(1)),
            Some(i) if i + 1 < len => Some(i + 1),
            _ => None,
        };
        if next.is_some() || self.recalled.is_some() {
            let text = next.map(|i| self.history[i].clone()).unwrap_or_default();
            self.set(&text);
            self.recalled = next;
        }
    }

    /// The text broken into lines of `width` columns, and the cursor as
    /// column and line.
    pub fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let mut lines = vec![String::new()];
        let mut column = 0;
        let mut cursor = (0, 0);
        for (i, c) in self.chars.iter().enumerate() {
            let w = char_width(*c);
            // One column stays free for the cursor at the end of a line.
            if *c != '\n' && column + w >= width {
                lines.push(String::new());
                column = 0;
            }
            if i == self.cursor {
                cursor = (column, lines.len() - 1);
            }
            if *c == '\n' {
                lines.push(String::new());
                column = 0;
            } else {
                lines.last_mut().unwrap().push(*c);
                column += w;
            }
        }
        if self.cursor == self.chars.len() {
            cursor = (column, lines.len() - 1);
        }
        (lines, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_at_the_cursor() {
        let mut i = Input::default();
        i.insert("eins zwei drei");
        i.delete_word();
        i.word_left();
        i.insert("und ");
        assert_eq!(i.text(), "eins und zwei ");
        i.delete_to_start();
        i.delete();
        i.right();
        i.backspace();
        assert_eq!(i.text(), "ei ");
    }

    #[test]
    fn moves_between_lines() {
        let mut i = Input::default();
        i.insert("lang genug\nab\nlang genug");
        assert!(!i.vertical(true));
        assert!(i.vertical(false));
        i.insert("|");
        assert_eq!(i.text(), "lang genug\nab|\nlang genug");
        assert!(i.vertical(false));
        assert!(!i.vertical(false));
        i.insert("|");
        assert_eq!(i.text(), "lan|g genug\nab|\nlang genug");
    }

    #[test]
    fn browses_the_history() {
        let mut i = Input::default();
        i.recall(true);
        assert!(i.is_empty());
        for text in ["a", "b", "b"] {
            i.set(text);
            i.take();
        }
        i.recall(true);
        assert_eq!(i.text(), "b");
        i.recall(true);
        i.recall(true);
        assert_eq!(i.text(), "a");
        i.recall(false);
        assert_eq!(i.text(), "b");
        i.recall(false);
        assert_eq!(i.text(), "");
    }

    #[test]
    fn lays_out_lines_and_cursor() {
        let mut i = Input::default();
        i.insert("abcdef\nx");
        let (lines, cursor) = i.layout(5);
        assert_eq!(lines, ["abcd", "ef", "x"]);
        assert_eq!(cursor, (1, 2));
        i.home();
        i.left();
        assert_eq!(i.layout(5).1, (2, 1));
        i.home();
        assert_eq!(i.layout(5).1, (0, 0));
    }
}
