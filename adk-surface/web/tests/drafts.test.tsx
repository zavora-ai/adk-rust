// A drawn form's values (spec 3.3 §6.1 `genui`, §7.4 rule 5): the form shows and sends the
// values of the version on screen, one form's values never reach another, and what a person typed
// and hasn't sent is kept, or named where the agent changed the same field.
import { render, renderHook, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { describe, expect, it, vi } from "vitest";
import { App } from "../src/App";
import { CanvasPane, Thread } from "../src/components/Thread";
import { FixtureClient } from "../src/fixture/fixture";
import { AppsFixture, GenuiFixtureClient, formCard, invoiceForm, weatherApp } from "../src/fixture/genui";
import type { AppOpen, Command, CommandOutcome, DecisionCard, DrawnNode, DrawnSent, DrawnSurface, FeedEntry, FormsResponse } from "../src/generated/api";
import type { FeedMessage } from "../src/client";
import { AppFrame } from "../src/genui/AppFrame";
import { DrawnView } from "../src/genui/DrawnView";
import { FormDrafts } from "../src/genui/drafts";
import { useFormState } from "../src/genui/forms";
import { CanvasWindow } from "../src/screens/CanvasWindow";

const SESSION = "s-finance";

/**
 * The invoice form at `version` with `values` by data path, without the fields in `gone` and with
 * the fields in `labels` asking something else.
 */
function form(
  version: number,
  values: Record<string, unknown> = {},
  over: Partial<DrawnSurface> = {},
  gone: string[] = [],
  labels: Record<string, string | undefined> = {},
): DrawnSurface {
  const surface = invoiceForm(version, 10, version);
  const walk = (node: DrawnNode): DrawnNode => ({
    ...node,
    text: node.field && node.field.path in labels ? labels[node.field.path] : node.text,
    field: node.field && node.field.path in values ? { ...node.field, value: values[node.field.path] } : node.field,
    children: node.children?.filter((child) => !gone.includes(child.field?.path ?? "")).map(walk),
  });
  return { ...surface, root: surface.root && walk(surface.root), callId: `c-draw-${version}`, ...over };
}

/** The version of the invoice form that takes it away. */
const removed = (version: number) => form(version, {}, { deleted: true, root: undefined, actions: [], title: undefined });

const other = (version = 1) => form(version, { "/amount": 99, "/to": "ben@example.com" }, { surfaceId: "invoice-11", title: "Invoice INV-11" });

const entry = (seq: number, surface: DrawnSurface): FeedEntry => ({
  seq,
  at: "2026-11-20T10:02:00Z",
  atText: "10:02",
  items: [{ kind: "drawn", surface }],
});

const sentFrom = (surface: DrawnSurface, over: Partial<DrawnSent> = {}): DrawnSent => ({
  surfaceId: surface.surfaceId,
  version: surface.version,
  actionId: "send",
  tool: "send_invoice",
  callId: `adk-call-${surface.surfaceId}-${surface.version}`,
  via: "form",
  held: true,
  at: "2026-11-20T10:03:00Z",
  text: "Sent at 10:03",
  ...over,
});

const sending = () => vi.fn(async (_command: Command) => ({ type: "formSent" }) as CommandOutcome);

function pane(entries: FeedEntry[], pinned: string, send = sending(), open: DecisionCard[] = []): ReactElement {
  return (
    <FormDrafts>
      <CanvasPane
        entries={entries}
        pinned={pinned}
        open={open}
        client={new GenuiFixtureClient("form")}
        send={send}
        session={SESSION}
        onSettled={() => undefined}
        onClose={() => undefined}
      />
    </FormDrafts>
  );
}

/** The drawing at its latest version: earlier ones stay folded under it. */
const live = () => within(document.querySelector(".drawn-place > .drawn") as HTMLElement);
/** The latest version where an earlier one keeps its own place, for what was sent from it. */
const current = () => within([...document.querySelectorAll(".drawn-place > .drawn")].pop() as HTMLElement);
const amount = () => live().getByLabelText("Amount") as HTMLInputElement;
const to = () => live().getByLabelText("To") as HTMLInputElement;
const retype = async (input: HTMLInputElement, text: string) => {
  await userEvent.clear(input);
  await userEvent.type(input, text);
};
const pressSend = () => userEvent.click(screen.getByRole("button", { name: "Send" }));

describe("a drawn form in the canvas", () => {
  it("shows and sends the values of the version the agent changed it to", async () => {
    const send = sending();
    const { rerender } = render(pane([entry(1, form(1))], "invoice-10", send));
    expect(amount().value).toBe("4200");
    rerender(pane([entry(1, form(1)), entry(2, form(2, { "/amount": 5200 }))], "invoice-10", send));
    expect(amount().value).toBe("5200");
    expect(screen.queryByText("Not sent yet")).toBeNull();
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 2, values: { "/amount": 5200, "/to": "ana@example.com" } });
  });

  it("shows and sends each form's own values when another drawing is shown", async () => {
    const send = sending();
    const entries = [entry(1, form(1)), entry(2, other())];
    const { rerender } = render(pane(entries, "invoice-10", send));
    await retype(amount(), "7777");
    rerender(pane(entries, "invoice-11", send));
    expect(amount().value).toBe("99");
    expect(to().value).toBe("ben@example.com");
    expect(screen.queryByText("Not sent yet")).toBeNull();
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ surfaceId: "invoice-11", values: { "/amount": 99, "/to": "ben@example.com" } });
    // What was typed in the first form waits there.
    rerender(pane(entries, "invoice-10", send));
    expect(amount().value).toBe("7777");
    expect(screen.getByText("Not sent yet")).toBeTruthy();
  });

  it("keeps what was typed when the canvas closes and opens again", async () => {
    const Page = ({ shown }: { shown: boolean }) => (
      <FormDrafts>
        {shown && (
          <CanvasPane
            entries={[entry(1, form(1))]}
            pinned="invoice-10"
            open={[]}
            client={new GenuiFixtureClient("form")}
            send={sending()}
            session={SESSION}
            onSettled={() => undefined}
            onClose={() => undefined}
          />
        )}
      </FormDrafts>
    );
    const { rerender } = render(<Page shown />);
    await retype(to(), "cara@example.com");
    // The A2UI tab takes the form away too.
    await userEvent.click(screen.getByRole("tab", { name: "A2UI" }));
    await userEvent.click(screen.getByRole("tab", { name: "Drawing" }));
    expect(to().value).toBe("cara@example.com");
    rerender(<Page shown={false} />);
    rerender(<Page shown />);
    expect(to().value).toBe("cara@example.com");
    expect(amount().value).toBe("4200");
  });

  it("keeps what was typed in a field the agent left alone, and sends it with the new version", async () => {
    const send = sending();
    const { rerender } = render(pane([entry(1, form(1))], "invoice-10", send));
    await retype(to(), "cara@example.com");
    to().setSelectionRange(4, 4);
    const typing = to();
    rerender(pane([entry(1, form(1)), entry(2, form(2, { "/amount": 5200 }))], "invoice-10", send));
    expect(to().value).toBe("cara@example.com");
    expect(amount().value).toBe("5200");
    expect(screen.queryByText(/after you edited it/)).toBeNull();
    // The person goes on typing where they were.
    expect(document.activeElement).toBe(to());
    expect(to()).toBe(typing);
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 2, values: { "/to": "cara@example.com", "/amount": 5200 } });
  });

  it("says when the agent changed a field after the person edited it, and puts their text back", async () => {
    const send = sending();
    const { rerender } = render(pane([entry(1, form(1))], "invoice-10", send));
    await retype(amount(), "7777");
    rerender(pane([entry(1, form(1)), entry(2, form(2, { "/amount": 5200 }))], "invoice-10", send));
    expect(amount().value).toBe("5200");
    const notice = screen.getByText("Finance changed this after you edited it. You had: 7777");
    expect(notice.closest('[role="status"]')).toBeTruthy();
    // The field names the notice for a screen reader.
    expect(document.getElementById(amount().getAttribute("aria-describedby") ?? "")?.textContent).toContain("You had: 7777");
    await userEvent.click(screen.getByRole("button", { name: "Put mine back" }));
    expect(amount().value).toBe("7777");
    expect(screen.queryByText(/after you edited it/)).toBeNull();
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 2, values: { "/amount": 7777 } });
  });

  it("says when the agent took out a field the person edited", async () => {
    const send = sending();
    const { rerender } = render(pane([entry(1, form(1))], "invoice-10", send));
    await retype(amount(), "7777");
    rerender(pane([entry(1, form(1)), entry(2, form(2, {}, {}, ["/amount"]))], "invoice-10", send));
    expect(screen.queryByLabelText("Amount")).toBeNull();
    expect(screen.getByText("Finance took out Amount after you edited it. You had: 7777")).toBeTruthy();
    await pressSend();
    expect((send.mock.calls[0]?.[0] as Extract<Command, { type: "submitDrawn" }>).values).not.toHaveProperty("/amount");
  });

  it("gives back the whole of a long text the form can no longer take", async () => {
    const { rerender } = render(pane([entry(1, form(1))], "invoice-10"));
    const typed = `${"a line of the note, ".repeat(20)}and its end`;
    await userEvent.clear(to());
    await userEvent.click(to());
    await userEvent.paste(typed);
    const whole = () => screen.getByText("Show all of it").closest("details")?.lastElementChild?.textContent;
    // The field is gone.
    rerender(pane([entry(1, form(1)), entry(2, form(2, {}, {}, ["/to"]))], "invoice-10"));
    expect(screen.getByText(/^Finance took out To after you edited it. You had: a line/).textContent?.length).toBeLessThan(150);
    expect(whole()).toBe(typed);
    // The field takes something else.
    const dated = form(3, { "/to": "2026-12-01" });
    const field = dated.root?.children?.[0]?.children?.[0]?.field;
    if (field) field.input = "date";
    rerender(pane([entry(1, form(1)), entry(3, dated)], "invoice-10"));
    expect(to().value).toBe("2026-12-01");
    expect(screen.queryByRole("button", { name: "Put mine back" })).toBeNull();
    expect(whole()).toBe(typed);
    // A text the form can take back needs no copy.
    rerender(pane([entry(1, form(1)), entry(4, form(4, { "/to": "ben@example.com" }))], "invoice-10"));
    expect(screen.getByRole("button", { name: "Put mine back" })).toBeTruthy();
    expect(screen.queryByText("Show all of it")).toBeNull();
  });

  it("starts the next version of a sent form from the agent's values", async () => {
    const { rerender } = render(pane([entry(1, form(1))], "invoice-10"));
    await retype(amount(), "7777");
    await pressSend();
    const sent: FeedEntry = { seq: 2, at: "2026-11-20T10:03:00Z", atText: "10:03", items: [{ kind: "drawnSent", sent: sentFrom(form(1)) }] };
    rerender(pane([entry(1, form(1)), sent], "invoice-10"));
    expect(amount().value).toBe("7777");
    expect(amount().disabled).toBe(true);
    rerender(pane([entry(1, form(1)), sent, entry(3, form(2))], "invoice-10"));
    expect(amount().value).toBe("4200");
    expect(amount().disabled).toBe(false);
    expect(screen.queryByText(/after you edited it/)).toBeNull();
  });

  it("keeps what was typed when the send was refused and the agent changes the form", async () => {
    const { rerender } = render(pane([entry(1, form(1))], "invoice-10"));
    await retype(amount(), "7777");
    await pressSend();
    const refused: FeedEntry = {
      seq: 2,
      at: "2026-11-20T10:03:00Z",
      atText: "10:03",
      items: [{ kind: "drawnSent", sent: sentFrom(form(1), { held: false, text: "Finance can't use send_invoice here" }) }],
    };
    rerender(pane([entry(1, form(1)), refused], "invoice-10"));
    expect(amount().value).toBe("7777");
    rerender(pane([entry(1, form(1)), refused, entry(3, form(2))], "invoice-10"));
    expect(amount().value).toBe("7777");
  });

  it("carries no error, wait or problem of one form to the next", async () => {
    const entries = [entry(1, form(1)), entry(2, other())];
    const send = vi.fn(() => new Promise<CommandOutcome>(() => undefined));
    const { rerender } = render(pane(entries, "invoice-10", send));
    await retype(to(), "not an address");
    await pressSend();
    expect(screen.getByText("Enter an email address")).toBeTruthy();
    rerender(pane(entries, "invoice-11", send));
    expect(screen.queryByText("Enter an email address")).toBeNull();
    await pressSend();
    expect(send).toHaveBeenCalledOnce();
    expect(screen.getByRole("button", { name: "Sending…" })).toBeTruthy();
    // A send on its way holds its own form, and its own version of it, only.
    rerender(pane([...entries, entry(3, other(2))], "invoice-11", send));
    expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("shows one form's decision under that form only", () => {
    const sentOne: FeedEntry = {
      seq: 3,
      at: "2026-11-20T10:03:00Z",
      atText: "10:03",
      items: [{ kind: "drawnSent", sent: sentFrom(form(1), { decisionId: "apr_form" }) }],
    };
    const sentTwo: FeedEntry = {
      seq: 4,
      at: "2026-11-20T10:04:00Z",
      atText: "10:04",
      items: [{ kind: "drawnSent", sent: sentFrom(other()) }],
    };
    const entries = [entry(1, form(1)), entry(2, other()), sentOne, sentTwo];
    const { rerender } = render(pane(entries, "invoice-10", sending(), [formCard()]));
    expect(screen.getByRole("article", { name: "Send invoice INV-10 to ana@example.com" })).toBeTruthy();
    rerender(pane(entries, "invoice-11", sending(), [formCard()]));
    expect(screen.queryByRole("article", { name: "Send invoice INV-10 to ana@example.com" })).toBeNull();
    expect(amount().value).toBe("99");
  });
});

