/*!
OpenAI Chat Completions API adapter.

This module provides the `OpenAIAdapter` for the standard Chat Completions API,
along with target-specific transformation utilities for providers like Azure,
Vertex, and Mistral.
*/

use crate::capabilities::ProviderFormat;
use crate::error::ConvertError;

use crate::processing::adapters::{
    ProviderAdapter, insert_opt_bool, insert_opt_f64, insert_opt_i64, insert_opt_value,
};
use crate::processing::transform::TransformError;
use crate::providers::openai::capabilities::{
    apply_model_transforms, clamp_reasoning_effort_for_model,
    strip_unsupported_chat_prompt_cache_breakpoints, supports_chat_input_audio,
    supports_prompt_cache_breakpoint,
};
use crate::providers::openai::convert::{
    ChatCompletionRequestMessageExt, ChatCompletionResponseMessageExt,
    messages_to_chat_completion_messages,
};
use crate::providers::openai::generated::{ServiceTier, WebSearch};
use crate::providers::openai::params::{
    OpenAIChatExtrasView, OpenAIChatLegacyPromptParams, OpenAIChatParams, OpenAICompletionPrompt,
    OpenAIReasoningEffort,
};
use crate::providers::openai::responses_adapter::parse_responses_extras;
use crate::providers::openai::tool_parsing::parse_openai_chat_tools_array;
use crate::providers::openai::{try_parse_openai, try_parse_openai_legacy_prompt};
use crate::serde_json::{self, Map, Value};
use crate::universal::convert::TryFromLLM;
use crate::universal::message::{
    AssistantContent, AssistantContentPart, Message, ToolContentPart, UserContent,
};
use crate::universal::reasoning::effort_to_budget;
use crate::universal::request::{
    ReasoningConfig, ReasoningEffort, TokenBudget, UniversalMetadataUserView,
};
use crate::universal::response::OpenAIChatUsageView;
use crate::universal::tools::{BuiltinToolProvider, UniversalTool, tools_to_openai_chat_value};
use crate::universal::{
    PLACEHOLDER_MODEL, ServedServiceTier, UniversalParams, UniversalRequest, UniversalResponse,
    UniversalStreamChoice, UniversalStreamChunk, UniversalUsage, parse_stop_sequences,
};
use serde::{Deserialize, de::IgnoredAny};
use serde_with::{DefaultOnError, serde_as};
use std::collections::BTreeMap;
use std::convert::TryInto;

const OPENAI_CHAT_MIN_MAX_COMPLETION_TOKENS: i64 = 16;

#[derive(Deserialize)]
#[serde(untagged)]
enum OpenAICompatibleServiceTier {
    OpenAI(ServiceTier),
    Extension(OpenAICompatibleServiceTierExtension),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum OpenAICompatibleServiceTierExtension {
    OnDemand,
    Standard,
}

#[serde_as]
#[derive(Deserialize)]
struct OpenAIChatStreamMetadata {
    service_tier: Option<OpenAICompatibleServiceTier>,
    #[serde_as(as = "Option<DefaultOnError>")]
    usage: Option<OpenAIChatUsageView>,
}

fn served_service_tier_from_openai_compatible(
    service_tier: OpenAICompatibleServiceTier,
) -> ServedServiceTier {
    match service_tier {
        OpenAICompatibleServiceTier::OpenAI(service_tier) => {
            served_service_tier_from_openai(service_tier)
        }
        OpenAICompatibleServiceTier::Extension(OpenAICompatibleServiceTierExtension::OnDemand) => {
            ServedServiceTier::OnDemand
        }
        OpenAICompatibleServiceTier::Extension(OpenAICompatibleServiceTierExtension::Standard) => {
            ServedServiceTier::Standard
        }
    }
}

pub(crate) fn served_service_tier_from_openai(service_tier: ServiceTier) -> ServedServiceTier {
    match service_tier {
        ServiceTier::Auto => ServedServiceTier::Auto,
        ServiceTier::Default => ServedServiceTier::Default,
        ServiceTier::Fast => ServedServiceTier::Fast,
        ServiceTier::Flex => ServedServiceTier::Flex,
        ServiceTier::Priority => ServedServiceTier::Priority,
        ServiceTier::Scale => ServedServiceTier::Scale,
    }
}

/// Adapter for OpenAI Chat Completions API.
pub struct OpenAIAdapter;

fn request_has_audio(messages: &[Message]) -> bool {
    messages.iter().any(|message| {
        matches!(
            message,
            Message::System { content } | Message::Developer { content } | Message::User { content }
                if content.has_audio()
        )
    })
}

pub(crate) fn parse_openai_chat_extras(
    extras: Option<&Map<String, Value>>,
) -> Result<OpenAIChatExtrasView, TransformError> {
    extras
        .map(|m| serde_json::from_value(Value::Object(m.clone())))
        .transpose()
        .map_err(|e| {
            TransformError::FromUniversalFailed(format!("invalid OpenAI chat extras shape: {}", e))
        })
        .map(|v: Option<OpenAIChatExtrasView>| v.unwrap_or_default())
}

fn legacy_prompt_to_user_content(
    prompt: OpenAICompletionPrompt,
) -> Result<UserContent, TransformError> {
    match prompt {
        OpenAICompletionPrompt::String(content) => Ok(UserContent::String(content)),
        OpenAICompletionPrompt::StringArray(_)
        | OpenAICompletionPrompt::TokenArray(_)
        | OpenAICompletionPrompt::TokenArrayArray(_) => Err(TransformError::ToUniversalFailed(
            "OpenAI legacy prompt compatibility only supports a single string prompt for Chat Completions".to_string(),
        )),
    }
}

fn deserialize_present<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    IgnoredAny::deserialize(deserializer)?;
    Ok(true)
}

#[derive(Default, serde::Deserialize)]
struct OpenAICompletionLegacyOnlyExtras {
    #[serde(default, deserialize_with = "deserialize_present")]
    suffix: bool,
    #[serde(default, deserialize_with = "deserialize_present")]
    best_of: bool,
    #[serde(default, deserialize_with = "deserialize_present")]
    echo: bool,
}

impl OpenAICompletionLegacyOnlyExtras {
    fn unsupported_field(&self) -> Option<&'static str> {
        if self.suffix {
            return Some("suffix");
        }
        if self.best_of {
            return Some("best_of");
        }
        if self.echo {
            return Some("echo");
        }
        None
    }
}

fn reject_legacy_prompt_only_extras(
    extras: &BTreeMap<String, Value>,
) -> Result<(), TransformError> {
    let legacy_extras: OpenAICompletionLegacyOnlyExtras =
        serde_json::from_value(Value::Object(extras.clone().into_iter().collect()))
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

    if let Some(field) = legacy_extras.unsupported_field() {
        return Err(TransformError::ToUniversalFailed(format!(
            "OpenAI legacy prompt compatibility does not support legacy completions-only parameter '{}'",
            field
        )));
    }

    Ok(())
}

fn reject_untyped_legacy_prompt_params(
    params: &OpenAIChatLegacyPromptParams,
) -> Result<(), TransformError> {
    if params.logprobs.is_some() {
        return Err(TransformError::ToUniversalFailed(
            "OpenAI legacy prompt compatibility does not support legacy completions-only parameter 'logprobs'".to_string(),
        ));
    }

    reject_legacy_prompt_only_extras(&params.extras)
}

fn is_discovery_only_response_message(msg: &Message) -> bool {
    match msg {
        Message::Assistant { content, .. } => match content {
            AssistantContent::Array(parts) => {
                !parts.is_empty()
                    && parts
                        .iter()
                        .all(|part| matches!(part, AssistantContentPart::ToolDiscoveryCall { .. }))
            }
            AssistantContent::String(_) => false,
        },
        Message::Tool { content } => content
            .iter()
            .all(|part| matches!(part, ToolContentPart::ToolDiscoveryResult(_))),
        _ => false,
    }
}

#[derive(serde::Deserialize)]
struct OpenAIChatMessagesView {
    messages: Option<Vec<ChatCompletionRequestMessageExt>>,
}

