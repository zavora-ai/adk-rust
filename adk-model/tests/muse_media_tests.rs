//! Muse Image 2 and Video 2 against Meta's documented request and response shapes
//! (`/v1/images/generations`, `/v1/images/edits`, `/v1/videos`): the bodies sent, the refusals
//! before sending, metering, and a content-policy block as a policy stop.
#![cfg(feature = "muse")]

use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    EndUser, ErrorCategory, InMemorySpendLedger, ModelCallScope, SpendKey, SpendLedger,
    SpendLimits, SpendPeriod,
};
use adk_model::muse::{
    ImageOutputFormat, ImageRequest, MUSE_IMAGE_2_MODEL, MuseConfig, MuseImagesClient,
    MuseMediaReference, MuseVideosClient, VideoDuration, VideoModeration, VideoRatio, VideoRequest,
    VideoStatus,
};
use adk_model::retry::RetryConfig;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ledger() -> Arc<InMemorySpendLedger> {
    ledger_of(10_000_000)
}

fn ledger_of(limit: u64) -> Arc<InMemorySpendLedger> {
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, limit)))
}

async fn muse_spent(ledger: &InMemorySpendLedger) -> u64 {
    ledger.spent(&SpendKey::org("studio").with_vendor("muse"), SpendPeriod::Day).await.unwrap()
}

async fn answering(server: &MockServer, verb: &str, at: &str, response: ResponseTemplate) {
    Mock::given(method(verb)).and(path(at)).respond_with(response).mount(server).await;
}

async fn sent_body(server: &MockServer) -> Value {
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    serde_json::from_slice(&requests[0].body).unwrap()
}

fn images(server: &MockServer) -> MuseImagesClient {
    MuseImagesClient::new(
        MuseConfig::new("test-key", MUSE_IMAGE_2_MODEL).with_base_url(server.uri()),
    )
    .unwrap()
}

fn videos(server: &MockServer) -> MuseVideosClient {
    MuseVideosClient::new(MuseConfig::new("test-key", "").with_base_url(server.uri()))
        .unwrap()
        .with_retry_config(RetryConfig::disabled())
        .with_poll_interval(Duration::from_millis(5))
}

fn user() -> EndUser {
    EndUser::hashed(b"salt", "user-42")
}

/// The documented Image 2 result: base64 images with the format and size served.
fn image_result(count: usize) -> ResponseTemplate {
    let data: Vec<_> = (0..count).map(|_| json!({"b64_json": "aGVsbG8="})).collect();
    ResponseTemplate::new(200).set_body_json(json!({
        "created": 1_765_800_000, "data": data, "output_format": "png", "size": "1536x1024",
    }))
}

#[tokio::test]
async fn an_image_2_generation_sends_its_fields_and_reads_the_result() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/images/generations", image_result(2)).await;
    let ledger = ledger();
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
    let request = ImageRequest::new("a red barn at dawn")
        .with_n(2)
        .with_size(1536, 1024)
        .with_output_format(ImageOutputFormat::Png)
        .with_end_user(user());
    let result = scope.within(images(&server).generate_image(request)).await.unwrap();

    assert_eq!(
        sent_body(&server).await,
        json!({"model": "muse-image-2.0", "prompt": "a red barn at dawn", "n": 2,
               "size": "1536x1024", "output_format": "png", "safety_identifier": user().id})
    );
    assert_eq!(
        (result.data.len(), result.output_format.as_deref(), result.size.as_deref()),
        (2, Some("png"), Some("1536x1024"))
    );
    assert_eq!(result.data[0].bytes().unwrap(), b"hello");
    // $0.01 for each image returned.
    assert_eq!(muse_spent(&ledger).await, 20_000);
}

