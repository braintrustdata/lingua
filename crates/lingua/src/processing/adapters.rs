/*!
Provider adapter traits and registries for unified request transformation.

This module defines the `ProviderAdapter` trait that each provider implements
to handle format detection and request conversion. The adapter pattern consolidates
provider-specific logic into a single interface. Decision formats implement
`DecisionAdapter` instead.

## Adding a new provider

1. Create `adapter.rs` in your provider module
2. Implement `ProviderAdapter` for your adapter struct
3. Register it in `adapters()` with the appropriate feature gate

A decision format implements `DecisionAdapter` and is registered in
`decision_adapter_for_format()`.
*/

use std::sync::LazyLock;

use bytes::Bytes;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::capabilities::ProviderFormat;
use crate::processing::transform::TransformError;
use crate::serde_json::{self, Map, Number, Value};
use crate::universal::{
    DecisionQuestion, UniversalDecisionRequest, UniversalDecisionResponse, UniversalRequest,
    UniversalResponse, UniversalStreamChunk,
};

/// Trait for provider-specific request and response handling.
///
/// Implementations handle:
/// - Format detection for both requests and responses
/// - Conversion to/from universal request/response format
/// - Provider-specific defaults
pub trait ProviderAdapter: Send + Sync {
    // =========================================================================
    // Metadata
    // =========================================================================

    /// Returns the provider format this adapter handles.
    fn format(&self) -> ProviderFormat;

    /// Returns the directory name for this provider's test payloads.
    /// Used by coverage-report to load snapshots from `payloads/snapshots/{dir_name}/`.
    fn directory_name(&self) -> &'static str;

    /// Returns the display name for this provider (used in reports/tables).
    fn display_name(&self) -> &'static str;

    // =========================================================================
    // Request handling
    // =========================================================================

    /// Checks if a payload matches this provider's request format.
    ///
    /// This should delegate to existing detection logic (e.g., `try_parse_*` functions).
    fn detect_request(&self, payload: &Value) -> bool;

    /// Checks if a same-format request is valid to pass through unchanged.
    ///
    /// Defaults to request detection. Providers with lenient source detection can override
    /// this to keep native passthrough validation strict.
    fn detect_passthrough_request(&self, payload: &Value) -> bool {
        self.detect_request(payload)
    }

    /// Convert a provider-specific payload to universal request format.
    ///
    /// This extracts messages, params, and extras from the provider payload.
    fn request_to_universal(&self, payload: Value) -> Result<UniversalRequest, TransformError>;

    fn request_requires_json_response(&self, _payload: &Value) -> Result<bool, TransformError> {
        Ok(false)
    }

    /// Convert a universal request to provider-specific format.
    ///
    /// This builds a complete request payload in the provider's format.
    fn request_from_universal(&self, req: &UniversalRequest) -> Result<Value, TransformError>;

    // =========================================================================
    // Response handling
    // =========================================================================

    /// Checks if a payload matches this provider's response format.
    fn detect_response(&self, payload: &Value) -> bool;

    /// Convert a provider-specific response to universal format.
    ///
    /// This extracts messages, usage, finish_reason, and extras from the response.
    fn response_to_universal(&self, payload: Value) -> Result<UniversalResponse, TransformError>;

    /// Convert a universal response to provider-specific format.
    ///
    /// This builds a complete response payload in the provider's format.
    fn response_from_universal(&self, resp: &UniversalResponse) -> Result<Value, TransformError>;

    /// Apply provider-specific defaults to a universal request.
    ///
    /// This is called after conversion but before building the final payload.
    /// For example, Anthropic requires `max_tokens` to be set.
    ///
    /// Default implementation is a no-op. Override if your provider requires specific defaults.
    fn apply_defaults(&self, _req: &mut UniversalRequest) {
        // Default: no-op - override if provider requires specific defaults
    }

    // =========================================================================
    // Streaming response handling
    // =========================================================================

    /// Checks if a payload matches this provider's streaming response format.
    ///
    /// Streaming formats differ from non-streaming responses:
    /// - OpenAI: `object == "chat.completion.chunk"` or has `choices` with `delta`
    /// - Anthropic: has `type` field with streaming event types
    /// - Google: has `candidates` array (same as non-streaming)
    /// - Bedrock: has `messageStart`, `contentBlockDelta`, etc.
    fn detect_stream_response(&self, payload: &Value) -> bool {
        // Default: not implemented
        let _ = payload;
        false
    }

    /// Convert a provider-specific streaming chunk to universal format.
    ///
    /// Returns `Ok(None)` for events that don't produce output (keep-alive, metadata).
    /// Returns `Ok(Some(chunk))` with `chunk.is_keep_alive() == true` for events
    /// that should be acknowledged but not forwarded to clients.
    fn stream_to_universal(
        &self,
        _payload: Value,
    ) -> Result<Option<UniversalStreamChunk>, TransformError> {
        Err(TransformError::StreamingNotImplemented(
            self.display_name().to_string(),
        ))
    }

