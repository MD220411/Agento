//! Runs shell commands in a container that sees nothing but the project,
//! or, where there is no program for containers, behind a `Fence`.
//!
//! The container's main program only waits for the end of its input, and that
//! is tied to Agento. However Agento ends, the container ends with it.

use crate::config::{self, Isolation, Runtime};
use crate::workspace;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};

/// Where the project is inside the container.
pub const ROOT: &str = "/work";

/// Survives the container, unlike the rest, which is read-only anyway. In
/// this folder of the image everybody may write, and a new volume takes that
/// over, so it works for any user.
const CACHE: &str = "/var/tmp";

const WAIT: &str = r#"mkdir -p "$HOME/.local/bin" && echo ready && while read -r _; do :; done"#;

const RUN: &str = r#"export PATH="$HOME/.local/bin:$PATH"; shell=bash
command -v bash >/dev/null || shell=sh
exec "$shell" -c "$1""#;

/// Images by a file in the project. They all share their base, and bring
/// Git, a C compiler, make and curl.
const IMAGES: [(&str, &str); 3] = [
    ("Cargo.toml", "docker.io/library/rust:1"),
    ("go.mod", "docker.io/library/golang:1"),
    ("package.json", "docker.io/library/node:lts"),
];
const OTHER_IMAGE: &str = "docker.io/library/python:3";

/// Keeps packages out of the project, where those for Linux would get in the
/// way of those for Windows. Caches for downloads are made for use by several
/// at once, so all agents share them.
const ENV: [(&str, &str); 9] = [
    ("LANG", "C.UTF-8"),
    ("TMPDIR", "/tmp"),
    ("CARGO_HOME", "/var/tmp/home/.cargo"),
    ("GOPATH", "/var/tmp/home/go"),
    ("GOCACHE", "/var/tmp/home/.cache/go-build"),
    ("PIP_CACHE_DIR", "/var/tmp/home/.cache/pip"),
    ("npm_config_cache", "/var/tmp/home/.npm"),
    ("npm_config_update_notifier", "false"),
    ("PIP_DISABLE_PIP_VERSION_CHECK", "1"),
];

/// Build results and installed programs, in the agent's own folder of the
/// volume. Builds at the same time would otherwise wait for each other or
/// test what another copy has built, and installations would write into the
/// same folder. Programs end up in `$HOME/.local/bin`, where `RUN` looks.
const AGENT_ENV: [(&str, &str); 6] = [
    ("HOME", ""),
    ("CARGO_TARGET_DIR", "/target"),
    ("PYTHONPYCACHEPREFIX", "/pycache"),
    ("CARGO_INSTALL_ROOT", "/.local"),
    ("npm_config_prefix", "/.local"),
    ("GOBIN", "/.local/bin"),
];

/// Steps that are needed once, and that fail or are done twice when several
/// sandboxes take them at once: starting the machine, fetching an image and
/// creating a volume. Holds the volumes that this process has created. Taken
/// after the lock of a sandbox's container, never before it.
static STARTING: tokio::sync::Mutex<BTreeSet<String>> =
    tokio::sync::Mutex::const_new(BTreeSet::new());

/// This process has started the virtual machine that Podman needs on
/// Windows, and stops it at the end.
static MACHINE: AtomicBool = AtomicBool::new(false);

/// What the human should know about the container.
#[derive(Clone, PartialEq, Debug)]
pub enum State {
    /// Takes time, and why.
    Busy(String),
    Ready,
    Failed,
}

pub struct Sandbox {
    program: PathBuf,
    docker: bool,
    project: PathBuf,
    /// What is visible as the project: itself or a copy.
    work: PathBuf,
    image: String,
    network: bool,
    state: Mutex<State>,
    container: tokio::sync::Mutex<Option<Container>>,
    /// Stops the commands of a cancelled call.
    cleaner: Mutex<Option<Child>>,
}

/// Dropping it ends the container.
struct Container {
    name: String,
    child: Child,
}

