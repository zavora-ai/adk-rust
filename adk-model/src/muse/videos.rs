//! Video generation with Muse Video 2 (`muse-video-2.0`) through the Meta Model API's Videos
//! endpoints.
//!
//! | Method | Endpoint |
//! |--------|----------|
//! | [`MuseVideosClient::create`] | `POST /v1/videos` (JSON) |
//! | [`MuseVideosClient::get`] | `GET /v1/videos/{id}` |
//! | [`MuseVideosClient::content`] | `GET /v1/videos/{id}/content` (MP4, H.264, 24 fps, AAC) |
//! | [`MuseVideosClient::wait`] | polls `get` until the video completes or fails |
//! | [`MuseVideosClient::generate`] | `create`, then `wait` |
//!
//! A video is 4 to 30 seconds of 720p with audio, billed at $0.08 per second of the requested
//! duration plus $0.08 per second of input video. `create` runs under the current run's meter
//! ([`adk_core::meter_usage`]): the spend hold covers the requested duration (10 seconds when
//! unset, 30 for `auto`) and the reference videos' length, and an accepted job commits both.
//! The reference videos' length is the one declared with
//! [`VideoRequest::with_reference_video_seconds`], else 30 seconds for each reference to a video
//! Muse generated (the longest it makes); a reference video by URL or file ID of undeclared
//! length leaves the cost unknown, so a cost cap refuses the request. A failed video whose
//! `error` carries `block_reasons` is a content-policy block, [`AdkError::policy_stop`], which is
//! never retried.
//!
//! Once a creation has been sent, a lost or unreadable answer still commits the hold: the job
//! may exist and bill, so the error carries the call's receipt under
//! `details.metadata["receipts"]` and is not retryable.
//!
//! Every request has a total timeout: 60 seconds, and 10 minutes for downloading content.

use std::time::Duration;

use super::config::MuseConfig;
use super::media::{self, MuseMediaReference};
use crate::catalog::MUSE_VIDEO_DEFAULT;
use crate::pricing::PricingCatalog;
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};
use adk_core::{
    AdkError, EndUser, ErrorCategory, ErrorComponent, MeteredUsage, Receipt, RetryHint, UsageCall,
    UsageUnit, UsageVector,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The total bound on one Videos request other than a content download.
const VIDEOS_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// The total bound on downloading a video's content.
const CONTENT_TIMEOUT: Duration = Duration::from_secs(600);
/// Meta asks clients to poll a video every 10 to 20 seconds.
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(15);
/// The longest prompt Video 2 takes, in characters.
const MAX_PROMPT_CHARS: usize = 32_000;
/// The most reference images, videos and audio clips one request takes.
const MAX_REFERENCE_IMAGES: usize = 20;
const MAX_REFERENCE_VIDEOS: usize = 5;
const MAX_REFERENCE_AUDIOS: usize = 5;
/// The durations Video 2 generates, in seconds.
const DURATION_SECONDS: std::ops::RangeInclusive<u32> = 4..=30;
/// The duration billed when a request sets none, and the bound held for `auto`.
const DEFAULT_DURATION_SECONDS: u32 = 10;
const AUTO_DURATION_BOUND_SECONDS: u32 = 30;
/// The longest video Muse generates, so the most a reference to one can bill.
const MAX_GENERATED_SECONDS: u32 = 30;

/// The length of a Video 2 video.
///
/// # Example
///
/// ```
/// use adk_model::muse::VideoDuration;
///
/// assert_ne!(VideoDuration::Seconds(8), VideoDuration::Auto);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VideoDuration {
    /// A length of 4 to 30 seconds.
    Seconds(u32),
    /// The model chooses the length; the spend hold covers 30 seconds.
    Auto,
}

