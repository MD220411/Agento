//! Turns the state of the interface into rows of text. Nothing here touches
//! the terminal.
//!
//! Every color has one meaning: white text, cyan controls, magenta human
//! input, blue reading and lines, orange file changes, yellow commands and
//! work in progress, green success, red failure.

use super::screen::{char_width, clean, fit, fit_row, row_width, span, width, Ink, Row, Span};
use super::{App, Item, Link, Phase, State, View, COMMANDS};
use crate::model::{prose, Args};
use crate::worker::Stats;
use std::time::Duration;

/// A tool call as shown in the history.
pub struct Call {
    pub name: String,
    pub args: Args,
    pub result: Option<(String, Duration)>,
}

const MAX_INPUT: usize = 6;
const MAX_MENU: usize = 10;
/// Rows of a change or output shown without details.
const BRIEF: usize = 8;
const DETAILED: usize = 400;

static BLANK: Row = Vec::new();

/// All rows of the screen and the cursor position.
pub fn frame(app: &mut App, width: usize, height: usize) -> (Vec<Row>, (usize, usize)) {
    if width < 30 || height < 10 {
        let mut rows = vec![Row::new(); height];
        if let Some(first) = rows.first_mut() {
            *first = fit_row(&[span("Fenster zu klein", Ink::Yellow)], width);
        }
        return (rows, (0, 0));
    }

    let (input, (x, y)) = app.input.layout(width - 3);
    let shown = input.len().min(MAX_INPUT).min(height - 8);
    let skipped = (y + 1).saturating_sub(shown);
    let menu = menu(app, width, (height - 8 - shown).min(MAX_MENU));
    // Air above the status line, unless every row counts.
    let gap = usize::from(height >= 16);
    let body_height = height - 5 - gap - shown - menu.len();

    let body = body(app, width, body_height);
    let below = app.pane().below();
    let mut rows = vec![header(app, width), rule(width, 0)];
    rows.extend(body);
    rows.resize(rows.len() + gap, Row::new());
    rows.extend(menu);
    rows.push(status(app, width));
    rows.push(rule(width, below));
    let cursor = (3 + x, rows.len() + y - skipped);
    if app.input.is_empty() {
        let hint = fit("Was soll Agento tun?", width - 3);
        rows.push(vec![
            span(" › ", Ink::Magenta).bold(),
            span(hint, Ink::Blue),
        ]);
    } else {
        for (i, line) in input.into_iter().enumerate().skip(skipped).take(shown) {
            let head = if i == 0 { " › " } else { "   " };
            rows.push(vec![
                span(head, Ink::Magenta).bold(),
                span(line, Ink::White),
            ]);
        }
    }
    rows.push(hints(app, width));
    (rows, cursor)
}

fn header(app: &App, columns: usize) -> Row {
    let mut left = vec![span(" AGENTO ", Ink::Cyan).bold()];
    for view in View::ALL {
        let count = match view {
            View::Changes => app.changes.files,
            View::Tasks => app.tasks.len(),
            _ => 0,
        };
        let label = if count > 0 {
            format!(" {} {count} ", view.title())
        } else {
            format!(" {} ", view.title())
        };
        left.push(if view == app.view {
            span(label, Ink::Cyan).inverted()
        } else {
            span(label, Ink::White)
        });
    }
    let mut right = vec![span(format!("{}  ", app.project), Ink::White).bold()];
    if !app.changes.branch.is_empty() {
        right.push(span(format!("{}  ", app.changes.branch), Ink::Blue));
    }
    if let Link::Ready(model) = &app.link {
        right.push(span(format!("{} ", model.name()), Ink::Cyan));
    }
    spread(left, right, columns)
}

