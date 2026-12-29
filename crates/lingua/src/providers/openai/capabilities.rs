/*!
OpenAI-specific capability detection used by the transformation pipeline.
*/
use crate::providers::openai::convert::{
    ChatCompletionRequestMessageContentExt, ChatCompletionRequestMessageExt,
};
use crate::providers::openai::generated::{InputItemContent, InputParam, Prompt, PromptVariable};
use crate::serde_json::{self, Map, Value};
use crate::universal::ReasoningEffort;
use std::sync::LazyLock;

/// Transforms required for specific model families.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelTransform {
    /// Strip temperature parameter (reasoning models don't support it)
    StripTemperature,
    /// Strip top_p parameter (reasoning models don't support it)
    StripTopP,
    /// Convert max_tokens to max_completion_tokens
    ForceMaxCompletionTokens,
    /// Convert max_completion_tokens to max_tokens
    ForceMaxTokens,
    /// Strip stream_options parameter
    StripStreamOptions,
}

use ModelTransform::*;

/// Model prefixes and their required transforms.
/// Order matters - more specific prefixes must come first.
const MODEL_TRANSFORM_RULES: &[(&str, &[ModelTransform])] = &[
    (
        "o1",
        &[StripTemperature, StripTopP, ForceMaxCompletionTokens],
    ),
    (
        "o3",
        &[StripTemperature, StripTopP, ForceMaxCompletionTokens],
    ),
    (
        "o4",
        &[StripTemperature, StripTopP, ForceMaxCompletionTokens],
    ),
    (
        "gpt-5",
        &[StripTemperature, StripTopP, ForceMaxCompletionTokens],
    ),
    (
        "gpt-6",
        &[StripTemperature, StripTopP, ForceMaxCompletionTokens],
    ),
    // TODO: would be nice if we could apply these rules by provider instead of model name, and
    // apply these to all Mistral models
    ("mistral", &[ForceMaxTokens]),
    ("magistral", &[ForceMaxTokens]),
    ("codestral", &[ForceMaxTokens]),
    ("pixstral", &[ForceMaxTokens]),
    ("devstral", &[ForceMaxTokens]),
    ("voxstral", &[ForceMaxTokens]),
    // Databricks models
    ("databricks-", &[ForceMaxTokens, StripStreamOptions]),
];

/// Get the transforms required for a model.
pub fn get_model_transforms(model: &str) -> &'static [ModelTransform] {
    for model in [
        model.to_ascii_lowercase(),
        normalize_openai_model_name(model),
    ] {
        for (prefix, transforms) in MODEL_TRANSFORM_RULES {
            if model.starts_with(prefix) {
                return transforms;
            }
        }
    }
    &[]
}

/// Check if a model requires any transforms.
pub fn model_needs_transforms(model: &str) -> bool {
    !get_model_transforms(model).is_empty()
}

/// Whether a Chat Completions model accepts explicit prompt cache breakpoints.
///
/// OpenAI supports these for GPT-5.6 and later model families.
pub fn supports_prompt_cache_breakpoint(model: &str) -> bool {
    let model = normalize_openai_model_name(model);
    let Some(version) = model.strip_prefix("gpt-") else {
        return false;
    };
    let Some((major, minor_and_variant)) = version.split_once('.') else {
        return false;
    };
    let minor = minor_and_variant
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();

    matches!(
        (major.parse::<u32>(), minor.parse::<u32>()),
        (Ok(major), Ok(minor)) if (major, minor) >= (5, 6)
    )
}

static CHAT_INPUT_AUDIO_MODELS: LazyLock<Vec<String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("chat-input-audio-models.json"))
        .expect("invalid chat-input-audio-models.json")
});