/// The aspect ratio of a Video 2 video.
///
/// # Example
///
/// ```
/// use adk_model::muse::VideoRatio;
///
/// assert_eq!(serde_json::to_value(VideoRatio::Portrait9x16).unwrap(), "9:16");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum VideoRatio {
    /// 16:9.
    #[serde(rename = "16:9")]
    Landscape16x9,
    /// 4:3.
    #[serde(rename = "4:3")]
    Landscape4x3,
    /// 1:1.
    #[serde(rename = "1:1")]
    Square,
    /// 3:4.
    #[serde(rename = "3:4")]
    Portrait3x4,
    /// 9:16.
    #[serde(rename = "9:16")]
    Portrait9x16,
    /// 21:9.
    #[serde(rename = "21:9")]
    Cinema21x9,
    /// The model chooses.
    #[serde(rename = "auto")]
    Auto,
}

/// The strictness of Video 2's moderation.
///
/// # Example
///
/// ```
/// use adk_model::muse::VideoModeration;
///
/// assert_eq!(serde_json::to_value(VideoModeration::Low).unwrap(), "low");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum VideoModeration {
    /// Less restrictive moderation.
    Low,
    /// The default moderation.
    Auto,
}

/// One Video 2 generation: the prompt, reference media and options.
///
/// A prompt names references as `@Image1`, `@Video1` and `@Audio1`, in the order they are
/// added. Every video is 720p.
///
/// # Example
///
/// ```
/// use adk_core::EndUser;
/// use adk_model::muse::{MuseMediaReference, VideoDuration, VideoRatio, VideoRequest};
///
/// let request = VideoRequest::new("@Image1 walks along the beach at dusk")
///     .with_reference_image(MuseMediaReference::file_id("file-person"))
///     .with_duration(VideoDuration::Seconds(8))
///     .with_ratio(VideoRatio::Portrait9x16)
///     .with_end_user(EndUser::hashed(b"salt", "user-42"));
/// assert_eq!(request.reference_images.len(), 1);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct VideoRequest {
    /// The prompt, at most 32,000 characters.
    pub prompt: String,
    /// Up to 20 reference images: URLs or Files API IDs.
    pub reference_images: Vec<MuseMediaReference>,
    /// Up to 5 reference videos: URLs, Files API IDs or IDs of generated videos.
    pub reference_videos: Vec<MuseMediaReference>,
    /// The reference videos' total length in seconds, for the spend hold and the receipt:
    /// Meta bills input video at $0.08 per second, and its length cannot be read before
    /// sending. `None` holds 30 seconds for each reference to a generated video, and leaves
    /// the cost unknown for any other reference video.
    pub reference_video_seconds: Option<u32>,
    /// Up to 5 reference audio clips of at most 128 MiB: URLs or Files API IDs.
    pub reference_audios: Vec<MuseMediaReference>,
    /// The length; 10 seconds when unset.
    pub duration: Option<VideoDuration>,
    /// The aspect ratio.
    pub ratio: Option<VideoRatio>,
    /// The moderation level.
    pub moderation: Option<VideoModeration>,
    /// The end user, sent as `safety_identifier` (1 to 64 characters).
    pub end_user: Option<EndUser>,
}

impl VideoRequest {
    /// A request for `prompt` with every option unset.
    pub fn new(prompt: impl Into<String>) -> Self {
        Self { prompt: prompt.into(), ..Self::default() }
    }

    /// Adds a reference image, which the prompt names `@Image<n>`.
    pub fn with_reference_image(mut self, image: MuseMediaReference) -> Self {
        self.reference_images.push(image);
        self
    }

    /// Adds a reference video, which the prompt names `@Video<n>`.
    ///
    /// Meta bills each second of a reference video. Declare their total length with
    /// [`with_reference_video_seconds`](Self::with_reference_video_seconds) for a URL or file
    /// ID, or a cost cap refuses the request.
    pub fn with_reference_video(mut self, video: MuseMediaReference) -> Self {
        self.reference_videos.push(video);
        self
    }

