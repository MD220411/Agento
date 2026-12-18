//! The interactive interface: state, keys and commands.

mod input;
mod mascot;
pub mod saved;
pub mod screen;
pub mod view;

use crate::config::{self, Endpoint, Isolation, Limits, Result, Runtime, ToolMode};
use crate::model::Model;
use crate::sandbox::Sandbox;
use crate::server::{self, Failure, Found, Host};
use crate::tools::Tools;
use crate::worker::{self, Session, Stats, Wait};
use crate::workspace::{git, FileChange, Outcome, Place, Workspace};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use input::Input;
use saved::Saved;
use screen::{clean, span, Ink, Row, Screen};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::{Notify, Semaphore};
use tokio::task::AbortHandle;

/// What the interface is opened with.
pub struct Setup {
    pub root: PathBuf,
    pub config: PathBuf,
    /// The folder with the user's own config.
    pub user: Option<PathBuf>,
    pub endpoint: Endpoint,
    pub limits: Limits,
    pub isolation: Isolation,
    pub exec: config::Allowed,
    pub sandbox: Option<Arc<Sandbox>>,
    /// Or why the agent has to work in the project itself.
    pub space: std::result::Result<Workspace, String>,
}

/// What became of the changes of a task.
pub struct Settled {
    outcome: std::result::Result<Option<Outcome>, String>,
    /// There are changes that the project does not have.
    open: bool,
}

type Space = Arc<tokio::sync::Mutex<Workspace>>;

const OPEN: &str =
    "Die Änderungen der letzten Aufgabe sind noch nicht im Projekt. „weiter“ setzt die \
    Arbeit fort, /apply übernimmt sie so, /undo verwirft sie.";

/// Everything that can happen, in one queue.
enum Msg {
    Input(Event),
    /// The terminal is gone.
    Closed,
    /// Result of a connection attempt and the number of the server change.
    Link(usize, std::result::Result<Arc<Model>, Failure>),
    /// The server is being started.
    Starting(usize),
    /// The command of a server that somebody else has started.
    Running(usize, Option<Vec<String>>),
    Found(Found),
    /// The state of the container has changed; the text says why it failed.
    Sandbox(Option<String>),
    Agent(worker::Event),
    /// The result is missing if the task was cancelled.
    Finished(Box<Session>, Option<Result<String>>, Settled),
    /// Result of `/undo`, if true, or `/apply`.
    Settled(bool, Settled),
    Changes(Changes),
}

