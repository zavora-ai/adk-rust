//! [`DecisionNode`]: a graph router node whose route a model decides, with structured output.
//!
//! The node reads its input from the state, asks a [`Decider`] to pick one of its options,
//! and writes the option's name to its output key, where a conditional edge reads it with
//! [`Router::by_field`](crate::edge::Router::by_field). It writes the rationale and the
//! confidence beside it under `<output_key>_decision`, and, when it decides with a
//! [`DecisionModel`], the answer's [`Readout`] and [`ConfidenceKind`].

use std::sync::{Arc, OnceLock};

use adk_core::{
    AnswerStatus, Choice, ChoiceOption, ConfidenceKind, Decider, DecisionModel, DecisionProfile,
    DecisionRequest, DecisionResponse, Llm, ModelCallScope, Readout,
};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::error::{GraphError, Result};
use crate::node::{Node, NodeContext, NodeOutput};

/// A graph node that routes by a model's typed decision.
///
/// The decision's call runs in the graph run's [`ModelCallScope`] when the graph runs with a
/// `RunConfig` (as a graph agent under a runner, or
/// [`invoke_with_run_config`](crate::CompiledGraph::invoke_with_run_config)), so it counts
/// against the run's budget and spend ledger; otherwise in the scope current at the call. A
/// decision below [`min_confidence`](Self::min_confidence), or an unsure one
/// ([`Decision::unsure`](adk_core::Decision::unsure)), routes to the
/// [`fallback`](Self::fallback) option.
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use adk_graph::node::FunctionNode;
/// use adk_graph::{DecisionNode, END, NodeOutput, Router, START, StateGraph, StateSchema};
///
/// fn triage_graph(
///     model: Arc<dyn adk_core::Llm>,
/// ) -> adk_graph::Result<adk_graph::CompiledGraph> {
///     let triage = DecisionNode::new("triage", model)
///         .instruction("Route the support ticket.")
///         .option("billing", "Invoices, refunds and payment problems")
///         .option("technical", "Errors, outages and how-to questions")
///         .input_key("ticket")
///         .output_key("route");
///     StateGraph::new(StateSchema::simple(&["ticket", "route"]))
///         .add_node(triage)
///         .add_node(FunctionNode::new("billing", |_| async { Ok(NodeOutput::new()) }))
///         .add_node(FunctionNode::new("technical", |_| async { Ok(NodeOutput::new()) }))
///         .add_edge(START, "triage")
///         .add_conditional_edges(
///             "triage",
///             Router::by_field("route"),
///             [("billing", "billing"), ("technical", "technical")],
///         )
///         .add_edge("billing", END)
///         .add_edge("technical", END)
///         .compile()
/// }
/// ```
#[derive(Clone)]
pub struct DecisionNode {
    name: String,
    model: Arc<dyn Llm>,
    instruction: Option<String>,
    options: Vec<ChoiceOption>,
    input_key: String,
    output_key: String,
    min_confidence: f64,
    fallback: Option<String>,
    decision_model: Option<Arc<dyn DecisionModel>>,
}

impl std::fmt::Debug for DecisionNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionNode")
            .field("name", &self.name)
            .field("options", &self.options)
            .field("input_key", &self.input_key)
            .field("output_key", &self.output_key)
            .field("decision_model", &self.decision_model.as_ref().map(|model| model.name()))
            .finish_non_exhaustive()
    }
}

impl DecisionNode {
    /// A node named `name` deciding with `model`; it reads state key `input` and writes the
    /// option's name to `route` until configured otherwise.
    pub fn new(name: impl Into<String>, model: Arc<dyn Llm>) -> Self {
        Self {
            name: name.into(),
            model,
            instruction: None,
            options: Vec::new(),
            input_key: "input".to_string(),
            output_key: "route".to_string(),
            min_confidence: 0.0,
            fallback: None,
            decision_model: None,
        }
    }