describe("a drawn form in the thread", () => {
  const page = (entries: FeedEntry[], send = sending()) => (
    <Thread entries={entries} open={[]} client={new GenuiFixtureClient("form")} send={send} onSettled={() => undefined} session={SESSION} />
  );

  it("keeps what the person is typing, and their place in it, when the agent changes the form", async () => {
    const send = sending();
    const { rerender } = render(page([entry(1, form(1))], send));
    await retype(to(), "cara@example.com");
    const typing = to();
    const said: FeedEntry = { seq: 2, at: "2026-11-20T10:03:00Z", atText: "10:03", items: [{ kind: "message", from: "agent", author: "Finance", text: "One moment." }] };
    rerender(page([entry(1, form(1)), said, entry(3, form(2, { "/amount": 5200 }))], send));
    expect(to()).toBe(typing);
    expect(document.activeElement).toBe(typing);
    expect(to().value).toBe("cara@example.com");
    expect(amount().value).toBe("5200");
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 2, values: { "/to": "cara@example.com", "/amount": 5200 } });
  });

  it("says when the agent changed the field the person edited", async () => {
    const { rerender } = render(page([entry(1, form(1))]));
    await retype(amount(), "7777");
    rerender(page([entry(1, form(1)), entry(2, form(2, { "/amount": 5200 }))]));
    expect(amount().value).toBe("5200");
    expect(screen.getByText("Finance changed this after you edited it. You had: 7777")).toBeTruthy();
  });

  it("never answers another question with what was typed for the one before it", async () => {
    const send = sending();
    const asked = form(1, { "/amount": "" }, { title: "How much do I owe you?" });
    const refund = form(2, { "/amount": "" }, { title: "Refund to send to Ben" }, [], { "/amount": "Refund" });
    const { rerender } = render(page([entry(1, asked)], send));
    await userEvent.type(amount(), "7777");
    rerender(page([entry(1, asked), entry(2, refund)], send));
    const field = () => live().getByLabelText("Refund") as HTMLInputElement;
    expect(field().value).toBe("");
    expect(screen.getByText("Finance changed this after you edited it. You had: 7777")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Put mine back" })).toBeTruthy();
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 2, values: { "/amount": null } });
  });

  it("puts what was typed under the new question only when the person says so", async () => {
    const send = sending();
    const relabelled = form(2, {}, {}, [], { "/amount": "Amount in euros" });
    const { rerender } = render(page([entry(1, form(1))], send));
    await retype(amount(), "7777");
    rerender(page([entry(1, form(1)), entry(2, relabelled)], send));
    const field = () => live().getByLabelText("Amount in euros") as HTMLInputElement;
    expect(field().value).toBe("4200");
    await userEvent.click(screen.getByRole("button", { name: "Put mine back" }));
    expect(field().value).toBe("7777");
    expect(screen.queryByText(/after you edited it/)).toBeNull();
    // It is that question's answer from then on.
    rerender(page([entry(1, form(1)), entry(2, relabelled), entry(3, form(3, {}, {}, [], { "/amount": "Amount in euros" }))], send));
    expect(field().value).toBe("7777");
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 3, values: { "/amount": 7777 } });
  });

  it("never ticks another box", async () => {
    const send = sending();
    const { rerender } = render(page([entry(1, form(1))], send));
    await userEvent.click(live().getByLabelText("Send a copy to me"));
    rerender(page([entry(1, form(1)), entry(2, form(2, {}, {}, [], { "/copy": "Delete the invoice" }))], send));
    expect((live().getByLabelText("Delete the invoice") as HTMLInputElement).checked).toBe(false);
    expect(screen.getByText("Finance changed this after you edited it. You had: ticked")).toBeTruthy();
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ values: { "/copy": false } });
  });

  it("tells one question from another by the title when the field has no label", async () => {
    const unnamed = (version: number, title: string) => form(version, { "/amount": "" }, { title }, [], { "/amount": undefined });
    const field = () => document.querySelector('.drawn-place > .drawn input[inputmode="decimal"]') as HTMLInputElement;
    const { rerender } = render(page([entry(1, unnamed(1, "How much do I owe you?"))]));
    await userEvent.type(field(), "7777");
    rerender(page([entry(1, unnamed(1, "How much do I owe you?")), entry(2, unnamed(2, "How much do I owe you?"))]));
    expect(field().value).toBe("7777");
    rerender(page([entry(1, unnamed(1, "How much do I owe you?")), entry(3, unnamed(3, "Refund to send to Ben"))]));
    expect(field().value).toBe("");
    expect(screen.getByText("Finance changed this after you edited it. You had: 7777")).toBeTruthy();
  });

  it.each(["the thread", "the canvas"])("keeps nothing typed in a form the agent took away, in %s", async (where) => {
    const send = sending();
    const at = (...entries: FeedEntry[]) =>
      where === "the canvas" ? pane(entries, "invoice-10", send) : <FormDrafts>{page(entries, send)}</FormDrafts>;
    const { rerender } = render(at(entry(1, form(1))));
    await retype(amount(), "7777");
    rerender(at(entry(1, form(1)), entry(2, removed(2))));
    expect(screen.queryByLabelText("Amount")).toBeNull();
    const again = [entry(1, form(1)), entry(2, removed(2)), entry(3, form(3))];
    rerender(at(...again));
    expect(amount().value).toBe("4200");
    expect(screen.queryByText(/after you edited it/)).toBeNull();
    expect(screen.queryByText("Not sent yet")).toBeNull();
    // What is typed in the new one stays with it.
    await retype(to(), "cara@example.com");
    rerender(at(...again, entry(4, form(4, { "/amount": 5200 }))));
    expect(to().value).toBe("cara@example.com");
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 4, values: { "/amount": 5200, "/to": "cara@example.com" } });
  });

  it("keeps nothing typed when the removal and the next drawing arrive together", async () => {
    const at = (...entries: FeedEntry[]) => page(entries);
    const { rerender } = render(at(entry(1, form(1))));
    await retype(amount(), "7777");
    rerender(at(entry(1, form(1)), entry(2, removed(2)), entry(3, form(3))));
    expect(amount().value).toBe("4200");
    expect(screen.queryByText("Not sent yet")).toBeNull();
  });

  it("shows a refused send's text at once in the version that came meanwhile", async () => {
    const home = (entries: FeedEntry[]) => <FormDrafts>{page(entries)}</FormDrafts>;
    const versions = [entry(1, form(1)), entry(2, form(2))];
    const refused: FeedEntry = {
      seq: 3,
      at: "2026-11-20T10:03:00Z",
      atText: "10:03",
      items: [{ kind: "drawnSent", sent: sentFrom(form(1), { held: false, text: "Finance can't use send_invoice here" }) }],
    };
    const { rerender } = render(home([entry(1, form(1))]));
    await retype(amount(), "7777");
    await pressSend();
    rerender(home(versions));
    expect(current().getByLabelText<HTMLInputElement>("Amount").value).toBe("4200");
    rerender(home([...versions, refused]));
    expect(current().getByLabelText<HTMLInputElement>("Amount").value).toBe("7777");
    expect(current().getByText("Not sent yet")).toBeTruthy();
    await userEvent.type(current().getByLabelText("To"), "x");
    expect(current().getByLabelText<HTMLInputElement>("Amount").value).toBe("7777");
  });

  it("gives a refused send's text back when the person went on typing before the refusal", async () => {
    const home = (entries: FeedEntry[]) => <FormDrafts>{page(entries)}</FormDrafts>;
    const versions = [entry(1, form(1)), entry(2, form(2))];
    const refused: FeedEntry = {
      seq: 3,
      at: "2026-11-20T10:03:00Z",
      atText: "10:03",
      items: [{ kind: "drawnSent", sent: sentFrom(form(1), { held: false, text: "Finance can't use send_invoice here" }) }],
    };
    const { rerender } = render(home([entry(1, form(1))]));
    await retype(amount(), "7777");
    await pressSend();
    rerender(home(versions));
    await retype(to(), "cara@example.com");
    rerender(home([...versions, refused]));
    expect(current().getByLabelText<HTMLInputElement>("Amount").value).toBe("7777");
    expect(current().getByLabelText<HTMLInputElement>("To").value).toBe("cara@example.com");
  });

  it("shows an earlier version with the values it was drawn with", async () => {
    const { container, rerender } = render(page([entry(1, form(1))]));
    await retype(amount(), "7777");
    rerender(page([entry(1, form(1)), entry(2, form(2))]));
    const earlier = container.querySelector(".drawn-earlier") as HTMLElement;
    expect((within(earlier).getByLabelText("Amount") as HTMLInputElement).value).toBe("4200");
  });
});

