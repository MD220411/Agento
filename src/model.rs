use crate::config::{Endpoint, Result, ToolMode};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::Semaphore;

/// Assumed when neither the config nor the server names a context window.
const FALLBACK_CONTEXT: usize = 16384;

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
        if ep.model.is_empty() || ep.context == 0 {
            let mut req = http.get(format!("{}/models", ep.url));
            if !ep.api_key.is_empty() {
                req = req.bearer_auth(&ep.api_key);
            }
            let list: Value = req
                .send()
                .await
                .map_err(|e| format!("cannot reach {}: {e}", ep.url))?
                .error_for_status()?
                .json()
                .await?;
            let models = list["data"].as_array().map_or(&[][..], Vec::as_slice);
            let served = models
                .iter()
                .find(|m| ep.model.is_empty() || m["id"] == *ep.model)
                .unwrap_or(&Value::Null);
            if ep.model.is_empty() {
                ep.model = served["id"].as_str().unwrap_or("default").to_string();
            }
            if ep.context == 0 {
                // llama.cpp reports the window per slot, vLLM the model length.
                ep.context = served["meta"]["n_ctx"]
                    .as_u64()
                    .or(served["max_model_len"].as_u64())
                    .map_or(FALLBACK_CONTEXT, |n| n as usize);
            }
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
            let hint = if self.ep.tools == ToolMode::Native && text.contains("tools") {
                "\nThe server may lack tool support; try `--tools text`."
            } else {
                ""
            };
            return Err(format!("model server returned {status}: {text}{hint}").into());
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
type Parsed = std::result::Result<(String, std::result::Result<Value, String>, usize), String>;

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
