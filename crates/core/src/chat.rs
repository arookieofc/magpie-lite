//! OpenAI Chat Completions: decode requests into the IR, encode them out,
//! decode replies and streamed chunks, and encode streamed chunks back out.
//!
//! This shape is spoken by most vendors (DeepSeek, Kimi, GLM, OpenRouter,
//! Ollama, ...) and by agents on the OpenAI side, so it is both an upstream
//! and a client dialect.

use crate::error::{CoreError, Result};
use crate::ir::{
    CompletionRequest, CompletionResponse, Message, Part, PartKind, Role, StopReason, Tool, Usage,
};
use crate::stream::StreamEvent;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

mod silent;
mod tool_pairing;
mod tool_shape;

fn missing(field: &'static str) -> CoreError {
    CoreError::MissingField(field)
}

fn str_field(v: &Value, field: &'static str) -> Result<String> {
    v.get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(missing(field))
}

/// Split a `data:` URL into its media type and base64 payload.
fn split_data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta.strip_suffix(";base64")?;
    Some((media_type.to_owned(), data.to_owned()))
}

/// Decode a chat `content` field (string, block array, or null) into parts.
fn decode_content(content: &Value) -> Vec<Part> {
    match content {
        Value::String(s) => vec![Part::text(s.clone())],
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => b.get("text").and_then(Value::as_str).map(Part::text),
                Some("image_url") => b
                    .pointer("/image_url/url")
                    .and_then(Value::as_str)
                    .map(|u| match split_data_url(u) {
                        Some((media_type, data)) => Part::image(media_type, data),
                        None => Part::image_url(u),
                    }),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn part_to_content_block(p: &Part) -> Value {
    match p.kind() {
        PartKind::Text => json!({"type": "text", "text": p.text}),
        PartKind::Image if !p.data.is_empty() => json!({
            "type": "image_url",
            "image_url": {"url": format!("data:{};base64,{}", p.media_type, p.data)}
        }),
        PartKind::Image => json!({"type": "image_url", "image_url": {"url": p.url}}),
        _ => Value::Null,
    }
}

/// Decode an OpenAI Chat Completions request body.
pub fn decode_request(v: &Value) -> Result<CompletionRequest> {
    let shaped;
    let v = if v.get("tools").is_some() {
        shaped = tool_shape::shape_chat_tools(v.clone());
        &shaped
    } else {
        v
    };
    let model = str_field(v, "model")?;
    let mut system = Vec::new();
    let mut messages = Vec::new();

    let msgs = v
        .get("messages")
        .and_then(Value::as_array)
        .ok_or(missing("messages"))?;
    for m in msgs {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = m.get("content").unwrap_or(&Value::Null);
        match role {
            "system" | "developer" => system.extend(decode_content(content)),
            "user" => messages.push(Message {
                role: Role::User,
                parts: decode_content(content),
            }),
            "assistant" => {
                let mut parts = decode_content(content);
                if let Some(calls) = m.get("tool_calls").and_then(Value::as_array) {
                    for c in calls {
                        let id = c.get("id").and_then(Value::as_str).unwrap_or_default();
                        let name = c
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let args_raw = c
                            .pointer("/function/arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("{}");
                        let args: Value = serde_json::from_str(args_raw)
                            .unwrap_or(Value::String(args_raw.to_owned()));
                        parts.push(Part::tool_call(id, name, args));
                    }
                }
                messages.push(Message {
                    role: Role::Assistant,
                    parts,
                });
            }
            "tool" => {
                let call_id = m
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let is_error = m.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                let (text, images) = crate::tool_output::decode(content);
                let mut result = Part::tool_result(call_id, text, is_error);
                result.images = images;
                messages.push(Message {
                    role: Role::User,
                    parts: vec![result],
                });
            }
            _ => {}
        }
    }

    let tools = v
        .get("tools")
        .and_then(Value::as_array)
        .map(|ts| {
            ts.iter()
                .filter(|t| t.get("type").and_then(Value::as_str) == Some("function"))
                .filter_map(|t| {
                    let f = t.get("function")?;
                    Some(Tool {
                        name: f.get("name").and_then(Value::as_str)?.to_owned(),
                        description: f
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        namespace: None,
                        parameters: f.get("parameters").cloned().unwrap_or_else(|| json!({})),
                        custom: false,
                        strict: f.get("strict").and_then(Value::as_bool).unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(CompletionRequest {
        model,
        system,
        messages,
        tools,
        web_search: crate::search::WebSearchRequest::decode(
            crate::search::SearchProtocol::Chat,
            v,
        )?,
        tool_choice: v.get("tool_choice").filter(|t| !t.is_null()).cloned(),
        parallel_tool_calls: v.get("parallel_tool_calls").and_then(Value::as_bool),
        tool_choice_protocol: Some(crate::ir::ToolChoiceProtocol::Chat),
        // OpenAI's newer field names the same reply limit. It is read
        // beside max_tokens so a Chat upstream that wants the old name
        // still receives it (#2355).
        max_tokens: v
            .get("max_tokens")
            .or_else(|| v.get("max_completion_tokens"))
            .and_then(Value::as_u64),
        temperature: v.get("temperature").and_then(Value::as_f64),
        top_p: v.get("top_p").and_then(Value::as_f64),
        stop: v
            .get("stop")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        stream: v.get("stream").and_then(Value::as_bool).unwrap_or(false),
        effort: crate::effort::decode(crate::ir::ToolChoiceProtocol::Chat, v),
    })
}

/// Encode an IR request as an OpenAI Chat Completions body, asking for
/// `model` upstream (the routing-resolved name, not the agent's spelling).
pub fn encode_request(req: &CompletionRequest, model: &str) -> Result<Value> {
    let prepared = crate::tool_choice::prepare(req, crate::tool_choice::Protocol::Chat)?;
    let req = prepared.as_ref();
    let mut messages = Vec::new();

    let system_text: String = req
        .system
        .iter()
        .filter(|p| p.kind() == PartKind::Text)
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if !system_text.is_empty() {
        messages.push(json!({"role": "system", "content": system_text}));
    }

    for m in &req.messages {
        match m.role {
            Role::User => {
                for p in &m.parts {
                    if p.kind() == PartKind::ToolResult {
                        let images: Vec<Value> = crate::tool_output::images(p)
                            .map(part_to_content_block)
                            .collect();
                        let content = if images.is_empty() {
                            json!(p.text)
                        } else {
                            let mut blocks = vec![json!({"type":"text", "text":p.text})];
                            blocks.extend(images);
                            Value::Array(blocks)
                        };
                        // The private wire normalizer relocates these image blocks
                        // after all answers, never sending a multimodal tool message.
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": p.call_id,
                            "content": content,
                        }));
                    }
                }
                let content: Vec<Value> = m
                    .parts
                    .iter()
                    .map(part_to_content_block)
                    .filter(|v| !v.is_null())
                    .collect();
                if !content.is_empty() {
                    let content =
                        if content.len() == 1 && content[0].get("type") == Some(&json!("text")) {
                            content[0].get("text").cloned().unwrap_or(Value::Null)
                        } else {
                            Value::Array(content)
                        };
                    messages.push(json!({"role": "user", "content": content}));
                }
            }
            Role::Assistant => {
                let text: String = m
                    .parts
                    .iter()
                    .filter(|p| p.kind() == PartKind::Text)
                    .map(|p| p.text.as_str())
                    .collect::<Vec<_>>()
                    .join("");
                let calls: Vec<Value> = m
                    .parts
                    .iter()
                    .filter(|p| p.kind() == PartKind::ToolCall)
                    .map(|p| {
                        json!({
                            "id": p.id,
                            "type": "function",
                            "function": {"name": p.name, "arguments": p.args.to_string()}
                        })
                    })
                    .collect();
                let mut msg = Map::new();
                msg.insert("role".into(), json!("assistant"));
                msg.insert(
                    "content".into(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        json!(text)
                    },
                );
                if !calls.is_empty() {
                    msg.insert("tool_calls".into(), Value::Array(calls));
                }
                messages.push(Value::Object(msg));
            }
        }
    }

    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert(
        "messages".into(),
        Value::Array(tool_pairing::normalize(silent::without_silent_assistants(
            messages,
        ))?),
    );
    if !req.tools.is_empty() {
        out.insert(
            "tools".into(),
            Value::Array(
                req.tools
                    .iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": t.name,
                                "description": t.description,
                                "parameters": t.parameters,
                            }
                        })
                    })
                    .collect(),
            ),
        );
        out.insert(
            "tool_choice".into(),
            req.tool_choice.clone().unwrap_or(json!("auto")),
        );
        if let Some(parallel) = req.parallel_tool_calls {
            out.insert("parallel_tool_calls".into(), json!(parallel));
        }
    }
    if let Some(max) = req.max_tokens {
        out.insert("max_tokens".into(), json!(max));
    }
    if let Some(t) = req.temperature {
        out.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.top_p {
        out.insert("top_p".into(), json!(p));
    }
    if let Some(effort) = req.effort {
        crate::effort::encode(
            crate::ir::ToolChoiceProtocol::Chat,
            &mut Value::Object(out.clone()),
            effort,
            req.max_tokens,
        );
        if let Some(level) = effort.wire_level() {
            out.insert("reasoning_effort".into(), json!(level));
        }
    }
    if !req.stop.is_empty() {
        out.insert("stop".into(), json!(req.stop));
    }
    out.insert("stream".into(), json!(req.stream));
    if req.stream {
        out.insert("stream_options".into(), json!({"include_usage": true}));
    }
    crate::search::encode(req, crate::search::SearchProtocol::Chat, &mut out)?;
    Ok(Value::Object(out))
}

fn decode_usage(v: &Value) -> Usage {
    let (mut read, mut write) = v
        .get("prompt_tokens_details")
        .map(|details| {
            (
                details.get("cached_tokens").and_then(Value::as_u64),
                details.get("cache_write_tokens").and_then(Value::as_u64),
            )
        })
        .unwrap_or_default();
    // A zero in OpenAI's field is a report too, but some relays put a
    // positive count only in DeepSeek's or Moonshot's field beside it.
    for alias in ["prompt_cache_hit_tokens", "cached_tokens"] {
        if read.unwrap_or(0) == 0
            && let Some(n) = v.get(alias).and_then(Value::as_u64)
        {
            read = Some(n);
        }
    }
    // Chat's prompt_tokens counts what was cached, as OpenAI's does. Only
    // when neither OpenAI's names nor an alias reported a positive count do
    // we accept Anthropic's names, whose prompt_tokens counts net input.
    let whole = if read.unwrap_or(0) == 0 && write.unwrap_or(0) == 0 {
        let anthropic_read = v.get("cache_read_input_tokens").and_then(Value::as_u64);
        let anthropic_write = v.get("cache_creation_input_tokens").and_then(Value::as_u64);
        if anthropic_read.is_some() || anthropic_write.is_some() {
            read = anthropic_read;
            write = anthropic_write;
        }
        let prompt = v.get("prompt_tokens").and_then(Value::as_u64);
        prompt.is_none_or(|prompt| prompt >= read.unwrap_or(0).saturating_add(write.unwrap_or(0)))
    } else {
        true
    };
    let input = v
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .map(|prompt| {
            if whole {
                prompt.saturating_sub(read.unwrap_or(0).saturating_add(write.unwrap_or(0)))
            } else {
                prompt
            }
        });
    Usage {
        input,
        output: v.get("completion_tokens").and_then(Value::as_u64),
        cache_read: read,
        cache_write: write,
        reasoning: v
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        cost: crate::ir::decode_reported_cost(v),
    }
}

fn usage_to_json(u: &Usage) -> Value {
    let input = u
        .input
        .unwrap_or(0)
        .saturating_add(u.cache_read.unwrap_or(0))
        .saturating_add(u.cache_write.unwrap_or(0));
    let output = u.output.unwrap_or(0);
    let mut details = Map::new();
    if let Some(read) = u.cache_read {
        details.insert("cached_tokens".into(), json!(read));
    }
    if let Some(write) = u.cache_write {
        details.insert("cache_write_tokens".into(), json!(write));
    }
    let mut usage = Map::new();
    usage.insert("prompt_tokens".into(), json!(input));
    usage.insert("completion_tokens".into(), json!(output));
    usage.insert("total_tokens".into(), json!(input.saturating_add(output)));
    if !details.is_empty() {
        usage.insert("prompt_tokens_details".into(), Value::Object(details));
    }
    if let Some(reasoning) = u.reasoning {
        usage.insert(
            "completion_tokens_details".into(),
            json!({"reasoning_tokens": reasoning}),
        );
    }
    Value::Object(usage)
}

/// Read reported usage even when a refusal omits the ordinary reply fields.
pub fn response_usage(v: &Value) -> Usage {
    v.get("usage").map(decode_usage).unwrap_or_default()
}

/// Re-encode IR usage into Chat's usage object (test and internal helper).
#[doc(hidden)]
pub fn usage_to_chat_json(u: &Usage) -> Value {
    usage_to_json(u)
}

/// Decode an OpenAI Chat Completions reply body.
pub fn decode_response(v: &Value) -> Result<CompletionResponse> {
    let model = str_field(v, "model")?;
    let choice = v
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .ok_or(missing("choices"))?;
    let msg = choice.get("message").ok_or(missing("message"))?;
    let mut parts = decode_content(msg.get("content").unwrap_or(&Value::Null));
    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
        for c in calls {
            let id = c.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = c
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let args_raw = c
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let args: Value =
                serde_json::from_str(args_raw).unwrap_or(Value::String(args_raw.to_owned()));
            parts.push(Part::tool_call(id, name, args));
        }
    }
    let finish = choice.get("finish_reason").and_then(Value::as_str);
    let mut stop = finish.map(StopReason::from_chat).unwrap_or_default();
    if finish == Some("stop") && parts.iter().any(|part| part.kind() == PartKind::ToolCall) {
        stop = StopReason::ToolUse;
    }
    let usage = response_usage(v);
    Ok(CompletionResponse {
        model,
        message: Message {
            role: Role::Assistant,
            parts,
        },
        stop,
        usage,
    })
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn response_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("chatcmpl-magpie{now}")
}

/// Encode an IR reply as an OpenAI Chat Completions body.
pub fn encode_response(resp: &CompletionResponse) -> Value {
    let text: String = resp
        .message
        .parts
        .iter()
        .filter(|p| p.kind() == PartKind::Text)
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join("");
    let calls: Vec<Value> = resp
        .message
        .parts
        .iter()
        .filter(|p| p.kind() == PartKind::ToolCall)
        .map(|p| {
            json!({
                "id": p.id,
                "type": "function",
                "function": {"name": p.name, "arguments": p.args.to_string()}
            })
        })
        .collect();
    let mut msg = Map::new();
    msg.insert("role".into(), json!("assistant"));
    msg.insert(
        "content".into(),
        if text.is_empty() {
            Value::Null
        } else {
            json!(text)
        },
    );
    if !calls.is_empty() {
        msg.insert("tool_calls".into(), Value::Array(calls));
    }
    json!({
        "id": response_id(),
        "object": "chat.completion",
        "created": now_secs(),
        "model": resp.model,
        "choices": [{
            "index": 0,
            "message": Value::Object(msg),
            "finish_reason": resp.stop.to_chat(),
            "logprobs": Value::Null,
        }],
        "usage": usage_to_json(&resp.usage),
    })
}

/// Retain Chat opening metadata once per upstream attempt. A role-only lead
/// is a real beginning, not content; the gateway may safely hold it for retry.
const MAX_TRACKED_TOOL_CALLS: usize = 256;
const MAX_HELD_ARGS_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct ChatStreamDecoder {
    started: bool,
    /// Each choice's open Chat tool calls, keyed by upstream index
    /// (`usize::MAX` for fragments without one), so parallel calls each
    /// keep their own slot and fragments sent without OpenAI's required
    /// index still address the call the vendor means.
    open_calls: HashMap<usize, ChoiceCalls>,
    /// Calls held while the open call's arguments were not yet whole JSON
    /// when they started: fragments that arrive by turns (index 0, 1, 0, 1)
    /// accumulate per upstream index and are emitted whole, in start order,
    /// at finish (the reference's `heldCall`, 865df247).
    held: Vec<HeldCall>,
    held_bytes: usize,
}

/// One choice's open Chat tool-call streams: the next client-facing index
/// plus one slot per upstream index.
#[derive(Debug, Default)]
struct ChoiceCalls {
    next: usize,
    opens: HashMap<usize, OpenCall>,
}

/// One open Chat tool call: a relay may pass Responses' output_index
/// through, so the first call can arrive as 1 (873b4987).
#[derive(Debug, Default)]
struct OpenCall {
    open: bool,
    id: String,
    /// The client-facing index: calls count 0, 1, 2 in the order they start.
    index: usize,
    /// Whether the open call's argument bytes close their JSON: a new call
    /// that starts while they do not is held for the reply's end (865df247).
    args_whole: bool,
    args_depth: i64,
    args_in_string: bool,
    args_escaped: bool,
    args_seen: bool,
}

impl OpenCall {
    fn reset_args(&mut self, empty: bool) {
        self.args_depth = 0;
        self.args_in_string = false;
        self.args_escaped = false;
        self.args_seen = !empty;
        self.args_whole = empty;
    }

    fn feed_args(&mut self, chunk: &str) {
        self.args_seen = true;
        for byte in chunk.bytes() {
            if self.args_escaped {
                self.args_escaped = false;
                continue;
            }
            match byte {
                b'\\' if self.args_in_string => self.args_escaped = true,
                b'"' => self.args_in_string = !self.args_in_string,
                b'{' | b'[' if !self.args_in_string => self.args_depth += 1,
                b'}' | b']' if !self.args_in_string => self.args_depth -= 1,
                _ => {}
            }
        }
        self.args_whole = self.args_seen && self.args_depth <= 0 && !self.args_in_string;
    }
}

/// A tool call held because another call's arguments were still open when
/// it started (the reference's `heldCall`, 865df247).
#[derive(Debug)]
struct HeldCall {
    /// The upstream index the call came by, `usize::MAX` for an unindexed
    /// fragment.
    upstream: usize,
    /// The client-facing index assigned in start order.
    index: usize,
    id: String,
    name: String,
    args: String,
}

/// One streamed tool-call fragment passed to the per-choice reader.
struct ToolFragment<'a> {
    choice: usize,
    c: &'a Value,
    position: usize,
    id: &'a str,
    name: &'a str,
    args: &'a str,
}

