- **A drawn form shows and sends the values of the version on screen** (`adk-surface`): in the
  canvas and its own window a form kept its old values after `patch_surface`, and a drawing shown
  after another took the first one's values, so Send could submit values the page no longer
  matched. Unsent text now stays with its own form, in its own session, across versions, tabs and
  sections; where the agent changed a field the person had edited, or what it asks, the form says
  what they had and puts it back on request. Text a form can no longer take is shown in full, and
  a deleted drawing takes its text with it. `@zavora-ai/adk-surface-react` exports `FormDrafts`,
  `DrawnView` takes `draftKey` and `removedAt`, and an `AppFrame` given another app never shows the
  last one's frame under its name.