/** A home whose session's feed says what `push` gives it. */
class LiveClient extends GenuiFixtureClient {
  private waiting?: (message: FeedMessage) => void;
  private readonly queue: FeedMessage[] = [];

  constructor() {
    super("form");
  }

  push(next: FeedEntry): void {
    const message: FeedMessage = { type: "entry", entry: next };
    if (this.waiting) this.waiting(message);
    else this.queue.push(message);
    this.waiting = undefined;
  }

  override async *feed(session: string, after: number | undefined, signal: AbortSignal): AsyncIterable<FeedMessage> {
    if (session !== SESSION) {
      yield* super.feed(session, after, signal);
      return;
    }
    while (!signal.aborted) {
      yield this.queue.shift() ?? (await new Promise<FeedMessage>((resolve) => (this.waiting = resolve)));
    }
  }
}

describe("a drawn form elsewhere", () => {
  it("follows the version on screen in its own window", async () => {
    const client = new LiveClient();
    const send = sending();
    client.push(entry(1, form(1)));
    render(
      <FormDrafts>
        <CanvasWindow client={client} send={send} location={{ search: `?session=${SESSION}&surface=invoice-10` }} />
      </FormDrafts>,
    );
    await waitFor(() => expect(amount().value).toBe("4200"));
    await retype(to(), "cara@example.com");
    client.push(entry(2, form(2, { "/amount": 5200 })));
    await waitFor(() => expect(amount().value).toBe("5200"));
    expect(to().value).toBe("cara@example.com");
    await pressSend();
    expect(send.mock.calls[0]?.[0]).toMatchObject({ version: 2, values: { "/to": "cara@example.com", "/amount": 5200 } });
  });

  it("keeps what was typed between the thread and the canvas, and across the home's sections", async () => {
    render(<App client={new GenuiFixtureClient("form")} initialSection="threads" />);
    await retype((await screen.findByLabelText("To")) as HTMLInputElement, "cara@example.com");
    await userEvent.click(screen.getByRole("button", { name: "Show beside" }));
    const canvas = await screen.findByRole("complementary", { name: "Canvas" });
    expect((within(canvas).getByLabelText("To") as HTMLInputElement).value).toBe("cara@example.com");
    const sections = screen.getByRole("navigation", { name: "Sections" });
    await userEvent.click(within(sections).getByRole("link", { name: "Today" }));
    await waitFor(() => expect(screen.queryByLabelText("To")).toBeNull());
    await userEvent.click(within(sections).getByRole("link", { name: "Threads" }));
    expect(((await screen.findByLabelText("To")) as HTMLInputElement).value).toBe("cara@example.com");
  });

  it("belongs to its session: the same surface id elsewhere starts from its own values", async () => {
    const at = (session: string) => (
      <FormDrafts>
        <CanvasPane
          entries={[entry(1, form(1))]}
          pinned="invoice-10"
          open={[]}
          client={new GenuiFixtureClient("form")}
          send={sending()}
          session={session}
          onSettled={() => undefined}
          onClose={() => undefined}
        />
      </FormDrafts>
    );
    const { rerender } = render(at(SESSION));
    await retype(amount(), "7777");
    rerender(at("s-other"));
    expect(amount().value).toBe("4200");
    rerender(at(SESSION));
    expect(amount().value).toBe("7777");
  });

  it("is each surface's own in a host that draws one after another in the same place", async () => {
    const { rerender } = render(<DrawnView surface={form(1)} onSend={async () => undefined} />);
    await retype(amount(), "7777");
    rerender(<DrawnView surface={other()} onSend={async () => undefined} />);
    expect(amount().value).toBe("99");
  });
});

