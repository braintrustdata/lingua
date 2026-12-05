use std::sync::Arc;

use braintrust_llm_router::{
    AuthConfig, ClientHeaders, ClientSettings, Error, ModelCatalog, ModelFlavor, ModelSpec,
    OpenAIConfig, OpenAIProvider, ProviderFormat, RetryPolicy, Router, RouterBuilder,
    TypeSafeConfig, TypeSafeProvider,
    serde_json::{self, Value, json},
};
use bytes::Bytes;
use reqwest::Url;
use wiremock::matchers::{body_json, body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn spec(model: &str, format: ProviderFormat, flavor: ModelFlavor, provider: &str) -> ModelSpec {
    ModelSpec {
        model: model.into(),
        format,
        flavor,
        display_name: None,
        parent: None,
        input_cost_per_mil_tokens: None,
        output_cost_per_mil_tokens: None,
        input_cache_read_cost_per_mil_tokens: None,
        input_cache_write_cost_per_mil_tokens: None,
        input_cache_write_5m_cost_per_mil_tokens: None,
        input_cache_write_1h_cost_per_mil_tokens: None,
        pricing: None,
        multimodal: None,
        reasoning: None,
        max_input_tokens: None,
        max_output_tokens: None,
        supports_streaming: false,
        extra: Default::default(),
        available_providers: vec![provider.into()],
        retired: None,
        providers: None,
    }
}

fn auth(key: &str) -> AuthConfig {
    AuthConfig::ApiKey {
        key: key.into(),
        header: Some("authorization".into()),
        prefix: Some("Bearer".into()),
    }
}

fn router(server: &MockServer) -> Router {
    router_with(Url::parse(&server.uri()).unwrap(), |_| {})
}

fn router_with(base: Url, configure: impl FnOnce(&mut TypeSafeConfig)) -> Router {
    let client_settings = ClientSettings {
        pool_max_idle_per_host: 0,
        ..ClientSettings::default()
    };
    let mut typesafe = TypeSafeConfig {
        endpoint: base.clone(),
        ..TypeSafeConfig::default()
    };
    configure(&mut typesafe);
    let mut catalog = ModelCatalog::empty();
    for model in ["jev-latest", "braintrust/jev-latest"] {
        catalog.insert(
            model.into(),
            spec(
                model,
                ProviderFormat::TypeSafe,
                ModelFlavor::Decisions,
                "typesafe",
            ),
        );
    }
    catalog.insert(
        "native-jev-as-chat".into(),
        spec(
            "native-jev-as-chat",
            ProviderFormat::ChatCompletions,
            ModelFlavor::Chat,
            "typesafe",
        ),
    );
    catalog.insert(
        "gpt-6-luna".into(),
        spec(
            "gpt-6-luna",
            ProviderFormat::ChatCompletions,
            ModelFlavor::Chat,
            "openai",
        ),
    );
    RouterBuilder::new()
        .with_catalog(Arc::new(catalog))
        .with_retry_policy(RetryPolicy {
            max_attempts: 0,
            ..RetryPolicy::default()
        })
        .add_provider(
            "typesafe",
            TypeSafeProvider::new_with_client_settings(typesafe, client_settings.clone()).unwrap(),
            auth("typesafe-key"),
            vec![ProviderFormat::TypeSafe],
        )
        .add_provider(
            "openai",
            OpenAIProvider::new_with_client_settings(
                OpenAIConfig {
                    endpoint: base.join("v1").unwrap(),
                    ..OpenAIConfig::default()
                },
                client_settings,
            )
            .unwrap(),
            auth("openai-key"),
            vec![ProviderFormat::ChatCompletions],
        )
        .build()
        .unwrap()
}

fn body(value: Value) -> Bytes {
    Bytes::from(serde_json::to_vec(&value).unwrap())
}

async fn decide(
    router: &Router,
    model: &str,
    request: Value,
) -> braintrust_llm_router::Result<Value> {
    let routes = router.resolve_provider_routes(model, ProviderFormat::Decisions, &[])?;
    let (prepared, metadata) = router.create_decision_request(
        body(request),
        &routes[0],
        false,
        ProviderFormat::Decisions,
    )?;
    assert_eq!(metadata.detected_input_format, ProviderFormat::Decisions);
    let response = router
        .complete_decision(prepared, &ClientHeaders::default())
        .await?;
    Ok(serde_json::from_slice(&response.response).unwrap())
}

fn scorer_request(model: &str) -> Value {
    json!({
        "model": model,
        "input": [
            {"role": "system", "content": "Grade the answer."},
            {"role": "user", "content": "2 + 2 = 4"}
        ],
        "questions": [{
            "type": "choice",
            "name": "score",
            "instructions": "Pick the grade.",
            "choices": [{"value": "A"}, {"value": "B"}]
        }]
    })
}

#[tokio::test]
async fn routes_typesafe_models_through_system_one() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .and(header("authorization", "Bearer typesafe-key"))
        .and(body_json(json!({
            "model": "jev-latest",
            "state": {"messages": [
                {"role": "system", "content": "Grade the answer."},
                {"role": "user", "content": "2 + 2 = 4"}
            ]},
            "questions": {"score": {
                "type": "choice",
                "instructions": "Pick the grade.",
                "criteria": {"A": null, "B": null}
            }}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.14.0",
            "answers": {"score": {
                "type": "choice",
                "choice": "A",
                "confidence": 0.75,
                "probabilities": {"A": 0.875, "B": 0.125}
            }},
            "usage": {"input_tokens": 30, "output_tokens": 1}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let response = decide(&router(&server), "jev-latest", scorer_request("jev-latest"))
        .await
        .unwrap();
    assert_eq!(
        response,
        json!({
            "model": "jev-1.14.0",
            "answers": [{
                "type": "choice",
                "name": "score",
                "choice": "A",
                "confidence": 0.75,
                "probabilities": [
                    {"value": "A", "probability": 0.875},
                    {"value": "B", "probability": 0.125}
                ]
            }],
            "usage": {
                "input_tokens": 30,
                "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
                "output_tokens": 1,
                "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": 31
            }
        })
    );
}

#[tokio::test]
async fn applies_typesafe_header_defaults_and_request_overrides() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.14.0",
            "answers": {"score": {"type": "choice", "choice": "A", "confidence": 1.0,
                "probabilities": {"A": 1.0, "B": 0.0}}},
            "usage": {"input_tokens": 30, "output_tokens": 1}
        })))
        .expect(3)
        .mount(&server)
        .await;
    let base = Url::parse(&server.uri()).unwrap();
    decide(&router(&server), "jev-latest", scorer_request("jev-latest"))
        .await
        .unwrap();
    let router = router_with(base, |config| config.danger_zone_long_context = true);
    decide(&router, "jev-latest", scorer_request("jev-latest"))
        .await
        .unwrap();
    let routes = router
        .resolve_provider_routes("jev-latest", ProviderFormat::Decisions, &[])
        .unwrap();
    let (prepared, _) = router
        .create_decision_request(
            body(scorer_request("jev-latest")),
            &routes[0],
            false,
            ProviderFormat::Decisions,
        )
        .unwrap();
    let prepared = prepared.with_params(
        serde_json::from_value(json!({
            "extras": {"typesafe": {"long_context": false, "images": true}}
        }))
        .unwrap(),
    );
    router
        .complete_decision(prepared, &ClientHeaders::default())
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let flags = |index: usize| {
        [
            "typesafe-danger-zone-images",
            "typesafe-danger-zone-long-context",
        ]
        .map(|name| {
            requests[index]
                .headers
                .get(name)
                .map(|value| value.to_str().unwrap().to_string())
        })
    };
    assert_eq!(flags(0), [None, None]);
    assert_eq!(flags(1), [None, Some("true".to_string())]);
    assert_eq!(flags(2), [Some("true".to_string()), None]);
}