impl Sandbox {
    /// Nothing if it is switched off or there is no program for containers.
    pub fn find(project: &Path, work: &Path, wanted: &Isolation) -> config::Result<Option<Self>> {
        let (name, program) = match wanted.runtime {
            Some(Runtime::None | Runtime::Bwrap) => return Ok(None),
            Some(runtime) => {
                let name = match runtime {
                    Runtime::Docker => "docker",
                    _ => "podman",
                };
                let missing = || format!("{name} ist eingestellt, aber nicht installiert");
                (name, find_program(name).ok_or_else(missing)?)
            }
            None => {
                let mut known = ["podman", "docker"].into_iter();
                let found = known.find_map(|name| Some((name, find_program(name)?)));
                match found {
                    Some(found) => found,
                    None => return Ok(None),
                }
            }
        };
        let image = match &wanted.image {
            Some(image) => image.clone(),
            None => {
                let mut known = IMAGES.iter();
                let image = known.find(|(file, _)| project.join(file).is_file());
                image.map_or(OTHER_IMAGE, |(_, image)| image).to_string()
            }
        };
        // It may come from a foreign project and must not pass as an option.
        let is_odd = |c: char| c.is_whitespace() || c.is_control();
        if image.is_empty() || image.starts_with('-') || image.contains(is_odd) {
            return Err(format!("{image:?} ist kein gültiger Name für ein Image").into());
        }
        Ok(Some(Sandbox {
            program,
            docker: name == "docker",
            project: project.to_path_buf(),
            work: work.to_path_buf(),
            image,
            network: wanted.network.unwrap_or(false),
            state: Mutex::new(State::Busy("Container startet".into())),
            container: tokio::sync::Mutex::default(),
            cleaner: Mutex::default(),
        }))
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn has_network(&self) -> bool {
        self.network
    }

    pub fn image(&self) -> &str {
        self.image.rsplit('/').next().unwrap_or(&self.image)
    }

    /// Starts the container if it does not run, and returns its name.
    /// `report` is told what takes time.
    pub async fn prepare(&self, report: &(dyn Fn(&str) + Sync)) -> Result<String, String> {
        let mut slot = self.container.lock().await;
        if let Some(container) = slot.as_mut() {
            if matches!(container.child.try_wait(), Ok(None)) {
                return Ok(container.name.clone());
            }
        }
        *slot = None;
        let report = |text: &str| {
            *self.state.lock().unwrap() = State::Busy(text.into());
            report(text);
        };
        let started = async {
            self.set_up(&report).await?;
            report("Container startet");
            self.start().await
        };
        let started = started.await;
        *self.state.lock().unwrap() = match started {
            Ok(_) => State::Ready,
            Err(_) => State::Failed,
        };
        let container = started?;
        let name = container.name.clone();
        *slot = Some(container);
        Ok(name)
    }

    /// Takes the steps that are needed once, one sandbox after the other.
    /// The containers themselves start at the same time.
    async fn set_up(&self, report: &(dyn Fn(&str) + Sync)) -> Result<(), String> {
        let mut volumes = STARTING.lock().await;
        self.fetch(report).await?;
        let volume = self.volume();
        if !volumes.contains(&volume) {
            self.create(&volume).await?;
            volumes.insert(volume);
        }
        Ok(())
    }

    /// Creates the volume, which `run` would otherwise do on the side, where
    /// several at once can get in each other's way.
    async fn create(&self, volume: &str) -> Result<(), String> {
        // Docker returns an existing volume of that name as it is.
        let args: &[&str] = if self.docker {
            &["volume", "create", volume]
        } else {
            &["volume", "create", "--ignore", volume]
        };
        self.call(args).await.map(drop)
    }

    /// Makes sure that the image is there.
    async fn fetch(&self, report: &(dyn Fn(&str) + Sync)) -> Result<(), String> {
        let look = ["image", "inspect", "--format", "ok", &self.image];
        if self.call(&look).await.is_ok() {
            return Ok(());
        }
        if cfg!(windows) && !self.docker {
            let state = ["machine", "inspect", "--format", "{{.State}}"];
            let state = self.call(&state).await.map_err(|_| {
                "Podman ist noch nicht eingerichtet. Führe einmal `podman machine init` aus."
            })?;
            if state.trim() != "running" {
                report("Podman startet");
                self.call(&["machine", "start"]).await?;
                MACHINE.store(true, Ordering::Relaxed);
                if self.call(&look).await.is_ok() {
                    return Ok(());
                }
            }
        }
        report(&format!("lädt einmalig das Image {}", self.image()));
        self.call(&["pull", "-q", &self.image]).await?;
        Ok(())
    }

    async fn start(&self) -> Result<Container, String> {
        static COUNT: AtomicUsize = AtomicUsize::new(1);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("agento-{}-{count}", std::process::id());

        let mut cmd = self.command();
        cmd.args(self.options(&name)).stdin(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| self.failure(&e.to_string()))?;
        let mut line = String::new();
        if let Some(out) = child.stdout.take() {
            let mut out = BufReader::new(out);
            let limit = Duration::from_secs(60);
            let _ = tokio::time::timeout(limit, out.read_line(&mut line)).await;
        }
        if line.trim() != "ready" {
            let _ = child.start_kill();
            let mut text = String::new();
            if let Some(mut err) = child.stderr.take() {
                let limit = Duration::from_secs(2);
                let _ = tokio::time::timeout(limit, err.read_to_string(&mut text)).await;
            }
            return Err(self.failure(&text));
        }
        Ok(Container { name, child })
    }

    fn options(&self, name: &str) -> Vec<String> {
        let mut options: Vec<String> = ["run", "-i", "--rm", "--name", name, "--pull", "never"]
            .map(String::from)
            .to_vec();
        let mut add = |option: &str, value: String| {
            options.push(option.into());
            options.push(value);
        };
        add("--cap-drop", "all".into());
        add("--security-opt", "no-new-privileges".into());
        // SELinux would hide the project; the mounts are the limit here.
        add("--security-opt", "label=disable".into());
        if !self.network {
            add("--network", "none".into());
        }
        // Without this, Docker would create files that belong to root.
        // Podman maps the container's root to the user.
        add("--user", self.user());
        // Builds run programs from /tmp, which the default forbids.
        add("--tmpfs", "/tmp:rw,exec,mode=1777".into());
        add("--mount", bind(&self.work, ROOT));
        let volume = self.volume();
        add(
            "--mount",
            format!("type=volume,source={volume},target={CACHE}"),
        );
        // Git runs programs named in its folder, later and outside.
        let git = self.project.join(".git");
        if !is_absent(&git) {
            add("--mount", bind(&git, &format!("{ROOT}/.git")) + ",readonly");
        } else {
            add("--mount", format!("type=tmpfs,target={ROOT}/.git,readonly"));
        }
        // Projects with repositories inside are not copied.
        if self.work == self.project {
            for inner in workspace::repositories(&self.project) {
                let target = format!("{ROOT}/{}", inner.to_string_lossy().replace('\\', "/"));
                add(
                    "--mount",
                    bind(&self.project.join(inner), &target) + ",readonly",
                );
            }
        }
        add("--workdir", ROOT.into());
        for (name, value) in ENV {
            add("--env", format!("{name}={value}"));
        }
        let home = format!("{CACHE}/agents/{}", self.agent());
        for (name, place) in AGENT_ENV {
            add("--env", format!("{name}={home}{place}"));
        }
        let mut git = vec![("safe.directory", "*".to_string())];
        if cfg!(windows) {
            // Otherwise Git would see changes in every file with CRLF.
            let args = ["config", "--get", "core.autocrlf"];
            let mut cmd = std::process::Command::new("git");
            let output = cmd.args(args).current_dir(&self.project).output();
            let value = output.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
            if let Some(value) = value.ok().filter(|v| !v.is_empty()) {
                git.push(("core.autocrlf", value));
            }
        }
        add("--env", format!("GIT_CONFIG_COUNT={}", git.len()));
        for (i, (key, value)) in git.into_iter().enumerate() {
            add("--env", format!("GIT_CONFIG_KEY_{i}={key}"));
            add("--env", format!("GIT_CONFIG_VALUE_{i}={value}"));
        }
        add("--entrypoint", "sh".into());
        options.push("--read-only".into());
        options.push(self.image.clone());
        options.extend(["-c", WAIT].map(String::from));
        options
    }

    /// One per project, so that projects cannot get at each other.
    fn volume(&self) -> String {
        workspace::name_of(&self.project)
    }

    /// The agent's folder in the volume: the number of the folder its copy
    /// is in, or `project` without a copy.
    fn agent(&self) -> String {
        let folder = self.work.parent().and_then(Path::file_name);
        let folder = folder
            .filter(|_| self.work != self.project)
            .unwrap_or_default();
        // It becomes part of paths in the options.
        let is_plain = |c: &char| c.is_ascii_alphanumeric() || "_-".contains(*c);
        let agent: String = folder.to_string_lossy().chars().filter(is_plain).collect();
        if agent.is_empty() {
            "project".into()
        } else {
            agent
        }
    }

    #[cfg(unix)]
    fn user(&self) -> String {
        use std::os::unix::fs::MetadataExt;
        match std::fs::metadata(&self.project) {
            Ok(owner) if self.docker => format!("{}:{}", owner.uid(), owner.gid()),
            _ => "0".into(),
        }
    }

    #[cfg(windows)]
    fn user(&self) -> String {
        "0".into()
    }

    /// The program, set up so that Ctrl+C in the terminal does not reach it.
    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(crate::server::NO_WINDOW);
        cmd
    }

