/*!
Tool choice conversion utilities for cross-provider semantic translation.

This module provides bidirectional conversion between different providers'
tool choice configurations:
- OpenAI Chat: `"auto"` | `"none"` | `"required"` | `{ type: "function", function: { name } }`
- OpenAI Responses: `"auto"` | `{ type: "function", name }`
- Anthropic: `{ type: "auto" | "any" | "none" | "tool", name?, disable_parallel_tool_use? }`
- Bedrock Converse: `{ auto: {} }` | `{ any: {} }` | `{ tool: { name } }` (no "none" member)

## Design

Uses canonical fields (`mode`, `tool_name`) for cross-provider conversion.

## Usage

```ignore
use std::convert::TryInto;
use crate::capabilities::ProviderFormat;
use crate::universal::request::ToolChoiceConfig;

// FROM: Parse provider-specific value to universal config
let config: ToolChoiceConfig = (ProviderFormat::Anthropic, &raw_json).try_into()?;

// TO: Convert universal config to provider-specific value
let output = config.to_provider(ProviderFormat::Anthropic, Some(false))?;
```
*/

use std::convert::TryFrom;

use crate::capabilities::ProviderFormat;
use crate::processing::transform::TransformError;
use crate::providers::anthropic::generated::ToolChoice;
#[cfg(feature = "bedrock")]
use crate::providers::bedrock::request::BedrockToolChoice;
use crate::serde_json::{self, Value, json};
use crate::universal::request::{ToolChoiceConfig, ToolChoiceMode};

// =============================================================================
// TryFrom Implementation for FROM Conversions
// =============================================================================

impl<'a> TryFrom<(ProviderFormat, &'a Value)> for ToolChoiceConfig {
    type Error = TransformError;

    fn try_from((provider, value): (ProviderFormat, &'a Value)) -> Result<Self, Self::Error> {
        match provider {
            ProviderFormat::ChatCompletions => from_openai_chat(value),
            ProviderFormat::Responses => from_openai_responses(value),
            ProviderFormat::Anthropic => serde_json::from_value::<ToolChoice>(value.clone())
                .map(|tc| ToolChoiceConfig::from(&tc))
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string())),
            #[cfg(feature = "bedrock")]
            ProviderFormat::Converse => serde_json::from_value::<BedrockToolChoice>(value.clone())
                .map(|tc| from_converse(&tc))
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string())),
            _ => Ok(Self::default()),
        }
    }
}

// =============================================================================
// to_provider Method for TO Conversions
// =============================================================================

impl ToolChoiceConfig {
    /// Convert this config to a provider-specific value.
    ///
    /// # Arguments
    /// * `provider` - Target provider format
    /// * `parallel_tool_calls` - Whether parallel tool calls are enabled (for Anthropic's disable_parallel_tool_use)
    ///
    /// # Returns
    /// `Ok(Some(value))` if conversion succeeded
    /// `Ok(None)` if no value should be set (e.g., mode is None)
    /// `Err(_)` if conversion failed
    pub fn to_provider(
        &self,
        provider: ProviderFormat,
        parallel_tool_calls: Option<bool>,
    ) -> Result<Option<Value>, TransformError> {
        match provider {
            ProviderFormat::ChatCompletions => Ok(to_openai_chat(self)),
            ProviderFormat::Responses => Ok(to_openai_responses(self)),
            ProviderFormat::Anthropic => Ok(to_anthropic(self, parallel_tool_calls)),
            #[cfg(feature = "bedrock")]
            ProviderFormat::Converse => to_converse(self),
            _ => Ok(None),
        }
    }
}

// =============================================================================
// Private Helper Functions - FROM Provider Formats
// =============================================================================

