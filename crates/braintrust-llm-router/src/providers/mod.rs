pub(crate) mod anthropic;
mod azure;
mod azure_ai_gateway;
mod azure_foundry;
mod baseten;
mod bedrock;
mod body_model;
mod boundless;
mod databricks;
mod digitalocean;
mod google;
mod heygen;
mod json_selection;
mod liquid;
mod mistral;
mod modaic;
mod nace;
mod openai;
mod parallel;
mod perplexity;
mod remote_media;
mod scaledown;
mod subquadratic;
mod typesafe;
mod vertex;

pub use anthropic::{AnthropicConfig, AnthropicProvider};
pub use azure::{AzureConfig, AzureProvider};
pub use azure_ai_gateway::AzureAiGatewayProvider;
pub use azure_foundry::{AzureFoundryConfig, AzureFoundryProvider};
pub use baseten::{BasetenConfig, BasetenProvider};
pub use bedrock::{BedrockConfig, BedrockProvider};
pub(crate) use body_model::rewrite_body_model_if_required;
pub use boundless::{BoundlessConfig, BoundlessProvider};
pub use databricks::{DatabricksConfig, DatabricksProvider};
pub use digitalocean::{DigitalOceanConfig, DigitalOceanProvider};
pub use google::{GoogleConfig, GoogleProvider};
pub use heygen::{HeyGenConfig, HeyGenProvider};
pub use liquid::{LiquidConfig, LiquidProvider};
pub use mistral::{MistralConfig, MistralProvider};
pub use modaic::{ModaicConfig, ModaicProvider};
pub use nace::{NaceConfig, NaceProvider};
pub use openai::{
    OpenAICompatibleEndpoint, OpenAIConfig, OpenAIProvider, is_openai_compatible,
    openai_compatible_endpoint,
};
pub use parallel::{ParallelConfig, ParallelProvider};
pub use perplexity::{PerplexityConfig, PerplexityProvider};
pub(crate) use remote_media::{
    RemoteMediaPolicy, prepare_request_with_remote_media, reject_remote_responses_audio,
};
pub use scaledown::{ScaleDownConfig, ScaleDownProvider};
pub use subquadratic::{SubquadraticConfig, SubquadraticProvider};
pub(crate) use typesafe::typesafe_client_headers;
pub use typesafe::{TypeSafeConfig, TypeSafeProvider};
pub use vertex::{VertexConfig, VertexProvider};

use async_trait::async_trait;
use bytes::Bytes;
use lingua::serde_json::{self, Value};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use reqwest::{StatusCode, Url};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::auth::AuthConfig;
use crate::catalog::ModelSpec;
use crate::error::{Error, Result};
use crate::streaming::RawResponseStream;
use lingua::ProviderFormat;

/// Preserve an optional proxy prefix and avoid appending `/v1` twice.
fn v1_api_url(endpoint: &Url, path: &str) -> Result<Url> {
    let mut url = endpoint.clone();
    let has_version = url
        .path_segments()
        .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
        == Some("v1");
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| Error::InvalidRequest("endpoint must be absolute".into()))?;
        segments.pop_if_empty();
        if !has_version {
            segments.push("v1");
        }
        segments.push(path);
    }
    Ok(url)
}

/// Read a retry delay only for rate-limit and server errors.
fn parse_retry_after(status: StatusCode, headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    if status != StatusCode::TOO_MANY_REQUESTS && !status.is_server_error() {
        return None;
    }
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse::<u64>().ok().map(Duration::from_secs);
    }
    let retry_at = httpdate::parse_http_date(value).ok()?;
    Some(match retry_at.duration_since(now) {
        Ok(delay) => delay,
        // An elapsed HTTP date permits an immediate retry.
        Err(_) => Duration::ZERO,
    })
}

/// Header prefixes blocked from forwarding to upstream LLM providers.
pub const BLOCKED_HEADER_PREFIXES: &[&str] = &["x-amzn", "x-bt", "sec-", "cf-"];

/// Exact header names blocked from forwarding to upstream LLM providers
/// from https://github.com/braintrustdata/braintrust-proxy/blob/e992f51734c71e689ea0090f9e0a6759c9a593a4/packages/proxy/src/proxy.ts#L247
pub const BLOCKED_HEADERS: &[&str] = &[
    "authorization",
    "api-key",
    "x-api-key",
    "x-auth-token",
    "content-length",
    "origin",
    "priority",
    "referer",
    "user-agent",
    "cache-control",
    // Block accept-encoding so reqwest handles compression internally.
    // If client's Accept-Encoding is forwarded, reqwest skips auto-decompression.
    "accept-encoding",
    // Block proxy/forwarding headers to avoid conflicts with upstream CDNs (e.g., Cloudflare Error 1000)
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-real-ip",
];

