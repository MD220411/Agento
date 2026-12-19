//! Runs the tasks of agents. The interface and `agento task` both hand a
//! task over here, so that a task runs the same way in both and several can
//! run side by side.

use crate::config::Result;
use crate::model::Model;
use crate::reviewer::{Rejected, Reviewer};
use crate::tools::Tools;
use crate::worker::{Emit, Session, Stats};
use crate::workspace::{Outcome, Place, Workspace};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Shared with the interface, which shows the changes while a task runs.
pub type Space = Arc<tokio::sync::Mutex<Workspace>>;

/// An agent: its conversation, its tools and its folder.
pub struct Agent {
    pub session: Session,
    /// The same as the session's, to point them at the copy.
    pub tools: Arc<Tools>,
    /// Its folder with a copy of the project, which keeps its work apart
    /// from the project and from other agents until it is done. That holds
    /// without a container too: a container protects the computer, the copy
    /// separates the work. Without a folder, the agent works in the project
    /// itself.
    pub space: Option<Space>,
    /// Who looks at the change before it lands, and the task it is for.
    pub review: Option<(Arc<Reviewer>, String)>,
}

/// What became of a task.
pub struct Ran {
    /// The answer or why the task failed; nothing if it was cancelled.
    pub result: Option<Result<String>>,
    /// Nothing without a folder, or if the task ended before its copy began.
    pub settled: Option<Settled>,
    pub stats: Stats,
}

/// What became of the changes of a task.
pub struct Settled {
    pub outcome: std::result::Result<Outcome, String>,
    /// The copy has changes that the project does not have.
    pub open: bool,
}

impl Agent {
    /// Begins the copy, works on the task and brings the changes into the
    /// project, or keeps them in the copy if the task has not succeeded.
    /// When `cancel` completes first, the task stops where it is. Fails
    /// only if the copy cannot begin.
    pub async fn run(
        &mut self,
        task: &str,
        emit: Emit<'_>,
        cancel: impl Future<Output = ()>,
    ) -> Result<Ran> {
        // Once the copy has begun: how long the folder had waited for the
        // project lock before.
        let mut begun = None;
        let work = async {
            if let Some(space) = &self.space {
                let mut space = space.lock().await;
                let waited = space.waited();
                let fresh = !space.is_open();
                self.tools.set_root(space.begin(true).await?);
                self.tools.set_scratch(space.scratch(fresh));
                begun = Some(waited);
            }
            let _ready = self.tools.ready();
            Ok::<_, String>(self.session.run(task, emit).await)
        };
        let result = tokio::select! {
            result = work => Some(result),
            () = cancel => None,
        };
        let mut result = result.transpose()?;
        let settled = match (&self.space, begun) {
            // Otherwise a warm-up may still hold it while it copies.
            (Some(space), Some(waited)) => {
                let mut space = space.lock().await;
                // The changes of a failed task in the project itself are
                // there anyway. With a human present they are taken over,
                // so that `/undo` can take them back.
                let take_over = self.session.is_interactive() && !space.is_open();
                // A command can change what `write` and `edit` refuse to,
                // so the changes are looked at before they land.
                let touched = if matches!(result, Some(Ok(_))) && self.tools.protects() {
                    let pending = space.pending().await;
                    let names = |outcome: &Outcome| {
                        let files = outcome.files.iter().map(|file| file.name.as_str());
                        self.tools.protected_among(files)
                    };
                    let touched = pending.as_ref().map_or_else(|_| Vec::new(), names);
                    Some(pending)
                        .filter(|pending| pending.is_err() || !touched.is_empty())
                        .map(|pending| (pending, touched))
                } else {
                    None
                };
                // Last, a reviewer reads what would land.
                let wanted = self.review.as_ref();
                let wanted = wanted.filter(|_| matches!(result, Some(Ok(_))) && touched.is_none());
                let mut rejected = false;
                if let Some((reviewer, task)) = wanted {
                    let diff = space.diff().await.ok().flatten().unwrap_or_default();
                    if !diff.trim().is_empty() {
                        let root = self.tools.root();
                        let (defects, cost) = reviewer.judge(&root, task, &diff, emit).await;
                        self.session.stats.add(&cost);
                        if let Some(defects) = defects {
                            result = Some(Err(Box::new(Rejected(defects))));
                            rejected = true;
                        }
                    }
                }
                let outcome = match touched {
                    None if rejected => space.pending().await,
                    Some((pending, touched)) => {
                        if !touched.is_empty() {
                            let touched = touched.join(", ");
                            result = Some(Err(format!(
                                "Die Aufgabe hat geschützte Dateien geändert: {touched}. Nichts \
                                davon ist im Projekt."
                            )
                            .into()));
                        }
                        pending
                    }
                    None if matches!(result, Some(Ok(_))) || take_over => space.finish().await,
                    None => space.pending().await,
                };
                self.session.stats.lock = space.waited().saturating_sub(waited);
                Some(Settled {
                    outcome,
                    open: space.is_open(),
                })
            }
            _ => None,
        };
        Ok(Ran {
            result,
            settled,
            stats: self.session.stats.clone(),
        })
    }
}

