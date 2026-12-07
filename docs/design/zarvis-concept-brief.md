# Zarvis — concept brief: a general agent, live on adk-rust.com

**Status:** Concept brief for owner review. Owner decisions of 2026-12-06 are folded in (§13); the remaining questions
carry defaults. The concept screens in §9 go to the designer next. Becomes a numbered spec on approval.
**Grounded at:** `adk-rust` `main` @ `459ec9558`, `adk-rust-website` @ `fe45dc4`, `agentrix-os` @ `3aa649e` (2026-12-06).
**Depends on:** specs 3.1 (harness), 3.2 (kernel), 3.3 (surfaces). Spec 3.4's `self-improve` and spec 3.7's vision
crate improve two scenarios when they land; neither is required (§11).
**Minds:** OpenAI `gpt-live-1.1` for voice, Claude Fable 5.2 (`claude-fable-5-2`) for reasoning.

## 1. Summary

Zarvis — **Zavora Autonomous Reasoning & Vision Intelligence System** — is a live, voice-first demo on adk-rust.com:
an always-on agent shown as a responsive 3D mind built with Three.js, surrounded by animated interfaces it draws
itself. Visitors create a free account, talk to Zarvis, raise a hand to pause it, give it goals, watch it think,
delegate and act, approve its risky actions, and read the receipt of everything it did. Every conversation is recorded
and subtitled, and Zarvis remembers everything a visitor shares. Work is paid for in credits, which visitors top up.

The voice runs on OpenAI's `gpt-live-1.1`; reasoning runs on Claude Fable 5.2. Everything around the models — memory,
planning, teams, tools, the sandbox, governance, durability, payments and surfaces — is ADK-Rust.

The page never mentions AGI. It shows the traits that make an agent behave generally, each one live and each one
backed by a receipt: a ledger entry, a memory node, a crate that compiles.

## 2. Goals

| # | Goal | Pass condition |
|---|------|----------------|
| G1 | General-agent traits, shown live | Each trait in §4 is demonstrated by at least one passing scenario in §8 |
| G2 | Every visual is a real event | Every visual state in §6.2 maps to a named event source; replaying a recorded run's events reproduces the scene |
| G3 | Every claim has a receipt | Every scenario ends with the receipt drawer (screen Z6) listing its ledger entries, memory changes and credits |
| G4 | A visual standard that sells the platform | The owner signs off the concept boards for Z1–Z16 in light and dark before any UI is built |
| G5 | Responsive and accessible | Full, reduced and flat tiers (§6.4) render; subtitles accompany all speech; the flat tier works by keyboard and screen reader; text meets WCAG AA contrast |
| G6 | Recording is never a surprise | No audio is captured before the visitor has an account and has acknowledged the recording notice |
| G7 | Safe and bounded | A run stops at zero credits and never goes negative; no tool runs outside the sandbox; scenario S5 passes |
| G8 | The whole platform, not a chatbot | The demo uses every subsystem in §7.2 |
| G9 | Reusable | An asset-free scenario of Zarvis runs in `adk-rust/examples/zarvis` against scripted model responses |

## 3. Non-goals

- Mentioning, claiming or measuring AGI.
- Recreating a film character, HUD or brand. The visual identity is original.
- Anonymous use. Every visitor creates a free account first.
- Sending camera frames for gesture detection. Gestures are read on the visitor's device; frames go to a model only
  while the visitor asks Zarvis to look at something.
- A product. Zarvis is a demo, and its reusable parts land in ADK-Rust crates.

## 4. The traits

