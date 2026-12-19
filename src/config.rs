use serde::Deserialize;
use std::path::{Path, PathBuf};
use toml_edit::{value, Array, ArrayOfTables, DocumentMut, Item, Table};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Unknown keys are errors everywhere: a typo would otherwise be ignored
/// without a word.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, rename = "endpoint")]
    pub endpoints: Vec<Endpoint>,
    pub limits: Option<Limits>,
    #[serde(default)]
    pub sandbox: Isolation,
    /// A section of its own: 0.5 skips unknown sections, but not unknown
    /// keys under [sandbox].
    #[serde(default)]
    pub exec: Exec,
    #[serde(default)]
    pub protect: Protect,
    /// Commands that have to succeed before the changes of a task land, by
    /// name, such as `test = "cargo test"`.
    #[serde(default)]
    pub checks: std::collections::BTreeMap<String, String>,
}

impl Config {
    /// The checks to run after a task, `build` first. One with a place to
    /// fill in, such as `{package}`, is for a part of the project and waits
    /// for tasks that name their part.
    pub fn checks(&self) -> Vec<(String, String)> {
        let whole = |(_, command): &(&String, &String)| {
            !command.trim().is_empty() && !command.contains('{')
        };
        let mut checks: Vec<_> = self.checks.iter().filter(whole).collect();
        checks.sort_by_key(|(name, _)| (*name != "build", *name));
        let owned = |(name, command): (&String, &String)| (name.clone(), command.clone());
        checks.into_iter().map(owned).collect()
    }
}

/// What no agent may change.
#[derive(Deserialize, Clone, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Protect {
    /// Files and folders, relative to the project. A folder stands for
    /// everything in it.
    pub paths: Vec<String>,
}

/// How much runs at the same time.
#[derive(Deserialize, Clone, Copy, Default, PartialEq, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Exec {
    /// Agents that work at the same time. Missing: twice the slots of the
    /// model server, at least 2 and at most 8. More agents than slots keep
    /// the model busy, but each costs a copy and a container.
    #[serde(deserialize_with = "at_least_one")]
    pub workers: Option<usize>,
    /// Shell commands that run at the same time. Missing: what the container
    /// runtime can carry, see `tools::heavy`.
    #[serde(deserialize_with = "at_least_one")]
    pub heavy: Option<usize>,
}

/// 0 would let nothing run at all.
fn at_least_one<'de, D>(numbers: D) -> std::result::Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match usize::deserialize(numbers)? {
        0 => Err(serde::de::Error::custom("Der Wert muss mindestens 1 sein.")),
        n => Ok(Some(n)),
    }
}

impl Exec {
    /// Adds what a project wants to what the user allows. A project can only
    /// lower the values, so that a foreign repository cannot overload the
    /// computer. That holds for the defaults too, which are known later.
    pub fn join(self, project: Exec) -> Allowed {
        Allowed {
            user: self,
            project,
        }
    }
}

/// [exec] for one project.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Allowed {
    user: Exec,
    project: Exec,
}

impl Allowed {
    /// Agents at the same time. `default` counts when the user has set no
    /// number.
    pub fn workers(&self, default: usize) -> usize {
        let own = self.user.workers.unwrap_or(default);
        own.min(self.project.workers.unwrap_or(own))
    }

    /// Shell commands at the same time. `default` is only asked when the
    /// user has set no number.
    pub async fn heavy(&self, default: impl std::future::Future<Output = usize>) -> usize {
        let own = match self.user.heavy {
            Some(heavy) => heavy,
            None => default.await,
        };
        // More than a queue can count would make it panic.
        own.min(self.project.heavy.unwrap_or(own))
            .min(tokio::sync::Semaphore::MAX_PERMITS)
    }
}

