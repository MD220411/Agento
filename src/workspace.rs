//! Keeps the project untouched until a task is done: the agent works in a
//! copy, and its changes are merged into the project at the end.
//!
//! Git does the work, with a repository of its own next to the copy. The
//! project's own repository is never changed, and a project needs none.

use crate::worker::{Event, Wait};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// More than this would take too long to copy.
const MAX_FILES: usize = 50_000;
const MAX_BYTES: u64 = 1 << 30;
/// Ignored files up to this size are copied too. They are mostly settings.
const MAX_IGNORED: u64 = 1 << 20;
const MAX_IGNORED_FILES: usize = 200;
/// The repository starts over when it is this much bigger than the project.
const MAX_OLD: u64 = 256 << 20;
/// Steps that can be taken back.
const MAX_UNDO: usize = 50;
/// Times the changes are merged and written into the project before they
/// stay in the copy.
const ATTEMPTS: usize = 3;
/// How often another Agento is asked whether it still has the project.
const POLL: Duration = Duration::from_millis(75);

/// The queue in this process for each project lock, by the path of its file.
static QUEUES: Mutex<BTreeMap<PathBuf, Arc<Line>>> = Mutex::new(BTreeMap::new());

/// The queue for a project lock in this process, and who holds the lock, so
/// that those who wait can say for whom.
#[derive(Default)]
struct Line {
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The number of the folder whose task has the turn. A watch, because
    /// the holder changes while those further back still wait.
    holder: tokio::sync::watch::Sender<Option<usize>>,
}

/// Never copied, even if the project forgets to ignore them.
const JUNK: [&str; 4] = [".agento", "node_modules", ".venv", "__pycache__"];
/// Ignored folders that commands need. Those of Windows are of no use in a
/// container.
#[cfg(unix)]
const PACKAGES: [&str; 4] = ["node_modules", ".venv", "venv", "vendor"];

type Result<T> = std::result::Result<T, String>;

pub struct Workspace {
    project: PathBuf,
    dir: PathBuf,
    state: Saved,
    /// Bytes in the project that are copied.
    size: u64,
    /// Held as long as the folder exists, so that nobody else uses it.
    lock: Option<File>,
    /// How long this folder has waited for the project lock, in total.
    waited: Mutex<Duration>,
    /// Told when a task begins to wait for the project lock and when it has it.
    watch: Option<Box<dyn Fn(Event) + Send + Sync>>,
}

/// What must survive the end of Agento. All strings are Git trees.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Saved {
    /// The project when the current task began. Missing if no task is open.
    base: Option<String>,
    /// Whether the open task works in the copy and not in the project.
    in_copy: bool,
    /// Files of the open task with changes that contradict those of the user.
    conflicts: Vec<String>,
    /// The project before and after each finished task.
    applied: Vec<(String, String)>,
    /// The project before and after the changes that are being written into
    /// it. If Agento ends halfway, the next start finds out which it has.
    landing: Option<(String, String)>,
}

impl Saved {
    /// The state in a folder; none if it has none yet. One that cannot be
    /// read is an error: taken as empty, it would lose an open task.
    fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join("workspace.json");
        let failed = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        match std::fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text)
                .map(Some)
                .map_err(|e| failed(&e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(failed(&e)),
        }
    }
}

/// Proof that this task alone reads or changes the project, among all
/// Agento processes on this computer. It ends when dropped.
pub struct Held {
    file: File,
    _queue: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for Held {
    /// Unlocked before the queue moves on, so that the next one finds the
    /// file free. Closing alone may unlock it a little later.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct FileChange {
    pub name: String,
    pub added: usize,
    pub removed: usize,
}

/// Where the changes of a task are.
#[derive(Debug, PartialEq)]
pub enum Place {
    Project,
    /// Only in the copy, because the task is not done.
    Copy,
    /// Only in the copy, because the user has changed these files in another
    /// way at the same time. They now contain both versions.
    Conflict(Vec<String>),
}

#[derive(Debug)]
pub struct Outcome {
    pub files: Vec<FileChange>,
    pub place: Place,
}

impl Outcome {
    /// No changes, none open.
    pub fn nothing() -> Self {
        Outcome {
            files: Vec::new(),
            place: Place::Project,
        }
    }
}

/// A folder together with Git's list of its files.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Project,
    Copy,
    /// Only a list, to put a tree together.
    Merge,
}

/// Mode and object of a file; nothing if it does not exist.
type Entry = Option<(String, String)>;

impl Workspace {
    /// Takes a folder that nobody uses: one with unfinished work if there is
    /// one, or with `fresh` certainly not such a one.
    pub fn open(project: &Path, data: &Path, fresh: bool) -> Result<Self> {
        let home = data.join(name_of(project));
        let mut size = None;
        let mut free = None;
        for number in 1..100 {
            let dir = home.join(number.to_string());
            let is_new = !dir.exists();
            if is_new && free.is_some() {
                break;
            }
            let Some(space) = Self::take(project, dir, &mut size)? else {
                continue;
            };
            let unfinished = space.is_open() || Self::is_unfinished(space.dir());
            if is_new || unfinished != fresh {
                return Ok(space);
            }
            if !fresh && free.is_none() {
                free = Some(space);
            }
        }
        free.ok_or_else(|| format!("In {} ist alles belegt.", home.display()))
    }