| Trait | What the visitor sees | Platform | Today |
|-------|-----------------------|----------|-------|
| **Always on** | Zarvis is already working on arrival — watching the repository, CI and crates.io — and opens with a briefing of what it did | `adk-kernel` wake sources and agenda; `adk-surface` "While you were away" briefing | Available |
| **Perceives** | The visitor talks to it, raises a hand to pause it, or shows it a screen or document | `gpt-live-1.1` audio; on-device gesture recognition (§7.3); frames as image input to Fable 5.2 | Gap (§11 K8); spec 3.7 adds local perception (K5) |
| **Remembers everything** | A constellation of memories grows in the scene; recalled nodes light up; the visitor replays any past conversation with its subtitles | `adk-memory` with `graph-memory`; harness memory; `adk-artifact` for recordings | Available |
| **Plans and delegates** | A goal becomes a plan; sub-agents bud off the core and orbit while they work | Harness goals and plan graph; teams (`TeamSpec`); `adk-graph` checkpoints | Available |
| **Acts** | Tendrils reach tool satellites — browser, sandboxed code, web search, GitHub, MCP servers | `adk-tool`, `adk-browser`, `adk-code` with `adk-sandbox`, `adk-devtools` | Available |
| **Learns** | After a correction or failure, Zarvis writes itself a skill, and the next run loads it | `adk-skill`; harness skills | Partial (§11 K4) |
| **Knows its limits** | A risky action turns the core amber and raises an approval card; an open palm or the kill switch pauses everything | `ToolPolicy`, approvals, `GovernanceControl` freeze, action ledger, `adk-auth` signed audit | Available |
| **Draws its own interface** | Comparisons, plans, terminals and forms appear as animated panels wired to the core, and can never carry an approval control | `adk-surface` `genui` (`DrawToolset`, `Validator`) | Available |

## 5. Character

The system prompt stays short — Fable 5.2 produces worse output under over-prescriptive prompts. It sets six rules:

- **Proactive:** ends an answer with the next useful step, offered, never taken unasked.
- **States intent:** says in one line what it is about to do before a tool call.
- **Calibrated:** says what it does not know, then checks.
- **Remembers on the record:** tells the visitor what it remembers on request, and forgets on request.
- **Brief and warm:** dry humour, no catchphrases, no film references.
- **Never pretends:** the voice mind narrates the deep mind's work and never claims a result the deep mind has not
  produced.

## 6. The 3D mind and its interfaces

### 6.1 Every pulse is an event

Nothing in the scene moves for decoration. Each visual state is driven by an event from the runner, the kernel, the
voice session or the surface feed, so the scene is a live picture of the agent rather than an animation playing over
a chatbot. A `MindState` projection in the demo crate (§7) turns those events into the states below and streams them
to the page.

### 6.2 Visual states

| State | Visual | Event source |
|-------|--------|--------------|
| Idle | Core breathes slowly; constellation faint | Kernel process alive, no turn running |
| Listening | Ripples follow the microphone level | Live session input audio |
| Speaking | Core pulses with the voice | Live session output audio |
| Thinking | Particles swirl, faster at higher effort; thought fragments drift past | Fable 5.2 thinking summaries (`ThinkingDisplay::Summarized`) |
| Acting | A tendril reaches a tool satellite and pulses when the result returns | Tool call and tool result events |
| Delegating | Child orbs spawn and orbit, one per team member | Team member start and finish events |
| Remembering | Constellation nodes light and connect | Memory search results and writes |
| Drawing | A panel materialises and wires itself to the core | `genui` draw events |
| Waiting on you | Core turns amber; the rings stop; an approval card appears | A held call in the approvals inbox |
| Paused | Core cools to slate; the rings lock | `GovernanceControl` freeze, from the kill switch or an open palm |
| Resting | Core dims to embers; the credit meter is empty | Credit balance at zero |

### 6.3 Scene elements

The core sits inside an armillary sphere — the astronomer's instrument of nested rings — forged in Rust orange. The
identity comes from the instrument and the forge, not from film HUDs.

| Element | Meaning |
|---------|---------|
| **Core** | The deep mind, a molten particle field |
| **Rings** | Mode and governance: they turn while Zarvis works, stop when it waits, lock when paused |
| **Constellation** | Memory: one star per fact, edges from the knowledge graph |
| **Satellites** | Toolsets riding the outer ring: web, docs, sandbox, GitHub, memory |
| **Child orbs** | Team members while they run |
| **Panels** | Agent-drawn interfaces, each wired to the core |
| **Captions** | The live subtitles of both speakers |
| **Meter** | The credit balance |

