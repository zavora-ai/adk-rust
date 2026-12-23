# Agent Surfaces: the Engine

`adk-surface` is the interface to an always-on agent (spec 3.3): the web home, the terminal,
chat, the phone, the desktop tray and voice are windows onto the same kernel. This page covers
the engine every surface runs on and the `web` feature's HTTP API; [The Web Home](web-home.md)
covers the page the `web` feature serves at `/ui/`. A decision is made once,
from any surface, and every other surface shows who made it and how.

> **Note:** `adk-surface` is Beta and opt-in (`default = []`). `adk-cli` depends on it, with
> `web`, through its `surface` feature, which is on by default so the `adk-rust` binary serves
> the web home; build `adk-cli` with `default-features = false` to leave it out. The umbrella
> crate reaches it through its own `surface` feature, which no tier includes.

## The engine

| Part | What it does |
|---|---|
| **Feed** | Numbers a session's events by their position in the session store and serves them as a snapshot, then a live tail. A surface that reconnects with the last `seq` it received gets every later event exactly once |
| **Projection** | Turns inbox entries, session events, processes and `/proc` ledger rows into decision cards, thread items, agent rows, the status line and the briefing, in the words of spec 3.3 §8 |
| **Commands** | Carries out decide, send, queue, stop all, resume all and change mode, each with the caller's subject, the surface and how the input was given, and writes an audit record of each |
| **Rules** | Computes the answers each surface may give (§7.2) and enforces the rules of §7.4 |

```toml
[dependencies]
adk-surface = { version = "3.1.0", features = ["web"] }
```

## Sources

| Source | Reads | Acts |
|---|---|---|
| `LocalSource` | The session store, the approval service, an in-process kernel's process table and `/proc` ledger, a harness's mode and screen plans | Decide, decide a screen plan, start a turn (a kernel process, a harness turn or a runner turn), freeze and unfreeze, set the mode, create the standing rule of "Always allow" |
| `ControlSource` | A kernel's control plane through `ControlClient` (attach, processes, health, the ledger) and the approvals inbox beside it, read in full | Decide (edits included), spawn, freeze, unfreeze |

`Source::keeps_ledger` says whether a source keeps the `/proc` ledger the briefing reads;
`LocalSource` keeps one only over a kernel with a ledger. Without one, `Briefing::recorded` is
`false`, and a surface says nothing is recorded rather than that nothing happened.

A card shows as soon as its request is stored, before the run that holds the call has recorded
it in the session. When that run is not a durable one, `LocalSource` resumes a call answered in
between once the session holds it, which is after the calls beside it have finished. Calls
answered meanwhile are resumed in the same turn, and messages sent meanwhile stay queued behind
it. Stopping the turn, **Stop all** and deleting the session each end the wait, and no turn
starts. Stop it with `Source::stop_turn`: `Harness::interrupt` and `Runner::interrupt` end only the
run in flight.

Both sources read decisions one session at a time where a surface shows one session
(`InboxQuery::with_session_id`, `GET /api/approvals?session=`; spec 3.3 §10 C1), and
`SurfaceEngine::session_decisions` returns that session's cards.

`ControlSource` reads the inbox over the same endpoint as its client: HTTP, or HTTP over the
kernel's Unix socket. It sends the client's bearer token (`ControlClient::bearer_token`);
`ControlSource::with_bearer_token` replaces it for the inbox alone. Every inbox call gives up
after 30 seconds with `surface.kernel_timeout`, as the client's own calls do. The inbox serves
requests without their fingerprints, so a thread links a held call to a request of the same
tool by the same agent: first each call to the request showing its arguments, then each call
still unlinked to the earliest request still unlinked, since a route may redact what approvers
see. A call with no request in the caller's inbox, because no route sent it there or the
caller is not its approver, has no link. A call held again before its request is resolved
keeps that request. Over the named pipe on Windows
the source keeps to `ControlClient`'s pending items, which carry no risk, agent or earlier
decisions: every decision counts as high risk, "Edit" is not offered, and a decision
answered elsewhere is no longer found.

