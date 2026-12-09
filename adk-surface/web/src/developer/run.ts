import { visible, visibleJson } from "../safe";
import type { RuntimeEvent, TopologyMember, TraceSpan } from "./types";

/**
 * One run of a session as the developer view draws it (spec 3.3 §12 developer track): a tree of
 * steps — agents, the agents they hand work to, model calls and tool calls — on one clock, so the
 * graph, the tree and the trace read the same run. It comes from the session's trace spans where
 * telemetry collects them, else from the session's events, which every server keeps.
 */
export type StepKind = "agent" | "handoff" | "model" | "tool" | "held" | "flow" | "person" | "step";

/** One part of a message: text, the model's thinking, a tool call, a tool's result or other data. */
export type MessagePart = { kind: "text" | "thinking" | "call" | "result" | "data"; name?: string; text: string };

/** One message of a request or a response, already made inert. */
export type Message = { role: string; parts: MessagePart[] };

/**
 * What went into or came out of a step — a model call's request or response, a tool call's
 * arguments or result — already made inert: the payload in full, and read as messages where it
 * holds them.
 */
export type Payload = {
  label: string;
  /** The payload as recorded, indented where it is JSON. Never cut. */
  raw: string;
  /** The payload read as messages, oldest first. */
  messages?: Message[];
  /** The tools a request offered the model. */
  tools?: Array<{ name: string; description: string; parameters: string }>;
  /** The request's settings that are set. */
  settings?: Array<[string, string]>;
  /** Why the payload is missing or cut, and what records it. */
  note?: string;
};

export type Tokens = { input: number; output: number; cacheRead?: number; cacheWrite?: number; reasoning?: number };

export type Step = {
  id: string;
  parent?: string;
  depth: number;
  kind: StepKind;
  label: string;
  /** The agent the step ran under. */
  agent?: string;
  /** Milliseconds from the run's start. */
  start: number;
  /** Milliseconds from the run's start; none while the step still runs. */
  end?: number;
  tokens?: Tokens;
  /** Why the step failed: the error it recorded. */
  error?: string;
  /** A model call that ended with a request and no response, as a refused or failed call does. */
  unanswered?: boolean;
  /** What the trace leaves out of the step, and what records it. */
  note?: string;
  /** The spans the step is made of, outermost first. */
  spans?: string[];
  /** Payloads already read, for a step from the session's events. */
  payloads?: Payload[];
  /** The step's attributes as recorded; read for the inspector with {@link inspect}. */
  attributes: Record<string, string>;
};

export type Run = {
  source: "trace" | "events";
  steps: Step[];
  /** The run's length in milliseconds, up to now for a live run. */
  total: number;
  agents: string[];
  tokens: { input: number; output: number };
  /** Steps that failed. */
  failed: number;
  live: boolean;
};

export type MemberState = "idle" | "active" | "held" | "failed" | "done";

/** `adk-agent` records this in place of a payload while `RunConfig::record_payloads` is off. */
const OMITTED = "[omitted:";

/** `adk-agent` ends a payload cut at `RunConfig::trace_payload_max_bytes` with this marker. */
const TRUNCATED = /\.\.\.\[truncated (\d+) bytes\]$/;

const NOT_RECORDED =
  "Not recorded: payloads are recorded only when the run sets RunConfig::record_payloads (RunConfig::builder().record_payloads(true)).";

const NO_CONTENT =
  "The trace holds neither this call's request nor its response. Set RunConfig::record_payloads to record them on call_llm, or set OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT=SPAN_ONLY to record the GenAI content on the model's inference span.";

const NO_RESPONSE =
  "No response was recorded: the call ended before the model answered, as a call that fails or is refused (a spend limit, a policy) does.";

/** Why `value` is not the whole payload, when it is not. */
function payloadNote(value: string): string | undefined {
  if (value.startsWith(OMITTED)) return NOT_RECORDED;
  const cut = TRUNCATED.exec(value);
  if (cut) {
    return `Cut at RunConfig::trace_payload_max_bytes: ${cut[1]} bytes left out. Raise the limit, or build adk-agent with its record-payloads feature to record payloads in full.`;
  }
  return undefined;
}

function parsed(value: string | undefined): unknown {
  if (value === undefined || value.startsWith(OMITTED) || TRUNCATED.test(value)) return undefined;
  try {
    return JSON.parse(value);
  } catch {
    return undefined;
  }
}

/** `value` for people, inert: JSON indented, other text as it is. Nothing is cut. */
function pretty(value: unknown): string {
  if (typeof value === "string") {
    const json = parsed(value);
    return json !== undefined && typeof json === "object" ? visibleJson(JSON.stringify(json, null, 2)) : visible(value);
  }
  return visibleJson(JSON.stringify(value, null, 2) ?? "");
}

function number(text: string | undefined): number | undefined {
  if (text === undefined || text === "") return undefined;
  const value = Number(text);
  return Number.isFinite(value) ? value : undefined;
}

