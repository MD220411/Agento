use crate::config::{Endpoint, Result, ToolMode};
use crate::server;
use crate::worker::{Emit, Event, Wait};
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, SemaphorePermit};

/// Assumed when neither the config nor the server names a context window.
const FALLBACK_CONTEXT: usize = 16384;

/// Client for one OpenAI-compatible endpoint.
pub struct Model {
    http: reqwest::Client,
    ep: Endpoint,
    slots: Arc<Slots>,
    /// Names of all models the server offers.
    served: Vec<String>,
}

/// The parallel slots of an endpoint: a slot is held per request, not per
/// agent. The limit outlives a connection, so that the requests of an old
/// one still count after a reconnect.
pub struct Slots {
    gate: Semaphore,
    count: Mutex<Count>,
}

#[derive(Default)]
struct Count {
    total: usize,
    used: usize,
    /// Slots to drop as they come back, because the limit was lowered.
    surplus: usize,
    /// Slot time up to `since`.
    busy: Duration,
    since: Option<Instant>,
}

impl Count {
    /// Adds the slot time since the last change.
    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(since) = self.since {
            self.busy += (now - since) * self.used as u32;
        }
        self.since = Some(now);
    }
}

impl Default for Slots {
    fn default() -> Self {
        Slots {
            gate: Semaphore::new(0),
            count: Mutex::default(),
        }
    }
}

impl Slots {
    /// Sets the limit. Above a lower one, slots end as they come back.
    pub fn resize(&self, total: usize) {
        let mut count = self.count.lock().unwrap();
        if total >= count.total {
            let more = total - count.total;
            let kept = more.min(count.surplus);
            count.surplus -= kept;
            self.gate.add_permits(more - kept);
        } else {
            let fewer = count.total - total;
            count.surplus += fewer - self.gate.forget_permits(fewer);
        }
        count.total = total;
    }

    /// A slot, if one is free right now.
    pub fn try_take(&self) -> Option<Slot<'_>> {
        self.gate.try_acquire().ok().map(|permit| self.hold(permit))
    }

    pub async fn take(&self) -> Slot<'_> {
        // Nothing ever closes the gate.
        let permit = self.gate.acquire().await.expect("slots stay open");
        self.hold(permit)
    }

    fn hold<'a>(&'a self, permit: SemaphorePermit<'a>) -> Slot<'a> {
        let mut count = self.count.lock().unwrap();
        count.tick();
        count.used += 1;
        Slot {
            slots: self,
            permit: Some(permit),
        }
    }

    /// Slots in use and the limit.
    pub fn in_use(&self) -> (usize, usize) {
        let count = self.count.lock().unwrap();
        (count.used, count.total)
    }

    /// How long slots were held so far, added up.
    pub fn busy(&self) -> Duration {
        let mut count = self.count.lock().unwrap();
        count.tick();
        count.busy
    }
}

/// A slot in use. Dropping it gives it back, also when a request is cancelled.
pub struct Slot<'a> {
    slots: &'a Slots,
    permit: Option<SemaphorePermit<'a>>,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut count = self.slots.count.lock().unwrap();
        count.tick();
        count.used -= 1;
        // Under the lock, so that a resize sees either the slot or its permit.
        let Some(permit) = self.permit.take() else {
            return;
        };
        if count.surplus > 0 {
            count.surplus -= 1;
            permit.forget();
        } else {
            drop(permit);
        }
    }
}

/// Why a request failed, and whether trying again can help.
#[derive(Debug)]
pub enum Fault {
    /// Nothing answers, or the connection broke off.
    Gone(String),
    /// The server failed (5xx). Some reject too long a context so, which no
    /// repetition cures.
    Failed(String),
    /// Anything else, such as a 4xx or a reply nobody understands.
    Rejected(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (Fault::Gone(text) | Fault::Failed(text) | Fault::Rejected(text)) = self;
        f.write_str(text)
    }
}

impl std::error::Error for Fault {}

/// Such errors come from the reply itself, which a repetition would not change.
impl From<Box<dyn std::error::Error + Send + Sync>> for Fault {
    fn from(e: Box<dyn std::error::Error + Send + Sync>) -> Self {
        Fault::Rejected(e.to_string())
    }
}

