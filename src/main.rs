mod config;
mod model;
mod sandbox;
mod scheduler;
mod server;
mod tools;
mod tree;
mod ui;
mod update;
mod worker;
mod workspace;

use clap::{Parser, Subcommand};
use config::{Config, Endpoint, Isolation, Limits, Result, Runtime, ToolMode};
use model::Model;
use sandbox::Sandbox;
use scheduler::{Agent, Demand, End, Ran, Space};
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinSet;
use tools::Tools;
use ui::screen::{span, Ink, Row};
use ui::{view, Setup};
use worker::{Event, Session, Stats, Wait};
use workspace::{FileChange, Outcome, Place, Workspace};

/// KI-Agenten, die mit lokalen Modellen Software entwickeln.
///
/// Ohne Unterbefehl öffnet sich die Oberfläche im Terminal.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand)]
enum Cmd {
    /// Aufgaben ohne Oberfläche bearbeiten, zum Beispiel in Skripten; mehrere
    /// gleichzeitig, jede mit eigenem Agenten
    Task {
        /// Was der Agent tun soll, je Aufgabe ein Text
        #[arg(required = true)]
        tasks: Vec<String>,
    },
    /// Auf die neueste Version von GitHub aktualisieren
    Update {
        /// Nur nachsehen, ob es eine neuere Version gibt
        #[arg(long)]
        check: bool,
    },
}

#[derive(clap::Args)]
struct Options {
    /// Projektverzeichnis
    #[arg(long, global = true, default_value = ".")]
    dir: PathBuf,
    /// Konfigurationsdatei [Standard: agento.toml im Projektverzeichnis]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Modellserver [Standard: aus der Konfiguration, sonst llama.cpp auf diesem Rechner]
    #[arg(long, global = true)]
    url: Option<String>,
    /// Modellname [Standard: das erste Modell, das der Server meldet]
    #[arg(long, global = true)]
    model: Option<String>,
    /// Kontextfenster je Slot in Tokens [Standard: Angabe des Servers]
    #[arg(long, global = true)]
    context: Option<usize>,
    /// Wie Tool-Aufrufe übertragen werden
    #[arg(long, global = true, value_enum)]
    tools: Option<ToolMode>,
    /// Schrittlimit je Aufgabe (ersetzt `limits.steps` aus der Konfiguration)
    #[arg(long, global = true)]
    steps: Option<usize>,
    /// Befehlen im Container Zugriff auf das Netzwerk geben
    #[arg(long, global = true)]
    network: bool,
    /// Befehle ohne Container ausführen, mit den eigenen Rechten
    #[arg(long, global = true, conflicts_with = "network")]
    no_container: bool,
}

impl Options {
    /// With `fresh`, unfinished work of an earlier run is left alone.
    fn setup(self, fresh: bool) -> Result<Setup> {
        if !self.dir.is_dir() {
            return Err(format!("{} ist kein Verzeichnis", self.dir.display()).into());
        }
        let root: PathBuf = std::path::absolute(&self.dir)?.components().collect();
        let path = self.config.unwrap_or_else(|| root.join("agento.toml"));
        if is_no_project(&root, &path) {
            return Err(format!(
                "{} ist kein Projekt, sondern dein Home-Ordner oder die Wurzel des Laufwerks. \
                Wechsle in ein Projekt oder nenne es mit `--dir`.",
                root.display()
            )
            .into());
        }
        let config = config::load(&path)?;
        let user = config::user_dir();
        let shared = match &user {
            Some(dir) => config::load(&config::user_file(dir))?,
            None => Config::default(),
        };
        if config.endpoints.iter().any(|e| !e.start.is_empty()) {
            let place = user.as_deref().map_or_else(String::new, |dir| {
                format!(" Trage ihn in {} ein.", config::user_file(dir).display())
            });
            return Err(format!(
                "{}: Ein Projekt darf keinen Startbefehl (`start`) enthalten.{place}",
                path.display()
            )
            .into());
        }
        let mut limits = config.limits.or(shared.limits.clone()).unwrap_or_default();
        if let Some(steps) = self.steps {
            limits.steps = steps;
        }
        let mut endpoint = match self.url {
            Some(url) => Endpoint::new(url),
            None => {
                let mut known = config.endpoints.iter().chain(&shared.endpoints);
                let first = known.next().cloned();
                first.unwrap_or_else(|| Endpoint::new(String::new()))
            }
        };
        endpoint.start = config::start_for(&shared, &endpoint.url);
        if let Some(model) = self.model {
            endpoint.model = model;
        }
        if let Some(context) = self.context {
            endpoint.context = context;
        }
        if let Some(mode) = self.tools {
            endpoint.tools = mode;
        }
        let mut isolation = shared.sandbox.join(config.sandbox).map_err(|e| {
            let place = user.as_deref().map(config::user_file);
            let place = place.map_or_else(String::new, |p| {
                format!(" Alles andere gehört in {}.", p.display())
            });
            format!("{}: {e}{place}", path.display())
        })?;
        if self.network {
            isolation.network = Some(true);
        }
        if self.no_container {
            isolation.runtime = Some(Runtime::None);
        }
        let exec = shared.exec.join(config.exec);
        let data = workspace::data_dir().ok_or("Der Ordner für Daten fehlt.".to_string());
        let space = data.and_then(|data| Workspace::open(&root, &data, fresh));
        let work = space.as_ref().map_or(root.clone(), Workspace::copy);
        Ok(Setup {
            sandbox: Sandbox::find(&root, &work, &isolation)?.map(Arc::new),
            space,
            isolation,
            exec,
            root,
            config: path,
            user,
            endpoint,
            limits,
        })
    }
}

