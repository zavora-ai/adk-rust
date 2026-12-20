//! Image generation and editing via the Meta Model API (`muse-image-1.0`, `muse-image-2.0`).
//!
//! OpenAI Images-compatible endpoints:
//! - `POST /v1/images/generations` (text-to-image)
//! - `POST /v1/images/edits` (image edit/compose: multipart, or JSON `images` on Image 2)
//!
//! [`MuseImagesClient::generate`] and [`MuseImagesClient::edit`] take [`ImageOptions`].
//! [`MuseImagesClient::generate_image`] and [`MuseImagesClient::edit_images`] take an
//! [`ImageRequest`] carrying Image 2's fields — an exact size, the output format, up to ten
//! input images and `safety_identifier` — and return an [`ImageResult`].
//!
//! Every call is metered against the current run ([`adk_core::meter_usage`]): the spend
//! hold covers the requested image count at the catalog's per-image price, and the images
//! returned are committed. A call refused by the run's budget or spend ledger is not sent.
//! When a sent request's answer is lost (a timeout or dropped connection) or cannot be read,
//! the requested count is committed and the error carries the call's receipt under
//! `details.metadata["receipts"]`. A request is retried only when the connection never opened
//! or Meta answered 429: after a 5xx or a lost answer Meta may have generated the images, and a
//! second attempt would bill a second generation.
//! Every request is bounded at ten minutes in total.

use std::time::Duration;

use super::config::MuseConfig;
use super::media::{self, MuseMediaReference};
use crate::pricing::PricingCatalog;
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};
use adk_core::{
    AdkError, EndUser, ErrorCategory, ErrorComponent, MeteredUsage, UsageCall, UsageUnit,
    UsageVector,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Model served by the Images endpoints.
pub const MUSE_IMAGE_MODEL: &str = "muse-image-1.0";

/// Muse Image 2: exact sizes, up to ten input images and `webp`, `png` or `jpeg` output, at
/// $0.01 per image returned. It is served on the Images endpoints only.
pub const MUSE_IMAGE_2_MODEL: &str = "muse-image-2.0";

/// The total bound on one Images request, upload and generation included.
const IMAGES_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

/// The most images one request returns, and the most input images one edit takes.
const MAX_IMAGES: usize = 10;

/// The pixel count Image 2 takes for an exact size, after rounding each side up to a multiple
/// of 16.
const IMAGE_2_PIXELS: std::ops::RangeInclusive<u64> = 262_144..=4_608_000;

/// One generated or edited image.
#[derive(Debug, Clone, Deserialize)]
pub struct ImageData {
    /// Base64 PNG/JPEG bytes, when `response_format` is `b64_json` (the default).
    #[serde(default)]
    pub b64_json: Option<String>,
    /// Hosted URL, when `response_format` is `url`.
    #[serde(default)]
    pub url: Option<String>,
    /// The prompt the model used after any rewrite.
    #[serde(default)]
    pub revised_prompt: Option<String>,
}

impl ImageData {
    /// Decoded image bytes, for `b64_json` results.
    ///
    /// # Errors
    ///
    /// Returns `model.muse.image_decode` when the result carries no base64 body or
    /// the body is not valid base64.
    pub fn bytes(&self) -> Result<Vec<u8>, AdkError> {
        use base64::Engine as _;
        let b64 = self.b64_json.as_deref().ok_or_else(|| {
            AdkError::model(
                "muse image result has no b64_json body; request b64_json or use the url",
            )
        })?;
        base64::engine::general_purpose::STANDARD.decode(b64).map_err(|e| {
            AdkError::new(
                ErrorComponent::Model,
                adk_core::ErrorCategory::InvalidInput,
                "model.muse.image_decode",
                format!("muse image result is not valid base64: {e}"),
            )
            .with_provider("muse")
        })
    }
}

/// Images response envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct ImagesResponse {
    /// Unix creation timestamp.
    pub created: u64,
    /// Generated images.
    #[serde(default)]
    pub data: Vec<ImageData>,
}

