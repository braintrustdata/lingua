mod stream;
#[cfg(test)]
mod tests;
mod voice;
pub use stream::{
    TrajectoryCollector, TrajectoryEvent, TrajectoryStream, TrajectoryView, TurnView, WorkView,
};

use crate::UniversalUsage;
use crate::processing::import::{
    HistoryItem, HistoryMessage, HistoryRole, ImportValue, ImportedSpan, OpaqueItem, SharedHistory,
    SpanContext, VoicePayload, is_instruction,
};
use crate::processing::message_dedup_hash;
use crate::serde_json as json;
use crate::universal::trajectory::{
    Agent, AgentResponse, LLMAnalysis, Recording, Scope, ToolResult, Trajectory, Turn, Work,
    WorkStep,
};
use crate::universal::{AssistantContent, AssistantContentPart, Message};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportFailure {
    pub root_span_id: String,
    pub span_id: String,
    pub message: String,
}

impl ImportFailure {
    fn from_context(context: &SpanContext, message: String) -> Result<Self> {
        Ok(Self {
            root_span_id: context
                .root_span_id
                .clone()
                .ok_or_else(|| format!("Cannot identify failed span: {message}"))?,
            span_id: context
                .id
                .clone()
                .ok_or_else(|| format!("Cannot identify failed span: {message}"))?,
            message,
        })
    }
}

#[derive(Debug, Clone)]
pub struct PreparedSpan {
    id: String,
    root_span_id: String,
    group_root_span_id: Option<Arc<str>>,
    span_id: String,
    start: DateTime<Utc>,
    source: SpanContext,
    /// Without the messages that are only history if they are in `shared`.
    input: Vec<RequestMessage>,
    shared: Option<SharedInput>,
    bounds: InputBounds,
    input_keys: Vec<u64>,
    standalone_request: bool,
    output: Vec<Message>,
    opaque_input: Vec<OpaqueItem>,
    opaque_output: Vec<OpaqueItem>,
    interruption_offsets: Vec<usize>,
    usage: Option<UniversalUsage>,
    tool_result: Option<ToolResult>,
    failure: Option<ImportFailure>,
    warnings: Vec<String>,
    voice: VoicePayload,
}

#[derive(Debug, Clone)]
struct RequestMessage {
    message: Arc<Message>,
    history_index: Option<usize>,
    context: bool,
    current: bool,
    history_only: bool,
}

/// A request whose messages are stored outside of it.
#[derive(Clone)]
struct SharedInput {
    history: Arc<dyn SharedHistory>,
    ids: Box<[u32]>,
}

impl std::fmt::Debug for SharedInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedInput")
            .field("ids", &self.ids)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy)]
struct InputBounds {
    /// Index after the last assistant message.
    history_end: usize,
    /// Index after the last assistant message before the last user message.
    current_start: usize,
}

impl InputBounds {
    fn input<'a>(
        self,
        messages: impl Iterator<Item = &'a HistoryMessage>,
        analysis: bool,
        include_history: bool,
    ) -> Vec<RequestMessage> {
        let mut input = Vec::new();
        let mut keys = 0;
        for (index, item) in messages.enumerate() {
            let context = item.is_context();
            let request = analysis
                || (index >= self.current_start
                    && !matches!(item.role, HistoryRole::Tool | HistoryRole::Assistant))
                || item.role == HistoryRole::Instruction;
            if request || include_history {
                input.push(RequestMessage {
                    message: item.message.clone(),
                    history_index: (!context).then_some(keys),
                    context,
                    current: index >= self.history_end,
                    history_only: !request,
                });
            }
            keys += usize::from(!context);
        }
        input
    }
}

impl PreparedSpan {
    pub fn new(mut span: ImportedSpan) -> Result<Self> {
        let context: HashSet<_> = span.context_messages.iter().copied().collect();
        let messages: Vec<_> = std::mem::take(&mut span.input)
            .into_iter()
            .enumerate()
            .map(|(index, message)| {
                let context = context.contains(&index);
                let interruption = span.interruption_messages.contains(&index);
                HistoryMessage::new(message, context, interruption)
            })
            .collect();
        Self::prepare(span, &messages.iter().collect::<Vec<_>>(), None)
    }

