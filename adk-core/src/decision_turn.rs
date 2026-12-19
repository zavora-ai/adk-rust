//! Typed decision turns: one structured reply from any [`Llm`], images in, checked by the
//! caller's validator and repaired within a budget, with a [`Receipt`] for every call.
//!
//! A [`DecisionTurn<T>`] asks its model for one value of `T` and returns it as a
//! [`Receipted<T>`]:
//!
//! | Step | Behaviour |
//! |------|-----------|
//! | Request | The instruction as a `system` content, the input parts — text, `Part::InlineData` images, documents — as one `user` content, and the JSON Schema of `T` (`schemars::schema_for!(T)` or one written by hand) as `GenerateContentConfig::response_schema` |
//! | Tools | None are declared and `tool_choice` is never forced, which Claude 5.x models reject |
//! | Reading | The reply's text, or the JSON inside one Markdown code fence around it, deserialized into `T` |
//! | Validation | The caller's validator ([`DecisionTurn::with_validator`]) accepts the value or returns a message saying what is wrong |
//! | Repair | A reply that does not deserialize, or that the validator rejects, is answered with the message and asked again, at most [`repair_budget`](DecisionTurn::with_repair_budget) times |
//! | Metering | Every call runs in the [explicit scope](DecisionTurn::with_scope) or the current [`ModelCallScope`], so run budgets, the spend ledger and receipt sinks apply |
//! | Receipts | One [`Receipt`] per call, in call order: the scope's receipt when the call was metered, otherwise one built from the call's responses |
//!
//! # Example
//!
//! ```
//! use std::sync::Arc;
//!
//! use adk_core::{
//!     Content, DecisionTurn, Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, Result,
//!     async_trait,
//! };
//! use serde::Deserialize;
//!
//! #[derive(Debug, Deserialize, schemars::JsonSchema)]
//! struct Review {
//!     finished: bool,
//!     notes: String,
//! }
//!
//! /// Replies with one fixed review.
//! struct Critic;
//!
//! #[async_trait]
//! impl Llm for Critic {
//!     fn name(&self) -> &str {
//!         "claude-sonnet-5-5"
//!     }
//!
//!     async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
//!         let reply = r#"{"finished": true, "notes": "The horizon is level."}"#;
//!         let response = LlmResponse {
//!             content: Some(Content::new("model").with_text(reply)),
//!             turn_complete: true,
//!             ..Default::default()
//!         };
//!         Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
//!     }
//! }
//!
//! # async fn demo() -> Result<()> {
//! let review = DecisionTurn::<Review>::new(Arc::new(Critic), schemars::schema_for!(Review))
//!     .with_instruction("Review the painting. Say whether it is finished.")
//!     .with_validator(|review: &Review| {
//!         if review.notes.is_empty() { Err("notes must not be empty".to_string()) } else { Ok(()) }
//!     })
//!     .with_repair_budget(2)
//!     .run(vec![
//!         Part::text_part("The third pass of the harbour study."),
//!         Part::inline_data("image/png", vec![0x89, 0x50, 0x4e, 0x47]),
//!     ])
//!     .await?;
//! assert!(review.value.finished);
//! assert_eq!((review.repaired, review.receipts.len()), (0, 1));
//! assert_eq!(review.receipts[0].requested_model, "claude-sonnet-5-5");
//! # Ok(())
//! # }
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(demo()).unwrap();
//! ```

use std::fmt;
use std::sync::Arc;

use futures::StreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::receipt::ReceiptDraft;
use crate::{
    AdkError, Content, ErrorCategory, ErrorComponent, GenerateContentConfig, Llm, LlmRequest,
    ModelCallScope, Part, Receipt, Result,
};

/// The error code of a [`DecisionTurn`] whose replies are still rejected when its repair
/// budget is spent. The error's `details.metadata["receipts"]` holds the receipt of every call.
pub const DECISION_TURN_REJECTED_CODE: &str = "decision_turn.rejected";