/** Attributes another part of the inspector shows, and the exporter's own bookkeeping. */
const SHOWN_ELSEWHERE = new Set([
  "start_time",
  "end_time",
  "span_name",
  "gcp.vertex.agent.llm_request",
  "gcp.vertex.agent.llm_response",
  "gen_ai.input.messages",
  "gen_ai.output.messages",
  "gen_ai.system_instructions",
  "gen_ai.tool.definitions",
  "gen_ai.tool.call.arguments",
  "gen_ai.tool.call.result",
]);

/** The keys one span's attributes keep for itself when its step takes in another span. */
const OWN_KEYS = new Set(["span_id", "span_name", "trace_id", "start_time", "end_time", "parent_span_id"]);

/** A tool call still waiting for its reply, from the session's events. */
export type OpenCall = { id: string; name: string; agent?: string; at: number; held: boolean; args: unknown };

/**
 * What is still running, from the session's events: the tool calls with no reply (one asking
 * for confirmation is held for a person), and the agents whose spans have not ended because of
 * them — the invocation's first agent from the person's message, and each agent with an open call
 * from when work was handed to it. Times are epoch milliseconds.
 */
export type OpenWork = { calls: OpenCall[]; agents: Array<{ agent: string; at: number }> };

export function openWork(events: RuntimeEvent[]): OpenWork {
  const open = new Map<string, OpenCall>();
  for (const event of events) {
    const at = event.timestamp ? Date.parse(event.timestamp) : NaN;
    const parts = (event.content?.parts ?? []) as Part[];
    for (const call of calls(parts)) {
      if (!Number.isFinite(at)) continue;
      const held = Boolean(event.actions?.tool_confirmation) || event.event_metadata?.["adk.long_running"] === "true";
      open.set(call.id ?? call.name, { id: `${event.id}-${call.id ?? call.name}`, name: call.name, agent: event.author, at, held, args: call.args });
    }
    for (const reply of responses(parts)) open.delete(reply.id ?? reply.name);
  }
  const pending = [...open.values()];
  if (pending.length === 0) return { calls: [], agents: [] };
  const latest = [...events].reverse().find((event) => event.invocation_id)?.invocation_id;
  const turn = events.filter((event) => event.invocation_id === latest && event.timestamp);
  const time = (event?: RuntimeEvent) => (event?.timestamp ? Date.parse(event.timestamp) : NaN);
  const agents: Array<{ agent: string; at: number }> = [];
  const first = turn.find((event) => event.author && event.author !== "user");
  const started = time(turn[0]);
  if (first?.author && Number.isFinite(started)) agents.push({ agent: first.author, at: started });
  for (const call of pending) {
    if (!call.agent || agents.some((entry) => entry.agent === call.agent)) continue;
    const handed = turn.find((event) => event.actions?.transfer_to_agent === call.agent);
    const own = turn.find((event) => event.author === call.agent);
    const at = Number.isFinite(time(handed)) ? time(handed) : time(own);
    if (Number.isFinite(at)) agents.push({ agent: call.agent, at });
  }
  return { calls: pending, agents };
}

/** The GenAI operations of a model's inference span, the first word of its exported name. */
const INFERENCE = ["chat", "generate_content", "text_completion"];

/**
 * A span of one model call: the agent's `call_llm`, the provider's `model.generate_content`,
 * the GenAI inference span (`chat {model}`), and the names `adk-telemetry` gives them before
 * export (`model.call`, `gen_ai.generate`).
 */
function isModelSpan(name: string, a: Record<string, string>): boolean {
  return (
    name === "call_llm" ||
    name === "model.call" ||
    name === "model.generate_content" ||
    name === "gen_ai.generate" ||
    INFERENCE.includes(a["gen_ai.operation.name"] ?? "") ||
    INFERENCE.some((operation) => name.startsWith(`${operation} `))
  );
}

/** The model a call went to, from the inference span, the provider's span or the request. */
function modelOf(a: Record<string, string>): string {
  const requested = /^\{"model":"([^"]+)"/.exec(a["gcp.vertex.agent.llm_request"] ?? "")?.[1];
  return a["gen_ai.request.model"] || a["gen_ai.response.model"] || a["anthropic.model"] || a["model.name"] || requested || "model call";
}

/** The agent a span names as its own. */
function agentOf(name: string, a: Record<string, string>): string | undefined {
  return a["gen_ai.agent.name"] || a["agent.name"] || (name.startsWith("invoke_agent ") ? name.slice("invoke_agent ".length) : undefined);
}

/** The error a span recorded: its error type, a failed team step, or an error status. */
function errorOf(a: Record<string, string>): string | undefined {
  if (a["error.type"]) return a["error.type"];
  if (a["team.status"] === "failed") return "team.status: failed";
  const status = a["otel.status_code"];
  if (status && status.toUpperCase() === "ERROR") return a["otel.status_description"] || "error";
  return undefined;
}

function tokensOf(a: Record<string, string>): Tokens | undefined {
  const input = number(a["gen_ai.usage.input_tokens"]);
  const output = number(a["gen_ai.usage.output_tokens"]);
  if (input === undefined && output === undefined) return undefined;
  const tokens: Tokens = { input: input ?? 0, output: output ?? 0 };
  const cacheRead = number(a["gen_ai.usage.cache_read.input_tokens"]);
  const cacheWrite = number(a["gen_ai.usage.cache_write.input_tokens"]);
  const reasoning = number(a["gen_ai.usage.reasoning.output_tokens"]);
  if (cacheRead) tokens.cacheRead = cacheRead;
  if (cacheWrite) tokens.cacheWrite = cacheWrite;
  if (reasoning) tokens.reasoning = reasoning;
  return tokens;
}

