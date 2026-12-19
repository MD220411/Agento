use crate::config::{Limits, Result, ToolMode};
use crate::model::{self, Args, Call, Fault, Model, Reply};
use crate::tools::Tools;
use crate::workspace::write_safely;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SYSTEM: &str = "You are a software engineer working in a project directory. \
Complete the task you are given using the tools.

Rules:
- Look before you change: search and read the relevant code first.
- Make the smallest change that solves the task. No unrelated changes, no new \
dependencies unless the task requires them.
- Verify your work with the project's build or tests when they exist.
- When the task is complete, call `done` with result `done` and a short summary of \
what you changed and how you verified it. If you cannot complete it, call `done` \
with result `failed` and say what is missing and why.
- Report only what you did. Give numbers, test results and measurements only from \
commands you ran in this task.
- You are one agent working alone. You cannot start other agents or do work in \
parallel, so never say you did; only the user can start more agents.
- If you are only asked a question, answer it without changing files.
- Write to the user in the language of the task.";

const ELIDED: &str = "[old tool output removed to save context]";
const NUDGE: &str =
    "No tool call found. Call a tool to continue, or call `done` if the task is complete.";
/// Steps before the limit at which the model is told to wrap up.
const WARNING: usize = 5;
/// Steps in a row with the same calls and the same results that end a task.
const REPEATS: usize = 3;
/// Times a task may call itself done while a check of the project fails.
const CHECKED: usize = 3;

/// The first pause before a step starts over; later ones are longer by
/// these factors. Tests have no time to wait.
const PAUSE: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_secs(1)
};
const PAUSES: [u32; 6] = [1, 2, 4, 8, 16, 30];
/// 5xx in a row after which a step fails: some servers reject too long a
/// context so, which no repetition cures.
const FAILURES: usize = 5;
/// How long a step waits for a server that cannot be reached.
const ABSENCE: Duration = Duration::from_secs(15 * 60);

/// Why a task ended that used up its steps. Unlike other failures, this one
/// leaves work that can simply go on.
#[derive(Debug)]
pub struct OutOfSteps(pub usize);

impl std::fmt::Display for OutOfSteps {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Schrittlimit von {} erreicht", self.0)
    }
}

impl std::error::Error for OutOfSteps {}

/// Why a task ended that its model has called failed, in its words.
#[derive(Debug)]
pub struct GaveUp(pub String);

impl std::fmt::Display for GaveUp {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GaveUp {}

/// What an agent reports while it works. The interface only displays these.
pub enum Event {
    /// A new model turn begins.
    Step(usize),
    /// The current step starts over; what it has shown so far is void.
    Retry,
    /// The next piece of the model's reasoning.
    Thought(String),
    /// The next piece of the model's reply, including tool markup in text mode.
    Text(String),
    /// A tool call is being written: its name and the characters so far.
    Drafting(String, usize),
    /// Context tokens in use and tokens per second, after each model turn.
    Usage {
        context: u64,
        speed: f32,
    },
    Call {
        id: usize,
        name: String,
        args: Args,
    },
    Result {
        id: usize,
        output: String,
        elapsed: Duration,
    },
    /// Waits for something that others are using right now.
    Waiting(Wait),
    /// Has got the slot, the place or the lock it waited for.
    Waited,
}

pub type Emit<'a> = &'a (dyn Fn(Event) + Send + Sync);

/// What an agent waits for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wait {
    /// A slot of the model server.
    Model,
    /// A place for a heavy command.
    Command,
    /// The model server, which cannot be reached.
    Server,
    /// The project lock, held by the agent with this number while it takes
    /// its changes over; the number is known only in this process.
    Landing(Option<usize>),
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub steps: usize,
    pub model: Duration,
    pub tools: Duration,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Time spent waiting for a slot of the model server.
    pub slot_wait: Duration,
    /// Time spent waiting for a place for a heavy command.
    pub queue: Duration,
    /// Time from sending a request to its first token, summed over steps.
    pub first_token: Duration,
    /// Prompt tokens the server took from its cache.
    pub cached_tokens: u64,
    /// Time spent waiting for the project lock, to begin and to land.
    pub lock: Duration,
}

impl Stats {
    /// Adds the figures of a further attempt at the same task.
    pub fn add(&mut self, more: &Stats) {
        self.steps += more.steps;
        self.model += more.model;
        self.tools += more.tools;
        self.prompt_tokens += more.prompt_tokens;
        self.completion_tokens += more.completion_tokens;
        self.slot_wait += more.slot_wait;
        self.queue += more.queue;
        self.first_token += more.first_token;
        self.cached_tokens += more.cached_tokens;
        self.lock += more.lock;
    }
}

/// One agent and its conversation. Later tasks build on earlier ones.
pub struct Session {
    pub model: Arc<Model>,
    pub limits: Limits,
    /// Figures of the current or latest task.
    pub stats: Stats,
    tools: Arc<Tools>,
    messages: Vec<Value>,
    calls: usize,
    /// With a human present, a reply without tool calls is an answer.
    /// Without one, the model is asked to carry on.
    interactive: bool,
    /// Where the conversation is saved after every step.
    file: Option<PathBuf>,
    /// What the model is told it is.
    role: &'static str,
}

