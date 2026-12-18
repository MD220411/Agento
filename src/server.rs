//! Finds, starts and stops llama.cpp, so that a model is there when Agento
//! opens. The only place that knows a particular server.

use crate::config::{local_port, Endpoint};
use crate::model::{Model, Slots};
use crate::tree::Tree;
use ignore::WalkBuilder;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

/// Where llama.cpp listens by default, depending on its version.
const PORTS: [u16; 2] = [8080, 9931];
/// Context in tokens for a model that nobody has set up.
const CONTEXT: &str = "32768";

/// A server started by Agento. Dropping it stops the server.
struct Server {
    command: Vec<String>,
    child: Child,
    _tree: Tree,
    /// It has served a connection, so it got past loading its model.
    answered: bool,
}

impl Server {
    fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// One that answered and no longer listens is ending, for instance
    /// because it was killed, even if the process is not quite gone yet.
    async fn is_gone(&mut self, port: Option<u16>) -> bool {
        if self.ended().is_some() {
            return true;
        }
        let Some(port) = port.filter(|_| self.answered) else {
            return false;
        };
        !listening(port).await
    }
}

/// Why there is no connection.
pub struct Failure {
    pub text: String,
    /// Nothing answers, and no command is known that would change this.
    pub absent: bool,
}

/// Runs at most one server.
pub struct Host {
    /// The folder for the server's log.
    dir: Option<PathBuf>,
    server: Mutex<Option<Server>>,
    /// The slot limit of the endpoint, which outlives every connection.
    slots: Arc<Slots>,
}

