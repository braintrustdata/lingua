use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_credential_types::provider::ProvideCredentials;
use aws_sigv4::http_request::{
    SignableBody, SignableRequest, SigningParams, SigningSettings, sign,
};
use aws_sigv4::sign::v4;
use aws_smithy_runtime_api::client::identity::Identity;
use aws_smithy_types::error::display::DisplayErrorContext;
use bytes::Bytes;
use http::Request as HttpRequest;
use lingua::serde_json::Value;
use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest_middleware::ClientWithMiddleware;

use crate::auth::AuthConfig;
use crate::catalog::ModelSpec;
use crate::client::{ClientSettings, build_middleware_client};
use crate::error::{Error, Result, UpstreamHttpError};
use crate::providers::ClientHeaders;
use crate::streaming::{RawResponseStream, bedrock_event_stream, sse_stream};
use lingua::ProviderFormat;

/// Percent-encode a Bedrock model identifier for use as a single URL path
/// segment.
///
/// Application inference profile ARNs
/// (`arn:aws:bedrock:...:application-inference-profile/<id>`) contain both `:`
/// and `/`. Interpolated raw, the embedded `/` splits the path so the request
/// becomes `model/arn:...:application-inference-profile/<id>/converse`, which
/// Bedrock cannot route: it returns an opaque HTTP 200 `UnknownOperationException`
/// body that the router then fails to detect, surfacing as a 500. Encoding the
/// id (matching the AWS SDK's `extendedEncodeURIComponent`, i.e. everything
/// except the unreserved set `A-Za-z0-9-_.~`) keeps it in a single segment.
fn encode_bedrock_model_id(model: &str) -> String {
    urlencoding::encode(model).into_owned()
}

// Some Bedrock models are served only on the `bedrock-mantle` host, not
// `bedrock-runtime`: xAI/Grok (`xai.`) and Google Gemma 4 (`google.gemma-4`).
// Gemma 3 is excluded on purpose — it is served on `bedrock-runtime` and uses a
// different mantle OpenAI path (`/v1` rather than `/openai/v1`).
fn is_bedrock_mantle_only_model(model: &str) -> bool {
    model.starts_with("xai.") || model.starts_with("google.gemma-4")
}

#[derive(Debug, Clone)]
pub struct BedrockConfig {
    pub endpoint: Url,
    pub service: String,
    pub region: Option<String>,
    pub timeout: Option<Duration>,
}