impl Session {
    pub fn new(model: Arc<Model>, tools: Arc<Tools>, limits: Limits, interactive: bool) -> Self {
        Session {
            model,
            limits,
            stats: Stats::default(),
            tools,
            messages: Vec::new(),
            calls: 0,
            interactive,
            file: None,
            role: SYSTEM,
        }
    }

    /// Gives the model another part than that of an engineer.
    pub fn with_role(mut self, role: &'static str) -> Self {
        self.role = role;
        self
    }

    /// Keeps the conversation in a file.
    pub fn keep(&mut self, file: PathBuf) {
        self.file = Some(file);
    }

    /// Whether a human is present to answer.
    pub fn is_interactive(&self) -> bool {
        self.interactive
    }

    /// Continues the conversation in the file.
    pub fn restore(&mut self) {
        let text = self.file.as_ref().and_then(|file| std::fs::read(file).ok());
        let messages = text.and_then(|text| serde_json::from_slice(&text).ok());
        self.messages = messages.unwrap_or_default();
    }

    fn save(&self) {
        if let (Some(file), Ok(text)) = (&self.file, serde_json::to_vec(&self.messages)) {
            // Without it, only a restart loses the conversation.
            let _ = write_safely(file, &text);
        }
    }

    /// Works on a task until the model calls `done` or a limit is hit. The
    /// future may be dropped to cancel; the session stays usable.
    pub async fn run(&mut self, task: &str, emit: Emit<'_>) -> Result<String> {
        let defs = self.tools.definitions();
        self.stats = Stats::default();
        self.add_task(task, &defs);
        self.save();
        // Roughly three quarters of the window, at about four characters a token.
        let budget = self.model.context() * 3;
        let mut idle = 0;
        let (mut latest, mut repeats) = (String::new(), 0);
        // Whether the task may have changed something, and how often it was
        // called done while a check failed.
        let (mut changed, mut red) = (false, 0);

        for step in 1..=self.limits.steps {
            self.stats.steps = step;
            emit(Event::Step(step));
            trim_context(&mut self.messages, budget);

            let reply = self.ask(&defs, emit).await?;
            if reply.calls.is_empty() {
                let answer = model::prose(reply.message["content"].as_str().unwrap_or(""));
                let answer = answer.to_string();
                self.messages.push(reply.message);
                self.save();
                if self.interactive && !answer.is_empty() {
                    return Ok(answer);
                }
                idle += 1;
                if idle == 3 {
                    return Err("Das Modell ruft keine Werkzeuge mehr auf".into());
                }
                self.messages
                    .push(json!({ "role": "user", "content": NUDGE }));
                continue;
            }
            idle = 0;
            self.messages.push(reply.message);

            let (started, queued) = (Instant::now(), self.stats.queue);
            let mut results = self.execute(&reply.calls, emit).await;
            let reads = |c: &Call| matches!(&*c.name, "read" | "search" | "done");
            changed |= !reply.calls.iter().all(reads);
            // What the model says about the end of the task: its summary,
            // and whether it gave up.
            let done = reply.calls.iter().position(is_done);
            let said = done.and_then(|i| reply.calls[i].args.as_ref().ok());
            let said = said.map(|args| {
                // A planner's summary is a list, which some models do not
                // write as text.
                let summary = match &args["summary"] {
                    Value::String(text) => text.trim().to_string(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                let result = args["result"].as_str().unwrap_or("").trim();
                (summary, result.eq_ignore_ascii_case("failed"))
            });
            // Done is not what the model says: the checks of the project
            // decide, and their report is the answer to its call.
            let mut failing = None;
            if let (Some(i), Some((_, false)), true) = (done, &said, changed) {
                if let Some((name, report)) = self.check(emit).await {
                    results[i] = report;
                    failing = Some(name);
                }
            }
            // Waiting for a place is no time spent in tools.
            let waited = self.stats.queue - queued;
            self.stats.tools += started.elapsed().saturating_sub(waited);
            self.add_results(&reply.calls, &results);
            self.save();

            match (said, failing) {
                (Some((summary, false)), None) => return Ok(summary),
                (Some((summary, true)), _) if summary.is_empty() => {
                    let text = "Das Modell hat die Aufgabe nicht gelöst";
                    return Err(Box::new(GaveUp(text.into())));
                }
                (Some((summary, true)), _) => return Err(Box::new(GaveUp(summary))),
                (_, Some(name)) => {
                    red += 1;
                    if red == CHECKED {
                        let text = format!(
                            "Der Check `{name}` des Projekts ist rot, auch nach {CHECKED} Anläufen"
                        );
                        return Err(text.into());
                    }
                }
                (None, None) => {}
            }
            // A model that gets the same answers to the same calls again and
            // again would only use up its steps.
            let calls: Vec<_> = reply.calls.iter().map(|c| (&c.name, &c.args)).collect();
            let turn = format!("{calls:?}{results:?}");
            repeats = if turn == latest { repeats + 1 } else { 1 };
            latest = turn;
            if repeats == REPEATS {
                return Err("Das Modell wiederholt dieselben Aufrufe ohne neues Ergebnis".into());
            }
            if self.limits.steps - step == WARNING && self.limits.steps > 2 * WARNING {
                self.note(&format!(
                    "Only {WARNING} steps are left for this task. Wrap up now: leave the files \
                    in a consistent state, then call `done`, with result `failed` and what is \
                    missing if the task is not complete."
                ));
                self.save();
            }
        }
        Err(Box::new(OutOfSteps(self.limits.steps)))
    }

    /// Asks the model for the next turn. While the server is away, the step
    /// waits and starts over; only a reply changes the conversation.
    async fn ask(&mut self, defs: &Value, emit: Emit<'_>) -> Result<Reply> {
        let mut patience = Patience::default();
        loop {
            let started = Instant::now();
            match self.model.chat(&self.messages, defs, emit).await {
                Ok(reply) => {
                    self.count(&reply, started.elapsed());
                    return Ok(reply);
                }
                Err(fault) => {
                    let pause = patience.pause(&fault).ok_or(fault)?;
                    emit(Event::Waiting(Wait::Server));
                    tokio::time::sleep(pause).await;
                    emit(Event::Retry);
                }
            }
        }
    }

    /// Adds a reply to the figures. Waiting for a slot is no model time.
    fn count(&mut self, reply: &Reply, elapsed: Duration) {
        let stats = &mut self.stats;
        stats.model += elapsed.saturating_sub(reply.waited);
        stats.slot_wait += reply.waited;
        stats.first_token += reply.first_token.unwrap_or_default();
        stats.cached_tokens += reply.cached_tokens.unwrap_or(0);
        stats.prompt_tokens += reply.prompt_tokens;
        stats.completion_tokens += reply.completion_tokens;
    }

    fn add_task(&mut self, task: &str, defs: &Value) {
        // The system prompt stays byte-identical across tasks so the server
        // can reuse its prefix cache.
        let mut system = self.role.to_string();
        system.push_str(&self.tools.project_rules());
        if self.model.mode() == ToolMode::Text {
            system.push_str(&model::text_mode_prompt(defs));
        }
        let system = json!({ "role": "system", "content": system });
        match self.messages.first_mut() {
            Some(first) => *first = system,
            None => self.messages.push(system),
        }
        // A cancelled turn leaves calls without results, which servers reject.
        let last = self.messages.len() - 1;
        let open: Vec<Value> = self.messages[last]["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|call| tool_message(&call["id"], "cancelled by the user"))
            .collect();
        self.messages.extend(open);
        // Some chat templates insist on alternating roles.
        let last = self.messages.len() - 1;
        if self.messages[last]["role"] == "user" {
            let before = self.messages[last]["content"].as_str().unwrap_or("");
            self.messages[last]["content"] = json!(format!("Earlier:\n{before}\n\nNow:\n{task}"));
        } else {
            self.messages
                .push(json!({ "role": "user", "content": task }));
        }
    }

    /// Runs the checks of the project where the agent works. Returns the
    /// name of the first that fails and what to tell the model about it.
    async fn check(&mut self, emit: Emit<'_>) -> Option<(String, String)> {
        for (name, command) in self.limits.checks.clone() {
            let id = self.calls;
            self.calls += 1;
            let args: Args = Ok(json!({ "command": command, "timeout": 600 }));
            emit(Event::Call {
                id,
                name: "shell".into(),
                args: args.clone(),
            });
            let started = Instant::now();
            let output = self.tools.run("shell", &args).await;
            emit(Event::Result {
                id,
                output: output.clone(),
                elapsed: started.elapsed(),
            });
            if !output.starts_with("exit code 0\n") {
                let report = format!(
                    "not done: the project's check `{name}` failed. Fix what it reports and \
                    call `done` again. If you cannot, call `done` with result `failed`.\n\
                    $ {command}\n{output}"
                );
                return Some((name, report));
            }
        }
        None
    }

    /// Tells the model something in the middle of a task. Some chat
    /// templates insist on alternating roles, so it joins a message of the
    /// user that is already there.
    fn note(&mut self, text: &str) {
        match self.messages.last_mut() {
            Some(last) if last["role"] == "user" => {
                let before = last["content"].as_str().unwrap_or("");
                last["content"] = json!(format!("{before}\n{text}"));
            }
            _ => self
                .messages
                .push(json!({ "role": "user", "content": text })),
        }
    }

    fn add_results(&mut self, calls: &[Call], results: &[String]) {
        match self.model.mode() {
            ToolMode::Native => {
                for (call, result) in calls.iter().zip(results) {
                    self.messages.push(tool_message(&json!(call.id), result));
                }
            }
            ToolMode::Text => {
                let content: String = results
                    .iter()
                    .map(|r| format!("<tool_response>\n{r}\n</tool_response>\n"))
                    .collect();
                self.messages
                    .push(json!({ "role": "user", "content": content }));
            }
        }
    }

    /// Read-only calls from one reply run concurrently; anything that writes
    /// runs in the order the model gave.
    async fn execute(&mut self, calls: &[Call], emit: Emit<'_>) -> Vec<String> {
        let first = self.calls;
        self.calls += calls.len();
        let begin = |i: usize, call: &Call| {
            emit(Event::Call {
                id: first + i,
                name: call.name.clone(),
                args: call.args.clone(),
            });
        };
        let end = |i: usize, output: &str, elapsed: Duration| {
            emit(Event::Result {
                id: first + i,
                output: output.to_string(),
                elapsed,
            });
        };
        let mut results = Vec::with_capacity(calls.len());
        let read_only = |c: &Call| matches!(&*c.name, "read" | "search");
        if calls.len() > 1 && calls.iter().all(read_only) {
            let mut tasks = Vec::with_capacity(calls.len());
            for (i, call) in calls.iter().enumerate() {
                begin(i, call);
                let (tools, name, args) =
                    (self.tools.clone(), call.name.clone(), call.args.clone());
                tasks.push(tokio::spawn(async move {
                    let started = Instant::now();
                    (tools.run(&name, &args).await, started.elapsed())
                }));
            }
            for (i, task) in tasks.into_iter().enumerate() {
                let (output, elapsed) = task
                    .await
                    .unwrap_or_else(|e| (format!("error: {e}"), Duration::ZERO));
                end(i, &output, elapsed);
                results.push(output);
            }
        } else {
            let waiting = |waits: bool| {
                emit(if waits {
                    Event::Waiting(Wait::Command)
                } else {
                    Event::Waited
                });
            };
            for (i, call) in calls.iter().enumerate() {
                if is_done(call) {
                    results.push("ok".into());
                    continue;
                }
                begin(i, call);
                let (started, waited) = (Instant::now(), self.tools.waited());
                let output = self.tools.run_with(&call.name, &call.args, &waiting).await;
                // The time shown is that of the command, without the queue.
                let queue = self.tools.waited() - waited;
                self.stats.queue += queue;
                end(i, &output, started.elapsed().saturating_sub(queue));
                results.push(output);
            }
        }
        results
    }
}

/// How long a step keeps trying while the server is away.
#[derive(Default)]
struct Patience {
    tries: usize,
    /// 5xx in a row.
    failures: usize,
    /// Since when nothing answers.
    away: Option<Instant>,
}

impl Patience {
    /// The pause before the next try, or None if trying again is no use.
    fn pause(&mut self, fault: &Fault) -> Option<Duration> {
        match fault {
            Fault::Rejected(_) => return None,
            Fault::Failed(_) => {
                self.failures += 1;
                if self.failures == FAILURES {
                    return None;
                }
            }
            Fault::Gone(_) => {
                self.failures = 0;
                if self.away.get_or_insert_with(Instant::now).elapsed() >= ABSENCE {
                    return None;
                }
            }
        }
        let factor = PAUSES[self.tries.min(PAUSES.len() - 1)];
        self.tries += 1;
        Some(PAUSE * factor)
    }
}

/// `done` ends the task only when its arguments are usable.
fn is_done(call: &Call) -> bool {
    call.name == "done" && call.args.is_ok()
}

fn tool_message(id: &Value, content: &str) -> Value {
    json!({ "role": "tool", "tool_call_id": id, "content": content })
}

/// Replaces the oldest tool outputs with a placeholder once the conversation
/// outgrows the budget, until it takes half of it. The task and the latest
/// messages are never touched.
fn trim_context(messages: &mut [Value], budget: usize) {
    let size = |m: &Value| {
        m["content"].as_str().map_or(0, str::len)
            + m.get("tool_calls").map_or(0, |t| t.to_string().len())
    };
    let mut total: usize = messages.iter().map(size).sum();
    if total <= budget {
        return;
    }
    // Well below the budget: every cut changes the start of the conversation,
    // after which the server has to read all of it again.
    let target = budget / 2;
    let recent = messages.len().saturating_sub(4);
    for m in messages[..recent].iter_mut().skip(2) {
        if total <= target {
            break;
        }
        let is_output = m["role"] == "tool"
            || m["content"]
                .as_str()
                .is_some_and(|c| c.starts_with("<tool_response>"));
        let len = size(m);
        if is_output && len > ELIDED.len() {
            m["content"] = json!(ELIDED);
            total -= len - ELIDED.len();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::Endpoint;
    use crate::model::fake;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    /// A model server that answers with the scripted assistant messages in
    /// order and records the request bodies it received. A number instead
    /// of a message answers with that HTTP status.
    pub(crate) async fn mock(replies: Vec<Value>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        // The first request asks for the model list.
        let answers = std::iter::once(None).chain(replies.into_iter().map(Some));
        (url, serve(listener, answers.collect()))
    }

    /// Gives one answer per connection and stops after the last. None is
    /// the model list.
    fn serve(listener: TcpListener, answers: Vec<Option<Value>>) -> Arc<Mutex<Vec<String>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            for answer in answers {
                let (mut sock, _) = listener.accept().await.unwrap();
                let request = fake::read(&mut sock).await;
                let (_, body) = request.expect("client closed the connection early");
                if answer.is_some() {
                    log.lock().unwrap().push(body);
                }
                let (status, answer) = match answer {
                    None => ("200 OK".into(), json!({ "data": [{ "id": "test" }] })),
                    Some(Value::Number(code)) => (format!("{code} Fehler"), json!("kaputt")),
                    Some(reply) => (
                        "200 OK".into(),
                        json!({
                            "choices": [{ "message": reply }],
                            "usage": { "prompt_tokens": 10, "completion_tokens": 5 },
                        }),
                    ),
                };
                fake::answer(sock, &status, &answer.to_string()).await;
            }
        });
        seen
    }

    async fn agent(name: &str, mode: ToolMode, replies: Vec<Value>) -> AgentRun {
        let root = crate::tools::temp_project(name);
        std::fs::write(root.join("hello.txt"), "hello world\n").unwrap();
        let (url, seen) = mock(replies).await;
        let mut session = session(&root, url, mode, Limits::default()).await;
        let result = session.run("Replace world.", &|_| {}).await;
        let stats = session.stats.clone();
        let requests = seen.lock().unwrap().clone();
        AgentRun {
            root,
            result,
            stats,
            requests,
        }
    }

    async fn session(
        root: &std::path::Path,
        url: String,
        mode: ToolMode,
        limits: Limits,
    ) -> Session {
        let mut ep = Endpoint::new(url);
        ep.tools = mode;
        let model = Arc::new(Model::connect(ep, Arc::default()).await.unwrap());
        assert_eq!(model.name(), "test");
        let tools = Arc::new(Tools::new(root.to_path_buf(), &limits, None));
        Session::new(model, tools, limits, false)
    }

    struct AgentRun {
        root: std::path::PathBuf,
        result: Result<String>,
        stats: Stats,
        requests: Vec<String>,
    }

    pub(crate) fn text_call(name: &str, args: Value) -> Value {
        let call = json!({ "name": name, "arguments": args });
        json!({ "role": "assistant", "content": format!("<tool_call>\n{call}\n</tool_call>") })
    }

    #[tokio::test]
    async fn text_mode_agent_edits_a_file() {
        let run = agent(
            "text-agent",
            ToolMode::Text,
            vec![
                text_call("read", json!({ "path": "hello.txt" })),
                json!({ "role": "assistant", "content": "Let me think about it." }),
                text_call(
                    "edit",
                    json!({ "path": "hello.txt", "old": "world", "new": "agento" }),
                ),
                text_call("done", json!({ "summary": "replaced" })),
            ],
        )
        .await;
        assert_eq!(run.result.unwrap(), "replaced");
        assert_eq!(
            std::fs::read_to_string(run.root.join("hello.txt")).unwrap(),
            "hello agento\n"
        );
        assert_eq!(run.stats.steps, 4);
        assert_eq!(run.stats.prompt_tokens, 40);
        assert!(
            run.requests[0].contains("<tool_call>"),
            "tool format is in the system prompt"
        );
        assert!(!run.requests[0].contains("\"tools\""));
        assert!(run.requests[1].contains("<tool_response>\\n1\\thello world"));
        assert!(run.requests[2].contains("No tool call found"));
    }

    #[tokio::test]
    async fn native_mode_agent_creates_a_file() {
        let call = |id: &str, name: &str, arguments: Value| {
            json!({ "role": "assistant", "content": null, "tool_calls": [{
                "id": id, "type": "function",
                "function": { "name": name, "arguments": arguments },
            }]})
        };
        let run = agent(
            "native-agent",
            ToolMode::Native,
            vec![
                // Arguments as a JSON string, as the OpenAI format specifies.
                call(
                    "a1",
                    "write",
                    json!("{\"path\":\"new.txt\",\"content\":\"hi\"}"),
                ),
                call("a2", "done", json!({ "summary": "created" })),
            ],
        )
        .await;
        assert_eq!(run.result.unwrap(), "created");
        assert_eq!(
            std::fs::read_to_string(run.root.join("new.txt")).unwrap(),
            "hi\n"
        );
        assert!(run.requests[0].contains("\"tools\""));
        assert!(run.requests[1].contains("\"tool_call_id\":\"a1\""));
        assert!(run.requests[1].contains("wrote new.txt"));
    }

    #[tokio::test]
    async fn the_rules_of_the_project_are_part_of_every_task() {
        let root = crate::tools::temp_project("rules");
        std::fs::write(
            root.join("AGENTO.md"),
            "Die Schnittstellen sind eingefroren.\n",
        )
        .unwrap();
        let done = text_call("done", json!({ "result": "done", "summary": "ok" }));
        let (url, seen) = mock(vec![done]).await;
        let mut session = session(&root, url, ToolMode::Text, Limits::default()).await;
        session.run("Change it.", &|_| {}).await.unwrap();
        let seen = seen.lock().unwrap();
        let request = seen.last().unwrap();
        assert!(request.contains("from its AGENTO.md"), "{request}");
        assert!(request.contains("Die Schnittstellen sind eingefroren."));
    }

    /// A check that is green once the folder `sub` exists, in every shell.
    fn checked() -> Limits {
        Limits {
            checks: vec![("test".into(), "cd sub".into())],
            ..Limits::default()
        }
    }

    fn write(path: &str) -> Value {
        text_call("write", json!({ "path": path, "content": "x" }))
    }

    fn done() -> Value {
        text_call("done", json!({ "result": "done", "summary": "fertig" }))
    }

    #[tokio::test]
    async fn a_task_is_done_only_when_the_checks_are_green() {
        let root = crate::tools::temp_project("checked");
        let replies = vec![write("a.txt"), done(), write("sub/b.txt"), done()];
        let (url, seen) = mock(replies).await;
        let mut session = session(&root, url, ToolMode::Text, checked()).await;
        assert_eq!(session.run("Change it.", &|_| {}).await.unwrap(), "fertig");
        assert_eq!(session.stats.steps, 4);
        // The report of the check was the answer to the first `done`.
        let seen = seen.lock().unwrap();
        let told = |request: &&String| request.contains("check `test` failed");
        assert_eq!(seen.iter().filter(told).count(), 2, "{}", seen.len());
    }

    #[tokio::test]
    async fn checks_that_stay_red_fail_the_task() {
        let root = crate::tools::temp_project("checked-red");
        let mut replies = vec![write("a.txt")];
        replies.extend((0..CHECKED).flat_map(|i| [write(&format!("{i}.txt")), done()]));
        let (url, _) = mock(replies).await;
        let mut session = session(&root, url, ToolMode::Text, checked()).await;
        let error = session.run("Change it.", &|_| {}).await.unwrap_err();
        assert!(error.to_string().contains("Check `test`"), "{error}");
    }

    #[tokio::test]
    async fn a_task_that_changed_nothing_or_gave_up_is_not_checked() {
        let root = crate::tools::temp_project("checked-not");
        let search = text_call("search", json!({ "pattern": "x" }));
        let (url, _) = mock(vec![search, done()]).await;
        let mut asked = session(&root, url, ToolMode::Text, checked()).await;
        assert_eq!(asked.run("What is x?", &|_| {}).await.unwrap(), "fertig");

        let failed = text_call(
            "done",
            json!({ "result": "failed", "summary": "geht nicht" }),
        );
        let (url, _) = mock(vec![write("a.txt"), failed]).await;
        let mut gives_up = session(&root, url, ToolMode::Text, checked()).await;
        let error = gives_up.run("Change it.", &|_| {}).await.unwrap_err();
        assert_eq!(error.to_string(), "geht nicht");
    }

    #[tokio::test]
    async fn a_task_the_model_gives_up_fails() {
        let root = crate::tools::temp_project("gives-up");
        let failed = json!({ "result": "failed", "summary": "Es fehlt die Datei." });
        let (url, _) = mock(vec![text_call("done", failed)]).await;
        let mut session = session(&root, url, ToolMode::Text, Limits::default()).await;
        let error = session.run("Change it.", &|_| {}).await.unwrap_err();
        assert_eq!(error.to_string(), "Es fehlt die Datei.");
    }

    #[tokio::test]
    async fn the_same_calls_with_the_same_results_end_the_task() {
        let root = crate::tools::temp_project("repeats");
        let (url, _) = mock(vec![text_call("search", json!({ "pattern": "x" })); 4]).await;
        let mut session = session(&root, url, ToolMode::Text, Limits::default()).await;
        let error = session.run("Loop.", &|_| {}).await.unwrap_err();
        assert!(error.to_string().contains("wiederholt"), "{error}");
        assert_eq!(session.stats.steps, REPEATS);
    }

    #[tokio::test]
    async fn the_model_is_told_when_few_steps_are_left() {
        let root = crate::tools::temp_project("warned");
        let search = |i: usize| text_call("search", json!({ "pattern": format!("x{i}") }));
        let (url, seen) = mock((1..=11).map(search).collect()).await;
        let limits = Limits {
            steps: 11,
            ..Limits::default()
        };
        let mut session = session(&root, url, ToolMode::Text, limits).await;
        assert!(session.run("Loop.", &|_| {}).await.is_err());
        let seen = seen.lock().unwrap();
        let warned = |request: &&String| request.contains("Only 5 steps are left");
        // Told once after the sixth step, and it stays in the conversation.
        assert_eq!(seen.iter().filter(warned).count(), 5, "{}", seen.len());
        assert!(warned(&seen.last().unwrap()));
    }

    #[tokio::test]
    async fn stops_at_the_step_limit() {
        let root = crate::tools::temp_project("limit");
        let (url, _) = mock(vec![text_call("search", json!({ "pattern": "x" })); 2]).await;
        let limits = Limits {
            steps: 2,
            ..Limits::default()
        };
        let mut session = session(&root, url, ToolMode::Text, limits).await;
        let error = session.run("Loop.", &|_| {}).await.unwrap_err();
        assert_eq!(error.to_string(), "Schrittlimit von 2 erreicht");
        assert_eq!(session.stats.steps, 2);
    }

    #[tokio::test]
    async fn time_in_the_queue_is_no_tool_time() {
        let root = crate::tools::temp_project("queued");
        let replies = vec![
            text_call("shell", json!({ "command": "echo hi" })),
            text_call("done", json!({ "summary": "ran" })),
        ];
        let (url, _) = mock(replies).await;
        let mut session = session(&root, url, ToolMode::Text, Limits::default()).await;
        let queue = Arc::new(tokio::sync::Semaphore::new(1));
        let tools = Tools::new(root, &Limits::default(), None).queue(queue.clone());
        session.tools = Arc::new(tools);
        // The command of another agent has the only place for a while.
        let other = queue.try_acquire_owned().unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            drop(other);
        });

        let seen = Mutex::new((Vec::new(), Vec::new()));
        let emit = |event| match event {
            Event::Waiting(wait) => seen.lock().unwrap().0.push(wait),
            Event::Result { elapsed, .. } => seen.lock().unwrap().1.push(elapsed),
            _ => {}
        };
        assert_eq!(session.run("Run it.", &emit).await.unwrap(), "ran");
        let (waits, elapsed) = seen.into_inner().unwrap();
        assert_eq!(waits, [Wait::Command]);
        let stats = &session.stats;
        assert!(stats.queue > Duration::from_secs(1), "{:?}", stats.queue);
        assert!(elapsed[0] < stats.queue, "{elapsed:?} {:?}", stats.queue);
        assert!(
            stats.tools < stats.queue,
            "{:?} {:?}",
            stats.tools,
            stats.queue
        );
    }

