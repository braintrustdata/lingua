use super::*;
use crate::processing::import::{
    ImportOptions, Span, SpanFields, import_span, import_span_with_options,
};
use crate::universal::{UserContent, UserContentPart};
use proptest::prelude::*;
use serde_json::Value;
use serde_json::json;

fn span(id: &str, start: i64, input: Value, output: Value) -> Span {
    Span::deserialize(json!({
        "id": id, "span_id": id, "root_span_id": "root", "span_parents": ["root"],
        "span_attributes": {"type": "llm"}, "metrics": {"start": start, "end": start + 1},
        "input": input, "output": output,
    }))
    .unwrap()
}

fn stream_from_sources(sources: Vec<Span>) -> Result<TrajectoryStream> {
    let headers = sources
        .into_iter()
        .map(|mut source| {
            source.input = None;
            source.output = None;
            import_span(source)
        })
        .collect::<Result<Vec<_>>>()?;
    TrajectoryStream::new(headers, false)
}

fn collect(collector: &mut TrajectoryCollector, events: Vec<TrajectoryEvent>) {
    for event in events {
        let wire = serde_json::to_value(event).unwrap();
        collector
            .push(serde_json::from_value(wire).unwrap())
            .unwrap();
    }
}

fn collect_stream(sources: Vec<Span>, tools: bool) -> Vec<Trajectory> {
    let spans = sources
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let build = if tools {
        TrajectoryStream::with_failures
    } else {
        TrajectoryStream::for_dialogue
    };
    let mut stream = build(
        spans.iter().map(ImportedSpan::header_only).collect(),
        vec![],
        false,
    )
    .unwrap();
    if tools {
        stream = stream.with_input_tool_results();
    }
    let mut collector = TrajectoryCollector::default();
    for span in spans.iter().rev() {
        collect(&mut collector, stream.push(span.clone()).unwrap());
    }
    collect(&mut collector, stream.finish().unwrap());
    let mut preview = collector.view().unwrap();
    preview[0].retain_recorded_work();
    assert_eq!(
        serde_json::to_value(preview[0].to_trajectory()).unwrap(),
        serde_json::to_value(&assemble(&spans, &[], false).unwrap()[0]).unwrap()
    );
    collector.snapshot().unwrap()
}

// The next prompt can be the only record of the conversation leading up to the first answer.
#[test]
fn initial_history_is_not_replayed() {
    let input = json!([
        {"role":"user", "content":"Book Friday"},
        {"role":"assistant", "content":"Booked Tuesday"},
        {"role":"user", "content":"I said Friday"}
    ]);
    let answer = json!({"role":"assistant", "content":"Sorry"});
    let mut next = input.clone();
    next.as_array_mut()
        .unwrap()
        .extend([answer.clone(), json!({"role":"user","content":"Thanks"})]);
    let mut sources = [
        span("first", 1, input.clone(), answer),
        span(
            "next",
            3,
            next,
            json!({"role":"assistant","content":"Anytime"}),
        ),
    ];
    let result = collect_stream(sources.to_vec(), false);
    let turns = &result[0].turns;
    assert_eq!(turns.len(), 2);
    assert_eq!(serde_json::to_value(&turns[0].request).unwrap(), input);
    assert_eq!(
        serde_json::to_value(&turns[1].request).unwrap(),
        json!([{"role":"user","content":"Thanks"}])
    );
    sources[0].input = None;
    for tools in [false, true] {
        let recovered = collect_stream(sources.to_vec(), tools);
        assert_eq!(
            serde_json::to_value(&recovered).unwrap(),
            serde_json::to_value(&result).unwrap()
        );
    }
}

#[test]
fn assistant_first_history_keeps_the_greeting_once() {
    let greeting = json!({"role":"assistant","content":"Welcome back!"});
    let question = json!({"role":"user","content":"Book Friday"});
    let reply = span(
        "reply",
        3,
        json!([greeting, question]),
        json!({"role":"assistant","content":"How many?"}),
    );
    let prompt_only = collect_stream(vec![reply.clone()], false);
    assert_eq!(
        serde_json::to_value(&prompt_only[0].turns[0].request).unwrap(),
        json!([greeting, question])
    );
    for input in [
        json!([]),
        json!([{"role":"system","content":"Greet the caller"}]),
    ] {
        let first = span("first", 1, input, greeting.clone());
        let result = collect_stream(vec![first, reply.clone()], false);
        let turns = &result[0].turns;
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].response_id.as_deref(), Some("first"));
        assert_eq!(
            serde_json::to_value(&turns[1].request).unwrap(),
            json!([question])
        );
    }
}

#[test]
fn initial_dialogue_can_end_with_an_assistant_message() {
    let input = json!([
        {"role":"user", "content":"Book Friday"},
        {"role":"assistant", "content":"Booked Tuesday"},
        {"role":"user", "content":"I said Friday"},
        {"role":"assistant", "content":"Sorry"}
    ]);
    let row = trajectory_row(
        "reply",
        1,
        input.clone(),
        json!({"role":"assistant","content":"Fixed"}),
    );
    assert_eq!(import_rows(&[row])[0]["turns"][0]["request"], input);
}

// A result may exist only in the next request. Replays and a matching tool span must not repeat it.
#[test]
fn unrecorded_tool_results_are_kept_once() {
    let request = json!({"role":"user","content":"Check booking"});
    let call = json!({"role":"assistant","content":"","tool_calls":[
        {"type":"function","id":"lookup","function":{"name":"check","arguments":"{}"}}
    ]});
    let result = json!({"role":"tool","tool_call_id":"lookup","content":"Booking unchanged"});
    let answer = json!({"role":"assistant","content":"Checked"});
    for recorded in [None, Some(2), Some(4)] {
        let mut sources = vec![
            span("call", 1, json!([request]), call.clone()),
            span("reply", 3, json!([result]), answer.clone()),
            span(
                "next",
                5,
                json!([request,call,result,answer,{"role":"user","content":"Thanks"}]),
                json!([]),
            ),
        ];
        if let Some(start) = recorded {
            let mut tool = span("tool", start, json!({}), json!("Booking unchanged"));
            tool.other.insert(
                "span_attributes".into(),
                json::json!({"type":"tool","name":"check"}),
            );
            tool.other
                .insert("metadata".into(), json::json!({"tool_call_id":"lookup"}));
            sources.push(tool);
        }
        let result = collect_stream(sources, true);
        let work = &result[0].turns[0].work;
        assert_eq!(work.len(), 2);
        assert!(matches!(work[1].work, Work::ToolResult(_)));
        assert_eq!(
            work[1].id,
            if recorded.is_some() { "tool" } else { "reply" }
        );
        assert_eq!(
            serde_json::to_string(&result)
                .unwrap()
                .matches("Booking unchanged")
                .count(),
            1
        );
    }
}

