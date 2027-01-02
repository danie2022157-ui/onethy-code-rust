pub mod catalog;

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream};
use futures_util::StreamExt;
use onethy_protocol::{ContentPart, Message, MessageRole, ProviderConfig, ProviderKind, ToolDefinition};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("missing API key for provider `{0}`")]
    MissingApiKey(String),
    #[error("http error: {0}")]
    Http(String),
    #[error("api returned status {status}: {body}")]
    Api { status: u16, body: String },
    #[error("parse error: {0}")]
    Parse(String),
}

#[derive(Debug, Clone)]
pub struct CompletionRequest {
    pub model: String,
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub reasoning_effort: Option<String>,
    pub supports_reasoning: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamDelta {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        reasoning_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
    },
    Done,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn stream_completion(
        &self,
        request: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<StreamDelta, ProviderError>>, ProviderError>;
}

pub struct ConfiguredProvider {
    config: ProviderConfig,
    client: reqwest::Client,
}

fn shared_http_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                // Force HTTP/1.1 keep-alive on Windows Schannel (`native-tls`) so
                // long-lived SSE streams behind Cloudflare/OpenAI/LiteLLM proxies
                // do not suffer HTTP/2 stream resets (`error decoding response body`).
                .http1_only()
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(120))
                .tcp_keepalive(std::time::Duration::from_secs(20))
                .tcp_nodelay(true)
                .pool_idle_timeout(std::time::Duration::from_secs(45))
                .pool_max_idle_per_host(8)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

impl ConfiguredProvider {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            config,
            client: shared_http_client(),
        }
    }

    fn resolve_api_key(&self) -> Result<Option<String>, ProviderError> {
        if let Some(key) = &self.config.api_key {
            if !key.trim().is_empty() {
                return Ok(Some(key.trim().to_string()));
            }
        }
        if let Some(env_name) = &self.config.api_key_env {
            if let Ok(val) = std::env::var(env_name) {
                if !val.trim().is_empty() {
                    return Ok(Some(val.trim().to_string()));
                }
            }
            if !self.config.base_url.starts_with("http://127.0.0.1")
                && !self.config.base_url.starts_with("http://localhost")
            {
                return Err(ProviderError::MissingApiKey(format!(
                    "{} (set {env_name})",
                    self.config.id
                )));
            }
        }
        Ok(None)
    }
}

pub fn build_openai_payload(request: &CompletionRequest) -> Value {
    build_openai_payload_for(request, "", "")
}

pub fn build_openai_payload_for(
    request: &CompletionRequest,
    provider_id: &str,
    base_url: &str,
) -> Value {
    let mut api_messages = vec![json!({ "role": "system", "content": request.system_prompt })];
    for msg in &request.messages {
        match msg.role {
            MessageRole::System => {}
            MessageRole::User => {
                let has_image = msg
                    .parts
                    .iter()
                    .any(|p| matches!(p, ContentPart::Image { .. }));
                if has_image {
                    let blocks: Vec<Value> = msg
                        .parts
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::Text { text } => {
                                Some(json!({ "type": "text", "text": text }))
                            }
                            ContentPart::Image {
                                mime_type,
                                data_base64,
                            } => Some(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{mime_type};base64,{data_base64}")
                                }
                            })),
                            _ => None,
                        })
                        .collect();
                    api_messages.push(json!({ "role": "user", "content": blocks }));
                } else {
                    let text = msg
                        .parts
                        .iter()
                        .filter_map(|p| match p {
                            ContentPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    api_messages.push(json!({ "role": "user", "content": text }));
                }
            }
            MessageRole::Assistant => {
                let mut text = String::new();
                let mut tool_calls = Vec::new();
                for part in &msg.parts {
                    match part {
                        ContentPart::Text { text: t } => text.push_str(t),
                        ContentPart::ToolUse { call_id, name, input } => {
                            tool_calls.push(json!({
                                "id": call_id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string())
                                }
                            }));
                        }
                        ContentPart::Image { .. }
                        | ContentPart::Reasoning { .. }
                        | ContentPart::ToolResult { .. } => {}
                    }
                }
                let content = if !tool_calls.is_empty() && text.is_empty() {
                    Value::Null
                } else {
                    Value::String(text)
                };
                let mut entry = json!({ "role": "assistant", "content": content });
                if !tool_calls.is_empty() {
                    entry["tool_calls"] = Value::Array(tool_calls);
                }
                api_messages.push(entry);
            }
            MessageRole::Tool => {
                for part in &msg.parts {
                    if let ContentPart::ToolResult { call_id, output, .. } = part {
                        api_messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": output
                        }));
                    }
                }
            }
        }
    }

    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema
                }
            })
        })
        .collect();

    let mut payload = json!({
        "model": request.model,
        "messages": api_messages,
        "stream": true
    });
    if !tools.is_empty() {
        payload["tools"] = Value::Array(tools);
    }
    let effort = request
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let is_openrouter = provider_id.eq_ignore_ascii_case("openrouter")
        || base_url.to_ascii_lowercase().contains("openrouter.ai");
    if is_openrouter
        || provider_id.eq_ignore_ascii_case("openai")
        || is_copilot_request(provider_id, base_url)
    {
        payload["stream_options"] = json!({ "include_usage": true });
    }
    if provider_id.eq_ignore_ascii_case("openai") && !is_copilot_request(provider_id, base_url) {
        if let Some(sid) = request
            .messages
            .first()
            .map(|m| m.session_id.as_str())
            .filter(|s| !s.is_empty() && *s != "stateless")
        {
            payload["prompt_cache_key"] = json!(format!("onethy:{sid}"));
        }
    }
    if effort == Some("none") {
        // Explicitly disabled
    } else if let Some(eff) = effort {
        if is_openrouter {
            payload["reasoning"] = json!({ "effort": eff, "exclude": false });
            payload["include_reasoning"] = json!(true);
        } else {
            let norm = match eff {
                "max" | "xhigh" => "high",
                "minimal" => "low",
                other => other,
            };
            payload["reasoning_effort"] = json!(norm);
        }
    } else if request.supports_reasoning && is_openrouter {
        payload["include_reasoning"] = json!(true);
    }
    payload
}

pub fn build_anthropic_payload(request: &CompletionRequest) -> Value {
    let mut api_messages = Vec::new();
    for msg in &request.messages {
        let role = match msg.role {
            MessageRole::User | MessageRole::Tool => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::System => continue,
        };
        let mut blocks = Vec::new();
        for part in &msg.parts {
            match part {
                ContentPart::Text { text } if !text.is_empty() => {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                ContentPart::Image {
                    mime_type,
                    data_base64,
                } => {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": data_base64
                        }
                    }));
                }
                ContentPart::ToolUse { call_id, name, input } => {
                    blocks.push(json!({ "type": "tool_use", "id": call_id, "name": name, "input": input }));
                }
                ContentPart::ToolResult {
                    call_id,
                    output,
                    is_error,
                    ..
                } => {
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": output,
                        "is_error": is_error
                    }));
                }
                _ => {}
            }
        }
        if !blocks.is_empty() {
            api_messages.push(json!({ "role": role, "content": blocks }));
        }
    }

    let mut tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.input_schema
            })
        })
        .collect();

    // Anthropic prompt caching (zero quality impact): mark static prefix boundaries
    // (system prompt, last tool schema, and latest conversation turn) as ephemeral cache breakpoints.
    if let Some(last_tool) = tools.last_mut() {
        last_tool["cache_control"] = json!({ "type": "ephemeral" });
    }
    if let Some(last_msg) = api_messages.last_mut() {
        if let Some(blocks) = last_msg.get_mut("content").and_then(Value::as_array_mut) {
            if let Some(last_block) = blocks.last_mut() {
                last_block["cache_control"] = json!({ "type": "ephemeral" });
            }
        }
    }

    let system_val = if request.system_prompt.trim().is_empty() {
        json!(request.system_prompt)
    } else {
        json!([{
            "type": "text",
            "text": request.system_prompt,
            "cache_control": { "type": "ephemeral" }
        }])
    };

    let mut payload = json!({
        "model": request.model,
        "max_tokens": 16384,
        "system": system_val,
        "messages": api_messages,
        "stream": true
    });
    if !tools.is_empty() {
        payload["tools"] = Value::Array(tools);
    }
    let effort = request
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if effort != Some("none") && (effort.is_some() || request.supports_reasoning) {
        let budget = match effort {
            Some("minimal" | "low") => 2048u64,
            Some("high") => 16_384,
            Some("xhigh" | "max") => 24_576,
            _ => 8192,
        };
        payload["max_tokens"] = json!((budget + 8192).max(16384));
        payload["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
    }
    payload
}

