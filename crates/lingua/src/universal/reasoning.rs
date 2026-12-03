/*!
Reasoning conversion utilities for cross-provider semantic translation.

This module provides heuristics for converting between different providers'
reasoning/thinking configurations:
- OpenAI Chat: `reasoning_effort` (low/medium/high)
- OpenAI Responses: `reasoning` object with `effort` and `summary` fields
- Anthropic: `thinking.budget_tokens`
- Google: `thinkingConfig.thinkingBudget`

## Canonical Format

The universal representation uses `budget_tokens` as the single canonical field.
Adapters convert between provider-specific formats (like OpenAI's effort levels)
and the canonical token budget at the provider boundary.

## Design

The conversion uses documented, deterministic heuristics:
- `effort_to_budget`: Converts effort level to token budget using multipliers
- `budget_to_effort`: Converts token budget to effort level using thresholds

All conversions happen in adapter code via trait implementations, not in universal types.

## Usage

```ignore
use crate::universal::request::ReasoningConfig;
use crate::providers::openai::generated::ReasoningEffort as OpenAIEffort;

// FROM OpenAI: Use tuple-based From trait for context-aware conversion
let config: ReasoningConfig = (openai_effort, Some(max_tokens)).into();

// FROM OpenAI: Fallback without max_tokens (uses DEFAULT_MAX_TOKENS)
let config: ReasoningConfig = (&openai_reasoning).into();

// FROM Anthropic: Direct conversion (already uses budget_tokens)
let config: ReasoningConfig = (&anthropic_thinking).into();

// TO provider: Convert at adapter boundary
let output = config.to_provider(ProviderFormat::Anthropic, Some(4096))?;
```
*/

use crate::capabilities::ProviderFormat;
use crate::processing::transform::TransformError;
use crate::providers::anthropic::generated::{Thinking, ThinkingType};
use crate::providers::openai::generated::{
    Reasoning as GeneratedOpenAIReasoning, ReasoningEffort as GeneratedOpenAIReasoningEffort,
    Summary as OpenAISummary,
};
use crate::providers::openai::params::{
    OpenAIReasoning, OpenAIReasoningEffort as OpenAIReasoningEffortParam,
};
use crate::serde_json::{Map, Value, json};
#[cfg(test)]
use crate::universal::request::SummaryMode;
use crate::universal::request::{ReasoningCanonical, ReasoningConfig, ReasoningEffort};

// =============================================================================
// Heuristic Constants
// =============================================================================

/// Multiplier for "low" effort (25% of max_tokens)
pub const EFFORT_LOW_MULTIPLIER: f64 = 0.25;

/// Multiplier for "medium" effort (50% of max_tokens)
pub const EFFORT_MEDIUM_MULTIPLIER: f64 = 0.50;

/// Multiplier for "high" effort (75% of max_tokens)
pub const EFFORT_HIGH_MULTIPLIER: f64 = 0.75;

/// Multiplier for "xhigh" effort (100% of max_tokens)
pub const EFFORT_XHIGH_MULTIPLIER: f64 = 1.0;

/// Threshold below which budget is considered "low" effort
pub const EFFORT_LOW_THRESHOLD: f64 = 0.35;

/// Threshold above which budget is considered "high" effort
pub const EFFORT_HIGH_THRESHOLD: f64 = 0.65;

/// Minimum thinking budget for Anthropic
pub const MIN_THINKING_BUDGET: i64 = 1024;

/// Default max_tokens to use when not specified
pub const DEFAULT_MAX_TOKENS: i64 = 4096;

/// Default reasoning effort when enabled but no budget specified
pub const DEFAULT_REASONING_EFFORT: ReasoningEffort = ReasoningEffort::Medium;

// =============================================================================
// Effort ↔ Budget Conversion
// =============================================================================

