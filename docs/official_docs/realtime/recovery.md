# Session Recovery

> **Note:** Session recovery is Experimental behind the `recovery` feature (`STABILITY.md`,
> Feature Carve-Outs).

A voice session lives for minutes to hours, and its transport drops: a load balancer recycles
a socket, a provider rotates a connection, a network blips. By default `RealtimeRunner` does
not reconnect — the run ends, `EventHandler::on_disconnect` runs, and the application decides
what to do. Recovery is opt-in: a `RecoveryPolicy` and a provider's `RealtimeRecovery` hook
let a `RecoverySupervisor` resume the same provider session and carry on.

```toml
[dependencies]
adk-realtime = { version = "3.1.0", features = ["gemini", "recovery"] }
```

```rust
use std::sync::Arc;

use adk_realtime::RealtimeRunner;
use adk_realtime::gemini::{GeminiLiveBackend, GeminiRealtimeModel};
use adk_realtime::recovery::{GeminiLiveRecovery, RecoveryPolicy};

async fn run_call(api_key: String) -> adk_realtime::Result<()> {
    let model = GeminiRealtimeModel::new(
        GeminiLiveBackend::studio(api_key),
        "models/gemini-3.1-flash-live-preview",
    );
    let runner = RealtimeRunner::builder()
        .model(Arc::new(model))
        .instruction("You are the clinic's booking assistant.")
        .recovery(RecoveryPolicy::new(), Arc::new(GeminiLiveRecovery::new()))
        .build()?;
    runner.connect().await?;
    runner.run().await?;
    if let Some(status) = runner.recovery().and_then(|handle| handle.status()) {
        tracing::info!(recoveries = status.recoveries, "call ended");
    }
    Ok(())
}
```

## Which providers recover

A provider recovers only where its transport can resume the session; reconnecting anything
else would silently start a new conversation.

