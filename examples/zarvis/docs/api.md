# Zarvis HTTP API and event contract

The backend mounts every route under `/api/demos/zarvis`, the path the website backend reserves for the demo
(brief §7.1). The standalone binary serves the page at `/` and the API at the same prefix. All bodies are JSON with
`camelCase` keys. Timestamps are RFC 3339 strings in UTC.

## Identity

| Who | How |
|-----|-----|
| **Visitor** | `POST /account` creates a free account and sets the `zarvis_session` cookie (HttpOnly, SameSite=Lax) |
| **Maintainer** | `POST /maintainer/login` with the `ZARVIS_MAINTAINER_TOKEN` value sets the `zarvis_maintainer` cookie; `Authorization: Bearer <token>` also works |

A route marked *account* answers `401 {"error":"account_required"}` without a visitor cookie. A route marked
*maintainer* answers `403 {"error":"maintainer_only"}` without maintainer credentials.

## Types

```ts
type Modes = { text: boolean; voice: boolean; visual: boolean };   // at least one is true

type Account = {
  id: string; name: string; email: string;
  modes: Modes;
  recordingAck: boolean;          // true once the visitor accepted that voice is recorded and subtitled
  credits: number;                // whole credits; 1 credit = US$0.01 of model spend
  createdAt: string;
};

type MindMode = "idle" | "listening" | "speaking" | "thinking" | "acting" | "delegating" | "waiting" | "paused";

type MindState = {
  mode: MindMode;
  mind: "deep" | "voice" | null;  // which model is working
  tools: string[];                // satellites lit: "Web" | "Repo" | "GitHub" | "Memory" | "Project"
  members: string[];              // team orbs shown: "Researcher" | "Analyst" | "Architect" | "Builder" | "Reviewer"
  label: string;                  // the status line under the mic, e.g. "Researching competitors"
};

type Panel =
  | { kind: "list";    id: string; title: string; by: string; items: { title: string; sub?: string; tag?: string }[] }
  | { kind: "compare"; id: string; title: string; by: string;
      options: { name: string; note?: string; best?: boolean; metrics: { label: string; value: number /*0..1*/ }[] }[] }
  | { kind: "steps";   id: string; title: string; by: string; steps: { text: string; state: "done" | "now" | "todo" | "held" }[] }
  | { kind: "code";    id: string; title: string; by: string; language?: string; lines: string[] }
  | { kind: "note";    id: string; title: string; by: string; markdown: string }
  | { kind: "links";   id: string; title: string; by: string; links: { label: string; url: string }[] }
  | { kind: "receipt"; id: string; title: string; by: string; rows: { at: string; what: string; who: string; credits: number }[] };
// `by` is the provenance label in the panel header: "Drawn by Zarvis", "Research", "Sprint 3", ...

type Decision = "pending" | "adopted" | "rejected" | "parked" | "maintainerAdopted" | "maintainerRejected";

type Submission = {
  id: number; kind: "proposal" | "comment"; sprint: number | null;
  title: string | null; body: string; author: string;          // author display name
  status: Decision; reason: string | null;                      // Zarvis's (or the maintainer's) reason
  reply: string | null;                                         // Zarvis's reply to the author
  backlogId: number | null;                                     // the backlog item an adoption created or changed
  createdAt: string; decidedAt: string | null;
};

type MissionStatus = {
  phase: "research" | "project" | "sprints" | "paused";
  step: string;                   // e.g. "competitors", "synthesis", "sprint 2: building"
  progress: number;               // 0..1 within the phase
  sprint: number | null;          // the current or last sprint
  nextSprintAt: string | null;
  spentUsdToday: number; dailyCapUsd: number;
};

type FeedItem = { id: number; at: string; kind: string; title: string; detail: string | null; costUsd: number | null };
```

## Routes

