use adk_anthropic::{Anthropic, Error, KnownModel, MessageCreateParams};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

async fn endpoint(status: u16, retry_after: &str) -> String {
    endpoint_with_count(status, retry_after).await.0
}

async fn endpoint_with_count(status: u16, retry_after: &str) -> (String, Arc<AtomicUsize>) {
    let headers = format!("Retry-After: {retry_after}\r\nRequest-Id: request-fixture\r\n");
    let body = r#"{"error":{"type":"api_error","message":"Fixture failure"}}"#;
    endpoint_responding(status, headers, body).await
}

/// Answers every request with `status`, the extra header lines `headers` (each ending in
/// CRLF) and the JSON `body`.
async fn endpoint_responding(
    status: u16,
    headers: String,
    body: &'static str,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = requests.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            observed.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0; 8192];
            let mut received = Vec::new();
            loop {
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                received.extend_from_slice(&buffer[..count]);
                if let Some(end) = received.windows(4).position(|part| part == b"\r\n\r\n") {
                    let length = String::from_utf8_lossy(&received[..end])
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    if received.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let response = format!(
                "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nContent-Type: application/json\r\n{headers}Connection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (format!("http://{address}"), requests)
}

#[tokio::test]
async fn preserves_specialized_errors_and_statuses() {
    for status in [400, 401, 403, 404, 408, 429, 500, 502, 503, 504, 529, 599] {
        let client = Anthropic::new_with_base_url("fixture-key", endpoint(status, "17").await)
            .unwrap()
            .with_max_retries(0);
        let error = client
            .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
            .await
            .unwrap_err();
        assert_eq!(error.status_code(), Some(status));
        match status {
            400 => assert!(matches!(error, Error::BadRequest { .. })),
            401 => assert!(error.is_authentication()),
            403 => assert!(error.is_permission()),
            404 => assert!(error.is_not_found()),
            408 => assert!(error.is_timeout()),
            429 | 529 => assert!(error.is_rate_limit()),
            500 => assert!(matches!(error, Error::InternalServer { .. })),
            502..=504 => assert!(matches!(error, Error::ServiceUnavailable { .. })),
            _ => assert!(matches!(error, Error::Api { .. })),
        }
        if matches!(status, 429 | 500..=599) {
            assert_eq!(error.retry_after(), Some(17));
        }
        if matches!(status, 500 | 599) {
            assert_eq!(error.request_id(), Some("request-fixture"));
        }
    }
}

/// What a caller learns from an error's predicates without matching its variant.
fn predicates(error: &Error) -> [bool; 8] {
    [
        error.is_bad_request(),
        error.is_authentication(),
        error.is_permission(),
        error.is_not_found(),
        error.is_timeout(),
        error.is_rate_limit(),
        error.is_server_error(),
        error.is_retryable(),
    ]
}

#[tokio::test]
async fn detailed_errors_keep_the_type_and_request_id_for_every_status() {
    for status in [400, 401, 403, 404, 408, 409, 413, 429, 500, 502, 503, 504, 529, 599] {
        let url = endpoint(status, "17").await;
        let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(0);
        let params = MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46);
        let default = client.send(params.clone()).await.unwrap_err();
        let detailed = client.with_detailed_errors(true).send(params).await.unwrap_err();

        let Error::Api { status_code, error_type, message, request_id, retry_after } = &detailed
        else {
            panic!("status {status} is not Error::Api: {detailed:?}");
        };
        assert_eq!(
            (
                *status_code,
                error_type.as_deref(),
                message.as_str(),
                request_id.as_deref(),
                *retry_after
            ),
            (status, Some("api_error"), "Fixture failure", Some("request-fixture"), Some(17)),
        );
        assert_eq!(detailed.request_id(), Some("request-fixture"));
        assert_eq!(detailed.status_code(), default.status_code(), "status {status}");
        assert_eq!(predicates(&detailed), predicates(&default), "status {status}");
    }
}

#[tokio::test]
async fn detailed_errors_read_the_request_id_from_the_body_without_the_header() {
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Bad model"},"request_id":"req_body"}"#;
    let (url, _) = endpoint_responding(400, String::new(), body).await;
    let client = Anthropic::new_with_base_url("fixture-key", url)
        .unwrap()
        .with_max_retries(0)
        .with_detailed_errors(true);
    let error = client
        .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
        .await
        .unwrap_err();

    assert_eq!(error.request_id(), Some("req_body"));
    assert_eq!(error.to_string(), "invalid_request_error: Bad model (Request ID: req_body)");
    assert!(error.is_bad_request());
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn parses_http_date_delays() {
    let date =
        httpdate::fmt_http_date(std::time::SystemTime::now() + std::time::Duration::from_secs(90));
    for header in [date.as_str(), "Wed, 21 Oct 2015 07:28:00 GMT", "invalid"] {
        let client = Anthropic::new_with_base_url("fixture-key", endpoint(503, header).await)
            .unwrap()
            .with_max_retries(0);
        let error = client
            .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
            .await
            .unwrap_err();
        if header == date {
            assert!((1..=90).contains(&error.retry_after().unwrap()));
        } else if header == "invalid" {
            assert_eq!(error.retry_after(), None);
        } else {
            assert_eq!(error.retry_after(), Some(0));
        }
    }
}

#[tokio::test]
async fn rejects_invalid_delay_numbers() {
    for header in ["+2", "-2", "1.5", "18446744073709552", "18446744073709551616"] {
        let client = Anthropic::new_with_base_url("fixture-key", endpoint(429, header).await)
            .unwrap()
            .with_max_retries(0);
        let error = client
            .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
            .await
            .unwrap_err();
        assert!(error.is_rate_limit());
        assert!(error.is_retryable());
        assert_eq!(error.status_code(), Some(429));
        assert_eq!(error.retry_after(), None, "{header}");
    }
    for (header, seconds) in [("0", 0), ("61", 61), ("18446744073709551", u64::MAX / 1000)] {
        let client = Anthropic::new_with_base_url("fixture-key", endpoint(529, header).await)
            .unwrap()
            .with_max_retries(0);
        let error = client
            .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
            .await
            .unwrap_err();
        assert!(error.is_rate_limit());
        assert!(error.is_retryable());
        assert_eq!(error.status_code(), Some(529));
        assert_eq!(error.retry_after(), Some(seconds));
        let delay = std::time::Duration::from_secs(seconds);
        assert!(u64::try_from(delay.as_millis()).is_ok());
    }
}

#[tokio::test]
async fn returns_long_delays_without_retrying() {
    let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(86_400));
    for status in [429, 500, 503] {
        for header in ["61", date.as_str()] {
            let (url, requests) = endpoint_with_count(status, header).await;
            let client = Anthropic::new_with_base_url("fixture-key", url).unwrap();
            let error = tokio::time::timeout(
                Duration::from_secs(2),
                client.send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46)),
            )
            .await
            .expect("a long server delay must return without sleeping")
            .unwrap_err();
            assert_eq!(requests.load(Ordering::SeqCst), 1);
            assert_eq!(error.status_code(), Some(status));
            assert!(error.is_retryable());
            assert!(error.to_string().contains("Fixture failure"));
            if header == "61" {
                assert_eq!(error.retry_after(), Some(61));
            } else {
                assert!((86_300..=86_400).contains(&error.retry_after().unwrap()));
            }
            if status == 500 {
                assert_eq!(error.request_id(), Some("request-fixture"));
            }
        }
    }
}

