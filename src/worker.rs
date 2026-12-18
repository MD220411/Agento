use crate::config::{Limits, Result, ToolMode};
use crate::model::{self, Args, Call, Model};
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
- When the task is complete, call `done` with a short summary of what you changed \
and how you verified it. If you cannot complete it, call `done` and say why.
- If you are only asked a question, answer it without changing files.
- Write to the user in the language of the task.";

const ELIDED: &str = "[old tool output removed to save context]";
const NUDGE: &str =
    "No tool call found. Call a tool to continue, or call `done` if the task is complete.";

/// What an agent reports while it works. The interface only displays these.
pub enum Event {
    /// A new model turn begins.
    Step(usize),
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
        }
    }

    /// Keeps the conversation in a file.
    pub fn keep(&mut self, file: PathBuf) {
        self.file = Some(file);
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

        for step in 1..=self.limits.steps {
            self.stats.steps = step;
            emit(Event::Step(step));
            trim_context(&mut self.messages, budget);

            let started = Instant::now();
            let reply = self.model.chat(&self.messages, &defs, emit).await?;
            self.stats.model += started.elapsed();
            self.stats.prompt_tokens += reply.prompt_tokens;
            self.stats.completion_tokens += reply.completion_tokens;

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
            let results = self.execute(&reply.calls, emit).await;
            // Waiting for a place is no time spent in tools.
            let waited = self.stats.queue - queued;
            self.stats.tools += started.elapsed().saturating_sub(waited);
            self.add_results(&reply.calls, &results);
            self.save();

            let done = reply.calls.iter().find(|c| is_done(c));
            if let Some(Ok(args)) = done.map(|c| &c.args) {
                return Ok(args["summary"].as_str().unwrap_or("").to_string());
            }
        }
        Err(format!("Schrittlimit von {} erreicht", self.limits.steps).into())
    }

    fn add_task(&mut self, task: &str, defs: &Value) {
        // The system prompt stays byte-identical across tasks so the server
        // can reuse its prefix cache.
        let mut system = SYSTEM.to_string();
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
            let waiting = || emit(Event::Waiting(Wait::Command));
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
mod tests {
    use super::*;
    use crate::config::Endpoint;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A model server that answers with the scripted assistant messages in
    /// order and records the request bodies it received.
    async fn mock(replies: Vec<Value>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            // The first request asks for the model list.
            let replies = std::iter::once(None).chain(replies.into_iter().map(Some));
            for reply in replies {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let body = loop {
                    let mut chunk = [0u8; 8192];
                    let n = sock.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "client closed the connection early");
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(head) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let length: usize = String::from_utf8_lossy(&buf[..head])
                        .lines()
                        .find_map(|l| {
                            let (key, value) = l.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if buf.len() >= head + 4 + length {
                        break String::from_utf8_lossy(&buf[head + 4..]).into_owned();
                    }
                };
                let answer = match reply {
                    None => json!({ "data": [{ "id": "test" }] }),
                    Some(reply) => {
                        log.lock().unwrap().push(body);
                        json!({
                            "choices": [{ "message": reply }],
                            "usage": { "prompt_tokens": 10, "completion_tokens": 5 },
                        })
                    }
                }
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                sock.write_all(response.as_bytes()).await.unwrap();
                sock.shutdown().await.unwrap();
            }
        });
        (url, seen)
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
        let model = Arc::new(Model::connect(ep).await.unwrap());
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

    fn text_call(name: &str, args: Value) -> Value {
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
