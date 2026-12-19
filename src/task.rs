//! `agento task`: tasks without the interface, one or several at once,
//! each with an agent of its own.

use crate::config::{self, Isolation, Limits, Result, ToolMode};
use crate::graph::{self, Status, Store};
use crate::model::Model;
use crate::planner::{self, Planned, Planner};
use crate::reviewer::{Rejected, Reviewer};
use crate::sandbox::{Fence, Sandbox};
use crate::scheduler::{self, Agent, Demand, End, Ran, Space};
use crate::tools::{self, Tools};
use crate::ui::screen::{span, Ink, Row};
use crate::ui::{self, view, Setup};
use crate::worker::{Event, OutOfSteps, Session, Stats, Wait};
use crate::workspace::{self, FileChange, Outcome, Place, Workspace};
use crate::{closing, server, Options};
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinSet;

/// Who says that a plan of several tasks may run.
#[derive(Clone, Copy, PartialEq)]
pub enum Approval {
    /// The user has said so with the command.
    Given,
    /// The user is there and is asked.
    Asked,
    /// Nobody is there: the plan waits for `agento run`.
    Later,
}

/// Rounds in which the planner may plan anew what has not landed.
const REPLANS: usize = 1;

/// Works on the tasks. With `plan`, they are goals that a planner turns
/// into tasks first.
pub async fn run(tasks: &[String], plan: Option<Approval>, options: Options) -> Result<()> {
    let setup = options.setup(true)?;
    let sandbox = setup.sandbox.clone();
    // Cancelling there instead of by the signal stops running commands and
    // the model server too.
    let stop = async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = closing() => {}
        }
    };
    let result = work(tasks, plan, setup, stop).await;
    if let Some(sandbox) = sandbox {
        sandbox.close().await;
        sandbox.stop_machine().await;
    }
    show(result?)
}

/// Prints the tasks of a project and what became of them.
pub fn status(root: &Path) -> Result<()> {
    let data = workspace::data_dir().ok_or("Der Ordner für Daten fehlt.")?;
    let home = data.join(workspace::name_of(root));
    println!("{}", listing(&Store::new(Some(&home)).read()?));
    Ok(())
}

/// The tasks of a graph, a line each, and below it why one failed.
fn listing(graph: &graph::Graph) -> String {
    if graph.tasks.is_empty() {
        return "Der Aufgabengraph ist leer.".into();
    }
    let line = |task: &graph::Task| {
        let status = match task.status {
            Status::Ready => "wartet",
            Status::Running => "läuft",
            Status::Done => "fertig",
            Status::Failed => "gescheitert",
        };
        let text = task.description.lines().next().unwrap_or("");
        let mut line = format!("{:>3}  {status:<11}  {text}", task.id);
        if !task.deps.is_empty() {
            let deps: Vec<String> = task.deps.iter().map(ToString::to_string).collect();
            line += &format!(" · nach {}", deps.join(", "));
        }
        if task.attempts > 1 {
            line += &format!(" · {} Anläufe", task.attempts);
        }
        if task.status == Status::Failed {
            line += &format!("\n{}", each_line("       ", &task.result));
        }
        line
    };
    let lines: Vec<String> = graph.tasks.iter().map(line).collect();
    lines.join("\n")
}

/// Prints the answer to one task. Fails unless all tasks have landed.
fn show(done: Done) -> Result<()> {
    match done {
        Done::One(answer) => println!("{answer}"),
        Done::Planned => {}
        Done::Many(ends) if ends.iter().all(|end| *end == End::Landed) => {}
        Done::Many(_) => return Err("Nicht alle Aufgaben sind gelandet.".into()),
    }
    Ok(())
}

/// What `agento task` has to show at the end.
#[derive(Debug)]
enum Done {
    /// The answer to the one task.
    One(String),
    /// How each of several tasks ended, in their order.
    Many(Vec<End>),
    /// A plan that waits for its approval.
    Planned,
}

/// What the agents of `agento task` share.
struct Shared {
    model: Arc<Model>,
    queue: Arc<Semaphore>,
    /// Only with several agents.
    demand: Option<Arc<Demand>>,
    limits: Limits,
    isolation: Isolation,
    text_mode: bool,
    /// Told when an agent waits for the model server.
    waiting: Notify,
    stopped: watch::Receiver<bool>,
}

impl Shared {
    /// An agent for a task, and its folder if it has one.
    fn agent(
        &self,
        root: PathBuf,
        sandbox: Option<Arc<Sandbox>>,
        space: Option<Workspace>,
        task: &str,
    ) -> (Agent, Option<PathBuf>) {
        let tools = Tools::new(root, &self.limits, sandbox).queue(self.queue.clone());
        tools.fence_as(&self.isolation);
        let tools = Arc::new(match &self.demand {
            Some(demand) => tools.track(demand.clone()),
            None => tools,
        });
        let mut session = Session::new(
            self.model.clone(),
            tools.clone(),
            self.limits.clone(),
            false,
        );
        let folder = space.as_ref().map(|space| space.dir().to_path_buf());
        if let Some(folder) = &folder {
            ui::saved::start(folder, task, self.text_mode);
            session.keep(ui::saved::conversation(folder));
        }
        let review = self.limits.review.then(|| {
            let reviewer = Reviewer::new(self.model.clone(), &self.limits);
            (Arc::new(reviewer), task.to_string())
        });
        let agent = Agent {
            session,
            tools,
            space: space.map(|space| Arc::new(tokio::sync::Mutex::new(space))),
            review,
        };
        (agent, folder)
    }

    /// Completes when `agento task` is cancelled.
    async fn stopped(&self) {
        let mut stopped = self.stopped.clone();
        // The sender lives until all agents have ended.
        let _ = stopped.wait_for(|stopped| *stopped).await;
    }
}