const FIXTURE_FAILURE: &str = r#"{"error":{"type":"api_error","message":"Fixture failure"}}"#;

#[tokio::test]
async fn x_should_retry_stops_a_retry_and_never_retries_a_client_error() {
    // `false` stops a status that is otherwise retried.
    let (url, requests) =
        endpoint_responding(503, "X-Should-Retry: false\r\n".to_string(), FIXTURE_FAILURE).await;
    let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(2);
    let error = client
        .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
        .await
        .unwrap_err();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(error.status_code(), Some(503));

    // `true` never retries a 4xx the status does not retry.
    let (url, requests) =
        endpoint_responding(400, "X-Should-Retry: true\r\n".to_string(), FIXTURE_FAILURE).await;
    let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(2);
    let error = client
        .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
        .await
        .unwrap_err();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(error.status_code(), Some(400));

    // `true` retries a server error.
    let (url, requests) =
        endpoint_responding(500, "X-Should-Retry: true\r\n".to_string(), FIXTURE_FAILURE).await;
    let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(2);
    client
        .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
        .await
        .unwrap_err();
    assert_eq!(requests.load(Ordering::SeqCst), 3);

    // Any other value leaves the decision to the status.
    let (url, requests) =
        endpoint_responding(400, "X-Should-Retry: maybe\r\n".to_string(), FIXTURE_FAILURE).await;
    let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(2);
    client
        .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
        .await
        .unwrap_err();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_multipart_upload_is_sent_once_even_when_the_server_asks_for_a_retry() {
    let (url, requests) =
        endpoint_responding(503, "X-Should-Retry: true\r\n".to_string(), FIXTURE_FAILURE).await;
    let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(2);
    let error = client
        .upload_file_with_expiry(b"hello".to_vec(), "text/plain", "hello.txt", None)
        .await
        .unwrap_err();
    assert_eq!(error.status_code(), Some(503));
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    let (url, requests) =
        endpoint_responding(503, "X-Should-Retry: true\r\n".to_string(), FIXTURE_FAILURE).await;
    let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(2);
    client
        .create_skill_files(
            vec![adk_anthropic::SkillFile::new("writer/SKILL.md", "---\nname: writer\n---\n")],
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_retry_after_cap_is_configurable() {
    // Under the default 60-second cap a one-second delay is waited for and retried.
    let (url, requests) = endpoint_with_count(503, "1").await;
    let client = Anthropic::new_with_base_url("fixture-key", url).unwrap().with_max_retries(1);
    client
        .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
        .await
        .unwrap_err();
    assert_eq!(requests.load(Ordering::SeqCst), 2);

    // A lower cap returns the error at once, with the delay.
    let (url, requests) = endpoint_with_count(503, "1").await;
    let client = Anthropic::new_with_base_url("fixture-key", url)
        .unwrap()
        .with_max_retries(1)
        .with_max_retry_after(Duration::ZERO);
    let error = client
        .send(MessageCreateParams::simple("Hello", KnownModel::ClaudeSonnet46))
        .await
        .unwrap_err();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(error.retry_after(), Some(1));
}