/// Options for one image call.
#[derive(Debug, Clone, Default)]
pub struct ImageOptions {
    /// Number of images (billed per image; failures are free).
    pub n: Option<u32>,
    /// `WxH` size (aspect over 16:1 is rejected).
    pub size: Option<String>,
    /// `b64_json` (default) or `url`.
    pub response_format: Option<String>,
}

/// The encoding of the images Image 2 returns.
///
/// # Example
///
/// ```
/// use adk_model::muse::ImageOutputFormat;
///
/// assert_eq!(serde_json::to_value(ImageOutputFormat::Webp).unwrap(), "webp");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ImageOutputFormat {
    /// WebP.
    Webp,
    /// PNG.
    Png,
    /// JPEG.
    Jpeg,
}

/// One Image 2 generation or edit: the prompt, the input images of an edit, and the options
/// Image 2 adds over [`ImageOptions`].
///
/// A prompt names input images as `@Image1`, `@Image2` and so on, in the order they are added.
/// Results are always base64 (`b64_json`).
///
/// # Example
///
/// ```
/// use adk_core::EndUser;
/// use adk_model::muse::{ImageOutputFormat, ImageRequest, MuseMediaReference};
///
/// let request = ImageRequest::new("Put the cat from @Image1 on the sofa from @Image2")
///     .with_image(MuseMediaReference::file_id("file-cat"))
///     .with_image(MuseMediaReference::url("https://example.com/sofa.png"))
///     .with_size(1536, 1024)
///     .with_n(2)
///     .with_output_format(ImageOutputFormat::Png)
///     .with_end_user(EndUser::hashed(b"salt", "user-42"));
/// assert_eq!(request.size.as_deref(), Some("1536x1024"));
/// assert_eq!(request.images.len(), 2);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct ImageRequest {
    /// The prompt.
    pub prompt: String,
    /// The input images of an edit, one to ten; empty for a generation.
    pub images: Vec<MuseMediaReference>,
    /// The number of images, 1 to 10 (one when unset); each image returned is billed.
    pub n: Option<u32>,
    /// `WxH` or `auto`. On Image 2 the sides are rounded up to multiples of 16, and the size
    /// must lie between 1:4 and 4:1 and cover 262,144 to 4,608,000 pixels.
    pub size: Option<String>,
    /// The encoding of the returned images.
    pub output_format: Option<ImageOutputFormat>,
    /// The end user, sent as `safety_identifier` (1 to 64 characters).
    pub end_user: Option<EndUser>,
}

impl ImageRequest {
    /// A request for `prompt` with every option unset.
    pub fn new(prompt: impl Into<String>) -> Self {
        Self { prompt: prompt.into(), ..Self::default() }
    }

    /// Adds an input image, which the prompt names `@Image<n>` in the order added.
    pub fn with_image(mut self, image: MuseMediaReference) -> Self {
        self.images.push(image);
        self
    }

    /// Sets the number of images, 1 to 10.
    pub fn with_n(mut self, n: u32) -> Self {
        self.n = Some(n);
        self
    }

    /// Sets an exact size of `width` by `height` pixels.
    pub fn with_size(mut self, width: u32, height: u32) -> Self {
        self.size = Some(format!("{width}x{height}"));
        self
    }

    /// Lets the model choose the size.
    pub fn with_auto_size(mut self) -> Self {
        self.size = Some("auto".to_string());
        self
    }

    /// Sets the encoding of the returned images.
    pub fn with_output_format(mut self, output_format: ImageOutputFormat) -> Self {
        self.output_format = Some(output_format);
        self
    }

    /// Sets the end user Meta's safety systems attribute the request to.
    pub fn with_end_user(mut self, end_user: EndUser) -> Self {
        self.end_user = Some(end_user);
        self
    }
}

