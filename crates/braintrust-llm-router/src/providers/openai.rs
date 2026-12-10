use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use lingua::serde_json::Value;
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderValue};

use crate::auth::AuthConfig;
use crate::catalog::ModelSpec;
use crate::client::{ClientSettings, build_middleware_client};
use crate::error::{Error, Result, UpstreamHttpError};
use crate::providers::{ClientHeaders, parse_retry_after};
use crate::streaming::{RawResponseStream, sse_stream};
use lingua::ProviderFormat;
use reqwest_middleware::ClientWithMiddleware;

#[derive(Debug, Clone)]
pub struct OpenAIConfig {
    pub endpoint: Url,
    pub endpoint_template: Option<String>,
    pub organization: Option<String>,
    pub project: Option<String>,
    pub timeout: Option<Duration>,
    pub api_version: Option<String>,
}

impl Default for OpenAIConfig {
    fn default() -> Self {
        Self {
            endpoint: Url::parse("https://api.openai.com/v1").expect("valid default URL"),
            endpoint_template: None,
            organization: None,
            project: None,
            timeout: None,
            api_version: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenAIProvider {
    client: ClientWithMiddleware,
    config: OpenAIConfig,
    endpoint_template: Option<String>,
    provider_alias: String,
}

impl OpenAIProvider {
    pub fn new(config: OpenAIConfig) -> Result<Self> {
        Self::new_with_client_settings(config, ClientSettings::default())
    }

    pub fn new_with_client_settings(
        config: OpenAIConfig,
        mut settings: ClientSettings,
    ) -> Result<Self> {
        if let Some(timeout) = config.timeout {
            settings.request_timeout = timeout;
        }
        let client = build_middleware_client(&settings)?;
        let endpoint_template = config.endpoint_template.clone();
        Ok(Self {
            client,
            endpoint_template,
            config,
            provider_alias: "openai".to_string(),
        })
    }

    pub fn with_provider_alias(mut self, provider_alias: impl Into<String>) -> Self {
        self.provider_alias = provider_alias.into();
        self
    }

    /// Create an OpenAI provider from configuration parameters.
    ///
    /// Extracts OpenAI-specific options from metadata:
    /// - `organization_id`: OpenAI organization ID
    /// - `project`: OpenAI project ID
    /// - `api_version`: API version string
    pub fn from_config(
        endpoint: Option<&Url>,
        endpoint_template: Option<&str>,
        timeout: Option<Duration>,
        metadata: &std::collections::HashMap<String, Value>,
        client_settings: Option<ClientSettings>,
    ) -> Result<Self> {
        let mut config = OpenAIConfig::default();

        // Endpoint (either template or direct URL)
        if let Some(template) = endpoint_template {
            config.endpoint_template = Some(template.to_string());
            // Parse template with placeholder replaced for validation
            let fallback = template.replace("<model>", "default");
            config.endpoint = Url::parse(&fallback)
                .map_err(|e| Error::InvalidRequest(format!("invalid endpoint template: {e}")))?;
        } else if let Some(ep) = endpoint {
            config.endpoint = ep.clone();
        }

        // Timeout
        if let Some(t) = timeout {
            config.timeout = Some(t);
        }

        // OpenAI-specific metadata
        if let Some(org) = metadata.get("organization_id").and_then(Value::as_str) {
            config.organization = Some(org.to_string());
        }
        if let Some(project) = metadata.get("project").and_then(Value::as_str) {
            config.project = Some(project.to_string());
        }
        if let Some(version) = metadata.get("api_version").and_then(Value::as_str) {
            config.api_version = Some(version.to_string());
        }

        Self::new_with_client_settings(config, client_settings.unwrap_or_default())
    }

    pub(super) fn resolve_base(&self, model: Option<&str>) -> Result<Url> {
        if let Some(template) = &self.endpoint_template {
            let replacement = model.filter(|s| !s.is_empty()).unwrap_or("default");
            let resolved = template.replace("<model>", replacement);
            Url::parse(&resolved).map_err(|e| {
                Error::InvalidRequest(format!("invalid OpenAI endpoint template: {e}"))
            })
        } else {
            Ok(self.config.endpoint.clone())
        }
    }

    fn chat_url(&self, model: Option<&str>) -> Result<Url> {
        let mut url = self.resolve_base(model)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| Error::InvalidRequest("endpoint must be absolute".into()))?;
            segments.pop_if_empty();
            segments.push("chat");
            segments.push("completions");
        }
        if let Some(version) = &self.config.api_version {
            url.query_pairs_mut().append_pair("api-version", version);
        }
        Ok(url)
    }

    fn responses_url(&self, model: Option<&str>) -> Result<Url> {
        let mut url = self.resolve_base(model)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| Error::InvalidRequest("endpoint must be absolute".into()))?;
            segments.pop_if_empty();
            segments.push("responses");
        }
        if let Some(version) = &self.config.api_version {
            url.query_pairs_mut().append_pair("api-version", version);
        }
        Ok(url)
    }

    fn decisions_url(&self, model: Option<&str>) -> Result<Url> {
        let mut url = self.resolve_base(model)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| Error::InvalidRequest("endpoint must be absolute".into()))?;
            segments.pop_if_empty();
            segments.push("decisions");
        }
        if let Some(version) = &self.config.api_version {
            url.query_pairs_mut().append_pair("api-version", version);
        }
        Ok(url)
    }

    fn messages_url(&self, model: Option<&str>) -> Result<Url> {
        let mut url = self.resolve_base(model)?;
        url.path_segments_mut()
            .map_err(|_| Error::InvalidRequest("endpoint must be absolute".into()))?
            .pop_if_empty()
            .push("messages");
        if let Some(version) = &self.config.api_version {
            url.query_pairs_mut().append_pair("api-version", version);
        }
        Ok(url)
    }

    fn completion_url(&self, model: &str, format: ProviderFormat) -> Result<Url> {
        match format {
            ProviderFormat::Responses => self.responses_url(Some(model)),
            ProviderFormat::Decisions => self.decisions_url(Some(model)),
            ProviderFormat::Anthropic if serves_anthropic_messages(&self.provider_alias) => {
                self.messages_url(Some(model))
            }
            ProviderFormat::ChatCompletions
            | ProviderFormat::Anthropic
            | ProviderFormat::Google
            | ProviderFormat::Mistral
            | ProviderFormat::Converse
            | ProviderFormat::GoogleDecisions
            | ProviderFormat::TypeSafe
            | ProviderFormat::BedrockAnthropic
            | ProviderFormat::VertexAnthropic
            | ProviderFormat::Unknown => self.chat_url(Some(model)),
            _ => Err(Error::NoProvider(format)),
        }
    }

    pub(super) async fn complete_at_url(
        &self,
        url: Url,
        payload: Bytes,
        auth: &AuthConfig,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes> {
        let mut headers = self.build_headers(client_headers);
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
                provider: self.provider_alias.clone(),
                source: anyhow::anyhow!("HTTP {status}: {text}"),
                retry_after: parse_retry_after(status, &headers, SystemTime::now()),
                http: Some(UpstreamHttpError::new(
                    status.as_u16(),
                    headers,
                    text.clone(),
                )),
            });
        }

        Ok(response.bytes().await?)
    }

    fn apply_headers(&self, headers: &mut HeaderMap) {
        if let Some(org) = &self.config.organization {
            headers.insert(
                "OpenAI-Organization",
                HeaderValue::from_str(org).unwrap_or_else(|_| HeaderValue::from_static("")),
            );
        }
        if let Some(project) = &self.config.project {
            headers.insert(
                "OpenAI-Project",
                HeaderValue::from_str(project).unwrap_or_else(|_| HeaderValue::from_static("")),
            );
        }
    }

    fn build_headers(&self, client_headers: &ClientHeaders) -> HeaderMap {
        let mut headers = client_headers.to_json_headers();
        self.apply_headers(&mut headers);
        headers
    }
}

