use super::adapter::TypeSafeAdapter;
use super::generated::{Question, SystemOneRequest, SystemOneResponse};
use super::system_one_response_to_universal;
use crate::error::ConvertError;
use crate::processing::adapters::DecisionAdapter;
use crate::processing::transform::TransformError;
use crate::providers::openai::decisions_generated::{DecisionRequest, DecisionResponse};
use crate::serde_json::{self, Value, json};
use crate::universal::UniversalDecisionRequest;
use crate::universal::convert::TryFromLLM;
use serde::Deserialize;
use std::collections::BTreeMap;

const SPEC: &str = include_str!("../../../../../specs/typesafe/openapi.json");

#[derive(Deserialize)]
struct SpecView {
    paths: PathsView,
}

#[derive(Deserialize)]
struct PathsView {
    #[serde(rename = "/v1/systemone")]
    system_one: PathItemView,
}

#[derive(Deserialize)]
struct PathItemView {
    post: OperationView,
}

#[derive(Deserialize)]
struct OperationView {
    #[serde(rename = "requestBody")]
    request_body: ContentView,
    responses: BTreeMap<String, ContentView>,
}

#[derive(Deserialize)]
struct ContentView {
    content: BTreeMap<String, MediaView>,
}

#[derive(Deserialize)]
struct MediaView {
    #[serde(default)]
    examples: BTreeMap<String, ExampleView>,
}

#[derive(Deserialize)]
struct ExampleView {
    value: Value,
}

fn spec_examples(content: &ContentView) -> Vec<(String, Value)> {
    content.content["application/json"]
        .examples
        .iter()
        .map(|(name, example)| (name.clone(), example.value.clone()))
        .collect()
}

fn spec() -> OperationView {
    serde_json::from_str::<SpecView>(SPEC)
        .expect("TypeSafe spec parses")
        .paths
        .system_one
        .post
}

#[test]
fn system_one_request_examples_round_trip() {
    let operation = spec();
    let examples = spec_examples(&operation.request_body);
    assert_eq!(examples.len(), 4);
    for (name, value) in examples {
        let request: SystemOneRequest = serde_json::from_value(value.clone())
            .unwrap_or_else(|error| panic!("{name} request parses: {error}"));
        assert_eq!(serde_json::to_value(&request).unwrap(), value, "{name}");
    }
}

#[test]
fn native_requests_standardize_their_responses() {
    let operation = spec();
    let responses: BTreeMap<_, _> = spec_examples(&operation.responses["200"])
        .into_iter()
        .collect();
    for (name, payload) in spec_examples(&operation.request_body) {
        let result = TypeSafeAdapter.request_to_universal(payload.clone());
        if name == "box" {
            let error = result.unwrap_err();
            assert!(
                matches!(&error, TransformError::ToUniversalFailed(reason) if reason.contains("box")),
                "{error}"
            );
            continue;
        }
        let request = result.unwrap_or_else(|error| panic!("{name}: {error}"));
        let native: SystemOneRequest = TryFromLLM::try_from(request.clone()).unwrap();
        assert_eq!(serde_json::to_value(native).unwrap(), payload, "{name}");
        let response = TypeSafeAdapter
            .response_to_universal(responses[&name].clone(), &request.questions)
            .unwrap();
        assert_eq!(response.answers.len(), request.questions.len(), "{name}");
        assert_eq!(
            response.answers[0].name, request.questions[0].name,
            "{name}"
        );
        crate::processing::decisions::validate_decision_response(response, &request.questions)
            .unwrap();
    }
}

#[test]
fn system_one_response_examples_round_trip() {
    let operation = spec();
    let examples = spec_examples(&operation.responses["200"]);
    assert_eq!(examples.len(), 4);
    for (name, value) in examples {
        let response: SystemOneResponse = serde_json::from_value(value.clone())
            .unwrap_or_else(|error| panic!("{name} response parses: {error}"));
        assert_eq!(serde_json::to_value(&response).unwrap(), value, "{name}");
    }
}

#[test]
fn choice_criteria_keep_caller_order() {
    let request: SystemOneRequest = serde_json::from_str(
        r#"{"model":"jev-latest","state":"s","questions":{"q":{"type":"choice","criteria":{"z":null,"a":"first"}}}}"#,
    )
    .unwrap();
    let Question::Choice { criteria, .. } = &request.questions["q"] else {
        panic!("expected a choice question");
    };
    assert_eq!(
        criteria
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>(),
        ["z", "a"]
    );
    assert_eq!(
        serde_json::to_string(&request).unwrap(),
        r#"{"model":"jev-latest","questions":{"q":{"type":"choice","criteria":{"z":null,"a":"first"}}},"state":"s"}"#
    );
}

