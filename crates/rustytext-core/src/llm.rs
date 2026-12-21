// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! OpenAI-compatible request body, error text, response chunk normalisation and
//! SSE decoding (commit 91d940e, `src/lib/llm/base.ts` + OpenAI `Stream`).
//!
//! The original relied on the OpenAI SDK's `Stream.fromSSEResponse`. This module
//! reproduces the observable behaviour we depend on: SSE events split across
//! arbitrary network chunks (including inside a UTF-8 sequence or a JSON object),
//! `data:` payloads parsed as JSON, `[DONE]` terminating the stream, and
//! `reasoning_content` / `reasoning` / `thinking` / `reasoning_details`
//! normalisation without duplicating aliases.

use crate::model::ChatOptions;
use serde_json::{json, Map, Value};

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LLMResponseChunk {
    pub content: String,
    pub thinking: String,
}

impl LLMResponseChunk {
    pub fn is_empty(&self) -> bool {
        self.content.is_empty() && self.thinking.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SseEvent {
    /// A JSON payload from one SSE event.
    Data(Value),
    /// The `[DONE]` sentinel.
    Done,
    /// A payload that was not valid JSON (kept as text for diagnostics).
    Invalid(String),
}

/// Build the request body exactly in the order used by `OpenAICompatibleClient.chat`.
///
/// `temperature == 1` and `top_p == 1` are omitted, both `max_tokens` and
/// `max_completion_tokens` are sent when a limit is present, and custom
/// parameters are merged last so they can override any generated field,
/// including `stream`.
pub fn build_chat_body(model: &str, messages: &[Value], options: &ChatOptions) -> Value {
    let mut body = Map::new();
    body.insert("stream".into(), Value::Bool(true));
    body.insert("model".into(), Value::String(model.to_string()));
    body.insert("messages".into(), Value::Array(messages.to_vec()));
    if let Some(max_tokens) = options.max_tokens.filter(|n| *n > 0) {
        body.insert("max_tokens".into(), json!(max_tokens));
        body.insert("max_completion_tokens".into(), json!(max_tokens));
    }
    if let Some(temperature) = options.temperature {
        if temperature != 1.0 {
            body.insert("temperature".into(), json!(temperature));
        }
    }
    if let Some(top_p) = options.top_p {
        if top_p != 1.0 {
            body.insert("top_p".into(), json!(top_p));
        }
    }
    if let Some(custom) = &options.custom_params {
        for (key, value) in custom {
            body.insert(key.clone(), value.clone());
        }
    }
    Value::Object(body)
}

/// Endpoint URL used by the original: raw concatenation of `{baseUrl}/chat/completions`.
/// The configured base URL is expected to already include any `/v1` prefix.
pub fn chat_endpoint(base_url: &str) -> String {
    format!("{base_url}/chat/completions")
}

/// Port of `OpenAICompatibleClient.errorMessage`.
pub fn error_message(http_status: u16, response_text: &str) -> String {
    error_message_with_label(&http_status.to_string(), response_text)
}

/// Same as [`error_message`] but accepts an arbitrary status label (the TS
/// template literal stringifies any number, including floats).
pub fn error_message_with_label(status_label: &str, response_text: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(response_text) {
        if let Some(message) = value
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            if !message.is_empty() {
                return format!("{status_label} - {message}");
            }
        }
    }
    let lower = response_text.to_ascii_lowercase();
    if response_text.is_empty() || lower.contains("<html") {
        status_label.to_string()
    } else {
        format!("{status_label} - {response_text}")
    }
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(|v| v.as_str())
}

/// Port of `parseResponseChunk`.
///
/// `content` is taken only when it is a string. `thinking` takes the first
/// non-empty string among `reasoning_content`, `reasoning`, `thinking`; when
/// none exists, `reasoning_details` entries of type `reasoning.text`
/// (`text`) and `reasoning.summary` (`summary`) are concatenated in order.
/// Encrypted details and unknown types contribute nothing.
pub fn parse_response_chunk(message: &Value) -> LLMResponseChunk {
    let content = string_field(message, "content").unwrap_or("").to_string();
    for key in ["reasoning_content", "reasoning", "thinking"] {
        if let Some(thinking) = string_field(message, key) {
            if !thinking.is_empty() {
                return LLMResponseChunk {
                    content,
                    thinking: thinking.to_string(),
                };
            }
        }
    }
    let thinking = message
        .get("reasoning_details")
        .and_then(|d| d.as_array())
        .map(|details| {
            details
                .iter()
                .map(|detail| match detail.get("type").and_then(|t| t.as_str()) {
                    Some("reasoning.text") => {
                        string_field(detail, "text").unwrap_or("").to_string()
                    }
                    Some("reasoning.summary") => {
                        string_field(detail, "summary").unwrap_or("").to_string()
                    }
                    _ => String::new(),
                })
                .collect::<String>()
        })
        .unwrap_or_default();
    LLMResponseChunk { content, thinking }
}

/// Extract a non-streaming chat completion body (`choices[0].message`).
pub fn parse_completion_body(body: &Value) -> LLMResponseChunk {
    let message = body
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|choice| choice.get("message"))
        .cloned()
        .unwrap_or(Value::Null);
    parse_response_chunk(&message)
}