    /// Declares the reference videos' total length in seconds, which the spend hold and the
    /// receipt bill at $0.08 per second beside the generated duration.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_model::muse::{MuseMediaReference, VideoDuration, VideoRequest};
    ///
    /// let request = VideoRequest::new("@Video1 in watercolour")
    ///     .with_reference_video(MuseMediaReference::url("https://example.com/clip.mp4"))
    ///     .with_reference_video_seconds(12)
    ///     .with_duration(VideoDuration::Seconds(8));
    /// assert_eq!(request.reference_video_seconds, Some(12));
    /// ```
    pub fn with_reference_video_seconds(mut self, seconds: u32) -> Self {
        self.reference_video_seconds = Some(seconds);
        self
    }

    /// Adds a reference audio clip, which the prompt names `@Audio<n>`.
    pub fn with_reference_audio(mut self, audio: MuseMediaReference) -> Self {
        self.reference_audios.push(audio);
        self
    }

    /// Sets the length.
    pub fn with_duration(mut self, duration: VideoDuration) -> Self {
        self.duration = Some(duration);
        self
    }

    /// Sets the aspect ratio.
    pub fn with_ratio(mut self, ratio: VideoRatio) -> Self {
        self.ratio = Some(ratio);
        self
    }

    /// Sets the moderation level.
    pub fn with_moderation(mut self, moderation: VideoModeration) -> Self {
        self.moderation = Some(moderation);
        self
    }

    /// Sets the end user Meta's safety systems attribute the request to.
    pub fn with_end_user(mut self, end_user: EndUser) -> Self {
        self.end_user = Some(end_user);
        self
    }

    /// The seconds billed: the requested duration, 10 when unset, and 30 for `auto`.
    fn billed_seconds(&self) -> u32 {
        match self.duration {
            Some(VideoDuration::Seconds(seconds)) => seconds,
            Some(VideoDuration::Auto) => AUTO_DURATION_BOUND_SECONDS,
            None => DEFAULT_DURATION_SECONDS,
        }
    }

    /// The input video seconds billed: the declared length, else 30 for each reference to a
    /// generated video; `None` when a reference video by URL or file ID has no declared length.
    fn input_video_seconds(&self) -> Option<u32> {
        if let Some(seconds) = self.reference_video_seconds {
            return Some(seconds);
        }
        self.reference_videos.iter().try_fold(0u32, |seconds, reference| match reference {
            MuseMediaReference::VideoId(_) => Some(seconds.saturating_add(MAX_GENERATED_SECONDS)),
            MuseMediaReference::Url(_) | MuseMediaReference::FileId(_) => None,
        })
    }
}

/// The state of a video job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VideoStatus {
    /// Waiting to start.
    Queued,
    /// Generating.
    InProgress,
    /// Done; the content can be downloaded for 30 days.
    Completed,
    /// Failed; the video's `error` says why.
    Failed,
    /// A state this version does not know.
    #[serde(other)]
    Unknown,
}

/// A rule that blocked a video, and the kind of content it applied to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VideoBlockReason {
    /// The rule.
    #[serde(default)]
    pub rule: String,
    /// The content the rule applied to, such as the prompt or a reference.
    #[serde(default)]
    pub content_type: String,
}

/// Why a video failed.
///
/// A failure with `block_reasons` is a content-policy block, which
/// [`to_adk_error`](Self::to_adk_error) turns into a [policy stop](AdkError::policy_stop).
///
/// # Example
///
/// ```
/// use adk_model::muse::MuseVideoError;
///
/// let blocked: MuseVideoError = serde_json::from_value(serde_json::json!({
///     "code": "content_blocked",
///     "message": "The request was blocked.",
///     "retryable": false,
///     "block_reasons": [{"rule": "public_figure", "content_type": "prompt"}],
/// }))?;
/// let error = blocked.to_adk_error();
/// assert!(error.is_policy_stop());
/// assert!(!error.is_retryable());
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MuseVideoError {
    /// Meta's error code.
    #[serde(default)]
    pub code: String,
    /// What went wrong.
    #[serde(default)]
    pub message: String,
    /// Whether sending the same request again may succeed.
    #[serde(default)]
    pub retryable: bool,
    /// The content-policy rules that blocked the video; empty for any other failure.
    #[serde(default)]
    pub block_reasons: Vec<VideoBlockReason>,
}