/// The full Chat Completions parser rejects unknown audio formats before
/// we can select an adapter. Inspect only user audio parts on that error path.
pub(crate) fn unsupported_input_audio_format(payload: &Value) -> Option<String> {
    use super::generated::{ChatCompletionRequestMessageRole, InputAudioFormat, PurpleType};
    use serde::de::value::{Error, StrDeserializer};

    #[derive(Deserialize)]
    struct RequestView {
        messages: Vec<MessageView>,
    }

    #[serde_as]
    #[derive(Deserialize)]
    struct MessageView {
        role: ChatCompletionRequestMessageRole,
        #[serde(default)]
        #[serde_as(as = "DefaultOnError")]
        content: Vec<PartView>,
    }

    #[derive(Deserialize)]
    struct PartView {
        #[serde(rename = "type")]
        kind: PurpleType,
        input_audio: Option<AudioView>,
    }

    #[derive(Deserialize)]
    struct AudioView {
        format: String,
    }

    let request = RequestView::deserialize(payload).ok()?;
    request
        .messages
        .into_iter()
        .filter(|message| message.role == ChatCompletionRequestMessageRole::User)
        .flat_map(|message| message.content)
        .filter(|part| part.kind == PurpleType::InputAudio)
        .filter_map(|part| part.input_audio)
        .map(|audio| audio.format)
        .find(|format| {
            InputAudioFormat::deserialize(StrDeserializer::<Error>::new(format)).is_err()
        })
}

impl ProviderAdapter for OpenAIAdapter {
    fn format(&self) -> ProviderFormat {
        ProviderFormat::ChatCompletions
    }

