/*!
Anthropic format detection.
*/

use crate::providers::anthropic::generated::CreateMessageParams;
use crate::providers::anthropic::params::first_openai_only_field;
use crate::serde_json::Value;
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::fmt;
use thiserror::Error;

macro_rules! ignore_non_matching_scalars {
    () => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }

        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }

        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }

        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }

        fn visit_bytes<E>(self, _: &[u8]) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }
    };
}

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

enum ToolChoiceKey {
    Type,
    Ignore,
}

impl<'de> Deserialize<'de> for ToolChoiceKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct KeyVisitor;

        impl Visitor<'_> for KeyVisitor {
            type Value = ToolChoiceKey;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a tool_choice field name")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(if value == "type" {
                    ToolChoiceKey::Type
                } else {
                    ToolChoiceKey::Ignore
                })
            }

            fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E> {
                Ok(if value == b"type" {
                    ToolChoiceKey::Type
                } else {
                    ToolChoiceKey::Ignore
                })
            }
        }

        deserializer.deserialize_identifier(KeyVisitor)
    }
}

#[derive(Default)]
struct OpenAIToolChoiceTypeMarker(bool);

impl<'de> Deserialize<'de> for OpenAIToolChoiceTypeMarker {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MarkerVisitor;

        impl<'de> Visitor<'de> for MarkerVisitor {
            type Value = OpenAIToolChoiceTypeMarker;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a tool_choice.type value")
            }

            ignore_non_matching_scalars!();

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(OpenAIToolChoiceTypeMarker(matches!(
                    value,
                    "function" | "custom" | "allowed_tools"
                )))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                drain_seq(seq)?;
                Ok(Self::Value::default())
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                drain_map(map)?;
                Ok(Self::Value::default())
            }
        }

        deserializer.deserialize_any(MarkerVisitor)
    }
}

#[derive(Default)]
struct OpenAIToolChoiceMarker(bool);

impl<'de> Deserialize<'de> for OpenAIToolChoiceMarker {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MarkerVisitor;

        impl<'de> Visitor<'de> for MarkerVisitor {
            type Value = OpenAIToolChoiceMarker;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a tool_choice value")
            }

            ignore_non_matching_scalars!();

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(OpenAIToolChoiceMarker(matches!(
                    value,
                    "auto" | "none" | "required"
                )))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                drain_seq(seq)?;
                Ok(Self::Value::default())
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut is_openai = false;
                while let Some(key) = map.next_key::<ToolChoiceKey>()? {
                    if !is_openai && matches!(key, ToolChoiceKey::Type) {
                        is_openai = map.next_value::<OpenAIToolChoiceTypeMarker>()?.0;
                    } else {
                        let _: IgnoredAny = map.next_value()?;
                    }
                }
                Ok(OpenAIToolChoiceMarker(is_openai))
            }
        }

        deserializer.deserialize_any(MarkerVisitor)
    }
}

#[derive(Default)]
struct OpenAIServiceTierMarker(bool);

impl<'de> Deserialize<'de> for OpenAIServiceTierMarker {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MarkerVisitor;

        impl<'de> Visitor<'de> for MarkerVisitor {
            type Value = OpenAIServiceTierMarker;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a service_tier value")
            }

            ignore_non_matching_scalars!();

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(OpenAIServiceTierMarker(matches!(
                    value,
                    "default" | "flex" | "priority" | "scale" | "fast"
                )))
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                drain_seq(seq)?;
                Ok(Self::Value::default())
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                drain_map(map)?;
                Ok(Self::Value::default())
            }
        }

        deserializer.deserialize_any(MarkerVisitor)
    }
}

enum ToolItemKey {
    OpenAI,
    Ignore,
}

impl<'de> Deserialize<'de> for ToolItemKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct KeyVisitor;

        impl Visitor<'_> for KeyVisitor {
            type Value = ToolItemKey;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a tool field name")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(match value {
                    "function" | "custom" => ToolItemKey::OpenAI,
                    _ => ToolItemKey::Ignore,
                })
            }

            fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E> {
                Ok(match value {
                    b"function" | b"custom" => ToolItemKey::OpenAI,
                    _ => ToolItemKey::Ignore,
                })
            }
        }

        deserializer.deserialize_identifier(KeyVisitor)
    }
}

#[derive(Default)]
struct OpenAIToolItemMarker(bool);

impl<'de> Deserialize<'de> for OpenAIToolItemMarker {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MarkerVisitor;

        impl<'de> Visitor<'de> for MarkerVisitor {
            type Value = OpenAIToolItemMarker;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a tool item value")
            }

