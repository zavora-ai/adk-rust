//! The conversation record a delegation reads and a replacement session is seeded from.

use std::collections::VecDeque;

use super::config::{
    HISTORY_TOKEN_LIMIT, HistoryItem, HistoryRole, ITEM_TOKEN_LIMIT, estimate_tokens,
};
use super::events::MuseVoiceEvent;

/// Messages kept, oldest dropped first.
const MESSAGE_LIMIT: usize = 512;

/// The conversation of a Muse Realtime Voice session: the caller's finished utterances and
/// the assistant's finished replies, from the session's transcripts, and notes the
/// application adds, such as delegated results.
///
/// It holds at most 512 messages. [`seed`](Self::seed) gives the newest of them that fit
/// Muse's preseeded history — 8,192 tokens in all, 1,024 per item — to continue the
/// conversation in a new session ([`MuseVoiceSession::continuation`](super::MuseVoiceSession::continuation)),
/// as after Muse's 60-minute limit.
///
/// # Example
///
/// ```
/// use adk_realtime::muse::{HistoryItem, HistoryRole, MuseTranscript};
///
/// let mut transcript = MuseTranscript::new();
/// transcript.push(HistoryItem::new(HistoryRole::User, "Where is order 1042?"));
/// transcript.push(HistoryItem::new(HistoryRole::Assistant, "It arrives today."));
/// assert_eq!(transcript.seed().len(), 2);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MuseTranscript {
    messages: VecDeque<HistoryItem>,
}

impl MuseTranscript {
    /// An empty transcript.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `item`, dropping the oldest message past 512.
    pub fn push(&mut self, item: HistoryItem) {
        if item.text.trim().is_empty() {
            return;
        }
        if self.messages.len() == MESSAGE_LIMIT {
            self.messages.pop_front();
        }
        self.messages.push_back(item);
    }

    /// Records a finished utterance or reply from `event`; returns the caller's utterance
    /// when `event` finished one.
    pub fn observe(&mut self, event: &MuseVoiceEvent) -> Option<String> {
        match event {
            MuseVoiceEvent::InputTranscriptCompleted { transcript, .. } => {
                self.push(HistoryItem::new(HistoryRole::User, transcript.trim()));
                Some(transcript.trim().to_string()).filter(|text| !text.is_empty())
            }
            MuseVoiceEvent::OutputTranscriptDone { transcript, .. } => {
                self.push(HistoryItem::new(HistoryRole::Assistant, transcript.trim()));
                None
            }
            _ => None,
        }
    }

    /// Every message, oldest first.
    pub fn messages(&self) -> impl ExactSizeIterator<Item = &HistoryItem> {
        self.messages.iter()
    }

    /// The newest messages that fit a preseeded history, oldest first; a message over 1,024
    /// estimated tokens keeps its end.
    pub fn seed(&self) -> Vec<HistoryItem> {
        let mut seed = Vec::new();
        let mut total = 0;
        for message in self.messages.iter().rev() {
            let text = fit_item(&message.text);
            let tokens = estimate_tokens(&text);
            if total + tokens > HISTORY_TOKEN_LIMIT {
                break;
            }
            total += tokens;
            seed.push(HistoryItem::new(message.role, text));
        }
        seed.reverse();
        seed
    }
}

/// `text` cut from the front to fit one history item, marked with an ellipsis when cut.
pub(crate) fn fit_item(text: &str) -> String {
    fit_tokens(text, ITEM_TOKEN_LIMIT, true)
}

/// `text` cut to `limit` estimated tokens, keeping its end with `keep_end`, else its start.
pub(crate) fn fit_tokens(text: &str, limit: usize, keep_end: bool) -> String {
    if estimate_tokens(text) <= limit {
        return text.to_string();
    }
    // A token for the ellipsis; three bytes a token, so the byte budget is exact.
    let budget = (limit - 1) * 3;
    if keep_end {
        let mut start = text.len() - budget;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        format!("…{}", &text[start..])
    } else {
        let mut end = budget;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &text[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seed_keeps_the_newest_messages_within_the_history_limit() {
        let mut transcript = MuseTranscript::new();
        for index in 0..40 {
            transcript
                .push(HistoryItem::new(HistoryRole::User, format!("{index} {}", "x".repeat(900))));
        }
        let seed = transcript.seed();
        let total: usize = seed.iter().map(|item| estimate_tokens(&item.text)).sum();
        assert!(total <= HISTORY_TOKEN_LIMIT);
        assert!(seed.last().unwrap().text.starts_with("39 "));
        assert!(seed.len() < 40);
    }

    #[test]
    fn a_long_message_keeps_its_end_and_fits_one_item() {
        let text = format!("{}tail", "é".repeat(4_000));
        let fitted = fit_item(&text);
        assert!(estimate_tokens(&fitted) <= ITEM_TOKEN_LIMIT);
        assert!(fitted.starts_with('…') && fitted.ends_with("tail"));
        assert!(fit_tokens(&text, 10, false).ends_with('…'));
    }

    #[test]
    fn finished_transcripts_are_recorded() {
        let mut transcript = MuseTranscript::new();
        let utterance = transcript.observe(&MuseVoiceEvent::InputTranscriptCompleted {
            item_id: None,
            transcript: " Where is my order? ".into(),
        });
        assert_eq!(utterance.as_deref(), Some("Where is my order?"));
        transcript.observe(&MuseVoiceEvent::OutputTranscriptDone {
            response_id: None,
            transcript: "Checking.".into(),
        });
        assert_eq!(
            transcript.seed(),
            vec![
                HistoryItem::new(HistoryRole::User, "Where is my order?"),
                HistoryItem::new(HistoryRole::Assistant, "Checking."),
            ]
        );
    }
}
