use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::sleep;

#[cfg(feature = "tracing")]
use tracing::Instrument;

use bytes::Bytes;
use futures::TryStreamExt;

use crate::auth::AuthConfig;
use crate::catalog::spec::default_alias_provider_id;
use crate::catalog::{
    ModelCatalog, ModelFlavor, ModelResolver, ModelSpec, is_gemini_api_model,
    load_catalog_from_disk,
};
use crate::client::ClientSettings;
use crate::error::{Error, Result};
use crate::providers::{
    ClientHeaders, Provider, RemoteMediaPolicy, enable_streaming_payload,
    prepare_request_with_remote_media, reject_remote_responses_audio,
    rewrite_body_model_if_required, typesafe_client_headers,
};
use crate::retry::{RetryPolicy, RetryStrategy};
use crate::streaming::{
    RawStreamChunkCapture, ResponseStream, ServedInfoCapture, transform_provider_stream,
};
use lingua::ProviderFormat;
use lingua::providers::typesafe::evidence::{DecisionEvidence, QuestionOptions};
use lingua::serde_json::Value;
use lingua::universal::ServedInfo;
use lingua::universal::decision::{DecisionParams, TypeSafeDecisionOptions};
use lingua::{DecisionResponseContext, ParsableResponseInfo, TransformError, TransformResult};
use serde::Deserialize;

// Re-export for convenience in dependent crates
pub use lingua::{RequestHints, extract_request_hints};
use reqwest::Url;

#[derive(Debug, Clone)]
pub struct CompleteResponseWithRaw {
    pub response: Bytes,
    pub raw_response: Bytes,
    pub parsable_info: ParsableResponseInfo,
    pub requires_json_response: bool,
    /// How the provider served the response. Empty when the response was not
    /// converted (same-format passthrough and decisions).
    pub served: ServedInfo,
}

/// Optional observers for a streamed completion.
#[derive(Clone, Default)]
pub struct StreamCaptures {
    /// Called with each raw provider chunk before conversion.
    pub raw_chunk: Option<RawStreamChunkCapture>,
    /// Called when a converted provider chunk reports how it was served. Same-format
    /// passthrough streams are not converted, so this is not called for them.
    pub served: Option<ServedInfoCapture>,
}

use crate::providers::{
    AnthropicProvider, AzureAiGatewayProvider, AzureFoundryProvider, AzureProvider,
    BasetenProvider, BedrockProvider, BoundlessProvider, DatabricksProvider, DigitalOceanProvider,
    GoogleProvider, HeyGenProvider, LiquidProvider, MistralProvider, ModaicProvider, NaceProvider,
    OpenAIProvider, ParallelProvider, PerplexityProvider, ScaleDownProvider, SubquadraticProvider,
    TypeSafeProvider, VertexProvider, is_openai_compatible, openai_compatible_endpoint,
};

