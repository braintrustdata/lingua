/*!
Anthropic provider adapter for Messages API.

Anthropic's Messages API has some unique requirements:
- `max_tokens` is required (we use a default of 4096)
- System messages use a separate `system` parameter, not in `messages` array
*/

use std::convert::TryFrom;

use crate::capabilities::ProviderFormat;
use crate::error::ConvertError;
use crate::processing::adapters::{
    ProviderAdapter, insert_opt_bool, insert_opt_f64, insert_opt_i64,
};
use crate::processing::transform::TransformError;
use crate::providers::anthropic::capabilities;
use crate::providers::anthropic::convert::{
    anthropic_cache_control_from_universal, anthropic_input_messages_to_universal_messages,
    system_to_user_content, universal_messages_to_anthropic_input_messages,
};
use crate::providers::anthropic::detect::is_anthropic_request;
use crate::providers::anthropic::generated::{
    ContentBlock, CreateMessageParams, EffortLevel, Message as AnthropicMessage, OutputConfig,
    ServiceTierEnum, ServiceTierServiceTier, Speed, Thinking, ThinkingType, Tool, ToolChoice,
    ToolChoiceType, Usage,
};
use crate::providers::anthropic::params::{AnthropicExtrasView, AnthropicMessagesView};
use crate::providers::anthropic::tool_discovery;
use crate::serde_json::{self, Map, Value};
use crate::universal::convert::TryFromLLM;
use crate::universal::message::{CacheControl, Message, UserContent, UserContentPart};
use crate::universal::reasoning::budget_to_effort;
use crate::universal::request::{
    ReasoningCanonical, ReasoningConfig, ReasoningEffort, ResponseFormatConfig, ToolChoiceConfig,
    UniversalMetadataUserView,
};
use crate::universal::tools::{UniversalTool, UniversalToolType};
use crate::universal::{
    FinishReason, PLACEHOLDER_ID, PLACEHOLDER_MODEL, ServedInfo, ServedServiceTier, ServedSpeed,
    TokenBudget, UniversalParams, UniversalReasoningDelta, UniversalReasoningSignature,
    UniversalRequest, UniversalResponse, UniversalStreamChoice, UniversalStreamChunk,
    UniversalStreamDelta, UniversalToolCallDelta, UniversalToolFunctionDelta, UniversalUsage,
};
use serde::Deserialize;

/// Default max_tokens for Anthropic requests (matches legacy proxy behavior).
pub const DEFAULT_MAX_TOKENS: i64 = 4096;
const JSON_OBJECT_SHIM_TOOL_NAME: &str = "json";
const JSON_OBJECT_SHIM_TOOL_DESCRIPTION: &str = "Output the result in JSON format";

fn anthropic_tool_value(tool: &UniversalTool) -> Result<Value, TransformError> {
    if tool_discovery::is_anthropic_tool_search_builtin(tool) {
        let builtin_type = match &tool.tool_type {
            UniversalToolType::Builtin { builtin_type, .. } => builtin_type,
            _ => unreachable!("checked by tool_discovery::is_anthropic_tool_search_builtin"),
        };
        return Ok(serde_json::json!({
            "name": tool.name.clone(),
            "type": builtin_type.clone()
        }));
    }

    let anthropic_tool = Tool::try_from(tool)?;
    serde_json::to_value(&anthropic_tool)
        .map_err(|e| TransformError::SerializationFailed(e.to_string()))
}

fn parse_anthropic_extras(
    extras: Option<&Map<String, Value>>,
) -> Result<AnthropicExtrasView, TransformError> {
    extras
        .map(|m| serde_json::from_value(Value::Object(m.clone())))
        .transpose()
        .map_err(|e| {
            TransformError::FromUniversalFailed(format!("invalid Anthropic extras shape: {}", e))
        })
        .map(|v: Option<AnthropicExtrasView>| v.unwrap_or_default())
}

fn service_tier_to_string(service_tier: ServiceTierEnum) -> String {
    match service_tier {
        ServiceTierEnum::Auto => "auto".to_string(),
        ServiceTierEnum::StandardOnly => "standard_only".to_string(),
    }
}

fn served_service_tier_from_anthropic(service_tier: ServiceTierServiceTier) -> ServedServiceTier {
    match service_tier {
        ServiceTierServiceTier::Batch => ServedServiceTier::Batch,
        ServiceTierServiceTier::Priority => ServedServiceTier::Priority,
        ServiceTierServiceTier::Standard => ServedServiceTier::Standard,
    }
}

fn served_speed_from_anthropic(speed: Speed) -> ServedSpeed {
    match speed {
        Speed::Fast => ServedSpeed::Fast,
        Speed::Standard => ServedSpeed::Standard,
    }
}

fn anthropic_speed(speed: ServedSpeed) -> Speed {
    match speed {
        ServedSpeed::Fast => Speed::Fast,
        ServedSpeed::Standard => Speed::Standard,
    }
}

/// How Anthropic reports serving a response, from its `usage`.
fn served_info_from_usage(usage: Option<Usage>) -> ServedInfo {
    let Some(usage) = usage else {
        return ServedInfo::default();
    };
    ServedInfo {
        service_tier: usage.service_tier.map(served_service_tier_from_anthropic),
        speed: usage.speed.map(served_speed_from_anthropic),
        inference_geo: usage.inference_geo,
    }
}

fn anthropic_system_text_block(
    text: String,
    cache_control: Option<CacheControl>,
) -> Result<Value, TransformError> {
    let mut block = Map::new();
    block.insert("type".into(), Value::String("text".into()));
    block.insert("text".into(), Value::String(text));
    if let Some(cache_control) = anthropic_cache_control_from_universal(cache_control) {
        block.insert(
            "cache_control".into(),
            serde_json::to_value(cache_control)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
        );
    }
    Ok(Value::Object(block))
}

fn extract_leading_system_messages(messages: &mut Vec<Message>) -> Vec<UserContent> {
    let mut system_contents = Vec::new();

    while matches!(
        messages.first(),
        Some(Message::System { .. } | Message::Developer { .. })
    ) {
        let message = messages.remove(0);
        if let Message::System { content } | Message::Developer { content } = message {
            system_contents.push(content);
        }
    }

    system_contents
}

fn validate_system_messages_have_no_audio(messages: &[Message]) -> Result<(), TransformError> {
    if messages.iter().any(|message| {
        matches!(
            message,
            Message::System { content } | Message::Developer { content } if content.has_audio()
        )
    }) {
        return Err(TransformError::FromUniversalFailed(
            ConvertError::UnsupportedMapping {
                from: "Lingua audio content".to_string(),
                to: "Anthropic system prompt",
            }
            .to_string(),
        ));
    }

    Ok(())
}

fn validate_no_non_leading_system_messages(messages: &[Message]) -> Result<(), TransformError> {
    if messages
        .iter()
        .any(|message| matches!(message, Message::System { .. } | Message::Developer { .. }))
    {
        return Err(TransformError::ValidationFailed {
            target: ProviderFormat::Anthropic,
            reason: "Anthropic generated types include system-role input messages, but the live Messages API currently rejects role 'system' for available models; non-leading system/developer messages cannot be exported to Anthropic without changing semantics".to_string(),
        });
    }

    Ok(())
}

fn is_forced_tool_choice(value: &Value) -> bool {
    let parsed: Result<ToolChoice, _> = serde_json::from_value(value.clone());
    parsed
        .ok()
        .is_some_and(|tool_choice| match tool_choice.tool_choice_type {
            ToolChoiceType::Any => true,
            ToolChoiceType::Tool => tool_choice
                .name
                .as_ref()
                .is_some_and(|name| !name.is_empty()),
            ToolChoiceType::Auto | ToolChoiceType::TypeNone => false,
        })
}

fn is_enabled_thinking(value: &Value) -> bool {
    let parsed: Result<Thinking, _> = serde_json::from_value(value.clone());
    parsed.ok().is_some_and(|thinking| {
        matches!(
            thinking.thinking_type,
            ThinkingType::Enabled | ThinkingType::Adaptive
        )
    })
}

fn reasoning_is_enabled(config: &ReasoningConfig) -> bool {
    config.enabled != Some(false)
        && config.effort != Some(ReasoningEffort::None)
        && (config.enabled == Some(true)
            || config.effort.is_some()
            || config.budget_tokens.is_some())
}

fn reasoning_is_disabled(config: &ReasoningConfig) -> bool {
    config.effort == Some(ReasoningEffort::None) || config.enabled == Some(false)
}

fn reasoning_from_anthropic(
    thinking: Option<&Thinking>,
    output_config: Option<&OutputConfig>,
) -> Option<ReasoningConfig> {
    let effort =
        output_config
            .and_then(|config| config.effort.as_ref())
            .map(|effort| match effort {
                EffortLevel::Low => ReasoningEffort::Low,
                EffortLevel::Medium => ReasoningEffort::Medium,
                EffortLevel::High => ReasoningEffort::High,
                EffortLevel::Xhigh => ReasoningEffort::Xhigh,
                EffortLevel::Max => ReasoningEffort::Max,
            });

    if let Some(thinking) = thinking
        && thinking.thinking_type == ThinkingType::BetweenTools
    {
        return Some(ReasoningConfig {
            effort,
            ..thinking.into()
        });
    }

    if let Some(effort) = effort {
        let enabled = thinking
            .map(ReasoningConfig::from)
            .and_then(|config| config.enabled)
            .unwrap_or(true);
        Some(ReasoningConfig {
            enabled: Some(enabled),
            effort: Some(effort),
            canonical: Some(ReasoningCanonical::Effort),
            ..Default::default()
        })
    } else {
        thinking.map(ReasoningConfig::from)
    }
}

fn reasoning_effort_level(
    config: Option<&ReasoningConfig>,
    max_tokens: Option<i64>,
) -> Option<EffortLevel> {
    let config = config?;
    let effort = config.effort.or_else(|| {
        config
            .budget_tokens
            .map(|budget| budget_to_effort(budget, max_tokens))
    })?;

    match effort {
        ReasoningEffort::None => None,
        ReasoningEffort::Minimal | ReasoningEffort::Low => Some(EffortLevel::Low),
        ReasoningEffort::Medium => Some(EffortLevel::Medium),
        ReasoningEffort::High => Some(EffortLevel::High),
        ReasoningEffort::Xhigh => Some(EffortLevel::Xhigh),
        ReasoningEffort::Max => Some(EffortLevel::Max),
    }
}

fn is_json_object_response_format(config: Option<&ResponseFormatConfig>) -> bool {
    config
        .and_then(|rf| rf.format_type)
        .is_some_and(|t| t == crate::universal::request::ResponseFormatType::JsonObject)
}

fn maybe_unwrap_json_shim_tool_call(messages: &mut [Message]) {
    for message in messages {
        let Message::Assistant { content, .. } = message else {
            continue;
        };
        let should_unwrap = matches!(
            content,
            crate::universal::message::AssistantContent::Array(parts)
                if !parts.is_empty()
                    && parts.iter().all(|part| {
                        matches!(
                            part,
                            crate::universal::message::AssistantContentPart::ToolCall { tool_name, .. }
                                if tool_name == JSON_OBJECT_SHIM_TOOL_NAME
                        )
                    })
        );
        if !should_unwrap {
            continue;
        }
        let crate::universal::message::AssistantContent::Array(parts) = content else {
            continue;
        };
        let json_text = parts
            .iter()
            .find_map(|part| match part {
                crate::universal::message::AssistantContentPart::ToolCall { arguments, .. } => {
                    Some(arguments.to_string())
                }
                _ => None,
            })
            .unwrap_or_else(|| "{}".to_string());
        *content = crate::universal::message::AssistantContent::String(json_text);
    }
}
/// Adapter for Anthropic Messages API.
pub struct AnthropicAdapter;

impl ProviderAdapter for AnthropicAdapter {
    fn format(&self) -> ProviderFormat {
        ProviderFormat::Anthropic
    }

