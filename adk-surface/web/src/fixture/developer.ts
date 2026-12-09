// The developer view's examples (spec 3.3 §12 developer track). Not part of the built page.
//
// Operations hands the measuring to Metrics, then the rollback to Deployer, whose
// restart_service waits for the person. The trace holds only spans that ended, as the
// server's exporter sends them; the open call comes from the session's events.
//
// Research runs two members at once: Scout and Critic work concurrently under Lead, so their
// model calls overlap in time. Critic's second call is refused by a spend limit, and its
// delegation fails. Its spans carry the names and parent IDs `adk-telemetry` exports.
import { ApiError } from "../client";
import type { AgentRow } from "../generated/api";
import type { AgentDetails, RuntimeEvent, Session, TraceSpan } from "../developer/types";
import { FixtureClient } from "./fixture";

const CAPS = { runtimeTools: true, handoff: true, relationshipConfirmation: false, checkpointResume: false, sharedState: true, invocationMetadata: true };

export function operationsAgent(): AgentDetails {
  return {
    name: "operations",
    description: "Keeps checkout healthy: measures, then fixes with your yes.",
    kind: "team",
    interactionMode: "requestResponse",
    capabilities: CAPS,
    services: { telemetry: true, telemetryStatus: "collecting", artifacts: false, memory: true },
    children: [],
    topology: {
      root: "operations",
      coordinator: "operations",
      members: [
        { name: "operations", description: "Coordinates the investigation and the fix.", coordinator: true, capabilities: CAPS },
        { name: "metrics", description: "Reads latency and deploys; never changes anything.", coordinator: false, capabilities: { ...CAPS, handoff: false } },
        { name: "deployer", description: "Rolls services back and forward, with your yes.", coordinator: false, capabilities: CAPS },
      ],
      relationships: [
        { from: "operations", to: "metrics", kind: "delegate" },
        { from: "operations", to: "deployer", kind: "handoff" },
      ],
    },
  };
}

export function researchAgent(): AgentDetails {
  return {
    name: "research",
    description: "Answers a question with a scout and a critic working at once.",
    kind: "team",
    interactionMode: "requestResponse",
    capabilities: CAPS,
    services: { telemetry: true, telemetryStatus: "collecting", artifacts: false, memory: false },
    children: [],
    topology: {
      root: "research",
      coordinator: "lead",
      members: [
        { name: "lead", description: "Splits the question and writes the answer.", coordinator: true, capabilities: CAPS },
        { name: "scout", description: "Finds sources.", coordinator: false, capabilities: CAPS },
        { name: "critic", description: "Checks the claims.", coordinator: false, capabilities: CAPS },
      ],
      relationships: [
        { from: "lead", to: "scout", kind: "delegate" },
        { from: "lead", to: "critic", kind: "delegate" },
      ],
    },
  };
}

/** The run started `ago` seconds before `now`. */
function clock(now: number, ago: number) {
  const origin = now - ago * 1000;
  return {
    ns: (s: number) => Math.round((origin + s * 1000) * 1_000_000),
    iso: (s: number) => new Date(origin + s * 1000).toISOString(),
  };
}

type Clock = (s: number) => number;

/** One span as the exporter records it: its own ID, its invocation, its session and its parent. */
function spanOf(
  name: string,
  id: string,
  parent: string | undefined,
  start: number,
  end: number,
  attributes: Record<string, string>,
  ns: Clock,
  { invocation, session, user, app }: { invocation: string; session: string; user: string; app: string },
): TraceSpan {
  return {
    name,
    span_id: id,
    trace_id: invocation,
    start_time: ns(start),
    end_time: ns(end),
    invoc_id: invocation,
    attributes: {
      "gcp.vertex.agent.invocation_id": invocation,
      "gcp.vertex.agent.session_id": session,
      "gen_ai.conversation.id": session,
      "adk.user_id": user,
      "adk.app_name": app,
      span_name: name,
      span_id: id,
      trace_id: invocation,
      ...(parent ? { parent_span_id: parent } : {}),
      ...attributes,
    },
  };
}

