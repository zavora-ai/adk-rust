//! Decisions delegation, transcript triggers, and the `decision.event`s both produce, read as
//! [`DecisionResponse`]s.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};

use adk_core::{
    Answer, AnswerStatus, ChoiceKey, Confidence, ConfidenceKind, DecisionOutcome, DecisionResponse,
    ModalityUsage, NamedAnswer, NamedQuestion, PROBABILITY_TOLERANCE, QuestionKind, Readout,
    Receipt, ScoreLevel,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::config::{LiveConfig, LiveDelegationMode, ack_delay};
use super::events::LiveEvent;
use super::session::LiveSession;
use crate::error::{RealtimeError, Result};

/// The Decisions model a [`DecisionsBackend`] selects, and the model a receipt names for a
/// [`TranscriptTrigger`] that sets none.
pub const DEFAULT_DECISIONS_MODEL: &str = "gpt-6-luna";

/// The provider a decision receipt names: Live calls OpenAI Decisions.
const RECEIPT_PROVIDER: &str = "openai-decisions";
const MAX_QUESTIONS: usize = 64;
const MAX_CHOICES: usize = 255;
const MAX_LEVELS: usize = 10;
const MAX_TRIGGERS: usize = 2;
/// How far from 1 a reported distribution may sum, as `adk-model` reads Decisions replies.
const REPORTED_MASS_TOLERANCE: f64 = 0.01;
const REFUSAL_REASON: &str = "OpenAI Decisions refused this question";
/// Extension questions Live passes to Decisions: the OpenAI keys `adk-model` accepts.
const EXTENSION_PROVIDERS: [&str; 2] = ["openai", RECEIPT_PROVIDER];
const INPUT_TRANSCRIPT: &str = "session.input_transcript.delta";
const OUTPUT_TRANSCRIPT: &str = "session.output_transcript.delta";

/// The questions Live asks OpenAI Decisions under Decisions delegation: instead of a task for
/// the application or a Responses model, each delegation comes back as a
/// [`LiveEvent::Decision`] carrying its delegation ID. The application applies the answers and
/// tells Live through a thinking or commentary append.
///
/// The questions take the shared [`NamedQuestion`] kinds: binary (a Decisions `predicate`),
/// choice (2–255 options) and score (2–10 levels), plus extension questions for `openai`.
/// A delegation takes 1–64 questions with unique names. The API key needs the
/// `api.decisions.write` scope.
///
/// # Example
///
/// ```
/// use adk_core::{NamedQuestion, QuestionKind};
/// use adk_realtime::openai::live::{DecisionsBackend, LiveConfig, LiveDelegationMode};
///
/// let backend = DecisionsBackend::new(vec![
///     NamedQuestion::new("wants_refund", "Is the caller asking for a refund?", QuestionKind::binary()),
///     NamedQuestion::new("mood", "How upset is the caller?", QuestionKind::score(["calm", "annoyed", "angry"])),
/// ])
/// .with_instructions("Judge the caller's latest request.");
/// let config = LiveConfig::new("You answer a returns line.")
///     .with_delegation(LiveDelegationMode::Decisions(backend));
/// # let _ = config;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionsBackend {
    model: String,
    questions: Vec<NamedQuestion>,
    instructions: Option<String>,
    ack_delay_ms: Option<u16>,
}

impl DecisionsBackend {
    /// A backend asking `questions` on [`DEFAULT_DECISIONS_MODEL`].
    pub fn new(questions: Vec<NamedQuestion>) -> Self {
        Self {
            model: DEFAULT_DECISIONS_MODEL.to_string(),
            questions,
            instructions: None,
            ack_delay_ms: None,
        }
    }

    /// Selects the Decisions model.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Sets instructions Decisions reads with every question.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Sets how long Live waits before an automatic acknowledgement, 0–800 ms.
    #[must_use]
    pub fn with_ack_delay_ms(mut self, delay: u16) -> Self {
        self.ack_delay_ms = Some(delay);
        self
    }

    /// The Decisions model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The questions, in the order their answers come back.
    pub fn questions(&self) -> &[NamedQuestion] {
        &self.questions
    }

    pub(crate) fn to_wire(&self) -> Result<Value> {
        if self.model.trim().is_empty() {
            return Err(RealtimeError::config(format!(
                "set the Decisions model, such as {DEFAULT_DECISIONS_MODEL}"
            )));
        }
        let mut decisions = json!({
            "model": self.model,
            "questions": questions_wire(&self.questions, "Decisions delegation")?,
        });
        if let Some(instructions) = &self.instructions {
            if instructions.trim().is_empty() {
                return Err(RealtimeError::config(
                    "the Decisions instructions are empty; leave them unset instead",
                ));
            }
            decisions["instructions"] = json!(instructions);
        }
        let mut delegation = json!({ "type": "decisions", "decisions": decisions });
        if let Some(delay) = self.ack_delay_ms {
            delegation["acknowledgement_delay_ms"] = json!(ack_delay(delay)?);
        }
        Ok(delegation)
    }
}

/// The transcript stream a [`TranscriptTrigger`] watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TranscriptSource {
    /// What the caller says (`session.input_transcript.delta`).
    Input,
    /// What Live says (`session.output_transcript.delta`).
    Output,
}

impl TranscriptSource {
    /// The transcript event the source names.
    pub fn event_type(self) -> &'static str {
        match self {
            Self::Input => INPUT_TRANSCRIPT,
            Self::Output => OUTPUT_TRANSCRIPT,
        }
    }

    fn from_event_type(event_type: &str) -> Option<Self> {
        match event_type {
            INPUT_TRANSCRIPT => Some(Self::Input),
            OUTPUT_TRANSCRIPT => Some(Self::Output),
            _ => None,
        }
    }
}

