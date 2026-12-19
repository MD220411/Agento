//! A goal in the interface: a planner turns it into tasks, the user says
//! that they may run, and each task gets an agent of its own.

use super::lane::State;
use super::*;
use crate::graph::{self, Status};
use crate::planner::{Planned, Planner};
use crate::task;
use crate::workspace;

/// A goal and the tasks the planner has made of it.
pub struct Plan {
    goal: String,
    /// Its tasks in the graph.
    ids: Vec<usize>,
    /// The user has said that it may run, or it is a single task.
    approved: bool,
    /// Kept to look at the result; away while it thinks.
    planner: Option<Box<Planner>>,
    /// The agents that work on its tasks, by their key, with the task.
    lanes: Vec<(usize, usize)>,
    /// The planner has looked at the result once already.
    checked: bool,
}

impl App {
    /// Hands a goal to the planner.
    pub fn plan(&mut self, goal: &str) {
        if goal.is_empty() {
            self.note("So geht es: /plan <Ziel>", Ink::Copper);
            return;
        }
        let Link::Ready(model) = &self.link else {
            self.note("Das geht erst, wenn das Modell verbunden ist.", Ink::Copper);
            return;
        };
        if self.planning || self.plan.as_ref().is_some_and(|plan| plan.approved) {
            self.note("Es läuft schon ein Plan.", Ink::Copper);
            return;
        }
        let planner = Planner::new(model.clone(), self.root.clone(), &self.limits);
        self.drop_plan();
        self.plan = Some(Plan {
            goal: goal.to_string(),
            ids: Vec::new(),
            approved: false,
            planner: None,
            lanes: Vec::new(),
            checked: false,
        });
        self.note("Der Planer liest das Projekt …", Ink::Orange);
        self.ask_planner(Box::new(planner), None);
    }

    /// Takes the tasks of a plan that never ran out of the graph.
    fn drop_plan(&mut self) {
        if let Some(plan) = self.plan.take() {
            let _ = self.store.change(|graph| {
                graph.tasks.retain(|task| !plan.ids.contains(&task.id));
            });
        }
    }

    /// Lets the planner plan the goal, or look at how its tasks ended.
    fn ask_planner(&mut self, mut planner: Box<Planner>, ended: Option<Vec<graph::Task>>) {
        let Some(plan) = &self.plan else { return };
        let (goal, tx) = (plan.goal.clone(), self.tx.clone());
        self.planning = true;
        tokio::spawn(async move {
            let told = tx.clone();
            let emit = move |event| {
                if let worker::Event::Call { name, args, .. } = event {
                    let args = args.as_ref().ok();
                    let what = args.and_then(|a| a["path"].as_str().or(a["pattern"].as_str()));
                    let text = format!("Planer: {name} {}", what.unwrap_or(""));
                    let _ = told.send(Msg::Planning(text));
                }
            };
            let result = match ended {
                None => planner.plan(&[goal], &emit).await,
                Some(ended) => planner.replan(&ended, &emit).await,
            };
            let _ = tx.send(Msg::Planned(planner, result.map_err(|e| e.to_string())));
        });
    }

    /// Takes what the planner has answered.
    pub fn planned(
        &mut self,
        planner: Box<Planner>,
        result: std::result::Result<Vec<Planned>, String>,
    ) {
        self.planning = false;
        let Some(mut plan) = self.plan.take() else {
            return;
        };
        // An answer about a plan that has run is its check against the goal.
        let again = plan.approved;
        let planned = match result {
            Ok(planned) if !planned.is_empty() => planned,
            Ok(_) => {
                self.note(
                    "Der Planer sieht keine weitere Aufgabe für das Ziel.",
                    Ink::Green,
                );
                return;
            }
            Err(e) if again => {
                self.note(
                    &format!("Der Planer hat das Ergebnis nicht geprüft: {e}."),
                    Ink::Copper,
                );
                return;
            }
            Err(e) => {
                let text = format!(
                    "Der Planer hat keinen Plan geliefert: {e}. Gib die Aufgabe direkt ein."
                );
                self.note(&text, Ink::Copper);
                return;
            }
        };
        let home = self
            .data
            .as_ref()
            .map(|data| data.join(workspace::name_of(&self.root)));
        let entered = task::enter_planned(
            &self.store,
            &planned,
            &plan.goal,
            home.as_deref(),
            None,
            !again,
        );
        let ids = match entered {
            Ok(ids) => ids,
            Err(e) => {
                self.note(
                    &format!("Der Aufgabengraph ließ sich nicht schreiben: {e}"),
                    Ink::Red,
                );
                return;
            }
        };
        let graph = self.store.read().unwrap_or_default();
        self.note(&task::show_plan(&graph, &ids), Ink::Cream);
        (plan.ids, plan.planner) = (ids, Some(planner));
        let small = plan.ids.len() == 1;
        plan.approved = again || small;
        let approved = plan.approved;
        self.plan = Some(plan);
        match approved {
            true => self.advance(),
            false => self.note(
                "/go führt den Plan aus, ein neues /plan ersetzt ihn.",
                Ink::Orange,
            ),
        }
    }

    /// Says that the plan may run.
    pub fn go(&mut self) {
        match &mut self.plan {
            Some(plan) if !plan.approved && !plan.ids.is_empty() => {
                plan.approved = true;
                self.advance();
            }
            Some(plan) if plan.approved => self.note("Der Plan läuft schon.", Ink::Copper),
            _ => self.note(
                "Es gibt keinen Plan. /plan <Ziel> macht einen.",
                Ink::Copper,
            ),
        }
    }

