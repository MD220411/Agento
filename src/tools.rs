use crate::config::{Isolation, Limits};
use crate::sandbox::{self, Fence, Guard, Sandbox};
use crate::scheduler::{Demand, Presence};
use crate::tree::Tree;
use ignore::WalkBuilder;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fmt::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{Semaphore, SemaphorePermit};

const MAX_MATCHES: usize = 50;
const MAX_SEARCH_FILE: u64 = 1_000_000;
/// Larger files are read with commands, in parts.
const MAX_READ_FILE: u64 = 20_000_000;

type ToolResult = Result<String, String>;

/// The tools an agent can call, bound to one directory.
pub struct Tools {
    project: PathBuf,
    /// Where the agent works: the project or a copy.
    root: Mutex<PathBuf>,
    /// Without one, shell commands run directly on this computer.
    sandbox: Mutex<Option<Arc<Sandbox>>>,
    /// What keeps commands without a container apart, if anything.
    fence: Mutex<Option<Fence>>,
    shell_timeout: u64,
    max_out: usize,
    /// Places for shell commands, shared by all agents of the process, so
    /// that builds at the same time do not slow each other down. Without
    /// it, commands never wait.
    queue: Option<Arc<Semaphore>>,
    /// How long commands have waited for a place, in total.
    waited: Mutex<Duration>,
    /// Where the agent counts as running or ready, if anywhere.
    demand: Option<Arc<Demand>>,
    /// The agent's folder for files that do not belong in the project.
    scratch: Mutex<Option<PathBuf>>,
    /// Paths in the project that the agent may not change.
    protected: Vec<String>,
    /// For a planner, which only looks.
    read_only: bool,
}

/// Whether a file, named relative to the project, is one of the protected
/// paths or lies in one of them.
fn is_protected(protected: &[String], file: &str) -> bool {
    let plain = |path: &str| {
        let path = path.trim().replace('\\', "/");
        let path = path.trim_start_matches("./").trim_end_matches('/');
        // Windows takes both spellings for the same file.
        if cfg!(windows) {
            path.to_lowercase()
        } else {
            path.to_string()
        }
    };
    let file = plain(file);
    let covers = |path: String| {
        let inside = file.strip_prefix(&path);
        !path.is_empty() && inside.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    protected.iter().map(|path| plain(path)).any(covers)
}

/// How many shell commands can run at once without slowing each other down
/// much: a quarter of the CPUs and of the memory in GiB that containers get,
/// from 1 to 8. Without an answer from the runtime, a quarter of the CPUs of
/// this computer, where commands then run.
pub async fn heavy(sandbox: Option<&Sandbox>) -> usize {
    let capacity = match sandbox {
        Some(sandbox) => sandbox.capacity().await,
        None => None,
    };
    match capacity {
        Some((cpus, memory)) => (cpus as u64 / 4).min((memory >> 30) / 4).clamp(1, 8) as usize,
        None => {
            let cpus = std::thread::available_parallelism().map_or(1, usize::from);
            (cpus / 4).max(1)
        }
    }
}

/// Tool list in OpenAI format. Kept short: it is part of every request.
fn definitions(shell: &str) -> Value {
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({ "type": "function", "function": {
            "name": name,
            "description": description,
            "parameters": { "type": "object", "properties": properties, "required": required },
        }})
    };
    let string = |d: &str| json!({ "type": "string", "description": d });
    let integer = |d: &str| json!({ "type": "integer", "description": d });
    json!([
        tool(
            "read",
            "Read a text file with line numbers.",
            json!({
                "path": string("File path relative to the project root"),
                "start": integer("First line, default 1"),
                "limit": integer("Number of lines, default 200"),
            }),
            &["path"],
        ),
        tool(
            "write",
            "Create a file or replace its whole content.",
            json!({
                "path": string("File path relative to the project root"),
                "content": string("Complete file content"),
            }),
            &["path", "content"],
        ),
        tool(
            "edit",
            "Replace text in an existing file. `old` must match exactly once.",
            json!({
                "path": string("File path relative to the project root"),
                "old": string("Exact text to replace"),
                "new": string("Replacement text"),
            }),
            &["path", "old", "new"],
        ),
        tool(
            "search",
            "Search file contents by regex. Returns path:line: text. Honors .gitignore.",
            json!({
                "pattern": string("Regular expression"),
                "path": string("Directory or file to search, default project root"),
                "names": { "type": "boolean", "description": "Match file paths instead of contents" },
            }),
            &["pattern"],
        ),
        tool(
            "shell",
            &format!(
                "Run a command with {shell}. Every command starts in a new shell in the project root: `cd` and variables do not carry over. Put scratch files in \"$TMPDIR\", not in the project. Returns exit code and output."
            ),
            json!({
                "command": string("Command line"),
                "timeout": integer("Seconds before the command is stopped"),
            }),
            &["command"],
        ),
        tool(
            "done",
            "End the task.",
            json!({
                "result": {
                    "type": "string",
                    "enum": ["done", "failed"],
                    "description": "`done` only if the task is complete, `failed` if it is not",
                },
                "summary": string("What you changed and how you verified it, or what is missing and why"),
            }),
            &["result", "summary"],
        ),
    ])
}

impl Tools {
    pub fn new(root: PathBuf, limits: &Limits, sandbox: Option<Arc<Sandbox>>) -> Self {
        Tools {
            project: root.clone(),
            root: Mutex::new(root),
            sandbox: Mutex::new(sandbox),
            fence: Mutex::default(),
            shell_timeout: limits.shell_timeout,
            max_out: limits.output_chars,
            queue: None,
            waited: Mutex::default(),
            demand: None,
            scratch: Mutex::default(),
            protected: limits.protected.clone(),
            read_only: false,
        }
    }