/// Name, arguments and purpose. A trailing argument means it is required.
const COMMANDS: &[(&str, &str, &str)] = &[
    (
        "new",
        "",
        "neues Gespräch: Verlauf, Kontext und Warteschlange leeren",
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

#[derive(Clone, Copy, PartialEq)]
pub enum View {
    History,
    Changes,
    Tasks,
    Help,
}

impl View {
    const ALL: [View; 4] = [View::History, View::Changes, View::Tasks, View::Help];

    fn title(self) -> &'static str {
        match self {
            View::History => "Verlauf",
            View::Changes => "Änderungen",
            View::Tasks => "Aufgaben",
            View::Help => "Hilfe",
        }
    }
}

/// Scroll position of a view.
#[derive(Clone, Copy, Default)]
struct Pane {
    top: usize,
    height: usize,
    total: usize,
    /// Stay at the end while content is added.
    follow: bool,
}

impl Pane {
    fn last(&self) -> usize {
        self.total.saturating_sub(self.height)
    }

    fn arrange(mut self, total: usize, height: usize) -> Self {
        (self.total, self.height) = (total, height);
        if self.follow || self.top > self.last() {
            self.top = self.last();
        }
        self
    }

    fn scroll(mut self, rows: isize, follow: bool) -> Self {
        self.top = self.top.saturating_add_signed(rows).min(self.last());
        self.follow = follow && self.top == self.last();
        self
    }

    fn below(&self) -> usize {
        self.last() - self.top.min(self.last())
    }
}

enum Link {
    Connecting,
    Starting(Instant),
    Ready(Arc<Model>),
    Lost(String),
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum State {
    Waiting,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Task {
    text: String,
    state: State,
    figures: Option<(Stats, Duration)>,
}

#[derive(PartialEq)]
enum Phase {
    /// Before the first step.
    Copying,
    Reading,
    Thinking,
    Answering,
    Drafting(String, usize),
    Tool,
    Waiting(Wait),
}

struct Run {
    task: usize,
    step: usize,
    phase: Phase,
    started: Instant,
    cancel: Arc<Notify>,
    /// The run has waited for the server, which was then asked to come back.
    revived: bool,
    /// Where the items of the current step begin, so a retry drops only those.
    shown: usize,
}

#[derive(Serialize, Deserialize)]
pub enum Item {
    User(String),
    Thought(String),
    Text(String),
    Call(view::Call),
    End {
        state: State,
        text: String,
        stats: Stats,
        elapsed: Duration,
        files: Vec<FileChange>,
    },
    Note(String, Ink),
}

/// The state of the project according to Git.
#[derive(Default)]
struct Changes {
    files: usize,
    branch: String,
    rows: Vec<Row>,
    /// Positions of the file names in `rows`.
    titles: Vec<usize>,
}

/// The state of the interface.
pub struct App {
    root: PathBuf,
    project: String,
    config: PathBuf,
    user: Option<PathBuf>,
    host: Arc<Host>,
    /// Models that could be started, once somebody has looked for them.
    found: Option<Found>,
    searching: bool,
    /// The start command is new and worth keeping if it works.
    untested: bool,
    /// As configured; the model in `link` has the missing parts filled in.
    endpoint: Endpoint,
    limits: Limits,
    link: Link,
    links: usize,
    connecting: Option<AbortHandle>,
    isolation: Isolation,
    preparing: Option<AbortHandle>,
    tools: Arc<Tools>,
    space: Option<Space>,
    /// Why there is none.
    no_space: Option<String>,
    /// The folder of the copy, or the project without one.
    work: PathBuf,
    /// The folder for the saved conversation.
    folder: Option<PathBuf>,
    /// There are changes that the project does not have.
    open: bool,
    /// Changes are being taken over or back.
    settling: bool,
    /// The next session continues the saved conversation.
    restored: bool,
    can_resume: bool,
    session: Option<Session>,
    /// Told to the model with the next task.
    remark: Option<String>,
    tasks: Vec<Task>,
    /// After a cancelled or failed task the queue waits for the human.
    held: bool,
    running: Option<Run>,
    items: Vec<Item>,
    past: view::Past,
    /// Calls without a result yet: their number and position in `items`.
    calls: Vec<(usize, usize)>,
    input: Input,
    selected: usize,
    view: View,
    panes: [Cell<Pane>; 4],
    detail: bool,
    changes: Changes,
    used: u64,
    speed: f32,
    tx: UnboundedSender<Msg>,
    mascot: mascot::Mascot,
    quit: bool,
}

pub async fn run(mut setup: Setup) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("Die Oberfläche braucht ein Terminal. In Skripten hilft `agento task`.".into());
    }
    let (tx, mut rx) = unbounded_channel();
    let pending = match &mut setup.space {
        Ok(space) => space.pending().await.ok(),
        Err(_) => None,
    };
    // Commands wait until the runtime has said what it can carry, while the
    // container starts anyway.
    let queue = Arc::new(Semaphore::new(0));
    let (places, exec, sandbox) = (queue.clone(), setup.exec, setup.sandbox.clone());
    tokio::spawn(async move {
        let heavy = exec.heavy(crate::tools::heavy(sandbox.as_deref()));
        places.add_permits(heavy.await);
    });
    let mut app = App::new(setup, queue, tx.clone());
    let mut screen = Screen::open()?;
    read_input(tx);
    app.connect();
    app.prepare(None);
    let pending = pending.map(|p| (p.place, p.files));
    // Agento ended while it wrote the changes of a task into the project,
    // and they have all arrived.
    let landed = matches!(&pending, Some((Place::Project, files)) if !files.is_empty());
    app.restore(false, landed);
    match pending {
        Some((Place::Conflict(files), _)) => app.conflict(&files),
        Some((_, files)) if landed => {
            let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
            app.note(&format!("Übernommen: {}", names.join(", ")), Ink::Green);
        }
        _ if app.open => app.note(OPEN, Ink::Copper),
        _ => {}
    }
    app.warm_up();
    app.load_changes();

    // While an agent works, the screen is refreshed at a fixed rate, however
    // fast the model writes. Otherwise it changes only with input.
    let mut tick = tokio::time::interval(Duration::from_millis(80));
    let closing = crate::closing();
    tokio::pin!(closing);
    let mut closed = false;
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The mouse moves all the time, but slowly.
    let mut idle = tokio::time::interval(Duration::from_millis(200));
    idle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while !app.quit {
        let (width, height) = crossterm::terminal::size()?;
        let (rows, cursor) = view::frame(&mut app, width.into(), height.into());
        screen.draw(rows, width.into(), cursor)?;
        loop {
            tokio::select! {
                Some(msg) = rx.recv() => {
                    let mut urgent = app.handle(msg);
                    while let Ok(msg) = rx.try_recv() {
                        urgent |= app.handle(msg);
                    }
                    if urgent {
                        break;
                    }
                }
                _ = tick.tick(), if app.is_busy() => break,
                _ = idle.tick(), if app.mascot.drawn && !app.is_busy() => break,
                () = &mut closing => {
                    (app.quit, closed) = (true, true);
                    break;
                }
            }
        }
    }
    drop(screen);
    if let Some(connecting) = app.connecting.take() {
        connecting.abort();
    }
    if let Some(preparing) = app.preparing.take() {
        preparing.abort();
    }
    app.cancel();
    app.save();
    // Nobody could read it any more.
    if !closed {
        app.farewell();
    }
    let sandbox = app.tools.sandbox();
    let close = async {
        if let Some(sandbox) = sandbox {
            sandbox.close().await;
            sandbox.stop_machine().await;
        }
    };
    tokio::join!(app.host.stop(), close);
    Ok(())
}

/// Reads the keyboard on a thread of its own, because the call blocks.
fn read_input(tx: UnboundedSender<Msg>) {
    let is_enter = |e: &Event| {
        matches!(e, Event::Key(k) if k.code == KeyCode::Enter
            && k.modifiers.is_empty()
            && k.kind == KeyEventKind::Press)
    };
    let is_release = |e: &Event| matches!(e, Event::Key(k) if k.kind == KeyEventKind::Release);
    std::thread::spawn(move || {
        let mut next = None;
        while let Ok(mut event) = next.take().map_or_else(event::read, Ok) {
            // The Windows console delivers pasted text as key presses. An
            // Enter with more input right behind it is part of such a text.
            if cfg!(windows) && is_enter(&event) {
                let soon = Duration::from_millis(5);
                while next.is_none() && event::poll(soon).unwrap_or(false) {
                    next = event::read().ok().filter(|e| !is_release(e));
                }
                if let Some(Event::Key(key)) = &next {
                    event = Event::Paste("\n".into());
                    // The second half of a Windows line end.
                    if key.code == KeyCode::Enter && key.modifiers == KeyModifiers::CONTROL {
                        next = None;
                    }
                }
            }
            if tx.send(Msg::Input(event)).is_err() {
                return;
            }
        }
        // Without a terminal nobody can use the interface any more.
        let _ = tx.send(Msg::Closed);
    });
}

impl App {
    /// `queue` holds the places for shell commands.
    fn new(setup: Setup, queue: Arc<Semaphore>, tx: UnboundedSender<Msg>) -> Self {
        let project = setup.root.file_name().map_or_else(
            || setup.root.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let history = Pane {
            follow: true,
            ..Pane::default()
        };
        let (space, no_space) = match setup.space {
            Ok(space) => (Some(space), None),
            Err(e) => (None, Some(e)),
        };
        App {
            work: space.as_ref().map_or(setup.root.clone(), Workspace::copy),
            folder: space.as_ref().map(|s| s.dir().to_path_buf()),
            open: space.as_ref().is_some_and(Workspace::is_open),
            space: space.map(|space| Arc::new(tokio::sync::Mutex::new(space))),
            no_space,
            settling: false,
            restored: false,
            can_resume: false,
            tools: Arc::new(
                Tools::new(setup.root.clone(), &setup.limits, setup.sandbox).queue(queue),
            ),
            isolation: setup.isolation,
            preparing: None,
            root: setup.root,
            project: clean(&project),
            config: setup.config,
            host: Arc::new(Host::new(setup.user.clone())),
            user: setup.user,
            found: None,
            searching: false,
            untested: false,
            endpoint: setup.endpoint,
            limits: setup.limits,
            link: Link::Connecting,
            links: 0,
            connecting: None,
            session: None,
            remark: None,
            tasks: Vec::new(),
            held: false,
            running: None,
            items: Vec::new(),
            past: view::Past::default(),
            calls: Vec::new(),
            input: Input::default(),
            selected: 0,
            view: View::History,
            panes: [
                Cell::new(history),
                Cell::default(),
                Cell::default(),
                Cell::default(),
            ],
            detail: false,
            changes: Changes::default(),
            used: 0,
            speed: 0.0,
            tx,
            mascot: mascot::Mascot::new(),
            quit: false,
        }
    }

    /// Connects to the configured server, starting it if necessary and trying
    /// again until it answers.
    fn connect(&mut self) {
        self.link = Link::Connecting;
        self.links += 1;
        let (number, tx, host) = (self.links, self.tx.clone(), self.host.clone());
        let mut endpoint = self.endpoint.clone();
        let connecting = tokio::spawn(async move {
            let loading = || {
                let _ = tx.send(Msg::Starting(number));
            };
            loop {
                let result = host.connect(&mut endpoint, &loading).await;
                let connected = result.is_ok();
                let msg = Msg::Link(number, result.map(Arc::new));
                if tx.send(msg).is_err() || connected {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
        if let Some(previous) = self.connecting.replace(connecting.abort_handle()) {
            previous.abort();
        }
    }

    /// Copies the project ahead of the first task.
    fn warm_up(&self) {
        let in_copy = self.tools.sandbox().is_some();
        if let Some(space) = self.space.clone() {
            tokio::spawn(async move { space.lock().await.warm_up(in_copy).await });
        }
    }

    fn save(&self) {
        // Nothing has happened yet; the previous conversation stays.
        let Some(folder) = self.folder.as_ref().filter(|_| !self.tasks.is_empty()) else {
            return;
        };
        let text_mode = self.endpoint.tools == ToolMode::Text;
        saved::save(folder, &self.tasks, &self.items, self.used, text_mode);
    }

    /// Brings the saved conversation back if something in it is unfinished,
    /// or if the human wants it. With `landed`, the running task has ended
    /// and its changes are in the project.
    fn restore(&mut self, wanted: bool, landed: bool) {
        let saved = self.folder.as_deref().and_then(saved::load);
        self.can_resume = saved.is_some();
        let unfinished = self.folder.as_deref().is_some_and(Workspace::is_unfinished);
        let Some(saved) = saved.filter(|_| wanted || self.open || unfinished) else {
            if wanted {
                self.note("Es gibt kein gespeichertes Gespräch.", Ink::Copper);
            }
            return;
        };
        let Saved {
            mut tasks,
            items,
            used,
            text_mode,
        } = saved;
        let mut stopped = false;
        for task in &mut tasks {
            if task.state == State::Running && landed {
                task.state = State::Done;
            } else if task.state == State::Running {
                task.state = State::Cancelled;
                stopped = true;
            }
        }
        (self.tasks, self.items, self.used) = (tasks, items, used);
        self.past = view::Past::default();
        // The modes record calls differently.
        self.restored = text_mode == (self.endpoint.tools == ToolMode::Text);
        self.held = true;
        let waiting = self.waiting().count();
        let text = match waiting {
            _ if stopped && self.open => "Agento wurde vor dem Ende der Aufgabe beendet.".into(),
            _ if stopped => "Agento wurde vor dem Ende der Aufgabe beendet. „weiter“ setzt sie \
                fort, /new beginnt ein neues Gespräch."
                .into(),
            0 => "Hier geht das letzte Gespräch weiter.".into(),
            1 => "Eine Aufgabe wartet noch. Enter beginnt sie.".into(),
            n => format!("{n} Aufgaben warten noch. Enter beginnt sie."),
        };
        self.note(&text, Ink::Orange);
    }

    /// Starts the container ahead of the first command, after closing the one
    /// it replaces.
    fn prepare(&mut self, old: Option<Arc<Sandbox>>) {
        let (tx, new) = (self.tx.clone(), self.tools.sandbox());
        let preparing = tokio::spawn(async move {
            if let Some(old) = old {
                old.close().await;
                // No sandbox is left to stop the machine at the end.
                if new.is_none() {
                    old.stop_machine().await;
                }
            }
            if let Some(new) = new {
                let report = |_: &str| {
                    let _ = tx.send(Msg::Sandbox(None));
                };
                let failure = new.prepare(&report).await.err();
                let _ = tx.send(Msg::Sandbox(failure));
            }
        });
        if let Some(previous) = self.preparing.replace(preparing.abort_handle()) {
            previous.abort();
        }
    }

    /// Puts changed settings for the container into effect.
    fn isolate(&mut self, isolation: Isolation) -> bool {
        let new = match Sandbox::find(&self.root, &self.work, &isolation) {
            Ok(new) => new.map(Arc::new),
            Err(e) => {
                self.note(&e.to_string(), Ink::Red);
                return false;
            }
        };
        if new.is_none() && isolation.runtime != Some(Runtime::None) {
            self.note("Dafür braucht Agento Podman oder Docker.", Ink::Copper);
            return false;
        }
        let old = self.tools.sandbox();
        self.isolation = isolation;
        self.tools.set_sandbox(new);
        self.prepare(old);
        true
    }

    fn connected(&mut self, model: Arc<Model>) {
        self.endpoint.url = model.url().into();
        self.link = Link::Ready(model);
        let port = config::local_port(&self.endpoint.url);
        if self.untested {
            self.keep_start();
        } else if let Some(port) = port.filter(|_| self.endpoint.start.is_empty()) {
            let (number, tx) = (self.links, self.tx.clone());
            tokio::task::spawn_blocking(move || {
                let _ = tx.send(Msg::Running(number, server::running(port)));
            });
        }
        self.start();
    }

    fn disconnected(&mut self, failure: Failure) {
        // The first line says what, the others why.
        let title = failure.text.lines().next().unwrap_or("").to_string();
        if title != failure.text {
            self.note(&failure.text, Ink::Red);
            self.note("Mit /model startest du ein anderes Modell.", Ink::Orange);
        }
        self.link = Link::Lost(title);
        if failure.absent && self.endpoint.start.is_empty() && self.found.is_none() {
            self.search();
        }
    }

    /// Looks for models on this computer.
    fn search(&mut self) {
        if !std::mem::replace(&mut self.searching, true) {
            let (url, tx) = (self.endpoint.url.clone(), self.tx.clone());
            tokio::spawn(async move {
                let _ = tx.send(Msg::Found(server::search(&url).await));
            });
        }
    }

    /// Starts the only model there is, or lets the human choose.
    fn choose(&mut self, found: Found) {
        let models = found.models.clone();
        self.found = Some(found);
        self.searching = false;
        if matches!(self.link, Link::Ready(_)) || !self.endpoint.start.is_empty() {
            return;
        }
        match &models[..] {
            [] => {}
            [model] => self.launch(model),
            _ if self.input.is_empty() => self.input.set("/model "),
            _ => {}
        }
    }

    /// Starts llama.cpp with a model, in place of one Agento has started before.
    fn launch(&mut self, model: &Path) {
        let Some(found) = &self.found else { return };
        self.endpoint.url = found.url.clone();
        self.endpoint.start = found.command(model);
        self.endpoint.model.clear();
        self.endpoint.context = 0;
        self.untested = true;
        self.connect();
    }

    /// Writes the start command to the user's config, so that the next start
    /// needs no question.
    fn keep_start(&mut self) {
        self.untested = false;
        let Some(dir) = &self.user else { return };
        let path = config::user_file(dir).display().to_string();
        match config::remember_start(dir, &self.endpoint.url, &self.endpoint.start) {
            Ok(true) => {
                let text = "Agento startet llama.cpp ab jetzt selbst, so wie es gerade läuft.";
                self.note(&format!("{text}\nGespeichert in {path}"), Ink::Green);
            }
            Ok(false) => {
                let text = "Gilt, bis du Agento beendest. Dauerhaft: `start` ändern in";
                self.note(&format!("{text} {path}"), Ink::Orange);
            }
            Err(e) => self.note(&format!("Startbefehl nicht gespeichert: {e}"), Ink::Red),
        }
    }

    /// Models that Agento can start because no foreign server is in the way.
    fn startable(&self) -> &[PathBuf] {
        let free = !matches!(self.link, Link::Ready(_)) || self.host.is_running();
        let found = self.found.as_ref().filter(|_| free);
        found.map_or(&[], |found| &found.models)
    }

    /// Whether the screen changes without input.
    fn is_busy(&self) -> bool {
        self.running.is_some() || matches!(self.link, Link::Starting(_))
    }

    fn load_changes(&self) {
        let (root, tx, space) = (self.root.clone(), self.tx.clone(), self.space.clone());
        tokio::spawn(async move {
            let diff = match space {
                Some(space) => space.lock().await.diff().await,
                None => Ok(None),
            };
            // While a command runs, files may not be readable yet.
            if let Ok(diff) = diff {
                let _ = tx.send(Msg::Changes(Changes::load(&root, diff).await));
            }
        });
    }

    /// Returns whether the screen must be redrawn at once.
    fn handle(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => self.key(key),
            Msg::Input(Event::Paste(text)) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                self.input.insert(&clean(&text));
            }
            Msg::Input(_) => {}
            Msg::Closed => self.quit = true,
            Msg::Link(number, result) if number == self.links => match result {
                Ok(model) => self.connected(model),
                Err(failure) => self.disconnected(failure),
            },
            Msg::Starting(number) if number == self.links => {
                self.link = Link::Starting(Instant::now());
            }
            Msg::Running(number, Some(command)) if number == self.links => {
                self.endpoint.start = command;
                self.keep_start();
            }
            Msg::Link(..) | Msg::Starting(_) | Msg::Running(..) => {}
            Msg::Found(found) => self.choose(found),
            Msg::Sandbox(None) => {}
            Msg::Sandbox(Some(failure)) => {
                self.note(&failure, Ink::Red);
                self.note(
                    "Der Agent kann so keine Befehle ausführen. /container an versucht es \
                    noch einmal, /container aus führt sie mit deinen Rechten direkt aus.",
                    Ink::Orange,
                );
            }
            Msg::Agent(event) => {
                self.progress(event);
                return false;
            }
            Msg::Finished(session, result, settled) => self.finish(*session, result, settled),
            Msg::Settled(undo, settled) => self.settled(undo, settled),
            Msg::Changes(changes) => self.changes = changes,
        }
        true
    }

    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let menu = self.menu();
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if self.running.is_some() {
                    self.cancel();
                } else if self.input.is_empty() {
                    self.quit = true;
                } else {
                    self.input.set("");
                }
            }
            KeyCode::Char('d') if ctrl => self.quit |= self.input.is_empty(),
            KeyCode::Char('o') if ctrl => self.detail = !self.detail,
            KeyCode::Char('p') if ctrl => self.input.recall(true),
            KeyCode::Char('n') if ctrl => self.input.recall(false),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('w') if ctrl => self.input.delete_word(),
            KeyCode::Char('u') if ctrl => self.input.delete_to_start(),
            KeyCode::Char('j') if ctrl => self.input.insert("\n"),
            // AltGr arrives as Ctrl+Alt on Windows and types characters.
            KeyCode::Char(c) if ctrl == alt => self.input.insert(&c.to_string()),
            KeyCode::Char(_) => {}
            KeyCode::Enter if !key.modifiers.is_empty() => {
                self.input.insert("\n");
            }
            KeyCode::Enter => self.enter(&menu),
            KeyCode::Esc if self.running.is_some() && menu.is_empty() => self.cancel(),
            KeyCode::Esc => self.input.set(""),
            KeyCode::Tab if !menu.is_empty() => {
                self.input.set(&menu[self.selected.min(menu.len() - 1)].0);
            }
            KeyCode::Tab => self.switch(1),
            KeyCode::BackTab => self.switch(3),
            KeyCode::Up if !menu.is_empty() => {
                self.selected = self.selected.checked_sub(1).unwrap_or(menu.len() - 1);
                return;
            }
            KeyCode::Down if !menu.is_empty() => {
                self.selected = (self.selected + 1) % menu.len();
                return;
            }
            KeyCode::Up if ctrl => self.input.recall(true),
            KeyCode::Down if ctrl => self.input.recall(false),
            KeyCode::Up => {
                if !self.input.vertical(false) {
                    self.scroll(-1);
                }
            }
            KeyCode::Down => {
                if !self.input.vertical(true) {
                    self.scroll(1);
                }
            }
            KeyCode::PageUp => self.scroll(1 - self.pane().height as isize),
            KeyCode::PageDown => self.scroll(self.pane().height as isize - 1),
            KeyCode::Home if ctrl => self.scroll(isize::MIN),
            KeyCode::End if ctrl => self.scroll(isize::MAX),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Left if ctrl => self.input.word_left(),
            KeyCode::Right if ctrl => self.input.word_right(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => self.input.right(),
            KeyCode::Backspace if ctrl || alt => self.input.delete_word(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            _ => return,
        }
        self.selected = 0;
        let local = config::local_port(&self.endpoint.url).is_some();
        if local && self.found.is_none() && self.input.text().starts_with("/model ") {
            self.search();
        }
    }

    fn pane(&self) -> Pane {
        self.panes[self.view as usize].get()
    }

    fn scroll(&self, rows: isize) {
        let follow = self.view == View::History;
        self.panes[self.view as usize].set(self.pane().scroll(rows, follow));
    }

    fn switch(&mut self, steps: usize) {
        self.view = View::ALL[(self.view as usize + steps) % View::ALL.len()];
        if self.view == View::Changes {
            self.load_changes();
        }
    }

    /// Completions for the input as full line and explanation.
    fn menu(&self) -> Vec<(String, String)> {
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

    fn enter(&mut self, menu: &[(String, String)]) {
        if let Some((option, _)) = menu.get(self.selected) {
            let option = option.clone();
            self.input.set(&option);
            if option.ends_with(' ') {
                return;
            }
        }
        let text = self.input.take();
        // `/home/me` is a path and no command.
        let is_command = |line: &&str| !line.split(' ').next().unwrap_or("").contains('/');
        if let Some(command) = text.strip_prefix('/').filter(is_command) {
            self.command(command);
            return;
        }
        if !text.is_empty() {
            // After a cancelled task the new one is most likely its
            // correction, so it goes before those already waiting.
            let next = self.tasks.iter().position(|t| t.state == State::Waiting);
            let place = next.filter(|_| self.held).unwrap_or(self.tasks.len());
            let task = Task {
                text,
                state: State::Waiting,
                figures: None,
            };
            self.tasks.insert(place, task);
            self.save();
            self.view = View::History;
            self.scroll(isize::MAX);
        }
        self.held = false;
        self.start();
    }

    fn command(&mut self, line: &str) {
        let (name, arg) = line.split_once(' ').unwrap_or((line, ""));
        let arg = arg.trim();
        self.view = View::History;
        self.scroll(isize::MAX);
        let busy = self.running.is_some() || self.settling;
        match name {
            "quit" => self.quit = true,
            "export" => self.export(),
            "save" => self.save_config(),
            "mouse" => self.mascot.on = !self.mascot.on,
            _ if busy => self.note(
                "Das geht erst, wenn die laufende Aufgabe beendet ist.",
                Ink::Copper,
            ),
            "new" if self.open => self.note(
                "Vorher brauchen die offenen Änderungen eine Entscheidung: /apply übernimmt \
                sie ins Projekt, /undo verwirft sie.",
                Ink::Copper,
            ),
            "new" => {
                self.session = None;
                self.remark = None;
                self.tasks.clear();
                self.items.clear();
                self.past = view::Past::default();
                self.calls.clear();
                self.used = 0;
                self.held = false;
                self.restored = false;
                if let Some(folder) = &self.folder {
                    Workspace::set_unfinished(folder, false);
                }
            }
            "undo" => self.settle(true),
            "apply" => self.settle(false),
            "resume" if !self.tasks.is_empty() => self.note(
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
                self.endpoint = Endpoint::new(arg.into());
                let user = self.user.as_deref().map(config::user_file);
                if let Some(Ok(user)) = user.map(|path| config::load(&path)) {
                    self.endpoint.start = config::start_for(&user, arg);
                }
                (self.untested, self.found) = (false, None);
                self.note(&format!("Modellserver: {arg}"), Ink::Orange);
                self.connect();
            }
            "steps" if arg.parse().is_ok_and(|n: usize| n > 0) => {
                self.limits.steps = arg.parse().unwrap_or(self.limits.steps);
                self.note(&format!("Schrittlimit: {arg}"), Ink::Orange);
            }
            "tools" if arg == "native" || arg == "text" => {
                self.endpoint.tools = match arg {
                    "text" => ToolMode::Text,
                    _ => ToolMode::Native,
                };
                // The modes record calls differently, so a conversation
                // cannot change over.
                self.session = None;
                self.note(
                    &format!("Tool-Aufrufe: {arg}. Ein neues Gespräch beginnt."),
                    Ink::Orange,
                );
                self.connect();
            }
            "network" if arg == "an" || arg == "aus" => {
                let wanted = Isolation {
                    network: Some(arg == "an"),
                    ..self.isolation.clone()
                };
                if self.tools.sandbox().is_none() {
                    let text = "Ohne Container gilt das nicht: Befehle haben deine Rechte.";
                    self.note(text, Ink::Copper);
                } else if self.isolate(wanted) {
                    self.note(&format!("Netzwerk für Befehle: {arg}"), Ink::Orange);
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
                    self.note(&format!("Container für Befehle: {arg}"), Ink::Orange);
                }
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

    fn note(&mut self, text: &str, ink: Ink) {
        self.push(Item::Note(text.into(), ink));
    }

    fn push(&mut self, item: Item) {
        self.items.push(item);
    }

    /// Takes changes back, or over into the project.
    fn settle(&mut self, undo: bool) {
        let Some(space) = self.space.clone() else {
            let why = self.no_space.clone().unwrap_or_default();
            self.note(
                &format!("Das geht in diesem Projekt nicht: {why}"),
                Ink::Copper,
            );
            return;
        };
        self.settling = true;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut space = space.lock().await;
            let outcome = if undo {
                space.undo().await
            } else if space.is_open() {
                space.finish().await.map(Some)
            } else {
                Ok(None)
            };
            let open = space.is_open();
            let _ = tx.send(Msg::Settled(undo, Settled { outcome, open }));
        });
    }

    fn settled(&mut self, undo: bool, settled: Settled) {
        self.settling = false;
        self.open = settled.open;
        match settled.outcome {
            Err(e) => self.note(&e, Ink::Red),
            Ok(None) if undo => self.note("Es gibt nichts zurückzunehmen.", Ink::Copper),
            Ok(None) => self.note("Das Projekt hat schon alle Änderungen.", Ink::Copper),
            Ok(Some(Outcome { files, place })) => {
                let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
                let names = names.join(", ");
                match place {
                    Place::Conflict(files) if undo => {
                        let files = files.join(", ");
                        let text = "Seitdem verändert, deshalb nichts zurückgenommen:";
                        self.note(&format!("{text} {files}"), Ink::Copper);
                    }
                    Place::Conflict(files) => self.conflict(&files),
                    Place::Copy => {
                        self.note(&format!("Verworfen: {names}"), Ink::Green);
                        self.remark =
                            Some("The user discarded the changes of the unfinished task.".into());
                    }
                    Place::Project if undo => {
                        self.note(&format!("Zurückgenommen: {names}"), Ink::Green);
                        self.remark =
                            Some("The user took back the changes of an earlier task.".into());
                    }
                    Place::Project => self.note(&format!("Übernommen: {names}"), Ink::Green),
                }
            }
        }
        self.load_changes();
        self.save();
        self.start();
    }

    /// The human has changed the same places as the agent.
    fn conflict(&mut self, files: &[String]) {
        let files = files.join(", ");
        self.held = true;
        self.note(
            &format!(
                "Du hast gleichzeitig dieselben Stellen geändert: {files}. Dein Projekt ist \
                unverändert. „weiter“ lässt den Agenten beides zusammenführen, /undo verwirft \
                seine Änderungen."
            ),
            Ink::Copper,
        );
        self.remark = Some(format!(
            "The user has changed the same places in the meantime: {files}. Where both versions \
            could be put together, the files contain conflict markers; resolve them so that both \
            intentions are kept. Other files are as the user left them."
        ));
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
        let rows = view::transcript(&self.items, 120, true);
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

    fn waiting(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|t| t.state == State::Waiting)
    }

    /// Starts the next waiting task if nothing stands in the way.
    fn start(&mut self) {
        if self.running.is_some() || self.held || self.settling {
            return;
        }
        let Link::Ready(model) = &self.link else {
            return;
        };
        let next = self.tasks.iter().position(|t| t.state == State::Waiting);
        let Some(task) = next else { return };

        let mut session = self.session.take().unwrap_or_else(|| {
            let (model, tools) = (model.clone(), self.tools.clone());
            let mut session = Session::new(model, tools, self.limits.clone(), true);
            if let Some(folder) = &self.folder {
                session.keep(saved::conversation(folder));
            }
            if std::mem::take(&mut self.restored) {
                session.restore();
            }
            session
        });
        session.model = model.clone();
        session.limits = self.limits.clone();
        self.tasks[task].state = State::Running;
        let text = self.tasks[task].text.clone();
        self.push(Item::User(text.clone()));
        let text = match self.remark.take() {
            Some(remark) => format!("({remark})\n\n{text}"),
            None => text,
        };

        let phase = match &self.space {
            Some(_) if self.tools.sandbox().is_some() => Phase::Copying,
            _ => Phase::Reading,
        };
        let cancel = Arc::new(Notify::new());
        self.running = Some(Run {
            task,
            step: 1,
            phase,
            started: Instant::now(),
            cancel: cancel.clone(),
            revived: false,
            shown: self.items.len(),
        });
        self.save();
        let (tx, tools, space) = (self.tx.clone(), self.tools.clone(), self.space.clone());
        let open = self.open;
        tokio::spawn(async move {
            let emit = |event| {
                let _ = tx.send(Msg::Agent(event));
            };
            let mut begun = false;
            let work = async {
                if let Some(space) = &space {
                    let in_copy = tools.sandbox().is_some();
                    tools.set_root(space.lock().await.begin(in_copy).await?);
                    begun = true;
                }
                session.run(&text, &emit).await
            };
            let result = tokio::select! {
                result = work => Some(result),
                () = cancel.notified() => None,
            };
            let settled = match &space {
                // Otherwise it may still be busy copying.
                Some(space) if begun => {
                    let mut space = space.lock().await;
                    let outcome = if matches!(result, Some(Ok(_))) || !space.is_open() {
                        space.finish().await
                    } else {
                        space.pending().await
                    };
                    Settled {
                        outcome: outcome.map(Some),
                        open: space.is_open(),
                    }
                }
                _ => Settled {
                    outcome: Ok(None),
                    open,
                },
            };
            let _ = tx.send(Msg::Finished(Box::new(session), result, settled));
        });
    }

    fn cancel(&self) {
        if let Some(run) = &self.running {
            run.cancel.notify_one();
        }
    }

    fn progress(&mut self, event: worker::Event) {
        let Some(run) = &mut self.running else { return };
        match event {
            worker::Event::Step(step) => {
                run.step = step;
                run.phase = Phase::Reading;
                run.shown = self.items.len();
                self.save();
            }
            worker::Event::Retry => {
                run.phase = Phase::Reading;
                // Only a reply streams, and its calls come after it; notes stay.
                let streamed = |item: &Item| matches!(item, Item::Thought(_) | Item::Text(_));
                let step = self.items.split_off(run.shown.min(self.items.len()));
                self.items
                    .extend(step.into_iter().filter(|item| !streamed(item)));
            }
            worker::Event::Waiting(wait) => {
                run.phase = Phase::Waiting(wait);
                // Our own llama.cpp may have ended; connecting starts it again.
                let first = wait == Wait::Server && !std::mem::replace(&mut run.revived, true);
                if first && self.host.is_running() {
                    self.connect();
                }
            }
            worker::Event::Thought(more) => {
                run.phase = Phase::Thinking;
                let last = self.items.get_mut(run.shown..).and_then(<[_]>::last_mut);
                if let Some(Item::Thought(text)) = last {
                    text.push_str(&more);
                } else {
                    self.push(Item::Thought(more));
                }
            }
            worker::Event::Text(more) => {
                run.phase = Phase::Answering;
                let last = self.items.get_mut(run.shown..).and_then(<[_]>::last_mut);
                if let Some(Item::Text(text)) = last {
                    text.push_str(&more);
                } else {
                    self.push(Item::Text(more));
                }
            }
            worker::Event::Drafting(name, size) => run.phase = Phase::Drafting(name, size),
            worker::Event::Usage { context, speed } => {
                self.used = context;
                self.speed = speed;
            }
            worker::Event::Call { id, name, args } => {
                run.phase = Phase::Tool;
                self.calls.push((id, self.items.len()));
                self.push(Item::Call(view::Call {
                    name,
                    args,
                    result: None,
                }));
            }
            worker::Event::Result {
                id,
                output,
                elapsed,
            } => {
                // A command that waited for its place has had it.
                if run.phase == Phase::Waiting(Wait::Command) {
                    run.phase = Phase::Tool;
                }
                let Some(open) = self.calls.iter().position(|(call, _)| *call == id) else {
                    return;
                };
                let (_, position) = self.calls.swap_remove(open);
                if let Some(Item::Call(call)) = self.items.get_mut(position) {
                    call.result = Some((output, elapsed));
                    if matches!(&*call.name, "write" | "edit" | "shell") {
                        self.load_changes();
                    }
                }
            }
            worker::Event::Waiting(_) => {}
        }
    }

    fn finish(&mut self, session: Session, result: Option<Result<String>>, settled: Settled) {
        let Some(run) = self.running.take() else {
            return;
        };
        let elapsed = run.started.elapsed();
        let (state, mut text) = match result {
            Some(Ok(text)) => (State::Done, text),
            Some(Err(e)) => (State::Failed, e.to_string()),
            None => (State::Cancelled, String::new()),
        };
        // A plain answer is already on the screen and becomes the result.
        if let Some(Item::Text(shown)) = self.items.last() {
            if crate::model::prose(shown) == text.trim() {
                self.items.pop();
            }
        }
        self.open = settled.open;
        let (outcome, failure) = match settled.outcome {
            Ok(outcome) => (outcome, None),
            Err(e) => (None, Some(e)),
        };
        let (files, conflicts) = match outcome {
            Some(Outcome {
                files,
                place: Place::Conflict(names),
            }) => (files, names),
            Some(outcome) => (outcome.files, Vec::new()),
            None => (Vec::new(), Vec::new()),
        };
        if state == State::Failed && !self.open {
            text += "\n\nMit „weiter“ geht es im selben Gespräch weiter.";
        }
        self.push(Item::End {
            state,
            text,
            stats: session.stats.clone(),
            elapsed,
            files,
        });
        self.tasks[run.task].state = state;
        self.tasks[run.task].figures = Some((session.stats.clone(), elapsed));
        self.session = Some(session);
        self.calls.clear();
        self.held = state != State::Done || self.open;
        if let Some(e) = failure {
            self.note(&e, Ink::Red);
        }
        if !conflicts.is_empty() {
            self.conflict(&conflicts);
        } else if self.open {
            self.note(OPEN, Ink::Copper);
        }
        match state {
            State::Done => self.mascot.feel(mascot::Mood::Wink),
            State::Failed => self.mascot.feel(mascot::Mood::Startled),
            _ => {}
        }
        if state == State::Failed {
            // Finds out whether the server is still there.
            self.connect();
        }
        self.load_changes();
        self.save();
        self.start();
    }

    /// What stays in the terminal after closing: the history in brief.
    fn farewell(&self) {
        let is_task = |item: &Item| matches!(item, Item::User(_));
        let first = self.items.iter().position(is_task);
        let items = &self.items[first.unwrap_or(self.items.len())..];
        let columns = crossterm::terminal::size().map_or(80, |(w, _)| usize::from(w).max(30));
        screen::print(&view::transcript(items, columns, false));
    }
}

impl Changes {
    /// With a diff, shows what the open task has changed, otherwise what has
    /// changed in the project since the last commit.
    async fn load(root: &Path, diff: Option<String>) -> Self {
        let branch = git(root, &["branch", "--show-current"]).await;
        if let Some(diff) = diff {
            let mut changes = Changes {
                branch: clean(branch.unwrap_or_default().trim()),
                ..Changes::default()
            };
            changes.add_diff(&diff);
            changes.add_overview(match changes.files {
                0 => " Die Aufgabe hat noch nichts geändert.".into(),
                1 => " Noch nicht im Projekt: 1 Datei".into(),
                n => format!(" Noch nicht im Projekt: {n} Dateien"),
            });
            return changes;
        }
        let Some(branch) = branch else {
            let text = " Kein Git-Repository. Mit `git init` werden Änderungen hier sichtbar.";
            return Changes {
                rows: vec![vec![span(text, Ink::Copper)]],
                ..Changes::default()
            };
        };
        let args = ["diff", "--no-color", "--no-ext-diff", "--relative"];
        let diff = match git(root, &[&args[..], &["HEAD"]].concat()).await {
            Some(diff) => diff,
            // Without a first commit there is no HEAD.
            None => git(root, &args).await.unwrap_or_default(),
        };
        let mut changes = Changes {
            branch: clean(branch.trim()),
            ..Changes::default()
        };
        changes.add_diff(&diff);
        let new = git(root, &["ls-files", "--others", "--exclude-standard"]).await;
        for name in new.unwrap_or_default().lines() {
            changes.add_new(name, new_file(&root.join(name)));
        }
        match changes.files {
            0 => changes.add_overview(" Keine Änderungen seit dem letzten Commit.".into()),
            1 => {}
            n => changes.add_overview(format!(" {n} Dateien geändert")),
        }
        changes
    }

    /// Puts a list of all files in front of what changed in them.
    fn add_overview(&mut self, title: String) {
        let mut rows = vec![vec![span(title, Ink::Cream).bold()]];
        for title in &self.titles {
            let mut row = self.rows[*title].clone();
            row.insert(0, span("  ", Ink::Cream));
            rows.push(row);
        }
        rows.push(Row::new());
        rows.append(&mut self.rows);
        self.rows = rows;
    }

    fn add_file(&mut self, name: &str) -> usize {
        if self.files > 0 {
            self.rows.push(Row::new());
        }
        self.files += 1;
        self.rows
            .push(vec![span(format!(" {}", clean(name)), Ink::Copper).bold()]);
        self.titles.push(self.rows.len() - 1);
        self.rows.len() - 1
    }

    fn add_line(&mut self, line: &str, ink: Ink) {
        self.rows
            .push(vec![span(format!("   {}", clean(line)), ink)]);
    }

    fn add_counts(&mut self, title: usize, added: usize, removed: usize) {
        if let Some(row) = self.rows.get_mut(title) {
            row.extend(view::counts(added, removed));
        }
    }

    fn add_diff(&mut self, diff: &str) {
        let (mut title, mut added, mut removed, mut head) = (0, 0, 0, true);
        for line in diff.lines() {
            if let Some(names) = line.strip_prefix("diff --git ") {
                self.add_counts(title, added, removed);
                (added, removed, head) = (0, 0, true);
                title = self.add_file(names.rsplit_once(" b/").map_or(names, |(_, name)| name));
            } else if line.starts_with("@@") {
                head = false;
                self.add_line(line, Ink::Tan);
            } else if head {
                let word = match line.split(' ').next() {
                    Some("new") => ("  neu", Ink::Green),
                    Some("deleted") => ("  gelöscht", Ink::Red),
                    Some("Binary") => ("  binär", Ink::Tan),
                    _ => continue,
                };
                self.rows[title].push(span(word.0, word.1));
            } else if line.starts_with('+') {
                added += 1;
                self.add_line(line, Ink::Green);
            } else if line.starts_with('-') {
                removed += 1;
                self.add_line(line, Ink::Red);
            } else {
                self.add_line(line, Ink::Cream);
            }
        }
        self.add_counts(title, added, removed);
    }

    fn add_new(&mut self, name: &str, content: std::result::Result<String, &'static str>) {
        let title = self.add_file(name);
        self.rows[title].push(span("  neu", Ink::Green));
        let content = match content {
            Ok(content) => content,
            Err(why) => {
                self.rows[title].push(span(why, Ink::Tan));
                return;
            }
        };
        self.add_counts(title, content.lines().count(), 0);
        for line in content.lines().take(200) {
            self.add_line(&format!("+{line}"), Ink::Green);
        }
    }
}

/// New files above this size are listed without their content.
const MAX_NEW_FILE: u64 = 1_000_000;

/// The text of a new file, or the reason it is not shown. Large files are
/// not even opened: a model or data set may lie in the project.
fn new_file(path: &Path) -> std::result::Result<String, &'static str> {
    if path.metadata().is_ok_and(|m| m.len() > MAX_NEW_FILE) {
        return Err("  groß");
    }
    std::fs::read_to_string(path).map_err(|_| "  binär")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app(name: &str) -> App {
        app_with(crate::tools::temp_project(name), Err("Test".into()))
    }

    fn app_with(root: PathBuf, space: std::result::Result<Workspace, String>) -> App {
        let setup = Setup {
            config: root.join("agento.toml"),
            user: Some(root.join("user")),
            root,
            endpoint: Endpoint::new("http://localhost:1/v1".into()),
            limits: Limits::default(),
            isolation: Isolation::default(),
            exec: config::Allowed::default(),
            sandbox: None,
            space,
        };
        App::new(setup, Arc::new(Semaphore::new(1)), unbounded_channel().0)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle(Msg::Input(Event::Key(code.into())));
    }

    fn write(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn text(app: &mut App, width: usize, height: usize) -> String {
        let (rows, _) = view::frame(app, width, height);
        rows.iter().map(|r| screen::plain(r) + "\n").collect()
    }

    fn run(app: &mut App) {
        app.tasks.push(Task {
            text: "Baue etwas".into(),
            state: State::Running,
            figures: None,
        });
        app.push(Item::User("Baue etwas".into()));
        app.running = Some(Run {
            task: 0,
            step: 1,
            phase: Phase::Reading,
            started: Instant::now(),
            cancel: Arc::default(),
            revived: false,
            shown: app.items.len(),
        });
    }

    #[test]
    fn every_frame_fits_the_window() {
        let mut app = app("frames");
        run(&mut app);
        app.handle(Msg::Agent(worker::Event::Text(
            "Ein **Text** mit Umlauten äöü. ".repeat(9),
        )));
        app.handle(Msg::Agent(worker::Event::Call {
            id: 0,
            name: "shell".into(),
            args: Ok(json!({ "command": "echo ".repeat(60) })),
        }));
        app.handle(Msg::Agent(worker::Event::Usage {
            context: 900,
            speed: 70.0,
        }));
        app.changes
            .add_diff("diff --git a/x b/x\n@@ -1 +1 @@\n-alt\n+neu\n");
        for input in ["", "/", "eine lange Eingabe ".repeat(40).as_str()] {
            app.input.set(input);
            for view in View::ALL {
                app.view = view;
                for (width, height) in [(80, 24), (30, 10), (200, 60), (37, 11), (5, 3), (80, 1)] {
                    let (rows, cursor) = view::frame(&mut app, width, height);
                    assert_eq!(rows.len(), height);
                    for row in &rows {
                        assert!(screen::row_width(row) <= width, "{:?}", screen::plain(row));
                    }
                    assert!(cursor.0 < width && cursor.1 < height, "{cursor:?}");
                }
            }
        }
    }

    #[test]
    fn shows_progress_and_results() {
        let mut app = app("progress");
        assert!(text(&mut app, 80, 24).contains("Beschreibe eine Aufgabe"));
        run(&mut app);
        app.handle(Msg::Agent(worker::Event::Thought("Geheim".into())));
        app.handle(Msg::Agent(worker::Event::Text("Ich lese".into())));
        app.handle(Msg::Agent(worker::Event::Text(" zuerst.".into())));
        app.handle(Msg::Agent(worker::Event::Call {
            id: 7,
            name: "read".into(),
            args: Ok(json!({ "path": "main.rs" })),
        }));
        let screen = text(&mut app, 80, 24);
        for part in [
            "▌ Baue etwas",
            "Ich lese zuerst.",
            "lesen      main.rs",
            "führt aus  Schritt 1 · 0,",
            "● arbeitet",
        ] {
            assert!(screen.contains(part), "{part} fehlt in\n{screen}");
        }
        assert!(!screen.contains("Geheim"));

        app.handle(Msg::Agent(worker::Event::Result {
            id: 7,
            output: "1\tfn main".into(),
            elapsed: Duration::ZERO,
        }));
        app.detail = true;
        let screen = text(&mut app, 80, 24);
        assert!(
            screen.contains("Geheim") && screen.contains("fn main"),
            "{screen}"
        );
    }

    #[tokio::test]
    async fn shows_what_an_agent_waits_for() {
        let mut app = app("waiting");
        run(&mut app);
        // An earlier step that only thought belongs to that step.
        app.handle(Msg::Agent(worker::Event::Thought("Vorher".into())));
        app.handle(Msg::Agent(worker::Event::Step(2)));
        app.handle(Msg::Agent(worker::Event::Waiting(Wait::Model)));
        assert!(text(&mut app, 80, 24).contains("wartet aufs Modell"));
        app.handle(Msg::Agent(worker::Event::Thought("Hm".into())));
        app.handle(Msg::Agent(worker::Event::Text("Ich beg".into())));
        app.handle(Msg::Agent(worker::Event::Waiting(Wait::Server)));
        let screen = text(&mut app, 80, 24);
        assert!(screen.contains("wartet auf den Modellserver"), "{screen}");
        // The step starts over and forgets what it has shown.
        app.handle(Msg::Agent(worker::Event::Retry));
        let screen = text(&mut app, 80, 24);
        assert!(!screen.contains("Ich beg"), "{screen}");
        assert!(screen.contains("▌ Baue etwas") && screen.contains("liest den Kontext"));
        assert!(matches!(&app.items[..], [Item::User(_), Item::Thought(t)] if t == "Vorher"));

        app.handle(Msg::Agent(worker::Event::Call {
            id: 1,
            name: "shell".into(),
            args: Ok(json!({ "command": "cargo test" })),
        }));
        app.handle(Msg::Agent(worker::Event::Waiting(Wait::Command)));
        assert!(text(&mut app, 80, 24).contains("Befehl wartet"));
        app.handle(Msg::Agent(worker::Event::Result {
            id: 1,
            output: "exit code 0\n".into(),
            elapsed: Duration::ZERO,
        }));
        assert!(text(&mut app, 80, 24).contains("führt aus"));
    }

    #[tokio::test]
    async fn unfinished_work_comes_back() {
        let root = crate::tools::temp_project("resume");
        let data = root.join("data");
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        // Processes that other tests are just starting hold the lock too.
        let reopen = || loop {
            let space = Workspace::open(&project, &data, false).unwrap();
            if space.dir().ends_with("1") {
                break space;
            }
            drop(space);
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut space = reopen();
        space.begin(true).await.unwrap();
        std::fs::write(space.copy().join("a.txt"), "a\n").unwrap();
        let mut app = app_with(project.clone(), Ok(space));
        run(&mut app);
        app.handle(Msg::Agent(worker::Event::Text("Ich beginne.".into())));
        write(&mut app, "danach");
        press(&mut app, KeyCode::Enter);
        app.save();
        drop(app);

        let mut app = app_with(project.clone(), Ok(reopen()));
        app.restore(false, false);
        assert!(app.held && app.open && app.restored);
        let screen = text(&mut app, 80, 30);
        for part in [
            "▌ Baue etwas",
            "Ich beginne.",
            "vor dem Ende der Aufgabe beendet",
            "wartet  danach",
        ] {
            assert!(screen.contains(part), "{part} fehlt in\n{screen}");
        }
        write(&mut app, "/new");
        press(&mut app, KeyCode::Enter);
        assert!(text(&mut app, 80, 30).contains("/apply übernimmt"));

        // Without open changes, /new is enough to start afresh next time.
        app.open = false;
        write(&mut app, "/new");
        press(&mut app, KeyCode::Enter);
        assert!(app.tasks.is_empty());
        drop(app);
        let mut space = reopen();
        space.undo().await.unwrap().unwrap();
        let mut app = app_with(project.clone(), Ok(space));
        app.restore(false, false);
        assert!(app.tasks.is_empty());
        assert!(text(&mut app, 80, 30).contains("/resume holt"));
        write(&mut app, "/resume");
        press(&mut app, KeyCode::Enter);
        assert!(text(&mut app, 80, 30).contains("Ich beginne."));
    }

    #[test]
    fn menu_completes_commands() {
        let mut app = app("menu");
        write(&mut app, "/s");
        assert_eq!(app.menu().len(), 3);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.input.text(), "/steps ");
        write(&mut app, "7");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.limits.steps, 7);
        assert!(app.input.is_empty());

        write(&mut app, "/nichts");
        press(&mut app, KeyCode::Enter);
        assert!(text(&mut app, 80, 24).contains("/nichts gibt es nicht"));
    }

    #[test]
    fn tasks_wait_until_the_model_is_connected() {
        let mut app = app("queue");
        write(&mut app, "erste");
        press(&mut app, KeyCode::Enter);
        write(&mut app, "zweite");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.waiting().count(), 2);
        let screen = text(&mut app, 80, 24);
        assert!(screen.contains("   wartet  zweite"), "{screen}");
        assert!(screen.contains("Beschreibe eine Aufgabe"), "{screen}");
        app.view = View::Tasks;
        assert!(text(&mut app, 80, 24).contains("○ wartet       2  zweite"));
    }

    #[tokio::test]
    async fn a_held_queue_continues_only_on_request() {
        let mut app = app("held");
        for task in ["erste", "zweite"] {
            write(&mut app, task);
            press(&mut app, KeyCode::Enter);
        }
        app.tasks[0].state = State::Cancelled;
        app.held = true;
        write(&mut app, "/undo");
        press(&mut app, KeyCode::Enter);
        assert!(app.held);
        write(&mut app, "/home/me ist falsch");
        press(&mut app, KeyCode::Enter);
        assert!(!app.held);
        let order: Vec<&str> = app.tasks.iter().map(|t| &*t.text).collect();
        assert_eq!(order, ["erste", "/home/me ist falsch", "zweite"]);
    }

    #[test]
    fn save_creates_a_config_once() {
        let mut app = app("save");
        app.command("save");
        let config = crate::config::load(&app.config).unwrap();
        assert_eq!(config.endpoints[0].url, "http://localhost:1/v1");
        app.endpoint.url = "http://other/v1".into();
        app.command("save");
        let config = crate::config::load(&app.config).unwrap();
        assert_eq!(config.endpoints[0].url, "http://localhost:1/v1");
    }

    fn found(app: &App, names: &[&str]) -> Msg {
        Msg::Found(Found {
            program: "llama-server".into(),
            models: names.iter().map(|name| app.root.join(name)).collect(),
            url: "http://127.0.0.1:1/v1".into(),
        })
    }

    fn failure(number: usize, text: &str) -> Msg {
        let text = text.into();
        Msg::Link(number, Err(Failure { text, absent: true }))
    }

    #[tokio::test]
    async fn several_models_are_offered() {
        let mut app = app("choose");
        app.endpoint.url.clear();
        app.handle(failure(0, "Kein Modellserver gefunden"));
        assert!(app.searching);
        let models = found(&app, &["a.gguf", "b-00001-of-00002.gguf"]);
        app.handle(models);
        let screen = text(&mut app, 100, 30);
        assert!(screen.contains("/model b   starten aus"), "{screen}");
        assert!(screen.contains("Enter nehmen"), "{screen}");
        assert!(screen.contains("● noch kein Modell"), "{screen}");
        assert!(screen.contains("● Welches Modell"), "{screen}");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(server::model_in(&app.endpoint.start), Some("b"));
        assert!(app.untested && app.input.is_empty());

        app.handle(Msg::Starting(app.links));
        let screen = text(&mut app, 100, 30);
        assert!(screen.contains("llama.cpp lädt b."), "{screen}");
        assert!(!screen.contains("Welches Modell"), "{screen}");
        assert!(screen.contains("● llama.cpp startet  0,"), "{screen}");
    }

    #[tokio::test]
    async fn a_single_model_starts_right_away() {
        let mut first = app("single");
        let models = found(&first, &["a.gguf"]);
        first.handle(models);
        assert_eq!(server::model_in(&first.endpoint.start), Some("a"));

        // With a command of one's own, the search only fills the menu.
        let mut second = app("working");
        second.endpoint.start = vec!["mine".into()];
        let models = found(&second, &["a.gguf"]);
        second.handle(models);
        assert_eq!(second.endpoint.start, ["mine"]);
    }

    #[test]
    fn start_commands_are_kept_once() {
        let mut app = app("keep");
        let running = |name: &str| Msg::Running(0, Some(vec![name.to_string()]));
        app.handle(running("first"));
        assert!(text(&mut app, 100, 30).contains("ab jetzt selbst"));
        app.handle(running("second"));
        assert!(text(&mut app, 100, 30).contains("Gilt, bis du Agento beendest"));
        let file = config::user_file(app.user.as_ref().unwrap());
        let user = config::load(&file).unwrap();
        assert_eq!(config::start_for(&user, "http://127.0.0.1:1/v1"), ["first"]);

        app.handle(failure(0, "Beendet\nkein Speicher"));
        let screen = text(&mut app, 100, 30);
        assert!(
            screen.contains("● Beendet – versucht es weiter"),
            "{screen}"
        );
        assert!(screen.contains("   kein Speicher"), "{screen}");
    }

    #[test]
    fn scrolling_up_stops_following() {
        let pane = Pane {
            follow: true,
            ..Pane::default()
        };
        let pane = pane.arrange(100, 10);
        assert_eq!((pane.top, pane.below()), (90, 0));
        let pane = pane.scroll(-5, true).arrange(120, 10);
        assert_eq!((pane.top, pane.below()), (85, 25));
        let pane = pane.scroll(isize::MAX, true).arrange(130, 10);
        assert_eq!(pane.top, 120);
        assert_eq!(pane.scroll(isize::MIN, true).top, 0);
    }

    #[tokio::test]
    async fn changes_come_from_git() {
        let root = crate::tools::temp_project("changes");
        assert_eq!(Changes::load(&root, None).await.files, 0);
        std::fs::write(root.join("a.txt"), "eins\nzwei\n").unwrap();
        git(&root, &["init", "-q"]).await.unwrap();
        git(&root, &["add", "."]).await.unwrap();
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "x",
        ];
        git(&root, &commit).await.unwrap();
        std::fs::write(root.join("a.txt"), "eins\ndrei\n").unwrap();
        std::fs::write(root.join("neu.txt"), "da\n").unwrap();
        let changes = Changes::load(&root, None).await;
        assert_eq!(changes.files, 2);
        let text: Vec<String> = changes.rows.iter().map(|r| screen::plain(r)).collect();
        assert_eq!(text[0], " 2 Dateien geändert");
        assert_eq!(text[1..4], ["   a.txt  +1  −1", "   neu.txt  neu  +1", ""]);
        assert_eq!(text[4], " a.txt  +1  −1");
        assert!(text.contains(&"   -zwei".to_string()) && text.contains(&"   +drei".to_string()));
        assert!(text.contains(&" neu.txt  neu  +1".to_string()));
    }
}