    #[tokio::test]
    async fn continues_after_a_cancelled_turn() {
        let root = crate::tools::temp_project("continue");
        let call = json!({ "role": "assistant", "content": "", "tool_calls": [{
            "id": "s1", "type": "function",
            "function": { "name": "shell", "arguments": "{\"command\":\"sleep 20\"}" },
        }]});
        let answer = json!({ "role": "assistant", "content": "It is a test." });
        let (url, seen) = mock(vec![call, answer]).await;
        let mut session = session(&root, url, ToolMode::Native, Limits::default()).await;
        session.interactive = true;

        let started = Instant::now();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = move |e: Event| {
            if matches!(e, Event::Call { .. }) {
                let _ = tx.send(());
            }
        };
        tokio::select! {
            _ = session.run("Wait.", &emit) => panic!("should have been cancelled"),
            _ = rx.recv() => {}
        }
        assert!(started.elapsed() < Duration::from_secs(15));

        let result = session.run("What is this?", &|_| {}).await;
        assert_eq!(result.unwrap(), "It is a test.");
        let request: Value = serde_json::from_str(&seen.lock().unwrap()[1]).unwrap();
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[3]["tool_call_id"], "s1");
        assert_eq!(messages[3]["content"], "cancelled by the user");
        assert_eq!(messages[4]["content"], "What is this?");
    }

    /// Runs a task to its end and returns how long it took.
    async fn timed(session: &mut Session) -> Duration {
        let started = Instant::now();
        session.run("Go.", &|_| {}).await.unwrap();
        started.elapsed()
    }

    #[tokio::test]
    async fn waiting_for_a_slot_is_no_model_time() {
        let root = crate::tools::temp_project("slot");
        let done = text_call("done", json!({ "summary": "ok" }));
        let (url, _) = mock(vec![done.clone(), done]).await;
        let mut ep = Endpoint::new(url);
        (ep.tools, ep.slots) = (ToolMode::Text, 1);
        let model = Arc::new(Model::connect(ep, Arc::default()).await.unwrap());
        let limits = Limits::default();
        let tools = Arc::new(Tools::new(root, &limits, None));
        let mut first = Session::new(model.clone(), tools.clone(), limits.clone(), false);
        let mut second = Session::new(model, tools, limits, false);
        // The first takes the slot, the second waits for it.
        let (_, elapsed) = tokio::join!(timed(&mut first), timed(&mut second));
        let stats = &second.stats;
        assert!(!stats.slot_wait.is_zero());
        assert!(stats.model + stats.slot_wait <= elapsed);
    }

    /// The events of a run that are about waiting, in order.
    fn waits<'a>(events: &'a Mutex<Vec<&'static str>>) -> impl Fn(Event) + Send + Sync + 'a {
        move |e: Event| {
            let name = match e {
                Event::Step(_) => "step",
                Event::Waiting(Wait::Server) => "waiting",
                Event::Retry => "retry",
                _ => return,
            };
            events.lock().unwrap().push(name);
        }
    }

    #[tokio::test]
    async fn repeats_the_step_when_the_server_fails() {
        let root = crate::tools::temp_project("retry");
        let done = text_call("done", json!({ "summary": "ok" }));
        let (url, seen) = mock(vec![json!(503), done]).await;
        let mut session = session(&root, url, ToolMode::Text, Limits::default()).await;
        let events = Mutex::new(Vec::new());
        assert_eq!(session.run("Go.", &waits(&events)).await.unwrap(), "ok");
        assert_eq!(*events.lock().unwrap(), ["step", "waiting", "retry"]);
        assert_eq!((session.stats.steps, session.stats.prompt_tokens), (1, 10));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], requests[1], "the conversation is the same");
    }

    #[tokio::test]
    async fn waits_until_the_server_is_back() {
        let root = crate::tools::temp_project("back");
        // The server goes away after the model list.
        let (url, _) = mock(Vec::new()).await;
        let mut session = session(&root, url.clone(), ToolMode::Text, Limits::default()).await;
        let address = url.trim_start_matches("http://").trim_end_matches("/v1");
        let address = address.to_string();
        let back = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let listener = TcpListener::bind(address).await.unwrap();
            // Windows tries a closed port for seconds and may get here, so the
            // server breaks off the first request as if it were still starting.
            let (mut sock, _) = listener.accept().await.unwrap();
            fake::read(&mut sock).await;
            drop(sock);
            let done = text_call("done", json!({ "summary": "back" }));
            serve(listener, vec![Some(done)])
        });
        let events = Mutex::new(Vec::new());
        let emit = waits(&events);
        let run = session.run("Go.", &emit);
        let result = tokio::time::timeout(Duration::from_secs(60), run).await;
        assert_eq!(result.unwrap().unwrap(), "back");
        assert!(events.lock().unwrap().contains(&"waiting"));
        assert_eq!(back.await.unwrap().lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_rejected_request_fails_at_once() {
        let root = crate::tools::temp_project("rejected");
        let (url, _) = mock(vec![json!(400)]).await;
        let mut session = session(&root, url, ToolMode::Text, Limits::default()).await;
        let events = Mutex::new(Vec::new());
        let error = session.run("Go.", &waits(&events)).await.unwrap_err();
        assert!(
            error.to_string().starts_with("Modellserver meldet 400"),
            "{error}"
        );
        assert_eq!(*events.lock().unwrap(), ["step"]);
    }

    #[tokio::test]
    async fn gives_up_on_a_server_that_keeps_failing() {
        let root = crate::tools::temp_project("failing");
        let (url, seen) = mock(vec![json!(503); 5]).await;
        let mut session = session(&root, url, ToolMode::Text, Limits::default()).await;
        let error = session.run("Go.", &|_| {}).await.unwrap_err();
        assert!(
            error.to_string().starts_with("Modellserver meldet 503"),
            "{error}"
        );
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn waits_longer_each_time_but_not_forever() {
        let gone = Fault::Gone(String::new());
        let mut patience = Patience::default();
        let pauses: Vec<Duration> = (0..7).map(|_| patience.pause(&gone).unwrap()).collect();
        assert_eq!(pauses, [1, 2, 4, 8, 16, 30, 30].map(|n| PAUSE * n));
        if let Some(then) = Instant::now().checked_sub(ABSENCE) {
            patience.away = Some(then);
            assert!(patience.pause(&gone).is_none());
        }
        let failed = Fault::Failed(String::new());
        let mut patience = Patience::default();
        assert!((1..FAILURES).all(|_| patience.pause(&failed).is_some()));
        assert!(patience.pause(&failed).is_none());
        let rejected = Fault::Rejected(String::new());
        assert!(Patience::default().pause(&rejected).is_none());
    }

    #[test]
    fn trims_old_tool_output_first() {
        let long = "x".repeat(1000);
        let mut messages = vec![
            json!({ "role": "system", "content": long }),
            json!({ "role": "user", "content": long }),
            json!({ "role": "tool", "content": long }),
            json!({ "role": "user", "content": format!("<tool_response>{long}") }),
            json!({ "role": "assistant", "content": long }),
            json!({ "role": "tool", "content": long }),
            json!({ "role": "assistant", "content": long }),
            json!({ "role": "tool", "content": long }),
        ];
        trim_context(&mut messages, 6500);
        assert_eq!(messages[2]["content"], ELIDED);
        assert_eq!(messages[3]["content"], ELIDED);
        assert_eq!(messages[0]["content"], long);
        assert_eq!(messages[5]["content"], long);
    }
}
