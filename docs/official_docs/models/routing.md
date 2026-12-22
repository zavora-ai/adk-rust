# Model Routing

`RoutedLlm` holds one client per model and sends each request to one of them. A
`DecisionRouter` asks a decision model which route fits the request; an unsure answer escalates
to the next route, and a route that fails before its first response hands the request on to the
next one. `RequestOptions::model` names a route for one request and skips the decision.
`RoutedLlm` implements `adk_core::Llm`, so an agent takes it wherever it takes any other model.

It sits beside [`FallbackLlm`](fallback.md): a fallback chain always starts at its first model,
while a routed model starts where the decision points and falls back from there.

## Installation

`RoutedLlm` is in `adk-model` and needs no feature of its own. Enable the features of the
providers behind the routes and of the decision backend:

```toml
[dependencies]
adk-agent = "3.1.0"
adk-core = "3.1.0"
adk-model = { version = "3.1.0", features = ["gemini", "openai"] }
```

## Usage

Routes are ordered from the cheapest model to the most capable, since escalation moves down
the list. Each route has a name the decision model chooses by, and a description of when it
fits.

```rust,no_run
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_model::{DecisionRouter, GeminiModel, OpenAIDecisionModel, Route, RoutedLlm};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let gemini_key = std::env::var("GOOGLE_API_KEY")?;
    let fast = GeminiModel::new(&gemini_key, "gemini-3.5-flash-lite")?;
    let balanced = GeminiModel::new(&gemini_key, "gemini-3.8-flash")?;
    let deep = GeminiModel::new(&gemini_key, "gemini-4-carbon")?;

    let decisions = OpenAIDecisionModel::new(std::env::var("OPENAI_API_KEY")?)?;
    let router = DecisionRouter::new(Arc::new(decisions))
        .with_instruction("Pick the cheapest route that answers the request well.")
        .with_min_confidence(0.7);

    let model = RoutedLlm::builder()
        .route(
            Route::new("fast", Arc::new(fast))
                .with_description("Greetings, short factual questions and lookups"),
        )
        .route(
            Route::new("balanced", Arc::new(balanced))
                .with_description("Summaries, drafting and single-step tool use"),
        )
        .route(
            Route::new("deep", Arc::new(deep))
                .with_description("Multi-step reasoning, planning and code"),
        )
        .router(router)
        .build()?;

    let _agent = LlmAgentBuilder::new("assistant")
        .instruction("Answer briefly.")
        .model(Arc::new(model))
        .build()?;
    Ok(())
}
```

One request names its route through `RequestOptions::model`, by route name or by the model of
exactly one route:

```rust
use adk_core::{Content, LlmRequest, RequestOptions};

fn main() {
    let mut request = LlmRequest::new("", vec![Content::new("user").with_text("Plan the launch.")]);
    RequestOptions::new().with_model("deep").apply_to_request(&mut request);
    assert_eq!(RequestOptions::from_request(&request).unwrap().model.as_deref(), Some("deep"));
}
```

## How a request is routed

| Step | What happens | `reason` |
|------|--------------|----------|
| `RequestOptions::model` names a route by its name, or else the model of exactly one route | That route serves the call alone; no decision is asked, and the option is removed from the request the route receives | `override` |
| `RequestOptions::model` names no route | The call fails with `model.routed.unknown_model` before any model is asked | — |
| `RequestOptions::model` names no route but the model of several | The call fails with `model.routed.ambiguous_model`; name the route instead | — |
| The router answers with confidence | The most likely route serves the call | `decided` |
| The answer is `AnswerStatus::Unsure`, or its confidence is below `with_min_confidence` | The route after the most likely one serves it; the last route stays the last | `escalated` |
| No answer: refused, unavailable, a blocked request, a failed decision call, an answer that is not a choice over every route, or no user text | The no-answer route serves it: the last, most capable route unless `no_answer_route` names another | `no_answer` |
| No router | The default route serves it: the first unless `default_route` names another | `default` |
| The serving route fails before its first response, on an escalation trigger | The next route serves it, as in `FallbackLlm` | as above |

No answer is the weakest signal a router can give, so by default it never sends a request to a
cheaper route than an unsure answer would.

The router asks one choice question, named `route`, about the text of the latest user turn.
Its options are the route names, each described by `with_description` or, when a route has
none, by its name. `with_question` replaces the question text, `with_instruction` adds
instructions, and `with_model` picks the decision backend's model.

> **Note:** Calibrate `with_min_confidence` on labelled traffic for the decision model you use.
> Without it, only answers the backend itself marks `Unsure` escalate.

The router remembers its last 256 choices by the decision request's input digest, so the steps
of one tool loop, whose latest user text does not change, take one route and pay for one
decision. `with_cache_capacity` changes the number of choices remembered, and 0 asks the
decision model on every call. A call that got no answer is not remembered.

`RoutedLlmBuilder::build` fails with `model.routed.invalid_routes` when the router's decision
model takes fewer choices than there are routes, since it could never answer.

## Escalation triggers

A route that fails moves the request on with the [`FallbackTrigger`](fallback.md#triggers)
rules: by default rate limits, timeouts, outages, unknown model ids and spent quotas.
`escalate_on` adds a trigger and `never_escalate_on` removes one. A route that has streamed a
response keeps the turn, and a route named by `RequestOptions::model` never escalates.

| Failure | Result |
|---------|--------|
| A trigger failure on a route that is not the last | The next route serves the call, marked in `provider_metadata["fallback"]` |
| A provider policy stop (`AdkError::policy_stop`, `model.policy_stop`) from a route | Returned to the caller; no other route receives the request |
| A policy stop from the decision model | Returned to the caller before any route is asked |
| A budget, spend-ledger or kill-switch refusal of the decision call | Returned to the caller |
| Any other failure of the decision call | Logged at `warn`; the no-answer route serves the call |

A decision only chooses a model. It never authorizes a tool call or any other action.

## Seeing which route answered

Every complete response carries `provider_metadata["routed"]`, and a `debug` tracing event
records the same fields:

```json
{ "route": "balanced", "model": "gemini-3.8-flash", "reason": "escalated", "confidence": 0.55 }
```

`confidence` is present when a decision was asked and answered. A route that failed and handed
the call on adds `provider_metadata["fallback"]` beside it.

## Budgets, the spend ledger and the kill switch

Under a run, the decision call is metered with its own receipt, and every route attempt is
reserved and committed in the spend ledger under its own provider, as `FallbackLlm` attempts
are. `max_cost_micro_usd` bounds the largest route, or the sum of all routes when refusals
escalate.

| `Llm` method | `RoutedLlm` reports |
|--------------|---------------------|
| `name`, `schema_adapter` | The first route's |
| `context_window` | The smallest of the routes, since any route may serve the call |
| `data_locality`, `data_destinations` | Every route's and the router's, the least local winning. The decision model reads the latest user text, so a router counts as `Remote` with unknown destinations unless `DecisionRouter::with_data_locality` and `with_data_destination` declare where it sends it |
| `native_web_search`, `native_compaction` | Native only when every route does the same |
| `prewarm` | Prewarms every route; only the default route's failure is returned |

## Related

- [Model Fallback](fallback.md) - `FallbackLlm`, the escalation chain inside every route choice
- [Gemini Decisions](gemini-decisions.md) and [System One, vLLM and Logprob Decision Backends](systemone.md) - decision backends a router can ask
- [Model providers](providers.md) - the clients a route can hold, and how each reads `RequestOptions`