#[tokio::test]
async fn an_image_2_edit_sends_its_inputs_as_json_images() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/images/edits", image_result(1)).await;
    let request = ImageRequest::new("Put the cat from @Image1 on the sofa from @Image2")
        .with_image(MuseMediaReference::file_id("file-cat"))
        .with_image(MuseMediaReference::url("https://example.com/sofa.png"))
        .with_auto_size();
    images(&server).edit_images(request).await.unwrap();

    assert_eq!(
        sent_body(&server).await,
        json!({"model": "muse-image-2.0",
               "prompt": "Put the cat from @Image1 on the sofa from @Image2",
               "images": [{"file_id": "file-cat"}, {"image_url": "https://example.com/sofa.png"}],
               "size": "auto"})
    );
}

#[tokio::test]
async fn image_2_requests_outside_the_documented_limits_are_refused_before_sending() {
    let server = MockServer::start().await;
    let client = images(&server);
    let prompt = || ImageRequest::new("a red barn");
    let eleven = (0..11).fold(prompt(), |request, index| {
        request.with_image(MuseMediaReference::file_id(format!("file-{index}")))
    });
    for (generation, request, code) in [
        (true, prompt().with_n(11), "model.muse.invalid_image_request"),
        (true, prompt().with_n(0), "model.muse.invalid_image_request"),
        // 256 x 256 is 65,536 pixels, under the 262,144 minimum.
        (true, prompt().with_size(256, 256), "model.muse.invalid_image_size"),
        // 4096 x 512 is 8:1, outside 1:4 to 4:1.
        (true, prompt().with_size(4096, 512), "model.muse.invalid_image_size"),
        (true, prompt().with_size(4096, 4096), "model.muse.invalid_image_size"),
        (
            true,
            prompt().with_end_user(EndUser::opaque("x".repeat(65))),
            "model.muse.invalid_safety_identifier",
        ),
        (
            true,
            prompt().with_image(MuseMediaReference::file_id("file-cat")),
            "model.muse.invalid_image_request",
        ),
        (false, prompt(), "model.muse.invalid_image_request"),
        (false, eleven, "model.muse.invalid_image_request"),
        (
            false,
            prompt().with_image(MuseMediaReference::video_id("video_1")),
            "model.muse.invalid_image_request",
        ),
    ] {
        let result = if generation {
            client.generate_image(request).await
        } else {
            client.edit_images(request).await
        };
        let error = result.expect_err("the request is refused");
        assert_eq!((error.category, error.code), (ErrorCategory::InvalidInput, code));
    }
    assert!(server.received_requests().await.unwrap().is_empty(), "nothing is sent");
}

#[tokio::test]
async fn an_unreadable_image_answer_commits_the_requested_images_and_carries_the_receipt() {
    let server = MockServer::start().await;
    answering(
        &server,
        "POST",
        "/images/generations",
        ResponseTemplate::new(200).set_body_string("{"),
    )
    .await;
    let ledger = ledger();
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
    let error = scope
        .within(images(&server).generate_image(ImageRequest::new("a red barn").with_n(3)))
        .await
        .unwrap_err();
    assert_eq!(error.code, "model.muse.unreadable_response");
    let receipt = &error.details.metadata["receipts"][0];
    assert_eq!(
        (&receipt["requestedModel"], &receipt["costMicroUsd"]),
        (&json!("muse-image-2.0"), &json!(30_000))
    );
    assert_eq!(muse_spent(&ledger).await, 30_000);
}

/// A video object in the documented shape.
fn video(id: &str, status: &str, error: Option<Value>) -> ResponseTemplate {
    let mut body =
        json!({"id": id, "object": "video", "model": "muse-video-2.0", "status": status});
    if let Some(error) = error {
        body["error"] = error;
    }
    ResponseTemplate::new(200).set_body_json(body)
}

