//! The HTTP API (`docs/api.md`), mounted under `/api/demos/zarvis`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use futures::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};

use crate::AppState;
use crate::events::Event;
use crate::model::*;

pub const API_BASE: &str = "/api/demos/zarvis";
const SESSION_COOKIE: &str = "zarvis_session";
const MAINTAINER_COOKIE: &str = "zarvis_maintainer";

type Shared = Arc<AppState>;

pub struct ApiError(StatusCode, Value);

impl ApiError {
    fn new(status: StatusCode, code: &str, message: impl Into<String>) -> Self {
        Self(status, json!({ "error": code, "message": message.into() }))
    }
    fn account() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "account_required", "Create a free account to talk with Zarvis.")
    }
    fn maintainer() -> Self {
        Self::new(StatusCode::FORBIDDEN, "maintainer_only", "Only the maintainer can do this.")
    }
    fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        tracing::error!(error = %err, "request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Something went wrong on Zarvis's side.")
    }
}

type ApiResult<T> = Result<T, ApiError>;

/// The routes alone, for a host that nests them under its own `/api/demos/zarvis`.
pub fn api_router(state: Shared) -> Router {
    Router::new()
        .route("/state", get(get_state))
        .route("/events", get(events))
        .route("/account", post(create_account).patch(update_account))
        .route("/logout", post(logout))
        .route("/ask", post(ask).layer(DefaultBodyLimit::max(6 * 1024 * 1024)))
        .route("/voice/session", post(voice_session))
        .route("/voice/transcript", post(voice_transcript))
        .route("/project", get(project))
        .route("/sprints", get(sprints))
        .route("/sprints/{n}", get(sprint))
        .route("/submissions", get(submissions).post(submit))
        .route("/submissions/mine", get(my_submissions))
        .route("/history", get(history))
        .route("/history/{id}", delete(delete_history))
        .route("/feed", get(feed))
        .route("/maintainer/login", post(maintainer_login))
        .route("/maintainer/queue", get(maintainer_queue))
        .route("/maintainer/submissions/{id}", post(maintainer_decide))
        .route("/maintainer/publish/{id}", post(maintainer_publish))
        .route("/maintainer/mission", post(maintainer_mission))
        .route("/maintainer/credits", post(maintainer_credits))
        .with_state(state)
}

/// The standalone site: the page at `/` and the API under [`API_BASE`].
pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/gesture-classifier.js", get(gesture_classifier))
        .route("/gesture-detect.js", get(gesture_detect))
        .nest(API_BASE, api_router(state))
}

async fn page() -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-cache"), (header::REFERRER_POLICY, "strict-origin-when-cross-origin")],
        Html(include_str!("../static/index.html")),
    )
}

async fn gesture_classifier() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("../static/gesture-classifier.js"))
}

async fn gesture_detect() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("../static/gesture-detect.js"))
}

// ---- identity -----------------------------------------------------------------------------------------------

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(
        |pair| {
            let (k, v) = pair.trim().split_once('=')?;
            (k == name).then(|| v.to_string())
        },
    )
}

fn set_cookie(state: &AppState, name: &str, value: &str, max_age_days: i64) -> HeaderValue {
    let secure = if state.cfg.secure_cookies { "; Secure" } else { "" };
    let value = format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        max_age_days * 24 * 3600
    );
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub async fn visitor(state: &AppState, headers: &HeaderMap) -> ApiResult<Option<Account>> {
    match cookie(headers, SESSION_COOKIE) {
        Some(token) => Ok(state.store.account_by_token(&token).await?),
        None => Ok(None),
    }
}

async fn require_visitor(state: &AppState, headers: &HeaderMap) -> ApiResult<Account> {
    visitor(state, headers).await?.ok_or_else(ApiError::account)
}

