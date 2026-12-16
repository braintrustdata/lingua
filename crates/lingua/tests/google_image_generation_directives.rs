use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

fn google_request_with_image_config(image_config: serde_json::Value) -> Bytes {
    to_bytes(json!({
        "contents": [{"role": "user", "parts": [{"text": "A cat on a sofa."}]}],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": image_config,
            "responseFormat": {"image": {"mimeType": "IMAGE_PNG"}}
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
fn google_image_generation_directives_cross_provider_transform_is_unsupported() {
    let cases = [
        ("background", json!({"background": "TRANSPARENT"})),
        ("task", json!({"task": "UPSCALE"})),
        (
            "task",
            json!({"aspectRatio": "1:1", "task": "SVG_LAYERING"}),
        ),
    ];
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        for (field, image_config) in &cases {
            let error = lingua::transform_request(
                google_request_with_image_config(image_config.clone()),
                target,
                None,
            )
            .expect_err("Google image pipeline directives have no cross-provider mapping");
            assert_unsupported(&error, field);
        }
    }
}

#[test]
fn google_image_generation_directives_survive_native_passthrough() {
    for image_config in [
        json!({"background": "OPAQUE"}),
        json!({"aspectRatio": "1:1", "task": "UPSCALE"}),
    ] {
        let request = google_request_with_image_config(image_config);
        let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, request);
    }
}

#[test]
fn google_image_config_without_pipeline_directives_still_transforms() {
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        lingua::transform_request(
            google_request_with_image_config(json!({"aspectRatio": "1:1", "imageSize": "2K"})),
            target,
            Some("claude-opus-4-5"),
        )
        .expect("image sizing alone must not be rejected");
    }
}
