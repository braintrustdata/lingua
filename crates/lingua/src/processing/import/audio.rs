//! Voice metadata in audio trace schema v3. The `audio.*` maps come from payloads because
//! Brainstore headers can't carry maps of objects. Parse errors stay out of the span's
//! errors because only voice traces report them.

use super::span::metadata_field;
use crate::serde_json as json;
use crate::universal::trajectory::{
    AttachmentReference, AudioSource, Channel, Recording, RecordingSegment, SegmentState,
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::num::NonZeroU32;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VoiceContext {
    /// Kept even when invalid, because any version marks the span as a voice session.
    pub schema_version: Option<Result<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    pub turn_id: Option<String>,
    pub reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcribes: Option<LinkContext>,
    pub interrupted: Option<bool>,
    pub delegation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VoicePayload {
    pub recording: Option<Recording>,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Deserialize)]
struct AudioSourceEntry {
    label: Option<String>,
}

#[derive(Deserialize)]
struct SegmentEntry {
    state: SegmentState,
    start_offset_ms: u64,
    duration_ms: Option<u64>,
    sample_rate_hz: Option<json::Value>,
    attachment: Option<AttachmentEntry>,
    mime_type: Option<String>,
    #[serde(default)]
    channels: BTreeMap<String, ChannelEntry>,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct AttachmentEntry {
    #[serde(rename = "ref")]
    reference: String,
}

#[derive(Deserialize)]
struct ChannelEntry {
    sources: Vec<String>,
}

#[derive(Default, Deserialize)]
struct Metadata {
    links: Option<json::Value>,
    #[serde(rename = "audio.schema.version")]
    schema_version: Option<json::Value>,
    #[serde(rename = "audio.source_id")]
    source_id: Option<json::Value>,
    #[serde(rename = "turn.id")]
    turn_id: Option<json::Value>,
    #[serde(rename = "turn.reply_to")]
    reply_to: Option<json::Value>,
    #[serde(rename = "contrib.pipecat.live.delegation_id")]
    delegation_id: Option<json::Value>,
    #[serde(rename = "audio.timeline")]
    timeline: Option<json::Value>,
    #[serde(rename = "audio.sources")]
    sources: Option<json::Value>,
    #[serde(rename = "audio.segments")]
    segments: Option<json::Value>,
    interrupted: Option<json::Value>,
    #[serde(rename = "contrib.livekit.interrupted")]
    livekit_interrupted: Option<json::Value>,
    #[serde(rename = "contrib.pipecat.interrupted")]
    pipecat_interrupted: Option<json::Value>,
}

#[derive(Deserialize)]
struct SpanLink {
    attributes: LinkAttributes,
    #[serde(default)]
    context: json::Value,
}

#[derive(Deserialize)]
struct LinkAttributes {
    #[serde(rename = "braintrust.relationship.type")]
    relationship: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkContext {
    pub trace_id: String,
    pub span_id: String,
}

#[derive(Deserialize)]
struct Timeline {
    origin_unix_ms: f64,
}

pub(super) fn parse(
    span_id: Option<&str>,
    input: Option<&json::Value>,
    metadata: Option<&json::Value>,
) -> (VoiceContext, VoicePayload) {
    let mut header_errors = Vec::new();
    let mut errors = Vec::new();
    let metadata = match metadata.map(Metadata::deserialize).transpose() {
        Ok(metadata) => metadata.unwrap_or_default(),
        Err(error) => {
            errors.push(format!("Invalid voice metadata: {error}"));
            Metadata::default()
        }
    };
    let transcribes = metadata.links.and_then(|links| {
        let mut targets = links
            .as_array()
            .map_or(std::slice::from_ref(&links), Vec::as_slice)
            .iter()
            .filter_map(|value| SpanLink::deserialize(value).ok())
            .filter(|link| link.attributes.relationship == "transcribes");
        let target = targets.next()?;
        if targets.next().is_some() {
            header_errors.push("Multiple transcribes links".to_string());
            return None;
        }
        metadata_field(
            Some(target.context),
            "links.transcribes.context",
            &mut header_errors,
        )
    });
    let header = VoiceContext {
        transcribes,
        schema_version: metadata.schema_version.map(|value| {
            String::deserialize(value)
                .map_err(|error| format!("Invalid metadata.audio.schema.version: {error}"))
        }),
        source_id: metadata_field(metadata.source_id, "audio.source_id", &mut header_errors),
        turn_id: metadata_field(metadata.turn_id, "turn.id", &mut header_errors),
        reply_to: metadata_field(metadata.reply_to, "turn.reply_to", &mut header_errors),
        interrupted: metadata_field(
            metadata
                .interrupted
                .or(metadata.livekit_interrupted)
                .or(metadata.pipecat_interrupted),
            "interrupted",
            &mut header_errors,
        ),
        delegation_id: metadata_field(
            metadata.delegation_id,
            "contrib.pipecat.live.delegation_id",
            &mut header_errors,
        ),
        errors: header_errors,
    };
    let recording = match (span_id, &header.schema_version) {
        (Some(span_id), Some(_)) => recording(
            span_id,
            metadata.timeline,
            metadata.sources,
            metadata.segments,
            input,
            &mut errors,
        ),
        _ => None,
    };
    let payload = VoicePayload { recording, errors };
    (header, payload)
}

fn recording(
    span_id: &str,
    timeline: Option<json::Value>,
    sources: Option<json::Value>,
    segments: Option<json::Value>,
    input: Option<&json::Value>,
    errors: &mut Vec<String>,
) -> Option<Recording> {
    let origin = metadata_field::<Timeline>(timeline, "audio.timeline", errors)
        .map(|timeline| timeline.origin_unix_ms)
        .filter(|ms| ms.is_finite())
        .and_then(|ms| DateTime::from_timestamp_micros((ms * 1000.0).round() as i64));
    if origin.is_none() {
        errors.push("Voice session has no valid audio.timeline.origin_unix_ms".to_string());
    }
    let sources: BTreeMap<String, AudioSourceEntry> =
        metadata_field(sources, "audio.sources", errors).unwrap_or_default();
    let entries: BTreeMap<String, SegmentEntry> =
        metadata_field(segments, "audio.segments", errors).unwrap_or_default();
    let mut segments = Vec::new();
    for (id, entry) in entries {
        let mut channels = Vec::new();
        for (index, channel) in entry.channels {
            let Ok(index) = index.parse() else {
                errors.push(format!(
                    "Invalid channel index {index} in audio segment {id}"
                ));
                continue;
            };
            for source in &channel.sources {
                if !sources.contains_key(source) {
                    errors.push(format!("Unknown audio source {source} in segment {id}"));
                }
            }
            channels.push(Channel {
                index,
                sources: channel.sources,
            });
        }
        channels.sort_by_key(|channel| channel.index);
        let state = entry.state;
        if let SegmentState::Unknown(value) = &state {
            errors.push(format!("Audio segment {id} has an unknown state: {value}"));
        }
        if state == SegmentState::Ready && entry.attachment.is_none() {
            errors.push(format!("Ready audio segment {id} has no attachment"));
        }
        let attachment = entry
            .attachment
            .and_then(|attachment| input?.pointer(attachment.reference.strip_prefix("/input")?))
            .and_then(|target| AttachmentReference::deserialize(target).ok());
        let sample_rate_hz = entry.sample_rate_hz.and_then(|value| {
            let rate = value
                .as_u64()
                .and_then(|rate| u32::try_from(rate).ok())
                .and_then(NonZeroU32::new);
            if rate.is_none() {
                errors.push(format!(
                    "Audio segment {id} has an invalid sample_rate_hz: {value}"
                ));
            }
            rate
        });
        segments.push(RecordingSegment {
            id,
            state,
            start_offset_ms: entry.start_offset_ms,
            duration_ms: entry.duration_ms,
            sample_rate_hz,
            attachment,
            mime_type: entry.mime_type,
            channels,
            reason: entry.reason,
        });
    }
    segments.sort_by(|a, b| {
        a.start_offset_ms
            .cmp(&b.start_offset_ms)
            .then(a.id.cmp(&b.id))
    });
    origin.map(|origin| Recording {
        id: span_id.to_string(),
        origin,
        sources: sources
            .into_iter()
            .map(|(id, source)| AudioSource {
                id,
                label: source.label,
            })
            .collect(),
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serde_json::json;

    fn segments(rates: &[(&str, Option<json::Value>)]) -> (Vec<RecordingSegment>, Vec<String>) {
        let entries: json::Map<String, json::Value> = rates
            .iter()
            .enumerate()
            .map(|(i, (id, rate))| {
                let mut entry = json!({
                    "state": "pending",
                    "start_offset_ms": i * 1000,
                    "duration_ms": 1000,
                    "mime_type": "audio/pcm",
                    "channels": {"0": {"sources": ["mic"]}},
                });
                if let Some(rate) = rate {
                    entry["sample_rate_hz"] = rate.clone();
                }
                (id.to_string(), entry)
            })
            .collect();
        let metadata = json!({
            "audio.schema.version": "3.0.0",
            "audio.timeline": {"origin_unix_ms": 1794338995940_u64},
            "audio.sources": {"mic": {}},
            "audio.segments": entries,
        });
        let (_, payload) = parse(Some("session"), None, Some(&metadata));
        (payload.recording.unwrap().segments, payload.errors)
    }

    #[test]
    fn segment_without_sample_rate_serializes_as_before() {
        let (segments, errors) = segments(&[("part-0", None)]);
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!(segments[0].sample_rate_hz, None);
        assert_eq!(
            json::to_value(&segments[0]).unwrap(),
            json!({
                "id": "part-0",
                "state": "pending",
                "start_offset_ms": 0,
                "duration_ms": 1000,
                "mime_type": "audio/pcm",
                "channels": [{"index": 0, "sources": ["mic"]}],
            })
        );
    }

    #[test]
    fn keeps_integer_sample_rates_and_reports_malformed_ones() {
        let cases = [
            ("a", Some(json!(48000)), Some(48000)),
            ("b", Some(json!(24000)), Some(24000)),
            ("c", Some(json!(u32::MAX)), Some(u32::MAX)),
            ("d", Some(json!(null)), None),
            ("e", Some(json!("48000")), None),
            ("f", Some(json!(48000.5)), None),
            ("g", Some(json!(-1)), None),
            ("h", Some(json!(u64::from(u32::MAX) + 1)), None),
            ("i", Some(json!({"hz": 48000})), None),
            ("j", Some(json!(0)), None),
        ];
        let input: Vec<_> = cases.iter().map(|(id, v, _)| (*id, v.clone())).collect();
        let (segments, errors) = segments(&input);
        assert_eq!(
            errors,
            [
                r#"Audio segment e has an invalid sample_rate_hz: "48000""#,
                "Audio segment f has an invalid sample_rate_hz: 48000.5",
                "Audio segment g has an invalid sample_rate_hz: -1",
                "Audio segment h has an invalid sample_rate_hz: 4294967296",
                r#"Audio segment i has an invalid sample_rate_hz: {"hz":48000}"#,
                "Audio segment j has an invalid sample_rate_hz: 0",
            ]
        );
        assert_eq!(segments.len(), cases.len());
        for ((id, _, expected), segment) in cases.iter().zip(&segments) {
            assert_eq!(segment.id, *id);
            assert_eq!(
                segment.sample_rate_hz.map(NonZeroU32::get),
                *expected,
                "segment {id}"
            );
            assert_eq!(segment.duration_ms, Some(1000), "segment {id}");
        }
    }

    #[test]
    fn trajectory_json_without_sample_rate_still_deserializes() {
        let old = json!({
            "id": "part-0",
            "state": "ready",
            "start_offset_ms": 0,
            "duration_ms": 1000,
            "channels": [],
        });
        let segment: RecordingSegment = json::from_value(old.clone()).unwrap();
        assert_eq!(segment.sample_rate_hz, None);
        assert_eq!(json::to_value(&segment).unwrap(), old);
    }
}
