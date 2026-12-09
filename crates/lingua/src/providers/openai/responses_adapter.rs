/*!
OpenAI Responses API adapter.

This module provides the `ResponsesAdapter` for the Responses API,
which is used by reasoning models like o1 and o3.
*/

use std::collections::BTreeMap;

use crate::capabilities::ProviderFormat;

use crate::error::ConvertError;
use crate::processing::adapters::{
    ProviderAdapter, insert_opt_bool, insert_opt_f64, insert_opt_i64,
};
use crate::processing::transform::TransformError;
use crate::providers::openai::adapter::{
    parse_openai_chat_extras, served_service_tier_from_openai,
};
use crate::providers::openai::capabilities::{
    apply_model_transforms, clamp_reasoning_effort_for_model,
    strip_unsupported_responses_prompt_cache_breakpoints,
    strip_unsupported_responses_prompt_variable_cache_breakpoints,
    supports_prompt_cache_breakpoint,
};
use crate::providers::openai::convert::{
    responses_input_values_from_universal_context, responses_output_values_from_universal_context,
};
use crate::providers::openai::generated::{
    InputItem, InputItemContent, InputItemRole, InputItemType, InputParam, Instructions,
    MessagePhase, OutputItemType, Prompt, ServiceTier,
};
use crate::providers::openai::params::{
    OpenAIReasoning, OpenAIResponsesExtrasView, OpenAIResponsesParams,
};
use crate::providers::openai::tool_parsing::parse_openai_responses_tools_array;
use crate::providers::openai::{try_parse_responses, universal_to_responses_input};
use crate::serde_json::{self, Map, Value};
use crate::universal::convert::TryFromLLM;
use crate::universal::message::{
    AssistantContent, Message, TextContentPart, UserContent, UserContentPart,
};
use crate::universal::tools::tools_to_responses_value;
use crate::universal::{
    ConversationReference, ConversationReferenceType, FinishReason, PLACEHOLDER_ID,
    PLACEHOLDER_MODEL, ServedServiceTier, TokenBudget, UniversalParams, UniversalRequest,
    UniversalResponse, UniversalStreamChoice, UniversalStreamChunk, UniversalToolCallDelta,
    UniversalToolFunctionDelta, UniversalUsage,
};
use serde::Deserialize;
use std::convert::TryInto;

const OPENAI_RESPONSES_MIN_MAX_OUTPUT_TOKENS: i64 = 16;

fn system_text(message: &Message) -> Option<&str> {
    match message {
        Message::System { content } => match content {
            UserContent::String(text) => Some(text.as_str()),
            UserContent::Array(parts) => {
                if parts.len() != 1 {
                    return None;
                }
                match &parts[0] {
                    UserContentPart::Text(TextContentPart { text, .. }) => Some(text.as_str()),
                    _ => None,
                }
            }
        },
        _ => None,
    }
}

/// Adapter for OpenAI Responses API (used by reasoning models like o1).
pub struct ResponsesAdapter;

pub(crate) fn responses_stream_events_from_universal(
    chunk: &UniversalStreamChunk,
) -> Result<Vec<Value>, TransformError> {
    responses_stream_events_from_universal_with_output_index_offset(chunk, None, 0, 0)
}

pub(crate) fn responses_stream_events_from_universal_with_output_index_offset(
    chunk: &UniversalStreamChunk,
    text_output_index: Option<u32>,
    tool_output_index_offset: u32,
    sequence_number: u64,
) -> Result<Vec<Value>, TransformError> {
    let Some(choice) = chunk.choices.first() else {
        return Ok(Vec::new());
    };

    let mut events = Vec::new();
    let mut next_sequence_number = sequence_number;
    if let Some(delta) = choice.delta_view() {
        let reasoning_output_index = choice.index;
        let base_output_index = choice.index.max(tool_output_index_offset);
        let reasoning = delta
            .reasoning
            .iter()
            .filter_map(|r| r.content.as_deref())
            .collect::<String>();
        if !reasoning.is_empty() {
            events.push(serde_json::json!({
                "type": "response.reasoning_summary_text.delta",
                "output_index": reasoning_output_index,
                "item_id": responses_reasoning_item_id(reasoning_output_index),
                "summary_index": 0,
                "delta": reasoning,
                "sequence_number": next_sequence_number
            }));
            next_sequence_number += 1;
        }
        let mut next_output_index = base_output_index;
        if !reasoning.is_empty() {
            next_output_index = next_output_index.max(reasoning_output_index + 1);
        }

        if let Some(content) = delta.content.as_deref().filter(|s| !s.is_empty()) {
            let output_index = text_output_index.unwrap_or(next_output_index);
            next_output_index = next_output_index.max(output_index + 1);
            events.push(serde_json::json!({
                "type": "response.output_text.delta",
                "output_index": output_index,
                "item_id": responses_message_item_id(output_index),
                "content_index": 0,
                "delta": content,
                "sequence_number": next_sequence_number
            }));
            next_sequence_number += 1;
        }

        for tool_call in &delta.tool_calls {
            let tool_index = tool_call.index.unwrap_or(0);
            let output_index = if next_output_index == base_output_index {
                tool_index + tool_output_index_offset
            } else {
                next_output_index + tool_index
            };
            let call_id = tool_call.id.as_deref();
            let name = tool_call
                .function
                .as_ref()
                .and_then(|f| f.name.as_deref())
                .unwrap_or("");
            if let Some(call_id) = call_id {
                if tool_call.custom_tool_call == Some(true) {
                    let item_id = custom_tool_call_item_id(output_index);
                    events.push(serde_json::json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": {
                            "id": item_id,
                            "type": "custom_tool_call",
                            "status": "in_progress",
                            "call_id": call_id,
                            "name": name,
                            "input": ""
                        },
                        "sequence_number": next_sequence_number
                    }));
                    next_sequence_number += 1;
                } else {
                    events.push(serde_json::json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": {
                            "id": function_call_item_id(output_index),
                            "type": "function_call",
                            "status": "in_progress",
                            "call_id": call_id,
                            "name": name,
                            "arguments": ""
                        },
                        "sequence_number": next_sequence_number
                    }));
                    next_sequence_number += 1;
                }
            }

            if let Some(arguments) = tool_call
                .function
                .as_ref()
                .and_then(|f| f.arguments.as_deref())
                .filter(|arguments| !arguments.is_empty())
            {
                if tool_call.custom_tool_call == Some(true) {
                    events.push(serde_json::json!({
                        "type": "response.custom_tool_call_input.delta",
                        "output_index": output_index,
                        "item_id": custom_tool_call_item_id(output_index),
                        "delta": arguments,
                        "sequence_number": next_sequence_number
                    }));
                    next_sequence_number += 1;
                } else {
                    events.push(serde_json::json!({
                        "type": "response.function_call_arguments.delta",
                        "output_index": output_index,
                        "item_id": function_call_item_id(output_index),
                        "delta": arguments,
                        "sequence_number": next_sequence_number
                    }));
                    next_sequence_number += 1;
                }
            }
        }
    }

    if choice.finish_reason.is_some() {
        events.push(responses_terminal_stream_event(
            chunk,
            next_sequence_number,
        )?);
    }

    Ok(events)
}

fn custom_tool_call_item_id(output_index: u32) -> String {
    format!("ctc_{output_index}")
}

pub(crate) fn responses_reasoning_item_id(output_index: u32) -> String {
    format!("rs_{output_index}")
}

pub(crate) fn responses_message_item_id(output_index: u32) -> String {
    format!("msg_{output_index}")
}

pub(crate) fn function_call_item_id(output_index: u32) -> String {
    format!("fc_{output_index}")
}

pub(crate) fn responses_created_stream_event_from_universal(
    chunk: &UniversalStreamChunk,
    sequence_number: u64,
) -> Value {
    let id = chunk
        .id
        .clone()
        .unwrap_or_else(|| format!("resp_{}", PLACEHOLDER_ID));
    let mut response = crate::serde_json::json!({
        "id": id,
        "object": "response",
        "model": chunk.model.as_deref().unwrap_or(PLACEHOLDER_MODEL),
        "status": "in_progress",
        "output": []
    });

    if let Some(usage) = &chunk.usage
        && let Some(obj) = response.as_object_mut()
    {
        obj.insert(
            "usage".into(),
            usage.to_provider_value(ProviderFormat::Responses),
        );
    }

    crate::serde_json::json!({
        "type": "response.created",
        "response": response,
        "sequence_number": sequence_number
    })
}

fn responses_terminal_stream_event(
    chunk: &UniversalStreamChunk,
    sequence_number: u64,
) -> Result<Value, TransformError> {
    let finish_reason = chunk.choices.first().and_then(|c| c.finish_reason.as_ref());
    let status = match finish_reason {
        Some(reason)
            if crate::universal::response::FinishReason::from_provider_string(
                reason,
                ProviderFormat::ChatCompletions,
            )
            .is_incomplete() =>
        {
            "incomplete"
        }
        _ => "completed",
    };

    let id = chunk
        .id
        .clone()
        .unwrap_or_else(|| format!("resp_{}", PLACEHOLDER_ID));
    let mut response = match &chunk.usage {
        Some(usage) => serde_json::json!({
            "id": id,
            "object": "response",
            "model": chunk.model.as_deref().unwrap_or(PLACEHOLDER_MODEL),
            "status": status,
            "output": [],
            "usage": usage.to_provider_value(ProviderFormat::Responses)
        }),
        None => serde_json::json!({
            "id": id,
            "object": "response",
            "model": chunk.model.as_deref().unwrap_or(PLACEHOLDER_MODEL),
            "status": status,
            "output": []
        }),
    };
    if let Some(service_tier) =
        chunk
            .served_service_tier
            .and_then(|service_tier| match service_tier {
                ServedServiceTier::Auto
                | ServedServiceTier::Default
                | ServedServiceTier::Fast
                | ServedServiceTier::Flex
                | ServedServiceTier::Priority
                | ServedServiceTier::Scale => Some(service_tier),
                _ => None,
            })
        && let Some(response) = response.as_object_mut()
    {
        let value = serde_json::to_value(service_tier)
            .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
        response.insert("service_tier".into(), value);
    }

    Ok(serde_json::json!({
        "type": if status == "completed" { "response.completed" } else { "response.incomplete" },
        "response": response,
        "sequence_number": sequence_number
    }))
}

#[derive(Debug, Deserialize, Default)]
struct ResponsesStatusView {
    status: Option<String>,
}

#[derive(Deserialize)]
struct ResponsesCompletedEventView {
    response: Option<ResponsesCompletedResponseView>,
}

#[derive(Deserialize)]
struct ResponsesCompletedResponseView {
    #[serde(default)]
    output: Vec<ResponsesOutputItemAddedItem>,
}

#[derive(Debug, Deserialize, Default)]
struct ResponsesOutputItemAddedEvent {
    item: Option<ResponsesOutputItemAddedItem>,
    output_index: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(tag = "type")]
enum ResponsesOutputItemAddedItem {
    #[serde(rename = "message")]
    Message { phase: Option<MessagePhase> },
    #[serde(rename = "function_call")]
    FunctionCall {
        id: Option<String>,
        call_id: Option<String>,
        name: Option<String>,
    },
    #[serde(rename = "custom_tool_call")]
    CustomToolCall {
        id: Option<String>,
        call_id: Option<String>,
        name: Option<String>,
    },
    #[serde(other)]
    #[default]
    Other,
}

impl ResponsesOutputItemAddedItem {
    fn tool_call_start(&self) -> Option<(&str, &str, bool)> {
        match self {
            Self::FunctionCall { call_id, name, .. } => Some((
                call_id.as_deref().unwrap_or(""),
                name.as_deref().unwrap_or(""),
                false,
            )),
            Self::CustomToolCall { call_id, name, .. } => Some((
                call_id.as_deref().unwrap_or(""),
                name.as_deref().unwrap_or(""),
                true,
            )),
            Self::Message { .. } | Self::Other => None,
        }
    }

    /// Identity of a tool-call item, or an error when a required field is absent.
    fn tool_call_identity(&self) -> Result<Option<(String, String, String, bool)>, TransformError> {
        let (id, call_id, name, custom) = match self {
            Self::FunctionCall { id, call_id, name } => (id, call_id, name, false),
            Self::CustomToolCall { id, call_id, name } => (id, call_id, name, true),
            Self::Message { .. } | Self::Other => return Ok(None),
        };
        let missing = |field: &str| {
            TransformError::SerializationFailed(format!(
                "synthesized Responses tool-call item is missing `{field}`"
            ))
        };
        Ok(Some((
            id.clone().ok_or_else(|| missing("id"))?,
            call_id.clone().ok_or_else(|| missing("call_id"))?,
            name.clone().ok_or_else(|| missing("name"))?,
            custom,
        )))
    }
}

/// Typed classification of a native Responses stream event for the stateful
/// Responses → Chat Completions text-message policy.
#[derive(Debug)]
pub(crate) enum ResponsesTextMessageEvent {
    MessageAdded {
        output_index: u32,
        phase: Option<MessagePhase>,
    },
    MessageDone {
        output_index: u32,
        phase: Option<MessagePhase>,
    },
    TextDelta {
        output_index: u32,
    },
    /// A `function_call` or `custom_tool_call` output item started. A turn that
    /// ends on a tool call is complete without a final-answer message.
    ToolCallAdded,
    Completed,
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum ResponsesTextMessageEventView {
    #[serde(rename = "response.output_item.added")]
    OutputItemAdded(ResponsesOutputItemAddedEvent),
    #[serde(rename = "response.output_item.done")]
    OutputItemDone(ResponsesOutputItemAddedEvent),
    #[serde(rename = "response.output_text.delta")]
    OutputTextDelta { output_index: u32 },
    #[serde(rename = "response.completed")]
    Completed,
    #[serde(other)]
    Other,
}

pub(crate) fn responses_text_message_event(
    payload: &Value,
) -> Result<ResponsesTextMessageEvent, TransformError> {
    let event = ResponsesTextMessageEventView::deserialize(payload).map_err(|e| {
        TransformError::DeserializationFailed(format!("Responses stream event: {e}"))
    })?;
    let message_item = |added: ResponsesOutputItemAddedEvent, done: bool| {
        let phase = match added.item {
            Some(ResponsesOutputItemAddedItem::Message { phase }) => phase,
            Some(
                ResponsesOutputItemAddedItem::FunctionCall { .. }
                | ResponsesOutputItemAddedItem::CustomToolCall { .. },
            ) if !done => return Ok(ResponsesTextMessageEvent::ToolCallAdded),
            Some(_) | None => return Ok(ResponsesTextMessageEvent::Other),
        };
        let output_index = added.output_index.ok_or_else(|| {
            TransformError::DeserializationFailed(
                "Responses message item is missing output_index".to_string(),
            )
        })?;
        if done {
            Ok(ResponsesTextMessageEvent::MessageDone {
                output_index,
                phase,
            })
        } else {
            Ok(ResponsesTextMessageEvent::MessageAdded {
                output_index,
                phase,
            })
        }
    };
    match event {
        ResponsesTextMessageEventView::OutputItemAdded(added) => message_item(added, false),
        ResponsesTextMessageEventView::OutputItemDone(added) => message_item(added, true),
        ResponsesTextMessageEventView::OutputTextDelta { output_index } => {
            Ok(ResponsesTextMessageEvent::TextDelta { output_index })
        }
        ResponsesTextMessageEventView::Completed => Ok(ResponsesTextMessageEvent::Completed),
        ResponsesTextMessageEventView::Other => Ok(ResponsesTextMessageEvent::Other),
    }
}

/// An open tool-call output item awaiting its terminal `output_item.done`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ResponsesToolItem {
    pub id: String,
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    pub custom: bool,
}

/// Typed view of a synthesized reasoning summary delta.
#[derive(Debug, Deserialize)]
pub(crate) struct ResponsesReasoningSummaryTextDeltaEvent {
    output_index: u32,
    delta: String,
}

