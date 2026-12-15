/*!
Unified payload transformation API with bytes in/out.

This module provides a single entry point for validating and transforming
payloads between different provider formats. The key principle is:

**If a payload can be deserialized into the target provider struct, use it as-is (pass-through).**
**Otherwise, detect the source format, convert to universal, and transform to target format.**

All public functions take `Bytes` input and return `Bytes` output for zero-copy
passthrough in async contexts.
*/

use bytes::Bytes;

use crate::capabilities::ProviderFormat;
use crate::error::ConvertError;
use crate::processing::adapters::{ProviderAdapter, adapter_for_format, adapters};
use crate::processing::normalize_json_lone_surrogate_escapes;
#[cfg(feature = "openai")]
use crate::providers::openai::model_needs_transforms;
#[cfg(feature = "openai")]
use crate::providers::openai::responses_adapter::{
    ResponsesTextMessageEvent, responses_text_message_event,
};
use crate::serde_json;
use crate::serde_json::Value;
use crate::universal::{
    AssistantContent, AssistantContentPart, Message, ParsableResponseInfo, ServedInfo,
    TextContentPart, ToolCallArguments, UniversalReasoningDelta, UniversalReasoningSignature,
    UniversalRequest, UniversalResponse, UniversalStreamChoice, UniversalStreamChunk,
    UniversalStreamDelta, UniversalToolCallDelta, UniversalToolFunctionDelta, UserContent,
    UserContentPart,
};
use serde::de::DeserializeOwned;
use thiserror::Error;

/// Static empty JSON object bytes for terminal/keep-alive events.
/// Using `Bytes::from_static` avoids allocation; `.clone()` is a cheap refcount bump.
static EMPTY_JSON: Bytes = Bytes::from_static(b"{}");

/// Error type for transformation operations
#[derive(Debug, Error)]
pub enum TransformError {
    #[error("Unable to detect source format")]
    UnableToDetectFormat,

    #[error("Unable to detect request source format")]
    UnableToDetectRequestFormat,

    #[error("Unable to detect response source format")]
    UnableToDetectResponseFormat,

    #[error("Unable to detect stream source format")]
    UnableToDetectStreamFormat,

    #[error("Validation failed for target format {target:?}: {reason}")]
    ValidationFailed {
        target: ProviderFormat,
        reason: String,
    },

    #[error("Conversion to universal format failed: {0}")]
    ToUniversalFailed(String),

    #[error("Conversion from universal format failed: {0}")]
    FromUniversalFailed(String),

    #[error("Serialization failed: {0}")]
    SerializationFailed(String),

    #[error("Deserialization failed: {0}")]
    DeserializationFailed(String),

    #[error("Unsupported target format: {0:?}")]
    UnsupportedTargetFormat(ProviderFormat),

    #[error("Unsupported source format: {0:?}")]
    UnsupportedSourceFormat(ProviderFormat),

    #[error("Streaming not implemented: {0}")]
    StreamingNotImplemented(String),
}

impl TransformError {
    /// Returns true if this is a client-side error (user's fault).
    ///
    /// Client errors indicate invalid input or unsupported configurations
    /// that the user should fix in their request. This includes conversion
    /// failures which typically mean the user tried to use features that
    /// the target provider doesn't support.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            TransformError::UnableToDetectFormat
                | TransformError::UnableToDetectRequestFormat
                | TransformError::UnableToDetectResponseFormat
                | TransformError::UnableToDetectStreamFormat
                | TransformError::ValidationFailed { .. }
                | TransformError::DeserializationFailed(_)
                | TransformError::UnsupportedTargetFormat(_)
                | TransformError::UnsupportedSourceFormat(_)
                | TransformError::ToUniversalFailed(_)
                | TransformError::FromUniversalFailed(_)
        )
    }
}

impl From<ConvertError> for TransformError {
    fn from(err: ConvertError) -> Self {
        TransformError::FromUniversalFailed(err.to_string())
    }
}

/// Result of a transformation operation.
///
/// Contains either the original bytes (passthrough) or transformed bytes.
/// `Bytes::clone()` is O(1) - just a refcount bump - making this efficient
/// for async contexts where payloads are passed to multiple tasks.
#[derive(Debug, Clone)]
pub enum TransformResult {
    /// Payload was already valid for target format - returns the original bytes unchanged.
    /// This is the zero-copy path: no serialization occurred.
    PassThrough(Bytes),

    /// Payload was transformed to target format.
    Transformed {
        /// The transformed payload as bytes
        bytes: Bytes,
        /// The detected source format
        source_format: ProviderFormat,
        /// The format the payload was actually transformed into.
        ///
        /// Usually equal to the `target_format` passed to the transform function, but may
        /// differ when the transform function upgrades the target (e.g. `ChatCompletions` →
        /// `Responses` when `reasoning_effort` + `tools` are present).
        actual_target_format: ProviderFormat,
    },
}

#[derive(Debug, Clone)]
pub struct RequestTransformResult {
    pub result: TransformResult,
    pub requires_json_response: bool,
}

impl RequestTransformResult {
    pub fn is_passthrough(&self) -> bool {
        self.result.is_passthrough()
    }

    pub fn into_bytes(self) -> Bytes {
        self.result.into_bytes()
    }

    pub fn as_bytes(&self) -> &Bytes {
        self.result.as_bytes()
    }

    pub fn source_format(&self) -> Option<ProviderFormat> {
        self.result.source_format()
    }
}

#[derive(Debug, Clone)]
pub struct ResponseTransformResult {
    pub result: TransformResult,
    pub parsable_info: ParsableResponseInfo,
    /// How the provider served the response. Empty for same-format passthrough,
    /// which is not converted.
    pub served: ServedInfo,
}

impl TransformResult {
    /// Check if this is a pass-through result (no transformation occurred).
    pub fn is_passthrough(&self) -> bool {
        matches!(self, TransformResult::PassThrough(_))
    }

    /// Consume the result and return the final bytes.
    ///
    /// Returns the original bytes for PassThrough, or the transformed bytes for Transformed.
    pub fn into_bytes(self) -> Bytes {
        match self {
            TransformResult::PassThrough(bytes) => bytes,
            TransformResult::Transformed { bytes, .. } => bytes,
        }
    }

    /// Get a reference to the final bytes.
    pub fn as_bytes(&self) -> &Bytes {
        match self {
            TransformResult::PassThrough(bytes) => bytes,
            TransformResult::Transformed { bytes, .. } => bytes,
        }
    }

    /// Get the source format if transformation occurred.
    ///
    /// Returns `None` for passthrough (source format == target format).
    pub fn source_format(&self) -> Option<ProviderFormat> {
        match self {
            TransformResult::PassThrough(_) => None,
            TransformResult::Transformed { source_format, .. } => Some(*source_format),
        }
    }
}

pub(crate) struct StreamTransformStep {
    pub(crate) passthrough: Option<Bytes>,
    pub(crate) source_format: ProviderFormat,
    pub(crate) source_is_native_stream: bool,
    pub(crate) universal: Option<UniversalStreamChunk>,
    pub(crate) event_type: Option<String>,
    #[cfg(feature = "openai")]
    pub(crate) responses_text_message_event: Option<ResponsesTextMessageEvent>,
}

// ============================================================================
// Model extraction
// ============================================================================

/// Extract model name from request bytes without full transformation.
///
/// This is a fast path for routing decisions that only need the model name.
/// Parses just enough to find the model field.
///
/// # Returns
///
/// - `Some(model)` if a model field was found
/// - `None` if parsing fails or no model field exists (e.g., Google format has model in URL)
///
/// # Examples
///
/// ```
/// use lingua::processing::transform::extract_model;
/// use bytes::Bytes;
///
/// let openai = Bytes::from(r#"{"model": "gpt-4", "messages": []}"#);
/// assert_eq!(extract_model(&openai), Some("gpt-4".to_string()));
///
/// let bedrock = Bytes::from(r#"{"modelId": "anthropic.claude-3", "messages": []}"#);
/// assert_eq!(extract_model(&bedrock), Some("anthropic.claude-3".to_string()));
/// ```
pub fn extract_model(input: &[u8]) -> Option<String> {
    let payload = parse_json_value(input).ok()?;

    // Try common model field names across providers
    payload
        .get("model") // OpenAI, Anthropic
        .or_else(|| payload.get("modelId")) // Bedrock
        .and_then(|v| v.as_str())
        .map(String::from)
}

// ============================================================================
// Request transformation
// ============================================================================

/// Transform a request payload to the target format.
///
/// This is the main entry point for request transformation. It:
/// 1. Parses the input bytes to detect the format
/// 2. If already valid for target format, returns the original bytes (zero-copy passthrough)
/// 3. Otherwise, transforms via universal format and serializes to bytes
///
/// # Arguments
///
/// * `input` - The incoming request as bytes
/// * `target_format` - The target provider format
/// * `model` - Optional model name to use for the transformed target request
///
/// # Returns
///
/// * `Ok(TransformResult::PassThrough(bytes))` - Payload is already valid, returns original bytes
/// * `Ok(TransformResult::Transformed { bytes, source_format })` - Transformed to target format
/// * `Err(TransformError)` - If transformation fails
///
/// # Examples
///
/// ```
/// use lingua::processing::transform::transform_request;
/// use lingua::capabilities::ProviderFormat;
/// use bytes::Bytes;
///
/// let openai_payload = Bytes::from(r#"{"model": "gpt-4", "messages": [{"role": "user", "content": "Hello"}]}"#);
///
/// // Transform to Anthropic format
/// let result = transform_request(openai_payload, ProviderFormat::Anthropic, None).unwrap();
/// let output_bytes = result.into_bytes();
/// ```
/// Returns `true` when a Chat Completions request should be redirected to the Responses API.
///
/// The `/v1/chat/completions` endpoint rejects requests that combine `reasoning_effort`
/// with function `tools` for certain models (e.g. `gpt-5.4-mini`). The Responses API
/// (`/v1/responses`) supports this combination, so we upgrade the target automatically.
#[cfg(feature = "openai")]
fn chat_completions_needs_responses_upgrade(payload: &Value) -> bool {
    let has_reasoning_effort = payload
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|e| e != "none");

    let has_tools = payload
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| !t.is_empty());

    has_reasoning_effort && has_tools
}

#[cfg(feature = "openai")]
fn chat_completions_model_disables_responses_upgrade(model: &str) -> bool {
    model.starts_with("gemini-") || model.starts_with("models/gemini-")
}

#[cfg(feature = "openai")]
fn chat_completions_request_model(request_bytes: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct RequestModel {
        model: Option<String>,
    }

    parse_json::<RequestModel>(request_bytes)
        .ok()
        .and_then(|request| request.model)
}

#[cfg(feature = "openai")]
fn chat_completions_upgrade_model(
    model: Option<&str>,
    request_model: Option<&str>,
) -> Option<String> {
    if let Some(model) = model {
        return Some(model.to_string());
    }

    request_model.map(str::to_string)
}

/// Claude Code prepends a billing-attribution text block to the front of the
/// system prompt (`x-anthropic-billing-header: ...; cch=<hash>;`). The trailing
/// hash changes every turn, so when a request is routed to a non-Anthropic
/// provider the block busts the provider's prompt-prefix cache for no benefit.
/// We strip it for non-Anthropic targets; Anthropic targets keep it intact.
const CLAUDE_CODE_BILLING_PREFIX: &str = "x-anthropic-billing-header:";

fn system_content_is_empty(content: &UserContent) -> bool {
    match content {
        UserContent::Array(parts) => parts.is_empty(),
        UserContent::String(text) => text.trim().is_empty(),
    }
}

fn drop_leading_marker_line(text: &str) -> String {
    match text.split_once('\n') {
        Some((_, rest)) => rest.trim_start_matches('\n').to_string(),
        None => String::new(),
    }
}