/// Places one row at the left edge and one at the right. The right one loses
/// its leading parts if space is short.
fn spread(left: Row, mut right: Row, columns: usize) -> Row {
    let mut row = fit_row(&left, columns);
    let free = columns - row_width(&row);
    while !right.is_empty() && row_width(&right) + 2 > free {
        right.remove(0);
    }
    row.push(span(
        " ".repeat(free - row_width(&right).min(free)),
        Ink::White,
    ));
    row.extend(right);
    row
}

fn rule(columns: usize, below: usize) -> Row {
    if below == 0 {
        return vec![span("─".repeat(columns), Ink::Blue)];
    }
    let note = format!(" ↓ {below} Zeilen ");
    let line = columns.saturating_sub(width(&note) + 2);
    vec![
        span("─".repeat(line), Ink::Blue),
        span(note, Ink::Yellow),
        span("──", Ink::Blue),
    ]
}

fn status(app: &App, columns: usize) -> Row {
    let waiting = app.waiting();
    let mut left = match (&app.running, &app.link) {
        (Some(run), _) => {
            // One bright dot wanders while work is going on.
            let frame = (run.started.elapsed().as_millis() / 250 % 3) as usize;
            let dots: String = (0..3).map(|i| if i == frame { '●' } else { '○' }).collect();
            vec![
                span(format!(" {dots} "), Ink::Yellow).bold(),
                span(
                    format!(
                        "Schritt {}/{}  {}  ",
                        run.step,
                        app.limits.steps,
                        seconds(run.started.elapsed())
                    ),
                    Ink::White,
                ),
                span(phase(&run.phase), Ink::Yellow),
            ]
        }
        (None, Link::Connecting) => vec![span(
            format!(" ○ verbinde mit {}", app.endpoint.url),
            Ink::Yellow,
        )],
        (None, Link::Lost(error)) => vec![span(
            format!(" ● {} – Agento versucht es weiter", clean(error)),
            Ink::Red,
        )],
        (None, Link::Ready(_)) if app.held && waiting > 0 => {
            vec![span(" ● angehalten – Enter setzt fort", Ink::Orange)]
        }
        (None, Link::Ready(_)) => vec![span(" ● bereit", Ink::Green)],
    };
    if waiting > 0 {
        left.insert(1, span(format!("  {waiting} wartend  "), Ink::Blue));
    }

    let mut right = Row::new();
    if app.speed > 0.0 {
        right.push(span(format!("{:.0} Tok/s  ", app.speed), Ink::White));
    }
    if let (Link::Ready(model), true) = (&app.link, app.used > 0) {
        right.extend(gauge(app.used as usize, model.context()));
    }
    // The state matters more than the figures.
    let mut row = spread(fit_row(&left, columns), right, columns);
    row.retain(|s| !s.text.is_empty());
    row
}

/// How full the context window is.
fn gauge(used: usize, total: usize) -> Row {
    let percent = (used * 100 / total.max(1)).min(100);
    let filled = percent.div_ceil(10);
    let ink = match percent {
        0..=74 => Ink::Cyan,
        75..=89 => Ink::Orange,
        _ => Ink::Red,
    };
    vec![
        span("Kontext ", Ink::White),
        span("━".repeat(filled), ink),
        span("─".repeat(10 - filled), Ink::Blue),
        span(format!(" {percent} % "), ink),
    ]
}

fn phase(phase: &Phase) -> String {
    match phase {
        Phase::Reading => "liest den Kontext".into(),
        Phase::Thinking => "denkt".into(),
        Phase::Answering => "antwortet".into(),
        Phase::Drafting(name, size) => match &**name {
            "write" | "edit" => format!("schreibt Code  {} Zeichen", number(*size as u64)),
            "done" => "fasst zusammen".into(),
            _ => "wählt das nächste Werkzeug".into(),
        },
        Phase::Tool(text) => text.clone(),
    }
}

