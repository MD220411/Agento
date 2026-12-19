use super::lane::{Phase, Run};
use super::*;
use crate::model::fake;
use crate::worker::tests::text_call;
use crate::worker::Wait;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

fn app(name: &str) -> App {
    app_with(crate::tools::temp_project(name), Err("Test".into()))
}

fn app_with(root: PathBuf, space: std::result::Result<Workspace, String>) -> App {
    let setup = Setup {
        config: root.join("agento.toml"),
        user: Some(root.join("user")),
        root,
        endpoint: Endpoint::new("http://localhost:1/v1".into()),
        limits: Limits::default(),
        isolation: Isolation::default(),
        exec: config::Allowed::default(),
        sandbox: None,
        space,
    };
    App::new(setup, Arc::new(Semaphore::new(1)), unbounded_channel().0)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle(Msg::Input(Event::Key(code.into())));
}

fn write(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn text(app: &mut App, width: usize, height: usize) -> String {
    let (rows, _) = view::frame(app, width, height);
    rows.iter().map(|r| screen::plain(r) + "\n").collect()
}

fn run(app: &mut App) {
    let lane = app.lane_mut();
    lane.tasks.push(Task {
        text: "Baue etwas".into(),
        state: State::Running,
        figures: None,
    });
    lane.push(Item::User("Baue etwas".into()));
    lane.running = Some(Run {
        task: 0,
        step: 1,
        phase: Phase::Reading,
        started: Instant::now(),
        cancel: Arc::default(),
        revived: false,
        shown: lane.items.len(),
        before: None,
    });
}

/// What the running task of the opened agent reports.
fn agent(app: &mut App, event: worker::Event) {
    let key = app.lane().key;
    app.handle(Msg::Agent(key, event));
}

#[test]
fn every_frame_fits_the_window() {
    let mut app = app("frames");
    run(&mut app);
    agent(
        &mut app,
        worker::Event::Text("Ein **Text** mit Umlauten äöü. ".repeat(9)),
    );
    agent(
        &mut app,
        worker::Event::Call {
            id: 0,
            name: "shell".into(),
            args: Ok(json!({ "command": "echo ".repeat(60) })),
        },
    );
    agent(
        &mut app,
        worker::Event::Usage {
            context: 900,
            speed: 70.0,
        },
    );
    app.lane_mut()
        .changes
        .add_diff("diff --git a/x b/x\n@@ -1 +1 @@\n-alt\n+neu\n");
    for input in ["", "/", "eine lange Eingabe ".repeat(40).as_str()] {
        app.input.set(input);
        for view in View::ALL {
            app.view = view;
            for (width, height) in [(80, 24), (30, 10), (200, 60), (37, 11), (5, 3), (80, 1)] {
                let (rows, cursor) = view::frame(&mut app, width, height);
                assert_eq!(rows.len(), height);
                for row in &rows {
                    assert!(screen::row_width(row) <= width, "{:?}", screen::plain(row));
                }
                assert!(cursor.0 < width && cursor.1 < height, "{cursor:?}");
            }
        }
    }
}

#[test]
fn a_wide_window_shows_the_overview_beside_the_history() {
    let mut app = app("overview");
    run(&mut app);
    app.lane_mut()
        .changes
        .add_diff("diff --git a/x.rs b/x.rs\n@@ -1 +1 @@\n-alt\n+neu\n");
    let wide = text(&mut app, 120, 24);
    for part in [
        "│ AUFGABEN  1",
        "│ ● Baue etwas",
        "│ x.rs  +1  −1",
        "┬",
        "┴",
    ] {
        assert!(wide.contains(part), "{part} fehlt in\n{wide}");
    }
    // Scrolled up, the line below says how much follows and still joins.
    app.lane_mut().push(Item::Text("Zeile\n\n".repeat(40)));
    text(&mut app, 120, 24);
    app.scroll(-5);
    let scrolled = text(&mut app, 120, 24);
    assert!(
        scrolled.contains("┴") && scrolled.contains("↓ 5 Zeilen"),
        "{scrolled}"
    );
    // Too narrow for both, another view, or switched off.
    assert!(!text(&mut app, 100, 24).contains("AUFGABEN"));
    command(&mut app, "/panel");
    assert!(!text(&mut app, 120, 24).contains("AUFGABEN"));
    command(&mut app, "/panel");
    app.view = View::Changes;
    assert!(!text(&mut app, 120, 24).contains("AUFGABEN"));
}

#[test]
fn shows_progress_and_results() {
    let mut app = app("progress");
    assert!(text(&mut app, 80, 24).contains("Beschreibe eine Aufgabe"));
    run(&mut app);
    agent(&mut app, worker::Event::Thought("Geheim".into()));
    agent(&mut app, worker::Event::Text("Ich lese".into()));
    agent(&mut app, worker::Event::Text(" zuerst.".into()));
    agent(
        &mut app,
        worker::Event::Call {
            id: 7,
            name: "read".into(),
            args: Ok(json!({ "path": "main.rs" })),
        },
    );
    let screen = text(&mut app, 80, 24);
    for part in [
        "▌ Baue etwas",
        "Ich lese zuerst.",
        "lesen      main.rs",
        "führt aus  Schritt 1 · 0,",
        "● arbeitet",
    ] {
        assert!(screen.contains(part), "{part} fehlt in\n{screen}");
    }
    assert!(!screen.contains("Geheim"));

    agent(
        &mut app,
        worker::Event::Result {
            id: 7,
            output: "1\tfn main".into(),
            elapsed: Duration::ZERO,
        },
    );
    app.detail = true;
    let screen = text(&mut app, 80, 24);
    assert!(
        screen.contains("Geheim") && screen.contains("fn main"),
        "{screen}"
    );
}

#[tokio::test]
async fn shows_what_an_agent_waits_for() {
    let mut app = app("waiting");
    run(&mut app);
    // An earlier step that only thought belongs to that step.
    agent(&mut app, worker::Event::Thought("Vorher".into()));
    agent(&mut app, worker::Event::Step(2));
    agent(&mut app, worker::Event::Waiting(Wait::Model));
    assert!(text(&mut app, 80, 24).contains("wartet aufs Modell"));
    // Once it has a slot, it reads as before.
    agent(&mut app, worker::Event::Waited);
    assert!(text(&mut app, 80, 24).contains("liest den Kontext"));
    agent(&mut app, worker::Event::Thought("Hm".into()));
    agent(&mut app, worker::Event::Text("Ich beg".into()));
    agent(&mut app, worker::Event::Waiting(Wait::Server));
    let screen = text(&mut app, 80, 24);
    assert!(screen.contains("wartet auf den Modellserver"), "{screen}");
    // The step starts over and forgets what it has shown.
    agent(&mut app, worker::Event::Retry);
    let screen = text(&mut app, 80, 24);
    assert!(!screen.contains("Ich beg"), "{screen}");
    assert!(screen.contains("▌ Baue etwas") && screen.contains("liest den Kontext"));
    assert!(matches!(&app.lane().items[..], [Item::User(_), Item::Thought(t)] if t == "Vorher"));

    agent(
        &mut app,
        worker::Event::Call {
            id: 1,
            name: "shell".into(),
            args: Ok(json!({ "command": "cargo test" })),
        },
    );
    agent(&mut app, worker::Event::Waiting(Wait::Command));
    assert!(text(&mut app, 80, 24).contains("Befehl wartet"));
    // The command runs once it has its place, before its result is there.
    agent(&mut app, worker::Event::Waited);
    assert!(text(&mut app, 80, 24).contains("führt aus"));
}

#[test]
fn waiting_for_a_landing_names_the_agent_that_lands() {
    let mut app = app("landing");
    run(&mut app);
    app.lane_mut().running.as_mut().unwrap().phase = Phase::Copying;
    agent(&mut app, worker::Event::Waiting(Wait::Landing(Some(2))));
    let screen = text(&mut app, 100, 24);
    assert!(
        screen.contains("wartet auf die Übernahme von Agent 2"),
        "{screen}"
    );
    agent(&mut app, worker::Event::Waiting(Wait::Landing(None)));
    let screen = text(&mut app, 100, 24);
    assert!(screen.contains("wartet auf die Übernahme  "), "{screen}");
    agent(&mut app, worker::Event::Waited);
    assert!(text(&mut app, 100, 24).contains("kopiert das Projekt"));
}

#[tokio::test]
async fn unfinished_work_comes_back() {
    let root = crate::tools::temp_project("resume");
    let data = root.join("data");
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    // Processes that other tests are just starting hold the lock too.
    let reopen = || loop {
        let space = Workspace::open(&project, &data, false).unwrap();
        if space.dir().ends_with("1") {
            break space;
        }
        drop(space);
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut space = reopen();
    space.begin(true).await.unwrap();
    std::fs::write(space.copy().join("a.txt"), "a\n").unwrap();
    let mut app = app_with(project.clone(), Ok(space));
    run(&mut app);
    agent(&mut app, worker::Event::Text("Ich beginne.".into()));
    write(&mut app, "danach");
    press(&mut app, KeyCode::Enter);
    app.save();
    drop(app);

    let mut app = app_with(project.clone(), Ok(reopen()));
    app.restore(false, false);
    let lane = app.lane();
    assert!(lane.held && lane.open && lane.restored);
    let screen = text(&mut app, 80, 30);
    for part in [
        "▌ Baue etwas",
        "Ich beginne.",
        "vor dem Ende der Aufgabe beendet",
        "wartet  danach",
    ] {
        assert!(screen.contains(part), "{part} fehlt in\n{screen}");
    }
    // Where there can be no second agent, the open changes come first.
    app.data = None;
    write(&mut app, "/new");
    press(&mut app, KeyCode::Enter);
    assert!(text(&mut app, 80, 30).contains("/apply übernimmt"));

    // Without open changes, /new is enough to start afresh next time.
    app.lane_mut().open = false;
    write(&mut app, "/new");
    press(&mut app, KeyCode::Enter);
    assert!(app.lane().tasks.is_empty());
    drop(app);
    let mut space = reopen();
    space.undo().await.unwrap().unwrap();
    let mut app = app_with(project.clone(), Ok(space));
    app.restore(false, false);
    assert!(app.lane().tasks.is_empty());
    assert!(text(&mut app, 80, 30).contains("/resume holt"));
    write(&mut app, "/resume");
    press(&mut app, KeyCode::Enter);
    assert!(text(&mut app, 80, 30).contains("Ich beginne."));
}

#[test]
fn messages_reach_only_the_agent_that_sent_them() {
    let root = crate::tools::temp_project("lane-id");
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let space = Workspace::open(&project, &root.join("data"), false).unwrap();
    let name = space.dir().file_name().unwrap().to_str().unwrap();
    let number: usize = name.parse().unwrap();
    let mut app = app_with(project, Ok(space));
    assert_eq!(app.lane().id, number);
    run(&mut app);
    // An agent that is gone has nowhere to show what it reports, even if a
    // new one has the number of its folder.
    let gone = app.lane().key + 1000;
    app.handle(Msg::Agent(gone, worker::Event::Text("Fremd".into())));
    agent(&mut app, worker::Event::Text("Eigen".into()));
    let screen = text(&mut app, 80, 24);
    assert!(
        screen.contains("Eigen") && !screen.contains("Fremd"),
        "{screen}"
    );
}

#[test]
fn menu_completes_commands() {
    let mut app = app("menu");
    write(&mut app, "/s");
    assert_eq!(app.menu().len(), 3);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.input.text(), "/steps ");
    write(&mut app, "7");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.limits.steps, 7);
    assert!(app.input.is_empty());

    write(&mut app, "/nichts");
    press(&mut app, KeyCode::Enter);
    assert!(text(&mut app, 80, 24).contains("/nichts gibt es nicht"));
}

