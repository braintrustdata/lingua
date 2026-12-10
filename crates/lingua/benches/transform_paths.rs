use criterion::{Criterion, criterion_group, criterion_main};
use lingua::serde_json::{Value, json, to_vec};
use lingua::{
    Bytes, ProviderFormat, RequestTransformOptions, TransformResult, response_to_universal,
    transform_request, transform_request_with_options, transform_stream_chunk,
};
use std::hint::black_box;

const MODEL: &str = "anthropic/claude-haiku-4.5";

fn to_bytes(value: &Value) -> Bytes {
    Bytes::from(to_vec(value).expect("serializable payload"))
}

fn chat_request(reasoning_with_tools: bool) -> Bytes {
    let system = "Reference fact: the Eiffel Tower is in Paris, France. ".repeat(300);
    let messages = json!([
        {
            "role": "system",
            "content": [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]
        },
        {"role": "user", "content": "What's the weather in Paris right now?"}
    ]);
    let body = if reasoning_with_tools {
        json!({
            "model": MODEL,
            "messages": messages,
            "max_completion_tokens": 4000,
            "reasoning_effort": "low",
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get current weather for a city",
                    "parameters": {
                        "type": "object",
                        "properties": {"city": {"type": "string"}},
                        "required": ["city"]
                    }
                }
            }]
        })
    } else {
        json!({"model": MODEL, "messages": messages, "max_completion_tokens": 4000})
    };
    to_bytes(&body)
}

fn chat_request_transforms(c: &mut Criterion) {
    let plain = chat_request(false);
    let reasoning_with_tools = chat_request(true);
    assert!(matches!(
        transform_request(plain.clone(), ProviderFormat::ChatCompletions, Some(MODEL))
            .unwrap()
            .result,
        TransformResult::PassThrough(_)
    ));
    assert!(matches!(
        transform_request(
            reasoning_with_tools.clone(),
            ProviderFormat::ChatCompletions,
            Some(MODEL)
        )
        .unwrap()
        .result,
        TransformResult::Transformed {
            actual_target_format: ProviderFormat::Responses,
            ..
        }
    ));

    let mut group = c.benchmark_group("chat_completions_request");
    group.bench_function("plain_passthrough", |b| {
        b.iter(|| {
            transform_request(
                black_box(plain.clone()),
                ProviderFormat::ChatCompletions,
                Some(MODEL),
            )
            .unwrap()
        });
    });
    group.bench_function("reasoning_tools_responses_upgrade", |b| {
        b.iter(|| {
            transform_request(
                black_box(reasoning_with_tools.clone()),
                ProviderFormat::ChatCompletions,
                Some(MODEL),
            )
            .unwrap()
        });
    });
    group.finish();
}

fn chat_request_without_responses_upgrade(c: &mut Criterion) {
    let reasoning_with_tools = chat_request(true);
    let options = RequestTransformOptions {
        upgrade_reasoning_tools_to_responses: false,
    };
    assert!(
        transform_request_with_options(
            reasoning_with_tools.clone(),
            ProviderFormat::ChatCompletions,
            Some(MODEL),
            options,
        )
        .unwrap()
        .is_passthrough()
    );

    let mut group = c.benchmark_group("chat_completions_request");
    group.bench_function("reasoning_tools_native", |b| {
        b.iter(|| {
            transform_request_with_options(
                black_box(reasoning_with_tools.clone()),
                ProviderFormat::ChatCompletions,
                Some(MODEL),
                options,
            )
            .unwrap()
        });
    });
    group.finish();
}

fn chat_response_usage(c: &mut Criterion) {
    let response = to_bytes(&json!({
        "id": "gen_1",
        "object": "chat.completion",
        "created": 1_796_856_171,
        "model": MODEL,
        "choices": [{
            "index": 0,
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "toolu_1",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
                }]
            }
        }],
        "usage": {
            "prompt_tokens": 8398,
            "completion_tokens": 56,
            "total_tokens": 8454,
            "prompt_tokens_details": {"cached_tokens": 0},
            "completion_tokens_details": {"reasoning_tokens": 0},
            "cache_creation_input_tokens": 8061
        }
    }));
    response_to_universal(response.clone()).unwrap();

    c.bench_function("chat_completions_response/usage_with_cache_creation", |b| {
        b.iter(|| response_to_universal(black_box(response.clone())).unwrap());
    });
}

fn responses_reasoning_stream(c: &mut Criterion) {
    let mut group = c.benchmark_group("responses_stream_to_chat_completions");
    for (name, event_type) in [
        ("reasoning_text_delta", "response.reasoning_text.delta"),
        ("open_responses_reasoning_delta", "response.reasoning.delta"),
    ] {
        let event = to_bytes(&json!({
            "type": event_type,
            "sequence_number": 3,
            "item_id": "rs_1",
            "output_index": 0,
            "content_index": 0,
            "delta": "The user is asking for the weather in Paris"
        }));
        group.bench_function(name, |b| {
            b.iter(|| {
                transform_stream_chunk(black_box(event.clone()), ProviderFormat::ChatCompletions)
            });
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    chat_request_transforms,
    chat_request_without_responses_upgrade,
    chat_response_usage,
    responses_reasoning_stream
);
criterion_main!(benches);