#[test]
fn prepared_history_preserves_turn_boundaries_and_message_keys() {
    let mut source = span(
        "followup",
        2,
        json!([
            {"role":"system","content":"Be concise."},
            {"role":"user","content":"Question"},
            {"role":"assistant","content":"Answer"},
            {"role":"tool","tool_call_id":"lookup","content":"Confirmed"},
            {"role":"user","content":"Follow-up"}
        ]),
        json!([{"role":"assistant","content":"Reply"}]),
    );
    let options = ImportOptions {
        preserve_unsupported: true,
    };
    let imported = import_span_with_options(source.clone(), options).unwrap();
    let expected = PreparedSpan::new(imported).unwrap();
    let input = source.input.take().unwrap();
    let items = input
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(index, item)| HistoryItem::prepare(item, index))
        .collect::<Vec<_>>();
    let history: Vec<_> = items.iter().collect();

    let stripped = import_span_with_options(source, options).unwrap();
    let unsupported = HistoryItem::prepare(&json::json!({"role":"unknown","content":"?"}), 0);
    assert!(
        PreparedSpan::from_history(stripped.clone(), &[history[0], &unsupported], || &input)
            .is_none()
    );
    let actual = PreparedSpan::from_history(stripped, &history, || &input)
        .unwrap()
        .unwrap();
    assert_eq!(actual.input_keys, expected.input_keys);
    let describe = |s: &PreparedSpan| {
        s.input
            .iter()
            .map(|m| {
                (
                    serde_json::to_value(m.message.as_ref()).unwrap(),
                    m.current,
                    m.history_index,
                    m.context,
                    m.history_only,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(describe(&actual), describe(&expected));
}

#[test]
fn grouped_traces_share_conversation_history() {
    let request = json!({"role": "user", "content": "Question"});
    let call = json!({"role": "assistant", "tool_calls": [{
        "id": "call", "type": "function",
        "function": {"name": "lookup", "arguments": "{}"}
    }]});
    let result = json!({"role": "tool", "tool_call_id": "call", "content": "Found"});
    let answer = json!({"role": "assistant", "content": "Answer"});
    let mut sources = vec![
        span("first", 1, json!([request]), json!([call])),
        span(
            "continuation",
            3,
            json!([request, call, result]),
            json!([answer]),
        ),
        span(
            "next",
            5,
            json!([request, call, result, answer,
            {"role": "user", "content": "Next question"}]),
            json!([{"role": "assistant", "content": "Next answer"}]),
        ),
    ];
    for (index, source) in sources.iter_mut().enumerate() {
        source
            .other
            .insert("root_span_id".into(), format!("trace-{index}").into());
    }
    let imported: Vec<_> = sources
        .into_iter()
        .map(|source| import_span(source).unwrap())
        .collect();
    let mut stream = TrajectoryStream::with_grouped_traces(
        imported.iter().map(ImportedSpan::header_only).collect(),
        vec![ImportFailure {
            root_span_id: "trace-2".into(),
            span_id: "broken".into(),
            message: "Invalid input".into(),
        }],
        false,
    )
    .unwrap();
    let mut collector = TrajectoryCollector::default();
    while let Some(id) = stream.pending_ids(1).first() {
        let source = imported
            .iter()
            .find(|span| span.header.id.as_ref() == Some(id))
            .unwrap();
        collect(&mut collector, stream.push(source.clone()).unwrap());
    }
    collect(&mut collector, stream.finish().unwrap());
    let trajectories = collector.snapshot().unwrap();
    assert_eq!(trajectories.len(), 1);
    assert_eq!(trajectories[0].turns.len(), 2);
    assert_eq!(trajectories[0].turns[0].request_id, "first");
    assert_eq!(
        trajectories[0].turns[0].response_id.as_deref(),
        Some("continuation")
    );
    assert_eq!(trajectories[0].turns[1].request_id, "next");
    assert_eq!(trajectories[0].scope.len(), 3);
    assert_eq!(
        trajectories[0].metadata["import_failures"],
        json::json!([{
            "span_id": "broken", "message": "Invalid input"
        }])
    );
}

#[test]
fn grouped_traces_preserve_task_only_turns() {
    let imported: Vec<_> = [
        json!({
            "id": "wrapper", "span_id": "root", "root_span_id": "llm-trace",
            "span_attributes": {"type": "task"}, "metrics": {"start": 0, "end": 3},
            "input": [{"role": "user", "content": "Wrapper request"}],
            "output": [{"role": "assistant", "content": "Wrapper response"}]
        }),
        json!({
            "id": "llm", "span_id": "llm", "root_span_id": "llm-trace",
            "span_parents": ["root"], "span_attributes": {"type": "llm"},
            "metrics": {"start": 1, "end": 2},
            "input": [{"role": "user", "content": "LLM request"}],
            "output": [{"role": "assistant", "content": "LLM response"}]
        }),
        json!({
            "id": "task", "span_id": "root", "root_span_id": "task-trace",
            "span_attributes": {"type": "task"}, "metrics": {"start": 4, "end": 5},
            "input": [{"role": "user", "content": "Task request"}],
            "output": [{"role": "assistant", "content": "Task response"}]
        }),
    ]
    .into_iter()
    .map(|row| import_span(Span::deserialize(row).unwrap()).unwrap())
    .collect();
    for (batch_size, reverse) in [(1, false), (16, true)] {
        let mut headers: Vec<_> = imported.iter().map(ImportedSpan::header_only).collect();
        if reverse {
            headers.reverse();
        }
        let mut stream = TrajectoryStream::with_grouped_traces(headers, Vec::new(), false).unwrap();
        let mut collector = TrajectoryCollector::default();
        loop {
            let pending = stream.pending_ids(batch_size);
            if pending.is_empty() {
                break;
            }
            for id in pending {
                let source = imported
                    .iter()
                    .find(|span| span.header.id.as_ref() == Some(&id))
                    .unwrap();
                collect(&mut collector, stream.push(source.clone()).unwrap());
            }
        }
        collect(&mut collector, stream.finish().unwrap());
        let trajectories = collector.snapshot().unwrap();
        assert_eq!(trajectories.len(), 1);
        assert_eq!(trajectories[0].scope.len(), 2);
        assert_eq!(trajectories[0].turns.len(), 2);
        for (turn, source) in trajectories[0].turns.iter().zip(&imported[1..]) {
            assert_eq!(Some(&turn.request_id), source.header.id.as_ref());
            assert_eq!(turn.response_id, source.header.id);
            assert_eq!(
                serde_json::to_value(&turn.request).unwrap(),
                serde_json::to_value(&source.input).unwrap()
            );
            assert!(turn.response.is_some());
        }
    }
}

#[derive(Clone, Deserialize)]
struct ImportFixture {
    #[serde(default)]
    import_options: ImportOptions,
    spans: Vec<Span>,
    turns: Vec<ExpectedTurn>,
    #[serde(default)]
    worker_responses: Vec<String>,
    start_times: Option<Vec<DateTime<Utc>>>,
    end_times: Option<Vec<Option<DateTime<Utc>>>>,
    compactions: Option<Vec<Value>>,
    request_tools: Option<Vec<Vec<crate::universal::UniversalTool>>>,
    requests: Option<Vec<Vec<Message>>>,
    #[serde(default)]
    import_failures: Vec<crate::serde_json::Value>,
    #[serde(default)]
    import_warnings: Vec<crate::serde_json::Value>,
    recordings: Option<crate::serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
struct ExpectedTurn {
    request_id: String,
    response_id: Option<String>,
    response_text: String,
    work_ids: Vec<String>,
    user_texts: Vec<String>,
    interrupted: Option<bool>,
}

fn check_import_fixture(fixture: &str) {
    let fixture: ImportFixture = serde_json::from_str(fixture).unwrap();
    check_fixture(&fixture);
    check_fixture_variants(&fixture);
}

fn check_fixture(fixture: &ImportFixture) {
    let mut snapshot = None;
    for (batch_size, import_bodies) in [(1, false), (16, false), (1, true), (16, true)] {
        let trajectories = run_fixture(fixture, batch_size, import_bodies, &[]);
        let actual = serde_json::to_value(&trajectories).unwrap();
        if let Some(expected) = &snapshot {
            assert_eq!(&actual, expected, "Import result depends on load order");
        }
        snapshot = Some(actual);
        assert_eq!(trajectories.len(), 1);
        if let Some(requests) = &fixture.requests {
            let actual: Vec<_> = trajectories[0]
                .turns
                .iter()
                .map(|turn| turn.request.as_ref().unwrap())
                .collect();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(requests).unwrap(),
            );
        }
        if let Some(request_tools) = &fixture.request_tools {
            let actual: Vec<Vec<_>> = trajectories[0]
                .turns
                .iter()
                .map(|turn| {
                    turn.request
                        .iter()
                        .flatten()
                        .filter_map(|message| match message {
                            Message::AdditionalTools { tools, .. } => Some(tools.clone()),
                            _ => None,
                        })
                        .flatten()
                        .collect()
                })
                .collect();
            assert_eq!(&actual, request_tools);
        }
        assert_eq!(
            trajectories[0]
                .metadata
                .get("import_failures")
                .cloned()
                .unwrap_or(crate::serde_json::json!([])),
            crate::serde_json::json!(fixture.import_failures),
        );
        assert_eq!(
            trajectories[0]
                .metadata
                .get("import_warnings")
                .cloned()
                .unwrap_or(crate::serde_json::json!([])),
            crate::serde_json::json!(fixture.import_warnings),
        );
        if let Some(recordings) = &fixture.recordings {
            assert_eq!(
                &crate::serde_json::to_value(&trajectories[0].recordings).unwrap(),
                recordings,
            );
        }
        if let Some(compactions) = &fixture.compactions {
            assert_eq!(
                trajectories[0]
                    .turns
                    .iter()
                    .filter_map(|turn| turn.compaction.as_ref())
                    .map(|compaction| serde_json::to_value(compaction).unwrap())
                    .collect::<Vec<_>>(),
                *compactions,
            );
        }
        if let Some(start_times) = &fixture.start_times {
            assert_eq!(
                &trajectories[0]
                    .turns
                    .iter()
                    .map(|turn| turn.start_time)
                    .collect::<Vec<_>>(),
                start_times,
            );
        }
        if let Some(end_times) = &fixture.end_times {
            assert_eq!(
                &trajectories[0]
                    .turns
                    .iter()
                    .map(|turn| turn.end_time)
                    .collect::<Vec<_>>(),
                end_times,
            );
        }
        let turns: Vec<_> = trajectories[0]
            .turns
            .iter()
            .map(|turn| ExpectedTurn {
                request_id: turn.request_id.clone(),
                interrupted: turn.interrupted,
                response_id: turn.response_id.clone(),
                response_text: match turn
                    .response
                    .as_ref()
                    .and_then(|response| response.response.as_ref())
                {
                    Some(AssistantContent::String(text)) => text.clone(),
                    Some(AssistantContent::Array(parts)) => parts
                        .iter()
                        .filter_map(|part| match part {
                            AssistantContentPart::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    None => String::new(),
                },
                work_ids: turn.work.iter().map(|step| step.id.clone()).collect(),
                user_texts: turn
                    .request
                    .iter()
                    .flatten()
                    .filter_map(|message| match message {
                        Message::User {
                            content: UserContent::String(text),
                        } => Some(text.clone()),
                        Message::User {
                            content: UserContent::Array(parts),
                        } => Some(
                            parts
                                .iter()
                                .filter_map(|part| match part {
                                    UserContentPart::Text(text) => Some(text.text.as_str()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ),
                        _ => None,
                    })
                    .collect(),
            })
            .collect();
        assert_eq!(turns, fixture.turns);
        let worker_responses: Vec<_> = trajectories[0]
            .turns
            .iter()
            .flat_map(|turn| &turn.work)
            .filter_map(|step| step.sub_agent.as_ref())
            .flat_map(|worker| &worker.turns)
            .filter_map(|turn| turn.response_id.clone())
            .collect();
        assert_eq!(worker_responses, fixture.worker_responses);
    }
    for sources in [
        fixture.spans.clone(),
        fixture.spans.iter().rev().cloned().collect(),
    ] {
        let mut stream = stream_from_sources(fixture.spans.clone()).unwrap();
        let mut collector = TrajectoryCollector::default();
        for source in sources {
            let span = import_span_with_options(source, fixture.import_options).unwrap();
            if stream.needs_payload(span.header.id.as_deref().unwrap()) {
                collect(&mut collector, stream.push(span).unwrap());
            }
        }
        collect(&mut collector, stream.finish().unwrap());
        assert_eq!(
            Some(serde_json::to_value(collector.snapshot().unwrap()).unwrap()),
            snapshot,
            "Import result depends on payload arrival order",
        );
    }
}

fn run_fixture(
    fixture: &ImportFixture,
    batch_size: usize,
    import_bodies: bool,
    priorities: &[u64],
) -> Vec<Trajectory> {
    let mut spans: Vec<_> = fixture.spans.iter().cloned().enumerate().collect();
    if priorities.is_empty() {
        if batch_size > 1 {
            spans.reverse();
        }
    } else {
        spans.sort_by_key(|(index, _)| priorities[*index]);
    }
    let headers: Vec<_> = spans
        .iter()
        .map(|(_, source)| {
            if import_bodies {
                import_span_with_options(source.clone(), fixture.import_options).unwrap()
            } else {
                SpanFields::deserialize(crate::serde_json::Value::Object(source.other.clone()))
                    .unwrap()
                    .import_header(fixture.import_options)
            }
            .header_only()
        })
        .collect();
    let source_headers: Vec<_> = headers.iter().map(|span| span.header.clone()).collect();
    let mut stream = TrajectoryStream::new(headers, false).unwrap();
    let mut collector = TrajectoryCollector::default();
    let mut events = Vec::new();
    let snapshot_stride = fixture.spans.len().div_ceil(16).max(1);
    let mut event_count = 0;
    loop {
        let mut ids = stream.pending_ids(usize::MAX);
        if ids.is_empty() {
            break;
        }
        if !priorities.is_empty() {
            ids.sort_by_key(|id| {
                spans
                    .iter()
                    .position(|(_, source)| source.other["id"].as_str() == Some(id.as_str()))
                    .unwrap()
            });
        }
        ids.truncate(batch_size);
        for id in ids.iter().rev() {
            let source = fixture
                .spans
                .iter()
                .find(|source| source.other["id"].as_str() == Some(id.as_str()))
                .unwrap();
            let batch = stream
                .push(import_span_with_options(source.clone(), fixture.import_options).unwrap())
                .unwrap();
            for event in &batch {
                collector.push(event.clone()).unwrap();
                event_count += 1;
                if event_count % snapshot_stride == 0 {
                    collector.snapshot().unwrap();
                }
            }
            events.extend(batch);
        }
    }
    let final_events = stream.finish().unwrap();
    for event in &final_events {
        collector.push(event.clone()).unwrap();
    }
    events.extend(final_events);
    let mut deferred = TrajectoryCollector::default();
    collect(&mut deferred, events);
    assert!(collector.is_complete());
    let result = collector.snapshot().unwrap();
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        serde_json::to_value(deferred.snapshot().unwrap()).unwrap()
    );
    check_span_coverage(fixture, &source_headers, &result);
    result
}

fn check_span_coverage(
    fixture: &ImportFixture,
    headers: &[SpanContext],
    trajectories: &[Trajectory],
) {
    fn visit<'a>(trajectory: &'a Trajectory, owners: &mut HashMap<&'a str, &'a Trajectory>) {
        for turn in &trajectory.turns {
            let mut ids = HashSet::from([turn.request_id.as_str()]);
            if let Some(id) = &turn.response_id {
                ids.insert(id);
            }
            let mut work_ids = HashSet::new();
            for step in &turn.work {
                assert!(work_ids.insert(&step.id), "Duplicate work span {}", step.id);
                assert_ne!(
                    turn.response_id.as_ref(),
                    Some(&step.id),
                    "Final response duplicated as work"
                );
                ids.insert(&step.id);
                if let Some(worker) = &step.sub_agent {
                    visit(worker, owners);
                }
            }
            for id in ids {
                assert!(
                    owners.insert(id, trajectory).is_none(),
                    "Span {id} belongs to multiple turns"
                );
            }
        }
    }
    let roots: HashSet<_> = trajectories
        .iter()
        .map(|trajectory| match &trajectory.scope[0] {
            Scope::Trace { trace_id } => trace_id,
            _ => panic!("Expected a root trajectory"),
        })
        .collect();
    assert_eq!(
        roots,
        headers
            .iter()
            .filter_map(|header| header.root_span_id.as_ref())
            .collect()
    );
    for trajectory in trajectories {
        let Scope::Trace { trace_id } = &trajectory.scope[0] else {
            panic!("Expected a root trajectory");
        };
        let mut owners = HashMap::new();
        visit(trajectory, &mut owners);
        let scoped: HashMap<_, _> = headers
            .iter()
            .filter(|header| header.root_span_id.as_ref() == Some(trace_id))
            .map(|header| {
                (
                    header.span_id.as_ref().or(header.id.as_ref()).unwrap(),
                    header,
                )
            })
            .collect();
        for header in scoped.values() {
            if !matches!(header.kind.as_str(), "llm" | "tool") || header.start.is_none() {
                continue;
            }
            let mut ancestor = Some(*header);
            let mut visited = HashSet::new();
            let mut excluded = false;
            while let Some(current) = ancestor {
                // Pipecat's live model span covers the whole call, so no turn owns it.
                if current.scorer
                    || current.kind == "score"
                    || current.name.as_deref() == Some("pipecat.live")
                {
                    excluded = true;
                    break;
                }
                if !visited.insert(&current.id) {
                    excluded = true;
                    break;
                }
                ancestor = current
                    .span_parents
                    .first()
                    .and_then(|id| scoped.get(id).copied());
            }
            if !excluded {
                let id = header.id.as_ref().unwrap();
                assert!(owners.contains_key(id.as_str()), "Lost span {id}");
            }
        }
        for source in &fixture.spans {
            let Some(owner) = source.other["id"].as_str().and_then(|id| owners.get(id)) else {
                continue;
            };
            let imported =
                import_span_with_options(source.clone(), fixture.import_options).unwrap();
            // Voice requests come from turn spans. An LLM call started before the caller
            // finished speaking holds only part of the transcript.
            if imported.header.analysis
                || (imported.header.kind == "llm" && imported.header.voice.turn_id.is_some())
                || !matches!(imported.header.kind.as_str(), "llm" | "task")
            {
                continue;
            }
            let requests: HashSet<_> = owner
                .turns
                .iter()
                .flat_map(|turn| turn.request.iter().flatten())
                .filter(|message| matches!(message, Message::User { .. }))
                .map(message_dedup_hash)
                .collect();
            for (index, message) in imported
                .input
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, message)| !matches!(message, Message::Assistant { .. }))
            {
                if matches!(message, Message::User { .. })
                    && !imported.context_messages.contains(&index)
                {
                    assert!(
                        requests.contains(&message_dedup_hash(message)),
                        "Lost current user message from {}",
                        imported.header.id.as_ref().unwrap()
                    );
                }
            }
        }
    }
}

fn check_fixture_variants(fixture: &ImportFixture) {
    let baseline = serde_json::to_value(run_fixture(fixture, 1, false, &[])).unwrap();
    let strategy = (
        proptest::collection::vec(any::<u64>(), fixture.spans.len()),
        1..=fixture.spans.len().max(1),
        any::<bool>(),
    );
    let mut runner = proptest::test_runner::TestRunner::new(proptest::test_runner::Config {
        cases: 8,
        failure_persistence: None,
        ..Default::default()
    });
    runner
        .run(&strategy, |(order, batch_size, full)| {
            prop_assert_eq!(
                serde_json::to_value(run_fixture(fixture, batch_size, full, &order)).unwrap(),
                baseline.clone()
            );
            Ok(())
        })
        .unwrap();
    for (kind, purpose) in [("task", None), ("score", None), ("llm", Some("scorer"))] {
        let mut variant = fixture.clone();
        let first = &variant.spans[0];
        variant.spans.push(
            Span::deserialize(json!({
                "id": "fixture-auxiliary", "span_id": "fixture-auxiliary",
                "root_span_id": first.other["root_span_id"],
                "span_parents": [first.other.get("span_id").unwrap_or(&first.other["id"])],
                "span_attributes": {"type": kind, "purpose": purpose}, "metrics": {"start": 0, "end": 1},
                "input": (kind != "task").then(|| json!([{"role": "user", "content": "Score the answer"}])),
                "output": (kind != "task").then(|| json!([{"role": "assistant", "content": "Pass"}]))
            }))
            .unwrap(),
        );
        assert_eq!(
            serde_json::to_value(run_fixture(&variant, 16, false, &[])).unwrap(),
            baseline
        );
    }
    check_content_bearing_auxiliaries(fixture);
}

fn check_content_bearing_auxiliaries(fixture: &ImportFixture) {
    let mut baseline = run_fixture(fixture, 1, false, &[]);
    let mut wrapped = fixture.clone();
    let mut wrappers = Vec::new();
    for source in &mut wrapped.spans {
        let imported = import_span_with_options(source.clone(), fixture.import_options).unwrap();
        if !fixture
            .turns
            .iter()
            .any(|turn| Some(&turn.request_id) == imported.header.id.as_ref())
            || imported.header.analysis
            || !imported.errors.is_empty()
            || !imported.input.iter().enumerate().any(|(index, message)| {
                matches!(message, Message::User { .. })
                    && !imported.context_messages.contains(&index)
            })
        {
            continue;
        }
        let id = format!("fixture-wrapper-{}", imported.header.id.as_ref().unwrap());
        let parents = source
            .other
            .insert("span_parents".into(), crate::serde_json::json!([id]));
        wrappers.push(
            Span::deserialize(json!({
                "id": id, "span_id": id, "root_span_id": imported.header.root_span_id,
                "span_parents": parents, "span_attributes": {"type": "task"},
                "metrics": source.other.get("metrics"), "created": source.other.get("created"),
                "input": source.input,
            }))
            .unwrap(),
        );
    }
    if !wrappers.is_empty() {
        wrapped.spans.extend(wrappers);
        assert_eq!(
            serde_json::to_value(run_fixture(&wrapped, 16, false, &[])).unwrap(),
            serde_json::to_value(&baseline).unwrap(),
            "A wrapper carrying the conversation changed it"
        );
    }

    let parent = fixture
        .turns
        .iter()
        .filter_map(|turn| turn.response_id.as_ref())
        .find_map(|id| {
            let source = fixture
                .spans
                .iter()
                .find(|source| source.other["id"].as_str() == Some(id))?;
            let header = import_span_with_options(source.clone(), fixture.import_options)
                .unwrap()
                .header;
            let start = header.start?;
            let end = header.end?;
            (end > start && header.compaction.is_none()).then_some((header, start, end))
        });
    let Some((parent, start, end)) = parent else {
        return;
    };
    let mut variant = fixture.clone();
    variant.spans.push(Span::deserialize(json!({
        "id": "fixture-analysis", "span_id": "fixture-analysis", "root_span_id": parent.root_span_id,
        "span_parents": [parent.span_id.or(parent.id)],
        "span_attributes": {"type": "llm"}, "metadata": {"trajectory_role": "analysis"},
        "metrics": {"start": (start + (end - start) / 2).timestamp_micros() as f64 / 1e6,
                    "end": end.timestamp_micros() as f64 / 1e6},
        "input": [{"role": "user", "content": "Check the answer"}],
        "output": [{"role": "assistant", "content": "The answer is consistent"}],
    })).unwrap());
    let mut result = run_fixture(&variant, 16, false, &[]);
    let mut found = 0;
    assert_eq!(result[0].turns.len(), baseline[0].turns.len());
    for (turn, expected) in result[0].turns.iter_mut().zip(&mut baseline[0].turns) {
        turn.work.retain(|step| {
            if step.id != "fixture-analysis" {
                return true;
            }
            assert!(matches!(step.work, Work::LLMAnalysis(_)));
            if expected.end_time.is_some() {
                expected.end_time = expected.end_time.max(step.end_time);
            }
            found += 1;
            false
        });
    }
    assert_eq!(found, 1);
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        serde_json::to_value(baseline).unwrap(),
        "An analysis child changed the conversation"
    );
}

#[derive(Clone, Copy, Debug)]
enum TurnIds {
    Inferred,
    SharedAcrossSteering,
    Distinct,
}

impl TurnIds {
    fn value(self, turn: usize) -> Option<String> {
        match self {
            Self::Inferred => None,
            Self::SharedAcrossSteering => Some("shared".into()),
            Self::Distinct => Some(format!("turn-{turn}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ConversationVariation {
    Plain,
    TiedStarts,
    Resumed,
    Compaction,
    Interrupted,
    Context,
    Worker,
}

fn generated_conversation(
    turns: &[(u8, usize, bool)],
    ids: TurnIds,
    variation: ConversationVariation,
) -> ImportFixture {
    let mut spans = Vec::new();
    let mut expected: Vec<ExpectedTurn> = Vec::new();
    let mut worker_responses = Vec::new();
    let mut history = vec![json!({"role": "system", "content": "Initial instructions"})];
    for (turn, &(prompt, tools, retry)) in turns.iter().enumerate() {
        history[0] = json!({"role": "system", "content": format!("Instructions {turn}")});
        if variation == ConversationVariation::Compaction && turn == 1 {
            let mut compact = span("compact", spans.len() as i64 * 2 + 1, json!([]), json!([]));
            compact.other.insert(
                "metadata".into(),
                crate::serde_json::json!({"compaction": true}),
            );
            spans.push(compact);
            expected.push(ExpectedTurn {
                request_id: "compact".into(),
                response_id: None,
                response_text: String::new(),
                user_texts: Vec::new(),
                work_ids: vec!["compact".into()],
                interrupted: None,
            });
            history.drain(1..history.len() - 1);
        }
        if variation == ConversationVariation::Interrupted && turn == 1 {
            history.push(json!({"role": "developer", "content": "<turn_aborted>Previous turn interrupted</turn_aborted>"}));
            expected[0].interrupted = Some(true);
        }
        let request = format!("Request {prompt}");
        history.push(json!({"role": "user", "content": request}));
        let mut user_texts = vec![request];
        if variation == ConversationVariation::Context {
            let context = format!("<environment_context>Environment {turn}</environment_context>");
            history.push(json!({"role": "user", "content": context}));
            user_texts.push(context);
        }
        let first = spans.len();
        let mut work_ids = Vec::new();
        if retry {
            let id = format!("retry-{turn}");
            spans.push(span(
                &id,
                spans.len() as i64 * 2 + 1,
                json!(history),
                json!([]),
            ));
            work_ids.push(id);
        }
        let tools = if variation == ConversationVariation::Worker && turn == 0 {
            tools.max(1)
        } else {
            tools
        };
        for tool in 0..tools {
            let id = format!("call-{turn}-{tool}");
            let call = json!({"role": "assistant", "content": null, "tool_calls": [{
                "type": "function", "id": id,
                "function": {"name": "example_tool", "arguments": "{}"}
            }]});
            spans.push(span(
                &id,
                spans.len() as i64 * 2 + 1,
                json!(history),
                json!([call]),
            ));
            work_ids.push(id.clone());
            history.push(call);
            let tool_id = format!("tool-{turn}-{tool}");
            let start = spans.len() as i64 * 2 + 1;
            let mut result = span(&tool_id, start, json!({}), json!("Result"));
            result.other.insert(
                "span_attributes".into(),
                crate::serde_json::json!({"type": "tool", "name": "example_tool"}),
            );
            result.other.insert(
                "metadata".into(),
                crate::serde_json::json!({"tool_call_id": id}),
            );
            spans.push(result);
            if variation == ConversationVariation::Worker && turn == 0 && tool == 0 {
                let mut worker = span(
                    "worker",
                    start,
                    json!([
                        {"role": "user", "content": "Worker request"}
                    ]),
                    json!([{"role": "assistant", "content": "Worker answer"}]),
                );
                worker
                    .other
                    .insert("span_parents".into(), crate::serde_json::json!([tool_id]));
                spans.push(worker);
                worker_responses.push("worker".into());
            }
            work_ids.push(tool_id);
            history.push(json!({"role": "tool", "tool_call_id": id, "content": "Result"}));
        }
        let final_id = format!("final-{turn}");
        let response_text = format!("Answer {turn}");
        let answer = json!({"role": "assistant", "content": response_text});
        spans.push(span(
            &final_id,
            spans.len() as i64 * 2 + 1,
            json!(history),
            json!([answer]),
        ));
        history.push(answer);
        if let Some(turn_id) = ids.value(turn) {
            for source in &mut spans[first..] {
                source
                    .other
                    .entry("metadata")
                    .or_insert_with(|| crate::serde_json::json!({}))["turn_id"] =
                    crate::serde_json::json!(turn_id);
            }
        }
        expected.push(ExpectedTurn {
            request_id: spans[first].other["id"].as_str().unwrap().to_owned(),
            response_id: Some(final_id),
            response_text,
            user_texts,
            work_ids,
            interrupted: None,
        });
    }
    if variation == ConversationVariation::TiedStarts {
        for (index, source) in spans.iter_mut().enumerate() {
            source.other.insert(
                "metrics".into(),
                crate::serde_json::json!({"start": 1, "end": 2}),
            );
            source.other["span_attributes"]["exec_counter"] = crate::serde_json::json!(index);
        }
    }
    if variation == ConversationVariation::Resumed {
        let first = spans
            .iter()
            .find(|source| source.other["id"] == "final-0")
            .unwrap();
        let mut resumed = span("resumed", 0, json!([]), json!([]));
        resumed.input = first.input.clone();
        resumed.other.insert(
            "metrics".into(),
            crate::serde_json::json!({
                "start": 0.5, "end": spans.len() * 2 + 1,
            }),
        );
        if let Some(turn_id) = ids.value(0) {
            resumed.other.insert(
                "metadata".into(),
                crate::serde_json::json!({"turn_id": turn_id}),
            );
        }
        spans.push(resumed);
        let target = if matches!(ids, TurnIds::Distinct) {
            &mut expected[0]
        } else {
            expected.last_mut().unwrap()
        };
        target.work_ids.push("resumed".into());
    }
    ImportFixture {
        spans,
        turns: expected,
        import_options: ImportOptions::default(),
        worker_responses,
        import_failures: Vec::new(),
        import_warnings: Vec::new(),
        start_times: None,
        end_times: None,
        compactions: None,
        request_tools: None,
        requests: None,
        recordings: None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn generated_conversations_roundtrip(
        turns in proptest::collection::vec((0u8..3, 0usize..4, any::<bool>()), 2..7),
        ids in prop::sample::select(vec![TurnIds::Inferred, TurnIds::SharedAcrossSteering, TurnIds::Distinct]),
        priorities in proptest::collection::vec(any::<u64>(), 128),
        batch_size in 1usize..20,
    ) {
        use ConversationVariation::*;
        for variation in [Plain, TiedStarts, Resumed, Compaction, Interrupted, Context, Worker] {
            let fixture = generated_conversation(&turns, ids, variation);
            check_fixture(&fixture);
            let baseline = run_fixture(&fixture, 1, false, &[]);
            let shuffled = run_fixture(&fixture, batch_size, false, &priorities);
            prop_assert_eq!(serde_json::to_value(&baseline).unwrap(), serde_json::to_value(shuffled).unwrap());
            for (index, turn) in baseline[0].turns.iter().filter(|turn| turn.compaction.is_none()).enumerate() {
                let Some(Message::System { content: UserContent::String(instructions) }) =
                    turn.request.as_ref().unwrap().first() else { panic!("Missing system instructions") };
                prop_assert_eq!(instructions, &format!("Instructions {index}"));
            }
            if variation == Worker {
                let worker = baseline[0].turns.iter().flat_map(|turn| &turn.work)
                    .find_map(|step| step.sub_agent.as_ref()).unwrap();
                prop_assert_eq!(worker.turns.len(), 1);
                prop_assert_eq!(serde_json::to_value(&worker.turns[0].request).unwrap(), json!([
                    {"role": "user", "content": "Worker request"}
                ]));
            }
            if variation == Plain {
                check_content_bearing_auxiliaries(&fixture);
            }
        }
    }
}

#[test]
fn preserves_opaque_items_without_weakening_strict_imports() {
    let fixture: ImportFixture = serde_json::from_str(include_str!(
        "fixtures/opaque-history-tool-continuation.json"
    ))
    .unwrap();
    let source = fixture.spans[0].clone();
    let strict = import_span(source.clone()).unwrap();
    assert!(strict.input.is_empty());
    assert!(!strict.errors.is_empty());
    let imported = import_span_with_options(source.clone(), fixture.import_options).unwrap();
    assert!(imported.errors.is_empty());
    assert!(matches!(imported.input.as_slice(), [Message::User { .. }]));
    assert_eq!(imported.opaque_input.len(), 1);
    assert_eq!(imported.opaque_input[0].index, Some(0));
    assert_eq!(imported.opaque_input[0].value, source.input.unwrap()[0]);
    assert_eq!(imported.opaque_output[0].value, source.output.unwrap()[0]);
    assert!(imported.header_only().opaque_input.is_empty());
    let item = crate::providers::openai::generated::InputItem::deserialize(
        &imported.opaque_input[0].value,
    )
    .unwrap();
    assert!(
        <Vec<Message> as crate::universal::convert::TryFromLLM<
            Vec<crate::providers::openai::generated::InputItem>,
        >>::try_from(vec![item])
        .is_err()
    );
}

#[test]
fn best_effort_import_preserves_unsupported_items_and_diagnostics() {
    let spans: Vec<Span> =
        serde_json::from_str(include_str!("fixtures/unsupported-mixed-input.json")).unwrap();
    let source = spans[0].clone();
    let strict = import_span(source.clone()).unwrap();
    assert!(strict.input.is_empty());
    assert!(strict.output.is_empty());
    let imported = import_span_with_options(
        source,
        ImportOptions {
            preserve_unsupported: true,
        },
    )
    .unwrap();
    assert!(!imported.input.is_empty());
    assert!(!imported.output.is_empty());
    assert!(imported.errors.is_empty());
    assert_eq!(
        imported.warnings,
        [
            "input: Unsupported message item at index 0",
            "output: Unsupported message item at index 1",
        ]
    );
    assert_eq!(imported.opaque_input.len(), 1);
    assert_eq!(imported.opaque_output.len(), 1);
    let trajectories = assemble(std::slice::from_ref(&imported), &[], false).unwrap();
    let turn = &trajectories[0].turns[0];
    assert_eq!(turn.request.as_ref().unwrap().len(), 1);
    let response = turn.response.as_ref().unwrap();
    assert!(response.response.is_some());
    assert_eq!(
        response.opaque_input[0].value,
        imported.opaque_input[0].value
    );
    assert_eq!(
        response.opaque_output[0].value,
        imported.opaque_output[0].value
    );
    assert_eq!(response.opaque_output[0].index, Some(1));
    assert!(!trajectories[0].metadata.contains_key("import_failures"));
}

fn check_preserved_metadata_fixture(fixture: &str) {
    let fixture: ImportFixture = serde_json::from_str(fixture).unwrap();
    let source = fixture.spans[0].clone();
    let strict = import_span(source.clone()).unwrap();
    assert!(strict.input.is_empty());
    assert!(!strict.errors.is_empty());
    assert!(strict.warnings.is_empty());
    let imported = import_span_with_options(source.clone(), fixture.import_options).unwrap();
    assert!(imported.errors.is_empty(), "{:?}", imported.errors);
    assert!(!imported.warnings.is_empty());
    assert!(matches!(imported.input.as_slice(), [Message::User { .. }]));
    assert_eq!(imported.opaque_input.len(), 1);
    assert_eq!(imported.opaque_input[0].index, Some(0));
    assert_eq!(imported.opaque_input[0].value, source.input.unwrap()[0]);
    assert!(imported.opaque_input[0].is_metadata);
    check_fixture(&fixture);
    let trajectories = run_fixture(&fixture, 1, false, &[]);
    assert!(trajectories[0].turns[0].opaque_request[0].is_metadata);
}

#[test]
fn preserves_unconvertible_tool_metadata() {
    check_preserved_metadata_fixture(include_str!("fixtures/responses-opaque-tool-metadata.json"));
}

#[test]
fn preserves_unconvertible_file_metadata() {
    check_preserved_metadata_fixture(include_str!("fixtures/responses-cached-file.json"));
}

#[test]
fn message_only_imports_preserve_readable_messages() {
    let spans: Vec<Span> =
        serde_json::from_str(include_str!("fixtures/unsupported-mixed-input.json")).unwrap();
    let expected = crate::processing::import::import_messages_from_spans(vec![Span {
        input: Some(
            crate::serde_json::json!([{ "role": "user", "content": "Acknowledge the report" }]),
        ),
        output: Some(
            crate::serde_json::json!([{ "role": "assistant", "content": "Partial reply" }]),
        ),
        other: Default::default(),
    }]);
    assert_eq!(expected.len(), 2);
    for import in [
        crate::processing::import::import_messages_from_spans,
        crate::processing::import::import_and_deduplicate_messages,
    ] {
        assert_eq!(
            serde_json::to_value(import(vec![spans[0].clone()])).unwrap(),
            serde_json::to_value(&expected).unwrap(),
        );
    }
}

#[test]
fn preserves_compaction_payloads_as_opaque_data() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/nested-compaction-payload.json")).unwrap();
    let source = fixture
        .spans
        .into_iter()
        .find(|span| span.other["id"] == "compact-call")
        .unwrap();
    let original_input = source.input.clone().unwrap();
    let original_output = source.output.clone().unwrap();
    let imported = import_span_with_options(source, fixture.import_options).unwrap();
    assert!(imported.output.is_empty());
    assert!(imported.errors.is_empty());
    assert_eq!(imported.opaque_output.len(), 1);
    assert_eq!(imported.opaque_output[0].index, None);
    assert_eq!(imported.opaque_output[0].value, original_output);
    assert!(imported.input.is_empty());
    assert_eq!(imported.opaque_input.len(), 1);
    assert_eq!(imported.opaque_input[0].index, None);
    assert_eq!(imported.opaque_input[0].value, original_input);
}

#[test]
fn preserves_custom_content_without_inventing_messages() {
    let source: Span =
        serde_json::from_str(include_str!("fixtures/custom-content-payload.json")).unwrap();
    let original_input = source.input.clone().unwrap();
    let original_output = source.output.clone().unwrap();
    let imported = import_span_with_options(
        source,
        ImportOptions {
            preserve_unsupported: true,
        },
    )
    .unwrap();
    assert!(imported.input.is_empty());
    assert!(imported.output.is_empty());
    assert!(imported.errors.is_empty());
    assert!(!imported.warnings.is_empty());
    assert_eq!(imported.opaque_input.len(), 3);
    for (index, item) in imported.opaque_input.iter().enumerate() {
        assert_eq!(item.index, Some(index));
        assert_eq!(item.value, original_input["messages"][index]);
    }
    assert_eq!(imported.opaque_output[0].value, original_output);
    let trajectories = assemble(&[imported], &[], false).unwrap();
    let turn = &trajectories[0].turns[0];
    assert!(turn.request.as_ref().unwrap().is_empty());
    assert_eq!(turn.opaque_request.len(), 3);
    let Work::AgentResponse(response) = &turn.work[0].work else {
        panic!("Expected agent response");
    };
    assert_eq!(response.opaque_output[0].value, original_output);
    assert!(!trajectories[0].metadata.contains_key("import_failures"));
}

macro_rules! import_fixture {
    ($test:ident, $file:literal) => {
        #[test]
        fn $test() {
            check_import_fixture(include_str!($file));
        }
    };
}

#[test]
fn structured_json_survives_trajectory_streaming() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/structured-json-payloads.json")).unwrap();
    check_fixture(&fixture);
    for batch_size in [1, 16] {
        let trajectories = run_fixture(&fixture, batch_size, false, &[]);
        let turn = &trajectories[0].turns[0];
        assert_eq!(
            turn.opaque_request[0].value,
            *fixture.spans[0].input.as_ref().unwrap()
        );
        assert_eq!(turn.opaque_request[0].index, None);
        assert!(!turn.opaque_request[0].is_metadata);
        let Work::AgentResponse(draft) = &turn.work[0].work else {
            panic!("Expected agent response")
        };
        assert_eq!(draft.opaque_input[0].value, turn.opaque_request[0].value);
        assert!(draft.opaque_output.is_empty());
        let Work::LLMAnalysis(analysis) = &turn.work[1].work else {
            panic!("Expected analysis")
        };
        assert_eq!(
            analysis.opaque_input[0].value,
            *fixture.spans[1].input.as_ref().unwrap()
        );
        assert_eq!(
            analysis.opaque_output[0].value,
            *fixture.spans[1].output.as_ref().unwrap()
        );
        assert_eq!(
            turn.response.as_ref().unwrap().opaque_input[0].value,
            *fixture.spans[2].input.as_ref().unwrap()
        );
    }
}

import_fixture!(
    nested_compaction_payload,
    "fixtures/nested-compaction-payload.json"
);
import_fixture!(replayed_abort_marker, "fixtures/replayed-abort-marker.json");
import_fixture!(
    voice_interruption_before_playback,
    "fixtures/voice-interruption-before-playback.json"
);
import_fixture!(
    voice_interruption_during_playback,
    "fixtures/voice-interruption-during-playback.json"
);

import_fixture!(
    pipecat_live_crosstalk,
    "fixtures/pipecat-live-crosstalk.json"
);
import_fixture!(
    pipecat_live_delegation,
    "fixtures/pipecat-live-delegation.json"
);
import_fixture!(
    pipecat_live_fragmented_turns,
    "fixtures/pipecat-live-fragmented-turns.json"
);
import_fixture!(
    pipecat_interruption_during_playback,
    "fixtures/pipecat-interruption-during-playback.json"
);
import_fixture!(
    voice_unowned_user_speech,
    "fixtures/voice-unowned-user-speech.json"
);
import_fixture!(
    voice_user_turn_with_unowned_speech,
    "fixtures/voice-user-turn-with-unowned-speech.json"
);
import_fixture!(invalid_turn_ids, "fixtures/invalid-turn-ids.json");
import_fixture!(header_import_errors, "fixtures/header-import-errors.json");
import_fixture!(
    invalid_compaction_hints,
    "fixtures/invalid-compaction-hints.json"
);
import_fixture!(completed_retry, "fixtures/completed-retry.json");
import_fixture!(
    unsupported_only_payloads,
    "fixtures/unsupported-only-payloads.json"
);

import_fixture!(responses_tool_cycle, "fixtures/responses-tool-cycle.json");
import_fixture!(
    responses_attachment_history,
    "fixtures/responses-attachment-history.json"
);
import_fixture!(
    tool_definitions_across_turns,
    "fixtures/tool-definitions-across-turns.json"
);
import_fixture!(
    responses_parent_turns,
    "fixtures/responses-parent-turns.json"
);
import_fixture!(chat_tool_cycle, "fixtures/chat-tool-cycle.json");
import_fixture!(
    anthropic_tool_results_are_not_user_turns,
    "fixtures/anthropic-tool-results-are-not-user-turns.json"
);
import_fixture!(
    nested_worker_and_embedding,
    "fixtures/nested-worker-and-embedding.json"
);
import_fixture!(
    compaction_and_resumed_parent,
    "fixtures/compaction-and-resumed-parent.json"
);
import_fixture!(task_only_trace, "fixtures/task-only-trace.json");
import_fixture!(non_final_task_output, "fixtures/non-final-task-output.json");
import_fixture!(
    standalone_continuation,
    "fixtures/standalone-continuation.json"
);
import_fixture!(
    continuation_with_rewritten_history,
    "fixtures/continuation-with-rewritten-history.json"
);
import_fixture!(
    repeated_standalone_prompts,
    "fixtures/repeated-standalone-prompts.json"
);
import_fixture!(
    repeated_prompts_in_explicit_task,
    "fixtures/repeated-prompts-in-explicit-task.json"
);
import_fixture!(
    task_conversation_with_scorers,
    "fixtures/task-conversation-with-scorers.json"
);
import_fixture!(
    task_conversation_with_analysis,
    "fixtures/task-conversation-with-analysis.json"
);
import_fixture!(
    task_conversation_with_worker,
    "fixtures/task-conversation-with-worker.json"
);
import_fixture!(
    task_conversation_with_root_llm,
    "fixtures/task-conversation-with-root-llm.json"
);
import_fixture!(
    task_parent_with_scorer,
    "fixtures/task-parent-with-scorer.json"
);
import_fixture!(task_parent_with_tool, "fixtures/task-parent-with-tool.json");
import_fixture!(task_parent_with_llm, "fixtures/task-parent-with-llm.json");
import_fixture!(
    task_wrapper_with_task,
    "fixtures/task-wrapper-with-task.json"
);
import_fixture!(
    opaque_history_tool_continuation,
    "fixtures/opaque-history-tool-continuation.json"
);
import_fixture!(
    provider_tools_and_final_answer,
    "fixtures/provider-tools-and-final-answer.json"
);
import_fixture!(
    turns_with_tied_starts,
    "fixtures/turns-with-tied-starts.json"
);
import_fixture!(
    excluded_scorer_import_failures,
    "fixtures/excluded-scorer-import-failures.json"
);
import_fixture!(
    steering_before_tool_result,
    "fixtures/steering-before-tool-result.json"
);
import_fixture!(
    instructions_across_turns,
    "fixtures/instructions-across-turns.json"
);
import_fixture!(empty_assistant_text, "fixtures/empty-assistant-text.json");
import_fixture!(
    analysis_overlapping_conversation,
    "fixtures/analysis-overlapping-conversation.json"
);
import_fixture!(simultaneous_starts, "fixtures/simultaneous-starts.json");
import_fixture!(task_with_empty_child, "fixtures/task-with-empty-child.json");
import_fixture!(
    task_boundary_with_child,
    "fixtures/task-boundary-with-child.json"
);
import_fixture!(
    task_boundary_after_llm,
    "fixtures/task-boundary-after-llm.json"
);

#[test]
fn a_pending_child_does_not_block_an_independent_task() {
    let mut fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/task-with-empty-child.json")).unwrap();
    fixture.spans.push(
        Span::deserialize(json!({
            "id": "other", "span_id": "other", "root_span_id": "other",
            "span_attributes": {"type": "task"}, "metrics": {"start": 5, "end": 6}
        }))
        .unwrap(),
    );
    let buffered = Span::deserialize(json!({
        "id": "buffered", "span_id": "buffered", "root_span_id": "buffered",
        "span_attributes": {"type": "llm"}, "metrics": {"start": 4, "end": 5}
    }))
    .unwrap();
    fixture.spans.push(buffered.clone());
    let mut stream = stream_from_sources(fixture.spans).unwrap();
    stream.push(import_span(buffered).unwrap()).unwrap();
    assert_eq!(stream.pending_ids(2), ["helper"]);
    assert_eq!(stream.pending_ids(3), ["helper", "other"]);
}

#[test]
fn task_dependencies_allow_non_task_prefetch() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/task-boundary-after-llm.json")).unwrap();
    let stream = stream_from_sources(fixture.spans).unwrap();
    assert_eq!(
        stream.pending_ids(4),
        ["request", "first", "retry", "answer"]
    );
}

import_fixture!(
    analysis_without_conversation,
    "fixtures/analysis-without-conversation.json"
);
import_fixture!(
    reasoning_without_answer,
    "fixtures/reasoning-without-answer.json"
);

#[test]
fn auxiliary_task_structure_does_not_change_the_conversation() {
    for fixture in [
        include_str!("fixtures/task-with-empty-child.json"),
        include_str!("fixtures/task-boundary-with-child.json"),
        include_str!("fixtures/task-parent-with-tool.json"),
        include_str!("fixtures/task-wrapper-with-task.json"),
    ] {
        for hint in [false, true] {
            let mut fixture: ImportFixture = serde_json::from_str(fixture).unwrap();
            let parent = fixture
                .spans
                .iter_mut()
                .find(|span| span.input.is_some())
                .unwrap();
            if hint && parent.other.contains_key("metadata") {
                continue;
            }
            if hint {
                parent.other.insert(
                    "metadata".into(),
                    crate::serde_json::json!({"turn_id": "turn"}),
                );
            }
            let parent_id = parent.other["span_id"].as_str().unwrap().to_string();
            for (kind, purpose) in [("task", None), ("score", None), ("task", Some("scorer"))] {
                let mut variant = fixture.clone();
                variant.spans.push(
                    Span::deserialize(json!({
                        "id": "auxiliary", "span_id": "auxiliary", "root_span_id": "root",
                        "span_parents": [parent_id],
                        "span_attributes": {"type": kind, "purpose": purpose},
                        "metrics": {"start": 2, "end": 3}
                    }))
                    .unwrap(),
                );
                check_fixture(&variant);
            }
        }
    }
}

#[test]
fn task_wrappers_preserve_conversations_and_worker_scopes() {
    for fixture in [
        include_str!("fixtures/responses-tool-cycle.json"),
        include_str!("fixtures/task-parent-with-tool.json"),
        include_str!("fixtures/task-wrapper-with-task.json"),
        include_str!("fixtures/compaction-and-resumed-parent.json"),
    ] {
        let mut fixture: ImportFixture = serde_json::from_str(fixture).unwrap();
        let mut wrappers = Vec::new();
        for (index, span) in fixture.spans.iter_mut().enumerate() {
            let id = format!("wrapper-{index}");
            let parents = span
                .other
                .insert("span_parents".into(), crate::serde_json::json!([id]));
            wrappers.push(
                Span::deserialize(json!({
                    "id": id, "span_id": id, "root_span_id": span.other["root_span_id"],
                    "span_parents": parents,
                    "span_attributes": {"type": "task"},
                    "metrics": span.other["metrics"]
                }))
                .unwrap(),
            );
        }
        fixture.spans.extend(wrappers);
        check_fixture(&fixture);
    }
}

#[test]
fn collector_view_borrows_the_snapshot_without_assembling_it() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/nested-worker-and-embedding.json")).unwrap();
    let mut stream = stream_from_sources(fixture.spans.clone()).unwrap();
    let mut collector = TrajectoryCollector::default();
    for source in fixture.spans.clone() {
        let span = import_span_with_options(source, fixture.import_options).unwrap();
        if stream.needs_payload(span.header.id.as_deref().unwrap()) {
            collect(&mut collector, stream.push(span).unwrap());
        }
    }
    collect(&mut collector, stream.finish().unwrap());
    let view = collector.view().unwrap();
    let mut sub_agents = 0;
    let mut pending: Vec<&TrajectoryView> = view.iter().collect();
    while let Some(trajectory) = pending.pop() {
        for turn in &trajectory.turns {
            assert!(turn.turn.work.is_empty());
            for step in &turn.work {
                if let Some(sub_agent) = &step.sub_agent {
                    sub_agents += 1;
                    pending.push(sub_agent);
                }
            }
        }
    }
    assert!(sub_agents > 0);
    assert_eq!(
        serde_json::to_value(
            view.iter()
                .map(TrajectoryView::to_trajectory)
                .collect::<Vec<_>>()
        )
        .unwrap(),
        serde_json::to_value(collector.snapshot().unwrap()).unwrap(),
    );
}

#[test]
fn reviewer_calls_do_not_split_turns_or_replace_the_final_response() {
    let sources: Vec<Span> =
        serde_json::from_str(include_str!("fixtures/reviewer-continuation.json")).unwrap();
    let mut stream = stream_from_sources(sources.clone()).unwrap();
    let mut collector = TrajectoryCollector::default();
    while let Some(id) = stream.pending_ids(1).first() {
        let source = sources
            .iter()
            .find(|source| source.other["id"].as_str() == Some(id.as_str()))
            .unwrap();
        collect(
            &mut collector,
            stream.push(import_span(source.clone()).unwrap()).unwrap(),
        );
    }
    collect(&mut collector, stream.finish().unwrap());
    let result = collector.snapshot().unwrap();
    assert_eq!(result[0].turns.len(), 2);
    let first = &result[0].turns[0];
    assert_eq!(first.request_id, "agent-call");
    assert_eq!(first.response_id.as_deref(), Some("agent-final"));
    assert!(
        serde_json::to_string(&first.response)
            .unwrap()
            .contains("First answer")
    );
    for id in ["review", "trailing-review"] {
        let step = first.work.iter().find(|step| step.id == id).unwrap();
        assert!(matches!(step.work, Work::LLMAnalysis(_)));
    }
    assert_eq!(
        result[0].turns[1].response_id.as_deref(),
        Some("second-final")
    );
}

#[test]
fn dialogue_skips_tool_and_worker_payloads_but_keeps_the_reply() {
    let mut fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/nested-worker-and-embedding.json")).unwrap();
    fixture.spans[0].other.insert(
        "metadata".into(),
        crate::serde_json::json!({"turn_id": "turn"}),
    );
    let spans = fixture
        .spans
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let headers = spans.iter().map(ImportedSpan::header_only).collect();
    let mut stream = TrajectoryStream::for_dialogue(headers, vec![], false).unwrap();
    assert_eq!(stream.pending_ids(10), ["root", "call", "final"]);
    let mut collector = TrajectoryCollector::default();
    for span in &spans {
        if stream.needs_payload(span.header.id.as_deref().unwrap()) {
            collect(&mut collector, stream.push(span.clone()).unwrap());
        }
    }
    collect(&mut collector, stream.finish().unwrap());
    let mut expected = assemble(&spans, &[], false).unwrap();
    for turn in &mut expected[0].turns {
        turn.work
            .retain(|step| !matches!(step.work, Work::ToolResult(_)));
    }
    assert_eq!(
        serde_json::to_value(collector.snapshot().unwrap()).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
}

#[test]
fn streaming_accepts_tool_bodies_after_headers() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/responses-tool-cycle.json")).unwrap();
    let tool = fixture
        .spans
        .iter()
        .find(|source| source.other["id"] == "tool")
        .unwrap();
    let mut stream = stream_from_sources(fixture.spans.clone()).unwrap();
    let events = stream.push(import_span(tool.clone()).unwrap());
    assert!(events.is_ok(), "Tool body was rejected: {events:?}");
}

#[test]
fn changed_end_time_is_rejected_without_consuming_events() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/responses-tool-cycle.json")).unwrap();
    let call = fixture
        .spans
        .iter()
        .find(|span| span.other["id"] == "call")
        .unwrap();
    for end in [None, Some(DateTime::from_timestamp(10, 0).unwrap())] {
        let mut stream = stream_from_sources(fixture.spans.clone()).unwrap();
        let mut collector = TrajectoryCollector::default();
        let tool = fixture
            .spans
            .iter()
            .find(|span| span.other["id"] == "tool")
            .unwrap();
        collect(
            &mut collector,
            stream.push(import_span(tool.clone()).unwrap()).unwrap(),
        );
        let mut changed = import_span(call.clone()).unwrap();
        changed.header.end = end;
        assert!(
            stream
                .push(changed)
                .unwrap_err()
                .contains("structure changed")
        );
        for span in &fixture.spans {
            if stream
                .pending_ids(fixture.spans.len())
                .contains(&span.other["id"].as_str().unwrap().to_string())
            {
                collect(
                    &mut collector,
                    stream.push(import_span(span.clone()).unwrap()).unwrap(),
                );
            }
        }
        collect(&mut collector, stream.finish().unwrap());
        let imported = fixture
            .spans
            .iter()
            .cloned()
            .map(import_span)
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            serde_json::to_value(collector.snapshot().unwrap()).unwrap(),
            serde_json::to_value(assemble(&imported, &[], false).unwrap()).unwrap(),
        );
    }
}

#[test]
fn task_outputs_preserve_tool_calls_errors_and_partial_text() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/non-final-task-output.json")).unwrap();
    let spans = fixture
        .spans
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let result = assemble(&spans, &[], false).unwrap();
    let turns = &result[0].turns;
    let Work::AgentResponse(response) = &turns[0].work[0].work else {
        panic!("Expected an agent response");
    };
    let Some(AssistantContent::Array(parts)) = &response.response else {
        panic!("Expected response content");
    };
    assert!(
        matches!(&parts[0], AssistantContentPart::ToolCall { tool_call_id, tool_name, .. }
        if tool_call_id == "lookup" && tool_name == "search")
    );
    assert_eq!(
        turns[1].work[0].error,
        Some(crate::serde_json::json!("Source unavailable"))
    );
    assert!(turns[2].response.as_ref().unwrap().end_time.is_none());
    assert!(turns[2].end_time.is_none());
}

#[test]
fn repeated_standalone_prompts_with_an_explicit_turn_stay_together() {
    let mut fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/repeated-standalone-prompts.json")).unwrap();
    for span in &mut fixture.spans {
        span.other.insert(
            "metadata".into(),
            crate::serde_json::json!({"turn_id": "turn"}),
        );
    }
    let spans = fixture
        .spans
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let result = assemble(&spans, &[], false).unwrap();
    assert_eq!(result[0].turns.len(), 1);
    assert_eq!(result[0].turns[0].response_id.as_deref(), Some("second"));
    assert_eq!(result[0].turns[0].work[0].id, "first");
}

#[test]
fn normalized_tool_spans_preserve_input_and_result() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/responses-tool-cycle.json")).unwrap();
    let spans = fixture
        .spans
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let trajectories = assemble(&spans, &[], false).unwrap();
    let turn = &trajectories[0].turns[0];
    assert_eq!(turn.response_id.as_deref(), Some("final"));
    let step = turn.work.iter().find(|step| step.id == "tool").unwrap();
    let Work::ToolResult(tool) = &step.work else {
        panic!("Expected a tool result, got {:?}", step.work);
    };
    let outputs: Vec<_> = tool
        .content
        .iter()
        .flatten()
        .filter_map(|part| match part {
            crate::universal::ToolContentPart::ToolResult(result) => {
                Some(serde_json::to_value(&result.output).unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        (serde_json::to_value(&tool.input).unwrap(), outputs),
        (json!({}), vec![json!("Result")]),
    );
}

#[test]
fn reviewer_work_preserves_request_and_response_messages() {
    let sources: Vec<Span> =
        serde_json::from_str(include_str!("fixtures/reviewer-continuation.json")).unwrap();
    let spans = sources
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let trajectories = assemble(&spans, &[], false).unwrap();
    let turn = &trajectories[0].turns[0];
    assert_eq!(turn.response_id.as_deref(), Some("agent-final"));
    for (id, request, response) in [
        ("review", "Review request", "Review result"),
        (
            "trailing-review",
            "Another review request",
            "Another review result",
        ),
    ] {
        let step = turn.work.iter().find(|step| step.id == id).unwrap();
        let Work::LLMAnalysis(analysis) = &step.work else {
            panic!("Expected analysis for {id}, got {:?}", step.work);
        };
        let messages = analysis.work.as_ref().expect("Missing reviewer messages");
        assert!(matches!(
            messages.first(),
            Some(Message::User { content: UserContent::String(text) }) if text == request
        ));
        assert!(matches!(
            messages.last(),
            Some(Message::Assistant { content: AssistantContent::Array(parts), .. })
                if matches!(parts.as_slice(), [AssistantContentPart::Text(text)] if text.text == response)
        ));
    }
}

#[test]
fn trajectory_preserves_reasoning_usage_in_work_and_final_response() {
    let rows: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/reasoning-token-usage.json")).unwrap();
    let result = import_rows(&rows);
    let turn = &result[0]["turns"][0];
    assert_eq!(turn["response_id"], "final");
    assert_eq!(
        (
            &turn["work"][0]["work"]["usage"],
            &turn["response"]["usage"],
        ),
        (
            &json!({
                "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                "prompt_cached_tokens": 80, "completion_reasoning_tokens": 15,
            }),
            &json!({
                "prompt_tokens": 120, "completion_tokens": 10, "total_tokens": 130,
                "prompt_cached_tokens": 100, "completion_reasoning_tokens": 6,
            }),
        ),
    );
}

#[test]
fn trajectory_preserves_cache_write_usage_by_ttl() {
    let rows: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/cache-write-token-usage.json")).unwrap();
    let result = import_rows(&rows);
    assert_eq!(
        result[0]["turns"][0]["response"]["usage"],
        json!({
            "prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110,
            "prompt_cached_tokens": 20, "prompt_cache_creation_tokens": 70,
            "prompt_cache_creation_5m_tokens": 30, "prompt_cache_creation_1h_tokens": 40,
        }),
    );
}

#[test]
fn unsupported_mixed_input_reports_failure_without_losing_healthy_spans() {
    let rows: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/unsupported-mixed-input.json")).unwrap();
    let imported = import_span(Span::deserialize(&rows[0]).unwrap()).unwrap();
    assert!(imported.input.is_empty());
    assert!(imported.output.is_empty());
    let result = import_rows(&rows);
    assert!(
        result[0]["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|turn| turn["response_id"] == "healthy")
    );
    let failures = result[0]["metadata"]["import_failures"]
        .as_array()
        .expect("Unsupported input was silently treated as a successful import");
    assert!(failures.iter().any(|failure| {
        failure["span_id"] == "unsupported"
            && failure["message"].as_str().is_some_and(|message| {
                message
                    == "Unsupported message item at index 0; Unsupported message item at index 1"
            })
    }));
}

#[test]
fn tool_output_without_a_call_id_stays_unpaired() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/chat-tool-cycle.json")).unwrap();
    let rows: Vec<Value> = fixture
        .spans
        .iter()
        .map(|span| serde_json::to_value(span).unwrap())
        .collect();
    let result = import_rows(&rows);
    let tool = result[0]["turns"][0]["work"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == "tool")
        .unwrap();
    assert_eq!(tool["work"]["input"], json!({}));
    assert_eq!(tool["work"]["output"], json!("Result"));
    assert!(tool["work"]["content"].is_null());
}

#[test]
fn premature_finish_preserves_pending_events() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/responses-tool-cycle.json")).unwrap();
    let spans: Vec<_> = fixture
        .spans
        .into_iter()
        .map(|span| import_span(span).unwrap())
        .collect();
    let mut stream =
        TrajectoryStream::new(spans.iter().map(ImportedSpan::header_only).collect(), false)
            .unwrap();
    let mut collector = TrajectoryCollector::default();
    while let Some(id) = stream.pending_ids(1).first() {
        assert_eq!(
            stream.finish().unwrap_err(),
            "Trajectory stream has unresolved spans"
        );
        let span = spans
            .iter()
            .find(|span| span.header.id.as_ref() == Some(id))
            .unwrap();
        collect(&mut collector, stream.push(span.clone()).unwrap());
    }
    collect(&mut collector, stream.finish().unwrap());
    assert!(collector.is_complete());
    assert_eq!(
        serde_json::to_value(collector.snapshot().unwrap()).unwrap(),
        serde_json::to_value(assemble(&spans, &[], false).unwrap()).unwrap(),
    );
}

#[test]
fn emits_request_before_next_payload_and_defers_final_response() {
    let question = json!({"role": "user", "content": "Find the answer"});
    let answer = json!({"role": "assistant", "content": "The answer is 42"});
    let sources = vec![
        span("first", 1, json!([question]), json!([answer])),
        span(
            "second",
            3,
            json!([question, answer, {"role":"user", "content":"Why?"}]),
            json!([{ "role":"assistant", "content":"Because." }]),
        ),
    ];
    let mut stream = stream_from_sources(sources.clone()).unwrap();
    let mut collector = TrajectoryCollector::default();
    collect(
        &mut collector,
        stream
            .push(import_span(sources[0].clone()).unwrap())
            .unwrap(),
    );
    let partial = collector.snapshot().unwrap();
    assert_eq!(partial[0].turns.len(), 1);
    assert_eq!(partial[0].turns[0].request_id, "first");
    assert!(partial[0].turns[0].response.is_none());
    assert!(!collector.is_complete());
    assert!(stream.finish().is_err());
    collect(
        &mut collector,
        stream
            .push(import_span(sources[1].clone()).unwrap())
            .unwrap(),
    );
    assert_eq!(
        collector.snapshot().unwrap()[0].turns[0]
            .response_id
            .as_deref(),
        Some("first")
    );
    collect(&mut collector, stream.finish().unwrap());
    assert!(collector.is_complete());
    let completed = collector.snapshot().unwrap();
    assert_eq!(completed[0].turns.len(), 2);
    assert_eq!(completed[0].turns[1].request_id, "second");
    assert_eq!(completed[0].turns[1].response_id.as_deref(), Some("second"));
    assert!(completed[0].turns.iter().all(|turn| turn.work.is_empty()));
    assert!(stream.finish().is_err());
    assert!(collector.push(TrajectoryEvent::Done).is_err());
}

#[test]
fn out_of_order_payloads_do_not_reorder_turns() {
    let sources = vec![
        span(
            "first",
            1,
            json!([{"role":"user","content":"First"}]),
            json!([]),
        ),
        span(
            "second",
            3,
            json!([{"role":"user","content":"Second"}]),
            json!([]),
        ),
    ];
    let mut stream = stream_from_sources(sources.clone()).unwrap();
    let mut collector = TrajectoryCollector::default();
    collect(
        &mut collector,
        stream
            .push(import_span(sources[1].clone()).unwrap())
            .unwrap(),
    );
    assert!(collector.snapshot().unwrap()[0].turns.is_empty());
    collect(
        &mut collector,
        stream
            .push(import_span(sources[0].clone()).unwrap())
            .unwrap(),
    );
    assert_eq!(collector.snapshot().unwrap()[0].turns.len(), 2);
    assert!(
        stream
            .push(import_span(sources[0].clone()).unwrap())
            .is_err()
    );
    collect(&mut collector, stream.finish().unwrap());
}

#[test]
fn malformed_timing_preserves_healthy_turns_and_reports_failure() {
    let healthy = span(
        "healthy",
        1,
        json!([{"role":"user","content":"Hello"}]),
        json!([]),
    );
    let mut broken = healthy.clone();
    broken
        .other
        .insert("id".into(), crate::serde_json::json!("broken"));
    broken
        .other
        .insert("metrics".into(), crate::serde_json::json!({}));
    let mut stream = stream_from_sources(vec![healthy.clone(), broken]).unwrap();
    let mut collector = TrajectoryCollector::default();
    collect(
        &mut collector,
        stream.push(import_span(healthy).unwrap()).unwrap(),
    );
    collect(&mut collector, stream.finish().unwrap());
    let result = collector.snapshot().unwrap();
    assert_eq!(result[0].turns.len(), 1);
    assert_eq!(
        result[0].metadata["import_failures"][0]["span_id"],
        "broken"
    );
}

#[test]
fn failed_payload_does_not_block_later_turns() {
    let mut broken = span("broken", 1, json!([]), json!([]));
    broken
        .other
        .insert("metadata".into(), crate::serde_json::json!({"model": {}}));
    let sources = vec![
        broken,
        span(
            "healthy",
            2,
            json!([{"role":"user", "content":"Hello"}]),
            json!([]),
        ),
    ];
    let mut stream = stream_from_sources(sources.clone()).unwrap();
    let mut collector = TrajectoryCollector::default();
    collect(
        &mut collector,
        stream
            .fail("broken", "Invalid payload".to_string())
            .unwrap(),
    );
    collect(
        &mut collector,
        stream
            .push(import_span(sources[1].clone()).unwrap())
            .unwrap(),
    );
    collect(&mut collector, stream.finish().unwrap());
    let result = collector.snapshot().unwrap();
    assert_eq!(result[0].turns.len(), 1);
    assert_eq!(result[0].turns[0].request_id, "healthy");
    assert_eq!(
        result[0].metadata["import_failures"],
        crate::serde_json::json!([
            {
                "span_id": "broken",
                "message": "Invalid metadata.model: invalid type: map, expected a string"
            },
            {"span_id": "broken", "message": "Invalid payload"}
        ])
    );
}

#[test]
fn interruption_in_later_request_marks_the_previous_turn() {
    let question = json!({"role": "user", "content": "Again"});
    let mut first = span("first", 1, json!([question]), json!([]));
    first.other.insert(
        "metadata".into(),
        crate::serde_json::json!({"turn_id": "one"}),
    );
    let mut tool = span("tool", 3, json!([]), json!([]));
    tool.other.insert(
        "span_attributes".into(),
        crate::serde_json::json!({"type": "tool"}),
    );
    tool.other.insert(
        "metadata".into(),
        crate::serde_json::json!({"turn_id": "two"}),
    );
    let mut request = span(
        "request",
        5,
        json!([{"role": "system", "content": "<turn_aborted>Interrupted</turn_aborted>"}, question]),
        json!([]),
    );
    request.other.insert(
        "metadata".into(),
        crate::serde_json::json!({"turn_id": "two"}),
    );
    let spans = vec![first, tool, request]
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let expected = assemble(&spans, &[], false).unwrap();
    assert_eq!(expected[0].turns.len(), 2);
    assert_eq!(expected[0].turns[0].interrupted, Some(true));
    assert_eq!(expected[0].turns[1].request_id, "request");
}

#[test]
fn compacted_history_does_not_reintroduce_old_user_requests() {
    let first = json!({"role": "user", "content": "First task"});
    let second = json!({"role": "user", "content": "Second task"});
    let third = json!({"role": "user", "content": "Third task"});
    let reply = json!([{"role": "assistant", "content": "Done"}]);
    let sources = vec![
        span("first", 1, json!([first]), reply.clone()),
        span("second", 3, json!([second]), reply.clone()),
        span("compacted", 5, json!([first, second]), json!([])),
        span("third", 7, json!([first, second, third]), reply),
    ];
    let spans = sources
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let result = assemble(&spans, &[], false).unwrap();
    assert_eq!(result[0].turns.len(), 3);
    assert_eq!(
        serde_json::to_value(&result[0].turns[2].request).unwrap(),
        json!([third])
    );
}

#[test]
fn repeated_requests_after_compaction_are_distinct_occurrences() {
    let question = json!({"role": "user", "content": "Again"});
    let sources = vec![
        span(
            "first",
            1,
            json!([question]),
            json!([{"role": "assistant", "content": "First answer"}]),
        ),
        span(
            "second",
            3,
            json!([question, question]),
            json!([{"role": "assistant", "content": "Second answer"}]),
        ),
    ];
    let spans = sources
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let result = assemble(&spans, &[], false).unwrap();
    assert_eq!(result[0].turns.len(), 2);
    assert_eq!(
        serde_json::to_value(&result[0].turns[1].request).unwrap(),
        json!([question])
    );
}

import_fixture!(
    resumed_call_does_not_pull_later_requests_before_their_work,
    "fixtures/overlapping-resumed-call.json"
);

#[test]
fn overlapping_calls_preserve_the_later_answer_unless_they_continue_it() {
    for explicit in [false, true] {
        for output in [
            json!([]),
            json!([{"role": "assistant", "content": "Older answer"}]),
        ] {
            let mut fixture: ImportFixture =
                serde_json::from_str(include_str!("fixtures/overlapping-resumed-call.json"))
                    .unwrap();
            fixture.spans[1].output = Some(crate::serde_json::Value::deserialize(output).unwrap());
            if explicit {
                for (span, turn) in fixture
                    .spans
                    .iter_mut()
                    .zip(["first", "first", "second", "third"])
                {
                    span.other.insert(
                        "metadata".into(),
                        crate::serde_json::json!({"turn_id": turn}),
                    );
                }
                fixture.turns[0].work_ids.push("resumed".into());
                fixture.turns[2].work_ids.clear();
                fixture.end_times = Some(
                    vec![10, 6, 8]
                        .into_iter()
                        .map(|time| DateTime::from_timestamp(time, 0))
                        .collect(),
                );
            }
            check_fixture(&fixture);
        }
    }
    let mut fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/overlapping-resumed-call.json")).unwrap();
    fixture.spans[1].input = Some(crate::serde_json::json!([
        {"role": "user", "content": "Third task"},
        {"role": "assistant", "content": "Done"}
    ]));
    fixture.spans[1].output =
        Some(crate::serde_json::json!([{"role": "assistant", "content": "Follow-up"}]));
    fixture.turns[2].work_ids = vec!["third".into()];
    fixture.turns[2].response_id = Some("resumed".into());
    fixture.turns[2].response_text = "Follow-up".into();
    check_fixture(&fixture);
}

import_fixture!(
    resumed_explicit_turn_owns_late_work,
    "fixtures/resumed-explicit-turn.json"
);

#[test]
fn resumed_calls_use_their_parent_tasks_turn_ids() {
    let mut fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/resumed-explicit-turn.json")).unwrap();
    let mut parents = Vec::new();
    for source in &mut fixture.spans {
        let id = source.other["id"].as_str().unwrap();
        let parent_id = match id {
            "resumed" | "resumed-again" => "parent-first".to_string(),
            "resumed-after-steering" => "parent-second".to_string(),
            _ => format!("parent-{id}"),
        };
        if let Some(turn) = fixture.turns.iter_mut().find(|turn| turn.request_id == id) {
            parents.push(
                Span::deserialize(json!({
                    "id": parent_id, "span_id": parent_id, "root_span_id": "root",
                    "span_attributes": {"type": "task"}, "metrics": source.other["metrics"],
                    "metadata": source.other["metadata"], "input": source.input,
                }))
                .unwrap(),
            );
            turn.request_id = parent_id.clone();
            let start = source.other["metrics"]["start"].as_f64().unwrap();
            source.other["metrics"]["start"] = crate::serde_json::json!(start + 0.1);
        }
        source.other.remove("metadata");
        source
            .other
            .insert("span_parents".into(), crate::serde_json::json!([parent_id]));
    }
    fixture.spans.extend(parents);
    check_fixture(&fixture);
}

#[test]
fn replayed_history_before_a_known_message_is_not_a_new_request() {
    let first = json!({"role": "user", "content": "First task with image"});
    let replay = json!({"role": "user", "content": "First task, image omitted"});
    let second = json!({"role": "user", "content": "Second task"});
    let third = json!({"role": "user", "content": "Third task"});
    let sources = vec![
        span("first", 1, json!([first]), json!([])),
        span("second", 3, json!([second]), json!([])),
        span("replay", 5, json!([replay, second]), json!([])),
        span("third", 7, json!([replay, second, third]), json!([])),
    ];
    let spans = sources
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let result = assemble(&spans, &[], false).unwrap();
    assert_eq!(result[0].turns.len(), 3);
    assert_eq!(result[0].turns[1].work.len(), 2);
    assert_eq!(
        serde_json::to_value(&result[0].turns[2].request).unwrap(),
        json!([third])
    );
}

#[test]
fn resumed_parent_turn_keeps_reformatted_replay_out_of_the_request() {
    let question = json!({"role": "user", "content": "First"});
    let second = json!({"role": "user", "content": "Second with image"});
    let replay = json!({"role": "user", "content": "Second with image omitted"});
    let mut first = span("first", 1, json!([question]), json!([]));
    first.other.insert(
        "metadata".into(),
        crate::serde_json::json!({"turn_id": "one"}),
    );
    let mut resumed = span("resumed", 3, json!([question, replay]), json!([]));
    resumed
        .other
        .insert("metadata".into(), first.other["metadata"].clone());
    resumed.other["metrics"]["end"] = crate::serde_json::json!(10.0);
    let mut next = span("second", 5, json!([second]), json!([]));
    next.other.insert(
        "metadata".into(),
        crate::serde_json::json!({"turn_id": "two"}),
    );
    let spans = vec![first, resumed, next]
        .into_iter()
        .map(import_span)
        .collect::<Result<Vec<_>>>()
        .unwrap();
    let result = assemble(&spans, &[], false).unwrap();
    assert_eq!(result[0].turns.len(), 2);
    assert_eq!(
        result[0].turns[0]
            .work
            .iter()
            .map(|step| step.id.as_str())
            .collect::<Vec<_>>(),
        vec!["first", "resumed"]
    );
    assert_eq!(
        result[0].turns[1]
            .work
            .iter()
            .map(|step| step.id.as_str())
            .collect::<Vec<_>>(),
        vec!["second"]
    );
    assert_eq!(
        serde_json::to_value(&result[0].turns[1].request).unwrap(),
        json!([second])
    );
}

fn trajectory_row(id: &str, start: i64, input: Value, output: Value) -> Value {
    serde_json::json!({
        "id": id, "span_id": id, "root_span_id": "root", "span_parents": ["root"],
        "metrics": { "start": start, "end": start + 1 },
        "span_attributes": { "type": "llm", "name": id },
        "input": input, "output": output,
    })
}

fn import_rows(rows: &[Value]) -> Value {
    let mut spans = Vec::new();
    let mut failures = Vec::new();
    for row in rows {
        match Span::deserialize(row)
            .map_err(|error| error.to_string())
            .and_then(import_span)
        {
            Ok(span) => spans.push(span),
            Err(error) => failures.push(ImportFailure {
                root_span_id: row["root_span_id"].as_str().unwrap().into(),
                span_id: row["id"].as_str().unwrap().into(),
                message: error,
            }),
        }
    }
    serde_json::to_value(assemble(&spans, &failures, false).unwrap()).unwrap()
}

#[test]
fn trajectory_preserves_interruption_markers_without_matching_user_quotes() {
    use serde_json::json;
    let user = json!({ "role": "user", "content": "Search" });
    let reply = json!({ "role": "assistant", "content": "Working" });
    for role in ["system", "developer", "user"] {
        let rows = [
            trajectory_row("first", 1, json!([user]), json!([reply])),
            trajectory_row(
                "second",
                3,
                json!([user, reply, {
                "role": role, "content": "<turn_aborted>Previous turn interrupted</turn_aborted>"
            }, { "role": "user", "content": "Try again" }]),
                json!(null),
            ),
        ];
        let result = import_rows(&rows);
        assert_eq!(
            result[0]["turns"][0]["interrupted"],
            if role == "user" {
                json!(null)
            } else {
                json!(true)
            }
        );
    }
}

#[test]
fn trajectory_direct_messages_override_inherited_session_turn_ids() {
    use serde_json::json;
    let first = json!({ "role": "user", "content": "Hello" });
    let second = json!({ "role": "user", "content": "Search" });
    let reply = json!({ "role": "assistant", "content": "Hello back" });
    let mut direct = trajectory_row("user", 1, json!([first]), json!(null));
    direct["span_attributes"]["type"] = json!("task");
    direct["metadata"] = json!({ "turn_id": "user" });
    let mut next = trajectory_row("next", 9, json!([second]), json!(null));
    next["span_attributes"]["type"] = json!("task");
    next["metadata"] = json!({ "turn_id": "next" });
    let mut greeting = trajectory_row("greeting", 3, json!([first]), json!([reply]));
    greeting["metrics"]["end"] = json!(10);
    let mut call = trajectory_row("call", 12, json!([first, reply, second]), json!([]));
    call["metadata"] = json!({ "turn_id": "session" });
    let rows = [
        json!({ "id": "root", "span_id": "root", "root_span_id": "root", "metrics": { "start": 0, "end": 30 }, "span_attributes": { "type": "task" }, "metadata": { "turn_id": "session" } }),
        direct,
        greeting,
        next,
        call,
    ];
    let result = import_rows(&rows);
    let turns = result[0]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["request_id"], "user");
    assert_eq!(turns[0]["response_id"], "greeting");
    assert_eq!(turns[1]["request_id"], "next");
    assert_eq!(turns[1]["work"][0]["id"], "call", "{result}");
}

#[test]
fn trajectory_does_not_promote_an_acknowledgement_before_a_tool_call() {
    use serde_json::json;
    let user = json!({ "role": "user", "content": "Search" });
    let reply = json!({ "role": "assistant", "content": "I'll check" });
    let rows = [
        trajectory_row("ack", 1, json!([user]), json!([reply])),
        trajectory_row(
            "call",
            3,
            json!([user, reply]),
            json!([{
                "role": "assistant", "tool_calls": [{ "id": "call", "type": "function", "function": { "name": "search", "arguments": "{}" } }]
            }]),
        ),
    ];
    let result = import_rows(&rows);
    assert!(result[0]["turns"][0].get("response_id").is_none());
    assert_eq!(result[0]["turns"][0]["work"].as_array().unwrap().len(), 2);
}

#[test]
fn trajectory_promotes_responses_api_final_output() {
    use serde_json::json;
    let messages = json!([{
        "type": "message", "role": "assistant", "status": "completed",
        "content": [{ "type": "output_text", "text": "Final answer", "annotations": [] }]
    }]);
    for output in [messages.clone(), json!({ "output": messages })] {
        let row = trajectory_row(
            "final",
            1,
            json!([{ "role": "user", "content": "Question" }]),
            output,
        );
        let result = import_rows(&[row]);
        assert_eq!(result[0]["turns"][0]["response_id"], "final");
        assert_eq!(
            result[0]["turns"][0]["response"]["response"][0]["text"],
            "Final answer"
        );
    }
}

#[test]
fn trajectory_keeps_payloads_and_valid_hints_when_metadata_is_malformed() {
    use serde_json::json;
    for metadata in [
        json!(true),
        json!({ "model": 7, "compaction": "invalid", "turn_id": "turn", "trajectory_role": "agent" }),
    ] {
        let mut row = trajectory_row(
            "valid",
            1,
            json!([{ "role": "user", "content": "Hello" }]),
            json!([{ "role": "assistant", "content": "Answer" }]),
        );
        row["metadata"] = metadata;
        let result = import_rows(&[row]);
        assert_eq!(result[0]["turns"][0]["response_id"], "valid");
        assert_eq!(
            result[0]["turns"][0]["response"]["response"][0]["text"],
            "Answer"
        );
        assert_eq!(
            result[0]["metadata"]["import_failures"][0]["span_id"],
            "valid"
        );
    }
    let mut wrapper = trajectory_row("wrapper", 1, json!(null), json!(null));
    wrapper["span_attributes"]["type"] = json!("task");
    wrapper["metadata"] = json!({ "model": {}, "compaction": true });
    let mut child = trajectory_row(
        "child",
        2,
        json!([]),
        json!([{ "role": "assistant", "content": "Summary" }]),
    );
    child["span_parents"] = json!(["wrapper"]);
    let result = import_rows(&[wrapper, child]);
    assert_eq!(result[0]["turns"][0]["compaction"]["id"], "wrapper");
    assert!(result[0]["turns"][0]["response_id"].is_null());
}

#[test]
fn trajectory_uses_created_when_start_is_missing_or_out_of_range() {
    use serde_json::json;
    for start in [Value::Null, json!(1e100)] {
        let mut row = trajectory_row(
            "valid",
            1,
            json!([{ "role": "user", "content": "Hello" }]),
            json!([]),
        );
        row["metrics"]["start"] = start;
        row["created"] = json!("2026-09-26T00:00:00Z");
        let result = import_rows(&[row]);
        assert_eq!(result[0]["turns"][0]["start_time"], "2026-09-26T00:00:00Z");
        assert!(result[0]["turns"][0]["end_time"].is_null());
        assert!(result[0]["metadata"]["import_failures"].is_null());
    }
}

#[test]
fn trajectory_isolates_parent_cycles() {
    use serde_json::json;
    let mut first = trajectory_row("first", 1, json!([]), json!([]));
    first["span_parents"] = json!(["second"]);
    let mut second = trajectory_row("second", 2, json!([]), json!([]));
    second["span_parents"] = json!(["first"]);
    let healthy = trajectory_row(
        "healthy",
        3,
        json!([{ "role": "user", "content": "Hello" }]),
        json!([]),
    );
    let result = import_rows(&[first, second, healthy]);
    assert_eq!(result[0]["turns"][0]["request_id"], "healthy");
    assert_eq!(
        result[0]["metadata"]["import_failures"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn trajectory_accepts_boolean_and_structured_compaction_metadata() {
    use serde_json::json;
    for (compaction, expected) in [
        (json!(true), json!({ "id": "wrapper" })),
        (json!(false), Value::Null),
        (json!({}), Value::Null),
        (
            json!({ "replaced_message_count": 12 }),
            json!({ "id": "wrapper", "replaced_message_count": 12 }),
        ),
        (Value::Null, Value::Null),
    ] {
        let mut child = trajectory_row(
            "child",
            2,
            json!([{ "role": "user", "content": "Summarize" }]),
            json!([{ "role": "assistant", "content": "Summary" }]),
        );
        child["span_parents"] = json!(["wrapper"]);
        let rows = [
            json!({ "id": "wrapper", "span_id": "wrapper", "root_span_id": "root", "metrics": { "start": 1, "end": 3 }, "span_attributes": { "type": "task", "name": "Context update" }, "metadata": { "compaction": compaction } }),
            child,
        ];
        let result = import_rows(&rows);
        let turns = result[0]["turns"].as_array().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["compaction"], expected);
        assert_eq!(turns[0]["response_id"].is_null(), !expected.is_null());
    }
}

#[test]
fn trajectory_separates_compaction_and_excludes_scorer_descendants() {
    use serde_json::json;
    let mut compact = trajectory_row(
        "compact",
        3,
        json!([{ "role": "user", "content": "Summarize" }]),
        json!([]),
    );
    compact["span_parents"] = json!(["compaction"]);
    let mut score = compact.clone();
    score["id"] = json!("score-child");
    score["span_id"] = json!("score-child");
    score["span_parents"] = json!(["score"]);
    let rows = [
        trajectory_row(
            "first",
            1,
            json!([{ "role": "user", "content": "Request" }]),
            json!([]),
        ),
        json!({ "id": "compaction", "span_id": "compaction", "root_span_id": "root", "span_parents": ["first"], "metrics": { "start": 2, "end": 4 }, "span_attributes": { "type": "task", "name": "compaction" } }),
        compact,
        json!({ "id": "score", "span_id": "score", "root_span_id": "root", "metrics": { "start": 2, "end": 4 }, "span_attributes": { "type": "score" } }),
        score,
    ];
    let result = import_rows(&rows);
    assert_eq!(result[0]["turns"].as_array().unwrap().len(), 2);
    assert_eq!(result[0]["turns"][1]["compaction"]["id"], "compaction");
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("score-child")
    );
}

#[test]
fn trajectory_keeps_retries_and_tool_continuations_in_one_turn() {
    use serde_json::json;
    let user = json!({ "role": "user", "content": "Look it up" });
    let call = json!({ "role": "assistant", "content": "Working", "tool_calls": [{
        "id": "call", "type": "function", "function": { "name": "lookup", "arguments": "{}" }
    }] });
    let mut rows = [
        trajectory_row("first", 1, json!([user]), json!([call])),
        trajectory_row(
            "retry",
            3,
            json!([user, {
                "role": "user", "content": "<external_braintrust.runtime>Updated context</external_braintrust.runtime>"
            }]),
            json!([call]),
        ),
        trajectory_row(
            "done",
            5,
            json!([user, call, {
                "role": "tool", "tool_call_id": "call", "content": "Found it"
            }]),
            json!([{ "role": "assistant", "content": "Here it is" }]),
        ),
    ];
    let result = import_rows(&rows);
    assert_eq!(result[0]["turns"].as_array().unwrap().len(), 1);
    assert_eq!(result[0]["turns"][0]["work"].as_array().unwrap().len(), 2);
    assert_eq!(result[0]["turns"][0]["response_id"], "done");

    rows[2]["metrics"]["end"] = Value::Null;
    let result = import_rows(&rows);
    let turn = &result[0]["turns"][0];
    assert_eq!(turn["response_id"], "done");
    assert!(turn["end_time"].is_null());
}

fn load_in_order(headers: Vec<ImportedSpan>, payloads: &[Span]) -> crate::serde_json::Value {
    let mut stream = TrajectoryStream::new(headers, false).unwrap();
    let mut collector = TrajectoryCollector::default();
    while let Some(id) = stream.pending_ids(1).first().cloned() {
        let source = payloads
            .iter()
            .find(|source| source.other["id"].as_str() == Some(id.as_str()))
            .unwrap();
        collect(
            &mut collector,
            stream.push(import_span(source.clone()).unwrap()).unwrap(),
        );
    }
    collect(&mut collector, stream.finish().unwrap());
    crate::serde_json::to_value(collector.snapshot().unwrap()).unwrap()
}

fn without_voice_metadata(mut source: Span) -> Span {
    if let Some(json::Value::Object(metadata)) = source.other.get_mut("metadata") {
        metadata.retain(|key, _| {
            !key.starts_with("audio.") && !key.starts_with("turn.") && !key.starts_with("contrib.")
        });
    }
    source
}

#[test]
fn voice_headers_missing_from_projection_build_as_chat() {
    let fixture: ImportFixture = serde_json::from_str(include_str!(
        "fixtures/voice-interruption-before-playback.json"
    ))
    .unwrap();
    let headers = |spans: &[Span]| -> Vec<ImportedSpan> {
        spans
            .iter()
            .map(|source| {
                let mut source = without_voice_metadata(source.clone());
                source.input = None;
                source.output = None;
                import_span(source).unwrap()
            })
            .collect()
    };
    let chat: Vec<_> = fixture
        .spans
        .iter()
        .cloned()
        .map(without_voice_metadata)
        .collect();
    assert_eq!(
        load_in_order(headers(&fixture.spans), &fixture.spans),
        load_in_order(headers(&chat), &chat),
    );
}

fn voice_span(id: &str, parent: &str, name: &str, start: i64, fields: [Value; 3]) -> Span {
    let [metadata, input, output] = fields;
    Span::deserialize(json!({
        "id": id, "span_id": id, "root_span_id": "root", "span_parents": [parent],
        "span_attributes": { "type": "task", "name": name },
        "metrics": { "start": start, "end": start + 1 },
        "metadata": metadata, "input": input, "output": output,
    }))
    .unwrap()
}

fn voice_sources() -> Vec<Span> {
    let hello = json!([{ "role": "user", "content": "Hello" }]);
    vec![
        Span::deserialize(json!({
            "id": "session", "span_id": "session", "root_span_id": "root",
            "span_attributes": { "type": "task", "name": "session" },
            "metrics": { "start": 0, "end": 20 },
            "metadata": {
                "audio.schema.version": "3.0.0",
                "audio.timeline": { "origin_unix_ms": 0 },
                "audio.sources": {}, "audio.segments": {},
            },
        }))
        .unwrap(),
        voice_span(
            "user",
            "session",
            "user_turn",
            1,
            [json!({ "turn.id": "user" }), hello.clone(), Value::Null],
        ),
        voice_span("stt", "user", "stt", 0, [Value::Null, Value::Null, hello]),
        voice_span(
            "agent",
            "session",
            "agent_turn",
            3,
            [
                json!({ "turn.id": "agent", "turn.reply_to": "user" }),
                Value::Null,
                Value::Null,
            ],
        ),
        voice_span(
            "speech",
            "agent",
            "agent_speech",
            4,
            [json!({ "turn.id": "agent" }), Value::Null, Value::Null],
        ),
        voice_span(
            "trailing",
            "session",
            "user_turn",
            6,
            [
                json!({ "turn.id": "trailing" }),
                json!({ "dtmf": "1" }),
                Value::Null,
            ],
        ),
    ]
}

fn load_voice(headers: &[Span], payloads: &[Span]) -> Result<crate::serde_json::Value> {
    let options = ImportOptions {
        preserve_unsupported: true,
    };
    let headers = headers
        .iter()
        .map(|source| {
            let mut source = source.clone();
            source.input = None;
            source.output = None;
            import_span_with_options(source, options)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut stream = TrajectoryStream::new(headers, false)?;
    let mut collector = TrajectoryCollector::default();
    while let Some(id) = stream.pending_ids(1).first().cloned() {
        let source = payloads
            .iter()
            .find(|source| source.other["id"].as_str() == Some(id.as_str()))
            .unwrap();
        collect(
            &mut collector,
            stream.push(import_span_with_options(source.clone(), options)?)?,
        );
    }
    collect(&mut collector, stream.finish()?);
    Ok(crate::serde_json::to_value(collector.snapshot()?).unwrap())
}

#[test]
fn pipecat_realtime_late_transcripts() {
    let spans: Vec<Span> = serde_json::from_str(include_str!(
        "fixtures/pipecat-realtime-late-transcripts.json"
    ))
    .unwrap();
    let result = load_voice(&spans, &spans).unwrap();
    let turns = result[0]["turns"].as_array().unwrap();
    let callers: Vec<_> = turns
        .iter()
        .filter(|turn| turn["request"][0]["role"] == "user")
        .collect();
    assert_eq!(callers.len(), 2);
    let messages = [
        "Hi, I just got a pet goldfish. Can you suggest a fun name for it?",
        "I love that. How often should I feed it?",
    ];
    let users = spans
        .iter()
        .filter(|span| span.other["span_attributes"]["name"] == "user_turn");
    for ((turn, message), user) in callers.into_iter().zip(messages).zip(users) {
        assert_eq!(turn["request_id"], user.other["id"]);
        assert_eq!(turn["request"][0]["content"], message);
        let end = import_span(user.clone()).unwrap().header.end.unwrap();
        assert_eq!(turn["end_time"], json::json!(end));
    }
}

#[test]
fn linked_transcripts_follow_speech_ownership() {
    let mut spans = voice_sources();
    spans.truncate(2);
    spans[1].input = None;
    spans.push(voice_span(
        "speech",
        "session",
        "user_speech",
        1,
        [json!({"turn.id": "user"}), Value::Null, Value::Null],
    ));
    spans.push(voice_span(
        "receipt",
        "session",
        "transcript_received",
        5,
        [
            json!({"links": [{
                "attributes": {"braintrust.relationship.type": "transcribes"},
                "context": {"traceId": "root", "spanId": "speech"}
            }]}),
            Value::Null,
            json!([{"role": "user", "content": "Hello"}]),
        ],
    ));
    let check = |spans: &[Span]| {
        let result = load_voice(spans, spans).unwrap();
        let turn = &result[0]["turns"][0];
        assert_eq!(turn["request_id"], "user");
        assert_eq!(turn["request"][0]["content"], "Hello");
    };
    check(&spans);

    let mut headers = spans.clone();
    headers[3].other["metadata"]["links"] = spans[3].other["metadata"]["links"][0].clone();
    let result = load_voice(&headers, &spans).unwrap();
    assert_eq!(result[0]["turns"][0]["request"][0]["content"], "Hello");

    let mut ambiguous = spans.clone();
    let mut other = spans[3].other["metadata"]["links"][0].clone();
    other["context"]["spanId"] = json::json!("different");
    ambiguous[3].other["metadata"]["links"]
        .as_array_mut()
        .unwrap()
        .push(other);
    let result = load_voice(&ambiguous, &ambiguous).unwrap();
    assert!(result[0]["turns"].as_array().unwrap().is_empty());
    assert!(
        result[0]["metadata"]["import_failures"][0]["message"]
            .as_str()
            .unwrap()
            .contains("transcribes")
    );

    spans[2].other.remove("metadata");
    spans[2].other["span_parents"] = json::json!(["wrapper"]);
    spans.push(voice_span(
        "wrapper",
        "user",
        "task",
        1,
        [Value::Null, Value::Null, Value::Null],
    ));
    check(&spans);

    spans.pop();
    spans[2].other["span_parents"] = json::json!(["session"]);
    spans.remove(1);
    // A transcript cannot create a user turn where none was recorded.
    let result = load_voice(&spans, &spans).unwrap();
    assert_eq!(result[0]["turns"][0]["request"], json::json!([]));

    spans[2].other["metadata"]["links"][0]["context"] = json::json!({});
    let result = load_voice(&spans, &spans).unwrap();
    assert!(
        result[0]["metadata"]["import_failures"][0]["message"]
            .as_str()
            .unwrap()
            .contains("transcribes")
    );
}

#[test]
fn merged_reply_keeps_distinct_speech_and_skips_duplicates() {
    let mut spans = voice_sources();
    spans.truncate(5);
    spans[4].output = Some(json::json!([{"role":"assistant","content":"Hello"}]));
    spans.push(voice_span(
        "late",
        "session",
        "transcript_received",
        5,
        [
            json!({"turn.id":"user"}),
            Value::Null,
            json!([{"role":"user","content":"Hi"}]),
        ],
    ));
    spans.push(voice_span(
        "continued",
        "session",
        "agent_turn",
        5,
        [
            json!({"turn.id":"continued","turn.reply_to":"user"}),
            Value::Null,
            Value::Null,
        ],
    ));
    spans.push(voice_span(
        "more",
        "continued",
        "agent_speech",
        6,
        [
            Value::Null,
            Value::Null,
            json!([{"role":"assistant","content":"there"}]),
        ],
    ));
    let result = load_voice(&spans, &spans).unwrap();
    assert_eq!(
        result[0]["turns"][0]["response"]["response"][0]["text"],
        "Hello there"
    );

    // A duplicate in the last original turn must not hide the earlier fragment.
    spans.push(voice_span(
        "duplicate",
        "continued",
        "transcript_received",
        7,
        [
            Value::Null,
            Value::Null,
            json!([{"role":"assistant","content":"there"}]),
        ],
    ));
    let result = load_voice(&spans, &spans).unwrap();
    let turn = &result[0]["turns"][0];
    assert_eq!(turn["response"]["response"][0]["text"], "Hello there");
    assert_eq!(turn["response_id"], "more");

    // Different transcripts stay visible without folding both playbacks into the answer.
    spans[8].output = Some(json::json!([{"role":"assistant","content":"there."}]));
    spans[8].other["metrics"] = json::json!({"start": 8, "end": 9});
    spans.push(voice_span(
        "first-receipt",
        "agent",
        "transcript_received",
        7,
        [
            Value::Null,
            Value::Null,
            json!([{"role":"assistant","content":"Hello,"}]),
        ],
    ));
    let result = load_voice(&spans, &spans).unwrap();
    let turn = &result[0]["turns"][0];
    assert_eq!(turn["response"]["response"][0]["text"], "Hello, there.");
    assert_eq!(turn["work"][1]["id"], "speech");
    assert_eq!(turn["work"][2]["id"], "more");
}

#[test]
fn prefer_agent_turns_only_in_the_same_simulated_call() {
    let mut spans = voice_sources();
    spans.truncate(5);
    spans[0]
        .other
        .insert("span_parents".into(), json::json!(["wrapper"]));
    spans[4].output = Some(json::json!([{"role":"assistant","content":"Welcome"}]));
    let empty = || [Value::Null, Value::Null, Value::Null];
    spans.extend([
        voice_span("call", "root", "Conversation", 0, empty()),
        voice_span("wrapper", "call", "LiveKit agent", 0, empty()),
        voice_span(
            "sim",
            "call",
            "session",
            0,
            [
                json!({"audio.schema.version":"3.0.0", "audio.timeline":{"origin_unix_ms":0}}),
                Value::Null,
                Value::Null,
            ],
        ),
        voice_span(
            "caller",
            "sim",
            "user_turn",
            1,
            [
                json!({"turn.id":"caller"}),
                json!([{"role":"user","content":"Hello!"}]),
                Value::Null,
            ],
        ),
        voice_span(
            "mic",
            "caller",
            "user_speech",
            1,
            [
                json!({"audio.source_id":"simulated-user"}),
                Value::Null,
                Value::Null,
            ],
        ),
        voice_span("reply", "sim", "agent_turn", 3, empty()),
        voice_span(
            "heard",
            "reply",
            "agent_speech",
            4,
            [
                Value::Null,
                Value::Null,
                json!([{"role":"assistant","content":"Welcome!"}]),
            ],
        ),
    ]);

    let result = load_voice(&spans, &spans).unwrap();
    let turns = result[0]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["request_id"], "user");
    assert_eq!(turns[0]["response_id"], "speech");
    assert_eq!(turns[0]["work"][0]["id"], "stt");
    assert_eq!(result[0]["recordings"].as_array().unwrap().len(), 2);

    // Neither an empty agent session nor an agent in another call replaces the simulator.
    let mut empty_agent = spans.clone();
    empty_agent.drain(1..5);
    spans[0]
        .other
        .insert("span_parents".into(), json::json!(["root"]));
    for sources in [empty_agent, spans] {
        let result = load_voice(&sources, &sources).unwrap();
        let turns = result[0]["turns"].as_array().unwrap();
        assert!(turns.iter().any(|turn| turn["request_id"] == "caller"));
        assert!(turns.iter().any(|turn| turn["response_id"] == "heard"));
    }
}

#[test]
fn transcript_cannot_claim_another_sessions_turn() {
    let mut spans = voice_sources();
    spans.push(voice_span(
        "other",
        "root",
        "session",
        0,
        [
            json!({"audio.schema.version": "3.2.0", "audio.timeline": {"origin_unix_ms": 0}}),
            Value::Null,
            Value::Null,
        ],
    ));
    spans.push(voice_span(
        "late",
        "other",
        "transcript_received",
        2,
        [
            json!({"turn.id": "user"}),
            Value::Null,
            json!([{"role": "user", "content": "Wrong call"}]),
        ],
    ));
    let result = load_voice(&spans, &spans).unwrap();
    assert_eq!(
        result[0]["metadata"]["import_failures"][0]["message"],
        "Unresolved turn.id user"
    );
}

#[test]
fn voice_turn_input_beats_its_transcripts() {
    let mut sources = voice_sources();
    for (id, start, text) in [("heard-1", 1, "Hel"), ("heard-2", 2, "lo")] {
        sources.push(voice_span(
            id,
            "user",
            "transcript_received",
            start,
            [
                json!({ "turn.id": "user" }),
                Value::Null,
                json!([{ "role": "user", "content": text }]),
            ],
        ));
    }
    let result = load_voice(&sources, &sources).unwrap();
    assert_eq!(result[0]["turns"][0]["request"][0]["content"], "Hello");

    sources[1].input = None;
    sources.pop();
    let result = load_voice(&sources, &sources).unwrap();
    assert_eq!(result[0]["turns"][0]["request"][0]["content"], "Hel");
}

#[test]
fn voice_unowned_tools() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/voice-unowned-tools.json")).unwrap();
    let result = load_voice(&fixture.spans, &fixture.spans).unwrap();
    let turns = result[0]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["response"]["response"][0]["text"], "Hello");
    assert_eq!(turns[0]["work"], json::json!([]));
    assert!(result[0]["metadata"]["import_warnings"].is_null());
    assert_eq!(
        result[0]["metadata"]["import_failures"],
        json::json!(fixture.import_failures)
    );
}

#[test]
fn voice_turns_keep_inherited_steps_unsupported_input_and_silent_speech() {
    let sources = voice_sources();
    let result = load_voice(&sources, &sources).unwrap();
    assert!(result[0]["metadata"]["import_failures"].is_null());
    let turns = result[0]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["work"][0]["id"], "stt");
    assert_eq!(turns[0]["work"][0]["work"]["output"], "Hello");
    assert!(turns[0]["work"][0]["start_time"].as_str() < turns[0]["start_time"].as_str());
    assert!(turns[0]["response"].is_null());
    assert!(turns[0]["response_id"].is_null());
    assert_eq!(turns[1]["request_id"], "trailing");
    assert_eq!(
        turns[1]["opaque_request"][0]["value"],
        json::json!({ "dtmf": "1" })
    );
}