#[test]
fn tasks_wait_until_the_model_is_connected() {
    let mut app = app("queue");
    write(&mut app, "erste");
    press(&mut app, KeyCode::Enter);
    write(&mut app, "zweite");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.lane().waiting().count(), 2);
    let screen = text(&mut app, 80, 24);
    assert!(screen.contains("   wartet  zweite"), "{screen}");
    assert!(screen.contains("Beschreibe eine Aufgabe"), "{screen}");
    app.view = View::Tasks;
    assert!(text(&mut app, 80, 24).contains("○ wartet       2  zweite"));
}

#[tokio::test]
async fn a_held_queue_continues_only_on_request() {
    let mut app = app("held");
    for task in ["erste", "zweite"] {
        write(&mut app, task);
        press(&mut app, KeyCode::Enter);
    }
    app.lane_mut().tasks[0].state = State::Cancelled;
    app.lane_mut().held = true;
    write(&mut app, "/undo");
    press(&mut app, KeyCode::Enter);
    assert!(app.lane().held);
    write(&mut app, "/home/me ist falsch");
    press(&mut app, KeyCode::Enter);
    assert!(!app.lane().held);
    let order: Vec<&str> = app.lane().tasks.iter().map(|t| &*t.text).collect();
    assert_eq!(order, ["erste", "/home/me ist falsch", "zweite"]);
}