    async fn call(&self, args: &[&str]) -> Result<String, String> {
        let output = self.command().args(args).output();
        // A runtime that hangs, as a stuck machine does, would hold up every
        // agent. Downloads and starting the machine take what they take.
        let output = if matches!(args, ["pull", ..] | ["machine", "start"]) {
            output.await
        } else {
            let output = tokio::time::timeout(Duration::from_secs(60), output).await;
            output.map_err(|_| self.failure("Keine Antwort nach 60 s"))?
        };
        let output = output.map_err(|e| self.failure(&e.to_string()))?;
        if !output.status.success() {
            return Err(self.failure(&String::from_utf8_lossy(&output.stderr)));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn failure(&self, text: &str) -> String {
        let name = if self.docker { "Docker" } else { "Podman" };
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let last = lines[lines.len().saturating_sub(3)..].join("\n");
        format!("{name} meldet einen Fehler\n{last}")
    }

    /// The CPUs and the memory in bytes that containers get: on Windows those
    /// of the WSL machine. Nothing if the runtime does not answer, for
    /// instance because its machine is not running yet.
    pub async fn capacity(&self) -> Option<(usize, u64)> {
        // Older versions of Docker do not know `--format json`.
        let info = self.call(&["info", "--format", "{{json .}}"]);
        let info = tokio::time::timeout(Duration::from_secs(10), info).await;
        capacity(&info.ok()?.ok()?)
    }

    /// A command that runs a line of the model's in the container.
    pub async fn shell(&self, line: &str) -> Result<Command, String> {
        let name = self.prepare(&|_| {}).await?;
        // Otherwise it could stop the new command as well.
        let cleaner = self.cleaner.lock().unwrap().take();
        if let Some(mut cleaner) = cleaner {
            let _ = cleaner.wait().await;
        }
        let mut cmd = self.command();
        cmd.args(["exec", &name, "sh", "-c", RUN, "sh", line]);
        Ok(cmd)
    }

    /// Stops all commands in the container. Stopping the program that has
    /// started them is not enough.
    fn clean(&self) {
        // While the container is being started, it has no commands.
        let Ok(container) = self.container.try_lock() else {
            return;
        };
        let Some(container) = &*container else { return };
        let mut cmd = self.command();
        cmd.args(["exec", &container.name, "sh", "-c", "kill -KILL -1"]);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        *self.cleaner.lock().unwrap() = cmd.kill_on_drop(false).spawn().ok();
    }

    /// Ends the container. The virtual machine stays for the others.
    pub async fn close(&self) {
        // Whoever is starting it right now is about to be stopped as well.
        let limit = Duration::from_secs(1);
        let Ok(mut slot) = tokio::time::timeout(limit, self.container.lock()).await else {
            return;
        };
        if let Some(mut container) = slot.take() {
            drop(container.child.stdin.take());
            let limit = Duration::from_secs(3);
            let _ = tokio::time::timeout(limit, container.child.wait()).await;
        }
        // Left behind by the runtime as the place for its empty folder.
        let git = self.work.join(".git");
        if is_absent(&git) {
            let _ = std::fs::remove_dir(git);
        }
    }

    /// Stops the virtual machine if this process has started it and no
    /// container runs any more. Called when no sandbox is left: at the end,
    /// or when containers are switched off, because another sandbox may
    /// still need it before.
    pub async fn stop_machine(&self) {
        // Only Podman can stop its machine.
        if self.docker || !MACHINE.swap(false, Ordering::Relaxed) {
            return;
        }
        // Nobody may be starting it at the same time.
        let _starting = STARTING.lock().await;
        let others = self.call(&["ps", "-q"]).await;
        if others.is_ok_and(|names| names.trim().is_empty()) {
            let mut cmd = self.command();
            cmd.args(["machine", "stop"]).kill_on_drop(false);
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
            let _ = cmd.spawn();
        }
    }
}

/// Stops the commands in the container when dropped, as happens when the
/// user cancels.
pub struct Guard<'a>(Option<&'a Sandbox>);

impl<'a> Guard<'a> {
    pub fn new(sandbox: Option<&'a Sandbox>) -> Self {
        Guard(sandbox)
    }