fn is_maintainer(state: &AppState, headers: &HeaderMap) -> bool {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    let presented = bearer.or_else(|| cookie(headers, MAINTAINER_COOKIE));
    presented.is_some_and(|t| constant_time_eq(t.as_bytes(), state.cfg.maintainer_token.as_bytes()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().to_string())
        .or_else(|| peer.map(|p| p.ip().to_string()))
        .unwrap_or_else(|| "unknown".into())
}

/// A fixed-window limiter per key, in memory: sign-ups per address and turns per account.
#[derive(Default)]
pub struct Limiter {
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl Limiter {
    pub async fn allow(&self, key: &str, max: u32, window: Duration) -> bool {
        let mut map = self.windows.lock().await;
        let now = Instant::now();
        let entry = map.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) > window {
            *entry = (now, 0);
        }
        entry.1 += 1;
        entry.1 <= max
    }
}

// ---- state and events ---------------------------------------------------------------------------------------

async fn get_state(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let account = visitor(&state, &headers).await?;
    let project = state.store.project().await?.map(|p| json!({ "title": p.title, "summary": p.summary }));
    Ok(Json(json!({
        "account": account,
        "maintainer": is_maintainer(&state, &headers),
        "mission": state.mission_status().await?,
        "mind": state.hub.mind().await,
        "project": project,
        "sprints": state.store.sprints().await?,
        "models": { "deep": state.cfg.deep_model, "voice": state.cfg.voice_model, "team": state.cfg.team_model },
        "voiceAvailable": state.cfg.openai_key.is_some(),
        "limits": state.limits(),
    })))
}

fn sse_event(e: &Event) -> SseEvent {
    SseEvent::default().event(e.name).data(e.data.to_string())
}

async fn events(State(state): State<Shared>) -> ApiResult<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>> {
    let first = vec![
        Event::new("mind", state.hub.mind().await),
        Event::new("mission", state.mission_status().await?),
    ];
    let live = BroadcastStream::new(state.hub.subscribe()).filter_map(|e| async move { e.ok() });
    let stream = futures::stream::iter(first).chain(live).map(|e| Ok(sse_event(&e)));
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

// ---- accounts -----------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewAccount {
    name: String,
    email: String,
    modes: Modes,
    #[serde(default)]
    recording_ack: bool,
}

async fn create_account(
    State(state): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<NewAccount>,
) -> ApiResult<Response> {
    let name = req.name.trim();
    let email = req.email.trim().to_lowercase();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(ApiError::bad("Give a name of up to 60 characters."));
    }
    if !email.contains('@') || email.len() > 120 || email.contains(char::is_whitespace) {
        return Err(ApiError::bad("Give a valid email address."));
    }
    if !req.modes.any() {
        return Err(ApiError::bad("Choose at least one way to talk with Zarvis: text, voice or visual."));
    }
    if req.modes.voice && !req.recording_ack {
        return Err(ApiError::bad("Voice is recorded and subtitled; accept the recording notice to use it."));
    }
    let ip = client_ip(&headers, Some(peer));
    if !state.limiter.allow(&format!("signup:{ip}"), 5, Duration::from_secs(3600)).await {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Too many sign-ups from here."));
    }
    let Some(account) =
        state.store.create_account(name, &email, req.modes, req.recording_ack, state.cfg.signup_credits).await?
    else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "account_exists",
            "That email already has a Zarvis account in another browser.",
        ));
    };
    let token = state.store.new_login(&account.id).await?;
    state.store.add_feed("visitor", &format!("{} joined", account.name), None, None).await?;
    let mut res = Json(&account).into_response();
    res.headers_mut().insert(header::SET_COOKIE, set_cookie(&state, SESSION_COOKIE, &token, 90));
    Ok(res)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountPatch {
    modes: Option<Modes>,
    recording_ack: Option<bool>,
}

async fn update_account(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AccountPatch>,
) -> ApiResult<Json<Account>> {
    let account = require_visitor(&state, &headers).await?;
    if let Some(modes) = req.modes {
        if !modes.any() {
            return Err(ApiError::bad("Keep at least one way to talk with Zarvis."));
        }
        let ack = req.recording_ack.unwrap_or(account.recording_ack);
        if modes.voice && !ack {
            return Err(ApiError::bad("Voice is recorded and subtitled; accept the recording notice to use it."));
        }
    }
    state.store.update_account(&account.id, req.modes, req.recording_ack).await?;
    let account = state.store.account(&account.id).await?.ok_or_else(ApiError::account)?;
    Ok(Json(account))
}

async fn logout(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = cookie(&headers, SESSION_COOKIE) {
        state.store.end_login(&token).await?;
    }
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(header::SET_COOKIE, set_cookie(&state, SESSION_COOKIE, "", 0));
    Ok(res)
}

// ---- conversation -------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskRequest {
    pub text: String,
    pub conversation_id: Option<String>,
    pub image: Option<String>,
    #[serde(default = "default_channel")]
    pub channel: String,
}

fn default_channel() -> String {
    "text".into()
}