fn hints(app: &App, columns: usize) -> Row {
    let enter = if app.running.is_some() {
        "einreihen"
    } else {
        "senden"
    };
    let mut pairs = vec![("Enter", enter)];
    if app.running.is_some() {
        pairs.push(("Esc", "abbrechen"));
    }
    pairs.extend([
        ("/", "Befehle"),
        ("Tab", "Ansicht"),
        ("↑↓", "blättern"),
        ("Strg+O", if app.detail { "weniger" } else { "Details" }),
    ]);
    if app.running.is_none() {
        pairs.push(("Strg+C", "beenden"));
    }
    let mut row = vec![span(" ", Ink::White)];
    for (key, about) in pairs {
        let part = [
            span(key, Ink::Cyan).bold(),
            span(format!(" {about}  "), Ink::White),
        ];
        if row_width(&row) + row_width(&part) > columns {
            break;
        }
        row.extend(part);
    }
    row
}

fn menu(app: &App, columns: usize, height: usize) -> Vec<Row> {
    let entries = app.menu();
    let first = (app.selected + 1).saturating_sub(height);
    let name_width = entries.iter().map(|(n, _)| width(n)).max().unwrap_or(0);
    entries
        .iter()
        .enumerate()
        .skip(first)
        .take(height)
        .map(|(i, (name, about))| {
            let pad = " ".repeat(name_width - width(name));
            let name = span(format!(" {name}{pad} "), Ink::Cyan);
            let name = if i == app.selected {
                name.inverted()
            } else {
                name
            };
            let row = [
                span(" ", Ink::White),
                name,
                span(format!("  {about}"), Ink::White),
            ];
            fit_row(&row, columns)
        })
        .collect()
}

fn body(app: &mut App, columns: usize, height: usize) -> Vec<Row> {
    if app.view == View::History {
        for entry in &mut app.items {
            let key = (columns, app.detail);
            if entry.rows.as_ref().is_none_or(|(k, _)| *k != key) {
                entry.rows = Some((key, item(&entry.item, columns, app.detail)));
            }
        }
    }
    let welcome;
    let all: Vec<&Row> = match app.view {
        View::History if app.items.is_empty() => {
            welcome = start(app);
            welcome.iter().collect()
        }
        View::History => {
            let mut all: Vec<&Row> = Vec::new();
            let mut after_call = false;
            for entry in &app.items {
                let rows = entry.rows.as_ref().map_or(&[][..], |(_, rows)| rows);
                let is_call = matches!(entry.item, Item::Call(_));
                if !all.is_empty() && !rows.is_empty() && !(after_call && is_call) {
                    all.push(&BLANK);
                }
                if !rows.is_empty() {
                    after_call = is_call;
                }
                all.extend(rows);
            }
            all
        }
        View::Changes => app.changes.rows.iter().collect(),
        View::Tasks => {
            welcome = tasks(app, columns);
            welcome.iter().collect()
        }
        View::Help => {
            welcome = help();
            welcome.iter().collect()
        }
    };
    let total = all.len();
    let top = app.panes[app.view as usize].get().arrange(total, height);
    app.panes[app.view as usize].set(top);
    let mut rows: Vec<Row> = all
        .into_iter()
        .skip(top.top)
        .take(height)
        .map(|row| fit_row(row, columns))
        .collect();
    rows.resize(height, Row::new());
    rows
}

fn start(app: &App) -> Vec<Row> {
    let line = |key: &str, about: &str| {
        vec![
            span(format!("   {key:<8}"), Ink::Cyan).bold(),
            span(about, Ink::White),
        ]
    };
    vec![
        Row::new(),
        vec![
            span("   Agento ", Ink::Cyan).bold(),
            span(env!("CARGO_PKG_VERSION"), Ink::White),
        ],
        vec![span(
            format!("   {}", clean(&app.root.display().to_string())),
            Ink::Blue,
        )],
        Row::new(),
        vec![span(
            "   Beschreibe eine Aufgabe oder stelle eine Frage zum Projekt.",
            Ink::White,
        )],
        Row::new(),
        line("/", "Befehle anzeigen"),
        line(
            "Tab",
            "zwischen Verlauf, Änderungen, Aufgaben und Hilfe wechseln",
        ),
        line("Esc", "laufende Arbeit abbrechen"),
    ]
}