/// The error code of a [`DecisionTurn`] run with no input.
pub const DECISION_TURN_INVALID_INPUT_CODE: &str = "decision_turn.invalid_input";

/// The key of the receipts in the metadata of a [`DECISION_TURN_REJECTED_CODE`] error.
pub const DECISION_TURN_RECEIPTS_KEY: &str = "receipts";

/// The repairs a [`DecisionTurn`] makes unless
/// [`with_repair_budget`](DecisionTurn::with_repair_budget) sets another number.
pub const DEFAULT_REPAIR_BUDGET: u32 = 1;

type Validator<T> = Arc<dyn Fn(&T) -> std::result::Result<(), String> + Send + Sync>;

/// One typed model turn: structured output of type `T` over any [`Llm`], images in, checked by
/// the caller's validator and repaired within a budget.
///
/// The turn sends the JSON Schema of `T` given to [`new`](Self::new) — `schemars::schema_for!(T)`
/// for a type that derives `schemars::JsonSchema`, or a schema written by hand. The
/// [module documentation](self) lists how a turn is sent, read, validated and repaired.
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use adk_core::{DecisionTurn, Llm, Part};
/// use serde::Deserialize;
///
/// #[derive(Deserialize, schemars::JsonSchema)]
/// struct Pass {
///     strokes: Vec<String>,
/// }
///
/// async fn paint(model: Arc<dyn Llm>, canvas_png: Vec<u8>) -> adk_core::Result<Vec<String>> {
///     let pass = DecisionTurn::<Pass>::new(model, schemars::schema_for!(Pass))
///         .with_instruction("Plan the next pass over the canvas, at most twelve strokes.")
///         .with_validator(|pass: &Pass| match pass.strokes.len() {
///             1..=12 => Ok(()),
///             count => Err(format!("{count} strokes; plan between 1 and 12")),
///         })
///         .run(vec![Part::inline_data("image/png", canvas_png)])
///         .await?;
///     Ok(pass.value.strokes)
/// }
/// ```
pub struct DecisionTurn<T> {
    model: Arc<dyn Llm>,
    instruction: Option<String>,
    schema: Value,
    validator: Option<Validator<T>>,
    repair_budget: u32,
    config: GenerateContentConfig,
    scope: Option<ModelCallScope>,
}

impl<T> Clone for DecisionTurn<T> {
    fn clone(&self) -> Self {
        Self {
            model: Arc::clone(&self.model),
            instruction: self.instruction.clone(),
            schema: self.schema.clone(),
            validator: self.validator.clone(),
            repair_budget: self.repair_budget,
            config: self.config.clone(),
            scope: self.scope.clone(),
        }
    }
}

impl<T> fmt::Debug for DecisionTurn<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecisionTurn")
            .field("model", &self.model.name())
            .field("instruction", &self.instruction)
            .field("validated", &self.validator.is_some())
            .field("repair_budget", &self.repair_budget)
            .field("scoped", &self.scope.is_some())
            .finish_non_exhaustive()
    }
}

impl<T> DecisionTurn<T> {
    /// A turn that asks `model` for a value of `T` matching `schema`, with no instruction, no
    /// validator and a repair budget of [`DEFAULT_REPAIR_BUDGET`].
    ///
    /// `schema` is the JSON Schema of `T`: `schemars::schema_for!(T)` derives it from a type
    /// that derives `schemars::JsonSchema`, and a `serde_json::Value` gives one written by hand.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use adk_core::{DecisionTurn, Llm};
    /// use serde_json::{Value, json};
    ///
    /// fn verdict(model: Arc<dyn Llm>) -> DecisionTurn<Value> {
    ///     DecisionTurn::new(
    ///         model,
    ///         json!({
    ///             "type": "object",
    ///             "properties": { "verdict": { "type": "string", "enum": ["keep", "return", "rollback"] } },
    ///             "required": ["verdict"],
    ///             "additionalProperties": false
    ///         }),
    ///     )
    /// }
    /// ```
    pub fn new(model: Arc<dyn Llm>, schema: impl Into<Value>) -> Self {
        Self {
            model,
            instruction: None,
            schema: schema.into(),
            validator: None,
            repair_budget: DEFAULT_REPAIR_BUDGET,
            config: GenerateContentConfig::default(),
            scope: None,
        }
    }