/// Convert effort level to token budget.
///
/// Uses multipliers applied to max_tokens:
/// - low: 25% of max_tokens
/// - medium: 50% of max_tokens
/// - high: 75% of max_tokens
///
/// Result is clamped to minimum of 1024 tokens (Anthropic requirement).
///
/// # Parameters
/// - `effort`: The reasoning effort level
/// - `max_tokens`: Maximum tokens (must be positive, uses DEFAULT_MAX_TOKENS if None/invalid)
///
/// # Validation
/// - If `max_tokens` is None, zero, or negative, uses `DEFAULT_MAX_TOKENS` (4096)
pub fn effort_to_budget(effort: ReasoningEffort, max_tokens: Option<i64>) -> i64 {
    let max = match max_tokens {
        Some(value) if value > 0 => value,
        _ => DEFAULT_MAX_TOKENS, // Use default for None, zero, or negative
    };

    let multiplier = match effort {
        ReasoningEffort::None => return 0,
        ReasoningEffort::Minimal => EFFORT_LOW_MULTIPLIER,
        ReasoningEffort::Low => EFFORT_LOW_MULTIPLIER,
        ReasoningEffort::Medium => EFFORT_MEDIUM_MULTIPLIER,
        ReasoningEffort::High => EFFORT_HIGH_MULTIPLIER,
        ReasoningEffort::Xhigh | ReasoningEffort::Max => EFFORT_XHIGH_MULTIPLIER,
    };
    let budget = (max as f64 * multiplier).floor() as i64;
    budget.max(MIN_THINKING_BUDGET)
}

/// Convert token budget to effort level.
///
/// Uses ratio of budget/max_tokens with thresholds:
/// - ratio < 0.35: low
/// - 0.35 <= ratio < 0.65: medium
/// - ratio >= 0.65: high
///
/// # Parameters
/// - `budget`: Token budget (must be positive, returns default effort if <= 0)
/// - `max_tokens`: Maximum tokens (must be positive, uses DEFAULT_MAX_TOKENS if None/invalid)
///
/// # Validation
/// - If `max_tokens` is None, zero, or negative, uses `DEFAULT_MAX_TOKENS` (4096)
/// - If `budget` is zero or negative, returns `DEFAULT_REASONING_EFFORT` (Medium)
pub fn budget_to_effort(budget: i64, max_tokens: Option<i64>) -> ReasoningEffort {
    // Validate max_tokens - must be strictly positive
    let max = match max_tokens {
        Some(value) if value > 0 => value,
        _ => DEFAULT_MAX_TOKENS, // Use default for None, zero, or negative
    };

    // Validate budget - if invalid, return default effort
    if budget <= 0 {
        return ReasoningEffort::None;
    }

    let ratio = budget as f64 / max as f64;

    if ratio < EFFORT_LOW_THRESHOLD {
        ReasoningEffort::Low
    } else if ratio < EFFORT_HIGH_THRESHOLD {
        ReasoningEffort::Medium
    } else {
        ReasoningEffort::High
    }
}

// =============================================================================
// Typed From Implementations for Provider-to-Universal Conversions
// =============================================================================

/// Convert Anthropic Thinking to ReasoningConfig.
///
/// Anthropic's thinking uses `budget_tokens` as canonical. Effort is derived.
impl From<&Thinking> for ReasoningConfig {
    fn from(thinking: &Thinking) -> Self {
        let enabled = match thinking.thinking_type {
            ThinkingType::BetweenTools => {
                return ReasoningConfig {
                    enabled: Some(true),
                    canonical: Some(ReasoningCanonical::BetweenTools),
                    ..Default::default()
                };
            }
            ThinkingType::Enabled | ThinkingType::Adaptive => true,
            ThinkingType::Disabled => false,
        };
        let budget_tokens = thinking.budget_tokens;
        let effort = budget_tokens.map(|b| budget_to_effort(b, None));

        ReasoningConfig {
            enabled: Some(enabled),
            effort,
            budget_tokens,
            canonical: Some(ReasoningCanonical::BudgetTokens),
            ..Default::default()
        }
    }
}

