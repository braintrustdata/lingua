use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

fn google_request_with_text_normalization(mode: &str) -> Bytes {
    to_bytes(json!({
        "contents": [{"role": "user", "parts": [{"text": "Read 42 Main St aloud."}]}],
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {
                "languageCode": "en-US",
                "textNormalization": mode
            }
        }
    }))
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
        reason.contains("textNormalization"),
        "rejection must name textNormalization: {reason}"
    );
}

#[test]
fn google_speech_text_normalization_cross_provider_transform_is_unsupported() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        for mode in ["ENABLED", "DISABLED", "AUTO"] {
            let error = lingua::transform_request(
                google_request_with_text_normalization(mode),
                target,
                None,
            )
            .expect_err("synthesis-time text normalization has no cross-provider mapping");
            assert_unsupported(&error);
        }
    }
}

#[test]
fn google_speech_text_normalization_survives_native_passthrough() {
    let request = google_request_with_text_normalization("DISABLED");
    let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
        .expect("a native Google request must pass through");
    let TransformResult::PassThrough(actual) = result.result else {
        panic!("native Google requests must not be re-serialized");
    };
    assert_eq!(actual, request);
}

#[test]
fn google_speech_config_without_text_normalization_still_transforms() {
    let request = to_bytes(json!({
        "contents": [{"role": "user", "parts": [{"text": "Read this aloud."}]}],
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {"languageCode": "en-US"}
        }
    }));
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        lingua::transform_request(request.clone(), target, Some("claude-opus-4-5"))
            .expect("a speech config without provider-only directives must not be rejected");
    }
}
