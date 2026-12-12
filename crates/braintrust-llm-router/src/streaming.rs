use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

#[cfg(feature = "provider-bedrock")]
use base64::Engine as _;
use bytes::{Bytes, BytesMut};
use futures::Stream;
use reqwest::Response;
use serde::Deserialize;

use crate::error::{Error, Result};
use lingua::ProviderFormat;
use lingua::universal::ServedInfo;

#[cfg(feature = "tracing")]
fn log_stream_transform_detection_failure(
    data: &Bytes,
    output_format: ProviderFormat,
    gateway_request_id: Option<&str>,
) {
    let (payload_type, payload_keys) =
        lingua::serde_json::from_slice::<lingua::serde_json::Value>(data)
            .ok()
            .map(|value| {
                let payload_type = value
                    .get("type")
                    .and_then(lingua::serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let payload_keys = value
                    .as_object()
                    .map(|obj| obj.keys().cloned().collect::<Vec<_>>().join(","))
                    .unwrap_or_default();
                (payload_type, payload_keys)
            })
            .unwrap_or_default();
    let gateway_request_id = gateway_request_id.unwrap_or("");

    tracing::info!(
        gateway.request.id = gateway_request_id,
        router.stream.input_bytes = data.len(),
        router.stream.output_format = %output_format,
        router.stream.payload_type = payload_type,
        router.stream.payload_keys = payload_keys,
        "router stream transform unable to detect format"
    );
}

/// A single chunk in a streaming response, carrying the JSON data and
/// an optional SSE event type (e.g. `"message_start"` for Anthropic).
#[derive(Debug, Clone)]
pub struct StreamChunk {
    pub data: Bytes,
    pub event_type: Option<String>,
}

impl StreamChunk {
    pub fn data(data: Bytes) -> Self {
        Self {
            data,
            event_type: None,
        }
    }

    pub fn with_event(data: Bytes, event_type: String) -> Self {
        Self {
            data,
            event_type: Some(event_type),
        }
    }
}

/// Stream of transformed chunks ready for output.
/// Serialized using lingua's serde_json at the boundary.
pub type ResponseStream = Pin<Box<dyn Stream<Item = Result<StreamChunk>> + Send>>;

/// Stream of raw chunks from providers.
/// Each chunk contains the JSON bytes for a single SSE event.
pub type RawResponseStream = Pin<Box<dyn Stream<Item = Result<StreamChunk>> + Send>>;

pub type RawStreamChunkCapture = Arc<dyn Fn(&StreamChunk) + Send + Sync>;

/// Called when a converted provider chunk reports how it was served.
pub type ServedInfoCapture = Arc<dyn Fn(&ServedInfo) + Send + Sync>;

/// Create a raw SSE stream that yields JSON bytes without transformation.
///
/// Parses Server-Sent Events from the HTTP response and yields raw JSON bytes.
/// Use `transform_provider_stream()` to convert to the desired output format.
pub fn sse_stream(response: Response) -> RawResponseStream {
    Box::pin(RawSseStream::new(response.bytes_stream()))
}

/// Transform a provider stream using the session's default full-response handling.
///
/// A provider stream can legitimately carry a single full response rather than
/// SSE events: models with `supports_streaming == false` are fake-streamed from
/// one complete response, and some streaming providers (Vertex) return one anyway.
pub fn transform_provider_stream(
    raw: RawResponseStream,
    output_format: ProviderFormat,
    #[cfg_attr(not(feature = "tracing"), allow(unused_variables))] gateway_request_id: Option<
        String,
    >,
    raw_chunk_capture: Option<RawStreamChunkCapture>,
    served_capture: Option<ServedInfoCapture>,
) -> ResponseStream {
    Box::pin(SessionTransformStream {
        raw,
        session: lingua::StreamTransformSession::new(output_format),
        #[cfg(feature = "tracing")]
        gateway_request_id,
        raw_chunk_capture,
        served_capture,
        pending: Vec::new(),
        done: false,
    })
}

struct SessionTransformStream {
    raw: RawResponseStream,
    session: lingua::StreamTransformSession,
    #[cfg(feature = "tracing")]
    gateway_request_id: Option<String>,
    raw_chunk_capture: Option<RawStreamChunkCapture>,
    served_capture: Option<ServedInfoCapture>,
    pending: Vec<Result<StreamChunk>>,
    done: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum ResponsesErrorEvent {
    #[serde(rename = "error")]
    Error {
        #[serde(rename = "sequence_number")]
        _sequence_number: u64,
        #[serde(rename = "error")]
        _error: serde::de::IgnoredAny,
    },
}

impl Stream for SessionTransformStream {
    type Item = Result<StreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        if !this.pending.is_empty() {
            return Poll::Ready(Some(this.pending.remove(0)));
        }

        if this.done {
            return Poll::Ready(None);
        }

        loop {
            match Pin::new(&mut this.raw).poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    let data = chunk.data.clone();
                    if let Some(capture) = this.raw_chunk_capture.as_ref() {
                        capture(&chunk);
                    }

                    if data.is_empty() || data.iter().all(|b| b.is_ascii_whitespace()) {
                        continue;
                    }

                    let served_capture = this.served_capture.as_ref();
                    match this.session.push_observing(data.clone(), |universal| {
                        if let Some(capture) = served_capture {
                            let served = universal.served();
                            if !served.is_empty() {
                                capture(&served);
                            }
                        }
                    }) {
                        Ok(chunks) => {
                            this.pending.extend(chunks.into_iter().map(|chunk| {
                                Ok(StreamChunk {
                                    data: chunk.data,
                                    event_type: chunk.event_type,
                                })
                            }));
                            if !this.pending.is_empty() {
                                return Poll::Ready(Some(this.pending.remove(0)));
                            }
                            continue;
                        }
                        Err(lingua::TransformError::UnableToDetectStreamFormat) => {
                            if this.session.target_format() == ProviderFormat::ChatCompletions
                                && serde_json::from_slice::<ResponsesErrorEvent>(&data).is_ok()
                            {
                                this.done = true;
                                return Poll::Ready(Some(Err(Error::ResponsesStreamError {
                                    data,
                                })));
                            }

                            #[cfg(feature = "tracing")]
                            log_stream_transform_detection_failure(
                                &data,
                                this.session.target_format(),
                                this.gateway_request_id.as_deref(),
                            );

                            return Poll::Ready(Some(Ok(chunk)));
                        }
                        Err(e) => {
                            this.pending
                                .extend(this.session.finish().into_iter().map(|chunk| {
                                    Ok(StreamChunk {
                                        data: chunk.data,
                                        event_type: chunk.event_type,
                                    })
                                }));
                            this.pending.push(Err(Error::Lingua(e)));
                            return Poll::Ready(Some(this.pending.remove(0)));
                        }
                    }
                }
                Poll::Ready(Some(Err(e))) => {
                    this.pending
                        .extend(this.session.finish().into_iter().map(|chunk| {
                            Ok(StreamChunk {
                                data: chunk.data,
                                event_type: chunk.event_type,
                            })
                        }));
                    this.pending.push(Err(e));
                    if !this.pending.is_empty() {
                        return Poll::Ready(Some(this.pending.remove(0)));
                    }
                    return Poll::Ready(None);
                }
                Poll::Ready(None) => {
                    this.done = true;
                    this.pending
                        .extend(this.session.finish().into_iter().map(|chunk| {
                            Ok(StreamChunk {
                                data: chunk.data,
                                event_type: chunk.event_type,
                            })
                        }));
                    if !this.pending.is_empty() {
                        return Poll::Ready(Some(this.pending.remove(0)));
                    }
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Create a single-bytes stream from a raw response.
///
/// Used for fake streaming when a provider doesn't support native streaming.
/// The router's transform_stream will handle converting this to the output format.
pub fn single_bytes_stream(bytes: Bytes) -> RawResponseStream {
    Box::pin(SingleBytesStream { bytes: Some(bytes) })
}

struct SingleBytesStream {
    bytes: Option<Bytes>,
}

impl Stream for SingleBytesStream {
    type Item = Result<StreamChunk>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        Poll::Ready(this.bytes.take().map(|b| Ok(StreamChunk::data(b))))
    }
}

/// Raw SSE stream that yields JSON bytes without parsing.
struct RawSseStream<S>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + Send + 'static,
{
    inner: S,
    buffer: BytesMut,
    finished: bool,
}

impl<S> RawSseStream<S>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + Send + 'static,
{
    fn new(inner: S) -> Self {
        Self {
            inner,
            buffer: BytesMut::new(),
            finished: false,
        }
    }
}

impl<S> Stream for RawSseStream<S>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + Send + 'static,
{
    type Item = Result<StreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        if this.finished {
            return Poll::Ready(None);
        }

        loop {
            if let Some((event, rest)) = split_event(&this.buffer) {
                this.buffer = rest;
                match extract_json_bytes_from_sse(event) {
                    Ok(Some(chunk)) => return Poll::Ready(Some(Ok(chunk))),
                    Ok(None) => {
                        // [DONE] signal
                        this.finished = true;
                        return Poll::Ready(None);
                    }
                    Err(err) => return Poll::Ready(Some(Err(err))),
                }
            }

            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    this.buffer.extend_from_slice(&bytes);
                }
                Poll::Ready(Some(Err(err))) => return Poll::Ready(Some(Err(err.into()))),
                Poll::Ready(None) => {
                    if this.buffer.is_empty() {
                        this.finished = true;
                        return Poll::Ready(None);
                    }

                    let remaining = this.buffer.split().freeze();
                    match extract_json_bytes_from_sse(remaining) {
                        Ok(Some(chunk)) => return Poll::Ready(Some(Ok(chunk))),
                        Ok(None) => {
                            this.finished = true;
                            return Poll::Ready(None);
                        }
                        Err(err) => return Poll::Ready(Some(Err(err))),
                    }
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Extract JSON bytes and optional event type from an SSE event without parsing.
/// Returns None for [DONE] signal, Some(StreamChunk) for data events.
fn parse_non_sse_chunk(raw: &str) -> Option<StreamChunk> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(StreamChunk::data(Bytes::new()));
    }
    if trimmed == "[DONE]" {
        return None;
    }
    // Vertex Anthropic streamRawPredict may emit raw JSON lines instead of SSE
    // "data:" lines. Accept those chunks as stream payloads.
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return Some(StreamChunk::data(Bytes::from(trimmed.to_owned())));
    }
    Some(StreamChunk::data(Bytes::new()))
}

fn extract_json_bytes_from_sse(event: Bytes) -> Result<Option<StreamChunk>> {
    let raw = String::from_utf8_lossy(&event);
    let mut data = String::new();
    let mut event_type: Option<String> = None;

    for line in raw.lines() {
        if let Some(payload) = line.strip_prefix("data:") {
            let payload = payload.trim_start();
            if payload == "[DONE]" {
                return Ok(None);
            }
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(payload);
        } else if let Some(name) = line.strip_prefix("event:") {
            event_type = Some(name.trim().to_string());
        }
    }

    if data.is_empty() {
        return Ok(parse_non_sse_chunk(&raw));
    }

    let chunk = match event_type {
        Some(et) => StreamChunk::with_event(Bytes::from(data), et),
        None => StreamChunk::data(Bytes::from(data)),
    };
    Ok(Some(chunk))
}

/// Raw Bedrock event stream that yields JSON bytes without transformation.
#[cfg(feature = "provider-bedrock")]
struct RawBedrockEventStream<S>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + Send + 'static,
{
    inner: S,
    buffer: BytesMut,
    decoder: aws_smithy_eventstream::frame::MessageFrameDecoder,
    finished: bool,
    decoded_frame: bool,
}

#[cfg(feature = "provider-bedrock")]
impl<S> RawBedrockEventStream<S>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + Send + 'static,
{
    fn new(inner: S) -> Self {
        Self {
            inner,
            buffer: BytesMut::new(),
            decoder: aws_smithy_eventstream::frame::MessageFrameDecoder::new(),
            finished: false,
            decoded_frame: false,
        }
    }
}

#[cfg(feature = "provider-bedrock")]
impl<S> Stream for RawBedrockEventStream<S>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + Send + 'static,
{
    type Item = Result<StreamChunk>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        use aws_smithy_eventstream::frame::DecodedFrame;

        let this = self.get_mut();

        if this.finished {
            return Poll::Ready(None);
        }

        loop {
            match this.decoder.decode_frame(&mut this.buffer) {
                Ok(DecodedFrame::Complete(message)) => {
                    this.decoded_frame = true;

                    // Extract event type from headers
                    let event_type = message
                        .headers()
                        .iter()
                        .find(|h| h.name().as_str() == ":event-type")
                        .and_then(|h| h.value().as_string().ok())
                        .map(|s| s.as_str().to_string());

                    // Get payload bytes
                    let payload = message.payload();
                    if payload.is_empty() {
                        continue;
                    }

                    if event_type.as_deref() == Some("chunk")
                        && let Some(decoded_chunk) = decode_bedrock_chunk_payload(payload)
                    {
                        return Poll::Ready(Some(Ok(StreamChunk::data(decoded_chunk))));
                    }

                    // Wrap the payload with event type as JSON bytes
                    // For Bedrock, we need to wrap: { "eventType": <payload> }
                    let json_bytes = if let Some(event_type) = event_type {
                        // Create wrapped JSON manually without parsing the payload
                        let payload_str = String::from_utf8_lossy(payload);
                        Bytes::from(format!(r#"{{"{}": {}}}"#, event_type, payload_str))
                    } else {
                        Bytes::copy_from_slice(payload)
                    };

                    return Poll::Ready(Some(Ok(StreamChunk::data(json_bytes))));
                }
                Ok(DecodedFrame::Incomplete) => {
                    // Need more data, fall through to poll inner stream
                }
                Err(e) => {
                    return Poll::Ready(Some(Err(Error::Provider {
                        provider: "bedrock".to_string(),
                        source: anyhow::anyhow!("Event stream decode error: {}", e),
                        retry_after: None,
                        http: None,
                    })));
                }
            }

            // Poll for more data
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    this.buffer.extend_from_slice(&bytes);
                }
                Poll::Ready(Some(Err(err))) => return Poll::Ready(Some(Err(err.into()))),
                Poll::Ready(None) => {
                    this.finished = true;
                    if !this.buffer.is_empty() {
                        return Poll::Ready(Some(Err(Error::Provider {
                            provider: "bedrock".to_string(),
                            source: anyhow::anyhow!(
                                "Event stream ended with incomplete frame ({} buffered bytes)",
                                this.buffer.len()
                            ),
                            retry_after: None,
                            http: None,
                        })));
                    }
                    if !this.decoded_frame {
                        return Poll::Ready(Some(Err(Error::Provider {
                            provider: "bedrock".to_string(),
                            source: anyhow::anyhow!(
                                "Event stream ended before any Bedrock events were decoded"
                            ),
                            retry_after: None,
                            http: None,
                        })));
                    }
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Create a raw Bedrock event stream that yields JSON bytes without transformation.
///
/// Parses AWS binary event stream format and yields raw JSON bytes.
/// Use `transform_provider_stream()` to convert to the desired output format.
/// NOTE: This will be moved to bedrock.rs in a future refactor.
#[cfg(feature = "provider-bedrock")]
pub fn bedrock_event_stream(response: Response) -> RawResponseStream {
    Box::pin(RawBedrockEventStream::new(response.bytes_stream()))
}

#[cfg(feature = "provider-bedrock")]
fn decode_bedrock_chunk_payload(payload: &[u8]) -> Option<Bytes> {
    let chunk_envelope: lingua::serde_json::Value = lingua::serde_json::from_slice(payload).ok()?;
    let encoded_chunk = chunk_envelope.get("bytes")?.as_str()?;
    let decoded_bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded_chunk)
        .ok()?;
    Some(Bytes::from(decoded_bytes))
}

fn split_event(buffer: &BytesMut) -> Option<(Bytes, BytesMut)> {
    // Check for \r\n\r\n first (4-byte CRLF delimiter)
    if let Some(index) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
        let split_at = index + 4;
        let event = buffer[..split_at].to_vec();
        let remaining = buffer[split_at..].to_vec();
        return Some((Bytes::from(event), BytesMut::from(&remaining[..])));
    }
    // Fall back to \n\n (2-byte LF delimiter)
    if let Some(index) = buffer.windows(2).position(|w| w == b"\n\n") {
        let split_at = index + 2;
        let event = buffer[..split_at].to_vec();
        let remaining = buffer[split_at..].to_vec();
        return Some((Bytes::from(event), BytesMut::from(&remaining[..])));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[test]
    fn extract_json_bytes_from_sse_extracts_data() {
        let event = Bytes::from("data: {\"test\": 1}\n\n");
        let result = extract_json_bytes_from_sse(event).unwrap();
        assert!(result.is_some());
        let chunk = result.unwrap();
        assert_eq!(chunk.data.as_ref(), b"{\"test\": 1}");
        assert!(chunk.event_type.is_none());
    }

    #[test]
    fn extract_json_bytes_preserves_event_type() {
        let event = Bytes::from("event: message_start\ndata: {\"type\":\"message_start\"}\n\n");
        let result = extract_json_bytes_from_sse(event).unwrap();
        assert!(result.is_some());
        let chunk = result.unwrap();
        assert_eq!(chunk.data.as_ref(), b"{\"type\":\"message_start\"}");
        assert_eq!(chunk.event_type.as_deref(), Some("message_start"));
    }

    #[test]
    fn extract_json_bytes_returns_none_for_done() {
        let event = Bytes::from("data: [DONE]\n\n");
        let result = extract_json_bytes_from_sse(event).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn split_event_handles_lf_delimiter() {
        let mut buffer = BytesMut::from("data: {\"test\": 1}\n\ndata: {\"test\": 2}\n\n");
        let (event, rest) = split_event(&buffer).expect("should split");
        assert!(String::from_utf8_lossy(&event).contains("test"));
        buffer = rest;
        assert!(!buffer.is_empty());
    }

    // A provider error terminates conversion without discarding earlier output.
    #[test]
    fn responses_error_event_terminates_chat_completions_stream() {
        let delta = Bytes::from_static(
            br#"{"type":"response.output_text.delta","sequence_number":0,"output_index":0,"content_index":0,"delta":"partial"}"#,
        );
        let error = Bytes::from_static(
            br#"{"type":"error","sequence_number":1,"error":{"code":"flex_unavailable","message":"The stream failed.","headers":{"retry-after":"300"}}}"#,
        );
        let raw = Box::pin(futures::stream::iter([
            Ok(StreamChunk::data(delta.clone())),
            Ok(StreamChunk::with_event(error.clone(), "error".to_string())),
            Ok(StreamChunk::data(delta)),
        ]));
        let mut stream =
            transform_provider_stream(raw, ProviderFormat::ChatCompletions, None, None, None);

        futures::executor::block_on(async {
            let first = stream.next().await.unwrap().unwrap();
            let chunk: serde_json::Value = serde_json::from_slice(&first.data).unwrap();
            assert_eq!(chunk["choices"][0]["delta"]["content"], "partial");
            assert!(matches!(
                stream.next().await,
                Some(Err(Error::ResponsesStreamError { data })) if data == error
            ));
            assert!(stream.next().await.is_none());
        });
    }

    #[test]
    fn transform_provider_stream_reports_served_info_for_converted_chunks() {
        let message_start = Bytes::from_static(
            br#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":0,"service_tier":"priority","speed":"fast","inference_geo":"us"}}}"#,
        );
        for (output_format, expected) in [
            (
                ProviderFormat::ChatCompletions,
                vec![ServedInfo {
                    service_tier: Some(lingua::universal::ServedServiceTier::Priority),
                    speed: Some(lingua::universal::ServedSpeed::Fast),
                    inference_geo: Some("us".to_string()),
                }],
            ),
            // Same-format chunks pass through unconverted, so nothing is reported.
            (ProviderFormat::Anthropic, Vec::new()),
        ] {
            let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
            let capture: ServedInfoCapture = Arc::new({
                let captured = Arc::clone(&captured);
                move |served: &ServedInfo| captured.lock().unwrap().push(served.clone())
            });
            let raw: RawResponseStream = Box::pin(futures::stream::once({
                let message_start = message_start.clone();
                async move { Ok(StreamChunk::data(message_start)) }
            }));
            let mut stream =
                transform_provider_stream(raw, output_format, None, None, Some(capture));
            futures::executor::block_on(stream.next())
                .expect("stream should yield a chunk")
                .expect("chunk should be ok");
            assert_eq!(*captured.lock().unwrap(), expected, "{output_format:?}");
        }
    }

    /// A fake-streamed full response is synthesized into a stream rather than
    /// passed through raw.
    #[test]
    fn transform_provider_stream_synthesizes_chat_completions_stream_from_full_response() {
        let full_response = Bytes::from_static(
            br#"{"id":"chatcmpl-test","object":"chat.completion","created":123,"model":"gpt-4","choices":[{"index":0,"message":{"role":"assistant","content":"Hello from a fake stream"},"finish_reason":"stop"}]}"#,
        );
        let raw: RawResponseStream = Box::pin(futures::stream::once({
            let full_response = full_response.clone();
            async move { Ok(StreamChunk::data(full_response)) }
        }));
        let mut stream =
            transform_provider_stream(raw, ProviderFormat::ChatCompletions, None, None, None);

        let first = futures::executor::block_on(stream.next())
            .expect("stream should yield a chunk")
            .expect("chunk should be ok");

        assert_ne!(
            first.data, full_response,
            "the full response must not be passed through raw",
        );
        let value: serde_json::Value =
            serde_json::from_slice(&first.data).expect("valid json chunk");
        assert_eq!(value["object"], serde_json::json!("chat.completion.chunk"));
        assert_eq!(
            value["choices"][0]["delta"]["content"],
            serde_json::json!("Hello from a fake stream"),
        );
    }

    #[cfg(feature = "provider-bedrock")]
    #[test]
    fn bedrock_event_stream_errors_on_empty_body() {
        let inner = futures::stream::empty::<std::result::Result<Bytes, reqwest::Error>>();
        let mut stream = RawBedrockEventStream::new(inner);

        let first = futures::executor::block_on(stream.next())
            .expect("empty Bedrock event stream should yield an error");

        assert!(first.is_err());
    }

    #[cfg(feature = "provider-bedrock")]
    #[test]
    fn bedrock_event_stream_errors_on_incomplete_frame_at_eof() {
        let inner =
            futures::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from_static(b"\0\0\0"))]);
        let mut stream = RawBedrockEventStream::new(inner);

        let first = futures::executor::block_on(stream.next())
            .expect("incomplete Bedrock event stream should yield an error");

        assert!(first.is_err());
    }
}