impl From<&GeneratedOpenAIReasoningEffort> for ReasoningEffort {
    fn from(effort: &GeneratedOpenAIReasoningEffort) -> Self {
        match effort {
            GeneratedOpenAIReasoningEffort::Minimal => ReasoningEffort::Minimal,
            GeneratedOpenAIReasoningEffort::Low => ReasoningEffort::Low,
            GeneratedOpenAIReasoningEffort::Medium => ReasoningEffort::Medium,
            GeneratedOpenAIReasoningEffort::High => ReasoningEffort::High,
            GeneratedOpenAIReasoningEffort::None => ReasoningEffort::None,
            GeneratedOpenAIReasoningEffort::Xhigh => ReasoningEffort::Xhigh,
            GeneratedOpenAIReasoningEffort::Max => ReasoningEffort::Max,
        }
    }
}

impl From<GeneratedOpenAIReasoningEffort> for ReasoningEffort {
    fn from(effort: GeneratedOpenAIReasoningEffort) -> Self {
        (&effort).into()
    }
}

impl From<OpenAIReasoningEffortParam> for ReasoningEffort {
    fn from(effort: OpenAIReasoningEffortParam) -> Self {
        match effort {
            OpenAIReasoningEffortParam::None => ReasoningEffort::None,
            OpenAIReasoningEffortParam::Minimal => ReasoningEffort::Minimal,
            OpenAIReasoningEffortParam::Low => ReasoningEffort::Low,
            OpenAIReasoningEffortParam::Medium => ReasoningEffort::Medium,
            OpenAIReasoningEffortParam::High => ReasoningEffort::High,
            OpenAIReasoningEffortParam::Xhigh => ReasoningEffort::Xhigh,
            OpenAIReasoningEffortParam::Max => ReasoningEffort::Max,
        }
    }
}

impl From<&OpenAIReasoningEffortParam> for ReasoningEffort {
    fn from(effort: &OpenAIReasoningEffortParam) -> Self {
        (*effort).into()
    }
}

/// Convert OpenAI ReasoningEffort to ReasoningConfig with context (for Chat API).
///
/// OpenAI's effort is canonical. Budget_tokens is derived.
/// Takes max_tokens as context to compute accurate budget_tokens.
impl From<(OpenAIReasoningEffortParam, Option<i64>)> for ReasoningConfig {
    fn from((effort, max_tokens): (OpenAIReasoningEffortParam, Option<i64>)) -> Self {
        let universal_effort = effort.into();
        // Derive budget_tokens from effort
        let budget_tokens = effort_to_budget(universal_effort, max_tokens);

        ReasoningConfig {
            enabled: Some(true),
            effort: Some(universal_effort),
            budget_tokens: Some(budget_tokens),
            canonical: Some(ReasoningCanonical::Effort),
            ..Default::default()
        }
    }
}

impl From<(GeneratedOpenAIReasoningEffort, Option<i64>)> for ReasoningConfig {
    fn from((effort, max_tokens): (GeneratedOpenAIReasoningEffort, Option<i64>)) -> Self {
        let universal_effort = effort.into();
        let budget_tokens = effort_to_budget(universal_effort, max_tokens);

        ReasoningConfig {
            enabled: Some(true),
            effort: Some(universal_effort),
            budget_tokens: Some(budget_tokens),
            canonical: Some(ReasoningCanonical::Effort),
            ..Default::default()
        }
    }
}

/// Convert OpenAI Reasoning to ReasoningConfig (for Responses API) - fallback.
///
/// OpenAI's effort is canonical. Budget_tokens is derived.
/// Uses DEFAULT_MAX_TOKENS for effort→budget conversion when max_tokens is not available.
/// For context-aware conversion, use the tuple-based From impl.
impl From<&GeneratedOpenAIReasoning> for ReasoningConfig {
    fn from(reasoning: &GeneratedOpenAIReasoning) -> Self {
        // Extract effort and derive budget_tokens
        let (effort, budget_tokens) = reasoning
            .effort
            .as_ref()
            .map(|e| {
                let universal_effort = e.into();
                let budget = effort_to_budget(universal_effort, None); // Uses DEFAULT_MAX_TOKENS
                (universal_effort, budget)
            })
            .map_or((None, None), |(e, b)| (Some(e), Some(b)));

        let summary = reasoning
            .summary
            .as_ref()
            .or(reasoning.generate_summary.as_ref())
            .map(|s| match s {
                OpenAISummary::Auto => crate::universal::request::SummaryMode::Auto,
                OpenAISummary::Concise => crate::universal::request::SummaryMode::Auto, // Map concise to auto
                OpenAISummary::Detailed => crate::universal::request::SummaryMode::Detailed,
            });

        ReasoningConfig {
            enabled: Some(true),
            effort,
            budget_tokens,
            canonical: Some(ReasoningCanonical::Effort),
            summary,
        }
    }
}