impl Host {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Host {
            dir,
            server: Mutex::default(),
            slots: Arc::default(),
        }
    }

    pub fn log(&self) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join("server.log"))
    }

    /// Whether the server belongs to Agento. While it is being started or
    /// stopped, the lock is taken.
    pub fn is_running(&self) -> bool {
        self.server.try_lock().map_or(true, |s| s.is_some())
    }

    pub async fn stop(&self) {
        *self.server.lock().await = None;
    }

    /// Connects to the endpoint and fills in its address if it has none. If
    /// nothing answers there, its server is started. `loading` is called once
    /// if that takes a while. A start command that fails is removed from the
    /// endpoint, so that trying again does not repeat it forever.
    pub async fn connect(
        &self,
        ep: &mut Endpoint,
        loading: &(dyn Fn() + Sync),
    ) -> Result<Model, Failure> {
        let mut server = self.server.lock().await;
        let replaced = match server.as_mut() {
            Some(own) => own.command != ep.start || own.is_gone(local_port(&ep.url)).await,
            None => false,
        };
        if replaced {
            *server = None;
        }
        if ep.url.is_empty() {
            ep.url = find().await.ok_or_else(|| Failure {
                text: format!(
                    "Kein Modellserver gefunden: Auf den Ports {} und {} antwortet keiner, \
                    und kein laufender llama-server nennt einen anderen",
                    PORTS[0], PORTS[1]
                ),
                absent: true,
            })?;
        }
        let port = local_port(&ep.url);
        if let Some(port) = port.filter(|_| server.is_none() && !ep.start.is_empty()) {
            // The previous server needs a moment to let go of the port.
            let mut waits = if replaced { 50 } else { 0 };
            while waits > 0 && listening(port).await {
                waits -= 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            // Otherwise it would be waited for forever on the wrong port.
            let other = setting(&ep.start, &["--port"], "PORT").filter(|p| *p != port.to_string());
            if let Some(other) = other {
                let text = format!(
                    "Der Startbefehl wählt Port {other}, die Adresse ist aber {}",
                    ep.url
                );
                ep.start.clear();
                return Err(Failure {
                    text,
                    absent: false,
                });
            }
            if !listening(port).await {
                let started = self.start(&ep.start);
                *server = Some(started.map_err(|text| {
                    ep.start.clear();
                    Failure {
                        text,
                        absent: false,
                    }
                })?);
            }
        }

        let mut told = false;
        loop {
            // Asking first is faster than a failed request on Windows.
            let answers = match port {
                Some(port) => listening(port).await,
                None => true,
            };
            let text = if !answers {
                format!("Kein Modellserver unter {} erreichbar", ep.url)
            } else if is_loading(&ep.url).await {
                "Der Modellserver lädt noch sein Modell".into()
            } else {
                match Model::connect(fill(ep.clone()).await, self.slots.clone()).await {
                    Ok(model) => {
                        if let Some(own) = server.as_mut() {
                            own.answered = true;
                        }
                        return Ok(model);
                    }
                    Err(e) => e.to_string(),
                }
            };
            let Some(own) = server.as_mut() else {
                let absent = !answers;
                return Err(Failure { text, absent });
            };
            if let Some(status) = own.ended() {
                *server = None;
                ep.start.clear();
                return Err(Failure {
                    text: self.obituary(status),
                    absent: false,
                });
            }
            if !told {
                told = true;
                loading();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    fn start(&self, command: &[String]) -> Result<Server, String> {
        let log = self.log().and_then(|path| {
            std::fs::create_dir_all(path.parent()?).ok()?;
            std::fs::File::create(path).ok()
        });
        let output = || {
            let log = log.as_ref().and_then(|file| file.try_clone().ok());
            log.map_or_else(Stdio::null, Stdio::from)
        };
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..])
            .stdin(Stdio::null())
            .stdout(output())
            .stderr(output())
            .kill_on_drop(true);
        // Apart from the terminal, so that Ctrl+C there does not reach it.
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(NO_WINDOW);
        let child = cmd
            .spawn()
            .map_err(|e| format!("{} lässt sich nicht starten: {e}", command[0]))?;
        let tree = Tree::new(&child);
        tree.bind();
        Ok(Server {
            command: command.to_vec(),
            child,
            _tree: tree,
            answered: false,
        })
    }

    /// Says why a server ended, with the last errors from its log.
    fn obituary(&self, status: ExitStatus) -> String {
        let mut text = format!("llama.cpp hat sich beim Start beendet ({status})");
        let Some(path) = self.log() else { return text };
        let log = std::fs::read(&path).unwrap_or_default();
        let log = String::from_utf8_lossy(&log);
        let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
        let is_error = |l: &&str| l.contains(" E ") || l.contains("error");
        let errors: Vec<&str> = lines.iter().copied().filter(is_error).collect();
        let shown = if errors.is_empty() { lines } else { errors };
        for line in &shown[shown.len().saturating_sub(5)..] {
            text += &format!("\n{line}");
        }
        text + &format!("\nProtokoll: {}", path.display())
    }
}

/// Keeps a program from opening a console window or using ours.
#[cfg(windows)]
pub const NO_WINDOW: u32 = 0x0800_0000;

fn address(port: u16) -> String {
    format!("http://127.0.0.1:{port}/v1")
}

async fn listening(port: u16) -> bool {
    for host in ["127.0.0.1", "::1"] {
        // Windows takes seconds to report a closed port.
        let attempt = TcpStream::connect((host, port));
        let limit = Duration::from_millis(300);
        if let Ok(Ok(_)) = tokio::time::timeout(limit, attempt).await {
            return true;
        }
    }
    false
}

async fn status(url: &str) -> Option<u16> {
    let request = reqwest::Client::new().get(url);
    let response = request.timeout(Duration::from_secs(2)).send().await;
    Some(response.ok()?.status().as_u16())
}

/// The address of a server that already runs: on the usual ports, or where
/// a llama.cpp of this user says it listens. Looking at the processes takes
/// longer, so the usual ports come first.
async fn find() -> Option<String> {
    for port in PORTS {
        if let Some(url) = answering(port).await {
            return Some(url);
        }
    }
    let chosen = || processes().iter().filter_map(|c| port_of(c)).collect();
    let chosen: Vec<u16> = tokio::task::spawn_blocking(chosen).await.ok()?;
    for port in chosen {
        if let Some(url) = answering(port).await {
            return Some(url);
        }
    }
    None
}

/// The address for a port on which a model server answers.
async fn answering(port: u16) -> Option<String> {
    let url = address(port);
    let answers =
        listening(port).await && matches!(status(&format!("{url}/models")).await, Some(200 | 503));
    answers.then_some(url)
}

/// The port a command of llama.cpp chooses, if it chooses one.
fn port_of(command: &[String]) -> Option<u16> {
    setting(command, &["--port"], "PORT")?.parse().ok()
}

/// The address of the server without the part for the OpenAI API.
fn base(url: &str) -> &str {
    url.trim_end_matches('/').trim_end_matches("/v1")
}

/// While llama.cpp loads a model, some versions already list it, without its
/// context size. The health check tells the truth.
async fn is_loading(url: &str) -> bool {
    status(&format!("{}/health", base(url))).await == Some(503)
}

/// llama.cpp answers every request with 503 while it loads its model: the
/// server is not there yet rather than failing.
pub fn is_loading_reply(status: u16, text: &str) -> bool {
    status == 503 && text.contains("Loading model")
}

/// What llama.cpp says about its slots.
struct Props {
    slots: usize,
    /// The context window each slot reports.
    context: usize,
}

/// Asks llama.cpp about its slots. Without an answer, there is one.
async fn props(ep: &Endpoint) -> Props {
    let answer = async {
        let mut request = reqwest::Client::new().get(format!("{}/props", base(&ep.url)));
        if !ep.api_key.is_empty() {
            request = request.bearer_auth(&ep.api_key);
        }
        let response = request.timeout(Duration::from_secs(2)).send().await.ok()?;
        response.error_for_status().ok()?.json::<Value>().await.ok()
    };
    let props = answer.await.unwrap_or_default();
    let count = |v: &Value| v.as_u64().map_or(0, |n| n as usize);
    Props {
        slots: count(&props["total_slots"]).max(1),
        context: count(&props["default_generation_settings"]["n_ctx"]),
    }
}

/// Whether the slots share one context, as with `--kv-unified`. Each then
/// reports all of it, which only the `-c` of the command tells apart from
/// a large context of its own.
fn shares_context(command: &[String], props: &Props) -> bool {
    let size = setting(command, &["-c", "--ctx-size"], "CTX_SIZE");
    props.slots > 1 && size.and_then(|s| s.parse().ok()) == Some(props.context)
}

/// Fills in what the config leaves open about the slots: how many, and
/// the share of the context for each if they share one.
async fn fill(mut ep: Endpoint) -> Endpoint {
    if ep.slots > 0 && ep.context > 0 {
        return ep;
    }
    let props = props(&ep).await;
    if ep.slots == 0 {
        ep.slots = props.slots;
    }
    if ep.context == 0 && props.slots > 1 {
        // Without a command of its own, that of the running server tells,
        // so that the same server always gets the same context.
        let command = match local_port(&ep.url).filter(|_| ep.start.is_empty()) {
            Some(port) => {
                let running = tokio::task::spawn_blocking(move || running(port));
                running.await.ok().flatten().unwrap_or_default()
            }
            None => ep.start.clone(),
        };
        if shares_context(&command, &props) {
            ep.pool = props.context;
            ep.context = props.context / props.slots;
        }
    }
    ep
}

/// The value of an option in a command.
fn option<'a>(command: &'a [String], names: &[&str]) -> Option<&'a str> {
    let place = command.iter().position(|a| names.contains(&a.as_str()))?;
    command.get(place + 1).map(String::as_str)
}