/// Works on the tasks: one as Agento always has, several at once. Stops
/// the tasks when `stop` completes.
async fn work(
    tasks: &[String],
    plan: Option<Approval>,
    setup: Setup,
    stop: impl Future<Output = ()>,
) -> Result<Done> {
    let Setup {
        root,
        user,
        mut endpoint,
        limits,
        isolation,
        exec,
        sandbox,
        space,
        ..
    } = setup;
    tokio::pin!(stop);
    let host = server::Host::new(user.clone());
    let loading = || eprintln!("llama.cpp startet …");
    let prepared = async {
        match &sandbox {
            Some(sandbox) => {
                let report = |text: &str| eprintln!("{text} …");
                sandbox.prepare(&report).await.map(|_| ())
            }
            None => {
                eprintln!("{}", describe_protection(Fence::find(&isolation, false)));
                Ok(())
            }
        }
    };
    let text_mode = endpoint.tools == ToolMode::Text;
    let (mut space, direct) = match space {
        Ok(space) => (Some(space), None),
        Err(why) => (None, Some(why)),
    };
    if let Some(why) = &direct {
        eprintln!("Der Agent arbeitet direkt im Projekt, ohne Kopie: {why}");
    }
    let copy = async {
        if let Some(space) = &mut space {
            space.warm_up(true).await;
        }
    };
    // Shared by all agents; it gets its places once the runtime has said
    // what it can carry.
    let queue = Arc::new(Semaphore::new(0));
    let places = async {
        let heavy = exec.heavy(tools::heavy(sandbox.as_deref()));
        queue.add_permits(heavy.await);
    };
    let searched = endpoint.url.is_empty();
    let connect = host.connect(&mut endpoint, &loading);
    let model: Result<Model> = tokio::select! {
        (result, prepared, (), ()) = async { tokio::join!(connect, prepared, copy, places) } => match result {
            Ok(model) => prepared.map(|()| model).map_err(Into::into),
            Err(e) if e.absent => {
                let elsewhere = "Läuft er woanders, nenne ihn mit `--url http://<Rechner>:<Port>/v1`. Sonst öffne";
                let open = if searched { elsewhere } else { "Öffne" };
                Err(format!("{}. {open} einmal `agento`, um llama.cpp einzurichten.", e.text).into())
            }
            Err(e) => Err(e.text.into()),
        },
        () = &mut stop => Err("abgebrochen".into()),
    };
    let model = match model {
        Ok(model) => Arc::new(model),
        Err(e) => {
            // Nothing has begun in the folder that was taken for the task.
            if let Some(space) = &mut space {
                ui::saved::discard_unused(space);
            }
            return Err(e);
        }
    };
    let slots = model.slots().in_use().1;
    eprintln!("{}", describe(&model, slots));
    // Only a copy keeps the work of agents apart.
    let workers = match &space {
        Some(_) => exec.workers(scheduler::workers(slots)),
        None => 1,
    };
    let home = space.as_ref().map(|space| space.home().to_path_buf());
    let store = Store::new(home.as_deref());
    let own = space.as_ref().and_then(Workspace::number);
    let start = endpoint.start.clone();
    let (stopping, stopped) = watch::channel(false);
    let shared = Arc::new(Shared {
        demand: Some(Arc::new(Demand::new(model.clone()))),
        model,
        queue,
        limits,
        isolation: isolation.clone(),
        text_mode,
        waiting: Notify::new(),
        stopped,
    });

    // A wait for the server starts our own llama.cpp again if it has ended,
    // as often as that happens; a foreign one is only waited for. The agents
    // keep their connection.
    let revive = async {
        let mut told = false;
        loop {
            shared.waiting.notified().await;
            if !std::mem::replace(&mut told, true) {
                eprintln!("Der Modellserver antwortet nicht. Agento wartet auf ihn …");
            }
            if host.is_running() {
                if let Err(failure) = host.connect(&mut endpoint, &loading).await {
                    eprintln!("{}", failure.text);
                }
            }
        }
    };
    let cancel = async {
        stop.await;
        stopping.send_replace(true);
        std::future::pending::<Infallible>().await
    };
    let run = async {
        let mut planner = None;
        let mut ids = Vec::new();
        if plan.is_some() && !tasks.is_empty() {
            eprintln!("Der Planer liest das Projekt …");
            let mut new = Planner::new(shared.model.clone(), root.clone(), &shared.limits);
            match ask(new.plan(tasks, &printer("[Plan] ", &shared)), &shared).await? {
                Ok(planned) => {
                    print_stats("[Plan] ", new.stats());
                    let goal = Planner::goal(tasks);
                    ids = enter_planned(&store, &planned, &goal, home.as_deref(), own, true)?;
                    planner = Some(new);
                }
                Err(e) => eprintln!(
                    "Der Planer hat keinen Plan geliefert: {e}. Die Aufgaben laufen, wie sie \
                    eingegeben sind."
                ),
            }
        }
        if planner.is_none() {
            ids = enter(&store, tasks, home.as_deref(), own)?;
        }
        if ids.is_empty() {
            eprintln!("Im Aufgabengraphen wartet keine Aufgabe.");
            return Ok(Done::Many(Vec::new()));
        }
        let several = ids.len() > 1;
        if several && planner.is_some() {
            println!("{}", show_plan(&store.read()?, &ids));
            let approved = match plan {
                Some(Approval::Given) => true,
                Some(Approval::Asked) => confirm(&shared).await,
                _ => false,
            };
            if !approved && plan == Some(Approval::Asked) {
                store.change(|graph| graph.tasks.retain(|task| !ids.contains(&task.id)))?;
                eprintln!("Der Plan ist verworfen.");
                return Ok(Done::Planned);
            }
            if !approved {
                eprintln!(
                    "Der Plan steht im Aufgabengraphen. `agento run` führt ihn aus; mit \
                    `agento task --yes` plant und startet Agento in einem Zug."
                );
                return Ok(Done::Planned);
            }
        }
        if several {
            eprintln!("{}", describe_agents(ids.len(), workers, direct.is_none()));
        }
        if several && workers > 1 && slots == 1 {
            hint_slots(&start, user.as_deref());
        }
        if !several && planner.is_none() {
            let task = store.change(|graph| begin(graph, ids[0], own))?;
            let text = task.map_or_else(String::new, |task| task.description);
            let (mut agent, folder) = shared.agent(root, sandbox, space, &text);
            let ran = match attempts(&mut agent, &text, "", &shared).await {
                Ok(ran) => ran,
                Err(e) => {
                    record(&store, ids[0], &End::Failed(e.to_string()), None, 1);
                    return Err(e);
                }
            };
            let answer = ran
                .0
                .result
                .as_ref()
                .and_then(|result| result.as_ref().ok());
            let end = ran.0.end();
            record(&store, ids[0], &end, answer.map(String::as_str), ran.1);
            return conclude(ran.0, folder.as_deref()).map(Done::One);
        }
        let places = Places {
            root,
            isolation: &isolation,
            workers,
            data: space.as_ref().map(|space| space.data().to_path_buf()),
            sandbox,
        };
        let (mut first, mut all, mut round) = (space, Vec::new(), 0);
        // The one task of a small goal has had its reviewer; a plan of
        // several is checked as a whole against the goal.
        let mut whole = several;
        loop {
            let ends = batch(&ids, &store, &places, first.take(), shared.clone()).await;
            let landed = ends.iter().all(|end| *end == End::Landed);
            let stopped = *shared.stopped.borrow();
            let wanted = !landed || whole;
            let Some(planner) = planner.as_mut().filter(|_| wanted && !stopped) else {
                all.extend(ends);
                break;
            };
            if round == REPLANS {
                all.extend(ends);
                break;
            }
            round += 1;
            // The failed tasks go back to the planner with their reports.
            let graph = store.read()?;
            let ended: Vec<graph::Task> = ids
                .iter()
                .filter_map(|id| graph.get(*id).cloned())
                .collect();
            match landed {
                true => {
                    eprintln!("Alles ist gelandet. Der Planer prüft das Ergebnis gegen das Ziel …")
                }
                false => eprintln!("Nicht alles ist gelandet. Der Planer liest die Berichte …"),
            }
            let again = ask(
                planner.replan(&ended, &printer("[Plan] ", &shared)),
                &shared,
            )
            .await?;
            match again {
                Ok(planned) if !planned.is_empty() => {
                    // What failed is replaced by the new tasks.
                    all.extend(ends.into_iter().filter(|end| *end == End::Landed));
                    whole = false;
                    ids =
                        enter_planned(&store, &planned, &Planner::goal(tasks), None, None, false)?;
                    println!("{}", show_plan(&store.read()?, &ids));
                }
                Ok(_) if landed => {
                    eprintln!("Der Planer sieht das Ziel erreicht.");
                    all.extend(ends);
                    break;
                }
                Ok(_) => {
                    eprintln!("Der Planer sieht keine Aufgabe, die weiterhilft.");
                    all.extend(ends);
                    break;
                }
                Err(e) => {
                    eprintln!("Der Planer hat keinen neuen Plan geliefert: {e}.");
                    all.extend(ends);
                    break;
                }
            }
        }
        Ok(Done::Many(all))
    };
    tokio::select! {
        done = run => done,
        _ = revive => unreachable!("it waits forever"),
        never = cancel => match never {},
    }
}

/// Waits for an answer of the planner, unless Agento is stopped first.
async fn ask<T>(answer: impl Future<Output = Result<T>>, shared: &Shared) -> Result<Result<T>> {
    tokio::select! {
        answer = answer => Ok(answer),
        () = shared.stopped() => Err("abgebrochen".into()),
    }
}

