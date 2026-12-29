use bytes::BytesMut;
use pica_types::WireProtocol;

use crate::anthropic::{AnthropicStreamDecoder, AnthropicStreamEncoder};
use crate::error::{ProtoError, Result};
use crate::gemini::{GeminiStreamDecoder, GeminiStreamEncoder};
use crate::ir::StreamEvent;
use crate::openai_chat::{OpenAiChatStreamDecoder, OpenAiChatStreamEncoder};
use crate::openai_responses::{OpenAiResponsesStreamDecoder, OpenAiResponsesStreamEncoder};

/// Maximum permitted byte length of a single SSE line (8 MiB).
pub const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum permitted accumulated `data:` payload byte length for a single SSE event (8 MiB).
pub const MAX_SSE_EVENT_BYTES: usize = 8 * 1024 * 1024;

/// A single decoded Server-Sent Events (SSE) frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

impl SseFrame {
    /// Returns `true` when this frame is the OpenAI `[DONE]` sentinel.
    pub fn is_done(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
}

/// Incremental, byte-boundary-safe Server-Sent Events parser.
///
/// Handles `\n` and `\r\n` line endings, chunks split across arbitrary byte
/// boundaries (including mid-CRLF and mid-UTF-8 codepoints), comments,
/// multi-line `data:` fields, and `[DONE]` frames.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: BytesMut,
    scan_offset: usize,
    current_event: Option<String>,
    data_lines: Vec<String>,
    data_bytes: usize,
    saw_first_line: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.scan_offset = 0;
        self.current_event = None;
        self.data_lines.clear();
        self.data_bytes = 0;
    }

    /// Feeds raw bytes from an upstream HTTP chunk and returns all complete SSE frames.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseFrame>> {
        if self.buf.len().saturating_add(chunk.len()) > MAX_SSE_LINE_BYTES
            && !chunk.contains(&b'\n')
        {
            self.reset();
            return Err(ProtoError::Protocol(
                "SSE frame exceeded maximum size".to_string(),
            ));
        }

        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();

        loop {
            let search_slice = &self.buf[self.scan_offset..];
            match search_slice.iter().position(|&b| b == b'\n') {
                Some(rel_pos) => {
                    let newline_pos = self.scan_offset + rel_pos;
                    if newline_pos + 1 > MAX_SSE_LINE_BYTES {
                        self.reset();
                        return Err(ProtoError::Protocol(
                            "SSE frame exceeded maximum size".to_string(),
                        ));
                    }
                    let line_bytes = self.buf.split_to(newline_pos + 1);
                    self.scan_offset = 0;
                    let mut slice = &line_bytes[..line_bytes.len() - 1];
                    if slice.last() == Some(&b'\r') {
                        slice = &slice[..slice.len() - 1];
                    }
                    let line = std::str::from_utf8(slice)?;
                    self.process_line(line, &mut frames)?;
                }
                None => {
                    self.scan_offset = self.buf.len();
                    if self.buf.len() > MAX_SSE_LINE_BYTES {
                        self.reset();
                        return Err(ProtoError::Protocol(
                            "SSE frame exceeded maximum size".to_string(),
                        ));
                    }
                    break;
                }
            }
        }

        Ok(frames)
    }

    /// Flushes any trailing unterminated line or frame at stream EOF.
    pub fn finish(&mut self) -> Result<Vec<SseFrame>> {
        let mut frames = Vec::new();
        if !self.buf.is_empty() {
            if self.buf.len() > MAX_SSE_LINE_BYTES {
                self.reset();
                return Err(ProtoError::Protocol(
                    "SSE frame exceeded maximum size".to_string(),
                ));
            }
            let line_bytes = self.buf.split();
            self.scan_offset = 0;
            let mut slice = &line_bytes[..];
            if slice.last() == Some(&b'\r') {
                slice = &slice[..slice.len() - 1];
            }
            let line = std::str::from_utf8(slice)?;
            self.process_line(line, &mut frames)?;
        }
        if !self.data_lines.is_empty() {
            self.data_bytes = 0;
            frames.push(SseFrame {
                event: self.current_event.take(),
                data: std::mem::take(&mut self.data_lines).join("\n"),
            });
        } else {
            self.current_event = None;
        }
        Ok(frames)
    }

    fn process_line(&mut self, raw_line: &str, frames: &mut Vec<SseFrame>) -> Result<()> {
        let line = if !self.saw_first_line {
            self.saw_first_line = true;
            raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line)
        } else {
            raw_line
        };

        if line.is_empty() {
            if !self.data_lines.is_empty() {
                self.data_bytes = 0;
                frames.push(SseFrame {
                    event: self.current_event.take(),
                    data: std::mem::take(&mut self.data_lines).join("\n"),
                });
            } else {
                self.current_event = None;
            }
            return Ok(());
        }

        // Comment line per WHATWG SSE specification.
        if line.starts_with(':') {
            return Ok(());
        }

        let (field, value) = match line.split_once(':') {
            Some((k, v)) => (k, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };

        match field {
            "event" => {
                self.current_event = Some(value.to_string());
            }
            "data" => {
                let added = value.len().saturating_add(usize::from(!self.data_lines.is_empty()));
                self.data_bytes = self.data_bytes.saturating_add(added);
                if self.data_bytes > MAX_SSE_EVENT_BYTES {
                    self.reset();
                    return Err(ProtoError::Protocol(
                        "SSE frame exceeded maximum size".to_string(),
                    ));
                }
                self.data_lines.push(value.to_string());
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug)]
enum DecoderInner {
    OpenAiChat(OpenAiChatStreamDecoder),
    OpenAiResponses(OpenAiResponsesStreamDecoder),
    Anthropic(AnthropicStreamDecoder),
    Gemini(GeminiStreamDecoder),
}

/// Stateful upstream SSE decoder converting any of the 4 supported LLM wire protocols
/// into canonical [`StreamEvent`] values.
#[derive(Debug)]
pub struct StreamDecoder {
    protocol: WireProtocol,
    parser: SseParser,
    inner: DecoderInner,
}

impl StreamDecoder {
    pub fn new(protocol: WireProtocol, model: impl Into<String>) -> Self {
        let model = model.into();
        let inner = match protocol {
            WireProtocol::OpenAiChat => DecoderInner::OpenAiChat(OpenAiChatStreamDecoder::new(model)),
            WireProtocol::OpenAiResponses => {
                DecoderInner::OpenAiResponses(OpenAiResponsesStreamDecoder::new(model))
            }
            WireProtocol::Anthropic => DecoderInner::Anthropic(AnthropicStreamDecoder::new(model)),
            WireProtocol::Gemini => DecoderInner::Gemini(GeminiStreamDecoder::new(model)),
        };
        Self {
            protocol,
            parser: SseParser::new(),
            inner,
        }
    }

    pub fn protocol(&self) -> WireProtocol {
        self.protocol
    }

    /// Decodes a single parsed [`SseFrame`] into zero or more canonical [`StreamEvent`]s.
    pub fn decode_frame(&mut self, frame: &SseFrame) -> Result<Vec<StreamEvent>> {
        match &mut self.inner {
            DecoderInner::OpenAiChat(d) => d.decode_frame(frame),
            DecoderInner::OpenAiResponses(d) => d.decode_frame(frame),
            DecoderInner::Anthropic(d) => d.decode_frame(frame),
            DecoderInner::Gemini(d) => d.decode_frame(frame),
        }
    }

    /// Feeds an arbitrary raw byte chunk through the internal [`SseParser`] and decodes
    /// all resulting frames.
    pub fn feed_bytes(&mut self, chunk: &[u8]) -> Result<Vec<StreamEvent>> {
        let frames = self.parser.push(chunk)?;
        let mut events = Vec::new();
        for frame in &frames {
            events.extend(self.decode_frame(frame)?);
        }
        Ok(events)
    }

    /// Flushes any trailing buffered SSE data and emits a final [`StreamEvent::MessageStop`]
    /// if the upstream closed cleanly without an explicit terminator.
    pub fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        let trailing_frames = self.parser.finish()?;
        let mut events = Vec::new();
        for frame in &trailing_frames {
            events.extend(self.decode_frame(frame)?);
        }
        let tail = match &mut self.inner {
            DecoderInner::OpenAiChat(d) => d.finish(),
            DecoderInner::OpenAiResponses(d) => d.finish(),
            DecoderInner::Anthropic(d) => d.finish(),
            DecoderInner::Gemini(d) => d.finish(),
        };
        events.extend(tail);
        Ok(events)
    }
}

