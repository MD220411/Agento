//! `agento task`: tasks without the interface, one or several at once,
//! each with an agent of its own.

use crate::config::{self, Isolation, Limits, Result, ToolMode};
use crate::graph::{self, Status, Store};
use crate::model::Model;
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

pub async fn run(tasks: &[String], options: Options) -> Result<()> {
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
    let result = work(tasks, setup, stop).await;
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
        let agent = Agent {
            session,
            tools,
            space: space.map(|space| Arc::new(tokio::sync::Mutex::new(space))),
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
async fn work(tasks: &[String], setup: Setup, stop: impl Future<Output = ()>) -> Result<Done> {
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
    let store = Store::new(space.as_ref().map(Workspace::home));
    let own = space.as_ref().and_then(Workspace::number);
    let ids = enter(&store, tasks, space.as_ref().map(Workspace::home), own)?;
    if ids.is_empty() {
        eprintln!("Im Aufgabengraphen wartet keine Aufgabe.");
        return Ok(Done::Many(Vec::new()));
    }
    let several = ids.len() > 1;
    if several {
        eprintln!("{}", describe_agents(ids.len(), workers, direct.is_none()));
    }
    if several && workers > 1 && slots == 1 {
        hint_slots(&endpoint.start, user.as_deref());
    }
    let (stopping, stopped) = watch::channel(false);
    let shared = Arc::new(Shared {
        demand: several.then(|| Arc::new(Demand::new(model.clone()))),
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
        if several {
            let first = (sandbox, space);
            let places = Places {
                root,
                isolation: &isolation,
                workers,
            };
            let ends = batch(&ids, &store, places, first, shared.clone()).await;
            return Ok(Done::Many(ends));
        }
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
        record(
            &store,
            ids[0],
            &ran.0.end(),
            answer.map(String::as_str),
            ran.1,
        );
        conclude(ran.0, folder.as_deref()).map(Done::One)
    };
    tokio::select! {
        done = run => done,
        _ = revive => unreachable!("it waits forever"),
        never = cancel => match never {},
    }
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
    // Calls are printed once their result is known.
    let open = Mutex::new(HashMap::new());
    let emit = |event| match event {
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
    };
    agent.run(task, &emit, shared.stopped()).await
}

/// Puts the number of an agent in front of each row, if there is one.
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
/// the folder and the container that are there already. Prints how each
/// task ended and how well the agents used the model.
async fn batch(
    ids: &[usize],
    store: &Store,
    places: Places<'_>,
    first: (Option<Arc<Sandbox>>, Option<Workspace>),
    shared: Arc<Shared>,
) -> Vec<End> {
    let (started, busy) = (Instant::now(), shared.model.slots().busy());
    let data = first.1.as_ref().map(|space| space.data().to_path_buf());
    let sandbox = first.0.clone();
    let mut first = Some(first);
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
        for task in next {
            let place = match first.take() {
                Some(first) => Ok(first),
                None => place(&places.root, data.as_deref(), places.isolation, &sandbox),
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
                let report = job(number, &task.description, root, sandbox, space, &shared).await;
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

/// Takes up to `free` of the tasks with these ids that can start now, and
/// marks them as running.
fn take(graph: &mut graph::Graph, ids: &[usize], free: usize) -> Vec<graph::Task> {
    graph.fail_blocked();
    let own = |id: &usize| ids.contains(id);
    let next: Vec<usize> = graph
        .startable()
        .into_iter()
        .filter(own)
        .take(free)
        .collect();
    let begin = |id: &usize| begin(graph, *id, None);
    next.iter().filter_map(begin).collect()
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
            limits: Limits::default(),
            isolation: Isolation::default(),
            exec: user.join(Exec::default()),
            sandbox: None,
        };
        (setup, project)
    }

    async fn run(tasks: &[&str], setup: Setup) -> Done {
        let tasks: Vec<String> = tasks.iter().map(ToString::to_string).collect();
        let never = std::future::pending();
        work(&tasks, setup, never).await.unwrap()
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
        let error = work(&tasks, setup, never).await.unwrap_err();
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