            ignore_non_matching_scalars!();

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Self::Value::default())
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                drain_seq(seq)?;
                Ok(Self::Value::default())
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut is_openai = false;
                while let Some(key) = map.next_key::<ToolItemKey>()? {
                    if !is_openai && matches!(key, ToolItemKey::OpenAI) {
                        is_openai = map.next_value::<Option<IgnoredAny>>()?.is_some();
                    } else {
                        let _: IgnoredAny = map.next_value()?;
                    }
                }
                Ok(OpenAIToolItemMarker(is_openai))
            }
        }

        deserializer.deserialize_any(MarkerVisitor)
    }
}

#[derive(Default)]
struct OpenAIToolsMarker(bool);

impl<'de> Deserialize<'de> for OpenAIToolsMarker {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MarkerVisitor;

        impl<'de> Visitor<'de> for MarkerVisitor {
            type Value = OpenAIToolsMarker;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a tools value")
            }

            ignore_non_matching_scalars!();

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Self::Value::default())
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut has_openai = false;
                while let Some(item) = seq.next_element::<OpenAIToolItemMarker>()? {
                    if item.0 {
                        has_openai = true;
                        drain_seq(seq)?;
                        break;
                    }
                }
                Ok(OpenAIToolsMarker(has_openai))
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                drain_map(map)?;
                Ok(Self::Value::default())
            }
        }

        deserializer.deserialize_any(MarkerVisitor)
    }
}

#[derive(Default, Deserialize)]
struct OpenAIRequestMarkers {
    #[serde(default)]
    tool_choice: OpenAIToolChoiceMarker,
    #[serde(default)]
    service_tier: OpenAIServiceTierMarker,
    #[serde(default)]
    tools: OpenAIToolsMarker,
}

impl OpenAIRequestMarkers {
    fn matches(payload: &Value) -> bool {
        Self::deserialize(payload)
            .is_ok_and(|markers| markers.tool_choice.0 || markers.service_tier.0 || markers.tools.0)
    }
}

pub(crate) fn is_anthropic_request(payload: &Value) -> bool {
    let Value::Object(fields) = payload else {
        return false;
    };
    let Value::Array(messages) = &payload["messages"] else {
        return false;
    };
    if !matches!(payload["model"], Value::String(_))
        || !matches!(payload["max_tokens"], Value::Number(_))
        || first_openai_only_field(payload).is_some()
        || OpenAIRequestMarkers::matches(payload)
    {
        return false;
    }
    if [
        "cache_control",
        "system",
        "thinking",
        "output_config",
        "top_k",
        "stop_sequences",
    ]
    .iter()
    .any(|field| fields.contains_key(*field))
        || matches!(payload["tools"][0]["name"], Value::String(_))
    {
        return true;
    }
    if messages
        .first()
        .is_some_and(|message| message["role"] == "system" && message["output_config"].is_null())
    {
        return false;
    }
    !messages.iter().any(|message| {
        (message["role"] == "assistant" && message["content"].is_null())
            || ["developer", "tool", "function"]
                .iter()
                .any(|role| message["role"] == *role)
            || ["tool_calls", "tool_call_id", "function_call", "refusal"]
                .iter()
                .any(|field| !message[*field].is_null())
            || matches!(&message["content"], Value::Array(parts) if parts.iter().any(|part| {
                ["image_url", "input_audio", "file", "refusal"]
                    .iter()
                    .any(|kind| part["type"] == *kind)
            }))
    })
}

pub fn try_parse_anthropic(payload: &Value) -> Result<CreateMessageParams, DetectionError> {
    if let Some(field) = first_openai_only_field(payload) {
        return Err(DetectionError::OpenAIFieldPresent(field.to_string()));
    }
    if !is_anthropic_request(payload) {
        return Err(DetectionError::DeserializationFailed(
            "Not an Anthropic Messages request".to_string(),
        ));
    }
    CreateMessageParams::deserialize(payload)
        .map_err(|e| DetectionError::DeserializationFailed(e.to_string()))
}

#[derive(Debug, Error)]
pub enum DetectionError {
    #[error("Deserialization failed: {0}")]
    DeserializationFailed(String),
    #[error("OpenAI-specific field present: {0}")]
    OpenAIFieldPresent(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serde_json::json;

    #[test]
    fn test_try_parse_anthropic_valid() {
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "messages": [
                {
                    "role": "user",
                    "content": "Hello"
                }
            ],
            "max_tokens": 1024
        });