#[tokio::test]
async fn preserves_status_when_decision_error_bodies_cannot_be_read() {
    for model in ["jev-latest", "gpt-6-luna"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 64 * 1024];
            let _ = socket.read(&mut request).await.unwrap();
            socket.write_all(b"HTTP/1.1 429 Too Many Requests\r\ncontent-length: 100\r\nretry-after: 7\r\n\r\n{\"detail\"").await.unwrap();
        });
        let error = decide(&router_with(base, |_| {}), model, scorer_request(model))
            .await
            .unwrap_err();
        let Error::Provider {
            http: Some(http), ..
        } = error
        else {
            panic!("expected upstream HTTP error: {error}");
        };
        assert_eq!(http.status, 429);
        assert!(
            http.body.contains("failed to read response body"),
            "{}",
            http.body
        );
        assert!(http.headers.contains(&("retry-after".into(), "7".into())));
    }
}

#[tokio::test]
async fn typesafe_providers_serve_decisions_for_chat_described_models() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.14.0",
            "answers": {"score": {"type": "choice", "choice": "B", "confidence": 0.5,
                "probabilities": {"A": 0.25, "B": 0.75}}},
            "usage": {"input_tokens": 30, "output_tokens": 1}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let router = router(&server);
    let routes = router
        .resolve_provider_routes("native-jev-as-chat", ProviderFormat::Decisions, &[])
        .unwrap();
    assert_eq!(routes[0].provider_alias(), "typesafe");
    assert_eq!(routes[0].format(), ProviderFormat::TypeSafe);
    let response = decide(
        &router,
        "native-jev-as-chat",
        scorer_request("native-jev-as-chat"),
    )
    .await
    .unwrap();
    assert_eq!(response["answers"][0]["choice"], json!("B"));
}

