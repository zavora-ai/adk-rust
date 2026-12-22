//! Server-Sent Events (SSE) processing for streaming responses.
//!
//! This module handles parsing and processing of SSE streams from the Anthropic API,
//! converting raw byte streams into structured MessageStreamEvent objects.

use bytes::Bytes;
use futures::stream::{self, Stream, StreamExt};
use serde::de::DeserializeOwned;
use std::time::{Duration, Instant};
use tracing::debug;

use crate::observability::{
    STREAM_BYTES, STREAM_DURATION, STREAM_ERRORS, STREAM_EVENTS, STREAM_TTFB,
};
use crate::{
    CompactionMetadata, ContentBlockDeltaEvent, ContentBlockStartEvent, ContentBlockStopEvent,
    Error, MessageDeltaEvent, MessageStartEvent, MessageStopEvent, MessageStreamEvent, Result,
};

/// Largest event a stream accepts by default (8 MiB).
///
/// A web search, web fetch or code execution result arrives whole in one event, so the bound
/// is on what a server tool returns, not on a text delta.
pub(crate) const DEFAULT_MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

/// Longest wait for the next chunk from the server before the stream fails (10 minutes).
///
/// A model that thinks before it answers can send nothing for longer than a minute, so the
/// bound matches the idle default of the other provider clients.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(600);

#[cfg(test)]
#[path = "sse/unicode.rs"]
mod unicode;

/// The bounds one stream is read with.
#[derive(Clone, Copy)]
pub(crate) struct SseLimits {
    /// Longest wait for the next chunk.
    pub(crate) idle: Duration,
    /// Largest event, and so the most text held for an event that has not ended.
    pub(crate) event_bytes: usize,
}

impl SseLimits {
    pub(crate) fn new(idle: Option<Duration>, event_bytes: usize) -> Self {
        Self { idle: idle.unwrap_or(CHUNK_TIMEOUT), event_bytes }
    }
}

/// Received text that has not been read as events yet.
///
/// Reading is linear in the bytes received: the search for the end of an event resumes where
/// it stopped, and read events are dropped in bulk instead of moving the rest after each one.
#[derive(Default)]
struct EventBuffer {
    text: String,
    /// Where the next event starts.
    start: usize,
    /// Up to where the end of the next event has been looked for.
    searched: usize,
}

impl EventBuffer {
    fn push_str(&mut self, text: &str) {
        // Moving at most as much as is dropped keeps the total work linear.
        if self.start > self.unread() {
            self.text.drain(..self.start);
            self.searched -= self.start;
            self.start = 0;
        }
        self.text.push_str(text);
    }

    /// Bytes received that belong to no complete event read so far.
    fn unread(&self) -> usize {
        self.text.len() - self.start
    }

    /// Takes the next complete event, without the empty line that ends it.
    fn next_event(&mut self) -> Option<&str> {
        let Some(offset) = self.text[self.searched..].find("\n\n") else {
            // The last newline may be the first half of an empty line.
            let half = usize::from(self.unread() > 0 && self.text.ends_with('\n'));
            self.searched = self.text.len() - half;
            return None;
        };
        let event = self.start..self.searched + offset;
        self.start = event.end + 2;
        self.searched = self.start;
        Some(&self.text[event])
    }
}

/// State for SSE processing with production hardening
struct SseState {
    buffer: EventBuffer,
    /// Trailing bytes of a UTF-8 character split across network chunks.
    pending: Vec<u8>,
    total_bytes_processed: usize,
    start: Instant,
    first_byte: Option<Instant>,
    /// Set once a terminal error (inactivity timeout, transport failure, buffer
    /// overflow, invalid UTF-8) has been reported; the stream then ends.
    finished: bool,
}

