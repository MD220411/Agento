use crate::config::{Endpoint, Result, ToolMode};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::Semaphore;

/// Client for one OpenAI-compatible endpoint. The semaphore mirrors the
/// server's parallel slots: a slot is held per request, not per agent.
pub struct Model {
    http: reqwest::Client,
    ep: Endpoint,
    slots: Semaphore,
}

pub struct Call {
    pub id: String,
    pub name: String,
    /// Err holds the reason the call could not be parsed.
    pub args: std::result::Result<Value, String>,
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
            .timeout(Duration::from_secs(900))
            .build()?;
        ep.url = ep.url.trim_end_matches('/').to_string();
        if ep.model.is_empty() {
            let mut req = http.get(format!("{}/models", ep.url));
            if !ep.api_key.is_empty() {
                req = req.bearer_auth(&ep.api_key);
            }
            let list: Value = req
                .send()
                .await
                .map_err(|e| format!("cannot reach {}: {e}", ep.url))?
                .json()
                .await?;
            ep.model = list["data"][0]["id"]
                .as_str()
                .unwrap_or("default")
                .to_string();
        }
        let slots = Semaphore::new(ep.slots.max(1));
        Ok(Model { http, ep, slots })
    }

    pub fn name(&self) -> &str {
        &self.ep.model
    }

    pub fn mode(&self) -> ToolMode {
        self.ep.tools
    }

    pub fn context(&self) -> usize {
        self.ep.context
    }

    /// `tools` is the OpenAI tool list; it is sent only in native mode.
    pub async fn chat(&self, messages: &[Value], tools: &Value) -> Result<Reply> {
        let mut body = json!({ "model": self.ep.model, "messages": messages });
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
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(format!("model server returned {status}: {text}").into());
        }
        let v: Value = serde_json::from_str(&text)?;
        let msg = &v["choices"][0]["message"];
        let content = msg["content"].as_str().unwrap_or("").to_string();

        let mut message = json!({ "role": "assistant", "content": content });
        let calls = match self.ep.tools {
            ToolMode::Text => parse_text_calls(&content),
            ToolMode::Native => {
                let raw = msg["tool_calls"].as_array().cloned().unwrap_or_default();
                if !raw.is_empty() {
                    message["tool_calls"] = Value::Array(raw.clone());
                }
                raw.iter()
                    .enumerate()
                    .map(|(i, c)| native_call(i, c))
                    .collect()
            }
        };
        Ok(Reply {
            message,
            calls,
            prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
            completion_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
        })
    }
}

fn native_call(i: usize, c: &Value) -> Call {
    let f = &c["function"];
    Call {
        id: c["id"]
            .as_str()
            .map_or_else(|| format!("call_{i}"), String::from),
        name: f["name"].as_str().unwrap_or("").to_string(),
        args: object_or_json_string(&f["arguments"]),
    }
}

/// Servers and models disagree on whether arguments are an object or a
/// JSON-encoded string; accept both.
fn object_or_json_string(v: &Value) -> std::result::Result<Value, String> {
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

/// Instructions appended to the system prompt in text mode. The format is
/// the one Qwen models are trained on.
pub fn text_mode_prompt(tools: &Value) -> String {
    format!(
        "\n\n# Tools\n\nYou act by calling tools. To call a tool, output exactly:\n\
         <tool_call>\n{{\"name\": \"<tool name>\", \"arguments\": {{...}}}}\n</tool_call>\n\
         You may output several tool calls in one reply. After your tool calls, stop and \
         wait for the results.\n\nAvailable tools:\n{}",
        serde_json::to_string_pretty(tools).unwrap_or_default()
    )
}

/// Extracts `<tool_call>{json}</tool_call>` blocks, ignoring anything inside
/// `<think>` blocks. A missing closing tag is tolerated.
pub fn parse_text_calls(content: &str) -> Vec<Call> {
    let content = strip_think(content);
    let mut calls = Vec::new();
    let mut rest = content.as_str();
    while let Some(start) = rest.find("<tool_call>") {
        let after = &rest[start + "<tool_call>".len()..];
        let (body, next) = match after.find("</tool_call>") {
            Some(end) => (&after[..end], &after[end + "</tool_call>".len()..]),
            None => (after, ""),
        };
        let id = format!("call_{}", calls.len());
        calls.push(match serde_json::from_str::<Value>(body.trim()) {
            Ok(v) => {
                let args = ["arguments", "args", "parameters"]
                    .iter()
                    .map(|k| &v[*k])
                    .find(|a| !a.is_null());
                Call {
                    id,
                    name: v["name"].as_str().unwrap_or("").to_string(),
                    args: args.map_or_else(|| Ok(json!({})), object_or_json_string),
                }
            }
            Err(e) => Call {
                id,
                name: String::new(),
                args: Err(format!("tool call is not valid JSON: {e}")),
            },
        });
        rest = next;
    }
    calls
}

fn strip_think(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        rest = match rest[start..].find("</think>") {
            Some(end) => &rest[start + end + "</think>".len()..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_calls() {
        let calls = parse_text_calls(
            "<think>maybe <tool_call>{\"name\":\"x\"}</tool_call></think>I will read.\n\
             <tool_call>\n{\"name\": \"read\", \"arguments\": {\"path\": \"a.rs\"}}\n</tool_call>\n\
             <tool_call>{\"name\": \"done\", \"args\": \"{\\\"summary\\\": \\\"ok\\\"}\"}",
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].args.as_ref().unwrap()["path"], "a.rs");
        assert_eq!(calls[1].name, "done");
        assert_eq!(calls[1].args.as_ref().unwrap()["summary"], "ok");
    }

    #[test]
    fn reports_broken_json() {
        let calls = parse_text_calls("<tool_call>{\"name\": \"read\", </tool_call>");
        assert_eq!(calls.len(), 1);
        assert!(calls[0].args.is_err());
    }
}
