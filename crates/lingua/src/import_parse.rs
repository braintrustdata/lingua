use crate::import_value::{ImportValue, InputKind};
use crate::universal::Message;
use crate::universal::convert::TryFromLLM;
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
