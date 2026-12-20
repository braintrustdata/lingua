use super::*;
use crate::universal::{ToolContentPart, UserContent, UserContentPart};
use indexmap::IndexMap;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct TrajectoryScope {
    pub root_span_id: String,
    pub owner_span_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TrajectoryEvent {
    Start {
        scope: TrajectoryScope,
        trajectory: Trajectory,
    },
    Turn {
        scope: TrajectoryScope,
        id: String,
        turn: Box<Turn>,
    },
    Request {
        scope: TrajectoryScope,
        id: String,
        request_id: String,
        request: Vec<Message>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[ts(as = "Option<Vec<OpaqueItem>>", optional)]
        opaque_request: Vec<OpaqueItem>,
    },
    Work {
        scope: TrajectoryScope,
        id: String,
        position: usize,
        step: WorkStep,
    },
    Response {
        scope: TrajectoryScope,
        id: String,
        response_id: Option<String>,
        response: Option<Box<AgentResponse>>,
        end_time: Option<DateTime<Utc>>,
        model: Option<String>,
    },
    EndTime {
        scope: TrajectoryScope,
        id: String,
        end_time: Option<DateTime<Utc>>,
    },
    Interrupted {
        scope: TrajectoryScope,
        id: String,
    },
    Recording {
        scope: TrajectoryScope,
        recording: Recording,
    },
    Failure {
        root_span_id: String,
        span_id: String,
        message: String,
    },
    Warning {
        root_span_id: String,
        span_id: String,
        message: String,
    },
    Done,
}

#[derive(Debug, Clone)]
struct VoiceTurnState {
    started: bool,
    remaining: usize,
    /// Keyed by each user turn's start and index, so fragments stay in spoken order.
    fragments: BTreeMap<(DateTime<Utc>, usize), VoiceFragment>,
    /// The response so far, with the id of the last span that added to it.
    response: Option<(String, AgentResponse)>,
}

/// What one user turn said, merged into a voice turn's request.
#[derive(Debug, Clone)]
struct VoiceFragment {
    own: bool,
    request: Vec<Message>,
    opaque_request: Vec<OpaqueItem>,
}

impl VoiceTurnState {
    fn request(&self) -> (Vec<Message>, Vec<OpaqueItem>) {
        let fragments = self.fragments.values();
        let opaque_request = fragments
            .clone()
            .flat_map(|fragment| fragment.opaque_request.clone())
            .collect();
        let messages: Vec<&Message> = fragments.flat_map(|fragment| &fragment.request).collect();
        let text_only = messages.iter().all(|message| match message {
            Message::User {
                content: UserContent::Array(parts),
            } => parts
                .iter()
                .all(|part| matches!(part, UserContentPart::Text(_))),
            message => matches!(message, Message::User { .. }),
        });
        if self.fragments.len() == 1 || !text_only {
            return (messages.into_iter().cloned().collect(), opaque_request);
        }
        let parts: Vec<&str> = messages.into_iter().flat_map(voice::user_text).collect();
        let text = voice::join_fragments(&parts);
        let request = (!text.is_empty())
            .then(|| Message::User {
                content: UserContent::String(text),
            })
            .into_iter()
            .collect();
        (request, opaque_request)
    }
}

#[derive(Default)]
struct TurnState {
    id: Option<String>,
    previous_id: Option<String>,
    history: Vec<u64>,
    tool_results: IndexMap<String, Option<Box<TrajectoryEvent>>>,
    explicit: Option<String>,
    completed: HashMap<String, Vec<CompletedTurn>>,
    request_found: bool,
    request_model: Option<String>,
    candidate_model: Option<String>,
    candidate: Option<(usize, usize)>,
    position: usize,
    end_time: Option<DateTime<Utc>>,
    unfinished: bool,
}

impl TurnState {
    fn record_results(&mut self, scope: &TrajectoryScope, span: &PreparedSpan) {
        fn call_id(part: &ToolContentPart) -> &String {
            match part {
                ToolContentPart::ToolResult(result) => &result.tool_call_id,
                ToolContentPart::ToolDiscoveryResult(result) => &result.tool_call_id,
            }
        }
        if let Some(tool) = &span.tool_result {
            if let Some(content) = &tool.content {
                for part in content {
                    self.tool_results.insert(call_id(part).clone(), None);
                }
            } else if tool.output.is_some() {
                self.tool_results.insert(span.span_id.clone(), None);
            }
            return;
        }
        for input in &span.input {
            let Message::Tool { content } = input.message.as_ref() else {
                continue;
            };
            for part in content {
                let call = call_id(part);
                if self.tool_results.contains_key(call) {
                    continue;
                }
                let result = ToolResult {
                    input: None,
                    output: None,
                    content: Some(vec![part.clone()]),
                };
                let event = TrajectoryEvent::Work {
                    scope: scope.clone(),
                    id: self.id.clone().unwrap(),
                    position: self.position,
                    step: WorkStep {
                        id: span.id.clone(),
                        span_type: span.kind().into(),
                        name: None,
                        error: None,
                        start_time: span.start,
                        end_time: Some(span.start),
                        work: Work::ToolResult(Box::new(result)),
                        sub_agent: None,
                    },
                };
                self.tool_results
                    .insert(call.clone(), Some(Box::new(event)));
                self.position += 1;
            }
        }
    }

    fn returning_turn(
        &mut self,
        explicit: Option<&str>,
        start: DateTime<Utc>,
    ) -> Option<&mut CompletedTurn> {
        let explicit = explicit?;
        if self.explicit.as_deref() == Some(explicit) {
            return None;
        }
        let turns = self.completed.get_mut(explicit)?;
        let position = turns
            .iter()
            .rposition(|turn| turn.start <= start)
            .unwrap_or(0);
        Some(&mut turns[position])
    }
}

struct CompletedTurn {
    id: String,
    start: DateTime<Utc>,
    position: usize,
    end_time: Option<DateTime<Utc>>,
    unfinished: bool,
    model: Option<String>,
}

impl CompletedTurn {
    fn end_time(&self) -> Option<DateTime<Utc>> {
        if self.unfinished { None } else { self.end_time }
    }
}

/// Aligns message hashes greedily in occurrence order, preserving omitted history.
/// Input through the last replayed match is context; only unmatched suffix occurrences
/// are fresh. A repeated standalone request must be identified before this alignment.
fn merge_history(history: &[u64], input: &[u64], output: &[u64]) -> (Vec<u64>, Vec<bool>) {
    if history == input {
        let mut v = Vec::with_capacity(input.len() + output.len());
        v.extend_from_slice(input);
        v.extend_from_slice(output);
        return (v, vec![false; input.len()]);
    }
    let mut merged = Vec::with_capacity(history.len() + output.len());
    let mut pending = Vec::new();
    let mut fresh = Vec::with_capacity(input.len());
    let mut cursor = 0;
    let mut matched_input = 0;
    for (index, key) in input.iter().chain(output).enumerate() {
        let found = if index >= input.len() && fresh.iter().any(|fresh| *fresh) {
            None
        } else {
            history[cursor..].iter().position(|old| old == key)
        };
        if index < input.len() {
            fresh.push(found.is_none());
        }
        if let Some(offset) = found {
            if index < input.len() {
                matched_input = index + 1;
            }
            merged.extend_from_slice(&history[cursor..cursor + offset]);
            merged.append(&mut pending);
            merged.push(*key);
            cursor += offset + 1;
        } else {
            pending.push(*key);
        }
    }
    merged.extend_from_slice(&history[cursor..]);
    merged.append(&mut pending);
    fresh[..matched_input].fill(false);
    (merged, fresh)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ScopeKey {
    root_span_id: String,
    tool: Option<usize>,
    compaction: Option<usize>,
}

impl ScopeKey {
    fn new(span: &PreparedSpan, owner: &Ownership) -> Self {
        Self {
            root_span_id: span.trajectory_root_span_id().to_owned(),
            tool: owner.tool,
            compaction: owner.compaction,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Ignored,
    Conversation,
    Analysis,
    Tool,
    ToolBoundary,
    Task { fallback: bool },
    Voice,
}

impl Role {
    fn can_request(self) -> bool {
        matches!(self, Self::Conversation | Self::Task { .. })
    }
}

fn classify_headers(spans: &[PreparedSpan], owners: &HashMap<usize, Ownership>) -> Vec<Role> {
    let mut roles: Vec<_> = spans
        .iter()
        .enumerate()
        .map(|(index, span)| {
            if owners[&index].skipped {
                return Role::Ignored;
            }
            match span.kind() {
                "llm" if span.source.analysis => Role::Analysis,
                "llm" => Role::Conversation,
                "tool" => Role::Tool,
                "task" if !span.source.analysis => Role::Task { fallback: true },
                _ => Role::Ignored,
            }
        })
        .collect();
    let scopes_with_llms: HashSet<_> = spans
        .iter()
        .enumerate()
        .filter_map(|(index, span)| {
            let owner = &owners[&index];
            (roles[index] == Role::Conversation).then(|| ScopeKey::new(span, owner))
        })
        .collect();
    for (index, role) in roles.iter_mut().enumerate() {
        if let Role::Task { fallback } = role {
            let span = &spans[index];
            let owner = &owners[&index];
            *fallback = !scopes_with_llms.contains(&ScopeKey::new(span, owner));
            if !*fallback && span.source.turn.is_none() {
                *role = Role::Ignored;
            }
        }
    }
    roles
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnRelation {
    Unchanged,
    Changed,
}

struct SpanEvidence<'a> {
    span: &'a PreparedSpan,
    role: Role,
    explicit: Option<&'a str>,
    compaction: bool,
    resumed: bool,
}

struct Observation {
    conversation: ConversationObservation,
    initial_request: bool,
    interrupts: bool,
    history: Vec<u64>,
    request_filter: Option<Vec<bool>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestEvidence {
    Absent,
    Replayed,
    New,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConversationObservation {
    Current(RequestEvidence),
    Compaction { has_request: bool },
}

impl ConversationObservation {
    fn has_request(self) -> bool {
        match self {
            Self::Current(request) => request != RequestEvidence::Absent,
            Self::Compaction { has_request } => has_request,
        }
    }
}

fn observe(
    evidence: &SpanEvidence<'_>,
    state: &TurnState,
    previous: Option<&PreparedSpan>,
) -> Observation {
    let span = evidence.span;
    let relation = match (evidence.explicit, state.explicit.as_deref()) {
        (None, _) => TurnRelation::Unchanged,
        (Some(next), Some(current)) if next == current => TurnRelation::Unchanged,
        (Some(_), None) => TurnRelation::Unchanged,
        (Some(_), Some(_)) => TurnRelation::Changed,
    };
    let initial_request = !state.request_found;
    let request_candidate = evidence.role.can_request() && span.has_request(initial_request);
    let repeated_request = request_candidate
        && span.standalone_request
        && evidence.explicit.is_none()
        && state.explicit.is_none()
        && previous.is_some_and(|previous| {
            previous.standalone_request
                && previous.input_keys == span.input_keys
                && previous.source.end.is_some_and(|end| end <= span.start)
        });
    let (history, fresh) = if !evidence.role.can_request() && span.input_keys.is_empty() {
        (Vec::new(), Vec::new())
    } else if repeated_request {
        let mut history = state.history.clone();
        history.extend(&span.input_keys);
        history.extend_from_slice(&span.output_keys);
        (history, vec![true; span.input_keys.len()])
    } else {
        merge_history(&state.history, &span.input_keys, &span.output_keys)
    };
    let mut user_count = 0;
    let mut fresh_user_count = 0;
    for input in span.current_input(initial_request) {
        if matches!(*input.message, Message::User { .. }) && !input.context {
            user_count += 1;
            if input.history_index.is_some_and(|position| fresh[position]) {
                fresh_user_count += 1;
            }
        }
    }
    let interrupts = span.interruption_offsets.iter().any(|offset| {
        fresh
            .get(*offset)
            .is_some_and(|fresh| fresh_user_count == 0 || *fresh)
    });
    let request = match (request_candidate, fresh_user_count, user_count, relation) {
        (false, _, _, _) => RequestEvidence::Absent,
        (true, 0, 1, TurnRelation::Changed) => RequestEvidence::New,
        (true, 0, _, _) => RequestEvidence::Replayed,
        (true, _, _, _) => RequestEvidence::New,
    };
    let conversation = if evidence.compaction {
        ConversationObservation::Compaction {
            has_request: request != RequestEvidence::Absent,
        }
    } else {
        ConversationObservation::Current(request)
    };
    Observation {
        conversation,
        initial_request,
        interrupts,
        history,
        request_filter: (fresh_user_count > 0).then_some(fresh),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundaryAction {
    NewTurn,
    AttachRequest,
    Continue,
}

fn decide(state: &TurnState, observation: &Observation) -> BoundaryAction {
    match (&state.id, observation.conversation) {
        (None, _) | (_, ConversationObservation::Current(RequestEvidence::New)) => {
            BoundaryAction::NewTurn
        }
        (_, conversation) if !state.request_found && conversation.has_request() => {
            BoundaryAction::AttachRequest
        }
        _ => BoundaryAction::Continue,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponseRule {
    IndependentWork,
    OverlappingWork,
    ContinuedConversation,
}

fn decide_response(
    evidence: &SpanEvidence<'_>,
    boundary: BoundaryAction,
    previous: Option<&PreparedSpan>,
) -> ResponseRule {
    let span = evidence.span;
    if !evidence.role.can_request() || (span.input_keys.is_empty() && span.output.is_empty()) {
        return ResponseRule::IndependentWork;
    }
    if boundary == BoundaryAction::NewTurn {
        return ResponseRule::ContinuedConversation;
    }
    if evidence.resumed
        && let Some(previous) = previous.filter(|previous| previous.start > span.start)
    {
        let reply = &previous.output_keys;
        let replays_reply = !reply.is_empty()
            && span
                .input_keys
                .windows(reply.len())
                .any(|window| window == reply);
        if !replays_reply {
            return ResponseRule::OverlappingWork;
        }
    }
    ResponseRule::ContinuedConversation
}

enum Projection {
    Full,
    Grouped,
    Dialogue,
}

pub struct TrajectoryStream {
    spans: Vec<PreparedSpan>,
    grouped_trace_ids: Vec<String>,
    ready: Vec<bool>,
    by_id: HashMap<String, usize>,
    owners: HashMap<usize, Ownership>,
    parents: Vec<Option<usize>>,
    roles: Vec<Role>,
    remaining: BTreeMap<ScopeKey, usize>,
    states: BTreeMap<ScopeKey, TurnState>,
    task_boundaries: HashSet<ScopeKey>,
    boundary_tasks: BTreeMap<ScopeKey, Vec<usize>>,
    task_children: Vec<Vec<usize>>,
    task_resolved: Vec<bool>,
    initial_events: Vec<TrajectoryEvent>,
    resumed: HashSet<usize>,
    order: Vec<usize>,
    cursor: usize,
    exclude_system: bool,
    finished: bool,
    failures: Vec<ImportFailure>,
    voice: voice::VoicePlan,
    voice_states: Vec<VoiceTurnState>,
    voice_failed: HashSet<usize>,
}

impl TrajectoryStream {
    pub fn new(headers: Vec<ImportedSpan>, exclude_system: bool) -> Result<Self> {
        Self::with_failures(headers, Vec::new(), exclude_system)
    }

    pub fn with_failures(
        headers: Vec<ImportedSpan>,
        failures: Vec<ImportFailure>,
        exclude_system: bool,
    ) -> Result<Self> {
        Self::build(headers, failures, exclude_system, Projection::Full)
    }

    pub fn with_grouped_traces(
        headers: Vec<ImportedSpan>,
        failures: Vec<ImportFailure>,
        exclude_system: bool,
    ) -> Result<Self> {
        Self::build(headers, failures, exclude_system, Projection::Grouped)
    }

    pub fn for_dialogue(
        headers: Vec<ImportedSpan>,
        failures: Vec<ImportFailure>,
        exclude_system: bool,
    ) -> Result<Self> {
        Self::build(headers, failures, exclude_system, Projection::Dialogue)
    }

    fn build(
        headers: Vec<ImportedSpan>,
        failures: Vec<ImportFailure>,
        exclude_system: bool,
        projection: Projection,
    ) -> Result<Self> {
        let mut failures = failures;
        let mut spans = Vec::with_capacity(headers.len());
        for header in headers {
            let context = &header.header;
            if context.start.is_some() && context.id.is_some() && context.root_span_id.is_some() {
                spans.push(PreparedSpan::new(header)?);
                continue;
            }
            let context = context.clone();
            match PreparedSpan::new(header) {
                Ok(span) => spans.push(span),
                Err(error) => failures.push(ImportFailure::from_context(&context, error)?),
            }
        }
        Self::assemble_slots(spans, failures, exclude_system, projection, None)
    }

    pub fn for_slots(
        spans: Vec<PreparedSpan>,
        parents: Vec<Option<usize>>,
        dialogue: bool,
        exclude_system: bool,
    ) -> Result<Self> {
        if parents.len() != spans.len() || parents.iter().flatten().any(|&i| i >= spans.len()) {
            return Err("Invalid trajectory parent indices".into());
        }
        Self::assemble_slots(
            spans,
            Vec::new(),
            exclude_system,
            if dialogue {
                Projection::Dialogue
            } else {
                Projection::Full
            },
            Some(parents),
        )
    }

    fn assemble_slots(
        mut spans: Vec<PreparedSpan>,
        mut failures: Vec<ImportFailure>,
        exclude_system: bool,
        projection: Projection,
        direct: Option<Vec<Option<usize>>>,
    ) -> Result<Self> {
        let mut by_id = HashMap::with_capacity(spans.len());
        for (index, span) in spans.iter().enumerate() {
            if by_id.insert(span.id.clone(), index).is_some() {
                return Err(format!("Duplicate trajectory span {}", span.id));
            }
        }
        let needs_lookup = direct.is_none()
            || spans
                .iter()
                .any(|span| span.source.voice.schema_version.is_some());
        let by_span_id: HashMap<_, _> = if needs_lookup {
            spans
                .iter()
                .enumerate()
                .map(|(index, span)| ((span.root_span_id.as_str(), span.span_id.as_str()), index))
                .collect()
        } else {
            HashMap::new()
        };
        let parents: Vec<_> = direct.unwrap_or_else(|| {
            spans
                .iter()
                .map(|span| {
                    span.source.span_parents.first().and_then(|parent| {
                        by_span_id
                            .get(&(span.root_span_id.as_str(), parent.as_str()))
                            .copied()
                    })
                })
                .collect()
        });
        let grouped_trace_ids: Vec<String> = if matches!(projection, Projection::Grouped) {
            spans
                .iter()
                .map(|span| span.root_span_id.as_str())
                .chain(failures.iter().map(|failure| failure.root_span_id.as_str()))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        let mut owners = HashMap::with_capacity(spans.len());
        let mut visiting = HashSet::new();
        for index in 0..spans.len() {
            visiting.clear();
            if let Err(message) = ownership(index, &spans, &parents, &mut owners, &mut visiting) {
                for index in visiting.drain() {
                    owners.insert(
                        index,
                        Ownership {
                            skipped: true,
                            ..Default::default()
                        },
                    );
                    failures.push(ImportFailure {
                        root_span_id: spans[index].root_span_id.clone(),
                        span_id: spans[index].id.clone(),
                        message: message.clone(),
                    });
                }
            }
        }
        let mut roles = classify_headers(&spans, &owners);
        let mut voice = if by_span_id.is_empty() {
            voice::VoicePlan::default()
        } else {
            voice::plan(&spans, &by_span_id, &parents, &owners, &roles)
        };
        for (index, role) in roles.iter_mut().enumerate() {
            if voice.is_voice(index) {
                *role = Role::Voice;
            } else if voice.ignored.contains(&index) {
                *role = Role::Ignored;
            } else if matches!(projection, Projection::Dialogue)
                && !voice.roots.contains(&spans[index].root_span_id)
            {
                if owners[&index].tool.is_some() {
                    *role = Role::Ignored;
                } else if *role == Role::Tool {
                    *role = Role::ToolBoundary;
                }
            }
        }
        failures.append(&mut voice.failures);
        if let Some(root_span_id) = grouped_trace_ids.first() {
            let group_root_span_id: Arc<str> = root_span_id.as_str().into();
            for span in &mut spans {
                span.group_root_span_id = Some(Arc::clone(&group_root_span_id));
            }
        }
        let ready = roles
            .iter()
            .map(|role| matches!(role, Role::Ignored | Role::ToolBoundary))
            .collect();
        let mut task_children = vec![Vec::new(); spans.len()];
        let task_resolved = roles
            .iter()
            .map(|role| !matches!(role, Role::Task { .. }))
            .collect();
        for (index, role) in roles.iter().enumerate() {
            if !matches!(role, Role::Task { .. }) {
                continue;
            }
            let key = ScopeKey::new(&spans[index], &owners[&index]);
            let mut parent = parents[index];
            while let Some(ancestor) = parent {
                if ScopeKey::new(&spans[ancestor], &owners[&ancestor]) != key {
                    break;
                }
                if matches!(roles[ancestor], Role::Task { .. }) {
                    task_children[ancestor].push(index);
                    break;
                }
                parent = parents[ancestor];
            }
        }
        for children in &mut task_children {
            children.sort_by(|a, b| {
                spans[*a]
                    .start
                    .cmp(&spans[*b].start)
                    .then(
                        spans[*a]
                            .source
                            .exec_counter
                            .cmp(&spans[*b].source.exec_counter),
                    )
                    .then(spans[*a].id.cmp(&spans[*b].id))
            });
        }
        let mut stream = Self {
            grouped_trace_ids,
            ready,
            spans,
            by_id,
            order: Vec::new(),
            failures,
            owners,
            parents,
            roles,
            remaining: BTreeMap::new(),
            states: BTreeMap::new(),
            task_boundaries: HashSet::new(),
            boundary_tasks: BTreeMap::new(),
            task_children,
            task_resolved,
            initial_events: Vec::new(),
            resumed: HashSet::new(),
            cursor: 0,
            exclude_system,
            finished: false,
            voice_states: voice
                .turns
                .iter()
                .map(|turn| VoiceTurnState {
                    started: false,
                    remaining: turn.span_count,
                    fragments: BTreeMap::new(),
                    response: None,
                })
                .collect(),
            voice,
            voice_failed: HashSet::new(),
        };
        let mut events = Vec::new();
        stream.initialize(&mut events)?;
        stream.initial_events = events;
        Ok(stream)
    }

    pub fn needs_payload(&self, id: &str) -> bool {
        self.by_id.get(id).is_some_and(|&index| !self.ready[index])
    }

    pub fn pending_ids(&self, limit: usize) -> Vec<String> {
        let mut pending = Vec::new();
        let mut seen = HashSet::new();
        let mut checked_scopes = HashSet::new();
        let mut dependencies = Vec::new();
        let mut buffered = 0;
        for &index in &self.order[self.cursor..] {
            if self.roles[index] == Role::ToolBoundary {
                continue;
            }
            if self.ready[index] {
                buffered += 1;
            }
            let key = ScopeKey::new(&self.spans[index], &self.owners[&index]);
            dependencies.push(index);
            if !self.boundary_tasks.is_empty() && !checked_scopes.contains(&key) {
                if let Some(tasks) = self.pending_boundary_tasks(&key) {
                    dependencies.extend(tasks.iter().rev().copied());
                }
                checked_scopes.insert(key);
            }
            while let Some(index) = dependencies.pop() {
                if pending.len() == limit
                    || (!pending.is_empty() && pending.len() + buffered >= limit)
                {
                    return pending;
                }
                if !seen.insert(index) {
                    continue;
                }
                let unresolved: Vec<_> = self.task_children[index]
                    .iter()
                    .copied()
                    .filter(|child| !self.task_resolved[*child])
                    .collect();
                if !self.task_resolved[index] && !unresolved.is_empty() {
                    dependencies.extend(unresolved.into_iter().rev());
                } else if !self.ready[index] {
                    pending.push(self.spans[index].id.clone());
                }
            }
        }
        pending
    }

    fn pending_boundary_tasks(&self, key: &ScopeKey) -> Option<&[usize]> {
        if self.task_boundaries.contains(key) {
            return None;
        }
        self.boundary_tasks
            .get(key)
            .map(Vec::as_slice)
            .filter(|tasks| tasks.iter().any(|index| !self.task_resolved[*index]))
    }

    pub fn push(&mut self, span: ImportedSpan) -> Result<Vec<TrajectoryEvent>> {
        self.push_prepared(PreparedSpan::new(span)?)
    }

    pub fn push_prepared(&mut self, span: PreparedSpan) -> Result<Vec<TrajectoryEvent>> {
        let index = *self
            .by_id
            .get(&span.id)
            .ok_or_else(|| format!("Unknown trajectory span {}", span.id))?;
        self.push_at(index, span)
    }

    pub fn ready_at(&self, index: usize) -> bool {
        self.ready[index]
    }

    pub fn push_at(
        &mut self,
        index: usize,
        mut span: PreparedSpan,
    ) -> Result<Vec<TrajectoryEvent>> {
        self.validate_payload(index, &span)?;
        span.group_root_span_id
            .clone_from(&self.spans[index].group_root_span_id);
        self.spans[index] = span;
        self.ready[index] = true;
        if !self.task_resolved[index] {
            self.resolve_task(index);
        }
        self.drain()
    }

    fn resolve_task(&mut self, index: usize) {
        let key = ScopeKey::new(&self.spans[index], &self.owners[&index]);
        let mut current = Some(index);
        while let Some(index) = current {
            if ScopeKey::new(&self.spans[index], &self.owners[&index]) != key {
                break;
            }
            if self.task_resolved[index] {
                current = self.parents[index];
                continue;
            }
            if let Role::Task { fallback } = self.roles[index] {
                if !self.ready[index]
                    || self.task_children[index]
                        .iter()
                        .any(|child| !self.task_resolved[*child])
                {
                    break;
                }
                self.task_resolved[index] = true;
                let span = &self.spans[index];
                if span.has_request(true) && (fallback || span.output.is_empty()) {
                    if span.source.turn.is_some() && span.output.is_empty() {
                        self.task_boundaries.insert(key.clone());
                    }
                    let mut parent = self.parents[index];
                    while let Some(ancestor) = parent {
                        if ScopeKey::new(&self.spans[ancestor], &self.owners[&ancestor]) != key {
                            break;
                        }
                        if matches!(self.roles[ancestor], Role::Task { .. }) {
                            self.roles[ancestor] = Role::Ignored;
                            self.task_resolved[ancestor] = true;
                            self.ready[ancestor] = true;
                            self.spans[ancestor].release_payload();
                        }
                        parent = self.parents[ancestor];
                    }
                } else {
                    self.roles[index] = Role::Ignored;
                    self.spans[index].release_payload();
                }
            }
            current = self.parents[index];
        }
    }

    pub fn fail(&mut self, id: &str, message: String) -> Result<Vec<TrajectoryEvent>> {
        if self.finished {
            return Err("Trajectory stream has finished".to_string());
        }
        let index = *self
            .by_id
            .get(id)
            .ok_or_else(|| format!("Unknown trajectory span {id}"))?;
        if self.ready[index] {
            return Err(format!("Trajectory span {id} was already loaded"));
        }
        self.failures.push(ImportFailure {
            root_span_id: self.spans[index].root_span_id.clone(),
            span_id: id.to_string(),
            message,
        });
        if self.roles[index] == Role::Voice {
            // Keep the span's place so its voice turn still opens and closes.
            self.voice_failed.insert(index);
        } else {
            self.roles[index] = Role::Ignored;
        }
        self.task_resolved[index] = true;
        self.ready[index] = true;
        self.spans[index].release_payload();
        self.resolve_task(index);
        self.drain()
    }

    fn validate_payload(&self, index: usize, span: &PreparedSpan) -> Result<()> {
        if self.finished {
            return Err("Trajectory stream has finished".to_string());
        }
        let header = self
            .spans
            .get(index)
            .ok_or_else(|| format!("Unknown trajectory span {}", span.id))?;
        if self.ready[index] {
            return Err(format!("Trajectory span {} was already loaded", span.id));
        }
        let SpanContext {
            id: _,
            root_span_id: _,
            span_id: _,
            start: _,
            name: _,
            model: _,
            error: _,
            span_parents,
            kind,
            exec_counter,
            scorer,
            end,
            turn,
            analysis,
            compaction,
            voice,
        } = &span.source;
        if span.id != header.id
            || span.root_span_id != header.root_span_id
            || span.span_id != header.span_id
            || span.start != header.start
            || span_parents != &header.source.span_parents
            || kind != &header.source.kind
            || exec_counter != &header.source.exec_counter
            || scorer != &header.source.scorer
            || end != &header.source.end
            || turn != &header.source.turn
            || analysis != &header.source.analysis
            // A trace planned without voice fields builds as chat, which the payload can't
            // contradict; in a voice trace, the payload's voice fields must match.
            || (self.voice.roots.contains(&header.root_span_id) && voice != &header.source.voice)
            || compaction.as_ref().map(|value| &value.id)
                != header.source.compaction.as_ref().map(|value| &value.id)
        {
            return Err(format!("Trajectory structure changed for span {}", span.id));
        }
        Ok(())
    }

    fn scope(&self, key: &ScopeKey) -> TrajectoryScope {
        TrajectoryScope {
            root_span_id: key.root_span_id.clone(),
            owner_span_id: key.tool.map(|index| self.spans[index].id.clone()),
        }
    }

    fn initialize(&mut self, events: &mut Vec<TrajectoryEvent>) -> Result<()> {
        let mut scope_indices = BTreeMap::<_, Vec<_>>::new();
        for (index, span) in self.spans.iter().enumerate() {
            let role = self.roles[index];
            if role == Role::Ignored {
                continue;
            }
            let owner = &self.owners[&index];
            let key = ScopeKey::new(span, owner);
            scope_indices.entry(key).or_default().push(index);
        }
        let mut order_times = self.spans.iter().map(|s| s.start).collect::<Vec<_>>();
        for indices in scope_indices.values() {
            let mut llms: Vec<_> = indices
                .iter()
                .copied()
                .filter(|index| self.roles[*index] == Role::Conversation)
                .collect();
            llms.sort_by_key(|index| std::cmp::Reverse(self.spans[*index].start));
            let mut earliest_end: Option<DateTime<Utc>> = None;
            for group in llms.chunk_by(|a, b| self.spans[*a].start == self.spans[*b].start) {
                for &index in group {
                    if let Some(end) = self.spans[index].source.end
                        && earliest_end.is_some_and(|other| other < end)
                    {
                        order_times[index] = end;
                        self.resumed.insert(index);
                    }
                }
                earliest_end = group
                    .iter()
                    .filter_map(|index| self.spans[*index].source.end)
                    .chain(earliest_end)
                    .min();
            }
        }
        self.order = scope_indices.values().flatten().copied().collect();
        self.order.sort_unstable_by(|&a, &b| {
            order_times[a]
                .cmp(&order_times[b])
                .then_with(|| {
                    self.spans[a]
                        .source
                        .exec_counter
                        .cmp(&self.spans[b].source.exec_counter)
                })
                .then_with(|| self.spans[a].id.cmp(&self.spans[b].id))
        });
        for &index in &self.order {
            if self.roles[index] == (Role::Task { fallback: false }) {
                let key = ScopeKey::new(&self.spans[index], &self.owners[&index]);
                self.boundary_tasks.entry(key).or_default().push(index);
            }
        }
        let mut scopes: BTreeMap<TrajectoryScope, Option<String>> = BTreeMap::new();
        for span in &self.spans {
            scopes.insert(
                TrajectoryScope {
                    root_span_id: span.trajectory_root_span_id().to_owned(),
                    owner_span_id: None,
                },
                None,
            );
        }
        for failure in &self.failures {
            scopes.insert(
                TrajectoryScope {
                    root_span_id: self
                        .grouped_trace_ids
                        .first()
                        .unwrap_or(&failure.root_span_id)
                        .clone(),
                    owner_span_id: None,
                },
                None,
            );
        }
        for key in scope_indices.keys() {
            scopes.insert(
                self.scope(key),
                key.tool
                    .and_then(|index| self.spans[index].source.name.clone()),
            );
        }
        for (scope, name) in scopes {
            events.push(TrajectoryEvent::Start {
                trajectory: Trajectory {
                    version: Some("1".to_string()),
                    scope: match &scope.owner_span_id {
                        Some(id) => vec![Scope::Span { id: id.clone() }],
                        None if !self.grouped_trace_ids.is_empty() => self
                            .grouped_trace_ids
                            .iter()
                            .map(|trace_id| Scope::Trace {
                                trace_id: trace_id.clone(),
                            })
                            .collect(),
                        None => vec![Scope::Trace {
                            trace_id: scope.root_span_id.clone(),
                        }],
                    },
                    agent: Agent {
                        name,
                        version: None,
                        metadata: Default::default(),
                        instructions: None,
                    },
                    turns: Vec::new(),
                    recordings: None,
                    sections: None,
                    findings: None,
                    metadata: Default::default(),
                },
                scope,
            });
        }
        for (index, role) in self.roles.iter().enumerate() {
            if *role == Role::Ignored {
                self.ready[index] = true;
                self.spans[index].release_payload();
            }
        }
        self.remaining = scope_indices
            .into_iter()
            .map(|(scope, indices)| (scope, indices.len()))
            .collect();
        Ok(())
    }

    fn drain(&mut self) -> Result<Vec<TrajectoryEvent>> {
        let mut events = std::mem::take(&mut self.initial_events);
        while let Some(&index) = self.order.get(self.cursor) {
            if !self.ready[index] {
                break;
            }
            let key = ScopeKey::new(&self.spans[index], &self.owners[&index]);
            if !self.task_resolved[index] || self.pending_boundary_tasks(&key).is_some() {
                break;
            }
            match self.roles[index] {
                Role::Ignored => {}
                Role::Voice => self.advance_voice(index, &mut events)?,
                _ => self.advance(index, &mut events)?,
            }
            let remaining = self
                .remaining
                .get_mut(&key)
                .ok_or_else(|| format!("Missing scope for span {}", self.spans[index].id))?;
            *remaining = remaining.checked_sub(1).ok_or_else(|| {
                format!("Scope already completed for span {}", self.spans[index].id)
            })?;
            if *remaining == 0 {
                if let Some(mut state) = self.states.remove(&key) {
                    self.end_turn(&key, &mut state, &mut events)?;
                    events.extend(
                        state
                            .tool_results
                            .into_values()
                            .flatten()
                            .map(|event| *event),
                    );
                    if let Some((candidate, _)) = state.candidate {
                        self.spans[candidate].release_payload();
                    }
                } else if !matches!(self.roles[index], Role::Ignored | Role::Voice) {
                    return Err(format!(
                        "Missing turn state for span {}",
                        self.spans[index].id
                    ));
                }
            }
            self.cursor += 1;
        }
        Ok(events)
    }

    fn request(
        &self,
        span: &PreparedSpan,
        fresh: Option<&[bool]>,
        initial_request: bool,
    ) -> Vec<Message> {
        span.input
            .iter()
            .filter(|input| {
                if input.history_only {
                    return initial_request && !matches!(*input.message, Message::Tool { .. });
                }
                if !(initial_request || input.current || input.context) {
                    return false;
                }
                if input
                    .history_index
                    .is_some_and(|position| fresh.is_some_and(|fresh| !fresh[position]))
                {
                    return false;
                }
                matches!(
                    *input.message,
                    Message::User { .. }
                        | Message::System { .. }
                        | Message::Developer { .. }
                        | Message::AdditionalTools { .. }
                ) && (!self.exclude_system || !matches!(*input.message, Message::System { .. }))
            })
            .map(|input| (*input.message).clone())
            .collect()
    }

    fn work(
        &self,
        scope: &TrajectoryScope,
        id: &str,
        index: usize,
        position: usize,
        role: Role,
    ) -> Result<Option<TrajectoryEvent>> {
        let span = &self.spans[index];
        if matches!(
            role,
            Role::Ignored | Role::ToolBoundary | Role::Task { fallback: false }
        ) {
            return Ok(None);
        }
        let work = if role == Role::Tool {
            Work::ToolResult(Box::new(span.tool_result.clone().ok_or_else(|| {
                format!("Missing imported tool result for {}", span.id)
            })?))
        } else if role == Role::Analysis {
            Work::LLMAnalysis(Box::new(LLMAnalysis {
                work: Some(
                    span.input
                        .iter()
                        .map(|input| input.message.as_ref())
                        .chain(&span.output)
                        .cloned()
                        .collect(),
                ),
                opaque_input: span.opaque_input.clone(),
                opaque_output: span.opaque_output.clone(),
                model: span.source.model.clone(),
                params: None,
                usage: span.usage(),
            }))
        } else {
            Work::AgentResponse(Box::new(span.response()))
        };
        Ok(Some(TrajectoryEvent::Work {
            scope: scope.clone(),
            id: id.to_string(),
            position,
            step: WorkStep {
                id: span.id.clone(),
                span_type: span.kind().to_string(),
                name: span.source.name.clone(),
                error: span.source.error.clone(),
                start_time: span.start,
                end_time: span.source.end,
                work,
                sub_agent: None,
            },
        }))
    }

    fn can_finish_turn(&self, index: usize) -> bool {
        self.roles[index].can_request() && self.spans[index].has_final_response()
    }

    fn end_turn(
        &self,
        key: &ScopeKey,
        state: &mut TurnState,
        events: &mut Vec<TrajectoryEvent>,
    ) -> Result<()> {
        let Some(id) = &state.id else {
            return Ok(());
        };
        let scope = self.scope(key);
        let response = state
            .candidate
            .filter(|(index, _)| key.compaction.is_none() && self.can_finish_turn(*index))
            .map(|(index, _)| index);
        if response.is_none()
            && let Some((index, position)) = state.candidate
        {
            events.extend(self.work(&scope, id, index, position, self.roles[index])?);
        }
        let completed = CompletedTurn {
            id: id.clone(),
            start: self.spans[self.by_id[id]].start,
            position: state.position,
            end_time: state.end_time,
            unfinished: state.unfinished,
            model: state
                .request_model
                .clone()
                .or_else(|| state.candidate_model.clone()),
        };
        events.push(TrajectoryEvent::Response {
            scope,
            id: completed.id.clone(),
            response_id: response.map(|index| self.spans[index].id.clone()),
            response: response.map(|index| Box::new(self.spans[index].response())),
            end_time: completed.end_time(),
            model: completed.model.clone(),
        });
        if let Some(explicit) = &state.explicit {
            state
                .completed
                .entry(explicit.clone())
                .or_default()
                .push(completed);
        }
        Ok(())
    }

    fn advance(&mut self, index: usize, events: &mut Vec<TrajectoryEvent>) -> Result<()> {
        let span = &self.spans[index];
        let owner = &self.owners[&index];
        let key = ScopeKey::new(span, owner);
        let scope = self.scope(&key);
        let mut state = self.states.remove(&key).unwrap_or_default();
        let previous_candidate = state.candidate.map(|(index, _)| index);
        if self.resumed.contains(&index)
            && let Some(target) = state.returning_turn(owner.turn.as_deref(), span.start)
        {
            events.extend(self.work(
                &scope,
                &target.id,
                index,
                target.position,
                self.roles[index],
            )?);
            target.position += 1;
            target.end_time = target.end_time.max(span.source.end);
            target.unfinished |= span.source.end.is_none();
            events.push(TrajectoryEvent::EndTime {
                scope,
                id: target.id.clone(),
                end_time: target.end_time(),
            });
            if !span.input_keys.is_empty() {
                state.history =
                    merge_history(&state.history, &span.input_keys, &span.output_keys).0;
            }
            self.spans[index].release_payload();
            self.states.insert(key, state);
            return Ok(());
        }
        let explicit = if self.task_boundaries.contains(&key) {
            if matches!(self.roles[index], Role::Task { .. }) {
                span.source.turn.as_deref()
            } else {
                None
            }
        } else {
            owner.turn.as_deref()
        };
        let evidence = SpanEvidence {
            span,
            role: self.roles[index],
            explicit,
            compaction: key.compaction.is_some(),
            resumed: self.resumed.contains(&index),
        };
        let previous = state.candidate.map(|(index, _)| &self.spans[index]);
        let observation = observe(&evidence, &state, previous);
        let boundary = decide(&state, &observation);
        let response_rule = decide_response(&evidence, boundary, previous);
        let new_turn = boundary == BoundaryAction::NewTurn;
        let initial_request = observation.initial_request;
        let request_filter = observation.request_filter.as_deref();
        if new_turn {
            self.end_turn(&key, &mut state, events)?;
            state.previous_id = state.id.take();
            if key.compaction.is_none()
                && observation.interrupts
                && let Some(id) = &state.previous_id
            {
                events.push(TrajectoryEvent::Interrupted {
                    scope: scope.clone(),
                    id: id.clone(),
                });
            }
            state.id = Some(span.id.clone());
            state.request_found = observation.conversation.has_request();
            state.request_model = span.source.model.clone();
            state.candidate_model = None;
            state.candidate = None;
            state.position = 0;
            state.end_time = key
                .compaction
                .and_then(|index| self.spans[index].source.end);
            state.unfinished = false;
            events.push(TrajectoryEvent::Turn {
                scope: scope.clone(),
                id: span.id.clone(),
                turn: Box::new(Turn {
                    request_id: span.id.clone(),
                    request: Some(if self.roles[index].can_request() {
                        self.request(span, request_filter, initial_request)
                    } else {
                        Vec::new()
                    }),
                    opaque_request: if self.roles[index].can_request() {
                        span.opaque_input.clone()
                    } else {
                        Vec::new()
                    },
                    response_id: None,
                    response: None,
                    work: Vec::new(),
                    model: span.source.model.clone(),
                    params: None,
                    start_time: key
                        .compaction
                        .map_or(span.start, |index| self.spans[index].start),
                    end_time: None,
                    interrupted: None,
                    compaction: key
                        .compaction
                        .and_then(|index| self.spans[index].source.compaction.clone()),
                }),
            });
        } else if boundary == BoundaryAction::AttachRequest {
            if key.compaction.is_none()
                && observation.interrupts
                && let Some(id) = &state.previous_id
            {
                events.push(TrajectoryEvent::Interrupted {
                    scope: scope.clone(),
                    id: id.clone(),
                });
            }
            state.request_found = true;
            state.request_model = span.source.model.clone();
            events.push(TrajectoryEvent::Request {
                scope: scope.clone(),
                id: state.id.clone().unwrap(),
                request_id: span.id.clone(),
                request: self.request(span, request_filter, initial_request),
                opaque_request: span.opaque_input.clone(),
            });
        }
        if span.include_results && matches!(self.roles[index], Role::Conversation | Role::Tool) {
            state.record_results(&scope, span);
        }
        let id = state.id.as_deref().unwrap();
        if response_rule == ResponseRule::ContinuedConversation {
            if let Some((previous, position)) = state.candidate.take() {
                events.extend(self.work(&scope, id, previous, position, self.roles[previous])?);
            }
            if state.candidate_model.is_none() {
                state.candidate_model = span.source.model.clone();
            }
            if key.compaction.is_none() && self.can_finish_turn(index) {
                state.candidate = Some((index, state.position));
            } else {
                events.extend(self.work(&scope, id, index, state.position, self.roles[index])?);
            }
        } else {
            events.extend(self.work(&scope, id, index, state.position, self.roles[index])?);
        }
        state.position += 1;
        state.unfinished =
            span.source.end.is_none() || (state.unfinished && !self.can_finish_turn(index));
        state.end_time = state.end_time.max(span.source.end);
        if self.roles[index].can_request() && !span.input_keys.is_empty() {
            state.history = observation.history;
        }
        if let Some(explicit) = explicit.filter(|_| new_turn || state.explicit.is_none()) {
            state.explicit = Some(explicit.to_string());
        }
        let candidate = state.candidate.map(|(index, _)| index);
        if let Some(previous) = previous_candidate.filter(|previous| Some(*previous) != candidate) {
            self.spans[previous].release_payload();
        }
        let span = &mut self.spans[index];
        if candidate == Some(index) {
            span.input = Vec::new();
            span.interruption_offsets = Vec::new();
            span.tool_result = None;
            if !span.standalone_request {
                span.input_keys = Vec::new();
            }
        } else {
            span.release_payload();
        }
        self.states.insert(key, state);
        Ok(())
    }

    fn advance_voice(&mut self, index: usize, events: &mut Vec<TrajectoryEvent>) -> Result<()> {
        let key = ScopeKey::new(&self.spans[index], &self.owners[&index]);
        let scope = self.scope(&key);
        let loaded = !self.voice_failed.contains(&index);
        if let Some(warning) = self.voice.warnings.remove(&index) {
            self.spans[index].warnings.push(warning);
        }
        let span = &self.spans[index];
        if loaded && !span.voice.errors.is_empty() {
            self.failures
                .push(voice::failure(span, span.voice.errors.join("; ")));
        }
        if self.voice.sessions.contains(&index) {
            if loaded && let Some(recording) = self.spans[index].voice.recording.take() {
                events.push(TrajectoryEvent::Recording { scope, recording });
            }
            self.spans[index].release_payload();
            return Ok(());
        }
        let voice::VoiceOwnership {
            turn: turn_index,
            role,
        } = self.voice.owners[&index];
        let voice_turn = &self.voice.turns[turn_index];
        let id = self.spans[voice_turn.request].id.clone();
        let own = role == voice::VoiceRole::Request
            && (index == voice_turn.request || span.source.name.as_deref() == Some("user_turn"));
        let (request, opaque_request) = if !loaded || role != voice::VoiceRole::Request {
            (Vec::new(), Vec::new())
        } else if own {
            (self.request(span, None, true), span.opaque_input.clone())
        } else {
            let said = span
                .output
                .iter()
                .filter(|message| matches!(message, Message::User { .. }))
                .cloned()
                .collect();
            (said, span.opaque_output.clone())
        };
        let empty = request.is_empty() && opaque_request.is_empty();
        let fragment_turn = if own {
            index
        } else {
            self.parents[index].unwrap_or(index)
        };
        let key = (self.spans[fragment_turn].start, fragment_turn);
        let fragment = VoiceFragment {
            own,
            request,
            opaque_request,
        };
        let state = &mut self.voice_states[turn_index];
        state.remaining -= 1;
        // A turn span's own input beats the transcripts under it.
        let mut replaces = false;
        if !empty && !state.fragments.get(&key).is_some_and(|old| old.own && !own) {
            state.fragments.insert(key, fragment);
            replaces = true;
        }
        if !state.started {
            if own
                && voice_turn.span_count == 1
                && span.source.name.as_deref() != Some("user_speech")
                && empty
            {
                self.spans[index].release_payload();
                return Ok(());
            }
            state.started = true;
            let (request, opaque_request) = state.request();
            events.push(TrajectoryEvent::Turn {
                scope: scope.clone(),
                id: id.clone(),
                turn: Box::new(Turn {
                    request_id: id.clone(),
                    request: Some(request),
                    opaque_request,
                    response_id: None,
                    response: None,
                    work: Vec::new(),
                    model: voice_turn.model.clone(),
                    params: None,
                    start_time: voice_turn.start_time,
                    end_time: None,
                    interrupted: None,
                    compaction: None,
                }),
            });
        } else if replaces {
            let (request, opaque_request) = state.request();
            events.push(TrajectoryEvent::Request {
                scope: scope.clone(),
                id: id.clone(),
                request_id: id.clone(),
                request,
                opaque_request,
            });
        }
        if self.voice.interrupted.contains(&index) {
            events.push(TrajectoryEvent::Interrupted {
                scope: scope.clone(),
                id: id.clone(),
            });
        }
        match role {
            voice::VoiceRole::Request | voice::VoiceRole::Reply => {}
            voice::VoiceRole::Work {
                kind: voice::StepKind::Chat(role),
                position,
            } if loaded => match self.work(&scope, &id, index, position, role) {
                Ok(event) => events.extend(event),
                Err(message) => self.failures.push(voice::failure(span, message)),
            },
            voice::VoiceRole::Work { kind, position } if loaded => {
                events.push(TrajectoryEvent::Work {
                    scope: scope.clone(),
                    id: id.clone(),
                    position,
                    step: voice::speech_step(span, kind),
                })
            }
            voice::VoiceRole::Work { .. } => {}
            voice::VoiceRole::Response { position } => {
                let failed = loaded && span.source.error.is_some();
                if failed {
                    // As in chat, a failed final candidate is work, which keeps its error.
                    events.extend(self.work(&scope, &id, index, position, Role::Conversation)?);
                }
                let next = if loaded && !failed {
                    voice::response(span)
                } else {
                    None
                };
                let state = &mut self.voice_states[turn_index];
                state.response = match (state.response.take(), next) {
                    (Some((_, response)), Some(next)) => {
                        Some((span.id.clone(), voice::fold(response, next)))
                    }
                    (None, Some(next)) => Some((span.id.clone(), next)),
                    (response, None) => response,
                };
                if Some(index) == voice_turn.response {
                    let (response_id, response) = state.response.take().unzip();
                    events.push(TrajectoryEvent::Response {
                        scope: scope.clone(),
                        id: id.clone(),
                        response_id,
                        response: response.map(Box::new),
                        end_time: voice_turn.end_time,
                        model: voice_turn.model.clone(),
                    })
                }
            }
        }
        if self.voice_states[turn_index].remaining == 0 && voice_turn.response.is_none() {
            events.push(TrajectoryEvent::Response {
                scope,
                id,
                response_id: None,
                response: None,
                end_time: voice_turn.end_time,
                model: voice_turn.model.clone(),
            });
        }
        self.spans[index].release_payload();
        Ok(())
    }

    pub fn finish(&mut self) -> Result<Vec<TrajectoryEvent>> {
        if self.finished {
            return Err("Trajectory stream has finished".to_string());
        }
        if self.order.iter().any(|index| !self.ready[*index]) {
            return Err("Trajectory stream has unresolved spans".to_string());
        }
        let mut events = self.drain()?;
        let mut failures = std::mem::take(&mut self.failures);
        failures.extend(
            self.spans
                .iter()
                .enumerate()
                .filter(|(index, _)| !self.owners[index].skipped)
                .filter_map(|(_, span)| span.failure.clone()),
        );
        failures.sort_by(|a, b| a.span_id.cmp(&b.span_id).then(a.message.cmp(&b.message)));
        failures.dedup_by(|a, b| {
            a.root_span_id == b.root_span_id && a.span_id == b.span_id && a.message == b.message
        });
        events.extend(failures.into_iter().map(|failure| {
            TrajectoryEvent::Failure {
                root_span_id: self
                    .grouped_trace_ids
                    .first()
                    .cloned()
                    .unwrap_or(failure.root_span_id),
                span_id: failure.span_id,
                message: failure.message,
            }
        }));
        let mut warnings: Vec<_> = self
            .spans
            .iter()
            .enumerate()
            .filter(|(index, span)| !self.owners[index].skipped && !span.warnings.is_empty())
            .map(|(_, span)| span)
            .collect();
        warnings.sort_by(|a, b| a.id.cmp(&b.id));
        for span in warnings {
            events.push(TrajectoryEvent::Warning {
                root_span_id: span.trajectory_root_span_id().to_owned(),
                span_id: span.id.clone(),
                message: span.warnings.join("; "),
            });
        }
        events.push(TrajectoryEvent::Done);
        self.finished = true;
        Ok(events)
    }
}

struct CollectedTurn {
    turn: Turn,
    work: BTreeMap<usize, WorkStep>,
}

struct CollectedTrajectory {
    header: Trajectory,
    turns: BTreeMap<String, CollectedTurn>,
    order: BTreeMap<(DateTime<Utc>, usize), String>,
}

#[derive(Default)]
pub struct TrajectoryCollector {
    scopes: BTreeMap<TrajectoryScope, CollectedTrajectory>,
    complete: bool,
}

/// A borrowed trajectory in snapshot order. Clone only the parts you need with
/// `to_trajectory`, `TurnView::to_turn`, or `WorkView::to_step`.
pub struct TrajectoryView<'a> {
    pub scope: &'a TrajectoryScope,
    pub header: &'a Trajectory,
    pub turns: Vec<TurnView<'a>>,
}

/// `turn.work` is always empty; assembled work steps are in `work`.
pub struct TurnView<'a> {
    pub id: &'a str,
    pub turn: &'a Turn,
    pub work: Vec<WorkView<'a>>,
}

pub struct WorkView<'a> {
    pub step: &'a WorkStep,
    pub sub_agent: Option<TrajectoryView<'a>>,
}

impl TrajectoryView<'_> {
    pub fn to_trajectory(&self) -> Trajectory {
        let mut trajectory = self.header.clone();
        trajectory
            .turns
            .extend(self.turns.iter().map(TurnView::to_turn));
        trajectory
    }
}

impl TurnView<'_> {
    pub fn to_turn(&self) -> Turn {
        let mut turn = self.turn.clone();
        turn.work = self.work.iter().map(WorkView::to_step).collect();
        turn
    }
}

impl WorkView<'_> {
    pub fn to_step(&self) -> WorkStep {
        let mut step = self.step.clone();
        if let Some(sub_agent) = &self.sub_agent {
            step.sub_agent = Some(Box::new(sub_agent.to_trajectory()));
        }
        step
    }
}

impl TrajectoryCollector {
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn push(&mut self, event: TrajectoryEvent) -> Result<()> {
        if self.complete {
            return Err("Trajectory collection has finished".to_string());
        }
        match event {
            TrajectoryEvent::Start { scope, trajectory } => {
                if self.scopes.contains_key(&scope) {
                    return Err("Duplicate trajectory scope".to_string());
                }
                self.scopes.insert(
                    scope,
                    CollectedTrajectory {
                        header: trajectory,
                        turns: BTreeMap::new(),
                        order: BTreeMap::new(),
                    },
                );
            }
            TrajectoryEvent::Turn { scope, id, turn } => {
                let collected = self
                    .scopes
                    .get_mut(&scope)
                    .ok_or("Unknown trajectory scope")?;
                if collected.turns.contains_key(&id) {
                    return Err("Duplicate trajectory turn".to_string());
                }
                let mut turn = *turn;
                turn.work = Vec::new();
                collected
                    .order
                    .insert((turn.start_time, collected.turns.len()), id.clone());
                collected.turns.insert(
                    id,
                    CollectedTurn {
                        turn,
                        work: BTreeMap::new(),
                    },
                );
            }
            TrajectoryEvent::Request {
                scope,
                id,
                request_id,
                request,
                opaque_request,
            } => {
                let turn = &mut self.turn(&scope, &id)?.turn;
                turn.request_id = request_id;
                turn.request = Some(request);
                turn.opaque_request = opaque_request;
            }
            TrajectoryEvent::Work {
                scope,
                id,
                position,
                step,
            } => {
                self.turn(&scope, &id)?.work.insert(position, step);
            }
            TrajectoryEvent::Response {
                scope,
                id,
                response_id,
                response,
                end_time,
                model,
            } => {
                let turn = &mut self.turn(&scope, &id)?.turn;
                turn.response_id = response_id;
                turn.response = response.map(|response| *response);
                turn.end_time = end_time;
                turn.model = model;
            }
            TrajectoryEvent::EndTime {
                scope,
                id,
                end_time,
            } => {
                self.turn(&scope, &id)?.turn.end_time = end_time;
            }
            TrajectoryEvent::Interrupted { scope, id } => {
                self.turn(&scope, &id)?.turn.interrupted = Some(true)
            }
            TrajectoryEvent::Recording { scope, recording } => self
                .scopes
                .get_mut(&scope)
                .ok_or("Unknown trajectory scope")?
                .header
                .recordings
                .get_or_insert_with(Vec::new)
                .push(recording),
            TrajectoryEvent::Failure {
                root_span_id,
                span_id,
                message,
            } => self.import_diagnostic("import_failures", root_span_id, span_id, message)?,
            TrajectoryEvent::Warning {
                root_span_id,
                span_id,
                message,
            } => self.import_diagnostic("import_warnings", root_span_id, span_id, message)?,
            TrajectoryEvent::Done => self.complete = true,
        }
        Ok(())
    }

    fn import_diagnostic(
        &mut self,
        field: &str,
        root_span_id: String,
        span_id: String,
        message: String,
    ) -> Result<()> {
        let collected = self
            .scopes
            .get_mut(&TrajectoryScope {
                root_span_id,
                owner_span_id: None,
            })
            .ok_or("Unknown trajectory scope")?;
        let diagnostics = collected
            .header
            .metadata
            .entry(field)
            .or_insert_with(|| json::json!([]))
            .as_array_mut()
            .ok_or("Invalid trajectory diagnostic collection")?;
        diagnostics.push(json::json!({ "span_id": span_id, "message": message }));
        Ok(())
    }

    fn turn(&mut self, scope: &TrajectoryScope, id: &str) -> Result<&mut CollectedTurn> {
        self.scopes
            .get_mut(scope)
            .and_then(|collected| collected.turns.get_mut(id))
            .ok_or_else(|| "Unknown trajectory turn".to_string())
    }

    fn scope_view<'a>(
        &'a self,
        scope: &'a TrajectoryScope,
        visiting: &mut HashSet<&'a TrajectoryScope>,
    ) -> Result<TrajectoryView<'a>> {
        if !visiting.insert(scope) {
            return Err("Cycle in trajectory scopes".to_string());
        }
        let collected = self.scopes.get(scope).ok_or("Unknown trajectory scope")?;
        let turns = collected
            .order
            .values()
            .map(|id| {
                let turn = collected.turns.get(id).ok_or("Unknown trajectory turn")?;
                let work = turn
                    .work
                    .values()
                    .map(|step| {
                        let child = TrajectoryScope {
                            root_span_id: scope.root_span_id.clone(),
                            owner_span_id: Some(step.id.clone()),
                        };
                        let sub_agent = match self.scopes.get_key_value(&child) {
                            Some((child, _)) => Some(self.scope_view(child, visiting)?),
                            None => None,
                        };
                        Ok(WorkView { step, sub_agent })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(TurnView {
                    id,
                    turn: &turn.turn,
                    work,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        visiting.remove(scope);
        Ok(TrajectoryView {
            scope,
            header: &collected.header,
            turns,
        })
    }

    /// Root trajectories in snapshot order, borrowed instead of cloned.
    pub fn view(&self) -> Result<Vec<TrajectoryView<'_>>> {
        self.scopes
            .keys()
            .filter(|scope| scope.owner_span_id.is_none())
            .map(|scope| self.scope_view(scope, &mut HashSet::new()))
            .collect()
    }

    pub fn snapshot(&self) -> Result<Vec<Trajectory>> {
        Ok(self
            .view()?
            .iter()
            .map(TrajectoryView::to_trajectory)
            .collect())
    }
}