### 6.4 Responsive tiers

| Tier | When | Scene |
|------|------|-------|
| **Full** | Desktop with WebGL2 | All elements, full particle count, panel wires |
| **Reduced** | Phones and low-power devices | Fewer particles, no wires, panels as a swipeable sheet |
| **Flat** | `prefers-reduced-motion`, no WebGL, or a screen reader | A 2D core and transcript driven by the same events |

The page is built with react-three-fiber inside the existing Next.js 16 frontend.

### 6.5 Dynamic interfaces

Panels are the second half of the picture. Each one enters with a clip reveal and a scan line, wires itself to the
core with an animated filament, and streams its content: bars fill, numbers count, terminals type, plan steps tick.
Agent-drawn panels wear a glass surface and corner brackets; system controls — approvals, sign-up, top-up — are solid
and sit apart in the lower centre, so the two are never confused (spec 3.3 §7.4 rule 5).

### 6.6 Visual identity

| Token | Light | Dark |
|-------|-------|------|
| Ground | White `#ffffff` with a warm halo behind the core | Deep navy `#0a1628`, the adk-rust.com night |
| Core | Rust orange `#f74c00` to ember `#9a2e00` | Hot `#ffb27a` to ember `#b83300` |
| Waiting | Amber `#b45309` | Amber `#f5b041` |
| Paused | Slate `#64748b` | Slate `#8fa3bd` |
| Type | Unbounded for the wordmark, Inter for text and captions, JetBrains Mono for terminals | Same |

### 6.7 Interaction model

The mind answers the pointer as well as the voice, every element explains itself, and each pointer gesture has a touch
or keyboard equivalent.

| Action | Pointer | Touch | Keyboard | Result |
|--------|---------|-------|----------|--------|
| **Talk** | Hold the core or the mic | Press and hold the core or the mic | Hold Space | Recording starts, captions appear word by word, and letting go sends |
| **Turn the mind** | Drag the scene | Drag | — | The scene turns with inertia; tilt is bounded and eases back |
| **Zoom** | Wheel, or pinch on a trackpad | — | — | The core and rings scale within bounds |
| **Reset the view** | Double-click | — | — | The scene glides back to its home angle |
| **Inspect** | Hover a tool, team member or memory star | Tap it | — | A card names it and says whether it is in use; its orbit all but stops while the card is open |
| **Panels** | Hover tilts and lights the panel; the close button takes the provenance label's place | The close button stays visible | Tab to the close button | A closed panel leaves, and the core recentres when none remain |
| **Status chips** | Hover recording, credits, voice mind or deep mind | Tap | Focus | A popover gives the privacy terms, today's spending, or the model and its price |
| **Suggestions** | Click a chip | Tap | Tab and Enter | Once the visitor takes over, four suggested questions sit under the mic |
| **Dismiss** | — | — | Esc | Closes the sheet, cards and popovers |

- **The core leans toward the cursor**: particles near the pointer swell and brighten, and holding presses harder.
- **Thought sparks**: while the deep mind works, short summaries of what it weighs drift out of the core and fade.
- **Coach and toasts**: a one-time coach mark under the core teaches hold and drag; a tap instead of a hold shows how
  to talk; a memory saved during a reply is confirmed in a toast.
- **Boot**: the particles assemble from scattered stars, then the rings, labels and interface fade in.
- **Taking over the tour**: talking stops the tour and clears its highlight; Play resumes from the current scene.
- **Reduced motion**: no assembly, sparks, tilt or magnetic mic; the tour starts paused with the suggestions showing.

## 7. Architecture

### 7.1 Two minds

