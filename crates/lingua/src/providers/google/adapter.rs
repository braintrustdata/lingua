/*!
Google AI provider adapter for GenerateContent API.

Google's API has some unique characteristics:
- Uses `contents` instead of `messages`
- Generation params are in `generationConfig` object
- Uses camelCase field names (e.g., `maxOutputTokens`)
- Streaming is endpoint-based, not parameter-based
*/

use crate::capabilities::ProviderFormat;
use crate::error::ConvertError;
use crate::processing::adapters::ProviderAdapter;
use crate::processing::transform::TransformError;
use crate::providers::google::capabilities::{
    GoogleCapabilities, GoogleThinkingStyle, budget_to_thinking_level, effort_to_thinking_level,
    supports_disabling_thinking, thinking_level_to_effort,
};
use crate::providers::google::convert::{
    SYNTHETIC_CALL_ID_PREFIX, reject_google_provider_only_part,
};
use crate::providers::google::detect::try_parse_google;
use crate::providers::google::generated::{
    Candidate, Content as GoogleContent, FinishReason as GoogleFinishReason,
    GenerateContentResponse, GenerationConfig, ServiceTier, ThinkingConfig, ThinkingLevel,
    Tool as GoogleTool, ToolConfig, UsageMetadata,
};
use crate::providers::google::params::GoogleParams;
use crate::serde_json::{self, Map, Value};
use crate::universal::ToolContentPart;
use crate::universal::convert::TryFromLLM;
use crate::universal::message::{AssistantContent, AssistantContentPart, Message};
use crate::universal::reasoning::{MIN_THINKING_BUDGET, budget_to_effort, effort_to_budget};
use crate::universal::request::ToolChoiceConfig;
use crate::universal::tools::UniversalTool;
use crate::universal::{
    FinishReason, ReasoningCanonical, ReasoningConfig, ServedServiceTier, TokenBudget,
    UniversalParams, UniversalReasoningDelta, UniversalReasoningSignature, UniversalRequest,
    UniversalResponse, UniversalStreamChoice, UniversalStreamChunk, UniversalStreamDelta,
    UniversalToolCallDelta, UniversalToolFunctionDelta, UniversalUsage, UserContent,
    extract_system_messages, flatten_consecutive_messages,
};
use serde::{Deserialize, Serialize};

/// Adapter for Google AI GenerateContent API.
pub struct GoogleAdapter;

#[derive(Deserialize)]
struct ChatCompletionsLabelsView {
    labels: Option<std::collections::BTreeMap<String, String>>,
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
                to: "Google system instruction",
            }
            .to_string(),
        ));
    }

    Ok(())
}

fn unsupported_google_field(field: &str, to: &'static str) -> TransformError {
    TransformError::ToUniversalFailed(
        ConvertError::UnsupportedMapping {
            from: format!("Google {field}"),
            to,
        }
        .to_string(),
    )
}

/// Rejects provider-only request fields that have no provider-neutral meaning.
fn reject_google_provider_only_request(params: &GoogleParams) -> Result<(), TransformError> {
    const TARGET: &str = "Lingua universal request";
    if params.continuation_token.is_some() {
        return Err(unsupported_google_field("continuationToken", TARGET));
    }
    if params.labels.is_some() {
        return Err(unsupported_google_field("labels", TARGET));
    }
    if let Some(config) = &params.generation_config {
        if config.audio_transcription_config.is_some() {
            return Err(unsupported_google_field(
                "generationConfig.audioTranscriptionConfig",
                TARGET,
            ));
        }
        if let Some(image) = &config.image_config {
            // aspectRatio and imageSize describe the requested output geometry.
            // background and task instead select a Google-hosted image pipeline.
            if image.background.is_some() {
                return Err(unsupported_google_field(
                    "generationConfig.imageConfig background",
                    TARGET,
                ));
            }
            if image.task.is_some() {
                return Err(unsupported_google_field(
                    "generationConfig.imageConfig task",
                    TARGET,
                ));
            }
        }
        if let Some(speech) = &config.speech_config {
            let speaker_voices = speech
                .multi_speaker_voice_config
                .iter()
                .flat_map(|multi| multi.speaker_voice_configs.iter().flatten())
                .filter_map(|speaker| speaker.voice_config.as_ref());
            if speech
                .voice_config
                .iter()
                .chain(speaker_voices)
                .any(|voice| voice.voice.is_some())
            {
                return Err(unsupported_google_field(
                    "generationConfig.speechConfig voiceConfig.voice",
                    TARGET,
                ));
            }
            if speech.text_normalization.is_some() {
                return Err(unsupported_google_field(
                    "generationConfig.speechConfig textNormalization",
                    TARGET,
                ));
            }
        }
    }
    Ok(())
}

/// Rejects provider-only candidate state such as opaque continuation tokens.
fn reject_google_provider_only_candidate(candidate: &Candidate) -> Result<(), TransformError> {
    const TARGET: &str = "Lingua universal response";
    if candidate.continuation_token.is_some() {
        return Err(unsupported_google_field("continuationToken", TARGET));
    }
    if matches!(
        candidate.finish_reason,
        Some(GoogleFinishReason::Continuation)
    ) {
        return Err(unsupported_google_field(
            "finishReason CONTINUATION",
            TARGET,
        ));
    }
    Ok(())
}

fn served_service_tier_from_google(service_tier: ServiceTier) -> ServedServiceTier {
    match service_tier {
        ServiceTier::Flex => ServedServiceTier::Flex,
        ServiceTier::Priority => ServedServiceTier::Priority,
        ServiceTier::Standard => ServedServiceTier::Standard,
        ServiceTier::Unspecified => ServedServiceTier::Unspecified,
    }
}

