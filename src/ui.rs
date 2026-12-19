//! The interactive interface: state, keys and the connection to the model.

mod changes;
mod commands;
mod input;
mod lane;
mod mascot;
mod plan;
pub mod saved;
pub mod screen;
#[cfg(test)]
mod tests;
pub mod view;

pub use lane::{Item, State, Task};

use crate::config::{self, Endpoint, Isolation, Limits, Result, ToolMode};
use crate::graph::Store;
use crate::model::Model;
use crate::planner::{Planned, Planner};
use crate::sandbox::Sandbox;
use crate::scheduler::{self, Seat};
use crate::server::{self, Failure, Found, Host};
use crate::tools::Tools;
use crate::worker::{self, Session};
use crate::workspace::{Outcome, Place, Workspace};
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
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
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
    /// What the planner is looking at.
    Planning(String),
    /// The planner and its tasks, or why there are none.
    Planned(Box<Planner>, std::result::Result<Vec<Planned>, String>),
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

/// How long quitting waits for agents that take changes over.
const LANDINGS: Duration = Duration::from_secs(3);
/// Reports of agents that are not opened, kept at most.
const MAX_NOTICES: usize = 20;

/// What an agent that is not opened has reported: its number, the text and
/// its color. It stays until the agent is opened.
type Notice = (usize, String, Ink);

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
    /// The agents, in the order of their numbers. There is always one.
    lanes: Vec<Lane>,
    /// The agent that the history, the input and the commands are about.
    open: usize,
    /// The places for shell commands, which all agents share.
    queue: Arc<Semaphore>,
    exec: config::Allowed,
    /// Where new agents get their folders; without it there is only one.
    data: Option<PathBuf>,
    /// The tasks of the project, which a plan is entered in.
    store: Store,
    /// The goal that agents work on, or that waits for its approval.
    plan: Option<plan::Plan>,
    /// The planner thinks.
    planning: bool,
    /// Ctrl+C has just said that other agents still work.
    warned: bool,
    /// The oldest first.
    notices: Vec<Notice>,
    /// The agent that the view of the tasks has chosen, by its place.
    chosen: usize,
    /// Agento waits for agents that take changes over before it ends.
    leaving: bool,
    /// The copies of resting folders have been cleaned up.
    tidied: bool,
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
    app.restore_all(pending).await;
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
    let draw = |app: &mut App, screen: &mut Screen| {
        let (width, height) = crossterm::terminal::size()?;
        let (rows, cursor) = view::frame(app, width.into(), height.into());
        screen.draw(rows, width.into(), cursor)
    };
    while !app.quit {
        // A terminal that is gone, closed with its window, ends Agento the
        // usual way: work is saved and containers stop.
        if draw(&mut app, &mut screen).is_err() {
            break;
        }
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
                _ = tick.tick(), if app.is_busy() => {
                    app.save_soon(Instant::now());
                    break;
                }
                _ = idle.tick(), if app.mascot.drawn && !app.is_busy() => break,
                () = &mut closing => {
                    (app.quit, closed) = (true, true);
                    break;
                }
            }
        }
    }
    for lane in &mut app.lanes {
        if let Some(preparing) = lane.preparing.take() {
            preparing.abort();
        }
        lane.cancel();
    }
    // A landing cut short would be finished on the next start, but only if
    // all its files had arrived.
    app.wait_for_landings(&mut rx, LANDINGS, |app: &mut App| {
        let _ = draw(app, &mut screen);
    })
    .await;
    drop(screen);
    if let Some(connecting) = app.connecting.take() {
        connecting.abort();
    }
    let text_mode = app.text_mode();
    for lane in &app.lanes {
        lane.save(text_mode);
    }
    // Nobody could read it any more.
    if !closed {
        app.lane().farewell();
    }
    let sandboxes: Vec<_> = app.lanes.iter().filter_map(|l| l.tools.sandbox()).collect();
    let close = async {
        let mut closing = tokio::task::JoinSet::new();
        for sandbox in sandboxes.clone() {
            closing.spawn(async move { sandbox.close().await });
        }
        while closing.join_next().await.is_some() {}
        // The machine stops once no container is left.
        if let Some(sandbox) = sandboxes.first() {
            sandbox.stop_machine().await;
        }
    };
    tokio::join!(app.host.stop(), close);
    // Only now: a container sees the copy in the folder.
    for lane in &app.lanes {
        lane.discard_unused();
    }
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
        let data = setup.space.as_ref().ok().map(|s| s.data().to_path_buf());
        let home = setup.space.as_ref().ok().map(|s| s.home().to_path_buf());
        let tools = Tools::new(setup.root.clone(), &setup.limits, setup.sandbox);
        tools.fence_as(&setup.isolation);
        let tools = tools.queue(queue.clone());
        let lane = Lane::new(setup.root.clone(), tools, setup.space, tx.clone());
        App {
            lanes: vec![lane],
            open: 0,
            queue,
            exec: setup.exec,
            data,
            store: Store::new(home.as_deref()),
            plan: None,
            planning: false,
            warned: false,
            notices: Vec::new(),
            chosen: 0,
            leaving: false,
            tidied: false,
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
    fn find(&mut self, key: usize) -> Option<&mut Lane> {
        self.lanes.iter_mut().find(|lane| lane.key == key)
    }

    /// Whether several agents can work: each needs a folder of its own,
    /// whose copy keeps its work apart from that of the others.
    fn can_add(&self) -> bool {
        self.data.is_some()
    }

    /// Why there is only one agent.
    fn alone(&self) -> &'static str {
        "Ohne Arbeitskopie arbeitet nur ein Agent."
    }

    /// Agents at the same time.
    fn workers(&self) -> usize {
        if !self.can_add() {
            return 1;
        }
        let slots = match &self.link {
            Link::Ready(model) => model.slots().in_use().1,
            _ => 1,
        };
        self.exec.workers(scheduler::workers(slots))
    }

    /// How many agents work on a task right now.
    fn working(&self) -> usize {
        self.lanes.iter().filter(|l| l.running.is_some()).count()
    }

    /// Makes an agent with a folder and a container of its own, and opens
    /// it. Its container starts with its first task.
    fn add_lane(&mut self) -> std::result::Result<(), String> {
        let data = self.data.clone().ok_or(self.alone())?;
        let mut space = Workspace::open(&self.root, &data, true)?;
        space.forget()?;
        let lane = self.lane_in(space)?;
        lane.warm_up();
        let place = self.insert(lane);
        self.open_lane(place);
        Ok(())
    }

    /// An agent in a folder, with a container of its own if the agents
    /// have containers. Its container starts with its first task.
    fn lane_in(&self, space: Workspace) -> std::result::Result<Lane, String> {
        let sandbox = match self.lane().tools.sandbox() {
            Some(_) => Sandbox::find(&self.root, &space.copy(), &self.isolation)
                .map_err(|e| e.to_string())?,
            None => None,
        };
        let tools = Tools::new(self.root.clone(), &self.limits, sandbox.map(Arc::new));
        tools.fence_as(&self.isolation);
        let tools = tools.queue(self.queue.clone());
        Ok(Lane::new(
            self.root.clone(),
            tools,
            Ok(space),
            self.tx.clone(),
        ))
    }

    /// Puts an agent in its place by number and returns that place. The
    /// opened agent stays open.
    fn insert(&mut self, lane: Lane) -> usize {
        let place = self.lanes.partition_point(|other| other.id < lane.id);
        self.lanes.insert(place, lane);
        if self.open >= place {
            self.open += 1;
        }
        place
    }

    /// Brings back what an earlier Agento left: in the folder of the opened
    /// agent, with `left` as its pending changes, and in all other folders
    /// with unfinished work that nobody holds. They come back paused, and
    /// their containers start when they continue.
    async fn restore_all(&mut self, left: Option<Outcome>) {
        self.resume(self.open, left);
        let Some(data) = self.data.clone().filter(|_| self.can_add()) else {
            return;
        };
        let root = self.root.clone();
        let found = tokio::task::spawn_blocking(move || Workspace::unfinished(&root, &data));
        for mut space in found.await.unwrap_or_default() {
            let left = space.pending().await.ok();
            match self.lane_in(space) {
                Ok(lane) => {
                    let place = self.insert(lane);
                    self.resume(place, left);
                }
                Err(e) => self.note(&e, Ink::Red),
            }
        }
    }

    /// Brings back the saved conversation of an agent and says what became
    /// of the changes it `left`.
    fn resume(&mut self, place: usize, left: Option<Outcome>) {
        let text_mode = self.text_mode();
        let lane = &mut self.lanes[place];
        // Agento ended while it wrote the changes of a task into the
        // project, and they have all arrived.
        let landed = matches!(&left, Some(o) if o.place == Place::Project && !o.files.is_empty());
        lane.restore(false, landed, text_mode);
        match left.map(|o| (o.place, o.files)) {
            Some((Place::Conflict(files), _)) => lane.conflict(&files),
            Some((_, files)) if landed => {
                let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
                lane.note(&format!("Übernommen: {}", names.join(", ")), Ink::Green);
            }
            _ if lane.open => lane.note(OPEN, Ink::Copper),
            _ => {}
        }
    }

    /// Opens the agent at a place in the list, if there is one there.
    fn open_lane(&mut self, place: usize) {
        if place >= self.lanes.len() {
            return;
        }
        self.open = place;
        let id = self.lane().id;
        self.notices.retain(|notice| notice.0 != id);
        let history = Pane {
            follow: true,
            ..Pane::default()
        };
        self.panes[View::History as usize].set(history);
        self.lane().load_changes();
    }

    /// `/new`: while the opened agent rests, a new conversation in it;
    /// while it works or has open changes, a new agent. A task goes to the
    /// new one.
    fn renew(&mut self, task: &str) {
        let lane = self.lane();
        let (busy, open) = (lane.is_busy(), lane.open);
        let unused = lane.tasks.is_empty() && !busy && !open;
        // A refused task goes back into the input, so it is not lost.
        let refuse = |app: &mut App, text: &str, ink: Ink| {
            app.note(text, ink);
            if !task.is_empty() && app.input.is_empty() {
                app.input.set(&format!("/new {task}"));
            }
        };
        if (busy || open || !task.is_empty()) && !unused && self.can_add() {
            if let Err(e) = self.add_lane() {
                refuse(self, &e, Ink::Red);
                return;
            }
        } else if busy {
            let text = "Das geht erst, wenn die laufende Aufgabe beendet ist.";
            refuse(self, &format!("{text} {}", self.alone()), Ink::Copper);
            return;
        } else if open {
            let text = "Vorher brauchen die offenen Änderungen eine Entscheidung: /apply \
                übernimmt sie ins Projekt, /undo verwirft sie.";
            refuse(self, &format!("{text} {}", self.alone()), Ink::Copper);
            return;
        } else {
            self.lane_mut().clear();
        }
        if !task.is_empty() {
            let lane = self.lane_mut();
            lane.add(task.into());
            lane.held = false;
            self.save();
            self.start();
        }
    }

    /// `/close`: gives the folder and the container of a resting agent back.
    fn close_lane(&mut self) {
        if self.lane().open {
            let text = "Vorher brauchen die offenen Änderungen eine Entscheidung: /apply \
                übernimmt sie ins Projekt, /undo verwirft sie.";
            self.note(text, Ink::Copper);
            return;
        }
        if self.lanes.len() == 1 {
            let text = "Das ist der einzige Agent. /new beginnt ein neues Gespräch.";
            self.note(text, Ink::Copper);
            return;
        }
        let text_mode = self.text_mode();
        let lane = self.lanes.remove(self.open);
        let id = lane.id;
        self.notices.retain(|notice| notice.0 != id);
        lane.close(text_mode);
        self.open_lane(self.open.min(self.lanes.len() - 1));
        self.note(&format!("Agent {id} ist geschlossen."), Ink::Green);
        // If it had a task of the plan, that one has ended with it.
        self.advance();
    }

    /// Gives the agents up to `limit` to end what they do after they have
    /// been cancelled, so that no landing is cut short, and shows that with
    /// `draw`. Returns whether all have ended.
    async fn wait_for_landings(
        &mut self,
        rx: &mut UnboundedReceiver<Msg>,
        limit: Duration,
        mut draw: impl FnMut(&mut App),
    ) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        while self.lanes.iter().any(Lane::is_busy) {
            self.leaving = true;
            draw(self);
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                // A task stopped by quitting stays unfinished, so that the
                // next start brings it back as it does in any case.
                Ok(Some(Msg::Finished(id, _, None, _))) => {
                    if let Some(lane) = self.find(id) {
                        lane.running = None;
                    }
                }
                Ok(Some(msg)) => {
                    self.handle(msg);
                }
                _ => return false,
            }
        }
        true
    }

    /// Quits, but while other agents work only when asked twice.
    fn leave(&mut self, warned: bool) {
        let others = self.working();
        if others == 0 || warned {
            self.quit = true;
            return;
        }
        self.warned = true;
        let text = match others {
            1 => "Noch ein Agent arbeitet.".to_string(),
            n => format!("Noch {n} Agenten arbeiten."),
        };
        self.note(
            &format!("{text} Strg+C noch einmal beendet Agento."),
            Ink::Copper,
        );
    }

    /// Gives an agent a container with the current settings, after closing
    /// its old one.
    fn renew_sandbox(&mut self, place: usize) {
        let lane = &mut self.lanes[place];
        lane.stale = false;
        match Sandbox::find(&self.root, &lane.work, &self.isolation) {
            Ok(new) => {
                let old = lane.tools.sandbox();
                lane.tools.set_sandbox(new.map(Arc::new));
                lane.tools.fence_as(&self.isolation);
                lane.prepare(old);
            }
            Err(e) => lane.note(&e.to_string(), Ink::Red),
        }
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

    /// Saves what the agents have done since they were last saved, each at
    /// most every `lane::SAVE`.
    fn save_soon(&self, now: Instant) {
        let text_mode = self.text_mode();
        for lane in &self.lanes {
            lane.save_soon(text_mode, now);
        }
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
        if !std::mem::replace(&mut self.tidied, true) {
            self.remove_spare_copies();
        }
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

    /// Deletes the copies of resting folders beyond `workers`, so that they
    /// do not fill the disk. Only now is the number of slots known.
    fn remove_spare_copies(&self) {
        let Some(data) = self.data.clone() else {
            return;
        };
        let (root, keep) = (self.root.clone(), self.workers());
        tokio::task::spawn_blocking(move || Workspace::remove_spare_copies(&root, &data, keep));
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
        self.working() > 0 || matches!(self.link, Link::Starting(_))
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
                self.save_soon(Instant::now());
                return false;
            }
            Msg::Finished(id, session, result, settled) => {
                self.finish(id, *session, result, settled);
            }
            Msg::Settled(id, undo, settled) => self.settled(id, undo, settled),
            Msg::Planning(text) => self.note(&text, Ink::Tan),
            Msg::Planned(planner, result) => self.planned(planner, result),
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
        // Only a second Ctrl+C right after the first quits.
        let warned = std::mem::take(&mut self.warned);
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if running {
                    self.cancel();
                } else if self.input.is_empty() {
                    self.leave(warned);
                } else {
                    self.input.set("");
                }
            }
            KeyCode::Char('d') if ctrl && self.input.is_empty() => self.leave(warned),
            KeyCode::Char('o') if ctrl => self.detail = !self.detail,
            KeyCode::Char('p') if ctrl => self.input.recall(true),
            KeyCode::Char('n') if ctrl => self.input.recall(false),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            // Many terminals send Ctrl+Backspace as Ctrl+H.
            KeyCode::Char('w' | 'h') if ctrl => self.input.delete_word(),
            KeyCode::Char('u') if ctrl => self.input.delete_to_start(),
            KeyCode::Char('j') if ctrl => self.input.insert("\n"),
            KeyCode::Char(c @ '1'..='9') if alt && !ctrl => {
                self.open_lane(c as usize - '1' as usize);
            }
            // AltGr arrives as Ctrl+Alt on Windows and types characters.
            KeyCode::Char(c) if ctrl == alt => self.input.insert(&c.to_string()),
            KeyCode::Char(_) => {}
            KeyCode::Enter if !key.modifiers.is_empty() => {
                self.input.insert("\n");
            }
            KeyCode::Enter if self.choosing() => {
                self.open_lane(self.chosen());
                self.view = View::History;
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
            KeyCode::Up if self.choosing() => self.chosen = self.chosen().saturating_sub(1),
            KeyCode::Down if self.choosing() => {
                self.chosen = (self.chosen() + 1).min(self.lanes.len() - 1);
            }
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
        match self.view {
            View::Changes => self.lane().load_changes(),
            View::Tasks => self.chosen = self.open,
            _ => {}
        }
    }

    /// Whether ↑↓ and Enter choose an agent in the view of the tasks.
    fn choosing(&self) -> bool {
        self.view == View::Tasks && self.lanes.len() > 1 && self.input.is_empty()
    }

    /// The place of the agent that the view of the tasks has chosen.
    fn chosen(&self) -> usize {
        self.chosen.min(self.lanes.len() - 1)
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

    /// Starts waiting tasks where places are free: those of the opened agent
    /// first, then those of the others by number.
    fn start(&mut self) {
        let text_mode = self.text_mode();
        // While Agento ends, nothing new begins.
        if self.quit {
            return;
        }
        let Link::Ready(model) = &self.link else {
            return;
        };
        let model = model.clone();
        let seats: Vec<Seat> = self.lanes.iter().map(Lane::seat).collect();
        for place in scheduler::choose(&seats, self.open, self.workers()) {
            if self.lanes[place].stale {
                self.renew_sandbox(place);
            }
            self.lanes[place].start(&model, &self.limits, text_mode);
        }
    }

    /// Cancels the task of the opened agent; the others go on.
    fn cancel(&self) {
        self.lane().cancel();
    }

    fn progress(&mut self, id: usize, event: worker::Event) {
        let Some(lane) = self.find(id) else { return };
        if lane.progress(event) && self.host.is_running() {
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
        let task = lane
            .running
            .as_ref()
            .map(|run| lane.tasks[run.task].text.clone());
        let report = match &result {
            Some(Ok(answer)) => answer.clone(),
            Some(Err(e)) => e.to_string(),
            None => String::new(),
        };
        let Some(state) = lane.finish(session, result, settled, text_mode) else {
            return;
        };
        // Changes that stay open after a task that is done are a conflict,
        // nothing to wink at.
        let (open, conflict, number) = (lane.open, lane.conflict, lane.id);
        if id != self.lane().key {
            self.notice(number, state, (open, conflict), &task.unwrap_or_default());
        }
        match state {
            State::Done if !open => self.mascot.feel(mascot::Mood::Wink),
            State::Failed => self.mascot.feel(mascot::Mood::Startled),
            _ => {}
        }
        if state == State::Failed {
            // Finds out whether the server is still there.
            self.connect();
        }
        self.plan_task_ended(id, state, (open, conflict), &report);
        self.start();
    }

    /// Tells about the end of a task of an agent that is not opened, unless
    /// it was cancelled. `left` says whether its changes stayed in its copy
    /// and whether they contradict the project.
    fn notice(&mut self, id: usize, state: State, left: (bool, bool), task: &str) {
        let (what, ink) = match (state, left) {
            (_, (_, true)) => ("hat einen Konflikt", Ink::Copper),
            (State::Done, (false, _)) => ("ist fertig", Ink::Green),
            (State::Done | State::Failed, _) => ("meldet einen Fehler", Ink::Red),
            (State::Cancelled | State::Waiting | State::Running, _) => return,
        };
        let task = task.lines().next().unwrap_or("");
        self.notices
            .push((id, format!("Agent {id} {what}: {task}"), ink));
        let extra = self.notices.len().saturating_sub(MAX_NOTICES);
        self.notices.drain(..extra);
    }

    fn settled(&mut self, id: usize, undo: bool, settled: Settled) {
        let text_mode = self.text_mode();
        if let Some(lane) = self.find(id) {
            lane.settled(undo, settled, text_mode);
            self.start();
        }
    }
}