/// The images an [`ImageRequest`] returned, with the format and size Image 2 reports.
///
/// # Example
///
/// ```
/// use adk_model::muse::ImageResult;
///
/// let result: ImageResult = serde_json::from_value(serde_json::json!({
///     "created": 1_765_800_000,
///     "data": [{"b64_json": "aGVsbG8="}],
///     "output_format": "webp",
///     "size": "1024x1024",
/// }))?;
/// assert_eq!(result.data[0].bytes()?, b"hello");
/// assert_eq!(result.size.as_deref(), Some("1024x1024"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct ImageResult {
    /// Unix creation timestamp.
    pub created: u64,
    /// The images, base64-encoded.
    #[serde(default)]
    pub data: Vec<ImageData>,
    /// The encoding of the images (`webp`, `png` or `jpeg`).
    #[serde(default)]
    pub output_format: Option<String>,
    /// The size of the images, `WxH`.
    #[serde(default)]
    pub size: Option<String>,
}

/// Client for `muse-image-1.0` and `muse-image-2.0` generation and edits.
///
/// # Example
///
/// ```rust,ignore
/// use adk_model::muse::{ImageRequest, MUSE_IMAGE_2_MODEL, MuseConfig, MuseImagesClient};
///
/// let images = MuseImagesClient::new(MuseConfig::new(api_key, "muse-image-1.0"))?;
/// let response = images.generate("a red barn at dawn", Default::default()).await?;
///
/// let image_2 = MuseImagesClient::new(MuseConfig::new(api_key, MUSE_IMAGE_2_MODEL))?;
/// let result = image_2.generate_image(ImageRequest::new("a red barn").with_size(1536, 1024)).await?;
/// ```
pub struct MuseImagesClient {
    client: Client,
    config: MuseConfig,
    retry_config: RetryConfig,
}

impl MuseImagesClient {
    /// Create an Images client. An empty, Spark or Ember model is replaced with
    /// `muse-image-1.0`.
    pub fn new(mut config: MuseConfig) -> Result<Self, AdkError> {
        if config.model.is_empty()
            || config.model.starts_with("muse-spark")
            || config.model.starts_with("muse-ember")
        {
            config.model = MUSE_IMAGE_MODEL.to_string();
        }
        let client = crate::HttpTimeouts::default()
            .apply(Client::builder())
            .timeout(IMAGES_REQUEST_TIMEOUT)
            .build()
            .map_err(|e| AdkError::model(format!("Failed to create HTTP client: {e}")))?;
        Ok(Self { client, config, retry_config: RetryConfig::default() })
    }

    /// Generate images from a text prompt.
    ///
    /// # Errors
    ///
    /// Returns the API error (HTTP status, code `model.muse.api_error`) on rejection, or
    /// the current run's refusal (spend limit, budget) before anything is sent.
    pub async fn generate(
        &self,
        prompt: impl Into<String>,
        options: ImageOptions,
    ) -> Result<ImagesResponse, AdkError> {
        let url = format!("{}/images/generations", self.base());
        let call = self.usage_call(options.n);
        let body = serde_json::json!({
            "model": self.config.model,
            "prompt": prompt.into(),
            "n": options.n,
            "size": options.size,
            "response_format": options.response_format,
        });
        adk_core::meter_usage(call, async {
            let posted = self.post_json(&url, body).await?;
            Ok(self.settle(posted, options.n, |text| {
                parse_images(text).map(|response| {
                    let returned = response.data.len();
                    (response, returned)
                })
            }))
        })
        .await?
    }