#[test]
fn voice_failed_final_speech_is_work() {
    let mut sources = voice_sources();
    sources[4]
        .other
        .insert("error".to_string(), json::json!("TTS failed"));
    sources[4].output = Some(json::json!([{ "role": "assistant", "content": "Sorry" }]));
    let result = load_voice(&sources, &sources).unwrap();
    let turn = &result[0]["turns"][0];
    assert!(turn["response"].is_null());
    assert_eq!(turn["work"][1]["id"], "speech");
    assert_eq!(turn["work"][1]["error"], "TTS failed");
}

#[test]
fn voice_recordings_keep_and_report_unknown_segment_states() {
    let mut sources = voice_sources();
    sources[0].other["metadata"]["audio.segments"] =
        json::json!({ "part-0": { "state": "failed", "start_offset_ms": 0 } });
    let result = load_voice(&sources, &sources).unwrap();
    assert_eq!(result[0]["recordings"][0]["segments"][0]["state"], "failed");
    assert!(
        result[0]["metadata"]["import_failures"][0]["message"]
            .as_str()
            .unwrap()
            .contains("Audio segment part-0 has an unknown state")
    );
}

#[test]
fn voice_planning_stays_inside_the_session() {
    let mut sources = voice_sources();
    sources[0]
        .other
        .insert("span_parents".to_string(), json::json!(["job"]));
    sources.push(voice_span(
        "job",
        "",
        "job",
        0,
        [Value::Null, Value::Null, Value::Null],
    ));
    sources.last_mut().unwrap().other["span_parents"] = json::json!([]);
    let mut llm = span(
        "llm",
        30,
        json!([{ "role": "user", "content": "Summarize the call" }]),
        json!([{ "role": "assistant", "content": "Done" }]),
    );
    llm.other["span_parents"] = json::json!(["job"]);
    sources.push(llm);
    let result = load_voice(&sources, &sources).unwrap();
    assert!(result[0]["metadata"]["import_failures"].is_null());
    let turns = result[0]["turns"].as_array().unwrap();
    assert!(turns.iter().any(|turn| turn["request_id"] == "user"));
    assert!(turns.iter().any(|turn| turn["response_id"] == "llm"));

    sources[0].other["metadata"]["audio.schema.version"] = json::json!("4.0.0");
    let result = load_voice(&sources, &sources).unwrap();
    let turns = result[0]["turns"].as_array().unwrap();
    assert!(turns.iter().all(|turn| turn["request_id"] != "user"));
    assert!(turns.iter().any(|turn| turn["response_id"] == "llm"));
}