#[derive(Debug, Clone, Default)]
pub struct ClientHeaders {
    inner: HashMap<String, String>,
    user_configured: HashMap<String, String>,
}

impl ClientHeaders {
    pub fn new() -> Self {
        Self::default()
    }

    fn is_blocked(name: &str) -> bool {
        let name = name.to_lowercase();
        BLOCKED_HEADER_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || BLOCKED_HEADERS.iter().any(|&blocked| name == blocked)
    }

    pub fn insert_if_allowed(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        if !Self::is_blocked(&name) {
            self.inner.insert(name.to_lowercase(), value.into());
        }
    }

    pub fn insert_user_configured(
        &mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<()> {
        let name = name.into();
        let value = value.into();
        let header_name = name.parse::<HeaderName>().map_err(|e| {
            Error::InvalidRequest(format!("invalid user-configured header name '{name}': {e}"))
        })?;
        HeaderValue::from_str(&value).map_err(|e| {
            Error::InvalidRequest(format!("invalid user-configured header value: {e}"))
        })?;
        self.user_configured
            .insert(header_name.as_str().to_string(), value);
        Ok(())
    }

    pub(crate) fn user_configured_headers(&self) -> &HashMap<String, String> {
        &self.user_configured
    }

    fn apply_inner(&self, headers: &mut HeaderMap) {
        for (name, value) in &self.inner {
            if name == "host" {
                // Don't forward client Host; reqwest sets it from the upstream URL.
                continue;
            }
            if let (Ok(header_name), Ok(header_value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(header_name, header_value);
            }
        }
    }

    fn apply_user_configured(&self, headers: &mut HeaderMap) {
        for (name, value) in &self.user_configured {
            if let (Ok(header_name), Ok(header_value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(header_name, header_value);
            }
        }
    }

    pub fn apply(&self, headers: &mut HeaderMap) {
        self.apply_inner(headers);
        self.apply_user_configured(headers);
    }

    pub(crate) fn to_json_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        self.apply_inner(&mut headers);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        self.apply_user_configured(&mut headers);
        headers
    }
}

// NOTE: This FromIterator impl exists to support collecting forwarded client
// headers from `(String, String)` pairs at crate boundaries. We use pairs instead
// of `http::HeaderMap` because different workspace crates depend on different
// major versions of the `http` crate, making `HeaderMap` incompatible.
impl FromIterator<(String, String)> for ClientHeaders {
    fn from_iter<T: IntoIterator<Item = (String, String)>>(iter: T) -> Self {
        let mut client_headers = ClientHeaders::new();
        for (name, value) in iter {
            client_headers.insert_if_allowed(name, value);
        }
        client_headers
    }
}

pub(crate) fn disable_streaming_payload(payload: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&payload) else {
        return payload;
    };
    let Some(object) = value.as_object_mut() else {
        return payload;
    };

    let changed = object.remove("stream").is_some() | object.remove("stream_options").is_some();
    if !changed {
        return payload;
    }

    match serde_json::to_vec(&value) {
        Ok(serialized) => Bytes::from(serialized),
        Err(_) => payload,
    }
}

pub(crate) fn enable_streaming_payload(payload: Bytes, format: ProviderFormat) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&payload) else {
        return payload;
    };
    let Some(object) = value.as_object_mut() else {
        return payload;
    };

    // Only formats that opt into streaming via a request-body field should be
    // modified here. Endpoint-selected streaming (for example Google's
    // :streamGenerateContent path) is handled by the provider transport layer.
    match format {
        ProviderFormat::ChatCompletions => {
            object.insert("stream".into(), Value::Bool(true));
        }
        ProviderFormat::Responses | ProviderFormat::Anthropic => {
            // These formats use a body-level `stream` flag. Providers like
            // Google intentionally no-op here because their streaming mode is
            // selected by the request path rather than the JSON payload.
            object.insert("stream".into(), Value::Bool(true));
        }
        ProviderFormat::Google
        | ProviderFormat::Mistral
        | ProviderFormat::Converse
        | ProviderFormat::BedrockAnthropic
        | ProviderFormat::VertexAnthropic
        | ProviderFormat::Decisions
        | ProviderFormat::GoogleDecisions
        | ProviderFormat::TypeSafe
        | ProviderFormat::Unknown => return payload,
    }

    match serde_json::to_vec(&value) {
        Ok(serialized) => Bytes::from(serialized),
        Err(_) => payload,
    }
}