## A decision on every surface

A card is drawn from the decision's inbox entry, never from agent output (S-I1):

| Part | Field | Example |
|---|---|---|
| Who and when | `agent`, `sinceText`, `statusText` | Finance · since 18:00 · Waiting for you |
| Heading | `heading` | Send email to [client email] |
| What the heading leaves out | `summary`, on a decision the kernel itself asks | Finance suggests this. Once you say yes, it runs every 5 minutes. |
| The exact call | `call.text`, `call.args`, `call.truncated` | `send_email(to: "…", subject: "…")` |
| How it got here | `timeline` | Asked at 18:00 — Waited through quiet time — Waiting for you |
| Actions | `allowed.options` | Allow once · Always allow for this person · Edit · Deny |
| Details | `riskText`, `reversibilityText`, `alsoShown` | Medium risk · Can't be unsent · Also on your phone and in Telegram |
| A feature's line | `detail`, from a card hint; never on a chat card | From the invoice-run workflow · Open in Runs |

The answers depend on the surface and on how the input was given: a spoken answer in the web
home follows the voice row. The high-risk column is about approving: the tray and voice keep
**Deny** on every decision, and only chat, where a high-risk decision never resolves (S-I6),
offers no answer there. A decision that needs more than one approver never offers "Always
allow", and the standing rule of "Always allow" is granted only once the request is approved.
It is granted as the person's yes resolves the request and before the approved call resumes,
also on a kernel, where the decision itself wakes the run: the rest of that turn, and `/rules`
once the call has run, already see the rule.

A decision the kernel itself asks is drawn in the same plain words: an agent's proposed routine
shows its title as the heading, who suggests it and when it runs as the summary, and **Do it**
and **Not now** as its answers (§8.1 "Suggestion"); a question from `/proc` answers **That's
right** or **Forget it**. The kernel's tool name and the item's JSON stay in the exact call.

> **Note:** spec 3.3 §7.5 shows a change to a file as a diff against the current file before
> anything is written. The engine reads no workspace files, so a file change's card shows the
> call's new arguments (`write_file(path: …, content: …)`), not a diff; the diff needs the
> harness's change sets (spec 3.1 §7.26).

| Surface | Allow once | Always allow | Edit | Deny | High risk |
|---|---|---|---|---|---|
| Web home | Yes | Yes | Yes | Yes | Yes, after confirming it is you |
| Terminal | Yes | Yes | Yes | Yes | Yes, on a paired local terminal |
| Phone | Yes | Yes | Yes | Yes | Yes, after confirming it is you |
| Desktop tray | Yes | No (opens the home) | No | Yes | No (opens the home) |
| Chat | Yes, low and medium risk | No | No | Yes | No (links to the home) |
| Voice | Yes, low and medium risk, with a cancel window | No | No | Yes | No |

A call that spends money follows the high-risk column and is never allowed "always". A call
shown truncated cannot be approved until the surface expanded it. A chat card leaves the
machine through someone else's servers, so it carries the agent, the risk and the tool's name
as its heading, never the call's arguments (S-I5).

### Screen plans

With feature `computer-use`, a harness's computer-use pack parks a previewed screen plan as one
card (spec 3.7 Q8). The model previews up to N desktop actions in one window
(`computer_use_preview { actions }`) and runs the first one; the held call carries the plan's
card, and the plan's later steps held with it wait behind that card rather than on cards of
their own.

| Part | Field | Example |
|---|---|---|
| Heading | `heading` | Run 4 desktop actions in app.forms, window "Customer form" |
| The plan | `plan.digest`, `plan.window`, `plan.steps[]` (`operation`, `target`, `screenshot`, `proposed`) | `left_click` at `(100, 300)-(190, 340) pt`, found on screenshot `sha256:…` |
| The exact plan | `call.text`, `call.args`, `call.truncated` | The window, then each step's operation, target and proposed action |
| Actions | `allowed.options` | Allow this plan · Deny |
| What one answer does | `detail` | One answer runs every step once, in order. Each step is checked against this preview first; a step whose target moved is asked again. |

