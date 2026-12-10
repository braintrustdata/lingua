use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use braintrust_llm_router::{
    BasetenConfig, BoundlessConfig, ClientHeaders, ClientSettings, DigitalOceanConfig, Error,
    HeyGenConfig, LiquidConfig, ModaicConfig, ModelCatalog, ModelFlavor, ModelSpec, OpenAIConfig,
    OpenAIProvider, ParallelConfig, PerplexityConfig, Provider, ProviderFormat, RetryPolicy,
    Router, RouterBuilder, ScaleDownConfig, SubquadraticConfig, TypeSafeConfig, TypeSafeProvider,
    api_key_auth, create_provider,
    serde_json::{self, Value, json},
};
use bytes::Bytes;
use lingua::providers::typesafe::SystemOneResponse;
use reqwest::Url;
use wiremock::matchers::{body_bytes, body_partial_json, header, header_exists, method, path};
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

fn test_provider(alias: &str, endpoint: &Url) -> Arc<dyn Provider> {
    // Tests own separate Tokio runtimes while wiremock reuses server addresses.
    // Do not reuse a pooled connection whose dispatch task belonged to another test.
    create_provider(
        alias,
        Some(endpoint),
        None,
        None,
        &HashMap::new(),
        Some(ClientSettings {
            pool_max_idle_per_host: 0,
            ..ClientSettings::default()
        }),
    )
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
        let provider = test_provider(vendor, &endpoint);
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
                move |request: &wiremock::Request| {
                    if vendor == "parallel" {
                        let mut expected: Value = serde_json::from_str(&expected).unwrap();
                        expected.as_object_mut().unwrap().remove("model");
                        serde_json::from_slice::<Value>(&request.body).unwrap() == expected
                    } else {
                        request.body == expected.as_bytes()
                    }
                }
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
        let provider = test_provider(vendor, &endpoint);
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
        assert_eq!(openai_routes[0].format(), ProviderFormat::TypeSafe);
        for preserve in [false, true] {
            let expected_model = if preserve {
                "client-model"
            } else {
                "upstream-model"
            };
            let payload = r#"{ "model":"client-model", "state":"Text", "questions":{"ok":{"type":"noul","instructions":"Valid?"}} }"#;
            let expected = payload.replace("client-model", expected_model);
            let expected = if vendor == "parallel" {
                let mut body: Value = serde_json::from_str(&expected).unwrap();
                body.as_object_mut().unwrap().remove("model");
                serde_json::to_string(&body).unwrap()
            } else {
                expected
            };
            let response = json!({"model": expected_model, "answers":{"ok":{"type":"noul","noul":0.9}}, "usage":{"input_tokens":5,"output_tokens":1}});
            let response = if vendor == "heygen" {
                json!({"data":response})
            } else {
                response
            };
            Mock::given(method("POST"))
                .and(move |request: &wiremock::Request| {
                    if preserve && vendor != "parallel" {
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
                .up_to_n_times(1)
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
        let provider = test_provider(vendor, &endpoint);
        for (format, suffix) in [
            (ProviderFormat::ChatCompletions, "chat/completions"),
            (ProviderFormat::Responses, "responses"),
        ] {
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
    for (vendor, answer) in [
        ("parallel", json!({"type":"refusal"})),
        (
            "parallel",
            json!({"type":"choice","choice":"yes","probabilities":{"yes":1.0}}),
        ),
        (
            "parallel",
            json!({"type":"score","score":0.0,"legend":{"0":"low"},"probabilities":{"0":1.0}}),
        ),
        ("perplexity", json!({"type":"locate","spans":[]})),
    ] {
        let server = MockServer::start().await;
        let endpoint = Url::parse(&server.uri()).unwrap();
        let provider = test_provider(vendor, &endpoint);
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
        let passthrough = lingua::transform_decision_response(
            bytes.clone(),
            &lingua::DecisionResponseContext::PassThrough {
                format: ProviderFormat::TypeSafe,
            },
        )
        .unwrap();
        assert_eq!(passthrough, bytes);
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

// Native extensions must survive even when they are outside Lingua's typed
// System One adapter. These transports do not translate vendor features.
const VENDORS: &[(&str, &str, &str, &str)] = &[
    (
        "azure_foundry",
        "my-decision-deployment",
        "/providers/microsoft/v1/systemone",
        r#""assets": {"photo": {"type": "image", "format": "png", "data_base64": "aW1hZ2U="}}, "questions": {"visible": {"type": "noul", "instructions": "Is the item visible?"}}"#,
    ),
    (
        "boundless",
        "laya",
        "/v1/systemone",
        r#""max_len": 4096, "questions": {"urgent": {"type": "noul", "instructions": "Is this urgent?"}}"#,
    ),
    (
        "digitalocean",
        "typesafe-jev-1.13.0",
        "/v1/systemone",
        r#""questions": {"rating": {"type": "score", "instructions": "Rate this.", "criteria": [{"label": "low"}, {"label": "high"}]}}"#,
    ),
    (
        "liquid",
        "d1.2-ultra",
        "/decisions/v1/systemone",
        r#""images": [{"mediaType": "image/png", "base64": "aW1hZ2U="}], "audio": [{"mediaType": "audio/wav", "base64": "YXVkaW8="}], "questions": {"visible": {"type": "noul", "instructions": "Is the item visible?"}}"#,
    ),
    (
        "modaic",
        "mo-latest",
        "/api/v1/systemone",
        r#""revision": "main", "capture": false, "reasoning_effort": "high", "questions": {"visible": {"type": "noul", "instructions": "Is the item visible?"}}"#,
    ),
    (
        "subquadratic",
        "subq-snap-1.3",
        "/v1/systemone",
        r#""images": [{"mediaType": "image/png", "base64": "aW1hZ2U="}], "questions": {"visible": {"type": "noul", "instructions": "Is the item visible?"}}"#,
    ),
];

#[tokio::test]
async fn native_system_one_routes_preserve_bodies_and_responses() {
    for &(alias, model, api_path, extras) in VENDORS {
        let server = MockServer::start().await;
        let provider_prefix = api_path.strip_suffix("/v1/systemone").unwrap();
        // Both unversioned and versioned base URLs preserve an optional proxy
        // prefix. Foundry takes a resource endpoint, not a provider API base.
        for (version, preserve_model) in [("", true), ("/v1/", false)] {
            let endpoint_path = if alias == "azure_foundry" {
                "/proxy/".to_string()
            } else {
                format!("/proxy{provider_prefix}{version}")
            };
            let endpoint = Url::parse(&format!("{}{endpoint_path}", server.uri())).unwrap();
            let provider = test_provider(alias, &endpoint);
            assert_eq!(provider.id(), alias);
            assert_eq!(provider.provider_formats(), [ProviderFormat::TypeSafe]);
            let mut catalog = ModelCatalog::empty();
            catalog.insert(model.into(), spec(model, alias));
            let router = Router::builder()
                .with_catalog(Arc::new(catalog))
                .with_retry_policy(RetryPolicy {
                    max_attempts: 0,
                    ..RetryPolicy::default()
                })
                .add_provider_arc(alias, provider, api_key_auth("vendor-test-key"), vec![])
                .build()
                .unwrap();
            let payload = format!(
                "{{ \"model\" : \"client-model\", \"state\": \"Inspect image:photo\", {extras}, \"native_extension\": [1.00, null] }}\n"
            );
            let expected = if preserve_model {
                payload.clone()
            } else {
                payload.replace("client-model", model)
            };
            let response_model = if alias == "azure_foundry" {
                "microsoft-decision-1.1"
            } else {
                model
            };
            let response = format!(
                "{{ \"model\": \"{response_model}\", \"answers\": {{\"result\": {{\"type\": \"noul\", \"noul\": 0.9}}}}, \"usage\": {{\"input_tokens\": 123, \"output_tokens\": 0}}, \"vendor_extension\": true }}\n"
            );
            let auth_header = if alias == "azure_foundry" {
                ("api-key", "vendor-test-key")
            } else {
                ("authorization", "Bearer vendor-test-key")
            };
            let expected_value: serde_json::Value = serde_json::from_str(&expected).unwrap();
            let mock = Mock::given(method("POST"));
            let mock = if preserve_model {
                mock.and(body_bytes(expected.into_bytes()))
            } else {
                mock.and(body_partial_json(json!({"model": model})))
            };
            mock.and(path(format!("/proxy{api_path}")))
                .and(header(auth_header.0, auth_header.1))
                .and(header("content-type", "application/json"))
                .and(header("idempotency-key", "native-request-123"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_raw(response.clone(), "application/json"),
                )
                .expect(1)
                .mount(&server)
                .await;
            let routes = router
                .resolve_provider_routes(model, ProviderFormat::TypeSafe, &[])
                .unwrap();
            assert_eq!(routes.len(), 1);
            assert_eq!(routes[0].provider_alias(), alias);
            assert_eq!(routes[0].format(), ProviderFormat::TypeSafe);
            let (request, metadata) = router
                .create_decision_request(
                    Bytes::from(payload),
                    &routes[0],
                    preserve_model,
                    ProviderFormat::TypeSafe,
                )
                .unwrap();
            assert!(metadata.lingua_passthrough);
            let mut headers = ClientHeaders::default();
            headers.insert_if_allowed("authorization", "Bearer client-key");
            headers.insert_if_allowed("api-key", "client-key");
            headers.insert_if_allowed("idempotency-key", "native-request-123");
            let result = router.complete_decision(request, &headers).await.unwrap();
            assert_eq!(result.raw_response, response);
            assert_eq!(result.response, response);
            let requests = server.received_requests().await.unwrap();
            let sent = requests.last().unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&sent.body).unwrap(),
                expected_value
            );
            assert!(
                std::str::from_utf8(&sent.body)
                    .unwrap()
                    .contains("[1.00, null]")
            );
            if alias == "azure_foundry" {
                assert!(!sent.headers.contains_key("authorization"));
            } else {
                assert!(!sent.headers.contains_key("api-key"));
            }
            server.verify().await;
            server.reset().await;
        }
    }
}

#[tokio::test]
async fn preserves_upstream_errors_and_rejects_chat_and_streaming() {
    for &(alias, model, api_path, _) in VENDORS {
        let server = MockServer::start().await;
        let prefix = if alias == "azure_foundry" {
            ""
        } else {
            api_path.strip_suffix("/v1/systemone").unwrap()
        };
        let endpoint = Url::parse(&format!("{}{prefix}", server.uri())).unwrap();
        let provider = test_provider(alias, &endpoint);
        let auth = api_key_auth("vendor-test-key");
        let spec = spec(model, alias);
        let headers = ClientHeaders::default();
        assert!(matches!(
            provider
                .complete(
                    Bytes::new(),
                    &auth,
                    &spec,
                    ProviderFormat::ChatCompletions,
                    &headers
                )
                .await,
            Err(Error::NoProvider(ProviderFormat::ChatCompletions))
        ));
        assert!(matches!(
            provider
                .complete_stream(
                    Bytes::new(),
                    &auth,
                    &spec,
                    ProviderFormat::TypeSafe,
                    &headers
                )
                .await,
            Err(Error::InvalidRequest(_))
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
        Mock::given(method("POST"))
            .and(path(api_path))
            .and(header_exists("content-type"))
            .respond_with(ResponseTemplate::new(422).set_body_string("invalid questions"))
            .expect(1)
            .mount(&server)
            .await;
        let error = provider
            .complete(
                Bytes::from_static(b"{}"),
                &auth,
                &spec,
                ProviderFormat::TypeSafe,
                &headers,
            )
            .await
            .unwrap_err();
        let Error::Provider {
            provider,
            http: Some(http),
            ..
        } = error
        else {
            panic!("expected upstream HTTP error, got {error:?}");
        };
        assert_eq!(provider, alias);
        assert_eq!(http.status, 422);
        assert_eq!(http.body, "invalid questions");
    }
}

#[test]
fn default_endpoints_and_required_foundry_endpoint() {
    for (endpoint, expected) in [
        (
            BoundlessConfig::default().endpoint,
            "https://api.inference.boundless.network/",
        ),
        (
            DigitalOceanConfig::default().endpoint,
            "https://inference.do-ai.run/",
        ),
        (
            LiquidConfig::default().endpoint,
            "https://api.liquid.ai/decisions",
        ),
        (ModaicConfig::default().endpoint, "https://modaic.dev/api"),
        (
            SubquadraticConfig::default().endpoint,
            "https://api.subq.ai/",
        ),
    ] {
        assert_eq!(endpoint.as_str(), expected);
    }
    assert!(matches!(
        create_provider("azure_foundry", None, None, None, &HashMap::new(), None),
        Err(Error::InvalidRequest(message)) if message.contains("requires endpoint")
    ));
}

#[test]
fn vendor_registration_keeps_native_typesafe_as_the_format_default() {
    let mut builder = Router::builder().with_catalog(Arc::new(ModelCatalog::empty()));
    for &(alias, _, _, _) in VENDORS {
        let endpoint = Url::parse("https://example.com").unwrap();
        let provider =
            create_provider(alias, Some(&endpoint), None, None, &HashMap::new(), None).unwrap();
        builder = builder.add_provider_arc(alias, provider, api_key_auth("key"), vec![]);
    }
    let router = builder
        .add_provider(
            "typesafe",
            TypeSafeProvider::new(TypeSafeConfig::default()).unwrap(),
            api_key_auth("typesafe-key"),
            vec![],
        )
        .build()
        .unwrap();
    let routes = router
        .resolve_provider_routes("jev-unlisted", ProviderFormat::TypeSafe, &[])
        .unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].provider_alias(), "typesafe");
}

#[tokio::test]
async fn transports_preserve_vendor_question_and_answer_extensions() {
    // These vendor-native types are outside the shared TypeSafe adapter. The
    // transport must pass them through without decoding or coercing them.
    for (alias, prefix, question, answer) in [
        (
            "liquid",
            "/decisions",
            r#"{"type":"text","instructions":"Read the name."}"#,
            r#"{"type":"text","text":"Alex","span":[0,4],"found":0.9}"#,
        ),
        (
            "modaic",
            "/api",
            r#"{"type":"number","instructions":"Read the count."}"#,
            r#"{"type":"number","number":3,"variance":0.04,"confidence":0.9}"#,
        ),
    ] {
        let server = MockServer::start().await;
        let endpoint = Url::parse(&format!("{}{prefix}", server.uri())).unwrap();
        let provider = test_provider(alias, &endpoint);
        let payload = format!(
            "{{\"model\":\"native-model\",\"state\":\"Alex has 3 items.\",\"questions\":{{\"value\":{question}}}}}"
        );
        let response = format!(
            "{{\"model\":\"native-model\",\"answers\":{{\"value\":{answer}}},\"usage\":{{\"input_tokens\":10,\"output_tokens\":0}}}}"
        );
        Mock::given(method("POST"))
            .and(path(format!("{prefix}/v1/systemone")))
            .and(header("authorization", "Bearer vendor-test-key"))
            .and(body_bytes(payload.as_bytes()))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(response.clone(), "application/json"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let actual = provider
            .complete(
                Bytes::from(payload),
                &api_key_auth("vendor-test-key"),
                &spec("native-model", alias),
                ProviderFormat::TypeSafe,
                &ClientHeaders::default(),
            )
            .await
            .unwrap();
        assert_eq!(actual, response);
    }
}

#[tokio::test]
async fn decision_providers_include_retry_after() {
    for (alias, api_path) in [
        ("baseten", "/v1/systemone"),
        ("heygen", "/v3/models/decisions"),
        ("parallel", "/v1/decisions"),
        ("perplexity", "/v1/decisions"),
        ("scaledown", "/v1/scaledown"),
    ] {
        let server = MockServer::start().await;
        let endpoint = Url::parse(&server.uri()).unwrap();
        let provider = test_provider(alias, &endpoint);
        Mock::given(method("POST"))
            .and(path(api_path))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "7")
                    .set_body_string("temporarily unavailable"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let error = provider
            .complete(
                Bytes::from_static(b"{}"),
                &api_key_auth("vendor-test-key"),
                &spec("test-model", alias),
                ProviderFormat::TypeSafe,
                &ClientHeaders::default(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::Provider { .. }),
            "{alias}: {error:?}"
        );
        assert_eq!(
            error.retry_after(),
            Some(Duration::from_secs(7)),
            "{alias}: {error:?}"
        );
        assert!(error.is_retryable(), "{alias}: {error:?}");
    }
}

#[tokio::test]
async fn openai_compatible_chat_and_responses_include_retry_after() {
    for alias in ["openai", "baseten", "perplexity"] {
        for (format, api_path) in [
            (ProviderFormat::ChatCompletions, "/v1/chat/completions"),
            (ProviderFormat::Responses, "/v1/responses"),
        ] {
            let server = MockServer::start().await;
            let endpoint = Url::parse(&format!("{}/v1", server.uri())).unwrap();
            let provider = test_provider(alias, &endpoint);
            Mock::given(method("POST"))
                .and(path(api_path))
                .respond_with(
                    ResponseTemplate::new(429)
                        .insert_header("retry-after", "7")
                        .set_body_string("temporarily unavailable"),
                )
                .expect(1)
                .mount(&server)
                .await;
            let error = provider
                .complete(
                    Bytes::from_static(b"{}"),
                    &api_key_auth("vendor-test-key"),
                    &ModelSpec {
                        format,
                        ..spec("test-model", alias)
                    },
                    format,
                    &ClientHeaders::default(),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error, Error::Provider { .. }),
                "{alias} {format:?}: {error:?}"
            );
            assert_eq!(
                error.retry_after(),
                Some(Duration::from_secs(7)),
                "{alias} {format:?}: {error:?}"
            );
            assert!(error.is_retryable(), "{alias} {format:?}: {error:?}");
        }
    }
}

#[tokio::test]
async fn retryable_errors_include_retry_after() {
    for status in [429, 503] {
        for &(alias, model, api_path, _) in VENDORS {
            let server = MockServer::start().await;
            let prefix = if alias == "azure_foundry" {
                ""
            } else {
                api_path.strip_suffix("/v1/systemone").unwrap()
            };
            let endpoint = Url::parse(&format!("{}{prefix}", server.uri())).unwrap();
            let provider = test_provider(alias, &endpoint);
            Mock::given(method("POST"))
                .and(path(api_path))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("retry-after", "7")
                        .set_body_string("temporarily unavailable"),
                )
                .expect(1)
                .mount(&server)
                .await;
            let error = provider
                .complete(
                    Bytes::from_static(b"{}"),
                    &api_key_auth("vendor-test-key"),
                    &spec(model, alias),
                    ProviderFormat::TypeSafe,
                    &ClientHeaders::default(),
                )
                .await
                .unwrap_err();
            assert_eq!(
                error.retry_after(),
                Some(Duration::from_secs(7)),
                "{alias} HTTP {status}: {error:?}"
            );
            assert!(error.is_retryable(), "{alias} HTTP {status}: {error:?}");
        }
    }
}

#[tokio::test]
async fn baseten_openai_decisions_route_uses_system_one() {
    let server = MockServer::start().await;
    let endpoint = Url::parse(&server.uri()).unwrap();
    let provider = test_provider("baseten", &endpoint);
    assert!(
        !provider
            .provider_formats()
            .contains(&ProviderFormat::Decisions)
    );
    let model = "decision-models/baseten-mammoth-27b-latest";
    let mut catalog = ModelCatalog::empty();
    catalog.insert(model.into(), spec(model, "baseten"));
    let router = RouterBuilder::new()
        .with_catalog(Arc::new(catalog))
        .add_provider_arc(
            "baseten",
            provider.clone(),
            api_key_auth("test-key"),
            vec![],
        )
        .build()
        .unwrap();
    let routes = router
        .resolve_provider_routes(model, ProviderFormat::Decisions, &[])
        .unwrap();
    let route = routes
        .iter()
        .find(|route| route.format().is_decision())
        .unwrap();
    assert_eq!(route.format(), ProviderFormat::TypeSafe);
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(wiremock::matchers::body_json(json!({
            "model": model, "state": "A ticket", "questions": {"ok":{"type":"noul", "instructions":"Valid?"}}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model":model, "answers":{"ok":{"type":"noul","noul":0.9}},
            "usage":{"input_tokens":5,"output_tokens":1}
        })))
        .expect(1).mount(&server).await;
    let (request, _) = router.create_decision_request(
        Bytes::from(serde_json::to_vec(&json!({
            "model":model, "input":"A ticket", "questions":[{"type":"predicate", "name":"ok", "instructions":"Valid?"}]
        })).unwrap()), route, false, ProviderFormat::Decisions
    ).unwrap();
    let response = router
        .complete_decision(request, &ClientHeaders::default())
        .await
        .unwrap();
    let response: Value = serde_json::from_slice(&response.response).unwrap();
    assert_eq!(response["answers"][0]["probability"], 0.9);
    let error = provider
        .complete(
            Bytes::from_static(b"{}"),
            &api_key_auth("test-key"),
            &spec(model, "baseten"),
            ProviderFormat::Decisions,
            &ClientHeaders::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        Error::NoProvider(ProviderFormat::Decisions)
    ));
    server.verify().await;
}

#[tokio::test]
async fn parallel_removes_routing_model_and_only_passes_caller_mode() {
    for mode in [None, Some("fast")] {
        let server = MockServer::start().await;
        let provider = test_provider("parallel", &Url::parse(&server.uri()).unwrap());
        let mut expected = json!({"state":{"model":"part of state"},"questions":{"ok":{"type":"noul","instructions":"Valid?"}},"advanced_settings":{"include_excerpts":true}});
        if let Some(mode) = mode {
            expected["mode"] = json!(mode);
        }
        let mut payload = expected.clone();
        payload["model"] = json!("routing-model");
        Mock::given(method("POST"))
            .and(path("/v1/decisions"))
            .and(wiremock::matchers::body_json(expected))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "mode":"fast", "answers":{"ok":{"type":"noul","noul":0.9}},
                "usage":{"input_tokens":5,"output_tokens":0}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let bytes = provider
            .complete(
                Bytes::from(serde_json::to_vec(&payload).unwrap()),
                &api_key_auth("test-key"),
                &spec("routing-model", "parallel"),
                ProviderFormat::TypeSafe,
                &ClientHeaders::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["model"],
            "routing-model"
        );
        server.verify().await;
    }
}

#[tokio::test]
async fn perplexity_rejects_assets_before_sending() {
    let server = MockServer::start().await;
    let provider = test_provider("perplexity", &Url::parse(&server.uri()).unwrap());
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    for assets in [
        json!({"__lingua_image_0__":{"type":"image","format":"png","data_base64":"aW1hZ2U="}}),
        json!({}),
        Value::Null,
    ] {
        let payload = json!({
            "model":"pplx-decider-latest", "state":[{"type":"image","image":"__lingua_image_0__"}],
            "assets": assets, "questions":{"ok":{"type":"noul","instructions":"Valid?"}}
        });
        let error = provider
            .complete(
                Bytes::from(serde_json::to_vec(&payload).unwrap()),
                &api_key_auth("test-key"),
                &spec("pplx-decider-latest", "perplexity"),
                ProviderFormat::TypeSafe,
                &ClientHeaders::default(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::InvalidRequest(ref reason) if reason.contains("assets") && reason.contains("image_url")),
            "{error}"
        );
    }
    server.verify().await;
}