#[derive(Debug)]
enum EncoderInner {
    OpenAiChat(OpenAiChatStreamEncoder),
    OpenAiResponses(OpenAiResponsesStreamEncoder),
    Anthropic(AnthropicStreamEncoder),
    Gemini(GeminiStreamEncoder),
}

/// Stateful downstream SSE encoder formatting canonical [`StreamEvent`]s into
/// SSE byte streams for any of the 4 supported LLM wire protocols.
#[derive(Debug)]
pub struct StreamEncoder {
    protocol: WireProtocol,
    inner: EncoderInner,
}

impl StreamEncoder {
    pub fn new(protocol: WireProtocol, id: impl Into<String>, model: impl Into<String>) -> Self {
        let id = id.into();
        let model = model.into();
        let inner = match protocol {
            WireProtocol::OpenAiChat => {
                EncoderInner::OpenAiChat(OpenAiChatStreamEncoder::new(id, model))
            }
            WireProtocol::OpenAiResponses => {
                EncoderInner::OpenAiResponses(OpenAiResponsesStreamEncoder::new(id, model))
            }
            WireProtocol::Anthropic => {
                EncoderInner::Anthropic(AnthropicStreamEncoder::new(id, model))
            }
            WireProtocol::Gemini => EncoderInner::Gemini(GeminiStreamEncoder::new(id, model)),
        };
        Self { protocol, inner }
    }