describe("a sent form's state", () => {
  it("is never another form's while its own is read", async () => {
    const client = new FixtureClient();
    const forms: FormsResponse = {
      sessionId: SESSION,
      forms: [{ surfaceId: "invoice-10", version: 1, status: "done", text: "Sent · done at 10:04", locked: true }],
    };
    client.get = (async () => forms) as typeof client.get;
    const { result, rerender } = renderHook(({ sent }) => useFormState(client, SESSION, sent, undefined, false), {
      initialProps: { sent: sentFrom(form(1)) },
    });
    await waitFor(() => expect(result.current?.text).toBe("Sent · done at 10:04"));
    rerender({ sent: sentFrom(other()) });
    expect(result.current).toMatchObject({ surfaceId: "invoice-11", status: "waiting", text: "Sent at 10:03" });
    // The same version sent again is another send.
    rerender({ sent: sentFrom(form(1), { callId: "adk-call-again" }) });
    expect(result.current).toMatchObject({ surfaceId: "invoice-10", status: "waiting" });
  });
});

describe("an app in the place of another", () => {
  it("is never framed under the next app's name", async () => {
    const seam = new AppsFixture();
    const first = weatherApp();
    const { container, rerender } = render(<AppFrame app={first} seam={seam} session={SESSION} />);
    await waitFor(() => expect(container.querySelector("iframe")).toBeTruthy());
    seam.open = () => new Promise<AppOpen | undefined>(() => undefined);
    rerender(<AppFrame app={{ ...first, callId: "c-next", appName: "Maps", headerText: "App from Maps · it can't approve anything" }} seam={seam} session={SESSION} />);
    expect(screen.getByText("App from Maps · it can't approve anything")).toBeTruthy();
    expect(container.querySelector("iframe")).toBeNull();
  });
});