    /// Gives the tasks of the plan that can start now to agents, and ends
    /// the plan once all of its tasks have ended.
    pub fn advance(&mut self) {
        let Some(mut plan) = self.plan.take().filter(|plan| plan.approved) else {
            return;
        };
        // An agent that was closed has left its task.
        let (here, gone): (Vec<_>, Vec<_>) = plan
            .lanes
            .iter()
            .partition(|(key, _)| self.lanes.iter().any(|lane| lane.key == *key));
        plan.lanes = here;
        for (_, id) in gone {
            self.settle_task(id, Status::Failed, "Der Agent wurde geschlossen.");
        }
        let free = self.workers().saturating_sub(plan.lanes.len());
        let ids = plan.ids.clone();
        let next = self.store.change(|graph| task::take(graph, &ids, free));
        for (task, text) in next.unwrap_or_default() {
            match self.plan_lane() {
                Ok(place) => {
                    let lane = &mut self.lanes[place];
                    lane.add(text);
                    lane.held = false;
                    plan.lanes.push((lane.key, task.id));
                    let text = format!("Aufgabe {} geht an Agent {}.", task.id, lane.id);
                    self.note(&text, Ink::Orange);
                }
                Err(e) => {
                    self.settle_task(task.id, Status::Failed, &e);
                    self.note(
                        &format!("Aufgabe {} hat keinen Agenten: {e}", task.id),
                        Ink::Red,
                    );
                }
            }
        }
        self.save();
        self.start();
        let graph = self.store.read().unwrap_or_default();
        let tasks: Vec<graph::Task> = ids
            .iter()
            .filter_map(|id| graph.get(*id).cloned())
            .collect();
        let settled = |task: &graph::Task| matches!(task.status, Status::Done | Status::Failed);
        if !plan.lanes.is_empty() || !tasks.iter().all(settled) {
            self.plan = Some(plan);
            return;
        }
        let landed = tasks
            .iter()
            .filter(|task| task.status == Status::Done)
            .count();
        let all = landed == tasks.len();
        let text = match (tasks.len(), all) {
            (1, true) => "Plan beendet: Die Aufgabe ist gelandet.".to_string(),
            (1, false) => "Plan beendet: Die Aufgabe ist nicht gelandet.".to_string(),
            (count, _) => format!("Plan beendet: {landed} von {count} Aufgaben sind gelandet."),
        };
        self.note(&text, if all { Ink::Green } else { Ink::Copper });
        // A single task that has landed is its goal. Everything else the
        // planner looks at once, against the goal.
        let wanted = !plan.checked && (tasks.len() > 1 || !all) && !self.quit;
        if let Some(planner) = plan.planner.take().filter(|_| wanted) {
            plan.checked = true;
            self.plan = Some(plan);
            self.note(
                "Der Planer prüft das Ergebnis gegen das Ziel …",
                Ink::Orange,
            );
            self.ask_planner(planner, Some(tasks));
        }
    }

    /// The place of an agent for a task of the plan: a new one in a folder
    /// of its own, or without copies the opened one, which then does the
    /// tasks one after another.
    fn plan_lane(&mut self) -> std::result::Result<usize, String> {
        let Some(data) = self.data.clone() else {
            return Ok(self.open);
        };
        let mut space = Workspace::open(&self.root, &data, true)?;
        space.forget()?;
        let lane = self.lane_in(space)?;
        lane.warm_up();
        Ok(self.insert(lane))
    }

    fn settle_task(&mut self, id: usize, status: Status, result: &str) {
        let written = self.store.change(|graph| {
            if let Some(task) = graph.get_mut(id) {
                (task.status, task.result) = (status, result.to_string());
                task.attempts += 1;
            }
        });
        if let Err(e) = written {
            self.note(
                &format!("Der Aufgabengraph ließ sich nicht schreiben: {e}"),
                Ink::Red,
            );
        }
    }

    /// Takes the end of a task that an agent did for the plan. `left` says
    /// whether its changes stayed in its copy and whether they contradict
    /// the project.
    pub fn plan_task_ended(&mut self, key: usize, state: State, left: (bool, bool), report: &str) {
        let Some(plan) = &mut self.plan else { return };
        let Some(place) = plan.lanes.iter().position(|(lane, _)| *lane == key) else {
            return;
        };
        let (_, id) = plan.lanes.remove(place);
        let number = self.find(key).map_or(0, |lane| lane.id);
        let (status, result) = match (state, left) {
            (State::Done, (false, _)) => (Status::Done, report.to_string()),
            (_, (_, true)) => (Status::Failed, "Konflikt mit dem Projekt".to_string()),
            (State::Cancelled, _) => (Status::Failed, "abgebrochen".to_string()),
            (State::Done, _) => (
                Status::Failed,
                "Die Änderungen sind nicht im Projekt.".into(),
            ),
            _ => (Status::Failed, report.to_string()),
        };
        self.settle_task(id, status, &result);
        if status == Status::Failed {
            let text =
                format!("Aufgabe {id} ist nicht gelandet, sie liegt bei Agent {number}: {result}");
            self.note(&text, Ink::Copper);
        }
        self.advance();
    }
}
