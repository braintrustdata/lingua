use std::collections::HashMap;
use std::sync::Arc;

use braintrust_llm_router::{
    BasetenConfig, ClientHeaders, ClientSettings, HeyGenConfig, ModelCatalog, ModelFlavor,
    ModelSpec, OpenAIConfig, OpenAIProvider, ParallelConfig, PerplexityConfig, ProviderFormat,
    RetryPolicy, RouterBuilder, ScaleDownConfig, TypeSafeConfig, TypeSafeProvider, api_key_auth,
    create_provider,
    serde_json::{self, Value, json},
};
use bytes::Bytes;
use lingua::providers::typesafe::SystemOneResponse;
use reqwest::Url;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn spec(model: &str, provider: &str) -> ModelSpec {
    serde_json::from_value(json!({
        "model": model,
        "format": "typesafe",
        "flavor": "decisions",
        "supports_streaming": false,
        "available_providers": [provider]
    }))
    .unwrap()
}

#[tokio::test]
async fn native_system_one_requests_and_responses() {
    for (vendor, model, base_path, request_path, auth_header, auth_value, extensions) in [
        (
            "baseten",
            "decision-models/baseten-elephant-9b-latest",
            "/proxy/v1/",
            "/proxy/v1/systemone",
            "authorization",
            "Bearer test-key",
            r#", "service_tier":"flex""#,
        ),
        (
            "heygen",
            "heygen-decision-1-turbo",
            "/proxy/v3/models/",
            "/proxy/v3/models/decisions",
            "x-api-key",
            "test-key",
            r#", "assets":{"images":{"photo":{"type":"base64","media_type":"image/png","data":"aW1hZ2U="}},"videos":{"clip":{"type":"asset_id","asset_id":"video-1"}},"audios":{"sound":{"type":"url","url":"https://example.com/audio.mp3"}}}"#,
        ),
        (
            "parallel",
            "parallel-decisions-fast",
            "/proxy",
            "/proxy/v1/decisions",
            "x-api-key",
            "test-key",
            r#", "mode":"fast""#,
        ),
        (
            "perplexity",
            "pplx-decider-latest",
            "/proxy/",
            "/proxy/v1/decisions",
            "authorization",
            "Bearer test-key",
            r#", "mode":"web_grounding""#,
        ),
        (
            "scaledown",
            "classify-1",
            "/proxy/v1",
            "/proxy/v1/scaledown",
            "x-api-key",
            "test-key",
            "",
        ),
    ] {
        let server = MockServer::start().await;
        let endpoint = Url::parse(&format!("{}{base_path}", server.uri())).unwrap();
        let provider =
            create_provider(vendor, Some(&endpoint), None, None, &HashMap::new(), None).unwrap();
        assert_eq!(provider.id(), vendor);
        assert!(
            provider
                .provider_formats()
                .contains(&ProviderFormat::TypeSafe)
        );
        let state = match vendor {
            "baseten" => {
                r#"{"messages":[{"role":"user","content":[{"type":"text","text":"Check this image"},{"type":"image_url","image_url":{"url":"data:image/png;base64,aW1hZ2U="}}]}]}"#
            }
            "perplexity" => {
                r#"["Check this image",{"type":"image_url","image_url":{"url":"data:image/png;base64,aW1hZ2U="}}]"#
            }
            "scaledown" => r#"{"document":"cGRm","document_mime_type":"application/pdf"}"#,
            "heygen" | "parallel" => r#"{"text":"Route this item"}"#,
            other => panic!("unexpected vendor: {other}"),
        };
        let payload = format!(
            r#"{{ "model": "{model}", "state": {state}, "questions": {{"ok":{{"type":"noul","instructions":"Is this valid?"}}}}{extensions} }}"#
        );
        let mut response = json!({
            "model": model,
            "answers": {"ok": {"type": "noul", "noul": 0.9}},
            "usage": {"input_tokens": 12, "output_tokens": 1}
        });
        if vendor == "parallel" {
            response.as_object_mut().unwrap().remove("model");
            response["mode"] = json!("fast");
            response["citations"] = json!([{"url":"https://example.com", "title":"Evidence", "excerpts":["Evidence text"]}]);
        }
        if vendor == "heygen" {
            response["request_id"] = json!("request-1");
            response = json!({"data": response});
        }
        Mock::given(method("POST"))
            .and(path(request_path))
            .and(header(auth_header, auth_value))
            .and(header("content-type", "application/json"))
            .and({
                let expected = payload.clone();
                move |request: &wiremock::Request| request.body == expected.as_bytes()
            })
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(response.to_string(), "application/json"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let bytes = provider
            .complete(
                Bytes::from(payload),
                &api_key_auth("test-key"),
                &spec(model, vendor),
                ProviderFormat::TypeSafe,
                &ClientHeaders::default(),
            )
            .await
            .unwrap();
        let decoded: SystemOneResponse = ::serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded.model, model);
        assert_eq!(decoded.usage.input_tokens, 12);
        assert_eq!(decoded.usage.output_tokens, 1);
        let mut expected = if vendor == "heygen" {
            response["data"].clone()
        } else {
            response
        };
        expected["model"] = json!(model);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
        server.verify().await;
    }
}