    /// Edit or compose from an existing image (multipart upload).
    ///
    /// # Errors
    ///
    /// Returns the API error (HTTP status, code `model.muse.api_error`) on rejection, or
    /// the current run's refusal (spend limit, budget) before anything is sent.
    pub async fn edit(
        &self,
        image: Vec<u8>,
        filename: impl Into<String>,
        content_type: &str,
        prompt: impl Into<String>,
        options: ImageOptions,
    ) -> Result<ImagesResponse, AdkError> {
        let url = format!("{}/images/edits", self.base());
        let call = self.usage_call(options.n);
        let filename = filename.into();
        let prompt = prompt.into();
        let (opt_n, opt_size, opt_format) =
            (options.n, options.size.clone(), options.response_format.clone());
        let client = self.client.clone();
        let api_key = self.config.api_key.clone();
        let model = self.config.model.clone();
        let retry_config = self.retry_config.clone();
        let edited = execute_with_retry(&retry_config, never_generated, || {
            let client = client.clone();
            let url = url.clone();
            let api_key = api_key.clone();
            let image = image.clone();
            let filename = filename.clone();
            let prompt = prompt.clone();
            let model = model.clone();
            let (opt_n, opt_size, opt_format) = (opt_n, opt_size.clone(), opt_format.clone());
            async move {
                let part = reqwest::multipart::Part::bytes(image)
                    .file_name(filename)
                    .mime_str(content_type)
                    .map_err(|e| AdkError::model(format!("invalid image content type: {e}")))?;
                let mut form = reqwest::multipart::Form::new()
                    .text("model", model)
                    .text("prompt", prompt)
                    .part("image", part);
                if let Some(n) = opt_n {
                    form = form.text("n", n.to_string());
                }
                if let Some(size) = &opt_size {
                    form = form.text("size", size.clone());
                }
                if let Some(format) = &opt_format {
                    form = form.text("response_format", format.clone());
                }
                let sent = client
                    .post(&url)
                    .header("Authorization", format!("Bearer {api_key}"))
                    .multipart(form)
                    .send()
                    .await;
                media::read_posted(sent, "images").await
            }
        });
        adk_core::meter_usage(call, async {
            let posted = edited.await?;
            Ok(self.settle(posted, opt_n, |text| {
                parse_images(text).map(|response| {
                    let returned = response.data.len();
                    (response, returned)
                })
            }))
        })
        .await?
    }

    /// Generates images from an [`ImageRequest`] without input images.
    ///
    /// # Errors
    ///
    /// Before sending, `model.muse.invalid_image_request` for input images (send them with
    /// [`edit_images`](Self::edit_images)) or an image count outside 1 to 10,
    /// `model.muse.invalid_image_size` for an Image 2 size outside its range, and
    /// `model.muse.invalid_safety_identifier` for an end user Meta does not accept; the
    /// current run's refusal (spend limit, budget); then the API error (`model.muse.api_error`)
    /// or `model.muse.unreadable_response` with the call's receipt.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_model::muse::{ImageOutputFormat, ImageRequest};
    ///
    /// let result = images
    ///     .generate_image(ImageRequest::new("a red barn at dawn").with_output_format(ImageOutputFormat::Png))
    ///     .await?;
    /// let png = result.data[0].bytes()?;
    /// ```
    pub async fn generate_image(&self, request: ImageRequest) -> Result<ImageResult, AdkError> {
        if !request.images.is_empty() {
            return Err(media::invalid(
                "model.muse.invalid_image_request",
                "a generation takes no input images; send them with MuseImagesClient::edit_images"
                    .to_string(),
            ));
        }
        let body = self.image_body(&request, None)?;
        self.send_image_request("generations", body, request.n).await
    }