    /// What to decide and how, sent as the turn's `system` content.
    #[must_use]
    pub fn with_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    /// Checks each value the model returns: `Ok(())` accepts it, and `Err(message)` rejects it
    /// and, within the repair budget, sends `message` back to the model as the repair prompt.
    ///
    /// The message is the model's only guidance, so it names what is wrong and what a valid
    /// value looks like.
    #[must_use]
    pub fn with_validator(
        mut self,
        validator: impl Fn(&T) -> std::result::Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.validator = Some(Arc::new(validator));
        self
    }

    /// The most repairs the turn makes: a turn calls its model at most `repairs + 1` times.
    /// `0` makes one call and fails on the first rejected reply.
    #[must_use]
    pub fn with_repair_budget(mut self, repairs: u32) -> Self {
        self.repair_budget = repairs;
        self
    }

    /// The generation settings of every call — output cap, effort, request options in
    /// `extensions` — except `response_schema`, which the turn sets to its schema.
    #[must_use]
    pub fn with_config(mut self, config: GenerateContentConfig) -> Self {
        self.config = config;
        self
    }

    /// Meters every call against `scope`, whether or not another scope is current.
    #[must_use]
    pub fn with_scope(mut self, scope: ModelCallScope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// The JSON Schema the turn sends as its response schema.
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    /// The most repairs the turn makes.
    pub fn repair_budget(&self) -> u32 {
        self.repair_budget
    }

    /// The digest of the turn's first request for `input` ([`Receipt::digest_request`]): the
    /// model, instruction, schema, settings and every input part, images included.
    ///
    /// It equals the `input_digest` of the first call's receipt, and stays the same for the
    /// same turn and input in every process, so it identifies the turn's input before any call.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use adk_core::{DecisionTurn, Llm, Part};
    ///
    /// fn same_input(model: Arc<dyn Llm>) -> bool {
    ///     let turn = DecisionTurn::<bool>::new(model, schemars::schema_for!(bool))
    ///         .with_instruction("Is the canvas finished?");
    ///     let canvas = |bytes: Vec<u8>| vec![Part::inline_data("image/png", bytes)];
    ///     turn.input_digest(&canvas(vec![1, 2])) != turn.input_digest(&canvas(vec![1, 3]))
    /// }
    /// ```
    pub fn input_digest(&self, input: &[Part]) -> String {
        Receipt::digest_request(&self.first_request(input.to_vec()))
    }

    fn first_request(&self, input: Vec<Part>) -> LlmRequest {
        let mut contents = Vec::with_capacity(2);
        if let Some(instruction) = &self.instruction {
            contents.push(Content::new("system").with_text(instruction.clone()));
        }
        contents.push(Content { role: "user".to_string(), parts: input });
        let mut config = self.config.clone();
        config.response_schema = Some(self.schema.clone());
        LlmRequest::new(self.model.name(), contents).with_config(config)
    }
}

impl<T: DeserializeOwned + Send> DecisionTurn<T> {
    /// Asks the model for a `T` about `input` and returns it with the receipt of every call.
    ///
    /// # Errors
    ///
    /// Returns `decision_turn.invalid_input` (`InvalidInput`) when `input` is empty,
    /// [`DECISION_TURN_REJECTED_CODE`] when the last reply the repair budget allows still does
    /// not deserialize or is rejected by the validator — with every call's receipt under
    /// [`DECISION_TURN_RECEIPTS_KEY`] in the error's metadata — and the model's or the scope's
    /// error when a call fails or is refused, such as an exhausted run budget. A metered
    /// call's receipt is in the scope's sinks whatever the outcome.
    pub async fn run(&self, input: Vec<Part>) -> Result<Receipted<T>> {
        if input.is_empty() {
            return Err(AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                DECISION_TURN_INVALID_INPUT_CODE,
                "a decision turn needs input: pass at least one text, image or document part",
            ));
        }
        let mut request = self.first_request(input);
        let mut receipts = Vec::with_capacity(1);
        let mut repaired = 0;
        loop {
            let requested_model = request.model.clone();
            let input_digest = Receipt::digest_request(&request);
            let mut responses = match &self.scope {
                Some(scope) => scope.generate(self.model.as_ref(), request.clone(), false).await?,
                None => {
                    crate::generate_metered(self.model.as_ref(), request.clone(), false).await?
                }
            };
            let mut draft =
                ReceiptDraft::new(requested_model.clone(), input_digest.clone(), None, Vec::new());
            let mut metered = None;
            let mut reply = String::new();
            while let Some(response) = responses.next().await {
                let response = response?;
                draft.observe(&response);
                if let Some(receipt) = Receipt::of_response(response.provider_metadata.as_ref()) {
                    metered = Some(receipt);
                }
                if response.partial {
                    continue;
                }
                if let Some(content) = &response.content {
                    reply.extend(content.parts.iter().filter_map(Part::text));
                }
            }
            receipts.push(
                metered
                    .or_else(|| draft.finish())
                    .unwrap_or_else(|| Receipt::new(requested_model, input_digest)),
            );

            let rejection = match read_reply::<T>(&reply) {
                Ok(value) => match self.validator.as_ref().map(|validator| validator(&value)) {
                    None | Some(Ok(())) => {
                        return Ok(Receipted { value, receipts, repaired, replayed: false });
                    }
                    Some(Err(message)) => message,
                },
                Err(message) => message,
            };
            if repaired >= self.repair_budget {
                let mut error = AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Internal,
                    DECISION_TURN_REJECTED_CODE,
                    format!(
                        "the model's reply was still rejected after {repaired} repairs: \
                         {rejection}. Raise the repair budget with \
                         `DecisionTurn::with_repair_budget`, or state the rule in the instruction"
                    ),
                );
                if let Ok(receipts) = serde_json::to_value(receipts) {
                    error.details.metadata.insert(DECISION_TURN_RECEIPTS_KEY.to_string(), receipts);
                }
                return Err(error);
            }
            repaired += 1;
            tracing::debug!(
                turn.model = %request.model,
                turn.repair = repaired,
                turn.repair_budget = self.repair_budget,
                "decision turn reply rejected; asking for a repair"
            );
            request.contents.push(Content::new("model").with_text(reply));
            request.contents.push(Content::new("user").with_text(format!(
                "Your reply was rejected: {rejection}\n\nReply again with only the corrected \
                 JSON, matching the response schema."
            )));
        }
    }
}

