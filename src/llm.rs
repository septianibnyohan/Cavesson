//! Model routing & inference policy (PRD §5): OpenAI-compatible and
//! Anthropic-compatible adapters, SSE streaming, tool-call accumulation,
//! retry with exponential backoff + jitter, fallback triggers and budget caps.

use crate::config::{BudgetConfig, ProviderConfig, ProviderKind, RetryConfig};
use crate::error::HarnessError;
use crate::security::SecretRedactor;
use crate::tools::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON string accumulated from streaming fragments.
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn system(c: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: Some(c.into()),
            tool_calls: vec![],
            tool_call_id: None,
        }
    }
    pub fn user(c: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: Some(c.into()),
            tool_calls: vec![],
            tool_call_id: None,
        }
    }
    pub fn assistant(c: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: c,
            tool_calls,
            tool_call_id: None,
        }
    }
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: Some(content.into()),
            tool_calls: vec![],
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDef>,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LlmResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub ttft_provider_ms: Option<u64>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    /// Redacted raw provider payload (for traces / replay).
    #[serde(default)]
    pub raw: Value,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmErrorKind {
    RateLimited,
    ServerError,
    Timeout,
    Connection,
    StreamReset,
    BadRequest,
    Auth,
    Cancelled,
    Budget,
    Other,
}

#[derive(Debug, Clone)]
pub struct LlmError {
    pub kind: LlmErrorKind,
    pub status: Option<u16>,
    pub message: String,
}

impl LlmError {
    pub fn new(kind: LlmErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            status: None,
            message: message.into(),
        }
    }
    pub fn status(status: u16, message: impl Into<String>) -> Self {
        let kind = match status {
            408 | 504 => LlmErrorKind::Timeout,
            429 => LlmErrorKind::RateLimited,
            500..=599 => LlmErrorKind::ServerError,
            400 | 404 | 409 | 422 => LlmErrorKind::BadRequest,
            401 | 403 => LlmErrorKind::Auth,
            _ => LlmErrorKind::Other,
        };
        Self {
            kind,
            status: Some(status),
            message: message.into(),
        }
    }

    /// Whether the router should retry the same provider.
    pub fn retryable(&self) -> bool {
        matches!(
            self.kind,
            LlmErrorKind::RateLimited
                | LlmErrorKind::ServerError
                | LlmErrorKind::Timeout
                | LlmErrorKind::Connection
                | LlmErrorKind::StreamReset
        )
    }

    /// Whether the router should fall back to the secondary provider.
    /// Schema/validation 400s never trigger fallback (PRD §5).
    pub fn fallback_trigger(&self) -> bool {
        matches!(
            self.kind,
            LlmErrorKind::RateLimited
                | LlmErrorKind::ServerError
                | LlmErrorKind::Timeout
                | LlmErrorKind::Connection
                | LlmErrorKind::StreamReset
        )
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(s) => write!(
                f,
                "llm error ({:?}, HTTP {}): {}",
                self.kind, s, self.message
            ),
            None => write!(f, "llm error ({:?}): {}", self.kind, self.message),
        }
    }
}

impl From<LlmError> for HarnessError {
    fn from(e: LlmError) -> Self {
        match e.kind {
            LlmErrorKind::Cancelled => HarnessError::Cancelled(e.message),
            LlmErrorKind::Budget => HarnessError::Budget(e.message),
            _ => HarnessError::Fatal(e.message),
        }
    }
}

pub type TextCallback<'a> = &'a (dyn Fn(&str) + Send + Sync);

pub trait LlmProvider: Send + Sync {
    fn kind(&self) -> &'static str;
    fn model(&self) -> &str;
    fn price_per_1k(&self) -> (f64, f64);
    fn complete<'a>(
        &'a self,
        req: &'a LlmRequest,
        cancel: &'a CancellationToken,
        on_text: TextCallback<'a>,
    ) -> BoxFuture<'a, std::result::Result<LlmResponse, LlmError>>;
}

// ---------------------------------------------------------------------------
// SSE helper
// ---------------------------------------------------------------------------

struct SseDecoder {
    buf: String,
}

impl SseDecoder {
    fn new() -> Self {
        Self { buf: String::new() }
    }
    /// Feed bytes; returns complete SSE `data:` payloads.
    fn push(&mut self, chunk: &str) -> Vec<String> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        loop {
            // Events are separated by a blank line. Tolerate \r\n.
            let sep = self
                .buf
                .find("\n\n")
                .map(|i| (i, 2))
                .or_else(|| self.buf.find("\r\n\r\n").map(|i| (i, 4)));
            let Some((idx, slen)) = sep else { break };
            let event = self.buf[..idx].to_string();
            self.buf.drain(..idx + slen);
            let mut data_lines = Vec::new();
            for line in event.lines() {
                let line = line.trim_end_matches('\r');
                if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start().to_string());
                }
            }
            if !data_lines.is_empty() {
                out.push(data_lines.join("\n"));
            }
        }
        out
    }
}