/// The name of the model a command starts, if it says so.
pub fn model_in(command: &[String]) -> Option<&str> {
    option(command, &["-m", "--model"]).map(title)
}

/// A model file without folder, ending and part number. Other names stay.
pub fn title(name: &str) -> &str {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match file.strip_suffix(".gguf") {
        Some(stem) => stem.split("-00001-of-").next().unwrap_or(stem),
        None => name,
    }
}

/// The command of the llama.cpp server that listens on a port, exactly as
/// the user has started it.
pub fn running(port: u16) -> Option<Vec<String>> {
    processes().into_iter().find(|c| serves(c, port))
}

fn serves(command: &[String], port: u16) -> bool {
    match port_of(command) {
        Some(chosen) => chosen == port,
        None => PORTS.contains(&port),
    }
}

/// A setting of llama.cpp in a command, as an option or in its variable.
fn setting<'a>(command: &'a [String], names: &[&str], variable: &str) -> Option<&'a str> {
    let variable = format!("LLAMA_ARG_{variable}=");
    let mut arguments = command.iter();
    let set = arguments.find_map(|a| a.strip_prefix(&variable));
    option(command, names).or(set)
}

fn is_llama(program: &Path) -> bool {
    let name = program.file_stem().unwrap_or_default();
    name == "llama-server" || name == "llama"
}