/** Which of two spans with the same start and end holds the other: the runtime's nesting order. */
function outerRank(name: string): number {
  if (name === "agent.execute" || name === "agent.run" || name.startsWith("invoke_agent ")) return 0;
  if (name === "team.run") return 1;
  if (name === "tool.execute" || name.startsWith("execute_tool")) return 2;
  if (name === "team.relationship.execute") return 3;
  if (name === "team.member.run") return 4;
  if (name === "call_llm") return 5;
  if (name === "model.call" || name === "model.generate_content") return 6;
  if (name === "gen_ai.generate" || INFERENCE.some((operation) => name.startsWith(`${operation} `))) return 7;
  if (name === "run") return 8;
  // An application's own span wraps the runtime's.
  return -1;
}

type Item = {
  span: TraceSpan;
  name: string;
  attrs: Record<string, string>;
  id: string;
  recorded: string;
  start: number;
  end?: number;
  order: number;
  trace: string;
  session?: string;
  parent?: Item;
};

function holds(outer: Item, inner: Item): boolean {
  return outer.start <= inner.start && (outer.end === undefined || (inner.end !== undefined && inner.end <= outer.end));
}

/**
 * How near a span that holds `inner` in time is to being its parent, for spans with no parent
 * ID: one of the same invocation first, then of the same session, then one outside any session.
 * A span of another session is never its parent, nor a span of a session the parent of a span
 * outside every session.
 */
function nearness(holder: Item, inner: Item): number | undefined {
  if (inner.trace && holder.trace === inner.trace) return 0;
  if (inner.session && holder.session === inner.session) return 1;
  if (!holder.session) return 2;
  return undefined;
}

/** The agent a span ran for: a team member's run is the member's, any other span the agent it names. */
function ownAgent(item: Item): string | undefined {
  return item.attrs["team.member"] || agentOf(item.name, item.attrs);
}

/**
 * The agent a span stands for as a parent: a member's run its member, a delegation its target,
 * a tool call the agent it runs as a tool, a team its coordinator, any other span its agent.
 */
function identity(item: Item): string | undefined {
  const a = item.attrs;
  if (a["team.member"]) return a["team.member"];
  if (a["team.relationship.to"]) return a["team.relationship.to"];
  if (a["gen_ai.operation.name"] === "execute_tool" || item.name.startsWith("execute_tool")) return a["gen_ai.tool.name"] || undefined;
  if (item.name === "team.run") return a["team.coordinator"] || a["team.name"] || undefined;
  return agentOf(item.name, a);
}

/** The step of a team's span that takes in the span of its member's run. */
function memberOf(step: Step | undefined): string | undefined {
  return step?.attributes["team.relationship.to"] || step?.attributes["team.member"] || undefined;
}

/**
 * The run in a session's trace spans. A span's parent is the span its `parent_span_id` names;
 * without one, the shortest span of the same invocation, else of the same session, that holds it
 * in time. The spans of one model call (`call_llm`, the provider's, the inference span) are one
 * step; a team's delegation (the tool, the relationship and the member's run) is one handoff; an
 * agent that runs inside another agent is a handoff; `LlmAgent`'s setup span is left out.
 */