/// Arguments of a tool call; Err holds the reason they could not be parsed.
pub type Args = std::result::Result<Value, String>;

pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Args,
}

pub struct Reply {
    /// Assistant message to append to the conversation.
    pub message: Value,
    pub calls: Vec<Call>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Time spent waiting for a slot.
    pub waited: Duration,
    /// From sending the request to the first token, without the wait.
    pub first_token: Option<Duration>,
    /// Prompt tokens the server took from its cache.
    pub cached_tokens: Option<u64>,
}

impl Model {
    /// The slots are those of the endpoint; their limit becomes `ep.slots`.
    pub async fn connect(mut ep: Endpoint, slots: Arc<Slots>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .read_timeout(Duration::from_secs(900))
            .build()?;
        ep.url = ep.url.trim_end_matches('/').to_string();
        let mut req = http.get(format!("{}/models", ep.url));
        if !ep.api_key.is_empty() {
            req = req.bearer_auth(&ep.api_key);
        }
        let list: Value = req
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| format!("Kein Modellserver unter {} erreichbar", ep.url))?
            .error_for_status()
            .map_err(|e| format!("Kein Modellserver unter {}: {e}", ep.url))?
            .json()
            .await?;
        let models = list["data"].as_array().map_or(&[][..], Vec::as_slice);
        let model = models
            .iter()
            .find(|m| ep.model.is_empty() || m["id"] == *ep.model)
            .unwrap_or(&Value::Null);
        if ep.model.is_empty() {
            ep.model = model["id"].as_str().unwrap_or("default").to_string();
        }
        if ep.context == 0 {
            // llama.cpp reports the window per slot, vLLM the model length.
            ep.context = model["meta"]["n_ctx"]
                .as_u64()
                .or(model["max_model_len"].as_u64())
                .map_or(FALLBACK_CONTEXT, |n| n as usize);
        }
        let served = models
            .iter()
            .filter_map(|m| m["id"].as_str().map(String::from))
            .collect();
        slots.resize(ep.slots.max(1));
        Ok(Model {
            http,
            ep,
            slots,
            served,
        })
    }

    pub fn url(&self) -> &str {
        &self.ep.url
    }

    pub fn name(&self) -> &str {
        &self.ep.model
    }

    pub fn served(&self) -> &[String] {
        &self.served
    }

    pub fn mode(&self) -> ToolMode {
        self.ep.tools
    }

    pub fn context(&self) -> usize {
        self.ep.context
    }

    /// The context that the slots share, or 0 if each has its own.
    pub fn pool(&self) -> usize {
        self.ep.pool
    }

    pub fn slots(&self) -> &Slots {
        &self.slots
    }

    /// `tools` is the OpenAI tool list; it is sent only in native mode.
    /// The reply is streamed, so progress can be shown while it is written.
    pub async fn chat(
        &self,
        messages: &[Value],
        tools: &Value,
        emit: Emit<'_>,
    ) -> std::result::Result<Reply, Fault> {
        let mut body = json!({
            "model": self.ep.model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        if self.ep.tools == ToolMode::Native {
            body["tools"] = tools.clone();
        }
        let mut req = self
            .http
            .post(format!("{}/chat/completions", self.ep.url))
            .json(&body);
        if !self.ep.api_key.is_empty() {
            req = req.bearer_auth(&self.ep.api_key);
        }
        let asked = Instant::now();
        let _slot = match self.slots.try_take() {
            Some(slot) => slot,
            None => {
                emit(Event::Waiting(Wait::Model));
                let slot = self.slots.take().await;
                emit(Event::Waited);
                slot
            }
        };
        let waited = asked.elapsed();
        let mut draft = Draft {
            sent: Some(Instant::now()),
            ..Draft::default()
        };
        let mut resp = req.send().await.map_err(|_| {
            Fault::Gone(format!(
                "Kein Modellserver unter {} erreichbar",
                self.ep.url
            ))
        })?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(refusal(status, text, self.ep.tools));
        }

        let mut buffer = Vec::new();
        let mut plain = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| Fault::Gone(format!("Verbindung zum Modellserver abgebrochen: {e}")))?
        {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                match line.strip_prefix(b"data:") {
                    Some(data) if data.trim_ascii() == b"[DONE]" => {}
                    Some(data) => draft.add(&parse(data)?, emit)?,
                    None => plain.extend_from_slice(&line),
                }
            }
        }
        // A server that ignores `stream` sends one JSON document instead.
        if draft.started.is_none() {
            plain.append(&mut buffer);
            draft.add(&parse(&plain)?, emit)?;
        }
        let reply = draft.finish(self.ep.tools, emit);
        Ok(Reply { waited, ..reply })
    }
}