    /// Leaves only the tools that change nothing.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Lets shell commands wait for a place in the queue.
    pub fn queue(mut self, queue: Arc<Semaphore>) -> Self {
        self.queue = Some(queue);
        self
    }

    /// Counts the agent in the demand for the model while it works.
    pub fn track(mut self, demand: Arc<Demand>) -> Self {
        self.demand = Some(demand);
        self
    }

    /// The agent counts as running or ready until the guard is dropped.
    pub fn ready(&self) -> Option<Presence<'_>> {
        self.demand.as_deref().map(Demand::enter)
    }

    /// How long commands have waited for a place so far.
    pub fn waited(&self) -> Duration {
        *self.waited.lock().unwrap()
    }

    pub fn root(&self) -> PathBuf {
        self.root.lock().unwrap().clone()
    }

    pub fn set_root(&self, root: PathBuf) {
        *self.root.lock().unwrap() = root;
    }

    /// Whether the project protects anything.
    pub fn protects(&self) -> bool {
        !self.protected.is_empty()
    }

    /// Those of the files that the project protects. A command can change
    /// what `write` and `edit` refuse to.
    pub fn protected_among<'a>(&self, files: impl Iterator<Item = &'a str>) -> Vec<String> {
        let protected = files.filter(|file| is_protected(&self.protected, file));
        protected.map(String::from).collect()
    }

    /// What the project wants every agent to know, for the system prompt:
    /// the paths it protects and its `AGENTO.md`. Read from the project, so
    /// that an agent cannot change its own rules.
    pub fn project_rules(&self) -> String {
        let mut rules = String::new();
        if self.protects() {
            rules += "\n\nThis project protects these paths. You cannot change them; if the \
                task needs it, end with result `failed` and say so: ";
            rules += &self.protected.join(", ");
        }
        let own = std::fs::read_to_string(self.project.join("AGENTO.md")).unwrap_or_default();
        if !own.trim().is_empty() {
            rules += "\n\nRules of this project, from its AGENTO.md:\n";
            rules += &truncate(own.trim(), 6000);
        }
        rules
    }

    /// Where commands outside a container put their scratch files.
    pub fn set_scratch(&self, scratch: Option<PathBuf>) {
        *self.scratch.lock().unwrap() = scratch;
    }

    pub fn sandbox(&self) -> Option<Arc<Sandbox>> {
        self.sandbox.lock().unwrap().clone()
    }

    pub fn set_sandbox(&self, sandbox: Option<Arc<Sandbox>>) {
        *self.sandbox.lock().unwrap() = sandbox;
    }

    pub fn fence(&self) -> Option<Fence> {
        self.fence.lock().unwrap().clone()
    }

    /// Puts the protection for commands without a container into effect
    /// that these settings ask for and this computer has.
    pub fn fence_as(&self, wanted: &Isolation) {
        let contained = self.sandbox().is_some();
        *self.fence.lock().unwrap() = Fence::find(wanted, contained);
    }

    pub fn definitions(&self) -> Value {
        let all = self.all_definitions();
        if !self.read_only {
            return all;
        }
        let reads = |tool: &&Value| {
            let name = tool["function"]["name"].as_str();
            name.is_some_and(|name| matches!(name, "read" | "search" | "done"))
        };
        all.as_array()
            .into_iter()
            .flatten()
            .filter(reads)
            .cloned()
            .collect()
    }

    fn all_definitions(&self) -> Value {
        let Some(sandbox) = self.sandbox() else {
            let mut shell = shell().1.to_string();
            // In a copy of the project, as in a container.
            if self.root() != self.project {
                shell += " in a working copy of the project, where folders that Git ignores may be missing";
            }
            match self.fence() {
                Some(fence) if fence.has_network() => {
                    shell += ". Only the project and \"$TMPDIR\" can be written";
                }
                Some(_) => {
                    shell += ". Only the project and \"$TMPDIR\" can be written, and there is no network access (only the user can allow it, with `/network an`)";
                }
                None => {}
            }
            return definitions(&shell);
        };
        let network = if sandbox.has_network() {
            "with network access"
        } else {
            "without network access (only the user can allow it, with `/network an`)"
        };
        let image = sandbox.image();
        definitions(&format!(
            "bash in a Linux container, image {image}, {network}. There, .git is read-only, and folders that Git ignores may be missing"
        ))
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(self.root())
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn save(&self, path: &Path, name: &str, content: &str) -> Result<(), String> {
        // Checked again now that its folder exists, whatever that is called.
        if self.in_git(path) {
            return Err(format!("{name}: .git is read-only"));
        }
        std::fs::write(path, content).map_err(|e| format!("{name}: {e}"))
    }

    /// Never fails: errors come back as text so the model can correct itself.
    pub async fn run(&self, name: &str, args: &Result<Value, String>) -> String {
        self.run_with(name, args, &|_| {}).await
    }

    /// Like `run`; `waiting` is told with true when a command has to wait
    /// for a place, and with false once it has one. Only then, once the
    /// container is ready, is it known.
    pub async fn run_with(
        &self,
        name: &str,
        args: &Result<Value, String>,
        waiting: &(dyn Fn(bool) + Sync),
    ) -> String {
        let result = match (name, args) {
            (_, Err(e)) => Err(e.clone()),
            ("write" | "edit" | "shell", _) if self.read_only => {
                Err("you are planning: you can only read and search".into())
            }
            ("read", Ok(a)) => self.read(a),
            ("write", Ok(a)) => self.write(a),
            ("edit", Ok(a)) => self.edit(a),
            ("search", Ok(a)) => self.search(a),
            ("shell", Ok(a)) => self.shell(a, waiting).await,
            (other, Ok(_)) => Err(format!(
                "unknown tool '{other}'; available: read, write, edit, search, shell, done"
            )),
        };
        match result {
            Ok(out) => truncate(&out, self.max_out),
            Err(e) => format!("error: {e}"),
        }
    }

    /// Maps a model-supplied path into the project, rejecting escapes.
    fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let outside = || format!("path '{path}' is outside the project");
        // Commands in the container report its paths.
        let mut path = path;
        if self.sandbox().is_some() {
            let inner = path.strip_prefix(sandbox::ROOT);
            path = match inner {
                Some("") => ".",
                Some(inner) => inner.strip_prefix('/').unwrap_or(path),
                None => path,
            };
        }
        let path = Path::new(path);
        let root = self.root();
        let rel = if path.is_absolute() {
            let inner = path.strip_prefix(&root);
            inner
                .or_else(|_| path.strip_prefix(&self.project))
                .map_err(|_| outside())?
        } else {
            path
        };
        let mut out = root;
        let mut depth = 0;
        for part in rel.components() {
            match part {
                Component::Normal(p) => {
                    out.push(p);
                    depth += 1;
                }
                Component::CurDir => {}
                Component::ParentDir if depth > 0 => {
                    out.pop();
                    depth -= 1;
                }
                _ => return Err(outside()),
            }
        }
        if !self.is_inside(&out) {
            return Err(outside());
        }
        Ok(out)
    }

    /// Whether a path stays in the project when links are followed. A command
    /// in the container can create links to anywhere.
    fn is_inside(&self, path: &Path) -> bool {
        self.real(path).is_some()
    }

    /// Where the part of a path that exists leads, relative to the project,
    /// with links followed. None if it leads out of the project.
    fn real(&self, path: &Path) -> Option<PathBuf> {
        let mut existing = path;
        while existing.symlink_metadata().is_err() {
            existing = existing.parent()?;
        }
        let (path, root) = (
            existing.canonicalize().ok()?,
            self.root().canonicalize().ok()?,
        );
        path.strip_prefix(root).ok().map(Path::to_path_buf)
    }

    /// Whether a path is in Git's folder, by its name or where links lead.
    fn in_git(&self, path: &Path) -> bool {
        let root = self.root();
        let named = path.strip_prefix(&root).unwrap_or(path).to_path_buf();
        let real = self.real(path);
        [Some(named), real]
            .iter()
            .flatten()
            .any(|p| p.components().any(|c| is_git(c.as_os_str())))
    }

    /// Like `resolve`, for a file that is to be changed. Git runs programs
    /// that are named in its folder, so nothing may be changed there.
    fn writable(&self, name: &str) -> Result<PathBuf, String> {
        let path = self.resolve(name)?;
        if self.in_git(&path) {
            return Err(format!("{name}: .git is read-only"));
        }
        // By its name or where links lead, as with Git's folder.
        let real = self
            .real(&path)
            .map(|real| real.to_string_lossy().into_owned());
        let names = [Some(self.relative(&path)), real];
        let mut names = names.iter().flatten();
        if names.any(|name| is_protected(&self.protected, name)) {
            return Err(format!(
                "{name} is protected by the project and cannot be changed"
            ));
        }
        Ok(path)
    }

    fn read(&self, args: &Value) -> ToolResult {
        let name = text(args, "path")?;
        let path = self.resolve(name)?;
        if path.metadata().is_ok_and(|m| m.len() > MAX_READ_FILE) {
            return Err(format!(
                "{name} is too large; read parts with shell commands"
            ));
        }
        let content = std::fs::read_to_string(path).map_err(|e| format!("{name}: {e}"))?;
        let start = number(args, "start").unwrap_or(1).max(1) as usize;
        let limit = number(args, "limit").unwrap_or(200).max(1) as usize;
        let total = content.lines().count();
        // Only whole lines, and room for the note below: output that is cut
        // later loses its middle, and the model could not tell which lines.
        let room = self.max_out.saturating_sub(100);
        let mut out = String::new();
        let mut end = start - 1;
        for (i, line) in content.lines().enumerate().skip(start - 1).take(limit) {
            if !out.is_empty() && out.len() + line.len() > room {
                break;
            }
            let _ = writeln!(out, "{}\t{line}", i + 1);
            end = i + 1;
        }
        if end < total {
            let _ = writeln!(
                out,
                "[lines {start}-{end} of {total}; pass start={} to continue]",
                end + 1
            );
        } else if out.is_empty() {
            let _ = writeln!(out, "[no lines from {start}; the file has {total} lines]");
        }
        Ok(out)
    }

    fn write(&self, args: &Value) -> ToolResult {
        let name = text(args, "path")?;
        let mut content = text(args, "content")?.to_string();
        // Call markup swallows the final newline of a file.
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        let path = self.writable(name)?;
        // A file with CRLF keeps it, as with `edit`.
        let old = std::fs::read(&path).unwrap_or_default();
        if old.windows(2).any(|pair| pair == b"\r\n") && !content.contains("\r\n") {
            content = content.replace('\n', "\r\n");
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{name}: {e}"))?;
        }
        self.save(&path, name, &content)?;
        Ok(format!("wrote {name}"))
    }

    fn edit(&self, args: &Value) -> ToolResult {
        let name = text(args, "path")?;
        let (old, new) = (text(args, "old")?, text(args, "new")?);
        let path = self.writable(name)?;
        if old.is_empty() {
            return Err("`old` is empty; use `write` to create or replace a whole file".into());
        }
        let content = std::fs::read_to_string(&path).map_err(|e| format!("{name}: {e}"))?;
        // Models write LF; match against LF and restore CRLF afterwards.
        let crlf = content.contains("\r\n");
        let (old, new) = (old.replace("\r\n", "\n"), new.replace("\r\n", "\n"));
        let content = content.replace("\r\n", "\n");
        match content.matches(&old).count() {
            0 => {
                return Err(format!(
                    "`old` not found in {name}; read the file and copy the text exactly"
                ))
            }
            1 => {}
            n => {
                return Err(format!(
                    "`old` matches {n} times in {name}; add surrounding lines to make it unique"
                ))
            }
        }
        let mut updated = content.replacen(&old, &new, 1);
        if crlf {
            updated = updated.replace('\n', "\r\n");
        }
        self.save(&path, name, &updated)?;
        Ok(format!("edited {name}"))
    }

    fn search(&self, args: &Value) -> ToolResult {
        let re = Regex::new(text(args, "pattern")?).map_err(|e| format!("invalid regex: {e}"))?;
        let dir = self.resolve(args["path"].as_str().unwrap_or("."))?;
        let names = matches!(&args["names"], Value::Bool(true)) || args["names"] == "true";
        let mut out = String::new();
        let mut hits = 0;
        // Hidden files count, such as .github; .gitignore counts also where
        // a copy has no repository.
        let walk = WalkBuilder::new(&dir)
            .hidden(false)
            .require_git(false)
            .filter_entry(|entry| entry.file_name() != ".git")
            .sort_by_file_name(|a, b| a.cmp(b))
            .build();
        for entry in walk.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            let rel = self.relative(path);
            if names {
                if re.is_match(&rel) {
                    let _ = writeln!(out, "{rel}");
                    hits += 1;
                }
            } else {
                if !entry.metadata().is_ok_and(|m| m.len() <= MAX_SEARCH_FILE) {
                    continue;
                }
                // Unreadable or binary files are skipped.
                let Ok(content) = std::fs::read_to_string(path) else {
                    continue;
                };
                for (i, line) in content.lines().enumerate() {
                    if re.is_match(line) {
                        let line: String = line.trim().chars().take(200).collect();
                        let _ = writeln!(out, "{rel}:{}: {line}", i + 1);
                        hits += 1;
                        if hits >= MAX_MATCHES {
                            break;
                        }
                    }
                }
            }
            if hits >= MAX_MATCHES {
                let _ = writeln!(out, "[more matches omitted; narrow the pattern or path]");
                break;
            }
        }
        if hits == 0 {
            out.push_str("no matches\n");
        }
        Ok(out)
    }

    /// Waits for a place for a shell command, which is kept until dropped.
    /// A wait that is dropped leaves the queue.
    async fn place(&self, waiting: &(dyn Fn(bool) + Sync)) -> Option<SemaphorePermit<'_>> {
        let queue = self.queue.as_ref()?;
        if let Ok(place) = queue.try_acquire() {
            return Some(place);
        }
        waiting(true);
        let started = Instant::now();
        let _away = self.demand.as_deref().map(Demand::leave);
        let place = queue.acquire().await.ok();
        *self.waited.lock().unwrap() += started.elapsed();
        waiting(false);
        place
    }

    async fn shell(&self, args: &Value, waiting: &(dyn Fn(bool) + Sync)) -> ToolResult {
        let command = text(args, "command")?;
        let secs = number(args, "timeout")
            .unwrap_or(self.shell_timeout)
            .clamp(1, self.shell_timeout.max(600));
        let sandbox = self.sandbox();
        let mut cmd = match &sandbox {
            Some(sandbox) => sandbox.shell(command).await.map_err(|e| {
                // Models tend to try a failed command again in other ways.
                format!("no command can run until the user has fixed this: {e}")
            })?,
            None => {
                let scratch = self.scratch.lock().unwrap().clone();
                match self.fence() {
                    Some(fence) => {
                        fence.shell(&shell().0, command, &self.root(), scratch.as_deref())
                    }
                    None => {
                        let mut cmd = shell_command(command);
                        cmd.env("TMPDIR", scratch.unwrap_or_else(std::env::temp_dir));
                        cmd
                    }
                }
            }
        };
        // Only now, so that starting a container takes no place from others.
        // The timeout begins after it, and the place is kept to the end.
        let _place = self.place(waiting).await;
        cmd.current_dir(self.root())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start shell: {e}"))?;
        let tree = Tree::new(&child);
        let keep = self.max_out;
        let wait = async move {
            let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
            let (status, stdout, stderr) =
                tokio::join!(child.wait(), collect(stdout, keep), collect(stderr, keep));
            status.map(|status| (status, stdout, stderr))
        };
        tokio::pin!(wait);
        // Declared after `wait` to be dropped first, while the shell still
        // exists and its process group cannot belong to anyone else.
        let mut tree = tree;
        let mut guard = Guard::new(sandbox.as_deref());
        let mut finished = tokio::time::timeout(Duration::from_secs(secs), &mut wait).await;
        let timed_out = finished.is_err();
        if !timed_out {
            guard.release();
        } else {
            drop(guard);
            tree.kill();
            // Collect what the command printed before it was stopped.
            finished = tokio::time::timeout(Duration::from_secs(2), &mut wait).await;
        }
        tree.release();
        let stopped = format!("command stopped after the {secs}s timeout");
        let Ok(result) = finished else {
            return Err(stopped);
        };
        let (status, stdout, stderr) = result.map_err(|e| format!("shell failed: {e}"))?;
        let status = if timed_out {
            format!("error: {stopped}; output so far:")
        } else {
            format!("exit code {}", status.code().unwrap_or(-1))
        };
        Ok(format!(
            "{status}\n{}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        ))
    }
}

/// Reads a pipe to its end, but keeps only the first and last `keep` bytes:
/// a command may print without end.
async fn collect(pipe: Option<impl AsyncRead + Unpin>, keep: usize) -> Vec<u8> {
    let Some(mut pipe) = pipe else {
        return Vec::new();
    };
    let (mut head, mut tail) = (Vec::new(), VecDeque::<u8>::new());
    let mut omitted = 0;
    let mut chunk = vec![0u8; 8192];
    while let Ok(n) = pipe.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let first = n.min(keep - head.len());
        head.extend_from_slice(&chunk[..first]);
        tail.extend(&chunk[first..n]);
        let extra = tail.len().saturating_sub(keep);
        tail.drain(..extra);
        omitted += extra;
    }
    if omitted > 0 {
        head.extend_from_slice(format!("\n[... {omitted} bytes omitted ...]\n").as_bytes());
    }
    head.extend(tail);
    head
}