| Rule | Behaviour |
|---|---|
| One answer for every step | **Allow this plan** records the plan's decision through `Harness::decide_held_screen_plan` and resumes the first step with the plan's binding, `plan: { digest, step: 1 }`, as the harness's live prompter does; each later step is answered from the same decision, once and in order, with its own binding. **Deny** refuses every step with the person's reason. `harness.computer_use.plan_decided` records the answer, with `approvalId` and the person as the actor |
| A deviation holds again | Before each step runs it is previewed again on a fresh screenshot; a target that moved, changed label or left the window runs nothing and ends the plan, and the step, previewed again, waits on a fresh card of its own. The plan's decision answers no later step |
| Shown in full first | A plan longer than the card's text limit is shown truncated, and **Allow this plan** is refused with `surface.call_not_expanded` until the surface expanded it |
| Where it can be allowed | The web home, the phone and the terminal. Chat, the tray and voice can show no whole plan: they offer **Deny** and send the person to the home; a chat card carries the heading alone (S-I5) |
| Never a standing rule | No **Always allow** and no **Edit**: no standing rule, `tool_approvals` entry or hook covers `computer_use_execute` |
| A freeze closes it | **Stop all** closes every open plan card: the plan ends and each of its held steps is cancelled, so none runs; `surface.stop_all` lists them as `closedPlans`. A plan card answered while everything is stopped closes the same way. Previewing the actions again makes a fresh card |

`Source::screen_plan`, `Source::decide_screen_plan` and `Source::close_screen_plan` carry it:
`LocalSource` with a harness implements them; another source leaves each step on a card of its
own, decided alone, which runs as a single approved action.

### Card hints

A feature that publishes its own tools — a workflow's governed nodes, a form an agent drew, a
change on the person's screens — knows things about their decisions the call does not say. It
tells its own requests apart by `ApprovalRequest::origin`, never by the tool's name, and gives
the engine a `CardHint` for each through `SurfaceEngineBuilder::card_hints`. The engine reads
the hints, in the order they were added, wherever it draws a card: Decisions, a session's
decisions, the feed, and the cards of the phone, voice, chat and the tray.

| Field | What it changes | When several hints set it |
|---|---|---|
| `heading` | The heading | The first hint that sets it |
| `chat_heading` | The heading of a chat card | The first hint that sets it |
| `money` | `Some(true)`: the high-risk column, never **Always allow** | Any hint that marks it |
| `reversibility` | "Can't be undone", "You can change it back", … | The first hint that sets it |
| `offer_always` | `Some(false)`: no **Always allow** on any surface | Any hint that removes it |
| `first_step` | A step of "How it got here" before "Asked at 10:02" | The first hint that sets it |
| `detail` | A line under the details, with an optional link to a path in the home | The first hint that sets it |

A hint may only make a card stricter or add words: it never adds an answer, never lowers the
risk and never changes it, since the risk is the inbox entry's and chat, voice and the
kernel's own routes read the same entry. `money: Some(false)` and `offer_always: Some(true)`
change nothing. The engine's own `heading`, `money` and `reversibility` stay the fallback for a
field no hint sets. A hint reads only the inbox entry and the feature's own kernel-side data,
never text an agent wrote.

`CardHints::names` (default `None`) says what a call acts on, as the person knows it — "News
digest" for an agent's snooze. The record of an answer to it then carries that `title` and the
card's `summary`, so a denial names the item as the change's own record does.