/// Convert OpenAI Reasoning to ReasoningConfig with context (for Responses API).
///
/// OpenAI's effort is canonical. Budget_tokens is derived.
/// Takes max_tokens as context to compute accurate budget_tokens.
impl From<(&GeneratedOpenAIReasoning, Option<i64>)> for ReasoningConfig {
    fn from((reasoning, max_tokens): (&GeneratedOpenAIReasoning, Option<i64>)) -> Self {
        // Extract effort and derive budget_tokens
        let (effort, budget_tokens) = reasoning
            .effort
            .as_ref()
            .map(|e| {
                let universal_effort = e.into();
                let budget = effort_to_budget(universal_effort, max_tokens);
                (universal_effort, budget)
            })
            .map_or((None, None), |(e, b)| (Some(e), Some(b)));

        let summary = reasoning
            .summary
            .as_ref()
            .or(reasoning.generate_summary.as_ref())
            .map(|s| match s {
                OpenAISummary::Auto => crate::universal::request::SummaryMode::Auto,
                OpenAISummary::Concise => crate::universal::request::SummaryMode::Auto, // Map concise to auto
                OpenAISummary::Detailed => crate::universal::request::SummaryMode::Detailed,
            });

        ReasoningConfig {
            enabled: Some(true),
            effort,
            budget_tokens,
            canonical: Some(ReasoningCanonical::Effort),
            summary,
        }
    }
}

impl From<(&OpenAIReasoning, Option<i64>)> for ReasoningConfig {
    fn from((reasoning, max_tokens): (&OpenAIReasoning, Option<i64>)) -> Self {
        let (effort, budget_tokens) = reasoning
            .effort
            .map(|e| {
                let universal_effort = e.into();
                let budget = effort_to_budget(universal_effort, max_tokens);
                (universal_effort, budget)
            })
            .map_or((None, None), |(e, b)| (Some(e), Some(b)));

        let summary = reasoning
            .summary
            .as_ref()
            .or(reasoning.generate_summary.as_ref())
            .map(|s| match s {
                OpenAISummary::Auto => crate::universal::request::SummaryMode::Auto,
                OpenAISummary::Concise => crate::universal::request::SummaryMode::Auto,
                OpenAISummary::Detailed => crate::universal::request::SummaryMode::Detailed,
            });

        ReasoningConfig {
            enabled: Some(true),
            effort,
            budget_tokens,
            canonical: Some(ReasoningCanonical::Effort),
            summary,
        }
    }
}

impl From<&OpenAIReasoning> for ReasoningConfig {
    fn from(reasoning: &OpenAIReasoning) -> Self {
        (reasoning, None).into()
    }
}

// =============================================================================
// to_provider Method for TO Conversions
// =============================================================================

impl ReasoningConfig {
    pub(crate) fn validate_target(&self, provider: ProviderFormat) -> Result<(), TransformError> {
        if self.canonical == Some(ReasoningCanonical::BetweenTools) && !provider.is_anthropic() {
            return Err(TransformError::ValidationFailed {
                target: provider,
                reason: "Target does not support between_tools thinking".to_string(),
            });
        }
        Ok(())
    }