    /// Edits or composes one to ten input images as an [`ImageRequest`] describes, sent as
    /// JSON `images` (`{"image_url": …}` or `{"file_id": …}`).
    ///
    /// # Errors
    ///
    /// As [`generate_image`](Self::generate_image), with `model.muse.invalid_image_request`
    /// for no input image, more than ten, or a video ID among them.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_model::muse::{ImageRequest, MuseMediaReference};
    ///
    /// let request = ImageRequest::new("Make @Image1 a watercolour")
    ///     .with_image(MuseMediaReference::file_id("file-photo"));
    /// let result = images.edit_images(request).await?;
    /// ```
    pub async fn edit_images(&self, request: ImageRequest) -> Result<ImageResult, AdkError> {
        if request.images.is_empty() || request.images.len() > MAX_IMAGES {
            return Err(media::invalid(
                "model.muse.invalid_image_request",
                format!(
                    "an edit takes 1 to {MAX_IMAGES} input images, not {}",
                    request.images.len()
                ),
            ));
        }
        let images = request
            .images
            .iter()
            .map(|image| {
                image.to_wire("image").ok_or_else(|| {
                    media::invalid(
                        "model.muse.invalid_image_request",
                        "an input image is a URL or a Files API ID, not a video ID".to_string(),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let body = self.image_body(&request, Some(images))?;
        self.send_image_request("edits", body, request.n).await
    }

    /// The JSON body of an [`ImageRequest`], checked against the documented limits.
    fn image_body(
        &self,
        request: &ImageRequest,
        images: Option<Vec<Value>>,
    ) -> Result<Value, AdkError> {
        if let Some(n) = request.n
            && !(1..=MAX_IMAGES as u32).contains(&n)
        {
            return Err(media::invalid(
                "model.muse.invalid_image_request",
                format!("Muse returns 1 to {MAX_IMAGES} images per request, not {n}"),
            ));
        }
        if let Some(size) = &request.size
            && size != "auto"
            && self.config.model.starts_with("muse-image-2")
        {
            let sides = size.split_once('x').and_then(|(width, height)| {
                Some((width.parse::<u64>().ok()?, height.parse::<u64>().ok()?))
            });
            let fits = sides.is_some_and(|(width, height)| {
                let rounded = |side: u64| side.div_ceil(16).saturating_mul(16);
                width > 0
                    && height > 0
                    && width <= height.saturating_mul(4)
                    && height <= width.saturating_mul(4)
                    && IMAGE_2_PIXELS.contains(&rounded(width).saturating_mul(rounded(height)))
            });
            if !fits {
                return Err(media::invalid(
                    "model.muse.invalid_image_size",
                    format!(
                        "Image 2 takes `auto` or a `WxH` size between 1:4 and 4:1 covering \
                         262,144 to 4,608,000 pixels, not `{size}`; 1024x1024 and 1536x1024 fit"
                    ),
                ));
            }
        }
        let mut body = json!({"model": self.config.model, "prompt": request.prompt});
        let fields = [
            ("images", images.map(Value::Array)),
            ("n", request.n.map(Value::from)),
            ("size", request.size.clone().map(Value::from)),
            ("output_format", request.output_format.map(|format| json!(format))),
            (
                "safety_identifier",
                request.end_user.as_ref().map(media::safety_identifier).transpose()?,
            ),
        ];
        if let Some(body) = body.as_object_mut() {
            body.extend(
                fields
                    .into_iter()
                    .filter_map(|(key, value)| value.map(|value| (key.to_string(), value))),
            );
        }
        Ok(body)
    }

    /// Sends an [`ImageRequest`] body to `/images/{endpoint}` under the current run's meter.
    async fn send_image_request(
        &self,
        endpoint: &str,
        body: Value,
        n: Option<u32>,
    ) -> Result<ImageResult, AdkError> {
        let url = format!("{}/images/{endpoint}", self.base());
        let call = self.usage_call(n);
        adk_core::meter_usage(call, async {
            let posted = self.post_json(&url, body).await?;
            Ok(self.settle(posted, n, |text| {
                let result = serde_json::from_str::<ImageResult>(text).map_err(|error| {
                    AdkError::new(
                        ErrorComponent::Model,
                        ErrorCategory::Internal,
                        "model.muse.unreadable_response",
                        format!(
                            "Muse returned images that cannot be read: {}",
                            adk_core::json_error_summary(&error)
                        ),
                    )
                    .with_provider("muse")
                })?;
                let returned = result.data.len();
                Ok((result, returned))
            }))
        })
        .await?
    }

    /// The outcome of a sent request for `n` images (one when unset): the images returned
    /// are committed. When the answer is lost or cannot be read, Meta may have billed images
    /// nobody can count, so the requested count is committed and the error carries the call's
    /// receipt.
    fn settle<T>(
        &self,
        posted: media::Posted,
        n: Option<u32>,
        parse: impl FnOnce(&str) -> Result<(T, usize), AdkError>,
    ) -> (Result<T, AdkError>, MeteredUsage) {
        let error = match posted {
            media::Posted::Answer(text) => match parse(&text) {
                Ok((value, returned)) => return (Ok(value), self.usage(returned)),
                Err(error) => error,
            },
            media::Posted::Lost(error) => error,
        };
        let usage = self.usage(n.unwrap_or(1) as usize);
        let receipt = media::receipt(&self.config.model, &usage);
        (Err(media::with_receipt(error, &receipt)), usage.with_receipt(receipt))
    }

    /// The metered call for `n` images (one when unset), bounded at the catalog price.
    fn usage_call(&self, n: Option<u32>) -> UsageCall {
        let requested = UsageVector::new().with(UsageUnit::Images, u64::from(n.unwrap_or(1)));
        let call = UsageCall::new("muse", self.config.model.clone());
        match PricingCatalog::standard().unit_cost_micro_usd(
            Some("muse"),
            &self.config.model,
            &requested,
        ) {
            Some(bound) => call.with_max_cost_micro_usd(bound),
            None => call,
        }
    }

    /// The usage of `returned` images, which are the ones billed.
    fn usage(&self, returned: usize) -> MeteredUsage {
        let returned = UsageVector::new().with(UsageUnit::Images, returned as u64);
        let cost = PricingCatalog::standard().unit_cost_micro_usd(
            Some("muse"),
            &self.config.model,
            &returned,
        );
        let usage = MeteredUsage::new(returned);
        match cost {
            Some(cost) => usage.with_cost_micro_usd(cost),
            None => usage,
        }
    }

    fn base(&self) -> String {
        self.config.effective_base_url().trim_end_matches('/').to_string()
    }

    /// Sends `body`, retried only as [`never_generated`] allows: a sent request whose answer is
    /// lost may have been billed, so it is [`media::Posted::Lost`], not retried.
    async fn post_json(&self, url: &str, body: Value) -> Result<media::Posted, AdkError> {
        let client = self.client.clone();
        let api_key = self.config.api_key.clone();
        let retry_config = self.retry_config.clone();
        let url = url.to_string();
        execute_with_retry(&retry_config, never_generated, || {
            let client = client.clone();
            let url = url.clone();
            let api_key = api_key.clone();
            let body = body.clone();
            async move {
                let sent = client
                    .post(&url)
                    .header("Authorization", format!("Bearer {api_key}"))
                    .header("Content-Type", "application/json")
                    .json(&body)
                    .send()
                    .await;
                media::read_posted(sent, "images").await
            }
        })
        .await
    }
}

/// Whether a failed image request can be sent again without billing twice: only when the
/// connection never opened or Meta answered 429, since a 5xx or a lost answer can follow a
/// generation Meta completed.
fn never_generated(error: &AdkError) -> bool {
    is_retryable_model_error(error)
        && (error.code == "model.muse.request" || error.category == ErrorCategory::RateLimited)
}

/// An [`ImagesResponse`] from the text of a successful answer.
fn parse_images(text: &str) -> Result<ImagesResponse, AdkError> {
    serde_json::from_str(text).map_err(|e| {
        AdkError::model(format!(
            "Failed to parse images response: {}",
            adk_core::json_error_summary(&e)
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_bytes_decode_base64() {
        let data =
            ImageData { b64_json: Some("aGVsbG8=".to_string()), url: None, revised_prompt: None };
        assert_eq!(data.bytes().unwrap(), b"hello");
    }

    #[test]
    fn image_bytes_require_a_body() {
        let data = ImageData {
            b64_json: None,
            url: Some("https://example.com/x.png".to_string()),
            revised_prompt: None,
        };
        assert!(data.bytes().is_err());
    }
}
