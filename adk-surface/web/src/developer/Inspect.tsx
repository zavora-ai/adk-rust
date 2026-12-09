import { useEffect, useState } from "react";
import type { HomeClient } from "../client";
import { Icon } from "../components/Icon";
import { labels } from "../labels";
import { usePoll } from "../poll";
import { applyTheme, nextTheme, storedTheme } from "../theme";
import type { Theme } from "../theme";
import { Developer } from "./Developer";

/**
 * The home served for inspecting runs (`adk_surface::web::HomeOptions::inspect_only`): the
 * developer panel alone, with the roster's sessions to move between, and nothing that acts —
 * no Stop all, no thread to write in, no decision to answer.
 */
export function Inspect({ client }: { client: HomeClient }) {
  const [theme, setTheme] = useState<Theme>(storedTheme);
  useEffect(() => applyTheme(theme), [theme]);
  const agents = usePoll(() => client.agents(), 10_000);
  const rows = agents.value ?? [];
  const [chosen, setChosen] = useState<string>();
  const session = chosen ?? rows.find((row) => row.sessionId)?.sessionId ?? undefined;
  const themeLabel = theme === "system" ? labels.themeSystem : theme === "light" ? labels.themeLight : labels.themeDark;
  return (
    <div className="app app-inspect">
      <header className="header">
        <span className="brand">
          <i className="brand-dot" aria-hidden="true" />
          {labels.brand}
        </span>
        <p className="status-line">
          <span>Developer panel</span>
          <span>Read-only</span>
        </p>
        <div className="header-end">
          <button
            type="button"
            className="icon-button"
            aria-label={`${labels.theme}: ${themeLabel}`}
            title={`${labels.theme}: ${themeLabel}`}
            onClick={() => setTheme(nextTheme)}
          >
            <Icon name={theme === "light" ? "sun" : theme === "dark" ? "moon" : "half"} />
          </button>
        </div>
      </header>
      <div id="content" className="content">
        <Developer
          client={client}
          sessionId={session}
          sessions={rows.flatMap((row) => (row.sessionId ? [{ id: row.sessionId, label: row.agent.displayName }] : []))}
          onSession={setChosen}
        />
      </div>
    </div>
  );
}