    fn directory_name(&self) -> &'static str {
        "anthropic"
    }

    fn display_name(&self) -> &'static str {
        "Anthropic"
    }

    fn detect_request(&self, payload: &Value) -> bool {
        is_anthropic_request(payload)
    }

    fn detect_passthrough_request(&self, payload: &Value) -> bool {
        is_anthropic_request(payload)
    }

    fn request_requires_json_response(&self, payload: &Value) -> Result<bool, TransformError> {
        let extras = AnthropicExtrasView::deserialize(payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        let typed_params = CreateMessageParams::deserialize(payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        let response_format = typed_params
            .output_config
            .as_ref()
            .and_then(|oc| oc.format.as_ref())
            .or(extras.output_format.as_ref())
            .map(ResponseFormatConfig::from);
        Ok(response_format.is_some_and(|format| format.requires_json_response()))
    }

    fn request_to_universal(&self, payload: Value) -> Result<UniversalRequest, TransformError> {
        let message_directives = AnthropicMessagesView::deserialize(&payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        if message_directives
            .messages
            .iter()
            .any(|message| message.output_config.is_some())
        {
            return Err(TransformError::ToUniversalFailed(
                "Anthropic per-message output_config cannot be translated without changing turn-scoped effort semantics".to_string(),
            ));
        }
        let raw_payload_obj: Map<String, Value> = serde_json::from_value(payload.clone())
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        let raw_params_view: AnthropicExtrasView =
            serde_json::from_value(Value::Object(raw_payload_obj.clone()))
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        let typed_params: CreateMessageParams = serde_json::from_value(payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        let mut messages = anthropic_input_messages_to_universal_messages(typed_params.messages)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        if let Some(system) = typed_params.system.clone() {
            messages.insert(
                0,
                Message::System {
                    content: system_to_user_content(system),
                },
            );
        }

        let mut params = UniversalParams {
            temperature: typed_params.temperature,
            top_p: typed_params.top_p,
            top_k: typed_params.top_k,
            token_budget: Some(TokenBudget::OutputTokens(typed_params.max_tokens)),
            stop: typed_params.stop_sequences.clone(),
            tools: typed_params.tools.map(|tools| {
                <Vec<UniversalTool> as TryFromLLM<Vec<_>>>::try_from(tools).unwrap_or_default()
            }),
            tool_choice: typed_params
                .tool_choice
                .as_ref()
                .map(ToolChoiceConfig::from),
            response_format: typed_params
                .output_config
                .as_ref()
                .and_then(|oc| oc.format.as_ref())
                .or(raw_params_view.output_format.as_ref())
                .map(ResponseFormatConfig::from),
            seed: None,
            presence_penalty: None,
            frequency_penalty: None,
            stream: typed_params.stream,
            parallel_tool_calls: typed_params
                .tool_choice
                .as_ref()
                .and_then(|tc| tc.disable_parallel_tool_use)
                .map(|disabled| !disabled),
            reasoning: reasoning_from_anthropic(
                typed_params.thinking.as_ref(),
                typed_params.output_config.as_ref(),
            ),
            metadata: typed_params
                .metadata
                .as_ref()
                .and_then(|m| serde_json::to_value(m).ok()),
            store: None,
            conversation_reference: None,
            service_tier: typed_params.service_tier.map(service_tier_to_string),
            prompt_cache_key: None,
            logprobs: None,
            top_logprobs: None,
            extras: Default::default(),
        };

        let anthropic_extras = params.extras.entry(ProviderFormat::Anthropic).or_default();
        for (key, value) in raw_payload_obj {
            anthropic_extras.insert(key, value);
        }

        Ok(UniversalRequest {
            model: Some(typed_params.model),
            messages,
            params,
        })
    }

    fn request_from_universal(&self, req: &UniversalRequest) -> Result<Value, TransformError> {
        let model = req.model.as_ref().ok_or(TransformError::ValidationFailed {
            target: ProviderFormat::Anthropic,
            reason: "missing model".to_string(),
        })?;

        let anthropic_extras = req.params.extras.get(&ProviderFormat::Anthropic);
        let anthropic_extras_view = parse_anthropic_extras(anthropic_extras)?;

        // Clone messages and extract only leading system/developer messages to top-level `system`.
        // Later instructions cannot be moved there without changing their placement.
        validate_system_messages_have_no_audio(&req.messages)?;
        let mut msgs = req.messages.clone();
        let system_contents = extract_leading_system_messages(&mut msgs);

        let mut obj = Map::new();
        obj.insert("model".into(), Value::String(model.clone()));

        if let Some(raw_messages) = anthropic_extras_view.messages.as_ref() {
            obj.insert("messages".into(), raw_messages.clone());
        } else {
            if msgs.is_empty() {
                let reason = if system_contents.is_empty() {
                    "Anthropic requires at least one message in 'messages'.".to_string()
                } else {
                    "Anthropic requires at least one non-system message; a system prompt alone cannot be sent because Anthropic stores system prompts in the top-level 'system' field and requires at least one user or assistant message in 'messages'.".to_string()
                };
                return Err(TransformError::ValidationFailed {
                    target: ProviderFormat::Anthropic,
                    reason,
                });
            }
            validate_no_non_leading_system_messages(&msgs)?;
            // Convert remaining messages
            let anthropic_messages = universal_messages_to_anthropic_input_messages(msgs)
                .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?;
            obj.insert(
                "messages".into(),
                serde_json::to_value(anthropic_messages)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            );
        }

        // Add system message if present
        if let Some(raw_system) = anthropic_extras_view.system.as_ref() {
            obj.insert("system".into(), raw_system.clone());
        } else if !system_contents.is_empty() {
            let has_cache_control = system_contents.iter().any(|c| match c {
                UserContent::Array(parts) => parts
                    .iter()
                    .any(|p| matches!(p, UserContentPart::Text(t) if t.cache_control.is_some())),
                UserContent::String(_) => false,
            });

            if has_cache_control {
                let mut blocks: Vec<Value> = Vec::new();
                for content in system_contents {
                    match content {
                        UserContent::String(s) => {
                            blocks.push(anthropic_system_text_block(s, None)?)
                        }
                        UserContent::Array(parts) => {
                            for part in parts {
                                if let UserContentPart::Text(t) = part {
                                    blocks.push(anthropic_system_text_block(
                                        t.text,
                                        t.cache_control,
                                    )?);
                                }
                            }
                        }
                    }
                }
                obj.insert("system".into(), Value::Array(blocks));
            } else {
                let system_text: String = system_contents
                    .into_iter()
                    .map(|c| match c {
                        UserContent::String(s) => s,
                        UserContent::Array(parts) => parts
                            .into_iter()
                            .filter_map(|p| {
                                if let UserContentPart::Text(t) = p {
                                    Some(t.text)
                                } else {
                                    None
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                obj.insert("system".into(), Value::String(system_text));
            }
        }

        // max_tokens is required for Anthropic - use the value from params or default
        let max_tokens = req
            .params
            .output_token_budget()
            .unwrap_or(DEFAULT_MAX_TOKENS);
        obj.insert("max_tokens".into(), Value::Number(max_tokens.into()));

        // Determine reasoning style based on model capability and source:
        // - Opus 4.7+ → thinking.type=adaptive + output_config.effort
        // - Opus 4.5/4.6 with effort canonical → output_config.effort
        // - All other cases → thinking object (legacy, broad model support)
        // Both branches use output_config.format for structured output (never output_format).
        let reasoning_config = req.params.reasoning.as_ref();
        let reasoning_is_disabled = reasoning_config.is_some_and(reasoning_is_disabled);
        if capabilities::is_opus_5_model(model)
            && reasoning_is_disabled
            && reasoning_config.is_some_and(|config| {
                matches!(
                    config.effort,
                    Some(ReasoningEffort::Xhigh | ReasoningEffort::Max)
                )
            })
        {
            return Err(TransformError::FromUniversalFailed(
                "Claude Opus 5 does not support disabled thinking with xhigh or max effort; enable thinking or lower effort to high or below"
                    .to_string(),
            ));
        }
        let explicit_between_tools = reasoning_config
            .is_some_and(|config| config.canonical == Some(ReasoningCanonical::BetweenTools));
        let supports_between_tools = (explicit_between_tools || reasoning_is_disabled)
            && capabilities::supports_between_tools(model);
        if explicit_between_tools && !supports_between_tools {
            return Err(TransformError::ValidationFailed {
                target: ProviderFormat::Anthropic,
                reason: format!("{model} does not support between_tools thinking"),
            });
        }
        let use_between_tools =
            explicit_between_tools || (supports_between_tools && reasoning_is_disabled);
        let use_adaptive_thinking = !use_between_tools
            && capabilities::supports_adaptive_thinking(model)
            && reasoning_config.is_some_and(reasoning_is_enabled);
        let use_effort = use_between_tools
            || (capabilities::supports_output_config_effort(model)
                && reasoning_config.is_some_and(|r| {
                    r.canonical == Some(ReasoningCanonical::Effort) || use_adaptive_thinking
                }));

        let thinking_val = if use_between_tools {
            Some(
                serde_json::to_value(Thinking {
                    budget_tokens: None,
                    display: None,
                    thinking_type: ThinkingType::BetweenTools,
                })
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            )
        } else if use_adaptive_thinking {
            // Same-provider Anthropic round-trips carry the original `thinking` in extras.
            // Preserve its `display` so an explicit "summarized" opt-in survives; models
            // that default `display` to "omitted" would otherwise return empty thinking.
            let display = anthropic_extras_view
                .thinking
                .as_ref()
                .map(|raw| serde_json::from_value::<Thinking>(raw.clone()))
                .transpose()
                .map_err(|e| {
                    TransformError::FromUniversalFailed(format!(
                        "invalid Anthropic thinking extras: {}",
                        e
                    ))
                })?
                .and_then(|thinking| thinking.display);
            Some(
                serde_json::to_value(&Thinking {
                    budget_tokens: None,
                    display,
                    thinking_type: ThinkingType::Adaptive,
                })
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            )
        } else if use_effort {
            // These models think by default when `thinking` is omitted, so an explicit
            // opt-out (effort=none / enabled=false) emits `thinking: {type: "disabled"}`.
            // Fable 5 / Mythos 5 reject `disabled` (thinking is always on), so for those
            // models omit `thinking` instead and preserve the always-on adaptive default.
            if reasoning_is_disabled && capabilities::supports_disabling_thinking(model) {
                Some(
                    serde_json::to_value(&Thinking {
                        budget_tokens: None,
                        display: None,
                        thinking_type: ThinkingType::Disabled,
                    })
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
                )
            } else {
                None
            }
        } else {
            req.params.reasoning_for(ProviderFormat::Anthropic)
        };

        let reasoning_enabled =
            use_effort || thinking_val.as_ref().is_some_and(is_enabled_thinking);
        if let Some(raw_temp) = anthropic_extras_view.temperature.as_ref() {
            obj.insert("temperature".into(), raw_temp.clone());
        } else if !reasoning_enabled {
            insert_opt_f64(&mut obj, "temperature", req.params.temperature);
        }

        insert_opt_f64(&mut obj, "top_p", req.params.top_p);
        insert_opt_i64(&mut obj, "top_k", req.params.top_k);

        // Anthropic uses stop_sequences instead of stop
        if let Some(ref stop) = req.params.stop
            && !stop.is_empty()
        {
            obj.insert(
                "stop_sequences".into(),
                Value::Array(stop.iter().map(|s| Value::String(s.clone())).collect()),
            );
        }

        let use_json_object_shim =
            is_json_object_response_format(req.params.response_format.as_ref())
                && anthropic_extras_view.tools.is_none()
                && anthropic_extras_view.tool_choice.is_none();

        let mut tools_for_anthropic = req.params.tools.clone().unwrap_or_default();
        for discovered_tool in tool_discovery::discovered_tools_from_messages(&req.messages) {
            if !tools_for_anthropic
                .iter()
                .any(|tool| tool.name == discovered_tool.name)
            {
                tools_for_anthropic.push(discovered_tool);
            }
        }
        tools_for_anthropic = tool_discovery::normalize_tools_for_anthropic(tools_for_anthropic)?;
        if tool_discovery::has_tool_discovery(&req.messages)
            && !tools_for_anthropic
                .iter()
                .any(tool_discovery::is_anthropic_tool_search_builtin)
        {
            tools_for_anthropic.push(tool_discovery::anthropic_tool_search_tool());
        }

        // Convert tools to Anthropic format
        if let Some(raw_tools) = anthropic_extras_view.tools.as_ref() {
            obj.insert("tools".into(), raw_tools.clone());
        } else if use_json_object_shim {
            obj.insert(
                "tools".into(),
                serde_json::json!([{
                    "name": JSON_OBJECT_SHIM_TOOL_NAME,
                    "description": JSON_OBJECT_SHIM_TOOL_DESCRIPTION,
                    "input_schema": { "type": "object" }
                }]),
            );
        } else if !tools_for_anthropic.is_empty() {
            let anthropic_tools = tools_for_anthropic
                .iter()
                .map(anthropic_tool_value)
                .collect::<Result<Vec<_>, _>>()?;
            obj.insert("tools".into(), Value::Array(anthropic_tools));
        }

        // Convert tool_choice using helper method (handles parallel_tool_calls internally)
        let tool_choice_value =
            if let Some(raw_tool_choice) = anthropic_extras_view.tool_choice.as_ref() {
                Some(raw_tool_choice.clone())
            } else if use_json_object_shim {
                Some(serde_json::json!({
                    "type": "tool",
                    "name": JSON_OBJECT_SHIM_TOOL_NAME
                }))
            } else {
                req.params.tool_choice_for(ProviderFormat::Anthropic)
            };
        let forced_tool_choice = tool_choice_value
            .as_ref()
            .is_some_and(is_forced_tool_choice);
        if let Some(tool_choice_val) = tool_choice_value {
            obj.insert("tool_choice".into(), tool_choice_val);
        }
        insert_opt_bool(&mut obj, "stream", req.params.stream);

        // Build output_config (always used for structured output format, and for effort on Opus 4.5+)
        // Forced tool_choice is incompatible with active thinking. The thinking guard below
        // drops the `thinking` object in that case; drop `effort` too so the request does not
        // ask for reasoning the guard just disabled. `format` is independent of thinking.
        let raw_output_config = anthropic_extras_view.output_config.as_ref();
        let effort_level = if use_effort && (use_between_tools || !forced_tool_choice) {
            reasoning_effort_level(reasoning_config, Some(max_tokens))
        } else {
            None
        };
        if use_adaptive_thinking
            && effort_level
                .as_ref()
                .is_some_and(|effort| !capabilities::ADAPTIVE_EFFORTS.contains(effort))
        {
            return Err(TransformError::ValidationFailed {
                target: ProviderFormat::Anthropic,
                reason: "unsupported effort for adaptive thinking".to_string(),
            });
        }
        if use_between_tools {
            let raw_effort = raw_output_config
                .map(OutputConfig::deserialize)
                .transpose()
                .map_err(|error| TransformError::FromUniversalFailed(error.to_string()))?
                .and_then(|config| config.effort);
            if [effort_level.as_ref(), raw_effort.as_ref()]
                .into_iter()
                .flatten()
                .any(|effort| !capabilities::BETWEEN_TOOLS_EFFORTS.contains(effort))
            {
                return Err(TransformError::ValidationFailed {
                    target: ProviderFormat::Anthropic,
                    reason: "between_tools thinking supports low, medium, or high effort"
                        .to_string(),
                });
            }
            if forced_tool_choice {
                return Err(TransformError::ValidationFailed {
                    target: ProviderFormat::Anthropic,
                    reason: "between_tools thinking does not support forced tool choice"
                        .to_string(),
                });
            }
        }
        let format = if use_json_object_shim {
            None
        } else {
            req.params
                .response_format
                .as_ref()
                .and_then(|rf| rf.try_into().ok())
        };

        let raw_thinking = anthropic_extras_view.thinking.as_ref();

        if use_adaptive_thinking {
            // Same-provider Anthropic round-trips carry the original `output_config` in
            // extras. Prefer it verbatim so distinct effort values (e.g. "xhigh" vs "max",
            // which the universal ReasoningEffort enum collapses) survive unchanged. Only
            // reconstruct when there is no raw output_config.
            if let Some(raw_output_config) = raw_output_config {
                let mut output_config = raw_output_config.clone();
                if forced_tool_choice && let Some(obj) = output_config.as_object_mut() {
                    obj.remove("effort");
                }
                if let Some(format) = format {
                    let format_value = serde_json::to_value(&format)
                        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
                    output_config
                        .as_object_mut()
                        .ok_or_else(|| {
                            TransformError::FromUniversalFailed(
                                "output_config extras is not an object".to_string(),
                            )
                        })?
                        .entry("format")
                        .or_insert(format_value);
                }
                obj.insert("output_config".into(), output_config);
            } else if effort_level.is_some() || format.is_some() {
                let output_config = OutputConfig {
                    effort: effort_level,
                    format,
                };
                obj.insert(
                    "output_config".into(),
                    serde_json::to_value(&output_config)
                        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
                );
            }
        } else if let Some(raw_output_config) = raw_output_config {
            obj.insert("output_config".into(), raw_output_config.clone());
        } else if effort_level.is_some() || format.is_some() {
            let output_config = OutputConfig {
                effort: effort_level,
                format,
            };
            obj.insert(
                "output_config".into(),
                serde_json::to_value(&output_config)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            );
        }

        // Add thinking for legacy reasoning (non-Opus models)
        if use_between_tools {
            if let Some(thinking) = thinking_val {
                obj.insert("thinking".into(), thinking);
            }
        } else if use_adaptive_thinking {
            if let Some(thinking) = thinking_val
                && !(forced_tool_choice && is_enabled_thinking(&thinking))
            {
                obj.insert("thinking".into(), thinking);
            }
        } else if let Some(raw_thinking) = raw_thinking {
            if !(forced_tool_choice && is_enabled_thinking(raw_thinking)) {
                obj.insert("thinking".into(), raw_thinking.clone());
            }
        } else if raw_output_config.is_none()
            && let Some(thinking) = thinking_val
            && !(forced_tool_choice && is_enabled_thinking(&thinking))
        {
            obj.insert("thinking".into(), thinking);
        }

        // Add metadata from canonical params
        if let Some(raw_metadata) = anthropic_extras_view.metadata.as_ref() {
            obj.insert("metadata".into(), raw_metadata.clone());
        } else if let Some(metadata) = req.params.metadata.as_ref() {
            // Anthropic metadata only supports `user_id`.
            let metadata_view: UniversalMetadataUserView =
                serde_json::from_value(metadata.clone()).unwrap_or_default();
            if let Some(user_id) = metadata_view.user_id {
                let mut anthropic_metadata = Map::new();
                anthropic_metadata.insert("user_id".into(), Value::String(user_id));
                obj.insert("metadata".into(), Value::Object(anthropic_metadata));
            }
        }

        if let Some(service_tier) = req.params.service_tier.as_deref() {
            let anthropic_tier = match service_tier {
                "default" => "auto",
                "auto" | "standard_only" => service_tier,
                unsupported => {
                    return Err(TransformError::FromUniversalFailed(format!(
                        "Anthropic does not support service_tier '{unsupported}'"
                    )));
                }
            };
            let value = serde_json::to_value(anthropic_tier)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
            obj.insert("service_tier".into(), value);
        }

        // Merge back provider-specific extras (only for Anthropic)
        if let Some(extras) = req.params.extras.get(&ProviderFormat::Anthropic) {
            for (k, v) in extras {
                if k == "output_format" {
                    continue;
                }
                // Don't overwrite canonical fields we already handled
                if !obj.contains_key(k) {
                    obj.insert(k.clone(), v.clone());
                }
            }
        }

        // Enforce sampling policy after extras so they cannot restore removed parameters.
        capabilities::apply_model_transforms(model, &mut obj);

        Ok(Value::Object(obj))
    }

    fn apply_defaults(&self, req: &mut UniversalRequest) {
        // Anthropic requires max_tokens - set default if not provided
        if req.params.output_token_budget().is_none() {
            req.params.token_budget = Some(TokenBudget::OutputTokens(DEFAULT_MAX_TOKENS));
        }
    }

    fn detect_response(&self, payload: &Value) -> bool {
        // Anthropic response has content[] array and type="message"
        payload.get("content").and_then(Value::as_array).is_some()
            && payload
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t == "message")
    }

    fn response_to_universal(&self, payload: Value) -> Result<UniversalResponse, TransformError> {
        let content = payload
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| TransformError::ToUniversalFailed("missing content".to_string()))?;

        let content_blocks: Vec<ContentBlock> = content
            .iter()
            .map(|v| {
                serde_json::from_value(v.clone())
                    .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let mut messages =
            <Vec<Message> as TryFromLLM<Vec<ContentBlock>>>::try_from(content_blocks)
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        maybe_unwrap_json_shim_tool_call(&mut messages);

        let finish_reason = match payload.get("stop_reason").and_then(Value::as_str) {
            Some(s) => Some(s.parse().map_err(|_| ConvertError::InvalidEnumValue {
                type_name: "FinishReason",
                value: s.to_string(),
            })?),
            None => None,
        };

        #[derive(Deserialize)]
        struct AnthropicResponseUsageView {
            usage: Option<Usage>,
        }

        let served = served_info_from_usage(
            serde_json::from_value::<AnthropicResponseUsageView>(payload.clone())
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?
                .usage,
        );

        let usage = UniversalUsage::extract_from_response(&payload, self.format());

        Ok(UniversalResponse {
            id: UniversalResponse::extract_id_from_payload(&payload),
            id_format: Some(self.format()),
            model: payload
                .get("model")
                .and_then(Value::as_str)
                .map(String::from),
            messages,
            usage,
            served_service_tier: served.service_tier,
            served_speed: served.speed,
            inference_geo: served.inference_geo,
            finish_reason: finish_reason.clone(),
            finish_reasons: finish_reason.into_iter().collect(),
        })
    }

    fn response_from_universal(&self, resp: &UniversalResponse) -> Result<Value, TransformError> {
        let content_blocks =
            <Vec<ContentBlock> as TryFromLLM<Vec<Message>>>::try_from(resp.messages.clone())
                .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?;

        let content_value = serde_json::to_value(&content_blocks)
            .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;

        let stop_reason = resp
            .finish_reason
            .as_ref()
            .map(|r| r.to_provider_string(self.format()).to_string())
            .unwrap_or_else(|| "end_turn".to_string());

        let mut map = serde_json::Map::new();
        map.insert("id".into(), Value::String(resp.id_for(self.format())));
        map.insert("type".into(), Value::String("message".into()));
        map.insert("role".into(), Value::String("assistant".into()));
        map.insert("content".into(), content_value);
        map.insert(
            "model".into(),
            Value::String(resp.model.as_deref().unwrap_or(PLACEHOLDER_MODEL).into()),
        );
        map.insert("stop_reason".into(), Value::String(stop_reason));
        map.insert("stop_sequence".into(), Value::Null);

        let service_tier = resp
            .served_service_tier
            .and_then(|service_tier| match service_tier {
                ServedServiceTier::Batch => Some(ServiceTierServiceTier::Batch),
                ServedServiceTier::Priority => Some(ServiceTierServiceTier::Priority),
                ServedServiceTier::Standard => Some(ServiceTierServiceTier::Standard),
                _ => None,
            });
        let usage = match (&resp.usage, service_tier) {
            (Some(usage), service_tier) => {
                let mut usage: Usage =
                    serde_json::from_value(usage.to_provider_value(self.format()))
                        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
                usage.service_tier = service_tier;
                usage.speed = resp.served_speed.map(anthropic_speed);
                usage.inference_geo = resp.inference_geo.clone();
                Some(usage)
            }
            (None, Some(_)) => {
                return Err(TransformError::FromUniversalFailed(
                    "Anthropic responses cannot encode a service tier without usage".to_string(),
                ));
            }
            (None, None) if resp.served_speed.is_some() || resp.inference_geo.is_some() => {
                return Err(TransformError::FromUniversalFailed(
                    "Anthropic responses cannot encode an inference speed or geo without usage"
                        .to_string(),
                ));
            }
            (None, None) => None,
        };
        if let Some(usage) = usage {
            let value = serde_json::to_value(usage)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
            map.insert("usage".into(), value);
        }

        Ok(Value::Object(map))
    }

    // =========================================================================
    // Streaming response handling
    // =========================================================================

    fn detect_stream_response(&self, payload: &Value) -> bool {
        // Anthropic streaming has type field with specific event types
        if let Some(event_type) = payload.get("type").and_then(Value::as_str) {
            matches!(
                event_type,
                "message_start"
                    | "content_block_start"
                    | "content_block_delta"
                    | "content_block_stop"
                    | "message_delta"
                    | "message_stop"
                    | "ping"
            )
        } else {
            false
        }
    }

    fn stream_to_universal(
        &self,
        payload: Value,
    ) -> Result<Option<UniversalStreamChunk>, TransformError> {
        let event_type = payload
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| TransformError::ToUniversalFailed("missing type field".to_string()))?;

        match event_type {
            "content_block_delta" => {
                let delta = payload.get("delta");
                let delta_type = delta.and_then(|d| d.get("type")).and_then(Value::as_str);

                if delta_type == Some("text_delta") {
                    let text = delta.and_then(|d| d.get("text")).and_then(Value::as_str);

                    let delta = UniversalStreamDelta {
                        role: Some("assistant".to_string()),
                        content: match text {
                            Some(t) if !t.is_empty() => Some(t.to_string()),
                            _ => None,
                        },
                        ..Default::default()
                    };

                    let index = payload_index(&payload);

                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index,
                            delta: Some(Value::from(delta)),
                            finish_reason: None,
                        }],
                        None,
                        None,
                    )));
                }

                if delta_type == Some("input_json_delta") {
                    let index = payload_index(&payload);
                    let partial_json = parse_content_block_delta_fields(delta)
                        .partial_json
                        .unwrap_or_default();

                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index,
                            delta: Some(serde_json::json!({
                                "tool_calls": [{
                                    "index": index,
                                    "function": {
                                        "arguments": partial_json
                                    }
                                }]
                            })),
                            finish_reason: None,
                        }],
                        None,
                        None,
                    )));
                }

                if delta_type == Some("thinking_delta") {
                    let index = payload_index(&payload);
                    let thinking = parse_content_block_delta_fields(delta)
                        .thinking
                        .unwrap_or_default();
                    if thinking.is_empty() {
                        return Ok(Some(UniversalStreamChunk::keep_alive()));
                    }
                    let delta = UniversalStreamDelta {
                        role: Some("assistant".to_string()),
                        reasoning: vec![UniversalReasoningDelta {
                            content: Some(thinking),
                        }],
                        ..Default::default()
                    };

                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index,
                            delta: Some(Value::from(delta)),
                            finish_reason: None,
                        }],
                        None,
                        None,
                    )));
                }

                if delta_type == Some("signature_delta") {
                    let index = payload_index(&payload);
                    let signature = parse_content_block_delta_fields(delta)
                        .signature
                        .unwrap_or_default();
                    if signature.is_empty() {
                        return Ok(Some(UniversalStreamChunk::keep_alive()));
                    }
                    let delta = UniversalStreamDelta {
                        role: Some("assistant".to_string()),
                        reasoning_signature: Some(signature.to_string().into()),
                        ..Default::default()
                    };

                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index,
                            delta: Some(Value::from(delta)),
                            finish_reason: None,
                        }],
                        None,
                        None,
                    )));
                }

                // For unsupported non-text deltas, return keep-alive
                Ok(Some(UniversalStreamChunk::keep_alive()))
            }

            "message_delta" => {
                // Contains stop_reason and final usage
                let stop_reason = payload
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str);

                let finish_reason = stop_reason
                    .map(|r| FinishReason::from_provider_string(r, self.format()).to_string());

                let usage = UniversalUsage::extract_from_response(&payload, self.format());

                if let Some(finish_reason) = finish_reason {
                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index: 0,
                            delta: Some(serde_json::json!({})),
                            finish_reason: Some(finish_reason),
                        }],
                        None,
                        usage,
                    )));
                }

                if usage.is_some() {
                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![],
                        None,
                        usage,
                    )));
                }

                Ok(Some(UniversalStreamChunk::keep_alive()))
            }

            "message_start" => {
                // Extract initial usage and model info
                let message = payload.get("message");
                let model = message
                    .and_then(|m| m.get("model"))
                    .and_then(Value::as_str)
                    .map(String::from);
                let id = message
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from);
                let usage = message
                    .and_then(|m| m.get("usage"))
                    .map(|u| UniversalUsage::from_provider_value(u, self.format()));
                #[derive(Deserialize)]
                struct MessageStartView {
                    message: Option<AnthropicMessage>,
                }
                let served = served_info_from_usage(
                    serde_json::from_value::<MessageStartView>(payload.clone())
                        .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?
                        .message
                        .map(|message| message.usage),
                );
                let tool_call_delta = message_start_tool_use_part(&payload)
                    .map(|part| {
                        let arguments = part
                            .input
                            .as_ref()
                            .map(tool_input_to_arguments)
                            .unwrap_or_default();
                        Value::from(UniversalStreamDelta {
                            role: Some("assistant".to_string()),
                            tool_calls: vec![UniversalToolCallDelta {
                                index: Some(0),
                                id: part.id,
                                call_type: Some("function".to_string()),
                                custom_tool_call: None,
                                function: Some(UniversalToolFunctionDelta {
                                    name: part.name,
                                    arguments: Some(arguments),
                                }),
                            }],
                            ..Default::default()
                        })
                    })
                    .unwrap_or_else(|| {
                        Value::from(UniversalStreamDelta {
                            role: Some("assistant".to_string()),
                            content: Some(String::new()),
                            ..Default::default()
                        })
                    });

                // Return chunk with metadata but mark as role initialization
                Ok(Some(
                    UniversalStreamChunk::new(
                        id,
                        model,
                        vec![UniversalStreamChoice {
                            index: 0,
                            delta: Some(tool_call_delta),
                            finish_reason: None,
                        }],
                        None,
                        usage,
                    )
                    .with_served_service_tier(served.service_tier)
                    .with_served_speed(served.speed)
                    .with_inference_geo(served.inference_geo),
                ))
            }

            "message_stop" => Ok(None),

            "content_block_start" => {
                let content_block_view = parse_content_block_start_event(&payload);
                let block_type = content_block_view
                    .content_block
                    .as_ref()
                    .and_then(|b| b.block_type.as_deref());

                if block_type == Some("tool_use") {
                    let id = content_block_view
                        .content_block
                        .as_ref()
                        .and_then(|b| b.id.as_deref())
                        .unwrap_or("");
                    let name = content_block_view
                        .content_block
                        .as_ref()
                        .and_then(|b| b.name.as_deref())
                        .unwrap_or("");
                    let block_index = content_block_view.index.unwrap_or(0);

                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index: block_index,
                            delta: Some(Value::from(UniversalStreamDelta {
                                role: Some("assistant".to_string()),
                                tool_calls: vec![UniversalToolCallDelta {
                                    index: Some(block_index),
                                    id: Some(id.to_string()),
                                    call_type: Some("function".to_string()),
                                    custom_tool_call: None,
                                    function: Some(UniversalToolFunctionDelta {
                                        name: Some(name.to_string()),
                                        arguments: Some(String::new()),
                                    }),
                                }],
                                ..Default::default()
                            })),
                            finish_reason: None,
                        }],
                        None,
                        None,
                    )));
                }

                if block_type == Some("thinking") {
                    let block_index = content_block_view.index.unwrap_or(0);
                    let thinking = content_block_view
                        .content_block
                        .and_then(|b| b.thinking)
                        .unwrap_or_default();
                    if thinking.is_empty() {
                        return Ok(Some(UniversalStreamChunk::keep_alive()));
                    }
                    let delta = UniversalStreamDelta {
                        role: Some("assistant".to_string()),
                        reasoning: vec![UniversalReasoningDelta {
                            content: Some(thinking.to_string()),
                        }],
                        ..Default::default()
                    };

                    return Ok(Some(UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index: block_index,
                            delta: Some(Value::from(delta)),
                            finish_reason: None,
                        }],
                        None,
                        None,
                    )));
                }
                Ok(Some(UniversalStreamChunk::keep_alive()))
            }

            "content_block_stop" | "ping" => Ok(Some(UniversalStreamChunk::keep_alive())),

            _ => {
                // Unknown event type - return keep-alive
                Ok(Some(UniversalStreamChunk::keep_alive()))
            }
        }
    }

    fn stream_from_universal(&self, chunk: &UniversalStreamChunk) -> Result<Value, TransformError> {
        if chunk.is_keep_alive() {
            return Ok(serde_json::json!({"type": "ping"}));
        }

        let has_finish = chunk
            .choices
            .first()
            .and_then(|c| c.finish_reason.as_ref())
            .is_some();

        let has_tool_calls = chunk
            .choices
            .first()
            .and_then(|c| c.delta_view())
            .is_some_and(|d| !d.tool_calls.is_empty());
        let has_reasoning = chunk
            .choices
            .first()
            .and_then(|c| c.delta_view())
            .is_some_and(|d| !d.reasoning.is_empty());

        // Detect initial metadata (model/id/usage present, no content yet).
        // Exclude chunks with tool_calls — those are handled separately.
        // Exclude chunks with empty choices (e.g. usage-only final chunks from OpenAI).
        let has_metadata = chunk.model.is_some() || chunk.id.is_some() || chunk.usage.is_some();
        let is_initial_metadata = has_metadata
            && !has_finish
            && !has_tool_calls
            && !has_reasoning
            && !chunk.choices.is_empty()
            && chunk
                .choices
                .first()
                .and_then(|c| c.delta_view())
                .is_none_or(|d| d.content.as_deref().is_none_or(str::is_empty));

        let build_message_start = |chunk: &UniversalStreamChunk| -> Result<Value, TransformError> {
            let id = chunk
                .id
                .clone()
                .unwrap_or_else(|| format!("msg_{}", PLACEHOLDER_ID));

            let mut message = serde_json::json!({
                "id": id,
                "type": "message",
                "role": "assistant",
                "model": chunk.model.as_deref().unwrap_or(PLACEHOLDER_MODEL),
                "content": [],
                "stop_reason": null,
                "stop_sequence": null
            });

            // Always include usage — the SDK stores message_start.message as the
            // snapshot and later does snapshot.usage.output_tokens on message_delta.
            if let Some(obj) = message.as_object_mut() {
                let mut usage_value = match &chunk.usage {
                    Some(usage) => usage.to_provider_value(ProviderFormat::Anthropic),
                    None => serde_json::json!({
                        "input_tokens": 0,
                        "output_tokens": 0
                    }),
                };
                let service_tier =
                    chunk
                        .served_service_tier
                        .and_then(|service_tier| match service_tier {
                            ServedServiceTier::Batch => Some(ServiceTierServiceTier::Batch),
                            ServedServiceTier::Priority => Some(ServiceTierServiceTier::Priority),
                            ServedServiceTier::Standard => Some(ServiceTierServiceTier::Standard),
                            _ => None,
                        });
                if let Some(usage) = usage_value.as_object_mut() {
                    if let Some(service_tier) = service_tier {
                        let service_tier = serde_json::to_value(service_tier)
                            .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
                        usage.insert("service_tier".into(), service_tier);
                    }
                    if let Some(speed) = chunk.served_speed.map(anthropic_speed) {
                        let speed = serde_json::to_value(speed)
                            .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
                        usage.insert("speed".into(), speed);
                    }
                    if let Some(inference_geo) = &chunk.inference_geo {
                        usage.insert("inference_geo".into(), Value::String(inference_geo.clone()));
                    }
                }
                obj.insert("usage".into(), usage_value);
            }

            Ok(serde_json::json!({
                "type": "message_start",
                "message": message
            }))
        };

        if is_initial_metadata {
            let message_start = build_message_start(chunk)?;

            // Check if this chunk also carries reasoning content — emit
            // content_block_start + content_block_delta for thinking alongside message_start
            if let Some(choice) = chunk.choices.first()
                && let Some(delta_view) = choice.delta_view()
                && !delta_view.reasoning.is_empty()
            {
                let thinking = delta_view
                    .reasoning
                    .iter()
                    .filter_map(|r| r.content.as_deref())
                    .collect::<String>();
                if !thinking.is_empty() {
                    return Ok(message_start);
                }
            }

            return Ok(message_start);
        }

        if has_finish {
            let finish_reason = chunk.choices.first().and_then(|c| c.finish_reason.as_ref());
            let stop_reason = finish_reason.map(|r| match r.as_str() {
                "stop" => "end_turn",
                "length" => "max_tokens",
                "tool_calls" => "tool_use",
                other => other,
            });

            let mut obj = serde_json::json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason
                }
            });

            // Always include usage — the SDK requires it on message_delta.
            // Use real usage when available, otherwise default to zero.
            if let Some(obj_map) = obj.as_object_mut() {
                let usage_value = match &chunk.usage {
                    Some(usage) => usage.to_provider_value(self.format()),
                    None => serde_json::json!({ "output_tokens": 0 }),
                };
                obj_map.insert("usage".into(), usage_value);
            }

            // Some providers (e.g. GLM/zai) place the final tool-argument fragment in the
            // same delta that carries finish_reason. Re-emit any tool events before the
            // terminating message_delta so those arguments are not dropped.
            let tool_events = chunk
                .choices
                .first()
                .and_then(|choice| choice.delta_view().map(|view| (choice.index, view)))
                .map(|(index, view)| anthropic_tool_call_stream_events(&view, index))
                .unwrap_or_default();
            if tool_events.is_empty() {
                return Ok(obj);
            }
            let mut events = tool_events;
            events.push(obj);
            return Ok(Value::Array(events));
        }

        // Content deltas
        if let Some(choice) = chunk.choices.first() {
            if let Some(delta_view) = choice.delta_view() {
                if matches!(
                    delta_view.reasoning_signature,
                    Some(UniversalReasoningSignature::Multiple(_))
                ) {
                    return Err(TransformError::FromUniversalFailed(
                        "multiple reasoning signatures cannot be represented in one Anthropic stream content block"
                            .to_string(),
                    ));
                }

                // Reasoning / thinking delta
                if !delta_view.reasoning.is_empty() {
                    let thinking = delta_view
                        .reasoning
                        .iter()
                        .filter_map(|r| r.content.as_deref())
                        .collect::<String>();
                    if !thinking.is_empty() {
                        return Ok(serde_json::json!({
                            "type": "content_block_delta",
                            "index": choice.index,
                            "delta": {
                                "type": "thinking_delta",
                                "thinking": thinking
                            }
                        }));
                    }
                }

                // Signature delta
                if let Some(signature) = delta_view.reasoning_signature {
                    let signatures = signature
                        .into_values()
                        .into_iter()
                        .filter(|signature| !signature.is_empty())
                        .map(|signature| {
                            serde_json::json!({
                                "type": "content_block_delta",
                                "index": choice.index,
                                "delta": {
                                    "type": "signature_delta",
                                    "signature": signature
                                }
                            })
                        })
                        .collect::<Vec<_>>();
                    match signatures.as_slice() {
                        [] => {}
                        [signature] => return Ok(signature.clone()),
                        _ => return Ok(Value::Array(signatures)),
                    }
                }
            }

            if let Some(delta_view) = choice.delta_view() {
                // Tool calls. A single delta may carry assistant text and/or the opening
                // of a tool call (some OSS providers bundle the final text fragment onto
                // the tool-call chunk), and a tool-call delta may itself expand into
                // multiple Anthropic events. Emit any text first so it is never dropped,
                // then the tool events, returning an array when there is more than one.
                if !delta_view.tool_calls.is_empty() {
                    let mut events = Vec::new();
                    if let Some(content) = delta_view.content.as_deref().filter(|c| !c.is_empty()) {
                        events.push(serde_json::json!({
                            "type": "content_block_delta",
                            "index": choice.index,
                            "delta": {
                                "type": "text_delta",
                                "text": content
                            }
                        }));
                    }
                    events.extend(anthropic_tool_call_stream_events(&delta_view, choice.index));
                    return Ok(if events.len() == 1 {
                        events.remove(0)
                    } else {
                        Value::Array(events)
                    });
                }

                // Text content delta
                if let Some(content) = delta_view.content.as_deref() {
                    return Ok(serde_json::json!({
                        "type": "content_block_delta",
                        "index": choice.index,
                        "delta": {
                            "type": "text_delta",
                            "text": content
                        }
                    }));
                }

                // Role-only delta → emit content_block_start (first chunk typically has role)
                let content_is_missing_or_null = delta_view.content.is_none();
                let has_tool_calls_in_view = !delta_view.tool_calls.is_empty();

                if delta_view.role.is_some()
                    && content_is_missing_or_null
                    && !has_tool_calls_in_view
                {
                    return Ok(serde_json::json!({
                        "type": "content_block_start",
                        "index": choice.index,
                        "content_block": { "type": "text", "text": "" }
                    }));
                }
            }
        }

        // Usage-only chunk (e.g. OpenAI's final chunk with empty choices and usage).
        // Emit a message_delta with the usage data. The gateway's streaming layer
        // merges this with the preceding message_delta (which has stop_reason) so
        // the Anthropic SDK sees a single message_delta with both fields.
        if chunk.choices.is_empty() {
            if let Some(ref usage) = chunk.usage {
                let mut obj = serde_json::json!({
                    "type": "message_delta",
                    "delta": {}
                });
                if let Some(obj_map) = obj.as_object_mut() {
                    obj_map.insert("usage".into(), usage.to_provider_value(self.format()));
                }
                return Ok(obj);
            }
            return Ok(serde_json::json!({}));
        }

        Ok(serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {
                "type": "text_delta",
                "text": ""
            }
        }))
    }
}

