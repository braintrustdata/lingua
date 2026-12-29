#![cfg(all(feature = "openai", feature = "anthropic"))]

use lingua::ProviderFormat;
use lingua::processing::transform::transform_request;
use lingua::serde_json::{self, Value, json};

// Check that adaptive models send explicit effort without falling back to a token budget.
#[test]
fn adaptive_claude_translates_explicit_effort() {
    for (format, model) in [
        (ProviderFormat::Anthropic, "claude-mythos-5"),
        (ProviderFormat::Anthropic, "claude-mythos-5-1"),
        (ProviderFormat::Anthropic, "claude-mythos-5-2"),
        (ProviderFormat::Anthropic, "claude-fable-5-2"),
        (ProviderFormat::Anthropic, "claude-opus-5-6"),
        (ProviderFormat::Anthropic, "claude-sonnet-5-6"),
        (
            ProviderFormat::BedrockAnthropic,
            "global.anthropic.claude-sonnet-5-6",
        ),
    ] {
        let outbound = translate_reasoning(format, model, json!({"reasoning_effort": "xhigh"}));
        let mut expected = json!({
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "What is 2+2?"}],
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "xhigh"}
        });
        if format == ProviderFormat::Anthropic {
            expected["model"] = json!(model);
        } else {
            expected["anthropic_version"] = json!("bedrock-2023-05-31");
        }
        assert_eq!(outbound, expected, "{model}");
    }
}

// Check that saved opt-out settings leave always-on thinking at the provider default.
#[test]
fn always_on_claude_omits_legacy_opt_out() {
    for model in [
        "claude-fable-5-2",
        "claude-mythos-5-2",
        "claude-opus-5-5",
        "claude-opus-5-6",
        "claude-sonnet-5-6",
    ] {
        for reasoning in [
            json!({"reasoning_enabled": false}),
            json!({"reasoning_budget": 0}),
            json!({"reasoning_effort": "none"}),
        ] {
            let outbound = translate_reasoning(ProviderFormat::Anthropic, model, reasoning.clone());
            assert_eq!(
                outbound,
                json!({
                    "model": model,
                    "max_tokens": 4096,
                    "messages": [{"role": "user", "content": "What is 2+2?"}]
                }),
                "{model} with {reasoning}"
            );
        }
    }
}

// Check that preserved Anthropic extras cannot restore disabled thinking on an always-on route.
#[test]
fn always_on_bedrock_omits_native_anthropic_opt_out() {
    let request = json!({
        "model": "claude-haiku-5-5",
        "max_tokens": 4096,
        "messages": [{"role": "user", "content": "What is 2+2?"}],
        "thinking": {"type": "disabled"},
        "output_config": {"effort": "medium"},
    });
    let result = transform_request(
        serde_json::to_vec(&request).unwrap().into(),
        ProviderFormat::BedrockAnthropic,
        Some("global.anthropic.claude-sonnet-5-6"),
    )
    .unwrap();
    let outbound: Value = serde_json::from_slice(result.as_bytes()).unwrap();
    assert_eq!(
        outbound,
        json!({
            "anthropic_version": "bedrock-2023-05-31",
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "What is 2+2?"}],
            "output_config": {"effort": "medium"},
        })
    );
}

fn translate_reasoning(format: ProviderFormat, model: &str, reasoning: Value) -> Value {
    let mut request = json!({
        "model": "gpt-5",
        "max_completion_tokens": 4096,
        "messages": [{"role": "user", "content": "What is 2+2?"}]
    });
    request
        .as_object_mut()
        .unwrap()
        .extend(reasoning.as_object().unwrap().clone());
    let result = transform_request(
        serde_json::to_vec(&request).unwrap().into(),
        format,
        Some(model),
    )
    .unwrap();
    serde_json::from_slice(result.as_bytes()).unwrap()
}
