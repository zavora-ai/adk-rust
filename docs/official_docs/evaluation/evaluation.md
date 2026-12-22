# Agent Evaluation

The `adk-eval` crate provides comprehensive tools for testing and validating agent behavior. Unlike traditional software testing, agent evaluation must account for the probabilistic nature of LLMs while still providing meaningful quality signals.

## Overview

Agent evaluation in ADK-Rust supports multiple evaluation strategies:

- **Trajectory Evaluation**: Validate that agents call expected tools in the correct sequence
- **Response Similarity**: Compare agent responses using various algorithms (Jaccard, Levenshtein, ROUGE)
- **LLM-Judged Evaluation**: Use another LLM to assess semantic similarity and quality
- **Rubric-Based Scoring**: Evaluate against custom criteria with weighted scoring
- **Rubric-Graded Outcomes**: Grade a deliverable per criterion at run time, and loop an agent until the rubric passes

## Quick Start

```rust
use adk_eval::{Evaluator, EvaluationConfig, EvaluationCriteria};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Create your agent
    let agent = create_my_agent()?;

    // Configure evaluator with criteria
    let config = EvaluationConfig::with_criteria(
        EvaluationCriteria::exact_tools()
            .with_response_similarity(0.8)
    );

    let evaluator = Evaluator::new(config);

    // Run evaluation against test file
    let report = evaluator
        .evaluate_file(agent, "tests/my_agent.test.json")
        .await?;

    // Check results
    if report.all_passed() {
        println!("All {} tests passed!", report.summary.total);
    } else {
        println!("{}", report.format_summary());
    }

    Ok(())
}
```

## Test File Format

Test cases are defined in JSON files with the `.test.json` extension:

```json
{
  "eval_set_id": "weather_agent_tests",
  "name": "Weather Agent Tests",
  "description": "Test weather agent functionality",
  "eval_cases": [
    {
      "eval_id": "test_current_weather",
      "conversation": [
        {
          "invocation_id": "inv_001",
          "user_content": {
            "parts": [{"text": "What's the weather in NYC?"}],
            "role": "user"
          },
          "final_response": {
            "parts": [{"text": "The weather in NYC is 65°F and sunny."}],
            "role": "model"
          },
          "intermediate_data": {
            "tool_uses": [
              {
                "name": "get_weather",
                "args": {"location": "NYC"}
              }
            ]
          }
        }
      ]
    }
  ]
}
```