/// Questions Decisions answers as one side of the conversation is transcribed, alongside any
/// delegation mode. Each answer set arrives as a [`LiveEvent::Decision`] with the trigger's ID.
///
/// A session takes at most two triggers, one per [`TranscriptSource`]. Uses the guide
/// documents: an avatar's expression from the caller's speech, an output guardrail that
/// flags a claim for checking, and forcing a delegation ([`ForceDelegation`]).
///
/// A trigger answer is advisory: it never authorizes a tool call.
///
/// # Example
///
/// ```
/// use adk_core::{NamedQuestion, QuestionKind};
/// use adk_realtime::openai::live::{LiveConfig, TranscriptSource, TranscriptTrigger};
///
/// let trigger = TranscriptTrigger::new(
///     TranscriptSource::Input,
///     vec![NamedQuestion::new(
///         "is_command",
///         "Is the caller asking the assistant to do something now?",
///         QuestionKind::binary(),
///     )],
/// );
/// let config = LiveConfig::new("You run the kitchen display.").with_triggers(vec![trigger]);
/// # let _ = config;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptTrigger {
    source: TranscriptSource,
    questions: Vec<NamedQuestion>,
    model: Option<String>,
}

impl TranscriptTrigger {
    /// A trigger asking `questions` (1–64, unique names) of `source`'s transcript.
    pub fn new(source: TranscriptSource, questions: Vec<NamedQuestion>) -> Self {
        Self { source, questions, model: None }
    }

    /// Selects the Decisions model; Live chooses when unset.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// The transcript the trigger watches.
    pub fn source(&self) -> TranscriptSource {
        self.source
    }

    /// The questions, in the order their answers come back.
    pub fn questions(&self) -> &[NamedQuestion] {
        &self.questions
    }

    fn to_wire(&self) -> Result<Value> {
        let mut decisions = json!({ "questions": questions_wire(&self.questions, "a trigger")? });
        if let Some(model) = &self.model {
            if model.trim().is_empty() {
                return Err(RealtimeError::config(
                    "a trigger's Decisions model is empty; leave it unset instead",
                ));
            }
            decisions["model"] = json!(model);
        }
        Ok(json!({
            "type": "decisions",
            "event_type": self.source.event_type(),
            "decisions": decisions,
        }))
    }
}

/// The `triggers` list: at most two, one per transcript.
pub(crate) fn triggers_wire(triggers: &[TranscriptTrigger]) -> Result<Value> {
    if triggers.len() > MAX_TRIGGERS {
        return Err(RealtimeError::config(format!(
            "{} triggers given; GPT-Live takes at most {MAX_TRIGGERS}, one per transcript",
            triggers.len()
        )));
    }
    if let [first, second] = triggers
        && first.source == second.source
    {
        return Err(RealtimeError::config(
            "both triggers watch the same transcript; GPT-Live takes one per transcript, so merge their questions",
        ));
    }
    triggers.iter().map(TranscriptTrigger::to_wire).collect::<Result<Vec<_>>>().map(Value::Array)
}

/// Questions as Decisions takes them, refused before sending when Live would refuse them.
fn questions_wire(questions: &[NamedQuestion], owner: &str) -> Result<Vec<Value>> {
    if questions.is_empty() || questions.len() > MAX_QUESTIONS {
        return Err(RealtimeError::config(format!(
            "{owner} has {} questions; GPT-Live takes 1 to {MAX_QUESTIONS}",
            questions.len()
        )));
    }
    let mut names = HashSet::with_capacity(questions.len());
    questions
        .iter()
        .map(|question| {
            if question.name.trim().is_empty() || !names.insert(question.name.as_str()) {
                return Err(RealtimeError::config(format!(
                    "question `{}` in {owner} has an empty or repeated name; each answer comes back under its question's name",
                    question.name
                )));
            }
            wire_question(question)
        })
        .collect()
}

fn wire_question(question: &NamedQuestion) -> Result<Value> {
    let name = &question.name;
    match &question.kind {
        QuestionKind::Binary { true_description, false_description, .. } => {
            let mut instructions = question.text.clone();
            for (label, description) in
                [("True", true_description.as_deref()), ("False", false_description.as_deref())]
            {
                if let Some(description) = described(description) {
                    instructions = format!("{instructions}\n{label} means: {description}");
                }
            }
            Ok(json!({ "type": "predicate", "name": name, "instructions": instructions }))
        }
        QuestionKind::Choice { options, descriptions, .. } => {
            let distinct: HashSet<&ChoiceKey> = options.iter().collect();
            if !(2..=MAX_CHOICES).contains(&options.len()) || distinct.len() != options.len() {
                return Err(RealtimeError::config(format!(
                    "question `{name}` has {} options; Decisions takes 2 to {MAX_CHOICES} distinct ones",
                    options.len()
                )));
            }
            let choices: Vec<Value> = options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let mut choice = Map::new();
                    choice.insert("value".to_string(), choice_value(option));
                    if let Some(description) =
                        described(descriptions.get(index).and_then(Option::as_deref))
                    {
                        choice.insert("description".to_string(), json!(description));
                    }
                    Value::Object(choice)
                })
                .collect();
            Ok(json!({
                "type": "choice",
                "name": name,
                "instructions": question.text,
                "choices": choices,
            }))
        }
        QuestionKind::Score { levels, .. } => {
            if !(2..=MAX_LEVELS).contains(&levels.len()) {
                return Err(RealtimeError::config(format!(
                    "question `{name}` has {} levels; Decisions takes 2 to {MAX_LEVELS}",
                    levels.len()
                )));
            }
            let levels: Vec<Value> = levels
                .iter()
                .map(|level| {
                    let mut wire = Map::new();
                    wire.insert("label".to_string(), json!(level.label));
                    if let Some(description) = described(level.description.as_deref()) {
                        wire.insert("description".to_string(), json!(description));
                    }
                    Value::Object(wire)
                })
                .collect();
            Ok(json!({
                "type": "score",
                "name": name,
                "instructions": question.text,
                "levels": levels,
            }))
        }
        QuestionKind::Extension { provider, body, .. } => {
            if !EXTENSION_PROVIDERS.contains(&provider.as_str()) {
                return Err(RealtimeError::config(format!(
                    "question `{name}` is an extension question for `{provider}`; GPT-Live asks OpenAI Decisions, so give it as an `openai` extension or a shared kind"
                )));
            }
            let Some(fields) = body.as_object() else {
                return Err(RealtimeError::config(format!(
                    "the extension question `{name}` is not a JSON object; give the question as OpenAI Decisions takes it"
                )));
            };
            let mut fields = fields.clone();
            fields.insert("name".to_string(), json!(name));
            Ok(Value::Object(fields))
        }
        _ => Err(RealtimeError::config(format!(
            "question `{name}` is of a kind GPT-Live's Decisions call does not answer"
        ))),
    }
}