    /// The command has ended. What it left running on purpose stays.
    pub fn release(&mut self) {
        self.0 = None;
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if let Some(sandbox) = self.0 {
            sandbox.clean();
        }
    }
}

/// Reads CPUs and memory from what `info` prints. Podman has them as
/// `host.cpus` and `host.memTotal`, Docker as `NCPU` and `MemTotal`, all in
/// bytes. Docker's names are from its documentation and not tried here.
fn capacity(info: &str) -> Option<(usize, u64)> {
    let info: serde_json::Value = serde_json::from_str(info).ok()?;
    let host = &info["host"];
    let cpus = host["cpus"].as_u64().or(info["NCPU"].as_u64());
    let memory = host["memTotal"].as_u64().or(info["MemTotal"].as_u64());
    // Zeros come from a runtime that could not ask its server.
    let (cpus, memory) = (cpus.filter(|&n| n > 0)?, memory.filter(|&n| n > 0)?);
    Some((usize::try_from(cpus).ok()?, memory))
}

/// The value is a line of CSV, where quotes allow any character in a path.
fn bind(source: &Path, target: &str) -> String {
    let source = source.display().to_string().replace('"', "\"\"");
    format!("type=bind,\"source={source}\",target={target}")
}

/// Whether there is no repository. An empty folder is not one.
fn is_absent(git: &Path) -> bool {
    match std::fs::read_dir(git) {
        Ok(mut entries) => entries.next().is_none(),
        // A file leads to a repository elsewhere.
        Err(_) => !git.exists(),
    }
}

/// Keeps commands apart from the rest of the computer without a container,
/// with Bubblewrap on Linux. They see the programs and files of the
/// computer, but write only where the agent works, do not get to the keys
/// of the user and reach no network unless that is allowed. This protects
/// less than a container, which shows nothing but the project.
#[derive(Clone)]
pub struct Fence {
    program: PathBuf,
    network: bool,
}

/// What every fenced command starts with. `/tmp` is its own, so that it
/// finds nothing other programs have left there.
const FENCE: &[&str] = &[
    "--ro-bind",
    "/",
    "/",
    "--dev",
    "/dev",
    "--proc",
    "/proc",
    "--tmpfs",
    "/tmp",
    "--unshare-pid",
    "--die-with-parent",
    // Without its own session it could type into the terminal of Agento.
    "--new-session",
];

/// Folders and files at home that hold keys and logins.
const SECRETS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config/gh",
    ".config/gcloud",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".cargo/credentials.toml",
];

