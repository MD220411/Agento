//! Turns the state of the interface into rows of text. Nothing here touches
//! the terminal.
//!
//! Every color has one meaning: cream text, orange controls, pink human
//! input, tan reading and lines, copper file changes, gold commands and
//! work in progress, green success, red failure.

mod transcript;

pub use transcript::{call, counts, transcript, Call};

use super::commands::COMMANDS;
use super::lane::{Lane, Phase};
use super::mascot::{wordmark, Mascot};
use super::screen::{clean, fit, fit_row, row_width, span, width, Ink, Row};
use super::{App, Item, Link, State, Task, View};
use crate::worker::Wait;
use crate::{sandbox, server};
use transcript::{add_block, figures, indent, number, seconds, wrap};

const MAX_INPUT: usize = 6;
const MAX_MENU: usize = 10;
const MAX_QUEUE: usize = 3;
const MAX_NOTICES: usize = 2;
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
    let free = room - menu.len() - queue.len() - 2;
    let notices = notices(app, width, free.min(MAX_NOTICES));
    let body_height = room - menu.len() - queue.len() - notices.len();

    let body = beside_mascot(app, width, body_height);
    let below = app.pane().below();
    let mut rows = vec![header(app, width), rule(width, 0)];
    rows.extend(body);
    rows.resize(rows.len() + gap, Row::new());
    rows.extend(queue);
    rows.extend(notices);
    rows.extend(menu);
    rows.push(rule(width, below));
    let cursor = (3 + x, rows.len() + y - skipped);
    if app.input.is_empty() {
        let hint = fit(&placeholder(app), width - 3);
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

/// Where the input goes, as long as there is none.
fn placeholder(app: &App) -> String {
    let lane = app.lane();
    let several = app.lanes.len() > 1;
    match () {
        _ if lane.running.is_some() && several => {
            format!(
                "Kommt nach der laufenden Aufgabe von Agent {} dran",
                lane.id
            )
        }
        _ if lane.running.is_some() => "Kommt nach der laufenden Aufgabe dran".into(),
        _ if several && lane.tasks.is_empty() => format!("Aufgabe für Agent {}", lane.id),
        _ if several => format!("Weiter mit Agent {}", lane.id),
        _ => "Was soll Agento tun?".into(),
    }
}

fn header(app: &App, columns: usize) -> Row {
    let lane = app.lane();
    let mut left = vec![span(" ", Ink::Cream)];
    for view in View::ALL {
        let count = match view {
            View::Changes => lane.changes.files,
            View::Tasks => lane.tasks.len(),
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
    if !lane.changes.branch.is_empty() {
        right.push(vec![span(format!("{}  ", lane.changes.branch), Ink::Tan)]);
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
    let several = app.lanes.len() > 1;
    if several {
        row.push(span(format!("  Agent {}", app.lane().id), Ink::Orange));
    }
    if let Link::Ready(model) = &app.link {
        let name = clean(server::title(model.name()));
        row.push(span(format!("  {name}"), Ink::Cream));
        let used = app.lane().used;
        if used > 0 {
            let percent = (used as usize * 100 / model.context().max(1)).min(100);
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
        if several || total > 1 {
            match app.working() {
                0 => {}
                1 => row.push(span("  1 arbeitet", Ink::Gold)),
                n => row.push(span(format!("  {n} arbeiten"), Ink::Gold)),
            }
            row.push(span(format!("  Slots {used}/{total}"), Ink::Cream));
        }
    }
    let note = match app.lane().tools.sandbox() {
        None => match app.lane().tools.fence() {
            Some(fence) if fence.has_network() => Some(("bwrap, Netzwerk an".into(), Ink::Copper)),
            Some(_) => Some(("bwrap".into(), Ink::Cream)),
            None => Some(("ohne Container".into(), Ink::Copper)),
        },
        Some(sandbox) => match sandbox.state() {
            // Its container starts with its first task.
            sandbox::State::Busy(_) if app.lane().preparing.is_none() => None,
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
        _ if app.leaving => ("Übernahme läuft noch …".into(), Ink::Gold),
        _ if app.lane().running.is_some() => ("arbeitet".into(), Ink::Gold),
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
        Link::Ready(_) if app.lane().is_held() => ("angehalten".into(), Ink::Copper),
        Link::Ready(_) => ("bereit".into(), Ink::Green),
    }
}

/// What happens at the moment, shown below the latest step.
fn activity(app: &App) -> Option<Row> {
    let lane = app.lane();
    let run = lane.running.as_ref()?;
    let elapsed = run.started.elapsed();
    // One bright dot wanders while work is going on.
    let frame = (elapsed.as_millis() / 250 % 3) as usize;
    let dots: String = (0..3).map(|i| if i == frame { '●' } else { '○' }).collect();
    let mut figures = format!("  Schritt {} · {}", run.step, seconds(elapsed));
    if app.detail && lane.speed > 0.0 {
        figures += &format!(" · {:.0} Tok/s", lane.speed);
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
        Phase::Waiting(Wait::Landing(Some(agent))) => {
            format!("wartet auf die Übernahme von Agent {agent}")
        }
        Phase::Waiting(Wait::Landing(None)) => "wartet auf die Übernahme".into(),
    }
}

/// The keys that matter right now, the most important one last.
fn hints(app: &App) -> Vec<Row> {
    let detail = ("Strg+O", if app.detail { "weniger" } else { "Details" });
    let view = ("Tab", "Ansicht");
    let commands = ("/", "Befehle");
    let keys = if !app.menu().is_empty() {
        [("Esc", "schließen"), ("↑↓", "wählen"), ("Enter", "nehmen")]
    } else if app.choosing() {
        [view, ("↑↓", "wählen"), ("Enter", "öffnen")]
    } else if app.lane().running.is_some() {
        [view, detail, ("Esc", "abbrechen")]
    } else if app.lane().is_held() {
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
    let waiting: Vec<&Task> = app.lane().waiting().collect();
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

/// What other agents have reported, the newest last.
fn notices(app: &App, columns: usize, height: usize) -> Vec<Row> {
    let first = app.notices.len().saturating_sub(height);
    let row = |(_, text, ink): &(usize, String, Ink)| {
        let row = [span("   ● ", *ink).bold(), span(clean(text), *ink)];
        fit_row(&row, columns)
    };
    app.notices[first..].iter().map(row).collect()
}

fn menu(app: &App, columns: usize, height: usize) -> Vec<Row> {
    // Model names come from the server.
    let line = |text: &str| clean(text).replace('\n', " ");
    let entries: Vec<_> = app.menu().iter().map(|(n, a)| (line(n), line(a))).collect();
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
            let current = app.lane().items.iter().rposition(is_task);
            let columns = columns.min(READABLE);
            let detail = app.detail;
            let lane = app.lane_mut();
            lane.past
                .update(&lane.items, current.unwrap_or(0), columns, detail);
            fresh = latest(app, current, columns);
            app.lane().past.rows.iter().chain(&fresh).collect()
        }
        View::Changes => app.lane().changes.rows.iter().collect(),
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
    let items = &app.lane().items[current.unwrap_or(0)..];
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
    let lane = app.lane();
    if lane.tools.sandbox().is_none() && app.isolation.runtime.is_none() {
        let text = "Befehle laufen mit deinen Rechten. Ist Podman oder Docker installiert, \
            sperrt Agento sie in einen Container.";
        notes.push((text.to_string(), Ink::Copper));
    } else if let Some(why) = &lane.no_space {
        let text = format!("Der Agent ändert das Projekt direkt, ohne Arbeitskopie. {why}");
        notes.push((clean(&text), Ink::Copper));
    }
    if lane.can_resume {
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

/// The tasks of the agent, or with several agents a line for each and its
/// tasks below.
fn tasks(app: &App, columns: usize) -> Vec<Row> {
    if app.lanes.len() == 1 {
        let tasks = &app.lane().tasks;
        if tasks.is_empty() {
            return vec![vec![span(" Noch keine Aufgaben.", Ink::Cream)]];
        }
        return task_rows(tasks, " ", columns);
    }
    let mut rows = Vec::new();
    for (place, lane) in app.lanes.iter().enumerate() {
        if place > 0 {
            rows.push(Row::new());
        }
        let name = span(format!(" Agent {} ", lane.id), Ink::Orange);
        let (state, ink) = condition(lane);
        let mut row = vec![
            span(" ", Ink::Cream),
            if place == app.chosen() {
                name.inverted()
            } else {
                name.bold()
            },
            span(format!(" {state}"), ink),
        ];
        if place == app.open {
            row.push(span("  geöffnet", Ink::Tan));
        }
        rows.push(row);
        rows.extend(task_rows(&lane.tasks, "   ", columns));
    }
    rows
}

/// What an agent is doing, for its line in the view of the tasks.
fn condition(lane: &Lane) -> (String, Ink) {
    let unfinished = lane.open || lane.tasks.iter().any(|t| t.state != State::Done);
    match &lane.running {
        Some(run) => (format!("arbeitet · {}", phase(&run.phase)), Ink::Gold),
        None if lane.is_busy() => ("arbeitet".into(), Ink::Gold),
        None if lane.conflict => ("Konflikt".into(), Ink::Copper),
        None if lane.held && unfinished => ("angehalten".into(), Ink::Copper),
        None if lane.waiting().next().is_some() => ("wartet".into(), Ink::Tan),
        None if lane.tasks.is_empty() => ("bereit".into(), Ink::Cream),
        None => ("fertig".into(), Ink::Green),
    }
}

/// A line for each task, after `indent`.
fn task_rows(tasks: &[Task], indent: &str, columns: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    for (i, task) in tasks.iter().enumerate() {
        let (mark, word, ink) = match task.state {
            State::Waiting => ("○", "wartet", Ink::Tan),
            State::Running => ("●", "läuft", Ink::Gold),
            State::Done => ("✓", "fertig", Ink::Green),
            State::Failed => ("✗", "Fehler", Ink::Red),
            State::Cancelled => ("✗", "abgebrochen", Ink::Copper),
        };
        let mut row = vec![
            span(format!("{indent}{mark} {word:<12}"), ink).bold(),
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
            ("Alt+1 … 9", "Agent 1 bis 9 öffnen"),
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