/// Asks the user whether the plan may run.
async fn confirm(shared: &Shared) -> bool {
    eprint!("Plan ausführen? [j/N] ");
    // In a thread of its own, which a process that ends does not wait for.
    let (answered, answer) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let _ = answered.send(line);
    });
    let line = tokio::select! {
        line = answer => line.unwrap_or_default(),
        () = shared.stopped() => String::new(),
    };
    matches!(&*line.trim().to_lowercase(), "j" | "ja" | "y" | "yes")
}

/// The tasks of a plan with what each is checked by and builds on.
pub fn show_plan(graph: &graph::Graph, ids: &[usize]) -> String {
    let mut lines = vec![match ids.len() {
        1 => "Plan mit einer Aufgabe:".to_string(),
        n => format!("Plan mit {n} Aufgaben:"),
    }];
    for task in ids.iter().filter_map(|id| graph.get(*id)) {
        lines.push(each_line(&format!("{:>3}  ", task.id), &task.description));
        let mut more = Vec::new();
        if !task.acceptance.is_empty() {
            more.push(format!("fertig, wenn: {}", task.acceptance));
        }
        if !task.files.is_empty() {
            more.push(format!("ändert: {}", task.files.join(", ")));
        }
        if !task.deps.is_empty() {
            let deps: Vec<String> = task.deps.iter().map(ToString::to_string).collect();
            more.push(format!("nach Aufgabe {}", deps.join(", ")));
        }
        lines.extend(more.iter().map(|line| format!("       {line}")));
    }
    lines.join("\n")
}

/// Enters the tasks of a plan into the graph and returns their ids. With
/// `fresh`, a list that is settled gives way to the plan, as in `enter`.
pub fn enter_planned(
    store: &Store,
    planned: &[Planned],
    goal: &str,
    home: Option<&Path>,
    own: Option<usize>,
    fresh: bool,
) -> Result<Vec<usize>> {
    store.change(|graph| {
        let held =
            |folder| Some(folder) != own && home.is_some_and(|h| Workspace::is_held(h, folder));
        if fresh {
            graph.revive(held);
        }
        if fresh && graph.is_settled() {
            graph.tasks.clear();
        }
        let mut ids: Vec<usize> = Vec::new();
        let several = planned.len() > 1;
        for planned in planned {
            let id = graph.add(&planned.description);
            let task = graph.get_mut(id).expect("just added");
            task.acceptance = planned.acceptance.clone();
            // The one task of a small goal is the goal.
            if several {
                task.goal = goal.to_string();
            }
            task.files = planned.files.clone();
            // Positions in the plan become the ids of its tasks.
            task.deps = planned
                .deps
                .iter()
                .filter_map(|dep| ids.get(dep - 1).copied())
                .collect();
            ids.push(id);
        }
        ids
    })
}

/// Enters the tasks into the graph and returns their ids. Without tasks,
/// as for `agento run`, these are all that wait. `home` holds the folders
/// of the agents, of which `own` is the one of this run.
fn enter(
    store: &Store,
    tasks: &[String],
    home: Option<&Path>,
    own: Option<usize>,
) -> Result<Vec<usize>> {
    store.change(|graph| {
        // A task whose Agento has ended without a word waits again.
        let held =
            |folder| Some(folder) != own && home.is_some_and(|h| Workspace::is_held(h, folder));
        graph.revive(held);
        if tasks.is_empty() {
            let waits = |task: &&graph::Task| task.status == Status::Ready;
            return graph
                .tasks
                .iter()
                .filter(waits)
                .map(|task| task.id)
                .collect();
        }
        // What is settled has been reported; a new run begins a new list.
        if graph.is_settled() {
            graph.tasks.clear();
        }
        tasks.iter().map(|task| graph.add(task)).collect()
    })
}

/// Marks a task as running in a folder and returns it.
fn begin(graph: &mut graph::Graph, id: usize, folder: Option<usize>) -> Option<graph::Task> {
    let task = graph.get_mut(id)?;
    (task.status, task.folder) = (Status::Running, folder);
    Some(task.clone())
}

/// Writes down how a task ended after so many attempts.
fn record(store: &Store, id: usize, end: &End, answer: Option<&str>, attempts: usize) {
    let (status, result) = match end {
        End::Landed => (Status::Done, answer.unwrap_or("").to_string()),
        other => (Status::Failed, state(other)),
    };
    let written = store.change(|graph| {
        if let Some(task) = graph.get_mut(id) {
            (task.status, task.result) = (status, result);
            task.attempts += attempts;
        }
    });
    if let Err(e) = written {
        eprintln!("Der Aufgabengraph ließ sich nicht schreiben: {e}");
    }
}

/// How a task ended, in words.
fn state(end: &End) -> String {
    match end {
        End::Landed => "gelandet".to_string(),
        End::Conflict(files) => format!("Konflikt in {}", files.join(", ")),
        End::Open(reason) => format!("offen: {reason}"),
        End::Failed(reason) => format!("gescheitert: {reason}"),
    }
}

/// Works on a task until it has landed, cannot go on or has used up its
/// attempts, and returns how often it was taken up. At the step limit and
/// after a conflict the same agent goes on: it knows what it did, and its
/// changes are still in its copy.
async fn attempts(
    agent: &mut Agent,
    task: &str,
    tag: &str,
    shared: &Shared,
) -> Result<(Ran, usize)> {
    let limit = shared.limits.attempts.max(1);
    let (mut text, mut stats, mut attempt) = (task.to_string(), Stats::default(), 1);
    loop {
        let mut ran = perform(agent, &text, tag, shared).await?;
        stats.add(&ran.stats);
        ran.stats = stats.clone();
        let again = carry_on(&ran).filter(|_| attempt < limit && !*shared.stopped.borrow());
        let Some((why, remark)) = again else {
            return Ok((ran, attempt));
        };
        attempt += 1;
        eprintln!("{tag}{why} Anlauf {attempt} von {limit} …");
        text = format!("({remark})\n\n{task}");
    }
}

/// Why a task that has ended can be taken up again, for the human, and
/// what its agent is told then.
fn carry_on(ran: &Ran) -> Option<(String, String)> {
    if let End::Conflict(files) = ran.end() {
        let why = format!("Konflikt in {}.", files.join(", "));
        return Some((why, scheduler::conflict_remark(&files)));
    }
    if let Some(Err(e)) = &ran.result {
        if let Some(Rejected(defects)) = e.downcast_ref::<Rejected>() {
            let remark = format!(
                "A reviewer has read your change and found these defects. Fix them, then call \
                `done` again. Your changes so far are kept.\n{defects}"
            );
            return Some(("Der Prüfer hat Mängel gefunden.".to_string(), remark));
        }
    }
    let out_of_steps = matches!(&ran.result, Some(Err(e)) if e.is::<OutOfSteps>());
    out_of_steps.then(|| {
        let remark = "You ran out of steps before the task was done. Your changes so far \
            are kept. Go on where you stopped.";
        ("Schrittlimit erreicht.".to_string(), remark.to_string())
    })
}

/// What keeps commands without a container apart from the computer.
fn describe_protection(fence: Option<Fence>) -> String {
    let network = match &fence {
        Some(fence) if fence.has_network() => "mit Netzwerk",
        _ => "ohne Netzwerk",
    };
    match fence {
        Some(_) => format!(
            "Befehle laufen ohne Container, mit bwrap abgeschirmt: Sie schreiben nur in den \
            Arbeitsordner des Agenten, {network}."
        ),
        None => "Befehle laufen ohne Container, mit deinen Rechten.".into(),
    }
}

