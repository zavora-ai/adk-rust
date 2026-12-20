//! Bearer-token credentials of `AnthropicClient`: a fixed token, a token provider asked before
//! every attempt, and the environment constructor.
#![cfg(feature = "anthropic")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use adk_core::{AdkError, Content, ErrorCategory, Llm, LlmRequest};
use adk_model::anthropic::{AnthropicClient, AnthropicConfig, AnthropicTokenProvider};
use adk_model::retry::RetryConfig;
use async_trait::async_trait;
use futures::TryStreamExt;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn reply() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-5-5",
        "content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn",
        "stop_sequence": null, "usage": {"input_tokens": 3, "output_tokens": 1}
    }))
}

fn request() -> LlmRequest {
    LlmRequest::new("claude-sonnet-5-5", vec![Content::new("user").with_text("Hello")])
}

/// Hands out `token-1`, `token-2`, ... and counts the calls.
struct Counting(AtomicUsize);

#[async_trait]
impl AnthropicTokenProvider for Counting {
    async fn token(&self) -> Result<String, AdkError> {
        Ok(format!("token-{}", self.0.fetch_add(1, Ordering::SeqCst) + 1))
    }
}

#[tokio::test]
async fn a_token_provider_is_asked_before_every_attempt() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(503).set_body_json(
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}}),
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(reply())
        .mount(&server)
        .await;
    let provider = Arc::new(Counting(AtomicUsize::new(0)));
    let client = AnthropicClient::new(
        AnthropicConfig::new("unused-key", "claude-sonnet-5-5").with_base_url(server.uri()),
    )
    .unwrap()
    .with_token_provider(provider.clone())
    .with_retry_config(
        RetryConfig::default()
            .with_max_retries(1)
            .with_initial_delay(Duration::ZERO)
            .with_max_delay(Duration::ZERO),
    );

    client.generate_content(request(), false).await.unwrap().try_collect::<Vec<_>>().await.unwrap();

    let received = server.received_requests().await.unwrap();
    let authorizations: Vec<_> =
        received.iter().map(|request| request.headers["authorization"].clone()).collect();
    assert_eq!(authorizations, ["Bearer token-1", "Bearer token-2"]);
    assert!(received.iter().all(|request| !request.headers.contains_key("x-api-key")));
    assert_eq!(provider.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_token_provider_error_fails_the_request_before_sending() {
    struct Failing;

    #[async_trait]
    impl AnthropicTokenProvider for Failing {
        async fn token(&self) -> Result<String, AdkError> {
            Err(AdkError::new(
                adk_core::ErrorComponent::Auth,
                ErrorCategory::Unauthorized,
                "fixture.token_expired",
                "token refresh failed",
            ))
        }
    }

    let server = MockServer::start().await;
    let client = AnthropicClient::new(
        AnthropicConfig::new("unused-key", "claude-sonnet-5-5").with_base_url(server.uri()),
    )
    .unwrap()
    .with_token_provider(Arc::new(Failing))
    .with_retry_config(RetryConfig::disabled());

    let error = client
        .generate_content(request(), true)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap_err();
    assert_eq!(error.code, "fixture.token_expired");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_fixed_auth_token_replaces_the_api_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(reply())
        .mount(&server)
        .await;
    let client = AnthropicClient::new(
        AnthropicConfig::new("", "claude-sonnet-5-5").with_base_url(server.uri()),
    )
    .unwrap()
    .with_auth_token("oauth-token")
    .unwrap();

    client.generate_content(request(), false).await.unwrap().try_collect::<Vec<_>>().await.unwrap();

    let received = server.received_requests().await.unwrap();
    assert_eq!(received[0].headers["authorization"], "Bearer oauth-token");
    assert!(!received[0].headers.contains_key("x-api-key"));
    assert!(
        AnthropicClient::new(AnthropicConfig::new("", "claude-sonnet-5-5"))
            .unwrap()
            .with_auth_token(" ")
            .is_err()
    );
}

static ENV_LOCK: Mutex<()> = Mutex::new(());
const VARS: [&str; 3] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"];

/// Serializes environment access, applies `vars` on a clean slate, and restores on drop.
struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvGuard {
    fn new(vars: &[(&str, &str)]) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved = VARS.iter().map(|&name| (name, std::env::var(name).ok())).collect();
        for name in VARS {
            // SAFETY: serialized by ENV_LOCK; test-only.
            unsafe { std::env::remove_var(name) };
        }
        for &(name, value) in vars {
            // SAFETY: serialized by ENV_LOCK; test-only.
            unsafe { std::env::set_var(name, value) };
        }
        Self { _lock: lock, saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            match value {
                // SAFETY: serialized by ENV_LOCK; test-only.
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
    }
}

#[test]
fn from_env_prefers_the_api_key_then_the_auth_token() {
    {
        let _guard = EnvGuard::new(&[]);
        let error = AnthropicClient::from_env("claude-sonnet-5-5").err().unwrap();
        assert_eq!(error.code, "model.anthropic.missing_credentials");
        assert_eq!(error.category, ErrorCategory::InvalidInput);
    }
    {
        let _guard = EnvGuard::new(&[("ANTHROPIC_AUTH_TOKEN", "env-token")]);
        let headers = AnthropicClient::from_env("claude-sonnet-5-5")
            .unwrap()
            .inner()
            .default_headers_for_request();
        assert_eq!(headers["authorization"], "Bearer env-token");
        assert!(!headers.contains_key("x-api-key"));
    }
    {
        let _guard = EnvGuard::new(&[
            ("ANTHROPIC_API_KEY", "env-key"),
            ("ANTHROPIC_AUTH_TOKEN", "env-token"),
        ]);
        let headers = AnthropicClient::from_env("claude-sonnet-5-5")
            .unwrap()
            .inner()
            .default_headers_for_request();
        assert_eq!(headers["x-api-key"], "env-key");
        assert!(!headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn model_listing_uses_the_token_provider() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"type": "model", "id": "claude-sonnet-5-5", "display_name": "Claude Sonnet 5.5",
                      "created_at": "2026-11-01T00:00:00Z"}],
            "has_more": false, "first_id": "claude-sonnet-5-5", "last_id": "claude-sonnet-5-5"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models/claude-sonnet-5-5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "type": "model", "id": "claude-sonnet-5-5", "display_name": "Claude Sonnet 5.5",
            "created_at": "2026-11-01T00:00:00Z"
        })))
        .mount(&server)
        .await;
    let client = AnthropicClient::new(
        AnthropicConfig::new("", "claude-sonnet-5-5").with_base_url(server.uri()),
    )
    .unwrap()
    .with_token_provider(Arc::new(Counting(AtomicUsize::new(0))));

    assert_eq!(client.list_models().await.unwrap()[0].id, "claude-sonnet-5-5");
    assert_eq!(client.get_model("claude-sonnet-5-5").await.unwrap().id, "claude-sonnet-5-5");
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);
    for (index, sent) in received.iter().enumerate() {
        assert_eq!(sent.headers["authorization"], format!("Bearer token-{}", index + 1));
        assert!(sent.headers.get("x-api-key").is_none());
    }
}

/// Never answers.
struct Hung;

#[async_trait]
impl AnthropicTokenProvider for Hung {
    async fn token(&self) -> Result<String, AdkError> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_hung_token_provider_fails_within_the_request_timeout() {
    let server = MockServer::start().await;
    let mut config = AnthropicConfig::new("", "claude-sonnet-5-5").with_base_url(server.uri());
    config.request_timeout_secs = Some(1);
    let client = AnthropicClient::new(config)
        .unwrap()
        .with_token_provider(Arc::new(Hung))
        .with_retry_config(RetryConfig::disabled());

    let error = tokio::time::timeout(Duration::from_secs(10), async {
        match client.generate_content(request(), false).await {
            Ok(stream) => stream.try_collect::<Vec<_>>().await.unwrap_err(),
            Err(error) => error,
        }
    })
    .await
    .expect("the token fetch is bounded");
    assert_eq!(
        (error.code.as_str(), error.category),
        ("model.anthropic.token_timeout", ErrorCategory::Timeout)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}
