//! Camera frames Live sends for client delegations, reassembled from their chunks.

use std::collections::{BTreeMap, HashMap, VecDeque};

use bytes::{Bytes, BytesMut};

use super::events::LiveEvent;

/// Most chunks one frame may have.
const MAX_CHUNKS: u32 = 1_024;
/// The largest frame kept; an inline image part takes at most 10 MB.
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Most frames kept per delegation.
const MAX_FRAMES: usize = 16;
/// Most delegations whose frames are kept at once; the oldest is dropped first.
const MAX_DELEGATIONS: usize = 8;

/// One camera frame Live sent with a client delegation (`session.delegation.video.delta`),
/// reassembled.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DelegationFrame {
    /// The delegation the frame belongs to.
    pub delegation_id: String,
    /// The frame's position among the delegation's frames.
    pub frame_index: u32,
    /// When the frame was taken, on the session timeline.
    pub offset_ms: Option<u64>,
    /// `image/jpeg` or `image/png`.
    pub mime_type: String,
    /// The encoded image.
    pub data: Bytes,
}

impl DelegationFrame {
    /// The frame as an inline image part of a model request.
    pub fn to_part(&self) -> adk_core::Part {
        adk_core::Part::inline_data(self.mime_type.clone(), self.data.to_vec())
    }
}

/// A frame still receiving chunks.
#[derive(Debug)]
struct Partial {
    mime_type: String,
    offset_ms: Option<u64>,
    chunks: Vec<Option<Bytes>>,
    received: usize,
    bytes: usize,
}

/// Reassembles the camera frames of client delegations from [`LiveEvent::VideoChunk`]s.
///
/// Chunks may arrive in any order and more than once; a frame is complete when every chunk
/// has arrived. Memory is bounded: frames over 8 MiB or 1,024 chunks are dropped, at most 16
/// frames are kept per delegation, and only the 8 newest delegations are kept. GPT-Live 1.2's
/// guide says client delegations receive no frames while its reference defines the event, so
/// nothing may depend on a frame arriving.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{FrameAssembler, LiveEvent};
/// use bytes::Bytes;
///
/// let mut frames = FrameAssembler::new();
/// for (chunk_index, data) in [(1, "EG"), (0, "JP")] {
///     frames.push(&LiveEvent::VideoChunk {
///         delegation_id: "del_1".to_string(),
///         frame_index: 0,
///         offset_ms: Some(1_200),
///         mime_type: "image/jpeg".to_string(),
///         chunk_index,
///         chunk_count: 2,
///         data: Bytes::from_static(data.as_bytes()),
///     });
/// }
/// let frame = &frames.frames("del_1")[0];
/// assert_eq!(&frame.data[..], b"JPEG");
/// ```
#[derive(Debug, Default)]
pub struct FrameAssembler {
    partial: HashMap<(String, u32), Partial>,
    complete: HashMap<String, BTreeMap<u32, DelegationFrame>>,
    /// Delegations by first chunk, oldest first.
    order: VecDeque<String>,
}

impl FrameAssembler {
    /// An assembler holding no frames.
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes one event; anything but a [`LiveEvent::VideoChunk`] changes nothing. Returns the
    /// frame the chunk completed.
    pub fn push(&mut self, event: &LiveEvent) -> Option<DelegationFrame> {
        let LiveEvent::VideoChunk {
            delegation_id,
            frame_index,
            offset_ms,
            mime_type,
            chunk_index,
            chunk_count,
            data,
        } = event
        else {
            return None;
        };
        let (frame_index, chunk_index, chunk_count) = (*frame_index, *chunk_index, *chunk_count);
        if chunk_count == 0 || chunk_count > MAX_CHUNKS || chunk_index >= chunk_count {
            tracing::debug!("gpt-live video chunk out of range; skipped");
            return None;
        }
        if self
            .complete
            .get(delegation_id)
            .is_some_and(|frames| frames.contains_key(&frame_index) || frames.len() >= MAX_FRAMES)
        {
            return None;
        }
        self.track(delegation_id);
        let key = (delegation_id.clone(), frame_index);
        let partial = self.partial.entry(key.clone()).or_insert_with(|| Partial {
            mime_type: mime_type.clone(),
            offset_ms: *offset_ms,
            chunks: vec![None; chunk_count as usize],
            received: 0,
            bytes: 0,
        });
        if partial.chunks.len() != chunk_count as usize || partial.mime_type != *mime_type {
            tracing::debug!("gpt-live video chunk disagrees with its frame; frame dropped");
            self.partial.remove(&key);
            return None;
        }
        let slot = &mut partial.chunks[chunk_index as usize];
        if slot.is_some() {
            return None;
        }
        partial.bytes += data.len();
        if partial.bytes > MAX_FRAME_BYTES {
            tracing::debug!("gpt-live video frame passes 8 MiB; dropped");
            self.partial.remove(&key);
            return None;
        }
        *slot = Some(data.clone());
        partial.received += 1;
        if partial.received < partial.chunks.len() {
            return None;
        }
        let partial = self.partial.remove(&key)?;
        let mut image = BytesMut::with_capacity(partial.bytes);
        for chunk in partial.chunks.into_iter().flatten() {
            image.extend_from_slice(&chunk);
        }
        let frame = DelegationFrame {
            delegation_id: delegation_id.clone(),
            frame_index,
            offset_ms: partial.offset_ms,
            mime_type: partial.mime_type,
            data: image.freeze(),
        };
        self.complete.entry(delegation_id.clone()).or_default().insert(frame_index, frame.clone());
        Some(frame)
    }

