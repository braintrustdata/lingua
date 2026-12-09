use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use lingua::ProviderFormat;
use lingua::serde_json::{self, Value};
use reqwest::Url;
use reqwest::header::HeaderValue;
use reqwest_middleware::ClientWithMiddleware;

use crate::auth::AuthConfig;
use crate::catalog::ModelSpec;
use crate::client::{ClientSettings, build_middleware_client};
use crate::error::{Error, Result, UpstreamHttpError};
use crate::providers::{ClientHeaders, parse_retry_after, v1_api_url};
use crate::streaming::RawResponseStream;

#[derive(Debug, Clone)]
pub struct ParallelConfig {
    pub endpoint: Url,
    pub timeout: Option<Duration>,
}

impl Default for ParallelConfig {
    fn default() -> Self {
        Self {
            endpoint: Url::parse("https://api.parallel.ai").expect("valid default URL"),
            timeout: None,
        }
    }
}

/// Parallel decisions using the System One wire format.
#[derive(Debug, Clone)]
pub struct ParallelProvider {
    client: ClientWithMiddleware,
    config: ParallelConfig,
}

impl ParallelProvider {
    pub fn new(config: ParallelConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: ParallelConfig,
        mut settings: ClientSettings,
    ) -> Result<Self> {
        if !matches!(config.endpoint.scheme(), "http" | "https") {
            return Err(Error::InvalidRequest(
                "Parallel endpoint must use HTTP or HTTPS".into(),
            ));
        }
        if let Some(timeout) = config.timeout {
            settings.request_timeout = timeout;
        }
        let client = build_middleware_client(&settings)?;
        Ok(Self { client, config })
    }

    pub fn from_config(
        endpoint: Option<&Url>,
        timeout: Option<Duration>,
        client_settings: Option<ClientSettings>,
    ) -> Result<Self> {
        let mut config = ParallelConfig::default();
        if let Some(endpoint) = endpoint {
            config.endpoint = endpoint.clone();
        }
        config.timeout = timeout;
        Self::new_with_client_settings(config, client_settings.unwrap_or_default())
    }
}

#[async_trait]
impl crate::providers::Provider for ParallelProvider {
    fn id(&self) -> &'static str {
        "parallel"
    }

    fn provider_formats(&self) -> Vec<ProviderFormat> {
        vec![ProviderFormat::TypeSafe]
    }

    async fn complete(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes> {
        if format != ProviderFormat::TypeSafe {
            return Err(Error::NoProvider(format));
        }
        // The model selects the router route; Parallel selects its model with mode.
        // Preserve native fields without supplying a mode the caller did not send.
        #[derive(serde::Deserialize, serde::Serialize)]
        struct Request {
            #[serde(rename = "model", skip_serializing)]
            _model: Option<serde::de::IgnoredAny>,
            #[serde(flatten)]
            fields: std::collections::BTreeMap<String, Value>,
        }
        let request: Request = serde_json::from_slice(&payload)?;
        let payload = serde_json::to_vec(&request)?;
        let url = v1_api_url(&self.config.endpoint, "decisions")?;
        let mut headers = client_headers.to_json_headers();
        if let Some(key) = auth.api_key() {
            headers.insert(
                "x-api-key",
                HeaderValue::from_str(key)
                    .map_err(|error| Error::Auth(format!("invalid Parallel API key: {error}")))?,
            );
        } else {
            auth.apply_headers(&mut headers)?;
        }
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
            let text = response
                .text()
                .await
                .unwrap_or_else(|error| format!("failed to read response body: {error}"));
            return Err(Error::Provider {
                provider: "parallel".to_string(),
                source: anyhow::anyhow!("HTTP {status}: {text}"),
                retry_after: parse_retry_after(status, &headers, SystemTime::now()),
                http: Some(UpstreamHttpError::new(status.as_u16(), headers, text)),
            });
        }
        // Parallel reports mode rather than model. Preserve all other response fields.
        #[derive(serde::Deserialize, serde::Serialize)]
        struct Response {
            model: Option<String>,
            #[serde(flatten)]
            fields: std::collections::BTreeMap<String, Value>,
        }
        let bytes = response.bytes().await?;
        let mut response: Response = serde_json::from_slice(&bytes)?;
        if response.model.is_some() {
            return Ok(bytes);
        }
        response.model = Some(spec.model.clone());
        Ok(Bytes::from(serde_json::to_vec(&response)?))
    }

    async fn complete_stream(
        &self,
        _payload: Bytes,
        _auth: &AuthConfig,
        _spec: &ModelSpec,
        _format: ProviderFormat,
        _client_headers: &ClientHeaders,
    ) -> Result<RawResponseStream> {
        Err(Error::InvalidRequest(
            "Parallel decisions do not support streaming".into(),
        ))
    }

    async fn health_check(&self, _auth: &AuthConfig) -> Result<()> {
        Err(Error::InvalidRequest(
            "Parallel does not document a health check endpoint".into(),
        ))
    }
}