    pub fn protocol(&self) -> WireProtocol {
        self.protocol
    }

    /// Encodes a single canonical [`StreamEvent`] into zero or more SSE wire bytes.
    pub fn encode_event(&mut self, event: &StreamEvent) -> Result<Vec<u8>> {
        match &mut self.inner {
            EncoderInner::OpenAiChat(e) => e.encode_event(event),
            EncoderInner::OpenAiResponses(e) => e.encode_event(event),
            EncoderInner::Anthropic(e) => e.encode_event(event),
            EncoderInner::Gemini(e) => e.encode_event(event),
        }
    }

    /// Encodes a slice of [`StreamEvent`]s sequentially into a contiguous SSE byte buffer.
    pub fn encode_events(&mut self, events: &[StreamEvent]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for event in events {
            out.extend_from_slice(&self.encode_event(event)?);
        }
        Ok(out)
    }

    /// Emits any required protocol termination frames if [`StreamEvent::MessageStop`]
    /// was not already encoded.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        match &mut self.inner {
            EncoderInner::OpenAiChat(e) => e.finish(),
            EncoderInner::OpenAiResponses(e) => e.finish(),
            EncoderInner::Anthropic(e) => e.finish(),
            EncoderInner::Gemini(e) => e.finish(),
        }
    }
}

/// Writes a single SSE `data: <json>\n\n` frame directly into `out`.
pub(crate) fn write_sse_data(out: &mut Vec<u8>, value: &serde_json::Value) -> Result<()> {
    out.extend_from_slice(b"data: ");
    serde_json::to_writer(&mut *out, value)?;
    out.extend_from_slice(b"\n\n");
    Ok(())
}
