//! The interactive interface: state, keys and the connection to the model.

mod changes;
mod commands;
mod input;
mod lane;
mod mascot;
pub mod saved;
pub mod screen;
#[cfg(test)]
mod tests;
pub mod view;

pub use lane::{Item, State, Task};

use crate::config::{self, Endpoint, Isolation, Limits, Result, ToolMode};
use crate::model::Model;
use crate::sandbox::Sandbox;
use crate::server::{self, Failure, Found, Host};
use crate::tools::Tools;
use crate::worker::{self, Session};
use crate::workspace::{Place, Workspace};
use changes::Changes;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use input::Input;
use lane::{Lane, Settled, OPEN};
use screen::{clean, Ink, Screen};
use std::cell::Cell;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::Semaphore;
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

/// Everything that can happen, in one queue. What comes from an agent
/// carries the id of its lane.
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
    Sandbox(usize, Option<String>),
    Agent(usize, worker::Event),
    /// The result is missing if the task was cancelled.
    Finished(usize, Box<Session>, Option<Result<String>>, Settled),
    /// Result of `/undo`, if true, or `/apply`.
    Settled(usize, bool, Settled),
    Changes(usize, Changes),
}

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
    /// For the next container.
    isolation: Isolation,
    /// The agents; for now always exactly one.
    lanes: Vec<Lane>,
    /// The agent that the history, the input and the commands are about.
    open: usize,
    input: Input,
    selected: usize,
    view: View,
    panes: [Cell<Pane>; 4],
    detail: bool,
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
    app.lane_mut().prepare(None);
    let pending = pending.map(|p| (p.place, p.files));
    // Agento ended while it wrote the changes of a task into the project,
    // and they have all arrived.
    let landed = matches!(&pending, Some((Place::Project, files)) if !files.is_empty());
    app.restore(false, landed);
    match pending {
        Some((Place::Conflict(files), _)) => app.lane_mut().conflict(&files),
        Some((_, files)) if landed => {
            let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
            app.note(&format!("Übernommen: {}", names.join(", ")), Ink::Green);
        }
        _ if app.lane().open => app.note(OPEN, Ink::Copper),
        _ => {}
    }
    app.lane().warm_up();
    app.lane().load_changes();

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
    if let Some(preparing) = app.lane_mut().preparing.take() {
        preparing.abort();
    }
    app.cancel();
    app.save();
    // Nobody could read it any more.
    if !closed {
        app.lane().farewell();
    }
    let sandbox = app.lane().tools.sandbox();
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
        let tools = Tools::new(setup.root.clone(), &setup.limits, setup.sandbox).queue(queue);
        let lane = Lane::new(setup.root.clone(), tools, setup.space, tx.clone());
        App {
            lanes: vec![lane],
            open: 0,
            isolation: setup.isolation,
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
            tx,
            mascot: mascot::Mascot::new(),
            quit: false,
        }
    }

    /// The opened agent.
    fn lane(&self) -> &Lane {
        &self.lanes[self.open]
    }

    fn lane_mut(&mut self) -> &mut Lane {
        &mut self.lanes[self.open]
    }

    /// The agent a message is about, unless it has gone.
    fn find(&mut self, id: usize) -> Option<&mut Lane> {
        self.lanes.iter_mut().find(|lane| lane.id == id)
    }

    /// How the calls in a conversation are recorded.
    fn text_mode(&self) -> bool {
        self.endpoint.tools == ToolMode::Text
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

    fn save(&self) {
        self.lane().save(self.text_mode());
    }

    fn restore(&mut self, wanted: bool, landed: bool) {
        let text_mode = self.text_mode();
        self.lane_mut().restore(wanted, landed, text_mode);
    }

    fn note(&mut self, text: &str, ink: Ink) {
        self.lane_mut().note(text, ink);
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
        self.lane().running.is_some() || matches!(self.link, Link::Starting(_))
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
            Msg::Sandbox(_, None) => {}
            Msg::Sandbox(id, Some(failure)) => {
                if let Some(lane) = self.find(id) {
                    lane.note(&failure, Ink::Red);
                    lane.note(
                        "Der Agent kann so keine Befehle ausführen. /container an versucht es \
                        noch einmal, /container aus führt sie mit deinen Rechten direkt aus.",
                        Ink::Orange,
                    );
                }
            }
            Msg::Agent(id, event) => {
                self.progress(id, event);
                return false;
            }
            Msg::Finished(id, session, result, settled) => {
                self.finish(id, *session, result, settled);
            }
            Msg::Settled(id, undo, settled) => self.settled(id, undo, settled),
            Msg::Changes(id, changes) => {
                if let Some(lane) = self.find(id) {
                    lane.changes = changes;
                }
            }
        }
        true
    }

    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let menu = self.menu();
        let running = self.lane().running.is_some();
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if running {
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
            KeyCode::Esc if running && menu.is_empty() => self.cancel(),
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
            self.lane().load_changes();
        }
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
            self.lane_mut().add(text);
            self.save();
            self.view = View::History;
            self.scroll(isize::MAX);
        }
        self.lane_mut().held = false;
        self.start();
    }

    /// Starts the next waiting task of the opened agent if nothing stands in
    /// the way.
    fn start(&mut self) {
        let text_mode = self.text_mode();
        let Link::Ready(model) = &self.link else {
            return;
        };
        self.lanes[self.open].start(model, &self.limits, text_mode);
    }

    fn cancel(&self) {
        self.lane().cancel();
    }

    fn progress(&mut self, id: usize, event: worker::Event) {
        let text_mode = self.text_mode();
        let Some(lane) = self.find(id) else { return };
        if lane.progress(event, text_mode) && self.host.is_running() {
            self.connect();
        }
    }

    fn finish(
        &mut self,
        id: usize,
        session: Session,
        result: Option<Result<String>>,
        settled: Settled,
    ) {
        let text_mode = self.text_mode();
        let Some(lane) = self.find(id) else { return };
        let Some(state) = lane.finish(session, result, settled, text_mode) else {
            return;
        };
        match state {
            State::Done => self.mascot.feel(mascot::Mood::Wink),
            State::Failed => self.mascot.feel(mascot::Mood::Startled),
            _ => {}
        }
        if state == State::Failed {
            // Finds out whether the server is still there.
            self.connect();
        }
        self.start();
    }

    fn settled(&mut self, id: usize, undo: bool, settled: Settled) {
        let text_mode = self.text_mode();
        if let Some(lane) = self.find(id) {
            lane.settled(undo, settled, text_mode);
            self.start();
        }
    }
}
