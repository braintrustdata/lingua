// Generated Anthropic types using quicktype
// Essential types for Elmir Anthropic integration
#![allow(non_camel_case_types)]
#![allow(clippy::large_enum_variant)]
#![allow(clippy::doc_lazy_continuation)]

// Example code that deserializes and serializes the model.
// extern crate serde;
// #[macro_use]
// extern crate serde_derive;
// extern crate serde_json;
//
// use generated_module::anthropic_schemas;
//
// fn main() {
//     let json = r#"{"answer": 42}"#;
//     let model: anthropic_schemas = serde_json::from_str(&json).unwrap();
// }

use crate::serde_json;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct AnthropicSchemas {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<CreateMessageParams>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<Message>,
}

/// The parameters of a request for the next message in a conversation.
///
/// See the [Messages API
/// guide](https://platform.claude.com/docs/en/build-with-claude/working-with-messages#basic-request-and-response)
/// to learn more about requests and responses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CreateMessageParams {
    /// Top-level cache control automatically applies a cache_control marker to the last
    /// cacheable block in the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlEphemeral>,
    /// Container identifier for reuse across requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerUnion>,
    /// Request-level diagnostics. Supply `previous_message_id` to have the response include
    /// `diagnostics.cache_miss_reason` explaining any prompt-cache divergence from that prior
    /// request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<DiagnosticsParam>,
    /// Specifies the geographic region for inference processing. If not specified, the
    /// workspace's `default_inference_geo` is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_geo: Option<String>,
    /// The maximum number of tokens to generate before stopping.
    ///
    /// Note that our models may stop _before_ reaching this maximum. The limit applies to each
    /// call to the requested model. A request that uses server tools can call the model more
    /// than once, so `usage.output_tokens` can exceed `max_tokens`.
    ///
    /// Set to `0` to populate the [prompt
    /// cache](https://platform.claude.com/docs/en/build-with-claude/prompt-caching#pre-warming-the-cache)
    /// without generating a response.
    ///
    /// Different models have different maximum values for this parameter.  See
    /// [models](https://platform.claude.com/docs/en/about-claude/models/overview) for details.
    pub max_tokens: i64,
    /// Input messages.
    ///
    /// Our models are trained to operate on alternating `user` and `assistant` conversational
    /// turns. When creating a new `Message`, you specify the prior conversational turns with the
    /// `messages` parameter, and the model then generates the next `Message` in the
    /// conversation. Consecutive `user` or `assistant` turns in your request will be combined
    /// into a single turn.
    ///
    /// Each input message must be an object with a `role` and `content`. You can specify a
    /// single `user`-role message, or you can include multiple `user` and `assistant` messages.
    ///
    /// If the final message uses the `assistant` role, the response content will continue
    /// immediately from the content in that message. This can be used to constrain part of the
    /// model's response. This is called prefill. On models that don't support prefill, creating
    /// a message that ends with a partial `assistant` response returns a 400 error. See [Prefill
    /// not supported](https://platform.claude.com/docs/en/api/errors#prefill-not-supported).
    ///
    /// Example with a single `user` message:
    ///
    /// ```json
    /// [{"role": "user", "content": "Hello, Claude"}]
    /// ```
    ///
    /// Example with multiple conversational turns:
    ///
    /// ```json
    /// [
    /// {"role": "user", "content": "Hello there."},
    /// {"role": "assistant", "content": "Hi, I'm Claude. How can I help you?"},
    /// {"role": "user", "content": "Can you explain LLMs in plain English?"},
    /// ]
    /// ```
    ///
    /// Example with a partially-filled response from Claude, for models that support prefill:
    ///
    /// ```json
    /// [
    /// {"role": "user", "content": "What's the Greek name for Sun? (A) Sol (B) Helios (C)
    /// Sun"},
    /// {"role": "assistant", "content": "The best answer is ("},
    /// ]
    /// ```
    ///
    /// Each input message `content` may be either a single `string` or an array of content
    /// blocks, where each block has a specific `type`. Using a `string` for `content` is
    /// shorthand for an array of one content block of type `"text"`. The following input
    /// messages are equivalent:
    ///
    /// ```json
    /// {"role": "user", "content": "Hello, Claude"}
    /// ```
    ///
    /// ```json
    /// {"role": "user", "content": [{"type": "text", "text": "Hello, Claude"}]}
    /// ```
    ///
    /// See [input
    /// examples](https://platform.claude.com/docs/en/build-with-claude/working-with-messages).
    ///
    /// Note that if you want to include a [system
    /// prompt](https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices#give-claude-a-role),
    /// you can use the top-level `system` parameter.
    ///
    /// There is a limit of 100,000 messages in a single request.
    pub messages: Vec<InputMessage>,
    /// An object describing metadata about the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub model: String,
    /// Configuration options for the model's output, such as the output format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<OutputConfig>,
    /// Determines whether to use priority capacity (if available) or standard capacity for this
    /// request.
    ///
    /// Anthropic offers different levels of service for your API requests. See
    /// [service-tiers](https://platform.claude.com/docs/en/api/service-tiers) for details.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTierEnum>,
    /// The inference speed mode for this request. `"fast"` enables high output-tokens-per-second
    /// inference.
    ///
    /// Some models require the `fast-mode-2026-02-01` beta header when `speed` is `"fast"`. See
    /// [fast mode](https://platform.claude.com/docs/en/build-with-claude/fast-mode) for which
    /// models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<Speed>,
    /// Custom text sequences that will cause the model to stop generating.
    ///
    /// Our models will normally stop when they have naturally completed their turn, which will
    /// result in a response `stop_reason` of `"end_turn"`.
    ///
    /// If you want the model to stop generating when it encounters custom strings of text, you
    /// can use the `stop_sequences` parameter. If the model encounters one of the custom
    /// sequences, the response `stop_reason` value will be `"stop_sequence"` and the response
    /// `stop_sequence` value will contain the matched stop sequence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
    /// Whether to incrementally stream the response using server-sent events. When `true`, SDKs
    /// return a raw event stream.
    ///
    /// In the TypeScript, Python and Ruby SDKs, the recommended way to stream is
    /// `messages.stream()`. It sets `stream` for you and accumulates the events into the final
    /// message. See [Streaming with
    /// SDKs](https://platform.claude.com/docs/en/build-with-claude/streaming#streaming-with-sdks)
    /// for an example in each language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// System prompt.
    ///
    /// A system prompt is a way of providing context and instructions to Claude, such as
    /// specifying a particular goal or role. See our [guide to system
    /// prompts](https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices#give-claude-a-role).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<System>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Thinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// Definitions of tools that the model may use.
    ///
    /// If you include `tools` in your API request, the model may return `tool_use` content
    /// blocks that represent the model's use of those tools. You can then run those tools using
    /// the tool input generated by the model and then optionally return results back to the
    /// model using `tool_result` content blocks.
    ///
    /// There are two types of tools: **client tools** and **server tools**. The behavior
    /// described below applies to client tools. For [server
    /// tools](https://platform.claude.com/docs/en/agents-and-tools/tool-use/server-tools), see
    /// their individual documentation as each has its own behavior (e.g., the [web search
    /// tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/web-search-tool)).
    ///
    /// Each tool definition includes:
    ///
    /// * `name`: Name of the tool.
    /// * `description`: Optional, but strongly-recommended description of the tool.
    /// * `input_schema`: [JSON schema](https://json-schema.org/draft/2020-12) for the tool
    /// `input` shape that the model will produce in `tool_use` output content blocks.
    ///
    /// For example, if you defined `tools` as:
    ///
    /// ```json
    /// [
    /// {
    /// "name": "get_stock_price",
    /// "description": "Get the current stock price for a given ticker symbol.",
    /// "input_schema": {
    /// "type": "object",
    /// "properties": {
    /// "ticker": {
    /// "type": "string",
    /// "description": "The stock ticker symbol, e.g. AAPL for Apple Inc."
    /// }
    /// },
    /// "required": ["ticker"]
    /// }
    /// }
    /// ]
    /// ```
    ///
    /// And then asked the model "What's the S&P 500 at today?", the model might produce
    /// `tool_use` content blocks in the response like this:
    ///
    /// ```json
    /// [
    /// {
    /// "type": "tool_use",
    /// "id": "toolu_01D7FLrfh4GYq7yT1ULFeyMV",
    /// "name": "get_stock_price",
    /// "input": { "ticker": "^GSPC" }
    /// }
    /// ]
    /// ```
    ///
    /// You might then run your `get_stock_price` tool with `{"ticker": "^GSPC"}` as an input,
    /// and return the following back to the model in a subsequent `user` message:
    ///
    /// ```json
    /// [
    /// {
    /// "type": "tool_result",
    /// "tool_use_id": "toolu_01D7FLrfh4GYq7yT1ULFeyMV",
    /// "content": "259.75 USD"
    /// }
    /// ]
    /// ```
    ///
    /// Tools can be used for workflows that include running client-side tools and functions, or
    /// more generally whenever you want the model to produce a particular JSON structure of
    /// output.
    ///
    /// See our [guide](https://platform.claude.com/docs/en/agents-and-tools/tool-use/overview)
    /// for more details.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CacheControlEphemeral {
    /// The time-to-live for the cache control breakpoint.
    ///
    /// This may be one the following values:
    /// - `5m`: 5 minutes
    /// - `1h`: 1 hour
    ///
    /// Defaults to `5m`. See [prompt caching
    /// pricing](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) for
    /// details.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<Ttl>,
    #[serde(rename = "type")]
    pub cache_control_ephemeral_type: CacheControlEphemeralType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum CacheControlEphemeralType {
    Ephemeral,
}

