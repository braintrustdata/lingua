/*!
Universal request types for cross-provider transformation.

This module provides a canonical representation of LLM requests that can be
converted to/from any provider format.

## Design principles

1. **Round-trip preservation**: Provider-specific fields are stored in
   `params.extras` keyed by `ProviderFormat`, and restored when converting
   back to the same provider format.

2. **Canonical naming**: Uses consistent field names (e.g., `max_tokens`, `top_p`)
   regardless of what individual providers call them.

3. **Typed configs**: Complex fields like `tool_choice`, `response_format`, `reasoning`,
   and `stop` use typed structs. Only `tools` and `metadata` remain as `Value`.

4. **Provider isolation**: Provider-specific extras are scoped by `ProviderFormat`
   to prevent cross-provider contamination (e.g., OpenAI extras don't bleed into
   Anthropic requests).

## Provider API references

- **OpenAI Chat**: <https://platform.openai.com/docs/api-reference/chat>
- **OpenAI Responses**: <https://platform.openai.com/docs/api-reference/responses>
- **Anthropic**: <https://docs.anthropic.com/en/api/messages>
- **Google**: <https://ai.google.dev/api/generate-content>
- **Bedrock**: <https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html>
*/

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::capabilities::ProviderFormat;
use crate::error::ConvertError;
use crate::processing::transform::TransformError;
use crate::serde_json::{Map, Value};
use crate::universal::message::Message;
use crate::universal::response_format::to_openai_responses_text;
use crate::universal::tools::UniversalTool;

/// Universal request envelope for LLM API calls.
///
/// This type captures the common structure across all provider request formats.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct UniversalRequest {
    /// Model identifier (may be None for providers that use endpoint-based model selection)
    pub model: Option<String>,

    /// Conversation messages in universal format
    pub messages: Vec<Message>,

    /// Request parameters (canonical fields + provider-specific extras)
    pub params: UniversalParams,
}

impl UniversalRequest {
    pub fn requires_json_response(&self) -> bool {
        self.params
            .response_format
            .as_ref()
            .is_some_and(ResponseFormatConfig::requires_json_response)
    }
}

/// Canonical token budget for request generation limits.
///
/// This uses mutually-exclusive variants to avoid invalid combinations like
/// setting both "output" and "total" token limits at the same time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "tokens", rename_all = "snake_case")]
#[ts(export)]
pub enum TokenBudget {
    /// Limit only generated output tokens.
    ///
    /// Used by providers that expose completion/output token limits
    /// (e.g. OpenAI Chat/Responses, Anthropic, Google, Bedrock).
    OutputTokens(i64),
    /// Limit total tokens across prompt + output.
    ///
    /// Reserved for providers/features that expose a true total-token budget.
    TotalTokens(i64),
}