/// Whether a Chat Completions model is explicitly known to accept `input_audio` content.
///
/// Keep this allowlist narrow: model schemas accept the content shape broadly, but most Chat
/// Completions models reject audio input at request validation time.
pub fn supports_chat_input_audio(model: &str) -> bool {
    let model = normalize_openai_model_name(model);
    CHAT_INPUT_AUDIO_MODELS.iter().any(|family| {
        model
            .strip_prefix(family.as_str())
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-'))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EffortFamily {
    NoneLowMediumHighXhigh,
    NoneLowMediumHighXhighMax,
    LowMediumHighXhigh,
    NoneLowMediumHigh,
    LowMediumHigh,
    MinimalLowMediumHigh,
}

impl EffortFamily {
    fn contains(self, effort: ReasoningEffort) -> bool {
        match self {
            EffortFamily::NoneLowMediumHighXhigh => matches!(
                effort,
                ReasoningEffort::None
                    | ReasoningEffort::Low
                    | ReasoningEffort::Medium
                    | ReasoningEffort::High
                    | ReasoningEffort::Xhigh
            ),
            EffortFamily::NoneLowMediumHighXhighMax => matches!(
                effort,
                ReasoningEffort::None
                    | ReasoningEffort::Low
                    | ReasoningEffort::Medium
                    | ReasoningEffort::High
                    | ReasoningEffort::Xhigh
                    | ReasoningEffort::Max
            ),
            EffortFamily::LowMediumHighXhigh => matches!(
                effort,
                ReasoningEffort::Low
                    | ReasoningEffort::Medium
                    | ReasoningEffort::High
                    | ReasoningEffort::Xhigh
            ),
            EffortFamily::NoneLowMediumHigh => matches!(
                effort,
                ReasoningEffort::None
                    | ReasoningEffort::Low
                    | ReasoningEffort::Medium
                    | ReasoningEffort::High
            ),
            EffortFamily::LowMediumHigh => matches!(
                effort,
                ReasoningEffort::Low | ReasoningEffort::Medium | ReasoningEffort::High
            ),
            EffortFamily::MinimalLowMediumHigh => matches!(
                effort,
                ReasoningEffort::Minimal
                    | ReasoningEffort::Low
                    | ReasoningEffort::Medium
                    | ReasoningEffort::High
            ),
        }
    }
}

pub fn normalize_openai_model_name(model: &str) -> String {
    let lower = model.to_ascii_lowercase();
    if let Some(suffix) = lower.strip_prefix("databricks-gpt-") {
        let (major, rest) = suffix.split_once('-').unwrap_or((suffix, ""));
        if major.parse::<u32>().is_ok() && rest.starts_with(|c: char| c.is_ascii_digit()) {
            return format!("gpt-{major}.{rest}");
        }
        return format!("gpt-{suffix}");
    }
    if let Some(stripped) = lower
        .strip_prefix("openai/")
        .or_else(|| lower.strip_prefix("openai."))
        .or_else(|| lower.split_once(".openai.").map(|(_, model)| model))
        .or_else(|| {
            lower
                .rsplit_once('/')
                .map(|(_, model)| model)
                .filter(|model| {
                    ["gpt-", "o1", "o3", "o4"]
                        .iter()
                        .any(|prefix| model.starts_with(prefix))
                })
        })
    {
        stripped.to_string()
    } else {
        lower
    }
}

fn reasoning_effort_family_for_model(model: &str) -> Option<EffortFamily> {
    let model = normalize_openai_model_name(model);
    let point_release = model.strip_prefix("gpt-5.");

    if point_release.is_some_and(|release| release.starts_with('6')) {
        Some(EffortFamily::NoneLowMediumHighXhighMax)
    } else if point_release.is_some_and(|release| {
        release.starts_with('5') || release.starts_with('4') || release.starts_with('2')
    }) {
        if point_release.is_some_and(|release| release.starts_with("2-codex")) {
            Some(EffortFamily::LowMediumHighXhigh)
        } else {
            Some(EffortFamily::NoneLowMediumHighXhigh)
        }
    } else if point_release.is_some_and(|release| release.starts_with("3-codex")) {
        Some(EffortFamily::LowMediumHighXhigh)
    } else if point_release.is_some_and(|release| release.starts_with("1-codex")) {
        Some(EffortFamily::LowMediumHigh)
    } else if point_release.is_some_and(|release| release.starts_with('1')) {
        Some(EffortFamily::NoneLowMediumHigh)
    } else if model.starts_with("gpt-5-nano")
        || model.starts_with("gpt-5-mini")
        || model == "gpt-5"
        || model.starts_with("gpt-5-")
    {
        Some(EffortFamily::MinimalLowMediumHigh)
    } else {
        None
    }
}

/// Clamp a synthesized OpenAI reasoning effort to the values supported by the target model.
///
/// Same-provider raw OpenAI extras bypass this helper so exact user-supplied OpenAI
/// payloads can be preserved. This is for cross-provider or canonical emission.
pub fn clamp_reasoning_effort_for_model(model: &str, effort: ReasoningEffort) -> ReasoningEffort {
    let Some(family) = reasoning_effort_family_for_model(model) else {
        return effort;
    };

    if family.contains(effort) {
        return effort;
    }

    match family {
        EffortFamily::NoneLowMediumHighXhigh => match effort {
            ReasoningEffort::Minimal => ReasoningEffort::Low,
            ReasoningEffort::Max => ReasoningEffort::Xhigh,
            _ => effort,
        },
        EffortFamily::NoneLowMediumHighXhighMax => match effort {
            ReasoningEffort::Minimal => ReasoningEffort::Low,
            _ => effort,
        },
        EffortFamily::LowMediumHighXhigh => match effort {
            ReasoningEffort::None | ReasoningEffort::Minimal => ReasoningEffort::Low,
            ReasoningEffort::Max => ReasoningEffort::Xhigh,
            _ => effort,
        },
        EffortFamily::NoneLowMediumHigh => match effort {
            ReasoningEffort::Minimal => ReasoningEffort::Low,
            ReasoningEffort::Xhigh | ReasoningEffort::Max => ReasoningEffort::High,
            _ => effort,
        },
        EffortFamily::LowMediumHigh => match effort {
            ReasoningEffort::None | ReasoningEffort::Minimal => ReasoningEffort::Low,
            ReasoningEffort::Xhigh | ReasoningEffort::Max => ReasoningEffort::High,
            _ => effort,
        },
        EffortFamily::MinimalLowMediumHigh => match effort {
            ReasoningEffort::None => ReasoningEffort::Minimal,
            ReasoningEffort::Xhigh | ReasoningEffort::Max => ReasoningEffort::High,
            _ => effort,
        },
    }
}

/// Apply all transforms for a model to a request object.
pub fn apply_model_transforms(model: &str, obj: &mut Map<String, Value>) {
    for transform in get_model_transforms(model) {
        match transform {
            StripTemperature => {
                obj.remove("temperature");
            }
            StripTopP => {
                obj.remove("top_p");
            }
            ForceMaxCompletionTokens => {
                // (Responses API) max_output_tokens is valid.
                if obj.contains_key("max_output_tokens") {
                    continue;
                }

                // (Chat Completions API) max_tokens is deprecated - convert to max_completion_tokens.
                if let Some(max_tokens) = obj.remove("max_tokens") {
                    obj.entry("max_completion_tokens").or_insert(max_tokens);
                }
            }
            ForceMaxTokens => {
                // Mistral does not support max_completion_tokens yet, use max_tokens instead
                if let Some(max_tokens) = obj.remove("max_completion_tokens") {
                    obj.entry("max_tokens").or_insert(max_tokens);
                }
            }
            StripStreamOptions => {
                obj.remove("stream_options");
            }
        }
    }
}

/// Remove unsupported explicit cache breakpoints from typed Chat Completions messages.
pub fn strip_unsupported_chat_prompt_cache_breakpoints(
    model: &str,
    messages: &mut [ChatCompletionRequestMessageExt],
) {
    if supports_prompt_cache_breakpoint(model) {
        return;
    }

    for message in messages {
        message.cache_control = None;
        if let Some(ChatCompletionRequestMessageContentExt::Parts(parts)) = message.content.as_mut()
        {
            for part in parts {
                part.base.prompt_cache_breakpoint = None;
                part.cache_control = None;
            }
        }
    }
}

/// Remove unsupported explicit cache breakpoints from typed Responses input.
pub fn strip_unsupported_responses_prompt_cache_breakpoints(model: &str, input: &mut InputParam) {
    if supports_prompt_cache_breakpoint(model) {
        return;
    }

    if let InputParam::InputItemArray(items) = input {
        for item in items {
            if let Some(InputItemContent::InputContentArray(parts)) = item.content.as_mut() {
                for part in parts {
                    part.prompt_cache_breakpoint = None;
                }
            }
        }
    }
}

/// Remove unsupported explicit cache breakpoints from typed Responses prompt variables.
pub fn strip_unsupported_responses_prompt_variable_cache_breakpoints(
    model: &str,
    prompt: &mut Prompt,
) {
    if supports_prompt_cache_breakpoint(model) {
        return;
    }

    for variable in prompt
        .variables
        .iter_mut()
        .flat_map(|variables| variables.values_mut())
    {
        if let PromptVariable::Input(input) = variable {
            input.prompt_cache_breakpoint = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serde_json::{self, json};

    #[test]
    fn test_normalize_databricks_models() {
        for (model, expected) in [
            ("databricks-gpt-5-6-luna", "gpt-5.6-luna"),
            ("DATABRICKS-GPT-5-1", "gpt-5.1"),
            ("databricks-gpt-5-mini", "gpt-5-mini"),
            ("databricks-gpt-4o-mini", "gpt-4o-mini"),
            ("databricks-gpt-oss-120b", "gpt-oss-120b"),
        ] {
            assert_eq!(normalize_openai_model_name(model), expected, "{model}");
        }
    }

    #[test]
    fn test_chat_input_audio_capability() {
        for model in [
            "gpt-4o-audio-preview",
            "gpt-4o-mini-audio-preview-2024-12-17",
            "gpt-audio",
            "gpt-audio-mini",
        ] {
            assert!(supports_chat_input_audio(model), "model: {model}");
        }

        for model in ["gpt-5-nano", "gpt-4o", "gpt-4.1", "gpt-audiobook"] {
            assert!(!supports_chat_input_audio(model), "model: {model}");
        }
    }

    #[test]
    fn test_get_model_transforms() {
        let cases = [
            (
                "o1",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "o1-mini",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "o3",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "o4-preview",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "gpt-5-mini",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "openai.gpt-6-astra",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "openai/gpt-6-astra",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "us.openai.gpt-6-astra",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "global.openai.gpt-6-astra",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "custom/gpt-6-astra",
                &[StripTemperature, StripTopP, ForceMaxCompletionTokens][..],
            ),
            (
                "DATABRICKS-GPT-5-6-LUNA",
                &[ForceMaxTokens, StripStreamOptions][..],
            ),
            ("gpt-4", &[][..]),
            ("gpt-4o", &[][..]),
            ("claude-3", &[][..]),
        ];
        for (model, expected) in cases {
            assert_eq!(get_model_transforms(model), expected, "model: {}", model);
        }
    }

    #[test]
    fn test_model_needs_transforms() {
        let needs = ["o1", "o3", "gpt-5"];
        let no_needs = ["gpt-4", "gpt-4o", "claude-3"];
        for model in needs {
            assert!(model_needs_transforms(model), "should need: {}", model);
        }
        for model in no_needs {
            assert!(!model_needs_transforms(model), "should not need: {}", model);
        }
    }

    #[test]
    fn test_strip_unsupported_prompt_cache_breakpoints() {
        for model in ["gpt-5", "gpt-4o"] {
            let mut messages: Vec<ChatCompletionRequestMessageExt> =
                serde_json::from_value(json!([
                    {
                        "role": "user",
                        "content": [{
                        "type": "text",
                        "text": "Hello",
                        "cache_control": {"type": "ephemeral"},
                        "prompt_cache_breakpoint": {"mode": "explicit"}
                        }]
                    }
                ]))
                .unwrap();

            strip_unsupported_chat_prompt_cache_breakpoints(model, &mut messages);
            let messages = serde_json::to_value(messages).unwrap();
            assert_eq!(
                messages[0]["content"][0]["prompt_cache_breakpoint"],
                Value::Null,
                "{model} should strip prompt_cache_breakpoint"
            );
            assert_eq!(
                messages[0]["content"][0]["cache_control"],
                Value::Null,
                "{model} should strip cache_control"
            );
        }
    }

    #[test]
    fn test_strip_unsupported_message_cache_control_with_string_content() {
        let mut messages: Vec<ChatCompletionRequestMessageExt> = serde_json::from_value(json!([
            {
                "role": "user",
                "content": "Hello",
                "cache_control": {"type": "ephemeral"}
            }
        ]))
        .unwrap();

        strip_unsupported_chat_prompt_cache_breakpoints("gpt-5.5", &mut messages);
        let messages = serde_json::to_value(messages).unwrap();

        assert_eq!(messages[0]["cache_control"], Value::Null);
    }

    #[test]
    fn test_preserve_supported_prompt_cache_breakpoints() {
        let mut messages: Vec<ChatCompletionRequestMessageExt> = serde_json::from_value(json!([
            {
                "role": "user",
                "content": [{
                    "type": "text",
                    "text": "Hello",
                    "prompt_cache_breakpoint": {"mode": "explicit"}
                }]
            }
        ]))
        .unwrap();

        strip_unsupported_chat_prompt_cache_breakpoints("gpt-5.7", &mut messages);
        let messages = serde_json::to_value(messages).unwrap();
        assert_eq!(
            messages[0]["content"][0]["prompt_cache_breakpoint"],
            json!({"mode": "explicit"})
        );
    }

    #[test]
    fn test_strip_unsupported_responses_prompt_cache_fields() {
        let mut input: InputParam = serde_json::from_value(json!([
            {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "Hello",
                    "prompt_cache_breakpoint": {"mode": "explicit"}
                }]
            }
        ]))
        .unwrap();

        strip_unsupported_responses_prompt_cache_breakpoints("gpt-5.4", &mut input);
        let input = serde_json::to_value(input).unwrap();

        assert_eq!(
            input[0]["content"][0]["prompt_cache_breakpoint"],
            Value::Null
        );
    }

    #[test]
    fn test_clamp_reasoning_effort_for_model() {
        let cases = [
            (
                "openai/gpt-5.4",
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
            ),
            ("gpt-5.4", ReasoningEffort::Xhigh, ReasoningEffort::Xhigh),
            ("gpt-5.4", ReasoningEffort::Max, ReasoningEffort::Xhigh),
            ("gpt-5.5", ReasoningEffort::None, ReasoningEffort::None),
            ("gpt-5.5", ReasoningEffort::Xhigh, ReasoningEffort::Xhigh),
            ("gpt-5.5", ReasoningEffort::Max, ReasoningEffort::Xhigh),
            (
                "gpt-5.6-terra",
                ReasoningEffort::None,
                ReasoningEffort::None,
            ),
            (
                "gpt-5.6-terra",
                ReasoningEffort::Xhigh,
                ReasoningEffort::Xhigh,
            ),
            ("gpt-5.6-terra", ReasoningEffort::Max, ReasoningEffort::Max),
            ("gpt-5.3-codex", ReasoningEffort::None, ReasoningEffort::Low),
            (
                "gpt-5.2-codex",
                ReasoningEffort::Xhigh,
                ReasoningEffort::Xhigh,
            ),
            ("gpt-5.2", ReasoningEffort::None, ReasoningEffort::None),
            (
                "databricks-gpt-5-6-luna",
                ReasoningEffort::None,
                ReasoningEffort::None,
            ),
            (
                "databricks-gpt-5-5",
                ReasoningEffort::Max,
                ReasoningEffort::Xhigh,
            ),
            (
                "databricks-gpt-5-1",
                ReasoningEffort::Xhigh,
                ReasoningEffort::High,
            ),
            (
                "databricks-gpt-5-mini",
                ReasoningEffort::Max,
                ReasoningEffort::High,
            ),
            ("gpt-5.1", ReasoningEffort::Xhigh, ReasoningEffort::High),
            (
                "gpt-5.1-codex",
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
            ),
            ("gpt-5", ReasoningEffort::None, ReasoningEffort::Minimal),
            ("gpt-5-mini", ReasoningEffort::Xhigh, ReasoningEffort::High),
            ("gpt-5-nano", ReasoningEffort::Max, ReasoningEffort::High),
            (
                "gpt-5-nano",
                ReasoningEffort::Minimal,
                ReasoningEffort::Minimal,
            ),
            ("gpt-4o", ReasoningEffort::Xhigh, ReasoningEffort::Xhigh),
        ];

        for (model, effort, expected) in cases {
            assert_eq!(
                clamp_reasoning_effort_for_model(model, effort),
                expected,
                "model: {}",
                model
            );
        }
    }

    #[test]
    fn test_strip_temperature() {
        let reasoning_models = [
            "o1",
            "o1-mini",
            "o3",
            "gpt-5-mini",
            "@openai/o1",
            "braintrust/o3",
            "custom/o4-mini",
        ];
        let non_reasoning_models = ["gpt-4", "gpt-4o", "claude-3"];

        // Reasoning models: temperature should be stripped
        for model in reasoning_models {
            let mut obj: Map<String, Value> = serde_json::from_value(json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hello"}],
                "temperature": 0.7
            }))
            .unwrap();
            apply_model_transforms(model, &mut obj);
            assert!(
                !obj.contains_key("temperature"),
                "{} should strip temperature",
                model
            );
        }

        // Non-reasoning models: temperature should be preserved
        for model in non_reasoning_models {
            let mut obj: Map<String, Value> = serde_json::from_value(json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hello"}],
                "temperature": 0.7
            }))
            .unwrap();
            apply_model_transforms(model, &mut obj);
            assert!(
                obj.contains_key("temperature"),
                "{} should preserve temperature",
                model
            );
        }
    }

    #[test]
    fn test_strip_top_p() {
        let reasoning_models = [
            "o1",
            "o1-mini",
            "o3",
            "gpt-5-mini",
            "@openai/o1",
            "braintrust/o3",
            "custom/o4-mini",
        ];
        let non_reasoning_models = ["gpt-4", "gpt-4o", "claude-3"];

        for model in reasoning_models {
            let mut obj: Map<String, Value> = serde_json::from_value(json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hello"}],
                "top_p": 0.9
            }))
            .unwrap();
            apply_model_transforms(model, &mut obj);
            assert!(!obj.contains_key("top_p"), "{} should strip top_p", model);
        }

        for model in non_reasoning_models {
            let mut obj: Map<String, Value> = serde_json::from_value(json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hello"}],
                "top_p": 0.9
            }))
            .unwrap();
            apply_model_transforms(model, &mut obj);
            assert!(obj.contains_key("top_p"), "{} should preserve top_p", model);
        }
    }

    #[test]
    fn test_force_max_completion_tokens() {
        // Reasoning models: max_tokens → max_completion_tokens
        for model in [
            "o1",
            "gpt-5",
            "@openai/o1",
            "braintrust/o3",
            "custom/o4-mini",
        ] {
            let mut obj = json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hello"}],
                "max_tokens": 100
            })
            .as_object()
            .unwrap()
            .clone();
            apply_model_transforms(model, &mut obj);
            assert!(
                obj.contains_key("max_completion_tokens"),
                "{} should add max_completion_tokens",
                model
            );
            assert!(
                !obj.contains_key("max_tokens"),
                "{} should remove max_tokens",
                model
            );
        }

        // Non-reasoning models: max_tokens stays as-is
        for model in ["gpt-4", "gpt-4o"] {
            let mut obj = json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hello"}],
                "max_tokens": 100
            })
            .as_object()
            .unwrap()
            .clone();
            apply_model_transforms(model, &mut obj);
            assert!(
                !obj.contains_key("max_completion_tokens"),
                "{} should not add max_completion_tokens",
                model
            );
            assert!(
                obj.contains_key("max_tokens"),
                "{} should preserve max_tokens",
                model
            );
        }

        // max_output_tokens is valid for Responses API - not converted
        let mut obj = json!({
            "model": "o3",
            "input": [{"role": "user", "content": "Hello"}],
            "max_output_tokens": 100
        })
        .as_object()
        .unwrap()
        .clone();
        apply_model_transforms("o3", &mut obj);
        assert!(
            obj.contains_key("max_output_tokens"),
            "max_output_tokens should be preserved"
        );
        assert!(
            !obj.contains_key("max_completion_tokens"),
            "should not convert max_output_tokens"
        );
    }

    #[test]
    fn test_force_max_tokens() {
        for model in [
            "mistral",
            "magistral",
            "codestral",
            "pixstral",
            "devstral",
            "voxstral",
            "databricks-gpt-5-6-luna",
        ] {
            let mut obj = json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hello"}],
                "max_completion_tokens": 100
            })
            .as_object()
            .unwrap()
            .clone();
            apply_model_transforms(model, &mut obj);
            assert!(
                obj.contains_key("max_tokens"),
                "{} should add max_tokens",
                model
            );
            assert!(
                !obj.contains_key("max_completion_tokens"),
                "{} should remove max_completion_tokens",
                model
            );
        }
    }

    #[test]
    fn test_strip_stream_options() {
        let mut obj: Map<String, Value> = serde_json::from_value(json!({
            "model": "databricks-model",
            "messages": [{"role": "user", "content": "Hello"}],
            "stream_options": { "include_usage": true }
        }))
        .unwrap();
        apply_model_transforms("databricks-model", &mut obj);
        assert!(
            !obj.contains_key("stream_options"),
            "stream_options should be removed"
        );
    }
}