/// How shell commands are kept apart from the rest of the computer.
#[derive(Deserialize, Clone, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Isolation {
    /// Missing: take what is installed.
    pub runtime: Option<Runtime>,
    /// Missing: choose one that fits the project.
    pub image: Option<String>,
    /// Whether commands may use the network. Missing: no.
    pub network: Option<bool>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Podman,
    Docker,
    /// No container, but Bubblewrap around every command. Linux only.
    Bwrap,
    /// Run commands directly, with the rights of the user.
    None,
}

impl Isolation {
    /// Adds what a project wants to what the user allows. A project cannot
    /// loosen the protection: it would protect from nothing but itself.
    pub fn join(self, project: Isolation) -> std::result::Result<Isolation, &'static str> {
        if project.runtime.is_some() || project.network.is_some() {
            return Err("Ein Projekt darf unter [sandbox] nur `image` festlegen.");
        }
        Ok(Isolation {
            image: project.image.or(self.image),
            ..self
        })
    }
}

#[derive(Deserialize, Clone, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Endpoint {
    /// Empty: look for a server on this computer.
    pub url: String,
    /// Program and arguments that start the server if it does not run yet.
    /// Only the user's own config may contain it, see `start_for`.
    pub start: Vec<String>,
    /// Empty: ask the server which model it serves.
    pub model: String,
    /// Requests the server works on at the same time. 0: ask the server.
    pub slots: usize,
    /// Context window per slot in tokens. 0: ask the server.
    pub context: usize,
    pub tools: ToolMode,
    pub api_key: String,
    /// The context that all slots share, if `context` is a share of it.
    /// Found out from the server, never configured.
    #[serde(skip)]
    pub pool: usize,
}

impl Endpoint {
    pub fn new(url: String) -> Self {
        Endpoint {
            url,
            ..Endpoint::default()
        }
    }
}

/// How tool calls travel: `native` uses the server's structured `tool_calls`,
/// `text` embeds them in the message content and works with any server.
#[derive(Deserialize, Clone, Copy, Default, PartialEq, Debug, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ToolMode {
    #[default]
    Native,
    Text,
}

#[derive(Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Model turns per task.
    pub steps: usize,
    /// Seconds per shell command.
    pub shell_timeout: u64,
    /// Characters of tool output passed to the model.
    pub output_chars: usize,
    /// How often a task is taken up again where it stopped: at the step
    /// limit, or when the project has changed in the same places.
    pub attempts: usize,
    /// Whether a reviewer looks at the change of a task before it lands.
    pub review: bool,
    /// Paths that a task may not change, from `[protect]` of the project
    /// and of the user.
    #[serde(skip)]
    pub protected: Vec<String>,
    /// Commands of the project that have to succeed before a task is done,
    /// by name, from its `[checks]`.
    #[serde(skip)]
    pub checks: Vec<(String, String)>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            steps: 100,
            shell_timeout: 120,
            output_chars: 8000,
            attempts: 3,
            review: true,
            protected: Vec::new(),
            checks: Vec::new(),
        }
    }
}

/// A missing file is an empty config, so Agento starts without one.
pub fn load(path: &Path) -> Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            Ok(toml_edit::de::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

/// The folder with the config that applies to all projects of the user.
pub fn user_dir() -> Option<PathBuf> {
    let var = |name: &str| Some(PathBuf::from(std::env::var_os(name)?)).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        var("APPDATA")
    } else {
        var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config")))
    };
    Some(base?.join("agento"))
}

/// The config file in the user's folder.
pub fn user_file(dir: &Path) -> PathBuf {
    dir.join("agento.toml")
}

/// The port if the address leads to this computer.
pub fn local_port(url: &str) -> Option<u16> {
    let url = reqwest::Url::parse(url).ok()?;
    let local = matches!(url.host_str()?, "localhost" | "127.0.0.1" | "[::1]");
    url.port_or_known_default().filter(|_| local)
}

fn same_server(a: &str, b: &str) -> bool {
    let port = local_port(a);
    a.trim_end_matches('/') == b.trim_end_matches('/') || port.is_some() && port == local_port(b)
}

