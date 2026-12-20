//! The REST side of `/v1/live/sessions`: session creation and call control.

use std::time::Duration;

use serde_json::Value;

use super::events::{LiveSessionInfo, sanitize};
use super::session::LiveSessions;
use crate::error::{RealtimeError, Result};

/// The whole request, connection included, is abandoned after this long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// The largest response body read.
const RESPONSE_LIMIT: usize = 1 << 20;

/// Checks an ID that goes into a URL path: 1 to 256 letters, digits, `_` or `-`.
pub(super) fn check_resource_id(what: &str, id: &str) -> Result<()> {
    if (1..=256).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Ok(());
    }
    Err(RealtimeError::config(format!("a GPT-Live {what} is 1 to 256 letters, digits, _ or -")))
}

/// The session a creation reply names: `session.id`, as documented for WebRTC, else a
/// `session` string or a top-level `id` or `session_id`, since OpenAI documents no body for an
/// outbound call's reply. `None` when none is a valid session ID.
pub(super) fn created_session(created: &Value) -> Option<LiveSessionInfo> {
    let mut session: LiveSessionInfo =
        serde_json::from_value(created["session"].clone()).unwrap_or_default();
    if session.id.is_empty()
        && let Some(id) = ["/session", "/id", "/session_id"]
            .iter()
            .find_map(|pointer| created.pointer(pointer).and_then(Value::as_str))
    {
        session.id = id.to_string();
    }
    check_session_id(&session.id).then_some(session)
}

/// Whether `id` has the documented session ID form, `live_` and up to 128 letters, digits,
/// `_` or `-`.
fn check_session_id(id: &str) -> bool {
    id.strip_prefix("live_").is_some_and(|rest| {
        (1..=128).contains(&rest.len())
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

/// Every distinct session ID anywhere in `value`, for hanging up a session whose reply put
/// its ID where it was not expected.
pub(super) fn session_ids_in(value: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) if check_session_id(text) && !ids.contains(text) => {
                ids.push(text.clone());
            }
            Value::Array(items) => pending.extend(items),
            Value::Object(fields) => pending.extend(fields.values()),
            Value::String(_) | Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    ids
}

/// The top-level field names of a reply, sanitised, for a log that keeps its values out.
pub(super) fn field_names(value: &Value) -> Vec<String> {
    value
        .as_object()
        .map(|fields| fields.keys().take(16).map(|key| sanitize(key, 64)).collect())
        .unwrap_or_default()
}

impl LiveSessions {
    /// The sessions endpoint over HTTP: `https://` for `wss://`, `http://` for `ws://`.
    pub(super) fn rest_url(&self) -> String {
        let base = self.base_url();
        match base.split_once("://") {
            Some(("wss", rest)) => format!("https://{rest}"),
            Some(("ws", rest)) => format!("http://{rest}"),
            _ => base.to_string(),
        }
    }

    /// Posts `body` to the sessions endpoint followed by `path` and returns the JSON body of a
    /// success, `Value::Null` when it is empty. `action` names the request in errors, which
    /// never carry the provider's message.
    pub(super) async fn post_json(
        &self,
        path: &str,
        body: Option<&Value>,
        action: &str,
    ) -> Result<Value> {
        let key = self.api_key()?;
        adk_core::ensure_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|_| RealtimeError::connection("could not build the HTTP client"))?;
        let failed = |error: reqwest::Error| {
            if error.is_timeout() {
                RealtimeError::Timeout(format!("{action} on GPT-Live"))
            } else {
                RealtimeError::connection(format!("{action} on GPT-Live failed; check the network"))
            }
        };
        let mut request = client.post(format!("{}{path}", self.rest_url())).bearer_auth(key);
        if let Some(body) = body {
            request = request.json(body);
        }
        let mut response = request.send().await.map_err(failed)?;
        let status = response.status();
        let mut text = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if text.len() + chunk.len() > RESPONSE_LIMIT {
                return Err(RealtimeError::protocol(format!(
                    "the GPT-Live answer to {action} passes 1 MiB"
                )));
            }
            text.extend_from_slice(&chunk);
        }
        let json: Value = serde_json::from_slice(&text).unwrap_or(Value::Null);
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(RealtimeError::AuthError(format!(
                "GPT-Live refused {action} with HTTP {status}; check the API key's project"
            )));
        }
        if !status.is_success() {
            let code = json
                .pointer("/error/code")
                .and_then(Value::as_str)
                .map_or_else(|| status.as_u16().to_string(), |code| sanitize(code, 80));
            let cause = match status.as_u16() {
                502 => "; the transport failed",
                504 => "; the session timed out initializing",
                _ => "",
            };
            tracing::warn!(
                http.status = status.as_u16(),
                error.code = %code,
                action,
                "gpt-live request refused"
            );
            return Err(RealtimeError::ServerError {
                code,
                message: format!("GPT-Live refused {action} with HTTP {status}{cause}"),
            });
        }
        Ok(json)
    }
}
