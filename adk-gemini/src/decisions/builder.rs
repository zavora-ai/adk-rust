//! Builder for decision requests.

use crate::client::Error;
use crate::interactions::Content;

use super::model::{CreateDecisionRequest, DecisionInput, DecisionQuestion};
use super::validate::validate_decision_request;

/// Builds a [`CreateDecisionRequest`] and checks it against the documented limits.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::{CreateDecisionRequest, DecisionQuestion};
///
/// let request = CreateDecisionRequest::builder()
///     .model("gemini-decision-2")
///     .state_text("Caller: can you move my three o'clock to Friday?")
///     .question("is_command", DecisionQuestion::noul("Is the caller asking for an action?"))
///     .question(
///         "risk",
///         DecisionQuestion::score("How risky is the action?", ["none", "low", "high"]),
///     )
///     .build()?;
/// assert_eq!(request.questions.len(), 2);
/// # Ok::<(), adk_gemini::ClientError>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct CreateDecisionRequestBuilder {
    model: Option<String>,
    state: Vec<Content>,
    questions: Vec<(String, DecisionQuestion)>,
}

impl CreateDecisionRequestBuilder {
    /// Sets the model; a `models/` prefix is dropped, since Google Cloud refuses it.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        let model = model.into();
        self.model = Some(model.strip_prefix("models/").unwrap_or(&model).to_string());
        self
    }

    /// Appends text to the shared input. A request whose input is one text value sends it as a
    /// string; adjacent text blocks are joined with no separator.
    pub fn state_text(mut self, text: impl Into<String>) -> Self {
        self.state.push(Content::text(text));
        self
    }

    /// Appends a content block — text, image, audio, video or document — to the shared input.
    pub fn state(mut self, content: Content) -> Self {
        self.state.push(content);
        self
    }

    /// Adds a question under `key`, which must be 1 to 64 characters of `[A-Za-z0-9_-]`.
    /// Answers come back under the same key.
    pub fn question(mut self, key: impl Into<String>, question: DecisionQuestion) -> Self {
        self.questions.push((key.into(), question));
        self
    }

    /// Builds the request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] naming the first documented limit the request breaks:
    /// an empty input, no questions or more than 1,000, a malformed or repeated key, empty or
    /// non-text instructions, or a choice or score outside 2 to 255 options or levels.
    pub fn build(self) -> Result<CreateDecisionRequest, Error> {
        let input = match <[Content; 1]>::try_from(self.state) {
            Ok([Content::Text(text)]) => DecisionInput::Text(text.text),
            Ok([block]) => DecisionInput::Blocks(vec![block]),
            Err(blocks) => DecisionInput::Blocks(blocks),
        };
        let request = CreateDecisionRequest {
            model: self.model.unwrap_or_else(|| super::DEFAULT_MODEL.to_string()),
            input,
            questions: self.questions,
        };
        validate_decision_request(&request)?;
        Ok(request)
    }
}