fn tasks(app: &App, columns: usize) -> Vec<Row> {
    if app.tasks.is_empty() {
        return vec![vec![span(" Noch keine Aufgaben.", Ink::White)]];
    }
    let mut rows = Vec::new();
    for (i, task) in app.tasks.iter().enumerate() {
        let (mark, word, ink) = match task.state {
            State::Waiting => ("○", "wartet", Ink::Blue),
            State::Running => ("●", "läuft", Ink::Yellow),
            State::Done => ("✓", "fertig", Ink::Green),
            State::Failed => ("✗", "Fehler", Ink::Red),
            State::Cancelled => ("✗", "abgebrochen", Ink::Orange),
        };
        let mut row = vec![
            span(format!(" {mark} {word:<12}"), ink).bold(),
            span(format!("{:>2}  ", i + 1), Ink::Cyan),
        ];
        let figures = task
            .figures
            .as_ref()
            .map_or(String::new(), |(s, d)| format!("  {}", figures(s, *d)));
        let free = columns.saturating_sub(row_width(&row) + width(&figures) + 1);
        let text = clean(task.text.lines().next().unwrap_or(""));
        let text = fit(&text, free);
        let pad = " ".repeat(free - width(&text));
        row.push(span(text + &pad, Ink::White));
        row.push(span(figures, ink));
        rows.push(row);
    }
    rows
}

fn help() -> Vec<Row> {
    let title = |text: &str| vec![span(format!(" {text}"), Ink::White).bold()];
    let line = |key: &str, about: &str| {
        vec![
            span(format!("   {key:<18}"), Ink::Cyan).bold(),
            span(about, Ink::White),
        ]
    };
    let mut rows = vec![title("Tasten")];
    rows.extend(
        [
            ("Enter", "Aufgabe senden; während der Arbeit: einreihen"),
            ("Alt+Enter, Strg+J", "neue Zeile"),
            ("Esc", "laufende Arbeit abbrechen, sonst Eingabe leeren"),
            ("Tab, Umschalt+Tab", "Ansicht wechseln, im Menü: übernehmen"),
            ("↑ ↓, Mausrad", "blättern, im Menü: auswählen"),
            ("Bild↑ Bild↓", "seitenweise blättern"),
            ("Strg+Pos1, +Ende", "zum Anfang, zum Ende"),
            ("Strg+P, Strg+N", "frühere und spätere Eingaben"),
            ("Strg+O", "alle Details: Ausgaben, Gedanken des Modells"),
            (
                "Strg+W, Strg+U",
                "Wort löschen, Zeile bis zum Cursor löschen",
            ),
            ("Strg+C", "abbrechen, Eingabe leeren, beenden"),
        ]
        .map(|(key, about)| line(key, about)),
    );
    rows.extend([Row::new(), title("Befehle")]);
    rows.extend(COMMANDS.iter().map(|(name, args, about)| {
        let name = format!("/{name} {args}");
        line(name.trim_end(), about)
    }));
    rows.extend([Row::new(), title("Farben")]);
    rows.extend(
        [
            (Ink::Magenta, "deine Eingaben"),
            (Ink::Blue, "lesen und suchen"),
            (Ink::Orange, "Dateien schreiben und ändern"),
            (Ink::Yellow, "Befehle und laufende Arbeit"),
            (Ink::Green, "Erfolg und neue Zeilen"),
            (Ink::Red, "Fehler und entfernte Zeilen"),
            (Ink::Cyan, "Bedienung und Code im Text"),
        ]
        .map(|(ink, about)| {
            vec![
                span("   ", Ink::White),
                span("    ", ink).inverted(),
                span(format!("  {about}"), Ink::White),
            ]
        }),
    );
    rows
}

