//! # adk-eval
//!
//! Agent evaluation framework for ADK-Rust.
//!
//! This crate runs agents against eval sets and scores their tool calls and responses, so
//! agent behaviour can be checked in tests and CI.
//!
//! ## Features
//!
//! - **Test definitions**: JSON eval sets (`.test.json`) with multi-turn conversations
//! - **Trajectory evaluation**: tool call sequences with ordered or unordered, exact or subset
//!   argument matching
//! - **Response quality**: text similarity (exact, contains, Levenshtein, Jaccard, ROUGE)
//! - **LLM-judged criteria**: semantic match, rubrics, safety, and hallucination checks, which
//!   fail closed when they cannot be judged
//! - **Rubric-graded outcomes**: [`OutcomeGrader`] grades a deliverable per criterion in a
//!   context of its own, and [`RubricCheckAgent`] ends a `LoopAgent` once the rubric passes
//! - **Analysis**: structured judge, cost and latency tracking, trace analysis, regression
//!   baselines, human annotation, test generation, and conversation metrics
//! - **Ledger statistics**: per-dimension median/MAD baselines and drift detection over a
//!   content-free activity ledger ([`ledger`]), the statistics behind `cargo adk eval --ledger`
//! - **Repeated runs**: [`Evaluator::evaluate_test_file_runs`] runs an eval set several times
//!   and reports each case's pass rate, score mean and variance, and flakiness ([`multi_run`])
//! - **Metered judging**: [`Evaluator::set_run_config`] puts every eval run and judge call
//!   under one budget, spend ledger and kill switch; a refusal stops the evaluation
//! - **Vision**: eval cases show the agent image fixtures pinned by digest
//!   ([`ImageFixture`]), and [`vision`] scores regions, masks, OCR text, document fields,
//!   detections and click targets in source pixels against each turn's expectations
//! - **Decision calibration**: [`CalibrationRun`] sends labelled examples to a decision model,
//!   draws a reliability curve per question and chooses the thresholds an
//!   [`adk_core::ThresholdStore`] keeps, keyed by model version and question batch
//! - **Online evaluation**: [`online::OnlineEvaluator`] judges a seeded sample of finished
//!   production runs on a background worker, under its own budget and the kill switch, and
//!   records the verdicts in an [`online::OnlineEvalStore`] and as `gen_ai.evaluation.result`
//!   telemetry
//!
//! | Feature | Enables |
//! |---------|---------|
//! | `embedding` | `EmbeddingScorer` |
//! | `ci-helpers` | `JunitReporter` |
//! | `statistics` | `AbComparator` |
//! | `vertex-eval` | Vertex AI Gen AI Evaluation Service bridge |
//! | `personas` | Simulated users for multi-turn evaluation |
//! | `experiments` | `ExperimentAnalyzer`: sequential analysis of web experiments with guardrails |
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use std::sync::Arc;
//!
//! use adk_core::Agent;
//! use adk_eval::{EvaluationConfig, EvaluationCriteria, Evaluator};
//!
//! async fn evaluate(agent: Arc<dyn Agent>) -> adk_eval::Result<()> {
//!     let criteria = EvaluationCriteria {
//!         tool_trajectory_score: Some(1.0), // exact tool match
//!         response_similarity: Some(0.8),   // 80% text similarity
//!         ..Default::default()
//!     };
//!     let evaluator = Evaluator::new(EvaluationConfig::with_criteria(criteria));
//!
//!     let report = evaluator.evaluate_file(agent, "tests/my_agent.test.json").await?;
//!     assert!(report.all_passed(), "{}", report.format_summary());
//!     Ok(())
//! }
//! ```

pub mod criteria;
mod decision_judge;
pub mod error;
pub mod evaluator;
pub mod llm_judge;
pub mod report;
pub mod schema;
pub mod scoring;
pub mod vision;

#[cfg(feature = "personas")]
pub mod personas;

pub mod multi_run;
pub mod online;
pub mod optimizer;
pub mod outcome;

// New unconditional modules
pub mod annotation;
pub mod baseline;
pub mod calibration;
pub mod conversation_scorer;
pub mod cost_tracker;
pub mod ledger;
pub mod pricing;
pub mod structured_judge;
pub mod test_generator;
pub mod trace_analyzer;

// New feature-gated modules
#[cfg(feature = "embedding")]
pub mod embedding_scorer;