async fn read_sse(
    resp: &mut reqwest::Response,
    idle_timeout: Duration,
    cancel: &CancellationToken,
    mut on_data: impl FnMut(&str) -> std::result::Result<bool, LlmError>,
) -> std::result::Result<(), LlmError> {
    let mut dec = SseDecoder::new();
    loop {
        if cancel.is_cancelled() {
            return Err(LlmError::new(
                LlmErrorKind::Cancelled,
                "cancelled while streaming",
            ));
        }
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(LlmError::new(LlmErrorKind::Cancelled, "cancelled while streaming")),
            r = tokio::time::timeout(idle_timeout, resp.chunk()) => match r {
                Err(_) => return Err(LlmError::new(LlmErrorKind::StreamReset, format!("stream idle timeout after {:?}", idle_timeout))),
                Ok(Err(e)) => {
                    let kind = if e.is_timeout() { LlmErrorKind::Timeout } else { LlmErrorKind::StreamReset };
                    return Err(LlmError::new(kind, format!("stream error: {}", e)));
                }
                Ok(Ok(None)) => break,
                Ok(Ok(Some(b))) => b,
            }
        };
        let text = String::from_utf8_lossy(&chunk);
        for payload in dec.push(&text) {
            if on_data(&payload)? {
                return Ok(());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// OpenAI-compatible adapter
// ---------------------------------------------------------------------------

pub struct OpenAiProvider {
    cfg: ProviderConfig,
    api_key: Option<String>,
    client: reqwest::Client,
    idle_timeout: Duration,
}

impl OpenAiProvider {
    pub fn new(
        cfg: ProviderConfig,
        api_key: Option<String>,
        request_timeout: Duration,
        idle_timeout: Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(request_timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            cfg,
            api_key,
            client,
            idle_timeout,
        }
    }

    fn endpoint(&self) -> String {
        format!(
            "{}/chat/completions",
            self.cfg.base_url.trim_end_matches('/')
        )
    }
}

fn openai_messages(messages: &[ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| match m.role {
            Role::System => {
                json!({"role": "system", "content": m.content.clone().unwrap_or_default()})
            }
            Role::User => json!({"role": "user", "content": m.content.clone().unwrap_or_default()}),
            Role::Assistant => {
                if m.tool_calls.is_empty() {
                    json!({"role": "assistant", "content": m.content.clone().unwrap_or_default()})
                } else {
                    json!({
                        "role": "assistant",
                        "content": m.content,
                        "tool_calls": m.tool_calls.iter().map(|tc| json!({
                            "id": tc.id,
                            "type": "function",
                            "function": {"name": tc.name, "arguments": tc.arguments}
                        })).collect::<Vec<_>>()
                    })
                }
            }
            Role::Tool => json!({
                "role": "tool",
                "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
                "content": m.content.clone().unwrap_or_default()
            }),
        })
        .collect()
}

impl LlmProvider for OpenAiProvider {
    fn kind(&self) -> &'static str {
        "openai"
    }
    fn model(&self) -> &str {
        &self.cfg.model
    }
    fn price_per_1k(&self) -> (f64, f64) {
        (self.cfg.price_input_per_1k, self.cfg.price_output_per_1k)
    }

    fn complete<'a>(
        &'a self,
        req: &'a LlmRequest,
        cancel: &'a CancellationToken,
        on_text: TextCallback<'a>,
    ) -> BoxFuture<'a, std::result::Result<LlmResponse, LlmError>> {
        Box::pin(async move {
            let key = self.api_key.clone().ok_or_else(|| {
                LlmError::new(
                    LlmErrorKind::Auth,
                    format!(
                        "missing API key: set environment variable {}",
                        self.cfg.api_key_env
                    ),
                )
            })?;
            let mut body = json!({
                "model": if req.model.is_empty() { self.cfg.model.clone() } else { req.model.clone() },
                "messages": openai_messages(&req.messages),
                "stream": true,
                "stream_options": {"include_usage": true},
            });
            if !req.tools.is_empty() {
                body["tools"] = Value::Array(
                    req.tools
                        .iter()
                        .map(|t| {
                            json!({
                                "type": "function",
                                "function": {"name": t.name, "description": t.description, "parameters": t.parameters}
                            })
                        })
                        .collect(),
                );
            }
            if let Some(m) = req.max_output_tokens.or(self.cfg.max_output_tokens) {
                body["max_tokens"] = json!(m);
            }
            if let Some(t) = req.temperature {
                body["temperature"] = json!(t);
            }

            let started = Instant::now();
            let mut resp = self
                .client
                .post(self.endpoint())
                .bearer_auth(&key)
                .header("content-type", "application/json")
                .json(&body)
                .send()
                .await
                .map_err(map_reqwest_err)?;

            let status = resp.status();
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(LlmError::status(
                    status.as_u16(),
                    format!(
                        "provider returned {}: {}",
                        status,
                        text.chars().take(500).collect::<String>()
                    ),
                ));
            }

            let mut text = String::new();
            let mut calls: Vec<(String, String, String)> = Vec::new(); // id, name, args
            let mut finish_reason = None;
            let mut input_tokens = 0u32;
            let mut output_tokens = 0u32;
            let mut ttft: Option<u64> = None;
            let mut raw_events: Vec<Value> = Vec::new();

            read_sse(&mut resp, self.idle_timeout, cancel, |data| {
                if data.trim() == "[DONE]" {
                    return Ok(true);
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else {
                    return Ok(false);
                };
                if raw_events.len() < 500 {
                    raw_events.push(v.clone());
                }
                if let Some(usage) = v.get("usage").filter(|u| !u.is_null()) {
                    input_tokens = usage
                        .get("prompt_tokens")
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0) as u32;
                    output_tokens = usage
                        .get("completion_tokens")
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0) as u32;
                }
                if let Some(choices) = v.get("choices").and_then(|c| c.as_array()) {
                    for ch in choices {
                        if let Some(fr) = ch.get("finish_reason").and_then(|f| f.as_str()) {
                            finish_reason = Some(fr.to_string());
                        }
                        if let Some(delta) = ch.get("delta") {
                            if let Some(t) = delta.get("content").and_then(|c| c.as_str()) {
                                if !t.is_empty() {
                                    if ttft.is_none() {
                                        ttft = Some(started.elapsed().as_millis() as u64);
                                    }
                                    text.push_str(t);
                                    on_text(t);
                                }
                            }
                            if let Some(tcs) = delta.get("tool_calls").and_then(|t| t.as_array()) {
                                if ttft.is_none() {
                                    ttft = Some(started.elapsed().as_millis() as u64);
                                }
                                for tc in tcs {
                                    let idx = tc.get("index").and_then(|i| i.as_u64()).unwrap_or(0)
                                        as usize;
                                    while calls.len() <= idx {
                                        calls.push((String::new(), String::new(), String::new()));
                                    }
                                    if let Some(id) = tc.get("id").and_then(|i| i.as_str()) {
                                        calls[idx].0 = id.to_string();
                                    }
                                    if let Some(f) = tc.get("function") {
                                        if let Some(n) = f.get("name").and_then(|n| n.as_str()) {
                                            calls[idx].1.push_str(n);
                                        }
                                        if let Some(a) = f.get("arguments").and_then(|a| a.as_str())
                                        {
                                            calls[idx].2.push_str(a);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(false)
            })
            .await?;

            let tool_calls = calls
                .into_iter()
                .enumerate()
                .filter(|(_, (_, name, _))| !name.is_empty())
                .map(|(i, (id, name, args))| ToolCall {
                    id: if id.is_empty() {
                        format!("call_{}", i)
                    } else {
                        id
                    },
                    name,
                    arguments: if args.is_empty() {
                        "{}".to_string()
                    } else {
                        args
                    },
                })
                .collect();

            Ok(LlmResponse {
                text,
                tool_calls,
                finish_reason,
                input_tokens,
                output_tokens,
                ttft_provider_ms: ttft,
                provider: format!("openai:{}", self.cfg.model),
                model: self.cfg.model.clone(),
                raw: json!({"events": raw_events}),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Anthropic-compatible adapter
// ---------------------------------------------------------------------------

pub struct AnthropicProvider {
    cfg: ProviderConfig,
    api_key: Option<String>,
    client: reqwest::Client,
    idle_timeout: Duration,
}

impl AnthropicProvider {
    pub fn new(
        cfg: ProviderConfig,
        api_key: Option<String>,
        request_timeout: Duration,
        idle_timeout: Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(request_timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            cfg,
            api_key,
            client,
            idle_timeout,
        }
    }

    fn endpoint(&self) -> String {
        format!("{}/v1/messages", self.cfg.base_url.trim_end_matches('/'))
    }
}

fn anthropic_messages(messages: &[ChatMessage]) -> (Option<String>, Vec<Value>) {
    let mut system: Option<String> = None;
    let mut out: Vec<Value> = Vec::new();
    for m in messages {
        match m.role {
            Role::System => {
                system = Some(match system {
                    Some(s) => format!("{}\n\n{}", s, m.content.clone().unwrap_or_default()),
                    None => m.content.clone().unwrap_or_default(),
                });
            }
            Role::User => {
                out.push(json!({"role": "user", "content": m.content.clone().unwrap_or_default()}))
            }
            Role::Assistant => {
                if m.tool_calls.is_empty() {
                    out.push(json!({"role": "assistant", "content": m.content.clone().unwrap_or_default()}));
                } else {
                    let mut blocks: Vec<Value> = Vec::new();
                    if let Some(t) = &m.content {
                        if !t.is_empty() {
                            blocks.push(json!({"type": "text", "text": t}));
                        }
                    }
                    for tc in &m.tool_calls {
                        let input: Value =
                            serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                        blocks.push(json!({"type": "tool_use", "id": tc.id, "name": tc.name, "input": input}));
                    }
                    out.push(json!({"role": "assistant", "content": blocks}));
                }
            }
            Role::Tool => {
                // Tool results are user-role content blocks.
                out.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                        "content": m.content.clone().unwrap_or_default()
                    }]
                }));
            }
        }
    }
    (system, out)
}

impl LlmProvider for AnthropicProvider {
    fn kind(&self) -> &'static str {
        "anthropic"
    }
    fn model(&self) -> &str {
        &self.cfg.model
    }
    fn price_per_1k(&self) -> (f64, f64) {
        (self.cfg.price_input_per_1k, self.cfg.price_output_per_1k)
    }

    fn complete<'a>(
        &'a self,
        req: &'a LlmRequest,
        cancel: &'a CancellationToken,
        on_text: TextCallback<'a>,
    ) -> BoxFuture<'a, std::result::Result<LlmResponse, LlmError>> {
        Box::pin(async move {
            let key = self.api_key.clone().ok_or_else(|| {
                LlmError::new(
                    LlmErrorKind::Auth,
                    format!(
                        "missing API key: set environment variable {}",
                        self.cfg.api_key_env
                    ),
                )
            })?;
            let (system, messages) = anthropic_messages(&req.messages);
            let mut body = json!({
                "model": if req.model.is_empty() { self.cfg.model.clone() } else { req.model.clone() },
                "max_tokens": req.max_output_tokens.or(self.cfg.max_output_tokens).unwrap_or(4096),
                "messages": messages,
                "stream": true,
            });
            if let Some(s) = system {
                body["system"] = json!(s);
            }
            if !req.tools.is_empty() {
                body["tools"] = Value::Array(
                    req.tools
                        .iter()
                        .map(|t| {
                            json!({"name": t.name, "description": t.description, "input_schema": t.parameters})
                        })
                        .collect(),
                );
            }

            let started = Instant::now();
            let mut resp = self
                .client
                .post(self.endpoint())
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json")
                .json(&body)
                .send()
                .await
                .map_err(map_reqwest_err)?;

            let status = resp.status();
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(LlmError::status(
                    status.as_u16(),
                    format!(
                        "provider returned {}: {}",
                        status,
                        text.chars().take(500).collect::<String>()
                    ),
                ));
            }

            let mut text = String::new();
            // index -> (id, name, partial json)
            let mut calls: Vec<(String, String, String)> = Vec::new();
            let mut finish_reason = None;
            let mut input_tokens = 0u32;
            let mut output_tokens = 0u32;
            let mut ttft: Option<u64> = None;
            let mut raw_events: Vec<Value> = Vec::new();

            read_sse(&mut resp, self.idle_timeout, cancel, |data| {
                let Ok(v) = serde_json::from_str::<Value>(data) else {
                    return Ok(false);
                };
                if raw_events.len() < 500 {
                    raw_events.push(v.clone());
                }
                match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                    "message_start" => {
                        if let Some(it) = v
                            .get("message")
                            .and_then(|m| m.get("usage"))
                            .and_then(|u| u.get("input_tokens"))
                            .and_then(|x| x.as_u64())
                        {
                            input_tokens = it as u32;
                        }
                    }
                    "content_block_start" => {
                        let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                        if let Some(cb) = v.get("content_block") {
                            if cb.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                                while calls.len() <= idx {
                                    calls.push((String::new(), String::new(), String::new()));
                                }
                                calls[idx] = (
                                    cb.get("id")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    cb.get("name")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    String::new(),
                                );
                            }
                        }
                    }
                    "content_block_delta" => {
                        let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                        if let Some(d) = v.get("delta") {
                            match d.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                                "text_delta" => {
                                    if let Some(t) = d.get("text").and_then(|x| x.as_str()) {
                                        if ttft.is_none() {
                                            ttft = Some(started.elapsed().as_millis() as u64);
                                        }
                                        text.push_str(t);
                                        on_text(t);
                                    }
                                }
                                "input_json_delta" => {
                                    if ttft.is_none() {
                                        ttft = Some(started.elapsed().as_millis() as u64);
                                    }
                                    while calls.len() <= idx {
                                        calls.push((String::new(), String::new(), String::new()));
                                    }
                                    if let Some(p) = d.get("partial_json").and_then(|x| x.as_str())
                                    {
                                        calls[idx].2.push_str(p);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    "message_delta" => {
                        if let Some(sr) = v
                            .get("delta")
                            .and_then(|d| d.get("stop_reason"))
                            .and_then(|x| x.as_str())
                        {
                            finish_reason = Some(sr.to_string());
                        }
                        if let Some(ot) = v
                            .get("usage")
                            .and_then(|u| u.get("output_tokens"))
                            .and_then(|x| x.as_u64())
                        {
                            output_tokens = ot as u32;
                        }
                    }
                    "message_stop" => return Ok(true),
                    "error" => {
                        let msg = v
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(|m| m.as_str())
                            .unwrap_or("stream error");
                        return Err(LlmError::new(LlmErrorKind::StreamReset, msg.to_string()));
                    }
                    _ => {}
                }
                Ok(false)
            })
            .await?;

            let tool_calls = calls
                .into_iter()
                .enumerate()
                .filter(|(_, (_, name, _))| !name.is_empty())
                .map(|(i, (id, name, args))| ToolCall {
                    id: if id.is_empty() {
                        format!("toolu_{}", i)
                    } else {
                        id
                    },
                    name,
                    arguments: if args.is_empty() {
                        "{}".to_string()
                    } else {
                        args
                    },
                })
                .collect();

            Ok(LlmResponse {
                text,
                tool_calls,
                finish_reason,
                input_tokens,
                output_tokens,
                ttft_provider_ms: ttft,
                provider: format!("anthropic:{}", self.cfg.model),
                model: self.cfg.model.clone(),
                raw: json!({"events": raw_events}),
            })
        })
    }
}

fn map_reqwest_err(e: reqwest::Error) -> LlmError {
    if e.is_timeout() {
        LlmError::new(LlmErrorKind::Timeout, format!("request timeout: {}", e))
    } else if e.is_connect() {
        LlmError::new(LlmErrorKind::Connection, format!("connection error: {}", e))
    } else {
        LlmError::new(LlmErrorKind::Connection, format!("http error: {}", e))
    }
}

// ---------------------------------------------------------------------------
// Mock provider (offline, deterministic)
// ---------------------------------------------------------------------------

/// Scripted provider driven by the `AGENT_MOCK_SCRIPT` env var (JSON array of
/// `{"text": "...", "tool_calls": [{"name": "...", "arguments": {...}}]}`).
/// When unset, it answers with a single final text message.
pub struct MockProvider {
    script: Vec<MockStep>,
    cursor: AtomicUsize,
    model: String,
}

#[derive(Debug, Clone, Default)]
pub struct MockStep {
    pub text: String,
    pub tool_calls: Vec<(String, String)>,
}

impl MockProvider {
    pub fn new(model: &str) -> Self {
        let script = std::env::var("AGENT_MOCK_SCRIPT")
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .map(parse_mock_script)
            .unwrap_or_default();
        Self {
            script,
            cursor: AtomicUsize::new(0),
            model: model.to_string(),
        }
    }

    pub fn from_steps(model: &str, steps: Vec<MockStep>) -> Self {
        Self {
            script: steps,
            cursor: AtomicUsize::new(0),
            model: model.to_string(),
        }
    }
}

fn parse_mock_script(v: Value) -> Vec<MockStep> {
    let mut out = Vec::new();
    let arr = v.as_array().cloned().unwrap_or_default();
    for (i, item) in arr.iter().enumerate() {
        let text = item
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();
        let mut tcs = Vec::new();
        if let Some(calls) = item.get("tool_calls").and_then(|c| c.as_array()) {
            for (j, c) in calls.iter().enumerate() {
                let name = c
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                let args = c
                    .get("arguments")
                    .map(|a| {
                        if a.is_string() {
                            a.as_str().unwrap_or("{}").to_string()
                        } else {
                            serde_json::to_string(a).unwrap_or_else(|_| "{}".into())
                        }
                    })
                    .unwrap_or_else(|| "{}".to_string());
                let id = c
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("call_mock_{}_{}", i + 1, j + 1));
                tcs.push((id, format!("{}\u{0}{}", name, args)));
            }
        }
        out.push(MockStep {
            text,
            tool_calls: tcs,
        });
    }
    out
}

impl LlmProvider for MockProvider {
    fn kind(&self) -> &'static str {
        "mock"
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn price_per_1k(&self) -> (f64, f64) {
        (0.0, 0.0)
    }

    fn complete<'a>(
        &'a self,
        req: &'a LlmRequest,
        cancel: &'a CancellationToken,
        on_text: TextCallback<'a>,
    ) -> BoxFuture<'a, std::result::Result<LlmResponse, LlmError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(LlmError::new(LlmErrorKind::Cancelled, "cancelled"));
            }
            let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
            let step = match self.script.get(idx) {
                Some(s) => s.clone(),
                None => {
                    let last_user = req
                        .messages
                        .iter()
                        .rev()
                        .find(|m| m.role == Role::User)
                        .and_then(|m| m.content.clone())
                        .unwrap_or_default();
                    MockStep {
                        text: format!(
                            "Mock provider: completed without external calls. Last user message: {}",
                            last_user.chars().take(200).collect::<String>()
                        ),
                        tool_calls: vec![],
                    }
                }
            };
            if !step.text.is_empty() {
                on_text(&step.text);
            }
            let tool_calls: Vec<ToolCall> = step
                .tool_calls
                .iter()
                .map(|(id, name_args)| {
                    let (name, args) = name_args
                        .split_once('\u{0}')
                        .unwrap_or((name_args.as_str(), "{}"));
                    ToolCall {
                        id: id.clone(),
                        name: name.to_string(),
                        arguments: args.to_string(),
                    }
                })
                .collect();
            let input_tokens = req
                .messages
                .iter()
                .map(|m| m.content.as_ref().map(|c| c.len() / 4).unwrap_or(0))
                .sum::<usize>() as u32;
            let output_tokens = (step.text.len() / 4) as u32;
            Ok(LlmResponse {
                text: step.text,
                tool_calls,
                finish_reason: Some("stop".into()),
                input_tokens,
                output_tokens,
                ttft_provider_ms: Some(0),
                provider: "mock".into(),
                model: self.model.clone(),
                raw: json!({"mock": true, "step": idx}),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Provider factory
// ---------------------------------------------------------------------------

pub fn build_provider(
    cfg: &ProviderConfig,
    request_timeout: Duration,
    idle_timeout: Duration,
) -> std::sync::Arc<dyn LlmProvider> {
    match cfg.kind {
        ProviderKind::Openai => std::sync::Arc::new(OpenAiProvider::new(
            cfg.clone(),
            crate::config::resolve_api_key(cfg),
            request_timeout,
            idle_timeout,
        )),
        ProviderKind::Anthropic => std::sync::Arc::new(AnthropicProvider::new(
            cfg.clone(),
            crate::config::resolve_api_key(cfg),
            request_timeout,
            idle_timeout,
        )),
        ProviderKind::Mock => std::sync::Arc::new(MockProvider::new(&cfg.model)),
    }
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub requests: u64,
    pub retries: u64,
    pub fallbacks: u64,
}

pub struct ModelRouter {
    primary: std::sync::Arc<dyn LlmProvider>,
    fallback: Option<std::sync::Arc<dyn LlmProvider>>,
    retry: RetryConfig,
    budget: BudgetConfig,
    usage: Mutex<Usage>,
    pub sleep_fn: fn(Duration),
}

impl ModelRouter {
    pub fn new(
        primary: std::sync::Arc<dyn LlmProvider>,
        fallback: Option<std::sync::Arc<dyn LlmProvider>>,
        retry: RetryConfig,
        budget: BudgetConfig,
    ) -> Self {
        Self {
            primary,
            fallback,
            retry,
            budget,
            usage: Mutex::new(Usage::default()),
            sleep_fn: |d| std::thread::sleep(d),
        }
    }

    pub fn primary(&self) -> &std::sync::Arc<dyn LlmProvider> {
        &self.primary
    }

    pub fn fallback(&self) -> Option<&std::sync::Arc<dyn LlmProvider>> {
        self.fallback.as_ref()
    }

    pub fn usage(&self) -> Usage {
        self.usage.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Restore accumulated usage (used when swapping the provider at runtime).
    pub fn set_usage(&self, usage: Usage) {
        *self.usage.lock().unwrap_or_else(|e| e.into_inner()) = usage;
    }

    pub fn budget_exceeded(&self) -> Option<String> {
        let u = self.usage();
        if let Some(max) = self.budget.max_input_tokens {
            if u.input_tokens > max {
                return Some(format!(
                    "max_input_tokens exceeded ({} > {})",
                    u.input_tokens, max
                ));
            }
        }
        if let Some(max) = self.budget.max_output_tokens {
            if u.output_tokens > max {
                return Some(format!(
                    "max_output_tokens exceeded ({} > {})",
                    u.output_tokens, max
                ));
            }
        }
        if let Some(max) = self.budget.max_cost_usd {
            if u.cost_usd > max {
                return Some(format!(
                    "max_cost_usd exceeded (${:.4} > ${:.4})",
                    u.cost_usd, max
                ));
            }
        }
        None
    }

    fn backoff_delay(&self, attempt: u32) -> Duration {
        let base = self.retry.base_delay_ms as f64;
        let exp = base * self.retry.multiplier.powi(attempt as i32);
        let capped = exp.min(self.retry.max_delay_ms as f64);
        // +/- 20% jitter
        let jitter = 0.8 + 0.4 * rand::random::<f64>();
        Duration::from_millis((capped * jitter) as u64)
    }

    /// Run the request with retry/backoff and fallback.
    pub async fn complete(
        &self,
        req: &LlmRequest,
        cancel: &CancellationToken,
        on_text: TextCallback<'_>,
    ) -> std::result::Result<LlmResponse, LlmError> {
        if let Some(reason) = self.budget_exceeded() {
            return Err(LlmError::new(LlmErrorKind::Budget, reason));
        }

        let mut tried_fallback = false;
        let mut attempt: u32 = 0;
        loop {
            if cancel.is_cancelled() {
                return Err(LlmError::new(LlmErrorKind::Cancelled, "cancelled"));
            }
            let provider: &std::sync::Arc<dyn LlmProvider> = if tried_fallback {
                self.fallback.as_ref().unwrap_or(&self.primary)
            } else {
                &self.primary
            };
            let mut attempt_req = req.clone();
            if attempt_req.model.is_empty() {
                attempt_req.model = provider.model().to_string();
            }

            match provider.complete(&attempt_req, cancel, on_text).await {
                Ok(resp) => {
                    let (pin, pout) = provider.price_per_1k();
                    let cost = (resp.input_tokens as f64 / 1000.0) * pin
                        + (resp.output_tokens as f64 / 1000.0) * pout;
                    {
                        let mut u = self.usage.lock().unwrap_or_else(|e| e.into_inner());
                        u.input_tokens += resp.input_tokens as u64;
                        u.output_tokens += resp.output_tokens as u64;
                        u.cost_usd += cost;
                        u.requests += 1;
                        if tried_fallback {
                            u.fallbacks += 1;
                        }
                        u.retries += attempt as u64;
                    }
                    if let Some(reason) = self.budget_exceeded() {
                        return Err(LlmError::new(LlmErrorKind::Budget, reason));
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    if e.kind == LlmErrorKind::Cancelled || e.kind == LlmErrorKind::Budget {
                        return Err(e);
                    }
                    if e.kind == LlmErrorKind::Auth {
                        return Err(e);
                    }
                    attempt += 1;
                    if e.retryable() && attempt < self.retry.max_attempts {
                        let d = self.backoff_delay(attempt - 1);
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(LlmError::new(LlmErrorKind::Cancelled, "cancelled during backoff")),
                            _ = tokio::time::sleep(d) => {}
                        }
                        continue;
                    }
                    // Retries exhausted (or non-retryable).
                    if e.fallback_trigger() && !tried_fallback && self.fallback.is_some() {
                        tried_fallback = true;
                        attempt = 0;
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    }
}

/// Redact the sensitive parts of a raw LLM response payload before it is
/// persisted to traces or emitted to logs.
pub fn redact_response(resp: &LlmResponse, redactor: &SecretRedactor) -> Value {
    let v = serde_json::to_value(resp).unwrap_or(Value::Null);
    redactor.redact_json(&v)
}

pub fn redact_request(req: &LlmRequest, redactor: &SecretRedactor) -> Value {
    let v = serde_json::to_value(req).unwrap_or(Value::Null);
    redactor.redact_json(&v)
}

/// Helper used by the agent loop to convert tool specs.
pub fn to_tool_defs(specs: &[crate::tools::ToolSpec]) -> Vec<ToolDef> {
    specs
        .iter()
        .map(|s| ToolDef {
            name: s.name.clone(),
            description: s.description.clone(),
            parameters: s.parameters.clone(),
        })
        .collect()
}

/// Convert a router/provider error into a HarnessError.
pub fn err_into_harness(e: LlmError) -> HarnessError {
    e.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Scripted test provider returning a list of results.
    struct SeqProvider {
        results: Mutex<Vec<std::result::Result<LlmResponse, LlmError>>>,
        calls: AtomicUsize,
        price: (f64, f64),
    }

    impl SeqProvider {
        fn new(results: Vec<std::result::Result<LlmResponse, LlmError>>) -> Self {
            Self {
                results: Mutex::new(results),
                calls: AtomicUsize::new(0),
                price: (0.001, 0.002),
            }
        }
    }

    impl LlmProvider for SeqProvider {
        fn kind(&self) -> &'static str {
            "seq"
        }
        fn model(&self) -> &str {
            "seq-model"
        }
        fn price_per_1k(&self) -> (f64, f64) {
            self.price
        }
        fn complete<'a>(
            &'a self,
            _req: &'a LlmRequest,
            _cancel: &'a CancellationToken,
            _on_text: TextCallback<'a>,
        ) -> BoxFuture<'a, std::result::Result<LlmResponse, LlmError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let mut guard = self.results.lock().unwrap();
                if guard.is_empty() {
                    Ok(LlmResponse {
                        text: "ok".into(),
                        ..Default::default()
                    })
                } else {
                    guard.remove(0)
                }
            })
        }
    }

    fn ok_resp(text: &str) -> std::result::Result<LlmResponse, LlmError> {
        Ok(LlmResponse {
            text: text.into(),
            input_tokens: 100,
            output_tokens: 50,
            ..Default::default()
        })
    }

    fn req() -> LlmRequest {
        LlmRequest {
            model: "".into(),
            messages: vec![ChatMessage::user("hi")],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
        }
    }

    fn router(
        p: Vec<std::result::Result<LlmResponse, LlmError>>,
        f: Option<Vec<std::result::Result<LlmResponse, LlmError>>>,
    ) -> ModelRouter {
        let retry = RetryConfig {
            base_delay_ms: 1,
            ..Default::default()
        };
        ModelRouter::new(
            std::sync::Arc::new(SeqProvider::new(p)),
            f.map(|v| std::sync::Arc::new(SeqProvider::new(v)) as std::sync::Arc<dyn LlmProvider>),
            retry,
            BudgetConfig::default(),
        )
    }

    #[tokio::test]
    async fn retries_then_succeeds() {
        let r = router(
            vec![
                Err(LlmError::new(LlmErrorKind::ServerError, "500")),
                Err(LlmError::new(LlmErrorKind::RateLimited, "429")),
                ok_resp("done"),
            ],
            None,
        );
        let out = r
            .complete(&req(), &CancellationToken::new(), &|_| {})
            .await
            .unwrap();
        assert_eq!(out.text, "done");
        assert_eq!(r.usage().retries, 2);
        assert_eq!(r.usage().requests, 1);
    }

    #[tokio::test]
    async fn falls_back_after_retries_exhausted() {
        let r = router(
            vec![
                Err(LlmError::new(LlmErrorKind::Timeout, "t1")),
                Err(LlmError::new(LlmErrorKind::Timeout, "t2")),
                Err(LlmError::new(LlmErrorKind::Timeout, "t3")),
            ],
            Some(vec![ok_resp("from-fallback")]),
        );
        let out = r
            .complete(&req(), &CancellationToken::new(), &|_| {})
            .await
            .unwrap();
        assert_eq!(out.text, "from-fallback");
        assert_eq!(r.usage().fallbacks, 1);
    }

    #[tokio::test]
    async fn bad_request_does_not_retry_or_fallback() {
        let r = router(
            vec![Err(LlmError::status(400, "schema invalid"))],
            Some(vec![ok_resp("should-not-be-used")]),
        );
        let e = r
            .complete(&req(), &CancellationToken::new(), &|_| {})
            .await
            .unwrap_err();
        assert_eq!(e.kind, LlmErrorKind::BadRequest);
        assert_eq!(r.usage().fallbacks, 0);
        assert_eq!(r.usage().requests, 0);
    }

    #[tokio::test]
    async fn budget_cap_returns_budget_error() {
        let b = BudgetConfig {
            max_cost_usd: Some(0.0001),
            ..Default::default()
        };
        let retry = RetryConfig {
            base_delay_ms: 1,
            ..Default::default()
        };
        let r = ModelRouter::new(
            std::sync::Arc::new(SeqProvider::new(vec![ok_resp("a")])),
            None,
            retry,
            b,
        );
        let e = r
            .complete(&req(), &CancellationToken::new(), &|_| {})
            .await
            .unwrap_err();
        assert_eq!(e.kind, LlmErrorKind::Budget);
        assert_eq!(HarnessError::from(e).exit_code(), 4);
    }

    #[test]
    fn sse_decoder_handles_split_chunks() {
        let mut d = SseDecoder::new();
        assert!(d.push("data: {\"a\":").is_empty());
        let out = d.push("1}\n\ndata: [DONE]\n\n");
        assert_eq!(out, vec!["{\"a\":1}".to_string(), "[DONE]".to_string()]);
    }

    #[tokio::test]
    async fn mock_provider_script() {
        let p = MockProvider::from_steps(
            "mock-1",
            vec![MockStep {
                text: "calling".into(),
                tool_calls: vec![("call_1".into(), "read_file\u{0}{\"path\":\"a\"}".into())],
            }],
        );
        let r = p
            .complete(&req(), &CancellationToken::new(), &|_| {})
            .await
            .unwrap();
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.tool_calls[0].name, "read_file");
        assert_eq!(r.tool_calls[0].arguments, "{\"path\":\"a\"}");
    }
}