export function runFromSpans(spans: TraceSpan[], now = Date.now(), work: OpenWork = { calls: [], agents: [] }): Run {
  const pending = work.calls;
  // An agent still running has no span yet; it stands in, open, from when it started.
  const standIns: TraceSpan[] = work.agents.map(({ agent, at }) => ({
    name: "agent.execute",
    span_id: `open-${agent}`,
    trace_id: "",
    start_time: at * 1_000_000,
    end_time: 0,
    attributes: { "gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": agent, "adk.source": "session events (still running)" },
  }));
  const valid = [...spans.filter((span) => span.start_time > 0), ...standIns];
  if (valid.length === 0) return emptyRun("trace");
  const origin = Math.min(...valid.map((span) => span.start_time), ...pending.map((call) => call.at * 1_000_000));
  const nowNs = now * 1_000_000;

  const seen = new Map<string, number>();
  const items: Item[] = valid
    .map((span) => {
      const attrs = span.attributes ?? {};
      const name = span.name || attrs.span_name || (attrs["otel.name"] ?? "");
      // A span with no end still runs; one that ended in the instant it started did end.
      const ended = span.end_time > 0 && span.end_time >= span.start_time;
      return { span, name, attrs, start: span.start_time, end: ended ? span.end_time : undefined };
    })
    .sort((a, b) => a.start - b.start || (b.end ?? Infinity) - (a.end ?? Infinity) || outerRank(a.name) - outerRank(b.name))
    .map((item, order) => {
      // Span IDs can repeat in one trace: tracing reuses the IDs of closed spans.
      const recorded = item.span.span_id || item.attrs.span_id || `${item.name}-${item.start}`;
      const count = seen.get(recorded) ?? 0;
      seen.set(recorded, count + 1);
      return {
        ...item,
        recorded,
        id: count === 0 ? recorded : `${recorded}~${count}`,
        order,
        trace: item.span.trace_id || item.attrs.trace_id || "",
        session: item.attrs["gcp.vertex.agent.session_id"] || item.attrs["gen_ai.conversation.id"] || undefined,
      };
    });

  const byRecorded = new Map<string, Item[]>();
  for (const item of items) byRecorded.set(item.recorded, [...(byRecorded.get(item.recorded) ?? []), item]);
  // The agent each invocation ran, for spans that name none: when several agents run at once in
  // one session, a span of another invocation that stands for the span's agent is its parent
  // before one that does not.
  const invoked = new Map<string, string>();
  for (const item of items) {
    const agent = ownAgent(item);
    if (item.trace && agent && !invoked.has(item.trace)) invoked.set(item.trace, agent);
  }
  for (const item of items) {
    const named = item.span.parent_span_id ?? item.attrs.parent_span_id;
    if (named) {
      // Of the spans with that ID, the one open around this span.
      const candidates = (byRecorded.get(named) ?? []).filter((candidate) => candidate !== item);
      const parent = candidates.find((candidate) => holds(candidate, item)) ?? (candidates.length === 1 ? candidates[0] : undefined);
      if (parent) {
        item.parent = parent;
        continue;
      }
    }
    const own = ownAgent(item);
    let best: { item: Item; nearness: number; length: number } | undefined;
    for (let index = item.order - 1; index >= 0; index -= 1) {
      const holder = items[index];
      if (!holds(holder, item)) continue;
      const near = nearness(holder, item);
      if (near === undefined) continue;
      // Of spans equally near, one that stands for the span's agent comes first, then one that
      // stands for no agent, then one of another agent's: agents run at once.
      const wanted = near === 0 ? own : (own ?? invoked.get(item.trace));
      const named = wanted ? identity(holder) : undefined;
      const rank = near * 3 + (!wanted || named === wanted ? 0 : named === undefined ? 1 : 2);
      const length = (holder.end ?? Infinity) - holder.start;
      // Walking back, a later holder of the same length is the inner one, so it stays.
      if (!best || rank < best.nearness || (rank === best.nearness && length < best.length)) best = { item: holder, nearness: rank, length };
    }
    item.parent = best?.item;
  }

  // Each span becomes a step of its own or joins the step of the span it ran in.
  const stepOf = new Map<Item, Step | undefined>();
  const modelSteps = new Set<Step>();
  const steps: Step[] = [];
  const at = (ns: number) => (ns - origin) / 1_000_000;
  const join = (step: Step, item: Item) => {
    for (const [key, value] of Object.entries(item.attrs)) if (!OWN_KEYS.has(key)) step.attributes[key] = value;
    step.spans = [...(step.spans ?? []), visible(item.name)];
    step.tokens = tokensOf(step.attributes);
    step.error = errorOf(step.attributes);
    stepOf.set(item, step);
    return step;
  };
  const resolve = (item: Item, visiting = new Set<Item>()): Step | undefined => {
    if (stepOf.has(item)) return stepOf.get(item);
    // A parent chain that loops back is cut where it does.
    visiting.add(item);
    const parentItem = item.parent && !visiting.has(item.parent) ? item.parent : undefined;
    const parent = parentItem ? resolve(parentItem, visiting) : undefined;
    const a = item.attrs;
    const name = item.name;
    // `LlmAgent::run`'s setup span closes as soon as the agent's stream is built.
    if (name === "run" && !a["gen_ai.operation.name"] && (a["invocation.id"] !== undefined || a["agent.name"] !== undefined)) {
      stepOf.set(item, parent);
      return parent;
    }
    if (isModelSpan(name, a) && parent && modelSteps.has(parent)) {
      const step = join(parent, item);
      step.label = visible(modelOf(step.attributes));
      return step;
    }
    if (name === "team.run" && parent?.kind === "agent" && parent.agent === visible(a["team.name"] ?? "")) return join(parent, item);
    if (name === "team.member.run" && parent && (parent.kind === "handoff" || parent.kind === "tool") && memberOf(parent) === a["team.member"]) {
      return join(parent, item);
    }
    if (name === "team.relationship.execute" && parent?.kind === "tool" && parent.attributes["gen_ai.tool.name"] === a["team.relationship.to"]) {
      // The coordinator's tool call that runs the delegation is the delegation.
      const step = join(parent, item);
      step.kind = "handoff";
      step.label = visible(`→ ${a["team.relationship.to"]}`);
      step.agent = visible(a["team.relationship.to"] ?? "");
      return step;
    }

    const own = agentOf(name, a);
    let kind: StepKind;
    let label: string;
    let agent = own ?? undefined;
    if (name === "team.relationship.execute") {
      kind = "handoff";
      label = `→ ${a["team.relationship.to"] || "member"}`;
      agent = a["team.relationship.to"] || undefined;
    } else if (name === "team.member.run") {
      kind = "agent";
      label = a["team.member"] || "member";
      agent = a["team.member"] || undefined;
    } else if (name === "team.run") {
      kind = "agent";
      label = a["team.name"] || "team";
      agent = a["team.coordinator"] || a["team.name"] || undefined;
    } else if (name === "agent.run" || name === "agent.execute" || a["gen_ai.operation.name"] === "invoke_agent" || name.startsWith("invoke_agent ")) {
      kind = "agent";
      label = own ?? name;
      // An agent that runs inside another agent's work was handed it.
      if (parent?.agent && own && parent.agent !== visible(own)) {
        kind = "handoff";
        label = `→ ${own}`;
      }
    } else if (name === "tool.execute" || a["gen_ai.operation.name"] === "execute_tool" || name.startsWith("execute_tool")) {
      kind = "tool";
      label = a["gen_ai.tool.name"] || a["tool.name"] || name.replace(/^execute_tool /, "");
    } else if (isModelSpan(name, a)) {
      kind = "model";
      label = modelOf(a);
    } else if (a["gcp.vertex.agent.event_id"]?.includes("->")) {
      kind = "flow";
      label = a["gcp.vertex.agent.event_id"];
    } else {
      kind = "step";
      label = name || "span";
    }
    const step: Step = {
      id: item.id,
      parent: parent?.id,
      depth: 0,
      kind,
      label: visible(label),
      agent: agent ? visible(agent) : parent?.agent,
      start: at(item.start),
      end: item.end === undefined ? undefined : at(item.end),
      tokens: tokensOf(a),
      error: errorOf(a),
      spans: [visible(name)],
      attributes: Object.fromEntries(Object.entries(a).filter(([key]) => key !== "parent_span_id")),
    };
    if (kind === "model") modelSteps.add(step);
    steps.push(step);
    stepOf.set(item, step);
    return step;
  };
  for (const item of items) resolve(item);

  for (const step of steps) {
    if (step.kind !== "model" || step.end === undefined || step.error) continue;
    const a = step.attributes;
    const asked = a["gcp.vertex.agent.llm_request"] ?? a["gen_ai.input.messages"] ?? a["gen_ai.system_instructions"];
    const answered = a["gcp.vertex.agent.llm_response"] ?? a["gen_ai.output.messages"];
    if (asked === undefined && answered === undefined && step.tokens === undefined) step.note = NO_CONTENT;
    else if (asked !== undefined && answered === undefined && !asked.startsWith(OMITTED) && step.tokens === undefined) {
      step.unanswered = true;
      step.note = NO_RESPONSE;
    }
  }

  // Spans arrive when they end, so a call still waiting comes from the session's events.
  const ordered = treeOrder(steps);
  for (const call of pending) {
    const under = [...ordered].reverse().find((step) => step.agent === call.agent && (step.kind === "agent" || step.kind === "handoff"));
    steps.push({
      id: call.id,
      parent: under?.id,
      depth: 0,
      kind: call.held ? "held" : "tool",
      label: visible(call.name),
      agent: call.agent ? visible(call.agent) : undefined,
      start: at(call.at * 1_000_000),
      end: undefined,
      payloads: [{ label: "Arguments", raw: pretty(call.args) }],
      attributes: { "gen_ai.tool.name": call.name },
    });
  }
  return finish("trace", treeOrder(steps), (nowNs - origin) / 1_000_000);
}

