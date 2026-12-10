/*!
OpenAI Decisions adapter for decision request and response transformation.
*/

use super::decisions::{answer_to_resource, question_from_param};
use super::decisions_generated::{
    AnswerResource, DecisionRequest, DecisionResponse, QuestionParam, ResponseUsageResource,
};
use crate::capabilities::ProviderFormat;
use crate::processing::adapters::{
    DecisionAdapter, DecisionRequestQuestions, SkippedDecisionQuestion, parse_payload,
    serialize_payload,
};
use crate::processing::transform::{TransformError, parse_json_value};
use crate::serde_json::Value;
use crate::universal::convert::TryFromLLM;
use crate::universal::{DecisionQuestion, UniversalDecisionRequest, UniversalDecisionResponse};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

/// Adapter for the OpenAI Decisions API.
pub struct DecisionsAdapter;

/// Parse an OpenAI Decisions response body.
pub fn parse_decision_response(body: &[u8]) -> Result<DecisionResponse, TransformError> {
    parse_payload(parse_json_value(body)?)
}

impl DecisionAdapter for DecisionsAdapter {
    fn format(&self) -> ProviderFormat {
        ProviderFormat::Decisions
    }

    fn validate_request(&self, payload: Value) -> Result<(), TransformError> {
        parse_payload::<DecisionRequest>(payload).map(drop)
    }

    fn validate_response(&self, payload: Value) -> Result<(), TransformError> {
        parse_payload::<DecisionResponse>(payload).map(drop)
    }