/// What an agent is told when it takes up a task again whose changes
/// contradict what the project has by now.
pub fn conflict_remark(files: &[String]) -> String {
    let files = files.join(", ");
    format!(
        "The user or another agent has changed the same places in the project in the \
        meantime: {files}. Where both versions could be put together, the files contain \
        conflict markers; resolve them so that both intentions are kept. Other files are as \
        the project has them."
    )
}

/// How a task ended, as `agento task` reports it.
#[derive(Debug, PartialEq)]
pub enum End {
    /// Done, and its changes are in the project.
    Landed,
    /// Done, but its changes contradict those of another in these files.
    Conflict(Vec<String>),
    /// Not done, and its changes wait in the copy; the reason.
    Open(String),
    /// Not done, and nothing of it is left open; the reason.
    Failed(String),
}

impl Ran {
    /// A task without a folder works in the project itself, where whatever
    /// it changed is there anyway.
    pub fn end(&self) -> End {
        let reason = match &self.result {
            Some(Ok(_)) => None,
            Some(Err(e)) => Some(e.to_string()),
            None => Some("abgebrochen".to_string()),
        };
        let outcome = self.settled.as_ref().map(|settled| &settled.outcome);
        match (outcome, reason) {
            (Some(Err(e)), _) => End::Failed(e.clone()),
            (Some(Ok(outcome)), reason) => match (&outcome.place, reason) {
                (Place::Conflict(files), _) => End::Conflict(files.clone()),
                (Place::Copy, reason) => End::Open(reason.unwrap_or_default()),
                (Place::Project, None) => End::Landed,
                (Place::Project, Some(reason)) => End::Failed(reason),
            },
            // Without a folder, in the project itself.
            (None, None) => End::Landed,
            (None, Some(reason)) => End::Failed(reason),
        }
    }
}

/// Agents at the same time unless the user says otherwise: more agents than
/// slots keep the model busy, but each costs a copy and a container.
pub fn workers(slots: usize) -> usize {
    (2 * slots).clamp(2, 8)
}

/// What the interface's scheduler needs to know about an agent.
#[derive(Clone, Copy, Default, Debug)]
pub struct Seat {
    /// The number of its folder, which orders the agents.
    pub number: usize,
    /// A task of it waits.
    pub waiting: bool,
    /// It waits for the human to continue, after a stop, a conflict or a
    /// restart.
    pub paused: bool,
    pub running: bool,
    /// Its changes are being taken over or back.
    pub landing: bool,
}

/// The agents to start now, by their position. Free places go to the opened
/// agent first, because the human waits for it, then by number.
pub fn choose(seats: &[Seat], open: usize, workers: usize) -> Vec<usize> {
    let running = seats.iter().filter(|seat| seat.running).count();
    let free = workers.saturating_sub(running);
    let can_start = |seat: &Seat| seat.waiting && !seat.paused && !seat.running && !seat.landing;
    let mut chosen: Vec<usize> = (0..seats.len()).filter(|&i| can_start(&seats[i])).collect();
    chosen.sort_by_key(|&i| (i != open, seats[i].number));
    chosen.truncate(free);
    chosen
}

/// How many agents are running or ready, to judge how well they use the
/// model's slots. An agent is running or ready from the start to the end of
/// `Session::run`, except while one of its commands waits for a place in
/// the queue for heavy commands. Waiting for the project lock happens
/// outside `Session::run` and does not count. Waiting for a slot or for the
/// model server does: the agent then wants the model.
pub struct Demand {
    model: Arc<Model>,
    load: Mutex<Load>,
}

#[derive(Default)]
struct Load {
    agents: usize,
    /// The time with at least as many agents as slots and the slot time in
    /// it, without the current such time.
    full: Duration,
    busy: Duration,
    /// When the current such time began, and the slot time until then.
    since: Option<(Instant, Duration)>,
}

impl Demand {
    pub fn new(model: Arc<Model>) -> Self {
        Demand {
            model,
            load: Mutex::default(),
        }
    }