#[test]
fn default_endpoints_match_vendor_docs() {
    assert_eq!(
        BasetenConfig::default().endpoint.as_str(),
        "https://inference.baseten.co/v1"
    );
    assert_eq!(
        HeyGenConfig::default().endpoint.as_str(),
        "https://api.heygen.com/"
    );
    assert_eq!(
        ParallelConfig::default().endpoint.as_str(),
        "https://api.parallel.ai/"
    );
    assert_eq!(
        PerplexityConfig::default().endpoint.as_str(),
        "https://api.perplexity.ai/"
    );
    assert_eq!(
        ScaleDownConfig::default().endpoint.as_str(),
        "https://api.scaledown.ai/"
    );
}

#[tokio::test]
async fn factory_routes_decisions_and_keeps_model_override_behavior() {
    for vendor in ["baseten", "heygen", "parallel", "perplexity", "scaledown"] {
        let server = MockServer::start().await;
        let endpoint = Url::parse(&server.uri()).unwrap();
        let provider = create_provider(
            vendor,
            Some(&endpoint),
            None,
            None,
            &HashMap::new(),
            Some(ClientSettings {
                pool_max_idle_per_host: 0,
                ..ClientSettings::default()
            }),
        )
        .unwrap();
        let mut catalog = ModelCatalog::empty();
        let mut model = spec("upstream-model", vendor);
        // Catalogs can describe decision models with a chat format and flavor.
        model.format = ProviderFormat::ChatCompletions;
        model.flavor = ModelFlavor::Chat;
        catalog.insert("catalog-model".into(), model);
        let router = RouterBuilder::new()
            .with_catalog(Arc::new(catalog))
            .with_retry_policy(RetryPolicy {
                max_attempts: 0,
                ..RetryPolicy::default()
            })
            .add_provider_arc(vendor, provider, api_key_auth("test-key"), vec![])
            .build()
            .unwrap();
        let routes = router
            .resolve_provider_routes("catalog-model", ProviderFormat::TypeSafe, &[])
            .unwrap();
        assert_eq!(routes[0].format(), ProviderFormat::TypeSafe);
        let openai_routes = router
            .resolve_provider_routes("catalog-model", ProviderFormat::Decisions, &[])
            .unwrap();
        assert_eq!(
            openai_routes[0].format(),
            if vendor == "baseten" {
                ProviderFormat::Decisions
            } else {
                ProviderFormat::TypeSafe
            }
        );
        for preserve in [false, true] {
            let expected_model = if preserve {
                "client-model"
            } else {
                "upstream-model"
            };
            let payload = r#"{ "model":"client-model", "state":"Text", "questions":{"ok":{"type":"noul","instructions":"Valid?"}} }"#;
            let expected = payload.replace("client-model", expected_model);
            let response = json!({"model": expected_model, "answers":{"ok":{"type":"noul","noul":0.9}}, "usage":{"input_tokens":5,"output_tokens":1}});
            let response = if vendor == "heygen" {
                json!({"data":response})
            } else {
                response
            };
            Mock::given(method("POST"))
                .and(move |request: &wiremock::Request| {
                    if preserve {
                        request.body == expected.as_bytes()
                    } else {
                        serde_json::from_slice::<Value>(&request.body).unwrap()
                            == serde_json::from_str::<Value>(&expected).unwrap()
                    }
                })
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(response.to_string(), "application/json"),
                )
                .expect(1)
                .mount(&server)
                .await;
            let (request, metadata) = router
                .create_decision_request(
                    Bytes::from_static(payload.as_bytes()),
                    &routes[0],
                    preserve,
                    ProviderFormat::TypeSafe,
                )
                .unwrap();
            assert!(metadata.lingua_passthrough);
            let response = router
                .complete_decision(request, &ClientHeaders::default())
                .await
                .unwrap();
            let decoded: SystemOneResponse = ::serde_json::from_slice(&response.response).unwrap();
            assert_eq!(decoded.model, expected_model);
        }
        server.verify().await;
    }
}

