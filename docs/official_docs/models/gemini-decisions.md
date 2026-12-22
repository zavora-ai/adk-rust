# Gemini Decisions

Gemini Decisions answers keyed questions about one shared input with calibrated probabilities. A
request carries up to 1,000 yes-or-no (`noul`), choice and score questions about text, images,
audio, video or documents; each answer is a probability — of `true`, per option or per level —
with a confidence. `adk-gemini` provides the client behind the `decisions` feature.

## Overview

| Item | AI Studio | Google Cloud |
|------|-----------|--------------|
| Status | Beta (`v1beta` only) | Preview |
| Endpoint | `POST https://generativelanguage.googleapis.com/v1beta/decisions` | `POST {host}/{v1,v1beta1}/projects/{project}/locations/{location}/decisions` |
| Locations | — | `global` (`aiplatform.googleapis.com`), `us` and `eu` (`aiplatform.{us,eu}.rep.googleapis.com`) |
| Authentication | `x-goog-api-key` | Google Cloud credentials (ADC, service account, WIF or API key) |
| Models | `gemini-decision-2` (default), `gemini-decision-1` | `gemini-decision-2` |
| Call options | none | Priority PayGo, `X-Goog-User-Project`, API version |
| Blocked request | HTTP 400 with a string `error.code` | HTTP 200 with `prompt_feedback` |
| Feature | `decisions` | `decisions` and `vertex` |

