/**
 * What a person typed into drawn forms and hasn't sent (spec 3.3 §6.1 `genui`), kept apart from
 * the values the agent drew: a form shows the values of the version on screen, and an edit counts
 * only while the field still asks the same and the value it replaced is still the agent's.
 */
import { createContext, useContext, useMemo, useRef, useSyncExternalStore } from "react";
import type { ReactNode } from "react";
import type { DrawnField, DrawnNode, DrawnSurface } from "../generated/api";
import type { Values } from "./bindings";
import { genuiLabels } from "./labels";
import { fieldsOf, initialValues } from "./store";

/** One field a person changed. */
interface Edit {
  value: unknown;
  /** The agent's value it replaced: another value in a later version is the agent's change. */
  base: unknown;
  /** What the field asked: the same path asking something else is another field. */
  asked: string;
  /** The version it was made in: one that takes the drawing away takes the edit too. */
  at: number;
  /** The field as it was edited; absent for a path no field has. */
  field?: { label: string; input: DrawnField["input"]; options: DrawnField["options"] };
  /** The version it was sent from: later versions start from the agent's values. */
  sent?: number;
}

type Edits = Record<string, Edit>;

/** The edits of a form nobody edited: one object, so a card that reads it isn't drawn again. */
const NONE: Edits = {};

/** Unsent edits by form, for as long as the page is open. */
class Drafts {
  private readonly forms = new Map<string, Edits>();
  private readonly cards = new Set<() => void>();

  of(form: string): Edits {
    return this.forms.get(form) ?? NONE;
  }

  put(form: string, edits: Edits): void {
    if (Object.keys(edits).length > 0) this.forms.set(form, edits);
    else this.forms.delete(form);
    for (const redraw of [...this.cards]) redraw();
  }

  /** Calls `redraw` at each change: more than one card can show a form's edits. */
  readonly watch = (redraw: () => void) => {
    this.cards.add(redraw);
    return () => void this.cards.delete(redraw);
  };
}

const DraftsContext = createContext<Drafts | undefined>(undefined);

/**
 * Keeps what a person typed into the drawn forms under it when a form leaves the page and comes
 * back: beside its thread, in another section, behind another drawing. Without it a form keeps
 * its edits only while it stays on the page.
 */
export function FormDrafts({ children }: { children: ReactNode }) {
  const drafts = useMemo(() => new Drafts(), []);
  return <DraftsContext.Provider value={drafts}>{children}</DraftsContext.Provider>;
}

/** An edit the version on screen does not show, because the agent changed the same field. */
export interface Overtaken {
  path: string;
  /** The field's label, as it was edited. */
  label: string;
  /** What the person had, in words: the start of a long text. */
  had: string;
  /** All of it, when `had` is only its start. */
  whole?: string;
  /** Whether the field is still in the form and can take it back. */
  fits: boolean;
}

export interface Draft {
  /** The version's values with the person's unsent edits of them. */
  values: Values;
  /** The person changed something that isn't sent. */
  touched: boolean;
  /** Edits the agent's own change took the place of. */
  overtaken: Overtaken[];
  change: (path: string, value: unknown) => void;
  /** Puts an overtaken edit back over the agent's value. */
  putBack: (path: string) => void;
  /** Marks the edits on screen as being sent; the answer says whether they were. */
  sending: () => { sent: () => void };
  /** The send of `version` was refused: its edits are unsent again. */
  refused: (version: number) => void;
}

/**
 * The draft of the form `key` at the version `surface` carries. Edits made before `removedAt`,
 * the version that last took the drawing away, are not carried into the drawing after it.
 */