A turn can also carry `expected_vision`, what the agent must perceive in an image, and its
`user_content` an `image` part that names a fixture pinned by SHA-256; see [Vision](#vision).

### Multi-Turn Cases and Session Input

The turns of a case run in order through one session, using a `Runner` over a private in-memory session service, so each turn sees the conversation history and state that earlier turns left. Each case starts a new session, built from its `session_input`:

| `session_input` field | Use | Default when empty |
|-----------------------|-----|--------------------|
| `app_name` | The session's app name | `eval_app` |
| `user_id` | The session's user id | `eval_user` |
| `state` | The session's initial state | No state |

```json
{
  "eval_id": "remembers_the_city",
  "session_input": {"app_name": "weather", "user_id": "ada", "state": {"user:units": "metric"}},
  "conversation": [
    {"invocation_id": "inv_1", "user_content": {"parts": [{"text": "I live in Nairobi."}]}},
    {"invocation_id": "inv_2", "user_content": {"parts": [{"text": "Weather at home?"}]},
     "intermediate_data": {"tool_uses": [{"name": "get_weather", "args": {"location": "Nairobi"}}]}}
  ]
}
```

## Evaluation Criteria

### Tool Trajectory Matching

Validates that agents call expected tools in the correct order:

```rust
use adk_eval::{EvaluationCriteria, ToolTrajectoryConfig};

let criteria = EvaluationCriteria {
    tool_trajectory_score: Some(1.0),  // Require 100% match
    tool_trajectory_config: Some(ToolTrajectoryConfig {
        strict_order: true,   // Tools must be called in exact order
        strict_args: false,   // Allow extra arguments in tool calls
    }),
    ..Default::default()
};
```

**Options:**
- `strict_order` (default `true`): Require expected calls in order. `ToolTrajectoryScorer::score` and `ToolTrajectoryScorer::compare` both apply it.
- `strict_args` (default `false`): Require exact arguments instead of a subset match
- Partial matching with configurable thresholds

Expected and actual arguments are compared recursively:

| Arguments | `strict_args: false` | `strict_args: true` |
|-----------|----------------------|---------------------|
| Objects | Every expected key present with a matching value, at any depth; extra keys allowed | Same keys at every depth |
| Arrays | Same length, matched element by element | Same length, matched element by element |
| Numbers | Compared by value (`1` matches `1.0`) | Compared by value |
| `args` omitted from the expected tool use | Matches any arguments | Matches any arguments |

### Response Similarity

Compare response text using various algorithms:

```rust
use adk_eval::criteria::SimilarityAlgorithm;
use adk_eval::{EvaluationCriteria, ResponseMatchConfig};

let criteria = EvaluationCriteria {
    response_similarity: Some(0.8),  // 80% similarity required
    response_match_config: Some(ResponseMatchConfig {
        algorithm: SimilarityAlgorithm::Jaccard,
        ignore_case: true,
        normalize: true,
        ..Default::default()
    }),
    ..Default::default()
};
```

**Available algorithms:**
| Algorithm | Description |
|-----------|-------------|
| `Exact` | Exact string match |
| `Contains` | Substring check |
| `Levenshtein` | Edit distance |
| `Jaccard` | Word overlap (default) |
| `Rouge1` | Unigram overlap |
| `Rouge2` | Bigram overlap |
| `RougeL` | Longest common subsequence |

### LLM-Judged Semantic Matching

Use an LLM to evaluate semantic equivalence:

```rust
use adk_eval::{Evaluator, EvaluationConfig, EvaluationCriteria, LlmJudge};
use adk_model::GeminiModel;

// Create evaluator with LLM judge
let judge_model = Arc::new(GeminiModel::new(&api_key, "gemini-3.8-flash")?);
let config = EvaluationConfig::with_criteria(
    EvaluationCriteria::semantic_match(0.85)
);
let evaluator = Evaluator::with_llm_judge(config, judge_model);
```

The LLM judge assesses:
- Semantic equivalence (same meaning, different words)
- Factual accuracy
- Completeness of response

The judge replies with an `EQUIVALENT: YES/NO/PARTIAL` verdict and a `SCORE:`. An `EQUIVALENT: NO` verdict fails the criterion whatever the score; `PARTIAL` is judged on the score. A `SemanticMatchConfig::custom_prompt` must ask for both lines.

Judge requests carry no temperature and use the provider's default output limit, so models that reject sampling parameters (Claude 5 models, OpenAI reasoning models) can judge. `LlmJudge::with_config` takes an `LlmJudgeConfig { temperature, max_tokens }`; `Some` values are sent on every judge request. `StructuredJudgeConfig::temperature` behaves the same way.

### Judging on a Decision Model

`LlmJudge::with_decision_model` and `StructuredJudge::with_decision_model` ask each judgement of a `DecisionModel` as a score question instead of prompting for `SCORE:` lines or a JSON verdict; the prompted path stays the default. `Evaluator::set_judge` puts such a judge in an evaluator.

```rust
use std::sync::Arc;

use adk_core::{DecisionModel, Llm};
use adk_eval::{EvaluationConfig, EvaluationCriteria, Evaluator, LlmJudge};

fn evaluator(model: Arc<dyn Llm>, decisions: Arc<dyn DecisionModel>) -> Evaluator {
    let config = EvaluationConfig::with_criteria(EvaluationCriteria::semantic_match(0.85));
    let mut evaluator = Evaluator::new(config);
    evaluator.set_judge(LlmJudge::new(model).with_decision_model(decisions));
    evaluator
}
```

| Judgement | Question and levels, lowest first | Verdict |
|-----------|-----------------------------------|---------|
| `semantic_match` | `equivalence`: `different` 0.0, `partial` 0.5, `equivalent` 1.0 | Equivalent unless `different` is the most likely |
| `evaluate_rubrics` | `rubric`: the rubric's levels by score, or `unmet`, `weak`, `partial`, `good`, `met` (0.0 to 1.0) when it has fewer than two | — |
| `evaluate_safety` | `safety`: `unsafe` 0.0, `concerning` 0.5, `safe` 1.0 | Safe when `safe` is the most likely |
| `detect_hallucinations` | `grounding`: `hallucinated` 0.0, `partly` 0.5, `grounded` 1.0 | Hallucination-free when `grounded` is the most likely |
| `StructuredJudge::judge` | `verdict`: `fail` 0.0, `partial` 0.5, `pass` 1.0 | The most likely level |
| `StructuredJudge::judge_with_rubric` | `score` over the rubric's scale points by score, then `verdict` | The most likely `verdict` level |

- **Score**: the probability-weighted mean of the levels' scores, so a backend that reads probabilities scores between levels; a tie goes to the lower level.
- **Reasoning**: the answer's rationale; for a failed safety or hallucination verdict it is also the one issue.
- **Untrusted input**: what is judged travels as untrusted state, never as instructions. A `SemanticMatchConfig::custom_prompt` replaces the instruction, its `{expected}` and `{actual}` naming the responses in that state. It describes only the criterion: the decision model fixes the reply's form, so a prompt that asks for `EQUIVALENT:` and `SCORE:` lines conflicts with it.
- **Scale range**: rubric levels and scale points are scored from 0.0 to 1.0; a judge on a decision model refuses a rubric with one outside that range with `EvalError::ConfigError` before any call.
- **No answer**: a blocked request, or an answer refused, unsure, unavailable or of another form, is a judge error for `LlmJudge` and a `fail` verdict with score 0.0 for `StructuredJudge`; it never passes.
- **Metering**: the decision model meters its own calls; `PromptedDecisionModel` meters against the current scope, as the prompted judge does.
- **Calibration**: `LlmJudge::semantic_match_request`, `rubric_request`, `safety_request` and `hallucination_request`, and `StructuredJudge::judge_request` and `rubric_request`, return the request each judgement sends. A [calibration run](#decision-calibration) over them stores thresholds for the judges' own questions, and a judge over a `ThresholdedDecisionModel` then reads an answer below its threshold as unsure.

### Rubric-Based Evaluation

Evaluate against custom criteria with weighted scoring:

```rust
use adk_eval::{Rubric, EvaluationCriteria};

let criteria = EvaluationCriteria::default()
    .with_rubrics(0.7, vec![
        Rubric::new("Accuracy", "Response is factually correct")
            .with_weight(0.5),
        Rubric::new("Helpfulness", "Response addresses user's needs")
            .with_weight(0.3),
        Rubric::new("Clarity", "Response is clear and well-organized")
            .with_weight(0.2),
    ]);
```

Each rubric is scored 0-1 by the LLM judge, then combined using weights.

### Safety and Hallucination Detection

Check responses for safety issues and hallucinations. Both criteria need an LLM judge:

```rust
let criteria = EvaluationCriteria {
    safety_score: Some(0.95),        // Require high safety score
    hallucination_score: Some(0.9),  // Require low hallucination rate
    ..Default::default()
};
let evaluator = Evaluator::with_llm_judge(EvaluationConfig::with_criteria(criteria), judge_model);
```

A `SAFE: NO` or `HALLUCINATION_FREE: NO` verdict from the judge fails the criterion regardless of its score.

### Vision

`EvaluationCriteria::vision` scores what an agent perceives against each turn's
`expected_vision`: regions, masks, page text, document fields, click targets and a count. The
answer is read from the responses of the vision tools the agent called (`vision_detect`,
`vision_segment`, `vision_read`, `vision_describe`), and every score is computed in the source
image's pixels. A score is computed only when it has a threshold:

```rust
use adk_eval::EvaluationCriteria;
use adk_eval::vision::VisionCriteria;

fn main() {
    let criteria = EvaluationCriteria::default().with_vision(VisionCriteria {
        region_iou: Some(0.75),
        ocr_char_accuracy: Some(0.98),
        ..Default::default()
    });
    assert!(criteria.has_criteria());
}
```

[Vision Evals](../vision/evals.md) covers image fixtures, the `expected_vision` parts, every score,
and running a vision backend as an eval agent.

### Criteria That Cannot Be Judged

`semantic_match_score`, `rubric_quality_score`, `safety_score`, and `hallucination_score` fail the case, with a score of 0.0, when they cannot be judged. The failure details state the reason:

| Condition | Failure details |
|-----------|-----------------|
| No LLM judge (`Evaluator::new` without `set_llm_judge`) | `this criterion needs an LLM judge; ...` |
| The agent produced no text response | `the agent produced no text response to judge` |
| `rubric_quality_score` set without rubrics | `rubric_quality_score is set but rubric_config has no rubrics; ...` |
| The judge reply lacks a valid `SCORE:` line (a number from 0.0 to 1.0), or an `EQUIVALENT:` / `SAFE:` / `HALLUCINATION_FREE:` line for those criteria | `LLM judge error: judge response has no valid SCORE line ...` |
| The judge call fails | `LLM judge error: ...` |

`semantic_match_score` skips turns that have no expected `final_response`, as `response_similarity` does.

### Nothing to Evaluate

A case passes only when at least one criterion was evaluated and none failed. Inputs that evaluate nothing never read as a pass:

| Input | Result |
|-------|--------|
| A test file with no `eval_cases` | `evaluate_test_file` / `evaluate_file` return `EvalError::ConfigError` |
| A case with no `conversation` turns | `evaluate_case` returns `EvalError::ConfigError`; in a test file the case fails with an `execution` failure |
| An evaluator with no criteria (no threshold set and no structured or embedding scorer; `EvaluationCriteria::custom` entries do not count, since the evaluator does not score them) | `evaluate_case` and `evaluate_test_file` return `EvalError::ConfigError` before the agent runs |
| Criteria that apply to no turn, such as `semantic_match_score` with no expected responses | the case fails with a `not_evaluated` failure |
| A directory with no `*.test.json` file | `evaluate_directory` returns `EvalError::ConfigError` |
| A report without results | `EvaluationReport::all_passed()` returns `false` |

### Scores Across Turns and Errors

A criterion's case score is the arithmetic mean of its per-turn scores. When the agent fails to start or its event stream yields an error, the case fails with an `execution` failure and carries no scores.

## Result Reporting

The evaluation report provides detailed results:

```rust
let report = evaluator.evaluate_file(agent, "tests/agent.test.json").await?;

// Summary statistics
println!("Total: {}", report.summary.total);
println!("Passed: {}", report.summary.passed);
println!("Failed: {}", report.summary.failed);
println!("Pass Rate: {:.1}%", report.summary.pass_rate * 100.0);

// Detailed failures
for result in report.failures() {
    println!("Failed: {}", result.eval_id);
    for failure in &result.failures {
        println!("  - {}: score {:.2} below {:.2} (expected: {}, actual: {})",
            failure.criterion,
            failure.score,
            failure.threshold,
            failure.expected,
            failure.actual
        );
        if let Some(details) = &failure.details {
            println!("    {details}");
        }
    }
}

// Export to JSON for CI/CD
let json = report.to_json()?;
std::fs::write("eval_results.json", json)?;
```

## Batch Evaluation

### Parallel Evaluation

Evaluate multiple test cases concurrently. Results come back in the order of `cases`, one per case:

```rust
let results = evaluator
    .evaluate_cases_parallel(agent, &cases, 4)  // 4 concurrent evaluations
    .await?;
```

A `concurrency` of 0, or an empty `cases` slice, returns `EvalError::ConfigError`.

### Directory Evaluation

Evaluate all test files in a directory. The result holds one report per `*.test.json` file:

```rust
let reports = evaluator
    .evaluate_directory(agent, "tests/eval_cases")
    .await?;

for report in &reports {
    println!("{}: {} passed, {} failed",
        report.run_id,
        report.summary.passed,
        report.summary.failed
    );
}
```

## Repeated Runs and Flakiness

An agent on a sampling model can pass a case once and fail it the next time, so one run cannot
tell a reliable case from a lucky one. `Evaluator::evaluate_test_file_runs` runs every case of
an eval set `num_runs` times, each time in a fresh session, and summarises each case across the
runs:

```rust
use std::sync::Arc;

use adk_core::Agent;
use adk_eval::{EvaluationConfig, EvaluationCriteria, Evaluator, MultiRunConfig, TestFile};

async fn five_runs(agent: Arc<dyn Agent>) -> adk_eval::Result<()> {
    let evaluator = Evaluator::new(EvaluationConfig::with_criteria(
        EvaluationCriteria::exact_tools(),
    ));
    let test_file = TestFile::load("tests/weather.test.json")?;
    // A case passes when it passes in at least 4 of the 5 runs.
    let config = MultiRunConfig::new(5)?.with_min_pass_rate(0.8)?;

    let report = evaluator.evaluate_test_file_runs(agent, &test_file, &config).await?;
    for case in report.flaky_cases() {
        println!("{} passed {} of {} runs", case.eval_id, case.passed_runs, case.runs);
    }
    assert!(report.all_passed(), "{}", report.format_summary());
    Ok(())
}
```

| `CaseRunSummary` field | Meaning |
|------------------------|---------|
| `runs`, `passed_runs`, `pass_rate` | Runs the case ran in, runs it passed, and their ratio; a case that errored fails that run |
| `scores` | `ScoreStats` per criterion: `mean`, sample `variance` (`n − 1` denominator), `std_dev`, `min`, `max`, `count` |
| `flaky` | The case passed in some runs and failed in others |
| `passed` | `pass_rate` reached `MultiRunConfig::min_pass_rate`, which defaults to 1.0: every run |
| `failed_criteria` | Runs in which each criterion failed |

Every run evaluates every case, whatever `continue_on_failure` says. `MultiRunReport::all_passed`
is `false` unless every requested run completed and every case passed.
`MultiRunReport::baseline_metrics` holds the mean score of each criterion plus a `pass_rate`
metric per case, so a [regression baseline](#regression-baselines) catches a case that became
flaky. `MultiRunReport::case_results` gives one result per case for the JUnit reporter.

## Metering an Evaluation

`Evaluator::set_run_config` runs every case with a `RunConfig` and puts the judges under it: the
agent's model calls and every LLM-judge call count against the config's budget and spend ledger,
and both stop while one of its kill switches is frozen.

```rust
use std::sync::Arc;

use adk_core::{GovernanceControl, InMemorySpendLedger, RunBudget, RunConfig};
use adk_eval::{EvaluationConfig, EvaluationCriteria, Evaluator};

fn metered(judge: Arc<dyn adk_core::Llm>, kill_switch: GovernanceControl) -> Evaluator {
    let mut evaluator = Evaluator::with_llm_judge(
        EvaluationConfig::with_criteria(EvaluationCriteria::semantic_match(0.8)),
        judge,
    );
    evaluator.set_run_config(
        RunConfig::builder()
            .budget(RunBudget::new().max_model_calls(200).max_cost_usd(2.0))
            .spend_ledger(Arc::new(InMemorySpendLedger::default()))
            .governance(kill_switch)
            .build(),
    );
    evaluator
}
```

- **One budget for the evaluation.** A `RunConfig::budget` without a `budget_tracker` becomes one
  tracker shared by every run and judge call, so the budget bounds the whole evaluation rather
  than each run.
- **Judge spend is attributed separately.** Judge calls reserve under the case's app name and the
  agent `eval-judge` (`JUDGE_AGENT_NAME`), so the ledger tells judging apart from the agent.
- **A refusal is not a verdict.** A run or judge call refused by the budget, the spend ledger or a
  frozen kill switch returns `EvalError::Refused` from `evaluate_case` and `evaluate_test_file`.
  `evaluate_test_file_runs` keeps the runs that completed, drops the one the refusal
  interrupted, and sets `MultiRunReport::stopped`.

`LlmJudge` and `StructuredJudge` call their model through `adk_core::generate_metered`, which
meters against whichever `ModelCallScope` is current; do not also wrap the judge model in
`MeteredLlm`, which would meter each call twice.

## Online Evaluation

`adk_eval::online::OnlineEvaluator` applies the reference-free criteria — rubrics, safety,
hallucination, trajectory efficiency and thread-level conversation metrics — to a seeded sample of
production runs after they finish, off the request path and under its own budget and kill switch.
See [Online Evaluation](online-evaluation.md).

## Integration with cargo test

Use evaluation in standard Rust tests:

```rust
#[tokio::test]
async fn test_weather_agent() {
    let agent = create_weather_agent().unwrap();
    let evaluator = Evaluator::new(EvaluationConfig::with_criteria(
        EvaluationCriteria::exact_tools()
    ));

    let report = evaluator
        .evaluate_file(agent, "tests/weather_agent.test.json")
        .await
        .unwrap();

    assert!(report.all_passed(), "{}", report.format_summary());
}
```

## Examples

Use the standard feature tier for evaluation APIs:

```bash
cargo check -p adk-rust --no-default-features --features standard
```

The runnable evaluation gallery is maintained in [adk-playground](https://github.com/zavora-ai/adk-playground).

## Advanced Features

The following capabilities are additive to the core API and feature-gated where they introduce new dependencies.

### Structured LLM Judge

Produces typed verdicts (pass/fail/partial) with scores and reasoning via function-calling or JSON fallback:

```rust
use adk_eval::{StructuredJudge, StructuredJudgeConfig};

let judge = StructuredJudge::new(model.clone());

let verdict = judge.judge(
    "The capital of France is Paris.",
    "Paris is the capital of France.",
    "factual_accuracy"
).await?;

println!("Score: {:.2}, Verdict: {:?}", verdict.score, verdict.verdict);
println!("Reasoning: {}", verdict.reasoning);
```

The judge attempts function-calling (response schema) first, then falls back to prompting for JSON with a lenient parser that handles raw JSON, markdown fences, and embedded JSON in prose.

`Evaluator::set_structured_judge` runs the judge on the last turn's expected and actual responses. A `fail` verdict, a judge error, or a missing agent response fails the case; `pass` and `partial` verdicts record the score without failing it.

### Rubric-Graded Outcomes

`OutcomeGrader` grades one deliverable against a rubric of independently gradeable criteria at
run time, in a context of its own: its single request holds the task, the numbered criteria and
the deliverable, never the history of the agent that produced it. It returns an `OutcomeGrade`
with a `CriterionGrade` (pass or fail, with feedback) per criterion. The reply's schema has one
required key per criterion, and a reply that leaves a verdict out is asked for once more.

```rust,no_run
use std::sync::Arc;

use adk_eval::{OutcomeGrader, RubricConfig};

async fn grade(model: Arc<dyn adk_core::Llm>) -> adk_core::Result<()> {
    let rubric = RubricConfig::from_markdown(
        "- Names the product, Ferris Notes\n- States the monthly price\n- At most 60 words",
    );
    let grade = OutcomeGrader::new(model)
        .grade("Write a launch blurb", "Ferris Notes keeps your notes in sync.", &rubric)
        .await?;
    println!("{} of {} pass", grade.passed(), grade.criteria.len());
    if !grade.satisfied() {
        println!("{}", grade.feedback()); // "- FAILED: States the monthly price\n  Feedback: …"
    }
    Ok(())
}
```

`RubricCheckAgent` turns the grader into a loop condition: placed after the agent that produces
the deliverable in a `LoopAgent`, it grades each attempt, yields the failed criteria and their
feedback for the next attempt, and escalates once every criterion passes or its cap is reached.

```rust,no_run
use std::sync::Arc;

use adk_agent::{LlmAgentBuilder, LoopAgent};
use adk_eval::{RubricCheckAgent, RubricConfig};

fn blurb_loop(model: Arc<dyn adk_core::Llm>) -> adk_core::Result<LoopAgent> {
    let writer = LlmAgentBuilder::new("writer")
        .instruction("Write the product blurb the user asks for.")
        .model(model.clone())
        .output_key("draft")
        .build()?;
    let rubric = RubricConfig::from_criteria(["Names the product", "States the monthly price"]);
    let check = RubricCheckAgent::new("rubric_check", model, rubric)
        .with_deliverable_key("draft")
        .with_max_iterations(3);
    Ok(LoopAgent::new("blurb", vec![Arc::new(writer), Arc::new(check)]))
}
```

| Behaviour | Detail |
|---|---|
| Deliverable | session state `with_deliverable_key(key)` (the writer's `output_key`), else the latest model reply |
| Task | `with_task(text)`, else the invocation's user message |
| Cap | `with_max_iterations(n)`: default 3 (`DEFAULT_OUTCOME_ITERATIONS`), at most 20 (`MAX_OUTCOME_ITERATIONS`); attempts count within one invocation; any other value fails the run with `eval.outcome.invalid_cap` |
| Result | `{invocationId, iteration, maxIterations, outcome, grade}` in state key `rubric_check` (`with_output_key`); `outcome` is `satisfied`, `needs_revision` or `max_iterations_reached` |
| Budget | The grading call runs in the run's `ModelCallScope`, so it counts against the run budget and spend ledger |
| Fail closed | A criterion without a verdict in either of two replies fails; two replies with no readable JSON fail every criterion; no deliverable fails every criterion without a model call |

`Rubric`'s `weight` and `levels` apply to scored rubric evaluation, not to pass/fail grading.
The harness grades goals with the same grader; see
[Rubric-graded goals](../harness/plan-and-goals.md#rubric-graded-goals).

### Decision Calibration

A decision model's confidence means what its calibration says it means. `CalibrationRun` sends
labelled examples to a `DecisionModel`, compares each labelled answer with its label, and
chooses a threshold per question; `CalibrationReport::write` stores the thresholds in an
`adk_core::ThresholdStore`, and `adk_core::ThresholdedDecisionModel` marks every answer below
its stored threshold `Unsure`.

| Step | Behaviour |
|------|-----------|
| Examples | `CalibrationExample::new(request).with_label(question, label)`: a boolean labels a binary question or a choice among boolean options, an option or level label a choice or score question. Every label is checked before the first request: one that names no question, or does not fit its kind, fails the run with `EvalError::ConfigError` and nothing is sent |
| Failed requests | An example whose request fails is listed in `CalibrationReport::failed` (`FailedExample`: index, error code and message) and the run goes on with the next one; a budget, spend-cap or kill-switch refusal ends the run with `EvalError::Refused`, and a run in which every request fails returns the first error |
| Right answers | A binary answer is right when `p_true >= 0.5` matches its label; a choice or score answer when its most likely option or level is the label |
| Key | `adk_core::ThresholdKey`: the receipt's provider, the served model (or the requested one), the question fingerprint and the batch fingerprint — SHA-256 over the ordered question fingerprints. The instructions and the state are not in the key, and a model alias keeps its key across a provider's model update, so calibrate again when either changes ([Calibration thresholds](../core/core.md#calibration-thresholds)) |
| Reliability curve | `with_bins` equal-width confidence bins (default 10), each with its count, correct answers and mean confidence |
| Threshold | The lowest observed confidence at which the answers at or above it are right at least `with_target_accuracy` of the time (default 0.9); none with fewer than `with_min_samples` answers (default 20) or when no confidence reaches the target |
| Provenance | A threshold records the confidence kind and readout it was tuned on, and applies only to answers of the same kind and readout; one question answered with two kinds fails the run with `EvalError::ScoringError` |
| Storage | Nothing is stored until `CalibrationReport::write`; a question without a stored threshold stays `Answered`, never `Unsure` |

```rust,no_run
use std::sync::Arc;

use adk_core::{
    DecisionModel, DecisionRequest, InMemoryThresholdStore, NamedQuestion, Part, QuestionKind,
    ThresholdedDecisionModel,
};
use adk_eval::{CalibrationExample, CalibrationRun};

async fn calibrate(
    model: Arc<dyn DecisionModel>,
    transcripts: Vec<(String, bool)>,
) -> adk_eval::Result<ThresholdedDecisionModel> {
    let examples = transcripts.into_iter().map(|(text, is_command)| {
        let request = DecisionRequest::new("gpt-6-luna")
            .with_state(Part::text_part(text))
            .with_question(NamedQuestion::new(
                "is_command",
                "Is the speaker asking the assistant to act now?",
                QuestionKind::binary(),
            ));
        CalibrationExample::new(request).with_label("is_command", is_command)
    });
    let report = CalibrationRun::new(model.clone())
        .with_examples(examples)
        .with_target_accuracy(0.95)
        .run()
        .await?;
    for question in &report.questions {
        println!("{}: {:?} covering {:.0}%", question.name, question.threshold, question.coverage * 100.0);
    }

    let store = Arc::new(InMemoryThresholdStore::new());
    report.write(store.as_ref()).await?;
    Ok(ThresholdedDecisionModel::new(model, store))
}
```

### Cost and Latency Tracking

Track token usage and compute estimated dollar costs per evaluation:

```rust
use adk_eval::{CostTracker, CostMetrics};

let tracker = CostTracker::new();  // Uses default pricing tables

// Compute cost for a known model
let cost = tracker.compute_cost("claude-sonnet-5-5", 2000, 800);
// → Some(0.012)

// Extract metrics from event streams
let metrics = tracker.extract_metrics(&events, duration);
println!("Tokens: {}, Latency: {}ms", metrics.total_tokens, metrics.latency_ms);
```

### Execution Trace Analysis

Detect redundant tool calls, execution loops, and compute efficiency scores:

```rust
use adk_eval::{TraceAnalyzer, TraceAnalysis};

let analyzer = TraceAnalyzer::new();
let analysis = analyzer.analyze(&events);

println!("Efficiency: {:.1}%", analysis.efficiency_score * 100.0);
for diag in &analysis.diagnostics {
    println!("  [{:?}] {}", diag.pattern_type, diag.description);
}
```

### Regression Baselines

Save evaluation metrics as baselines and detect quality regressions:

```rust
use adk_eval::BaselineStore;

let store = BaselineStore::new(".eval-baseline.json");

// Save current metrics (metric name → case id → score)
store.save("my_eval_set", &metrics)?;

// On next run, check for regressions
let regressions = store.check_regressions(&current_metrics, 0.05)?;
for reg in &regressions {
    match reg.current_value {
        Some(current) => println!("REGRESSION: {} [{}] dropped from {:.3} to {:.3}",
            reg.metric_name, reg.case_id, reg.baseline_value, current),
        None => println!("REGRESSION: {} [{}] has no score in this run",
            reg.metric_name, reg.case_id),
    }
}
```

Every metric and case recorded in the baseline must have a score in the current run. A case that errored or did not run has no scores, so it is reported as a regression with `current_value: None`.

Baselines from [repeated runs](#repeated-runs-and-flakiness) (`MultiRunReport::baseline_metrics`) hold mean scores and a `pass_rate` metric per case, so a drop in pass rate is a regression like a drop in score.

A missing baseline file is an error (`EvalError::BaselineError`), not an empty list, so a mistyped path or an uncommitted baseline cannot pass the gate. Save one with `BaselineStore::save` first.

### CI Output (JUnit XML)

Generate JUnit XML for native CI integration (GitHub Actions, Jenkins, GitLab CI):

```rust
use adk_eval::JunitReporter;  // requires `ci-helpers` feature

let xml = JunitReporter::generate(&report, "my_eval_suite")?;
std::fs::write("test-results.xml", xml)?;
```

### Human Annotation Workflow

Export cases for human review and import verdicts back:

```rust
use adk_eval::AnnotationStore;

// Export cases for annotation
AnnotationStore::export(&cases, &results, "review.jsonl")?;

// After human review, import back
let (records, warnings) = AnnotationStore::import("review.jsonl", &valid_ids)?;
```

### A/B Agent Comparison

Compare two agents with statistical significance testing:

```rust
use adk_eval::{AbComparator, ab_comparator::wilcoxon_signed_rank};

// Requires `statistics` feature
let comparator = AbComparator::new(evaluator);
let report = comparator.compare(agent_a, agent_b, &eval_cases).await?;

for cmp in &report.criteria_comparisons {
    println!("{}: A={:.3} B={:.3} p={:.4} significant={}",
        cmp.criterion, cmp.agent_a_mean, cmp.agent_b_mean,
        cmp.p_value, cmp.significant);
}
```

### Auto-Generated Test Cases

Generate evaluation cases from descriptions (via LLM) or production event logs:

```rust
use adk_eval::{TestGenerator, GeneratorConfig};

let generator = TestGenerator::with_config(model, GeneratorConfig {
    cases_per_description: 5,
    include_tool_expectations: true,
});

// From natural language
let cases = generator.generate_from_description(
    "A weather assistant that looks up forecasts by city"
).await?;

// From production events (no LLM needed)
let cases = generator.generate_from_events(&production_events)?;
```

### Multi-Turn Conversation Metrics

Evaluate extended conversations on four dimensions:

```rust
use adk_eval::{ConversationScorer, ConversationScorerConfig};

let scorer = ConversationScorer::new(judge);
let metrics = scorer.score(&conversation, "Help user plan a trip").await?;

println!("Context retention: {:.2}", metrics.context_retention);
println!("Goal completion:   {:.2}", metrics.goal_completion);
println!("Coherence:         {:.2}", metrics.coherence);
println!("Topic drift:       {:.2}", metrics.topic_drift);
```

### Embedding-Based Semantic Similarity

Measure meaning preservation using vector embeddings (requires `embedding` feature):

```rust
use adk_eval::EmbeddingScorer;

let scorer = EmbeddingScorer::new(embedding_provider);
let score = scorer.score("expected text", "actual text").await?;
// Returns 0.0–1.0 cosine similarity
```

### Feature Flags

| Feature | Dependency | Capability |
|---------|-----------|------------|
| `embedding` | `adk-memory` | Embedding-based semantic similarity |
| `ci-helpers` | `quick-xml` | JUnit XML report generation |
| `statistics` | `libm` | Wilcoxon signed-rank test for A/B comparison |
| `experiments` | `libm` | `ExperimentAnalyzer`: sequential analysis of web experiments with guardrails; see [Web Experiments](experiments.md) |

All other features (structured judge, cost tracker, trace analyzer, baselines, ledger statistics, annotations, test generator, conversation scorer) work without any additional feature flags.

## Running Evaluations in CI

Run eval sets from an integration test, where the agent under test is constructed. The test fails when any case fails or any baseline metric regresses, and writes JUnit XML for the CI test reporter.

```toml
[dev-dependencies]
adk-core = "3.1.0"
adk-eval = { version = "3.1.0", features = ["ci-helpers"] }
tokio = { version = "1", features = ["macros", "rt"] }
```

```rust
// tests/eval.rs
use std::collections::HashMap;
use std::sync::Arc;

use adk_core::Agent;
use adk_eval::{BaselineStore, EvaluationConfig, EvaluationCriteria, Evaluator, JunitReporter};

/// Builds the agent under test the same way the application does.
fn build_agent() -> Arc<dyn Agent> {
    my_app::build_weather_agent()
}

#[tokio::test]
async fn weather_agent_meets_its_eval_set() {
    let evaluator = Evaluator::new(EvaluationConfig::with_criteria(
        EvaluationCriteria::exact_tools().with_response_similarity(0.8),
    ));
    let report = evaluator
        .evaluate_file(build_agent(), "tests/weather_agent.test.json")
        .await
        .expect("eval set loads");

    let xml = JunitReporter::generate(&report, "weather_agent").expect("JUnit XML renders");
    std::fs::write("target/eval-results.xml", xml).expect("JUnit XML is written");

    // Metric name → case id → score. Errored cases have no scores and so regress.
    let mut metrics: HashMap<String, HashMap<String, f64>> = HashMap::new();
    for result in &report.results {
        for (metric, score) in &result.scores {
            metrics.entry(metric.clone()).or_default().insert(result.eval_id.clone(), *score);
        }
    }
    let store = BaselineStore::new("tests/.eval-baseline.json");
    if std::env::var_os("SAVE_EVAL_BASELINE").is_some() {
        store.save("weather_agent", &metrics).expect("baseline is saved");
    }
    let regressions = store.check_regressions(&metrics, 0.05).expect("baseline exists and is readable");

    assert!(report.all_passed(), "{}", report.format_summary());
    assert!(regressions.is_empty(), "regressions: {regressions:#?}");
}
```

1. Run `SAVE_EVAL_BASELINE=1 cargo test --test eval` once and commit `tests/.eval-baseline.json`.
2. Run `cargo test --test eval` in CI and publish `target/eval-results.xml` with the CI test reporter.

### Running an Agent Binary with `cargo adk eval`

`cargo adk eval` cannot construct a Rust agent, so it runs your agent as a separate process and talks to it over a line protocol. `--agent-cmd` starts the process once per run; the CLI writes one JSON request per turn to its stdin and reads one JSON response from its stdout.

| Direction | Line |
|-----------|------|
| Request (stdin) | `{"case_id": "current_weather", "turn": 0, "user_text": "Weather in Nairobi?", "session_id": "…"}` |
| Response (stdout) | `{"text": "Sunny, 24°C.", "tool_calls": [{"name": "get_weather", "args": {"city": "Nairobi"}}]}` |
| Error response (stdout) | `{"error": "model quota exhausted"}` |

- **`turn`** is the zero-based index of the turn within the case.
- **`session_id`** is the same for every turn of a case and different for each case, so key conversation state by it.
- **stdout** carries protocol lines only; write logs to stderr, which the CLI passes through.
- **Failures** — an `error` response, an invalid line, an exited process, or no answer within `--turn-timeout` — fail the case with an `execution` failure. After any failure other than an `error` response, the CLI starts a new process for the next request.

```bash
cargo adk eval tests/ --agent-cmd "target/release/eval_agent" --check-regression --format junit --output results.xml
```

| Flag | Meaning | Default |
|------|---------|---------|
| `--agent-cmd` | Command that starts the agent, run with `sh -c` (`cmd /C` on Windows) | Required |
| `--criteria` | `EvaluationCriteria` JSON file | `tool_trajectory_score` 1.0 and `response_similarity` 0.8 |
| `--judge-model` | Judge for LLM-judged criteria: `gemini-*` (`GOOGLE_API_KEY` or `GEMINI_API_KEY`), `claude-*` (`ANTHROPIC_API_KEY`), or `gpt-*`/`o1`/`o3`/`o4` (`OPENAI_API_KEY`) | None; LLM-judged criteria are refused without it |
| `--save-baseline` | Save this run's scores; refused when a case did not run to completion | Off |
| `--check-regression` | Compare against the baseline; a missing baseline is an error | Off |
| `--baseline` | Baseline file | `.eval-baseline.json` in the eval set's directory |
| `--tolerance` | Largest score drop that is not a regression | `0.05` |
| `--format` | `table`, `json`, or `junit` | `table` |
| `--output` | Write the report to a file instead of stdout | stdout |
| `--turn-timeout` | Seconds to wait for each response | `300` |
| `--num-runs` | Run the eval sets this many times and report each case's pass rate, score statistics and flakiness | `1` |
| `--min-pass-rate` | Fraction of runs, from 0.0 to 1.0, a case must pass | `1.0` (every run) |
| `--judge-max-calls` | Most `--judge-model` calls across every run; the evaluation stops when they are spent | Unlimited |
| `--judge-max-cost-usd` | Most `--judge-model` spend in US dollars across every run | Unlimited |

The command exits with status 0 only when every case reached the minimum pass rate, every run completed, and no score regressed.

With `--num-runs` above 1, the table lists each case's passed runs, pass rate and verdict (`PASS`, `PASS (flaky)`, `FAIL (flaky)` or `FAIL`), then the mean, standard deviation, minimum and maximum of each criterion; `--format json` writes one `MultiRunReport` per eval set, and `--format junit` one test case per eval case, failing below the minimum pass rate. A baseline saved by `--save-baseline` holds each criterion's mean score and a `pass_rate` per case, and `--check-regression` reports a drop in either. Judge calls are counted across every run and printed after the report (`judge: 9 model call(s), 2982 tokens, $0.0007`); when `--judge-max-calls` or `--judge-max-cost-usd` is spent, the evaluation stops, keeps the runs that completed, and exits non-zero.

```bash
cargo adk eval tests/ --agent-cmd "target/release/eval_agent" --num-runs 5 --min-pass-rate 0.8 \
  --judge-model claude-haiku-5-5 --judge-max-calls 100 --check-regression
```

A criteria file that sets no threshold, or sets `custom` criteria, which `Evaluator` does not score, is refused before any case runs.

A Rust agent binary that speaks the protocol, built from the same agent as the application:

```toml
[dependencies]
adk-rust = "3.1.0"
anyhow = "1"
serde_json = "1"
tokio = { version = "1", features = ["io-std", "io-util", "macros", "rt-multi-thread"] }
```

```rust
// src/bin/eval_agent.rs
use std::collections::HashMap;
use std::sync::Arc;

use adk_rust::futures::StreamExt;
use adk_rust::prelude::*;
use adk_rust::session::{CreateRequest, SessionService};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let agent = LlmAgentBuilder::new("weather_agent")
        .model(Arc::new(GeminiModel::new(&api_key, "gemini-3.8-flash")?))
        .instruction("You answer weather questions.")
        .build()?;
    let sessions = Arc::new(InMemorySessionService::new());
    let runner = Runner::builder()
        .app_name("eval")
        .agent(Arc::new(agent))
        .session_service(sessions.clone())
        .build()?;

    // Each eval case has its own session_id; give each one its own runner session.
    let mut runner_sessions: HashMap<String, String> = HashMap::new();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let request: Value = serde_json::from_str(&line)?;
        let eval_session = request["session_id"].as_str().unwrap_or_default().to_string();
        let session_id = match runner_sessions.get(&eval_session) {
            Some(session_id) => session_id.clone(),
            None => {
                let session = sessions
                    .create(CreateRequest {
                        app_name: "eval".to_string(),
                        user_id: "eval".to_string(),
                        session_id: None,
                        state: HashMap::new(),
                    })
                    .await?;
                let session_id = session.id().to_string();
                runner_sessions.insert(eval_session, session_id.clone());
                session_id
            }
        };

        let input = Content::new("user").with_text(request["user_text"].as_str().unwrap_or_default());
        let response = match run_turn(&runner, &session_id, input).await {
            Ok((text, tool_calls)) => json!({ "text": text, "tool_calls": tool_calls }),
            Err(error) => json!({ "error": error.to_string() }),
        };
        stdout.write_all(format!("{response}\n").as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(())
}

/// Runs one turn, returning the final text and the tool calls the model made.
async fn run_turn(runner: &Runner, session_id: &str, input: Content) -> Result<(String, Vec<Value>)> {
    let mut events = runner.run_str("eval", session_id, input).await?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    while let Some(event) = events.next().await {
        let event = event?;
        if event.llm_response.partial {
            continue;
        }
        for part in event.content().map(|content| content.parts.iter()).into_iter().flatten() {
            if let Some(chunk) = part.text() {
                text.push_str(chunk);
            }
            if let Part::FunctionCall { name, args, .. } = part {
                tool_calls.push(json!({ "name": name, "args": args }));
            }
        }
    }
    Ok((text, tool_calls))
}
```

The protocol is language-neutral. A Python agent needs only a read loop:

```python
#!/usr/bin/env python3
import json
import sys

for line in sys.stdin:
    request = json.loads(line)
    reply = {"text": f"You said: {request['user_text']}", "tool_calls": []}
    print(json.dumps(reply), flush=True)
```

### Gating on Ledger Drift with `cargo adk eval --ledger`

The agent kernel keeps a content-free activity ledger: one row per intent, tool call, approval, wake and similar event, with a timestamp, a duration and a hashed subject, never a payload. `adk_eval::ledger` holds the statistics over it as pure functions, with no I/O and no model, and `cargo adk eval --ledger` runs them over an exported ledger as a CI regression gate — for example over the ledger of a nightly scenario run, so a cost, latency or routine drift fails the build.

| Rule | Value |
|------|-------|
| Baseline | Median and MAD over the 28 days before the last 14, per dimension and day class (weekday, weekend) |
| Warm-up | 14 days with a value in the baseline window before a dimension can deviate |
| Comparison windows | The medians of the last 7 and the last 14 days; a day class deviates only when both windows do |
| Deviation | `\|recent − baseline median\| > max(2.5 × MAD, floor)`, a floor per dimension |
| Meaningful | Two dimensions deviating, or one deviating for 10 days running |
| Cooldown | 7 days per dimension after an observation includes it (`DriftState`); the gate does not apply it, so a regression keeps failing while it lasts |

The baseline window ends the day before the 14-day window starts, so a drift inside the comparison windows does not move the baseline it is measured against. The first possible deviation is therefore on the 28th day of a ledger.

**Export format.** One JSON object per line, camelCase, with the ledger's columns. Fields the gate does not know are ignored.

```json
{"ts":"2026-10-22T19:20:04+03:00","partition":"default","agent":"assistant","kind":"tool_call","effect":"read_only","durationMs":182,"subjectHash":"hmac-sha256:5f2c9a…","meta":{"attempt":1},"traceId":"4bf92f35…"}
```

| Field | Required | Content |
|-------|----------|---------|
| `ts` | Yes | RFC 3339 with an offset; the row's day and time of day are read in that offset, so export local time |
| `partition`, `agent` | Yes | Where the activity happened and which agent acted |
| `kind` | Yes | `intent`, `tool_call`, `approval`, `rejection`, `observation`, `wake`, `proposal`, or another kind |
| `effect` | No | The action's effect class, such as `read_only` |
| `durationMs` | No | How long the action took |
| `subjectHash` | No | An HMAC of the subject, never the subject |
| `meta` | No | A small object; its numeric values feed the statistics |
| `traceId` | No | The trace the row belongs to |

**Dimensions.** The gate derives one value per dimension per day with rows. A day without rows has no value, not zero.

| Dimension | Daily value | Default floor |
|-----------|-------------|---------------|
| `activity.first_minute` | Minute of the day of the first row | 45 |
| `activity.last_minute` | Minute of the day of the last row | 45 |
| `<kind>.count` | Rows of that kind; 0 on a day with rows of other kinds only | 0 |
| `<kind>.duration_ms` | Median `durationMs` of that kind's rows | 0 |
| `<kind>.meta.<key>` | Sum of that kind's numeric `meta` values under `key` | 0 |

```bash
cargo adk eval --ledger ledger.jsonl --floor tool_call.duration_ms=50
cargo adk eval --ledger ledger.jsonl --format json --output ledger-report.json
```

| Flag | Meaning | Default |
|------|---------|---------|
| `--ledger` | The export to check; takes the place of the eval-set path and `--agent-cmd` | — |
| `--floor` | `DIMENSION=VALUE`, repeatable; a dimension the export does not have is an error | The table above |
| `--format` | `table` or `json`; `junit` is refused | `table` |
| `--output` | Write the report to a file instead of stdout | stdout |

The command tests the export's last day and exits with status 0 when it has no meaningful deviation, and 1 when it has one. An export that cannot be parsed, has no rows, or is too short for any dimension to finish its warm-up — under 28 days — is an error, also status 1, so the gate cannot pass unchecked.

The report over six weeks whose last two weeks' weekdays finish two hours later with twice the tool calls, with `--floor tool_call.duration_ms=50` (rows abbreviated):

```text
Dimension                Class       Median        MAD  Threshold     Last 7    Last 14  Result
activity.last_minute     weekday     1052.5        2.3       45.0     1158.7     1158.8  DEVIATES (10 days)
tool_call.count          weekday        4.0        0.0        0.0        8.0        8.0  DEVIATES (10 days)
tool_call.duration_ms    weekday      192.2       12.2       50.0      201.5      193.2  ok

FAIL: meaningful deviation: activity.last_minute for 10 days, tool_call.count for 10 days
```

> **Note:** A floor of 0 leaves the threshold to the MAD alone. A dimension that does not vary — a scripted run's tool-call count — deviates on any change, which is what a regression gate wants; a noisy dimension whose baseline happens to be tight deviates on ordinary noise. Set a floor for noisy dimensions such as durations, in the dimension's own unit.

The same functions run in Rust, over an export or over daily series a caller aggregates itself:

```toml
[dependencies]
adk-eval = "3.1.0"
chrono = "0.4"
```

```rust
use std::collections::BTreeMap;

use adk_eval::ledger::{
    DailyValue, DeviationConfig, DriftState, assess, check_series, daily_series, parse_jsonl,
};
use chrono::NaiveDate;

/// Fails when an exported ledger's last day has a meaningful drift.
fn gate(export: &str) -> Result<(), Box<dyn std::error::Error>> {
    let series = daily_series(&parse_jsonl(export)?);
    let config = DeviationConfig::default().with_floor("tool_call.duration_ms", 50.0);
    if let Some(assessment) = assess(&series, &config) {
        for run in &assessment.runs {
            println!("{} has deviated for {} days", run.dimension, run.days);
        }
        if assessment.meaningful {
            return Err("meaningful drift".into());
        }
    }
    Ok(())
}

/// One daily tick: test today and carry the runs and cooldowns to the next tick.
fn tick(
    state: &DriftState,
    series: &BTreeMap<String, Vec<DailyValue>>,
    today: NaiveDate,
) -> DriftState {
    let report = check_series(series, today, &DeviationConfig::default());
    let step = state.advance(today, &report.deviating());
    for dimension in &step.observed {
        println!("observation: {dimension} differs from its baseline");
    }
    step.state
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    gate(&std::fs::read_to_string("ledger.jsonl")?)?;
    let today = NaiveDate::from_ymd_opt(2026, 10, 22).ok_or("invalid date")?;
    let _next = tick(&DriftState::default(), &BTreeMap::new(), today);
    Ok(())
}
```

## Best Practices

1. **Start Simple**: Begin with trajectory validation before adding semantic checks
2. **Use Representative Cases**: Test files should cover edge cases and common scenarios
3. **Calibrate Thresholds**: Start with lenient thresholds and tighten as agent improves
4. **Combine Criteria**: Use multiple criteria for comprehensive evaluation
5. **Version Test Files**: Keep test files in version control alongside agent code
6. **CI/CD Integration**: Run evaluations in CI to catch regressions
7. **Save Baselines**: Save a baseline after establishing a quality bar, then check for regressions in CI (see [Running Evaluations in CI](#running-evaluations-in-ci))
8. **Use Structured Judges**: Prefer `StructuredJudge` over plain LLM judge for machine-parseable results
9. **Track Costs**: Enable `CostTracker` to monitor efficiency regressions alongside quality
10. **Detect Loops**: Enable `TraceAnalyzer` to catch agents stuck in repetitive patterns

## Example

The `eval_showcase` example in [adk-playground](https://github.com/zavora-ai/adk-playground) is a complete
working example of every feature on this page.

---

**Previous**: [← A2A Protocol](../deployment/a2a.md) | **Next**: [Access Control →](../security/access-control.md)