pub fn item(item: &Item, columns: usize, detail: bool) -> Vec<Row> {
    match item {
        Item::User(text) => {
            let bar = || span(" ▌ ", Ink::Magenta);
            let lines = clean(text);
            let rows = lines
                .lines()
                .flat_map(|l| wrap(&[span(l, Ink::White).bold()], columns - 4))
                .collect();
            indent(rows, bar(), bar())
        }
        Item::Thought(text) if detail => {
            let bar = || span(" ┆ ", Ink::Cyan);
            let text = clean(text.trim());
            let rows = text
                .lines()
                .flat_map(|l| wrap(&[span(l, Ink::Cyan)], columns - 4))
                .collect();
            indent(rows, bar(), bar())
        }
        Item::Thought(_) => Vec::new(),
        Item::Text(text) => {
            let text = prose(text);
            if text.is_empty() {
                return Vec::new();
            }
            let space = || span("   ", Ink::White);
            indent(markdown(text, columns - 4), space(), space())
        }
        Item::Call(call) => self::call(call, columns, detail),
        Item::End {
            state,
            text,
            stats,
            elapsed,
        } => {
            let (title, ink) = match state {
                State::Done => (" ✓ Fertig", Ink::Green),
                State::Cancelled => (" ✗ Abgebrochen", Ink::Orange),
                _ => (" ✗ Fehler", Ink::Red),
            };
            let mut rows = vec![vec![
                span(title, ink).bold(),
                span(format!("  {}", figures(stats, *elapsed)), ink),
            ]];
            if !text.trim().is_empty() {
                let space = || span("   ", Ink::White);
                rows.extend(indent(markdown(text.trim(), columns - 4), space(), space()));
            }
            rows
        }
        Item::Note(text, ink) => {
            let rows = clean(text)
                .lines()
                .flat_map(|l| wrap(&[span(l, *ink)], columns - 4))
                .collect();
            indent(rows, span(" ● ", *ink), span("   ", *ink))
        }
    }
}

fn verb(name: &str) -> (&str, Ink) {
    match name {
        "read" => ("lesen", Ink::Blue),
        "search" => ("suchen", Ink::Blue),
        "write" => ("schreiben", Ink::Orange),
        "edit" => ("ändern", Ink::Orange),
        "shell" => ("ausführen", Ink::Yellow),
        other => (other, Ink::Red),
    }
}

/// A call in a few words, for the status line.
pub fn describe(name: &str, args: &Args) -> String {
    format!("{} {}", verb(name).0, target(name, args))
}

fn target(name: &str, args: &Args) -> String {
    let Ok(args) = args else {
        return "ungültiger Aufruf".into();
    };
    let get = |key: &str| args[key].as_str().unwrap_or("");
    let text = match name {
        "search" if get("path").is_empty() => get("pattern").to_string(),
        "search" => format!("{}  in {}", get("pattern"), get("path")),
        "shell" => {
            let mut lines = get("command").trim().lines();
            let first = lines.next().unwrap_or("").to_string();
            let more = lines.count();
            if more > 0 {
                format!("{first} … +{more} Zeilen")
            } else {
                first
            }
        }
        _ => get("path").to_string(),
    };
    clean(&text).replace('\n', " ")
}