/// Sorts an answer other than success by whether waiting can help.
fn refusal(status: StatusCode, text: String, mode: ToolMode) -> Fault {
    if server::is_loading_reply(status.as_u16(), &text) {
        return Fault::Gone("Der Modellserver lädt noch sein Modell".into());
    }
    let hint = if mode == ToolMode::Native && text.contains("tools") {
        "\nDer Server unterstützt vielleicht keine Tool-Aufrufe; versuche den Modus `text`."
    } else {
        ""
    };
    let text = format!("Modellserver meldet {status}: {text}{hint}");
    if status.is_server_error() {
        Fault::Failed(text)
    } else {
        Fault::Rejected(text)
    }
}

fn parse(json: &[u8]) -> Result<Value> {
    serde_json::from_slice(json)
        .map_err(|e| format!("Unverständliche Antwort vom Modellserver: {e}").into())
}

const CUT: &str = "the reply hit the output token limit before this call was complete; \
    make smaller calls, for example write a short file first and extend it with `edit`";

/// A reply while it is being received.
#[derive(Default)]
struct Draft {
    content: String,
    calls: Vec<Value>,
    /// Characters of tool call arguments so far.
    arguments: usize,
    started: Option<Instant>,
    /// When the request went out, and when the first token came back.
    sent: Option<Instant>,
    first: Option<Instant>,
    /// The server stopped the reply at its token limit.
    cut: bool,
    prompt_tokens: u64,
    completion_tokens: u64,
    cached_tokens: Option<u64>,
}

