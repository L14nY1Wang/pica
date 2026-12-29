//! Stateless 4-way LLM wire protocol translator for `pica`:
//! - OpenAI Chat Completions (`/v1/chat/completions`)
//! - OpenAI Responses (`/v1/responses`)
//! - Anthropic Messages (`/v1/messages`)
//! - Google Gemini (`/v1beta/models/{model}:generateContent` & `:streamGenerateContent`)

pub mod anthropic;
pub mod error;
pub mod gemini;
pub mod ir;
pub mod models;
pub mod openai_chat;
pub mod openai_responses;
pub mod sse;

use pica_types::WireProtocol;

pub use error::{
    encode_protocol_error, extract_upstream_error_details, ProtoError, Result,
};
pub use ir::{
    CanonicalMessage, CanonicalRequest, CanonicalResponse, CanonicalTool, CanonicalUsage,
    ContentPart, Role, StopReason, StreamEvent, ToolChoice,
};
pub use models::{
    encode_models_antigravity, encode_models_openai, ends_with_version_segment,
    models_probe_url, upstream_path, validate_gemini_model_id, CatalogModel,
};
pub use sse::{SseFrame, SseParser, StreamDecoder, StreamEncoder};

/// Decodes a request JSON body from the specified wire protocol into a [`CanonicalRequest`].
pub fn decode_request(
    protocol: WireProtocol,
    body: &[u8],
    model_hint: Option<&str>,
) -> Result<CanonicalRequest> {
    match protocol {
        WireProtocol::OpenAiChat => openai_chat::decode_request(body, model_hint),
        WireProtocol::OpenAiResponses => openai_responses::decode_request(body, model_hint),
        WireProtocol::Anthropic => anthropic::decode_request(body, model_hint),
        WireProtocol::Gemini => gemini::decode_request(body, model_hint),
    }
}

/// Encodes a [`CanonicalRequest`] into a JSON request body for the specified wire protocol.
pub fn encode_request(protocol: WireProtocol, req: &CanonicalRequest) -> Result<Vec<u8>> {
    match protocol {
        WireProtocol::OpenAiChat => openai_chat::encode_request(req),
        WireProtocol::OpenAiResponses => openai_responses::encode_request(req),
        WireProtocol::Anthropic => anthropic::encode_request(req),
        WireProtocol::Gemini => gemini::encode_request(req),
    }
}

/// Decodes a non-streaming response JSON body from the specified wire protocol into a
/// [`CanonicalResponse`].
pub fn decode_response(
    protocol: WireProtocol,
    body: &[u8],
    model_hint: &str,
) -> Result<CanonicalResponse> {
    match protocol {
        WireProtocol::OpenAiChat => openai_chat::decode_response(body, model_hint),
        WireProtocol::OpenAiResponses => openai_responses::decode_response(body, model_hint),
        WireProtocol::Anthropic => anthropic::decode_response(body, model_hint),
        WireProtocol::Gemini => gemini::decode_response(body, model_hint),
    }
}

/// Encodes a [`CanonicalResponse`] into a non-streaming JSON response body for the specified
/// wire protocol.
pub fn encode_response(protocol: WireProtocol, resp: &CanonicalResponse) -> Result<Vec<u8>> {
    match protocol {
        WireProtocol::OpenAiChat => openai_chat::encode_response(resp),
        WireProtocol::OpenAiResponses => openai_responses::encode_response(resp),
        WireProtocol::Anthropic => anthropic::encode_response(resp),
        WireProtocol::Gemini => gemini::encode_response(resp),
    }
}