/// The time-to-live for the cache control breakpoint.
///
/// This may be one the following values:
/// - `5m`: 5 minutes
/// - `1h`: 1 hour
///
/// Defaults to `5m`. See [prompt caching
/// pricing](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) for
/// details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub enum Ttl {
    #[serde(rename = "1h")]
    The1H,
    #[serde(rename = "5m")]
    The5M,
}

/// Container identifier for reuse across requests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum ContainerUnion {
    ContainerParams(ContainerParams),
    PurpleString(String),
}

/// Container parameters with skills to be loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ContainerParams {
    /// Container id
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// List of skills to load in the container
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<SkillParams>>,
}

/// Specification for a skill to be loaded in a container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct SkillParams {
    /// Skill ID
    pub skill_id: String,
    /// Type of skill - either 'anthropic' (built-in) or 'custom' (user-defined)
    #[serde(rename = "type")]
    pub skill_params_type: SkillType,
    /// Skill version or 'latest' for most recent version
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Type of skill - either 'anthropic' (built-in) or 'custom' (user-defined)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum SkillType {
    Anthropic,
    Custom,
}

/// Request-level diagnostics. Currently carries the previous response
/// id for prompt-cache divergence reporting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct DiagnosticsParam {
    /// The `id` (`msg_...`) from this client's previous /v1/messages response. The server
    /// compares that request's prompt fingerprint against this one and returns
    /// `diagnostics.cache_miss_reason` when the prompt-cache prefix could not be reused. Pass
    /// `null` on the first turn to opt in without a prior message to compare.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_message_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "anthropic/")]
pub struct InputMessage {
    pub content: MessageContent,
    pub role: MessageRole,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
#[serde(from = "crate::import_parse::ListOr<InputContentBlock, String>")]
pub enum MessageContent {
    InputContentBlockArray(Vec<InputContentBlock>),
    PurpleString(String),
}

/// Regular text content.
///
/// Image content specified directly as base64 data or as a reference via a URL.
///
/// Document content, either specified directly as base64 data, as text, or as a reference
/// via a URL.
///
/// A search result block containing source, title, and content from search operations.
///
/// A block specifying internal thinking by the model.
///
/// A block specifying internal, redacted thinking by the model.
///
/// A block indicating a tool use by the model.
///
/// A block specifying the results of a tool use by the model.
///
/// A content block that represents a file to be uploaded to the container
/// Files uploaded via this block will be available in the container's input directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct InputContentBlock {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlEphemeral>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<Citations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(rename = "type")]
    pub input_content_block_type: InputContentBlockType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceUnion>,
    /// Configures the transformations the server applies to this image before the model observes
    /// it. Each key names a condition the server transforms images for; its value selects the
    /// transformation applied. Omitted keys keep their default behavior, and an empty object is
    /// equivalent to omitting the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transformations: Option<RequestImageTransformations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<InputContentBlockContent>,
    /// The `signature` value of this thinking block, exactly as returned by the API in a
    /// previous response. Used to verify that the block was generated by Claude.
    ///
    /// Thinking blocks must be passed back unmodified and in their original order; a modified
    /// block results in a 400 `invalid_request_error`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The `thinking` text of this block as returned by the API.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// The `data` value of this redacted thinking block, exactly as returned by the API in a
    /// previous response. Opaque and encrypted; pass it back unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<Caller>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[ts(type = "unknown")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// For a toolset member tool_use, the toolset family this member belongs to.
    ///
    /// For a toolset member tool_result, the toolset family of the paired tool_use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolset_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// The state of the tool call after this result. `running` keeps the call open, so that
    /// later `user` messages can send more results for it. `running` works only for a call to a
    /// custom tool that the request defines, and only when the model made that call directly,
    /// not from code execution. The request must then declare the `wait_20261101` tool.
    /// `completed` and `failed` end the call, and `failed` means the same as `is_error: true`.
    /// `status` and `is_error` cannot be sent together. Without `status`, the call ends as
    /// `failed` if `is_error` is true, and as `completed` otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum InputContentBlockType {
    #[serde(rename = "bash_code_execution_tool_result")]
    BashCodeExecutionToolResult,
    #[serde(rename = "code_execution_tool_result")]
    CodeExecutionToolResult,
    #[serde(rename = "container_upload")]
    ContainerUpload,
    Document,
    Image,
    #[serde(rename = "redacted_thinking")]
    RedactedThinking,
    #[serde(rename = "search_result")]
    SearchResult,
    #[serde(rename = "server_tool_use")]
    ServerToolUse,
    Text,
    #[serde(rename = "text_editor_code_execution_tool_result")]
    TextEditorCodeExecutionToolResult,
    Thinking,
    #[serde(rename = "tool_result")]
    ToolResult,
    #[serde(rename = "tool_search_tool_result")]
    ToolSearchToolResult,
    #[serde(rename = "tool_use")]
    ToolUse,
    #[serde(rename = "web_fetch_tool_result")]
    WebFetchToolResult,
    #[serde(rename = "web_search_tool_result")]
    WebSearchToolResult,
}