impl Draft {
    /// Adds a stream chunk, or a complete reply from a server without streaming.
    fn add(&mut self, v: &Value, emit: Emit<'_>) -> Result<()> {
        if !v["error"].is_null() {
            return Err(format!("Modellserver meldet: {}", v["error"]).into());
        }
        self.started.get_or_insert_with(Instant::now);
        let usage = &v["usage"];
        if let Some(n) = usage["prompt_tokens"].as_u64() {
            self.prompt_tokens = n;
            self.completion_tokens = usage["completion_tokens"].as_u64().unwrap_or(0);
        }
        // The usual field, or what llama.cpp reports in its timings.
        let cached = usage["prompt_tokens_details"]["cached_tokens"].as_u64();
        if let Some(n) = cached.or(v["timings"]["cache_n"].as_u64()) {
            self.cached_tokens = Some(n);
        }
        let choice = &v["choices"][0];
        self.cut |= choice["finish_reason"] == "length";
        let delta = if choice["delta"].is_null() {
            &choice["message"]
        } else {
            &choice["delta"]
        };
        let filled = |key: &str| delta[key].as_str().filter(|t| !t.is_empty());
        let parts = delta["tool_calls"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        if filled("reasoning_content").or(filled("content")).is_some() || !parts.is_empty() {
            self.first.get_or_insert_with(Instant::now);
        }
        if let Some(text) = filled("reasoning_content") {
            emit(Event::Thought(text.into()));
        }
        if let Some(text) = filled("content") {
            self.content.push_str(text);
            emit(Event::Text(text.into()));
        }
        for (i, part) in parts.iter().enumerate() {
            let i = part["index"].as_u64().map_or(i, |n| n as usize);
            let name = self.add_call(i, part);
            emit(Event::Drafting(name, self.arguments));
        }
        Ok(())
    }

    /// Merges a fragment of tool call number `i`, whose arguments arrive in
    /// pieces, and returns the name of the tool.
    fn add_call(&mut self, i: usize, part: &Value) -> String {
        let i = i.min(self.calls.len());
        if i == self.calls.len() {
            self.calls.push(json!({
                "id": format!("call_{i}"),
                "type": "function",
                "function": { "name": "", "arguments": "" },
            }));
        }
        let call = &mut self.calls[i];
        if let Some(id) = part["id"].as_str().filter(|s| !s.is_empty()) {
            call["id"] = json!(id);
        }
        let function = &part["function"];
        if let Some(name) = function["name"].as_str().filter(|s| !s.is_empty()) {
            call["function"]["name"] = json!(name);
        }
        match &function["arguments"] {
            Value::Null => {}
            Value::String(more) => {
                self.arguments += more.len();
                if let Value::String(all) = &mut call["function"]["arguments"] {
                    all.push_str(more);
                }
            }
            whole => call["function"]["arguments"] = whole.clone(),
        }
        call["function"]["name"].as_str().unwrap_or("").to_string()
    }

    fn finish(mut self, mode: ToolMode, emit: Emit<'_>) -> Reply {
        let seconds = self.started.map_or(0.0, |t| t.elapsed().as_secs_f32());
        emit(Event::Usage {
            context: self.prompt_tokens + self.completion_tokens,
            speed: self.completion_tokens as f32 / seconds.max(0.001),
        });
        let mut message = json!({ "role": "assistant", "content": self.content });
        let mut calls: Vec<Call> = match mode {
            ToolMode::Text => parse_text_calls(&self.content),
            ToolMode::Native => self.calls.iter().map(native_call).collect(),
        };
        // Otherwise the model sees a syntax error and writes the same again.
        for call in calls.iter_mut().filter(|c| self.cut && c.args.is_err()) {
            call.args = Err(CUT.into());
        }
        if !self.calls.is_empty() && mode == ToolMode::Native {
            // Some servers refuse the next request if they cannot parse the
            // arguments; the error reaches the model with the result.
            for (sent, call) in self.calls.iter_mut().zip(&calls) {
                if call.args.is_err() {
                    sent["function"]["arguments"] = "{}".into();
                }
            }
            message["tool_calls"] = Value::Array(self.calls);
        }
        let first_token = self.first.zip(self.sent);
        Reply {
            message,
            calls,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            waited: Duration::ZERO,
            first_token: first_token.map(|(first, sent)| first.duration_since(sent)),
            cached_tokens: self.cached_tokens,
        }
    }
}

fn native_call(c: &Value) -> Call {
    let f = &c["function"];
    Call {
        id: c["id"].as_str().unwrap_or("").to_string(),
        name: f["name"].as_str().unwrap_or("").to_string(),
        args: object_or_json_string(&f["arguments"]),
    }
}

/// Servers and models disagree on whether arguments are an object or a
/// JSON-encoded string; accept both.
fn object_or_json_string(v: &Value) -> Args {
    match v {
        Value::Object(_) => Ok(v.clone()),
        Value::Null => Ok(json!({})),
        Value::String(s) if s.trim().is_empty() => Ok(json!({})),
        Value::String(s) => {
            serde_json::from_str(s).map_err(|e| format!("arguments are not valid JSON: {e}"))
        }
        _ => Err("arguments must be a JSON object".into()),
    }
}

/// Instructions appended to the system prompt in text mode, worded like the
/// chat template of current Qwen models. Values are written verbatim, so code
/// needs no JSON escaping.
pub fn text_mode_prompt(tools: &Value) -> String {
    let list: String = tools
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| format!("{t}\n"))
        .collect();
    format!(
        "\n\n# Tools\n\nYou may call one or more functions to assist with the user query.\n\n\
         You are provided with function signatures within <tools></tools> XML tags:\n\
         <tools>\n{list}</tools>\n\n\
         If you choose to call a function, use exactly this format:\n\
         <tool_call>\n<function={{function-name}}>\n<parameter={{parameter-name}}>\n\
         {{parameter-value}}\n</parameter>\n</function>\n</tool_call>"
    )
}

const OPEN: &str = "<tool_call>";
const CLOSE: &str = "</tool_call>";