    /// A node whose options are those of `T`.
    pub fn for_choice<T: Choice>(name: impl Into<String>, model: Arc<dyn Llm>) -> Self {
        let mut node = Self::new(name, model);
        node.options = T::options();
        node
    }

    /// What to decide, shown to the model before the options.
    #[must_use]
    pub fn instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    /// An option: the route `name` and what it is for.
    #[must_use]
    pub fn option(mut self, name: impl Into<String>, description: impl Into<String>) -> Self {
        self.options.push(ChoiceOption::new(name, description));
        self
    }

    /// The state key the decision reads: a string as is, any other value as JSON.
    #[must_use]
    pub fn input_key(mut self, key: impl Into<String>) -> Self {
        self.input_key = key.into();
        self
    }

    /// The state key the option's name is written to; the rationale and confidence go to
    /// `<key>_decision`.
    #[must_use]
    pub fn output_key(mut self, key: impl Into<String>) -> Self {
        self.output_key = key.into();
        self
    }

    /// The least confidence, from 0.0 to 1.0, at which the decision is followed; below it the
    /// node routes to [`fallback`](Self::fallback), or fails without one. Default 0.0.
    ///
    /// An answer a decision model marks [`Unsure`](adk_core::AnswerStatus::Unsure), below the
    /// threshold stored for its question, is routed the same way whatever its confidence.
    #[must_use]
    pub fn min_confidence(mut self, confidence: f64) -> Self {
        self.min_confidence = confidence;
        self
    }

    /// The route written when the decision is below `min_confidence` or unsure.
    #[must_use]
    pub fn fallback(mut self, route: impl Into<String>) -> Self {
        self.fallback = Some(route.into());
        self
    }

    /// Decides with `decision_model` instead of a prompted call to the node's model.
    ///
    /// The decision is the most probable option, and its confidence is the answer's
    /// [`Confidence`](adk_core::Confidence) value, held to
    /// [`min_confidence`](Self::min_confidence) as a prompted decision is. The call runs in the
    /// same metering scope. `<output_key>_decision` also records how the answer was read:
    ///
    /// | Key | Value |
    /// |-----|-------|
    /// | `readout` | The answer's [`Readout`], such as `"native"`; `null` when a single option makes no call |
    /// | `confidence_kind` | The answer's [`ConfidenceKind`], such as `"max_probability"`; `null` when a single option makes no call |
    /// | `unsure` | `true` when the answer was below the threshold stored for its question; absent otherwise |
    ///
    /// A blocked, refused or unavailable answer, or one that is not a probability distribution
    /// over the options, fails the node.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use adk_core::{DecisionModel, Llm};
    /// use adk_graph::DecisionNode;
    ///
    /// fn triage(model: Arc<dyn Llm>, decisions: Arc<dyn DecisionModel>) -> DecisionNode {
    ///     DecisionNode::new("triage", model)
    ///         .decision_model(decisions)
    ///         .option("billing", "Invoices, refunds and payment problems")
    ///         .option("technical", "Errors, outages and how-to questions")
    ///         .input_key("ticket")
    ///         .min_confidence(0.7)
    ///         .fallback("technical")
    /// }
    /// ```
    #[must_use]
    pub fn decision_model(mut self, decision_model: Arc<dyn DecisionModel>) -> Self {
        self.decision_model = Some(decision_model);
        self
    }

    fn failed(&self, message: String) -> GraphError {
        GraphError::NodeExecutionFailed { node: self.name.clone(), message }
    }
}

