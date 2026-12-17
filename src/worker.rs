use crate::config::{Limits, Result, ToolMode};
use crate::model::{self, Call, Model};
use crate::tools::{self, Tools};
use serde_json::{json, Value};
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
and how you verified it. If you cannot complete it, call `done` and say why.";

const ELIDED: &str = "[old tool output removed to save context]";
const NUDGE: &str =
    "No tool call found. Call a tool to continue, or call `done` if the task is complete.";

#[derive(Default)]
pub struct Stats {
    pub steps: usize,
    pub model: Duration,
    pub tools: Duration,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// Runs one agent on one task until it calls `done` or hits a limit.
/// Stats are returned even when the task fails.
pub async fn run(
    model: &Model,
    tools: Arc<Tools>,
    task: &str,
    limits: &Limits,
) -> (Result<String>, Stats) {
    let mut stats = Stats::default();
    let result = work(model, tools, task, limits, &mut stats).await;
    (result, stats)
}

async fn work(
    model: &Model,
    tools: Arc<Tools>,
    task: &str,
    limits: &Limits,
    stats: &mut Stats,
) -> Result<String> {
    let defs = tools::definitions();
    // The system prompt stays byte-identical across tasks so the server can
    // reuse its prefix cache.
    let mut system = SYSTEM.to_string();
    if model.mode() == ToolMode::Text {
        system.push_str(&model::text_mode_prompt(&defs));
    }
    let mut messages = vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": task }),
    ];
    // Roughly three quarters of the window, at about four characters a token.
    let budget = model.context() * 3;
    let mut idle = 0;

    for step in 1..=limits.steps {
        stats.steps = step;
        trim_context(&mut messages, budget);

        let started = Instant::now();
        let reply = model.chat(&messages, &defs).await?;
        stats.model += started.elapsed();
        stats.prompt_tokens += reply.prompt_tokens;
        stats.completion_tokens += reply.completion_tokens;
        messages.push(reply.message);

        if reply.calls.is_empty() {
            idle += 1;
            if idle == 3 {
                return Err("the model stopped calling tools".into());
            }
            messages.push(json!({ "role": "user", "content": NUDGE }));
            continue;
        }
        idle = 0;

        for call in &reply.calls {
            eprintln!("[{step}] {} {}", call.name, brief(call));
        }
        // `done` ends the task only when its arguments are usable.
        let summary = reply.calls.iter().find_map(|c| match (&*c.name, &c.args) {
            ("done", Ok(args)) => Some(args["summary"].as_str().unwrap_or("").to_string()),
            _ => None,
        });
        // A malformed `done` stays in, so every call gets its result.
        let work: Vec<&Call> = reply
            .calls
            .iter()
            .filter(|c| c.name != "done" || c.args.is_err())
            .collect();

        let started = Instant::now();
        let results = execute(&tools, &work).await;
        let elapsed = started.elapsed();
        stats.tools += elapsed;
        if elapsed.as_secs() >= 1 {
            eprintln!("[{step}] tools took {:.1}s", elapsed.as_secs_f32());
        }

        if let Some(summary) = summary {
            return Ok(summary);
        }
        match model.mode() {
            ToolMode::Native => {
                for (call, result) in reply.calls.iter().zip(results) {
                    messages.push(json!({
                        "role": "tool", "tool_call_id": call.id, "content": result,
                    }));
                }
            }
            ToolMode::Text => {
                let content: String = results
                    .iter()
                    .map(|r| format!("<tool_response>\n{r}\n</tool_response>\n"))
                    .collect();
                messages.push(json!({ "role": "user", "content": content }));
            }
        }
    }
    Err(format!("step limit of {} reached", limits.steps).into())
}

/// Read-only calls from one reply run concurrently; anything that writes
/// runs in the order the model gave.
async fn execute(tools: &Arc<Tools>, calls: &[&Call]) -> Vec<String> {
    let read_only = |c: &&Call| matches!(&*c.name, "read" | "search");
    let mut results = Vec::with_capacity(calls.len());
    if calls.len() > 1 && calls.iter().all(read_only) {
        let tasks: Vec<_> = calls
            .iter()
            .map(|c| {
                let (tools, name, args) = (tools.clone(), c.name.clone(), c.args.clone());
                tokio::spawn(async move { tools.run(&name, &args).await })
            })
            .collect();
        for task in tasks {
            results.push(task.await.unwrap_or_else(|e| format!("error: {e}")));
        }
    } else {
        for call in calls {
            results.push(tools.run(&call.name, &call.args).await);
        }
    }
    results
}

/// One-line description of a call for the progress log.
fn brief(call: &Call) -> String {
    let Ok(args) = &call.args else {
        return "(invalid arguments)".into();
    };
    ["path", "pattern", "command", "summary"]
        .iter()
        .find_map(|k| args[*k].as_str())
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(100)
        .collect()
}

/// Replaces the oldest tool outputs with a placeholder once the conversation
/// outgrows the budget. The task and the latest messages are never touched.
fn trim_context(messages: &mut [Value], budget: usize) {
    let size = |m: &Value| {
        m["content"].as_str().map_or(0, str::len)
            + m.get("tool_calls").map_or(0, |t| t.to_string().len())
    };
    let mut total: usize = messages.iter().map(size).sum();
    let recent = messages.len().saturating_sub(4);
    for m in messages[..recent].iter_mut().skip(2) {
        if total <= budget {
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
                log.lock().unwrap().push(body);
                let answer = json!({
                    "choices": [{ "message": reply }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5 },
                })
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
        let root = tools::temp_project(name);
        std::fs::write(root.join("hello.txt"), "hello world\n").unwrap();
        let (url, seen) = mock(replies).await;
        let mut ep = Endpoint::new(url);
        ep.model = "test".into();
        ep.context = 16384;
        ep.tools = mode;
        let model = Model::connect(ep).await.unwrap();
        let limits = Limits::default();
        let tools = Arc::new(Tools::new(root.clone(), &limits));
        let (result, stats) = run(&model, tools, "Replace world.", &limits).await;
        let requests = seen.lock().unwrap().clone();
        AgentRun {
            root,
            result,
            stats,
            requests,
        }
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
        let root = tools::temp_project("limit");
        let (url, _) = mock(vec![text_call("search", json!({ "pattern": "x" })); 2]).await;
        let mut ep = Endpoint::new(url);
        ep.model = "test".into();
        ep.context = 16384;
        ep.tools = ToolMode::Text;
        let model = Model::connect(ep).await.unwrap();
        let limits = Limits {
            steps: 2,
            ..Limits::default()
        };
        let tools = Arc::new(Tools::new(root, &limits));
        let (result, stats) = run(&model, tools, "Loop.", &limits).await;
        assert_eq!(result.unwrap_err().to_string(), "step limit of 2 reached");
        assert_eq!(stats.steps, 2);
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
