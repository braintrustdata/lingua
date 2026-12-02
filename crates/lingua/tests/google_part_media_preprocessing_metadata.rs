use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

/// Input-media preprocessing directives Google executes inside its own stack.
/// Each entry is the part fragment plus the field name a rejection must name.
fn media_preprocessing_parts() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        (
            "documentMetadata",
            json!({
                "fileData": {"fileUri": "gs://bucket/report.pdf", "mimeType": "application/pdf"},
                "documentMetadata": {
                    "startPage": 2,
                    "endPage": 7,
                    "contentLayers": ["PAGE_TEXT"]
                }
            }),
        ),
        (
            "spreadsheetMetadata",
            json!({
                "fileData": {
                    "fileUri": "gs://bucket/book.xlsx",
                    "mimeType": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                },
                "spreadsheetMetadata": {
                    "sheetIndex": 1,
                    "visibleCells": "A1:D20",
                    "contentLayers": ["DATA", "FORMULAS"]
                }
            }),
        ),
        (
            "audioMetadata",
            json!({
                "fileData": {"fileUri": "gs://bucket/talk.mp3", "mimeType": "audio/mpeg"},
                "audioMetadata": {"startOffset": "5s", "endOffset": "65s"}
            }),
        ),
        (
            "videoMetadata",
            json!({
                "fileData": {"fileUri": "gs://bucket/clip.mp4", "mimeType": "video/mp4"},
                "videoMetadata": {"fps": 0.5, "contentLayers": ["FRAMES", "TRANSCRIPT"]}
            }),
        ),
        (
            "mediaResolution",
            json!({
                "fileData": {"fileUri": "gs://bucket/clip.mp4", "mimeType": "video/mp4"},
                "mediaResolution": {"level": "MEDIA_RESOLUTION_HIGH"}
            }),
        ),
    ]
}

/// The same directives carried on `functionResponse.parts`, which the universal
/// tool-result conversion never reads.
fn function_response_part_payloads() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        (
            "mediaResolution",
            json!({"mediaResolution": {"level": "MEDIA_RESOLUTION_LOW"}}),
        ),
        (
            "videoMetadata",
            json!({"videoMetadata": {"contentLayers": ["AUDIO"]}}),
        ),
        (
            "documentMetadata",
            json!({"documentMetadata": {"startPage": 1, "contentLayers": ["PAGE_IMAGE"]}}),
        ),
        (
            "spreadsheetMetadata",
            json!({"spreadsheetMetadata": {"sheetIndex": 0}}),
        ),
        (
            "audioMetadata",
            json!({"audioMetadata": {"startOffset": "1s"}}),
        ),
    ]
}

fn user_request_with_part(part: serde_json::Value) -> Bytes {
    to_bytes(json!({
        "contents": [{"role": "user", "parts": [part]}]
    }))
}

fn model_response_with_part(part: serde_json::Value) -> Bytes {
    to_bytes(json!({
        "candidates": [{
            "index": 0,
            "content": {"role": "model", "parts": [part]},
            "finishReason": "STOP"
        }]
    }))
}

fn function_response_request(part: serde_json::Value) -> Bytes {
    user_request_with_part(json!({
        "functionResponse": {
            "id": "call_0",
            "name": "lookup_invoice",
            "response": {"output": "ok"},
            "parts": [part]
        }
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
fn google_part_media_preprocessing_metadata_cross_provider_transform_is_unsupported() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        for (field, part) in media_preprocessing_parts() {
            let error =
                lingua::transform_request(user_request_with_part(part.clone()), target, None)
                    .expect_err("media preprocessing directives have no cross-provider mapping");
            assert_unsupported(&error, field);

            let error = lingua::transform_response(model_response_with_part(part.clone()), target)
                .expect_err("media preprocessing directives have no cross-provider mapping");
            assert_unsupported(&error, field);

            let error = lingua::transform_stream_chunk(model_response_with_part(part), target)
                .expect_err("media preprocessing directives have no cross-provider stream mapping");
            assert_unsupported(&error, field);
        }
    }
}

#[test]
fn google_function_response_part_media_metadata_cross_provider_transform_is_unsupported() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        for (field, part) in function_response_part_payloads() {
            let error = lingua::transform_request(function_response_request(part), target, None)
                .expect_err("functionResponse part metadata has no cross-provider mapping");
            assert_unsupported(&error, field);
            assert_unsupported(&error, "functionResponse.parts");
        }
    }
}

#[test]
fn google_part_media_preprocessing_metadata_survives_native_passthrough() {
    let mut payloads: Vec<serde_json::Value> = media_preprocessing_parts()
        .into_iter()
        .map(|(_, part)| part)
        .collect();
    payloads.extend(
        function_response_part_payloads()
            .into_iter()
            .map(|(_, part)| {
                json!({
                    "functionResponse": {
                        "id": "call_0",
                        "name": "lookup_invoice",
                        "response": {"output": "ok"},
                        "parts": [part]
                    }
                })
            }),
    );

    for part in payloads {
        let request = user_request_with_part(part.clone());
        let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, request);

        let response = model_response_with_part(part);
        let result = lingua::transform_response(response.clone(), ProviderFormat::Google)
            .expect("a native Google response must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google responses must not be re-serialized");
        };
        assert_eq!(actual, response);
    }
}
