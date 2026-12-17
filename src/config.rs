use serde::Deserialize;
use std::path::Path;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Where llama.cpp listens unless told otherwise.
pub const DEFAULT_URL: &str = "http://localhost:8080/v1";

#[derive(Deserialize, Default)]
pub struct Config {
    #[serde(default, rename = "endpoint")]
    pub endpoints: Vec<Endpoint>,
    #[serde(default)]
    pub limits: Limits,
}

#[derive(Deserialize, Clone)]
pub struct Endpoint {
    pub url: String,
    /// Empty: ask the server which model it serves.
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_slots")]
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
            model: String::new(),
            slots: default_slots(),
            context: 0,
            tools: ToolMode::default(),
            api_key: String::new(),
        }
    }
}

fn default_slots() -> usize {
    1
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