#[test]
fn save_creates_a_config_once() {
    let mut app = app("save");
    app.command("save");
    let config = crate::config::load(&app.config).unwrap();
    assert_eq!(config.endpoints[0].url, "http://localhost:1/v1");
    app.endpoint.url = "http://other/v1".into();
    app.command("save");
    let config = crate::config::load(&app.config).unwrap();
    assert_eq!(config.endpoints[0].url, "http://localhost:1/v1");
}

fn found(app: &App, names: &[&str]) -> Msg {
    Msg::Found(Found {
        program: "llama-server".into(),
        models: names.iter().map(|name| app.root.join(name)).collect(),
        url: "http://127.0.0.1:1/v1".into(),
    })
}

fn failure(number: usize, text: &str) -> Msg {
    let text = text.into();
    Msg::Link(number, Err(Failure { text, absent: true }))
}

#[tokio::test]
async fn several_models_are_offered() {
    let mut app = app("choose");
    app.endpoint.url.clear();
    app.handle(failure(0, "Kein Modellserver gefunden"));
    assert!(app.searching);
    let models = found(&app, &["a.gguf", "b-00001-of-00002.gguf"]);
    app.handle(models);
    let screen = text(&mut app, 100, 30);
    assert!(screen.contains("/model b   starten aus"), "{screen}");
    assert!(screen.contains("Enter nehmen"), "{screen}");
    assert!(screen.contains("● noch kein Modell"), "{screen}");
    assert!(screen.contains("● Welches Modell"), "{screen}");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(server::model_in(&app.endpoint.start), Some("b"));
    assert!(app.untested && app.input.is_empty());

    app.handle(Msg::Starting(app.links));
    let screen = text(&mut app, 100, 30);
    assert!(screen.contains("llama.cpp lädt b."), "{screen}");
    assert!(!screen.contains("Welches Modell"), "{screen}");
    assert!(screen.contains("● llama.cpp startet  0,"), "{screen}");
}

