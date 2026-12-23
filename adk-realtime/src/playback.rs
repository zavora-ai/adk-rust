//! How much of the model's speech the user has heard.
//!
//! A provider sends speech faster than it plays, so an interruption finds the end of it unheard.
//! The position is estimated from the time the audio arrived, as if it plays at once and
//! without a gap, and corrected by what the application reports.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

use crate::audio::{AudioEncoding, AudioFormat};

/// Conversation items kept, the newest last. A report may name one that has just ended.
const TRACKED_ITEMS: usize = 8;

/// The speech of one conversation item.
#[derive(Debug)]
struct Speech {
    item_id: String,
    content_index: u32,
    received: Duration,
    /// When the audio received so far has played.
    ends: Instant,
    /// Interrupted: audio that still arrives for it is not played.
    cut: bool,
}

/// An item the user heard only the start of.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    pub(crate) item_id: String,
    pub(crate) content_index: u32,
    pub(crate) heard: Duration,
}

/// Tracks what plays of the model's speech.
#[derive(Debug)]
pub(crate) struct Playback {
    bytes_per_second: u32,
    speech: VecDeque<Speech>,
    /// When everything received has played.
    ends: Option<Instant>,
}

impl Playback {
    /// Tracks speech in the session's output `encoding`: PCM16 at 24 kHz, or G.711 at 8 kHz.
    pub(crate) fn new(encoding: Option<AudioEncoding>) -> Self {
        let format = match encoding.unwrap_or_default() {
            AudioEncoding::Pcm16 => AudioFormat::pcm16_24khz(),
            AudioEncoding::G711Ulaw => AudioFormat::g711_ulaw(),
            AudioEncoding::G711Alaw => AudioFormat::g711_alaw(),
        };
        Self { bytes_per_second: format.bytes_per_second(), speech: VecDeque::new(), ends: None }
    }

    /// Queues `bytes` of an item's audio behind what already plays.
    pub(crate) fn received(
        &mut self,
        item_id: &str,
        content_index: u32,
        bytes: usize,
        now: Instant,
    ) {
        let index = self.speech.iter().position(|speech| speech.item_id == item_id);
        if item_id.is_empty() || index.is_some_and(|index| self.speech[index].cut) {
            return;
        }
        let duration = Duration::from_secs_f64(bytes as f64 / f64::from(self.bytes_per_second));
        let ends = self.ends.map_or(now, |ends| ends.max(now)) + duration;
        self.ends = Some(ends);
        match index {
            Some(index) => {
                self.speech[index].received += duration;
                self.speech[index].ends = ends;
            }
            None => {
                self.speech.push_back(Speech {
                    item_id: item_id.to_string(),
                    content_index,
                    received: duration,
                    ends,
                    cut: false,
                });
                if self.speech.len() > TRACKED_ITEMS {
                    self.speech.pop_front();
                }
            }
        }
    }

    /// Takes the application's word that `played` of an item has been heard by `now`. Audio
    /// behind it moves with it.
    pub(crate) fn reported(&mut self, item_id: &str, played: Duration, now: Instant) {
        let Some(index) = self.speech.iter().position(|speech| speech.item_id == item_id) else {
            return;
        };
        let was = self.speech[index].ends;
        let is = now + self.speech[index].received.saturating_sub(played);
        let moved = |at: Instant| {
            if is >= was { at + (is - was) } else { at.checked_sub(was - is).unwrap_or(at) }
        };
        for speech in self.speech.range_mut(index..) {
            speech.ends = moved(speech.ends);
        }
        self.ends = self.ends.map(moved);
    }

    /// Stops the playback, and returns the items the user did not hear to their end.
    pub(crate) fn cut(&mut self, now: Instant) -> Vec<Cut> {
        self.ends = None;
        self.speech
            .iter_mut()
            .filter(|speech| !speech.cut && speech.ends > now)
            .map(|speech| {
                speech.cut = true;
                Cut {
                    item_id: speech.item_id.clone(),
                    content_index: speech.content_index,
                    heard: speech.received.saturating_sub(speech.ends - now),
                }
            })
            .collect()
    }

    /// Forgets every item: another session knows none of them.
    pub(crate) fn clear(&mut self) {
        self.speech.clear();
        self.ends = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes of PCM16 at 24 kHz that play for `ms`.
    fn pcm(ms: usize) -> usize {
        ms * 48
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn cut(item_id: &str, heard: u64) -> Cut {
        Cut { item_id: item_id.to_string(), content_index: 0, heard: ms(heard) }
    }

    #[test]
    fn heard_is_what_was_received_less_what_is_still_queued() {
        let start = Instant::now();
        let mut playback = Playback::new(None);
        playback.received("a", 0, pcm(2_000), start);
        playback.received("a", 0, pcm(1_000), start + ms(100));
        playback.received("b", 0, pcm(1_000), start + ms(200));

        assert_eq!(playback.cut(start + ms(500)), [cut("a", 500), cut("b", 0)]);
        assert_eq!(playback.cut(start + ms(600)), [], "an item is cut once");
    }

    #[test]
    fn speech_heard_to_its_end_is_not_cut() {
        let start = Instant::now();
        let mut playback = Playback::new(None);
        playback.received("a", 0, pcm(1_000), start);
        assert_eq!(playback.cut(start + ms(1_000)), []);
    }

    #[test]
    fn a_gap_in_the_audio_is_not_counted_as_heard() {
        let start = Instant::now();
        let mut playback = Playback::new(None);
        playback.received("a", 0, pcm(1_000), start);
        playback.received("a", 0, pcm(1_000), start + ms(3_000));
        assert_eq!(playback.cut(start + ms(3_400)), [cut("a", 1_400)]);
    }

    #[test]
    fn a_report_corrects_the_estimate_for_the_item_and_those_behind_it() {
        let start = Instant::now();
        let mut playback = Playback::new(None);
        playback.received("a", 0, pcm(1_000), start);
        playback.received("b", 0, pcm(1_000), start);
        // The player started 300 ms late.
        playback.reported("a", ms(200), start + ms(500));
        assert_eq!(playback.cut(start + ms(1_500)), [cut("b", 200)]);

        let mut playback = Playback::new(None);
        playback.received("a", 0, pcm(1_000), start);
        playback.reported("a", ms(900), start + ms(500));
        assert_eq!(playback.cut(start + ms(550)), [cut("a", 950)]);
        playback.reported("unknown", ms(900), start + ms(500));
    }

    #[test]
    fn audio_arriving_after_the_cut_is_not_played() {
        let start = Instant::now();
        let mut playback = Playback::new(None);
        playback.received("a", 0, pcm(1_000), start);
        playback.cut(start + ms(500));
        playback.received("a", 0, pcm(1_000), start + ms(510));
        assert_eq!(playback.cut(start + ms(600)), []);
    }

    #[test]
    fn g711_plays_at_eight_kilohertz() {
        let start = Instant::now();
        let mut playback = Playback::new(Some(AudioEncoding::G711Ulaw));
        playback.received("a", 0, 8_000, start);
        assert_eq!(playback.cut(start + ms(250)), [cut("a", 250)]);
    }
}