/** `steps` in tree order — each step, then its children by start — with their depths. */
function treeOrder(steps: Step[]): Step[] {
  const known = new Set(steps.map((step) => step.id));
  const children = new Map<string | undefined, Step[]>();
  for (const step of steps) {
    const parent = step.parent && known.has(step.parent) ? step.parent : undefined;
    children.set(parent, [...(children.get(parent) ?? []), step]);
  }
  const out: Step[] = [];
  const visit = (parent: string | undefined, depth: number) => {
    for (const step of [...(children.get(parent) ?? [])].sort((a, b) => a.start - b.start)) {
      step.depth = depth;
      out.push(step);
      visit(step.id, depth + 1);
    }
  };
  visit(undefined, 0);
  return out;
}

type Part = Record<string, unknown>;

function text(parts: Part[]): string {
  return parts
    .map((part) => (typeof part.text === "string" ? part.text : ""))
    .filter(Boolean)
    .join("\n")
    .trim();
}

function calls(parts: Part[]): Array<{ id?: string; name: string; args: unknown }> {
  return parts.flatMap((part) => {
    const call = (part.functionCall ?? part.function_call) as { id?: string; name?: string; args?: unknown } | undefined;
    return call?.name ? [{ id: call.id, name: call.name, args: call.args ?? {} }] : [];
  });
}

function responses(parts: Part[]): Array<{ id?: string; name: string; response: unknown }> {
  return parts.flatMap((part) => {
    const reply = (part.functionResponse ?? part.function_response) as { id?: string; name?: string; response?: unknown } | undefined;
    return reply?.name ? [{ id: reply.id, name: reply.name, response: reply.response ?? {} }] : [];
  });
}

function short(line: string, length = 64): string {
  const single = line.replace(/\s+/g, " ").trim();
  return single.length > length ? `${single.slice(0, length - 1)}…` : single;
}