/// Tool invocation directly from the model.
///
/// Tool invocation generated by a server-side tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Caller {
    #[serde(rename = "type")]
    pub caller_type: CallerType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum CallerType {
    #[serde(rename = "code_execution_20250825")]
    CodeExecution20250825,
    #[serde(rename = "code_execution_20260120")]
    CodeExecution20260120,
    Direct,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum Citations {
    RequestCitationsConfig(RequestCitationsConfig),
    RequestLocationCitationArray(Vec<RequestLocationCitation>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestLocationCitation {
    /// The full text of the cited block range, concatenated.
    ///
    /// Always equals the contents of `content[start_block_index:end_block_index]` joined
    /// together. The text block is the minimal citable unit; this field is never a substring of
    /// a single block. Not counted toward output tokens, and not counted toward input tokens
    /// when sent back in subsequent turns.
    pub cited_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_char_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_char_index: Option<i64>,
    #[serde(rename = "type")]
    pub request_location_citation_type: CitationType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_page_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_page_number: Option<i64>,
    /// Exclusive 0-based end index of the cited block range in the source's `content` array.
    ///
    /// Always greater than `start_block_index`; a single-block citation has `end_block_index =
    /// start_block_index + 1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_block_index: Option<i64>,
    /// 0-based index of the first cited block in the source's `content` array.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_block_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_index: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 0-based index of the cited search result among all `search_result` content blocks in the
    /// request, in the order they appear across messages and tool results.
    ///
    /// Counted separately from `document_index`; server-side web search results are not included
    /// in this count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_result_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum CitationType {
    #[serde(rename = "char_location")]
    CharLocation,
    #[serde(rename = "content_block_location")]
    ContentBlockLocation,
    #[serde(rename = "page_location")]
    PageLocation,
    #[serde(rename = "search_result_location")]
    SearchResultLocation,
    #[serde(rename = "web_search_result_location")]
    WebSearchResultLocation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestCitationsConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
#[serde(from = "crate::import_parse::StringOrEither<Vec<Block>, Request>")]
pub enum InputContentBlockContent {
    BlockArray(Vec<Block>),
    PurpleString(String),
    Request(Request),
}

/// Regular text content.
///
/// Image content specified directly as base64 data or as a reference via a URL.
///
/// A search result block containing source, title, and content from search operations.
///
/// Document content, either specified directly as base64 data, as text, or as a reference
/// via a URL.
///
/// Tool reference block that can be included in tool_result content.
///
/// The caller's browser state after a browser toolset member call —
/// the full inventory of open tabs, which tab is active, and any side
/// effects (tabs opened, download state changes) the call produced.
///
/// At most one per `tool_result`, only on a non-error result answering a
/// browser toolset member `tool_use`. The server renders the
/// model-visible text from it; the model never sees the raw fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Block {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlEphemeral>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<Citations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(rename = "type")]
    pub block_type: WebSearchToolResultBlockItemType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceUnion>,
    /// Configures the transformations the server applies to this image before the model observes
    /// it. Each key names a condition the server transforms images for; its value selects the
    /// transformation applied. Omitted keys keep their default behavior, and an empty object is
    /// equivalent to omitting the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transformations: Option<RequestImageTransformations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<RequestTextBlock>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Tabs opened and download state changes during this call. "Nothing to report" is expressed
    /// by omitting the field, never by an empty list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_changes: Option<Vec<BrowserStateChange>>,
    /// All tabs open in the browser after this call — the full inventory, not a delta. May be
    /// empty. Whenever non-empty, exactly one entry carries `active: true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tabs: Option<Vec<BrowserStateTabEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_age: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum WebSearchToolResultBlockItemType {
    #[serde(rename = "browser_state")]
    BrowserState,
    Document,
    Image,
    #[serde(rename = "search_result")]
    SearchResult,
    Text,
    #[serde(rename = "tool_reference")]
    ToolReference,
    #[serde(rename = "web_search_result")]
    WebSearchResult,
}

/// Regular text content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestTextBlock {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlEphemeral>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<RequestLocationCitation>>,
    pub text: String,
    #[serde(rename = "type")]
    pub request_text_block_type: SystemType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum SystemType {
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum SourceUnion {
    PurpleString(String),
    Source(Source),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Source {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<Base64ImageSourceMediaType>,
    #[serde(rename = "type")]
    pub source_type: Base64ImageSourceType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Base64ImageSourceContent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum Base64ImageSourceContent {
    ContentBlockSourceContentItemArray(Vec<ContentBlockSourceContentItem>),
    PurpleString(String),
}

/// Regular text content.
///
/// Image content specified directly as base64 data or as a reference via a URL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ContentBlockSourceContentItem {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlEphemeral>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<RequestLocationCitation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(rename = "type")]
    pub content_block_source_content_item_type: ContentBlockSourceContentItemType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceSource>,
    /// Configures the transformations the server applies to this image before the model observes
    /// it. Each key names a condition the server transforms images for; its value selects the
    /// transformation applied. Omitted keys keep their default behavior, and an empty object is
    /// equivalent to omitting the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transformations: Option<RequestImageTransformations>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ContentBlockSourceContentItemType {
    Image,
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct SourceSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<PurpleMediaType>,
    #[serde(rename = "type")]
    pub source_type: PurpleType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub enum PurpleMediaType {
    #[serde(rename = "image/gif")]
    ImageGif,
    #[serde(rename = "image/jpeg")]
    ImageJpeg,
    #[serde(rename = "image/png")]
    ImagePng,
    #[serde(rename = "image/webp")]
    ImageWebp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum PurpleType {
    Base64,
    File,
    Url,
}

/// Configures the transformations the server applies to this image before the model observes
/// it. Each key names a condition the server transforms images for; its value selects the
/// transformation applied. Omitted keys keep their default behavior, and an empty object is
/// equivalent to omitting the field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestImageTransformations {
    /// What the server does when this image exceeds the model's maximum image size. `"downsize"`
    /// (the default) scales the image down to fit, which changes the dimensions the model
    /// observes without telling you. `"error"` instead rejects the request with a 400 error
    /// naming the image's dimensions and the largest dimensions that fit, so you can scale the
    /// image deliberately — your image is never silently scaled down.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oversized_image: Option<OversizedImage>,
}

/// What the server does when this image exceeds the model's maximum image size. `"downsize"`
/// (the default) scales the image down to fit, which changes the dimensions the model
/// observes without telling you. `"error"` instead rejects the request with a 400 error
/// naming the image's dimensions and the largest dimensions that fit, so you can scale the
/// image deliberately — your image is never silently scaled down.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum OversizedImage {
    Downsize,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub enum Base64ImageSourceMediaType {
    #[serde(rename = "application/pdf")]
    ApplicationPdf,
    #[serde(rename = "image/gif")]
    ImageGif,
    #[serde(rename = "image/jpeg")]
    ImageJpeg,
    #[serde(rename = "image/png")]
    ImagePng,
    #[serde(rename = "image/webp")]
    ImageWebp,
    #[serde(rename = "text/plain")]
    TextPlain,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum Base64ImageSourceType {
    Base64,
    Base64ImageSourceContent,
    File,
    Text,
    Url,
}

/// A tab this call's execution opened that remains open at its end —
/// the creation delta of the `tabs` inventory, not an event log.
///
/// Carries only the `tab_id`; the tab's `title` and `url` live on its
/// `tabs` entry, which must include the same `tab_id`. A tab opened
/// during a failed call gets no deferred `tab_opened`; it simply appears
/// in the next result's `tabs` inventory.
///
/// A file download that started during this call.
///
/// A file download that finished during this call, reported with the
/// same `download_id` as its `download_started` — or without a prior
/// `download_started`, when the download finished during the call that
/// started it (at most one state change per `download_id` per result).
///
/// A file download that failed — or was cancelled — during this call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserStateChange {
    /// The `tab_id` of the opened tab, present in `tabs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(rename = "type")]
    pub browser_state_change_type: StateChangeType,
    /// The caller-assigned identifier for this download, stable across the state changes
    /// reporting it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_id: Option<String>,
    /// The final post-redirect URL the download was served from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Where the executor saved the file, on the executor's filesystem. Only included when
    /// another tool in the same environment can read the file at that path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The completed download's size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
    /// The failure or cancellation detail, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum StateChangeType {
    #[serde(rename = "download_completed")]
    DownloadCompleted,
    #[serde(rename = "download_failed")]
    DownloadFailed,
    #[serde(rename = "download_started")]
    DownloadStarted,
    #[serde(rename = "tab_opened")]
    TabOpened,
}

/// One open browser tab reported in a `browser_state` block's `tabs`
/// inventory.
///
/// `tab_id` is the caller-assigned identifier for the tab; `title` and
/// `url` describe the page the tab is currently showing and may be empty
/// strings (a blank tab legitimately has both empty). `active` marks the
/// tab that is active after this call; whenever `tabs` is non-empty,
/// exactly one entry is marked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserStateTabEntry {
    /// Whether this tab is the active tab after this call. Whenever `tabs` is non-empty, exactly
    /// one entry is marked `active: true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    /// The caller-assigned identifier for this tab, unique within the inventory.
    pub tab_id: String,
    /// The title of the page the tab is showing. May be empty.
    pub title: String,
    /// The URL of the page the tab is showing. May be empty.
    pub url: String,
}

/// The output and exit code of Python code that Claude ran with the code execution tool,
/// with standard output in encrypted form, sent back in a later request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Request {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ToolResultErrorCode>,
    #[serde(rename = "type")]
    pub request_type: RequestWebSearchToolResultErrorType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<RequestWebSearchToolResultErrorContent>,
    /// ISO 8601 timestamp when the content was retrieved
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrieved_at: Option<String>,
    /// Fetched content URL
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_type: Option<FileType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_file_update: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_references: Option<Vec<RequestToolReferenceBlock>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum RequestWebSearchToolResultErrorContent {
    PurpleString(String),
    RequestCodeExecutionOutputBlockArray(Vec<RequestCodeExecutionOutputBlock>),
    RequestDocumentBlock(RequestDocumentBlock),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestCodeExecutionOutputBlock {
    pub file_id: String,
    #[serde(rename = "type")]
    pub request_code_execution_output_block_type: FluffyType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum FluffyType {
    #[serde(rename = "bash_code_execution_output")]
    BashCodeExecutionOutput,
    #[serde(rename = "code_execution_output")]
    CodeExecutionOutput,
}

/// Document content, either specified directly as base64 data, as text, or as a reference
/// via a URL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestDocumentBlock {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlEphemeral>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<RequestCitationsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    pub source: RequestDocumentBlockSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(rename = "type")]
    pub request_document_block_type: RequestDocumentBlockType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum RequestDocumentBlockType {
    Document,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestDocumentBlockSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<FluffyMediaType>,
    #[serde(rename = "type")]
    pub source_type: Base64ImageSourceType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Base64ImageSourceContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub enum FluffyMediaType {
    #[serde(rename = "application/pdf")]
    ApplicationPdf,
    #[serde(rename = "text/plain")]
    TextPlain,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ToolResultErrorCode {
    #[serde(rename = "content_too_large")]
    ContentTooLarge,
    #[serde(rename = "execution_time_exceeded")]
    ExecutionTimeExceeded,
    #[serde(rename = "file_not_found")]
    FileNotFound,
    #[serde(rename = "invalid_tool_input")]
    InvalidToolInput,
    #[serde(rename = "max_uses_exceeded")]
    MaxUsesExceeded,
    #[serde(rename = "output_file_too_large")]
    OutputFileTooLarge,
    #[serde(rename = "query_too_long")]
    QueryTooLong,
    #[serde(rename = "request_too_large")]
    RequestTooLarge,
    #[serde(rename = "too_many_requests")]
    TooManyRequests,
    Unavailable,
    #[serde(rename = "unsupported_content_type")]
    UnsupportedContentType,
    #[serde(rename = "url_not_accessible")]
    UrlNotAccessible,
    #[serde(rename = "url_not_allowed")]
    UrlNotAllowed,
    #[serde(rename = "url_not_in_prior_context")]
    UrlNotInPriorContext,
    #[serde(rename = "url_too_long")]
    UrlTooLong,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum FileType {
    Image,
    Pdf,
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum RequestWebSearchToolResultErrorType {
    #[serde(rename = "bash_code_execution_result")]
    BashCodeExecutionResult,
    #[serde(rename = "bash_code_execution_tool_result_error")]
    BashCodeExecutionToolResultError,
    #[serde(rename = "code_execution_result")]
    CodeExecutionResult,
    #[serde(rename = "code_execution_tool_result_error")]
    CodeExecutionToolResultError,
    #[serde(rename = "encrypted_code_execution_result")]
    EncryptedCodeExecutionResult,
    #[serde(rename = "text_editor_code_execution_create_result")]
    TextEditorCodeExecutionCreateResult,
    #[serde(rename = "text_editor_code_execution_str_replace_result")]
    TextEditorCodeExecutionStrReplaceResult,
    #[serde(rename = "text_editor_code_execution_tool_result_error")]
    TextEditorCodeExecutionToolResultError,
    #[serde(rename = "text_editor_code_execution_view_result")]
    TextEditorCodeExecutionViewResult,
    #[serde(rename = "tool_search_tool_result_error")]
    ToolSearchToolResultError,
    #[serde(rename = "tool_search_tool_search_result")]
    ToolSearchToolSearchResult,
    #[serde(rename = "web_fetch_result")]
    WebFetchResult,
    #[serde(rename = "web_fetch_tool_result_error")]
    WebFetchToolResultError,
    #[serde(rename = "web_search_tool_result_error")]
    WebSearchToolResultError,
}

/// Tool reference block that can be included in tool_result content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RequestToolReferenceBlock {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControlEphemeral>,
    pub tool_name: String,
    #[serde(rename = "type")]
    pub request_tool_reference_block_type: ToolReferenceType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ToolReferenceType {
    #[serde(rename = "tool_reference")]
    ToolReference,
}

/// The state of the tool call after this result. `running` keeps the call open, so that
/// later `user` messages can send more results for it. `running` works only for a call to a
/// custom tool that the request defines, and only when the model made that call directly,
/// not from code execution. The request must then declare the `wait_20261101` tool.
/// `completed` and `failed` end the call, and `failed` means the same as `is_error: true`.
/// `status` and `is_error` cannot be sent together. Without `status`, the call ends as
/// `failed` if `is_error` is true, and as `completed` otherwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum Status {
    Completed,
    Failed,
    Running,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum MessageRole {
    Assistant,
    System,
    User,
}

/// An object describing metadata about the request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Metadata {
    /// An external identifier for the user who is associated with the request.
    ///
    /// This should be a uuid, hash value, or other opaque identifier. Anthropic may use this id
    /// to help detect abuse. Do not include any identifying information such as name, email
    /// address, or phone number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

/// Configuration options for the model's output, such as the output format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct OutputConfig {
    /// How much effort the model should put into its response. Higher effort levels may result
    /// in more thorough analysis but take longer.
    ///
    /// Valid values are `low`, `medium`, `high`, `xhigh`, or `max`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortLevel>,
    /// A schema to specify Claude's output format in responses. See [structured
    /// outputs](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<JsonOutputFormat>,
}

/// All possible effort levels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum EffortLevel {
    High,
    Low,
    Max,
    Medium,
    Xhigh,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct JsonOutputFormat {
    /// The JSON schema of the format
    #[ts(type = "unknown")]
    pub schema: serde_json::Map<String, serde_json::Value>,
    #[serde(rename = "type")]
    pub json_output_format_type: JsonOutputFormatType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum JsonOutputFormatType {
    #[serde(rename = "json_schema")]
    JsonSchema,
}

/// Determines whether to use priority capacity (if available) or standard capacity for this
/// request.
///
/// Anthropic offers different levels of service for your API requests. See
/// [service-tiers](https://platform.claude.com/docs/en/api/service-tiers) for details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ServiceTierEnum {
    Auto,
    #[serde(rename = "standard_only")]
    StandardOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum Speed {
    Fast,
    Standard,
}

/// System prompt.
///
/// A system prompt is a way of providing context and instructions to Claude, such as
/// specifying a particular goal or role. See our [guide to system
/// prompts](https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices#give-claude-a-role).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum System {
    PurpleString(String),
    RequestTextBlockArray(Vec<RequestTextBlock>),
}

/// Configuration for Claude's thinking.
///
/// With `{"type": "adaptive"}`, Claude decides when and how much to think. With `{"type":
/// "enabled"}` (manual extended thinking), you set a `budget_tokens` of at least 1,024.
/// Thinking tokens count toward your `max_tokens` limit.
///
/// Which `type` values are accepted, and what happens when you omit `thinking`, depend on
/// the model. See
/// [thinking](https://platform.claude.com/docs/en/build-with-claude/thinking#configuring-thinking)
/// for each model's behavior.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Thinking {
    /// Determines how many tokens Claude can use for its internal reasoning process. Larger
    /// budgets can enable more thorough analysis for complex problems, improving response
    /// quality.
    ///
    /// Must be ≥1024 and less than `max_tokens`.
    ///
    /// See [extended
    /// thinking](https://platform.claude.com/docs/en/build-with-claude/extended-thinking) for
    /// details.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<i64>,
    /// Controls how thinking content appears in the response. When set to `summarized`, thinking
    /// is returned normally. When set to `omitted`, thinking content is redacted but a signature
    /// is returned for multi-turn continuity. The default depends on the model; see [Controlling
    /// thinking
    /// display](https://platform.claude.com/docs/en/build-with-claude/thinking#controlling-thinking-display).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<ThinkingDisplayMode>,
    #[serde(rename = "type")]
    pub thinking_type: ThinkingType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ThinkingDisplayMode {
    Omitted,
    Summarized,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ThinkingType {
    Adaptive,
    #[serde(rename = "between_tools")]
    BetweenTools,
    Disabled,
    Enabled,
}

/// How the model should use the provided tools. The model can use a specific tool, any
/// available tool, decide by itself, or not use tools at all.
///
/// The model will automatically decide whether to use tools.
///
/// The model will use any available tools.
///
/// The model will use the specified tool with `tool_choice.name`.
///
/// The model will not be allowed to use tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ToolChoice {
    /// Whether to disable parallel tool use.
    ///
    /// Defaults to `false`. If set to `true`, the model will output at most one tool use.
    ///
    /// Whether to disable parallel tool use.
    ///
    /// Defaults to `false`. If set to `true`, the model will output exactly one tool use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_parallel_tool_use: Option<bool>,
    #[serde(rename = "type")]
    pub tool_choice_type: ToolChoiceType,
    /// The name of the tool to use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ToolChoiceType {
    Any,
    Auto,
    Tool,
    #[serde(rename = "none")]
    TypeNone,
}

/// A `tools` entry for the code execution tool, version `code_execution_20260120`. It adds
/// REPL state persistence to version `code_execution_20250825`.
///
/// REPL state persistence applies with programmatic tool calling. With it, the Python
/// interpreter state, such as variable bindings, persists across requests that reuse the
/// container.
///
/// See the [code execution tool
/// guide](https://platform.claude.com/docs/en/agents-and-tools/tool-use/code-execution-tool#tool-versions)
/// to learn what each tool version adds.
///
/// Code execution tool with REPL state persistence.
///
/// The browser toolset: a single ``tools[]`` entry (carrying no
/// ``name``) that declares the browser tool family. The model is served
/// the family's tool with any members disabled via ``configs`` removed
/// from its schema.
///
/// The computer toolset: a single ``tools[]`` entry (carrying no
/// ``name``) that declares the computer tool family. The model is
/// served the family's tool with any members disabled via ``configs``
/// removed from its schema. Every member is enabled by default, zoom
/// included. The single-tool options ``display_number`` and
/// ``enable_zoom`` are not fields of a toolset entry — it carries only
/// ``type``, ``configs``, and ``cache_control``; zoom is controlled
/// via ``configs.zoom.enabled``.
///
/// Web fetch tool with use_cache parameter for bypassing cached content.
///
/// The tool that the model calls when it has nothing to do until a running
/// tool call has a result.
///
/// Declare it from the first request of a conversation, so that `tools` does not
/// change midway. A request must declare it once `messages` holds a `tool_result`
/// whose `status` is `running`, or a later result for the same call.
///
/// The API does not wait. After a `wait` call, send your next request when a
/// result is ready, or when any `timeout_seconds` in the `wait` call's input or
/// your `max_wait_seconds` has passed. In that request, answer the `wait` call
/// with a `tool_result` of its own, and send each ready result as a `tool_result`
/// with the `tool_use_id` of the call that it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CustomTool {
    /// Description of what this tool does.
    ///
    /// Tool descriptions should be as detailed as possible. The more information that the model has about what the tool is and how to use it, the better it will perform. You can use natural language descriptions to reinforce important aspects of the tool input JSON schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// [JSON schema](https://json-schema.org/draft/2020-12) for this tool's input.
    ///
    /// This defines the shape of the `input` that your tool accepts and that the model will produce.
    #[ts(type = "unknown")]
    pub input_schema: serde_json::Value,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Enable eager input streaming for this tool. When true, tool input parameters will be streamed incrementally as they are generated, and types will be inferred on-the-fly rather than buffering the full JSON output. When false, streaming is disabled for this tool even if the fine-grained-tool-streaming beta is active. When null (default), uses the default behavior based on beta headers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eager_input_streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub input_examples: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BashTool20250124 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub input_examples: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// The browser toolset: a single ``tools[]`` entry (carrying no
/// ``name``) that declares the browser tool family. The model is served
/// the family's tool with any members disabled via ``configs`` removed
/// from its schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserToolset20260801 {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// Sparse per-member overrides, keyed by member name. Absent, null, and {} are equivalent; a member's defaults apply wherever its key is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub configs: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CodeExecutionTool20250522 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CodeExecutionTool20250825 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// A `tools` entry for the code execution tool, version `code_execution_20260120`. It adds REPL state persistence to version `code_execution_20250825`.
///
/// REPL state persistence applies with programmatic tool calling. With it, the Python interpreter state, such as variable bindings, persists across requests that reuse the container.
///
/// See the [code execution tool guide](https://platform.claude.com/docs/en/agents-and-tools/tool-use/code-execution-tool#tool-versions) to learn what each tool version adds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CodeExecutionTool20260120 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// Code execution tool with REPL state persistence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CodeExecutionTool20260521 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// The computer toolset: a single ``tools[]`` entry (carrying no
/// ``name``) that declares the computer tool family. The model is
/// served the family's tool with any members disabled via ``configs``
/// removed from its schema. Every member is enabled by default, zoom
/// included. The single-tool options ``display_number`` and
/// ``enable_zoom`` are not fields of a toolset entry — it carries only
/// ``type``, ``configs``, and ``cache_control``; zoom is controlled
/// via ``configs.zoom.enabled``.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ComputerToolset20260801 {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// Sparse per-member overrides, keyed by member name. Absent, null, and {} are equivalent; a member's defaults apply wherever its key is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub configs: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct MemoryTool20250818 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub input_examples: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct TextEditor20250124 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub input_examples: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct TextEditor20250429 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub input_examples: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct TextEditor20250728 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub input_examples: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    /// Maximum number of characters to display when viewing a file. If not specified, defaults to displaying the full file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_characters: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

/// The tool that the model calls when it has nothing to do until a running
/// tool call has a result.
///
/// Declare it from the first request of a conversation, so that `tools` does not
/// change midway. A request must declare it once `messages` holds a `tool_result`
/// whose `status` is `running`, or a later result for the same call.
///
/// The API does not wait. After a `wait` call, send your next request when a
/// result is ready, or when any `timeout_seconds` in the `wait` call's input or
/// your `max_wait_seconds` has passed. In that request, answer the `wait` call
/// with a `tool_result` of its own, and send each ready result as a `tool_result`
/// with the `tool_use_id` of the call that it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WaitTool20261101 {
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// The longest that one wait may last, in seconds. The model is told this limit. The API does not enforce it, so your code must end the wait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_wait_seconds: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebFetchTool20250910 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// List of domains to allow fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// List of domains to block fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// Citations configuration for fetched documents. Citations are disabled by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub citations: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Maximum number of tokens used by including web page text content in the context. The limit is approximate and does not apply to binary content such as PDFs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_content_tokens: Option<i64>,
    /// Maximum number of times the tool can be used in the API request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Which sources contribute to the set of URLs the tool may fetch. Omitted means every source.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub url_sources: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebFetchTool20260209 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// List of domains to allow fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// List of domains to block fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// Citations configuration for fetched documents. Citations are disabled by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub citations: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Maximum number of tokens used by including web page text content in the context. The limit is approximate and does not apply to binary content such as PDFs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_content_tokens: Option<i64>,
    /// Maximum number of times the tool can be used in the API request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Which sources contribute to the set of URLs the tool may fetch. Omitted means every source.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub url_sources: Option<serde_json::Value>,
}

/// Web fetch tool with use_cache parameter for bypassing cached content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebFetchTool20260309 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// List of domains to allow fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// List of domains to block fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// Citations configuration for fetched documents. Citations are disabled by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub citations: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Maximum number of tokens used by including web page text content in the context. The limit is approximate and does not apply to binary content such as PDFs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_content_tokens: Option<i64>,
    /// Maximum number of times the tool can be used in the API request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Which sources contribute to the set of URLs the tool may fetch. Omitted means every source.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub url_sources: Option<serde_json::Value>,
    /// Whether to use cached content. Set to false to bypass the cache and fetch fresh content. Only set to false when the user explicitly requests fresh content or when fetching rapidly-changing sources.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_cache: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebFetchTool20260318 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// List of domains to allow fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// List of domains to block fetching from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// Citations configuration for fetched documents. Citations are disabled by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub citations: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Maximum number of tokens used by including web page text content in the context. The limit is approximate and does not apply to binary content such as PDFs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_content_tokens: Option<i64>,
    /// Maximum number of times the tool can be used in the API request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// How this tool's result blocks appear in the API response when the result was consumed by a completed code_execution call in the same turn. 'full' returns the complete content (default). 'excluded' drops the nested server_tool_use and result block pair entirely. Results from direct calls, or from code_execution calls that paused before completing, are always returned in full so they can be sent back on the next turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_inclusion: Option<ResponseInclusion>,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Which sources contribute to the set of URLs the tool may fetch. Omitted means every source.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub url_sources: Option<serde_json::Value>,
    /// Whether to use cached content. Set to false to bypass the cache and fetch fresh content. Only set to false when the user explicitly requests fresh content or when fetching rapidly-changing sources.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_cache: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebSearchTool20250305 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// If provided, only these domains will be included in results. Cannot be used alongside `blocked_domains`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// If provided, these domains will never appear in results. Cannot be used alongside `allowed_domains`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Maximum number of times the tool can be used in the API request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Parameters for the user's location. Used to provide more relevant search results.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub user_location: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebSearchTool20260209 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// If provided, only these domains will be included in results. Cannot be used alongside `blocked_domains`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// If provided, these domains will never appear in results. Cannot be used alongside `allowed_domains`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Maximum number of times the tool can be used in the API request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Parameters for the user's location. Used to provide more relevant search results.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub user_location: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebSearchTool20260318 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_callers: Option<Vec<AllowedCaller>>,
    /// If provided, only these domains will be included in results. Cannot be used alongside `blocked_domains`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// If provided, these domains will never appear in results. Cannot be used alongside `allowed_domains`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_domains: Option<Vec<String>>,
    /// Create a cache control breakpoint at this content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub cache_control: Option<serde_json::Value>,
    /// If true, tool will not be included in initial system prompt. Only loaded when returned via tool_reference from tool search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Maximum number of times the tool can be used in the API request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<i64>,
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
    /// How this tool's result blocks appear in the API response when the result was consumed by a completed code_execution call in the same turn. 'full' returns the complete content (default). 'excluded' drops the nested server_tool_use and result block pair entirely. Results from direct calls, or from code_execution calls that paused before completing, are always returned in full so they can be sent back on the next turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_inclusion: Option<ResponseInclusion>,
    /// When true, guarantees schema validation on tool names and inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Parameters for the user's location. Used to provide more relevant search results.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown")]
    pub user_location: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ToolSearchTool {
    /// Name of the tool.
    ///
    /// This is how the tool will be called by the model and in `tool_use` blocks.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type")]
#[ts(export_to = "anthropic/")]
pub enum Tool {
    #[serde(rename = "bash_20250124")]
    Bash20250124(BashTool20250124),

    #[serde(rename = "browser_toolset_20260801")]
    Browserset20260801(BrowserToolset20260801),

    #[serde(rename = "code_execution_20250522")]
    CodeExecution20250522(CodeExecutionTool20250522),

    #[serde(rename = "code_execution_20250825")]
    CodeExecution20250825(CodeExecutionTool20250825),

    #[serde(rename = "code_execution_20260120")]
    CodeExecution20260120(CodeExecutionTool20260120),

    #[serde(rename = "code_execution_20260521")]
    CodeExecution20260521(CodeExecutionTool20260521),

    #[serde(rename = "computer_toolset_20260801")]
    Computerset20260801(ComputerToolset20260801),

    #[serde(rename = "memory_20250818")]
    Memory20250818(MemoryTool20250818),

    #[serde(rename = "text_editor_20250124")]
    TextEditor20250124(TextEditor20250124),

    #[serde(rename = "text_editor_20250429")]
    TextEditor20250429(TextEditor20250429),

    #[serde(rename = "text_editor_20250728")]
    TextEditor20250728(TextEditor20250728),

    #[serde(rename = "wait_20261101")]
    Wait20261101(WaitTool20261101),

    #[serde(rename = "web_fetch_20250910")]
    WebFetch20250910(WebFetchTool20250910),

    #[serde(rename = "web_fetch_20260209")]
    WebFetch20260209(WebFetchTool20260209),

    #[serde(rename = "web_fetch_20260309")]
    WebFetch20260309(WebFetchTool20260309),

    #[serde(rename = "web_fetch_20260318")]
    WebFetch20260318(WebFetchTool20260318),

    #[serde(rename = "web_search_20250305")]
    WebSearch20250305(WebSearchTool20250305),

    #[serde(rename = "web_search_20260209")]
    WebSearch20260209(WebSearchTool20260209),

    #[serde(rename = "web_search_20260318")]
    WebSearch20260318(WebSearchTool20260318),

    #[serde(rename = "tool_search_tool_bm25")]
    ToolSearchToolBm25(ToolSearchTool),

    #[serde(rename = "tool_search_tool_bm25_20251119")]
    ToolSearchToolBm2520251119(ToolSearchTool),

    #[serde(rename = "tool_search_tool_regex")]
    ToolSearchToolRegex(ToolSearchTool),

    #[serde(rename = "tool_search_tool_regex_20251119")]
    ToolSearchToolRegex20251119(ToolSearchTool),

    #[serde(untagged)]
    Custom(CustomTool),
}

/// Specifies who can invoke a tool.
///
/// Values:
/// direct: The model can call this tool directly.
/// code_execution_20250825: The tool can be called from the code execution environment
/// (v1).
/// code_execution_20260120: The tool can be called from the code execution environment (v2
/// with persistence).
/// code_execution_20260521: The tool can be called from the code execution environment (v2
/// with persistence).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum AllowedCaller {
    #[serde(rename = "code_execution_20250825")]
    CodeExecution20250825,
    #[serde(rename = "code_execution_20260120")]
    CodeExecution20260120,
    #[serde(rename = "code_execution_20260521")]
    CodeExecution20260521,
    Direct,
}

/// Per-member configuration for ``browser_toolset_20260801``: one
/// optional field per member tool, keyed by the member name — the same
/// name the member's ``tool_use`` blocks carry. Every member is an
/// accepted key, and a member's defaults apply wherever its key is
/// absent. Unknown keys are rejected: the field set is this toolset
/// version's complete member set.
///
/// Per-member configuration for ``computer_toolset_20260801``: one
/// optional field per member tool, keyed by the member name — the same
/// name the member's ``tool_use`` blocks carry. Every member is an
/// accepted key, and a member's defaults apply wherever its key is
/// absent. Unknown keys are rejected: the field set is this toolset
/// version's complete member set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErToolsetConfigs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_tab: Option<BrowserCloseTabConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub double_click: Option<ErDoubleClickConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_upload: Option<BrowserFileUploadConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub find: Option<BrowserFindConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_input: Option<BrowserFormInputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub get_page_text: Option<BrowserGetPageTextConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_key: Option<ErHoldKeyConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover: Option<BrowserHoverConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub javascript_exec: Option<BrowserJavascriptExecConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<ErKeyConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_click: Option<ErLeftClickConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_click_drag: Option<ErLeftClickDragConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_mouse_down: Option<ErLeftMouseDownConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_mouse_up: Option<ErLeftMouseUpConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_tabs: Option<BrowserListTabsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middle_click: Option<ErMiddleClickConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mouse_move: Option<ErMouseMoveConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub navigate: Option<BrowserNavigateConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_tab: Option<BrowserNewTabConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_console: Option<BrowserReadConsoleConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_network: Option<BrowserReadNetworkConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_page: Option<BrowserReadPageConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_click: Option<ErRightClickConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<ErScreenshotConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll: Option<ErScrollConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_to: Option<BrowserScrollToConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_tab: Option<BrowserSwitchTabConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub triple_click: Option<ErTripleClickConfig>,
    #[serde(rename = "type")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub er_toolset_configs_type: Option<ErTypeConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<ErWaitConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom: Option<ErZoomConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_position: Option<ComputerCursorPositionConfig>,
}

/// ``close_tab``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserCloseTabConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``cursor_position``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ComputerCursorPositionConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``double_click``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErDoubleClickConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``type``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErTypeConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``file_upload``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserFileUploadConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``find``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserFindConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``form_input``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserFormInputConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``get_page_text``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserGetPageTextConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``hold_key``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErHoldKeyConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``hover``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserHoverConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``javascript_exec``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserJavascriptExecConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``key``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErKeyConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``left_click``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErLeftClickConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``left_click_drag``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErLeftClickDragConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``left_mouse_down``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErLeftMouseDownConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``left_mouse_up``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErLeftMouseUpConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``list_tabs``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserListTabsConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``middle_click``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErMiddleClickConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``mouse_move``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErMouseMoveConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``navigate``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserNavigateConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``new_tab``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserNewTabConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``read_console``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserReadConsoleConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``read_network``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserReadNetworkConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``read_page``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserReadPageConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``right_click``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErRightClickConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``screenshot``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErScreenshotConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``scroll``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErScrollConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``scroll_to``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserScrollToConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``switch_tab``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct BrowserSwitchTabConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``triple_click``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErTripleClickConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``wait``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErWaitConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// ``zoom``'s config overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ErZoomConfig {
    /// Defer loading for this member. Must resolve to the same value on every enabled member of
    /// the toolset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Whether this member is offered to the model. Default is per member, per the toolset's
    /// documentation. A member whose enabled resolves false is withheld from the served schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// [JSON schema](https://json-schema.org/draft/2020-12) for this tool's input.
///
/// This defines the shape of the `input` that your tool accepts and that the model will
/// produce.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct InputSchema {
    #[ts(type = "unknown")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
    #[serde(rename = "type")]
    pub input_schema_type: InputSchemaType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum InputSchemaType {
    Object,
}

/// How this tool's result blocks appear in the API response when the result was consumed by
/// a completed code_execution call in the same turn. 'full' returns the complete content
/// (default). 'excluded' drops the nested server_tool_use and result block pair entirely.
/// Results from direct calls, or from code_execution calls that paused before completing,
/// are always returned in full so they can be sent back on the next turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ResponseInclusion {
    Excluded,
    Full,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum Type {
    #[serde(rename = "bash_20250124")]
    Bash20250124,
    #[serde(rename = "browser_toolset_20260801")]
    BrowserToolset20260801,
    #[serde(rename = "code_execution_20250522")]
    CodeExecution20250522,
    #[serde(rename = "code_execution_20250825")]
    CodeExecution20250825,
    #[serde(rename = "code_execution_20260120")]
    CodeExecution20260120,
    #[serde(rename = "code_execution_20260521")]
    CodeExecution20260521,
    #[serde(rename = "computer_toolset_20260801")]
    ComputerToolset20260801,
    Custom,
    #[serde(rename = "memory_20250818")]
    Memory20250818,
    #[serde(rename = "text_editor_20250124")]
    TextEditor20250124,
    #[serde(rename = "text_editor_20250429")]
    TextEditor20250429,
    #[serde(rename = "text_editor_20250728")]
    TextEditor20250728,
    #[serde(rename = "tool_search_tool_bm25")]
    ToolSearchToolBm25,
    #[serde(rename = "tool_search_tool_bm25_20251119")]
    ToolSearchToolBm2520251119,
    #[serde(rename = "tool_search_tool_regex")]
    ToolSearchToolRegex,
    #[serde(rename = "tool_search_tool_regex_20251119")]
    ToolSearchToolRegex20251119,
    #[serde(rename = "wait_20261101")]
    Wait20261101,
    #[serde(rename = "web_fetch_20250910")]
    WebFetch20250910,
    #[serde(rename = "web_fetch_20260209")]
    WebFetch20260209,
    #[serde(rename = "web_fetch_20260309")]
    WebFetch20260309,
    #[serde(rename = "web_fetch_20260318")]
    WebFetch20260318,
    #[serde(rename = "web_search_20250305")]
    WebSearch20250305,
    #[serde(rename = "web_search_20260209")]
    WebSearch20260209,
    #[serde(rename = "web_search_20260318")]
    WebSearch20260318,
}

/// Which sources contribute to the set of URLs web fetch may fetch.
///
/// Each key is a tagged variant: ``user_input`` is ``all`` or ``none``; the
/// two tool filters are ``all``, ``none``, ``only`` (only the named tools'
/// results) or ``except`` (every result but the named tools'). A named tool
/// must be declared in this request's ``tools[]``.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebFetchUrlSources {
    /// Which client tools' results contribute fetchable URLs: "all", "none", or an only or
    /// except list of client tool names from tools[].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_tool_results: Option<ToolResults>,
    /// Which server tools' results contribute fetchable URLs: "all", "none", or an only or
    /// except list of server tool names from tools[]; only web_search and web_fetch results ever
    /// contribute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_tool_results: Option<ToolResults>,
    /// Whether URLs in user messages are fetchable: "all" or "none".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_input: Option<UserInput>,
}

/// Which client tools' results contribute fetchable URLs: "all", "none", or an only or
/// except list of client tool names from tools[].
///
/// Which server tools' results contribute fetchable URLs: "all", "none", or an only or
/// except list of server tool names from tools[]; only web_search and web_fetch results ever
/// contribute.
///
/// The ``url_sources`` variant under which a source contributes in
/// full: every result of the tool filter's source, or all user input.
///
/// The ``url_sources`` variant under which a source contributes nothing:
/// no result of the tool filter's source, or no user input.
///
/// The tool filter variant under which only the named tools' results
/// contribute.
///
/// The tool filter variant under which every result but the named
/// tools' contributes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ToolResults {
    #[serde(rename = "type")]
    pub tool_results_type: ClientToolResultsType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<WebFetchUrlSourceToolReference>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ClientToolResultsType {
    All,
    Except,
    Only,
    #[serde(rename = "none")]
    TypeNone,
}

/// One entry of a tool filter's ``tools``: it must name a tool declared
/// in this request's ``tools[]``.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct WebFetchUrlSourceToolReference {
    pub name: String,
    #[serde(rename = "type")]
    pub web_fetch_url_source_tool_reference_type: ToolReferenceType,
}

/// Whether URLs in user messages are fetchable: "all" or "none".
///
/// The ``url_sources`` variant under which a source contributes in
/// full: every result of the tool filter's source, or all user input.
///
/// The ``url_sources`` variant under which a source contributes nothing:
/// no result of the tool filter's source, or no user input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct UserInput {
    #[serde(rename = "type")]
    pub user_input_type: UserInputType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum UserInputType {
    All,
    #[serde(rename = "none")]
    TypeNone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct UserLocation {
    /// The city of the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    /// The two letter [ISO country code](https://en.wikipedia.org/wiki/ISO_3166-1_alpha-2) of
    /// the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The region of the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// The [IANA timezone](https://nodatime.org/TimeZones) of the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(rename = "type")]
    pub user_location_type: UserLocationType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum UserLocationType {
    Approximate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Message {
    /// Information about the container used in this request.
    ///
    /// This will be non-null if a container tool (e.g. code execution) was used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<Container>,
    /// Content generated by the model.
    ///
    /// This is an array of content blocks, each of which has a `type` that determines its
    /// shape.
    ///
    /// Example:
    ///
    /// ```json
    /// [{"type": "text", "text": "Hi, I'm Claude."}]
    /// ```
    ///
    /// If the request input `messages` ended with an `assistant` turn, then the response
    /// `content` will continue directly from that last turn. You can use this to constrain the
    /// model's output.
    ///
    /// For example, if the input `messages` were:
    /// ```json
    /// [
    /// {"role": "user", "content": "What's the Greek name for Sun? (A) Sol (B) Helios (C)
    /// Sun"},
    /// {"role": "assistant", "content": "The best answer is ("}
    /// ]
    /// ```
    ///
    /// Then the response `content` might be:
    ///
    /// ```json
    /// [{"type": "text", "text": "B)"}]
    /// ```
    pub content: Vec<ContentBlock>,
    /// Request-level diagnostics. `null` when the request did not supply `diagnostics`, or when
    /// it did and no prompt-cache divergence was detected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Diagnostics>,
    /// Unique object identifier.
    ///
    /// The format and length of IDs may change over time.
    pub id: String,
    pub model: String,
    /// Conversational role of the generated message.
    ///
    /// This will always be `"assistant"`.
    pub role: ResponseRole,
    /// Structured information about why model output stopped.
    ///
    /// This is `null` when the `stop_reason` has no additional detail to report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_details: Option<RefusalStopDetails>,
    /// The reason that we stopped.
    ///
    /// This may be one the following values:
    /// * `"end_turn"`: the model reached a natural stopping point
    /// * `"max_tokens"`: we exceeded the requested `max_tokens` or the model's maximum
    /// * `"stop_sequence"`: one of your provided custom `stop_sequences` was generated
    /// * `"tool_use"`: the model invoked one or more tools
    /// * `"pause_turn"`: we paused a long-running turn. You may provide the response back as-is
    /// in a subsequent request to let the model continue.
    /// * `"refusal"`: when streaming classifiers intervene to handle potential policy violations
    /// * `"model_context_window_exceeded"`: we exceeded the model's context window
    ///
    /// In non-streaming mode this value is always non-null. In streaming mode, it is null in the
    /// `message_start` event and non-null otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<StopReason>,
    /// Which custom stop sequence was generated, if any.
    ///
    /// This value will be a non-null string if one of your custom stop sequences was generated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequence: Option<String>,
    /// Object type.
    ///
    /// For Messages, this is always `"message"`.
    #[serde(rename = "type")]
    pub message_type: ResponseType,
    /// Billing and rate-limit usage.
    ///
    /// Anthropic's API bills and rate-limits by token counts, as tokens represent the underlying
    /// cost to our systems.
    ///
    /// Under the hood, the API transforms requests into a format suitable for the model. The
    /// model's output then goes through a parsing stage before becoming an API response. As a
    /// result, the token counts in `usage` will not match one-to-one with the exact visible
    /// content of an API request or response.
    ///
    /// For example, `output_tokens` will be non-zero, even for an empty string response from
    /// Claude.
    ///
    /// Total input tokens in a request is the summation of `input_tokens`,
    /// `cache_creation_input_tokens`, and `cache_read_input_tokens`.
    pub usage: Usage,
}

/// Information about the container used in the request (for the code execution tool)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Container {
    /// The time at which the container will expire.
    pub expires_at: String,
    /// Identifier for the container used in this request
    pub id: String,
    /// Skills loaded in the container
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<ContainerSkill>>,
}

/// A skill that was loaded in a container (response model).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ContainerSkill {
    /// Skill ID
    pub skill_id: String,
    /// Type of skill - either 'anthropic' (built-in) or 'custom' (user-defined)
    #[serde(rename = "type")]
    pub container_skill_type: SkillType,
    /// The resolved version: a skill version ID for custom skills.
    pub version: String,
}

/// Response model for a file uploaded to the container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ContentBlock {
    /// Citations supporting the text block.
    ///
    /// The type of citation returned will depend on the type of document being cited. Citing a
    /// PDF results in `page_location`, plain text results in `char_location`, and content
    /// document results in `content_block_location`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<ResponseLocationCitation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(rename = "type")]
    pub content_block_type: ContentBlockType,
    /// A value used to verify that this thinking block was generated by Claude when it is passed
    /// back to the API.
    ///
    /// This is an opaque field and should not be interpreted or parsed. When passing thinking
    /// blocks back to the API (required when using tools with extended thinking), pass them back
    /// exactly as received, with this field intact.
    ///
    /// See [extended
    /// thinking](https://platform.claude.com/docs/en/build-with-claude/extended-thinking) for
    /// details.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The text of Claude's thinking process for this block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// The contents of this redacted thinking block, returned when portions of the model's
    /// thinking were safety-redacted. This field is opaque and encrypted, with no readable
    /// content.
    ///
    /// Pass `redacted_thinking` blocks back to the API unchanged when continuing a multi-turn
    /// conversation.
    ///
    /// See [extended
    /// thinking](https://platform.claude.com/docs/en/build-with-claude/extended-thinking#redacted-thinking-blocks)
    /// for details.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<Caller>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[ts(type = "unknown")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// For a toolset member tool_use, the toolset family.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolset_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<ContentBlockContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ResponseLocationCitation {
    /// The full text of the cited block range, concatenated.
    ///
    /// Always equals the contents of `content[start_block_index:end_block_index]` joined
    /// together. The text block is the minimal citable unit; this field is never a substring of
    /// a single block. Not counted toward output tokens, and not counted toward input tokens
    /// when sent back in subsequent turns.
    pub cited_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_char_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_char_index: Option<i64>,
    #[serde(rename = "type")]
    pub response_location_citation_type: CitationType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_page_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_page_number: Option<i64>,
    /// Exclusive 0-based end index of the cited block range in the source's `content` array.
    ///
    /// Always greater than `start_block_index`; a single-block citation has `end_block_index =
    /// start_block_index + 1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_block_index: Option<i64>,
    /// 0-based index of the first cited block in the source's `content` array.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_block_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_index: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// 0-based index of the cited search result among all `search_result` content blocks in the
    /// request, in the order they appear across messages and tool results.
    ///
    /// Counted separately from `document_index`; server-side web search results are not included
    /// in this count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_result_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum ContentBlockContent {
    Response(Response),
    ResponseWebSearchResultBlockArray(Vec<ResponseWebSearchResultBlock>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ResponseWebSearchResultBlock {
    pub encrypted_content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_age: Option<String>,
    pub title: String,
    #[serde(rename = "type")]
    pub response_web_search_result_block_type: TentacledType,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum TentacledType {
    #[serde(rename = "web_search_result")]
    WebSearchResult,
}

/// The output and exit code of Python code that Claude ran with the code execution tool,
/// with standard output in encrypted form.
///
/// The API returns this block in place of `code_execution_result` when the code called the
/// web search tool.
///
/// See the [programmatic tool calling
/// guide](https://platform.claude.com/docs/en/agents-and-tools/tool-use/programmatic-tool-calling)
/// to learn more about programmatic tool calling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ToolResultErrorCode>,
    #[serde(rename = "type")]
    pub response_type: RequestWebSearchToolResultErrorType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<ResponseWebSearchToolResultErrorContent>,
    /// ISO 8601 timestamp when the content was retrieved
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrieved_at: Option<String>,
    /// Fetched content URL
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_type: Option<FileType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_file_update: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_lines: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_references: Option<Vec<ResponseToolReferenceBlock>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export_to = "anthropic/")]
pub enum ResponseWebSearchToolResultErrorContent {
    PurpleString(String),
    ResponseCodeExecutionOutputBlockArray(Vec<ResponseCodeExecutionOutputBlock>),
    ResponseDocumentBlock(ResponseDocumentBlock),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ResponseCodeExecutionOutputBlock {
    pub file_id: String,
    #[serde(rename = "type")]
    pub response_code_execution_output_block_type: FluffyType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ResponseDocumentBlock {
    /// Citation configuration for the document
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<ResponseCitationsConfig>,
    pub source: ResponseDocumentBlockSource,
    /// The title of the document
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(rename = "type")]
    pub response_document_block_type: RequestDocumentBlockType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ResponseCitationsConfig {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ResponseDocumentBlockSource {
    pub data: String,
    pub media_type: FluffyMediaType,
    #[serde(rename = "type")]
    pub source_type: StickyType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum StickyType {
    Base64,
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ResponseToolReferenceBlock {
    pub tool_name: String,
    #[serde(rename = "type")]
    pub response_tool_reference_block_type: ToolReferenceType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ContentBlockType {
    #[serde(rename = "bash_code_execution_tool_result")]
    BashCodeExecutionToolResult,
    #[serde(rename = "code_execution_tool_result")]
    CodeExecutionToolResult,
    #[serde(rename = "container_upload")]
    ContainerUpload,
    #[serde(rename = "redacted_thinking")]
    RedactedThinking,
    #[serde(rename = "server_tool_use")]
    ServerToolUse,
    Text,
    #[serde(rename = "text_editor_code_execution_tool_result")]
    TextEditorCodeExecutionToolResult,
    Thinking,
    #[serde(rename = "tool_search_tool_result")]
    ToolSearchToolResult,
    #[serde(rename = "tool_use")]
    ToolUse,
    #[serde(rename = "web_fetch_tool_result")]
    WebFetchToolResult,
    #[serde(rename = "web_search_tool_result")]
    WebSearchToolResult,
}

/// Request-level diagnostics: why the prompt cache could not fully reuse
/// the prefix of the request named by `diagnostics.previous_message_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Diagnostics {
    /// Explains why the prompt cache could not fully reuse the prefix from the request
    /// identified by `diagnostics.previous_message_id`. `null` means diagnosis is still pending
    /// — the response was serialized before the background comparison completed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_miss_reason: Option<CacheMiss>,
}

/// A `cache_miss_reason` for a request whose `model` or `speed` differs from the previous
/// request's.
///
/// See the [cache diagnostics
/// guide](https://platform.claude.com/docs/en/build-with-claude/cache-diagnostics#cache-miss-reason-types)
/// to learn what to change for each reason.
///
/// A `cache_miss_reason` for a request whose `system` differs from the previous request's.
///
/// See the [cache diagnostics
/// guide](https://platform.claude.com/docs/en/build-with-claude/cache-diagnostics#cache-miss-reason-types)
/// to learn what to change for each reason.
///
/// A `cache_miss_reason` for a request whose `tools` differ from the previous request's, for
/// example because tools were added, removed, or reordered.
///
/// See the [cache diagnostics
/// guide](https://platform.claude.com/docs/en/build-with-claude/cache-diagnostics#cache-miss-reason-types)
/// to learn what to change for each reason.
///
/// A `cache_miss_reason` for a request whose `messages` differ from the previous request's
/// in an earlier entry, instead of only having entries appended. The `model`, `system`, and
/// `tools` match.
///
/// See the [cache diagnostics
/// guide](https://platform.claude.com/docs/en/build-with-claude/cache-diagnostics#cache-miss-reason-types)
/// to learn what to change for each reason.
///
/// A `cache_miss_reason` for when the API doesn't have a stored record of the request that
/// `diagnostics.previous_message_id` references.
///
/// This doesn't mean that this request changed.
///
/// See the [cache diagnostics
/// guide](https://platform.claude.com/docs/en/build-with-claude/cache-diagnostics#cache-miss-reason-types)
/// to learn what to change for each reason.
///
/// A `cache_miss_reason` for when the API can't give a diagnosis. The request itself was
/// processed normally.
///
/// This includes a request whose `model`, `system`, and `tools` match the previous request's
/// but whose other prompt-affecting parameters, such as `thinking` or `tool_choice`,
/// differ.
///
/// See the [cache diagnostics
/// guide](https://platform.claude.com/docs/en/build-with-claude/cache-diagnostics#cache-miss-reason-types)
/// to learn what to change for each reason.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CacheMiss {
    /// Approximate number of input tokens that would have been read from cache had the prefix
    /// matched the previous request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_missed_input_tokens: Option<i64>,
    #[serde(rename = "type")]
    pub cache_miss_type: CacheMissModelChangedType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum CacheMissModelChangedType {
    #[serde(rename = "messages_changed")]
    MessagesChanged,
    #[serde(rename = "model_changed")]
    ModelChanged,
    #[serde(rename = "previous_message_not_found")]
    PreviousMessageNotFound,
    #[serde(rename = "system_changed")]
    SystemChanged,
    #[serde(rename = "tools_changed")]
    ToolsChanged,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ResponseType {
    Message,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ResponseRole {
    Assistant,
}

/// Structured information about a refusal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct RefusalStopDetails {
    /// The policy category that triggered the refusal.
    ///
    /// `null` when the refusal doesn't map to a named category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<RefusalCategory>,
    /// Human-readable explanation of the refusal.
    ///
    /// This text is not guaranteed to be stable. `null` when no explanation is available for the
    /// category.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(rename = "type")]
    pub stop_details_type: RefusalStopDetailsType,
}

/// The request could enable cyber harm, such as malware or exploit development. Benign
/// cybersecurity work can also trigger this category.
///
/// The request could enable biological harm, such as dangerous lab methods. Beneficial life
/// sciences work can also trigger this category.
///
/// The request could assist the development of competing AI models, which is restricted
/// under [Anthropic's commercial terms](https://www.anthropic.com/legal/commercial-terms).
/// Benign machine learning work can also trigger this category.
///
/// The request asks the model to reproduce its internal reasoning in the response text. To
/// get reasoning in a structured form instead, use [adaptive
/// thinking](https://platform.claude.com/docs/en/build-with-claude/adaptive-thinking).
///
/// The request could be related to an area that was determined as harmful. Benign work might
/// sometimes trigger this category.
///
/// The request could help with research aimed at breaking widely used cryptography deployed
/// in real-world systems, including legacy or deprecated schemes, or at solving the math
/// problems that this cryptography relies on. Benign math and cybersecurity work can also
/// trigger this category.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum RefusalCategory {
    Bio,
    Cryptanalysis,
    Cyber,
    #[serde(rename = "frontier_llm")]
    FrontierLlm,
    #[serde(rename = "general_harms")]
    GeneralHarms,
    #[serde(rename = "reasoning_extraction")]
    ReasoningExtraction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum RefusalStopDetailsType {
    Refusal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum StopReason {
    #[serde(rename = "end_turn")]
    EndTurn,
    #[serde(rename = "max_tokens")]
    MaxTokens,
    #[serde(rename = "model_context_window_exceeded")]
    ModelContextWindowExceeded,
    #[serde(rename = "pause_turn")]
    PauseTurn,
    Refusal,
    #[serde(rename = "stop_sequence")]
    StopSequence,
    #[serde(rename = "tool_use")]
    ToolUse,
}

/// Billing and rate-limit usage.
///
/// Anthropic's API bills and rate-limits by token counts, as tokens represent the underlying
/// cost to our systems.
///
/// Under the hood, the API transforms requests into a format suitable for the model. The
/// model's output then goes through a parsing stage before becoming an API response. As a
/// result, the token counts in `usage` will not match one-to-one with the exact visible
/// content of an API request or response.
///
/// For example, `output_tokens` will be non-zero, even for an empty string response from
/// Claude.
///
/// Total input tokens in a request is the summation of `input_tokens`,
/// `cache_creation_input_tokens`, and `cache_read_input_tokens`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct Usage {
    /// Breakdown of cached tokens by TTL
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<CacheCreation>,
    /// The number of input tokens used to create the cache entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<i64>,
    /// The number of input tokens read from the cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<i64>,
    /// The geographic region where inference was performed for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_geo: Option<String>,
    /// The number of input tokens which were used.
    pub input_tokens: i64,
    /// The number of output tokens which were used.
    pub output_tokens: i64,
    /// Breakdown of output tokens by category.
    ///
    /// `output_tokens` remains the inclusive, authoritative total used for billing.
    /// This object provides a read-only decomposition for observability — for example,
    /// how many of the billed output tokens were spent on internal reasoning that may
    /// have been summarized before being returned to you.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens_details: Option<OutputTokensDetails>,
    /// The number of server tool requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_tool_use: Option<ServerToolUsage>,
    /// If the request used the priority, standard, or batch tier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTierServiceTier>,
    /// The inference speed mode used for this request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<Speed>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct CacheCreation {
    /// The number of input tokens used to create the 1 hour cache entry.
    #[serde(rename = "ephemeral_1h_input_tokens")]
    pub ephemeral_1_h_input_tokens: i64,
    /// The number of input tokens used to create the 5 minute cache entry.
    #[serde(rename = "ephemeral_5m_input_tokens")]
    pub ephemeral_5_m_input_tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct OutputTokensDetails {
    /// Number of output tokens the model generated as internal reasoning, including
    /// the thinking-block delimiter tokens.
    ///
    /// Reflects the raw reasoning the model produced, not the (possibly shorter)
    /// summarized thinking text returned in the response body. It may differ from the model's
    /// exact
    /// generation count by a small number of tokens. Always ≤ `output_tokens`;
    /// `output_tokens - thinking_tokens` approximates the non-reasoning output.
    pub thinking_tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export_to = "anthropic/")]
pub struct ServerToolUsage {
    /// The number of web fetch tool requests.
    pub web_fetch_requests: i64,
    /// The number of web search tool requests.
    pub web_search_requests: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export_to = "anthropic/")]
pub enum ServiceTierServiceTier {
    Batch,
    Priority,
    Standard,
}