/// Typed dispatch over the synthesized events that open or extend a tool call.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum ResponsesToolStreamEvent {
    #[serde(rename = "response.output_item.added")]
    OutputItemAdded(ResponsesOutputItemAddedEvent),
    #[serde(rename = "response.reasoning_summary_text.delta")]
    ReasoningSummaryTextDelta(ResponsesReasoningSummaryTextDeltaEvent),
    #[serde(rename = "response.function_call_arguments.delta")]
    FunctionCallArgumentsDelta(ResponsesFunctionCallArgumentsDeltaEvent),
    #[serde(rename = "response.custom_tool_call_input.delta")]
    CustomToolCallInputDelta(ResponsesCustomToolCallInputDeltaEvent),
    #[serde(other)]
    Other,
}

/// Record tool-call output items emitted for this chunk so they can be closed at finish.
pub(crate) fn record_responses_output_items(
    events: &[Value],
    tool_items: &mut BTreeMap<u32, ResponsesToolItem>,
    reasoning_items: &mut BTreeMap<u32, String>,
) -> Result<(), TransformError> {
    for event in events {
        let parsed =
            serde_json::from_value::<ResponsesToolStreamEvent>(event.clone()).map_err(|e| {
                TransformError::SerializationFailed(format!(
                    "synthesized Responses tool event did not match its typed view: {e}"
                ))
            })?;
        match parsed {
            ResponsesToolStreamEvent::OutputItemAdded(added) => {
                let (Some(item), Some(output_index)) = (added.item, added.output_index) else {
                    continue;
                };
                let Some((id, call_id, name, custom)) = item.tool_call_identity()? else {
                    continue;
                };
                tool_items.insert(
                    output_index,
                    ResponsesToolItem {
                        id,
                        call_id,
                        name,
                        arguments: String::new(),
                        custom,
                    },
                );
            }
            ResponsesToolStreamEvent::FunctionCallArgumentsDelta(delta) => {
                if let (Some(output_index), Some(text)) = (delta.output_index, delta.delta)
                    && let Some(entry) = tool_items.get_mut(&output_index)
                {
                    entry.arguments.push_str(&text);
                }
            }
            ResponsesToolStreamEvent::CustomToolCallInputDelta(delta) => {
                if let Some(entry) = tool_items.get_mut(&delta.output_index) {
                    entry.arguments.push_str(&delta.delta);
                }
            }
            ResponsesToolStreamEvent::ReasoningSummaryTextDelta(delta) => {
                reasoning_items
                    .entry(delta.output_index)
                    .or_default()
                    .push_str(&delta.delta);
            }
            ResponsesToolStreamEvent::Other => {}
        }
    }
    Ok(())
}

/// Build a reasoning output item; `summary` is empty until the turn finishes.
pub(crate) fn responses_reasoning_item(item_id: &str, summary: Option<&str>) -> Value {
    let summary = match summary.filter(|text| !text.is_empty()) {
        Some(text) => serde_json::json!([{ "type": "summary_text", "text": text }]),
        None => serde_json::json!([]),
    };
    serde_json::json!({
        "id": item_id,
        "type": "reasoning",
        "summary": summary
    })
}

/// Build the terminal `output_item.done` item for a tool call.
pub(crate) fn responses_tool_call_item(tool: &ResponsesToolItem, status: &str) -> Value {
    if tool.custom {
        return serde_json::json!({
            "id": tool.id,
            "type": "custom_tool_call",
            "status": status,
            "call_id": tool.call_id,
            "name": tool.name,
            "input": tool.arguments
        });
    }
    serde_json::json!({
        "id": tool.id,
        "type": "function_call",
        "status": status,
        "call_id": tool.call_id,
        "name": tool.name,
        "arguments": tool.arguments
    })
}

#[derive(Debug, Deserialize, Default)]
struct ResponsesFunctionCallArgumentsDeltaEvent {
    delta: Option<String>,
    output_index: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ResponsesCustomToolCallInputDeltaEvent {
    delta: String,
    output_index: u32,
    #[serde(rename = "item_id")]
    _item_id: String,
    #[serde(rename = "sequence_number")]
    _sequence_number: u32,
}

fn responses_tool_call_start_chunk(
    call_id: &str,
    name: &str,
    output_index: u32,
    custom_tool_call: bool,
) -> UniversalStreamChunk {
    UniversalStreamChunk::new(
        None,
        None,
        vec![UniversalStreamChoice {
            index: 0,
            delta: Some(serde_json::json!({
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": [UniversalToolCallDelta {
                    index: Some(output_index),
                    id: Some(call_id.to_string()),
                    call_type: Some("function".to_string()),
                    custom_tool_call: custom_tool_call.then_some(true),
                    function: Some(UniversalToolFunctionDelta {
                        name: Some(name.to_string()),
                        arguments: Some(String::new()),
                    }),
                }]
            })),
            finish_reason: None,
        }],
        None,
        None,
    )
}

fn responses_tool_call_arguments_delta_chunk(
    arguments: String,
    output_index: u32,
    custom_tool_call: bool,
) -> UniversalStreamChunk {
    UniversalStreamChunk::new(
        None,
        None,
        vec![UniversalStreamChoice {
            index: 0,
            delta: Some(serde_json::json!({
                "tool_calls": [UniversalToolCallDelta {
                    index: Some(output_index),
                    id: None,
                    call_type: None,
                    custom_tool_call: custom_tool_call.then_some(true),
                    function: Some(UniversalToolFunctionDelta {
                        name: None,
                        arguments: Some(arguments),
                    }),
                }]
            })),
            finish_reason: None,
        }],
        None,
        None,
    )
}

#[derive(Debug, Deserialize, Default)]
struct ResponsesReasoningTextDeltaEvent {
    delta: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct ResponsesAlternateReasoningDeltaEvent {
    delta: Option<ResponsesAlternateReasoningDelta>,
}

#[derive(Debug, Deserialize, Default)]
struct ResponsesAlternateReasoningDelta {
    text: Option<String>,
}

fn stream_served_service_tier(
    payload: &Value,
) -> Result<Option<ServedServiceTier>, TransformError> {
    #[derive(Deserialize)]
    struct ResponseView {
        service_tier: Option<ServiceTier>,
    }
    #[derive(Deserialize)]
    struct StreamView {
        response: Option<ResponseView>,
        delta: Option<StreamDeltaView>,
    }
    #[derive(Deserialize)]
    struct StreamDeltaView {
        response: Option<ResponseView>,
    }

    serde_json::from_value::<StreamView>(payload.clone())
        .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))
        .map(|view| {
            view.response
                .or_else(|| view.delta.and_then(|delta| delta.response))
                .and_then(|response| response.service_tier)
                .map(served_service_tier_from_openai)
        })
}

pub(crate) fn parse_responses_extras(
    extras: Option<&Map<String, Value>>,
) -> Result<OpenAIResponsesExtrasView, TransformError> {
    extras
        .map(|m| serde_json::from_value(Value::Object(m.clone())))
        .transpose()
        .map_err(|e| {
            TransformError::FromUniversalFailed(format!(
                "invalid OpenAI responses extras shape: {}",
                e
            ))
        })
        .map(|v: Option<OpenAIResponsesExtrasView>| v.unwrap_or_default())
}

impl ProviderAdapter for ResponsesAdapter {
    fn format(&self) -> ProviderFormat {
        ProviderFormat::Responses
    }