fn tool_input_to_arguments(input: &Value) -> String {
    let parsed_object =
        serde_json::from_value::<serde_json::Map<String, Value>>(input.clone()).ok();
    if parsed_object.as_ref().is_some_and(|obj| obj.is_empty()) {
        return String::new();
    }
    serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string())
}

/// Build the Anthropic streaming events for the tool calls in a single delta.
///
/// Maps OpenAI-style streaming tool-call deltas to Anthropic events. The presence of
/// `function.name` (which only appears on the opening delta of a tool call) decides when
/// to open a `tool_use` block — `id` is not used because some OpenAI-compatible providers
/// (e.g. GLM/zai) repeat it on every continuation delta. Argument fragments are always
/// re-emitted as `input_json_delta`, including a fragment bundled into the opening delta,
/// so none are dropped.
fn anthropic_tool_call_stream_events(
    delta_view: &UniversalStreamDelta,
    fallback_index: u32,
) -> Vec<Value> {
    let mut events = Vec::new();
    for tool_call in &delta_view.tool_calls {
        let tool_index = tool_call.index.unwrap_or(fallback_index);
        let function = tool_call.function.clone().unwrap_or_default();
        let tool_name = function.name.unwrap_or_default();
        if tool_name.is_empty() {
            // Continuation delta: stream the argument fragment. Empty fragments are
            // preserved so providers that emit an initial empty input_json_delta
            // round-trip losslessly.
            let arguments = function.arguments.unwrap_or_default();
            events.push(serde_json::json!({
                "type": "content_block_delta",
                "index": tool_index,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": arguments
                }
            }));
            continue;
        }

        // Opening delta: open the tool_use block.
        events.push(serde_json::json!({
            "type": "content_block_start",
            "index": tool_index,
            "content_block": {
                "type": "tool_use",
                "id": tool_call.id.clone().unwrap_or_default(),
                "name": tool_name,
                "input": {}
            }
        }));
        // Some providers bundle the first argument fragment into the opening delta;
        // re-emit it so it is not lost.
        if let Some(arguments) = function.arguments.filter(|arguments| !arguments.is_empty()) {
            events.push(serde_json::json!({
                "type": "content_block_delta",
                "index": tool_index,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": arguments
                }
            }));
        }
    }
    events
}