#[tokio::test]
async fn a_video_is_created_with_its_documented_body_and_metered_on_its_duration() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/videos", video("video_1", "queued", None)).await;
    let ledger = ledger();
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
    let request = VideoRequest::new("@Image1 walks along the beach with @Video1 and @Audio1")
        .with_reference_image(MuseMediaReference::file_id("file-person"))
        .with_reference_video(MuseMediaReference::video_id("video_0"))
        .with_reference_audio(MuseMediaReference::url("https://example.com/waves.mp3"))
        .with_duration(VideoDuration::Seconds(8))
        .with_ratio(VideoRatio::Portrait9x16)
        .with_moderation(VideoModeration::Auto)
        .with_end_user(user());
    let created = scope.within(videos(&server).create(request)).await.unwrap();

    assert_eq!(
        sent_body(&server).await,
        json!({"model": "muse-video-2.0",
               "prompt": "@Image1 walks along the beach with @Video1 and @Audio1",
               "reference_images": [{"file_id": "file-person"}],
               "reference_videos": [{"video_id": "video_0"}],
               "reference_audios": [{"audio_url": "https://example.com/waves.mp3"}],
               "duration": 8, "ratio": "9:16", "moderation": "auto",
               "safety_identifier": user().id})
    );
    assert_eq!((created.id.as_str(), created.status), ("video_1", VideoStatus::Queued));
    assert_eq!(created.extra["model"], "muse-video-2.0");
    // Eight seconds generated and 30 for the generated reference video, at $0.08 per second.
    assert_eq!(muse_spent(&ledger).await, 3_040_000);
}

#[tokio::test]
async fn five_thirty_second_reference_videos_hold_the_full_amount() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/videos", video("video_9", "queued", None)).await;
    let generated = || {
        (0..5)
            .fold(VideoRequest::new("@Video1 to @Video5 cut together"), |request, index| {
                request.with_reference_video(MuseMediaReference::video_id(format!("video_{index}")))
            })
            .with_duration(VideoDuration::Seconds(8))
    };
    let declared = || {
        (0..5)
            .fold(VideoRequest::new("@Video1 to @Video5 cut together"), |request, index| {
                request.with_reference_video(MuseMediaReference::url(format!(
                    "https://example.com/clip-{index}.mp4"
                )))
            })
            .with_reference_video_seconds(150)
            .with_duration(VideoDuration::Seconds(8))
    };
    for request in [generated, declared] {
        // 158 seconds at $0.08 is $12.64, past the $10 cap: refused before sending.
        let capped = ModelCallScope::new().with_spend_ledger(ledger(), "studio");
        let error = capped.within(videos(&server).create(request())).await.unwrap_err();
        assert_eq!(error.code, "spend.limit_exceeded");
        assert!(server.received_requests().await.unwrap().is_empty(), "nothing is sent");

        let roomy = ledger_of(20_000_000);
        let scope = ModelCallScope::new().with_spend_ledger(roomy.clone(), "studio");
        scope.within(videos(&server).create(request())).await.unwrap();
        assert_eq!(muse_spent(&roomy).await, 12_640_000);
        server.reset().await;
        answering(&server, "POST", "/videos", video("video_9", "queued", None)).await;
    }
}

#[tokio::test]
async fn a_reference_video_of_undeclared_length_is_refused_under_a_cost_cap() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/videos", video("video_10", "queued", None)).await;
    let request = || {
        VideoRequest::new("@Video1 in watercolour")
            .with_reference_video(MuseMediaReference::file_id("file-clip"))
            .with_duration(VideoDuration::Seconds(8))
    };
    let capped = ModelCallScope::new().with_spend_ledger(ledger_of(u64::MAX / 4), "studio");
    let error = capped.within(videos(&server).create(request())).await.unwrap_err();
    assert_eq!(error.code, "spend.limit_exceeded");
    assert!(server.received_requests().await.unwrap().is_empty(), "nothing is sent");
    // With no cap the request is sent.
    videos(&server).create(request()).await.unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// A server that answers each request with `reply`, raw, and closes the connection; the
/// handle returns how many requests it read.
async fn answering_raw(reply: &'static str) -> (String, tokio::task::JoinHandle<usize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let mut served = 0;
        while let Ok(Ok((mut socket, _))) =
            tokio::time::timeout(Duration::from_millis(500), listener.accept()).await
        {
            let mut request = Vec::new();
            let mut buffer = [0u8; 8192];
            loop {
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                request.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    body.len() >= length
                });
                if read == 0 || complete {
                    break;
                }
            }
            served += 1;
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
        served
    });
    (url, handle)
}