/// Parts of the names of variables that hold keys and logins.
const SECRET_NAMES: &[&str] = &["TOKEN", "SECRET", "PASSWORD", "API_KEY", "SSH_AUTH_SOCK"];

impl Fence {
    /// Nothing if commands run in a container, if the user wants no
    /// protection, or if Bubblewrap is missing or not allowed to work here.
    pub fn find(wanted: &Isolation, contained: bool) -> Option<Fence> {
        let wants = matches!(wanted.runtime, None | Some(Runtime::Bwrap));
        if contained || !wants || !cfg!(target_os = "linux") {
            return None;
        }
        // Some systems install it but forbid what it needs, so try it.
        static USABLE: OnceLock<Option<PathBuf>> = OnceLock::new();
        let usable = USABLE.get_or_init(|| {
            let program = find_program("bwrap")?;
            let mut probe = std::process::Command::new(&program);
            probe.args(FENCE).args(["--unshare-net", "true"]);
            probe.stdin(Stdio::null()).stdout(Stdio::null());
            let works = probe.stderr(Stdio::null()).status();
            works
                .is_ok_and(|status| status.success())
                .then_some(program)
        });
        Some(Fence {
            program: usable.clone()?,
            network: wanted.network.unwrap_or(false),
        })
    }

    pub fn has_network(&self) -> bool {
        self.network
    }

    /// What Bubblewrap is told before the command: `root` and `scratch`
    /// can be written, the keys under `home` and the sockets of the user's
    /// other programs are hidden.
    fn args(&self, root: &Path, scratch: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
        let mut args: Vec<PathBuf> = FENCE.iter().map(PathBuf::from).collect();
        let mut add = |parts: &[&Path]| args.extend(parts.iter().map(PathBuf::from));
        if !self.network {
            add(&["--unshare-net".as_ref()]);
        }
        let secrets = SECRETS.iter().filter_map(|name| Some(home?.join(name)));
        // Through a socket, a command could have the user's other programs
        // act for it: the agent for keys, or the service for containers.
        let sockets = ["/run/user", "/run/docker.sock"].map(PathBuf::from);
        for path in secrets.chain(sockets) {
            // What is there may be a link, and hiding that would fail.
            let Ok(real) = std::fs::canonicalize(&path) else {
                continue;
            };
            match real.is_dir() {
                true => add(&["--tmpfs".as_ref(), &real]),
                false => add(&["--ro-bind".as_ref(), "/dev/null".as_ref(), &real]),
            }
        }
        for place in [Some(root), scratch].into_iter().flatten() {
            add(&["--bind".as_ref(), place, place]);
        }
        // As in a container: hooks and settings there would run later with
        // the rights of the user.
        let git = root.join(".git");
        if git.exists() {
            add(&["--ro-bind".as_ref(), &git, &git]);
        }
        add(&["--chdir".as_ref(), root]);
        args
    }

