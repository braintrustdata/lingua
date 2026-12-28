//! Offline Gemini Decisions fixtures from the official Decisions API guide.
#![cfg(feature = "google")]

use bytes::Bytes;
use lingua::ProviderFormat;
use lingua::processing::{decision_adapter_for_format, transform_decision_request};
use lingua::serde_json::{self, Value, json};
use lingua::universal::{DecisionQuestionKind, DecisionResult, TokenModality};

const REQUEST: &str =
    include_str!("../../../payloads/snapshots/geminiDecisionRequest/google-decisions/request.json");
const RESPONSE: &str = include_str!(
    "../../../payloads/snapshots/geminiDecisionRequest/google-decisions/response.json"
);

fn adapter() -> &'static dyn lingua::processing::DecisionAdapter {
    decision_adapter_for_format(ProviderFormat::GoogleDecisions).unwrap()
}
fn request() -> Value {
    serde_json::from_str(REQUEST).unwrap()
}

#[test]
fn google_decisions_docs_roundtrip_and_answers() {
    let universal = adapter().request_to_universal(request()).unwrap();
    assert!(matches!(
        universal.questions[0].kind,
        DecisionQuestionKind::Predicate
    ));
    assert!(matches!(
        universal.questions[1].kind,
        DecisionQuestionKind::Choice { .. }
    ));
    assert!(matches!(
        universal.questions[2].kind,
        DecisionQuestionKind::Score { .. }
    ));
    let roundtrip = adapter().request_from_universal(universal.clone()).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&roundtrip).unwrap(),
        request()
    );
    let response = adapter()
        .response_to_universal(
            serde_json::from_str(RESPONSE).unwrap(),
            &universal.questions,
        )
        .unwrap();
    assert!(response.model.is_none());
    assert_eq!(
        response.answers[0].result,
        DecisionResult::Predicate { probability: 0.94 }
    );
    let DecisionResult::Choice {
        choice,
        confidence,
        probabilities,
    } = &response.answers[1].result
    else {
        panic!("expected choice")
    };
    assert_eq!(
        choice,
        &lingua::universal::DecisionValue::String("human_escalation".into())
    );
    assert_eq!(*confidence, Some(0.76));
    assert_eq!(
        probabilities[0].value,
        lingua::universal::DecisionValue::String("instant_refund".into())
    );
    let DecisionResult::Score {
        score,
        probabilities,
        ..
    } = &response.answers[2].result
    else {
        panic!("expected score")
    };
    assert_eq!(*score, 2.99);
    assert_eq!(
        probabilities[3].label.as_deref(),
        Some("Threatens to cancel")
    );
    let usage = response.usage.unwrap();
    assert_eq!(usage.prompt_tokens, Some(324));
    assert_eq!(usage.completion_tokens, Some(0));
    assert_eq!(
        usage.input_details.unwrap().content_by_modality.unwrap()[0].modality,
        Some(TokenModality::Text)
    );
}

#[cfg(all(feature = "openai", feature = "typesafe"))]
#[test]
fn google_decisions_rejects_cross_format_routes_before_upstream_request() {
    let body = Bytes::from_static(REQUEST.as_bytes());
    for target in [ProviderFormat::Decisions, ProviderFormat::TypeSafe] {
        let error =
            transform_decision_request(body.clone(), ProviderFormat::GoogleDecisions, target)
                .unwrap_err();
        assert!(error.is_client_error());
        assert!(
            matches!(&error, lingua::TransformError::ValidationFailed { target: actual, reason }
                if *actual == target && reason.contains("Google Decisions response serialization is not implemented")),
            "{error}"
        );
    }
}

