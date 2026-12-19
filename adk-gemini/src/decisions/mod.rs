//! Gemini Decisions: calibrated answers to keyed yes-or-no, choice and score questions about
//! one shared input.
//!
//! One request carries up to 1,000 questions about text, images, audio, video or documents.
//! Each answer is a probability — of `true`, per option or per level — with a confidence;
//! the API has no per-question refusal and instead blocks a whole request, which
//! [`DecisionResponse::block`] reports.
//!
//! | Surface | Endpoint | Models |
//! |---------|----------|--------|
//! | AI Studio (Beta) | `POST https://generativelanguage.googleapis.com/v1beta/decisions`, `x-goog-api-key` | `gemini-decision-2`, `gemini-decision-1` |
//! | Google Cloud (Preview, `vertex` feature) | `POST {host}/{v1,v1beta1}/projects/{project}/locations/{location}/decisions`, OAuth | `gemini-decision-2` |
//!
//! On Google Cloud the location is `global`, `us` or `eu` ([`decisions_endpoint`]), and
//! [`DecisionOptions`] sets Priority PayGo, `X-Goog-User-Project` and the API version.
//! Decision 2 answers can shift slightly when sibling questions are added or removed, so
//! calibrate thresholds on the batch shape you send.
//!
//! # Example
//!
//! ```rust,no_run
//! use adk_gemini::Gemini;
//! use adk_gemini::decisions::{CreateDecisionRequest, DecisionAnswer, DecisionQuestion};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let gemini = Gemini::new(std::env::var("GEMINI_API_KEY")?)?;
//!
//! let request = CreateDecisionRequest::builder()
//!     .state_text("Caller: can you move my three o'clock to Friday?")
//!     .question("is_command", DecisionQuestion::noul("Is the caller asking for an action?"))
//!     .question(
//!         "risk",
//!         DecisionQuestion::score("How risky is the action?", ["none", "low", "high"]),
//!     )
//!     .build()?;
//!
//! let response = gemini.create_decision(request).await?;
//! if let Some(block) = response.block() {
//!     println!("blocked: {}", block.reason.as_str());
//! } else if let Some(DecisionAnswer::Noul { noul, .. }) = response.answers.get("is_command") {
//!     println!("p(command) = {noul}");
//! }
//! # Ok(())
//! # }
//! ```

mod builder;
pub(crate) mod model;
pub(crate) mod validate;

pub use builder::CreateDecisionRequestBuilder;
pub use model::{
    CreateDecisionRequest, DecisionAnswer, DecisionApiVersion, DecisionBlock, DecisionBlockReason,
    DecisionInput, DecisionInstructions, DecisionOptions, DecisionPromptFeedback, DecisionQuestion,
    DecisionResponse, NoulCriteria,
};

use crate::client::Error;

/// The model a [`CreateDecisionRequestBuilder`] uses unless one is set.
pub const DEFAULT_MODEL: &str = "gemini-decision-2";

/// Returns the Google Cloud base URL, version included, of Gemini Decisions in `location`.
///
/// Decisions is served only on the `global` host and the `us` and `eu` multi-region hosts;
/// a single-region location such as `us-central1` has no Decisions endpoint.
///
/// # Errors
///
/// Returns [`Error::Validation`] for any location other than `global`, `us` or `eu`.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::{DecisionApiVersion, decisions_endpoint};
///
/// assert_eq!(
///     decisions_endpoint("eu", DecisionApiVersion::V1)?,
///     "https://aiplatform.eu.rep.googleapis.com/v1"
/// );
/// assert!(decisions_endpoint("us-central1", DecisionApiVersion::V1).is_err());
/// # Ok::<(), adk_gemini::ClientError>(())
/// ```
pub fn decisions_endpoint(
    location: &str,
    api_version: DecisionApiVersion,
) -> Result<String, Error> {
    let host = match location {
        "global" => "aiplatform.googleapis.com",
        "us" => "aiplatform.us.rep.googleapis.com",
        "eu" => "aiplatform.eu.rep.googleapis.com",
        other => {
            return Err(Error::Validation {
                message: format!(
                    "Gemini Decisions on Google Cloud serves the `global`, `us` and `eu` \
                     locations, not `{other}`; build the client with one of them"
                ),
            });
        }
    };
    Ok(format!("https://{host}/{}", api_version.as_str()))
}

/// Whether `endpoint` is one of Google's own Vertex AI hosts, where Decisions takes its host
/// from [`decisions_endpoint`]. Any other endpoint, such as a private or test one, is used
/// as given.
#[cfg(feature = "vertex")]
pub(crate) fn is_google_vertex_endpoint(endpoint: &str) -> bool {
    url::Url::parse(endpoint).ok().is_some_and(|url| {
        url.host_str().is_some_and(|host| {
            host.ends_with("aiplatform.googleapis.com")
                || (host.starts_with("aiplatform.") && host.ends_with(".rep.googleapis.com"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_endpoint_table() {
        let table: Vec<(&str, Option<String>)> =
            ["global", "us", "eu", "us-central1", "europe-west4"]
                .into_iter()
                .map(|location| {
                    (location, decisions_endpoint(location, DecisionApiVersion::V1).ok())
                })
                .collect();
        assert_eq!(
            table,
            vec![
                ("global", Some("https://aiplatform.googleapis.com/v1".to_string())),
                ("us", Some("https://aiplatform.us.rep.googleapis.com/v1".to_string())),
                ("eu", Some("https://aiplatform.eu.rep.googleapis.com/v1".to_string())),
                ("us-central1", None),
                ("europe-west4", None),
            ]
        );
        assert_eq!(
            decisions_endpoint("us", DecisionApiVersion::V1Beta1).unwrap(),
            "https://aiplatform.us.rep.googleapis.com/v1beta1"
        );
    }

    #[cfg(feature = "vertex")]
    #[test]
    fn google_hosts_are_told_apart_from_custom_endpoints() {
        let cases = [
            ("https://aiplatform.googleapis.com", true),
            ("https://us-central1-aiplatform.googleapis.com", true),
            ("https://aiplatform.us.rep.googleapis.com", true),
            ("http://127.0.0.1:8080", false),
            ("https://vertex.internal.example.com", false),
            ("not a url", false),
        ];
        for (endpoint, google) in cases {
            assert_eq!(is_google_vertex_endpoint(endpoint), google, "{endpoint}");
        }
    }
}