#[tokio::test]
async fn a_single_model_starts_right_away() {
    let mut first = app("single");
    let models = found(&first, &["a.gguf"]);
    first.handle(models);
    assert_eq!(server::model_in(&first.endpoint.start), Some("a"));

    // With a command of one's own, the search only fills the menu.
    let mut second = app("working");
    second.endpoint.start = vec!["mine".into()];
    let models = found(&second, &["a.gguf"]);
    second.handle(models);
    assert_eq!(second.endpoint.start, ["mine"]);
}

#[test]
fn start_commands_are_kept_once() {
    let mut app = app("keep");
    let running = |name: &str| Msg::Running(0, Some(vec![name.to_string()]));
    app.handle(running("first"));
    assert!(text(&mut app, 100, 30).contains("ab jetzt selbst"));
    app.handle(running("second"));
    assert!(text(&mut app, 100, 30).contains("Gilt, bis du Agento beendest"));
    let file = config::user_file(app.user.as_ref().unwrap());
    let user = config::load(&file).unwrap();
    assert_eq!(config::start_for(&user, "http://127.0.0.1:1/v1"), ["first"]);

    app.handle(failure(0, "Beendet\nkein Speicher"));
    let screen = text(&mut app, 100, 30);
    assert!(
        screen.contains("● Beendet – versucht es weiter"),
        "{screen}"
    );
    assert!(screen.contains("   kein Speicher"), "{screen}");
}

#[test]
fn scrolling_up_stops_following() {
    let pane = Pane {
        follow: true,
        ..Pane::default()
    };
    let pane = pane.arrange(100, 10);
    assert_eq!((pane.top, pane.below()), (90, 0));
    let pane = pane.scroll(-5, true).arrange(120, 10);
    assert_eq!((pane.top, pane.below()), (85, 25));
    let pane = pane.scroll(isize::MAX, true).arrange(130, 10);
    assert_eq!(pane.top, 120);
    assert_eq!(pane.scroll(isize::MIN, true).top, 0);
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle(Msg::Input(Event::Key(KeyEvent::new(code, modifiers))));
}

fn command(app: &mut App, line: &str) {
    write(app, line);
    press(app, KeyCode::Enter);
}

/// An interface in a project with `a.txt` and a data folder of its own,
/// whose agents work in copies, without a container, and what its agents
/// report. Returns the project too.
fn agents(name: &str) -> (App, UnboundedReceiver<Msg>, PathBuf) {
    let root = crate::tools::temp_project(name);
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("a.txt"), "a\n").unwrap();
    let (app, rx) = agents_at(&project, true);
    (app, rx, project)
}

