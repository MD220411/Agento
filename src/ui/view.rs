//! Turns the state of the interface into rows of text. Nothing here touches
//! the terminal.
//!
//! Every color has one meaning: cream text, orange controls, pink human
//! input, tan reading and lines, copper file changes, gold commands and
//! work in progress, green success, red failure.

use super::mascot::{wordmark, Mascot};
use super::screen::{char_width, clean, fit, fit_row, row_width, span, width, Ink, Row, Span};
use super::{App, Item, Link, Phase, State, Task, View, COMMANDS};
use crate::model::{prose, Args};
use crate::worker::{Stats, Wait};
use crate::workspace::FileChange;
use crate::{sandbox, server};
use std::time::Duration;

/// A tool call as shown in the history.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Call {
    pub name: String,
    pub args: Args,
    pub result: Option<(String, Duration)>,
}

const MAX_INPUT: usize = 6;
const MAX_MENU: usize = 10;
const MAX_QUEUE: usize = 3;
/// Rows of a change or output shown with details.
const DETAILED: usize = 400;
/// Text in wider rows is hard to read.
const READABLE: usize = 110;

/// Rows of the tasks before the current one. They are kept until the width
/// or the level of detail changes.
#[derive(Default)]
pub struct Past {
    key: (usize, bool),
    items: usize,
    rows: Vec<Row>,
}

impl Past {
    fn update(&mut self, items: &[Item], current: usize, columns: usize, detail: bool) {
        if self.key != (columns, detail) || self.items > current {
            *self = Past {
                key: (columns, detail),
                ..Past::default()
            };
        }
        if self.items < current {
            let more = &items[self.items..current];
            self.rows.extend(transcript(more, columns, detail));
            self.rows.push(Row::new());
            self.items = current;
        }
    }
}

/// All rows of the screen and the cursor position.
pub fn frame(app: &mut App, width: usize, height: usize) -> (Vec<Row>, (usize, usize)) {
    if width < 30 || height < 10 {
        let mut rows = vec![Row::new(); height];
        if let Some(first) = rows.first_mut() {
            *first = fit_row(&[span("Fenster zu klein", Ink::Gold)], width);
        }
        return (rows, (0, 0));
    }

    let (input, (x, y)) = app.input.layout(width - 3);
    let shown = input.len().min(MAX_INPUT).min(height - 8);
    let skipped = (y + 1).saturating_sub(shown);
    // Air below the body, unless every row counts.
    let gap = usize::from(height >= 16);
    let room = height - 5 - gap - shown;
    let menu = menu(app, width, (room - 2).min(MAX_MENU));
    let queue = queue(app, width, (room - menu.len() - 2).min(MAX_QUEUE));
    let body_height = room - menu.len() - queue.len();

    let body = beside_mascot(app, width, body_height);
    let below = app.pane().below();
    let mut rows = vec![header(app, width), rule(width, 0)];
    rows.extend(body);
    rows.resize(rows.len() + gap, Row::new());
    rows.extend(queue);
    rows.extend(menu);
    rows.push(rule(width, below));
    let cursor = (3 + x, rows.len() + y - skipped);
    if app.input.is_empty() {
        let hint = fit("Was soll Agento tun?", width - 3);
        rows.push(vec![span(" › ", Ink::Pink).bold(), span(hint, Ink::Tan)]);
    } else {
        for (i, line) in input.into_iter().enumerate().skip(skipped).take(shown) {
            let head = if i == 0 { " › " } else { "   " };
            rows.push(vec![span(head, Ink::Pink).bold(), span(line, Ink::Cream)]);
        }
    }
    rows.push(rule(width, 0));
    rows.push(spread(status(app), hints(app), width));
    (rows, cursor)
}

fn header(app: &App, columns: usize) -> Row {
    let mut left = vec![span(" ", Ink::Cream)];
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
            span(label, Ink::Orange).inverted()
        } else {
            span(label, Ink::Cream)
        });
        left.push(span(" ", Ink::Cream));
    }
    let mut right = vec![vec![span(format!("{}  ", app.project), Ink::Cream).bold()]];
    if !app.changes.branch.is_empty() {
        right.push(vec![span(format!("{}  ", app.changes.branch), Ink::Tan)]);
    }
    spread(left, right, columns)
}

/// Places one row at the left edge and others at the right. If space is
/// short, the first ones at the right are left out.
fn spread(left: Row, right: Vec<Row>, columns: usize) -> Row {
    let mut row = fit_row(&left, columns);
    let free = columns - row_width(&row);
    let mut first = 0;
    let mut used: usize = right.iter().map(|r| row_width(r)).sum();
    while first < right.len() && used + 2 > free {
        used -= row_width(&right[first]);
        first += 1;
    }
    row.push(span(" ".repeat(free - used), Ink::Cream));
    row.extend(right.into_iter().skip(first).flatten());
    row
}

/// Columns over which a line fades out toward an end, and its colors there
/// and in the middle.
const FADE: usize = 16;
const FAINT: [u8; 3] = [58, 40, 26];
const LINE: [u8; 3] = [215, 175, 135];

