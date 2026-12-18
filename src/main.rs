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
use config::{Config, Endpoint, Result, Runtime, ToolMode};
use sandbox::Sandbox;
use scheduler::Agent;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;
use ui::{view, Setup};
use worker::{Event, Session, Wait};
use workspace::{Outcome, Place, Workspace};

/// KI-Agenten, die mit lokalen Modellen Software entwickeln.
///
/// Ohne Unterbefehl öffnet sich die Oberfläche im Terminal.
#[derive(Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand)]
enum Cmd {
    /// Eine Aufgabe ohne Oberfläche bearbeiten, zum Beispiel in Skripten
    Task {
        /// Was der Agent tun soll
        task: String,
        #[command(flatten)]
        options: Options,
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
    #[arg(long, default_value = ".")]
    dir: PathBuf,
    /// Konfigurationsdatei [Standard: agento.toml im Projektverzeichnis]
    #[arg(long)]
    config: Option<PathBuf>,
    /// Modellserver [Standard: aus der Konfiguration, sonst llama.cpp auf diesem Rechner]
    #[arg(long)]
    url: Option<String>,
    /// Modellname [Standard: das erste Modell, das der Server meldet]
    #[arg(long)]
    model: Option<String>,
    /// Kontextfenster je Slot in Tokens [Standard: Angabe des Servers]
    #[arg(long)]
    context: Option<usize>,
    /// Wie Tool-Aufrufe übertragen werden
    #[arg(long, value_enum)]
    tools: Option<ToolMode>,
    /// Schrittlimit je Aufgabe (ersetzt `limits.steps` aus der Konfiguration)
    #[arg(long)]
    steps: Option<usize>,
    /// Befehlen im Container Zugriff auf das Netzwerk geben
    #[arg(long)]
    network: bool,
    /// Befehle ohne Container ausführen, mit den eigenen Rechten
    #[arg(long, conflicts_with = "network")]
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
        Some(Cmd::Task { task, options }) => run_task(&task, options).await,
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

async fn run_task(task: &str, options: Options) -> Result<()> {
    let setup = options.setup(true)?;
    let sandbox = setup.sandbox.clone();
    let result = work(task, setup).await;
    if let Some(sandbox) = sandbox {
        sandbox.close().await;
        sandbox.stop_machine().await;
    }
    println!("{}", result?);
    Ok(())
}

async fn work(task: &str, mut setup: Setup) -> Result<String> {
    // Cancelling here instead of by the signal stops running commands and
    // the model server too.
    let stop = async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = closing() => {}
        }
    };
    tokio::pin!(stop);

    let host = server::Host::new(setup.user);
    let loading = || eprintln!("llama.cpp startet …");
    let sandbox = async {
        match &setup.sandbox {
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
    let in_copy = setup.sandbox.is_some();
    let text_mode = setup.endpoint.tools == ToolMode::Text;
    let mut space = setup.space.ok();
    let copy = async {
        if let Some(space) = &mut space {
            space.warm_up(in_copy).await;
        }
    };
    // Shared by all agents; it gets its places once the runtime has said
    // what it can carry.
    let queue = Arc::new(Semaphore::new(0));
    let places = async {
        let heavy = setup.exec.heavy(tools::heavy(setup.sandbox.as_deref()));
        queue.add_permits(heavy.await);
    };
    let connect = host.connect(&mut setup.endpoint, &loading);
    let model = tokio::select! {
        (result, sandbox, (), ()) = async { tokio::join!(connect, sandbox, copy, places) } => match result {
            Ok(model) => {
                sandbox?;
                Arc::new(model)
            }
            Err(e) if e.absent => {
                let hint = "Öffne einmal `agento`, um llama.cpp einzurichten.";
                return Err(format!("{}. {hint}", e.text).into());
            }
            Err(e) => return Err(e.text.into()),
        },
        () = &mut stop => return Err("abgebrochen".into()),
    };
    eprintln!("Modell {}, Kontext {}", model.name(), model.context());
    let tools = tools::Tools::new(setup.root, &setup.limits, setup.sandbox);
    let tools = Arc::new(tools.queue(queue));
    let mut session = Session::new(model, tools.clone(), setup.limits, false);
    let folder = space.as_ref().map(|space| space.dir().to_path_buf());
    if let Some(folder) = &folder {
        ui::saved::start(folder, task, text_mode);
        session.keep(ui::saved::conversation(folder));
    }
    let mut agent = Agent {
        session,
        tools,
        space: space.map(|space| Arc::new(tokio::sync::Mutex::new(space))),
        copy: false,
    };

    // Calls are printed once their result is known.
    let open = Mutex::new(HashMap::new());
    let waiting = tokio::sync::Notify::new();
    let emit = |event| match event {
        Event::Waiting(Wait::Server) => waiting.notify_one(),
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
                ui::screen::print(&view::call(&call, 120, false));
            }
        }
        _ => {}
    };
    // The first wait for the server starts our own llama.cpp again if it
    // has ended; a foreign one is only waited for. The session keeps its
    // connection.
    let revive = async {
        waiting.notified().await;
        eprintln!("Der Modellserver antwortet nicht. Agento wartet auf ihn …");
        if host.is_running() {
            if let Err(failure) = host.connect(&mut setup.endpoint, &loading).await {
                eprintln!("{}", failure.text);
            }
        }
        std::future::pending().await
    };
    let cancel = async {
        tokio::select! {
            () = revive => {}
            () = &mut stop => {}
        }
    };
    let ran = agent.run(task, &emit, cancel).await?;
    let result = ran.result.unwrap_or_else(|| Err("abgebrochen".into()));
    let stats = &ran.stats;
    eprintln!(
        "{} Schritte, Modell {:.1} s, Tools {:.1} s, {} Tokens gelesen, {} geschrieben",
        stats.steps,
        stats.model.as_secs_f32(),
        stats.tools.as_secs_f32(),
        stats.prompt_tokens,
        stats.completion_tokens
    );
    if let Some(folder) = &folder {
        let outcome = match ran.settled {
            Some(settled) => settled.outcome?,
            // Cancelled before the copy began, which has changed nothing.
            None => Outcome {
                files: Vec::new(),
                place: Place::Project,
            },
        };
        for file in &outcome.files {
            eprintln!("   {}  +{}  −{}", file.name, file.added, file.removed);
        }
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
