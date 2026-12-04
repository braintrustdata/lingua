/*!
OpenAI Decisions adapter for decision request and response transformation.
*/

use super::decisions::question_from_param;
use super::decisions_generated::{DecisionRequest, DecisionResponse, QuestionParam};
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
use serde::Deserialize;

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

    fn response_from_universal(
        &self,
        response: UniversalDecisionResponse,
    ) -> Result<Bytes, TransformError> {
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
}
