use std::collections::HashMap;
use std::sync::Arc;

use crate::catalog::{CatalogResolver, ModelCatalog, ModelSpec, OverlayModelCatalog};
use crate::error::{Error, Result};
use lingua::ProviderFormat;

pub type ResolvedModel = (Arc<ModelSpec>, ProviderFormat, Vec<String>);

#[derive(Debug, Clone)]
pub struct ModelResolver {
    catalog: CatalogResolver,
    aliases: HashMap<String, String>,
}

impl ModelResolver {
    pub fn new(catalog: Arc<ModelCatalog>) -> Self {
        Self {
            catalog: catalog.into(),
            aliases: HashMap::new(),
        }
    }

    pub fn with_overlay(base: Arc<ModelCatalog>, custom: ModelCatalog) -> Self {
        Self {
            catalog: CatalogResolver::Overlay(Box::new(OverlayModelCatalog::new(base, custom))),
            aliases: HashMap::new(),
        }
    }

    pub fn with_aliases(mut self, aliases: HashMap<String, String>) -> Self {
        self.aliases = aliases;
        self
    }

    pub fn catalog(&self) -> Arc<ModelCatalog> {
        self.catalog.base_catalog()
    }

    pub fn resolve(&self, model: &str) -> Result<ResolvedModel> {
        self.resolve_one(model)
    }