/// How the user's config starts the server at an address. A project cannot
/// bring such a command along: opening a foreign one must not run programs.
pub fn start_for(user: &Config, url: &str) -> Vec<String> {
    let mut endpoints = user.endpoints.iter();
    endpoints
        .find(|e| !e.start.is_empty() && same_server(&e.url, url))
        .map_or_else(Vec::new, |e| e.start.clone())
}

/// Adds a start command to the user's config. One that is already there
/// stays; returns whether the new one was added.
pub fn remember_start(dir: &Path, url: &str, start: &[String]) -> Result<bool> {
    let path = user_file(dir);
    let in_file = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        text => text.map_err(|e| in_file(&e))?,
    };
    let mut doc: DocumentMut = text.parse().map_err(|e| in_file(&e))?;
    let endpoints = doc
        .entry("endpoint")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| in_file(&"`endpoint` muss als [[endpoint]] geschrieben sein"))?;
    let known = |t: &Table| {
        let known = t.get("url").and_then(Item::as_str);
        known.is_some_and(|known| same_server(known, url))
    };
    if !endpoints.iter().any(known) {
        let mut table = Table::new();
        table.insert("url", value(url));
        endpoints.push(table);
    }
    let found = endpoints.iter_mut().find(|t| known(t));
    let Some(table) = found.filter(|t| !t.contains_key("start")) else {
        return Ok(false);
    };
    let start: Array = start.iter().map(String::as_str).collect();
    table.insert("start", value(start));
    std::fs::create_dir_all(dir).map_err(|e| in_file(&e))?;
    write_private(&path, &doc.to_string()).map_err(|e| in_file(&e))?;
    Ok(true)
}

