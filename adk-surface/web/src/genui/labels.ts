/**
 * The page's own words for agent-drawn UI (spec 3.3 §4, §6.1 `genui`): the developer panel's,
 * where technical words are allowed, and a drawn form's about what the person typed into it. The
 * rest of the thread's words come from the engine (`generated/words.ts`).
 */
export const genuiLabels = {
  // A drawn form whose agent changed what the person had edited.
  changedAfterYou: (agent: string, had: string) => `${agent} changed this after you edited it. You had: ${had}`,
  tookOut: (agent: string, field: string, had: string) => `${agent} took out ${field} after you edited it. You had: ${had}`,
  putMineBack: "Put mine back",
  showWhole: "Show all of it",
  ticked: "ticked",
  notTicked: "not ticked",
  nothing: "nothing",
  heading: "Agent-drawn UI",
  route: "GET /api/surface/genui/capabilities",
  claim: "Claim",
  status: "Status",
  scope: "Scope",
  catalogs: "Catalogs this home renders",
  leftOut: "Left out:",
  refused: "Refused drawings (this session)",
  refusedCount: (count: number) => `${count} refused`,
  noRefused: "Nothing refused in this session.",
  openThread: "Open a thread to see what was refused in it.",
  disabled: "Agent-drawn UI is not enabled on this server.",
  cantLoad: "Couldn't load the capabilities.",
  retry: "Retry",
  explainer: "Technical reasons stay in this panel. The thread shows a plain notice.",
  statuses: {
    supported: "Supported",
    partial: "Partial",
    host_owned: "Host-owned",
    candidate: "Candidate",
    planned: "Planned",
    legacy: "Legacy",
  },
  scopes: {
    runtime: "Runtime",
    client: "Client",
    transport: "Transport",
    host: "Host",
    security: "Security",
  },
} as const;