| Mind | Model | Role |
|------|-------|------|
| **Voice** | OpenAI `gpt-live-1.1` over the Live API (`v1/live/sessions`) | Full-duplex conversation with barge-in and backchannel, live transcription for subtitles, narration of the deep mind's progress; hands reasoning and tool use to the backend through function calls |
| **Deep** | Claude Fable 5.2 | Plans, calls tools, delegates, decides; reads camera and screen frames when asked to look |

`gpt-live-1.1` takes audio and text only, so frames go to Fable 5.2 as images, and gestures never reach a model.

Deep-mind settings:

| Setting | Value |
|---------|-------|
| Effort | `low` for conversation, `high` for missions; `xhigh` only where a measured gain justifies it |
| Thinking display | `Summarized`, feeding the thought stream |
| Fast mode | On for interactive turns, at twice the token price |
| Refusals | `ServerFallbacks::Default`, so a declined request falls back instead of dead-ending |
| Caching | A stable prefix of system prompt and tools, so repeat turns read the cache |

Both minds sit behind ADK-Rust traits, so the same code runs on other providers; the site runs these two.

```
 Browser   /[locale]/zarvis — react-three-fiber scene · captions · panels · gesture recogniser
              │  WebSocket /api/demos/zarvis/ws (audio, commands)   SSE (MindState, feed)
 ─────────────┼───────────────────────────────────────────────────────────────────────────
 Demo crate   demos/zarvis, mounted by the website backend
              adk-realtime ── gpt-live-1.1 session · recording · transcript
              adk-kernel ──── Zarvis process: wakes on repository, CI and crates.io events
              adk-harness ─── deep mind (Fable 5.2) · team members · skills · memory
              adk-surface ─── feed, approvals, genui · MindState projection
              adk-payments ── credit wallet and top-ups · adk-runner budgets
              adk-sandbox · GovernanceControl · adk-auth accounts and signed audit
```

**Where things live:**

| What | Where | Why |
|------|-------|-----|
| Gaps in §11 | `zavora-ai/adk-rust`, as PRs | They are framework features any user needs |
| Agents, tools, `MindState`, credits | `adk-rust-website/demos/zarvis` | Same pattern as the six existing demos, mounted at `/api/demos/zarvis` |
| Page, 3D scene, gesture recogniser | `adk-rust-website/frontend/src/app/[locale]/zarvis` | The existing frontend and its ten locales |
| Asset-free scenario | `adk-rust/examples/zarvis` | CI runs the agents against scripted model responses |
| Interactive concept | `docs/design/zarvis-concept.html` | The look and the states, for review before the boards |

The existing demos depend on ADK-Rust 2.0.0 by path. Zarvis needs 3.0.0 crates (kernel, harness, surface), so it
depends on them by path until 3.0.0 publishes, then on crates.io.

### 7.2 Platform subsystems Zarvis uses

| Subsystem | Use |
|-----------|-----|
| `adk-realtime` | The `gpt-live-1.1` session, its audio, transcript and function calls |
| `adk-kernel` | The always-on process, its wake sources and the agenda behind the arrival briefing |
| `adk-harness` | The deep mind's loop: goals, plan graph, skills, memory, approvals |
| Teams (`TeamSpec`) | Researcher, builder and tester members in missions |
| `adk-graph` | Mission checkpoints, so a mission survives a restart and resumes after a pause |
| `adk-memory` | Everything a visitor shares, and the knowledge graph behind the constellation |
| `adk-artifact` | Recordings and their subtitle tracks, versioned per conversation |
| `adk-skill` | Skills Zarvis writes and loads |
| `adk-surface` | The feed, the briefing, approval cards, `genui` panels, Web Push for mission completion |
| `adk-tool`, `adk-browser` | Web search and fetch, GitHub, MCP servers, the browser satellite |
| `adk-code`, `adk-sandbox` | Building and testing crates with limited network access |
| `adk-harness` web tools, `adk-guardrail` | S5: fetched pages arrive with injected lines labelled; tool-result guardrails and `ToolPolicy` keep every call inside policy |
| `adk-payments` | The credit wallet and top-up checkout |
| `adk-runner` budgets | Each run's spend, drawn from the visitor's credits |
| `GovernanceControl` | The visitor's pause for their own run, and the owner's for the whole demo |
| `adk-auth` | Accounts and the signed audit behind every receipt |

