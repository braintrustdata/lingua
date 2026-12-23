use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn google_request_with_cache_control() -> Bytes {
    Bytes::from(
        serde_json::to_vec(&json!({
            "contents": [{
                "role": "user",
                "parts": [{"text": "Answer without reusing the cached prefix."}]
            }],
            "cacheControl": {"mode": "OFF"}
        }))
        .expect("payload serializes"),
    )
}

fn assert_unsupported(error: &TransformError) {
    let TransformError::ToUniversalFailed(reason) = error else {
        panic!("expected a to-universal conversion failure, got {error:?}");
    };
    assert!(
        reason.contains("Unsupported mapping"),
        "rejection must use the unsupported-mapping category: {reason}"
    );
    assert!(
        reason.contains("cacheControl"),
        "rejection must name cacheControl: {reason}"
    );
}

#[test]
fn google_request_cache_control_cross_provider_transform_is_unsupported() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        let error = lingua::transform_request(google_request_with_cache_control(), target, None)
            .expect_err("a request-level prefix cache opt-out has no cross-provider mapping");
        assert_unsupported(&error);
    }
}

#[test]
fn google_request_cache_control_survives_native_passthrough() {
    let request = google_request_with_cache_control();
    let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
        .expect("a native Google request must pass through");
    let TransformResult::PassThrough(actual) = result.result else {
        panic!("native Google requests must not be re-serialized");
    };
    assert_eq!(actual, request);
}