    /// How many frames of `delegation_id` are complete.
    pub fn frame_count(&self, delegation_id: &str) -> usize {
        self.complete.get(delegation_id).map_or(0, BTreeMap::len)
    }

    /// The complete frames of `delegation_id`, in frame order.
    pub fn frames(&self, delegation_id: &str) -> Vec<DelegationFrame> {
        self.complete
            .get(delegation_id)
            .map(|frames| frames.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Removes the delegation's frames, complete and partial, returning the complete ones in
    /// frame order.
    pub fn take(&mut self, delegation_id: &str) -> Vec<DelegationFrame> {
        self.order.retain(|id| id != delegation_id);
        self.partial.retain(|(id, _), _| id != delegation_id);
        self.complete
            .remove(delegation_id)
            .map(|frames| frames.into_values().collect())
            .unwrap_or_default()
    }

    /// Records `delegation_id`, dropping the oldest delegation past the limit.
    fn track(&mut self, delegation_id: &str) {
        if self.order.iter().any(|id| id == delegation_id) {
            return;
        }
        if self.order.len() == MAX_DELEGATIONS
            && let Some(oldest) = self.order.pop_front()
        {
            self.partial.retain(|(id, _), _| *id != oldest);
            self.complete.remove(&oldest);
        }
        self.order.push_back(delegation_id.to_string());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::*;

    pub(crate) fn chunk(
        delegation_id: &str,
        frame_index: u32,
        mime_type: &str,
        chunk_index: u32,
        chunk_count: u32,
        data: &[u8],
    ) -> LiveEvent {
        LiveEvent::VideoChunk {
            delegation_id: delegation_id.to_string(),
            frame_index,
            offset_ms: None,
            mime_type: mime_type.to_string(),
            chunk_index,
            chunk_count,
            data: Bytes::copy_from_slice(data),
        }
    }

    fn chunks(frame: &DelegationFrame, size: usize) -> Vec<LiveEvent> {
        let parts: Vec<&[u8]> = frame.data.chunks(size).collect();
        let count = parts.len() as u32;
        parts
            .into_iter()
            .enumerate()
            .map(|(index, data)| {
                chunk(
                    &frame.delegation_id,
                    frame.frame_index,
                    &frame.mime_type,
                    index as u32,
                    count,
                    data,
                )
            })
            .collect()
    }

    fn frames_strategy() -> impl Strategy<Value = Vec<(DelegationFrame, usize)>> {
        proptest::collection::vec(
            (0u8..4, 0u32..4, proptest::collection::vec(any::<u8>(), 1..200), 1usize..64),
            1..12,
        )
        .prop_map(|frames| {
            let mut seen = std::collections::HashSet::new();
            frames
                .into_iter()
                .filter(|(delegation, index, _, _)| seen.insert((*delegation, *index)))
                .map(|(delegation, index, data, size)| {
                    let frame = DelegationFrame {
                        delegation_id: format!("del_{delegation}"),
                        frame_index: index,
                        offset_ms: None,
                        mime_type: "image/jpeg".to_string(),
                        data: Bytes::from(data),
                    };
                    (frame, size)
                })
                .collect()
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Chunks of several delegations' frames, shuffled and some sent twice, reassemble to
        /// the frames that were cut, in frame order.
        #[test]
        fn shuffled_and_repeated_chunks_reassemble(
            (frames, events) in frames_strategy().prop_flat_map(|frames| {
                let mut events: Vec<LiveEvent> = Vec::new();
                for (frame, size) in &frames {
                    events.extend(chunks(frame, *size));
                }
                let repeated = events.iter().step_by(3).cloned().collect::<Vec<_>>();
                events.extend(repeated);
                (Just(frames), Just(events).prop_shuffle())
            }),
        ) {
            let mut assembler = FrameAssembler::new();
            let mut completed = 0;
            for event in &events {
                completed += usize::from(assembler.push(event).is_some());
            }
            prop_assert_eq!(completed, frames.len());
            for delegation in 0u8..4 {
                let id = format!("del_{delegation}");
                let mut expected: Vec<DelegationFrame> = frames
                    .iter()
                    .map(|(frame, _)| frame.clone())
                    .filter(|frame| frame.delegation_id == id)
                    .collect();
                expected.sort_by_key(|frame| frame.frame_index);
                prop_assert_eq!(assembler.take(&id), expected);
            }
        }
    }

    #[test]
    fn malformed_and_oversized_frames_are_dropped() {
        let mut assembler = FrameAssembler::new();
        assert!(assembler.push(&chunk("del_1", 0, "image/png", 2, 2, b"x")).is_none());
        assert!(assembler.push(&chunk("del_1", 0, "image/png", 0, 0, b"x")).is_none());
        let big = vec![0; MAX_FRAME_BYTES / 2 + 1];
        assert!(assembler.push(&chunk("del_1", 1, "image/png", 0, 3, &big)).is_none());
        assert!(assembler.push(&chunk("del_1", 1, "image/png", 1, 3, &big)).is_none());
        assert!(assembler.push(&chunk("del_1", 1, "image/png", 2, 3, b"x")).is_none());
        assert!(assembler.frames("del_1").is_empty());
        let mut assembler = FrameAssembler::new();
        for delegation in 0..=MAX_DELEGATIONS {
            let id = format!("del_{delegation}");
            assert!(assembler.push(&chunk(&id, 0, "image/png", 0, 1, b"x")).is_some());
        }
        assert!(assembler.frames("del_0").is_empty(), "the oldest delegation was dropped");
        assert_eq!(assembler.frames("del_8").len(), 1);
        assert_eq!(
            assembler.frames("del_8")[0].to_part(),
            adk_core::Part::inline_data("image/png", b"x".to_vec())
        );
    }
}