/// Common request parameters across providers.
///
/// Uses canonical names - adapters handle mapping to provider-specific names.
/// Provider-specific fields without canonical mappings are stored in `extras`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct UniversalParams {
    // === Sampling parameters ===
    /// Controls randomness: 0 = deterministic, 2 = maximum randomness.
    ///
    /// **Providers:** OpenAI, Anthropic, Google (`generationConfig.temperature`), Bedrock (`inferenceConfig.temperature`)
    pub temperature: Option<f64>,

    /// Nucleus sampling: only consider tokens with cumulative probability ≤ top_p.
    ///
    /// **Providers:** OpenAI, Anthropic, Google (`generationConfig.topP`), Bedrock (`inferenceConfig.topP`)
    pub top_p: Option<f64>,

    /// Only sample from the top K most likely tokens.
    ///
    /// **Providers:** Anthropic, Google (`generationConfig.topK`)
    pub top_k: Option<i64>,

    /// Random seed for deterministic generation.
    ///
    /// **Providers:** OpenAI
    pub seed: Option<i64>,

    /// Penalize tokens based on whether they've appeared at all (-2.0 to 2.0).
    ///
    /// **Providers:** OpenAI
    pub presence_penalty: Option<f64>,

    /// Penalize tokens based on how often they've appeared (-2.0 to 2.0).
    ///
    /// **Providers:** OpenAI
    pub frequency_penalty: Option<f64>,

    // === Output control ===
    /// Generation token budget.
    ///
    /// **Providers:** OpenAI (`max_tokens`/`max_completion_tokens`/`max_output_tokens`),
    /// Anthropic (`max_tokens`), Google (`generationConfig.maxOutputTokens`),
    /// Bedrock (`inferenceConfig.maxTokens`) all map to `OutputTokens`.
    pub token_budget: Option<TokenBudget>,

    /// Sequences that stop generation when encountered.
    ///
    /// **Providers:** OpenAI, Anthropic (`stop_sequences`), Google (`generationConfig.stopSequences`), Bedrock (`inferenceConfig.stopSequences`)
    pub stop: Option<Vec<String>>,

    /// Return log probabilities of output tokens.
    ///
    /// **Providers:** OpenAI
    pub logprobs: Option<bool>,

    /// Number of most likely tokens to return log probabilities for (0-20).
    ///
    /// **Providers:** OpenAI
    pub top_logprobs: Option<i64>,

    // === Tools and function calling ===
    /// Tool/function definitions the model can call.
    ///
    /// **Providers:** OpenAI, Anthropic, Google (`tools[].functionDeclarations`), Bedrock (`toolConfig.tools[].toolSpec`)
    pub tools: Option<Vec<UniversalTool>>,

    /// How the model should choose which tool to call.
    ///
    /// **Providers:** OpenAI, Anthropic
    pub tool_choice: Option<ToolChoiceConfig>,

    /// Allow multiple tool calls in a single response.
    ///
    /// **Providers:** OpenAI, Anthropic (`tool_choice.disable_parallel_tool_use`)
    pub parallel_tool_calls: Option<bool>,

    // === Response format ===
    /// Constrain output format (text, JSON, or JSON schema).
    ///
    /// **Providers:** OpenAI, Anthropic (`output_format`)
    pub response_format: Option<ResponseFormatConfig>,

    // === Reasoning / Extended thinking ===
    /// Enable extended thinking / chain-of-thought reasoning.
    ///
    /// **Providers:** OpenAI (`reasoning_effort`), Anthropic (`thinking`), Google (`generationConfig.thinkingConfig`), Bedrock (`additionalModelRequestFields.thinking`)
    #[serde(skip_serializing_if = "reasoning_should_skip")]
    pub reasoning: Option<ReasoningConfig>,

    // === Metadata and identification ===
    /// Key-value metadata attached to the request.
    ///
    /// **Providers:** OpenAI, Anthropic (only `user_id`)
    #[ts(type = "Record<string, unknown> | null")]
    pub metadata: Option<Value>,

    /// Store the completion for later use in fine-tuning or evals.
    ///
    /// **Providers:** OpenAI
    pub store: Option<bool>,

    /// References to provider-managed conversation items.
    ///
    /// **Providers:** OpenAI Responses (`input[].type = "item_reference"`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_reference: Option<Vec<ConversationReference>>,

    /// Request priority tier (e.g., "auto", "default").
    ///
    /// **Providers:** OpenAI, Anthropic
    pub service_tier: Option<String>,

    /// Stable cache-bucketing key for prompt caching.
    ///
    /// **Providers:** OpenAI Chat Completions, OpenAI Responses
    pub prompt_cache_key: Option<String>,

    // === Streaming ===
    /// Stream the response as server-sent events.
    ///
    /// **Providers:** OpenAI, Anthropic
    pub stream: Option<bool>,

    // === Provider-specific extras ===
    /// Provider-specific parameters without canonical mappings.
    ///
    /// Keyed by source `ProviderFormat` - only restored when converting back to
    /// the same provider (no cross-provider contamination).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[ts(
        type = r#"Partial<Record<import("./ProviderFormat").ProviderFormat, Record<string, unknown>>>"#
    )]
    pub extras: HashMap<ProviderFormat, Map<String, Value>>,
}

/// A provider-managed item reference used to rebuild conversation context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ConversationReference {
    /// Reference kind.
    #[serde(rename = "type")]
    pub reference_type: ConversationReferenceType,

    /// Provider item ID being referenced.
    pub id: String,
}

/// The kind of provider-managed conversation reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ConversationReferenceType {
    ItemReference,
}

// =============================================================================
// UniversalParams Helper Methods
// =============================================================================

impl UniversalParams {
    /// Resolve an output-token budget for providers that use output-only limits.
    pub fn output_token_budget(&self) -> Option<i64> {
        match self.token_budget {
            Some(TokenBudget::OutputTokens(tokens)) => Some(tokens),
            Some(TokenBudget::TotalTokens(tokens)) => Some(tokens),
            None => None,
        }
    }