impl MuseVideoError {
    /// The error to return for this failure.
    ///
    /// | Failure | Error |
    /// |---------|-------|
    /// | `block_reasons` present | [`AdkError::policy_stop`] (`model.policy_stop`), with the rules as its policy and `block_reasons` in `details.metadata["blockReasons"]`; never retried |
    /// | `retryable` | `model.muse.video_failed`, `Unavailable`, retryable |
    /// | otherwise | `model.muse.video_failed`, `Internal` |
    ///
    /// Meta's code is in `details.metadata["videoErrorCode"]`.
    pub fn to_adk_error(&self) -> AdkError {
        let mut error = if self.block_reasons.is_empty() {
            let category =
                if self.retryable { ErrorCategory::Unavailable } else { ErrorCategory::Internal };
            AdkError::new(
                ErrorComponent::Model,
                category,
                "model.muse.video_failed",
                format!("Muse video generation failed ({}): {}", self.code, self.message),
            )
            .with_provider("muse")
            .with_retry(RetryHint { should_retry: self.retryable, ..RetryHint::default() })
        } else {
            let rules = self
                .block_reasons
                .iter()
                .map(|reason| reason.rule.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let mut error = AdkError::policy_stop(
                "muse",
                rules.clone(),
                format!(
                    "Muse blocked the video under its content policy ({rules}): {}; change the \
                     prompt or references before sending it again",
                    self.message
                ),
            );
            error.details.metadata.insert("blockReasons".to_string(), json!(self.block_reasons));
            error
        };
        error.details.metadata.insert("videoErrorCode".to_string(), json!(self.code));
        error
    }
}

/// A Video 2 job, as `create`, `get` and `wait` return it.
///
/// # Example
///
/// ```
/// use adk_model::muse::{MuseVideo, VideoStatus};
///
/// let video: MuseVideo = serde_json::from_value(serde_json::json!({
///     "id": "video_123",
///     "object": "video",
///     "status": "in_progress",
/// }))?;
/// assert_eq!(video.status, VideoStatus::InProgress);
/// assert_eq!(video.extra["object"], "video");
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MuseVideo {
    /// The video's ID.
    pub id: String,
    /// The job's state.
    pub status: VideoStatus,
    /// Why the video failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<MuseVideoError>,
    /// Every other field of the video object, as the API returned it.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Client for Muse Video 2.
///
/// # Example
///
/// ```rust,ignore
/// use std::time::Duration;
///
/// use adk_model::catalog::MUSE_VIDEO_DEFAULT;
/// use adk_model::muse::{MuseConfig, MuseVideosClient, VideoDuration, VideoRequest};
///
/// let videos = MuseVideosClient::new(MuseConfig::new(api_key, MUSE_VIDEO_DEFAULT))?;
/// let request = VideoRequest::new("a paper boat on a rainy street")
///     .with_duration(VideoDuration::Seconds(4));
/// let video = videos.generate(request, Duration::from_secs(600)).await?;
/// let mp4 = videos.content(&video.id).await?;
/// ```
pub struct MuseVideosClient {
    client: Client,
    config: MuseConfig,
    retry_config: RetryConfig,
    poll_interval: Duration,
}

impl MuseVideosClient {
    /// Creates a Videos client. A config with no model, or a Spark or Ember chat model, is
    /// given `muse-video-2.0`.
    ///
    /// # Errors
    ///
    /// Returns `model.muse.request` when the HTTP client cannot be built.
    pub fn new(mut config: MuseConfig) -> Result<Self, AdkError> {
        if config.model.is_empty()
            || config.model.starts_with("muse-spark")
            || config.model.starts_with("muse-ember")
        {
            config.model = MUSE_VIDEO_DEFAULT.to_string();
        }
        let client = crate::HttpTimeouts::default()
            .apply(Client::builder())
            .timeout(VIDEOS_REQUEST_TIMEOUT)
            .build()
            .map_err(|error| media::transport_error("videos", &error))?;
        Ok(Self {
            client,
            config,
            retry_config: RetryConfig::default(),
            poll_interval: DEFAULT_POLL_INTERVAL,
        })
    }

    /// Sets the retry policy of `get` and `content`. `create` is sent once, since a second
    /// attempt can start and bill a second video.
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// Sets how often [`wait`](Self::wait) polls; Meta asks for every 10 to 20 seconds, and
    /// the default is 15.
    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }

    /// Starts generating a video.
    ///
    /// # Errors
    ///
    /// Before sending, `model.muse.invalid_video_request` for a prompt over 32,000 characters,
    /// too many references, a video ID outside the reference videos, or a duration outside 4
    /// to 30 seconds, and `model.muse.invalid_safety_identifier` for an end user Meta does not
    /// accept; the current run's refusal (spend limit, budget), which under a cost cap includes
    /// a reference video by URL or file ID whose length was not declared
    /// ([`VideoRequest::with_reference_video_seconds`]); then the API error
    /// (`model.muse.api_error`); and with the call's receipt, `model.muse.unreadable_response`
    /// when an accepted job's answer cannot be read, or `model.muse.request` (not retryable)
    /// when the request was sent and its answer lost.
    pub async fn create(&self, request: VideoRequest) -> Result<MuseVideo, AdkError> {
        self.create_with_receipt(request).await.map(|(video, _)| video)
    }

    /// Fetches a video's state.
    ///
    /// # Errors
    ///
    /// Returns `model.muse.invalid_video_id` for an ID that is not a plain identifier, the
    /// API error (`model.muse.api_error`), or `model.muse.unreadable_response`.
    pub async fn get(&self, id: &str) -> Result<MuseVideo, AdkError> {
        let text =
            self.get_path(&format!("videos/{}", video_id(id)?), VIDEOS_REQUEST_TIMEOUT).await?;
        let text = String::from_utf8(text).map_err(|_| unreadable("the video is not UTF-8"))?;
        serde_json::from_str(&text)
            .map_err(|error| unreadable(&adk_core::json_error_summary(&error)))
    }

    /// Downloads a completed video: MP4 with H.264 video at 24 fps and AAC audio. Content is
    /// kept for 30 days.
    ///
    /// # Errors
    ///
    /// Returns `model.muse.invalid_video_id` for an ID that is not a plain identifier, or the
    /// API error (`model.muse.api_error`).
    pub async fn content(&self, id: &str) -> Result<Vec<u8>, AdkError> {
        self.get_path(&format!("videos/{}/content", video_id(id)?), CONTENT_TIMEOUT).await
    }

    /// Polls a video until it completes or fails, for at most `timeout`.
    ///
    /// # Errors
    ///
    /// For a failed video, [`MuseVideoError::to_adk_error`] — a
    /// [policy stop](AdkError::policy_stop) when content policy blocked it — or
    /// `model.muse.video_failed` when it carries no error; `model.muse.video_wait_timeout`
    /// (`Timeout`) when `timeout` passes first; or the error of a poll.
    pub async fn wait(&self, id: &str, timeout: Duration) -> Result<MuseVideo, AdkError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let video = self.get(id).await?;
            match video.status {
                VideoStatus::Completed => return Ok(video),
                VideoStatus::Failed => {
                    return Err(video.error.as_ref().map_or_else(
                        || {
                            AdkError::new(
                                ErrorComponent::Model,
                                ErrorCategory::Internal,
                                "model.muse.video_failed",
                                format!("Muse video {id} failed without an error"),
                            )
                            .with_provider("muse")
                        },
                        MuseVideoError::to_adk_error,
                    ));
                }
                VideoStatus::Queued | VideoStatus::InProgress | VideoStatus::Unknown => {}
            }
            if tokio::time::Instant::now() + self.poll_interval > deadline {
                return Err(AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Timeout,
                    "model.muse.video_wait_timeout",
                    format!(
                        "Muse video {id} was still {:?} after {timeout:?}; wait for it again with \
                         MuseVideosClient::wait, since the job keeps running",
                        video.status
                    ),
                )
                .with_provider("muse"));
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }

