use crate::import_value::{ImportValue, InputKind};
use crate::universal::Message;
use crate::universal::convert::TryFromLLM;
use serde::Deserialize;
use serde::de::DeserializeOwned;

pub(crate) enum ListOr<T, U> {
    List(Vec<T>),
    Other(U),
}

impl<'de, T, U> serde::Deserialize<'de> for ListOr<T, U>
where
    T: serde::Deserialize<'de>,
    U: serde::Deserialize<'de>,
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::value::{
            BytesDeserializer, SeqAccessDeserializer, StrDeserializer, StringDeserializer,
        };
        use serde::de::{Error, SeqAccess, Visitor};
        use std::fmt;
        use std::marker::PhantomData;

        struct Shape<T, U>(PhantomData<ListOr<T, U>>);

        impl<'de, T, U> Visitor<'de> for Shape<T, U>
        where
            T: serde::Deserialize<'de>,
            U: serde::Deserialize<'de>,
        {
            type Value = ListOr<T, U>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a list or a non-list content value")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                serde::Deserialize::deserialize(SeqAccessDeserializer::new(seq)).map(ListOr::List)
            }

            fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
                U::deserialize(StrDeserializer::new(text)).map(ListOr::Other)
            }

            fn visit_string<E: Error>(self, text: String) -> Result<Self::Value, E> {
                U::deserialize(StringDeserializer::new(text)).map(ListOr::Other)
            }

            fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                U::deserialize(BytesDeserializer::new(bytes)).map(ListOr::Other)
            }
        }

        deserializer.deserialize_any(Shape(PhantomData))
    }
}

pub(crate) enum StringOrEither<A, B> {
    String(String),
    First(A),
    Second(B),
}

// Keep the existing variant order for lists that Serde can also decode as positional structs.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum FirstOrSecond<A, B> {
    First(A),
    Second(B),
}

impl<A, B> From<FirstOrSecond<A, B>> for StringOrEither<A, B> {
    fn from(value: FirstOrSecond<A, B>) -> Self {
        match value {
            FirstOrSecond::First(first) => Self::First(first),
            FirstOrSecond::Second(second) => Self::Second(second),
        }
    }
}

impl<'de, A: Deserialize<'de>, B: Deserialize<'de>> Deserialize<'de> for StringOrEither<A, B> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};
        use std::fmt;
        use std::marker::PhantomData;

        struct Shape<A, B>(PhantomData<(A, B)>);

        impl<'de, A: Deserialize<'de>, B: Deserialize<'de>> Visitor<'de> for Shape<A, B> {
            type Value = StringOrEither<A, B>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string, list, or object")
            }

            fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
                Ok(StringOrEither::String(text.to_owned()))
            }

            fn visit_string<E: Error>(self, text: String) -> Result<Self::Value, E> {
                Ok(StringOrEither::String(text))
            }

            fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                std::str::from_utf8(bytes)
                    .map(|text| StringOrEither::String(text.to_owned()))
                    .map_err(E::custom)
            }

            fn visit_seq<S: SeqAccess<'de>>(self, seq: S) -> Result<Self::Value, S::Error> {
                FirstOrSecond::deserialize(SeqAccessDeserializer::new(seq)).map(Into::into)
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                FirstOrSecond::deserialize(MapAccessDeserializer::new(map)).map(Into::into)
            }
        }

        deserializer.deserialize_any(Shape(PhantomData))
    }
}

#[cfg(feature = "openai")]
pub(crate) fn deserialize_content_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    use serde::de::Error;
    match <ListOr<T, serde::de::IgnoredAny> as serde::Deserialize>::deserialize(deserializer)? {
        ListOr::List(parts) => Ok(parts),
        ListOr::Other(_) => Err(D::Error::custom("expected a content list")),
    }
}

#[cfg(feature = "anthropic")]
pub(crate) fn has_string_content(data: &impl ImportValue) -> bool {
    #[derive(serde::Deserialize)]
    struct StringContent {
        #[serde(rename = "content", deserialize_with = "string_shape")]
        _content: (),
    }

    fn string_shape<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
        struct StringShape;

        impl serde::de::Visitor<'_> for StringShape {
            type Value = ();

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
                Ok(())
            }
        }

        deserializer.deserialize_str(StringShape)
    }

    data.kind() == InputKind::Object && data.parse::<StringContent>().is_some()
}

pub(crate) type MessageParser<V> = fn(&V) -> Option<Vec<Message>>;

pub(crate) fn try_parsers_in_order<V: ImportValue>(
    data: &V,
    parsers: &[MessageParser<V>],
) -> Option<Vec<Message>> {
    for parser in parsers {
        if let Some(messages) = parser(data)
            && !messages.is_empty()
        {
            return Some(messages);
        }
    }
    None
}

pub(crate) fn non_empty_messages(messages: Vec<Message>) -> Option<Vec<Message>> {
    if messages.is_empty() {
        None
    } else {
        Some(messages)
    }
}

pub(crate) fn try_parse<T>(data: &impl ImportValue) -> Option<T>
where
    T: DeserializeOwned,
{
    data.parse()
}

pub(crate) fn try_convert_non_empty<T>(value: T) -> Option<Vec<Message>>
where
    Vec<Message>: TryFromLLM<T>,
{
    let messages = <Vec<Message> as TryFromLLM<T>>::try_from(value).ok()?;
    non_empty_messages(messages)
}

