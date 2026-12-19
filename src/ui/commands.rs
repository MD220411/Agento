//! The commands after a slash and their completions.

use super::screen::{self, Ink};
use super::{view, App, Link, View};
use crate::config::{self, Endpoint, Isolation, Runtime, ToolMode};
use crate::sandbox::{Fence, Sandbox};
use crate::server;
use std::path::PathBuf;

/// Name, arguments and purpose. A trailing argument means it is required.
pub const COMMANDS: &[(&str, &str, &str)] = &[
    (
        "new",
        "",
        "neues Gespräch; während der Arbeit oder mit Aufgabe ein neuer Agent",
    ),
    (
        "close",
        "",
        "ruhenden Agenten schließen, Ordner und Container freigeben",
    ),
    (
        "undo",
        "",
        "Änderungen der letzten Aufgabe zurücknehmen oder verwerfen",
    ),
    (
        "apply",
        "",
        "Änderungen einer unfertigen Aufgabe ins Projekt übernehmen",
    ),
    (
        "plan",
        "<Ziel>",
        "ein Ziel vom Planer in Aufgaben für mehrere Agenten zerlegen lassen",
    ),
    ("go", "", "den gezeigten Plan ausführen"),
    ("resume", "", "letztes Gespräch zurückholen"),
    ("model", "<Name>", "Modell wechseln oder starten"),
    ("server", "<Adresse>", "Modellserver wechseln"),
    ("steps", "<Zahl>", "Schrittlimit je Aufgabe"),
    ("tools", "<Modus>", "Tool-Aufrufe: native oder text"),
    ("network", "<an|aus>", "Netzwerk für Befehle im Container"),
    (
        "container",
        "<an|aus>",
        "Befehle im Container oder mit deinen Rechten ausführen",
    ),
    ("save", "", "Server und Modell in agento.toml sichern"),
    (
        "export",
        "",
        "Verlauf mit allen Details als Textdatei sichern",
    ),
    (
        "mouse",
        "",
        "die Maus neben dem Verlauf zeigen oder verbergen",
    ),
    ("quit", "", "beenden"),
];

impl App {
    /// Completions for the input as full line and explanation.
    pub fn menu(&self) -> Vec<(String, String)> {
        let line = self.input.text();
        if !line.starts_with('/') || line.contains('\n') {
            return Vec::new();
        }
        let options: Vec<(String, String)> = match line.split_once(' ') {
            None => COMMANDS
                .iter()
                .map(|(name, args, about)| {
                    let space = if args.is_empty() { "" } else { " " };
                    (format!("/{name}{space}"), about.to_string())
                })
                .collect(),
            Some(("/model", _)) => self.models(),
            Some(("/tools", _)) => vec![
                (
                    "/tools native".into(),
                    "der Server liefert die Aufrufe".into(),
                ),
                ("/tools text".into(), "Agento liest sie aus dem Text".into()),
            ],
            Some((command @ ("/network" | "/container"), _)) => {
                let (on, off) = match command {
                    "/network" => ("Befehle dürfen ins Netzwerk", "kein Netzwerk"),
                    _ => ("nur das Projekt ist sichtbar", "mit deinen Rechten"),
                };
                vec![
                    (format!("{command} an"), on.into()),
                    (format!("{command} aus"), off.into()),
                ]
            }
            _ => Vec::new(),
        };
        options
            .into_iter()
            .filter(|(option, _)| option.starts_with(&line))
            .collect()
    }

    /// Models the server offers and those that could be started instead.
    fn models(&self) -> Vec<(String, String)> {
        let (served, active) = match &self.link {
            Link::Ready(model) => (model.served(), model.name()),
            _ => (&[][..], ""),
        };
        let offered = served.iter().map(|name| {
            let about = if name == active { "aktiv" } else { "" };
            (format!("/model {name}"), about.to_string())
        });
        let startable = self.startable().iter().filter_map(|path| {
            let file = path.to_string_lossy();
            let name = server::title(&file);
            let folder = path.parent()?.display();
            let is_new = !served.iter().any(|s| s == name);
            is_new.then(|| (format!("/model {name}"), format!("starten aus {folder}")))
        });
        offered.chain(startable).collect()
    }