        assert!(try_parse_anthropic(&payload).is_ok());
    }

    #[test]
    fn test_try_parse_anthropic_with_tool_use() {
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "messages": [
                {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "toolu_123",
                            "name": "get_weather",
                            "input": {"location": "SF"}
                        }
                    ]
                }
            ],
            "max_tokens": 1024
        });

        assert!(try_parse_anthropic(&payload).is_ok());
    }

    #[test]
    fn test_try_parse_anthropic_with_tool_result() {
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_123",
                            "content": "72°F"
                        }
                    ]
                }
            ],
            "max_tokens": 1024
        });

        assert!(try_parse_anthropic(&payload).is_ok());
    }

    #[test]
    fn test_try_parse_anthropic_with_image() {
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
                                "media_type": "image/png"
                            }
                        }
                    ]
                }
            ],
            "max_tokens": 1024
        });

        assert!(try_parse_anthropic(&payload).is_ok());
    }

    #[test]
    fn test_try_parse_anthropic_missing_max_tokens() {
        // max_tokens is required in CreateMessageParams
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "messages": [
                {
                    "role": "user",
                    "content": "Hello"
                }
            ]
        });

        // Deserialization fails because max_tokens is required
        assert!(try_parse_anthropic(&payload).is_err());
    }

    #[test]
    fn test_try_parse_anthropic_success() {
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hello"}
            ]
        });

        assert!(try_parse_anthropic(&payload).is_ok());
    }

    #[test]
    fn test_try_parse_anthropic_with_system_field() {
        // Valid Anthropic payload with system as top-level field
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "system": "You are helpful",
            "messages": [
                {"role": "user", "content": "Hello"}
            ]
        });

        assert!(try_parse_anthropic(&payload).is_ok());

        // Invalid - missing max_tokens
        let invalid_payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "messages": [
                {"role": "user", "content": "Hello"}
            ]
        });

        assert!(try_parse_anthropic(&invalid_payload).is_err());
    }

    #[test]
    fn test_try_parse_anthropic_rejects_openai_fields() {
        // Request with stream_options (OpenAI-specific) should be rejected
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hello"}
            ],
            "stream_options": {"include_usage": true}
        });

        let result = try_parse_anthropic(&payload);
        assert!(result.is_err());
        assert!(matches!(result, Err(DetectionError::OpenAIFieldPresent(_))));

        // Request with other OpenAI-only fields
        let payload_with_n = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}],
            "n": 2
        });
        assert!(try_parse_anthropic(&payload_with_n).is_err());

        let payload_with_logprobs = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}],
            "logprobs": true
        });
        assert!(try_parse_anthropic(&payload_with_logprobs).is_err());

        let payload_with_suffix_messages = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Shared prefix"}],
            "suffix_messages": [
                [{ "role": "user", "content": "Does this mention billing?" }]
            ]
        });
        assert!(try_parse_anthropic(&payload_with_suffix_messages).is_err());

        let payload_with_functions = json!({
            "model": "gpt-4o",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}],
            "functions": [
                {
                    "name": "get_weather",
                    "parameters": {"type": "object"}
                }
            ],
            "function_call": "auto"
        });
        assert!(matches!(
            try_parse_anthropic(&payload_with_functions),
            Err(DetectionError::OpenAIFieldPresent(_))
        ));

        let payload_with_null_response_format = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}],
            "response_format": null
        });
        assert!(matches!(
            try_parse_anthropic(&payload_with_null_response_format),
            Err(DetectionError::OpenAIFieldPresent(_))
        ));
    }

    #[test]
    fn test_try_parse_anthropic_with_service_tier() {
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "service_tier": "auto",
            "messages": [
                {"role": "user", "content": "Hello"}
            ]
        });

        assert!(try_parse_anthropic(&payload).is_ok());
    }

    #[test]
    fn test_try_parse_anthropic_with_tool_search_tool() {
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hello"}
            ],
            "tools": [
                {
                    "name": "tool_search_tool_regex",
                    "type": "tool_search_tool_regex_20251119"
                }
            ]
        });

        assert!(try_parse_anthropic(&payload).is_ok());
    }

    #[test]
    fn test_is_anthropic_request_rejects_openai_wire_shapes() {
        for tool_choice in [
            json!("auto"),
            json!("none"),
            json!("required"),
            json!({"type": "function", "function": {"name": "get_weather"}}),
            json!({"type": "custom", "custom": {"name": "code_exec"}}),
            json!({"type": "allowed_tools", "allowed_tools": {"mode": "auto", "tools": []}}),
        ] {
            let payload = json!({
                "model": "gpt-4o",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": "Hello"}],
                "tool_choice": tool_choice
            });
            assert!(
                !is_anthropic_request(&payload),
                "OpenAI tool_choice should not be detected as Anthropic: {tool_choice}"
            );
        }

        for tier in ["default", "flex", "priority", "scale", "fast"] {
            let payload = json!({
                "model": "gpt-4o",
                "max_tokens": 1024,
                "service_tier": tier,
                "messages": [{"role": "user", "content": "Hello"}]
            });
            assert!(
                !is_anthropic_request(&payload),
                "OpenAI service_tier '{tier}' should not be detected as Anthropic"
            );
        }

        for field in [
            "reasoning_budget",
            "web_search_options",
            "safety_identifier",
            "user",
            "prediction",
            "audio",
            "modalities",
            "prompt_cache_key",
            "prompt_cache_retention",
            "prompt_cache_options",
            "verbosity",
            "moderation",
        ] {
            let payload = json!({
                "model": "claude-sonnet-4-5-20250929",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": "Hello"}],
                field: {}
            });
            assert!(
                matches!(
                    try_parse_anthropic(&payload),
                    Err(DetectionError::OpenAIFieldPresent(found)) if found == field
                ),
                "OpenAI-only field '{field}' should be rejected by Anthropic detection"
            );
        }

        let second_tool_openai = json!({
            "model": "gpt-4o",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}],
            "tools": [
                {"type": "custom", "custom": {"name": "exec"}},
                {"type": "function", "function": {"name": "get_weather"}}
            ]
        });
        assert!(!is_anthropic_request(&second_tool_openai));

        for trailing in [json!("not_an_object"), json!(123), json!(null), json!([])] {
            let trailing_non_object_tool = json!({
                "model": "gpt-4o",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": "Hello"}],
                "tools": [
                    {"type": "function", "function": {"name": "get_weather"}},
                    trailing
                ]
            });
            assert!(
                !is_anthropic_request(&trailing_non_object_tool),
                "OpenAI tool followed by trailing non-object {trailing} must not flip detection to Anthropic"
            );

            let leading_non_object_tool = json!({
                "model": "gpt-4o",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": "Hello"}],
                "tools": [
                    trailing,
                    {"type": "function", "function": {"name": "get_weather"}}
                ]
            });
            assert!(
                !is_anthropic_request(&leading_non_object_tool),
                "leading non-object {trailing} before OpenAI tool must not mask OpenAI detection"
            );
        }

        let assistant_null_content = json!({
            "model": "gpt-4o",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": null}
            ]
        });
        assert!(!is_anthropic_request(&assistant_null_content));
    }

    #[test]
    fn test_is_anthropic_request_preserves_native_anthropic_tool_choice_and_passthrough() {
        for tool_choice in [
            json!({"type": "auto"}),
            json!({"type": "any"}),
            json!({"type": "none"}),
            json!({"type": "tool", "name": "get_weather"}),
            json!({"type": 123}),
            json!({"type": [1, 2]}),
            json!(null),
            json!(123),
            json!(true),
            json!([]),
        ] {
            let payload = json!({
                "model": "claude-sonnet-4-5-20250929",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": "Hello"}],
                "tool_choice": tool_choice
            });
            assert!(
                is_anthropic_request(&payload),
                "Anthropic tool_choice should remain detected as Anthropic: {tool_choice}"
            );
        }

        for tier in [
            json!("auto"),
            json!("standard_only"),
            json!("unknown_future_tier"),
            json!(null),
            json!(123),
            json!({}),
        ] {
            let payload = json!({
                "model": "claude-sonnet-4-5-20250929",
                "max_tokens": 1024,
                "service_tier": tier,
                "messages": [{"role": "user", "content": "Hello"}]
            });
            assert!(
                is_anthropic_request(&payload),
                "Anthropic or unknown service_tier '{tier}' should remain Anthropic passthrough"
            );
        }

        let non_assistant_null_content = json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": null}
            ]
        });
        assert!(
            is_anthropic_request(&non_assistant_null_content),
            "non-assistant Anthropic message with null content should stay routed to Anthropic"
        );

        let anthropic_tool_with_null_function_and_trailing_non_object = json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}],
            "tools": [
                {"name": "get_weather", "input_schema": {"type": "object"}, "function": null},
                "trailing_non_object"
            ]
        });
        assert!(is_anthropic_request(
            &anthropic_tool_with_null_function_and_trailing_non_object
        ));
    }
}