> **Note:** The Google Cloud path is Experimental in ADK-Rust while the Google Cloud API is in
> Preview ([STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md#feature-carve-outs)).

## Enabling

```toml
# AI Studio
adk-gemini = { version = "3.1.0", features = ["decisions"] }

# AI Studio and Google Cloud
adk-gemini = { version = "3.1.0", features = ["decisions", "vertex"] }
```

`decisions` implies `interactions`: the shared input takes the Interactions API content blocks
(`adk_gemini::interactions::Content`).

## Quick start

```rust
use adk_gemini::Gemini;
use adk_gemini::decisions::{CreateDecisionRequest, DecisionAnswer, DecisionQuestion};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let gemini = Gemini::new(std::env::var("GEMINI_API_KEY")?)?;

    let request = CreateDecisionRequest::builder()
        .state_text("Caller: can you move my three o'clock to Friday?")
        .question("is_command", DecisionQuestion::noul("Is the caller asking for an action?"))
        .question(
            "risk",
            DecisionQuestion::score("How risky is the action?", ["none", "low", "high"]),
        )
        .build()?;

    let response = gemini.create_decision(request).await?;
    if let Some(block) = response.block() {
        println!("blocked: {}", block.reason.as_str());
        return Ok(());
    }
    if let Some(DecisionAnswer::Noul { noul, confidence, .. }) = response.answers.get("is_command") {
        println!("p(command) = {noul}, confidence {confidence:?}");
    }
    if let Some(DecisionAnswer::Score { score, probabilities, .. }) = response.answers.get("risk") {
        println!("risk score {score}, by level {probabilities:?}");
    }
    Ok(())
}
```

## Questions

| Constructor | Wire `type` | `criteria` | Answer |
|-------------|-------------|------------|--------|
| `DecisionQuestion::noul(instructions)` | `noul` | none | `DecisionAnswer::Noul { noul, confidence }`: `noul` is P(`true`) |
| `DecisionQuestion::noul_with_criteria(instructions, NoulCriteria)` | `noul` | `{true_description, false_description}` | as above |
| `DecisionQuestion::choice(instructions, [(id, description), ..])` | `choice` | option id → description | `DecisionAnswer::Choice { choice, probabilities, confidence }` |
| `DecisionQuestion::score(instructions, levels)` | `score` | level descriptions, low to high | `DecisionAnswer::Score { score, legend, probabilities, confidence }` |

- **Keys** — the model never sees a question key, so the instructions carry the full question.
  Answers come back under the same key.
- **Choice** — closed world: the probabilities sum to 1 over the listed options, so add an `other`
  option for the rest. The API evaluates option ids in UTF-8 byte order and breaks ties to the
  alphabetically first id.
- **Score** — `score` is the probability-weighted mean of the level indices; `probabilities` and
  `legend` are keyed by the level index as a string (`"0"`, `"1"`, …).
- **Confidence** — `max(noul, 1 - noul)` for `noul`, the top probability for `choice`; for `score`
  the top probability on Decision 1 and a spread-aware value on Decision 2.

## Limits checked before sending

`CreateDecisionRequestBuilder::build`, `Gemini::create_decision` and the backends refuse a request
with `ClientError::Validation` before any network call:

| Rule | Surface |
|------|---------|
| A non-empty input | both |
| 1 to 1,000 questions; keys of 1 to 64 characters of `[A-Za-z0-9_-]`, each used once | both |
| Instructions present and text only | both |
| 2 to 255 choice options: ids of 1 to 128 characters and at most 512 bytes, unique, no leading or trailing whitespace, control characters or non-ASCII spaces | both |
| 2 to 255 non-empty score levels | both |
| No `ultra_high` resolution on a video block | both |
| `v1beta` base URL; no `gs://` URI; no `application/octet-stream`; no Google Cloud option | AI Studio |
| Location `global`, `us` or `eu`; a bare model id; `mime_type` on every media block; at most 100 media URIs | Google Cloud |

## Google Cloud

A client built with a Google Cloud configuration calls the Google Cloud endpoint for its location,
which `with_google_cloud` trims and lowercases and `Gemini::google_cloud_location` reports.
`create_decision_with_options` sets the call options:

```rust
use adk_gemini::Gemini;
use adk_gemini::decisions::{
    CreateDecisionRequest, DecisionApiVersion, DecisionOptions, DecisionQuestion,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let gemini = Gemini::with_google_cloud_adc("my-project", "eu")?;

    let request = CreateDecisionRequest::builder()
        .state_text("Ticket: checkout returns HTTP 500 for every customer since 09:00 UTC.")
        .question("is_outage", DecisionQuestion::noul("Is a production service down?"))
        .build()?;
    let options = DecisionOptions::new()
        .with_priority(true)
        .with_user_project("my-project")
        .with_api_version(DecisionApiVersion::V1);

    let response = gemini.create_decision_with_options(request, options).await?;
    println!("{:?}", response.answers.get("is_outage"));
    Ok(())
}
```

| Option | Sent as | Use |
|--------|---------|-----|
| `with_priority(true)` | `X-Vertex-AI-LLM-Shared-Request-Type: priority` | Priority PayGo |
| `with_user_project(project)` | `X-Goog-User-Project` | User credentials; without it Google Cloud answers 403 `USER_PROJECT_MISSING` |
| `with_api_version(version)` | the URL's `v1` or `v1beta1` | `v1` when unset |

`decisions_endpoint(location, version)` returns the host table. A single-region location such as
`us-central1` has no Decisions endpoint. An endpoint set with `with_google_cloud_endpoint` that is
not a Google Vertex AI host, such as a private endpoint, is used as given.

## Blocks

The API blocks a whole request instead of refusing single questions. `DecisionResponse::block()`
returns a `DecisionBlock` with a `DecisionBlockReason` — `Safety`, `ProhibitedContent`,
`Blocklist`, `ImageSafety`, `ContentBlocked`, `Jailbreak`, `ModelArmor` or `Other(code)` — and the
message the API sent. AI Studio's HTTP 400 with a non-empty string `error.code` and Google Cloud's
HTTP 200 with `prompt_feedback` read the same, a code this version does not name as `Other(code)`;
an HTTP 400 with a numeric code stays a `ClientError::BadResponse`. An `error` object in an HTTP 200
body is a block only for a named code.

## Calibration

The API stores no thresholds. Decision 2 returns the full probability range (Decision 1 clamps
`noul` to 0.01–0.99), and its answers can shift slightly when sibling questions are added or
removed: tune thresholds per question on labelled traffic, with the batch shape you send in
production, and again when you change the model.

## As a DecisionModel

`adk-model`'s `GeminiDecisionModel` implements `adk_core::DecisionModel` over this client, so
Gemini Decisions serves any code written against the neutral trait, beside `OpenAIDecisionModel`
and the [System One backends](systemone.md), and passes the same conformance suite.

```toml
[dependencies]
adk-model = { version = "3.1.0", features = ["gemini-decisions"] }
adk-core = "3.1.0"
```

Through the umbrella crate, the `decisions` feature (in `full`) forwards `gemini-decisions`, and
the type is `adk_rust::model::GeminiDecisionModel`:

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["decisions"] }
```

```rust
use adk_core::{AnswerStatus, DecisionModel, DecisionOutcome, DecisionRequest, NamedQuestion, Part, QuestionKind};
use adk_model::GeminiDecisionModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = GeminiDecisionModel::new(std::env::var("GEMINI_API_KEY")?)?;
    let request = DecisionRequest::new("gemini-decision-2")
        .with_instruction(Part::text_part("Answer about the caller's last sentence."))
        .with_state(Part::text_part("Caller: can you move my three o'clock to Friday?"))
        .with_question(NamedQuestion::new(
            "is_command",
            "Is the caller asking the assistant to do something now?",
            QuestionKind::described_binary("A request to act now", "Thinking aloud"),
        ))
        .with_question(NamedQuestion::new(
            "risk",
            "How risky is the requested action?",
            QuestionKind::score(["none", "low", "high"]),
        ));

    let response = model.decide(request).await?;
    if let DecisionOutcome::Blocked { reason, .. } = &response.outcome {
        println!("blocked: {reason}");
    } else if let Some(AnswerStatus::Answered { answer, confidence, .. }) = response.answer("is_command") {
        println!("is_command: {answer:?} ({confidence:?})");
    }
    println!("cost: {:?} micro-USD", response.receipt.cost_micro_usd);
    Ok(())
}
```

| `adk-core` | Gemini Decisions |
|------------|------------------|
| `state` | the shared input: text alone as a string, else content blocks chosen by MIME type (`image`, `audio`, `video`, otherwise `document`); adjacent text parts are joined with a blank line |
| `instructions` | text only; the API takes no request-level instructions, so they open every question's instructions, except an extension question's, which is sent as given |
| question name | the question key; when any name is not 1 to 64 characters of `[A-Za-z0-9_-]`, every question is keyed by position (`q0`, `q1`, …) and answered under its own name |
| `QuestionKind::Binary` | `noul`, the true and false descriptions as `criteria` |
| `QuestionKind::Choice` | `choice`; text options only, each with its description or `""` |
| `QuestionKind::Score` | `score`; each level's description, else its label, low to high |
| `QuestionKind::Extension` for `gemini` or `gemini-decisions` | its body, read as a `DecisionQuestion` and sent as given, without the request's instructions |
| `options.priority` | Priority PayGo on Google Cloud; not sent to AI Studio |
| `options.extensions["gemini"]`, `["gemini-decisions"]` | Google Cloud only: `user_project` (string) and `api_version` (`"v1"` or `"v1beta1"`) |
| `options.cache_key`, `options.end_user` | not sent: the API caches nothing and takes no end-user identifier |

| Answer | Neutral answer | Confidence |
|--------|----------------|------------|
| `noul` | `Answer::Binary` | `MaxProbability` |
| `choice` | `Answer::Choice`, probabilities in request option order | `MaxProbability` |
| `score` | `Answer::Score`, probabilities in request level order | `MaxProbability` on Decision 1; on later models the reported spread-aware confidence (`SpreadAware`), and `Unavailable` when none is reported |
| block (either shape) | `DecisionOutcome::Blocked` with the block code, every question `Refused` | — |

A `choice` or `score` answer is read only when it gives one probability for every option or level
and they sum to 1 within 0.01; a missing, unknown or repeated key or a partial distribution leaves
the question `Unavailable` rather than renormalised.

The profile declares 1,000 questions, 255 options and levels, image state, `Readout::Native`, no
per-question refusal and batch-shape sensitivity. Boolean options, non-text instructions, and
thinking or tool parts in the state fail with `decision.profile` before anything is sent, as does
any request the client's own limit checks refuse.

The receipt carries usage by modality and the cost from the `gemini-decisions` rate card; the
API reports no served model or request id. Calls run under the current `ModelCallScope`, held at
the request's input-token bound and committed at their cost under the `gemini` spend vendor.

| Case | Receipt and metering |
|------|----------------------|
| Answered | Usage and cost from the rate card |
| Blocked, no usage reported | Cost 0, committed |
| A 2xx reply that cannot be read | An error carrying the receipt under `details.metadata["receipts"]`; the hold commits its bound, since the call may be billed, and the call is not retried |
| No reply within the request timeout | `model.gemini_decisions.timeout` (`Timeout`); 60 seconds per attempt, `with_request_timeout` changes it |

For Google Cloud, build an `adk_gemini::Gemini` client with the `vertex` feature and wrap it with
`GeminiDecisionModel::from_google_cloud_client(client, location)`, where `location` is `global`,
`us` or `eu`. The location must be the client's own: an AI Studio client, or a client built for
another location, fails with `model.gemini_decisions.location`, so the receipt's regional price
matches the endpoint called. A priority call then records `priority` as the receipt's tier, the
API reporting none, and a `us` or `eu` call is priced with the regional uplift. The Google Cloud
path is Experimental, as the API is in Preview.

## Related

- [Gemini Interactions API](gemini-interactions.md) — the content blocks the input uses
- [Model Providers](providers.md)
- [System One, vLLM and Logprob Decision Backends](systemone.md) — the other `DecisionModel` backends
