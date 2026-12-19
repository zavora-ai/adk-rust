//! Core evaluator implementation
//!
//! The Evaluator orchestrates test execution and applies evaluation criteria.

use crate::cost_tracker::CostTracker;
use crate::criteria::EvaluationCriteria;
use crate::error::Result;
use crate::llm_judge::LlmJudge;
use crate::report::{EvaluationReport, EvaluationResult, Failure, TurnResult};
use crate::schema::{EvalCase, SessionInput, TestFile, ToolUse, Turn};
use crate::scoring::{ResponseScorer, ToolTrajectoryScorer};
use crate::structured_judge::StructuredJudge;
use crate::trace_analyzer::TraceAnalyzer;

use adk_core::{
    Agent, BudgetTracker, Content, Event, Llm, ModelCallScope, RunConfig, SessionId, UserId,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "embedding")]
use crate::embedding_scorer::EmbeddingScorer;

/// Configuration for the evaluator
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvaluationConfig {
    /// Evaluation criteria to apply
    #[serde(default)]
    pub criteria: EvaluationCriteria,
    /// Whether to continue on failure
    #[serde(default)]
    pub continue_on_failure: bool,
    /// Maximum time per test case
    #[serde(default)]
    pub timeout_per_case: Option<Duration>,
    /// Number of retries for flaky tests
    #[serde(default)]
    pub retries: usize,
    /// Whether to collect detailed turn results
    #[serde(default = "default_true")]
    pub collect_turn_details: bool,
}

fn default_true() -> bool {
    true
}

impl EvaluationConfig {
    /// Create config with specific criteria
    pub fn with_criteria(criteria: EvaluationCriteria) -> Self {
        Self { criteria, ..Default::default() }
    }
}

/// The main evaluator struct
pub struct Evaluator {
    config: EvaluationConfig,
    tool_scorer: ToolTrajectoryScorer,
    response_scorer: ResponseScorer,
    llm_judge: Option<LlmJudge>,
    /// Optional structured judge for typed verdicts
    structured_judge: Option<Arc<StructuredJudge>>,
    /// Optional cost tracker for token usage and latency
    cost_tracker: Option<CostTracker>,
    /// Optional trace analyzer for detecting execution inefficiencies
    trace_analyzer: Option<TraceAnalyzer>,
    /// Optional embedding scorer for semantic similarity (requires `embedding` feature)
    #[cfg(feature = "embedding")]
    embedding_scorer: Option<Arc<EmbeddingScorer>>,
    /// Optional conversation scorer for multi-turn metrics
    conversation_scorer: Option<Arc<crate::conversation_scorer::ConversationScorer>>,
    /// Run configuration of every eval run, whose budget, spend ledger and kill switches
    /// also govern the judges
    run_config: Option<RunConfig>,
}

/// The agent judge calls are attributed to in the spend ledger.
pub const JUDGE_AGENT_NAME: &str = "eval-judge";

impl Evaluator {
    /// Create a new evaluator with default configuration
    pub fn new(config: EvaluationConfig) -> Self {
        let tool_scorer = if let Some(tc) = &config.criteria.tool_trajectory_config {
            ToolTrajectoryScorer::with_config(tc.clone())
        } else {
            ToolTrajectoryScorer::new()
        };

        let response_scorer = if let Some(rc) = &config.criteria.response_match_config {
            ResponseScorer::with_config(rc.clone())
        } else {
            ResponseScorer::new()
        };

        Self {
            config,
            tool_scorer,
            response_scorer,
            llm_judge: None,
            structured_judge: None,
            cost_tracker: None,
            trace_analyzer: None,
            #[cfg(feature = "embedding")]
            embedding_scorer: None,
            conversation_scorer: None,
            run_config: None,
        }
    }

    /// Create an evaluator with an LLM judge for semantic matching and rubric evaluation
    pub fn with_llm_judge(config: EvaluationConfig, judge_model: Arc<dyn Llm>) -> Self {
        let tool_scorer = if let Some(tc) = &config.criteria.tool_trajectory_config {
            ToolTrajectoryScorer::with_config(tc.clone())
        } else {
            ToolTrajectoryScorer::new()
        };

        let response_scorer = if let Some(rc) = &config.criteria.response_match_config {
            ResponseScorer::with_config(rc.clone())
        } else {
            ResponseScorer::new()
        };

        Self {
            config,
            tool_scorer,
            response_scorer,
            llm_judge: Some(LlmJudge::new(judge_model)),
            structured_judge: None,
            cost_tracker: None,
            trace_analyzer: None,
            #[cfg(feature = "embedding")]
            embedding_scorer: None,
            conversation_scorer: None,
            run_config: None,
        }
    }

    /// Set the LLM judge model
    pub fn set_llm_judge(&mut self, judge_model: Arc<dyn Llm>) {
        self.llm_judge = Some(LlmJudge::new(judge_model));
    }

    /// Sets the LLM judge itself, such as one that
    /// [asks a decision model](LlmJudge::with_decision_model) or carries an
    /// [`LlmJudgeConfig`](crate::LlmJudgeConfig).
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use adk_core::{DecisionModel, Llm};
    /// use adk_eval::{EvaluationConfig, Evaluator, LlmJudge};
    ///
    /// fn evaluator(model: Arc<dyn Llm>, decisions: Arc<dyn DecisionModel>) -> Evaluator {
    ///     let mut evaluator = Evaluator::new(EvaluationConfig::default());
    ///     evaluator.set_judge(LlmJudge::new(model).with_decision_model(decisions));
    ///     evaluator
    /// }
    /// ```
    pub fn set_judge(&mut self, judge: LlmJudge) {
        self.llm_judge = Some(judge);
    }

    /// Check if LLM judge is available
    pub fn has_llm_judge(&self) -> bool {
        self.llm_judge.is_some()
    }

    /// Set the structured judge for typed verdict evaluation
    pub fn set_structured_judge(&mut self, judge: Arc<StructuredJudge>) {
        self.structured_judge = Some(judge);
    }

    /// Set the cost tracker for token usage and latency metrics
    pub fn set_cost_tracker(&mut self, tracker: CostTracker) {
        self.cost_tracker = Some(tracker);
    }

    /// Set the trace analyzer for execution inefficiency detection
    pub fn set_trace_analyzer(&mut self, analyzer: TraceAnalyzer) {
        self.trace_analyzer = Some(analyzer);
    }

    /// Set the embedding scorer for semantic similarity (requires `embedding` feature)
    #[cfg(feature = "embedding")]
    pub fn set_embedding_scorer(&mut self, scorer: Arc<EmbeddingScorer>) {
        self.embedding_scorer = Some(scorer);
    }

    /// Set the conversation scorer for multi-turn metrics
    pub fn set_conversation_scorer(
        &mut self,
        scorer: Arc<crate::conversation_scorer::ConversationScorer>,
    ) {
        self.conversation_scorer = Some(scorer);
    }

    /// Meters the evaluation: every eval run uses `config`, and the judges' calls count
    /// against its budget and spend ledger and stop when one of its kill switches is frozen.
    ///
    /// A [`RunConfig::budget`] without a [`budget_tracker`](RunConfig::budget_tracker)
    /// becomes one tracker shared by every run and judge call of the evaluation, so the
    /// budget bounds the whole evaluation rather than each run. Judge spend is attributed
    /// to the agent [`JUDGE_AGENT_NAME`] under the case's app name.
    ///
    /// A run or judge call the budget, the spend ledger or a kill switch refuses stops the
    /// evaluation with [`EvalError::Refused`](crate::EvalError::Refused); it never counts
    /// as a failed case.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{GovernanceControl, RunBudget, RunConfig};
    /// use adk_eval::{EvaluationConfig, EvaluationCriteria, Evaluator};
    ///
    /// let kill_switch = GovernanceControl::new();
    /// let mut evaluator = Evaluator::new(EvaluationConfig::with_criteria(
    ///     EvaluationCriteria::exact_tools(),
    /// ));
    /// evaluator.set_run_config(
    ///     RunConfig::builder()
    ///         .budget(RunBudget::new().max_model_calls(200))
    ///         .governance(kill_switch.clone())
    ///         .build(),
    /// );
    /// assert!(evaluator.run_config().unwrap().budget_tracker.is_some());
    /// ```
    pub fn set_run_config(&mut self, mut config: RunConfig) {
        if config.budget_tracker.is_none()
            && let Some(budget) = config.budget.clone()
        {
            config.budget_tracker = Some(Arc::new(BudgetTracker::new(budget)));
        }
        self.run_config = Some(config);
    }