```rust,ignore
use std::sync::Arc;
use adk_core::ApprovalRequest;
use adk_surface::{CardHint, CardHints, Reversibility, SurfaceEngine};

struct Verbs;

#[async_trait::async_trait]
impl CardHints for Verbs {
    async fn hint(&self, request: &ApprovalRequest) -> Option<CardHint> {
        let mine = request.origin.as_ref()?.source == "verbs:adk-rust";
        mine.then(|| {
            CardHint::new()
                .with_chat_heading("Snooze something in Coming up")
                .with_reversibility(Reversibility::CanBeChangedBack)
                .without_always_allow()
        })
    }
}

let engine = SurfaceEngine::builder(source).card_hints(Arc::new(Verbs)).build();
```

## Commands

```rust,ignore
use adk_surface::{Answer, Caller, Command, CommandOutcome, Origin, SurfaceKind};

let chat = Caller::human("ana", SurfaceKind::Chat, Origin::Chat { channel: "Telegram".into() });
let outcome = engine
    .execute(&chat, Command::Decide {
        decision_id: card.id.clone(),
        version: card.version,
        answer: Answer::AllowOnce,
        edited_args: None,
        reason: None,
        expanded: false,
    })
    .await?;
match outcome {
    CommandOutcome::Answered { card } => println!("{}", card.decided.unwrap().text),
    CommandOutcome::AlreadyDecided { decided, .. } => println!("{}", decided.text),
    other => println!("{other:?}"),
}
```

