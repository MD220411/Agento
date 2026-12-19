//! Turns the state of the interface into rows of text. Nothing here touches
//! the terminal.
//!
//! Every color has one meaning: light text, dim for what matters less, the
//! accent for controls, input, code and changed files, and one color each
//! for commands and work in progress, caution, success and failure.

mod transcript;

pub use transcript::{call, counts, transcript, Call};

use super::commands::COMMANDS;
use super::lane::{Lane, Phase};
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
            *first = fit_row(&[span("Fenster zu klein", Ink::Work)], width);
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

    // The line beside the overview reaches the input if nothing lies between.
    let divider = divider(app, width);
    let joined = divider.filter(|_| queue.len() + notices.len() + menu.len() == 0);
    let body = with_panel(app, width, body_height, divider);
    let below = app.pane().below();
    let (header, open) = header(app, width);
    let mut rows = vec![header, rule(width, open, divider.map(|at| (at, '┬')))];
    rows.extend(body);
    rows.resize(rows.len() + gap, joined.map_or(Row::new(), divide));
    rows.extend(queue);
    rows.extend(notices);
    rows.extend(menu);
    let joint = joined.map(|at| (at, '┴'));
    rows.push(match below {
        0 => rule(width, (0, 0), joint),
        below => rule_with_note(width, below, joint),
    });
    let cursor = (3 + x, rows.len() + y - skipped);
    if app.input.is_empty() {
        let hint = fit(&placeholder(app), width - 3);
        rows.push(vec![span(" › ", Ink::Accent).bold(), span(hint, Ink::Dim)]);
    } else {
        for (i, line) in input.into_iter().enumerate().skip(skipped).take(shown) {
            let head = if i == 0 { " › " } else { "   " };
            rows.push(vec![span(head, Ink::Accent).bold(), span(line, Ink::Text)]);
        }
    }
    rows.push(rule(width, (0, 0), None));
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

/// The views as tabs and the project, and where the tab of the open view
/// stands: its first column and its width.
fn header(app: &App, columns: usize) -> (Row, (usize, usize)) {
    let lane = app.lane();
    let mut left = vec![span(" ", Ink::Text)];
    let mut open = (0, 0);
    for view in View::ALL {
        let count = match view {
            View::Changes => lane.changes.files,
            View::Tasks => lane.tasks.len(),
            _ => 0,
        };
        let at = row_width(&left);
        let title = format!(" {} ", view.title());
        left.push(if view == app.view {
            span(title, Ink::Text).bold()
        } else {
            span(title, Ink::Dim)
        });
        if count > 0 {
            left.push(span(format!("{count} "), Ink::Dim));
        }
        if view == app.view {
            open = (at, row_width(&left) - at);
        }
        left.push(span(" ", Ink::Text));
    }
    let mut right = vec![vec![span(format!("{}  ", app.project), Ink::Text).bold()]];
    if !lane.changes.branch.is_empty() {
        right.push(vec![span(format!("{}  ", lane.changes.branch), Ink::Dim)]);
    }
    (spread(left, right, columns), open)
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
    row.push(span(" ".repeat(free - used), Ink::Text));
    row.extend(right.into_iter().skip(first).flatten());
    row
}

/// A line across the screen. The part below the open tab is marked, and
/// where a line from above or below meets it there is a joint.
fn rule(columns: usize, (start, size): (usize, usize), joint: Option<(usize, char)>) -> Row {
    let cell = |column: usize| match joint {
        Some((at, joint)) if at == column => (joint, Ink::Faint),
        _ if (start..start + size).contains(&column) => ('━', Ink::Accent),
        _ => ('─', Ink::Faint),
    };
    let mut row = Row::new();
    for (c, ink) in (0..columns).map(cell) {
        match row.last_mut() {
            Some(last) if last.ink == ink => last.text.push(c),
            _ => row.push(span(c, ink)),
        }
    }
    row
}

