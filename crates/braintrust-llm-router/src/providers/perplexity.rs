use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use lingua::ProviderFormat;
use lingua::serde_json::{self, Value};
use reqwest::Url;

use crate::auth::AuthConfig;
use crate::catalog::ModelSpec;
use crate::client::ClientSettings;
use crate::error::{Error, Result};
use crate::providers::{ClientHeaders, OpenAIProvider, Provider, v1_api_url};
use crate::streaming::RawResponseStream;

#[derive(Debug, Clone)]
pub struct PerplexityConfig {
    pub endpoint: Url,
    pub timeout: Option<Duration>,
}

impl Default for PerplexityConfig {
    fn default() -> Self {
        Self {
            endpoint: Url::parse("https://api.perplexity.ai").expect("valid default URL"),
            timeout: None,
        }
    }
}

/// Perplexity's OpenAI-compatible APIs and native System One decisions.
#[derive(Debug, Clone)]
pub struct PerplexityProvider {
    openai: OpenAIProvider,
}

impl PerplexityProvider {
    pub fn new(config: PerplexityConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: PerplexityConfig,
        settings: ClientSettings,
    ) -> Result<Self> {
        Self::from_config(
            Some(&config.endpoint),
            None,
            config.timeout,
            &HashMap::new(),
            Some(settings),
        )
    }

    pub fn from_config(
        endpoint: Option<&Url>,
        endpoint_template: Option<&str>,
        timeout: Option<Duration>,
        metadata: &HashMap<String, Value>,
        client_settings: Option<ClientSettings>,
    ) -> Result<Self> {
        let config = PerplexityConfig::default();
        let openai = OpenAIProvider::from_config(
            Some(endpoint.unwrap_or(&config.endpoint)),
            endpoint_template,
            timeout,
            metadata,
            client_settings,
        )?
        .with_provider_alias("perplexity");
        Ok(Self { openai })
    }
}

#[async_trait]
impl Provider for PerplexityProvider {
    fn id(&self) -> &'static str {
        "perplexity"
    }

    fn provider_formats(&self) -> Vec<ProviderFormat> {
        vec![
            ProviderFormat::ChatCompletions,
            ProviderFormat::Responses,
            ProviderFormat::TypeSafe,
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
        match format {
            ProviderFormat::TypeSafe => {
                // Perplexity takes image_url parts in state, not TypeSafe assets.
                // Distinguish a missing field from every supplied value, even null.
                #[derive(Default, serde::Deserialize)]
                #[serde(untagged)]
                enum Assets {
                    Present(serde::de::IgnoredAny),
                    #[default]
                    Missing,
                }
                #[derive(serde::Deserialize)]
                struct Request {
                    #[serde(default)]
                    assets: Assets,
                }
                let request: Request = serde_json::from_slice(&payload).map_err(|error| {
                    Error::InvalidRequest(format!("invalid Perplexity decision request: {error}"))
                })?;
                match request.assets {
                    Assets::Present(_) => return Err(Error::InvalidRequest(
                        "Perplexity decisions do not support TypeSafe assets; use image_url parts in state instead".into(),
                    )),
                    Assets::Missing => {}
                }
                let base = self.openai.resolve_base(Some(&spec.model))?;
                let url = v1_api_url(&base, "decisions")?;
                self.openai
                    .complete_at_url(url, payload, auth, client_headers)
                    .await
            }
            ProviderFormat::ChatCompletions | ProviderFormat::Responses => {
                self.openai
                    .complete(payload, auth, spec, format, client_headers)
                    .await
            }
            ProviderFormat::Decisions
            | ProviderFormat::Anthropic
            | ProviderFormat::Google
            | ProviderFormat::GoogleDecisions
            | ProviderFormat::Mistral
            | ProviderFormat::Converse
            | ProviderFormat::BedrockAnthropic
            | ProviderFormat::VertexAnthropic
            | ProviderFormat::Unknown => Err(Error::NoProvider(format)),
        }
    }

    async fn complete_stream(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<RawResponseStream> {
        match format {
            ProviderFormat::TypeSafe => Err(Error::InvalidRequest(
                "Perplexity System One decisions do not support streaming".into(),
            )),
            ProviderFormat::ChatCompletions | ProviderFormat::Responses => {
                self.openai
                    .complete_stream(payload, auth, spec, format, client_headers)
                    .await
            }
            ProviderFormat::Decisions
            | ProviderFormat::Anthropic
            | ProviderFormat::Google
            | ProviderFormat::GoogleDecisions
            | ProviderFormat::Mistral
            | ProviderFormat::Converse
            | ProviderFormat::BedrockAnthropic
            | ProviderFormat::VertexAnthropic
            | ProviderFormat::Unknown => Err(Error::NoProvider(format)),
        }
    }

    async fn health_check(&self, auth: &AuthConfig) -> Result<()> {
        self.openai.health_check(auth).await
    }
}