| Provider | Feature | Hook | Recovers through |
|----------|---------|------|------------------|
| Gemini Live, Vertex AI Live | `gemini`, `vertex-live` | `GeminiLiveRecovery` | Session resumption handles; `goAway` starts a planned rotation once the session is idle |
| GPT-Live sideband (SIP, WebRTC) | `openai-live` | `LiveSidebandRecovery` | Reattaching the sideband; see [Telephony](telephony.md#keeping-the-sideband-attached) |
| GPT-Live WebSocket | `openai-live` | none | The primary socket has no resumption handle: when it drops, the session ends |
| OpenAI Realtime, Muse Realtime Voice, LiveKit, OpenAI WebRTC | `openai`, `muse-voice`, `livekit`, `openai-webrtc` | none | No resumption handle |

## The policy

Every wait, retry and queue is bounded.

| Bound | Default | Meaning |
|-------|---------|---------|
| `with_max_attempts` | 3 | Attempts after one transport loss; `0` recovers nothing |
| `with_max_recoveries` | 16 | Recoveries over the session's life; planned rotations do not count |
| `with_backoff(initial, ceiling)` | 250 ms, 5 s | The wait doubles per attempt up to the ceiling; each wait is between half and all of it |
| `with_attempt_timeout` | 15 s | One attempt to open the replacement |
| `with_close_timeout` | 2 s | Detaching or closing one session |
| `with_write_timeout` | 10 s | One write forwarded to the provider |
| `with_max_queued_writes` | 64 | Tool outputs, text and response requests held while reconnecting |

## How a recovery runs

Each provider session the supervisor reads is a *generation*. When a generation ends, the
hook classifies the end; a recoverable one starts an attempt after the backoff.

1. **Classify.** The hook decides `Recover` or `Terminal` from the close code or error. Spend,
   auth, config, tool, output-guardrail and audio-format errors are terminal whatever the
   hook says.
2. **Detach.** A hook that requires it (both shipped hooks do) lets go of the old transport
   first, so two transports never control the session at once.
3. **Attempt.** The hook opens the replacement within the attempt timeout, in the model call
   scope the session was connected in, so it is metered and capped as the first connection
   was.
4. **Install.** The replacement becomes the next generation, and the writes held meanwhile
   reach it in order.
5. **Stop.** A terminal end, the attempt bound, a close or a governance freeze stops the
   supervisor; the stream then ends as it would have without recovery, with the provider's
   own error.

Readers see one session throughout: `session_id()` stays the first generation's, and
`RecoveryHandle::status()` (or `watch()`) reports the generation, phase, attempt and
outcome.

## What is preserved

| Preserved | How |
|-----------|-----|
| The session ID callers see | `session_id()` stays the first generation's |
| Tool calls in flight | Their outputs reach the next generation under their original call IDs, and a replayed call is never authorized or run again — suppressed while it runs, answered again with its recorded output once answered |
| Held calls | A call held for approval stays held: a replay is answered with the held answer, and no second approval request is recorded |
| Tool outputs, text and response requests | Held while reconnecting and delivered in order |
| Metering and spend caps | The runner's meter sits above the supervisor and is never reset; a GPT-Live sideband's meter belongs to the session |
| Governance | A frozen kill switch stops recovery and abandons an attempt in progress |
| Terminal errors | An expired session, a refused spend or a rejected key surfaces unchanged and is never retried |

| Not preserved | Why |
|---------------|-----|
| Audio, video and buffer writes made while reconnecting | Dropped and counted in `RecoveryStatus::dropped_writes`: speech that reached no session cannot be replayed into a later one |
| A Gemini Live turn in progress | Gemini issues no handle while it generates, so the session resumes from the handle before the turn |
| A Gemini Live tool call awaiting its output | Gemini issues no handle during a tool call, so the loss is not recovered (`RecoveryOutcome::CallsInFlight`) rather than running the call twice or losing its output |

## Planned rotation

A provider that announces a connection's end — Gemini Live sends `goAway` with the time
left — gets a planned rotation: the supervisor opens the next generation once the session is
idle, with no response in progress and no tool call awaiting its output, and never cuts one.
`RecoveryHandle::rotate()` asks for one, for example before a maintenance window.

## Supervising a session yourself

`RecoverySupervisor` implements `RealtimeSession`, so it stands wherever the session did.
`RecoverySupervisor::connect` connects a model and supervises its session; `RecoveringModel`
supervises every session a model connects, which is what the runner builder uses.

```rust
use std::sync::Arc;

use adk_realtime::recovery::{GeminiLiveRecovery, RecoveryPolicy, RecoverySupervisor};
use adk_realtime::{BoxedModel, RealtimeConfig, RealtimeSession, ServerEvent};

async fn listen(model: BoxedModel, config: RealtimeConfig) -> adk_realtime::Result<()> {
    let policy = RecoveryPolicy::new().with_max_attempts(5);
    let session =
        RecoverySupervisor::connect(model, config, Arc::new(GeminiLiveRecovery::new()), policy)
            .await?;
    session.send_text("What's on my calendar today?").await?;
    session.create_response().await?;
    while let Some(event) = session.next_event().await {
        if let ServerEvent::TranscriptDelta { delta, .. } = event? {
            tracing::debug!(transcript.len = delta.len(), "model speaking");
        }
    }
    Ok(())
}
```

## Writing a hook

A provider's hook implements `RealtimeRecovery`:

| Method | Decides | Default |
|--------|---------|---------|
| `classify` | Whether an ended generation is recovered or ends the stream | required |
| `observe` | Requests a provider makes through events, such as a planned rotation | reads nothing |
| `requires_detach_before_attach` | Whether the old transport is let go of before the replacement opens | `true` |
| `preserves_in_flight_calls` | Whether the replacement still expects the outputs of calls the old generation issued | `false` |
| `recover` | Opens the replacement session, as an `Attachment` | required |

An `Attachment` without a detach is retired with the session's own `close`; a transport whose
`close` ends the provider session — a GPT-Live sideband sends `session.close` — sets a detach
that drops the socket alone.

A transport that keeps the conversation on the provider's side and reattaches by its ID, such
as the Gemini Interactions API, plugs in the same way: `classify` returns `Terminal` for an
expired or deleted interaction, so it surfaces unchanged; `preserves_in_flight_calls` returns
`true` where the interaction holds a pending call until its output arrives; `recover` attaches
to the same interaction ID; and the detach disconnects the old stream without deleting the
interaction.

## See also

- [Architecture](architecture.md) — the event loop the supervisor sits under
- [Telephony](telephony.md) — keeping a GPT-Live SIP call's sideband attached
- [Tools](tools.md) — the governed path every call takes, recovered or not