/// Whether a fragment's id names a different call than the one open at its
/// index: a relay repeating the id on every fragment continues the call, a
/// genuinely different id starts the next (the reference's `newID`).
fn new_id(id: &str, open_id: &str) -> bool {
    !id.is_empty() && id != open_id
}

impl ChatStreamDecoder {
    /// Decode one chunk, including its first assistant opening when supplied.
    pub fn decode(&mut self, value: &Value) -> Vec<StreamEvent> {
        let mut events = self.decode_chunk(value);
        if !self.started
            && value.get("error").is_none()
            && let Some(delta) = value.pointer("/choices/0/delta").filter(|v| v.is_object())
        {
            let model = value
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if delta.get("role").and_then(Value::as_str) == Some("assistant") || !model.is_empty() {
                self.started = true;
                events.insert(
                    0,
                    StreamEvent::Start {
                        model: model.to_owned(),
                    },
                );
            }
        }
        events
    }

    fn decode_chunk(&mut self, value: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if let Some(u) = value.get("usage")
            && u.is_object()
        {
            out.push(StreamEvent::Usage(decode_usage(u)));
        }
        if let Some(error) = value.get("error") {
            out.push(StreamEvent::Error {
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("chat upstream error")
                    .to_owned(),
                code: error
                    .get("code")
                    .or_else(|| error.get("type"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            });
            return out;
        }
        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        else {
            return out;
        };
        let choice_index = choice.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let delta = choice.get("delta").cloned().unwrap_or(Value::Null);
        if let Some(text) = delta.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            out.push(StreamEvent::TextDelta {
                text: text.to_owned(),
            });
        }
        for field in ["reasoning_content", "reasoning"] {
            if let Some(text) = delta.get(field).and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push(StreamEvent::ThinkingDelta {
                    text: text.to_owned(),
                });
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for (position, c) in calls.iter().enumerate() {
                let id = c.get("id").and_then(Value::as_str).unwrap_or_default();
                let name = c
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let args = c
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !self.tool_call(
                    ToolFragment {
                        choice: choice_index,
                        c,
                        position,
                        id,
                        name,
                        args,
                    },
                    &mut out,
                ) {
                    return out;
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str)
            && !reason.is_empty()
            && reason != "null"
        {
            let open = self
                .open_calls
                .get(&choice_index)
                .is_some_and(|state| state.opens.values().any(|open| open.open));
            let stop = if reason == "stop" && open {
                StopReason::ToolUse
            } else {
                StopReason::from_chat(reason)
            };
            out.extend(self.give_held());
            out.push(StreamEvent::Stop(stop));
        }
        out
    }

    /// Emit the calls held while another's arguments were open, each whole,
    /// in client index order, then close the open call (the reference's
    /// `giveHeld`, 865df247). Called on finish_reason; a stream that ends
    /// without one flushes through `give_held` too.
    pub fn give_held(&mut self) -> Vec<StreamEvent> {
        if self.held.is_empty() {
            return Vec::new();
        }
        self.held_bytes = 0;
        let mut held = std::mem::take(&mut self.held);
        held.sort_by_key(|call| call.index);
        for state in self.open_calls.values_mut() {
            for open in state.opens.values_mut() {
                open.open = false;
                open.id.clear();
                open.args_whole = false;
            }
        }
        let mut out = Vec::new();
        for call in held {
            out.push(StreamEvent::ToolCallStart {
                index: call.index,
                id: call.id,
                name: call.name,
                namespace: None,
            });
            if !call.args.is_empty() {
                out.push(StreamEvent::ToolCallDelta {
                    index: call.index,
                    args: call.args,
                });
            }
            out.push(StreamEvent::ToolCallEnd { index: call.index });
        }
        out
    }

    /// Read one fragment of a tool call. A fragment repeating the open
    /// call's id, or carrying none, continues it; a different upstream
    /// index or a new id starts the next call. Each upstream index keeps
    /// its own open slot, so parallel calls each stream their own
    /// fragments; a call starting while another's arguments are not yet
    /// whole JSON is held by its upstream index and emitted whole at
    /// finish, so interleaved fragments stay with their own call
    /// (865df247).
    /// One streamed tool-call fragment: kept as a struct so the reader
    /// stays under the argument-count lint.
    fn overflow(&mut self, out: &mut Vec<StreamEvent>) -> bool {
        self.held.clear();
        self.held_bytes = 0;
        self.open_calls.clear();
        out.push(StreamEvent::Error {
            message: "tool call buffer exceeded limit".to_owned(),
            code: Some("buffer_overflow".to_owned()),
        });
        false
    }

    fn tool_call(&mut self, fragment: ToolFragment<'_>, out: &mut Vec<StreamEvent>) -> bool {
        let ToolFragment {
            choice,
            c,
            position,
            id,
            name,
            args,
        } = fragment;
        let upstream = c
            .get("index")
            .and_then(Value::as_u64)
            .map(|i| i.min(usize::MAX as u64) as usize);
        // A held call of the same upstream index takes its next fragment:
        // same id or none continues it; a new id falls through and starts a
        // fresh call.
        if let Some(u) = upstream
            && let Some(call) = self
                .held
                .iter_mut()
                .find(|call| call.upstream == u && !new_id(id, &call.id))
        {
            if self.held_bytes.saturating_add(args.len()) > MAX_HELD_ARGS_BYTES {
                return self.overflow(out);
            }
            self.held_bytes += args.len();
            call.args.push_str(args);
            return true;
        }
        // Fragments without an upstream index share one slot; indexed ones
        // address their own, so one choice can stream parallel calls.
        let slot = upstream.unwrap_or(usize::MAX);
        let continues = match upstream {
            Some(_) => self.open_calls.get(&choice).is_some_and(|state| {
                state
                    .opens
                    .get(&slot)
                    .is_some_and(|open| open.open && !new_id(id, &open.id))
            }),
            None => self.open_calls.get(&choice).is_some_and(|state| {
                state
                    .opens
                    .get(&slot)
                    .is_some_and(|open| open.open && position == 0 && !new_id(id, &open.id))
            }),
        };
        if continues {
            let state = self
                .open_calls
                .get_mut(&choice)
                .expect("continuing call has a slot");
            let open = state
                .opens
                .get_mut(&slot)
                .expect("continuing call has a slot");
            if !id.is_empty() {
                open.id = id.to_owned();
            }
            Self::tool_args(open, args, out);
            return true;
        }
        // A new call starting while any open call's arguments are not yet
        // whole JSON waits for the reply's end instead of interleaving
        // partial pieces with the open one.
        let blocked = self.open_calls.get(&choice).is_some_and(|state| {
            state
                .opens
                .values()
                .any(|open| open.open && !open.args_whole)
        }) || !self.held.is_empty();
        if blocked {
            if self.held.len() >= MAX_TRACKED_TOOL_CALLS
                || self.held_bytes.saturating_add(args.len()) > MAX_HELD_ARGS_BYTES
            {
                return self.overflow(out);
            }
            let index = {
                let state = self.open_calls.entry(choice).or_default();
                let index = upstream.unwrap_or(state.next);
                state.next = state.next.max(index.saturating_add(1));
                index
            };
            self.held_bytes += args.len();
            self.held.push(HeldCall {
                upstream: upstream.unwrap_or(usize::MAX),
                index,
                id: id.to_owned(),
                name: name.to_owned(),
                args: args.to_owned(),
            });
            return true;
        }
        // Number unindexed calls 0, 1, 2 in the order they start; a call the
        // upstream explicitly numbers keeps its index, and later unindexed
        // calls count past it.
        if !self
            .open_calls
            .get(&choice)
            .is_some_and(|state| state.opens.contains_key(&slot))
            && (self.open_calls.len() >= MAX_TRACKED_TOOL_CALLS
                || self
                    .open_calls
                    .get(&choice)
                    .is_some_and(|state| state.opens.len() >= MAX_TRACKED_TOOL_CALLS))
        {
            return self.overflow(out);
        }
        let state = self.open_calls.entry(choice).or_default();
        let index = upstream.unwrap_or(state.next);
        state.next = state.next.max(index.saturating_add(1));
        let open = state.opens.entry(slot).or_default();
        open.open = true;
        if !id.is_empty() {
            open.id = id.to_owned();
        }
        open.index = index;
        open.reset_args(args.is_empty());
        if !id.is_empty() || !name.is_empty() {
            out.push(StreamEvent::ToolCallStart {
                index,
                id: id.to_owned(),
                name: name.to_owned(),
                namespace: None,
            });
        }
        Self::tool_args(open, args, out);
        true
    }

    /// A piece of the open call's arguments; marks them whole once the JSON
    /// closes (the reference's `toolArgs`, 865df247).
    fn tool_args(open: &mut OpenCall, args: &str, out: &mut Vec<StreamEvent>) {
        if args.is_empty() {
            return;
        }
        open.feed_args(args);
        out.push(StreamEvent::ToolCallDelta {
            index: open.index,
            args: args.to_owned(),
        });
    }
}

/// Decode one streamed chunk from an OpenAI-compatible upstream into IR
/// events without cross-chunk tool-call state. `[DONE]` is handled by the
/// caller (it is not JSON); production paths use `ChatStreamDecoder` so a
/// vendor omitting `index` still addresses distinct calls correctly.
pub fn decode_chunk(v: &Value) -> Vec<StreamEvent> {
    ChatStreamDecoder::default().decode_chunk(v)
}

fn sse(v: &Value) -> String {
    format!("data: {v}\n\n")
}

fn chunk(id: &str, model: &str, created: u64, delta: Value, finish: Option<&str>) -> Value {
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "logprobs": Value::Null,
            "finish_reason": finish,
        }],
    })
}