/// A line that glows in the middle and fades out toward both ends.
fn faded(columns: usize) -> Row {
    let mut row = Row::new();
    for column in 0..columns {
        let edge = column.min(columns - 1 - column);
        // In steps of two columns, so that few colors are needed.
        let share = (edge / 2 * 2).min(FADE) as f32 / FADE as f32;
        let tone = [0, 1, 2].map(|i| {
            (f32::from(FAINT[i]) + (f32::from(LINE[i]) - f32::from(FAINT[i])) * share) as u8
        });
        match row.last_mut() {
            Some(last) if last.tone == Some(tone) => last.text.push('─'),
            _ => {
                let mut new = span("─", Ink::Tan);
                new.tone = Some(tone);
                row.push(new);
            }
        }
    }
    row
}

fn rule(columns: usize, below: usize) -> Row {
    if below == 0 {
        return faded(columns);
    }
    let note = format!(" ↓ {below} Zeilen ");
    let line = columns.saturating_sub(width(&note) + FADE + 2);
    // The note takes the place of a part near the right end.
    let mut row = fit_row(&faded(columns), line);
    row.push(span(note, Ink::Gold));
    let rest = columns.saturating_sub(row_width(&row));
    let end = faded(columns);
    let mut skipped = 0;
    for part in end {
        let size = width(&part.text);
        let keep = (skipped + size).saturating_sub(columns - rest).min(size);
        skipped += size;
        if keep > 0 {
            let mut part = part;
            part.text = "─".repeat(keep);
            row.push(part);
        }
    }
    row
}

/// Columns of the gauge for the context window.
const GAUGE: usize = 8;

/// What Agento is doing, the model and how full its context window is.
fn status(app: &App) -> Row {
    let (text, ink) = state(app);
    let mut row = vec![span(format!(" ● {text}"), ink)];
    if let Link::Ready(model) = &app.link {
        let name = clean(server::title(model.name()));
        row.push(span(format!("  {name}"), Ink::Cream));
        if app.used > 0 {
            let percent = (app.used as usize * 100 / model.context().max(1)).min(100);
            let ink = match percent {
                0..=74 => Ink::Orange,
                75..=89 => Ink::Copper,
                _ => Ink::Red,
            };
            // A small gauge that fills up with the window.
            let full = (percent * GAUGE).div_ceil(100).min(GAUGE);
            row.push(span("  Kontext ", Ink::Cream));
            row.push(span("━".repeat(full), ink));
            row.push(span("─".repeat(GAUGE - full), Ink::Tan));
            row.push(span(format!(" {percent} %"), ink));
        }
        let (used, total) = model.slots().in_use();
        if total > 1 {
            row.push(span(format!("  Slots {used}/{total}"), Ink::Cream));
        }
    }
    let note = match app.tools.sandbox() {
        None => Some(("ohne Container".into(), Ink::Copper)),
        Some(sandbox) => match sandbox.state() {
            sandbox::State::Busy(text) => Some((text, Ink::Gold)),
            sandbox::State::Failed => Some(("Container fehlt".into(), Ink::Red)),
            sandbox::State::Ready if sandbox.has_network() => {
                Some(("Netzwerk an".into(), Ink::Copper))
            }
            sandbox::State::Ready => None,
        },
    };
    if let Some((text, ink)) = note {
        row.push(span(format!("  {}", clean(&text)), ink));
    }
    row
}

fn state(app: &App) -> (String, Ink) {
    match &app.link {
        _ if app.running.is_some() => ("arbeitet".into(), Ink::Gold),
        Link::Connecting => ("verbindet".into(), Ink::Gold),
        Link::Starting(since) => {
            let mut text = format!("llama.cpp startet  {}", seconds(since.elapsed()));
            // Takes so long that something may be wrong.
            if let Some(log) = app.host.log().filter(|_| since.elapsed().as_secs() >= 60) {
                text += &format!("  Protokoll: {}", log.display());
            }
            (text, Ink::Gold)
        }
        Link::Lost(_) if !app.startable().is_empty() && app.endpoint.start.is_empty() => {
            ("noch kein Modell".into(), Ink::Copper)
        }
        Link::Lost(error) => (format!("{} – versucht es weiter", clean(error)), Ink::Red),
        Link::Ready(_) if app.held && app.waiting().next().is_some() => {
            ("angehalten".into(), Ink::Copper)
        }
        Link::Ready(_) => ("bereit".into(), Ink::Green),
    }
}

/// What happens at the moment, shown below the latest step.
fn activity(app: &App) -> Option<Row> {
    let run = app.running.as_ref()?;
    let elapsed = run.started.elapsed();
    // One bright dot wanders while work is going on.
    let frame = (elapsed.as_millis() / 250 % 3) as usize;
    let dots: String = (0..3).map(|i| if i == frame { '●' } else { '○' }).collect();
    let mut figures = format!("  Schritt {} · {}", run.step, seconds(elapsed));
    if app.detail && app.speed > 0.0 {
        figures += &format!(" · {:.0} Tok/s", app.speed);
    }
    Some(vec![
        span(format!("   {dots} "), Ink::Gold).bold(),
        span(phase(&run.phase), Ink::Gold),
        span(figures, Ink::Cream),
    ])
}