/**
 * The run in a session's events, for a server without telemetry: each invocation, the agents
 * that spoke in it in turn (an agent after the first is a handoff), and under each its tool calls
 * and replies. A model reply takes the time since the step before it; a tool call lasts until its
 * reply, and one held for a person's yes has no end yet.
 */
export function runFromEvents(events: RuntimeEvent[], now = Date.now()): Run {
  const timed = events
    .filter((event) => event.timestamp && !event.partial)
    .map((event) => ({ event, at: Date.parse(event.timestamp as string) }))
    .filter((item) => Number.isFinite(item.at))
    .sort((a, b) => a.at - b.at);
  if (timed.length === 0) return emptyRun("events");
  const origin = timed[0].at;
  const steps: Step[] = [];
  const open = new Map<string, Step>();
  let root: Step | undefined;
  let invocation: string | undefined;
  let speaker: Step | undefined;
  let previous = 0;
  for (const { event, at } of timed) {
    const t = at - origin;
    const author = event.author ?? "agent";
    const parts = (event.content?.parts ?? []) as Part[];
    if (event.invocation_id !== invocation || !root) {
      invocation = event.invocation_id;
      root = undefined;
      speaker = undefined;
    }
    if (author === "user") {
      const said = text(parts);
      steps.push({
        id: event.id,
        depth: 0,
        kind: "person",
        label: visible(short(said ? `You: ${said}` : "You")),
        start: t,
        end: t,
        payloads: said ? [{ label: "Message", raw: visible(said) }] : undefined,
        attributes: { "event.id": event.id, ...(event.invocation_id ? { "invocation.id": event.invocation_id } : {}) },
      });
      previous = t;
      continue;
    }
    if (!root) {
      root = { id: `run-${event.invocation_id ?? event.id}`, depth: 0, kind: "agent", label: visible(author), agent: visible(author), start: previous, end: t, attributes: event.invocation_id ? { "invocation.id": event.invocation_id } : {} };
      steps.push(root);
      speaker = root;
    }
    if (visible(author) === root.agent) {
      speaker = root;
    } else if (speaker?.agent !== visible(author)) {
      speaker = { id: `handoff-${event.id}`, parent: root.id, depth: 1, kind: "handoff", label: visible(`→ ${author}`), agent: visible(author), start: previous, end: t, attributes: event.branch ? { branch: event.branch } : {} };
      steps.push(speaker);
    }
    const under = speaker ?? root;
    const delta = event.actions?.state_delta;
    const facts: Record<string, string> = {
      "event.id": event.id,
      ...(event.branch ? { branch: event.branch } : {}),
      ...(delta && Object.keys(delta).length > 0 ? { state_delta: pretty(delta) } : {}),
      ...(event.error_code ? { "error.type": event.error_code } : {}),
    };
    const said = text(parts);
    if (said) {
      steps.push({ id: `${event.id}-text`, parent: under.id, depth: under.depth + 1, kind: "model", label: visible(short(said)), agent: under.agent, start: previous, end: t, payloads: [{ label: "Reply", raw: visible(said) }], attributes: facts });
    }
    for (const call of calls(parts)) {
      const held = Boolean(event.actions?.tool_confirmation) || event.event_metadata?.["adk.long_running"] === "true";
      const step: Step = { id: `${event.id}-${call.id ?? call.name}`, parent: under.id, depth: under.depth + 1, kind: held ? "held" : "tool", label: visible(call.name), agent: under.agent, start: t, end: undefined, payloads: [{ label: "Arguments", raw: pretty(call.args) }], attributes: facts };
      steps.push(step);
      open.set(call.id ?? call.name, step);
    }
    for (const reply of responses(parts)) {
      const step = open.get(reply.id ?? reply.name);
      if (step) {
        step.end = t;
        step.kind = "tool";
        step.payloads = [...(step.payloads ?? []), { label: "Result", raw: pretty(reply.response) }];
        open.delete(reply.id ?? reply.name);
      }
    }
    const transfer = event.actions?.transfer_to_agent;
    if (transfer) {
      steps.push({ id: `${event.id}-transfer`, parent: under.id, depth: under.depth + 1, kind: "handoff", label: visible(`hands off to ${transfer}`), agent: under.agent, start: t, end: t, attributes: facts });
    }
    if (!said && calls(parts).length === 0 && responses(parts).length === 0 && !transfer && event.error_message) {
      steps.push({ id: `${event.id}-error`, parent: under.id, depth: under.depth + 1, kind: "step", label: visible(short(event.error_message)), agent: under.agent, start: t, end: t, error: event.error_code ? visible(event.error_code) : "error", payloads: [{ label: "Error", raw: visible(event.error_message) }], attributes: facts });
    }
    under.end = Math.max(under.end ?? t, t);
    root.end = Math.max(root.end ?? t, t);
    previous = t;
  }
  // A step still open keeps its agent, and the run, open too.
  for (const step of open.values()) {
    for (let parent = steps.find((s) => s.id === step.parent); parent; parent = steps.find((s) => s.id === parent?.parent)) parent.end = undefined;
  }
  return finish("events", steps, now - origin);
}

function emptyRun(source: Run["source"]): Run {
  return { source, steps: [], total: 0, agents: [], tokens: { input: 0, output: 0 }, failed: 0, live: false };
}