/// A line that says how much of the body lies below what is shown.
fn rule_with_note(columns: usize, below: usize, joint: Option<(usize, char)>) -> Row {
    let note = fit(&format!(" ↓ {below} Zeilen "), columns);
    let after = columns.saturating_sub(width(&note)).min(2);
    let before = columns - width(&note) - after;
    let mut row = rule(before, (0, 0), joint);
    row.push(span(note, Ink::Work));
    row.push(span("─".repeat(after), Ink::Faint));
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
        row.push(span(format!("  Agent {}", app.lane().id), Ink::Accent));
    }
    if let Link::Ready(model) = &app.link {
        let name = clean(server::title(model.name()));
        row.push(span(format!("  {name}"), Ink::Text));
        let used = app.lane().used;
        if used > 0 {
            let percent = (used as usize * 100 / model.context().max(1)).min(100);
            let ink = match percent {
                0..=74 => Ink::Text,
                75..=89 => Ink::Warn,
                _ => Ink::Bad,
            };
            // A small gauge that fills up with the window.
            let full = (percent * GAUGE).div_ceil(100).min(GAUGE);
            row.push(span("  Kontext ", Ink::Dim));
            row.push(span("━".repeat(full), ink));
            row.push(span("─".repeat(GAUGE - full), Ink::Faint));
            row.push(span(format!(" {percent} %"), ink));
        }
        let (used, total) = model.slots().in_use();
        if several || total > 1 {
            match app.working() {
                0 => {}
                1 => row.push(span("  1 arbeitet", Ink::Work)),
                n => row.push(span(format!("  {n} arbeiten"), Ink::Work)),
            }
            row.push(span(format!("  Slots {used}/{total}"), Ink::Dim));
        }
    }
    let note = match app.lane().tools.sandbox() {
        None => match app.lane().tools.fence() {
            Some(fence) if fence.has_network() => Some(("bwrap, Netzwerk an".into(), Ink::Warn)),
            Some(_) => Some(("bwrap".into(), Ink::Dim)),
            None => Some(("ohne Container".into(), Ink::Warn)),
        },
        Some(sandbox) => match sandbox.state() {
            // Its container starts with its first task.
            sandbox::State::Busy(_) if app.lane().preparing.is_none() => None,
            sandbox::State::Busy(text) => Some((text, Ink::Work)),
            sandbox::State::Failed => Some(("Container fehlt".into(), Ink::Bad)),
            sandbox::State::Ready if sandbox.has_network() => {
                Some(("Netzwerk an".into(), Ink::Warn))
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
        _ if app.leaving => ("Übernahme läuft noch …".into(), Ink::Work),
        _ if app.lane().running.is_some() => ("arbeitet".into(), Ink::Work),
        Link::Connecting => ("verbindet".into(), Ink::Work),
        Link::Starting(since) => {
            let mut text = format!("llama.cpp startet  {}", seconds(since.elapsed()));
            // Takes so long that something may be wrong.
            if let Some(log) = app.host.log().filter(|_| since.elapsed().as_secs() >= 60) {
                text += &format!("  Protokoll: {}", log.display());
            }
            (text, Ink::Work)
        }
        Link::Lost(_) if !app.startable().is_empty() && app.endpoint.start.is_empty() => {
            ("noch kein Modell".into(), Ink::Warn)
        }
        Link::Lost(error) => (format!("{} – versucht es weiter", clean(error)), Ink::Bad),
        Link::Ready(_) if app.lane().is_held() => ("angehalten".into(), Ink::Warn),
        Link::Ready(_) => ("bereit".into(), Ink::Good),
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
        span(format!("   {dots} "), Ink::Work).bold(),
        span(phase(&run.phase), Ink::Work),
        span(figures, Ink::Dim),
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
            span(key, Ink::Accent),
            span(format!(" {about}  "), Ink::Dim),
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
        let row = [span("   wartet  ", Ink::Dim).bold(), span(text, Ink::Text)];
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
            let name = span(format!(" {name}{pad} "), Ink::Accent);
            let name = if i == app.selected {
                name.inverted()
            } else {
                name
            };
            let row = [
                span(" ", Ink::Text),
                name,
                span(format!("  {about}"), Ink::Text),
            ];
            fit_row(&row, columns)
        })
        .collect()
}

/// Columns the history keeps beside the overview, and those of the overview.
const BESIDE: usize = 72;
const PANEL: usize = 32;

/// The column of the line between the history and the overview, if the
/// overview is wanted and there is room for both.
fn divider(app: &App, columns: usize) -> Option<usize> {
    let wanted = app.panel && app.view == View::History;
    (wanted && columns >= BESIDE + PANEL + 3).then(|| columns - PANEL - 2)
}

/// An empty row with the line beside the overview.
fn divide(at: usize) -> Row {
    vec![span(" ".repeat(at), Ink::Text), span("│", Ink::Faint)]
}

/// The body, with the overview beside the history behind a line.
fn with_panel(app: &mut App, columns: usize, height: usize, line: Option<usize>) -> Vec<Row> {
    let Some(at) = line else {
        return body(app, columns, height);
    };
    let mut rows = body(app, at - 1, height);
    let mut side = panel(app, PANEL);
    side.resize(height, Row::new());
    for (row, side) in rows.iter_mut().zip(side) {
        row.push(span(" ".repeat(at - row_width(row)), Ink::Text));
        row.push(span("│ ", Ink::Faint));
        row.extend(fit_row(&side, PANEL));
    }
    rows
}

