use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub models: HashMap<String, ModelSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSpec {
    pub lab: String,
    pub display_name: String,
    pub description: Option<String>,
    pub flavor: ModelFlavor,
    pub canonical_request_schema: Option<SchemaReference>,
    pub canonical_response_schema: Option<SchemaReference>,
    pub providers: HashMap<String, ProviderSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSpec {
    pub model_id: String,
    pub input_schema: Option<SchemaReference>,
    pub output_schema: Option<SchemaReference>,
    pub capabilities: Option<Capabilities>,
    pub limits: Option<Limits>,
    pub pricing: Option<Vec<PricingRate>>,
    pub availability: Option<Availability>,
    pub ui: Option<UiMappings>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaReference {
    #[serde(rename = "$ref")]
    pub reference: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFlavor {
    Chat,
    Completion,
    Embedding,
    Realtime,
    Live,
    Responses,
    #[serde(alias = "evaluation")]
    Decisions,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Capabilities {
    pub multimodal: Option<bool>,
    pub reasoning: Option<bool>,
    pub supports_streaming: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Limits {
    pub max_input_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Availability {
    pub deprecation_date: Option<String>,
    pub retirement_date: Option<String>,
    pub retired: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PricingRate {
    pub input_cost_per_mil_tokens: Option<f64>,
    pub output_cost_per_mil_tokens: Option<f64>,
    pub input_cache_read_cost_per_mil_tokens: Option<f64>,
    pub input_cache_write_cost_per_mil_tokens: Option<f64>,
    pub input_cache_write_5m_cost_per_mil_tokens: Option<f64>,
    pub input_cache_write_1h_cost_per_mil_tokens: Option<f64>,
    pub endpoints: Option<Vec<String>>,
    pub supported_regions: Option<Vec<String>>,
    pub deployment_type: Option<String>,
    pub model_version: Option<String>,
    pub min_input_tokens: Option<u32>,
    pub max_input_tokens: Option<u32>,
    pub valid_from: Option<String>,
    pub valid_until: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UiMappings {
    #[serde(default)]
    pub input: Vec<UiBinding>,
    #[serde(default)]
    pub params: Vec<UiBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiBinding {
    pub path: Vec<String>,
    pub component: UiComponent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiComponent {
    #[serde(rename = "type")]
    pub kind: String,
}