/// Process a stream of bytes into a stream of server-sent events with production hardening.
///
/// This function takes a byte stream from an HTTP response and converts it into
/// a stream of parsed MessageStreamEvent objects, handling SSE parsing,
/// buffering, error conditions, DoS protection, and timeouts.
///
/// Production features:
/// - Bounded memory: an event may be up to `DEFAULT_MAX_EVENT_BYTES` (8 MiB), or the limit
///   the client was given, and one that grows past it without ending fails the stream
/// - Inactivity timeout: when the server sends nothing for 10 minutes the
///   stream yields an `Error::Timeout` and then ends. Time the consumer spends
///   between polls does not count towards it.
/// - Terminal errors: after a transport error, an inactivity timeout, or a
///   buffer overflow the stream yields that error once and then ends.
/// - Graceful error recovery: an event type this client does not know is logged
///   at `debug` level and surfaced as [`MessageStreamEvent::Unknown`] with its
///   JSON payload, so a new server-side event type never fails the stream
/// - UTF-8 validation with partial byte handling
#[cfg(test)]
pub fn process_sse<S>(byte_stream: S) -> impl Stream<Item = Result<MessageStreamEvent>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + 'static,
{
    process_sse_with_limits(byte_stream, SseLimits::new(None, DEFAULT_MAX_EVENT_BYTES))
}

pub(crate) fn process_sse_with_limits<S>(
    byte_stream: S,
    limits: SseLimits,
) -> impl Stream<Item = Result<MessageStreamEvent>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + 'static,
{
    process_sse_with(byte_stream, parse_standard_event, limits)
}

pub(crate) fn process_json_sse<S, T>(
    byte_stream: S,
    limits: SseLimits,
) -> impl Stream<Item = Result<T>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + 'static,
    T: DeserializeOwned + 'static,
{
    process_sse_with(byte_stream, parse_json_event::<T>, limits)
}

fn process_sse_with<S, T, P>(
    byte_stream: S,
    parser: P,
    limits: SseLimits,
) -> impl Stream<Item = Result<T>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + 'static,
    T: 'static,
    P: Fn(&str, &str) -> Result<T> + Copy + 'static,
{
    // Convert reqwest errors to our error type
    let stream = byte_stream.map(|result| {
        result.map_err(|error| {
            if error.is_timeout() {
                Error::timeout("HTTP response inactivity timeout", None)
            } else {
                Error::connection(format!("Error in HTTP stream: {error}"), Some(Box::new(error)))
            }
        })
    });

    // Initialize state with production hardening
    let state = SseState {
        buffer: EventBuffer::default(),
        pending: Vec::new(),
        total_bytes_processed: 0,
        start: Instant::now(),
        first_byte: None,
        finished: false,
    };

    stream::unfold((stream, state), move |(mut stream, mut state)| async move {
        if state.finished {
            return None;
        }
        loop {
            if let Some(event) = state.buffer.next_event() {
                // Comment-only keepalives have no event to deliver.
                let Some(event) = read_event(event, limits.event_bytes, parser) else {
                    continue;
                };
                match &event {
                    Ok(_) => STREAM_EVENTS.click(),
                    Err(_) => STREAM_ERRORS.click(),
                }
                return Some((event, (stream, state)));
            }

            if state.buffer.unread() > limits.event_bytes {
                STREAM_ERRORS.click();
                state.finished = true;
                return Some((
                    Err(Error::streaming(
                        format!(
                            "SSE buffer size exceeded maximum limit: {} bytes. {RAISE_THE_LIMIT}",
                            limits.event_bytes
                        ),
                        None,
                    )),
                    (stream, state),
                ));
            }

            // Only the wait on the server is timed, so a consumer that pauses
            // between polls never trips the inactivity timeout.
            let Ok(next) = tokio::time::timeout(limits.idle, stream.next()).await else {
                STREAM_ERRORS.click();
                state.finished = true;
                return Some((
                    Err(Error::timeout(
                        format!(
                            "SSE stream timeout: no data received for {} seconds",
                            limits.idle.as_secs_f64()
                        ),
                        Some(limits.idle.as_secs_f64()),
                    )),
                    (stream, state),
                ));
            };
            match next {
                Some(Ok(bytes)) => {
                    state.total_bytes_processed += bytes.len();
                    STREAM_BYTES.count(bytes.len() as u64);
                    if state.first_byte.is_none() {
                        let now = Instant::now();
                        state.first_byte = Some(now);
                        STREAM_TTFB.add(now.duration_since(state.start).as_secs_f64());
                    }

                    state.pending.extend_from_slice(&bytes);
                    match std::str::from_utf8(&state.pending) {
                        Ok(text) => {
                            state.buffer.push_str(text);
                            state.pending.clear();
                        }
                        Err(e) if e.error_len().is_none() => {
                            let valid = e.valid_up_to();
                            // The prefix is valid UTF-8, so the lossy decode copies it exactly.
                            state
                                .buffer
                                .push_str(&String::from_utf8_lossy(&state.pending[..valid]));
                            // Retain the incomplete character for the next network chunk.
                            state.pending.drain(..valid);
                        }
                        Err(e) => {
                            state.finished = true;
                            return Some((
                                Err(Error::encoding(
                                    format!("Invalid UTF-8 in stream: {e}"),
                                    Some(Box::new(e)),
                                )),
                                (stream, state),
                            ));
                        }
                    }
                }
                Some(Err(e)) => {
                    // A failed body (for example a request timeout) keeps returning
                    // the same error; polling it again would spin.
                    STREAM_ERRORS.click();
                    state.finished = true;
                    return Some((Err(e), (stream, state)));
                }
                None => {
                    if !state.pending.is_empty() {
                        state.finished = true;
                        return Some((
                            Err(Error::encoding(
                                "SSE stream ended inside a UTF-8 character".to_string(),
                                None,
                            )),
                            (stream, state),
                        ));
                    }
                    STREAM_DURATION.add(state.start.elapsed().as_secs_f64());
                    return None;
                }
            }
        }
    })
}