/// Commands of all llama.cpp processes of this user, including the folder
/// and the variables they depend on.
#[cfg(unix)]
fn processes() -> Vec<Vec<String>> {
    let list = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    list.filter_map(|entry| command_of(&entry.path())).collect()
}

#[cfg(unix)]
fn command_of(process: &Path) -> Option<Vec<String>> {
    // Readable only for processes of the same user. A program that exists
    // only inside a container cannot be started from here.
    let program = std::fs::read_link(process.join("exe")).ok()?;
    if !is_llama(&program) || !program.is_file() {
        return None;
    }
    let folder = std::fs::read_link(process.join("cwd")).ok()?;
    let strings = |name: &str| -> Option<Vec<String>> {
        let bytes = std::fs::read(process.join(name)).ok()?;
        let text = String::from_utf8(bytes).ok()?;
        Some(text.split_terminator('\0').map(String::from).collect())
    };
    let matters = |variable: &String| {
        let prefixes = [
            "LLAMA_",
            "GGML_",
            "CUDA_",
            "HIP_",
            "ROCR_",
            "HSA_",
            "LD_LIBRARY_PATH=",
        ];
        prefixes.iter().any(|p| variable.starts_with(p))
    };
    let mut command = vec!["env".to_string(), "-C".into(), folder.to_str()?.into()];
    command.extend(strings("environ")?.into_iter().filter(matters));
    command.push(program.to_str()?.into());
    command.extend(strings("cmdline")?.into_iter().skip(1));
    Some(command)
}

#[cfg(windows)]
fn processes() -> Vec<Vec<String>> {
    use std::os::windows::process::CommandExt;
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
        Get-CimInstance Win32_Process -Filter \"Name='llama-server.exe' or Name='llama.exe'\" | \
        ForEach-Object { \"$($_.ExecutablePath)|$($_.CommandLine)\" }";
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .creation_flags(NO_WINDOW)
        .output();
    let output = output.map(|o| o.stdout).unwrap_or_default();
    let lines = String::from_utf8_lossy(&output);
    lines.lines().filter_map(command_of).collect()
}

/// Reads `program|command line`. The folder of a process is unknown on
/// Windows, so a command with relative files cannot be repeated.
#[cfg(windows)]
fn command_of(line: &str) -> Option<Vec<String>> {
    let (program, line) = line.trim_start_matches('\u{feff}').split_once('|')?;
    let mut command = split(line);
    *command.first_mut()? = program.to_string();
    let is_relative = |a: &String| {
        let file = [".gguf", ".jinja", ".ini"].iter().any(|e| a.ends_with(e));
        file && !a.contains(":\\") && !a.contains(":/") && !a.starts_with("\\\\")
    };
    let usable = is_llama(Path::new(program)) && !command.iter().any(is_relative);
    usable.then_some(command)
}

/// Splits a command line by the rules of Windows programs.
#[cfg(any(windows, test))]
fn split(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part: Option<String> = None;
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' if !quoted => parts.extend(part.take()),
            '"' => {
                quoted = !quoted;
                part.get_or_insert_default();
            }
            '\\' => {
                let mut count = 1;
                while chars.next_if_eq(&'\\').is_some() {
                    count += 1;
                }
                let part = part.get_or_insert_default();
                // Backslashes are special only in front of a quote.
                if chars.peek() == Some(&'"') {
                    part.push_str(&"\\".repeat(count / 2));
                    if count % 2 == 1 {
                        part.extend(chars.next());
                    }
                } else {
                    part.push_str(&"\\".repeat(count));
                }
            }
            c => part.get_or_insert_default().push(c),
        }
    }
    parts.extend(part);
    parts
}