impl Default for BedrockConfig {
    fn default() -> Self {
        Self {
            endpoint: Url::parse("https://bedrock-runtime.us-east-1.amazonaws.com/")
                .expect("valid Bedrock endpoint"),
            service: "bedrock".to_string(),
            region: None,
            timeout: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BedrockProvider {
    client: ClientWithMiddleware,
    config: BedrockConfig,
}

impl BedrockProvider {
    pub fn new(config: BedrockConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: BedrockConfig,
        mut settings: ClientSettings,
    ) -> Result<Self> {
        if let Some(timeout) = config.timeout {
            settings.request_timeout = timeout;
        }
        let client = build_middleware_client(&settings)?;
        Ok(Self { client, config })
    }

    /// Create a Bedrock provider from configuration parameters.
    ///
    /// Extracts Bedrock-specific options from metadata:
    /// - `region`: AWS region (used to construct endpoint if not provided)
    /// - `service`: AWS service name (defaults to "bedrock")
    pub fn from_config(
        endpoint: Option<&Url>,
        timeout: Option<Duration>,
        metadata: &std::collections::HashMap<String, Value>,
        client_settings: Option<ClientSettings>,
    ) -> Result<Self> {
        let mut config = BedrockConfig::default();

        // Endpoint from param or construct from region
        if let Some(ep) = endpoint {
            config.endpoint = ep.clone();
        } else if let Some(region) = metadata.get("region").and_then(Value::as_str) {
            let url = format!("https://bedrock-runtime.{region}.amazonaws.com/");
            config.endpoint = Url::parse(&url)
                .map_err(|e| Error::InvalidRequest(format!("invalid Bedrock region: {e}")))?;
        }

        // Track the region independently of the endpoint so the mantle host can
        // be derived even when the endpoint is a custom api_base.
        if let Some(region) = metadata.get("region").and_then(Value::as_str) {
            config.region = Some(region.to_string());
        }

        if let Some(service) = metadata.get("service").and_then(Value::as_str) {
            config.service = service.to_string();
        }
        if let Some(t) = timeout {
            config.timeout = Some(t);
        }

        Self::new_with_client_settings(config, client_settings.unwrap_or_default())
    }

    fn converse_url(&self, model: &str, stream: bool) -> Result<Url> {
        let model = encode_bedrock_model_id(model);
        let path = if stream {
            format!("model/{model}/converse-stream")
        } else {
            format!("model/{model}/converse")
        };
        self.config
            .endpoint
            .join(&path)
            .map_err(|e| Error::InvalidRequest(format!("failed to build converse url: {e}")))
    }

    fn invoke_model_url(&self, model: &str, stream: bool) -> Result<Url> {
        let model = encode_bedrock_model_id(model);
        let path = if stream {
            format!("model/{model}/invoke-with-response-stream")
        } else {
            format!("model/{model}/invoke")
        };
        self.config
            .endpoint
            .join(&path)
            .map_err(|e| Error::InvalidRequest(format!("failed to build invoke url: {e}")))
    }

    fn is_aws_managed_endpoint(&self) -> bool {
        self.config.endpoint.host_str().is_some_and(|host| {
            host.starts_with("bedrock-runtime.") && host.ends_with(".amazonaws.com")
        })
    }

    // Build a `bedrock-mantle.{region}.api.aws/openai/v1/{suffix}` URL, deriving
    // the region from config or the runtime endpoint host.
    fn mantle_openai_url(&self, suffix: &str) -> Result<Url> {
        let region = self
            .config
            .region
            .clone()
            .or_else(|| {
                self.config.endpoint.host_str().and_then(|h| {
                    h.strip_prefix("bedrock-runtime.")
                        .and_then(|rest| rest.strip_suffix(".amazonaws.com"))
                        .map(str::to_string)
                })
            })
            .ok_or_else(|| {
                Error::InvalidRequest("Bedrock region required for mantle endpoint".into())
            })?;
        Url::parse(&format!(
            "https://bedrock-mantle.{region}.api.aws/openai/v1/{suffix}"
        ))
        .map_err(|e| Error::InvalidRequest(format!("failed to build mantle url: {e}")))
    }

    fn chat_completions_url(&self, model: &str) -> Result<Url> {
        if self.is_aws_managed_endpoint() && is_bedrock_mantle_only_model(model) {
            return self.mantle_openai_url("chat/completions");
        }

        self.openai_url("chat/completions")
    }

    fn responses_url(&self, model: &str) -> Result<Url> {
        let is_inference_profile = model.split_once('.').is_some_and(|(prefix, _)| {
            matches!(prefix, "global" | "us" | "eu" | "apac" | "au" | "jp" | "in")
        });
        if self.is_aws_managed_endpoint() && !is_inference_profile {
            return self.mantle_openai_url("responses");
        }

        self.openai_url("responses")
    }

    fn openai_url(&self, suffix: &str) -> Result<Url> {
        let mut url = self.config.endpoint.clone();
        // The AWS-managed `bedrock-runtime` host serves the OpenAI API under
        // `/openai/v1`; a custom api_base uses a plain `/v1/chat/completions`.
        let is_aws_runtime = self.is_aws_managed_endpoint();
        let has_openai = url
            .path_segments()
            .is_some_and(|segments| segments.into_iter().any(|segment| segment == "openai"));
        let has_v1 = url
            .path_segments()
            .is_some_and(|segments| segments.into_iter().any(|segment| segment == "v1"));
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| Error::InvalidRequest("endpoint must be absolute".into()))?;
            segments.pop_if_empty();
            if is_aws_runtime && !has_openai {
                segments.push("openai");
            }
            if !has_v1 {
                segments.push("v1");
            }
            segments.extend(suffix.split('/'));
        }
        Ok(url)
    }

    async fn sign_request(
        &self,
        url: &Url,
        body: &[u8],
        auth: &AuthConfig,
        client_headers: &ClientHeaders,
    ) -> Result<HeaderMap> {
        let (credentials, region, service) = match auth {
            AuthConfig::ApiKey { .. } => {
                let mut headers =
                    <Self as crate::providers::Provider>::build_headers(self, client_headers);
                auth.apply_headers(&mut headers)?;
                return Ok(headers);
            }
            AuthConfig::AwsSignatureV4 {
                access_key,
                secret_key,
                session_token,
                region,
                service,
            } => (
                Credentials::new(
                    access_key,
                    secret_key,
                    session_token.clone(),
                    None,
                    "braintrust-llm-router",
                ),
                region,
                service,
            ),
            AuthConfig::AwsSignatureV4Provider {
                credentials_provider,
                region,
                service,
            } => (
                credentials_provider
                    .provide_credentials()
                    .await
                    .map_err(|e| {
                        Error::Auth(format!(
                            "failed to load AWS credentials: {}",
                            DisplayErrorContext(&e)
                        ))
                    })?,
                region,
                service,
            ),
            AuthConfig::OAuth { .. }
            | AuthConfig::AzureEntra { .. }
            | AuthConfig::Custom { .. } => {
                return Err(Error::Auth(
                    "AwsSignatureV4 or ApiKey credentials required for Bedrock".into(),
                ));
            }
        };
        let session_token = credentials.session_token();
        let service = if service.is_empty() {
            &self.config.service
        } else {
            service
        };

        let mut header_pairs: Vec<(String, String)> =
            vec![("content-type".to_string(), "application/json".to_string())];
        let mut builder = HttpRequest::builder()
            .method("POST")
            .uri(url.as_str())
            .header("content-type", "application/json");
        if let Some(token) = session_token {
            builder = builder.header("x-amz-security-token", token);
            header_pairs.push(("x-amz-security-token".to_string(), token.to_string()));
        }
        let host_header_value = url
            .host_str()
            .map(|host| match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            })
            .ok_or_else(|| Error::InvalidRequest("Bedrock endpoint missing host".into()))?;
        builder = builder.header("host", host_header_value.as_str());
        header_pairs.push(("host".to_string(), host_header_value));
        for (name, value) in client_headers.user_configured_headers() {
            if matches!(
                name.as_str(),
                "content-type" | "host" | "authorization" | "x-amz-date"
            ) || (name == "x-amz-security-token" && session_token.is_some())
            {
                continue;
            }
            builder = builder.header(name.as_str(), value.as_str());
            header_pairs.push((name.clone(), value.clone()));
        }
        let request = builder
            .body(body.to_vec())
            .map_err(|e| Error::InvalidRequest(format!("failed to build http request: {e}")))?;

        let signing_settings = SigningSettings::default();
        let identity: Identity = credentials.into();
        let signing_params: SigningParams = v4::SigningParams::builder()
            .identity(&identity)
            .region(region)
            .name(service)
            .time(SystemTime::now())
            .settings(signing_settings)
            .build()
            .map_err(|e| Error::Auth(format!("failed to build signing params: {e}")))?
            .into();

        let signable = SignableRequest::new(
            request.method().as_str(),
            request.uri().to_string(),
            header_pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
            SignableBody::Bytes(body),
        )
        .map_err(|e| Error::Auth(format!("failed to construct signable request: {e}")))?;
        let (instructions, _) = sign(signable, &signing_params)
            .map_err(|e| Error::Auth(format!("failed to sign request: {e}")))?
            .into_parts();

        let mut signed_request = request;
        instructions.apply_to_request_http1x(&mut signed_request);

        let mut headers = <Self as crate::providers::Provider>::build_headers(self, client_headers);
        for (name, value) in signed_request.headers().iter() {
            // `host` stays in the signed set but is not sent explicitly: the
            // client sets it from the URL, and an extra header duplicates it
            // under HTTP/2 and breaks signature verification.
            if name.as_str().eq_ignore_ascii_case("host") {
                continue;
            }
            headers.insert(
                name.clone(),
                HeaderValue::from_bytes(value.as_bytes())
                    .map_err(|e| Error::Auth(format!("invalid signed header value: {e}")))?,
            );
        }
        Ok(headers)
    }