    /// Counts an agent until the guard is dropped.
    pub fn enter(&self) -> Presence<'_> {
        self.change(true);
        Presence {
            demand: self,
            present: true,
        }
    }

    /// Stops counting an agent until the guard is dropped.
    pub fn leave(&self) -> Presence<'_> {
        self.change(false);
        Presence {
            demand: self,
            present: false,
        }
    }

    fn change(&self, more: bool) {
        let mut load = self.load.lock().unwrap();
        let slots = self.model.slots().in_use().1.max(1);
        let was_full = load.agents >= slots;
        if more {
            load.agents += 1;
        } else {
            load.agents -= 1;
        }
        match (was_full, load.agents >= slots) {
            (false, true) => load.since = Some((Instant::now(), self.model.slots().busy())),
            (true, false) => self.close(&mut load),
            _ => {}
        }
    }

    /// Adds the current time with an agent for every slot.
    fn close(&self, load: &mut Load) {
        if let Some((since, busy)) = load.since.take() {
            load.full += since.elapsed();
            load.busy += self.model.slots().busy().saturating_sub(busy);
        }
    }

    /// The time in which at least as many agents were running or ready as
    /// there are slots, and the slot time used in it.
    pub fn full(&self) -> (Duration, Duration) {
        let mut load = self.load.lock().unwrap();
        if load.since.is_some() {
            self.close(&mut load);
            load.since = Some((Instant::now(), self.model.slots().busy()));
        }
        (load.full, load.busy)
    }
}

/// Undoes `Demand::enter` or `Demand::leave` when dropped.
pub struct Presence<'a> {
    demand: &'a Demand,
    present: bool,
}

