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
adk-gemini = { version = "3.0.0", features = ["decisions"] }

# AI Studio and Google Cloud
adk-gemini = { version = "3.0.0", features = ["decisions", "vertex"] }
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

A client built with a Google Cloud configuration calls the Google Cloud endpoint for its location.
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
message the API sent. AI Studio's HTTP 400 with a string `error.code` and Google Cloud's HTTP 200
with `prompt_feedback` read the same; any other HTTP 400 stays a `ClientError::BadResponse`.

## Calibration

The API stores no thresholds. Decision 2 returns the full probability range (Decision 1 clamps
`noul` to 0.01–0.99), and its answers can shift slightly when sibling questions are added or
removed: tune thresholds per question on labelled traffic, with the batch shape you send in
production, and again when you change the model.

## Related

- [Gemini Interactions API](gemini-interactions.md) — the content blocks the input uses
- [Model Providers](providers.md)