/// Extracts the tool calls from a reply. Each `<tool_call>` block may hold
/// `<function=..>` markup or a JSON object; models mix the two.
pub fn parse_text_calls(content: &str) -> Vec<Call> {
    let mut calls = Vec::new();
    let mut rest = after_reasoning(content);
    while let Some(start) = rest.find(OPEN) {
        let body = rest[start + OPEN.len()..].trim_start();
        let parsed = if body.starts_with('{') {
            json_call(body)
        } else {
            markup_call(body)
        };
        let (name, args, used) = parsed.unwrap_or_else(|e| (String::new(), Err(e), 0));
        calls.push(Call {
            id: format!("call_{}", calls.len()),
            name,
            args,
        });
        // Skip leftovers up to the closing tag, unless a new call starts first.
        rest = &body[used..];
        let next = rest.find(OPEN).unwrap_or(rest.len());
        if let Some(end) = rest[..next].find(CLOSE) {
            rest = &rest[end + CLOSE.len()..];
        }
    }
    calls
}

/// Name, arguments and the number of bytes consumed.
type Parsed = std::result::Result<(String, Args, usize), String>;

fn json_call(body: &str) -> Parsed {
    let mut stream = serde_json::Deserializer::from_str(body).into_iter::<Value>();
    let v = match stream.next() {
        Some(Ok(v)) => v,
        Some(Err(e)) => return Err(format!("tool call is not valid JSON: {e}")),
        None => return Err("empty tool call".into()),
    };
    let args = ["arguments", "args", "parameters"]
        .iter()
        .map(|k| &v[*k])
        .find(|a| !a.is_null())
        .map_or_else(|| Ok(json!({})), object_or_json_string);
    let name = v["name"].as_str().unwrap_or("").to_string();
    Ok((name, args, stream.byte_offset()))
}

fn markup_call(body: &str) -> Parsed {
    let malformed = || "malformed tool call; expected <function=name>".to_string();
    let head = body.strip_prefix("<function=").ok_or_else(malformed)?;
    let (name, mut rest) = head.split_once('>').ok_or_else(malformed)?;
    let mut args = serde_json::Map::new();
    while let Some(param) = rest.trim_start().strip_prefix("<parameter=") {
        let (key, value) = param.split_once('>').ok_or_else(malformed)?;
        let end = parameter_end(value)
            .ok_or_else(|| format!("parameter '{key}' has no closing </parameter>"))?;
        let text = value[..end].strip_prefix('\n').unwrap_or(&value[..end]);
        let text = text.strip_suffix('\n').unwrap_or(text);
        args.insert(key.trim().to_string(), json!(text));
        rest = &value[end + "</parameter>".len()..];
    }
    let used = body.len() - rest.len();
    Ok((name.trim().to_string(), Ok(Value::Object(args)), used))
}

/// The value may itself contain `</parameter>`, so only a closing tag that
/// is followed by more call markup counts.
fn parameter_end(value: &str) -> Option<usize> {
    value
        .match_indices("</parameter>")
        .map(|(i, _)| i)
        .find(|i| {
            let next = value[i + "</parameter>".len()..].trim_start();
            next.is_empty()
                || ["<parameter=", "</function>", CLOSE]
                    .iter()
                    .any(|t| next.starts_with(t))
        })
}

/// The part of a reply meant for the reader, without reasoning and markup.
pub fn prose(content: &str) -> &str {
    let text = after_reasoning(content);
    text[..text.find(OPEN).unwrap_or(text.len())].trim()
}