    async fn build_headers(
        &self,
        url: &Url,
        payload: &[u8],
        auth: &AuthConfig,
        client_headers: &ClientHeaders,
    ) -> Result<HeaderMap> {
        let mut headers = self
            .sign_request(url, payload, auth, client_headers)
            .await?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(headers)
    }

    async fn send_signed(
        &self,
        url: Url,
        payload: Bytes,
        auth: &AuthConfig,
        client_headers: &ClientHeaders,
    ) -> Result<reqwest::Response> {
        let headers = self
            .build_headers(&url, payload.as_ref(), auth, client_headers)
            .await?;
        let response = self
            .client
            .post(url.clone())
            .headers(headers)
            .body(payload)
            .send()
            .await?;

        #[cfg(feature = "tracing")]
        {
            let span = tracing::Span::current();
            span.record("http.url", tracing::field::display(&url));
            span.record("http.status_code", response.status().as_u16());
        }

        if !response.status().is_success() {
            let status = response.status();
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(Error::Provider {
                provider: "bedrock".to_string(),
                source: anyhow::anyhow!("HTTP {status}: {text}"),
                retry_after: None,
                http: Some(UpstreamHttpError::new(status.as_u16(), headers, text)),
            });
        }

        Ok(response)
    }
}

#[async_trait]
impl crate::providers::Provider for BedrockProvider {
    fn id(&self) -> &'static str {
        "bedrock"
    }

    fn provider_formats(&self) -> Vec<ProviderFormat> {
        vec![
            ProviderFormat::Converse,
            ProviderFormat::BedrockAnthropic,
            ProviderFormat::Responses,
        ]
    }

    async fn complete(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes> {
        let url = match format {
            ProviderFormat::BedrockAnthropic => self.invoke_model_url(&spec.model, false)?,
            ProviderFormat::ChatCompletions => self.chat_completions_url(&spec.model)?,
            ProviderFormat::Responses => self.responses_url(&spec.model)?,
            _ => self.converse_url(&spec.model, false)?,
        };
        let response = self.send_signed(url, payload, auth, client_headers).await?;
        Ok(response.bytes().await?)
    }

    async fn complete_stream(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<RawResponseStream> {
        if !spec.supports_streaming {
            return self
                .complete_stream_via_complete(payload, auth, spec, format, client_headers)
                .await;
        }

        let url = match format {
            ProviderFormat::BedrockAnthropic => self.invoke_model_url(&spec.model, true)?,
            ProviderFormat::ChatCompletions => self.chat_completions_url(&spec.model)?,
            ProviderFormat::Responses => self.responses_url(&spec.model)?,
            _ => self.converse_url(&spec.model, true)?,
        };

        let response = self.send_signed(url, payload, auth, client_headers).await?;
        if matches!(
            format,
            ProviderFormat::ChatCompletions | ProviderFormat::Responses
        ) {
            Ok(sse_stream(response))
        } else {
            Ok(bedrock_event_stream(response))
        }
    }

    async fn health_check(&self, auth: &AuthConfig) -> Result<()> {
        let url = self
            .config
            .endpoint
            .join("list-foundation-models")
            .expect("join models path");
        let body = b"{}";
        let mut headers = self
            .sign_request(&url, body, auth, &ClientHeaders::default())
            .await?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let response = self
            .client
            .post(url)
            .headers(headers)
            .body(body.to_vec())
            .send()
            .await?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(Error::Provider {
                provider: "bedrock".to_string(),
                source: anyhow::anyhow!("status {}", response.status()),
                retry_after: None,
                http: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::aws::CachedCredentialsProvider;
    use crate::auth::aws::tests::CountingProvider;
    use crate::catalog::{ModelFlavor, ModelSpec};
    use crate::providers::remote_media::{
        RemoteMediaPolicy, inline_remote_media_with_fetch,
        prepare_request_with_remote_media_and_fetch,
    };
    use aws_credential_types::provider::SharedCredentialsProvider;
    use lingua::universal::message::Message;
    use lingua::util::media::MediaBlock;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn provider() -> BedrockProvider {
        let config = BedrockConfig {
            endpoint: Url::parse("https://bedrock-runtime.us-east-1.amazonaws.com/").unwrap(),
            service: "bedrock".to_string(),
            region: Some("us-east-1".to_string()),
            timeout: None,
        };
        BedrockProvider::new(config).unwrap()
    }

    fn bedrock_spec(model: &str, format: ProviderFormat) -> ModelSpec {
        ModelSpec {
            model: model.to_string(),
            format,
            flavor: ModelFlavor::Chat,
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
            supports_streaming: true,
            extra: Default::default(),
            available_providers: Default::default(),
            retired: None,
            providers: None,
        }
    }

    #[tokio::test]
    async fn build_headers_supports_api_key_auth() {
        let provider = provider();
        let url = provider
            .converse_url("anthropic.claude-3-haiku-20240307-v1:0", false)
            .unwrap();
        let auth = AuthConfig::ApiKey {
            key: "test-api-key".into(),
            header: Some("x-api-key".into()),
            prefix: None,
        };

        let headers = provider
            .build_headers(&url, b"{}", &auth, &ClientHeaders::default())
            .await
            .expect("headers");
        assert_eq!(
            headers.get("content-type"),
            Some(&HeaderValue::from_static("application/json"))
        );
        assert_eq!(
            headers.get("x-api-key"),
            Some(&HeaderValue::from_static("test-api-key"))
        );
    }

    #[tokio::test]
    async fn build_headers_signs_configured_bedrock_request_metadata() {
        let provider = provider();
        let url = provider
            .invoke_model_url("anthropic.claude-3-haiku-20240307-v1:0", false)
            .unwrap();
        let auth = AuthConfig::AwsSignatureV4 {
            access_key: "test-access-key".into(),
            secret_key: "test-secret-key".into(),
            session_token: None,
            region: "us-east-1".into(),
            service: "bedrock".into(),
        };
        let metadata = r#"{"bt_project":"project-123","team":"cx"}"#;
        let mut client_headers = ClientHeaders::new();
        client_headers
            .insert_user_configured("x-amzn-bedrock-request-metadata", metadata)
            .unwrap();

        let headers = provider
            .build_headers(&url, b"{}", &auth, &client_headers)
            .await
            .expect("signed headers");
        assert_eq!(
            headers.get("x-amzn-bedrock-request-metadata").unwrap(),
            metadata
        );

        let authorization = headers.get("authorization").unwrap().to_str().unwrap();
        let signed_headers = authorization
            .split_once("SignedHeaders=")
            .unwrap()
            .1
            .split(',')
            .next()
            .unwrap();
        assert!(
            signed_headers
                .split(';')
                .any(|name| name == "x-amzn-bedrock-request-metadata")
        );
    }

    #[tokio::test]
    async fn build_headers_rejects_unsupported_auth_modes() {
        let provider = provider();
        let url = provider
            .converse_url("anthropic.claude-3-haiku-20240307-v1:0", false)
            .unwrap();
        let auth = AuthConfig::OAuth {
            access_token: "token".into(),
            token_type: Some("Bearer".into()),
        };

        let err = provider
            .build_headers(&url, b"{}", &auth, &ClientHeaders::default())
            .await
            .unwrap_err();
        match err {
            Error::Auth(message) => {
                assert!(message.contains("AwsSignatureV4 or ApiKey"));
            }
            other => panic!("expected Error::Auth, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn build_headers_signs_with_static_and_provider_credentials() {
        let provider = provider();
        let url = provider
            .converse_url("anthropic.claude-3-haiku-20240307-v1:0", false)
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let cases = [
            (
                AuthConfig::AwsSignatureV4 {
                    access_key: "AKIDSTATIC".into(),
                    secret_key: "static-secret".into(),
                    session_token: Some("static-token".into()),
                    region: "us-east-1".into(),
                    service: "bedrock".into(),
                },
                "AKIDSTATIC",
                "static-token",
            ),
            (
                AuthConfig::AwsSignatureV4Provider {
                    credentials_provider: SharedCredentialsProvider::new(
                        CachedCredentialsProvider::new(CountingProvider {
                            calls: calls.clone(),
                            expires_in: Duration::from_secs(3600),
                        }),
                    ),
                    region: "us-east-1".into(),
                    service: "bedrock".into(),
                },
                "AKIDPROVIDER0",
                "provider-token-0",
            ),
        ];

        for (auth, access_key, session_token) in cases {
            for _ in 0..2 {
                let headers = provider
                    .build_headers(&url, b"{}", &auth, &ClientHeaders::default())
                    .await
                    .expect("headers");
                let authorization = headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .expect("authorization header");
                assert!(
                    authorization.contains(&format!("Credential={access_key}/")),
                    "{authorization}"
                );
                assert!(authorization.contains("x-amz-security-token"));
                assert_eq!(
                    headers.get("x-amz-security-token"),
                    Some(&HeaderValue::from_static(session_token))
                );
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn converse_url_percent_encodes_application_inference_profile_arn() {
        let provider = provider();
        let arn =
            "arn:aws:bedrock:us-east-1:982534393296:application-inference-profile/7o74nebfwnum";
        let url = provider.converse_url(arn, false).unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/\
             arn%3Aaws%3Abedrock%3Aus-east-1%3A982534393296%3Aapplication-inference-profile%2F7o74nebfwnum/converse"
        );
    }

    #[test]
    fn converse_stream_url_percent_encodes_application_inference_profile_arn() {
        let provider = provider();
        let arn =
            "arn:aws:bedrock:us-east-1:982534393296:application-inference-profile/7o74nebfwnum";
        let url = provider.converse_url(arn, true).unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/\
             arn%3Aaws%3Abedrock%3Aus-east-1%3A982534393296%3Aapplication-inference-profile%2F7o74nebfwnum/converse-stream"
        );
    }

    #[test]
    fn invoke_model_url_percent_encodes_application_inference_profile_arn() {
        let provider = provider();
        let arn =
            "arn:aws:bedrock:us-east-1:982534393296:application-inference-profile/7o74nebfwnum";
        let url = provider.invoke_model_url(arn, false).unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/\
             arn%3Aaws%3Abedrock%3Aus-east-1%3A982534393296%3Aapplication-inference-profile%2F7o74nebfwnum/invoke"
        );
    }

    #[test]
    fn converse_url_percent_encodes_foundation_model_version_colon() {
        let provider = provider();
        let url = provider
            .converse_url("anthropic.claude-3-haiku-20240307-v1:0", false)
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-haiku-20240307-v1%3A0/converse"
        );
    }

    #[test]
    fn chat_completions_url_uses_bedrock_openai_path_for_aws_runtime() {
        let provider = provider();
        let url = provider
            .chat_completions_url("openai.gpt-oss-safeguard-120b")
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1/chat/completions"
        );
    }

    #[test]
    fn chat_completions_url_routes_xai_models_to_mantle() {
        let provider = provider();
        let url = provider.chat_completions_url("xai.grok-4.3").unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-mantle.us-east-1.api.aws/openai/v1/chat/completions"
        );
    }

    #[test]
    fn chat_completions_url_routes_gemma_models_to_mantle() {
        let provider = provider();
        for model in [
            "google.gemma-4-e2b",
            "google.gemma-4-31b",
            "google.gemma-4-26b-a4b",
        ] {
            let url = provider.chat_completions_url(model).unwrap();
            assert_eq!(
                url.as_str(),
                "https://bedrock-mantle.us-east-1.api.aws/openai/v1/chat/completions",
                "model {model} should route to the bedrock-mantle host"
            );
        }
    }

    #[test]
    fn chat_completions_url_keeps_gemma_3_on_bedrock_runtime() {
        let provider = provider();
        let url = provider
            .chat_completions_url("google.gemma-3-27b-it")
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1/chat/completions",
            "Gemma 3 is served on bedrock-runtime, not the mantle host"
        );
    }

    #[test]
    fn chat_completions_url_preserves_custom_endpoint_path() {
        let config = BedrockConfig {
            endpoint: Url::parse("https://my-proxy.example.com/").unwrap(),
            service: "bedrock".to_string(),
            region: None,
            timeout: None,
        };
        let provider = BedrockProvider::new(config).unwrap();
        let url = provider
            .chat_completions_url("openai.gpt-oss-safeguard-120b")
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://my-proxy.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn chat_completions_url_does_not_double_existing_openai_segment() {
        let config = BedrockConfig {
            endpoint: Url::parse("https://bedrock-runtime.us-west-2.amazonaws.com/openai").unwrap(),
            service: "bedrock".to_string(),
            region: Some("us-west-2".to_string()),
            timeout: None,
        };
        let provider = BedrockProvider::new(config).unwrap();
        let url = provider
            .chat_completions_url("openai.gpt-oss-safeguard-120b")
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1/chat/completions"
        );
    }

    #[test]
    fn responses_url_uses_bedrock_mantle_host_for_aws_runtime() {
        let provider = provider();
        let url = provider.responses_url("openai.gpt-5.4").unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-mantle.us-east-1.api.aws/openai/v1/responses"
        );
    }

    #[test]
    fn responses_url_derives_region_from_runtime_host_when_unset() {
        let config = BedrockConfig {
            endpoint: Url::parse("https://bedrock-runtime.us-west-2.amazonaws.com/").unwrap(),
            service: "bedrock".to_string(),
            region: None,
            timeout: None,
        };
        let provider = BedrockProvider::new(config).unwrap();
        let url = provider.responses_url("openai.gpt-5.4").unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-mantle.us-west-2.api.aws/openai/v1/responses"
        );
    }

    #[test]
    fn responses_url_preserves_custom_endpoint_path() {
        let config = BedrockConfig {
            endpoint: Url::parse("https://my-proxy.example.com/").unwrap(),
            service: "bedrock".to_string(),
            region: None,
            timeout: None,
        };
        let provider = BedrockProvider::new(config).unwrap();
        let url = provider.responses_url("openai.gpt-5.4").unwrap();
        assert_eq!(url.as_str(), "https://my-proxy.example.com/v1/responses");
    }

    #[test]
    fn responses_url_keeps_cross_region_profiles_on_runtime() {
        for model in [
            "global.openai.gpt-5.6-terra",
            "us.openai.gpt-6-astra",
            "in.openai.gpt-5.6-luna",
        ] {
            let provider = provider();
            let url = provider.responses_url(model).unwrap();
            assert_eq!(
                url.as_str(),
                "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1/responses",
                "{model}"
            );
        }
    }

    #[test]
    fn responses_url_preserves_existing_openai_v1_path() {
        for endpoint in [
            "https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1/",
            "https://my-proxy.example.com/openai/v1/",
        ] {
            let provider = BedrockProvider::new(BedrockConfig {
                endpoint: Url::parse(endpoint).unwrap(),
                ..BedrockConfig::default()
            })
            .unwrap();
            assert_eq!(
                provider
                    .responses_url("global.openai.gpt-5.6-terra")
                    .unwrap()
                    .as_str(),
                format!("{endpoint}responses")
            );
        }
    }

    #[tokio::test]
    async fn prepare_request_passes_through_same_format_converse_without_fetch() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&lingua::serde_json::json!({
                "modelId": "anthropic.claude-3-haiku-20240307-v1:0",
                "system": [{"text": "You are helpful."}],
                "guardrailConfig": {
                    "guardrailIdentifier": "test",
                    "guardrailVersion": "1"
                },
                "messages": [{
                    "role": "user",
                    "content": [{"text": "Hello"}]
                }]
            }))
            .unwrap(),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body.clone(),
            &bedrock_spec(
                "anthropic.claude-3-haiku-20240307-v1:0",
                ProviderFormat::Converse,
            ),
            ProviderFormat::Converse,
            RemoteMediaPolicy::BEDROCK,
            |_url| {
                Box::pin(async {
                    panic!("fetch should not be called for same-format converse requests");
                })
            },
        )
        .await
        .unwrap();

        assert_eq!(prepared.bytes, body);
        assert!(!prepared.requires_json_response);
    }

    #[tokio::test]
    async fn prepare_request_preserves_same_format_converse_model_and_native_fields() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&lingua::serde_json::json!({
                "modelId": "anthropic.claude-3-haiku-20240307-v1:0",
                "system": [{"text": "You are helpful."}],
                "guardrailConfig": {
                    "guardrailIdentifier": "test",
                    "guardrailVersion": "1"
                },
                "messages": [{
                    "role": "user",
                    "content": [{"text": "Hello"}]
                }]
            }))
            .unwrap(),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &bedrock_spec(
                "anthropic.claude-3-5-sonnet-20241022-v2:0",
                ProviderFormat::Converse,
            ),
            ProviderFormat::Converse,
            RemoteMediaPolicy::BEDROCK,
            |_url| {
                Box::pin(async {
                    panic!("fetch should not be called for same-format converse requests");
                })
            },
        )
        .await
        .unwrap();

        let value: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&prepared.bytes).unwrap();
        assert_eq!(
            value.get("modelId").and_then(|v| v.as_str()),
            Some("anthropic.claude-3-haiku-20240307-v1:0")
        );
        assert_eq!(
            value.pointer("/system/0/text").and_then(|v| v.as_str()),
            Some("You are helpful.")
        );
        assert_eq!(
            value
                .pointer("/guardrailConfig/guardrailIdentifier")
                .and_then(|v| v.as_str()),
            Some("test")
        );
    }

    #[tokio::test]
    async fn prepare_request_repairs_lone_surrogate_for_same_format_converse() {
        let body = Bytes::from_static(
            br#"{"modelId":"anthropic.claude-3-haiku-20240307-v1:0","messages":[{"role":"user","content":[{"text":"bad \uD83D text"}]}]}"#,
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &bedrock_spec(
                "anthropic.claude-3-haiku-20240307-v1:0",
                ProviderFormat::Converse,
            ),
            ProviderFormat::Converse,
            RemoteMediaPolicy::BEDROCK,
            |_url| {
                Box::pin(async {
                    panic!("fetch should not be called for same-format converse requests");
                })
            },
        )
        .await
        .unwrap();

        assert_eq!(
            prepared.bytes,
            Bytes::from_static(
                br#"{"modelId":"anthropic.claude-3-haiku-20240307-v1:0","messages":[{"role":"user","content":[{"text":"bad \uFFFD text"}]}]}"#
            )
        );
    }

    #[tokio::test]
    async fn prepare_request_tracks_json_response_requirement_for_bedrock_targets() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&lingua::serde_json::json!({
                "model": "claude-sonnet-4-5-20250929",
                "messages": [{"role": "user", "content": "Return JSON."}],
                "response_format": {"type": "json_object"}
            }))
            .unwrap(),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &bedrock_spec(
                "anthropic.claude-3-haiku-20240307-v1:0",
                ProviderFormat::Converse,
            ),
            ProviderFormat::Converse,
            RemoteMediaPolicy::BEDROCK,
            |_url| {
                Box::pin(async {
                    panic!("fetch should not be called for text-only requests");
                })
            },
        )
        .await
        .unwrap();

        assert!(prepared.requires_json_response);
        assert!(!prepared.bytes.is_empty());
    }

    #[tokio::test]
    async fn prepare_request_inlines_remote_chat_image_for_converse() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&lingua::serde_json::json!({
                "model": "claude-sonnet-4-5-20250929",
                "messages": [{
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "What is this?"},
                        {"type": "image_url", "image_url": {"url": "https://example.com/image.jpg"}}
                    ]
                }]
            }))
            .unwrap(),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &bedrock_spec(
                "anthropic.claude-3-haiku-20240307-v1:0",
                ProviderFormat::Converse,
            ),
            ProviderFormat::Converse,
            RemoteMediaPolicy::BEDROCK,
            |_url| {
                Box::pin(async {
                    Ok(MediaBlock {
                        media_type: "image/jpeg".to_string(),
                        data: "abcd".to_string(),
                    })
                })
            },
        )
        .await
        .unwrap();
        let value: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&prepared.bytes).unwrap();

        let bytes = value
            .pointer("/messages/0/content/1/image/source/bytes")
            .and_then(|v| v.as_str())
            .unwrap();
        assert!(!bytes.is_empty());
        assert_eq!(
            value
                .pointer("/messages/0/content/1/image/format")
                .and_then(|v| v.as_str()),
            Some("jpeg")
        );
    }

    #[tokio::test]
    async fn inline_remote_image_urls_skips_additional_tools_messages() {
        let mut request = lingua::UniversalRequest {
            model: Some("test-model".to_string()),
            messages: vec![Message::AdditionalTools {
                tools: Vec::new(),
                id: Some("tools-1".to_string()),
            }],
            params: Default::default(),
        };

        inline_remote_media_with_fetch(&mut request, RemoteMediaPolicy::BEDROCK, |_url, _| {
            Box::pin(async {
                panic!("fetch should not be called for additional_tools messages");
            })
        })
        .await
        .unwrap();

        assert!(matches!(
            request.messages.as_slice(),
            [Message::AdditionalTools {
                id: Some(id),
                tools
            }] if id == "tools-1" && tools.is_empty()
        ));
    }

    #[tokio::test]
    async fn prepare_request_inlines_remote_responses_image_for_bedrock_anthropic() {
        let body = Bytes::from(
            lingua::serde_json::to_vec(&lingua::serde_json::json!({
                "model": "claude-sonnet-4-5-20250929",
                "input": [{
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "What is this?"},
                        {
                            "type": "input_image",
                            "image_url": "https://example.com/image.jpg",
                            "detail": "auto"
                        }
                    ]
                }]
            }))
            .unwrap(),
        );

        let prepared = prepare_request_with_remote_media_and_fetch(
            body,
            &bedrock_spec(
                "anthropic.claude-3-haiku-20240307-v1:0",
                ProviderFormat::BedrockAnthropic,
            ),
            ProviderFormat::BedrockAnthropic,
            RemoteMediaPolicy::BEDROCK,
            |_url| {
                Box::pin(async {
                    Ok(MediaBlock {
                        media_type: "image/jpeg".to_string(),
                        data: "abcd".to_string(),
                    })
                })
            },
        )
        .await
        .unwrap();
        let value: lingua::serde_json::Value =
            lingua::serde_json::from_slice(&prepared.bytes).unwrap();

        assert_eq!(
            value.get("anthropic_version").and_then(|v| v.as_str()),
            Some("bedrock-2023-05-31")
        );
        assert_eq!(
            value
                .pointer("/messages/0/content/1/source/type")
                .and_then(|v| v.as_str()),
            Some("base64")
        );
        assert!(
            value
                .pointer("/messages/0/content/1/source/data")
                .and_then(|v| v.as_str())
                .is_some_and(|v| !v.is_empty())
        );
        assert_eq!(value.pointer("/messages/0/content/1/source/url"), None);
    }

    #[tokio::test]
    async fn prepare_request_returns_invalid_request_when_remote_image_fetch_fails() {
        let fetch_calls = Arc::new(AtomicUsize::new(0));
        let body = Bytes::from(
            lingua::serde_json::to_vec(&lingua::serde_json::json!({
                "model": "claude-sonnet-4-5-20250929",
                "messages": [{
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "What is this?"},
                        {"type": "image_url", "image_url": {"url": "https://example.com/image.jpg"}}
                    ]
                }]
            }))
            .unwrap(),
        );

        let err = prepare_request_with_remote_media_and_fetch(
            body,
            &bedrock_spec(
                "anthropic.claude-3-haiku-20240307-v1:0",
                ProviderFormat::Converse,
            ),
            ProviderFormat::Converse,
            RemoteMediaPolicy::BEDROCK,
            {
                let fetch_calls = Arc::clone(&fetch_calls);
                move |url| {
                    fetch_calls.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        Err(Error::InvalidRequest(format!(
                            "failed to fetch image URL {url}: network error"
                        )))
                    })
                }
            },
        )
        .await
        .expect_err("fetch failure should surface as InvalidRequest");

        assert_eq!(fetch_calls.load(Ordering::SeqCst), 1);
        assert!(
            matches!(err, Error::InvalidRequest(ref msg) if msg.contains("failed to fetch image URL"))
        );
    }
}