#[test]
fn google_decisions_native_passthrough_preserves_bytes_and_criteria() {
    let mut payload = request();
    payload["questions"]["is_defect"]["criteria"] =
        json!({"true_description":"Faulty item", "false_description":"Working item"});
    let body = Bytes::from(serde_json::to_vec_pretty(&payload).unwrap());
    assert_eq!(
        transform_decision_request(
            body.clone(),
            ProviderFormat::GoogleDecisions,
            ProviderFormat::GoogleDecisions
        )
        .unwrap()
        .payload,
        body
    );
    let projection = adapter()
        .request_questions(json!({"questions":payload["questions"]}))
        .unwrap();
    assert!(projection.skipped.is_empty());
    assert_eq!(
        serde_json::to_value(projection.questions).unwrap(),
        serde_json::to_value(adapter().request_to_universal(request()).unwrap().questions).unwrap()
    );
    let error = adapter().request_to_universal(payload).unwrap_err();
    assert!(error.to_string().contains("true_description"), "{error}");
    assert_eq!(
        "google-decisions".parse::<ProviderFormat>().unwrap(),
        ProviderFormat::GoogleDecisions
    );
    assert_eq!(
        serde_json::to_value(ProviderFormat::GoogleDecisions).unwrap(),
        json!("google-decisions")
    );
}

#[test]
fn google_decisions_projects_supported_questions_and_answers_in_order() {
    let mut payload = request();
    payload["questions"]["next_action"] = json!({"type":"unknown"});
    payload["questions"]["bad"] = json!({"type":"score","instructions":"?","criteria":["one"]});
    let projection = adapter().request_questions(payload).unwrap();
    assert_eq!(projection.skipped.len(), 2);
    let unknown = &projection.skipped[0];
    assert_eq!(unknown.index, 1);
    assert_eq!(unknown.name.as_deref(), Some("next_action"));
    assert_eq!(unknown.question_type, "unknown");
    assert!(!unknown.reason.is_empty());
    assert_eq!(projection.skipped[1].index, 3);
    assert!(projection.skipped[1].reason.contains("levels"));

    let mut response: Value = serde_json::from_str(RESPONSE).unwrap();
    response["answers"]["next_action"] = json!({"type":"unknown"});
    response["answers"]["bad"] = json!({"type":"score"});
    let response = adapter()
        .response_to_universal_projected(response, &projection)
        .unwrap();
    assert_eq!(response.answers.len(), 2);
    assert_eq!(response.answers[0].name.as_deref(), Some("is_defect"));
    assert_eq!(response.answers[1].name.as_deref(), Some("churn_risk"));
    assert_eq!(response.usage.unwrap().prompt_tokens, Some(324));
}