/// `description` unless it is absent or blank.
fn described(description: Option<&str>) -> Option<&str> {
    description.filter(|description| !description.trim().is_empty())
}

fn choice_value(option: &ChoiceKey) -> Value {
    match option {
        ChoiceKey::Text(text) => json!(text),
        ChoiceKey::Bool(value) => json!(value),
        _ => json!(option.to_string()),
    }
}

/// One `decision.event` (`decision.completed`), read like any decision model's reply.
///
/// Events can arrive out of order; the IDs say what each answers.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct LiveDecision {
    /// The Decisions delegation answered, or `None` for a trigger or an on-demand decision.
    pub delegation_id: Option<String>,
    /// The trigger that fired, or `None`.
    pub trigger_id: Option<String>,
    /// The event the decision answered, such as `session.input_transcript.delta`.
    pub source_event_type: Option<String>,
    /// The ID of the event the decision answered.
    pub source_event_id: Option<String>,
    /// The answers, one per question in question order, each [`Readout::Native`]; the receipt
    /// names the requested and served model and the token usage.
    pub response: DecisionResponse,
}

impl LiveDecision {
    /// The transcript a trigger decision answered.
    pub fn source(&self) -> Option<TranscriptSource> {
        self.source_event_type.as_deref().and_then(TranscriptSource::from_event_type)
    }
}

/// The questions behind one set of answers, and the model they were asked of.
#[derive(Debug, Clone, PartialEq)]
struct QuestionSet {
    model: String,
    questions: Vec<NamedQuestion>,
}

/// The questions a session's `decision.event`s answer: its Decisions delegation and its
/// triggers.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct DecisionSets {
    delegation: Option<QuestionSet>,
    input: Option<QuestionSet>,
    output: Option<QuestionSet>,
}

impl DecisionSets {
    pub(crate) fn from_config(config: &LiveConfig) -> Self {
        let mut sets = Self::default();
        sets.set_delegation(config.delegation());
        sets.set_triggers(config.triggers());
        sets
    }

    pub(crate) fn set_delegation(&mut self, delegation: &LiveDelegationMode) {
        if let LiveDelegationMode::Decisions(backend) = delegation {
            self.delegation = Some(QuestionSet {
                model: backend.model.clone(),
                questions: backend.questions.clone(),
            });
        }
    }

    /// Replaces the trigger questions, as a `triggers` update replaces the list.
    pub(crate) fn set_triggers(&mut self, triggers: &[TranscriptTrigger]) {
        self.input = None;
        self.output = None;
        for trigger in triggers {
            let set = QuestionSet {
                model: trigger.model.clone().unwrap_or_else(|| DEFAULT_DECISIONS_MODEL.into()),
                questions: trigger.questions.clone(),
            };
            match trigger.source {
                TranscriptSource::Input => self.input = Some(set),
                TranscriptSource::Output => self.output = Some(set),
            }
        }
    }

    /// The set an event answers: its delegation's, its transcript's trigger's, else (an
    /// on-demand decision) the set holding every question the answers name.
    fn resolve(&self, wire: &DecisionEventWire, names: &[&str]) -> Option<&QuestionSet> {
        if wire.delegation_id.is_some() {
            return self.delegation.as_ref();
        }
        match wire.source_event_type.as_deref().and_then(TranscriptSource::from_event_type) {
            Some(TranscriptSource::Input) => return self.input.as_ref(),
            Some(TranscriptSource::Output) => return self.output.as_ref(),
            None => {}
        }
        [&self.delegation, &self.input, &self.output]
            .into_iter()
            .flatten()
            .find(|set| {
                !names.is_empty()
                    && names.iter().all(|name| set.questions.iter().any(|q| q.name == *name))
            })
            .or(self.delegation.as_ref())
    }
}

#[derive(Deserialize)]
pub(crate) struct DecisionEventWire {
    #[serde(default)]
    delegation_id: Option<String>,
    #[serde(default)]
    trigger_id: Option<String>,
    #[serde(default)]
    source_event_type: Option<String>,
    #[serde(default)]
    source_event_id: Option<String>,
    #[serde(default)]
    event: Value,
}

/// Reads a completed decision against the session's questions; `None` for another inner event
/// or answers to questions the session does not know.
pub(crate) fn read_decision_event(
    wire: DecisionEventWire,
    sets: Option<&DecisionSets>,
) -> Option<LiveDecision> {
    if wire.event.get("type").and_then(Value::as_str) != Some("decision.completed") {
        return None;
    }
    let decision = wire.event.get("decision")?;
    let answers = decision.get("answers").and_then(Value::as_array)?;
    let names: Vec<&str> =
        answers.iter().filter_map(|answer| answer.get("name").and_then(Value::as_str)).collect();
    let set = sets?.resolve(&wire, &names)?;
    let mut by_name: HashMap<&str, &Value> = HashMap::with_capacity(answers.len());
    for (index, answer) in answers.iter().enumerate() {
        // Answers come back in question order, so an unnamed one is the question at its
        // position.
        let name = answer
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| set.questions.get(index).map(|question| question.name.as_str()));
        if let Some(name) = name {
            by_name.entry(name).or_insert(answer);
        }
    }
    let named = set
        .questions
        .iter()
        .map(|question| {
            let status = match by_name.get(question.name.as_str()) {
                Some(answer) => read_answer(question, answer),
                None => {
                    AnswerStatus::unavailable("the decision carried no answer to this question")
                }
            };
            NamedAnswer::new(question.name.clone(), status)
        })
        .collect();
    let digest = Receipt::digest_json(&json!({
        "delegation_id": wire.delegation_id,
        "trigger_id": wire.trigger_id,
        "source_event_type": wire.source_event_type,
        "source_event_id": wire.source_event_id,
        "questions": set.questions.iter().map(|question| &question.name).collect::<Vec<_>>(),
    }));
    let mut receipt = Receipt::new(set.model.clone(), digest).with_provider(RECEIPT_PROVIDER);
    if let Some(model) = decision.get("model").and_then(Value::as_str) {
        receipt = receipt.with_served_model(model);
    }
    if let Some(usage) = decision.get("usage").filter(|usage| usage.is_object()) {
        receipt = receipt.with_usage(modality_usage(usage));
    }
    Some(LiveDecision {
        delegation_id: wire.delegation_id,
        trigger_id: wire.trigger_id,
        source_event_type: wire.source_event_type,
        source_event_id: wire.source_event_id,
        response: DecisionResponse::new(DecisionOutcome::Answered, named, receipt),
    })
}

