//! Looks at the change of a task before it lands. The reviewer knows the
//! task and the change, not what the worker says about it, so that a
//! worker cannot talk it into anything.

use crate::config::Limits;
use crate::model::Model;
use crate::tools::Tools;
use crate::worker::{Emit, GaveUp, Session, Stats};
use std::path::Path;
use std::sync::Arc;

/// Steps a review may take: it reads the change and a few files.
const STEPS: usize = 25;

const SYSTEM: &str = "You are the reviewer of a change that an engineer has made for a \
task. You get the task and the change as a diff, not what the engineer says about it. You \
can read and search the project as it is with the change. You cannot change anything or \
run commands; the build and the tests of the project have already passed.

Judge only this:
- Does the change do what the task asks, all of it?
- Does it break a rule of the project?
- Does it change things the task does not ask for, or add a dependency it does not need?
- Is there a clear error in the changed code?

Style and taste are no defects, and neither is anything the task does not ask for. If in \
doubt, accept.

If the change is acceptable, call `done` with result `done` and one line as summary. \
Otherwise call `done` with result `failed` and list the defects as summary, each with its \
file and what is wrong, so that the engineer can fix them. Write in the language of the \
task.";

/// Why a task whose worker called it done has not landed.
#[derive(Debug)]
pub struct Rejected(pub String);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Der Prüfer hat Mängel gefunden: {}", self.0)
    }
}

impl std::error::Error for Rejected {}

pub struct Reviewer {
    model: Arc<Model>,
    limits: Limits,
}

impl Reviewer {
    pub fn new(model: Arc<Model>, limits: &Limits) -> Self {
        let mut limits = limits.clone();
        limits.steps = limits.steps.min(STEPS);
        Reviewer { model, limits }
    }

    /// The defects of a change for a task, in the folder `root` that has
    /// the change, or nothing if it is acceptable. A reviewer that comes to
    /// no verdict accepts: it must not stand in the way of work that the
    /// checks of the project have passed. Also returns what it cost.
    pub async fn judge(
        &self,
        root: &Path,
        task: &str,
        diff: &str,
        emit: Emit<'_>,
    ) -> (Option<String>, Stats) {
        let tools = Arc::new(Tools::new(root.to_path_buf(), &self.limits, None).read_only());
        let mut session = Session::new(self.model.clone(), tools, self.limits.clone(), false);
        session = session.with_role(SYSTEM);
        // About half of the window, at about four characters a token.
        let request = request(task, diff, self.model.context() * 2);
        let defects = match session.run(&request, emit).await {
            Err(e) if e.is::<GaveUp>() => Some(e.to_string()),
            _ => None,
        };
        (defects, session.stats)
    }
}

fn request(task: &str, diff: &str, most: usize) -> String {
    let mut shown = diff;
    if diff.len() > most {
        let end = (0..=most).rev().find(|i| diff.is_char_boundary(*i));
        shown = &diff[..end.unwrap_or(0)];
    }
    let cut = match shown.len() < diff.len() {
        true => "\n[The diff is longer; read the changed files for the rest.]",
        false => "",
    };
    format!("Review this change.\n\nThe task:\n{task}\n\nThe change:\n{shown}{cut}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_diff_is_cut_and_says_so() {
        let text = request("Aufgabe", "+äää\n+b\n", 100);
        assert!(text.starts_with("Review this change.\n\nThe task:\nAufgabe\n\nThe change:\n+äää"));
        assert!(!text.contains("longer"));
        let cut = request("Aufgabe", "+äää\n+b\n", 4);
        assert!(cut.ends_with("+ä\n[The diff is longer; read the changed files for the rest.]"));
        assert_eq!(
            Rejected("x fehlt".into()).to_string(),
            "Der Prüfer hat Mängel gefunden: x fehlt"
        );
    }
}