#[test]
fn voice_payloads_must_match_their_root_headers() {
    let mut sources = voice_sources();
    sources[0].other["metadata"]["audio.schema.version"] = json::json!(3);
    let result = load_voice(&sources, &sources).unwrap();
    assert!(
        result[0]["metadata"]["import_failures"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("Invalid metadata.audio.schema.version")
    );

    let mut payloads = voice_sources();
    payloads[2].other["metadata"] = json::json!({ "turn.id": "agent" });
    assert_eq!(
        load_voice(&voice_sources(), &payloads).unwrap_err(),
        "Trajectory structure changed for span stt"
    );
}

#[test]
fn livekit_agent_transcript_does_not_repeat_played_speech() {
    let spans: Vec<Span> =
        serde_json::from_str(include_str!("fixtures/livekit-agent-transcript.json")).unwrap();
    let result = load_voice(&spans, &spans).unwrap();
    let turns = result[0]["turns"].as_array().unwrap();
    let replies: Vec<_> = turns
        .iter()
        .filter(|turn| turn["response_id"].is_string())
        .collect();
    let playback: Vec<_> = spans
        .iter()
        .filter(|span| span.other["span_attributes"]["name"] == "agent_speech")
        .collect();
    assert_eq!(replies.len(), 6);
    assert_eq!(playback.len(), replies.len());
    for (turn, speech) in replies.into_iter().zip(playback) {
        assert_eq!(turn["response_id"], speech.other["id"]);
        assert_eq!(
            turn["response"]["response"][0]["text"],
            speech.output.as_ref().unwrap()[0]["content"]
        );
    }
    let work: Vec<_> = turns
        .iter()
        .flat_map(|turn| turn["work"].as_array().unwrap())
        .collect();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0]["name"], "lookup_order");
}

