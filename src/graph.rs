//! The tasks of a project and what became of them, in a file next to the
//! folders of its agents. Nothing about a task lives only in a process, so
//! that a run can end at any time and another can carry on.

use crate::config::Result;
use crate::workspace::write_safely;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Serialize, Deserialize, Clone, Copy, Default, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Waits for a worker, and for the tasks it builds on.
    #[default]
    Ready,
    Running,
    /// Its changes are in the project.
    Done,
    /// Not done, and no worker will try again by itself.
    Failed,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Task {
    pub id: usize,
    /// The task this one was made from, such as a goal.
    pub parent: Option<usize>,
    pub description: String,
    /// What the user wants, of which this task is a part.
    pub goal: String,
    /// How to check that it is done, as a command where possible.
    pub acceptance: String,
    /// Tasks that have to be done before this one starts.
    pub deps: Vec<usize>,
    /// Files and folders it is expected to change. Two tasks that share one
    /// do not run at the same time.
    pub files: Vec<String>,
    pub status: Status,
    /// How often a worker has taken it up.
    pub attempts: usize,
    /// What the worker reported, or why it failed.
    pub result: String,
    /// The folder of the agent that works on it, which tells whether a
    /// running task still has somebody.
    pub folder: Option<usize>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Graph {
    pub tasks: Vec<Task>,
}

impl Graph {
    /// Adds a task that can start at once, and returns its id.
    pub fn add(&mut self, description: &str) -> usize {
        let id = self.tasks.iter().map(|task| task.id).max().unwrap_or(0) + 1;
        self.tasks.push(Task {
            id,
            description: description.into(),
            ..Task::default()
        });
        id
    }

    pub fn get(&self, id: usize) -> Option<&Task> {
        self.tasks.iter().find(|task| task.id == id)
    }

    pub fn get_mut(&mut self, id: usize) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|task| task.id == id)
    }

    /// Whether any task still waits or runs.
    pub fn is_settled(&self) -> bool {
        let settled = |task: &Task| matches!(task.status, Status::Done | Status::Failed);
        self.tasks.iter().all(settled)
    }

    /// Fails the tasks that build on a failed or missing one: they would
    /// wait forever.
    pub fn fail_blocked(&mut self) {
        loop {
            let lost = |id: &usize| self.get(*id).is_none_or(|dep| dep.status == Status::Failed);
            let blocked = |task: &&Task| task.status == Status::Ready && task.deps.iter().any(lost);
            let Some(task) = self.tasks.iter().find(blocked) else {
                return;
            };
            let (id, dep) = (task.id, task.deps.iter().copied().find(|id| lost(id)));
            let task = self.get_mut(id).expect("just found");
            task.status = Status::Failed;
            task.result = format!(
                "Aufgabe {}, auf der sie aufbaut, ist nicht fertig geworden.",
                dep.unwrap_or(0)
            );
        }
    }

    /// Makes running tasks ready again whose agent is gone, as after a
    /// crash. `has_agent` tells for a folder whether somebody holds it.
    pub fn revive(&mut self, has_agent: impl Fn(usize) -> bool) {
        for task in &mut self.tasks {
            let alone = !task.folder.is_some_and(&has_agent);
            if task.status == Status::Running && alone {
                (task.status, task.folder) = (Status::Ready, None);
            }
        }
    }

    /// The tasks that can start now, in their order: ready, built on tasks
    /// that are done, and with files that no running task and no task
    /// before them in this list shares.
    pub fn startable(&self) -> Vec<usize> {
        let done = |id: &usize| self.get(*id).is_some_and(|dep| dep.status == Status::Done);
        let running = |task: &&Task| task.status == Status::Running;
        let mut taken: Vec<&[String]> = self.tasks.iter().filter(running).map(files).collect();
        let mut chosen = Vec::new();
        for task in &self.tasks {
            let free = !taken.iter().any(|other| overlap(&task.files, other));
            if task.status == Status::Ready && task.deps.iter().all(done) && free {
                taken.push(&task.files);
                chosen.push(task.id);
            }
        }
        chosen
    }
}

fn files(task: &Task) -> &[String] {
    &task.files
}

