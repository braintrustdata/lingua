/*!
Universal format definitions - ModelMessage format from Vercel AI SDK.

This module provides a 1:1 Rust implementation of the AI SDK ModelMessage format with:
* ModelMessage - Role-based messaging (system, user, assistant, tool)
* Content parts - Multi-modal content support (text, images, files, reasoning, tool calls)
* Exact JSON serialization compatibility with the AI SDK
* Provider options support
* Universal transformations (message flattening, system extraction)
*/

pub mod convert;
pub mod decision;
pub mod defaults;
pub mod message;
pub mod reasoning;
pub mod request;
pub mod response;
pub mod response_format;
pub mod stream;
pub mod tool_choice;
pub mod tools;
pub mod trajectory;
pub mod transform;

// Re-export main types for convenience
pub use decision::{
    DecisionAnswer, DecisionChoice, DecisionChoiceProbability, DecisionInput,
    DecisionLevelProbability, DecisionPriority, DecisionQuestion, DecisionQuestionKind,
    DecisionResult, DecisionScoreLevel, DecisionValue, UniversalDecisionRequest,
    UniversalDecisionResponse,
};
pub use defaults::*;
pub use message::*;
pub use request::{
    ConversationReference, ConversationReferenceType, JsonSchemaConfig, ReasoningCanonical,
    ReasoningConfig, ReasoningEffort, ResponseFormatConfig, ResponseFormatType, SummaryMode,
    TokenBudget, ToolChoiceConfig, ToolChoiceMode, UniversalParams, UniversalRequest,
    parse_stop_sequences,
};
pub use response::{
    FinishReason, InputTokenDetails, ModalityTokenCount, OutputTokenDetails, ParsableResponseInfo,
    ResponseRequirement, ServedInfo, ServedServiceTier, ServedSpeed, TokenBreakdown, TokenModality,
    UniversalResponse, UniversalUsage,
};
pub use stream::{
    UniversalReasoningDelta, UniversalReasoningSignature, UniversalStreamChoice,
    UniversalStreamChunk, UniversalStreamDelta, UniversalToolCallDelta, UniversalToolFunctionDelta,
};
pub use tools::{
    BuiltinToolProvider, UniversalTool, UniversalToolType, tools_to_openai_chat_value,
    tools_to_responses_value,
};
pub use trajectory::{
    Agent, AgentResponse, Compaction, EvidenceField, EvidencePart, Finding, FindingEvidence,
    FindingSeverity, LLMAnalysis, OpaqueItem, Scope, Section, ToolResult, Trajectory, Turn, Work,
    WorkStep,
};
pub use transform::{extract_system_messages, flatten_consecutive_messages};