    /// Starts a video and waits for it, for at most `timeout`.
    ///
    /// # Errors
    ///
    /// As [`create`](Self::create), then as [`wait`](Self::wait); an error after the job was
    /// accepted carries the creation's receipt under `details.metadata["receipts"]`.
    pub async fn generate(
        &self,
        request: VideoRequest,
        timeout: Duration,
    ) -> Result<MuseVideo, AdkError> {
        let (video, receipt) = self.create_with_receipt(request).await?;
        self.wait(&video.id, timeout).await.map_err(|error| media::with_receipt(error, &receipt))
    }

    /// Sends one creation under the current run's meter, with the receipt of the accepted job.
    async fn create_with_receipt(
        &self,
        request: VideoRequest,
    ) -> Result<(MuseVideo, Receipt), AdkError> {
        let body = self.video_body(&request)?;
        let input_seconds = request.input_video_seconds();
        let seconds = request.billed_seconds().saturating_add(input_seconds.unwrap_or(0));
        let billed = UsageVector::new().with(UsageUnit::VideoMillis, u64::from(seconds) * 1_000);
        // Input video of unknown length leaves the cost unknown, which a cost cap refuses.
        let cost = input_seconds.and_then(|_| {
            PricingCatalog::standard().unit_cost_micro_usd(
                Some("muse"),
                &self.config.model,
                &billed,
            )
        });
        if input_seconds.is_none() {
            tracing::debug!(
                gen_ai.request.model = %self.config.model,
                "muse video reference length undeclared; cost unknown"
            );
        }
        let mut call = UsageCall::new("muse", self.config.model.clone()).with_units(billed.clone());
        let mut usage = MeteredUsage::new(billed);
        if let Some(cost) = cost {
            call = call.with_max_cost_micro_usd(cost);
            usage = usage.with_cost_micro_usd(cost);
        }
        let url = format!("{}/videos", self.base());
        adk_core::meter_usage(call, async {
            let receipt = media::receipt(&self.config.model, &usage);
            let sent = self
                .client
                .post(&url)
                .header("Authorization", format!("Bearer {}", self.config.api_key))
                .json(&body)
                .send()
                .await;
            // A connection that never opened or a refused job releases the hold.
            let text = match media::read_posted(sent, "videos").await? {
                media::Posted::Answer(text) => text,
                media::Posted::Lost(error) => {
                    let error = media::with_receipt(error, &receipt);
                    return Ok((Err(error), usage.with_receipt(receipt)));
                }
            };
            // The job was accepted, so it is billed whether or not its answer can be read.
            Ok(match serde_json::from_str::<MuseVideo>(&text) {
                Ok(video) => {
                    let receipt = receipt.with_request_id(video.id.clone());
                    (Ok((video, receipt.clone())), usage.with_receipt(receipt))
                }
                Err(error) => {
                    let error = unreadable(&adk_core::json_error_summary(&error));
                    (Err(media::with_receipt(error, &receipt)), usage.with_receipt(receipt))
                }
            })
        })
        .await?
    }