/// Rows a part of the overview shows at most.
const LISTED: usize = 8;

/// What there is to know at a glance: the agents if there are several, the
/// tasks of the open one and the files that have changed.
fn panel(app: &App, columns: usize) -> Vec<Row> {
    let title = |text: &str, count: usize| {
        let mut row = vec![span(text, Ink::Dim).bold()];
        if count > 0 {
            row.push(span(format!("  {count}"), Ink::Dim));
        }
        row
    };
    let none = |text: &str| vec![span(text, Ink::Dim)];
    let more = |hidden: usize, word: &str| vec![span(format!("+{hidden} {word}"), Ink::Dim)];
    let lane = app.lane();
    let mut rows = Vec::new();

    if app.lanes.len() > 1 {
        rows.push(title("AGENTEN", app.lanes.len()));
        for (place, lane) in app.lanes.iter().enumerate().take(LISTED) {
            let (state, ink) = condition(lane);
            let name = span(format!("{} ", lane.id), Ink::Text);
            let name = if place == app.open { name.bold() } else { name };
            let state = fit(&state, columns.saturating_sub(width(&name.text) + 2));
            rows.push(vec![name, span("● ", ink), span(state, ink)]);
        }
        if app.lanes.len() > LISTED {
            rows.push(more(app.lanes.len() - LISTED, "weitere"));
        }
        rows.push(Row::new());
    }

    rows.push(title("AUFGABEN", lane.tasks.len()));
    // The latest tasks are the ones that matter.
    let hidden = lane.tasks.len().saturating_sub(LISTED);
    if hidden > 0 {
        rows.push(more(hidden, "frühere"));
    }
    for task in &lane.tasks[hidden..] {
        let (mark, _, ink) = sign(task.state);
        let text = clean(task.text.lines().next().unwrap_or(""));
        let tone = match task.state {
            State::Running => Ink::Text,
            _ => Ink::Dim,
        };
        rows.push(vec![
            span(format!("{mark} "), ink),
            span(fit(&text, columns.saturating_sub(2)), tone),
        ]);
    }
    if lane.tasks.is_empty() {
        rows.push(none("noch keine"));
    }
    rows.push(Row::new());

    let files: Vec<&Row> = lane.changes.overview().collect();
    rows.push(title("ÄNDERUNGEN", files.len()));
    for file in files.iter().take(LISTED) {
        // The name comes first, the figures of the file follow.
        let Some((name, figures)) = file.split_first() else {
            continue;
        };
        let free = columns.saturating_sub(row_width(figures));
        let mut row = vec![span(fit(name.text.trim_start(), free), Ink::Text)];
        row.extend(figures.iter().cloned());
        rows.push(row);
    }
    if files.len() > LISTED {
        rows.push(more(files.len() - LISTED, "weitere"));
    }
    if files.is_empty() {
        rows.push(none("keine"));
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
    // The sign of Agento: several lanes of work that become one.
    let sign = |text: &str| span(format!("   {text}"), Ink::Accent);
    let mut rows = vec![
        Row::new(),
        vec![sign("──╮")],
        vec![
            sign("──┼──●"),
            span("   Agento", Ink::Text).bold(),
            span(format!("  {}", env!("CARGO_PKG_VERSION")), Ink::Dim),
        ],
        vec![
            sign("──╯   "),
            span("   Coding-Agent für lokale Modelle", Ink::Dim),
        ],
        Row::new(),
        vec![span(format!("   {root}"), Ink::Dim)],
        Row::new(),
        vec![span(text, Ink::Text)],
        Row::new(),
    ];
    // Where to begin, for whoever sees this for the first time.
    let starts = [
        ("/", "zeigt alle Befehle"),
        ("Tab", "wechselt zu Änderungen, Aufgaben und Hilfe"),
        ("Strg+O", "zeigt jeden Schritt mit allen Details"),
    ];
    for (key, about) in starts {
        rows.push(vec![
            span(format!("   {key:<9}"), Ink::Accent),
            span(about, Ink::Dim),
        ]);
    }
    let mut notes = Vec::new();
    // Whoever has switched it off knows.
    let lane = app.lane();
    if lane.tools.sandbox().is_none() && app.isolation.runtime.is_none() {
        let text = "Befehle laufen mit deinen Rechten. Ist Podman oder Docker installiert, \
            sperrt Agento sie in einen Container.";
        notes.push((text.to_string(), Ink::Warn));
    } else if let Some(why) = &lane.no_space {
        let text = format!("Der Agent ändert das Projekt direkt, ohne Arbeitskopie. {why}");
        notes.push((clean(&text), Ink::Warn));
    }
    if lane.can_resume {
        notes.push((
            "/resume holt das letzte Gespräch zurück.".into(),
            Ink::Accent,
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
            Some((format!("llama.cpp lädt {model}.\n{text}"), Ink::Work))
        }
        (Link::Lost(_), Some(found)) if app.endpoint.start.is_empty() => {
            let (text, ink) = if found.models.is_empty() {
                let text = "Es läuft kein Modellserver, und Agento findet kein llama.cpp mit \
                    Modell.\nStarte llama.cpp einmal wie gewohnt. Agento merkt sich den Befehl \
                    und startet es ab dann selbst.";
                (text, Ink::Warn)
            } else {
                let text = "Welches Modell soll Agento starten? /model zeigt die Auswahl.\n\
                    Hast du llama.cpp schon eingerichtet? Dann starte es einmal wie gewohnt, \
                    und Agento übernimmt deine Einstellungen.";
                (text, Ink::Accent)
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
            return vec![vec![span(" Noch keine Aufgaben.", Ink::Dim)]];
        }
        return task_rows(tasks, " ", columns);
    }
    let mut rows = Vec::new();
    for (place, lane) in app.lanes.iter().enumerate() {
        if place > 0 {
            rows.push(Row::new());
        }
        let name = span(format!(" Agent {} ", lane.id), Ink::Accent);
        let (state, ink) = condition(lane);
        let mut row = vec![
            span(" ", Ink::Text),
            if place == app.chosen() {
                name.inverted()
            } else {
                name.bold()
            },
            span(format!(" {state}"), ink),
        ];
        if place == app.open {
            row.push(span("  geöffnet", Ink::Dim));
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
        Some(run) => (format!("arbeitet · {}", phase(&run.phase)), Ink::Work),
        None if lane.is_busy() => ("arbeitet".into(), Ink::Work),
        None if lane.conflict => ("Konflikt".into(), Ink::Warn),
        None if lane.held && unfinished => ("angehalten".into(), Ink::Warn),
        None if lane.waiting().next().is_some() => ("wartet".into(), Ink::Dim),
        None if lane.tasks.is_empty() => ("bereit".into(), Ink::Dim),
        None => ("fertig".into(), Ink::Good),
    }
}

/// The mark, the word and the color for the state of a task.
fn sign(state: State) -> (&'static str, &'static str, Ink) {
    match state {
        State::Waiting => ("○", "wartet", Ink::Dim),
        State::Running => ("●", "läuft", Ink::Work),
        State::Done => ("✓", "fertig", Ink::Good),
        State::Failed => ("✗", "Fehler", Ink::Bad),
        State::Cancelled => ("✗", "abgebrochen", Ink::Warn),
    }
}

/// A line for each task, after `indent`.
fn task_rows(tasks: &[Task], indent: &str, columns: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    for (i, task) in tasks.iter().enumerate() {
        let (mark, word, ink) = sign(task.state);
        let mut row = vec![
            span(format!("{indent}{mark} {word:<12}"), ink).bold(),
            span(format!("{:>2}  ", i + 1), Ink::Dim),
        ];
        let figures = task
            .figures
            .as_ref()
            .map_or(String::new(), |(s, d)| format!("  {}", figures(s, *d)));
        let free = columns.saturating_sub(row_width(&row) + width(&figures) + 1);
        let text = clean(task.text.lines().next().unwrap_or(""));
        let text = fit(&text, free);
        let pad = " ".repeat(free - width(&text));
        row.push(span(text + &pad, Ink::Text));
        row.push(span(figures, Ink::Dim));
        rows.push(row);
    }
    rows
}

fn help() -> Vec<Row> {
    let title = |text: &str| vec![span(format!(" {text}"), Ink::Text).bold()];
    let line = |key: &str, about: &str| {
        vec![
            span(format!("   {key:<21}"), Ink::Accent),
            span(about, Ink::Text),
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
            (
                Ink::Accent,
                "Bedienung, deine Eingaben, Code und geänderte Dateien",
            ),
            (Ink::Dim, "lesen, suchen und Nebensächliches"),
            (Ink::Work, "Befehle und laufende Arbeit"),
            (Ink::Warn, "Hinweise, die Aufmerksamkeit brauchen"),
            (Ink::Good, "Erfolg und neue Zeilen"),
            (Ink::Bad, "Fehler und entfernte Zeilen"),
        ]
        .map(|(ink, about)| {
            vec![
                span("   ", Ink::Text),
                span("    ", ink).inverted(),
                span(format!("  {about}"), Ink::Text),
            ]
        }),
    );
    rows
}