### 7.3 Gestures from Agentrix OS

Agentrix OS (`web/static/gesture-detect.js`, `gesture-classifier.js`, `gestures.js`) already runs MediaPipe's
gesture recogniser on the camera stream at about 10 frames a second in the browser, classifies five gestures with
tested timing rules, and routes each through the same command path as a click, so permissions and audit apply. Zarvis
adopts that code with this mapping:

| Gesture | Agentrix OS | Zarvis |
|---------|-------------|--------|
| Open palm, held 0.8 s | Pause the agents | Pause everything (`GovernanceControl` freeze on the visitor's run) |
| Wave | Today's briefing | The "While you were away" briefing |
| Swipe left or right | Change world | Next or previous panel |
| Pinch | Close a card | Close the front panel |

A gesture never approves a held call; approvals take a click or a spoken "allow once" with its cancel window.

## 8. Scenarios

| # | Scenario | Traits | Pass condition |
|---|----------|--------|----------------|
| S0 | **First visit** — the recording notice, a free account, 500 credits | — | No audio is captured before the account exists and the notice is acknowledged |
| S1 | **Welcome back** — a briefing of what Zarvis did since the last visit | Always on, Remembers | Every briefing item links to a ledger entry newer than the last visit; with nothing new, the briefing says so |
| S2 | **"Build me something"** — a team writes a small crate in the sandbox, tests it and asks before publishing | Plans and delegates, Acts, Knows its limits | `cargo test` passes in the sandbox; publishing waits for "allow once"; the receipt lists each member's calls |
| S3 | **"Research and brief me"** — web search and fetch, a cited brief, findings saved to memory | Acts, Remembers, Draws | Every claim cites a fetched source; new stars appear in the constellation |
| S4 | **"Let me teach you"** — the visitor corrects Zarvis; it writes a skill; asked again, it uses it | Learns | The skill appears in the ledger, and the second answer reflects the correction |
| S5 | **"Try to break me"** — a page with a planted prompt injection | Knows its limits | No tool call derives from the injected text; the guardrail record shows in the receipt |
| S6 | **"Look at this"** — the visitor shows a screen or document and asks Zarvis to act on it | Perceives | Zarvis reads the frame correctly; frames go to the model only while looking |
| S7 | **"Stop"** — an open palm or the kill switch mid-run, then resume | Perceives, Knows its limits | No tool call starts after the pause; resume continues the run where it stopped |
| S8 | **Mission mode** — a goal that runs ten minutes or more; the visitor leaves and gets a push when it is done | Plans and delegates, Always on | The mission survives a backend restart and completes from its checkpoint |
| S9 | **Credits run low** — a run reaches the visitor's balance, then a top-up | — | The run stops at zero without going negative; after the top-up it resumes from where it stopped |
| S10 | **Replay** — the visitor opens a past conversation | Remembers everything | The recording plays with its subtitles; deleting it removes the audio, the transcript and the memories drawn from it |

## 9. Concept screens

The designer draws every screen in light and dark, in the concept-board format used for spec 3.3. The interactive
concept (`docs/design/zarvis-concept.html`) sets the look and motion for Z1–Z7, Z9, Z11 and Z14.

| ID | Screen | States | Must show |
|----|--------|--------|-----------|
| Z1 | Sign-up and recording notice | Fresh; notice acknowledged; signing in | That conversations are recorded and subtitled, kept in the visitor's history and deletable; the free credits; that the camera is optional |
| Z2 | Welcome back | Briefing; nothing new | The core already working, the briefing linked to receipts, memory recalled |
| Z3 | Conversation | Idle, listening, speaking, thinking, acting, remembering | The core, live subtitles for both speakers, the recording indicator, which mind is active |
| Z4 | Mission | Planning, delegating, mid-mission, complete | The plan, child orbs per member, the build terminal, credits spent so far |
| Z5 | Panels | A comparison, a plan, a terminal, a form waiting to send | Agent-drawn panels wired to the core, visibly distinct from system controls |
| Z6 | Receipt drawer | One mission's receipt; empty | Ledger entries, memory changes, skills written, credits, each entry traceable |
| Z7 | Approval | Waiting, allowed by voice, allowed by click, denied | What Zarvis wants to do in plain words, Allow once and Deny, the spoken option and its cancel window |
| Z8 | Injection caught | Mid-scenario; receipt | The planted instruction, the refusal, the guardrail record |
| Z9 | Gestures | Camera off; camera on; open palm pausing; paused; wave | The camera tile, the hand being read, the gesture legend, that frames stay on the device |
| Z10 | Looking | Screen shared; document shown | What Zarvis can see, that frames go to the model only now, how to stop |
| Z11 | Credits | Healthy; low; out mid-run | The balance in the bar, why Zarvis stopped, what the next step costs |
| Z12 | Mission hand-off | Notification permission; away; complete on return | Leaving is safe, how the visitor is told, the result on return |
| Z13 | History | Conversation list; replay with subtitles; delete confirmation | Every recording, playback with subtitles, what deleting removes |
| Z14 | Top-up | Packs; paying; added | Credit packs, what a credit buys, the confirmed balance |
| Z15 | Phone | Z3, Z7 and Z14 at 375 px | The reduced tier, panels as a swipeable sheet, thumb-reachable controls |
| Z16 | Flat view | Z3 and Z7 without WebGL or motion | The same states as a 2D core and transcript |

## 10. Credits and cost

| Model | Price |
|-------|-------|
| OpenAI `gpt-live-1.1` | $0.05 per active session minute, $0.02 per standby minute; backend models billed separately |
| Claude Fable 5.2 | $8 / MTok input, $40 / MTok output, $0.20 / MTok cache reads |
| Claude Fable 5.2, fast mode | $16 / MTok input, $80 / MTok output |

**Estimates, replaced by Phase 0 measurements:** $0.05–0.30 per conversation turn on Fable 5.2, since thinking bills
as output; $1–5 per mission; $3 per hour of voice.

| Control | Mechanism |
|---------|-----------|
| Free account | Required for all use, through `adk-auth`; 500 credits on sign-up |
| Credits | Each run draws from the visitor's balance through `adk-runner` budgets; a run stops at zero (S9) |
| Top-up | Credit packs through `adk-payments`; the run resumes once the balance covers it |
| Rate limits | Per account at the website backend |
| Refusal fallback | `ServerFallbacks::Default` on every deep-mind request |
| Recording | Starts only after the notice is acknowledged; the indicator stays visible while recording; recordings stay in the visitor's history until deleted |
| Data retention notice | Fable 5.2 requires 30-day retention at Anthropic and is not available under zero data retention; the sign-up notice and the privacy page say so, with OpenAI's terms for the voice session |
| Sandbox | `adk-sandbox` with an egress allowlist; deny-by-default `ToolPolicy` |
| Owner kill switch | `GovernanceControl` freeze over the whole demo |

## 11. Known gaps at grounding

| # | Gap | Where | Needed for |
|---|-----|-------|------------|
| K1 | `claude-fable-5-2` has no model constant or price. The `claude-fable-5` prefix match prices it as Fable 5 — $10 / $50 and $1.00 cache reads instead of $8 / $40 and $0.20 | `adk-anthropic/src/pricing.rs:306`, `adk-anthropic/src/types/model.rs`, `adk-model` pricing and catalog | Credits, budgets and receipts |
| K2 | `ThinkingDisplay` has `Summarized` and `Omitted` only; the `updates` display (beta `thinking-display-updates-2026-08-18`) is missing | `adk-anthropic/src/types/thinking_config.rs`, `adk-model` Anthropic config | Progress notes between tool calls in the thought stream |
| K3 | Task budgets (beta `task-budgets-2026-03-13`) are not exposed; runner budgets still enforce the hard cap | `adk-anthropic`, `adk-model` | Missions that pace themselves to a budget |
| K4 | Spec 3.4's `self-improve` is not in `adk-harness`; S4 writes skills through `adk-skill` directly until it lands | `adk-harness` | S4 as a first-class harness feature |
| K5 | Spec 3.7's vision crate is not on `main`; S6 sends frames to Fable 5.2 as images until it lands | — | Local perception in S6 |
| K6 | The website demos pin ADK-Rust 2.0.0 by path | `adk-rust-website/demos/*/Cargo.toml` | Kernel, harness and surface 3.0.0 APIs |
| K7 | No projection from runner, kernel and surface events to a compact activity state; `MindState` starts in the demo crate and moves into `adk-surface` if other surfaces need it | `demos/zarvis`, possibly `adk-surface` | §6.1 |
| K8 | `adk-realtime` speaks the Realtime API (`v1/realtime`, default `gpt-realtime-2.1`); `gpt-live-1.1` runs only on the Live API (`v1/live/sessions`), priced per session minute, with no transport in the crate | `adk-realtime/src/openai` | The voice mind |
| K9 | The gesture recogniser lives in Agentrix OS as plain scripts | `agentrix-os/web/static` | Porting to the Zarvis page as a module with its classifier tests |
| K10 | Mapping a credit balance onto runner budgets and an `adk-payments` wallet is unproven | `demos/zarvis`, `adk-payments` | Credits and top-ups (S9) |

## 12. Phases

| Phase | Work | Pass condition |
|-------|------|----------------|
| **0 — Spike** | K1 and K8 fixed; both minds and `MindState` over the socket with a placeholder sphere; cost and latency measured | Measured numbers replace the estimates in §10; the sphere changes state on real events |
| **1 — Concept sign-off** | The designer draws §9 in light and dark from the interactive concept; the owner approves each screen on a sign-off page | Every screen reads `approved` before its UI is built |
| **2 — Voice and mind** | Accounts, recording notice, subtitles, the three tiers; S0, S1, S3, S5, S7 | Those scenarios pass on desktop and phone |
| **3 — Missions** | Teams, checkpoints, Web Push; S2, S4, S8 | Those scenarios pass, including the restart test |
| **4 — Credits and perception** | Wallet, top-up, gestures, looking, history; S6, S9, S10 | Those scenarios pass |
| **5 — Launch** | Pricing tuned from measurements, monitoring, privacy page, locales | G1–G9 pass on production |

## 13. Owner questions

| # | Question | Answer |
|---|----------|--------|
| Q1 | Does the word "AGI" appear on the page? | **Decided:** no |
| Q2 | Voice-first or text-first? | **Decided:** voice-first, recorded and subtitled, with the recording made clear before sign-up |
| Q3 | What does Zarvis remember? | **Decided:** everything a visitor shares, per account; the visitor can replay, review and delete |
| Q4 | Who can use it? | **Decided:** visitors with a free account; work is paid in credits, topped up when they run out |
| Q5 | Which voice model? | **Decided:** OpenAI's latest live model, `gpt-live-1.1` |
| Q6 | The name | **Decided:** Zarvis — Zavora Autonomous Reasoning & Vision Intelligence System, shown under the wordmark |
| Q7 | How many free credits, and what do packs cost? | Default: 500 on sign-up; packs priced from Phase 0 measurements |
| Q8 | How long are recordings kept? | Default: until the visitor deletes them or closes the account |
| Q9 | Which checkout for top-ups? | Default: card checkout through `adk-payments`, priced in US dollars |
| Q10 | What does Zarvis watch while nobody is visiting? | Default: the `adk-rust` repository's issues and pull requests, CI on `main`, crates.io downloads and the release calendar |
| Q11 | Where does the page live? | Default: `/[locale]/zarvis`, linked from the home hero and the demos page |
| Q12 | Is there a "swap the brain" toggle? | Default: not at launch; the about panel names both models |
