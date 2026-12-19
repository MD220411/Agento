//! Colors, styled rows and the terminal they are drawn on.

use crossterm::terminal;
use std::io::{self, IsTerminal, Write};
use unicode_width::UnicodeWidthChar;

/// The only colors in use, each named after what it means: neutral tones
/// for text, one accent for controls, and a color each for work in progress,
/// caution, success and failure. They come from the fixed part of the
/// 256-color palette, so no terminal theme turns them into something else.
/// The aliases are the names that conversations saved by older versions use.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Ink {
    Black = 16,
    /// Lines that divide the screen.
    Faint = 238,
    /// What matters less: reading steps, figures, explanations.
    #[serde(alias = "Tan")]
    Dim = 245,
    #[serde(alias = "Cream")]
    Text = 252,
    /// Controls, the input of the user, code and changed files.
    #[serde(alias = "Orange", alias = "Pink")]
    Accent = 110,
    /// Commands and work in progress.
    #[serde(alias = "Gold")]
    Work = 179,
    /// What needs attention without being a failure.
    #[serde(alias = "Copper")]
    Warn = 173,
    #[serde(alias = "Green")]
    Good = 114,
    #[serde(alias = "Red")]
    Bad = 167,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Span {
    pub text: String,
    pub ink: Ink,
    pub paper: Ink,
    pub bold: bool,
}

pub type Row = Vec<Span>;

pub fn span(text: impl Into<String>, ink: Ink) -> Span {
    Span {
        text: text.into(),
        ink,
        paper: Ink::Black,
        bold: false,
    }
}

impl Span {
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    /// Black text on a colored background, for whatever is selected.
    pub fn inverted(mut self) -> Self {
        self.paper = self.ink;
        self.ink = Ink::Black;
        self
    }
}

pub fn char_width(c: char) -> usize {
    c.width().unwrap_or(0)
}

pub fn width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

pub fn row_width(row: &[Span]) -> usize {
    row.iter().map(|s| width(&s.text)).sum()
}

/// Cuts text to a number of columns, marking the cut.
pub fn fit(text: &str, columns: usize) -> String {
    if width(text) <= columns {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 1;
    for c in text.chars() {
        used += char_width(c);
        if used > columns {
            break;
        }
        out.push(c);
    }
    if columns > 0 {
        out.push('…');
    }
    out
}

/// Cuts a row to a number of columns.
pub fn fit_row(row: &[Span], columns: usize) -> Row {
    let mut left = columns;
    let mut out = Row::new();
    for s in row {
        if left == 0 {
            break;
        }
        let text = fit(&s.text, left);
        left = left.saturating_sub(width(&text));
        out.push(Span { text, ..s.clone() });
    }
    out
}

/// Removes what must not reach the terminal from foreign text: escape
/// sequences and control characters. Tabs become spaces.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            // Control sequences end with a character from @ to ~.
            '\x1b' => {
                if chars.next() == Some('[') {
                    let _ = chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
            }
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The row with color codes; `paper` also sets the background.
fn paint(row: &[Span], paper: bool) -> String {
    let mut out = String::new();
    for s in row {
        let bold = if s.bold { ";1" } else { "" };
        let back = if paper || s.paper != Ink::Black {
            format!(";48;5;{}", s.paper as u8)
        } else {
            String::new()
        };
        let fore = s.ink as u8;
        out += &format!("\x1b[0{bold};38;5;{fore}{back}m{}", s.text);
    }
    out + "\x1b[0m"
}

/// Prints rows to the normal terminal on stderr, without colors if it is
/// redirected.
pub fn print(rows: &[Row]) {
    let colored = io::stderr().is_terminal();
    if colored {
        enable_colors();
    }
    for row in rows {
        if colored {
            eprintln!("{}", paint(row, false));
        } else {
            eprintln!("{}", plain(row));
        }
    }
}

pub fn plain(row: &[Span]) -> String {
    row.iter().map(|s| &*s.text).collect()
}

/// The classic Windows console interprets color codes only on request.
fn enable_colors() {
    #[cfg(windows)]
    crossterm::ansi_support::supports_ansi();
}

/// Alternate screen, no line wrap, bracketed paste.
const ENTER: &str = "\x1b[?1049h\x1b[?7l\x1b[?2004h";
const LEAVE: &str = "\x1b[0m\x1b[?2004l\x1b[?7h\x1b[?25h\x1b[?1049l";

/// The terminal in full-screen mode. Dropping it restores the previous state.
pub struct Screen {
    rows: Vec<Row>,
    width: usize,
    cursor: (usize, usize),
}

impl Screen {
    pub fn open() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        enable_colors();
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            close();
            hook(info);
        }));
        write(ENTER)?;
        Ok(Screen {
            rows: Vec::new(),
            width: 0,
            cursor: (0, 0),
        })
    }

    /// Shows the rows, sending only those that changed.
    pub fn draw(&mut self, rows: Vec<Row>, width: usize, cursor: (usize, usize)) -> io::Result<()> {
        let resized = width != self.width || rows.len() != self.rows.len();
        let mut out = String::new();
        for (y, row) in rows.iter().enumerate() {
            if !resized && self.rows[y] == *row {
                continue;
            }
            let mut row = row.clone();
            let rest = width.saturating_sub(row_width(&row));
            row.push(span(" ".repeat(rest), Ink::Text));
            out += &format!("\x1b[{};1H{}", y + 1, paint(&row, true));
        }
        if out.is_empty() && cursor == self.cursor {
            return Ok(());
        }
        self.rows = rows;
        self.width = width;
        self.cursor = cursor;
        // Synchronized update: the terminal shows the frame in one piece.
        write(&format!(
            "\x1b[?2026h\x1b[?25l{out}\x1b[{};{}H\x1b[?25h\x1b[?2026l",
            cursor.1 + 1,
            cursor.0 + 1
        ))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        close();
    }
}

fn close() {
    let _ = write(LEAVE);
    let _ = terminal::disable_raw_mode();
}

fn write(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_removes_escape_sequences() {
        assert_eq!(clean("a\x1b[31mb\x1b[0m\r\n\tc\x07"), "ab\n    c");
        assert_eq!(clean("\x1b]x"), "x");
        assert_eq!(clean("\x1b["), "");
    }

    #[test]
    fn reads_the_colors_of_older_conversations() {
        let old = r#"["Cream","Tan","Orange","Pink","Gold","Copper","Green","Red"]"#;
        let inks: Vec<Ink> = serde_json::from_str(old).unwrap();
        let now = [
            Ink::Text,
            Ink::Dim,
            Ink::Accent,
            Ink::Accent,
            Ink::Work,
            Ink::Warn,
            Ink::Good,
            Ink::Bad,
        ];
        assert_eq!(inks, now);
    }

    #[test]
    fn fit_respects_wide_characters() {
        assert_eq!(fit("kurz", 4), "kurz");
        assert_eq!(fit("länger", 4), "län…");
        assert_eq!(fit("日本語", 5), "日本…");
        assert_eq!(fit("日本語", 4), "日…");
        assert_eq!(fit("x", 0), "");
        let row = [span("abc", Ink::Bad), span("def", Ink::Dim)];
        assert_eq!(plain(&fit_row(&row, 5)), "abcd…");
    }
}