async fn ask(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AskRequest>,
) -> ApiResult<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>> {
    let account = require_visitor(&state, &headers).await?;
    let text = req.text.trim();
    if text.is_empty() && req.image.is_none() {
        return Err(ApiError::bad("Say or type something first."));
    }
    if text.chars().count() > 6000 {
        return Err(ApiError::bad("That message is too long; keep it under 6,000 characters."));
    }
    if req.image.is_some() && !account.modes.visual {
        return Err(ApiError::bad("Turn on visual mode to show Zarvis an image."));
    }
    if req.channel == "voice" && !account.modes.voice {
        return Err(ApiError::bad("Turn on voice mode to talk with Zarvis."));
    }
    if account.credits <= 0 {
        return Err(ApiError::new(
            StatusCode::PAYMENT_REQUIRED,
            "credits_exhausted",
            "Your credits have run out. Ask the maintainer for more.",
        ));
    }
    if !state.limiter.allow(&format!("ask:{}", account.id), 30, Duration::from_secs(600)).await {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Slow down a little."));
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(256);
    let worker = state.clone();
    tokio::spawn(async move {
        if let Err(err) = crate::mind::run_turn(worker, account, req, tx.clone()).await {
            tracing::error!(error = %err, "turn failed");
            let _ = tx.send(Event::new("error", json!({ "message": "Zarvis hit an error on that turn." }))).await;
        }
    });
    let stream = ReceiverStream::new(rx).map(|e| Ok(sse_event(&e)));
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

#[derive(Deserialize)]
struct VoiceOffer {
    sdp: String,
}

async fn voice_session(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<VoiceOffer>,
) -> ApiResult<Json<Value>> {
    let account = require_visitor(&state, &headers).await?;
    if !account.modes.voice || !account.recording_ack {
        return Err(ApiError::bad("Turn on voice mode and accept the recording notice first."));
    }
    if account.credits <= 0 {
        return Err(ApiError::new(StatusCode::PAYMENT_REQUIRED, "credits_exhausted", "Your credits have run out."));
    }
    let Some(key) = state.cfg.openai_key.as_deref() else {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "voice_unavailable", "Voice is not configured."));
    };
    if !state.limiter.allow(&format!("voice:{}", account.id), 10, Duration::from_secs(3600)).await {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Too many voice sessions."));
    }
    let answer = crate::voice::create_session(
        &state.http,
        key,
        &state.cfg.voice_model,
        &state.cfg.voice,
        &req.sdp,
        &format!("zarvis-{}", &account.id[..8]),
    )
    .await
    .map_err(|err| {
        tracing::warn!(error = %err, "voice session refused");
        ApiError::new(StatusCode::BAD_GATEWAY, "voice_failed", format!("The voice mind could not start: {err}"))
    })?;
    // The Live API bills a session by the minute; a voice session draws a flat start-up charge here and the turns
    // it delegates draw their own cost.
    let credits = state.store.spend(&account.id, 2, "Voice session start").await?;
    tracing::info!(account = %account.id, credits, "voice session started");
    Ok(Json(answer))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptLine {
    conversation_id: String,
    role: String,
    text: String,
}

async fn voice_transcript(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<TranscriptLine>,
) -> ApiResult<StatusCode> {
    let account = require_visitor(&state, &headers).await?;
    let role = if req.role == "assistant" { "assistant" } else { "user" };
    let text: String = req.text.trim().chars().take(4000).collect();
    if text.is_empty() || req.conversation_id.len() > 64 {
        return Ok(StatusCode::NO_CONTENT);
    }
    state.store.add_message(&account.id, &req.conversation_id, role, "voice", &text).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn history(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let account = require_visitor(&state, &headers).await?;
    Ok(Json(json!({ "conversations": state.store.history(&account.id).await? })))
}

async fn delete_history(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let account = require_visitor(&state, &headers).await?;
    state.store.delete_conversation(&account.id, &id).await?;
    crate::mind::forget_conversation(&state, &account, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- project ------------------------------------------------------------------------------------------------

async fn project(State(state): State<Shared>) -> ApiResult<Json<Value>> {
    let project = state.store.project().await?;
    Ok(Json(json!({
        "title": project.as_ref().map(|p| p.title.clone()).unwrap_or_else(|| "ADK-Rust v4".into()),
        "summary": project.as_ref().map(|p| p.summary.clone()).unwrap_or_else(|| "Zarvis is still researching; the project appears when the research is done.".into()),
        "markdown": project.as_ref().map(|p| p.markdown.clone()).unwrap_or_default(),
        "epics": project.map(|p| p.epics).unwrap_or_default(),
        "backlog": state.store.backlog().await?,
        "research": state.store.research().await?,
    })))
}

async fn sprints(State(state): State<Shared>) -> ApiResult<Json<Vec<SprintSummary>>> {
    Ok(Json(state.store.sprints().await?))
}

async fn sprint(State(state): State<Shared>, Path(n): Path<i64>) -> ApiResult<Response> {
    let Some(summary) = state.store.sprints().await?.into_iter().find(|s| s.n == n) else {
        return Ok(ApiError::new(StatusCode::NOT_FOUND, "not_found", format!("There is no sprint {n} yet.")).into_response());
    };
    Ok(Json(json!({
        "sprint": summary,
        "report": state.store.sprint_report(n).await?.unwrap_or_default(),
        "deliverables": state.store.deliverables(n).await?,
        "comments": state.store.submissions_public(Some("comment"), Some(n)).await?,
    }))
    .into_response())
}

async fn feed(State(state): State<Shared>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Json<Vec<FeedItem>>> {
    let after = q.get("after").and_then(|v| v.parse().ok()).unwrap_or(0);
    Ok(Json(state.store.feed_after(after, 100).await?))
}

// ---- submissions --------------------------------------------------------------------------------------------

async fn submissions(
    State(state): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Json<Vec<Submission>>> {
    let kind = q.get("kind").map(String::as_str).filter(|k| matches!(*k, "proposal" | "comment"));
    let sprint = q.get("sprint").and_then(|v| v.parse().ok());
    Ok(Json(state.store.submissions_public(kind, sprint).await?))
}

async fn my_submissions(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Json<Vec<Submission>>> {
    let account = require_visitor(&state, &headers).await?;
    Ok(Json(state.store.submissions_of(&account.id).await?))
}

#[derive(Deserialize)]
pub struct NewSubmission {
    pub kind: String,
    pub sprint: Option<i64>,
    pub title: Option<String>,
    pub body: String,
}

async fn submit(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<NewSubmission>,
) -> ApiResult<Json<Submission>> {
    let account = require_visitor(&state, &headers).await?;
    let submission = crate::review::accept_submission(&state, &account, req).await?;
    Ok(Json(submission))
}

// ---- maintainer ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct MaintainerLogin {
    token: String,
}

async fn maintainer_login(
    State(state): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<MaintainerLogin>,
) -> ApiResult<Response> {
    let ip = client_ip(&headers, Some(peer));
    if !state.limiter.allow(&format!("maint:{ip}"), 10, Duration::from_secs(3600)).await {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Too many attempts."));
    }
    if !constant_time_eq(req.token.trim().as_bytes(), state.cfg.maintainer_token.as_bytes()) {
        return Err(ApiError::maintainer());
    }
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(header::SET_COOKIE, set_cookie(&state, MAINTAINER_COOKIE, &state.cfg.maintainer_token, 30));
    Ok(res)
}

async fn maintainer_queue(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    if !is_maintainer(&state, &headers) {
        return Err(ApiError::maintainer());
    }
    Ok(Json(json!({
        "parked": state.store.submissions_with_status(Decision::Parked).await?,
        "publish": state.store.publish_requests(false).await?,
    })))
}

#[derive(Deserialize)]
struct MaintainerDecision {
    decision: String,
    note: Option<String>,
}

async fn maintainer_decide(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<MaintainerDecision>,
) -> ApiResult<Json<Submission>> {
    if !is_maintainer(&state, &headers) {
        return Err(ApiError::maintainer());
    }
    let adopt = match req.decision.as_str() {
        "adopt" => true,
        "reject" => false,
        _ => return Err(ApiError::bad("decision is adopt or reject")),
    };
    let submission = crate::review::maintainer_decision(&state, id, adopt, req.note.as_deref()).await?;
    Ok(Json(submission))
}

async fn maintainer_publish(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<MaintainerDecision>,
) -> ApiResult<Json<PublishRequest>> {
    if !is_maintainer(&state, &headers) {
        return Err(ApiError::maintainer());
    }
    let approve = match req.decision.as_str() {
        "approve" => true,
        "deny" => false,
        _ => return Err(ApiError::bad("decision is approve or deny")),
    };
    let request = crate::mission::decide_publish(&state, id, approve).await?;
    Ok(Json(request))
}

#[derive(Deserialize)]
struct MissionAction {
    action: String,
}

async fn maintainer_mission(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<MissionAction>,
) -> ApiResult<Json<MissionStatus>> {
    if !is_maintainer(&state, &headers) {
        return Err(ApiError::maintainer());
    }
    match req.action.as_str() {
        "pause" => state.mission_control.pause(&state).await?,
        "resume" => state.mission_control.resume(&state).await?,
        "runSprint" => state.mission_control.run_now(),
        other => return Err(ApiError::bad(format!("unknown action {other}"))),
    }
    Ok(Json(state.mission_status().await?))
}

#[derive(Deserialize)]
struct CreditGrant {
    email: String,
    credits: i64,
}

async fn maintainer_credits(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<CreditGrant>,
) -> ApiResult<Json<Account>> {
    if !is_maintainer(&state, &headers) {
        return Err(ApiError::maintainer());
    }
    if !(1..=100_000).contains(&req.credits) {
        return Err(ApiError::bad("credits is between 1 and 100000"));
    }
    let Some(account) = state.store.account_by_email(&req.email.trim().to_lowercase()).await? else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "not_found", "No account has that email."));
    };
    state.store.grant(&account.id, req.credits, "Granted by the maintainer").await?;
    Ok(Json(state.store.account(&account.id).await?.ok_or_else(ApiError::account)?))
}