    pub fn from_history<V: ImportValue>(
        mut span: ImportedSpan,
        history: &Arc<dyn SharedHistory>,
        ids: &[u32],
        input: impl FnOnce() -> V,
    ) -> Option<Result<Self>> {
        let entries: Vec<_> = ids.iter().map(|&id| history.item(id)).collect();
        if !span.input.is_empty()
            || span.header.kind != "llm"
            || span.header.compaction.is_some()
            || span.header.voice.schema_version.is_some()
            || !HistoryItem::can_reuse(&entries, input)
            || !entries.iter().any(|x| !x.messages.is_empty())
            || (entries.iter().any(|x| !x.errors.is_empty())
                && entries.iter().all(|x| x.opaque.is_empty()))
        {
            return None;
        }
        let mut messages = Vec::with_capacity(entries.len());
        let mut warnings = Vec::new();
        for item in &entries {
            span.opaque_input.extend_from_slice(&item.opaque);
            warnings.extend(item.warnings.iter().map(|s| format!("input: {s}")));
            messages.extend(&item.messages);
        }
        warnings.extend(
            entries
                .iter()
                .flat_map(|item| &item.errors)
                .map(|s| format!("input: {s}")),
        );
        warnings.append(&mut span.warnings);
        span.warnings = warnings;
        let shared = SharedInput {
            history: history.clone(),
            ids: ids.into(),
        };
        Some(Self::prepare(span, &messages, Some(shared)))
    }

    fn prepare(
        span: ImportedSpan,
        messages: &[&HistoryMessage],
        shared: Option<SharedInput>,
    ) -> Result<Self> {
        let mut source = span.header;
        let id = source.id.take().ok_or("Missing trajectory span id")?;
        let root_span_id = source
            .root_span_id
            .take()
            .ok_or("Missing trajectory root span id")?;
        let span_id = source.span_id.take().unwrap_or_else(|| id.clone());
        let start = source
            .start
            .take()
            .ok_or_else(|| format!("Missing or invalid timestamp for trajectory span {id}"))?;
        let assistant = |message: &&HistoryMessage| message.role == HistoryRole::Assistant;
        let last_user = messages
            .iter()
            .rposition(|message| message.role == HistoryRole::User && !message.context);
        let bounds = InputBounds {
            history_end: messages
                .iter()
                .rposition(assistant)
                .map_or(0, |index| index + 1),
            current_start: messages[..last_user.unwrap_or(messages.len())]
                .iter()
                .rposition(assistant)
                .map_or(0, |index| index + 1),
        };
        let standalone_request = messages
            .iter()
            .all(|message| matches!(message.role, HistoryRole::User | HistoryRole::Instruction));
        let mut input_keys = Vec::with_capacity(messages.len());
        let mut interruption_offsets = Vec::new();
        for (index, message) in messages.iter().enumerate() {
            if index >= bounds.current_start && message.interruption {
                interruption_offsets.push(input_keys.len());
            }
            if !message.is_context() {
                input_keys.push(message.key);
            }
        }
        let input = bounds.input(
            messages.iter().copied(),
            source.analysis,
            source.kind == "llm" && shared.is_none(),
        );
        let failure = (!span.errors.is_empty()).then(|| ImportFailure {
            root_span_id: root_span_id.clone(),
            span_id: id.clone(),
            message: span.errors.join("; "),
        });
        Ok(Self {
            id,
            root_span_id,
            group_root_span_id: None,
            span_id,
            start,
            source,
            input,
            shared,
            bounds,
            output: span.output,
            opaque_input: span.opaque_input,
            opaque_output: span.opaque_output,
            input_keys,
            standalone_request,
            interruption_offsets,
            usage: span.usage,
            tool_result: span.tool_result,
            failure,
            warnings: span.warnings,
            voice: span.voice,
        })
    }

    /// Adds the messages that are only history to the input.
    fn load_history(&mut self) {
        if let Some(SharedInput { history, ids }) = self.shared.take() {
            let messages = ids.iter().flat_map(|&id| &history.item(id).messages);
            self.input = self.bounds.input(messages, self.source.analysis, true);
        }
    }

    fn release_payload(&mut self) {
        self.input = Vec::new();
        self.shared = None;
        self.input_keys = Vec::new();
        self.output = Vec::new();
        self.interruption_offsets = Vec::new();
        self.usage = None;
        self.tool_result = None;
        self.source.error = None;
        self.voice = VoicePayload::default();
    }

    fn trajectory_root_span_id(&self) -> &str {
        self.group_root_span_id
            .as_deref()
            .unwrap_or(&self.root_span_id)
    }

    fn current_input(&self, initial_request: bool) -> impl Iterator<Item = &RequestMessage> {
        self.input.iter().filter(move |input| {
            !input.history_only
                && (initial_request || input.current || input.context)
                && !matches!(
                    *input.message,
                    Message::Tool { .. } | Message::Assistant { .. }
                )
        })
    }

    fn has_request(&self, initial_request: bool) -> bool {
        self.current_input(initial_request)
            .any(|input| matches!(*input.message, Message::User { .. }) && !input.context)
    }

