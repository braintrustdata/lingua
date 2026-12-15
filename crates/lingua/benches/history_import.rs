use criterion::{Criterion, criterion_group, criterion_main};
use lingua::processing::import::import_messages_from_values;
use lingua::providers::{anthropic, openai};
use lingua::serde_json::{Value, from_value, json};
use lingua::{Message, universal::UserContent};
use serde::de::DeserializeOwned;
use std::hint::black_box;

fn history_import(c: &mut Criterion) {
    const MESSAGES: usize = 32;

    let mut group = c.benchmark_group("history_import");
    for (name, bytes, list) in [
        ("short_text", 256, false),
        ("long_text", 256 * 1024, false),
        ("long_text_parts", 256 * 1024, true),
    ] {
        let texts: Vec<_> = (0..MESSAGES)
            .map(|i| format!("{i:02}{}", "x".repeat(bytes - 2)))
            .collect();
        let input = Value::Array(
            texts
                .iter()
                .map(|text| {
                    let content = if list {
                        json!([{"type": "text", "text": text}])
                    } else {
                        json!(text)
                    };
                    json!({"role": "user", "content": content})
                })
                .collect(),
        );
        let messages = import_messages_from_values(&input, &Value::Null, None);
        assert_eq!(messages.len(), MESSAGES);
        for (message, text) in messages.iter().zip(&texts) {
            match message {
                Message::User {
                    content: UserContent::String(actual),
                } if !list => assert_eq!(actual, text),
                Message::User {
                    content: UserContent::Array(parts),
                } if list => {
                    let [lingua::universal::UserContentPart::Text(part)] = parts.as_slice() else {
                        panic!("expected one text part");
                    };
                    assert_eq!(&part.text, text);
                }
                _ => panic!("expected user content in its original form"),
            }
        }

        group.bench_function(name, |b| {
            b.iter(|| import_messages_from_values(black_box(&input), &Value::Null, None));
        });
    }
    group.finish();
}

fn responses_history(c: &mut Criterion) {
    let mut group = c.benchmark_group("responses_history");
    for (name, namespace) in [("supported", None), ("mixed", Some("archive"))] {
        let mut items = vec![json!({"role": "user", "content": "List the files"})];
        for i in 0..32 {
            items.push(json!({
                "type": "function_call_output",
                "call_id": format!("call_{i}"),
                "output": [{"type": "input_text", "text": "x".repeat(8192)}],
                "namespace": if i == 8 { namespace } else { None },
            }));
        }
        let input = Value::Array(items);
        let messages = import_messages_from_values(&input, &Value::Null, None);
        assert_eq!(messages.len(), 33 - usize::from(namespace.is_some()));
        group.bench_function(name, |b| {
            b.iter(|| import_messages_from_values(black_box(&input), &Value::Null, None));
        });
    }
    group.finish();
}

fn provider_content<T: DeserializeOwned>(c: &mut Criterion, name: &str, structured: Value) {
    let mut group = c.benchmark_group(name);
    for (shape, value) in [
        ("text_256k", json!("x".repeat(256 * 1024))),
        ("structured", structured),
    ] {
        let _ = from_value::<T>(value.clone()).expect("valid provider content");
        group.bench_function(shape, |b| {
            b.iter_batched(
                || value.clone(),
                |input| from_value::<T>(black_box(input)).unwrap(),
                criterion::BatchSize::SmallInput,
            );
        });
    }
}

fn provider_content_shapes(c: &mut Criterion) {
    provider_content::<anthropic::generated::InputContentBlockContent>(
        c,
        "anthropic_tool_content",
        json!([{"type": "text", "text": "result"}]),
    );
    provider_content::<openai::generated::InputParam>(
        c,
        "responses_input",
        json!([{"role": "user", "content": "prompt"}]),
    );
    provider_content::<openai::generated::Output>(
        c,
        "responses_tool_output",
        json!({"type": "computer_screenshot", "file_id": "file-id"}),
    );
}

criterion_group!(
    benches,
    history_import,
    responses_history,
    provider_content_shapes
);
criterion_main!(benches);