/// Drops a leading `<think>` block, with or without its opening tag.
fn after_reasoning(content: &str) -> &str {
    let opened = content.trim_start().starts_with("<think>");
    match content.find("</think>") {
        Some(end) if opened || !content[..end].contains(OPEN) => &content[end + "</think>".len()..],
        None if opened => "",
        _ => content,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn args(call: &Call) -> &Value {
        call.args.as_ref().unwrap()
    }

    #[test]
    fn merges_streamed_fragments() {
        let seen = std::sync::Mutex::new(String::new());
        let emit = |e: Event| {
            if let Event::Text(t) | Event::Thought(t) = e {
                seen.lock().unwrap().push_str(&t);
            }
        };
        let mut draft = Draft {
            sent: Some(Instant::now()),
            ..Draft::default()
        };
        let call = |part: Value| json!({ "choices": [{ "delta": { "tool_calls": [part] } }] });
        for chunk in [
            json!({ "choices": [{ "delta": { "role": "assistant", "content": null } }] }),
            json!({ "choices": [{ "delta": { "reasoning_content": "hm " } }] }),
            json!({ "choices": [{ "delta": { "content": "Los" } }] }),
            call(json!({ "index": 0, "id": "a", "function": { "name": "read", "arguments": "" } })),
            call(json!({ "index": 0, "function": { "arguments": "{\"path\":" } })),
            call(json!({ "index": 0, "function": { "arguments": "\"x\"}" } })),
            call(
                json!({ "index": 1, "id": "b", "function": { "name": "done", "arguments": "{}" } }),
            ),
            // The last chunk of llama.cpp.
            json!({
                "choices": [],
                "usage": { "prompt_tokens": 7, "completion_tokens": 3 },
                "timings": { "cache_n": 4, "prompt_n": 3 },
            }),
        ] {
            draft.add(&chunk, &emit).unwrap();
        }
        let first = draft.first.unwrap();
        let reply = draft.finish(ToolMode::Native, &emit);
        assert_eq!(*seen.lock().unwrap(), "hm Los");
        assert_eq!(reply.message["content"], "Los");
        assert_eq!(reply.calls.len(), 2);
        assert_eq!((&*reply.calls[0].id, &*reply.calls[0].name), ("a", "read"));
        assert_eq!(args(&reply.calls[0])["path"], "x");
        assert_eq!((reply.prompt_tokens, reply.completion_tokens), (7, 3));
        assert_eq!(reply.cached_tokens, Some(4));
        assert!(reply.first_token.is_some() && first < Instant::now());
    }

    #[test]
    fn tells_failures_worth_waiting_for() {
        let fault = |code, text: &str| {
            let status = StatusCode::from_u16(code).unwrap();
            refusal(status, text.into(), ToolMode::Native)
        };
        // What llama.cpp answers while it loads its model.
        let loading =
            r#"{"error":{"message":"Loading model","type":"unavailable_error","code":503}}"#;
        assert!(matches!(fault(503, loading), Fault::Gone(_)));
        assert!(matches!(fault(503, "busy"), Fault::Failed(_)));
        let rejected = fault(400, "unknown field: tools");
        assert!(matches!(rejected, Fault::Rejected(_)));
        assert!(rejected
            .to_string()
            .starts_with("Modellserver meldet 400 Bad Request"));
        assert!(rejected.to_string().ends_with("versuche den Modus `text`."));
    }

    #[test]
    fn a_lower_limit_takes_effect_as_slots_come_back() {
        let slots = Slots::default();
        slots.resize(2);
        let (a, b) = (slots.try_take().unwrap(), slots.try_take().unwrap());
        slots.resize(1);
        assert_eq!(slots.in_use(), (2, 1));
        drop(a);
        assert!(slots.try_take().is_none());
        drop(b);
        let c = slots.try_take();
        assert!(c.is_some() && slots.try_take().is_none());
        drop(c);
        slots.resize(3);
        let all: Vec<Slot> = (0..3).filter_map(|_| slots.try_take()).collect();
        assert_eq!((all.len(), slots.in_use()), (3, (3, 3)));
        assert!(slots.try_take().is_none());
    }

    /// A model server that takes its time with every chat. It records how
    /// many it works on at once and the most so far.
    async fn slow() -> (String, Arc<Mutex<(usize, usize)>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let load = Arc::new(Mutex::new((0, 0)));
        let seen = load.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let load = load.clone();
                tokio::spawn(async move {
                    let Some((path, _)) = fake::read(&mut sock).await else {
                        return;
                    };
                    if path.ends_with("/models") {
                        let list = json!({ "data": [{ "id": "test" }] });
                        return fake::answer(sock, "200 OK", &list.to_string()).await;
                    }
                    {
                        let mut load = load.lock().unwrap();
                        load.0 += 1;
                        load.1 = load.1.max(load.0);
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    load.lock().unwrap().0 -= 1;
                    let reply = json!({ "choices": [{ "message": { "content": "ok" } }] });
                    fake::answer(sock, "200 OK", &reply.to_string()).await;
                });
            }
        });
        (url, seen)
    }

    async fn connect(url: &str, slots: usize, shared: &Arc<Slots>) -> Model {
        let mut ep = Endpoint::new(url.into());
        ep.slots = slots;
        Model::connect(ep, shared.clone()).await.unwrap()
    }

    #[tokio::test]
    async fn never_sends_more_requests_than_slots() {
        let (url, load) = slow().await;
        let slots = Arc::new(Slots::default());
        let model = connect(&url, 2, &slots).await;
        // Each wait for a slot ends once it has one.
        let waits = Mutex::new((0, 0));
        let emit = |e: Event| match e {
            Event::Waiting(Wait::Model) => waits.lock().unwrap().0 += 1,
            Event::Waited => waits.lock().unwrap().1 += 1,
            _ => {}
        };
        let tools = json!([]);
        let chat = || model.chat(&[], &tools, &emit);
        let (a, b, c, d) = tokio::join!(chat(), chat(), chat(), chat());
        let waited = [a, b, c, d].map(|r| r.unwrap().waited);
        let long = waited.iter().filter(|w| **w >= Duration::from_millis(100));
        assert_eq!(long.count(), 2);
        assert_eq!(load.lock().unwrap().1, 2);
        assert_eq!(*waits.lock().unwrap(), (2, 2));
        assert_eq!(slots.in_use(), (0, 2));
        assert!(slots.busy() >= Duration::from_millis(4 * 200));
    }

    async fn ask(model: &Model) {
        model.chat(&[], &json!([]), &|_| {}).await.unwrap();
    }

    #[tokio::test]
    async fn a_cancelled_request_gives_its_slot_back() {
        let (url, _) = slow().await;
        let slots = Arc::new(Slots::default());
        let model = connect(&url, 1, &slots).await;
        let limit = Duration::from_millis(50);
        assert!(tokio::time::timeout(limit, ask(&model)).await.is_err());
        assert_eq!(slots.in_use(), (0, 1));
        assert!(slots.busy() > Duration::ZERO);
        assert!(slots.try_take().is_some());
    }

    #[tokio::test]
    async fn a_reconnect_keeps_the_limit() {
        let (url, load) = slow().await;
        let slots = Arc::new(Slots::default());
        let old = connect(&url, 2, &slots).await;
        // The new connection comes while the old one holds both slots.
        let again = async {
            let new = connect(&url, 2, &slots).await;
            assert_eq!(slots.in_use(), (2, 2));
            tokio::join!(ask(&new), ask(&new));
        };
        tokio::join!(ask(&old), ask(&old), again);
        assert_eq!(load.lock().unwrap().1, 2);
        assert_eq!(slots.in_use(), (0, 2));
    }
    #[test]
    fn prose_hides_reasoning_and_markup() {
        assert_eq!(prose("<think>a</think> Los. <tool_call>\n<f"), "Los.");
        assert_eq!(prose("<think>a"), "");
    }

    #[test]
    fn parses_markup_calls() {
        let calls = parse_text_calls(
            "<think>maybe <tool_call>x</tool_call></think>I will write.<tool_call>\n\
             <function=write>\n<parameter=path>\na.xml\n</parameter>\n<parameter=content>\n\
             \n  <a></parameter> \"q\" </tool_call>\n\n</parameter>\n</function>\n</tool_call>\
             <tool_call>\n<function=edit>\n<parameter=old>\n</parameter>\n</function>\n</tool_call>",
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "write");
        assert_eq!(args(&calls[0])["path"], "a.xml");
        assert_eq!(
            args(&calls[0])["content"],
            "\n  <a></parameter> \"q\" </tool_call>\n"
        );
        assert_eq!(calls[1].name, "edit");
        assert_eq!(args(&calls[1])["old"], "");
    }

    #[test]
    fn parses_json_calls() {
        // The first call ends in stray markup, as Qwen 4 sometimes produces.
        let calls = parse_text_calls(
            "<tool_call>\n{\"name\": \"read\", \"arguments\": {\"path\": \"a.rs\"}}\n\
             </parameter>\n</function>\n</tool_call>\n\
             <tool_call>{\"name\": \"done\", \"args\": \"{\\\"summary\\\": \\\"ok\\\"}\"}",
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read");
        assert_eq!(args(&calls[0])["path"], "a.rs");
        assert_eq!(calls[1].name, "done");
        assert_eq!(args(&calls[1])["summary"], "ok");
    }

    #[test]
    fn skips_reasoning() {
        let call = "<tool_call>\n<function=read>\n</function>\n</tool_call>";
        assert_eq!(
            parse_text_calls(&format!("thinking</think>{call}")).len(),
            1
        );
        assert_eq!(parse_text_calls(&format!("<think>{call}")).len(), 0);
    }

    #[test]
    fn reports_broken_json() {
        let calls = parse_text_calls("<tool_call>{\"name\": \"read\", </tool_call>");
        assert_eq!(calls.len(), 1);
        assert!(calls[0].args.is_err());
    }
}