#[tokio::test]
async fn passes_openai_decisions_through_unchanged() {
    let server = MockServer::start().await;
    let request = json!({
        "model": "gpt-6-luna",
        "input": "I was charged twice.",
        "questions": [{"type": "predicate", "name": "billing", "instructions": "Is this about billing?"}],
        "prompt_cache_key": "support"
    });
    let decision = json!({
        "model": "gpt-6-luna",
        "answers": [{"type": "predicate", "name": "billing", "probability": 0.97}],
        "usage": {
            "input_tokens": 40,
            "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
            "output_tokens": 0,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 40
        }
    });
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .and(header("authorization", "Bearer openai-key"))
        .and(body_json(request.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(decision.clone()))
        .expect(1)
        .mount(&server)
        .await;

    let response = decide(&router(&server), "gpt-6-luna", request)
        .await
        .unwrap();
    assert_eq!(response, decision);
}

#[tokio::test]
async fn surfaces_upstream_decision_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "detail": "max_tokens_exceeded"
        })))
        .mount(&server)
        .await;

    let error = decide(&router(&server), "jev-latest", scorer_request("jev-latest"))
        .await
        .unwrap_err();
    let Error::Provider { provider, http, .. } = error else {
        panic!("expected a provider error, got {error:?}");
    };
    assert_eq!(provider, "typesafe");
    let http = http.expect("upstream HTTP error");
    assert_eq!(http.status, 400);
    assert!(http.body.contains("max_tokens_exceeded"));
}

