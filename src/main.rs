mod config;
mod doctor;
mod graph;
mod model;
mod planner;
mod reviewer;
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
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use ui::Setup;
use workspace::Workspace;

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
        /// Einen Plan aus mehreren Aufgaben ohne Rückfrage ausführen
        #[arg(long, short)]
        yes: bool,
        /// Die Texte ohne Planer als Aufgaben nehmen, wie sie sind
        #[arg(long, conflicts_with = "yes")]
        no_plan: bool,
    },
    /// Die Aufgaben bearbeiten, die im Aufgabengraphen des Projekts warten
    Run,
    /// Die Aufgaben des Projekts zeigen und was aus ihnen wurde
    Status,
    /// Prüfen, was Agento auf diesem Rechner vorfindet und was fehlt
    Doctor,
    /// Ordner von Agenten ohne offene Arbeit löschen, mit ihren Gesprächen
    Clean,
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
    /// The project, written the one way by which its data are found.
    fn root(&self) -> Result<PathBuf> {
        if !self.dir.is_dir() {
            return Err(format!("{} ist kein Verzeichnis", self.dir.display()).into());
        }
        Ok(std::path::absolute(&self.dir)?.components().collect())
    }

    /// With `fresh`, unfinished work of an earlier run is left alone.
    fn setup(self, fresh: bool) -> Result<Setup> {
        let root = self.root()?;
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
        let checks = config.checks();
        let mut limits = config.limits.or(shared.limits.clone()).unwrap_or_default();
        limits.checks = checks;
        if let Some(steps) = self.steps {
            limits.steps = steps;
        }
        limits.protected = [config.protect.paths, shared.protect.paths.clone()].concat();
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
        let wants_fence = isolation.runtime == Some(Runtime::Bwrap);
        if wants_fence && sandbox::Fence::find(&isolation, false).is_none() {
            let text = "bwrap ist eingestellt, fehlt aber oder darf auf diesem System nicht \
                arbeiten (unter Linux: Paket bubblewrap, und Namensräume für Benutzer müssen \
                erlaubt sein).";
            return Err(text.into());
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
        Some(Cmd::Task {
            tasks,
            yes,
            no_plan,
        }) => {
            use std::io::IsTerminal;
            let plan = match (no_plan, yes, std::io::stdin().is_terminal()) {
                (true, ..) => None,
                (_, true, _) => Some(task::Approval::Given),
                (_, _, true) => Some(task::Approval::Asked),
                _ => Some(task::Approval::Later),
            };
            task::run(&tasks, plan, cli.options).await
        }
        Some(Cmd::Run) => task::run(&[], None, cli.options).await,
        Some(Cmd::Status) => task::status(&cli.options.root()?),
        Some(Cmd::Doctor) => doctor::run(cli.options.setup(true)?).await,
        Some(Cmd::Clean) => doctor::clean(&cli.options.root()?),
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

#[cfg(test)]
mod tests {
    use super::*;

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
            assert!(matches!(cli.command, Some(Cmd::Task { tasks, .. }) if tasks == ["a"]));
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
}