/// Decisions token usage, split as `ModalityUsage::from(&UsageMetadata)` splits it: cache
/// reads stay counted in the input.
pub(crate) fn modality_usage(usage: &Value) -> ModalityUsage {
    let count = |pointer: &str| usage.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
    let input = count("/input_tokens");
    let output = count("/output_tokens");
    let reasoning = count("/output_tokens_details/reasoning_tokens").min(output);
    let mut split = ModalityUsage::default();
    split.input_text = input;
    split.cache_read = count("/input_tokens_details/cached_tokens").min(input);
    split.cache_write_short = count("/input_tokens_details/cache_write_tokens").min(input);
    split.output_text = output - reasoning;
    split.reasoning = reasoning;
    split
}

/// Reads one answer for `question`; one that does not fit is `Unavailable`, with the reason.
fn read_answer(question: &NamedQuestion, answer: &Value) -> AnswerStatus {
    let kind = answer.get("type").and_then(Value::as_str).unwrap_or_default();
    if kind == "refusal" {
        return AnswerStatus::refused(REFUSAL_REASON);
    }
    let read = match (&question.kind, kind) {
        (QuestionKind::Binary { .. }, "predicate") => read_predicate(answer),
        (QuestionKind::Choice { options, .. }, "choice") => read_choice(options, answer),
        (QuestionKind::Score { levels, .. }, "score") => read_score(levels, answer),
        (QuestionKind::Extension { .. }, _) => {
            let confidence = answer.get("confidence").and_then(Value::as_f64).unwrap_or_default();
            Ok((
                Answer::extension(answer.clone()),
                Confidence::new(confidence, ConfidenceKind::ProviderDefined),
            ))
        }
        _ => Err("the answer's type does not fit the question".to_string()),
    };
    match read {
        Ok((answer, confidence)) => AnswerStatus::answered(answer, confidence, Readout::Native),
        Err(reason) => AnswerStatus::unavailable(reason),
    }
}

type Read = std::result::Result<(Answer, Confidence), String>;

fn read_predicate(answer: &Value) -> Read {
    let probability = answer
        .get("probability")
        .and_then(Value::as_f64)
        .ok_or_else(|| "the predicate answer has no `probability`".to_string())?;
    let answer = Answer::binary(probability).map_err(|error| error.message)?;
    let confidence = Confidence::new(
        answer.max_probability().unwrap_or_default(),
        ConfidenceKind::MaxProbability,
    );
    Ok((answer, confidence))
}

fn read_choice(options: &[ChoiceKey], answer: &Value) -> Read {
    let weights = reported(options.len(), answer, |entry| {
        let value = entry.get("value");
        options.iter().position(|option| match (option, value) {
            (ChoiceKey::Text(text), Some(Value::String(reported))) => text == reported,
            (ChoiceKey::Bool(expected), Some(Value::Bool(reported))) => expected == reported,
            _ => false,
        })
    })?;
    with_confidence(Answer::choice(weights), answer)
}

/// Each probability goes to the level of its `label`, else of its `value`, the level's index.
fn read_score(levels: &[ScoreLevel], answer: &Value) -> Read {
    let weights = reported(levels.len(), answer, |entry| {
        let by_label = entry
            .get("label")
            .and_then(Value::as_str)
            .and_then(|label| levels.iter().position(|level| level.label == label));
        by_label.or_else(|| {
            entry
                .get("value")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .filter(|index| *index < levels.len())
        })
    })?;
    with_confidence(Answer::score(weights), answer)
}

