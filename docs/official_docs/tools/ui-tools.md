# UI Tools

An agent draws forms, cards, tables and screens in a person's thread with the render tools of
`adk-surface`'s `genui` feature (spec 3.3 §7.4 rule 5). A drawing never contains approval
controls or a decision's words, and a form's **Send** never runs a tool: it asks the drawing
agent for the call, which the agent holds for the person to decide on the home's own card.
[Agent-Drawn UI](../surfaces/genui.md) covers the whole feature.

![A form an agent drew in the web home](../images/surfaces/genui-form-light.png)

```toml
[dependencies]
adk-surface = { version = "3.1.0", features = ["web", "genui"] }
```

```rust,ignore
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_surface::genui::DrawToolset;

let agent = LlmAgentBuilder::new("finance")
    .model(model)
    .tool(Arc::new(send_invoice))
    .toolset(Arc::new(DrawToolset::forms()))
    .build()?;
```

| Tool | Purpose |
|------|---------|
| `render_form` | Fields and actions: each action asks for one of the agent's tools with constants and field values, and the person decides before it runs |
| `render_card` | A title and label and value rows |
| `render_table` | A title, column headings and rows |
| `render_screen` | A2UI v0.9.1 components of the `forms` 1.0 catalog |
| `patch_surface` | The next version of a surface drawn earlier |
| `delete_surface` | Removes a surface from the thread |

Every drawing is checked on the server before any surface shows it. A refused drawing is a
tool error that tells the agent why, and the thread shows a plain notice such as "Finance
tried to show something that looks like a decision. It wasn't shown."