pub fn call(call: &Call, columns: usize, detail: bool) -> Vec<Row> {
    let (verb, ink) = verb(&call.name);
    let head = span(format!("   {verb:<10} "), ink).bold();
    let empty = serde_json::Value::Null;
    let args = call.args.as_ref().unwrap_or(&empty);
    let get = |key: &str| args[key].as_str().unwrap_or("");
    let output = call.result.as_ref().map_or("", |(output, _)| output);
    let failed = output.starts_with("error:");
    let code = output
        .strip_prefix("exit code ")
        .and_then(|rest| rest.lines().next())
        .filter(|code| *code != "0");

    let diff = match &*call.name {
        _ if failed => Vec::new(),
        "edit" => changes(get("old"), get("new")),
        "write" => changes("", get("content")),
        _ => Vec::new(),
    };
    let mut tail = Row::new();
    for (sign, ink) in [('+', Ink::Green), ('−', Ink::Red)] {
        let count = diff.iter().filter(|(s, _)| *s == sign).count();
        if count > 0 {
            tail.push(span(format!("  {sign}{count}"), ink));
        }
    }
    if let Some((_, elapsed)) = call.result.as_ref().filter(|(_, d)| d.as_secs() >= 1) {
        tail.push(span(format!("  {}", seconds(*elapsed)), Ink::Yellow));
    }
    if failed {
        tail.push(span("  ✗", Ink::Red).bold());
    } else if let Some(code) = code {
        tail.push(span(format!("  ✗ Code {code}"), Ink::Red).bold());
    }
    let free = columns.saturating_sub(width(&head.text) + row_width(&tail) + 1);
    let target = span(fit(&target(&call.name, &call.args), free), Ink::White);
    let mut rows = vec![vec![head, target]];
    rows[0].extend(tail);

    let limit = if detail { DETAILED } else { BRIEF };
    if call.name == "edit" || (call.name == "write" && detail) {
        let diff = diff.iter().map(|(sign, line)| {
            let ink = if *sign == '+' { Ink::Green } else { Ink::Red };
            vec![span(format!("     {sign} {}", clean(line)), ink)]
        });
        push_limited(&mut rows, diff.collect(), limit, false);
    }
    let bar = |ink| span("   │ ", ink);
    if failed {
        let text = clean(output.trim_start_matches("error:").trim());
        let lines = text.lines().map(|l| vec![bar(Ink::Red), span(l, Ink::Red)]);
        push_limited(
            &mut rows,
            lines.collect(),
            if detail { limit } else { 3 },
            false,
        );
    } else if detail && call.name != "write" && call.name != "edit" {
        if call.name == "shell" && get("command").trim().contains('\n') {
            let command = clean(get("command").trim());
            let lines = command
                .lines()
                .map(|l| vec![bar(Ink::Yellow), span(l, Ink::Yellow)]);
            push_limited(&mut rows, lines.collect(), limit, false);
        }
        let text = clean(output);
        let lines = text.lines().map(|l| vec![bar(ink), span(l, Ink::White)]);
        push_limited(&mut rows, lines.collect(), limit, false);
    } else if code.is_some() {
        // The last lines usually say what went wrong.
        let text = clean(output);
        let lines = text.lines().skip(1).filter(|l| !l.trim().is_empty());
        let lines = lines.map(|l| vec![bar(Ink::Red), span(l, Ink::White)]);
        push_limited(&mut rows, lines.collect(), 4, true);
    }
    rows
}

/// Appends at most `limit` rows, from the start or the end, and says how
/// many are missing.
fn push_limited(rows: &mut Vec<Row>, mut more: Vec<Row>, limit: usize, end: bool) {
    let hidden = more.len().saturating_sub(limit);
    if end {
        more.drain(..hidden);
        rows.extend(more);
        return;
    }
    more.truncate(limit);
    rows.extend(more);
    if hidden > 0 {
        rows.push(vec![span(
            format!("     … {hidden} weitere Zeilen"),
            Ink::Blue,
        )]);
    }
}

/// Removed and added lines between two texts, without the lines they share
/// at the start and end.
fn changes<'a>(old: &'a str, new: &'a str) -> Vec<(char, &'a str)> {
    let mut old: Vec<&str> = old.lines().collect();
    let mut new: Vec<&str> = new.lines().collect();
    let same = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    old.drain(..same);
    new.drain(..same);
    while old.last().is_some() && old.last() == new.last() {
        old.pop();
        new.pop();
    }
    let old = old.into_iter().map(|l| ('−', l));
    old.chain(new.into_iter().map(|l| ('+', l))).collect()
}