/// The reported distribution in option or level order. A partial, repeated or inflated one is
/// not renormalised, since that would report a certainty Decisions never gave.
fn reported(
    len: usize,
    answer: &Value,
    index_of: impl Fn(&Value) -> Option<usize>,
) -> std::result::Result<Vec<f64>, String> {
    let entries = answer
        .get("probabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| "the answer has no `probabilities` list".to_string())?;
    let mut weights = vec![None; len];
    for entry in entries {
        let probability = entry
            .get("probability")
            .and_then(Value::as_f64)
            .ok_or_else(|| "a probability entry has no numeric `probability`".to_string())?;
        match index_of(entry).and_then(|index| weights.get_mut(index)) {
            Some(slot @ None) => *slot = Some(probability),
            Some(Some(_)) => return Err("the answer gives an option a probability twice".into()),
            None => return Err("the answer gives a probability for an option not offered".into()),
        }
    }
    let weights: Vec<f64> = weights.into_iter().collect::<Option<_>>().ok_or_else(|| {
        "the answer leaves an option without a probability; a partial distribution is not renormalised"
            .to_string()
    })?;
    let mass: f64 = weights.iter().sum();
    if !mass.is_finite() || (mass - 1.0).abs() > REPORTED_MASS_TOLERANCE + PROBABILITY_TOLERANCE {
        return Err(format!("the answer's probabilities sum to {mass}, not 1"));
    }
    Ok(weights)
}

/// The answer with Decisions' own `confidence`, documented on every choice and score answer.
fn with_confidence(answer: adk_core::Result<Answer>, reported: &Value) -> Read {
    let answer = answer.map_err(|error| error.message)?;
    let value = reported
        .get("confidence")
        .and_then(Value::as_f64)
        .ok_or_else(|| "the answer has no numeric `confidence`".to_string())?;
    Ok((answer, Confidence::new(value, ConfidenceKind::ProviderDefined)))
}

/// Utterances remembered by the transcript delta that began or continued them.
const SOURCE_MEMORY: usize = 512;
/// Utterances remembered as already delegated.
const FIRED_MEMORY: usize = 64;
/// Words Live must say for the caller's next words to start a new utterance, so a backchannel
/// such as "mm-hm" does not split one request.
const TURN_WORDS: usize = 4;
/// Caller silence that, with Live having spoken, starts a new utterance however little Live
/// said.
const TURN_GAP_MS: u64 = 1_000;

/// Forces a delegation when a caller-transcript trigger's predicate passes a threshold, by
/// sending `response.create` — Live's documented way to delegate a request it would answer
/// itself.
///
/// | Rule | Behaviour |
/// |------|-----------|
/// | Fires on | An [`AnswerStatus::Answered`] binary answer to `question`, from an input trigger, at or above `threshold`; a refused, unsure or unavailable answer never fires |
/// | Once per utterance | An utterance starts with the first caller transcript after Live said at least four words, or after Live spoke and the caller was silent for a second; a short backchannel ("mm-hm") does not split one request |
/// | Current utterance only | A decision counts against the utterance of the transcript delta it answered and fires only while that utterance is the current one: a late decision for an utterance the caller has moved past, or one whose delta is unknown, never fires |
/// | Not after Live delegated | A [`LiveEvent::DelegationCreated`] marks the current utterance as delegated |
///
/// The threshold is the application's: read it from a calibrated
/// [`ThresholdStore`](adk_core::ThresholdStore) and pass its value. Feed every event the
/// session reads, such as from [`LiveSession::subscribe`].
///
/// # Example
///
/// ```no_run
/// use adk_realtime::openai::live::{ForceDelegation, LiveSession};
///
/// # async fn run(live: LiveSession) -> Result<(), Box<dyn std::error::Error>> {
/// let force = ForceDelegation::when("is_command", 0.75);
/// while let Ok(event) = live.next_event().await {
///     if let Some(event_id) = force.observe(&live, &event).await? {
///         tracing::info!(event_id, "delegation forced");
///     }
/// }
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct ForceDelegation {
    question: String,
    threshold: f64,
    state: Mutex<ForceState>,
}

#[derive(Debug, Default)]
struct ForceState {
    utterance: u64,
    /// Words Live said since the caller's last transcript.
    live_words: usize,
    live_spoke: bool,
    /// Where the caller's last transcript ended, on the input timeline.
    input_end_ms: Option<u64>,
    sources: VecDeque<(String, u64)>,
    fired: VecDeque<u64>,
}

impl ForceState {
    /// Marks `utterance` delegated; `false` when it already was.
    fn mark(&mut self, utterance: u64) -> bool {
        if self.fired.contains(&utterance) {
            return false;
        }
        if self.fired.len() == FIRED_MEMORY {
            self.fired.pop_front();
        }
        self.fired.push_back(utterance);
        true
    }
}

impl ForceDelegation {
    /// Forces a delegation when the binary question `question` is answered at or above
    /// `threshold`.
    pub fn when(question: impl Into<String>, threshold: f64) -> Self {
        Self { question: question.into(), threshold, state: Mutex::new(ForceState::default()) }
    }

    /// The question watched.
    pub fn question(&self) -> &str {
        &self.question
    }

    /// The probability at or above which a delegation is forced.
    pub fn threshold(&self) -> f64 {
        self.threshold
    }

    /// Takes one event of `live`. Returns the event ID of the `response.create` it sent, or
    /// `None`.
    ///
    /// # Errors
    ///
    /// As [`LiveSession::force_delegation`]; the utterance stays marked, so a failed send is
    /// not retried by a later answer.
    pub async fn observe(&self, live: &LiveSession, event: &LiveEvent) -> Result<Option<String>> {
        let fire = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match event {
                LiveEvent::InputTranscript { event_id, start_ms, end_ms, .. } => {
                    let silence =
                        state.input_end_ms.map_or(u64::MAX, |end| start_ms.saturating_sub(end));
                    let turn = state.live_spoke
                        && (state.live_words >= TURN_WORDS || silence >= TURN_GAP_MS);
                    if state.utterance == 0 || turn {
                        state.utterance += 1;
                    }
                    state.live_spoke = false;
                    state.live_words = 0;
                    state.input_end_ms = Some(*end_ms);
                    if let Some(id) = event_id {
                        if state.sources.len() == SOURCE_MEMORY {
                            state.sources.pop_front();
                        }
                        let utterance = state.utterance;
                        state.sources.push_back((id.clone(), utterance));
                    }
                    false
                }
                LiveEvent::OutputTranscript { delta, .. } => {
                    state.live_spoke = true;
                    state.live_words += delta.split_whitespace().count();
                    false
                }
                LiveEvent::DelegationCreated { .. } => {
                    let utterance = state.utterance;
                    state.mark(utterance);
                    false
                }
                LiveEvent::Decision(decision)
                    if decision.trigger_id.is_some()
                        && decision.source() == Some(TranscriptSource::Input) =>
                {
                    let passes = match decision.response.answer(&self.question) {
                        Some(AnswerStatus::Answered { answer, .. }) => {
                            matches!(answer, Answer::Binary { p_true, .. } if *p_true >= self.threshold)
                        }
                        _ => false,
                    };
                    let utterance = decision
                        .source_event_id
                        .as_ref()
                        .and_then(|id| state.sources.iter().rev().find(|(source, _)| source == id))
                        .map(|(_, utterance)| *utterance);
                    // Decisions arrive out of order; only the current utterance's may act.
                    let current = state.utterance;
                    passes && utterance == Some(current) && state.mark(current)
                }
                _ => false,
            }
        };
        if !fire {
            return Ok(None);
        }
        tracing::debug!(question = %self.question, "gpt-live trigger forced a delegation");
        live.force_delegation().await.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn questions() -> Vec<NamedQuestion> {
        vec![
            NamedQuestion::new(
                "is_command",
                "Is the caller asking the assistant to act now?",
                QuestionKind::described_binary("A request to act now", "Thinking aloud"),
            ),
            NamedQuestion::new(
                "gravity",
                "How grave is the action?",
                QuestionKind::score([
                    ScoreLevel::new("low").with_description("Nothing changes"),
                    ScoreLevel::new("high"),
                ]),
            ),
            NamedQuestion::new(
                "application",
                "Which application?",
                QuestionKind::described_choice([("mail", "Email"), ("calendar", "")]),
            ),
        ]
    }

    #[test]
    fn delegation_and_trigger_wire() {
        let backend = DecisionsBackend::new(questions())
            .with_instructions("Judge the last request.")
            .with_ack_delay_ms(300);
        assert_eq!(
            LiveDelegationMode::Decisions(backend).to_wire().unwrap(),
            json!({"type": "decisions", "acknowledgement_delay_ms": 300, "decisions": {
                "model": "gpt-6-luna",
                "instructions": "Judge the last request.",
                "questions": [
                    {"type": "predicate", "name": "is_command",
                     "instructions": "Is the caller asking the assistant to act now?\nTrue means: A request to act now\nFalse means: Thinking aloud"},
                    {"type": "score", "name": "gravity", "instructions": "How grave is the action?",
                     "levels": [{"label": "low", "description": "Nothing changes"}, {"label": "high"}]},
                    {"type": "choice", "name": "application", "instructions": "Which application?",
                     "choices": [{"value": "mail", "description": "Email"}, {"value": "calendar"}]},
                ],
            }})
        );
        let triggers = [
            TranscriptTrigger::new(TranscriptSource::Input, questions()[..1].to_vec()),
            TranscriptTrigger::new(TranscriptSource::Output, questions()[1..2].to_vec())
                .with_model("gpt-6-luna"),
        ];
        let wire = triggers_wire(&triggers).unwrap();
        assert_eq!(wire[0]["event_type"], "session.input_transcript.delta");
        assert!(wire[0]["decisions"].get("model").is_none());
        assert_eq!(wire[1]["decisions"]["model"], "gpt-6-luna");
        assert_eq!(triggers_wire(&[]).unwrap(), json!([]));
    }

    #[test]
    fn questions_live_refuses_are_refused_before_sending() {
        let refused =
            |questions: Vec<NamedQuestion>| DecisionsBackend::new(questions).to_wire().is_err();
        let binary = |name: &str| NamedQuestion::new(name, "?", QuestionKind::binary());
        assert!(refused(Vec::new()));
        assert!(refused((0..65).map(|i| binary(&format!("q{i}"))).collect()));
        assert!(refused(vec![binary("same"), binary("same")]));
        assert!(refused(vec![binary(" ")]));
        assert!(refused(vec![NamedQuestion::new("c", "?", QuestionKind::choice(["only"]))]));
        assert!(refused(vec![NamedQuestion::new("c", "?", QuestionKind::choice(["a", "a"]))]));
        assert!(refused(vec![NamedQuestion::new("s", "?", QuestionKind::score(["a"]))]));
        assert!(refused(vec![NamedQuestion::new(
            "s",
            "?",
            QuestionKind::score((0..11).map(|i| i.to_string()))
        )]));
        assert!(refused(vec![NamedQuestion::new(
            "x",
            "?",
            QuestionKind::extension("system-one", json!({"type": "box"}))
        )]));
        assert!(!refused(vec![NamedQuestion::new(
            "x",
            "?",
            QuestionKind::extension("openai", json!({"type": "predicate", "instructions": "?"}))
        )]));
        let same = TranscriptTrigger::new(TranscriptSource::Input, vec![binary("a")]);
        assert!(triggers_wire(&[same.clone(), same.clone()]).is_err());
        assert!(triggers_wire(&[same.clone(), same.clone(), same]).is_err());
    }

    fn sets() -> DecisionSets {
        let config = LiveConfig::new("hi")
            .with_delegation(LiveDelegationMode::Decisions(DecisionsBackend::new(vec![
                NamedQuestion::new("refund", "?", QuestionKind::binary()),
            ])))
            .with_triggers(vec![TranscriptTrigger::new(TranscriptSource::Input, questions())]);
        DecisionSets::from_config(&config)
    }

    fn event(body: Value) -> DecisionEventWire {
        serde_json::from_value(body).unwrap()
    }

    #[test]
    fn a_trigger_decision_reads_as_a_native_response() {
        let decision = read_decision_event(
            event(json!({"type": "decision.event", "delegation_id": null, "trigger_id": "trg_1",
                "source_event_type": "session.input_transcript.delta", "source_event_id": "evt_9",
                "event": {"type": "decision.completed", "decision": {"model": "gpt-6-luna-2026-12-01",
                    "answers": [
                        {"type": "predicate", "name": "is_command", "probability": 0.9},
                        {"type": "refusal", "name": "gravity", "refusal": "no"},
                        {"type": "choice", "name": "application", "confidence": 0.7, "probabilities": [
                            {"value": "calendar", "probability": 0.3}, {"value": "mail", "probability": 0.7}]},
                    ],
                    "usage": {"input_tokens": 120, "output_tokens": 0,
                        "input_tokens_details": {"cached_tokens": 100}}}}})),
            Some(&sets()),
        )
        .unwrap();
        assert_eq!(
            (
                decision.trigger_id.as_deref(),
                decision.source(),
                decision.source_event_id.as_deref()
            ),
            (Some("trg_1"), Some(TranscriptSource::Input), Some("evt_9"))
        );
        let response = &decision.response;
        assert_eq!(
            response.answers.iter().map(|answer| answer.name.as_str()).collect::<Vec<_>>(),
            ["is_command", "gravity", "application"]
        );
        assert_eq!(
            response.answer("is_command"),
            Some(&AnswerStatus::answered(
                Answer::binary(0.9).unwrap(),
                Confidence::new(0.9, ConfidenceKind::MaxProbability),
                Readout::Native
            ))
        );
        assert_eq!(response.answer("gravity"), Some(&AnswerStatus::refused(REFUSAL_REASON)));
        assert_eq!(
            response.answer("application"),
            Some(&AnswerStatus::answered(
                Answer::choice(vec![0.7, 0.3]).unwrap(),
                Confidence::new(0.7, ConfidenceKind::ProviderDefined),
                Readout::Native
            ))
        );
        let receipt = &response.receipt;
        assert_eq!(
            (receipt.requested_model.as_str(), receipt.served_model.as_deref()),
            ("gpt-6-luna", Some("gpt-6-luna-2026-12-01"))
        );
        assert_eq!((receipt.usage.input_text, receipt.usage.cache_read), (120, 100));
    }

    #[test]
    fn delegation_and_unknown_decisions() {
        let completed = |extra: Value| {
            let mut body = json!({"type": "decision.event", "source_event_type": "response.create",
                "event": {"type": "decision.completed", "decision": {"answers": [
                    {"type": "predicate", "probability": 0.2}]}}});
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            event(body)
        };
        let delegated =
            read_decision_event(completed(json!({"delegation_id": "del_1"})), Some(&sets()))
                .unwrap();
        assert_eq!(delegated.response.answers[0].name, "refund");
        assert_eq!(delegated.response.receipt.requested_model, "gpt-6-luna");
        assert!(read_decision_event(completed(json!({})), None).is_none());
        let failed = event(json!({"type": "decision.event", "event": {"type": "decision.failed"}}));
        assert!(read_decision_event(failed, Some(&sets())).is_none());
        let unanswered = read_decision_event(
            event(json!({"type": "decision.event", "trigger_id": "t",
                "source_event_type": "session.input_transcript.delta",
                "event": {"type": "decision.completed", "decision": {"answers": [
                    {"type": "score", "name": "gravity", "confidence": 0.5,
                     "probabilities": [{"label": "low", "probability": 0.9}]}]}}})),
            Some(&sets()),
        )
        .unwrap();
        assert!(matches!(
            unanswered.response.answer("gravity"),
            Some(AnswerStatus::Unavailable { .. })
        ));
        assert!(matches!(
            unanswered.response.answer("is_command"),
            Some(AnswerStatus::Unavailable { .. })
        ));
    }

    fn trigger_decision(source_event_id: &str, p_command: f64) -> Value {
        json!({"type": "decision.event", "delegation_id": null, "trigger_id": "trg_in",
            "source_event_type": "session.input_transcript.delta", "source_event_id": source_event_id,
            "event": {"type": "decision.completed", "decision": {"model": "gpt-6-luna", "answers": [
                {"type": "predicate", "name": "is_command", "probability": p_command},
                {"type": "score", "name": "gravity", "confidence": 0.8, "probabilities": [
                    {"label": "low", "probability": 0.8}, {"label": "high", "probability": 0.2}]},
                {"type": "choice", "name": "application", "confidence": 0.6, "probabilities": [
                    {"value": "mail", "probability": 0.6}, {"value": "calendar", "probability": 0.4}]},
            ], "usage": {"input_tokens": 50, "output_tokens": 0}}}})
    }

    fn spoken(side: &str, event_id: &str, delta: &str, start_ms: u64, end_ms: u64) -> Value {
        json!({"type": format!("session.{side}_transcript.delta"), "event_id": event_id,
            "delta": delta, "start_ms": start_ms, "end_ms": end_ms})
    }

    /// Spec 3.8 scenario S1, recorded: every decision becomes one native `DecisionResponse`
    /// with the trigger ID, and a passing predicate forces a delegation once per utterance,
    /// whatever order the decisions arrive in.
    #[tokio::test]
    async fn the_fast_mind_forces_one_delegation_per_utterance() {
        use crate::openai::live::session::tests::{client, mock, receive, reply, started};

        let (url, server) = mock(|mut peer, start| async move {
            let trigger = &start["session"]["triggers"][0];
            assert_eq!(trigger["event_type"], "session.input_transcript.delta");
            assert_eq!(trigger["decisions"]["questions"].as_array().map(Vec::len), Some(3));
            started(&mut peer).await;
            // Caller transcripts carry input-timeline times; Live's carry output-timeline times.
            let rounds = [
                vec![
                    spoken("input", "evt_1", "Book", 0, 300),
                    spoken("input", "evt_2", " a flight", 300, 900),
                    trigger_decision("evt_2", 0.9),
                ],
                vec![
                    // Out of order, for the same utterance.
                    trigger_decision("evt_1", 0.8),
                    // A short reply, then the caller speaks after a pause: a new utterance.
                    spoken("output", "evt_3", "Sure.", 0, 400),
                    spoken("input", "evt_4", "And email Sam", 2_500, 3_300),
                    trigger_decision("evt_4", 0.2),
                    trigger_decision("evt_4", 0.95),
                ],
                vec![
                    // Late, for the first utterance.
                    trigger_decision("evt_2", 0.99),
                    spoken("output", "evt_5", "Done.", 400, 700),
                    spoken("input", "evt_6", "Cancel it", 5_000, 5_600),
                    json!({"type": "session.delegation.created",
                        "delegation": {"id": "del_1", "type": "delegation", "target": "client"}}),
                    trigger_decision("evt_6", 0.99),
                    spoken("output", "evt_11", "I cancelled the booking.", 700, 2_000),
                    // A backchannel mid-sentence keeps one request one utterance.
                    spoken("input", "evt_7", "Move my", 8_000, 8_400),
                    spoken("output", "evt_12", "Mm-hm.", 2_000, 2_300),
                    spoken("input", "evt_8", " three pm meeting", 8_500, 9_200),
                    trigger_decision("evt_7", 0.9),
                    trigger_decision("evt_8", 0.9),
                ],
                vec![
                    spoken("output", "evt_13", "I moved it to four.", 2_300, 3_500),
                    spoken("input", "evt_9", "Thanks", 11_000, 11_400),
                    trigger_decision("evt_9", 0.1),
                    // A decision for a transcript delta never seen.
                    trigger_decision("evt_unknown", 0.99),
                    spoken("output", "evt_14", "Anything else I can do?", 3_500, 4_800),
                    spoken("input", "evt_10", "Text Sam", 14_000, 14_500),
                    // Late, for an utterance the caller has moved past.
                    trigger_decision("evt_9", 0.9),
                    trigger_decision("evt_10", 0.9),
                ],
                vec![json!({"type": "session.closed", "reason": "close_requested"})],
            ];
            let mut sent = Vec::new();
            for round in rounds {
                for event in round {
                    reply(&mut peer, event).await;
                }
                sent.push(receive(&mut peer).await["type"].clone());
            }
            let forced = json!("response.create");
            assert_eq!(
                sent,
                [forced.clone(), forced.clone(), forced.clone(), forced, json!("<close>")]
            );
        })
        .await;
        let config = LiveConfig::new("You run errands.")
            .with_triggers(vec![TranscriptTrigger::new(TranscriptSource::Input, questions())]);
        let live = client(&url).connect(config).await.unwrap();
        let force = ForceDelegation::when("is_command", 0.75);
        let (mut decisions, mut forced) = (Vec::new(), 0);
        loop {
            let event = live.next_event().await.unwrap();
            if let LiveEvent::Decision(decision) = &event {
                decisions.push(decision.clone());
            }
            forced += usize::from(force.observe(&live, &event).await.unwrap().is_some());
            if matches!(event, LiveEvent::Closed { .. }) {
                break;
            }
        }
        live.close().await.unwrap();
        server.await.unwrap();
        assert_eq!((decisions.len(), forced), (12, 4));
        for decision in &decisions {
            assert_eq!(decision.trigger_id.as_deref(), Some("trg_in"));
            assert_eq!(decision.response.answers.len(), 3);
            for answer in &decision.response.answers {
                assert_eq!(answer.status.readout(), Some(Readout::Native));
            }
            assert_eq!(decision.response.receipt.usage.input_text, 50);
        }
    }

    #[tokio::test]
    async fn trigger_updates_and_on_demand_decisions() {
        use crate::openai::live::session::tests::{client, mock, receive, reply, started};

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            let update = receive(&mut peer).await;
            assert_eq!(
                (&update["type"], &update["session"]),
                (&json!("session.update"), &json!({"triggers": []}))
            );
            let create = receive(&mut peer).await;
            assert_eq!(create["type"], "decision.create");
            let forced = receive(&mut peer).await;
            assert_eq!(forced["type"], "response.create");
            let update = receive(&mut peer).await;
            assert_eq!(update["session"]["delegation"]["type"], "decisions");
            // A decision on demand under Decisions delegation, for the delegation's questions.
            reply(
                &mut peer,
                json!({"type": "decision.event", "source_event_type": "decision.create",
                "source_event_id": create["event_id"],
                "event": {"type": "decision.completed", "decision": {"answers": [
                    {"type": "predicate", "name": "refund", "probability": 0.4}]}}}),
            )
            .await;
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let refund = || {
            DecisionsBackend::new(vec![NamedQuestion::new("refund", "?", QuestionKind::binary())])
        };
        let live = client(&url)
            .connect(LiveConfig::new("hi").with_delegation(LiveDelegationMode::Decisions(refund())))
            .await
            .unwrap();
        assert!(
            live.set_triggers(&[TranscriptTrigger::new(TranscriptSource::Input, Vec::new())])
                .await
                .is_err()
        );
        live.set_triggers(&[]).await.unwrap();
        let decision_id = live.create_decision().await.unwrap();
        live.force_delegation().await.unwrap();
        live.update_delegation(&LiveDelegationMode::Decisions(refund().with_ack_delay_ms(100)))
            .await
            .unwrap();
        let LiveEvent::Decision(decision) = live.next_event().await.unwrap() else {
            panic!("expected a decision");
        };
        assert_eq!(decision.source_event_id.as_deref(), Some(decision_id.as_str()));
        assert_eq!(
            decision.response.answer("refund").and_then(AnswerStatus::answer),
            Some(&Answer::binary(0.4).unwrap())
        );
        assert!(matches!(live.next_event().await.unwrap(), LiveEvent::Closed { .. }));
        server.await.unwrap();
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Whatever Decisions reports, every question gets one answer, in question order, and an
        /// answered one is normalised and native.
        #[test]
        fn any_reply_reads_to_one_answer_per_question(
            p_true in -0.5f64..1.5,
            weights in proptest::collection::vec(0.0f64..1.0, 0..4),
            confidence in proptest::option::of(0.0f64..1.0),
            named in any::<bool>(),
        ) {
            let entries: Vec<Value> = weights
                .iter()
                .enumerate()
                .map(|(index, probability)| json!({"value": index, "probability": probability}))
                .collect();
            let mut score = json!({"type": "score", "probabilities": entries});
            if let Some(confidence) = confidence {
                score["confidence"] = json!(confidence);
            }
            let mut answers = vec![json!({"type": "predicate", "probability": p_true}), score];
            if named {
                answers[0]["name"] = json!("is_command");
                answers[1]["name"] = json!("gravity");
            }
            let decision = read_decision_event(
                event(json!({"type": "decision.event", "trigger_id": "t",
                    "source_event_type": "session.input_transcript.delta",
                    "event": {"type": "decision.completed", "decision": {"answers": answers}}})),
                Some(&sets()),
            )
            .unwrap();
            let response = decision.response;
            prop_assert_eq!(response.answers.len(), 3);
            for answer in &response.answers {
                if let Some(read) = answer.status.answer() {
                    prop_assert!(read.is_normalized());
                    prop_assert_eq!(answer.status.readout(), Some(Readout::Native));
                }
            }
        }
    }
}