/// What a search on this computer has turned up.
#[derive(Default)]
pub struct Found {
    pub program: String,
    /// Empty if there is no program to run them with.
    pub models: Vec<PathBuf>,
    /// Where a new server can listen.
    pub url: String,
}

impl Found {
    /// The command for one of the models. How to spread it over graphics
    /// cards and memory is left to llama.cpp.
    pub fn command(&self, model: &Path) -> Vec<String> {
        let port = local_port(&self.url).unwrap_or(PORTS[0]).to_string();
        let model = model.to_string_lossy();
        #[rustfmt::skip]
        let command: [&str; 14] = [
            &self.program, "-m", &model, "--alias", title(&model),
            "--host", "127.0.0.1", "--port", &port,
            "-c", CONTEXT, "-np", "1", "--jinja",
        ];
        command.map(String::from).to_vec()
    }
}

/// Looks for llama.cpp and models in the usual places.
pub async fn search(url: &str) -> Found {
    let mut url = url.to_string();
    if url.is_empty() {
        let mut port = PORTS[0];
        while listening(port).await && port < PORTS[0] + 10 {
            port += 1;
        }
        url = address(port);
    }
    let searching = tokio::task::spawn_blocking(|| {
        let (program, models) = scan(&places());
        (on_path().or(program), models)
    });
    match searching.await {
        Ok((Some(program), models)) => Found {
            program: program.to_string_lossy().into_owned(),
            models,
            url,
        },
        _ => Found {
            url,
            ..Found::default()
        },
    }
}

const PROGRAM: &str = if cfg!(windows) {
    "llama-server.exe"
} else {
    "llama-server"
};

fn on_path() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(PROGRAM))
        .find(|file| file.is_file())
}

fn places() -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let home = home.map(PathBuf::from);
    let caches = [
        ".cache/llama.cpp",
        ".cache/huggingface/hub",
        ".lmstudio/models",
    ];
    let mut places: Vec<PathBuf> = home
        .iter()
        .flat_map(|h| caches.map(|c| h.join(c)))
        .collect();
    let roots: Vec<PathBuf> = if cfg!(windows) {
        ('C'..='Z').map(|d| format!("{d}:\\").into()).collect()
    } else {
        ["/", "/opt", "/srv"].map(PathBuf::from).to_vec()
    };
    for root in home.into_iter().chain(roots) {
        places.extend(["llama.cpp", "LlamaCpp", "models"].map(|name| root.join(name)));
    }
    places.retain(|p| p.is_dir());
    places
}

/// The newest server program and all models below some folders.
fn scan(places: &[PathBuf]) -> (Option<PathBuf>, Vec<PathBuf>) {
    let (mut programs, mut models) = (Vec::new(), Vec::new());
    let Some((first, others)) = places.split_first() else {
        return (None, models);
    };
    let mut walk = WalkBuilder::new(first);
    for place in others {
        walk.add(place);
    }
    walk.standard_filters(false)
        .follow_links(true)
        .max_depth(Some(5));
    for entry in walk.build().flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name == PROGRAM {
            programs.push(entry.into_path());
        } else if is_model(&name) {
            models.push(entry.into_path());
        }
    }
    let name = |path: &PathBuf| title(&path.to_string_lossy()).to_lowercase();
    models.sort_by_cached_key(name);
    models.dedup_by_key(|path| name(&*path));
    let age = |path: &PathBuf| path.metadata().and_then(|m| m.modified()).ok();
    (programs.into_iter().max_by_key(age), models)
}

