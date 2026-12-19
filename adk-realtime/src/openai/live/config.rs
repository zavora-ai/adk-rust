//! Startup configuration of a GPT-Live session (`session.start`).

use serde_json::{Value, json};

use crate::error::{RealtimeError, Result};

/// The GPT-Live model [`LiveConfig::new`] selects. It matches
/// `adk_model::catalog::OPENAI_LIVE_DEFAULT`.
///
/// OpenAI documents US and EU data residency for `gpt-live-1` and `gpt-live-1.1` only, so a
/// deployment on [`OPENAI_LIVE_US_URL`](super::OPENAI_LIVE_US_URL) or
/// [`OPENAI_LIVE_EU_URL`](super::OPENAI_LIVE_EU_URL) sets `gpt-live-1.1`.
pub const DEFAULT_MODEL: &str = "gpt-live-1.2";

/// The voice [`LiveConfig::new`] selects, as the API does when none is given.
pub const DEFAULT_VOICE: &str = "marin";

/// Who runs the tasks Live delegates. The mode is fixed for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LiveDelegationMode {
    /// The application runs each task and answers with context appends.
    Client {
        /// How long Live waits before an automatic spoken acknowledgement, 0–800 ms. `None`
        /// takes the API's default, 0 for client delegation.
        ack_delay_ms: Option<u16>,
    },
}

impl LiveDelegationMode {
    /// Client delegation with the API's acknowledgement delay.
    pub fn client() -> Self {
        Self::Client { ack_delay_ms: None }
    }

    pub(crate) fn to_wire(&self) -> Result<Value> {
        match self {
            Self::Client { ack_delay_ms } => {
                let mut delegation = json!({ "type": "client" });
                if let Some(delay) = ack_delay_ms {
                    delegation["acknowledgement_delay_ms"] = json!(ack_delay(*delay)?);
                }
                Ok(delegation)
            }
        }
    }
}

pub(crate) fn ack_delay(delay: u16) -> Result<u16> {
    if delay > 800 {
        return Err(RealtimeError::config(format!(
            "acknowledgement_delay_ms is {delay}; GPT-Live accepts 0 to 800"
        )));
    }
    Ok(delay)
}

/// Configuration of a GPT-Live session, sent once as `session.start`.
///
/// Instructions and startup history are trusted application input; keep untrusted text out
/// of them. Every field here is fixed for the life of the session.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{LiveConfig, LiveDelegationMode};
///
/// let config = LiveConfig::new("You take orders for a bakery. Delegate stock checks.")
///     .with_voice("cedar")
///     .with_delegation(LiveDelegationMode::Client { ack_delay_ms: Some(300) });
/// assert_eq!(config.model(), "gpt-live-1.2");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct LiveConfig {
    model: String,
    instructions: String,
    voice: String,
    initial_context: Option<String>,
    delegation: LiveDelegationMode,
}

impl LiveConfig {
    /// A session on [`DEFAULT_MODEL`] with the [`DEFAULT_VOICE`], client delegation and
    /// `instructions`.
    pub fn new(instructions: impl Into<String>) -> Self {
        Self {
            model: DEFAULT_MODEL.to_string(),
            instructions: instructions.into(),
            voice: DEFAULT_VOICE.to_string(),
            initial_context: None,
            delegation: LiveDelegationMode::client(),
        }
    }

    /// Selects the model, such as `gpt-live-1.1` for a data-residency deployment.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Selects the output voice.
    #[must_use]
    pub fn with_voice(mut self, voice: impl Into<String>) -> Self {
        self.voice = voice.into();
        self
    }

    /// Adds an opening developer message, such as a greeting cue.
    #[must_use]
    pub fn with_initial_context(mut self, text: impl Into<String>) -> Self {
        self.initial_context = Some(text.into());
        self
    }

    /// Sets the delegation mode.
    #[must_use]
    pub fn with_delegation(mut self, delegation: LiveDelegationMode) -> Self {
        self.delegation = delegation;
        self
    }

    /// The model the session runs on.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The session's delegation mode.
    pub fn delegation(&self) -> &LiveDelegationMode {
        &self.delegation
    }

    /// The `session.start` event, validated.
    pub(crate) fn start_event(&self) -> Result<Value> {
        if self.model.trim().is_empty() {
            return Err(RealtimeError::config("set a GPT-Live model, such as gpt-live-1.2"));
        }
        if self.voice.trim().is_empty() {
            return Err(RealtimeError::config("set a GPT-Live voice, such as marin"));
        }
        let mut session = json!({
            "model": self.model,
            "instructions": self.instructions,
            "delegation": self.delegation.to_wire()?,
            "audio": {
                "format": { "type": "audio/pcm", "rate": 24_000 },
                "output": { "voice": self.voice },
            },
        });
        if let Some(text) = &self.initial_context {
            session["input"] = json!([{
                "type": "message",
                "role": "developer",
                "content": [{ "type": "input_text", "text": text }],
            }]);
        }
        Ok(json!({ "type": "session.start", "session": session }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_event_wire_shape() {
        let start = LiveConfig::new("Be brief.")
            .with_voice("cedar")
            .with_initial_context("Greet the caller.")
            .with_delegation(LiveDelegationMode::Client { ack_delay_ms: Some(250) })
            .start_event()
            .unwrap();
        assert_eq!(
            start,
            json!({"type": "session.start", "session": {
                "model": "gpt-live-1.2",
                "instructions": "Be brief.",
                "delegation": {"type": "client", "acknowledgement_delay_ms": 250},
                "audio": {"format": {"type": "audio/pcm", "rate": 24000}, "output": {"voice": "cedar"}},
                "input": [{"type": "message", "role": "developer",
                    "content": [{"type": "input_text", "text": "Greet the caller."}]}]
            }})
        );
    }

    #[test]
    fn invalid_startup_fields_are_refused_before_sending() {
        assert!(LiveConfig::new("x").with_voice(" ").start_event().is_err());
        assert!(LiveConfig::new("x").with_model("").start_event().is_err());
        let late = LiveConfig::new("x")
            .with_delegation(LiveDelegationMode::Client { ack_delay_ms: Some(801) });
        assert!(late.start_event().is_err());
    }
}