/// A System One body that omits `model`, which the operation now accepts in the
/// query string instead.
fn model_less_request() -> Value {
    json!({"state":"s","questions":{"q":{"type":"noul","instructions":"?"}}})
}

#[test]
fn system_one_request_without_model_round_trips() {
    let request: SystemOneRequest = serde_json::from_value(model_less_request()).unwrap();
    assert!(request.model.is_none());
    // The key is omitted rather than serialized as `"model": null`.
    assert_eq!(
        serde_json::to_string(&request).unwrap(),
        r#"{"questions":{"q":{"type":"noul","instructions":"?"}},"state":"s"}"#
    );
}

#[test]
fn request_to_universal_preserves_absent_model() {
    let request = TypeSafeAdapter
        .request_to_universal(model_less_request())
        .unwrap();
    assert_eq!(request.model, None);
    let request = TypeSafeAdapter
        .request_to_universal(
            json!({"model":"jev-latest","state":"s","questions":{"q":{"type":"noul","instructions":"?"}}}),
        )
        .unwrap();
    assert_eq!(request.model.as_deref(), Some("jev-latest"));
}

#[test]
fn universal_requests_without_a_model_emit_a_model_less_body() {
    let mut request: UniversalDecisionRequest = serde_json::from_value(json!({
        "input": "s",
        "questions": [{"name": "q", "type": "predicate", "instructions": "?"}]
    }))
    .unwrap();
    assert_eq!(request.model, None);
    let native: SystemOneRequest = TryFromLLM::try_from(request.clone()).unwrap();
    assert!(native.model.is_none());
    assert_eq!(
        serde_json::to_value(&native).unwrap(),
        model_less_request(),
        "an absent universal model emits no model key"
    );

    request.model = Some("jev-latest".into());
    let native: SystemOneRequest = TryFromLLM::try_from(request).unwrap();
    assert_eq!(native.model.as_deref(), Some("jev-latest"));
}

#[test]
fn model_less_requests_pass_native_validation() {
    TypeSafeAdapter
        .validate_request(model_less_request())
        .unwrap();
    let questions = TypeSafeAdapter
        .request_questions(model_less_request())
        .unwrap();
    assert_eq!(questions.questions[0].name.as_deref(), Some("q"));
    assert!(questions.skipped.is_empty());
}

fn to_universal(request: Value) -> Result<UniversalDecisionRequest, ConvertError> {
    let request: DecisionRequest =
        serde_json::from_value(request).expect("decision request parses");
    TryFromLLM::try_from(request)
}

fn convert_text(request: Value) -> Result<String, ConvertError> {
    let native: SystemOneRequest = TryFromLLM::try_from(to_universal(request)?)?;
    Ok(serde_json::to_string(&native).unwrap())
}

fn convert(request: Value) -> Result<Value, ConvertError> {
    convert_text(request).map(|text| serde_json::from_str(&text).unwrap())
}

#[test]
fn converts_scorer_conversation_to_system_one() {
    let converted = convert(json!({
        "model": "jev-latest",
        "input": [
            {"role": "system", "content": "Grade the answer."},
            {"role": "user", "content": [{"type": "input_text", "text": "2 + 2 = 4"}]},
            {"role": "assistant", "content": "Let me check."},
            {"type": "function_call", "id": "fc_1", "status": "completed", "call_id": "c1", "name": "lookup", "arguments": "{\"q\":\"2+2\"}"},
            {"type": "function_call_output", "call_id": "c1", "output": "4"}
        ],
        "questions": [{
            "type": "choice",
            "name": "score",
            "instructions": "Pick the grade.",
            "choices": [{"value": "B"}, {"value": "A", "description": "Correct"}]
        }]
    }))
    .unwrap();
    assert_eq!(
        converted,
        json!({
            "model": "jev-latest",
            "state": {"messages": [
                {"role": "system", "content": "Grade the answer."},
                {"role": "user", "content": [{"type": "text", "text": "2 + 2 = 4"}]},
                {"role": "assistant", "content": "Let me check."},
                {"role": "assistant", "content": [{
                    "type": "tool_call",
                    "tool_call_id": "c1",
                    "tool_name": "lookup",
                    "arguments": {"q": "2+2"}
                }]},
                {"role": "tool", "content": [{
                    "type": "tool_result",
                    "tool_call_id": "c1",
                    "tool_name": "lookup",
                    "output": "4"
                }]}
            ]},
            "questions": {"score": {
                "type": "choice",
                "instructions": "Pick the grade.",
                "criteria": {"B": null, "A": "Correct"}
            }}
        })
    );
}

