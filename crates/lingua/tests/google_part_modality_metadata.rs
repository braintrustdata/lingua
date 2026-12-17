use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

/// Per-modality preprocessing directives, each paired with the field that must
/// be named by the rejection.
fn modality_metadata_cases() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        (
            "audioMetadata",
            json!({"startOffset": "1.5s", "endOffset": "12s"}),
        ),
        (
            "documentMetadata",
            json!({"startPage": 2, "endPage": 7, "contentLayers": ["PAGE_TEXT"]}),
        ),
        ("imageMetadata", json!({"referenceType": "BASE_IMAGE"})),
        (
            "spreadsheetMetadata",
            json!({
                "sheetIndex": 1,
                "visibleCells": "A1:D10",
                "contentLayers": ["DATA", "FORMULAS"]
            }),
        ),
        (
            "videoMetadata",
            json!({"startOffset": "0s", "fps": 2.0, "contentLayers": ["TRANSCRIPT"]}),
        ),
        (
            "mediaResolution",
            json!({"level": "MEDIA_RESOLUTION_ULTRA_HIGH"}),
        ),
    ]
}

fn google_request_with_part_metadata(field: &str, metadata: &serde_json::Value) -> Bytes {
    let mut part = json!({
        "fileData": {"fileUri": "https://example.com/input", "mimeType": "application/pdf"}
    });
    part[field] = metadata.clone();
    to_bytes(json!({
        "contents": [{
            "role": "user",
            "parts": [{"text": "Extract the figures."}, part]
        }]
    }))
}

fn google_response_with_part_metadata(field: &str, metadata: &serde_json::Value) -> Bytes {
    let mut part = json!({"inlineData": {"mimeType": "application/pdf", "data": "AAAA"}});
    part[field] = metadata.clone();
    to_bytes(json!({
        "candidates": [{
            "index": 0,
            "content": {"role": "model", "parts": [part]},
            "finishReason": "STOP"
        }]
    }))
}

fn google_request_with_function_response_part_metadata(
    field: &str,
    metadata: &serde_json::Value,
) -> Bytes {
    let mut part = json!({
        "inlineData": {
            "mimeType": "application/pdf",
            "data": "AAAA",
            "displayName": "report"
        }
    });
    part[field] = metadata.clone();
    to_bytes(json!({
        "contents": [{
            "role": "user",
            "parts": [{
                "functionResponse": {
                    "name": "fetch_report",
                    "response": {"output": {"$ref": "report"}},
                    "parts": [part]
                }
            }]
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
fn google_part_modality_metadata_cross_provider_transform_is_unsupported() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        for (field, metadata) in modality_metadata_cases() {
            let error = lingua::transform_request(
                google_request_with_part_metadata(field, &metadata),
                target,
                None,
            )
            .expect_err("Google media preprocessing directives have no cross-provider mapping");
            assert_unsupported(&error, field);

            let error = lingua::transform_response(
                google_response_with_part_metadata(field, &metadata),
                target,
            )
            .expect_err("Google media preprocessing directives have no cross-provider mapping");
            assert_unsupported(&error, field);

            let error = lingua::transform_stream_chunk(
                google_response_with_part_metadata(field, &metadata),
                target,
            )
            .expect_err("Google media preprocessing directives have no cross-provider mapping");
            assert_unsupported(&error, field);
        }
    }
}

#[test]
fn google_function_response_part_modality_metadata_cross_provider_transform_is_unsupported() {
    let function_response_fields = [
        "audioMetadata",
        "documentMetadata",
        "spreadsheetMetadata",
        "videoMetadata",
        "mediaResolution",
    ];
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        for (field, metadata) in modality_metadata_cases() {
            if !function_response_fields.contains(&field) {
                continue;
            }
            let error = lingua::transform_request(
                google_request_with_function_response_part_metadata(field, &metadata),
                target,
                None,
            )
            .expect_err("Google media preprocessing directives have no cross-provider mapping");
            assert_unsupported(&error, field);
        }
    }
}

#[test]
fn google_part_modality_metadata_survives_native_passthrough() {
    for (field, metadata) in modality_metadata_cases() {
        let request = google_request_with_part_metadata(field, &metadata);
        let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, request);

        let response = google_response_with_part_metadata(field, &metadata);
        let result = lingua::transform_response(response.clone(), ProviderFormat::Google)
            .expect("a native Google response must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google responses must not be re-serialized");
        };
        assert_eq!(actual, response);

        let chunk = lingua::transform_stream_chunk(response.clone(), ProviderFormat::Google)
            .expect("a native Google stream chunk must pass through");
        let TransformResult::PassThrough(actual) = chunk else {
            panic!("native Google stream chunks must not be re-serialized");
        };
        assert_eq!(actual, response);
    }
}