/// Leaves out further parts of a model and files that only go with one.
fn is_model(name: &str) -> bool {
    name.ends_with(".gguf")
        && (!name.contains("-of-") || name.contains("-00001-of-"))
        && !name.contains("mmproj")
        && !name.starts_with("mtp-")
        && !name.starts_with("ggml-vocab")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fake;
    use crate::tools::temp_project;
    use tokio::sync::Notify;
    use tokio::task::JoinHandle;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn names_models_by_their_file() {
        assert_eq!(
            title("E:\\m\\Qwen4-35B-Q4-00001-of-00003.gguf"),
            "Qwen4-35B-Q4"
        );
        assert_eq!(title("/m/a.gguf"), "a");
        assert_eq!(title("org/model"), "org/model");
        assert_eq!(model_in(&strings(&["x", "-m", "/m/a.gguf"])), Some("a"));
        assert_eq!(model_in(&strings(&["x", "-m"])), None);
    }

    #[test]
    fn recognizes_the_server_on_a_port() {
        let explicit = strings(&["llama-server", "--port", "81"]);
        assert!(serves(&explicit, 81) && !serves(&explicit, 8080));
        let variable = strings(&["env", "LLAMA_ARG_PORT=81", "llama-server"]);
        assert!(serves(&variable, 81) && !serves(&variable, 8080));
        let default = strings(&["llama-server"]);
        assert!(serves(&default, 8080) && serves(&default, 9931) && !serves(&default, 81));
        // Where to look for a server that is on none of the usual ports.
        assert_eq!(port_of(&explicit), Some(81));
        assert_eq!(port_of(&variable), Some(81));
        assert_eq!(port_of(&default), None);
    }

    #[test]
    fn repeats_windows_command_lines() {
        assert_eq!(
            split(r#""C:\a b\x.exe"  -m "C:\m\\" "" "b c\"d" e\f"#),
            [r"C:\a b\x.exe", "-m", r"C:\m\", "", r#"b c"d"#, r"e\f"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn skips_processes_it_cannot_repeat() {
        let line = r#"C:\l\llama-server.exe|llama-server -m "D:\my models\a.gguf" -c 9"#;
        assert_eq!(
            command_of(line).unwrap(),
            [
                r"C:\l\llama-server.exe",
                "-m",
                r"D:\my models\a.gguf",
                "-c",
                "9"
            ]
        );
        assert!(command_of(r"C:\l\llama-server.exe|x -m a.gguf").is_none());
        assert!(command_of(r"|llama-server -m C:\a.gguf").is_none());
    }

    #[test]
    fn finds_programs_and_models() {
        let dir = temp_project("scan");
        std::fs::create_dir_all(dir.join("build/bin")).unwrap();
        for file in [
            "build/bin/llama-server",
            "build/bin/llama-server.exe",
            "B-Q4-00001-of-00002.gguf",
            "B-Q4-00002-of-00002.gguf",
            "a.gguf",
            "build/a.gguf",
            "a-mmproj-BF16.gguf",
            "mtp-a.gguf",
            "ggml-vocab-x.gguf",
            "readme.md",
        ] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        let (program, models) = scan(std::slice::from_ref(&dir));
        assert!(program.unwrap().ends_with(PROGRAM));
        let names: Vec<String> = models
            .iter()
            .map(|m| title(&m.to_string_lossy()).to_string())
            .collect();
        assert_eq!(names, ["a", "B-Q4"]);
        assert_eq!(scan(&[]), (None, Vec::new()));
    }

    /// Answers one request with a status and a body; returns the address
    /// and, once known, the path that was asked for.
    async fn answering(status: &'static str, body: String) -> (String, JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let asked = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (path, _) = fake::read(&mut sock).await.unwrap();
            fake::answer(sock, status, &body).await;
            path
        });
        (url, asked)
    }

    #[tokio::test]
    async fn asks_llama_cpp_for_its_slots() {
        let body = r#"{"total_slots":3,"default_generation_settings":{"n_ctx":8192}}"#;
        let (url, asked) = answering("200 OK", body.into()).await;
        let found = props(&Endpoint::new(url)).await;
        assert_eq!((found.slots, found.context), (3, 8192));
        assert_eq!(asked.await.unwrap(), "/props");

        let (url, _) = answering("404 Not Found", String::new()).await;
        assert_eq!(props(&Endpoint::new(url)).await.slots, 1);
    }

    #[test]
    fn sees_slots_that_share_their_context() {
        let props = |slots, context| Props { slots, context };
        // As llama.cpp reports `-np 2 -c 65536`, with and without `--kv-unified`.
        let command = strings(&["llama-server", "-c", "65536", "-np", "2", "--kv-unified"]);
        assert!(shares_context(&command, &props(2, 65536)));
        assert!(!shares_context(&command, &props(2, 32768)));
        assert!(!shares_context(&command, &props(1, 65536)));
        // Without `-np`, llama.cpp chooses 4 slots that share the context.
        let variable = strings(&["env", "LLAMA_ARG_CTX_SIZE=65536", "llama-server"]);
        assert!(shares_context(&variable, &props(4, 65536)));
        let unknown = strings(&["llama-server"]);
        assert!(!shares_context(&unknown, &props(4, 65536)));
    }

    /// A port nobody listens on. One that was just free would not do: while
    /// other tests start programs, those inherit it for a moment.
    const CLOSED: u16 = 1;

    #[tokio::test]
    async fn reports_why_a_server_did_not_start() {
        let dir = temp_project("obituary");
        let host = Host::new(Some(dir.clone()));
        let mut ep = Endpoint::new(address(CLOSED));
        let absent = host.connect(&mut ep, &|| {}).await.err().unwrap();
        assert!(absent.absent, "{}", absent.text);

        ep.start = strings(if cfg!(windows) {
            &["cmd", "/C", "echo loading& echo error: no memory& exit 3"]
        } else {
            &["sh", "-c", "echo loading; echo error: no memory; exit 3"]
        });
        let failed = host.connect(&mut ep, &|| {}).await.err().unwrap();
        assert!(!failed.absent);
        assert!(
            failed.text.contains("\nerror: no memory"),
            "{}",
            failed.text
        );
        assert!(!failed.text.contains("\nloading"), "{}", failed.text);
        assert!(ep.start.is_empty() && !host.is_running());

        ep.start = strings(&["agento-does-not-exist"]);
        let missing = host.connect(&mut ep, &|| {}).await.err().unwrap();
        assert!(missing.text.contains("lässt sich nicht starten"));
    }

    #[tokio::test]
    async fn starts_a_server_again_that_was_killed() {
        let host = Host::new(None);
        let mut ep = Endpoint::new(address(CLOSED));
        ep.start = strings(if cfg!(windows) {
            &["ping", "-n", "30", "127.0.0.1"]
        } else {
            &["sleep", "30"]
        });
        // Right after a kill the process may still be there, but no longer
        // listens.
        let mut killed = host.start(&ep.start).unwrap();
        killed.answered = true;
        let before = killed.child.id();
        *host.server.lock().await = Some(killed);

        let loading = Notify::new();
        let told = || loading.notify_one();
        tokio::select! {
            _ = host.connect(&mut ep, &told) => panic!("nothing listens"),
            () = loading.notified() => {}
        }
        let server = host.server.lock().await;
        let now = server.as_ref().and_then(|s| s.child.id());
        assert!(now.is_some() && now != before, "{now:?}");
        assert!(!ep.start.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn repeats_a_running_server() {
        // A copy of the shell plays the server.
        let dir = temp_project("running");
        let program = dir.join("llama-server");
        // Copied by another process: one that a test starts at this moment
        // could inherit the open file, which then cannot run.
        let mut copy = std::process::Command::new("cp");
        copy.arg("/bin/sh").arg(&program).status().unwrap();
        let port = CLOSED.to_string();
        let mut child = std::process::Command::new(&program)
            .args(["-c", "read line", "--port", &port])
            .current_dir(&dir)
            .env("CUDA_VISIBLE_DEVICES", "1")
            .env("SECRET", "x")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        // Its arguments are visible a moment after it has started.
        let command = (0..100).find_map(|_| {
            std::thread::sleep(Duration::from_millis(5));
            running(CLOSED)
        });
        child.kill().unwrap();
        child.wait().unwrap();
        let command = command.unwrap();
        let dir = dir.to_str().unwrap();
        assert_eq!(command[..3], ["env", "-C", dir]);
        assert!(command.contains(&"CUDA_VISIBLE_DEVICES=1".to_string()));
        assert!(!command.contains(&"SECRET=x".to_string()));
        let program = program.to_str().unwrap();
        let end = [program, "-c", "read line", "--port", &port];
        assert_eq!(command[command.len() - 5..], end);
    }
}
