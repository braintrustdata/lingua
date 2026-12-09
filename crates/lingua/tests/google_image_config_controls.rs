use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

fn google_request_with_background() -> Bytes {
    to_bytes(json!({
        "model": "gemini-2.5-flash-image",
        "contents": [{"role": "user", "parts": [{"text": "Generate a logo."}]}],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": {"aspectRatio": "1:1", "background": "TRANSPARENT"}
        }
    }))
}

fn google_request_with_task() -> Bytes {
    to_bytes(json!({
        "model": "gemini-2.5-flash-image",
        "contents": [{"role": "user", "parts": [{"text": "Make this sharper."}]}],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": {"task": "UPSCALE"}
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
fn google_image_config_controls_cross_provider_transform_is_unsupported() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        let error = lingua::transform_request(google_request_with_background(), target, None)
            .expect_err("hosted image background control has no cross-provider mapping");
        assert_unsupported(&error, "generationConfig.imageConfig.background");

        let error = lingua::transform_request(google_request_with_task(), target, None)
            .expect_err("hosted image task control has no cross-provider mapping");
        assert_unsupported(&error, "generationConfig.imageConfig.task");
    }
}

#[test]
fn google_image_config_controls_survive_native_passthrough() {
    for request in [google_request_with_background(), google_request_with_task()] {
        let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, request);
    }
}