/// Whether Agento would treat all files of the user or of the drive as one
/// project: it would read them all and keep a copy. A repository or a config
/// there says that this is meant.
fn is_no_project(root: &Path, config: &Path) -> bool {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let is_home = home.is_some_and(|home| Path::new(&home) == root);
    (is_home || root.parent().is_none()) && !root.join(".git").exists() && !config.exists()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("Fehler: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run(cli));
    // Nothing left in the background may hold up the exit.
    runtime.shutdown_timeout(Duration::from_millis(500));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Fehler: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        None => ui::run(cli.options.setup(false)?).await,
        Some(Cmd::Task { tasks }) => run_task(&tasks, cli.options).await,
        Some(Cmd::Update { check }) => update::run(check).await,
    }
}

/// Completes when the terminal window is closed or the system shuts down, so
/// that everything Agento has started can be stopped as on a normal exit.
pub async fn closing() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let hangup = signal(SignalKind::hangup());
        let terminate = signal(SignalKind::terminate());
        if let (Ok(mut hangup), Ok(mut terminate)) = (hangup, terminate) {
            tokio::select! {
                _ = hangup.recv() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    #[cfg(windows)]
    if let Ok(mut close) = tokio::signal::windows::ctrl_close() {
        close.recv().await;
        return;
    }
    std::future::pending().await
}

/// A switch for tests only: copies without a container, where a copy
/// separates nothing. Only this exact value counts, so that nobody sets it
/// by accident.
pub fn test_copies() -> bool {
    std::env::var_os("AGENTO_TEST_COPIES").is_some_and(|value| value == "1")
}

async fn run_task(tasks: &[String], options: Options) -> Result<()> {
    let setup = options.setup(true)?;
    let sandbox = setup.sandbox.clone();
    let copies = test_copies();
    // Cancelling there instead of by the signal stops running commands and
    // the model server too.
    let stop = async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = closing() => {}
        }
    };
    let result = work(tasks, setup, copies, stop).await;
    if let Some(sandbox) = sandbox {
        sandbox.close().await;
        sandbox.stop_machine().await;
    }
    show(result?)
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
    text_mode: bool,
    /// Copies without a container, see `run_task`.
    copies: bool,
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
            copy: self.copies,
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

/// Works on the tasks: one as Agento always has, several at once. `copies`
/// allows copies without a container. Stops the tasks when `stop` completes.
async fn work(
    tasks: &[String],
    setup: Setup,
    copies: bool,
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
                eprintln!("Befehle laufen ohne Container, mit deinen Rechten.");
                Ok(())
            }
        }
    };
    let in_copy = sandbox.is_some() || copies;
    let text_mode = endpoint.tools == ToolMode::Text;
    let mut space = space.ok();
    let copy = async {
        if let Some(space) = &mut space {
            space.warm_up(in_copy).await;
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
    // Without a container, only a copy that tests ask for separates agents.
    let workers = match &space {
        Some(_) if in_copy => exec.workers(scheduler::workers(slots)),
        _ => 1,
    };
    let several = tasks.len() > 1;
    if several {
        eprintln!("{}", describe_agents(tasks.len(), workers, in_copy));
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
        text_mode,
        copies,
        waiting: Notify::new(),
        stopped,
    });

    // The first wait for the server starts our own llama.cpp again if it
    // has ended; a foreign one is only waited for. The agents keep their
    // connection.
    let revive = async {
        shared.waiting.notified().await;
        eprintln!("Der Modellserver antwortet nicht. Agento wartet auf ihn …");
        if host.is_running() {
            if let Err(failure) = host.connect(&mut endpoint, &loading).await {
                eprintln!("{}", failure.text);
            }
        }
        std::future::pending::<Infallible>().await
    };
    let cancel = async {
        stop.await;
        stopping.send_replace(true);
        std::future::pending::<Infallible>().await
    };
    let run = async {
        if several {
            let first = (sandbox, space);
            let ends = batch(tasks, root, &isolation, first, workers, shared.clone()).await;
            return Ok(Done::Many(ends));
        }
        let (mut agent, folder) = shared.agent(root, sandbox, space, &tasks[0]);
        let ran = perform(&mut agent, &tasks[0], "", &shared).await?;
        conclude(ran, folder.as_deref()).map(Done::One)
    };
    tokio::select! {
        done = run => done,
        never = revive => match never {},
        never = cancel => match never {},
    }
}