    /// The size of the project is found out once, and only for a folder that
    /// is free, because that walks the whole project.
    fn take(project: &Path, dir: PathBuf, size: &mut Option<u64>) -> Result<Option<Self>> {
        let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
        create_private(&dir).map_err(failed)?;
        let lock = File::create(dir.join("lock")).map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => return Err(failed(e)),
        }
        let size = match *size {
            Some(size) => size,
            None => *size.insert(check(project)?),
        };
        let state = Saved::load(&dir)?.unwrap_or_default();
        let mut space = Workspace {
            project: project.to_path_buf(),
            state,
            dir,
            size,
            lock: Some(lock),
            waited: Mutex::default(),
            watch: None,
        };
        space.set_up()?;
        Ok(Some(space))
    }

    fn set_up(&mut self) -> Result<()> {
        let repo = self.dir.join("repo");
        if !repo.join("HEAD").exists() {
            let mut cmd = std::process::Command::new("git");
            cmd.args(["init", "-q", "--bare"]).arg(&repo);
            match cmd.output() {
                Ok(output) if output.status.success() => {}
                Ok(output) => return Err(String::from_utf8_lossy(&output.stderr).into()),
                Err(_) => return Err("Dafür fehlt Git.".into()),
            }
        }
        let failed = |e: std::io::Error| format!("{}: {e}", self.dir.display());
        let info = repo.join("info");
        std::fs::create_dir_all(&info).map_err(failed)?;
        // Files are copied as they are, without any conversion.
        let plain = "* -text -ident -filter -working-tree-encoding\n";
        std::fs::write(info.join("attributes"), plain).map_err(failed)?;
        let exclude = self.project.join(".git").join("info").join("exclude");
        let mut exclude = std::fs::read_to_string(exclude).unwrap_or_default();
        for name in JUNK {
            exclude += &format!("\n{name}/");
        }
        std::fs::write(info.join("exclude"), exclude + "\n").map_err(failed)?;
        std::fs::create_dir_all(self.copy()).map_err(failed)?;
        Ok(())
    }

    /// All folders of the project with unfinished work that nobody uses,
    /// such as those of tasks that `agento task` has left open. Folders that
    /// this process holds are in use too.
    pub fn unfinished(project: &Path, data: &Path) -> Vec<Self> {
        let home = data.join(name_of(project));
        let mut size = None;
        let mut found = Vec::new();
        for number in 1..100 {
            let dir = home.join(number.to_string());
            let open = Self::rests(&dir) == Some(false);
            if !open && !Self::is_unfinished(&dir) {
                continue;
            }
            if let Ok(Some(space)) = Self::take(project, dir, &mut size) {
                if space.is_open() || Self::is_unfinished(space.dir()) {
                    found.push(space);
                }
            }
        }
        found
    }

    /// Deletes the copies of the folders that nobody uses and that hold no
    /// unfinished work, except those of the first `keep`, which new agents
    /// take first. A copy comes back with the next task; the repository
    /// stays, so that finished tasks can still be taken back.
    pub fn remove_spare_copies(project: &Path, data: &Path, keep: usize) {
        let home = data.join(name_of(project));
        let mut kept = 0;
        for number in 1..100 {
            let dir = home.join(number.to_string());
            let lock = File::options().write(true).open(dir.join("lock"));
            // Held by somebody, or no folder at all.
            let Some(_lock) = lock.ok().filter(|lock| lock.try_lock().is_ok()) else {
                continue;
            };
            if Self::rests(&dir) == Some(false) || Self::is_unfinished(&dir) {
                continue;
            }
            if kept < keep {
                kept += 1;
                continue;
            }
            remove_copy(&dir);
        }
    }

    /// Whether a folder holds work that is not in the project, or that
    /// somebody wants to carry on.
    pub fn has_work(dir: &Path) -> bool {
        Self::rests(dir) == Some(false) || Self::is_unfinished(dir)
    }

    /// Deletes the folders of a project that nobody uses and that hold no
    /// unfinished work, with their conversations and with what could take
    /// finished tasks back. Returns how many went and how many stay.
    pub fn clean(home: &Path) -> (usize, usize) {
        let (mut gone, mut kept) = (0, 0);
        for number in 1..100 {
            let dir = home.join(number.to_string());
            if !dir.is_dir() {
                continue;
            }
            let lock = File::options().write(true).open(dir.join("lock"));
            // A folder without a lock was never taken by anybody.
            let held = lock.as_ref().is_ok_and(|lock| lock.try_lock().is_err());
            if held || Self::has_work(&dir) {
                kept += 1;
                continue;
            }
            // The lock goes last, so that nobody takes the folder meanwhile.
            let entries = std::fs::read_dir(&dir).into_iter().flatten().flatten();
            for path in entries.map(|entry| entry.path()) {
                if path.file_name().is_some_and(|name| name != "lock") {
                    let _ = std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path));
                }
            }
            let _ = std::fs::remove_file(dir.join("lock"));
            drop(lock);
            match std::fs::remove_dir(&dir) {
                Ok(()) => gone += 1,
                Err(_) => kept += 1,
            }
        }
        (gone, kept)
    }

    /// Whether somebody uses the folder with this number among those of a
    /// project, in this process or another.
    pub fn is_held(home: &Path, number: usize) -> bool {
        let lock = home.join(number.to_string()).join("lock");
        let lock = File::options().write(true).open(lock);
        lock.is_ok_and(|lock| lock.try_lock().is_err())
    }

    /// The folder of the project among the data, with the folders of its
    /// agents.
    pub fn home(&self) -> &Path {
        self.dir.parent().unwrap_or(&self.dir)
    }

    /// Whether a folder has no open task, or nothing if it has no state.
    fn rests(dir: &Path) -> Option<bool> {
        let state = Saved::load(dir).ok()??;
        Some(state.base.is_none() || !state.in_copy)
    }

    /// The folder for everything that belongs to this workspace.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The number of the folder, which stays the same over restarts.
    pub fn number(&self) -> Option<usize> {
        self.dir.file_name()?.to_str()?.parse().ok()
    }

    /// Tells `watch` when a task begins to wait for the project lock, and
    /// when it has it.
    pub fn watch(&mut self, watch: impl Fn(Event) + Send + Sync + 'static) {
        self.watch = Some(Box::new(watch));
    }

    fn tell(&self, event: Event) {
        if let Some(watch) = &self.watch {
            watch(event);
        }
    }

    /// Whether somebody wants to carry on here later.
    pub fn is_unfinished(dir: &Path) -> bool {
        dir.join("unfinished").exists()
    }

    pub fn set_unfinished(dir: &Path, unfinished: bool) {
        let mark = dir.join("unfinished");
        let _ = if unfinished {
            std::fs::write(mark, "")
        } else {
            std::fs::remove_file(mark)
        };
    }

    pub fn copy(&self) -> PathBuf {
        self.dir.join("copy")
    }

    /// Removes the folder if no task has ever begun in it, so that a start
    /// that came to nothing leaves nothing behind. `talked` says that a
    /// conversation is kept there. The workspace is of no use afterwards.
    pub fn discard_unused(&mut self, talked: bool) {
        let state = &self.state;
        let used = state.base.is_some() || !state.applied.is_empty() || state.landing.is_some();
        if talked || used || self.lock.is_none() {
            return;
        }
        // The lock goes last, so that nobody takes the folder meanwhile.
        let lock = self.dir.join("lock");
        let entries = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        for path in entries
            .map(|entry| entry.path())
            .filter(|path| *path != lock)
        {
            let _ = std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path));
        }
        let _ = std::fs::remove_file(lock);
        self.lock = None;
        let _ = std::fs::remove_dir(&self.dir);
        // The folder of the project goes with its last folder.
        if let Some(home) = self.dir.parent() {
            let _ = std::fs::remove_dir(home);
        }
    }

    /// The folder for files of the agent that do not belong in the project,
    /// such as scripts to try something out. Empty for a `fresh` task; one
    /// that is continued finds what it left there.
    pub fn scratch(&self, fresh: bool) -> Option<PathBuf> {
        let scratch = self.dir.join("tmp");
        if fresh {
            let _ = std::fs::remove_dir_all(&scratch);
        }
        std::fs::create_dir_all(&scratch).ok()?;
        Some(scratch)
    }

    /// Forgets the finished tasks, so that a new agent in this folder never
    /// takes back the work of an earlier one.
    pub fn forget(&mut self) -> Result<()> {
        self.state.applied.clear();
        self.save()
    }

    /// Deletes the copy of an agent that is closed, so that it takes no room.
    /// The next task makes a new one; the conversation stays.
    pub fn remove_copy(&self) {
        if !self.is_open() {
            remove_copy(&self.dir);
        }
    }

    /// The folder with the folders of all projects, in which `open` finds
    /// another one for this project.
    pub fn data(&self) -> &Path {
        // The folder is <data>/<project>/<number>.
        self.dir.ancestors().nth(2).unwrap_or(&self.dir)
    }

    /// How long this folder has waited for the project lock so far.
    pub fn waited(&self) -> Duration {
        *self.waited.lock().unwrap()
    }

    /// Whether there are changes that the project does not have yet.
    pub fn is_open(&self) -> bool {
        self.state.base.is_some() && self.state.in_copy
    }

    /// Prepares a task and returns the folder to work in. An open task is
    /// continued where it is.
    pub async fn begin(&mut self, in_copy: bool) -> Result<PathBuf> {
        if !self.is_open() {
            let _ = self.tidy().await;
            let base = self.read_project().await?;
            if in_copy {
                self.reset_copy(&base).await?;
            }
            self.state.base = Some(base);
            self.state.in_copy = in_copy;
            self.save()?;
        }
        Ok(if self.state.in_copy {
            self.copy()
        } else {
            self.project.clone()
        })
    }

    /// Does most of the work of `begin` ahead of time.
    pub async fn warm_up(&mut self, in_copy: bool) {
        if !self.is_open() {
            if let Ok(tree) = self.read_project().await {
                if in_copy {
                    let _ = self.reset_copy(&tree).await;
                }
            }
        }
    }

    /// The project for the start of a task. The lock is free again for the
    /// copying that follows.
    async fn read_project(&self) -> Result<String> {
        let held = self.lock_project().await?;
        self.project_tree(&held).await
    }

    /// Waits until this task alone may read or change the project: first in
    /// line in this process, then against other processes.
    async fn lock_project(&self) -> Result<Held> {
        let started = Instant::now();
        let path = self.lock_path();
        let line = QUEUES
            .lock()
            .unwrap()
            .entry(path.clone())
            .or_default()
            .clone();
        let mut waits = false;
        let queue = match line.turn.clone().try_lock_owned() {
            Ok(queue) => queue,
            Err(_) => {
                waits = true;
                self.wait_for_turn(&line).await
            }
        };
        line.holder.send_replace(self.number());
        let failed = |e: std::io::Error| format!("{}: {e}", path.display());
        let file = File::create(&path).map_err(failed)?;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                // Waiting on the file would block a thread of the runtime.
                Err(std::fs::TryLockError::WouldBlock) => {
                    // Another process, whose agents nobody here knows.
                    if !std::mem::replace(&mut waits, true) {
                        self.tell(Event::Waiting(Wait::Landing(None)));
                    }
                    tokio::time::sleep(POLL).await;
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(failed(e)),
            }
        }
        *self.waited.lock().unwrap() += started.elapsed();
        if waits {
            self.tell(Event::Waited);
        }
        Ok(Held {
            file,
            _queue: queue,
        })
    }

    /// Waits for the turn in this process, and tells again each time
    /// another task gets it, as the queue may be long.
    async fn wait_for_turn(&self, line: &Line) -> tokio::sync::OwnedMutexGuard<()> {
        let mut holder = line.holder.subscribe();
        let turn = line.turn.clone().lock_owned();
        tokio::pin!(turn);
        let mut told = None;
        loop {
            let now = *holder.borrow_and_update();
            if told != Some(now) {
                told = Some(now);
                self.tell(Event::Waiting(Wait::Landing(now)));
            }
            tokio::select! {
                biased;
                queue = &mut turn => return queue,
                _ = holder.changed() => {}
            }
        }
    }

    /// Named after the real path, so that every way of writing the project
    /// gets the same lock, while its folders keep the names they had in 0.5.
    fn lock_path(&self) -> PathBuf {
        let real = std::fs::canonicalize(&self.project).unwrap_or_else(|_| self.project.clone());
        self.data().join(format!("{}.lock", name_of(&real)))
    }

    /// The project as it is. Only the holder of the lock may look, so that
    /// nobody reads it halfway through the changes of another task.
    async fn project_tree(&self, _held: &Held) -> Result<String> {
        self.snapshot(Side::Project).await
    }

    /// Every version of every file stays in the repository. Once that is too
    /// much, it starts over, and nothing earlier can be taken back.
    async fn tidy(&mut self) -> Result<()> {
        let figures = self.text(Side::Merge, &["count-objects", "-v"]).await?;
        let size = |name: &str| -> u64 {
            let value = figures.lines().find_map(|line| line.strip_prefix(name));
            value.and_then(|value| value.parse().ok()).unwrap_or(0)
        };
        let size = size("size: ") + size("size-pack: ");
        if size * 1024 > 2 * self.size + MAX_OLD {
            self.state = Saved::default();
            self.save()?;
            for side in [Side::Project, Side::Copy, Side::Merge] {
                let _ = std::fs::remove_file(self.index(side));
            }
            let _ = std::fs::remove_dir_all(self.dir.join("repo"));
            self.set_up()?;
        }
        Ok(())
    }

    /// Makes repositories that the agent has created in the copy normal
    /// folders, because Git skips the files in them.
    fn flatten(&self) {
        let copy = self.copy();
        let is_repo = |entry: &ignore::DirEntry| entry.depth() > 1 && entry.file_name() == ".git";
        let found: Vec<_> = walk(&copy).build().flatten().filter(is_repo).collect();
        for entry in &found {
            let path = entry.path();
            let _ = std::fs::remove_dir_all(path).or_else(|_| std::fs::remove_file(path));
        }
        if !found.is_empty() {
            // It may still list them as repositories.
            let _ = std::fs::remove_file(self.index(Side::Copy));
        }
    }

    /// Brings the changes of the open task into the project.
    pub async fn finish(&mut self) -> Result<Outcome> {
        let Some(base) = self.state.base.clone() else {
            return Ok(Outcome::nothing());
        };
        if !self.state.in_copy {
            let held = self.lock_project().await?;
            let after = self.project_tree(&held).await?;
            if after == base {
                self.close()?;
                return Ok(Outcome::nothing());
            }
            return self.settle(base, after).await;
        }
        // Nothing, what an Agento that ended halfway has written, or
        // conflicts that are still open.
        let (pending, after) = self.look().await?;
        let Some(after) = after.filter(|_| pending.place == Place::Copy) else {
            return Ok(pending);
        };
        let held = self.lock_project().await?;
        let merged = self.land(&held, &base, &after, true).await?;
        if merged.conflicts.is_empty() {
            return self.settle(merged.before, merged.after).await;
        }
        drop(held);
        // The copy gets everything, so that the agent can sort it out.
        self.reset_copy(&merged.after).await?;
        let files = self.changes(&merged.before, &merged.after).await?;
        self.state.base = Some(merged.before);
        self.state.conflicts.clone_from(&merged.conflicts);
        self.save()?;
        Ok(Outcome {
            files,
            place: Place::Conflict(merged.conflicts),
        })
    }

    /// Ends the open task.
    fn close(&mut self) -> Result<()> {
        self.state.base = None;
        self.state.conflicts.clear();
        self.save()
    }

    async fn settle(&mut self, before: String, after: String) -> Result<Outcome> {
        let files = self.changes(&before, &after).await?;
        self.state.applied.push((before, after));
        let extra = self.state.applied.len().saturating_sub(MAX_UNDO);
        self.state.applied.drain(..extra);
        self.state.landing = None;
        self.close()?;
        Ok(Outcome {
            files,
            place: Place::Project,
        })
    }

    /// Merges a step into the project and writes the result. Git refuses to
    /// write if a file has changed since, such as one the user has just
    /// saved; then it merges again. With `keep`, it notes beforehand what it
    /// writes, so that the next start can finish a landing that was cut
    /// short. With conflicts, nothing is written.
    async fn land(&mut self, held: &Held, base: &str, theirs: &str, keep: bool) -> Result<Merged> {
        let mut attempt = 1;
        loop {
            let merged = self.merge(held, base, theirs).await?;
            if !merged.conflicts.is_empty() {
                // A note from a refused attempt is no longer true.
                self.state.landing = None;
                return Ok(merged);
            }
            if keep {
                self.state.landing = Some((merged.before.clone(), merged.after.clone()));
                self.save()?;
            }
            match self.update_project(held, &merged).await {
                Ok(()) => return Ok(merged),
                Err(e) if attempt == ATTEMPTS => return Err(e),
                Err(_) => attempt += 1,
            }
        }
    }

    /// What the open task has changed in the copy. Ends it if that is
    /// nothing, or if an Agento that ended while writing the changes into
    /// the project got them all there.
    pub async fn pending(&mut self) -> Result<Outcome> {
        Ok(self.look().await?.0)
    }

    /// `pending`, and the copy as a tree if it has changes.
    async fn look(&mut self) -> Result<(Outcome, Option<String>)> {
        if let Some((before, after)) = self.state.landing.clone() {
            let held = self.lock_project().await?;
            let now = self.project_tree(&held).await?;
            if self.has_arrived(&before, &after, &now).await? {
                return Ok((self.settle(before, after).await?, None));
            }
            self.state.landing = None;
            self.save()?;
        }
        let mut outcome = Outcome::nothing();
        let Some(base) = self.state.base.clone().filter(|_| self.state.in_copy) else {
            return Ok((outcome, None));
        };
        self.flatten();
        let now = self.snapshot(Side::Copy).await?;
        outcome.files = self.changes(&base, &now).await?;
        if outcome.files.is_empty() {
            self.close()?;
            return Ok((outcome, None));
        }
        // Conflicts the agent has resolved are over.
        let (copy, before) = (self.copy(), self.state.conflicts.len());
        self.state
            .conflicts
            .retain(|name| has_markers(&copy.join(name)));
        if self.state.conflicts.len() != before {
            self.save()?;
        }
        outcome.place = match &self.state.conflicts {
            none if none.is_empty() => Place::Copy,
            some => Place::Conflict(some.clone()),
        };
        Ok((outcome, Some(now)))
    }

    /// Whether every file of the step from `before` to `after` is in the
    /// project as `after` has it. Other files may have changed meanwhile,
    /// such as those another agent has brought in.
    async fn has_arrived(&self, before: &str, after: &str, now: &str) -> Result<bool> {
        let step = self.compare(before, after).await?;
        let since = self.compare(after, now).await?;
        Ok(step.keys().all(|name| !since.contains_key(name)))
    }

    /// The same as a diff; nothing if the project has all changes.
    pub async fn diff(&self) -> Result<Option<String>> {
        let Some(base) = self.state.base.as_ref().filter(|_| self.state.in_copy) else {
            return Ok(None);
        };
        let now = self.snapshot(Side::Copy).await?;
        let args = ["diff-tree", "-p", "-r", "--no-renames", "--no-color"];
        let args = [&args[..], &["--no-ext-diff", base, &now]].concat();
        let diff = self.git(Side::Merge, &args, b"").await?;
        Ok(Some(String::from_utf8_lossy(&diff).into_owned()))
    }

    /// Drops the open task, or takes the latest finished one back. Returns
    /// nothing if there is neither. Fails if the user has changed the same
    /// places since.
    pub async fn undo(&mut self) -> Result<Option<Outcome>> {
        let mut pending = self.pending().await?;
        // A landing that was cut short is finished now and taken back below.
        if pending.place != Place::Project {
            pending.place = Place::Copy;
            self.close()?;
            return Ok(Some(pending));
        }
        let Some((before, after)) = self.state.applied.last().cloned() else {
            return Ok(None);
        };
        let held = self.lock_project().await?;
        let merged = self.land(&held, &after, &before, false).await?;
        let files = self.changes(&before, &after).await?;
        if !merged.conflicts.is_empty() {
            return Ok(Some(Outcome {
                files,
                place: Place::Conflict(merged.conflicts),
            }));
        }
        self.state.applied.pop();
        self.save()?;
        Ok(Some(Outcome {
            files,
            place: Place::Project,
        }))
    }

    fn save(&self) -> Result<()> {
        let text = serde_json::to_vec(&self.state).map_err(|e| e.to_string())?;
        write_safely(&self.dir.join("workspace.json"), &text)
    }

    /// Records all files of a folder as a tree.
    async fn snapshot(&self, side: Side) -> Result<String> {
        self.add(side, &["-A", "."], b"").await?;
        let more = self.ignored(side, |name, folder| {
            let small = |m: std::fs::Metadata| m.is_file() && m.len() <= MAX_IGNORED;
            !name.ends_with('/') && folder.join(name).symlink_metadata().is_ok_and(small)
        });
        let mut more = more.await?;
        more.truncate(MAX_IGNORED_FILES);
        // The project's repository may contain files that it ignores.
        let args = ["ls-files", "-z", "-c", "-i", "--exclude-standard"];
        let known = git(&self.project, &args).await.unwrap_or_default();
        let folder = self.folder(side);
        let known = known.split('\0').filter(|n| !n.is_empty());
        more.extend(known.filter(|n| folder.join(n).exists()).map(String::from));
        if !more.is_empty() {
            let args = ["-f", "--pathspec-from-file=-", "--pathspec-file-nul"];
            self.add(side, &args, more.join("\0").as_bytes()).await?;
        }
        if side == Side::Project {
            let files = self.text(side, &["ls-files", "-s"]).await?;
            if files.lines().any(|line| line.starts_with("160000 ")) {
                return Err(NESTED.into());
            }
        }
        self.text(side, &["write-tree"]).await
    }

    /// Files that cannot be read stay as they were.
    async fn add(&self, side: Side, args: &[&str], input: &[u8]) -> Result<()> {
        let args = [&["add", "--ignore-errors"], args].concat();
        let output = self.run(side, &args, input).await?;
        let error = String::from_utf8_lossy(&output.stderr);
        if side == Side::Project && error.contains("does not have a commit checked out") {
            return Err(NESTED.into());
        }
        match output.status.code() {
            Some(0 | 1) => Ok(()),
            _ => Err(format!("git add: {}", error.trim())),
        }
    }

    /// Files and folders that Git ignores and that pass the filter. Folders
    /// end with a slash, and what is in them is not listed.
    async fn ignored(
        &self,
        side: Side,
        filter: impl Fn(&str, &Path) -> bool,
    ) -> Result<Vec<String>> {
        let args = [
            "ls-files",
            "-z",
            "-o",
            "-i",
            "--exclude-standard",
            "--directory",
        ];
        let names = self.text(side, &args).await?;
        let folder = self.folder(side);
        let names = names.split('\0').filter(|n| !n.is_empty());
        Ok(names
            .filter(|n| filter(n, &folder))
            .map(String::from)
            .collect())
    }

    /// Makes the copy equal to a tree. Ignored folders in it stay, such as
    /// packages the agent has installed.
    async fn reset_copy(&self, tree: &str) -> Result<()> {
        let args = ["read-tree", "--reset", "-u", tree];
        self.git(Side::Copy, &args, b"").await?;
        // Removes what is in the way; whatever resists does no harm.
        let _ = self.git(Side::Copy, &["clean", "-fdq"], b"").await;
        #[cfg(unix)]
        self.copy_packages().await?;
        Ok(())
    }

    #[cfg(unix)]
    async fn copy_packages(&self) -> Result<()> {
        let is_package = |name: &str, _: &Path| {
            let name = name.strip_suffix('/').unwrap_or("");
            PACKAGES.contains(&name.rsplit('/').next().unwrap_or(""))
        };
        let names = self.ignored(Side::Project, is_package).await?;
        if !names.is_empty() {
            let mut cmd = Command::new("cp");
            cmd.args(["-au", "--reflink=auto", "--parents", "--"])
                .args(names.iter().map(|n| n.trim_end_matches('/')))
                .arg(self.copy())
                .current_dir(&self.project)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // Without them, commands say what they miss.
            let _ = cmd.status().await;
        }
        Ok(())
    }

    /// Puts the step from `base` to `theirs` on top of the project.
    async fn merge(&self, held: &Held, base: &str, theirs: &str) -> Result<Merged> {
        let before = self.project_tree(held).await?;
        let wanted = self.compare(base, theirs).await?;
        let mut ours = self.compare(base, &before).await?;
        let mut conflicts = Vec::new();
        let mut list = Vec::new();
        for (name, (old, new)) in wanted {
            let current = ours.remove(&name).map_or(old.clone(), |(_, now)| now);
            // Something that was not copied, such as a big file.
            let is_file = |m: std::fs::Metadata| !m.is_dir();
            let is_kept = || {
                self.project
                    .join(&name)
                    .symlink_metadata()
                    .is_ok_and(is_file)
            };
            let result = if current == new || current.is_none() && is_kept() {
                continue;
            } else if current == old {
                new
            } else {
                let merged = self.merge_file(&current, &old, &new).await?;
                let clean = merged.as_ref().is_some_and(|(_, clean)| *clean);
                if !clean {
                    // Nobody should have to sort out logs and the like.
                    let args = ["check-ignore", "-q", "--no-index", "--", &name];
                    let output = self.run(Side::Project, &args, b"").await?;
                    if output.status.success() {
                        continue;
                    }
                    conflicts.push(name.clone());
                }
                merged.map_or(current, |(entry, _)| Some(entry))
            };
            let (mode, object) = result.unwrap_or_else(|| ("0".into(), "0".repeat(40)));
            list.extend_from_slice(format!("{mode} {object}\t{name}\0").as_bytes());
        }
        self.git(Side::Merge, &["read-tree", &before], b"").await?;
        let args = ["update-index", "-z", "--index-info"];
        self.git(Side::Merge, &args, &list).await?;
        let after = self.text(Side::Merge, &["write-tree"]).await?;
        Ok(Merged {
            before,
            after,
            conflicts,
        })
    }

    /// Merges three versions of a file and tells whether that worked without
    /// a conflict. Nothing comes back if it is not possible at all.
    async fn merge_file(
        &self,
        ours: &Entry,
        base: &Entry,
        theirs: &Entry,
    ) -> Result<Option<((String, String), bool)>> {
        let is_file = |entry: &&(String, String)| entry.0.starts_with("100");
        let pair = (
            ours.as_ref().filter(is_file),
            theirs.as_ref().filter(is_file),
        );
        let (Some(ours), Some(theirs)) = pair else {
            return Ok(None);
        };
        let mut paths = Vec::new();
        for (label, entry) in [
            ("project", Some(ours)),
            ("before", base.as_ref()),
            ("agent", Some(theirs)),
        ] {
            let content = match entry {
                Some((_, object)) => {
                    self.git(Side::Merge, &["cat-file", "blob", object], b"")
                        .await?
                }
                None => Vec::new(),
            };
            let path = self.dir.join(format!("merge-{label}"));
            std::fs::write(&path, content).map_err(|e| format!("{}: {e}", path.display()))?;
            paths.push(path.to_string_lossy().into_owned());
        }
        let labels = ["-L", "project", "-L", "before", "-L", "agent"];
        let files: Vec<&str> = paths.iter().map(String::as_str).collect();
        let args = [&["merge-file", "-p"][..], &labels, &files].concat();
        let output = self.run(Side::Merge, &args, b"").await?;
        for path in &paths {
            let _ = std::fs::remove_file(path);
        }
        // The number of conflicts, or an error, such as for binary files.
        let clean = match output.status.code() {
            Some(0) => true,
            Some(1..=127) => false,
            _ => return Ok(None),
        };
        let args = ["hash-object", "-w", "--stdin"];
        let object = self.git(Side::Merge, &args, &output.stdout).await?;
        let object = String::from_utf8_lossy(&object).trim().to_string();
        Ok(Some(((theirs.0.clone(), object), clean)))
    }

    /// Writes the changed files into the project. Git refuses, without
    /// changing anything, if one of them is no longer as it was.
    async fn update_project(&self, _held: &Held, merged: &Merged) -> Result<()> {
        let args = ["read-tree", "-m", "-u", &merged.before, &merged.after];
        self.git(Side::Project, &args, b"").await.map(|_| ())
    }

    /// Files that differ between two trees, each with both versions.
    async fn compare(&self, old: &str, new: &str) -> Result<BTreeMap<String, (Entry, Entry)>> {
        let args = ["diff-tree", "-r", "-z", "--no-renames", old, new];
        let text = self.text(Side::Merge, &args).await?;
        let mut parts = text.split('\0');
        let mut files = BTreeMap::new();
        while let (Some(info), Some(name)) = (parts.next(), parts.next()) {
            let info: Vec<&str> = info.trim_start_matches(':').split(' ').collect();
            let [old_mode, new_mode, old, new, _] = info[..] else {
                return Err(format!("Unverständliche Antwort von Git: {info:?}"));
            };
            let entry = |mode: &str, object: &str| {
                (mode != "000000").then(|| (mode.to_string(), object.to_string()))
            };
            files.insert(
                name.to_string(),
                (entry(old_mode, old), entry(new_mode, new)),
            );
        }
        Ok(files)
    }

    async fn changes(&self, old: &str, new: &str) -> Result<Vec<FileChange>> {
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--numstat",
            "--no-renames",
            old,
            new,
        ];
        let text = self.text(Side::Merge, &args).await?;
        let mut files = Vec::new();
        for line in text.split('\0') {
            let parts: Vec<&str> = line.splitn(3, '\t').collect();
            if let [added, removed, name] = parts[..] {
                files.push(FileChange {
                    name: name.into(),
                    added: added.parse().unwrap_or(0),
                    removed: removed.parse().unwrap_or(0),
                });
            }
        }
        Ok(files)
    }

    fn folder(&self, side: Side) -> PathBuf {
        match side {
            Side::Project => self.project.clone(),
            Side::Copy | Side::Merge => self.copy(),
        }
    }

    fn index(&self, side: Side) -> PathBuf {
        self.dir.join(match side {
            Side::Project => "project.index",
            Side::Copy => "copy.index",
            Side::Merge => "merge.index",
        })
    }

    async fn text(&self, side: Side, args: &[&str]) -> Result<String> {
        let text = self.git(side, args, b"").await?;
        Ok(String::from_utf8_lossy(&text).trim_end_matches('\n').into())
    }

    async fn git(&self, side: Side, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
        let output = self.run(side, args, input).await?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(format!("git {}: {}", args[0], error.trim()));
        }
        Ok(output.stdout)
    }

    async fn run(&self, side: Side, args: &[&str], input: &[u8]) -> Result<std::process::Output> {
        let failed = |e: std::io::Error| format!("git {}: {e}", args[0]);
        let mut cmd = Command::new("git");
        // Nothing the user has set up for Git may change the copies.
        for setting in [
            "core.autocrlf=false",
            "core.safecrlf=false",
            "core.longpaths=true",
            "core.fsmonitor=false",
            "core.hooksPath=/dev/null",
            "core.splitIndex=false",
            "core.sparseCheckout=false",
            // Names in diffs as they are, not quoted.
            "core.quotePath=false",
            "gc.auto=0",
        ] {
            cmd.args(["-c", setting]);
        }
        for key in ["core.fileMode", "core.symlinks"] {
            cmd.args(["-c", &format!("{key}={}", cfg!(unix))]);
        }
        if args[0] == "add" && !self.index(side).exists() {
            // Files above this size share one file in the repository. With
            // all of them, the first copy takes a fraction of the time.
            cmd.args(["-c", "core.bigFileThreshold=1"]);
        }
        // Left behind if Agento or a cancelled step was killed. Nobody else
        // works here.
        let _ = std::fs::remove_file(self.index(side).with_extension("index.lock"));
        // The one step that must not stop halfway.
        let is_final = side == Side::Project && args[0] == "read-tree";
        // This command does not know them.
        let literal = if args[0] == "check-ignore" { "0" } else { "1" };
        let mut child = cmd
            .args(args)
            .current_dir(self.folder(side))
            .env("GIT_DIR", self.dir.join("repo"))
            .env("GIT_WORK_TREE", self.folder(side))
            .env("GIT_INDEX_FILE", self.index(side))
            .env("GIT_LITERAL_PATHSPECS", literal)
            .env("LC_ALL", "C")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .kill_on_drop(!is_final)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let stdin = child.stdin.take();
        let write = async move {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(input).await;
            }
        };
        let ((), output) = tokio::join!(write, child.wait_with_output());
        output.map_err(failed)
    }
}