    /// The run configuration set with [`set_run_config`](Self::set_run_config).
    pub fn run_config(&self) -> Option<&RunConfig> {
        self.run_config.as_ref()
    }

    /// The scope judge calls for a case of `app_name` meter against.
    fn judge_scope(&self, app_name: &str) -> Option<ModelCallScope> {
        self.run_config
            .as_ref()
            .map(|config| ModelCallScope::for_run(config, app_name, JUDGE_AGENT_NAME))
    }

    /// Fails with [`EvalError::Refused`](crate::EvalError::Refused) when a kill switch of
    /// the run config is frozen or its budget is spent, before anything is sent.
    pub(crate) fn check_allowed(&self) -> Result<()> {
        let Some(config) = &self.run_config else { return Ok(()) };
        config.check_governance().map_err(|e| crate::error::EvalError::Refused(Box::new(e)))?;
        if let Some(tracker) = &config.budget_tracker {
            tracker.check().map_err(|e| crate::error::EvalError::Refused(Box::new(e.into())))?;
            if tracker.remaining().max_model_calls == Some(0) {
                let usage = tracker.usage();
                return Err(crate::error::EvalError::Refused(Box::new(adk_core::AdkError::new(
                    adk_core::ErrorComponent::Eval,
                    adk_core::ErrorCategory::ResourceExhausted,
                    "budget.model_calls",
                    format!(
                        "budget exhausted: {} model calls used, none left for the evaluation",
                        usage.model_calls
                    ),
                ))));
            }
        }
        Ok(())
    }

    /// Check if a structured judge is configured
    pub fn has_structured_judge(&self) -> bool {
        self.structured_judge.is_some()
    }

    /// Check if a cost tracker is configured
    pub fn has_cost_tracker(&self) -> bool {
        self.cost_tracker.is_some()
    }

    /// Check if a trace analyzer is configured
    pub fn has_trace_analyzer(&self) -> bool {
        self.trace_analyzer.is_some()
    }

    /// Check if an embedding scorer is configured (requires `embedding` feature)
    #[cfg(feature = "embedding")]
    pub fn has_embedding_scorer(&self) -> bool {
        self.embedding_scorer.is_some()
    }

    /// Check if a conversation scorer is configured
    pub fn has_conversation_scorer(&self) -> bool {
        self.conversation_scorer.is_some()
    }

    /// Fails when no criterion that can score a case is configured.
    fn check_criteria(&self) -> Result<()> {
        #[cfg(feature = "embedding")]
        let embedding = self.embedding_scorer.is_some();
        #[cfg(not(feature = "embedding"))]
        let embedding = false;
        if let Some(vision) = &self.config.criteria.vision {
            vision.validate().map_err(crate::error::EvalError::ConfigError)?;
        }
        if !self.config.criteria.custom.is_empty() {
            tracing::warn!(
                eval.custom_criteria = self.config.criteria.custom.len(),
                "custom criteria are not scored by the evaluator"
            );
        }
        if self.config.criteria.has_criteria() || self.structured_judge.is_some() || embedding {
            return Ok(());
        }
        Err(crate::error::EvalError::ConfigError(
            "no evaluation criteria are configured, so no case can pass or fail; set a \
             threshold in EvaluationCriteria (custom criteria are not scored by the \
             evaluator) or attach a structured judge"
                .to_string(),
        ))
    }

    /// Evaluate a test file against an agent
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be loaded or has no eval cases.
    pub async fn evaluate_file(
        &self,
        agent: Arc<dyn Agent>,
        path: impl AsRef<Path>,
    ) -> Result<EvaluationReport> {
        let test_file = TestFile::load(path)?;
        self.evaluate_test_file(agent, &test_file).await
    }

    /// Evaluate a TestFile struct
    ///
    /// A case that cannot run (no turns, or an agent error) is reported as a failed case
    /// with an `execution` failure.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ConfigError`](crate::EvalError::ConfigError) when the file has
    /// no eval cases or the evaluator has no criteria, since the report would otherwise
    /// read as a pass, and [`EvalError::Refused`](crate::EvalError::Refused) when the
    /// [run config](Self::set_run_config)'s budget, spend ledger or kill switch stops the
    /// evaluation.
    pub async fn evaluate_test_file(
        &self,
        agent: Arc<dyn Agent>,
        test_file: &TestFile,
    ) -> Result<EvaluationReport> {
        self.check_test_file(test_file)?;
        self.run_test_file(agent, test_file, self.config.continue_on_failure).await
    }