/// Create a provider instance from configuration parameters.
///
/// This is the factory function for creating providers based on `kind`.
/// Use this with `RouterBuilder` to construct a `Router`.
///
/// # Arguments
///
/// * `kind` - Provider type: "openai", "anthropic", "azure", "google", "vertex", "bedrock", "mistral", or OpenAI-compatible
/// * `endpoint` - Custom endpoint URL (optional)
/// * `endpoint_template` - Endpoint template with `<model>` placeholder (optional, OpenAI only)
/// * `timeout` - Request timeout (optional)
/// * `metadata` - Provider-specific options (organization_id, project, api_version, etc.)
/// * `client_settings` - HTTP client settings, including optional DNS pins.
///
/// # Example
///
/// ```ignore
/// use braintrust_llm_router::{create_provider, Router, AuthConfig};
/// use std::collections::HashMap;
///
/// let metadata = HashMap::new();
/// let provider = create_provider("openai", None, None, None, &metadata, None)?;
/// let router = Router::builder()
///     .with_catalog(catalog)
///     .add_provider("openai", provider)
///     .add_auth("openai", auth)
///     .build()?;
/// ```
pub fn create_provider(
    kind: &str,
    endpoint: Option<&Url>,
    endpoint_template: Option<&str>,
    timeout: Option<Duration>,
    metadata: &HashMap<String, Value>,
    client_settings: Option<ClientSettings>,
) -> Result<Arc<dyn Provider>> {
    match kind {
        "openai" => Ok(Arc::new(OpenAIProvider::from_config(
            endpoint,
            endpoint_template,
            timeout,
            metadata,
            client_settings,
        )?)),
        "anthropic" => Ok(Arc::new(AnthropicProvider::from_config(
            endpoint,
            timeout,
            metadata,
            client_settings,
        )?)),
        "azure" => Ok(Arc::new(AzureProvider::from_config(
            endpoint,
            timeout,
            metadata,
            client_settings,
        )?)),
        "azure_ai_gateway" => Ok(Arc::new(AzureAiGatewayProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "azure_foundry" => Ok(Arc::new(AzureFoundryProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "google" => Ok(Arc::new(GoogleProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "vertex" => Ok(Arc::new(VertexProvider::from_config(
            endpoint,
            timeout,
            metadata,
            client_settings,
        )?)),
        "baseten" => Ok(Arc::new(BasetenProvider::from_config(
            endpoint,
            endpoint_template,
            timeout,
            metadata,
            client_settings,
        )?)),
        "bedrock" => Ok(Arc::new(BedrockProvider::from_config(
            endpoint,
            timeout,
            metadata,
            client_settings,
        )?)),
        "boundless" => Ok(Arc::new(BoundlessProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "databricks" => Ok(Arc::new(DatabricksProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "heygen" => Ok(Arc::new(HeyGenProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "digitalocean" => Ok(Arc::new(DigitalOceanProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "liquid" => Ok(Arc::new(LiquidProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "mistral" => Ok(Arc::new(MistralProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "modaic" => Ok(Arc::new(ModaicProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "nace" => Ok(Arc::new(NaceProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "parallel" => Ok(Arc::new(ParallelProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "perplexity" => Ok(Arc::new(PerplexityProvider::from_config(
            endpoint,
            endpoint_template,
            timeout,
            metadata,
            client_settings,
        )?)),
        "scaledown" => Ok(Arc::new(ScaleDownProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "subquadratic" => Ok(Arc::new(SubquadraticProvider::from_config(
            endpoint,
            timeout,
            client_settings,
        )?)),
        "typesafe" => Ok(Arc::new(TypeSafeProvider::from_config(
            endpoint,
            timeout,
            metadata,
            client_settings,
        )?)),
        kind if is_openai_compatible(kind) => {
            let default_endpoint = if endpoint.is_none() && endpoint_template.is_none() {
                openai_compatible_endpoint(kind)
                    .filter(|endpoint| !endpoint.is_template)
                    .map(|endpoint| Url::parse(endpoint.url).expect("valid default endpoint URL"))
            } else {
                None
            };
            Ok(Arc::new(
                OpenAIProvider::from_config(
                    endpoint.or(default_endpoint.as_ref()),
                    endpoint_template,
                    timeout,
                    metadata,
                    client_settings,
                )?
                .with_provider_alias(kind.to_ascii_lowercase()),
            ))
        }
        other => Err(Error::InvalidRequest(format!(
            "unsupported provider kind: {other}"
        ))),
    }
}

/// Resolved route information from model resolution.
#[derive(Clone)]
pub struct ProviderRoute {
    provider_alias: String,
    provider: Arc<dyn Provider>,
    auth: AuthConfig,
    spec: Arc<ModelSpec>,
    format: ProviderFormat,
    passthrough: bool,
}

impl ProviderRoute {
    pub fn provider_alias(&self) -> &str {
        self.provider_alias.as_str()
    }

    pub fn model(&self) -> &str {
        self.spec.model.as_str()
    }

    pub fn format(&self) -> ProviderFormat {
        self.format
    }
}

/// Metadata about how an incoming request was interpreted, mainly to be used
/// for observability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterMetadata {
    /// The detected format of the incoming request payload.
    ///
    /// When the request was already in the target provider's format, this reflects
    /// that format. When the payload was transformed, this is the source format
    /// that was detected.
    pub detected_input_format: ProviderFormat,

    /// Whether Lingua forwarded the request body without transforming it.
    pub lingua_passthrough: bool,

    /// The alias of the provider that was used to execute the request.
    pub provider_alias: String,

    /// The output format of the provider response, which may not always match
    /// the requested output format.
    pub provider_format: ProviderFormat,
}

#[cfg(test)]
type ResolvedProviderForTest = (
    String,
    Arc<dyn Provider>,
    AuthConfig,
    Arc<ModelSpec>,
    ProviderFormat,
);

/// Decision request prepared by the router and ready for execution.
pub struct PreparedDecisionRequest {
    provider: Arc<dyn Provider>,
    auth: AuthConfig,
    spec: Arc<ModelSpec>,
    format: ProviderFormat,
    payload: Bytes,
    response_context: DecisionResponseContext,
    strategy: RetryStrategy,
    typesafe_params: Option<TypeSafeDecisionOptions>,
}

impl PreparedDecisionRequest {
    pub fn with_evidence(
        mut self,
        questions: &[QuestionOptions],
        threshold: Option<f64>,
    ) -> Result<(Self, DecisionEvidence)> {
        if self.format != ProviderFormat::TypeSafe {
            return Err(Error::InvalidRequest(
                "extended mode requires System One".into(),
            ));
        }
        let (payload, evidence) = DecisionEvidence::prepare(&self.payload, questions, threshold)?;
        self.payload = payload;
        Ok((self, evidence))
    }

    pub fn with_params(mut self, params: DecisionParams) -> Self {
        if self.format == ProviderFormat::TypeSafe {
            self.typesafe_params = params.extras.typesafe;
        }
        self
    }
}

/// Request prepared by the router and ready for execution.
pub struct PreparedRequest {
    inner: PreparedRequestInner,
}

/// Streaming request prepared by the router and ready for execution.
pub struct PreparedStreamRequest {
    inner: PreparedRequestInner,
}

struct PreparedRequestInner {
    provider: Arc<dyn Provider>,
    auth: AuthConfig,
    spec: Arc<ModelSpec>,
    format: ProviderFormat,
    payload: Bytes,
    output_format: ProviderFormat,
    requires_json_response: bool,
    strategy: RetryStrategy,
    passthrough: bool,
}

#[derive(Clone, Copy)]
struct RequestPreparationOptions {
    rewrite_body_model: bool,
    upgrade_reasoning_tools_to_responses: bool,
}

impl Default for RequestPreparationOptions {
    fn default() -> Self {
        Self {
            rewrite_body_model: true,
            upgrade_reasoning_tools_to_responses: true,
        }
    }
}

#[derive(Deserialize)]
struct NativeResponsesMetadata {
    #[serde(rename = "input")]
    _input: serde::de::IgnoredAny,
    messages: Option<serde::de::IgnoredAny>,
    contents: Option<serde::de::IgnoredAny>,
    stream: Option<bool>,
}

#[derive(Deserialize)]
struct StreamFlagMetadata {
    stream: Option<bool>,
}

fn native_responses_requires_json_response(body: &[u8]) -> bool {
    use lingua::providers::openai::generated::{ResponseFormatType, ResponseTextParam};

    #[derive(Deserialize)]
    struct ResponseFormatMetadata {
        text: Option<ResponseTextParam>,
    }

    match lingua::serde_json::from_slice::<ResponseFormatMetadata>(body) {
        Ok(metadata) => metadata
            .text
            .and_then(|text| text.format)
            .is_some_and(|format| {
                matches!(
                    format.text_response_format_configuration_type,
                    ResponseFormatType::JsonObject | ResponseFormatType::JsonSchema
                )
            }),
        Err(_) => true,
    }
}

fn native_anthropic_metadata(body: &[u8]) -> (Option<bool>, bool) {
    #[derive(Deserialize)]
    struct OutputConfigMetadata {
        format: Option<serde::de::IgnoredAny>,
    }

    #[derive(Deserialize)]
    struct ResponseFormatMetadata {
        stream: Option<bool>,
        output_config: Option<OutputConfigMetadata>,
        output_format: Option<serde::de::IgnoredAny>,
    }

    match lingua::serde_json::from_slice::<ResponseFormatMetadata>(body) {
        Ok(metadata) => (
            metadata.stream,
            metadata
                .output_config
                .and_then(|config| config.format)
                .is_some()
                || metadata.output_format.is_some(),
        ),
        Err(_) => (None, true),
    }
}

#[cfg(test)]
async fn prepare_provider_request(
    body: Bytes,
    spec: &ModelSpec,
    format: ProviderFormat,
    stream: bool,
    options: RequestPreparationOptions,
) -> Result<(Bytes, Option<ProviderFormat>, ProviderFormat, bool, bool)> {
    prepare_provider_request_with_additional_ca_bundle(body, spec, format, stream, options, None)
        .await
}

async fn prepare_provider_request_with_additional_ca_bundle(
    body: Bytes,
    spec: &ModelSpec,
    format: ProviderFormat,
    stream: bool,
    options: RequestPreparationOptions,
    additional_ca_bundle: Option<&str>,
) -> Result<(Bytes, Option<ProviderFormat>, ProviderFormat, bool, bool)> {
    let (
        body,
        preprocessed_detected_format,
        remote_media_preprocessed,
        source_requires_json_response,
    ) = match RemoteMediaPolicy::for_format(format) {
        Some(policy) => {
            let prepared = prepare_request_with_remote_media(
                body,
                spec,
                format,
                policy,
                options.rewrite_body_model,
                additional_ca_bundle,
            )
            .await?;
            (
                prepared.bytes,
                prepared.detected_format,
                !prepared.lingua_passthrough,
                prepared.requires_json_response,
            )
        }
        _ => (body, None, false, false),
    };

    let model_override = options.rewrite_body_model.then_some(spec.model.as_str());
    let (
        transformed,
        detected_format,
        actual_format,
        maybe_rewrite_model,
        requires_json_response,
        lingua_passthrough,
    ) = match lingua::transform_request_with_options(
        body.clone(),
        format,
        model_override,
        lingua::RequestTransformOptions {
            upgrade_reasoning_tools_to_responses: options.upgrade_reasoning_tools_to_responses,
        },
    ) {
        Ok(result) => {
            let requires_json_response = result.requires_json_response;
            match result.result {
                TransformResult::PassThrough(bytes) => (
                    bytes,
                    preprocessed_detected_format,
                    format,
                    true,
                    requires_json_response,
                    !remote_media_preprocessed,
                ),
                TransformResult::Transformed {
                    bytes,
                    source_format,
                    actual_target_format,
                } => (
                    bytes,
                    preprocessed_detected_format.or(Some(source_format)),
                    actual_target_format,
                    false,
                    requires_json_response,
                    false,
                ),
            }
        }
        Err(TransformError::UnsupportedTargetFormat(_)) => (body, None, format, true, false, true),
        Err(err) => return Err(err.into()),
    };

    // Target adapters may not represent the source's JSON-output requirement.
    let requires_json_response = source_requires_json_response || requires_json_response;

    if actual_format == ProviderFormat::Responses {
        reject_remote_responses_audio(&transformed)?;
    }

    let transformed = if options.rewrite_body_model && maybe_rewrite_model {
        rewrite_body_model_if_required(transformed, actual_format, &spec.model)
    } else {
        transformed
    };

    if stream {
        // TODO: Fold streaming intent into `lingua::transform_request` once we
        // are ready to update its Rust/WASM/Python/TS call sites together.
        Ok((
            enable_streaming_payload(transformed, actual_format),
            detected_format,
            actual_format,
            requires_json_response,
            lingua_passthrough,
        ))
    } else {
        Ok((
            transformed,
            detected_format,
            actual_format,
            requires_json_response,
            lingua_passthrough,
        ))
    }
}

pub struct Router {
    catalog: Arc<ModelCatalog>,
    resolver: ModelResolver,
    providers: HashMap<String, Arc<dyn Provider>>, // alias -> provider
    auth_configs: HashMap<String, AuthConfig>,     // alias -> auth
    formats: HashMap<ProviderFormat, String>,      // format -> default alias
    retry_policy: RetryPolicy,
    remote_media_additional_ca_bundle: Option<String>,
}

impl Router {
    pub fn builder() -> RouterBuilder {
        RouterBuilder::new()
    }

    pub fn catalog(&self) -> Arc<ModelCatalog> {
        Arc::clone(&self.catalog)
    }

    // Internal method to create a prepared request, handles streaming and non-streaming requests.
    async fn create_prepared_request_internal(
        &self,
        body: Bytes,
        output_format: ProviderFormat,
        route: &ProviderRoute,
        stream: bool,
        options: RequestPreparationOptions,
    ) -> Result<(PreparedRequestInner, RouterMetadata)> {
        if output_format.is_decision()
            || route.format.is_decision()
            || route.spec.flavor == ModelFlavor::Decisions
            || route
                .provider
                .provider_formats()
                .iter()
                .all(ProviderFormat::is_decision)
        {
            return Err(Error::InvalidRequest(format!(
                "model {} only supports decision requests; use the /decisions endpoint",
                route.spec.model
            )));
        }
        let native_request = if route.passthrough || output_format != route.format {
            None
        } else {
            match output_format {
                ProviderFormat::Responses => lingua::serde_json::from_slice::<
                    NativeResponsesMetadata,
                >(&body)
                .ok()
                .filter(|metadata| metadata.messages.is_none() && metadata.contents.is_none())
                .map(|metadata| {
                    (
                        metadata.stream,
                        native_responses_requires_json_response(&body),
                    )
                }),
                ProviderFormat::Anthropic => Some(native_anthropic_metadata(&body)),
                _ => None,
            }
        };
        let (payload, detected_format, actual_format, requires_json_response, lingua_passthrough) =
            if route.passthrough {
                let body = if stream
                    && lingua::serde_json::from_slice::<StreamFlagMetadata>(&body)
                        .ok()
                        .is_none_or(|metadata| metadata.stream != Some(true))
                {
                    enable_streaming_payload(body, route.format)
                } else {
                    body
                };
                (body, None, route.format, false, true)
            } else if let Some((native_stream, requires_json_response)) = native_request {
                if route.format == ProviderFormat::Responses {
                    reject_remote_responses_audio(&body)?;
                }
                let body = if options.rewrite_body_model {
                    rewrite_body_model_if_required(body, route.format, &route.spec.model)
                } else {
                    body
                };
                let body = if stream && native_stream != Some(true) {
                    enable_streaming_payload(body, route.format)
                } else {
                    body
                };
                (body, None, route.format, requires_json_response, true)
            } else {
                prepare_provider_request_with_additional_ca_bundle(
                    body,
                    route.spec.as_ref(),
                    route.format,
                    stream,
                    RequestPreparationOptions {
                        upgrade_reasoning_tools_to_responses: !route
                            .provider
                            .chat_completions_accepts_reasoning_with_tools(),
                        ..options
                    },
                    self.remote_media_additional_ca_bundle.as_deref(),
                )
                .await?
            };
        Ok((
            PreparedRequestInner {
                provider: route.provider.clone(),
                auth: route.auth.clone(),
                spec: route.spec.clone(),
                format: actual_format,
                payload,
                output_format,
                requires_json_response,
                strategy: self.retry_policy.strategy(),
                passthrough: route.passthrough,
            },
            RouterMetadata {
                detected_input_format: detected_format.unwrap_or(route.format),
                lingua_passthrough,
                provider_alias: route.provider_alias.clone(),
                provider_format: actual_format,
            },
        ))
    }

    /// Create a prepared request from raw body bytes.
    ///
    /// # Arguments
    ///
    /// * `body` - Raw request body bytes in any supported format (OpenAI, Anthropic, Google, etc.)
    /// * `output_format` - The output format, or None to auto-detect from body
    /// * `route` - The already-resolved provider route to prepare for
    /// * `preserve_body_model` - Keep the request body's model instead of rewriting it to the route model
    ///
    /// The body will be automatically transformed to the selected provider format if needed.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.create_request",
            skip(self, body, route),
            fields(llm.model = %route.model())
        )
    )]
    pub async fn create_request(
        &self,
        body: Bytes,
        output_format: ProviderFormat,
        route: &ProviderRoute,
        preserve_body_model: bool,
    ) -> Result<(PreparedRequest, RouterMetadata)> {
        let (inner, metadata) = self
            .create_prepared_request_internal(
                body,
                output_format,
                route,
                false,
                RequestPreparationOptions {
                    rewrite_body_model: !preserve_body_model,
                    ..RequestPreparationOptions::default()
                },
            )
            .await?;
        Ok((PreparedRequest { inner }, metadata))
    }

    /// Execute a prepared request and return transformed response bytes.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.complete",
            skip(self, request, client_headers),
            fields(llm.model = %request.inner.spec.model)
        )
    )]
    pub async fn complete(
        &self,
        request: PreparedRequest,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes> {
        Ok(self
            .complete_internal(request, client_headers)
            .await?
            .response)
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.complete",
            skip(self, request, client_headers),
            fields(llm.model = %request.inner.spec.model)
        )
    )]
    pub async fn complete_with_raw_response(
        &self,
        request: PreparedRequest,
        client_headers: &ClientHeaders,
    ) -> Result<CompleteResponseWithRaw> {
        self.complete_internal(request, client_headers).await
    }

    async fn complete_internal(
        &self,
        request: PreparedRequest,
        client_headers: &ClientHeaders,
    ) -> Result<CompleteResponseWithRaw> {
        let PreparedRequestInner {
            provider,
            auth,
            spec,
            format,
            payload,
            output_format,
            requires_json_response,
            strategy,
            passthrough,
        } = request.inner;
        let fallback_response_model = spec.model.clone();
        let response_bytes = self
            .execute_with_retry(
                provider,
                &auth,
                spec,
                format,
                payload,
                strategy,
                client_headers,
            )
            .await?;
        if passthrough {
            return Ok(CompleteResponseWithRaw {
                response: response_bytes.clone(),
                raw_response: response_bytes,
                parsable_info: ParsableResponseInfo {
                    complete: false,
                    content_is_json: false,
                    saw_terminal_finish: false,
                },
                requires_json_response,
                served: ServedInfo::default(),
            });
        }
        let result = lingua::transform_response(response_bytes.clone(), output_format).map_err(
            |source| Error::ResponseTransform {
                source,
                raw_response: response_bytes.clone(),
            },
        )?;
        let response = match result.result {
            TransformResult::PassThrough(bytes) => bytes,
            TransformResult::Transformed { bytes, .. } => {
                replace_transformed_response_model(bytes, &fallback_response_model)?
            }
        };
        Ok(CompleteResponseWithRaw {
            response,
            raw_response: response_bytes,
            parsable_info: result.parsable_info,
            requires_json_response,
            served: result.served,
        })
    }

    /// Prepare an OpenAI Decisions request body for a resolved route.
    ///
    /// Routes that serve the Decisions format receive the body unchanged apart
    /// from the route's model, which `preserve_body_model` keeps as sent.
    /// TypeSafe routes receive a System One request.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.create_decision_request",
            skip(self, body, route),
            fields(llm.model = %route.model())
        )
    )]
    pub fn create_decision_request(
        &self,
        body: Bytes,
        route: &ProviderRoute,
        preserve_body_model: bool,
        input_format: ProviderFormat,
    ) -> Result<(PreparedDecisionRequest, RouterMetadata)> {
        if !route.format.is_decision() {
            return Err(Error::InvalidRequest(format!(
                "provider {} does not serve decision requests for model {}",
                route.provider_alias, route.spec.model
            )));
        }
        let body = if route.passthrough || preserve_body_model {
            body
        } else {
            rewrite_body_model_if_required(body, input_format, &route.spec.model)
        };
        let transformed = lingua::transform_decision_request(body, input_format, route.format)?;
        Ok((
            PreparedDecisionRequest {
                provider: route.provider.clone(),
                auth: route.auth.clone(),
                spec: route.spec.clone(),
                format: route.format,
                payload: transformed.payload,
                response_context: transformed.response_context,
                strategy: self.retry_policy.strategy(),
                typesafe_params: None,
            },
            RouterMetadata {
                detected_input_format: input_format,
                lingua_passthrough: route.format == input_format,
                provider_alias: route.provider_alias.clone(),
                provider_format: route.format,
            },
        ))
    }

    /// Execute a prepared decision request and return an OpenAI Decisions response.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.complete_decision",
            skip(self, request, client_headers),
            fields(llm.model = %request.spec.model)
        )
    )]
    pub async fn complete_decision(
        &self,
        request: PreparedDecisionRequest,
        client_headers: &ClientHeaders,
    ) -> Result<CompleteResponseWithRaw> {
        let PreparedDecisionRequest {
            provider,
            auth,
            spec,
            format,
            payload,
            response_context,
            strategy,
            typesafe_params,
        } = request;
        let client_headers = match typesafe_params {
            Some(params) => typesafe_client_headers(&params, client_headers),
            None => Cow::Borrowed(client_headers),
        };
        let raw_response = self
            .execute_with_retry(
                provider,
                &auth,
                spec,
                format,
                payload,
                strategy,
                &client_headers,
            )
            .await?;
        let response = lingua::transform_decision_response(raw_response.clone(), &response_context)
            .map_err(|source| Error::ResponseTransform {
                source,
                raw_response: raw_response.clone(),
            })?;
        Ok(CompleteResponseWithRaw {
            response,
            raw_response,
            parsable_info: ParsableResponseInfo {
                complete: true,
                content_is_json: true,
                saw_terminal_finish: true,
            },
            requires_json_response: false,
            served: ServedInfo::default(),
        })
    }

    /// Create a prepared streaming request from raw body bytes.
    ///
    /// # Arguments
    ///
    /// * `body` - Raw request body bytes in any supported format (OpenAI, Anthropic, Google, etc.)
    /// * `output_format` - The output format, or None to auto-detect from body
    /// * `route` - The already-resolved provider route to prepare for
    /// * `preserve_body_model` - Keep the request body's model instead of rewriting it to the route model
    ///
    /// The body will be automatically transformed to the selected provider format if needed.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.create_stream_request",
            skip(self, body, route),
            fields(llm.model = %route.model())
        )
    )]
    pub async fn create_stream_request(
        &self,
        body: Bytes,
        output_format: ProviderFormat,
        route: &ProviderRoute,
        preserve_body_model: bool,
    ) -> Result<(PreparedStreamRequest, RouterMetadata)> {
        let (inner, metadata) = self
            .create_prepared_request_internal(
                body,
                output_format,
                route,
                true,
                RequestPreparationOptions {
                    rewrite_body_model: !preserve_body_model,
                    ..RequestPreparationOptions::default()
                },
            )
            .await?;
        Ok((PreparedStreamRequest { inner }, metadata))
    }

    /// Execute a prepared streaming request.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.complete_stream",
            skip(self, request, client_headers, gateway_request_id),
            fields(llm.model = %request.inner.spec.model)
        )
    )]
    pub async fn complete_stream(
        &self,
        request: PreparedStreamRequest,
        client_headers: &ClientHeaders,
        gateway_request_id: Option<String>,
    ) -> Result<ResponseStream> {
        self.complete_stream_internal(
            request,
            client_headers,
            gateway_request_id,
            StreamCaptures::default(),
        )
        .await
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.complete_stream",
            skip(self, request, client_headers, gateway_request_id, raw_chunk_capture),
            fields(llm.model = %request.inner.spec.model)
        )
    )]
    pub async fn complete_stream_with_raw_response_capture(
        &self,
        request: PreparedStreamRequest,
        client_headers: &ClientHeaders,
        gateway_request_id: Option<String>,
        raw_chunk_capture: RawStreamChunkCapture,
    ) -> Result<ResponseStream> {
        self.complete_stream_internal(
            request,
            client_headers,
            gateway_request_id,
            StreamCaptures {
                raw_chunk: Some(raw_chunk_capture),
                served: None,
            },
        )
        .await
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "bt.router.complete_stream",
            skip(self, request, client_headers, gateway_request_id, captures),
            fields(llm.model = %request.inner.spec.model)
        )
    )]
    pub async fn complete_stream_with_captures(
        &self,
        request: PreparedStreamRequest,
        client_headers: &ClientHeaders,
        gateway_request_id: Option<String>,
        captures: StreamCaptures,
    ) -> Result<ResponseStream> {
        self.complete_stream_internal(request, client_headers, gateway_request_id, captures)
            .await
    }

    async fn complete_stream_internal(
        &self,
        request: PreparedStreamRequest,
        client_headers: &ClientHeaders,
        gateway_request_id: Option<String>,
        captures: StreamCaptures,
    ) -> Result<ResponseStream> {
        let StreamCaptures {
            raw_chunk: raw_chunk_capture,
            served: served_capture,
        } = captures;
        let PreparedRequestInner {
            provider,
            auth,
            spec,
            format,
            payload,
            output_format,
            requires_json_response: _,
            strategy: _,
            passthrough,
        } = request.inner;
        let raw_stream = provider
            .clone()
            .complete_stream(payload, &auth, spec.as_ref(), format, client_headers)
            .await?;
        if passthrough {
            return Ok(Box::pin(raw_stream.inspect_ok(move |chunk| {
                if let Some(capture) = &raw_chunk_capture {
                    capture(chunk);
                }
            })));
        }
        Ok(transform_provider_stream(
            raw_stream,
            output_format,
            gateway_request_id,
            raw_chunk_capture,
            served_capture,
        ))
    }

    /// Resolve all providers for a given model and output format.
    ///
    /// # Arguments
    ///
    /// * `model` - The model name for routing (e.g., "gpt-4", "claude-3-opus")
    /// * `output_format` - The output format, or None to auto-detect from body
    ///
    /// # Returns
    /// A vector of resolved routes, one for each provider. Returns routes in
    /// priority order.
    pub fn resolve_provider_routes(
        &self,
        model: &str,
        output_format: ProviderFormat,
        fallback_aliases: &[String],
    ) -> Result<Vec<ProviderRoute>> {
        let resolved = self.resolver.resolve(model);
        let catalogued = !matches!(&resolved, Err(Error::UnknownModel(_)));
        let (spec, catalog_format, aliases, passthrough) = match resolved {
            Ok((spec, format, aliases)) => (spec, format, aliases, false),
            Err(Error::UnknownModel(_)) if !model.is_empty() => {
                let typesafe_model = model.strip_prefix("braintrust/").unwrap_or(model);
                let is_typesafe = typesafe_model.starts_with("jev-");
                let format = if is_typesafe {
                    ProviderFormat::TypeSafe
                } else {
                    output_format
                };
                let spec = Arc::new(ModelSpec {
                    model: if is_typesafe { typesafe_model } else { model }.to_string(),
                    format,
                    flavor: if is_typesafe {
                        ModelFlavor::Decisions
                    } else {
                        ModelFlavor::Unknown
                    },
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
                    supports_streaming: !is_typesafe,
                    extra: Default::default(),
                    available_providers: Vec::new(),
                    retired: None,
                    providers: None,
                });
                let mut seen = HashSet::new();
                let default_alias = self.formats.get(&format).map(String::as_str);
                let default_alias =
                    if format == ProviderFormat::Decisions && NaceProvider::supports_model(model) {
                        default_alias
                            .filter(|alias| self.alias_matches_provider("nace", alias))
                            .or(Some("nace"))
                    } else {
                        default_alias
                    };
                let aliases = default_alias
                    .into_iter()
                    .chain(fallback_aliases.iter().map(String::as_str))
                    .filter_map(|alias| self.matching_provider_alias(alias, alias))
                    .filter(|alias| {
                        !is_typesafe
                            || self.providers.get(alias).is_some_and(|provider| {
                                provider
                                    .provider_formats()
                                    .contains(&ProviderFormat::TypeSafe)
                            })
                    })
                    .filter(|alias| seen.insert(alias.clone()))
                    .collect();
                (spec, format, aliases, !is_typesafe)
            }
            Err(error) => return Err(error),
        };
        Self::validate_http_model(&spec)?;
        if catalogued && !passthrough && !fallback_aliases.is_empty() {
            return self.resolve_provider_routes_for_failover(
                model,
                output_format,
                fallback_aliases,
            );
        }

        let routes: Vec<Result<ProviderRoute>> = aliases
            .iter()
            .map(|alias| {
                self.resolve_provider(
                    output_format,
                    spec.clone(),
                    catalog_format,
                    alias.to_string(),
                    passthrough,
                )
            })
            .collect();
        let mut first_error = None;
        let mut successes: Vec<ProviderRoute> = routes
            .into_iter()
            .filter_map(|r| match r {
                Ok(s) => Some(s),
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                    None
                }
            })
            .collect();
        if !passthrough && successes.is_empty() && fallback_aliases.is_empty() {
            if is_gemini_api_model(model) && catalog_format != ProviderFormat::Google {
                return Err(Error::NoProvider(ProviderFormat::Google));
            }
            if let Some(fallback_alias) = self.formats.get(&catalog_format).cloned() {
                // Drex can use the OpenAI wire format while listing only Nace.
                if NaceProvider::supports_model(&spec.model)
                    && !spec.available_providers.is_empty()
                    && !aliases
                        .iter()
                        .any(|alias| self.alias_matches_provider(alias, &fallback_alias))
                {
                    return Err(Error::NoProvider(catalog_format));
                }
                match self.resolve_provider(
                    output_format,
                    spec.clone(),
                    catalog_format,
                    fallback_alias.clone(),
                    false,
                ) {
                    Ok(route) => successes.push(route),
                    Err(fallback_error) => {
                        #[cfg(feature = "tracing")]
                        tracing::warn!(
                            model,
                            aliases = ?aliases,
                            fallback_alias = %fallback_alias,
                            error = %fallback_error,
                            "format fallback failed",
                        );
                        return Err(fallback_error);
                    }
                }
            }
        }
        if successes.is_empty() {
            #[cfg(feature = "tracing")]
            if let Some(error) = first_error.as_ref() {
                tracing::warn!(
                    model = %model,
                    output_format = ?output_format,
                    all_aliases = ?aliases,
                    spec = ?spec,
                    catalog_format = ?catalog_format,
                    error = %error,
                    "failed to resolve any provider aliases",
                );
            }
            #[cfg(feature = "tracing")]
            tracing::warn!(
                model,
                aliases = ?aliases,
                "no providers found for model",
            );
            return Err(first_error.unwrap_or_else(|| Error::NoProvider(catalog_format)));
        }
        Ok(successes)
    }

    fn resolve_provider_routes_for_failover(
        &self,
        model: &str,
        output_format: ProviderFormat,
        fallback_aliases: &[String],
    ) -> Result<Vec<ProviderRoute>> {
        let resolved_models = self.resolver.resolve_all_equivalent_model_routes(model)?;
        let (_, first_catalog_format, _) = resolved_models
            .first()
            .ok_or_else(|| Error::UnknownModel(model.to_string()))?;
        let mut first_error = None;
        let mut routes = Vec::new();
        let mut seen = HashSet::new();

        if let Some((spec, catalog_format, aliases)) = resolved_models.first() {
            for alias in aliases {
                match self.resolve_provider(
                    output_format,
                    spec.clone(),
                    *catalog_format,
                    alias.to_string(),
                    false,
                ) {
                    Ok(route) => {
                        seen.insert(route.provider_alias.clone());
                        routes.push(route);
                        break;
                    }
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
        }

        for fallback_alias in fallback_aliases {
            for (spec, catalog_format, aliases) in &resolved_models {
                let Some(provider_alias) = aliases
                    .iter()
                    .find_map(|alias| self.matching_provider_alias(alias, fallback_alias))
                else {
                    continue;
                };
                if seen.contains(&provider_alias) {
                    continue;
                }

                match self.resolve_provider(
                    output_format,
                    spec.clone(),
                    *catalog_format,
                    provider_alias,
                    false,
                ) {
                    Ok(route) => {
                        seen.insert(route.provider_alias.clone());
                        routes.push(route);
                        break;
                    }
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }
        }

        if routes.is_empty() {
            return Err(first_error.unwrap_or_else(|| Error::NoProvider(*first_catalog_format)));
        }

        Ok(routes)
    }

    fn matching_provider_alias(
        &self,
        resolver_alias: &str,
        requested_alias: &str,
    ) -> Option<String> {
        if self.providers.contains_key(requested_alias)
            && self.alias_matches_provider(resolver_alias, requested_alias)
        {
            return Some(requested_alias.to_string());
        }

        let mut matching_aliases = self.providers.keys().filter(|registered_alias| {
            self.alias_matches_provider(resolver_alias, registered_alias)
                && self.alias_matches_provider(requested_alias, registered_alias)
        });
        let provider_alias = matching_aliases.next()?.clone();

        matching_aliases.next().is_none().then_some(provider_alias)
    }

    fn alias_matches_provider(&self, resolver_alias: &str, provider_alias: &str) -> bool {
        if resolver_alias == provider_alias {
            return true;
        }

        if let Some(provider_id) = default_alias_provider_id(resolver_alias) {
            return self
                .providers
                .get(provider_alias)
                .is_some_and(|provider| provider.matches_provider_alias(provider_id));
        }

        if self
            .providers
            .get(provider_alias)
            .is_some_and(|provider| provider.matches_provider_alias(resolver_alias))
        {
            return true;
        }

        default_alias_provider_id(provider_alias)
            .is_some_and(|provider_id| provider_id == resolver_alias)
    }

    #[cfg(test)]
    fn resolve_providers(
        &self,
        model: &str,
        output_format: ProviderFormat,
    ) -> Result<Vec<ResolvedProviderForTest>> {
        self.resolve_provider_routes(model, output_format, &[])
            .map(|routes| {
                routes
                    .into_iter()
                    .map(|route| {
                        (
                            route.provider_alias,
                            route.provider,
                            route.auth,
                            route.spec,
                            route.format,
                        )
                    })
                    .collect()
            })
    }

    fn validate_http_model(spec: &ModelSpec) -> Result<()> {
        let voice_endpoint = match spec.flavor {
            ModelFlavor::Realtime => Some("/realtime"),
            ModelFlavor::Live => Some("/live/sessions"),
            _ => None,
        };
        if let Some(endpoint) = voice_endpoint {
            return Err(Error::InvalidRequest(format!(
                "Model {} requires the {endpoint} WebSocket endpoint",
                spec.model
            )));
        }

        Ok(())
    }

    fn resolve_provider(
        &self,
        output_format: ProviderFormat,
        spec: Arc<ModelSpec>,
        catalog_format: ProviderFormat,
        alias: String,
        passthrough: bool,
    ) -> Result<ProviderRoute> {
        Self::validate_http_model(&spec)?;

        #[cfg(feature = "tracing")]
        let registered: Vec<&str> = self.providers.keys().map(String::as_str).collect();
        if !self.providers.contains_key(alias.as_str()) {
            #[cfg(feature = "tracing")]
            tracing::debug!(
                resolver_alias = %alias,
                format = ?catalog_format,
                registered = ?registered,
                "resolver alias not found in providers"
            );
            return Err(Error::NoProvider(catalog_format));
        }
        let provider = self.providers.get(&alias).cloned().ok_or_else(|| {
            #[cfg(feature = "tracing")]
            tracing::warn!(
                alias = %alias,
                format = ?catalog_format,
                registered = ?registered,
                "no provider found for resolved alias"
            );
            Error::NoProvider(catalog_format)
        })?;
        // Nace accepts TypeSafe wire requests for Drex, but does not serve Jev
        // (or arbitrary models selected through a format fallback).
        if provider.id() == "nace" && !NaceProvider::supports_model(&spec.model) {
            return Err(Error::NoProvider(catalog_format));
        }
        if spec.is_provider_retired(&alias)
            || spec.providers.as_ref().is_some_and(|providers| {
                providers
                    .keys()
                    .any(|id| provider.matches_provider_alias(id) && spec.is_provider_retired(id))
            })
        {
            return Err(Error::NoProvider(catalog_format));
        }
        let provider_formats = provider.provider_formats();
        let format = if passthrough {
            if !provider_formats.contains(&output_format) {
                return Err(Error::NoProvider(output_format));
            }
            output_format
        } else if output_format.is_decision() {
            // Decision requests use the decision API the provider serves, since
            // native and custom model specs may describe the model as chat.
            if provider_formats.contains(&output_format) {
                output_format
            } else {
                provider_formats
                    .iter()
                    .copied()
                    .find(ProviderFormat::is_decision)
                    .unwrap_or(catalog_format)
            }
        } else if provider.id() == "databricks"
            && !DatabricksProvider::supports_responses(&spec.model)
        {
            catalog_format
        } else if provider_formats.contains(&ProviderFormat::Responses)
            && (spec.requires_responses_api()
                || (output_format == ProviderFormat::Responses
                    && matches!(
                        catalog_format,
                        ProviderFormat::ChatCompletions | ProviderFormat::Responses
                    )))
        {
            ProviderFormat::Responses
        } else if provider.id() == "azure_ai_gateway" {
            // Azure AI Gateway has distinct endpoints for each provider format.
            // Preserve the catalog transport rather than selecting a route from
            // the caller's requested output format.
            catalog_format
        } else if provider.id() == "azure" && catalog_format == ProviderFormat::Anthropic {
            // Anthropic on Azure only supports the messages format and isn’t
            // interchangeable with other APIs.
            ProviderFormat::Anthropic
        } else if provider.id() == "anthropic" {
            // Native Anthropic has two endpoints: /v1/messages (Anthropic format) and the
            // OpenAI-compatible /v1/chat/completions (ChatCompletions format). Use
            // /chat/completions only when the catalog entry was explicitly registered as
            // OpenAI format; otherwise always use the native Messages API.
            if catalog_format == ProviderFormat::ChatCompletions {
                ProviderFormat::ChatCompletions
            } else {
                ProviderFormat::Anthropic
            }
        } else if provider.id() == "bedrock" {
            catalog_format
        } else if provider.id() == "google" {
            // Google supports both native GenerateContent and an OpenAI-compatible
            // Chat Completions endpoint. Match Anthropic/Bedrock behavior: use the
            // compatibility endpoint only when the catalog explicitly declares it.
            if catalog_format == ProviderFormat::ChatCompletions {
                ProviderFormat::ChatCompletions
            } else {
                catalog_format
            }
        } else if provider.id() == "vertex"
            && output_format == ProviderFormat::ChatCompletions
            && spec.format == ProviderFormat::ChatCompletions
            && !spec.available_providers.is_empty()
        {
            ProviderFormat::ChatCompletions
        } else if output_format != catalog_format && provider_formats.contains(&output_format) {
            output_format
        } else {
            catalog_format
        };
        let auth = self
            .auth_configs
            .get(&alias)
            .cloned()
            .ok_or_else(|| Error::NoAuth(alias.clone()))?;
        Ok(ProviderRoute {
            provider_alias: alias,
            provider,
            auth,
            spec,
            format,
            passthrough,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_with_retry(
        &self,
        provider: Arc<dyn Provider>,
        auth: &AuthConfig,
        spec: Arc<ModelSpec>,
        format: ProviderFormat,
        payload: Bytes,
        mut strategy: RetryStrategy,
        client_headers: &ClientHeaders,
    ) -> Result<Bytes> {
        #[cfg(feature = "tracing")]
        let mut attempt = 0u32;

        loop {
            #[cfg(feature = "tracing")]
            {
                attempt += 1;
            }

            #[cfg(feature = "tracing")]
            let result = {
                let span = tracing::info_span!(
                    "bt.router.provider.attempt",
                    llm.provider = %provider.id(),
                    attempt = attempt,
                    http.url = tracing::field::Empty,
                    http.status_code = tracing::field::Empty,
                    http.response.version = tracing::field::Empty,
                );
                async {
                    provider
                        .complete(payload.clone(), auth, &spec, format, client_headers)
                        .await
                }
                .instrument(span.clone())
                .await
            };

            #[cfg(not(feature = "tracing"))]
            let result = provider
                .complete(payload.clone(), auth, &spec, format, client_headers)
                .await;

            match result {
                Ok(response) => return Ok(response),
                Err(err) => {
                    if let Some(delay) = strategy.next_delay(&err) {
                        #[cfg(feature = "tracing")]
                        tracing::info!(
                            llm.provider = %provider.id(),
                            attempt = attempt,
                            delay_ms = delay.as_millis() as u64,
                            error = %err,
                            "retrying after delay"
                        );
                        sleep(delay).await;
                        continue;
                    } else {
                        return Err(match err {
                            Error::Http(source) => Error::UpstreamUnavailable {
                                provider: provider.id().to_string(),
                                source: source.into(),
                            },
                            Error::Middleware(source) => Error::UpstreamUnavailable {
                                provider: provider.id().to_string(),
                                source: source.into(),
                            },
                            other => other,
                        });
                    }
                }
            }
        }
    }
}

fn replace_transformed_response_model(bytes: Bytes, model: &str) -> Result<Bytes> {
    if !bytes
        .windows(br#""model":"transformed""#.len())
        .any(|window| window == br#""model":"transformed""#)
    {
        return Ok(bytes);
    }

    #[derive(Deserialize)]
    struct ResponseModelView {
        model: Option<String>,
    }

    let model_view: ResponseModelView = lingua::serde_json::from_slice(&bytes)?;
    if model_view.model.as_deref() != Some("transformed") {
        return Ok(bytes);
    }

    let mut value: Value = lingua::serde_json::from_slice(&bytes)?;
    if let Some(object) = value.as_object_mut() {
        object.insert("model".to_string(), Value::String(model.to_string()));
    }

    lingua::serde_json::to_vec(&value)
        .map(Bytes::from)
        .map_err(Error::LinguaJson)
}

/// One provider registration: alias, provider, auth, and default formats.
struct ProviderEntry {
    alias: String,
    provider: Arc<dyn Provider>,
    auth: AuthConfig,
    default_for_formats: Vec<ProviderFormat>,
}

pub struct RouterBuilder {
    catalog: Option<Arc<ModelCatalog>>,
    custom_catalog: Option<ModelCatalog>,
    provider_entries: Vec<ProviderEntry>,
    retry_policy: RetryPolicy,
    remote_media_additional_ca_bundle: Option<String>,
}

impl Default for RouterBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl RouterBuilder {
    pub fn new() -> Self {
        Self {
            catalog: None,
            custom_catalog: None,
            provider_entries: Vec::new(),
            retry_policy: RetryPolicy::default(),
            remote_media_additional_ca_bundle: None,
        }
    }

    pub fn load_models(mut self, path: impl AsRef<std::path::Path>) -> Result<Self> {
        let catalog = load_catalog_from_disk(path)?;
        self.catalog = Some(catalog);
        self.custom_catalog = None;
        Ok(self)
    }

    pub fn with_catalog(mut self, catalog: Arc<ModelCatalog>) -> Self {
        self.catalog = Some(catalog);
        self.custom_catalog = None;
        self
    }

    /// Configure the router with custom models overlaid on a shared base catalog.
    ///
    /// Custom entries shadow base entries for resolution, while `Router::catalog()`
    /// continues to expose the base catalog for compatibility.
    pub fn with_overlay_catalog(mut self, base: Arc<ModelCatalog>, custom: ModelCatalog) -> Self {
        self.catalog = Some(base);
        self.custom_catalog = Some(custom);
        self
    }

    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    /// Add trusted roots for remote media downloaded while preparing provider requests.
    pub fn with_remote_media_additional_ca_bundle(mut self, bundle: Option<String>) -> Self {
        self.remote_media_additional_ca_bundle = bundle;
        self
    }

    pub fn add_provider<P>(
        mut self,
        alias: impl Into<String>,
        provider: P,
        auth: AuthConfig,
        default_for_formats: Vec<ProviderFormat>,
    ) -> Self
    where
        P: Provider + 'static,
    {
        self.provider_entries.push(ProviderEntry {
            alias: alias.into(),
            provider: Arc::new(provider),
            auth,
            default_for_formats,
        });
        self
    }

    /// Add a pre-wrapped provider (for use with `create_provider()`).
    pub fn add_provider_arc(
        mut self,
        alias: impl Into<String>,
        provider: Arc<dyn Provider>,
        auth: AuthConfig,
        default_for_formats: Vec<ProviderFormat>,
    ) -> Self {
        self.provider_entries.push(ProviderEntry {
            alias: alias.into(),
            provider,
            auth,
            default_for_formats,
        });
        self
    }

    pub fn build(self) -> Result<Router> {
        let catalog = self
            .catalog
            .ok_or_else(|| Error::InvalidRequest("model catalog not configured".into()))?;
        let resolver = match self.custom_catalog {
            Some(custom) => ModelResolver::with_overlay(Arc::clone(&catalog), custom),
            None => ModelResolver::new(Arc::clone(&catalog)),
        };

        let mut providers = HashMap::new();
        let mut auth_configs = HashMap::new();
        let mut formats = HashMap::new();
        let mut backup_formats = HashMap::new();
        for entry in self.provider_entries {
            if providers.contains_key(&entry.alias) {
                return Err(Error::InvalidRequest(format!(
                    "provider alias already exists: {}",
                    entry.alias
                )));
            }
            providers.insert(entry.alias.clone(), entry.provider.clone());
            auth_configs.insert(entry.alias.clone(), entry.auth);

            for format in entry.default_for_formats {
                if let Some(existing_alias) = formats.get(&format) {
                    return Err(Error::InvalidRequest(format!(
                        "format already has a default provider: {format}: {existing_alias}, {}",
                        entry.alias
                    )));
                }
                formats.insert(format, entry.alias.clone());
            }
            for format in entry.provider.provider_formats() {
                if entry.provider.id() == "google" && format == ProviderFormat::ChatCompletions {
                    continue;
                }
                // Select vendor decision APIs by catalog or explicit defaults.
                // Leave inferred defaults to the native format providers.
                if entry.provider.id() == "nace"
                    || (format.is_decision()
                        && matches!(
                            entry.provider.id(),
                            "azure_foundry"
                                | "baseten"
                                | "boundless"
                                | "digitalocean"
                                | "heygen"
                                | "liquid"
                                | "modaic"
                                | "parallel"
                                | "perplexity"
                                | "scaledown"
                                | "subquadratic"
                        ))
                {
                    continue;
                }
                #[cfg(feature = "tracing")]
                tracing::debug!(
                    "adding backup format: {format} -> {alias}",
                    alias = entry.alias
                );
                backup_formats
                    .entry(format)
                    .or_insert_with(|| entry.alias.clone());
            }
        }
        // Do a second pass to find any formats with no default provider, and
        // add a default provider chosen at random.
        for (format, alias) in backup_formats {
            formats.entry(format).or_insert(alias);
        }

        Ok(Router {
            catalog,
            resolver,
            providers,
            formats,
            auth_configs,
            retry_policy: self.retry_policy,
            remote_media_additional_ca_bundle: self.remote_media_additional_ca_bundle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ModelCatalog, ModelFlavor, ModelSpec};
    use crate::error::Error;
    use crate::streaming::{RawResponseStream, StreamChunk};
    use async_trait::async_trait;
    use futures::{StreamExt, stream};
    use reqwest::header::HeaderMap;
    use std::sync::Mutex;

    struct FakeProvider {
        name: &'static str,
        formats: Vec<ProviderFormat>,
    }

    #[async_trait]
    impl Provider for FakeProvider {
        fn id(&self) -> &'static str {
            self.name
        }

        fn provider_formats(&self) -> Vec<ProviderFormat> {
            self.formats.clone()
        }

        async fn complete(
            &self,
            _payload: Bytes,
            _auth: &AuthConfig,
            _spec: &ModelSpec,
            _format: ProviderFormat,
            _client_headers: &ClientHeaders,
        ) -> Result<Bytes> {
            Ok(Bytes::from("{}"))
        }

        async fn complete_stream(
            &self,
            _payload: Bytes,
            _auth: &AuthConfig,
            _spec: &ModelSpec,
            _format: ProviderFormat,
            _client_headers: &ClientHeaders,
        ) -> Result<RawResponseStream> {
            unimplemented!()
        }

        async fn health_check(&self, _auth: &AuthConfig) -> Result<()> {
            Ok(())
        }

        fn build_headers(&self, client_headers: &ClientHeaders) -> HeaderMap {
            client_headers.to_json_headers()
        }
    }

    struct StaticProvider {
        response: Bytes,
        stream_chunks: Vec<Bytes>,
    }

    #[async_trait]
    impl Provider for StaticProvider {
        fn id(&self) -> &'static str {
            "static"
        }

        fn provider_formats(&self) -> Vec<ProviderFormat> {
            vec![ProviderFormat::ChatCompletions]
        }

        async fn complete(
            &self,
            _payload: Bytes,
            _auth: &AuthConfig,
            _spec: &ModelSpec,
            _format: ProviderFormat,
            _client_headers: &ClientHeaders,
        ) -> Result<Bytes> {
            Ok(self.response.clone())
        }

        async fn complete_stream(
            &self,
            _payload: Bytes,
            _auth: &AuthConfig,
            _spec: &ModelSpec,
            _format: ProviderFormat,
            _client_headers: &ClientHeaders,
        ) -> Result<RawResponseStream> {
            Ok(Box::pin(stream::iter(
                self.stream_chunks
                    .clone()
                    .into_iter()
                    .map(|chunk| Ok(StreamChunk::data(chunk))),
            )))
        }

        async fn health_check(&self, _auth: &AuthConfig) -> Result<()> {
            Ok(())
        }
    }

    struct FakeOpenAICompatibleProvider {
        alias: &'static str,
    }

    #[async_trait]
    impl Provider for FakeOpenAICompatibleProvider {
        fn id(&self) -> &'static str {
            "openai"
        }

        fn matches_provider_alias(&self, alias: &str) -> bool {
            self.alias == alias
        }

        fn provider_formats(&self) -> Vec<ProviderFormat> {
            vec![ProviderFormat::ChatCompletions]
        }

        async fn complete(
            &self,
            _payload: Bytes,
            _auth: &AuthConfig,
            _spec: &ModelSpec,
            _format: ProviderFormat,
            _client_headers: &ClientHeaders,
        ) -> Result<Bytes> {
            Ok(Bytes::from("{}"))
        }

        async fn complete_stream(
            &self,
            _payload: Bytes,
            _auth: &AuthConfig,
            _spec: &ModelSpec,
            _format: ProviderFormat,
            _client_headers: &ClientHeaders,
        ) -> Result<RawResponseStream> {
            unimplemented!()
        }

        async fn health_check(&self, _auth: &AuthConfig) -> Result<()> {
            Ok(())
        }
    }

    fn google_spec(model: &str) -> ModelSpec {
        ModelSpec {
            model: model.to_string(),
            format: ProviderFormat::Google,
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

    fn openai_spec(model: &str, flavor: ModelFlavor) -> ModelSpec {
        ModelSpec {
            model: model.to_string(),
            format: ProviderFormat::ChatCompletions,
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
            supports_streaming: true,
            extra: Default::default(),
            available_providers: Default::default(),
            retired: None,
            providers: None,
        }
    }

    fn openai_spec_with_available_providers(model: &str, flavor: ModelFlavor) -> ModelSpec {
        let mut spec = openai_spec(model, flavor);
        spec.available_providers = vec!["openai".into(), "azure".into(), "cerebras".into()];
        spec
    }

    fn router_with_static_provider(provider: StaticProvider) -> Router {
        let model = "gpt-5-mini";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                provider,
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds")
    }

    fn chat_request_body() -> Bytes {
        Bytes::from_static(
            br#"{"model":"gpt-5-mini","messages":[{"role":"user","content":"hello"}]}"#,
        )
    }

    fn chat_response_body() -> Bytes {
        Bytes::from_static(
            br#"{"id":"chatcmpl-test","object":"chat.completion","created":0,"model":"gpt-5-mini","choices":[{"index":0,"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}]}"#,
        )
    }

    fn chat_stream_chunk_body() -> Bytes {
        Bytes::from_static(
            br#"{"id":"chatcmpl-test","object":"chat.completion.chunk","created":0,"model":"gpt-5-mini","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":null}]}"#,
        )
    }

    #[test]
    fn replace_transformed_response_model_replaces_exact_placeholder() {
        let response = Bytes::from_static(
            br#"{"id":"msg_transformed","type":"message","model":"transformed","content":[]}"#,
        );

        let patched =
            replace_transformed_response_model(response, "global.anthropic.claude-opus-4-8")
                .expect("response model patches");
        let parsed: Value = serde_json::from_slice(&patched).expect("valid response json");

        assert_eq!(
            parsed.get("model").and_then(Value::as_str),
            Some("global.anthropic.claude-opus-4-8")
        );
    }

    #[test]
    fn replace_transformed_response_model_preserves_real_model() {
        let response = Bytes::from_static(
            br#"{"id":"msg_123","type":"message","model":"claude-sonnet-4-5","content":[]}"#,
        );

        let patched = replace_transformed_response_model(
            response.clone(),
            "global.anthropic.claude-opus-4-8",
        )
        .expect("response model patches");

        assert_eq!(patched, response);
    }

    #[test]
    fn replace_transformed_response_model_preserves_missing_model() {
        let response = Bytes::from_static(br#"{"id":"msg_123","type":"message","content":[]}"#);

        let patched = replace_transformed_response_model(
            response.clone(),
            "global.anthropic.claude-opus-4-8",
        )
        .expect("response model patches");

        assert_eq!(patched, response);
    }

    fn resolved_aliases(
        router: &Router,
        model: &str,
        output_format: ProviderFormat,
    ) -> Result<Vec<String>> {
        router
            .resolve_provider_routes(model, output_format, &[])
            .map(|routes| {
                routes
                    .into_iter()
                    .map(|route| route.provider_alias)
                    .collect()
            })
    }

    fn explicit_route_aliases(
        router: &Router,
        model: &str,
        output_format: ProviderFormat,
        aliases: &[&str],
    ) -> Result<Vec<String>> {
        let aliases = aliases
            .iter()
            .map(|alias| alias.to_string())
            .collect::<Vec<_>>();
        router
            .resolve_provider_routes(model, output_format, &aliases)
            .map(|routes| {
                routes
                    .into_iter()
                    .map(|route| route.provider_alias)
                    .collect()
            })
    }

    async fn create_test_request(
        router: &Router,
        body: Bytes,
        model: &str,
        output_format: ProviderFormat,
    ) -> Result<(PreparedRequest, RouterMetadata)> {
        let routes = router.resolve_provider_routes(model, output_format, &[])?;
        let route = routes
            .first()
            .ok_or_else(|| Error::NoProvider(output_format))?;
        router
            .create_request(body, output_format, route, false)
            .await
    }

    async fn create_test_stream_request(
        router: &Router,
        body: Bytes,
        model: &str,
        output_format: ProviderFormat,
    ) -> Result<(PreparedStreamRequest, RouterMetadata)> {
        let routes = router.resolve_provider_routes(model, output_format, &[])?;
        let route = routes
            .first()
            .ok_or_else(|| Error::NoProvider(output_format))?;
        router
            .create_stream_request(body, output_format, route, false)
            .await
    }

    fn native_responses_test_route() -> (Router, ProviderRoute) {
        let router = Router::builder()
            .with_catalog(Arc::new(ModelCatalog::empty()))
            .build()
            .expect("router builds");
        let route = ProviderRoute {
            provider_alias: "OPENAI_API_KEY".to_string(),
            provider: Arc::new(FakeProvider {
                name: "openai",
                formats: vec![ProviderFormat::Responses],
            }),
            auth: dummy_auth(),
            spec: Arc::new(openai_spec("gpt-5.6-sol", ModelFlavor::Chat)),
            format: ProviderFormat::Responses,
            passthrough: false,
        };
        (router, route)
    }

    fn native_anthropic_test_route() -> (Router, ProviderRoute) {
        let (router, route) = native_responses_test_route();
        let route = ProviderRoute {
            provider: Arc::new(FakeProvider {
                name: "anthropic",
                formats: vec![ProviderFormat::Anthropic],
            }),
            format: ProviderFormat::Anthropic,
            spec: Arc::new(ModelSpec {
                model: "claude-opus-5-5".to_string(),
                format: ProviderFormat::Anthropic,
                ..route.spec.as_ref().clone()
            }),
            ..route
        };
        (router, route)
    }

    #[tokio::test]
    async fn native_anthropic_preserves_body_without_schema_detection() {
        let (router, route) = native_anthropic_test_route();
        let body = Bytes::from_static(br#"{ "model": "claude-opus-5-5", "max_tokens": 1024, "messages": [{"role":"user","content":"Say OK."},{"role":"system","content":"Keep answers brief."},{"role":"system","content":[],"output_config":{"effort":"high"}}], "tools": [{"name":"echo","input_schema":{"type":"object"}}], "future_parameter": {"opaque":9007199254740993}, "stream": true }"#);
        for stream in [false, true] {
            let (prepared, metadata) = router
                .create_prepared_request_internal(
                    body.clone(),
                    ProviderFormat::Anthropic,
                    &route,
                    stream,
                    RequestPreparationOptions::default(),
                )
                .await
                .expect("native Messages request prepares");
            assert_eq!(prepared.payload, body);
            assert_eq!(prepared.payload.as_ptr(), body.as_ptr());
            assert_eq!(metadata.detected_input_format, ProviderFormat::Anthropic);
            assert!(metadata.lingua_passthrough);
            assert!(!prepared.requires_json_response);
        }
        let body = Bytes::from_static(br#"{"model":"claude-opus-5-5","messages":[{"role":"user","content":[{"type":"future_content_block","opaque":9007199254740993}]}],"output_config":{"effort":"future_effort"},"stream":true}"#);
        let (prepared, metadata) = router
            .create_prepared_request_internal(
                body.clone(),
                ProviderFormat::Anthropic,
                &route,
                true,
                RequestPreparationOptions::default(),
            )
            .await
            .expect("native Messages schema is owned by the provider");
        assert_eq!(prepared.payload, body);
        assert!(metadata.lingua_passthrough);
        assert!(!prepared.requires_json_response);
    }

    #[tokio::test]
    async fn native_anthropic_forwards_pi_request_and_upstream_validation_error() {
        use crate::providers::AnthropicConfig;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_bytes, method, path},
        };

        let server = MockServer::start().await;
        let body = Bytes::from_static(include_bytes!("../tests/fixtures/pi-seeded-anthropic.json"));
        let error_body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"provider validates native fields"}}"#;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(body_bytes(body.to_vec()))
            .respond_with(ResponseTemplate::new(400).set_body_raw(error_body, "application/json"))
            .expect(1)
            .mount(&server)
            .await;
        let (router, route) = native_anthropic_test_route();
        let route = ProviderRoute {
            provider: Arc::new(
                AnthropicProvider::new(AnthropicConfig {
                    endpoint: Url::parse(&format!("{}/v1/", server.uri())).unwrap(),
                    ..AnthropicConfig::default()
                })
                .unwrap(),
            ),
            ..route
        };
        let (request, metadata) = router
            .create_stream_request(body, ProviderFormat::Anthropic, &route, false)
            .await
            .expect("Pi request reaches the provider without translation");
        assert!(metadata.lingua_passthrough);
        let error = router
            .complete_stream(request, &ClientHeaders::default(), None)
            .await
            .err()
            .expect("upstream returns a validation error");
        match error {
            Error::Provider {
                http: Some(http), ..
            } => {
                assert_eq!(http.status, 400);
                assert_eq!(http.body, error_body);
            }
            error => panic!("expected the provider's error, got {error}"),
        }
    }

    #[tokio::test]
    async fn native_anthropic_preserves_fields_when_rewriting_model_and_stream() {
        let (router, route) = native_anthropic_test_route();
        let payload = lingua::serde_json::json!({
            "model": "braintrust/claude-opus-5-5",
            "messages": [{"role":"user","content":[{"type":"future_content_block","opaque":9007199254740993_u64}]}],
            "stream": false,
        });
        for preserve_body_model in [false, true] {
            let (request, metadata) = router
                .create_stream_request(
                    Bytes::from(lingua::serde_json::to_vec(&payload).unwrap()),
                    ProviderFormat::Anthropic,
                    &route,
                    preserve_body_model,
                )
                .await
                .expect("native stream prepares");
            let mut expected = payload.clone();
            expected["stream"] = lingua::serde_json::json!(true);
            if !preserve_body_model {
                expected["model"] = lingua::serde_json::json!(route.model());
            }
            let actual: Value = lingua::serde_json::from_slice(&request.inner.payload).unwrap();
            assert_eq!(actual, expected);
            assert!(metadata.lingua_passthrough);
        }
    }

    #[tokio::test]
    async fn native_anthropic_tracks_structured_output_without_translating() {
        let (router, route) = native_anthropic_test_route();
        for format in [
            lingua::serde_json::json!({"output_config":{"format":{"type":"json_schema","schema":{"type":"object"}}}}),
            lingua::serde_json::json!({"output_format":{"type":"json_schema","schema":{"type":"object"}}}),
        ] {
            let mut body = lingua::serde_json::json!({
                "model": "claude-opus-5-5",
                "messages": [{"role": "user", "content": "Say OK."}],
            });
            body.as_object_mut()
                .unwrap()
                .extend(format.as_object().unwrap().clone());
            let body = Bytes::from(lingua::serde_json::to_vec(&body).unwrap());
            let (request, metadata) = router
                .create_request(body.clone(), ProviderFormat::Anthropic, &route, false)
                .await
                .expect("structured native request prepares");
            assert_eq!(request.inner.payload, body);
            assert!(request.inner.requires_json_response);
            assert!(metadata.lingua_passthrough);
        }
    }

    #[tokio::test]
    async fn anthropic_route_still_translates_foreign_endpoints() {
        let (router, route) = native_anthropic_test_route();
        for (body, endpoint_format) in [
            (
                r#"{"model":"gpt-5-mini","messages":[{"role":"system","content":"Be helpful."},{"role":"user","content":"Hello"}]}"#,
                ProviderFormat::ChatCompletions,
            ),
            (
                r#"{"model":"gpt-5-mini","input":[{"role":"user","content":"Hello"}]}"#,
                ProviderFormat::Responses,
            ),
            (
                r#"{"contents":[{"role":"user","parts":[{"text":"Hello"}]}]}"#,
                ProviderFormat::Google,
            ),
        ] {
            let (request, metadata) = router
                .create_request(Bytes::from(body), endpoint_format, &route, false)
                .await
                .expect("foreign request converts to Messages");
            assert!(!metadata.lingua_passthrough);
            let actual: Value = lingua::serde_json::from_slice(&request.inner.payload).unwrap();
            assert!(lingua::providers::anthropic::try_parse_anthropic(&actual).is_ok());
        }
    }

    #[tokio::test]
    async fn native_responses_rejects_remote_audio_but_preserves_base64() {
        let (router, route) = native_responses_test_route();
        for stream in [false, true] {
            for data in ["https://example.com/signed.wav?token=secret", "cmlm"] {
                let body = Bytes::from(
                    serde_json::to_vec(&serde_json::json!({
                        "model": "gpt-5.6-sol", "input": [{"role": "user", "content": [{
                            "type": "input_audio", "input_audio": {"data": data, "format": "wav"}
                        }]}]
                    }))
                    .unwrap(),
                );
                let fast = router
                    .create_prepared_request_internal(
                        body.clone(),
                        ProviderFormat::Responses,
                        &route,
                        stream,
                        RequestPreparationOptions::default(),
                    )
                    .await;
                let normal = prepare_provider_request(
                    body,
                    route.spec.as_ref(),
                    ProviderFormat::Responses,
                    stream,
                    RequestPreparationOptions::default(),
                )
                .await;
                if data == "cmlm" {
                    assert!(fast.is_ok());
                    assert!(normal.is_ok());
                } else {
                    for error in [
                        fast.err().expect("fast path rejects URL"),
                        normal.expect_err("normal path rejects URL"),
                    ] {
                        assert!(matches!(error, Error::InvalidRequest(_)));
                        assert!(error.to_string().contains("requires base64 audio"));
                        assert!(!error.to_string().contains("token=secret"));
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn native_responses_preserves_body_without_schema_detection() {
        let (router, route) = native_responses_test_route();
        let body = Bytes::from_static(
            br#"{ "model": "gpt-5.6-sol", "input": [{"type":"future_input_item","opaque":9007199254740993}], "stream": true }"#,
        );

        for provider in ["openai", "azure", "bedrock", "azure_ai_gateway"] {
            let route = ProviderRoute {
                provider: Arc::new(FakeProvider {
                    name: provider,
                    formats: vec![ProviderFormat::Responses],
                }),
                ..route.clone()
            };
            for stream in [false, true] {
                let (prepared, metadata) = router
                    .create_prepared_request_internal(
                        body.clone(),
                        ProviderFormat::Responses,
                        &route,
                        stream,
                        RequestPreparationOptions::default(),
                    )
                    .await
                    .expect("native request prepares without detecting its schema");
                assert_eq!(prepared.payload, body);
                assert_eq!(prepared.payload.as_ptr(), body.as_ptr());
                assert_eq!(metadata.detected_input_format, ProviderFormat::Responses);
                assert_eq!(metadata.provider_format, ProviderFormat::Responses);
                assert!(metadata.lingua_passthrough);
                assert!(!prepared.requires_json_response);
            }
        }

        assert!(
            router
                .create_prepared_request_internal(
                    body,
                    ProviderFormat::ChatCompletions,
                    &route,
                    false,
                    RequestPreparationOptions::default(),
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn native_responses_route_converts_foreign_inputs() {
        let (router, route) = native_responses_test_route();
        for (body, source_format) in [
            (
                r#"{"model":"gpt-5-mini","messages":[{"role":"user","content":"Hello"}]}"#,
                ProviderFormat::ChatCompletions,
            ),
            (
                r#"{"model":"claude-sonnet-4-5","max_tokens":128,"messages":[{"role":"user","content":[{"type":"text","text":"Hello"}]}]}"#,
                ProviderFormat::Anthropic,
            ),
            (
                r#"{"contents":[{"role":"user","parts":[{"text":"Hello"}]}]}"#,
                ProviderFormat::Google,
            ),
        ] {
            let (prepared, metadata) = router
                .create_request(Bytes::from(body), ProviderFormat::Responses, &route, false)
                .await
                .expect("foreign input converts to Responses");
            assert_eq!(metadata.detected_input_format, source_format);
            assert!(!metadata.lingua_passthrough);
            let value = lingua::serde_json::from_slice(&prepared.inner.payload).unwrap();
            let parsed = lingua::providers::openai::try_parse_responses(&value)
                .expect("prepared payload is a native Responses request");
            assert_eq!(parsed.model.as_deref(), Some(route.model()));
        }
    }

    #[tokio::test]
    async fn native_responses_route_honors_model_override() {
        let (router, route) = native_responses_test_route();
        let body = Bytes::from_static(
            br#"{ "model": "gpt-5.6-luna", "input": [{"type":"future_input_item","opaque":9007199254740993}], "stream": false }"#,
        );
        for preserve_body_model in [false, true] {
            let model = if preserve_body_model {
                "gpt-5.6-luna"
            } else {
                route.model()
            };
            let (prepared, _) = router
                .create_request(
                    body.clone(),
                    ProviderFormat::Responses,
                    &route,
                    preserve_body_model,
                )
                .await
                .expect("native request prepares");
            assert_eq!(
                lingua::serde_json::from_slice::<Value>(&prepared.inner.payload).unwrap(),
                lingua::serde_json::json!({
                    "model": model,
                    "input": [{"type": "future_input_item", "opaque": 9007199254740993_u64}],
                    "stream": false,
                }),
            );
            if preserve_body_model {
                assert_eq!(prepared.inner.payload, body);
                assert_eq!(prepared.inner.payload.as_ptr(), body.as_ptr());
            }
        }
    }

    #[tokio::test]
    async fn native_responses_route_enables_streaming() {
        let (router, route) = native_responses_test_route();
        for stream_field in ["", r#", "stream": false"#, r#", "stream": true"#] {
            let body = Bytes::from(format!(
                r#"{{ "model": "gpt-5.6-luna", "input": [{{"type":"future_input_item","opaque":9007199254740993}}]{stream_field} }}"#,
            ));
            for preserve_body_model in [false, true] {
                let model = if preserve_body_model {
                    "gpt-5.6-luna"
                } else {
                    route.model()
                };
                let (prepared, _) = router
                    .create_stream_request(
                        body.clone(),
                        ProviderFormat::Responses,
                        &route,
                        preserve_body_model,
                    )
                    .await
                    .expect("native streaming request prepares");
                assert_eq!(
                    lingua::serde_json::from_slice::<Value>(&prepared.inner.payload).unwrap(),
                    lingua::serde_json::json!({
                        "model": model,
                        "input": [{"type": "future_input_item", "opaque": 9007199254740993_u64}],
                        "stream": true,
                    }),
                );
            }
        }
    }

    #[test]
    fn native_responses_retains_json_response_requirements() {
        for (body, expected) in [
            (r#"{"input":[{"type":"agent_message"}]}"#, false),
            (r#"{"text":{"format":{"type":"text"}}}"#, false),
            (r#"{"text":{"format":{"type":"json_object"}}}"#, true),
            (
                r#"{"text":{"format":{"type":"json_schema","name":"result","schema":{"type":"object"}}}}"#,
                true,
            ),
            (r#"{"text":{"format":{"type":"future_format"}}}"#, true),
        ] {
            assert_eq!(
                native_responses_requires_json_response(body.as_bytes()),
                expected
            );
        }
    }

    #[tokio::test]
    async fn prepare_provider_request_preserves_json_requirement_for_converse() {
        for stream in [false, true] {
            for (response_type, expected) in [("json_object", true), ("text", false)] {
                let body = Bytes::from(
                    serde_json::to_vec(&serde_json::json!({
                        "model": "gpt-4o",
                        "messages": [{"role": "user", "content": "hello"}],
                        "response_format": {"type": response_type}
                    }))
                    .unwrap(),
                );
                let spec = openai_spec("test-model", ModelFlavor::Chat);
                let (_, detected, actual, requires_json, passthrough) = prepare_provider_request(
                    body,
                    &spec,
                    ProviderFormat::Converse,
                    stream,
                    RequestPreparationOptions::default(),
                )
                .await
                .expect("Converse request prepares");
                assert_eq!(detected, Some(ProviderFormat::ChatCompletions));
                assert_eq!(actual, ProviderFormat::Converse);
                assert_eq!(
                    requires_json, expected,
                    "response_format={response_type}, stream={stream}"
                );
                assert!(!passthrough);
            }
        }
    }

    #[tokio::test]
    async fn prepare_provider_request_enables_stream_for_google_to_chat_completions() {
        let body = Bytes::from_static(
            br#"{"model":"gpt-5-mini","contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
        );
        let spec = openai_spec("gpt-5-mini", ModelFlavor::Chat);

        let (payload, _, _, _, _) = prepare_provider_request(
            body,
            &spec,
            ProviderFormat::ChatCompletions,
            true,
            RequestPreparationOptions::default(),
        )
        .await
        .expect("request prepares");

        let parsed: Value = serde_json::from_slice(&payload).expect("valid request json");
        assert_eq!(parsed.get("stream"), Some(&Value::Bool(true)));
        assert_eq!(parsed.get("stream_options"), None);
    }

    #[tokio::test]
    async fn prepare_provider_request_leaves_non_streaming_google_to_chat_completions_without_stream_flag()
     {
        let body = Bytes::from_static(
            br#"{"model":"gpt-5-mini","contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
        );
        let spec = openai_spec("gpt-5-mini", ModelFlavor::Chat);

        let (payload, _, _, _, _) = prepare_provider_request(
            body,
            &spec,
            ProviderFormat::ChatCompletions,
            false,
            RequestPreparationOptions::default(),
        )
        .await
        .expect("request prepares");

        let parsed: Value = serde_json::from_slice(&payload).expect("valid request json");
        assert_eq!(parsed.get("stream"), None);
        assert_eq!(parsed.get("stream_options"), None);
    }

    #[tokio::test]
    async fn prepare_provider_request_does_not_read_model_for_vertex_anthropic() {
        let body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"Ping"}]}"#,
        );
        let spec = ModelSpec {
            model: "publishers/anthropic/models/claude-sonnet-4-6".to_string(),
            format: ProviderFormat::Anthropic,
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
            available_providers: vec!["vertex".to_string()],
            retired: None,
            providers: None,
        };

        let (payload, _, actual_format, _, _) = prepare_provider_request(
            body,
            &spec,
            ProviderFormat::VertexAnthropic,
            false,
            RequestPreparationOptions::default(),
        )
        .await
        .expect("request prepares");
        let parsed: Value = serde_json::from_slice(&payload).expect("valid request json");

        assert_eq!(actual_format, ProviderFormat::VertexAnthropic);
        assert_eq!(parsed.get("model"), None);
        assert!(parsed.get("anthropic_version").is_some());
        assert!(parsed.get("messages").is_some());
    }

    #[tokio::test]
    async fn prepare_provider_request_does_not_rewrite_model_for_google_pass_through() {
        let body = Bytes::from_static(
            br#"{"model":"models/gemini-2.5-flash","contents":[{"role":"user","parts":[{"text":"Ping"}]}]}"#,
        );
        let spec = ModelSpec {
            model: "models/gemini-2.5-pro".to_string(),
            format: ProviderFormat::Google,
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
            available_providers: vec!["google".to_string()],
            retired: None,
            providers: None,
        };

        let (payload, detected_format, actual_format, _, lingua_passthrough) =
            prepare_provider_request(
                body,
                &spec,
                ProviderFormat::Google,
                false,
                RequestPreparationOptions::default(),
            )
            .await
            .expect("request prepares");
        let parsed: Value = serde_json::from_slice(&payload).expect("valid request json");

        assert_eq!(actual_format, ProviderFormat::Google);
        assert_eq!(detected_format, None);
        assert!(lingua_passthrough);
        assert_eq!(
            parsed.get("model").and_then(Value::as_str),
            Some("models/gemini-2.5-flash")
        );
        assert!(parsed.get("contents").is_some());
    }

    #[tokio::test]
    async fn prepare_provider_request_rewrites_same_format_chat_model_without_losing_native_fields()
    {
        let body = Bytes::from_static(
            br#"{"model":"gpt-4","messages":[{"role":"user","name":"example_user","content":"Ping"}]}"#,
        );
        let spec = openai_spec("gpt-4o", ModelFlavor::Chat);

        let (payload, _, actual_format, _, _) = prepare_provider_request(
            body,
            &spec,
            ProviderFormat::ChatCompletions,
            false,
            RequestPreparationOptions::default(),
        )
        .await
        .expect("request prepares");
        let parsed: Value = serde_json::from_slice(&payload).expect("valid request json");

        assert_eq!(actual_format, ProviderFormat::ChatCompletions);
        assert_eq!(parsed.get("model").and_then(Value::as_str), Some("gpt-4o"));
        assert_eq!(
            parsed.pointer("/messages/0/name").and_then(Value::as_str),
            Some("example_user")
        );
    }

    #[tokio::test]
    async fn prepare_provider_request_normalizes_playground_pdf_attachments() {
        for (model, format, pointer, expected) in [
            (
                "gpt-5-mini",
                ProviderFormat::ChatCompletions,
                "/messages/0/content/0/type",
                "file",
            ),
            (
                "gpt-5-mini",
                ProviderFormat::Responses,
                "/input/0/content/0/type",
                "input_file",
            ),
            (
                "claude-sonnet-4-6",
                ProviderFormat::Anthropic,
                "/messages/0/content/0/type",
                "document",
            ),
        ] {
            let body = Bytes::from_static(br#"{"model":"playground-model","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:application/pdf;base64,JVBERi0xLjQ="}}]}]}"#);
            let mut spec = openai_spec(model, ModelFlavor::Chat);
            spec.format = format;
            let (payload, _, actual_format, _, passthrough) = prepare_provider_request(
                body,
                &spec,
                format,
                false,
                RequestPreparationOptions::default(),
            )
            .await
            .expect("PDF request prepares");
            let parsed: Value = serde_json::from_slice(&payload).unwrap();
            assert_eq!(actual_format, format);
            assert_eq!(
                parsed.pointer(pointer).and_then(Value::as_str),
                Some(expected)
            );
            assert!(!passthrough);
        }
    }

    #[tokio::test]
    async fn prepare_provider_request_can_preserve_same_format_body_model() {
        let body = Bytes::from_static(
            br#"{"model":"gpt-4","messages":[{"role":"user","name":"example_user","content":"Ping"}]}"#,
        );
        let spec = openai_spec("gpt-4o", ModelFlavor::Chat);

        let (payload, _, actual_format, _, _) = prepare_provider_request(
            body,
            &spec,
            ProviderFormat::ChatCompletions,
            false,
            RequestPreparationOptions {
                rewrite_body_model: false,
                ..RequestPreparationOptions::default()
            },
        )
        .await
        .expect("request prepares");
        let parsed: Value = serde_json::from_slice(&payload).expect("valid request json");

        assert_eq!(actual_format, ProviderFormat::ChatCompletions);
        assert_eq!(parsed.get("model").and_then(Value::as_str), Some("gpt-4"));
        assert_eq!(
            parsed.pointer("/messages/0/name").and_then(Value::as_str),
            Some("example_user")
        );
    }

    #[tokio::test]
    async fn prepare_provider_request_can_preserve_body_model_across_format_transform() {
        let body = Bytes::from_static(
            br#"{"model":"claude-3-5-haiku-20241022","max_tokens":128,"messages":[{"role":"user","content":"Ping"}]}"#,
        );
        let spec = openai_spec("gpt-4o", ModelFlavor::Chat);

        let (payload, detected_format, actual_format, _, _) = prepare_provider_request(
            body,
            &spec,
            ProviderFormat::ChatCompletions,
            false,
            RequestPreparationOptions {
                rewrite_body_model: false,
                ..RequestPreparationOptions::default()
            },
        )
        .await
        .expect("request prepares");
        let parsed: Value = serde_json::from_slice(&payload).expect("valid request json");

        assert_eq!(detected_format, Some(ProviderFormat::Anthropic));
        assert_eq!(actual_format, ProviderFormat::ChatCompletions);
        assert_eq!(
            parsed.get("model").and_then(Value::as_str),
            Some("claude-3-5-haiku-20241022")
        );
    }

    #[tokio::test]
    async fn prepare_provider_request_upgrades_actual_format_to_responses_for_reasoning_plus_tools()
    {
        // A chat-completions request with reasoning_effort + tools should have its actual_format
        // upgraded to Responses so the router sends it to the correct endpoint.
        let body = Bytes::from(
            serde_json::json!({
                "model": "gpt-5.4-mini",
                "messages": [{"role": "user", "content": "Tokyo weather?"}],
                "reasoning_effort": "medium",
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "description": "Get weather",
                        "parameters": {
                            "type": "object",
                            "properties": {"location": {"type": "string"}},
                            "required": ["location"]
                        }
                    }
                }]
            })
            .to_string(),
        );
        let spec = openai_spec("gpt-5.4-mini", ModelFlavor::Chat);

        let (_, _, actual_format, _, _) = prepare_provider_request(
            body,
            &spec,
            ProviderFormat::ChatCompletions,
            false,
            RequestPreparationOptions::default(),
        )
        .await
        .expect("request prepares");

        assert_eq!(
            actual_format,
            ProviderFormat::Responses,
            "actual_format must be Responses so the router uses the /v1/responses endpoint"
        );
    }

    fn dummy_auth() -> AuthConfig {
        AuthConfig::ApiKey {
            key: "test".into(),
            header: Some("authorization".into()),
            prefix: Some("Bearer".into()),
        }
    }

    #[tokio::test]
    async fn complete_with_raw_response_returns_response_and_raw_response() {
        let raw_response = chat_response_body();
        let router = router_with_static_provider(StaticProvider {
            response: raw_response.clone(),
            stream_chunks: Vec::new(),
        });
        let (prepared, _) = create_test_request(
            &router,
            chat_request_body(),
            "gpt-5-mini",
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("request prepares");

        let result = router
            .complete_with_raw_response(prepared, &ClientHeaders::default())
            .await
            .expect("complete succeeds");

        assert_eq!(result.response, raw_response);
        assert_eq!(result.raw_response, raw_response);
    }

    #[tokio::test]
    async fn complete_with_raw_response_preserves_raw_response_on_transform_error() {
        let raw_response = Bytes::from_static(b"not-json");
        let router = router_with_static_provider(StaticProvider {
            response: raw_response.clone(),
            stream_chunks: Vec::new(),
        });
        let (prepared, _) = create_test_request(
            &router,
            chat_request_body(),
            "gpt-5-mini",
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("request prepares");

        let err = router
            .complete_with_raw_response(prepared, &ClientHeaders::default())
            .await
            .expect_err("transform fails");

        assert!(matches!(err, Error::ResponseTransform { .. }));
        assert_eq!(err.raw_response(), Some(&raw_response));
    }

    #[tokio::test]
    async fn complete_stream_raw_chunk_capture_runs_before_transform_error() {
        let raw_chunk = Bytes::from_static(b"not-json");
        let router = router_with_static_provider(StaticProvider {
            response: Bytes::new(),
            stream_chunks: vec![raw_chunk.clone()],
        });
        let (prepared, _) = create_test_stream_request(
            &router,
            chat_request_body(),
            "gpt-5-mini",
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("stream request prepares");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let capture: RawStreamChunkCapture = Arc::new({
            let captured = Arc::clone(&captured);
            move |chunk: &StreamChunk| {
                captured
                    .lock()
                    .expect("capture lock poisoned")
                    .push(chunk.data.clone());
            }
        });

        let mut stream = router
            .complete_stream_with_raw_response_capture(
                prepared,
                &ClientHeaders::default(),
                Some("request-id".to_string()),
                capture,
            )
            .await
            .expect("stream starts");
        let first = stream.next().await.expect("stream item");

        assert!(first.is_err());
        assert_eq!(
            captured.lock().expect("capture lock poisoned").as_slice(),
            &[raw_chunk]
        );
    }

    #[tokio::test]
    async fn complete_methods_work_without_raw_response_capture() {
        let raw_response = chat_response_body();
        let router = router_with_static_provider(StaticProvider {
            response: raw_response.clone(),
            stream_chunks: vec![chat_stream_chunk_body()],
        });
        let (prepared, _) = create_test_request(
            &router,
            chat_request_body(),
            "gpt-5-mini",
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("request prepares");
        let response = router
            .complete(prepared, &ClientHeaders::default())
            .await
            .expect("complete succeeds");
        assert_eq!(response, raw_response);

        let (prepared_stream, _) = create_test_stream_request(
            &router,
            chat_request_body(),
            "gpt-5-mini",
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("stream request prepares");
        let mut response_stream = router
            .complete_stream(
                prepared_stream,
                &ClientHeaders::default(),
                Some("request-id".to_string()),
            )
            .await
            .expect("stream starts");
        let first = response_stream
            .next()
            .await
            .expect("stream item")
            .expect("stream item succeeds");
        assert!(!first.data.is_empty());
    }

    #[tokio::test]
    async fn router_passes_additional_ca_bundle_to_remote_media_fetches() {
        let model = "gemini-3.1-pro-preview";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), google_spec(model));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .with_remote_media_additional_ca_bundle(Some("not a certificate".to_string()))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");
        let body = Bytes::from_static(
            br#"{"model":"gemini-3.1-pro-preview","input":[{"role":"user","content":[{"type":"input_file","filename":"sample.pdf","file_url":"https://93.184.216.34/sample.pdf"}]}]}"#,
        );

        let error = match create_test_request(&router, body, model, ProviderFormat::Google).await {
            Ok(_) => panic!("certificate-free bundle should fail before sending the request"),
            Err(error) => error,
        };

        assert!(
            error
                .to_string()
                .contains("additional CA bundle contains no certificates")
        );
    }

    fn google_chat_router(model: &str) -> Router {
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), google_spec(model));
        Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds")
    }

    #[tokio::test]
    async fn gemini_native_catalog_transforms_chat_completions_request_to_google() {
        let model = "gemini-2.5-flash";
        let router = google_chat_router(model);
        let body = Bytes::from_static(
            br#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(
            metadata.detected_input_format,
            ProviderFormat::ChatCompletions
        );
        assert!(!metadata.lingua_passthrough);
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(request.inner.format, ProviderFormat::Google);
        assert_ne!(request.inner.payload, body);

        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");
        assert!(payload.get("contents").is_some());
        assert!(payload.get("messages").is_none());
    }

    #[tokio::test]
    async fn bare_gemini_native_catalog_transforms_prefixed_chat_completions_payload() {
        let model = "gemini-2.5-flash";
        let router = google_chat_router(model);
        let body = Bytes::from_static(
            br#"{"model":"models/gemini-2.5-flash","messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(
            metadata.detected_input_format,
            ProviderFormat::ChatCompletions
        );
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(request.inner.format, ProviderFormat::Google);
        assert_ne!(request.inner.payload, body);
        assert!(payload.get("contents").is_some());
        assert!(payload.get("messages").is_none());
    }

    #[tokio::test]
    async fn prefixed_gemini_native_catalog_uses_native_google_format() {
        let model = "models/gemini-2.5-flash";
        let router = google_chat_router(model);
        let body = Bytes::from_static(
            br#"{"model":"models/gemini-2.5-flash","messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(
            metadata.detected_input_format,
            ProviderFormat::ChatCompletions
        );
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(request.inner.format, ProviderFormat::Google);
        assert_ne!(request.inner.payload, body);
        assert!(payload.get("contents").is_some());
        assert!(payload.get("messages").is_none());
    }

    #[tokio::test]
    async fn prefixed_gemini_key_with_bare_spec_model_uses_native_google_format() {
        let model = "models/gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), google_spec("gemini-2.5-flash"));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");
        let body = Bytes::from_static(
            br#"{"model":"models/gemini-2.5-flash","messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(request.inner.format, ProviderFormat::Google);
        assert_ne!(request.inner.payload, body);
        assert!(payload.get("contents").is_some());
        assert!(payload.get("messages").is_none());
    }

    #[tokio::test]
    async fn prefixed_gemini_chat_completions_catalog_uses_native_google_format() {
        let model = "models/gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");
        let body = Bytes::from_static(
            br#"{"model":"models/gemini-2.5-flash","seed":42,"logprobs":true,"messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(request.inner.format, ProviderFormat::Google);
        assert_ne!(request.inner.payload, body);
        assert!(payload.get("seed").is_none());
        assert!(payload.get("logprobs").is_none());
        assert!(payload.get("contents").is_some());
        assert!(payload.get("messages").is_none());
    }

    #[tokio::test]
    async fn gemini_chat_completions_catalog_uses_native_google_format() {
        let model = "gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");
        let body = Bytes::from_static(
            br#"{"model":"gemini-2.5-flash","seed":42,"logprobs":true,"messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(request.inner.format, ProviderFormat::Google);
        assert_ne!(request.inner.payload, body);
        assert!(payload.get("seed").is_none());
        assert!(payload.get("logprobs").is_none());
        assert!(payload.get("contents").is_some());
        assert!(payload.get("messages").is_none());
    }

    #[tokio::test]
    async fn explicit_gemini_chat_completions_catalog_uses_chat_completions_format() {
        let model = "gemini-2.5-flash";
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec!["google".into()];
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec);
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");
        let body = Bytes::from_static(
            br#"{"model":"gemini-2.5-flash","logprobs":true,"messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(metadata.provider_format, ProviderFormat::ChatCompletions);
        assert_eq!(request.inner.format, ProviderFormat::ChatCompletions);
        assert_eq!(request.inner.payload, body);
        assert_eq!(payload.get("logprobs"), Some(&Value::Bool(true)));
        assert!(payload.get("messages").is_some());
        assert!(payload.get("contents").is_none());
    }

    #[tokio::test]
    async fn gemini_chat_completions_with_reasoning_and_tools_does_not_upgrade_to_responses() {
        let model = "gemini-2.5-flash";
        let router = google_chat_router(model);
        let body = Bytes::from_static(
            br#"{"model":"gemini-2.5-flash","reasoning_effort":"medium","messages":[{"role":"user","content":"Ping"}],"tools":[{"type":"function","function":{"name":"lookup","parameters":{"type":"object","properties":{},"required":[]}}}]}"#,
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(request.inner.format, ProviderFormat::Google);
        assert_ne!(request.inner.payload, body);
    }

    #[tokio::test]
    async fn gemini_stream_chat_completions_request_uses_native_google_streaming() {
        let model = "gemini-2.5-flash";
        let router = google_chat_router(model);
        let body = Bytes::from_static(
            br#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":"Ping"}]}"#,
        );

        let (request, metadata) =
            create_test_stream_request(&router, body, model, ProviderFormat::ChatCompletions)
                .await
                .expect("create stream request");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(metadata.provider_alias, "google");
        assert_eq!(metadata.provider_format, ProviderFormat::Google);
        assert_eq!(payload.get("stream"), None);
        assert!(payload.get("contents").is_some());
    }

    #[test]
    fn native_google_request_still_uses_google_format() {
        let model = "gemini-2.5-flash";
        let router = google_chat_router(model);

        let routes = router
            .resolve_providers(model, ProviderFormat::Google)
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        let (alias, provider, _, _, format) = &routes[0];
        assert_eq!(alias, "google");
        assert_eq!(provider.id(), "google");
        assert_eq!(*format, ProviderFormat::Google);
    }

    #[test]
    fn vertex_google_model_does_not_use_google_chat_completions() {
        let model = "publishers/google/models/gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), google_spec(model));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .add_provider(
                "vertex",
                FakeProvider {
                    name: "vertex",
                    formats: vec![ProviderFormat::Google],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_providers(model, ProviderFormat::ChatCompletions)
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        let (alias, provider, _, _, format) = &routes[0];
        assert_eq!(alias, "vertex");
        assert_eq!(provider.id(), "vertex");
        assert_eq!(*format, ProviderFormat::Google);
    }

    #[test]
    fn openai_model_does_not_route_to_google_when_google_supports_chat_completions() {
        let model = "gpt-5-mini";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_providers(model, ProviderFormat::ChatCompletions)
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        let (alias, provider, _, _, format) = &routes[0];
        assert_eq!(alias, "openai");
        assert_eq!(provider.id(), "openai");
        assert_eq!(*format, ProviderFormat::ChatCompletions);
    }

    #[test]
    fn openai_model_without_openai_provider_does_not_fallback_to_google_chat_completions() {
        let model = "gpt-5-mini";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");

        let err = match router.resolve_providers(model, ProviderFormat::ChatCompletions) {
            Ok(_) => panic!("should not route OpenAI model to Google fallback"),
            Err(err) => err,
        };

        assert!(matches!(
            err,
            Error::NoProvider(ProviderFormat::ChatCompletions)
        ));
    }

    #[test]
    fn gemini_chat_completions_catalog_without_google_provider_does_not_fallback_to_openai() {
        let model = "gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        let err = match router.resolve_providers(model, ProviderFormat::ChatCompletions) {
            Ok(_) => panic!("should not route Gemini model to OpenAI fallback"),
            Err(err) => err,
        };

        assert!(matches!(err, Error::NoProvider(ProviderFormat::Google)));
    }

    #[test]
    fn gemini_model_falls_back_to_default_google_provider_alias() {
        let model = "gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google-prod",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google, ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_providers(model, ProviderFormat::ChatCompletions)
            .expect("resolves via default Google provider");

        assert_eq!(routes.len(), 1);
        let (alias, provider, _, _, format) = &routes[0];
        assert_eq!(alias, "google-prod");
        assert_eq!(provider.id(), "google");
        assert_eq!(*format, ProviderFormat::Google);
    }

    #[test]
    fn vertex_model_routes_to_vertex_provider() {
        let vertex_model = "publishers/google/models/gemini-2.5-flash-preview-04-17";
        let google_model = "gemini-2.5-flash";

        let mut catalog = ModelCatalog::empty();
        catalog.insert(vertex_model.into(), google_spec(vertex_model));
        catalog.insert(google_model.into(), google_spec(google_model));

        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .add_provider(
                "vertex",
                FakeProvider {
                    name: "vertex",
                    formats: vec![ProviderFormat::Google],
                },
                dummy_auth(),
                vec![], // not default; vertex models resolved via catalog
            )
            .build()
            .expect("router builds");

        assert_eq!(
            resolved_aliases(&router, vertex_model, ProviderFormat::Google).unwrap(),
            vec!["vertex".to_string()]
        );
        assert_eq!(
            resolved_aliases(&router, google_model, ProviderFormat::Google).unwrap(),
            vec!["google".to_string()]
        );
    }

    #[test]
    fn vertex_model_falls_back_to_google_when_no_vertex_provider() {
        let vertex_model = "publishers/google/models/gemini-pro";

        let mut catalog = ModelCatalog::empty();
        catalog.insert(vertex_model.into(), google_spec(vertex_model));

        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "google",
                FakeProvider {
                    name: "google",
                    formats: vec![ProviderFormat::Google],
                },
                dummy_auth(),
                vec![ProviderFormat::Google],
            )
            .build()
            .expect("router builds");

        assert_eq!(
            resolved_aliases(&router, vertex_model, ProviderFormat::Google).unwrap(),
            vec!["google".to_string()]
        );
    }

    #[test]
    fn vertex_google_model_with_openai_format_keeps_google_transport() {
        let model = "publishers/google/models/gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));

        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "vertex",
                FakeProvider {
                    name: "vertex",
                    formats: vec![ProviderFormat::Google],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_providers(model, ProviderFormat::ChatCompletions)
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        let (_, _, _, _, format) = routes[0];
        assert_eq!(format, ProviderFormat::Google);
    }

    #[test]
    fn custom_vertex_openai_model_uses_chat_completions_transport() {
        let model = "publishers/google/models/gemini-3.1-flash-lite-preview";
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec!["custom-vertex".into()];

        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec);

        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "custom-vertex",
                FakeProvider {
                    name: "vertex",
                    formats: vec![ProviderFormat::Google],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_providers(model, ProviderFormat::ChatCompletions)
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        let (alias, _, _, _, format) = &routes[0];
        assert_eq!(alias, "custom-vertex");
        assert_eq!(*format, ProviderFormat::ChatCompletions);
    }

    #[test]
    fn voice_models_reject_http_routes() {
        for (model, flavor, endpoint) in [
            ("gpt-realtime-2.1", "realtime", "/realtime"),
            ("gpt-live-1", "live", "/live/sessions"),
        ] {
            let catalog = ModelCatalog::from_json_str(&format!(
                r#"{{"{model}":{{"format":"openai","flavor":"{flavor}","fallback_models":["gpt-5-mini"]}},"gpt-5-mini":{{"format":"openai","flavor":"chat"}}}}"#
            ))
            .expect("voice catalog parses");
            let router = Router::builder()
                .with_catalog(Arc::new(catalog))
                .add_provider(
                    "openai",
                    FakeProvider {
                        name: "openai",
                        formats: vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
                    },
                    dummy_auth(),
                    vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
                )
                .build()
                .expect("router builds");
            for format in [ProviderFormat::ChatCompletions, ProviderFormat::Responses] {
                for aliases in [vec![], vec!["openai".to_string()]] {
                    let result = router.resolve_provider_routes(model, format, &aliases);
                    assert!(matches!(result, Err(Error::InvalidRequest(message))
                        if message.contains(model) && message.contains(endpoint)));
                }
            }
        }
    }

    #[tokio::test]
    async fn unknown_models_preserve_requests() {
        for format in [
            ProviderFormat::Responses,
            ProviderFormat::ChatCompletions,
            ProviderFormat::Anthropic,
            ProviderFormat::Google,
            ProviderFormat::Converse,
        ] {
            let router = Router::builder()
                .with_catalog(Arc::new(ModelCatalog::empty()))
                .add_provider(
                    "custom-endpoint",
                    FakeProvider {
                        name: "custom",
                        formats: vec![format, ProviderFormat::Responses],
                    },
                    dummy_auth(),
                    vec![format],
                )
                .build()
                .unwrap();
            let model = "gpt-99-custom";
            let body = Bytes::from_static(
                br#"{ "model": "gpt-99-custom", "input": [{"type":"future_input_item","opaque":9007199254740993}], "temperature": 0.7, "stream": true }"#,
            );
            let routes = router.resolve_provider_routes(model, format, &[]).unwrap();
            assert_eq!(routes.len(), 1);
            assert_eq!(routes[0].model(), model);
            for stream in [false, true] {
                let (prepared, metadata) = router
                    .create_prepared_request_internal(
                        body.clone(),
                        format,
                        &routes[0],
                        stream,
                        RequestPreparationOptions::default(),
                    )
                    .await
                    .unwrap();
                assert_eq!(prepared.payload, body);
                assert_eq!(prepared.payload.as_ptr(), body.as_ptr());
                assert_eq!(prepared.format, format);
                assert!(metadata.lingua_passthrough);
            }
        }
    }

    #[tokio::test]
    async fn unknown_model_stream_requests_enable_body_streaming() {
        for format in [
            ProviderFormat::ChatCompletions,
            ProviderFormat::Responses,
            ProviderFormat::Anthropic,
        ] {
            let router = Router::builder()
                .with_catalog(Arc::new(ModelCatalog::empty()))
                .add_provider(
                    "custom-endpoint",
                    FakeProvider {
                        name: "custom",
                        formats: vec![format],
                    },
                    dummy_auth(),
                    vec![format],
                )
                .build()
                .unwrap();
            let model = "custom-model";
            for stream_field in ["", r#", "stream": false"#] {
                let body = Bytes::from(format!(
                    r#"{{ "model": "{model}", "future_input": 9007199254740993{stream_field} }}"#
                ));
                let (request, metadata) = create_test_stream_request(&router, body, model, format)
                    .await
                    .expect("unknown model stream request prepares");
                let actual: Value = lingua::serde_json::from_slice(&request.inner.payload).unwrap();
                assert_eq!(
                    actual,
                    lingua::serde_json::json!({
                        "model": model,
                        "future_input": 9007199254740993_u64,
                        "stream": true,
                    }),
                    "{format:?}: {stream_field}"
                );
                assert_eq!(metadata.provider_format, format);
                assert!(metadata.lingua_passthrough);
            }
        }
    }

    #[tokio::test]
    async fn unknown_models_preserve_responses_and_stream_capture() {
        let response = Bytes::from_static(br#"{ "future_response": 9007199254740993 }"#);
        let chunk = Bytes::from_static(br#"{ "type": "future_event", "opaque": true }"#);
        let router = Router::builder()
            .with_catalog(Arc::new(ModelCatalog::empty()))
            .add_provider(
                "custom-endpoint",
                StaticProvider {
                    response: response.clone(),
                    stream_chunks: vec![chunk.clone()],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .unwrap();
        let model = "custom-model";
        let body = Bytes::from_static(br#"{"model":"custom-model","future_input":true}"#);
        let (request, _) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .unwrap();
        let result = router
            .complete_with_raw_response(request, &ClientHeaders::default())
            .await
            .unwrap();
        assert_eq!(result.response, response);
        assert_eq!(result.raw_response, response);
        assert!(
            !result
                .parsable_info
                .reusable_for_request(lingua::ResponseRequirement::Any)
        );

        let (request, _) =
            create_test_stream_request(&router, body, model, ProviderFormat::ChatCompletions)
                .await
                .unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let capture = Arc::new(move |chunk: &StreamChunk| {
            captured_clone.lock().unwrap().push(chunk.data.clone());
        });
        let mut stream = router
            .complete_stream_with_raw_response_capture(
                request,
                &ClientHeaders::default(),
                None,
                capture,
            )
            .await
            .unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap().data, chunk);
        assert!(stream.next().await.is_none());
        assert_eq!(*captured.lock().unwrap(), vec![chunk]);
    }

    #[test]
    fn unknown_models_require_a_provider_for_the_requested_format() {
        let router = Router::builder()
            .with_catalog(Arc::new(ModelCatalog::empty()))
            .add_provider(
                "anthropic",
                FakeProvider {
                    name: "anthropic",
                    formats: vec![ProviderFormat::Anthropic],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .unwrap();
        assert!(matches!(
            router.resolve_provider_routes("custom-model", ProviderFormat::Responses, &[]),
            Err(Error::NoProvider(ProviderFormat::Responses))
        ));
    }

    #[tokio::test]
    async fn unknown_models_forward_native_http_and_upstream_errors() {
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for provider in ["openai", "bedrock"] {
            let server = MockServer::start().await;
            let endpoint = Url::parse(&format!("{}/v1/", server.uri())).unwrap();
            let provider = create_provider(
                provider,
                Some(&endpoint),
                None,
                None,
                &HashMap::new(),
                Some(crate::ClientSettings {
                    pool_max_idle_per_host: 0,
                    ..Default::default()
                }),
            )
            .unwrap();
            let router = Router::builder()
                .with_catalog(Arc::new(ModelCatalog::empty()))
                .add_provider_arc("custom-endpoint", provider, dummy_auth(), vec![])
                .build()
                .unwrap();
            let model = "global.openai.unknown-model";
            let routes = router
                .resolve_provider_routes(model, ProviderFormat::Responses, &[])
                .unwrap();
            for (streaming, status, stream_field) in [
                (false, 200, Some(false)),
                (true, 200, Some(true)),
                (true, 200, Some(false)),
                (true, 200, None),
                (false, 400, Some(false)),
            ] {
                let body = Bytes::from(match stream_field {
                    Some(value) => format!(
                        r#"{{ "model": "{model}", "future_input": true, "stream": {value} }}"#
                    ),
                    None => format!(r#"{{ "model": "{model}", "future_input": true }}"#),
                });
                let response = if streaming {
                    "event: response.future_event\ndata: {\"future_output\":true}\n\n"
                } else {
                    "{ \"future_response\": true }"
                };
                Mock::given(method("POST"))
                    .and(path("/v1/responses"))
                    .and(body_json(serde_json::json!({
                        "model": model,
                        "future_input": true,
                        "stream": streaming,
                    })))
                    .respond_with(ResponseTemplate::new(status).set_body_raw(
                        response,
                        if streaming {
                            "text/event-stream"
                        } else {
                            "application/json"
                        },
                    ))
                    .expect(1)
                    .mount(&server)
                    .await;
                if streaming {
                    let (request, _) = router
                        .create_stream_request(body, ProviderFormat::Responses, &routes[0], false)
                        .await
                        .unwrap();
                    let mut stream = router
                        .complete_stream(request, &ClientHeaders::default(), None)
                        .await
                        .unwrap();
                    let chunk = stream.next().await.unwrap().unwrap();
                    assert_eq!(chunk.data, r#"{"future_output":true}"#);
                    assert_eq!(chunk.event_type.as_deref(), Some("response.future_event"));
                    assert!(stream.next().await.is_none());
                } else {
                    let (request, _) = router
                        .create_request(body, ProviderFormat::Responses, &routes[0], false)
                        .await
                        .unwrap();
                    let result = router.complete(request, &ClientHeaders::default()).await;
                    if status == 200 {
                        assert_eq!(result.unwrap(), response);
                    } else {
                        assert!(
                            matches!(result, Err(Error::Provider { http: Some(error), .. })
                            if error.status() == status && error.body == response)
                        );
                    }
                }
                server.verify().await;
                server.reset().await;
            }
        }
    }

    #[test]
    fn unknown_models_keep_default_provider_and_explicit_fallback_order() {
        let format = ProviderFormat::Responses;
        let mut builder = Router::builder().with_catalog(Arc::new(ModelCatalog::empty()));
        for name in ["primary", "fallback", "unrequested"] {
            builder = builder.add_provider(
                name,
                FakeProvider {
                    name,
                    formats: vec![format],
                },
                dummy_auth(),
                if name == "primary" {
                    vec![format]
                } else {
                    vec![]
                },
            );
        }
        let router = builder.build().unwrap();
        assert_eq!(
            explicit_route_aliases(
                &router,
                "unknown-model",
                format,
                &["fallback", "fallback", "primary"]
            )
            .unwrap(),
            vec!["primary", "fallback"]
        );
    }

    #[tokio::test]
    async fn responses_routes_preserve_native_requests() {
        for provider in ["openai", "azure", "bedrock", "azure_ai_gateway"] {
            for model in [
                "global.openai.gpt-6-astra",
                "us.openai.gpt-6-astra",
                "custom-model",
            ] {
                let mut spec = openai_spec(model, ModelFlavor::Chat);
                spec.available_providers = vec![provider.into()];
                let mut catalog = ModelCatalog::empty();
                catalog.insert(model.into(), spec);
                let router = Router::builder()
                    .with_catalog(Arc::new(catalog))
                    .add_provider(
                        provider,
                        FakeProvider {
                            name: provider,
                            formats: vec![
                                ProviderFormat::ChatCompletions,
                                ProviderFormat::Responses,
                            ],
                        },
                        dummy_auth(),
                        vec![],
                    )
                    .build()
                    .expect("router builds");
                let routes = router
                    .resolve_provider_routes(model, ProviderFormat::Responses, &[])
                    .expect("resolves");
                let route = &routes[0];
                assert_eq!(
                    route.format,
                    ProviderFormat::Responses,
                    "{provider}: {model}"
                );

                for stream in [false, true] {
                    let body = Bytes::from(
                        serde_json::to_vec(&serde_json::json!({
                            "model": model,
                            "input": [{"role": "user", "content": "Hello"}],
                            "tools": [{"type": "namespace", "name": "functions", "tools": [{
                                "type": "function", "name": "get_weather",
                                "parameters": {"type": "object", "properties": {}}
                            }]}],
                            "stream": stream
                        }))
                        .unwrap(),
                    );
                    let (prepared, metadata) = router
                        .create_prepared_request_internal(
                            body.clone(),
                            ProviderFormat::Responses,
                            route,
                            stream,
                            RequestPreparationOptions::default(),
                        )
                        .await
                        .expect("Responses-only tools pass through");
                    assert_eq!(prepared.payload, body);
                    assert!(metadata.lingua_passthrough);
                    assert_eq!(metadata.provider_format, ProviderFormat::Responses);
                }
            }
        }
    }

    #[tokio::test]
    async fn databricks_responses_only_use_preconfigured_gpt_endpoints() {
        let provider = DatabricksProvider::from_config(
            Some(&Url::parse("https://example.databricks.com").unwrap()),
            None,
            None,
        )
        .unwrap();
        for (model, supports_responses) in [
            ("custom-model", false),
            ("gpt-6-astra", false),
            ("external-openai", false),
            ("databricks-gpt-oss-120b", false),
            ("databricks-claude-sonnet-4-5", false),
            ("databricks-gemini-3-1-pro", false),
            ("databricks-gpt-4o", true),
            ("databricks-gpt-50", true),
            ("databricks-gpt-5", true),
            ("databricks-gpt-5-6-sol", true),
            ("databricks-gpt-6-1-sol", true),
        ] {
            let mut spec = openai_spec(model, ModelFlavor::Chat);
            spec.available_providers = vec!["databricks".into()];
            let mut catalog = ModelCatalog::empty();
            catalog.insert(model.into(), spec);
            let router = Router::builder()
                .with_catalog(Arc::new(catalog))
                .add_provider("databricks", provider.clone(), dummy_auth(), vec![])
                .build()
                .unwrap();
            let routes = router
                .resolve_provider_routes(model, ProviderFormat::Responses, &[])
                .unwrap();
            assert_eq!(
                routes[0].format,
                if supports_responses {
                    ProviderFormat::Responses
                } else {
                    ProviderFormat::ChatCompletions
                },
                "{model}"
            );
            if supports_responses {
                for stream in [false, true] {
                    let body = Bytes::from(
                        serde_json::to_vec(&serde_json::json!({
                            "model": model, "input": "Hello", "stream": stream,
                            "tools": [{"type": "custom", "name": "exec"}]
                        }))
                        .unwrap(),
                    );
                    let (prepared, metadata) = router
                        .create_prepared_request_internal(
                            body.clone(),
                            ProviderFormat::Responses,
                            &routes[0],
                            stream,
                            RequestPreparationOptions::default(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(prepared.payload, body);
                    assert!(metadata.lingua_passthrough);
                }
            }
            let routes = router
                .resolve_provider_routes(model, ProviderFormat::ChatCompletions, &[])
                .unwrap();
            assert_eq!(routes[0].format, ProviderFormat::ChatCompletions, "{model}");
        }
    }

    #[test]
    fn responses_catalog_flavor_selects_responses_format_for_chat_output() {
        let model = "custom-model";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Responses));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(model, ProviderFormat::ChatCompletions, &[])
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].format, ProviderFormat::Responses);
    }

    #[test]
    fn responses_required_model_name_overrides_chat_catalog_flavor() {
        for model in ["@openai/gpt-5.6-luna", "braintrust/gpt-6-luna"] {
            let mut catalog = ModelCatalog::empty();
            catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
            let router = Router::builder()
                .with_catalog(Arc::new(catalog))
                .add_provider(
                    "azure_ai_gateway",
                    FakeProvider {
                        name: "azure_ai_gateway",
                        formats: vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
                    },
                    dummy_auth(),
                    vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
                )
                .build()
                .expect("router builds");

            let routes = router
                .resolve_provider_routes(model, ProviderFormat::ChatCompletions, &[])
                .expect("resolves");
            assert_eq!(routes.len(), 1, "{model}");
            assert_eq!(routes[0].format, ProviderFormat::Responses, "{model}");
        }
    }

    #[test]
    fn non_responses_model_keeps_chat_completions_format() {
        let model = "gpt-5-mini";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(model, ProviderFormat::ChatCompletions, &[])
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].format, ProviderFormat::ChatCompletions);
    }

    #[test]
    fn bedrock_openai_catalog_format_uses_chat_completions_transport() {
        let bedrock_spec =
            |model: &str, format: ProviderFormat, providers: Vec<String>| ModelSpec {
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
                available_providers: providers,
                retired: None,
                providers: None,
            };
        let model = "us.anthropic.claude-sonnet-4-6";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            bedrock_spec(
                model,
                ProviderFormat::ChatCompletions,
                vec!["bedrock".into()],
            ),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "bedrock",
                FakeProvider {
                    name: "bedrock",
                    formats: vec![ProviderFormat::Converse, ProviderFormat::BedrockAnthropic],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_providers(model, ProviderFormat::ChatCompletions)
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        let (_, _, _, _, format) = routes[0];
        assert_eq!(format, ProviderFormat::ChatCompletions);
    }

    #[test]
    fn azure_ai_gateway_preserves_chat_completions_transport_for_anthropic_output() {
        let model = "gpt-5-mini";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "azure_ai_gateway",
                FakeProvider {
                    name: "azure_ai_gateway",
                    formats: vec![
                        ProviderFormat::ChatCompletions,
                        ProviderFormat::Responses,
                        ProviderFormat::Anthropic,
                    ],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(model, ProviderFormat::Anthropic, &[])
            .expect("resolves");

        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].format, ProviderFormat::ChatCompletions);
    }

    #[test]
    fn bedrock_converse_catalog_format_keeps_converse_transport() {
        let bedrock_spec = |model: &str, format: ProviderFormat| ModelSpec {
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
        };
        let model = "amazon.nova-lite-v1:0";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), bedrock_spec(model, ProviderFormat::Converse));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "bedrock",
                FakeProvider {
                    name: "bedrock",
                    formats: vec![
                        ProviderFormat::Converse,
                        ProviderFormat::BedrockAnthropic,
                        ProviderFormat::Responses,
                    ],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        for output_format in [ProviderFormat::ChatCompletions, ProviderFormat::Responses] {
            let routes = router
                .resolve_providers(model, output_format)
                .expect("resolves");
            assert_eq!(routes.len(), 1);
            let (_, _, _, _, format) = routes[0];
            assert_eq!(format, ProviderFormat::Converse);
        }
    }

    #[test]
    fn responses_required_model_without_responses_support_stays_chat_completions() {
        let model = "gpt-5-pro";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        for format in [ProviderFormat::ChatCompletions, ProviderFormat::Responses] {
            let routes = router
                .resolve_provider_routes(model, format, &[])
                .expect("resolves");
            assert_eq!(routes.len(), 1);
            assert_eq!(routes[0].format, ProviderFormat::ChatCompletions);
        }
    }

    #[test]
    fn responses_required_model_falls_back_to_azure_provider() {
        let model = "gpt-5.3-codex-gateway-integration-test";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "azure",
                FakeProvider {
                    name: "azure",
                    formats: vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions, ProviderFormat::Responses],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(model, ProviderFormat::ChatCompletions, &[])
            .expect("resolves");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].provider_alias(), "azure");
        assert_eq!(routes[0].provider.id(), "azure");
        assert_eq!(routes[0].format, ProviderFormat::Responses);
    }

    #[test]
    fn build_fails_when_provider_alias_duplicated() {
        let catalog = Arc::new(ModelCatalog::empty());
        let result = Router::builder()
            .with_catalog(Arc::clone(&catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai2",
                    formats: vec![],
                },
                dummy_auth(),
                vec![],
            )
            .build();
        let err = match result {
            Ok(_) => panic!("expected duplicate alias error"),
            Err(e) => e,
        };
        assert!(
            matches!(err, Error::InvalidRequest(ref msg) if msg.contains("provider alias already exists") && msg.contains("openai")),
            "expected InvalidRequest about duplicate alias, got: {err:?}"
        );
    }

    #[test]
    fn build_fails_when_format_has_two_default_providers() {
        let catalog = Arc::new(ModelCatalog::empty());
        let result = Router::builder()
            .with_catalog(Arc::clone(&catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "openai2",
                FakeProvider {
                    name: "openai2",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build();
        let err = match result {
            Ok(_) => panic!("expected duplicate default for format error"),
            Err(e) => e,
        };
        assert!(
            matches!(err, Error::InvalidRequest(ref msg) if msg.contains("format already has a default provider") && msg.contains("openai") && msg.contains("openai2")),
            "expected InvalidRequest about format already has default, got: {err:?}"
        );
    }

    #[test]
    fn build_succeeds_when_same_format_multiple_providers_only_one_default() {
        let catalog = Arc::new(ModelCatalog::empty());
        let router = Router::builder()
            .with_catalog(Arc::clone(&catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "openai2",
                FakeProvider {
                    name: "openai2",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![], // not default
            )
            .build()
            .expect("router builds");
        assert!(router.catalog().get("any").is_none());
    }

    #[test]
    fn overlay_catalog_resolves_custom_and_base_models() {
        let mut base = ModelCatalog::empty();
        base.insert(
            "base-model".into(),
            openai_spec("base-model", ModelFlavor::Chat),
        );
        let mut custom = ModelCatalog::empty();
        custom.insert(
            "custom-model".into(),
            openai_spec_with_available_providers("custom-model", ModelFlavor::Chat),
        );

        let router = Router::builder()
            .with_overlay_catalog(Arc::new(base), custom)
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        assert!(router.catalog().get("base-model").is_some());
        assert!(router.catalog().get("custom-model").is_none());
        assert!(
            router
                .resolve_provider_routes("base-model", ProviderFormat::ChatCompletions, &[])
                .is_ok()
        );
        assert!(
            router
                .resolve_provider_routes("custom-model", ProviderFormat::ChatCompletions, &[])
                .is_ok()
        );
    }

    #[test]
    fn overlay_catalog_failover_routes_use_equivalent_custom_model() {
        let base = ModelCatalog::empty();
        let mut custom = ModelCatalog::empty();
        let mut primary = openai_spec("custom-primary", ModelFlavor::Chat);
        primary.available_providers = vec!["provider-a".to_string()];
        let mut fallback = openai_spec("custom-fallback", ModelFlavor::Chat);
        fallback.available_providers = vec!["provider-b".to_string()];
        custom.insert("custom-primary".into(), primary);
        custom.insert("custom-fallback".into(), fallback);
        custom
            .add_fallback_models(
                "custom-primary".to_string(),
                vec!["custom-fallback".to_string()],
            )
            .expect("equivalence is valid");

        let router = Router::builder()
            .with_overlay_catalog(Arc::new(base), custom)
            .add_provider(
                "provider-a",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "provider-b",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                "custom-primary",
                ProviderFormat::ChatCompletions,
                &["provider-a".to_string(), "provider-b".to_string()],
            )
            .expect("failover routes resolve");
        let route_info: Vec<(&str, &str)> = routes
            .iter()
            .map(|route| (route.provider_alias(), route.model()))
            .collect();

        assert_eq!(
            route_info,
            vec![
                ("provider-a", "custom-primary"),
                ("provider-b", "custom-fallback"),
            ]
        );
    }

    #[test]
    fn overlay_catalog_failover_routes_use_equivalent_base_model() {
        let mut base = ModelCatalog::empty();
        base.insert(
            "base-fallback".into(),
            openai_spec_with_available_providers("base-fallback", ModelFlavor::Chat),
        );
        let mut custom = ModelCatalog::empty();
        let mut primary = openai_spec("custom-primary", ModelFlavor::Chat);
        primary.available_providers = vec!["provider-a".to_string()];
        custom.insert("custom-primary".into(), primary);
        custom
            .add_external_fallback_models(
                "custom-primary".to_string(),
                vec!["base-fallback".to_string()],
            )
            .expect("equivalence is valid");

        let router = Router::builder()
            .with_overlay_catalog(Arc::new(base), custom)
            .add_provider(
                "provider-a",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                "custom-primary",
                ProviderFormat::ChatCompletions,
                &["provider-a".to_string(), "openai".to_string()],
            )
            .expect("failover routes resolve");
        let route_info: Vec<(&str, &str)> = routes
            .iter()
            .map(|route| (route.provider_alias(), route.model()))
            .collect();

        assert_eq!(
            route_info,
            vec![
                ("provider-a", "custom-primary"),
                ("openai", "base-fallback"),
            ]
        );
        assert!(router.catalog().get("base-fallback").is_some());
        assert!(router.catalog().get("custom-primary").is_none());
    }

    #[test]
    fn overlay_catalog_failover_prefers_configured_bedrock_profile() {
        let base = Arc::new(
            ModelCatalog::from_json_str(
                r#"{
  "claude-opus-5-5": {
    "format": "anthropic", "flavor": "chat",
    "fallback_models": ["anthropic.claude-opus-5-5", "eu.anthropic.claude-opus-5-5"]
  },
  "anthropic.claude-opus-5-5": {
    "format": "anthropic", "flavor": "chat", "available_providers": ["bedrock"]
  },
  "eu.anthropic.claude-opus-5-5": {
    "format": "anthropic", "flavor": "chat", "available_providers": ["bedrock"]
  }
}"#,
            )
            .expect("base catalog parses"),
        );
        let mut custom = ModelCatalog::empty();
        let mut primary = openai_spec("failover-drill", ModelFlavor::Chat);
        primary.available_providers = vec!["primary".to_string()];
        custom.insert("failover-drill".into(), primary);
        custom
            .add_external_fallback_models(
                "failover-drill".to_string(),
                vec!["eu.anthropic.claude-opus-5-5".to_string()],
            )
            .expect("fallback is valid");

        let router = Router::builder()
            .with_overlay_catalog(base, custom)
            .add_provider(
                "primary",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "bedrock",
                FakeProvider {
                    name: "bedrock",
                    formats: vec![ProviderFormat::BedrockAnthropic],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                "failover-drill",
                ProviderFormat::ChatCompletions,
                &["primary".to_string(), "bedrock".to_string()],
            )
            .expect("failover routes resolve");
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[1].provider_alias(), "bedrock");
        assert_eq!(routes[1].model(), "eu.anthropic.claude-opus-5-5");
    }

    #[test]
    fn resolved_aliases_returns_only_registered_available_providers() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "azure",
                FakeProvider {
                    name: "azure",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let aliases = resolved_aliases(&router, model, ProviderFormat::ChatCompletions)
            .expect("resolved aliases");
        assert_eq!(aliases, vec!["openai".to_string(), "azure".to_string()]);
    }

    #[test]
    fn fallback_provider_routes_append_after_primary() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "azure",
                FakeProvider {
                    name: "azure",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        assert_eq!(
            explicit_route_aliases(
                &router,
                model,
                ProviderFormat::ChatCompletions,
                &["azure", "openai"]
            )
            .expect("routes"),
            vec!["openai".to_string(), "azure".to_string()]
        );
    }

    #[test]
    fn fallback_provider_routes_filter_unavailable_and_unregistered_aliases() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        assert_eq!(
            explicit_route_aliases(
                &router,
                model,
                ProviderFormat::ChatCompletions,
                &["custom", "openai", "azure"]
            )
            .expect("routes"),
            vec!["openai".to_string()]
        );
    }

    #[test]
    fn fallback_provider_routes_do_not_treat_openai_provider_id_as_allowlist_match() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec!["openai".into()];
        catalog.insert(model.into(), spec);
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "cerebras",
                FakeOpenAICompatibleProvider { alias: "cerebras" },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        assert_eq!(
            explicit_route_aliases(
                &router,
                model,
                ProviderFormat::ChatCompletions,
                &["cerebras"]
            )
            .expect("routes"),
            vec!["openai".to_string()]
        );
    }

    #[test]
    fn fallback_provider_routes_match_named_openai_secret_for_default_alias() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec!["OPENAI_API_KEY".into()];
        catalog.insert(model.into(), spec);
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "my-openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        assert_eq!(
            explicit_route_aliases(
                &router,
                model,
                ProviderFormat::ChatCompletions,
                &["my-openai"]
            )
            .expect("routes"),
            vec!["my-openai".to_string()]
        );
    }

    #[test]
    fn fallback_provider_routes_match_named_openrouter_secret_for_default_alias() {
        let model = "gpt-6.1-terra";
        let mut catalog = ModelCatalog::empty();
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec!["OPENROUTER_API_KEY".into()];
        catalog.insert(model.into(), spec);
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "my-openrouter",
                FakeOpenAICompatibleProvider {
                    alias: "openrouter",
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        assert_eq!(
            explicit_route_aliases(
                &router,
                model,
                ProviderFormat::ChatCompletions,
                &["my-openrouter"]
            )
            .expect("routes"),
            vec!["my-openrouter".to_string()]
        );
    }

    // A cataloged chat model on a provider with native Messages serves callers
    // on each protocol's native path with a single Bearer credential, including
    // streamed Messages.
    #[tokio::test]
    async fn vercel_ai_gateway_keeps_reasoning_with_tools_on_chat_completions() {
        let model = "anthropic/claude-haiku-4.5";
        let mut catalog = ModelCatalog::empty();
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec!["vercel_ai_gateway".into()];
        catalog.insert(model.into(), spec);
        let provider =
            create_provider("vercel_ai_gateway", None, None, None, &HashMap::new(), None).unwrap();
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider_arc(
                "vercel_ai_gateway",
                provider,
                crate::auth::api_key_auth("test-key"),
                vec![],
            )
            .build()
            .unwrap();
        let body = Bytes::from(
            serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "Tokyo weather?"}],
                "reasoning_effort": "low",
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "parameters": {"type": "object", "properties": {}}
                    }
                }]
            })
            .to_string(),
        );

        let (request, metadata) = create_test_request(
            &router,
            body.clone(),
            model,
            ProviderFormat::ChatCompletions,
        )
        .await
        .expect("create request");

        assert_eq!(metadata.provider_format, ProviderFormat::ChatCompletions);
        assert_eq!(request.inner.format, ProviderFormat::ChatCompletions);
        assert_eq!(request.inner.payload, body);
    }

    #[tokio::test]
    async fn native_messages_providers_route_each_protocol_with_bearer_auth() {
        assert_routes_each_protocol_with_bearer_auth("meta", "meta", "meta", "muse-wonder-1.0")
            .await;
        // Custom secret names resolve through the default Vercel secret alias.
        assert_routes_each_protocol_with_bearer_auth(
            "vercel_ai_gateway",
            "my-vercel",
            "VERCEL_AI_GATEWAY_API_KEY",
            "creator/test-model.1",
        )
        .await;
    }

    async fn assert_routes_each_protocol_with_bearer_auth(
        kind: &str,
        registration: &str,
        catalog_provider: &str,
        model: &str,
    ) {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let endpoint = Url::parse(&format!("{}/v1/", server.uri())).unwrap();
        let provider =
            create_provider(kind, Some(&endpoint), None, None, &HashMap::new(), None).unwrap();
        let mut catalog = ModelCatalog::empty();
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec![catalog_provider.into()];
        catalog.insert(model.into(), spec);
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider_arc(
                registration,
                provider,
                crate::auth::api_key_auth("test-key"),
                vec![],
            )
            .build()
            .unwrap();
        let client_headers = ClientHeaders::default();

        for (format, endpoint) in [
            (ProviderFormat::ChatCompletions, "/v1/chat/completions"),
            (ProviderFormat::Responses, "/v1/responses"),
            (ProviderFormat::Anthropic, "/v1/messages"),
        ] {
            let routes = router
                .resolve_provider_routes(model, format, &[registration.into()])
                .unwrap();
            assert_eq!(routes.len(), 1);
            let route = &routes[0];
            assert_eq!(route.format(), format);
            for (streaming, response_body, content_type) in [
                (false, r#"{"ok":true}"#, "application/json"),
                (true, "data: {\"ok\":true}\n\n", "text/event-stream"),
            ] {
                Mock::given(method("POST"))
                    .and(path(endpoint))
                    .and(header("authorization", "Bearer test-key"))
                    .and(|req: &wiremock::Request| {
                        !req.headers.contains_key("anthropic-beta")
                            && !req.headers.contains_key("anthropic-version")
                            && !req.headers.contains_key("x-api-key")
                    })
                    .respond_with(
                        ResponseTemplate::new(200).set_body_raw(response_body, content_type),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
                if streaming {
                    let mut stream = route
                        .provider
                        .complete_stream(
                            Bytes::from_static(b"{}"),
                            &route.auth,
                            &route.spec,
                            route.format(),
                            &client_headers,
                        )
                        .await
                        .unwrap();
                    assert_eq!(stream.next().await.unwrap().unwrap().data, r#"{"ok":true}"#);
                    assert!(stream.next().await.is_none());
                } else {
                    let body = route
                        .provider
                        .complete(
                            Bytes::from_static(b"{}"),
                            &route.auth,
                            &route.spec,
                            route.format(),
                            &client_headers,
                        )
                        .await
                        .unwrap();
                    assert_eq!(body, response_body);
                }
                server.verify().await;
                server.reset().await;
            }
        }
    }

    #[tokio::test]
    async fn relace_chat_routing_preserves_model_slugs_and_scorer_tool_choice() {
        use wiremock::matchers::{body_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Synthetic model IDs exercise routing without assuming a live model catalog.
        for (registration, catalog_provider, model) in [
            ("relace", Some("relace"), "relace-test-judge"),
            ("my-relace", Some("RELACE_API_KEY"), "relace/Test-Judge.v1"),
            ("RELACE_API_KEY", Some("relace"), "relace/Test-Judge.v1"),
            ("relace", None, "relace/Test-Judge.v1"),
        ] {
            let server = MockServer::start().await;
            let endpoint = Url::parse(&format!("{}/v1", server.uri())).unwrap();
            let provider = create_provider(
                "relace",
                Some(&endpoint),
                None,
                None,
                &HashMap::new(),
                // Mock servers can reuse addresses from tests whose runtime has ended.
                Some(ClientSettings {
                    pool_max_idle_per_host: 0,
                    ..ClientSettings::default()
                }),
            )
            .expect("Relace provider");
            assert!(provider.matches_provider_alias("relace"));
            assert!(!provider.matches_provider_alias("openai"));

            let mut catalog = ModelCatalog::empty();
            let route_model = if let Some(alias) = catalog_provider {
                let mut spec = openai_spec(model, ModelFlavor::Chat);
                spec.available_providers = vec![alias.into()];
                catalog.insert("test-chat-judge".into(), spec);
                "test-chat-judge"
            } else {
                model
            };
            let router = Router::builder()
                .with_catalog(Arc::new(catalog))
                .add_provider_arc(
                    registration,
                    provider,
                    dummy_auth(),
                    vec![ProviderFormat::ChatCompletions],
                )
                .build()
                .unwrap();
            let routes = router
                .resolve_provider_routes(
                    route_model,
                    ProviderFormat::ChatCompletions,
                    &[registration.into()],
                )
                .unwrap();
            assert_eq!(routes.len(), 1);
            assert_eq!(routes[0].provider_alias(), registration);
            assert_eq!(routes[0].model(), model);

            // Ordinary chat uses the provider's standard tier without a tier override.
            // Scorers can require a tool call or force a named scoring function.
            for tool_choice in [
                None,
                Some(serde_json::json!("required")),
                Some(serde_json::json!({
                    "type": "function", "function": {"name": "submit_score"}
                })),
            ] {
                let mut body = serde_json::json!({
                    "model": route_model,
                    "messages": [{"role": "user", "content": "Grade this answer."}]
                });
                if let Some(tool_choice) = tool_choice {
                    body["tools"] = serde_json::json!([{
                        "type": "function",
                        "function": {
                            "name": "submit_score",
                            "parameters": {
                                "type": "object",
                                "properties": {"score": {"type": "number"}},
                                "required": ["score"]
                            }
                        }
                    }]);
                    body["tool_choice"] = tool_choice;
                }
                let payload = Bytes::from(serde_json::to_vec(&body).unwrap());
                body["model"] = serde_json::json!(model);
                Mock::given(method("POST"))
                    .and(path("/v1/chat/completions"))
                    .and(header("authorization", "Bearer test"))
                    .and(body_json(body))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "id": "chatcmpl-test",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "1"},
                            "finish_reason": "stop"
                        }]
                    })))
                    .expect(1)
                    .mount(&server)
                    .await;
                let (request, metadata) = router
                    .create_request(payload, ProviderFormat::ChatCompletions, &routes[0], false)
                    .await
                    .expect("chat judge request");
                assert_eq!(metadata.provider_format, ProviderFormat::ChatCompletions);
                assert_eq!(metadata.provider_alias, registration);
                router
                    .complete(request, &ClientHeaders::default())
                    .await
                    .expect("chat judge response");
            }
            server.verify().await;
        }
    }

    #[test]
    fn failover_routes_match_named_openai_when_equivalents_omit_available_providers() {
        let model = "custom-primary";
        let fallback_model = "gpt-4o";
        let mut base = ModelCatalog::empty();
        base.insert(
            fallback_model.into(),
            openai_spec(fallback_model, ModelFlavor::Chat),
        );
        let mut custom = ModelCatalog::empty();
        let mut primary = openai_spec(model, ModelFlavor::Chat);
        primary.available_providers = vec!["provider-a".to_string()];
        custom.insert(model.into(), primary);
        custom
            .add_external_fallback_models(model.to_string(), vec![fallback_model.to_string()])
            .expect("equivalence is valid");

        let router = Router::builder()
            .with_overlay_catalog(Arc::new(base), custom)
            .add_provider(
                "provider-a",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "my-openai",
                FakeOpenAICompatibleProvider { alias: "openai" },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::ChatCompletions,
                &["provider-a".to_string(), "my-openai".to_string()],
            )
            .expect("routes resolve");
        let route_info: Vec<(&str, &str)> = routes
            .iter()
            .map(|route| (route.provider_alias(), route.model()))
            .collect();

        assert_eq!(
            route_info,
            vec![("provider-a", model), ("my-openai", fallback_model)]
        );
    }

    #[test]
    fn failover_routes_match_named_openai_compatible_provider_id() {
        let model = "custom-primary";
        let fallback_model = "llama-4-scout";
        let mut base = ModelCatalog::empty();
        let mut fallback = openai_spec(fallback_model, ModelFlavor::Chat);
        fallback.available_providers = vec!["cerebras".to_string()];
        base.insert(fallback_model.into(), fallback);
        let mut custom = ModelCatalog::empty();
        let mut primary = openai_spec(model, ModelFlavor::Chat);
        primary.available_providers = vec!["provider-a".to_string()];
        custom.insert(model.into(), primary);
        custom
            .add_external_fallback_models(model.to_string(), vec![fallback_model.to_string()])
            .expect("equivalence is valid");

        let router = Router::builder()
            .with_overlay_catalog(Arc::new(base), custom)
            .add_provider(
                "provider-a",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "my-cerebras",
                FakeOpenAICompatibleProvider { alias: "cerebras" },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::ChatCompletions,
                &["provider-a".to_string(), "my-cerebras".to_string()],
            )
            .expect("routes resolve");
        let route_info: Vec<(&str, &str)> = routes
            .iter()
            .map(|route| (route.provider_alias(), route.model()))
            .collect();

        assert_eq!(
            route_info,
            vec![("provider-a", model), ("my-cerebras", fallback_model)]
        );
    }

    #[tokio::test]
    async fn failover_request_payload_uses_equivalent_route_model_for_same_format() {
        let model = "gpt-4o";
        let fallback_model = "other-provider/gpt-4o";
        let catalog = ModelCatalog::from_json_str(
            r#"{
  "gpt-4o": {
    "format": "openai",
    "flavor": "chat",
    "available_providers": ["provider-a"],
    "fallback_models": ["other-provider/gpt-4o"]
  },
  "other-provider/gpt-4o": {
    "format": "openai",
    "flavor": "chat"
  }
}"#,
        )
        .expect("catalog parses");
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "provider-a",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "my-openai",
                FakeOpenAICompatibleProvider { alias: "openai" },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::ChatCompletions,
                &["provider-a".to_string(), "my-openai".to_string()],
            )
            .expect("routes resolve");
        let fallback_route = routes
            .iter()
            .find(|route| route.provider_alias() == "my-openai")
            .expect("fallback route exists");
        assert_eq!(fallback_route.model(), fallback_model);

        let body = Bytes::from_static(
            br#"{"model":"gpt-4o","messages":[{"role":"user","content":"Ping"}]}"#,
        );
        let (request, _) = router
            .create_request(body, ProviderFormat::ChatCompletions, fallback_route, false)
            .await
            .expect("request prepares");
        let payload: Value = serde_json::from_slice(&request.inner.payload).expect("json");

        assert_eq!(
            payload.get("model").and_then(Value::as_str),
            Some(fallback_model)
        );
    }

    #[test]
    fn fallback_provider_routes_do_not_match_openai_default_alias_to_compatible_provider() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        let mut spec = openai_spec(model, ModelFlavor::Chat);
        spec.available_providers = vec!["OPENAI_API_KEY".into()];
        catalog.insert(model.into(), spec);
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .add_provider(
                "cerebras",
                FakeOpenAICompatibleProvider { alias: "cerebras" },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let err = match explicit_route_aliases(
            &router,
            model,
            ProviderFormat::ChatCompletions,
            &["cerebras"],
        ) {
            Ok(_) => panic!("OpenAI-compatible provider should not satisfy OpenAI default alias"),
            Err(err) => err,
        };

        assert!(matches!(
            err,
            Error::NoProvider(ProviderFormat::ChatCompletions)
        ));
    }

    #[test]
    fn failover_routes_match_named_secrets_by_concrete_provider_id() {
        let model = "claude-sonnet-4-6";
        let vertex_model = "publishers/anthropic/models/claude-sonnet-4-6";
        let catalog = ModelCatalog::from_json_str(
            r#"{
  "claude-sonnet-4-6": {
    "format": "anthropic",
    "flavor": "chat",
    "available_providers": ["ANTHROPIC_API_KEY"],
    "fallback_models": ["publishers/anthropic/models/claude-sonnet-4-6"]
  },
  "publishers/anthropic/models/claude-sonnet-4-6": {
    "format": "anthropic",
    "flavor": "chat",
    "available_providers": ["GOOGLE_DEFAULT_CREDENTIALS"]
  }
}"#,
        )
        .expect("catalog parses");
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "my-anthropic",
                FakeProvider {
                    name: "anthropic",
                    formats: vec![ProviderFormat::Anthropic],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "my-vertex",
                FakeProvider {
                    name: "vertex",
                    formats: vec![ProviderFormat::VertexAnthropic],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::ChatCompletions,
                &["my-anthropic".to_string(), "my-vertex".to_string()],
            )
            .expect("routes resolve");
        let route_info: Vec<(&str, &str)> = routes
            .iter()
            .map(|route| (route.provider_alias(), route.model()))
            .collect();

        assert_eq!(
            route_info,
            vec![("my-anthropic", model), ("my-vertex", vertex_model),]
        );
    }

    #[test]
    fn failover_routes_match_named_secrets_when_equivalents_omit_available_providers() {
        let model = "claude-sonnet-4-6";
        let vertex_model = "publishers/anthropic/models/claude-sonnet-4-6";
        let catalog = ModelCatalog::from_json_str(
            r#"{
  "claude-sonnet-4-6": {
    "format": "anthropic",
    "flavor": "chat",
    "fallback_models": ["publishers/anthropic/models/claude-sonnet-4-6"]
  },
  "publishers/anthropic/models/claude-sonnet-4-6": {
    "format": "anthropic",
    "flavor": "chat"
  }
}"#,
        )
        .expect("catalog parses");
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "my-anthropic",
                FakeProvider {
                    name: "anthropic",
                    formats: vec![ProviderFormat::Anthropic],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "my-vertex",
                FakeProvider {
                    name: "vertex",
                    formats: vec![ProviderFormat::VertexAnthropic],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::ChatCompletions,
                &["my-anthropic".to_string(), "my-vertex".to_string()],
            )
            .expect("routes resolve");
        let route_info: Vec<(&str, &str)> = routes
            .iter()
            .map(|route| (route.provider_alias(), route.model()))
            .collect();

        assert_eq!(
            route_info,
            vec![("my-anthropic", model), ("my-vertex", vertex_model),]
        );
    }

    #[test]
    fn fallback_provider_routes_do_not_use_format_default_for_ineligible_alias() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), openai_spec(model, ModelFlavor::Chat));
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "custom",
                FakeProvider {
                    name: "custom",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        let err = match explicit_route_aliases(
            &router,
            model,
            ProviderFormat::ChatCompletions,
            &["custom"],
        ) {
            Ok(_) => panic!("ineligible fallback alias should not use format-default provider"),
            Err(err) => err,
        };

        assert!(matches!(
            err,
            Error::NoProvider(ProviderFormat::ChatCompletions)
        ));
    }

    #[test]
    fn resolve_providers_falls_back_to_format_slot_when_alias_not_registered() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "other_gpt",
                FakeProvider {
                    name: "other_gpt",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(model, ProviderFormat::ChatCompletions, &[])
            .expect("resolves");
        assert!(
            !routes.is_empty(),
            "at least one route (unregistered openai falls back to format slot azure)"
        );
        assert_eq!(
            resolved_aliases(&router, model, ProviderFormat::ChatCompletions).unwrap(),
            vec!["other_gpt".to_string()],
            "resolving providers returns only registered aliases from available_providers"
        );
    }

    #[test]
    fn format_fallback_does_not_use_a_retired_provider() {
        // A custom-named OpenAI provider reached through format fallback is
        // rejected when the catalog retires OpenAI by flag or by a past date.
        for openai_metadata in [
            serde_json::json!({"retired": true}),
            serde_json::json!({"retirement_date": "2024-01-01"}),
        ] {
            let catalog = ModelCatalog::from_json_str(
                &serde_json::json!({
                    "model": {
                        "format": "openai", "flavor": "chat",
                        "available_providers": ["openai", "azure"],
                        "providers": {"openai": openai_metadata}
                    }
                })
                .to_string(),
            )
            .unwrap();
            let router = Router::builder()
                .with_catalog(Arc::new(catalog))
                .add_provider(
                    "custom-openai",
                    FakeProvider {
                        name: "openai",
                        formats: vec![ProviderFormat::ChatCompletions],
                    },
                    dummy_auth(),
                    vec![ProviderFormat::ChatCompletions],
                )
                .build()
                .unwrap();

            assert!(
                matches!(
                    router.resolve_provider_routes("model", ProviderFormat::ChatCompletions, &[]),
                    Err(Error::NoProvider(ProviderFormat::ChatCompletions))
                ),
                "{openai_metadata}"
            );
        }
    }

    #[test]
    fn fallback_alias_resolves_custom_named_openai_provider() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "OpenAI",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        let aliases = explicit_route_aliases(
            &router,
            model,
            ProviderFormat::ChatCompletions,
            &["OPENAI_API_KEY"],
        )
        .expect("fallback alias resolves");

        assert_eq!(aliases, vec!["OpenAI".to_string()]);
    }

    #[test]
    fn fallback_alias_rejects_ambiguous_custom_named_openai_providers() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "openai-us",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "openai-eu",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let err = explicit_route_aliases(
            &router,
            model,
            ProviderFormat::ChatCompletions,
            &["OPENAI_API_KEY"],
        )
        .expect_err("ambiguous fallback alias is rejected");

        assert!(matches!(
            err,
            Error::NoProvider(ProviderFormat::ChatCompletions)
        ));
        assert_eq!(
            explicit_route_aliases(
                &router,
                model,
                ProviderFormat::ChatCompletions,
                &["openai-us"],
            )
            .expect("explicit fallback alias resolves"),
            vec!["openai-us".to_string()]
        );
    }

    #[test]
    fn fallback_alias_resolution_skips_missing_without_format_fallback() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "other_gpt",
                FakeProvider {
                    name: "other_gpt",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        let err = match router.resolve_provider_routes(
            model,
            ProviderFormat::ChatCompletions,
            &["missing".to_string()],
        ) {
            Ok(_) => panic!("missing fallback aliases should not use format-default provider"),
            Err(err) => err,
        };

        assert!(matches!(
            err,
            Error::NoProvider(ProviderFormat::ChatCompletions)
        ));
    }

    #[test]
    fn fallback_alias_resolution_preserves_requested_order_and_skips_missing() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            openai_spec_with_available_providers(model, ModelFlavor::Chat),
        );
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "azure",
                FakeProvider {
                    name: "azure",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "openai",
                FakeProvider {
                    name: "openai",
                    formats: vec![ProviderFormat::ChatCompletions],
                },
                dummy_auth(),
                vec![ProviderFormat::ChatCompletions],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::ChatCompletions,
                &[
                    "azure".to_string(),
                    "missing".to_string(),
                    "openai".to_string(),
                ],
            )
            .expect("alias route resolution succeeds");
        let aliases: Vec<&str> = routes.iter().map(|route| route.provider_alias()).collect();

        assert_eq!(aliases, vec!["openai", "azure"]);
    }

    #[test]
    fn failover_routes_use_equivalent_provider_native_vertex_model() {
        let model = "claude-sonnet-4-6";
        let vertex_model = "publishers/anthropic/models/claude-sonnet-4-6";
        let catalog = ModelCatalog::from_json_str(
            r#"{
  "claude-sonnet-4-6": {
    "format": "anthropic",
    "flavor": "chat",
    "available_providers": ["anthropic"],
    "fallback_models": ["publishers/anthropic/models/claude-sonnet-4-6"]
  },
  "publishers/anthropic/models/claude-sonnet-4-6": {
    "format": "anthropic",
    "flavor": "chat"
  }
}"#,
        )
        .expect("catalog parses");
        let catalog = catalog.map_specs(|_, spec| {
            let mut spec = spec.clone();
            spec.available_providers = spec
                .available_providers
                .iter()
                .map(|provider| {
                    if provider == "anthropic" {
                        "ANTHROPIC_API_KEY".to_string()
                    } else {
                        provider.clone()
                    }
                })
                .collect();
            spec
        });
        let router = Router::builder()
            .with_catalog(Arc::new(catalog))
            .add_provider(
                "ANTHROPIC_API_KEY",
                FakeProvider {
                    name: "anthropic",
                    formats: vec![ProviderFormat::Anthropic],
                },
                dummy_auth(),
                vec![],
            )
            .add_provider(
                "GOOGLE_DEFAULT_CREDENTIALS",
                FakeProvider {
                    name: "vertex",
                    formats: vec![ProviderFormat::VertexAnthropic],
                },
                dummy_auth(),
                vec![],
            )
            .build()
            .expect("router builds");

        let routes = router
            .resolve_provider_routes(
                model,
                ProviderFormat::ChatCompletions,
                &[
                    "ANTHROPIC_API_KEY".to_string(),
                    "GOOGLE_DEFAULT_CREDENTIALS".to_string(),
                ],
            )
            .expect("failover routes resolve");
        let route_info: Vec<(&str, &str)> = routes
            .iter()
            .map(|route| (route.provider_alias(), route.model()))
            .collect();

        assert_eq!(
            route_info,
            vec![
                ("ANTHROPIC_API_KEY", model),
                ("GOOGLE_DEFAULT_CREDENTIALS", vertex_model),
            ]
        );
    }
}