    fn directory_name(&self) -> &'static str {
        "chat-completions"
    }

    fn display_name(&self) -> &'static str {
        "ChatCompletions"
    }

    fn detect_request(&self, payload: &Value) -> bool {
        try_parse_openai(payload).is_ok() || try_parse_openai_legacy_prompt(payload).is_ok()
    }

    fn detect_passthrough_request(&self, payload: &Value) -> bool {
        #[derive(serde::Deserialize)]
        struct ReasoningModeView {
            reasoning_mode: Option<super::params::ChatReasoningMode>,
        }

        try_parse_openai(payload).is_ok()
            && ReasoningModeView::deserialize(payload)
                .is_ok_and(|view| view.reasoning_mode.is_none())
    }

    fn request_requires_json_response(&self, payload: &Value) -> Result<bool, TransformError> {
        #[derive(serde::Deserialize)]
        struct ResponseFormatView {
            response_format: Option<Value>,
        }

        let view: ResponseFormatView = serde_json::from_value(payload.clone())
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        let Some(response_format) = view.response_format.as_ref() else {
            return Ok(false);
        };
        let config: crate::universal::request::ResponseFormatConfig =
            (ProviderFormat::ChatCompletions, response_format).try_into()?;
        Ok(config.requires_json_response())
    }

    fn request_to_universal(&self, payload: Value) -> Result<UniversalRequest, TransformError> {
        // Parse params (messages will be parsed separately to preserve reasoning field)
        let typed_params: OpenAIChatParams = match serde_json::from_value(payload.clone()) {
            Ok(params) => params,
            Err(err) => {
                let legacy_params: OpenAIChatLegacyPromptParams =
                    serde_json::from_value(payload.clone())
                        .map_err(|_| TransformError::ToUniversalFailed(err.to_string()))?;
                if legacy_params.is_legacy_prompt_request() {
                    reject_untyped_legacy_prompt_params(&legacy_params)?;
                }
                return Err(TransformError::ToUniversalFailed(err.to_string()));
            }
        };

        let messages_view: OpenAIChatMessagesView = serde_json::from_value(payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        let messages = if let Some(provider_messages) = messages_view.messages {
            <Vec<Message> as TryFromLLM<Vec<_>>>::try_from(provider_messages)
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?
        } else if let Some(prompt) = typed_params.prompt.clone() {
            reject_legacy_prompt_only_extras(&typed_params.extras)?;
            vec![Message::User {
                content: legacy_prompt_to_user_content(prompt)?,
            }]
        } else {
            return Err(TransformError::ToUniversalFailed(
                "OpenAI: missing 'messages' field".to_string(),
            ));
        };

        // Extract max_tokens first - needed for reasoning budget computation
        let max_tokens = typed_params
            .max_tokens
            .or(typed_params.max_completion_tokens);

        // Build ReasoningConfig from all reasoning-related fields
        // Priority: reasoning_enabled: false takes precedence, then reasoning_budget, then reasoning_effort
        let reasoning = match typed_params.reasoning_mode {
            Some(super::params::ChatReasoningMode::BetweenTools)
                if typed_params.reasoning_budget.is_some() =>
            {
                return Err(TransformError::ToUniversalFailed(
                    "between_tools thinking does not support reasoning_budget".to_string(),
                ));
            }
            Some(super::params::ChatReasoningMode::BetweenTools) => Some(ReasoningConfig {
                enabled: Some(true),
                effort: typed_params.reasoning_effort.map(Into::into),
                canonical: Some(crate::universal::ReasoningCanonical::BetweenTools),
                ..Default::default()
            }),
            None => build_reasoning_config(
                typed_params.reasoning_enabled,
                typed_params.reasoning_budget,
                typed_params.reasoning_effort,
                max_tokens,
            ),
        };

        // Build canonical params from typed fields
        let canonical_metadata = typed_params.metadata.clone().or_else(|| {
            typed_params
                .safety_identifier
                .as_ref()
                .map(|s| serde_json::json!({ "user_id": s }))
        });

        let mut params = UniversalParams {
            temperature: typed_params.temperature,
            top_p: typed_params.top_p,
            top_k: None, // OpenAI doesn't support top_k
            token_budget: max_tokens.map(TokenBudget::OutputTokens),
            stop: typed_params.stop.as_ref().and_then(parse_stop_sequences),
            tools: typed_params
                .tools
                .as_ref()
                .map(parse_openai_chat_tools_array),
            tool_choice: typed_params
                .tool_choice
                .as_ref()
                .and_then(|v| (ProviderFormat::ChatCompletions, v).try_into().ok()),
            response_format: typed_params
                .response_format
                .as_ref()
                .and_then(|v| (ProviderFormat::ChatCompletions, v).try_into().ok()),
            seed: typed_params.seed,
            presence_penalty: typed_params.presence_penalty,
            frequency_penalty: typed_params.frequency_penalty,
            stream: typed_params.stream,
            // New canonical fields
            parallel_tool_calls: typed_params.parallel_tool_calls,
            reasoning,
            metadata: canonical_metadata,
            store: typed_params.store,
            conversation_reference: None,
            service_tier: typed_params.service_tier,
            prompt_cache_key: typed_params.prompt_cache_key.clone(),
            logprobs: typed_params.logprobs,
            top_logprobs: typed_params.top_logprobs,
            extras: Default::default(),
        };

        if let Some(web_search_options) = typed_params.web_search_options.as_ref() {
            let web_search: WebSearch = serde_json::from_value(web_search_options.clone())
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
            let mut config = Map::new();
            config.insert("type".into(), Value::String("web_search".to_string()));
            if let Some(user_location) = web_search.user_location {
                config.insert(
                    "user_location".into(),
                    serde_json::to_value(user_location)
                        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
                );
            }
            params
                .tools
                .get_or_insert_with(Vec::new)
                .push(UniversalTool::builtin(
                    "web_search",
                    BuiltinToolProvider::Responses,
                    "web_search",
                    Some(Value::Object(config)),
                ));
        }

        // Collect provider-specific extras for round-trip preservation
        // This includes both unknown fields (from serde flatten) and known OpenAI fields
        // that aren't part of UniversalParams
        let mut extras_map: Map<String, Value> = typed_params.extras.into_iter().collect();

        // Add OpenAI-specific known fields that aren't in UniversalParams
        if let Some(user) = typed_params.user {
            extras_map.insert("user".into(), Value::String(user));
        }
        if let Some(n) = typed_params.n {
            extras_map.insert("n".into(), Value::Number(n.into()));
        }
        if let Some(logit_bias) = typed_params.logit_bias {
            extras_map.insert("logit_bias".into(), logit_bias);
        }
        if let Some(stream_options) = typed_params.stream_options {
            extras_map.insert("stream_options".into(), stream_options);
        }
        if let Some(prediction) = typed_params.prediction {
            extras_map.insert("prediction".into(), prediction);
        }
        if let Some(web_search_options) = typed_params.web_search_options {
            extras_map.insert("web_search_options".into(), web_search_options);
        }
        if let Some(safety_identifier) = typed_params.safety_identifier {
            extras_map.insert("safety_identifier".into(), Value::String(safety_identifier));
        }
        if let Some(moderation) = typed_params.moderation {
            extras_map.insert("moderation".into(), moderation);
        }
        if !extras_map.is_empty() {
            params
                .extras
                .insert(ProviderFormat::ChatCompletions, extras_map);
        }

        // Preserve only max token alias selection from typed fields.
        // This avoids broad raw-JSON passthrough while keeping roundtrip key fidelity.
        let mut alias_extras = Map::new();
        if let Some(v) = typed_params.max_tokens {
            alias_extras.insert("max_tokens".into(), Value::Number(v.into()));
        }
        if let Some(v) = typed_params.max_completion_tokens {
            alias_extras.insert("max_completion_tokens".into(), Value::Number(v.into()));
        }
        if !alias_extras.is_empty() {
            params
                .extras
                .entry(ProviderFormat::ChatCompletions)
                .or_default()
                .extend(alias_extras);
        }

        Ok(UniversalRequest {
            model: typed_params.model,
            messages,
            params,
        })
    }

    fn request_from_universal(&self, req: &UniversalRequest) -> Result<Value, TransformError> {
        req.params.validate_reasoning_target(self.format())?;
        let model = req.model.as_ref().ok_or(TransformError::ValidationFailed {
            target: ProviderFormat::ChatCompletions,
            reason: "missing model".to_string(),
        })?;

        if request_has_audio(&req.messages) && !supports_chat_input_audio(model) {
            return Err(TransformError::FromUniversalFailed(
                ConvertError::UnsupportedMapping {
                    from: "Lingua audio content".to_string(),
                    to: "OpenAI Chat Completions input_audio for the selected model",
                }
                .to_string(),
            ));
        }

        let openai_extras = req.params.extras.get(&ProviderFormat::ChatCompletions);
        let openai_extras_view = parse_openai_chat_extras(openai_extras)?;
        let responses_extras_view =
            parse_responses_extras(req.params.extras.get(&ProviderFormat::Responses))?;

        let mut obj = Map::new();
        obj.insert("model".into(), Value::String(model.clone()));
        if let Some(raw_messages) = openai_extras_view.messages.as_ref() {
            obj.insert("messages".into(), raw_messages.clone());
        } else {
            let openai_messages = messages_to_chat_completion_messages(req.messages.clone())
                .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?;
            obj.insert(
                "messages".into(),
                serde_json::to_value(openai_messages)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            );
        }

        insert_opt_f64(&mut obj, "temperature", req.params.temperature);
        insert_opt_f64(&mut obj, "top_p", req.params.top_p);
        let output_budget = req
            .params
            .output_token_budget()
            .map(|tokens| tokens.max(OPENAI_CHAT_MIN_MAX_COMPLETION_TOKENS));
        if let Some(raw_max_tokens) = openai_extras_view.max_tokens.as_ref() {
            if openai_extras_view.max_completion_tokens.is_none() {
                obj.insert("max_tokens".into(), raw_max_tokens.clone());
            } else if let Some(raw_max_completion_tokens) =
                openai_extras_view.max_completion_tokens.as_ref()
            {
                obj.insert(
                    "max_completion_tokens".into(),
                    raw_max_completion_tokens.clone(),
                );
            }
        } else if let Some(raw_max_completion_tokens) =
            openai_extras_view.max_completion_tokens.as_ref()
        {
            obj.insert(
                "max_completion_tokens".into(),
                raw_max_completion_tokens.clone(),
            );
        } else {
            insert_opt_i64(&mut obj, "max_completion_tokens", output_budget);
        }
        // Output stop sequences as array (OpenAI accepts both string and array)
        if let Some(raw_stop) = openai_extras_view.stop.as_ref() {
            obj.insert("stop".into(), raw_stop.clone());
        } else if let Some(ref stop) = req.params.stop
            && !stop.is_empty()
        {
            obj.insert(
                "stop".into(),
                Value::Array(stop.iter().map(|s| Value::String(s.clone())).collect()),
            );
        }
        // Convert tools to OpenAI Chat format
        if let Some(raw_tools) = openai_extras_view.tools.as_ref() {
            obj.insert("tools".into(), raw_tools.clone());
        } else if let Some(tools) = &req.params.tools
            && let Some(tools_value) = tools_to_openai_chat_value(tools)?
        {
            obj.insert("tools".into(), tools_value);
        }
        if let Some(raw_web_search_options) = openai_extras_view.web_search_options.as_ref() {
            obj.insert("web_search_options".into(), raw_web_search_options.clone());
        }
        // Use helper methods to reduce boilerplate
        if let Some(raw_tool_choice) = openai_extras_view.tool_choice.as_ref() {
            obj.insert("tool_choice".into(), raw_tool_choice.clone());
        } else {
            insert_opt_value(
                &mut obj,
                "tool_choice",
                req.params.tool_choice_for(ProviderFormat::ChatCompletions),
            );
        }
        if let Some(raw_response_format) = openai_extras_view.response_format.as_ref() {
            obj.insert("response_format".into(), raw_response_format.clone());
        } else {
            insert_opt_value(
                &mut obj,
                "response_format",
                req.params
                    .try_response_format_for(ProviderFormat::ChatCompletions)?,
            );
        }
        insert_opt_i64(&mut obj, "seed", req.params.seed);
        insert_opt_f64(&mut obj, "presence_penalty", req.params.presence_penalty);
        insert_opt_f64(&mut obj, "frequency_penalty", req.params.frequency_penalty);
        insert_opt_bool(&mut obj, "logprobs", req.params.logprobs);
        insert_opt_i64(&mut obj, "top_logprobs", req.params.top_logprobs);
        insert_opt_bool(&mut obj, "stream", req.params.stream);
        if req.params.stream == Some(true) {
            obj.insert(
                "stream_options".into(),
                serde_json::json!({"include_usage": true}),
            );
        }
        if let Some(raw_moderation) = openai_extras_view
            .moderation
            .as_ref()
            .or(responses_extras_view.moderation.as_ref())
        {
            obj.insert("moderation".into(), raw_moderation.clone());
        }

        // Add parallel_tool_calls from canonical params
        if let Some(parallel) = req.params.parallel_tool_calls {
            obj.insert("parallel_tool_calls".into(), Value::Bool(parallel));
        }

        // Add reasoning_effort from canonical params
        if let Some(raw_reasoning_effort) = openai_extras_view.reasoning_effort.as_ref() {
            obj.insert("reasoning_effort".into(), raw_reasoning_effort.clone());
        } else if let Some(reasoning) = req.params.reasoning.as_ref() {
            let mut reasoning = reasoning.clone();
            if let Some(effort) = reasoning.effort {
                reasoning.effort = Some(clamp_reasoning_effort_for_model(model, effort));
            }
            if let Some(effort_value) = reasoning
                .to_provider(
                    ProviderFormat::ChatCompletions,
                    req.params.output_token_budget(),
                )
                .ok()
                .flatten()
            {
                obj.insert("reasoning_effort".into(), effort_value);
            }
        }

        // Preserve Anthropic-style user identity without inventing OpenAI store semantics.
        if let Some(metadata) = req.params.metadata.as_ref() {
            let metadata_view: UniversalMetadataUserView =
                serde_json::from_value(metadata.clone()).unwrap_or_default();
            if let Some(user_id) = metadata_view.user_id {
                obj.insert("safety_identifier".into(), Value::String(user_id));
            } else {
                obj.insert("metadata".into(), metadata.clone());
            }
        }

        // Add store from canonical params
        if let Some(store) = req.params.store {
            obj.insert("store".into(), Value::Bool(store));
        }

        // Add service_tier from canonical params
        if let Some(ref service_tier) = req.params.service_tier {
            obj.insert("service_tier".into(), Value::String(service_tier.clone()));
        }

        // Add prompt_cache_key from canonical params
        if let Some(ref prompt_cache_key) = req.params.prompt_cache_key {
            obj.insert(
                "prompt_cache_key".into(),
                Value::String(prompt_cache_key.clone()),
            );
        }

        // Merge back provider-specific extras (only for OpenAI)
        if let Some(extras) = openai_extras {
            for (k, v) in extras {
                if k == "prompt_cache_key" && req.params.prompt_cache_key.is_some() {
                    continue;
                }
                obj.insert(k.clone(), v.clone());
            }
        }

        if !supports_prompt_cache_breakpoint(model) {
            obj.remove("prompt_cache_options");
        }

        let messages = obj.remove("messages").ok_or_else(|| {
            TransformError::FromUniversalFailed("missing OpenAI Chat Completions messages".into())
        })?;
        let mut typed_messages: Vec<ChatCompletionRequestMessageExt> =
            serde_json::from_value(messages).map_err(|error| {
                TransformError::FromUniversalFailed(format!(
                    "failed to parse OpenAI Chat Completions messages: {error}"
                ))
            })?;
        strip_unsupported_chat_prompt_cache_breakpoints(model, &mut typed_messages);
        obj.insert(
            "messages".into(),
            serde_json::to_value(typed_messages).map_err(|error| {
                TransformError::SerializationFailed(format!(
                    "failed to serialize OpenAI Chat Completions messages: {error}"
                ))
            })?,
        );

        // Preserve source OpenAI shape by default, while enforcing model capability transforms
        // (e.g. max_tokens -> max_completion_tokens and prompt cache breakpoint support).
        apply_model_transforms(model, &mut obj);

        Ok(Value::Object(obj))
    }

    fn detect_response(&self, payload: &Value) -> bool {
        // OpenAI chat completion response has choices[].message and object="chat.completion"
        payload.get("choices").and_then(Value::as_array).is_some()
            && payload
                .get("object")
                .and_then(Value::as_str)
                .is_some_and(|o| o == "chat.completion")
    }

    fn response_to_universal(&self, payload: Value) -> Result<UniversalResponse, TransformError> {
        let choices = payload
            .get("choices")
            .and_then(Value::as_array)
            .ok_or_else(|| TransformError::ToUniversalFailed("missing choices".to_string()))?;

        let mut messages = Vec::new();
        let mut finish_reasons = Vec::new();

        for choice in choices {
            if let Some(msg_val) = choice.get("message") {
                // Deserialize to extended type to capture reasoning field
                let response_msg: ChatCompletionResponseMessageExt =
                    serde_json::from_value(msg_val.clone())
                        .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
                let universal =
                    <Message as TryFromLLM<ChatCompletionResponseMessageExt>>::try_from(
                        response_msg,
                    )
                    .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
                messages.push(universal);
            }

            #[derive(Deserialize)]
            struct ChoiceFinishReasonView {
                finish_reason: Option<String>,
            }
            let choice_view: ChoiceFinishReasonView = serde_json::from_value(choice.clone())
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
            if let Some(reason) = choice_view.finish_reason {
                finish_reasons.push(reason.parse().map_err(|_| {
                    ConvertError::InvalidEnumValue {
                        type_name: "FinishReason",
                        value: reason,
                    }
                })?);
            }
        }

        let finish_reason = finish_reasons.first().cloned();

        #[derive(Deserialize)]
        struct OpenAIResponseServiceTierView {
            service_tier: Option<OpenAICompatibleServiceTier>,
        }

        let served_service_tier =
            serde_json::from_value::<OpenAIResponseServiceTierView>(payload.clone())
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?
                .service_tier
                .map(served_service_tier_from_openai_compatible);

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
            served_service_tier,
            served_speed: None,
            inference_geo: None,
            finish_reason,
            finish_reasons,
        })
    }

    fn response_from_universal(&self, resp: &UniversalResponse) -> Result<Value, TransformError> {
        let finish_reason = resp
            .finish_reason
            .as_ref()
            .map(|r| r.to_provider_string(self.format()).to_string())
            .unwrap_or_else(|| "stop".to_string());

        let choices: Vec<Value> = resp
            .messages
            .iter()
            .filter(|msg| !is_discovery_only_response_message(msg))
            .enumerate()
            .map(|(i, msg)| {
                // Use extended type to include reasoning field in output
                let response_msg =
                    <ChatCompletionResponseMessageExt as TryFromLLM<&Message>>::try_from(msg)
                        .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?;

                let message_value = serde_json::to_value(&response_msg)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;

                Ok(serde_json::json!({
                    "index": i,
                    "message": message_value,
                    "finish_reason": finish_reason
                }))
            })
            .collect::<Result<Vec<_>, TransformError>>()?;

        let usage = resp
            .usage
            .as_ref()
            .map(|u| u.to_provider_value(self.format()));

        let mut map = serde_json::Map::new();
        map.insert("id".into(), Value::String(resp.id_for(self.format())));
        map.insert("object".into(), Value::String("chat.completion".into()));
        map.insert("created".into(), serde_json::json!(0));
        map.insert(
            "model".into(),
            Value::String(resp.model.as_deref().unwrap_or(PLACEHOLDER_MODEL).into()),
        );
        map.insert("choices".into(), Value::Array(choices));

        if let Some(usage_val) = usage {
            map.insert("usage".into(), usage_val);
        }
        if let Some(service_tier) =
            resp.served_service_tier
                .and_then(|service_tier| match service_tier {
                    ServedServiceTier::Auto
                    | ServedServiceTier::Default
                    | ServedServiceTier::Fast
                    | ServedServiceTier::Flex
                    | ServedServiceTier::OnDemand
                    | ServedServiceTier::Priority
                    | ServedServiceTier::Scale => Some(service_tier),
                    _ => None,
                })
        {
            let value = serde_json::to_value(service_tier)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
            map.insert("service_tier".into(), value);
        }

        Ok(Value::Object(map))
    }

    // =========================================================================
    // Streaming response handling
    // =========================================================================

    #[allow(clippy::collapsible_if)] // Keep the existing Value checks unchanged for the typed-boundary check
    fn detect_stream_response(&self, payload: &Value) -> bool {
        // OpenAI streaming chunk has object="chat.completion.chunk"
        // or has choices array with delta field
        if let Some(obj) = payload.get("object").and_then(Value::as_str) {
            if obj == "chat.completion.chunk" {
                return true;
            }
        }

        // Fallback: check for choices with delta
        if let Some(choices) = payload.get("choices").and_then(Value::as_array) {
            if choices.iter().any(|c| c.get("delta").is_some()) {
                return true;
            }
        }

        false
    }

    fn stream_to_universal(
        &self,
        payload: Value,
    ) -> Result<Option<UniversalStreamChunk>, TransformError> {
        // OpenAI is the canonical format, so this is mostly direct mapping
        let choices = payload
            .get("choices")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|c| {
                        let index = c.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                        let delta = c.get("delta").cloned();
                        let finish_reason = c
                            .get("finish_reason")
                            .and_then(Value::as_str)
                            .map(String::from);
                        UniversalStreamChoice {
                            index,
                            delta,
                            finish_reason,
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let metadata = OpenAIChatStreamMetadata::deserialize(&payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        let mut chunk = UniversalStreamChunk::new(
            payload.get("id").and_then(Value::as_str).map(String::from),
            payload
                .get("model")
                .and_then(Value::as_str)
                .map(String::from),
            choices,
            payload.get("created").and_then(Value::as_u64),
            metadata.usage.map(UniversalUsage::from),
        );
        chunk.served_service_tier = metadata
            .service_tier
            .map(served_service_tier_from_openai_compatible);
        Ok(Some(chunk))
    }

    fn stream_from_universal(&self, chunk: &UniversalStreamChunk) -> Result<Value, TransformError> {
        // Convert back to OpenAI streaming format
        if chunk.is_keep_alive() {
            // Return empty chunk for keep-alive
            return Ok(serde_json::json!({
                "object": "chat.completion.chunk",
                "choices": []
            }));
        }

        let choices: Vec<Value> = chunk
            .choices
            .iter()
            .map(|c| {
                let mut choice_map = Map::new();
                choice_map.insert("index".into(), serde_json::json!(c.index));
                choice_map.insert(
                    "delta".into(),
                    c.delta
                        .clone()
                        .map(chat_stream_delta_from_universal)
                        .unwrap_or(Value::Object(Map::new())),
                );
                let finish_reason_val = match &c.finish_reason {
                    Some(reason) => Value::String(reason.clone()),
                    None => Value::Null,
                };
                choice_map.insert("finish_reason".into(), finish_reason_val);
                Value::Object(choice_map)
            })
            .collect();

        let mut map = Map::new();
        map.insert(
            "object".into(),
            Value::String("chat.completion.chunk".into()),
        );
        map.insert("choices".into(), Value::Array(choices));

        if let Some(ref id) = chunk.id {
            map.insert("id".into(), Value::String(id.clone()));
        }
        if let Some(ref model) = chunk.model {
            map.insert("model".into(), Value::String(model.clone()));
        }
        if let Some(created) = chunk.created {
            map.insert("created".into(), Value::Number(created.into()));
        }
        if let Some(ref usage) = chunk.usage {
            map.insert(
                "usage".into(),
                usage.to_provider_value(ProviderFormat::ChatCompletions),
            );
        }
        if let Some(service_tier) =
            chunk
                .served_service_tier
                .and_then(|service_tier| match service_tier {
                    ServedServiceTier::Auto
                    | ServedServiceTier::Default
                    | ServedServiceTier::Fast
                    | ServedServiceTier::Flex
                    | ServedServiceTier::OnDemand
                    | ServedServiceTier::Priority
                    | ServedServiceTier::Scale => Some(service_tier),
                    _ => None,
                })
        {
            let value = serde_json::to_value(service_tier)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
            map.insert("service_tier".into(), value);
        }
        Ok(Value::Object(map))
    }
}

fn chat_stream_delta_from_universal(mut delta: Value) -> Value {
    if let Some(tool_calls) = delta
        .as_object_mut()
        .and_then(|delta| delta.get_mut("tool_calls"))
        .and_then(Value::as_array_mut)
    {
        for tool_call in tool_calls {
            if let Some(tool_call) = tool_call.as_object_mut() {
                tool_call.remove("custom_tool_call");
            }
        }
    }

    delta
}

// =============================================================================
// Helper Functions
// =============================================================================

/// Build ReasoningConfig from OpenAI reasoning-related fields.
///
/// Priority:
/// - `reasoning_enabled: false` OR `reasoning_budget: 0` → disabled
/// - `reasoning_budget: N` (N > 0) → enabled with explicit budget
/// - `reasoning_effort` → enabled with computed budget from effort level
/// - `reasoning_enabled: true` (without budget/effort) → enabled with default
fn build_reasoning_config(
    reasoning_enabled: Option<bool>,
    reasoning_budget: Option<i64>,
    reasoning_effort: Option<OpenAIReasoningEffort>,
    max_tokens: Option<i64>,
) -> Option<ReasoningConfig> {
    use crate::universal::ReasoningCanonical;
    use crate::universal::reasoning::budget_to_effort;

    if reasoning_enabled.is_none() && reasoning_budget.is_none() && reasoning_effort.is_none() {
        return None;
    }

    let is_disabled = reasoning_enabled == Some(false) || reasoning_budget == Some(0);

    if is_disabled {
        return Some(ReasoningConfig {
            enabled: Some(false),
            effort: None,
            budget_tokens: None,
            canonical: None,
            ..Default::default()
        });
    }

    let (effort, budget_tokens, canonical) = if let Some(budget) = reasoning_budget {
        let derived_effort = budget_to_effort(budget, max_tokens);
        (
            Some(derived_effort),
            Some(budget),
            Some(ReasoningCanonical::BudgetTokens),
        )
    } else if let Some(openai_effort) = reasoning_effort {
        let config = ReasoningConfig::from((openai_effort, max_tokens));
        let universal_effort = config.effort.unwrap_or(ReasoningEffort::Medium);
        let derived_budget = effort_to_budget(universal_effort, max_tokens);
        (
            Some(universal_effort),
            Some(derived_budget),
            Some(ReasoningCanonical::Effort),
        )
    } else {
        let default_effort = ReasoningEffort::Medium;
        let derived_budget = effort_to_budget(default_effort, max_tokens);
        (
            Some(default_effort),
            Some(derived_budget),
            Some(ReasoningCanonical::Effort),
        )
    };

    Some(ReasoningConfig {
        enabled: Some(true),
        effort,
        budget_tokens,
        canonical,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serde_json::json;
    use crate::universal::message::{
        ToolDiscoveryResultContentPart, ToolDiscoveryResultItem, UserContent,
    };

    fn assert_on_demand_service_tier(value: Value) {
        #[derive(Deserialize)]
        struct ServiceTierView {
            service_tier: Option<OpenAICompatibleServiceTier>,
        }

        let output: ServiceTierView = serde_json::from_value(value).unwrap();
        assert!(matches!(
            output.service_tier,
            Some(OpenAICompatibleServiceTier::Extension(
                OpenAICompatibleServiceTierExtension::OnDemand
            ))
        ));
    }

    fn assert_service_tier_omitted(value: Value) {
        #[derive(Deserialize)]
        struct ServiceTierView {
            service_tier: Option<ServiceTier>,
        }

        let output: ServiceTierView = serde_json::from_value(value).unwrap();
        assert!(output.service_tier.is_none());
    }

    #[test]
    fn test_openai_detect_request() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}]
        });
        assert!(adapter.detect_request(&payload));
    }

    #[test]
    fn test_openai_chat_audio_requires_an_audio_capable_model() {
        let adapter = OpenAIAdapter;
        let messages = vec![Message::User {
            content: UserContent::Array(vec![crate::universal::UserContentPart::Audio {
                data: "UklGRg==".to_string(),
                format: crate::universal::AudioFormat::Wav,
            }]),
        }];

        let unsupported = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: messages.clone(),
            params: UniversalParams::default(),
        };
        let error = adapter.request_from_universal(&unsupported).unwrap_err();
        assert!(error.to_string().contains("Lingua audio content"));

        let supported = UniversalRequest {
            model: Some("gpt-audio".to_string()),
            messages,
            params: UniversalParams::default(),
        };
        let request = adapter.request_from_universal(&supported).unwrap();
        assert_eq!(request["messages"][0]["content"][0]["type"], "input_audio");
    }

    // Compatible providers may omit total_tokens or send malformed usage; retain the existing tolerance.
    #[test]
    fn test_openai_chat_stream_accepts_compatible_usage() {
        let adapter = OpenAIAdapter;
        let partial = adapter
            .stream_to_universal(json!({
                "choices": [],
                "usage": {"prompt_tokens": 5, "completion_tokens": 1}
            }))
            .unwrap()
            .unwrap();
        assert_eq!(partial.usage.unwrap().total_tokens, Some(6));

        let malformed = adapter
            .stream_to_universal(json!({"choices": [], "usage": "invalid"}))
            .unwrap()
            .unwrap();
        assert_eq!(malformed.usage.unwrap().total_tokens, None);
    }

    #[test]
    fn test_openai_stream_preserves_service_tier() {
        #[derive(Deserialize)]
        struct StreamChunkView {
            service_tier: Option<ServiceTier>,
        }

        let adapter = OpenAIAdapter;
        let payload = json!({
            "id": "chatcmpl_123",
            "object": "chat.completion.chunk",
            "model": "gpt-5.6-sol",
            "service_tier": "priority",
            "choices": []
        });

        let universal = adapter.stream_to_universal(payload).unwrap().unwrap();
        assert_eq!(
            universal.served_service_tier,
            Some(ServedServiceTier::Priority)
        );

        let output: StreamChunkView =
            serde_json::from_value(adapter.stream_from_universal(&universal).unwrap()).unwrap();
        assert_eq!(output.service_tier, Some(ServiceTier::Priority));
    }

    #[test]
    fn test_openai_rejects_unknown_service_tier() {
        let adapter = OpenAIAdapter;
        let payload = json!({"service_tier": "unknown_tier", "choices": []});
        for error in [
            adapter.response_to_universal(payload.clone()).unwrap_err(),
            adapter.stream_to_universal(payload).unwrap_err(),
        ] {
            assert!(matches!(error, TransformError::ToUniversalFailed(_)));
            assert!(error.to_string().contains("OpenAICompatibleServiceTier"));
        }
    }

    #[test]
    fn test_openai_response_accepts_standard_service_tier() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "id": "chatcmpl_standard_tier",
            "object": "chat.completion",
            "created": 1722960000,
            "model": "gemini-3.1-flash-lite",
            "service_tier": "standard",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "hello" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6 }
        });
        let universal = adapter.response_to_universal(payload).unwrap();
        assert_eq!(
            universal.served_service_tier,
            Some(ServedServiceTier::Standard)
        );
        let output = adapter.response_from_universal(&universal).unwrap();
        assert_service_tier_omitted(output);
    }

    #[test]
    fn test_openai_stream_accepts_standard_service_tier() {
        let adapter = OpenAIAdapter;
        for choices in [
            json!([{"index": 0, "delta": {"content": "hello"}, "finish_reason": null}]),
            json!([]),
        ] {
            let payload = json!({
                "id": "chatcmpl_standard_tier",
                "object": "chat.completion.chunk",
                "model": "gemini-3.1-flash-lite",
                "service_tier": "standard",
                "choices": choices,
                "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}
            });
            let universal = adapter.stream_to_universal(payload).unwrap().unwrap();
            assert_eq!(
                universal.served_service_tier,
                Some(ServedServiceTier::Standard)
            );
            let output = adapter.stream_from_universal(&universal).unwrap();
            assert_service_tier_omitted(output);
        }
    }

    #[test]
    fn test_openai_stream_accepts_on_demand_service_tier() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "id": "chatcmpl_123",
            "object": "chat.completion.chunk",
            "model": "llama-3.1-8b-instant",
            "service_tier": "on_demand",
            "choices": []
        });

        let universal = adapter.stream_to_universal(payload).unwrap().unwrap();
        assert_eq!(
            universal.served_service_tier,
            Some(ServedServiceTier::OnDemand)
        );

        assert_on_demand_service_tier(adapter.stream_from_universal(&universal).unwrap());
    }

    #[test]
    fn test_openai_response_accepts_on_demand_service_tier() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "id": "chatcmpl_123",
            "object": "chat.completion",
            "created": 1722960000,
            "model": "llama-3.1-8b-instant",
            "service_tier": "on_demand",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "hello"
                },
                "finish_reason": "stop"
            }]
        });

        let universal = adapter.response_to_universal(payload).unwrap();
        assert_eq!(
            universal.served_service_tier,
            Some(ServedServiceTier::OnDemand)
        );

        assert_on_demand_service_tier(adapter.response_from_universal(&universal).unwrap());
    }

    #[test]
    fn test_openai_passthrough() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}]
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        assert_eq!(universal.model, Some("gpt-4".to_string()));
        assert_eq!(universal.messages.len(), 1);

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        assert_eq!(reconstructed.get("model").unwrap(), "gpt-4");
        assert!(reconstructed.get("messages").is_some());
    }

    #[test]
    fn test_openai_prompt_cache_key_imports_to_canonical_param() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}],
            "prompt_cache_key": "cache-key-1"
        });

        let universal = adapter.request_to_universal(payload).unwrap();

        assert_eq!(
            universal.params.prompt_cache_key,
            Some("cache-key-1".to_string())
        );
        assert!(
            !universal
                .params
                .extras
                .get(&ProviderFormat::ChatCompletions)
                .is_some_and(|extras| extras.contains_key("prompt_cache_key"))
        );
    }

    #[test]
    fn test_openai_prompt_cache_key_exports_from_canonical_param() {
        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-4".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                prompt_cache_key: Some("cache-key-1".to_string()),
                ..Default::default()
            },
        };

        let value = adapter.request_from_universal(&req).unwrap();

        assert_eq!(value["prompt_cache_key"], json!("cache-key-1"));
    }

    #[test]
    fn test_openai_stream_from_universal_omits_custom_tool_call_marker() {
        let adapter = OpenAIAdapter;
        let chunk = UniversalStreamChunk::new(
            None,
            None,
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "type": "function",
                        "custom_tool_call": true,
                        "function": {
                            "name": "exec",
                            "arguments": ""
                        }
                    }]
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let value = adapter.stream_from_universal(&chunk).unwrap();

        assert_eq!(
            value,
            json!({
                "object": "chat.completion.chunk",
                "choices": [{
                    "index": 0,
                    "delta": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_1",
                            "type": "function",
                            "function": {
                                "name": "exec",
                                "arguments": ""
                            }
                        }]
                    },
                    "finish_reason": null
                }]
            })
        );
    }

    #[test]
    fn test_openai_prompt_cache_key_canonical_value_overrides_stale_extra() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}],
            "prompt_cache_key": "cache-key-original"
        });

        let mut universal = adapter.request_to_universal(payload).unwrap();
        universal.params.prompt_cache_key = Some("cache-key-updated".to_string());

        let value = adapter.request_from_universal(&universal).unwrap();

        assert_eq!(value["prompt_cache_key"], json!("cache-key-updated"));
    }

    #[derive(serde::Deserialize)]
    struct ChatCompletionResponseView {
        choices: Vec<ChatCompletionChoiceView>,
    }

    #[derive(serde::Deserialize)]
    struct ChatCompletionChoiceView {
        message: ChatCompletionMessageView,
    }

    #[derive(serde::Deserialize)]
    struct ChatCompletionMessageView {
        content: Option<String>,
    }

    #[test]
    fn response_from_universal_drops_discovery_only_history() {
        let adapter = OpenAIAdapter;
        let resp = UniversalResponse {
            id: None,
            id_format: None,
            model: Some("gpt-4".to_string()),
            messages: vec![
                Message::Assistant {
                    content: AssistantContent::Array(vec![
                        AssistantContentPart::ToolDiscoveryCall {
                            tool_call_id: "tsc_1".to_string(),
                            discovery_tool_name: "tool_search".to_string(),
                            query: Some("repo:example symbol".to_string()),
                            arguments: None,
                            status: Some("completed".to_string()),
                            execution: Some("server".to_string()),
                            provider_options: None,
                        },
                    ]),
                    id: None,
                },
                Message::Tool {
                    content: vec![ToolContentPart::ToolDiscoveryResult(
                        ToolDiscoveryResultContentPart {
                            tool_call_id: "tsc_1".to_string(),
                            discovery_tool_name: "tool_search".to_string(),
                            tools: vec![ToolDiscoveryResultItem {
                                tool_name: "search_code".to_string(),
                                tool: None,
                                provider_options: None,
                            }],
                            status: Some("completed".to_string()),
                            execution: Some("server".to_string()),
                            provider_options: None,
                        },
                    )],
                },
                Message::Assistant {
                    content: AssistantContent::String("Done".to_string()),
                    id: None,
                },
            ],
            usage: None,
            served_service_tier: None,
            served_speed: None,
            inference_geo: None,
            finish_reason: None,
            finish_reasons: Vec::new(),
        };

        let value = adapter.response_from_universal(&resp).unwrap();
        let response: ChatCompletionResponseView = serde_json::from_value(value).unwrap();

        assert_eq!(response.choices.len(), 1);
        assert_eq!(response.choices[0].message.content.as_deref(), Some("Done"));
    }

    #[test]
    fn test_chat_moderation_preserved_when_exporting_to_responses() {
        let chat_adapter = OpenAIAdapter;
        let responses_adapter = crate::providers::openai::responses_adapter::ResponsesAdapter;
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}],
            "moderation": {
                "model": "omni-moderation-latest"
            }
        });

        let universal = chat_adapter.request_to_universal(payload).unwrap();
        let responses = responses_adapter
            .request_from_universal(&universal)
            .unwrap();

        assert_eq!(
            responses["moderation"],
            json!({ "model": "omni-moderation-latest" })
        );
    }

    #[test]
    fn test_openai_preserves_extras() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "gpt-4",
            "messages": [{"role": "user", "content": "Hello"}],
            "user": "test-user-123",
            "custom_field": "should_be_preserved"
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let openai_extras = universal
            .params
            .extras
            .get(&ProviderFormat::ChatCompletions)
            .expect("should have OpenAI extras");
        assert!(openai_extras.contains_key("user"));
        assert!(openai_extras.contains_key("custom_field"));

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        assert_eq!(reconstructed.get("user").unwrap(), "test-user-123");
        assert_eq!(
            reconstructed.get("custom_field").unwrap(),
            "should_be_preserved"
        );
    }

    #[test]
    fn test_openai_reasoning_roundtrip() {
        use crate::universal::message::{AssistantContent, AssistantContentPart, TextContentPart};

        let adapter = OpenAIAdapter;

        // Create universal request with reasoning content
        let universal = UniversalRequest {
            model: Some("gpt-4".to_string()),
            messages: vec![
                Message::User {
                    content: crate::universal::message::UserContent::String("Hello".to_string()),
                },
                Message::Assistant {
                    content: AssistantContent::Array(vec![
                        AssistantContentPart::Reasoning {
                            text: "Let me think about this...".to_string(),
                            encrypted_content: None,
                        },
                        AssistantContentPart::Text(TextContentPart {
                            text: "OK".to_string(),
                            encrypted_content: None,
                            cache_control: None,
                            provider_options: None,
                        }),
                    ]),
                    id: None,
                },
                Message::User {
                    content: crate::universal::message::UserContent::String("Thanks".to_string()),
                },
            ],
            params: Default::default(),
        };

        // Convert universal to ChatCompletions format
        let openai_json = adapter.request_from_universal(&universal).unwrap();

        // Verify reasoning field is in the JSON output
        let messages = openai_json.get("messages").unwrap().as_array().unwrap();
        let assistant_msg = &messages[1];
        eprintln!(
            "Assistant message JSON: {}",
            serde_json::to_string_pretty(assistant_msg).unwrap()
        );

        assert!(
            assistant_msg.get("reasoning").is_some(),
            "Assistant message should have reasoning field. Got: {}",
            serde_json::to_string_pretty(assistant_msg).unwrap()
        );
        assert_eq!(
            assistant_msg.get("reasoning").unwrap().as_str().unwrap(),
            "Let me think about this..."
        );

        // Now convert back to universal and verify reasoning is preserved
        let universal2 = adapter.request_to_universal(openai_json.clone()).unwrap();

        // Check that reasoning is preserved in universal format
        let msg = &universal2.messages[1];
        match msg {
            Message::Assistant { content, .. } => match content {
                AssistantContent::Array(parts) => {
                    let reasoning_part = parts
                        .iter()
                        .find(|p| matches!(p, AssistantContentPart::Reasoning { .. }));
                    assert!(
                        reasoning_part.is_some(),
                        "Should have reasoning part after roundtrip. Got: {:?}",
                        parts
                    );
                }
                _ => panic!("Expected Array content, got {:?}", content),
            },
            _ => panic!("Expected Assistant message, got {:?}", msg),
        }
    }

    #[test]
    fn test_openai_reasoning_only_roundtrip() {
        // Test case like Responses API where assistant message only has reasoning, no text
        use crate::universal::message::{AssistantContent, AssistantContentPart};

        let adapter = OpenAIAdapter;

        // Create universal request with reasoning-only content (like from Responses API)
        let universal = UniversalRequest {
            model: Some("gpt-4".to_string()),
            messages: vec![
                Message::User {
                    content: crate::universal::message::UserContent::String("Hello".to_string()),
                },
                Message::Assistant {
                    content: AssistantContent::Array(vec![AssistantContentPart::Reasoning {
                        text: "Let me think...".to_string(),
                        encrypted_content: None,
                    }]),
                    id: None,
                },
            ],
            params: Default::default(),
        };

        // Convert universal to ChatCompletions format
        let openai_json = adapter.request_from_universal(&universal).unwrap();
        eprintln!(
            "Full OpenAI JSON: {}",
            serde_json::to_string_pretty(&openai_json).unwrap()
        );

        // Verify reasoning field is in the JSON output
        let messages = openai_json.get("messages").unwrap().as_array().unwrap();
        let assistant_msg = &messages[1];
        eprintln!(
            "Assistant message JSON: {}",
            serde_json::to_string_pretty(assistant_msg).unwrap()
        );

        assert!(
            assistant_msg.get("reasoning").is_some(),
            "Assistant message should have reasoning field. Got: {}",
            serde_json::to_string_pretty(assistant_msg).unwrap()
        );

        // Now convert back to universal and verify reasoning is preserved
        let universal2 = adapter.request_to_universal(openai_json.clone()).unwrap();
        eprintln!("Universal2 messages: {:?}", universal2.messages);

        // Check that reasoning is preserved in universal format
        let msg = &universal2.messages[1];
        match msg {
            Message::Assistant { content, .. } => match content {
                AssistantContent::Array(parts) => {
                    eprintln!("Parts: {:?}", parts);
                    let reasoning_part = parts
                        .iter()
                        .find(|p| matches!(p, AssistantContentPart::Reasoning { .. }));
                    assert!(
                        reasoning_part.is_some(),
                        "Should have reasoning part after roundtrip. Got: {:?}",
                        parts
                    );
                }
                AssistantContent::String(s) => {
                    panic!("Expected Array content, got String: {:?}", s)
                }
            },
            _ => panic!("Expected Assistant message, got {:?}", msg),
        }
    }

    #[test]
    fn test_openai_empty_reasoning_roundtrip() {
        // Test case like Responses API where assistant message has empty reasoning summary
        use crate::universal::message::{AssistantContent, AssistantContentPart};

        let adapter = OpenAIAdapter;

        // Create universal request with empty reasoning content (like from Responses API with empty summary)
        let universal = UniversalRequest {
            model: Some("gpt-4".to_string()),
            messages: vec![
                Message::User {
                    content: crate::universal::message::UserContent::String("Hello".to_string()),
                },
                Message::Assistant {
                    content: AssistantContent::Array(vec![AssistantContentPart::Reasoning {
                        text: "".to_string(), // Empty reasoning
                        encrypted_content: None,
                    }]),
                    id: None,
                },
            ],
            params: Default::default(),
        };

        // Convert universal to ChatCompletions format
        let openai_json = adapter.request_from_universal(&universal).unwrap();

        // Verify reasoning field is in the JSON output (even if empty)
        let messages = openai_json.get("messages").unwrap().as_array().unwrap();
        let assistant_msg = &messages[1];

        assert!(
            assistant_msg.get("reasoning").is_some(),
            "Assistant message should have reasoning field (even if empty). Got: {}",
            serde_json::to_string_pretty(assistant_msg).unwrap()
        );

        // Now convert back to universal and verify reasoning is preserved
        let universal2 = adapter.request_to_universal(openai_json.clone()).unwrap();

        // Check that empty reasoning is preserved in universal format
        let msg = &universal2.messages[1];
        match msg {
            Message::Assistant { content, .. } => match content {
                AssistantContent::Array(parts) => {
                    let reasoning_part = parts
                        .iter()
                        .find(|p| matches!(p, AssistantContentPart::Reasoning { .. }));
                    assert!(
                        reasoning_part.is_some(),
                        "Should have reasoning part after roundtrip (even if empty). Got: {:?}",
                        parts
                    );
                }
                AssistantContent::String(s) => {
                    panic!("Expected Array content, got String: {:?}", s)
                }
            },
            _ => panic!("Expected Assistant message, got {:?}", msg),
        }
    }

    // =========================================================================
    // Braintrust reasoning extension tests
    // =========================================================================

    #[test]
    fn test_build_reasoning_config_disabled() {
        // reasoning_enabled: false should result in disabled
        let config = build_reasoning_config(Some(false), None, None, None);
        assert!(config.is_some());
        let config = config.unwrap();
        assert_eq!(config.enabled, Some(false));
    }

    #[test]
    fn test_build_reasoning_config_budget_zero_disabled() {
        // reasoning_budget: 0 should result in disabled
        let config = build_reasoning_config(None, Some(0), None, None);
        assert!(config.is_some());
        let config = config.unwrap();
        assert_eq!(config.enabled, Some(false));
    }

    #[test]
    fn test_build_reasoning_config_budget_positive() {
        // reasoning_budget: 2000 should result in enabled with explicit budget
        let config = build_reasoning_config(None, Some(2000), None, None);
        assert!(config.is_some());
        let config = config.unwrap();
        assert_eq!(config.enabled, Some(true));
        assert_eq!(config.budget_tokens, Some(2000));
    }

    #[test]
    fn test_build_reasoning_config_effort_only() {
        // reasoning_effort: high should result in enabled with computed budget
        let config =
            build_reasoning_config(None, None, Some(OpenAIReasoningEffort::High), Some(4096));
        assert!(config.is_some());
        let config = config.unwrap();
        assert_eq!(config.enabled, Some(true));
        assert_eq!(config.budget_tokens, Some(3072)); // 75% of 4096
    }

    #[test]
    fn test_build_reasoning_config_budget_overrides_effort() {
        // reasoning_budget should take precedence over reasoning_effort
        let config = build_reasoning_config(
            None,
            Some(5000),
            Some(OpenAIReasoningEffort::Low),
            Some(4096),
        );
        assert!(config.is_some());
        let config = config.unwrap();
        assert_eq!(config.enabled, Some(true));
        assert_eq!(config.budget_tokens, Some(5000)); // Not the computed effort budget
    }

    #[test]
    fn test_build_reasoning_config_enabled_true_budget_zero_disabled() {
        // reasoning_enabled: true with reasoning_budget: 0 should still be disabled
        // (budget: 0 takes precedence)
        let config = build_reasoning_config(Some(true), Some(0), None, None);
        assert!(config.is_some());
        let config = config.unwrap();
        assert_eq!(config.enabled, Some(false));
    }

    #[test]
    fn test_build_reasoning_config_none() {
        // No reasoning fields should result in None
        let config = build_reasoning_config(None, None, None, None);
        assert!(config.is_none());
    }

    #[test]
    fn test_openai_reasoning_enabled_false_to_anthropic() {
        // Full integration test: OpenAI request with reasoning_enabled: false
        // should produce Anthropic { type: "disabled" }
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "claude-3-7-sonnet-20250219",
            "messages": [{"role": "user", "content": "Hello"}],
            "reasoning_enabled": false,
            "max_tokens": 100
        });

        let universal = adapter.request_to_universal(payload).unwrap();

        // Verify ReasoningConfig has enabled: false
        assert!(universal.params.reasoning.is_some());
        let reasoning = universal.params.reasoning.as_ref().unwrap();
        assert_eq!(reasoning.enabled, Some(false));

        // Verify the output for Anthropic
        let anthropic_thinking = universal.params.reasoning_for(ProviderFormat::Anthropic);
        assert!(anthropic_thinking.is_some());
        let thinking = anthropic_thinking.unwrap();
        assert_eq!(thinking.get("type").unwrap(), "disabled");
    }

    #[test]
    fn test_openai_reasoning_budget_to_anthropic() {
        // Full integration test: OpenAI request with reasoning_budget
        // should produce Anthropic { type: "enabled", budget_tokens: N }
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "claude-3-7-sonnet-20250219",
            "messages": [{"role": "user", "content": "Hello"}],
            "reasoning_budget": 3000,
            "max_tokens": 100
        });

        let universal = adapter.request_to_universal(payload).unwrap();

        // Verify ReasoningConfig
        assert!(universal.params.reasoning.is_some());
        let reasoning = universal.params.reasoning.as_ref().unwrap();
        assert_eq!(reasoning.enabled, Some(true));
        assert_eq!(reasoning.budget_tokens, Some(3000));

        // Verify the output for Anthropic
        let anthropic_thinking = universal.params.reasoning_for(ProviderFormat::Anthropic);
        assert!(anthropic_thinking.is_some());
        let thinking = anthropic_thinking.unwrap();
        assert_eq!(thinking.get("type").unwrap(), "enabled");
        assert_eq!(thinking.get("budget_tokens").unwrap(), 3000);
    }

    // =========================================================================
    // Temperature stripping for reasoning models
    // =========================================================================

    #[test]
    fn test_openai_omits_temperature_for_reasoning_models() {
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;

        // gpt-5-mini is a reasoning model - temperature should be omitted
        let req = UniversalRequest {
            model: Some("gpt-5-mini".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                temperature: Some(0.0), // User specified, but should be omitted
                ..Default::default()
            },
        };

        let result = adapter.request_from_universal(&req).unwrap();

        assert!(
            result.get("temperature").is_none(),
            "Temperature should be omitted for reasoning models (gpt-5-mini)"
        );
    }

    #[test]
    fn test_openai_preserves_temperature_for_non_reasoning_models() {
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;

        // gpt-4 is not a reasoning model - temperature should be preserved
        let req = UniversalRequest {
            model: Some("gpt-4".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                temperature: Some(0.7),
                ..Default::default()
            },
        };

        let result = adapter.request_from_universal(&req).unwrap();

        assert_eq!(
            result.get("temperature").unwrap().as_f64().unwrap(),
            0.7,
            "Temperature should be preserved for non-reasoning models"
        );
    }

    #[test]
    fn test_openai_omits_top_p_for_reasoning_models() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;

        let req = UniversalRequest {
            model: Some("gpt-5-mini".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                top_p: Some(0.9),
                ..Default::default()
            },
        };

        let typed: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(typed.top_p, None);
    }

    #[test]
    fn test_openai_preserves_top_p_for_non_reasoning_models() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;

        let req = UniversalRequest {
            model: Some("gpt-4".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                top_p: Some(0.9),
                ..Default::default()
            },
        };

        let typed: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(typed.top_p, Some(0.9));
    }

    #[test]
    fn test_openai_chat_clamps_reasoning_effort_for_target_model() {
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(ReasoningEffort::Xhigh),
                    canonical: Some(crate::universal::ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };

        let typed: OpenAIChatParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(typed.reasoning_effort, Some(OpenAIReasoningEffort::High));
    }

    #[test]
    fn test_openai_chat_maps_anthropic_user_id_to_safety_identifier() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                metadata: Some(json!({ "user_id": "user-123" })),
                ..Default::default()
            },
        };

        let result: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(result.safety_identifier.as_deref(), Some("user-123"));
        assert!(result.metadata.is_none());
        assert!(result.store.is_none());
    }

    #[test]
    fn test_openai_chat_parses_safety_identifier_as_anthropic_user_id_metadata() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "messages": [{ "role": "user", "content": "Hello" }],
            "safety_identifier": "user-123"
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let safety_identifier = universal
            .params
            .extras
            .get(&ProviderFormat::ChatCompletions)
            .and_then(|extras| {
                extras
                    .iter()
                    .find(|(key, _)| *key == "safety_identifier")
                    .map(|(_, value)| value)
            });

        assert_eq!(
            universal.params.metadata,
            Some(json!({ "user_id": "user-123" }))
        );
        assert_eq!(safety_identifier, Some(&json!("user-123")));
    }

    #[test]
    fn test_openai_chat_prefers_explicit_metadata_over_safety_identifier() {
        let adapter = OpenAIAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "messages": [{ "role": "user", "content": "Hello" }],
            "metadata": { "request_id": "req-123" },
            "safety_identifier": "user-123"
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let safety_identifier = universal
            .params
            .extras
            .get(&ProviderFormat::ChatCompletions)
            .and_then(|extras| {
                extras
                    .iter()
                    .find(|(key, _)| *key == "safety_identifier")
                    .map(|(_, value)| value)
            });

        assert_eq!(
            universal.params.metadata,
            Some(json!({ "request_id": "req-123" }))
        );
        assert_eq!(safety_identifier, Some(&json!("user-123")));
    }

    #[test]
    fn test_openai_chat_preserves_openai_metadata_when_store_enabled() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;
        use std::collections::HashMap;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-4o-mini".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                metadata: Some(json!({ "request_id": "req-123" })),
                store: Some(true),
                ..Default::default()
            },
        };

        let result: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        let expected_metadata = HashMap::from([("request_id".to_string(), "req-123".to_string())]);
        assert_eq!(result.metadata, Some(expected_metadata));
        assert_eq!(result.store, Some(true));
        assert!(result.safety_identifier.is_none());
    }

    #[test]
    fn test_openai_chat_uses_max_completion_tokens_for_gpt5_models() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(1024)),
                ..Default::default()
            },
        };

        let result: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(result.max_completion_tokens, Some(1024));
        assert!(result.max_tokens.is_none());
    }

    #[test]
    fn test_openai_drops_anthropic_web_search_for_chat() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-4o".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Local food".to_string()),
            }],
            params: UniversalParams {
                tools: Some(vec![UniversalTool::builtin(
                    "web_search",
                    BuiltinToolProvider::Anthropic,
                    "web_search_20250305",
                    Some(crate::serde_json::json!({
                        "type": "web_search_20250305",
                        "name": "web_search",
                        "user_location": {
                            "type": "approximate",
                            "city": "San Francisco",
                            "region": "California",
                            "country": "US",
                            "timezone": "America/Los_Angeles"
                        }
                    })),
                )]),
                ..Default::default()
            },
        };

        let typed: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert!(typed.tools.is_none());
        assert!(typed.web_search_options.is_none());
    }

    #[test]
    fn test_openai_drops_google_search_for_chat() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-4o".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Latest OpenAI news".to_string()),
            }],
            params: UniversalParams {
                tools: Some(vec![UniversalTool::builtin(
                    "google_search",
                    BuiltinToolProvider::Google,
                    "google_search",
                    Some(crate::serde_json::json!({
                        "timeRangeFilter": {
                            "startTime": "2025-01-01T00:00:00Z",
                            "endTime": "2025-01-02T00:00:00Z"
                        }
                    })),
                )]),
                ..Default::default()
            },
        };

        let typed: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert!(typed.tools.is_none());
        assert!(typed.web_search_options.is_none());
    }

    #[test]
    fn test_openai_chat_errors_on_anthropic_web_search_allowed_domains() {
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-4o".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Local food".to_string()),
            }],
            params: UniversalParams {
                tools: Some(vec![UniversalTool::builtin(
                    "web_search",
                    BuiltinToolProvider::Anthropic,
                    "web_search_20250305",
                    Some(crate::serde_json::json!({
                        "type": "web_search_20250305",
                        "name": "web_search",
                        "allowed_domains": ["wikipedia.org"]
                    })),
                )]),
                ..Default::default()
            },
        };

        let error = adapter.request_from_universal(&req).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Tool 'web_search' of type 'allowed_domains' is not supported by openai")
        );
    }

    #[test]
    fn test_openai_chat_clamps_synthesized_max_completion_tokens_to_provider_minimum() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String(
                    "Write a very long essay about the ocean.".to_string(),
                ),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(1)),
                ..Default::default()
            },
        };

        let typed: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert_eq!(typed.max_completion_tokens, Some(16));
    }

    #[test]
    fn test_openai_chat_preserves_synthesized_max_completion_tokens_at_or_above_minimum() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String(
                    "Write a very long essay about the ocean.".to_string(),
                ),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(100)),
                ..Default::default()
            },
        };

        let typed: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert_eq!(typed.max_completion_tokens, Some(100));
    }

    #[test]
    fn test_openai_chat_preserves_raw_max_completion_tokens_from_same_provider_extras() {
        use crate::providers::openai::generated::CreateChatCompletionRequestClass;
        use crate::universal::message::UserContent;
        use std::collections::HashMap;

        let mut extras = HashMap::new();
        extras.insert(
            ProviderFormat::ChatCompletions,
            Map::from_iter([("max_completion_tokens".to_string(), Value::Number(1.into()))]),
        );

        let adapter = OpenAIAdapter;
        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String(
                    "Write a very long essay about the ocean.".to_string(),
                ),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(100)),
                extras,
                ..Default::default()
            },
        };

        let typed: CreateChatCompletionRequestClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert_eq!(typed.max_completion_tokens, Some(1));
    }
}