/// Start commands may contain keys, so only the user can read the file.
/// It replaces the old one whole, which a crash would otherwise empty.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("toml.new");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&new)?;
    std::io::Write::write_all(&mut file, text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_cannot_loosen_the_sandbox() {
        let parse = |text: &str| toml_edit::de::from_str::<Config>(text).unwrap().sandbox;
        let user = parse("[sandbox]\nruntime = \"docker\"\nnetwork = true\nimage = \"a\"");
        let joined = user
            .clone()
            .join(parse("[sandbox]\nimage = \"b\""))
            .unwrap();
        assert_eq!(joined.runtime, Some(Runtime::Docker));
        assert_eq!(
            (joined.image.as_deref(), joined.network),
            (Some("b"), Some(true))
        );
        assert_eq!(
            user.clone().join(parse("")).unwrap().image.as_deref(),
            Some("a")
        );
        for text in ["runtime = \"none\"", "network = true"] {
            assert!(user
                .clone()
                .join(parse(&format!("[sandbox]\n{text}")))
                .is_err());
        }
        assert!(toml_edit::de::from_str::<Config>("[sandbox]\nnetwrok = false").is_err());
    }

    #[tokio::test]
    async fn a_project_can_only_lower_exec() {
        let parse = |text: &str| toml_edit::de::from_str::<Config>(text).unwrap().exec;
        let user = parse("[exec]\nworkers = 4\nheavy = 3");
        assert_eq!((user.workers, user.heavy), (Some(4), Some(3)));
        let heavy = |user: Exec, project: &str| {
            let allowed = user.join(parse(project));
            async move { allowed.heavy(async { 5 }).await }
        };
        assert_eq!(heavy(user, "").await, 3);
        assert_eq!(heavy(user, "[exec]\nheavy = 2").await, 2);
        assert_eq!(heavy(user, "[exec]\nheavy = 8").await, 3);
        // Without a number of the user's, the default stays the most.
        assert_eq!(heavy(Exec::default(), "").await, 5);
        assert_eq!(heavy(Exec::default(), "[exec]\nheavy = 2").await, 2);
        assert_eq!(heavy(Exec::default(), "[exec]\nheavy = 8").await, 5);
        let workers = |user: Exec, project: &str| user.join(parse(project)).workers(6);
        assert_eq!(workers(user, ""), 4);
        assert_eq!(workers(user, "[exec]\nworkers = 2"), 2);
        assert_eq!(workers(user, "[exec]\nworkers = 8"), 4);
        assert_eq!(workers(Exec::default(), "[exec]\nworkers = 8"), 6);

        for text in [
            "[exec]\nheavvy = 2",
            "[exec]\nheavy = 0",
            "[exec]\nworkers = 0",
        ] {
            assert!(toml_edit::de::from_str::<Config>(text).is_err(), "{text}");
        }
        let error = toml_edit::de::from_str::<Config>("[exec]\nheavy = 0")
            .err()
            .unwrap();
        assert!(error.to_string().contains("mindestens 1"), "{error}");
    }

    #[test]
    fn start_commands_are_added_but_never_replaced() {
        let dir = crate::tools::temp_project("remember");
        let path = user_file(&dir);
        std::fs::write(
            &path,
            "# mein Rechner\n[[endpoint]]\nurl = \"http://box/v1\"\n",
        )
        .unwrap();
        let url = "http://127.0.0.1:8080/v1";
        let start = [
            "C:\\llama server.exe".to_string(),
            "-m".into(),
            "ä \"x\"".into(),
        ];
        assert!(remember_start(&dir, url, &start).unwrap());
        assert!(!remember_start(&dir, "http://localhost:8080/v1/", &["other".into()]).unwrap());

        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("# mein Rechner"));
        let config = load(&path).unwrap();
        assert_eq!(config.endpoints.len(), 2);
        assert_eq!(start_for(&config, "http://localhost:8080/v1"), start);
        assert!(start_for(&config, "http://localhost:8081/v1").is_empty());
        assert!(start_for(&config, "http://box/v1").is_empty());
    }

    #[test]
    fn a_first_start_command_creates_the_file() {
        let dir = crate::tools::temp_project("first").join("new");
        let start = ["llama-server".to_string()];
        assert!(remember_start(&dir, "http://127.0.0.1:9931/v1", &start).unwrap());
        let config = load(&user_file(&dir)).unwrap();
        assert_eq!(config.endpoints[0].url, "http://127.0.0.1:9931/v1");
        assert_eq!(config.endpoints[0].start, start);
    }

    #[test]
    fn the_checks_of_a_project_run_whole_and_build_first() {
        let dir = crate::tools::temp_project("config-checks");
        let path = dir.join("agento.toml");
        let text = "[checks]\nlint = \"l\"\ntest = \"t\"\nbuild = \"b\"\n\
            test_scoped = \"t -p {package}\"\nempty = \" \"\n";
        std::fs::write(&path, text).unwrap();
        let checks = load(&path).unwrap().checks();
        let pair = |name: &str, command: &str| (name.to_string(), command.to_string());
        assert_eq!(
            checks,
            [pair("build", "b"), pair("lint", "l"), pair("test", "t")]
        );
        assert!(Config::default().checks().is_empty());
    }

    #[test]
    fn slots_are_asked_for_unless_configured() {
        let parse =
            |text: &str| toml_edit::de::from_str::<Config>(text).unwrap().endpoints[0].slots;
        assert_eq!(parse("[[endpoint]]\nurl = \"http://box/v1\""), 0);
        assert_eq!(parse("[[endpoint]]\nurl = \"http://box/v1\"\nslots = 3"), 3);
        assert_eq!(Endpoint::new("http://box/v1".into()).slots, 0);
    }

    #[test]
    fn only_this_computer_is_local() {
        assert_eq!(local_port("http://localhost:8080/v1"), Some(8080));
        assert_eq!(local_port("http://[::1]:1/v1"), Some(1));
        assert_eq!(local_port("http://127.0.0.1/v1"), Some(80));
        assert_eq!(local_port("http://192.168.0.20:8080/v1"), None);
        assert_eq!(local_port(""), None);
    }
}
