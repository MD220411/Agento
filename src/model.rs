use crate::config::{Endpoint, Result, ToolMode};
use crate::worker::{Emit, Event};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// Assumed when neither the config nor the server names a context window.
const FALLBACK_CONTEXT: usize = 16384;

/// Client for one OpenAI-compatible endpoint. The semaphore mirrors the
/// server's parallel slots: a slot is held per request, not per agent.
pub struct Model {
    http: reqwest::Client,
    ep: Endpoint,
    slots: Semaphore,
    /// Names of all models the server offers.
    served: Vec<String>,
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
}

impl Model {
    pub async fn connect(mut ep: Endpoint) -> Result<Self> {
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
        let slots = Semaphore::new(ep.slots.max(1));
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

    /// `tools` is the OpenAI tool list; it is sent only in native mode.
    /// The reply is streamed, so progress can be shown while it is written.
    pub async fn chat(&self, messages: &[Value], tools: &Value, emit: Emit<'_>) -> Result<Reply> {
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
        let _slot = self.slots.acquire().await?;
        let mut resp = req
            .send()
            .await
            .map_err(|_| format!("Kein Modellserver unter {} erreichbar", self.ep.url))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await?;
            let hint = if self.ep.tools == ToolMode::Native && text.contains("tools") {
                "\nDer Server unterstützt vielleicht keine Tool-Aufrufe; versuche den Modus `text`."
            } else {
                ""
            };
            return Err(format!("Modellserver meldet {status}: {text}{hint}").into());
        }

        let mut draft = Draft::default();
        let mut buffer = Vec::new();
        let mut plain = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Verbindung zum Modellserver abgebrochen: {e}"))?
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
        Ok(draft.finish(self.ep.tools, emit))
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
    /// The server stopped the reply at its token limit.
    cut: bool,
    prompt_tokens: u64,
    completion_tokens: u64,
}

impl Draft {
    /// Adds a stream chunk, or a complete reply from a server without streaming.
    fn add(&mut self, v: &Value, emit: Emit<'_>) -> Result<()> {
        if !v["error"].is_null() {
            return Err(format!("Modellserver meldet: {}", v["error"]).into());
        }
        self.started.get_or_insert_with(Instant::now);
        if let Some(n) = v["usage"]["prompt_tokens"].as_u64() {
            self.prompt_tokens = n;
            self.completion_tokens = v["usage"]["completion_tokens"].as_u64().unwrap_or(0);
        }
        let choice = &v["choices"][0];
        self.cut |= choice["finish_reason"] == "length";
        let delta = if choice["delta"].is_null() {
            &choice["message"]
        } else {
            &choice["delta"]
        };
        let filled = |key: &str| delta[key].as_str().filter(|t| !t.is_empty());
        if let Some(text) = filled("reasoning_content") {
            emit(Event::Thought(text.into()));
        }
        if let Some(text) = filled("content") {
            self.content.push_str(text);
            emit(Event::Text(text.into()));
        }
        let parts = delta["tool_calls"].as_array().into_iter().flatten();
        for (i, part) in parts.enumerate() {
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

    fn finish(self, mode: ToolMode, emit: Emit<'_>) -> Reply {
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
            message["tool_calls"] = Value::Array(self.calls);
        }
        Reply {
            message,
            calls,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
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
        let mut draft = Draft::default();
        let call = |part: Value| json!({ "choices": [{ "delta": { "tool_calls": [part] } }] });
        for chunk in [
            json!({ "choices": [{ "delta": { "reasoning_content": "hm " } }] }),
            json!({ "choices": [{ "delta": { "content": "Los" } }] }),
            call(json!({ "index": 0, "id": "a", "function": { "name": "read", "arguments": "" } })),
            call(json!({ "index": 0, "function": { "arguments": "{\"path\":" } })),
            call(json!({ "index": 0, "function": { "arguments": "\"x\"}" } })),
            call(
                json!({ "index": 1, "id": "b", "function": { "name": "done", "arguments": "{}" } }),
            ),
            json!({ "choices": [], "usage": { "prompt_tokens": 7, "completion_tokens": 3 } }),
        ] {
            draft.add(&chunk, &emit).unwrap();
        }
        let reply = draft.finish(ToolMode::Native, &emit);
        assert_eq!(*seen.lock().unwrap(), "hm Los");
        assert_eq!(reply.message["content"], "Los");
        assert_eq!(reply.calls.len(), 2);
        assert_eq!((&*reply.calls[0].id, &*reply.calls[0].name), ("a", "read"));
        assert_eq!(args(&reply.calls[0])["path"], "x");
        assert_eq!((reply.prompt_tokens, reply.completion_tokens), (7, 3));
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