/// The same for a project that exists, in a data folder next to it. With
/// `fresh`, the first agent does not get a folder with unfinished work.
fn agents_at(project: &Path, fresh: bool) -> (App, UnboundedReceiver<Msg>) {
    let data = project.parent().unwrap().join("data");
    let (tx, rx) = unbounded_channel();
    let mut endpoint = Endpoint::new("http://localhost:1/v1".into());
    endpoint.tools = ToolMode::Text;
    let setup = Setup {
        config: project.join("agento.toml"),
        user: None,
        root: project.to_path_buf(),
        endpoint,
        limits: Limits::default(),
        isolation: Isolation::default(),
        exec: config::Allowed::default(),
        sandbox: None,
        space: Workspace::open(project, &data, fresh),
    };
    let app = App::new(setup, Arc::new(Semaphore::new(1)), tx);
    (app, rx)
}

/// Hands what the agents report to the interface until `done` holds.
async fn until(app: &mut App, rx: &mut UnboundedReceiver<Msg>, done: impl Fn(&App) -> bool) {
    let limit = tokio::time::Instant::now() + Duration::from_secs(30);
    while !done(app) {
        let Ok(msg) = tokio::time::timeout_at(limit, rx.recv()).await else {
            let screens: Vec<String> = (0..app.lanes.len())
                .map(|i| {
                    app.open = i;
                    text(app, 100, 40)
                })
                .collect();
            panic!("{}", screens.join("\n"));
        };
        app.handle(msg.unwrap());
    }
}

/// Step 1 writes a file named after the task, step 2 is done.
fn own_file(task: &str, step: usize) -> Value {
    match step {
        1 => text_call(
            "write",
            json!({ "path": format!("{task}.txt"), "content": task }),
        ),
        _ => text_call("done", json!({ "summary": format!("{task} fertig") })),
    }
}

