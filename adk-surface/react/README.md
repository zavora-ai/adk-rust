# @zavora-ai/adk-surface-react

The renderer of [adk-surface](../README.md)'s web home for agent-drawn UI (spec 3.3 §6.1 `genui`), as a React package. It replaces `@zavora-ai/adk-ui-react` 2; `@zavora-ai/adk-ui-react` 3 adds renderers for adk-ui's extension catalogs to its `DrawnView`.

| Export | What it draws |
|---|---|
| `DrawnView` | A form, card, table or screen an agent drew (A2UI v0.9.1 on the `forms` 1.0 catalog), on the card background, never a decision's colours; a form's button says "Sending runs `send_invoice` and asks you first" |
| `FormDrafts` | Nothing of its own: under it, what a person typed into a form and hasn't sent is kept when the form leaves the page and comes back |
| `RefusedNotice` | A drawing the server refused, as a plain notice |
| `AppFrame`, `AppBridge` | An app from an MCP server (MCP Apps 2026-01-26), framed sandboxed with scripts only, under "App from Weather · it can't approve anything"; what the app asks for shows outside its frame and only a person's press does it |
| `GenuiProtocols` | The developer panel's claims of A2UI, AG-UI and MCP Apps, and the drawings refused in a session |
| `parseJsonl`, `applyMessages`, `SurfaceStore`, `resolve`, `holds`, `sanitizeUrl` | The A2UI parser, surface store, bindings and link check, ported from adk-ui |

The wire types (`DrawnSurface`, `AppView`, `AppOpen`, `AppRequest`, `AppAnswer`, …) are exported as types; they are generated from the Rust types of `adk-surface`.

## Install

```bash
npm install @zavora-ai/adk-surface-react
```

React 18.3 or 19 is a peer dependency. Its one dependency is `three` (0.185.1, pinned), which
draws an agent's 3D scenes. It is imported only by a lazily loaded chunk, so a drawing without a
scene never loads it, and your bundler splits it out.

## Use

```tsx
import { DrawnView } from "@zavora-ai/adk-surface-react";
import type { DrawnSurface } from "@zavora-ai/adk-surface-react";
import "@zavora-ai/adk-surface-react/tokens.css";
import "@zavora-ai/adk-surface-react/style.css";

export function Drawing({ surface, send }: { surface: DrawnSurface; send: (action: string, values: Record<string, unknown>) => Promise<void> }) {
  return <DrawnView surface={surface} onSend={send} />;
}
```

`tokens.css` defines the §9 colour tokens in light and dark; leave it out when the host page defines `--card`, `--border`, `--text` and the rest itself.

A form shows and sends the values of the `surface` it is given. Give it each new version in the same place: what the person typed and hasn't sent stays, and a field both changed, or one that asks something else now, shows the agent's value, says what the person had, and puts it back on request. When the agent deleted the surface and drew it again, pass the deleting version as `removedAt`: what was typed before it is not carried on. Surface ids are unique within a session only, so a host that shows several sessions passes `draftKey` (such as `` `${session}/${surface.surfaceId}` ``).

A drawn form's **Send** never runs a tool: the host posts a `submitDrawn` command to `POST /api/surface/commands`, the drawing agent holds the call, and the person decides on its card. An app's `tools/call` is held the same way. Nothing a drawing or an app shows can approve anything (spec 3.3 §7.4 rule 5).

### Extension catalogs

A drawing in an extension catalog (for example `adk-ui`'s insight catalog) arrives with each extension component's home view: charts draw natively with `ChartView` in the `--chart-1` … `--chart-8` colours, and the rest as forms components. A host that wants richer drawings passes `renderers`, by catalog id and component type:

```tsx
import { DrawnView } from "@zavora-ai/adk-surface-react";
import type { ExtensionRenderers } from "@zavora-ai/adk-surface-react";

const renderers: ExtensionRenderers = {
  "https://zavora.ai/a2ui/catalogs/adk-ui-insight/1.0/catalog.json": {
    Metric: ({ props }) => <BigNumber label={String(props.label)} value={props.value} />,
  },
};

<DrawnView surface={surface} onSend={send} renderers={renderers} />;
```

A renderer gets the component's properties as the server resolved and checked them, the nodes it holds and `renderChild` to draw one as the home does; it gets no way to send or change a value, because an extension component only shows. Draw from `props` alone, never from a data model of your own, so what was checked is what is shown. A component without a renderer is drawn as its home view.

## Build

The package is built from `adk-surface/web/src/genui` with the web home's toolchain, so it has no `package-lock.json` of its own:

```bash
cd adk-surface/web && npm ci
cd ../react && npm pack --dry-run
```

CI runs `npm pack --dry-run`; the package is published at release.

## License

Apache-2.0
