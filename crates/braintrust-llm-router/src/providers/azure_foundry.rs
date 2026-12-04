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
pub struct AzureFoundryConfig {
    /// Resource base URL; required for Microsoft Foundry.
    pub endpoint: Url,
    pub timeout: Option<Duration>,
}

/// Microsoft Foundry System One decision provider.
#[derive(Debug, Clone)]
pub struct AzureFoundryProvider {
    client: ClientWithMiddleware,
    config: AzureFoundryConfig,
}

impl AzureFoundryProvider {
    pub fn new(config: AzureFoundryConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: AzureFoundryConfig,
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
        let endpoint = endpoint
            .ok_or_else(|| Error::InvalidRequest("azure_foundry requires endpoint".into()))?;
        let config = AzureFoundryConfig {
            endpoint: endpoint.clone(),
            timeout,
        };
        Self::new_with_client_settings(config, client_settings.unwrap_or_default())
    }
}

#[async_trait]
impl crate::providers::Provider for AzureFoundryProvider {
    fn id(&self) -> &'static str {
        "azure_foundry"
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
        let mut endpoint = self.config.endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| Error::InvalidRequest("azure_foundry endpoint must be absolute".into()))?
            .pop_if_empty()
            .extend(["providers", "microsoft"]);
        let url = v1_api_url(&endpoint, "systemone")?;
        let mut headers = client_headers.to_json_headers();
        if let Some(key) = auth.api_key() {
            // Foundry API keys use api-key, including keys made with api_key_auth.
            headers.remove(reqwest::header::AUTHORIZATION);
            headers.insert(
                "api-key",
                reqwest::header::HeaderValue::from_str(key)
                    .map_err(|e| Error::Auth(format!("invalid api-key header: {e}")))?,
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
                provider: "azure_foundry".to_string(),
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
            "Microsoft Foundry System One does not support streaming".into(),
        ))
    }

    async fn health_check(&self, _auth: &AuthConfig) -> Result<()> {
        Err(Error::InvalidRequest(
            "Microsoft Foundry System One health checks are not supported".into(),
        ))
    }
}