fn phase(phase: &Phase) -> String {
    match phase {
        Phase::Copying => "kopiert das Projekt".into(),
        Phase::Reading => "liest den Kontext".into(),
        Phase::Thinking => "denkt".into(),
        Phase::Answering => "antwortet".into(),
        Phase::Drafting(name, size) => match &**name {
            "write" | "edit" => format!("schreibt Code, {} Zeichen", number(*size as u64)),
            "done" => "fasst zusammen".into(),
            _ => "wählt den nächsten Schritt".into(),
        },
        Phase::Tool => "führt aus".into(),
        Phase::Waiting(Wait::Model) => "wartet aufs Modell".into(),
        Phase::Waiting(Wait::Command) => "Befehl wartet".into(),
        Phase::Waiting(Wait::Server) => "wartet auf den Modellserver".into(),
    }
}

/// The keys that matter right now, the most important one last.
fn hints(app: &App) -> Vec<Row> {
    let detail = ("Strg+O", if app.detail { "weniger" } else { "Details" });
    let view = ("Tab", "Ansicht");
    let commands = ("/", "Befehle");
    let keys = if !app.menu().is_empty() {
        [("Esc", "schließen"), ("↑↓", "wählen"), ("Enter", "nehmen")]
    } else if app.running.is_some() {
        [view, detail, ("Esc", "abbrechen")]
    } else if app.held && app.waiting().next().is_some() {
        [view, commands, ("Enter", "fortsetzen")]
    } else {
        [detail, view, commands]
    };
    keys.map(|(key, about)| {
        vec![
            span(key, Ink::Orange).bold(),
            span(format!(" {about}  "), Ink::Cream),
        ]
    })
    .to_vec()
}

/// Tasks that wait for the current one or for the model.
fn queue(app: &App, columns: usize, height: usize) -> Vec<Row> {
    let waiting: Vec<&Task> = app.waiting().collect();
    let all = waiting.len() <= height;
    let shown = if all {
        waiting.len()
    } else {
        height.saturating_sub(1)
    };
    let row = |text: String| {
        let row = [span("   wartet  ", Ink::Tan).bold(), span(text, Ink::Cream)];
        fit_row(&row, columns)
    };
    let mut rows: Vec<Row> = waiting[..shown]
        .iter()
        .map(|task| row(clean(task.text.lines().next().unwrap_or(""))))
        .collect();
    if !all && height > 0 {
        rows.push(row(format!("+{} weitere", waiting.len() - shown)));
    }
    rows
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
            let name = span(format!(" {name}{pad} "), Ink::Orange);
            let name = if i == app.selected {
                name.inverted()
            } else {
                name
            };
            let row = [
                span(" ", Ink::Cream),
                name,
                span(format!("  {about}"), Ink::Cream),
            ];
            fit_row(&row, columns)
        })
        .collect()
}

/// Columns the text keeps when the mouse is shown, and the most it takes.
const BESIDE: usize = 64;
const MAX_MASCOT: usize = 56;

/// The body, with the mouse beside the history if there is room for both.
fn beside_mascot(app: &mut App, columns: usize, height: usize) -> Vec<Row> {
    let room = columns.saturating_sub(BESIDE + 2).min(MAX_MASCOT);
    let wanted = app.mascot.on && app.view == View::History;
    // Two lines of the height are for what is written below it.
    let size = Mascot::size(room, height.saturating_sub(2)).filter(|_| wanted);
    app.mascot.drawn = size.is_some();
    let Some((wide, high)) = size else {
        return body(app, columns, height);
    };
    let text = columns - wide - 2;
    let mut rows = body(app, text, height);
    app.mascot.watching = app.is_busy();
    let mut art = app.mascot.rows(wide, high);
    // A line below it says how much is left, if there is one to spare.
    if height > high + 1 {
        art.push(vec![span(" ".repeat(wide), Ink::Cream)]);
        art.push(app.mascot.caption(wide));
    }
    let top = (height - art.len()) / 2;
    for (row, art) in rows.iter_mut().skip(top).zip(art) {
        row.push(span(" ".repeat(text + 2 - row_width(row)), Ink::Cream));
        row.extend(art);
    }
    rows
}