#[test]
fn only_one_identical_agent_pair_is_redundant() {
    let mut spans = voice_sources();
    spans.truncate(5);
    let message = json!([{"role":"assistant","content":"Hello"}]);
    spans[4].output = Some(json::json!(message));
    spans.push(voice_span(
        "receipt",
        "agent",
        "transcript_received",
        5,
        [Value::Null, Value::Null, message.clone()],
    ));
    let result = load_voice(&spans, &spans).unwrap();
    let turn = &result[0]["turns"][0];
    assert_eq!(turn["response_id"], "speech");
    assert_eq!(turn["work"].as_array().unwrap().len(), 1);

    let mut repeated = spans.clone();
    repeated.push(voice_span(
        "earlier",
        "agent",
        "transcript_received",
        3,
        [Value::Null, Value::Null, message],
    ));
    let result = load_voice(&repeated, &repeated).unwrap();
    let turn = &result[0]["turns"][0];
    assert_eq!(turn["response_id"], "receipt");
    assert_eq!(turn["work"][1]["id"], "earlier");
    assert_eq!(turn["work"][2]["id"], "speech");

    let mut failed = spans.clone();
    failed[4]
        .other
        .insert("error".into(), json::json!("Failed"));
    let result = load_voice(&failed, &failed).unwrap();
    assert_eq!(result[0]["turns"][0]["work"][1]["error"], "Failed");

    spans[5].output = Some(json::json!([{"role":"assistant","content":"Wait."}]));
    let result = load_voice(&spans, &spans).unwrap();
    let turn = &result[0]["turns"][0];
    assert_eq!(turn["work"][1]["id"], "speech");
    assert_eq!(turn["response"]["response"][0]["text"], "Wait.");
}