/// Reads a `T` from `reply`: the whole text, or the JSON inside one Markdown code fence around
/// it. The error is the message a repair sends back to the model.
fn read_reply<T: DeserializeOwned>(reply: &str) -> std::result::Result<T, String> {
    let trimmed = reply.trim();
    if trimmed.is_empty() {
        return Err("the reply held no text; reply with JSON only".to_string());
    }
    // A model asked for structured output sometimes wraps it in a ```json fence.
    let unfenced = trimmed
        .strip_prefix("```")
        .and_then(|rest| rest.strip_suffix("```"))
        .map(|body| body.trim_start_matches(|c: char| c.is_ascii_alphanumeric()).trim())
        .filter(|body| !body.contains("```"))
        .unwrap_or(trimmed);
    serde_json::from_str(unfenced)
        .map_err(|error| format!("the reply is not valid JSON for the response schema ({error})"))
}

/// A value a model returned, with the receipt of every call that produced it.
///
/// # Example
///
/// ```
/// use adk_core::{Receipt, Receipted};
///
/// let receipted: Receipted<bool> = serde_json::from_value(serde_json::json!({
///     "value": true,
///     "receipts": [serde_json::to_value(Receipt::new("gpt-6.2-sol", "sha256:00"))?],
///     "repaired": 0,
///     "replayed": false
/// }))?;
/// assert!(receipted.value);
/// assert_eq!(receipted.receipts[0].requested_model, "gpt-6.2-sol");
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Receipted<T> {
    /// The value, deserialized and accepted by the validator.
    pub value: T,
    /// One receipt per model call, in call order; the last is the call that produced `value`.
    pub receipts: Vec<Receipt>,
    /// How many repairs the turn made: the calls made, less one.
    pub repaired: u32,
    /// Whether the value was returned from a record of an earlier run instead of a model call.
    pub replayed: bool,
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use schemars::JsonSchema;
    use serde_json::json;

    use super::*;
    use crate::{InMemoryReceiptSink, LlmResponse, LlmResponseStream, UsageMetadata};

    #[derive(Debug, PartialEq, Deserialize, JsonSchema)]
    struct Review {
        finished: bool,
        notes: String,
    }

    /// Replies from a script, one per call, and records every request.
    struct Scripted {
        replies: Mutex<VecDeque<&'static str>>,
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl Scripted {
        fn new(replies: &[&'static str]) -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(replies.iter().copied().collect()),
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Llm for Scripted {
        fn name(&self) -> &str {
            "claude-sonnet-5-5"
        }

        async fn generate_content(
            &self,
            request: LlmRequest,
            _stream: bool,
        ) -> Result<LlmResponseStream> {
            self.requests.lock().unwrap().push(request);
            let reply = self.replies.lock().unwrap().pop_front().unwrap_or("{}");
            let response = LlmResponse {
                content: Some(Content::new("model").with_text(reply)),
                usage_metadata: Some(UsageMetadata {
                    prompt_token_count: 100,
                    candidates_token_count: 10,
                    total_token_count: 110,
                    cost: Some(0.000_5),
                    ..Default::default()
                }),
                model: Some("claude-sonnet-5-5-20261201".to_string()),
                turn_complete: true,
                ..Default::default()
            };
            Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
        }
    }

    const VALID: &str = r#"{"finished": true, "notes": "level horizon"}"#;
    const EMPTY_NOTES: &str = r#"{"finished": true, "notes": ""}"#;

    fn notes_required(review: &Review) -> std::result::Result<(), String> {
        if review.notes.is_empty() {
            Err("notes must name what changed".to_string())
        } else {
            Ok(())
        }
    }

    fn text_of(content: &Content) -> String {
        content.parts.iter().filter_map(Part::text).collect()
    }

    #[tokio::test]
    async fn a_valid_reply_returns_the_value_with_its_receipt() {
        let model = Scripted::new(&[VALID]);
        let turn = DecisionTurn::<Review>::new(model.clone(), schemars::schema_for!(Review))
            .with_instruction("Review the painting.")
            .with_validator(notes_required);
        let input = vec![Part::text_part("pass three")];
        let digest = turn.input_digest(&input);

        let reviewed = turn.run(input).await.unwrap();

        assert_eq!(reviewed.value, Review { finished: true, notes: "level horizon".to_string() });
        assert_eq!((reviewed.repaired, reviewed.replayed), (0, false));
        let [receipt] = reviewed.receipts.as_slice() else { panic!("one call, one receipt") };
        assert_eq!(receipt.requested_model, "claude-sonnet-5-5");
        assert_eq!(receipt.served_model.as_deref(), Some("claude-sonnet-5-5-20261201"));
        assert_eq!(receipt.cost_micro_usd, Some(500));
        assert_eq!(receipt.input_digest, digest);

        let [request] = model.requests().try_into().unwrap();
        assert_eq!(Receipt::digest_request(&request), digest);
        assert_eq!(request.contents[0].role, "system");
        assert_eq!(text_of(&request.contents[0]), "Review the painting.");
        assert_eq!(request.contents[1].parts, vec![Part::text_part("pass three")]);
        let schema = request.config.unwrap().response_schema.unwrap();
        assert_eq!(&schema, turn.schema());
        assert_eq!(schema["properties"]["finished"]["type"], "boolean");
        assert!(request.tools.is_empty(), "a turn declares no tools and forces no tool choice");
    }

    #[tokio::test]
    async fn a_rejected_reply_is_repaired_with_the_validators_message() {
        let model = Scripted::new(&[EMPTY_NOTES, VALID]);
        let reviewed = DecisionTurn::<Review>::new(model.clone(), schemars::schema_for!(Review))
            .with_validator(notes_required)
            .run(vec![Part::text_part("pass three")])
            .await
            .unwrap();

        assert_eq!(reviewed.value.notes, "level horizon");
        assert_eq!((reviewed.repaired, reviewed.receipts.len()), (1, 2));
        let requests = model.requests();
        let repair = &requests[1].contents;
        assert_eq!(repair.len(), 3, "the input, the rejected reply and the repair prompt");
        assert_eq!(repair[0], requests[0].contents[0]);
        assert_eq!((repair[1].role.as_str(), text_of(&repair[1])), ("model", EMPTY_NOTES.into()));
        assert_eq!(repair[2].role, "user");
        assert!(text_of(&repair[2]).contains("notes must name what changed"));
        assert_eq!(reviewed.receipts[1].input_digest, Receipt::digest_request(&requests[1]));
        assert_ne!(reviewed.receipts[0].input_digest, reviewed.receipts[1].input_digest);
    }

    #[tokio::test]
    async fn a_reply_that_does_not_deserialize_is_repaired_and_a_fence_is_read() {
        let fenced = "```json\n{\"finished\": false, \"notes\": \"sky too dark\"}\n```";
        let model = Scripted::new(&["The painting looks finished.", fenced]);
        let reviewed = DecisionTurn::<Review>::new(model.clone(), schemars::schema_for!(Review))
            .run(vec![Part::text_part("pass four")])
            .await
            .unwrap();

        assert_eq!(reviewed.value, Review { finished: false, notes: "sky too dark".to_string() });
        assert_eq!(reviewed.repaired, 1);
        let prompt = text_of(&model.requests()[1].contents[2]);
        assert!(prompt.contains("not valid JSON for the response schema"), "{prompt}");
    }

    #[tokio::test]
    async fn the_repair_budget_bounds_the_calls() {
        let model = Scripted::new(&[EMPTY_NOTES; 5]);
        let error = DecisionTurn::<Review>::new(model.clone(), schemars::schema_for!(Review))
            .with_validator(notes_required)
            .with_repair_budget(2)
            .run(vec![Part::text_part("pass five")])
            .await
            .unwrap_err();

        assert_eq!(model.requests().len(), 3, "one call and two repairs");
        assert_eq!(error.code, DECISION_TURN_REJECTED_CODE);
        assert!(error.message.contains("notes must name what changed"), "{}", error.message);
        let receipts: Vec<Receipt> =
            serde_json::from_value(error.details.metadata[DECISION_TURN_RECEIPTS_KEY].clone())
                .unwrap();
        assert_eq!(receipts.len(), 3);
    }

    #[tokio::test]
    async fn a_zero_budget_makes_one_call() {
        let model = Scripted::new(&[EMPTY_NOTES, VALID]);
        let error = DecisionTurn::<Review>::new(model.clone(), schemars::schema_for!(Review))
            .with_validator(notes_required)
            .with_repair_budget(0)
            .run(vec![Part::text_part("pass six")])
            .await
            .unwrap_err();

        assert_eq!(error.code, DECISION_TURN_REJECTED_CODE);
        assert_eq!(model.requests().len(), 1);
    }

    #[tokio::test]
    async fn images_reach_the_model_and_its_digest() {
        let model = Scripted::new(&[VALID, VALID]);
        let turn = DecisionTurn::<Review>::new(model.clone(), schemars::schema_for!(Review))
            .with_instruction("Review it.");
        let canvas = |bytes: Vec<u8>| {
            vec![Part::text_part("the canvas"), Part::inline_data("image/png", bytes)]
        };
        assert_ne!(
            turn.input_digest(&canvas(vec![1, 2, 3])),
            turn.input_digest(&canvas(vec![1, 2, 4]))
        );

        let reviewed = turn.run(canvas(vec![1, 2, 3])).await.unwrap();

        let [request] = model.requests().try_into().unwrap();
        assert_eq!(request.contents[1].parts, canvas(vec![1, 2, 3]));
        assert_eq!(reviewed.receipts[0].input_digest, turn.input_digest(&canvas(vec![1, 2, 3])));
    }

    #[tokio::test]
    async fn a_metered_turn_returns_the_receipts_its_scope_stored() {
        let sink = Arc::new(InMemoryReceiptSink::new());
        let scope = ModelCallScope::new().with_receipt_sink(sink.clone());
        let model = Scripted::new(&[EMPTY_NOTES, VALID]);
        let reviewed = DecisionTurn::<Review>::new(model, schemars::schema_for!(Review))
            .with_validator(notes_required)
            .with_scope(scope)
            .run(vec![Part::text_part("pass seven")])
            .await
            .unwrap();

        assert_eq!(reviewed.receipts, sink.receipts().await);
        assert_eq!(reviewed.receipts.len(), 2);
    }

    #[tokio::test]
    async fn a_hand_written_schema_and_settings_are_sent() {
        let model = Scripted::new(&[r#"{"verdict": "keep"}"#]);
        let schema = json!({
            "type": "object",
            "properties": { "verdict": { "type": "string", "enum": ["keep", "return"] } },
            "required": ["verdict"]
        });
        let config = GenerateContentConfig {
            max_output_tokens: Some(700),
            response_schema: Some(json!({ "ignored": true })),
            ..Default::default()
        };
        let verdict = DecisionTurn::<Value>::new(model.clone(), schema.clone())
            .with_config(config)
            .run(vec![Part::text_part("pass eight")])
            .await
            .unwrap();

        assert_eq!(verdict.value, json!({ "verdict": "keep" }));
        let config = model.requests()[0].config.clone().unwrap();
        assert_eq!((config.max_output_tokens, config.response_schema), (Some(700), Some(schema)));
    }

    #[tokio::test]
    async fn a_turn_without_input_is_refused_before_any_call() {
        let model = Scripted::new(&[VALID]);
        let error = DecisionTurn::<Review>::new(model.clone(), schemars::schema_for!(Review))
            .run(Vec::new())
            .await
            .unwrap_err();
        assert_eq!(error.code, DECISION_TURN_INVALID_INPUT_CODE);
        assert!(model.requests().is_empty());
    }

    #[test]
    fn receipted_round_trips_in_camel_case() {
        let receipted = Receipted {
            value: json!({ "verdict": "keep" }),
            receipts: vec![Receipt::new("gpt-6.2-sol", "sha256:00")],
            repaired: 1,
            replayed: false,
        };
        let value = serde_json::to_value(&receipted).unwrap();
        assert_eq!(value["repaired"], 1);
        assert_eq!(value["receipts"][0]["requestedModel"], "gpt-6.2-sol");
        assert_eq!(serde_json::from_value::<Receipted<Value>>(value).unwrap(), receipted);
    }
}
