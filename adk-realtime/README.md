# adk-realtime

Real-time bidirectional audio streaming for Rust Agent Development Kit (ADK-Rust) agents.

[![Crates.io](https://img.shields.io/crates/v/adk-realtime.svg)](https://crates.io/crates/adk-realtime)
[![Documentation](https://docs.rs/adk-realtime/badge.svg)](https://docs.rs/adk-realtime)
[![License](https://img.shields.io/crates/l/adk-realtime.svg)](../LICENSE)

> **Stability:** Stable — follows semantic versioning, so breaking changes wait for the next major
> release. See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

## Overview

`adk-realtime` connects voice agents to real-time streaming APIs. It offers a low-level session
API (`RealtimeModel`, `RealtimeSession`), an event loop with tool dispatch (`RealtimeRunner`), and
`RealtimeAgent`, which implements `adk_core::Agent` so a voice agent runs under the standard ADK
runner.

## Features

- **RealtimeAgent** — implements `adk_core::Agent` with instructions, tools, sub-agent handoff,
  and agent and tool callbacks
- **Providers** — OpenAI Realtime API, Gemini Live API, Vertex AI Live API, Meta Muse Realtime Voice
- **Transports** — WebSocket, WebRTC (OpenAI), and a LiveKit bridge
- **Audio** — PCM16 and G.711 (µ-law, A-law) encodings; Opus on the WebRTC transport
- **Voice activity detection** — server-side VAD, and `Manual` or `Automatic` interruption handling
- **Governed tool calls** — every tool call goes through `adk_core::authorize_tool_call`: the kill
  switch, the `ToolPolicy`, and confirmation
- **Context mutation** — swap instructions and tools mid-session (OpenAI: in-place update; Gemini:
  session resumption)
- **Telephony** — phone calls for voice agents (`telephony`, `openai-sip`, `livekit-sip`):
  verified webhooks, accept, reject, transfer and hang up over OpenAI Realtime SIP, inbound and
  outbound calls over LiveKit SIP for any realtime provider, and governed `transfer_call`, `end_call`, `send_dtmf` and `place_call` tools; a kill-switch
  freeze hangs up the call
- **Video avatars** — the `AvatarProvider` trait and a D-ID provider (`video-avatar`, `did-avatar`)
- **Opt-in dependencies** — no provider or transport is compiled by default

## Architecture

```text
              ┌─────────────────────────────────────────┐
              │              Agent trait                │
              │  (name, description, run, sub_agents)   │
              └────────────────┬────────────────────────┘
                               │
       ┌───────────────────────┼───────────────────────┐
       │                       │                       │
┌──────▼──────┐      ┌─────────▼─────────┐   ┌─────────▼─────────┐
│  LlmAgent   │      │  RealtimeAgent    │   │  SequentialAgent  │
│ (text-based)│      │  (voice-based)    │   │   (workflow)      │
└─────────────┘      └───────────────────┘   └───────────────────┘

┌──────────────────────────────────────────────────────────────┐
│                    RealtimeSession trait                     │
├──────────────┬──────────────┬──────────────┬─────────────────┤
│ OpenAI WS    │ OpenAI WebRTC│ Gemini Live  │ Vertex AI Live  │
│ (openai)     │ (openai-     │ (gemini)     │ (vertex-live)   │
│              │  webrtc)     │              │                 │
└──────────────┴──────────────┴──────────────┴─────────────────┘
```

## Providers and transports

| Provider | Model | Transport | Feature |
|----------|-------|-----------|---------|
| OpenAI | `gpt-realtime-2.1` | WebSocket | `openai` |
| OpenAI | `gpt-realtime-2.1` | WebRTC with Opus | `openai-webrtc` |
| Google Gemini Live | `gemini-live-1` (default); `gemini-3.1-flash-live-preview`; `gemini-3.8-live` and `gemini-3.8-live-extended-thinking`, both deprecated | WebSocket | `gemini` |
| Google Gemini Live Interactions | `gemini-live-1` (default) | REST create, then WebSocket | `gemini-interactions` |
| Vertex AI Live | `gemini-3.8-live` (deprecated) | WebSocket with OAuth2 (ADC) | `vertex-live` |
| LiveKit | any of the above | WebRTC bridge | `livekit` |
| Meta Muse Realtime Voice | `muse-realtime-voice-1.0` | WebSocket; no WebRTC, SIP or ephemeral tokens | `muse-voice` (Experimental) |

| Gemini Live model | Choose it for | Setup |
|-------------------|---------------|-------|
| `gemini-live-1` | The default (`gemini::DEFAULT_MODEL`), GA | Optional `RealtimeConfig::with_thinking_level`; tools declared `BLOCKING` without a level, `NON_BLOCKING` with one |
| `gemini-3.1-flash-live-preview` | Preview, superseded by `gemini-live-1` | Optional `RealtimeConfig::with_thinking_level` |
| `gemini-3.8-live` | Deprecated: built-in reasoning, and the Live model Vertex AI lists | No thinking level (not sent); tools declared `BLOCKING` |
| `gemini-3.8-live-extended-thinking` | Deprecated: configurable background reasoning (low, medium, high) | `RealtimeConfig::with_thinking_level(Effort::…)`; the model requires a level, and ADK sends `medium` unless you set one. Tools run non-blocking; tool calls are unverified, none reached the client in live tests |

Google lists `gemini-live-1` (GA 2026-12-16) as the replacement for 3.1 Flash Live Preview and
both 3.8 Live models, and it is the default of both transports. On Gemini Live its tools are
declared `BLOCKING` unless you set a thinking level, and `NON_BLOCKING` when you do: without a
level the model says nothing after the result of a call it ran non-blocking, and with one it
closes the socket with 1007 on a blocking declaration.

## Quick Start

```toml
[dependencies]
adk-realtime = { version = "3.1.0", features = ["openai"] }
```

### Low-level session

The program sends one text turn and prints the text reply. It needs the `openai` feature.

```rust
use adk_realtime::openai::OpenAIRealtimeModel;
use adk_realtime::{RealtimeConfig, RealtimeModel, ServerEvent};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = OpenAIRealtimeModel::new(std::env::var("OPENAI_API_KEY")?, "gpt-realtime-2.1");

    let config = RealtimeConfig::default()
        .with_instruction("You are a helpful assistant. Answer in one sentence.")
        .with_modalities(vec!["text".to_string()]);

    let session = model.connect(config).await?;
    session.send_text("Name one planet.").await?;
    session.create_response().await?;

    while let Some(event) = session.next_event().await {
        match event? {
            ServerEvent::TextDelta { delta, .. } => print!("{delta}"),
            ServerEvent::AudioDelta { .. } => { /* play audio */ }
            ServerEvent::ResponseDone { .. } => break,
            _ => {}
        }
    }
    println!();
    session.close().await?;
    Ok(())
}
```

### RealtimeAgent

`RealtimeAgent` implements `adk_core::Agent`, so `adk_runner::Runner` runs it like any other agent.
The example needs the `openai` feature.

```rust
use adk_realtime::RealtimeAgent;
use adk_realtime::openai::OpenAIRealtimeModel;
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = Arc::new(OpenAIRealtimeModel::new(std::env::var("OPENAI_API_KEY")?, "gpt-realtime-2.1"));

    let agent = RealtimeAgent::builder("voice_assistant")
        .model(model)
        .instruction("You are a helpful voice assistant.")
        .voice("alloy")
        .server_vad()
        .build()?;

    println!("built {}", adk_core::Agent::name(&agent));
    Ok(())
}
```

`RealtimeAgentBuilder::build` fails with `agent.duplicate_tool_name` when two registered tools
share a name.

## Transport guides

### Gemini Live

```toml
adk-realtime = { version = "3.1.0", features = ["gemini"] }
```

```rust
use adk_realtime::gemini::{GeminiLiveBackend, GeminiRealtimeModel};
use adk_realtime::{RealtimeConfig, RealtimeModel};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let backend = GeminiLiveBackend::studio(std::env::var("GOOGLE_API_KEY")?);
    let model = GeminiRealtimeModel::new(backend, "models/gemini-live-1");

    let session = model.connect(RealtimeConfig::default().with_instruction("You are concise.")).await?;
    session.close().await?;
    Ok(())
}
```

The Gemini Live, OpenAI Realtime, and LiveKit connects install `aws-lc-rs` as the process-level
rustls provider through `adk_core::ensure_crypto_provider()`, so an application that also
compiles `ring` (the `livekit` feature does) needs no setup; a provider the application
installed first is kept.
Gemini Live takes mono PCM16 input and returns 24 kHz mono PCM16 output. `send_audio` declares the
`AudioChunk`'s own sample rate, which Gemini resamples to its native 16 kHz; `send_audio_base64`
is for 16 kHz audio.

### Vertex AI Live

```toml
adk-realtime = { version = "3.1.0", features = ["vertex-live"] }
```

```rust
use adk_realtime::gemini::{GeminiLiveBackend, GeminiRealtimeModel};
use adk_realtime::{RealtimeConfig, RealtimeModel};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Application Default Credentials, for example from `gcloud auth application-default login`.
    let backend = GeminiLiveBackend::vertex_adc(std::env::var("GOOGLE_CLOUD_PROJECT")?, "us-central1")?;
    let model = GeminiRealtimeModel::new(backend, "gemini-3.8-live");

    let session = model.connect(RealtimeConfig::default()).await?;
    session.close().await?;
    Ok(())
}
```

`GeminiLiveBackend::Vertex { credentials, region, project_id }` takes credentials you built
yourself, and `gemini::build_vertex_live_url(region, project_id)` returns the endpoint.

### OpenAI WebRTC

```toml
adk-realtime = { version = "3.1.0", features = ["openai-webrtc"] }
```

```rust
use adk_realtime::openai::{OpenAIRealtimeModel, OpenAITransport};
use adk_realtime::{RealtimeConfig, RealtimeModel};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = OpenAIRealtimeModel::new(std::env::var("OPENAI_API_KEY")?, "gpt-realtime-2.1")
        .with_transport(OpenAITransport::WebRTC);

    let session = model.connect(RealtimeConfig::default()).await?;
    session.close().await?;
    Ok(())
}
```

`openai-webrtc` builds the Opus C library from source through `audiopus`, so `cmake` must be
installed. With cmake 4.0 or later, set `CMAKE_POLICY_VERSION_MINIMUM=3.5`.

### LiveKit bridge

```toml
adk-realtime = { version = "3.1.0", features = ["livekit", "openai"] }
```

`LiveKitRoomBuilder` is a typestate builder: `connect()` is available once `identity` is set.
`LiveKitConfig` keeps the API key and secret as `secrecy::SecretString` and redacts them in
`Debug` output.

```rust,ignore
use adk_realtime::livekit::{LiveKitConfig, LiveKitRoomBuilder};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = LiveKitConfig::new(
        "wss://your-server.livekit.cloud",
        std::env::var("LIVEKIT_API_KEY")?,
        std::env::var("LIVEKIT_API_SECRET")?,
    )?;

    let bundle = LiveKitRoomBuilder::new(config)
        .identity("my-agent")
        .name("Voice Agent")
        .room_name("session-room-123")
        .with_audio(24_000, 1)
        .connect()
        .await?;

    println!("joined {}", bundle.room.name());
    Ok(())
}
```

`LiveKitEventHandler::new(inner, audio_source, sample_rate, channels)` wraps an `EventHandler`
and publishes model audio to the room. `bridge_input(track, &runner)` feeds a participant's audio
track into a `RealtimeRunner`; `bridge_gemini_input` does the same at Gemini's 16 kHz.

> **Note:** `LiveKitEventHandler` hands speech to the room at the pace it plays, and the runner
> reads the next event only then. Speech that arrived before the user interrupted is therefore
> played to its end first: the bridge does not cut a reply short.

### Muse Realtime Voice

```toml
adk-realtime = { version = "3.1.0", features = ["muse-voice"] }
```

Muse Realtime Voice (`muse`) carries a whole voice conversation over one WebSocket: PCM16 at
24 kHz in both directions, the key in the handshake frame only. The voice model delegates work
it cannot do in conversation, and both delegation types run tools through
`adk_core::authorize_tool_call`:

| Delegation | What reaches the application | Adapter |
|------------|------------------------------|---------|
| `MuseDelegation::Client` | `DelegationCreated`, with no task text | `MuseDelegationBridge` runs the conversation as a governed `Runner` run and sends the answer as the delegation's commentary, then asks for a reply: Muse does not speak a commentary on its own |
| `MuseDelegation::Responses` | `ToolCall` for each function call of the Muse backend | `MuseToolDriver` runs each step's calls on an `LlmAgent` over `MuseToolModel`, returns each output, and lets the backend continue; the voice model speaks the answer |

A call held for approval keeps its delegation open and resumes through the runner's held-call
path (`resume`). `MuseVoiceMeter` meters session time at $0.02 a minute and the backend's tokens
from `delegation.response.done`; a capped run that cannot price the backend refuses the session
before it connects.

```rust,ignore
use adk_realtime::muse::{MuseDelegation, MuseVoiceConfig, MuseVoiceEvent, MuseVoiceSessions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = MuseVoiceConfig::new("You track orders. Be brief.")
        .with_voice("jade")
        .with_delegation(MuseDelegation::Client)
        .with_delegation_instructions("The backend looks up orders and delivery windows.");
    let session = MuseVoiceSessions::new(std::env::var("META_API_KEY")?).connect(config).await?;
    session.append_audio(&[0; 4_800]).await?;
    while let Ok(event) = session.next_event().await {
        match event {
            MuseVoiceEvent::DelegationCreated { delegation_id } => {
                session.send_result(&delegation_id, "Order 1042 arrives today.").await?;
            }
            MuseVoiceEvent::Closed { .. } => break,
            _ => {}
        }
    }
    Ok(())
}
```

## Mid-session context mutation

`RealtimeRunner::update_session` swaps instructions and tools without dropping the call:

```rust
use adk_realtime::RealtimeRunner;
use adk_realtime::config::{RealtimeConfig, SessionUpdateConfig};

async fn become_billing_agent(runner: &RealtimeRunner) -> adk_realtime::Result<()> {
    let update = SessionUpdateConfig(
        RealtimeConfig::default().with_instruction("You are now a billing specialist."),
    );
    runner.update_session(update).await
}
```

| Provider | Outcome |
|----------|---------|
| OpenAI | Updates the session in place with `session.update` (`ContextMutationOutcome::Applied`) |
| Gemini | Queues a transport resumption that runs when the session is idle (`ContextMutationOutcome::RequiresResumption`); a newer update replaces a pending one |

See [SESSION_MANAGEMENT.md](SESSION_MANAGEMENT.md) and the `openai_session_update` and
`gemini_context_mutation` examples.

## Session recovery

The runner does not reconnect on its own. With the `recovery` feature (Experimental), a
`RecoveryPolicy` and a provider's `RealtimeRecovery` hook opt a session in to recovery: when
its transport drops, or the provider announces a rotation, a `RecoverySupervisor` opens the
next generation of the same provider session and the runner carries on.

```rust
use std::sync::Arc;

use adk_realtime::recovery::{RealtimeRecovery, RecoveryPolicy};
use adk_realtime::{BoxedModel, RealtimeRunner};

fn supervised(model: BoxedModel, hook: Arc<dyn RealtimeRecovery>) -> adk_realtime::Result<RealtimeRunner> {
    RealtimeRunner::builder()
        .model(model)
        .recovery(RecoveryPolicy::new().with_max_attempts(5), hook)
        .build()
}
```

| Provider | Hook | Recovers through |
|----------|------|------------------|
| Gemini Live, Vertex AI Live | `GeminiLiveRecovery` (`gemini`) | Session resumption handles; `goAway` starts a rotation once the session is idle |
| GPT-Live sideband (SIP, WebRTC) | `LiveSidebandRecovery` (`openai-live`) | Reattaching the sideband; the meter and delivered events carry over |
| GPT-Live WebSocket, OpenAI Realtime, Muse Realtime Voice, LiveKit, WebRTC | none | No resumption handle, so they stay manual |

Tool calls in flight keep their call IDs and run once, a held call stays held, the meter and
spend cap carry over, a governance freeze stops recovery, and terminal errors — spend, auth,
an expired session — surface unchanged. See
[Session recovery](../docs/official_docs/realtime/recovery.md).

## Interruption

Turn detection decides whether the user's speech interrupts the model:

| Provider | Setting | On speech over a reply |
|----------|---------|------------------------|
| OpenAI | Server or semantic VAD (default) | The provider cancels the reply |
| OpenAI | `VadConfig::with_interrupt(false)` | The reply continues |
| Gemini Live | Automatic activity detection (default) | The provider cuts the reply; there is no setting to keep it |
| OpenAI, Gemini Live | `without_vad()` | Your application calls `interrupt()` |

```rust
use adk_realtime::{RealtimeConfig, VadConfig};

fn main() {
    let config = RealtimeConfig::default().with_vad(VadConfig::server_vad().with_interrupt(false));
    assert_eq!(config.turn_detection.unwrap().interrupt_response, Some(false));
}
```

> **Note:** `RealtimeConfig::interruption_detection` is not read yet. Choosing
> `InterruptionDetection::Manual` or `Automatic` changes no session.

Audio arrives faster than it plays, so stop your player when `SpeechStarted` arrives. The
runners tell OpenAI how much of the reply was heard, so the model does not take the rest as said:

| Transport | On an interruption |
|-----------|--------------------|
| OpenAI over WebSocket | The runner sends `conversation.item.truncate` for each reply not heard to its end |
| OpenAI over WebRTC, SIP | OpenAI plays the audio and truncates by itself; `interrupt()` also clears what it still has to play |
| Gemini Live | Nothing can be sent: Gemini keeps in its history all it had sent the client, heard or not |

The position is estimated as if audio plays when it arrives. A player that starts late or
pauses reports the real one:

```rust
use std::time::Duration;

use adk_realtime::RealtimeRunner;

/// Called by the player, which knows how many 24 kHz samples of the item it has output.
fn on_progress(runner: &RealtimeRunner, item_id: &str, samples: u64) {
    runner.report_playback(item_id, Duration::from_millis(samples / 24));
}
```

## Tool governance

`RealtimeAgent`, `RealtimeRunner`, and `IntegratedRealtimeRunner` (`integration` feature) dispatch
every tool call through `adk_core::authorize_tool_call`. `RealtimeAgent` reads the kill switch,
`ToolPolicy`, and confirmation from the run's `RunConfig` and runs the runner's plugin callbacks;
the runners take them from `tool_governance` on their builders, and without it govern under
`RunConfig::default()`. No runner runs a tool call outside the governed path.

| Behaviour | Rule |
|-----------|------|
| Kill switch | Each runner has one: `governance()` returns it, `governance(control)` on the builder shares one across runners. A freeze stops the next call of an open session, and `RealtimeRunner::run` ends with `governance.frozen` |
| Confirmation | `require_tool_confirmation(name)`, `require_tool_confirmation_for_all()` and `tool_confirmation_policy(policy)` on `RealtimeAgentBuilder` and both runner builders. A call that needs confirmation is decided by the governance config's handler, approvals or approval store; with none of them (and, for `IntegratedRealtimeRunner`, no session service to hold it in) the runner refuses it with a reason the model can speak |
| Tool timeout | `tool_timeout(duration)` answers a call that runs too long with an error; the default is five minutes |
| Malformed arguments | Arguments that are not valid JSON are answered with an error and the tool does not run |
| Tool and callback errors | The model receives the error's component, category, and code; `expose_tool_error_messages(true)` sends the full message |
| After-tool failure | An after-tool callback or plugin error withholds the result (`result_withheld`) |
| Result screening | `tool_result_screen(screen)` rewrites or withholds each result before the model sees it; a screen that cannot decide withholds the result |
| Authenticated identity | `IntegratedRealtimeRunnerBuilder::request_context(ctx)` runs every tool call as the identity the server authenticated: tool contexts answer `is_authenticated()` with `true` and `user_scopes()` with its scopes. Without it they report an unauthenticated user; a context for a user other than `identity`'s fails `build` |
| Run config in tool contexts | Every tool context answers `run_config()` with the governance config (`run_config()` on the runner) and `acting_context()` with the acting context the gate authorized the call under |
| Secrets in `Debug` | `OpenAIRealtimeModel` and `GeminiLiveBackend` redact their API key and credentials from `Debug` output |
| Governing agent | `agent_name(name)` on either runner builder names the agent calls are governed, metered and held under (default `realtime`); a surface running an existing agent's tools sets that agent's name, so its tool policy recognises them |
| Held calls | A call the governed path holds, or that a tool's delegate holds (an `AgentTool` whose agent held a call), is answered to the model as `confirmation_pending`, recorded in the session under the runner's agent name (`agent_name`, default `realtime`) and in the run's `ApprovalStore`, and surfaced as `ServerEvent::ToolConfirmationRequested`; `held_calls()` lists them and `resume_held_calls()` runs each one that has a decision under its original call ID. `RealtimeAgent` holds its own call when its delegate holds one and resumes decided calls at the start of a run |
| Approval binding | A held call's request names the runner's acting agent and the tool's origin: an ADK tool's `Tool::origin()`, or for a native handler `REALTIME_HANDLER_ORIGIN` (`realtime`) with a digest of its `ToolDefinition` (`ToolDefinition::handler_origin`), so an approval never covers another agent's call, a `Tool` of the same name, or a handler redefined since |
| Concurrent dispatch | Tools run beside the event stream on every runner, so audio, transcripts and interruptions go on while they work, and one response is requested once every result is in. An ADK tool runs beside others, up to `max_concurrent_tools`, only when it is read-only, concurrency-safe and in no batch; any other runs alone, in the model's order, and a tool's `resource_lane` is honoured. `IntegratedRealtimeRunnerBuilder::concurrent_tool_dispatch(false)` runs each inside `next_event` instead. A tool that is running when the user interrupts continues, and one that is running when the session ends or fails finishes and is recorded, but its result is not sent. A tool that panics is answered with an error |
| Waiting for results | On the deprecated `gemini-3.8-live` a tool is declared `BLOCKING`, so the model answers with the result in the turn that called it; `ToolDefinition::with_behavior(ToolBehavior::NonBlocking)` lets the conversation continue while a tool runs. `gemini-3.8-live-extended-thinking` accepts only non-blocking tools; other models keep their own default |
| Metering | With a `spend_ledger` in the governance config, every response reserves a hold (the run's `LlmSpendEstimate`) when it starts and commits its cost when it ends: `RealtimeUsage::from_response` reads OpenAI's `response.usage` or Gemini's `usageMetadata`, `realtime_pricing(RealtimePricing)` prices it, and without pricing the estimate is committed. A refused hold ends the session with `RealtimeError::SpendRefused`. `RealtimeAgent` yields the usage on an event at each response's end |
| Output guardrails | `output_guardrails(GuardrailSet)` (feature `guardrails`) screens each completed turn as `LlmAgent` screens final text: a transform replaces the persisted text; a block interrupts the response, persists nothing of the turn and reports `RealtimeError::OutputBlocked` (the agent ends the run with the guardrail's error) |

## RealtimeAgent builder

| Method | Description |
|--------|-------------|
| `instruction(str)`, `instruction_provider(fn)` | Static or dynamic system instruction |
| `global_instruction(str)`, `global_instruction_provider(fn)` | Global instruction, prepended |
| `tool(Arc<dyn Tool>)`, `toolset(Arc<dyn Toolset>)` | Register tools |
| `sub_agent(Arc<dyn Agent>)` | Register a sub-agent for handoff |
| `before_agent_callback`, `after_agent_callback` | Agent callbacks |
| `before_tool_callback`, `after_tool_callback` | Tool callbacks |
| `tool_timeout`, `tool_result_screen`, `expose_tool_error_messages` | See [Tool governance](#tool-governance) |
| `voice(str)` | Voice, such as `"alloy"` |
| `server_vad()`, `vad(VadConfig)` | Server-side VAD with defaults, or custom VAD |
| `modalities(vec)` | Output modalities, such as `["audio"]` or `["text"]`. Unset, the provider's default applies: audio with a transcript on OpenAI and Gemini Live |
| `transcription()` | Transcribe the user's speech (and, on Gemini Live, the model's), so spoken turns are saved |
| `on_audio`, `on_transcript`, `on_speech_started`, `on_speech_stopped` | Event callbacks |
| `max_concurrent_tools(n)` | How many tools of a session may run at once (4 by default), among those that allow it; any other runs alone |
| `avatar(AvatarConfig)`, `avatar_provider(provider)` | Video avatar (`video-avatar`): the model's speech goes to your `AvatarProvider` instead of the event stream |

`RealtimeAgent` takes the run's text message and answers in speech. It has no microphone input
and does not replay the session's history to the provider: stream a caller's audio, and handle
their interruptions, with `RealtimeRunner` or `IntegratedRealtimeRunner`. Speech arrives as
partial events, and each reply is stored in the session once, as a WAV.

Under `Runner`, the agent saves each of the user's spoken turns (with `transcription()`) as a
user event ahead of the model's reply: on OpenAI when its transcript completes, on Gemini Live,
which never completes a transcript, when the model's reply starts or ends. Each reply is saved
under its own event id, also on Gemini Live, which streams replies without an item id. A
session the provider closes with a failure code — Gemini Live closes with 1007 on a setup it
refuses — ends the run with `model.realtime.session_closed`, carrying the code and the
provider's reason.

## Events

| Server event | Description |
|--------------|-------------|
| `SessionCreated`, `SessionUpdated` | Session established or updated |
| `AudioCommitted`, `AudioCleared` | Input audio buffer committed or cleared |
| `ItemCreated` | Conversation item created |
| `OutputItemAdded`, `OutputItemDone` | Response output item added or completed |
| `AudioDelta`, `AudioDone` | Output audio chunk, end of output audio |
| `TextDelta`, `TextDone` | Text response chunk, end of text |
| `TranscriptDelta`, `TranscriptDone` | Transcript of the output audio |
| `InputTranscriptDelta`, `InputTranscriptCompleted` | Transcript of the user's input audio |
| `FunctionCallDelta`, `FunctionCallDone` | Tool call arguments, completed tool call |
| `ResponseCreated`, `ResponseDone` | Response started, response completed |
| `ToolConfirmationRequested` | A tool call held for a confirmation decision (emitted by the integrated runner, not a provider) |
| `SpeechStarted`, `SpeechStopped` | VAD detected speech or silence (OpenAI `speech_started` / `speech_stopped`, Gemini Live `voiceActivity`) |
| `RateLimitsUpdated` | Rate limit information |
| `Error` | Provider error |
| `Unknown` | An event type this version does not model |

| Client event | Description |
|--------------|-------------|
| `AudioDelta` | Append audio to the input buffer |
| `InputAudioBufferCommit`, `InputAudioBufferClear` | Commit or clear the input buffer |
| `ConversationItemCreate` | Send a text message or tool response |
| `ResponseCreate`, `ResponseCancel` | Request or cancel a response |
| `ConversationItemTruncate` | Cut an interrupted reply to what was heard (OpenAI over WebSocket); the runners send it |
| `OutputAudioBufferClear` | Stop the speech OpenAI still has to play (WebRTC, SIP); `interrupt` sends it |
| `SessionUpdate` | Update the session configuration |
| `Message` | A message with `adk_core` roles and parts |
| `UpdateSession` | Mid-session instruction and tool update for the runner to intercept; never serialized to the provider |

## Audio formats

| Encoding | Sample rate | Provider |
|----------|-------------|----------|
| PCM16 mono | 24 kHz | OpenAI input and output, Gemini output |
| PCM16 mono | 16 kHz natively; any rate the `AudioChunk` declares | Gemini input |
| G.711 µ-law, A-law | 8 kHz | OpenAI over WebSocket or SIP, set with `input_audio_format` and `output_audio_format` |
| Opus | 24 kHz mono | OpenAI WebRTC |

## Feature flags

| Feature | Enables | Requires |
|---------|---------|----------|
| `openai` | OpenAI Realtime API over WebSocket | |
| `gemini` | Gemini Live API over WebSocket | |
| `gemini-interactions` | Gemini Live Interactions (`gemini::interactions`): `gemini-live-1` as a stateful interaction, created over REST and attached over WebSocket; `GeminiInteractionsModel` and `GeminiInteractionsSession` behind `RealtimeModel` and `RealtimeSession`, token metering per session at `gemini-live-1`'s prices (`InteractionsPricing`), stale tool results dropped, the reconnection signal surfaced; Experimental | |
| `vertex-live` | Vertex AI Live API with ADC (implies `gemini`) | GCP credentials |
| `openai-live` | OpenAI GPT-Live (`openai::live`): `LiveSessions`, `LiveSession` and `OpenAILiveModel`, speech eagerness and caller audio to the Responses backend, `gpt-live-1.2` browser video with sharing sync and video metering, context appends, duration and decision-token metering per session (`LiveMeter`, on the client's clock, across sideband reattaches), `close_on_freeze`, store, fork and reconnect, browser WebRTC session creation with a `DataChannelPolicy` and standby, the `LiveSideband`, Decisions delegation and transcript triggers read as `DecisionResponse`s, SIP calls in and out with DTMF on the `telephony` traits, the `DelegationBridge` into a governed `Runner` run, and the `LiveResponsesDriver` that runs the calls a Responses backend leaves to the client as governed runs (implies `openai`, `telephony`); Experimental | |
| `openai-webrtc` | OpenAI WebRTC transport with Opus (implies `openai`) | cmake |
| `muse-voice` | Meta Muse Realtime Voice (`muse`): `MuseVoiceSessions`, `MuseVoiceSession` and `MuseVoiceModel`, client delegation through `MuseDelegationBridge` and Responses delegation through `MuseToolDriver`, both as governed runs, session-time and delegated-token metering (`MuseVoiceMeter`) (implies `telephony`). Experimental | a Meta API key |
| `livekit` | LiveKit WebRTC bridge | a LiveKit server |
| `telephony` | Provider-neutral call control (`CallControl`, `CallAnswerer`, `OutboundDialer`), `hang_up_on_freeze`, and the call-control tools | |
| `openai-sip` | OpenAI Realtime SIP: webhook verification, accept, reject, refer, hang up, and a session attached to a call (implies `openai`, `telephony`) | an OpenAI SIP trunk |
| `livekit-sip` | LiveKit SIP over the server API: trunks, dispatch rules, `participant_joined` webhooks, outbound calls, transfer, hang up (implies `telephony`; no WebRTC stack) | a LiveKit server with SIP |
| `video-avatar` | Avatar configuration and the `AvatarProvider` trait | |
| `heygen-avatar` | HeyGen's streaming avatar. HeyGen has retired its API, so the provider refuses every session; its successor, [LiveAvatar](https://docs.liveavatar.com/docs/interactive-avatar-migration-guide), is not implemented (implies `video-avatar`, `livekit`) | |
| `did-avatar` | D-ID Realtime Agents provider: the avatar answers with D-ID's own model and voice and never speaks the agent's words (implies `video-avatar`) | |
| `integration` | `IntegratedRealtimeRunner`: sessions, memory, and plugins around `RealtimeRunner` | |
| `guardrails` | Output guardrails on the model's text and transcripts (`adk-guardrail`) | |
| `scripted` | `ScriptedRealtimeModel`: a provider-free model that answers each client action from a script, for tests | |
| `recovery` | Opt-in session recovery (`recovery`): `RecoverySupervisor`, `RealtimeRunnerBuilder::recovery`, the `RealtimeRecovery` hook and a bounded `RecoveryPolicy`; with `gemini` the Gemini Live hook, with `openai-live` the GPT-Live sideband hook; Experimental | |
| `record-payloads` | Quotes provider frames in OpenAI schema-drift warnings; without it they are redacted | |
| `full` | `openai`, `gemini`, `vertex-live`, `livekit` | |
| `full-webrtc` | `full` and `openai-webrtc` | cmake |

No feature is enabled by default.

## Examples

```bash
# OpenAI mid-session context mutation
cargo run -p adk-realtime --example openai_session_update --features openai

# Gemini mid-session context mutation (session resumption)
cargo run -p adk-realtime --example gemini_context_mutation --features gemini

# Vertex AI Live voice assistant and tools (ADC and a GCP project)
cargo run -p adk-realtime --example vertex_live_voice --features vertex-live
cargo run -p adk-realtime --example vertex_live_tools --features vertex-live

# LiveKit bridge with OpenAI or Gemini (a LiveKit server)
cargo run -p adk-realtime --example livekit_bridge --features "livekit,openai"
cargo run -p adk-realtime --example livekit_gemini_bridge --features "livekit,gemini"

# OpenAI WebRTC (cmake)
CMAKE_POLICY_VERSION_MINIMUM=3.5 cargo run -p adk-realtime --example openai_webrtc --features openai-webrtc

# Video avatars
cargo run -p adk-realtime --example heygen_avatar --features heygen-avatar
cargo run -p adk-realtime --example did_avatar --features did-avatar
```

## Testing

```bash
cargo nextest run -p adk-realtime
cargo nextest run -p adk-realtime --features full
CMAKE_POLICY_VERSION_MINIMUM=3.5 cargo nextest run -p adk-realtime --features openai-webrtc

# Integration tests that need credentials are #[ignore]
cargo test -p adk-realtime --features vertex-live -- --ignored
```

## License

Apache-2.0

## Part of ADK-Rust

This crate is part of the [ADK-Rust](https://github.com/zavora-ai/adk-rust) framework for building AI agents in Rust.
