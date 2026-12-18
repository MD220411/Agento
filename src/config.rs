use serde::Deserialize;
use std::path::{Path, PathBuf};
use toml_edit::{value, Array, ArrayOfTables, DocumentMut, Item, Table};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Deserialize, Default)]
pub struct Config {
    #[serde(default, rename = "endpoint")]
    pub endpoints: Vec<Endpoint>,
    pub limits: Option<Limits>,
    #[serde(default)]
    pub sandbox: Isolation,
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

#[derive(Deserialize, Clone)]
pub struct Endpoint {
    /// Empty: look for a server on this computer.
    pub url: String,
    /// Program and arguments that start the server if it does not run yet.
    /// Only the user's own config may contain it, see `start_for`.
    #[serde(default)]
    pub start: Vec<String>,
    /// Empty: ask the server which model it serves.
    #[serde(default)]
    pub model: String,
    /// Requests the server works on at the same time. 0: ask the server.
    #[serde(default)]
    pub slots: usize,
    /// Context window per slot in tokens. 0: ask the server.
    #[serde(default)]
    pub context: usize,
    #[serde(default)]
    pub tools: ToolMode,
    #[serde(default)]
    pub api_key: String,
}

impl Endpoint {
    pub fn new(url: String) -> Self {
        Endpoint {
            url,
            start: Vec::new(),
            model: String::new(),
            slots: 0,
            context: 0,
            tools: ToolMode::default(),
            api_key: String::new(),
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
#[serde(default)]
pub struct Limits {
    /// Model turns per task.
    pub steps: usize,
    /// Seconds per shell command.
    pub shell_timeout: u64,
    /// Characters of tool output passed to the model.
    pub output_chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            steps: 40,
            shell_timeout: 120,
            output_chars: 8000,
        }
    }
}

/// A missing file is an empty config, so Agento starts without one.
pub fn load(path: &Path) -> Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?),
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

/// Start commands may contain keys, so only the user can read a new file.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(path)?, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_cannot_loosen_the_sandbox() {
        let parse = |text: &str| toml::from_str::<Config>(text).unwrap().sandbox;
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
        assert!(toml::from_str::<Config>("[sandbox]\nnetwrok = false").is_err());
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
    fn slots_are_asked_for_unless_configured() {
        let parse = |text: &str| toml::from_str::<Config>(text).unwrap().endpoints[0].slots;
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