    /// Convert a universal streaming chunk to provider-specific format.
    ///
    /// This builds a streaming chunk payload in the provider's format.
    fn stream_from_universal(&self, chunk: &UniversalStreamChunk) -> Result<Value, TransformError> {
        let _ = chunk;
        Err(TransformError::StreamingNotImplemented(
            self.display_name().to_string(),
        ))
    }
}

/// Questions that can be used to standardize a native decision response.
///
/// This is a question projection, not validation or conversion of the full request.
/// Supported questions retain their relative order; skipped indices refer to the
/// original request. Check `skipped` before treating this as a complete question set.
/// Pass this projection to [`DecisionAdapter::response_to_universal_projected`]
/// so positional formats can omit answers at the original skipped indices.
#[derive(Debug, Clone, Default)]
pub struct DecisionRequestQuestions {
    pub questions: Vec<DecisionQuestion>,
    pub skipped: Vec<SkippedDecisionQuestion>,
}

/// A native question that could not be represented as a universal question.
#[derive(Debug, Clone)]
pub struct SkippedDecisionQuestion {
    pub index: usize,
    pub name: Option<String>,
    pub question_type: String,
    pub reason: String,
}

/// Trait for provider-specific decision request and response handling.
///
/// Decision payloads convert through [`UniversalDecisionRequest`] and
/// [`UniversalDecisionResponse`]. Conversions from universal return serialized
/// bytes rather than a `Value`, so the provider types decide field order; some
/// decision models read parts of the payload as text.
pub trait DecisionAdapter: Send + Sync {
    /// Returns the provider format this adapter handles.
    fn format(&self) -> ProviderFormat;

    /// Checks that a request in this format is valid to pass through unchanged.
    fn validate_request(&self, payload: Value) -> Result<(), TransformError>;

    /// Checks that a response in this format is valid to pass through unchanged.
    fn validate_response(&self, payload: Value) -> Result<(), TransformError>;

    /// Read questions without requiring conversion of the request input.
    ///
    /// Unsupported question types or content are reported in `skipped` instead of
    /// failing the other questions. Malformed request/question envelopes return an
    /// error. Provider overrides may ignore unknown top-level fields and image
    /// placements; TypeSafe instruction placeholders are left as native text.
    /// The default implementation uses the full request conversion.
    fn request_questions(
        &self,
        payload: Value,
    ) -> Result<DecisionRequestQuestions, TransformError> {
        self.request_to_universal(payload)
            .map(|request| DecisionRequestQuestions {
                questions: request.questions,
                skipped: Vec::new(),
            })
    }

    /// Convert a provider-specific decision request to universal format.
    fn request_to_universal(
        &self,
        payload: Value,
    ) -> Result<UniversalDecisionRequest, TransformError>;

    /// Convert a universal decision request to a provider request body.
    fn request_from_universal(
        &self,
        request: UniversalDecisionRequest,
    ) -> Result<Bytes, TransformError>;

    /// Convert a provider-specific decision response to universal format.
    ///
    /// `questions` are those of the request being answered, for formats whose
    /// answers do not identify their questions.
    fn response_to_universal(
        &self,
        payload: Value,
        questions: &[DecisionQuestion],
    ) -> Result<UniversalDecisionResponse, TransformError>;

    /// Standardize only the answers selected by `request_questions`.
    ///
    /// Unlike full response conversion, unsupported answers for skipped questions
    /// remain opaque. Positional formats must apply the original skipped indices
    /// before parsing selected answers. Named formats can use the default.
    fn response_to_universal_projected(
        &self,
        payload: Value,
        projection: &DecisionRequestQuestions,
    ) -> Result<UniversalDecisionResponse, TransformError> {
        self.response_to_universal(payload, &projection.questions)
    }

    /// Convert a universal decision response to a provider response body.
    fn response_from_universal(
        &self,
        response: UniversalDecisionResponse,
    ) -> Result<Bytes, TransformError>;
}

// ============================================================================
// Helper functions for adapter implementations
// ============================================================================

/// Collect fields not in the known keys list into an extras map.
///
/// This preserves provider-specific fields for round-trip transformation.
pub fn collect_extras(payload: &Value, known_keys: &[&str]) -> Map<String, Value> {
    let mut extras = Map::new();
    let Some(obj) = payload.as_object() else {
        return extras;
    };
    for (k, v) in obj {
        if !known_keys.contains(&k.as_str()) {
            extras.insert(k.clone(), v.clone());
        }
    }
    extras
}

/// Insert an optional Value into a map if present.
pub fn insert_opt_value(obj: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(v) = value {
        obj.insert(key.into(), v);
    }
}

/// Insert an optional i64 into a map if present.
pub fn insert_opt_i64(obj: &mut Map<String, Value>, key: &str, value: Option<i64>) {
    if let Some(v) = value {
        obj.insert(key.into(), Value::Number(v.into()));
    }
}

