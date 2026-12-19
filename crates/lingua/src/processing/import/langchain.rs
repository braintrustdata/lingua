use crate::import_value::ImportValue;
use crate::serde_json;
use crate::serde_json::Value;
use crate::universal::{
    AssistantContent, AssistantContentPart, Message, TextContentPart, ToolCallArguments,
    ToolContentPart, ToolResultContentPart, UserContent, UserContentPart,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct LangChainMessagesWrapperCompat {
    messages: Vec<LangChainMessageCompat>,
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainLlmResultCompat {
    generations: Vec<Vec<LangChainGenerationCompat>>,
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainGenerationCompat {
    message: Option<LangChainMessageCompat>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum LangChainMessageCompat {
    Python(LangChainPythonMessageCompat),
    Js(LangChainJsMessageCompat),
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainPythonMessageCompat {
    #[serde(rename = "type")]
    message_type: String,
    content: Value,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    tool_call_id: Option<String>,
    #[serde(default)]
    tool_calls: Vec<LangChainToolCallCompat>,
    #[serde(default)]
    additional_kwargs: LangChainAdditionalKwargsCompat,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LangChainAdditionalKwargsCompat {
    #[serde(default)]
    tool_calls: Vec<LangChainToolCallCompat>,
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainJsMessageCompat {
    lc: Value,
    id: Vec<String>,
    kwargs: LangChainJsKwargsCompat,
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainJsKwargsCompat {
    content: Value,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    tool_call_id: Option<String>,
    #[serde(default)]
    tool_calls: Vec<LangChainToolCallCompat>,
    #[serde(default)]
    additional_kwargs: LangChainAdditionalKwargsCompat,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum LangChainToolCallCompat {
    LangChain(LangChainNativeToolCallCompat),
    OpenAi(OpenAiToolCallCompat),
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainNativeToolCallCompat {
    id: String,
    name: String,
    #[serde(default)]
    args: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct OpenAiToolCallCompat {
    id: String,
    function: OpenAiFunctionCompat,
}

#[derive(Debug, Clone, Deserialize)]
struct OpenAiFunctionCompat {
    name: String,
    arguments: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
enum LangChainContentPartCompat {
    #[serde(rename = "text", alias = "input_text", alias = "output_text")]
    Text {
        text: String,
        #[serde(default)]
        extras: Option<LangChainContentPartExtrasCompat>,
    },
    #[serde(rename = "thinking")]
    Thinking {
        thinking: String,
        #[serde(default)]
        signature: Option<String>,
        #[serde(default)]
        extras: Option<LangChainContentPartExtrasCompat>,
    },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: LangChainImageUrlCompat },
    #[serde(rename = "image")]
    Image { source: Value },
    #[serde(rename = "file")]
    File { file: LangChainFilePartCompat },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LangChainContentPartExtrasCompat {
    #[serde(default)]
    signature: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainImageUrlCompat {
    url: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainFilePartCompat {
    file_data: Value,
    #[serde(default)]
    filename: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct LangChainAttachmentCompat {
    #[serde(default, alias = "contentType")]
    content_type: Option<String>,
}

#[derive(Debug, Clone)]
enum LangChainRole {
    System,
    User,
    Assistant,
    Tool,
    Function,
}

#[derive(Debug, Clone)]
struct NormalizedLangChainMessage {
    role: LangChainRole,
    content: Value,
    name: Option<String>,
    id: Option<String>,
    tool_call_id: Option<String>,
    tool_calls: Vec<LangChainToolCallCompat>,
}

fn normalize_role(message_type: &str) -> Option<LangChainRole> {
    let lower = message_type.to_ascii_lowercase();
    if lower.contains("human") {
        return Some(LangChainRole::User);
    }
    if lower.contains("ai") || lower.contains("assistant") {
        return Some(LangChainRole::Assistant);
    }
    if lower.contains("system") {
        return Some(LangChainRole::System);
    }
    if lower.contains("tool") {
        return Some(LangChainRole::Tool);
    }
    if lower.contains("function") {
        return Some(LangChainRole::Function);
    }
    None
}

fn normalize_langchain_message(
    message: LangChainMessageCompat,
) -> Option<NormalizedLangChainMessage> {
    match message {
        LangChainMessageCompat::Python(python) => {
            let role = normalize_role(&python.message_type)?;
            let mut tool_calls = python.tool_calls;
            tool_calls.extend(python.additional_kwargs.tool_calls);
            Some(NormalizedLangChainMessage {
                role,
                content: python.content,
                name: python.name,
                id: python.id,
                tool_call_id: python.tool_call_id,
                tool_calls,
            })
        }
        LangChainMessageCompat::Js(js) => {
            if js.id.is_empty() || js.lc.is_null() {
                return None;
            }
            let message_type = js.id.last()?;
            let role = normalize_role(message_type)?;
            let mut tool_calls = js.kwargs.tool_calls;
            tool_calls.extend(js.kwargs.additional_kwargs.tool_calls);
            Some(NormalizedLangChainMessage {
                role,
                content: js.kwargs.content,
                name: js.kwargs.name,
                id: js.kwargs.id,
                tool_call_id: js.kwargs.tool_call_id,
                tool_calls,
            })
        }
    }
}

fn value_to_string(value: Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(boolean) => Some(boolean.to_string()),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(&value).ok(),
        Value::Null => None,
    }
}

fn parse_user_content(value: Value) -> Option<UserContent> {
    match value {
        Value::String(text) => Some(UserContent::String(text)),
        Value::Array(parts) => {
            let mut converted_parts = Vec::new();
            for part in parts {
                let parsed = serde_json::from_value::<LangChainContentPartCompat>(part);
                let Ok(parsed) = parsed else {
                    continue;
                };
                match parsed {
                    LangChainContentPartCompat::Text { text, .. } => {
                        converted_parts.push(UserContentPart::Text(TextContentPart {
                            text,
                            encrypted_content: None,
                            cache_control: None,
                            provider_options: None,
                        }))
                    }
                    LangChainContentPartCompat::ImageUrl { image_url } => {
                        converted_parts.push(UserContentPart::Image {
                            image: serde_json::json!({
                                "type": "image_url",
                                "image_url": { "url": image_url.url }
                            }),
                            media_type: None,
                            provider_options: None,
                        })
                    }
                    LangChainContentPartCompat::Image { source } => {
                        converted_parts.push(UserContentPart::Image {
                            image: serde_json::json!({
                                "type": "image_url",
                                "image_url": { "url": source }
                            }),
                            media_type: None,
                            provider_options: None,
                        })
                    }
                    LangChainContentPartCompat::File { file } => {
                        let media_type = serde_json::from_value::<LangChainAttachmentCompat>(
                            file.file_data.clone(),
                        )
                        .ok()
                        .and_then(|attachment| attachment.content_type)
                        .unwrap_or_else(|| "application/octet-stream".to_string());
                        converted_parts.push(UserContentPart::File {
                            data: file.file_data,
                            filename: file.filename,
                            media_type,
                            provider_options: None,
                        });
                    }
                    LangChainContentPartCompat::ToolUse { .. } => {}
                    LangChainContentPartCompat::Thinking { .. } => {}
                }
            }
            if converted_parts.is_empty() {
                None
            } else {
                Some(UserContent::Array(converted_parts))
            }
        }
        other => value_to_string(other).map(UserContent::String),
    }
}

fn parse_tool_call_arguments(value: Option<Value>) -> ToolCallArguments {
    match value {
        Some(Value::Object(map)) => ToolCallArguments::Valid(map),
        Some(Value::String(text)) => ToolCallArguments::Invalid(text),
        Some(other) => match serde_json::to_string(&other) {
            Ok(text) => ToolCallArguments::Invalid(text),
            Err(_) => ToolCallArguments::Invalid(String::new()),
        },
        None => ToolCallArguments::Invalid(String::new()),
    }
}

fn convert_tool_call(tool_call: LangChainToolCallCompat) -> AssistantContentPart {
    match tool_call {
        LangChainToolCallCompat::LangChain(native) => AssistantContentPart::ToolCall {
            tool_call_id: native.id,
            tool_name: native.name,
            arguments: parse_tool_call_arguments(native.args),
            caller: None,
            encrypted_content: None,
            provider_options: None,
            status: None,
            provider_executed: None,
        },
        LangChainToolCallCompat::OpenAi(openai) => AssistantContentPart::ToolCall {
            tool_call_id: openai.id,
            tool_name: openai.function.name,
            arguments: parse_tool_call_arguments(Some(openai.function.arguments)),
            caller: None,
            encrypted_content: None,
            provider_options: None,
            status: None,
            provider_executed: None,
        },
    }
}

fn parse_assistant_content(
    content: Value,
    tool_calls: Vec<LangChainToolCallCompat>,
) -> Option<AssistantContent> {
    if tool_calls.is_empty() {
        return match content {
            Value::String(text) => Some(AssistantContent::String(text)),
            Value::Array(values) => {
                let mut parts = Vec::new();
                let parsed_parts: Vec<_> = values
                    .into_iter()
                    .filter_map(|value| {
                        serde_json::from_value::<LangChainContentPartCompat>(value).ok()
                    })
                    .collect();
                let fallback_signatures: Vec<_> = (0..parsed_parts.len())
                    .map(|index| adjacent_text_signature(&parsed_parts, index))
                    .collect();
                for (index, parsed) in parsed_parts.into_iter().enumerate() {
                    match parsed {
                        LangChainContentPartCompat::Text { text, .. } => {
                            parts.push(AssistantContentPart::Text(TextContentPart {
                                text,
                                encrypted_content: None,
                                cache_control: None,
                                provider_options: None,
                            }));
                        }
                        LangChainContentPartCompat::ToolUse { id, name, input } => {
                            parts.push(AssistantContentPart::ToolCall {
                                tool_call_id: id,
                                tool_name: name,
                                arguments: parse_tool_call_arguments(Some(input)),
                                caller: None,
                                encrypted_content: None,
                                provider_options: None,
                                status: None,
                                provider_executed: None,
                            });
                        }
                        LangChainContentPartCompat::Thinking {
                            thinking,
                            signature,
                            extras,
                        } => {
                            parts.push(reasoning_part(
                                thinking,
                                signature,
                                extras,
                                fallback_signatures[index].clone(),
                            ));
                        }
                        _ => {}
                    }
                }
                if parts.is_empty() {
                    None
                } else {
                    Some(AssistantContent::Array(parts))
                }
            }
            other => value_to_string(other).map(AssistantContent::String),
        };
    }

    let mut parts = Vec::new();

    match content {
        Value::String(text) => {
            if !text.is_empty() {
                parts.push(AssistantContentPart::Text(TextContentPart {
                    text,
                    encrypted_content: None,
                    cache_control: None,
                    provider_options: None,
                }));
            }
        }
        Value::Array(values) => {
            let parsed_parts: Vec<_> = values
                .into_iter()
                .filter_map(|value| {
                    serde_json::from_value::<LangChainContentPartCompat>(value).ok()
                })
                .collect();
            let fallback_signatures: Vec<_> = (0..parsed_parts.len())
                .map(|index| adjacent_text_signature(&parsed_parts, index))
                .collect();
            for (index, parsed) in parsed_parts.into_iter().enumerate() {
                match parsed {
                    LangChainContentPartCompat::Text { text, .. } => {
                        parts.push(AssistantContentPart::Text(TextContentPart {
                            text,
                            encrypted_content: None,
                            cache_control: None,
                            provider_options: None,
                        }));
                    }
                    LangChainContentPartCompat::Thinking {
                        thinking,
                        signature,
                        extras,
                    } => {
                        parts.push(reasoning_part(
                            thinking,
                            signature,
                            extras,
                            fallback_signatures[index].clone(),
                        ));
                    }
                    // When tool_calls is non-empty, ToolUse blocks in content[] are the
                    // same tool calls in provider format (Anthropic/Bedrock). Skip them
                    // here — they are already captured by the tool_calls loop below.
                    LangChainContentPartCompat::ToolUse { .. } => {}
                    _ => {}
                }
            }
        }
        other => {
            if let Some(text) = value_to_string(other)
                && !text.is_empty()
            {
                parts.push(AssistantContentPart::Text(TextContentPart {
                    text,
                    encrypted_content: None,
                    cache_control: None,
                    provider_options: None,
                }));
            }
        }
    }

    for tool_call in tool_calls {
        parts.push(convert_tool_call(tool_call));
    }

    if parts.is_empty() {
        None
    } else {
        Some(AssistantContent::Array(parts))
    }
}

fn adjacent_text_signature(
    parts: &[LangChainContentPartCompat],
    thinking_index: usize,
) -> Option<String> {
    [thinking_index.checked_add(1), thinking_index.checked_sub(1)]
        .into_iter()
        .flatten()
        .find_map(|index| match parts.get(index) {
            Some(LangChainContentPartCompat::Text { extras, .. }) => {
                extras.as_ref().and_then(|extras| extras.signature.clone())
            }
            _ => None,
        })
}

fn reasoning_part(
    text: String,
    signature: Option<String>,
    extras: Option<LangChainContentPartExtrasCompat>,
    fallback_signature: Option<String>,
) -> AssistantContentPart {
    AssistantContentPart::Reasoning {
        text,
        encrypted_content: signature
            .or_else(|| extras.and_then(|extras| extras.signature))
            .or(fallback_signature),
    }
}

fn parse_tool_message_content(
    content: Value,
    name: Option<String>,
    tool_call_id: Option<String>,
    id: Option<String>,
) -> Option<Message> {
    let tool_call_id = tool_call_id.or(id)?;
    let tool_name = name.unwrap_or_default();
    let output = match content {
        Value::String(text) => match serde_json::from_str::<Value>(&text) {
            Ok(parsed) => parsed,
            Err(_) => Value::String(text),
        },
        other => other,
    };
    Some(Message::Tool {
        content: vec![ToolContentPart::ToolResult(ToolResultContentPart {
            tool_call_id,
            tool_name,
            output,
            custom_tool_call: None,
            caller: None,
            provider_options: None,
        })],
    })
}

fn convert_message(normalized: NormalizedLangChainMessage) -> Option<Message> {
    match normalized.role {
        LangChainRole::System => Some(Message::System {
            content: parse_user_content(normalized.content)?,
        }),
        LangChainRole::User => Some(Message::User {
            content: parse_user_content(normalized.content)?,
        }),
        LangChainRole::Assistant | LangChainRole::Function => Some(Message::Assistant {
            content: parse_assistant_content(normalized.content, normalized.tool_calls)?,
            id: None,
        }),
        LangChainRole::Tool => parse_tool_message_content(
            normalized.content,
            normalized.name,
            normalized.tool_call_id,
            normalized.id,
        ),
    }
}

fn try_parse_messages(messages: Vec<LangChainMessageCompat>) -> Option<Vec<Message>> {
    let mut converted = Vec::new();
    for message in messages {
        let normalized = normalize_langchain_message(message)?;
        let converted_message = convert_message(normalized)?;
        converted.push(converted_message);
    }
    if converted.is_empty() {
        None
    } else {
        Some(converted)
    }
}

fn parse_message_source(data: &impl ImportValue) -> Option<LangChainMessageCompat> {
    data.parse::<LangChainPythonMessageCompat>()
        .map(LangChainMessageCompat::Python)
        .or_else(|| {
            data.parse::<LangChainJsMessageCompat>()
                .map(LangChainMessageCompat::Js)
        })
}

fn parse_sequence_source(data: &impl ImportValue) -> Option<Vec<LangChainMessageCompat>> {
    data.array()?
        .map(|item| parse_message_source(&item))
        .collect()
}

fn try_parse_input_shape(data: &impl ImportValue) -> Option<Vec<Message>> {
    if let Some(items) = data.array() {
        let nested: Option<Vec<_>> = items.map(|item| parse_sequence_source(&item)).collect();
        if let Some(nested) = nested {
            return try_parse_messages(nested.into_iter().next()?);
        }
    }
    if let Some(wrapper) = data.parse::<LangChainMessagesWrapperCompat>() {
        return try_parse_messages(wrapper.messages);
    }
    if let Some(messages) = parse_sequence_source(data) {
        return try_parse_messages(messages);
    }
    try_parse_messages(vec![parse_message_source(data)?])
}

fn try_parse_output_shape(data: &impl ImportValue) -> Option<Vec<Message>> {
    if let Some(result) = data.parse::<LangChainLlmResultCompat>() {
        let first_batch = result.generations.into_iter().next()?;
        let messages: Option<Vec<LangChainMessageCompat>> = first_batch
            .into_iter()
            .map(|generation| generation.message)
            .collect();
        return try_parse_messages(messages?);
    }
    if let Some(wrapper) = data.parse::<LangChainMessagesWrapperCompat>() {
        return try_parse_messages(wrapper.messages);
    }
    try_parse_messages(vec![parse_message_source(data)?])
}

pub(crate) fn try_parse_langchain_for_import(data: &impl ImportValue) -> Option<Vec<Message>> {
    if let Some(mut items) = data.array()
        && items
            .next()
            .is_some_and(|v| v.kind() == crate::import_value::InputKind::Object)
        && items
            .next()
            .is_some_and(|v| v.kind() == crate::import_value::InputKind::Object)
    {
        return try_parse_messages(parse_sequence_source(data)?);
    }
    try_parse_input_shape(data).or_else(|| try_parse_output_shape(data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::universal::{AssistantContent, AssistantContentPart, Message, ToolCallArguments};

    /// LangGraph (Anthropic/Bedrock) populates both `content[{type:"tool_use",...}]` and
    /// `tool_calls[{id,name,args,...}]` on the same AIMessage. The importer must emit
    /// exactly one ToolCall part — not two.
    #[test]
    fn test_no_duplicate_tool_calls_when_both_content_and_tool_calls_present() {
        let input = crate::serde_json::json!([{
            "type": "AIMessage",
            "content": [{"type": "tool_use", "id": "tooluse_abc", "name": "get_weather", "input": {"city": "Paris", "days": 5}}],
            "tool_calls": [{"id": "tooluse_abc", "name": "get_weather", "args": {"city": "Paris", "days": 5}}]
        }]);

        let messages = try_parse_langchain_for_import(&input).expect("should parse successfully");
        assert_eq!(messages.len(), 1);

        let Message::Assistant { content, .. } = &messages[0] else {
            panic!("expected assistant message, got {:?}", messages[0]);
        };

        let AssistantContent::Array(parts) = content else {
            panic!("expected array content, got {:?}", content);
        };

        let tool_call_parts: Vec<_> = parts
            .iter()
            .filter(|p| matches!(p, AssistantContentPart::ToolCall { .. }))
            .collect();

        assert_eq!(
            tool_call_parts.len(),
            1,
            "expected exactly one ToolCall part, got {}: {:?}",
            tool_call_parts.len(),
            tool_call_parts
        );

        let AssistantContentPart::ToolCall {
            tool_call_id,
            tool_name,
            arguments,
            ..
        } = tool_call_parts[0]
        else {
            unreachable!()
        };

        assert_eq!(tool_call_id, "tooluse_abc");
        assert_eq!(tool_name, "get_weather");
        assert!(
            matches!(arguments, ToolCallArguments::Valid(_)),
            "expected Valid arguments"
        );
    }

    /// When tool_calls is non-empty but content also has a text preamble, the text
    /// part should still be included alongside the single tool call.
    #[test]
    fn test_text_preamble_preserved_with_tool_calls() {
        let input = crate::serde_json::json!([{
            "type": "AIMessage",
            "content": [
                {"type": "text", "text": "Let me check the weather for you."},
                {"type": "tool_use", "id": "tooluse_xyz", "name": "get_weather", "input": {"city": "London"}}
            ],
            "tool_calls": [{"id": "tooluse_xyz", "name": "get_weather", "args": {"city": "London"}}]
        }]);

        let messages = try_parse_langchain_for_import(&input).expect("should parse successfully");
        assert_eq!(messages.len(), 1);

        let Message::Assistant { content, .. } = &messages[0] else {
            panic!("expected assistant message");
        };

        let AssistantContent::Array(parts) = content else {
            panic!("expected array content");
        };

        let text_parts: Vec<_> = parts
            .iter()
            .filter(|p| matches!(p, AssistantContentPart::Text(_)))
            .collect();
        let tool_call_parts: Vec<_> = parts
            .iter()
            .filter(|p| matches!(p, AssistantContentPart::ToolCall { .. }))
            .collect();

        assert_eq!(text_parts.len(), 1, "expected one text part");
        assert_eq!(tool_call_parts.len(), 1, "expected one tool call part");
    }

    #[test]
    fn imports_langchain_llm_result_thinking_with_text_signature() {
        let input = crate::serde_json::json!({
            "generations": [[{
                "generation_info": {
                    "finish_reason": "STOP",
                    "model_name": "gemini-3-flash-preview"
                },
                "message": {
                    "additional_kwargs": {},
                    "content": [
                        {"thinking": "blah blah blah", "type": "thinking"},
                        {
                            "extras": {"signature": "signature-value"},
                            "text": "visible answer",
                            "type": "text"
                        },
                        {"thinking": "more reasoning", "type": "thinking"},
                        {
                            "extras": {"signature": "second-signature"},
                            "text": "more visible answer",
                            "type": "text"
                        }
                    ],
                    "id": "message-id",
                    "response_metadata": {},
                    "type": "ai"
                },
                "text": "visible answer",
                "type": "ChatGeneration"
            }]],
            "llm_output": {},
            "type": "LLMResult"
        });

        let messages =
            try_parse_langchain_for_import(&input).expect("expected LangChain result to parse");
        let Message::Assistant { content, .. } = &messages[0] else {
            panic!("expected assistant message");
        };
        let AssistantContent::Array(parts) = content else {
            panic!("expected assistant content parts");
        };

        assert!(matches!(
            &parts[0],
            AssistantContentPart::Reasoning {
                text,
                encrypted_content: Some(signature),
            } if text == "blah blah blah" && signature == "signature-value"
        ));
        assert!(matches!(
            &parts[1],
            AssistantContentPart::Text(TextContentPart { text, .. })
                if text == "visible answer"
        ));
        assert!(matches!(
            &parts[2],
            AssistantContentPart::Reasoning {
                text,
                encrypted_content: Some(signature),
            } if text == "more reasoning" && signature == "second-signature"
        ));
        assert!(matches!(
            &parts[3],
            AssistantContentPart::Text(TextContentPart { text, .. })
                if text == "more visible answer"
        ));
    }

    #[test]
    fn imports_langchain_thinking_with_top_level_signature() {
        let input = crate::serde_json::json!([{
            "type": "AIMessage",
            "content": [
                {
                    "thinking": "internal reasoning",
                    "signature": "reasoning-signature",
                    "type": "thinking"
                },
                {"text": "visible answer", "type": "text"}
            ]
        }]);

        let messages =
            try_parse_langchain_for_import(&input).expect("expected LangChain message to parse");
        let Message::Assistant { content, .. } = &messages[0] else {
            panic!("expected assistant message");
        };
        let AssistantContent::Array(parts) = content else {
            panic!("expected assistant content parts");
        };

        assert!(matches!(
            &parts[0],
            AssistantContentPart::Reasoning {
                text,
                encrypted_content: Some(signature),
            } if text == "internal reasoning" && signature == "reasoning-signature"
        ));
    }
}
