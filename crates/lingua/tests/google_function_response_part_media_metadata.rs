use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

/// Each media-ingestion directive Google attaches to a `FunctionResponsePart`.
/// The wire name is also what the rejection must name.
fn function_response_part_metadata() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        ("audioMetadata", json!({"startOffset": "0s"})),
        ("documentMetadata", json!({"startPage": 1, "endPage": 3})),
        ("mediaProcessing", json!("AUTO")),
        ("mediaResolution", json!({"level": "MEDIA_RESOLUTION_LOW"})),
        (
            "spreadsheetMetadata",
            json!({"sheetIndex": 1, "visibleCells": "A1:D10"}),
        ),
        ("videoMetadata", json!({"contentLayers": ["FRAMES"]})),
    ]
}

/// A function response whose `response` references the attached part by display
/// name, which is exactly what a silent drop would turn into a dangling `$ref`.
fn function_response_part(name: &str, metadata: &serde_json::Value) -> serde_json::Value {
    json!({
        "functionResponse": {
            "id": "call_1",
            "name": "render_chart",
            "response": {"image": {"$ref": "chart"}},
            "parts": [{
                "inlineData": {"mimeType": "image/png", "data": "AAAA", "displayName": "chart"},
                name: metadata
            }]
        }
    })
}

fn google_request_with(name: &str, metadata: &serde_json::Value) -> Bytes {
    to_bytes(json!({
        "contents": [
            {"role": "user", "parts": [{"text": "Chart it."}]},
            {
                "role": "model",
                "parts": [{"functionCall": {"id": "call_1", "name": "render_chart", "args": {}}}]
            },
            {"role": "user", "parts": [function_response_part(name, metadata)]}
        ]
    }))
}

fn google_response_with(name: &str, metadata: &serde_json::Value) -> Bytes {
    to_bytes(json!({
        "candidates": [{
            "index": 0,
            "content": {"role": "model", "parts": [function_response_part(name, metadata)]},
            "finishReason": "STOP"
        }]
    }))
}

fn assert_unsupported(error: &TransformError, field: &str) {
    let TransformError::ToUniversalFailed(reason) = error else {
        panic!("expected a to-universal conversion failure, got {error:?}");
    };
    assert!(
        reason.contains("Unsupported mapping"),
        "rejection must use the unsupported-mapping category: {reason}"
    );
    assert!(
        reason.contains(field),
        "rejection must name {field}: {reason}"
    );
}

#[test]
fn google_function_response_part_media_metadata_cross_provider_transform_is_unsupported() {
    for (name, metadata) in function_response_part_metadata() {
        let field = format!("functionResponse.parts {name}");
        for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
            let error =
                lingua::transform_request(google_request_with(name, &metadata), target, None)
                    .expect_err(
                        "function response media directives have no cross-provider mapping",
                    );
            assert_unsupported(&error, &field);

            let error = lingua::transform_response(google_response_with(name, &metadata), target)
                .expect_err("function response media directives have no cross-provider mapping");
            assert_unsupported(&error, &field);

            let error =
                lingua::transform_stream_chunk(google_response_with(name, &metadata), target)
                    .expect_err(
                        "function response media directives have no cross-provider mapping",
                    );
            assert_unsupported(&error, &field);
        }
    }
}

#[test]
fn google_function_response_part_media_metadata_survives_native_passthrough() {
    for (name, metadata) in function_response_part_metadata() {
        let request = google_request_with(name, &metadata);
        let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, request);

        let response = google_response_with(name, &metadata);
        let result = lingua::transform_response(response.clone(), ProviderFormat::Google)
            .expect("a native Google response must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google responses must not be re-serialized");
        };
        assert_eq!(actual, response);
    }
}