/// A 200 whose body is cut off after one byte.
const CUT_OFF: &str =
    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 400\r\n\r\n{";

#[tokio::test]
async fn a_sent_video_whose_answer_is_lost_commits_the_hold_with_its_receipt() {
    for reply in [CUT_OFF, ""] {
        let (url, served) = answering_raw(reply).await;
        let client =
            MuseVideosClient::new(MuseConfig::new("test-key", "").with_base_url(url)).unwrap();
        let ledger = ledger();
        let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
        let request = VideoRequest::new("a paper boat").with_duration(VideoDuration::Seconds(8));
        let error = scope.within(client.create(request)).await.unwrap_err();

        assert_eq!(error.code, "model.muse.request");
        assert!(!error.is_retryable(), "{error}");
        let receipt = &error.details.metadata["receipts"][0];
        assert_eq!(
            (&receipt["requestedModel"], &receipt["costMicroUsd"]),
            (&json!("muse-video-2.0"), &json!(640_000))
        );
        assert_eq!(muse_spent(&ledger).await, 640_000);
        assert_eq!(served.await.unwrap(), 1, "the creation is sent once");
    }
}

#[tokio::test]
async fn a_sent_image_generation_whose_answer_is_lost_is_committed_and_not_retried() {
    for reply in [CUT_OFF, ""] {
        let (url, served) = answering_raw(reply).await;
        let client = MuseImagesClient::new(
            MuseConfig::new("test-key", MUSE_IMAGE_2_MODEL).with_base_url(url),
        )
        .unwrap();
        let ledger = ledger();
        let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
        let error = scope
            .within(client.generate_image(ImageRequest::new("a red barn").with_n(2)))
            .await
            .unwrap_err();

        assert_eq!(error.code, "model.muse.request");
        assert!(!error.is_retryable(), "{error}");
        assert_eq!(error.details.metadata["receipts"][0]["costMicroUsd"], json!(20_000));
        assert_eq!(muse_spent(&ledger).await, 20_000);
        assert_eq!(served.await.unwrap(), 1, "the generation is sent once");
    }
}

#[tokio::test]
async fn an_image_generation_answered_5xx_is_not_sent_again() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/images/generations", ResponseTemplate::new(503)).await;
    let ledger = ledger();
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
    let error = scope
        .within(images(&server).generate_image(ImageRequest::new("a red barn")))
        .await
        .unwrap_err();
    assert_eq!((error.code, error.category), ("model.muse.api_error", ErrorCategory::Unavailable));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(muse_spent(&ledger).await, 0);
}

#[tokio::test]
async fn generate_polls_until_the_video_completes_and_content_downloads_it() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/videos", video("video_1", "queued", None)).await;
    Mock::given(method("GET"))
        .and(path("/videos/video_1"))
        .respond_with(video("video_1", "in_progress", None))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    answering(&server, "GET", "/videos/video_1", video("video_1", "completed", None)).await;
    answering(
        &server,
        "GET",
        "/videos/video_1/content",
        ResponseTemplate::new(200).set_body_bytes(b"\x00\x00\x00\x18ftypmp42".to_vec()),
    )
    .await;
    let client = videos(&server);
    let done =
        client.generate(VideoRequest::new("a paper boat"), Duration::from_secs(5)).await.unwrap();
    assert_eq!(done.status, VideoStatus::Completed);
    assert_eq!(client.content(&done.id).await.unwrap(), b"\x00\x00\x00\x18ftypmp42");
    // One create, three polls and one download.
    assert_eq!(server.received_requests().await.unwrap().len(), 5);
}

