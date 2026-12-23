use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

fn google_request_with_media_metadata() -> Bytes {
    to_bytes(json!({
        "contents": [{
            "role": "user",
            "parts": [
                {"text": "Summarize pages 2-5 of this report."},
                {
                    "fileData": {
                        "fileUri": "https://example.com/report.pdf",
                        "mimeType": "application/pdf"
                    },
                    "documentMetadata": {
                        "startPage": 2,
                        "endPage": 5,
                        "contentLayers": ["PAGE_TEXT"]
                    }
                }
            ]
        }]
    }))
}

fn google_response_with_media_metadata() -> Bytes {
    to_bytes(json!({
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": [{
                    "inlineData": {"mimeType": "audio/wav", "data": "AAAA"},
                    "audioMetadata": {"startOffset": "1s", "endOffset": "9s"}
                }]
            },
            "finishReason": "STOP"
        }]
    }))
}

fn google_request_with_image_reference_type() -> Bytes {
    to_bytes(json!({
        "contents": [{
            "role": "user",
            "parts": [
                {"text": "Replace the masked region with a blue sky."},
                {
                    "inlineData": {"mimeType": "image/png", "data": "AAAA"},
                    "imageMetadata": {"referenceType": "BASE_IMAGE"}
                },
                {
                    "inlineData": {"mimeType": "image/png", "data": "BBBB"},
                    "imageMetadata": {"referenceType": "MASK"}
                }
            ]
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
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        let error = lingua::transform_request(google_request_with_media_metadata(), target, None)
            .expect_err("document preprocessing metadata has no cross-provider mapping");
        assert_unsupported(&error, "documentMetadata");

        let error = lingua::transform_response(google_response_with_media_metadata(), target)
            .expect_err("audio preprocessing metadata has no cross-provider mapping");
        assert_unsupported(&error, "audioMetadata");

        let error = lingua::transform_stream_chunk(google_response_with_media_metadata(), target)
            .expect_err("audio preprocessing metadata has no cross-provider stream mapping");
        assert_unsupported(&error, "audioMetadata");
    }
}

#[test]
fn google_part_image_reference_type_cross_provider_transform_is_unsupported() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        let error =
            lingua::transform_request(google_request_with_image_reference_type(), target, None)
                .expect_err("an image editing role has no cross-provider mapping");
        assert_unsupported(&error, "imageMetadata");
    }
}

#[test]
fn google_part_media_metadata_survives_native_passthrough() {
    for payload in [
        google_request_with_media_metadata(),
        google_request_with_image_reference_type(),
    ] {
        let result = lingua::transform_request(payload.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, payload);
    }

    let response = google_response_with_media_metadata();
    let result = lingua::transform_response(response.clone(), ProviderFormat::Google)
        .expect("a native Google response must pass through");
    let TransformResult::PassThrough(actual) = result.result else {
        panic!("native Google responses must not be re-serialized");
    };
    assert_eq!(actual, response);
}
