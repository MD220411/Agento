//! The history as rows: each task with its steps, the results of tool
//! calls and the text of the model.

use crate::model::{prose, Args};
use crate::ui::screen::{char_width, clean, fit, row_width, span, width, Ink, Row, Span};
use crate::ui::{Item, State};
use crate::worker::Stats;
use crate::workspace::FileChange;
use std::collections::HashMap;
use std::time::Duration;

/// A tool call as shown in the history.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Call {
    pub name: String,
    pub args: Args,
    pub result: Option<(String, Duration)>,
}

/// Rows of a change or output shown with details.
const DETAILED: usize = 400;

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
        let (mut added, mut removed) = (0, HashMap::<&str, usize>::new());
        // All removed lines come first.
        for (sign, line) in self.diff() {
            if sign == '−' {
                *removed.entry(line).or_default() += 1;
            } else if let Some(same) = removed.get_mut(line).filter(|n| **n > 0) {
                *same -= 1;
            } else {
                added += 1;
            }
        }
        (added, removed.values().sum())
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
        push_limited(&mut rows, call.diff(), DETAILED, false, |(sign, line)| {
            let ink = if sign == '+' { Ink::Green } else { Ink::Red };
            vec![span(format!("     {sign} {}", clean(line)), ink)]
        });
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
            let lines = command.lines().collect();
            push_limited(&mut rows, lines, DETAILED, false, |l| {
                vec![bar(Ink::Gold), span(l, Ink::Gold)]
            });
        }
        let text = clean(output);
        push_limited(&mut rows, text.lines().collect(), DETAILED, false, |l| {
            vec![bar(ink), span(l, Ink::Cream)]
        });
    } else if code.is_some() {
        // The last lines usually say what went wrong.
        let text = clean(output);
        let lines = text.lines().skip(1).filter(|l| !l.trim().is_empty());
        push_limited(&mut rows, lines.collect(), 4, true, |l| {
            vec![bar(Ink::Red), span(l, Ink::Cream)]
        });
    }
    rows
}

/// Appends rows for at most `limit` lines, from the start or the end, and
/// says how many are missing. Only those shown are made into rows: a file
/// can have many thousand lines, and this runs for every frame.
fn push_limited<T>(
    rows: &mut Vec<Row>,
    mut more: Vec<T>,
    limit: usize,
    end: bool,
    row: impl Fn(T) -> Row,
) {
    let hidden = more.len().saturating_sub(limit);
    if end {
        rows.extend(more.drain(hidden..).map(row));
        return;
    }
    more.truncate(limit);
    rows.extend(more.into_iter().map(row));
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

/// Appends rows below an empty one.
pub(super) fn add_block(rows: &mut Vec<Row>, block: Vec<Row>) {
    if !rows.is_empty() && !block.is_empty() {
        rows.push(Row::new());
    }
    rows.extend(block);
}

/// Puts `head` before the first row and `tail` before the others.
pub(super) fn indent(rows: Vec<Row>, head: Span, tail: Span) -> Vec<Row> {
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
        // Deep indentation would leave no room for the text.
        let depth = width(&line[..line.len() - content.len()]).min(columns / 2);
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

pub(super) fn figures(stats: &Stats, elapsed: Duration) -> String {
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

pub(super) fn seconds(d: Duration) -> String {
    match d.as_secs() {
        0..=9 => format!("{:.1} s", d.as_secs_f32()).replace('.', ","),
        s @ 10..=59 => format!("{s} s"),
        s => format!("{}:{:02} min", s / 60, s % 60),
    }
}

/// A number with dots between the thousands.
pub(super) fn number(n: u64) -> String {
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
    use super::*;
    use crate::ui::screen::plain;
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