#[tokio::test]
async fn a_blocked_video_is_a_policy_stop_carrying_the_creation_receipt() {
    let server = MockServer::start().await;
    answering(&server, "POST", "/videos", video("video_2", "queued", None)).await;
    let blocked = json!({"code": "content_blocked", "message": "The request was blocked.",
        "retryable": false,
        "block_reasons": [{"rule": "public_figure", "content_type": "prompt"}]});
    answering(&server, "GET", "/videos/video_2", video("video_2", "failed", Some(blocked))).await;
    let request = VideoRequest::new("a famous person").with_duration(VideoDuration::Auto);
    let error =
        videos(&server).generate(request, Duration::from_secs(5)).await.expect_err("blocked");

    assert!(error.is_policy_stop());
    assert!(!error.is_retryable());
    assert_eq!(error.category, ErrorCategory::Forbidden);
    assert_eq!(error.details.metadata["policy"], "public_figure");
    assert_eq!(
        error.details.metadata["blockReasons"],
        json!([{"rule": "public_figure", "content_type": "prompt"}])
    );
    let receipt = &error.details.metadata["receipts"][0];
    // `auto` holds and bills 30 seconds.
    assert_eq!(
        (&receipt["requestId"], &receipt["costMicroUsd"]),
        (&json!("video_2"), &json!(2_400_000))
    );
    // The blocked request was not sent again.
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_retryable_failure_is_retryable_and_an_other_failure_is_not() {
    for (retryable, category) in
        [(true, ErrorCategory::Unavailable), (false, ErrorCategory::Internal)]
    {
        let server = MockServer::start().await;
        let failure = json!({"code": "generation_failed", "message": "try again",
            "retryable": retryable, "block_reasons": []});
        answering(&server, "GET", "/videos/video_3", video("video_3", "failed", Some(failure)))
            .await;
        let error = videos(&server).wait("video_3", Duration::from_secs(5)).await.unwrap_err();
        assert_eq!(
            (error.code, error.category, error.is_retryable(), error.is_policy_stop()),
            ("model.muse.video_failed", category, retryable, false)
        );
        assert_eq!(error.details.metadata["videoErrorCode"], "generation_failed");
    }
}

#[tokio::test]
async fn video_requests_outside_the_documented_limits_are_refused_before_sending() {
    let server = MockServer::start().await;
    let client = videos(&server);
    let prompt = || VideoRequest::new("a paper boat");
    let images = (0..21).fold(prompt(), |request, index| {
        request.with_reference_image(MuseMediaReference::file_id(format!("file-{index}")))
    });
    for (request, code) in [
        (prompt().with_duration(VideoDuration::Seconds(3)), "model.muse.invalid_video_request"),
        (prompt().with_duration(VideoDuration::Seconds(31)), "model.muse.invalid_video_request"),
        (VideoRequest::new("x".repeat(32_001)), "model.muse.invalid_video_request"),
        (images, "model.muse.invalid_video_request"),
        (
            prompt().with_reference_audio(MuseMediaReference::video_id("video_0")),
            "model.muse.invalid_video_request",
        ),
        (prompt().with_end_user(EndUser::opaque("")), "model.muse.invalid_safety_identifier"),
    ] {
        let error = client.create(request).await.expect_err("the request is refused");
        assert_eq!((error.category, error.code), (ErrorCategory::InvalidInput, code));
    }
    let error = client.get("../files").await.unwrap_err();
    assert_eq!(error.code, "model.muse.invalid_video_id");
    assert!(server.received_requests().await.unwrap().is_empty(), "nothing is sent");
}

#[tokio::test]
async fn waiting_past_the_timeout_fails_as_a_timeout() {
    let server = MockServer::start().await;
    answering(&server, "GET", "/videos/video_4", video("video_4", "in_progress", None)).await;
    let error = videos(&server)
        .with_poll_interval(Duration::from_millis(50))
        .wait("video_4", Duration::from_millis(120))
        .await
        .unwrap_err();
    assert_eq!(
        (error.code, error.category),
        ("model.muse.video_wait_timeout", ErrorCategory::Timeout)
    );
}
