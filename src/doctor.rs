//! Looks at what Agento finds on this computer and says what is missing,
//! and tidies the folders it keeps for a project.

use crate::config::{self, Result, Runtime};
use crate::graph::{Status, Store};
use crate::sandbox::Fence;
use crate::ui::Setup;
use crate::workspace::{self, Workspace};
use crate::{server, task, tools, ui};
use std::path::Path;

#[derive(PartialEq, Clone, Copy, Debug)]
enum Mark {
    Good,
    /// Works, but could be better.
    Hint,
    /// Without it, no task can run.
    Problem,
}

type Line = (Mark, &'static str, String);

/// Prints what was found. Fails if no task could run as things are.
pub async fn run(setup: Setup) -> Result<()> {
    let lines = examine(setup, workspace::data_dir().as_deref()).await;
    println!("{}", show(&lines));
    match lines.iter().filter(|line| line.0 == Mark::Problem).count() {
        0 => Ok(()),
        1 => Err("Ein Problem: So kann keine Aufgabe laufen.".into()),
        n => Err(format!("{n} Probleme: So kann keine Aufgabe laufen.").into()),
    }
}

fn show(lines: &[Line]) -> String {
    let line = |(mark, name, text): &Line| {
        let mark = match mark {
            Mark::Good => "ok",
            Mark::Hint => "--",
            Mark::Problem => "!!",
        };
        format!("{mark}  {name:<14} {text}")
    };
    lines.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Looks at everything a task needs, without starting a model server or a
/// container. `data` is where Agento keeps its folders.
async fn examine(setup: Setup, data: Option<&Path>) -> Vec<Line> {
    use Mark::{Good, Hint, Problem};
    let Setup {
        root,
        config,
        user,
        mut endpoint,
        limits,
        isolation,
        sandbox,
        space,
        ..
    } = setup;
    let mut lines: Vec<Line> = Vec::new();
    let in_git = match root.join(".git").exists() {
        true => "",
        false => " (ohne Git; Agento führt für seine Kopien ein eigenes Archiv)",
    };
    lines.push((Good, "Projekt", format!("{}{in_git}", root.display())));
    let own = user.as_deref().map(config::user_file);
    let files = [Some(config), own].into_iter().flatten();
    let files: Vec<String> = files
        .filter(|file| file.is_file())
        .map(|file| file.display().to_string())
        .collect();
    lines.push(match files.is_empty() {
        true => (
            Good,
            "Konfiguration",
            "keine, es gelten die Vorgaben".into(),
        ),
        false => (Good, "Konfiguration", files.join(", ")),
    });

    lines.push(match workspace::git(&root, &["--version"]).await {
        Some(version) => (Good, "Git", version.trim().replace("git version ", "")),
        None => (
            Problem,
            "Git",
            "fehlt. Agento braucht es für seine Kopien.".into(),
        ),
    });
    let mut space = match space {
        Ok(space) => {
            let home = space.home().display().to_string();
            lines.push((Good, "Arbeitskopien", home));
            Some(space)
        }
        Err(why) => {
            let text = format!("keine, der Agent arbeitet direkt im Projekt: {why}");
            lines.push((Hint, "Arbeitskopien", text));
            None
        }
    };
    let shell = tools::shell_name();
    let posix = shell.starts_with("bash");
    let hint = match (posix, cfg!(windows)) {
        (true, _) => "",
        (false, true) => ". Modelle schreiben Bash; installiere Git für Windows.",
        (false, false) => ". Modelle schreiben Bash; installiere bash.",
    };
    let mark = if posix { Good } else { Hint };
    lines.push((mark, "Shell", format!("{shell}{hint}")));

    let network = |open: bool| {
        if open {
            "mit Netzwerk"
        } else {
            "ohne Netzwerk"
        }
    };
    lines.push(
        match (&sandbox, Fence::find(&isolation, sandbox.is_some())) {
            (Some(sandbox), _) => {
                let net = network(sandbox.has_network());
                let text = format!(
                    "Container mit dem Image {}, {net}. Er startet mit der ersten Aufgabe.",
                    sandbox.image()
                );
                (Good, "Schutz", text)
            }
            (None, Some(fence)) => {
                let net = network(fence.has_network());
                let text = format!(
                    "bwrap, {net}: Befehle schreiben nur in den Arbeitsordner des Agenten. Ein \
                Container mit Podman schützt mehr."
                );
                (Good, "Schutz", text)
            }
            (None, None) if isolation.runtime == Some(Runtime::None) => {
                let text = "abgeschaltet: Befehle laufen mit deinen Rechten.";
                (Hint, "Schutz", text.into())
            }
            (None, None) => {
                let more = match cfg!(target_os = "linux") {
                    true => "Installiere Podman oder bubblewrap.",
                    false => "Installiere Podman.",
                };
                let text = format!("keiner: Befehle laufen mit deinen Rechten. {more}");
                (Hint, "Schutz", text)
            }
        },
    );

    // Looking is enough here: nothing gets started.
    endpoint.start.clear();
    let host = server::Host::new(user);
    lines.push(match host.connect(&mut endpoint, &|| {}).await {
        Ok(model) => {
            let slots = model.slots().in_use().1;
            let text = format!("{} · {}", endpoint.url, task::describe(&model, slots));
            (Good, "Modellserver", text)
        }
        Err(e) => {
            let text = format!("{}. `agento` richtet llama.cpp ein.", e.text);
            (Problem, "Modellserver", text)
        }
    });

    let checks: Vec<&str> = limits
        .checks
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    lines.push(match checks.is_empty() {
        true => {
            let text = "keine. Trage in agento.toml unter [checks] ein, womit das Projekt \
                baut und testet, dann ist eine Aufgabe erst fertig, wenn das grün ist.";
            (Hint, "Checks", text.into())
        }
        false => (Good, "Checks", checks.join(", ")),
    });
    if !limits.protected.is_empty() {
        lines.push((Good, "Geschützt", limits.protected.join(", ")));
    }
    lines.push(match root.join("AGENTO.md").is_file() {
        true => (
            Good,
            "AGENTO.md",
            "vorhanden, jeder Agent bekommt sie".into(),
        ),
        false => {
            let text = "fehlt. Dort stehen die Regeln des Projekts für jeden Agenten.";
            (Hint, "AGENTO.md", text.into())
        }
    });

    // The folder taken for this look was not used.
    let home = space.as_ref().map(|space| space.home().to_path_buf());
    if let Some(space) = &mut space {
        ui::saved::discard_unused(space);
    }
    drop(space);
    let home = home.or_else(|| Some(data?.join(workspace::name_of(&root))));
    if let Some(home) = home {
        let (open, all) = folders(&home);
        let graph = Store::new(Some(&home)).read().unwrap_or_default();
        let count = |status| {
            graph
                .tasks
                .iter()
                .filter(|task| task.status == status)
                .count()
        };
        let waiting = count(Status::Ready) + count(Status::Running);
        let mut text = format!("{all} Ordner von Agenten, {open} mit offener Arbeit");
        if waiting > 0 {
            text += &format!("; {waiting} Aufgaben warten (`agento run`)");
        }
        let mark = if open > 0 || waiting > 0 { Hint } else { Good };
        lines.push((mark, "Stand", text));
    }
    lines
}

/// How many folders of agents hold unfinished work, and how many there are.
fn folders(home: &Path) -> (usize, usize) {
    let dirs = (1..100).map(|number| home.join(number.to_string()));
    let dirs: Vec<_> = dirs.filter(|dir| dir.is_dir()).collect();
    let open = dirs.iter().filter(|dir| Workspace::has_work(dir)).count();
    (open, dirs.len())
}

/// Deletes what Agento keeps for a project and nobody needs any more: the
/// folders of agents without unfinished work, and a list of tasks that are
/// all settled.
pub fn clean(root: &Path) -> Result<()> {
    let data = workspace::data_dir().ok_or("Der Ordner für Daten fehlt.")?;
    println!("{}", tidy(&data.join(workspace::name_of(root))));
    Ok(())
}

fn tidy(home: &Path) -> String {
    let (gone, kept) = Workspace::clean(home);
    let store = Store::new(Some(home));
    if store.read().is_ok_and(|graph| graph.is_settled()) {
        for file in ["graph.json", "graph.lock"] {
            let _ = std::fs::remove_file(home.join(file));
        }
    }
    // Only if nothing is left in it.
    let _ = std::fs::remove_dir(home);
    let folders = |count: usize| match count {
        1 => "1 Ordner".to_string(),
        n => format!("{n} Ordner"),
    };
    let mut text = match gone {
        0 => "Nichts zu löschen.".to_string(),
        n => format!("{} gelöscht.", folders(n)),
    };
    if kept > 0 {
        let stay = if kept == 1 { "bleibt" } else { "bleiben" };
        text += &format!(
            " {} {stay}: in Benutzung oder mit offener Arbeit, die `agento` zeigt.",
            folders(kept)
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Allowed, Endpoint, Isolation, Limits};
    use crate::model::fake;
    use serde_json::json;

    fn setup(name: &str, url: String) -> (Setup, std::path::PathBuf) {
        let base = tools::temp_project(name);
        let project = base.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        let setup = Setup {
            space: Workspace::open(&project, &base.join("data"), true),
            root: project.clone(),
            config: project.join("agento.toml"),
            user: None,
            endpoint: Endpoint::new(url),
            limits: Limits::default(),
            isolation: Isolation {
                runtime: Some(Runtime::None),
                ..Isolation::default()
            },
            exec: Allowed::default(),
            sandbox: None,
        };
        (setup, base)
    }

    fn find<'a>(lines: &'a [Line], name: &str) -> &'a Line {
        lines.iter().find(|line| line.1 == name).unwrap()
    }

    #[tokio::test]
    async fn a_project_with_a_model_server_is_ready() {
        let reply = |_: &str, _: usize| json!({ "content": "" });
        let (url, _) = fake::agents(2, 0, reply).await;
        let (mut setup, base) = setup("doctor-ready", url);
        setup.limits.checks = vec![("build".into(), "true".into())];
        let data = base.join("data");
        let lines = examine(setup, Some(&data)).await;
        let text = show(&lines);
        assert!(!lines.iter().any(|line| line.0 == Mark::Problem), "{text}");
        let server = find(&lines, "Modellserver");
        assert!(
            server.2.contains("Modell test") && server.2.contains("2 Slots"),
            "{text}"
        );
        assert_eq!(find(&lines, "Checks").2, "build");
        assert_eq!(find(&lines, "Schutz").0, Mark::Hint);
        assert!(text.contains("--  AGENTO.md      fehlt"), "{text}");
        // Looking leaves nothing behind.
        assert!(!data.exists() || std::fs::read_dir(&data).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn without_a_model_server_no_task_can_run() {
        // Nothing listens on a port that was just given back.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        drop(listener);
        let (setup, base) = setup("doctor-absent", url);
        let lines = examine(setup, Some(&base.join("data"))).await;
        assert_eq!(
            find(&lines, "Modellserver").0,
            Mark::Problem,
            "{}",
            show(&lines)
        );
    }

    #[tokio::test]
    async fn cleaning_keeps_folders_with_unfinished_work() {
        let base = tools::temp_project("doctor-clean");
        let (project, data) = (base.join("project"), base.join("data"));
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        // Three agents: one is done, one has left work, one is still there.
        let mut done = Workspace::open(&project, &data, true).unwrap();
        let mut open = Workspace::open(&project, &data, true).unwrap();
        let held = Workspace::open(&project, &data, true).unwrap();
        done.begin(true).await.unwrap();
        done.finish().await.unwrap();
        let copy = open.begin(true).await.unwrap();
        std::fs::write(copy.join("a.txt"), "b\n").unwrap();
        let home = held.home().to_path_buf();
        let store = Store::new(Some(&home));
        let id = store.change(|graph| graph.add("eins")).unwrap();
        assert_eq!(folders(&home), (1, 3));
        drop((done, open));

        let text = tidy(&home);
        assert!(
            text.starts_with("1 Ordner gelöscht. 2 Ordner bleiben"),
            "{text}"
        );
        assert!(!home.join("1").exists() && home.join("2").join("copy").is_dir());
        assert!(home.join("graph.json").exists(), "a task still waits");

        // Nothing waits any more, and the last agent is gone.
        store
            .change(|graph| graph.get_mut(id).unwrap().status = Status::Done)
            .unwrap();
        drop(held);
        let text = tidy(&home);
        assert!(
            text.starts_with("1 Ordner gelöscht. 1 Ordner bleibt"),
            "{text}"
        );
        assert!(!home.join("graph.json").exists() && home.join("2").exists());
        assert_eq!(tidy(&home), "Nichts zu löschen. 1 Ordner bleibt: in Benutzung oder mit offener Arbeit, die `agento` zeigt.");
    }
}
