use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use lingua::ProviderFormat;
use lingua::serde_json::Value;
use reqwest::Url;

use crate::auth::AuthConfig;
use crate::catalog::ModelSpec;
use crate::client::ClientSettings;
use crate::error::{Error, Result};
use crate::providers::{ClientHeaders, OpenAIProvider, Provider, v1_api_url};
use crate::streaming::RawResponseStream;

#[derive(Debug, Clone)]
pub struct BasetenConfig {
    pub endpoint: Url,
    pub timeout: Option<Duration>,
}

impl Default for BasetenConfig {
    fn default() -> Self {
        Self {
            endpoint: Url::parse("https://inference.baseten.co/v1").expect("valid default URL"),
            timeout: None,
        }
    }
}

/// Baseten's OpenAI-compatible APIs and native System One decisions.
#[derive(Debug, Clone)]
pub struct BasetenProvider {
    openai: OpenAIProvider,
}

impl BasetenProvider {
    pub fn new(config: BasetenConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: BasetenConfig,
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
        let config = BasetenConfig::default();
        let openai = OpenAIProvider::from_config(
            Some(endpoint.unwrap_or(&config.endpoint)),
            endpoint_template,
            timeout,
            metadata,
            client_settings,
        )?
        .with_provider_alias("baseten");
        Ok(Self { openai })
    }
}

#[async_trait]
impl Provider for BasetenProvider {
    fn id(&self) -> &'static str {
        "baseten"
    }

    fn provider_formats(&self) -> Vec<ProviderFormat> {
        vec![
            ProviderFormat::ChatCompletions,
            ProviderFormat::Responses,
            ProviderFormat::Decisions,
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
                let base = self.openai.resolve_base(Some(&spec.model))?;
                let url = v1_api_url(&base, "systemone")?;
                self.openai
                    .complete_at_url(url, payload, auth, client_headers, true)
                    .await
            }
            ProviderFormat::ChatCompletions
            | ProviderFormat::Responses
            | ProviderFormat::Decisions => {
                self.openai
                    .complete(payload, auth, spec, format, client_headers)
                    .await
            }
            ProviderFormat::Anthropic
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
                "Baseten System One decisions do not support streaming".into(),
            )),
            ProviderFormat::ChatCompletions
            | ProviderFormat::Responses
            | ProviderFormat::Decisions => {
                self.openai
                    .complete_stream(payload, auth, spec, format, client_headers)
                    .await
            }
            ProviderFormat::Anthropic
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