    /// The JSON body of `request`, checked against the documented limits.
    fn video_body(&self, request: &VideoRequest) -> Result<Value, AdkError> {
        let invalid = |message: String| media::invalid("model.muse.invalid_video_request", message);
        let prompt_chars = request.prompt.chars().count();
        if prompt_chars > MAX_PROMPT_CHARS {
            return Err(invalid(format!(
                "a Video 2 prompt takes at most {MAX_PROMPT_CHARS} characters, not {prompt_chars}"
            )));
        }
        if let Some(VideoDuration::Seconds(seconds)) = request.duration
            && !DURATION_SECONDS.contains(&seconds)
        {
            return Err(invalid(format!(
                "Video 2 generates 4 to 30 seconds, not {seconds}; use VideoDuration::Auto to let \
                 the model choose"
            )));
        }
        let mut fields = Map::from_iter([
            ("model".to_string(), json!(self.config.model)),
            ("prompt".to_string(), json!(request.prompt)),
        ]);
        for (key, kind, references, most) in [
            ("reference_images", "image", &request.reference_images, MAX_REFERENCE_IMAGES),
            ("reference_videos", "video", &request.reference_videos, MAX_REFERENCE_VIDEOS),
            ("reference_audios", "audio", &request.reference_audios, MAX_REFERENCE_AUDIOS),
        ] {
            if references.is_empty() {
                continue;
            }
            if references.len() > most {
                return Err(invalid(format!(
                    "Video 2 takes at most {most} {key}, not {}",
                    references.len()
                )));
            }
            let wire = references
                .iter()
                .map(|reference| {
                    reference.to_wire(kind).ok_or_else(|| {
                        invalid(format!(
                            "a video ID is a reference video only, not one of the {key}"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            fields.insert(key.to_string(), Value::Array(wire));
        }
        match request.duration {
            Some(VideoDuration::Seconds(seconds)) => {
                fields.insert("duration".to_string(), json!(seconds));
            }
            Some(VideoDuration::Auto) => {
                fields.insert("duration".to_string(), json!("auto"));
            }
            None => {}
        }
        if let Some(ratio) = request.ratio {
            fields.insert("ratio".to_string(), json!(ratio));
        }
        if let Some(moderation) = request.moderation {
            fields.insert("moderation".to_string(), json!(moderation));
        }
        if let Some(end_user) = &request.end_user {
            fields.insert("safety_identifier".to_string(), media::safety_identifier(end_user)?);
        }
        Ok(Value::Object(fields))
    }

    /// The body of `GET {base}/{path}`, retried under the client's policy.
    async fn get_path(&self, path: &str, timeout: Duration) -> Result<Vec<u8>, AdkError> {
        let url = format!("{}/{path}", self.base());
        execute_with_retry(&self.retry_config, is_retryable_model_error, || async {
            let response = self
                .client
                .get(&url)
                .header("Authorization", format!("Bearer {}", self.config.api_key))
                .timeout(timeout)
                .send()
                .await
                .map_err(|error| media::transport_error("videos", &error))?;
            if !response.status().is_success() {
                // `read_text` returns the API error for an unsuccessful answer.
                return media::read_text(response, "videos").await.map(String::into_bytes);
            }
            response
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .map_err(|error| media::transport_error("videos", &error))
        })
        .await
    }

    fn base(&self) -> String {
        self.config.effective_base_url().trim_end_matches('/').to_string()
    }
}

/// `id` when it is a plain identifier that is safe in a URL path.
fn video_id(id: &str) -> Result<&str, AdkError> {
    if !id.is_empty()
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && id != "."
        && id != ".."
    {
        return Ok(id);
    }
    Err(media::invalid(
        "model.muse.invalid_video_id",
        format!("`{id}` is not a Muse video ID; pass the `id` of a video `create` returned"),
    ))
}

/// The error for a successful Videos answer that cannot be read.
fn unreadable(detail: &str) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.muse.unreadable_response",
        format!("Muse returned a video that cannot be read: {detail}"),
    )
    .with_provider("muse")
}
