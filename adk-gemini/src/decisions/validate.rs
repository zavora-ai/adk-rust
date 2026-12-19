//! Client-side checks of the documented Decisions limits, run before a request is sent so a
//! bad request fails with an actionable message instead of an HTTP 400.

use std::collections::HashSet;

use url::Url;

use crate::client::Error;
use crate::interactions::Content;

use super::model::{
    CreateDecisionRequest, DecisionInput, DecisionInstructions, DecisionOptions, DecisionQuestion,
};

/// Questions one request takes.
pub(crate) const MAX_QUESTIONS: usize = 1_000;
const MAX_QUESTION_KEY_LEN: usize = 64;
/// Options of a choice question and levels of a score question.
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 255;
const MAX_OPTION_ID_CHARS: usize = 128;
const MAX_OPTION_ID_BYTES: usize = 512;
#[cfg(feature = "vertex")]
const MAX_CLOUD_MEDIA_URIS: usize = 100;

fn invalid(message: impl Into<String>) -> Error {
    Error::Validation { message: message.into() }
}

/// Checks the limits both AI Studio and Google Cloud enforce.
pub(crate) fn validate_decision_request(request: &CreateDecisionRequest) -> Result<(), Error> {
    if request.model.trim().is_empty() {
        return Err(invalid("a decision request needs a model, such as `gemini-decision-2`"));
    }
    validate_input(&request.input)?;

    let count = request.questions.len();
    if count == 0 || count > MAX_QUESTIONS {
        return Err(invalid(format!(
            "a decision request takes 1 to {MAX_QUESTIONS} questions, not {count}; split a larger \
             batch into several requests"
        )));
    }
    let mut keys = HashSet::with_capacity(count);
    for (key, question) in &request.questions {
        validate_question_key(key)?;
        if !keys.insert(key.as_str()) {
            return Err(invalid(format!(
                "question key `{key}` appears twice; give every question its own key"
            )));
        }
        validate_question(key, question)?;
    }
    Ok(())
}

fn validate_input(input: &DecisionInput) -> Result<(), Error> {
    let empty = match input {
        DecisionInput::Text(text) => text.is_empty(),
        DecisionInput::Block(_) => false,
        DecisionInput::Blocks(blocks) => blocks.is_empty(),
    };
    if empty {
        return Err(invalid(
            "the decision input is empty; set what the questions are about with `state_text` or \
             `state`",
        ));
    }
    for block in input.content_blocks() {
        if let Content::Video(video) = block
            && video.resolution.as_deref() == Some("ultra_high")
        {
            return Err(invalid(
                "a video block takes the `low`, `medium` or `high` resolution; `ultra_high` \
                 applies to images only",
            ));
        }
    }
    Ok(())
}

fn validate_question_key(key: &str) -> Result<(), Error> {
    let valid = !key.is_empty()
        && key.len() <= MAX_QUESTION_KEY_LEN
        && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "question key `{key}` must be 1 to {MAX_QUESTION_KEY_LEN} characters of A-Z, a-z, \
             0-9, `_` and `-`"
        )))
    }
}

fn validate_question(key: &str, question: &DecisionQuestion) -> Result<(), Error> {
    validate_instructions(key, question.instructions())?;
    match question {
        DecisionQuestion::Noul { .. } => Ok(()),
        DecisionQuestion::Choice { criteria, .. } => {
            let count = criteria.len();
            if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&count) {
                return Err(invalid(format!(
                    "choice question `{key}` has {count} options; it takes {MIN_OPTIONS} to \
                     {MAX_OPTIONS}, and an `other` option covers the rest"
                )));
            }
            let mut ids = HashSet::with_capacity(count);
            for (id, _) in criteria {
                validate_option_id(key, id)?;
                if !ids.insert(id.as_str()) {
                    return Err(invalid(format!(
                        "choice question `{key}` lists option `{id}` twice; give every option \
                         its own id"
                    )));
                }
            }
            Ok(())
        }
        DecisionQuestion::Score { criteria, .. } => {
            let count = criteria.len();
            if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&count) {
                return Err(invalid(format!(
                    "score question `{key}` has {count} levels; it takes {MIN_OPTIONS} to \
                     {MAX_OPTIONS}, low to high"
                )));
            }
            if let Some(level) = criteria.iter().position(|level| level.trim().is_empty()) {
                return Err(invalid(format!(
                    "level {level} of score question `{key}` is empty; describe every level"
                )));
            }
            Ok(())
        }
    }
}