#[derive(Debug, Deserialize, Default)]
struct IndexField {
    index: Option<u32>,
}

fn payload_index(payload: &Value) -> u32 {
    serde_json::from_value::<IndexField>(payload.clone())
        .ok()
        .and_then(|p| p.index)
        .unwrap_or(0)
}

#[derive(Debug, Deserialize, Default)]
struct ContentBlockDeltaFields {
    partial_json: Option<String>,
    thinking: Option<String>,
    signature: Option<String>,
}

fn parse_content_block_delta_fields(delta: Option<&Value>) -> ContentBlockDeltaFields {
    delta
        .cloned()
        .and_then(|d| serde_json::from_value::<ContentBlockDeltaFields>(d).ok())
        .unwrap_or_default()
}

#[derive(Debug, Deserialize, Default)]
struct MessageStartToolUseEvent {
    message: Option<MessageStartToolUseMessage>,
}

#[derive(Debug, Deserialize, Default)]
struct MessageStartToolUseMessage {
    #[serde(default)]
    content: Vec<MessageStartToolUsePart>,
}

#[derive(Debug, Deserialize, Default)]
struct MessageStartToolUsePart {
    #[serde(rename = "type")]
    part_type: Option<String>,
    id: Option<String>,
    name: Option<String>,
    input: Option<Value>,
}

fn message_start_tool_use_part(payload: &Value) -> Option<MessageStartToolUsePart> {
    let parsed = serde_json::from_value::<MessageStartToolUseEvent>(payload.clone()).ok()?;
    parsed
        .message?
        .content
        .into_iter()
        .find(|part| part.part_type.as_deref() == Some("tool_use"))
}

#[derive(Debug, Deserialize, Default)]
struct ContentBlockStartEventView {
    index: Option<u32>,
    content_block: Option<ContentBlockView>,
}