pub(crate) fn try_parse_vec_or_single<T>(data: &impl ImportValue) -> Option<Vec<T>>
where
    T: DeserializeOwned,
{
    match data.kind() {
        InputKind::Array => try_parse::<Vec<T>>(data),
        InputKind::Object => try_parse::<T>(data).map(|item| vec![item]),
        _ => None,
    }
}

#[cfg(all(test, any(feature = "anthropic", feature = "openai")))]
mod tests {
    use crate::serde_json::json;
    use serde::Deserialize;

    #[cfg(feature = "openai")]
    #[test]
    fn chat_completions_content_deserializes_string_and_array() {
        use crate::providers::openai::convert::ChatCompletionRequestMessageContentExt;
        use crate::providers::openai::generated::PurpleType;

        let content = ChatCompletionRequestMessageContentExt::deserialize(&json!("hello"))
            .expect("string content should deserialize");
        assert!(
            matches!(content, ChatCompletionRequestMessageContentExt::String(text) if text == "hello")
        );

        let content = ChatCompletionRequestMessageContentExt::deserialize(&json!([
            {"type": "text", "text": "hello"}
        ]))
        .expect("array content should deserialize");
        let ChatCompletionRequestMessageContentExt::Parts(parts) = content else {
            panic!("expected Chat Completions content parts");
        };
        let [part] = parts.as_slice() else {
            panic!("expected one Chat Completions content part");
        };
        assert_eq!(part.base.content_part_type, PurpleType::Text);
        assert_eq!(part.base.text.as_deref(), Some("hello"));
    }

    #[cfg(feature = "anthropic")]
    #[test]
    fn anthropic_content_deserializes_string_and_array() {
        use crate::providers::anthropic::generated::{InputContentBlockType, MessageContent};

        let content = MessageContent::deserialize(&json!("hello"))
            .expect("string content should deserialize");
        assert_eq!(content, MessageContent::PurpleString("hello".to_owned()));

        let content = MessageContent::deserialize(&json!([{"type": "text", "text": "hello"}]))
            .expect("array content should deserialize");
        let MessageContent::InputContentBlockArray(blocks) = content else {
            panic!("expected Anthropic content blocks");
        };
        let [block] = blocks.as_slice() else {
            panic!("expected one Anthropic content block");
        };
        assert_eq!(block.input_content_block_type, InputContentBlockType::Text);
        assert_eq!(block.text.as_deref(), Some("hello"));
    }

    #[cfg(feature = "openai")]
    #[test]
    fn responses_content_deserializes_string_and_array() {
        use crate::providers::openai::generated::{HilariousType, InputItemContent};

        let content = InputItemContent::deserialize(&json!("hello"))
            .expect("string content should deserialize");
        assert_eq!(content, InputItemContent::String("hello".to_owned()));

        let content = InputItemContent::deserialize(&json!([
            {"type": "input_text", "text": "hello"}
        ]))
        .expect("array content should deserialize");
        let InputItemContent::InputContentArray(parts) = content else {
            panic!("expected Responses content parts");
        };
        let [part] = parts.as_slice() else {
            panic!("expected one Responses content part");
        };
        assert_eq!(part.input_content_type, HilariousType::InputText);
        assert_eq!(part.text.as_deref(), Some("hello"));
    }

    #[cfg(feature = "anthropic")]
    // The fast string path must not change structured tool results.
    #[test]
    fn anthropic_tool_content_preserves_wire_shapes() {
        use crate::providers::anthropic::generated::InputContentBlockContent;

        for value in [
            json!("tool result"),
            json!([{"type": "text", "text": "tool result"}]),
            json!({"type": "web_search_tool_result_error"}),
        ] {
            let content = InputContentBlockContent::deserialize(&value).unwrap();
            assert_eq!(crate::serde_json::to_value(content).unwrap(), value);
        }
    }

    #[cfg(feature = "openai")]
    // A positional screenshot must still take precedence over a list of content parts.
    #[test]
    fn responses_input_and_tool_output_preserve_wire_shapes() {
        use crate::providers::openai::generated::{InputParam, Output, OutputUnion};

        for value in [
            json!("prompt"),
            json!([{"role": "user", "content": "prompt"}]),
        ] {
            let input = InputParam::deserialize(&value).unwrap();
            assert_eq!(crate::serde_json::to_value(input).unwrap(), value);
        }

        let screenshot = json!({"type": "computer_screenshot", "file_id": "file-id"});
        for (value, expected) in [
            (json!("tool result"), json!("tool result")),
            (
                json!([{"type": "input_text", "text": "tool result"}]),
                json!([{"type": "input_text", "text": "tool result"}]),
            ),
            (screenshot.clone(), screenshot.clone()),
            (json!(["file-id", null, "computer_screenshot"]), screenshot),
        ] {
            let output = Output::deserialize(&value).unwrap();
            let output_union = OutputUnion::deserialize(&value).unwrap();
            assert_eq!(crate::serde_json::to_value(output).unwrap(), expected);
            assert_eq!(crate::serde_json::to_value(output_union).unwrap(), expected);
        }
    }

    #[cfg(feature = "openai")]
    #[test]
    fn content_list_rejects_long_string_without_echoing_it() {
        let fragment = "long message content";
        let content = json!(fragment.repeat(16 * 1024));
        let error = super::deserialize_content_list::<_, serde::de::IgnoredAny>(&content)
            .expect_err("list-only content should reject strings")
            .to_string();

        assert!(!error.contains(fragment), "error echoed the input text");
        assert_eq!(error, "expected a content list");
    }
}
