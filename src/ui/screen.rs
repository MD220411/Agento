//! Colors, styled rows and the terminal they are drawn on.

use crossterm::terminal;
use std::io::{self, IsTerminal, Write};
use unicode_width::UnicodeWidthChar;

/// The only colors in use, taken from the picture of the mouse: its fur and
/// ears, the light behind it and the glow of its cigarette. They come from
/// the fixed part of the 256-color palette, so no terminal theme turns them
/// into something else. There is deliberately no gray.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Ink {
    Black = 16,
    Green = 150,
    Copper = 173,
    Tan = 180,
    Red = 203,
    Orange = 208,
    Pink = 211,
    Gold = 221,
    Cream = 230,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Span {
    pub text: String,
    pub ink: Ink,
    pub paper: Ink,
    pub bold: bool,
    /// A color of its own in place of the ink, for pictures only.
    pub tone: Option<[u8; 3]>,
}

pub type Row = Vec<Span>;

pub fn span(text: impl Into<String>, ink: Ink) -> Span {
    Span {
        text: text.into(),
        ink,
        paper: Ink::Black,
        bold: false,
        tone: None,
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
        let fore = match s.tone {
            Some([r, g, b]) if full_color() => format!("38;2;{r};{g};{b}"),
            Some(rgb) => format!("38;5;{}", nearest(rgb)),
            None => format!("38;5;{}", s.ink as u8),
        };
        out += &format!("\x1b[0{bold};{fore}{back}m{}", s.text);
    }
    out + "\x1b[0m"
}

/// Whether the terminal shows any color and not just the 256 of the palette.
/// Windows does since its console understands color codes at all.
fn full_color() -> bool {
    static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FULL.get_or_init(|| {
        let named = std::env::var("COLORTERM").unwrap_or_default();
        cfg!(windows) || named.contains("truecolor") || named.contains("24bit")
    })
}

/// The closest color in the fixed part of the palette.
fn nearest(rgb: [u8; 3]) -> u8 {
    let [r, g, b] = rgb.map(|c| (u16::from(c) * 5 + 127) / 255);
    (16 + 36 * r + 6 * g + b) as u8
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
            row.push(span(" ".repeat(rest), Ink::Cream));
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
    fn fit_respects_wide_characters() {
        assert_eq!(fit("kurz", 4), "kurz");
        assert_eq!(fit("länger", 4), "län…");
        assert_eq!(fit("日本語", 5), "日本…");
        assert_eq!(fit("日本語", 4), "日…");
        assert_eq!(fit("x", 0), "");
        let row = [span("abc", Ink::Red), span("def", Ink::Tan)];
        assert_eq!(plain(&fit_row(&row, 5)), "abcd…");
    }
}
