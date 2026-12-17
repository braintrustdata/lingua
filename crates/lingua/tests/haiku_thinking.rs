#![cfg(all(feature = "openai", feature = "anthropic"))]

use lingua::ProviderFormat;
use lingua::processing::transform::{TransformError, transform_request};
use lingua::serde_json::{self, Value, json};

const ROUTES: [(ProviderFormat, &str); 3] = [
    (ProviderFormat::Anthropic, "claude-haiku-5-5"),
    (
        ProviderFormat::BedrockAnthropic,
        "global.anthropic.claude-haiku-5-5",
    ),
    (
        ProviderFormat::BedrockAnthropic,
        "eu.anthropic.claude-haiku-5-5",
    ),
];

fn request_with_reasoning(reasoning: Value) -> Value {
    let mut request = json!({
        "model": "gpt-5",
        "max_completion_tokens": 4096,
        "messages": [{"role": "user", "content": "What is 2+2?"}]
    });
    request
        .as_object_mut()
        .unwrap()
        .extend(reasoning.as_object().unwrap().clone());
    request
}

// Check the complete wire body so legacy budget fields cannot leak onto either route.
#[test]
fn haiku_5_5_translates_effort_and_saved_thinking_settings() {
    for (input, expected_thinking, expected_effort) in [
        (
            json!({"reasoning_effort": "medium"}),
            Some("adaptive"),
            Some("medium"),
        ),
        (
            json!({"reasoning_budget": 3000}),
            Some("adaptive"),
            Some("high"),
        ),
        (
            json!({"reasoning_enabled": false, "reasoning_budget": 3000}),
            Some("disabled"),
            None,
        ),
        (json!({"reasoning_budget": 0}), Some("disabled"), None),
        (json!({"reasoning_effort": "none"}), Some("disabled"), None),
        (json!({}), None, None),
    ] {
        let request = request_with_reasoning(input.clone());
        for (format, model) in ROUTES {
            let result = transform_request(
                serde_json::to_vec(&request).unwrap().into(),
                format,
                Some(model),
            )
            .unwrap();
            let outbound: Value = serde_json::from_slice(result.as_bytes()).unwrap();
            let mut expected = json!({
                "max_tokens": 4096,
                "messages": [{"role": "user", "content": "What is 2+2?"}]
            });
            if format == ProviderFormat::Anthropic {
                expected["model"] = json!(model);
            } else {
                expected["anthropic_version"] = json!("bedrock-2023-05-31");
            }
            if let Some(thinking) = expected_thinking {
                expected["thinking"] = json!({"type": thinking});
            }
            if let Some(effort) = expected_effort {
                expected["output_config"] = json!({"effort": effort});
            }
            assert_eq!(outbound, expected, "{model} with {input}");
        }
    }
}

// An explicit between-tools request must remain restricted to its supported model family.
#[test]
fn haiku_5_5_rejects_between_tools_thinking() {
    let request = request_with_reasoning(json!({
        "reasoning_mode": "between_tools",
        "reasoning_effort": "medium"
    }));
    for (format, model) in ROUTES {
        let result = transform_request(
            serde_json::to_vec(&request).unwrap().into(),
            format,
            Some(model),
        );
        assert!(
            matches!(
                result,
                Err(TransformError::ValidationFailed {
                    target: ProviderFormat::Anthropic,
                    ..
                })
            ),
            "{model} should reject between_tools"
        );
    }
}