    /// Convert this config to a provider-specific value.
    ///
    /// # Arguments
    /// * `provider` - Target provider format
    /// * `max_tokens` - Max tokens for effort→budget conversion (for Anthropic/Google)
    ///
    /// # Returns
    /// `Ok(Some(value))` if conversion succeeded
    /// `Ok(None)` if reasoning is not enabled or no value should be set
    /// `Err(_)` if conversion failed
    pub fn to_provider(
        &self,
        provider: ProviderFormat,
        max_tokens: Option<i64>,
    ) -> Result<Option<Value>, TransformError> {
        self.validate_target(provider)?;
        if self.canonical == Some(ReasoningCanonical::BetweenTools) {
            return crate::serde_json::to_value(Thinking {
                budget_tokens: None,
                display: None,
                thinking_type: ThinkingType::BetweenTools,
            })
            .map(Some)
            .map_err(|error| TransformError::SerializationFailed(error.to_string()));
        }

        match provider {
            ProviderFormat::ChatCompletions => {
                Ok(to_openai_chat(self, max_tokens).map(Value::String))
            }
            ProviderFormat::Responses => Ok(to_openai_responses(self, max_tokens)),
            ProviderFormat::Anthropic => Ok(to_anthropic(self, max_tokens)),
            ProviderFormat::Converse => Ok(to_anthropic(self, max_tokens)), // Bedrock uses same format as Anthropic
            ProviderFormat::Google => Ok(to_google(self, max_tokens)),
            _ => Ok(None),
        }
    }
}

// =============================================================================
// Value-based Helper Functions - For Providers Without Typed Params
// =============================================================================

/// Parse Google `thinkingConfig` object into ReasoningConfig.
///
/// Google doesn't have typed params yet, so we still need Value-based parsing.
pub fn from_google(config: &Value) -> ReasoningConfig {
    let enabled = config
        .get("includeThoughts")
        .and_then(Value::as_bool)
        .or_else(|| {
            // If thinkingBudget > 0, thinking is enabled
            config
                .get("thinkingBudget")
                .and_then(Value::as_i64)
                .map(|b| b > 0)
        });

    let budget_tokens = config.get("thinkingBudget").and_then(Value::as_i64);
    let effort = budget_tokens.map(|b| budget_to_effort(b, None));
    let canonical = if budget_tokens.is_some() {
        ReasoningCanonical::GoogleThinkingBudget
    } else {
        ReasoningCanonical::GoogleIncludeThoughts
    };

    ReasoningConfig {
        enabled,
        effort,
        budget_tokens,
        canonical: Some(canonical),
        ..Default::default()
    }
}

// =============================================================================
// Private Helper Functions - TO Provider Formats
// =============================================================================

/// Convert ReasoningConfig to OpenAI Chat `reasoning_effort` string.
fn to_openai_chat(config: &ReasoningConfig, max_tokens: Option<i64>) -> Option<String> {
    if config.enabled != Some(true) {
        return None;
    }

    // Use effort directly (always populated when enabled)
    if let Some(effort) = config.effort {
        return Some(effort.to_string());
    }

    // Fallback: convert budget_tokens → effort
    if let Some(budget) = config.budget_tokens {
        let effort = budget_to_effort(budget, max_tokens);
        return Some(effort.to_string());
    }

    // If just enabled with no specifics, use default effort
    Some(DEFAULT_REASONING_EFFORT.to_string())
}

/// Convert ReasoningConfig to OpenAI Responses API `reasoning` object.
fn to_openai_responses(config: &ReasoningConfig, max_tokens: Option<i64>) -> Option<Value> {
    if config.enabled != Some(true) {
        return None;
    }

    let mut obj = Map::new();

    // Use effort directly (always populated when enabled)
    let effort_str = if let Some(effort) = config.effort {
        effort.to_string()
    } else if let Some(budget) = config.budget_tokens {
        // Fallback: convert budget_tokens → effort
        budget_to_effort(budget, max_tokens).to_string()
    } else {
        DEFAULT_REASONING_EFFORT.to_string() // Default if only enabled=true
    };

    obj.insert("effort".into(), Value::String(effort_str));

    // Summary
    if let Some(summary) = config.summary {
        obj.insert("summary".into(), Value::String(summary.to_string()));
    }

    Some(Value::Object(obj))
}

