import { Fragment, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { DrawnActionView, DrawnField, DrawnNode, DrawnSurface, FormState } from "../generated/api";
import { EARLIER_VERSIONS, FORM_CHANGED_SEND_AGAIN, NOT_SENT_YET, SENDING } from "../generated/words";
import { ApiError } from "../client";
import { Avatar } from "../components/Avatar";
import { visible } from "../safe";
import type { Values } from "./bindings";
import { firstFailure } from "./bindings";
import { ChartView } from "./ChartView";
import { DepthView } from "./DepthView";
import type { Overtaken } from "./drafts";
import { useDraft } from "./drafts";
import { genuiLabels } from "./labels";
import { SceneFrame } from "./scene/SceneFrame";
import { fieldsOf } from "./store";
import "./genui.css";

/** How many rows of a drawn table show before "Show all". */
export const SHOWN_ROWS = 10;

/** What sending a form asks of the page: the action and the values, by data path. */
export type SendForm = (actionId: string, values: Values) => Promise<void>;

/**
 * What a host renderer of an extension component gets (spec 3.3 §6.1 `genui`, extension
 * catalogs): the node, the component's properties as the server resolved and checked them, the
 * nodes its slots hold, and a way to draw one as the home does. It gets no way to send or to
 * change a value: an extension component only shows, and the fields and buttons it holds are
 * drawn by the home's own code through `renderChild`.
 */
export interface ExtensionRendererProps {
  /** The extension component's node; its one child is what the home shows for it. */
  node: DrawnNode;
  /** Its properties, resolved and checked on the server. Draw from these and nothing else. */
  props: Record<string, unknown>;
  /** The nodes its slots hold, in slot order. */
  children: DrawnNode[];
  /** Draws a held node as the home draws it, its fields and buttons included. */
  renderChild: (node: DrawnNode) => ReactNode;
}

/** A host's renderer of one extension component. */
export type ExtensionRenderer = (props: ExtensionRendererProps) => ReactNode;

/** Host renderers by catalog id, then component type. */
export type ExtensionRenderers = Record<string, Record<string, ExtensionRenderer>>;

/**
 * Something an agent drew (spec 3.3 §6.1 `genui`, §7.4 rule 5): a form, card, table or screen
 * on the normal card background — `--card` and `--border`, never a decision's colours, no
 * status pills — under "Drawn by Finance · 10:02". Every string arrives resolved by the server
 * and is drawn as text; the page binds only the values the person types. A form's button
 * carries the engine's line "Sending runs send_invoice and asks you first"; what happened
 * once it was sent comes from `state`, the decision and the call's result, never from the
 * click.
 *
 * A form shows and sends the values of the version it is given. What the person typed and hasn't
 * sent stays over them, and where the agent changed the same field, or what it asks, the form says
 * so and offers the person's text back; `FormDrafts` keeps it when the form leaves the page.
 */
export function DrawnView({
  surface,
  draftKey = surface.surfaceId,
  superseded = false,
  earlier,
  changed = false,
  removedAt,
  state,
  onSend,
  below,
  sent,
  renderers,
}: {
  surface: DrawnSurface;
  /**
   * What sets this form's unsent text apart from every other form's: the surface id when absent,
   * which is one form's only within a session.
   */
  draftKey?: string;
  /** A newer version replaces this one: it is drawn collapsed under "Earlier version · 10:02". */
  superseded?: boolean;
  /** Earlier versions of the surface shown under it as one folded control, oldest first. */
  earlier?: DrawnSurface[];
  /** An earlier version is in the thread: "Finance changed this form at 10:05" goes above it. */
  changed?: boolean;
  /**
   * The version that last took the surface away, when it was drawn again since: nothing typed
   * before it is carried into this drawing.
   */
  removedAt?: number;
  /** The form's state once sent. */
  state?: FormState;
  /** Sends the form; absent where it cannot be sent from here. */
  onSend?: SendForm;
  /** What follows the form: the decision its Send asked for. */
  below?: ReactNode;
  /** The call its Send asked for, as the decision shows it: the values the person sent. */
  sent?: { actionId: string; args: Record<string, unknown> };
  /**
   * A host's renderers of extension components; a component without one is drawn as the home
   * draws it. The web home sets none.
   */
  renderers?: ExtensionRenderers;
}) {
  if (surface.deleted) {
    return <p className="drawn-changed">{visible(surface.changedText)}</p>;
  }
  if (superseded) {
    return (
      <details className="drawn-earlier">
        <summary>{visible(surface.earlierText)}</summary>
        <DrawnCard key={draftKey} surface={surface} draftKey={draftKey} state={state} renderers={renderers} readOnly />
      </details>
    );
  }
  return (
    <div className="drawn-place">
      {changed && <p className="drawn-changed">{visible(surface.changedText)}</p>}
      <DrawnCard
        key={draftKey}
        surface={surface}
        draftKey={draftKey}
        removedAt={removedAt}
        state={state}
        onSend={onSend}
        sent={sent}
        renderers={renderers}
      />
      {earlier && earlier.length > 0 && (
        <details className="drawn-earlier">
          <summary>
            {earlier.length === 1 ? visible(earlier[0].earlierText) : `${EARLIER_VERSIONS} · ${earlier.length}`}
          </summary>
          {[...earlier].reverse().map((version) => (
            <div key={version.version} className="drawn-earlier-one">
              {earlier.length > 1 && <p className="drawn-changed">{visible(version.earlierText)}</p>}
              <DrawnCard surface={version} draftKey={draftKey} renderers={renderers} readOnly />
            </div>
          ))}
        </details>
      )}
      {below}
    </div>
  );
}

/** Folds case, spaces and punctuation, so "Release 2026.11" and "release 2026.11" match. */
const folded = (text: string) => text.toLowerCase().replace(/[\s\p{P}]+/gu, " ").trim();

/**
 * Whether the drawing's first words already say `title`: its first leaf, following first
 * children, is text with the same words. The title is then shown once, by the drawing.
 */
export function opensWith(root: DrawnNode | null | undefined, title: string): boolean {
  let node = root ?? undefined;
  for (let depth = 0; node && depth < 8; depth += 1) {
    if (node.text && (node.component === "Text" || (node.children?.length ?? 0) === 0)) {
      return folded(node.text) === folded(title);
    }
    node = node.children?.[0];
  }
  return false;
}

function DrawnCard({
  surface,
  draftKey,
  removedAt,
  state,
  onSend,
  sent,
  renderers,
  readOnly = false,
}: {
  surface: DrawnSurface;
  draftKey: string;
  removedAt?: number;
  state?: FormState;
  onSend?: SendForm;
  sent?: { actionId: string; args: Record<string, unknown> };
  renderers?: ExtensionRenderers;
  readOnly?: boolean;
}) {
  const draft = useDraft(draftKey, surface, readOnly, removedAt);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [sending, setSending] = useState(false);
  const [problem, setProblem] = useState<string>();
  // What was wrong with one version, and the wait for its send, end with that version.
  const [version, setVersion] = useState(surface.version);
  const onScreen = useRef(surface.version);
  onScreen.current = surface.version;
  if (version !== surface.version) {
    setVersion(surface.version);
    setErrors({});
    setSending(false);
  }
  const latest = useRef(state);
  latest.current = state;
  const refused = state?.status === "refused";
  // The server's word on the send ends the wait, whatever it says.
  useEffect(() => {
    if (state) setSending(false);
    if (state && refused) draft.refused(state.version);
  }, [state]); // eslint-disable-line react-hooks/exhaustive-deps
  const locked = readOnly || !!state?.locked;
  const actions = surface.actions ?? [];
  // A form sent shows what was sent, read back from its call.
  const values = locked && sent ? sentValues(surface, sent, draft.values) : draft.values;

  const change = (path: string, value: unknown) => {
    draft.change(path, value);
    setProblem(undefined);
    setErrors((all) => {
      if (!(path in all)) return all;
      const { [path]: _gone, ...rest } = all;
      return rest;
    });
  };

  const send = async (action: string) => {
    if (!onSend || locked || sending) return;
    const found: Record<string, string> = {};
    const typed: Values = {};
    for (const node of fieldsOf(surface.root)) {
      const field = node.field as DrawnField;
      const { value, problem: wrong } = typedValue(field, values[field.path]);
      if (wrong) found[field.path] = wrong;
      typed[field.path] = value;
    }
    for (const node of fieldsOf(surface.root)) {
      const field = node.field as DrawnField;
      const failure = firstFailure(field.checks ?? [], typed);
      if (failure && !found[field.path]) found[field.path] = failure;
    }
    setErrors(found);
    if (Object.keys(found).length > 0) return;
    setSending(true);
    setProblem(undefined);
    const going = draft.sending();
    const before = latest.current;
    try {
      await onSend(action, typed);
      // The thread may have said it was refused before this send returned.
      if (latest.current === before || latest.current?.status !== "refused") going.sent();
    } catch (error) {
      if (onScreen.current === surface.version) setSending(false);
      setProblem(
        error instanceof ApiError && error.code === "surface.drawn_changed"
          ? FORM_CHANGED_SEND_AGAIN
          : error instanceof Error
            ? error.message
            : String(error),
      );
    }
  };

  const failing = Object.keys(errors).length > 0;
  const inline = refused ? state?.text : draft.touched && !sending && !failing && !problem ? NOT_SENT_YET : undefined;
  const overtaken = locked ? [] : draft.overtaken;
  const inForm = new Set(fieldsOf(surface.root).map((node) => node.field?.path));
  const context: RenderContext = {
    values,
    errors,
    locked,
    sending,
    change,
    send,
    surface,
    draftKey,
    overtaken: new Map(overtaken.map((edit) => [edit.path, edit])),
    putBack: draft.putBack,
    inline,
    renderers,
  };
  return (
    <section className="drawn" aria-label={surface.title ?? surface.drawnText}>
      <Announce surface={surface} />
      <header className="drawn-by">
        <Avatar agent={surface.agent} size="sm" />
        <span>{visible(surface.drawnText)}</span>
      </header>
      {surface.title && !opensWith(surface.root, surface.title) && (
        <h3 className="drawn-title">{visible(surface.title)}</h3>
      )}
      {surface.root && <div className="drawn-body">{render(surface.root, context, true)}</div>}
      {overtaken
        .filter((edit) => !inForm.has(edit.path))
        .map((edit) => (
          <Fragment key={edit.path}>
            <p className="drawn-overtaken" role="status">
              {visible(genuiLabels.tookOut(surface.agent.displayName, edit.label, edit.had))}
            </p>
            <Whole edit={edit} />
          </Fragment>
        ))}
      {state && !refused ? (
        <p className="drawn-status" role="status">
          {visible(state.text)}
        </p>
      ) : (
        !locked &&
        actions.length > 0 && (
          <div className="drawn-foot">
            {problem && (
              <p className="drawn-problem" role="alert">
                {visible(problem)}
              </p>
            )}
            {actions.map((action) => (
              <Note key={action.id} action={action} />
            ))}
          </div>
        )
      )}
    </section>
  );
}

/** `typed` with each field the sent action bound replaced by the value the call carries. */
function sentValues(
  surface: DrawnSurface,
  sent: { actionId: string; args: Record<string, unknown> },
  typed: Values,
): Values {
  const action = (surface.actions ?? []).find((known) => known.id === sent.actionId);
  const values = { ...typed };
  for (const arg of action?.args ?? []) {
    if (arg.path && arg.name in sent.args) values[arg.path] = sent.args[arg.name];
  }
  return values;
}

/** "Sending runs `send_invoice` and asks you first", with the tool in mono. */
function Note({ action }: { action: DrawnActionView }) {
  const [before, ...rest] = action.note.split(action.tool);
  return (
    <p className="drawn-note">
      {visible(before)}
      {rest.length > 0 && <code>{visible(action.tool)}</code>}
      {visible(rest.join(action.tool))}
    </p>
  );
}

/** A value as the server takes it, or what is wrong with it. */
function typedValue(field: DrawnField, value: unknown): { value: unknown; problem?: string } {
  switch (field.input) {
    case "number":
    case "slider": {
      if (value === "" || value === undefined || value === null) return { value: null };
      const number = typeof value === "number" ? value : Number(String(value).trim());
      return Number.isNaN(number) ? { value, problem: "Enter a number" } : { value: number };
    }
    case "checkbox":
      return { value: value === true };
    case "choice":
    case "choices":
      return { value: Array.isArray(value) ? value : value ? [value] : [] };
    default:
      return { value: typeof value === "string" ? value : value == null ? "" : String(value) };
  }
}

interface RenderContext {
  values: Values;
  errors: Record<string, string>;
  locked: boolean;
  sending: boolean;
  change: (path: string, value: unknown) => void;
  send: (action: string) => void;
  surface: DrawnSurface;
  draftKey: string;
  /** The person's edits the agent changed the field of, by data path. */
  overtaken: Map<string, Overtaken>;
  putBack: (path: string) => void;
  /** Beside the buttons: "Not sent yet", or why the agent cannot use the tool. */
  inline?: string;
  /** A host's renderers of extension components. */
  renderers?: ExtensionRenderers;
}

/** The whole of a long text the form can no longer take back, for the person to copy. */
function Whole({ edit }: { edit: Overtaken }) {
  if (edit.fits || !edit.whole) return null;
  return (
    <details className="drawn-whole">
      <summary>{genuiLabels.showWhole}</summary>
      <p>{visible(edit.whole)}</p>
    </details>
  );
}

/** Numbers, dates and codes such as `[CLIENT]` read in mono (spec 3.3 §9). */
function codeLike(text: string | null | undefined): boolean {
  return !!text && /^[\d\s.,:/+\-[\]A-Z_]+$/.test(text) && /[\d[A-Z]/.test(text);
}

function textOf(node: DrawnNode): string {
  return visible(node.text ?? "");
}

/** A Column of a caption Row then a List of Rows: a table. */
function asTable(nodes: DrawnNode[], at: number): { header: DrawnNode; list: DrawnNode } | undefined {
  const header = nodes[at];
  const list = nodes[at + 1];
  const captions = (node: DrawnNode) =>
    node.component === "Row" &&
    (node.children ?? []).length > 0 &&
    (node.children ?? []).every((child) => child.component === "Text" && child.variant === "caption");
  if (!header || !list || !captions(header) || list.component !== "List") return undefined;
  const rows = list.children ?? [];
  return rows.every((row) => row.component === "Row") ? { header, list } : undefined;
}

/** The node keyed `key` in `nodes` or below them. */
function byKey(nodes: DrawnNode[], key: string): DrawnNode | undefined {
  for (const node of nodes) {
    if (node.key === key) return node;
    const found = byKey(node.children ?? [], key);
    if (found) return found;
  }
  return undefined;
}

/** An extension component: the host's renderer of it, or what the home shows for it. */
function ExtensionNode({ node, context, root }: { node: DrawnNode; context: RenderContext; root: boolean }) {
  const extension = node.extension;
  const renderer = extension ? context.renderers?.[extension.catalog]?.[extension.component] : undefined;
  const view = node.children ?? [];
  if (extension && renderer) {
    const held = (extension.children ?? []).flatMap((key) => {
      const found = byKey(view, key);
      return found ? [found] : [];
    });
    const props = extension.props && typeof extension.props === "object" ? (extension.props as Record<string, unknown>) : {};
    return (
      <div className="drawn-extension" data-component={extension.component}>
        {renderer({ node, props, children: held, renderChild: (child) => render(child, context) })}
      </div>
    );
  }
  return <>{view.map((child) => render(child, context, root))}</>;
}

function render(node: DrawnNode, context: RenderContext, root = false): ReactNode {
  if (node.extension) return <ExtensionNode key={node.key} node={node} context={context} root={root} />;
  if (node.chart) return <ChartView key={node.key} chart={node.chart} />;
  if (node.scene) {
    const path = node.scene.select?.path;
    return (
      <SceneFrame
        key={node.key}
        node={node}
        scene={node.scene}
        renderChild={(child) => render(child, context)}
        memoryKey={`${context.draftKey}/${node.key}`}
        version={context.surface.version}
        values={context.values}
        change={context.change}
        disabled={context.locked || context.sending}
        field={path ? fieldsOf(context.surface.root).find((field) => field.field?.path === path) : undefined}
      />
    );
  }
  if (node.depth)
    return (
      <DepthView
        key={node.key}
        node={node}
        depth={node.depth}
        errors={context.errors}
        renderChild={(child) => render(child, context)}
      />
    );
  switch (node.component) {
    case "Text":
      return <DrawnText key={node.key} node={node} />;
    case "Card":
      return root ? (
        <div key={node.key} className="drawn-stack">
          {(node.children ?? []).map((child) => render(child, context))}
        </div>
      ) : (
        <div key={node.key} className="drawn-inner-card">
          {(node.children ?? []).map((child) => render(child, context))}
        </div>
      );
    case "Column":
      return <Column key={node.key} node={node} context={context} />;
    case "Row":
      return <Row key={node.key} node={node} context={context} />;
    case "List":
      return <ListNode key={node.key} node={node} context={context} />;
    case "Divider":
      return <hr key={node.key} className="drawn-divider" />;
    case "Tabs":
      return <TabsNode key={node.key} node={node} context={context} />;
    case "Button":
      return <ButtonNode key={node.key} node={node} context={context} />;
    default:
      if (!node.field) return null;
      // A field keeps its visible label; an accessibility label or description names the group.
      return node.accessibility ? (
        <div key={node.key} className="drawn-field-group" {...a11y(node, true)} aria-hidden={undefined}>
          <Field node={node} context={context} />
        </div>
      ) : (
        <Field key={node.key} node={node} context={context} />
      );
  }
}

/**
 * What assistive technology reads for `node` (A2UI 1.0 `@accessibility`, resolved and checked
 * on the server): its label and description, how its changes are announced, and whether it is
 * hidden from screen readers. A labelled container is a named group.
 */
export function a11y(node: DrawnNode, container = false): Record<string, string | boolean | undefined> {
  const attributes = node.accessibility;
  if (!attributes) return {};
  return {
    role: container && attributes.label ? "group" : undefined,
    "aria-label": attributes.label ? visible(attributes.label) : undefined,
    "aria-description": attributes.description ? visible(attributes.description) : undefined,
    "aria-live": attributes.live ?? undefined,
    "aria-hidden": attributes.hidden || undefined,
  };
}

/**
 * Says each drawing once to a screen reader, when it arrives or a new version replaces it:
 * "Finance drew Invoice INV-10", not every change as it renders.
 */
function Announce({ surface }: { surface: DrawnSurface }) {
  const [said, setSaid] = useState("");
  const version = surface.version;
  useEffect(() => {
    const what = surface.title ? `${surface.drawnText}: ${surface.title}` : surface.drawnText;
    setSaid(visible(version > 1 ? `${what} (version ${version})` : what));
  }, [surface.surfaceId, version]); // eslint-disable-line react-hooks/exhaustive-deps
  return (
    <p className="visually-hidden" aria-live="polite">
      {said}
    </p>
  );
}

function DrawnText({ node }: { node: DrawnNode }) {
  switch (node.variant) {
    case "h1":
    case "h2":
    case "h3":
    case "h4":
    case "h5":
      return (
        <p className={`drawn-heading drawn-${node.variant}`} {...a11y(node)}>
          {textOf(node)}
        </p>
      );
    case "caption":
      return (
        <span className="drawn-caption" {...a11y(node)}>
          {textOf(node)}
        </span>
      );
    default:
      return (
        <p className="drawn-text" {...a11y(node)}>
          {textOf(node)}
        </p>
      );
  }
}

function Column({ node, context }: { node: DrawnNode; context: RenderContext }) {
  const children = node.children ?? [];
  const out: ReactNode[] = [];
  for (let at = 0; at < children.length; at += 1) {
    const table = asTable(children, at);
    if (table) {
      out.push(<Table key={table.list.key} header={table.header} list={table.list} />);
      at += 1;
    } else {
      out.push(render(children[at], context));
    }
  }
  return (
    <div className="drawn-column" {...a11y(node, true)}>
      {out}
    </div>
  );
}

function Row({ node, context }: { node: DrawnNode; context: RenderContext }) {
  const children = node.children ?? [];
  // A card's row: a caption label and its value.
  if (children.length === 2 && children.every((child) => child.component === "Text") && children[0].variant === "caption") {
    return (
      <div className="drawn-pair">
        <span className="drawn-label">{textOf(children[0])}</span>
        <span className={codeLike(children[1].text) ? "drawn-value drawn-mono" : "drawn-value"}>{textOf(children[1])}</span>
      </div>
    );
  }
  const buttons = children.length > 0 && children.every((child) => child.component === "Button");
  if (buttons && context.locked) return null;
  return (
    <div className={buttons ? "drawn-actions" : "drawn-row"} data-justify={node.variant ?? undefined} {...a11y(node, true)}>
      {children.map((child) => render(child, context))}
      {buttons && context.inline && (
        <span className="drawn-status-inline" role="status">
          {visible(context.inline)}
        </span>
      )}
    </div>
  );
}

function ListNode({ node, context }: { node: DrawnNode; context: RenderContext }) {
  const [all, setAll] = useState(false);
  const children = node.children ?? [];
  const shown = all ? children : children.slice(0, SHOWN_ROWS);
  return (
    <div className="drawn-list" data-direction={node.variant ?? undefined}>
      {shown.map((child) => render(child, context))}
      {!all && children.length > SHOWN_ROWS && node.showAllText && (
        <button type="button" className="drawn-show-all" onClick={() => setAll(true)}>
          {visible(node.showAllText)}
        </button>
      )}
    </div>
  );
}

function Table({ header, list }: { header: DrawnNode; list: DrawnNode }) {
  const [all, setAll] = useState(false);
  const rows = list.children ?? [];
  const shown = all ? rows : rows.slice(0, SHOWN_ROWS);
  return (
    <div className="drawn-table-wrap">
      <table className="drawn-table">
        <thead>
          <tr>
            {(header.children ?? []).map((cell) => (
              <th key={cell.key} scope="col">
                {textOf(cell)}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {shown.map((row) => (
            <tr key={row.key}>
              {(row.children ?? []).map((cell) => (
                <td key={cell.key} className={codeLike(cell.text) ? "drawn-mono" : undefined}>
                  {textOf(cell)}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {!all && rows.length > SHOWN_ROWS && list.showAllText && (
        <button type="button" className="drawn-show-all" onClick={() => setAll(true)}>
          {visible(list.showAllText)}
        </button>
      )}
    </div>
  );
}

function TabsNode({ node, context }: { node: DrawnNode; context: RenderContext }) {
  const [chosen, setSelected] = useState(0);
  const tabs = node.tabs ?? [];
  const children = node.children ?? [];
  // A later version may have fewer tabs.
  const selected = Math.min(chosen, Math.max(0, children.length - 1));
  return (
    <div className="drawn-tabs">
      <div role="tablist">
        {tabs.map((title, index) => (
          <button
            key={index}
            type="button"
            role="tab"
            aria-selected={index === selected}
            className={index === selected ? "drawn-tab drawn-tab-selected" : "drawn-tab"}
            onClick={() => setSelected(index)}
          >
            {visible(title)}
          </button>
        ))}
      </div>
      <div role="tabpanel">{children[selected] && render(children[selected], context)}</div>
    </div>
  );
}

function ButtonNode({ node, context }: { node: DrawnNode; context: RenderContext }) {
  if (context.locked) return null;
  const primary = node.variant === "primary";
  const action = node.action;
  return (
    <button
      type="button"
      className={primary ? "button button-stop drawn-send" : "button button-secondary drawn-send"}
      disabled={context.sending || !action}
      aria-busy={context.sending || undefined}
      onClick={() => action && context.send(action)}
      {...a11y(node)}
      aria-hidden={undefined}
    >
      {context.sending ? SENDING : textOf(node)}
    </button>
  );
}

function Field({ node, context }: { node: DrawnNode; context: RenderContext }) {
  const field = node.field as DrawnField;
  const id = `drawn-${context.surface.surfaceId}-${context.surface.version}-${node.key}`.replace(/[^\w-]/g, "_");
  const value = context.values[field.path];
  const error = context.errors[field.path];
  const disabled = context.locked || context.sending;
  const label = textOf(node);
  const set = (next: unknown) => context.change(field.path, next);
  const overtaken = context.overtaken.get(field.path);
  const described = [error && `${id}-error`, overtaken && `${id}-changed`].filter(Boolean).join(" ") || undefined;
  const changed = overtaken && (
    <>
      <span className="drawn-overtaken" role="status">
        <span id={`${id}-changed`}>{visible(genuiLabels.changedAfterYou(context.surface.agent.displayName, overtaken.had))}</span>
        {overtaken.fits && (
          <button type="button" className="link" disabled={disabled} onClick={() => context.putBack(field.path)}>
            {genuiLabels.putMineBack}
          </button>
        )}
      </span>
      <Whole edit={overtaken} />
    </>
  );
  let input: ReactNode;
  switch (field.input) {
    case "checkbox":
      return (
        <>
          <label className="drawn-check">
            <input
              type="checkbox"
              checked={value === true}
              disabled={disabled}
              aria-describedby={described}
              onChange={(event) => set(event.target.checked)}
            />
            <span>{label}</span>
          </label>
          {changed}
        </>
      );
    case "choice":
    case "choices": {
      const chosen = Array.isArray(value) ? (value as string[]) : [];
      return (
        <fieldset className="drawn-field drawn-choices" disabled={disabled} aria-describedby={described}>
          <legend className="drawn-field-label">{label}</legend>
          {(field.options ?? []).map((option) => (
            <label key={option.value} className="drawn-check">
              <input
                type={field.input === "choice" ? "radio" : "checkbox"}
                name={id}
                checked={chosen.includes(option.value)}
                onChange={(event) =>
                  set(
                    field.input === "choice"
                      ? [option.value]
                      : event.target.checked
                        ? [...chosen, option.value]
                        : chosen.filter((known) => known !== option.value),
                  )
                }
              />
              <span>{visible(option.label)}</span>
            </label>
          ))}
          {error && (
            <span id={`${id}-error`} className="drawn-error">
              {visible(error)}
            </span>
          )}
          {changed}
        </fieldset>
      );
    }
    case "longText":
      input = (
        <textarea
          id={id}
          className="drawn-input"
          value={stringOf(value)}
          disabled={disabled}
          aria-invalid={!!error || undefined}
          aria-describedby={described}
          onChange={(event) => set(event.target.value)}
        />
      );
      break;
    case "slider":
      input = (
        <input
          id={id}
          type="range"
          className="drawn-range"
          min={numberOf(field.min) ?? 0}
          max={numberOf(field.max) ?? 100}
          value={numberOf(value) ?? numberOf(field.min) ?? 0}
          disabled={disabled}
          aria-describedby={described}
          onChange={(event) => set(Number(event.target.value))}
        />
      );
      break;
    default:
      input = (
        <input
          id={id}
          type={inputType(field)}
          inputMode={field.input === "number" ? "decimal" : undefined}
          className="drawn-input"
          value={stringOf(value)}
          disabled={disabled}
          aria-invalid={!!error || undefined}
          aria-describedby={described}
          onChange={(event) => set(event.target.value)}
        />
      );
  }
  return (
    <div className="drawn-field">
      <label htmlFor={id} className="drawn-field-label">
        {label}
      </label>
      {input}
      {error && (
        <span id={`${id}-error`} className="drawn-error">
          {visible(error)}
        </span>
      )}
      {changed}
    </div>
  );
}

function inputType(field: DrawnField): string {
  switch (field.input) {
    case "date":
      return "date";
    case "time":
      return "time";
    case "dateTime":
      return "datetime-local";
    default:
      return "text";
  }
}

function stringOf(value: unknown): string {
  if (value === undefined || value === null) return "";
  return typeof value === "string" ? value : String(value);
}

function numberOf(value: unknown): number | undefined {
  if (typeof value === "number") return value;
  if (typeof value === "string" && value.trim() !== "" && !Number.isNaN(Number(value))) return Number(value);
  return undefined;
}
