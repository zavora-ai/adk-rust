# System One, vLLM and Logprob Decision Backends

The `systemone` feature of `adk-model` adds three `adk_core::DecisionModel` backends: the System
One protocol that TypeSafe, Ollama, OpenRouter, Cloudflare, vLLM and other servers speak, vLLM's
text-only decisions endpoint, and a label-token readout over any OpenAI-compatible chat endpoint
that returns log probabilities. Each one checks a request against its `DecisionProfile` before
sending it, answers every question in request order, and meters the call under the current
`ModelCallScope`. The trait, its types and its conformance suite are described in
[Decision Models](../core/core.md#decision-models).

| Backend | Endpoint | Readout | Confidence |
|---------|----------|---------|------------|
| `SystemOneDecisionModel::new` | `POST {base}/systemone` | `Native` | `NormalizedEntropy` |
| `SystemOneDecisionModel::vllm_decisions` | `POST {base}/decisions` (vLLM) | `LogprobReadout` | `NormalizedEntropy` |
| `LogprobDecisionModel::new` | `POST {base}/chat/completions`, one call per question | `LogprobReadout` | `ProviderDefined` |

## Installation

```toml
[dependencies]
adk-core = "3.0.0"
adk-model = { version = "3.0.0", features = ["systemone"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Through the umbrella crate, the `decisions` feature (in `full`) forwards `systemone`, and the
backends are under `adk_rust::model`:

```toml
[dependencies]
adk-rust = { version = "3.0.0", features = ["decisions"] }
```

## System One

`SystemOneDecisionModel::new` takes the server's base URL, `/v1` included, and the model that
answers a request whose `model` is empty.

```rust
use adk_core::{DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
use adk_model::SystemOneDecisionModel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = SystemOneDecisionModel::new("http://localhost:8000/v1", "jev-1.16")?;
    let request = DecisionRequest::new("")
        .with_instruction(Part::text_part("You triage support tickets."))
        .with_state(Part::text_part("The export button does nothing since the update."))
        .with_question(NamedQuestion::new(
            "bug",
            "Does the customer report a bug?",
            QuestionKind::described_binary("a defect in the product", "anything else"),
        ))
        .with_question(NamedQuestion::new(
            "team",
            "Which team should answer?",
            QuestionKind::choice(["billing", "support"]),
        ))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent is the ticket?",
            QuestionKind::score(["low", "medium", "high"]),
        ));
    let response = model.decide(request).await?;
    for answer in &response.answers {
        println!("{}: {:?}", answer.name, answer.status);
    }
    Ok(())
}
```

| Request | Sent as |
|---------|---------|
| State text | `state`, parts joined by blank lines |
| State images | `images`, base64 in order, when the profile accepts images (`DecisionProfile::with_image_state`) |
| `DecisionRequest::instructions` | Prefixed to every question's `instructions` |
| `QuestionKind::Binary` | `noul`, with `criteria {"true", "false"}` when described |
| `QuestionKind::Choice` | `choice`, with `criteria {option: description or null}`; boolean options fail with `decision.profile` |
| `QuestionKind::Score` | `score`, with `criteria` listing each level's description, or its label, lowest first |
| `QuestionKind::Extension` for `systemone` | Its body under the question's name, `instructions` added when absent, such as `{"type": "box"}`; answered with `Answer::Extension` |
| `DecisionOptions::extensions["systemone"]` | Top-level request fields, such as `{"keep_alive": "5m"}`; a field the backend builds fails with `model.systemone.extension_conflict` |
| `cache_key`, `end_user`, `priority` | Not sent; the protocol has no field for them |

| Response | Read as |
|----------|---------|
| `answers.<name>.noul` | `Answer::Binary` |
| `answers.<name>.probabilities` | `Answer::Choice` keyed by option, or `Answer::Score` keyed by zero-based level index (`"0"` lowest), in option or level order |
| A question the response does not answer | `AnswerStatus::Unavailable` |
| A `refusal` answer | `AnswerStatus::Unavailable`, since System One signals refusal by omission; `Refused` when the profile declares per-question refusal |
| A successful response with no `answers`, or not JSON | `model.systemone.response`; the call is committed and the error carries its receipt under `details.metadata["receipts"]` |
| `model`, `usage`, `x-inference-id` header | The receipt's served model, usage and request id |

A choice or score answer gives every option or level one probability, summing to 1 within 0.01.
An answer with a missing, unknown or repeated key, or a sum further off, is `Unavailable` and is
never renormalised, so a server that numbers score levels from 1 is refused, not shifted.

A binary, choice or score confidence is `1 - H(p) / ln(N)` over the answer's normalised
probabilities (`NormalizedEntropy`), the System One definition. An extension answer keeps the
server's `confidence` as `ProviderDefined`, and 0 when the server reports none. The default
profile takes 64 questions, 255 options and 10 score levels, text state only; `with_profile` sets
a server's own limits and readout:

```rust
use adk_core::{DecisionModel, DecisionProfile, Readout};
use adk_model::SystemOneDecisionModel;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let clef = SystemOneDecisionModel::new("https://decisions.example.com/v1", "clef")?
        .with_api_key(std::env::var("DECISIONS_API_KEY")?)
        .with_endpoint_url("https://decisions.example.com/api/alpha/decisions")
        .with_profile(
            DecisionProfile::new(Readout::Native).with_max_questions(128).with_image_state(true),
        );
    assert!(clef.profile().image_state);
    Ok(())
}
```

## vLLM decisions

`SystemOneDecisionModel::vllm_decisions` posts the OpenAI Decisions shape to vLLM's
`/v1/decisions`: `input` text and a `questions` array of `predicate`, `choice` and `score`
questions, 1–64 per request. vLLM reads the answers from a generation model's log probabilities,
so the server runs with `--logprobs-mode raw_logprobs` or `processed_logprobs`, and the readout is
`LogprobReadout`.

| Behaviour | Result |
|-----------|--------|
| Binary descriptions | Appended to the predicate's `instructions` |
| A `refusal` answer | `AnswerStatus::Refused`; the profile declares per-question refusal |
| HTTP 501, a model vLLM cannot read decisions from | Every question `Unavailable`, at zero cost |
| Images, extension questions | Images fail before sending; extension questions are `Unavailable` |
| `x-request-id` header | The receipt's request id |

vLLM also serves `/v1/systemone` for generation models; `SystemOneDecisionModel::new` with
`DecisionProfile::new(Readout::LogprobReadout)` reaches it.

## Logprob readout

`LogprobDecisionModel` asks each question as one chat completion with `max_tokens: 1`,
`logprobs: true` and `top_logprobs`, and reads the probability of each answer label from the
first token's log probabilities.

```rust
use adk_core::{DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
use adk_model::{LabelStyle, LogprobDecisionModel};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = LogprobDecisionModel::new("http://localhost:8000/v1", "Qwen/Qwen3.5-9B")?
        .with_label_style(LabelStyle::Letters)
        .with_top_logprobs(20)
        .with_concurrency(8);
    let request = DecisionRequest::new("")
        .with_state(Part::text_part("Card declined twice, customer asks for a refund."))
        .with_question(NamedQuestion::new(
            "refund",
            "Does the customer ask for a refund?",
            QuestionKind::binary(),
        ));
    let response = model.decide(request).await?;
    println!("{:?}", response.answers[0].status);
    Ok(())
}
```

| Question | Labels with `LabelStyle::Letters` | Labels with `LabelStyle::Names` |
|----------|-----------------------------------|---------------------------------|
| Binary | `yes`, `no` | `yes`, `no` |
| Choice | `A` to `Z`, at most 26 options | The option keys |
| Score | `0` to `9`, at most 10 levels | The level labels |
| Extension | Not sent; `Unavailable` | Not sent; `Unavailable` |

| Rule | Behaviour |
|------|-----------|
| Label probability | The sum of `exp(logprob)` over the first token and its `top_logprobs` that begin the label, case-insensitively, normalised over the labels; a token's leading whitespace, `▁` or `Ġ` is ignored |
| Missing label | A label outside the top log probabilities counts as 0; a call that returns no label leaves its question `Unavailable` |
| Confidence | `ProviderDefined`: the top label's share times the label mass, the total probability on any label; not the answer's top probability |
| Label tokens | A label of several words, two labels that start with the same character (case-insensitive), or with `LabelStyle::Names` a label whose first character is not ASCII, fail with `model.logprob.label_tokens` (`LOGPROB_LABEL_TOKENS_CODE`) before anything is sent. The backend has no tokenizer, so the first character stands in for the first token |
| Questions | At most 64 per request, each one call; `with_max_questions` changes the limit |
| Failures | An authentication, permission, quota or policy-stop error fails the whole request, carrying the receipt of the calls already made; any other failed call leaves its question `Unavailable`, and when every call fails, `decide` returns the first error |
| Receipt | One receipt for the request: summed token usage and requests, the served model, and the completion ids joined by commas |
| Provider | `logprob`, or `with_provider`; a provider and model with a rate card in the standard pricing catalog are priced through it |

Reasoning models spend their one token on thinking and return no label; use a model that answers
directly.

## Metering and receipts

| Backend | Usage units | Cost |
|---------|-------------|------|
| System One | `InputTokens`, `OutputTokens` from `usage` | Unpriced |
| vLLM decisions | `InputTokens`, `OutputTokens`; cached input as `cache_read` | Unpriced; zero for a 501 |
| Logprob | `InputTokens`, `OutputTokens` and `Requests` summed over the calls; the hold covers every call | Unpriced, unless `with_provider` names a provider with a rate card for the model |

An unpriced call is held at the scope's per-call estimate, and a run with a cost cap stops on it;
the receipt still reaches the scope's receipt sinks. Transient HTTP failures retry under
`RetryConfig` (`with_retry_config`), and an API key, when set with `with_api_key`, is sent as a
bearer token and redacted from `Debug` output. Each attempt is bounded from sending to the last
byte of the reply, 60 seconds unless `with_request_timeout` sets another, and an HTTP error whose
`code` or `type` is `misalignment_policy_violation` or `cyber_policy` is a policy stop
(`AdkError::is_policy_stop`, code `model.policy_stop`), which is never retried.

| Error code | When |
|------------|------|
| `decision.invalid_request`, `decision.profile` | `DecisionProfile::check`, a boolean option sent to System One, or state or instructions carrying a part other than text, or other than text and images where images are accepted |
| `model.systemone.extension_conflict` | A request extension is not an object or sets a field the backend builds |
| `model.systemone.api_error` | The server answered an HTTP error other than vLLM's 501 |
| `model.systemone.response` | A successful response could not be read or has no `answers` |
| `model.policy_stop` | The server stopped the request under a usage policy |
| `model.logprob.label_tokens` | Labels that cannot be told apart by their first character (case-insensitive), a label of several words, or with `LabelStyle::Names` a label whose first character is not ASCII |

---

**Previous**: [← Model Fallback](fallback.md) | **Next**: [Ollama →](ollama.md)