fn service_tier_to_string(service_tier: ServiceTier) -> String {
    match service_tier {
        ServiceTier::Flex => "flex".to_string(),
        ServiceTier::Priority => "priority".to_string(),
        ServiceTier::Standard => "standard".to_string(),
        ServiceTier::Unspecified => "unspecified".to_string(),
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleResponseFormatView {
    generation_config: Option<GenerationConfig>,
    config: Option<GenerationConfig>,
}

impl GoogleResponseFormatView {
    fn response_format(&self) -> Option<crate::universal::request::ResponseFormatConfig> {
        self.generation_config
            .as_ref()
            .or(self.config.as_ref())
            .map(crate::universal::request::ResponseFormatConfig::from)
            .filter(|format| format.format_type.is_some())
    }
}

fn is_discovery_only_message(message: &Message) -> bool {
    match message {
        Message::Assistant {
            content: AssistantContent::Array(parts),
            ..
        } => {
            !parts.is_empty()
                && parts
                    .iter()
                    .all(|part| matches!(part, AssistantContentPart::ToolDiscoveryCall { .. }))
        }
        Message::Tool { content } => {
            !content.is_empty()
                && content
                    .iter()
                    .all(|part| matches!(part, ToolContentPart::ToolDiscoveryResult(_)))
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct GoogleStreamPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thought: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thought_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    function_call: Option<Map<String, Value>>,
}

impl ProviderAdapter for GoogleAdapter {
    fn format(&self) -> ProviderFormat {
        ProviderFormat::Google
    }

    fn directory_name(&self) -> &'static str {
        "google"
    }

    fn display_name(&self) -> &'static str {
        "Google"
    }

    fn detect_request(&self, payload: &Value) -> bool {
        try_parse_google(payload).is_ok()
    }

    fn request_requires_json_response(&self, payload: &Value) -> Result<bool, TransformError> {
        let view: GoogleResponseFormatView = serde_json::from_value(payload.clone())
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        Ok(view
            .response_format()
            .is_some_and(|format| format.requires_json_response()))
    }

    fn request_to_universal(&self, payload: Value) -> Result<UniversalRequest, TransformError> {
        let response_format_view: GoogleResponseFormatView =
            serde_json::from_value(payload.clone())
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        // Single parse: typed params now includes typed contents and generation_config
        let typed_params: GoogleParams = serde_json::from_value(payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        reject_google_provider_only_request(&typed_params)?;

        let model = typed_params.model.clone();

        // Extract typed contents (partial move - other fields remain accessible)
        let contents = typed_params.contents.ok_or_else(|| {
            TransformError::ToUniversalFailed("Google: missing 'contents' field".to_string())
        })?;

        let messages = <Vec<Message> as TryFromLLM<Vec<GoogleContent>>>::try_from(contents)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        // Extract params from generationConfig (now typed in params struct)
        let (temperature, top_p, top_k, max_tokens, stop, reasoning) =
            if let Some(config) = &typed_params.generation_config {
                let max_tokens = config.max_output_tokens;
                // Convert Google's thinkingConfig to ReasoningConfig
                // thinkingLevel: Gemini 3 (effort-based)
                // thinkingBudget: Gemini 2.5 (budget-based), 0 means disabled
                let reasoning = config.thinking_config.as_ref().map(|tc| {
                    if let Some(ref level) = tc.thinking_level {
                        // Gemini 3 style: thinkingLevel is canonical (effort-based)
                        let effort = thinking_level_to_effort(level);
                        let budget = effort_to_budget(effort, max_tokens);
                        ReasoningConfig {
                            enabled: Some(true),
                            effort: Some(effort),
                            budget_tokens: Some(budget),
                            canonical: Some(ReasoningCanonical::Effort),
                            ..Default::default()
                        }
                    } else {
                        // Gemini 2.5 style: thinkingBudget is canonical (budget-based)
                        let is_disabled = tc.thinking_budget == Some(0);
                        let budget_tokens = tc.thinking_budget;
                        let effort = budget_tokens.map(|b| budget_to_effort(b, max_tokens));
                        let canonical = if tc.thinking_budget.is_some() {
                            Some(ReasoningCanonical::GoogleThinkingBudget)
                        } else {
                            Some(ReasoningCanonical::GoogleIncludeThoughts)
                        };
                        ReasoningConfig {
                            enabled: Some(!is_disabled),
                            effort,
                            budget_tokens,
                            canonical,
                            ..Default::default()
                        }
                    }
                });
                let stop = config.stop_sequences.clone().filter(|s| !s.is_empty());
                (
                    config.temperature,
                    config.top_p,
                    config.top_k,
                    max_tokens,
                    stop,
                    reasoning,
                )
            } else {
                (None, None, None, None, None, None)
            };

        // Convert tools using typed conversions
        let tools = typed_params
            .tools
            .map(<Vec<UniversalTool> as TryFromLLM<Vec<_>>>::try_from)
            .transpose()
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        // Convert tool_choice from Google's ToolConfig
        let tool_choice = typed_params
            .tool_config
            .as_ref()
            .map(ToolChoiceConfig::from);

        let response_format = response_format_view.response_format();

        let mut params = UniversalParams {
            temperature,
            top_p,
            top_k,
            token_budget: max_tokens.map(TokenBudget::OutputTokens),
            stop,
            tools,
            tool_choice,
            response_format,
            seed: None, // Google doesn't support seed
            presence_penalty: None,
            frequency_penalty: None,
            stream: None, // Google uses endpoint-based streaming
            // New canonical fields - Google doesn't support most of these
            parallel_tool_calls: None,
            reasoning,
            metadata: None,
            store: None,
            conversation_reference: None,
            service_tier: typed_params.service_tier.map(service_tier_to_string),
            prompt_cache_key: None,
            logprobs: None,
            top_logprobs: None,
            extras: Default::default(),
        };

        // Use extras captured automatically via #[serde(flatten)]
        if !typed_params.extras.is_empty() {
            params.extras.insert(
                ProviderFormat::Google,
                typed_params.extras.into_iter().collect(),
            );
        }

        Ok(UniversalRequest {
            model,
            messages,
            params,
        })
    }

    fn request_from_universal(&self, req: &UniversalRequest) -> Result<Value, TransformError> {
        req.params.validate_reasoning_target(self.format())?;
        // Extract system messages (Google requires them in systemInstruction, not contents)
        validate_system_messages_have_no_audio(&req.messages)?;
        let mut messages = req.messages.clone();
        let system_contents = extract_system_messages(&mut messages);

        if messages.is_empty() {
            let reason = if system_contents.is_empty() {
                "Google requires at least one message in 'contents'.".to_string()
            } else {
                "Google requires at least one non-system message; a system prompt alone cannot be sent because Google stores system prompts in the top-level 'systemInstruction' field and requires at least one user or model message in 'contents'.".to_string()
            };
            return Err(TransformError::ValidationFailed {
                target: ProviderFormat::Google,
                reason,
            });
        }

        // Flatten consecutive messages of the same role (Google doesn't allow them)
        flatten_consecutive_messages(&mut messages);

        // Fill in tool names from preceding tool_calls — Google requires functionResponse.name
        // but some formats (e.g. OpenAI chat-completions role:tool) don't carry the function name
        fill_tool_names_from_context(&mut messages);

        let capabilities = GoogleCapabilities::detect(req.model.as_deref());
        if capabilities.requires_thought_signature_for_function_call_history {
            add_dummy_thought_signatures_for_transferred_function_call_history(&mut messages);
        }
        messages.retain(|message| !is_discovery_only_message(message));
        if messages.is_empty() {
            return Err(TransformError::ValidationFailed {
                target: ProviderFormat::Google,
                reason: "Google does not support dynamic tool discovery history without at least one non-discovery content message.".to_string(),
            });
        }

        // Convert messages to Google contents
        let google_contents: Vec<GoogleContent> =
            <Vec<GoogleContent> as TryFromLLM<Vec<Message>>>::try_from(messages)
                .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?;

        let mut obj = Map::new();

        // Insert model if present (though Google often uses URL-based model selection)
        if let Some(model) = &req.model {
            obj.insert("model".into(), Value::String(model.clone()));
        }

        obj.insert(
            "contents".into(),
            serde_json::to_value(google_contents)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
        );

        if let Some(extras) = req.params.extras.get(&ProviderFormat::ChatCompletions) {
            let view: ChatCompletionsLabelsView =
                serde_json::from_value(Value::Object(extras.clone())).map_err(|e| {
                    TransformError::FromUniversalFailed(format!(
                        "invalid Chat Completions extras: {e}"
                    ))
                })?;
            if let Some(labels) = view.labels {
                obj.insert(
                    "labels".into(),
                    serde_json::to_value(labels)
                        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
                );
            }
        }

        let service_tier =
            req.params
                .service_tier
                .as_deref()
                .and_then(|service_tier| match service_tier {
                    "fast" | "priority" => Some(ServiceTier::Priority),
                    "flex" => Some(ServiceTier::Flex),
                    "standard" | "standard_only" => Some(ServiceTier::Standard),
                    _ => None,
                });
        if let Some(service_tier) = service_tier {
            obj.insert(
                "serviceTier".into(),
                serde_json::to_value(service_tier)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            );
        }

        // Add systemInstruction if system messages were present
        if !system_contents.is_empty() {
            let system_text = system_contents
                .into_iter()
                .map(|c| match c {
                    UserContent::String(s) => s,
                    UserContent::Array(parts) => parts
                        .into_iter()
                        .filter_map(|p| {
                            if let crate::universal::UserContentPart::Text(t) = p {
                                Some(t.text)
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                })
                .collect::<Vec<_>>()
                .join("\n");

            obj.insert(
                "systemInstruction".into(),
                serde_json::json!({
                    "parts": [{"text": system_text}]
                }),
            );
        }

        // Build generationConfig if any params are set
        // Present even when disabled so an opt-out still builds generationConfig.
        let has_reasoning = req.params.reasoning.is_some();
        let has_response_format = req
            .params
            .response_format
            .as_ref()
            .map(|rf| rf.format_type.is_some())
            .unwrap_or(false);
        let has_params = req.params.temperature.is_some()
            || req.params.top_p.is_some()
            || req.params.top_k.is_some()
            || req.params.output_token_budget().is_some()
            || req.params.stop.is_some()
            || has_reasoning
            || has_response_format;

        if has_params {
            // Convert ReasoningConfig to Google's thinkingConfig
            // Use capabilities to determine whether to use thinkingLevel (Gemini 3) or thinkingBudget (Gemini 2.5)
            let thinking_config = req.params.reasoning.as_ref().and_then(|r| {
                let caps = GoogleCapabilities::detect(req.model.as_deref());

                if r.is_effectively_disabled() {
                    // An explicit opt-out must send thinkingBudget: 0, otherwise
                    // Google defaults thinking on. Gated to models that accept 0.
                    if r.enabled == Some(false)
                        && caps.thinking_style == GoogleThinkingStyle::ThinkingBudget
                        && supports_disabling_thinking(req.model.as_deref())
                    {
                        return Some(ThinkingConfig {
                            include_thoughts: Some(false),
                            thinking_budget: Some(0),
                            thinking_level: None,
                        });
                    }
                    // Gemini 3+ cannot turn thinking off, so an opt-out sends the lowest level.
                    if r.enabled == Some(false)
                        && caps.thinking_style == GoogleThinkingStyle::ThinkingLevelBased
                    {
                        let level = if caps.supports_minimal_thinking_level {
                            ThinkingLevel::Minimal
                        } else {
                            ThinkingLevel::Low
                        };
                        return Some(ThinkingConfig {
                            include_thoughts: None,
                            thinking_budget: None,
                            thinking_level: Some(level),
                        });
                    }
                    return None;
                }

                match caps.thinking_style {
                    GoogleThinkingStyle::ThinkingLevelBased => {
                        if r.canonical == Some(ReasoningCanonical::GoogleThinkingBudget)
                            && let Some(budget) = r.budget_tokens
                        {
                            return Some(ThinkingConfig {
                                include_thoughts: Some(true),
                                thinking_budget: Some(budget),
                                thinking_level: None,
                            });
                        }

                        if r.canonical == Some(ReasoningCanonical::GoogleIncludeThoughts) {
                            return Some(ThinkingConfig {
                                include_thoughts: Some(true),
                                thinking_budget: None,
                                thinking_level: None,
                            });
                        }

                        // Gemini 3: use thinkingLevel (effort-based) unless the source was
                        // Google's native thinkingBudget and must roundtrip unchanged.
                        // Gemini 4 rejects thinkingBudget on Vertex, so explicit budgets map
                        // to the level band Gemini 4 applies to them on the Gemini API.
                        let level = match (r.canonical, r.budget_tokens) {
                            (Some(ReasoningCanonical::BudgetTokens), Some(budget)) => {
                                budget_to_thinking_level(budget)
                            }
                            _ => r
                                .effort
                                .map(|effort| effort_to_thinking_level(effort, &caps))
                                .unwrap_or(ThinkingLevel::High),
                        };
                        Some(ThinkingConfig {
                            include_thoughts: Some(true),
                            thinking_budget: None,
                            thinking_level: Some(level),
                        })
                    }
                    GoogleThinkingStyle::ThinkingBudget | GoogleThinkingStyle::None => {
                        if r.canonical == Some(ReasoningCanonical::GoogleIncludeThoughts) {
                            return Some(ThinkingConfig {
                                include_thoughts: Some(true),
                                thinking_budget: None,
                                thinking_level: None,
                            });
                        }

                        // Gemini 2.5: use thinkingBudget (budget-based)
                        let budget = r.budget_tokens.unwrap_or(MIN_THINKING_BUDGET);
                        Some(ThinkingConfig {
                            include_thoughts: Some(true),
                            thinking_budget: Some(budget),
                            thinking_level: None,
                        })
                    }
                }
            });

            let stop_sequences = req.params.stop.clone();

            let mut config = GenerationConfig {
                temperature: req.params.temperature,
                top_p: req.params.top_p,
                top_k: req.params.top_k,
                max_output_tokens: req.params.output_token_budget(),
                stop_sequences,
                thinking_config,
                ..Default::default()
            };

            // Apply response format to generationConfig
            if let Some(format) = &req.params.response_format {
                let response_config = GenerationConfig::try_from(format)
                    .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?;
                config.response_mime_type = response_config.response_mime_type;
                config.generation_config_response_json_schema =
                    response_config.generation_config_response_json_schema;
                config.response_schema = response_config.response_schema;
            }

            obj.insert(
                "generationConfig".into(),
                serde_json::to_value(config)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            );
        }

        // Add tools if present.  FunctionDeclaration::try_from strips unsupported JSON Schema
        // keywords (e.g. `exclusiveMinimum`) from parametersJsonSchema during conversion.
        if let Some(tools) = &req.params.tools {
            let google_tools = <Vec<GoogleTool> as TryFromLLM<Vec<_>>>::try_from(tools.clone())
                .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?;
            if !google_tools.is_empty() {
                obj.insert(
                    "tools".into(),
                    serde_json::to_value(&google_tools)
                        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
                );
            }
        }

        // Add tool_choice if present
        if let Some(tool_choice) = &req.params.tool_choice
            && let Ok(tool_config) = ToolConfig::try_from(tool_choice)
        {
            obj.insert(
                "toolConfig".into(),
                serde_json::to_value(&tool_config)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
            );
        }

        // Merge back provider-specific extras (only for Google)
        if let Some(extras) = req.params.extras.get(&ProviderFormat::Google) {
            for (k, v) in extras {
                // Don't overwrite canonical fields we already handled
                if !obj.contains_key(k) {
                    obj.insert(k.clone(), v.clone());
                }
            }
        }

        Ok(Value::Object(obj))
    }

    fn apply_defaults(&self, req: &mut UniversalRequest) {
        // Google has no strict response-schema equivalent. Canonically drop it so
        // cross-provider semantic comparison does not treat this as a regression.
        if let Some(format) = &mut req.params.response_format
            && let Some(json_schema) = &mut format.json_schema
        {
            json_schema.strict = None;
        }
    }

    fn detect_response(&self, payload: &Value) -> bool {
        serde_json::from_value::<GenerateContentResponse>(payload.clone()).is_ok_and(|response| {
            response.candidates.is_some()
                || response
                    .prompt_feedback
                    .and_then(|feedback| feedback.block_reason)
                    .is_some()
        })
    }

    fn response_to_universal(&self, payload: Value) -> Result<UniversalResponse, TransformError> {
        let response: GenerateContentResponse = serde_json::from_value(payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        let mut messages = Vec::new();
        let mut finish_reasons = Vec::new();

        for candidate in response.candidates.iter().flatten() {
            reject_google_provider_only_candidate(candidate)?;
            if let Some(content) = &candidate.content {
                let universal = <Message as TryFromLLM<GoogleContent>>::try_from(content.clone())
                    .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
                messages.push(universal);
            }

            if let Some(reason) = candidate.finish_reason.as_ref().map(FinishReason::from) {
                finish_reasons.push(reason);
            }
        }

        let has_tool_calls = messages.iter().any(|m| {
            if let Message::Assistant {
                content: AssistantContent::Array(parts),
                ..
            } = m
            {
                parts
                    .iter()
                    .any(|p| matches!(p, AssistantContentPart::ToolCall { .. }))
            } else {
                false
            }
        });

        let prompt_was_blocked = response
            .prompt_feedback
            .as_ref()
            .and_then(|feedback| feedback.block_reason.as_ref())
            .is_some();

        if prompt_was_blocked && messages.is_empty() {
            messages.push(Message::Assistant {
                content: AssistantContent::Array(vec![]),
                id: None,
            });
            finish_reasons.push(FinishReason::ContentFilter);
        }

        let finish_reason = if has_tool_calls {
            Some(FinishReason::ToolCalls)
        } else {
            finish_reasons.first().cloned()
        };

        let usage = response.usage_metadata.as_ref().map(UniversalUsage::from);
        let served_service_tier = response
            .usage_metadata
            .as_ref()
            .and_then(|usage| usage.service_tier.clone())
            .map(served_service_tier_from_google);

        Ok(UniversalResponse {
            id: None, // Google doesn't include a top-level response ID
            id_format: None,
            model: response.model_version,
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
            .unwrap_or_else(|| "STOP".to_string());

        let candidates: Vec<Value> = if resp.messages.is_empty() && resp.finish_reason.is_some() {
            vec![serde_json::json!({
                "index": 0,
                "finishReason": finish_reason
            })]
        } else {
            let google_contents = resp
                .messages
                .iter()
                .filter(|message| !is_discovery_only_message(message))
                .map(|msg| {
                    <GoogleContent as TryFromLLM<Message>>::try_from(msg.clone())
                        .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))
                })
                .collect::<Result<Vec<_>, TransformError>>()?;

            google_contents
                .into_iter()
                .enumerate()
                .map(|(i, content)| {
                    let content_value = serde_json::to_value(&content)
                        .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;

                    Ok(serde_json::json!({
                        "index": i,
                        "content": content_value,
                        "finishReason": finish_reason
                    }))
                })
                .collect::<Result<Vec<_>, TransformError>>()?
        };

        let mut map = serde_json::Map::new();
        map.insert("candidates".into(), Value::Array(candidates));

        if let Some(model) = &resp.model {
            map.insert("modelVersion".into(), Value::String(model.clone()));
        }

        let service_tier = resp
            .served_service_tier
            .and_then(|service_tier| match service_tier {
                ServedServiceTier::Flex => Some(ServiceTier::Flex),
                ServedServiceTier::Priority => Some(ServiceTier::Priority),
                ServedServiceTier::Standard => Some(ServiceTier::Standard),
                ServedServiceTier::Unspecified => Some(ServiceTier::Unspecified),
                _ => None,
            });
        if resp.usage.is_some() || service_tier.is_some() {
            let mut metadata = resp
                .usage
                .as_ref()
                .map(UsageMetadata::from)
                .unwrap_or_default();
            metadata.service_tier = service_tier;
            let value = serde_json::to_value(&metadata)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
            map.insert("usageMetadata".into(), value);
        }

        Ok(Value::Object(map))
    }

    // =========================================================================
    // Streaming response handling
    // =========================================================================

    fn detect_stream_response(&self, payload: &Value) -> bool {
        serde_json::from_value::<GenerateContentResponse>(payload.clone()).is_ok_and(|response| {
            response.candidates.is_some()
                && response
                    .prompt_feedback
                    .and_then(|feedback| feedback.block_reason)
                    .is_none()
        })
    }

    fn stream_to_universal(
        &self,
        payload: Value,
    ) -> Result<Option<UniversalStreamChunk>, TransformError> {
        let typed_payload: GenerateContentResponse =
            serde_json::from_value(payload).map_err(|e| {
                TransformError::ToUniversalFailed(format!("failed to parse stream payload: {e}"))
            })?;
        let candidates = typed_payload
            .candidates
            .ok_or_else(|| TransformError::ToUniversalFailed("missing candidates".to_string()))?;

        let mut choices = Vec::new();

        for candidate in candidates {
            reject_google_provider_only_candidate(&candidate)?;
            let index = candidate.index.unwrap_or(0) as u32;
            let parts = candidate
                .content
                .and_then(|content| content.parts)
                .unwrap_or_default();
            for part in &parts {
                reject_google_provider_only_part(part)
                    .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
            }

            let mut text_segments = Vec::new();
            let mut reasoning = Vec::new();
            for part in &parts {
                let Some(text) = part.text.as_deref() else {
                    continue;
                };
                if part.thought == Some(true) {
                    reasoning.push(UniversalReasoningDelta {
                        content: Some(text.to_string()),
                    });
                } else {
                    text_segments.push(text);
                }
            }
            let text = text_segments.join("");
            let reasoning_signatures = parts
                .iter()
                .filter_map(|part| part.thought_signature.clone())
                .collect::<Vec<_>>();

            let response_id = typed_payload.response_id.as_deref();
            let mut tool_call_index = 0_u32;
            let tool_calls: Vec<UniversalToolCallDelta> = parts
                .iter()
                .filter_map(|part| {
                    part.function_call.as_ref().map(|function_call| {
                        let index = tool_call_index;
                        tool_call_index += 1;
                        UniversalToolCallDelta {
                            index: Some(index),
                            id: function_call.id.clone().or_else(|| {
                                Some(match response_id {
                                    Some(response_id) => {
                                        format!("{SYNTHETIC_CALL_ID_PREFIX}{response_id}_{index}")
                                    }
                                    None => format!("{SYNTHETIC_CALL_ID_PREFIX}{index}"),
                                })
                            }),
                            call_type: Some("function".to_string()),
                            custom_tool_call: None,
                            function: Some(UniversalToolFunctionDelta {
                                name: function_call.name.clone(),
                                arguments: function_call
                                    .args
                                    .as_ref()
                                    .map(|args| Value::Object(args.clone()).to_string()),
                            }),
                        }
                    })
                })
                .collect();

            let finish_reason = candidate
                .finish_reason
                .as_ref()
                .and_then(|reason| serde_json::to_value(reason).ok())
                .and_then(|reason| match reason {
                    Value::String(s) => Some(s),
                    _ => None,
                })
                .map(|reason| {
                    if tool_calls.is_empty() {
                        FinishReason::from_provider_string(&reason, self.format()).to_string()
                    } else {
                        FinishReason::ToolCalls.to_string()
                    }
                });

            let delta = UniversalStreamDelta {
                role: Some("assistant".to_string()),
                content: Some(text),
                tool_calls,
                reasoning,
                reasoning_signature: UniversalReasoningSignature::from_values(reasoning_signatures),
            };

            choices.push(UniversalStreamChoice {
                index,
                delta: Some(Value::from(delta)),
                finish_reason,
            });
        }

        let usage = typed_payload
            .usage_metadata
            .as_ref()
            .map(UniversalUsage::from);
        let model = typed_payload.model_version;
        let id = typed_payload.response_id;
        let served_service_tier = typed_payload
            .usage_metadata
            .as_ref()
            .and_then(|usage| usage.service_tier.clone())
            .map(served_service_tier_from_google);

        Ok(Some(
            UniversalStreamChunk::new(id, model, choices, None, usage)
                .with_served_service_tier(served_service_tier),
        ))
    }

    fn stream_from_universal(&self, chunk: &UniversalStreamChunk) -> Result<Value, TransformError> {
        let mut candidates: Vec<Value> = chunk
            .choices
            .iter()
            .map(|c| {
                let delta = c.delta_view();

                if delta.as_ref().is_some_and(|d| {
                    !d.reasoning.is_empty()
                        && matches!(
                            d.reasoning_signature,
                            Some(UniversalReasoningSignature::Multiple(_))
                        )
                }) {
                    return Err(TransformError::FromUniversalFailed(
                        "multiple reasoning signatures cannot be represented with one Google thought stream delta"
                            .to_string(),
                    ));
                }

                // Build parts array from text and tool_calls
                let mut parts: Vec<GoogleStreamPart> = Vec::new();

                let text = delta
                    .as_ref()
                    .and_then(|d| d.content.as_deref())
                    .unwrap_or("");
                let has_function_call_part = delta.as_ref().is_some_and(|d| {
                    d.tool_calls
                        .iter()
                        .any(|tool_call| tool_call.function.is_some())
                });
                let tool_call_signatures = if has_function_call_part {
                    let tool_call_count = delta
                        .as_ref()
                        .map(|d| {
                            d.tool_calls
                                .iter()
                                .filter(|tool_call| tool_call.function.is_some())
                                .count()
                        })
                        .unwrap_or_default();
                    match delta
                        .as_ref()
                        .and_then(|d| d.reasoning_signature.as_ref())
                    {
                        Some(UniversalReasoningSignature::Single(signature)) => {
                            Some(vec![signature.clone(); tool_call_count])
                        }
                        Some(UniversalReasoningSignature::Multiple(signatures)) => {
                            if signatures.len() != tool_call_count {
                                return Err(TransformError::FromUniversalFailed(format!(
                                    "reasoning_signature contains {} entries for {} function tool calls",
                                    signatures.len(),
                                    tool_call_count
                                )));
                            }
                            Some(signatures.clone())
                        }
                        None => None,
                    }
                } else {
                    None
                };
                let text_reasoning_signatures = delta
                    .as_ref()
                    .and_then(|d| d.reasoning_signature.as_ref())
                    .map(|signature| match signature {
                        UniversalReasoningSignature::Single(signature) => vec![signature.clone()],
                        UniversalReasoningSignature::Multiple(signatures) => signatures.clone(),
                    })
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|_| {
                        delta.as_ref().is_none_or(|d| {
                            !has_function_call_part && (!text.is_empty() || d.reasoning.is_empty())
                        })
                    })
                    .collect::<Vec<_>>();

                if let Some(ref d) = delta {
                    let reasoning_texts: Vec<&str> = d
                        .reasoning
                        .iter()
                        .filter_map(|reasoning| {
                            reasoning.content.as_deref().filter(|s| !s.is_empty())
                        })
                        .collect();
                    let thought_reasoning_signature = d
                        .reasoning_signature
                        .as_ref()
                        .and_then(UniversalReasoningSignature::first)
                        .filter(|_| {
                            !reasoning_texts.is_empty()
                                && text.is_empty()
                                && !has_function_call_part
                        });

                    for (index, text) in reasoning_texts.iter().enumerate() {
                        let mut thought_part = GoogleStreamPart {
                            text: Some((*text).to_string()),
                            thought: Some(true),
                            ..Default::default()
                        };
                        if index == reasoning_texts.len() - 1
                            && let Some(signature) = thought_reasoning_signature {
                                thought_part.thought_signature = Some(signature.to_string());
                            }
                        parts.push(thought_part);
                    }
                }

                // Add text part if present, carrying thoughtSignature when there are no tool calls
                if text_reasoning_signatures.len() > 1 {
                    for signature in &text_reasoning_signatures {
                        parts.push(GoogleStreamPart {
                            text: Some(String::new()),
                            thought: Some(true),
                            thought_signature: Some(signature.clone()),
                            ..Default::default()
                        });
                    }
                }

                if !text.is_empty() || text_reasoning_signatures.len() == 1 {
                    let mut text_part = GoogleStreamPart {
                        text: Some(text.to_string()),
                        ..Default::default()
                    };
                    if text_reasoning_signatures.len() == 1 {
                        let signature = text_reasoning_signatures.first();
                        if let Some(signature) = signature {
                        text_part.thought_signature = Some(signature.to_string());
                        }
                    }
                    parts.push(text_part);
                }

                // Add functionCall parts from tool_calls
                if let Some(ref d) = delta {
                    let mut tool_call_index = 0;
                    for tc in &d.tool_calls {
                        if let Some(ref func) = tc.function {
                            let mut function_call = Map::new();
                            if let Some(ref name) = func.name {
                                function_call.insert("name".into(), Value::String(name.clone()));
                            }
                            if let Some(ref id) = tc.id {
                                function_call.insert("id".into(), Value::String(id.clone()));
                            }
                            if let Some(ref args) = func.arguments {
                                if args.is_empty() {
                                    function_call.insert("args".into(), serde_json::json!({}));
                                } else if let Ok(args_val) = serde_json::from_str::<Value>(args) {
                                    function_call.insert("args".into(), args_val);
                                }
                            }
                            let mut part = GoogleStreamPart {
                                function_call: Some(function_call),
                                ..Default::default()
                            };
                            if let Some(signature) = tool_call_signatures
                                .as_ref()
                                .and_then(|signatures| signatures.get(tool_call_index))
                            {
                                part.thought_signature = Some(signature.to_string());
                            }
                            parts.push(part);
                            tool_call_index += 1;
                        }
                    }
                }

                // Ensure at least one empty text part if no parts
                if parts.is_empty() {
                    parts.push(GoogleStreamPart {
                        text: Some(String::new()),
                        ..Default::default()
                    });
                }

                let finish_reason = c.finish_reason.as_ref().map(|r| {
                    let fr: FinishReason = r.parse().unwrap_or(FinishReason::Other(r.clone()));
                    fr.to_provider_string(self.format()).to_string()
                });

                let mut candidate_map = serde_json::Map::new();
                candidate_map.insert("index".into(), serde_json::json!(c.index));
                candidate_map.insert(
                    "content".into(),
                    serde_json::json!({
                        "parts": parts,
                        "role": "model"
                    }),
                );

                if let Some(reason) = finish_reason {
                    candidate_map.insert("finishReason".into(), Value::String(reason.to_string()));
                }

                Ok(Value::Object(candidate_map))
            })
            .collect::<Result<Vec<_>, TransformError>>()?;

        if chunk.is_keep_alive() || candidates.is_empty() {
            candidates.push(serde_json::json!({
                "index": 0,
                "content": {
                    "parts": [{"text": ""}],
                    "role": "model"
                }
            }));
        }

        let mut map = serde_json::Map::new();
        map.insert("candidates".into(), Value::Array(candidates));

        if let Some(ref id) = chunk.id {
            map.insert("responseId".into(), Value::String(id.clone()));
        }
        if let Some(ref model) = chunk.model {
            map.insert("modelVersion".into(), Value::String(model.clone()));
        }
        let service_tier = chunk
            .served_service_tier
            .and_then(|service_tier| match service_tier {
                ServedServiceTier::Flex => Some(ServiceTier::Flex),
                ServedServiceTier::Priority => Some(ServiceTier::Priority),
                ServedServiceTier::Standard => Some(ServiceTier::Standard),
                ServedServiceTier::Unspecified => Some(ServiceTier::Unspecified),
                _ => None,
            });
        if chunk.usage.is_some() || service_tier.is_some() {
            let mut metadata = chunk
                .usage
                .as_ref()
                .map(UsageMetadata::from)
                .unwrap_or_default();
            metadata.service_tier = service_tier;
            let value = serde_json::to_value(&metadata)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
            map.insert("usageMetadata".into(), value);
        }

        Ok(Value::Object(map))
    }
}

/// Build a tool_call_id → tool_name map from assistant messages and use it to
/// fill in empty tool names on Tool messages. Google requires `functionResponse.name`
/// but formats like OpenAI chat-completions don't include the name on tool result
/// messages — only the preceding assistant message has it.
fn fill_tool_names_from_context(messages: &mut [Message]) {
    let mut id_to_name: std::collections::HashMap<String, String> = Default::default();
    for msg in messages.iter() {
        if let Message::Assistant {
            content: AssistantContent::Array(parts),
            ..
        } = msg
        {
            for part in parts {
                if let AssistantContentPart::ToolCall {
                    tool_call_id,
                    tool_name,
                    ..
                } = part
                    && !tool_name.is_empty()
                {
                    id_to_name.insert(tool_call_id.clone(), tool_name.clone());
                }
            }
        }
    }
    for msg in messages.iter_mut() {
        if let Message::Tool { content } = msg {
            for part in content.iter_mut() {
                if let ToolContentPart::ToolResult(result) = part
                    && result.tool_name.is_empty()
                    && let Some(name) = id_to_name.get(&result.tool_call_id)
                {
                    result.tool_name = name.clone();
                }
            }
        }
    }
}

const GOOGLE_DUMMY_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

fn add_dummy_thought_signatures_for_transferred_function_call_history(messages: &mut [Message]) {
    let Some(current_turn_start) = messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))
    else {
        return;
    };

    let mut later_tool_result_ids = std::collections::HashSet::new();
    let mut index = messages.len();
    while index > current_turn_start + 1 {
        index -= 1;

        match &mut messages[index] {
            Message::Tool { content } => {
                for part in content {
                    if let ToolContentPart::ToolResult(result) = part {
                        later_tool_result_ids.insert(result.tool_call_id.clone());
                    }
                }
            }
            Message::Assistant {
                content: AssistantContent::Array(parts),
                ..
            } => {
                let first_paired_call = parts.iter_mut().find(|part| {
                    if let AssistantContentPart::ToolCall { tool_call_id, .. } = part {
                        later_tool_result_ids.contains(tool_call_id)
                    } else {
                        false
                    }
                });

                if let Some(AssistantContentPart::ToolCall {
                    encrypted_content, ..
                }) = first_paired_call
                    && encrypted_content.is_none()
                {
                    // Google documents this dummy signature for transferred function-call
                    // history. Only the first functionCall in a step is validated; native
                    // Gemini parallel siblings should remain unsigned if returned that way.
                    *encrypted_content = Some(GOOGLE_DUMMY_THOUGHT_SIGNATURE.to_string());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processing::transform::{
        TransformResult, transform_request, transform_response, transform_stream_chunk,
    };
    use crate::providers::google::GenerateContentRequest;
    use crate::providers::google::generated::{ImageMimeType, MediaProcessing};
    use crate::serde_json::json;
    use crate::universal::ReasoningEffort;
    use crate::universal::request::ToolChoiceMode;
    use bytes::Bytes;

    #[test]
    fn test_google_detect_request() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Hello"}]
            }]
        });
        assert!(adapter.detect_request(&payload));
    }

    #[test]
    fn test_google_rejects_developer_audio_before_system_extraction() {
        let adapter = GoogleAdapter;
        let req = UniversalRequest {
            model: Some("gemini-3.5-flash".to_string()),
            messages: vec![
                Message::Developer {
                    content: UserContent::Array(vec![crate::universal::UserContentPart::Audio {
                        data: "UklGRg==".to_string(),
                        format: crate::universal::AudioFormat::Wav,
                    }]),
                },
                Message::User {
                    content: UserContent::String("Hello".to_string()),
                },
            ],
            params: UniversalParams::default(),
        };

        let error = adapter.request_from_universal(&req).unwrap_err();
        assert!(error.to_string().contains("Lingua audio content"));
    }

    #[test]
    fn test_google_passthrough() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Hello"}]
            }],
            "generationConfig": {
                "temperature": 0.7,
                "maxOutputTokens": 1024
            }
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        // Use approximate comparison due to f32->f64 conversion precision
        assert!((universal.params.temperature.unwrap() - 0.7).abs() < 0.001);
        assert_eq!(
            universal.params.token_budget,
            Some(TokenBudget::OutputTokens(1024))
        );

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        let reconstructed: GenerateContentRequest =
            serde_json::from_value(reconstructed).expect("request should deserialize");
        assert!(reconstructed.contents.is_some());
        assert!(reconstructed.generation_config.is_some());
    }

    #[test]
    fn test_google_request_preserves_service_tier() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Hello"}]
            }],
            "serviceTier": "priority"
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        assert_eq!(universal.params.service_tier.as_deref(), Some("priority"));

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        assert_eq!(reconstructed["serviceTier"], json!("priority"));
    }

    #[test]
    fn test_google_same_provider_preserves_budget_based_thinking_config_for_gemini_3() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "model": "gemini-3.5-flash",
            "contents": [{
                "role": "user",
                "parts": [{"text": "Return JSON."}]
            }],
            "generationConfig": {
                "maxOutputTokens": 2048,
                "thinkingConfig": {
                    "thinkingBudget": 1024,
                    "includeThoughts": true
                }
            }
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let reasoning = universal.params.reasoning.as_ref().unwrap();
        assert_eq!(
            reasoning.canonical,
            Some(ReasoningCanonical::GoogleThinkingBudget)
        );
        assert_eq!(reasoning.budget_tokens, Some(1024));

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        let reconstructed: GenerateContentRequest =
            serde_json::from_value(reconstructed).expect("request should deserialize");
        let thinking_config = reconstructed
            .generation_config
            .and_then(|config| config.thinking_config)
            .expect("thinkingConfig should be present");

        assert_eq!(thinking_config.thinking_budget, Some(1024));
        assert_eq!(thinking_config.include_thoughts, Some(true));
        assert_eq!(thinking_config.thinking_level, None);
    }

    #[test]
    fn test_google_same_provider_preserves_include_thoughts_without_budget_for_gemini_3() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "model": "gemini-3.5-flash",
            "contents": [{
                "role": "user",
                "parts": [{"text": "Return JSON."}]
            }],
            "generationConfig": {
                "maxOutputTokens": 2048,
                "thinkingConfig": {
                    "includeThoughts": true
                }
            }
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let reasoning = universal.params.reasoning.as_ref().unwrap();
        assert_eq!(
            reasoning.canonical,
            Some(ReasoningCanonical::GoogleIncludeThoughts)
        );
        assert_eq!(reasoning.budget_tokens, None);

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        let reconstructed: GenerateContentRequest =
            serde_json::from_value(reconstructed).expect("request should deserialize");
        let thinking_config = reconstructed
            .generation_config
            .and_then(|config| config.thinking_config)
            .expect("thinkingConfig should be present");

        assert_eq!(thinking_config.include_thoughts, Some(true));
        assert_eq!(thinking_config.thinking_budget, None);
        assert_eq!(thinking_config.thinking_level, None);
    }

    // A universal request with reasoning explicitly off (enabled: false), as the
    // prompt UI opt-out and the reasoning_budget: 0 workaround both produce.
    fn gemini_reasoning_off(model: &str) -> UniversalRequest {
        let mut universal = GoogleAdapter
            .request_to_universal(json!({
                "model": model,
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
            }))
            .unwrap();
        universal.params.reasoning = Some(ReasoningConfig {
            enabled: Some(false),
            ..Default::default()
        });
        universal
    }

    // BT-4707: explicit reasoning opt-out on 2.5 Flash must send thinkingBudget: 0.
    #[test]
    fn test_google_flash_reasoning_off_emits_thinking_budget_zero() {
        let universal = gemini_reasoning_off("gemini-2.5-flash");
        let reconstructed = GoogleAdapter.request_from_universal(&universal).unwrap();
        let reconstructed: GenerateContentRequest =
            serde_json::from_value(reconstructed).expect("request should deserialize");
        let thinking_config = reconstructed
            .generation_config
            .and_then(|config| config.thinking_config)
            .expect("thinkingConfig should be present for an explicit opt-out on Flash");

        assert_eq!(thinking_config.thinking_budget, Some(0));
        assert_eq!(thinking_config.include_thoughts, Some(false));
    }

    // 2.5 Pro can't disable thinking (rejects 0), so no thinkingConfig is emitted.
    #[test]
    fn test_google_pro_reasoning_off_does_not_emit_budget_zero() {
        let universal = gemini_reasoning_off("gemini-2.5-pro");
        let reconstructed = GoogleAdapter.request_from_universal(&universal).unwrap();
        let reconstructed: GenerateContentRequest =
            serde_json::from_value(reconstructed).expect("request should deserialize");

        assert!(
            reconstructed
                .generation_config
                .and_then(|config| config.thinking_config)
                .is_none(),
            "Pro must not receive a thinkingBudget: 0"
        );
    }

    #[test]
    fn test_google_gemini_3_uses_thinking_level_for_generic_budget_canonical_reasoning() {
        let adapter = GoogleAdapter;
        let req = UniversalRequest {
            model: Some("gemini-3.5-flash".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Return JSON.".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(ReasoningEffort::Medium),
                    budget_tokens: Some(1024),
                    canonical: Some(ReasoningCanonical::BudgetTokens),
                    ..Default::default()
                }),
                token_budget: Some(TokenBudget::OutputTokens(2048)),
                ..Default::default()
            },
        };

        let payload = adapter.request_from_universal(&req).unwrap();
        let typed: GenerateContentRequest =
            serde_json::from_value(payload).expect("request should deserialize");
        let thinking_config = typed
            .generation_config
            .and_then(|config| config.thinking_config)
            .expect("thinkingConfig should be present");

        assert_eq!(thinking_config.thinking_budget, None);
        assert_eq!(thinking_config.include_thoughts, Some(true));
        assert_eq!(thinking_config.thinking_level, Some(ThinkingLevel::Low));
    }

    fn chat_completions_to_google_thinking_config(
        mut chat_request: Value,
    ) -> Option<ThinkingConfig> {
        chat_request["messages"] = json!([{"role": "user", "content": "hi"}]);
        let universal = crate::providers::openai::adapter::OpenAIAdapter
            .request_to_universal(chat_request)
            .unwrap();
        let payload = GoogleAdapter.request_from_universal(&universal).unwrap();
        let typed: GenerateContentRequest =
            serde_json::from_value(payload).expect("request should deserialize");
        typed
            .generation_config
            .and_then(|config| config.thinking_config)
    }

    // GATE-123: Gemini 3+ must always get a thinkingLevel. Gemini 4 rejects
    // thinkingBudget on Vertex and treats budgets <= 1024 as no thinking on the
    // Gemini API. Mirrors the legacy proxy mapping.
    #[test]
    fn test_google_gemini_3_plus_chat_completions_reasoning_maps_to_thinking_level() {
        let cases = [
            (
                json!({"model": "gemini-4-argon", "reasoning_effort": "high"}),
                Some(ThinkingLevel::High),
            ),
            (
                json!({"model": "gemini-4-argon", "reasoning_effort": "xhigh"}),
                Some(ThinkingLevel::High),
            ),
            (
                json!({"model": "gemini-4-hydrogen", "reasoning_effort": "xhigh"}),
                Some(ThinkingLevel::Xhigh),
            ),
            (
                json!({"model": "publishers/google/models/gemini-4-hydrogen", "reasoning_effort": "high"}),
                Some(ThinkingLevel::High),
            ),
            (
                json!({"model": "gemini-4-argon", "reasoning_effort": "medium"}),
                Some(ThinkingLevel::Medium),
            ),
            (
                json!({"model": "gemini-4-argon", "reasoning_effort": "minimal"}),
                Some(ThinkingLevel::Low),
            ),
            (
                json!({"model": "gemini-3.8-flash", "reasoning_effort": "minimal"}),
                Some(ThinkingLevel::Low),
            ),
            (
                json!({"model": "gemini-3.5-flash", "reasoning_effort": "minimal"}),
                Some(ThinkingLevel::Minimal),
            ),
            (
                json!({"model": "publishers/google/models/gemini-3-flash-preview", "reasoning_effort": "minimal"}),
                Some(ThinkingLevel::Minimal),
            ),
            (
                json!({"model": "publishers/google/models/gemini-3.1-pro", "reasoning_effort": "minimal"}),
                Some(ThinkingLevel::Low),
            ),
            (
                json!({"model": "gemini-4-argon", "reasoning_enabled": true, "reasoning_budget": 1024}),
                Some(ThinkingLevel::Low),
            ),
            (
                json!({"model": "gemini-4-argon", "reasoning_budget": 8000}),
                Some(ThinkingLevel::Medium),
            ),
            (
                json!({"model": "publishers/google/models/gemini-4-argon", "reasoning_budget": 24576}),
                Some(ThinkingLevel::High),
            ),
            (
                json!({"model": "gemini-4-argon", "reasoning_budget": 2000, "max_tokens": 2048}),
                Some(ThinkingLevel::Low),
            ),
            (
                json!({"model": "gemini-3.5-flash", "reasoning_effort": "none"}),
                Some(ThinkingLevel::Minimal),
            ),
            (
                json!({"model": "gemini-3.1-pro", "reasoning_effort": "none"}),
                Some(ThinkingLevel::Low),
            ),
        ];

        for (chat_request, expected_level) in cases {
            let thinking_config = chat_completions_to_google_thinking_config(chat_request.clone())
                .unwrap_or_else(|| panic!("thinkingConfig missing for {chat_request}"));
            assert_eq!(thinking_config.thinking_budget, None, "{chat_request}");
            assert_eq!(
                thinking_config.include_thoughts,
                Some(true),
                "{chat_request}"
            );
            assert_eq!(
                thinking_config.thinking_level, expected_level,
                "{chat_request}"
            );
        }
    }

    #[test]
    fn test_google_roundtrip_preserves_minimal_only_where_supported() {
        for (model, expected_level) in [
            ("gemini-3.5-flash", ThinkingLevel::Minimal),
            ("gemini-3.8-flash", ThinkingLevel::Low),
        ] {
            let universal = GoogleAdapter
                .request_to_universal(json!({
                    "model": model,
                    "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                    "generationConfig": {"thinkingConfig": {"thinkingLevel": "MINIMAL"}}
                }))
                .unwrap();
            let payload = GoogleAdapter.request_from_universal(&universal).unwrap();
            let typed: GenerateContentRequest =
                serde_json::from_value(payload).expect("request should deserialize");
            let level = typed
                .generation_config
                .and_then(|config| config.thinking_config)
                .and_then(|config| config.thinking_level);
            assert_eq!(level, Some(expected_level), "{model}");
        }
    }

    #[test]
    fn test_google_roundtrip_preserves_xhigh_only_where_supported() {
        for (model, expected_level) in [
            ("gemini-4-hydrogen", ThinkingLevel::Xhigh),
            ("gemini-4-neon", ThinkingLevel::Xhigh),
            (
                "publishers/google/models/gemini-4-neon",
                ThinkingLevel::Xhigh,
            ),
            ("gemini-4-argon", ThinkingLevel::High),
        ] {
            let universal = GoogleAdapter
                .request_to_universal(json!({
                    "model": model,
                    "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                    "generationConfig": {"thinkingConfig": {"thinkingLevel": "XHIGH"}}
                }))
                .unwrap();
            let payload = GoogleAdapter.request_from_universal(&universal).unwrap();
            let typed: GenerateContentRequest =
                serde_json::from_value(payload).expect("request should deserialize");
            let level = typed
                .generation_config
                .and_then(|config| config.thinking_config)
                .and_then(|config| config.thinking_level);
            assert_eq!(level, Some(expected_level), "{model}");
        }
    }

    #[test]
    fn test_google_gemini_3_plus_reasoning_off_emits_lowest_thinking_level() {
        for (chat_request, expected_level) in [
            (
                json!({"model": "gemini-4-argon", "reasoning_enabled": false}),
                ThinkingLevel::Low,
            ),
            (
                json!({"model": "publishers/google/models/gemini-4-argon", "reasoning_budget": 0}),
                ThinkingLevel::Low,
            ),
            (
                json!({"model": "gemini-3.8-flash", "reasoning_enabled": false}),
                ThinkingLevel::Low,
            ),
            (
                json!({"model": "gemini-3.5-flash-lite", "reasoning_enabled": false}),
                ThinkingLevel::Minimal,
            ),
            (
                json!({"model": "publishers/google/models/gemini-3.1-flash-lite", "reasoning_budget": 0}),
                ThinkingLevel::Minimal,
            ),
        ] {
            let thinking_config = chat_completions_to_google_thinking_config(chat_request.clone())
                .unwrap_or_else(|| panic!("thinkingConfig missing for {chat_request}"));
            assert_eq!(
                thinking_config,
                ThinkingConfig {
                    include_thoughts: None,
                    thinking_budget: None,
                    thinking_level: Some(expected_level),
                },
                "{chat_request}"
            );
        }
    }

    #[test]
    fn test_google_gemini_2_5_chat_completions_reasoning_still_uses_budget() {
        let thinking_config = chat_completions_to_google_thinking_config(
            json!({"model": "gemini-2.5-flash", "reasoning_enabled": true, "reasoning_budget": 1024}),
        )
        .expect("thinkingConfig should be present");
        assert_eq!(thinking_config.thinking_budget, Some(1024));
        assert_eq!(thinking_config.thinking_level, None);
    }

    #[test]
    fn test_google_preserves_extras() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Hello"}]
            }],
            "safetySettings": [{"category": "HARM_CATEGORY_HARASSMENT", "threshold": "BLOCK_NONE"}]
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        // safetySettings is a known key, so it won't be in extras
        // but it should be preserved through serialization

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        let reconstructed: GenerateContentRequest =
            serde_json::from_value(reconstructed).expect("request should deserialize");
        assert!(reconstructed.contents.is_some());
    }

    #[test]
    fn test_google_tool_choice_to_universal() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Hello"}]
            }],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "AUTO"
                }
            }
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let tool_choice = universal.params.tool_choice.unwrap();
        assert_eq!(tool_choice.mode, Some(ToolChoiceMode::Auto));
    }

    #[test]
    fn test_google_tool_choice_from_universal() {
        let adapter = GoogleAdapter;
        let req = UniversalRequest {
            model: None,
            messages: vec![Message::User {
                content: UserContent::String("Hello".into()),
            }],
            params: UniversalParams {
                tool_choice: Some(ToolChoiceConfig {
                    mode: Some(ToolChoiceMode::Required),
                    tool_name: None,
                }),
                ..Default::default()
            },
        };

        let payload = adapter.request_from_universal(&req).unwrap();
        let typed_payload: crate::providers::google::generated::GenerateContentRequest =
            serde_json::from_value(payload).expect("request should deserialize");
        let mode = typed_payload
            .tool_config
            .and_then(|tool_config| tool_config.function_calling_config)
            .and_then(|config| config.mode);
        assert_eq!(
            mode,
            Some(crate::providers::google::generated::FunctionCallingConfigMode::Any)
        );
    }

    #[test]
    fn test_google_marks_transferred_function_call_history() {
        let adapter = GoogleAdapter;
        let req = UniversalRequest {
            model: Some("gemini-3.5-flash".to_string()),
            messages: vec![
                Message::User {
                    content: UserContent::String("List databases.".to_string()),
                },
                Message::Assistant {
                    id: None,
                    content: AssistantContent::Array(vec![AssistantContentPart::ToolCall {
                        tool_call_id: "call_1".to_string(),
                        tool_name: "list_databases".to_string(),
                        arguments: crate::universal::message::ToolCallArguments::from(
                            "{}".to_string(),
                        ),
                        encrypted_content: None,
                        provider_options: None,
                        status: None,
                        caller: None,
                        provider_executed: None,
                    }]),
                },
                Message::Tool {
                    content: vec![ToolContentPart::ToolResult(
                        crate::universal::message::ToolResultContentPart {
                            tool_call_id: "call_1".to_string(),
                            tool_name: "list_databases".to_string(),
                            output: json!({"databases": ["admin", "config", "local"]}),
                            custom_tool_call: None,
                            caller: None,
                            provider_options: None,
                        },
                    )],
                },
            ],
            params: UniversalParams::default(),
        };

        let payload = adapter.request_from_universal(&req).unwrap();
        let typed_payload: GenerateContentRequest =
            serde_json::from_value(payload).expect("request should deserialize");
        let contents = typed_payload.contents.expect("contents should be present");

        let mut function_call_signature = None;
        let mut function_response_name = None;
        for content in contents {
            for part in content.parts.unwrap_or_default() {
                if part.function_call.is_some() {
                    function_call_signature = part.thought_signature;
                }
                if let Some(function_response) = part.function_response {
                    function_response_name = function_response.name;
                }
            }
        }

        assert_eq!(
            function_call_signature.as_deref(),
            Some(GOOGLE_DUMMY_THOUGHT_SIGNATURE)
        );
        assert_eq!(function_response_name.as_deref(), Some("list_databases"));
    }

    #[test]
    fn test_google_preserves_parallel_transferred_function_call_history() {
        let adapter = GoogleAdapter;
        let req = UniversalRequest {
            model: Some("gemini-3.5-flash".to_string()),
            messages: vec![
                Message::User {
                    content: UserContent::String(
                        "Check the weather in Paris and London.".to_string(),
                    ),
                },
                Message::Assistant {
                    id: None,
                    content: AssistantContent::Array(vec![
                        AssistantContentPart::ToolCall {
                            tool_call_id: "call_paris".to_string(),
                            tool_name: "get_current_temperature".to_string(),
                            arguments: crate::universal::message::ToolCallArguments::from(
                                r#"{"location":"Paris"}"#.to_string(),
                            ),
                            encrypted_content: None,
                            provider_options: None,
                            status: None,
                            caller: None,
                            provider_executed: None,
                        },
                        AssistantContentPart::ToolCall {
                            tool_call_id: "call_london".to_string(),
                            tool_name: "get_current_temperature".to_string(),
                            arguments: crate::universal::message::ToolCallArguments::from(
                                r#"{"location":"London"}"#.to_string(),
                            ),
                            encrypted_content: None,
                            provider_options: None,
                            status: None,
                            caller: None,
                            provider_executed: None,
                        },
                    ]),
                },
                Message::Tool {
                    content: vec![
                        ToolContentPart::ToolResult(
                            crate::universal::message::ToolResultContentPart {
                                tool_call_id: "call_paris".to_string(),
                                tool_name: "get_current_temperature".to_string(),
                                output: json!({"temp": "15C"}),
                                custom_tool_call: None,
                                caller: None,
                                provider_options: None,
                            },
                        ),
                        ToolContentPart::ToolResult(
                            crate::universal::message::ToolResultContentPart {
                                tool_call_id: "call_london".to_string(),
                                tool_name: "get_current_temperature".to_string(),
                                output: json!({"temp": "12C"}),
                                custom_tool_call: None,
                                caller: None,
                                provider_options: None,
                            },
                        ),
                    ],
                },
            ],
            params: UniversalParams::default(),
        };

        let payload = adapter.request_from_universal(&req).unwrap();
        let typed_payload: GenerateContentRequest =
            serde_json::from_value(payload).expect("request should deserialize");
        let contents = typed_payload.contents.expect("contents should be present");

        let function_call_signatures: Vec<_> = contents
            .iter()
            .flat_map(|content| content.parts.as_deref().unwrap_or(&[]))
            .filter(|part| part.function_call.is_some())
            .map(|part| part.thought_signature.as_deref())
            .collect();
        let function_response_count = contents
            .iter()
            .flat_map(|content| content.parts.as_deref().unwrap_or(&[]))
            .filter(|part| part.function_response.is_some())
            .count();

        assert_eq!(
            function_call_signatures,
            vec![Some(GOOGLE_DUMMY_THOUGHT_SIGNATURE), None]
        );
        assert_eq!(function_response_count, 2);
    }

    #[test]
    fn test_google_preserves_native_parallel_function_call_signatures() {
        let adapter = GoogleAdapter;
        let req = UniversalRequest {
            model: Some("gemini-3.5-flash".to_string()),
            messages: vec![
                Message::User {
                    content: UserContent::String(
                        "Check the weather in Paris and London.".to_string(),
                    ),
                },
                Message::Assistant {
                    id: None,
                    content: AssistantContent::Array(vec![
                        AssistantContentPart::ToolCall {
                            tool_call_id: "call_paris".to_string(),
                            tool_name: "get_current_temperature".to_string(),
                            arguments: crate::universal::message::ToolCallArguments::from(
                                r#"{"location":"Paris"}"#.to_string(),
                            ),
                            encrypted_content: Some("real_google_signature".to_string()),
                            provider_options: None,
                            status: None,
                            caller: None,
                            provider_executed: None,
                        },
                        AssistantContentPart::ToolCall {
                            tool_call_id: "call_london".to_string(),
                            tool_name: "get_current_temperature".to_string(),
                            arguments: crate::universal::message::ToolCallArguments::from(
                                r#"{"location":"London"}"#.to_string(),
                            ),
                            encrypted_content: None,
                            provider_options: None,
                            status: None,
                            caller: None,
                            provider_executed: None,
                        },
                    ]),
                },
                Message::Tool {
                    content: vec![
                        ToolContentPart::ToolResult(
                            crate::universal::message::ToolResultContentPart {
                                tool_call_id: "call_paris".to_string(),
                                tool_name: "get_current_temperature".to_string(),
                                output: json!({"temp": "15C"}),
                                custom_tool_call: None,
                                caller: None,
                                provider_options: None,
                            },
                        ),
                        ToolContentPart::ToolResult(
                            crate::universal::message::ToolResultContentPart {
                                tool_call_id: "call_london".to_string(),
                                tool_name: "get_current_temperature".to_string(),
                                output: json!({"temp": "12C"}),
                                custom_tool_call: None,
                                caller: None,
                                provider_options: None,
                            },
                        ),
                    ],
                },
            ],
            params: UniversalParams::default(),
        };

        let payload = adapter.request_from_universal(&req).unwrap();
        let typed_payload: GenerateContentRequest =
            serde_json::from_value(payload).expect("request should deserialize");
        let contents = typed_payload.contents.expect("contents should be present");

        let function_call_signatures: Vec<_> = contents
            .iter()
            .flat_map(|content| content.parts.as_deref().unwrap_or(&[]))
            .filter(|part| part.function_call.is_some())
            .map(|part| part.thought_signature.as_deref())
            .collect();

        assert_eq!(
            function_call_signatures,
            vec![Some("real_google_signature"), None]
        );
    }

    #[test]
    fn test_google_response_model_version_roundtrip() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "modelVersion": "gemini-1.5",
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{"text": "Hi"}]
                },
                "finishReason": "STOP"
            }]
        });

        let universal = adapter.response_to_universal(payload).unwrap();
        assert_eq!(universal.model, Some("gemini-1.5".into()));

        let back = adapter.response_from_universal(&universal).unwrap();
        let back_typed: GenerateContentResponse =
            serde_json::from_value(back).expect("response should deserialize");
        assert_eq!(back_typed.model_version.as_deref(), Some("gemini-1.5"));
    }

    #[test]
    fn test_google_stream_tool_call_sets_tool_calls_finish_reason() {
        let adapter = GoogleAdapter;
        let args: Map<String, Value> = serde_json::from_value(json!({})).unwrap();
        let payload = json!({
            "responseId": "response_123",
            "candidates": [{
                "index": 0,
                "content": {
                    "role": "model",
                    "parts": [{
                        "thoughtSignature": "thought_signature_123",
                        "functionCall": {
                            "name": "get_summary",
                            "args": args
                        }
                    }]
                },
                "finishReason": "STOP"
            }]
        });

        let chunk = adapter
            .stream_to_universal(payload)
            .unwrap()
            .expect("stream chunk should be present");
        let choice = chunk.choices.first().expect("choice should be present");
        let delta = choice.delta_view().expect("delta should be present");
        let tool_call = delta
            .tool_calls
            .first()
            .expect("tool call should be present");

        assert_eq!(choice.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(
            delta.reasoning_signature,
            Some(UniversalReasoningSignature::Single(
                "thought_signature_123".to_string()
            ))
        );
        assert_eq!(tool_call.index, Some(0));
        assert_eq!(tool_call.id.as_deref(), Some("call_response_123_0"));
    }

    #[test]
    fn test_google_stream_tool_call_indexes_are_tool_call_relative() {
        let adapter = GoogleAdapter;
        let first_args: Map<String, Value> = serde_json::from_value(json!({"a": 1})).unwrap();
        let second_args: Map<String, Value> = serde_json::from_value(json!({"b": 2})).unwrap();
        let payload = json!({
            "responseId": "response_456",
            "candidates": [{
                "index": 0,
                "content": {
                    "role": "model",
                    "parts": [
                        {"text": "I'll call two tools."},
                        {
                            "functionCall": {
                                "name": "first_tool",
                                "args": first_args
                            }
                        },
                        {"text": "Then another."},
                        {
                            "functionCall": {
                                "name": "second_tool",
                                "args": second_args
                            }
                        }
                    ]
                },
                "finishReason": "STOP"
            }]
        });

        let chunk = adapter
            .stream_to_universal(payload)
            .unwrap()
            .expect("stream chunk should be present");
        let choice = chunk.choices.first().expect("choice should be present");
        let delta = choice.delta_view().expect("delta should be present");

        assert_eq!(choice.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(delta.tool_calls.len(), 2);
        assert_eq!(delta.tool_calls[0].index, Some(0));
        assert_eq!(delta.tool_calls[1].index, Some(1));
        assert_eq!(
            delta.tool_calls[0].id.as_deref(),
            Some("call_response_456_0")
        );
        assert_eq!(
            delta.tool_calls[1].id.as_deref(),
            Some("call_response_456_1")
        );
    }

    #[test]
    fn test_google_stream_keeps_thought_text_out_of_content() {
        let adapter = GoogleAdapter;
        let payload = json!({
            "responseId": "response_json_thinking",
            "candidates": [{
                "index": 0,
                "content": {
                    "role": "model",
                    "parts": [
                        {
                            "text": "**Analyzing caption**\nI should summarize the microphone comparison.",
                            "thought": true
                        },
                        {
                            "text": "{\"topic\":\"microphones\",\"confidence\":0.95}",
                            "thoughtSignature": "thought_signature_123"
                        }
                    ]
                },
                "finishReason": "STOP"
            }]
        });

        let chunk = adapter
            .stream_to_universal(payload)
            .unwrap()
            .expect("stream chunk should be present");
        let choice = chunk.choices.first().expect("choice should be present");
        let delta = choice.delta_view().expect("delta should be present");

        assert_eq!(
            delta.content.as_deref(),
            Some("{\"topic\":\"microphones\",\"confidence\":0.95}")
        );
        assert_eq!(delta.reasoning.len(), 1);
        assert_eq!(
            delta.reasoning[0].content.as_deref(),
            Some("**Analyzing caption**\nI should summarize the microphone comparison.")
        );
        assert_eq!(
            delta.reasoning_signature,
            Some(UniversalReasoningSignature::Single(
                "thought_signature_123".to_string()
            ))
        );
    }

    #[test]
    fn test_google_stream_from_universal_emits_reasoning_as_thought_part() {
        let adapter = GoogleAdapter;
        let chunk = UniversalStreamChunk::new(
            Some("response_json_thinking".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(Value::from(UniversalStreamDelta {
                    role: Some("assistant".to_string()),
                    content: None,
                    tool_calls: vec![],
                    reasoning: vec![UniversalReasoningDelta {
                        content: Some("thinking before visible text".to_string()),
                    }],
                    reasoning_signature: None,
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let payload = adapter.stream_from_universal(&chunk).unwrap();
        let typed: GenerateContentResponse =
            serde_json::from_value(payload).expect("stream chunk should deserialize");
        let candidates = typed
            .candidates
            .as_ref()
            .expect("candidate should be present");
        let parts = candidates[0]
            .content
            .as_ref()
            .and_then(|content| content.parts.as_ref())
            .expect("parts should be present");

        assert_eq!(parts.len(), 1);
        assert_eq!(
            parts[0].text.as_deref(),
            Some("thinking before visible text")
        );
        assert_eq!(parts[0].thought, Some(true));

        let roundtripped = adapter
            .stream_to_universal(serde_json::to_value(&typed).unwrap())
            .unwrap()
            .expect("stream chunk should be present");
        let delta = roundtripped.choices[0]
            .delta_view()
            .expect("delta should be present");
        assert_eq!(delta.content.as_deref(), Some(""));
        assert_eq!(delta.reasoning.len(), 1);
        assert_eq!(
            delta.reasoning[0].content.as_deref(),
            Some("thinking before visible text")
        );
    }

    #[test]
    fn test_google_stream_from_universal_attaches_signature_to_reasoning_only_thought_part() {
        let adapter = GoogleAdapter;
        let chunk = UniversalStreamChunk::new(
            Some("response_json_thinking".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(Value::from(UniversalStreamDelta {
                    role: Some("assistant".to_string()),
                    content: None,
                    tool_calls: vec![],
                    reasoning: vec![UniversalReasoningDelta {
                        content: Some("signed thinking without visible text".to_string()),
                    }],
                    reasoning_signature: Some("thought_signature_456".to_string().into()),
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let payload = adapter.stream_from_universal(&chunk).unwrap();
        let typed: GenerateContentResponse =
            serde_json::from_value(payload).expect("stream chunk should deserialize");
        let candidates = typed
            .candidates
            .as_ref()
            .expect("candidate should be present");
        let parts = candidates[0]
            .content
            .as_ref()
            .and_then(|content| content.parts.as_ref())
            .expect("parts should be present");

        assert_eq!(parts.len(), 1);
        assert_eq!(
            parts[0].text.as_deref(),
            Some("signed thinking without visible text")
        );
        assert_eq!(parts[0].thought, Some(true));
        assert_eq!(
            parts[0].thought_signature.as_deref(),
            Some("thought_signature_456")
        );

        let roundtripped = adapter
            .stream_to_universal(serde_json::to_value(&typed).unwrap())
            .unwrap()
            .expect("stream chunk should be present");
        let delta = roundtripped.choices[0]
            .delta_view()
            .expect("delta should be present");
        assert_eq!(delta.reasoning.len(), 1);
        assert_eq!(
            delta.reasoning[0].content.as_deref(),
            Some("signed thinking without visible text")
        );
        assert_eq!(
            delta.reasoning_signature,
            Some(UniversalReasoningSignature::Single(
                "thought_signature_456".to_string()
            ))
        );
    }

    #[test]
    fn test_google_stream_from_universal_maps_tool_call_signatures_positionally() {
        let adapter = GoogleAdapter;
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
                    tool_calls: vec![
                        UniversalToolCallDelta {
                            function: Some(UniversalToolFunctionDelta {
                                name: Some("first".to_string()),
                                arguments: Some("{}".to_string()),
                            }),
                            ..Default::default()
                        },
                        UniversalToolCallDelta {
                            function: Some(UniversalToolFunctionDelta {
                                name: Some("second".to_string()),
                                arguments: Some("{}".to_string()),
                            }),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let output = adapter.stream_from_universal(&chunk).unwrap();
        let typed: GenerateContentResponse = serde_json::from_value(output).unwrap();
        let candidates = typed.candidates.unwrap();
        let parts = candidates[0]
            .content
            .as_ref()
            .and_then(|content| content.parts.as_ref())
            .unwrap();

        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].thought_signature.as_deref(), Some("signature_one"));
        assert_eq!(parts[1].thought_signature.as_deref(), Some("signature_two"));
    }

    #[test]
    fn test_google_stream_from_universal_preserves_multiple_visible_text_signatures() {
        let adapter = GoogleAdapter;
        let chunk = UniversalStreamChunk::new(
            None,
            None,
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(Value::from(UniversalStreamDelta {
                    content: Some("visible text".to_string()),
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

        let output = adapter.stream_from_universal(&chunk).unwrap();
        let typed: GenerateContentResponse = serde_json::from_value(output).unwrap();
        let candidates = typed.candidates.as_ref().unwrap();
        let parts = candidates[0]
            .content
            .as_ref()
            .and_then(|content| content.parts.as_ref())
            .unwrap();

        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].thought_signature.as_deref(), Some("signature_one"));
        assert_eq!(parts[1].thought_signature.as_deref(), Some("signature_two"));
        assert_eq!(parts[2].text.as_deref(), Some("visible text"));

        let roundtripped = adapter
            .stream_to_universal(serde_json::to_value(typed).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            roundtripped.choices[0]
                .delta_view()
                .unwrap()
                .reasoning_signature,
            Some(UniversalReasoningSignature::Multiple(vec![
                "signature_one".to_string(),
                "signature_two".to_string(),
            ]))
        );
    }

    #[test]
    fn test_google_stream_from_universal_rejects_multiple_reasoning_signatures() {
        let adapter = GoogleAdapter;
        let chunk = UniversalStreamChunk::new(
            None,
            None,
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(Value::from(UniversalStreamDelta {
                    reasoning: vec![UniversalReasoningDelta {
                        content: Some("thinking".to_string()),
                    }],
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
    fn test_google_stream_from_universal_keep_alive_emits_placeholder_candidate() {
        let adapter = GoogleAdapter;
        let chunk = UniversalStreamChunk::keep_alive();

        let payload = adapter.stream_from_universal(&chunk).unwrap();
        let typed: GenerateContentResponse =
            serde_json::from_value(payload).expect("stream chunk should deserialize");

        let candidates = typed
            .candidates
            .expect("placeholder candidate should be present");
        assert_eq!(candidates.len(), 1);
        let content = candidates[0]
            .content
            .as_ref()
            .expect("placeholder candidate should have content");
        assert_eq!(content.role.as_deref(), Some("model"));
        let parts = content
            .parts
            .as_ref()
            .expect("placeholder candidate should have parts");
        assert_eq!(parts.len(), 1);
    }

    #[test]
    fn test_exclusive_minimum_stripped_from_google_request() {
        let adapter = GoogleAdapter;
        let req = UniversalRequest {
            model: None,
            messages: vec![Message::User {
                content: UserContent::String("Hello".into()),
            }],
            params: UniversalParams {
                tools: Some(vec![crate::universal::tools::UniversalTool::function(
                    "my_tool",
                    Some("A tool".to_string()),
                    Some(json!({
                        "type": "object",
                        "properties": {
                            "count": {
                                "type": "integer",
                                "exclusiveMinimum": 0
                            }
                        }
                    })),
                    None,
                )]),
                ..Default::default()
            },
        };

        let payload = adapter.request_from_universal(&req).unwrap();

        // Deserialize into the typed request struct so we navigate via struct
        // fields rather than raw Value map access.
        let typed: GenerateContentRequest = serde_json::from_value(payload).unwrap();
        let decl = &typed.tools.as_ref().unwrap()[0]
            .function_declarations
            .as_ref()
            .unwrap()[0];
        let schema = decl
            .parameters_json_schema
            .as_ref()
            .expect("parametersJsonSchema should be present");

        // parameters_json_schema is an opaque JSON value; verify absence of the
        // unsupported keyword by checking the serialized form.
        let schema_str = serde_json::to_string(schema).unwrap();
        assert!(
            !schema_str.contains("exclusiveMinimum"),
            "exclusiveMinimum must be stripped from Google request"
        );
    }

    #[test]
    fn test_google_rejects_discovery_only_history_after_filtering() {
        let adapter = GoogleAdapter;
        let request = UniversalRequest {
            model: Some("gemini-2.5-flash".to_string()),
            messages: vec![Message::Tool {
                content: vec![ToolContentPart::ToolDiscoveryResult(
                    crate::universal::ToolDiscoveryResultContentPart {
                        tool_call_id: "call_tool_search_123".to_string(),
                        discovery_tool_name: "tool_search".to_string(),
                        tools: vec![crate::universal::ToolDiscoveryResultItem {
                            tool_name: "search_code".to_string(),
                            tool: None,
                            provider_options: None,
                        }],
                        status: Some("completed".to_string()),
                        execution: Some("client".to_string()),
                        provider_options: None,
                    },
                )],
            }],
            params: UniversalParams::default(),
        };

        let err = adapter.request_from_universal(&request).unwrap_err();
        match err {
            TransformError::ValidationFailed {
                target: ProviderFormat::Google,
                reason,
            } => {
                assert!(reason.contains("dynamic tool discovery history"));
            }
            other => panic!("expected Google validation error, got {other:?}"),
        }
    }

    #[test]
    fn test_google_stream_from_universal_usage_only_emits_placeholder_candidate() {
        let adapter = GoogleAdapter;
        let chunk = UniversalStreamChunk::new(
            None,
            None,
            vec![],
            None,
            Some(UniversalUsage {
                prompt_tokens: Some(1),
                completion_tokens: Some(2),
                ..Default::default()
            }),
        );

        let payload = adapter.stream_from_universal(&chunk).unwrap();
        let typed: GenerateContentResponse =
            serde_json::from_value(payload).expect("stream chunk should deserialize");

        let candidates = typed
            .candidates
            .expect("placeholder candidate should be present");
        assert_eq!(candidates.len(), 1);
        assert!(typed.usage_metadata.is_some());
    }

    fn assert_unsupported_mapping(error: TransformError, field: &str) {
        let TransformError::ToUniversalFailed(reason) = error else {
            panic!("expected a to-universal failure, got {error:?}");
        };
        assert!(reason.contains("Unsupported mapping"), "{reason}");
        assert!(reason.contains(field), "{reason}");
    }

    /// Asserts that native Google payloads pass through byte-for-byte while the
    /// adapter refuses to convert them to universal form.
    fn assert_google_provider_only_passthrough(
        request: Option<Value>,
        response: Option<Value>,
        field: &str,
    ) {
        let adapter = GoogleAdapter;
        if let Some(request) = request {
            let bytes = Bytes::from(serde_json::to_vec(&request).unwrap());
            let result = transform_request(bytes.clone(), ProviderFormat::Google, None).unwrap();
            assert!(matches!(result.result, TransformResult::PassThrough(ref b) if *b == bytes));
            assert_unsupported_mapping(adapter.request_to_universal(request).unwrap_err(), field);
        }
        if let Some(response) = response {
            let bytes = Bytes::from(serde_json::to_vec(&response).unwrap());
            let result = transform_response(bytes.clone(), ProviderFormat::Google).unwrap();
            assert!(matches!(result.result, TransformResult::PassThrough(ref b) if *b == bytes));
            let chunk = transform_stream_chunk(bytes.clone(), ProviderFormat::Google).unwrap();
            assert!(matches!(chunk, TransformResult::PassThrough(ref b) if *b == bytes));
            assert_unsupported_mapping(
                adapter.response_to_universal(response.clone()).unwrap_err(),
                field,
            );
            assert_unsupported_mapping(adapter.stream_to_universal(response).unwrap_err(), field);
        }
    }

    #[test]
    fn test_google_continuation_token_native_passthrough() {
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{"role": "user", "parts": [{"text": "Continue"}]}],
                "continuationToken": "opaque"
            })),
            None,
            "continuationToken",
        );
        assert_google_provider_only_passthrough(
            None,
            Some(json!({
                "candidates": [{
                    "index": 0,
                    "content": {"role": "model", "parts": [{"text": "Partial"}]},
                    "continuationToken": "opaque"
                }]
            })),
            "continuationToken",
        );
        assert_google_provider_only_passthrough(
            None,
            Some(json!({
                "candidates": [{
                    "index": 0,
                    "content": {"role": "model", "parts": [{"text": "Partial"}]},
                    "finishReason": "CONTINUATION"
                }]
            })),
            "CONTINUATION",
        );
    }

    #[test]
    fn test_google_request_labels_native_passthrough() {
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{"role": "user", "parts": [{"text": "Hello"}]}],
                "labels": {"team": "search"}
            })),
            None,
            "labels",
        );
    }

    #[test]
    fn test_google_audio_transcription_native_passthrough() {
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{"role": "user", "parts": [{"text": "Transcribe"}]}],
                "generationConfig": {"audioTranscriptionConfig": {"diarization": true}}
            })),
            None,
            "audioTranscriptionConfig",
        );
        let transcription = json!({
            "audioTranscription": {
                "speakerLabel": "spk_1",
                "languageCode": "es-ES",
                "text": "Hola"
            }
        });
        let request = json!({
            "contents": [{"role": "user", "parts": [{"text": "Hi"}]}, {
                "role": "model",
                "parts": [transcription.clone()]
            }]
        });
        let response = json!({
            "candidates": [{
                "index": 0,
                "content": {"role": "model", "parts": [transcription]}
            }]
        });
        assert_google_provider_only_passthrough(
            Some(request.clone()),
            Some(response),
            "audioTranscription",
        );

        // The passthrough above compares bytes, which unknown fields would also
        // survive. Pin that the generated type actually models `languageCode`.
        let typed: GenerateContentRequest =
            serde_json::from_value(request).expect("request should deserialize");
        let parts = typed.contents.expect("contents")[1]
            .parts
            .clone()
            .expect("parts");
        let transcription = parts[0]
            .audio_transcription
            .clone()
            .expect("audioTranscription");
        assert_eq!(transcription.language_code.as_deref(), Some("es-ES"));
        assert_eq!(transcription.speaker_label.as_deref(), Some("spk_1"));
    }

    #[test]
    fn test_google_media_processing_native_passthrough() {
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{
                    "role": "user",
                    "parts": [{
                        "fileData": {"fileUri": "gs://b/v.mp4", "mimeType": "video/mp4"},
                        "mediaProcessing": "AGENTIC"
                    }]
                }]
            })),
            Some(json!({
                "candidates": [{
                    "index": 0,
                    "content": {
                        "role": "model",
                        "parts": [{
                            "inlineData": {"mimeType": "video/mp4", "data": "AAAA"},
                            "mediaProcessing": "STATIC"
                        }]
                    }
                }]
            })),
            "mediaProcessing",
        );
    }

    #[test]
    fn test_google_speech_metadata_native_passthrough() {
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{"role": "user", "parts": [{"text": "Read aloud"}]}],
                "generationConfig": {
                    "speechConfig": {"voiceConfig": {"voice": "voice_abc"}}
                }
            })),
            None,
            "voice",
        );
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{
                    "role": "user",
                    "parts": [{"text": "Hi", "speechMetadata": {"speaker": "Joe"}}]
                }]
            })),
            Some(json!({
                "candidates": [{
                    "index": 0,
                    "content": {
                        "role": "model",
                        "parts": [{"text": "Hi", "speechMetadata": {"style": "calm"}}]
                    }
                }]
            })),
            "speechMetadata",
        );
    }

    #[test]
    fn test_google_server_tool_call_native_passthrough() {
        let part = json!({
            "toolCall": {
                "id": "srv_1",
                "toolType": "GOOGLE_SEARCH_WEB",
                "toolName": "google_search",
                "args": {"query": "news"}
            }
        });
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [
                    {"role": "user", "parts": [{"text": "News?"}]},
                    {"role": "model", "parts": [part.clone()]}
                ]
            })),
            Some(json!({
                "candidates": [{
                    "index": 0,
                    "content": {"role": "model", "parts": [part]}
                }]
            })),
            "toolCall",
        );
    }

    /// Wraps a single media part in the request, response and stream payloads so
    /// each directive is checked on its own. The reject chain short-circuits on
    /// the first matching field, so a shared fixture could mask an unguarded one.
    fn assert_google_media_part_is_provider_only(part: Value, field: &str) {
        assert_google_provider_only_passthrough(
            Some(json!({"contents": [{"role": "user", "parts": [part.clone()]}]})),
            Some(json!({
                "candidates": [{
                    "index": 0,
                    "content": {"role": "model", "parts": [part]}
                }]
            })),
            field,
        );
    }

    #[test]
    fn test_google_part_media_metadata_native_passthrough() {
        assert_google_media_part_is_provider_only(
            json!({
                "fileData": {"fileUri": "gs://b/a.mp3", "mimeType": "audio/mpeg"},
                "audioMetadata": {"startOffset": "1.5s", "endOffset": "9s"}
            }),
            "audioMetadata",
        );
        assert_google_media_part_is_provider_only(
            json!({
                "fileData": {"fileUri": "gs://b/d.pdf", "mimeType": "application/pdf"},
                "documentMetadata": {
                    "startPage": 2,
                    "endPage": 7,
                    "contentLayers": ["PAGE_TEXT"]
                }
            }),
            "documentMetadata",
        );
        assert_google_media_part_is_provider_only(
            json!({
                "inlineData": {"mimeType": "image/png", "data": "AAAA"},
                "imageMetadata": {"referenceType": "MASK"}
            }),
            "imageMetadata",
        );
        assert_google_media_part_is_provider_only(
            json!({
                "fileData": {
                    "fileUri": "gs://b/s.xlsx",
                    "mimeType": "application/vnd.ms-excel"
                },
                "spreadsheetMetadata": {
                    "sheetIndex": 1,
                    "visibleCells": "A1:D10",
                    "contentLayers": ["FORMULAS"]
                }
            }),
            "spreadsheetMetadata",
        );
    }

    #[test]
    fn test_google_video_metadata_content_layers_native_passthrough() {
        assert_google_media_part_is_provider_only(
            json!({
                "fileData": {"fileUri": "gs://b/v.mp4", "mimeType": "video/mp4"},
                "videoMetadata": {"contentLayers": ["TRANSCRIPT"]}
            }),
            "videoMetadata.contentLayers",
        );
    }

    #[test]
    fn test_google_function_response_part_media_metadata_native_passthrough() {
        for (name, metadata) in [
            ("audioMetadata", json!({"startOffset": "0s"})),
            ("documentMetadata", json!({"startPage": 1})),
            ("mediaProcessing", json!("AUTO")),
            ("mediaResolution", json!({"level": "MEDIA_RESOLUTION_LOW"})),
            ("spreadsheetMetadata", json!({"sheetIndex": 1})),
            ("videoMetadata", json!({"contentLayers": ["FRAMES"]})),
        ] {
            // The response references the part by display name, so a silent drop
            // would forward a dangling $ref to the target provider.
            assert_google_media_part_is_provider_only(
                json!({
                    "functionResponse": {
                        "id": "call_1",
                        "name": "render_chart",
                        "response": {"image": {"$ref": "chart"}},
                        "parts": [{
                            "inlineData": {
                                "mimeType": "image/png",
                                "data": "AAAA",
                                "displayName": "chart"
                            },
                            name: metadata
                        }]
                    }
                }),
                &format!("functionResponse.parts {name}"),
            );
        }
    }

    #[test]
    fn test_google_media_processing_auto_native_passthrough() {
        assert_google_media_part_is_provider_only(
            json!({
                "fileData": {"fileUri": "gs://b/v.mp4", "mimeType": "video/mp4"},
                "mediaProcessing": "AUTO"
            }),
            "mediaProcessing",
        );

        let typed: GenerateContentRequest = serde_json::from_value(json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Hi", "mediaProcessing": "AUTO"}]
            }]
        }))
        .expect("AUTO is a native MediaProcessing value");
        let parts = typed.contents.expect("contents")[0]
            .parts
            .clone()
            .expect("parts");
        assert_eq!(parts[0].media_processing, Some(MediaProcessing::Auto));
    }

    #[test]
    fn test_google_image_config_native_passthrough() {
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{"role": "user", "parts": [{"text": "A red dot"}]}],
                "generationConfig": {
                    "responseModalities": ["IMAGE"],
                    "imageConfig": {"background": "TRANSPARENT"}
                }
            })),
            None,
            "imageConfig",
        );
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{"role": "user", "parts": [{"text": "Sharpen this"}]}],
                "generationConfig": {
                    "responseModalities": ["IMAGE"],
                    "imageConfig": {"task": "UPSCALE"}
                }
            })),
            None,
            "imageConfig",
        );
    }

    #[test]
    fn test_google_image_png_response_mime_type_native_passthrough() {
        // IMAGE_PNG only widens an output-format enum: it stays natively
        // accepted and must not become a cross-provider rejection.
        let request = json!({
            "contents": [{"role": "user", "parts": [{"text": "A red dot"}]}],
            "generationConfig": {
                "responseFormat": {"image": {"mimeType": "IMAGE_PNG"}}
            }
        });
        let typed: GenerateContentRequest =
            serde_json::from_value(request.clone()).expect("IMAGE_PNG is a native mime variant");
        let image = typed
            .generation_config
            .and_then(|config| config.response_format)
            .and_then(|format| format.image)
            .expect("image response format");
        assert_eq!(image.mime_type, Some(ImageMimeType::ImagePng));

        let bytes = Bytes::from(serde_json::to_vec(&request).unwrap());
        let result = transform_request(bytes.clone(), ProviderFormat::Google, None).unwrap();
        assert!(matches!(result.result, TransformResult::PassThrough(ref b) if *b == bytes));
    }

    #[test]
    fn test_google_speech_text_normalization_native_passthrough() {
        // No voiceConfig.voice here: the guard must no longer be voice-only.
        assert_google_provider_only_passthrough(
            Some(json!({
                "contents": [{"role": "user", "parts": [{"text": "Read aloud"}]}],
                "generationConfig": {
                    "speechConfig": {
                        "languageCode": "en-US",
                        "textNormalization": "DISABLED"
                    }
                }
            })),
            None,
            "textNormalization",
        );
    }

    #[test]
    fn test_google_thinking_level_accepts_canonical_and_lowercase_xhigh() {
        for wire in ["XHIGH", "xhigh"] {
            let typed: GenerateContentRequest = serde_json::from_value(json!({
                "contents": [{"role": "user", "parts": [{"text": "Hi"}]}],
                "generationConfig": {"thinkingConfig": {"thinkingLevel": wire}}
            }))
            .unwrap_or_else(|e| panic!("thinkingLevel {wire} should deserialize: {e}"));
            let level = typed
                .generation_config
                .and_then(|config| config.thinking_config)
                .and_then(|thinking| thinking.thinking_level);
            assert_eq!(level, Some(ThinkingLevel::Xhigh));
        }

        assert_eq!(
            serde_json::to_value(ThinkingLevel::Xhigh).unwrap(),
            json!("XHIGH")
        );
    }
}
