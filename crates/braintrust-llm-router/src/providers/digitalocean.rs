use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use lingua::ProviderFormat;
use reqwest::Url;
use reqwest_middleware::ClientWithMiddleware;

use crate::auth::AuthConfig;
use crate::catalog::ModelSpec;
use crate::client::{ClientSettings, build_middleware_client};
use crate::error::{Error, Result, UpstreamHttpError};
use crate::providers::{ClientHeaders, parse_retry_after, v1_api_url};
use crate::streaming::RawResponseStream;

#[derive(Debug, Clone)]
pub struct DigitalOceanConfig {
    /// Resource base URL.
    pub endpoint: Url,
    pub timeout: Option<Duration>,
}

impl Default for DigitalOceanConfig {
    fn default() -> Self {
        Self {
            endpoint: Url::parse("https://inference.do-ai.run").expect("valid default URL"),
            timeout: None,
        }
    }
}

/// DigitalOcean System One decision provider.
#[derive(Debug, Clone)]
pub struct DigitalOceanProvider {
    client: ClientWithMiddleware,
    config: DigitalOceanConfig,
}

impl DigitalOceanProvider {
    pub fn new(config: DigitalOceanConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: DigitalOceanConfig,
        mut settings: ClientSettings,
    ) -> Result<Self> {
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
        let mut config = DigitalOceanConfig::default();
        if let Some(endpoint) = endpoint {
            config.endpoint = endpoint.clone();
        }
        config.timeout = timeout;
        Self::new_with_client_settings(config, client_settings.unwrap_or_default())
    }
}

#[async_trait]
impl crate::providers::Provider for DigitalOceanProvider {
    fn id(&self) -> &'static str {
        "digitalocean"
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
        let url = v1_api_url(&self.config.endpoint, "systemone")?;
        let mut headers = client_headers.to_json_headers();
        auth.apply_headers(&mut headers)?;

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
                provider: "digitalocean".to_string(),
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
            "DigitalOcean System One does not support streaming".into(),
        ))
    }

    async fn health_check(&self, _auth: &AuthConfig) -> Result<()> {
        Err(Error::InvalidRequest(
            "DigitalOcean System One health checks are not supported".into(),
        ))
    }
}