#[async_trait]
impl Node for DecisionNode {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Routes by a model's typed decision"
    }

    fn kind(&self) -> crate::shape::NodeKind {
        crate::shape::NodeKind::ModelStep
    }

    async fn execute(&self, ctx: &NodeContext) -> Result<NodeOutput> {
        if !(0.0..=1.0).contains(&self.min_confidence) {
            return Err(self
                .failed(format!("min_confidence {} is outside 0.0 to 1.0", self.min_confidence)));
        }
        let input = match ctx.state.get(&self.input_key) {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => {
                return Err(self.failed(format!(
                    "state key `{}`, the decision's input, is not set",
                    self.input_key
                )));
            }
        };
        let mut decider = Decider::new(self.model.clone());
        if let Some(config) = ctx.run_config() {
            let app = ctx.config.parent_context.as_ref().map_or_else(
                || crate::node::STANDALONE_APP_NAME.to_string(),
                |parent| parent.app_name().to_string(),
            );
            decider = decider.with_scope(ModelCallScope::for_run(&config, &app, &self.name));
        }
        if let Some(instruction) = &self.instruction {
            decider = decider.with_instruction(instruction.clone());
        }
        let observed = self.decision_model.clone().map(Observed::new);
        if let Some(observed) = &observed {
            decider = decider.with_decision_model(observed.clone());
        }
        let decision = decider.decide_among(&self.options, &input).await.map_err(|error| {
            GraphError::AgentFailed { node: self.name.clone(), source: Box::new(error) }
        })?;
        let followed = !decision.unsure && decision.confidence >= self.min_confidence;
        let route = match (followed, &self.fallback) {
            (true, _) => decision.option.clone(),
            (false, Some(fallback)) => fallback.clone(),
            (false, None) if decision.unsure => {
                return Err(self.failed(format!(
                    "decided `{}` below the threshold stored for its question, and has no \
                     fallback route",
                    decision.option
                )));
            }
            (false, None) => {
                return Err(self.failed(format!(
                    "decided `{}` with confidence {:.2}, below min_confidence {:.2}, and has no \
                     fallback route",
                    decision.option, decision.confidence, self.min_confidence
                )));
            }
        };
        tracing::info!(
            node.name = %self.name,
            decision.option = %decision.option,
            decision.confidence = decision.confidence,
            decision.followed = followed,
            decision.unsure = decision.unsure,
            route = %route,
            "graph decision routed"
        );
        let mut record = json!({
            "option": decision.option,
            "rationale": decision.rationale,
            "confidence": decision.confidence,
            "followed": followed,
        });
        if decision.unsure {
            record["unsure"] = json!(true);
        }
        if let Some(observed) = &observed {
            let (readout, confidence_kind) = observed.read();
            record["readout"] = json!(readout);
            record["confidence_kind"] = json!(confidence_kind);
        }
        Ok(NodeOutput::new()
            .with_update(&self.output_key, json!(route))
            .with_update(&format!("{}_decision", self.output_key), record))
    }
}

/// A decision model that records how it answered the [`Decider`]'s question, so the node can
/// write the provenance the [`Decision`](adk_core::Decision) does not carry.
struct Observed {
    inner: Arc<dyn DecisionModel>,
    answered: OnceLock<(Option<Readout>, Option<ConfidenceKind>)>,
}

impl Observed {
    fn new(inner: Arc<dyn DecisionModel>) -> Arc<Self> {
        Arc::new(Self { inner, answered: OnceLock::new() })
    }

    /// The answer's readout and confidence kind; both `None` before any answer.
    fn read(&self) -> (Option<Readout>, Option<ConfidenceKind>) {
        self.answered.get().copied().unwrap_or_default()
    }
}

#[async_trait]
impl DecisionModel for Observed {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn profile(&self) -> DecisionProfile {
        self.inner.profile()
    }

    async fn decide(&self, request: DecisionRequest) -> adk_core::Result<DecisionResponse> {
        let question = request.questions.first().map(|question| question.name.clone());
        let response = self.inner.decide(request).await?;
        let status = question
            .and_then(|name| response.answers.iter().find(|answer| answer.name == name))
            .map(|answer| &answer.status);
        let readout = status.and_then(AnswerStatus::readout);
        let kind = status.and_then(AnswerStatus::confidence).map(|confidence| confidence.kind);
        let _ = self.answered.set((readout, kind));
        Ok(response)
    }
}