pub fn build_gemini_payload(request: &CompletionRequest) -> Value {
    let mut contents = Vec::new();
    for msg in &request.messages {
        let role = match msg.role {
            MessageRole::User | MessageRole::Tool => "user",
            MessageRole::Assistant => "model",
            MessageRole::System => continue,
        };
        let mut parts = Vec::new();
        for part in &msg.parts {
            match part {
                ContentPart::Text { text } if !text.is_empty() => parts.push(json!({ "text": text })),
                ContentPart::Image {
                    mime_type,
                    data_base64,
                } => parts.push(json!({
                    "inlineData": {
                        "mimeType": mime_type,
                        "data": data_base64
                    }
                })),
                ContentPart::ToolUse { name, input, .. } => {
                    parts.push(json!({ "functionCall": { "name": name, "args": input } }));
                }
                ContentPart::ToolResult { name, output, .. } => {
                    parts.push(json!({
                        "functionResponse": {
                            "name": name,
                            "response": { "result": output }
                        }
                    }));
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            contents.push(json!({ "role": role, "parts": parts }));
        }
    }

    let declarations: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.input_schema
            })
        })
        .collect();

    let mut payload = json!({
        "systemInstruction": { "parts": [{ "text": request.system_prompt }] },
        "contents": contents
    });
    if !declarations.is_empty() {
        payload["tools"] = json!([{ "functionDeclarations": declarations }]);
    }
    let effort = request
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if effort != Some("none") && (effort.is_some() || request.supports_reasoning) {
        let mut tc = json!({ "includeThoughts": true });
        if let Some(eff) = effort {
            let budget = match eff {
                "minimal" | "low" => 2048u64,
                "medium" => 8192,
                "high" => 16_384,
                "xhigh" | "max" => 24_576,
                _ => 8192,
            };
            tc["thinkingBudget"] = json!(budget);
        }
        payload["generationConfig"] = json!({ "thinkingConfig": tc });
    }
    payload
}

pub fn build_openai_responses_payload(request: &CompletionRequest) -> Value {
    build_openai_responses_payload_for(request, false)
}

pub fn build_openai_responses_payload_for(request: &CompletionRequest, is_codex: bool) -> Value {
    let mut input: Vec<Value> = Vec::new();
    for msg in &request.messages {
        match msg.role {
            MessageRole::System => {}
            MessageRole::User => {
                let content: Vec<Value> = msg
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::Text { text } => {
                            Some(json!({ "type": "input_text", "text": text }))
                        }
                        ContentPart::Image {
                            mime_type,
                            data_base64,
                        } => Some(json!({
                            "type": "input_image",
                            "image_url": format!("data:{mime_type};base64,{data_base64}")
                        })),
                        _ => None,
                    })
                    .collect();
                if !content.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content
                    }));
                }
            }
            MessageRole::Assistant => {
                let mut text = String::new();
                for part in &msg.parts {
                    if let ContentPart::Text { text: t } = part {
                        text.push_str(t);
                    }
                }
                if !text.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": text }]
                    }));
                }
                for part in &msg.parts {
                    if let ContentPart::ToolUse {
                        call_id,
                        name,
                        input: args,
                    } = part
                    {
                        input.push(json!({
                            "type": "function_call",
                            "call_id": call_id,
                            "name": name,
                            "arguments": serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string())
                        }));
                    }
                }
            }
            MessageRole::Tool => {
                for part in &msg.parts {
                    if let ContentPart::ToolResult {
                        call_id, output, ..
                    } = part
                    {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": output
                        }));
                    }
                }
            }
        }
    }

    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.input_schema
            })
        })
        .collect();

    let mut payload = json!({
        "model": request.model,
        "instructions": request.system_prompt,
        "input": input,
        "stream": true
    });
    if is_codex {
        payload["store"] = json!(false);
    } else if let Some(sid) = request
        .messages
        .first()
        .map(|m| m.session_id.as_str())
        .filter(|s| !s.is_empty() && *s != "stateless")
    {
        payload["prompt_cache_key"] = json!(format!("onethy:{sid}"));
    }
    if !tools.is_empty() {
        payload["tools"] = Value::Array(tools);
    }
    let effort = request
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if effort != Some("none") && (effort.is_some() || request.supports_reasoning) {
        let mut r = json!({ "summary": "auto" });
        if let Some(eff) = effort {
            let norm = match eff {
                "max" | "xhigh" => "high",
                other => other,
            };
            r["effort"] = json!(norm);
        }
        payload["reasoning"] = r;
    }
    payload
}

fn handle_openai_responses_event(
    val: &Value,
    pending_tools: &mut BTreeMap<String, OpenAiToolAccumulator>,
) -> Vec<Result<StreamDelta, ProviderError>> {
    let mut emitted = Vec::new();
    match val.get("type").and_then(Value::as_str) {
        Some("response.output_text.delta") => {
            if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    emitted.push(Ok(StreamDelta::TextDelta(delta.to_string())));
                }
            }
        }
        Some("response.reasoning.delta")
        | Some("response.reasoning_text.delta")
        | Some("response.reasoning_summary_text.delta") => {
            if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    emitted.push(Ok(StreamDelta::ReasoningDelta(delta.to_string())));
                }
            }
        }
        Some("response.output_item.added") => {
            if let Some(item) = val.get("item") {
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let key = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| {
                            val.get("output_index")
                                .and_then(Value::as_u64)
                                .unwrap_or(0)
                                .to_string()
                        });
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let args_json = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    pending_tools.insert(
                        key,
                        OpenAiToolAccumulator {
                            id: call_id,
                            name,
                            args_json,
                        },
                    );
                }
            }
        }
        Some("response.function_call_arguments.delta") => {
            let key = val
                .get("item_id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    val.get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        .to_string()
                });
            if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                pending_tools.entry(key).or_default().args_json.push_str(delta);
            }
        }
        Some("response.function_call_arguments.done") => {
            let key = val
                .get("item_id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    val.get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        .to_string()
                });
            if let Some(acc) = pending_tools.remove(&key) {
                let raw_args = val
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or(&acc.args_json);
                let parsed = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                emitted.push(Ok(StreamDelta::ToolCall {
                    call_id: acc.id,
                    name: acc.name,
                    arguments: parsed,
                }));
            }
        }
        Some("response.output_item.done") => {
            if let Some(item) = val.get("item") {
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let key = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| {
                            val.get("output_index")
                                .and_then(Value::as_u64)
                                .unwrap_or(0)
                                .to_string()
                        });
                    if let Some(acc) = pending_tools.remove(&key) {
                        let raw_args = item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&acc.args_json);
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&acc.id)
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&acc.name)
                            .to_string();
                        let parsed = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
                        emitted.push(Ok(StreamDelta::ToolCall {
                            call_id,
                            name,
                            arguments: parsed,
                        }));
                    }
                }
            }
        }
        Some("response.completed") | Some("response.done") | Some("response.incomplete") => {
            for acc in pending_tools.values() {
                let parsed = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                emitted.push(Ok(StreamDelta::ToolCall {
                    call_id: acc.id.clone(),
                    name: acc.name.clone(),
                    arguments: parsed,
                }));
            }
            pending_tools.clear();
            if let Some(usage) = val
                .pointer("/response/usage")
                .or_else(|| val.get("usage"))
                .and_then(extract_responses_usage)
            {
                emitted.push(Ok(usage));
            }
            emitted.push(Ok(StreamDelta::Done));
        }
        Some("response.failed") | Some("error") => {
            let err = extract_sse_error(val)
                .or_else(|| val.get("response").and_then(extract_sse_error))
                .unwrap_or_else(|| ProviderError::Api {
                    status: 502,
                    body: val.to_string(),
                });
            emitted.push(Err(err));
        }
        _ => {}
    }
    emitted
}

