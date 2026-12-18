//! Voice traces in audio trace schema v3: one `Turn` per exchange. A `user_turn` opens a
//! turn, an `agent_turn` joins the one its `turn.reply_to` names, and other spans join their
//! nearest `turn.id`. The last agent speech is the response; the rest is work.
//!
//! A turn merges into the previous one in its session when both have the same speaker, it
//! starts within `MAX_TURN_GAP` of the previous turn's end, no tool or LLM work starts and no
//! other-speaker speech runs between their starts, and nothing in the previous turn was
//! interrupted. Tracers such as Pipecat live split one utterance into several turns on short
//! pauses.
//!
//! Duplex frameworks such as Pipecat live log `transcript_received` spans inside the turns and
//! work and speech beside them. A transcript under a `user_turn` supplies its request when the
//! turn has no input, and one under an `agent_turn` is agent speech. Late transcripts can
//! identify their turn through a `transcribes` link to its speech. Work without `turn.id`
//! joins the first agent turn that starts after its delegation ends.

use super::stream::Role;
use super::*;
use crate::universal::{UserContent, UserContentPart};

const MAX_TURN_GAP: chrono::TimeDelta = chrono::TimeDelta::milliseconds(1200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoiceRole {
    Request,
    Reply,
    Work { kind: StepKind, position: usize },
    Response { position: usize },
}

pub(super) struct VoiceTurn {
    pub(super) request: usize,
    pub(super) span_count: usize,
    pub(super) response: Option<usize>,
    pub(super) start_time: DateTime<Utc>,
    pub(super) end_time: Option<DateTime<Utc>>,
    pub(super) model: Option<String>,
}

#[derive(Default)]
pub(super) struct VoicePlan {
    /// Traces with a span whose header holds an audio schema version.
    pub(super) roots: HashSet<String>,
    pub(super) sessions: HashSet<usize>,
    pub(super) owners: HashMap<usize, VoiceOwnership>,
    pub(super) turns: Vec<VoiceTurn>,
    /// The first span waits for the second so we can compare their loaded outputs.
    pub(super) speech_pairs: HashMap<usize, usize>,
    pub(super) ignored: HashSet<usize>,
    pub(super) interrupted: HashSet<usize>,
    pub(super) failures: Vec<ImportFailure>,
    pub(super) warnings: HashMap<usize, String>,
}

impl VoicePlan {
    pub(super) fn resolve_speech_pair(
        &mut self,
        spans: &[PreparedSpan],
        first: usize,
        second: usize,
    ) {
        let (speech, transcript) = if spans[first].source.name.as_deref() == Some("agent_speech") {
            (first, second)
        } else {
            (second, first)
        };
        let played = &spans[speech];
        let received = &spans[transcript];
        let ([a @ Message::Assistant { .. }], [b @ Message::Assistant { .. }]) =
            (played.output.as_slice(), received.output.as_slice())
        else {
            return;
        };
        if message_dedup_hash(a) != message_dedup_hash(b)
            || [played, received]
                .iter()
                .any(|span| span.source.error.is_some() || !span.opaque_output.is_empty())
        {
            return;
        }
        // Only a match consumes both spans. A mismatch can still pair with the next span.
        self.speech_pairs.remove(&second);
        // An explicit link already reserved the playback's position in the response.
        if received.source.voice.transcribes.is_none() {
            let owner = self.owners[&second];
            self.owners.insert(speech, owner);
            if self.turns[owner.turn].response == Some(transcript) {
                self.turns[owner.turn].response = Some(speech);
            }
        }
        self.owners.get_mut(&transcript).unwrap().role = VoiceRole::Reply;
    }

    pub(super) fn is_voice(&self, index: usize) -> bool {
        self.sessions.contains(&index) || self.owners.contains_key(&index)
    }
}

/// Where a span goes. `turn` indexes `VoicePlan.turns`, unlike chat's `Ownership.turn`,
/// which is a turn id.
#[derive(Debug, Clone, Copy)]
pub(super) struct VoiceOwnership {
    pub(super) turn: usize,
    pub(super) origin: usize,
    pub(super) role: VoiceRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StepKind {
    Chat(Role),
    Heard,
    Spoken,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpanKind {
    UserTurn,
    AgentTurn,
    UserSpeech,
    AgentSpeech,
    Transcript,
    Work(StepKind),
}

fn kind(span: &PreparedSpan, role: Role) -> Option<SpanKind> {
    let role = match role {
        Role::Conversation => Role::Analysis,
        role => role,
    };
    if matches!(role, Role::Analysis | Role::Tool) {
        return Some(SpanKind::Work(StepKind::Chat(role)));
    }
    if span.kind() != "task" {
        return None;
    }
    match span.source.name.as_deref()? {
        "user_turn" => Some(SpanKind::UserTurn),
        "agent_turn" => Some(SpanKind::AgentTurn),
        "user_speech" => Some(SpanKind::UserSpeech),
        "agent_speech" => Some(SpanKind::AgentSpeech),
        "transcript_received" => Some(SpanKind::Transcript),
        "stt" => Some(SpanKind::Work(StepKind::Heard)),
        "tts" => Some(SpanKind::Work(StepKind::Spoken)),
        _ => None,
    }
}

pub(super) fn speech_step(span: &PreparedSpan, kind: StepKind) -> WorkStep {
    let (input, output) = if kind == StepKind::Heard {
        (None, joined(span.output.iter().flat_map(user_text)))
    } else {
        (joined(span.output.iter().flat_map(assistant_text)), None)
    };
    WorkStep {
        id: span.id.clone(),
        span_type: span.kind().to_string(),
        name: span.source.name.clone(),
        error: span.source.error.clone(),
        start_time: span.start,
        end_time: span.source.end,
        work: Work::ToolResult(Box::new(ToolResult {
            input,
            output,
            // Empty, not missing: speech steps are complete, so the app shouldn't wait for content.
            content: Some(Vec::new()),
        })),
        sub_agent: None,
    }
}

fn joined<'a>(texts: impl Iterator<Item = &'a str>) -> Option<json::Value> {
    let text = texts.collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(json::Value::String(text))
}

/// Joins transcript fragments. Fragments that carry their own spacing (" DMO", "1042") join
/// as they are; others get a space between them unless one is already there.
pub(super) fn join_fragments(fragments: &[&str]) -> String {
    let spaced = fragments
        .iter()
        .any(|text| text.starts_with(char::is_whitespace));
    let mut text = String::new();
    for fragment in fragments {
        if !spaced && !text.is_empty() && !text.ends_with(char::is_whitespace) {
            text.push(' ');
        }
        text.push_str(fragment);
    }
    text
}

pub(super) fn user_text(message: &Message) -> Vec<&str> {
    match message {
        Message::User {
            content: UserContent::String(text),
        } => vec![text],
        Message::User {
            content: UserContent::Array(parts),
        } => parts
            .iter()
            .filter_map(|part| match part {
                UserContentPart::Text(part) => Some(part.text.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn assistant_text(message: &Message) -> Vec<&str> {
    match message {
        Message::Assistant {
            content: AssistantContent::String(text),
            ..
        } => vec![text],
        Message::Assistant {
            content: AssistantContent::Array(parts),
            ..
        } => parts
            .iter()
            .filter_map(|part| match part {
                AssistantContentPart::Text(part) => Some(part.text.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn failure(span: &PreparedSpan, message: String) -> ImportFailure {
    ImportFailure {
        root_span_id: span.root_span_id.clone(),
        span_id: span.id.clone(),
        message,
    }
}

pub(super) fn plan(
    spans: &[PreparedSpan],
    by_span_id: &HashMap<(&str, &str), usize>,
    parents: &[Option<usize>],
    owners: &HashMap<usize, Ownership>,
    roles: &[Role],
) -> VoicePlan {
    let mut plan = VoicePlan::default();
    let mut unsupported = HashSet::new();
    for (index, span) in spans.iter().enumerate() {
        let Some(version) = &span.source.voice.schema_version else {
            continue;
        };
        plan.roots.insert(span.root_span_id.clone());
        let version = match version {
            Ok(version) => version,
            Err(error) => {
                unsupported.insert(index);
                plan.failures.push(failure(span, error.clone()));
                continue;
            }
        };
        if version.split('.').next() == Some("3") {
            plan.sessions.insert(index);
        } else {
            unsupported.insert(index);
            plan.failures.push(failure(
                span,
                format!("Unsupported audio schema version {version}"),
            ));
        }
    }
    if plan.roots.is_empty() {
        return plan;
    }
    let session_of: Vec<Option<usize>> = (0..spans.len())
        .map(|index| {
            let mut current = Some(index);
            for _ in 0..spans.len() {
                let at = current?;
                if spans[at].source.voice.schema_version.is_some() {
                    return Some(at);
                }
                current = parents[at];
            }
            None
        })
        .collect();
    for (index, session) in session_of.iter().enumerate() {
        if session.is_some_and(|session| unsupported.contains(&session)) {
            plan.ignored.insert(index);
        }
    }
    let in_scope = |index: usize| {
        let owner = &owners[&index];
        session_of[index].is_some_and(|session| plan.sessions.contains(&session))
            && owner.tool.is_none()
            && owner.compaction.is_none()
    };
    let mut kinds: Vec<_> = (0..spans.len())
        .map(|index| {
            let span = &spans[index];
            let duplicate =
                by_span_id[&(span.root_span_id.as_str(), span.span_id.as_str())] != index;
            (in_scope(index) && !owners[&index].skipped && !plan.sessions.contains(&index))
                .then(|| kind(span, roles[index]))
                .flatten()
                .filter(|kind| {
                    !(duplicate && matches!(kind, SpanKind::UserTurn | SpanKind::AgentTurn))
                })
        })
        .collect();
    let is_turn =
        |index: usize| matches!(kinds[index], Some(SpanKind::UserTurn | SpanKind::AgentTurn));
    let by_start = |a: &usize, b: &usize| {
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
    };
    let mut agent_turns: Vec<usize> = (0..spans.len())
        .filter(|index| kinds[*index] == Some(SpanKind::AgentTurn))
        .collect();
    agent_turns.sort_by(by_start);
    let ancestors = {
        let session_of = &session_of;
        move |index: usize| {
            std::iter::successors(Some(index), move |at| parents[*at])
                .take(spans.len())
                .take_while(move |at| session_of[*at] == session_of[index])
        }
    };
    let turn_above = |index: usize| ancestors(index).find(|at| is_turn(*at));
    let delegation = |index: usize| {
        ancestors(index).find_map(|at| spans[at].source.voice.delegation_id.as_deref())
    };
    let mut delegation_ends: HashMap<(Option<usize>, &str), DateTime<Utc>> = HashMap::new();
    for index in 0..spans.len() {
        if let (Some(id), Some(end)) = (delegation(index), spans[index].source.end) {
            let latest = delegation_ends
                .entry((session_of[index], id))
                .or_insert(end);
            *latest = (*latest).max(end);
        }
    }
    let delegated = |index: usize| {
        if !matches!(kinds[index], Some(SpanKind::Work(_))) {
            return None;
        }
        let end = delegation_ends.get(&(session_of[index], delegation(index)?))?;
        agent_turns
            .iter()
            .copied()
            .find(|turn| session_of[*turn] == session_of[index] && spans[*turn].start >= *end)
    };
    let resolve = |index: usize, id: &str| {
        by_span_id
            .get(&(spans[index].root_span_id.as_str(), id))
            .copied()
            .filter(|target| session_of[*target] == session_of[index])
    };
    let turn_of = |index: usize| {
        turn_above(index).or_else(|| {
            let turn = resolve(index, owners[&index].voice_turn.as_deref()?)?;
            is_turn(turn).then_some(turn)
        })
    };
    let user_sessions: HashSet<_> = (0..spans.len())
        .filter(|index| kinds[*index] == Some(SpanKind::UserTurn))
        .filter_map(|index| session_of[index])
        .collect();
    let standalone_speech = |index: usize| {
        owners[&index].voice_turn.is_none()
            && !session_of[index].is_some_and(|session| user_sessions.contains(&session))
    };
    let transcribed_speech = |index: usize| {
        if spans[index].source.name.as_deref() != Some("transcript_received") {
            return None;
        }
        let link = spans[index].source.voice.transcribes.as_ref()?;
        if link.trace_id != spans[index].root_span_id {
            return None;
        }
        resolve(index, &link.span_id)
    };
    let transcribed_turn = |index: usize| {
        let speech = transcribed_speech(index)?;
        let expected = match kinds[speech]? {
            SpanKind::UserSpeech if standalone_speech(speech) => return Some(speech),
            SpanKind::UserSpeech => SpanKind::UserTurn,
            SpanKind::AgentSpeech => SpanKind::AgentTurn,
            _ => return None,
        };
        turn_of(speech).filter(|turn| kinds[*turn] == Some(expected))
    };
    let interrupted_turns: HashSet<usize> = (0..spans.len())
        .filter(|index| spans[*index].source.voice.interrupted == Some(true))
        .filter_map(turn_of)
        .collect();
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by(by_start);
    let mut head: HashMap<usize, usize> = HashMap::new();
    let mut previous: HashMap<Option<usize>, usize> = HashMap::new();
    // Per session, the latest tool or LLM start and the latest end of each speaker's speech.
    let mut latest: HashMap<(Option<usize>, &str), DateTime<Utc>> = HashMap::new();
    for index in order {
        let session = session_of[index];
        if matches!(kinds[index], Some(SpanKind::Work(StepKind::Chat(_)))) {
            latest.insert((session, "work"), spans[index].start);
        }
        if let Some(name @ ("user_speech" | "agent_speech")) = spans[index].source.name.as_deref() {
            let end = spans[index].source.end.unwrap_or(DateTime::<Utc>::MAX_UTC);
            let at = latest.entry((session, name)).or_insert(end);
            *at = (*at).max(end);
        }
        if !is_turn(index) {
            continue;
        }
        let turn = index;
        let Some(prev) = previous.insert(session, turn) else {
            continue;
        };
        let other = if kinds[turn] == Some(SpanKind::UserTurn) {
            "agent_speech"
        } else {
            "user_speech"
        };
        let since_prev = |key| {
            latest
                .get(&(session, key))
                .is_some_and(|at| *at > spans[prev].start)
        };
        let close = spans[prev]
            .source
            .end
            .is_some_and(|end| spans[turn].start - end <= MAX_TURN_GAP);
        if kinds[prev] == kinds[turn]
            && spans[prev].source.voice.reply_to == spans[turn].source.voice.reply_to
            && close
            && !interrupted_turns.contains(&prev)
            && !since_prev(other)
            && !since_prev("work")
        {
            head.insert(turn, *head.get(&prev).unwrap_or(&prev));
        }
    }
    let head_of = |turn: usize| *head.get(&turn).unwrap_or(&turn);
    let mut origin: HashMap<usize, usize> = HashMap::new();
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for index in 0..spans.len() {
        if kinds[index] == Some(SpanKind::UserSpeech) && !standalone_speech(index) {
            plan.ignored.insert(index);
            continue;
        }
        if kinds[index].is_none() {
            continue;
        }
        let turn = match &owners[&index].voice_turn {
            _ if is_turn(index) || kinds[index] == Some(SpanKind::UserSpeech) => Ok(index),
            None => match turn_above(index)
                .or_else(|| transcribed_turn(index))
                .or_else(|| delegated(index))
            {
                Some(turn) => Ok(turn),
                None => {
                    plan.ignored.insert(index);
                    continue;
                }
            },
            Some(turn_id) => match resolve(index, turn_id) {
                Some(turn) if is_turn(turn) => Ok(turn),
                Some(_) => Err(format!("turn.id {turn_id} is not a user or agent turn")),
                None => Err(format!("Unresolved turn.id {turn_id}")),
            },
        };
        let turn = match turn {
            Ok(turn) => turn,
            Err(message) => {
                plan.failures.push(failure(&spans[index], message));
                plan.ignored.insert(index);
                continue;
            }
        };
        origin.insert(index, turn);
        let turn = head_of(turn);
        let request = match (kinds[turn], &spans[turn].source.voice.reply_to) {
            (Some(SpanKind::AgentTurn), Some(reply_to)) => match resolve(turn, reply_to) {
                Some(user_turn) if kinds[user_turn] == Some(SpanKind::UserTurn) => user_turn,
                _ => {
                    plan.warnings.insert(
                        turn,
                        format!("turn.reply_to {reply_to} is not a user turn in this trace"),
                    );
                    turn
                }
            },
            _ => turn,
        };
        groups.entry(head_of(request)).or_default().push(index);
    }
    for (request, mut group) in groups {
        group.sort_by(by_start);
        // Linked receipts can arrive after another utterance. Keep the playback in
        // its original position and retain the receipt as work until the bodies match.
        let mut linked = HashSet::new();
        for &index in &group {
            if kinds[index] != Some(SpanKind::Transcript)
                || kinds[origin[&index]] != Some(SpanKind::AgentTurn)
            {
                continue;
            }
            if let Some(speech) = transcribed_speech(index)
                && spans[speech].source.name.as_deref() == Some("agent_speech")
                && origin.get(&speech) == origin.get(&index)
                && linked.insert(speech)
            {
                let (first, second) = if by_start(&index, &speech).is_lt() {
                    (index, speech)
                } else {
                    (speech, index)
                };
                plan.speech_pairs.insert(first, second);
                kinds[index] = Some(SpanKind::Work(StepKind::Chat(Role::Conversation)));
            } else {
                kinds[index] = Some(SpanKind::AgentSpeech);
            }
        }
        // Without links, compare only neighboring candidates in the same original turn.
        let mut previous_speech = HashMap::new();
        for &index in &group {
            if kinds[index] != Some(SpanKind::AgentSpeech) {
                continue;
            }
            let source_turn = origin[&index];
            if linked.contains(&index) || spans[index].source.voice.transcribes.is_some() {
                previous_speech.remove(&source_turn);
                continue;
            }
            if let Some(first) = previous_speech.insert(source_turn, index)
                && spans[first].source.name != spans[index].source.name
            {
                plan.speech_pairs.insert(first, index);
            }
        }
        let turn = plan.turns.len();
        let response = group
            .iter()
            .rev()
            .copied()
            .find(|index| kinds[*index] == Some(SpanKind::AgentSpeech));
        // Speech from earlier turns merged into the response's turn joins the response.
        let mut responses = HashSet::new();
        if let Some(last) = response {
            for &index in group.iter().rev().skip_while(|index| **index != last) {
                match kinds[index] {
                    // A late caller transcript can arrive between two parts of one reply.
                    Some(SpanKind::AgentTurn | SpanKind::Transcript) => {}
                    Some(SpanKind::AgentSpeech)
                        if index == last
                            || (origin[&index] != origin[&last]
                                && head_of(origin[&index]) == head_of(origin[&last])) =>
                    {
                        responses.insert(index);
                    }
                    _ => break,
                }
            }
        }
        // Receiving the caller's text later does not extend the time they spoke.
        let end_time = group
            .iter()
            .filter(|&&index| {
                kinds[index] != Some(SpanKind::Transcript)
                    || spans[index].source.voice.transcribes.is_none()
            })
            .map(|index| spans[*index].source.end)
            .collect::<Option<Vec<_>>>()
            .and_then(|ends| ends.into_iter().max());
        let model = group
            .iter()
            .find(|index| kinds[**index] == Some(SpanKind::Work(StepKind::Chat(Role::Analysis))))
            .and_then(|index| spans[*index].source.model.clone());
        // The exchange starts when its opener does; earlier STT streams are only work.
        let start_time = spans[request].start;
        let mut position = 0;
        let mut span_count = 0;
        for &index in &group {
            let role = match kinds[index] {
                _ if index == request => VoiceRole::Request,
                Some(SpanKind::UserTurn | SpanKind::Transcript) => VoiceRole::Request,
                Some(SpanKind::AgentTurn) => VoiceRole::Reply,
                _ if responses.contains(&index) => VoiceRole::Response { position },
                Some(SpanKind::AgentSpeech) => VoiceRole::Work {
                    kind: StepKind::Chat(Role::Conversation),
                    position,
                },
                Some(SpanKind::Work(kind)) => VoiceRole::Work { kind, position },
                Some(SpanKind::UserSpeech) | None => continue,
            };
            if matches!(role, VoiceRole::Work { .. } | VoiceRole::Response { .. }) {
                position += 1;
            }
            span_count += 1;
            plan.owners.insert(
                index,
                VoiceOwnership {
                    turn,
                    origin: origin[&index],
                    role,
                },
            );
        }
        plan.turns.push(VoiceTurn {
            request,
            span_count,
            response,
            start_time,
            end_time,
            model,
        });
    }
    for (index, span) in spans.iter().enumerate() {
        if !in_scope(index) {
            continue;
        }
        if !span.source.voice.errors.is_empty()
            && (plan.is_voice(index) || kinds[index] == Some(SpanKind::Transcript))
        {
            plan.failures
                .push(failure(span, span.source.voice.errors.join("; ")));
        }
        if !plan.is_voice(index) {
            plan.ignored.insert(index);
            continue;
        }
        if span.source.voice.interrupted == Some(true) {
            plan.interrupted.insert(index);
        }
    }
    plan
}

/// Joins a later fragment of the same spoken response onto an earlier one.
pub(super) fn fold(mut response: AgentResponse, next: AgentResponse) -> AgentResponse {
    if let (Some(AssistantContent::Array(parts)), Some(AssistantContent::Array(more))) =
        (&mut response.response, next.response)
    {
        for part in more {
            match (parts.last_mut(), part) {
                (Some(AssistantContentPart::Text(last)), AssistantContentPart::Text(part)) => {
                    last.text = join_fragments(&[&last.text, &part.text])
                }
                (_, part) => parts.push(part),
            }
        }
    }
    response.opaque_input.extend(next.opaque_input);
    response.opaque_output.extend(next.opaque_output);
    response.end_time = next.end_time;
    response
}

pub(super) fn response(span: &PreparedSpan) -> Option<AgentResponse> {
    let response = span.response();
    let silent = response.opaque_output.is_empty()
        && matches!(&response.response, Some(AssistantContent::Array(parts)) if parts.is_empty());
    (!silent).then_some(response)
}