fn validate_instructions(key: &str, instructions: &DecisionInstructions) -> Result<(), Error> {
    let blocks = match instructions {
        DecisionInstructions::Text(text) if text.trim().is_empty() => &[][..],
        DecisionInstructions::Text(_) => return Ok(()),
        DecisionInstructions::Block(block) => std::slice::from_ref(block),
        DecisionInstructions::Blocks(blocks) => blocks.as_slice(),
    };
    if blocks.is_empty() {
        return Err(invalid(format!(
            "question `{key}` has no instructions; the model never sees the key, so write the full \
             question in its instructions"
        )));
    }
    if blocks.iter().any(|block| !matches!(block, Content::Text(_))) {
        return Err(invalid(format!(
            "the instructions of question `{key}` must be text; put images, audio, video and \
             documents in the shared input"
        )));
    }
    Ok(())
}

fn validate_option_id(key: &str, id: &str) -> Result<(), Error> {
    let chars = id.chars().count();
    let problem = if chars == 0 || chars > MAX_OPTION_ID_CHARS || id.len() > MAX_OPTION_ID_BYTES {
        Some("must be 1 to 128 characters and at most 512 bytes")
    } else if id.starts_with(char::is_whitespace) || id.ends_with(char::is_whitespace) {
        Some("must not start or end with whitespace")
    } else if id.chars().any(char::is_control) {
        Some("must not contain control characters")
    } else if id.chars().any(|c| c.is_whitespace() && !c.is_ascii()) {
        Some("must use only ASCII spaces")
    } else {
        None
    };
    match problem {
        Some(problem) => {
            Err(invalid(format!("option id `{id}` of choice question `{key}` {problem}")))
        }
        None => Ok(()),
    }
}

/// The `(mime_type, uri)` of a media block; `None` for text.
fn media(block: &Content) -> Option<(Option<&str>, Option<&str>)> {
    match block {
        Content::Text(_) => None,
        Content::Image(image) => Some((image.mime_type.as_deref(), image.uri.as_deref())),
        Content::Audio(audio) => Some((audio.mime_type.as_deref(), audio.uri.as_deref())),
        Content::Document(document) => {
            Some((document.mime_type.as_deref(), document.uri.as_deref()))
        }
        Content::Video(video) => Some((video.mime_type.as_deref(), video.uri.as_deref())),
    }
}

/// Checks the AI Studio rules: `v1beta` only, no Google Cloud options, no `gs://` URIs and no
/// `application/octet-stream`.
pub(crate) fn validate_for_studio(
    request: &CreateDecisionRequest,
    options: &DecisionOptions,
    base_url: &Url,
    is_vertex_url: bool,
) -> Result<(), Error> {
    if is_vertex_url {
        return Err(invalid(
            "this client's base URL is a Vertex AI host; Gemini Decisions on Google Cloud needs \
             the Vertex AI backend (`GeminiBuilder::with_google_cloud` with the `vertex` feature)",
        ));
    }
    if base_url.path_segments().and_then(|mut segments| segments.rfind(|s| !s.is_empty()))
        == Some("v1")
    {
        return Err(invalid(
            "the Gemini Developer API serves Decisions on `v1beta` only; build the client with \
             the default base URL",
        ));
    }
    if options.priority || options.user_project.is_some() || options.api_version.is_some() {
        return Err(invalid(
            "priority, user project and API version are Google Cloud options; the Gemini \
             Developer API takes none of them",
        ));
    }
    for (mime_type, uri) in request.input.content_blocks().iter().filter_map(media) {
        if uri.is_some_and(|uri| uri.starts_with("gs://")) {
            return Err(invalid(
                "the Gemini Developer API does not read `gs://` URIs; send the media inline, as \
                 a Files API URI or as an HTTPS URL",
            ));
        }
        if mime_type == Some("application/octet-stream") {
            return Err(invalid(
                "the Gemini Developer API refuses `application/octet-stream`; name the media \
                 type, such as `image/png` or `application/pdf`",
            ));
        }
    }
    Ok(())
}

/// Checks the Google Cloud rules: the `global`, `us` or `eu` location, a bare model id, a
/// `mime_type` on every media block, and at most 100 media URIs.
#[cfg(feature = "vertex")]
pub(crate) fn validate_for_cloud(
    request: &CreateDecisionRequest,
    location: &str,
) -> Result<(), Error> {
    super::decisions_endpoint(location, super::model::DecisionApiVersion::V1)?;
    if request.model.starts_with("models/") {
        return Err(invalid(format!(
            "Google Cloud takes the bare model id; send `{}` without `models/`",
            request.model.trim_start_matches("models/")
        )));
    }
    let mut uris = 0;
    for (mime_type, uri) in request.input.content_blocks().iter().filter_map(media) {
        if mime_type.is_none() {
            return Err(invalid(
                "Google Cloud needs `mime_type` on every image, audio, video and document block",
            ));
        }
        if uri.is_some() {
            uris += 1;
        }
    }
    if uris > MAX_CLOUD_MEDIA_URIS {
        return Err(invalid(format!(
            "Google Cloud takes at most {MAX_CLOUD_MEDIA_URIS} media URIs per decision request, \
             not {uris}; send fewer or split the request"
        )));
    }
    Ok(())
}
