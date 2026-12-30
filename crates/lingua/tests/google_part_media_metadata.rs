use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

/// Each media-ingestion directive Google attaches to a `Part`, paired with the
/// wire name the rejection must name.
fn media_metadata_parts() -> Vec<(serde_json::Value, &'static str)> {
    vec![
        (
            json!({
                "fileData": {"fileUri": "gs://bucket/call.mp3", "mimeType": "audio/mpeg"},
                "audioMetadata": {"startOffset": "1.5s", "endOffset": "9s"}
            }),
            "audioMetadata",
        ),
        (
            json!({
                "fileData": {"fileUri": "gs://bucket/report.pdf", "mimeType": "application/pdf"},
                "documentMetadata": {
                    "startPage": 2,
                    "endPage": 7,
                    "contentLayers": ["PAGE_TEXT"]
                }
            }),
            "documentMetadata",
        ),
        (
            json!({
                "inlineData": {"mimeType": "image/png", "data": "AAAA"},
                "imageMetadata": {"referenceType": "MASK"}
            }),
            "imageMetadata",
        ),
        (
            json!({
                "fileData": {
                    "fileUri": "gs://bucket/book.xlsx",
                    "mimeType": "application/vnd.ms-excel"
                },
                "spreadsheetMetadata": {
                    "sheetIndex": 1,
                    "visibleCells": "A1:D10",
                    "contentLayers": ["FORMULAS", "VISUAL"]
                }
            }),
            "spreadsheetMetadata",
        ),
        (
            json!({
                "fileData": {"fileUri": "gs://bucket/clip.mp4", "mimeType": "video/mp4"},
                "videoMetadata": {"contentLayers": ["TRANSCRIPT"]}
            }),
            "videoMetadata.contentLayers",
        ),
    ]
}

fn google_request_with(part: &serde_json::Value) -> Bytes {
    to_bytes(json!({
        "contents": [{
            "role": "user",
            "parts": [{"text": "Summarize this."}, part]
        }]
    }))
}

fn google_response_with(part: &serde_json::Value) -> Bytes {
    to_bytes(json!({
        "candidates": [{
            "index": 0,
            "content": {"role": "model", "parts": [part]},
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
fn google_part_media_metadata_cross_provider_transform_is_unsupported() {
    for (part, field) in media_metadata_parts() {
        for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
            let error = lingua::transform_request(google_request_with(&part), target, None)
                .expect_err("Google media ingestion directives have no cross-provider mapping");
            assert_unsupported(&error, field);

            let error = lingua::transform_response(google_response_with(&part), target)
                .expect_err("Google media ingestion directives have no cross-provider mapping");
            assert_unsupported(&error, field);

            let error = lingua::transform_stream_chunk(google_response_with(&part), target)
                .expect_err("Google media ingestion directives have no cross-provider mapping");
            assert_unsupported(&error, field);
        }
    }
}

#[test]
fn google_part_media_metadata_survives_native_passthrough() {
    for (part, _) in media_metadata_parts() {
        let request = google_request_with(&part);
        let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, request);

        let response = google_response_with(&part);
        let result = lingua::transform_response(response.clone(), ProviderFormat::Google)
            .expect("a native Google response must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google responses must not be re-serialized");
        };
        assert_eq!(actual, response);
    }
}