    fn request_questions(
        &self,
        payload: Value,
    ) -> Result<DecisionRequestQuestions, TransformError> {
        #[derive(Deserialize)]
        struct QuestionRequest {
            questions: Vec<Value>,
        }
        #[derive(Deserialize)]
        struct QuestionHeader {
            #[serde(rename = "type")]
            question_type: String,
            name: Option<String>,
        }
        let request: QuestionRequest = parse_payload(payload)?;
        let mut result = DecisionRequestQuestions::default();
        for (index, payload) in request.questions.into_iter().enumerate() {
            let header: QuestionHeader = parse_payload(payload.clone())?;
            let question = parse_payload::<QuestionParam>(payload).and_then(|question| {
                question_from_param(question, index)
                    .map_err(|error| TransformError::ToUniversalFailed(error.to_string()))
            });
            match question {
                Ok(question) => result.questions.push(question),
                Err(error) => result.skipped.push(SkippedDecisionQuestion {
                    index,
                    name: header.name,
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
        let request: DecisionRequest = parse_payload(payload)?;
        <UniversalDecisionRequest as TryFromLLM<_>>::try_from(request)
            .map_err(|error| TransformError::ToUniversalFailed(error.to_string()))
    }

    fn request_from_universal(
        &self,
        request: UniversalDecisionRequest,
    ) -> Result<Bytes, TransformError> {
        let request: DecisionRequest = TryFromLLM::try_from(request)?;
        serialize_payload(&request)
    }

    fn response_to_universal(
        &self,
        payload: Value,
        questions: &[DecisionQuestion],
    ) -> Result<UniversalDecisionResponse, TransformError> {
        let response: DecisionResponse = parse_payload(payload)?;
        <UniversalDecisionResponse as TryFromLLM<_>>::try_from(response)
            .map_err(|error| TransformError::ToUniversalFailed(error.to_string()))
            .and_then(|response| {
                crate::processing::decisions::validate_decision_response(response, questions)
            })
    }

    fn response_to_universal_projected(
        &self,
        payload: Value,
        projection: &DecisionRequestQuestions,
    ) -> Result<UniversalDecisionResponse, TransformError> {
        // Retain positional information until after selection: names are optional
        // and cannot identify which unnamed answer belongs to a retained question.
        #[derive(Deserialize)]
        struct ResponseEnvelope {
            model: String,
            usage: ResponseUsageResource,
            answers: Vec<Value>,
        }
        let response: ResponseEnvelope = parse_payload(payload)?;
        if response.answers.len() != projection.questions.len() + projection.skipped.len() {
            return Err(TransformError::ToUniversalFailed(
                "decision response must contain one answer per original question".into(),
            ));
        }
        let mut skipped = projection.skipped.iter().peekable();
        let answers = response
            .answers
            .into_iter()
            .enumerate()
            .filter(|(index, _)| {
                if skipped
                    .peek()
                    .is_some_and(|question| question.index == *index)
                {
                    skipped.next();
                    false
                } else {
                    true
                }
            })
            .map(|(_, payload)| parse_payload::<AnswerResource>(payload))
            .collect::<Result<_, _>>()?;
        let response = <UniversalDecisionResponse as TryFromLLM<_>>::try_from(DecisionResponse {
            model: response.model,
            usage: response.usage,
            answers,
        })
        .map_err(|error| TransformError::ToUniversalFailed(error.to_string()))?;
        crate::processing::decisions::validate_decision_response(response, &projection.questions)
    }

    fn response_from_universal(
        &self,
        response: UniversalDecisionResponse,
    ) -> Result<Bytes, TransformError> {
        // OpenAI requires usage, but other decision providers may not report it.
        // In cross-provider responses, omit unknown usage rather than invent counts
        // or discard answers. Native OpenAI validation remains strict.
        if response.usage.is_none() {
            #[derive(Serialize)]
            struct ResponseWithoutUsage {
                model: String,
                answers: Vec<AnswerResource>,
            }
            return serialize_payload(&ResponseWithoutUsage {
                model: response.model.ok_or_else(|| {
                    crate::error::ConvertError::MissingRequiredField {
                        field: "model".into(),
                    }
                })?,
                answers: response
                    .answers
                    .into_iter()
                    .map(answer_to_resource)
                    .collect(),
            });
        }
        let response: DecisionResponse = TryFromLLM::try_from(response)?;
        serialize_payload(&response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serde_json::{self, json};

    #[test]
    fn extracts_questions_independently_of_input_and_reports_skips() {
        let payload = json!({
            "input":{"document":"native content"}, "images":["image"], "mode":"fast",
            "questions":[
                {"type":"predicate","instructions":"Before?"},
                {"type":"datetime","name":"unsupported","instructions":"When?"},
                {"type":"choice","name":"grade","instructions":"Grade?","choices":[{"value":true},{"value":false,"description":"No"}]},
                {"type":"score","name":"invalid","instructions":"Missing levels."}
            ]
        });
        assert!(
            DecisionsAdapter
                .request_to_universal(payload.clone())
                .is_err()
        );
        let result = DecisionsAdapter.request_questions(payload).unwrap();
        assert_eq!(
            result
                .questions
                .iter()
                .map(|question| question.name.as_deref())
                .collect::<Vec<_>>(),
            [None, Some("grade")]
        );
        assert_eq!(
            serde_json::to_value(&result.questions[1]).unwrap(),
            json!({
                "type":"choice","name":"grade","instructions":"Grade?",
                "choices":[{"value":true},{"value":false,"description":"No"}]
            })
        );
        assert_eq!(result.skipped.len(), 2);
        assert_eq!(result.skipped[0].index, 1);
        assert_eq!(result.skipped[0].name.as_deref(), Some("unsupported"));
        assert_eq!(result.skipped[0].question_type, "datetime");
        assert_eq!(result.skipped[1].index, 3);
        assert_eq!(result.skipped[1].name.as_deref(), Some("invalid"));
        assert!(result.skipped[1].reason.contains("levels"));
        for malformed in [
            json!({}),
            json!({"questions":[{}]}),
            json!({"questions":[{"type":3}]}),
        ] {
            assert!(DecisionsAdapter.request_questions(malformed).is_err());
        }
    }

    fn response_payload(answers: Value) -> Value {
        json!({
            "model":"decision-model",
            "answers":answers,
            "usage":{
                "input_tokens":10,"output_tokens":2,"total_tokens":12,
                "input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0},
                "output_tokens_details":{"reasoning_tokens":0}
            }
        })
    }

    #[test]
    fn projects_answers_before_parsing_and_preserves_unnamed_positions() {
        let projection = DecisionsAdapter
            .request_questions(json!({"questions":[
                {"type":"datetime","instructions":"When?"},
                {"type":"predicate","instructions":"Before?"},
                {"type":"score","instructions":"Missing levels"},
                {"type":"predicate","instructions":"After?"}
            ]}))
            .unwrap();
        let payload = response_payload(json!([
            {"type":"datetime","value":"2026-12-04"},
            {"type":"predicate","name":null,"probability":0.2},
            {"type":"score","score":"unparsed"},
            {"type":"predicate","name":null,"probability":0.8}
        ]));
        let response = DecisionsAdapter
            .response_to_universal_projected(payload.clone(), &projection)
            .unwrap();
        assert_eq!(
            serde_json::to_value(&response.answers).unwrap(),
            json!([
                {"type":"predicate","probability":0.2},
                {"type":"predicate","probability":0.8}
            ])
        );
        assert_eq!(response.model.as_deref(), Some("decision-model"));
        assert!(response.usage.is_some());
        assert!(
            DecisionsAdapter
                .response_to_universal(payload, &projection.questions)
                .is_err()
        );
        // A skipped question's refusal is parseable, but still must be omitted.
        let response = DecisionsAdapter
            .response_to_universal_projected(
                response_payload(json!([
                    {"type":"refusal"},
                    {"type":"predicate","probability":0.2},
                    {"type":"refusal"},
                    {"type":"predicate","probability":0.8}
                ])),
                &projection,
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(response.answers).unwrap(),
            json!([
                {"type":"predicate","probability":0.2},
                {"type":"predicate","probability":0.8}
            ])
        );
    }

    #[test]
    fn projected_answers_still_require_valid_selected_answers_and_original_count() {
        let projection = DecisionsAdapter
            .request_questions(json!({"questions":[
                {"type":"datetime","instructions":"When?"},
                {"type":"predicate","name":"kept","instructions":"Before?"}
            ]}))
            .unwrap();
        for (answer, expected) in [
            (json!({"type":"datetime","name":"kept"}), "unknown variant"),
            (json!({"type":"predicate","name":"kept"}), "probability"),
            (
                json!({"type":"predicate","name":"kept","probability":2}),
                "between zero and one",
            ),
            (
                json!({"type":"predicate","name":"wrong","probability":0.5}),
                "names",
            ),
            (
                json!({"type":"score","name":"kept","score":0,"probabilities":[]}),
                "type",
            ),
        ] {
            let error = DecisionsAdapter
                .response_to_universal_projected(
                    response_payload(json!([{"type":"datetime"}, answer])),
                    &projection,
                )
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        for answers in [
            json!([]),
            json!([{"type":"datetime"}]),
            json!([{"type":"datetime"}, {"type":"refusal","name":"kept"}, {"type":"refusal"}]),
        ] {
            let error = DecisionsAdapter
                .response_to_universal_projected(response_payload(answers), &projection)
                .unwrap_err();
            assert!(error.to_string().contains("original question"), "{error}");
        }
    }

    #[test]
    fn projects_empty_and_complete_question_sets() {
        for (questions, answers, expected) in [
            (json!([]), json!([]), json!([])),
            (
                json!([{"type":"datetime","instructions":"When?"}]),
                json!([{"type":"datetime"}]),
                json!([]),
            ),
            (
                json!([{"type":"predicate","name":"q","instructions":"Before?"}]),
                json!([{"type":"refusal","name":"q"}]),
                json!([{"type":"refusal","name":"q"}]),
            ),
        ] {
            let projection = DecisionsAdapter
                .request_questions(json!({"questions":questions}))
                .unwrap();
            let response = DecisionsAdapter
                .response_to_universal_projected(response_payload(answers), &projection)
                .unwrap();
            assert_eq!(serde_json::to_value(response.answers).unwrap(), expected);
        }
    }
}