#[async_trait]
impl crate::providers::Provider for OpenAIProvider {
    fn id(&self) -> &'static str {
        "openai"
    }

    fn matches_provider_alias(&self, alias: &str) -> bool {
        self.provider_alias == alias
    }

    fn chat_completions_accepts_reasoning_with_tools(&self) -> bool {
        self.provider_alias == "vercel_ai_gateway"
    }

    fn provider_formats(&self) -> Vec<ProviderFormat> {
        let mut formats = vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses];
        if self.provider_alias == "openai" {
            formats.push(ProviderFormat::Decisions);
        } else if serves_anthropic_messages(&self.provider_alias) {
            formats.push(ProviderFormat::Anthropic);
        }
        formats
    }

    async fn complete(
        &self,
        payload: Bytes,
        auth: &AuthConfig,
        spec: &ModelSpec,
        format: ProviderFormat,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes> {
        let url = self.completion_url(&spec.model, format)?;

        self.complete_at_url(url, payload, auth, client_headers)
            .await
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

        if format == ProviderFormat::Decisions {
            return Err(Error::InvalidRequest(
                "the decisions API does not support streaming".into(),
            ));
        }

        // Router should have already added stream options to payload
        let url = self.completion_url(&spec.model, format)?;

        let mut headers = self.build_headers(client_headers);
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
            let text = response.text().await.unwrap_or_default();
            return Err(Error::Provider {
                provider: "openai".to_string(),
                source: anyhow::anyhow!("HTTP {status}: {text}"),
                retry_after: None,
                http: Some(UpstreamHttpError::new(
                    status.as_u16(),
                    headers,
                    text.clone(),
                )),
            });
        }

        Ok(sse_stream(response))
    }

    async fn health_check(&self, auth: &AuthConfig) -> Result<()> {
        let url = self.chat_url(None)?;
        let mut headers = self.build_headers(&ClientHeaders::default());
        auth.apply_headers(&mut headers)?;

        let response = self.client.get(url).headers(headers).send().await?;

        if response.status().is_success() {
            Ok(())
        } else {
            Err(Error::Provider {
                provider: "openai".to_string(),
                source: anyhow::anyhow!("status {}", response.status()),
                retry_after: None,
                http: None,
            })
        }
    }
}

