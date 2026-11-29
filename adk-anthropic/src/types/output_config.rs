use serde::{Deserialize, Serialize};

use crate::types::{EffortLevel, OutputFormat};

/// Beta that carries [`TaskBudget`]; [`MessageCreateParams::required_betas`] adds it.
///
/// [`MessageCreateParams::required_betas`]: crate::MessageCreateParams::required_betas
pub const TASK_BUDGETS_BETA: &str = "task-budgets-2026-03-13";

/// The smallest `total` the API accepts for a [`TaskBudget`].
pub const TASK_BUDGET_MINIMUM: u32 = 20_000;

/// A token ceiling the model sees and paces itself against (`output_config.task_budget`).
///
/// `max_tokens` is enforced and invisible to the model, so a model thinking at `xhigh` or
/// `max` effort can spend all of it before it answers. A task budget is advisory and
/// visible: the model receives a running countdown of thinking, tool calls and output, and
/// wraps up as it runs down. Claude Opus 4.7 and later Opus models, Sonnet 5.5, Haiku 5.5,
/// and Fable and Mythos 5 accept one; Sonnet 5 does not.
///
/// # Example
///
/// ```rust
/// use adk_anthropic::{EffortLevel, OutputConfig, TaskBudget};
///
/// let output = OutputConfig::with_effort(EffortLevel::Max).with_task_budget(TaskBudget::tokens(64_000));
/// assert_eq!(
///     serde_json::to_value(&output).unwrap(),
///     serde_json::json!({"effort": "max", "task_budget": {"type": "tokens", "total": 64000}})
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum TaskBudget {
    /// A budget counted in tokens.
    Tokens {
        /// Tokens for the whole task; at least [`TASK_BUDGET_MINIMUM`].
        total: u32,
        /// Tokens left, for a caller that compacted or rewrote the history; the server
        /// tracks the countdown itself otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remaining: Option<u32>,
    },
}

impl TaskBudget {
    /// A budget of `total` tokens whose countdown the server tracks.
    pub fn tokens(total: u32) -> Self {
        Self::Tokens { total, remaining: None }
    }
}

/// Wrapper for structured output configuration.
///
/// Contains the output format, an optional effort level that controls response
/// thoroughness, and an optional task budget. Maps to the API's `output_config` parameter.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputConfig {
    /// Effort level controlling response thoroughness (`low`, `medium`, `high`, `xhigh`, `max`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortLevel>,
    /// The output format configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<OutputFormat>,
    /// A token ceiling the model paces itself against; sends [`TASK_BUDGETS_BETA`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_budget: Option<TaskBudget>,
}

impl OutputConfig {
    /// Create a new `OutputConfig` with the given format.
    pub fn new(format: OutputFormat) -> Self {
        Self { effort: None, format: Some(format), task_budget: None }
    }

    /// Create a new `OutputConfig` with only an effort level.
    pub fn with_effort(effort: EffortLevel) -> Self {
        Self { effort: Some(effort), format: None, task_budget: None }
    }

    /// Adds a task budget, keeping the effort and format.
    pub fn with_task_budget(mut self, task_budget: TaskBudget) -> Self {
        self.task_budget = Some(task_budget);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_task_budget_adds_its_beta_and_is_validated() {
        use crate::types::{KnownModel, MessageCreateParams};

        let mut params = MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46);
        assert!(!params.required_betas().contains(&TASK_BUDGETS_BETA));

        params.output_config =
            Some(OutputConfig::default().with_task_budget(TaskBudget::tokens(20_000)));
        assert!(params.required_betas().contains(&TASK_BUDGETS_BETA));
        assert!(params.validate().is_ok());
        assert_eq!(
            serde_json::to_value(&params.output_config).unwrap(),
            json!({"task_budget": {"type": "tokens", "total": 20000}})
        );

        params.output_config =
            Some(OutputConfig::default().with_task_budget(TaskBudget::tokens(19_999)));
        assert!(params.validate().is_err());
    }

    #[test]
    fn serialization_json() {
        let config = OutputConfig::new(OutputFormat::Json);
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json, json!({"format": {"type": "json_object"}}));
    }

    #[test]
    fn serialization_json_schema() {
        let schema = json!({"type": "object", "properties": {"name": {"type": "string"}}});
        let config = OutputConfig::new(OutputFormat::json_schema(schema));
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(
            json,
            json!({
                "format": {
                    "type": "json_schema",
                    "schema": {"type": "object", "properties": {"name": {"type": "string"}}}
                }
            })
        );
    }

    #[test]
    fn serialization_effort_only() {
        let config = OutputConfig::with_effort(EffortLevel::High);
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json, json!({"effort": "high"}));
    }

    #[test]
    fn deserialization() {
        let json = json!({"format": {"type": "json_object"}});
        let config: OutputConfig = serde_json::from_value(json).unwrap();
        assert_eq!(config.format, Some(OutputFormat::Json));
    }

    #[test]
    fn deserialization_with_effort() {
        let json = json!({"effort": "low", "format": {"type": "json_object"}});
        let config: OutputConfig = serde_json::from_value(json).unwrap();
        assert_eq!(config.effort, Some(EffortLevel::Low));
        assert_eq!(config.format, Some(OutputFormat::Json));
    }
}