/// Parse OpenAI Chat `tool_choice` into ToolChoiceConfig.
///
/// Handles:
/// - String: `"auto"`, `"none"`, `"required"`
/// - Object: `{ type: "function", function: { name: "..." } }`
fn from_openai_chat(value: &Value) -> Result<ToolChoiceConfig, TransformError> {
    match value {
        Value::String(s) => {
            let mode = s
                .parse()
                .map_err(|e| TransformError::ToUniversalFailed(format!("{}", e)))?;
            Ok(ToolChoiceConfig {
                mode: Some(mode),
                tool_name: None,
            })
        }
        Value::Object(obj) => {
            // OpenAI Chat uses { type: "function", function: { name: "..." } }
            let type_str = obj.get("type").and_then(Value::as_str);
            match type_str {
                Some("function") | None => {}
                Some(other) => {
                    return Err(TransformError::ToUniversalFailed(format!(
                        "unrecognized tool_choice type: '{}'",
                        other
                    )));
                }
            }

            let tool_name = obj
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .map(String::from);

            Ok(ToolChoiceConfig {
                mode: Some(ToolChoiceMode::Tool),
                tool_name,
            })
        }
        _ => Ok(ToolChoiceConfig::default()),
    }
}

/// Parse OpenAI Responses API `tool_choice` into ToolChoiceConfig.
///
/// Handles:
/// - String: `"auto"`, `"none"`, `"required"`
/// - Object: `{ type: "function", name: "..." }` (flatter than Chat)
fn from_openai_responses(value: &Value) -> Result<ToolChoiceConfig, TransformError> {
    match value {
        Value::String(s) => {
            let mode = s
                .parse()
                .map_err(|e| TransformError::ToUniversalFailed(format!("{}", e)))?;
            Ok(ToolChoiceConfig {
                mode: Some(mode),
                tool_name: None,
            })
        }
        Value::Object(obj) => {
            let tool_name = obj.get("name").and_then(Value::as_str).map(String::from);

            // OpenAI Responses uses { type: "function", name: "..." }
            let type_str = obj.get("type").and_then(Value::as_str);
            let mode = match type_str {
                Some("function") | None => Some(ToolChoiceMode::Tool),
                Some(other) => {
                    return Err(TransformError::ToUniversalFailed(format!(
                        "unrecognized tool_choice type: '{}'",
                        other
                    )));
                }
            };

            Ok(ToolChoiceConfig { mode, tool_name })
        }
        _ => Ok(ToolChoiceConfig::default()),
    }
}

// =============================================================================
// Private Helper Functions - TO Provider Formats
// =============================================================================

/// Convert ToolChoiceConfig to OpenAI Chat `tool_choice` value.
///
/// Output format:
/// - `"auto"`, `"none"`, `"required"` for simple modes
/// - `{ type: "function", function: { name: "..." } }` for specific tool
fn to_openai_chat(config: &ToolChoiceConfig) -> Option<Value> {
    let mode = config.mode?;

    match mode {
        ToolChoiceMode::Auto => Some(Value::String("auto".into())),
        ToolChoiceMode::None => Some(Value::String("none".into())),
        ToolChoiceMode::Required => Some(Value::String("required".into())),
        ToolChoiceMode::Tool => {
            let name = config.tool_name.as_ref()?;
            Some(json!({
                "type": "function",
                "function": {
                    "name": name
                }
            }))
        }
    }
}

/// Convert ToolChoiceConfig to OpenAI Responses API `tool_choice` value.
///
/// Output format:
/// - `"auto"`, `"none"`, `"required"` for simple modes
/// - `{ type: "function", name: "..." }` for specific tool (flatter than Chat)
fn to_openai_responses(config: &ToolChoiceConfig) -> Option<Value> {
    let mode = config.mode?;

    match mode {
        ToolChoiceMode::Auto => Some(Value::String("auto".into())),
        ToolChoiceMode::None => Some(Value::String("none".into())),
        ToolChoiceMode::Required => Some(Value::String("required".into())),
        ToolChoiceMode::Tool => {
            let name = config.tool_name.as_ref()?;
            Some(json!({
                "type": "function",
                "name": name
            }))
        }
    }
}