/// Encodes IR stream events back out as OpenAI Chat Completions chunks
/// (each `encode` returns one ready-to-write SSE frame, `data: ...\n\n`).
#[derive(Debug)]
pub struct ChatChunkEncoder {
    model: String,
    id: String,
    created: u64,
    include_usage: bool,
    finished: Option<StopReason>,
    usage: crate::ir::Usage,
    usage_emitted: bool,
}

impl ChatChunkEncoder {
    /// An encoder for a client that asked for `model`, reporting usage in a
    /// final chunk when it asked for one (`stream_options.include_usage`).
    pub fn new(model: impl Into<String>, include_usage: bool) -> Self {
        Self {
            model: model.into(),
            id: response_id(),
            created: now_secs(),
            include_usage,
            finished: None,
            usage: crate::ir::Usage::default(),
            usage_emitted: false,
        }
    }

    /// Encode one event; `None` when the dialect has nothing to say for it.
    pub fn encode(&mut self, ev: &StreamEvent) -> Option<String> {
        match ev {
            StreamEvent::Start { model } => {
                if model != &self.model {
                    self.model = model.clone();
                }
                Some(sse(&chunk(
                    &self.id,
                    &self.model,
                    self.created,
                    json!({"role": "assistant", "content": ""}),
                    None,
                )))
            }
            // Chat has no portable server-side search-result event.
            StreamEvent::Signature { .. }
            | StreamEvent::ThinkingStart { .. }
            | StreamEvent::Sealed { .. } => None,
            // Chat prose has no citation carrier; citations stay IR-only here.
            StreamEvent::Citation { .. } => None,
            StreamEvent::SearchStarted => None,
            StreamEvent::Search { .. } | StreamEvent::SearchUpdate { .. } => None,
            // Image output currently has a native mapping only in Gemini.
            StreamEvent::Image { .. } => None,
            StreamEvent::TextDelta { text } => Some(sse(&chunk(
                &self.id,
                &self.model,
                self.created,
                json!({"content": text}),
                None,
            ))),
            StreamEvent::ThinkingDelta { text } => Some(sse(&chunk(
                &self.id,
                &self.model,
                self.created,
                json!({"reasoning_content": text}),
                None,
            ))),
            StreamEvent::ToolCallStart {
                index, id, name, ..
            } => Some(sse(&chunk(
                &self.id,
                &self.model,
                self.created,
                json!({"tool_calls": [{
                    "index": index,
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": ""}
                }]}),
                None,
            ))),
            StreamEvent::ToolCallDelta { index, args } => Some(sse(&chunk(
                &self.id,
                &self.model,
                self.created,
                json!({"tool_calls": [{
                    "index": index,
                    "function": {"arguments": args}
                }]}),
                None,
            ))),
            StreamEvent::ToolCallEnd { .. } => None,
            StreamEvent::Usage(u) => {
                self.usage.merge(u);
                None
            }
            StreamEvent::Stop(reason) => {
                self.finished = Some(*reason);
                Some(sse(&chunk(
                    &self.id,
                    &self.model,
                    self.created,
                    json!({}),
                    Some(reason.to_chat()),
                )))
            }
            StreamEvent::Done => {
                let mut out = String::new();
                if self.include_usage
                    && !self.usage_emitted
                    && (self.usage.input.is_some()
                        || self.usage.output.is_some()
                        || self.usage.cache_read.is_some()
                        || self.usage.cache_write.is_some())
                {
                    self.usage_emitted = true;
                    out.push_str(&sse(&json!({
                        "id": self.id,
                        "object": "chat.completion.chunk",
                        "created": self.created,
                        "model": self.model,
                        "choices": [],
                        "usage": usage_to_json(&self.usage),
                    })));
                }
                if self.finished.is_none() {
                    out.push_str(&sse(&chunk(
                        &self.id,
                        &self.model,
                        self.created,
                        json!({}),
                        Some("stop"),
                    )));
                }
                out.push_str("data: [DONE]\n\n");
                Some(out)
            }
            StreamEvent::Error { message, code } => {
                // A streamed error has no HTTP status to name it by, only
                // the vendor's own words. A conversation that no longer
                // fits is said as OpenAI's own API says it, so a
                // compactor reads it; anything else keeps Lite's generic
                // type and carries the vendor's own kind in `code`, as
                // the reference's streamed error preserves it.
                let overflow = crate::stream_error::overflow_words(message);
                let kind = if overflow {
                    "invalid_request_error"
                } else {
                    "upstream_error"
                };
                let mut error = json!({"message": message, "type": kind});
                let code = if overflow {
                    Some("context_length_exceeded")
                } else {
                    code.as_deref()
                };
                if let Some(code) = code {
                    error["code"] = json!(code);
                }
                Some(sse(&json!({"error": error})))
            }
        }
    }
}