/// Pieces of a model server for tests.
#[cfg(test)]
pub mod fake {
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::watch;

    /// How long a chat takes. An answer at once would let chats almost
    /// never overlap, so the load would look right even without a limit.
    const THINK: Duration = Duration::from_millis(100);

    /// Chats a server works on right now, and the most at once so far.
    #[derive(Default, Clone, Copy, Debug)]
    pub struct Load {
        pub now: usize,
        pub most: usize,
    }

    /// A llama.cpp with `slots` slots for several agents at once. It works
    /// on all requests at the same time and answers a chat after `THINK`
    /// with what `reply` gives for its task and step, counted from 1. First
    /// steps also wait
    /// until `gather` of them have come, so that so many agents have begun
    /// before any is done. Returns the address and the load.
    pub async fn agents<F>(slots: usize, gather: usize, reply: F) -> (String, Arc<Mutex<Load>>)
    where
        F: Fn(&str, usize) -> Value + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let load = Arc::new(Mutex::new(Load::default()));
        let server = Arc::new((reply, load.clone(), watch::Sender::new(0)));
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let server = server.clone();
                tokio::spawn(async move {
                    // Asking whether the port is open sends nothing.
                    let Some((path, body)) = read(&mut sock).await else {
                        return;
                    };
                    let (reply, load, first) = &*server;
                    let body = if path.ends_with("/models") {
                        json!({ "data": [{ "id": "test" }] })
                    } else if path.ends_with("/props") {
                        json!({ "total_slots": slots })
                    } else if path.ends_with("/chat/completions") {
                        chat(&body, gather, reply, load, first).await
                    } else {
                        json!({ "status": "ok" })
                    };
                    answer(sock, "200 OK", &body.to_string()).await;
                });
            }
        });
        (url, load)
    }

    async fn chat(
        body: &str,
        gather: usize,
        reply: &(dyn Fn(&str, usize) -> Value + Send + Sync),
        load: &Mutex<Load>,
        first: &watch::Sender<usize>,
    ) -> Value {
        let request: Value = serde_json::from_str(body).unwrap_or_default();
        let messages = request["messages"].as_array().cloned().unwrap_or_default();
        let task = messages.iter().find(|m| m["role"] == "user");
        let task = task.and_then(|m| m["content"].as_str()).unwrap_or("");
        let step = 1 + messages.iter().filter(|m| m["role"] == "assistant").count();
        {
            let mut load = load.lock().unwrap();
            load.now += 1;
            load.most = load.most.max(load.now);
        }
        if step == 1 {
            first.send_modify(|n| *n += 1);
            let _ = first.subscribe().wait_for(|n| *n >= gather).await;
        }
        tokio::time::sleep(THINK).await;
        let message = reply(task, step);
        // Before the answer: only with it can the client send the next.
        load.lock().unwrap().now -= 1;
        json!({
            "choices": [{ "message": message }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5 },
        })
    }

    /// The path and body of the request on a connection, or None if the
    /// client gives up before it has sent all of it.
    pub async fn read(sock: &mut TcpStream) -> Option<(String, String)> {
        let mut buf = Vec::new();
        loop {
            let mut chunk = [0u8; 8192];
            let n = sock.read(&mut chunk).await.ok().filter(|n| *n > 0)?;
            buf.extend_from_slice(&chunk[..n]);
            let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let length: usize = head
                .lines()
                .find_map(|l| {
                    let (key, value) = l.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().unwrap())
                })
                .unwrap_or(0);
            if buf.len() >= end + 4 + length {
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                let body = String::from_utf8_lossy(&buf[end + 4..]).into_owned();
                return Some((path, body));
            }
        }
    }

    /// Answers with a status such as "200 OK" and a JSON body, then closes.
    pub async fn answer(mut sock: TcpStream, status: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        // The client may have given up already.
        let _ = sock.write_all(response.as_bytes()).await;
        let _ = sock.shutdown().await;
    }
}