/// Breaks a row into rows of at most `columns`, at spaces where possible.
pub fn wrap(row: &[Span], columns: usize) -> Vec<Row> {
    let columns = columns.max(1);
    let cells: Vec<(char, usize)> = row
        .iter()
        .enumerate()
        .flat_map(|(i, s)| s.text.chars().map(move |c| (c, i)))
        .collect();
    let mut rows = Vec::new();
    let mut start = 0;
    while start < cells.len() {
        let (mut end, mut used, mut space, mut word) = (start, 0, None, false);
        while end < cells.len() {
            used += char_width(cells[end].0);
            if used > columns {
                break;
            }
            if cells[end].0 != ' ' {
                word = true;
            } else if word {
                space = Some(end);
            }
            end += 1;
        }
        let (cut, next) = match space {
            _ if end == cells.len() => (end, end),
            _ if cells[end].0 == ' ' => (end, end + 1),
            Some(space) => (space, space + 1),
            None => (end.max(start + 1), end.max(start + 1)),
        };
        let mut part: Row = Vec::new();
        let mut current = usize::MAX;
        for (c, i) in &cells[start..cut] {
            if *i != current {
                current = *i;
                part.push(Span {
                    text: String::new(),
                    ..row[*i].clone()
                });
            }
            part.last_mut().unwrap().text.push(*c);
        }
        rows.push(part);
        start = next;
    }
    if rows.is_empty() {
        rows.push(Row::new());
    }
    rows
}

/// Puts `head` before the first row and `tail` before the others.
fn indent(rows: Vec<Row>, head: Span, tail: Span) -> Vec<Row> {
    rows.into_iter()
        .enumerate()
        .map(|(i, mut row)| {
            row.insert(0, if i == 0 { head.clone() } else { tail.clone() });
            row
        })
        .collect()
}

/// The few parts of Markdown that models use in short texts.
fn markdown(text: &str, columns: usize) -> Vec<Row> {
    let text = clean(text);
    let mut rows = Vec::new();
    let mut code = false;
    for line in text.lines() {
        let content = line.trim_start();
        let depth = line.len() - content.len();
        if content.starts_with("```") {
            code = !code;
            continue;
        }
        if code {
            rows.extend(wrap(&[span(format!("  {line}"), Ink::Cyan)], columns));
            continue;
        }
        let title = content.trim_start_matches('#');
        if title.len() < content.len() && title.starts_with(' ') {
            let title = title.trim().replace("**", "");
            rows.extend(wrap(&[span(title, Ink::White).bold()], columns));
            continue;
        }
        let bullet = content
            .strip_prefix("- ")
            .or_else(|| content.strip_prefix("* "));
        let (head, rest) = match bullet {
            Some(rest) => (format!("{}• ", " ".repeat(depth)), rest),
            None => (" ".repeat(depth), content),
        };
        let tail = " ".repeat(width(&head));
        let body = wrap(&inline(rest), columns.saturating_sub(width(&head)));
        rows.extend(indent(body, span(head, Ink::Cyan), span(tail, Ink::White)));
    }
    rows
}

/// Splits a line at `code` and **bold** marks.
fn inline(line: &str) -> Row {
    let mut row = Row::new();
    let (mut bold, mut code) = (false, false);
    let mut text = String::new();
    let mut chars = line.chars().peekable();
    loop {
        let c = chars.next();
        let toggles_bold = c == Some('*') && !code && chars.peek() == Some(&'*');
        if c.is_none() || c == Some('`') || toggles_bold {
            if !text.is_empty() {
                let part = span(
                    std::mem::take(&mut text),
                    if code { Ink::Cyan } else { Ink::White },
                );
                row.push(if bold { part.bold() } else { part });
            }
            if toggles_bold {
                chars.next();
                bold = !bold;
            } else {
                code = !code;
            }
        }
        match c {
            None => return row,
            Some('`') => {}
            Some(_) if toggles_bold => {}
            Some(c) => text.push(c),
        }
    }
}