    pub fn command(&mut self, line: &str) {
        let (name, arg) = line.split_once(' ').unwrap_or((line, ""));
        let arg = arg.trim();
        self.view = View::History;
        self.scroll(isize::MAX);
        let busy = self.lane().is_busy();
        let working = self.lanes.iter().any(|lane| lane.is_busy());
        // Settings for containers reach a working agent with its next task.
        let later = if busy {
            " Gilt ab der nächsten Aufgabe."
        } else {
            ""
        };
        match name {
            "quit" => self.quit = true,
            "export" => self.export(),
            "save" => self.save_config(),
            "mouse" => self.mascot.on = !self.mascot.on,
            "new" => self.renew(arg),
            "plan" => self.plan(arg),
            "go" => self.go(),
            "steps" if arg.parse().is_ok_and(|n: usize| n > 0) => {
                self.limits.steps = arg.parse().unwrap_or(self.limits.steps);
                self.note(&format!("Schrittlimit: {arg}"), Ink::Orange);
            }
            "model" | "server" | "tools" if working => {
                self.note("Das geht erst, wenn kein Agent mehr arbeitet.", Ink::Copper)
            }
            "network" if arg == "an" || arg == "aus" => {
                let wanted = Isolation {
                    network: Some(arg == "an"),
                    ..self.isolation.clone()
                };
                let tools = &self.lane().tools;
                if tools.sandbox().is_none() && tools.fence().is_none() {
                    let text = "Ohne Container gilt das nicht: Befehle haben deine Rechte.";
                    self.note(text, Ink::Copper);
                } else if self.isolate(wanted) {
                    let text = format!("Netzwerk für Befehle: {arg}.{later}");
                    self.note(&text, Ink::Orange);
                }
            }
            "container" if arg == "an" || arg == "aus" => {
                let runtime = match arg {
                    "aus" => Some(Runtime::None),
                    _ => self.isolation.runtime.filter(|r| *r != Runtime::None),
                };
                let wanted = Isolation {
                    runtime,
                    ..self.isolation.clone()
                };
                if self.isolate(wanted) {
                    let found = Sandbox::find(&self.root, &self.lane().work, &self.isolation);
                    let fenced = arg == "an" && matches!(found, Ok(None));
                    let text = match fenced {
                        true => format!("Befehle laufen mit bwrap abgeschirmt.{later}"),
                        false => format!("Container für Befehle: {arg}.{later}"),
                    };
                    self.note(&text, Ink::Orange);
                }
            }
            "close" | "undo" | "apply" | "resume" if busy => self.note(
                "Das geht erst, wenn die laufende Aufgabe beendet ist.",
                Ink::Copper,
            ),
            "close" => self.close_lane(),
            "undo" => self.lane_mut().settle(true),
            "apply" => self.lane_mut().settle(false),
            "resume" if !self.lane().tasks.is_empty() => self.note(
                "Das geht nur in einem leeren Verlauf, direkt nach dem Start oder nach /new.",
                Ink::Copper,
            ),
            "resume" => self.restore(true, false),
            "model" if !arg.is_empty() => {
                let served = match &self.link {
                    Link::Ready(model) => model.served().iter().any(|name| name == arg),
                    _ => false,
                };
                let is_wanted = |path: &&PathBuf| server::title(&path.to_string_lossy()) == arg;
                let file = self.startable().iter().find(is_wanted).cloned();
                if let Some(file) = file.filter(|_| !served) {
                    self.launch(&file);
                } else {
                    self.note(&format!("Modell: {arg}"), Ink::Orange);
                    self.endpoint.model = arg.into();
                    self.connect();
                }
            }
            "server" if !arg.is_empty() => {
                // The conversations keep how they record calls.
                self.endpoint = Endpoint {
                    tools: self.endpoint.tools,
                    ..Endpoint::new(arg.into())
                };
                let user = self.user.as_deref().map(config::user_file);
                if let Some(Ok(user)) = user.map(|path| config::load(&path)) {
                    self.endpoint.start = config::start_for(&user, arg);
                }
                (self.untested, self.found) = (false, None);
                self.note(&format!("Modellserver: {arg}"), Ink::Orange);
                self.connect();
            }
            "tools" if arg == "native" || arg == "text" => {
                self.endpoint.tools = match arg {
                    "text" => ToolMode::Text,
                    _ => ToolMode::Native,
                };
                // The modes record calls differently, so a conversation
                // cannot change over.
                for lane in &mut self.lanes {
                    (lane.session, lane.restored) = (None, false);
                }
                self.note(
                    &format!("Tool-Aufrufe: {arg}. Ein neues Gespräch beginnt."),
                    Ink::Orange,
                );
                self.connect();
            }
            _ => {
                let usage = COMMANDS.iter().find(|(n, ..)| *n == name);
                let text = match usage {
                    Some((name, args, about)) => format!("/{name} {args} – {about}"),
                    None => format!("Den Befehl /{name} gibt es nicht. / zeigt alle."),
                };
                self.note(&text, Ink::Copper);
            }
        }
    }

