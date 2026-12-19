//! Turns what the user wants into tasks for workers. The planner reads the
//! project and changes nothing; what it knows of the work comes back to it
//! as the reports of the workers.

use crate::config::{Limits, Result};
use crate::graph::{Status, Task};
use crate::model::Model;
use crate::tools::Tools;
use crate::worker::{Emit, Session, Stats};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

/// Steps a plan may take: it only looks around.
const STEPS: usize = 40;
/// More tasks than a human would read are no plan.
const MOST: usize = 20;

const SYSTEM: &str = "You are the planner of a team of software engineers working in a \
project directory. You change nothing yourself: you can only read and search. You turn the \
goal of the user into tasks. Each task is completed by one engineer alone, who knows \
neither the goal nor the other tasks nor this conversation.

Rules:
- Look first: search and read what the goal touches.
- Plan as few tasks as possible. A goal that one engineer can complete in one go is \
exactly one task. So is a question, which you pass on unchanged. Split only where parts \
are independent of each other or the whole is too large for one go.
- `description` says everything the engineer needs: what to do, where, and what has to \
stay as it is.
- `acceptance` says how to check that the task is done, as a command where possible.
- `files` lists the files and folders the task will change.
- `deps` lists the numbers of the tasks that must be done first, counted from 1 in your \
list. Tasks without one run at the same time, so a task that changes a file of an earlier \
task must depend on it.
- Write the tasks in the language of the goal.
- When the plan is ready, call `done` with result `done` and, as summary, nothing but a \
JSON array of the tasks: \
[{\"description\": \"...\", \"acceptance\": \"...\", \"files\": [\"src/a.rs\"], \"deps\": []}]
- If the goal cannot be planned, call `done` with result `failed` and say why.";

/// A task as the planner has written it. `deps` are positions in its list,
/// counted from 1.
#[derive(Default, Debug, PartialEq)]
pub struct Planned {
    pub description: String,
    pub acceptance: String,
    pub files: Vec<String>,
    pub deps: Vec<usize>,
}

pub struct Planner {
    session: Session,
}

impl Planner {
    pub fn new(model: Arc<Model>, root: PathBuf, limits: &Limits) -> Self {
        let mut limits = limits.clone();
        limits.steps = limits.steps.min(STEPS);
        let tools = Arc::new(Tools::new(root, &limits, None).read_only());
        let session = Session::new(model, tools, limits, false).with_role(SYSTEM);
        Planner { session }
    }

    /// The tasks for these goals, at least one.
    pub async fn plan(&mut self, goals: &[String], emit: Emit<'_>) -> Result<Vec<Planned>> {
        let plan = self.ask(&request(goals), emit).await?;
        match plan.is_empty() {
            true => Err("der Plan ist leer".into()),
            false => Ok(plan),
        }
    }

    /// The goals as the workers of a plan of several tasks are told them.
    pub fn goal(goals: &[String]) -> String {
        goals.join("\n")
    }

    /// The tasks that are still missing once these have ended, or none.
    pub async fn replan(&mut self, ended: &[Task], emit: Emit<'_>) -> Result<Vec<Planned>> {
        self.ask(&feedback(ended), emit).await
    }

    async fn ask(&mut self, text: &str, emit: Emit<'_>) -> Result<Vec<Planned>> {
        let answer = self.session.run(text, emit).await?;
        parse(&answer).ok_or_else(|| "die Antwort enthält keine Liste von Aufgaben".into())
    }

    /// Figures of the latest plan.
    pub fn stats(&self) -> &Stats {
        &self.session.stats
    }
}

fn request(goals: &[String]) -> String {
    match goals {
        [goal] => format!("Plan this goal:\n{goal}"),
        goals => {
            let numbered = goals.iter().enumerate();
            let lines: Vec<String> = numbered.map(|(i, g)| format!("{}. {g}", i + 1)).collect();
            format!("Plan these goals:\n{}", lines.join("\n"))
        }
    }
}

fn feedback(ended: &[Task]) -> String {
    let line = |task: &Task| {
        let state = match task.status {
            Status::Done => "done",
            _ => "failed",
        };
        format!(
            "- [{state}] {}\n  Report: {}",
            task.description, task.result
        )
    };
    let lines: Vec<String> = ended.iter().map(line).collect();
    format!(
        "The tasks have ended like this:\n{}\n\nThe changes of the tasks that are done are in \
        the project. Tasks that failed have changed nothing there. Now check the project \
        against the goal: read what has changed and whether the parts fit together. Then plan \
        the tasks that are still missing for the goal, smaller ones where a task was too much \
        for one go, and number them from 1 again. If the goal is reached, or no further task \
        can help, answer with an empty array and the user will be told.",
        lines.join("\n")
    )
}

/// The tasks in an answer of the planner, which may have text around them.
/// Nothing if there is no list, or if a task says nothing.
pub fn parse(answer: &str) -> Option<Vec<Planned>> {
    let (start, end) = (answer.find('[')?, answer.rfind(']')?);
    let list: Vec<Value> = serde_json::from_str(answer.get(start..=end)?).ok()?;
    if list.len() > MOST {
        return None;
    }
    let texts = |value: &Value| -> Vec<String> {
        let one = value.as_str().map(|text| vec![text.to_string()]);
        let many = value.as_array().map(|list| {
            let texts = list.iter().filter_map(Value::as_str);
            texts.map(str::to_string).collect()
        });
        one.or(many).unwrap_or_default()
    };
    let task = |(place, value): (usize, &Value)| {
        let description = value["description"].as_str().or(value["task"].as_str())?;
        // Models also write numbers as text. Only what comes earlier in
        // the list can be built on.
        let number = |dep: &Value| match dep {
            Value::String(text) => text.trim().parse().ok(),
            other => other.as_u64().map(|n| n as usize),
        };
        let deps = value["deps"].as_array().into_iter().flatten();
        let deps = deps
            .filter_map(number)
            .filter(|dep| (1..=place).contains(dep));
        Some(Planned {
            description: Some(description.trim().to_string()).filter(|d| !d.is_empty())?,
            acceptance: texts(&value["acceptance"]).join("; "),
            files: texts(&value["files"]),
            deps: deps.collect(),
        })
    };
    list.iter().enumerate().map(task).collect()
}

/// What the worker of a task is told: the task, how it is checked, and
/// what the tasks it builds on have reported.
pub fn brief(task: &Task, built_on: &[&Task]) -> String {
    let mut text = task.description.clone();
    if !task.acceptance.is_empty() {
        text += &format!("\n\nDone when: {}", task.acceptance);
    }
    if !task.files.is_empty() {
        text += &format!("\n\nExpected to change: {}", task.files.join(", "));
    }
    if !built_on.is_empty() {
        text += "\n\nThis builds on tasks that are done and in the project. Their reports:";
        for dep in built_on {
            text += &format!("\n- {}: {}", dep.description, dep.result);
        }
    }
    if !task.goal.is_empty() {
        text += "\n\nFor context only: your task is one part of this goal of the user. Other \
            engineers do the other parts, so do only your task.\n";
        text += &task.goal;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_is_read_from_an_answer_with_text_around_it() {
        let answer = r#"Here is the plan:
            [{"description": " Parser bauen ", "acceptance": "cargo test parse",
              "files": ["src/parse.rs"], "deps": []},
             {"task": "Doku", "acceptance": ["steht da", "stimmt"], "files": "README.md",
              "deps": [1, "1", 2, 7, 0]}]
            Done."#;
        let plan = parse(answer).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].description, "Parser bauen");
        assert_eq!(plan[0].files, ["src/parse.rs"]);
        // A task builds only on what comes before it.
        assert_eq!(plan[1].deps, [1, 1]);
        assert_eq!(plan[1].acceptance, "steht da; stimmt");
        assert_eq!(plan[1].files, ["README.md"]);

        assert_eq!(parse("[]").unwrap(), []);
        assert!(parse("no list").is_none());
        assert!(parse(r#"[{"description": ""}]"#).is_none());
        assert!(parse(r#"[{"acceptance": "x"}]"#).is_none());
        let many = vec![r#"{"description": "x"}"#; MOST + 1].join(",");
        assert!(parse(&format!("[{many}]")).is_none());
    }

    #[test]
    fn a_worker_is_told_what_its_task_builds_on() {
        let first = Task {
            description: "Parser bauen".into(),
            result: "parse() steht in src/parse.rs".into(),
            ..Task::default()
        };
        let second = Task {
            description: "Doku".into(),
            acceptance: "steht da".into(),
            files: vec!["README.md".into()],
            ..Task::default()
        };
        let text = brief(&second, &[&first]);
        assert!(text.starts_with("Doku\n\nDone when: steht da\n\nExpected to change: README.md"));
        assert!(
            text.ends_with("- Parser bauen: parse() steht in src/parse.rs"),
            "{text}"
        );
        assert_eq!(brief(&first, &[]), "Parser bauen");
        let part = Task {
            goal: "Baue alles".into(),
            ..first
        };
        assert!(brief(&part, &[]).ends_with("do only your task.\nBaue alles"));
    }

    #[test]
    fn the_planner_is_told_how_the_tasks_ended() {
        let done = Task {
            description: "eins".into(),
            status: Status::Done,
            result: "fertig".into(),
            ..Task::default()
        };
        let failed = Task {
            description: "zwei".into(),
            status: Status::Failed,
            result: "offen: Schrittlimit".into(),
            ..Task::default()
        };
        let text = feedback(&[done, failed]);
        assert!(text.contains("- [done] eins\n  Report: fertig"), "{text}");
        assert!(
            text.contains("- [failed] zwei\n  Report: offen: Schrittlimit"),
            "{text}"
        );
        assert!(request(&["a".into()]).starts_with("Plan this goal:\na"));
        assert!(request(&["a".into(), "b".into()]).ends_with("1. a\n2. b"));
    }
}