/// The model and what an agent gets of it, with the reason if that is less
/// than the server reports.
pub fn describe(model: &Model, slots: usize) -> String {
    let context = match model.pool() {
        0 => model.context().to_string(),
        pool => format!("{} ({pool} geteilt durch {slots} Slots)", model.context()),
    };
    let slots = if slots == 1 {
        "1 Slot".into()
    } else {
        format!("{slots} Slots")
    };
    format!("Modell {}, Kontext {context}, {slots}", model.name())
}

/// How many of several tasks run at once, and why not more.
fn describe_agents(tasks: usize, workers: usize, in_copy: bool) -> String {
    if workers > 1 {
        format!("{tasks} Aufgaben, bis zu {workers} Agenten gleichzeitig, jeder in einer eigenen Kopie.")
    } else if !in_copy {
        format!("{tasks} Aufgaben nacheinander: Ohne Kopie arbeitet nur ein Agent.")
    } else {
        format!("{tasks} Aufgaben nacheinander: Es ist nur ein Agent gleichzeitig eingestellt.")
    }
}

/// Several agents could work at once, but the model server has one slot.
/// Its start command is the user's, so Agento only says what to change.
fn hint_slots(start: &[String], user: Option<&Path>) {
    let only = "Der Modellserver hat nur einen Slot, die Agenten warten aufeinander.";
    match user.filter(|_| !start.is_empty()) {
        Some(dir) => eprintln!(
            "{only} Für mehr setze im Startbefehl in {} `-np` auf 2 oder mehr und erhöhe \
            `-c` im selben Maß.",
            config::user_file(dir).display()
        ),
        None => eprintln!("{only} Für mehr starte ihn mit `-np 2` oder mehr."),
    }
}

/// Runs the task of an agent and prints its calls, each line after `tag`.
async fn perform(agent: &mut Agent, task: &str, tag: &str, shared: &Shared) -> Result<Ran> {
    agent
        .run(task, &printer(tag, shared), shared.stopped())
        .await
}

/// Prints the tool calls of an agent, each once its result is known.
fn printer<'a>(tag: &'a str, shared: &'a Shared) -> impl Fn(Event) + Send + Sync + 'a {
    let open = Mutex::new(HashMap::new());
    move |event| match event {
        Event::Waiting(Wait::Server) => shared.waiting.notify_one(),
        Event::Call { id, name, args } => {
            let call = view::Call {
                name,
                args,
                result: None,
            };
            open.lock().unwrap().insert(id, call);
        }
        Event::Result {
            id,
            output,
            elapsed,
        } => {
            if let Some(mut call) = open.lock().unwrap().remove(&id) {
                call.result = Some((output, elapsed));
                ui::screen::print(&tagged(tag, view::call(&call, 120, false)));
            }
        }
        _ => {}
    }
}

fn tagged(tag: &str, mut rows: Vec<Row>) -> Vec<Row> {
    if !tag.is_empty() {
        for row in &mut rows {
            row.insert(0, span(tag, Ink::Tan));
        }
    }
    rows
}

/// Puts `tag` in front of each line of a text, so that a summary or an
/// error over several lines stays with its agent among the others' lines.
fn each_line(tag: &str, text: &str) -> String {
    if text.is_empty() {
        return tag.to_string();
    }
    let lines: Vec<String> = text.lines().map(|line| format!("{tag}{line}")).collect();
    lines.join("\n")
}

fn print_stats(tag: &str, stats: &Stats) {
    eprintln!(
        "{tag}{} Schritte, Modell {:.1} s, Tools {:.1} s, {} Tokens gelesen, {} geschrieben",
        stats.steps,
        stats.model.as_secs_f32(),
        stats.tools.as_secs_f32(),
        stats.prompt_tokens,
        stats.completion_tokens
    );
}

fn print_files(tag: &str, files: &[FileChange]) {
    for file in files {
        eprintln!("{tag}   {}  +{}  −{}", file.name, file.added, file.removed);
    }
    if let Some(sum) = sum(files) {
        eprintln!("{tag}   {sum}");
    }
}

/// What Agento has counted itself, so that nobody has to take the word of
/// a model for it: files and lines, and what is left of them.
fn sum(files: &[FileChange]) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let added: usize = files.iter().map(|file| file.added).sum();
    let removed: usize = files.iter().map(|file| file.removed).sum();
    let lines = |count: usize| match count {
        1 => "1 Zeile".to_string(),
        n => format!("{n} Zeilen"),
    };
    let net = match added.cmp(&removed) {
        std::cmp::Ordering::Greater => format!("{} mehr", lines(added - removed)),
        std::cmp::Ordering::Less => format!("{} weniger", lines(removed - added)),
        std::cmp::Ordering::Equal => "gleich viele Zeilen".into(),
    };
    let count = match files.len() {
        1 => "1 Datei".to_string(),
        n => format!("{n} Dateien"),
    };
    Some(format!("{count}  +{added}  −{removed}, {net}"))
}

/// Prints the figures and changes of the one task and returns its answer.
fn conclude(ran: Ran, folder: Option<&Path>) -> Result<String> {
    let result = ran.result.unwrap_or_else(|| Err("abgebrochen".into()));
    print_stats("", &ran.stats);
    if let Some(folder) = folder {
        let outcome = match ran.settled {
            Some(settled) => settled.outcome?,
            // Cancelled before the copy began, which has changed nothing.
            None => Outcome::nothing(),
        };
        print_files("", &outcome.files);
        match outcome.place {
            // Changes in the project without success: an Agento that ended
            // while it wrote them.
            Place::Project => ui::saved::end(folder, result.is_ok() || !outcome.files.is_empty()),
            Place::Copy => eprintln!("Diese Änderungen sind nicht im Projekt. `agento` zeigt sie."),
            Place::Conflict(files) => {
                let files = files.join(", ");
                return Err(format!(
                    "Inzwischen hat sich auch das Projekt geändert: {files}. Es blieb, wie es \
                    ist. `agento` zeigt die Änderungen und führt sie zusammen."
                )
                .into());
            }
        }
    }
    result
}

/// How one of several tasks went.
struct Report {
    /// Its agent, or nothing if it never began.
    number: Option<usize>,
    end: End,
    files: Vec<FileChange>,
    stats: Stats,
    /// What the agent said about a task that is done.
    answer: Option<String>,
    /// How often the task was taken up.
    attempts: usize,
    /// Held until all tasks have ended, so that no later agent gets the
    /// same number.
    _folder: Option<Space>,
}

/// Where the agents of several tasks work, and how many at once.
struct Places<'a> {
    root: PathBuf,
    isolation: &'a Isolation,
    workers: usize,
    /// Where the folders of the agents are, if they work in copies.
    data: Option<PathBuf>,
    /// The container of the first agent, after which the others get theirs.
    sandbox: Option<Arc<Sandbox>>,
}

impl Report {
    fn failed(number: Option<usize>, reason: String) -> Self {
        Report {
            number,
            end: End::Failed(reason),
            files: Vec::new(),
            stats: Stats::default(),
            answer: None,
            attempts: 1,
            _folder: None,
        }
    }
}