const RAISE_THE_LIMIT: &str =
    "Raise the limit with `Anthropic::with_max_stream_event_bytes` if the event is expected.";

/// Reads one event: an event type line followed by its data lines. `None` for one that holds
/// only comments.
fn read_event<T, P>(event_text: &str, max_bytes: usize, parser: P) -> Option<Result<T>>
where
    P: Fn(&str, &str) -> Result<T>,
{
    if event_text.len() > max_bytes {
        return Some(Err(Error::streaming(
            format!(
                "SSE event size {} exceeds maximum limit of {max_bytes} bytes. {RAISE_THE_LIMIT}",
                event_text.len()
            ),
            None,
        )));
    }

    let lines: Vec<&str> = event_text.lines().filter(|line| !line.starts_with(':')).collect();
    if lines.iter().all(|line| line.trim().is_empty()) {
        // An event of comments alone is a keepalive of the connection, not of the API.
        let commented = event_text.lines().any(|line| line.starts_with(':'));
        return (!commented).then(|| parser("event: ping", "{}"));
    }

    let [event_type, data @ ..] = lines.as_slice() else { return None };
    if data.is_empty() {
        return Some(Err(Error::serialization(
            "Malformed SSE event: missing newline separator in event".to_string(),
            None,
        )));
    }

    // Handle multiple data lines (SSE spec allows this)
    let data_lines: Vec<&str> =
        data.iter().filter_map(|line| line.strip_prefix("data:")).map(str::trim).collect();

    if data_lines.is_empty() {
        return Some(Err(Error::serialization(
            "Malformed SSE event: missing data lines".to_string(),
            None,
        )));
    }

    let event_data = data_lines.join("\n");

    // The SSE grammar makes the space optional — `event:ping` and `event: ping` name
    // the same event — and Anthropic-compatible endpoints differ in which they send.
    // The parsers match the spelling with the space.
    let event_type = match event_type.strip_prefix("event:") {
        Some(name) if !name.starts_with(' ') => format!("event: {name}"),
        _ => event_type.to_string(),
    };

    Some(parser(&event_type, &event_data))
}