pub fn parse_openai_responses_sse_lines(lines: &[&str]) -> Vec<StreamDelta> {
    let mut deltas = Vec::new();
    let mut pending_tools: BTreeMap<String, OpenAiToolAccumulator> = BTreeMap::new();
    for line in lines {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        deltas.extend(
            handle_openai_responses_event(&val, &mut pending_tools)
                .into_iter()
                .flatten(),
        );
    }
    deltas
}

pub fn is_jwt_token(token: &str) -> bool {
    let t = token.trim();
    t.starts_with("eyJ") && t.split('.').count() == 3
}

/// Matches OpenAI's ChatGPT OAuth Codex allowlist from legacy `openai.ts`:
/// only `gpt-<major>[.<minor>]` chat models where `major > 5 || (major == 5 && minor > 5)`,
/// excluding `gpt-5.6` and `-pro` reasoning models.
pub fn is_codex_compatible_model(model_id: &str) -> bool {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower == "gpt-5.6" || lower.ends_with("-pro") || lower.ends_with("-healthcare") {
        return false;
    }
    let Some(rest) = lower.strip_prefix("gpt-") else {
        return false;
    };
    let major_digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let Ok(major) = major_digits.parse::<u32>() else {
        return false;
    };
    let after_major = &rest[major_digits.len()..];
    let minor = if let Some(mrest) = after_major.strip_prefix('.') {
        let minor_digits: String = mrest.chars().take_while(|c| c.is_ascii_digit()).collect();
        minor_digits.parse::<u32>().unwrap_or(0)
    } else {
        0
    };
    major > 5 || (major == 5 && minor > 5)
}

/// Image models supported on the ChatGPT Codex OAuth plan (matches legacy `openai.ts`).
pub fn is_codex_compatible_image_model(model_id: &str) -> bool {
    model_id.trim().eq_ignore_ascii_case("gpt-image-2")
}

fn sanitize_url_for_log(url: &str) -> String {
    url.split('?').next().unwrap_or(url).to_string()
}

pub fn decode_jwt_payload(token: &str) -> Option<Value> {
    use base64::Engine;
    let payload_b64 = token.trim().split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
        .ok()?;
    serde_json::from_slice::<Value>(&decoded).ok()
}

pub fn extract_chatgpt_account_id(token: &str) -> Option<String> {
    let claims = decode_jwt_payload(token)?;
    claims
        .get("chatgpt_account_id")
        .and_then(Value::as_str)
        .or_else(|| {
            claims
                .pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id")
                .and_then(Value::as_str)
        })
        .or_else(|| claims.pointer("/organizations/0/id").and_then(Value::as_str))
        .map(ToString::to_string)
        .filter(|s| !s.trim().is_empty())
}

pub fn is_jwt_expired(token: &str, now_secs: i64) -> bool {
    decode_jwt_payload(token)
        .and_then(|c| c.get("exp").and_then(Value::as_i64))
        .is_some_and(|exp| exp > 0 && exp <= now_secs)
}

fn is_copilot_request(provider_id: &str, base_url: &str) -> bool {
    provider_id.eq_ignore_ascii_case("github-copilot")
        || base_url.to_ascii_lowercase().contains("githubcopilot.com")
}

fn copilot_request_flags(request: &CompletionRequest) -> (bool, bool) {
    let has_vision = request.messages.iter().any(|m| {
        m.parts
            .iter()
            .any(|p| matches!(p, ContentPart::Image { .. }))
    });
    let is_agent = request
        .messages
        .last()
        .is_some_and(|m| m.role != MessageRole::User);
    (is_agent, has_vision)
}

fn provider_extra_headers(provider_id: &str, base_url: &str) -> Vec<(&'static str, &'static str)> {
    let mut headers = Vec::new();
    let base_lower = base_url.to_ascii_lowercase();
    let id_lower = provider_id.to_ascii_lowercase();

    if is_copilot_request(provider_id, base_url) {
        headers.push(("User-Agent", "opencode/latest/1.4.0/desktop"));
        headers.push(("Openai-Intent", "conversation-edits"));
        headers.push(("X-GitHub-Api-Version", "2026-08-01"));
        headers.push(("X-Interaction-Type", "conversation-agent"));
    } else if base_lower.contains("chatgpt.com/backend-api/codex") {
        headers.push(("User-Agent", "opencode/latest/1.4.0/desktop"));
        headers.push(("originator", "opencode"));
        headers.push(("x-codex-beta-features", "remote_compaction_v2"));
    } else {
        headers.push(("User-Agent", "OnethyCode/2.3.0"));
    }

    let needs_attribution = matches!(
        id_lower.as_str(),
        "openrouter" | "kilo" | "llmgateway" | "zenmux"
    ) || base_lower.contains("openrouter.ai");
    if needs_attribution {
        headers.push(("HTTP-Referer", "https://onethycode.dev/"));
        headers.push(("X-Title", "OnethyCode"));
    }
    headers
}

fn extract_openai_reasoning(delta: &Value) -> Option<String> {
    if let Some(reasoning) = delta
        .get("reasoning_content")
        .or_else(|| delta.get("reasoning"))
        .or_else(|| delta.get("thinking"))
        .and_then(Value::as_str)
    {
        if !reasoning.is_empty() {
            return Some(reasoning.to_string());
        }
    }
    if let Some(details) = delta.get("reasoning_details").and_then(Value::as_array) {
        let mut combined = String::new();
        for item in details {
            match item.get("type").and_then(Value::as_str) {
                Some("reasoning.text") => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        combined.push_str(text);
                    }
                }
                Some("reasoning.summary") => {
                    if let Some(summary) = item.get("summary").and_then(Value::as_str) {
                        combined.push_str(summary);
                    }
                }
                _ => {}
            }
        }
        if !combined.is_empty() {
            return Some(combined);
        }
    }
    None
}

#[derive(Default)]
struct ThinkTagRouter {
    in_think: bool,
    pending: String,
}

impl ThinkTagRouter {
    fn push(&mut self, chunk: &str) -> Vec<StreamDelta> {
        self.pending.push_str(chunk);
        let mut out = Vec::new();
        loop {
            let tag = if self.in_think { "</think>" } else { "<think>" };
            if let Some(idx) = self.pending.find(tag) {
                if idx > 0 {
                    let piece = self.pending[..idx].to_string();
                    out.push(if self.in_think {
                        StreamDelta::ReasoningDelta(piece)
                    } else {
                        StreamDelta::TextDelta(piece)
                    });
                }
                self.pending.drain(..idx + tag.len());
                self.in_think = !self.in_think;
                continue;
            }
            let keep = partial_tag_suffix_len(&self.pending, tag);
            let emit_len = self.pending.len().saturating_sub(keep);
            if emit_len > 0 {
                // Ensure UTF-8 char boundary
                let mut end = emit_len;
                while end > 0 && !self.pending.is_char_boundary(end) {
                    end -= 1;
                }
                if end > 0 {
                    let piece = self.pending[..end].to_string();
                    self.pending.drain(..end);
                    out.push(if self.in_think {
                        StreamDelta::ReasoningDelta(piece)
                    } else {
                        StreamDelta::TextDelta(piece)
                    });
                }
            }
            break;
        }
        out
    }