/// Provider trait for LLM API backends.
///
/// Implementations should be `Send + Sync` to allow concurrent access.
/// Providers are stored as `Arc<dyn Provider>` in the Router.
///
/// Providers are pure HTTP clients - they receive pre-transformed payloads
/// as bytes, forward them to the upstream API, and return raw bytes responses.
/// All format transformations happen in the Router layer via lingua.
#[allow(
    clippy::double_must_use,
    reason = "async_trait adds #[must_use] to methods that already return must-use futures"
)]
#[async_trait]
pub trait Provider: Send + Sync {
    /// Provider identifier (e.g., "openai", "anthropic").
    fn id(&self) -> &'static str;

    /// Whether this provider registration satisfies a catalog provider alias.
    fn matches_provider_alias(&self, alias: &str) -> bool {
        self.id() == alias
    }

    /// All formats this provider can handle.
    fn provider_formats(&self) -> Vec<ProviderFormat>;

    /// Execute a completion request.
    ///
    /// Returns raw bytes response from the provider. The Router handles
    /// converting this to the requested output format via lingua.
    ///
    /// # Arguments
    ///
    /// * `payload` - Pre-transformed bytes payload ready to send to the provider
    /// * `auth` - Authentication configuration
    /// * `spec` - Model specification
    /// * `client_headers` - Client headers to forward to the upstream provider
    async fn complete(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes>;

    /// Execute a streaming completion request.
    ///
    /// Returns a stream of raw bytes chunks. The Router handles transforming
    /// these to the requested output format via `transform_stream()`.
    ///
    /// # Arguments
    ///
    /// * `payload` - Pre-transformed bytes payload ready to send to the provider
    /// * `auth` - Authentication configuration
    /// * `spec` - Model specification
    /// * `client_headers` - Client headers to forward to the upstream provider
    async fn complete_stream(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<RawResponseStream>;

    async fn complete_stream_via_complete(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<RawResponseStream> {
        let payload = disable_streaming_payload(payload);
        let response = self
            .complete(payload, auth, spec, format, client_headers)
            .await?;
        Ok(crate::streaming::single_bytes_stream(response))
    }

    /// Check if the provider is reachable.
    async fn health_check(&self, auth: &AuthConfig) -> Result<()>;

    /// Build HTTP headers for a request.
    ///
    /// Default implementation returns JSON content-type headers.
    /// Override for provider-specific headers (e.g., OpenAI-Organization).
    fn build_headers(&self, client_headers: &ClientHeaders) -> HeaderMap {
        client_headers.to_json_headers()
    }
}

impl dyn Provider {
    pub fn arc(self: Arc<Self>) -> Arc<dyn Provider> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let now = httpdate::parse_http_date("Sun, 15 Nov 2026 12:00:00 GMT").unwrap();
        for (value, expected) in [
            ("7", Some(Duration::from_secs(7))),
            ("0", Some(Duration::ZERO)),
            (" 7 ", Some(Duration::from_secs(7))),
            (
                "Sun, 15 Nov 2026 12:00:07 GMT",
                Some(Duration::from_secs(7)),
            ),
            ("Sun, 15 Nov 2026 12:00:00 GMT", Some(Duration::ZERO)),
            ("Sun, 15 Nov 2026 11:59:59 GMT", Some(Duration::ZERO)),
            ("", None),
            ("invalid", None),
            ("-1", None),
            ("+7", None),
            ("1.5", None),
            ("18446744073709551616", None),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, HeaderValue::from_str(value).unwrap());
            assert_eq!(
                parse_retry_after(StatusCode::TOO_MANY_REQUESTS, &headers, now),
                expected,
                "{value:?}"
            );
        }
    }

    #[test]
    fn v1_api_url_preserves_proxy_prefixes_and_appends_version_once() {
        for (path, expected) in [
            ("", "/v1/models"),
            ("/", "/v1/models"),
            ("/v1", "/v1/models"),
            ("/proxy", "/proxy/v1/models"),
            ("/proxy/v1/", "/proxy/v1/models"),
        ] {
            let endpoint = Url::parse(&format!("https://example.com{path}")).unwrap();
            assert_eq!(v1_api_url(&endpoint, "models").unwrap().path(), expected);
        }
    }

    #[test]
    fn disable_streaming_payload_removes_stream_fields() {
        let payload = Bytes::from_static(
            br#"{"model":"gpt-5-mini","stream":true,"stream_options":{"include_usage":true},"messages":[]}"#,
        );

        let sanitized = disable_streaming_payload(payload);
        let value: Value = serde_json::from_slice(&sanitized).unwrap();

        assert_eq!(value.get("stream"), None);
        assert_eq!(value.get("stream_options"), None);
        assert_eq!(
            value.get("model").and_then(Value::as_str),
            Some("gpt-5-mini")
        );
    }

    #[test]
    fn disable_streaming_payload_leaves_non_json_unchanged() {
        let payload = Bytes::from_static(b"not-json");

        let sanitized = disable_streaming_payload(payload.clone());

        assert_eq!(sanitized, payload);
    }

    #[test]
    fn enable_streaming_payload_sets_chat_completions_stream_fields() {
        let payload = Bytes::from_static(br#"{"model":"gpt-5-mini","messages":[]}"#);

        let updated = enable_streaming_payload(payload, ProviderFormat::ChatCompletions);
        let value: Value = serde_json::from_slice(&updated).unwrap();

        assert_eq!(value.get("stream"), Some(&Value::Bool(true)));
        assert_eq!(value.get("stream_options"), None);
    }

    #[test]
    fn enable_streaming_payload_preserves_existing_stream_options() {
        let payload = Bytes::from_static(
            br#"{"model":"gpt-5-mini","messages":[],"stream":false,"stream_options":{"include_usage":false,"foo":"bar"}}"#,
        );

        let updated = enable_streaming_payload(payload, ProviderFormat::ChatCompletions);
        let value: Value = serde_json::from_slice(&updated).unwrap();

        assert_eq!(value.get("stream"), Some(&Value::Bool(true)));
        assert_eq!(
            value.get("stream_options"),
            Some(&lingua::serde_json::json!({"include_usage": false, "foo": "bar"}))
        );
    }

    #[test]
    fn enable_streaming_payload_sets_responses_stream_flag() {
        let payload = Bytes::from_static(br#"{"model":"gpt-5","input":"hello"}"#);

        let updated = enable_streaming_payload(payload, ProviderFormat::Responses);
        let value: Value = serde_json::from_slice(&updated).unwrap();

        assert_eq!(value.get("stream"), Some(&Value::Bool(true)));
    }

    #[test]
    fn enable_streaming_payload_sets_anthropic_stream_flag() {
        let payload = Bytes::from_static(
            br#"{"model":"claude-haiku-4-5","messages":[{"role":"user","content":"hi"}]}"#,
        );

        let updated = enable_streaming_payload(payload, ProviderFormat::Anthropic);
        let value: Value = serde_json::from_slice(&updated).unwrap();

        assert_eq!(value.get("stream"), Some(&Value::Bool(true)));
    }

    #[test]
    fn enable_streaming_payload_leaves_google_payload_unchanged_for_path_based_streaming() {
        let payload = Bytes::from_static(
            br#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"temperature":0}}"#,
        );

        let updated = enable_streaming_payload(payload.clone(), ProviderFormat::Google);

        assert_eq!(
            updated, payload,
            "google streaming is selected by the provider path, not the payload body"
        );
    }

    #[test]
    fn client_headers_applies_user_configured_headers() {
        let mut client_headers = ClientHeaders::default();
        client_headers
            .insert_user_configured("x-custom-tenant-id", "tenant-abc")
            .expect("tenant header");
        client_headers
            .insert_user_configured("x-custom-trace-id", "trace-xyz")
            .expect("trace header");
        let mut headers = HeaderMap::new();

        client_headers.apply(&mut headers);

        assert_eq!(
            headers
                .get("x-custom-tenant-id")
                .and_then(|value| value.to_str().ok()),
            Some("tenant-abc")
        );
        assert_eq!(
            headers
                .get("x-custom-trace-id")
                .and_then(|value| value.to_str().ok()),
            Some("trace-xyz")
        );
    }
}