#[cfg(test)]
mod stream_opening_tests {
    use super::*;

    #[test]
    fn chat_opening_is_once_per_decoder_and_preserves_usage_and_content() {
        let opening = json!({"model":"chosen", "choices":[{"delta":{"role":"assistant"}}], "usage":{"prompt_tokens":7}});
        let mut decoder = ChatStreamDecoder::default();
        assert!(
            matches!(&decoder.decode(&opening)[..], [StreamEvent::Start { model }, StreamEvent::Usage(_)] if model == "chosen")
        );
        assert!(matches!(
            &decoder.decode(&opening)[..],
            [StreamEvent::Usage(_)]
        ));
        let content = json!({"model":"chosen", "choices":[{"delta":{"content":"hi"}}]});
        assert!(
            matches!(&decoder.decode(&content)[..], [StreamEvent::TextDelta { text }] if text == "hi")
        );
        assert!(matches!(
            &ChatStreamDecoder::default().decode(&content)[..],
            [StreamEvent::Start { .. }, StreamEvent::TextDelta { .. }]
        ));
    }

    #[test]
    fn chat_errors_usage_only_and_unknown_chunks_do_not_invent_opening() {
        let mut decoder = ChatStreamDecoder::default();
        for value in [
            json!({}),
            json!({"model":"chosen", "choices":[], "usage":{"prompt_tokens":7}}),
            json!({"model":"chosen", "choices":[{"delta":{"role":"assistant"}}], "error":{"message":"failed"}}),
        ] {
            assert!(
                decoder
                    .decode(&value)
                    .iter()
                    .all(|e| !matches!(e, StreamEvent::Start { .. }))
            );
        }
        assert!(
            matches!(&decoder.decode(&json!({"choices":[{"delta":{"role":"assistant"}}]}))[..], [StreamEvent::Start { model }] if model.is_empty())
        );
    }