#[tokio::test]
async fn new_while_working_creates_a_second_agent_and_opens_it() {
    let (mut app, _rx, _) = agents("ui-new");
    run(&mut app);
    let first = app.lane().id;
    command(&mut app, "/new");
    assert_eq!((app.lanes.len(), app.open), (2, 1));
    let second = app.lane().id;
    assert_ne!(first, second);
    let screen = text(&mut app, 100, 30);
    assert!(
        screen.contains(&format!("Aufgabe für Agent {second}")),
        "{screen}"
    );
    assert!(screen.contains(&format!("Agent {second}")), "{screen}");

    // Enter goes to the opened agent, which then has its own queue.
    command(&mut app, "zweite");
    let texts =
        |lane: &Lane| -> Vec<String> { lane.tasks.iter().map(|t| t.text.clone()).collect() };
    assert_eq!(texts(&app.lanes[1]), ["zweite"]);
    key(&mut app, KeyCode::Char('1'), KeyModifiers::ALT);
    assert_eq!(app.open, 0);
    let screen = text(&mut app, 100, 30);
    let target = format!("Kommt nach der laufenden Aufgabe von Agent {first} dran");
    assert!(screen.contains(&target), "{screen}");
    command(&mut app, "danach");
    assert_eq!(texts(&app.lanes[0]), ["Baue etwas", "danach"]);
    assert_eq!(app.lanes[1].tasks.len(), 1);
    key(&mut app, KeyCode::Char('2'), KeyModifiers::ALT);
    assert_eq!(app.open, 1);
    // There is no third.
    key(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(app.open, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_agents_work_at_once_and_both_land() {
    let (url, load) = fake::agents(2, 2, own_file).await;
    let (mut app, mut rx, project) = agents("ui-two");
    let mut endpoint = Endpoint::new(url);
    (endpoint.tools, endpoint.slots) = (ToolMode::Text, 2);
    let model = Model::connect(endpoint, Arc::default()).await.unwrap();
    app.link = Link::Ready(Arc::new(model));
    // The first agent has nothing to do yet, so it takes the first task.
    command(&mut app, "/new eins");
    assert_eq!(app.lanes.len(), 1);
    command(&mut app, "/new zwei");
    assert_eq!(app.lanes.len(), 2);
    assert_eq!(app.working(), 2);
    assert!(text(&mut app, 120, 30).contains("2 arbeiten"));
    let done = |app: &App| {
        let done = |lane: &Lane| lane.tasks.iter().all(|t| t.state == State::Done);
        app.working() == 0 && app.lanes.iter().all(done)
    };
    until(&mut app, &mut rx, done).await;
    for task in ["eins", "zwei"] {
        let file = project.join(format!("{task}.txt"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), format!("{task}\n"));
    }
    assert_eq!(load.lock().unwrap().most, 2);

    // The first agent takes back its own task, though the second has
    // landed since.
    key(&mut app, KeyCode::Char('1'), KeyModifiers::ALT);
    command(&mut app, "/undo");
    until(&mut app, &mut rx, |app| !app.lane().is_busy()).await;
    assert!(!project.join("eins.txt").exists());
    assert!(project.join("zwei.txt").exists());
}

#[tokio::test]
async fn ctrl_c_quits_only_on_the_second_press_while_others_work() {
    let (mut app, _rx, _) = agents("ui-quit");
    run(&mut app);
    command(&mut app, "/new");
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(!app.quit);
    let screen = text(&mut app, 100, 30);
    assert!(
        screen.contains("Noch ein Agent arbeitet. Strg+C noch einmal beendet Agento."),
        "{screen}"
    );
    // Anything in between starts over.
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Backspace);
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(!app.quit);
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.quit);
}

#[tokio::test]
async fn close_waits_for_a_resting_agent_and_frees_its_folder() {
    let (mut app, _rx, _) = agents("ui-close");
    run(&mut app);
    command(&mut app, "/new");
    let copy = app.lane().work.clone();
    assert!(copy.exists());
    command(&mut app, "/model anderes");
    assert!(text(&mut app, 100, 30).contains("wenn kein Agent mehr arbeitet"));

    key(&mut app, KeyCode::Char('1'), KeyModifiers::ALT);
    command(&mut app, "/close");
    assert_eq!(app.lanes.len(), 2);
    assert!(text(&mut app, 100, 30).contains("wenn die laufende Aufgabe beendet ist"));

    key(&mut app, KeyCode::Char('2'), KeyModifiers::ALT);
    command(&mut app, "/close");
    assert_eq!((app.lanes.len(), app.open), (1, 0));
    assert!(text(&mut app, 100, 30).contains("ist geschlossen"));
    let limit = Instant::now() + Duration::from_secs(10);
    while copy.exists() && Instant::now() < limit {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!copy.exists());
    // The last agent stays.
    app.lane_mut().running = None;
    command(&mut app, "/close");
    assert!(text(&mut app, 100, 30).contains("der einzige Agent"));
}

#[tokio::test]
async fn without_a_copy_there_is_no_second_agent() {
    let (mut app, _rx, _) = agents("ui-alone");
    app.data = None;
    run(&mut app);
    command(&mut app, "/new");
    assert_eq!(app.lanes.len(), 1);
    let screen = text(&mut app, 100, 30);
    assert!(screen.contains("arbeitet nur ein Agent."), "{screen}");
    assert!(
        screen.contains("Kommt nach der laufenden Aufgabe dran"),
        "{screen}"
    );
}

#[tokio::test]
async fn the_task_view_shows_every_agent_and_opens_the_chosen_one() {
    let (mut app, _rx, _) = agents("ui-tasks");
    run(&mut app);
    let first = app.lane().id;
    command(&mut app, "/new");
    let second = app.lane().id;
    command(&mut app, "zweite");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert!(app.view == View::Tasks);
    let screen = text(&mut app, 100, 30);
    for part in [
        format!(" Agent {first}  arbeitet · liest den Kontext"),
        "   ● läuft        1  Baue etwas".into(),
        format!(" Agent {second}  wartet  geöffnet"),
        "   ○ wartet       1  zweite".into(),
        "↑↓ wählen".into(),
    ] {
        assert!(screen.contains(&part), "{part} fehlt in\n{screen}");
    }
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.open, 0);
    assert!(app.view == View::History);
    assert_eq!(app.lanes[1].tasks.len(), 1);
    assert!(app.input.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_other_agents_report_shows_until_they_are_opened() {
    let (url, _) = fake::agents(2, 1, own_file).await;
    let (mut app, mut rx, _) = agents("ui-notices");
    let mut endpoint = Endpoint::new(url);
    (endpoint.tools, endpoint.slots) = (ToolMode::Text, 2);
    let model = Model::connect(endpoint, Arc::default()).await.unwrap();
    app.link = Link::Ready(Arc::new(model));
    command(&mut app, "/new eins");
    let first = app.lane().id;
    command(&mut app, "/new zwei");
    let second = app.lane().id;
    let done = |app: &App| app.working() == 0 && app.lanes.iter().all(|l| !l.tasks.is_empty());
    until(&mut app, &mut rx, done).await;
    let screen = text(&mut app, 100, 30);
    let notice = format!("● Agent {first} ist fertig: eins");
    assert!(screen.contains(&notice), "{screen}");
    // The opened agent shows its end itself.
    assert!(!screen.contains(&format!("Agent {second} ist")), "{screen}");
    key(&mut app, KeyCode::Char('1'), KeyModifiers::ALT);
    let screen = text(&mut app, 100, 30);
    assert!(!screen.contains(&notice), "{screen}");
}

#[test]
fn notices_take_at_most_two_lines_the_newest_last() {
    let mut app = app("notices");
    for (id, text) in [(2, "zwei"), (3, "drei"), (4, "vier")] {
        app.notices.push((id, text.into(), Ink::Good));
    }
    let screen = text(&mut app, 80, 24);
    assert!(!screen.contains("zwei"), "{screen}");
    let (drei, vier) = (screen.find("● drei"), screen.find("● vier"));
    assert!(drei.is_some() && drei < vier, "{screen}");
}

#[tokio::test]
async fn a_running_task_is_saved_at_most_every_two_seconds() {
    let (mut app, _rx, _) = agents("ui-save");
    run(&mut app);
    let folder = app.lane().work.parent().unwrap().to_path_buf();
    let saved = || std::fs::read_to_string(folder.join("session.json")).unwrap_or_default();
    agent(&mut app, worker::Event::Text("eins".into()));
    assert!(saved().contains("eins"));
    agent(&mut app, worker::Event::Text(" zwei".into()));
    assert!(!saved().contains("zwei"));
    app.save_soon(Instant::now() + lane::SAVE);
    assert!(saved().contains("eins zwei"));
    agent(&mut app, worker::Event::Text(" drei".into()));
    assert!(!saved().contains("drei"));
    // Input is saved at once, and with it everything else.
    command(&mut app, "danach");
    let text = saved();
    assert!(text.contains("drei") && text.contains("danach"), "{text}");
}

#[tokio::test]
async fn unfinished_agents_come_back_paused() {
    let root = crate::tools::temp_project("ui-restore");
    let (project, data) = (root.join("project"), root.join("data"));
    std::fs::create_dir(&project).unwrap();
    // Two tasks that `agento task` has left open, and a resting folder.
    let mut spaces = Vec::new();
    for task in ["eins", "zwei", ""] {
        let space = Workspace::open(&project, &data, true).unwrap();
        if !task.is_empty() {
            saved::start(space.dir(), task, true);
        }
        spaces.push(space);
    }
    drop(spaces);
    // Processes that other tests are just starting hold the locks too.
    let limit = Instant::now() + Duration::from_secs(10);
    let (mut app, _rx) = loop {
        let (mut app, rx) = agents_at(&project, false);
        app.restore_all(None).await;
        if app.lanes.len() == 2 || Instant::now() > limit {
            break (app, rx);
        }
        drop(app);
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(app.lanes.len(), 2);
    let texts: Vec<&str> = app.lanes.iter().map(|l| &*l.tasks[0].text).collect();
    assert_eq!(texts, ["eins", "zwei"]);
    for lane in &app.lanes {
        assert!(lane.held && lane.running.is_none() && lane.preparing.is_none());
    }
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    let screen = text(&mut app, 100, 30);
    for part in [" Agent 1  angehalten", " Agent 2  angehalten"] {
        assert!(screen.contains(part), "{part} fehlt in\n{screen}");
    }
}

#[tokio::test]
async fn quitting_waits_a_little_for_running_landings() {
    let (mut app, mut rx, _) = agents("ui-leave");
    app.lane_mut().settle(false);
    assert!(app.lane().is_busy());
    let long = Duration::from_secs(30);
    assert!(app.wait_for_landings(&mut rx, long, |_| {}).await);
    assert!(!app.lane().is_busy());

    // A task that does not end in time is left to the next start.
    run(&mut app);
    let mut screens = Vec::new();
    let short = Duration::from_millis(100);
    let started = Instant::now();
    let draw = |app: &mut App| screens.push(text(app, 100, 30));
    assert!(!app.wait_for_landings(&mut rx, short, draw).await);
    assert!(started.elapsed() >= short);
    assert!(
        screens[0].contains("● Übernahme läuft noch …"),
        "{}",
        screens[0]
    );
}

/// A planner that answers `plans` in turn, and workers that write the
/// first word of their task into a file with that name.
fn team(plans: &[&'static str]) -> impl Fn(&str, usize) -> Value + Send + Sync {
    let plans = plans.to_vec();
    move |task: &str, step: usize| {
        if task.starts_with("Plan th") {
            let plan = plans.get(step - 1).unwrap_or(&"[]");
            return text_call("done", json!({ "result": "done", "summary": plan }));
        }
        let name = task.split_whitespace().next().unwrap_or("leer");
        match step {
            1 => text_call(
                "write",
                json!({ "path": format!("{name}.txt"), "content": task }),
            ),
            _ => text_call("done", json!({ "summary": format!("{name} fertig") })),
        }
    }
}

async fn connect(app: &mut App, url: String) {
    let mut endpoint = Endpoint::new(url);
    (endpoint.tools, endpoint.slots) = (ToolMode::Text, 2);
    let model = Model::connect(endpoint, Arc::default()).await.unwrap();
    app.link = Link::Ready(Arc::new(model));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_goal_becomes_a_plan_that_agents_carry_out_once_approved() {
    let two = r#"[{"description": "eins bauen", "acceptance": "eins.txt steht"},
        {"description": "zwei bauen", "deps": [1]}]"#;
    let (url, _) = fake::agents(2, 0, team(&[two])).await;
    let (mut app, mut rx, project) = agents("ui-plan");
    connect(&mut app, url).await;
    command(&mut app, "/go");
    assert!(text(&mut app, 100, 30).contains("Es gibt keinen Plan"));
    command(&mut app, "/plan Baue beides");
    assert!(app.planning);
    until(&mut app, &mut rx, |app| !app.planning).await;
    let screen = text(&mut app, 100, 40);
    assert!(screen.contains("Plan mit 2 Aufgaben:"), "{screen}");
    assert!(screen.contains("fertig, wenn: eins.txt steht"), "{screen}");
    assert!(screen.contains("/go führt den Plan aus"), "{screen}");
    // Nothing runs before the user has said so.
    assert_eq!((app.lanes.len(), app.working()), (1, 0));

    command(&mut app, "/go");
    assert_eq!(
        (app.lanes.len(), app.working()),
        (2, 1),
        "the second builds on the first"
    );
    until(&mut app, &mut rx, |app| app.plan.is_none() && !app.planning).await;
    // The conversation of the user stays its own; each task had an agent.
    assert_eq!(app.lanes.len(), 3);
    assert!(app.lane().tasks.is_empty());
    assert!(project.join("eins.txt").exists());
    let told = std::fs::read_to_string(project.join("zwei.txt")).unwrap();
    assert!(told.contains("- eins bauen: eins fertig"), "{told}");
    let screen = text(&mut app, 100, 40);
    assert!(
        screen.contains("Plan beendet: 2 von 2 Aufgaben sind gelandet."),
        "{screen}"
    );
    assert!(
        screen.contains("Der Planer sieht keine weitere Aufgabe"),
        "{screen}"
    );
    let graph = app.store.read().unwrap();
    assert!(graph.is_settled() && graph.tasks.len() == 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_small_goal_starts_at_once_and_a_new_plan_replaces_an_old_one() {
    let two = r#"[{"description": "eins bauen"}, {"description": "zwei bauen"}]"#;
    let one = r#"[{"description": "klein bauen"}]"#;
    let (url, _) = fake::agents(2, 0, team(&[two])).await;
    let (mut app, mut rx, project) = agents("ui-plan-small");
    connect(&mut app, url).await;
    command(&mut app, "/plan Baue beides");
    until(&mut app, &mut rx, |app| !app.planning).await;
    assert_eq!(app.store.read().unwrap().tasks.len(), 2);

    // Each plan has a planner of its own, which begins anew.
    let (url, _) = fake::agents(2, 0, team(&[one])).await;
    connect(&mut app, url).await;
    command(&mut app, "/plan Baue es klein");
    until(&mut app, &mut rx, |app| app.plan.is_none() && !app.planning).await;
    assert!(project.join("klein.txt").exists() && !project.join("eins.txt").exists());
    let graph = app.store.read().unwrap();
    assert_eq!(graph.tasks.len(), 1, "the plan that never ran is gone");
    let screen = text(&mut app, 100, 40);
    assert!(
        screen.contains("Plan beendet: Die Aufgabe ist gelandet."),
        "{screen}"
    );
}