impl Drop for Presence<'_> {
    fn drop(&mut self) {
        self.demand.change(!self.present);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Endpoint, Limits, ToolMode};
    use crate::tools::temp_project;
    use crate::worker::tests::{mock, text_call};
    use crate::worker::Event;
    use crate::workspace::Place;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use tokio::sync::Notify;

    /// An agent that works in a copy of a project with `a.txt`, against a
    /// model server that answers with `replies`.
    async fn agent(name: &str, replies: Vec<Value>) -> (Agent, PathBuf) {
        agent_with(name, replies, Limits::default()).await
    }

    /// The same with limits of its own.
    async fn agent_with(name: &str, replies: Vec<Value>, limits: Limits) -> (Agent, PathBuf) {
        let root = temp_project(name);
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        let space = Workspace::open(&project, &root.join("data"), false).unwrap();
        let (url, _) = mock(replies).await;
        let mut ep = Endpoint::new(url);
        ep.tools = ToolMode::Text;
        let model = Arc::new(Model::connect(ep, Arc::default()).await.unwrap());
        let tools = Arc::new(Tools::new(project.clone(), &limits, None));
        let agent = Agent {
            session: Session::new(model, tools.clone(), limits, false),
            tools,
            space: Some(Arc::new(tokio::sync::Mutex::new(space))),
            review: None,
        };
        (agent, project)
    }

    fn write_a() -> Value {
        text_call("write", json!({ "path": "a.txt", "content": "agent" }))
    }

    fn names(settled: &Settled) -> Vec<String> {
        let outcome = settled.outcome.as_ref().unwrap();
        outcome.files.iter().map(|f| f.name.clone()).collect()
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[tokio::test]
    async fn a_finished_task_lands_in_the_project() {
        let done = text_call("done", json!({ "summary": "changed" }));
        let (mut agent, project) = agent("run-lands", vec![write_a(), done]).await;
        let pending = std::future::pending();
        let ran = agent.run("Change a.", &|_| {}, pending).await.unwrap();
        assert_eq!(ran.result.unwrap().unwrap(), "changed");
        assert_eq!(ran.stats.steps, 2);
        let settled = ran.settled.unwrap();
        assert_eq!(settled.outcome.as_ref().unwrap().place, Place::Project);
        assert_eq!(names(&settled), ["a.txt"]);
        assert!(!settled.open);
        assert_eq!(read(project.join("a.txt")), "agent\n");
    }

    #[tokio::test]
    async fn a_command_that_changes_a_protected_file_does_not_land() {
        let limits = Limits {
            protected: vec!["a.txt".into()],
            ..Limits::default()
        };
        // Works in every shell, where `write` would be refused.
        let command = text_call("shell", json!({ "command": "echo agent> a.txt" }));
        let done = text_call("done", json!({ "result": "done", "summary": "changed" }));
        let (mut agent, project) = agent_with("run-protected", vec![command, done], limits).await;
        let pending = std::future::pending();
        let ran = agent.run("Change a.", &|_| {}, pending).await.unwrap();
        let error = ran
            .result
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("geschützte Dateien geändert: a.txt"),
            "{error}"
        );
        assert!(matches!(ran.end(), End::Open(_)));
        let settled = ran.settled.unwrap();
        assert_eq!(settled.outcome.as_ref().unwrap().place, Place::Copy);
        assert!(settled.open);
        assert_eq!(read(project.join("a.txt")), "a\n");
    }

    #[tokio::test]
    async fn a_failed_task_stays_open_in_the_copy() {
        let (mut agent, project) = agent("run-fails", vec![write_a(), json!(400)]).await;
        let pending = std::future::pending();
        let ran = agent.run("Change a.", &|_| {}, pending).await.unwrap();
        assert!(ran.result.unwrap().is_err());
        let settled = ran.settled.unwrap();
        assert_eq!(settled.outcome.as_ref().unwrap().place, Place::Copy);
        assert_eq!(names(&settled), ["a.txt"]);
        assert!(settled.open);
        assert_eq!(read(project.join("a.txt")), "a\n");
        let copy = agent.space.unwrap().lock().await.copy();
        assert_eq!(read(copy.join("a.txt")), "agent\n");
    }

    #[tokio::test]
    async fn a_cancelled_task_keeps_its_changes_in_the_copy() {
        // The server is gone after the first step, so the second waits for
        // it until the task is cancelled.
        let (mut agent, project) = agent("run-cancelled", vec![write_a()]).await;
        let cancel = Notify::new();
        let emit = |event| {
            if matches!(event, Event::Result { .. }) {
                cancel.notify_one();
            }
        };
        let ran = agent.run("Change a.", &emit, cancel.notified()).await;
        let ran = ran.unwrap();
        assert!(ran.result.is_none());
        let settled = ran.settled.unwrap();
        assert_eq!(settled.outcome.as_ref().unwrap().place, Place::Copy);
        assert!(settled.open);
        assert_eq!(read(project.join("a.txt")), "a\n");
    }

    #[tokio::test]
    async fn a_task_cancelled_before_its_copy_leaves_nothing_to_settle() {
        let (mut agent, _) = agent("run-early", Vec::new()).await;
        let ran = agent.run("Change a.", &|_| {}, async {}).await.unwrap();
        assert!(ran.result.is_none() && ran.settled.is_none());
        let space = agent.space.unwrap();
        assert!(!space.lock().await.is_open());
    }

    #[tokio::test]
    async fn a_task_knows_how_long_it_waited_for_the_project_lock() {
        let done = text_call("done", json!({ "summary": "changed" }));
        let (mut agent, _) = agent("run-lock", vec![write_a(), done]).await;
        let pending = std::future::pending();
        let ran = agent.run("Change a.", &|_| {}, pending).await.unwrap();
        assert_eq!(ran.end(), End::Landed);
        let space = agent.space.unwrap();
        assert!(ran.stats.lock <= space.lock().await.waited());
    }

    fn waiting(number: usize) -> Seat {
        Seat {
            number,
            waiting: true,
            ..Seat::default()
        }
    }

    #[test]
    fn the_opened_agent_starts_first_and_then_the_others_by_number() {
        let seats = [waiting(3), waiting(1), waiting(2)];
        assert_eq!(choose(&seats, 0, 8), [0, 1, 2]);
        assert_eq!(choose(&seats, 2, 2), [2, 1]);
    }

    #[test]
    fn paused_landing_running_and_idle_agents_do_not_start() {
        let paused = Seat {
            paused: true,
            ..waiting(1)
        };
        let landing = Seat {
            landing: true,
            ..waiting(2)
        };
        let running = Seat {
            running: true,
            ..waiting(3)
        };
        let idle = Seat {
            number: 4,
            ..Seat::default()
        };
        let seats = [paused, landing, running, idle, waiting(5)];
        assert_eq!(choose(&seats, 0, 8), [4]);
        // The running one takes one of two places.
        assert_eq!(choose(&seats, 0, 2), [4]);
        assert_eq!(choose(&seats, 0, 1), Vec::<usize>::new());
    }

    #[tokio::test]
    async fn demand_counts_the_time_with_an_agent_for_every_slot() {
        let (url, _) = mock(Vec::new()).await;
        let mut ep = Endpoint::new(url);
        ep.slots = 2;
        let model = Arc::new(Model::connect(ep, Arc::default()).await.unwrap());
        let demand = Demand::new(model.clone());
        let pause = Duration::from_millis(50);
        let started = Instant::now();
        let one = demand.enter();
        tokio::time::sleep(pause).await;
        assert_eq!(demand.full(), (Duration::ZERO, Duration::ZERO));
        let two = demand.enter();
        let slot = model.slots().try_take();
        tokio::time::sleep(pause).await;
        // A command of the second waits in the queue.
        let away = demand.leave();
        tokio::time::sleep(pause).await;
        drop((away, slot, two, one));
        let (full, busy) = demand.full();
        assert!(
            full >= pause && full + 2 * pause <= started.elapsed(),
            "{full:?}"
        );
        let tolerance = Duration::from_millis(1);
        assert!(
            busy >= pause && busy <= full + tolerance,
            "{busy:?} {full:?}"
        );
        assert_eq!(demand.full().0, full);
    }
}