/// Remove Claude Code's billing-attribution block from system messages. The
/// billing marker is normally its own leading text block, but it can also share
/// a block with real instructions (`"x-anthropic-billing-header: ...\nYou are
/// helpful"`); in that case we drop only the marker line and keep the rest. A
/// system message left empty solely by this removal is dropped so we don't emit
/// a stray empty system prompt downstream.
fn strip_claude_code_attribution(req: &mut UniversalRequest) {
    let mut empty_after_strip: Vec<usize> = Vec::new();
    for (idx, message) in req.messages.iter_mut().enumerate() {
        let Message::System { content } = message else {
            continue;
        };
        let stripped = match content {
            UserContent::Array(parts) => {
                let mut stripped = false;
                parts.retain_mut(|part| {
                    let UserContentPart::Text(text) = part else {
                        return true;
                    };
                    if !text
                        .text
                        .trim_start()
                        .starts_with(CLAUDE_CODE_BILLING_PREFIX)
                    {
                        return true;
                    }
                    stripped = true;
                    text.text = drop_leading_marker_line(&text.text);
                    !text.text.trim().is_empty()
                });
                stripped
            }
            UserContent::String(text) => {
                if text.trim_start().starts_with(CLAUDE_CODE_BILLING_PREFIX) {
                    *text = drop_leading_marker_line(text);
                    true
                } else {
                    false
                }
            }
        };
        if stripped && system_content_is_empty(content) {
            empty_after_strip.push(idx);
        }
    }
    for idx in empty_after_strip.into_iter().rev() {
        req.messages.remove(idx);
    }
}

/// Apply target-specific request normalization to a universal request.
pub fn normalize_universal_request_for_target(
    request: &mut UniversalRequest,
    target_format: ProviderFormat,
) {
    if !target_format.is_anthropic() {
        strip_claude_code_attribution(request);
    }
}

/// Options for [`transform_request_with_options`].
#[derive(Debug, Clone, Copy)]
pub struct RequestTransformOptions {
    /// Redirect Chat Completions requests that combine `reasoning_effort` with tools to the
    /// Responses API. Disable for targets whose Chat Completions endpoint accepts both.
    pub upgrade_reasoning_tools_to_responses: bool,
}

impl Default for RequestTransformOptions {
    fn default() -> Self {
        Self {
            upgrade_reasoning_tools_to_responses: true,
        }
    }
}

pub fn transform_request(
    input: Bytes,
    target_format: ProviderFormat,
    model: Option<&str>,
) -> Result<RequestTransformResult, TransformError> {
    transform_request_with_options(
        input,
        target_format,
        model,
        RequestTransformOptions::default(),
    )
}

pub fn transform_request_with_options(
    input: Bytes,
    target_format: ProviderFormat,
    model: Option<&str>,
    options: RequestTransformOptions,
) -> Result<RequestTransformResult, TransformError> {
    #[cfg(not(feature = "openai"))]
    let _ = options;
    let parsed = parse_json_body(input)?;
    let payload = parsed.value;
    let request_bytes = parsed.bytes;

    let source_adapter = detect_adapter(&payload, DetectKind::Request)?;

    #[cfg(feature = "openai")]
    let request_model = chat_completions_request_model(&request_bytes);
    #[cfg(feature = "openai")]
    let upgrade_model = chat_completions_upgrade_model(model, request_model.as_deref());
    #[cfg(not(feature = "openai"))]
    let request_model: Option<String> = None;
    #[cfg(not(feature = "openai"))]
    let upgrade_model = model.map(str::to_string);

    // Upgrade ChatCompletions → Responses when reasoning_effort + tools are
    // both present, except for OpenAI-compatible providers that do not support
    // the Responses API.
    #[cfg(feature = "openai")]
    let target_format = if target_format == ProviderFormat::ChatCompletions
        && options.upgrade_reasoning_tools_to_responses
        && chat_completions_needs_responses_upgrade(&payload)
        && !upgrade_model
            .as_deref()
            .is_some_and(chat_completions_model_disables_responses_upgrade)
    {
        ProviderFormat::Responses
    } else {
        target_format
    };

    let source_format = source_adapter.format();
    let target_adapter = adapter_for_format(target_format)
        .ok_or(TransformError::UnsupportedTargetFormat(target_format))?;
    let requires_json_response = source_adapter.request_requires_json_response(&payload)?;

    if source_format == target_format
        && !request_model_needs_forced_translation(request_model.as_deref(), model, target_format)
        && target_adapter.detect_passthrough_request(&payload)
    {
        return Ok(RequestTransformResult {
            result: TransformResult::PassThrough(request_bytes),
            requires_json_response,
        });
    }

    let mut universal = source_adapter.request_to_universal(payload)?;

    if let Some(model) = model {
        universal.model = Some(model.to_string());
    }

    normalize_universal_request_for_target(&mut universal, target_format);

    // Apply target provider defaults (e.g., Anthropic's required max_tokens)
    target_adapter.apply_defaults(&mut universal);

    // Convert to target format (validation happens in adapter)
    let transformed = target_adapter.request_from_universal(&universal)?;

    let bytes = crate::serde_json::to_vec(&transformed)
        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;

    Ok(RequestTransformResult {
        result: TransformResult::Transformed {
            bytes: Bytes::from(bytes),
            source_format,
            actual_target_format: target_format,
        },
        requires_json_response,
    })
}

/// Parse a request payload into Lingua's universal request representation.
///
/// Unlike [`transform_request`], this does not apply target-provider defaults,
/// model overrides, or same-format passthrough. It only detects the source
/// request format and converts the payload to universal messages and params.
pub fn request_to_universal(input: Bytes) -> Result<UniversalRequest, TransformError> {
    let parsed = parse_json_body(input)?;
    let source_adapter = detect_adapter(&parsed.value, DetectKind::Request)?;
    source_adapter.request_to_universal(parsed.value)
}

// ============================================================================
// Response transformation
// ============================================================================

fn merge_responses_output_parts_for_chat_completions(messages: Vec<Message>) -> Vec<Message> {
    let mut merged = Vec::with_capacity(messages.len());

    for message in messages {
        let should_merge = matches!(merged.last(), Some(Message::Assistant { .. }))
            && matches!(message, Message::Assistant { .. });

        if !should_merge {
            merged.push(message);
            continue;
        }

        let Some(previous) = merged.pop() else {
            merged.push(message);
            continue;
        };

        let Message::Assistant {
            content: AssistantContent::Array(reasoning_parts),
            id: reasoning_id,
        } = previous
        else {
            merged.push(previous);
            merged.push(message);
            continue;
        };

        let Message::Assistant {
            content: next_content,
            id: next_id,
        } = message
        else {
            merged.push(Message::Assistant {
                content: AssistantContent::Array(reasoning_parts),
                id: reasoning_id,
            });
            merged.push(message);
            continue;
        };

        let mut combined_parts = reasoning_parts;
        match next_content {
            AssistantContent::Array(parts) => combined_parts.extend(parts),
            AssistantContent::String(text) => {
                combined_parts.push(AssistantContentPart::Text(TextContentPart {
                    text,
                    encrypted_content: None,
                    cache_control: None,
                    provider_options: None,
                }));
            }
        }

        merged.push(Message::Assistant {
            content: AssistantContent::Array(combined_parts),
            id: next_id.or(reasoning_id),
        });
    }

    merged
}

/// Transform a response payload from one format to another.
///
/// # Arguments
///
/// * `input` - The source response as bytes
/// * `target_format` - The target provider format
///
/// # Returns
///
/// * `Ok(TransformResult::PassThrough(bytes))` - Response is already valid for target format
/// * `Ok(TransformResult::Transformed { bytes, source_format })` - Transformed response
/// * `Err(TransformError)` - If transformation fails
pub fn transform_response(
    input: Bytes,
    target_format: ProviderFormat,
) -> Result<ResponseTransformResult, TransformError> {
    let parsed = parse_json_body(input)?;
    let response = parsed.value;
    let response_bytes = parsed.bytes;

    let source_adapter = detect_adapter(&response, DetectKind::Response)?;
    let source_format = source_adapter.format();

    if source_format == target_format {
        return Ok(ResponseTransformResult {
            result: TransformResult::PassThrough(response_bytes),
            parsable_info: ParsableResponseInfo::valid(),
            served: ServedInfo::default(),
        });
    }

    let mut universal_resp = source_adapter.response_to_universal(response)?;
    if source_format == ProviderFormat::Responses
        && matches!(
            target_format,
            ProviderFormat::ChatCompletions | ProviderFormat::Google
        )
    {
        universal_resp.messages =
            merge_responses_output_parts_for_chat_completions(universal_resp.messages);
    }
    let parsable_info = universal_resp.parsable_info();

    let target_adapter = adapter_for_format(target_format)
        .ok_or(TransformError::UnsupportedTargetFormat(target_format))?;

    let transformed = target_adapter.response_from_universal(&universal_resp)?;
    let served = ServedInfo {
        service_tier: universal_resp.served_service_tier,
        speed: universal_resp.served_speed,
        inference_geo: universal_resp.inference_geo.take(),
    };

    let bytes = crate::serde_json::to_vec(&transformed)
        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;

    Ok(ResponseTransformResult {
        result: TransformResult::Transformed {
            bytes: Bytes::from(bytes),
            source_format,
            actual_target_format: target_format,
        },
        parsable_info,
        served,
    })
}

/// Parse a response to UniversalResponse without re-serializing.
///
/// This is useful when you need to extract data from the universal representation
/// (e.g., usage metrics) before converting to a target format.
///
/// # Arguments
///
/// * `input` - The source response as bytes (any supported provider format)
///
/// # Returns
///
/// * `Ok(UniversalResponse)` - The parsed universal response
/// * `Err(TransformError)` - If parsing fails
pub fn response_to_universal(input: Bytes) -> Result<UniversalResponse, TransformError> {
    let response = parse_json_value(&input)?;

    let source_adapter = detect_adapter(&response, DetectKind::Response)?;
    source_adapter.response_to_universal(response)
}

// ============================================================================
// Streaming transformation
// ============================================================================

/// Transform a streaming chunk from one format to another.
///
/// This handles per-event transformation for streaming responses. Each event
/// is processed independently (stateless).
///
/// # Arguments
///
/// * `input` - The source streaming chunk as bytes
/// * `target_format` - The target provider format
///
/// # Returns
///
/// * `Ok(TransformResult::PassThrough(bytes))` - Chunk is already valid for target format
/// * `Ok(TransformResult::Transformed { bytes, source_format })` - Transformed chunk
/// * `Err(TransformError)` - If transformation fails
pub fn transform_stream_chunk(
    input: Bytes,
    target_format: ProviderFormat,
) -> Result<TransformResult, TransformError> {
    let step = transform_stream_chunk_step(input, target_format, true, |_, _| {})?;
    match step.passthrough {
        Some(bytes) => Ok(TransformResult::PassThrough(bytes)),
        None => Ok(TransformResult::Transformed {
            bytes: encode_stream_chunk(step.universal.as_ref(), target_format)?,
            source_format: step.source_format,
            actual_target_format: target_format,
        }),
    }
}

