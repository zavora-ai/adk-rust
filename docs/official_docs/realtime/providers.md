# Realtime Providers

ADK-Rust speaks OpenAI Realtime, OpenAI GPT-Live, Meta Muse Realtime Voice, Gemini Live and Gemini
Live Interactions behind the same `RealtimeModel` interface, so an application can offer several and switch per session. This page covers the models, voices,
endpoints, and auth.

## OpenAI Realtime

```rust
use adk_realtime::model::BoxedModel;
use adk_realtime::openai::OpenAIRealtimeModel;
use std::sync::Arc;

fn openai_model() -> anyhow::Result<BoxedModel> {
    Ok(Arc::new(OpenAIRealtimeModel::new(std::env::var("OPENAI_API_KEY")?, "gpt-realtime-2.1")))
}
```

| Model | Use |
|-------|-----|
| `gpt-realtime-2.1` | Speech-to-speech conversations; the catalog default (`adk_model::catalog::OPENAI_REALTIME_DEFAULT`) |
| `gpt-realtime-translate` | Translation, on its own endpoint (`/v1/realtime/translations`); see the [`live_translation` example](examples.md#live_translation) |

- **Transport**: WebSocket (`openai` feature) or WebRTC (`openai-webrtc`, needs `cmake`).
  WebRTC mints an ephemeral key with `POST /v1/realtime/client_secrets` for a session built
  from the `RealtimeConfig`, exchanges SDP with `POST /v1/realtime/calls`, and carries audio
  as Opus over UDP from the interface that routes to OpenAI; events use the `oai-events`
  data channel.
- **Audio**: 24 kHz PCM16 in and out, or G.711 μ-law or A-law at 8 kHz over WebSocket and SIP,
  set with `RealtimeConfig::input_audio_format` and `output_audio_format`. The WebRTC transport
  carries Opus and refuses G.711.
- **Turn detection**: server VAD with `with_server_vad()`, semantic VAD with
  `VadConfig::semantic_vad()`, and none with `without_vad()`: `commit_audio` then ends the
  user's turn and `create_response` asks for the answer. With `with_interrupt(false)` a reply
  goes on while the user speaks.
- **Voices**: `marin`, `alloy`, and the other OpenAI voices; set with
  `RealtimeConfig::with_voice("marin")`.
- **Auth**: `OPENAI_API_KEY`. The key stays on your server.

## OpenAI GPT-Live

> **Note:** GPT-Live is Experimental behind the `openai-live` feature (`STABILITY.md`,
> Feature Carve-Outs); its API is weeks old and its event names have changed once.

GPT-Live listens and talks at the same time and decides on its own when to speak. It runs no
tools in the session: it delegates tasks, and the application answers with context appends.

```rust
use std::sync::Arc;

use adk_core::{SessionId, UserId};
use adk_realtime::openai::live::{DelegationBridge, LiveConfig, LiveSessions};
use adk_runner::Runner;

async fn answer_calls(runner: Arc<Runner>) -> anyhow::Result<()> {
    let live = Arc::new(
        LiveSessions::new(std::env::var("OPENAI_API_KEY")?)
            .connect(LiveConfig::new("You track orders. Delegate every order lookup.").with_store(true))
            .await?,
    );
    let bridge = Arc::new(DelegationBridge::new(
        runner,
        UserId::try_from("caller-42")?,
        SessionId::try_from("call-7")?,
    )?);
    let delegations = bridge.attach(live.clone());
    while let Ok(event) = live.next_event().await {
        // Play LiveEvent::OutputAudio; the bridge follows the same events.
        let _ = event;
    }
    delegations.await?;
    Ok(())
}
```

| Model | Use |
|-------|-----|
| `gpt-live-1.2` | The default (`adk_model::catalog::OPENAI_LIVE_DEFAULT`) |
| `gpt-live-1.1` | Data-residency deployments: OpenAI documents US and EU residency for `gpt-live-1` and `gpt-live-1.1` only |
| `gpt-live-1` | Deprecated: shuts down on 2027-06-01; move to `gpt-live-1.1` (`adk_model::catalog` lists the replacement) |

| Price | Per minute, billed per second |
|-------|-------------------------------|
| Active | $0.05 |
| Standby | $0.02 |
| Shared video (`gpt-live-1.2`) | $0.02 more, while the caller shares |
| Responses or Decisions backend | the backend model's own token rates, billed separately |

With the umbrella crate, enable `openai-live` (Experimental, in no tier):

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["openai-live"] }
```

| Piece | What it does |
|-------|--------------|
| `LiveSessions` | Opens sessions on `wss://api.openai.com/v1/live/sessions`, or the `us.` and `eu.` residency hosts (`OPENAI_LIVE_US_URL`, `OPENAI_LIVE_EU_URL`) |
| `LiveConfig` | `session.start`: model, instructions (at most 16,384 estimated tokens), voice (`Voice::Named` or `Voice::Custom`), audio format (`LiveAudioFormat`: PCM16 at 24 or 16 kHz, G.711 μ-law or A-law), startup history (`LiveMessage`, at most 128 messages and 8,192 estimated tokens), `safety_identifier` (`with_end_user`), `store`, client, Responses (`ResponsesBackend`) or Decisions (`DecisionsBackend`) delegation, transcript triggers (`TranscriptTrigger`), and `SpeechEagerness` |
| `LiveSession` | Input audio, context appends (`append_context`, at most 500 estimated tokens each), `mute_input`, `play_fixture`, `update_delegation`, `video_sharing_changed`, `request_close`, `close_on_freeze`, and `LiveEvent`s; `subscribe` returns a `LiveSubscription` to every event but output audio |
| `OpenAILiveModel` | GPT-Live as a `RealtimeModel`, so `LiveSession` serves as a `RealtimeSession` |
| `LiveMeter` | Meters active, standby and shared-video time, and the decision tokens Live asks of OpenAI Decisions, in the run's spend ledger and budget |
| `LiveSessions::fork`, `reconnect`, `download_recording` | Continue a stored session, or seed a new one from a `TranscriptBuffer`; fetch a stored session's stereo WAV |
| `DelegationBridge` | Runs each client delegation as a governed `Runner` run and speaks its result |
| `LiveResponsesDriver`, `LiveResponsesModel` | Under Responses delegation, runs the calls the backend leaves to the client as governed `Runner` runs and sends each result back as its output item |
| `LiveSessions::create_webrtc` | Creates a browser's WebRTC session from its SDP offer (`WebRtcOffer`), forwarded unchanged; returns the SDP answer and the session |
| `DataChannelPolicy` | What the browser may send and receive on the `oai-events` data channel; by default it sends only mute, unmute and close |
| `LiveDecision`, `ForceDelegation` | Each `decision.event` read against the session's questions as an `adk_core::DecisionResponse` with `Readout::Native`; `ForceDelegation` sends `response.create` once per utterance when a predicate passes the application's threshold, only for the caller's current utterance — a late decision for an earlier one, or one for an unknown transcript delta, never fires — and a new utterance starts only after Live said at least four words or the caller was silent for a second, so a backchannel does not split one request |
| `incoming_live_call`, `LiveSipCall`, `LiveSipDialer`, `SipTrunk` | SIP calls: inbound accept, decline, transfer and hang up; outbound dialling through your trunk; DTMF and call progress on the sideband ([Telephony](telephony.md#openai-gpt-live-sip)) |
| `LiveSideband` | The server's connection to a session a browser or a call carries (`/attach`): the same `LiveEvent`s and controls, the replay of each attach deduplicated by event ID, and `LiveEvent::ReflectedAudio`; `with_meter` meters the session across attaches |

- **Behind the realtime traits**: `send_text` becomes a session-wide thinking append and an
  instruction-only `mutate_context` an instructions append. `commit_audio`, `clear_audio`,
  `create_response`, `interrupt`, `send_tool_response` and `send_video_frame` return
  `RealtimeError::ProviderError`, and a `RealtimeConfig` that declares tools is refused.
  `OpenAILiveModel::answers_on_its_own` is `true`, so `RealtimeAgent` sends the user's typed
  text without asking for a response. `RealtimeAgent` closes the session on every path that
  ends the run, an error included, and when a runner drops its stream after the first error.
- **Delegation**: a client delegation carries no task text, so the bridge sends the run the
  conversation: the first delegation's run gets the conversation so far, and each later one
  the conversation since the previous delegation, as the earlier runs' messages are in the
  ADK session already. The run's root agent acts as the runner's configured principal, or
  as the Live session's acting agent with `DelegationBridge::with_acting_context`.
  `authorize_tool_call` decides every tool of the run. A held call is reported to Live as
  waiting for approval, the Live delegation stays open, and `DelegationBridge::held` lists
  it; `DelegationBridge::resume(delegation_id, approval)` runs the runner's held-call path
  with the decision — the call is never authorized as a new one — and speaks the result.
  The caller's next utterance is steered into the newest run (`Runner::steer`); one a run
  returns unread reaches the next delegation's message. Parallel delegations each speak
  their result, `DelegationBridge::stop` discards the results of the runs in flight and
  drops held delegations, and each result goes back as one commentary append of at most 500
  estimated tokens. When Live announces camera frames with a client delegation (`video_frame_count`),
  the bridge waits up to two seconds for them (`FrameAssembler` puts the chunks back
  together) and passes them to the run as image parts. GPT-Live 1.2's guide says client
  delegations receive no frames, so nothing depends on their arriving.
- **Responses delegation**: the backend runs hosted tools itself and leaves function calls,
  custom tool calls, MCP approval requests, computer, shell and apply-patch calls and client
  tool search to the application, inside `LiveEvent::ResponseEvent`. `LiveResponsesDriver`
  collects each finished item from the inner `response.output_item.done` and, when the
  backend's response is done, runs its calls as one `Runner` run of an `LlmAgent` on
  `LiveResponsesModel`, whose turn is those calls, optionally as the Live session's acting
  agent (`LiveResponsesDriver::with_acting_context`): `authorize_tool_call` decides each one as
  in any run, and an MCP approval request is approved only when its call is authorized. Each
  result or refusal goes back with `response.item.create` as the matching output item, and
  `response.create` follows the response's last answer. Runs go one at a time, and each
  driver needs its own ADK session: a second driver on the same session is refused, and
  drivers that share one `LiveResponsesModel` keep their calls and results apart.
  Images to the backend are not sent: the item that carries one is not documented.

  | Case | What the driver does |
  |------|----------------------|
  | A call is held for approval | Answers the response's other calls, tells Live through a thinking append that the task waits for approval, and lists the call in `held()`. `resume(call_id, approval)` runs the runner's held-call path — the call is never authorized as a new call — and sends its result to the backend; a call still held after `with_hold_timeout` (ten minutes by default) is answered as not approved in time |
  | A computer call is refused, or returns no screenshot | Answers it with a blank placeholder screenshot and a developer message saying why, so the backend continues |
  | Live rejects an answer (`error` naming its event) | Logs the error code, drops the turn's open calls and tells Live through a thinking append that the task failed, instead of waiting |
  | A hosted `mcp` tool | Sent with `require_approval: "always"` when it sets none, so each call comes back as an approval request the governed path decides; any other value is refused unless `ResponsesBackend::allow_ungoverned_hosted_tools` is set |
  | A `local_shell` or `programmatic_tool_calling` tool | Refused before sending: the driver has no answer for their items |

  `LiveResponsesDriver::with_meter` commits each backend response's token usage from its
  nested `response.done`, with a receipt naming the backend model. Live starts backend calls
  itself, so the usage is committed after the fact: spend the scope refuses is still
  recorded past the cap with `ModelCallScope::commit_unreserved`, the ledger already over it
  included, and the session is then closed. An unpriced backend model is recorded as units
  and a receipt without a cost, and the session closes when a cost cap is set.
- **Decisions**: `LiveDelegationMode::Decisions` has OpenAI Decisions answer fixed
  questions for each delegation, and `LiveConfig::with_triggers` asks questions of the
  caller's or Live's transcript (at most two triggers, one per transcript;
  `LiveSession::set_triggers` replaces them, and an empty list removes them). Questions are
  the shared `NamedQuestion` kinds — binary, choice (2–255 options), score (2–10 levels) and
  `openai` extensions — 1 to 64 per set with unique names, checked before sending. Each
  `decision.event` becomes `LiveEvent::Decision`, one answer per question in question order,
  with a receipt naming the requested and served model and the token usage; decisions can
  arrive out of order. A trigger answer is advisory and authorizes nothing. A fork or a
  sideband reads decisions only once it knows the questions (`LiveSideband::with_config`,
  `reconnect`'s configuration); otherwise they arrive as `LiveEvent::Other`. An attached
  `LiveMeter` commits every completed decision's tokens as the session reads it, unknown
  questions included, with an `openai-decisions` receipt, at `gpt-6-luna`'s prices on the
  Decisions endpoint — $0.10 per million input tokens, $0.01 cached, output free — or those
  of `LiveMeter::with_decision_pricing`. Live asks before the client hears of it, so the
  tokens are committed after the fact; when the ledger refuses them, the session's open hold
  carries them and the session closes, and tokens read after the session's last commit are
  recorded without a reservation.
- **Speech eagerness and caller audio** (`gpt-live-1.2`): `LiveConfig::with_speech_eagerness`
  sets how readily Live replies when the caller pauses — `Low`, `Medium` (the API's default)
  or `High`; OpenAI recommends `Low` when Live answers during the caller's pauses. It is
  fixed for the session, and `LiveSessionInfo::speech_eagerness` reads it back from
  `session.started`, `None` from an older snapshot. `ResponsesBackend::include_input_audio`
  sends each delegated request up to 15 s of the caller's latest turn besides the transcript;
  the backend model must take audio input, such as `gpt-6.3-astra`. It is fixed at creation:
  `update_delegation` and a fork refuse a backend that sets it, even to `false`, before
  sending. A fork inherits both. `OPENAI_LIVE_VOICES` lists the 48 built-in voices, `yomna`
  and `nader` among them; `Voice::Named` takes any other name the API accepts.
- **Reconnect**: GPT-Live has no resume handle. `LiveSessions::reconnect` forks a stored
  session and otherwise starts a new one seeded with the transcript; a late result of the
  earlier session's delegation goes to the new session without a delegation ID
  (`LiveSession::append_result`).
- **Metering**: $0.05 per active minute and $0.02 per standby minute, per second, and on
  `gpt-live-1.2` $0.02 more per minute while video is shared (`DurationPricing::gpt_live_for`
  prices by model; two active minutes with one minute of video cost $0.12). The meter
  belongs to the session, not to a socket:

  | Behaviour | Detail |
  |-----------|--------|
  | Reservation | On its own clock, every five seconds, ten seconds ahead of the session time it counts, so a cap holds however rarely Live reports usage |
  | Commit | Live's running totals, once a minute has passed and at `session.closed`, each interval once with an `openai-live` receipt |
  | Refusal | Live is asked to close, every read but the close returns `RealtimeError::SpendRefused`, and a session still open ten seconds later is stopped: its socket closed, a sideband's session hung up |
  | End without final usage | The time reported, and the time the clock counted since, as active time, up to the time reserved |
  | Video | Counted on the client from `video_sharing_changed(true)` to `video_sharing_changed(false)`, standby included, into `ModalityUsage::duration_video_ms`, once Live was told |
  | Hosts | `RealtimeAgent` and `RealtimeRunner` connect inside their run's `ModelCallScope`, so `OpenAILiveModel` attaches a meter and a refused first minute fails the connect; a session connected outside any scope is not metered and logs a warning |
  | WebRTC and SIP | `LiveSideband::with_meter` starts the meter on the first attach; a sideband drop and reattach bill nothing twice and lose no time |
- **Video** (`gpt-live-1.2`, WebRTC only): the browser adds a send-only video transceiver
  before `createOffer()` and keeps H.264 enabled, so the first offer carries an H.264
  `m=video` section; `create_webrtc` forwards it unchanged and logs a warning when a
  `gpt-live-1.2` offer has none (`WebRtcOffer::carries_h264_video`), since video cannot be
  added to a session later. The page attaches and detaches the track with
  `sender.replaceTrack`, and the server calls `LiveSession::video_sharing_changed`, which
  sends Live a silent instructions append — the camera is off, or sharing has resumed — and
  repeats a change made on standby when the session resumes. Under Responses delegation Live
  sends the backend up to eight sampled frames per delegation; the backend model must take
  images, and the frames count as its input tokens. Only microphone speech wakes a session,
  and compaction keeps no frames: keep verified visual facts in the application.
- **Browsers**: GPT-Live has no ephemeral browser credentials. The server creates the
  session with `create_webrtc` and returns the SDP answer; the browser never holds the key.
  The default `DataChannelPolicy` lets the page mute, unmute and close, and nothing else:
  it cannot append instructions or answer delegations. Widen it with `allow_client_event`
  only for a page as trusted as the server. A WebRTC session takes no audio format: audio
  travels as media tracks.
- **Sideband**: each `LiveSideband::attach` replays the last three seconds; events an
  earlier attach delivered are skipped by event ID, so a delegation is not run twice after a
  reconnect. Every attach of one sideband shares the delegations seen, so a result still
  routes after a reattach, the sharing state and the meter. A `DelegationBridge` or a
  `LiveResponsesDriver` follows the socket it was attached to: attach it again to the next
  attach. The sideband sends no audio. Give each action one owner, the browser or the
  server.
- **Subscriptions**: a `LiveSubscription` never drops a control event — delegations,
  decisions, call progress, errors, the close. A subscriber more than 1,024 data events
  behind (transcript and backend deltas, video chunks, usage totals) loses the oldest and
  reads `RecvError::Lagged`; one more than 4,096 control events behind is cut off, the error
  is logged and the session is closed.
- **Freeze**: `LiveSession::close_on_freeze` takes the run's `GovernanceControl`s and, on a
  freeze, sends `session.close` and stops a session still open ten seconds later.
- **Standby**: `WebRtcOffer::with_idle_timeout` puts an idle session on standby
  (`LiveEvent::Paused`, billed at $0.02 a minute) and `with_wake_on_speech` makes it wait for
  speech (`LiveEvent::Resumed`). Only microphone speech wakes a session; keep the microphone
  track live, and close the session for longer gaps.
- **Auth**: `OPENAI_API_KEY`, sent as a bearer header; the first frame is `session.start`.

## Meta Muse Realtime Voice

> **Note:** Muse Realtime Voice is Experimental behind the `muse-voice` feature
> (`STABILITY.md`, Feature Carve-Outs): Meta labels no status for `muse-realtime-voice-1.0`
> and publishes no event schema, so the wire shapes are read from recorded sessions
> (`adk-realtime/tests/fixtures/muse_voice/`).

One WebSocket carries a whole voice conversation: the application streams the caller's audio,
Muse speaks back, and work the voice model cannot do in conversation is delegated to the
application. Muse runs no tools in the session; both delegation types reach tools through
`adk_core::authorize_tool_call`.

```rust
use std::sync::Arc;

use adk_core::{SessionId, UserId};
use adk_realtime::muse::{MuseDelegation, MuseDelegationBridge, MuseVoiceConfig, MuseVoiceSessions};
use adk_runner::Runner;

async fn answer_calls(runner: Arc<Runner>) -> anyhow::Result<()> {
    let config = MuseVoiceConfig::new("You track orders. Delegate every order lookup.")
        .with_voice("jade")
        .with_delegation(MuseDelegation::Client)
        .with_delegation_instructions("The backend looks up orders and delivery windows.");
    let session = Arc::new(MuseVoiceSessions::new(std::env::var("META_API_KEY")?).connect(config).await?);
    let bridge = Arc::new(MuseDelegationBridge::new(
        runner,
        UserId::try_from("caller-42")?,
        SessionId::try_from("call-7")?,
    )?);
    let delegations = bridge.attach(session.clone());
    while let Ok(event) = session.next_event().await {
        // Play MuseVoiceEvent::OutputAudio; the bridge follows the same events.
        let _ = event;
    }
    delegations.await?;
    Ok(())
}
```

| Model | Use |
|-------|-----|
| `muse-realtime-voice-1.0` | The only model (`adk_model::catalog::MUSE_REALTIME_DEFAULT`) |

| Price | Per minute, metered per second |
|-------|--------------------------------|
| Session time, speech and silence alike | $0.02 |
| Responses backend | the backend model's own token rates, billed separately |

Source: <https://dev.meta.ai/docs/pricing-rate-limits>, retrieved 2026-12-19
(`DurationPricing::muse_realtime_voice`; `adk-model`'s rate card holds the same price).

With the umbrella crate, enable `muse-voice` (Experimental, in no tier):

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["muse-voice"] }
```

| Piece | What it does |
|-------|--------------|
| `MuseVoiceSessions` | Opens sessions on `wss://api.meta.ai/v1/voice/realtime` (`MUSE_VOICE_URL`); the key goes only in the handshake frame, and `Debug` shows the URL alone |
| `MuseVoiceConfig` | The handshake: instructions (at most 16,384 estimated tokens), voice (`jade` by default), turn detection (`TurnDetection::NativeVad` with an endpointing delay of 200–1,000 ms in steps of 200, or `Manual`), `create_response`, `max_output_tokens`, client or Responses delegation, delegation instructions (at most 4,096) and preseeded history (`HistoryItem`, at most 8,192 tokens, 1,024 per item) |
| `MuseVoiceSession` | Input audio (`append_audio`, PCM16 at 24 kHz), `commit_audio` under `Manual`, `create_response`, `cancel_response`, `instruct` (a developer instruction), `send_result`, `send_tool_output`, `close_on_freeze`, `continuation`, and `MuseVoiceEvent`s; `subscribe` returns a `MuseVoiceSubscription` to every event but output audio |
| `MuseVoiceModel` | Muse as a `RealtimeModel`, so `MuseVoiceSession` serves as a `RealtimeSession` |
| `MuseDelegationBridge` | Runs each client delegation as a governed `Runner` run and has its answer spoken |
| `MuseToolDriver`, `MuseToolModel` | Under Responses delegation, runs each backend function call as a governed tool call and returns its output |
| `MuseVoiceMeter` | Meters session time and the backend's tokens in the run's spend ledger and budget |
| `MuseTranscript` | The conversation the delegations and continuations read, at most 512 messages |

- **Behind the realtime traits**: `send_text` becomes a developer instruction, spoken at the
  next reply, as Muse takes no typed user turn; `create_response` sends `response.create` once
  no reply is playing; `interrupt` sends `response.cancel`, and a cancelled reply ends with
  `response.done` status `cancelled`. `clear_audio`,
  `send_tool_response` and `send_video_frame` return `RealtimeError::ProviderError`,
  `mutate_context` needs a new session, and a `RealtimeConfig` that declares tools or audio
  other than PCM16 is refused. A safety stop arrives as `ServerEvent::Error` with code
  `model.policy_stop`; delegation events arrive as `ServerEvent::Unknown` and on
  `subscribe`.
- **Client delegation** (`MuseDelegation::Client`): `conversation.delegation.created` carries
  no task text, so the bridge sends the run the conversation: the first delegation's run gets
  the conversation so far, and each later one the conversation since the previous
  delegation. The run's root agent acts as the runner's configured principal, or as the
  voice session's acting agent with `MuseDelegationBridge::with_acting_context`. The answer
  goes back as the delegation's `delegation_output` commentary, at most 1,024 estimated
  tokens. Muse does not speak a commentary on its own, so the bridge then sends
  `response.create`, after the reply playing ends. The caller's next utterance is steered
  into the newest run (`Runner::steer`); `stop` discards the results of the runs in flight.
- **Responses delegation** (`MuseDelegation::Responses`): Muse runs the backend model
  (`MuseResponsesBackend`, with `function` and `web_search` tools and a reasoning effort of
  at least low) and sends each function call as `delegation.tool_call`. `MuseToolDriver`
  collects a step's calls and runs them as one `Runner` run of an `LlmAgent` on
  `MuseToolModel`, optionally as the voice session's acting agent; `authorize_tool_call`
  decides each one as in any run. Each result or refusal goes back as a
  `function_call_output` with `delegation.item.create`, and `delegation.response.create`
  follows the step's last answer; the voice model speaks the backend's answer without being
  asked. Each driver needs its own ADK session: a second driver on the same session is
  refused.

  | Case | What happens |
  |------|--------------|
  | A call is held for approval | The delegation stays open, the voice model is told through a developer instruction that the task waits for approval, and `held()` lists the call. `resume` runs the runner's held-call path with the decision — the call is never authorized as a new one — and returns the result; a call still held after `with_hold_timeout` (ten minutes by default) is answered as not approved in time |
  | A call is refused by policy | It never runs; the refusal goes back as its output, so the backend is never left waiting |
  | A run fails before answering | The open calls are answered as not run |

- **Metering**: $0.02 per minute of session time, per second, silence included. Muse reports
  no session time, so `MuseVoiceMeter` counts wall-clock time from the moment the socket
  opens. The meter belongs to the session, not to the reader:

  | Behaviour | Detail |
  |-----------|--------|
  | Reservation | The first minute before the socket opens, so a cap that refuses it costs nothing; then each next minute ten seconds before it starts, on the meter's own five-second clock |
  | Commit | Once a minute has passed and when the session ends or is dropped, each commit with a `muse` receipt naming the session |
  | Backend tokens | From each `delegation.response.done`, at the prices of `with_delegation_pricing`, with a receipt naming the backend model; Muse spends them before the client hears of it, so spend the ledger refuses is still recorded and the session closes |
  | Refusal | The session is closed, and every later read returns `RealtimeError::SpendRefused` |
  | Unpriced backend | A scope with a spend ledger or a budget cannot cap tokens it cannot price, so a Responses session without `with_delegation_pricing` is refused before it connects |
  | Hosts | `RealtimeAgent` and `RealtimeRunner` connect inside their run's `ModelCallScope`, so `MuseVoiceModel` attaches a meter and a refused first minute fails the connect; a session connected outside any scope is not metered and logs a warning |

- **Handshake and close**: the first frame carries the model, the key and the session; every
  later event, both ways, is `{event_id, type, message}`. A refused handshake closes with
  1008 and becomes `RealtimeError::ServerError` with code `model.muse.realtime_rejected`,
  naming the rejected field; it is not retried. A handshake closed with a server error
  (1011) is retried twice, then fails with `model.muse.realtime_unavailable`, and one closed
  for rate limiting (1013) fails with `model.muse.rate_limited`. Muse sends no close event:
  the socket's close frame ends the session (`MuseVoiceEvent::Closed`).
- **Limits**: audio goes in real time — Muse closes a session that is sent audio faster with
  1008 — in appends of at most ten seconds (480,000 bytes). A session lasts at most 60 minutes;
  `MuseVoiceSession::continuation` seeds a new session with the conversation, at most 8,192
  tokens of it, and refuses after a safety stop.
- **Subscriptions**: a `MuseVoiceSubscription` never drops a control event. A subscriber
  more than 1,024 transcript deltas behind loses the oldest and reads `RecvError::Lagged`;
  one more than 4,096 control events behind is cut off, and the session is closed.
- **Freeze**: `MuseVoiceSession::close_on_freeze` takes the run's `GovernanceControl`s and
  closes the session on a freeze.
- **Browsers and phones**: Muse offers no WebRTC, SIP or ephemeral tokens. A browser or a
  call reaches a session through a server that holds the key.
- **Auth**: `META_API_KEY`, sent in the handshake frame.

## Gemini Live

```rust
use adk_realtime::gemini::{GeminiLiveBackend, GeminiRealtimeModel};
use adk_realtime::model::BoxedModel;
use std::sync::Arc;

fn gemini_model() -> anyhow::Result<BoxedModel> {
    Ok(Arc::new(GeminiRealtimeModel::new(
        GeminiLiveBackend::studio(std::env::var("GEMINI_API_KEY")?),
        "models/gemini-live-1",
    )))
}
```

| Model (AI Studio) | Use |
|-------------------|-----|
| `models/gemini-live-1` | The default (`GEMINI_LIVE_DEFAULT`, `gemini::DEFAULT_MODEL`), GA. Tools are declared `BLOCKING` without a thinking level and `NON_BLOCKING` with one; also served over [Gemini Live Interactions](#gemini-live-interactions) |
| `models/gemini-3.1-flash-live-preview` | Preview, superseded by `gemini-live-1`; conversations with tools and video frames, and the examples' model |
| `models/gemini-3.8-live` | Deprecated (Google names `gemini-live-1`). Built-in reasoning: it refuses a thinking level, so none is sent, and its tools are declared `BLOCKING`. Camera frames reach it through `realtimeInput.video` |
| `models/gemini-3.8-live-extended-thinking` | Deprecated (Google names `gemini-live-1`). Configurable background reasoning: `RealtimeConfig::with_thinking_level(Effort::Low)`, `Medium` or `High`; the model requires a level, and ADK sends `medium` unless you set one. It accepts only non-blocking tools and speaks while they run; its `turnComplete` can come while it still works (`interactionStatus: IN_PROGRESS`), and each `turnComplete` ends a response. See the note below on tool use |
| `models/gemini-2.5-flash-native-audio-preview-12-2025` | Native audio, required for [affective dialogue](affective-dialogue.md); the catalog lists it as deprecated |
| `models/gemini-3.5-live-translate-preview` | Translation; see the [`live_translation` example](examples.md#live_translation) |

Google lists `gemini-live-1` (GA 2026-12-16) as the replacement for 3.1 Flash Live Preview and
both 3.8 Live models, and it is the default of both transports. On Gemini Live its tools are
declared `BLOCKING` unless you set a thinking level, and `NON_BLOCKING` when you do: without a
level the model says nothing after the result of a call it ran non-blocking, and with one it
closes the socket with 1007 on a blocking declaration.

| Constant | Value | Names the model for |
|----------|-------|---------------------|
| `adk_model::catalog::GEMINI_LIVE_DEFAULT` | `gemini-live-1` | The model catalog, `adk-rust --voice` and `adk-rust serve` |
| `adk_realtime::gemini::DEFAULT_MODEL` (`gemini`) | `models/gemini-live-1` | `GeminiRealtimeModel::with_default_model`: the AI Studio resource name Gemini Live's setup takes |
| `adk_realtime::gemini::interactions::DEFAULT_MODEL` (`gemini-interactions`) | `gemini-live-1` | The `model` field of the Live Interactions create request |

- **Transport**: WebSocket (`gemini` feature) to AI Studio, or Vertex AI Live
  (`vertex-live`, OAuth2 / ADC — see [Realtime Agents](../agents/realtime-agents.md#vertex-ai-live-google-cloud)).
  `GeminiLiveBackend::studio` connects to AI Studio's `v1alpha` endpoint.
- **Model names differ by endpoint**: `gemini-live-2.5-flash-native-audio` is the Vertex AI
  name, which Vertex AI retires on 2026-12-13 in favour of `gemini-3.8-live`; AI Studio
  answers it with an error. Vertex AI lists `gemini-3.8-live`, itself deprecated, and not
  `gemini-3.1-flash-live-preview`. `gemini::DEFAULT_MODEL` (`models/gemini-live-1`) is the
  AI Studio resource name, so a Vertex AI session names its model rather than calling
  `GeminiRealtimeModel::with_default_model`.
- **Bare ids**: AI Studio's setup takes the resource name `models/{id}` and closes the socket
  with 1007 on a bare id, so `GeminiRealtimeModel::new` adds the prefix: `gemini-3.1-flash-live-preview`
  and `models/gemini-3.1-flash-live-preview` name the same model, and `model_id()` reports the
  prefixed name. Vertex AI names are sent as given.
- **Response modalities**: one per session, and `gemini-3.1-flash-live-preview` accepts only
  `AUDIO`; the server closes the socket with 1007 ("The requested combination of response
  modalities … is not supported by the model") on a setup the model does not support. A
  `RealtimeConfig` without modalities asks for `AUDIO`.
- **Tool behavior**: a declaration states the `ToolDefinition`'s `behavior` when it has one.
  Without one, `gemini-3.8-live` tools are declared `BLOCKING`, so the model answers with the
  result in the turn that called the tool (the model's own default is non-blocking, which ends
  the turn at the call); `gemini-3.8-live-extended-thinking` tools are declared
  `NON_BLOCKING`, the only behavior it accepts; `gemini-live-1` tools are declared `BLOCKING`
  without a thinking level and `NON_BLOCKING` with one; other models keep their own default. See
  [Waiting for a result](tools.md#waiting-for-a-result-toolbehavior).
- **Thinking level**: `RealtimeConfig::with_thinking_level` is sent as
  `generationConfig.thinkingConfig.thinkingLevel`, except to `gemini-3.8-live`, which closes
  the socket with 1007 on one; for that model it is dropped with a warning.
  `gemini-3.8-live-extended-thinking` requires a level: Google's guide lists it as
  configuration ("Configure background reasoning using `thinking_config` … with
  `thinking_level` values `low`, `medium`, or `high`"), and on 2026-11-17 the server closed a
  setup without one with 1007 ("Thinking level must be specified for this model."), so ADK
  sends `medium` unless you set one. Other models, `gemini-live-1` included, get a level only
  when you set one.

> **Note:** tool use on `gemini-3.8-live-extended-thinking` is unverified. In seven live
> attempts on AI Studio on 2026-11-17 (ADK and raw WebSocket, `v1alpha` and `v1beta`) no
> `toolCall` frame reached the client: the model said it would look the answer up, sent
> `turnComplete` with `interactionStatus: IN_PROGRESS`, and about 20 seconds later said a
> system error had occurred. The setup carried the `NON_BLOCKING` declarations Google's guide
> shows.
- **Voice activity**: the server's `voiceActivity` messages arrive as `ServerEvent::SpeechStarted`
  (`ACTIVITY_START`) and `ServerEvent::SpeechStopped` (`ACTIVITY_END`), with the offset into the
  audio stream in `audio_start_ms` / `audio_end_ms`, so barge-in handlers work as on OpenAI.
- **Interruption**: `serverContent.interrupted`, the server's report that the user's speech cut
  the model's reply off, arrives as `ServerEvent::SpeechStarted` with `audio_start_ms` 0 when no
  `ACTIVITY_START` reported that speech; after one it adds no second event.
- **Session resumption**: the server sends a handle in `sessionResumptionUpdate.newHandle`,
  empty while `resumable` is false (during a tool call or generation). Each non-empty handle
  arrives as `ServerEvent::SessionUpdated` with `{"resumeToken": handle}`; `RealtimeRunner`
  keeps the latest and sends it as `sessionResumption.handle` when it reconnects. The older
  field name `resumptionToken` is read too.
- **Audio**: mono PCM16 in, natively 16 kHz, and 24 kHz PCM16 out. `send_audio` declares the
  `AudioChunk`'s own rate, which Gemini resamples; `send_audio_base64` declares 16 kHz.
- **Voices**: `Kore` and the other Gemini voices; `with_voice("Kore")`.
- **Language**: `with_language("en-US")` pins the spoken language
  (`speechConfig.languageCode`), so transcription does not switch languages on short or
  accented turns. Native-audio output models choose the language themselves and ignore it.
- **Session length**: `with_context_window_compression(None)` sends
  `contextWindowCompression` with a sliding window; `Some(n)` sets `triggerTokens`. Google
  documents that a session without it ends after about 2 minutes once video frames are sent
  and after about 15 minutes with audio only; with it only the connection limit of about 10
  minutes remains.
- **Auth**: `GEMINI_API_KEY` (or `GOOGLE_API_KEY`).

## Gemini Live Interactions

> **Note:** Gemini Live Interactions is Experimental behind the `gemini-interactions` feature
> (`STABILITY.md`, Feature Carve-Outs): the API is in Preview at `v1beta`, and its
> documentation and wire already disagree.

The Live Interactions API runs `gemini-live-1` as a stateful interaction: the session is
created with `POST /v1beta/interactions` and a WebSocket attaches to it with
`interaction.connect`. `GeminiInteractionsModel` implements `RealtimeModel`, so
`RealtimeAgent` and `RealtimeRunner` host it as they host Gemini Live, and its tool calls run
through the same governed path.

```toml
[dependencies]
adk-realtime = { version = "3.1.0", features = ["gemini-interactions"] }
```

With the umbrella crate, enable `gemini-live-interactions` (Experimental, in no tier).

```rust
use std::sync::Arc;

use adk_realtime::gemini::interactions::GeminiInteractionsModel;
use adk_realtime::model::BoxedModel;

fn gemini_interactions_model() -> anyhow::Result<BoxedModel> {
    Ok(Arc::new(GeminiInteractionsModel::new(
        std::env::var("GEMINI_API_KEY")?,
        "gemini-live-1",
    )))
}
```

How it differs from Gemini Live, as recorded against the service on 2026-12-20:

| Area | Gemini Live (`gemini`) | Live Interactions (`gemini-interactions`) |
|------|------------------------|-------------------------------------------|
| Setup | `setup` frame on the socket | REST create with `store: false`, which the service requires for live models, then `interaction.connect {id}` |
| Key | `?key=` in the socket URL | `x-goog-api-key` header on both requests |
| Voice | `speechConfig.voiceConfig` | `speech_config: [{voice, language}]`; the service refuses a flat object |
| Tools | `behavior` per declaration | No `behavior` and no result `scheduling`: the service refuses both |
| Output | `serverContent` parts | `output.audio.*`, and `output.transcript.*` with `source` `model` or `user` |
| Barge-in | `interrupted` | `output.interrupted`, which arrives as `ServerEvent::SpeechStarted` |
| Usage | `usageMetadata` per turn | Running totals on `interaction.status_update` and on the terminal frames; no `usage_update` frame was observed |
| Ending | the socket closes | `interaction.complete` or `interaction.cancel`, answered by `interaction.completed` or `interaction.cancelled` (the American spelling is read too) |
| Models | `gemini-live-1`, 3.1 Flash Live Preview, 3.8 Live | `gemini-live-1`; the service answers `gemini-3.8-live` with "not found" |

- **Events**: model audio arrives as `AudioDelta` (24 kHz PCM16), model transcripts as
  `TranscriptDelta` and `TranscriptDone`, the user's as `InputTranscriptDelta` and
  `InputTranscriptCompleted`, calls as `FunctionCallDone`. Each response ends with
  `ResponseDone` when the interaction goes idle, carrying the usage that response added as
  `usageMetadata`. `step.*` frames and frames this version does not know are ignored.
- **Tool results**: `RealtimeAgent`'s `{"error": ...}` outputs are sent with `is_error: true`.
  A result for a call already answered, or for a call the interaction stopped waiting for, is
  dropped and never sent: the service accepts a repeated result and starts a new, billed turn
  on it.
- **Input**: 16 kHz mono PCM16, sent in 20 ms frames; `send_audio` refuses another rate.
  `send_text` sends an `input` frame, which does not interrupt a reply in progress.
- **Turn detection**: the service's own by default (`vad_mode: auto`), with
  `silence_duration_ms` and `prefix_padding_ms` from the `VadConfig`.
  `RealtimeConfig::without_vad()` selects `manual`, which takes no tuning, and `commit_audio`
  and `interrupt` then send `input.audio.activity_end` and `input.audio.activity_start`.
- **Mid-session updates**: `GeminiInteractionsSession::update_instruction` and an
  instruction-only `mutate_context` send `interaction.update`, which the service applied
  while idle and while awaiting a tool result. Tools are fixed when the interaction is
  created.
- **Thinking**: `RealtimeConfig::with_thinking_level` is sent as
  `generation_config.thinking_level`; the service refuses `xhigh`.
- **Reconnection**: `interaction.requires_reconnection` arrives as `ServerEvent::SessionUpdated`
  with `requiresReconnection: true`, the interaction ID and any `timeLeft`, and
  `GeminiInteractionsSession::reconnection_requested` reports it. The session does not
  reconnect on its own.
- **Closing**: `close` sends `interaction.complete`, which ends the interaction and reports
  its final usage, and waits up to five seconds for the service to close the socket.

### Metering

A session connected in a metered `ModelCallScope` — the scope `RealtimeAgent` and
`RealtimeRunner` connect in, or one set with `GeminiInteractionsModel::with_scope` — meters
its own tokens at `InteractionsPricing::gemini_live_1()`:

| Event | What the session does |
|-------|-----------------------|
| connect | Reserves 4,096 tokens at the card's highest rate (about $0.05) before the interaction is created; a refusal fails the connect, and a model with no prices, such as `gemini-live-duplex-1`, is refused by any cost cap |
| a running total | Reserves the next hold, then commits what the total adds, with a receipt whose `request_id` is the interaction ID |
| a refused hold | Returns `RealtimeError::SpendRefused` once, sends `interaction.cancel`, and commits the rest through the hold it kept |
| an end mid-turn without a final total | Commits the open hold's bound for the output not yet reported |
| an end with nothing unreported | Releases the open hold |

The `ResponseDone` payload marks the usage `adk.sessionMetered`, so the runner's response
meter reports it without committing it again.

`gemini-live-1`'s paid-tier prices, per million tokens
([Gemini API pricing](https://aistudio.google.com/docs/pricing#gemini-live-1)):

| | Text | Audio | Images and video |
|---|---:|---:|---:|
| Input | $0.75 | $3.00 | $1.00 |
| Cached input | $0.0375 | $0.15 | $0.05 |
| Output | $4.50 | $12.00 | — |

The page names no rate for thought tokens; ADK prices them at the text output rate. The free
tier is not billed.

## Selecting a provider per session

Applications typically read the provider from a request and build the matching model. The
audio rates differ, so expose them too:

```rust
use adk_realtime::gemini::{GeminiLiveBackend, GeminiRealtimeModel};
use adk_realtime::model::BoxedModel;
use adk_realtime::openai::OpenAIRealtimeModel;
use std::sync::Arc;

#[derive(Clone, Copy)]
enum Provider {
    OpenAI,
    Gemini,
}

impl Provider {
    /// (input, output) sample rates in Hz.
    fn audio_rates(self) -> (u32, u32) {
        match self {
            Provider::OpenAI => (24_000, 24_000),
            Provider::Gemini => (16_000, 24_000),
        }
    }
}

/// Returns the model and its voice.
fn build_model(provider: Provider) -> anyhow::Result<(BoxedModel, &'static str)> {
    Ok(match provider {
        Provider::OpenAI => (
            Arc::new(OpenAIRealtimeModel::new(std::env::var("OPENAI_API_KEY")?, "gpt-realtime-2.1")),
            "marin",
        ),
        Provider::Gemini => (
            Arc::new(GeminiRealtimeModel::new(
                GeminiLiveBackend::studio(std::env::var("GEMINI_API_KEY")?),
                "models/gemini-3.1-flash-live-preview",
            )),
            "Kore",
        ),
    })
}
```

The web examples read `OPENAI_REALTIME_MODEL` and `GEMINI_REALTIME_MODEL`, so a model can be
pinned without recompiling.

## Capability matrix

| | OpenAI `gpt-realtime-2.1` | Gemini `3.1-flash-live-preview` | Gemini native audio |
|---|:---:|:---:|:---:|
| Voice (audio in and out) | Yes | Yes | Yes |
| Live transcripts | Yes | Yes | Yes |
| Server-side tools | Yes | Yes | Yes |
| Video frames | Yes (an `input_image` item per frame) | Yes (`realtimeInput.video`) | Yes (`realtimeInput.video`) |
| Affective dialogue | No | No | Yes |

## Diagnostics and payload privacy

Realtime frames carry transcripts, tool arguments, tool results, and identifiers. When an
OpenAI Realtime event of a known type fails to deserialize — provider schema drift — the
session yields `ServerEvent::Unknown` and logs a `warn` with a field-safe summary instead of
the frame:

| Field | Content |
|-------|---------|
| `event_type` | The provider event type that failed |
| `error` | The deserialization error |
| `payload.bytes` | Frame size in bytes |
| `payload.digest` | Short digest, for correlating repeats of the same drift |
| `payload.raw` | `<redacted>` unless payload recording is compiled in |

> **Note:** the digest groups log lines within a run. It is not a cryptographic digest and
> is not stable across processes.

To diagnose drift with the frame in hand, compile `adk-realtime` with the `record-payloads`
feature, which records the first 300 bytes:

```toml
[dependencies]
adk-realtime = { version = "3.1.0", features = ["openai", "record-payloads"] }
```

The feature is off by default; enabling it is a deliberate choice per build, since schema
drift is when operators widen log collection and retention.

Next: [Tools →](tools.md)