| Method and path | Auth | Request | Response |
|-----------------|------|---------|----------|
| `GET /state` | — | — | `{ account: Account \| null, maintainer: boolean, mission: MissionStatus, mind: MindState, project: { title: string, summary: string } \| null, sprints: SprintSummary[], models: { deep: string, voice: string, team: string }, limits: Limits }` |
| `GET /events` | — | — | `text/event-stream` of public mission events (below) |
| `POST /account` | — | `{ name, email, modes: Modes, recordingAck: boolean }` | `Account`; `400` when `modes.voice` is true and `recordingAck` is false |
| `PATCH /account` | account | `{ modes?: Modes, recordingAck?: boolean }` | `Account` |
| `POST /logout` | account | — | `204` |
| `POST /ask` | account | `{ text: string, conversationId?: string, image?: string /*data: URL, visual mode only*/, channel: "text" \| "voice" }` | `text/event-stream` of turn events (below); `402 {"error":"credits_exhausted"}` at zero credits |
| `POST /voice/session` | account, voice mode, `recordingAck` | `{ sdp: string }` | `{ session: { id: string }, transport: { type: "webrtc", sdp: string } }` — the SDP answer from OpenAI's Live API |
| `POST /voice/transcript` | account | `{ conversationId: string, role: "user" \| "assistant", text: string }` | `204` — stores a finished subtitle line in the recording |
| `GET /project` | — | — | `{ title, summary, markdown, epics: Epic[], backlog: BacklogItem[], research: ResearchNote[] }` |
| `GET /sprints` | — | — | `SprintSummary[]` |
| `GET /sprints/:n` | — | — | `{ sprint: SprintSummary, report: string /*markdown*/, deliverables: Deliverable[], comments: Submission[] }` |
| `GET /submissions` | — | `?kind=proposal\|comment&sprint=n` | `Submission[]` visible to everyone: adopted, parked and maintainer-decided ones |
| `GET /submissions/mine` | account | — | `Submission[]`, the visitor's own, rejected ones included |
| `POST /submissions` | account | `{ kind: "proposal" \| "comment", sprint?: number, title?: string, body: string }` | `Submission` with `status: "pending"`; the decision arrives as a `decision` event and in `/submissions/mine`; `429` past the daily limit |
| `GET /history` | account | — | `{ conversations: { id, startedAt, channel, lines: { role, text, at }[] }[] }` |
| `DELETE /history/:conversationId` | account | — | `204` — removes the transcript and the memories drawn from it |
| `GET /feed` | — | `?after=id` | `FeedItem[]`, newest last |
| `POST /maintainer/login` | — | `{ token }` | `204` |
| `GET /maintainer/queue` | maintainer | — | `{ parked: Submission[], publish: PublishRequest[] }` |
| `POST /maintainer/submissions/:id` | maintainer | `{ decision: "adopt" \| "reject", note?: string }` | `Submission` |
| `POST /maintainer/publish/:id` | maintainer | `{ decision: "approve" \| "deny" }` | `PublishRequest` |
| `POST /maintainer/mission` | maintainer | `{ action: "pause" \| "resume" \| "runSprint" }` | `MissionStatus` |
| `POST /maintainer/credits` | maintainer | `{ email, credits }` | `Account` |

```ts
type SprintSummary = { n: number; goal: string; status: "planned" | "active" | "review" | "done";
                       items: number; done: number; comments: number; startedAt: string | null; endedAt: string | null };
type Epic = { id: string; title: string; why: string };
type BacklogItem = { id: number; epic: string; title: string; detail: string; origin: string /*"zarvis" | "proposal:12" | "comment:40" | "maintainer"*/;
                     status: "todo" | "inSprint" | "done" | "dropped"; priority: number; sprint: number | null };
type ResearchNote = { id: number; track: "codebase" | "competitors" | "technical" | "demand" | "foresight"; title: string; markdown: string; sources: string[]; at: string };
type Deliverable = { id: number; backlogId: number | null; kind: "rfc" | "design" | "code" | "review" | "report"; title: string; markdown: string; at: string };
type PublishRequest = { id: number; kind: string; title: string; body: string; status: "held" | "approved" | "denied"; requestedAt: string; decidedAt: string | null };
type Limits = { proposalsPerDay: number; commentsPerDay: number; maxBodyChars: number; signupCredits: number };
```

## Events

Both streams send `event: <type>` with a JSON `data:` line.

**Public stream (`GET /events`)** — what Zarvis is doing on the v4 mission, for every visitor:

| Event | Data |
|-------|------|
| `mind` | `MindState` of the mission |
| `mission` | `MissionStatus` |
| `spark` | `{ text }` — a short thought summary that drifts out of the core |
| `feed` | `FeedItem` |
| `sprint` | `SprintSummary` |
| `decision` | `Submission` — a public decision (adopted, parked, maintainer-decided) |
| `project` | `{ title, summary }` — the v4 project changed |

The stream sends a `mind` and a `mission` event first, then a comment line every 20 seconds to keep proxies open.

**Turn stream (`POST /ask`)** — one visitor's turn:

| Event | Data |
|-------|------|
| `mind` | `MindState` for this turn |
| `spark` | `{ text }` |
| `tool` | `{ name: string /*satellite name*/, state: "start" \| "end", detail?: string }` |
| `delta` | `{ text }` — streamed answer text |
| `panel` | `Panel` |
| `toast` | `{ text }` — e.g. "Saved to memory: prefers code first" |
| `submission` | `Submission` — a proposal Zarvis filed from the conversation |
| `done` | `{ text: string, conversationId: string, costCredits: number, credits: number }` |
| `error` | `{ message: string }` |

Visitor-specific decisions on their own submissions also arrive on the public stream as `decision` events whose
`author` matches; rejected submissions are sent only to the author's turn stream and `/submissions/mine`.

## Voice (GPT-Live)

1. The browser creates an `RTCPeerConnection`, adds the microphone track, opens the `oai-events` data channel, creates
   the offer and waits for ICE gathering.
2. `POST /voice/session { sdp }`; the backend calls `POST https://api.openai.com/v1/live/sessions` with
   `{"session":{"model":"gpt-live-1.1","instructions":…,"delegation":{"type":"client"},…},"transport":{"type":"webrtc","sdp":…}}`
   and returns the answer unchanged.
3. The browser applies the answer and waits for `session.started` on the data channel.
4. `session.input_transcript.delta` and `session.output_transcript.delta` drive the subtitles; finished lines go to
   `POST /voice/transcript`.
5. On `session.delegation.created`, the browser sends the visitor's words since the last delegation to `POST /ask` with
   `channel: "voice"`, renders the turn events, and when `done` arrives sends
   `{"type":"session.commentary.append","delegation_id":<id>,"content":<answer, at most 500 tokens>}` so the voice
   mind speaks the deep mind's answer.