    /// Get tool_choice for a provider.
    pub fn tool_choice_for(&self, provider: ProviderFormat) -> Option<Value> {
        let config = self.tool_choice.clone().unwrap_or_default();
        config
            .to_provider(provider, self.parallel_tool_calls)
            .ok()
            .flatten()
    }

    pub(crate) fn validate_reasoning_target(
        &self,
        provider: ProviderFormat,
    ) -> Result<(), TransformError> {
        self.reasoning
            .as_ref()
            .map_or(Ok(()), |reasoning| reasoning.validate_target(provider))
    }

    /// Get reasoning config for a provider.
    ///
    /// This helper reduces boilerplate in adapters by handling the common pattern:
    /// ```ignore
    /// req.params.reasoning.as_ref()
    ///     .and_then(|r| r.to_provider(provider, max_tokens).ok())
    ///     .flatten()
    /// ```
    pub fn reasoning_for(&self, provider: ProviderFormat) -> Option<Value> {
        self.reasoning
            .as_ref()
            .and_then(|r| r.to_provider(provider, self.output_token_budget()).ok())
            .flatten()
    }

    /// Get response_format for a provider.
    ///
    /// This helper reduces boilerplate in adapters by handling the common pattern:
    /// ```ignore
    /// req.params.response_format.as_ref()
    ///     .and_then(|rf| rf.to_provider(provider).ok())
    ///     .flatten()
    /// ```
    pub fn response_format_for(&self, provider: ProviderFormat) -> Option<Value> {
        self.try_response_format_for(provider).ok().flatten()
    }

    /// Get response_format for a provider and preserve conversion failures.
    pub fn try_response_format_for(
        &self,
        provider: ProviderFormat,
    ) -> Result<Option<Value>, TransformError> {
        let Some(format) = &self.response_format else {
            return Ok(None);
        };
        match provider {
            ProviderFormat::Responses => Ok(to_openai_responses_text(
                format,
                self.responses_schema_strict().unwrap_or(false),
            )?),
            _ => format.to_provider(provider),
        }
    }

    /// Effective Responses strictness, inferred only for Anthropic structured output.
    pub fn responses_schema_strict(&self) -> Option<bool> {
        let schema = self.response_format.as_ref()?.json_schema.as_ref()?;
        Some(schema.responses_strict(self.extras.contains_key(&ProviderFormat::Anthropic)))
    }
}

// =============================================================================
// Reasoning Configuration
// =============================================================================

/// Configuration for extended thinking / reasoning capabilities.
///
/// Both `effort` and `budget_tokens` are always populated when reasoning is enabled.
/// The `canonical` field indicates which was the original source of truth:
/// - `Effort`: From OpenAI (effort is canonical, budget_tokens derived)
/// - `BudgetTokens`: From Anthropic/Bedrock budget-based thinking (budget_tokens is canonical, effort derived)
/// - `GoogleThinkingBudget`: From Google `thinkingConfig.thinkingBudget` (preserve Google-native shape on same-provider roundtrip)
/// - `GoogleIncludeThoughts`: From Google `thinkingConfig.includeThoughts` without budget/level (preserve provider default budget)
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ReasoningConfig {
    /// Whether reasoning/thinking is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,

    /// Reasoning effort level.
    /// Always populated when enabled. Used by OpenAI Chat/Responses API.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,

    /// Token budget for thinking.
    /// Always populated when enabled. Used by Anthropic/Google.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<i64>,

    /// Which field is the canonical source of truth.
    /// Indicates whether `effort` or `budget_tokens` was the original value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical: Option<ReasoningCanonical>,

    /// Summary mode for reasoning output.
    /// Maps to OpenAI Responses API's `reasoning.summary` field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<SummaryMode>,
}

impl ReasoningConfig {
    /// Returns true if this config represents "no reasoning" (disabled or empty).
    /// Used for skip_serializing_if to normalize disabled configs to null.
    pub fn is_effectively_disabled(&self) -> bool {
        // Explicitly disabled
        if self.enabled == Some(false) {
            return true;
        }
        // Empty config (no meaningful fields set)
        self.enabled.is_none()
            && self.effort.is_none()
            && self.budget_tokens.is_none()
            && self.summary.is_none()
    }
}

/// Helper for serde skip_serializing_if on Option<ReasoningConfig>.
/// Returns true if the reasoning config should be skipped during serialization.
fn reasoning_should_skip(reasoning: &Option<ReasoningConfig>) -> bool {
    match reasoning {
        None => true,
        Some(config) => config.is_effectively_disabled(),
    }
}