/// Whether a file or folder is Git's own. Windows ignores case, dots and
/// spaces at the end and has further names behind a colon.
fn is_git(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    let name = name.split(':').next().unwrap_or("");
    name.trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(".git")
}

/// The name of the shell that runs commands without a container.
pub fn shell_name() -> &'static str {
    shell().1
}

/// The shell and its name for the model. Models write POSIX commands, so on
/// Windows the Bash that ships with Git is preferred over cmd.
fn shell() -> &'static (PathBuf, &'static str) {
    static SHELL: OnceLock<(PathBuf, &str)> = OnceLock::new();
    SHELL.get_or_init(|| {
        if !cfg!(windows) {
            // `sh` is often dash, where the Bash that models write fails.
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut places = std::env::split_paths(&path);
            match places.find(|dir| dir.join("bash").is_file()) {
                Some(_) => ("bash".into(), "bash"),
                None => ("sh".into(), "sh (POSIX only, no Bash syntax)"),
            }
        } else if let Some(bash) = git_bash() {
            (bash, "bash (Git for Windows)")
        } else {
            ("cmd".into(), "Windows cmd.exe (not a POSIX shell)")
        }
    })
}

fn git_bash() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.join("git.exe").is_file())
        .find_map(|dir| {
            dir.ancestors()
                .map(|d| d.join("bin").join("bash.exe"))
                .find(|bash| bash.is_file())
        })
}