/// Insert an optional f64 into a map if present.
pub fn insert_opt_f64(obj: &mut Map<String, Value>, key: &str, value: Option<f64>) {
    if let Some(v) = value
        && let Some(n) = Number::from_f64(v)
    {
        obj.insert(key.into(), Value::Number(n));
    }
}

/// Insert an optional bool into a map if present.
pub fn insert_opt_bool(obj: &mut Map<String, Value>, key: &str, value: Option<bool>) {
    if let Some(v) = value {
        obj.insert(key.into(), Value::Bool(v));
    }
}

/// Deserialize a payload into a provider type.
pub(crate) fn parse_payload<T: DeserializeOwned>(payload: Value) -> Result<T, TransformError> {
    serde_json::from_value(payload)
        .map_err(|error| TransformError::DeserializationFailed(error.to_string()))
}

/// Serialize a provider type into a payload body.
pub(crate) fn serialize_payload<T: Serialize>(value: &T) -> Result<Bytes, TransformError> {
    serde_json::to_vec(value)
        .map(Bytes::from)
        .map_err(|error| TransformError::SerializationFailed(error.to_string()))
}

/// Insert an optional string into a map if present.
pub fn insert_opt_string(obj: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(v) = value {
        obj.insert(key.into(), Value::String(v.to_string()));
    }
}

// ============================================================================
// Adapter registry
// ============================================================================

/// Static adapter storage - initialized once, reused for all calls.
#[allow(clippy::vec_init_then_push)] // Can't use vec![] with conditional cfg attributes
static ADAPTERS: LazyLock<Vec<Box<dyn ProviderAdapter>>> = LazyLock::new(|| {
    let mut list: Vec<Box<dyn ProviderAdapter>> = Vec::new();

    // Note: Order matters for detection - more specific formats first
    #[cfg(feature = "openai")]
    list.push(Box::new(crate::providers::openai::ResponsesAdapter));

    #[cfg(feature = "bedrock")]
    list.push(Box::new(crate::providers::bedrock::BedrockAdapter));

    #[cfg(feature = "anthropic")]
    list.push(Box::new(crate::providers::anthropic::AnthropicAdapter));

    #[cfg(feature = "anthropic")]
    list.push(Box::new(
        crate::providers::bedrock_anthropic::BedrockAnthropicAdapter::new(),
    ));

    #[cfg(feature = "anthropic")]
    list.push(Box::new(
        crate::providers::vertex_anthropic::VertexAnthropicAdapter::new(),
    ));

    #[cfg(feature = "google")]
    list.push(Box::new(crate::providers::google::GoogleAdapter));

    #[cfg(feature = "openai")]
    list.push(Box::new(crate::providers::openai::OpenAIAdapter));

    list
});

/// Get all registered adapters in detection priority order.
///
/// Returns a reference to a static slice - no allocation occurs after first call.
///
/// Priority order (most specific first):
/// 1. Responses API (has unique `input` field)
/// 2. Bedrock (has unique `modelId` field)
/// 3. Google
/// 4. Anthropic
/// 5. OpenAI (most permissive, fallback)
pub fn adapters() -> &'static [Box<dyn ProviderAdapter>] {
    &ADAPTERS
}

/// Get the adapter for a specific provider format.
///
/// Returns a reference to the static adapter instance - no allocation.
pub fn adapter_for_format(format: ProviderFormat) -> Option<&'static dyn ProviderAdapter> {
    ADAPTERS
        .iter()
        .find(|a| a.format() == format)
        .map(|a| a.as_ref())
}

/// Get the decision adapter for a specific provider format.
pub fn decision_adapter_for_format(format: ProviderFormat) -> Option<&'static dyn DecisionAdapter> {
    match format {
        #[cfg(feature = "openai")]
        ProviderFormat::Decisions => Some(&crate::providers::openai::DecisionsAdapter),
        #[cfg(feature = "typesafe")]
        ProviderFormat::TypeSafe => Some(&crate::providers::typesafe::TypeSafeAdapter),
        #[cfg(feature = "google")]
        ProviderFormat::GoogleDecisions => Some(&crate::providers::google::GoogleDecisionsAdapter),
        #[cfg(not(feature = "openai"))]
        ProviderFormat::Decisions => None,
        #[cfg(not(feature = "typesafe"))]
        ProviderFormat::TypeSafe => None,
        #[cfg(not(feature = "google"))]
        ProviderFormat::GoogleDecisions => None,
        ProviderFormat::ChatCompletions
        | ProviderFormat::Anthropic
        | ProviderFormat::Google
        | ProviderFormat::Mistral
        | ProviderFormat::Converse
        | ProviderFormat::Responses
        | ProviderFormat::BedrockAnthropic
        | ProviderFormat::VertexAnthropic
        | ProviderFormat::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "openai")]
    #[test]
    fn test_adapter_caching_is_stable() {
        let a1 = adapter_for_format(ProviderFormat::ChatCompletions).unwrap();
        let a2 = adapter_for_format(ProviderFormat::ChatCompletions).unwrap();
        assert!(std::ptr::eq(a1, a2));
    }
}
