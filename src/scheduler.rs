//! Runs the tasks of agents. The interface and `agento task` both hand a
//! task over here, so that a task runs the same way in both and several can
//! run side by side.

use crate::config::Result;
use crate::tools::Tools;
use crate::worker::{Emit, Session, Stats};
use crate::workspace::{Outcome, Workspace};
use std::future::Future;
use std::sync::Arc;

/// Shared with the interface, which shows the changes while a task runs.
pub type Space = Arc<tokio::sync::Mutex<Workspace>>;

/// An agent: its conversation, its tools and its folder.
pub struct Agent {
    pub session: Session,
    /// The same as the session's, to point them at the copy.
    pub tools: Arc<Tools>,
    /// Without one, the agent works in the project itself.
    pub space: Option<Space>,
    /// Works in a copy even without a container, where a copy separates
    /// nothing. Only tests want that.
    pub copy: bool,
}

/// What became of a task.
pub struct Ran {
    /// The answer or why the task failed; nothing if it was cancelled.
    pub result: Option<Result<String>>,
    /// Nothing without a folder, or if the task ended before its copy began.
    pub settled: Option<Settled>,
    pub stats: Stats,
}

/// What became of the changes of a task.
pub struct Settled {
    pub outcome: std::result::Result<Outcome, String>,
    /// The copy has changes that the project does not have.
    pub open: bool,
}

impl Agent {
    /// Begins the copy, works on the task and brings the changes into the
    /// project, or keeps them in the copy if the task has not succeeded.
    /// When `cancel` completes first, the task stops where it is. Fails
    /// only if the copy cannot begin.
    pub async fn run(
        &mut self,
        task: &str,
        emit: Emit<'_>,
        cancel: impl Future<Output = ()>,
    ) -> Result<Ran> {
        let mut begun = false;
        let work = async {
            if let Some(space) = &self.space {
                let in_copy = self.copy || self.tools.sandbox().is_some();
                self.tools
                    .set_root(space.lock().await.begin(in_copy).await?);
                begun = true;
            }
            Ok::<_, String>(self.session.run(task, emit).await)
        };
        let result = tokio::select! {
            result = work => Some(result),
            () = cancel => None,
        };
        let result = result.transpose()?;
        let settled = match &self.space {
            // Otherwise a warm-up may still hold it while it copies.
            Some(space) if begun => {
                let mut space = space.lock().await;
                // The changes of a failed task in the project itself are
                // there anyway. With a human present they are taken over,
                // so that `/undo` can take them back.
                let take_over = self.session.is_interactive() && !space.is_open();
                let outcome = if matches!(result, Some(Ok(_))) || take_over {
                    space.finish().await
                } else {
                    space.pending().await
                };
                Some(Settled {
                    outcome,
                    open: space.is_open(),
                })
            }
            _ => None,
        };
        Ok(Ran {
            result,
            settled,
            stats: self.session.stats.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Endpoint, Limits, ToolMode};
    use crate::model::Model;
    use crate::tools::temp_project;
    use crate::worker::tests::{mock, text_call};
    use crate::worker::Event;
    use crate::workspace::Place;
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use tokio::sync::Notify;

    /// An agent that works in a copy of a project with `a.txt`, against a
    /// model server that answers with `replies`.
    async fn agent(name: &str, replies: Vec<Value>) -> (Agent, PathBuf) {
        let root = temp_project(name);
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        let space = Workspace::open(&project, &root.join("data"), false).unwrap();
        let (url, _) = mock(replies).await;
        let mut ep = Endpoint::new(url);
        ep.tools = ToolMode::Text;
        let model = Arc::new(Model::connect(ep, Arc::default()).await.unwrap());
        let limits = Limits::default();
        let tools = Arc::new(Tools::new(project.clone(), &limits, None));
        let agent = Agent {
            session: Session::new(model, tools.clone(), limits, false),
            tools,
            space: Some(Arc::new(tokio::sync::Mutex::new(space))),
            copy: true,
        };
        (agent, project)
    }

    fn write_a() -> Value {
        text_call("write", json!({ "path": "a.txt", "content": "agent" }))
    }

    fn names(settled: &Settled) -> Vec<String> {
        let outcome = settled.outcome.as_ref().unwrap();
        outcome.files.iter().map(|f| f.name.clone()).collect()
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[tokio::test]
    async fn a_finished_task_lands_in_the_project() {
        let done = text_call("done", json!({ "summary": "changed" }));
        let (mut agent, project) = agent("run-lands", vec![write_a(), done]).await;
        let pending = std::future::pending();
        let ran = agent.run("Change a.", &|_| {}, pending).await.unwrap();
        assert_eq!(ran.result.unwrap().unwrap(), "changed");
        assert_eq!(ran.stats.steps, 2);
        let settled = ran.settled.unwrap();
        assert_eq!(settled.outcome.as_ref().unwrap().place, Place::Project);
        assert_eq!(names(&settled), ["a.txt"]);
        assert!(!settled.open);
        assert_eq!(read(project.join("a.txt")), "agent\n");
    }

    #[tokio::test]
    async fn a_failed_task_stays_open_in_the_copy() {
        let (mut agent, project) = agent("run-fails", vec![write_a(), json!(400)]).await;
        let pending = std::future::pending();
        let ran = agent.run("Change a.", &|_| {}, pending).await.unwrap();
        assert!(ran.result.unwrap().is_err());
        let settled = ran.settled.unwrap();
        assert_eq!(settled.outcome.as_ref().unwrap().place, Place::Copy);
        assert_eq!(names(&settled), ["a.txt"]);
        assert!(settled.open);
        assert_eq!(read(project.join("a.txt")), "a\n");
        let copy = agent.space.unwrap().lock().await.copy();
        assert_eq!(read(copy.join("a.txt")), "agent\n");
    }

    #[tokio::test]
    async fn a_cancelled_task_keeps_its_changes_in_the_copy() {
        // The server is gone after the first step, so the second waits for
        // it until the task is cancelled.
        let (mut agent, project) = agent("run-cancelled", vec![write_a()]).await;
        let cancel = Notify::new();
        let emit = |event| {
            if matches!(event, Event::Result { .. }) {
                cancel.notify_one();
            }
        };
        let ran = agent.run("Change a.", &emit, cancel.notified()).await;
        let ran = ran.unwrap();
        assert!(ran.result.is_none());
        let settled = ran.settled.unwrap();
        assert_eq!(settled.outcome.as_ref().unwrap().place, Place::Copy);
        assert!(settled.open);
        assert_eq!(read(project.join("a.txt")), "a\n");
    }

    #[tokio::test]
    async fn a_task_cancelled_before_its_copy_leaves_nothing_to_settle() {
        let (mut agent, _) = agent("run-early", Vec::new()).await;
        let ran = agent.run("Change a.", &|_| {}, async {}).await.unwrap();
        assert!(ran.result.is_none() && ran.settled.is_none());
        let space = agent.space.unwrap();
        assert!(!space.lock().await.is_open());
    }
}