    /// A command that runs a line of the model's with `shell` behind the
    /// fence.
    pub fn shell(&self, shell: &Path, line: &str, root: &Path, scratch: Option<&Path>) -> Command {
        let mut cmd = Command::new(&self.program);
        // Own process group, so a timeout can stop everything it started.
        #[cfg(unix)]
        cmd.process_group(0);
        let home = std::env::var_os("HOME").map(PathBuf::from);
        cmd.args(self.args(root, scratch, home.as_deref()));
        cmd.arg("--").arg(shell).arg("-c").arg(line);
        cmd.env("TMPDIR", scratch.unwrap_or(Path::new("/tmp")));
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_uppercase();
            if SECRET_NAMES.iter().any(|part| upper.contains(part)) {
                cmd.env_remove(name);
            }
        }
        cmd
    }
}

fn find_program(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut places: Vec<PathBuf> = std::env::split_paths(&path).collect();
    // Terminals that were open during the installation do not know it yet.
    if let Some(programs) = std::env::var_os("ProgramFiles") {
        places.push(Path::new(&programs).join("RedHat").join("Podman"));
    }
    let mut files = places.into_iter().map(|dir| dir.join(&file));
    files.find(|path| path.is_absolute() && path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::temp_project;

    #[test]
    fn a_fence_lets_write_only_where_the_agent_works() {
        let home = temp_project("fence-args");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".netrc"), "login").unwrap();
        let root = home.join("copy");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let scratch = home.join("tmp");
        let fence = Fence {
            program: "bwrap".into(),
            network: false,
        };
        let args = fence.args(&root, Some(&scratch), Some(&home));
        let args: Vec<String> = args.iter().map(|arg| arg.display().to_string()).collect();
        let has = |part: &[&Path]| {
            let part: Vec<String> = part.iter().map(|arg| arg.display().to_string()).collect();
            args.windows(part.len()).any(|window| window == part)
        };
        let real = |path: PathBuf| std::fs::canonicalize(path).unwrap();
        assert!(args.starts_with(&["--ro-bind".to_string(), "/".into(), "/".into()]));
        assert!(has(&["--unshare-net".as_ref()]));
        assert!(has(&["--tmpfs".as_ref(), &real(home.join(".ssh"))]));
        let netrc = real(home.join(".netrc"));
        assert!(has(&["--ro-bind".as_ref(), "/dev/null".as_ref(), &netrc]));
        assert!(has(&["--bind".as_ref(), &root, &root]));
        assert!(has(&["--bind".as_ref(), &scratch, &scratch]));
        let git = root.join(".git");
        assert!(has(&["--ro-bind".as_ref(), &git, &git]));
        // Keys that are not there are not named: hiding them would fail.
        assert!(!args.iter().any(|arg| arg.contains(".gnupg")));
        // What can be written comes after what is hidden.
        let place = |name: &str| args.iter().position(|arg| arg == name).unwrap();
        assert!(place("--bind") > place("--tmpfs") && place("--chdir") > place("--bind"));

        let open = Fence {
            network: true,
            ..fence
        };
        let args = open.args(&root, None, None);
        assert!(!args.iter().any(|arg| arg.as_os_str() == "--unshare-net"));
    }

    #[test]
    fn a_fence_is_only_for_commands_without_a_container() {
        let wanted = |runtime| Isolation {
            runtime,
            ..Isolation::default()
        };
        assert!(Fence::find(&wanted(None), true).is_none());
        assert!(Fence::find(&wanted(Some(Runtime::None)), false).is_none());
        assert!(Fence::find(&wanted(Some(Runtime::Podman)), false).is_none());
    }

    /// Needs a Linux on which Bubblewrap works.
    #[tokio::test]
    #[ignore]
    async fn fenced_commands_write_only_where_the_agent_works() {
        let home = temp_project("fence-run");
        let (root, scratch) = (home.join("copy"), home.join("tmp"));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(home.join("outside.txt"), "old").unwrap();
        let wanted = Isolation {
            runtime: Some(Runtime::Bwrap),
            ..Isolation::default()
        };
        let fence = Fence::find(&wanted, false).expect("bwrap works here");
        // The home folder is outside of the fence's own `/tmp`. What is
        // written next to the copy lands there and not on the computer.
        let line = "pwd; echo in > in.txt; echo tmp > \"$TMPDIR/t.txt\"; \
            echo new > ../outside.txt; \
            touch \"$HOME/.agento-fence-test\" 2>/dev/null || echo home refused; \
            echo hook > .git/hook 2>/dev/null || echo git refused; \
            grep -c : /proc/net/dev";
        let mut cmd = fence.shell(Path::new("sh"), line, &root, Some(&scratch));
        let output = cmd.output().await.unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        assert!(text.starts_with(&root.display().to_string()), "{text}");
        assert!(
            text.contains("home refused") && text.contains("git refused"),
            "{text}"
        );
        assert_eq!(
            text.lines().last(),
            Some("1"),
            "no network but its own: {text}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("in.txt")).unwrap(),
            "in\n"
        );
        assert_eq!(
            std::fs::read_to_string(scratch.join("t.txt")).unwrap(),
            "tmp\n"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("outside.txt")).unwrap(),
            "old"
        );
    }

    fn sandbox(name: &str) -> Sandbox {
        let project = temp_project(name);
        Sandbox {
            program: "podman".into(),
            docker: false,
            work: project.clone(),
            project,
            image: OTHER_IMAGE.into(),
            network: false,
            state: Mutex::new(State::Ready),
            container: tokio::sync::Mutex::default(),
            cleaner: Mutex::default(),
        }
    }

    fn runtime() -> Isolation {
        Isolation {
            runtime: match std::env::var("AGENTO_TEST_RUNTIME").as_deref() {
                Ok("docker") => Some(Runtime::Docker),
                _ => Some(Runtime::Podman),
            },
            image: std::env::var("AGENTO_TEST_IMAGE").ok(),
            network: None,
        }
    }

    #[test]
    fn only_the_project_is_visible() {
        let mut sandbox = sandbox("sandbox-options");
        let options = sandbox.options("a").join(" ");
        assert_eq!(options.matches("type=bind").count(), 1, "{options}");
        assert!(options.contains("--network none"), "{options}");
        assert!(options.contains("target=/work/.git,readonly"), "{options}");
        assert!(options.contains("--read-only docker.io/library/python:3 -c"));

        std::fs::create_dir(sandbox.project.join(".git")).unwrap();
        std::fs::write(sandbox.project.join(".git/config"), "").unwrap();
        sandbox.network = true;
        let options = sandbox.options("a").join(" ");
        assert_eq!(options.matches("type=bind").count(), 2, "{options}");
        assert!(options.contains("target=/work/.git,readonly"), "{options}");
        assert!(!options.contains("--network"), "{options}");

        // Also repositories inside, even ignored ones, which Git runs as well.
        for inner in ["sub/.git", "ignored/lib/.git"] {
            std::fs::create_dir_all(sandbox.project.join(inner)).unwrap();
        }
        std::fs::write(sandbox.project.join(".gitignore"), "ignored/\n").unwrap();
        let options = sandbox.options("a").join(" ");
        assert_eq!(options.matches("type=bind").count(), 4, "{options}");
        assert!(
            options.contains("target=/work/sub/.git,readonly"),
            "{options}"
        );
        assert!(options.contains("target=/work/ignored/lib/.git,readonly"));

        sandbox.work = sandbox.project.join("copy");
        let options = sandbox.options("a").join(" ");
        let project = format!("source={}\"", sandbox.project.display());
        assert!(!options.contains(&project), "{options}");
        assert!(!options.contains("sub/.git"), "{options}");
    }

    #[test]
    fn every_copy_builds_in_its_own_folder() {
        let mut sandbox = sandbox("sandbox-agents");
        let home = temp_project("sandbox-agents-home");
        let mut volumes = BTreeSet::new();
        for (work, agent) in [
            (home.join("1").join("copy"), "1"),
            (home.join("2").join("copy"), "2"),
            (sandbox.project.clone(), "project"),
        ] {
            sandbox.work = work;
            let options = sandbox.options("a");
            let value = |name: &str| {
                let prefix = format!("{name}=");
                let mut values = options.iter().filter_map(|o| o.strip_prefix(&prefix));
                values.next().unwrap().to_string()
            };
            let folder = format!("/var/tmp/agents/{agent}");
            assert_eq!(value("CARGO_TARGET_DIR"), format!("{folder}/target"));
            assert_eq!(value("HOME"), folder);
            for (name, _) in AGENT_ENV {
                assert!(value(name).starts_with(&folder), "{name}");
            }
            // Caches for downloads are the same for everybody.
            for name in [
                "CARGO_HOME",
                "GOPATH",
                "GOCACHE",
                "PIP_CACHE_DIR",
                "npm_config_cache",
            ] {
                assert!(value(name).starts_with("/var/tmp/home/"), "{name}");
            }
            volumes.extend(options.into_iter().filter(|o| o.starts_with("type=volume")));
        }
        assert_eq!(volumes.len(), 1, "{volumes:?}");
    }

    /// Needs a container runtime, named in `AGENTO_TEST_RUNTIME`.
    #[tokio::test]
    #[ignore]
    async fn the_container_ends_with_agento() {
        let root = temp_project("sandbox-killed");
        let sandbox = Sandbox::find(&root, &root, &runtime()).unwrap().unwrap();
        let name = sandbox.prepare(&|_| {}).await.unwrap();
        assert_eq!(sandbox.state(), State::Ready);
        let list = ["ps", "--all", "--format", "{{.Names}}"];
        assert!(sandbox.call(&list).await.unwrap().contains(&name));

        // As if Agento had been killed together with its child processes.
        let mut container = sandbox.container.lock().await.take().unwrap();
        container.child.kill().await.unwrap();
        let mut tries = 0;
        while sandbox.call(&list).await.unwrap().contains(&name) {
            tries += 1;
            assert!(tries < 50, "{name} is still there");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        sandbox.close().await;
    }

    /// Needs a container runtime, like the test above.
    #[tokio::test]
    #[ignore]
    async fn copies_of_a_new_project_start_at_the_same_time() {
        let home = temp_project("sandbox-several");
        // A new path, and with it a volume that does not exist yet.
        let project = home.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let sandboxes = [1, 2, 3].map(|number| {
            let work = home.join(number.to_string()).join("copy");
            std::fs::create_dir_all(&work).unwrap();
            Sandbox::find(&project, &work, &runtime()).unwrap().unwrap()
        });
        let [a, b, c] = &sandboxes;
        let started = tokio::join!(a.prepare(&|_| {}), b.prepare(&|_| {}), c.prepare(&|_| {}));
        let names = [started.0, started.1, started.2].map(Result::unwrap);
        for sandbox in &sandboxes {
            assert_eq!(sandbox.state(), State::Ready);
        }

        tokio::join!(a.close(), b.close(), c.close());
        let list = ["ps", "--all", "--format", "{{.Names}}"];
        let list = a.call(&list).await.unwrap();
        // Other tests of this process may have containers of their own.
        let mut left = list
            .lines()
            .filter(|line| names.iter().any(|name| name == line));
        assert_eq!(left.next(), None);
        a.call(&["volume", "rm", &a.volume()]).await.unwrap();
    }

    #[test]
    fn the_runtime_tells_its_capacity() {
        // Shortened from Podman 5.8 under Windows, which reports its WSL machine.
        let podman = r#"{"host":{"arch":"amd64","cgroupVersion":"v2","cpus":16,
            "memFree":53664468992,"memTotal":54741549056,"os":"linux","swapTotal":0},
            "store":{"graphDriverName":"overlay"},"version":{"Version":"5.8.11"}}"#;
        assert_eq!(capacity(podman), Some((16, 54741549056)));
        let docker = r#"{"ID":"x","NCPU":8,"MemTotal":8232407040,"ServerVersion":"27.3.1"}"#;
        assert_eq!(capacity(docker), Some((8, 8232407040)));
        // Docker prints zeros when its daemon is not running.
        let failed = r#"{"NCPU":0,"MemTotal":0,"ServerErrors":["Cannot connect"]}"#;
        assert_eq!(capacity(failed), None);
        assert_eq!(capacity(""), None);
    }

    #[test]
    fn paths_are_quoted() {
        let mount = bind(Path::new("/a,b \"c\""), "/work");
        assert_eq!(mount, "type=bind,\"source=/a,b \"\"c\"\"\",target=/work");
    }

    #[test]
    fn the_project_decides_on_the_image() {
        let root = temp_project("sandbox-image");
        // Any existing program will do here.
        let image = |wanted: Option<&str>| {
            let wanted = Isolation {
                image: wanted.map(String::from),
                ..Isolation::default()
            };
            let found = Sandbox::find(&root, &root, &wanted)?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(found.map(|s| s.image().to_string()))
        };
        // Without a runtime on this computer there is nothing to find.
        if find_program("podman").or(find_program("docker")).is_none() {
            return;
        }
        assert_eq!(image(None).unwrap().unwrap(), "python:3");
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        assert_eq!(image(None).unwrap().unwrap(), "rust:1");
        assert_eq!(image(Some("a/b:2")).unwrap().unwrap(), "b:2");
        assert!(image(Some("--privileged")).is_err());
        assert!(image(Some("a b")).is_err());
    }
}
