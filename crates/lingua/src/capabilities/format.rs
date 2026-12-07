/*!
Provider format enum - the authoritative source of truth for provider formats.

This enum represents the different LLM provider API formats that lingua can handle.
*/

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Represents the API format/protocol used by an LLM provider.
///
/// This enum is the single source of truth for provider formats across the ecosystem.
/// When adding a new provider format:
/// 1. Add a variant here
/// 2. Update detection heuristics in `processing/detect.rs`
/// 3. Add conversion logic in `providers/<name>/convert.rs` if needed
///
/// Use capability methods when you do not need to distinguish individual
/// formats. Matches outside this crate must handle future variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default, TS)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ProviderFormat {
    /// OpenAI Chat Completions API format (also used by OpenAI-compatible providers)
    #[serde(rename = "openai", alias = "chat-completions")]
    ChatCompletions,
    /// Anthropic Messages API format
    Anthropic,
    /// Google AI / Gemini GenerateContent API format
    Google,
    /// Mistral AI API format (similar to OpenAI with some differences)
    Mistral,
    /// AWS Bedrock Converse API format
    Converse,
    /// OpenAI Responses API format (for reasoning models like o1-pro, o3)
    Responses,
    /// OpenAI Decisions API format (typed predicate, choice, and score answers)
    Decisions,
    /// Google Gemini Decisions API format
    #[serde(rename = "google-decisions")]
    GoogleDecisions,
    /// TypeSafe System One API format (decision models such as Jev)
    #[serde(rename = "typesafe")]
    TypeSafe,
    /// Internal-only format for Bedrock Anthropic invoke envelope handling.
    #[serde(skip_serializing, skip_deserializing)]
    #[ts(skip)]
    BedrockAnthropic,
    /// Internal-only format for Vertex AI Anthropic rawPredict envelope handling.
    #[serde(skip_serializing, skip_deserializing)]
    #[ts(skip)]
    VertexAnthropic,
    /// Unknown or undetectable format
    #[default]
    #[serde(other)]
    Unknown,
}

impl ProviderFormat {
    pub(crate) fn is_anthropic(&self) -> bool {
        matches!(
            self,
            Self::Anthropic | Self::BedrockAnthropic | Self::VertexAnthropic
        )
    }

    /// Returns true if this format is a known, supported format.
    pub fn is_known(&self) -> bool {
        !matches!(self, ProviderFormat::Unknown)
    }

    /// Returns true for decision APIs, which answer typed questions instead of
    /// exchanging chat messages.
    pub fn is_decision(&self) -> bool {
        matches!(
            self,
            ProviderFormat::Decisions | ProviderFormat::TypeSafe | ProviderFormat::GoogleDecisions
        )
    }

    /// Returns true if streamed tool signatures can occur without reasoning content.
    pub fn supports_tool_signatures_without_reasoning(&self) -> bool {
        match self {
            Self::ChatCompletions | Self::Google => true,
            Self::Anthropic
            | Self::BedrockAnthropic
            | Self::VertexAnthropic
            | Self::Mistral
            | Self::Converse
            | Self::Responses
            | Self::Decisions
            | Self::GoogleDecisions
            | Self::TypeSafe
            | Self::Unknown => false,
        }
    }

    /// Returns the primary input field in the request body.
    pub fn request_input_field(&self) -> &'static str {
        match self {
            Self::Responses | Self::Decisions | Self::GoogleDecisions => "input",
            Self::TypeSafe => "state",
            Self::Google => "contents",
            Self::ChatCompletions
            | Self::Anthropic
            | Self::Mistral
            | Self::Converse
            | Self::BedrockAnthropic
            | Self::VertexAnthropic
            | Self::Unknown => "messages",
        }
    }

    /// Returns the primary output field in the response body.
    pub fn response_output_field(&self) -> &'static str {
        match self {
            Self::ChatCompletions | Self::Mistral | Self::Unknown => "choices",
            Self::Anthropic | Self::BedrockAnthropic | Self::VertexAnthropic => "content",
            Self::Google => "candidates",
            Self::Converse | Self::Responses => "output",
            Self::Decisions | Self::GoogleDecisions | Self::TypeSafe => "answers",
        }
    }
}

impl std::fmt::Display for ProviderFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ProviderFormat::ChatCompletions => "openai",
            ProviderFormat::Anthropic => "anthropic",
            ProviderFormat::Google => "google",
            ProviderFormat::Mistral => "mistral",
            ProviderFormat::Converse => "converse",
            ProviderFormat::Responses => "responses",
            ProviderFormat::Decisions => "decisions",
            ProviderFormat::TypeSafe => "typesafe",
            ProviderFormat::GoogleDecisions => "google-decisions",
            ProviderFormat::BedrockAnthropic => "bedrock_anthropic",
            ProviderFormat::VertexAnthropic => "vertex_anthropic",
            ProviderFormat::Unknown => "unknown",
        };
        write!(f, "{}", s)
    }
}

impl std::str::FromStr for ProviderFormat {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "openai" | "chat-completions" => Ok(ProviderFormat::ChatCompletions),
            "anthropic" => Ok(ProviderFormat::Anthropic),
            "google" => Ok(ProviderFormat::Google),
            "mistral" => Ok(ProviderFormat::Mistral),
            "converse" | "bedrock" => Ok(ProviderFormat::Converse),
            "responses" => Ok(ProviderFormat::Responses),
            "decisions" => Ok(ProviderFormat::Decisions),
            "typesafe" => Ok(ProviderFormat::TypeSafe),
            "google-decisions" => Ok(ProviderFormat::GoogleDecisions),
            _ => Err(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_str() {
        assert_eq!(
            "openai".parse::<ProviderFormat>().unwrap(),
            ProviderFormat::ChatCompletions
        );
        assert_eq!(
            "chat-completions".parse::<ProviderFormat>().unwrap(),
            ProviderFormat::ChatCompletions
        );
        assert_eq!(
            "ANTHROPIC".parse::<ProviderFormat>().unwrap(),
            ProviderFormat::Anthropic
        );
        assert_eq!(
            "bedrock".parse::<ProviderFormat>().unwrap(),
            ProviderFormat::Converse
        );
        assert_eq!(
            "decisions".parse::<ProviderFormat>().unwrap(),
            ProviderFormat::Decisions
        );
        assert_eq!(
            "TypeSafe".parse::<ProviderFormat>().unwrap(),
            ProviderFormat::TypeSafe
        );
        assert_eq!(
            "unknown_format"
                .parse::<ProviderFormat>()
                .unwrap_or_default(),
            ProviderFormat::Unknown
        );
    }
}