/// Works on the tasks with these ids, each with an agent of its own: up
/// to `workers` at once, as the graph lets them start. The first agent gets
/// the folder `first` and the container that are there already. Prints how each
/// task ended and how well the agents used the model.
async fn batch(
    ids: &[usize],
    store: &Store,
    places: &Places<'_>,
    mut first: Option<Workspace>,
    shared: Arc<Shared>,
) -> Vec<End> {
    let (started, busy) = (Instant::now(), shared.model.slots().busy());
    let (data, sandbox) = (&places.data, &places.sandbox);
    let mut jobs = JoinSet::new();
    let mut begun = HashMap::new();
    let mut reports: HashMap<usize, Report> = HashMap::new();
    loop {
        // While Agento ends, nothing new begins.
        let free = match *shared.stopped.borrow() {
            true => 0,
            false => places.workers.saturating_sub(jobs.len()),
        };
        let next = store.change(|graph| take(graph, ids, free));
        let next = next.unwrap_or_else(|e| {
            eprintln!("Der Aufgabengraph ließ sich nicht lesen: {e}");
            Vec::new()
        });
        let tried = !next.is_empty();
        for (task, text) in next {
            let place = match first.take() {
                Some(first) => Ok((sandbox.clone(), Some(first))),
                None => place(&places.root, data.as_deref(), places.isolation, sandbox),
            };
            let (sandbox, space) = match place {
                Ok(place) => place,
                // Without a folder it has no number; the summary names the task.
                Err(e) => {
                    record(store, task.id, &End::Failed(e.clone()), None, 1);
                    reports.insert(task.id, Report::failed(None, e));
                    continue;
                }
            };
            // The number of its folder, which stays the same.
            let folder = space.as_ref().and_then(Workspace::number);
            let number = folder.unwrap_or(task.id);
            let _ = store.change(|graph| begin(graph, task.id, folder));
            let (root, shared) = (places.root.clone(), shared.clone());
            let job = jobs.spawn(async move {
                let report = job(number, &text, root, sandbox, space, &shared).await;
                (task.id, report)
            });
            begun.insert(job.id(), (task.id, number));
        }
        let (id, report) = match jobs.join_next().await {
            Some(Ok(ended)) => ended,
            // A job that panicked had begun; it keeps its number.
            Some(Err(e)) => match begun.get(&e.id()) {
                Some(&(id, number)) => (id, Report::failed(Some(number), e.to_string())),
                None => continue,
            },
            // Nothing runs: more can only start if a place was the problem.
            None if tried => continue,
            None => break,
        };
        record(
            store,
            id,
            &report.end,
            report.answer.as_deref(),
            report.attempts,
        );
        reports.insert(id, report);
    }
    // What never began says in the graph why, or still waits there.
    let graph = store.read().unwrap_or_default();
    let reports: Vec<(String, Report)> = ids
        .iter()
        .map(|id| {
            let task = graph.get(*id);
            let text = task.map_or_else(String::new, |task| task.description.clone());
            let report = reports.remove(id).unwrap_or_else(|| {
                let failed = task.filter(|task| task.status == Status::Failed);
                let why = failed.map_or("nicht begonnen".into(), |task| task.result.clone());
                Report::failed(None, why)
            });
            (text, report)
        })
        .collect();
    for (task, report) in &reports {
        let state = state(&report.end);
        let tag = report
            .number
            .map_or_else(String::new, |n| format!("[{n}] "));
        match report.number {
            Some(_) => eprintln!("{}", each_line(&tag, &state)),
            None => eprintln!("{state}: {task}"),
        }
        print_files(&tag, &report.files);
    }
    let kept = |report: &Report| matches!(report.end, End::Conflict(_) | End::Open(_));
    let reports: Vec<Report> = reports.into_iter().map(|(_, report)| report).collect();
    if reports.iter().any(kept) {
        eprintln!("Offene Änderungen und Konflikte sind nicht im Projekt. `agento` zeigt sie.");
    }
    utilisation(&shared, started.elapsed(), busy, &reports);
    reports.into_iter().map(|report| report.end).collect()
}

/// Takes up to `free` of the tasks with these ids that can start now, marks
/// them as running, and returns each with what its worker is told.
pub fn take(graph: &mut graph::Graph, ids: &[usize], free: usize) -> Vec<(graph::Task, String)> {
    graph.fail_blocked();
    let own = |id: &usize| ids.contains(id);
    let next: Vec<usize> = graph
        .startable()
        .into_iter()
        .filter(own)
        .take(free)
        .collect();
    let mut taken = Vec::new();
    for id in next {
        let Some(task) = begin(graph, id, None) else {
            continue;
        };
        let built_on: Vec<&graph::Task> =
            task.deps.iter().filter_map(|id| graph.get(*id)).collect();
        let text = planner::brief(&task, &built_on);
        taken.push((task, text));
    }
    taken
}

/// The folder and the container for one more agent. Without folders, the
/// agents work in the project itself, one after the other.
fn place(
    root: &Path,
    data: Option<&Path>,
    isolation: &Isolation,
    sandbox: &Option<Arc<Sandbox>>,
) -> std::result::Result<(Option<Arc<Sandbox>>, Option<Workspace>), String> {
    let Some(data) = data else {
        return Ok((sandbox.clone(), None));
    };
    let space = Workspace::open(root, data, true)?;
    let sandbox = match sandbox {
        Some(_) => Sandbox::find(root, &space.copy(), isolation).map_err(|e| e.to_string())?,
        None => None,
    };
    Ok((sandbox.map(Arc::new), Some(space)))
}

/// One of several tasks, from its start to the lines about how it went.
/// Its container lives as long as the task.
async fn job(
    number: usize,
    task: &str,
    root: PathBuf,
    sandbox: Option<Arc<Sandbox>>,
    space: Option<Workspace>,
    shared: &Shared,
) -> Report {
    let tag = format!("[{number}] ");
    let (mut agent, folder) = shared.agent(root, sandbox.clone(), space, task);
    let ran = attempts(&mut agent, task, &tag, shared).await;
    if let Some(sandbox) = sandbox {
        sandbox.close().await;
    }
    let (ran, attempts) = match ran {
        Ok(ran) => ran,
        Err(e) => {
            eprintln!("{}", each_line(&tag, &format!("Fehler: {e}")));
            let failed = Report::failed(Some(number), e.to_string());
            return Report {
                _folder: agent.space,
                ..failed
            };
        }
    };
    let end = ran.end();
    print_stats(&tag, &ran.stats);
    match &ran.result {
        Some(Ok(answer)) => println!("{}", each_line(&tag, answer)),
        Some(Err(e)) => eprintln!("{}", each_line(&tag, &format!("Fehler: {e}"))),
        None => {}
    }
    let answer = ran.result.as_ref().and_then(|result| result.as_ref().ok());
    let answer = answer.cloned();
    let outcome = match ran.settled {
        Some(settled) => settled.outcome.ok(),
        // Cancelled before the copy began, which has changed nothing.
        None => Some(Outcome::nothing()),
    };
    let files = outcome.map_or_else(Vec::new, |outcome| {
        if let (Some(folder), Place::Project) = (&folder, &outcome.place) {
            ui::saved::end(folder, end == End::Landed || !outcome.files.is_empty());
        }
        outcome.files
    });
    Report {
        number: Some(number),
        end,
        files,
        stats: ran.stats,
        answer,
        attempts,
        _folder: agent.space,
    }
}