/// Convert ToolChoiceConfig plus canonical parallel setting to Anthropic `tool_choice`.
///
/// Anthropic expresses disabled parallel tool use inside `tool_choice`, so the
/// universal `parallel_tool_calls` flag needs to synthesize an `auto` mode when
/// no explicit tool choice was otherwise requested.
fn to_anthropic(config: &ToolChoiceConfig, parallel_tool_calls: Option<bool>) -> Option<Value> {
    let disable_parallel_tool_use = matches!(parallel_tool_calls, Some(false));
    let mode = match config.mode {
        Some(mode) => mode,
        None if disable_parallel_tool_use => ToolChoiceMode::Auto,
        None => return None,
    };

    let tool_choice = ToolChoice {
        tool_choice_type: match mode {
            ToolChoiceMode::Auto => crate::providers::anthropic::generated::ToolChoiceType::Auto,
            ToolChoiceMode::None => {
                crate::providers::anthropic::generated::ToolChoiceType::TypeNone
            }
            ToolChoiceMode::Required => crate::providers::anthropic::generated::ToolChoiceType::Any,
            ToolChoiceMode::Tool => crate::providers::anthropic::generated::ToolChoiceType::Tool,
        },
        name: if mode == ToolChoiceMode::Tool {
            Some(config.tool_name.clone()?)
        } else {
            None
        },
        disable_parallel_tool_use: disable_parallel_tool_use.then_some(true),
    };

    serde_json::to_value(&tool_choice).ok()
}

/// Parse a Bedrock Converse `toolConfig.toolChoice` union into ToolChoiceConfig.
#[cfg(feature = "bedrock")]
fn from_converse(value: &BedrockToolChoice) -> ToolChoiceConfig {
    match value {
        BedrockToolChoice::Auto {} => ToolChoiceConfig {
            mode: Some(ToolChoiceMode::Auto),
            tool_name: None,
        },
        BedrockToolChoice::Any {} => ToolChoiceConfig {
            mode: Some(ToolChoiceMode::Required),
            tool_name: None,
        },
        BedrockToolChoice::Tool { name } => ToolChoiceConfig {
            mode: Some(ToolChoiceMode::Tool),
            tool_name: Some(name.clone()),
        },
    }
}

