use criterion::{Criterion, criterion_group, criterion_main};
use lingua::processing::import::import_messages_from_values;
use lingua::serde_json::{Value, json};
use lingua::{Message, universal::UserContent};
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

criterion_group!(benches, history_import);
criterion_main!(benches);