/// Prints how well the agents used the slots of the model: while at least
/// as many were running or ready as there are slots, and over the whole
/// run. Then what they waited for, added up.
fn utilisation(shared: &Shared, elapsed: Duration, busy: Duration, reports: &[Report]) {
    let slots = shared.model.slots();
    let busy = slots.busy().saturating_sub(busy);
    let count = slots.in_use().1.max(1) as f64;
    let share = |busy: Duration, time: Duration| {
        if time.is_zero() {
            "–".to_string()
        } else {
            let share = busy.as_secs_f64() / (count * time.as_secs_f64());
            format!("{:.0} %", 100.0 * share)
        }
    };
    let (full, used) = shared
        .demand
        .as_ref()
        .map_or_else(Default::default, |d| d.full());
    let tokens: u64 = reports.iter().map(|r| r.stats.completion_tokens).sum();
    let speed = tokens as f64 / elapsed.as_secs_f64().max(0.001);
    eprintln!(
        "Auslastung der Slots: {} bei voller Last, {} insgesamt, {speed:.1} Tokens/s",
        share(used, full),
        share(busy, elapsed)
    );
    let sum = |wait: fn(&Stats) -> Duration| {
        let waited: Duration = reports.iter().map(|r| wait(&r.stats)).sum();
        waited.as_secs_f32()
    };
    eprintln!(
        "Gewartet: {:.1} s auf Slots, {:.1} s auf Befehle, {:.1} s auf die Übernahme",
        sum(|s| s.slot_wait),
        sum(|s| s.queue),
        sum(|s| s.lock)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Endpoint, Exec};
    use crate::model::fake;
    use crate::worker::tests::text_call;
    use crate::workspace;
    use serde_json::{json, Value};

    /// Step 1 writes a file named after the task, step 2 is done.
    fn own_file(task: &str, step: usize) -> Value {
        match step {
            1 => text_call(
                "write",
                json!({ "path": format!("{task}.txt"), "content": task }),
            ),
            _ => text_call("done", json!({ "summary": format!("{task} fertig") })),
        }
    }

    /// Step 1 writes the task into `a.txt`, step 2 is done.
    fn same_line(task: &str, step: usize) -> Value {
        match step {
            1 => text_call("write", json!({ "path": "a.txt", "content": task })),
            _ => text_call("done", json!({ "summary": "geändert" })),
        }
    }

    /// `agento task` in a project with `a.txt` and a data folder of its
    /// own, against the model server at `url`. Returns the project too.
    fn setup(name: &str, url: String, workers: Option<usize>) -> (Setup, PathBuf) {
        let root = tools::temp_project(name);
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        setup_with(&project, url, workers)
    }

    /// A further run in a project that `setup` has made.
    fn setup_in(project: &Path, url: String) -> (Setup, PathBuf) {
        setup_with(project, url, None)
    }

    fn setup_with(project: &Path, url: String, workers: Option<usize>) -> (Setup, PathBuf) {
        let (root, project) = (
            project.parent().unwrap().to_path_buf(),
            project.to_path_buf(),
        );
        let mut endpoint = Endpoint::new(url);
        endpoint.tools = ToolMode::Text;
        let user = Exec {
            workers,
            heavy: None,
        };
        let setup = Setup {
            space: Workspace::open(&project, &root.join("data"), true),
            root: project.clone(),
            config: project.join("agento.toml"),
            user: None,
            endpoint,
            // Most scenarios are about something else than the reviewer.
            limits: Limits {
                review: false,
                ..Limits::default()
            },
            isolation: Isolation::default(),
            exec: user.join(Exec::default()),
            sandbox: None,
        };
        (setup, project)
    }

    async fn run(tasks: &[&str], setup: Setup) -> Done {
        let tasks: Vec<String> = tasks.iter().map(ToString::to_string).collect();
        let never = std::future::pending();
        work(&tasks, None, setup, never).await.unwrap()
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    fn all_landed(done: &Done) -> bool {
        matches!(done, Done::Many(ends) if ends.iter().all(|end| *end == End::Landed))
    }

    #[test]
    fn the_changes_are_summed_up_as_counted() {
        let file = |name: &str, added, removed| FileChange {
            name: name.into(),
            added,
            removed,
        };
        assert_eq!(sum(&[]), None);
        let files = [file("a", 20, 5), file("b", 2, 5)];
        assert_eq!(sum(&files).unwrap(), "2 Dateien  +22  −10, 12 Zeilen mehr");
        assert_eq!(
            sum(&[file("c", 1, 0)]).unwrap(),
            "1 Datei  +1  −0, 1 Zeile mehr"
        );
        assert_eq!(
            sum(&files[1..]).unwrap(),
            "1 Datei  +2  −5, 3 Zeilen weniger"
        );
    }

    #[test]
    fn every_line_of_a_summary_carries_the_agent_number() {
        let summary = "Erledigt:\n- a.txt angelegt\r\n- Test ergänzt\n";
        assert_eq!(
            each_line("[1] ", summary),
            "[1] Erledigt:\n[1] - a.txt angelegt\n[1] - Test ergänzt"
        );
        assert_eq!(each_line("[2] ", ""), "[2] ");
        assert_eq!(each_line("", "eins\nzwei"), "eins\nzwei");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn several_tasks_land_and_share_the_slots() {
        let (url, load) = fake::agents(2, 2, own_file).await;
        let (setup, project) = setup("task-several", url, None);
        let tasks = ["eins", "zwei", "drei", "vier"];
        let done = run(&tasks, setup).await;
        assert!(all_landed(&done), "{done:?}");
        for task in tasks {
            assert_eq!(
                read(project.join(format!("{task}.txt"))),
                format!("{task}\n")
            );
        }
        assert_eq!(load.lock().unwrap().most, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_later_of_two_changes_to_the_same_line_stops() {
        let (url, _) = fake::agents(2, 2, same_line).await;
        let (setup, project) = setup("task-rivals", url, None);
        let tasks = ["eins", "zwei"];
        let done = run(&tasks, setup).await;
        let Done::Many(ends) = &done else {
            panic!("{done:?}")
        };
        let first = ends.iter().position(|end| *end == End::Landed);
        let first = first.unwrap_or_else(|| panic!("{ends:?}"));
        assert_eq!(ends[1 - first], End::Conflict(vec!["a.txt".into()]));
        assert_eq!(read(project.join("a.txt")), format!("{}\n", tasks[first]));
        assert!(show(done).is_err());
        // Its folder keeps the conflict for the next start.
        let data = project.parent().unwrap().join("data");
        let folders = std::fs::read_dir(data.join(workspace::name_of(&project))).unwrap();
        let kept = folders.flatten().map(|entry| entry.path()).any(|folder| {
            let marked = read(folder.join("copy").join("a.txt")).contains("<<<<<<< project");
            marked && Workspace::is_unfinished(&folder)
        });
        assert!(kept);
    }

    #[tokio::test]
    async fn one_task_works_as_before() {
        let (url, _) = fake::agents(1, 0, own_file).await;
        let (setup, project) = setup("task-one", url, None);
        let done = run(&["eins"], setup).await;
        assert!(
            matches!(&done, Done::One(answer) if answer == "eins fertig"),
            "{done:?}"
        );
        assert_eq!(read(project.join("eins.txt")), "eins\n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_worker_runs_the_tasks_one_after_another() {
        let (url, load) = fake::agents(2, 0, own_file).await;
        let (setup, project) = setup("task-serial", url, Some(1));
        let done = run(&["eins", "zwei", "drei"], setup).await;
        assert!(all_landed(&done), "{done:?}");
        assert_eq!(read(project.join("drei.txt")), "drei\n");
        assert_eq!(load.lock().unwrap().most, 1);
        let data = project.parent().unwrap().join("data");
        let home = std::fs::read_dir(data.join(workspace::name_of(&project))).unwrap();
        let folders = home.flatten().filter(|entry| entry.path().is_dir());
        assert_eq!(folders.count(), 3, "a folder for each agent");
    }

    /// The graph of the project that `setup` has made.
    fn graph_of(project: &Path) -> graph::Graph {
        let data = project.parent().unwrap().join("data");
        let home = data.join(workspace::name_of(project));
        Store::new(Some(&home)).read().unwrap()
    }

    /// Writes its file, looks around, and is done in its third step.
    fn slow(task: &str, step: usize) -> Value {
        match step {
            1 => own_file(task, 1),
            2 => text_call("search", json!({ "pattern": task })),
            _ => own_file(task, 2),
        }
    }

    #[tokio::test]
    async fn a_task_that_runs_out_of_steps_is_taken_up_again() {
        let (url, _) = fake::agents(1, 0, slow).await;
        let (mut setup, project) = setup("task-again", url, None);
        setup.limits.steps = 2;
        let done = run(&["eins"], setup).await;
        assert!(
            matches!(&done, Done::One(answer) if answer == "eins fertig"),
            "{done:?}"
        );
        assert_eq!(read(project.join("eins.txt")), "eins\n");
        let graph = graph_of(&project);
        let task = graph.get(1).unwrap();
        assert_eq!((task.status, task.attempts), (Status::Done, 2));
        assert_eq!(task.result, "eins fertig");
    }

    #[tokio::test]
    async fn a_task_out_of_steps_and_attempts_stays_open() {
        let search =
            |_: &str, step: usize| text_call("search", json!({ "pattern": step.to_string() }));
        let (url, _) = fake::agents(1, 0, search).await;
        let (mut setup, project) = setup("task-out", url, None);
        (setup.limits.steps, setup.limits.attempts) = (2, 2);
        let tasks = ["eins".to_string()];
        let never = std::future::pending();
        let error = work(&tasks, None, setup, never).await.unwrap_err();
        assert_eq!(error.to_string(), "Schrittlimit von 2 erreicht");
        let graph = graph_of(&project);
        let task = graph.get(1).unwrap();
        assert_eq!((task.status, task.attempts), (Status::Failed, 2));
        assert!(
            listing(&graph).contains("gescheitert  eins · 2 Anläufe"),
            "{}",
            listing(&graph)
        );
    }

    /// Writes the task into `a.txt` and is done; taken up again after the
    /// conflict, it writes a line for both and is done.
    fn both_lines(task: &str, step: usize) -> Value {
        match step {
            1 => same_line(task, 1),
            3 => text_call("write", json!({ "path": "a.txt", "content": "beide" })),
            _ => same_line(task, 2),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_later_of_two_agents_puts_both_changes_together() {
        let (url, _) = fake::agents(2, 2, both_lines).await;
        let (setup, project) = setup("task-merged", url, None);
        let done = run(&["eins", "zwei"], setup).await;
        assert!(all_landed(&done), "{done:?}");
        assert_eq!(read(project.join("a.txt")), "beide\n");
        let graph = graph_of(&project);
        let attempts: Vec<usize> = graph.tasks.iter().map(|task| task.attempts).collect();
        assert!(attempts == [1, 2] || attempts == [2, 1], "{attempts:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn waiting_tasks_run_without_being_named() {
        let (url, _) = fake::agents(2, 0, own_file).await;
        let (setup, project) = setup("task-waiting", url, None);
        let home = setup.space.as_ref().unwrap().home().to_path_buf();
        let store = Store::new(Some(&home));
        store
            .change(|graph| (graph.add("eins"), graph.add("zwei"), graph.add("drei")))
            .unwrap();
        // The third builds on a task that has failed.
        store
            .change(|graph| {
                let failed = graph.add("vier");
                graph.get_mut(failed).unwrap().status = Status::Failed;
                graph.get_mut(3).unwrap().deps = vec![failed];
            })
            .unwrap();
        let done = run(&[], setup).await;
        let Done::Many(ends) = &done else {
            panic!("{done:?}")
        };
        assert_eq!(ends[..2], [End::Landed, End::Landed]);
        assert!(
            matches!(&ends[2], End::Failed(why) if why.contains("Aufgabe 4")),
            "{ends:?}"
        );
        assert_eq!(read(project.join("zwei.txt")), "zwei\n");
        assert!(!project.join("drei.txt").exists());
        let list = listing(&graph_of(&project));
        assert!(list.contains("  1  fertig       eins"), "{list}");
        assert!(list.contains("  3  gescheitert  drei · nach 4"), "{list}");
    }

    /// A planner and its workers. The planner answers `plans` in turn;
    /// a worker writes the first word of its task into a file with that
    /// name, with all it was told, except for `gross`, which gives up.
    fn team(plans: &[&'static str]) -> impl Fn(&str, usize) -> Value + Send + Sync {
        let plans = plans.to_vec();
        move |task: &str, step: usize| {
            if task.starts_with("Plan th") {
                let plan = plans.get(step - 1).unwrap_or(&"[]");
                return text_call("done", json!({ "result": "done", "summary": plan }));
            }
            let name = task.split_whitespace().next().unwrap_or("leer");
            match (name, step) {
                ("gross", _) => {
                    text_call("done", json!({ "result": "failed", "summary": "zu gross" }))
                }
                (_, 1) => text_call(
                    "write",
                    json!({ "path": format!("{name}.txt"), "content": task }),
                ),
                _ => text_call("done", json!({ "summary": format!("{name} fertig") })),
            }
        }
    }

    async fn planned(tasks: &[&str], approval: Approval, setup: Setup) -> Done {
        let tasks: Vec<String> = tasks.iter().map(ToString::to_string).collect();
        let never = std::future::pending();
        work(&tasks, Some(approval), setup, never).await.unwrap()
    }

    const TWO: &str = r#"[{"description": "eins bauen", "acceptance": "eins.txt steht",
        "files": ["eins.txt"], "deps": []},
        {"description": "zwei bauen", "files": ["zwei.txt"], "deps": [1]}]"#;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_goal_becomes_tasks_that_build_on_each_other() {
        let (url, load) = fake::agents(2, 0, team(&[TWO])).await;
        let (setup, project) = setup("plan-two", url, None);
        let done = planned(&["Baue beides"], Approval::Given, setup).await;
        assert!(all_landed(&done), "{done:?}");
        let graph = graph_of(&project);
        assert_eq!(graph.tasks.len(), 2);
        assert_eq!(graph.get(2).unwrap().deps, [1]);
        assert_eq!(graph.get(1).unwrap().acceptance, "eins.txt steht");
        // The second waited for the first and was told what it reported.
        assert_eq!(load.lock().unwrap().most, 1);
        let told = read(project.join("zwei.txt"));
        assert!(told.contains("- eins bauen: eins fertig"), "{told}");
        assert!(read(project.join("eins.txt")).contains("Done when: eins.txt steht"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_plan_of_several_tasks_waits_for_its_approval() {
        let (url, _) = fake::agents(2, 0, team(&[TWO])).await;
        let (setup, project) = setup("plan-later", url.clone(), None);
        let done = planned(&["Baue beides"], Approval::Later, setup).await;
        assert!(matches!(done, Done::Planned));
        assert!(!project.join("eins.txt").exists());
        let plan = show_plan(&graph_of(&project), &[1, 2]);
        assert!(
            plan.starts_with(
                "Plan mit 2 Aufgaben:\n  1  eins bauen\n       fertig, wenn: eins.txt steht"
            ),
            "{plan}"
        );
        assert!(
            plan.ends_with("  2  zwei bauen\n       ändert: zwei.txt\n       nach Aufgabe 1"),
            "{plan}"
        );

        // `agento run` carries it out.
        let (again, _) = setup_in(&project, url);
        let done = run(&[], again).await;
        assert!(all_landed(&done), "{done:?}");
        assert!(project.join("zwei.txt").exists());
    }

    #[tokio::test]
    async fn a_small_goal_starts_without_approval() {
        let one = r#"[{"description": "klein bauen"}]"#;
        let (url, _) = fake::agents(1, 0, team(&[one])).await;
        let (setup, project) = setup("plan-one", url, None);
        let done = planned(&["Baue es"], Approval::Later, setup).await;
        assert!(all_landed(&done), "{done:?}");
        assert_eq!(read(project.join("klein.txt")), "klein bauen\n");
    }

    #[tokio::test]
    async fn without_a_plan_the_tasks_run_as_given() {
        let (url, _) = fake::agents(1, 0, team(&["Das geht so nicht."])).await;
        let (setup, project) = setup("plan-none", url, None);
        let done = planned(&["direkt"], Approval::Later, setup).await;
        assert!(
            matches!(&done, Done::One(answer) if answer == "direkt fertig"),
            "{done:?}"
        );
        assert!(project.join("direkt.txt").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_task_goes_back_to_the_planner() {
        let big = r#"[{"description": "gross bauen"}]"#;
        let small = r#"[{"description": "teil bauen"}, {"description": "rest bauen"}]"#;
        let (url, _) = fake::agents(2, 0, team(&[big, small])).await;
        let (setup, project) = setup("plan-again", url, None);
        let done = planned(&["Baue es"], Approval::Later, setup).await;
        assert!(all_landed(&done), "{done:?}");
        assert!(project.join("teil.txt").exists() && project.join("rest.txt").exists());
        let graph = graph_of(&project);
        let status: Vec<Status> = graph.tasks.iter().map(|task| task.status).collect();
        assert_eq!(status, [Status::Failed, Status::Done, Status::Done]);
        assert!(graph.get(1).unwrap().result.contains("zu gross"));
    }

    #[tokio::test]
    async fn a_planner_plans_anew_only_once() {
        let big = r#"[{"description": "gross bauen"}]"#;
        let (url, _) = fake::agents(1, 0, team(&[big, big, big])).await;
        let (setup, project) = setup("plan-once", url, None);
        let done = planned(&["Baue es"], Approval::Given, setup).await;
        let Done::Many(ends) = &done else {
            panic!("{done:?}")
        };
        assert!(matches!(&ends[..], [End::Failed(_)]), "{ends:?}");
        assert_eq!(graph_of(&project).tasks.len(), 2);
    }

    /// A worker that writes what it is told into `a.txt`, and a reviewer
    /// that finds a defect in the first `rejections` changes it sees.
    fn reviewed(rejections: usize) -> impl Fn(&str, usize) -> Value + Send + Sync {
        let seen = std::sync::atomic::AtomicUsize::new(0);
        move |task: &str, step: usize| {
            if task.starts_with("Review this change.") {
                // It knows the task and the change, not the report.
                assert!(
                    task.contains("The task:\nbauen") && task.contains("+++ b/a.txt"),
                    "{task}"
                );
                assert!(!task.contains("bauen fertig"), "{task}");
                let seen = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let result = if seen < rejections { "failed" } else { "done" };
                return text_call(
                    "done",
                    json!({ "result": result, "summary": "a.txt: x fehlt" }),
                );
            }
            // Counted over the whole conversation: steps 1 and 2 are the
            // first attempt, the next two the second, and so on.
            match step % 2 {
                1 => text_call(
                    "write",
                    json!({ "path": "a.txt", "content": format!("Stand {step}") }),
                ),
                _ => text_call("done", json!({ "summary": "bauen fertig" })),
            }
        }
    }

    #[tokio::test]
    async fn a_change_with_defects_goes_back_to_its_worker() {
        let (url, _) = fake::agents(1, 0, reviewed(1)).await;
        let (mut setup, project) = setup("review-again", url, None);
        setup.limits.review = true;
        let done = run(&["bauen"], setup).await;
        assert!(
            matches!(&done, Done::One(answer) if answer == "bauen fertig"),
            "{done:?}"
        );
        // What landed is the change of the second attempt.
        assert_eq!(read(project.join("a.txt")), "Stand 3\n");
        let graph = graph_of(&project);
        assert_eq!(graph.get(1).unwrap().attempts, 2);
    }

    #[tokio::test]
    async fn a_change_the_reviewer_never_accepts_does_not_land() {
        let (url, _) = fake::agents(1, 0, reviewed(9)).await;
        let (mut setup, project) = setup("review-never", url, None);
        (setup.limits.review, setup.limits.attempts) = (true, 2);
        let tasks = ["bauen".to_string()];
        let never = std::future::pending();
        let error = work(&tasks, None, setup, never).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Der Prüfer hat Mängel gefunden: a.txt: x fehlt"
        );
        assert_eq!(read(project.join("a.txt")), "a\n");
        let graph = graph_of(&project);
        let task = graph.get(1).unwrap();
        assert_eq!((task.status, task.attempts), (Status::Failed, 2));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_plan_that_has_landed_is_checked_against_the_goal() {
        let two = r#"[{"description": "eins bauen"}, {"description": "zwei bauen"}]"#;
        let missing = r#"[{"description": "drei bauen"}]"#;
        let (url, _) = fake::agents(2, 0, team(&[two, missing])).await;
        let (setup, project) = setup("plan-whole", url, None);
        let done = planned(&["Baue alles"], Approval::Given, setup).await;
        let Done::Many(ends) = &done else {
            panic!("{done:?}")
        };
        assert_eq!(ends[..], [End::Landed, End::Landed, End::Landed]);
        assert!(project.join("drei.txt").exists());
        // A worker of a plan knows the goal its task is a part of.
        assert!(read(project.join("eins.txt")).ends_with("do only your task.\nBaue alles\n"));
        assert!(!read(project.join("drei.txt")).contains("Baue alles"));
    }

    #[test]
    fn a_new_run_begins_a_new_list_once_the_old_is_settled() {
        let store = Store::new(None);
        let tasks =
            |names: &[&str]| -> Vec<String> { names.iter().map(ToString::to_string).collect() };
        assert_eq!(
            enter(&store, &tasks(&["a", "b"]), None, None).unwrap(),
            [1, 2]
        );
        // Something still waits: the new tasks join the list.
        assert_eq!(enter(&store, &tasks(&["c"]), None, None).unwrap(), [3]);
        assert_eq!(enter(&store, &[], None, None).unwrap(), [1, 2, 3]);
        for id in 1..=3 {
            record(&store, id, &End::Landed, Some("ok"), 1);
        }
        assert!(enter(&store, &[], None, None).unwrap().is_empty());
        assert_eq!(enter(&store, &tasks(&["d"]), None, None).unwrap(), [1]);
        assert_eq!(store.read().unwrap().tasks.len(), 1);
    }

    /// `zwei` gives up, every other task writes its file.
    fn one_gives_up(task: &str, step: usize) -> Value {
        match task {
            "zwei" => text_call(
                "done",
                json!({ "result": "failed", "summary": "geht nicht" }),
            ),
            _ => own_file(task, step),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_task_that_gives_up_has_not_landed() {
        let (url, _) = fake::agents(2, 0, one_gives_up).await;
        let (setup, project) = setup("task-gives-up", url, None);
        let done = run(&["eins", "zwei"], setup).await;
        let Done::Many(ends) = &done else {
            panic!("{done:?}")
        };
        assert_eq!(ends[0], End::Landed);
        assert_eq!(ends[1], End::Failed("geht nicht".into()));
        assert_eq!(read(project.join("eins.txt")), "eins\n");
        assert!(show(done).is_err());
    }

    #[test]
    fn several_tasks_are_told_how_many_run_at_once() {
        assert!(describe_agents(3, 4, true).contains("bis zu 4 Agenten"));
        assert!(describe_agents(2, 1, false).contains("Ohne Kopie"));
        assert!(describe_agents(2, 1, true).contains("eingestellt"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn without_a_copy_the_tasks_take_turns_in_the_project() {
        let (url, load) = fake::agents(2, 0, own_file).await;
        let (mut setup, project) = setup("task-direct", url, None);
        setup.space = Err("Es ist zu groß zum Kopieren.".into());
        let done = run(&["eins", "zwei"], setup).await;
        assert!(all_landed(&done), "{done:?}");
        assert_eq!(read(project.join("zwei.txt")), "zwei\n");
        assert_eq!(load.lock().unwrap().most, 1);
    }
}
