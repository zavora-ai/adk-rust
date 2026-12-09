// The developer view of a run (spec 3.3 §12 developer track): the graph, the tree and the trace
// of one run, read from the session's trace spans or, without telemetry, its events.
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../src/App";
import { Inspect } from "../src/developer/Inspect";
import { duration, inspect, memberStates, openWork, runFromEvents, runFromSpans, shownSteps, tickText, ticks } from "../src/developer/run";
import type { Run, Step } from "../src/developer/run";
import type { TraceSpan } from "../src/developer/types";
import {
  DeveloperFixture,
  InspectFixture,
  operationsAgent,
  operationsEvents,
  operationsTrace,
  researchAgent,
  researchTrace,
  withoutParents,
} from "../src/fixture/developer";
import { inspectOnly } from "../src/route";

const NOW = Date.parse("2026-11-19T10:00:00Z");

/** The run as a tree of `kind label` lines. */
function tree(run: Run): string[] {
  return run.steps.map((step) => `${"  ".repeat(step.depth)}${step.kind} ${step.label}`);
}

function find(run: Run, test: (step: Step) => boolean): Step {
  const step = run.steps.find(test);
  if (!step) throw new Error("no such step");
  return step;
}

describe("a run from the trace", () => {
  const run = runFromSpans(operationsTrace(NOW), NOW, openWork(operationsEvents(NOW)));

  it("nests every step under the agent that ran it, with handoffs for the agents it handed to", () => {
    expect(tree(run)).toEqual([
      "agent operations",
      "  model claude-opus-5-5",
      "  handoff → metrics",
      "    model claude-sonnet-5-5",
      "    tool query_p95",
      "    tool read_deploys",
      "    model claude-sonnet-5-5",
      "  model claude-opus-5-5",
      "  tool render_screen",
      "  handoff → deployer",
      "    model claude-sonnet-5-5",
      "    held restart_service",
    ]);
  });

  it("makes one step of a model call's spans, with its request, response and thinking", () => {
    const first = run.steps[1];
    expect(first.spans).toEqual(["call_llm", "chat claude-opus-5-5"]);
    expect(first.tokens).toEqual({ input: 1240, output: 186 });
    const { payloads, attrs } = inspect(first);
    expect(payloads.map((payload) => payload.label)).toEqual(["Request", "Response"]);
    expect(payloads[0].messages?.map((message) => message.role)).toEqual(["system", "user"]);
    expect(payloads[0].messages?.[1].parts).toEqual([{ kind: "text", text: expect.stringContaining("Checkout feels slow") }]);
    expect(payloads[1].messages?.[0].parts).toEqual([
      { kind: "thinking", text: "Measure before touching anything: Metrics reads, Deployer changes." },
      { kind: "text", text: "Delegate the measurement to Metrics, then decide on a rollback." },
    ]);
    // The raw request is the whole payload, and the inspector lists no payload twice.
    expect(payloads[0].raw).toContain('"Checkout feels slow');
    expect(attrs.map(([key]) => key)).not.toContain("gcp.vertex.agent.llm_request");
    expect(run.steps.some((step) => step.label === "call_llm" || step.label === "model call")).toBe(false);
  });

  it("shows a tool call's arguments and result together", () => {
    const query = find(run, (step) => step.label === "query_p95");
    expect(inspect(query).payloads.map((payload) => [payload.label, payload.raw.split("\n")[0]])).toEqual([
      ["Arguments", "{"],
      ["Result", "{"],
    ]);
  });

  it("is live while a call waits, and that call is held for the person", () => {
    expect(run.live).toBe(true);
    const held = find(run, (step) => step.kind === "held");
    expect(held.end).toBeUndefined();
    expect(held.agent).toBe("deployer");
    expect(inspect(held).payloads[0].raw).toContain('"checkout-api"');
    expect(run.total).toBeCloseTo(38_400, -1);
    expect(run.tokens).toEqual({ input: 6290, output: 820 });
  });

  it("gives each member its state: the coordinator works, Metrics is done, Deployer needs you", () => {
    const states = memberStates(run, operationsAgent().topology!.members);
    expect(states.get("operations")?.state).toBe("active");
    expect(states.get("metrics")).toEqual({ state: "done", time: expect.closeTo(9800, -1) });
    expect(states.get("deployer")?.state).toBe("held");
  });

  it("ends when the trace has every span and nothing waits", () => {
    const done = runFromSpans(operationsTrace(NOW), NOW);
    expect(done.live).toBe(false);
    expect(done.steps.find((step) => step.label === "metrics")?.kind).toBe("agent");
  });

  it("makes text a model or tool wrote inert", () => {
    const sly: TraceSpan = { ...operationsTrace(NOW)[0], name: "", span_id: "x", attributes: { "gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "read‮file", "gen_ai.tool.call.result": "ok​" } };
    const steps = runFromSpans([sly], NOW).steps;
    expect(steps[0].label).toBe("read\\u{202e}file");
    expect(inspect(steps[0]).payloads[0].raw).toBe("ok\\u{200b}");
  });
});

describe("a team run whose members ran at once", () => {
  const RESEARCH_TREE = [
    "agent research",
    "  agent lead",
    "    model claude-opus-5-5",
    "    handoff → scout",
    "      model claude-sonnet-5-5",
    "      tool web_search",
    "      model claude-sonnet-5-5",
    "    handoff → critic",
    "      model claude-sonnet-5-5",
    "      model model call",
    "    model claude-opus-5-5",
  ];

  it("nests each span under the parent its ID names, though the members' calls overlap", () => {
    expect(tree(runFromSpans(researchTrace(NOW), NOW))).toEqual(RESEARCH_TREE);
  });

  it("without parent IDs, keeps each member's calls under its own delegation", () => {
    const run = runFromSpans(withoutParents(researchTrace(NOW)), NOW);
    expect(tree(run)).toEqual(RESEARCH_TREE);
  });

  it("makes one handoff of a delegation's tool call, relationship and member run", () => {
    const run = runFromSpans(researchTrace(NOW), NOW);
    const scout = find(run, (step) => step.label === "→ scout");
    expect(scout.spans).toEqual(["execute_tool scout", "team.relationship.execute", "team.member.run"]);
    expect(scout.agent).toBe("scout");
    expect(inspect(scout).payloads.map((payload) => payload.label)).toEqual(["Arguments", "Result"]);
  });

  it("marks the refused call and the failed delegation, and counts them", () => {
    const run = runFromSpans(researchTrace(NOW), NOW);
    expect(find(run, (step) => step.label === "model call").error).toBe("spend.limit_exceeded");
    expect(find(run, (step) => step.label === "→ critic").error).toBe("team.status: failed");
    expect(run.failed).toBe(2);
    const states = memberStates(run, researchAgent().topology!.members);
    expect(states.get("critic")?.state).toBe("failed");
    expect(states.get("scout")).toEqual({ state: "done", time: expect.closeTo(9900, -1) });
  });

  it("says when payloads were not recorded or were cut, and how to record them", () => {
    const run = runFromSpans(researchTrace(NOW), NOW);
    const critic = run.steps.filter((step) => step.agent === "critic" && step.kind === "model");
    expect(inspect(critic[0]).payloads.map((payload) => payload.note)).toEqual([
      expect.stringContaining("RunConfig::record_payloads"),
      expect.stringContaining("RunConfig::record_payloads"),
    ]);
    const cut = run.steps.filter((step) => step.agent === "scout" && step.kind === "model")[1];
    expect(inspect(cut).payloads[0].note).toMatch(/trace_payload_max_bytes: 2911 bytes left out.*record-payloads/);
  });

  it("reads a request's tool calls and results, and the response's thinking", () => {
    const run = runFromSpans(researchTrace(NOW), NOW);
    const last = run.steps.filter((step) => step.agent === "lead" && step.kind === "model")[1];
    const request = inspect(last).payloads[0];
    expect(request.messages?.map((message) => `${message.role}: ${message.parts.map((part) => `${part.kind}${part.name ? ` ${part.name}` : ""}`).join(", ")}`)).toEqual([
      "system: text",
      "user: text",
      "model: call scout, call critic",
      "function: result scout",
      "function: result critic",
    ]);
    expect(request.settings).toEqual([["max_output_tokens", "4096"]]);
    const first = run.steps.filter((step) => step.agent === "lead" && step.kind === "model")[0];
    expect(first.tokens).toEqual({ input: 2100, output: 160, cacheRead: 1260, reasoning: 64 });
    expect(inspect(first).payloads[1].messages?.[0].parts[0].kind).toBe("thinking");
  });

  it("explains a model call the trace holds no content for, and one that got no response", () => {
    const at = (s: number) => (NOW - 5000 + s * 1000) * 1_000_000;
    const bare: TraceSpan = { name: "chat claude-sonnet-5-5", span_id: "a", trace_id: "i", start_time: at(0), end_time: at(1), attributes: { "gen_ai.operation.name": "chat" } };
    const asked: TraceSpan = { name: "call_llm", span_id: "b", trace_id: "i", start_time: at(2), end_time: at(2.001), attributes: { "gcp.vertex.agent.llm_request": '{"model":"m","contents":[]}' } };
    const [first, second] = runFromSpans([bare, asked], NOW).steps;
    expect(first.note).toContain("OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT=SPAN_ONLY");
    expect(second.unanswered).toBe(true);
    expect(second.label).toBe("m");
    expect(second.note).toContain("No response was recorded");
  });
});

describe("a trace with names from before export and no parent IDs", () => {
  // As an exporter that renames the model's spans and records no parents sends them: two
  // agents planning in their own sessions at once, each inside the application's own span.
  const at = (s: number) => (NOW - 10_000 + s * 1000) * 1_000_000;
  const span = (name: string, id: string, start: number, end: number, attributes: Record<string, string>): TraceSpan => ({
    name,
    span_id: id,
    trace_id: attributes["gcp.vertex.agent.invocation_id"] ?? id,
    start_time: at(start),
    end_time: at(end),
    attributes,
  });
  const agent = (who: string, start: number, end: number) => {
    const own = { "gcp.vertex.agent.invocation_id": `inv-${who}`, "gcp.vertex.agent.session_id": `s-${who}` };
    return [
      span(`plan ${who}`, `plan-${who}`, start - 0.01, end + 0.01, { "gen_ai.agent.name": who }),
      span(`invoke_agent ${who}`, `agent-${who}`, start, end, { ...own, "gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": who }),
      span("run", "1", start, start, { ...own, "agent.name": who, "invocation.id": `inv-${who}` }),
      span("call_llm", `call-${who}`, start + 0.01, end - 0.01, own),
      span("model.call", "2", start + 0.02, end - 0.02, own),
      span("gen_ai.generate", "3", start + 0.02, end - 0.02, { ...own, "gen_ai.operation.name": "chat", "gen_ai.request.model": `model-${who}` }),
    ];
  };

  it("keeps each agent's call in its own session and folds the call's spans into one step", () => {
    // Bea starts after Ana and ends before her: by time alone, Bea's call sits in Ana's.
    const run = runFromSpans([span("match", "m", 0, 9, {}), ...agent("ana", 1, 6), ...agent("bea", 2, 4)], NOW);
    expect(tree(run)).toEqual([
      "step match",
      "  step plan ana",
      "    agent ana",
      "      model model-ana",
      "  step plan bea",
      "    agent bea",
      "      model model-bea",
    ]);
    expect(run.steps.every((step) => step.id !== "1")).toBe(true);
    expect(new Set(run.steps.map((step) => step.id)).size).toBe(run.steps.length);
  });
});

describe("a run from the session's events", () => {
  const run = runFromEvents(operationsEvents(NOW), NOW);

  it("shows the person, the agents in turn and the call that waits", () => {
    expect(run.source).toBe("events");
    expect(tree(run)).toEqual([
      "person You: Checkout feels slow since this morning. Find out why, and …",
      "agent operations",
      "  model Asking Metrics to measure first.",
      "  handoff hands off to metrics",
      "  handoff → metrics",
      "    model checkout p95 went from 410 to 840 ms after the 09:12 deploy.",
      "  model Handing the rollback to Deployer.",
      "  handoff hands off to deployer",
      "  handoff → deployer",
      "    held restart_service",
    ]);
    expect(run.live).toBe(true);
    expect(run.steps.find((step) => step.label === "operations")?.end).toBeUndefined();
  });

  it("records a state change on the step that made it", () => {
    const step = find(run, (candidate) => candidate.label === "Handing the rollback to Deployer.");
    expect(inspect(step).attrs).toContainEqual(["state_delta", expect.stringContaining('"suspect"')]);
  });
});

describe("the run's helpers", () => {
  it("hides the steps under a folded step", () => {
    const run = runFromSpans(operationsTrace(NOW), NOW, openWork(operationsEvents(NOW)));
    const metrics = find(run, (step) => step.label === "→ metrics");
    const shown = shownSteps(run.steps, new Set([metrics.id]));
    expect(shown.length).toBe(run.steps.length - 4);
    expect(shown).toContain(metrics);
  });

  it("writes durations and round ticks for people", () => {
    expect([duration(0.4), duration(212), duration(2600), duration(38_400), duration(125_000)]).toEqual(["<1 ms", "212 ms", "2.60 s", "38.4 s", "2 min 5 s"]);
    expect(ticks(38_400)).toEqual([0, 10_000, 20_000, 30_000]);
    expect(ticks(800)).toEqual([0, 200, 400, 600, 800]);
    expect([0, 200, 2500, 10_000].map(tickText)).toEqual(["0", "200 ms", "2.5 s", "10 s"]);
  });

  it("reads the inspect-only mode from the page's head", () => {
    const page = (content?: string) => ({ querySelector: () => (content ? { getAttribute: () => content } : null) }) as unknown as Document;
    expect([inspectOnly(page("inspect")), inspectOnly(page("full")), inspectOnly(page())]).toEqual([true, false, false]);
  });
});

/** Storage with the user ID the panel reads the session's events with, as a developer typed it. */
function stubStorage(entries: Array<[string, string]>) {
  const items = new Map<string, string>(entries);
  vi.stubGlobal("localStorage", {
    get length() {
      return items.size;
    },
    clear: () => items.clear(),
    getItem: (key: string) => items.get(key) ?? null,
    key: (index: number) => [...items.keys()][index] ?? null,
    removeItem: (key: string) => void items.delete(key),
    setItem: (key: string, value: string) => void items.set(key, String(value)),
  } satisfies Storage);
}

describe("the developer panel's run view", () => {
  beforeEach(() => stubStorage([["adk.home.developer.user", "you"]]));
  afterEach(() => vi.unstubAllGlobals());

  it("names its tabs, opening on the run", async () => {
    render(<App client={new DeveloperFixture()} initialSection="developer" />);
    const tabs = await screen.findByRole("navigation", { name: "Developer panel" });
    expect(within(tabs).getAllByRole("button").map((tab) => tab.textContent)).toEqual(["Run", "Protocols", "State"]);
    expect(within(tabs).getByRole("button", { name: "Run" }).getAttribute("aria-pressed")).toBe("true");
  });

  it("opens on what waits for the person, and links the graph, the tree and the trace", async () => {
    render(<App client={new DeveloperFixture()} initialSection="developer" />);
    const tree = await screen.findByRole("tree", { name: "Steps of this run" });
    await waitFor(() => expect(within(tree).getAllByRole("treeitem").length).toBe(12));
    const inspector = screen.getByRole("complementary", { name: "restart_service" });
    expect(within(inspector).getByText("Held for you", { selector: "dd" })).toBeTruthy();
    expect(screen.getByRole("group", { name: "This run" }).textContent).toContain("Held for you");

    // The graph's Metrics picks its handoff in the tree and the trace.
    const graph = screen.getByRole("group", { name: "Agents and how they hand work to each other" });
    await userEvent.click(within(graph).getByRole("button", { name: /metrics/ }));
    expect(within(tree).getByRole("treeitem", { selected: true }).textContent).toContain("→ metrics");
    const trace = screen.getByRole("list", { name: "Steps on a timeline" });
    expect(within(trace).getByRole("button", { pressed: true }).getAttribute("aria-label")).toMatch(/^→ metrics, Handoff/);
    expect(within(graph).getByRole("button", { name: /deployer/ }).textContent).toContain("Needs you");
  });

  it("moves through the tree with the keyboard and folds a branch", async () => {
    render(<App client={new DeveloperFixture()} initialSection="developer" />);
    const tree = await screen.findByRole("tree", { name: "Steps of this run" });
    await waitFor(() => expect(within(tree).getAllByRole("treeitem").length).toBe(12));
    const items = within(tree).getAllByRole("treeitem");
    items[0].focus();
    fireEvent.keyDown(items[0], { key: "Home" });
    fireEvent.keyDown(items[0], { key: "ArrowDown" });
    fireEvent.keyDown(items[1], { key: "ArrowDown" });
    expect(document.activeElement?.textContent).toContain("→ metrics");
    fireEvent.keyDown(document.activeElement!, { key: "ArrowLeft" });
    await waitFor(() => expect(within(tree).getAllByRole("treeitem").length).toBe(8));
    expect(within(tree).getByRole("treeitem", { name: /→ metrics/ }).getAttribute("aria-expanded")).toBe("false");
  });

  it("shows a model call's request and response, readable or raw, in full", async () => {
    render(<App client={new DeveloperFixture()} initialSection="developer" />);
    const tree = await screen.findByRole("tree", { name: "Steps of this run" });
    await waitFor(() => expect(within(tree).getAllByRole("treeitem").length).toBe(12));
    await userEvent.click(within(tree).getAllByRole("treeitem")[1]);
    const inspector = screen.getByRole("complementary", { name: "claude-opus-5-5" });
    const request = within(inspector).getByRole("region", { name: "Request" });
    expect(request.textContent).toContain("Checkout feels slow since this morning");
    const response = within(inspector).getByRole("region", { name: "Response" });
    expect(within(response).getByText("Thinking")).toBeTruthy();
    await userEvent.click(within(request).getByRole("button", { name: "Raw" }));
    expect(within(request).getByText(/"contents": \[/)).toBeTruthy();
  });
});

describe("the home served for inspection", () => {
  beforeEach(() => stubStorage([]));
  afterEach(() => vi.unstubAllGlobals());

  it("shows the panel alone, with no control that acts, and moves between the roster's sessions", async () => {
    render(<Inspect client={new InspectFixture()} />);
    const tree = await screen.findByRole("tree", { name: "Steps of this run" });
    await waitFor(() => expect(within(tree).getAllByRole("treeitem").length).toBe(11));
    expect(screen.queryByRole("button", { name: /stop all/i })).toBeNull();
    expect(screen.queryByRole("link", { name: /threads/i })).toBeNull();
    expect(screen.getByRole("group", { name: "This run" }).textContent).toContain("2 failed");
    // The user the session belongs to comes from the trace.
    expect((screen.getByLabelText("User ID") as HTMLInputElement).placeholder).toBe("ana, from the trace");
    // Research's graph: the app the session's spans name.
    expect((screen.getByLabelText("Agent") as HTMLSelectElement).value).toBe("research");

    await userEvent.selectOptions(screen.getByLabelText("Session"), "s-ops");
    await waitFor(() => expect(within(screen.getByRole("tree", { name: "Steps of this run" })).getAllByRole("treeitem").length).toBe(12));
    expect((screen.getByLabelText("Agent") as HTMLSelectElement).value).toBe("operations");
  });
});