fn shell_command(command: &str) -> Command {
    let program = &shell().0;
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    if program.as_os_str() == "cmd" {
        // /S with outer quotes makes cmd take the command line verbatim.
        cmd.arg("/S").arg("/C").raw_arg(format!("\"{command}\""));
        return cmd;
    }
    // Own process group, so a timeout can stop everything it started.
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.arg("-c").arg(command);
    cmd
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args[key]
        .as_str()
        .ok_or_else(|| format!("missing string argument '{key}'"))
}

/// Models sometimes send numbers as strings.
fn number(args: &Value, key: &str) -> Option<u64> {
    let v = &args[key];
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// Keeps the start and end of long output, where errors usually are.
pub fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut head = max / 2;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - max / 2;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[... {} characters omitted ...]\n{}",
        &s[..head],
        tail - head,
        &s[tail..]
    )
}

#[cfg(test)]
pub(crate) fn temp_project(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("agento-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(name: &str) -> Tools {
        Tools::new(temp_project(name), &Limits::default(), None)
    }

    #[tokio::test]
    async fn read_pages_through_a_file() {
        let t = tools("read");
        std::fs::write(t.root().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let out = t
            .run(
                "read",
                &Ok(json!({"path": "a.txt", "start": "2", "limit": 1})),
            )
            .await;
        assert_eq!(out, "2\ttwo\n[lines 2-2 of 3; pass start=3 to continue]\n");
    }

    #[tokio::test]
    async fn edit_requires_a_unique_match_and_keeps_crlf() {
        let t = tools("edit");
        let file = t.root().join("a.txt");
        std::fs::write(&file, "x = 1\r\ny = 1\r\n").unwrap();

        let twice = t
            .run(
                "edit",
                &Ok(json!({"path": "a.txt", "old": "= 1", "new": "= 2"})),
            )
            .await;
        assert!(twice.starts_with("error: `old` matches 2 times"), "{twice}");

        let ok = t
            .run(
                "edit",
                &Ok(json!({"path": "a.txt", "old": "x = 1\ny", "new": "x = 2\ny"})),
            )
            .await;
        assert_eq!(ok, "edited a.txt");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "x = 2\r\ny = 1\r\n"
        );

        let empty = t
            .run("edit", &Ok(json!({"path": "a.txt", "old": "", "new": "x"})))
            .await;
        assert!(empty.contains("use `write`"), "{empty}");
    }

    #[tokio::test]
    async fn write_creates_directories_and_ends_with_a_newline() {
        let t = tools("write");
        let out = t
            .run("write", &Ok(json!({"path": "sub/b.txt", "content": "hi"})))
            .await;
        assert_eq!(out, "wrote sub/b.txt");
        assert_eq!(
            std::fs::read_to_string(t.root().join("sub/b.txt")).unwrap(),
            "hi\n"
        );
    }

    #[tokio::test]
    async fn paths_cannot_leave_the_project() {
        let t = tools("escape");
        for path in ["../x", "a/../../x", "/etc/passwd", "C:\\Windows\\win.ini"] {
            let out = t.run("read", &Ok(json!({ "path": path }))).await;
            assert!(out.starts_with("error:"), "{path}: {out}");
            assert!(!out.contains("[lines"), "{path}: {out}");
        }
        assert!(t.resolve("a/../b").unwrap().ends_with("b"));
        // In a copy, names of files in the project mean those of the copy.
        let (name, copy) = (t.root().join("x.txt"), t.root().join("copy"));
        std::fs::create_dir(&copy).unwrap();
        t.set_root(copy.clone());
        assert_eq!(
            t.resolve(&name.to_string_lossy()).unwrap(),
            copy.join("x.txt")
        );
        assert!(t.resolve("../x.txt").is_err());
    }

    #[tokio::test]
    async fn nothing_in_git_can_be_changed() {
        let t = tools("git-folder");
        std::fs::create_dir(t.root().join(".git")).unwrap();
        std::fs::write(t.root().join(".git/config"), "a\n").unwrap();
        let mut names = vec![
            ".git/config",
            ".git/hooks/x",
            "sub/.git/config",
            ".GIT/config",
        ];
        if cfg!(windows) {
            names.extend([
                ".git./config",
                ".git /config",
                ".git::$INDEX_ALLOCATION/x",
                "GIT~1/config",
            ]);
        }
        for name in names {
            let out = t
                .run("write", &Ok(json!({"path": name, "content": "b"})))
                .await;
            assert!(out.starts_with("error:"), "{name}: {out}");
        }
        let args = json!({"path": ".git/config", "old": "a", "new": "b"});
        assert!(t.run("edit", &Ok(args)).await.contains("read-only"));
        let args = json!({"path": ".gitignore", "content": "x"});
        assert_eq!(t.run("write", &Ok(args)).await, "wrote .gitignore");
        let config = std::fs::read_to_string(t.root().join(".git/config"));
        assert_eq!(config.unwrap(), "a\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_cannot_lead_out_of_the_project() {
        use std::os::unix::fs::symlink;
        let (t, other) = (tools("links"), temp_project("links-other"));
        std::fs::write(other.join("secret.txt"), "geheim\n").unwrap();
        std::fs::write(t.root().join("a.txt"), "ok\n").unwrap();
        symlink(&other, t.root().join("dir")).unwrap();
        symlink(other.join("secret.txt"), t.root().join("file")).unwrap();
        symlink(other.join("new.txt"), t.root().join("dangling")).unwrap();
        symlink("a.txt", t.root().join("inner")).unwrap();
        for name in ["dir/secret.txt", "file", "dangling", "dir/new.txt"] {
            let read = t.run("read", &Ok(json!({ "path": name }))).await;
            let args = json!({"path": name, "content": "x"});
            let write = t.run("write", &Ok(args)).await;
            assert!(
                read.contains("outside") && write.contains("outside"),
                "{name}"
            );
        }
        for args in [
            json!({"pattern": "geheim"}),
            json!({"pattern": "geheim", "path": "dir"}),
        ] {
            assert!(!t.run("search", &Ok(args)).await.contains("secret.txt:1"));
        }
        assert_eq!(std::fs::read_dir(&other).unwrap().count(), 1);
        assert_eq!(
            t.run("read", &Ok(json!({"path": "inner"}))).await,
            "1\tok\n"
        );
        // A command may link to Git's folder, which then runs what it names.
        std::fs::create_dir(t.root().join(".git")).unwrap();
        std::fs::write(t.root().join(".git/config"), "a\n").unwrap();
        symlink(".git/config", t.root().join("config")).unwrap();
        symlink(".git", t.root().join("git")).unwrap();
        for name in ["config", "git/hooks/pre-commit"] {
            let args = json!({"path": name, "content": "x"});
            let write = t.run("write", &Ok(args)).await;
            assert!(write.contains("read-only"), "{name}: {write}");
        }
        let args = json!({"path": "config", "old": "a", "new": "b"});
        assert!(t.run("edit", &Ok(args)).await.contains("read-only"));
        assert!(!t.root().join(".git/hooks").exists());
        let config = std::fs::read_to_string(t.root().join(".git/config"));
        assert_eq!(config.unwrap(), "a\n");
    }

    fn container(project: &Path, work: &Path) -> Arc<Sandbox> {
        let runtime = match std::env::var("AGENTO_TEST_RUNTIME").as_deref() {
            Ok("docker") => crate::config::Runtime::Docker,
            _ => crate::config::Runtime::Podman,
        };
        let wanted = crate::config::Isolation {
            runtime: Some(runtime),
            image: std::env::var("AGENTO_TEST_IMAGE").ok(),
            network: None,
        };
        Arc::new(Sandbox::find(project, work, &wanted).unwrap().unwrap())
    }

    /// Needs Podman or Docker, like the test below.
    #[tokio::test]
    #[ignore]
    async fn commands_work_in_the_copy() {
        use crate::workspace::{Place, Workspace};
        let root = temp_project("sandbox-copy");
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(project.join(".git/config"), "mine\n").unwrap();
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        let mut space = Workspace::open(&project, &root.join("data"), false).unwrap();
        let sandbox = container(&project, &space.copy());
        let t = Tools::new(project.clone(), &Limits::default(), Some(sandbox.clone()));
        for round in ["1", "2"] {
            t.set_root(space.begin(true).await.unwrap());
            let line = format!(
                "cat .git/config; echo x > .git/config; mkdir -p dir; echo {round} > dir/b.txt; \
                chmod 600 dir/b.txt; rm -f a.txt; pwd"
            );
            let out = t.run("shell", &Ok(json!({ "command": line }))).await;
            assert!(out.contains("mine\n") && out.contains("/work\n"), "{out}");
            let outcome = space.finish().await.unwrap();
            assert_eq!(outcome.place, Place::Project);
            let read = |name: &str| std::fs::read_to_string(project.join(name)).ok();
            assert_eq!(read("dir/b.txt"), Some(format!("{round}\n")));
            assert_eq!(read(".git/config"), Some("mine\n".into()));
            assert_eq!(read("a.txt"), None);
        }
        space.undo().await.unwrap().unwrap();
        space.undo().await.unwrap().unwrap();
        assert!(project.join("a.txt").exists() && !project.join("dir").exists());
        sandbox.close().await;
    }

    /// Needs a container runtime, named in `AGENTO_TEST_RUNTIME`.
    #[tokio::test]
    #[ignore]
    async fn commands_run_in_a_container() {
        let root = temp_project("sandbox, \"real\"".trim_end_matches(if cfg!(windows) {
            ", \"real\""
        } else {
            ""
        }));
        let sandbox = container(&root, &root);
        let t = Arc::new(Tools::new(
            root.clone(),
            &Limits::default(),
            Some(sandbox.clone()),
        ));
        let shell = |line: &str| {
            let (t, args) = (t.clone(), json!({"command": line, "timeout": 5}));
            async move { t.run("shell", &Ok(args)).await }
        };

        std::fs::write(root.join("a.txt"), "ä\n").unwrap();
        let out = shell("cat a.txt; pwd; echo \"$HOME\"; echo b > b.txt; exit 3").await;
        assert_eq!(out, "exit code 3\nä\n/work\n/var/tmp/agents/project\n");
        // The file belongs to the user and not to root.
        std::fs::write(root.join("b.txt"), "c\n").unwrap();
        assert_eq!(
            t.run("read", &Ok(json!({"path": "/work/b.txt"}))).await,
            "1\tc\n"
        );
        std::fs::remove_file(root.join("b.txt")).unwrap();

        for line in [
            "echo x > .git/config",
            "mkdir .git/hooks",
            "echo x > /etc/x",
            "rmdir .git",
        ] {
            let out = shell(line).await;
            assert!(!out.starts_with("exit code 0"), "{line}: {out}");
        }
        let out = shell("cat /proc/net/route | wc -l; grep CapEff /proc/self/status").await;
        assert!(
            out.contains("\n1\n") && out.contains("0000000000000000"),
            "{out}"
        );

        // Neither a timeout nor cancelling leaves anything behind.
        let count =
            "for p in /proc/[0-9]*; do tr '\\0' ' ' < $p/cmdline; echo; done | grep -c '^sleep'";
        let out = shell("sleep 71 & echo started; sleep 72").await;
        assert!(out.contains("timeout") && out.contains("started"), "{out}");
        assert_eq!(shell(count).await, "exit code 1\n0\n");
        let cancelled = shell("sleep 73 & sleep 74");
        let _ = tokio::time::timeout(Duration::from_secs(2), cancelled).await;
        assert_eq!(shell(count).await, "exit code 1\n0\n");
        // What a finished command left running stays.
        shell("sleep 75 > /dev/null 2>&1 &").await;
        assert_eq!(shell(count).await, "exit code 0\n1\n");

        shell("echo kept > ~/kept; echo lost > /tmp/lost").await;
        sandbox.close().await;
        assert!(!root.join(".git").exists());
        let out = shell("cat ~/kept; ls /tmp").await;
        assert_eq!(out, "exit code 0\nkept\n");
        sandbox.close().await;
    }

    #[tokio::test]
    async fn search_finds_contents_and_names() {
        let t = tools("search");
        std::fs::create_dir_all(t.root().join("src")).unwrap();
        std::fs::write(t.root().join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(t.root().join("notes.md"), "nothing\n").unwrap();
        // Without a repository: hidden files count, ignored ones and Git's do not.
        for folder in [".github", "target", ".git"] {
            std::fs::create_dir_all(t.root().join(folder)).unwrap();
            std::fs::write(t.root().join(folder).join("x.rs"), "fn x() {}\n").unwrap();
        }
        std::fs::write(t.root().join(".gitignore"), "target/\n").unwrap();
        let out = t.run("search", &Ok(json!({"pattern": "fn \\w+"}))).await;
        assert_eq!(
            out,
            ".github/x.rs:1: fn x() {}\nsrc/main.rs:1: fn main() {}\n"
        );
        let out = t
            .run("search", &Ok(json!({"pattern": "\\.md$", "names": true})))
            .await;
        assert_eq!(out, "notes.md\n");
    }

    #[tokio::test]
    async fn a_planner_can_only_look() {
        let project = temp_project("read-only");
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        let t = Tools::new(project.clone(), &Limits::default(), None).read_only();
        let defs = t.definitions();
        let names: Vec<&str> = defs
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["read", "search", "done"]);
        let write = json!({ "path": "a.txt", "content": "b" });
        assert!(t
            .run("write", &Ok(write))
            .await
            .contains("you are planning"));
        let shell = json!({ "command": "echo b > a.txt" });
        assert!(t
            .run("shell", &Ok(shell))
            .await
            .contains("you are planning"));
        assert_eq!(
            std::fs::read_to_string(project.join("a.txt")).unwrap(),
            "a\n"
        );
        assert!(t
            .run("read", &Ok(json!({ "path": "a.txt" })))
            .await
            .contains('a'));
    }

    #[tokio::test]
    async fn protected_paths_cannot_be_written() {
        let limits = Limits {
            protected: vec!["docs/interfaces.md".into(), "./frozen/".into()],
            ..Limits::default()
        };
        let t = Tools::new(temp_project("protected"), &limits, None);
        std::fs::create_dir(t.root().join("docs")).unwrap();
        std::fs::write(t.root().join("docs/interfaces.md"), "a\n").unwrap();
        let write = |path: &str| Ok(json!({ "path": path, "content": "b" }));
        for path in [
            "docs/interfaces.md",
            "./docs/../docs/interfaces.md",
            "frozen/a/b.txt",
        ] {
            let out = t.run("write", &write(path)).await;
            assert!(out.contains("is protected"), "{path}: {out}");
        }
        let edit = json!({ "path": "docs/interfaces.md", "old": "a", "new": "b" });
        assert!(t.run("edit", &Ok(edit)).await.contains("is protected"));
        assert_eq!(
            std::fs::read_to_string(t.root().join("docs/interfaces.md")).unwrap(),
            "a\n"
        );
        // Names that only begin alike are free.
        assert_eq!(
            t.run("write", &write("docs/interfaces.md.txt")).await,
            "wrote docs/interfaces.md.txt"
        );
        assert_eq!(
            t.run("write", &write("frozen.txt")).await,
            "wrote frozen.txt"
        );
        assert_eq!(
            t.protected_among(["a.txt", "frozen/x", "docs/interfaces.md"].into_iter()),
            ["frozen/x", "docs/interfaces.md"]
        );
        assert!(t.project_rules().contains("docs/interfaces.md, ./frozen/"));
        assert!(!is_protected(&["".into(), "/".into()], "a.txt"));
    }

    #[tokio::test]
    async fn scratch_files_go_to_the_folder_of_the_agent() {
        if shell().1.contains("cmd") {
            return;
        }
        let t = tools("scratch");
        let scratch = temp_project("scratch-folder");
        t.set_scratch(Some(scratch.clone()));
        let command = json!({"command": "echo probe > \"$TMPDIR/probe.txt\" && echo ok"});
        let out = t.run("shell", &Ok(command)).await;
        assert!(out.starts_with("exit code 0\n"), "{out}");
        assert!(scratch.join("probe.txt").exists());
        assert!(!t.root().join("probe.txt").exists());
    }

    #[tokio::test]
    async fn shell_runs_in_the_project_and_times_out() {
        let t = tools("shell");
        let out = t
            .run(
                "shell",
                &Ok(json!({"command": "echo \"a b\" > out.txt && echo ok"})),
            )
            .await;
        assert!(
            out.starts_with("exit code 0\n") && out.contains("ok"),
            "{out}"
        );
        assert!(t.root().join("out.txt").exists());

        let sleep = if shell().1.contains("cmd") {
            "echo started&& ping -n 30 127.0.0.1"
        } else {
            "echo started; sleep 30"
        };
        let started = std::time::Instant::now();
        let out = t
            .run("shell", &Ok(json!({"command": sleep, "timeout": 1})))
            .await;
        // As long as any descendant lives, the output stays open.
        assert!(started.elapsed() < Duration::from_millis(2500));
        assert!(out.contains("timeout") && out.contains("started"), "{out}");
    }

    /// A command that takes about `secs` seconds in the shell there is.
    fn sleep(secs: u32) -> Result<Value, String> {
        let command = if shell().1.contains("cmd") {
            format!("ping -n {} 127.0.0.1 > nul", secs + 1)
        } else {
            format!("sleep {secs}")
        };
        Ok(json!({ "command": command }))
    }

    /// Tools of several agents with one place for commands between them.
    fn queued<const N: usize>(name: &str) -> (Arc<Semaphore>, [Arc<Tools>; N]) {
        let queue = Arc::new(Semaphore::new(1));
        let agents =
            std::array::from_fn(|i| Arc::new(tools(&format!("{name}-{i}")).queue(queue.clone())));
        (queue, agents)
    }

    #[tokio::test]
    async fn commands_wait_for_a_place() {
        let (queue, [first, second]) = queued("queue");
        let (told, long) = (std::sync::atomic::AtomicBool::new(false), sleep(1));
        let later = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let started = Instant::now();
            let tell = |waits| {
                told.fetch_or(waits, std::sync::atomic::Ordering::Relaxed);
            };
            let out = second.run_with("shell", &long, &tell).await;
            (out, started.elapsed())
        };
        let (out, (later_out, elapsed)) = tokio::join!(first.run("shell", &long), later);
        assert!(out.starts_with("exit code 0"), "{out}");
        assert!(later_out.starts_with("exit code 0"), "{later_out}");
        let waited = second.waited();
        assert!(
            told.into_inner() && waited > Duration::from_millis(400),
            "{waited:?}"
        );
        assert_eq!(first.waited(), Duration::ZERO);
        // What is left is the command's own time.
        let own = elapsed - waited;
        assert!(own >= Duration::from_secs(1), "{own:?}");
        // Room for starting a shell on a busy Windows.
        assert!(own < Duration::from_millis(2000), "{own:?}");
        assert_eq!(queue.available_permits(), 1);
    }

    #[tokio::test]
    async fn the_timeout_begins_with_the_place() {
        let (_, [first, second]) = queued("queue-timeout");
        let later = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let args = json!({ "command": "echo ran", "timeout": 1 });
            second.run("shell", &Ok(args)).await
        };
        let long = sleep(2);
        let (_, out) = tokio::join!(first.run("shell", &long), later);
        assert!(second.waited() > Duration::from_secs(1));
        assert!(
            out.starts_with("exit code 0") && out.contains("ran"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn a_cancelled_wait_leaves_the_queue() {
        let (queue, [first, second, third]) = queued("queue-cancel");
        let run = |tools: &Arc<Tools>, args: Result<Value, String>| {
            let tools = tools.clone();
            tokio::spawn(async move { tools.run("shell", &args).await })
        };
        let pause = || tokio::time::sleep(Duration::from_millis(200));
        let running = run(&first, sleep(2));
        pause().await;
        let cancelled = run(&second, Ok(json!({ "command": "echo x > cancelled.txt" })));
        pause().await;
        let behind = run(&third, Ok(json!({ "command": "echo ok" })));
        pause().await;
        cancelled.abort();

        let out = tokio::time::timeout(Duration::from_secs(20), behind).await;
        let out = out.expect("the third command got no place").unwrap();
        assert!(out.starts_with("exit code 0"), "{out}");
        assert!(running.await.unwrap().starts_with("exit code 0"));
        assert!(!second.root().join("cancelled.txt").exists());
        assert_eq!(queue.available_permits(), 1);
    }

    #[test]
    fn truncate_keeps_both_ends() {
        let out = truncate(&"ä".repeat(100), 20);
        assert!(out.starts_with("äääää\n[... "), "{out}");
        assert!(out.ends_with("\näääää"), "{out}");
        assert_eq!(truncate("short", 20), "short");
    }

    #[tokio::test]
    async fn bad_calls_come_back_as_text() {
        let t = tools("bad");
        assert!(t.run("fly", &Ok(json!({}))).await.contains("unknown tool"));
        assert!(t
            .run("read", &Ok(json!({})))
            .await
            .contains("missing string argument 'path'"));
        assert_eq!(t.run("read", &Err("broken".into())).await, "error: broken");
    }
}