struct Merged {
    before: String,
    after: String,
    conflicts: Vec<String>,
}

/// Asks the project's own repository. Settings that run programs are off: a
/// command in the container could have changed them in a submodule.
pub async fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(["--no-optional-locks", "-c", "core.quotepath=false"])
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "diff.ignoreSubmodules=all",
        ])
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    output.status.success().then_some(text)
}

/// The folder for data that belongs to the user and this computer.
pub fn data_dir() -> Option<PathBuf> {
    let var = |name: &str| Some(PathBuf::from(std::env::var_os(name)?)).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local").join("share")))
    };
    Some(base?.join("agento"))
}

/// A name for a project that is readable and belongs to it alone.
pub fn name_of(project: &Path) -> String {
    let name = project.file_name().unwrap_or_default().to_string_lossy();
    let is_plain = |c: &char| c.is_ascii_alphanumeric() || "._-".contains(*c);
    let name: String = name.chars().filter(is_plain).take(30).collect();
    let hash = Sha256::digest(project.to_string_lossy().as_bytes());
    let hash: String = hash.iter().take(5).map(|b| format!("{b:02x}")).collect();
    format!("agento-{name}-{hash}")
}

/// Replaces a file in one go, so that it is never half written. Every call
/// writes a file of its own first, because others may write at the same time.
pub fn write_safely(path: &Path, content: &[u8]) -> Result<()> {
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    let number = WRITES.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{number}.new", std::process::id()));
    let new = path.with_file_name(name);
    // Written through before it takes the place of the old one, so that a
    // crash leaves one of the two whole.
    let write = || {
        let mut file = File::create(&new)?;
        std::io::Write::write_all(&mut file, content)?;
        file.sync_all()
    };
    let result = write().and_then(|()| replace(&new, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result.map_err(|e| format!("{}: {e}", path.display()))
}

/// Windows refuses for a moment to replace a file that somebody else is
/// replacing or reading at the same time.
fn replace(new: &Path, path: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(new, path) {
            Err(e)
                if cfg!(windows)
                    && e.kind() == std::io::ErrorKind::PermissionDenied
                    && tries < 5 =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

/// Deletes the copy in a folder and Git's list of its files, which the next
/// task makes anew.
fn remove_copy(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("copy.index"));
    let _ = std::fs::remove_dir_all(dir.join("copy"));
}

/// The copies may contain what other users must not read.
fn create_private(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Whether a file still contains both versions of a place. The side of
/// the project was called `user` up to 0.5, and its conflicts may still be
/// open.
fn has_markers(path: &Path) -> bool {
    let content = std::fs::read(path).unwrap_or_default();
    let mut lines = content.split(|b| *b == b'\n');
    lines.any(|line| matches!(line.trim_ascii_end(), b"<<<<<<< project" | b"<<<<<<< user"))
}

const NESTED: &str =
    "Im Projekt liegt inzwischen ein weiteres Git-Repository. Nach einem Neustart \
    arbeitet Agento hier ohne Arbeitskopie.";

/// All that is copied, and repositories inside. The rules are those Git
/// follows in our repository: not those of folders above the project, and
/// not `.ignore` files.
fn walk(root: &Path) -> WalkBuilder {
    let mut walk = WalkBuilder::new(root);
    walk.hidden(false)
        .require_git(false)
        .parents(false)
        .ignore(false);
    walk.filter_entry(|entry| {
        let name = entry.file_name().to_string_lossy();
        // The project's own repository is fine.
        !(JUNK.contains(&&*name) || entry.depth() == 1 && name == ".git")
    });
    walk
}

/// The repositories inside a project, also those Git ignores, relative to it.
pub fn repositories(project: &Path) -> Vec<PathBuf> {
    let mut walk = WalkBuilder::new(project);
    walk.standard_filters(false).filter_entry(|entry| {
        let name = entry.file_name().to_string_lossy();
        let in_git = entry.path().parent().and_then(Path::file_name) == Some(".git".as_ref());
        !(JUNK.contains(&&*name) || in_git || entry.depth() == 1 && name == ".git")
    });
    let found = walk
        .build()
        .flatten()
        .filter(|entry| entry.file_name() == ".git");
    found
        .filter_map(|entry| Some(entry.path().strip_prefix(project).ok()?.to_path_buf()))
        .collect()
}

/// Finds out whether a project can be copied, and how big it is.
fn check(project: &Path) -> Result<u64> {
    if project.join(".gitmodules").exists() {
        return Err("Es enthält Git-Submodule.".into());
    }
    let (mut files, mut bytes) = (0, 0);
    for entry in walk(project).build().flatten() {
        if entry.file_name() == ".git" {
            return Err("Es enthält ein weiteres Git-Repository.".into());
        }
        if entry.file_type().is_some_and(|t| t.is_file()) {
            files += 1;
            bytes += entry.metadata().map_or(0, |m| m.len());
        }
        if files > MAX_FILES || bytes > MAX_BYTES {
            return Err("Es ist zu groß zum Kopieren.".into());
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::temp_project;
    use std::io::Read;
    use std::sync::atomic::AtomicBool;

    struct Test {
        project: PathBuf,
        space: Workspace,
    }

    impl Test {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let root = temp_project(name);
            let project = root.join("project");
            std::fs::create_dir(&project).unwrap();
            for (name, content) in files {
                write(&project.join(name), content);
            }
            let space = Workspace::open(&project, &root.join("data"), false).unwrap();
            Test { project, space }
        }

        fn project(&self, name: &str) -> String {
            std::fs::read_to_string(self.project.join(name)).unwrap_or("-".into())
        }

        fn copy(&self, name: &str) -> String {
            std::fs::read_to_string(self.space.copy().join(name)).unwrap_or("-".into())
        }

        /// Another agent at the same project, with a folder of its own.
        fn agent(&self) -> Workspace {
            let data = self.project.parent().unwrap().join("data");
            Workspace::open(&self.project, &data, true).unwrap()
        }
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn names(outcome: &Outcome) -> Vec<String> {
        let name = |f: &FileChange| format!("{} +{} -{}", f.name, f.added, f.removed);
        outcome.files.iter().map(name).collect()
    }

    #[tokio::test]
    async fn the_project_changes_only_at_the_end() {
        let files = [
            ("a.txt", "1\r\n2\r\n"),
            ("old/b.txt", "b\n"),
            ("ä c.txt", "c\n"),
        ];
        let mut t = Test::new("space-end", &files);
        let dir = t.space.begin(true).await.unwrap();
        assert_eq!(dir, t.space.copy());
        assert_eq!(t.copy("a.txt"), "1\r\n2\r\n");
        assert_eq!(t.copy("ä c.txt"), "c\n");
        write(&dir.join("a.txt"), "1\r\n2\r\n3\r\n");
        write(&dir.join("new/d.txt"), "d\n");
        std::fs::remove_file(dir.join("old/b.txt")).unwrap();
        assert_eq!(
            (t.project("a.txt"), t.project("new/d.txt")),
            ("1\r\n2\r\n".into(), "-".into())
        );
        let diff = t.space.diff().await.unwrap().unwrap();
        assert!(diff.contains("+3") && diff.contains("new file"), "{diff}");

        let outcome = t.space.finish().await.unwrap();
        assert_eq!(outcome.place, Place::Project);
        assert_eq!(
            names(&outcome),
            ["a.txt +1 -0", "new/d.txt +1 -0", "old/b.txt +0 -1"]
        );
        assert_eq!(t.project("a.txt"), "1\r\n2\r\n3\r\n");
        assert_eq!(
            (t.project("new/d.txt"), t.project("old/b.txt")),
            ("d\n".into(), "-".into())
        );
        assert!(!t.project.join("old").exists() && !t.project.join(".git").exists());
        assert!(t.space.diff().await.unwrap().is_none());

        let undone = t.space.undo().await.unwrap().unwrap();
        assert_eq!(undone.files.len(), 3);
        assert_eq!(
            (t.project("a.txt"), t.project("old/b.txt")),
            ("1\r\n2\r\n".into(), "b\n".into())
        );
        assert!(!t.project.join("new").exists());
        assert!(t.space.undo().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn changes_at_the_same_time_are_merged() {
        let text = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let mut t = Test::new("space-merge", &[("a.txt", text), ("b.txt", "b\n")]);
        let dir = t.space.begin(true).await.unwrap();
        write(&dir.join("a.txt"), &text.replace('9', "agent"));
        write(&t.project.join("a.txt"), &text.replace('1', "user"));
        write(&t.project.join("b.txt"), "mine\n");
        let outcome = t.space.finish().await.unwrap();
        assert_eq!(outcome.place, Place::Project);
        assert_eq!(names(&outcome), ["a.txt +1 -1"]);
        let both = text.replace('9', "agent").replace('1', "user");
        assert_eq!(
            (t.project("a.txt"), t.project("b.txt")),
            (both, "mine\n".into())
        );
        t.space.undo().await.unwrap().unwrap();
        assert_eq!(t.project("a.txt"), text.replace('1', "user"));
    }

    #[tokio::test]
    async fn conflicts_leave_the_project_alone() {
        let mut t = Test::new(
            "space-conflict",
            &[("a.txt", "1\n"), ("b.txt", "b\n"), ("c.txt", "c\n")],
        );
        let dir = t.space.begin(true).await.unwrap();
        for (name, content) in [
            ("a.txt", "agent\n"),
            ("b.txt", "agent\n"),
            ("c.txt", "agent\n"),
        ] {
            write(&dir.join(name), content);
        }
        write(&t.project.join("a.txt"), "user\n");
        std::fs::remove_file(t.project.join("b.txt")).unwrap();
        let outcome = t.space.finish().await.unwrap();
        let files = vec!["a.txt".to_string(), "b.txt".to_string()];
        assert_eq!(outcome.place, Place::Conflict(files));
        assert_eq!(
            (t.project("a.txt"), t.project("c.txt")),
            ("user\n".into(), "c\n".into())
        );
        let both = t.copy("a.txt");
        assert!(
            both.contains("<<<<<<< project\nuser\n") && both.contains("agent\n>>>>>>> agent"),
            "{both}"
        );
        assert_eq!(
            (t.copy("b.txt"), t.copy("c.txt")),
            ("-".into(), "agent\n".into())
        );

        // The agent sorts it out, and everything gets into the project.
        assert_eq!(t.space.begin(true).await.unwrap(), dir);
        let outcome = t.space.finish().await.unwrap();
        assert_eq!(outcome.place, Place::Conflict(vec!["a.txt".into()]));
        assert_eq!(t.project("c.txt"), "c\n");
        write(&dir.join("a.txt"), "user and agent\n");
        assert_eq!(t.space.finish().await.unwrap().place, Place::Project);
        assert_eq!(
            (t.project("a.txt"), t.project("c.txt")),
            ("user and agent\n".into(), "agent\n".into())
        );

        // What has changed since is not taken back.
        write(&t.project.join("a.txt"), "mine\n");
        let undone = t.space.undo().await.unwrap().unwrap();
        assert_eq!(undone.place, Place::Conflict(vec!["a.txt".into()]));
        assert_eq!(
            (t.project("a.txt"), t.project("c.txt")),
            ("mine\n".into(), "agent\n".into())
        );
    }

    #[tokio::test]
    async fn an_open_task_survives_a_restart() {
        let mut t = Test::new("space-restart", &[("a.txt", "1\n")]);
        let dir = t.space.begin(true).await.unwrap();
        write(&dir.join("a.txt"), "2\n");
        let data = t.project.parent().unwrap().join("data");
        // A second Agento gets a folder of its own.
        let other = Workspace::open(&t.project, &data, false).unwrap();
        assert_ne!(other.dir(), t.space.dir());
        drop(other);
        drop(t.space);
        let fresh = Workspace::open(&t.project, &data, true).unwrap();
        assert!(!fresh.is_open());
        let dir2 = fresh.dir().to_path_buf();
        Workspace::set_unfinished(&dir2, true);
        drop(fresh);
        let third = Workspace::open(&t.project, &data, true).unwrap();
        assert_ne!(third.dir(), dir2);
        drop(third);
        Workspace::set_unfinished(&dir2, false);
        // Processes that other tests are just starting hold the lock too.
        let mut space = loop {
            let space = Workspace::open(&t.project, &data, false).unwrap();
            if space.is_open() {
                break space;
            }
            drop(space);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(names(&space.pending().await.unwrap()), ["a.txt +1 -1"]);
        let undone = space.undo().await.unwrap().unwrap();
        assert_eq!((undone.place, undone.files.len()), (Place::Copy, 1));
        assert!(!space.is_open());
        // The next task begins with the project as it is.
        space.begin(true).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1\n");
        assert_eq!(space.pending().await.unwrap().place, Place::Project);
    }

    #[tokio::test]
    async fn ignored_files_are_handled_by_size_and_kind() {
        let files = [
            (".gitignore", ".env\nbuild/\n*.log\n"),
            (".env", "KEY=1\n"),
            ("build/out.txt", "x\n"),
            ("node_modules/p/index.js", "p\n"),
            ("a.txt", "a\n"),
        ];
        let mut t = Test::new("space-ignored", &files);
        write(&t.project.join("big.log"), &"x".repeat(2 << 20));
        let dir = t.space.begin(true).await.unwrap();
        assert_eq!(
            (t.copy(".env"), t.copy("build/out.txt"), t.copy("big.log")),
            ("KEY=1\n".into(), "-".into(), "-".into())
        );
        assert_eq!(t.copy("node_modules/p/index.js") == "p\n", cfg!(unix));
        write(&dir.join(".env"), "KEY=2\n");
        write(&dir.join("build/new.txt"), "y\n");
        write(&dir.join("node_modules/q/index.js"), "q\n");
        let outcome = t.space.finish().await.unwrap();
        assert_eq!(names(&outcome), [".env +1 -1"]);
        assert_eq!(
            (t.project(".env"), t.project("build/new.txt")),
            ("KEY=2\n".into(), "-".into())
        );
        // Installed packages are still there for the next task.
        t.space.begin(true).await.unwrap();
        assert_eq!(t.copy("node_modules/q/index.js"), "q\n");
    }

    #[tokio::test]
    async fn files_that_were_not_copied_are_safe() {
        let mut t = Test::new(
            "space-kept",
            &[(".gitignore", "*.db\n*.log\n"), ("b.log", "1\n")],
        );
        let big = "x".repeat(2 << 20);
        write(&t.project.join("a.db"), &big);
        let dir = t.space.begin(true).await.unwrap();
        for name in ["a.db", "b.log", "c.db"] {
            write(&dir.join(name), "agent\n");
        }
        write(&t.project.join("b.log"), "2\n");
        let outcome = t.space.finish().await.unwrap();
        assert_eq!(
            (outcome.place == Place::Project, names(&outcome)),
            (true, vec!["c.db +1 -0".into()])
        );
        assert_eq!(
            (t.project("a.db") == big, t.project("b.log")),
            (true, "2\n".into())
        );
    }

    #[tokio::test]
    async fn new_repositories_become_folders() {
        let mut t = Test::new("space-nested", &[("a.txt", "1\n")]);
        let dir = t.space.begin(true).await.unwrap();
        for name in ["empty", "full"] {
            write(&dir.join(name).join("x.txt"), "x\n");
            git(&dir.join(name), &["init", "-q"]).await.unwrap();
        }
        let diff = t.space.diff().await.unwrap().unwrap();
        assert!(!diff.contains("x.txt"), "{diff}");
        let user = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let commit = [&user[..], &["commit", "-q", "--allow-empty", "-m", "x"]].concat();
        for name in ["empty", "full"] {
            git(&dir.join(name), &commit).await.unwrap();
        }
        assert!(t
            .space
            .diff()
            .await
            .unwrap()
            .unwrap()
            .contains("Subproject"));
        std::fs::remove_dir_all(dir.join("empty/.git")).unwrap();
        git(&dir.join("empty"), &["init", "-q"]).await.unwrap();
        write(&dir.join("a.txt"), "2\n");
        let outcome = t.space.finish().await.unwrap();
        assert_eq!(
            names(&outcome),
            ["a.txt +1 -1", "empty/x.txt +1 -0", "full/x.txt +1 -0"]
        );
        assert_eq!(t.project("full/x.txt"), "x\n");
        assert!(!t.project.join("full/.git").exists());
    }

    #[tokio::test]
    async fn the_repository_starts_over_when_it_is_too_big() {
        let mut t = Test::new("space-tidy", &[("a.txt", "1\n")]);
        t.space.begin(true).await.unwrap();
        write(&t.space.copy().join("a.txt"), "2\n");
        t.space.finish().await.unwrap();
        t.space.tidy().await.unwrap();
        assert_eq!(t.space.state.applied.len(), 1);
        for i in 0..5 {
            let junk = std::fs::File::create(
                t.space
                    .dir()
                    .join("repo/objects/00")
                    .join(format!("{i:038}")),
            );
            let junk = junk.or_else(|_| {
                std::fs::create_dir(t.space.dir().join("repo/objects/00"))?;
                std::fs::File::create(t.space.dir().join(format!("repo/objects/00/{i:038}")))
            });
            std::io::copy(&mut std::io::repeat(1).take(60 << 20), &mut junk.unwrap()).unwrap();
        }
        t.space.tidy().await.unwrap();
        assert!(t.space.state.applied.is_empty());
        write(&t.project.join("b.txt"), "b\n");
        t.space.begin(true).await.unwrap();
        assert_eq!(
            (t.copy("a.txt"), t.copy("b.txt")),
            ("2\n".into(), "b\n".into())
        );
        assert_eq!(t.space.finish().await.unwrap().files, []);
    }

    #[tokio::test]
    async fn works_next_to_a_repository_without_touching_it() {
        let mut t = Test::new(
            "space-git",
            &[
                ("a.txt", "1\n"),
                (".gitignore", "kept/\n"),
                ("kept/k.txt", "k\n"),
            ],
        );
        for args in [&["init", "-q"][..], &["add", "-f", "kept/k.txt", "a.txt"]] {
            git(&t.project, args).await.unwrap();
        }
        let index = std::fs::read(t.project.join(".git/index")).unwrap();
        let dir = t.space.begin(true).await.unwrap();
        // Tracked although it is ignored.
        assert_eq!(t.copy("kept/k.txt"), "k\n");
        write(&dir.join("a.txt"), "2\n");
        write(&dir.join("kept/k.txt"), "2\n");
        let outcome = t.space.finish().await.unwrap();
        assert_eq!(names(&outcome), ["a.txt +1 -1", "kept/k.txt +1 -1"]);
        assert_eq!(std::fs::read(t.project.join(".git/index")).unwrap(), index);

        std::fs::create_dir(t.project.join("inner")).unwrap();
        git(&t.project.join("inner"), &["init", "-q"])
            .await
            .unwrap();
        write(&t.project.join("inner/x.txt"), "x\n");
        let data = t.project.parent().unwrap().join("data2");
        assert!(Workspace::open(&t.project, &data, false).is_err());
        assert_eq!(t.space.begin(true).await.unwrap_err(), NESTED);
    }

    #[tokio::test]
    async fn work_in_the_project_itself_can_be_taken_back() {
        let mut t = Test::new("space-direct", &[("a.txt", "1\n")]);
        assert_eq!(t.space.begin(false).await.unwrap(), t.project);
        write(&t.project.join("a.txt"), "2\n");
        assert!(!t.space.is_open() && t.space.diff().await.unwrap().is_none());
        assert_eq!(names(&t.space.finish().await.unwrap()), ["a.txt +1 -1"]);
        t.space.undo().await.unwrap().unwrap();
        assert_eq!(t.project("a.txt"), "1\n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_copies_of_one_project_land_at_the_same_time() {
        let t = Test::new("space-together", &[("a.txt", "a\n")]);
        let (mut one, mut two) = (t.agent(), t.agent());
        for (space, name) in [(&mut one, "one.txt"), (&mut two, "two.txt")] {
            let dir = space.begin(true).await.unwrap();
            write(&dir.join(name), "new\n");
        }
        let (first, second) = tokio::join!(one.finish(), two.finish());
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(
            (names(&first), first.place),
            (vec!["one.txt +1 -0".into()], Place::Project)
        );
        assert_eq!(
            (names(&second), second.place),
            (vec!["two.txt +1 -0".into()], Place::Project)
        );
        assert_eq!(
            (t.project("one.txt"), t.project("two.txt")),
            ("new\n".into(), "new\n".into())
        );
    }

    #[tokio::test]
    async fn the_same_lines_changed_by_two_tasks_stop_the_later_one() {
        let t = Test::new("space-rivals", &[("a.txt", "1\n")]);
        let (mut one, mut two) = (t.agent(), t.agent());
        for (space, content) in [(&mut one, "one\n"), (&mut two, "two\n")] {
            let dir = space.begin(true).await.unwrap();
            write(&dir.join("a.txt"), content);
        }
        assert_eq!(one.finish().await.unwrap().place, Place::Project);
        let outcome = two.finish().await.unwrap();
        assert_eq!(outcome.place, Place::Conflict(vec!["a.txt".into()]));
        assert_eq!(t.project("a.txt"), "one\n");
        assert!(two.is_open() && has_markers(&two.copy().join("a.txt")));
    }

    #[test]
    fn open_conflicts_of_0_5_are_still_recognised() {
        let root = temp_project("space-markers");
        let file = root.join("a.txt");
        for (head, marked) in [("project", true), ("user", true), ("agent", false)] {
            write(
                &file,
                &format!("<<<<<<< {head}\n1\n=======\n2\n>>>>>>> agent\n"),
            );
            assert_eq!(has_markers(&file), marked, "{head}");
        }
    }

    #[tokio::test]
    async fn an_earlier_task_can_be_taken_back_after_a_later_one_landed() {
        let t = Test::new("space-order", &[("a.txt", "a\n")]);
        let (mut one, mut two) = (t.agent(), t.agent());
        for (space, name) in [(&mut one, "one.txt"), (&mut two, "two.txt")] {
            let dir = space.begin(true).await.unwrap();
            write(&dir.join(name), "new\n");
        }
        one.finish().await.unwrap();
        two.finish().await.unwrap();
        let undone = one.undo().await.unwrap().unwrap();
        assert_eq!(
            (names(&undone), undone.place),
            (vec!["one.txt +1 -0".into()], Place::Project)
        );
        assert_eq!(
            (t.project("one.txt"), t.project("two.txt")),
            ("-".into(), "new\n".into())
        );
    }

    #[tokio::test]
    async fn a_landing_cut_short_is_finished_on_the_next_start() {
        let mut t = Test::new("space-cut", &[("a.txt", "1\n")]);
        let dir = t.space.begin(true).await.unwrap();
        write(&dir.join("a.txt"), "2\n");
        // What `finish` does until Agento is killed.
        let base = t.space.state.base.clone().unwrap();
        let after = t.space.snapshot(Side::Copy).await.unwrap();
        let held = t.space.lock_project().await.unwrap();
        let merged = t.space.merge(&held, &base, &after).await.unwrap();
        let step = (merged.before.clone(), merged.after.clone());
        t.space.state.landing = Some(step.clone());
        t.space.save().unwrap();
        t.space.update_project(&held, &merged).await.unwrap();
        drop(held);
        assert_eq!(t.project("a.txt"), "2\n");
        let Test { project, space } = t;
        drop(space);

        let data = project.parent().unwrap().join("data");
        // Processes that other tests are just starting hold the lock too.
        let space = loop {
            let space = Workspace::open(&project, &data, false).unwrap();
            if space.is_open() {
                break space;
            }
            drop(space);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let mut t = Test { project, space };
        let outcome = t.space.pending().await.unwrap();
        assert_eq!(
            (names(&outcome), outcome.place),
            (vec!["a.txt +1 -1".into()], Place::Project)
        );
        assert!(!t.space.is_open() && t.space.state.landing.is_none());
        assert_eq!(t.space.state.applied.last(), Some(&step));
        t.space.undo().await.unwrap().unwrap();
        assert_eq!(t.project("a.txt"), "1\n");
    }

    #[tokio::test]
    async fn a_landing_cut_short_counts_although_others_landed_since() {
        let mut t = Test::new("space-cut-others", &[("a.txt", "1\n"), ("b.txt", "b\n")]);
        let dir = t.space.begin(true).await.unwrap();
        write(&dir.join("a.txt"), "2\n");
        let base = t.space.state.base.clone().unwrap();
        let after = t.space.snapshot(Side::Copy).await.unwrap();
        let held = t.space.lock_project().await.unwrap();
        let merged = t.space.merge(&held, &base, &after).await.unwrap();
        let step = (merged.before.clone(), merged.after.clone());
        t.space.state.landing = Some(step.clone());
        t.space.update_project(&held, &merged).await.unwrap();
        drop(held);
        // Another agent brings in its change before this one starts again.
        write(&t.project.join("b.txt"), "other\n");

        let outcome = t.space.pending().await.unwrap();
        assert_eq!(outcome.place, Place::Project);
        assert_eq!(t.space.state.applied.last(), Some(&step));
        t.space.undo().await.unwrap().unwrap();
        assert_eq!(
            (t.project("a.txt"), t.project("b.txt")),
            ("1\n".into(), "other\n".into())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_task_waits_for_the_project_lock() {
        let t = Test::new("space-wait", &[("a.txt", "a\n")]);
        let mut two = t.agent();
        // Those who wait say for whom, as far as this process knows.
        let told = Arc::new(Mutex::new(Vec::new()));
        let seen = told.clone();
        two.watch(move |event| {
            let text = match event {
                Event::Waiting(Wait::Landing(holder)) => format!("{holder:?}"),
                Event::Waited => "Waited".into(),
                _ => return,
            };
            seen.lock().unwrap().push(text);
        });
        // Until the task has told so many times.
        let heard = |times: usize| {
            let told = told.clone();
            async move {
                while told.lock().unwrap().len() < times {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        };

        // In this process.
        let dir = two.begin(true).await.unwrap();
        write(&dir.join("two.txt"), "new\n");
        let held = t.space.lock_project().await.unwrap();
        let release = async {
            heard(1).await;
            assert_eq!(t.project("two.txt"), "-");
            drop(held);
        };
        let (outcome, ()) = tokio::join!(two.finish(), release);
        assert_eq!(outcome.unwrap().place, Place::Project);
        assert_eq!(t.project("two.txt"), "new\n");

        // From another process, which only the file tells.
        let dir = two.begin(true).await.unwrap();
        write(&dir.join("three.txt"), "new\n");
        let file = File::create(t.space.lock_path()).unwrap();
        file.try_lock().unwrap();
        let release = async {
            heard(3).await;
            assert_eq!(t.project("three.txt"), "-");
            drop(file);
        };
        let (outcome, ()) = tokio::join!(two.finish(), release);
        assert_eq!(outcome.unwrap().place, Place::Project);
        assert_eq!(t.project("three.txt"), "new\n");
        let holder = format!("{:?}", t.space.number());
        let told = told.lock().unwrap().clone();
        assert_eq!(told, [&*holder, "Waited", "None", "Waited"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn those_further_back_hear_when_the_holder_changes() {
        let t = Test::new("space-chain", &[("a.txt", "a\n")]);
        let (mut two, mut three) = (t.agent(), t.agent());
        let queued = Arc::new(AtomicBool::new(false));
        let waits = queued.clone();
        two.watch(move |_| waits.store(true, Ordering::SeqCst));
        let told = Arc::new(Mutex::new(Vec::new()));
        let seen = told.clone();
        three.watch(move |event| {
            let text = match event {
                Event::Waiting(Wait::Landing(holder)) => format!("{holder:?}"),
                Event::Waited => "Waited".into(),
                _ => return,
            };
            seen.lock().unwrap().push(text);
        });
        let heard = |times: usize| {
            let told = told.clone();
            async move {
                while told.lock().unwrap().len() < times {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        };

        let held = t.space.lock_project().await.unwrap();
        let second = async {
            let held = two.lock_project().await.unwrap();
            // Three names two while two has the turn; bounded, so that
            // silence fails the test instead of hanging it.
            let _ = tokio::time::timeout(Duration::from_secs(5), heard(2)).await;
            drop(held);
        };
        let third = async {
            // Behind two in the queue.
            while !queued.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let held = three.lock_project().await.unwrap();
            drop(held);
        };
        let release = async {
            heard(1).await;
            drop(held);
        };
        tokio::join!(second, third, release);
        let name = |space: &Workspace| format!("{:?}", space.number());
        let told = told.lock().unwrap().clone();
        assert_eq!(told, [name(&t.space), name(&two), "Waited".into()]);
    }

    #[tokio::test]
    async fn unfinished_folders_that_nobody_holds_are_found() {
        let t = Test::new("space-unfinished", &[("a.txt", "a\n")]);
        let data = t.project.parent().unwrap().join("data");
        let mut open = t.agent();
        open.begin(true).await.unwrap();
        let marked = t.agent();
        Workspace::set_unfinished(marked.dir(), true);
        let resting = t.agent();
        // Held, here or by another process, they are in use.
        assert!(Workspace::unfinished(&t.project, &data).is_empty());
        let mut wanted = [open.number(), marked.number()];
        wanted.sort();
        drop((open, marked, resting));
        let mut numbers = Vec::new();
        eventually(|| {
            let found = Workspace::unfinished(&t.project, &data);
            numbers = found.iter().map(Workspace::number).collect();
            numbers.len() == 2
        });
        assert_eq!(numbers, wanted);
    }

    /// Repeats `attempt` until it succeeds: on Linux, processes that other
    /// tests are just starting hold the locks of folders for a moment.
    fn eventually(mut attempt: impl FnMut() -> bool) {
        let limit = Instant::now() + Duration::from_secs(10);
        while !attempt() {
            assert!(Instant::now() < limit, "never succeeded");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[tokio::test]
    async fn copies_of_resting_folders_beyond_those_kept_are_deleted() {
        let t = Test::new("space-spare", &[("a.txt", "a\n")]);
        let data = t.project.parent().unwrap().join("data");
        let mut resting = Vec::new();
        for _ in 0..3 {
            let mut space = t.agent();
            space.begin(true).await.unwrap();
            space.finish().await.unwrap();
            resting.push(space);
        }
        let copies: Vec<PathBuf> = resting.iter().map(Workspace::copy).collect();
        let mut open = t.agent();
        open.begin(true).await.unwrap();
        let unfinished = open.copy();
        drop((resting, open));
        eventually(|| {
            Workspace::remove_spare_copies(&t.project, &data, 1);
            !copies[1].exists() && !copies[2].exists()
        });
        assert!(copies[0].join("a.txt").exists());
        assert!(unfinished.join("a.txt").exists());
        // Held by this test, so it stays too.
        assert!(t.space.copy().exists());
        // The next task in such a folder makes a new copy.
        let mut others = Vec::new();
        let mut again = loop {
            let space = t.agent();
            if space.copy() == copies[1] {
                break space;
            }
            assert!(others.len() < 50);
            others.push(space);
        };
        again.begin(true).await.unwrap();
        let copied = std::fs::read_to_string(copies[1].join("a.txt")).unwrap();
        assert_eq!(copied, "a\n");
    }

    #[test]
    fn many_threads_can_write_one_file_safely() {
        let root = temp_project("space-write");
        let path = root.join("session.json");
        let writers: Vec<_> = (0..8)
            .map(|writer| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for step in 0..50 {
                        write_safely(&path, format!("{writer} {step}").as_bytes()).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let mut written = (0..8).flat_map(|w| (0..50).map(move |s| format!("{w} {s}")));
        assert!(written.any(|content| content == text), "{text}");
        // Nothing is left behind.
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_folder_in_which_nothing_began_leaves_nothing_behind() {
        let root = temp_project("space-unused");
        let (project, data) = (root.join("project"), root.join("data"));
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        let home = data.join(name_of(&project));

        let mut space = Workspace::open(&project, &data, true).unwrap();
        assert!(space.scratch(true).is_some_and(|scratch| scratch.is_dir()));
        // A conversation is worth keeping, even without changes.
        space.discard_unused(true);
        assert!(space.dir().join("repo").exists());
        space.discard_unused(false);
        assert!(!home.exists(), "{:?}", std::fs::read_dir(&home).ok());

        let mut space = Workspace::open(&project, &data, true).unwrap();
        space.begin(false).await.unwrap();
        space.discard_unused(false);
        assert!(space.dir().join("repo").exists());
    }

    #[test]
    fn every_spelling_of_a_project_shares_one_lock() {
        let root = temp_project("space-lock");
        let (data, project, other) = (root.join("data"), root.join("project"), root.join("other"));
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::fs::create_dir(&other).unwrap();
        let lock = |path: PathBuf| Workspace::open(&path, &data, false).unwrap().lock_path();
        let path = lock(project.clone());
        assert_eq!(path.parent(), Some(&*data));
        assert_eq!(lock(project.join(".")), path);
        assert_eq!(lock(project.join("sub").join("..")), path);
        assert_ne!(lock(other), path);
    }
}
