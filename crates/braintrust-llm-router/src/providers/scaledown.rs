use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use lingua::ProviderFormat;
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
pub struct ScaleDownConfig {
    pub endpoint: Url,
    pub timeout: Option<Duration>,
}

impl Default for ScaleDownConfig {
    fn default() -> Self {
        Self {
            endpoint: Url::parse("https://api.scaledown.ai").expect("valid default URL"),
            timeout: None,
        }
    }
}

/// ScaleDown decisions using the System One wire format.
#[derive(Debug, Clone)]
pub struct ScaleDownProvider {
    client: ClientWithMiddleware,
    config: ScaleDownConfig,
}

impl ScaleDownProvider {
    pub fn new(config: ScaleDownConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: ScaleDownConfig,
        mut settings: ClientSettings,
    ) -> Result<Self> {
        if !matches!(config.endpoint.scheme(), "http" | "https") {
            return Err(Error::InvalidRequest(
                "ScaleDown endpoint must use HTTP or HTTPS".into(),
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
        let mut config = ScaleDownConfig::default();
        if let Some(endpoint) = endpoint {
            config.endpoint = endpoint.clone();
        }
        config.timeout = timeout;
        Self::new_with_client_settings(config, client_settings.unwrap_or_default())
    }
}

#[async_trait]
impl crate::providers::Provider for ScaleDownProvider {
    fn id(&self) -> &'static str {
        "scaledown"
    }

    fn provider_formats(&self) -> Vec<ProviderFormat> {
        vec![ProviderFormat::TypeSafe]
    }

    async fn complete(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        _spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes> {
        if format != ProviderFormat::TypeSafe {
            return Err(Error::NoProvider(format));
        }
        let url = v1_api_url(&self.config.endpoint, "scaledown")?;
        let mut headers = client_headers.to_json_headers();
        if let Some(key) = auth.api_key() {
            headers.insert(
                "x-api-key",
                HeaderValue::from_str(key)
                    .map_err(|error| Error::Auth(format!("invalid ScaleDown API key: {error}")))?,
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
                provider: "scaledown".to_string(),
                source: anyhow::anyhow!("HTTP {status}: {text}"),
                retry_after: parse_retry_after(status, &headers, SystemTime::now()),
                http: Some(UpstreamHttpError::new(status.as_u16(), headers, text)),
            });
        }
        Ok(response.bytes().await?)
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
            "ScaleDown decisions do not support streaming".into(),
        ))
    }

    async fn health_check(&self, _auth: &AuthConfig) -> Result<()> {
        Err(Error::InvalidRequest(
            "ScaleDown does not document a health check endpoint".into(),
        ))
    }
}
