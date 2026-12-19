- **Decision routing** (`adk-model`): `RoutedLlm` holds one client per route and sends each
  request to the route a `DecisionRouter` chooses — one choice question about the latest user
  text, answered by any `DecisionModel`. An `Unsure` answer, or one below
  `with_min_confidence`, escalates to the next route; no answer takes the no-answer route, the
  most capable by default (`no_answer_route`); a route that fails before its first response
  hands the request on under the `FallbackTrigger` rules (`escalate_on`, `never_escalate_on`).
  The router remembers recent choices, so a tool loop pays for one decision.
  `RequestOptions::model` names a route, by route name or by the model of one route, for one
  request and skips the decision. A policy stop from a route or from
  the decision model is returned and never reaches another route. Every complete response
  carries `provider_metadata["routed"]` with the route, model, reason and confidence.