fn extract_event_type(value: &Value) -> Option<String> {
    value
        .get("type")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

pub(crate) fn encode_stream_chunk(
    chunk: Option<&UniversalStreamChunk>,
    target_format: ProviderFormat,
) -> Result<Bytes, TransformError> {
    let target_adapter = adapter_for_format(target_format)
        .ok_or(TransformError::UnsupportedTargetFormat(target_format))?;
    match chunk {
        Some(chunk) => serialize_stream_value(&target_adapter.stream_from_universal(chunk)?),
        None => Ok(EMPTY_JSON.clone()),
    }
}

pub(crate) fn serialize_stream_value(value: &Value) -> Result<Bytes, TransformError> {
    Ok(Bytes::from(crate::serde_json::to_vec(value).map_err(
        |e| TransformError::SerializationFailed(e.to_string()),
    )?))
}

fn assistant_content_to_stream_delta(
    content: &AssistantContent,
) -> Result<UniversalStreamDelta, TransformError> {
    match content {
        AssistantContent::String(text) => Ok(UniversalStreamDelta {
            role: Some("assistant".to_string()),
            content: Some(text.clone()),
            ..Default::default()
        }),
        AssistantContent::Array(parts) => {
            let mut text = String::new();
            let mut reasoning = Vec::new();
            let mut tool_calls = Vec::new();
            let mut reasoning_signatures = Vec::new();
            let mut has_reasoning_signature = false;
            let mut has_tool_call_signature = false;

            for part in parts {
                match part {
                    AssistantContentPart::Text(text_part) => {
                        text.push_str(&text_part.text);
                    }
                    AssistantContentPart::Reasoning {
                        text,
                        encrypted_content,
                    } => {
                        reasoning.push(UniversalReasoningDelta {
                            content: Some(text.clone()),
                        });
                        if let Some(encrypted_content) = encrypted_content {
                            has_reasoning_signature = true;
                            reasoning_signatures.push(encrypted_content.clone());
                        }
                    }
                    AssistantContentPart::ToolCall {
                        tool_call_id,
                        tool_name,
                        arguments,
                        encrypted_content,
                        ..
                    } => {
                        if let Some(encrypted_content) = encrypted_content {
                            has_tool_call_signature = true;
                            reasoning_signatures.push(encrypted_content.clone());
                        }
                        let tool_call_index = tool_calls.len() as u32;
                        tool_calls.push(UniversalToolCallDelta {
                            index: Some(tool_call_index),
                            id: Some(tool_call_id.clone()),
                            call_type: Some("function".to_string()),
                            custom_tool_call: matches!(arguments, ToolCallArguments::Custom(_))
                                .then_some(true),
                            function: Some(UniversalToolFunctionDelta {
                                name: Some(tool_name.clone()),
                                arguments: Some(arguments.to_string()),
                            }),
                        });
                    }
                    AssistantContentPart::File { .. }
                    | AssistantContentPart::ToolResult { .. }
                    | AssistantContentPart::ToolDiscoveryCall { .. }
                    | AssistantContentPart::Program { .. }
                    | AssistantContentPart::ProgramOutput { .. } => {}
                }
            }

            if has_reasoning_signature && has_tool_call_signature {
                return Err(TransformError::FromUniversalFailed(
                    "full-response stream fallback cannot represent encrypted reasoning signatures attached to both reasoning and tool-call parts".to_string(),
                ));
            }

            Ok(UniversalStreamDelta {
                role: Some("assistant".to_string()),
                content: (!text.is_empty()).then_some(text),
                tool_calls,
                reasoning,
                reasoning_signature: UniversalReasoningSignature::from_values(reasoning_signatures),
            })
        }
    }
}

/// Whether a full response's assistant messages are alternative completions
/// (chat-completions `n > 1`) rather than output items of a single turn.
fn format_uses_multiple_choices(format: ProviderFormat) -> bool {
    matches!(format, ProviderFormat::ChatCompletions)
}

/// Combine per-message deltas from one assistant turn into a single delta.
fn merge_assistant_stream_deltas(deltas: Vec<UniversalStreamDelta>) -> UniversalStreamDelta {
    let mut merged = UniversalStreamDelta {
        role: Some("assistant".to_string()),
        ..Default::default()
    };
    let mut text = String::new();
    let mut reasoning_signatures = Vec::new();
    for delta in deltas {
        if let Some(content) = delta.content {
            text.push_str(&content);
        }
        merged.reasoning.extend(delta.reasoning);
        for mut tool_call in delta.tool_calls {
            tool_call.index = Some(merged.tool_calls.len() as u32);
            merged.tool_calls.push(tool_call);
        }
        if let Some(reasoning_signature) = delta.reasoning_signature {
            reasoning_signatures.extend(reasoning_signature.into_values());
        }
    }
    merged.content = (!text.is_empty()).then_some(text);
    merged.reasoning_signature = UniversalReasoningSignature::from_values(reasoning_signatures);
    merged
}

fn response_to_stream_chunk(
    response: UniversalResponse,
    source_format: ProviderFormat,
) -> Result<UniversalStreamChunk, TransformError> {
    let finish_reason = response.finish_reason.as_ref().map(ToString::to_string);
    let assistant_deltas = response
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::Assistant { content, .. } => Some(assistant_content_to_stream_delta(content)),
            Message::System { .. }
            | Message::Developer { .. }
            | Message::User { .. }
            | Message::Tool { .. }
            | Message::AdditionalTools { .. } => None,
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Formats without `n > 1` return one turn whose output items each become an
    // assistant message. Stream synthesis consumes a single choice, so those
    // items must be merged or everything after the first one is dropped.
    let choices = if format_uses_multiple_choices(source_format) {
        assistant_deltas
            .into_iter()
            .enumerate()
            .map(|(index, delta)| UniversalStreamChoice {
                index: index as u32,
                delta: Some(Value::from(delta)),
                finish_reason: finish_reason.clone(),
            })
            .collect()
    } else {
        if assistant_deltas.is_empty() {
            Vec::new()
        } else {
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(Value::from(merge_assistant_stream_deltas(assistant_deltas))),
                finish_reason,
            }]
        }
    };

    Ok(
        UniversalStreamChunk::new(response.id, response.model, choices, None, response.usage)
            .with_served_service_tier(response.served_service_tier)
            .with_served_speed(response.served_speed)
            .with_inference_geo(response.inference_geo),
    )
}

pub(crate) fn transform_stream_chunk_step(
    input: Bytes,
    target_format: ProviderFormat,
    allow_full_response_fallback: bool,
    normalize_native: impl FnOnce(ProviderFormat, &mut UniversalStreamChunk),
) -> Result<StreamTransformStep, TransformError> {
    let parsed = parse_json_body(input)?;
    let chunk = parsed.value;
    let chunk_bytes = parsed.bytes;

    let detection =
        detect_adapter_with_kind(&chunk, DetectKind::Stream, allow_full_response_fallback)?;
    let source_adapter = detection.adapter;
    let source_format = source_adapter.format();
    let source_is_native_stream = matches!(detection.kind, DetectKind::Stream);
    #[cfg(feature = "openai")]
    let responses_text_message_event = if source_is_native_stream
        && source_format == ProviderFormat::Responses
        && target_format == ProviderFormat::ChatCompletions
    {
        Some(responses_text_message_event(&chunk)?)
    } else {
        None
    };
    // Same-format native chunks pass through without universal conversion, so
    // provider-only fields that cannot cross providers stay byte-preserved.
    if source_format == target_format && source_is_native_stream {
        return Ok(StreamTransformStep {
            passthrough: Some(chunk_bytes),
            source_format,
            source_is_native_stream,
            universal: None,
            event_type: extract_event_type(&chunk),
            #[cfg(feature = "openai")]
            responses_text_message_event,
        });
    }

    let universal = match detection.kind {
        DetectKind::Stream => source_adapter
            .stream_to_universal(chunk)?
            .map(|mut universal| {
                normalize_native(source_format, &mut universal);
                universal
            }),
        DetectKind::Response => {
            let response = source_adapter.response_to_universal(chunk)?;
            Some(response_to_stream_chunk(response, source_format)?)
        }
        DetectKind::Request => {
            unreachable!("stream detection never falls back to request payloads")
        }
    };

    Ok(StreamTransformStep {
        passthrough: None,
        source_format,
        source_is_native_stream,
        universal,
        event_type: None,
        #[cfg(feature = "openai")]
        responses_text_message_event,
    })
}
// ============================================================================
// Internal helpers
// ============================================================================

#[derive(Copy, Clone)]
enum DetectKind {
    Request,
    Response,
    Stream,
}

struct AdapterDetection {
    adapter: &'static dyn ProviderAdapter,
    kind: DetectKind,
}

fn detect_adapter(
    payload: &Value,
    kind: DetectKind,
) -> Result<&'static dyn ProviderAdapter, TransformError> {
    detect_adapter_with_kind(payload, kind, true).map(|detection| detection.adapter)
}

fn detect_adapter_with_kind(
    payload: &Value,
    kind: DetectKind,
    allow_full_response_fallback: bool,
) -> Result<AdapterDetection, TransformError> {
    let adapter = detect_adapter_exact(payload, kind);
    if let Some(adapter) = adapter {
        return Ok(AdapterDetection { adapter, kind });
    }

    // Vertex will possibly respond with a response payload for streaming requests, so we need to detect that.
    if matches!(kind, DetectKind::Stream)
        && allow_full_response_fallback
        && let Some(adapter) = detect_adapter_exact(payload, DetectKind::Response)
    {
        return Ok(AdapterDetection {
            adapter,
            kind: DetectKind::Response,
        });
    }

    Err(unable_to_detect_format_error(kind))
}

fn unable_to_detect_format_error(kind: DetectKind) -> TransformError {
    match kind {
        DetectKind::Request => TransformError::UnableToDetectRequestFormat,
        DetectKind::Response => TransformError::UnableToDetectResponseFormat,
        DetectKind::Stream => TransformError::UnableToDetectStreamFormat,
    }
}

fn detect_adapter_exact(payload: &Value, kind: DetectKind) -> Option<&'static dyn ProviderAdapter> {
    adapters()
        .iter()
        .find(|a| match kind {
            DetectKind::Request => a.detect_request(payload),
            DetectKind::Response => a.detect_response(payload),
            DetectKind::Stream => a.detect_stream_response(payload),
        })
        .map(|a| a.as_ref())
}

#[cfg(feature = "openai")]
fn request_model_needs_forced_translation(
    request_model: Option<&str>,
    override_model: Option<&str>,
    target: ProviderFormat,
) -> bool {
    if target != ProviderFormat::ChatCompletions {
        return false;
    }

    if request_model.map(model_needs_transforms).unwrap_or(false) {
        return true;
    }

    if override_model.map(model_needs_transforms).unwrap_or(false) {
        return true;
    }

    request_model.is_some_and(is_models_prefixed_gemini_model)
        && override_model.is_some_and(is_bare_gemini_model)
}

#[cfg(feature = "openai")]
fn is_models_prefixed_gemini_model(model: &str) -> bool {
    model.starts_with("models/gemini-")
}

#[cfg(feature = "openai")]
fn is_bare_gemini_model(model: &str) -> bool {
    model.starts_with("gemini-")
}

#[cfg(not(feature = "openai"))]
fn request_model_needs_forced_translation(
    _request_model: Option<&str>,
    _override_model: Option<&str>,
    _target: ProviderFormat,
) -> bool {
    false
}

/// Sanitize a payload for a target format by parsing and re-serializing.
///
/// This strips unknown fields that strict providers (like Anthropic) would reject.
pub fn sanitize_payload(input: Bytes, format: ProviderFormat) -> Result<Bytes, TransformError> {
    use crate::providers::anthropic::try_parse_anthropic;

    let payload = parse_json_value(&input)?;

    let sanitized = match format {
        ProviderFormat::Anthropic => {
            let parsed = try_parse_anthropic(&payload)
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
            crate::serde_json::to_value(parsed)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?
        }
        _ => payload,
    };

    let bytes = crate::serde_json::to_vec(&sanitized)
        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;

    Ok(Bytes::from(bytes))
}

pub fn parse_json_value(input: &[u8]) -> Result<Value, TransformError> {
    parse_json(input).map_err(|err| TransformError::DeserializationFailed(err.to_string()))
}

pub struct ParsedJsonBody {
    pub value: Value,
    pub bytes: Bytes,
}

pub fn parse_json_body(input: Bytes) -> Result<ParsedJsonBody, TransformError> {
    match serde_json::from_slice(&input) {
        Ok(value) => Ok(ParsedJsonBody {
            value,
            bytes: input,
        }),
        Err(original) => {
            let Some(repaired) = normalize_json_lone_surrogate_escapes(&input) else {
                return Err(TransformError::DeserializationFailed(original.to_string()));
            };

            let repaired = Bytes::from(repaired);
            let value = serde_json::from_slice(&repaired)
                .map_err(|err| TransformError::DeserializationFailed(err.to_string()))?;
            Ok(ParsedJsonBody {
                value,
                bytes: repaired,
            })
        }
    }
}