fn body(app: &mut App, columns: usize, height: usize) -> Vec<Row> {
    let fresh;
    let all: Vec<&Row> = match app.view {
        View::History => {
            let is_task = |item: &Item| matches!(item, Item::User(_));
            let current = app.items.iter().rposition(is_task);
            let columns = columns.min(READABLE);
            app.past
                .update(&app.items, current.unwrap_or(0), columns, app.detail);
            fresh = latest(app, current, columns);
            app.past.rows.iter().chain(&fresh).collect()
        }
        View::Changes => app.changes.rows.iter().collect(),
        View::Tasks => {
            fresh = tasks(app, columns);
            fresh.iter().collect()
        }
        View::Help => {
            fresh = help();
            fresh.iter().collect()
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

/// The current task, or the welcome before the first one.
fn latest(app: &App, current: Option<usize>, columns: usize) -> Vec<Row> {
    let items = &app.items[current.unwrap_or(0)..];
    let mut rows = match current {
        Some(_) => Vec::new(),
        None => welcome(app, columns),
    };
    add_block(&mut rows, transcript(items, columns, app.detail));
    if let Some((text, ink)) = advice(app) {
        let lines = text.lines();
        let lines = lines.flat_map(|l| wrap(&[span(l, ink)], columns - 4));
        let mark = span(" ● ", ink);
        add_block(&mut rows, indent(lines.collect(), mark, span("   ", ink)));
    }
    if let Some(activity) = activity(app) {
        let step = |item: &&Item| !matches!(item, Item::Thought(_));
        if matches!(items.iter().rev().find(step), Some(Item::Call(_))) {
            rows.push(activity);
        } else {
            add_block(&mut rows, vec![activity]);
        }
    }
    rows
}

/// Appends rows below an empty one.
fn add_block(rows: &mut Vec<Row>, block: Vec<Row>) {
    if !rows.is_empty() && !block.is_empty() {
        rows.push(Row::new());
    }
    rows.extend(block);
}

fn welcome(app: &App, columns: usize) -> Vec<Row> {
    let root = clean(&app.root.display().to_string());
    let text = "   Beschreibe eine Aufgabe oder stelle eine Frage zum Projekt.";
    let mut rows = vec![Row::new()];
    let mark = wordmark(columns.saturating_sub(6), app.mascot.seconds());
    if !mark.is_empty() {
        let space = || span("   ", Ink::Cream);
        rows.extend(indent(mark, space(), space()));
        rows.push(Row::new());
    }
    rows.extend([
        vec![
            span("   Agento ", Ink::Orange).bold(),
            span(env!("CARGO_PKG_VERSION"), Ink::Cream),
            span("  ·  Coding-Agent für lokale Modelle", Ink::Tan),
        ],
        vec![span(format!("   {root}"), Ink::Tan)],
        Row::new(),
        vec![span(text, Ink::Cream)],
        Row::new(),
    ]);
    // Where to begin, for whoever sees this for the first time.
    let starts = [
        ("/", "zeigt alle Befehle"),
        ("Tab", "wechselt zu Änderungen, Aufgaben und Hilfe"),
        ("/mouse", "schickt die Maus weg und holt sie wieder"),
    ];
    for (key, about) in starts {
        rows.push(vec![
            span(format!("   {key:<8}"), Ink::Orange).bold(),
            span(about, Ink::Tan),
        ]);
    }
    let mut notes = Vec::new();
    // Whoever has switched it off knows.
    if app.tools.sandbox().is_none() && app.isolation.runtime.is_none() {
        let text = "Befehle laufen mit deinen Rechten. Ist Podman oder Docker installiert, \
            sperrt Agento sie in einen Container.";
        notes.push((text.to_string(), Ink::Copper));
    } else if let Some(why) = &app.no_space {
        let text = format!("Der Agent ändert das Projekt direkt, ohne Arbeitskopie. {why}");
        notes.push((clean(&text), Ink::Copper));
    }
    if app.can_resume {
        notes.push((
            "/resume holt das letzte Gespräch zurück.".into(),
            Ink::Orange,
        ));
    }
    for (text, ink) in notes {
        rows.push(Row::new());
        let lines = wrap(&[span(text, ink)], columns - 4);
        rows.extend(indent(lines, span("   ", ink), span("   ", ink)));
    }
    rows
}

/// What to know or do as long as there is no model.
fn advice(app: &App) -> Option<(String, Ink)> {
    let model = server::model_in(&app.endpoint.start).unwrap_or("das Modell");
    match (&app.link, &app.found) {
        (Link::Starting(_), _) => {
            let text = "Du kannst schon schreiben, die Aufgabe beginnt danach.";
            Some((format!("llama.cpp lädt {model}.\n{text}"), Ink::Gold))
        }
        (Link::Lost(_), Some(found)) if app.endpoint.start.is_empty() => {
            let (text, ink) = if found.models.is_empty() {
                let text = "Es läuft kein Modellserver, und Agento findet kein llama.cpp mit \
                    Modell.\nStarte llama.cpp einmal wie gewohnt. Agento merkt sich den Befehl \
                    und startet es ab dann selbst.";
                (text, Ink::Copper)
            } else {
                let text = "Welches Modell soll Agento starten? /model zeigt die Auswahl.\n\
                    Hast du llama.cpp schon eingerichtet? Dann starte es einmal wie gewohnt, \
                    und Agento übernimmt deine Einstellungen.";
                (text, Ink::Orange)
            };
            Some((text.into(), ink))
        }
        _ => None,
    }
}

fn tasks(app: &App, columns: usize) -> Vec<Row> {
    if app.tasks.is_empty() {
        return vec![vec![span(" Noch keine Aufgaben.", Ink::Cream)]];
    }
    let mut rows = Vec::new();
    for (i, task) in app.tasks.iter().enumerate() {
        let (mark, word, ink) = match task.state {
            State::Waiting => ("○", "wartet", Ink::Tan),
            State::Running => ("●", "läuft", Ink::Gold),
            State::Done => ("✓", "fertig", Ink::Green),
            State::Failed => ("✗", "Fehler", Ink::Red),
            State::Cancelled => ("✗", "abgebrochen", Ink::Copper),
        };
        let mut row = vec![
            span(format!(" {mark} {word:<12}"), ink).bold(),
            span(format!("{:>2}  ", i + 1), Ink::Orange),
        ];
        let figures = task
            .figures
            .as_ref()
            .map_or(String::new(), |(s, d)| format!("  {}", figures(s, *d)));
        let free = columns.saturating_sub(row_width(&row) + width(&figures) + 1);
        let text = clean(task.text.lines().next().unwrap_or(""));
        let text = fit(&text, free);
        let pad = " ".repeat(free - width(&text));
        row.push(span(text + &pad, Ink::Cream));
        row.push(span(figures, ink));
        rows.push(row);
    }
    rows
}

fn help() -> Vec<Row> {
    let title = |text: &str| vec![span(format!(" {text}"), Ink::Cream).bold()];
    let line = |key: &str, about: &str| {
        vec![
            span(format!("   {key:<18}"), Ink::Orange).bold(),
            span(about, Ink::Cream),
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
            (
                "Strg+O",
                "alle Details: jeder Schritt, Diffs, Ausgaben, Gedanken",
            ),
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
            (Ink::Pink, "deine Eingaben"),
            (Ink::Tan, "lesen und suchen"),
            (Ink::Copper, "Dateien schreiben und ändern"),
            (Ink::Gold, "Befehle und laufende Arbeit"),
            (Ink::Green, "Erfolg und neue Zeilen"),
            (Ink::Red, "Fehler und entfernte Zeilen"),
            (Ink::Orange, "Bedienung und Code im Text"),
        ]
        .map(|(ink, about)| {
            vec![
                span("   ", Ink::Cream),
                span("    ", ink).inverted(),
                span(format!("  {about}"), Ink::Cream),
            ]
        }),
    );
    rows
}

/// The rows of several tasks.
pub fn transcript(items: &[Item], columns: usize, detail: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut rest = items;
    while !rest.is_empty() {
        let next = rest[1..].iter().position(|i| matches!(i, Item::User(_)));
        let (task, others) = rest.split_at(next.map_or(rest.len(), |n| n + 1));
        add_block(&mut rows, self::task(task, columns, detail));
        rest = others;
    }
    rows
}

/// A question and everything that followed. Without details, a finished task
/// shows only its result, and similar steps in a row share a line.
fn task(items: &[Item], columns: usize, detail: bool) -> Vec<Row> {
    let is_done = |i: &Item| matches!(i, Item::End { state, .. } if *state == State::Done);
    let end = items.iter().position(is_done).filter(|_| !detail);
    let mut rows = Vec::new();
    let mut after_call = false;
    let mut next = 0;
    while next < items.len() {
        let at = next;
        next += 1;
        let is_call = matches!(items[at], Item::Call(_));
        let is_task = matches!(items[at], Item::User(_));
        if !is_task && end.is_some_and(|end| at < end) {
            continue;
        }
        let block = if is_call && !detail {
            while let Some(Item::Call(_) | Item::Thought(_)) = items.get(next) {
                next += 1;
            }
            steps(&items[at..next], columns)
        } else {
            item(items, at, columns, detail)
        };
        if after_call && is_call {
            rows.extend(block);
        } else {
            add_block(&mut rows, block);
        }
        after_call = is_call;
    }
    rows
}

/// One item of a task. The result also depends on the items before it.
fn item(items: &[Item], at: usize, columns: usize, detail: bool) -> Vec<Row> {
    let space = || span("   ", Ink::Cream);
    match &items[at] {
        Item::User(text) => {
            let bar = || span(" ▌ ", Ink::Pink);
            let lines = clean(text);
            let rows = lines
                .lines()
                .flat_map(|l| wrap(&[span(l, Ink::Cream).bold()], columns - 4))
                .collect();
            indent(rows, bar(), bar())
        }
        Item::Thought(text) if detail => {
            let bar = || span(" ┆ ", Ink::Orange);
            let text = clean(text.trim());
            let rows = text
                .lines()
                .flat_map(|l| wrap(&[span(l, Ink::Orange)], columns - 4))
                .collect();
            indent(rows, bar(), bar())
        }
        Item::Thought(_) => Vec::new(),
        Item::Text(text) => indent(markdown(prose(text), columns - 4), space(), space()),
        Item::Call(call) => self::call(call, columns, detail),
        Item::End {
            state,
            text,
            stats,
            elapsed,
            files,
        } => {
            let (title, ink) = match state {
                State::Done => ("✓ Fertig", Ink::Green),
                State::Cancelled => ("✗ Abgebrochen", Ink::Copper),
                _ => ("✗ Fehler", Ink::Red),
            };
            let mut figures = figures(stats, *elapsed);
            if detail {
                figures += &format!(" · {} Tokens", number(stats.completion_tokens));
                if stats.cached_tokens > 0 {
                    figures += &format!(" · {} aus dem Cache", number(stats.cached_tokens));
                }
                let first = stats.first_token.checked_div(stats.steps as u32);
                if let Some(first) = first.filter(|t| !t.is_zero()) {
                    figures += &format!(" · erstes Token nach {}", seconds(first));
                }
            }
            let title = vec![
                span(format!("   {title}"), ink).bold(),
                span(format!("  {figures}"), ink),
            ];
            let text = indent(markdown(text.trim(), columns - 4), space(), space());
            let mut files = self::files(files, columns);
            let mut rows = Vec::new();
            if *state == State::Done {
                files.push(title);
                add_block(&mut rows, text);
            } else {
                rows.push(title);
                rows.extend(text);
            }
            add_block(&mut rows, files);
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

impl Call {
    fn failed(&self) -> bool {
        let output = self.result.as_ref().map_or("", |(output, _)| output);
        self.args.is_err() || output.starts_with("error:")
    }

    fn reads(&self) -> bool {
        !self.failed() && matches!(&*self.name, "read" | "search")
    }

    fn argument(&self, key: &str) -> &str {
        let args = self.args.as_ref().ok();
        args.and_then(|args| args[key].as_str()).unwrap_or("")
    }

    /// The file this call has changed.
    fn file(&self) -> Option<&str> {
        let changes = !self.failed() && matches!(&*self.name, "write" | "edit");
        changes.then(|| self.argument("path"))
    }

    /// Removed and added lines.
    fn diff(&self) -> Vec<(char, &str)> {
        match &*self.name {
            _ if self.failed() => Vec::new(),
            "edit" => changes(self.argument("old"), self.argument("new")),
            "write" => changes("", self.argument("content")),
            _ => Vec::new(),
        }
    }

    /// Numbers of added and removed lines, as Git would count them: lines
    /// that were only replaced by themselves do not matter.
    fn size(&self) -> (usize, usize) {
        let (mut added, mut removed) = (0, Vec::new());
        for (sign, line) in self.diff() {
            if sign == '−' {
                removed.push(line);
            } else if let Some(same) = removed.iter().position(|old| *old == line) {
                removed.swap_remove(same);
            } else {
                added += 1;
            }
        }
        (added, removed.len())
    }

    /// Whether the next call is more of the same and fits into one row.
    fn joins(&self, next: &Call) -> bool {
        let same_file = self.file().is_some() && self.file() == next.file();
        self.reads() && next.reads() || same_file
    }
}

/// One row for each step of a task, errors aside.
fn steps(items: &[Item], columns: usize) -> Vec<Row> {
    let calls: Vec<&Call> = items
        .iter()
        .filter_map(|item| match item {
            Item::Call(call) => Some(call),
            _ => None,
        })
        .collect();
    let groups = calls.chunk_by(|a, b| a.joins(b));
    let rows = groups.flat_map(|group| match group {
        [first, ..] if first.reads() => vec![reading(group, columns)],
        [first, ..] if first.file().is_some() => {
            let sizes = group.iter().map(|call| call.size());
            let (added, removed) = sizes.fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            vec![step(first, counts(added, removed), columns)]
        }
        _ => group
            .iter()
            .flat_map(|c| self::call(c, columns, false))
            .collect(),
    });
    rows.collect()
}

/// Everything that was read in one go, as far as it fits.
fn reading(calls: &[&Call], columns: usize) -> Row {
    let searches = calls.iter().all(|call| call.name == "search");
    let (verb, ink) = verb(if searches { "search" } else { "read" });
    let mut names: Vec<String> = Vec::new();
    for call in calls {
        let name = match &*call.name {
            "search" => format!("„{}“", line(call.argument("pattern"))),
            _ => line(call.argument("path")),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let free = columns.saturating_sub(VERB + 1);
    let mut text = String::new();
    for (i, name) in names.iter().enumerate() {
        let comma = if i == 0 { "" } else { ", " };
        if i > 0 && width(&text) + width(name) + 7 > free {
            text += &format!(" +{}", names.len() - i);
            break;
        }
        text += &format!("{comma}{name}");
    }
    vec![head(verb, ink), span(fit(&text, free), Ink::Cream)]
}

fn files(files: &[FileChange], columns: usize) -> Vec<Row> {
    let longest = files.iter().map(|f| width(&clean(&f.name))).max();
    let longest = longest.unwrap_or(0).min(columns / 2);
    let row = |file: &FileChange| {
        let name = fit(&clean(&file.name), longest);
        let pad = " ".repeat(longest - width(&name));
        let mut row = vec![span(format!("   {name}{pad}"), Ink::Copper)];
        row.extend(counts(file.added, file.removed));
        row
    };
    files.iter().map(row).collect()
}

/// Numbers of added and removed lines, if there are any.
pub fn counts(added: usize, removed: usize) -> Row {
    [('+', added, Ink::Green), ('−', removed, Ink::Red)]
        .into_iter()
        .filter(|(_, count, _)| *count > 0)
        .map(|(sign, count, ink)| span(format!("  {sign}{count}"), ink))
        .collect()
}

fn verb(name: &str) -> (&str, Ink) {
    match name {
        "read" => ("lesen", Ink::Tan),
        "search" => ("suchen", Ink::Tan),
        "write" => ("schreiben", Ink::Copper),
        "edit" => ("ändern", Ink::Copper),
        "shell" => ("ausführen", Ink::Gold),
        other => (other, Ink::Red),
    }
}

/// Width of the column with the verbs.
const VERB: usize = 14;

fn head(verb: &str, ink: Ink) -> Span {
    span(format!("   {verb:<10} "), ink).bold()
}

/// What a call does to what, with remarks behind it.
fn step(call: &Call, tail: Row, columns: usize) -> Row {
    let (verb, ink) = verb(&call.name);
    let head = head(verb, ink);
    let free = columns.saturating_sub(width(&head.text) + row_width(&tail) + 1);
    let target = span(fit(&target(&call.name, &call.args), free), Ink::Cream);
    let mut row = vec![head, target];
    row.extend(tail);
    row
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
    line(&text)
}

/// Foreign text as a single line.
fn line(text: &str) -> String {
    clean(text).replace('\n', " ")
}

pub fn call(call: &Call, columns: usize, detail: bool) -> Vec<Row> {
    let ink = verb(&call.name).1;
    let output = call.result.as_ref().map_or("", |(output, _)| output);
    let failed = call.failed();
    let code = output
        .strip_prefix("exit code ")
        .and_then(|rest| rest.lines().next())
        .filter(|code| *code != "0");

    let (added, removed) = call.size();
    let mut tail = counts(added, removed);
    if let Some((_, elapsed)) = call.result.as_ref().filter(|(_, d)| d.as_secs() >= 1) {
        tail.push(span(format!("  {}", seconds(*elapsed)), Ink::Gold));
    }
    if failed {
        tail.push(span("  ✗", Ink::Red).bold());
    } else if let Some(code) = code {
        tail.push(span(format!("  ✗ Code {code}"), Ink::Red).bold());
    }
    let mut rows = vec![step(call, tail, columns)];

    let changes = matches!(&*call.name, "write" | "edit");
    if changes && detail {
        let diff = call.diff().into_iter().map(|(sign, line)| {
            let ink = if sign == '+' { Ink::Green } else { Ink::Red };
            vec![span(format!("     {sign} {}", clean(line)), ink)]
        });
        push_limited(&mut rows, diff.collect(), DETAILED, false);
    }
    let bar = |ink| span("   │ ", ink);
    if failed {
        let text = clean(output.trim_start_matches("error:").trim());
        let lines = text.lines().map(|l| vec![bar(Ink::Red), span(l, Ink::Red)]);
        // The model corrects itself; the reason is enough.
        let limit = if detail { DETAILED } else { 1 };
        rows.extend(lines.take(limit));
    } else if detail && !changes {
        let command = call.argument("command").trim();
        if command.contains('\n') {
            let command = clean(command);
            let lines = command
                .lines()
                .map(|l| vec![bar(Ink::Gold), span(l, Ink::Gold)]);
            push_limited(&mut rows, lines.collect(), DETAILED, false);
        }
        let text = clean(output);
        let lines = text.lines().map(|l| vec![bar(ink), span(l, Ink::Cream)]);
        push_limited(&mut rows, lines.collect(), DETAILED, false);
    } else if code.is_some() {
        // The last lines usually say what went wrong.
        let text = clean(output);
        let lines = text.lines().skip(1).filter(|l| !l.trim().is_empty());
        let lines = lines.map(|l| vec![bar(Ink::Red), span(l, Ink::Cream)]);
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
            Ink::Tan,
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
            rows.extend(wrap(&[span(format!("  {line}"), Ink::Orange)], columns));
            continue;
        }
        let title = content.trim_start_matches('#');
        if title.len() < content.len() && title.starts_with(' ') {
            let title = title.trim().replace("**", "");
            rows.extend(wrap(&[span(title, Ink::Cream).bold()], columns));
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
        rows.extend(indent(
            body,
            span(head, Ink::Orange),
            span(tail, Ink::Cream),
        ));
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
                    if code { Ink::Orange } else { Ink::Cream },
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
    let mut text = format!("{} {steps} · {}", stats.steps, seconds(elapsed));
    let waited = stats.slot_wait + stats.queue;
    if waited >= Duration::from_secs(1) {
        text += &format!(" · {} gewartet", seconds(waited));
    }
    text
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
        let row = [span("eins ", Ink::Red), span("zwei drei", Ink::Tan)];
        let rows = wrap(&row, 9);
        assert_eq!(text(&rows), ["eins zwei", "drei"]);
        assert_eq!(rows[0][1].ink, Ink::Tan);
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
        assert_eq!(rows[2][1].ink, Ink::Orange);
    }

    #[test]
    fn shows_edits_as_changes() {
        let mut edit = Call {
            name: "edit".into(),
            args: Ok(json!({ "path": "a.rs", "old": "a\nb\nc", "new": "a\nx\ny\nc" })),
            result: Some(("edited a.rs".into(), Duration::ZERO)),
        };
        assert_eq!(
            text(&call(&edit, 60, false)),
            ["   ändern     a.rs  +2  −1"]
        );
        let rows = text(&call(&edit, 60, true));
        assert_eq!(rows[1..], ["     − b", "     + x", "     + y"]);

        edit.args = Ok(json!({ "path": "a.rs", "old": "a\nb", "new": "x\na\nb\ny" }));
        assert_eq!(edit.size(), (2, 0));

        edit.result = Some(("error: `old` not found\nmore".into(), Duration::ZERO));
        let rows = text(&call(&edit, 60, false));
        assert_eq!(rows, ["   ändern     a.rs  ✗", "   │ `old` not found"]);
    }

    fn done(name: &str, args: serde_json::Value) -> Item {
        Item::Call(Call {
            name: name.into(),
            args: Ok(args),
            result: Some(("ok".into(), Duration::ZERO)),
        })
    }

    #[test]
    fn similar_steps_share_a_row() {
        let edit = |path: &str| done("edit", json!({ "path": path, "old": "a", "new": "b\nc" }));
        let items = [
            done("read", json!({ "path": "a.rs" })),
            done("read", json!({ "path": "a.rs", "start": 200 })),
            Item::Thought("hm".into()),
            done("search", json!({ "pattern": "fn\nx" })),
            edit("a.rs"),
            edit("a.rs"),
            edit("b.rs"),
            done("search", json!({ "pattern": "y" })),
        ];
        let expected = [
            "   lesen      a.rs, „fn x“",
            "   ändern     a.rs  +4  −2",
            "   ändern     b.rs  +2  −1",
            "   suchen     „y“",
        ];
        assert_eq!(text(&transcript(&items, 60, false)), expected);
        assert!(transcript(&items, 60, true).len() > 12);

        let many: Vec<Item> = (0..30)
            .map(|i| done("read", json!({ "path": format!("src/{i}.rs") })))
            .collect();
        let rows = text(&transcript(&many, 40, false));
        assert_eq!(rows, ["   lesen      src/0.rs, src/1.rs +28"]);
    }

    #[test]
    fn finished_tasks_are_folded() {
        let file = |name: &str, added| FileChange {
            name: name.into(),
            added,
            removed: 0,
        };
        let end = |state| Item::End {
            files: vec![file("a.txt", 2), file("lang.txt", 1)],
            state,
            text: "Ist **da**.".into(),
            stats: Stats {
                steps: 2,
                ..Stats::default()
            },
            elapsed: Duration::from_secs(12),
        };
        let mut items = vec![
            Item::User("Baue".into()),
            Item::Text("Ich beginne.".into()),
            done("write", json!({ "path": "a.txt", "content": "1\n2\n" })),
            done("write", json!({ "path": "lang.txt", "content": "1\n" })),
            end(State::Done),
            Item::Note("Hinweis".into(), Ink::Orange),
        ];
        let expected = [
            " ▌ Baue",
            "",
            "   Ist da.",
            "",
            "   a.txt     +2",
            "   lang.txt  +1",
            "   ✓ Fertig  2 Schritte · 12 s",
            "",
            " ● Hinweis",
        ];
        assert_eq!(text(&transcript(&items, 60, false)), expected);
        let all = text(&transcript(&items, 60, true));
        assert!(all.contains(&"   Ich beginne.".to_string()));

        // What went wrong stays visible.
        items[4] = end(State::Failed);
        let rows = text(&transcript(&items, 60, false));
        assert!(rows.contains(&"   schreiben  a.txt  +2".to_string()));
        assert!(rows.contains(&"   ✗ Fehler  2 Schritte · 12 s".to_string()));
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
    fn says_how_long_a_task_waited() {
        let mut stats = Stats {
            steps: 2,
            slot_wait: Duration::from_millis(600),
            ..Stats::default()
        };
        let elapsed = Duration::from_secs(12);
        assert_eq!(figures(&stats, elapsed), "2 Schritte · 12 s");
        stats.queue = Duration::from_millis(900);
        assert_eq!(
            figures(&stats, elapsed),
            "2 Schritte · 12 s · 1,5 s gewartet"
        );

        (stats.cached_tokens, stats.first_token) = (3000, Duration::from_secs(1));
        let end = Item::End {
            state: State::Done,
            text: String::new(),
            stats,
            elapsed,
            files: Vec::new(),
        };
        let rows = text(&transcript(&[end], 110, true));
        assert!(
            rows[0].ends_with(" · 0 Tokens · 3.000 aus dem Cache · erstes Token nach 0,5 s"),
            "{rows:?}"
        );
    }

    #[test]
    fn formats_figures() {
        assert_eq!(number(1234567), "1.234.567");
        assert_eq!(number(12), "12");
        assert_eq!(seconds(Duration::from_millis(1260)), "1,3 s");
        assert_eq!(seconds(Duration::from_secs(95)), "1:35 min");
    }
}
