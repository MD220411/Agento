//! One agent in the interface: its conversation and tasks, its folder and
//! container, and what becomes of its work. The interface shows one of them
//! at a time.

use super::changes::Changes;
use super::saved::{self, Saved};
use super::screen::{self, Ink};
use super::{view, Msg};
use crate::config::{Limits, Result};
use crate::model::Model;
use crate::sandbox::Sandbox;
use crate::scheduler::{Agent, Seat, Space};
use crate::tools::Tools;
use crate::worker::{self, Session, Stats, Wait};
use crate::workspace::{FileChange, Outcome, Place, Workspace};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Notify;
use tokio::task::AbortHandle;

/// While a task runs, the conversation is saved at most this often.
pub const SAVE: Duration = Duration::from_secs(2);

pub const OPEN: &str =
    "Die Änderungen der letzten Aufgabe sind noch nicht im Projekt. „weiter“ setzt die \
    Arbeit fort, /apply übernimmt sie so, /undo verwirft sie.";

/// What became of the changes of a task.
pub struct Settled {
    outcome: std::result::Result<Option<Outcome>, String>,
    /// There are changes that the project does not have.
    open: bool,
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
    pub text: String,
    pub state: State,
    pub figures: Option<(Stats, Duration)>,
}

#[derive(PartialEq)]
pub enum Phase {
    /// Before the first step.
    Copying,
    Reading,
    Thinking,
    Answering,
    Drafting(String, usize),
    Tool,
    Waiting(Wait),
}

pub struct Run {
    pub task: usize,
    pub step: usize,
    pub phase: Phase,
    pub started: Instant,
    pub cancel: Arc<Notify>,
    /// The run has waited for the server, which was then asked to come back.
    pub revived: bool,
    /// Where the items of the current step begin, so a retry drops only those.
    pub shown: usize,
    /// What it did before it began to wait, and does again once it has
    /// what it waited for.
    pub before: Option<Phase>,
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

/// An agent as the interface knows it.
pub struct Lane {
    /// The number of its folder; without a folder there is only one agent,
    /// and it is 0.
    pub id: usize,
    /// Messages of its tasks carry it, because its place among the others
    /// changes when one closes, and a new agent may get the folder number
    /// of a closed one while messages of the old one are still on the way.
    pub key: usize,
    /// The project.
    root: PathBuf,
    pub tools: Arc<Tools>,
    space: Option<Space>,
    /// Why there is none.
    pub no_space: Option<String>,
    /// The folder of the copy, or the project without one.
    pub work: PathBuf,
    /// The folder for the saved conversation.
    folder: Option<PathBuf>,
    /// There are changes that the project does not have.
    pub open: bool,
    /// They contradict changes in the project, which stays as it is until
    /// the agent has put both together.
    pub conflict: bool,
    /// Changes are being taken over or back.
    settling: bool,
    /// The next session continues the saved conversation.
    pub restored: bool,
    pub can_resume: bool,
    pub session: Option<Session>,
    /// Told to the model with the next task.
    remark: Option<String>,
    pub tasks: Vec<Task>,
    /// After a cancelled or failed task the queue waits for the human.
    pub held: bool,
    pub running: Option<Run>,
    pub items: Vec<Item>,
    pub past: view::Past,
    /// Calls without a result yet: their number and position in `items`.
    calls: Vec<(usize, usize)>,
    pub changes: Changes,
    pub used: u64,
    pub speed: f32,
    /// Starts the container.
    pub preparing: Option<AbortHandle>,
    /// The settings for containers have changed since its container was
    /// made, which takes effect with its next task.
    pub stale: bool,
    /// Something to save has happened since it was last saved, and when.
    dirty: Cell<bool>,
    saved: Cell<Option<Instant>>,
    tx: UnboundedSender<Msg>,
}

impl Lane {
    /// `space` is the folder, or why the agent has to work in the project
    /// itself.
    pub fn new(
        root: PathBuf,
        tools: Tools,
        space: std::result::Result<Workspace, String>,
        tx: UnboundedSender<Msg>,
    ) -> Self {
        let (mut space, no_space) = match space {
            Ok(space) => (Some(space), None),
            Err(e) => (None, Some(e)),
        };
        let id = space.as_ref().and_then(Workspace::number).unwrap_or(0);
        static KEYS: AtomicUsize = AtomicUsize::new(0);
        let key = KEYS.fetch_add(1, Ordering::Relaxed);
        // Waiting for the project lock happens in the folder.
        if let Some(space) = &mut space {
            let tx = tx.clone();
            space.watch(move |event| {
                let _ = tx.send(Msg::Agent(key, event));
            });
        }
        Lane {
            id,
            key,
            work: space.as_ref().map_or(root.clone(), Workspace::copy),
            folder: space.as_ref().map(|s| s.dir().to_path_buf()),
            open: space.as_ref().is_some_and(Workspace::is_open),
            conflict: false,
            space: space.map(|space| Arc::new(tokio::sync::Mutex::new(space))),
            no_space,
            root,
            tools: Arc::new(tools),
            settling: false,
            restored: false,
            can_resume: false,
            session: None,
            remark: None,
            tasks: Vec::new(),
            held: false,
            running: None,
            items: Vec::new(),
            past: view::Past::default(),
            calls: Vec::new(),
            changes: Changes::default(),
            used: 0,
            speed: 0.0,
            preparing: None,
            stale: false,
            dirty: Cell::new(false),
            saved: Cell::new(None),
            tx,
        }
    }