/// Reasoning effort level (portable across providers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    /// Returns the string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl FromStr for ReasoningEffort {
    type Err = ConvertError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "none" => Ok(Self::None),
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            _ => Err(ConvertError::InvalidEnumValue {
                type_name: "ReasoningEffort",
                value: s.to_string(),
            }),
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for ReasoningEffort {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Indicates which field is the canonical source of truth for reasoning configuration.
///
/// When converting between providers, both `effort` and `budget_tokens` are always populated
/// (one derived from the other). This field indicates which was the original source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ReasoningCanonical {
    /// `effort` is the source of truth (from OpenAI Chat/Responses API)
    Effort,
    /// `budget_tokens` is the source of truth (from Anthropic/Bedrock)
    BudgetTokens,
    /// Google `thinkingConfig.thinkingBudget` is the source of truth.
    GoogleThinkingBudget,
    /// Google `thinkingConfig.includeThoughts` was provided without budget/level.
    GoogleIncludeThoughts,
    /// Reasoning is scheduled between tool calls, with effort provided independently.
    BetweenTools,
}

/// Summary mode for reasoning output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum SummaryMode {
    /// No summary included in response.
    None,
    /// Provider decides whether to include summary.
    Auto,
    /// Detailed summary included in response.
    Detailed,
}

impl SummaryMode {
    /// Returns the string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Auto => "auto",
            Self::Detailed => "detailed",
        }
    }
}

impl FromStr for SummaryMode {
    type Err = ConvertError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "none" => Ok(Self::None),
            "auto" => Ok(Self::Auto),
            "detailed" => Ok(Self::Detailed),
            _ => Err(ConvertError::InvalidEnumValue {
                type_name: "SummaryMode",
                value: s.to_string(),
            }),
        }
    }
}

impl fmt::Display for SummaryMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for SummaryMode {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

// =============================================================================
// Tool Choice Configuration
// =============================================================================

/// Tool selection strategy configuration.
///
/// Uses canonical fields (`mode`, `tool_name`) for cross-provider conversion.
///
/// Provider mapping:
/// - OpenAI Chat: `"auto"` | `"none"` | `"required"` | `{ type: "function", function: { name } }`
/// - OpenAI Responses: `"auto"` | `{ type: "function", name }`
/// - Anthropic: `{ type: "auto" | "any" | "none" | "tool", name?, disable_parallel_tool_use? }`
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ToolChoiceConfig {
    /// Selection mode - the semantic intent of the tool choice
    pub mode: Option<ToolChoiceMode>,

    /// Specific tool name (when mode = Tool)
    pub tool_name: Option<String>,
}

/// Tool selection mode (portable across providers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum ToolChoiceMode {
    /// Provider decides whether to use tools
    Auto,
    /// No tools allowed
    None,
    /// Must use a tool (OpenAI "required" / Anthropic "any")
    Required,
    /// Specific tool required (use `tool_name` field)
    Tool,
}

impl ToolChoiceMode {
    /// Returns the string representation (OpenAI format).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Required => "required",
            Self::Tool => "function",
        }
    }

    /// Convert to Anthropic format string.
    pub fn as_anthropic_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Required => "any",
            Self::Tool => "tool",
        }
    }
}

impl FromStr for ToolChoiceMode {
    type Err = ConvertError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "none" => Ok(Self::None),
            "required" | "any" => Ok(Self::Required),
            "tool" | "function" => Ok(Self::Tool),
            _ => Err(ConvertError::InvalidEnumValue {
                type_name: "ToolChoiceMode",
                value: s.to_string(),
            }),
        }
    }
}

impl fmt::Display for ToolChoiceMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for ToolChoiceMode {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

// =============================================================================
// Response Format Configuration
// =============================================================================

/// Response format configuration for structured output.
///
/// Provider mapping:
/// - OpenAI Chat: `{ type: "text" | "json_object" | "json_schema", json_schema? }`
/// - OpenAI Responses: nested under `text.format`
/// - Google: `response_mime_type` + `response_schema`
/// - Anthropic: `{ type: "json_schema", schema, name?, strict?, description? }`
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ResponseFormatConfig {
    /// Output format type
    pub format_type: Option<ResponseFormatType>,

    /// JSON schema configuration (when format_type = JsonSchema)
    pub json_schema: Option<JsonSchemaConfig>,
}

impl ResponseFormatConfig {
    pub fn requires_json_response(&self) -> bool {
        matches!(
            self.format_type,
            Some(ResponseFormatType::JsonObject | ResponseFormatType::JsonSchema)
        )
    }
}

/// Response format type (portable across providers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum ResponseFormatType {
    /// Plain text output (default)
    Text,
    /// JSON object output (unstructured)
    JsonObject,
    /// JSON output conforming to a schema
    JsonSchema,
}

