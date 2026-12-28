//! Gemini Decisions adapter. Native requests use keyed questions over shared content.

use super::decisions_generated as native;
use crate::capabilities::ProviderFormat;
use crate::processing::adapters::{
    DecisionAdapter, DecisionRequestQuestions, SkippedDecisionQuestion, parse_payload,
    serialize_payload,
};
use crate::processing::transform::TransformError;
use crate::serde_json::{self, Value};
use crate::universal::message::{AudioFormat, TextContentPart, UserContent, UserContentPart};
use crate::universal::response::{InputTokenDetails, ModalityTokenCount, TokenModality};
use crate::universal::*;
use bytes::Bytes;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

pub struct GoogleDecisionsAdapter;

fn unsupported(field: &str) -> TransformError {
    TransformError::ToUniversalFailed(format!(
        "Unsupported mapping for Gemini Decisions: {field} has no universal equivalent"
    ))
}

fn invalid(reason: &str) -> TransformError {
    TransformError::ToUniversalFailed(format!("Invalid Gemini Decisions payload: {reason}"))
}

fn text_part(text: String) -> UserContentPart {
    UserContentPart::Text(TextContentPart {
        text,
        encrypted_content: None,
        cache_control: None,
        provider_options: None,
    })
}

fn instructions_to_universal(
    value: native::QuestionInstructions,
) -> Result<UserContent, TransformError> {
    let blocks = match value {
        native::QuestionInstructions::String(text) => return Ok(UserContent::String(text)),
        native::QuestionInstructions::TextContent(text) => vec![text],
        native::QuestionInstructions::Array(text) => text,
    };
    if blocks.is_empty() {
        return Err(invalid("instructions must not be empty"));
    }
    blocks
        .into_iter()
        .map(|block| {
            if !block.annotations.is_empty() {
                return Err(unsupported("text annotations"));
            }
            Ok(text_part(block.text))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(UserContent::Array)
}

fn media_value(
    data: Option<String>,
    uri: Option<String>,
    mime: &str,
) -> Result<Value, TransformError> {
    match (data, uri) {
        (Some(data), None) => Ok(Value::String(format!("data:{mime};base64,{data}"))),
        (None, Some(uri)) => {
            if !uri.starts_with("https://") && !uri.starts_with("http://") {
                return Err(unsupported("provider-managed media URI"));
            }
            let url = url::Url::parse(&uri).map_err(|_| invalid("invalid media URI"))?;
            if url.host_str() == Some("generativelanguage.googleapis.com")
                && url.path().contains("/files/")
            {
                return Err(unsupported("provider-managed media URI"));
            }
            Ok(Value::String(uri))
        }
        (Some(_), Some(_)) | (None, None) => {
            Err(invalid("media requires exactly one of data or uri"))
        }
    }
}

fn input_part_to_universal(part: native::InputContent) -> Result<UserContentPart, TransformError> {
    Ok(match part {
        native::InputContent::Text { text, annotations } => {
            if !annotations.is_empty() {
                return Err(unsupported("text annotations"));
            }
            text_part(text)
        }
        native::InputContent::Image {
            data,
            uri,
            mime_type,
            resolution,
        } => {
            if resolution.is_some() {
                return Err(unsupported("image resolution"));
            }
            let mime = mime_type.ok_or_else(|| unsupported("image without mime_type"))?;
            UserContentPart::Image {
                image: media_value(data, uri, &mime)?,
                media_type: Some(mime),
                provider_options: None,
            }
        }
        native::InputContent::Document {
            data,
            uri,
            mime_type,
            resolution,
            processing,
        } => {
            if resolution.is_some() || processing.is_some() {
                return Err(unsupported("document resolution or processing"));
            }
            let mime = mime_type.ok_or_else(|| unsupported("document without mime_type"))?;
            UserContentPart::File {
                data: media_value(data, uri, &mime)?,
                media_type: mime,
                filename: None,
                provider_options: None,
            }
        }
        native::InputContent::Audio {
            data,
            uri,
            mime_type,
            channels,
            sample_rate,
            processing,
        } => {
            if uri.is_some() || channels.is_some() || sample_rate.is_some() || processing.is_some()
            {
                return Err(unsupported(
                    "audio URI, channels, sample_rate, or processing",
                ));
            }
            let format = match mime_type.as_deref() {
                Some("audio/mp3") => AudioFormat::Mp3,
                Some("audio/wav") => AudioFormat::Wav,
                Some(_) | None => {
                    return Err(unsupported(
                        "audio MIME type other than audio/mp3 or audio/wav",
                    ));
                }
            };
            UserContentPart::Audio {
                data: data.ok_or_else(|| invalid("audio data is required"))?,
                format,
            }
        }
        native::InputContent::Video { .. } => return Err(unsupported("video input")),
    })
}

fn request_to_universal(
    request: native::DecisionRequest,
) -> Result<UniversalDecisionRequest, TransformError> {
    if request.model.is_empty() || request.questions.is_empty() {
        return Err(invalid("model and questions must not be empty"));
    }
    let content = match request.input {
        native::DecisionRequestInput::String(text) => UserContent::String(text),
        native::DecisionRequestInput::InputContent(part) => {
            UserContent::Array(vec![input_part_to_universal(part)?])
        }
        native::DecisionRequestInput::Array(parts) => {
            if parts.is_empty() {
                return Err(invalid("input must not be empty"));
            }
            UserContent::Array(
                parts
                    .into_iter()
                    .map(input_part_to_universal)
                    .collect::<Result<_, _>>()?,
            )
        }
    };
    Ok(UniversalDecisionRequest {
        model: Some(request.model),
        input: DecisionInput::Content(content),
        questions: request
            .questions
            .into_iter()
            .map(|(name, question)| GoogleDecisionsAdapter::convert_question(name, question))
            .collect::<Result<_, _>>()?,
        params: Default::default(),
    })
}

impl GoogleDecisionsAdapter {
    fn convert_question(
        name: String,
        question: native::Question,
    ) -> Result<DecisionQuestion, TransformError> {
        if name.is_empty() {
            return Err(invalid("question names must not be empty"));
        }
        let (instructions, kind) = match question {
            native::Question::Noul {
                instructions,
                criteria,
            } => {
                if criteria
                    .is_some_and(|c| c.true_description.is_some() || c.false_description.is_some())
                {
                    return Err(unsupported(
                        "noul true_description/false_description criteria",
                    ));
                }
                (instructions, DecisionQuestionKind::Predicate)
            }
            native::Question::Choice {
                instructions,
                criteria,
            } => {
                if !(2..=255).contains(&criteria.len()) {
                    return Err(invalid("choice requires 2 to 255 options"));
                }
                if criteria.keys().any(|key| {
                    key.is_empty() || key.trim() != key || key.chars().any(char::is_control)
                }) {
                    return Err(invalid(
                        "choice IDs must be nonempty without control characters or surrounding whitespace",
                    ));
                }
                let choices = criteria
                    .into_iter()
                    .map(|(value, description)| DecisionChoice {
                        value: DecisionValue::String(value),
                        description: Some(description),
                    })
                    .collect();
                (instructions, DecisionQuestionKind::Choice { choices })
            }
            native::Question::Score {
                instructions,
                criteria,
            } => {
                if !(2..=255).contains(&criteria.len()) || criteria.iter().any(String::is_empty) {
                    return Err(invalid("score requires 2 to 255 nonempty levels"));
                }
                let levels = criteria
                    .into_iter()
                    .map(|label| DecisionScoreLevel {
                        label,
                        description: None,
                    })
                    .collect();
                (instructions, DecisionQuestionKind::Score { levels })
            }
        };
        Ok(DecisionQuestion {
            name: Some(name),
            instructions: instructions_to_universal(instructions)?,
            kind,
        })
    }
}

fn instructions_from_universal(
    content: UserContent,
) -> Result<native::QuestionInstructions, TransformError> {
    match content {
        UserContent::String(text) => Ok(native::QuestionInstructions::String(text)),
        UserContent::Array(parts) => {
            if parts.is_empty() {
                return Err(invalid("instructions must not be empty"));
            }
            parts
                .into_iter()
                .map(|part| match part {
                    UserContentPart::Text(text) => {
                        if text.encrypted_content.is_some()
                            || text.cache_control.is_some()
                            || text.provider_options.is_some()
                        {
                            return Err(unsupported("instruction text metadata"));
                        }
                        Ok(native::TextContent {
                            text: text.text,
                            annotations: vec![],
                            type_: native::TextContentType::Text,
                        })
                    }
                    UserContentPart::Image { .. }
                    | UserContentPart::Audio { .. }
                    | UserContentPart::File { .. } => Err(unsupported("non-text instructions")),
                })
                .collect::<Result<_, _>>()
                .map(native::QuestionInstructions::Array)
        }
    }
}

fn input_part_from_universal(
    part: UserContentPart,
) -> Result<native::InputContent, TransformError> {
    // Use the existing media parser to distinguish inline bytes from remote URLs.
    let media =
        |value: Value, mime: &str| -> Result<(Option<String>, Option<String>), TransformError> {
            let Value::String(value) = value else {
                return Err(unsupported("non-string media"));
            };
            if value.starts_with("http://") || value.starts_with("https://") {
                return Ok((None, Some(value)));
            }
            if let Some(block) = crate::util::media::parse_base64_data_url(&value) {
                if block.media_type != mime {
                    return Err(invalid("media MIME type differs from data URL"));
                }
                return Ok((Some(block.data), None));
            }
            if value.starts_with("data:") {
                return Err(invalid("invalid media data URL"));
            }
            Ok((Some(value), None))
        };
    Ok(match part {
        UserContentPart::Text(text) => {
            if text.encrypted_content.is_some()
                || text.cache_control.is_some()
                || text.provider_options.is_some()
            {
                return Err(unsupported("input text metadata"));
            }
            native::InputContent::Text {
                text: text.text,
                annotations: vec![],
            }
        }
        UserContentPart::Image {
            image,
            media_type,
            provider_options,
        } => {
            if provider_options.is_some() {
                return Err(unsupported("image provider_options"));
            }
            let mime = media_type.ok_or_else(|| unsupported("image without media_type"))?;
            let (data, uri) = media(image, &mime)?;
            native::InputContent::Image {
                data,
                uri,
                mime_type: Some(mime),
                resolution: None,
            }
        }
        UserContentPart::File {
            data,
            filename,
            media_type,
            provider_options,
        } => {
            if filename.is_some() || provider_options.is_some() || media_type != "application/pdf" {
                return Err(unsupported("file metadata or non-PDF file"));
            }
            let (data, uri) = media(data, &media_type)?;
            native::InputContent::Document {
                data,
                uri,
                mime_type: Some(media_type),
                resolution: None,
                processing: None,
            }
        }
        UserContentPart::Audio { data, format } => native::InputContent::Audio {
            data: Some(data),
            uri: None,
            mime_type: Some(
                match format {
                    AudioFormat::Mp3 => "audio/mp3",
                    AudioFormat::Wav => "audio/wav",
                }
                .into(),
            ),
            channels: None,
            sample_rate: None,
            processing: None,
        },
    })
}

impl DecisionAdapter for GoogleDecisionsAdapter {
    fn format(&self) -> ProviderFormat {
        ProviderFormat::GoogleDecisions
    }

    fn validate_request(&self, payload: Value) -> Result<(), TransformError> {
        // Native-only fields remain valid for same-format passthrough.
        parse_payload::<native::DecisionRequest>(payload).map(drop)
    }
    fn validate_response(&self, payload: Value) -> Result<(), TransformError> {
        let response: native::DecisionResponse = parse_payload(payload)?;
        if response.answers.is_empty()
            && response
                .prompt_feedback
                .as_ref()
                .and_then(|feedback| feedback.block_reason)
                .is_none()
        {
            return Err(invalid("empty answers require blocked prompt_feedback"));
        }
        Ok(())
    }

    fn request_questions(
        &self,
        payload: Value,
    ) -> Result<DecisionRequestQuestions, TransformError> {
        #[derive(Deserialize)]
        struct QuestionRequest {
            questions: IndexMap<String, Value>,
        }
        #[derive(Deserialize)]
        struct QuestionHeader {
            #[serde(rename = "type")]
            question_type: String,
        }
        let request: QuestionRequest = parse_payload(payload)?;
        if request.questions.is_empty() || request.questions.contains_key("") {
            return Err(invalid("questions and their names must not be empty"));
        }
        let mut result = DecisionRequestQuestions::default();
        for (index, (name, payload)) in request.questions.into_iter().enumerate() {
            let header: QuestionHeader = parse_payload(payload.clone())?;
            let question = parse_payload::<native::Question>(payload).and_then(|mut question| {
                // Criteria guide the native model but do not change the answer type.
                if let native::Question::Noul { criteria, .. } = &mut question {
                    *criteria = None;
                }
                Self::convert_question(name.clone(), question)
            });
            match question {
                Ok(question) => result.questions.push(question),
                Err(error) => result.skipped.push(SkippedDecisionQuestion {
                    index,
                    name: Some(name),
                    question_type: header.question_type,
                    reason: error.to_string(),
                }),
            }
        }
        Ok(result)
    }

    fn request_to_universal(
        &self,
        payload: Value,
    ) -> Result<UniversalDecisionRequest, TransformError> {
        request_to_universal(parse_payload(payload)?)
    }
    fn request_from_universal(
        &self,
        request: UniversalDecisionRequest,
    ) -> Result<Bytes, TransformError> {
        if request.params.prompt_cache_key.is_some()
            || request.params.extras.typesafe.is_some()
            || request.params.extras.decisions.is_some()
        {
            return Err(unsupported("decision params"));
        }
        let input = match request.input {
            DecisionInput::Content(UserContent::String(text)) => {
                native::DecisionRequestInput::String(text)
            }
            DecisionInput::Content(UserContent::Array(parts)) => {
                native::DecisionRequestInput::Array(
                    parts
                        .into_iter()
                        .map(input_part_from_universal)
                        .collect::<Result<_, _>>()?,
                )
            }
            DecisionInput::Messages(_) => return Err(unsupported("conversation input")),
        };
        let mut questions = IndexMap::new();
        for question in request.questions {
            let name = question
                .name
                .ok_or_else(|| unsupported("unnamed question"))?;
            let instructions = instructions_from_universal(question.instructions)?;
            let question = match question.kind {
                DecisionQuestionKind::Predicate => native::Question::Noul {
                    instructions,
                    criteria: None,
                },
                DecisionQuestionKind::Choice { choices } => {
                    let mut criteria = IndexMap::new();
                    for choice in choices {
                        let DecisionValue::String(value) = choice.value else {
                            return Err(unsupported("boolean choice values"));
                        };
                        if criteria
                            .insert(value, choice.description.unwrap_or_default())
                            .is_some()
                        {
                            return Err(invalid("duplicate choice IDs"));
                        }
                    }
                    native::Question::Choice {
                        instructions,
                        criteria,
                    }
                }
                DecisionQuestionKind::Score { levels } => {
                    if levels.iter().any(|level| {
                        level
                            .description
                            .as_ref()
                            .is_some_and(|description| description != &level.label)
                    }) {
                        return Err(unsupported("separate score labels and descriptions"));
                    }
                    native::Question::Score {
                        instructions,
                        criteria: levels.into_iter().map(|level| level.label).collect(),
                    }
                }
            };
            if questions.insert(name, question).is_some() {
                return Err(invalid("duplicate question names"));
            }
        }
        let request = native::DecisionRequest {
            model: request.model.ok_or_else(|| invalid("model is required"))?,
            input,
            questions,
        };
        request_to_universal(request.clone())?;
        serialize_payload(&request)
    }

    fn response_to_universal_projected(
        &self,
        mut payload: Value,
        projection: &DecisionRequestQuestions,
    ) -> Result<UniversalDecisionResponse, TransformError> {
        if !projection.skipped.is_empty() {
            // Remove only skipped answers before the generated answer enum is parsed.
            #[derive(Deserialize, Serialize)]
            struct ResponseEnvelope {
                #[serde(default)]
                answers: IndexMap<String, Value>,
                #[serde(flatten)]
                metadata: Value,
            }
            let mut response: ResponseEnvelope = parse_payload(payload)?;
            for name in projection.skipped.iter().filter_map(|q| q.name.as_ref()) {
                response.answers.swap_remove(name);
            }
            payload = serde_json::to_value(response)
                .map_err(|error| TransformError::SerializationFailed(error.to_string()))?;
        }
        self.response_to_universal(payload, &projection.questions)
    }

    fn response_to_universal(
        &self,
        payload: Value,
        questions: &[DecisionQuestion],
    ) -> Result<UniversalDecisionResponse, TransformError> {
        let response: native::DecisionResponse = parse_payload(payload)?;
        if let Some(feedback) = response.prompt_feedback
            && (feedback.block_reason.is_some() || feedback.block_reason_message.is_some())
        {
            return Err(unsupported(&format!(
                "prompt_feedback ({:?}: {:?})",
                feedback.block_reason, feedback.block_reason_message
            )));
        }
        if response.answers.len() != questions.len() {
            return Err(invalid(
                "response must contain exactly one answer per question",
            ));
        }
        let mut answers = response.answers;
        let answers = questions
            .iter()
            .map(|question| {
                let name = question
                    .name
                    .as_ref()
                    .ok_or_else(|| unsupported("unnamed question"))?;
                let result = match answers
                    .shift_remove(name)
                    .ok_or_else(|| invalid("missing or duplicate question answer"))?
                {
                    native::Answer::Noul { noul, confidence } => {
                        // Confidence is derived from noul; verify it before removing this redundancy.
                        if !(0.01..=0.99).contains(&noul)
                            || (confidence - noul.max(1.0 - noul)).abs() > 0.000001
                        {
                            return Err(invalid("noul confidence must equal max(noul, 1 - noul)"));
                        }
                        DecisionResult::Predicate { probability: noul }
                    }
                    native::Answer::Choice {
                        choice,
                        confidence,
                        probabilities,
                    } => DecisionResult::Choice {
                        choice: DecisionValue::String(choice),
                        confidence: Some(confidence),
                        probabilities: probabilities
                            .into_iter()
                            .map(|(value, probability)| DecisionChoiceProbability {
                                value: DecisionValue::String(value),
                                probability,
                            })
                            .collect(),
                    },
                    native::Answer::Score {
                        score,
                        confidence,
                        probabilities,
                        mut legend,
                    } => {
                        if legend.len() != probabilities.len() {
                            return Err(invalid("score legend must match level probabilities"));
                        }
                        DecisionResult::Score {
                            score,
                            confidence: Some(confidence),
                            probabilities: probabilities
                                .into_iter()
                                .map(|(level, probability)| {
                                    let label = legend.shift_remove(&level).ok_or_else(|| {
                                        invalid("score legend is missing a level")
                                    })?;
                                    Ok(DecisionLevelProbability {
                                        level: level.parse().map_err(|_| {
                                            invalid("score level must be a zero-based integer")
                                        })?,
                                        label: Some(label),
                                        probability,
                                    })
                                })
                                .collect::<Result<_, TransformError>>()?,
                        }
                    }
                };
                Ok(DecisionAnswer {
                    name: Some(name.clone()),
                    result,
                })
            })
            .collect::<Result<_, TransformError>>()?;
        if response.usage.as_ref().is_some_and(|usage| {
            usage.initial_input_tokens.is_some() || !usage.grounding_tool_count.is_empty()
        }) {
            return Err(unsupported(
                "usage initial_input_tokens or grounding_tool_count",
            ));
        }
        let usage = response.usage.map(usage_to_universal);
        crate::processing::decisions::validate_decision_response(
            UniversalDecisionResponse {
                model: None,
                answers,
                usage,
            },
            questions,
        )
    }
    fn response_from_universal(
        &self,
        _response: UniversalDecisionResponse,
    ) -> Result<Bytes, TransformError> {
        Err(TransformError::UnsupportedTargetFormat(
            ProviderFormat::GoogleDecisions,
        ))
    }
}

pub(crate) fn usage_to_universal(usage: native::Usage) -> UniversalUsage {
    let input_details = InputTokenDetails {
        content_by_modality: modality_counts(usage.input_tokens_by_modality),
        cached: if usage.total_cached_tokens.is_some()
            || !usage.cached_tokens_by_modality.is_empty()
        {
            Some(crate::universal::response::TokenBreakdown {
                total_tokens: usage.total_cached_tokens,
                by_modality: modality_counts(usage.cached_tokens_by_modality),
            })
        } else {
            None
        },
        tool_prompt: if usage.total_tool_use_tokens.is_some()
            || !usage.tool_use_tokens_by_modality.is_empty()
        {
            Some(crate::universal::response::TokenBreakdown {
                total_tokens: usage.total_tool_use_tokens,
                by_modality: modality_counts(usage.tool_use_tokens_by_modality),
            })
        } else {
            None
        },
        cache_creation: None,
    };
    let output_details = crate::universal::response::OutputTokenDetails {
        content_by_modality: modality_counts(usage.output_tokens_by_modality),
        reasoning: usage.total_thought_tokens.map(|total| {
            crate::universal::response::TokenBreakdown {
                total_tokens: Some(total),
                by_modality: None,
            }
        }),
    };
    UniversalUsage {
        prompt_tokens: usage.total_input_tokens,
        completion_tokens: usage.total_output_tokens,
        total_tokens: usage.total_tokens,
        prompt_cached_tokens: usage.total_cached_tokens,
        completion_reasoning_tokens: usage.total_thought_tokens,
        input_details: (input_details != InputTokenDetails::default()).then_some(input_details),
        output_details: (output_details
            != crate::universal::response::OutputTokenDetails::default())
        .then_some(output_details),
        ..Default::default()
    }
}

fn modality_counts(entries: Vec<native::ModalityTokens>) -> Option<Vec<ModalityTokenCount>> {
    if entries.is_empty() {
        return None;
    }
    Some(
        entries
            .into_iter()
            .map(|entry| ModalityTokenCount {
                modality: entry.modality.map(|modality| match modality {
                    native::ModalityTokensModality::Text => TokenModality::Text,
                    native::ModalityTokensModality::Image => TokenModality::Image,
                    native::ModalityTokensModality::Audio => TokenModality::Audio,
                    native::ModalityTokensModality::Video => TokenModality::Video,
                    native::ModalityTokensModality::Document => TokenModality::Document,
                }),
                token_count: entry.tokens,
            })
            .collect(),
    )
}