    /// Puts changed settings for containers into effect: at once for the
    /// opened agent if it rests, otherwise with the next task.
    fn isolate(&mut self, isolation: Isolation) -> bool {
        let new = match Sandbox::find(&self.root, &self.lane().work, &isolation) {
            Ok(new) => new,
            Err(e) => {
                self.note(&e.to_string(), Ink::Red);
                return false;
            }
        };
        let fenced = Fence::find(&isolation, new.is_some()).is_some();
        if new.is_none() && !fenced && isolation.runtime != Some(Runtime::None) {
            let text = match cfg!(target_os = "linux") {
                true => "Dafür braucht Agento Podman, Docker oder bwrap.",
                false => "Dafür braucht Agento Podman oder Docker.",
            };
            self.note(text, Ink::Copper);
            return false;
        }
        if new.is_none() && self.lanes.len() > 1 {
            let text = "Ohne Container arbeitet nur ein Agent. Schließe vorher die anderen mit \
                /close.";
            self.note(text, Ink::Copper);
            return false;
        }
        self.isolation = isolation;
        for lane in &mut self.lanes {
            lane.stale = true;
        }
        if !self.lane().is_busy() {
            self.renew_sandbox(self.open);
        }
        true
    }

    fn save_config(&mut self) {
        let name = match &self.link {
            Link::Ready(model) => model.name(),
            _ => &self.endpoint.model,
        };
        let mut text = format!("[[endpoint]]\nurl = {:?}\n", self.endpoint.url);
        if !name.is_empty() {
            text += &format!("model = {name:?}\n");
        }
        if self.endpoint.tools == ToolMode::Text {
            text += "tools = \"text\"\n";
        }
        let path = self.config.display().to_string();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.config);
        match file.and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes())) {
            Ok(()) => self.note(&format!("Gesichert: {path}"), Ink::Green),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => self.note(
                &format!("{path} gibt es schon und bleibt unverändert. Trage dort ein:\n{text}"),
                Ink::Copper,
            ),
            Err(e) => self.note(&format!("{path}: {e}"), Ink::Red),
        }
    }

    /// Writes the history to `.agento/`, which keeps itself out of Git.
    fn export(&mut self) {
        let rows = view::transcript(&self.lane().items, 120, true);
        let text: String = rows.iter().map(|row| screen::plain(row) + "\n").collect();
        let dir = self.root.join(".agento");
        let path = dir.join("verlauf.txt");
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join(".gitignore"), "*\n"))
            .and_then(|()| std::fs::write(&path, text));
        match written {
            Ok(()) => self.note(&format!("Gesichert: {}", path.display()), Ink::Green),
            Err(e) => self.note(&format!("{}: {e}", path.display()), Ink::Red),
        }
    }
}
