mod config;
mod model;
mod sandbox;
mod scheduler;
mod server;
mod task;
mod tools;
mod tree;
mod ui;
mod update;
mod worker;
mod workspace;

use clap::{Parser, Subcommand};
use config::{Config, Endpoint, Result, Runtime, ToolMode};
use sandbox::Sandbox;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use ui::Setup;
use workspace::Workspace;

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
    /// Aufgaben ohne Oberfläche bearbeiten, zum Beispiel in Skripten; mehrere
    /// gleichzeitig, jede mit eigenem Agenten
    Task {
        /// Was der Agent tun soll, je Aufgabe ein Text
        #[arg(required = true)]
        tasks: Vec<String>,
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
        Some(Cmd::Task { tasks, options }) => task::run(&tasks, options).await,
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