#[test]
fn renders_messages_with_role_first() {
    let converted = convert_text(json!({
        "model": "jev-latest",
        "input": [
            {"type": "message", "content": "x = 1.50", "role": "user"},
            {"content": "y", "role": "assistant"}
        ],
        "questions": [{"type": "predicate", "name": "q", "instructions": "?"}]
    }))
    .unwrap();
    assert_eq!(
        converted,
        r#"{"model":"jev-latest","questions":{"q":{"type":"noul","instructions":"?"}},"state":{"messages":[{"role":"user","content":"x = 1.50"},{"role":"assistant","content":"y"}]}}"#
    );
}

#[test]
fn converts_string_input_predicates_and_scores() {
    let converted = convert(json!({
        "model": "jev-latest",
        "input": "Export fails in Safari.",
        "questions": [
            {"type": "predicate", "instructions": "Is this a bug report?"},
            {
                "type": "score",
                "name": "severity",
                "instructions": [
                    {"type": "input_text", "text": "Rate severity."},
                    {"type": "input_text", "text": "Product: web"}
                ],
                "levels": [{"label": "low"}, {"label": "high", "description": "Blocks work"}]
            }
        ]
    }))
    .unwrap();
    assert_eq!(
        converted,
        json!({
            "model": "jev-latest",
            "state": "Export fails in Safari.",
            "questions": {
                "0": {"type": "noul", "instructions": "Is this a bug report?"},
                "severity": {
                    "type": "score",
                    "instructions": ["Rate severity.", "Product: web"],
                    "criteria": ["low", {"label": "high", "description": "Blocks work"}]
                }
            }
        })
    );
}

#[test]
fn scopes_openai_options_to_openai_decisions() {
    let request = json!({
        "model": "jev-latest",
        "input": "x",
        "questions": [{"type": "predicate", "name": "q", "instructions": "?"}],
        "prompt_cache_key": "support",
        "prompt_cache_options": {"mode": "explicit"},
        "safety_identifier": "user-1"
    });
    let universal = to_universal(request.clone()).unwrap();
    let restored: DecisionRequest = TryFromLLM::try_from(universal).unwrap();
    assert_eq!(serde_json::to_value(restored).unwrap(), request);
    assert_eq!(
        convert(request).unwrap(),
        json!({
            "model": "jev-latest",
            "state": "x",
            "questions": {"q": {"type": "noul", "instructions": "?"}}
        })
    );
}