#[derive(Debug, Deserialize, Default)]
struct ContentBlockView {
    #[serde(rename = "type")]
    block_type: Option<String>,
    id: Option<String>,
    name: Option<String>,
    thinking: Option<String>,
}

fn parse_content_block_start_event(payload: &Value) -> ContentBlockStartEventView {
    serde_json::from_value::<ContentBlockStartEventView>(payload.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::anthropic::generated::{System, ThinkingDisplayMode};
    use crate::serde_json::json;
    use crate::universal::UniversalReasoningSignature;
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    struct ShimInputSchemaView {
        #[serde(rename = "type")]
        schema_type: String,
    }

    #[derive(Debug, Deserialize)]
    struct ShimToolView {
        name: String,
        description: Option<String>,
        input_schema: ShimInputSchemaView,
    }

    #[derive(Debug, Deserialize)]
    struct ShimToolChoiceView {
        #[serde(rename = "type")]
        choice_type: String,
        name: Option<String>,
    }

    #[derive(Debug, Deserialize)]
    struct ShimOutputConfigView {
        #[serde(default)]
        format: Option<Value>,
    }

    #[derive(Debug, Deserialize)]
    struct ShimAnthropicRequestView {
        #[serde(default)]
        tools: Option<Vec<ShimToolView>>,
        #[serde(default)]
        tool_choice: Option<ShimToolChoiceView>,
        #[serde(default)]
        output_config: Option<ShimOutputConfigView>,
    }

    #[derive(Debug, Deserialize)]
    struct JsonColorView {
        color: String,
    }

    #[derive(Debug, Deserialize)]
    struct AnthropicStopFieldsView {
        stop_reason: String,
        stop_sequence: Value,
    }

    #[test]
    fn test_anthropic_detect_request() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}]
        });
        assert!(adapter.detect_request(&payload));
    }

    #[derive(Debug, Deserialize)]
    struct AnthropicUsageView {
        usage: Usage,
    }

    #[derive(Debug, Deserialize)]
    struct AnthropicMessageStartView {
        message: AnthropicUsageView,
    }

    fn anthropic_message_payload(service_tier: Option<&str>) -> Value {
        let mut message = json!({
            "id": "msg_service_tier",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-20250514",
            "content": [],
            "stop_reason": null,
            "stop_sequence": null,
            "usage": {"input_tokens": 10, "output_tokens": 1}
        });
        if let Some(service_tier) = service_tier {
            message["usage"]["service_tier"] = json!(service_tier);
        }
        message
    }

    const ANTHROPIC_SERVED_SERVICE_TIERS: [(&str, ServedServiceTier, ServiceTierServiceTier); 3] = [
        (
            "standard",
            ServedServiceTier::Standard,
            ServiceTierServiceTier::Standard,
        ),
        (
            "priority",
            ServedServiceTier::Priority,
            ServiceTierServiceTier::Priority,
        ),
        (
            "batch",
            ServedServiceTier::Batch,
            ServiceTierServiceTier::Batch,
        ),
    ];

    #[test]
    fn response_roundtrips_served_service_tier() {
        let adapter = AnthropicAdapter;
        for (wire, served, anthropic) in ANTHROPIC_SERVED_SERVICE_TIERS {
            let universal = adapter
                .response_to_universal(anthropic_message_payload(Some(wire)))
                .unwrap();
            assert_eq!(universal.served_service_tier, Some(served));

            let reconstructed: AnthropicUsageView =
                serde_json::from_value(adapter.response_from_universal(&universal).unwrap())
                    .unwrap();
            assert_eq!(reconstructed.usage.service_tier, Some(anthropic));
        }
    }

    #[test]
    fn response_without_service_tier_has_no_served_service_tier() {
        let adapter = AnthropicAdapter;
        let universal = adapter
            .response_to_universal(anthropic_message_payload(None))
            .unwrap();
        assert_eq!(universal.served_service_tier, None);

        let reconstructed: AnthropicUsageView =
            serde_json::from_value(adapter.response_from_universal(&universal).unwrap()).unwrap();
        assert_eq!(reconstructed.usage.service_tier, None);
    }

    #[test]
    fn stream_message_start_roundtrips_served_service_tier() {
        let adapter = AnthropicAdapter;
        for (wire, served, anthropic) in ANTHROPIC_SERVED_SERVICE_TIERS {
            let message_start =
                json!({"type": "message_start", "message": anthropic_message_payload(Some(wire))});
            let chunk = adapter.stream_to_universal(message_start).unwrap().unwrap();
            assert_eq!(chunk.served_service_tier, Some(served));

            let reconstructed: AnthropicMessageStartView =
                serde_json::from_value(adapter.stream_from_universal(&chunk).unwrap()).unwrap();
            assert_eq!(reconstructed.message.usage.service_tier, Some(anthropic));
        }
    }

    #[test]
    fn stream_message_start_without_service_tier_has_no_served_service_tier() {
        let adapter = AnthropicAdapter;
        let message_start =
            json!({"type": "message_start", "message": anthropic_message_payload(None)});
        let chunk = adapter.stream_to_universal(message_start).unwrap().unwrap();
        assert_eq!(chunk.served_service_tier, None);

        let reconstructed: AnthropicMessageStartView =
            serde_json::from_value(adapter.stream_from_universal(&chunk).unwrap()).unwrap();
        assert_eq!(reconstructed.message.usage.service_tier, None);
    }

    #[test]
    fn response_rejects_service_tier_without_usage() {
        let adapter = AnthropicAdapter;
        let response = UniversalResponse {
            id: None,
            id_format: None,
            model: Some("claude-sonnet-4-5-20250929".to_string()),
            messages: Vec::new(),
            usage: None,
            served_service_tier: Some(ServedServiceTier::Standard),
            served_speed: None,
            inference_geo: None,
            finish_reason: None,
            finish_reasons: Vec::new(),
        };

        let error = adapter.response_from_universal(&response).unwrap_err();
        match error {
            TransformError::FromUniversalFailed(reason) => {
                assert!(reason.contains("service tier without usage"));
            }
            other => panic!("expected unsupported service tier mapping, got {other:?}"),
        }
    }

    fn anthropic_message_payload_with_serving(speed: &str, inference_geo: &str) -> Value {
        let mut message = anthropic_message_payload(Some("priority"));
        message["usage"]["speed"] = json!(speed);
        message["usage"]["inference_geo"] = json!(inference_geo);
        message
    }

    #[test]
    fn response_roundtrips_served_speed_and_inference_geo() {
        let adapter = AnthropicAdapter;
        for (wire, served, anthropic) in [
            ("fast", ServedSpeed::Fast, Speed::Fast),
            ("standard", ServedSpeed::Standard, Speed::Standard),
        ] {
            let universal = adapter
                .response_to_universal(anthropic_message_payload_with_serving(wire, "us"))
                .unwrap();
            assert_eq!(universal.served_speed, Some(served));
            assert_eq!(universal.inference_geo.as_deref(), Some("us"));
            assert_eq!(
                universal.served_service_tier,
                Some(ServedServiceTier::Priority),
                "speed is reported independently of the service tier"
            );

            let reconstructed: AnthropicUsageView =
                serde_json::from_value(adapter.response_from_universal(&universal).unwrap())
                    .unwrap();
            assert_eq!(reconstructed.usage.speed, Some(anthropic));
            assert_eq!(reconstructed.usage.inference_geo.as_deref(), Some("us"));
            assert_eq!(
                reconstructed.usage.service_tier,
                Some(ServiceTierServiceTier::Priority)
            );
        }
    }

    #[test]
    fn response_without_speed_or_geo_has_none() {
        let adapter = AnthropicAdapter;
        let universal = adapter
            .response_to_universal(anthropic_message_payload(None))
            .unwrap();
        assert_eq!(universal.served_speed, None);
        assert_eq!(universal.inference_geo, None);

        let reconstructed: AnthropicUsageView =
            serde_json::from_value(adapter.response_from_universal(&universal).unwrap()).unwrap();
        assert_eq!(reconstructed.usage.speed, None);
        assert_eq!(reconstructed.usage.inference_geo, None);
    }

    #[test]
    fn stream_message_start_roundtrips_served_speed_and_inference_geo() {
        let adapter = AnthropicAdapter;
        let message_start = json!({
            "type": "message_start",
            "message": anthropic_message_payload_with_serving("fast", "not_available"),
        });
        let chunk = adapter.stream_to_universal(message_start).unwrap().unwrap();
        assert_eq!(chunk.served_speed, Some(ServedSpeed::Fast));
        assert_eq!(chunk.inference_geo.as_deref(), Some("not_available"));

        let reconstructed: AnthropicMessageStartView =
            serde_json::from_value(adapter.stream_from_universal(&chunk).unwrap()).unwrap();
        assert_eq!(reconstructed.message.usage.speed, Some(Speed::Fast));
        assert_eq!(
            reconstructed.message.usage.inference_geo.as_deref(),
            Some("not_available")
        );
    }

    #[test]
    fn response_rejects_speed_or_geo_without_usage() {
        let adapter = AnthropicAdapter;
        for (served_speed, inference_geo) in [
            (Some(ServedSpeed::Fast), None),
            (None, Some("us".to_string())),
        ] {
            let response = UniversalResponse {
                id: None,
                id_format: None,
                model: Some("claude-sonnet-4-5-20250929".to_string()),
                messages: Vec::new(),
                usage: None,
                served_service_tier: None,
                served_speed,
                inference_geo,
                finish_reason: None,
                finish_reasons: Vec::new(),
            };
            match adapter.response_from_universal(&response).unwrap_err() {
                TransformError::FromUniversalFailed(reason) => {
                    assert!(reason.contains("speed or geo without usage"), "{reason}");
                }
                other => panic!("expected unsupported serving metadata mapping, got {other:?}"),
            }
        }
    }

    #[test]
    fn response_includes_null_stop_sequence_for_tool_use() {
        let response = UniversalResponse {
            id: Some("response-id".to_string()),
            id_format: None,
            model: Some("claude-sonnet-4-5-20250929".to_string()),
            messages: Vec::new(),
            usage: None,
            served_service_tier: None,
            served_speed: None,
            inference_geo: None,
            finish_reason: Some(FinishReason::ToolCalls),
            finish_reasons: vec![FinishReason::ToolCalls],
        };

        let serialized = AnthropicAdapter
            .response_from_universal(&response)
            .expect("tool-use response should serialize to Anthropic");
        let stop_fields: AnthropicStopFieldsView = serde_json::from_value(serialized)
            .expect("Anthropic response should include required stop fields");

        assert_eq!(stop_fields.stop_reason, "tool_use");
        assert_eq!(stop_fields.stop_sequence, Value::Null);
    }

    #[test]
    fn test_anthropic_passthrough() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Hello"}]
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        assert_eq!(
            universal.model,
            Some("claude-3-5-sonnet-20241022".to_string())
        );
        assert_eq!(
            universal.params.token_budget,
            Some(TokenBudget::OutputTokens(1024))
        );

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        assert_eq!(
            reconstructed.get("model").unwrap(),
            "claude-3-5-sonnet-20241022"
        );
        assert_eq!(reconstructed.get("max_tokens").unwrap(), 1024);
    }

    #[test]
    fn test_stream_from_universal_rejects_multiple_reasoning_signatures() {
        let adapter = AnthropicAdapter;
        let chunk = UniversalStreamChunk::new(
            None,
            None,
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(Value::from(UniversalStreamDelta {
                    reasoning_signature: Some(UniversalReasoningSignature::Multiple(vec![
                        "signature_one".to_string(),
                        "signature_two".to_string(),
                    ])),
                    ..Default::default()
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let error = adapter.stream_from_universal(&chunk).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("multiple reasoning signatures cannot be represented")
        );
    }

    #[test]
    fn test_anthropic_system_cache_control_preserved() {
        use crate::universal::message::{CacheControl, CacheControlType, TextContentPart};

        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-haiku-4-5".to_string()),
            messages: vec![
                Message::System {
                    content: UserContent::Array(vec![UserContentPart::Text(TextContentPart {
                        text: "You are a presenter.".to_string(),
                        encrypted_content: None,
                        cache_control: Some(CacheControl {
                            cache_control_type: CacheControlType::Ephemeral,
                            ttl: None,
                        }),
                        provider_options: None,
                    })]),
                },
                Message::User {
                    content: UserContent::String("say ok".to_string()),
                },
            ],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(8)),
                ..Default::default()
            },
        };

        let out = adapter.request_from_universal(&req).unwrap();
        let parsed: CreateMessageParams = serde_json::from_value(out).unwrap();
        let blocks = match parsed.system.expect("system field present") {
            System::RequestTextBlockArray(blocks) => blocks,
            System::PurpleString(s) => {
                panic!("system must be a text-block array to carry cache_control, got: {s}")
            }
        };
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "You are a presenter.");
        assert!(
            blocks[0].cache_control.is_some(),
            "cache_control must be forwarded on the system block"
        );
    }

    #[test]
    fn test_anthropic_system_without_cache_control_stays_string() {
        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-haiku-4-5".to_string()),
            messages: vec![
                Message::System {
                    content: UserContent::String("You are a presenter.".to_string()),
                },
                Message::User {
                    content: UserContent::String("say ok".to_string()),
                },
            ],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(8)),
                ..Default::default()
            },
        };

        let out = adapter.request_from_universal(&req).unwrap();
        let parsed: CreateMessageParams = serde_json::from_value(out).unwrap();
        assert_eq!(
            parsed.system,
            Some(System::PurpleString("You are a presenter.".to_string()))
        );
    }

    #[test]
    fn test_anthropic_apply_defaults() {
        let adapter = AnthropicAdapter;
        let mut req = UniversalRequest {
            model: Some("claude-3-5-sonnet-20241022".to_string()),
            messages: vec![],
            params: UniversalParams::default(),
        };

        assert!(req.params.token_budget.is_none());
        adapter.apply_defaults(&mut req);
        assert_eq!(
            req.params.token_budget,
            Some(TokenBudget::OutputTokens(DEFAULT_MAX_TOKENS))
        );
    }

    #[test]
    fn test_anthropic_preserves_existing_max_tokens() {
        let adapter = AnthropicAdapter;
        let mut req = UniversalRequest {
            model: Some("claude-3-5-sonnet-20241022".to_string()),
            messages: vec![],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(8192)),
                ..Default::default()
            },
        };

        adapter.apply_defaults(&mut req);
        assert_eq!(
            req.params.token_budget,
            Some(TokenBudget::OutputTokens(8192))
        );
    }

    #[test]
    fn test_anthropic_rejects_non_leading_system_message() {
        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-3-5-sonnet-20241022".to_string()),
            messages: vec![
                Message::System {
                    content: UserContent::String("Use the initial policy.".to_string()),
                },
                Message::User {
                    content: UserContent::String("First turn.".to_string()),
                },
                Message::System {
                    content: UserContent::String("Use the updated policy.".to_string()),
                },
            ],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(1024)),
                ..Default::default()
            },
        };

        let err = adapter.request_from_universal(&req).unwrap_err();
        assert!(format!("{err}").contains("live Messages API currently rejects"));
    }

    #[test]
    fn test_anthropic_rejects_system_audio_before_system_extraction() {
        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-3-5-sonnet-20241022".to_string()),
            messages: vec![
                Message::System {
                    content: UserContent::Array(vec![UserContentPart::Audio {
                        data: "UklGRg==".to_string(),
                        format: crate::universal::AudioFormat::Wav,
                    }]),
                },
                Message::User {
                    content: UserContent::String("Hello".to_string()),
                },
            ],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(1024)),
                ..Default::default()
            },
        };

        let error = adapter.request_from_universal(&req).unwrap_err();
        assert!(error.to_string().contains("Lingua audio content"));
    }

    #[test]
    fn test_anthropic_omits_temperature_with_thinking() {
        use crate::universal::message::UserContent;
        use crate::universal::request::ReasoningConfig;

        let adapter = AnthropicAdapter;

        // Request with thinking enabled and user-specified temperature
        let req = UniversalRequest {
            model: Some("claude-sonnet-4-20250514".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                temperature: Some(0.5), // User specified, but should be omitted
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    budget_tokens: Some(2048),
                    ..Default::default()
                }),
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                ..Default::default()
            },
        };

        let result = adapter.request_from_universal(&req).unwrap();

        assert!(
            result.get("temperature").is_none(),
            "Temperature should be omitted when thinking is enabled"
        );
        assert!(
            result.get("thinking").is_some(),
            "thinking field should be present"
        );
    }

    #[test]
    fn test_anthropic_preserves_temperature_without_thinking() {
        use crate::universal::message::UserContent;

        let adapter = AnthropicAdapter;

        // Request without thinking - temperature should be preserved
        let req = UniversalRequest {
            model: Some("claude-3-5-sonnet-20241022".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                temperature: Some(0.7),
                token_budget: Some(TokenBudget::OutputTokens(1024)),
                ..Default::default()
            },
        };

        let result = adapter.request_from_universal(&req).unwrap();

        assert_eq!(
            result.get("temperature").unwrap().as_f64().unwrap(),
            0.7,
            "Temperature should be preserved when thinking is not enabled"
        );
        assert!(
            result.get("thinking").is_none(),
            "thinking field should not be present"
        );
    }

    #[test]
    fn test_anthropic_omits_enabled_thinking_with_forced_tool_choice() {
        use crate::universal::message::UserContent;
        use crate::universal::request::{ReasoningConfig, ToolChoiceMode};

        let adapter = AnthropicAdapter;

        let req = UniversalRequest {
            model: Some("claude-sonnet-4-5-20250929".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Tokyo weather".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    budget_tokens: Some(2048),
                    ..Default::default()
                }),
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Tool),
                    tool_name: Some("get_weather".to_string()),
                }),
                ..Default::default()
            },
        };

        let result = adapter.request_from_universal(&req).unwrap();
        let parsed: CreateMessageParams = serde_json::from_value(result).unwrap();

        assert!(parsed.tool_choice.is_some());
        assert!(
            parsed.thinking.is_none(),
            "Enabled thinking should be omitted when tool_choice forces tool use"
        );
    }

    #[test]
    fn test_anthropic_preserves_enabled_thinking_with_auto_tool_choice() {
        use crate::universal::message::UserContent;
        use crate::universal::request::{ReasoningConfig, ToolChoiceMode};

        let adapter = AnthropicAdapter;

        let req = UniversalRequest {
            model: Some("claude-sonnet-4-5-20250929".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Tokyo weather".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    budget_tokens: Some(2048),
                    ..Default::default()
                }),
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Auto),
                    tool_name: None,
                }),
                ..Default::default()
            },
        };

        let result = adapter.request_from_universal(&req).unwrap();
        let parsed: CreateMessageParams = serde_json::from_value(result).unwrap();

        assert!(parsed.tool_choice.is_some());
        assert!(
            parsed.thinking.is_some(),
            "Enabled thinking should be preserved when tool_choice is not forced"
        );
    }

    #[test]
    fn test_anthropic_preserves_disabled_thinking_with_forced_tool_choice() {
        use crate::universal::message::UserContent;
        use crate::universal::request::{ReasoningConfig, ToolChoiceMode};

        let adapter = AnthropicAdapter;

        let req = UniversalRequest {
            model: Some("claude-sonnet-4-5-20250929".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Tokyo weather".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                reasoning: Some(ReasoningConfig {
                    enabled: Some(false),
                    ..Default::default()
                }),
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Tool),
                    tool_name: Some("get_weather".to_string()),
                }),
                ..Default::default()
            },
        };

        let result = adapter.request_from_universal(&req).unwrap();
        let parsed: CreateMessageParams = serde_json::from_value(result).unwrap();

        assert!(parsed.tool_choice.is_some());
        assert_eq!(
            parsed.thinking.map(|thinking| thinking.thinking_type),
            Some(ThinkingType::Disabled),
            "Disabled thinking should be preserved with forced tool_choice"
        );
    }

    #[test]
    fn test_anthropic_strips_sampling_params_for_new_claude_models() {
        use crate::universal::message::UserContent;

        let adapter = AnthropicAdapter;

        for model in [
            "claude-haiku-5-5",
            "claude-haiku-5.5",
            "us.anthropic.claude-haiku-5-5-v1:0",
            "publishers/anthropic/models/claude-haiku-5-5",
            "claude-future-6",
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-opus-4-10",
            "claude-opus-5",
            "claude-opus-5-0",
            "claude-opus-5.0",
        ] {
            let req = UniversalRequest {
                model: Some(model.to_string()),
                messages: vec![Message::User {
                    content: UserContent::String("Hello".to_string()),
                }],
                params: UniversalParams {
                    temperature: Some(0.7),
                    top_p: Some(0.9),
                    top_k: Some(40),
                    token_budget: Some(TokenBudget::OutputTokens(1024)),
                    ..Default::default()
                },
            };

            let result: CreateMessageParams =
                serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

            assert!(
                result.temperature.is_none(),
                "Temperature should be stripped for {model}"
            );
            assert!(
                result.top_p.is_none(),
                "top_p should be stripped for {model}"
            );
            assert!(
                result.top_k.is_none(),
                "top_k should be stripped for {model}"
            );
            assert_eq!(result.model, model);
            assert_eq!(result.max_tokens, 1024);
        }
    }

    #[test]
    fn test_anthropic_opus_4_7_uses_adaptive_thinking_with_effort() {
        use crate::universal::message::UserContent;
        use crate::universal::request::ReasoningConfig;

        let adapter = AnthropicAdapter;

        let req = UniversalRequest {
            model: Some("claude-opus-4-7".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("What is 2+2?".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(ReasoningEffort::Medium),
                    canonical: Some(ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        let thinking = result.thinking.expect("thinking should be present");
        assert_eq!(thinking.thinking_type, ThinkingType::Adaptive);
        assert_eq!(thinking.budget_tokens, None);

        let output_config = result
            .output_config
            .expect("output_config should be present");
        assert_eq!(output_config.effort, Some(EffortLevel::Medium));
    }

    #[test]
    fn test_anthropic_opus_5_uses_adaptive_thinking_with_max_effort() {
        use crate::universal::message::UserContent;
        use crate::universal::request::ReasoningConfig;

        let req = UniversalRequest {
            model: Some("claude-opus-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("What is 2+2?".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(ReasoningEffort::Max),
                    canonical: Some(ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                token_budget: Some(TokenBudget::OutputTokens(65536)),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(AnthropicAdapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(
            result.thinking.map(|thinking| thinking.thinking_type),
            Some(ThinkingType::Adaptive)
        );
        assert_eq!(
            result.output_config.and_then(|config| config.effort),
            Some(EffortLevel::Max)
        );
    }

    #[test]
    fn test_anthropic_opus_5_omits_thinking_when_universal_reasoning_is_unspecified() {
        use crate::universal::message::UserContent;

        let req = UniversalRequest {
            model: Some("claude-opus-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("What is 2+2?".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(AnthropicAdapter.request_from_universal(&req).unwrap()).unwrap();

        assert!(result.thinking.is_none());
        assert!(result.output_config.is_none());
    }

    #[test]
    fn test_anthropic_opus_5_allows_disabled_thinking_through_high_effort() {
        use crate::universal::message::UserContent;
        use crate::universal::request::ReasoningConfig;

        let req = UniversalRequest {
            model: Some("claude-opus-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("What is 2+2?".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(ReasoningConfig {
                    enabled: Some(false),
                    effort: Some(ReasoningEffort::High),
                    canonical: Some(ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(AnthropicAdapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(
            result.thinking.map(|thinking| thinking.thinking_type),
            Some(ThinkingType::Disabled)
        );
        assert_eq!(
            result.output_config.and_then(|config| config.effort),
            Some(EffortLevel::High)
        );
    }

    #[test]
    fn test_anthropic_opus_5_rejects_disabled_thinking_above_high_effort() {
        use crate::universal::message::UserContent;
        use crate::universal::request::ReasoningConfig;

        for effort in [ReasoningEffort::Xhigh, ReasoningEffort::Max] {
            let req = UniversalRequest {
                model: Some("claude-opus-5".to_string()),
                messages: vec![Message::User {
                    content: UserContent::String("What is 2+2?".to_string()),
                }],
                params: UniversalParams {
                    reasoning: Some(ReasoningConfig {
                        enabled: Some(false),
                        effort: Some(effort),
                        canonical: Some(ReasoningCanonical::Effort),
                        ..Default::default()
                    }),
                    token_budget: Some(TokenBudget::OutputTokens(65536)),
                    ..Default::default()
                },
            };

            let error = AnthropicAdapter.request_from_universal(&req).unwrap_err();
            assert!(
                error.to_string().contains(
                    "Claude Opus 5 does not support disabled thinking with xhigh or max effort"
                ),
                "unexpected error for {effort}: {error}"
            );
        }
    }

    #[test]
    fn test_anthropic_emits_disabled_thinking_for_effort_none() {
        use crate::universal::message::UserContent;
        use crate::universal::request::ReasoningConfig;

        // These models think by default when `thinking` is omitted, so a cross-provider
        // `reasoning_effort: "none"` (universal ReasoningEffort::None) must be translated
        // to `thinking: {type: "disabled"}` rather than dropped.
        for model in ["claude-sonnet-5", "claude-opus-4-7", "claude-opus-4-8"] {
            let adapter = AnthropicAdapter;

            let req = UniversalRequest {
                model: Some(model.to_string()),
                messages: vec![Message::User {
                    content: UserContent::String("What is 2+2?".to_string()),
                }],
                params: UniversalParams {
                    reasoning: Some(ReasoningConfig {
                        effort: Some(ReasoningEffort::None),
                        canonical: Some(ReasoningCanonical::Effort),
                        ..Default::default()
                    }),
                    token_budget: Some(TokenBudget::OutputTokens(4096)),
                    ..Default::default()
                },
            };

            let result: CreateMessageParams =
                serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

            let thinking = result.thinking.expect("thinking should be disabled");
            assert_eq!(
                thinking.thinking_type,
                ThinkingType::Disabled,
                "{model} should emit disabled thinking for effort=none"
            );
            assert!(
                result
                    .output_config
                    .as_ref()
                    .and_then(|c| c.effort.clone())
                    .is_none(),
                "{model} should not set output_config.effort for effort=none"
            );
        }
    }

    #[test]
    fn test_anthropic_cross_provider_reasoning_effort_none_emits_disabled() {
        use crate::processing::adapters::ProviderAdapter;
        use crate::providers::openai::adapter::OpenAIAdapter;

        // OpenAI `reasoning_effort: "none"` flowing into a Sonnet 5 / Opus 4.7+ target
        // must arrive as `thinking: {type: "disabled"}` so thinking doesn't run by default.
        for model in ["claude-sonnet-5", "claude-opus-4-7", "claude-opus-4-8"] {
            let openai_adapter = OpenAIAdapter;
            let anthropic_adapter = AnthropicAdapter;

            let openai_payload = json!({
                "model": "gpt-5",
                "messages": [{"role": "user", "content": "What is 2+2?"}],
                "reasoning_effort": "none"
            });

            let mut universal = openai_adapter.request_to_universal(openai_payload).unwrap();
            universal.model = Some(model.to_string());

            let anthropic_payload = anthropic_adapter
                .request_from_universal(&universal)
                .unwrap();
            let result: CreateMessageParams = serde_json::from_value(anthropic_payload).unwrap();
            let thinking = result
                .thinking
                .expect("thinking should be emitted for reasoning_effort none");
            assert_eq!(
                thinking.thinking_type,
                ThinkingType::Disabled,
                "{model}: reasoning_effort=none must produce thinking.type=disabled"
            );
        }
    }

    #[test]
    fn test_anthropic_omits_thinking_for_effort_none_on_fable_5() {
        use crate::processing::adapters::ProviderAdapter;
        use crate::providers::openai::adapter::OpenAIAdapter;

        // Fable 5 keeps adaptive thinking always on and rejects `thinking: {type: "disabled"}`,
        // so a cross-provider `reasoning_effort: "none"` must omit `thinking` rather than emit
        // disabled (verified live: claude-fable-5 returns 400 for thinking.type=disabled).
        let openai_adapter = OpenAIAdapter;
        let anthropic_adapter = AnthropicAdapter;

        let openai_payload = json!({
            "model": "gpt-5",
            "messages": [{"role": "user", "content": "What is 2+2?"}],
            "reasoning_effort": "none"
        });

        let mut universal = openai_adapter.request_to_universal(openai_payload).unwrap();
        universal.model = Some("claude-fable-5".to_string());

        let anthropic_payload = anthropic_adapter
            .request_from_universal(&universal)
            .unwrap();
        let result: CreateMessageParams = serde_json::from_value(anthropic_payload).unwrap();
        assert!(
            result.thinking.is_none(),
            "Fable 5 must omit thinking (not disabled) for reasoning_effort none"
        );
    }

    #[test]
    fn test_anthropic_preserves_raw_output_config_effort_for_sonnet_5() {
        // Same-provider Anthropic round-trip: a raw `output_config.effort` of "xhigh"
        // must survive verbatim and not collapse to "max" through the universal enum.
        for (model, effort) in [
            ("claude-sonnet-5", "xhigh"),
            ("claude-sonnet-5", "max"),
            ("claude-opus-4-7", "xhigh"),
        ] {
            let adapter = AnthropicAdapter;
            let payload = json!({
                "model": model,
                "max_tokens": 4096,
                "messages": [{"role": "user", "content": "What is 2+2?"}],
                "output_config": {"effort": effort}
            });

            let universal = adapter.request_to_universal(payload).unwrap();
            let result: CreateMessageParams =
                serde_json::from_value(adapter.request_from_universal(&universal).unwrap())
                    .unwrap();

            let output_config = result
                .output_config
                .expect("output_config should be present");
            let expected_effort: EffortLevel = serde_json::from_value(json!(effort)).unwrap();
            assert_eq!(
                output_config.effort,
                Some(expected_effort),
                "{model}: output_config.effort should round-trip {effort}"
            );
        }
    }

    #[test]
    fn test_anthropic_preserves_adaptive_thinking_display_round_trip() {
        // Same-provider Anthropic round-trip: an explicit `thinking.display` must survive
        // the adaptive-thinking rebuild.
        for (model, display) in [
            ("claude-sonnet-5", Some("summarized")),
            ("claude-opus-5", Some("summarized")),
            ("claude-opus-4-7", Some("omitted")),
            ("claude-sonnet-5", None),
        ] {
            let adapter = AnthropicAdapter;
            let mut thinking = json!({"type": "adaptive"});
            if let Some(display) = display {
                thinking["display"] = json!(display);
            }
            let payload = json!({
                "model": model,
                "max_tokens": 4096,
                "messages": [{"role": "user", "content": "What is 2+2?"}],
                "thinking": thinking
            });

            let universal = adapter.request_to_universal(payload).unwrap();
            let result: CreateMessageParams =
                serde_json::from_value(adapter.request_from_universal(&universal).unwrap())
                    .unwrap();

            let thinking = result.thinking.expect("thinking should be present");
            assert_eq!(thinking.thinking_type, ThinkingType::Adaptive);
            let expected_display: Option<ThinkingDisplayMode> =
                display.map(|d| serde_json::from_value(json!(d)).unwrap());
            assert_eq!(
                thinking.display, expected_display,
                "{model}: thinking.display should round-trip {display:?}"
            );
        }
    }

    #[test]
    fn test_anthropic_opus_5_preserves_disabled_thinking_with_effort_round_trip() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "model": "claude-opus-5",
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "What is 2+2?"}],
            "thinking": {"type": "disabled"},
            "output_config": {"effort": "high"}
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let reasoning = universal
            .params
            .reasoning
            .as_ref()
            .expect("reasoning should be present");
        assert_eq!(reasoning.enabled, Some(false));
        assert_eq!(reasoning.effort, Some(ReasoningEffort::High));
        assert_eq!(reasoning.canonical, Some(ReasoningCanonical::Effort));

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&universal).unwrap()).unwrap();
        assert_eq!(
            result.thinking.map(|thinking| thinking.thinking_type),
            Some(ThinkingType::Disabled)
        );
        assert_eq!(
            result.output_config.and_then(|config| config.effort),
            Some(EffortLevel::High)
        );
    }

    #[test]
    fn test_anthropic_cross_provider_reasoning_effort_xhigh_not_collapsed_to_max() {
        use crate::processing::adapters::ProviderAdapter;
        use crate::providers::openai::adapter::OpenAIAdapter;

        // OpenAI `reasoning_effort: "xhigh"` flowing into Sonnet 5 must map to `xhigh`,
        // not collapse to `max`.
        let openai_adapter = OpenAIAdapter;
        let anthropic_adapter = AnthropicAdapter;

        let openai_payload = json!({
            "model": "gpt-5",
            "messages": [{"role": "user", "content": "What is 2+2?"}],
            "reasoning_effort": "xhigh"
        });

        let mut universal = openai_adapter.request_to_universal(openai_payload).unwrap();
        universal.model = Some("claude-sonnet-5".to_string());

        let anthropic_payload = anthropic_adapter
            .request_from_universal(&universal)
            .unwrap();
        let result: CreateMessageParams = serde_json::from_value(anthropic_payload).unwrap();
        let output_config = result
            .output_config
            .expect("output_config should be present");
        assert_eq!(
            output_config.effort,
            Some(EffortLevel::Xhigh),
            "reasoning_effort=xhigh must map to output_config.effort=xhigh, not max"
        );
    }

    #[test]
    fn test_anthropic_drops_effort_for_forced_tool_choice_on_sonnet_5() {
        use crate::universal::message::UserContent;
        use crate::universal::request::{ReasoningConfig, ToolChoiceConfig, ToolChoiceMode};

        // Forced tool_choice is incompatible with active thinking. The adapter drops the
        // `thinking` object in that case; output_config.effort must also be dropped so the
        // request does not request reasoning the guard just disabled.
        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-sonnet-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Use calc with x=2".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(ReasoningEffort::High),
                    canonical: Some(ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Tool),
                    tool_name: Some("calc".to_string()),
                }),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        // thinking is dropped by the forced-tool guard
        assert!(
            result.thinking.is_none(),
            "thinking should be dropped for forced tool_choice"
        );
        // effort is dropped too
        let effort = result
            .output_config
            .as_ref()
            .and_then(|c| c.effort.as_ref().map(|e| serde_json::to_value(e).unwrap()));
        assert!(
            effort.is_none(),
            "output_config.effort should be dropped for forced tool_choice, got {effort:?}"
        );
        // tool_choice is still emitted
        assert!(
            result.tool_choice.is_some(),
            "tool_choice should be emitted"
        );
    }

    #[test]
    fn test_anthropic_drops_effort_and_thinking_for_any_tool_choice_on_sonnet_5() {
        use crate::universal::message::UserContent;
        use crate::universal::request::{ReasoningConfig, ToolChoiceConfig, ToolChoiceMode};

        // tool_choice {"type":"any"} (universal Required) also forces tool use, so it is
        // incompatible with active thinking just like {"type":"tool"}. Effort and thinking
        // must both be dropped; otherwise the emitted thinking object 400s on Sonnet 5.
        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-sonnet-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Use calc with x=2".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(ReasoningEffort::High),
                    canonical: Some(ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Required),
                    tool_name: None,
                }),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert!(
            result.thinking.is_none(),
            "thinking should be dropped for tool_choice any/required"
        );
        assert!(
            result
                .output_config
                .as_ref()
                .and_then(|c| c.effort.as_ref())
                .is_none(),
            "output_config.effort should be dropped for tool_choice any/required"
        );
        // tool_choice round-trips back to {"type":"any"}
        let tc: ToolChoice = serde_json::from_value(
            serde_json::to_value(result.tool_choice.as_ref().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(tc.tool_choice_type, ToolChoiceType::Any);
    }

    #[test]
    fn test_anthropic_drops_enabled_thinking_for_any_tool_choice_legacy() {
        use crate::universal::message::UserContent;
        use crate::universal::request::{ReasoningConfig, ToolChoiceConfig, ToolChoiceMode};

        // On a legacy non-adaptive model, tool_choice any/required with enabled thinking would
        // emit thinking.type=enabled and 400 ("Thinking may not be enabled when tool_choice
        // forces tool use"). The forced-tool guard must drop it.
        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-sonnet-4-5-20250929".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Use calc with x=2".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    budget_tokens: Some(2048),
                    ..Default::default()
                }),
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Required),
                    tool_name: None,
                }),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert!(
            result.thinking.is_none(),
            "thinking should be dropped for tool_choice any/required + enabled thinking"
        );
    }

    #[test]
    fn test_anthropic_preserves_effort_when_tool_choice_not_forced() {
        use crate::universal::message::UserContent;
        use crate::universal::request::{ReasoningConfig, ToolChoiceConfig, ToolChoiceMode};

        // Auto tool_choice is not forced, so effort and adaptive thinking are preserved.
        let adapter = AnthropicAdapter;
        let req = UniversalRequest {
            model: Some("claude-sonnet-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Use calc with x=2".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(ReasoningEffort::High),
                    canonical: Some(ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Auto),
                    tool_name: None,
                }),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        let thinking = result.thinking.expect("thinking should be present");
        assert_eq!(thinking.thinking_type, ThinkingType::Adaptive);
        let output_config = result
            .output_config
            .expect("output_config should be present");
        assert_eq!(output_config.effort, Some(EffortLevel::High));
    }

    #[test]
    fn test_anthropic_drops_raw_effort_for_forced_tool_choice_round_trip() {
        // Same-provider Anthropic round-trip: raw output_config.effort must be dropped when
        // tool_choice is forced, while an attached format is retained.
        let adapter = AnthropicAdapter;
        let payload = json!({
            "model": "claude-sonnet-5",
            "max_tokens": 2048,
            "tool_choice": {"type": "tool", "name": "calc"},
            "tools": [{"name": "calc", "description": "calc", "input_schema": {"type": "object", "properties": {"x": {"type": "number"}}, "required": ["x"]}}],
            "output_config": {
                "effort": "xhigh",
                "format": {"type": "json_schema", "schema": {"type": "object", "properties": {}, "additionalProperties": false}}
            },
            "messages": [{"role": "user", "content": "Use calc x=2"}]
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&universal).unwrap()).unwrap();

        assert!(
            result.thinking.is_none(),
            "thinking should be dropped for forced tool_choice"
        );
        let output_config = result
            .output_config
            .expect("output_config should be present");
        assert!(
            output_config.effort.is_none(),
            "raw output_config.effort should be dropped for forced tool_choice"
        );
        assert!(
            output_config.format.is_some(),
            "output_config.format should be retained for forced tool_choice"
        );
    }

    #[test]
    fn test_anthropic_opus_4_8_uses_adaptive_thinking_with_budget() {
        use crate::universal::message::UserContent;
        use crate::universal::request::ReasoningConfig;

        let adapter = AnthropicAdapter;

        let req = UniversalRequest {
            model: Some("claude-opus-4-8".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("What is 2+2?".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    budget_tokens: Some(2048),
                    canonical: Some(ReasoningCanonical::BudgetTokens),
                    ..Default::default()
                }),
                token_budget: Some(TokenBudget::OutputTokens(4096)),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        let thinking = result.thinking.expect("thinking should be present");
        assert_eq!(thinking.thinking_type, ThinkingType::Adaptive);
        assert_eq!(thinking.budget_tokens, None);

        let output_config = result
            .output_config
            .expect("output_config should be present");
        assert_eq!(output_config.effort, Some(EffortLevel::Medium));
    }

    #[test]
    fn test_anthropic_opus_4_7_normalizes_legacy_enabled_thinking() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "model": "claude-opus-4-7",
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "What is 2+2?"}],
            "thinking": {
                "type": "enabled",
                "budget_tokens": 2048
            }
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        assert!(universal.params.reasoning.as_ref().is_some_and(|r| {
            r.enabled == Some(true)
                && r.canonical == Some(ReasoningCanonical::BudgetTokens)
                && r.budget_tokens == Some(2048)
        }));

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&universal).unwrap()).unwrap();

        let thinking = result.thinking.expect("thinking should be present");
        assert_eq!(thinking.thinking_type, ThinkingType::Adaptive);
        assert_eq!(thinking.budget_tokens, None);

        let output_config = result
            .output_config
            .expect("output_config should be present");
        assert_eq!(output_config.effort, Some(EffortLevel::Medium));
    }

    #[test]
    fn test_anthropic_strips_sampling_params_for_opus_4_7_bedrock() {
        use crate::universal::message::UserContent;

        let adapter = AnthropicAdapter;

        let req = UniversalRequest {
            model: Some("us.anthropic.claude-opus-4-7-v1:0".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                temperature: Some(0.5),
                top_p: Some(0.8),
                top_k: Some(32),
                token_budget: Some(TokenBudget::OutputTokens(1024)),
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert!(
            result.temperature.is_none(),
            "Temperature should be stripped for Bedrock-style Opus 4.7 model id"
        );
        assert!(
            result.top_p.is_none(),
            "top_p should be stripped for Bedrock-style Opus 4.7 model id"
        );
        assert!(
            result.top_k.is_none(),
            "top_k should be stripped for Bedrock-style Opus 4.7 model id"
        );
    }

    #[test]
    fn test_anthropic_strips_sampling_params_from_extras_for_haiku_5_5() {
        use crate::capabilities::ProviderFormat;
        use crate::universal::message::UserContent;
        use std::collections::HashMap;

        let adapter = AnthropicAdapter;

        // Put sampling params in the Anthropic extras map (e.g. from passthrough path)
        let mut extras_map: HashMap<ProviderFormat, Map<String, Value>> = HashMap::new();
        let mut anthropic_extras = Map::new();
        anthropic_extras.insert("temperature".into(), json!(0.3));
        anthropic_extras.insert("top_p".into(), json!(0.8));
        anthropic_extras.insert("top_k".into(), json!(32));
        extras_map.insert(ProviderFormat::Anthropic, anthropic_extras);

        let req = UniversalRequest {
            model: Some("claude-haiku-5-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(1024)),
                extras: extras_map,
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert!(
            result.temperature.is_none(),
            "Temperature should be stripped even when sourced from extras for Haiku 5.5"
        );
        assert!(
            result.top_p.is_none(),
            "top_p should be stripped even when sourced from extras for Haiku 5.5"
        );
        assert!(
            result.top_k.is_none(),
            "top_k should be stripped even when sourced from extras for Haiku 5.5"
        );
    }

    #[test]
    fn test_anthropic_strips_temperature_for_fable() {
        use crate::capabilities::ProviderFormat;
        use crate::universal::message::UserContent;
        use std::collections::HashMap;

        let adapter = AnthropicAdapter;
        let mut extras_map: HashMap<ProviderFormat, Map<String, Value>> = HashMap::new();
        let mut anthropic_extras = Map::new();
        anthropic_extras.insert("temperature".into(), json!(0.3));
        extras_map.insert(ProviderFormat::Anthropic, anthropic_extras);

        let req = UniversalRequest {
            model: Some("claude-fable-5".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                temperature: Some(0.7),
                top_p: Some(0.9),
                top_k: Some(40),
                token_budget: Some(TokenBudget::OutputTokens(1024)),
                extras: extras_map,
                ..Default::default()
            },
        };

        let result: CreateMessageParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert!(
            result.temperature.is_none(),
            "temperature should be stripped for Fable, including extras"
        );
        assert!(result.top_p.is_none(), "top_p should be stripped for Fable");
        assert!(result.top_k.is_none(), "top_k should be stripped for Fable");
    }

    #[test]
    fn test_anthropic_preserves_sampling_params_for_non_fixed_sampling_opus() {
        use crate::universal::message::UserContent;

        let adapter = AnthropicAdapter;

        for model in [
            "claude-opus-4-20250514",
            "claude-opus-4-6",
            "claude-opus-4-5-20250514",
            "claude-sonnet-4-5-20250929",
            "claude-3-5-sonnet-20241022",
        ] {
            let req = UniversalRequest {
                model: Some(model.to_string()),
                messages: vec![Message::User {
                    content: UserContent::String("Hello".to_string()),
                }],
                params: UniversalParams {
                    temperature: Some(0.7),
                    top_p: Some(0.9),
                    top_k: Some(40),
                    token_budget: Some(TokenBudget::OutputTokens(1024)),
                    ..Default::default()
                },
            };

            let result: CreateMessageParams =
                serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

            assert_eq!(
                result.temperature,
                Some(0.7),
                "{} should preserve temperature",
                model
            );
            assert_eq!(result.top_p, Some(0.9), "{} should preserve top_p", model);
            assert_eq!(result.top_k, Some(40), "{} should preserve top_k", model);
        }
    }

    #[test]
    fn test_anthropic_output_format_roundtrip() {
        let adapter = AnthropicAdapter;

        // Anthropic request with output_format (structured outputs)
        let payload = json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "Extract: John is 25."}],
            "output_format": {
                "type": "json_schema",
                "schema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "age": { "type": "number" }
                    },
                    "required": ["name", "age"],
                    "additionalProperties": false
                }
            }
        });

        // Parse to universal
        let universal = adapter.request_to_universal(payload.clone()).unwrap();

        // Verify response_format is parsed
        assert!(
            universal.params.response_format.is_some(),
            "response_format should be parsed from output_format"
        );

        let reconstructed = adapter.request_from_universal(&universal).unwrap();

        assert!(
            reconstructed.get("output_config").is_some(),
            "output_config should be present in reconstructed request"
        );
        let output_config = reconstructed.get("output_config").unwrap();
        let format = output_config.get("format").unwrap();
        assert_eq!(format.get("type").unwrap(), "json_schema");
        assert!(format.get("schema").is_some());
        assert!(
            reconstructed.get("output_format").is_none(),
            "legacy output_format should not be present"
        );
    }

    #[test]
    fn test_anthropic_cross_provider_output_format() {
        use crate::processing::adapters::ProviderAdapter;
        use crate::providers::openai::adapter::OpenAIAdapter;
        use crate::universal::request::ResponseFormatType;

        let openai_adapter = OpenAIAdapter;
        let anthropic_adapter = AnthropicAdapter;

        // OpenAI request with response_format
        let openai_payload = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "Extract: John is 25."}],
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "person_info",
                    "schema": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "age": { "type": "number" }
                        },
                        "required": ["name", "age"]
                    },
                    "strict": true
                }
            }
        });

        // Parse OpenAI to universal
        let universal = openai_adapter.request_to_universal(openai_payload).unwrap();
        assert!(universal.params.response_format.is_some());
        assert_eq!(
            universal
                .params
                .response_format
                .as_ref()
                .unwrap()
                .format_type,
            Some(ResponseFormatType::JsonSchema)
        );

        // Convert to Anthropic
        let mut universal_for_anthropic = universal;
        universal_for_anthropic.model = Some("claude-sonnet-4-5-20250929".to_string());
        anthropic_adapter.apply_defaults(&mut universal_for_anthropic);

        let anthropic_request = anthropic_adapter
            .request_from_universal(&universal_for_anthropic)
            .unwrap();

        // Verify Anthropic output_config.format structure (GA API)
        let output_config = anthropic_request.get("output_config").unwrap();
        let format = output_config.get("format").unwrap();
        assert_eq!(format.get("type").unwrap(), "json_schema");
        assert!(format.get("schema").is_some());
        // Name should NOT be included (Anthropic doesn't support it)
        assert!(format.get("name").is_none());
        // strict is NOT supported in Anthropic (it's for tools only)
        assert!(format.get("strict").is_none());
        // Anthropic format doesn't have nested json_schema wrapper
        assert!(format.get("json_schema").is_none());
        // Legacy output_format should NOT be present
        assert!(anthropic_request.get("output_format").is_none());
    }

    #[test]
    fn test_anthropic_json_object_uses_tool_shim() {
        use crate::providers::openai::adapter::OpenAIAdapter;

        let openai_adapter = OpenAIAdapter;
        let anthropic_adapter = AnthropicAdapter;

        let openai_payload = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "Return JSON"}],
            "response_format": { "type": "json_object" }
        });

        let mut universal = openai_adapter.request_to_universal(openai_payload).unwrap();
        universal.model = Some("claude-sonnet-4-5-20250929".to_string());
        anthropic_adapter.apply_defaults(&mut universal);

        let anthropic_request = anthropic_adapter
            .request_from_universal(&universal)
            .unwrap();
        let request_view: ShimAnthropicRequestView = serde_json::from_value(anthropic_request)
            .expect("shim request should deserialize into typed view");
        let tools = request_view.tools.expect("tools should be present");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, JSON_OBJECT_SHIM_TOOL_NAME);
        assert_eq!(
            tools[0].description.as_deref(),
            Some(JSON_OBJECT_SHIM_TOOL_DESCRIPTION)
        );
        assert_eq!(tools[0].input_schema.schema_type, "object");

        let tool_choice = request_view
            .tool_choice
            .expect("tool_choice should be present");
        assert_eq!(tool_choice.choice_type, "tool");
        assert_eq!(
            tool_choice.name.as_deref(),
            Some(JSON_OBJECT_SHIM_TOOL_NAME)
        );

        assert!(
            request_view
                .output_config
                .as_ref()
                .and_then(|oc| oc.format.as_ref())
                .is_none(),
            "output_config.format should be omitted for json_object shim"
        );
    }

    #[test]
    fn responses_namespace_duplicate_local_tool_names_are_rejected_for_anthropic() {
        use crate::processing::adapters::ProviderAdapter;
        use crate::providers::openai::responses_adapter::ResponsesAdapter;

        let responses_adapter = ResponsesAdapter;
        let anthropic_adapter = AnthropicAdapter;
        let responses_payload = json!({
            "model": "gpt-5-nano",
            "input": [{"role": "user", "content": "Search both systems."}],
            "tools": [
                {
                    "type": "namespace",
                    "name": "crm",
                    "description": "CRM tools.",
                    "tools": [{
                        "type": "function",
                        "name": "lookup",
                        "description": "Look up CRM records.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "customer_id": {"type": "string"}
                            },
                            "required": ["customer_id"]
                        },
                        "defer_loading": true
                    }]
                },
                {
                    "type": "namespace",
                    "name": "erp",
                    "description": "ERP tools.",
                    "tools": [{
                        "type": "function",
                        "name": "lookup",
                        "description": "Look up ERP records.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "order_id": {"type": "string"}
                            },
                            "required": ["order_id"]
                        },
                        "defer_loading": true
                    }]
                },
                {"type": "tool_search"}
            ]
        });

        let mut universal = responses_adapter
            .request_to_universal(responses_payload)
            .expect("Responses request should convert to universal");
        universal.model = Some("claude-sonnet-4-5-20250929".to_string());
        anthropic_adapter.apply_defaults(&mut universal);

        let err = anthropic_adapter
            .request_from_universal(&universal)
            .unwrap_err();
        match err {
            TransformError::FromUniversalFailed(reason) => {
                assert!(reason.contains("duplicate local tool name 'lookup'"));
                assert!(reason.contains("'crm'"));
                assert!(reason.contains("'erp'"));
                assert!(reason.contains("Anthropic tools"));
            }
            other => panic!("expected unsupported namespace duplicate mapping, got {other:?}"),
        }
    }

    #[test]
    fn responses_namespace_and_top_level_duplicate_local_tool_names_are_rejected_for_anthropic() {
        use crate::processing::adapters::ProviderAdapter;
        use crate::providers::openai::responses_adapter::ResponsesAdapter;

        let responses_adapter = ResponsesAdapter;
        let anthropic_adapter = AnthropicAdapter;
        let responses_payload = json!({
            "model": "gpt-5-nano",
            "input": [{"role": "user", "content": "Search both systems."}],
            "tools": [
                {
                    "type": "function",
                    "name": "lookup",
                    "description": "Look up top-level records.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "record_id": {"type": "string"}
                        },
                        "required": ["record_id"]
                    }
                },
                {
                    "type": "namespace",
                    "name": "crm",
                    "description": "CRM tools.",
                    "tools": [{
                        "type": "function",
                        "name": "lookup",
                        "description": "Look up CRM records.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "customer_id": {"type": "string"}
                            },
                            "required": ["customer_id"]
                        },
                        "defer_loading": true
                    }]
                },
                {"type": "tool_search"}
            ]
        });

        let mut universal = responses_adapter
            .request_to_universal(responses_payload)
            .expect("Responses request should convert to universal");
        universal.model = Some("claude-sonnet-4-5-20250929".to_string());
        anthropic_adapter.apply_defaults(&mut universal);

        let err = anthropic_adapter
            .request_from_universal(&universal)
            .unwrap_err();
        match err {
            TransformError::FromUniversalFailed(reason) => {
                assert!(reason.contains("duplicate local tool name 'lookup'"));
                assert!(reason.contains("top-level tool"));
                assert!(reason.contains("namespace 'crm'"));
                assert!(reason.contains("Anthropic tools"));
            }
            other => panic!("expected unsupported duplicate mapping, got {other:?}"),
        }
    }

    #[test]
    fn test_anthropic_response_tool_shim_unwraps_to_assistant_content() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "id": "msg_test",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-5-20250929",
            "stop_reason": "tool_use",
            "content": [{
                "type": "tool_use",
                "id": "toolu_123",
                "name": JSON_OBJECT_SHIM_TOOL_NAME,
                "input": { "color": "blue" }
            }]
        });

        let universal = adapter.response_to_universal(payload).unwrap();
        assert_eq!(universal.messages.len(), 1);
        match &universal.messages[0] {
            Message::Assistant { content, .. } => match content {
                crate::universal::message::AssistantContent::String(text) => {
                    let parsed: JsonColorView = serde_json::from_str(text)
                        .expect("shim output should be valid serialized JSON object");
                    assert_eq!(parsed.color, "blue");
                }
                _ => panic!("expected assistant string content after shim unwrap"),
            },
            _ => panic!("expected assistant message"),
        }
    }

    #[test]
    fn test_anthropic_context_window_exceeded_response_maps_to_length() {
        let payload = json!({
            "id": "msg_test",
            "type": "message",
            "role": "assistant",
            "model": "claude-opus-5",
            "stop_reason": "model_context_window_exceeded",
            "content": [{"type": "text", "text": "partial response"}]
        });

        let universal = AnthropicAdapter.response_to_universal(payload).unwrap();
        assert_eq!(universal.finish_reason, Some(FinishReason::Length));
        assert_eq!(universal.finish_reasons, vec![FinishReason::Length]);
        let finish_reason = universal.finish_reason.as_ref().unwrap();
        assert_eq!(
            finish_reason.to_provider_string(ProviderFormat::ChatCompletions),
            "length"
        );
        assert_eq!(
            finish_reason.to_provider_string(ProviderFormat::Responses),
            "incomplete"
        );
    }

    #[test]
    fn test_anthropic_context_window_exceeded_stream_maps_to_length() {
        let payload = json!({
            "type": "message_delta",
            "delta": {
                "stop_reason": "model_context_window_exceeded",
                "stop_sequence": null
            },
            "usage": {"output_tokens": 64}
        });

        let chunk = AnthropicAdapter
            .stream_to_universal(payload)
            .expect("stream_to_universal should succeed")
            .expect("message_delta should emit a chunk");

        assert_eq!(
            chunk
                .choices
                .first()
                .and_then(|choice| choice.finish_reason.as_deref()),
            Some("length")
        );
    }

    #[test]
    fn test_stream_to_universal_thinking_delta_semantic_chunk() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {
                "type": "thinking_delta",
                "thinking": "chain of thought fragment"
            }
        });

        let chunk = adapter
            .stream_to_universal(payload)
            .expect("stream_to_universal should succeed")
            .expect("thinking_delta should emit a chunk");

        assert!(!chunk.is_keep_alive());
        let choice = chunk.choices.first().expect("choice must exist");
        let delta = choice.delta_view().expect("delta must exist");
        let first = delta.reasoning.first().expect("reasoning item must exist");
        assert_eq!(first.content.as_deref(), Some("chain of thought fragment"),);
    }

    #[test]
    fn test_stream_to_universal_signature_delta_semantic_chunk() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {
                "type": "signature_delta",
                "signature": "sig_abc123"
            }
        });

        let chunk = adapter
            .stream_to_universal(payload)
            .expect("stream_to_universal should succeed")
            .expect("signature_delta should emit a chunk");

        assert!(!chunk.is_keep_alive());
        let choice = chunk.choices.first().expect("choice must exist");
        let delta = choice.delta_view().expect("delta must exist");
        assert_eq!(
            delta.reasoning_signature,
            Some(UniversalReasoningSignature::Single(
                "sig_abc123".to_string()
            ))
        );
    }

    #[test]
    fn test_stream_to_universal_content_block_start_thinking_semantic_chunk() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {
                "type": "thinking",
                "thinking": "initial thought"
            }
        });

        let chunk = adapter
            .stream_to_universal(payload)
            .expect("stream_to_universal should succeed")
            .expect("thinking block start should emit a chunk");

        assert!(!chunk.is_keep_alive());
        let choice = chunk.choices.first().expect("choice must exist");
        let delta = choice.delta_view().expect("delta must exist");
        let first = delta.reasoning.first().expect("reasoning item must exist");
        assert_eq!(first.content.as_deref(), Some("initial thought"),);
    }

    #[test]
    fn test_stream_to_universal_message_stop_returns_none() {
        let adapter = AnthropicAdapter;
        let payload = json!({
            "type": "message_stop"
        });

        let result = adapter
            .stream_to_universal(payload)
            .expect("stream_to_universal should succeed");

        assert!(
            result.is_none(),
            "message_stop should return None (terminal event)"
        );
    }
}