#[tokio::test]
async fn existing_openai_paths_remain_available() {
    for vendor in ["baseten", "perplexity"] {
        let server = MockServer::start().await;
        // Keep the existing chat base path, including a proxy prefix.
        let endpoint = Url::parse(&format!("{}/proxy/v1", server.uri())).unwrap();
        let provider =
            create_provider(vendor, Some(&endpoint), None, None, &HashMap::new(), None).unwrap();
        for (format, suffix) in [
            (ProviderFormat::ChatCompletions, "chat/completions"),
            (ProviderFormat::Responses, "responses"),
            (ProviderFormat::Decisions, "decisions"),
        ] {
            if vendor == "perplexity" && format == ProviderFormat::Decisions {
                continue;
            }
            Mock::given(method("POST"))
                .and(path(format!("/proxy/v1/{suffix}")))
                .and(header("authorization", "Bearer test-key"))
                .and(|request: &wiremock::Request| request.body == b"native-openai-body")
                .respond_with(ResponseTemplate::new(200).set_body_string("native-response"))
                .expect(1)
                .mount(&server)
                .await;
            let bytes = provider
                .complete(
                    Bytes::from_static(b"native-openai-body"),
                    &api_key_auth("test-key"),
                    &spec("chat-model", vendor),
                    format,
                    &ClientHeaders::default(),
                )
                .await
                .unwrap();
            assert_eq!(bytes, "native-response");
        }
        server.verify().await;
    }
}

#[tokio::test]
async fn native_extensions_are_preserved_without_inventing_system_one_answers() {
    for (vendor, answer, field) in [
        ("parallel", json!({"type":"refusal"}), "refusal"),
        (
            "parallel",
            json!({"type":"choice","choice":"yes","probabilities":{"yes":1.0}}),
            "confidence",
        ),
        (
            "parallel",
            json!({"type":"score","score":0.0,"legend":{"0":"low"},"probabilities":{"0":1.0}}),
            "confidence",
        ),
        ("perplexity", json!({"type":"locate","spans":[]}), "locate"),
    ] {
        let server = MockServer::start().await;
        let endpoint = Url::parse(&server.uri()).unwrap();
        let provider =
            create_provider(vendor, Some(&endpoint), None, None, &HashMap::new(), None).unwrap();
        Mock::given(method("POST"))
            .and(path("/v1/decisions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(
                    json!({
                        "model":"native-model", "answers":{"result":answer},
                        "usage":{"input_tokens":10,"output_tokens":0}
                    })
                    .to_string(),
                    "application/json",
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let bytes = provider
            .complete(
                Bytes::from_static(br#"{"state":"text","questions":{"result":{"type":"noul"}}}"#),
                &api_key_auth("test-key"),
                &spec("native-model", vendor),
                ProviderFormat::TypeSafe,
                &ClientHeaders::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["answers"]["result"],
            answer
        );
        let error = lingua::transform_decision_response(
            bytes,
            &lingua::DecisionResponseContext::PassThrough {
                format: ProviderFormat::TypeSafe,
            },
        )
        .unwrap_err();
        assert!(matches!(
            error,
            lingua::TransformError::DeserializationFailed(_)
        ));
        assert!(error.to_string().contains(field), "{error}");
    }
}

#[test]
fn vendor_registration_keeps_native_decision_fallbacks() {
    for vendor in ["baseten", "heygen", "parallel", "perplexity", "scaledown"] {
        let router = RouterBuilder::new()
            .with_catalog(Arc::new(ModelCatalog::empty()))
            .add_provider_arc(
                vendor,
                create_provider(vendor, None, None, None, &HashMap::new(), None).unwrap(),
                api_key_auth("vendor-key"),
                vec![],
            )
            .add_provider(
                "typesafe",
                TypeSafeProvider::new(TypeSafeConfig::default()).unwrap(),
                api_key_auth("typesafe-key"),
                vec![],
            )
            .add_provider(
                "openai",
                OpenAIProvider::new(OpenAIConfig::default()).unwrap(),
                api_key_auth("openai-key"),
                vec![],
            )
            .build()
            .unwrap();
        for format in [ProviderFormat::Decisions, ProviderFormat::TypeSafe] {
            let routes = router
                .resolve_provider_routes("jev-unlisted", format, &[])
                .unwrap();
            assert_eq!(routes[0].provider_alias(), "typesafe");
        }
        let routes = router
            .resolve_provider_routes("unlisted", ProviderFormat::Decisions, &[])
            .unwrap();
        assert_eq!(routes[0].provider_alias(), "openai");
    }
}