/// Convert ToolChoiceConfig to a Bedrock Converse `toolConfig.toolChoice` value.
///
/// Output format:
/// - `{ "auto": {} }`, `{ "any": {} }`, `{ "tool": { "name": "..." } }`
///
/// Converse has no "none" member. `None` mode returns `Ok(None)`, which leaves
/// `toolChoice` unset; callers that need to forbid tool use must omit tools.
#[cfg(feature = "bedrock")]
fn to_converse(config: &ToolChoiceConfig) -> Result<Option<Value>, TransformError> {
    let Some(mode) = config.mode else {
        return Ok(None);
    };

    let choice = match mode {
        ToolChoiceMode::None => return Ok(None),
        ToolChoiceMode::Auto => BedrockToolChoice::Auto {},
        ToolChoiceMode::Required => BedrockToolChoice::Any {},
        ToolChoiceMode::Tool => {
            let name = config.tool_name.clone().ok_or_else(|| {
                TransformError::FromUniversalFailed(
                    "Bedrock Converse: tool_choice of type tool requires a tool name".to_string(),
                )
            })?;
            BedrockToolChoice::Tool { name }
        }
    };

    serde_json::to_value(&choice)
        .map(Some)
        .map_err(|e| TransformError::SerializationFailed(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::TryInto;

    #[test]
    fn test_from_openai_chat_string() {
        let value = json!("auto");
        let config: ToolChoiceConfig = (ProviderFormat::ChatCompletions, &value)
            .try_into()
            .unwrap();
        assert_eq!(config.mode, Some(ToolChoiceMode::Auto));
        assert_eq!(config.tool_name, None);
    }

    #[test]
    fn test_from_openai_chat_function() {
        let value = json!({
            "type": "function",
            "function": { "name": "get_weather" }
        });
        let config: ToolChoiceConfig = (ProviderFormat::ChatCompletions, &value)
            .try_into()
            .unwrap();
        assert_eq!(config.mode, Some(ToolChoiceMode::Tool));
        assert_eq!(config.tool_name, Some("get_weather".into()));
    }

    #[test]
    fn test_from_anthropic_tool() {
        let value = json!({
            "type": "tool",
            "name": "get_weather"
        });
        let config: ToolChoiceConfig = (ProviderFormat::Anthropic, &value).try_into().unwrap();
        assert_eq!(config.mode, Some(ToolChoiceMode::Tool));
        assert_eq!(config.tool_name, Some("get_weather".into()));
    }

    #[test]
    fn test_from_anthropic_with_disable_parallel() {
        let value = json!({
            "type": "auto",
            "disable_parallel_tool_use": true
        });
        let config: ToolChoiceConfig = (ProviderFormat::Anthropic, &value).try_into().unwrap();
        assert_eq!(config.mode, Some(ToolChoiceMode::Auto));
    }

    #[test]
    fn test_to_openai_chat_auto() {
        let config = ToolChoiceConfig {
            mode: Some(ToolChoiceMode::Auto),
            ..Default::default()
        };
        let value = config
            .to_provider(ProviderFormat::ChatCompletions, None)
            .unwrap()
            .unwrap();
        assert_eq!(value, json!("auto"));
    }

    #[test]
    fn test_to_openai_chat_function() {
        let config = ToolChoiceConfig {
            mode: Some(ToolChoiceMode::Tool),
            tool_name: Some("get_weather".into()),
        };
        let value = config
            .to_provider(ProviderFormat::ChatCompletions, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            value,
            json!({
                "type": "function",
                "function": { "name": "get_weather" }
            })
        );
    }

    #[test]
    fn test_to_anthropic_any() {
        let config = ToolChoiceConfig {
            mode: Some(ToolChoiceMode::Required),
            ..Default::default()
        };
        let value = config
            .to_provider(ProviderFormat::Anthropic, None)
            .unwrap()
            .unwrap();
        assert_eq!(value.get("type").unwrap(), "any");
    }

    #[test]
    fn test_to_anthropic_with_parallel_disabled() {
        let config = ToolChoiceConfig {
            mode: Some(ToolChoiceMode::Auto),
            ..Default::default()
        };
        // parallel_tool_calls: false → disable_parallel_tool_use: true
        let value = config
            .to_provider(ProviderFormat::Anthropic, Some(false))
            .unwrap()
            .unwrap();
        assert_eq!(value.get("type").unwrap(), "auto");
        assert_eq!(value.get("disable_parallel_tool_use").unwrap(), true);
    }

    #[test]
    fn test_to_anthropic_synthesizes_auto_when_parallel_disabled_without_tool_choice() {
        let value = ToolChoiceConfig::default()
            .to_provider(ProviderFormat::Anthropic, Some(false))
            .unwrap()
            .unwrap();
        let tool_choice: ToolChoice = serde_json::from_value(value).unwrap();
        assert_eq!(
            tool_choice.tool_choice_type,
            crate::providers::anthropic::generated::ToolChoiceType::Auto
        );
        assert_eq!(tool_choice.disable_parallel_tool_use, Some(true));
    }

    #[test]
    fn test_roundtrip_openai_chat() {
        let original = json!({
            "type": "function",
            "function": { "name": "get_weather" }
        });
        let config: ToolChoiceConfig = (ProviderFormat::ChatCompletions, &original)
            .try_into()
            .unwrap();
        let back = config
            .to_provider(ProviderFormat::ChatCompletions, None)
            .unwrap()
            .unwrap();
        assert_eq!(original, back);
    }

    #[test]
    fn test_cross_provider_openai_to_anthropic() {
        // OpenAI required → Anthropic any
        let openai_value = json!("required");
        let config: ToolChoiceConfig = (ProviderFormat::ChatCompletions, &openai_value)
            .try_into()
            .unwrap();
        let anthropic_value = config
            .to_provider(ProviderFormat::Anthropic, None)
            .unwrap()
            .unwrap();
        assert_eq!(anthropic_value.get("type").unwrap(), "any");
    }

    #[test]
    fn test_invalid_string_mode_errors() {
        // Unrecognized string mode should error
        let value = json!("invalid_mode");
        let result: Result<ToolChoiceConfig, _> =
            (ProviderFormat::ChatCompletions, &value).try_into();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("invalid_mode"));
    }

    #[test]
    fn test_invalid_object_type_errors() {
        // Unrecognized type in object should error
        let value = json!({
            "type": "unknown_type",
            "name": "some_tool"
        });
        let result: Result<ToolChoiceConfig, _> = (ProviderFormat::Responses, &value).try_into();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("unknown_type"));
    }
}