export function useDraft(key: string, surface: DrawnSurface, readOnly: boolean, removedAt = 0): Draft {
  const shared = useContext(DraftsContext);
  const own = useRef<Drafts>();
  const drafts = shared ?? (own.current ??= new Drafts());
  const read = () => (readOnly ? NONE : drafts.of(key));
  const all = useSyncExternalStore(drafts.watch, read, read);
  const version = surface.version;
  const start = initialValues(surface.root);
  const fields = new Map(fieldsOf(surface.root).map((node) => [(node.field as DrawnField).path, node]));
  const kept = (edits: Edits) => pick(edits, (edit) => edit.at > removedAt);
  const edits = current(kept(all), version);

  const values = { ...start };
  const overtaken: Overtaken[] = [];
  for (const [path, edit] of Object.entries(edits)) {
    const node = fields.get(path);
    const fits = holds(node, edit);
    const asksTheSame = !node || asked(surface, node) === edit.asked;
    if (fits && asksTheSame && same(start[path], edit.base)) values[path] = edit.value;
    else if (!fits || !same(start[path], edit.value)) {
      overtaken.push({ path, label: edit.field?.label || path, ...words(edit), fits });
    }
  }

  const put = (next: Edits) => drafts.put(key, next);
  const edit = (path: string, value: unknown): Edit => {
    const node = fields.get(path);
    return { value, base: start[path], asked: asked(surface, node), at: version, field: described(node) };
  };
  return {
    values,
    touched: Object.keys(edits).length > 0,
    overtaken,
    // What was sent from an earlier version stays too: a refusal can still make it unsent.
    change: (path, value) => put({ ...kept(drafts.of(key)), [path]: edit(path, value) }),
    putBack: (path) => {
      const now = kept(drafts.of(key));
      if (now[path]) put({ ...now, [path]: edit(path, now[path].value) });
    },
    sending: () => {
      const going = Object.values(edits);
      return {
        // An edit made while the send was on its way is a later one, and stays unsent.
        sent: () =>
          put(mapEdits(current(drafts.of(key), version), (one) => (going.includes(one) ? { ...one, sent: version } : one))),
      };
    },
    refused: (from) => {
      const now = drafts.of(key);
      if (Object.values(now).some((one) => one.sent === from)) {
        put(mapEdits(now, (one) => (one.sent === from ? { ...one, sent: undefined } : one)));
      }
    },
  };
}

/** The edits that count at `version`: unsent, or sent from this very version. */
function current(edits: Edits, version: number): Edits {
  return pick(edits, (edit) => edit.sent === undefined || edit.sent === version);
}

function pick(edits: Edits, keep: (edit: Edit) => boolean): Edits {
  return Object.fromEntries(Object.entries(edits).filter(([, edit]) => keep(edit)));
}

function mapEdits(edits: Edits, change: (edit: Edit) => Edit): Edits {
  return Object.fromEntries(Object.entries(edits).map(([path, edit]) => [path, change(edit)]));
}

/** What a field asks for, as the person reads it: its label, or the drawing's title without one. */
function asked(surface: DrawnSurface, node: DrawnNode | undefined): string {
  return node?.text || node?.accessibility?.label || surface.title || "";
}

function described(node: DrawnNode | undefined): Edit["field"] {
  return node?.field ? { label: node.text ?? "", input: node.field.input, options: node.field.options } : undefined;
}

/** Whether the version's field at the edit's path can still hold what the person entered. */
function holds(node: DrawnNode | undefined, edit: Edit): boolean {
  const field = node?.field;
  if (!field) return !edit.field;
  if (edit.field && edit.field.input !== field.input) return false;
  if (field.input === "choice" || field.input === "choices") {
    const offered = (field.options ?? []).map((option) => option.value);
    return Array.isArray(edit.value) && edit.value.every((value) => offered.includes(value as string));
  }
  if (field.input === "slider" && typeof edit.value === "number") {
    return edit.value >= Number(field.min ?? 0) && edit.value <= Number(field.max ?? 100);
  }
  return true;
}

/** Whether two values of a field are one value: `null`, `undefined` and "" are all "nothing". */
function same(a: unknown, b: unknown): boolean {
  if (typeof a === "boolean" || typeof b === "boolean") return (a === true) === (b === true);
  if (Array.isArray(a) || Array.isArray(b)) {
    const [left, right] = [a, b].map((value) => (Array.isArray(value) ? value : value == null ? [] : [value]));
    return left.length === right.length && left.every((value) => right.includes(value));
  }
  return String(a ?? "") === String(b ?? "");
}

/** The most of a typed text a notice repeats. */
const TOLD = 80;

/** What the person entered, as the form would name it. */
function words({ value, field }: Edit): { had: string; whole?: string } {
  if (field?.input === "checkbox") return { had: value === true ? genuiLabels.ticked : genuiLabels.notTicked };
  const said = Array.isArray(value)
    ? value.map((one) => (field?.options ?? []).find((option) => option.value === one)?.label ?? String(one)).join(", ")
    : String(value ?? "");
  const text = said.trim();
  if (!text) return { had: genuiLabels.nothing };
  return text.length > TOLD ? { had: `${text.slice(0, TOLD).trimEnd()}…`, whole: said } : { had: text };
}