/** A request as `call_llm` records it: the system prompt, the history and the settings. */
function request(model: string, system: string, history: Array<{ role: string; parts: unknown[] }>): string {
  return JSON.stringify({ model, contents: [{ role: "system", parts: [{ text: system }] }, ...history], config: { temperature: null, max_output_tokens: 4096 } });
}

/** A response as `call_llm` records it: the model's thinking, then what it said or called. */
function response(parts: unknown[]): string {
  return JSON.stringify({ role: "model", parts });
}

const OPS = { invocation: "inv-7f3a", session: "s-ops", user: "you", app: "operations" };
/** The span of the Operations agent, still open, so not in the trace: its children name it. */
const OPS_AGENT = "inv-7f3a";

function opsModel(
  id: string,
  parent: string,
  agent: string,
  start: number,
  end: number,
  model: string,
  input: number,
  output: number,
  asked: string,
  answer: unknown[],
  ns: Clock,
): TraceSpan[] {
  return [
    spanOf("call_llm", `${id}-call`, parent, start, end, {
      "gen_ai.agent.name": agent,
      "gcp.vertex.agent.llm_request": request(model, `You are ${agent}.`, [{ role: "user", parts: [{ text: asked }] }]),
      "gcp.vertex.agent.llm_response": response(answer),
    }, ns, OPS),
    spanOf(`chat ${model}`, id, `${id}-call`, start + 0.02, end - 0.02, {
      "gen_ai.operation.name": "chat",
      "gen_ai.provider.name": "anthropic",
      "gen_ai.request.model": model,
      "gen_ai.usage.input_tokens": String(input),
      "gen_ai.usage.output_tokens": String(output),
      "gen_ai.response.finish_reasons": '["tool_use"]',
    }, ns, OPS),
  ];
}

function opsTool(id: string, parent: string, start: number, end: number, name: string, agent: string, args: string, result: string, ns: Clock): TraceSpan {
  return spanOf(`execute_tool ${name}`, id, parent, start, end, {
    "gen_ai.operation.name": "execute_tool",
    "gen_ai.tool.name": name,
    "gen_ai.tool.type": "function",
    "gen_ai.agent.name": agent,
    "gen_ai.tool.call.arguments": args,
    "gen_ai.tool.call.result": result,
  }, ns, OPS);
}

const ASKED = "Checkout feels slow since this morning. Find out why, and roll it back if that's the fix.";