/// Convert ReasoningConfig to Anthropic `thinking` object.
///
/// Returns:
/// - `Some({ type: "disabled" })` when explicitly disabled
/// - `Some({ type: "enabled", budget_tokens: N })` when enabled
/// - `None` when not specified (no thinking field)
fn to_anthropic(config: &ReasoningConfig, max_tokens: Option<i64>) -> Option<Value> {
    if config.effort == Some(ReasoningEffort::None) {
        return Some(json!({ "type": "disabled" }));
    }

    match config.enabled {
        // Explicitly disabled - return disabled payload
        Some(false) => Some(json!({ "type": "disabled" })),
        // Enabled - return enabled payload with budget
        Some(true) => {
            // Use budget_tokens directly (always populated when enabled)
            // Fallback: derive from effort
            let budget = config.budget_tokens.unwrap_or_else(|| {
                config
                    .effort
                    .map(|e| effort_to_budget(e, max_tokens))
                    .unwrap_or(MIN_THINKING_BUDGET)
            });
            Some(json!({
                "type": "enabled",
                "budget_tokens": budget
            }))
        }
        // Not specified - no thinking field
        None => None,
    }
}

/// Convert ReasoningConfig to Google `thinkingConfig` object.
///
/// Returns:
/// - `Some({ thinkingBudget: 0 })` when explicitly disabled
/// - `Some({ includeThoughts: true, thinkingBudget: N })` when enabled
/// - `None` when not specified (no thinkingConfig field)
fn to_google(config: &ReasoningConfig, max_tokens: Option<i64>) -> Option<Value> {
    if config.effort == Some(ReasoningEffort::None) {
        return Some(json!({ "thinkingBudget": 0 }));
    }

    match config.enabled {
        // Explicitly disabled - return disabled payload
        Some(false) => Some(json!({ "thinkingBudget": 0 })),
        // Enabled - return enabled payload with budget
        Some(true) => {
            // Use budget_tokens directly (always populated when enabled)
            // Fallback: derive from effort
            let budget = config.budget_tokens.unwrap_or_else(|| {
                config
                    .effort
                    .map(|e| effort_to_budget(e, max_tokens))
                    .unwrap_or(MIN_THINKING_BUDGET)
            });
            Some(json!({
                "includeThoughts": true,
                "thinkingBudget": budget
            }))
        }
        // Not specified - no thinkingConfig field
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_effort_to_budget() {
        // With default max_tokens (4096)
        assert_eq!(effort_to_budget(ReasoningEffort::Low, None), 1024); // 4096 * 0.25 = 1024
        assert_eq!(effort_to_budget(ReasoningEffort::Medium, None), 2048); // 4096 * 0.50 = 2048
        assert_eq!(effort_to_budget(ReasoningEffort::High, None), 3072); // 4096 * 0.75 = 3072

        // With custom max_tokens
        assert_eq!(effort_to_budget(ReasoningEffort::Medium, Some(8192)), 4096);

        // Minimum budget enforced
        assert_eq!(effort_to_budget(ReasoningEffort::Low, Some(1000)), 1024); // Would be 250, clamped to 1024
    }

    #[test]
    fn test_budget_to_effort() {
        // With default max_tokens (4096)
        assert_eq!(budget_to_effort(500, None), ReasoningEffort::Low); // 500/4096 = 0.12 < 0.35
        assert_eq!(budget_to_effort(2000, None), ReasoningEffort::Medium); // 2000/4096 = 0.49
        assert_eq!(budget_to_effort(3000, None), ReasoningEffort::High); // 3000/4096 = 0.73 >= 0.65

        // With custom max_tokens
        assert_eq!(budget_to_effort(4096, Some(8192)), ReasoningEffort::Medium);
        // 4096/8192 = 0.5
    }

    #[test]
    fn test_roundtrip_effort() {
        // effort → budget → effort should preserve the original level
        for effort in [
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
        ] {
            let budget = effort_to_budget(effort, Some(4096));
            let back = budget_to_effort(budget, Some(4096));
            assert_eq!(effort, back, "Roundtrip failed for {:?}", effort);
        }
    }

    #[test]
    fn test_from_anthropic_thinking() {
        let thinking = Thinking {
            thinking_type: ThinkingType::Enabled,
            budget_tokens: Some(2048),
            display: None,
        };
        let config = ReasoningConfig::from(&thinking);
        assert_eq!(config.enabled, Some(true));
        assert_eq!(config.budget_tokens, Some(2048));
    }

    #[test]
    fn test_to_anthropic_thinking() {
        let config = ReasoningConfig {
            enabled: Some(true),
            budget_tokens: Some(2048),
            ..Default::default()
        };

        let thinking = config
            .to_provider(ProviderFormat::Anthropic, Some(4096))
            .unwrap()
            .unwrap();
        assert_eq!(thinking.get("type").unwrap(), "enabled");
        assert_eq!(thinking.get("budget_tokens").unwrap(), 2048);
    }

    #[test]
    fn test_to_openai_chat_reasoning() {
        let config = ReasoningConfig {
            enabled: Some(true),
            budget_tokens: Some(2048),
            ..Default::default()
        };

        let effort = config
            .to_provider(ProviderFormat::ChatCompletions, Some(4096))
            .unwrap()
            .unwrap();
        assert_eq!(effort.as_str().unwrap(), "medium"); // 2048/4096 = 0.5 → medium
    }

    #[test]
    fn test_from_openai_reasoning_effort() {
        // Test tuple-based conversion with max_tokens
        let config = ReasoningConfig::from((OpenAIReasoningEffortParam::High, Some(4096)));
        assert_eq!(config.enabled, Some(true));
        assert_eq!(config.budget_tokens, Some(3072)); // 75% of 4096
    }

    #[test]
    fn test_from_openai_reasoning_effort_preserves_openai_specific_values() {
        let minimal = ReasoningConfig::from((OpenAIReasoningEffortParam::Minimal, Some(4096)));
        assert_eq!(minimal.effort, Some(ReasoningEffort::Minimal));
        assert_eq!(
            minimal
                .to_provider(ProviderFormat::Responses, Some(4096))
                .unwrap(),
            Some(json!({ "effort": "minimal" }))
        );

        let xhigh = ReasoningConfig::from((OpenAIReasoningEffortParam::Xhigh, Some(4096)));
        assert_eq!(xhigh.effort, Some(ReasoningEffort::Xhigh));
        assert_eq!(
            xhigh
                .to_provider(ProviderFormat::ChatCompletions, Some(4096))
                .unwrap(),
            Some(Value::String("xhigh".to_string()))
        );

        let none = ReasoningConfig::from((OpenAIReasoningEffortParam::None, Some(4096)));
        assert_eq!(none.effort, Some(ReasoningEffort::None));
        assert_eq!(none.budget_tokens, Some(0));
    }

    #[test]
    fn test_from_openai_responses_reasoning() {
        let reasoning = OpenAIReasoning {
            effort: Some(OpenAIReasoningEffortParam::High),
            mode: None,
            context: None,
            summary: Some(OpenAISummary::Detailed),
            generate_summary: None,
            ..Default::default()
        };

        // Test fallback conversion (uses DEFAULT_MAX_TOKENS)
        let config_fallback = ReasoningConfig::from(&reasoning);
        assert_eq!(config_fallback.enabled, Some(true));
        assert_eq!(config_fallback.budget_tokens, Some(3072)); // 75% of DEFAULT_MAX_TOKENS (4096)
        assert_eq!(config_fallback.summary, Some(SummaryMode::Detailed));

        // Test context-aware conversion with custom max_tokens
        let config_context = ReasoningConfig::from((&reasoning, Some(8192)));
        assert_eq!(config_context.enabled, Some(true));
        assert_eq!(config_context.budget_tokens, Some(6144)); // 75% of 8192
        assert_eq!(config_context.summary, Some(SummaryMode::Detailed));
    }

    #[test]
    fn test_to_bedrock_thinking() {
        // Bedrock uses the same format as Anthropic for Claude models
        let config = ReasoningConfig {
            enabled: Some(true),
            budget_tokens: Some(3072),
            ..Default::default()
        };

        let thinking = config
            .to_provider(ProviderFormat::Converse, Some(4096))
            .unwrap()
            .unwrap();
        assert_eq!(thinking.get("type").unwrap(), "enabled");
        assert_eq!(thinking.get("budget_tokens").unwrap(), 3072);
    }

    #[test]
    fn test_to_bedrock_thinking_with_budget() {
        // When budget_tokens is explicitly set, it should be used directly
        let config = ReasoningConfig {
            enabled: Some(true),
            budget_tokens: Some(5000),
            ..Default::default()
        };

        let thinking = config
            .to_provider(ProviderFormat::Converse, Some(8192))
            .unwrap()
            .unwrap();
        assert_eq!(thinking.get("type").unwrap(), "enabled");
        assert_eq!(thinking.get("budget_tokens").unwrap(), 5000);
    }

    #[test]
    fn test_to_bedrock_thinking_disabled() {
        // When explicitly disabled, should return { type: "disabled" }
        let config = ReasoningConfig {
            enabled: Some(false),
            ..Default::default()
        };

        let result = config
            .to_provider(ProviderFormat::Converse, Some(4096))
            .unwrap()
            .unwrap();
        assert_eq!(result.get("type").unwrap(), "disabled");
    }

    #[test]
    fn test_to_anthropic_thinking_disabled() {
        // When explicitly disabled, should return { type: "disabled" }
        let config = ReasoningConfig {
            enabled: Some(false),
            ..Default::default()
        };

        let result = config
            .to_provider(ProviderFormat::Anthropic, Some(4096))
            .unwrap()
            .unwrap();
        assert_eq!(result.get("type").unwrap(), "disabled");
    }

    #[test]
    fn test_to_anthropic_thinking_not_specified() {
        // When not specified (enabled: None), should return None
        let config = ReasoningConfig {
            enabled: None,
            budget_tokens: None,
            ..Default::default()
        };

        let result = config
            .to_provider(ProviderFormat::Anthropic, Some(4096))
            .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_to_google_thinking_disabled() {
        // When explicitly disabled, should return { thinkingBudget: 0 }
        let config = ReasoningConfig {
            enabled: Some(false),
            ..Default::default()
        };

        let result = config
            .to_provider(ProviderFormat::Google, Some(4096))
            .unwrap()
            .unwrap();
        assert_eq!(result.get("thinkingBudget").unwrap(), 0);
        assert!(result.get("includeThoughts").is_none());
    }

    #[test]
    fn test_to_google_thinking_not_specified() {
        // When not specified (enabled: None), should return None
        let config = ReasoningConfig {
            enabled: None,
            budget_tokens: None,
            ..Default::default()
        };

        let result = config
            .to_provider(ProviderFormat::Google, Some(4096))
            .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_budget_to_effort_edge_cases() {
        let test_cases = vec![
            // (budget, max_tokens, expected_effort, description)
            (
                2048,
                Some(0),
                ReasoningEffort::Medium,
                "zero max_tokens uses DEFAULT",
            ),
            (
                1200,
                Some(-100),
                ReasoningEffort::Low,
                "negative max_tokens uses DEFAULT (1200/4096=0.29<0.35)",
            ),
            (
                0,
                Some(4096),
                ReasoningEffort::None,
                "zero budget maps to none",
            ),
            (
                -1000,
                Some(4096),
                ReasoningEffort::None,
                "negative budget maps to none",
            ),
            (
                -500,
                Some(-200),
                ReasoningEffort::None,
                "both negative maps to none",
            ),
        ];

        for (budget, max_tokens, expected, description) in test_cases {
            assert_eq!(
                budget_to_effort(budget, max_tokens),
                expected,
                "Failed: {}",
                description
            );
        }
    }

    #[test]
    fn test_effort_to_budget_edge_cases() {
        let test_cases = vec![
            // (effort, max_tokens, expected_budget, description)
            (
                ReasoningEffort::Medium,
                Some(0),
                2048,
                "zero max_tokens uses DEFAULT (4096*0.5)",
            ),
            (
                ReasoningEffort::High,
                Some(-1000),
                3072,
                "negative max_tokens uses DEFAULT (4096*0.75)",
            ),
            (
                ReasoningEffort::Low,
                Some(-50),
                1024,
                "negative max_tokens clamped to minimum",
            ),
        ];

        for (effort, max_tokens, expected, description) in test_cases {
            assert_eq!(
                effort_to_budget(effort, max_tokens),
                expected,
                "Failed: {}",
                description
            );
        }
    }
}