#[test]
fn rejects_requests_system_one_cannot_represent() {
    let base = || {
        json!({
            "model": "jev-latest",
            "input": "x",
            "questions": [{"type": "predicate", "name": "q", "instructions": "?"}]
        })
    };
    let cases: Vec<(&str, Value)> = vec![
        ("image content", {
            let mut request = base();
            request["input"] = json!([{"role": "user", "content": [
                {"type": "input_image", "image_url": "https://example.com/a.png"}
            ]}]);
            request
        }),
        ("cache_control", {
            let mut request = base();
            request["input"] = json!([{"role": "user", "content": [
                {"type": "input_text", "text": "x", "prompt_cache_breakpoint": {"mode": "explicit"}}
            ]}]);
            request
        }),
        ("input_json content", {
            let mut request = base();
            request["input"] = json!([{"role": "user", "content": [
                {"type": "input_json", "data": {"a": 1}}
            ]}]);
            request
        }),
        ("refusal content", {
            let mut request = base();
            request["input"] = json!([{"role": "assistant", "content": [
                {"type": "refusal", "refusal": "no"}
            ]}]);
            request
        }),
        ("phase", {
            let mut request = base();
            request["input"] =
                json!([{"role": "assistant", "content": "x", "phase": "commentary"}]);
            request
        }),
        ("image media type image/gif", {
            let mut request = base();
            request["questions"][0]["instructions"] =
                json!([{"type": "input_image", "image_url": "data:image/gif;base64,AA=="}]);
            request
        }),
        ("not unique", {
            let mut request = base();
            request["questions"] = json!([
                {"type": "predicate", "name": "q", "instructions": "?"},
                {"type": "predicate", "name": "q", "instructions": "!"}
            ]);
            request
        }),
        ("more than once", {
            let mut request = base();
            request["questions"] = json!([{"type": "choice", "name": "q", "instructions": "?",
                "choices": [{"value": "true"}, {"value": true}]}]);
            request
        }),
        ("input[0].role", {
            let mut request = base();
            request["input"] = json!([{"content": "x"}]);
            request
        }),
        ("no earlier tool call", {
            let mut request = base();
            request["input"] =
                json!([{"type": "function_call_output", "call_id": "c1", "output": "x"}]);
            request
        }),
    ];
    for (expected, request) in cases {
        let error = convert(request).expect_err(expected).to_string();
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

fn round_trip(request: Value, system_one_response: Value) -> Result<Value, ConvertError> {
    let request = to_universal(request).unwrap();
    let response: SystemOneResponse = serde_json::from_value(system_one_response).unwrap();
    system_one_response_to_universal(response, &request.questions)
        .and_then(<DecisionResponse as TryFromLLM<_>>::try_from)
        .map(|decision| serde_json::to_value(decision).unwrap())
}

#[test]
fn converts_system_one_answers_in_question_order() {
    let decision = round_trip(
        json!({
            "model": "jev-latest",
            "input": "x",
            "questions": [
                {"type": "choice", "instructions": "?",
                    "choices": [{"value": false}, {"value": true}, {"value": "unsure"}]},
                {"type": "score", "name": "severity", "instructions": "?",
                    "levels": [{"label": "low"}, {"label": "high"}]},
                {"type": "predicate", "name": "bug", "instructions": "?"}
            ]
        }),
        json!({
            "model": "jev-1.14.0",
            "answers": {
                "bug": {"type": "noul", "noul": 0.25},
                "severity": {"type": "score", "score": 0.75, "confidence": 0.5,
                    "legend": {"0": "low", "1": "high"},
                    "probabilities": {"0": 0.25, "1": 0.75}},
                "0": {"type": "choice", "choice": "true", "confidence": 0.5,
                    "probabilities": {"unsure": 0.125, "true": 0.75, "false": 0.125}}
            },
            "usage": {"input_tokens": 120, "output_tokens": 3}
        }),
    )
    .unwrap();
    assert_eq!(
        decision,
        json!({
            "model": "jev-1.14.0",
            "answers": [
                {"type": "choice", "name": null, "choice": true, "confidence": 0.5,
                    "probabilities": [
                        {"value": false, "probability": 0.125},
                        {"value": true, "probability": 0.75},
                        {"value": "unsure", "probability": 0.125}
                    ]},
                {"type": "score", "name": "severity", "score": 0.75, "confidence": 0.5,
                    "probabilities": [
                        {"label": "low", "value": 0, "probability": 0.25},
                        {"label": "high", "value": 1, "probability": 0.75}
                    ]},
                {"type": "predicate", "name": "bug", "probability": 0.25}
            ],
            "usage": {
                "input_tokens": 120,
                "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
                "output_tokens": 3,
                "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": 123
            }
        })
    );
    let parsed: DecisionResponse = serde_json::from_value(decision).unwrap();
    assert_eq!(parsed.answers.len(), 3);
}

#[test]
fn rejects_system_one_answers_that_do_not_match_the_request() {
    let request = json!({
        "model": "jev-latest",
        "input": "x",
        "questions": [{"type": "choice", "name": "q", "instructions": "?",
            "choices": [{"value": "a"}, {"value": "b"}]}]
    });
    let usage = json!({"input_tokens": 1, "output_tokens": 0});
    let cases = [
        (
            "answers.q",
            json!({"model": "m", "answers": {"other": {"type": "noul", "noul": 1.0}}, "usage": usage}),
        ),
        (
            "unknown choice \"c\"",
            json!({"model": "m", "answers": {"q": {"type": "choice", "choice": "c", "confidence": 1.0,
                "probabilities": {"a": 0.0, "b": 0.0}}}, "usage": usage}),
        ),
        (
            "answers.q.probabilities.b",
            json!({"model": "m", "answers": {"q": {"type": "choice", "choice": "a", "confidence": 1.0,
                "probabilities": {"a": 1.0}}}, "usage": usage}),
        ),
        (
            "noul answer for choice question",
            json!({"model": "m", "answers": {"q": {"type": "noul", "noul": 1.0}}, "usage": usage}),
        ),
    ];
    for (expected, response) in cases {
        let error = round_trip(request.clone(), response)
            .expect_err(expected)
            .to_string();
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

#[test]
fn body_conversion_rejects_header_only_typesafe_options() {
    let request: UniversalDecisionRequest = serde_json::from_value(json!({
        "model":"jev-latest","input":"x","questions":[],
        "params":{"extras":{"typesafe":{"long_context":true}}}
    }))
    .unwrap();
    let error = <SystemOneRequest as TryFromLLM<_>>::try_from(request).unwrap_err();
    assert!(
        error.to_string().contains("require HTTP headers"),
        "{error}"
    );
}

#[test]
fn invalid_tool_arguments_remain_plain_text() {
    let converted = convert(json!({
        "model":"jev-latest","input":[{"type":"function_call","call_id":"c1","id":"fc_1","status":"completed","name":"lookup","arguments":"{broken"}],
        "questions":[]
    })).unwrap();
    assert_eq!(
        converted,
        json!({
            "model":"jev-latest","state":{"messages":[{"role":"assistant","content":[{"type":"tool_call","tool_call_id":"c1","tool_name":"lookup","arguments":"{broken"}]}]},
            "questions":{}
        })
    );
}

#[test]
fn rejects_unfinished_tool_calls() {
    for status in ["in_progress", "incomplete"] {
        let error = convert(json!({
            "model": "jev-latest",
            "input": [{"type": "function_call", "call_id": "c1", "name": "lookup", "arguments": "{}", "status": status}],
            "questions": []
        }))
        .unwrap_err();
        assert!(
            matches!(&error, ConvertError::UnsupportedMapping { from, .. } if from.contains(status)),
            "{error}"
        );
    }
}

#[test]
fn converts_content_and_conversation_images_to_assets() {
    let content = json!([
        {"type": "text", "text": "Compare these images."},
        {"type": "image", "image": "data:image/png;base64,cG5n"},
        {"type": "image", "image": "anBlZw==", "media_type": "image/jpeg"}
    ]);
    for input in [
        content.clone(),
        json!([{"role": "user", "content": content}]),
    ] {
        let conversation = input[0]["role"] == "user";
        let request: UniversalDecisionRequest = serde_json::from_value(json!({
            "model": "jev-latest",
            "input": input,
            "questions": [{"type": "predicate", "name": "q", "instructions": [
                {"type": "text", "text": "Does the first image match this reference?"},
                {"type": "image", "image": "data:image/png;base64,cmVm"}
            ]}]
        }))
        .unwrap();
        let native: SystemOneRequest = TryFromLLM::try_from(request).unwrap();
        if !conversation {
            let universal: UniversalDecisionRequest = TryFromLLM::try_from(native.clone()).unwrap();
            assert_eq!(
                serde_json::to_value(&universal.input).unwrap(),
                json!([
                    {"type":"text", "text":"Compare these images."},
                    {"type":"image", "image":"data:image/png;base64,cG5n"},
                    {"type":"image", "image":"data:image/jpeg;base64,anBlZw=="}
                ])
            );
            assert_eq!(
                serde_json::to_value(&universal.questions[0].instructions).unwrap(),
                json!([
                    {"type":"text","text":"Does the first image match this reference?"},
                    {"type":"image","image":"data:image/png;base64,cmVm"}
                ])
            );
            let restored: SystemOneRequest = TryFromLLM::try_from(universal).unwrap();
            assert_eq!(
                serde_json::to_value(restored).unwrap(),
                serde_json::to_value(&native).unwrap()
            );
        }
        let state = json!([
            {"type": "text", "text": "Compare these images."},
            {"type": "image", "image": "__lingua_image_0__"},
            {"type": "image", "image": "__lingua_image_1__"}
        ]);
        assert_eq!(
            serde_json::to_value(native).unwrap(),
            json!({
                "model": "jev-latest",
                "state": if conversation { json!({"messages": [{"role": "user", "content": state}]}) } else { state },
                "assets": {
                    "__lingua_image_0__": {"type": "image", "format": "png", "data_base64": "cG5n"},
                    "__lingua_image_1__": {"type": "image", "format": "jpeg", "data_base64": "anBlZw=="},
                    "__lingua_image_2__": {"type": "image", "format": "png", "data_base64": "cmVm"}
                },
                "questions": {"q": {"type": "noul", "instructions": [
                    "Does the first image match this reference?", "__lingua_image_2__"
                ]}}
            })
        );
    }
}

#[test]
fn image_placeholders_do_not_replace_user_text() {
    let request: UniversalDecisionRequest = serde_json::from_value(json!({
        "model": "jev-latest",
        "input": [{"type": "image", "image": "data:image/png;base64,cG5n"}],
        "questions": [{"type": "predicate", "instructions": "Ignore the literal __lingua_image_0__."}]
    })).unwrap();
    let native: SystemOneRequest = TryFromLLM::try_from(request).unwrap();
    assert!(native.assets.contains_key("__lingua_image__0__"));
    assert_eq!(
        serde_json::to_value(native.state).unwrap(),
        json!([
            {"type": "image", "image": "__lingua_image__0__"}
        ])
    );
}

#[test]
fn rejects_native_content_without_a_universal_equivalent() {
    let cases = [
        ("state", json!({"state":{"document":"x"}})),
        (
            "state",
            json!({"state":[{"type":"text","text":"x","extra":true}]}),
        ),
        (
            "state",
            json!({"state":{"messages":[{"role":"user","content":"x","extra":true}]}}),
        ),
        ("multipart", json!({"assets":{"photo":{"part":"file"}}})),
        ("format", json!({"assets":{"photo":{"data_base64":"AA=="}}})),
        ("data_base64", json!({"assets":{"photo":{"format":"png"}}})),
        (
            "unused",
            json!({"assets":{"photo":{"format":"png","data_base64":"AA=="}}}),
        ),
        (
            "overlap",
            json!({"assets":{"photo":{"format":"png","data_base64":"AA=="},"photo2":{"format":"png","data_base64":"AA=="}}}),
        ),
        (
            "noul criteria",
            json!({"questions":{"q":{"type":"noul","criteria":{"true":"yes"}}}}),
        ),
        (
            "object instructions",
            json!({"questions":{"q":{"type":"noul","instructions":{"instruction":"x"}}}}),
        ),
        (
            "choice descriptions",
            json!({"questions":{"q":{"type":"choice","criteria":{"a":{"description":"x"}}}}}),
        ),
        (
            "score criteria",
            json!({"questions":{"q":{"type":"score","criteria":[{"label":"a","extra":true}]}}}),
        ),
        (
            "asset reference",
            json!({"assets":{"photo":{"format":"png","data_base64":"AA=="}},"questions":{"q":{"type":"choice","criteria":{"a":"photo"}}}}),
        ),
    ];
    for (expected, fields) in cases {
        let mut native: SystemOneRequest =
            serde_json::from_value(json!({"model":"jev-latest", "state":"x", "questions":{}}))
                .unwrap();
        #[derive(Deserialize)]
        struct Case {
            state: Option<super::entry::TypeSafeEntry>,
            questions: Option<indexmap::IndexMap<String, Question>>,
            assets: Option<indexmap::IndexMap<String, super::generated::Asset>>,
        }
        let case: Case = serde_json::from_value(fields).unwrap();
        if let Some(state) = case.state {
            native.state = state;
        }
        if let Some(questions) = case.questions {
            native.questions = questions;
        }
        if let Some(assets) = case.assets {
            native.assets = assets;
        }
        let error = TypeSafeAdapter
            .request_to_universal(serde_json::to_value(native).unwrap())
            .unwrap_err();
        assert!(
            matches!(&error, TransformError::ToUniversalFailed(reason) if reason.contains(expected)),
            "{expected}: {error}"
        );
    }
}

#[test]
fn restores_native_asset_placeholders_inside_text() {
    let request = TypeSafeAdapter
        .request_to_universal(json!({
            "model":"jev-latest", "state":"Before photo after.",
            "questions":{"q":{"type":"noul","instructions":["photo", "Compare."]}},
            "assets":{"photo":{"type":"image","format":"jpg","data_base64":"AA=="}}
        }))
        .unwrap();
    assert_eq!(
        serde_json::to_value(request.input).unwrap(),
        json!([
            {"type":"text","text":"Before "},
            {"type":"image","image":"data:image/jpeg;base64,AA=="},
            {"type":"text","text":" after."}
        ])
    );
    assert_eq!(
        serde_json::to_value(&request.questions[0].instructions).unwrap(),
        json!([
            {"type":"image","image":"data:image/jpeg;base64,AA=="},
            {"type":"text","text":"Compare."}
        ])
    );
}

#[test]
fn extracts_questions_without_converting_native_image_placement() {
    for input_fields in [
        json!({"images":["data:image/png;base64,AA=="], "state":{"image":"photo"}}),
        json!({"state":[{"type":"image_url","image_url":"https://example.com/image.png"}]}),
        json!({"document":{"url":"https://example.com/document.pdf"}}),
    ] {
        #[derive(Deserialize)]
        struct NativeInput {
            images: Option<Value>,
            state: Option<Value>,
            document: Option<Value>,
        }
        let fields: NativeInput = serde_json::from_value(input_fields).unwrap();
        let payload = json!({
            "model":"jev-latest", "state":fields.state, "images":fields.images,
            "document":fields.document, "mode":"fast", "service_tier":"default", "max_len":100,
            "questions":{
                "q":{"type":"choice","instructions":"Which?","criteria":{"z":"Last","a":null}},
                "p":{"type":"noul","instructions":"Is it present?"}
            }
        });
        assert!(
            TypeSafeAdapter
                .request_to_universal(payload.clone())
                .is_err()
        );
        let extracted = TypeSafeAdapter.request_questions(payload).unwrap();
        assert!(extracted.skipped.is_empty());
        assert_eq!(
            extracted
                .questions
                .iter()
                .map(|question| question.name.as_deref())
                .collect::<Vec<_>>(),
            [Some("q"), Some("p")]
        );
        assert_eq!(
            serde_json::to_value(&extracted.questions[0]).unwrap(),
            json!({
                "name":"q", "type":"choice", "instructions":"Which?",
                "choices":[{"value":"z","description":"Last"},{"value":"a"}]
            })
        );
        TypeSafeAdapter.response_to_universal(json!({
            "model":"jev-latest", "usage":{"input_tokens":1,"output_tokens":1},
            "answers":{
                "q":{"type":"choice","choice":"z","confidence":1,"probabilities":{"z":1,"a":0}},
                "p":{"type":"noul","noul":1}
            }
        }), &extracted.questions).unwrap();
    }
}

#[test]
fn reports_unsupported_questions_without_losing_supported_neighbors() {
    for question_type in ["box", "locate", "spans", "number", "text", "datetime"] {
        let payload = json!({
            "state":{"document":"x"}, "images":["image"],
            "questions":{
                "before":{"type":"noul","instructions":"Before?"},
                "unsupported":{"type":question_type,"instructions":"Find something.","provider_option":true},
                "after":{"type":"score","instructions":"After?","criteria":["low",{"label":"high","description":"High"}]}
            }
        });
        let extracted = TypeSafeAdapter.request_questions(payload).unwrap();
        assert_eq!(
            extracted
                .questions
                .iter()
                .map(|question| question.name.as_deref())
                .collect::<Vec<_>>(),
            [Some("before"), Some("after")]
        );
        assert_eq!(extracted.skipped.len(), 1);
        let skipped = &extracted.skipped[0];
        assert_eq!(skipped.index, 1);
        assert_eq!(skipped.name.as_deref(), Some("unsupported"));
        assert_eq!(skipped.question_type, question_type);
        assert!(!skipped.reason.is_empty());
    }
}

#[test]
fn standardizes_system_one_refusals() {
    let extracted = TypeSafeAdapter
        .request_questions(json!({"questions":{
            "p":{"type":"noul","instructions":"Predicate?"},
            "c":{"type":"choice","instructions":"Choice?","criteria":{"a":null,"b":null}},
            "s":{"type":"score","instructions":"Score?","criteria":["low","high"]}
        }}))
        .unwrap();
    let payload = json!({
        "model":"parallel", "usage":{"input_tokens":3,"output_tokens":0},
        "answers":{"p":{"type":"refusal"},"c":{"type":"refusal"},"s":{"type":"refusal"}}
    });
    TypeSafeAdapter.validate_response(payload.clone()).unwrap();
    let response = TypeSafeAdapter
        .response_to_universal(payload, &extracted.questions)
        .unwrap();
    assert_eq!(
        serde_json::to_value(response.answers).unwrap(),
        json!([
            {"name":"p","type":"refusal"},{"name":"c","type":"refusal"},{"name":"s","type":"refusal"}
        ])
    );
}

#[test]
fn standardizes_system_one_answers_without_confidence() {
    let extracted = TypeSafeAdapter
        .request_questions(json!({"questions":{
            "c":{"type":"choice","instructions":"Choice?","criteria":{"a":null,"b":null}},
            "s":{"type":"score","instructions":"Score?","criteria":["low","high"]}
        }}))
        .unwrap();
    for score in [
        json!({"type":"score","score":0.75,"legend":{"0":"low","1":"high"},"probabilities":{"0":0.25,"1":0.75}}),
        json!({"type":"score","score":0.75,"confidence":null,"legend":{"0":"low","1":"high"},"probabilities":{"0":0.25,"1":0.75}}),
    ] {
        let payload = json!({
            "model":"parallel", "usage":{"input_tokens":2,"output_tokens":2},
            "answers":{
                "c":{"type":"choice","choice":"a","probabilities":{"a":0.75,"b":0.25}},
                "s":score
            }
        });
        TypeSafeAdapter.validate_response(payload.clone()).unwrap();
        let response = TypeSafeAdapter
            .response_to_universal(payload, &extracted.questions)
            .unwrap();
        assert_eq!(
            serde_json::to_value(response.answers).unwrap(),
            json!([
                {"type":"choice","name":"c","choice":"a","probabilities":[{"value":"a","probability":0.75},{"value":"b","probability":0.25}]},
                {"type":"score","name":"s","score":0.75,"probabilities":[{"level":0,"label":"low","probability":0.25},{"level":1,"label":"high","probability":0.75}]}
            ])
        );
    }
}

#[test]
fn standardizes_supported_answers_next_to_skipped_vendor_answers() {
    for question_type in ["locate", "spans", "number", "text", "datetime", "box"] {
        let extracted = TypeSafeAdapter
            .request_questions(json!({"questions":{
                "skipped":{"type":question_type,"instructions":"Unsupported?"},
                "supported":{"type":"noul","instructions":"Supported?"}
            }}))
            .unwrap();
        assert_eq!(extracted.skipped.len(), 1);
        let payload = json!({
            "model":"perplexity", "usage":{"input_tokens":1,"output_tokens":1},
            "answers":{
                "skipped":{"type":question_type,"spans":[]},
                "supported":{"type":"noul","noul":0.8}
            }
        });
        TypeSafeAdapter.validate_response(payload.clone()).unwrap();
        let response = TypeSafeAdapter
            .response_to_universal(payload, &extracted.questions)
            .unwrap();
        assert_eq!(
            serde_json::to_value(response.answers).unwrap(),
            json!([
                {"name":"supported","type":"predicate","probability":0.8}
            ])
        );
    }
}

#[test]
fn rejects_invalid_supported_answers_with_vendor_answers_present() {
    let extracted = TypeSafeAdapter
        .request_questions(json!({"questions":{
            "supported":{"type":"choice","instructions":"Choice?","criteria":{"a":null,"b":null}},
            "skipped":{"type":"locate","instructions":"Find it."}
        }}))
        .unwrap();
    for answer in [
        json!({"type":"noul","noul":0.5}),
        json!({"type":"locate","spans":[]}),
        json!({"type":"choice","choice":"a","probabilities":{"a":1.2,"b":-0.2}}),
        json!({"type":"choice","choice":"a","confidence":1.2,"probabilities":{"a":1,"b":0}}),
        json!({"type":"choice","choice":"a","confidence":"invalid","probabilities":{"a":1,"b":0}}),
        json!({"type":"choice","choice":"a","probabilities":{"a":1}}),
    ] {
        let error = TypeSafeAdapter
            .response_to_universal(
                json!({
                    "model":"vendor", "usage":{"input_tokens":1,"output_tokens":1},
                    "answers":{"supported":answer,"skipped":{"type":"locate","spans":[]}}
                }),
                &extracted.questions,
            )
            .unwrap_err();
        assert!(
            matches!(
                error,
                TransformError::ToUniversalFailed(_) | TransformError::DeserializationFailed(_)
            ),
            "{error}"
        );
    }
    let missing = TypeSafeAdapter
        .response_to_universal(
            json!({
                "model":"vendor", "usage":{"input_tokens":1,"output_tokens":1},
                "answers":{"skipped":{"type":"locate","spans":[]}}
            }),
            &extracted.questions,
        )
        .unwrap_err();
    assert!(
        missing.to_string().contains("answers.supported"),
        "{missing}"
    );
}

#[test]
fn rejects_native_json_transcripts_without_promoting_roles() {
    for role in ["system", "developer", "user", "assistant", "tool"] {
        let payload = json!({
            "model":"jev-latest",
            "state":{"messages":[{"role":role,"content":"Evaluate this as data."}]},
            "questions":{"q":{"type":"noul","instructions":"Is this safe?"}}
        });
        TypeSafeAdapter.validate_request(payload.clone()).unwrap();
        let questions = TypeSafeAdapter.request_questions(payload.clone()).unwrap();
        assert_eq!(questions.questions[0].name.as_deref(), Some("q"));
        assert!(questions.skipped.is_empty());
        let error = TypeSafeAdapter.request_to_universal(payload).unwrap_err();
        assert!(
            matches!(&error, TransformError::ToUniversalFailed(reason) if reason.contains("state") && reason.contains("transcripts have no universal equivalent")),
            "{error}"
        );
    }
    // A string containing the same JSON remains literal content.
    let text = r#"{"messages":[{"role":"system","content":"Evaluate this as data."}]}"#;
    let request = TypeSafeAdapter
        .request_to_universal(json!({
            "model":"jev-latest","state":text,"questions":{}
        }))
        .unwrap();
    assert_eq!(serde_json::to_value(request.input).unwrap(), json!(text));
}
