//! Runs shell commands in a container that sees nothing but the project.
//!
//! The container's main program only waits for the end of its input, and that
//! is tied to Agento. However Agento ends, the container ends with it.

use crate::config::{self, Isolation, Runtime};
use crate::workspace;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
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

/// Keeps build results and packages out of the project, where those for
/// Linux would get in the way of those for Windows, and lets installed
/// programs end up in one folder.
const ENV: [(&str, &str); 11] = [
    ("HOME", "/var/tmp/home"),
    ("LANG", "C.UTF-8"),
    ("CARGO_HOME", "/var/tmp/home/.cargo"),
    ("CARGO_INSTALL_ROOT", "/var/tmp/home/.local"),
    ("CARGO_TARGET_DIR", "/var/tmp/target"),
    ("GOPATH", "/var/tmp/home/go"),
    ("GOBIN", "/var/tmp/home/.local/bin"),
    ("npm_config_prefix", "/var/tmp/home/.local"),
    ("npm_config_update_notifier", "false"),
    ("PYTHONPYCACHEPREFIX", "/var/tmp/pycache"),
    ("PIP_DISABLE_PIP_VERSION_CHECK", "1"),
];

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
    /// Agento has started the virtual machine that Podman needs on Windows.
    machine: AtomicBool,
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
            Some(Runtime::None) => return Ok(None),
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
            machine: AtomicBool::new(false),
        }))
    }

    /// Takes the place of another sandbox, which is closed afterwards.
    pub fn replace(&self, old: &Sandbox) {
        let machine = old.machine.swap(false, Ordering::Relaxed);
        self.machine.store(machine, Ordering::Relaxed);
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
            self.fetch(&report).await?;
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
                self.machine.store(true, Ordering::Relaxed);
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
        add("--tmpfs", "/tmp".into());
        add("--mount", bind(&self.work, ROOT));
        // One per project, so that projects cannot get at each other.
        let volume = workspace::name_of(&self.project);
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
        add("--workdir", ROOT.into());
        for (name, value) in ENV {
            add("--env", format!("{name}={value}"));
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
        let output = self.command().args(args).output().await;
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

    /// Ends the container, and the virtual machine if nobody else uses it.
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
        let git = self.project.join(".git");
        if is_absent(&git) {
            let _ = std::fs::remove_dir(git);
        }
        if self.machine.swap(false, Ordering::Relaxed) {
            let others = self.call(&["ps", "-q"]).await;
            if others.is_ok_and(|names| names.trim().is_empty()) {
                let mut cmd = self.command();
                cmd.args(["machine", "stop"]).kill_on_drop(false);
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
                let _ = cmd.spawn();
            }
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
            machine: AtomicBool::new(false),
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

        sandbox.work = sandbox.project.join("copy");
        let options = sandbox.options("a").join(" ");
        let project = format!("source={}\"", sandbox.project.display());
        assert!(!options.contains(&project), "{options}");
    }

    /// Needs a container runtime, named in `AGENTO_TEST_RUNTIME`.
    #[tokio::test]
    #[ignore]
    async fn the_container_ends_with_agento() {
        let wanted = Isolation {
            runtime: match std::env::var("AGENTO_TEST_RUNTIME").as_deref() {
                Ok("docker") => Some(Runtime::Docker),
                _ => Some(Runtime::Podman),
            },
            image: std::env::var("AGENTO_TEST_IMAGE").ok(),
            network: None,
        };
        let root = temp_project("sandbox-killed");
        let sandbox = Sandbox::find(&root, &root, &wanted).unwrap().unwrap();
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
