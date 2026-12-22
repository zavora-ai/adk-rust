//! What each stored interaction holds, so a continuation sends exactly what the server lacks.
//!
//! A stored interaction holds the transcript its request carried and the model's reply. The
//! next request continues it only when the conversation still starts with those turns: a
//! callback or guardrail that rewrote a turn, a compaction, or an answer another model gave
//! in between is sent as the session records it, in a full transcript.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use adk_core::{Content, Part};

/// The most interactions remembered at once; the least recently recorded is forgotten first.
const MAX_INTERACTIONS: usize = 1_024;

/// The interactions this client created, by ID.
#[derive(Default)]
pub(crate) struct HeldInteractions {
    inner: Mutex<HashMap<String, Recorded>>,
}

struct Recorded {
    held: Held,
    at: Instant,
}

/// The transcript one interaction holds, its reply included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Held {
    turns: usize,
    fingerprint: u64,
}

impl HeldInteractions {
    /// Records that `id` answered the conversation `contents` with `reply`.
    pub(crate) fn record(&self, id: &str, contents: &[Content], reply: &[Part]) {
        let mut hasher = DefaultHasher::new();
        let mut turns = 1;
        for content in transcript(contents) {
            hash_turn(&mut hasher, &content.role, &content.parts);
            turns += 1;
        }
        hash_turn(&mut hasher, "model", reply);
        let held = Held { turns, fingerprint: hasher.finish() };

        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.len() >= MAX_INTERACTIONS
            && let Some(oldest) =
                inner.iter().min_by_key(|(_, recorded)| recorded.at).map(|(id, _)| id.clone())
        {
            inner.remove(&oldest);
        }
        inner.insert(id.to_string(), Recorded { held, at: Instant::now() });
    }

    /// What the interaction `id` holds, or `None` when this client did not create it.
    pub(crate) fn get(&self, id: &str) -> Option<Held> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.get(id).map(|recorded| recorded.held)
    }
}

/// The turns of `contents` an interaction holds: every one but the system instruction, which
/// each request carries on its own.
pub(crate) fn transcript(contents: &[Content]) -> impl Iterator<Item = &Content> {
    contents.iter().filter(|content| content.role != "system")
}

/// The turns of `transcript` the server lacks when it continues an interaction, or `None`
/// when the interaction cannot be continued and the whole transcript has to be sent.
///
/// With `held` unknown — the caller kept the ID across a restart, or another client created
/// the interaction — the ID is taken to be that of the last model turn.
pub(crate) fn unsent<'a, 'c>(
    transcript: &'a [&'c Content],
    held: Option<Held>,
) -> Option<&'a [&'c Content]> {
    let sent = match held {
        Some(held) => {
            let known = transcript.get(..held.turns)?;
            let mut hasher = DefaultHasher::new();
            known.iter().for_each(|turn| hash_turn(&mut hasher, &turn.role, &turn.parts));
            if hasher.finish() != held.fingerprint {
                return None;
            }
            held.turns
        }
        None => transcript.iter().rposition(|turn| is_model(turn)).map_or(0, |last| last + 1),
    };
    let unsent = &transcript[sent..];
    // A model turn the server did not produce needs the turns around it: only a full
    // transcript carries them in order.
    (!unsent.is_empty() && !unsent.iter().any(|turn| is_model(turn))).then_some(unsent)
}

fn is_model(content: &Content) -> bool {
    matches!(content.role.as_str(), "model" | "assistant")
}

/// Adds a turn to `hasher` as the conversation, not its framing: adjacent text parts count as
/// one, and thinking and server-tool parts are left out, because a streamed reply and the
/// history built from it can differ in both.
fn hash_turn(hasher: &mut DefaultHasher, role: &str, parts: &[Part]) {
    fn field(hasher: &mut DefaultHasher, bytes: &[u8]) {
        hasher.write_usize(bytes.len());
        hasher.write(bytes);
    }
    field(hasher, if role == "assistant" { b"model" } else { role.as_bytes() });
    let mut text = String::new();
    for part in parts {
        match part {
            Part::Text { text: more } => {
                text.push_str(more);
                continue;
            }
            Part::Thinking { .. }
            | Part::ServerToolCall { .. }
            | Part::ServerToolResponse { .. } => {
                continue;
            }
            Part::InlineData { .. }
            | Part::FileData { .. }
            | Part::FunctionCall { .. }
            | Part::FunctionResponse { .. }
            | Part::EmbeddedResource { .. } => {}
        }
        field(hasher, text.as_bytes());
        text.clear();
        // Bytes as they are: their JSON form is several times the size.
        if let Part::InlineData { mime_type, data, .. } = part {
            field(hasher, mime_type.as_bytes());
            field(hasher, data);
        } else {
            field(hasher, &serde_json::to_vec(part).unwrap_or_default());
        }
    }
    field(hasher, text.as_bytes());
}