/// Information about an OpenAI-compatible provider's default endpoint.
#[derive(Debug, Clone, Copy)]
pub struct OpenAICompatibleEndpoint {
    /// The base URL for the provider's API.
    pub url: &'static str,
    /// Whether the URL is a template containing `<model>` placeholder.
    pub is_template: bool,
}

/// Returns true if the provider kind uses the OpenAI API format.
///
/// These providers accept OpenAI-formatted requests and can be used
/// with the `OpenAIProvider` implementation.
pub fn is_openai_compatible(kind: &str) -> bool {
    matches!(
        kind,
        "groq"
            | "fireworks"
            | "perplexity"
            | "together"
            | "replicate"
            | "lepton"
            | "baseten"
            | "cerebras"
            | "xai"
            | "xAI"
            | "ollama"
            | "databricks"
            | "cohere"
            | "openrouter"
            | "relace"
            | "meta"
            | "vercel_ai_gateway"
            | "saladcloud"
    )
}

/// Returns the default endpoint for an OpenAI-compatible provider.
///
/// Returns `None` for unknown providers or providers that require
/// explicit endpoint configuration (like databricks).
pub fn openai_compatible_endpoint(kind: &str) -> Option<OpenAICompatibleEndpoint> {
    match kind {
        "groq" => Some(OpenAICompatibleEndpoint {
            url: "https://api.groq.com/openai/v1",
            is_template: false,
        }),
        "fireworks" => Some(OpenAICompatibleEndpoint {
            url: "https://api.fireworks.ai/inference/v1",
            is_template: false,
        }),
        "perplexity" => Some(OpenAICompatibleEndpoint {
            url: "https://api.perplexity.ai",
            is_template: false,
        }),
        "together" => Some(OpenAICompatibleEndpoint {
            url: "https://api.together.xyz/v1",
            is_template: false,
        }),
        "replicate" => Some(OpenAICompatibleEndpoint {
            url: "https://openai-proxy.replicate.com/v1",
            is_template: false,
        }),
        "lepton" => Some(OpenAICompatibleEndpoint {
            url: "https://<model>.lepton.run/api/v1/",
            is_template: true,
        }),
        "baseten" => Some(OpenAICompatibleEndpoint {
            url: "https://inference.baseten.co/v1",
            is_template: false,
        }),
        "cerebras" => Some(OpenAICompatibleEndpoint {
            url: "https://api.cerebras.ai/v1",
            is_template: false,
        }),
        "xai" | "xAI" => Some(OpenAICompatibleEndpoint {
            url: "https://api.x.ai/v1",
            is_template: false,
        }),
        "ollama" => Some(OpenAICompatibleEndpoint {
            url: "http://127.0.0.1:11434/v1",
            is_template: false,
        }),
        "cohere" => Some(OpenAICompatibleEndpoint {
            url: "https://api.cohere.com/compatibility/v1",
            is_template: false,
        }),
        "openrouter" => Some(OpenAICompatibleEndpoint {
            url: "https://openrouter.ai/api/v1",
            is_template: false,
        }),
        "relace" => Some(OpenAICompatibleEndpoint {
            url: "https://models.relace.ai/v1",
            is_template: false,
        }),
        "meta" => Some(OpenAICompatibleEndpoint {
            url: "https://api.meta.ai/v1",
            is_template: false,
        }),
        "saladcloud" => Some(OpenAICompatibleEndpoint {
            url: "https://ai.salad.cloud/v1",
            is_template: false,
        }),
        "vercel_ai_gateway" => Some(OpenAICompatibleEndpoint {
            url: "https://ai-gateway.vercel.sh/v1",
            is_template: false,
        }),
        _ => None,
    }
}