> **Note:** `adk-ui` 2 is retired (spec 3.3 decision 11). Its 2.2 releases are built on `adk-core` 2,
> so an ADK-Rust 3 agent cannot register its tools; see
> [Moving from adk-ui 2](../surfaces/genui.md#moving-from-adk-ui-2) for each tool's replacement.
> `adk-ui` 3 adds [extension catalogs](../surfaces/genui.md#extension-catalogs) to `genui` instead.

## UI protocols in adk-server

The REST server negotiates the UI protocol a client renders; the constants and capability specs
live in `adk_server::ui_protocol`.

| Profile | Value |
|---------|-------|
| ADK UI (default, deprecated) | `adk_ui` |
| A2UI | `a2ui` |
| AG-UI | `ag_ui` |
| MCP Apps | `mcp_apps` |

A run request selects a profile with the `x-adk-ui-protocol` header or its `uiProtocol` /
`ui_protocol` field; an unknown profile is rejected with `400 Bad Request` naming the
supported ones. A client that names none gets `adk_ui`.

**Name a protocol.** `adk_ui` is deprecated. Every 3.x release serves it and keeps it the default,
and ADK-Rust 4.0 removes it: clients that name no protocol read its event stream, so removing it
in a minor release would break them. The server logs a warning for each run on it.

| A client that | Names | Reads |
|---|---|---|
| Is new, or can change how it reads events | `uiProtocol: "ag_ui"`, `uiTransport: "protocol_native"` | AG-UI events |
| Renders A2UI surfaces | `uiProtocol: "a2ui"` | `{"ui_protocol": "a2ui", "event": …}`, the ADK event under `event` |
| Is an MCP Apps host | `uiProtocol: "mcp_apps"` | `{"ui_protocol": "mcp_apps", "event": …}` |
| Names none, or `adk_ui` | — | The ADK event with no wrapper, until 4.0 |

On `/api/run_sse`, `adk_ui` answers `404` when the session does not exist; the other profiles
create it.

`GET /api/ui/capabilities` returns each profile's versions, implementation tier, features,
limitations and deprecation, and the `/api/ui/initialize`, `/api/ui/message`, and
`/api/ui/notifications/*` routes serve MCP Apps hosts. An `AgUiExtension` set with
`ServerBuilder::with_ag_ui_extension` adds to protocol-native AG-UI runs; `adk-surface`'s
`GenuiAgUi` sends drawings as `a2ui-surface` activities and holds a form sent through
`forwardedProps.a2uiAction` ([Over AG-UI](../surfaces/genui.md#over-ag-ui)). `adk-surface`'s
`genui-apps` feature is a governed MCP Apps host ([Apps from MCP servers](../surfaces/genui.md#apps-from-mcp-servers)).

## AG-UI decisions

A protocol-native AG-UI run (`uiProtocol: "ag_ui"`, `uiTransport: "protocol_native"`)
carries calls held for approval as AG-UI interrupts (spec 3.3 §10 S2), following AG-UI
1.0's interrupt-aware run lifecycle
([Interrupts](https://docs.ag-ui.com/concepts/interrupts)). With an approval service
(`ServerBuilder::with_approval_service`), every call the run holds is submitted to the
inbox, and the run ends with one interrupt per held call instead of a success:

```json
{
  "type": "RUN_FINISHED",
  "threadId": "thread-1",
  "runId": "run-1",
  "outcome": {
    "type": "interrupt",
    "interrupts": [{
      "id": "apr_5f0c…",
      "reason": "tool_call",
      "message": "Send the October invoice",
      "toolCallId": "call-1",
      "responseSchema": {
        "type": "object",
        "properties": {
          "approved": { "type": "boolean" },
          "editedArgs": { "type": "object" },
          "reason": { "type": "string" }
        },
        "required": ["approved"]
      },
      "metadata": {
        "summary": "Send the October invoice",
        "agent": "finance",
        "tool": "send_invoice",
        "answerable": true,
        "risk": "medium",
        "version": 1,
        "arguments": { "invoice": "INV-10" }
      }
    }]
  }
}
```

**AG-UI 1.0 clients.** A run input that names `"protocolVersion": "1.0"` gets AG-UI 1.0's
run shape; one that names none keeps the earlier one:

| | Without `protocolVersion` | With `"protocolVersion": "1.0"` |
|---|---|---|
| `RUN_STARTED` | | Echoes `"protocolVersion": "1.0"`; the echoed input carries no `null` fields |
| A run that finishes | `RUN_FINISHED` without `outcome` | `outcome: {"type": "success"}` |
| A run that stops on held calls | `RUN_FINISHED` with the interrupts | `STATE_SNAPSHOT` and `MESSAGES_SNAPSHOT` (the held calls as the assistant's `toolCalls`) first; each interrupt's `metadata` says `"ag-ui:tool-execution": "server"` |
| `TOOL_CALL_START` | | `metadata: {"ag-ui:tool-execution": "server"}`: every tool runs on the server |
| `RUN_ERROR` | Names the thread and run; may follow with `RUN_FINISHED` | No `threadId`, `runId` or `null` code, and nothing follows it |
| `TOOL_CALL_RESULT`, reasoning | `toolCallName`; reasoning in the `assistant` role | No `toolCallName`; reasoning in the `reasoning` role |
| A resume | Answers any open interrupts | Must answer every open interrupt at once and name no other, else `RUN_ERROR` `approval.invalid_resume` |
| New input while interrupts are open | Starts a run | `RUN_ERROR` `approval.interrupts_open` |

| Field | Value |
|-------|-------|
| `id` | The inbox entry's ID; for a call with no inbox entry, the call ID |
| `toolCallId` | The held call, whose `TOOL_CALL_START`, `TOOL_CALL_ARGS` and `TOOL_CALL_END` the run already sent |
| `metadata.summary`, `risk`, `version` | Drawn from the inbox entry, never from agent output |
| `metadata.agent` | The acting agent's name, from the identity the inbox entry records (`finance` for `urn:adk:agent:finance/finance`) |
| `metadata.answerable` | Whether a `resume` from this caller can decide it: `true` when the entry offers it at least one answer |
| `metadata.arguments` | The arguments the call runs with — another approver's edit in place of the held ones — only when the caller authenticated through the server's `RequestContextExtractor`, so it is the session's owner |
| `responseSchema` | The answers this caller may give the entry: `approved` carries a `const` when only a yes or only a no is allowed, `editedArgs` appears only when Edit is allowed and `reason` only when Deny is; absent when no answer is |
| `expiresAt` | The inbox entry's expiry |

An interrupt offers no answer — `metadata.answerable: false` and no `responseSchema` — when
no resume from this caller can decide it: a call with no inbox entry (no approval service,
or a service that leaves the call held in its store only, such as `StoreApprovalService`
without a router), a server without a `RequestContextExtractor`, or an entry whose policy
does not let the session's owner decide it, such as the default policy, which forbids
approving one's own call. It is decided where it is held or by its approvers. A server
with an approval service accepts it answered `cancelled`; one without accepts no `resume`
at all. The held call's placeholder result and the hold's placeholder text are not sent.

An AG-UI front end cannot confirm that it is the person, so it answers as the surfaces of
spec 3.3 §7.2 that cannot: a call whose inbox entry is high or critical risk, or one that
spends money (a `payments_*` tool), is offered and accepted only as a denial. It is
approved where the person can confirm it is them, such as the web home after a passkey
check. An approval sent anyway is refused with `surface.answer_not_allowed`.

If the inbox cannot be read when the run ends, the stream ends with `RUN_ERROR` carrying
the store's error code instead of an interrupt that would say the call cannot be decided
here; the call keeps waiting in the inbox.

### Resume

The next run on the thread answers the interrupts in `resume`:

```json
{
  "appName": "finance",
  "userId": "alice",
  "sessionId": "thread-1",
  "uiProtocol": "ag_ui",
  "uiTransport": "protocol_native",
  "input": {
    "threadId": "thread-1",
    "runId": "run-2",
    "messages": [],
    "resume": [
      { "interruptId": "apr_5f0c…", "status": "resolved", "payload": { "approved": true } }
    ]
  }
}
```

| `payload` | Decision |
|-----------|----------|
| `{"approved": true}` | Allow once |
| `{"approved": true, "editedArgs": {...}}` | Edit: the call runs with the full replacement arguments after the policy checks them again |
| `{"approved": false, "reason": "..."}` | Deny, with the reason reported to the model |

A resume is all or nothing. Every entry is checked against its inbox entry first, as
`ApprovalService::decide` would check it, by the authenticated caller as
`human(<user id>)` at the version the client echoes in `metadata.version`, or else the
version read then — unless another approver's edit has replaced the arguments since,
which is a version conflict, so a yes never approves arguments the person was not shown.
The answers are recorded only once the rest of the request is valid, the session and the
agent are loaded, and the server is not frozen, just before the run starts. The run is a
blank turn that resumes the calls the decisions allow; their results arrive as
`TOOL_CALL_RESULT` against the original `toolCallId`. One resume of a thread runs at a
time: a resume sent while an earlier one's run is still going is refused with
`approval.resume_in_progress`, so two runs never resume the same call.

| Entry | Effect |
|-------|--------|
| `resolved`, the inbox entry pending | Decided when the run starts |
| `resolved`, the inbox entry already resolved and its call not yet run — decided on another surface or by this resume sent before, expired, or withdrawn | Nothing is recorded; the run starts and the call follows that outcome, so an expired or withdrawn call is answered as denied. Another answer — another verdict, or a yes with other `editedArgs` — is reported with `code` and `message` |
| `resolved`, the inbox entry's call already run, the entry past its expiry but not yet expired by the approval service, or changed since it was shown | The whole resume is refused and nothing is decided |
| `cancelled` | Nothing is decided: the call keeps waiting in the inbox |
| Naming no inbox entry of the run's session | Reported as `unknown` and skipped |

Each answered entry is reported after `RUN_STARTED` as a `CUSTOM` event named
`adk.decision`, with `interruptId`, `state` (`approved`, `rejected`, `responded`,
`pending`, `expired`, `cancelled`, or `unknown`), `tool`, `version` — the version to
answer at — `editedArgs` when another approver's edit replaced the call's arguments, and,
once decided, `decidedBy` and `decidedAt`; an answer not recorded also carries `code` and
`message`. A refused resume is reported, never retried: the stream is
`RUN_STARTED`, the `adk.decision` updates, and `RUN_ERROR` with the refusal's code, such
as `approval.already_resolved` with the message "Already decided by alice" or
`approval.version_conflict` after an escalation changed the entry, and the run does not
start. Answering again at the reported `version` decides the entry.

| Request | Answer |
|---------|--------|
| `resume` without an approval service, or outside the `ag_ui` profile's `protocol_native` transport | `400` |
| `resume` without an authenticated caller | `401` |
| A `resolved` entry whose `payload` is not one of the answers above, or one interrupt answered twice | `400`, and nothing is decided |
| Any other invalid request, such as a `stateDelta` that is not an object | Its error, and nothing is decided |
| A frozen server | `403` (`governance.frozen`), and nothing is decided |
| A resume of a thread whose earlier resume's run is still going | `RUN_ERROR` (`approval.resume_in_progress`), and nothing is decided |

Every answer a resume gives is written to the audit trail attached to the server's
`GovernanceControl` (`GovernanceControl::attach_audit`), as the surfaces of spec 3.3 record
theirs: a `surface.decide` record with the caller, the inbox entry, the answer and its
`outcome` (`decided`, `already_decided`, `changed`, or `refused` with its `code`),
`surface: "ag_ui"`, and `origin: {"kind": "app", "channel": "another app"}`, so "What your
agents did" says "You said yes to send_invoice, from another app".

`GET /api/ui/capabilities` lists `interrupt_resume` for `ag_ui` only on a server with an
approval service and a `RequestContextExtractor`; `tool_call_interrupts` is listed on
every server.

The inbox's approval policy decides who may answer. For a personal agent whose person
approves their own agent's calls, route held calls with
`ApprovalPolicy::allow_self_approval`:

```rust,ignore
use adk_core::{ApprovalPolicy, ApproverSelector, InMemoryApprovalStore, StoreApprovalService};
use adk_server::{ServerBuilder, ServerConfig};
use std::sync::Arc;

let approvals = StoreApprovalService::new(Arc::new(InMemoryApprovalStore::new()))
    .with_router(ApprovalPolicy::new([ApproverSelector::human("alice")]).allow_self_approval());
let config = ServerConfig::new(agent_loader, session_service)
    .with_request_context(Arc::new(extractor));
let app = ServerBuilder::new(config).with_approval_service(Arc::new(approvals)).build();
```

`with_approval_service` needs `adk-server`'s `approvals` feature.

## Related

- [Agent-Drawn UI](../surfaces/genui.md) — the `genui` feature end to end
- [A2UI quickstart](../quickstart-a2ui.md)
- [Function Tools](function-tools.md) — Creating custom tools

---

**Previous**: [← Browser Tools](browser-tools.md) | **Next**: [MCP Tools →](mcp-tools.md)