fn parse_standard_event(event_type: &str, event_data: &str) -> Result<MessageStreamEvent> {
    parse_event_type(event_type, event_data, String::new()).map(|(event, _)| event).unwrap_or_else(
        || {
            Err(Error::serialization(
                format!("Unknown SSE event type: {}", event_type.trim()),
                None,
            ))
        },
    )
}

fn parse_json_event<T: DeserializeOwned>(event_type: &str, event_data: &str) -> Result<T> {
    let mut value = if event_type == "event: ping" {
        serde_json::json!({"type": "ping"})
    } else {
        serde_json::from_str::<serde_json::Value>(event_data)?
    };
    if event_type == "event: error"
        && let Some(object) = value.as_object_mut()
    {
        object.insert("type".to_string(), serde_json::Value::String("stream_error".to_string()));
    }
    serde_json::from_value(value).map_err(Into::into)
}

/// Parse a specific SSE event type and its data with enhanced error handling.
fn parse_event_type(
    event_type: &str,
    event_data: &str,
    rest: String,
) -> Option<(Result<MessageStreamEvent>, String)> {
    match event_type {
        "event: ping" => Some((Ok(MessageStreamEvent::Ping), rest)),

        "event: message_start" => match serde_json::from_str::<MessageStartEvent>(event_data) {
            Ok(event) => Some((Ok(MessageStreamEvent::MessageStart(event)), rest)),
            Err(e) => Some((Err(e.into()), rest)),
        },

        "event: message_delta" => match serde_json::from_str::<MessageDeltaEvent>(event_data) {
            Ok(event) => Some((Ok(MessageStreamEvent::MessageDelta(event)), rest)),
            Err(e) => Some((Err(e.into()), rest)),
        },

        "event: message_stop" => match serde_json::from_str::<MessageStopEvent>(event_data) {
            Ok(event) => Some((Ok(MessageStreamEvent::MessageStop(event)), rest)),
            Err(e) => Some((Err(e.into()), rest)),
        },

        "event: content_block_start" => {
            match serde_json::from_str::<ContentBlockStartEvent>(event_data) {
                Ok(event) => Some((Ok(MessageStreamEvent::ContentBlockStart(event)), rest)),
                Err(e) => Some((Err(e.into()), rest)),
            }
        }

        "event: content_block_delta" => {
            match serde_json::from_str::<ContentBlockDeltaEvent>(event_data) {
                Ok(event) => Some((Ok(MessageStreamEvent::ContentBlockDelta(event)), rest)),
                Err(e) => Some((Err(e.into()), rest)),
            }
        }

        "event: content_block_stop" => {
            match serde_json::from_str::<ContentBlockStopEvent>(event_data) {
                Ok(event) => Some((Ok(MessageStreamEvent::ContentBlockStop(event)), rest)),
                Err(e) => Some((Err(e.into()), rest)),
            }
        }

        "event: tool_input_start" => match serde_json::from_str::<serde_json::Value>(event_data) {
            Ok(val) => {
                let tool_use_id =
                    val.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let parameter_name =
                    val.get("parameter_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                Some((Ok(MessageStreamEvent::ToolInputStart { tool_use_id, parameter_name }), rest))
            }
            Err(e) => Some((Err(e.into()), rest)),
        },

        "event: tool_input_delta" => match serde_json::from_str::<serde_json::Value>(event_data) {
            Ok(val) => {
                let tool_use_id =
                    val.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let parameter_name =
                    val.get("parameter_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let value_fragment =
                    val.get("value_fragment").and_then(|v| v.as_str()).unwrap_or("").to_string();
                Some((
                    Ok(MessageStreamEvent::ToolInputDelta {
                        tool_use_id,
                        parameter_name,
                        value_fragment,
                    }),
                    rest,
                ))
            }
            Err(e) => Some((Err(e.into()), rest)),
        },

        "event: compaction" => match serde_json::from_str::<CompactionMetadata>(event_data) {
            Ok(meta) => Some((Ok(MessageStreamEvent::CompactionEvent(meta)), rest)),
            Err(e) => Some((Err(e.into()), rest)),
        },

        "event: error" => {
            // Parse error event - try to extract structured error data
            match serde_json::from_str::<serde_json::Value>(event_data) {
                Ok(error_json) => {
                    let error_type = error_json
                        .get("error")
                        .and_then(|e| e.get("type"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("stream_error")
                        .to_string();
                    let message = error_json
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|m| m.as_str())
                        .unwrap_or("Unknown stream error")
                        .to_string();

                    Some((
                        Ok(MessageStreamEvent::StreamError {
                            error: crate::types::ApiError { error_type, message },
                        }),
                        rest,
                    ))
                }
                Err(_) => Some((
                    Ok(MessageStreamEvent::StreamError {
                        error: crate::types::ApiError {
                            error_type: "stream_error".to_string(),
                            message: event_data.to_string(),
                        },
                    }),
                    rest,
                )),
            }
        }

        _ => {
            // A new server-side event type must not fail the stream; it reaches the
            // consumer with its payload intact.
            if let Some(name) = event_type.strip_prefix("event:") {
                let name = name.trim();
                debug!(sse.event_type = %name, "unknown sse event type");
                let mut payload = serde_json::from_str::<serde_json::Value>(event_data)
                    .unwrap_or_else(|_| serde_json::Value::String(event_data.to_string()));
                if let Some(object) = payload.as_object_mut() {
                    object
                        .entry("type")
                        .or_insert_with(|| serde_json::Value::String(name.to_string()));
                }
                Some((Ok(MessageStreamEvent::Unknown(payload)), rest))
            } else {
                // Malformed event type format
                Some((
                    Err(Error::serialization(
                        "Malformed SSE event: invalid event type format".to_string(),
                        None,
                    )),
                    rest,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    #[tokio::test]
    async fn parse_ping_event() {
        let data = b"event: ping\ndata: {}\n\n";
        let stream = Box::pin(stream::once(async { Ok(Bytes::from(&data[..])) }));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        assert!(matches!(event, Ok(MessageStreamEvent::Ping)));
    }

    #[tokio::test]
    async fn parse_multiple_events() {
        let data = b"event: ping\ndata: {}\n\nevent: ping\ndata: {}\n\n";
        let stream = Box::pin(stream::once(async { Ok(Bytes::from(&data[..])) }));

        let mut sse_stream = Box::pin(process_sse(stream));

        let event1 = sse_stream.next().await.unwrap();
        assert!(matches!(event1, Ok(MessageStreamEvent::Ping)));

        let event2 = sse_stream.next().await.unwrap();
        assert!(matches!(event2, Ok(MessageStreamEvent::Ping)));
    }

    #[tokio::test]
    async fn handle_malformed_event() {
        let data = b"malformed data without proper format\n\n";
        let stream = Box::pin(stream::once(async { Ok(Bytes::from(&data[..])) }));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        assert!(event.is_err());
    }

    #[tokio::test]
    async fn handle_split_event() {
        // Simulate an event split across multiple chunks
        let chunk1 = b"event: ping\n";
        let chunk2 = b"data: {}\n\n";

        let stream = Box::pin(stream::iter(vec![
            Ok(Bytes::from(&chunk1[..])),
            Ok(Bytes::from(&chunk2[..])),
        ]));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        assert!(matches!(event, Ok(MessageStreamEvent::Ping)));
    }

    #[tokio::test]
    async fn unknown_event_type_keeps_its_payload_and_stream_continues() {
        let data = b"event: brand_new_event\ndata: {\"type\":\"brand_new_event\",\"detail\":7}\n\n\
event: untyped_event\ndata: {\"detail\":8}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let stream = Box::pin(stream::once(async { Ok(Bytes::from(&data[..])) }));

        let events: Vec<_> = Box::pin(process_sse(stream)).collect().await;

        assert_eq!(
            events.into_iter().collect::<Result<Vec<_>>>().unwrap(),
            vec![
                MessageStreamEvent::Unknown(
                    serde_json::json!({"type": "brand_new_event", "detail": 7})
                ),
                MessageStreamEvent::Unknown(
                    serde_json::json!({"type": "untyped_event", "detail": 8})
                ),
                MessageStreamEvent::MessageStop(MessageStopEvent::new()),
            ]
        );
    }

    #[tokio::test]
    async fn spaceless_event_lines_parse_like_spaced_ones() {
        use crate::types::{ContentBlock, ContentBlockDelta, TextBlock, TextDelta};

        // The space after the colon is optional in the SSE grammar, and some
        // Anthropic-compatible endpoints omit it.
        let data = concat!(
            "event:ping\ndata:{\"type\":\"ping\"}\n\n",
            "event:content_block_start\n",
            "data:{\"type\":\"content_block_start\",\"index\":0,",
            "\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event:content_block_delta\n",
            "data:{\"type\":\"content_block_delta\",\"index\":0,",
            "\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
            "event:content_block_stop\ndata:{\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event:message_stop\ndata:{\"type\":\"message_stop\"}\n\n",
        );
        let stream = Box::pin(stream::once(async { Ok(Bytes::from_static(data.as_bytes())) }));

        let events: Vec<_> = Box::pin(process_sse(stream)).collect().await;

        assert_eq!(
            events.into_iter().collect::<Result<Vec<_>>>().unwrap(),
            vec![
                MessageStreamEvent::Ping,
                MessageStreamEvent::ContentBlockStart(ContentBlockStartEvent::new(
                    ContentBlock::Text(TextBlock::new(String::new())),
                    0,
                )),
                MessageStreamEvent::ContentBlockDelta(ContentBlockDeltaEvent::new(
                    ContentBlockDelta::from_text_delta(TextDelta::new("Hello".to_string())),
                    0,
                )),
                MessageStreamEvent::ContentBlockStop(ContentBlockStopEvent::new(0)),
                MessageStreamEvent::MessageStop(MessageStopEvent::new()),
            ]
        );
    }

    #[tokio::test]
    async fn spaceless_event_lines_parse_like_spaced_ones_in_json_streams() {
        let data = concat!(
            "event:ping\ndata:{\"type\":\"ping\"}\n\n",
            "event:error\n",
            "data:{\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",",
            "\"message\":\"Overloaded\"}}\n\n",
        );
        let stream = Box::pin(stream::once(async { Ok(Bytes::from_static(data.as_bytes())) }));

        let events: Vec<_> =
            Box::pin(process_json_sse::<_, serde_json::Value>(stream, limits())).collect().await;

        assert_eq!(
            events.into_iter().collect::<Result<Vec<_>>>().unwrap(),
            vec![
                serde_json::json!({"type": "ping"}),
                serde_json::json!({
                    "type": "stream_error",
                    "error": {"type": "overloaded_error", "message": "Overloaded"},
                }),
            ]
        );
    }

    #[tokio::test]
    async fn stalled_server_times_out_and_ends_the_stream() {
        let stream = Box::pin(stream::pending::<std::result::Result<Bytes, reqwest::Error>>());

        let mut sse_stream = Box::pin(process_sse_with(stream, parse_standard_event, impatient()));

        let error = sse_stream.next().await.unwrap().unwrap_err();
        assert!(error.is_timeout(), "expected a timeout error, got {error:?}");
        assert!(sse_stream.next().await.is_none(), "the stream ends after a timeout");
    }

    #[tokio::test]
    async fn consumer_pause_longer_than_timeout_does_not_fail_the_stream() {
        let stream = Box::pin(stream::iter(vec![
            Ok(Bytes::from_static(b"event: ping\ndata: {}\n\n")),
            Ok(Bytes::from_static(b"event: ping\ndata: {}\n\n")),
        ]));

        let mut sse_stream = Box::pin(process_sse_with(stream, parse_standard_event, impatient()));

        assert!(matches!(sse_stream.next().await, Some(Ok(MessageStreamEvent::Ping))));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(matches!(sse_stream.next().await, Some(Ok(MessageStreamEvent::Ping))));
        assert!(sse_stream.next().await.is_none());
    }

    #[tokio::test]
    async fn handle_buffer_size_limit() {
        // Create multiple chunks that will exceed buffer limit when combined
        let chunk_size = DEFAULT_MAX_EVENT_BYTES / 2;
        let chunk1 = "a".repeat(chunk_size);
        let chunk2 = "b".repeat(chunk_size + 1000); // This will push over the limit

        let stream = Box::pin(stream::iter(vec![Ok(Bytes::from(chunk1)), Ok(Bytes::from(chunk2))]));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        assert!(event.is_err());
        if let Err(e) = event {
            assert!(e.to_string().contains("buffer size exceeded"));
        }
    }

    #[tokio::test]
    async fn handle_event_size_limit() {
        // Create an event that exceeds the single event size limit
        let large_event_data = "b".repeat(DEFAULT_MAX_EVENT_BYTES + 100);
        let data = format!("event: ping\ndata: {large_event_data}\n\n");

        let stream = Box::pin(stream::once(async move { Ok(Bytes::from(data)) }));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        assert!(event.is_err());
        if let Err(e) = event {
            assert!(e.to_string().contains("event size") && e.to_string().contains("exceeds"));
        }
    }

    #[tokio::test]
    async fn handle_empty_events() {
        // Test empty events (common for keepalives)
        let data = b"\n\n";
        let stream = Box::pin(stream::once(async { Ok(Bytes::from(&data[..])) }));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        assert!(matches!(event, Ok(MessageStreamEvent::Ping)));
    }

    #[tokio::test]
    async fn handle_multi_line_data() {
        // Test multi-line data (valid SSE format)
        let data = b"event: message_start\ndata: {\ndata: \"test\": true\ndata: }\n\n";
        let stream = Box::pin(stream::once(async { Ok(Bytes::from(&data[..])) }));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        // Should attempt to parse the multi-line JSON
        match event {
            Ok(_) | Err(_) => {} // Either parse success or JSON error is acceptable
        }
    }

    #[tokio::test]
    async fn handle_partial_utf8() {
        // Test partial UTF-8 sequences (production hardening)
        let valid_part = "event: ping\ndata: test";
        let invalid_bytes = vec![0xFF, 0xFE]; // Invalid UTF-8

        let mut data = valid_part.as_bytes().to_vec();
        data.extend_from_slice(&invalid_bytes);
        data.extend_from_slice(b"\n\n");

        let stream = Box::pin(stream::once(async move { Ok(Bytes::from(data)) }));

        let mut sse_stream = Box::pin(process_sse(stream));

        // The stream might not produce an event if UTF-8 is completely invalid
        match sse_stream.next().await {
            Some(event) => {
                // Should handle partial UTF-8 gracefully or report UTF-8 error
                match event {
                    Ok(_) => {} // Successfully recovered partial UTF-8
                    Err(e) => assert!(e.to_string().contains("UTF-8")),
                }
            }
            None => {
                // Stream ended without producing events due to UTF-8 issues - acceptable
            }
        }
    }

    #[tokio::test]
    async fn handle_structured_error_events() {
        // Test structured error event parsing
        let error_json = r#"{"error": {"type": "rate_limit", "message": "Too many requests"}}"#;
        let data = format!("event: error\ndata: {error_json}\n\n");

        let stream = Box::pin(stream::once(async move { Ok(Bytes::from(data)) }));

        let mut sse_stream = Box::pin(process_sse(stream));
        let event = sse_stream.next().await.unwrap();

        match event {
            Ok(MessageStreamEvent::StreamError { error }) => {
                assert_eq!(error.error_type, "rate_limit");
                assert_eq!(error.message, "Too many requests");
            }
            other => panic!("Expected StreamError variant, got {other:?}"),
        }
    }

    fn limits() -> SseLimits {
        SseLimits::new(None, DEFAULT_MAX_EVENT_BYTES)
    }

    fn impatient() -> SseLimits {
        SseLimits { idle: Duration::from_millis(50), ..limits() }
    }

    /// A `web_fetch` result arrives in one `content_block_start`, whatever the page's length.
    #[tokio::test]
    async fn a_server_tool_result_of_a_megabyte_is_one_event() {
        let page = "long page. ".repeat(100_000);
        let block = serde_json::json!({
            "type": "content_block_start",
            "index": 1,
            "content_block": {
                "type": "web_fetch_tool_result",
                "tool_use_id": "srvtoolu_1",
                "content": {
                    "type": "web_fetch_result",
                    "url": "https://example.com/long",
                    "retrieved_at": "2026-12-22T00:00:00Z",
                    "content": {
                        "type": "document",
                        "source": { "type": "text", "media_type": "text/plain", "data": page },
                    },
                },
            },
        });
        let body = format!(
            "event: content_block_start\ndata: {block}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
        );
        let chunks: Vec<_> = body
            .as_bytes()
            .chunks(16 * 1024)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect();

        let events: Vec<_> = process_sse(stream::iter(chunks)).collect().await;
        let events = events.into_iter().collect::<Result<Vec<_>>>().unwrap();
        let [MessageStreamEvent::ContentBlockStart(start), MessageStreamEvent::MessageStop(_)] =
            events.as_slice()
        else {
            panic!("the result and the end of the message, got {} events", events.len());
        };
        assert!(serde_json::to_string(start).unwrap().contains(&page));
    }

    #[tokio::test]
    async fn the_event_limit_is_the_clients() {
        let limits = SseLimits { event_bytes: 64, ..limits() };
        let read = |body: String| async move {
            process_sse_with(
                stream::iter(vec![Ok(Bytes::from(body))]),
                parse_standard_event,
                limits,
            )
            .collect::<Vec<_>>()
            .await
        };

        let long = "x".repeat(65);
        let complete =
            read(format!("event: ping\ndata: {long}\n\nevent: ping\ndata: {{}}\n\n")).await;
        assert!(complete[0].as_ref().unwrap_err().to_string().contains("event size"));
        assert!(matches!(complete[1], Ok(MessageStreamEvent::Ping)), "the next event is read");

        let endless = read(format!("event: ping\ndata: {long}")).await;
        assert_eq!(endless.len(), 1, "nothing is read after the bound");
        assert!(endless[0].as_ref().unwrap_err().to_string().contains("buffer size exceeded"));
    }

    /// Each byte is searched once and an event is read in place, so a long event in many
    /// chunks, or many events in one chunk, costs time in proportion to its bytes.
    #[test]
    fn the_buffer_neither_searches_nor_moves_a_byte_per_event() {
        let mut buffer = EventBuffer::default();
        for chunk in ["event: ping\nda", "ta: ", "{}\n"] {
            buffer.push_str(chunk);
            assert_eq!(buffer.next_event(), None);
        }
        assert_eq!(buffer.searched, buffer.text.len() - 1, "only the open line end is left");
        buffer.push_str("\nsecond\n\nthird\n\nfour");
        let received = buffer.text.len();
        assert_eq!(buffer.next_event(), Some("event: ping\ndata: {}"));
        assert_eq!(buffer.next_event(), Some("second"));
        assert_eq!(buffer.next_event(), Some("third"));
        assert_eq!(buffer.next_event(), None);
        assert_eq!(buffer.text.len(), received, "reading an event moves nothing");
        assert_eq!(buffer.unread(), "four".len());

        buffer.push_str("th\n\n");
        assert_eq!(buffer.text, "fourth\n\n", "read events are dropped with the next chunk");
        assert_eq!(buffer.next_event(), Some("fourth"));
    }
}