/// The model and what an agent gets of it, with the reason if that is less
/// than the server reports.
fn describe(model: &Model, slots: usize) -> String {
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
        format!(
            "{tasks} Aufgaben nacheinander: Ohne Container arbeitet nur ein Agent, direkt im \
            Projekt. Mit Podman oder Docker arbeiten mehrere gleichzeitig in eigenen Kopien."
        )
    } else {
        format!("{tasks} Aufgaben nacheinander: Es ist nur ein Agent gleichzeitig möglich oder eingestellt.")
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
}

/// Prints the figures and changes of the one task and returns its answer.
fn conclude(ran: Ran, folder: Option<&Path>) -> Result<String> {
    let result = ran.result.unwrap_or_else(|| Err("abgebrochen".into()));
    print_stats("", &ran.stats);
    if let Some(folder) = folder {
        let outcome = match ran.settled {
            Some(settled) => settled.outcome?,
            // Cancelled before the copy began, which has changed nothing.
            None => Outcome {
                files: Vec::new(),
                place: Place::Project,
            },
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
    /// Held until all tasks have ended, so that no later agent gets the
    /// same number.
    _folder: Option<Space>,
}

impl Report {
    fn failed(number: Option<usize>, reason: String) -> Self {
        Report {
            number,
            end: End::Failed(reason),
            files: Vec::new(),
            stats: Stats::default(),
            _folder: None,
        }
    }
}

/// Works on several tasks, each with an agent of its own: up to `workers`
/// at once, the others in their order. The first agent gets the folder and
/// the container that are there already. Prints how each task ended and how
/// well the agents used the model.
async fn batch(
    tasks: &[String],
    root: PathBuf,
    isolation: &Isolation,
    first: (Option<Arc<Sandbox>>, Option<Workspace>),
    workers: usize,
    shared: Arc<Shared>,
) -> Vec<End> {
    let (started, busy) = (Instant::now(), shared.model.slots().busy());
    let data = first.1.as_ref().map(|space| space.data().to_path_buf());
    let sandbox = first.0.clone();
    let mut first = Some(first);
    let seats = Arc::new(Semaphore::new(workers));
    let mut jobs = JoinSet::new();
    let mut started_jobs = HashMap::new();
    let mut reports: Vec<Option<Report>> = tasks.iter().map(|_| None).collect();
    for (i, task) in tasks.iter().enumerate() {
        let seat = tokio::select! {
            biased;
            () = shared.stopped() => break,
            seat = seats.clone().acquire_owned() => seat.expect("seats stay open"),
        };
        let place = match first.take() {
            Some(first) => Ok(first),
            None => place(&root, data.as_deref(), isolation, &sandbox),
        };
        let (sandbox, space) = match place {
            Ok(place) => place,
            // Without a folder it has no number; the summary names the task.
            Err(e) => {
                reports[i] = Some(Report::failed(None, e));
                continue;
            }
        };
        // The number of its folder, which stays the same.
        let folder = space
            .as_ref()
            .and_then(|space| space.dir().file_name()?.to_str()?.parse().ok());
        let number = folder.unwrap_or(i + 1);
        let (task, root, shared) = (task.clone(), root.clone(), shared.clone());
        let job = jobs.spawn(async move {
            let report = job(number, &task, root, sandbox, space, &shared).await;
            drop(seat);
            (i, report)
        });
        started_jobs.insert(job.id(), (i, number));
    }
    while let Some(joined) = jobs.join_next().await {
        match joined {
            Ok((i, report)) => reports[i] = Some(report),
            // A job that panicked had begun; it keeps its number.
            Err(e) => {
                if let Some(&(i, number)) = started_jobs.get(&e.id()) {
                    reports[i] = Some(Report::failed(Some(number), e.to_string()));
                }
            }
        }
    }
    let reports: Vec<Report> = reports
        .into_iter()
        .map(|report| report.unwrap_or_else(|| Report::failed(None, "nicht begonnen".into())))
        .collect();
    for (report, task) in reports.iter().zip(tasks) {
        let state = match &report.end {
            End::Landed => "gelandet".to_string(),
            End::Conflict(files) => format!("Konflikt in {}", files.join(", ")),
            End::Open(reason) => format!("offen: {reason}"),
            End::Failed(reason) => format!("gescheitert: {reason}"),
        };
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
    if reports.iter().any(kept) {
        eprintln!("Offene Änderungen und Konflikte sind nicht im Projekt. `agento` zeigt sie.");
    }
    utilisation(&shared, started.elapsed(), busy, &reports);
    reports.into_iter().map(|report| report.end).collect()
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
    let ran = perform(&mut agent, task, &tag, shared).await;
    if let Some(sandbox) = sandbox {
        sandbox.close().await;
    }
    let ran = match ran {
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
    let outcome = match ran.settled {
        Some(settled) => settled.outcome.ok(),
        // Cancelled before the copy began, which has changed nothing.
        None => Some(Outcome {
            files: Vec::new(),
            place: Place::Project,
        }),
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
    use config::Exec;
    use model::fake;
    use serde_json::{json, Value};
    use worker::tests::text_call;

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

    async fn run(tasks: &[&str], setup: Setup, copies: bool) -> Done {
        let tasks: Vec<String> = tasks.iter().map(ToString::to_string).collect();
        let never = std::future::pending();
        work(&tasks, setup, copies, never).await.unwrap()
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    fn all_landed(done: &Done) -> bool {
        matches!(done, Done::Many(ends) if ends.iter().all(|end| *end == End::Landed))
    }

    #[test]
    fn options_count_before_and_after_the_subcommand() {
        for line in [
            ["agento", "--url", "u", "--steps", "7", "task", "a"],
            ["agento", "task", "a", "--url", "u", "--steps", "7"],
            ["agento", "--url", "u", "task", "a", "--steps", "7"],
        ] {
            let cli = Cli::try_parse_from(line).unwrap();
            assert_eq!(cli.options.url.as_deref(), Some("u"), "{line:?}");
            assert_eq!(cli.options.steps, Some(7), "{line:?}");
            assert!(matches!(cli.command, Some(Cmd::Task { tasks }) if tasks == ["a"]));
        }
        assert!(Cli::try_parse_from(["agento", "--network", "--no-container"]).is_err());
    }

    #[test]
    fn a_home_folder_is_no_project() {
        let root = tools::temp_project("no-project");
        let config = root.join("agento.toml");
        assert!(!is_no_project(&root, &config));
        let drive = root.ancestors().last().unwrap();
        assert!(is_no_project(drive, &root.join("missing.toml")));
        assert!(!is_no_project(drive, &root));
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
        let done = run(&tasks, setup, true).await;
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
        let done = run(&tasks, setup, true).await;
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
        let done = run(&["eins"], setup, false).await;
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
        let done = run(&["eins", "zwei", "drei"], setup, true).await;
        assert!(all_landed(&done), "{done:?}");
        assert_eq!(read(project.join("drei.txt")), "drei\n");
        assert_eq!(load.lock().unwrap().most, 1);
        let data = project.parent().unwrap().join("data");
        let folders = std::fs::read_dir(data.join(workspace::name_of(&project))).unwrap();
        assert_eq!(folders.count(), 3, "a folder for each agent");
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
        let done = run(&["eins", "zwei"], setup, false).await;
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
        assert!(describe_agents(2, 1, false).contains("Ohne Container"));
        assert!(!describe_agents(2, 1, true).contains("Container"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn without_a_container_the_tasks_take_turns_in_the_project() {
        let (url, load) = fake::agents(2, 0, own_file).await;
        let (setup, project) = setup("task-direct", url, None);
        let done = run(&["eins", "zwei"], setup, false).await;
        assert!(all_landed(&done), "{done:?}");
        assert_eq!(read(project.join("zwei.txt")), "zwei\n");
        assert_eq!(load.lock().unwrap().most, 1);
    }
}