/// Extract a streamed chunk (`choices[0].delta`).
pub fn parse_stream_chunk(chunk: &Value) -> LLMResponseChunk {
    let delta = chunk
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|choice| choice.get("delta"))
        .cloned()
        .unwrap_or(Value::Null);
    parse_response_chunk(&delta)
}

fn find_event_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if buf[i] == b'\r' && buf[i + 1] == b'\r' {
            return Some((i, 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

fn parse_event_block(block: &[u8]) -> Option<SseEvent> {
    let text = String::from_utf8_lossy(block);
    let mut data_lines: Vec<&str> = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(payload);
        }
        // `event:`, `id:`, `retry:` are not needed for chat completions.
    }
    if data_lines.is_empty() {
        return None;
    }
    let payload = data_lines.join("\n");
    if payload.trim() == "[DONE]" {
        return Some(SseEvent::Done);
    }
    match serde_json::from_str::<Value>(&payload) {
        Ok(value) => Some(SseEvent::Data(value)),
        Err(_) => Some(SseEvent::Invalid(payload)),
    }
}

/// Incremental SSE decoder operating on raw response bytes.
#[derive(Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    finished: bool,
    limit: Option<usize>,
    overflowed: bool,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decoder that refuses to buffer more than `limit` bytes while waiting
    /// for an event boundary (protects against an endless stream without
    /// blank-line separators). Once exceeded, [`Self::overflowed`] stays true.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            limit: Some(limit.max(1)),
            ..Self::default()
        }
    }

    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// Feed raw bytes and return every complete event now available.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        if self.overflowed {
            return Vec::new();
        }
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some((start, sep_len)) = find_event_boundary(&self.buffer) {
            let block: Vec<u8> = self.buffer.drain(..start + sep_len).collect();
            if let Some(event) = parse_event_block(&block[..start]) {
                events.push(event);
            }
        }
        if let Some(limit) = self.limit {
            if self.buffer.len() > limit {
                self.buffer.clear();
                self.overflowed = true;
            }
        }
        events
    }

    /// Flush a final event that was not terminated by a blank line.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let block = std::mem::take(&mut self.buffer);
        if let Some(event) = parse_event_block(&block) {
            vec![event]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> ChatOptions {
        ChatOptions::default()
    }

    #[test]
    fn body_has_stream_model_messages_and_max_both_keys() {
        let opts = ChatOptions {
            max_tokens: Some(128),
            temperature: Some(0.7),
            top_p: Some(0.9),
            ..Default::default()
        };
        let messages = vec![json!({"role":"user","content":"hi"})];
        let body = build_chat_body("gpt-4o-mini", &messages, &opts);
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["model"], json!("gpt-4o-mini"));
        assert_eq!(body["messages"][0]["content"], json!("hi"));
        assert_eq!(body["max_tokens"], json!(128));
        assert_eq!(body["max_completion_tokens"], json!(128));
        assert_eq!(body["temperature"], json!(0.7));
        assert_eq!(body["top_p"], json!(0.9));
    }

    #[test]
    fn body_omits_absent_limits_and_default_sampling_values() {
        for max_tokens in [None, Some(0)] {
            let opts = ChatOptions {
                max_tokens,
                temperature: Some(1.0),
                top_p: Some(1.0),
                ..Default::default()
            };
            let body = build_chat_body("m", &[], &opts);
            assert!(body.get("max_tokens").is_none());
            assert!(body.get("max_completion_tokens").is_none());
            assert!(body.get("temperature").is_none());
            assert!(body.get("top_p").is_none());
            assert_eq!(body.as_object().unwrap().len(), 3);
        }
    }

    #[test]
    fn custom_params_merge_last_and_can_override_stream_and_temperature() {
        let mut custom = Map::new();
        custom.insert("stream".into(), json!(false));
        custom.insert("temperature".into(), json!(0.2));
        custom.insert("max_tokens".into(), json!(5));
        custom.insert("extra_field".into(), json!({"a": 1}));
        let opts = ChatOptions {
            max_tokens: Some(128),
            temperature: Some(1.0),
            custom_params: Some(custom),
            ..Default::default()
        };
        let body = build_chat_body("m", &[], &opts);
        assert_eq!(body["stream"], json!(false));
        assert_eq!(body["temperature"], json!(0.2));
        assert_eq!(body["max_tokens"], json!(5));
        // max_completion_tokens was generated before merge and stays at 128.
        assert_eq!(body["max_completion_tokens"], json!(128));
        assert_eq!(body["extra_field"]["a"], json!(1));
    }

    #[test]
    fn endpoint_is_raw_concatenation() {
        assert_eq!(
            chat_endpoint("http://localhost:11434/v1"),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(
            chat_endpoint("https://openrouter.ai/api/v1/"),
            "https://openrouter.ai/api/v1//chat/completions"
        );
    }

    #[test]
    fn error_message_parses_json_error_and_falls_back() {
        assert_eq!(
            error_message(401, r#"{"error":{"message":"Invalid key"}}"#),
            "401 - Invalid key"
        );
        assert_eq!(
            error_message(500, "upstream exploded"),
            "500 - upstream exploded"
        );
        assert_eq!(error_message(404, ""), "404");
        assert_eq!(
            error_message(502, "<html><body>Bad gateway</body></html>"),
            "502"
        );
        assert_eq!(
            error_message(429, r#"{"error":{"message":""}}"#),
            "429 - {\"error\":{\"message\":\"\"}}"
        );
        assert_eq!(error_message(400, "not json"), "400 - not json");
    }

    #[test]
    fn chunk_prefers_first_non_empty_reasoning_alias_in_order() {
        let v =
            json!({"content":"answer","reasoning_content":"r1","reasoning":"r2","thinking":"r3"});
        assert_eq!(
            parse_response_chunk(&v),
            LLMResponseChunk {
                content: "answer".into(),
                thinking: "r1".into()
            }
        );
        let v = json!({"content":"answer","reasoning_content":"","reasoning":"r2","thinking":"r3"});
        assert_eq!(
            parse_response_chunk(&v),
            LLMResponseChunk {
                content: "answer".into(),
                thinking: "r2".into()
            }
        );
        let v =
            json!({"content":"answer","reasoning_content":null,"reasoning":123,"thinking":"r3"});
        assert_eq!(
            parse_response_chunk(&v),
            LLMResponseChunk {
                content: "answer".into(),
                thinking: "r3".into()
            }
        );
    }

    #[test]
    fn chunk_uses_reasoning_details_only_when_aliases_absent() {
        let v = json!({
            "content": "a",
            "reasoning_details": [
                {"type": "reasoning.text", "text": "T1"},
                {"type": "reasoning.encrypted", "data": "SECRET"},
                {"type": "reasoning.summary", "summary": "S1"},
                {"type": "reasoning.text"},
                "bogus"
            ]
        });
        assert_eq!(
            parse_response_chunk(&v),
            LLMResponseChunk {
                content: "a".into(),
                thinking: "T1S1".into()
            }
        );
    }

    #[test]
    fn chunk_handles_non_string_content_and_null() {
        assert_eq!(
            parse_response_chunk(&Value::Null),
            LLMResponseChunk::default()
        );
        assert_eq!(
            parse_response_chunk(&json!({"content": null})),
            LLMResponseChunk::default()
        );
        assert_eq!(
            parse_response_chunk(&json!({"content": 42})),
            LLMResponseChunk::default()
        );
        assert!(parse_response_chunk(&json!({"content": ""})).is_empty());
    }

    #[test]
    fn completion_and_stream_helpers_extract_right_paths() {
        let body = json!({"choices":[{"message":{"content":"hi","reasoning_content":"think"}}]});
        assert_eq!(
            parse_completion_body(&body),
            LLMResponseChunk {
                content: "hi".into(),
                thinking: "think".into()
            }
        );
        let chunk = json!({"choices":[{"delta":{"content":"分"}}]});
        assert_eq!(
            parse_stream_chunk(&chunk),
            LLMResponseChunk {
                content: "分".into(),
                thinking: String::new()
            }
        );
        assert_eq!(
            parse_completion_body(&json!({})),
            LLMResponseChunk::default()
        );
        assert_eq!(
            parse_stream_chunk(&json!({"choices":[]})),
            LLMResponseChunk::default()
        );
    }

    #[test]
    fn sse_parses_multiple_events_with_crlf_and_comments() {
        let mut decoder = SseDecoder::new();
        let raw = b": keep-alive\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n";
        let events = decoder.feed(raw);
        assert_eq!(events.len(), 2);
        match &events[0] {
            SseEvent::Data(v) => assert_eq!(parse_stream_chunk(v).content, "a"),
            other => panic!("unexpected {other:?}"),
        }
        match &events[1] {
            SseEvent::Data(v) => assert_eq!(parse_stream_chunk(v).content, "b"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn sse_handles_chunk_split_inside_utf8_json_and_boundary() {
        let raw = "data: {\"choices\":[{\"delta\":{\"content\":\"中文🙂\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n";
        let bytes = raw.as_bytes();
        for split in 1..bytes.len() {
            let mut decoder = SseDecoder::new();
            let mut events = decoder.feed(&bytes[..split]);
            events.extend(decoder.feed(&bytes[split..]));
            assert_eq!(events.len(), 2, "split={split}");
            match &events[0] {
                SseEvent::Data(v) => {
                    assert_eq!(parse_stream_chunk(v).content, "中文🙂", "split={split}")
                }
                other => panic!("split={split} unexpected {other:?}"),
            }
            assert_eq!(events[1], SseEvent::Done);
        }
    }

    #[test]
    fn sse_handles_byte_by_byte_delivery() {
        let raw = b"data: {\"a\":1}\n\ndata: [DONE]\n\n";
        let mut decoder = SseDecoder::new();
        let mut events = Vec::new();
        for b in raw {
            events.extend(decoder.feed(std::slice::from_ref(b)));
        }
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], SseEvent::Data(v) if v["a"] == json!(1)));
        assert_eq!(events[1], SseEvent::Done);
    }

    #[test]
    fn sse_invalid_json_is_reported_not_panicking() {
        let mut decoder = SseDecoder::new();
        let events = decoder.feed(b"data: {not json}\n\n");
        assert_eq!(events, vec![SseEvent::Invalid("{not json}".into())]);
    }

    #[test]
    fn sse_finish_flushes_unterminated_last_event() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.feed(b"data: {\"x\":1}").is_empty());
        let events = decoder.finish();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], SseEvent::Data(v) if v["x"] == json!(1)));
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn sse_multiline_data_is_joined_and_ignores_non_data_fields() {
        let mut decoder = SseDecoder::new();
        let events = decoder.feed(b"event: message\nid: 1\ndata: {\"a\":\ndata: 1}\n\n");
        assert!(matches!(&events[0], SseEvent::Data(v) if v["a"] == json!(1)));
        assert!(decoder.feed(b": only comment\n\n").is_empty());
        assert_eq!(options(), ChatOptions::default());
    }

    #[test]
    fn sse_limit_flags_oversized_unterminated_buffer_and_keeps_prior_events() {
        let mut decoder = SseDecoder::with_limit(24);
        let events = decoder.feed(b"data: {\"a\":1}\n\ndata: {\"long\":\"");
        assert_eq!(events.len(), 1);
        assert!(!decoder.overflowed());
        let events = decoder.feed(b"012345678901234567890123456789");
        assert!(events.is_empty());
        assert!(decoder.overflowed());
        // Once overflowed, later input is discarded.
        assert!(decoder.feed(b"\"}\n\n").is_empty());
        assert!(decoder.overflowed());
    }
}