/** The ended spans of the run, 38 seconds in. */
export function operationsTrace(now = Date.now()): TraceSpan[] {
  const { ns } = clock(now, 38.4);
  return [
    ...opsModel("g1", OPS_AGENT, "operations", 0.1, 2.6, "claude-opus-5-5", 1240, 186, ASKED, [
      { thinking: "Measure before touching anything: Metrics reads, Deployer changes." },
      { text: "Delegate the measurement to Metrics, then decide on a rollback." },
    ], ns),
    spanOf("invoke_agent metrics", "metrics-run", OPS_AGENT, 2.7, 12.5, { "gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "metrics", "agent.name": "metrics" }, ns, OPS),
    ...opsModel("g2", "metrics-run", "metrics", 2.8, 4.7, "claude-sonnet-5-5", 820, 94, "Measure checkout's latency.", [
      { name: "query_p95", args: { window: "3h" }, id: "toolu_1" },
      { name: "read_deploys", args: { service: "checkout-api" }, id: "toolu_2" },
    ], ns),
    opsTool("t1", "metrics-run", 4.8, 6.9, "query_p95", "metrics", '{"window":"3h","services":["checkout","search"]}', '{"checkout":{"before":410,"after":840},"search":{"before":402,"after":398}}', ns),
    opsTool("t2", "metrics-run", 7.0, 7.8, "read_deploys", "metrics", '{"service":"checkout-api"}', '[{"at":"09:12","version":"2026.11.16-2"}]', ns),
    ...opsModel("g3", "metrics-run", "metrics", 7.9, 12.3, "claude-sonnet-5-5", 1610, 212, "Summarise what you measured.", [
      { text: "checkout p95 410 → 840 ms after the 09:12 deploy; search flat at ~400 ms." },
    ], ns),
    ...opsModel("g4", OPS_AGENT, "operations", 12.6, 15.6, "claude-opus-5-5", 1980, 240, "Metrics found the 09:12 deploy.", [
      { text: "Draw the latency, then hand the rollback to Deployer." },
    ], ns),
    opsTool("t3", OPS_AGENT, 15.7, 15.9, "render_screen", "operations", '{"surfaceId":"latency","components":6}', '{"version":1,"warnings":0}', ns),
    ...opsModel("g5", "deployer-run", "deployer", 16.1, 17.7, "claude-sonnet-5-5", 640, 88, "Roll checkout-api back.", [
      { name: "restart_service", args: { service: "checkout-api", to: "2026.11.16-1" }, id: "toolu_3" },
    ], ns),
  ];
}

/** The session's events: the person's message, the handoffs and the call that waits. */
export function operationsEvents(now = Date.now()): RuntimeEvent[] {
  const { iso } = clock(now, 38.4);
  const event = (id: string, s: number, author: string, parts: Array<Record<string, unknown>>, actions?: RuntimeEvent["actions"]): RuntimeEvent => ({
    id,
    timestamp: iso(s),
    invocation_id: "inv-7f3a",
    author,
    content: { role: author === "user" ? "user" : "model", parts },
    actions,
  });
  return [
    event("e1", 0, "user", [{ text: ASKED }]),
    event("e2", 2.6, "operations", [{ text: "Asking Metrics to measure first." }], { transfer_to_agent: "metrics" }),
    event("e3", 12.4, "metrics", [{ text: "checkout p95 went from 410 to 840 ms after the 09:12 deploy." }]),
    event("e4", 15.9, "operations", [{ text: "Handing the rollback to Deployer." }], { transfer_to_agent: "deployer", state_delta: { suspect: "checkout-api 2026.11.16-2" } }),
    event("e5", 17.8, "deployer", [{ functionCall: { id: "call-restart", name: "restart_service", args: { service: "checkout-api", to: "2026.11.16-1" } } }], { tool_confirmation: { hint: "restart 6 pods" } }),
  ];
}

const RES = { invocation: "inv-r1", session: "s-res", user: "ana", app: "research" };
const SCOUT = { ...RES, invocation: "agent-tool-scout" };
const CRITIC = { ...RES, invocation: "agent-tool-critic" };

const QUESTION = "Is the new cache safe to turn on for checkout?";
const LEAD_SYSTEM = "You lead a research team. Split the question, delegate to scout and critic at once, then answer.";

/** `adk-agent` records this in place of a payload while `record_payloads` is off. */
const OMITTED = "[omitted: set RunConfig::record_payloads to record payloads]";

/**
 * The research team's run, finished: Lead delegates to Scout and Critic at once, so their calls
 * overlap; Critic's second call is refused by the spend limit and its delegation fails.
 */
export function researchTrace(now = Date.now()): TraceSpan[] {
  const { ns } = clock(now, 30);
  const genai = (model: string, input: number, output: number, reasoning?: number) => ({
    "gen_ai.operation.name": "chat",
    "gen_ai.provider.name": "anthropic",
    "gen_ai.request.model": model,
    "gen_ai.usage.input_tokens": String(input),
    "gen_ai.usage.output_tokens": String(output),
    "gen_ai.usage.cache_read.input_tokens": String(Math.round(input * 0.6)),
    ...(reasoning ? { "gen_ai.usage.reasoning.output_tokens": String(reasoning) } : {}),
  });
  return [
    spanOf("invoke_agent research", "inv-r1", undefined, 0, 14.2, { "gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "research" }, ns, RES),
    spanOf("team.run", "team-1", "inv-r1", 0, 14.2, { "team.name": "research", "team.coordinator": "lead", "team.status": "completed" }, ns, RES),
    spanOf("team.member.run", "member-lead", "team-1", 0, 14.2, { "team.member": "lead", "team.status": "completed" }, ns, RES),
    spanOf("call_llm", "l1", "member-lead", 0.1, 2.0, {
      "gen_ai.agent.name": "lead",
      "gcp.vertex.agent.llm_request": request("claude-opus-5-5", LEAD_SYSTEM, [{ role: "user", parts: [{ text: QUESTION }] }]),
      "gcp.vertex.agent.llm_response": response([
        { thinking: "Two independent checks: sources for the cache's behaviour, and a critique of the rollout plan. Run both at once.", signature: "sig-1" },
        { name: "scout", args: { request: "Find how the cache invalidates on price changes." }, id: "toolu_s" },
        { name: "critic", args: { request: "Check the rollout plan for a cold-cache stampede." }, id: "toolu_c" },
      ]),
    }, ns, RES),
    spanOf("chat claude-opus-5-5", "l1-chat", "l1", 0.12, 1.98, genai("claude-opus-5-5", 2100, 160, 64), ns, RES),
    // Scout and Critic run at once.
    spanOf("execute_tool scout", "t-scout", "member-lead", 2.1, 12.0, { "gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "scout", "gen_ai.agent.name": "lead", "gen_ai.tool.call.arguments": '{"request":"Find how the cache invalidates on price changes."}', "gen_ai.tool.call.result": '{"answer":"Prices invalidate per SKU within 2 s."}' }, ns, RES),
    spanOf("team.relationship.execute", "rel-scout", "t-scout", 2.1, 12.0, { "team.relationship.from": "lead", "team.relationship.to": "scout", "team.relationship.kind": "delegate", "team.status": "completed" }, ns, RES),
    spanOf("team.member.run", "member-scout", "rel-scout", 2.1, 12.0, { "team.member": "scout", "team.status": "completed" }, ns, RES),
    spanOf("call_llm", "s1", "member-scout", 2.2, 6.0, {
      "gen_ai.agent.name": "scout",
      "gcp.vertex.agent.llm_request": request("claude-sonnet-5-5", "You are scout. Find sources.", [{ role: "user", parts: [{ text: "Find how the cache invalidates on price changes." }] }]),
      "gcp.vertex.agent.llm_response": response([{ name: "web_search", args: { query: "cache invalidation price change SKU" }, id: "toolu_w" }]),
    }, ns, SCOUT),
    spanOf("chat claude-sonnet-5-5", "s1-chat", "s1", 2.21, 5.99, genai("claude-sonnet-5-5", 900, 70), ns, SCOUT),
    spanOf("execute_tool web_search", "t-web", "member-scout", 6.1, 7.0, { "gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "web_search", "gen_ai.agent.name": "scout", "gen_ai.tool.call.arguments": '{"query":"cache invalidation price change SKU"}', "gen_ai.tool.call.result": '[{"title":"Invalidation per SKU","url":"https://example.com/cache"}]' }, ns, SCOUT),
    spanOf("call_llm", "s2", "member-scout", 7.1, 11.9, {
      "gen_ai.agent.name": "scout",
      "gcp.vertex.agent.llm_request": `${request("claude-sonnet-5-5", "You are scout. Find sources.", [{ role: "user", parts: [{ text: "Find how the cache invalidates." }] }]).slice(0, 120)}...[truncated 2911 bytes]`,
      "gcp.vertex.agent.llm_response": response([{ text: "Prices invalidate per SKU within 2 s." }]),
    }, ns, SCOUT),
    spanOf("chat claude-sonnet-5-5", "s2-chat", "s2", 7.11, 11.89, genai("claude-sonnet-5-5", 1400, 40), ns, SCOUT),
    spanOf("execute_tool critic", "t-critic", "member-lead", 2.1, 9.0, { "gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "critic", "gen_ai.agent.name": "lead", "gen_ai.tool.call.arguments": '{"request":"Check the rollout plan for a cold-cache stampede."}', "gen_ai.tool.call.result": '{"error":"spend limit exceeded"}' }, ns, RES),
    spanOf("team.relationship.execute", "rel-critic", "t-critic", 2.1, 9.0, { "team.relationship.from": "lead", "team.relationship.to": "critic", "team.relationship.kind": "delegate", "team.status": "failed" }, ns, RES),
    spanOf("team.member.run", "member-critic", "rel-critic", 2.1, 9.0, { "team.member": "critic", "team.status": "failed" }, ns, RES),
    spanOf("call_llm", "c1", "member-critic", 2.3, 5.0, { "gen_ai.agent.name": "critic", "gcp.vertex.agent.llm_request": OMITTED, "gcp.vertex.agent.llm_response": OMITTED }, ns, CRITIC),
    spanOf("chat claude-sonnet-5-5", "c1-chat", "c1", 2.31, 4.99, genai("claude-sonnet-5-5", 700, 120), ns, CRITIC),
    spanOf("call_llm", "c2", "member-critic", 8.99, 8.991, { "gen_ai.agent.name": "critic", "gcp.vertex.agent.llm_request": OMITTED, "error.type": "spend.limit_exceeded" }, ns, CRITIC),
    spanOf("call_llm", "l2", "member-lead", 12.1, 14.0, {
      "gen_ai.agent.name": "lead",
      "gcp.vertex.agent.llm_request": request("claude-opus-5-5", LEAD_SYSTEM, [
        { role: "user", parts: [{ text: QUESTION }] },
        { role: "model", parts: [{ name: "scout", args: {}, id: "toolu_s" }, { name: "critic", args: {}, id: "toolu_c" }] },
        { role: "function", parts: [{ functionResponse: { name: "scout", response: { answer: "Prices invalidate per SKU within 2 s." } }, id: "toolu_s" }] },
        { role: "function", parts: [{ functionResponse: { name: "critic", response: { error: "spend limit exceeded" } }, id: "toolu_c" }] },
      ]),
      "gcp.vertex.agent.llm_response": response([{ text: "Mostly: prices invalidate within 2 s, but the stampede check did not run." }]),
    }, ns, RES),
    spanOf("chat claude-opus-5-5", "l2-chat", "l2", 12.11, 13.99, genai("claude-opus-5-5", 2600, 90), ns, RES),
  ];
}

/** `spans` as an exporter without parent IDs sends them. */
export function withoutParents(spans: TraceSpan[]): TraceSpan[] {
  return spans.map(({ attributes, ...span }) => {
    const { parent_span_id: _parent, ...rest } = attributes;
    return { ...span, attributes: rest };
  });
}

/** The home's example with the developer routes of a server that collects telemetry. */
export class DeveloperFixture extends FixtureClient {
  override async get<T>(path?: string): Promise<T> {
    if (path === "/apps") return ["operations"] as T;
    if (path?.startsWith("/ui/agents/")) return operationsAgent() as T;
    if (path?.startsWith("/debug/trace/session/")) return operationsTrace() as T;
    if (path?.startsWith("/apps/operations/users/")) {
      const session: Session = { id: "s-ops", appName: "operations", userId: "you", lastUpdateTime: Date.now() / 1000, events: operationsEvents(), state: { suspect: "checkout-api 2026.11.16-2" } };
      return session as T;
    }
    if (path?.startsWith("/ui/capabilities")) return { protocols: [] } as T;
    throw new ApiError(404, "not in the fixture");
  }
}

/** A server that serves two recorded runs for inspection: Research's and Operations'. */
export class InspectFixture extends DeveloperFixture {
  override async agents(): Promise<AgentRow[]> {
    return [
      { agent: { name: "research", displayName: "Research", avatar: { monogram: "R", color: "#1D4ED8" } }, status: "done", statusText: "Done", sessionId: "s-res" },
      { agent: { name: "operations", displayName: "Operations", avatar: { monogram: "O", color: "#15803D" } }, status: "waitingForYou", statusText: "Waiting for you", sessionId: "s-ops" },
    ];
  }

  override async get<T>(path?: string): Promise<T> {
    if (path === "/apps") return ["operations", "research"] as T;
    if (path === "/ui/agents/research") return researchAgent() as T;
    if (path === "/debug/trace/session/s-res") return researchTrace() as T;
    if (path?.startsWith("/apps/research/users/ana/sessions/s-res")) {
      const session: Session = { id: "s-res", appName: "research", userId: "ana", lastUpdateTime: Date.now() / 1000, events: [], state: { question: QUESTION } };
      return session as T;
    }
    return super.get<T>(path);
  }
}