| Command | Effect |
|---|---|
| `decide` | `ApprovalService::decide` at the version the surface saw. A version conflict becomes `alreadyDecided` with who, where and when ("You said yes in Telegram at 07:31") and is never retried (S-I2); a decision still open at a newer version comes back as `changed` |
| `cancelAnswer` | Cancels a spoken "allow once" inside its cancel window |
| `send` | Starts a turn; while a decision of the session is open (whoever may answer it), a turn runs, or earlier input waits, the message is queued instead and sent, oldest first, once the session is free, whichever surface answered the decision (S-I4). A message queued behind a running turn is offered to that turn; see [Steering a running turn](#steering-a-running-turn) |
| `steer` | Sends a message to the running turn of the caller's own session and answers once it has a fate: `steered` when the turn took it, `queued` or `sent` when it goes as the session's next message |
| `queue` | Queues the message as the session's next; never offered to a running turn |
| `newThread` | Starts a thread with an agent: the session's first message goes to it, and its harness stamps the session as its own (spec 3.3 §5.7) |
| `stopTurn` | Stops the running turn of the caller's own session (spec 3.3 §5.1): a person only. A kernel kills the session's running and queued runs; a harness or a runner interrupts its run in flight. The agent waits for the next message, and nothing held for a decision is answered; the outcome is `turnStopped` |
| `stopAll` | Freezes every agent, from any surface (S-I10) |
| `resumeAll` | Unfreezes, only from the web home or a paired local terminal (S-I10) |
| `setMode` | Changes the session's mode; making agents act more on their own is a standing permission, so only the web home, the phone and the terminal may loosen it |
| `submitDrawn` | Sends a form an agent drew (`genui`): checks the version the person saw, the declared action and each value, then asks the drawing agent for the call, which it holds for the person; nothing runs until they decide. Only a person at a screen sends one. See [Agent-Drawn UI](genui.md#sending-a-form) |


`send`, `queue` and `newThread` carry `images`: up to four PNG, JPEG, WebP or GIF images
(`ImageData { mimeType, data }`, base64), each at most 3 MB once decoded. The engine checks
each one's bytes against its declared type before they reach the agent as parts of the
message, through `Source::start_turn_with_images` (`LocalSource`: the kernel's `content`
input, or `Harness::send_content_as`). A message with images is never offered to a running
turn; it waits for the next one. A source that can't take images refuses them rather than
dropping them.

### Steering a running turn

A message sent while a turn of its session runs reaches that turn (§6 "steer"). The engine
offers it through `Source::steer`, which ends in
[`Runner::steer`](../core/runner.md#steering-a-running-agent): the runtime screens it as it
screens a turn's own message — plugins, then every agent's input guardrails — and the agent
takes it after its current tool step, before its next model call.

| Step | What happens |
|---|---|
| Offered | The message joins the session's queue, marked as held by the turn. `GET /surface/sessions/{session}/queued` lists it, and it cannot be taken back |
| Taken | The session holds it as a user event with a steering marker, the feed shows it in the thread, and it leaves the queue. `steer` answers `steered` with the event's id |
| Handed back | The turn ended first: it answered in words, held a call, failed or was stopped. The message keeps its place in the queue and goes as the session's next message, once. `steer` answers `queued` |
| Not offered | A decision of the session is open, earlier input waits that no turn holds, or no turn runs here: the message is queued or sent as `send` does it |

`send` answers at once with `queued`; `steer` waits for one of the outcomes above. The engine
follows each offered message on a task of its own, so a surface that disconnects loses
nothing, and the session's queue holds the message exactly once until it is taken or sent.

| Source | The turn that takes it |
|---|---|
| `LocalSource` with a harness or a runner | The run in flight in this process |
| `LocalSource` with a kernel | The process this replica runs (`Kernel::steer`) |
| `ControlSource` | The process the kernel that answers runs (`POST /api/kernel/sessions/{session}/steer`) |

A turn another replica runs is not offered the message: it is handed back at once and goes as
the session's next message.

Governance is the turn's own. A steered message is a user message: input guardrails and
plugins screen it, a refusal reaches the caller and is recorded, and nothing is offered while
everything is stopped. It never answers a decision: while one is open the message is queued
behind it (S-I4), and a held call ends the turn, which hands the message back. `steer` is a
person's command on their own session; from an agent it is `surface.not_here`, and for a
session that is not the caller's `surface.not_found` (S-I8).

### Error codes

| Code | When |
|---|---|
| `surface.not_found` | No session or decision of the caller has that id; also the answer for someone else's (S-I8) |
| `surface.answer_not_allowed` | The surface may not give this answer (§7.2) |
| `surface.confirm_presence` | A high-risk approval without confirming it is you |
| `surface.call_not_expanded` | A truncated call approved before it was expanded |
| `surface.not_here` | An agent answering a decision or steering a turn, resuming outside the home, loosening the mode from chat or voice, a `steer` while everything is stopped |
| `surface.unsupported` | The source cannot do it |
| `surface.drawn_changed` | A drawn form sent at a version the agent has changed since (`409`) |
| `surface.invalid` | A malformed command, such as a drawn form's undeclared action, a value that does not fit its field, or a form sent already |

## Audit records

Every answer is written to the audit trail as `surface.decide` (kind `approval`) with
`approvalId`, `sessionId`, `tool`, `answer`, `outcome` (`decided`, `already_decided`,
`changed`, `refused`, `cancelled`), `surface` and `origin`; the actor is the person. When a card
hint names what the call acts on, or the decision is one the kernel itself asks — the agent a
suggestion adds, an agenda item, a driver to start — the record also carries that `title` and
the card's `summary`, so "What your agents did" reads "You said yes to adding Finance" and never
the kernel's tool name.
`surface.send`, `surface.stop_all`, `surface.resume_all`, `surface.set_mode` and
`surface.stop_turn` record the other commands the same way; a message with images also
carries how many (`images`), never the images. `surface.steer` records a message for a running turn with
`sessionId` and `outcome`: `offered` before the turn holds a `steer`, `delivered` with the
`eventId` once a turn took a message, `returned` when it handed a `steer` back, and `refused`
with the `code` of the refusal. `surface.drawn.submitted` records a drawn form's send with
`sessionId`, `surfaceId`, `version`, `actionId`, `tool`, `argsDigest` (the audit trail's
digest of the call's arguments, as the call's approval records carry it), `valuesDigest`,
`callId` and `drawnBy`, never the values.

How an answer was given — "in Telegram", "on your phone" — is not part of the approval
service's decision, so the engine keeps it in an `AnswerLog`. The default,
`InMemoryAnswerLog`, lasts as long as the process. `AuditAnswerLog` reads the
`surface.decide` records back from the `AuditLogStore` the engine's audit trail writes to, so
every surface over the same signed audit log, and a restarted kernel, shows how a decision was
answered:

```rust,ignore
use std::sync::Arc;
use adk_surface::{AuditAnswerLog, SurfaceEngine};

let engine = SurfaceEngine::builder(source)
    .audit(trail)                                     // writes to `store` (signed audit log)
    .answers(Arc::new(AuditAnswerLog::new(store)))   // reads how each answer was given
    .build();
```

A surface attached to a kernel over its control plane, such as the terminal, reads the same
answers from the kernel's record with `RecordAnswerLog`: the `surface.decide` lines among the
latest 500 actions of `GET /api/kernel/record`, and the answers it gave itself. A record line
says how an answer was given, not on which surface: `chat` names its channel, `touch` reads as
the phone, `pointer` as the home, `keyboard` as the terminal.

```rust,ignore
use std::sync::Arc;
use adk_surface::{ControlSource, RecordAnswerLog, SurfaceEngine};

let answers = Arc::new(RecordAnswerLog::new(client.clone()));
let engine = SurfaceEngine::builder(Arc::new(ControlSource::new(client, "adk-rust", "adk-rust")))
    .answers(answers)
    .build();
```

## The web API

`adk_surface::web::router(engine)` serves the engine under `/surface`, relative to `/api`.
Mount it with `ServerBuilder::add_api_routes` beside `adk_kernel::control::router(kernel)`, so
the server's auth middleware authenticates every request.

| Route (under `/api`) | Answer |
|---|---|
| `GET /surface/decisions?surface=&session=` | The caller's open decisions as cards, of one session with `session` |
| `GET /surface/decisions/{id}` | One decision, waiting or decided |
| `GET /surface/sessions/{session}/thread` | The session's entries |
| `GET /surface/sessions/{session}/feed` | Server-sent events: `entry` (with `id` = `seq`), `decisions`, `reset`, and `changed` for an entry already sent whose turn then failed (no `id`: a reconnect resumes after the last `entry`); resumes after `Last-Event-ID` or `?after=` |
| `GET /surface/sessions/{session}/queued` | `QueuedResponse`: what the caller typed while a decision of the session was open or a turn ran, sent oldest first once the session is free (§7.4 rule 2) |
| `GET /surface/agents/{id}/threads` | `AgentThreads`: the caller's threads with the agent (`ThreadSummary` each), for **Thread history** |
| `GET /surface/agents` | The roster, and `primary`: the agent a message goes to when the person names none (`Source::primary_agent`; `LocalSource`'s kernel target, else its harness's agent), absent when the source has none |
| `GET /surface/status?session=` | The status line |
| `GET /surface/briefing?since=` | "While you were away" |
| `GET /surface/answers?since=` | `AnswerSummary`: how the caller answered since `since` (the last seven days by default) — allowed once, always allowed, edited, denied — and on which surfaces, from the engine's `AnswerLog` |
| `POST /surface/commands` | `{"surface", "origin", "command"}` → the outcome |
| `GET /surface/openapi.json` | The OpenAPI 3.1 document |
| `GET /surface/genui/capabilities` | What the home claims of A2UI, AG-UI and MCP Apps, and the catalogs it renders; with `genui`, mounted by `adk_surface::web::genui::router` |
| `GET /surface/genui/sessions/{session}/forms` | Each drawn form sent in the session and where its call is; with `genui` |
| `GET /surface/genui/sessions/{session}/apps/{call}`, `POST …/requests`, `POST …/message` | An app from an MCP server: framed, blocked or not shown here; what it asks the home; the message it suggested, once the person sends it; with `genui-apps`, mounted by `adk_surface::web::genui::apps_router` |

`adk_surface::web::take_over_router(engine, take_over)` adds `POST
/surface/decisions/{id}/take-over` (`{"version", "secret"}` → the outcome) beside a harness that
takes over (spec 3.3 §8.2, §10 H2): the secret goes to the harness's `TakeOver` for the one call
that asked, never to the inbox or the engine's records. A take-over card is headed by what to
type and offers only **Deny** as a decide; **Edit** is offered only where a card shows the
call's own arguments.

| Answer | When |
|---|---|
| `401` | No authenticated caller |
| `403` | A rule of §7.2 or §7.4 refuses the command; `surface.operator_only` for **Stop all** or **Resume all** from a caller outside the group `SurfaceEngineBuilder::stops_need` names (§11 S-I10); `surface.not_here` for every command from a paired device's token |
| `404` | Not the caller's session or decision |
| `400` | A malformed command; a chat or agent origin, which reach the engine in process from their adapters; a `decide` declaring the voice surface or origin, which reaches the engine through the voice surface (`cancelAnswer` stays open) |

What widens a caller's answers comes from the server, never the request: the extractor sets
`surface.presence = confirmed` in the `RequestContext` metadata when the person confirmed it
is them, and `surface.pairedLocal = true` for a paired local terminal.

A paired device's token (`adk.device.id` in the `RequestContext` metadata, spec 3.3 §10 K2)
is never the web home and never a paired local terminal, whatever the request declares: it
reads cards as the terminal row, its presence never comes from metadata, and every audit
record of its caller carries `device`. A record of an answer given after confirming it is
you carries `presence: "confirmed"`.

### Generated types

The OpenAPI document and the TypeScript types under `adk-surface/web/src/generated/` are
generated from the Rust types. `bash scripts/check-surface-api.sh` fails when they drift;
`bash scripts/check-surface-api.sh --write` regenerates them. CI runs the check.

## Related

- [The Web Home](web-home.md) — the page at `/ui/` that reads and acts through this API
- [The Terminal](terminal.md) — the `tui` feature: full screen, inline and JSON
- [Approve with the Image](approve-with-image.md) — a held call's images on every surface: the exact image that would leave, the digest an answer names, changing it before it leaves
- [The Annotated Viewer](annotated-viewer.md) — what an agent saw: each region's backend, frame and transform chain, two backends compared, a corrected region saved as an eval case
- [The Live Camera Surface](live-camera.md) — watching a camera an agent watches: overlays, tracks, watches and zones, the frame governor, the source switch; switch off, edit a zone, stop the stream, raise a card from a frame
- [Chat](chat.md) — the `channels` feature: the Telegram adapter over the kernel's channel contract
- [The Phone](phone.md) — the `mobile` feature: wake-ups from your own kernel, device answers and "Confirm it's you"
- [The Desktop Tray](desktop.md) — Experimental, a separate app: the home in a desktop window and the tray panel at `/ui/tray`
- [Voice and Video](voice.md) — the `voice` feature: spoken answers through the engine with a cancel window, the camera and the screen while their switches are on
- [Your Agents](agents.md) — agents a person adds by asking or by hand: the roster, New agent, settings, `/agent` and the decision that adds one
- [Agent-Drawn UI](genui.md) — the `genui` feature: forms, cards and tables agents draw in threads, never with approval controls; a form's Send asks the drawing agent for the call, held for the person
- [The Website's Views](website.md) — the `website` feature: a prebuilt website's onboarding, site view, weekly review and web editor at `/ui/website`
- [Screen Actions](verbs.md) — the `verb-ui` feature, Experimental: Snooze in Coming up from every surface, and an agent's request that always waits for you
- [The Workflow Observer](workflow.md) — the `workflow` feature: a graph agent's runs, steps and forks on the developer panel's Runs tab
- [The Control Plane](../kernel/control-plane.md) — the kernel routes the web API sits beside
- [Harness Modes and Approvals](../harness/modes-and-approvals.md) — held calls, standing rules, modes