    fn flush(&mut self) -> Vec<StreamDelta> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let piece = std::mem::take(&mut self.pending);
        vec![if self.in_think {
            StreamDelta::ReasoningDelta(piece)
        } else {
            StreamDelta::TextDelta(piece)
        }]
    }
}

fn partial_tag_suffix_len(s: &str, tag: &str) -> usize {
    let max_len = s.len().min(tag.len().saturating_sub(1));
    for len in (1..=max_len).rev() {
        let start = s.len() - len;
        if s.is_char_boundary(start) && tag.starts_with(&s[start..]) {
            return len;
        }
    }
    0
}

fn extract_sse_error(val: &Value) -> Option<ProviderError> {
    let err = val.get("error")?;
    let (status, body) = match err {
        Value::String(msg) => (502, msg.clone()),
        Value::Object(map) => {
            let status = map
                .get("code")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                })
                .and_then(|code| u16::try_from(code).ok())
                .unwrap_or(502);
            let raw = map
                .get("metadata")
                .and_then(|m| m.get("raw"))
                .and_then(Value::as_str);
            let msg = map.get("message").and_then(Value::as_str);
            let body = match (msg, raw) {
                (Some(m), Some(r)) if !r.is_empty() && !m.contains(r) => format!("{m} ({r})"),
                (Some(m), _) => m.to_string(),
                (None, Some(r)) => r.to_string(),
                (None, None) => err.to_string(),
            };
            (status, body)
        }
        other => (502, other.to_string()),
    };
    Some(ProviderError::Api { status, body })
}

#[derive(Default)]
struct OpenAiToolAccumulator {
    id: String,
    name: String,
    args_json: String,
}

fn extract_openai_usage(usage: &Value) -> Option<StreamDelta> {
    let input = usage.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output = usage.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0);
    let reasoning = usage
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = usage
        .pointer("/prompt_tokens_details/cache_write_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if input == 0 && output == 0 && reasoning == 0 && cache_read == 0 && cache_write == 0 {
        return None;
    }
    Some(StreamDelta::Usage {
        input_tokens: input,
        output_tokens: output,
        reasoning_tokens: reasoning,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
    })
}

fn extract_responses_usage(usage: &Value) -> Option<StreamDelta> {
    let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let reasoning = usage
        .pointer("/output_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = usage
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if input == 0 && output == 0 && reasoning == 0 && cache_read == 0 {
        return None;
    }
    Some(StreamDelta::Usage {
        input_tokens: input,
        output_tokens: output,
        reasoning_tokens: reasoning,
        cache_read_tokens: cache_read,
        cache_write_tokens: 0,
    })
}

fn extract_anthropic_usage(usage: &Value) -> Option<StreamDelta> {
    let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cache_read = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if input == 0 && output == 0 && cache_read == 0 && cache_write == 0 {
        return None;
    }
    Some(StreamDelta::Usage {
        input_tokens: input,
        output_tokens: output,
        reasoning_tokens: 0,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
    })
}

fn extract_gemini_usage(usage: &Value) -> Option<StreamDelta> {
    let input = usage.get("promptTokenCount").and_then(Value::as_u64).unwrap_or(0);
    let output = usage.get("candidatesTokenCount").and_then(Value::as_u64).unwrap_or(0);
    let reasoning = usage.get("thoughtsTokenCount").and_then(Value::as_u64).unwrap_or(0);
    let cache_read = usage.get("cachedContentTokenCount").and_then(Value::as_u64).unwrap_or(0);
    if input == 0 && output == 0 && reasoning == 0 && cache_read == 0 {
        return None;
    }
    Some(StreamDelta::Usage {
        input_tokens: input,
        output_tokens: output,
        reasoning_tokens: reasoning,
        cache_read_tokens: cache_read,
        cache_write_tokens: 0,
    })
}

pub fn parse_openai_sse_lines(lines: &[&str]) -> Vec<StreamDelta> {
    let mut deltas = Vec::new();
    let mut pending_tools: BTreeMap<usize, OpenAiToolAccumulator> = BTreeMap::new();

    for line in lines {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data == "[DONE]" {
            for acc in pending_tools.values() {
                let parsed = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                deltas.push(StreamDelta::ToolCall {
                    call_id: acc.id.clone(),
                    name: acc.name.clone(),
                    arguments: parsed,
                });
            }
            deltas.push(StreamDelta::Done);
            pending_tools.clear();
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        let Some(choice) = value.get("choices").and_then(|c| c.get(0)) else {
            continue;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                if !text.is_empty() {
                    deltas.push(StreamDelta::TextDelta(text.to_string()));
                }
            }
            if let Some(reasoning) = extract_openai_reasoning(delta) {
                deltas.push(StreamDelta::ReasoningDelta(reasoning));
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let entry = pending_tools.entry(index).or_default();
                    if let Some(id) = call.get("id").and_then(Value::as_str) {
                        entry.id = id.to_string();
                    }
                    if let Some(func) = call.get("function") {
                        if let Some(name) = func.get("name").and_then(Value::as_str) {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                            entry.args_json.push_str(args);
                        }
                    }
                }
            }
        }
        if choice.get("finish_reason").and_then(Value::as_str) == Some("tool_calls") {
            for acc in pending_tools.values() {
                let parsed = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                deltas.push(StreamDelta::ToolCall {
                    call_id: acc.id.clone(),
                    name: acc.name.clone(),
                    arguments: parsed,
                });
            }
            pending_tools.clear();
        }
    }

    for acc in pending_tools.into_values() {
        let parsed = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
        deltas.push(StreamDelta::ToolCall {
            call_id: acc.id,
            name: acc.name,
            arguments: parsed,
        });
    }
    deltas
}

fn format_reqwest_error(err: &reqwest::Error) -> String {
    use std::error::Error;
    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !text.is_empty() && !parts.iter().any(|p| p == &text) {
            parts.push(text);
        }
        source = cause.source();
    }
    parts.join(": ")
}

async fn send_request_with_retry<F>(make_req: F) -> Result<reqwest::Response, ProviderError>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let delays_ms = [700u64, 1800u64];
    let mut last_err: Option<reqwest::Error> = None;
    for attempt in 0..=delays_ms.len() {
        match make_req().send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if matches!(code, 500 | 502 | 503 | 504 | 529) && attempt < delays_ms.len() {
                    tracing::warn!(
                        "[llm] Transient HTTP {} from provider (attempt {}/{}); retrying in {}ms",
                        code,
                        attempt + 1,
                        delays_ms.len() + 1,
                        delays_ms[attempt]
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(delays_ms[attempt])).await;
                    continue;
                }
                return Ok(resp);
            }
            Err(err) => {
                last_err = Some(err);
                if let Some(delay) = delays_ms.get(attempt) {
                    tokio::time::sleep(std::time::Duration::from_millis(*delay)).await;
                }
            }
        }
    }
    Err(ProviderError::Http(
        last_err
            .as_ref()
            .map(format_reqwest_error)
            .unwrap_or_else(|| "request failed".to_string()),
    ))
}

#[async_trait]
impl LlmProvider for ConfiguredProvider {
    fn id(&self) -> &str {
        &self.config.id
    }

