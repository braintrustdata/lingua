use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

/// No `voiceConfig.voice` here: the pre-existing speech guard was voice-only, so
/// this payload is what used to slip through and lose the synthesis toggle.
fn google_request_with_text_normalization() -> Bytes {
    to_bytes(json!({
        "contents": [{"role": "user", "parts": [{"text": "Read this aloud."}]}],
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {
                "languageCode": "en-US",
                "textNormalization": "DISABLED"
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
        let error =
            lingua::transform_request(google_request_with_text_normalization(), target, None)
                .expect_err("Google speech text normalization has no cross-provider mapping");
        assert_unsupported(&error);
    }
}

#[test]
fn google_speech_text_normalization_survives_native_passthrough() {
    let request = google_request_with_text_normalization();
    let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
        .expect("a native Google request must pass through");
    let TransformResult::PassThrough(actual) = result.result else {
        panic!("native Google requests must not be re-serialized");
    };
    assert_eq!(actual, request);
}
