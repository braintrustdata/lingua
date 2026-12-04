/*!
TypeSafe System One adapter for decision request and response transformation.

System One requests convert to and from universal decisions. System One responses
convert to universal answers using the questions from the request.
*/

use super::convert::system_one_response_to_universal;
use super::generated::{SystemOneRequest, SystemOneResponse};
use crate::capabilities::ProviderFormat;
use crate::processing::adapters::{DecisionAdapter, parse_payload, serialize_payload};
use crate::processing::transform::TransformError;
use crate::serde_json::Value;
use crate::universal::convert::TryFromLLM;
use crate::universal::{DecisionQuestion, UniversalDecisionRequest, UniversalDecisionResponse};
use bytes::Bytes;

/// Adapter for the TypeSafe System One API.
pub struct TypeSafeAdapter;

impl DecisionAdapter for TypeSafeAdapter {
    fn format(&self) -> ProviderFormat {
        ProviderFormat::TypeSafe
    }

    fn validate_request(&self, payload: Value) -> Result<(), TransformError> {
        parse_payload::<SystemOneRequest>(payload).map(drop)
    }

    fn validate_response(&self, payload: Value) -> Result<(), TransformError> {
        parse_payload::<SystemOneResponse>(payload).map(drop)
    }

    fn request_to_universal(
        &self,
        payload: Value,
    ) -> Result<UniversalDecisionRequest, TransformError> {
        let request: SystemOneRequest = parse_payload(payload)?;
        <UniversalDecisionRequest as TryFromLLM<_>>::try_from(request)
            .map_err(|error| TransformError::ToUniversalFailed(error.to_string()))
    }

    fn request_from_universal(
        &self,
        request: UniversalDecisionRequest,
    ) -> Result<Bytes, TransformError> {
        let request: SystemOneRequest = TryFromLLM::try_from(request)?;
        serialize_payload(&request)
    }

    fn response_to_universal(
        &self,
        payload: Value,
        questions: &[DecisionQuestion],
    ) -> Result<UniversalDecisionResponse, TransformError> {
        system_one_response_to_universal(parse_payload(payload)?, questions)
            .map_err(|error| TransformError::ToUniversalFailed(error.to_string()))
            .and_then(|response| {
                crate::processing::decisions::validate_decision_response(response, questions)
            })
    }

    fn response_from_universal(
        &self,
        _response: UniversalDecisionResponse,
    ) -> Result<Bytes, TransformError> {
        Err(TransformError::UnsupportedSourceFormat(
            ProviderFormat::TypeSafe,
        ))
    }
}