impl ResponseFormatType {
    /// Returns the string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::JsonObject => "json_object",
            Self::JsonSchema => "json_schema",
        }
    }
}

impl FromStr for ResponseFormatType {
    type Err = ConvertError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json_object" => Ok(Self::JsonObject),
            "json_schema" => Ok(Self::JsonSchema),
            _ => Err(ConvertError::InvalidEnumValue {
                type_name: "ResponseFormatType",
                value: s.to_string(),
            }),
        }
    }
}

impl fmt::Display for ResponseFormatType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for ResponseFormatType {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// JSON schema configuration for structured output.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JsonSchemaConfig {
    /// Schema name (required by OpenAI)
    pub name: String,

    /// The JSON schema definition
    #[ts(type = "Record<string, unknown>")]
    pub schema: Value,

    /// Whether to enable strict schema validation
    pub strict: Option<bool>,

    /// Human-readable description of the schema
    pub description: Option<String>,
}

// =============================================================================
// Stop Sequences Helper
// =============================================================================

/// Parse stop sequences from a JSON value.
///
/// Handles:
/// - `"single_string"` → `vec!["single_string"]`
/// - `["arr", "of", "strings"]` → `vec!["arr", "of", "strings"]`
/// - Other types → `None`
pub fn parse_stop_sequences(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(arr) => {
            let sequences: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            if sequences.is_empty() {
                None
            } else {
                Some(sequences)
            }
        }
        _ => None,
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct UniversalMetadataUserView {
    pub user_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serde_json::json;

    #[test]
    fn test_parse_stop_sequences_single_string() {
        let value = json!("stop");
        assert_eq!(parse_stop_sequences(&value), Some(vec!["stop".to_string()]));
    }

    #[test]
    fn test_parse_stop_sequences_array_of_strings() {
        let value = json!(["stop1", "stop2"]);
        assert_eq!(
            parse_stop_sequences(&value),
            Some(vec!["stop1".to_string(), "stop2".to_string()])
        );
    }

    #[test]
    fn test_parse_stop_sequences_empty_array() {
        let value = json!([]);
        assert_eq!(parse_stop_sequences(&value), None);
    }

    #[test]
    fn test_parse_stop_sequences_array_with_non_strings() {
        let value = json!([1, 2, 3]);
        assert_eq!(parse_stop_sequences(&value), None);
    }

    #[test]
    fn test_parse_stop_sequences_mixed_array() {
        let value = json!(["stop", 1, "end"]);
        assert_eq!(
            parse_stop_sequences(&value),
            Some(vec!["stop".to_string(), "end".to_string()])
        );
    }

    #[test]
    fn test_parse_stop_sequences_null() {
        let value = json!(null);
        assert_eq!(parse_stop_sequences(&value), None);
    }

    #[test]
    fn test_parse_stop_sequences_number() {
        let value = json!(42);
        assert_eq!(parse_stop_sequences(&value), None);
    }

    #[test]
    fn test_parse_stop_sequences_object() {
        let value = json!({});
        assert_eq!(parse_stop_sequences(&value), None);
    }

    #[test]
    fn test_parse_stop_sequences_boolean() {
        let value = json!(true);
        assert_eq!(parse_stop_sequences(&value), None);
    }

    #[test]
    fn test_tool_choice_for_anthropic_synthesizes_auto_for_disabled_parallel() {
        let params = UniversalParams {
            parallel_tool_calls: Some(false),
            ..Default::default()
        };

        let tool_choice = params
            .tool_choice_for(crate::capabilities::ProviderFormat::Anthropic)
            .expect("Anthropic tool_choice should be synthesized");
        let tool_choice: crate::providers::anthropic::generated::ToolChoice =
            crate::serde_json::from_value(tool_choice).unwrap();

        assert_eq!(
            tool_choice.tool_choice_type,
            crate::providers::anthropic::generated::ToolChoiceType::Auto
        );
        assert_eq!(tool_choice.disable_parallel_tool_use, Some(true));
    }
}
