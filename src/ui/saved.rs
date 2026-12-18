//! Keeps the conversation on disk, so that nothing is lost when Agento ends.

use super::{Item, State, Task};
use crate::workspace::{write_safely, Workspace};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// What the interface shows. What the model has seen is in another file,
/// which the session writes after every step.
#[derive(Deserialize)]
pub struct Saved {
    pub tasks: Vec<Task>,
    pub items: Vec<Item>,
    pub used: u64,
    /// How the calls in the conversation are recorded.
    pub text_mode: bool,
}

#[derive(Serialize)]
struct View<'a> {
    tasks: &'a [Task],
    items: &'a [Item],
    used: u64,
    text_mode: bool,
}

fn is_unfinished(tasks: &[Task]) -> bool {
    let is_open = |t: &Task| matches!(t.state, State::Running | State::Waiting);
    tasks.iter().any(is_open)
}

/// The file for the conversation with the model.
pub fn conversation(folder: &Path) -> PathBuf {
    folder.join("messages.json")
}

pub fn load(folder: &Path) -> Option<Saved> {
    let text = std::fs::read(folder.join("session.json")).ok()?;
    serde_json::from_slice(&text).ok()
}

pub fn save(folder: &Path, tasks: &[Task], items: &[Item], used: u64, text_mode: bool) {
    let view = View {
        tasks,
        items,
        used,
        text_mode,
    };
    if let Ok(text) = serde_json::to_vec(&view) {
        // Without it, only a restart loses the history.
        let _ = write_safely(&folder.join("session.json"), &text);
    }
    Workspace::set_unfinished(folder, is_unfinished(tasks));
}

/// Removes the folder of a start in which nothing was ever asked.
pub fn discard_unused(space: &mut Workspace) {
    let kept = space.dir().join("session.json").exists();
    let empty = load(space.dir()).is_some_and(|saved| saved.tasks.is_empty());
    space.discard_unused(kept && !empty);
}

/// Records a task that runs without the interface, which can then continue
/// it if it fails.
pub fn start(folder: &Path, text: &str, text_mode: bool) {
    let task = Task {
        text: text.into(),
        state: State::Running,
        figures: None,
    };
    save(folder, &[task], &[Item::User(text.into())], 0, text_mode);
}

/// The task has left nothing open.
pub fn end(folder: &Path, done: bool) {
    if let Some(mut saved) = load(folder) {
        for task in &mut saved.tasks {
            task.state = if done { State::Done } else { State::Failed };
        }
        save(
            folder,
            &saved.tasks,
            &saved.items,
            saved.used,
            saved.text_mode,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_conversation_of_an_older_version_still_loads() {
        let folder = crate::tools::temp_project("older");
        // As 0.5 saved it, without the figures about waiting and the cache.
        let stats = json!({
            "steps": 2,
            "model": { "secs": 3, "nanos": 0 },
            "tools": { "secs": 1, "nanos": 0 },
            "prompt_tokens": 10,
            "completion_tokens": 5,
        });
        let elapsed = json!({ "secs": 4, "nanos": 0 });
        let end = json!({
            "state": "Done", "text": "ok", "stats": stats, "elapsed": elapsed, "files": [],
        });
        let old = json!({
            "tasks": [{ "text": "Baue", "state": "Done", "figures": [stats, elapsed] }],
            "items": [{ "User": "Baue" }, { "End": end }],
            "used": 15,
            "text_mode": false,
        });
        std::fs::write(folder.join("session.json"), old.to_string()).unwrap();
        let saved = load(&folder).unwrap();
        let (stats, _) = saved.tasks[0].figures.clone().unwrap();
        assert_eq!((stats.steps, stats.cached_tokens), (2, 0));
        assert!(stats.slot_wait.is_zero() && stats.queue.is_zero() && stats.lock.is_zero());
        assert_eq!(saved.items.len(), 2);
    }
}