#[tokio::test]
async fn rejects_chat_requests_for_decision_models() {
    let server = MockServer::start().await;
    let router = router(&server);
    for model in ["jev-latest", "native-jev-as-chat"] {
        let routes = router
            .resolve_provider_routes(model, ProviderFormat::ChatCompletions, &[])
            .unwrap();
        let error = router
            .create_request(
                body(json!({"model": model, "messages": [{"role": "user", "content": "hi"}]})),
                ProviderFormat::ChatCompletions,
                &routes[0],
                false,
            )
            .await
            .err()
            .expect("chat request is rejected");
        assert!(
            error
                .to_string()
                .contains("only supports decision requests"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn rejects_decisions_for_openai_compatible_providers() {
    let mut catalog = ModelCatalog::empty();
    catalog.insert(
        "together-model".into(),
        spec(
            "together-model",
            ProviderFormat::ChatCompletions,
            ModelFlavor::Chat,
            "together",
        ),
    );
    let router = RouterBuilder::new()
        .with_catalog(Arc::new(catalog))
        .add_provider(
            "together",
            OpenAIProvider::new(OpenAIConfig::default())
                .unwrap()
                .with_provider_alias("together"),
            auth("together-key"),
            vec![ProviderFormat::ChatCompletions],
        )
        .build()
        .unwrap();
    let routes = router
        .resolve_provider_routes("together-model", ProviderFormat::Decisions, &[])
        .unwrap();
    let error = router
        .create_decision_request(
            body(scorer_request("together-model")),
            &routes[0],
            false,
            ProviderFormat::Decisions,
        )
        .err()
        .expect("Decisions request is rejected before sending upstream");
    assert!(matches!(error, Error::InvalidRequest(_)), "{error}");
}

#[tokio::test]
async fn rejects_decision_requests_the_route_cannot_serve() {
    let server = MockServer::start().await;
    let router = router(&server);
    let error = decide(
        &router,
        "jev-latest",
        json!({
            "model": "jev-latest",
            "input": [{"role": "user", "content": [
                {"type": "input_image", "image_url": "https://example.com/a.png"}
            ]}],
            "questions": [{"type": "predicate", "instructions": "Damaged?"}]
        }),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("image content"), "{error}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn rewrites_decision_body_model_unless_preserved() {
    for (preserve_body_model, upstream_model) in
        [(false, "native-jev-as-chat"), (true, "jev-latest")]
    {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .and(body_partial_json(json!({"model": upstream_model})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "model": "jev-1.14.0",
                "answers": {"score": {"type": "choice", "choice": "A", "confidence": 1.0,
                    "probabilities": {"A": 1.0, "B": 0.0}}},
                "usage": {"input_tokens": 30, "output_tokens": 1}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let router = router(&server);
        let routes = router
            .resolve_provider_routes("native-jev-as-chat", ProviderFormat::Decisions, &[])
            .unwrap();
        let (prepared, _) = router
            .create_decision_request(
                body(scorer_request("jev-latest")),
                &routes[0],
                preserve_body_model,
                ProviderFormat::Decisions,
            )
            .unwrap();
        router
            .complete_decision(prepared, &ClientHeaders::default())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn routes_uncatalogued_jev_to_typesafe_when_openai_is_available() {
    let server = MockServer::start().await;
    let router = router(&server);
    for model in ["jev-unlisted", "braintrust/jev-unlisted"] {
        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::Decisions,
                &["openai".into(), "typesafe".into()],
            )
            .unwrap();
        assert_eq!(routes[0].provider_alias(), "typesafe");
        assert_eq!(routes[0].model(), "jev-unlisted");
    }
}

#[tokio::test]
async fn routes_google_decisions_with_native_passthrough() {
    use braintrust_llm_router::{GoogleConfig, GoogleProvider};
    let server = MockServer::start().await;
    let request = Bytes::from_static(include_bytes!(
        "../../../payloads/snapshots/geminiDecisionRequest/google-decisions/request.json"
    ));
    let response = include_str!(
        "../../../payloads/snapshots/geminiDecisionRequest/google-decisions/response.json"
    );
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .and(header("x-goog-api-key", "google-key"))
        .and(wiremock::matchers::body_bytes(request.to_vec()))
        .respond_with(ResponseTemplate::new(200).set_body_string(response))
        .expect(1)
        .mount(&server)
        .await;
    let mut catalog = ModelCatalog::empty();
    // Existing model metadata can describe the Google model with its chat format.
    catalog.insert(
        "gemini-decision-1".into(),
        spec(
            "gemini-decision-1",
            ProviderFormat::Google,
            ModelFlavor::Decisions,
            "google",
        ),
    );
    let router = RouterBuilder::new()
        .with_catalog(Arc::new(catalog))
        .add_provider(
            "google",
            GoogleProvider::new(GoogleConfig {
                endpoint: Url::parse(&format!("{}/v1beta/", server.uri())).unwrap(),
                timeout: None,
            })
            .unwrap(),
            auth("google-key"),
            vec![ProviderFormat::Google],
        )
        .build()
        .unwrap();
    let routes = router
        .resolve_provider_routes("gemini-decision-1", ProviderFormat::GoogleDecisions, &[])
        .unwrap();
    assert_eq!(routes[0].format(), ProviderFormat::GoogleDecisions);
    assert_eq!(routes[0].provider_alias(), "google");
    let (prepared, metadata) = router
        .create_decision_request(request, &routes[0], false, ProviderFormat::GoogleDecisions)
        .unwrap();
    assert!(metadata.lingua_passthrough);
    let result = router
        .complete_decision(prepared, &ClientHeaders::default())
        .await
        .unwrap();
    assert_eq!(result.response, response.as_bytes());
}

#[tokio::test]
async fn routes_openai_decisions_through_google_with_the_sent_model() {
    use braintrust_llm_router::{GoogleConfig, GoogleProvider};

    for (preserve_body_model, sent_model) in [
        (false, "gemini-decision-1"),
        (true, "gemini-decision-latest"),
    ] {
        let server = MockServer::start().await;
        let upstream = json!({
            "answers": {"ok": {"type":"noul","noul":0.9,"confidence":0.9}},
            "usage": {"total_input_tokens":30,"total_output_tokens":2,"total_tokens":32}
        });
        Mock::given(method("POST"))
            .and(path("/v1beta/decisions"))
            .and(header("x-goog-api-key", "google-key"))
            .and(body_partial_json(json!({
                "model":sent_model,
                "input":"Ping",
                "questions":{"ok":{"type":"noul","instructions":"Is this a ping?"}}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(upstream.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            "gemini-decision-1".into(),
            spec(
                "gemini-decision-1",
                ProviderFormat::Google,
                ModelFlavor::Decisions,
                "google",
            ),
        );
        let router = RouterBuilder::new()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                GoogleProvider::new(GoogleConfig {
                    endpoint: Url::parse(&format!("{}/v1beta/", server.uri())).unwrap(),
                    timeout: None,
                })
                .unwrap(),
                auth("google-key"),
                vec![ProviderFormat::Google],
            )
            .build()
            .unwrap();
        let routes = router
            .resolve_provider_routes("gemini-decision-1", ProviderFormat::Decisions, &[])
            .unwrap();
        let (prepared, metadata) = router
            .create_decision_request(
                body(json!({
                    "model":"gemini-decision-latest","input":"Ping",
                    "questions":[{"type":"predicate","name":"ok","instructions":"Is this a ping?"}]
                })),
                &routes[0],
                preserve_body_model,
                ProviderFormat::Decisions,
            )
            .unwrap();
        assert!(!metadata.lingua_passthrough);
        let result = router
            .complete_decision(prepared, &ClientHeaders::default())
            .await
            .unwrap();
        let response: Value = serde_json::from_slice(&result.response).unwrap();
        assert_eq!(
            response,
            json!({
                "model":sent_model,
                "answers":[{"type":"predicate","name":"ok","probability":0.9}],
                "usage":{
                    "input_tokens":30,"output_tokens":2,"total_tokens":32,
                    "input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0},
                    "output_tokens_details":{"reasoning_tokens":0}
                }
            })
        );
        server.verify().await;
    }
}