pub fn parse_json<T>(input: &[u8]) -> Result<T, serde_json::Error>
where
    T: DeserializeOwned,
{
    match serde_json::from_slice(input) {
        Ok(value) => Ok(value),
        Err(original) => {
            let Some(repaired) = normalize_json_lone_surrogate_escapes(input) else {
                return Err(original);
            };
            serde_json::from_slice(&repaired)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serde_json::json;
    use crate::universal::{ResponseRequirement, ServedServiceTier, UserContent, UserContentPart};

    fn to_bytes(value: &Value) -> Bytes {
        Bytes::from(crate::serde_json::to_vec(value).unwrap())
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn transform_response_reports_served_info_only_when_converting() {
        let anthropic = Bytes::from_static(
            br#"{"id":"msg_1","type":"message","role":"assistant","model":"claude","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1,"service_tier":"standard","speed":"fast","inference_geo":"us"}}"#,
        );
        let converted =
            transform_response(anthropic.clone(), ProviderFormat::ChatCompletions).unwrap();
        assert_eq!(
            converted.served,
            ServedInfo {
                service_tier: Some(ServedServiceTier::Standard),
                speed: Some(crate::universal::ServedSpeed::Fast),
                inference_geo: Some("us".to_string()),
            }
        );
        let passthrough = transform_response(anthropic, ProviderFormat::Anthropic).unwrap();
        assert!(passthrough.result.is_passthrough());
        assert!(passthrough.served.is_empty());
    }

    // Verify native and Playground requests agree on how Sonnet 5.5 skips up-front thinking.
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    #[test]
    fn sonnet_55_between_tools_requests() {
        let model = "claude-sonnet-5-5";
        let native = crate::serde_json::json!({
            "model": model,
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "Hello"}],
            "thinking": {"type": "between_tools"},
            "output_config": {"effort": "medium"}
        });
        let transform = |value: &Value, target| {
            transform_request(
                Bytes::from(crate::serde_json::to_vec(value).unwrap()),
                target,
                Some(model),
            )
        };
        assert!(
            transform(&native, ProviderFormat::Anthropic)
                .unwrap()
                .result
                .is_passthrough()
        );
        let chat = crate::serde_json::json!({
            "model": model,
            "max_tokens": 4096,
            "stream_options": {"include_usage": true},
            "messages": [{"role": "user", "content": "Hello"}],
            "reasoning_mode": "between_tools",
            "reasoning_effort": "medium"
        });
        let result = transform(&chat, ProviderFormat::Anthropic).unwrap();
        let body: Value = crate::serde_json::from_slice(&result.result.into_bytes()).unwrap();
        assert_eq!(body["thinking"], native["thinking"]);
        assert_eq!(body["output_config"], native["output_config"]);
        assert!(transform(&chat, ProviderFormat::ChatCompletions).is_err());
        let universal =
            request_to_universal(Bytes::from(crate::serde_json::to_vec(&native).unwrap())).unwrap();
        for target in [
            ProviderFormat::ChatCompletions,
            ProviderFormat::Responses,
            ProviderFormat::Converse,
            ProviderFormat::Google,
        ] {
            if let Some(adapter) = adapter_for_format(target) {
                assert!(matches!(
                    adapter.request_from_universal(&universal),
                    Err(TransformError::ValidationFailed { target: actual, .. }) if actual == target
                ));
            }
        }
        let mut with_budget = chat.clone();
        with_budget["reasoning_budget"] = crate::serde_json::json!(3000);
        assert!(matches!(
            transform(&with_budget, ProviderFormat::Anthropic),
            Err(TransformError::ToUniversalFailed(reason)) if reason.contains("reasoning_budget")
        ));
        let mut forced = chat;
        forced["tools"] = crate::serde_json::json!([{
            "type": "function",
            "function": {"name": "lookup", "parameters": {"type": "object"}}
        }]);
        forced["tool_choice"] = crate::serde_json::json!("required");
        assert!(matches!(
            transform(&forced, ProviderFormat::Anthropic),
            Err(TransformError::ValidationFailed { reason, .. })
                if reason.contains("forced tool choice")
        ));
        forced["reasoning_effort"] = crate::serde_json::json!("xhigh");
        assert!(matches!(
            transform(&forced, ProviderFormat::Anthropic),
            Err(TransformError::ValidationFailed { reason, .. })
                if reason.contains("low, medium, or high")
        ));
    }

    #[test]
    fn transform_request_preserves_tool_schema_property_order() {
        let input = Bytes::from_static(
            br#"{
                "model":"gpt-5.6-luna",
                "messages":[{"role":"user","content":"Classify this message."}],
                "tools":[{
                    "type":"function",
                    "function":{
                        "name":"select_choice",
                        "parameters":{
                            "type":"object",
                            "properties":{
                                "reasons":{
                                    "type":"object",
                                    "properties":{
                                        "zeta":{"type":"string"},
                                        "alpha":{"type":"string"}
                                    }
                                },
                                "choice":{"type":"string"}
                            },
                            "required":["reasons","choice"]
                        }
                    }
                }]
            }"#,
        );
        let transformed = transform_request(input, ProviderFormat::Responses, None).unwrap();
        let output = std::str::from_utf8(transformed.as_bytes()).unwrap();

        assert!(output.contains(r#""properties":{"reasons":"#), "{output}");
        assert!(output.contains(r#""properties":{"zeta":"#), "{output}");
    }

    fn assert_requires_json_response(
        payload: Value,
        provider: ProviderFormat,
        expected: bool,
        name: &str,
    ) {
        let result = transform_request(to_bytes(&payload), provider, None).expect(name);
        assert_eq!(result.requires_json_response, expected, "{name}");
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic", feature = "google"))]
    fn test_transform_request_requires_json_response() {
        assert_requires_json_response(
            json!({
                "model": "gpt-4",
                "messages": [{"role": "user", "content": "hello"}],
                "response_format": {"type": "json_object"}
            }),
            ProviderFormat::ChatCompletions,
            true,
            "openai chat json_object",
        );
        assert_requires_json_response(
            json!({
                "model": "gpt-4",
                "messages": [{"role": "user", "content": "hello"}],
                "response_format": {
                    "type": "json_schema",
                    "json_schema": {"name": "answer", "schema": {"type": "object"}}
                }
            }),
            ProviderFormat::ChatCompletions,
            true,
            "openai chat json_schema",
        );
        assert_requires_json_response(
            json!({
                "model": "gpt-5-mini",
                "input": "hello",
                "text": {"format": {"type": "json_object"}}
            }),
            ProviderFormat::Responses,
            true,
            "responses json_object",
        );
        assert_requires_json_response(
            json!({
                "model": "claude-haiku-4-5",
                "messages": [{"role": "user", "content": "hello"}],
                "max_tokens": 100,
                "output_format": {
                    "type": "json_schema",
                    "schema": {"type": "object"}
                }
            }),
            ProviderFormat::Anthropic,
            true,
            "anthropic output_format json_schema",
        );
        assert_requires_json_response(
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
                "generationConfig": {"responseMimeType": "application/json"}
            }),
            ProviderFormat::Google,
            true,
            "google generationConfig json",
        );
        assert_requires_json_response(
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
                "config": {"responseMimeType": "application/json"}
            }),
            ProviderFormat::Google,
            true,
            "google sdk config json",
        );
        assert_requires_json_response(
            json!({
                "model": "gpt-4",
                "messages": [{"role": "user", "content": "hello"}],
                "response_format": {"type": "text"}
            }),
            ProviderFormat::ChatCompletions,
            false,
            "explicit text",
        );
        assert_requires_json_response(
            json!({
                "model": "gpt-4",
                "messages": [{"role": "user", "content": "hello"}]
            }),
            ProviderFormat::ChatCompletions,
            false,
            "absent response format",
        );
    }

    fn last_user_text(request: &UniversalRequest) -> Option<&str> {
        request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::User { content } => match content {
                    UserContent::String(text) => Some(text.as_str()),
                    UserContent::Array(parts) => parts.iter().find_map(|part| match part {
                        UserContentPart::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    }),
                },
                _ => None,
            })
    }

    #[test]
    fn test_extract_model_openai() {
        let input = br#"{"model": "gpt-4", "messages": []}"#;
        assert_eq!(extract_model(input), Some("gpt-4".to_string()));
    }

    #[test]
    fn test_extract_model_bedrock() {
        let input = br#"{"modelId": "anthropic.claude-3", "messages": []}"#;
        assert_eq!(extract_model(input), Some("anthropic.claude-3".to_string()));
    }

    #[test]
    fn test_extract_model_google() {
        // Google format doesn't have model in body
        let input = br#"{"contents": []}"#;
        assert_eq!(extract_model(input), None);
    }

    #[test]
    fn test_extract_model_invalid_json() {
        let input = br#"not valid json"#;
        assert_eq!(extract_model(input), None);
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_passthrough() {
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let input = to_bytes(&payload);
        let input_ptr = input.as_ptr();

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        // Should be passthrough
        assert!(result.is_passthrough());

        // Should return the exact same bytes (pointer equality)
        let output = result.into_bytes();
        assert_eq!(output.as_ptr(), input_ptr);
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_passthrough_with_identical_model_override() {
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "name": "example_user", "content": "Hello"}]
        });
        let input = to_bytes(&payload);
        let input_ptr = input.as_ptr();

        let result =
            transform_request(input, ProviderFormat::ChatCompletions, Some("gpt-4")).unwrap();

        assert!(result.is_passthrough());
        let output = result.into_bytes();
        assert_eq!(output.as_ptr(), input_ptr);

        let parsed: Value = crate::serde_json::from_slice(&output).unwrap();
        assert_eq!(
            parsed["messages"][0].get("name").and_then(Value::as_str),
            Some("example_user")
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_passthrough_repairs_lone_surrogate() {
        let input = Bytes::from_static(
            br#"{"model":"gpt-4","messages":[{"role":"user","content":"bad \uD83D text"}]}"#,
        );
        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        assert!(result.is_passthrough());
        let output = result.into_bytes();
        assert_eq!(
            output,
            Bytes::from_static(
                br#"{"model":"gpt-4","messages":[{"role":"user","content":"bad \uFFFD text"}]}"#
            )
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_responses_string_input_to_chat_completions() {
        let payload = json!({
            "model": "gpt-5-mini",
            "input": "Write a haiku about the ocean.",
            "max_output_tokens": 256,
            "temperature": 0.7,
            "stream": false
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(result.source_format(), Some(ProviderFormat::Responses));

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(output.get("input"), None);
        assert_eq!(
            output.get("messages"),
            Some(&json!([
                { "role": "user", "content": "Write a haiku about the ocean." }
            ]))
        );
        assert_eq!(
            output.get("max_completion_tokens").and_then(Value::as_i64),
            Some(256)
        );
        assert_eq!(output.get("temperature"), None);
        assert_eq!(output.get("stream").and_then(Value::as_bool), Some(false));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_request_to_universal_chat_completions_messages() {
        let payload = json!({
            "model": "gpt-5-mini",
            "messages": [
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": "middle"},
                {"role": "user", "content": "last"}
            ]
        });

        let request = request_to_universal(to_bytes(&payload)).unwrap();

        assert_eq!(request.model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(last_user_text(&request), Some("last"));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_request_to_universal_responses_string_input() {
        let payload = json!({
            "model": "gpt-5-mini",
            "input": "Reply with exactly: codex trace ok"
        });

        let request = request_to_universal(to_bytes(&payload)).unwrap();

        assert_eq!(request.model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(
            last_user_text(&request),
            Some("Reply with exactly: codex trace ok")
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_request_to_universal_responses_input_items() {
        let payload = json!({
            "model": "gpt-5-mini",
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "Reply with exactly: codex trace ok"}]
            }]
        });

        let request = request_to_universal(to_bytes(&payload)).unwrap();

        assert_eq!(request.model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(
            last_user_text(&request),
            Some("Reply with exactly: codex trace ok")
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_request_to_universal_responses_tools_reasoning_input_items() {
        let payload = json!({
            "model": "gpt-5-mini",
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "Explain brainstore/query"}]
            }],
            "tools": [{
                "type": "function",
                "name": "shell",
                "description": "Run a shell command",
                "parameters": {
                    "type": "object",
                    "properties": {"cmd": {"type": "string"}},
                    "required": ["cmd"]
                }
            }],
            "reasoning": {"effort": "medium"}
        });

        let request = request_to_universal(to_bytes(&payload)).unwrap();

        assert_eq!(request.model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(last_user_text(&request), Some("Explain brainstore/query"));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_legacy_prompt_chat_completions_to_messages() {
        let payload = json!({
            "model": "gpt-4o",
            "prompt": "Write a haiku about the ocean.",
            "max_tokens": 256,
            "temperature": 0.7,
            "stream": false
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(output.get("prompt"), None);
        assert_eq!(
            output.get("messages"),
            Some(&json!([
                { "role": "user", "content": "Write a haiku about the ocean." }
            ]))
        );
        assert_eq!(output.get("max_tokens").and_then(Value::as_i64), Some(256));
        assert_eq!(output.get("temperature").and_then(Value::as_f64), Some(0.7));
        assert_eq!(output.get("stream").and_then(Value::as_bool), Some(false));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_legacy_prompt_chat_completions_rejects_completion_only_params() {
        let payload = json!({
            "model": "gpt-4o",
            "prompt": "Write a haiku about the ocean.",
            "suffix": "End with a title.",
            "max_tokens": 256
        });
        let input = to_bytes(&payload);

        let err = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap_err();

        assert!(
            matches!(err, TransformError::ToUniversalFailed(reason) if reason.contains("suffix"))
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_legacy_prompt_chat_completions_rejects_null_completion_only_params() {
        let payload = json!({
            "model": "gpt-4o",
            "prompt": "Write a haiku about the ocean.",
            "suffix": null,
            "max_tokens": 256
        });
        let input = to_bytes(&payload);

        let err = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap_err();

        assert!(
            matches!(err, TransformError::ToUniversalFailed(reason) if reason.contains("suffix"))
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_legacy_prompt_chat_completions_rejects_numeric_logprobs() {
        let payload = json!({
            "model": "gpt-4o",
            "prompt": "Write a haiku about the ocean.",
            "logprobs": 5,
            "max_tokens": 256
        });
        let input = to_bytes(&payload);

        let err = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap_err();

        assert!(
            matches!(err, TransformError::ToUniversalFailed(reason) if reason.contains("logprobs"))
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_preserves_suffix_messages_in_chat_rewrite() {
        let payload = json!({
            "model": "brain-facet-1",
            "messages": [
                { "role": "system", "content": "Classify each request." },
                {
                    "role": "user",
                    "content": "Shared preprocessed conversation text for topic facets."
                }
            ],
            "suffix_messages": [
                [{ "role": "user", "content": "Does this mention billing?" }],
                [{ "role": "user", "content": "Does this mention deployment?" }]
            ],
            "stream": false,
            "max_tokens": 20000,
            "chat_template_kwargs": { "enable_thinking": false }
        });
        let input = to_bytes(&payload);

        let result =
            transform_request(input, ProviderFormat::ChatCompletions, Some("gpt-5-nano")).unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(
            output.get("model").and_then(Value::as_str),
            Some("gpt-5-nano")
        );
        assert!(output.get("max_tokens").is_none());
        assert_eq!(
            output.get("max_completion_tokens").and_then(Value::as_i64),
            Some(20000)
        );
        assert_eq!(
            output.get("suffix_messages"),
            payload.get("suffix_messages")
        );
        assert_eq!(
            output.get("chat_template_kwargs"),
            payload.get("chat_template_kwargs")
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_rejects_truncated_unicode_escape() {
        let input = Bytes::from_static(
            br#"{"model":"gpt-4","messages":[{"role":"user","content":"bad \uD83"}]}"#,
        );
        let result = transform_request(input, ProviderFormat::ChatCompletions, None);

        assert!(matches!(
            result.unwrap_err(),
            TransformError::DeserializationFailed(_)
        ));
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_openai_to_anthropic() {
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Anthropic, None).unwrap();

        // Should be transformed
        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        // Parse output and verify
        let output_bytes = result.into_bytes();
        let output: Value = crate::serde_json::from_slice(&output_bytes).unwrap();

        // Should have max_tokens added (Anthropic default)
        assert!(output.get("max_tokens").is_some());
        // Should have messages
        assert!(output.get("messages").is_some());
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_responses_fast_service_tier_to_anthropic() {
        let payload = json!({
            "model": "gpt-5.6-sol",
            "input": [{"role": "user", "content": "Hello"}],
            "service_tier": "fast"
        });

        let error = transform_request(to_bytes(&payload), ProviderFormat::Anthropic, None)
            .expect_err("Anthropic must reject an unrepresentable service tier");

        assert!(matches!(
            error,
            TransformError::FromUniversalFailed(message)
                if message == "Anthropic does not support service_tier 'fast'"
        ));
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_responses_discovery_tools_to_anthropic() {
        let payload = json!({
            "model": "gpt-5.5",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": "Find the available tools."
                },
                {
                    "type": "tool_search_call",
                    "call_id": "call_tool_search_123",
                    "status": "completed",
                    "execution": "client",
                    "arguments": {}
                },
                {
                    "type": "tool_search_output",
                    "call_id": "call_tool_search_123",
                    "status": "completed",
                    "execution": "client",
                    "tools": [
                        {
                            "type": "function",
                            "name": "search_docs",
                            "description": "Search docs.",
                            "strict": true,
                            "parameters": {
                                "type": "object",
                                "properties": {},
                                "additionalProperties": false
                            }
                        }
                    ]
                }
            ],
            "tools": [
                {
                    "type": "namespace",
                    "name": "search_code",
                    "description": "Deferred code search tools.",
                    "tools": [
                        {
                            "type": "function",
                            "name": "search_code",
                            "description": "Search code.",
                            "strict": true,
                            "parameters": {
                                "type": "object",
                                "properties": {},
                                "additionalProperties": false
                            },
                            "defer_loading": true
                        }
                    ]
                },
                { "type": "tool_search" }
            ]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Anthropic, None).unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(result.source_format(), Some(ProviderFormat::Responses));

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        let tools = output
            .get("tools")
            .and_then(Value::as_array)
            .expect("tools should be emitted");

        assert!(tools.iter().any(|tool| {
            tool.get("type").and_then(Value::as_str) == Some("tool_search_tool_regex_20251119")
                && tool.get("name").and_then(Value::as_str) == Some("tool_search_tool_regex")
        }));
        assert!(tools.iter().any(|tool| {
            tool.get("name").and_then(Value::as_str) == Some("search_code")
                && tool.get("defer_loading").and_then(Value::as_bool) == Some(true)
        }));
        assert!(
            !tools
                .iter()
                .any(|tool| tool.get("type").and_then(Value::as_str) == Some("namespace"))
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_strips_sampling_for_new_claude_models() {
        use crate::providers::anthropic::generated::CreateMessageParams;

        for model in ["claude-haiku-5-5", "claude-future-6"] {
            for payload in [
                json!({
                    "model": "gpt-4o-mini",
                    "messages": [{"role": "user", "content": "Say hi."}],
                    "max_completion_tokens": 1024,
                    "temperature": 0.7,
                    "top_p": 0.9
                }),
                json!({
                    "model": "gpt-4o-mini",
                    "input": "Say hi.",
                    "max_output_tokens": 1024,
                    "temperature": 0.7,
                    "top_p": 0.9
                }),
            ] {
                let result =
                    transform_request(to_bytes(&payload), ProviderFormat::Anthropic, Some(model))
                        .unwrap();
                let output: CreateMessageParams =
                    crate::serde_json::from_slice(result.as_bytes()).unwrap();
                assert_eq!(output.model, model);
                assert_eq!(output.max_tokens, 1024);
                assert_eq!(output.messages.len(), 1);
                assert_eq!(output.temperature, None);
                assert_eq!(output.top_p, None);
                assert_eq!(output.top_k, None);
                assert!(output.thinking.is_none());
            }
        }
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_openai_system_role_to_anthropic_top_level_system() {
        let payload = json!({
            "model": "claude-haiku-4-5-20251001",
            "max_tokens": 50,
            "messages": [
                {"role": "system", "content": "You are a helpful assistant."},
                {"role": "user", "content": "Say hello."}
            ]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Anthropic, None).unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(
            output.get("system").and_then(Value::as_str),
            Some("You are a helpful assistant.")
        );
        let messages = output
            .get("messages")
            .and_then(Value::as_array)
            .expect("messages should be an array");
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].get("role").and_then(Value::as_str),
            Some("user")
        );
    }

    #[test]
    #[cfg(feature = "anthropic")]
    fn test_transform_request_opus_4_8_mid_conversation_system_passthrough() {
        let payload = json!({
            "model": "claude-opus-4-8",
            "max_tokens": 50,
            "messages": [
                {"role": "user", "content": "Review this function."},
                {"role": "system", "content": "From now on, include type annotations."}
            ]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Anthropic, None).unwrap();

        assert!(result.is_passthrough());
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_openai_empty_tools_not_detected_as_anthropic() {
        let payload = json!({
            "model": "gpt-5.5",
            "max_tokens": 1024,
            "messages": [
                {"role": "system", "content": "You are helpful."},
                {"role": "user", "content": "Hello"}
            ],
            "tools": []
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_claude_code_messages_to_openai() {
        let payload = json!({
            "model": "gpt-5.5",
            "max_tokens": 32000,
            "system": [
                {"type": "text", "text": "You are running inside Claude Code."},
                {
                    "type": "text",
                    "text": "Preserve the user's coding instructions.",
                    "cache_control": {"type": "ephemeral"}
                }
            ],
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "text",
                            "text": "hello world",
                            "cache_control": {"type": "ephemeral"}
                        }
                    ]
                },
                {"role": "system", "content": "Use the provided tools exactly."}
            ],
            "tools": [
                {
                    "name": "Read",
                    "description": "Read a file.",
                    "input_schema": {
                        "type": "object",
                        "properties": {"file_path": {"type": "string"}},
                        "required": ["file_path"],
                        "additionalProperties": false
                    }
                }
            ],
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "high"}
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(result.source_format(), Some(ProviderFormat::Anthropic));

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(output.get("model").and_then(Value::as_str), Some("gpt-5.5"));
        assert_eq!(
            output.get("max_completion_tokens").and_then(Value::as_i64),
            Some(32000)
        );
        assert!(output.get("max_tokens").is_none());
        assert_eq!(
            output.get("reasoning_effort").and_then(Value::as_str),
            Some("high")
        );
    }

    #[test]
    #[cfg(all(feature = "google", feature = "anthropic"))]
    fn test_transform_request_claude_code_messages_to_google() {
        let payload = json!({
            "model": "gemini-2.5-flash",
            "max_tokens": 1024,
            "system": [{"type": "text", "text": "You are running inside Claude Code."}],
            "messages": [
                {"role": "user", "content": "hello world"},
                {"role": "system", "content": "Use the provided tools exactly."}
            ],
            "thinking": {"type": "adaptive"}
        });
        let input = to_bytes(&payload);

        let result =
            transform_request(input, ProviderFormat::Google, Some("gemini-2.5-flash")).unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(result.source_format(), Some(ProviderFormat::Anthropic));

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(
            output.get("model").and_then(Value::as_str),
            Some("gemini-2.5-flash")
        );
        assert!(output.get("contents").is_some());
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_strip_claude_code_billing_header_to_openai() {
        let payload = json!({
            "model": "gpt-5.5",
            "max_tokens": 1024,
            "system": [
                {"type": "text", "text": "x-anthropic-billing-header: cc_version=1.2.3; cc_entrypoint=cli; cch=abc123;"},
                {
                    "type": "text",
                    "text": "You are running inside Claude Code.",
                    "cache_control": {"type": "ephemeral"}
                }
            ],
            "messages": [{"role": "user", "content": "hello world"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        assert!(!result.is_passthrough());
        let text = String::from_utf8(result.as_bytes().to_vec()).unwrap();
        assert!(
            !text.contains("x-anthropic-billing-header"),
            "billing header should be stripped for non-Anthropic targets: {text}"
        );
        assert!(text.contains("You are running inside Claude Code."));
    }

    #[test]
    #[cfg(feature = "anthropic")]
    fn test_preserve_claude_code_billing_header_to_anthropic() {
        let payload = json!({
            "model": "claude-opus-4-8",
            "max_tokens": 1024,
            "system": [
                {"type": "text", "text": "x-anthropic-billing-header: cc_version=1.2.3; cch=abc123;"},
                {"type": "text", "text": "You are running inside Claude Code."}
            ],
            "messages": [{"role": "user", "content": "hello world"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Anthropic, None).unwrap();

        let text = String::from_utf8(result.as_bytes().to_vec()).unwrap();
        assert!(
            text.contains("x-anthropic-billing-header"),
            "billing header must be preserved for Anthropic targets: {text}"
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_strip_claude_code_billing_header_combined_block_to_openai() {
        let payload = json!({
            "model": "gpt-5.5",
            "max_tokens": 1024,
            "system": [
                {
                    "type": "text",
                    "text": "x-anthropic-billing-header: cch=abc123;\nYou are running inside Claude Code."
                }
            ],
            "messages": [{"role": "user", "content": "hello world"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        let text = String::from_utf8(result.as_bytes().to_vec()).unwrap();
        assert!(
            !text.contains("x-anthropic-billing-header"),
            "billing line should be stripped from a combined block: {text}"
        );
        assert!(
            text.contains("You are running inside Claude Code."),
            "real instructions in a combined block must be preserved: {text}"
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_strip_claude_code_billing_header_string_system_to_openai() {
        let payload = json!({
            "model": "gpt-5.5",
            "max_tokens": 1024,
            "system": "x-anthropic-billing-header: cch=abc123;\nYou are running inside Claude Code.",
            "messages": [{"role": "user", "content": "hello world"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        let text = String::from_utf8(result.as_bytes().to_vec()).unwrap();
        assert!(
            !text.contains("x-anthropic-billing-header"),
            "billing header should be stripped from string system prompts: {text}"
        );
        assert!(text.contains("You are running inside Claude Code."));
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_openai_system_only_to_anthropic_rejected() {
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "system", "content": "Always say ok."}]
        });
        let input = to_bytes(&payload);

        let err = transform_request(input, ProviderFormat::Anthropic, None).unwrap_err();

        assert!(err.is_client_error());
        match err {
            TransformError::ValidationFailed { target, reason } => {
                assert_eq!(target, ProviderFormat::Anthropic);
                assert!(reason.contains("at least one non-system message"));
                assert!(reason.contains("system prompt alone cannot be sent"));
            }
            other => panic!("expected Anthropic validation failure, got {other:?}"),
        }
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_request_empty_openai_messages_to_anthropic_rejected() {
        let payload = json!({
            "model": "gpt-4",
            "messages": []
        });
        let input = to_bytes(&payload);

        let err = transform_request(input, ProviderFormat::Anthropic, None).unwrap_err();

        assert!(err.is_client_error());
        match err {
            TransformError::ValidationFailed { target, reason } => {
                assert_eq!(target, ProviderFormat::Anthropic);
                assert_eq!(
                    reason,
                    "Anthropic requires at least one message in 'messages'."
                );
            }
            other => panic!("expected Anthropic validation failure, got {other:?}"),
        }
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "google"))]
    fn test_transform_request_openai_system_only_to_google_rejected() {
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "system", "content": "Always say ok."}]
        });
        let input = to_bytes(&payload);

        let err = transform_request(input, ProviderFormat::Google, None).unwrap_err();

        assert!(err.is_client_error());
        match err {
            TransformError::ValidationFailed { target, reason } => {
                assert_eq!(target, ProviderFormat::Google);
                assert!(reason.contains("at least one non-system message"));
                assert!(reason.contains("system prompt alone cannot be sent"));
            }
            other => panic!("expected Google validation failure, got {other:?}"),
        }
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "google"))]
    fn test_transform_request_empty_openai_messages_to_google_rejected() {
        let payload = json!({
            "model": "gpt-4",
            "messages": []
        });
        let input = to_bytes(&payload);

        let err = transform_request(input, ProviderFormat::Google, None).unwrap_err();

        assert!(err.is_client_error());
        match err {
            TransformError::ValidationFailed { target, reason } => {
                assert_eq!(target, ProviderFormat::Google);
                assert_eq!(
                    reason,
                    "Google requires at least one message in 'contents'."
                );
            }
            other => panic!("expected Google validation failure, got {other:?}"),
        }
    }

    #[test]
    #[cfg(feature = "anthropic")]
    fn test_transform_request_anthropic_passthrough() {
        let payload = json!({
            "model": "claude-3-5-sonnet",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Anthropic, None).unwrap();

        // Should be passthrough
        assert!(result.is_passthrough());
    }

    #[test]
    fn test_transform_request_invalid_json() {
        let input = Bytes::from("not valid json");

        let result = transform_request(input, ProviderFormat::ChatCompletions, None);

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            TransformError::DeserializationFailed(_)
        ));
    }

    #[test]
    fn test_transform_request_unable_to_detect_mentions_request() {
        let input = Bytes::from_static(br#"{"not":"a supported request shape"}"#);

        let err = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap_err();

        assert!(matches!(err, TransformError::UnableToDetectRequestFormat));
        assert_eq!(err.to_string(), "Unable to detect request source format");
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_response() {
        // OpenAI response format
        let payload = json!({
            "id": "chatcmpl-123",
            "object": "chat.completion",
            "model": "gpt-4",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "Hello!"},
                "finish_reason": "stop"
            }]
        });
        let input = to_bytes(&payload);

        // Transform to Anthropic format
        let result = transform_response(input, ProviderFormat::Anthropic)
            .unwrap()
            .result;

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        // Verify output is valid JSON
        let output_bytes = result.into_bytes();
        let output: Value = crate::serde_json::from_slice(&output_bytes).unwrap();
        assert!(output.get("content").is_some() || output.get("choices").is_some());
    }

    #[test]
    fn test_transform_response_unable_to_detect_mentions_response() {
        let input = Bytes::from_static(br#"{"not":"a supported response shape"}"#);

        let err = transform_response(input, ProviderFormat::ChatCompletions).unwrap_err();

        assert!(matches!(err, TransformError::UnableToDetectResponseFormat));
        assert_eq!(err.to_string(), "Unable to detect response source format");
    }

    #[test]
    #[cfg(all(feature = "google", feature = "openai"))]
    fn test_transform_response_google_prompt_block_to_chat_completions() {
        let input = Bytes::from_static(br#"{"promptFeedback":{"blockReason":"SAFETY"}}"#);

        let result = transform_response(input, ProviderFormat::ChatCompletions)
            .unwrap()
            .result
            .into_bytes();
        let response: Value = crate::serde_json::from_slice(&result).unwrap();

        assert_eq!(response["choices"][0]["finish_reason"], "content_filter");
        assert_eq!(response["choices"][0]["message"]["role"], "assistant");
        assert!(response["choices"][0]["message"]["content"].is_null());
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_responses_distinct_reasoning_signatures_to_chat_completions() {
        let payload = json!({
            "id": "resp_123",
            "object": "response",
            "model": "gpt-5.6-luna",
            "status": "completed",
            "output": [
                {
                    "type": "reasoning",
                    "id": "rs_1",
                    "summary": [],
                    "encrypted_content": "signature_one"
                },
                {
                    "type": "message",
                    "id": "msg_1",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{
                        "type": "output_text",
                        "text": "I found the forecast."
                    }]
                },
                {
                    "type": "reasoning",
                    "id": "rs_2",
                    "summary": [],
                    "encrypted_content": "signature_two"
                },
                {
                    "type": "function_call",
                    "id": "fc_1",
                    "call_id": "call_1",
                    "name": "lookup_weather",
                    "arguments": "{}"
                }
            ]
        });

        let result = transform_response(to_bytes(&payload), ProviderFormat::ChatCompletions)
            .expect("distinct reasoning signatures should be preserved")
            .result
            .into_bytes();
        let response: Value = crate::serde_json::from_slice(&result).unwrap();

        assert_eq!(response["choices"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            response["choices"][0]["message"]["reasoning_signature"],
            json!(["signature_one", "signature_two"])
        );
        assert_eq!(
            response["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "lookup_weather"
        );
        assert_eq!(
            response["choices"][0]["message"]["content"],
            "I found the forecast."
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_stream_chunk_preserves_all_response_reasoning_signatures() {
        let payload = json!({
            "id": "resp_123",
            "object": "response",
            "model": "gpt-5.6-luna",
            "status": "completed",
            "output": [
                {
                    "type": "reasoning",
                    "id": "rs_1",
                    "summary": [],
                    "encrypted_content": "signature_one"
                },
                {
                    "type": "reasoning",
                    "id": "rs_2",
                    "summary": [],
                    "encrypted_content": "signature_two"
                },
                {
                    "type": "message",
                    "id": "msg_1",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{
                        "type": "output_text",
                        "text": "I found the forecast."
                    }]
                }
            ]
        });

        let result = transform_stream_chunk(to_bytes(&payload), ProviderFormat::ChatCompletions)
            .expect("all reasoning signatures should be preserved in the stream fallback")
            .into_bytes();
        let response: Value = crate::serde_json::from_slice(&result).unwrap();

        assert_eq!(
            response["choices"][0]["delta"]["reasoning_signature"],
            json!(["signature_one", "signature_two"])
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_stream_chunk_preserves_chat_tool_call_reasoning_signatures() {
        let payload = json!({
            "id": "chatcmpl_123",
            "object": "chat.completion",
            "model": "gpt-5.6-luna",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning_signature": ["signature_one", "signature_two"],
                    "tool_calls": [
                        {
                            "id": "call_1",
                            "type": "function",
                            "function": { "name": "first_tool", "arguments": "{}" }
                        },
                        {
                            "id": "call_2",
                            "type": "function",
                            "function": { "name": "second_tool", "arguments": "{}" }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        });

        let result = transform_stream_chunk(to_bytes(&payload), ProviderFormat::ChatCompletions)
            .expect("tool-call signatures should be preserved in the stream fallback")
            .into_bytes();
        let response: Value = crate::serde_json::from_slice(&result).unwrap();

        assert_eq!(
            response["choices"][0]["delta"]["reasoning_signature"],
            json!(["signature_one", "signature_two"])
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_stream_chunk_rejects_shared_reasoning_and_tool_call_signatures() {
        let payload = json!({
            "id": "chatcmpl_123",
            "object": "chat.completion",
            "model": "gpt-5.6-luna",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning": "I should call the tool.",
                    "reasoning_signature": "signature_one",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "lookup", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        });

        let error = transform_stream_chunk(to_bytes(&payload), ProviderFormat::ChatCompletions)
            .expect_err("shared reasoning and tool-call signatures should be rejected");

        assert!(
            error
                .to_string()
                .contains("attached to both reasoning and tool-call parts")
        );
    }

    #[test]
    #[cfg(all(feature = "google", feature = "openai"))]
    fn test_transform_stream_chunk_google_prompt_block_to_chat_completions() {
        let input =
            Bytes::from_static(br#"{"candidates":[],"promptFeedback":{"blockReason":"SAFETY"}}"#);

        let result = transform_stream_chunk(input, ProviderFormat::ChatCompletions)
            .unwrap()
            .into_bytes();
        let response: Value = crate::serde_json::from_slice(&result).unwrap();

        assert_eq!(response["choices"][0]["finish_reason"], "content_filter");
        assert_eq!(response["choices"][0]["delta"]["role"], "assistant");
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_stream_detection_falls_back_to_full_response() {
        let payload = json!({
            "id": "msg_test",
            "type": "message",
            "role": "assistant",
            "model": "claude-haiku-4-5",
            "content": [{
                "type": "text",
                "text": "Hello from Vertex"
            }],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 8,
                "output_tokens": 4
            }
        });

        assert!(detect_adapter_exact(&payload, DetectKind::Stream).is_none());

        let detection = detect_adapter_with_kind(&payload, DetectKind::Stream, true).unwrap();

        assert_eq!(detection.adapter.format(), ProviderFormat::Anthropic);
        assert!(matches!(detection.kind, DetectKind::Response));
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_stream_chunk_accepts_full_anthropic_message() {
        let payload = json!({
            "id": "msg_test",
            "type": "message",
            "role": "assistant",
            "model": "claude-haiku-4-5",
            "content": [{
                "type": "text",
                "text": "Hello from Vertex"
            }],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 8,
                "output_tokens": 4
            }
        });
        let input = to_bytes(&payload);

        let result = transform_stream_chunk(input, ProviderFormat::ChatCompletions).unwrap();
        let output_bytes = result.into_bytes();
        let output: Value = crate::serde_json::from_slice(&output_bytes).unwrap();

        assert_eq!(
            output
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|choices| choices.first())
                .and_then(|choice| choice.get("delta"))
                .and_then(|delta| delta.get("content"))
                .and_then(Value::as_str),
            Some("Hello from Vertex")
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_transform_stream_chunk_accepts_full_anthropic_tool_call_message() {
        let payload = json!({
            "id": "msg_test",
            "type": "message",
            "role": "assistant",
            "model": "claude-haiku-4-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_test",
                "name": "get_weather",
                "input": {
                    "location": "San Francisco, CA"
                }
            }],
            "stop_reason": "tool_use",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 8,
                "output_tokens": 4
            }
        });
        let input = to_bytes(&payload);

        let result = transform_stream_chunk(input, ProviderFormat::ChatCompletions).unwrap();
        let output_bytes = result.into_bytes();
        let output: Value = crate::serde_json::from_slice(&output_bytes).unwrap();

        let tool_call = output
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("delta"))
            .and_then(|delta| delta.get("tool_calls"))
            .and_then(Value::as_array)
            .and_then(|tool_calls| tool_calls.first())
            .unwrap();

        assert_eq!(
            tool_call
                .get("function")
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str),
            Some("get_weather")
        );
        assert_eq!(
            output
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|choices| choices.first())
                .and_then(|choice| choice.get("finish_reason"))
                .and_then(Value::as_str),
            Some("tool_calls")
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_response_to_stream_chunk_preserves_responses_custom_tool_call() {
        let response = UniversalResponse {
            id: None,
            id_format: None,
            model: Some("gpt-5.6-terra".to_string()),
            messages: vec![Message::Assistant {
                id: None,
                content: AssistantContent::Array(vec![AssistantContentPart::ToolCall {
                    tool_call_id: "call_custom".to_string(),
                    tool_name: "exec".to_string(),
                    arguments: ToolCallArguments::Custom("await tools.exec();".to_string()),
                    status: None,
                    caller: None,
                    encrypted_content: None,
                    provider_options: None,
                    provider_executed: None,
                }]),
            }],
            usage: None,
            served_service_tier: Some(ServedServiceTier::Priority),
            served_speed: None,
            inference_geo: None,
            finish_reason: None,
            finish_reasons: Vec::new(),
        };

        let chunk = response_to_stream_chunk(response, ProviderFormat::Responses).unwrap();
        assert_eq!(chunk.served_service_tier, Some(ServedServiceTier::Priority));
        let output = crate::providers::openai::responses_adapter::ResponsesAdapter
            .stream_from_universal(&chunk)
            .unwrap();

        assert_eq!(output["type"], json!("response.output_item.added"));
        assert_eq!(output["item"]["type"], json!("custom_tool_call"));
        assert_eq!(output["item"]["input"], json!(""));
        assert_eq!(output["item"]["call_id"], json!("call_custom"));
        assert_eq!(output["item"]["name"], json!("exec"));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_response_passthrough() {
        let payload = json!({
            "id": "chatcmpl-123",
            "object": "chat.completion",
            "model": "gpt-4",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "Hello!"},
                "finish_reason": "stop"
            }]
        });
        let input = to_bytes(&payload);
        let input_ptr = input.as_ptr();

        let transformed = transform_response(input, ProviderFormat::ChatCompletions).unwrap();
        let result = transformed.result;

        // Should be passthrough with same bytes
        assert!(result.is_passthrough());
        assert_eq!(result.into_bytes().as_ptr(), input_ptr);
        assert!(
            transformed
                .parsable_info
                .reusable_for_request(ResponseRequirement::Any)
        );
        assert!(
            transformed
                .parsable_info
                .reusable_for_request(ResponseRequirement::Json)
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_response_passthrough_skips_universal_conversion() {
        let payload = json!({
            "id": "resp_123",
            "object": "response",
            "model": "gpt-5-mini",
            "status": "completed",
            "output": [{
                "type": "program",
                "id": "prog_1",
                "call_id": "call_1"
            }]
        });
        let input = to_bytes(&payload);

        let transformed = transform_response(input, ProviderFormat::Responses).unwrap();

        assert!(transformed.result.is_passthrough());
        assert!(
            transformed
                .parsable_info
                .reusable_for_request(ResponseRequirement::Json)
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_response_parsable_info_use_every_choice() {
        let payload = json!({
            "id": "chatcmpl-123",
            "object": "chat.completion",
            "model": "gpt-4",
            "choices": [
                {
                    "index": 0,
                    "message": {"role": "assistant", "content": "{\"broken\":"},
                    "finish_reason": "length"
                },
                {
                    "index": 1,
                    "message": {"role": "assistant", "content": "{\"ok\":true}"},
                    "finish_reason": "stop"
                }
            ]
        });
        let input = to_bytes(&payload);

        let transformed = transform_response(input, ProviderFormat::Responses).unwrap();

        assert!(!transformed.parsable_info.complete);
        assert!(!transformed.parsable_info.content_is_json);
        assert!(transformed.parsable_info.saw_terminal_finish);
        assert!(
            !transformed
                .parsable_info
                .reusable_for_request(ResponseRequirement::Any)
        );
        assert!(
            !transformed
                .parsable_info
                .reusable_for_request(ResponseRequirement::Json)
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_reasoning_model_forces_translation() {
        // Reasoning models (gpt-5.*, o1-*, o3-*) require max_completion_tokens
        // Even for OpenAI → OpenAI, we must translate to convert max_tokens → max_completion_tokens
        // Note: Include an OpenAI-only field (seed) to ensure detection as OpenAI format
        let payload = json!({
            "model": "gpt-5.1-mini",
            "messages": [{"role": "user", "content": "Hello"}],
            "max_tokens": 1000,
            "seed": 42
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        // Should NOT passthrough - reasoning models need max_completion_tokens
        assert!(
            !result.is_passthrough(),
            "Reasoning models should force translation"
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert!(
            output.get("max_completion_tokens").is_some(),
            "Should have max_completion_tokens"
        );
        assert!(
            output.get("max_tokens").is_none(),
            "Should not have max_tokens"
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_reasoning_responses_model_passthrough() {
        let payload = json!({
            "model": "gpt-5.1-mini",
            "input": [{"role": "user", "content": "Hello"}],
            "top_p": 0.9
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Responses, None).unwrap();

        assert!(
            result.is_passthrough(),
            "Responses requests should not force same-format translation"
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(output.get("top_p").and_then(Value::as_f64), Some(0.9));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_reasoning_responses_file_url_preserves_absent_filename() {
        let payload = json!({
            "model": "gpt-5-mini",
            "input": [{
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": "Summarize the document."
                    },
                    {
                        "type": "input_file",
                        "file_url": "https://www.berkshirehathaway.com/letters/2024ltr.pdf"
                    }
                ]
            }]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::Responses, None).unwrap();

        assert!(
            result.is_passthrough(),
            "Responses requests should not force same-format translation"
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        let content = output["input"][0]["content"].as_array().unwrap();
        let file_part = &content[1];

        assert_eq!(
            file_part.get("file_url").and_then(Value::as_str),
            Some("https://www.berkshirehathaway.com/letters/2024ltr.pdf")
        );
        assert!(file_part.get("filename").is_none());
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_overrides_model_before_capability_transforms() {
        let payload = json!({
            "model": "gpt-4o-mini",
            "messages": [{"role": "user", "content": "Hello"}],
            "top_p": 0.9
        });
        let input = to_bytes(&payload);

        let result =
            transform_request(input, ProviderFormat::Responses, Some("gpt-5-nano")).unwrap();

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(output.get("model").unwrap().as_str().unwrap(), "gpt-5-nano");
        assert!(output.get("top_p").is_none(), "Should not have top_p");
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "google"))]
    fn test_google_top_k_openai_model_drops_top_k_for_chat_completions() {
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Write a short sentence about API gateways."}]
            }],
            "generationConfig": {
                "topK": 1,
                "maxOutputTokens": 1024
            }
        });
        let input = to_bytes(&payload);

        let result =
            transform_request(input, ProviderFormat::ChatCompletions, Some("gpt-5-nano")).unwrap();

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(result.source_format(), Some(ProviderFormat::Google));
        assert_eq!(
            output.get("model").and_then(Value::as_str),
            Some("gpt-5-nano")
        );
        assert!(
            output.get("top_k").is_none(),
            "OpenAI Chat Completions should not receive top_k"
        );
        assert_eq!(
            output.get("max_completion_tokens").and_then(Value::as_i64),
            Some(1024)
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "google"))]
    fn test_google_top_k_openai_model_drops_top_k_for_responses() {
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Write a short sentence about API gateways."}]
            }],
            "generationConfig": {
                "topK": 1,
                "maxOutputTokens": 1024
            }
        });
        let input = to_bytes(&payload);

        let result =
            transform_request(input, ProviderFormat::Responses, Some("gpt-5-nano")).unwrap();

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(result.source_format(), Some(ProviderFormat::Google));
        assert_eq!(
            output.get("model").and_then(Value::as_str),
            Some("gpt-5-nano")
        );
        assert!(
            output.get("top_k").is_none(),
            "OpenAI Responses should not receive top_k"
        );
        assert_eq!(
            output.get("max_output_tokens").and_then(Value::as_i64),
            Some(1024)
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_non_reasoning_model_still_passthroughs() {
        // Non-reasoning models should still passthrough for efficiency
        // Note: Include an OpenAI-only field (seed) to ensure detection as OpenAI format
        let payload = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "Hello"}],
            "max_tokens": 1000,
            "seed": 42
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        // Should passthrough - gpt-4o is not a reasoning model
        assert!(
            result.is_passthrough(),
            "Non-reasoning models should passthrough"
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_bedrock_anthropic_model_openai_input() {
        // OpenAI input targeting internal BedrockAnthropic format should produce
        // invoke-ready Anthropic body.
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(
            input,
            ProviderFormat::BedrockAnthropic,
            Some("us.anthropic.claude-haiku-4-5-20251001-v1:0"),
        )
        .unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert!(output.get("model").is_none());
        assert_eq!(
            output.get("anthropic_version").unwrap().as_str().unwrap(),
            "bedrock-2023-05-31"
        );
        assert!(output.get("max_tokens").is_some());
        assert!(output.get("messages").is_some());
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_bedrock_anthropic_system_role_becomes_top_level_system() {
        let payload = json!({
            "model": "us.anthropic.claude-haiku-4-5-20251001-v1:0",
            "messages": [
                {"role": "system", "content": "You are a helpful assistant."},
                {"role": "user", "content": "Say hello."}
            ],
            "max_tokens": 50
        });
        let input = to_bytes(&payload);

        let result = transform_request(
            input,
            ProviderFormat::BedrockAnthropic,
            Some("us.anthropic.claude-haiku-4-5-20251001-v1:0"),
        )
        .unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert!(output.get("model").is_none());
        assert_eq!(
            output.get("anthropic_version").and_then(Value::as_str),
            Some("bedrock-2023-05-31")
        );
        assert_eq!(
            output.get("system").and_then(Value::as_str),
            Some("You are a helpful assistant.")
        );
        let messages = output
            .get("messages")
            .and_then(Value::as_array)
            .expect("messages should be an array");
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].get("role").and_then(Value::as_str),
            Some("user")
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_bedrock_anthropic_opus_4_8_mid_conversation_system_role_passthrough() {
        let payload = json!({
            "model": "us.anthropic.claude-opus-4-8-v1:0",
            "messages": [
                {"role": "user", "content": "Review this function."},
                {"role": "system", "content": "From now on, include type annotations."}
            ],
            "max_tokens": 50
        });
        let input = to_bytes(&payload);

        let result = transform_request(
            input,
            ProviderFormat::BedrockAnthropic,
            Some("us.anthropic.claude-opus-4-8-v1:0"),
        )
        .unwrap();

        assert!(!result.is_passthrough());
        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert!(output.get("model").is_none());
        assert_eq!(
            output.get("anthropic_version").and_then(Value::as_str),
            Some("bedrock-2023-05-31")
        );
        let messages = output
            .get("messages")
            .and_then(Value::as_array)
            .expect("messages should be an array");
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[1].get("role").and_then(Value::as_str),
            Some("system")
        );
    }

    #[test]
    #[cfg(feature = "anthropic")]
    fn test_bedrock_anthropic_model_anthropic_input() {
        // Anthropic input targeting internal BedrockAnthropic format skips passthrough
        // and emits invoke-ready body.
        let payload = json!({
            "model": "claude-sonnet-4-20250514",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(
            input,
            ProviderFormat::BedrockAnthropic,
            Some("us.anthropic.claude-haiku-4-5-20251001-v1:0"),
        )
        .unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(result.source_format(), Some(ProviderFormat::Anthropic));

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert!(output.get("model").is_none());
        assert_eq!(
            output.get("anthropic_version").unwrap().as_str().unwrap(),
            "bedrock-2023-05-31"
        );
        assert_eq!(output.get("max_tokens").unwrap().as_i64().unwrap(), 1024);
        assert!(output.get("messages").is_some());
    }

    // =========================================================================
    // chat_completions_needs_responses_upgrade / format upgrade tests
    // =========================================================================

    #[test]
    #[cfg(feature = "openai")]
    fn test_upgrade_detection_triggers_with_reasoning_effort_and_tools() {
        let payload = json!({
            "reasoning_effort": "medium",
            "tools": [{"type": "function", "function": {"name": "get_weather"}}]
        });
        assert!(chat_completions_needs_responses_upgrade(&payload));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_upgrade_detection_triggers_with_low_reasoning_effort() {
        let payload = json!({
            "reasoning_effort": "low",
            "tools": [{"type": "function", "function": {"name": "fn"}}]
        });
        assert!(chat_completions_needs_responses_upgrade(&payload));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_upgrade_detection_skips_when_reasoning_effort_none() {
        let payload = json!({
            "reasoning_effort": "none",
            "tools": [{"type": "function", "function": {"name": "fn"}}]
        });
        assert!(!chat_completions_needs_responses_upgrade(&payload));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_upgrade_detection_skips_when_no_reasoning_effort() {
        let payload = json!({
            "tools": [{"type": "function", "function": {"name": "fn"}}]
        });
        assert!(!chat_completions_needs_responses_upgrade(&payload));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_upgrade_detection_skips_when_no_tools() {
        let payload = json!({ "reasoning_effort": "medium" });
        assert!(!chat_completions_needs_responses_upgrade(&payload));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_upgrade_detection_skips_when_tools_empty() {
        let payload = json!({ "reasoning_effort": "medium", "tools": [] });
        assert!(!chat_completions_needs_responses_upgrade(&payload));
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_upgrades_target_to_responses_for_reasoning_plus_tools() {
        let payload = json!({
            "model": "gpt-5.4-mini",
            "messages": [{"role": "user", "content": "Tokyo weather?"}],
            "reasoning_effort": "medium",
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get weather",
                    "parameters": {
                        "type": "object",
                        "properties": {"location": {"type": "string"}},
                        "required": ["location"]
                    }
                }
            }]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        match result.result {
            TransformResult::Transformed {
                actual_target_format,
                ..
            } => {
                assert_eq!(
                    actual_target_format,
                    ProviderFormat::Responses,
                    "Should upgrade to Responses when reasoning_effort + tools are present"
                );
            }
            TransformResult::PassThrough(_) => {
                panic!("Expected transformation, got passthrough");
            }
        }
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_with_options_can_skip_responses_upgrade() {
        let payload = json!({
            "model": "anthropic/claude-haiku-4.5",
            "messages": [{"role": "user", "content": "Tokyo weather?"}],
            "reasoning_effort": "medium",
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "parameters": {"type": "object", "properties": {}}
                }
            }]
        });

        let result = transform_request_with_options(
            to_bytes(&payload),
            ProviderFormat::ChatCompletions,
            None,
            RequestTransformOptions {
                upgrade_reasoning_tools_to_responses: false,
            },
        )
        .unwrap();

        assert!(result.is_passthrough());
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_does_not_upgrade_gemini_reasoning_plus_tools() {
        let payload = json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "Tokyo weather?"}],
            "reasoning_effort": "medium",
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "parameters": {
                        "type": "object",
                        "properties": {},
                        "required": []
                    }
                }
            }]
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        match result.result {
            TransformResult::PassThrough(_) => {}
            TransformResult::Transformed {
                actual_target_format,
                ..
            } => {
                assert_eq!(actual_target_format, ProviderFormat::ChatCompletions);
            }
        }
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_normalizes_prefixed_gemini_chat_completions_model() {
        let payload = json!({
            "model": "models/gemini-2.5-flash",
            "messages": [{"role": "user", "content": "Ping"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(
            input,
            ProviderFormat::ChatCompletions,
            Some("gemini-2.5-flash"),
        )
        .unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(
            output.get("model").and_then(Value::as_str),
            Some("gemini-2.5-flash")
        );
    }

    #[test]
    #[cfg(feature = "openai")]
    fn test_transform_request_does_not_upgrade_without_tools() {
        let payload = json!({
            "model": "gpt-5.4-mini",
            "messages": [{"role": "user", "content": "Hello"}],
            "reasoning_effort": "medium"
        });
        let input = to_bytes(&payload);

        let result = transform_request(input, ProviderFormat::ChatCompletions, None).unwrap();

        match result.result {
            TransformResult::Transformed {
                actual_target_format,
                ..
            } => {
                assert_eq!(
                    actual_target_format,
                    ProviderFormat::ChatCompletions,
                    "Should not upgrade without tools"
                );
            }
            TransformResult::PassThrough(_) => {
                // PassThrough is also acceptable here (no upgrade, no forced translation)
            }
        }
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "bedrock"))]
    fn test_non_anthropic_bedrock_model_uses_converse() {
        // Non-anthropic bedrock models still go through Converse translation.
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let input = to_bytes(&payload);

        let result = transform_request(
            input,
            ProviderFormat::Converse,
            Some("amazon.nova-pro-v1:0"),
        )
        .unwrap();

        assert!(!result.is_passthrough());
        assert_eq!(
            result.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(
            output.get("modelId").and_then(Value::as_str),
            Some("amazon.nova-pro-v1:0")
        );
        assert!(
            output.get("anthropic_version").is_none(),
            "Non-anthropic models should not have anthropic_version"
        );
    }

    #[test]
    #[cfg(feature = "bedrock")]
    fn test_transform_request_preserves_same_format_converse_passthrough_with_model_override() {
        let payload = json!({
            "modelId": "anthropic.claude-3-haiku-20240307-v1:0",
            "guardrailConfig": {
                "guardrailIdentifier": "test",
                "guardrailVersion": "1"
            },
            "messages": [{
                "role": "user",
                "content": [{"text": "Hello"}]
            }]
        });
        let input = to_bytes(&payload);

        let result = transform_request(
            input,
            ProviderFormat::Converse,
            Some("anthropic.claude-3-5-sonnet-20241022-v2:0"),
        )
        .unwrap();

        assert!(result.is_passthrough());

        let output: Value = crate::serde_json::from_slice(result.as_bytes()).unwrap();
        assert_eq!(
            output.get("modelId").and_then(Value::as_str),
            Some("anthropic.claude-3-haiku-20240307-v1:0")
        );
        assert!(output.get("guardrailConfig").is_some());
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_openai_chat_request_with_max_tokens_and_tool_choice_is_not_misdetected_as_anthropic() {
        for tool_choice in [
            json!("auto"),
            json!("none"),
            json!("required"),
            json!({"type": "function", "function": {"name": "get_weather"}}),
        ] {
            let payload = json!({
                "model": "gpt-4o",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": "Hello"}],
                "tool_choice": tool_choice
            });

            let passthrough =
                transform_request(to_bytes(&payload), ProviderFormat::ChatCompletions, None)
                    .expect("OpenAI Chat Completions request should pass through");
            assert!(
                passthrough.is_passthrough(),
                "expected passthrough for tool_choice={tool_choice}"
            );

            let to_anthropic =
                transform_request(to_bytes(&payload), ProviderFormat::Anthropic, None)
                    .expect("OpenAI Chat Completions request should translate to Anthropic");
            assert_eq!(
                to_anthropic.source_format(),
                Some(ProviderFormat::ChatCompletions),
                "expected ChatCompletions source format for tool_choice={tool_choice}"
            );
        }
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_openai_chat_request_with_max_tokens_and_openai_service_tier_is_not_misdetected() {
        for tier in ["default", "flex", "priority", "scale"] {
            let payload = json!({
                "model": "gpt-4o",
                "max_tokens": 1024,
                "service_tier": tier,
                "messages": [{"role": "user", "content": "Hello"}]
            });

            let passthrough =
                transform_request(to_bytes(&payload), ProviderFormat::ChatCompletions, None)
                    .expect(
                        "OpenAI Chat Completions request with service_tier should pass through",
                    );
            assert!(
                passthrough.is_passthrough(),
                "expected passthrough for service_tier={tier}"
            );
        }
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_openai_chat_request_with_max_tokens_and_reasoning_budget_translates_to_anthropic() {
        let payload = json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 4096,
            "reasoning_budget": 2048,
            "messages": [{"role": "user", "content": "Think carefully"}]
        });

        let transformed = transform_request(to_bytes(&payload), ProviderFormat::Anthropic, None)
            .expect("OpenAI Chat Completions request with reasoning_budget should translate");
        assert!(
            !transformed.is_passthrough(),
            "reasoning_budget must be translated to Anthropic thinking, not passed through raw"
        );
        assert_eq!(
            transformed.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );

        let output: Value = crate::serde_json::from_slice(transformed.as_bytes()).unwrap();
        assert!(output.get("reasoning_budget").is_none());
        assert_eq!(
            output.get("thinking"),
            Some(&json!({"type": "enabled", "budget_tokens": 2048}))
        );
    }

    #[test]
    #[cfg(all(feature = "openai", feature = "anthropic"))]
    fn test_openai_chat_request_with_max_tokens_and_openai_only_fields_translates_to_anthropic() {
        let with_safety_id = json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "safety_identifier": "user_42",
            "messages": [{"role": "user", "content": "Hello"}]
        });
        let transformed =
            transform_request(to_bytes(&with_safety_id), ProviderFormat::Anthropic, None).unwrap();
        assert!(!transformed.is_passthrough());
        assert_eq!(
            transformed.source_format(),
            Some(ProviderFormat::ChatCompletions)
        );
        let output: Value = crate::serde_json::from_slice(transformed.as_bytes()).unwrap();
        assert!(output.get("safety_identifier").is_none());
        assert_eq!(output.get("metadata"), Some(&json!({"user_id": "user_42"})));

        let with_null_content = json!({
            "model": "gpt-4o",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": null}
            ]
        });
        let passthrough = transform_request(
            to_bytes(&with_null_content),
            ProviderFormat::ChatCompletions,
            None,
        )
        .expect("OpenAI assistant message with null content should pass through");
        assert!(passthrough.is_passthrough());

        let with_custom_tool = json!({
            "model": "gpt-4o",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Run script"}],
            "tools": [{
                "type": "custom",
                "custom": {
                    "name": "code_exec",
                    "description": "Execute code"
                }
            }]
        });
        let custom_passthrough = transform_request(
            to_bytes(&with_custom_tool),
            ProviderFormat::ChatCompletions,
            None,
        )
        .expect("OpenAI request with custom tool should pass through");
        assert!(custom_passthrough.is_passthrough());

        let non_assistant_null_content = json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": null}
            ]
        });
        assert!(
            matches!(
                transform_request(
                    to_bytes(&non_assistant_null_content),
                    ProviderFormat::Anthropic,
                    None,
                ),
                Err(TransformError::ToUniversalFailed(_))
            ),
            "non-assistant message with null content should stay routed to Anthropic"
        );
    }
}