/// Returns true if the provider serves Anthropic Messages at `{base}/messages`.
fn serves_anthropic_messages(kind: &str) -> bool {
    matches!(kind, "meta" | "vercel_ai_gateway")
}

#[cfg(test)]
mod tests {
    use super::*;

    // The published base URL is shared by all three native protocols.
    #[test]
    fn native_messages_providers_use_native_completion_paths() {
        assert_native_completion_paths("meta", "https://api.meta.ai/v1");
        assert_native_completion_paths("vercel_ai_gateway", "https://ai-gateway.vercel.sh/v1");
    }

    fn assert_native_completion_paths(kind: &str, base_url: &str) {
        assert!(is_openai_compatible(kind));
        let endpoint = openai_compatible_endpoint(kind).expect("default endpoint");
        assert_eq!(endpoint.url, base_url);
        assert!(!endpoint.is_template);
        let provider = OpenAIProvider::new(OpenAIConfig {
            endpoint: Url::parse(endpoint.url).unwrap(),
            ..Default::default()
        })
        .unwrap()
        .with_provider_alias(kind);
        for (format, path) in [
            (ProviderFormat::ChatCompletions, "chat/completions"),
            (ProviderFormat::Responses, "responses"),
            (ProviderFormat::Anthropic, "messages"),
        ] {
            assert_eq!(
                provider
                    .completion_url("creator/test-model.1", format)
                    .unwrap()
                    .as_str(),
                format!("{base_url}/{path}"),
            );
        }
    }

    // An explicitly configured API version applies to native Messages too.
    #[test]
    fn meta_messages_preserves_configured_api_version() {
        let provider = OpenAIProvider::new(OpenAIConfig {
            endpoint: Url::parse("https://meta.example/v1/").unwrap(),
            api_version: Some("test-version".into()),
            ..Default::default()
        })
        .unwrap()
        .with_provider_alias("meta");
        assert_eq!(
            provider
                .completion_url("muse-wonder-1.0", ProviderFormat::Anthropic)
                .unwrap()
                .as_str(),
            "https://meta.example/v1/messages?api-version=test-version",
        );
    }

    #[test]
    fn relace_uses_models_chat_endpoint() {
        assert!(is_openai_compatible("relace"));
        let endpoint = openai_compatible_endpoint("relace").expect("Relace endpoint");
        assert_eq!(endpoint.url, "https://models.relace.ai/v1");
        assert!(!endpoint.is_template);

        let provider = OpenAIProvider::new(OpenAIConfig {
            endpoint: Url::parse(endpoint.url).unwrap(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            provider.chat_url(Some("test-judge")).unwrap().as_str(),
            "https://models.relace.ai/v1/chat/completions"
        );
    }

    #[test]
    fn resolves_template_endpoint() {
        let config = OpenAIConfig {
            endpoint_template: Some("https://<model>.lepton.run/api/v1/".into()),
            ..Default::default()
        };
        let provider = OpenAIProvider::new(config).unwrap();
        let url = provider.chat_url(Some("my-model")).expect("url");
        assert_eq!(url.host_str().unwrap(), "my-model.lepton.run");
        assert!(url.path().ends_with("/chat/completions"));
    }

    #[test]
    fn resolves_responses_url() {
        let provider = OpenAIProvider::new(OpenAIConfig::default()).unwrap();
        let url = provider.responses_url(Some("gpt-4o")).expect("url");
        assert_eq!(url.as_str(), "https://api.openai.com/v1/responses");
    }

    #[test]
    fn resolves_template_responses_url() {
        let config = OpenAIConfig {
            endpoint_template: Some("https://<model>.lepton.run/api/v1/".into()),
            ..Default::default()
        };
        let provider = OpenAIProvider::new(config).unwrap();
        let url = provider.responses_url(Some("my-model")).expect("url");
        assert_eq!(url.host_str().unwrap(), "my-model.lepton.run");
        assert!(url.path().ends_with("/responses"));
    }

    #[test]
    fn uses_fallback_when_no_model_provided() {
        let config = OpenAIConfig {
            endpoint_template: Some("https://<model>.lepton.run/api/v1/".into()),
            ..Default::default()
        };
        let provider = OpenAIProvider::new(config).unwrap();
        let url = provider.chat_url(None).expect("url");
        assert!(url.as_str().contains("default.lepton.run"));
    }
}