fn figures(stats: &Stats, elapsed: Duration) -> String {
    let steps = if stats.steps == 1 {
        "Schritt"
    } else {
        "Schritte"
    };
    format!(
        "{} {steps} · {} · {} Tokens",
        stats.steps,
        seconds(elapsed),
        number(stats.completion_tokens)
    )
}

fn seconds(d: Duration) -> String {
    match d.as_secs() {
        0..=9 => format!("{:.1} s", d.as_secs_f32()).replace('.', ","),
        s @ 10..=59 => format!("{s} s"),
        s => format!("{}:{:02} min", s / 60, s % 60),
    }
}

/// A number with dots between the thousands.
fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::screen::plain;
    use super::*;
    use serde_json::json;

    fn text(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| plain(r)).collect()
    }

    #[test]
    fn wraps_at_spaces_and_keeps_styles() {
        let row = [span("eins ", Ink::Red), span("zwei drei", Ink::Blue)];
        let rows = wrap(&row, 9);
        assert_eq!(text(&rows), ["eins zwei", "drei"]);
        assert_eq!(rows[0][1].ink, Ink::Blue);
        assert_eq!(
            text(&wrap(&[span("abcdefg", Ink::Red)], 3)),
            ["abc", "def", "g"]
        );
        assert_eq!(
            text(&wrap(&[span("    abcdef", Ink::Red)], 6)),
            ["    ab", "cdef"]
        );
        assert_eq!(wrap(&[], 5).len(), 1);
    }

    #[test]
    fn renders_markdown() {
        let rows = markdown("# Titel\n- **fett** und `x*y`\n```rs\nlet a;\n```", 12);
        assert_eq!(text(&rows), ["Titel", "• fett und", "  x*y", "  let a;"]);
        assert!(rows[0][0].bold && rows[1][1].bold);
        assert_eq!(rows[2][1].ink, Ink::Cyan);
    }

    #[test]
    fn shows_edits_as_changes() {
        let mut edit = Call {
            name: "edit".into(),
            args: Ok(json!({ "path": "a.rs", "old": "a\nb\nc", "new": "a\nx\ny\nc" })),
            result: Some(("edited a.rs".into(), Duration::ZERO)),
        };
        let rows = text(&call(&edit, 60, false));
        assert_eq!(rows[0], "   ändern     a.rs  +2  −1");
        assert_eq!(rows[1..], ["     − b", "     + x", "     + y"]);

        edit.result = Some(("error: `old` not found".into(), Duration::ZERO));
        let rows = text(&call(&edit, 60, false));
        assert_eq!(rows[0], "   ändern     a.rs  ✗");
        assert_eq!(rows[1], "   │ `old` not found");
    }

    #[test]
    fn shows_the_end_of_failed_commands() {
        let output = format!("exit code 1\n{}boom\n", "line\n".repeat(20));
        let shell = Call {
            name: "shell".into(),
            args: Ok(json!({ "command": "make\ntest" })),
            result: Some((output, Duration::from_millis(2400))),
        };
        let rows = text(&call(&shell, 60, false));
        assert_eq!(rows[0], "   ausführen  make … +1 Zeilen  2,4 s  ✗ Code 1");
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[4], "   │ boom");
        assert!(call(&shell, 60, true).len() > 22);
    }

    #[test]
    fn formats_figures() {
        assert_eq!(number(1234567), "1.234.567");
        assert_eq!(number(12), "12");
        assert_eq!(seconds(Duration::from_millis(1260)), "1,3 s");
        assert_eq!(seconds(Duration::from_secs(95)), "1:35 min");
        assert_eq!(text(&[gauge(330, 1000)]), ["Kontext ━━━━────── 33 % "]);
    }
}