/// Whether two lists of paths share a file: the same path, or one that
/// lies in a folder of the other list.
fn overlap(a: &[String], b: &[String]) -> bool {
    let plain = |path: &String| {
        let path = path.trim().replace('\\', "/");
        let path = path.trim_start_matches("./").trim_end_matches('/');
        path.to_string()
    };
    let within = |inner: &str, outer: &str| {
        let rest = inner.strip_prefix(outer);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let (a, b): (Vec<_>, Vec<_>) = (a.iter().map(plain).collect(), b.iter().map(plain).collect());
    a.iter()
        .any(|x| b.iter().any(|y| within(x, y) || within(y, x)))
}

/// Where the graph of a project is kept. Several Agento processes may work
/// on one project, so every change reads the file anew and writes it back
/// while it holds a lock.
pub struct Store {
    /// Without a folder for data, the graph lives as long as the process.
    file: Option<PathBuf>,
    memory: Mutex<Graph>,
}

impl Store {
    /// `home` is the folder of the project among the data, if there is one.
    pub fn new(home: Option<&Path>) -> Self {
        Store {
            file: home.map(|home| home.join("graph.json")),
            memory: Mutex::default(),
        }
    }

    /// The graph as it is now. A file that cannot be read is an error and
    /// not an empty graph: writing that back would lose the tasks.
    pub fn read(&self) -> Result<Graph> {
        let Some(file) = &self.file else {
            let memory = self.memory.lock().unwrap();
            return Ok(Graph {
                tasks: memory.tasks.clone(),
            });
        };
        match std::fs::read(file) {
            Ok(text) => Ok(
                serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", file.display()))?
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Graph::default()),
            Err(e) => Err(format!("{}: {e}", file.display()).into()),
        }
    }

    /// Changes the graph and returns what `change` returns.
    pub fn change<T>(&self, change: impl FnOnce(&mut Graph) -> T) -> Result<T> {
        let Some(file) = &self.file else {
            return Ok(change(&mut self.memory.lock().unwrap()));
        };
        let failed = |e: std::io::Error| format!("{}: {e}", file.display());
        if let Some(home) = file.parent() {
            std::fs::create_dir_all(home).map_err(failed)?;
        }
        // Held for a moment only, so waiting for it blocks nobody for long.
        let lock = File::create(file.with_extension("lock")).map_err(failed)?;
        lock.lock().map_err(failed)?;
        let mut graph = self.read()?;
        let result = change(&mut graph);
        write_safely(file, &serde_json::to_vec_pretty(&graph)?)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::temp_project;

    fn graph(tasks: &[(&[usize], &[&str], Status)]) -> Graph {
        let mut graph = Graph::default();
        for (deps, files, status) in tasks {
            let id = graph.add("task");
            let task = graph.get_mut(id).unwrap();
            task.deps = deps.to_vec();
            task.files = files.iter().map(ToString::to_string).collect();
            task.status = *status;
        }
        graph
    }

    #[test]
    fn a_task_starts_once_the_tasks_it_builds_on_are_done() {
        use Status::{Done, Ready, Running};
        let mut graph = graph(&[
            (&[], &[], Done),
            (&[1], &[], Ready),
            (&[2], &[], Ready),
            (&[], &[], Running),
            (&[4], &[], Ready),
        ]);
        assert_eq!(graph.startable(), [2]);
        graph.get_mut(2).unwrap().status = Done;
        assert_eq!(graph.startable(), [3]);
        assert!(!graph.is_settled());
    }

    #[test]
    fn tasks_that_share_a_file_do_not_run_at_once() {
        use Status::{Ready, Running};
        let graph = graph(&[
            (&[], &["src/a.rs"], Running),
            (&[], &["src/a.rs"], Ready),
            (&[], &["./src/"], Ready),
            (&[], &["docs/b.md"], Ready),
            (&[], &["docs"], Ready),
            (&[], &["src/ab.rs", "tests\\x.rs"], Ready),
            (&[], &["tests/x.rs/"], Ready),
            (&[], &[], Ready),
        ]);
        // The folder waits for the file in it, and the later of two that
        // could both start waits for the earlier.
        assert_eq!(graph.startable(), [4, 6, 8]);
    }

    #[test]
    fn what_builds_on_a_failed_task_fails_with_it() {
        use Status::{Failed, Ready};
        let mut graph = graph(&[
            (&[], &[], Failed),
            (&[1], &[], Ready),
            (&[2], &[], Ready),
            (&[9], &[], Ready),
            (&[], &[], Ready),
        ]);
        graph.fail_blocked();
        let failed = |id| graph.get(id).unwrap().status == Failed;
        assert!(failed(2) && failed(3) && failed(4) && !failed(5));
        assert!(graph.get(3).unwrap().result.contains("Aufgabe 2"));
        assert_eq!(graph.startable(), [5]);
    }

    #[test]
    fn a_running_task_without_an_agent_is_ready_again() {
        use Status::{Ready, Running};
        let mut graph = graph(&[
            (&[], &[], Running),
            (&[], &[], Running),
            (&[], &[], Running),
        ]);
        graph.get_mut(1).unwrap().folder = Some(1);
        graph.get_mut(2).unwrap().folder = Some(2);
        graph.revive(|folder| folder == 1);
        let status = |id| graph.get(id).unwrap().status;
        assert_eq!([status(1), status(2), status(3)], [Running, Ready, Ready]);
    }

    #[test]
    fn the_graph_is_kept_on_disk_and_ids_go_on() {
        let home = temp_project("graph-store").join("home");
        let store = Store::new(Some(&home));
        assert!(store.read().unwrap().tasks.is_empty());
        let first = store.change(|graph| graph.add("eins")).unwrap();
        let again = Store::new(Some(&home));
        let second = again.change(|graph| graph.add("zwei")).unwrap();
        assert_eq!((first, second), (1, 2));
        let graph = store.read().unwrap();
        assert_eq!(graph.get(2).unwrap().description, "zwei");
        assert_eq!(graph.get(1).unwrap().status, Status::Ready);

        // A file that cannot be read is no empty graph.
        std::fs::write(home.join("graph.json"), "{").unwrap();
        assert!(store.read().is_err());
        assert!(store.change(|graph| graph.add("drei")).is_err());

        let memory = Store::new(None);
        assert_eq!(memory.change(|graph| graph.add("eins")).unwrap(), 1);
        assert_eq!(memory.read().unwrap().tasks.len(), 1);
    }
}