function finish(source: Run["source"], steps: Step[], elapsed: number): Run {
  const live = steps.some((step) => step.end === undefined);
  const last = Math.max(0, ...steps.map((step) => step.end ?? step.start));
  const total = Math.max(1, live ? Math.max(last, elapsed) : last);
  const agents = [...new Set(steps.map((step) => step.agent).filter((agent): agent is string => Boolean(agent)))];
  const tokens = steps.reduce(
    (sum, step) => ({ input: sum.input + (step.tokens?.input ?? 0), output: sum.output + (step.tokens?.output ?? 0) }),
    { input: 0, output: 0 },
  );
  const failed = steps.filter((step) => step.error).length;
  return { source, steps, total, agents, tokens, failed, live };
}

// ── The inspector's reading of a step ──

/** A part of an `adk-core` `Content`, as `call_llm` records it. */
function contentPart(part: Part): MessagePart {
  if (typeof part.thinking === "string") return { kind: "thinking", text: visible(part.thinking) };
  if (typeof part.text === "string") return { kind: "text", text: visible(part.text) };
  const call = (part.functionCall ?? part.function_call ?? (typeof part.name === "string" && "args" in part ? part : undefined)) as
    | { name?: string; args?: unknown }
    | undefined;
  if (call?.name) return { kind: "call", name: visible(call.name), text: pretty(call.args ?? {}) };
  const reply = (part.functionResponse ?? part.function_response) as { name?: string; response?: unknown } | undefined;
  if (reply) return { kind: "result", name: reply.name ? visible(reply.name) : undefined, text: pretty(reply.response ?? reply) };
  const kind = Object.keys(part).find((key) => key !== "id" && key !== "signature");
  return { kind: "data", name: kind ? visible(kind) : undefined, text: pretty(part) };
}

/** A part of a GenAI semantic-conventions message, as content capture records it. */
function genaiPart(part: Part): MessagePart {
  const content = part.content ?? part.text;
  switch (part.type) {
    case "text":
      return { kind: "text", text: visible(String(content ?? "")) };
    case "reasoning":
      return { kind: "thinking", text: visible(String(content ?? "")) };
    case "tool_call":
      return { kind: "call", name: typeof part.name === "string" ? visible(part.name) : undefined, text: pretty(part.arguments ?? {}) };
    case "tool_call_response":
      return { kind: "result", name: typeof part.id === "string" ? visible(part.id) : undefined, text: pretty(part.response ?? part.result ?? "") };
    default:
      return { kind: "data", name: typeof part.type === "string" ? visible(part.type) : undefined, text: pretty(part) };
  }
}

function contents(value: unknown): Message[] {
  const list = Array.isArray(value) ? value : value && typeof value === "object" ? [value] : [];
  return list
    .filter((content): content is { role?: string; parts?: Part[] } => Boolean(content) && typeof content === "object")
    .map((content) => ({ role: visible(String(content.role ?? "")), parts: (Array.isArray(content.parts) ? content.parts : []).map(contentPart) }));
}

function genaiMessages(value: unknown): Message[] {
  return (Array.isArray(value) ? value : [])
    .filter((message): message is { role?: string; parts?: Part[] } => Boolean(message) && typeof message === "object")
    .map((message) => ({ role: visible(String(message.role ?? "")), parts: (Array.isArray(message.parts) ? message.parts : []).map(genaiPart) }));
}

function systemMessage(value: unknown): Message | undefined {
  const parts = (Array.isArray(value) ? value : []).filter((part): part is Part => Boolean(part) && typeof part === "object").map(genaiPart);
  return parts.length > 0 ? { role: "system", parts } : undefined;
}

function toolsOf(value: unknown): Payload["tools"] {
  const list = Array.isArray(value) ? value : [];
  return list
    .filter((tool): tool is Part => Boolean(tool) && typeof tool === "object")
    .map((tool) => ({
      name: visible(String(tool.name ?? "tool")),
      description: visible(String(tool.description ?? "")),
      parameters: pretty(tool.parameters ?? tool.parameters_json_schema ?? {}),
    }));
}

/** A model call's request: `call_llm`'s, else the GenAI content of its inference span. */
function requestOf(a: Record<string, string>): Payload | undefined {
  const recorded = a["gcp.vertex.agent.llm_request"];
  const input = a["gen_ai.input.messages"];
  const system = a["gen_ai.system_instructions"];
  const definitions = a["gen_ai.tool.definitions"];
  if (recorded === undefined && input === undefined && system === undefined) return undefined;
  const tools = toolsOf(parsed(definitions));
  const request = parsed(recorded) as { contents?: unknown; config?: Record<string, unknown> } | undefined;
  if (request && typeof request === "object") {
    const messages = contents(request.contents);
    const instructions = systemMessage(parsed(system));
    if (instructions && !messages.some((message) => message.role === "system")) messages.unshift(instructions);
    const settings = Object.entries(request.config ?? {})
      .filter(([, value]) => value !== null && value !== undefined)
      .map(([key, value]): [string, string] => [visible(key), typeof value === "object" ? pretty(value) : visible(String(value))]);
    return { label: "Request", raw: pretty(recorded), messages, tools, settings };
  }
  const genai = parsed(input);
  if (genai !== undefined || parsed(system) !== undefined) {
    const instructions = systemMessage(parsed(system));
    const messages = [...(instructions ? [instructions] : []), ...genaiMessages(genai)];
    const raw = pretty({ system_instructions: parsed(system), input_messages: genai, tool_definitions: parsed(definitions) });
    return { label: "Request", raw, messages, tools };
  }
  const shown = recorded ?? input ?? system ?? "";
  return { label: "Request", raw: visible(shown), note: payloadNote(shown) };
}

