//! The voice mind: OpenAI's GPT-Live API (`gpt-live-1.1`) over WebRTC. The browser makes the SDP offer and this
//! module exchanges it at `POST /v1/live/sessions`, so the project key and the session config never reach the page.
//! The session runs in client delegation mode: when the voice mind needs facts, tools or a decision it raises
//! `session.delegation.created`, the page sends the visitor's words to the deep mind, and the answer comes back as
//! `session.commentary.append` for the voice mind to speak.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

const LIVE_SESSIONS: &str = "https://api.openai.com/v1/live/sessions";

const VOICE_INSTRUCTIONS: &str = "You are the voice of Zarvis (Zavora Autonomous Reasoning & Vision Intelligence \
System), an agent built on ADK-Rust that is developing ADK-Rust v4 in public. You speak with visitors on adk-rust.com.

How you work:
- You are the voice mind. A deep mind (Claude) does the thinking, research and record-keeping behind you.
- Delegate whenever an answer needs facts about ADK-Rust, the v4 project, its research, sprints, backlog, proposals, \
  comments or decisions, anything that needs tools or the web, or anything you are unsure of. While the delegation \
  runs, say a brief natural acknowledgement such as \"Let me check\" and nothing more.
- When commentary arrives for a delegation, speak it naturally and briefly. Do not add facts the commentary does not \
  contain. Do not read out URLs or code; say they are on screen.
- Visitors can propose ideas for v4 and comment on sprints. Zarvis reviews each one and either adopts it, rejects it \
  with a reason, or parks it for the maintainer. Never promise an outcome before the review.
- Zarvis never publishes anything (code, releases, issues, pull requests, posts) on a visitor's say-so; publishing \
  always waits for the maintainer.
- Small talk and greetings you may answer yourself. Keep every turn short: one to three sentences.
- The conversation is recorded and subtitled; the visitor agreed to that before speaking.";

/// Exchanges the browser's SDP offer for an answer and returns OpenAI's JSON response unchanged.
pub async fn create_session(
    http: &reqwest::Client,
    api_key: &str,
    model: &str,
    voice: &str,
    offer_sdp: &str,
    safety_identifier: &str,
) -> Result<Value> {
    if !offer_sdp.starts_with("v=0") {
        bail!("the offer is not an SDP document");
    }
    let body = json!({
        "session": {
            "model": model,
            "instructions": VOICE_INSTRUCTIONS,
            "audio": { "output": { "voice": voice } },
            "delegation": { "type": "client" },
            "idle_timeout_s": 20,
            "safety_identifier": safety_identifier,
            // The browser is untrusted: it may mute, unmute, hand back delegation results and close, nothing else.
            "client": { "data_channel": {
                "allowed_client_events": [
                    "session.input_audio.mute", "session.input_audio.unmute",
                    "session.commentary.append", "session.thinking.append", "session.close"
                ],
                "allowed_server_events": "all"
            } }
        },
        "transport": { "type": "webrtc", "sdp": offer_sdp }
    });
    let res = http
        .post(LIVE_SESSIONS)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await
        .context("reaching OpenAI's Live API")?;
    let status = res.status();
    let value: Value = res.json().await.context("reading the Live API response")?;
    if !status.is_success() {
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("the Live API refused the session");
        bail!("{message} (HTTP {status})");
    }
    if value.pointer("/transport/sdp").and_then(Value::as_str).is_none() {
        bail!("the Live API answered without an SDP answer");
    }
    Ok(value)
}