    pub fn resolve_all_equivalent_model_routes(&self, model: &str) -> Result<Vec<ResolvedModel>> {
        let mut resolved = vec![self.resolve(model)?];
        for model_name in self.catalog.fallback_models(model) {
            if model_name == model {
                continue;
            }
            match self.resolve_one(&model_name) {
                Ok(route) => resolved.push(route),
                Err(Error::NoProvider(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(resolved)
    }

    fn resolve_one(&self, model: &str) -> Result<ResolvedModel> {
        let spec = self
            .catalog
            .get(model)
            .ok_or_else(|| Error::UnknownModel(model.to_string()))?;
        let format = if spec.format == ProviderFormat::Anthropic
            && lingua::is_bedrock_anthropic_model(model)
        {
            ProviderFormat::BedrockAnthropic
        } else if spec.format == ProviderFormat::Anthropic
            && lingua::is_vertex_anthropic_model(model)
        {
            ProviderFormat::VertexAnthropic
        } else if lingua::is_vertex_google_model(model) {
            // Force Google format regardless of what the spec says.
            ProviderFormat::Google
        } else if is_gemini_api_model(model) && spec.available_providers.is_empty() {
            ProviderFormat::Google
        } else {
            spec.format
        };
        let alias = if let Some(alias) = self.aliases.get(model) {
            alias.clone()
        } else if !spec.available_providers.is_empty() {
            let listed_providers: Vec<String> =
                spec.serving_providers().map(str::to_owned).collect();
            if listed_providers.is_empty() {
                return Err(Error::NoProvider(format));
            }
            return Ok((spec, format, listed_providers));
        } else if spec.retired == Some(true)
            || spec.providers.as_ref().is_some_and(|providers| {
                !providers.is_empty()
                    && providers
                        .keys()
                        .all(|provider| spec.is_provider_retired(provider))
            })
        {
            return Err(Error::NoProvider(format));
        } else if lingua::is_vertex_model(model) {
            "vertex".to_string()
        } else if is_gemini_api_model(model) {
            "google".to_string()
        } else {
            format_identifier(format)?
        };
        if spec.is_provider_retired(&alias) {
            return Err(Error::NoProvider(format));
        }
        Ok((spec, format, vec![alias]))
    }
}

pub(crate) fn is_gemini_api_model(model: &str) -> bool {
    !lingua::is_vertex_model(model)
        && (model.starts_with("gemini-") || model.starts_with("models/gemini-"))
}

fn format_identifier(format: ProviderFormat) -> Result<String> {
    let identifier = match format {
        ProviderFormat::ChatCompletions | ProviderFormat::Responses | ProviderFormat::Decisions => {
            "openai"
        }
        ProviderFormat::Anthropic => "anthropic",
        ProviderFormat::BedrockAnthropic | ProviderFormat::Converse => "bedrock",
        ProviderFormat::VertexAnthropic => "vertex",
        ProviderFormat::Google | ProviderFormat::GoogleDecisions => "google",
        ProviderFormat::Mistral => "mistral",
        ProviderFormat::TypeSafe => "typesafe",
        ProviderFormat::Unknown => "unknown",
        _ => return Err(Error::NoProvider(format)),
    };
    Ok(identifier.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ModelCatalog, ModelFlavor, ModelSpec};
    use crate::error::Error;
    use lingua::ProviderFormat;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn spec(model: &str, format: ProviderFormat) -> ModelSpec {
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

    fn spec_with_available_providers(
        model: &str,
        format: ProviderFormat,
        providers: Vec<String>,
    ) -> ModelSpec {
        let mut s = spec(model, format);
        s.available_providers = providers;
        s
    }

    #[test]
    fn resolve_returns_default_alias() {
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            "model".into(),
            spec("model", ProviderFormat::ChatCompletions),
        );
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve("model").expect("resolves");
        assert_eq!(format, ProviderFormat::ChatCompletions);
        assert_eq!(aliases, vec!["openai".to_string()]);
    }

    #[test]
    fn resolve_uses_custom_alias() {
        let mut catalog = ModelCatalog::empty();
        catalog.insert("model".into(), spec("model", ProviderFormat::Anthropic));
        let resolver = ModelResolver::new(Arc::new(catalog))
            .with_aliases(HashMap::from([("model".into(), "custom".into())]));

        let (_, format, aliases) = resolver.resolve("model").expect("resolves");
        assert_eq!(format, ProviderFormat::Anthropic);
        assert_eq!(aliases, vec!["custom".to_string()]);
    }

    #[test]
    fn resolve_overlay_custom_model_before_base_catalog() {
        let mut base = ModelCatalog::empty();
        base.insert(
            "model".into(),
            spec("base-model", ProviderFormat::Anthropic),
        );
        let mut custom = ModelCatalog::empty();
        custom.insert(
            "model".into(),
            spec_with_available_providers(
                "custom-model",
                ProviderFormat::ChatCompletions,
                vec!["custom-provider".into()],
            ),
        );
        let resolver = ModelResolver::with_overlay(Arc::new(base), custom);

        let (spec, format, aliases) = resolver.resolve("model").expect("resolves");
        assert_eq!(spec.model, "custom-model");
        assert_eq!(format, ProviderFormat::ChatCompletions);
        assert_eq!(aliases, vec!["custom-provider".to_string()]);
    }

    #[test]
    fn resolve_overlay_falls_back_to_base_catalog() {
        let mut base = ModelCatalog::empty();
        base.insert(
            "base-model".into(),
            spec("base-model", ProviderFormat::Anthropic),
        );
        let mut custom = ModelCatalog::empty();
        custom.insert(
            "custom-model".into(),
            spec("custom-model", ProviderFormat::ChatCompletions),
        );
        let resolver = ModelResolver::with_overlay(Arc::new(base), custom);

        let (spec, format, aliases) = resolver.resolve("base-model").expect("resolves");
        assert_eq!(spec.model, "base-model");
        assert_eq!(format, ProviderFormat::Anthropic);
        assert_eq!(aliases, vec!["anthropic".to_string()]);
    }

    #[test]
    fn resolve_unknown_model_errors() {
        let resolver = ModelResolver::new(Arc::new(ModelCatalog::empty()));
        let err = resolver.resolve("missing").expect_err("unknown model");
        assert!(matches!(err, Error::UnknownModel(name) if name == "missing"));
    }

    #[test]
    fn resolve_bedrock_anthropic_routes_to_bedrock() {
        let model = "us.anthropic.claude-haiku-4-5-20251001-v1:0";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::Anthropic));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::BedrockAnthropic);
        assert_eq!(aliases, vec!["bedrock".to_string()]);
    }

    #[test]
    fn resolve_non_bedrock_anthropic_stays_anthropic() {
        let model = "claude-sonnet-4-20250514";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::Anthropic));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::Anthropic);
        assert_eq!(aliases, vec!["anthropic".to_string()]);
    }

    #[test]
    fn resolve_vertex_model_routes_to_vertex() {
        let model = "publishers/google/models/gemini-pro";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::Google));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::Google);
        assert_eq!(aliases, vec!["vertex".to_string()]);
    }

    #[test]
    fn resolve_non_vertex_google_routes_to_google_chat_completions() {
        let model = "gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::Google));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::Google);
        assert_eq!(aliases, vec!["google".to_string()]);
    }

    #[test]
    fn resolve_models_prefixed_gemini_routes_to_google_native_format() {
        let model = "models/gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::Google));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::Google);
        assert_eq!(aliases, vec!["google".to_string()]);
    }

    #[test]
    fn resolve_gemini_chat_completions_catalog_model_routes_to_google() {
        let model = "gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::ChatCompletions));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::Google);
        assert_eq!(aliases, vec!["google".to_string()]);
    }

    #[test]
    fn resolve_explicit_gemini_chat_completions_catalog_model_preserves_catalog_format() {
        let model = "gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            spec_with_available_providers(
                model,
                ProviderFormat::ChatCompletions,
                vec!["google".into()],
            ),
        );
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::ChatCompletions);
        assert_eq!(aliases, vec!["google".to_string()]);
    }

    #[test]
    fn resolve_vertex_anthropic_model_routes_to_vertex() {
        let model = "publishers/anthropic/models/claude-haiku-4-5";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::Anthropic));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::VertexAnthropic);
        assert_eq!(aliases, vec!["vertex".to_string()]);
    }

    #[test]
    fn resolve_vertex_google_model_with_openai_format_forces_google() {
        let model = "publishers/google/models/gemini-2.5-flash";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(model.into(), spec(model, ProviderFormat::ChatCompletions));
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::Google);
        assert_eq!(aliases, vec!["vertex".to_string()]);
    }

    #[test]
    fn resolve_vertex_google_custom_model_with_openai_format_forces_google() {
        let model = "publishers/google/models/gemini-3.1-flash-lite-preview";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            spec_with_available_providers(
                model,
                ProviderFormat::ChatCompletions,
                vec!["custom-vertex".to_string()],
            ),
        );
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::Google);
        assert_eq!(aliases, vec!["custom-vertex".to_string()]);
    }

    #[test]
    fn resolve_returns_available_providers_when_no_alias() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            spec_with_available_providers(
                model,
                ProviderFormat::ChatCompletions,
                vec!["openai".to_string(), "azure".to_string()],
            ),
        );
        let resolver = ModelResolver::new(Arc::new(catalog));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::ChatCompletions);
        assert_eq!(aliases, vec!["openai".to_string(), "azure".to_string()]);
    }

    #[test]
    fn resolve_filters_retired_providers_without_inferring_a_default() {
        let catalog = ModelCatalog::from_json_str(
            r#"{
                "mixed": {
                    "format": "openai", "flavor": "chat",
                    "available_providers": ["OPENAI_API_KEY", "azure"],
                    "providers": {"openai": {"retired": true}, "azure": {"retired": false}},
                    "fallback_models": ["retired"]
                },
                "retired": {
                    "format": "openai", "flavor": "chat",
                    "available_providers": ["openai"],
                    "providers": {"openai": {"retired": true}}
                },
                "legacy": {"format": "openai", "flavor": "chat"}
            }"#,
        )
        .unwrap();
        let resolver = ModelResolver::new(Arc::new(catalog));

        let routes = resolver
            .resolve_all_equivalent_model_routes("mixed")
            .unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].2, ["azure"]);
        assert!(matches!(
            resolver.resolve("retired"),
            Err(Error::NoProvider(ProviderFormat::ChatCompletions))
        ));
        assert_eq!(resolver.resolve("legacy").unwrap().2, ["openai"]);
    }

    #[test]
    fn resolve_does_not_infer_a_default_for_retired_models_with_no_available_providers() {
        let catalog = ModelCatalog::from_json_str(
            r#"{
                "model-retired": {
                    "format": "openai", "flavor": "chat",
                    "available_providers": [], "retired": true
                },
                "providers-retired": {
                    "format": "openai", "flavor": "chat",
                    "available_providers": [],
                    "providers": {
                        "openrouter": {"retired": true},
                        "azure": {"retirement_date": "2000-01-01"}
                    }
                },
                "empty-provider-history": {
                    "format": "openai", "flavor": "chat",
                    "available_providers": [], "retired": false, "providers": {}
                },
                "mixed-provider-history": {
                    "format": "openai", "flavor": "chat",
                    "available_providers": [],
                    "providers": {
                        "openrouter": {"retired": true},
                        "azure": {"retired": false}
                    }
                }
            }"#,
        )
        .unwrap();
        let resolver = ModelResolver::new(Arc::new(catalog));

        for model in ["model-retired", "providers-retired"] {
            assert!(matches!(
                resolver.resolve(model),
                Err(Error::NoProvider(ProviderFormat::ChatCompletions))
            ));
        }
        for model in ["empty-provider-history", "mixed-provider-history"] {
            assert_eq!(resolver.resolve(model).unwrap().2, ["openai"]);
        }
    }

    #[test]
    fn resolve_custom_alias_overrides_available_providers() {
        let model = "gpt-4o";
        let mut catalog = ModelCatalog::empty();
        catalog.insert(
            model.into(),
            spec_with_available_providers(
                model,
                ProviderFormat::ChatCompletions,
                vec!["openai".to_string(), "azure".to_string()],
            ),
        );
        let resolver = ModelResolver::new(Arc::new(catalog))
            .with_aliases(HashMap::from([(model.into(), "custom".into())]));

        let (_, format, aliases) = resolver.resolve(model).expect("resolves");
        assert_eq!(format, ProviderFormat::ChatCompletions);
        assert_eq!(aliases, vec!["custom".to_string()]);
    }

    #[test]
    fn resolve_custom_alias_overrides_all_retired_catalog_providers() {
        let catalog = Arc::new(
            ModelCatalog::from_json_str(
                r#"{
                    "model": {
                        "format": "openai", "flavor": "chat",
                        "available_providers": ["openai"],
                        "providers": {"openai": {"retired": true}}
                    }
                }"#,
            )
            .unwrap(),
        );

        let resolver = ModelResolver::new(catalog.clone())
            .with_aliases(HashMap::from([("model".into(), "custom".into())]));
        assert_eq!(resolver.resolve("model").unwrap().2, ["custom"]);

        let resolver = ModelResolver::new(catalog)
            .with_aliases(HashMap::from([("model".into(), "OPENAI_API_KEY".into())]));
        assert!(matches!(
            resolver.resolve("model"),
            Err(Error::NoProvider(ProviderFormat::ChatCompletions))
        ));
    }
}