    /// What the scheduler needs to know about it.
    pub fn seat(&self) -> Seat {
        Seat {
            number: self.id,
            waiting: self.waiting().next().is_some(),
            paused: self.held,
            running: self.running.is_some(),
            landing: self.settling,
        }
    }

    pub fn note(&mut self, text: &str, ink: Ink) {
        self.push(Item::Note(text.into(), ink));
    }

    pub fn push(&mut self, item: Item) {
        self.items.push(item);
    }

    pub fn waiting(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|t| t.state == State::Waiting)
    }

    /// Whether tasks wait for the human to continue.
    pub fn is_held(&self) -> bool {
        self.held && self.waiting().next().is_some()
    }

    /// Whether a task runs or changes are being taken over or back.
    pub fn is_busy(&self) -> bool {
        self.running.is_some() || self.settling
    }

    /// Puts a task into the queue. After a cancelled task the new one is
    /// most likely its correction, so it goes before those already waiting.
    pub fn add(&mut self, text: String) {
        let next = self.tasks.iter().position(|t| t.state == State::Waiting);
        let place = next.filter(|_| self.held).unwrap_or(self.tasks.len());
        let task = Task {
            text,
            state: State::Waiting,
            figures: None,
        };
        self.tasks.insert(place, task);
    }

    /// Forgets the conversation, so that the next task begins a new one.
    pub fn clear(&mut self) {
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

    /// Copies the project ahead of the first task.
    pub fn warm_up(&self) {
        let in_copy = self.tools.sandbox().is_some();
        if let Some(space) = self.space.clone() {
            tokio::spawn(async move { space.lock().await.warm_up(in_copy).await });
        }
    }

    /// `text_mode` says how the calls in the conversation are recorded.
    pub fn save(&self, text_mode: bool) {
        self.dirty.set(false);
        self.saved.set(Some(Instant::now()));
        // Nothing has happened yet; the previous conversation stays.
        let Some(folder) = self.folder.as_ref().filter(|_| !self.tasks.is_empty()) else {
            return;
        };
        saved::save(folder, &self.tasks, &self.items, self.used, text_mode);
    }

    /// Saves what has happened while a task runs, but not more often than
    /// every `SAVE`, because the model may write many pieces a second.
    pub fn save_soon(&self, text_mode: bool, now: Instant) {
        let due = self.saved.get().is_none_or(|saved| now >= saved + SAVE);
        if self.dirty.get() && due {
            self.save(text_mode);
        }
    }

    /// Brings the saved conversation back if something in it is unfinished,
    /// or if the human wants it. With `landed`, the running task has ended
    /// and its changes are in the project.
    pub fn restore(&mut self, wanted: bool, landed: bool, text_mode: bool) {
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
            text_mode: saved_mode,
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
        self.restored = saved_mode == text_mode;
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
    pub fn prepare(&mut self, old: Option<Arc<Sandbox>>) {
        let (id, tx, new) = (self.key, self.tx.clone(), self.tools.sandbox());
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
                    let _ = tx.send(Msg::Sandbox(id, None));
                };
                let failure = new.prepare(&report).await.err();
                let _ = tx.send(Msg::Sandbox(id, failure));
            }
        });
        if let Some(previous) = self.preparing.replace(preparing.abort_handle()) {
            previous.abort();
        }
    }

    pub fn load_changes(&self) {
        let (id, root, tx) = (self.key, self.root.clone(), self.tx.clone());
        let space = self.space.clone();
        tokio::spawn(async move {
            let diff = match space {
                Some(space) => space.lock().await.diff().await,
                None => Ok(None),
            };
            // While a command runs, files may not be readable yet.
            if let Ok(diff) = diff {
                let _ = tx.send(Msg::Changes(id, Changes::load(&root, diff).await));
            }
        });
    }

    /// Takes changes back, or over into the project.
    pub fn settle(&mut self, undo: bool) {
        let Some(space) = self.space.clone() else {
            let why = self.no_space.clone().unwrap_or_default();
            self.note(
                &format!("Das geht in diesem Projekt nicht: {why}"),
                Ink::Copper,
            );
            return;
        };
        self.settling = true;
        let (id, tx) = (self.key, self.tx.clone());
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
            let _ = tx.send(Msg::Settled(id, undo, Settled { outcome, open }));
        });
    }

    pub fn settled(&mut self, undo: bool, settled: Settled, text_mode: bool) {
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
                        self.conflict = false;
                        self.note(&format!("Verworfen: {names}"), Ink::Green);
                        self.remark =
                            Some("The user discarded the changes of the unfinished task.".into());
                    }
                    Place::Project if undo => {
                        self.conflict = false;
                        self.note(&format!("Zurückgenommen: {names}"), Ink::Green);
                        self.remark =
                            Some("The user took back the changes of an earlier task.".into());
                    }
                    Place::Project => {
                        self.conflict = false;
                        self.note(&format!("Übernommen: {names}"), Ink::Green);
                    }
                }
            }
        }
        self.load_changes();
        self.save(text_mode);
    }

    /// The human or another agent has changed the same places in the
    /// project as this one.
    pub fn conflict(&mut self, files: &[String]) {
        let files = files.join(", ");
        (self.held, self.conflict) = (true, true);
        self.note(
            &format!(
                "Im Projekt haben du oder ein anderer Agent dieselben Stellen geändert: {files}. \
                Das Projekt ist unverändert. „weiter“ lässt den Agenten beides zusammenführen, \
                /undo verwirft seine Änderungen."
            ),
            Ink::Copper,
        );
        self.remark = Some(format!(
            "The user or another agent has changed the same places in the project in the \
            meantime: {files}. Where both versions could be put together, the files contain \
            conflict markers; resolve them so that both intentions are kept. Other files are as \
            the project has them."
        ));
    }

    /// Starts the next waiting task if nothing in the agent stands in the
    /// way. With `copy` it works in its copy even without a container,
    /// which only tests want.
    pub fn start(&mut self, model: &Arc<Model>, limits: &Limits, text_mode: bool, copy: bool) {
        if self.is_busy() || self.held {
            return;
        }
        let next = self.tasks.iter().position(|t| t.state == State::Waiting);
        let Some(task) = next else { return };
        // Its container lives as long as its conversation and starts with
        // its first task.
        if self.preparing.is_none() && self.tools.sandbox().is_some() {
            self.prepare(None);
        }

        let mut session = self.session.take().unwrap_or_else(|| {
            let (model, tools) = (model.clone(), self.tools.clone());
            let mut session = Session::new(model, tools, limits.clone(), true);
            if let Some(folder) = &self.folder {
                session.keep(saved::conversation(folder));
            }
            if std::mem::take(&mut self.restored) {
                session.restore();
            }
            session
        });
        session.model = model.clone();
        session.limits = limits.clone();
        self.tasks[task].state = State::Running;
        let text = self.tasks[task].text.clone();
        self.push(Item::User(text.clone()));
        let text = match self.remark.take() {
            Some(remark) => format!("({remark})\n\n{text}"),
            None => text,
        };

        let phase = match &self.space {
            Some(_) if copy || self.tools.sandbox().is_some() => Phase::Copying,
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
            before: None,
        });
        self.save(text_mode);
        let mut agent = Agent {
            session,
            tools: self.tools.clone(),
            space: self.space.clone(),
            copy,
        };
        let (id, tx, open) = (self.key, self.tx.clone(), self.open);
        tokio::spawn(async move {
            let emit = |event| {
                let _ = tx.send(Msg::Agent(id, event));
            };
            let unchanged = Settled {
                outcome: Ok(None),
                open,
            };
            let (result, settled) = match agent.run(&text, &emit, cancel.notified()).await {
                Ok(ran) => {
                    let settled = ran.settled.map_or(unchanged, |settled| Settled {
                        outcome: settled.outcome.map(Some),
                        open: settled.open,
                    });
                    (ran.result, settled)
                }
                Err(e) => (Some(Err(e)), unchanged),
            };
            let _ = tx.send(Msg::Finished(id, Box::new(agent.session), result, settled));
        });
    }

    pub fn cancel(&self) {
        if let Some(run) = &self.running {
            run.cancel.notify_one();
        }
    }

    /// Shows what the running task does. Returns whether the server should be
    /// asked to come back, because the task has begun to wait for it.
    pub fn progress(&mut self, event: worker::Event) -> bool {
        let Some(run) = &mut self.running else {
            return false;
        };
        self.dirty.set(true);
        match event {
            worker::Event::Step(step) => {
                run.step = step;
                (run.phase, run.before) = (Phase::Reading, None);
                run.shown = self.items.len();
            }
            worker::Event::Retry => {
                (run.phase, run.before) = (Phase::Reading, None);
                // Only a reply streams, and its calls come after it; notes stay.
                let streamed = |item: &Item| matches!(item, Item::Thought(_) | Item::Text(_));
                let step = self.items.split_off(run.shown.min(self.items.len()));
                self.items
                    .extend(step.into_iter().filter(|item| !streamed(item)));
            }
            worker::Event::Waiting(wait) => {
                let before = std::mem::replace(&mut run.phase, Phase::Waiting(wait));
                if !matches!(before, Phase::Waiting(_)) {
                    run.before = Some(before);
                }
                // Our own llama.cpp may have ended; connecting starts it again.
                return wait == Wait::Server && !std::mem::replace(&mut run.revived, true);
            }
            worker::Event::Waited => {
                if let Some(before) = run.before.take() {
                    run.phase = before;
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
                let Some(open) = self.calls.iter().position(|(call, _)| *call == id) else {
                    return false;
                };
                let (_, position) = self.calls.swap_remove(open);
                if let Some(Item::Call(call)) = self.items.get_mut(position) {
                    call.result = Some((output, elapsed));
                    if matches!(&*call.name, "write" | "edit" | "shell") {
                        self.load_changes();
                    }
                }
            }
        }
        false
    }

    /// Records how the running task ended and returns that, or nothing if
    /// no task was running.
    pub fn finish(
        &mut self,
        session: Session,
        result: Option<Result<String>>,
        settled: Settled,
        text_mode: bool,
    ) -> Option<State> {
        let run = self.running.take()?;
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
        self.conflict = !conflicts.is_empty();
        if let Some(e) = failure {
            self.note(&e, Ink::Red);
        }
        if !conflicts.is_empty() {
            self.conflict(&conflicts);
        } else if self.open {
            self.note(OPEN, Ink::Copper);
        }
        self.load_changes();
        self.save(text_mode);
        Some(state)
    }

    /// Ends its container and gives its folder back to the others. The
    /// conversation stays on disk, but not as unfinished, and the copy goes.
    pub fn close(mut self, text_mode: bool) {
        self.save(text_mode);
        if let Some(folder) = &self.folder {
            Workspace::set_unfinished(folder, false);
        }
        if let Some(preparing) = self.preparing.take() {
            preparing.abort();
        }
        let (sandbox, space) = (self.tools.sandbox(), self.space.take());
        tokio::spawn(async move {
            // The container sees the copy.
            if let Some(sandbox) = sandbox {
                sandbox.close().await;
            }
            if let Some(space) = space {
                space.lock().await.remove_copy();
            }
        });
    }

    /// Removes its folder when Agento ends, if nothing was ever asked there.
    pub fn discard_unused(&self) {
        if let Some(Ok(mut space)) = self.space.as_ref().map(|space| space.try_lock()) {
            super::saved::discard_unused(&mut space);
        }
    }

    /// What stays in the terminal after closing: the history in brief.
    pub fn farewell(&self) {
        let is_task = |item: &Item| matches!(item, Item::User(_));
        let first = self.items.iter().position(is_task);
        let items = &self.items[first.unwrap_or(self.items.len())..];
        let columns = crossterm::terminal::size().map_or(80, |(w, _)| usize::from(w).max(30));
        screen::print(&view::transcript(items, columns, false));
    }
}