    fn directory_name(&self) -> &'static str {
        "responses"
    }

    fn display_name(&self) -> &'static str {
        "Responses"
    }

    fn detect_request(&self, payload: &Value) -> bool {
        try_parse_responses(payload).is_ok()
    }

    fn request_requires_json_response(&self, payload: &Value) -> Result<bool, TransformError> {
        #[derive(serde::Deserialize)]
        struct TextView {
            format: Option<Value>,
        }
        #[derive(serde::Deserialize)]
        struct ResponseFormatView {
            text: Option<TextView>,
        }

        let view: ResponseFormatView = serde_json::from_value(payload.clone())
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;
        let Some(format) = view.text.as_ref().and_then(|text| text.format.as_ref()) else {
            return Ok(false);
        };
        let config: crate::universal::request::ResponseFormatConfig =
            (ProviderFormat::Responses, format).try_into()?;
        Ok(config.requires_json_response())
    }

    fn request_to_universal(&self, payload: Value) -> Result<UniversalRequest, TransformError> {
        // Single parse: typed params now includes typed input via #[serde(flatten)]
        let typed_params: OpenAIResponsesParams = serde_json::from_value(payload)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        // Extract input items from typed_params.input (partial move - other fields remain accessible)
        let input_items: Vec<InputItem> = match typed_params.input {
            Some(Instructions::InputItemArray(items)) => items,
            Some(Instructions::String(s)) => {
                // Single string input - create a user message InputItem
                vec![InputItem {
                    input_item_type: Some(InputItemType::Message),
                    role: Some(InputItemRole::User),
                    content: Some(InputItemContent::String(s)),
                    ..Default::default()
                }]
            }
            None => {
                return Err(TransformError::ToUniversalFailed(
                    "OpenAI Responses: missing 'input' field".to_string(),
                ));
            }
        };

        let mut message_items = Vec::new();
        let mut conversation_reference = Vec::new();
        for input_item in input_items {
            if input_item.input_item_type == Some(InputItemType::ItemReference) {
                let id = input_item.id.ok_or_else(|| {
                    TransformError::ToUniversalFailed(
                        "OpenAI Responses item_reference missing id".to_string(),
                    )
                })?;
                conversation_reference.push(ConversationReference {
                    reference_type: ConversationReferenceType::ItemReference,
                    id,
                });
            } else {
                message_items.push(input_item);
            }
        }

        let mut messages = <Vec<Message> as TryFromLLM<Vec<InputItem>>>::try_from(message_items)
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?;

        if let Some(instructions) = typed_params.instructions.as_ref().filter(|s| !s.is_empty()) {
            messages.insert(
                0,
                Message::System {
                    content: UserContent::String(instructions.clone()),
                },
            );
        }

        // Extract response_format from nested text.format structure and convert to typed config
        let response_format = typed_params
            .text
            .as_ref()
            .and_then(|t| t.get("format"))
            .and_then(|v| (ProviderFormat::Responses, v).try_into().ok());

        // Extract max_tokens first - needed for reasoning budget computation
        let max_tokens = typed_params.max_output_tokens;

        // Convert reasoning to ReasoningConfig, computing budget_tokens with max_tokens context
        let reasoning = typed_params
            .reasoning
            .as_ref()
            .filter(|reasoning| {
                reasoning.effort.is_some()
                    || reasoning.summary.is_some()
                    || reasoning.generate_summary.is_some()
            })
            .map(|r| (r, max_tokens).into());

        let canonical_metadata = typed_params.metadata.clone().or_else(|| {
            typed_params
                .safety_identifier
                .as_ref()
                .map(|s| serde_json::json!({ "user_id": s }))
        });

        let mut params = UniversalParams {
            temperature: typed_params.temperature,
            top_p: typed_params.top_p,
            top_k: None,
            token_budget: max_tokens.map(TokenBudget::OutputTokens),
            stop: None, // Responses API doesn't use stop
            tools: typed_params
                .tools
                .as_ref()
                .map(parse_openai_responses_tools_array),
            tool_choice: typed_params
                .tool_choice
                .as_ref()
                .and_then(|v| (ProviderFormat::Responses, v).try_into().ok()),
            response_format,
            seed: None,             // Responses API uses different randomness control
            presence_penalty: None, // Responses API doesn't support penalties
            frequency_penalty: None,
            stream: typed_params.stream,
            // New canonical fields
            parallel_tool_calls: typed_params.parallel_tool_calls,
            reasoning,
            metadata: canonical_metadata,
            store: typed_params.store,
            conversation_reference: if conversation_reference.is_empty() {
                None
            } else {
                Some(conversation_reference)
            },
            service_tier: typed_params.service_tier,
            prompt_cache_key: typed_params.prompt_cache_key.clone(),
            logprobs: None, // Responses API doesn't support logprobs boolean
            top_logprobs: typed_params.top_logprobs,
            extras: Default::default(),
        };

        // Collect provider-specific extras for round-trip preservation
        // This includes both unknown fields (from serde flatten) and known Responses API fields
        // that aren't part of UniversalParams
        let mut extras_map: Map<String, Value> = typed_params.extras.into_iter().collect();

        // Add Responses API specific known fields that aren't in UniversalParams
        if let Some(instructions) = typed_params.instructions {
            extras_map.insert("instructions".into(), Value::String(instructions));
        }
        if let Some(text) = typed_params.text {
            extras_map.insert("text".into(), text);
        }
        if let Some(include) = typed_params.include {
            extras_map.insert("include".into(), include);
        }
        if let Some(previous_response_id) = typed_params.previous_response_id {
            extras_map.insert(
                "previous_response_id".into(),
                Value::String(previous_response_id),
            );
        }
        if let Some(prompt_cache_options) = typed_params.prompt_cache_options {
            extras_map.insert("prompt_cache_options".into(), prompt_cache_options);
        }
        if let Some(prompt_cache_retention) = typed_params.prompt_cache_retention {
            extras_map.insert("prompt_cache_retention".into(), prompt_cache_retention);
        }
        if let Some(truncation) = typed_params.truncation {
            extras_map.insert("truncation".into(), truncation);
        }
        if let Some(user) = typed_params.user {
            extras_map.insert("user".into(), Value::String(user));
        }
        if let Some(safety_identifier) = typed_params.safety_identifier {
            extras_map.insert("safety_identifier".into(), Value::String(safety_identifier));
        }
        if let Some(v) = typed_params.max_output_tokens {
            extras_map.insert("max_output_tokens".into(), Value::Number(v.into()));
        }
        if let Some(moderation) = typed_params.moderation {
            extras_map.insert("moderation".into(), moderation);
        }
        if let Some(reasoning) = typed_params.reasoning.as_ref() {
            extras_map.insert(
                "reasoning".into(),
                serde_json::to_value(reasoning).map_err(|error| {
                    TransformError::ToUniversalFailed(format!(
                        "failed to preserve OpenAI Responses reasoning fields: {error}"
                    ))
                })?,
            );
        }

        if !extras_map.is_empty() {
            params.extras.insert(ProviderFormat::Responses, extras_map);
        }

        Ok(UniversalRequest {
            model: typed_params.model,
            messages,
            params,
        })
    }

    fn request_from_universal(&self, req: &UniversalRequest) -> Result<Value, TransformError> {
        req.params.validate_reasoning_target(self.format())?;
        let model = req.model.as_ref().ok_or(TransformError::ValidationFailed {
            target: ProviderFormat::Responses,
            reason: "missing model".to_string(),
        })?;

        let responses_extras = req.params.extras.get(&ProviderFormat::Responses);
        let responses_extras_view = parse_responses_extras(responses_extras)?;
        let chat_extras_view =
            parse_openai_chat_extras(req.params.extras.get(&ProviderFormat::ChatCompletions))?;
        let mut messages_for_input = req.messages.clone();
        if let Some(instructions) = responses_extras_view.instructions.as_deref()
            && let Some(first_text) = messages_for_input.first().and_then(system_text)
            && first_text == instructions
        {
            messages_for_input.remove(0);
        }

        let mut input_items = req
            .params
            .conversation_reference
            .as_ref()
            .map(|references| {
                references
                    .iter()
                    .map(|reference| InputItem {
                        input_item_type: Some(match reference.reference_type {
                            ConversationReferenceType::ItemReference => {
                                InputItemType::ItemReference
                            }
                        }),
                        id: Some(reference.id.clone()),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        // Use existing conversion with 1:N Tool message expansion
        input_items.extend(
            universal_to_responses_input(&messages_for_input)
                .map_err(|e| TransformError::FromUniversalFailed(e.to_string()))?,
        );

        let mut obj = Map::new();
        obj.insert("model".into(), Value::String(model.clone()));
        if let Some(raw_input) = responses_extras_view.input.as_ref() {
            obj.insert("input".into(), raw_input.clone());
        } else {
            obj.insert(
                "input".into(),
                Value::Array(
                    responses_input_values_from_universal_context(
                        &input_items,
                        &messages_for_input,
                    )
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?,
                ),
            );
        }
        if let Some(raw_include) = responses_extras_view.include.as_ref() {
            obj.insert("include".into(), raw_include.clone());
        }
        if let Some(raw_previous_response_id) = responses_extras_view.previous_response_id.as_ref()
        {
            obj.insert(
                "previous_response_id".into(),
                raw_previous_response_id.clone(),
            );
        }
        if let Some(raw_prompt_cache_options) = responses_extras_view.prompt_cache_options.as_ref()
        {
            obj.insert(
                "prompt_cache_options".into(),
                raw_prompt_cache_options.clone(),
            );
        }
        if let Some(raw_prompt_cache_retention) =
            responses_extras_view.prompt_cache_retention.as_ref()
        {
            obj.insert(
                "prompt_cache_retention".into(),
                raw_prompt_cache_retention.clone(),
            );
        }

        if let Some(raw) = responses_extras_view.temperature.as_ref() {
            obj.insert("temperature".into(), raw.clone());
        } else {
            insert_opt_f64(&mut obj, "temperature", req.params.temperature);
        }
        if let Some(raw) = responses_extras_view.top_p.as_ref() {
            obj.insert("top_p".into(), raw.clone());
        } else {
            insert_opt_f64(&mut obj, "top_p", req.params.top_p);
        }
        if let Some(raw) = responses_extras_view.max_output_tokens.as_ref() {
            obj.insert("max_output_tokens".into(), raw.clone());
        } else {
            insert_opt_i64(
                &mut obj,
                "max_output_tokens",
                req.params
                    .output_token_budget()
                    .map(|tokens| tokens.max(OPENAI_RESPONSES_MIN_MAX_OUTPUT_TOKENS)),
            );
        }
        if let Some(raw) = responses_extras_view.top_logprobs.as_ref() {
            obj.insert("top_logprobs".into(), raw.clone());
        } else {
            insert_opt_i64(&mut obj, "top_logprobs", req.params.top_logprobs);
        }
        // Note: presence_penalty, frequency_penalty, seed, logprobs (bool) are NOT supported by Responses API
        if let Some(raw) = responses_extras_view.stream.as_ref() {
            obj.insert("stream".into(), raw.clone());
        } else {
            insert_opt_bool(&mut obj, "stream", req.params.stream);
        }

        // Convert tools to Responses API format
        if let Some(raw_tools) = responses_extras_view.tools.as_ref() {
            obj.insert("tools".into(), raw_tools.clone());
        } else if let Some(tools) = req.params.tools.as_ref()
            && let Some(tools_value) = tools_to_responses_value(tools)?
        {
            obj.insert("tools".into(), tools_value);
        }

        // Convert tool_choice using helper method
        if let Some(raw_tool_choice) = responses_extras_view.tool_choice.as_ref() {
            obj.insert("tool_choice".into(), raw_tool_choice.clone());
        } else if let Some(tool_choice_val) = req.params.tool_choice_for(ProviderFormat::Responses)
        {
            obj.insert("tool_choice".into(), tool_choice_val);
        }

        // Convert response_format to Responses API text format using helper method
        if let Some(raw_text) = responses_extras_view.text.as_ref() {
            obj.insert("text".into(), raw_text.clone());
        } else if let Some(text_val) = req
            .params
            .try_response_format_for(ProviderFormat::Responses)?
        {
            obj.insert("text".into(), text_val);
        }

        // Add reasoning from canonical params and merge provider-only fields preserved in extras.
        let canonical_reasoning_has_effort = req
            .params
            .reasoning
            .as_ref()
            .and_then(|reasoning| reasoning.effort)
            .is_some();
        let canonical_reasoning: Option<OpenAIReasoning> =
            if let Some(reasoning) = req.params.reasoning.as_ref() {
                let mut reasoning = reasoning.clone();
                if let Some(effort) = reasoning.effort {
                    let has_raw_responses_effort = responses_extras_view
                        .reasoning
                        .as_ref()
                        .and_then(|reasoning| reasoning.effort)
                        .is_some();
                    reasoning.effort = Some(if has_raw_responses_effort {
                        effort
                    } else {
                        clamp_reasoning_effort_for_model(model, effort)
                    });
                }
                let value = reasoning
                    .to_provider(ProviderFormat::Responses, req.params.output_token_budget())
                    .map_err(|error| {
                        TransformError::FromUniversalFailed(format!(
                            "failed to convert canonical OpenAI Responses reasoning: {error}"
                        ))
                    })?;
                value
                    .map(|value| {
                        serde_json::from_value(value).map_err(|error| {
                            TransformError::FromUniversalFailed(format!(
                                "failed to parse canonical OpenAI Responses reasoning: {error}"
                            ))
                        })
                    })
                    .transpose()?
            } else {
                None
            };
        let merged_reasoning = match (
            responses_extras_view.reasoning.as_ref(),
            canonical_reasoning,
        ) {
            (Some(provider_reasoning), Some(canonical_reasoning)) => {
                let mut merged = provider_reasoning.clone();
                if canonical_reasoning_has_effort {
                    merged.effort = canonical_reasoning.effort;
                }
                merged.summary = canonical_reasoning.summary;
                merged.generate_summary = canonical_reasoning.generate_summary;
                Some(merged)
            }
            (Some(provider_reasoning), None) => Some(provider_reasoning.clone()),
            (None, canonical_reasoning) => canonical_reasoning,
        };
        if let Some(reasoning) = merged_reasoning {
            obj.insert(
                "reasoning".into(),
                serde_json::to_value(reasoning).map_err(|error| {
                    TransformError::FromUniversalFailed(format!(
                        "failed to serialize OpenAI Responses reasoning: {error}"
                    ))
                })?,
            );
        }
        if let Some(raw_moderation) = responses_extras_view
            .moderation
            .as_ref()
            .or(chat_extras_view.moderation.as_ref())
        {
            obj.insert("moderation".into(), raw_moderation.clone());
        }

        // Add parallel_tool_calls from canonical params
        if let Some(raw_parallel) = responses_extras_view.parallel_tool_calls.as_ref() {
            obj.insert("parallel_tool_calls".into(), raw_parallel.clone());
        } else if let Some(parallel) = req.params.parallel_tool_calls {
            obj.insert("parallel_tool_calls".into(), Value::Bool(parallel));
        }

        // Add metadata from canonical params
        if let Some(raw_metadata) = responses_extras_view.metadata.as_ref() {
            obj.insert("metadata".into(), raw_metadata.clone());
        } else if let Some(metadata) = req.params.metadata.as_ref() {
            obj.insert("metadata".into(), metadata.clone());
        }

        // Add store from canonical params
        if let Some(raw_store) = responses_extras_view.store.as_ref() {
            obj.insert("store".into(), raw_store.clone());
        } else if let Some(store) = req.params.store {
            obj.insert("store".into(), Value::Bool(store));
        }

        // Add service_tier from canonical params
        if let Some(raw_service_tier) = responses_extras_view.service_tier.as_ref() {
            obj.insert("service_tier".into(), raw_service_tier.clone());
        } else if let Some(ref service_tier) = req.params.service_tier {
            obj.insert("service_tier".into(), Value::String(service_tier.clone()));
        }

        // Add prompt_cache_key from canonical params
        if let Some(ref prompt_cache_key) = req.params.prompt_cache_key {
            obj.insert(
                "prompt_cache_key".into(),
                Value::String(prompt_cache_key.clone()),
            );
        }

        // Merge back provider-specific extras (only for Responses API)
        if let Some(extras) = responses_extras {
            for (k, v) in extras {
                // Don't overwrite canonical fields we already handled
                if !obj.contains_key(k) {
                    obj.insert(k.clone(), v.clone());
                }
            }
        }

        if !supports_prompt_cache_breakpoint(model) {
            obj.remove("prompt_cache_options");
        }

        let input = obj.remove("input").ok_or_else(|| {
            TransformError::FromUniversalFailed("missing OpenAI Responses input".into())
        })?;
        let mut typed_input: InputParam = serde_json::from_value(input).map_err(|error| {
            TransformError::FromUniversalFailed(format!(
                "failed to parse OpenAI Responses input: {error}"
            ))
        })?;
        strip_unsupported_responses_prompt_cache_breakpoints(model, &mut typed_input);
        obj.insert(
            "input".into(),
            serde_json::to_value(typed_input).map_err(|error| {
                TransformError::SerializationFailed(format!(
                    "failed to serialize OpenAI Responses input: {error}"
                ))
            })?,
        );

        if let Some(prompt) = obj.remove("prompt") {
            let mut typed_prompt: Prompt = serde_json::from_value(prompt).map_err(|error| {
                TransformError::FromUniversalFailed(format!(
                    "failed to parse OpenAI Responses prompt: {error}"
                ))
            })?;
            strip_unsupported_responses_prompt_variable_cache_breakpoints(model, &mut typed_prompt);
            obj.insert(
                "prompt".into(),
                serde_json::to_value(typed_prompt).map_err(|error| {
                    TransformError::SerializationFailed(format!(
                        "failed to serialize OpenAI Responses prompt: {error}"
                    ))
                })?,
            );
        }

        // Apply capability-based transforms (e.g., strip temperature for reasoning models)
        apply_model_transforms(model, &mut obj);

        Ok(Value::Object(obj))
    }

    fn detect_response(&self, payload: &Value) -> bool {
        // Responses API response has output[] array and object="response"
        payload.get("output").and_then(Value::as_array).is_some()
            && payload
                .get("object")
                .and_then(Value::as_str)
                .is_some_and(|o| o == "response")
    }

    fn response_to_universal(&self, payload: Value) -> Result<UniversalResponse, TransformError> {
        use crate::providers::openai::generated::OutputItem;

        let output_items: Vec<OutputItem> = payload
            .get("output")
            .and_then(Value::as_array)
            .map(|arr| serde_json::from_value(Value::Array(arr.clone())))
            .transpose()
            .map_err(|e| {
                TransformError::ToUniversalFailed(format!("Failed to parse output items: {}", e))
            })?
            .ok_or_else(|| TransformError::ToUniversalFailed("missing output".to_string()))?;

        let messages: Vec<Message> = TryFromLLM::try_from(output_items)
            .map_err(|e: ConvertError| TransformError::ToUniversalFailed(e.to_string()))?;

        let has_actionable_tool_calls = messages.iter().any(|m| {
            if let Message::Assistant {
                content: AssistantContent::Array(parts),
                ..
            } = m
            {
                parts.iter().any(|p| {
                    matches!(
                        p,
                        crate::universal::message::AssistantContentPart::ToolCall {
                            provider_executed,
                            ..
                        } if *provider_executed != Some(true)
                    )
                })
            } else {
                false
            }
        });

        let response_status = serde_json::from_value::<ResponsesStatusView>(payload.clone())
            .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?
            .status;

        let finish_reason = if has_actionable_tool_calls {
            Some(FinishReason::ToolCalls)
        } else {
            response_status
                .as_deref()
                .map(|s| FinishReason::from_provider_string(s, ProviderFormat::Responses))
        };

        #[derive(Deserialize)]
        struct OpenAIResponsesServiceTierView {
            service_tier: Option<ServiceTier>,
        }

        let served_service_tier =
            serde_json::from_value::<OpenAIResponsesServiceTierView>(payload.clone())
                .map_err(|e| TransformError::ToUniversalFailed(e.to_string()))?
                .service_tier
                .map(served_service_tier_from_openai);

        let usage = UniversalUsage::extract_from_response(&payload, self.format());

        Ok(UniversalResponse {
            id: UniversalResponse::extract_id_from_payload(&payload),
            id_format: Some(self.format()),
            model: payload
                .get("model")
                .and_then(Value::as_str)
                .map(String::from),
            messages,
            usage,
            served_service_tier,
            served_speed: None,
            inference_geo: None,
            finish_reason: finish_reason.clone(),
            finish_reasons: finish_reason.into_iter().collect(),
        })
    }

    fn response_from_universal(&self, resp: &UniversalResponse) -> Result<Value, TransformError> {
        use crate::providers::openai::generated::OutputItem;

        let output_items: Vec<OutputItem> = TryFromLLM::try_from(resp.messages.clone())
            .map_err(|e: ConvertError| TransformError::FromUniversalFailed(e.to_string()))?;

        // Serialize OutputItems to JSON values
        let output: Vec<Value> = responses_output_values_from_universal_context(
            &output_items,
            &resp.messages,
        )
        .map_err(|e| {
            TransformError::SerializationFailed(format!("Failed to serialize output item: {}", e))
        })?;

        // Calculate output_text (concatenate text from all message-type items)
        let output_text = output_items
            .iter()
            .filter(|item| item.output_item_type == Some(OutputItemType::Message))
            .filter_map(|item| item.content.as_ref())
            .flat_map(|content| content.iter())
            .filter_map(|c| c.text.as_ref())
            .cloned()
            .collect::<Vec<_>>()
            .join("");

        let status = resp
            .finish_reason
            .as_ref()
            .map(|r| r.to_provider_string(self.format()).to_string())
            .unwrap_or_else(|| "completed".to_string());

        // Build response with all required fields for TheResponseObject
        let mut map = serde_json::Map::new();
        map.insert("id".into(), Value::String(resp.id_for(self.format())));
        map.insert("object".into(), Value::String("response".into()));
        map.insert(
            "model".into(),
            Value::String(resp.model.as_deref().unwrap_or(PLACEHOLDER_MODEL).into()),
        );
        map.insert("output".into(), Value::Array(output));
        map.insert("output_text".into(), Value::String(output_text));
        map.insert("status".into(), Value::String(status));
        map.insert("created_at".into(), serde_json::json!(0.0));
        map.insert("tool_choice".into(), Value::String("none".into()));
        map.insert("tools".into(), Value::Array(vec![]));
        map.insert("parallel_tool_calls".into(), Value::Bool(false));
        map.insert("incomplete_details".into(), Value::Null);

        if let Some(usage) = &resp.usage {
            map.insert("usage".into(), usage.to_provider_value(self.format()));
        }
        if let Some(service_tier) =
            resp.served_service_tier
                .and_then(|service_tier| match service_tier {
                    ServedServiceTier::Auto
                    | ServedServiceTier::Default
                    | ServedServiceTier::Fast
                    | ServedServiceTier::Flex
                    | ServedServiceTier::Priority
                    | ServedServiceTier::Scale => Some(service_tier),
                    _ => None,
                })
        {
            let value = serde_json::to_value(service_tier)
                .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
            map.insert("service_tier".into(), value);
        }

        Ok(Value::Object(map))
    }

    // =========================================================================
    // Streaming response handling
    // =========================================================================

    fn detect_stream_response(&self, payload: &Value) -> bool {
        // Responses API streaming has two formats:
        // 1. type field starting with "response." at top level
        // 2. object="response.delta" at top level with delta.type nested
        // 3. explicit keepalive events
        payload
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.starts_with("response.") || t == "keepalive")
            || payload
                .get("object")
                .and_then(Value::as_str)
                .is_some_and(|o| o == "response.delta")
    }

    fn stream_to_universal(
        &self,
        payload: Value,
    ) -> Result<Option<UniversalStreamChunk>, TransformError> {
        // Handle two streaming formats:
        // 1. Standard: type field at top level (e.g., "response.created")
        // 2. Alternate: object="response.delta" with delta.type nested (e.g., delta.type="response.start")
        let event_type = if let Some(t) = payload.get("type").and_then(Value::as_str) {
            t.to_string()
        } else if payload.get("object").and_then(Value::as_str) == Some("response.delta") {
            // Alternate format - get type from delta
            let delta_type = payload
                .get("delta")
                .and_then(|d| d.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            // Map alternate type names to standard ones
            match delta_type {
                "response.start" => "response.created".to_string(),
                "response.done" => "response.completed".to_string(),
                "content_part.delta" => "response.output_text.delta".to_string(),
                "content_part.start" | "content_part.done" | "output_item.start"
                | "output_item.done" => {
                    return Ok(Some(UniversalStreamChunk::keep_alive()));
                }
                other => format!("response.{}", other),
            }
        } else {
            return Err(TransformError::ToUniversalFailed(
                "missing type field".to_string(),
            ));
        };

        // For alternate format, extract data from delta instead of top level
        let is_alternate_format =
            payload.get("object").and_then(Value::as_str) == Some("response.delta");
        let delta_obj = payload.get("delta");

        match event_type.as_str() {
            "keepalive" => Ok(Some(UniversalStreamChunk::keep_alive())),

            "response.output_text.delta" => {
                // Text delta - extract from delta field
                // Standard format: payload.delta is the text string
                // Alternate format: payload.delta.text is the text string
                let text = if is_alternate_format {
                    delta_obj
                        .and_then(|d| d.get("text"))
                        .and_then(Value::as_str)
                } else {
                    payload.get("delta").and_then(Value::as_str)
                };

                // Use null for empty/missing text, preserving semantic equivalence with source
                let content_value = match text {
                    Some(t) if !t.is_empty() => Value::String(t.to_string()),
                    _ => Value::Null, // Empty or missing text becomes null
                };

                Ok(Some(UniversalStreamChunk::new(
                    None,
                    None,
                    vec![UniversalStreamChoice {
                        index: 0,
                        delta: Some(serde_json::json!({
                            "role": "assistant",
                            "content": content_value
                        })),
                        finish_reason: None,
                    }],
                    None,
                    None,
                )))
            }

            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning.delta" => {
                let text = if is_alternate_format {
                    let parsed: ResponsesAlternateReasoningDeltaEvent =
                        serde_json::from_value(payload.clone()).map_err(|e| {
                            TransformError::DeserializationFailed(format!(
                                "Responses alternate reasoning delta event: {}",
                                e
                            ))
                        })?;
                    let delta = parsed.delta.unwrap_or_default();
                    delta.text
                } else {
                    let parsed: ResponsesReasoningTextDeltaEvent =
                        serde_json::from_value(payload.clone()).map_err(|e| {
                            TransformError::DeserializationFailed(format!(
                                "Responses reasoning delta event: {}",
                                e
                            ))
                        })?;
                    parsed.delta
                };

                Ok(Some(UniversalStreamChunk::new(
                    None,
                    None,
                    vec![UniversalStreamChoice {
                        index: 0,
                        delta: Some(serde_json::json!({
                            "role": "assistant",
                            "reasoning": [{
                                "content": text.unwrap_or_default()
                            }]
                        })),
                        finish_reason: None,
                    }],
                    None,
                    None,
                )))
            }

            "response.completed" => {
                // Final event with usage
                let completed =
                    ResponsesCompletedEventView::deserialize(&payload).map_err(|e| {
                        TransformError::DeserializationFailed(format!("Responses completion: {e}"))
                    })?;
                let finish_reason = if completed.response.is_some_and(|response| {
                    response
                        .output
                        .iter()
                        .any(|item| item.tool_call_start().is_some())
                }) {
                    "tool_calls"
                } else {
                    "stop"
                };
                let response = payload.get("response");
                let usage = response
                    .and_then(|r| r.get("usage"))
                    .filter(|u| !u.is_null())
                    .map(|u| UniversalUsage::from_provider_value(u, self.format()));

                let model = response
                    .and_then(|r| r.get("model"))
                    .and_then(Value::as_str)
                    .map(String::from);

                let id = response
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from);
                let served_service_tier = stream_served_service_tier(&payload)?;

                Ok(Some(
                    UniversalStreamChunk::new(
                        id,
                        model,
                        vec![UniversalStreamChoice {
                            index: 0,
                            delta: Some(serde_json::json!({})),
                            finish_reason: Some(finish_reason.to_string()),
                        }],
                        None,
                        usage,
                    )
                    .with_served_service_tier(served_service_tier),
                ))
            }

            "response.incomplete" => {
                // Incomplete response - typically due to length
                let response = payload.get("response");
                let usage = response
                    .and_then(|r| r.get("usage"))
                    .filter(|u| !u.is_null())
                    .map(|u| UniversalUsage::from_provider_value(u, self.format()));
                let served_service_tier = stream_served_service_tier(&payload)?;

                Ok(Some(
                    UniversalStreamChunk::new(
                        None,
                        None,
                        vec![UniversalStreamChoice {
                            index: 0,
                            delta: Some(serde_json::json!({})),
                            finish_reason: Some("length".to_string()),
                        }],
                        None,
                        usage,
                    )
                    .with_served_service_tier(served_service_tier),
                ))
            }

            "response.created" | "response.in_progress" => {
                // Initial metadata events - extract model/id/usage
                // Standard format: payload.response contains the data
                // Alternate format: payload.delta.response contains the data
                let response = if is_alternate_format {
                    delta_obj.and_then(|d| d.get("response"))
                } else {
                    payload.get("response")
                };

                // If no response data, this is a keep-alive roundtrip
                if response.is_none() {
                    return Ok(Some(UniversalStreamChunk::keep_alive()));
                }

                let model = response
                    .and_then(|r| r.get("model"))
                    .and_then(Value::as_str)
                    .map(String::from);
                let id = response
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from);
                let usage = response
                    .and_then(|r| r.get("usage"))
                    .filter(|u| !u.is_null())
                    .map(|u| UniversalUsage::from_provider_value(u, self.format()));
                let served_service_tier = stream_served_service_tier(&payload)?;

                Ok(Some(
                    UniversalStreamChunk::new(
                        id,
                        model,
                        vec![UniversalStreamChoice {
                            index: 0,
                            delta: Some(serde_json::json!({"role": "assistant", "content": ""})),
                            finish_reason: None,
                        }],
                        None,
                        usage,
                    )
                    .with_served_service_tier(served_service_tier),
                ))
            }

            "response.output_item.added" => {
                // Tool call start - extract call_id, name, and output_index
                let parsed =
                    serde_json::from_value::<ResponsesOutputItemAddedEvent>(payload.clone())
                        .unwrap_or_default();
                if let Some((call_id, name, custom_tool_call)) = parsed
                    .item
                    .as_ref()
                    .and_then(ResponsesOutputItemAddedItem::tool_call_start)
                {
                    let output_index = parsed.output_index.unwrap_or(0);

                    // Preserve Responses output_index as a correlation key. Stateful
                    // stream transforms remap it to a tool-relative index before
                    // serializing to non-Responses targets.
                    return Ok(Some(responses_tool_call_start_chunk(
                        call_id,
                        name,
                        output_index,
                        custom_tool_call,
                    )));
                }

                Ok(Some(UniversalStreamChunk::keep_alive()))
            }

            "response.function_call_arguments.delta" => {
                let parsed = serde_json::from_value::<ResponsesFunctionCallArgumentsDeltaEvent>(
                    payload.clone(),
                )
                .unwrap_or_default();
                let arguments = parsed.delta.unwrap_or_default();
                let output_index = parsed.output_index.unwrap_or(0);

                // Preserve Responses output_index as a correlation key. Stateful
                // stream transforms remap it to the same tool-relative index as
                // the corresponding response.output_item.added event.
                Ok(Some(responses_tool_call_arguments_delta_chunk(
                    arguments,
                    output_index,
                    false,
                )))
            }

            "response.custom_tool_call_input.delta" => {
                let parsed = serde_json::from_value::<ResponsesCustomToolCallInputDeltaEvent>(
                    payload.clone(),
                )
                .map_err(|e| {
                    TransformError::DeserializationFailed(format!(
                        "Responses custom tool call input delta event: {}",
                        e
                    ))
                })?;

                Ok(Some(responses_tool_call_arguments_delta_chunk(
                    parsed.delta,
                    parsed.output_index,
                    true,
                )))
            }

            // All other events are metadata/keep-alive
            _ => Ok(Some(UniversalStreamChunk::keep_alive())),
        }
    }

    fn stream_from_universal(&self, chunk: &UniversalStreamChunk) -> Result<Value, TransformError> {
        if chunk.is_keep_alive() {
            // Return a generic in_progress event
            return Ok(serde_json::json!({
                "type": "response.in_progress",
                "sequence_number": 0
            }));
        }

        // Check for finish chunk
        let has_finish = chunk
            .choices
            .first()
            .and_then(|c| c.finish_reason.as_ref())
            .is_some();

        // Check if delta has tool_calls
        let has_tool_calls = chunk
            .choices
            .first()
            .and_then(|c| c.delta_view())
            .is_some_and(|d| !d.tool_calls.is_empty());
        let has_reasoning = chunk
            .choices
            .first()
            .and_then(|c| c.delta_view())
            .is_some_and(|d| !d.reasoning.is_empty());

        // Check if this is an initial metadata chunk (has model/id/usage but no content)
        // Exclude chunks with tool_calls - those must be handled by the tool call path
        let is_initial_metadata =
            (chunk.model.is_some() || chunk.id.is_some() || chunk.usage.is_some())
                && !has_finish
                && !has_tool_calls
                && !has_reasoning
                && chunk
                    .choices
                    .first()
                    .and_then(|c| c.delta_view())
                    .is_none_or(|d| d.content.as_deref().is_none_or(str::is_empty));

        if is_initial_metadata {
            // Return response.created with model/id/usage
            let id = chunk
                .id
                .clone()
                .unwrap_or_else(|| format!("resp_{}", PLACEHOLDER_ID));
            let mut response = serde_json::json!({
                "id": id,
                "object": "response",
                "model": chunk.model.as_deref().unwrap_or(PLACEHOLDER_MODEL),
                "status": "in_progress",
                "output": []
            });

            if let Some(usage) = &chunk.usage
                && let Some(obj) = response.as_object_mut()
            {
                obj.insert("usage".into(), usage.to_provider_value(self.format()));
            }
            if let Some(service_tier) =
                chunk
                    .served_service_tier
                    .and_then(|service_tier| match service_tier {
                        ServedServiceTier::Auto
                        | ServedServiceTier::Default
                        | ServedServiceTier::Fast
                        | ServedServiceTier::Flex
                        | ServedServiceTier::Priority
                        | ServedServiceTier::Scale => Some(service_tier),
                        _ => None,
                    })
                && let Some(obj) = response.as_object_mut()
            {
                let value = serde_json::to_value(service_tier)
                    .map_err(|e| TransformError::SerializationFailed(e.to_string()))?;
                obj.insert("service_tier".into(), value);
            }

            return Ok(serde_json::json!({
                "type": "response.created",
                "response": response
            }));
        }

        let stream_events = responses_stream_events_from_universal(chunk)?;
        if has_reasoning && let Some(event) = stream_events.first() {
            return Ok(event.clone());
        }
        if has_finish {
            return responses_terminal_stream_event(chunk, 0);
        }
        if let Some(event) = stream_events.into_iter().next() {
            return Ok(event);
        }

        // Check for content delta
        if let Some(choice) = chunk.choices.first()
            && let Some(delta) = choice.delta_view()
        {
            if let Some(tool_call) = delta.tool_calls.first() {
                let output_index = tool_call.index.unwrap_or(0);

                if let Some(call_id) = tool_call.id.as_deref() {
                    let name = tool_call
                        .function
                        .as_ref()
                        .and_then(|f| f.name.as_deref())
                        .unwrap_or("");

                    return Ok(serde_json::json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": {
                            "type": "function_call",
                            "status": "in_progress",
                            "call_id": call_id,
                            "name": name,
                            "arguments": ""
                        }
                    }));
                }

                if let Some(arguments) = tool_call
                    .function
                    .as_ref()
                    .and_then(|f| f.arguments.as_deref())
                {
                    return Ok(serde_json::json!({
                        "type": "response.function_call_arguments.delta",
                        "output_index": output_index,
                        "delta": arguments
                    }));
                }
            }

            if let Some(content) = delta.content.as_deref() {
                return Ok(serde_json::json!({
                    "type": "response.output_text.delta",
                    "output_index": choice.index,
                    "content_index": 0,
                    "delta": content
                }));
            }

            // If content is null or missing and no tool_calls, return empty text delta
            let content_is_missing_or_null = delta.content.is_none();

            if content_is_missing_or_null && !has_tool_calls {
                return Ok(serde_json::json!({
                    "type": "response.output_text.delta",
                    "output_index": choice.index,
                    "content_index": 0,
                    "delta": ""
                }));
            }
        }

        // Fallback - return output_text.delta with empty content
        Ok(serde_json::json!({
            "type": "response.output_text.delta",
            "output_index": 0,
            "content_index": 0,
            "delta": ""
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processing::adapters::ProviderAdapter;
    use crate::processing::transform::transform_response;
    use crate::providers::openai::generated::{Arguments, InputParam};
    use crate::providers::openai::params::OpenAIResponsesParams;
    use crate::serde_json::json;
    use crate::universal::{
        AssistantContentPart, ResponseRequirement, ToolCallArguments, ToolCaller, ToolCallerType,
        ToolContentPart, ToolResultContentPart,
    };
    use bytes::Bytes;

    #[test]
    fn test_responses_detect_request() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "o1",
            "input": [{"role": "user", "content": "Hello"}]
        });
        assert!(adapter.detect_request(&payload));
    }

    #[test]
    fn test_responses_alternate_stream_preserves_service_tier() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "object": "response.delta",
            "delta": {
                "type": "response.start",
                "response": {
                    "id": "resp_123",
                    "model": "gpt-5.6-sol",
                    "service_tier": "priority"
                }
            }
        });

        let universal = adapter.stream_to_universal(payload).unwrap().unwrap();
        assert_eq!(
            universal.served_service_tier,
            Some(ServedServiceTier::Priority)
        );
    }

    #[test]
    fn test_responses_prompt_cache_key_imports_to_canonical_param() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [{"role": "user", "content": "Hello"}],
            "prompt_cache_key": "cache-key-1"
        });

        let universal = adapter.request_to_universal(payload).unwrap();

        assert_eq!(
            universal.params.prompt_cache_key,
            Some("cache-key-1".to_string())
        );
        assert!(
            !universal
                .params
                .extras
                .get(&ProviderFormat::Responses)
                .is_some_and(|extras| extras.contains_key("prompt_cache_key"))
        );
    }

    #[test]
    fn test_responses_prompt_cache_key_exports_from_canonical_param() {
        let adapter = ResponsesAdapter;
        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                prompt_cache_key: Some("cache-key-1".to_string()),
                ..Default::default()
            },
        };

        let value = adapter.request_from_universal(&req).unwrap();

        assert_eq!(value["prompt_cache_key"], json!("cache-key-1"));
    }

    #[test]
    fn test_responses_prompt_cache_key_canonical_value_overrides_stale_extra() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [{"role": "user", "content": "Hello"}],
            "prompt_cache_key": "cache-key-original"
        });

        let mut universal = adapter.request_to_universal(payload).unwrap();
        universal.params.prompt_cache_key = Some("cache-key-updated".to_string());

        let value = adapter.request_from_universal(&universal).unwrap();

        assert_eq!(value["prompt_cache_key"], json!("cache-key-updated"));
    }

    #[test]
    fn test_responses_preserves_gpt56_request_controls_in_extras() {
        #[derive(Debug, Deserialize)]
        struct PreservedResponsesExtras {
            include: Value,
            reasoning: Value,
            previous_response_id: String,
            prompt_cache_options: Value,
            prompt_cache_retention: Value,
        }

        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5.6-terra",
            "input": [{"role": "user", "content": "Hello"}],
            "include": ["reasoning.encrypted_content"],
            "reasoning": {
                "effort": "max",
                "mode": "pro",
                "context": "all_turns"
            },
            "previous_response_id": "resp_123",
            "prompt_cache_options": {"mode": "explicit", "ttl": "30m"},
            "prompt_cache_retention": "24h"
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let responses_extras = universal
            .params
            .extras
            .clone()
            .into_iter()
            .find(|(format, _)| *format == ProviderFormat::Responses)
            .map(|(_, extras)| extras)
            .expect("Responses extras should be preserved");
        let extras: PreservedResponsesExtras =
            serde_json::from_value(serde_json::to_value(responses_extras).unwrap()).unwrap();

        assert_eq!(extras.include, json!(["reasoning.encrypted_content"]));
        assert_eq!(
            extras.reasoning,
            json!({"effort": "max", "mode": "pro", "context": "all_turns"})
        );
        assert_eq!(extras.previous_response_id, "resp_123");
        assert_eq!(
            extras.prompt_cache_options,
            json!({"mode": "explicit", "ttl": "30m"})
        );
        assert_eq!(extras.prompt_cache_retention, json!("24h"));

        let reconstructed = adapter.request_from_universal(&universal).unwrap();
        let reconstructed: PreservedResponsesExtras =
            serde_json::from_value(reconstructed).unwrap();
        assert_eq!(
            reconstructed.include,
            json!(["reasoning.encrypted_content"])
        );
        assert_eq!(
            reconstructed.reasoning,
            json!({"effort": "max", "mode": "pro", "context": "all_turns"})
        );
        assert_eq!(reconstructed.previous_response_id, "resp_123");
        assert_eq!(
            reconstructed.prompt_cache_options,
            json!({"mode": "explicit", "ttl": "30m"})
        );
        assert_eq!(reconstructed.prompt_cache_retention, json!("24h"));
    }

    #[test]
    fn responses_programmatic_items_and_callers_export_to_input_json() {
        let adapter = ResponsesAdapter;
        let caller = ToolCaller {
            caller_type: ToolCallerType::Program,
            caller_id: Some("call_prog_123".to_string()),
        };
        let req = UniversalRequest {
            model: Some("gpt-5.6-terra".to_string()),
            messages: vec![
                Message::User {
                    content: UserContent::String("Check inventory.".to_string()),
                },
                Message::Assistant {
                    content: AssistantContent::Array(vec![
                        AssistantContentPart::Program {
                            call_id: "call_prog_123".to_string(),
                            code: "const result = await get_inventory({ sku: \"sku_123\" });"
                                .to_string(),
                            fingerprint: Some("opaque_state".to_string()),
                            id: Some("prog_123".to_string()),
                        },
                        AssistantContentPart::ToolCall {
                            tool_call_id: "call_inventory_123".to_string(),
                            tool_name: "get_inventory".to_string(),
                            arguments: ToolCallArguments::from("{\"sku\":\"sku_123\"}".to_string()),
                            caller: Some(caller.clone()),
                            encrypted_content: None,
                            provider_options: None,
                            status: None,
                            provider_executed: None,
                        },
                    ]),
                    id: None,
                },
                Message::Tool {
                    content: vec![ToolContentPart::ToolResult(ToolResultContentPart {
                        tool_call_id: "call_inventory_123".to_string(),
                        tool_name: "get_inventory".to_string(),
                        output: json!({"sku": "sku_123", "available_units": 42}),
                        custom_tool_call: None,
                        caller: Some(caller),
                        provider_options: None,
                    })],
                },
                Message::Assistant {
                    content: AssistantContent::Array(vec![AssistantContentPart::ProgramOutput {
                        call_id: "call_prog_123".to_string(),
                        result: "{\"done\":true}".to_string(),
                        status: "completed".to_string(),
                        id: Some("prog_out_123".to_string()),
                    }]),
                    id: None,
                },
            ],
            params: UniversalParams::default(),
        };

        #[derive(Debug, Deserialize)]
        struct RequestInputView {
            input: Vec<Value>,
        }

        let value = adapter.request_from_universal(&req).unwrap();
        let input = serde_json::from_value::<RequestInputView>(value)
            .unwrap()
            .input;

        assert!(input.iter().any(|item| item
            == &json!({
                "type": "program",
                "id": "prog_123",
                "call_id": "call_prog_123",
                "code": "const result = await get_inventory({ sku: \"sku_123\" });",
                "fingerprint": "opaque_state"
            })));
        assert!(input.iter().any(|item| item
            == &json!({
                "type": "program_output",
                "id": "prog_out_123",
                "call_id": "call_prog_123",
                "result": "{\"done\":true}",
                "status": "completed"
            })));
        assert!(input.iter().any(|item| item
            == &json!({
                "type": "function_call",
                "call_id": "call_inventory_123",
                "name": "get_inventory",
                "arguments": "{\"sku\":\"sku_123\"}",
                "status": "completed",
                "caller": {
                    "type": "program",
                    "caller_id": "call_prog_123"
                }
            })));
        assert!(input.iter().any(|item| item
            == &json!({
                "type": "function_call_output",
                "call_id": "call_inventory_123",
                "name": "get_inventory",
                "output": "{\"sku\":\"sku_123\",\"available_units\":42}",
                "caller": {
                    "type": "program",
                    "caller_id": "call_prog_123"
                }
            })));
    }

    #[test]
    fn responses_programmatic_output_items_convert_to_universal() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "id": "resp_programmatic",
            "object": "response",
            "model": "gpt-5.6-terra",
            "status": "completed",
            "output": [
                {
                    "type": "program",
                    "id": "prog_123",
                    "call_id": "call_prog_123",
                    "code": "const result = await get_inventory({ sku: \"sku_123\" });",
                    "fingerprint": "opaque_state"
                },
                {
                    "type": "program_output",
                    "id": "prog_out_123",
                    "call_id": "call_prog_123",
                    "result": "{\"done\":true}",
                    "status": "completed"
                },
                {
                    "type": "message",
                    "id": "msg_123",
                    "role": "assistant",
                    "status": "completed",
                    "content": [
                        {
                            "type": "output_text",
                            "text": "Done.",
                            "annotations": []
                        }
                    ]
                }
            ]
        });

        let universal = adapter.response_to_universal(payload).unwrap();

        let Message::Assistant {
            content: AssistantContent::Array(program_parts),
            ..
        } = &universal.messages[0]
        else {
            panic!("program item should become assistant message");
        };
        let AssistantContentPart::Program {
            call_id,
            code,
            fingerprint,
            ..
        } = &program_parts[0]
        else {
            panic!("expected program part");
        };
        assert_eq!(call_id, "call_prog_123");
        assert_eq!(
            code,
            "const result = await get_inventory({ sku: \"sku_123\" });"
        );
        assert_eq!(fingerprint.as_deref(), Some("opaque_state"));

        let Message::Assistant {
            content: AssistantContent::Array(output_parts),
            ..
        } = &universal.messages[1]
        else {
            panic!("program_output item should become assistant message");
        };
        let AssistantContentPart::ProgramOutput {
            call_id,
            result,
            status,
            ..
        } = &output_parts[0]
        else {
            panic!("expected program_output part");
        };
        assert_eq!(call_id, "call_prog_123");
        assert_eq!(result, "{\"done\":true}");
        assert_eq!(status, "completed");
    }

    #[test]
    fn responses_programmatic_callers_roundtrip_through_response_export() {
        use crate::providers::openai::generated::{OutputItemType, TheResponseObject};

        let adapter = ResponsesAdapter;
        let caller = ToolCaller {
            caller_type: ToolCallerType::Program,
            caller_id: Some("call_prog_123".to_string()),
        };
        let payload = json!({
            "id": "resp_programmatic",
            "object": "response",
            "model": "gpt-5.6-terra",
            "status": "completed",
            "output": [
                {
                    "type": "program",
                    "id": "prog_123",
                    "call_id": "call_prog_123",
                    "code": "const result = await get_inventory({ sku: \"sku_123\" });",
                    "fingerprint": "opaque_state"
                },
                {
                    "type": "function_call",
                    "id": "fc_123",
                    "call_id": "call_inventory_123",
                    "name": "get_inventory",
                    "status": "in_progress",
                    "arguments": "{\"sku\":\"sku_123\"}",
                    "caller": {
                        "type": "program",
                        "caller_id": "call_prog_123"
                    }
                },
                {
                    "type": "program_output",
                    "id": "prog_out_123",
                    "call_id": "call_prog_123",
                    "result": "{\"done\":true}",
                    "status": "completed"
                }
            ]
        });

        let universal = adapter.response_to_universal(payload).unwrap();
        let exported = adapter.response_from_universal(&universal).unwrap();
        let response: TheResponseObject = serde_json::from_value(exported)
            .expect("exported response should deserialize as TheResponseObject");

        let function_call = response
            .output
            .iter()
            .find(|item| item.output_item_type == Some(OutputItemType::FunctionCall))
            .expect("function_call output item should be exported");
        assert_eq!(function_call.caller, Some(caller.clone().into()));
        assert_eq!(
            function_call.status,
            Some(crate::providers::openai::generated::Status::InProgress)
        );

        let tool_result_resp = UniversalResponse {
            id: Some("resp_programmatic_tool_result".to_string()),
            id_format: Some(ProviderFormat::Responses),
            model: Some("gpt-5.6-terra".to_string()),
            messages: vec![Message::Tool {
                content: vec![ToolContentPart::ToolResult(ToolResultContentPart {
                    tool_call_id: "call_inventory_123".to_string(),
                    tool_name: "get_inventory".to_string(),
                    output: json!({"sku": "sku_123", "available_units": 42}),
                    custom_tool_call: None,
                    caller: Some(caller.clone()),
                    provider_options: None,
                })],
            }],
            usage: None,
            served_service_tier: None,
            served_speed: None,
            inference_geo: None,
            finish_reason: None,
            finish_reasons: Vec::new(),
        };
        let exported = adapter.response_from_universal(&tool_result_resp).unwrap();
        let response: TheResponseObject = serde_json::from_value(exported)
            .expect("exported tool result should deserialize as TheResponseObject");
        let function_call_output = response
            .output
            .iter()
            .find(|item| item.output_item_type == Some(OutputItemType::FunctionCallOutput))
            .expect("function_call_output item should be exported");
        assert_eq!(function_call_output.caller, Some(caller.into()));
    }

    #[test]
    fn responses_tool_search_input_items_convert_to_universal() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": "Find the available tools."
                },
                {
                    "type": "tool_search_call",
                    "call_id": "call_tool_search_123",
                    "status": "completed",
                    "execution": "client",
                    "arguments": {}
                },
                {
                    "type": "tool_search_output",
                    "call_id": "call_tool_search_123",
                    "status": "completed",
                    "execution": "client",
                    "tools": [{
                        "type": "function",
                        "name": "search_code",
                        "description": "Search code.",
                        "parameters": {
                            "type": "object",
                            "properties": {},
                            "additionalProperties": false
                        }
                    }]
                }
            ]
        });

        let universal = adapter.request_to_universal(payload).unwrap();

        assert_eq!(universal.messages.len(), 3);
        let Message::Assistant { content, .. } = &universal.messages[1] else {
            panic!("tool_search_call should convert to assistant message");
        };
        let AssistantContent::Array(parts) = content else {
            panic!("tool_search_call should convert to assistant tool call array");
        };
        let AssistantContentPart::ToolDiscoveryCall {
            tool_call_id,
            discovery_tool_name,
            status,
            ..
        } = &parts[0]
        else {
            panic!("tool_search_call should convert to tool discovery call");
        };
        assert_eq!(tool_call_id, "call_tool_search_123");
        assert_eq!(discovery_tool_name, "tool_search");
        assert_eq!(status.as_deref(), Some("completed"));

        let Message::Tool { content } = &universal.messages[2] else {
            panic!("tool_search_output should convert to tool message");
        };
        let ToolContentPart::ToolDiscoveryResult(result) = &content[0] else {
            panic!("tool_search_output should convert to tool discovery result");
        };
        assert_eq!(result.tool_call_id, "call_tool_search_123");
        assert_eq!(result.discovery_tool_name, "tool_search");
        assert_eq!(result.status.as_deref(), Some("completed"));
        assert_eq!(result.tools[0].tool_name, "search_code");
    }

    #[test]
    fn responses_tool_search_json_string_arguments_extract_query_and_preserve_string() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [{
                "type": "tool_search_call",
                "call_id": "call_tool_search_123",
                "status": "completed",
                "execution": "client",
                "arguments": r#"{"query":"weather"}"#
            }]
        });

        let universal = adapter.request_to_universal(payload).unwrap();

        let Message::Assistant { content, .. } = &universal.messages[0] else {
            panic!("tool_search_call should convert to assistant message");
        };
        let AssistantContent::Array(parts) = content else {
            panic!("assistant content should be array");
        };
        let AssistantContentPart::ToolDiscoveryCall {
            query, arguments, ..
        } = &parts[0]
        else {
            panic!("tool_search_call should convert to tool discovery call");
        };
        assert_eq!(query.as_deref(), Some("weather"));
        assert_eq!(arguments, &Some(json!(r#"{"query":"weather"}"#)));

        let request: OpenAIResponsesParams =
            serde_json::from_value(adapter.request_from_universal(&universal).unwrap()).unwrap();
        let input = match request.input.expect("input should be present") {
            InputParam::InputItemArray(input) => input,
            InputParam::String(_) => panic!("input should be item array"),
        };

        assert_eq!(
            input[0].input_item_type,
            Some(InputItemType::ToolSearchCall)
        );
        assert_eq!(
            input[0].arguments,
            Some(Arguments::String(r#"{"query":"weather"}"#.to_string()))
        );
    }

    #[test]
    fn responses_tool_search_opaque_string_arguments_import_without_query() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [{
                "type": "tool_search_call",
                "call_id": "call_tool_search_123",
                "status": "completed",
                "execution": "client",
                "arguments": "not json"
            }]
        });

        let universal = adapter.request_to_universal(payload).unwrap();

        let Message::Assistant { content, .. } = &universal.messages[0] else {
            panic!("tool_search_call should convert to assistant message");
        };
        let AssistantContent::Array(parts) = content else {
            panic!("assistant content should be array");
        };
        let AssistantContentPart::ToolDiscoveryCall {
            query, arguments, ..
        } = &parts[0]
        else {
            panic!("tool_search_call should convert to tool discovery call");
        };
        assert_eq!(query, &None);
        assert_eq!(arguments, &Some(json!("not json")));
    }

    #[test]
    fn responses_tool_search_output_reuses_null_call_id_from_previous_call() {
        let output_items: Vec<crate::providers::openai::generated::OutputItem> =
            serde_json::from_value(json!([
            {
                "type": "tool_search_call",
                "id": "tsc_1",
                "call_id": null,
                "status": "completed",
                "execution": "server",
                "arguments": {}
            },
            {
                "type": "tool_search_output",
                "id": "tso_1",
                "call_id": null,
                "status": "completed",
                "execution": "server",
                "tools": [{
                    "type": "function",
                    "name": "search_code",
                    "description": "Search code."
                }]
            }
            ]))
            .expect("output items should deserialize");

        let messages: Vec<Message> =
            TryFromLLM::try_from(output_items).expect("output items should convert");

        let Message::Assistant { content, .. } = &messages[0] else {
            panic!("tool_search_call should convert to assistant message");
        };
        let AssistantContent::Array(parts) = content else {
            panic!("assistant content should be array");
        };
        let AssistantContentPart::ToolDiscoveryCall {
            tool_call_id: call_id,
            ..
        } = &parts[0]
        else {
            panic!("first output item should become discovery call");
        };

        let Message::Tool { content } = &messages[1] else {
            panic!("tool_search_output should convert to tool message");
        };
        let ToolContentPart::ToolDiscoveryResult(result) = &content[0] else {
            panic!("second output item should become discovery result");
        };

        assert_eq!(call_id, "tsc_1");
        assert_eq!(result.tool_call_id, *call_id);
        assert_ne!(result.tool_call_id, "tso_1");
    }

    #[test]
    fn responses_function_named_tool_search_stays_function_call() {
        let adapter = ResponsesAdapter;
        let universal = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::Assistant {
                content: AssistantContent::Array(vec![AssistantContentPart::ToolCall {
                    tool_call_id: "call_regular_tool_search".to_string(),
                    tool_name: "tool_search".to_string(),
                    arguments: r#"{"query":"weather"}"#.to_string().into(),
                    encrypted_content: None,
                    provider_options: None,
                    status: None,
                    caller: None,
                    provider_executed: None,
                }]),
                id: None,
            }],
            params: UniversalParams::default(),
        };

        let request: OpenAIResponsesParams =
            serde_json::from_value(adapter.request_from_universal(&universal).unwrap()).unwrap();
        let input = match request.input.expect("input should be present") {
            InputParam::InputItemArray(input) => input,
            InputParam::String(_) => panic!("input should be item array"),
        };

        assert_eq!(input[0].input_item_type, Some(InputItemType::FunctionCall));
        assert_eq!(input[0].name.as_deref(), Some("tool_search"));
        assert_eq!(
            input[0].arguments,
            Some(Arguments::String(r#"{"query":"weather"}"#.to_string()))
        );
    }

    #[test]
    fn test_chat_schema_without_strict_preserves_non_strict_semantics() {
        let chat = crate::providers::openai::adapter::OpenAIAdapter;
        let responses = ResponsesAdapter;
        let response_format = json!({
            "type": "json_schema",
            "json_schema": {
                "name": "answer",
                "schema": {
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"],
                    "additionalProperties": false
                }
            }
        });
        let universal = chat
            .request_to_universal(json!({
                "model": "gpt-5-nano",
                "messages": [{"role": "user", "content": "Hello"}],
                "response_format": response_format
            }))
            .unwrap();
        let responses_request = responses.request_from_universal(&universal).unwrap();
        assert_eq!(
            responses_request.pointer("/text/format/strict"),
            Some(&json!(false))
        );
        let chat_request = chat.request_from_universal(&universal).unwrap();
        assert_eq!(chat_request["response_format"], response_format);
    }

    #[test]
    fn test_responses_moderation_preserved_when_exporting_to_chat() {
        let responses_adapter = ResponsesAdapter;
        let chat_adapter = crate::providers::openai::adapter::OpenAIAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [{"role": "user", "content": "Hello"}],
            "moderation": {
                "model": "omni-moderation-latest"
            }
        });

        let universal = responses_adapter.request_to_universal(payload).unwrap();
        let chat = chat_adapter.request_from_universal(&universal).unwrap();

        assert_eq!(
            chat["moderation"],
            json!({ "model": "omni-moderation-latest" })
        );
    }

    #[test]
    fn responses_reasoning_then_message_transforms_to_chat_content() {
        let payload = json!({
            "id": "resp_123",
            "object": "response",
            "model": "gpt-5.5",
            "status": "completed",
            "output": [
                {
                    "type": "reasoning",
                    "id": "rs_123",
                    "summary": [],
                    "encrypted_content": "encrypted-reasoning"
                },
                {
                    "type": "message",
                    "id": "msg_123",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "visible answer",
                        "annotations": []
                    }]
                }
            ],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 12,
                "output_tokens_details": {
                    "reasoning_tokens": 4
                },
                "total_tokens": 22
            }
        });

        let transformed = transform_response(
            Bytes::from(payload.to_string()),
            ProviderFormat::ChatCompletions,
        )
        .expect("Responses response should transform to Chat Completions")
        .result
        .into_bytes();

        #[derive(serde::Deserialize)]
        struct ChatResponse {
            choices: Vec<ChatChoice>,
        }

        #[derive(serde::Deserialize)]
        struct ChatChoice {
            message: ChatMessage,
        }

        #[derive(serde::Deserialize)]
        struct ChatMessage {
            content: Option<String>,
            reasoning: Option<String>,
            reasoning_signature: Option<String>,
        }

        let chat: ChatResponse = serde_json::from_slice(&transformed).unwrap();

        assert_eq!(chat.choices.len(), 1);
        assert_eq!(
            chat.choices[0].message.content.as_deref(),
            Some("visible answer")
        );
        assert_eq!(chat.choices[0].message.reasoning.as_deref(), Some(""));
        assert_eq!(
            chat.choices[0].message.reasoning_signature.as_deref(),
            Some("encrypted-reasoning")
        );
    }

    #[test]
    fn test_responses_status_is_incomplete_for_non_terminal_responses() {
        let adapter = ResponsesAdapter;
        for status in ["queued", "in_progress", "failed", "cancelled", "incomplete"] {
            let payload = json!({
                "id": "resp_123",
                "object": "response",
                "model": "gpt-5-mini",
                "status": status,
                "output": []
            });

            let universal = adapter.response_to_universal(payload).unwrap();

            assert!(
                !universal
                    .parsable_info()
                    .reusable_for_request(ResponseRequirement::Any),
                "{status} should not be reusable"
            );
        }
    }

    #[test]
    fn responses_reasoning_then_message_preserves_output_item_ids_in_universal() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "id": "resp_123",
            "object": "response",
            "model": "gpt-5.5",
            "status": "completed",
            "output": [
                {
                    "type": "reasoning",
                    "id": "rs_123",
                    "summary": [],
                    "encrypted_content": "encrypted-reasoning"
                },
                {
                    "type": "message",
                    "id": "msg_123",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "visible answer",
                        "annotations": []
                    }]
                }
            ]
        });

        let universal = adapter
            .response_to_universal(payload)
            .expect("Responses output should convert to universal");

        assert_eq!(universal.messages.len(), 2);
        assert!(matches!(
            &universal.messages[0],
            Message::Assistant {
                id: Some(id),
                content: AssistantContent::Array(parts),
            } if id == "rs_123" && matches!(parts.as_slice(), [AssistantContentPart::Reasoning { .. }])
        ));
        assert!(matches!(
            &universal.messages[1],
            Message::Assistant {
                id: Some(id),
                content: AssistantContent::Array(parts),
            } if id == "msg_123" && matches!(parts.as_slice(), [AssistantContentPart::Text(_)])
        ));

        #[derive(serde::Deserialize)]
        struct ResponsesOutput {
            output: Vec<ResponsesOutputItem>,
        }

        #[derive(serde::Deserialize)]
        struct ResponsesOutputItem {
            id: String,
        }

        let serialized = adapter
            .response_from_universal(&universal)
            .expect("Universal response should convert back to Responses");
        let responses: ResponsesOutput = serde_json::from_value(serialized).unwrap();

        assert_eq!(
            responses
                .output
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            vec!["rs_123".to_string(), "msg_123".to_string()]
        );
    }

    #[test]
    fn test_responses_preserves_deferred_namespace_tool_search_tools() {
        let adapter = ResponsesAdapter;
        let namespace = json!({
            "type": "namespace",
            "name": "inventory",
            "description": "Deferred inventory lookup tools.",
            "tools": [{
                "type": "function",
                "name": "lookup_inventory_sku",
                "description": "Look up the internal inventory SKU for a named item.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "item_name": {"type": "string"}
                    },
                    "required": ["item_name"]
                },
                "defer_loading": true
            }]
        });
        let tool_search = json!({
            "type": "tool_search"
        });
        let payload = json!({
            "model": "gpt-5.4-2026-03-05",
            "input": [{"role": "user", "content": "Look up cobalt-bandage."}],
            "tools": [namespace.clone(), tool_search.clone()]
        });

        let universal = adapter
            .request_to_universal(payload)
            .expect("deferred namespace tools should parse");
        let round_tripped = adapter
            .request_from_universal(&universal)
            .expect("deferred namespace tools should serialize");

        assert_eq!(round_tripped["tools"], json!([namespace, tool_search]));
    }

    #[test]
    fn test_responses_item_reference_imports_to_conversation_reference() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-4.1",
            "input": [
                {
                    "type": "item_reference",
                    "id": "rs_0c44fb1b7c3aa2090069f3d9eb300481"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": "Continue."
                }
            ]
        });

        let req = adapter
            .request_to_universal(payload)
            .expect("item_reference should not require role or content");

        assert_eq!(req.messages.len(), 1);
        assert_eq!(
            req.params.conversation_reference,
            Some(vec![ConversationReference {
                reference_type: ConversationReferenceType::ItemReference,
                id: "rs_0c44fb1b7c3aa2090069f3d9eb300481".to_string(),
            }])
        );
    }

    #[test]
    fn test_responses_conversation_reference_serializes_to_item_reference() {
        let adapter = ResponsesAdapter;
        let req = UniversalRequest {
            model: Some("gpt-4.1".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Continue.".to_string()),
            }],
            params: UniversalParams {
                conversation_reference: Some(vec![ConversationReference {
                    reference_type: ConversationReferenceType::ItemReference,
                    id: "rs_0c44fb1b7c3aa2090069f3d9eb300481".to_string(),
                }]),
                ..Default::default()
            },
        };

        let value = adapter
            .request_from_universal(&req)
            .expect("conversation_reference should serialize to Responses input");

        assert_eq!(
            value["input"][0],
            json!({
                "type": "item_reference",
                "id": "rs_0c44fb1b7c3aa2090069f3d9eb300481"
            })
        );
    }

    /// When transforming an Anthropic response to the Responses API format, every output
    /// item must have a string `id` and every text content block must have an `annotations`
    /// array.  The AI SDK validates these fields with a Zod schema and raises a
    /// TypeValidationError when they are absent.
    #[test]
    fn test_anthropic_to_responses_has_id_and_annotations() {
        use crate::providers::openai::generated::{OutputItemType, TheResponseObject};

        let anthropic_response = json!({
            "id": "msg_abc123",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-20250514",
            "content": [{"type": "text", "text": "Paris."}],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {"input_tokens": 14, "output_tokens": 5}
        });

        let input = Bytes::from(anthropic_response.to_string());
        let result = transform_response(input, crate::capabilities::ProviderFormat::Responses)
            .expect("transform should succeed");

        let response: TheResponseObject = serde_json::from_slice(&result.result.into_bytes())
            .expect("must deserialize as TheResponseObject");

        assert!(
            !response.output.is_empty(),
            "output must have at least one item"
        );

        for item in &response.output {
            assert!(
                item.id.is_some(),
                "output item must have an `id`, got: {:?}",
                item
            );
            assert!(
                item.id
                    .as_ref()
                    .unwrap()
                    .starts_with("msg_transformed_item_")
            );

            if item.output_item_type == Some(OutputItemType::Message)
                && let Some(content) = &item.content
            {
                for c in content {
                    assert!(
                        c.annotations.is_some(),
                        "text content item must have an `annotations` field: {:?}",
                        c
                    );
                    assert_eq!(c.annotations.as_ref().unwrap(), &vec![]);
                }
            }
        }
    }

    /// Transforming an Anthropic response with a tool-use content block to Responses
    /// format should give every output item a string `id`.
    #[test]
    fn test_anthropic_to_responses_tool_use_has_id() {
        use crate::providers::openai::generated::TheResponseObject;

        let anthropic_response = json!({
            "id": "msg_def456",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-20250514",
            "content": [{
                "type": "tool_use",
                "id": "toolu_01",
                "name": "get_weather",
                "input": { "location": "Paris" }
            }],
            "stop_reason": "tool_use",
            "stop_sequence": null,
            "usage": {"input_tokens": 20, "output_tokens": 10}
        });

        let input = Bytes::from(anthropic_response.to_string());
        let result = transform_response(input, crate::capabilities::ProviderFormat::Responses)
            .expect("transform should succeed");

        let response: TheResponseObject = serde_json::from_slice(&result.result.into_bytes())
            .expect("must deserialize as TheResponseObject");

        assert!(!response.output.is_empty());
        for item in &response.output {
            assert!(
                item.id.is_some(),
                "every output item (including function_call) must have a string `id`: {:?}",
                item
            );
            assert!(
                item.id
                    .as_ref()
                    .unwrap()
                    .starts_with("msg_transformed_item_")
            );
        }
    }

    /// Round-trip: Anthropic → universal → Responses → universal should not add
    /// spurious `provider_options` on plain text content parts (i.e. empty `annotations`
    /// arrays from the Responses format must not leak into the universal representation).
    /// Note: the synthetic placeholder `id` injected during `response_from_universal` is
    /// preserved in the second universal representation; we only compare message content.
    #[test]
    fn test_responses_empty_annotations_not_stored_in_universal() {
        use crate::capabilities::ProviderFormat;
        use crate::processing::adapters::adapter_for_format;
        use crate::universal::message::{AssistantContent, AssistantContentPart, Message};

        let anthropic_response = json!({
            "id": "msg_roundtrip",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-20250514",
            "content": [{"type": "text", "text": "Hello!"}],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {"input_tokens": 5, "output_tokens": 3}
        });

        let anthropic_adapter = adapter_for_format(ProviderFormat::Anthropic).unwrap();
        let responses_adapter = adapter_for_format(ProviderFormat::Responses).unwrap();

        let universal_a = anthropic_adapter
            .response_to_universal(anthropic_response.clone())
            .expect("Anthropic → universal should succeed");

        let responses_value = responses_adapter
            .response_from_universal(&universal_a)
            .expect("universal → Responses should succeed");

        let universal_b = responses_adapter
            .response_to_universal(responses_value)
            .expect("Responses → universal should succeed");

        // Extract text content from the universal message list
        let extract_texts = |msgs: &[Message]| -> Vec<String> {
            msgs.iter()
                .filter_map(|m| {
                    if let Message::Assistant { content, .. } = m {
                        Some(content)
                    } else {
                        None
                    }
                })
                .flat_map(|c| match c {
                    AssistantContent::String(s) => vec![s.clone()],
                    AssistantContent::Array(parts) => parts
                        .iter()
                        .filter_map(|p| {
                            if let AssistantContentPart::Text(t) = p {
                                Some(t.text.clone())
                            } else {
                                None
                            }
                        })
                        .collect(),
                })
                .collect()
        };

        assert_eq!(
            extract_texts(&universal_a.messages),
            extract_texts(&universal_b.messages),
            "text content must be identical after Anthropic → Responses round-trip"
        );

        // Verify that the round-trip does NOT add spurious provider_options from empty
        // annotations arrays.
        for msg in &universal_b.messages {
            if let Message::Assistant {
                content: AssistantContent::Array(parts),
                ..
            } = msg
            {
                for part in parts {
                    if let AssistantContentPart::Text(tp) = part {
                        assert!(
                            tp.provider_options.is_none()
                                || tp
                                    .provider_options
                                    .as_ref()
                                    .map(|o| o.options.is_empty())
                                    .unwrap_or(false),
                            "plain text part must not have spurious provider_options from \
                                 empty annotations: {:?}",
                            tp.provider_options
                        );
                    }
                }
            }
        }
    }

    /// `response_from_universal` produces a valid Responses API object even when
    /// called directly with a universal response whose messages have no IDs.
    #[test]
    fn test_response_from_universal_always_sets_id_and_annotations() {
        use crate::providers::openai::generated::{OutputItemType, TheResponseObject};
        use crate::universal::message::{AssistantContent, Message};
        use crate::universal::{FinishReason, UniversalResponse};

        let resp = UniversalResponse {
            id: None,
            id_format: None,
            model: Some("claude-sonnet-4-20250514".to_string()),
            messages: vec![Message::Assistant {
                content: AssistantContent::String("Paris.".to_string()),
                id: None,
            }],
            usage: None,
            served_service_tier: None,
            served_speed: None,
            inference_geo: None,
            finish_reason: Some(FinishReason::Stop),
            finish_reasons: vec![FinishReason::Stop],
        };

        let adapter = ResponsesAdapter;
        let value = adapter
            .response_from_universal(&resp)
            .expect("response_from_universal should succeed");

        let response: TheResponseObject =
            serde_json::from_value(value).expect("must deserialize as TheResponseObject");

        assert!(!response.output.is_empty());

        for item in &response.output {
            assert!(
                item.id.is_some(),
                "output item must have a string `id`: {:?}",
                item
            );
            assert!(
                item.id
                    .as_ref()
                    .unwrap()
                    .starts_with("msg_transformed_item_")
            );

            if item.output_item_type == Some(OutputItemType::Message)
                && let Some(content) = &item.content
            {
                for c in content {
                    assert!(
                        c.annotations.is_some(),
                        "text content item must have an `annotations` field: {:?}",
                        c
                    );
                    assert_eq!(c.annotations.as_ref().unwrap(), &vec![]);
                }
            }
        }
    }

    #[test]
    fn test_responses_maps_anthropic_web_search_to_web_search_tool() {
        use crate::providers::openai::generated::{CreateResponseClass, Tool};
        use crate::universal::message::UserContent;
        use crate::universal::tools::{BuiltinToolProvider, UniversalTool};

        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("AI news".to_string()),
            }],
            params: UniversalParams {
                tools: Some(vec![UniversalTool::builtin(
                    "web_search",
                    BuiltinToolProvider::Anthropic,
                    "web_search_20250305",
                    Some(crate::serde_json::json!({
                        "type": "web_search_20250305",
                        "name": "web_search",
                        "allowed_domains": ["wikipedia.org", "arxiv.org"],
                        "max_uses": 3,
                        "user_location": {
                            "type": "approximate",
                            "city": "San Francisco",
                            "region": "California",
                            "country": "US",
                            "timezone": "America/Los_Angeles"
                        }
                    })),
                )]),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: CreateResponseClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        let tools = typed.tools.expect("responses tool array");
        match &tools[0] {
            Tool::WebSearch(web_search) => {
                assert_eq!(
                    web_search.filters,
                    Some(crate::serde_json::json!({
                        "allowed_domains": ["wikipedia.org", "arxiv.org"]
                    }))
                );
                assert_eq!(
                    web_search.user_location,
                    Some(crate::serde_json::json!({
                        "type": "approximate",
                        "city": "San Francisco",
                        "region": "California",
                        "country": "US",
                        "timezone": "America/Los_Angeles"
                    }))
                );
            }
            other => panic!("expected web_search tool, got {:?}", other),
        }
    }

    #[test]
    fn test_responses_maps_google_search_to_web_search_tool() {
        use crate::providers::openai::generated::{CreateResponseClass, Tool};
        use crate::universal::message::UserContent;
        use crate::universal::tools::{BuiltinToolProvider, UniversalTool};

        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("AI news".to_string()),
            }],
            params: UniversalParams {
                tools: Some(vec![UniversalTool::builtin(
                    "google_search",
                    BuiltinToolProvider::Google,
                    "google_search",
                    Some(crate::serde_json::json!({
                        "timeRangeFilter": {
                            "startTime": "2025-01-01T00:00:00Z",
                            "endTime": "2025-01-02T00:00:00Z"
                        }
                    })),
                )]),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: CreateResponseClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        let tools = typed.tools.expect("responses tool array");
        match &tools[0] {
            Tool::WebSearch(web_search) => {
                assert!(web_search.filters.is_none());
                assert!(web_search.user_location.is_none());
            }
            other => panic!("expected web_search tool, got {:?}", other),
        }
    }

    #[test]
    fn test_responses_parses_safety_identifier_as_anthropic_user_id_metadata() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [{ "role": "user", "content": "Hello" }],
            "safety_identifier": "user-123"
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let safety_identifier = universal
            .params
            .extras
            .get(&ProviderFormat::Responses)
            .and_then(|extras| {
                extras
                    .iter()
                    .find(|(key, _)| *key == "safety_identifier")
                    .map(|(_, value)| value)
            });

        assert_eq!(
            universal.params.metadata,
            Some(json!({ "user_id": "user-123" }))
        );
        assert_eq!(safety_identifier, Some(&json!("user-123")));
    }

    #[test]
    fn test_responses_prefers_explicit_metadata_over_safety_identifier() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "model": "gpt-5-nano",
            "input": [{ "role": "user", "content": "Hello" }],
            "metadata": { "request_id": "req-123" },
            "safety_identifier": "user-123"
        });

        let universal = adapter.request_to_universal(payload).unwrap();
        let safety_identifier = universal
            .params
            .extras
            .get(&ProviderFormat::Responses)
            .and_then(|extras| {
                extras
                    .iter()
                    .find(|(key, _)| *key == "safety_identifier")
                    .map(|(_, value)| value)
            });

        assert_eq!(
            universal.params.metadata,
            Some(json!({ "request_id": "req-123" }))
        );
        assert_eq!(safety_identifier, Some(&json!("user-123")));
    }

    #[test]
    fn test_responses_omits_top_p_for_reasoning_models() {
        use crate::providers::openai::generated::CreateResponseClass;

        let req = UniversalRequest {
            model: Some("gpt-5-mini".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                top_p: Some(0.9),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: CreateResponseClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(typed.top_p, None);
    }

    #[test]
    fn test_responses_preserves_top_p_for_non_reasoning_models() {
        use crate::providers::openai::generated::CreateResponseClass;

        let req = UniversalRequest {
            model: Some("gpt-4.1".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                top_p: Some(0.9),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: CreateResponseClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(typed.top_p, Some(0.9));
    }

    #[test]
    fn test_responses_clamps_reasoning_effort_for_target_model() {
        let req = UniversalRequest {
            model: Some("gpt-5.1".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(crate::universal::ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(crate::universal::ReasoningEffort::Xhigh),
                    canonical: Some(crate::universal::ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: OpenAIResponsesParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(
            typed.reasoning.and_then(|r| r.effort),
            Some(crate::providers::openai::params::OpenAIReasoningEffort::High)
        );
    }

    #[test]
    fn test_responses_clamps_synthesized_max_reasoning_effort_for_target_model() {
        let req = UniversalRequest {
            model: Some("gpt-5.4".to_string()),
            messages: vec![Message::User {
                content: UserContent::String("Hello".to_string()),
            }],
            params: UniversalParams {
                reasoning: Some(crate::universal::ReasoningConfig {
                    enabled: Some(true),
                    effort: Some(crate::universal::ReasoningEffort::Max),
                    canonical: Some(crate::universal::ReasoningCanonical::Effort),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: OpenAIResponsesParams =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();

        assert_eq!(
            typed.reasoning.and_then(|reasoning| reasoning.effort),
            Some(crate::providers::openai::params::OpenAIReasoningEffort::Xhigh)
        );
    }

    #[test]
    fn test_responses_provider_only_reasoning_does_not_synthesize_effort() {
        let payload = json!({
            "model": "gpt-5.4",
            "input": [{"role": "user", "content": "Hello"}],
            "reasoning": {
                "context": "all_turns",
                "mode": "persistent"
            }
        });
        let adapter = ResponsesAdapter;

        let universal = adapter.request_to_universal(payload).unwrap();
        assert!(universal.params.reasoning.is_none());

        let roundtrip = adapter.request_from_universal(&universal).unwrap();
        assert_eq!(
            roundtrip.pointer("/reasoning/context"),
            Some(&json!("all_turns"))
        );
        assert_eq!(
            roundtrip.pointer("/reasoning/mode"),
            Some(&json!("persistent"))
        );
        assert_eq!(roundtrip.pointer("/reasoning/effort"), None);
    }

    #[test]
    fn test_responses_summary_only_reasoning_does_not_synthesize_effort() {
        let payload = json!({
            "model": "gpt-5.4",
            "input": [{"role": "user", "content": "Hello"}],
            "reasoning": {
                "summary": "auto"
            }
        });
        let adapter = ResponsesAdapter;

        let universal = adapter.request_to_universal(payload).unwrap();
        let roundtrip = adapter.request_from_universal(&universal).unwrap();

        assert_eq!(
            roundtrip.pointer("/reasoning/summary"),
            Some(&json!("auto"))
        );
        assert_eq!(roundtrip.pointer("/reasoning/effort"), None);
    }

    #[test]
    fn test_responses_roundtrip_preserves_prompt_cache_breakpoint() {
        let payload = json!({
            "model": "gpt-5.6",
            "input": [{
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "Hello",
                    "prompt_cache_breakpoint": {"mode": "explicit"}
                }]
            }],
            "prompt_cache_options": {"ttl": "24h"}
        });
        let adapter = ResponsesAdapter;

        let universal = adapter.request_to_universal(payload).unwrap();
        let roundtrip = adapter.request_from_universal(&universal).unwrap();

        assert_eq!(
            roundtrip.pointer("/input/0/content/0/prompt_cache_breakpoint/mode"),
            Some(&json!("explicit"))
        );
        assert_eq!(
            roundtrip.pointer("/prompt_cache_options/ttl"),
            Some(&json!("24h"))
        );
    }

    #[test]
    fn test_responses_roundtrip_preserves_prompt_cache_retention_before_gpt_5_6() {
        let payload = json!({
            "model": "gpt-5.5",
            "input": [{"role": "user", "content": "Hello"}],
            "prompt_cache_retention": "24h"
        });
        let adapter = ResponsesAdapter;

        let universal = adapter.request_to_universal(payload).unwrap();
        let roundtrip = adapter.request_from_universal(&universal).unwrap();

        assert_eq!(
            roundtrip.pointer("/prompt_cache_retention"),
            Some(&json!("24h"))
        );
    }

    #[test]
    fn test_responses_strips_prompt_variable_cache_breakpoint_before_gpt_5_6() {
        let payload = json!({
            "model": "gpt-5.5",
            "input": [{"role": "user", "content": "Hello"}],
            "prompt": {
                "id": "pmpt_123",
                "variables": {
                    "ctx": {
                        "type": "input_text",
                        "text": "Reusable context",
                        "prompt_cache_breakpoint": {"mode": "explicit"}
                    }
                }
            }
        });
        let adapter = ResponsesAdapter;

        let universal = adapter.request_to_universal(payload).unwrap();
        let roundtrip = adapter.request_from_universal(&universal).unwrap();

        assert_eq!(roundtrip.pointer("/prompt/id"), Some(&json!("pmpt_123")));
        assert_eq!(
            roundtrip.pointer("/prompt/variables/ctx/prompt_cache_breakpoint"),
            None
        );
    }

    #[test]
    fn test_responses_roundtrip_preserves_direct_caller_without_id() {
        let payload = json!({
            "model": "gpt-5.6-terra",
            "input": [{
                "type": "function_call",
                "call_id": "call_direct_123",
                "name": "get_weather",
                "arguments": "{}",
                "caller": {"type": "direct"}
            }]
        });
        let adapter = ResponsesAdapter;

        let universal = adapter.request_to_universal(payload).unwrap();
        let Message::Assistant {
            content: AssistantContent::Array(parts),
            ..
        } = &universal.messages[0]
        else {
            panic!("function call should become an assistant message");
        };
        let AssistantContentPart::ToolCall { caller, .. } = &parts[0] else {
            panic!("assistant message should contain a tool call");
        };
        let caller = caller.as_ref().expect("caller should be preserved");
        assert_eq!(caller.caller_type, ToolCallerType::Direct);
        assert_eq!(caller.caller_id, None);

        let roundtrip = adapter.request_from_universal(&universal).unwrap();
        assert_eq!(
            roundtrip.pointer("/input/0/caller/type"),
            Some(&json!("direct"))
        );
        assert_eq!(roundtrip.pointer("/input/0/caller/caller_id"), None);
    }

    #[test]
    fn test_responses_roundtrip_preserves_reasoning_provider_fields() {
        let payload = json!({
            "model": "gpt-5.4",
            "input": [{"role": "user", "content": "Hello"}],
            "reasoning": {
                "effort": "max",
                "context": "all_turns",
                "mode": "persistent",
                "future_reasoning_field": {"enabled": true}
            }
        });
        let adapter = ResponsesAdapter;

        let universal = adapter.request_to_universal(payload).unwrap();
        assert_eq!(
            universal
                .params
                .reasoning
                .as_ref()
                .and_then(|reasoning| reasoning.effort),
            Some(crate::universal::ReasoningEffort::Max)
        );

        let roundtrip = adapter.request_from_universal(&universal).unwrap();
        assert_eq!(roundtrip.pointer("/reasoning/effort"), Some(&json!("max")));
        assert_eq!(
            roundtrip.pointer("/reasoning/context"),
            Some(&json!("all_turns"))
        );
        assert_eq!(
            roundtrip.pointer("/reasoning/mode"),
            Some(&json!("persistent"))
        );
        assert_eq!(
            roundtrip.pointer("/reasoning/future_reasoning_field"),
            Some(&json!({"enabled": true}))
        );
    }

    #[test]
    fn test_responses_clamps_synthesized_max_output_tokens_to_provider_minimum() {
        use crate::providers::openai::generated::CreateResponseClass;

        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String(
                    "Write a very long essay about the ocean.".to_string(),
                ),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(1)),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: CreateResponseClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert_eq!(typed.max_output_tokens, Some(16));
    }

    #[test]
    fn test_responses_preserves_synthesized_max_output_tokens_at_or_above_minimum() {
        use crate::providers::openai::generated::CreateResponseClass;

        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String(
                    "Write a very long essay about the ocean.".to_string(),
                ),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(100)),
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: CreateResponseClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert_eq!(typed.max_output_tokens, Some(100));
    }

    #[test]
    fn test_responses_preserves_raw_max_output_tokens_from_same_provider_extras() {
        use crate::providers::openai::generated::CreateResponseClass;
        use std::collections::HashMap;

        let mut extras = HashMap::new();
        extras.insert(
            ProviderFormat::Responses,
            Map::from_iter([("max_output_tokens".to_string(), Value::Number(1.into()))]),
        );

        let req = UniversalRequest {
            model: Some("gpt-5-nano".to_string()),
            messages: vec![Message::User {
                content: UserContent::String(
                    "Write a very long essay about the ocean.".to_string(),
                ),
            }],
            params: UniversalParams {
                token_budget: Some(TokenBudget::OutputTokens(100)),
                extras,
                ..Default::default()
            },
        };

        let adapter = ResponsesAdapter;
        let typed: CreateResponseClass =
            serde_json::from_value(adapter.request_from_universal(&req).unwrap()).unwrap();
        assert_eq!(typed.max_output_tokens, Some(1));
    }

    #[test]
    fn test_responses_detect_stream_response_keepalive() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "type": "keepalive",
            "sequence_number": 3
        });

        assert!(adapter.detect_stream_response(&payload));
    }

    // Completed turns must distinguish client tool calls from text and provider-managed tools.
    #[test]
    fn test_responses_stream_completed_finish_reason() {
        for (output, expected) in [
            (
                json!([{"type": "function_call", "name": "sql_query", "call_id": "call_sql"}]),
                "tool_calls",
            ),
            (
                json!([{"type": "custom_tool_call", "name": "write_release_note", "call_id": "call_note"}]),
                "tool_calls",
            ),
            (
                json!([{"type": "message", "phase": "final_answer"}]),
                "stop",
            ),
            (
                json!([{"type": "web_search_call"}, {"type": "message"}]),
                "stop",
            ),
            (json!([{"type": "code_interpreter_call"}]), "stop"),
            (json!([]), "stop"),
        ] {
            let chunk = ResponsesAdapter
                .stream_to_universal(json!({
                    "type": "response.completed",
                    "response": {"output": output}
                }))
                .unwrap()
                .unwrap();
            assert_eq!(chunk.choices[0].finish_reason.as_deref(), Some(expected));
        }
    }

    // Minimal completion events must retain their existing normal-stop behavior.
    #[test]
    fn test_responses_stream_completed_without_output() {
        for payload in [
            json!({"type": "response.completed"}),
            json!({"type": "response.completed", "response": null}),
            json!({"type": "response.completed", "response": {}}),
        ] {
            let chunk = ResponsesAdapter
                .stream_to_universal(payload)
                .unwrap()
                .unwrap();
            assert_eq!(chunk.choices[0].finish_reason.as_deref(), Some("stop"));
        }
    }

    // Invalid completed output must surface a typed parse error instead of a normal stop.
    #[test]
    fn test_responses_stream_completed_rejects_invalid_output() {
        assert!(
            ResponsesAdapter
                .stream_to_universal(json!({
                    "type": "response.completed",
                    "response": {"output": "not an output array"}
                }))
                .is_err()
        );
    }

    #[test]
    fn test_responses_stream_to_universal_keepalive() {
        let adapter = ResponsesAdapter;
        let payload = json!({
            "type": "keepalive",
            "sequence_number": 3
        });

        let chunk = adapter
            .stream_to_universal(payload)
            .expect("stream_to_universal should succeed")
            .expect("keepalive should emit a chunk");

        assert!(chunk.is_keep_alive());
    }

    #[test]
    fn test_responses_stream_to_universal_parses_open_responses_reasoning_delta() {
        let adapter = ResponsesAdapter;

        let chunk = adapter
            .stream_to_universal(json!({
                "type": "response.reasoning.delta",
                "sequence_number": 3,
                "item_id": "rs_1",
                "output_index": 0,
                "content_index": 0,
                "delta": "The user is asking for"
            }))
            .expect("reasoning event should parse")
            .expect("reasoning event should emit a chunk");
        let delta = chunk
            .choices
            .first()
            .expect("reasoning choice")
            .delta_view()
            .expect("reasoning delta should parse");
        assert_eq!(
            delta.reasoning[0].content.as_deref(),
            Some("The user is asking for")
        );
    }

    #[test]
    fn test_responses_stream_to_universal_output_indexes_are_output_items_not_choices() {
        let adapter = ResponsesAdapter;

        let reasoning = adapter
            .stream_to_universal(json!({
                "type": "response.reasoning_summary_text.delta",
                "output_index": 0,
                "summary_index": 0,
                "delta": "thinking before visible text"
            }))
            .expect("reasoning event should parse")
            .expect("reasoning event should emit a chunk");
        let reasoning_choice = reasoning.choices.first().expect("reasoning choice");
        let reasoning_delta = reasoning_choice
            .delta_view()
            .expect("reasoning delta should parse");
        assert_eq!(reasoning_choice.index, 0);
        assert_eq!(
            reasoning_delta.reasoning[0].content.as_deref(),
            Some("thinking before visible text")
        );

        let text = adapter
            .stream_to_universal(json!({
                "type": "response.output_text.delta",
                "output_index": 1,
                "content_index": 0,
                "delta": "{\"answer\":\"visible json\"}"
            }))
            .expect("text event should parse")
            .expect("text event should emit a chunk");
        let text_choice = text.choices.first().expect("text choice");
        let text_delta = text_choice.delta_view().expect("text delta should parse");
        assert_eq!(text_choice.index, 0);
        assert_eq!(
            text_delta.content.as_deref(),
            Some("{\"answer\":\"visible json\"}")
        );
    }

    #[test]
    fn test_responses_stream_custom_tool_call_roundtrips() {
        let adapter = ResponsesAdapter;
        let custom_tool_start = json!({
            "type": "response.output_item.added",
            "item": {
                "type": "custom_tool_call",
                "status": "in_progress",
                "call_id": "call_exec",
                "input": "",
                "name": "exec"
            },
            "output_index": 7
        });
        let start_chunk = adapter
            .stream_to_universal(custom_tool_start.clone())
            .expect("custom tool start should parse")
            .expect("custom tool start should produce a chunk");
        assert!(!start_chunk.is_keep_alive());
        let start_delta = start_chunk
            .choices
            .first()
            .expect("custom tool start should have a choice")
            .delta_view()
            .expect("custom tool start delta should parse");
        let start_tool_call = start_delta
            .tool_calls
            .first()
            .expect("custom tool start should emit a tool call");
        assert_eq!(start_tool_call.index, Some(7));
        assert_eq!(start_tool_call.id.as_deref(), Some("call_exec"));
        assert_eq!(start_tool_call.call_type.as_deref(), Some("function"));
        assert_eq!(start_tool_call.custom_tool_call, Some(true));
        assert_eq!(
            start_tool_call
                .function
                .as_ref()
                .and_then(|function| function.name.as_deref()),
            Some("exec")
        );
        assert_eq!(
            responses_stream_events_from_universal(&start_chunk).unwrap(),
            vec![json!({
                "type": "response.output_item.added",
                "output_index": 7,
                "item": {
                    "id": "ctc_7",
                    "type": "custom_tool_call",
                    "status": "in_progress",
                    "call_id": "call_exec",
                    "name": "exec",
                    "input": ""
                },
                "sequence_number": 0
            })]
        );

        let custom_tool_delta = json!({
            "type": "response.custom_tool_call_input.delta",
            "delta": "await tools.exec_command({cmd: \"true\"});",
            "item_id": "ctc_exec",
            "sequence_number": 8,
            "output_index": 7
        });
        let delta_chunk = adapter
            .stream_to_universal(custom_tool_delta.clone())
            .expect("custom tool delta should parse")
            .expect("custom tool delta should produce a chunk");
        assert!(!delta_chunk.is_keep_alive());
        let delta = delta_chunk
            .choices
            .first()
            .expect("custom tool delta should have a choice")
            .delta_view()
            .expect("custom tool delta should parse");
        let delta_tool_call = delta
            .tool_calls
            .first()
            .expect("custom tool delta should emit tool call input");
        assert_eq!(delta_tool_call.index, Some(7));
        assert_eq!(delta_tool_call.custom_tool_call, Some(true));
        assert_eq!(
            delta_tool_call
                .function
                .as_ref()
                .and_then(|function| function.arguments.as_deref()),
            Some("await tools.exec_command({cmd: \"true\"});")
        );
        let expected_custom_tool_delta = json!({
            "type": "response.custom_tool_call_input.delta",
            "delta": "await tools.exec_command({cmd: \"true\"});",
            "item_id": "ctc_7",
            "output_index": 7,
            "sequence_number": 0
        });
        assert_eq!(
            responses_stream_events_from_universal(&delta_chunk).unwrap(),
            vec![expected_custom_tool_delta.clone()]
        );

        adapter
            .stream_to_universal(expected_custom_tool_delta)
            .expect("emitted custom tool delta should satisfy strict parsing");
    }

    #[test]
    fn test_responses_stream_custom_tool_call_delta_rejects_missing_required_fields() {
        let adapter = ResponsesAdapter;
        let err = adapter
            .stream_to_universal(json!({
                "type": "response.custom_tool_call_input.delta",
                "delta": "malformed"
            }))
            .expect_err("malformed custom tool input delta should fail");

        assert!(matches!(err, TransformError::DeserializationFailed(_)));
        assert!(
            err.to_string()
                .contains("Responses custom tool call input delta event")
        );
    }

    #[test]
    fn test_responses_stream_from_universal_reasoning_only_is_not_metadata() {
        #[derive(Deserialize)]
        struct ReasoningDeltaEvent {
            #[serde(rename = "type")]
            event_type: String,
            delta: String,
        }

        let adapter = ResponsesAdapter;
        let chunk = UniversalStreamChunk::new(
            Some("resp_google".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(json!({
                    "role": "assistant",
                    "content": null,
                    "reasoning": [{
                        "content": "thinking before visible text"
                    }]
                })),
                finish_reason: None,
            }],
            None,
            Some(UniversalUsage {
                prompt_tokens: Some(1),
                completion_tokens: Some(2),
                completion_reasoning_tokens: Some(2),
                ..Default::default()
            }),
        );

        let event = adapter.stream_from_universal(&chunk).unwrap();
        let event: ReasoningDeltaEvent = serde_json::from_value(event).unwrap();
        assert_eq!(event.event_type, "response.reasoning_summary_text.delta");
        assert_eq!(event.delta, "thinking before visible text");
    }

    #[test]
    fn test_responses_stream_from_universal_mixed_reasoning_content_returns_single_event() {
        #[derive(Deserialize)]
        struct StreamEvent {
            #[serde(rename = "type")]
            event_type: String,
            delta: String,
        }

        let adapter = ResponsesAdapter;
        let chunk = UniversalStreamChunk::new(
            Some("resp_google".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(json!({
                    "role": "assistant",
                    "content": "{\"answer\":\"visible json\"}",
                    "reasoning": [{
                        "content": "thinking in the same candidate"
                    }]
                })),
                finish_reason: Some("stop".to_string()),
            }],
            None,
            Some(UniversalUsage {
                prompt_tokens: Some(1),
                completion_tokens: Some(4),
                completion_reasoning_tokens: Some(2),
                ..Default::default()
            }),
        );

        let event = adapter.stream_from_universal(&chunk).unwrap();
        let event: StreamEvent = serde_json::from_value(event).unwrap();
        assert_eq!(event.event_type, "response.reasoning_summary_text.delta");
        assert_eq!(event.delta, "thinking in the same candidate");
    }

    #[test]
    fn test_responses_stream_events_from_universal_mixed_reasoning_content_offsets_text_index() {
        #[derive(Deserialize)]
        struct StreamEvent {
            #[serde(rename = "type")]
            event_type: String,
            output_index: u32,
            delta: Option<String>,
        }

        let chunk = UniversalStreamChunk::new(
            Some("resp_google".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(json!({
                    "role": "assistant",
                    "content": "{\"answer\":\"visible json\"}",
                    "reasoning": [{
                        "content": "thinking in the same candidate"
                    }]
                })),
                finish_reason: Some("stop".to_string()),
            }],
            None,
            None,
        );

        let events = responses_stream_events_from_universal(&chunk).unwrap();
        let reasoning: StreamEvent = serde_json::from_value(events[0].clone()).unwrap();
        let text: StreamEvent = serde_json::from_value(events[1].clone()).unwrap();
        assert_eq!(
            reasoning.event_type,
            "response.reasoning_summary_text.delta"
        );
        assert_eq!(reasoning.output_index, 0);
        assert_eq!(
            reasoning.delta.as_deref(),
            Some("thinking in the same candidate")
        );
        assert_eq!(text.event_type, "response.output_text.delta");
        assert_eq!(text.output_index, 1);
        assert_eq!(text.delta.as_deref(), Some("{\"answer\":\"visible json\"}"));
    }

    #[test]
    fn test_responses_stream_from_universal_mixed_reasoning_and_tool_call_returns_single_event() {
        #[derive(Deserialize)]
        struct StreamEvent {
            #[serde(rename = "type")]
            event_type: String,
            delta: String,
        }

        let adapter = ResponsesAdapter;
        let chunk = UniversalStreamChunk::new(
            Some("resp_google".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(json!({
                    "role": "assistant",
                    "content": "",
                    "reasoning": [{
                        "content": "thinking before the tool"
                    }],
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_response_123_0",
                        "type": "function",
                        "function": {
                            "name": "lookup_creator",
                            "arguments": "{\"query\":\"microphone comparison\"}"
                        }
                    }]
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let event = adapter.stream_from_universal(&chunk).unwrap();
        let event: StreamEvent = serde_json::from_value(event).unwrap();
        assert_eq!(event.event_type, "response.reasoning_summary_text.delta");
        assert_eq!(event.delta, "thinking before the tool");
    }

    #[test]
    fn test_responses_stream_events_from_universal_mixed_reasoning_tool_offsets_tool_index() {
        #[derive(Deserialize)]
        struct StreamEvent {
            #[serde(rename = "type")]
            event_type: String,
            output_index: u32,
            delta: Option<String>,
        }

        let chunk = UniversalStreamChunk::new(
            Some("resp_google".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(json!({
                    "role": "assistant",
                    "content": "",
                    "reasoning": [{
                        "content": "thinking before the tool"
                    }],
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_response_123_0",
                        "type": "function",
                        "function": {
                            "name": "lookup_creator",
                            "arguments": "{\"query\":\"microphone comparison\"}"
                        }
                    }]
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let events = responses_stream_events_from_universal(&chunk).unwrap();
        let reasoning: StreamEvent = serde_json::from_value(events[0].clone()).unwrap();
        let tool_start: StreamEvent = serde_json::from_value(events[1].clone()).unwrap();
        let tool_args: StreamEvent = serde_json::from_value(events[2].clone()).unwrap();
        assert_eq!(
            reasoning.event_type,
            "response.reasoning_summary_text.delta"
        );
        assert_eq!(reasoning.output_index, 0);
        assert_eq!(tool_start.event_type, "response.output_item.added");
        assert_eq!(tool_start.output_index, 1);
        assert_eq!(
            tool_args.event_type,
            "response.function_call_arguments.delta"
        );
        assert_eq!(tool_args.output_index, 1);
        assert_eq!(
            tool_args.delta.as_deref(),
            Some("{\"query\":\"microphone comparison\"}")
        );
    }

    #[test]
    fn test_responses_stream_events_from_universal_reasoning_text_and_tool_use_distinct_indexes() {
        #[derive(Deserialize)]
        struct StreamEvent {
            #[serde(rename = "type")]
            event_type: String,
            output_index: u32,
            delta: Option<String>,
        }

        let chunk = UniversalStreamChunk::new(
            Some("resp_google".to_string()),
            Some("gemini-2.5-flash".to_string()),
            vec![UniversalStreamChoice {
                index: 0,
                delta: Some(json!({
                    "role": "assistant",
                    "content": "{\"answer\":\"visible json\"}",
                    "reasoning": [{
                        "content": "thinking before text and tool"
                    }],
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_response_123_0",
                        "type": "function",
                        "function": {
                            "name": "lookup_creator",
                            "arguments": "{\"query\":\"microphone comparison\"}"
                        }
                    }]
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let events = responses_stream_events_from_universal(&chunk).unwrap();
        let reasoning: StreamEvent = serde_json::from_value(events[0].clone()).unwrap();
        let text: StreamEvent = serde_json::from_value(events[1].clone()).unwrap();
        let tool_start: StreamEvent = serde_json::from_value(events[2].clone()).unwrap();
        let tool_args: StreamEvent = serde_json::from_value(events[3].clone()).unwrap();

        assert_eq!(
            reasoning.event_type,
            "response.reasoning_summary_text.delta"
        );
        assert_eq!(reasoning.output_index, 0);
        assert_eq!(text.event_type, "response.output_text.delta");
        assert_eq!(text.output_index, 1);
        assert_eq!(tool_start.event_type, "response.output_item.added");
        assert_eq!(tool_start.output_index, 2);
        assert_eq!(
            tool_args.event_type,
            "response.function_call_arguments.delta"
        );
        assert_eq!(tool_args.output_index, 2);
        assert_eq!(
            tool_args.delta.as_deref(),
            Some("{\"query\":\"microphone comparison\"}")
        );
    }

    #[test]
    fn test_responses_stream_events_from_universal_tool_only_preserves_output_index() {
        #[derive(Deserialize)]
        struct StreamEvent {
            #[serde(rename = "type")]
            event_type: String,
            output_index: u32,
            delta: Option<String>,
        }

        let chunk = UniversalStreamChunk::new(
            None,
            None,
            vec![UniversalStreamChoice {
                index: 2,
                delta: Some(json!({
                    "tool_calls": [{
                        "index": 2,
                        "id": "call_response_456_2",
                        "type": "function",
                        "function": {
                            "name": "lookup_creator",
                            "arguments": "{\"query\":\"studio lights\"}"
                        }
                    }]
                })),
                finish_reason: None,
            }],
            None,
            None,
        );

        let events = responses_stream_events_from_universal(&chunk).unwrap();
        let tool_start: StreamEvent = serde_json::from_value(events[0].clone()).unwrap();
        let tool_args: StreamEvent = serde_json::from_value(events[1].clone()).unwrap();

        assert_eq!(tool_start.event_type, "response.output_item.added");
        assert_eq!(tool_start.output_index, 2);
        assert_eq!(
            tool_args.event_type,
            "response.function_call_arguments.delta"
        );
        assert_eq!(tool_args.output_index, 2);
        assert_eq!(
            tool_args.delta.as_deref(),
            Some("{\"query\":\"studio lights\"}")
        );
    }
}