    fn kind(&self) -> &str {
        &self.source.kind
    }
    fn is_scorer(&self) -> bool {
        self.kind() == "score" || self.source.scorer
    }
    fn usage(&self) -> Option<UniversalUsage> {
        self.usage.clone()
    }
    fn response(&self) -> AgentResponse {
        let mut parts = Vec::new();
        for message in &self.output {
            if let Message::Assistant { content, .. } = message {
                match content {
                    AssistantContent::String(text) => parts.push(AssistantContentPart::Text(
                        crate::universal::TextContentPart {
                            text: text.clone(),
                            encrypted_content: None,
                            cache_control: None,
                            provider_options: None,
                        },
                    )),
                    AssistantContent::Array(content) => parts.extend(content.iter().cloned()),
                }
            }
        }
        AgentResponse {
            response: Some(AssistantContent::Array(parts)),
            opaque_input: self.opaque_input.clone(),
            opaque_output: self.opaque_output.clone(),
            usage: self.usage(),
            start_time: Some(self.start),
            end_time: self.source.end,
        }
    }

    fn has_final_response(&self) -> bool {
        if self.source.error.is_some() {
            return false;
        }
        let mut has_response = false;
        for message in &self.output {
            let Message::Assistant { content, .. } = message else {
                continue;
            };
            match content {
                AssistantContent::String(text) => has_response |= !text.trim().is_empty(),
                AssistantContent::Array(parts) => {
                    for part in parts {
                        match part {
                            AssistantContentPart::ToolCall {
                                provider_executed, ..
                            } => {
                                if *provider_executed != Some(true) {
                                    return false;
                                }
                            }
                            AssistantContentPart::ToolDiscoveryCall { execution, .. } => {
                                if execution.as_deref() != Some("server") {
                                    return false;
                                }
                            }
                            AssistantContentPart::ToolResult { .. }
                            | AssistantContentPart::Reasoning { .. } => {}
                            AssistantContentPart::Text(text) => {
                                has_response |= !text.text.trim().is_empty();
                            }
                            AssistantContentPart::File { .. }
                            | AssistantContentPart::Program { .. }
                            | AssistantContentPart::ProgramOutput { .. } => has_response = true,
                        }
                    }
                }
            }
        }
        has_response
    }
}

fn message_keys(messages: &[Message]) -> Vec<u64> {
    messages
        .iter()
        .filter(|message| !is_instruction(message))
        .map(message_dedup_hash)
        .collect()
}

#[derive(Clone, Default)]
struct Ownership {
    turn: Option<String>,
    voice_turn: Option<String>,
    tool: Option<usize>,
    compaction: Option<usize>,
    skipped: bool,
}

fn ownership(
    index: usize,
    spans: &[PreparedSpan],
    parents: &[Option<usize>],
    resolved: &mut HashMap<usize, Ownership>,
    visiting: &mut HashSet<usize>,
) -> Result<Ownership> {
    if let Some(value) = resolved.get(&index) {
        return Ok(value.clone());
    }
    if !visiting.insert(index) {
        return Err(format!(
            "Cycle in trajectory span parents at {}",
            spans[index].id
        ));
    }
    let span = &spans[index];
    let mut result = Ownership::default();
    if let Some(parent) = parents[index] {
        result = ownership(parent, spans, parents, resolved, visiting)?;
        if spans[parent].kind() == "tool" {
            result.tool = Some(parent);
        }
    }
    if span.source.turn.is_some() {
        result.turn.clone_from(&span.source.turn);
    }
    if span.source.voice.turn_id.is_some() {
        result.voice_turn.clone_from(&span.source.voice.turn_id);
    }
    if result.compaction.is_none() && span.source.compaction.is_some() {
        result.compaction = Some(index);
    }
    result.skipped |= span.is_scorer();
    visiting.remove(&index);
    resolved.insert(index, result.clone());
    Ok(result)
}

#[cfg(test)]
fn assemble(
    spans: &[ImportedSpan],
    failures: &[ImportFailure],
    exclude_system: bool,
) -> Result<Vec<Trajectory>> {
    let mut stream = TrajectoryStream::with_failures(
        spans.iter().map(ImportedSpan::header_only).collect(),
        failures.to_vec(),
        exclude_system,
    )?;
    let mut collector = TrajectoryCollector::default();
    while let Some(id) = stream.pending_ids(1).first() {
        let span = spans
            .iter()
            .find(|span| span.header.id.as_ref() == Some(id))
            .unwrap();
        for event in stream.push(span.clone())? {
            collector.push(event)?;
        }
    }
    for event in stream.finish()? {
        collector.push(event)?;
    }
    collector.snapshot()
}