/** A model call's response: `call_llm`'s, else the GenAI content of its inference span. */
function responseOf(a: Record<string, string>): Payload | undefined {
  const recorded = a["gcp.vertex.agent.llm_response"];
  const output = a["gen_ai.output.messages"];
  if (recorded === undefined && output === undefined) return undefined;
  const response = parsed(recorded);
  if (response && typeof response === "object") return { label: "Response", raw: pretty(recorded), messages: contents(response) };
  const genai = parsed(output);
  if (genai !== undefined) return { label: "Response", raw: pretty(output), messages: genaiMessages(genai) };
  const shown = recorded ?? output ?? "";
  return { label: "Response", raw: visible(shown), note: payloadNote(shown) };
}

function toolPayload(label: string, value: string | undefined): Payload | undefined {
  if (value === undefined) return undefined;
  return { label, raw: pretty(value), note: payloadNote(value) };
}

/** What the inspector shows of `step`: its payloads in full, and its other attributes. */
export function inspect(step: Step): { payloads: Payload[]; attrs: Array<[string, string]> } {
  const a = step.attributes;
  const payloads =
    step.payloads ??
    [
      requestOf(a),
      responseOf(a),
      toolPayload("Arguments", a["gen_ai.tool.call.arguments"]),
      toolPayload("Result", a["gen_ai.tool.call.result"]),
    ].filter((payload): payload is Payload => payload !== undefined);
  const rank = (key: string) => (key.startsWith("gen_ai.") ? 0 : key.startsWith("adk.") || key.includes(".") ? 1 : 2);
  const attrs = Object.entries(a)
    .filter(([key]) => !SHOWN_ELSEWHERE.has(key))
    .sort(([x], [y]) => rank(x) - rank(y) || x.localeCompare(y))
    .map(([key, value]): [string, string] => [visible(key), visible(value)]);
  return { payloads, attrs };
}

// ── The graph's reading of the run ──

/** How each member of the topology stands in the run: held for a person, still working, failed, done or idle. */
export function memberStates(run: Run, members: TopologyMember[]): Map<string, { state: MemberState; time?: number }> {
  const states = new Map<string, { state: MemberState; time?: number }>();
  for (const member of members) {
    const own = run.steps.filter((step) => step.agent === member.name);
    if (own.length === 0) {
      states.set(member.name, { state: "idle" });
      continue;
    }
    // Busy time: the time any of its steps ran, each moment once.
    const spans = own.map((step) => [step.start, step.end ?? run.total] as const).sort((a, b) => a[0] - b[0]);
    let time = 0;
    let reach = -Infinity;
    for (const [start, end] of spans) {
      if (end <= reach) continue;
      time += end - Math.max(start, reach);
      reach = end;
    }
    const state: MemberState = own.some((step) => step.kind === "held" && step.end === undefined)
      ? "held"
      : own.some((step) => step.end === undefined)
        ? "active"
        : own.some((step) => step.error)
          ? "failed"
          : "done";
    states.set(member.name, { state, time });
  }
  return states;
}

/** Steps a person can see: none under a folded step. */
export function shownSteps(steps: Step[], folded: ReadonlySet<string>): Step[] {
  const hidden = new Set<string>();
  return steps.filter((step) => {
    if (step.parent && (hidden.has(step.parent) || folded.has(step.parent))) {
      hidden.add(step.id);
      return false;
    }
    return true;
  });
}

/** A duration for people: milliseconds under a second, then seconds, then minutes. */
export function duration(ms: number): string {
  if (ms < 1) return "<1 ms";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)} s`;
  const minutes = Math.floor(ms / 60_000);
  return `${minutes} min ${Math.round((ms % 60_000) / 1000)} s`;
}

/** A tick on the trace's clock: 0, 200 ms, 10 s, 2.5 s. */
export function tickText(ms: number): string {
  if (ms === 0) return "0";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${Number((ms / 1000).toFixed(2))} s`;
  return duration(ms);
}

/** Four or five round ticks across `total` milliseconds, for the trace's clock. */
export function ticks(total: number): number[] {
  const raw = total / 4;
  const power = 10 ** Math.floor(Math.log10(Math.max(raw, 1e-3)));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * power).find((candidate) => candidate >= raw) ?? raw;
  const out: number[] = [];
  for (let t = 0; t <= total + 1e-9; t += step) out.push(t);
  return out;
}

/** A token count for people: 6,120 reads as 6.1k. */
export function tokensText(count: number): string {
  return count >= 1000 ? `${(count / 1000).toFixed(count >= 10_000 ? 0 : 1)}k` : String(count);
}