#[test]
fn voice_realtime_keeps_generated_work_separate_from_played_speech() {
    let fixture: ImportFixture =
        serde_json::from_str(include_str!("fixtures/voice-realtime.json")).unwrap();
    check_fixture(&fixture);
    check_fixture_variants(&fixture);
    let mut structural = fixture.clone();
    for span in &mut structural.spans {
        if let Some(metadata) = span
            .other
            .get_mut("metadata")
            .and_then(|value| value.as_object_mut())
        {
            metadata.remove("turn.id");
        }
    }
    check_fixture(&structural);
    check_fixture_variants(&structural);
    let trajectories = run_fixture(&fixture, 1, false, &[]);
    for step in trajectories[0].turns.iter().flat_map(|turn| &turn.work) {
        if step.span_type == "llm" {
            assert!(matches!(step.work, Work::LLMAnalysis(_)));
        }
    }
    let result = crate::serde_json::to_value(&trajectories).unwrap();
    let work = &result[0]["turns"][2]["work"];
    assert_eq!(
        work[2]["work"]["work"][0]["content"],
        "Your order 1042 is in transit and will be delivered on Friday."
    );
    assert_eq!(work[2]["work"]["model"], "gpt-realtime");
    assert_eq!(result[0]["turns"][2]["model"], "gpt-realtime");
    assert_eq!(work[2]["work"]["usage"]["total_tokens"], 307);
    assert_eq!(work[1]["work"]["type"], "tool_result");
    assert_eq!(work[1]["work"]["input"]["order_id"], "1042");
    assert_eq!(work[1]["work"]["output"]["status"], "in_transit");
    assert_eq!(
        work[0]["work"]["work"][0]["content"][0]["tool_call_id"],
        "call_QoHy5Zh7T40Q0G9V"
    );
    assert_eq!(result[0]["recordings"].as_array().unwrap().len(), 1);
}

#[test]
fn voice_headers_accept_duplicate_interrupted_keys() {
    let mut fixture: ImportFixture = serde_json::from_str(include_str!(
        "fixtures/pipecat-interruption-during-playback.json"
    ))
    .unwrap();
    let expected = serde_json::to_value(run_fixture(&fixture, 16, false, &[])).unwrap();
    for span in &mut fixture.spans {
        let metadata = span
            .other
            .entry("metadata")
            .or_insert_with(|| crate::serde_json::json!({}))
            .as_object_mut()
            .unwrap();
        if let Some(interrupted) = metadata.get("contrib.pipecat.interrupted").cloned() {
            metadata.insert("interrupted".to_string(), interrupted);
        }
        for field in crate::processing::import::TRAJECTORY_METADATA_FIELDS {
            metadata
                .entry(*field)
                .or_insert(crate::serde_json::Value::Null);
        }
    }
    assert_eq!(
        serde_json::to_value(run_fixture(&fixture, 16, false, &[])).unwrap(),
        expected
    );
}