#[test]
fn google_decisions_media_roundtrips_and_rejects_unsupported_parts() {
    for input in [
        json!("Shared input"),
        json!({"type":"image","data":"aGVsbG8=","mime_type":"image/png"}),
        json!({"type":"document","uri":"https://example.com/invoice.pdf","mime_type":"application/pdf"}),
        json!({"type":"audio","data":"aGVsbG8=","mime_type":"audio/wav"}),
    ] {
        let mut payload = request();
        payload["input"] = input.clone();
        let universal = adapter().request_to_universal(payload).unwrap();
        let roundtrip: Value =
            serde_json::from_slice(&adapter().request_from_universal(universal).unwrap()).unwrap();
        let expected = if input.is_object() {
            json!([input])
        } else {
            input
        };
        assert_eq!(roundtrip["input"], expected);
    }
    for (input, message) in [
        (
            json!({"type":"video","uri":"https://example.com/video.mp4","mime_type":"video/mp4"}),
            "video",
        ),
        (
            json!({"type":"image","data":"x","mime_type":"image/png","resolution":"high"}),
            "resolution",
        ),
        (
            json!({"type":"audio","data":"x","mime_type":"audio/flac"}),
            "audio MIME",
        ),
        (
            json!({"type":"audio","uri":"https://example.com/a.wav","mime_type":"audio/wav"}),
            "audio URI",
        ),
        (
            json!({"type":"image","uri":"files/opaque","mime_type":"image/png"}),
            "provider-managed media URI",
        ),
        (
            json!({"type":"image","uri":"https://generativelanguage.googleapis.com/v1beta/files/opaque","mime_type":"image/png"}),
            "provider-managed media URI",
        ),
        (
            json!({"type":"document","data":"x","mime_type":"application/pdf","processing":"auto"}),
            "processing",
        ),
        (
            json!({"type":"text","text":"x","annotations":[{"type":"url_citation"}]}),
            "annotations",
        ),
    ] {
        let mut payload = request();
        payload["input"] = input;
        adapter().validate_request(payload.clone()).unwrap();
        let projection = adapter().request_questions(payload.clone()).unwrap();
        assert!(projection.skipped.is_empty());
        assert_eq!(projection.questions.len(), 3);
        let error = adapter().request_to_universal(payload).unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
}

#[test]
fn google_decisions_answer_validation_and_block_feedback() {
    let universal = adapter().request_to_universal(request()).unwrap();
    for (pointer, value, message) in [
        (
            "/answers/is_defect/confidence",
            json!(0.1),
            "noul confidence",
        ),
        (
            "/answers/next_action/choice",
            json!("missing"),
            "unknown choice",
        ),
        (
            "/answers/next_action/probabilities",
            json!({"human_escalation":1.0}),
            "every choice probability",
        ),
        ("/answers/churn_risk/legend/3", json!("wrong"), "label"),
        (
            "/answers/churn_risk/probabilities",
            json!({"0":1.0}),
            "legend",
        ),
        ("/answers/churn_risk/score", json!(4.0), "outside"),
        (
            "/answers/is_defect",
            json!({"type":"choice","choice":"x","confidence":1,"probabilities":{"x":1}}),
            "type",
        ),
        ("/answers", json!({}), "one answer"),
    ] {
        let mut response: Value = serde_json::from_str(RESPONSE).unwrap();
        *response.pointer_mut(pointer).unwrap() = value;
        let error = adapter()
            .response_to_universal(response, &universal.questions)
            .unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
    let blocked = json!({"answers":{},"prompt_feedback":{"block_reason":"safety","block_reason_message":"Blocked input"}});
    adapter().validate_response(blocked.clone()).unwrap();
    let error = adapter()
        .response_to_universal(blocked, &universal.questions)
        .unwrap_err();
    assert!(error.to_string().contains("prompt_feedback"), "{error}");
    assert!(error.to_string().contains("Safety"), "{error}");
    let blocked_without_answers = json!({"prompt_feedback":{"block_reason":"safety"}});
    adapter()
        .validate_response(blocked_without_answers.clone())
        .unwrap();
    let error = adapter()
        .response_to_universal(blocked_without_answers, &universal.questions)
        .unwrap_err();
    assert!(error.to_string().contains("prompt_feedback"), "{error}");
}

#[test]
fn google_decisions_rejects_invalid_questions_and_universal_options() {
    for malformed in [
        json!({}),
        json!({"questions":{}}),
        json!({"questions":{"":{"type":"noul","instructions":"?"}}}),
        json!({"questions":{"q":{}}}),
        json!({"questions":{"q":{"type":3}}}),
    ] {
        assert!(adapter().request_questions(malformed).is_err());
    }
    for question in [
        json!({"type":"choice","instructions":"?","criteria":{"only":"x"}}),
        json!({"type":"score","instructions":"?","criteria":["one"]}),
        json!({"type":"score","instructions":"?","criteria":["one",""]}),
        json!({"type":"noul","instructions":[]}),
    ] {
        let mut payload = request();
        payload["questions"] = json!({"bad":question});
        assert!(adapter().request_to_universal(payload).is_err());
    }
    let mut universal = adapter().request_to_universal(request()).unwrap();
    universal.params.prompt_cache_key = Some("cache".into());
    assert!(
        adapter()
            .request_from_universal(universal)
            .unwrap_err()
            .to_string()
            .contains("decision params")
    );
}

#[test]
fn google_decisions_preserves_usage_details() {
    let universal = adapter().request_to_universal(request()).unwrap();
    let mut response: Value = serde_json::from_str(RESPONSE).unwrap();
    let usage = json!({
        "total_input_tokens":324, "total_output_tokens":0, "total_tokens":324,
        "total_cached_tokens":10, "total_tool_use_tokens":0, "total_thought_tokens":0,
        "input_tokens_by_modality":[{"modality":"text","tokens":324}],
        "cached_tokens_by_modality":[{"modality":"text","tokens":10}],
        "tool_use_tokens_by_modality":[], "output_tokens_by_modality":[]
    });
    response["usage"] = usage.clone();
    let converted = adapter()
        .response_to_universal(response.clone(), &universal.questions)
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(
        converted.to_provider_value(ProviderFormat::GoogleDecisions),
        usage
    );
    assert_eq!(
        lingua::universal::UniversalUsage::from_provider_value(
            &usage,
            ProviderFormat::GoogleDecisions
        ),
        converted
    );
    response["usage"]["initial_input_tokens"] = json!(12);
    assert!(
        adapter()
            .response_to_universal(response, &universal.questions)
            .unwrap_err()
            .to_string()
            .contains("initial_input_tokens")
    );
}

#[test]
fn google_decisions_usage_includes_cached_input_from_other_providers() {
    use lingua::universal::UniversalUsage;

    for (provider, usage) in [
        (
            ProviderFormat::Anthropic,
            json!({"input_tokens":10,"cache_read_input_tokens":20,"output_tokens":2}),
        ),
        (
            ProviderFormat::Converse,
            json!({"inputTokens":10,"cacheReadInputTokens":20,"outputTokens":2,"totalTokens":32}),
        ),
    ] {
        let original = UniversalUsage::from_provider_value(&usage, provider);
        let google = original.to_provider_value(ProviderFormat::GoogleDecisions);
        let typed: lingua::providers::google::decisions_generated::Usage =
            serde_json::from_value(google.clone()).unwrap();
        assert_eq!(typed.total_input_tokens, Some(30));
        assert_eq!(typed.total_cached_tokens, Some(20));
        let roundtrip =
            UniversalUsage::from_provider_value(&google, ProviderFormat::GoogleDecisions);
        assert_eq!(roundtrip.inclusive_prompt_tokens(), Some(30));
        assert_eq!(roundtrip.prompt_cached_tokens, Some(20));
        assert_eq!(roundtrip.completion_tokens, Some(2));
        assert_eq!(roundtrip.total_tokens, Some(32));
    }
}

#[test]
fn google_decisions_restores_question_order_and_rejects_unrepresentable_requests() {
    let universal = adapter().request_to_universal(request()).unwrap();
    let mut questions = universal.questions.clone();
    questions.reverse();
    let response = adapter()
        .response_to_universal(serde_json::from_str(RESPONSE).unwrap(), &questions)
        .unwrap();
    assert_eq!(response.answers[0].name, questions[0].name);
    for (field, value, message) in [
        (
            "input",
            json!([{ "role":"user", "content":"hello" }]),
            "conversation",
        ),
        (
            "questions",
            json!([{ "type":"predicate", "instructions":"?" }]),
            "unnamed",
        ),
        (
            "questions",
            json!([{ "name":"b", "type":"choice", "instructions":"?", "choices":[{"value":true},{"value":false}] }]),
            "boolean",
        ),
        (
            "questions",
            json!([{ "name":"s", "type":"score", "instructions":"?", "levels":[{"label":"low","description":"Different rubric"},{"label":"high"}] }]),
            "separate score",
        ),
    ] {
        let mut request = serde_json::to_value(&universal).unwrap();
        request[field] = value;
        let error = adapter()
            .request_from_universal(serde_json::from_value(request).unwrap())
            .unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
}