    async fn stream_completion(
        &self,
        request: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<StreamDelta, ProviderError>>, ProviderError> {
        let api_key = self.resolve_api_key()?;
        let is_codex = self.config.id.eq_ignore_ascii_case("openai")
            && api_key.as_deref().is_some_and(is_jwt_token);
        if is_codex {
            let now_secs = chrono::Utc::now().timestamp();
            if api_key
                .as_deref()
                .is_some_and(|k| is_jwt_expired(k, now_secs))
            {
                return Err(ProviderError::Api {
                    status: 401,
                    body: "oauth_token_expired".to_string(),
                });
            }
            if !is_codex_compatible_model(&request.model) {
                return Err(ProviderError::Api {
                    status: 400,
                    body: format!(
                        "codex_model_not_supported: The '{}' model is not supported when using Codex with a ChatGPT account.",
                        request.model
                    ),
                });
            }
        }
        let base_owned = if is_codex {
            "https://chatgpt.com/backend-api/codex".to_string()
        } else {
            self.config.base_url.trim_end_matches('/').to_string()
        };
        let base = base_owned.as_str();
        let is_copilot = is_copilot_request(&self.config.id, base);
        let (copilot_agent, copilot_vision) = if is_copilot {
            copilot_request_flags(&request)
        } else {
            (false, false)
        };
        let codex_account_id = if is_codex {
            api_key.as_deref().and_then(extract_chatgpt_account_id)
        } else {
            None
        };
        let effective_kind = if is_codex {
            ProviderKind::OpenAiResponses
        } else {
            self.config.kind
        };

        let extra_headers = provider_extra_headers(&self.config.id, base);
        let apply_provider_headers = |mut builder: reqwest::RequestBuilder| {
            for (name, val) in &extra_headers {
                builder = builder.header(*name, *val);
            }
            if is_copilot {
                builder = builder.header("x-initiator", if copilot_agent { "agent" } else { "user" });
                if copilot_vision {
                    builder = builder.header("Copilot-Vision-Request", "true");
                }
            }
            if let Some(acct) = &codex_account_id {
                builder = builder.header("chatgpt-account-id", acct);
            }
            builder
        };
        let (resp, request_url) = match effective_kind {
            ProviderKind::OpenAiCompatible => {
                let url = format!("{base}/chat/completions");
                let payload = build_openai_payload_for(&request, &self.config.id, base);
                let resp = send_request_with_retry(|| {
                    let mut builder = apply_provider_headers(self.client.post(&url).json(&payload));
                    if let Some(key) = &api_key {
                        builder = builder.bearer_auth(key);
                    }
                    builder
                })
                .await?;
                (resp, url)
            }
            ProviderKind::OpenAiResponses => {
                let url = format!("{base}/responses");
                let payload = build_openai_responses_payload_for(&request, is_codex);
                let resp = send_request_with_retry(|| {
                    let mut builder = apply_provider_headers(self.client.post(&url).json(&payload));
                    if let Some(key) = &api_key {
                        builder = builder.bearer_auth(key);
                    }
                    builder
                })
                .await?;
                (resp, url)
            }
            ProviderKind::Anthropic => {
                let key = api_key.ok_or_else(|| ProviderError::MissingApiKey(self.config.id.clone()))?;
                let url = if base.ends_with("/v1") {
                    format!("{base}/messages")
                } else {
                    format!("{base}/v1/messages")
                };
                let payload = build_anthropic_payload(&request);
                let resp = send_request_with_retry(|| {
                    let mut builder = apply_provider_headers(
                        self.client
                            .post(&url)
                            .header("anthropic-version", "2023-06-01")
                            .json(&payload),
                    );
                    if is_copilot {
                        // GitHub Copilot serves Claude /v1/messages with Bearer auth, not x-api-key.
                        builder = builder
                            .bearer_auth(&key)
                            .header("anthropic-beta", "interleaved-thinking-2025-05-14");
                    } else {
                        builder = builder.header("x-api-key", &key);
                    }
                    builder
                })
                .await?;
                (resp, url)
            }
            ProviderKind::Gemini => {
                let key = api_key.ok_or_else(|| ProviderError::MissingApiKey(self.config.id.clone()))?;
                let url = format!(
                    "{base}/models/{}:streamGenerateContent?alt=sse&key={key}",
                    request.model
                );
                let payload = build_gemini_payload(&request);
                let resp = send_request_with_retry(|| {
                    apply_provider_headers(self.client.post(&url).json(&payload))
                })
                .await?;
                (resp, url)
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            tracing::error!(
                "[llm] HTTP {} provider={} model={} url={}",
                status.as_u16(),
                self.config.id,
                request.model,
                sanitize_url_for_log(&request_url)
            );
            return Err(ProviderError::Api {
                status: status.as_u16(),
                body,
            });
        }

        let kind = effective_kind;
        let bytes_stream = resp.bytes_stream();
        let buffer = String::new();
        let openai_tools: BTreeMap<usize, OpenAiToolAccumulator> = BTreeMap::new();
        let anthropic_tools: BTreeMap<usize, OpenAiToolAccumulator> = BTreeMap::new();
        let responses_tools: BTreeMap<String, OpenAiToolAccumulator> = BTreeMap::new();
        let think_router = ThinkTagRouter::default();

        let parsed_stream = stream::unfold(
            (bytes_stream, buffer, openai_tools, anthropic_tools, responses_tools, think_router),
            move |(mut inner, mut buf, mut oai_tools, mut ant_tools, mut resp_tools, mut think)| async move {
                loop {
                    if let Some(newline_pos) = buf.find('\n') {
                        let line = buf[..newline_pos].trim_end_matches('\r').to_string();
                        buf.drain(..=newline_pos);

                        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
                            continue;
                        };
                        if data.is_empty() {
                            continue;
                        }
                        if data == "[DONE]" {
                            let mut emitted: Vec<Result<StreamDelta, ProviderError>> =
                                think.flush().into_iter().map(Ok).collect();
                            for acc in oai_tools.values() {
                                let args = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                                emitted.push(Ok(StreamDelta::ToolCall {
                                    call_id: acc.id.clone(),
                                    name: acc.name.clone(),
                                    arguments: args,
                                }));
                            }
                            oai_tools.clear();
                            for acc in resp_tools.values() {
                                let args = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                                emitted.push(Ok(StreamDelta::ToolCall {
                                    call_id: acc.id.clone(),
                                    name: acc.name.clone(),
                                    arguments: args,
                                }));
                            }
                            resp_tools.clear();
                            emitted.push(Ok(StreamDelta::Done));
                            return Some((
                                stream::iter(emitted),
                                (inner, buf, oai_tools, ant_tools, resp_tools, think),
                            ));
                        }

                        let Ok(val) = serde_json::from_str::<Value>(data) else {
                            continue;
                        };

                        let mut emitted = Vec::new();
                        match kind {
                            ProviderKind::OpenAiResponses => {
                                emitted.extend(handle_openai_responses_event(&val, &mut resp_tools));
                            }
                            ProviderKind::OpenAiCompatible => {
                                if let Some(err) = extract_sse_error(&val) {
                                    return Some((
                                        stream::iter(vec![Err(err)]),
                                        (inner, buf, oai_tools, ant_tools, resp_tools, think),
                                    ));
                                }
                                if let Some(usage) = val.get("usage").and_then(extract_openai_usage) {
                                    emitted.push(Ok(usage));
                                }
                                if let Some(choice) = val.get("choices").and_then(|c| c.get(0)) {
                                    if let Some(delta) = choice.get("delta") {
                                        if let Some(reasoning) = extract_openai_reasoning(delta) {
                                            emitted.push(Ok(StreamDelta::ReasoningDelta(reasoning)));
                                        }
                                        if let Some(text) = delta.get("content").and_then(Value::as_str) {
                                            if !text.is_empty() {
                                                emitted.extend(think.push(text).into_iter().map(Ok));
                                            }
                                        }
                                        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                                            for call in calls {
                                                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                                let acc = oai_tools.entry(index).or_default();
                                                if let Some(id) = call.get("id").and_then(Value::as_str) {
                                                    acc.id = id.to_string();
                                                }
                                                if let Some(func) = call.get("function") {
                                                    if let Some(name) = func.get("name").and_then(Value::as_str) {
                                                        acc.name.push_str(name);
                                                    }
                                                    if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                                                        acc.args_json.push_str(args);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    let finish_str = choice.get("finish_reason").and_then(Value::as_str);
                                    if matches!(finish_str, Some("tool_calls" | "function_call"))
                                        || (finish_str.is_some() && !oai_tools.is_empty())
                                    {
                                        emitted.extend(think.flush().into_iter().map(Ok));
                                        for acc in oai_tools.values() {
                                            if acc.name.is_empty() {
                                                continue;
                                            }
                                            let args = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                                            let cid = if acc.id.is_empty() {
                                                static OAI_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                                                format!("call_{}", OAI_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                                            } else {
                                                acc.id.clone()
                                            };
                                            emitted.push(Ok(StreamDelta::ToolCall {
                                                call_id: cid,
                                                name: acc.name.clone(),
                                                arguments: args,
                                            }));
                                        }
                                        oai_tools.clear();
                                    }
                                }
                            }
                            ProviderKind::Anthropic => {
                                match val.get("type").and_then(Value::as_str) {
                                    Some("content_block_start") => {
                                        let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                        if let Some(block) = val.get("content_block") {
                                            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                                                let acc = ant_tools.entry(idx).or_default();
                                                acc.id = block.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                                                acc.name = block.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                                            }
                                        }
                                    }
                                    Some("content_block_delta") => {
                                        let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                        if let Some(delta) = val.get("delta") {
                                            match delta.get("type").and_then(Value::as_str) {
                                                Some("text_delta") => {
                                                    if let Some(t) = delta.get("text").and_then(Value::as_str) {
                                                        emitted.push(Ok(StreamDelta::TextDelta(t.to_string())));
                                                    }
                                                }
                                                Some("thinking_delta") => {
                                                    if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                                                        emitted.push(Ok(StreamDelta::ReasoningDelta(t.to_string())));
                                                    }
                                                }
                                                Some("input_json_delta") => {
                                                    if let Some(p) = delta.get("partial_json").and_then(Value::as_str) {
                                                        ant_tools.entry(idx).or_default().args_json.push_str(p);
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    Some("content_block_stop") => {
                                        let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                        if let Some(acc) = ant_tools.remove(&idx) {
                                            let args = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                                            emitted.push(Ok(StreamDelta::ToolCall {
                                                call_id: acc.id,
                                                name: acc.name,
                                                arguments: args,
                                            }));
                                        }
                                    }
                                    Some("message_start") => {
                                        if let Some(usage) = val.pointer("/message/usage").and_then(extract_anthropic_usage) {
                                            emitted.push(Ok(usage));
                                        }
                                    }
                                    Some("message_delta") => {
                                        if let Some(usage) = val.get("usage").and_then(extract_anthropic_usage) {
                                            emitted.push(Ok(usage));
                                        }
                                    }
                                    Some("message_stop") => emitted.push(Ok(StreamDelta::Done)),
                                    _ => {}
                                }
                            }
                            ProviderKind::Gemini => {
                                if let Some(usage) = val.get("usageMetadata").and_then(extract_gemini_usage) {
                                    emitted.push(Ok(usage));
                                }
                                if let Some(parts) = val
                                    .get("candidates")
                                    .and_then(|c| c.get(0))
                                    .and_then(|c| c.get("content"))
                                    .and_then(|c| c.get("parts"))
                                    .and_then(Value::as_array)
                                {
                                    for part in parts {
                                        if let Some(t) = part.get("text").and_then(Value::as_str) {
                                            if !t.is_empty() {
                                                let is_thought = part
                                                    .get("thought")
                                                    .and_then(Value::as_bool)
                                                    .unwrap_or(false);
                                                if is_thought {
                                                    emitted.push(Ok(StreamDelta::ReasoningDelta(t.to_string())));
                                                } else {
                                                    emitted.push(Ok(StreamDelta::TextDelta(t.to_string())));
                                                }
                                            }
                                        }
                                        if let Some(fc) = part.get("functionCall") {
                                            static GEM_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                                            let seq = GEM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            let name = fc.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                                            let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                                            emitted.push(Ok(StreamDelta::ToolCall {
                                                call_id: format!("gem_{name}_{seq}"),
                                                name,
                                                arguments: args,
                                            }));
                                        }
                                    }
                                }
                            }
                        }

                        if !emitted.is_empty() {
                            return Some((
                                stream::iter(emitted),
                                (inner, buf, oai_tools, ant_tools, resp_tools, think),
                            ));
                        }
                        continue;
                    }

                    match inner.next().await {
                        Some(Ok(chunk)) => {
                            buf.push_str(&String::from_utf8_lossy(&chunk));
                        }
                        Some(Err(err)) => {
                            return Some((
                                stream::iter(vec![Err(ProviderError::Http(err.to_string()))]),
                                (inner, buf, oai_tools, ant_tools, resp_tools, think),
                            ));
                        }
                        None => {
                            let mut flushed: Vec<Result<StreamDelta, ProviderError>> =
                                think.flush().into_iter().map(Ok).collect();
                            for acc in oai_tools.values() {
                                if acc.name.is_empty() {
                                    continue;
                                }
                                let args = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                                let cid = if acc.id.is_empty() {
                                    static EOF_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                                    format!("call_eof_{}", EOF_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                                } else {
                                    acc.id.clone()
                                };
                                flushed.push(Ok(StreamDelta::ToolCall {
                                    call_id: cid,
                                    name: acc.name.clone(),
                                    arguments: args,
                                }));
                            }
                            oai_tools.clear();
                            for acc in resp_tools.values() {
                                if acc.name.is_empty() {
                                    continue;
                                }
                                let args = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                                flushed.push(Ok(StreamDelta::ToolCall {
                                    call_id: acc.id.clone(),
                                    name: acc.name.clone(),
                                    arguments: args,
                                }));
                            }
                            resp_tools.clear();
                            for acc in ant_tools.values() {
                                if acc.name.is_empty() {
                                    continue;
                                }
                                let args = serde_json::from_str(&acc.args_json).unwrap_or_else(|_| json!({}));
                                flushed.push(Ok(StreamDelta::ToolCall {
                                    call_id: acc.id.clone(),
                                    name: acc.name.clone(),
                                    arguments: args,
                                }));
                            }
                            ant_tools.clear();
                            if !flushed.is_empty() {
                                return Some((
                                    stream::iter(flushed),
                                    (inner, buf, oai_tools, ant_tools, resp_tools, think),
                                ));
                            }
                            return None;
                        }
                    }
                }
            },
        )
        .flatten();

        Ok(Box::pin(parsed_stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn parses_openai_streaming_text_and_tool_calls() {
        let lines = vec![
            r#"data: {"choices":[{"delta":{"content":"Let me check "}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Cargo.toml\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            "data: [DONE]",
        ];

        let parsed = parse_openai_sse_lines(&lines);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], StreamDelta::TextDelta("Let me check ".to_string()));
        assert_eq!(
            parsed[1],
            StreamDelta::ToolCall {
                call_id: "call_1".to_string(),
                name: "read_file".to_string(),
                arguments: json!({ "path": "Cargo.toml" }),
            }
        );
        assert_eq!(parsed[2], StreamDelta::Done);
    }

    #[test]
    fn builds_payloads_for_openai_anthropic_and_gemini() {
        let req = CompletionRequest {
            model: "test-model".to_string(),
            system_prompt: "You are OnethyCode.".to_string(),
            messages: vec![Message {
                id: "m1".to_string(),
                session_id: "s1".to_string(),
                role: MessageRole::User,
                parts: vec![ContentPart::Text {
                    text: "Inspect Cargo.toml".to_string(),
                }],
                created_at: Utc::now(),
            }],
            tools: vec![ToolDefinition {
                name: "read_file".to_string(),
                description: "Read file".to_string(),
                input_schema: json!({"type":"object"}),
                requires_approval: false,
            }],
            reasoning_effort: None,
            supports_reasoning: false,
        };

        let openai = build_openai_payload(&req);
        assert_eq!(openai["messages"][0]["role"], "system");
        assert_eq!(openai["tools"][0]["function"]["name"], "read_file");

        let anthropic = build_anthropic_payload(&req);
        assert_eq!(anthropic["system"][0]["text"], "You are OnethyCode.");
        assert_eq!(anthropic["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(anthropic["tools"][0]["name"], "read_file");
        assert_eq!(anthropic["tools"][0]["cache_control"]["type"], "ephemeral");

        let gemini = build_gemini_payload(&req);
        assert_eq!(gemini["systemInstruction"]["parts"][0]["text"], "You are OnethyCode.");
        assert_eq!(gemini["tools"][0]["functionDeclarations"][0]["name"], "read_file");
    }

    #[test]
    fn builds_multimodal_image_payloads_for_all_providers() {
        let req = CompletionRequest {
            model: "test-vision".to_string(),
            system_prompt: "Describe image".to_string(),
            messages: vec![Message {
                id: "m1".to_string(),
                session_id: "s1".to_string(),
                role: MessageRole::User,
                parts: vec![
                    ContentPart::Text {
                        text: "What is this?".to_string(),
                    },
                    ContentPart::Image {
                        mime_type: "image/png".to_string(),
                        data_base64: "iVBORw0KGgo=".to_string(),
                    },
                ],
                created_at: Utc::now(),
            }],
            tools: Vec::new(),
            reasoning_effort: None,
            supports_reasoning: false,
        };

        let openai = build_openai_payload(&req);
        assert_eq!(openai["messages"][1]["content"][1]["type"], "image_url");
        assert_eq!(
            openai["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );

        let anthropic = build_anthropic_payload(&req);
        assert_eq!(anthropic["messages"][0]["content"][1]["type"], "image");
        assert_eq!(
            anthropic["messages"][0]["content"][1]["source"]["media_type"],
            "image/png"
        );

        let gemini = build_gemini_payload(&req);
        assert_eq!(
            gemini["contents"][0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
    }

    #[test]
    fn openrouter_headers_and_null_content_with_tool_calls() {
        let or_headers = provider_extra_headers("openrouter", "https://openrouter.ai/api/v1");
        assert!(or_headers.contains(&("HTTP-Referer", "https://onethycode.dev/")));
        assert!(or_headers.contains(&("X-Title", "OnethyCode")));
        assert!(or_headers.contains(&("User-Agent", "OnethyCode/2.3.0")));

        let req = CompletionRequest {
            model: "openrouter/free".to_string(),
            system_prompt: "You are OnethyCode.".to_string(),
            messages: vec![Message {
                id: "m_asst".to_string(),
                session_id: "s1".to_string(),
                role: MessageRole::Assistant,
                parts: vec![ContentPart::ToolUse {
                    call_id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    input: json!({ "path": "Cargo.toml" }),
                }],
                created_at: Utc::now(),
            }],
            tools: Vec::new(),
            reasoning_effort: None,
            supports_reasoning: false,
        };
        let payload = build_openai_payload(&req);
        assert!(payload["messages"][1]["content"].is_null());
        assert_eq!(payload["messages"][1]["tool_calls"][0]["id"], "call_1");
    }

    #[test]
    fn parses_openrouter_reasoning_details_and_stream_errors() {
        let lines = vec![
            r#"data: {"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"Thinking... "}]}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"Done"}}]}"#,
            "data: [DONE]",
        ];
        let parsed = parse_openai_sse_lines(&lines);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], StreamDelta::ReasoningDelta("Thinking... ".to_string()));
        assert_eq!(parsed[1], StreamDelta::TextDelta("Done".to_string()));
        assert_eq!(parsed[2], StreamDelta::Done);

        let err_val = json!({
            "error": {
                "code": 429,
                "message": "Provider returned error",
                "metadata": { "raw": "Rate limit exceeded: free-models-per-min" }
            }
        });
        let err = extract_sse_error(&err_val).expect("should detect SSE error");
        match err {
            ProviderError::Api { status, body } => {
                assert_eq!(status, 429);
                assert!(body.contains("Rate limit exceeded"));
            }
            other => panic!("expected ProviderError::Api, got {other:?}"),
        }
    }

    #[test]
    fn builds_and_parses_openai_responses_payload_and_stream() {
        let req = CompletionRequest {
            model: "gpt-5-codex".to_string(),
            system_prompt: "You are OnethyCode.".to_string(),
            messages: vec![
                Message {
                    id: "m1".to_string(),
                    session_id: "s1".to_string(),
                    role: MessageRole::User,
                    parts: vec![
                        ContentPart::Text {
                            text: "Inspect this".to_string(),
                        },
                        ContentPart::Image {
                            mime_type: "image/png".to_string(),
                            data_base64: "AQID".to_string(),
                        },
                    ],
                    created_at: Utc::now(),
                },
                Message {
                    id: "m2".to_string(),
                    session_id: "s1".to_string(),
                    role: MessageRole::Assistant,
                    parts: vec![
                        ContentPart::Text {
                            text: "Reading...".to_string(),
                        },
                        ContentPart::ToolUse {
                            call_id: "call_r1".to_string(),
                            name: "read_file".to_string(),
                            input: json!({ "path": "Cargo.toml" }),
                        },
                    ],
                    created_at: Utc::now(),
                },
                Message {
                    id: "m3".to_string(),
                    session_id: "s1".to_string(),
                    role: MessageRole::Tool,
                    parts: vec![ContentPart::ToolResult {
                        call_id: "call_r1".to_string(),
                        name: "read_file".to_string(),
                        output: "[package]".to_string(),
                        is_error: false,
                    }],
                    created_at: Utc::now(),
                },
            ],
            tools: vec![ToolDefinition {
                name: "read_file".to_string(),
                description: "Read file".to_string(),
                input_schema: json!({ "type": "object" }),
                requires_approval: false,
            }],
            reasoning_effort: None,
            supports_reasoning: false,
        };

        let payload = build_openai_responses_payload(&req);
        assert_eq!(payload["instructions"], "You are OnethyCode.");
        assert_eq!(payload["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(payload["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(payload["input"][1]["content"][0]["type"], "output_text");
        assert_eq!(payload["input"][2]["type"], "function_call");
        assert_eq!(payload["input"][3]["type"], "function_call_output");
        assert_eq!(payload["tools"][0]["name"], "read_file");

        let lines = vec![
            r#"data: {"type":"response.reasoning_summary_text.delta","delta":"Plan: "}"#,
            r#"data: {"type":"response.output_text.delta","delta":"OK "}"#,
            r#"data: {"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","call_id":"call_42","name":"glob","arguments":""}}"#,
            r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"pattern\":"}"#,
            r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"*.rs\"}"}"#,
            r#"data: {"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"pattern\":\"*.rs\"}"}"#,
            r#"data: {"type":"response.completed"}"#,
        ];
        let parsed = parse_openai_responses_sse_lines(&lines);
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0], StreamDelta::ReasoningDelta("Plan: ".to_string()));
        assert_eq!(parsed[1], StreamDelta::TextDelta("OK ".to_string()));
        assert_eq!(
            parsed[2],
            StreamDelta::ToolCall {
                call_id: "call_42".to_string(),
                name: "glob".to_string(),
                arguments: json!({ "pattern": "*.rs" }),
            }
        );
        assert_eq!(parsed[3], StreamDelta::Done);
    }

    #[tokio::test]
    async fn format_reqwest_error_includes_underlying_cause() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let provider = ConfiguredProvider::new(ProviderConfig {
            id: "test".to_string(),
            label: "Test".to_string(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            api_key: None,
            api_key_env: None,
            default_model: "test-model".to_string(),
            enabled: true,
        });
        let err = provider
            .client
            .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .send()
            .await
            .expect_err("expected connect refused");
        let msg = format_reqwest_error(&err);
        assert!(msg.contains(':'), "expected cause chain in formatted error: {msg}");
        assert!(msg.len() > err.to_string().len(), "expected source details appended: {msg}");
    }

    #[test]
    fn routes_think_tags_and_builds_reasoning_payloads() {
        let mut router = ThinkTagRouter::default();
        let mut all = Vec::new();
        for chunk in ["<thi", "nk>plan A", "</th", "ink>answer"] {
            all.extend(router.push(chunk));
        }
        all.extend(router.flush());
        assert_eq!(
            all,
            vec![
                StreamDelta::ReasoningDelta("plan A".to_string()),
                StreamDelta::TextDelta("answer".to_string()),
            ]
        );

        let req = CompletionRequest {
            model: "test-think".to_string(),
            system_prompt: "sys".to_string(),
            messages: vec![],
            tools: vec![],
            reasoning_effort: Some("high".to_string()),
            supports_reasoning: true,
        };
        let or_payload = build_openai_payload_for(&req, "openrouter", "https://openrouter.ai/api/v1");
        assert_eq!(or_payload["reasoning"]["effort"], "high");
        assert_eq!(or_payload["reasoning"]["exclude"], false);
        assert_eq!(or_payload["include_reasoning"], true);

        let resp_payload = build_openai_responses_payload(&req);
        assert_eq!(resp_payload["reasoning"]["summary"], "auto");
        assert_eq!(resp_payload["reasoning"]["effort"], "high");

        let ant_payload = build_anthropic_payload(&req);
        assert_eq!(ant_payload["thinking"]["type"], "enabled");
        assert_eq!(ant_payload["thinking"]["budget_tokens"], 16_384);
        assert_eq!(ant_payload["system"][0]["cache_control"]["type"], "ephemeral");

        let gem_payload = build_gemini_payload(&req);
        assert_eq!(gem_payload["generationConfig"]["thinkingConfig"]["includeThoughts"], true);
        assert_eq!(gem_payload["generationConfig"]["thinkingConfig"]["thinkingBudget"], 16_384);

        let summary_delta = json!({
            "reasoning_details": [{ "type": "reasoning.summary", "summary": "Summary step" }]
        });
        assert_eq!(
            extract_openai_reasoning(&summary_delta),
            Some("Summary step".to_string())
        );

        let resp_events = vec![r#"data: {"type":"response.reasoning.delta","delta":"Step 1"}"#];
        assert_eq!(
            parse_openai_responses_sse_lines(&resp_events),
            vec![StreamDelta::ReasoningDelta("Step 1".to_string())]
        );
    }

    #[test]
    fn handles_openai_codex_jwt_and_github_copilot_headers() {
        use base64::Engine;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            json!({
                "exp": 1_700_000_000i64,
                "https://api.openai.com/auth": {
                    "chatgpt_account_id": "acct_123"
                }
            })
            .to_string(),
        );
        let jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload}.sig");
        assert!(is_jwt_token(&jwt));
        assert!(!is_jwt_token("sk-proj-123456"));
        assert_eq!(
            extract_chatgpt_account_id(&jwt).as_deref(),
            Some("acct_123")
        );
        assert!(is_jwt_expired(&jwt, 1_800_000_000));
        assert!(!is_jwt_expired(&jwt, 1_600_000_000));

        let req = CompletionRequest {
            model: "gpt-5.6-sol".to_string(),
            system_prompt: "sys".to_string(),
            messages: vec![],
            tools: vec![],
            reasoning_effort: Some("low".to_string()),
            supports_reasoning: true,
        };
        let codex_body = build_openai_responses_payload_for(&req, true);
        assert_eq!(codex_body["store"], false);
        assert_eq!(codex_body["instructions"], "sys");
        assert!(codex_body.get("max_output_tokens").is_none());

        let cp_headers = provider_extra_headers("github-copilot", "https://api.githubcopilot.com");
        assert!(cp_headers.contains(&("Openai-Intent", "conversation-edits")));
        assert!(cp_headers.contains(&("X-GitHub-Api-Version", "2026-08-01")));
        assert!(cp_headers.contains(&("X-Interaction-Type", "conversation-agent")));

        let codex_headers =
            provider_extra_headers("openai", "https://chatgpt.com/backend-api/codex");
        assert!(codex_headers.contains(&("originator", "opencode")));
        assert!(codex_headers.contains(&("x-codex-beta-features", "remote_compaction_v2")));

        // Codex model allowlist matches legacy openai.ts
        assert!(is_codex_compatible_model("gpt-5.6-sol"));
        assert!(is_codex_compatible_model("gpt-6-luna"));
        assert!(is_codex_compatible_model("gpt-6.3-astra"));
        assert!(!is_codex_compatible_model("gpt-5.6"));
        assert!(!is_codex_compatible_model("gpt-5.5"));
        assert!(!is_codex_compatible_model("gpt-5.5-pro"));
        assert!(!is_codex_compatible_model("gpt-6-luna-healthcare"));
        assert!(!is_codex_compatible_model("gpt-5.4-mini"));
        assert!(!is_codex_compatible_model("chat-latest"));
        assert!(!is_codex_compatible_model("omni-moderation-latest"));
        assert!(is_codex_compatible_image_model("gpt-image-2"));
        assert!(!is_codex_compatible_image_model("gpt-image-2.5-flare"));
        assert_eq!(
            sanitize_url_for_log("https://generativelanguage.googleapis.com/v1beta/models/g:stream?alt=sse&key=SECRET"),
            "https://generativelanguage.googleapis.com/v1beta/models/g:stream"
        );

        assert_eq!(
            extract_openai_usage(&json!({
                "prompt_tokens": 1200,
                "completion_tokens": 300,
                "prompt_tokens_details": { "cached_tokens": 900 },
                "completion_tokens_details": { "reasoning_tokens": 120 }
            })),
            Some(StreamDelta::Usage {
                input_tokens: 1200,
                output_tokens: 300,
                reasoning_tokens: 120,
                cache_read_tokens: 900,
                cache_write_tokens: 0,
            })
        );
        assert_eq!(
            extract_responses_usage(&json!({
                "input_tokens": 2000,
                "output_tokens": 400,
                "input_tokens_details": { "cached_tokens": 1500 },
                "output_tokens_details": { "reasoning_tokens": 200 }
            })),
            Some(StreamDelta::Usage {
                input_tokens: 2000,
                output_tokens: 400,
                reasoning_tokens: 200,
                cache_read_tokens: 1500,
                cache_write_tokens: 0,
            })
        );
        assert_eq!(
            extract_anthropic_usage(&json!({
                "input_tokens": 500,
                "output_tokens": 100,
                "cache_read_input_tokens": 400,
                "cache_creation_input_tokens": 50
            })),
            Some(StreamDelta::Usage {
                input_tokens: 500,
                output_tokens: 100,
                reasoning_tokens: 0,
                cache_read_tokens: 400,
                cache_write_tokens: 50,
            })
        );
        assert_eq!(
            extract_gemini_usage(&json!({
                "promptTokenCount": 800,
                "candidatesTokenCount": 150,
                "cachedContentTokenCount": 600,
                "thoughtsTokenCount": 40
            })),
            Some(StreamDelta::Usage {
                input_tokens: 800,
                output_tokens: 150,
                reasoning_tokens: 40,
                cache_read_tokens: 600,
                cache_write_tokens: 0,
            })
        );
    }
}
