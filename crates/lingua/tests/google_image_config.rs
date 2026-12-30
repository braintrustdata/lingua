use lingua::{
    Bytes, ProviderFormat, TransformError, TransformResult, serde_json, serde_json::json,
};

fn to_bytes(value: serde_json::Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).expect("payload serializes"))
}

/// `background` and `task` route the request into a specific Google-hosted image
/// pipeline, unlike the purely geometric `aspectRatio` / `imageSize` siblings.
fn image_pipeline_configs() -> Vec<serde_json::Value> {
    vec![
        json!({"background": "TRANSPARENT"}),
        json!({"task": "UPSCALE"}),
        json!({"task": "SVG_LAYERING", "background": "OPAQUE", "aspectRatio": "1:1"}),
    ]
}

fn google_request_with(image_config: &serde_json::Value) -> Bytes {
    to_bytes(json!({
        "contents": [{"role": "user", "parts": [{"text": "Generate a tiny red dot."}]}],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": image_config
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
        reason.contains("imageConfig"),
        "rejection must name imageConfig: {reason}"
    );
}

#[test]
fn google_image_config_cross_provider_transform_is_unsupported() {
    for image_config in image_pipeline_configs() {
        for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
            let error = lingua::transform_request(google_request_with(&image_config), target, None)
                .expect_err("Google image pipeline selection has no cross-provider mapping");
            assert_unsupported(&error);
        }
    }
}

#[test]
fn google_image_config_survives_native_passthrough() {
    for image_config in image_pipeline_configs() {
        let request = google_request_with(&image_config);
        let result = lingua::transform_request(request.clone(), ProviderFormat::Google, None)
            .expect("a native Google request must pass through");
        let TransformResult::PassThrough(actual) = result.result else {
            panic!("native Google requests must not be re-serialized");
        };
        assert_eq!(actual, request);
    }
}

#[test]
fn google_image_output_geometry_still_transforms_cross_provider() {
    // Only the pipeline selectors are provider-only; aspect ratio and size are
    // untouched by this guard and must keep converting as before.
    let request = to_bytes(json!({
        "model": "gemini-3-pro-image-preview",
        "contents": [{"role": "user", "parts": [{"text": "Generate a tiny red dot."}]}],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": {"aspectRatio": "1:1", "imageSize": "1K"}
        }
    }));
    for target in [ProviderFormat::Anthropic, ProviderFormat::ChatCompletions] {
        lingua::transform_request(request.clone(), target, None)
            .expect("image output geometry must not be rejected");
    }
}