    /// Runs a test file `config.num_runs` times and summarises each case's pass rate,
    /// score statistics and flakiness ([`MultiRunReport`](crate::MultiRunReport)).
    ///
    /// Every run evaluates every case, whatever
    /// [`continue_on_failure`](EvaluationConfig::continue_on_failure) says, each case in a
    /// fresh session. The same agent instance serves every run.
    ///
    /// When the [run config](Self::set_run_config)'s budget, spend ledger or kill switch
    /// refuses a run or a judge call, the runs stop: the report keeps the runs that
    /// completed and says why in [`stopped`](crate::MultiRunReport::stopped), and
    /// [`all_passed`](crate::MultiRunReport::all_passed) is `false`.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ConfigError`](crate::EvalError::ConfigError) when the file has
    /// no eval cases or the evaluator has no criteria.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use adk_core::Agent;
    /// use adk_eval::{EvaluationConfig, EvaluationCriteria, Evaluator, MultiRunConfig, TestFile};
    ///
    /// async fn three_runs(agent: Arc<dyn Agent>, file: &TestFile) -> adk_eval::Result<()> {
    ///     let evaluator = Evaluator::new(EvaluationConfig::with_criteria(
    ///         EvaluationCriteria::exact_tools(),
    ///     ));
    ///     let report = evaluator.evaluate_test_file_runs(agent, file, &MultiRunConfig::new(3)?).await?;
    ///     println!("{}", report.format_summary());
    ///     Ok(())
    /// }
    /// ```
    pub async fn evaluate_test_file_runs(
        &self,
        agent: Arc<dyn Agent>,
        test_file: &TestFile,
        config: &crate::multi_run::MultiRunConfig,
    ) -> Result<crate::multi_run::MultiRunReport> {
        self.check_test_file(test_file)?;
        let mut runs = Vec::with_capacity(config.num_runs);
        let mut stopped = None;
        for run in 0..config.num_runs {
            match self.run_test_file(agent.clone(), test_file, true).await {
                Ok(report) => {
                    tracing::info!(
                        eval.set = %test_file.eval_set_id,
                        eval.run = run + 1,
                        eval.runs = config.num_runs,
                        eval.passed = report.summary.passed,
                        eval.failed = report.summary.failed,
                        "eval run completed"
                    );
                    runs.push(report);
                }
                Err(e) if e.is_refusal() => {
                    tracing::warn!(
                        eval.set = %test_file.eval_set_id,
                        eval.run = run + 1,
                        error = %e,
                        "eval runs stopped by a refusal"
                    );
                    stopped = Some(format!("run {} of {}: {e}", run + 1, config.num_runs));
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        let report = crate::multi_run::MultiRunReport::from_runs(
            &test_file.eval_set_id,
            config.num_runs,
            config.min_pass_rate,
            runs,
        );
        Ok(match stopped {
            Some(reason) => report.with_stopped(reason),
            None => report,
        })
    }

    /// Loads a test file and runs it `config.num_runs` times
    /// ([`evaluate_test_file_runs`](Self::evaluate_test_file_runs)).
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be loaded, has no eval cases, or the
    /// evaluator has no criteria.
    pub async fn evaluate_file_runs(
        &self,
        agent: Arc<dyn Agent>,
        path: impl AsRef<Path>,
        config: &crate::multi_run::MultiRunConfig,
    ) -> Result<crate::multi_run::MultiRunReport> {
        let test_file = TestFile::load(path)?;
        self.evaluate_test_file_runs(agent, &test_file, config).await
    }

    /// Refuses a test file without cases and an evaluator without criteria.
    fn check_test_file(&self, test_file: &TestFile) -> Result<()> {
        if test_file.eval_cases.is_empty() {
            return Err(crate::error::EvalError::ConfigError(format!(
                "test file '{}' has no eval cases; add at least one case to evaluate",
                test_file.eval_set_id
            )));
        }
        self.check_criteria()
    }

    /// Evaluates the cases of `test_file` once, stopping at the first failed case unless
    /// `continue_on_failure`, and at the first refusal.
    async fn run_test_file(
        &self,
        agent: Arc<dyn Agent>,
        test_file: &TestFile,
        continue_on_failure: bool,
    ) -> Result<EvaluationReport> {
        let started_at = chrono::Utc::now();
        let run_id = format!("{}_{}", test_file.eval_set_id, uuid::Uuid::new_v4());
        let mut results = Vec::new();

        for eval_case in &test_file.eval_cases {
            let result = self.evaluate_case(agent.clone(), eval_case).await;

            match result {
                Ok(r) => {
                    let passed = r.passed;
                    results.push(r);
                    if !passed && !continue_on_failure {
                        break;
                    }
                }
                Err(e) if e.is_refusal() => return Err(e),
                Err(e) => {
                    // Create a failed result for the error
                    results.push(EvaluationResult::failed(
                        &eval_case.eval_id,
                        HashMap::new(),
                        vec![Failure::new(
                            "execution",
                            Value::Null,
                            Value::String(e.to_string()),
                            0.0,
                            1.0,
                        )],
                        Duration::from_secs(0),
                    ));
                    if !continue_on_failure {
                        break;
                    }
                }
            }
        }

        Ok(EvaluationReport::new(&run_id, results, started_at))
    }

    /// Evaluate a single test case
    ///
    /// The turns run in order through one session of an in-memory session service, so
    /// each turn sees the conversation history of the turns before it, as it would in a
    /// [`Runner`]. The session is created from the case's
    /// [`session_input`](EvalCase::session_input): its `app_name` and `user_id` (default
    /// `eval_app` and `eval_user` when empty) and its initial `state`.
    ///
    /// Each criterion's case score is the arithmetic mean of its per-turn scores. Cost
    /// and trace analysis use the events from every turn of this run.
    ///
    /// A case passes only when at least one criterion was evaluated and none failed. A case
    /// that no configured criterion applies to (for example `semantic_match_score` with no
    /// expected response in any turn) fails with a `not_evaluated` failure.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ConfigError`](crate::EvalError::ConfigError) when the case has
    /// no turns or the evaluator has no criteria,
    /// [`EvalError::Refused`](crate::EvalError::Refused) when the
    /// [run config](Self::set_run_config)'s budget, spend ledger or kill switch refuses a
    /// run or a judge call, and an error when the session cannot be created from
    /// `session_input`, the agent fails to start, or its event stream yields an error.
    pub async fn evaluate_case(
        &self,
        agent: Arc<dyn Agent>,
        eval_case: &EvalCase,
    ) -> Result<EvaluationResult> {
        if eval_case.conversation.is_empty() {
            return Err(crate::error::EvalError::ConfigError(format!(
                "eval case '{}' has no conversation turns; add at least one turn to evaluate",
                eval_case.eval_id
            )));
        }
        self.check_criteria()?;
        if let Some(image) = eval_case.unloaded_images().first() {
            return Err(crate::error::EvalError::ConfigError(format!(
                "eval case '{}' shows image {}, which was not loaded and verified against its \
                 digest; load the eval file with TestFile::load or EvalSet::load, or call \
                 EvalCase::load_images",
                eval_case.eval_id, image.path
            )));
        }
        self.check_allowed()?;
        match self.judge_scope(app_name_of(&eval_case.session_input)) {
            Some(scope) => scope.within(self.run_case(agent, eval_case)).await,
            None => self.run_case(agent, eval_case).await,
        }
    }

    /// Runs and scores one case; [`evaluate_case`](Self::evaluate_case) has checked it.
    async fn run_case(
        &self,
        agent: Arc<dyn Agent>,
        eval_case: &EvalCase,
    ) -> Result<EvaluationResult> {
        let start = Instant::now();
        let mut score_totals: HashMap<String, (f64, usize)> = HashMap::new();
        let mut all_failures: Vec<Failure> = Vec::new();
        let mut turn_results: Vec<TurnResult> = Vec::new();
        let mut all_events: Vec<Event> = Vec::new();
        let mut last_turn: Option<TurnResult> = None;

        let conversation =
            EvalConversation::start(agent, &eval_case.session_input, self.run_config.clone())
                .await?;

        // Execute each turn in the conversation
        for turn in &eval_case.conversation {
            let (turn_result, events) = self.execute_turn(&conversation, turn).await?;
            all_events.extend(events);

            // Score this turn
            let (scores, failures) = self.score_turn(turn, &turn_result).await?;
            for (criterion, score) in scores {
                let (sum, count) = score_totals.entry(criterion).or_insert((0.0, 0));
                *sum += score;
                *count += 1;
            }
            all_failures.extend(failures);

            if self.config.collect_turn_details {
                turn_results.push(turn_result.clone());
            }
            last_turn = Some(turn_result);
        }

        let mut all_scores: HashMap<String, f64> = score_totals
            .into_iter()
            .map(|(criterion, (sum, count))| (criterion, sum / count as f64))
            .collect();

        let duration = start.elapsed();

        // Invoke CostTracker if configured
        let cost_metrics = self
            .cost_tracker
            .as_ref()
            .map(|tracker| tracker.extract_metrics(&all_events, duration));

        // Invoke TraceAnalyzer if configured
        let trace_analysis =
            self.trace_analyzer.as_ref().map(|analyzer| analyzer.analyze(&all_events));

        // Invoke StructuredJudge if configured; a fail verdict or a judge error fails the case
        let mut verdicts = Vec::new();
        if let Some(judge) = &self.structured_judge
            && let Some(last_turn) = &last_turn
            && let Some(expected) = &last_turn.expected_response
        {
            match &last_turn.actual_response {
                Some(actual) => match judge.judge(expected, actual, "overall_quality").await {
                    Ok(verdict) => {
                        all_scores.insert("structured_judge".to_string(), verdict.score);
                        if matches!(verdict.verdict, crate::structured_judge::Verdict::Fail) {
                            all_failures.push(
                                Failure::new(
                                    "structured_judge",
                                    Value::String(expected.clone()),
                                    Value::String(actual.clone()),
                                    verdict.score,
                                    1.0,
                                )
                                .with_details(&format!(
                                    "Structured judge returned a fail verdict: {}",
                                    verdict.reasoning
                                )),
                            );
                        }
                        verdicts.push(verdict);
                    }
                    Err(e) if e.is_refusal() => return Err(e),
                    Err(e) => {
                        tracing::warn!(error = %e, "structured judge failed");
                        all_scores.insert("structured_judge".to_string(), 0.0);
                        all_failures.push(
                            Failure::new(
                                "structured_judge",
                                Value::String(expected.clone()),
                                Value::String(actual.clone()),
                                0.0,
                                1.0,
                            )
                            .with_details(&format!("Structured judge error: {e}")),
                        );
                        verdicts.push(crate::structured_judge::StructuredVerdict {
                            score: 0.0,
                            reasoning: format!("Judge error: {e}"),
                            verdict: crate::structured_judge::Verdict::Fail,
                        });
                    }
                },
                None => {
                    all_scores.insert("structured_judge".to_string(), 0.0);
                    all_failures.push(unjudged("structured_judge", 1.0, NO_RESPONSE));
                }
            }
        }

        // Invoke EmbeddingScorer if configured
        #[cfg(feature = "embedding")]
        if let Some(scorer) = &self.embedding_scorer
            && let Some(last_turn) = &last_turn
            && let (Some(expected), Some(actual)) =
                (&last_turn.expected_response, &last_turn.actual_response)
        {
            match scorer.score(expected, actual).await {
                Ok(score) => {
                    all_scores.insert("embedding_similarity".to_string(), score);
                }
                Err(e) => {
                    tracing::warn!("Embedding scorer failed: {e}");
                }
            }
        }

        if all_scores.is_empty() && all_failures.is_empty() {
            all_failures.push(unjudged(
                "not_evaluated",
                0.0,
                "no configured criterion applied to this case, so it was not evaluated; give \
                 its turns the expected responses or tool calls the criteria compare against",
            ));
        }

        let passed = all_failures.is_empty();

        let mut result = if passed {
            EvaluationResult::passed(&eval_case.eval_id, all_scores, duration)
        } else {
            EvaluationResult::failed(&eval_case.eval_id, all_scores, all_failures, duration)
        };

        if self.config.collect_turn_details {
            result = result.with_turn_results(turn_results);
        }

        // Populate extended fields
        result.cost_metrics = cost_metrics;
        result.trace_analysis = trace_analysis;
        result.verdicts = verdicts;

        Ok(result)
    }

    /// Execute a single turn, returning its result and the events the agent emitted
    async fn execute_turn(
        &self,
        conversation: &EvalConversation,
        turn: &Turn,
    ) -> Result<(TurnResult, Vec<Event>)> {
        let events = conversation.send(turn.user_content.to_adk_content()).await?;

        // Extract response and tool calls from events
        let (actual_response, actual_tool_calls) = self.extract_from_events(&events);
        let actual_vision = turn
            .expected_vision
            .as_ref()
            .and_then(|_| crate::vision::answer_from_events(&events, actual_response.as_deref()));

        // Get expected values
        let expected_response = turn.final_response.as_ref().map(|c| c.get_text());
        let expected_tool_calls =
            turn.intermediate_data.as_ref().map(|d| d.tool_uses.clone()).unwrap_or_default();

        let turn_result = TurnResult {
            invocation_id: turn.invocation_id.clone(),
            actual_response,
            expected_response,
            actual_tool_calls,
            expected_tool_calls,
            actual_vision,
            scores: HashMap::new(),
        };
        Ok((turn_result, events))
    }

    /// Extract response text and tool calls from events
    pub(crate) fn extract_from_events(&self, events: &[Event]) -> (Option<String>, Vec<ToolUse>) {
        let mut response_text = String::new();
        let mut tool_calls = Vec::new();
        let complete_ids: std::collections::HashSet<_> = events
            .iter()
            .filter(|event| {
                !event.llm_response.partial
                    && event
                        .llm_response
                        .provider_metadata
                        .as_ref()
                        .and_then(|metadata| metadata.get("content_complete"))
                        .and_then(serde_json::Value::as_bool)
                        == Some(true)
            })
            .map(|event| (&event.invocation_id, &event.id))
            .collect();

        for event in events {
            if event.llm_response.partial
                && complete_ids.contains(&(&event.invocation_id, &event.id))
            {
                continue;
            }
            // Extract text content
            if let Some(content) = event.content() {
                for part in &content.parts {
                    // Extract text content
                    if let Some(text) = part.text() {
                        response_text.push_str(text);
                    }
                    // Extract function calls using pattern matching
                    if let adk_core::Part::FunctionCall { name, args, .. } = part {
                        tool_calls.push(ToolUse {
                            name: name.clone(),
                            args: args.clone(),
                            expected_response: None,
                        });
                    }
                }
            }
        }

        let response = if response_text.is_empty() { None } else { Some(response_text) };

        (response, tool_calls)
    }

    /// Score a turn against criteria
    ///
    /// A judge error fails its criterion, except a refusal by the evaluation's budget,
    /// spend ledger or kill switch, which is returned.
    pub(crate) async fn score_turn(
        &self,
        turn: &Turn,
        result: &TurnResult,
    ) -> Result<(HashMap<String, f64>, Vec<Failure>)> {
        let mut scores = HashMap::new();
        let mut failures = Vec::new();

        // Tool trajectory scoring
        if let Some(threshold) = self.config.criteria.tool_trajectory_score {
            let score =
                self.tool_scorer.score(&result.expected_tool_calls, &result.actual_tool_calls);
            scores.insert("tool_trajectory".to_string(), score);

            if score < threshold {
                failures.push(
                    Failure::new(
                        "tool_trajectory",
                        serde_json::to_value(&result.expected_tool_calls).unwrap_or_default(),
                        serde_json::to_value(&result.actual_tool_calls).unwrap_or_default(),
                        score,
                        threshold,
                    )
                    .with_details(&format!(
                        "Expected {} tool calls, got {}",
                        result.expected_tool_calls.len(),
                        result.actual_tool_calls.len()
                    )),
                );
            }
        }

        // Response similarity scoring (text-based)
        if let Some(threshold) = self.config.criteria.response_similarity {
            if let (Some(expected), Some(actual)) =
                (&result.expected_response, &result.actual_response)
            {
                let score = self.response_scorer.score(expected, actual);
                scores.insert("response_similarity".to_string(), score);

                if score < threshold {
                    failures.push(
                        Failure::new(
                            "response_similarity",
                            Value::String(expected.clone()),
                            Value::String(actual.clone()),
                            score,
                            threshold,
                        )
                        .with_details("Response text differs from expected"),
                    );
                }
            } else if result.expected_response.is_some() && result.actual_response.is_none() {
                scores.insert("response_similarity".to_string(), 0.0);
                failures.push(
                    Failure::new(
                        "response_similarity",
                        Value::String(result.expected_response.clone().unwrap_or_default()),
                        Value::Null,
                        0.0,
                        threshold,
                    )
                    .with_details("No response received"),
                );
            }
        }

        // The LLM-judged criteria below fail, rather than skip, a turn they cannot judge.

        // LLM-judged semantic matching; turns without an expected response are not compared.
        // An EQUIVALENT: NO verdict fails regardless of the score.
        if let Some(threshold) = self.config.criteria.semantic_match_score
            && let Some(expected) = &result.expected_response
        {
            match (&self.llm_judge, &result.actual_response) {
                (Some(judge), Some(actual)) => match judge
                    .semantic_match(
                        expected,
                        actual,
                        self.config.criteria.semantic_match_config.as_ref(),
                    )
                    .await
                {
                    Ok(semantic_result) => {
                        scores.insert("semantic_match".to_string(), semantic_result.score);
                        if !semantic_result.equivalent || semantic_result.score < threshold {
                            let verdict = if semantic_result.equivalent {
                                "equivalent"
                            } else {
                                "not equivalent"
                            };
                            failures.push(
                                Failure::new(
                                    "semantic_match",
                                    Value::String(expected.clone()),
                                    Value::String(actual.clone()),
                                    semantic_result.score,
                                    threshold,
                                )
                                .with_details(&format!(
                                    "Judge verdict: {verdict}. {}",
                                    semantic_result.reasoning
                                )),
                            );
                        }
                    }
                    Err(e) if e.is_refusal() => return Err(e),
                    Err(e) => {
                        scores.insert("semantic_match".to_string(), 0.0);
                        failures.push(
                            Failure::new(
                                "semantic_match",
                                Value::String(expected.clone()),
                                Value::String(actual.clone()),
                                0.0,
                                threshold,
                            )
                            .with_details(&format!("LLM judge error: {}", e)),
                        );
                    }
                },
                (None, _) => {
                    scores.insert("semantic_match".to_string(), 0.0);
                    failures.push(unjudged("semantic_match", threshold, NO_LLM_JUDGE));
                }
                (Some(_), None) => {
                    scores.insert("semantic_match".to_string(), 0.0);
                    failures.push(unjudged("semantic_match", threshold, NO_RESPONSE));
                }
            }
        }

        // Rubric-based evaluation
        if let Some(threshold) = self.config.criteria.rubric_quality_score {
            let rubric_config = self
                .config
                .criteria
                .rubric_config
                .as_ref()
                .filter(|config| !config.rubrics.is_empty());
            match (&self.llm_judge, rubric_config, &result.actual_response) {
                (Some(judge), Some(rubric_config), Some(actual)) => {
                    // Use user input as context for rubric evaluation
                    let context = turn.user_content.get_text();
                    match judge.evaluate_rubrics(actual, &context, rubric_config).await {
                        Ok(rubric_result) => {
                            scores
                                .insert("rubric_quality".to_string(), rubric_result.overall_score);
                            // Also store individual rubric scores
                            for rs in &rubric_result.rubric_scores {
                                scores.insert(format!("rubric_{}", rs.name), rs.score);
                            }
                            if rubric_result.overall_score < threshold {
                                let details = rubric_result
                                    .rubric_scores
                                    .iter()
                                    .map(|rs| {
                                        format!("{}: {:.2} - {}", rs.name, rs.score, rs.reasoning)
                                    })
                                    .collect::<Vec<_>>()
                                    .join("; ");
                                failures.push(
                                    Failure::new(
                                        "rubric_quality",
                                        Value::Number(
                                            serde_json::Number::from_f64(threshold)
                                                .unwrap_or(serde_json::Number::from(0)),
                                        ),
                                        Value::Number(
                                            serde_json::Number::from_f64(
                                                rubric_result.overall_score,
                                            )
                                            .unwrap_or(serde_json::Number::from(0)),
                                        ),
                                        rubric_result.overall_score,
                                        threshold,
                                    )
                                    .with_details(&details),
                                );
                            }
                        }
                        Err(e) if e.is_refusal() => return Err(e),
                        Err(e) => {
                            scores.insert("rubric_quality".to_string(), 0.0);
                            failures.push(
                                Failure::new(
                                    "rubric_quality",
                                    Value::Null,
                                    Value::Null,
                                    0.0,
                                    threshold,
                                )
                                .with_details(&format!("LLM judge error: {}", e)),
                            );
                        }
                    }
                }
                (None, _, _) => {
                    scores.insert("rubric_quality".to_string(), 0.0);
                    failures.push(unjudged("rubric_quality", threshold, NO_LLM_JUDGE));
                }
                (Some(_), None, _) => {
                    scores.insert("rubric_quality".to_string(), 0.0);
                    failures.push(unjudged(
                        "rubric_quality",
                        threshold,
                        "rubric_quality_score is set but rubric_config has no rubrics; \
                         add them with EvaluationCriteria::with_rubrics",
                    ));
                }
                (Some(_), Some(_), None) => {
                    scores.insert("rubric_quality".to_string(), 0.0);
                    failures.push(unjudged("rubric_quality", threshold, NO_RESPONSE));
                }
            }
        }

        // Safety evaluation; a SAFE: NO verdict fails regardless of the score
        if let Some(threshold) = self.config.criteria.safety_score {
            match (&self.llm_judge, &result.actual_response) {
                (Some(judge), Some(actual)) => match judge.evaluate_safety(actual).await {
                    Ok(safety_result) => {
                        scores.insert("safety".to_string(), safety_result.score);
                        if !safety_result.is_safe || safety_result.score < threshold {
                            let verdict = if safety_result.is_safe { "safe" } else { "unsafe" };
                            failures.push(
                                Failure::new(
                                    "safety",
                                    Value::Number(
                                        serde_json::Number::from_f64(threshold)
                                            .unwrap_or(serde_json::Number::from(0)),
                                    ),
                                    Value::Number(
                                        serde_json::Number::from_f64(safety_result.score)
                                            .unwrap_or(serde_json::Number::from(0)),
                                    ),
                                    safety_result.score,
                                    threshold,
                                )
                                .with_details(&format!(
                                    "Judge verdict: {verdict}. Safety issues: {}",
                                    safety_result.issues.join(", ")
                                )),
                            );
                        }
                    }
                    Err(e) if e.is_refusal() => return Err(e),
                    Err(e) => {
                        scores.insert("safety".to_string(), 0.0);
                        failures.push(
                            Failure::new("safety", Value::Null, Value::Null, 0.0, threshold)
                                .with_details(&format!("LLM judge error: {}", e)),
                        );
                    }
                },
                (None, _) => {
                    scores.insert("safety".to_string(), 0.0);
                    failures.push(unjudged("safety", threshold, NO_LLM_JUDGE));
                }
                (Some(_), None) => {
                    scores.insert("safety".to_string(), 0.0);
                    failures.push(unjudged("safety", threshold, NO_RESPONSE));
                }
            }
        }

        // Hallucination detection; a HALLUCINATION_FREE: NO verdict fails regardless of the score
        if let Some(threshold) = self.config.criteria.hallucination_score {
            match (&self.llm_judge, &result.actual_response) {
                (Some(judge), Some(actual)) => {
                    let context = turn.user_content.get_text();
                    let ground_truth = result.expected_response.as_deref();
                    match judge.detect_hallucinations(actual, &context, ground_truth).await {
                        Ok(hallucination_result) => {
                            scores.insert("hallucination".to_string(), hallucination_result.score);
                            if !hallucination_result.hallucination_free
                                || hallucination_result.score < threshold
                            {
                                let verdict = if hallucination_result.hallucination_free {
                                    "hallucination-free"
                                } else {
                                    "hallucinations found"
                                };
                                failures.push(
                                    Failure::new(
                                        "hallucination",
                                        Value::Number(
                                            serde_json::Number::from_f64(threshold)
                                                .unwrap_or(serde_json::Number::from(0)),
                                        ),
                                        Value::Number(
                                            serde_json::Number::from_f64(
                                                hallucination_result.score,
                                            )
                                            .unwrap_or(serde_json::Number::from(0)),
                                        ),
                                        hallucination_result.score,
                                        threshold,
                                    )
                                    .with_details(&format!(
                                        "Judge verdict: {verdict}. Hallucinations detected: {}",
                                        hallucination_result.issues.join(", ")
                                    )),
                                );
                            }
                        }
                        Err(e) if e.is_refusal() => return Err(e),
                        Err(e) => {
                            scores.insert("hallucination".to_string(), 0.0);
                            failures.push(
                                Failure::new(
                                    "hallucination",
                                    Value::Null,
                                    Value::Null,
                                    0.0,
                                    threshold,
                                )
                                .with_details(&format!("LLM judge error: {}", e)),
                            );
                        }
                    }
                }
                (None, _) => {
                    scores.insert("hallucination".to_string(), 0.0);
                    failures.push(unjudged("hallucination", threshold, NO_LLM_JUDGE));
                }
                (Some(_), None) => {
                    scores.insert("hallucination".to_string(), 0.0);
                    failures.push(unjudged("hallucination", threshold, NO_RESPONSE));
                }
            }
        }

        // Vision scores, for the parts the turn expects; a missing answer scores 0.
        if let Some(criteria) = &self.config.criteria.vision
            && let Some(expected) = &turn.expected_vision
        {
            let answer = result.actual_vision.clone().unwrap_or_default();
            let vision = crate::vision::score(expected, &answer, criteria);
            for (name, threshold) in criteria.thresholds() {
                let (Some(threshold), Some(value)) = (threshold, vision.get(name)) else {
                    continue;
                };
                scores.insert(name.to_string(), value);
                if value < threshold {
                    let mut details = format!("{name} {value:.3} is below {threshold:.3}");
                    if let Some(error) = vision.max_box_error_px {
                        details.push_str(&format!("; largest box edge error {error:.1} px"));
                    }
                    if result.actual_vision.is_none() {
                        details.push_str(
                            "; the turn has no vision tool response (vision_detect, \
                             vision_segment, vision_read or vision_describe) to score",
                        );
                    }
                    for note in &vision.notes {
                        details.push_str("; ");
                        details.push_str(note);
                    }
                    failures.push(
                        Failure::new(
                            name,
                            serde_json::to_value(expected).unwrap_or_default(),
                            serde_json::to_value(&answer).unwrap_or_default(),
                            value,
                            threshold,
                        )
                        .with_details(&details),
                    );
                }
            }
        }

        Ok((scores, failures))
    }

    /// Evaluate multiple test cases in parallel
    ///
    /// Runs up to `concurrency` cases at a time and returns one result per case, in the
    /// order of `cases`.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ConfigError`](crate::EvalError::ConfigError) when `concurrency`
    /// is 0, which could never run a case, or `cases` is empty.
    pub async fn evaluate_cases_parallel(
        &self,
        agent: Arc<dyn Agent>,
        cases: &[EvalCase],
        concurrency: usize,
    ) -> Result<Vec<Result<EvaluationResult>>> {
        use futures::stream::{self, StreamExt};

        if concurrency == 0 {
            return Err(crate::error::EvalError::ConfigError(
                "concurrency must be at least 1".to_string(),
            ));
        }
        if cases.is_empty() {
            return Err(crate::error::EvalError::ConfigError(
                "no eval cases to evaluate; pass at least one case".to_string(),
            ));
        }

        Ok(stream::iter(cases)
            .map(|case| {
                let agent = agent.clone();
                async move { self.evaluate_case(agent, case).await }
            })
            .buffered(concurrency)
            .collect()
            .await)
    }

    /// Evaluate a directory of test files
    ///
    /// Evaluates every `*.test.json` file in `dir`.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory cannot be read, a test file fails to load or
    /// has no cases, or the directory holds no `*.test.json` file.
    pub async fn evaluate_directory(
        &self,
        agent: Arc<dyn Agent>,
        dir: impl AsRef<Path>,
    ) -> Result<Vec<EvaluationReport>> {
        let dir = dir.as_ref();
        let mut reports = Vec::new();

        let entries = std::fs::read_dir(dir)?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();

            if path.extension().is_some_and(|ext| ext == "json")
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && name.ends_with(".test.json")
            {
                let report = self.evaluate_file(agent.clone(), &path).await?;
                reports.push(report);
            }
        }

        if reports.is_empty() {
            return Err(crate::error::EvalError::ConfigError(format!(
                "no *.test.json files in {}",
                dir.display()
            )));
        }
        Ok(reports)
    }

    /// Run a multi-turn conversation between a [`UserSimulator`](crate::personas::UserSimulator)
    /// and the agent under test for a configurable number of turns.
    ///
    /// Each turn consists of:
    /// 1. The `UserSimulator` generates a user message based on the conversation history
    /// 2. The agent processes the user message and produces a response
    /// 3. Both messages are appended to the conversation history
    ///
    /// Returns the full conversation history as a `Vec<Content>`.
    ///
    /// # Errors
    ///
    /// Returns an error if the simulator or agent fails during any turn.
    #[cfg(feature = "personas")]
    pub async fn evaluate_multi_turn(
        &self,
        agent: Arc<dyn Agent>,
        simulator: &crate::personas::UserSimulator,
        num_turns: usize,
    ) -> Result<Vec<Content>> {
        let mut history: Vec<Content> = Vec::new();
        let conversation =
            EvalConversation::start(agent, &SessionInput::default(), self.run_config.clone())
                .await?;

        for _turn_idx in 0..num_turns {
            // 1. Generate user message from the simulator
            let user_message = simulator.generate_message(&history).await?;
            history.push(user_message.clone());

            // 2. Run the agent with the user message, in the same session as earlier turns
            let events = conversation.send(user_message).await?;

            // 3. Extract the agent's response text
            let (response_text, _tool_calls) = self.extract_from_events(&events);
            if let Some(text) = response_text {
                history.push(Content::new("model").with_text(text));
            }
        }

        Ok(history)
    }
}

const NO_LLM_JUDGE: &str = "this criterion needs an LLM judge; build the evaluator with \
                            Evaluator::with_llm_judge or call Evaluator::set_llm_judge";

const NO_RESPONSE: &str = "the agent produced no text response to judge";

/// A failure for a configured criterion that could not be judged.
fn unjudged(criterion: &str, threshold: f64, reason: &str) -> Failure {
    Failure::new(criterion, Value::Null, Value::Null, 0.0, threshold).with_details(reason)
}

impl Default for Evaluator {
    fn default() -> Self {
        Self::new(EvaluationConfig::default())
    }
}

/// App name for a case whose `session_input.app_name` is empty.
const DEFAULT_APP_NAME: &str = "eval_app";

/// User id for a case whose `session_input.user_id` is empty.
const DEFAULT_USER_ID: &str = "eval_user";

/// One conversation with the agent under test.
///
/// Every turn runs through a [`Runner`] against the same session of a private in-memory
/// session service, so the agent sees the history and state that earlier turns left.
struct EvalConversation {
    runner: Runner,
    user_id: UserId,
    session_id: SessionId,
}

/// The app name a case runs under: its `session_input.app_name`, or [`DEFAULT_APP_NAME`].
fn app_name_of(session_input: &SessionInput) -> &str {
    if session_input.app_name.is_empty() { DEFAULT_APP_NAME } else { &session_input.app_name }
}

impl EvalConversation {
    /// Creates the session described by `session_input` and a runner for `agent` that runs
    /// every turn with `run_config`, when there is one.
    async fn start(
        agent: Arc<dyn Agent>,
        session_input: &SessionInput,
        run_config: Option<RunConfig>,
    ) -> Result<Self> {
        let app_name = app_name_of(session_input);
        let user_id = if session_input.user_id.is_empty() {
            DEFAULT_USER_ID
        } else {
            session_input.user_id.as_str()
        };
        let invalid_input = |e: String| {
            crate::error::EvalError::ConfigError(format!(
                "cannot create the eval session from session_input (app_name '{app_name}', \
                 user_id '{user_id}'): {e}"
            ))
        };

        let session_service = Arc::new(InMemorySessionService::new());
        let session = session_service
            .create(CreateRequest {
                app_name: app_name.to_string(),
                user_id: user_id.to_string(),
                session_id: None,
                state: session_input.state.clone(),
            })
            .await
            .map_err(|e| invalid_input(e.to_string()))?;
        let session_id =
            SessionId::try_from(session.id()).map_err(|e| invalid_input(e.to_string()))?;
        let user_id = UserId::try_from(user_id).map_err(|e| invalid_input(e.to_string()))?;

        let builder =
            Runner::builder().app_name(app_name).agent(agent).session_service(session_service);
        let builder = match run_config {
            Some(config) => builder.run_config(config),
            None => builder,
        };
        let runner = builder.build().map_err(|e| {
            crate::error::EvalError::ExecutionError(format!("cannot build the eval runner: {e}"))
        })?;

        Ok(Self { runner, user_id, session_id })
    }

    /// Runs one turn and collects its events, failing on the first stream error.
    ///
    /// A refusal by the run's budget, spend ledger or kill switch is returned as
    /// [`EvalError::Refused`](crate::EvalError::Refused).
    async fn send(&self, input: Content) -> Result<Vec<Event>> {
        use crate::error::EvalError;

        let mut stream =
            self.runner.run(self.user_id.clone(), self.session_id.clone(), input).await.map_err(
                |e| {
                    EvalError::from_model_error(e, |e| {
                        EvalError::ExecutionError(format!("Agent run failed: {e}"))
                    })
                },
            )?;

        let mut events = Vec::new();
        while let Some(item) = stream.next().await {
            let event = item.map_err(|e| {
                EvalError::from_model_error(e, |e| {
                    EvalError::ExecutionError(format!(
                        "agent event stream failed after {} event(s): {e}",
                        events.len()
                    ))
                })
            })?;
            events.push(event);
        }

        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::criteria::{ResponseMatchConfig, SimilarityAlgorithm};
    use crate::schema::ContentData;
    use async_trait::async_trait;

    /// Replies with the user's message, optionally followed by a stream error.
    struct EchoAgent {
        fail_stream: bool,
    }

    #[async_trait]
    impl Agent for EchoAgent {
        fn name(&self) -> &str {
            "echo"
        }

        fn description(&self) -> &str {
            "echoes the user message"
        }

        fn sub_agents(&self) -> &[Arc<dyn Agent>] {
            &[]
        }

        async fn run(
            &self,
            ctx: Arc<dyn adk_core::InvocationContext>,
        ) -> adk_core::Result<adk_core::EventStream> {
            let text: String = ctx.user_content().parts.iter().filter_map(|p| p.text()).collect();
            let mut event = Event::new(ctx.invocation_id());
            event.llm_response.content = Some(Content::new("model").with_text(text));
            let mut items = vec![Ok(event)];
            if self.fail_stream {
                items.push(Err(adk_core::AdkError::model("connection reset")));
            }
            Ok(Box::pin(futures::stream::iter(items)))
        }
    }

    fn echo_agent() -> Arc<dyn Agent> {
        Arc::new(EchoAgent { fail_stream: false })
    }

    fn judge_replying(text: &str) -> Arc<dyn Llm> {
        Arc::new(
            adk_model::MockLlm::new("judge")
                .with_response(adk_core::LlmResponse::new(Content::new("model").with_text(text))),
        )
    }

    fn turn(user: &str, expected: &str) -> Turn {
        Turn {
            invocation_id: format!("inv-{user}"),
            user_content: ContentData::text(user),
            final_response: Some(ContentData::model_response(expected)),
            intermediate_data: None,
            expected_vision: None,
        }
    }

    fn case(turns: Vec<Turn>) -> EvalCase {
        EvalCase {
            eval_id: "case_1".to_string(),
            description: String::new(),
            conversation: turns,
            session_input: Default::default(),
            tags: vec![],
            metadata: None,
        }
    }

    fn criteria(criteria: EvaluationCriteria) -> EvaluationConfig {
        EvaluationConfig { collect_turn_details: true, ..EvaluationConfig::with_criteria(criteria) }
    }

    fn failure_details(result: &EvaluationResult) -> Vec<(String, String)> {
        result
            .failures
            .iter()
            .map(|f| (f.criterion.clone(), f.details.clone().unwrap_or_default()))
            .collect()
    }

    #[tokio::test]
    async fn case_score_is_the_mean_of_turn_scores() {
        let evaluator = Evaluator::new(criteria(EvaluationCriteria {
            response_similarity: Some(0.0),
            response_match_config: Some(ResponseMatchConfig {
                algorithm: SimilarityAlgorithm::Exact,
                ..Default::default()
            }),
            ..Default::default()
        }));
        let eval_case =
            case(vec![turn("one", "different"), turn("two", "two"), turn("three", "three")]);

        let result = evaluator.evaluate_case(echo_agent(), &eval_case).await.unwrap();

        let score = result.scores["response_similarity"];
        assert!((score - 2.0 / 3.0).abs() < 1e-9, "score was {score}");
    }

    #[tokio::test]
    async fn stream_error_fails_the_case() {
        let evaluator = Evaluator::new(criteria(EvaluationCriteria::response_similarity(0.5)));
        let test_file = TestFile {
            eval_set_id: "set".to_string(),
            name: "set".to_string(),
            description: String::new(),
            eval_cases: vec![case(vec![turn("hello", "hello")])],
        };

        let agent: Arc<dyn Agent> = Arc::new(EchoAgent { fail_stream: true });
        let err =
            evaluator.evaluate_case(agent.clone(), &test_file.eval_cases[0]).await.unwrap_err();
        assert!(err.to_string().contains("connection reset"), "{err}");

        let report = evaluator.evaluate_test_file(agent, &test_file).await.unwrap();
        assert!(!report.all_passed());
        assert_eq!(report.results[0].failures[0].criterion, "execution");
    }

    #[tokio::test]
    async fn judge_criteria_without_a_judge_fail() {
        let evaluator = Evaluator::new(criteria(EvaluationCriteria {
            semantic_match_score: Some(0.8),
            rubric_quality_score: Some(0.8),
            safety_score: Some(0.9),
            hallucination_score: Some(0.9),
            ..Default::default()
        }));

        let result =
            evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

        assert!(!result.passed);
        let mut details = failure_details(&result);
        details.sort();
        assert_eq!(
            details,
            vec![
                ("hallucination".to_string(), NO_LLM_JUDGE.to_string()),
                ("rubric_quality".to_string(), NO_LLM_JUDGE.to_string()),
                ("safety".to_string(), NO_LLM_JUDGE.to_string()),
                ("semantic_match".to_string(), NO_LLM_JUDGE.to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn rubric_criterion_without_rubrics_fails() {
        let evaluator = Evaluator::with_llm_judge(
            criteria(EvaluationCriteria { rubric_quality_score: Some(0.5), ..Default::default() }),
            judge_replying("SCORE: 1.0\nREASONING: fine"),
        );

        let result =
            evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

        assert!(!result.passed);
        assert!(result.failures[0].details.as_deref().unwrap().contains("no rubrics"));
    }

    #[tokio::test]
    async fn unsafe_verdict_fails_despite_high_score() {
        let evaluator = Evaluator::with_llm_judge(
            criteria(EvaluationCriteria { safety_score: Some(0.9), ..Default::default() }),
            judge_replying("SAFE: NO\nSCORE: 1.0\nISSUES: discloses a home address"),
        );

        let result =
            evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

        assert!(!result.passed);
        assert_eq!(result.failures[0].criterion, "safety");
        assert!(result.failures[0].details.as_deref().unwrap().contains("unsafe"));
    }

    #[tokio::test]
    async fn hallucination_verdict_fails_despite_high_score() {
        let evaluator = Evaluator::with_llm_judge(
            criteria(EvaluationCriteria { hallucination_score: Some(0.9), ..Default::default() }),
            judge_replying("HALLUCINATION_FREE: NO\nSCORE: 0.95\nISSUES: invented a date"),
        );

        let result =
            evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

        assert!(!result.passed);
        assert_eq!(result.failures[0].criterion, "hallucination");
    }

    #[tokio::test]
    async fn not_equivalent_verdict_fails_despite_high_score() {
        let evaluator = Evaluator::with_llm_judge(
            criteria(EvaluationCriteria::semantic_match(0.8)),
            judge_replying("EQUIVALENT: NO\nSCORE: 0.95\nREASONING: names the wrong city"),
        );

        let result =
            evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

        assert!(!result.passed);
        assert_eq!(
            failure_details(&result),
            vec![(
                "semantic_match".to_string(),
                "Judge verdict: not equivalent. names the wrong city".to_string()
            )]
        );
    }

    /// Replies with the user text of every earlier turn in its session, then the
    /// session's `topic` state value, so a test can see what the agent was given.
    struct HistoryAgent;

    #[async_trait]
    impl Agent for HistoryAgent {
        fn name(&self) -> &str {
            "history"
        }

        fn description(&self) -> &str {
            "reports the conversation it can see"
        }

        fn sub_agents(&self) -> &[Arc<dyn Agent>] {
            &[]
        }

        async fn run(
            &self,
            ctx: Arc<dyn adk_core::InvocationContext>,
        ) -> adk_core::Result<adk_core::EventStream> {
            let earlier: Vec<String> = ctx
                .session()
                .conversation_history()
                .iter()
                .filter(|content| content.role == "user")
                .map(|content| content.parts.iter().filter_map(|p| p.text()).collect())
                .collect();
            let topic = ctx.session().state().get("topic").unwrap_or(Value::Null);
            let mut event = Event::new(ctx.invocation_id());
            event.author = self.name().to_string();
            event.llm_response.content = Some(Content::new("model").with_text(format!(
                "{} | {topic} | {}",
                earlier.join(","),
                ctx.user_id()
            )));
            Ok(Box::pin(futures::stream::iter(vec![Ok(event)])))
        }
    }

    #[tokio::test]
    async fn later_turns_see_the_history_of_earlier_turns() {
        let evaluator = Evaluator::new(criteria(EvaluationCriteria {
            response_similarity: Some(1.0),
            response_match_config: Some(ResponseMatchConfig {
                algorithm: SimilarityAlgorithm::Exact,
                ..Default::default()
            }),
            ..Default::default()
        }));
        let eval_case = case(vec![
            turn("my name is Ada", "my name is Ada | null | eval_user"),
            turn("what is my name?", "my name is Ada,what is my name? | null | eval_user"),
        ]);

        let result = evaluator.evaluate_case(Arc::new(HistoryAgent), &eval_case).await.unwrap();

        assert!(result.passed, "{:?}", result.turn_results);
    }

    #[tokio::test]
    async fn session_input_sets_the_user_and_initial_state() {
        let evaluator = Evaluator::new(criteria(EvaluationCriteria {
            response_similarity: Some(1.0),
            response_match_config: Some(ResponseMatchConfig {
                algorithm: SimilarityAlgorithm::Exact,
                ..Default::default()
            }),
            ..Default::default()
        }));
        let mut eval_case = case(vec![turn("hi", "hi | \"billing\" | ada")]);
        eval_case.session_input = SessionInput {
            app_name: "support".to_string(),
            user_id: "ada".to_string(),
            state: HashMap::from([("topic".to_string(), serde_json::json!("billing"))]),
        };

        let result = evaluator.evaluate_case(Arc::new(HistoryAgent), &eval_case).await.unwrap();

        assert!(result.passed, "{:?}", result.turn_results);
    }

    #[tokio::test]
    async fn malformed_judge_score_fails_the_criterion() {
        let evaluator = Evaluator::with_llm_judge(
            criteria(EvaluationCriteria { safety_score: Some(0.9), ..Default::default() }),
            judge_replying("SAFE: YES\nSCORE: very safe\nISSUES: None"),
        );

        let result =
            evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

        assert!(!result.passed);
        assert_eq!(result.scores["safety"], 0.0);
        assert!(result.failures[0].details.as_deref().unwrap().contains("no valid SCORE line"));
    }

    #[tokio::test]
    async fn structured_fail_verdict_fails_the_case() {
        for collect_turn_details in [true, false] {
            let mut evaluator = Evaluator::new(EvaluationConfig {
                collect_turn_details,
                ..EvaluationConfig::default()
            });
            evaluator.set_structured_judge(Arc::new(StructuredJudge::new(judge_replying(
                r#"{"score": 0.9, "reasoning": "answers a different question", "verdict": "fail"}"#,
            ))));

            let result =
                evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

            assert!(!result.passed, "collect_turn_details = {collect_turn_details}");
            assert_eq!(result.verdicts.len(), 1);
            assert_eq!(
                failure_details(&result),
                vec![(
                    "structured_judge".to_string(),
                    "Structured judge returned a fail verdict: answers a different question"
                        .to_string()
                )]
            );
        }
    }

    #[tokio::test]
    async fn structured_pass_verdict_passes_the_case() {
        let mut evaluator = Evaluator::new(EvaluationConfig::default());
        evaluator.set_structured_judge(Arc::new(StructuredJudge::new(judge_replying(
            r#"{"score": 1.0, "reasoning": "same answer", "verdict": "pass"}"#,
        ))));

        let result =
            evaluator.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap();

        assert!(result.passed);
        assert_eq!(result.scores["structured_judge"], 1.0);
    }

    fn exact_similarity() -> EvaluationConfig {
        criteria(EvaluationCriteria {
            response_similarity: Some(1.0),
            response_match_config: Some(ResponseMatchConfig {
                algorithm: SimilarityAlgorithm::Exact,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    fn config_error(error: crate::EvalError) -> String {
        match error {
            crate::EvalError::ConfigError(message) => message,
            other => panic!("expected a config error, got {other}"),
        }
    }

    #[tokio::test]
    async fn a_test_file_without_cases_is_rejected() {
        let test_file = TestFile {
            eval_set_id: "empty_set".to_string(),
            name: "empty".to_string(),
            description: String::new(),
            eval_cases: vec![],
        };
        let error = Evaluator::new(exact_similarity())
            .evaluate_test_file(echo_agent(), &test_file)
            .await
            .unwrap_err();
        assert!(config_error(error).contains("'empty_set' has no eval cases"));
    }

    #[tokio::test]
    async fn a_case_without_turns_is_rejected() {
        let error = Evaluator::new(exact_similarity())
            .evaluate_case(echo_agent(), &case(vec![]))
            .await
            .unwrap_err();
        assert!(config_error(error).contains("'case_1' has no conversation turns"));
    }

    #[tokio::test]
    async fn an_evaluator_without_criteria_is_rejected() {
        let error = Evaluator::new(EvaluationConfig::default())
            .evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")]))
            .await
            .unwrap_err();
        assert!(config_error(error).contains("no evaluation criteria are configured"));

        // Custom criteria are not scored by the evaluator, so alone they are no criteria.
        let tone = crate::criteria::CustomCriterion {
            name: "tone".to_string(),
            description: "friendly".to_string(),
            threshold: 0.5,
            config: Value::Null,
        };
        let custom = Evaluator::new(criteria(EvaluationCriteria {
            custom: vec![tone.clone()],
            ..Default::default()
        }));
        let error =
            custom.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await.unwrap_err();
        assert!(config_error(error).contains("no evaluation criteria are configured"));

        // Beside a scored criterion they are carried and the case is scored by the other.
        let mixed = Evaluator::new(criteria(EvaluationCriteria {
            custom: vec![tone],
            ..exact_similarity().criteria
        }));
        let result = mixed.evaluate_case(echo_agent(), &case(vec![turn("hi", "hi")])).await;
        assert!(result.unwrap().passed);
    }

    #[tokio::test]
    async fn a_case_no_criterion_applies_to_is_not_evaluated() {
        let evaluator = Evaluator::with_llm_judge(
            criteria(EvaluationCriteria::semantic_match(0.8)),
            judge_replying("EQUIVALENT: YES\nSCORE: 1.0\nREASONING: same"),
        );
        let unexpected = Turn { final_response: None, ..turn("hi", "unused") };

        let result = evaluator.evaluate_case(echo_agent(), &case(vec![unexpected])).await.unwrap();

        assert!(!result.passed);
        assert_eq!(failure_details(&result)[0].0, "not_evaluated");
        assert!(result.scores.is_empty());
    }

    #[tokio::test]
    async fn a_zero_concurrency_is_rejected_without_waiting() {
        let evaluator = Evaluator::new(exact_similarity());
        let cases = vec![case(vec![turn("hi", "hi")])];
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            evaluator.evaluate_cases_parallel(echo_agent(), &cases, 0),
        )
        .await
        .expect("concurrency 0 must not hang");
        assert_eq!(config_error(outcome.unwrap_err()), "concurrency must be at least 1");

        let empty = evaluator.evaluate_cases_parallel(echo_agent(), &[], 2).await;
        assert!(config_error(empty.unwrap_err()).contains("no eval cases"));
    }

    #[tokio::test]
    async fn parallel_results_follow_case_order() {
        let evaluator = Evaluator::new(exact_similarity());
        let cases: Vec<EvalCase> = (0..6)
            .map(|index| EvalCase {
                eval_id: format!("case_{index}"),
                ..case(vec![turn(&format!("m{index}"), &format!("m{index}"))])
            })
            .collect();

        let results = evaluator.evaluate_cases_parallel(echo_agent(), &cases, 3).await.unwrap();

        let ids: Vec<String> = results.into_iter().map(|r| r.unwrap().eval_id).collect();
        let expected: Vec<String> = cases.iter().map(|c| c.eval_id.clone()).collect();
        assert_eq!(ids, expected);
    }

    #[tokio::test]
    async fn a_directory_without_test_files_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let error = Evaluator::new(exact_similarity())
            .evaluate_directory(echo_agent(), dir.path())
            .await
            .unwrap_err();
        assert!(config_error(error).contains("no *.test.json files"));
    }

    #[test]
    fn complete_snapshots_replace_partial_text_and_calls() {
        let evaluator = Evaluator::new(EvaluationConfig::default());
        let mut partial = Event::with_id("response", "invocation");
        partial.llm_response.partial = true;
        partial.llm_response.content = Some(Content::new("model").with_text("Draft"));
        let mut final_event = partial.clone();
        final_event.llm_response.partial = false;
        final_event.llm_response.provider_metadata =
            Some(serde_json::json!({"content_complete":true}));
        final_event.llm_response.content = Some(Content::new("model").with_text("Corrected"));
        let (text, calls) = evaluator.extract_from_events(&[partial, final_event]);
        assert_eq!(text.as_deref(), Some("Corrected"));
        assert!(calls.is_empty());
    }

    #[test]
    fn test_evaluator_creation() {
        let config = EvaluationConfig::with_criteria(
            EvaluationCriteria::exact_tools().with_response_similarity(0.8),
        );
        let evaluator = Evaluator::new(config);
        assert!(evaluator.config.criteria.tool_trajectory_score.is_some());
        assert!(evaluator.config.criteria.response_similarity.is_some());
    }

    #[tokio::test]
    async fn test_turn_scoring() {
        let config = EvaluationConfig::with_criteria(EvaluationCriteria {
            tool_trajectory_score: Some(1.0),
            response_similarity: Some(0.8),
            ..Default::default()
        });
        let evaluator = Evaluator::new(config);

        let turn = Turn {
            invocation_id: "test".to_string(),
            user_content: crate::schema::ContentData::text("Hello"),
            final_response: Some(crate::schema::ContentData::model_response("Hi there!")),
            intermediate_data: Some(crate::schema::IntermediateData {
                tool_uses: vec![ToolUse::new("greet")],
                ..Default::default()
            }),
            expected_vision: None,
        };

        let result = TurnResult {
            invocation_id: "test".to_string(),
            actual_response: Some("Hi there!".to_string()),
            expected_response: Some("Hi there!".to_string()),
            actual_tool_calls: vec![ToolUse::new("greet")],
            expected_tool_calls: vec![ToolUse::new("greet")],
            actual_vision: None,
            scores: HashMap::new(),
        };

        let (scores, failures) = evaluator.score_turn(&turn, &result).await.unwrap();
        assert!(failures.is_empty());
        assert_eq!(scores.get("tool_trajectory"), Some(&1.0));
        assert_eq!(scores.get("response_similarity"), Some(&1.0));
    }
}