    fn indexes(events: &[StreamEvent]) -> Vec<(usize, String)> {
        events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ToolCallStart { index, id, .. } => Some((*index, id.clone())),
                StreamEvent::ToolCallDelta { index, args } => Some((*index, args.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn missing_chat_call_indexes_address_separate_calls() {
        let mut decoder = ChatStreamDecoder::default();
        let first = json!({"id":"c","model":"m","choices":[{"index":0,"delta":{
            "tool_calls":[{"id":"call_1","type":"function","function":{"name":"one","arguments":"{\"a\":"}}
        ]}}]});
        let second = json!({"id":"c","choices":[{"index":0,"delta":{
            "tool_calls":[{"function":{"arguments":"1}"}},{"id":"call_2","type":"function","function":{"name":"two","arguments":"{\"b\":2}"}},{"function":{"arguments":"tail"}}]
        }}]});
        assert_eq!(
            indexes(&decoder.decode(&first)),
            vec![(0, "call_1".into()), (0, "{\"a\":".into())]
        );
        assert_eq!(
            indexes(&decoder.decode(&second)),
            vec![
                (0, "1}".into()),
                (1, "call_2".into()),
                (1, "{\"b\":2}".into()),
                (2, "tail".into()),
            ]
        );
    }

    #[test]
    fn explicit_chat_call_indexes_drive_missing_fragments() {
        let mut decoder = ChatStreamDecoder::default();
        let explicit = json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":4,"id":"call_4"},{"id":"call_5"}]}}]});
        assert_eq!(
            indexes(&decoder.decode(&explicit)),
            vec![(4, "call_4".into()), (5, "call_5".into())]
        );
        let missing = json!({"choices":[{"index":0,"delta":{"tool_calls":[{"function":{"arguments":"{}"}}]}}]});
        assert_eq!(indexes(&decoder.decode(&missing)), vec![(5, "{}".into())]);
    }

    #[test]
    fn openai_details_report_net_input_and_reencode_the_whole_prompt() {
        let usage = decode_usage(&json!({
            "prompt_tokens": 352,
            "completion_tokens": 7,
            "prompt_tokens_details": {"cached_tokens": 300}
        }));
        assert_eq!(
            usage,
            Usage {
                input: Some(52),
                output: Some(7),
                cache_read: Some(300),
                ..Usage::default()
            }
        );
        let chat = usage_to_json(&usage);
        assert_eq!(chat["prompt_tokens"], 352);
        assert_eq!(chat["total_tokens"], 359);
        assert_eq!(chat["prompt_tokens_details"]["cached_tokens"], 300);
    }

    #[test]
    fn cache_aliases_take_a_zero_details_field_and_keep_explicit_zeros() {
        for (alias, value) in [
            ("prompt_cache_hit_tokens", json!(300)),
            ("cached_tokens", json!(300)),
        ] {
            let mut usage = json!({
                "prompt_tokens": 352,
                "prompt_tokens_details": {"cached_tokens": 0}
            });
            usage[alias] = value;
            let decoded = decode_usage(&usage);
            assert_eq!(decoded.input, Some(52));
            assert_eq!(decoded.cache_read, Some(300));
        }
        assert_eq!(
            decode_usage(&json!({
                "prompt_tokens": 352,
                "prompt_tokens_details": {"cached_tokens": 0},
                "prompt_cache_hit_tokens": 0
            }))
            .cache_read,
            Some(0)
        );
    }

    #[test]
    fn anthropic_relay_names_are_net_input_and_reencode_with_cache_totals() {
        let usage = decode_usage(&json!({
            "prompt_tokens": 12,
            "completion_tokens": 7,
            "cache_read_input_tokens": 300,
            "cache_creation_input_tokens": 40
        }));
        assert_eq!(
            usage,
            Usage {
                input: Some(12),
                output: Some(7),
                cache_read: Some(300),
                cache_write: Some(40),
                ..Usage::default()
            }
        );
        let chat = usage_to_json(&usage);
        assert_eq!(chat["prompt_tokens"], 352);
        assert_eq!(chat["total_tokens"], 359);
        assert_eq!(chat["prompt_tokens_details"]["cached_tokens"], 300);
        assert_eq!(chat["prompt_tokens_details"]["cache_write_tokens"], 40);
    }

    #[test]
    fn chat_finish_stop_becomes_tool_use_only_with_calls() {
        let call = json!({
            "model": "m",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "c1", "type": "function",
                        "function": {"name": "run", "arguments": "{}"}
                    }]
                },
                "finish_reason": "stop"
            }]
        });
        assert_eq!(decode_response(&call).unwrap().stop, StopReason::ToolUse);

        let mut plain = call.clone();
        plain["choices"][0]["message"]["tool_calls"] = Value::Null;
        assert_eq!(decode_response(&plain).unwrap().stop, StopReason::EndTurn);

        let mut missing = plain.clone();
        missing["choices"][0]["finish_reason"] = Value::Null;
        assert_eq!(decode_response(&missing).unwrap().stop, StopReason::EndTurn);

        let mut length = call;
        length["choices"][0]["finish_reason"] = json!("length");
        assert_eq!(
            decode_response(&length).unwrap().stop,
            StopReason::MaxTokens
        );
    }

    #[test]
    fn streamed_stop_becomes_tool_use_only_with_an_open_call() {
        let mut decoder = ChatStreamDecoder::default();
        decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0, "id": "c1", "type": "function",
                "function": {"name": "run", "arguments": "{}"}
            }]}}]
        }));
        assert_eq!(
            decoder.decode(&json!({
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
            })),
            vec![StreamEvent::Stop(StopReason::ToolUse)]
        );

        assert_eq!(
            ChatStreamDecoder::default().decode(&json!({
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
            })),
            vec![StreamEvent::Stop(StopReason::EndTurn)]
        );
    }

    #[test]
    fn incremental_tool_args_hold_parallel_call_until_json_closes() {
        let mut decoder = ChatStreamDecoder::default();
        let first = decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0, "id": "c1", "type": "function",
                "function": {"name": "a", "arguments": "{\"x\":"}
            }]}}]
        }));
        assert!(first.iter().any(|e| matches!(e, StreamEvent::ToolCallStart { id, .. } if id == "c1")));

        // Fragment "1" has balanced brackets in isolation, but accumulated JSON is still open.
        decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0, "function": {"arguments": "1"}
            }]}}]
        }));

        // Starting call 2 while call 1's JSON is open must be held, not interleaved.
        let held = decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 1, "id": "c2", "type": "function",
                "function": {"name": "b", "arguments": "{}"}
            }]}}]
        }));
        assert!(held.is_empty(), "call 2 should be held until call 1 closes: {held:?}");

        // Closing call 1 releases call 2 on finish.
        decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0, "function": {"arguments": "}"}
            }]}}]
        }));
        let finished = decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
        }));
        assert!(finished.iter().any(|e| matches!(e, StreamEvent::ToolCallStart { id, .. } if id == "c2")));
    }

    #[test]
    fn held_tool_call_buffer_overflow_emits_error_and_drops_retained_state() {
        let mut decoder = ChatStreamDecoder::default();
        decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0, "id": "c1", "type": "function",
                "function": {"name": "a", "arguments": "{\"x\":"}
            }]}}]
        }));
        let huge = "x".repeat(MAX_HELD_ARGS_BYTES + 1);
        let events = decoder.decode(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 1, "id": "c2", "type": "function",
                "function": {"name": "b", "arguments": huge}
            }]}}]
        }));
        assert!(matches!(
            events.as_slice(),
            [StreamEvent::Error { code: Some(code), .. }] if code == "buffer_overflow"
        ));
        assert!(decoder.held.is_empty());
        assert_eq!(decoder.held_bytes, 0);
        assert!(decoder.open_calls.is_empty());
    }

    #[test]
    fn encode_request_requests_stream_usage_only_when_streaming() {
        let mut req = decode_request(&json!({
            "model": "gpt-4o",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let streaming = encode_request(&req, "gpt-4o").unwrap();
        assert_eq!(streaming["stream"], true);
        assert_eq!(streaming["stream_options"], json!({"include_usage": true}));

        req.stream = false;
        let non_streaming = encode_request(&req, "gpt-4o").unwrap();
        assert_eq!(non_streaming["stream"], false);
        assert!(non_streaming.get("stream_options").is_none());
    }

    #[test]
    fn decode_usage_captures_valid_reported_cost_without_leaking_downstream() {
        let from_cost = decode_usage(&json!({
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "cost": 0.00125
        }));
        assert_eq!(from_cost.cost, Some(0.00125));
        let downstream = usage_to_json(&from_cost);
        assert!(downstream.get("cost").is_none());
        assert!(downstream.get("total_cost").is_none());

        let from_total_cost = decode_usage(&json!({
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_cost": 0.0025
        }));
        assert_eq!(from_total_cost.cost, Some(0.0025));

        for invalid in [
            json!({"prompt_tokens": 10, "cost": -0.5}),
            json!({"prompt_tokens": 10, "cost": "0.5"}),
            json!({"prompt_tokens": 10, "total_cost": -1}),
        ] {
            assert_eq!(decode_usage(&invalid).cost, None);
        }
    }
}