#[cfg(feature = "ci-helpers")]
pub mod junit_reporter;

#[cfg(feature = "statistics")]
pub mod ab_comparator;

#[cfg(feature = "vertex-eval")]
pub mod vertex;

#[cfg(feature = "experiments")]
pub mod experiments;

// Re-exports
pub use criteria::{
    EvaluationCriteria, ResponseMatchConfig, Rubric, RubricConfig, ToolTrajectoryConfig,
};
pub use error::{EvalError, Result};
pub use evaluator::{EvaluationConfig, Evaluator, JUDGE_AGENT_NAME};
pub use llm_judge::{
    LlmJudge, LlmJudgeConfig, RubricEvaluationResult, RubricScore, SemanticMatchResult,
};
pub use multi_run::{CaseRunSummary, MultiRunConfig, MultiRunReport, PASS_RATE_METRIC, ScoreStats};
pub use report::{EvaluationReport, EvaluationResult, Failure, TestCaseResult};
pub use schema::{
    EvalCase, EvalSet, ImageFixture, IntermediateData, SessionInput, TestFile, ToolUse, Turn,
};
pub use scoring::{ResponseScorer, ToolTrajectoryScorer};
pub use vision::{VisionAnswer, VisionCriteria, VisionExpected, VisionScores};

pub use outcome::{
    CriterionGrade, DEFAULT_OUTCOME_ITERATIONS, MAX_OUTCOME_ITERATIONS, OutcomeGrade,
    OutcomeGrader, RUBRIC_CHECK_OUTPUT_KEY, RubricCheckAgent, RubricOutcome,
};

// Optimizer re-exports
pub use optimizer::{
    AgentCandidates, InstructionCandidates, OptimizationResult, OptimizerConfig, PromptOptimizer,
};

// New module re-exports
pub use annotation::{AnnotationRecord, AnnotationStore, HumanVerdict};
pub use baseline::{Baseline, BaselineStore, Regression};
pub use calibration::{
    CalibrationExample, CalibrationLabel, CalibrationReport, CalibrationRun, DEFAULT_MIN_SAMPLES,
    DEFAULT_RELIABILITY_BINS, DEFAULT_TARGET_ACCURACY, FailedExample, QuestionCalibration,
};
pub use conversation_scorer::{ConversationMetrics, ConversationScorer, ConversationScorerConfig};
pub use cost_tracker::{CostMetrics, CostTracker};
pub use ledger::{
    DailyValue, DayClass, DeviationConfig, DeviationReport, DriftState, LedgerAssessment, LedgerRow,
};
pub use pricing::ModelPricing;
pub use structured_judge::{
    JudgeRubric, ScalePoint, StructuredJudge, StructuredJudgeConfig, StructuredVerdict, Verdict,
};
pub use test_generator::{EvalCaseMetadata, GeneratorConfig, TestGenerator};
pub use trace_analyzer::{
    ToolCallRecord, TraceAnalysis, TraceAnalyzer, TraceDiagnostic, TracePattern,
};

#[cfg(feature = "embedding")]
pub use embedding_scorer::EmbeddingScorer;

#[cfg(feature = "ci-helpers")]
pub use junit_reporter::JunitReporter;

#[cfg(feature = "statistics")]
pub use ab_comparator::AbComparator;

#[cfg(feature = "experiments")]
pub use experiments::ExperimentAnalyzer;

#[cfg(feature = "vertex-eval")]
pub use vertex::{
    AutoraterConfig, PointwiseMetricResult, PointwiseMetricSpec, TrajectoryMetric,
    VertexEvalClient, VertexEvalConfig, VertexEvalJudge,
};

/// Prelude for convenient imports
pub mod prelude {
    pub use crate::criteria::{
        EvaluationCriteria, ResponseMatchConfig, Rubric, RubricConfig, ToolTrajectoryConfig,
    };
    pub use crate::error::{EvalError, Result};
    pub use crate::evaluator::{EvaluationConfig, Evaluator};
    pub use crate::llm_judge::{
        LlmJudge, LlmJudgeConfig, RubricEvaluationResult, SemanticMatchResult,
    };
    pub use crate::multi_run::{MultiRunConfig, MultiRunReport};
    pub use crate::report::{EvaluationReport, EvaluationResult, Failure, TestCaseResult};
    pub use crate::schema::{EvalCase, EvalSet, TestFile, ToolUse, Turn};
}
