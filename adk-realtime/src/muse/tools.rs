//! Responses delegation: the backend's function calls as governed tool calls.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use adk_core::{
    ActingConfig, ActingContext, AdkError, AdkIdentity, AppName, Content, ErrorCategory,
    ErrorComponent, Llm, LlmRequest, LlmResponse, LlmResponseStream, Part, RunConfig, SessionId,
    ToolApproval, ToolConfirmationRequest, ToolResultStatus, UserId,
};
use adk_runner::Runner;
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use super::bridge::acting_config;
use super::events::{MuseToolCall, MuseVoiceEvent};
use super::session::MuseVoiceSession;

/// The run's message; the calls themselves reach the agent as the model's turn.
const TURN_PROMPT: &str = "The voice assistant's Responses backend asked the application to run \
     the tool calls that follow. Run them; their results go back to the backend.";
/// Opens the marker a run's message carries: `[muse delegation turn <driver>:<token>]`.
const TURN_MARKER: &str = "[muse delegation turn ";
/// How long the driver waits after a delegation's latest tool call for more of the same step,
/// so the step's calls run as one turn.
const SETTLE: Duration = Duration::from_millis(150);
/// Most calls of one step; later ones are answered as not run.
const CALL_LIMIT: usize = 64;
/// How long a call stays held for approval before it is answered as not approved in time.
const DEFAULT_HOLD_TIMEOUT: Duration = Duration::from_secs(600);

/// One step's calls, waiting for or handed to a governed run.
struct Turn {
    driver: u64,
    /// Names the turn in its run's message, so that run reads this turn and no other.
    token: String,
    session: Arc<MuseVoiceSession>,
    calls: Vec<MuseToolCall>,
    /// Calls handed to the run and not yet answered.
    outstanding: AtomicUsize,
    /// Set once an answer of the turn did not reach Muse: the turn sends nothing more.
    failed: AtomicBool,
}

impl Turn {
    fn new(driver: u64, session: Arc<MuseVoiceSession>, calls: Vec<MuseToolCall>) -> Self {
        Self {
            driver,
            token: uuid::Uuid::new_v4().simple().to_string(),
            session,
            calls,
            outstanding: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
        }
    }

    fn marker(&self) -> String {
        format!("{TURN_MARKER}{}:{}]", self.driver, self.token)
    }

    /// Counts one call answered; `true` for the turn's last.
    fn settle_one(&self) -> bool {
        self.outstanding.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            == Ok(1)
    }
}

/// The driver and turn of the newest marker in `contents`.
fn turn_marker(contents: &[Content]) -> Option<(u64, String)> {
    contents
        .iter()
        .rev()
        .filter(|content| content.role == "user")
        .flat_map(|content| content.parts.iter().rev())
        .filter_map(Part::text)
        .find_map(|text| {
            let rest = &text[text.rfind(TURN_MARKER)? + TURN_MARKER.len()..];
            let (driver, rest) = rest.split_once(':')?;
            let (token, _) = rest.split_once(']')?;
            Some((driver.parse().ok()?, token.to_string()))
        })
}

/// One call's output, on its way to its turn's session.
type Answer = (Arc<Turn>, String, String);

#[derive(Default)]
struct RelayState {
    /// Turns handed to a run and not yet read by its first model call, by token.
    waiting: HashMap<String, Arc<Turn>>,
    /// Calls handed to a run and not yet answered, by driver and call ID.
    open: HashMap<(u64, String), Arc<Turn>>,
    /// The ADK session each driver's runs use, so no two drivers share one.
    drivers: HashMap<u64, AdkIdentity>,
}

struct Relay {
    model: String,
    next_driver: AtomicU64,
    state: Mutex<RelayState>,
}

impl Relay {
    fn state(&self) -> std::sync::MutexGuard<'_, RelayState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register(&self, identity: &AdkIdentity) -> adk_core::Result<u64> {
        let mut state = self.state();
        if state.drivers.values().any(|other| other == identity) {
            return Err(AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::InvalidInput,
                "realtime.muse.driver_session_shared",
                format!(
                    "another MuseToolDriver on this model already runs in ADK session '{}' of user \
                     '{}'; give each Muse voice session its own ADK session",
                    identity.session_id, identity.user_id
                ),
            ));
        }
        let id = self.next_driver.fetch_add(1, Ordering::SeqCst);
        state.drivers.insert(id, identity.clone());
        Ok(id)
    }

    fn unregister(&self, driver: u64) {
        let mut state = self.state();
        state.drivers.remove(&driver);
        state.waiting.retain(|_, turn| turn.driver != driver);
        state.open.retain(|(owner, _), _| *owner != driver);
    }

    /// Sends `answers` with `delegation.item.create`, and `delegation.response.create` for each
    /// turn they complete. Every answer is tried; the first failure is returned, and a turn
    /// whose answer failed sends nothing more.
    async fn deliver(&self, answers: Vec<Answer>) -> adk_core::Result<()> {
        let mut first: Option<AdkError> = None;
        for (turn, call_id, output) in answers {
            if turn.failed.load(Ordering::SeqCst) {
                continue;
            }
            if let Err(error) = turn.session.send_tool_output(&call_id, &output).await {
                turn.failed.store(true, Ordering::SeqCst);
                first.get_or_insert(undelivered(&error));
                continue;
            }
            if turn.settle_one()
                && !turn.failed.load(Ordering::SeqCst)
                && let Err(error) = turn.session.continue_delegation().await
            {
                first.get_or_insert(undelivered(&error));
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Takes the answers `parts`, newest first, settle for the open calls of `driver`: the
    /// newest response of each call, unless it holds the call for approval, in which case the
    /// call stays open until it is resumed.
    fn take_answers<'a>(&self, driver: u64, parts: impl Iterator<Item = &'a Part>) -> Vec<Answer> {
        let mut state = self.state();
        let mut unseen: HashSet<String> = state
            .open
            .keys()
            .filter(|(owner, _)| *owner == driver)
            .map(|(_, id)| id.clone())
            .collect();
        let mut answers = Vec::new();
        for part in parts {
            if unseen.is_empty() {
                break;
            }
            let Part::FunctionResponse { function_response, id: Some(id), .. } = part else {
                continue;
            };
            if !unseen.remove(id) || part.tool_result_status() == Some(ToolResultStatus::Held) {
                continue;
            }
            if let Some(turn) = state.open.remove(&(driver, id.clone())) {
                let output = match &function_response.response {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                answers.push((turn, id.clone(), output));
            }
        }
        answers
    }

    /// Answers every call of `turn` still open, except those in `held`, as not run.
    async fn fail_open(&self, turn: &Arc<Turn>, held: &HashSet<String>, reason: &str) {
        let answers: Vec<Answer> = {
            let mut state = self.state();
            let ids: Vec<(u64, String)> = state
                .open
                .iter()
                .filter(|((_, id), open)| Arc::ptr_eq(open, turn) && !held.contains(id))
                .map(|(key, _)| key.clone())
                .collect();
            ids.into_iter()
                .filter_map(|key| {
                    let turn = state.open.remove(&key)?;
                    Some((turn, key.1, json!({ "error": reason }).to_string()))
                })
                .collect()
        };
        if let Err(error) = self.deliver(answers).await {
            tracing::warn!(error.code = %error.code, "muse backend calls left unanswered");
        }
    }
}

fn undelivered(error: &crate::error::RealtimeError) -> AdkError {
    AdkError::new(
        ErrorComponent::Realtime,
        ErrorCategory::Unavailable,
        "realtime.muse.result_undelivered",
        format!("a tool result could not be sent to the Muse Responses backend ({})", error.kind()),
    )
}

fn model_turn(parts: Vec<Part>, model: &str) -> LlmResponseStream {
    let response = LlmResponse {
        content: Some(Content { role: "model".to_string(), parts }),
        turn_complete: true,
        model: Some(model.to_string()),
        provider: Some("muse".to_string()),
        ..LlmResponse::default()
    };
    Box::pin(futures::stream::iter(vec![Ok(response)]))
}

/// The model an agent runs on to serve a Muse Responses delegation: its turns are the
/// function calls the backend asks the application to run, and the agent's results go back to
/// the backend.
///
/// [`MuseToolDriver`] hands each delegation step's calls ([`MuseVoiceEvent::ToolCall`]) to a
/// [`Runner`] run whose agent is an `LlmAgent` on this model, so `authorize_tool_call` decides
/// every one. Each result goes back as a `function_call_output` (`delegation.item.create`);
/// once a step's calls are all answered, `delegation.response.create` lets the backend
/// continue. A call held for approval stays open: the run ends on the hold, and the result goes
/// to the backend when the call is resumed.
///
/// One model can serve many drivers, one per voice session: each driver's run message names
/// the turn it serves, so a run reads its own driver's calls and no other's. The model makes
/// no request of its own and bills nothing; the backend's tokens are metered from the session
/// ([`MuseVoiceMeter`](super::MuseVoiceMeter)).
///
/// # Example
///
/// ```
/// use std::sync::Arc;
/// use adk_core::Llm;
/// use adk_realtime::muse::MuseToolModel;
///
/// let model = MuseToolModel::new("muse-spark-1.3");
/// let llm: Arc<dyn Llm> = Arc::new(model.clone());
/// assert_eq!(llm.name(), "muse-spark-1.3");
/// // Build an LlmAgent on `llm` with the tools the backend declares, a Runner on the agent,
/// // and a MuseToolDriver on the runner and `model`.
/// ```
#[derive(Clone)]
pub struct MuseToolModel {
    relay: Arc<Relay>,
}

impl std::fmt::Debug for MuseToolModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseToolModel").field("model", &self.relay.model).finish_non_exhaustive()
    }
}

impl MuseToolModel {
    /// A model standing for the backend `backend_model` of a session's
    /// [`MuseResponsesBackend`](super::MuseResponsesBackend).
    pub fn new(backend_model: impl Into<String>) -> Self {
        Self {
            relay: Arc::new(Relay {
                model: backend_model.into(),
                next_driver: AtomicU64::new(1),
                state: Mutex::new(RelayState::default()),
            }),
        }
    }
}

#[async_trait]
impl Llm for MuseToolModel {
    fn name(&self) -> &str {
        &self.relay.model
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let relay = &self.relay;
        let Some((driver, token)) = turn_marker(&request.contents) else {
            return Err(AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::InvalidInput,
                "realtime.muse.no_backend_turn",
                "no Muse backend call is waiting; run this model only through a MuseToolDriver",
            ));
        };
        let answers = relay.take_answers(
            driver,
            request.contents.iter().rev().flat_map(|content| content.parts.iter().rev()),
        );
        let sent = answers.len();
        let delivered = relay.deliver(answers).await;
        let waiting = relay.state().waiting.remove(&token);
        let Some(turn) = waiting else {
            delivered?;
            let note = if sent == 0 {
                "No Muse backend call is waiting for this run.".to_string()
            } else {
                format!("Sent {sent} tool result(s) to the Muse backend.")
            };
            return Ok(model_turn(vec![Part::text_part(note)], &relay.model));
        };
        if let Err(error) = delivered {
            tracing::warn!(error.code = %error.code, "muse backend results undelivered");
        }
        let calls: Vec<Part> = {
            let mut state = relay.state();
            turn.outstanding.store(turn.calls.len(), Ordering::SeqCst);
            turn.calls
                .iter()
                .map(|call| {
                    state.open.insert((driver, call.call_id.clone()), Arc::clone(&turn));
                    Part::FunctionCall {
                        name: call.name.clone(),
                        args: serde_json::from_str(&call.arguments)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({})),
                        id: Some(call.call_id.clone()),
                        thought_signature: None,
                    }
                })
                .collect()
        };
        Ok(model_turn(calls, &relay.model))
    }
}

/// A call held for approval and the session its backend waits in.
struct HeldCall {
    request: ToolConfirmationRequest,
    session: Arc<MuseVoiceSession>,
    /// When the hold lapses; a newer hold of the same call moves it.
    expires_at: tokio::time::Instant,
}

/// What a driver's run left: its tool results, oldest first, and the calls it held.
#[derive(Default)]
struct RunOutcome {
    results: Vec<Part>,
    held: HashSet<String>,
    requests: Vec<ToolConfirmationRequest>,
}

/// Runs the function calls a Muse Responses backend asks the application to run as governed
/// [`Runner`] runs, and sends their results back to the backend.
///
/// The driver follows the session's `delegation.tool_call` events. Muse sends no event that
/// closes a step's calls, so the driver gathers a delegation's calls until 150 ms pass without
/// another, then runs them as one [`Runner`] run on the runner's root agent, an `LlmAgent` on
/// the [`MuseToolModel`]. The agent acts as the runner's configured principal, or as the voice
/// session's acting agent when [`with_acting_context`](Self::with_acting_context) names it.
/// Runs go one at a time.
///
/// | During a run | The driver |
/// |--------------|------------|
/// | A call is authorized and runs, or is refused | Its result or refusal goes back as a `function_call_output`; when the step's last call is answered, `delegation.response.create` lets the backend continue, and the voice model speaks its answer on its own |
/// | A call is held for approval | Answers the step's other calls, tells the voice model through a developer instruction that the task waits for approval, and lists the call in [`held`](Self::held); [`resume`](Self::resume) sends its result to the backend, and a call still held after [`with_hold_timeout`](Self::with_hold_timeout) is answered as not approved in time |
/// | The run fails before answering | Answers the open calls as not run, so the backend is never left waiting |
///
/// The ADK session the runs use must exist before the first backend call.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
/// use adk_core::{SessionId, UserId};
/// use adk_realtime::muse::{
///     MuseDelegation, MuseResponsesBackend, MuseToolDriver, MuseToolModel, MuseVoiceConfig,
///     MuseVoiceSessions,
/// };
/// use adk_runner::Runner;
///
/// # async fn run(model: MuseToolModel, runner: Arc<Runner>) -> Result<(), Box<dyn std::error::Error>> {
/// // `runner` runs an LlmAgent on `model` with the tools the backend declares.
/// let backend = MuseResponsesBackend::new("muse-spark-1.3").with_tools(vec![serde_json::json!({
///     "type": "function", "name": "find_order",
///     "parameters": {"type": "object", "properties": {"id": {"type": "string"}}},
/// })]);
/// let config = MuseVoiceConfig::new("You track orders.").with_delegation(MuseDelegation::Responses(backend));
/// let session = Arc::new(MuseVoiceSessions::new(std::env::var("META_API_KEY")?).connect(config).await?);
/// let driver = Arc::new(MuseToolDriver::new(
///     runner,
///     &model,
///     UserId::try_from("caller-42")?,
///     SessionId::try_from("call-7")?,
/// )?);
/// let follower = driver.attach(session.clone());
/// while session.next_event().await.is_ok() {}
/// follower.await?;
/// # Ok(()) }
/// ```
pub struct MuseToolDriver {
    runner: Arc<Runner>,
    identity: AdkIdentity,
    relay: Arc<Relay>,
    /// This driver's key in the relay.
    id: u64,
    serial: tokio::sync::Mutex<()>,
    held: Mutex<HashMap<String, HeldCall>>,
    hold_timeout: Duration,
    acting: Option<ActingConfig>,
}

impl std::fmt::Debug for MuseToolDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseToolDriver")
            .field("identity", &self.identity)
            .field("model", &self.relay.model)
            .finish_non_exhaustive()
    }
}

impl Drop for MuseToolDriver {
    fn drop(&mut self) {
        self.relay.unregister(self.id);
    }
}

impl MuseToolDriver {
    /// A driver that runs backend calls on `runner`, whose agent runs on `model`, in the ADK
    /// session `session_id` of `user_id`.
    ///
    /// # Errors
    ///
    /// The identity error when the runner's app name is not a valid [`AppName`], and
    /// `realtime.muse.driver_session_shared` when another driver on `model` already runs in
    /// that ADK session.
    pub fn new(
        runner: Arc<Runner>,
        model: &MuseToolModel,
        user_id: UserId,
        session_id: SessionId,
    ) -> adk_core::Result<Self> {
        let app_name = AppName::try_from(runner.app_name().to_string())?;
        let identity = AdkIdentity::new(app_name, user_id, session_id);
        let id = model.relay.register(&identity)?;
        Ok(Self {
            identity,
            runner,
            relay: Arc::clone(&model.relay),
            id,
            serial: tokio::sync::Mutex::new(()),
            held: Mutex::new(HashMap::new()),
            hold_timeout: DEFAULT_HOLD_TIMEOUT,
            acting: None,
        })
    }

    /// Runs the backend's calls as `acting`, the voice session's acting agent.
    #[must_use]
    pub fn with_acting_context(mut self, acting: ActingContext) -> Self {
        self.acting = Some(acting_config(self.runner.root_agent_name(), acting));
        self
    }

    /// Sets how long a call stays held for approval before it is answered as not approved in
    /// time, so the backend is never left waiting; ten minutes by default.
    #[must_use]
    pub fn with_hold_timeout(mut self, timeout: Duration) -> Self {
        self.hold_timeout = timeout;
        self
    }

    /// The calls the driver's runs hold for approval. Decide each and resume it with
    /// [`resume`](Self::resume).
    pub fn held(&self) -> Vec<ToolConfirmationRequest> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|held| held.request.clone())
            .collect()
    }

    /// Resumes the held call `function_call_id` with `approval`, through the runner's
    /// held-call path: a run with an empty message, whose agent dispatches the original call
    /// on approval — or answers it denied — without authorizing it as a new call. The result
    /// goes to the backend, and `delegation.response.create` follows once the step's last call
    /// is answered.
    ///
    /// # Errors
    ///
    /// `realtime.muse.no_held_call` when the driver holds no such call, as when it was already
    /// resumed or its hold lapsed.
    pub async fn resume(
        self: &Arc<Self>,
        function_call_id: &str,
        approval: ToolApproval,
    ) -> adk_core::Result<()> {
        let held = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(function_call_id)
            .ok_or_else(|| {
                AdkError::new(
                    ErrorComponent::Realtime,
                    ErrorCategory::NotFound,
                    "realtime.muse.no_held_call",
                    format!(
                        "the Muse driver holds no call '{function_call_id}'; it was resumed \
                         already, its hold lapsed, or it was never held"
                    ),
                )
            })?;
        let _serial = self.serial.lock().await;
        let mut config = self.run_config();
        config.tool_approvals.insert(held.request.fingerprint(), approval);
        let outcome = self.drive(Content::new("user").with_text(""), config).await;
        let answers = self.relay.take_answers(self.id, outcome.results.iter().rev());
        let delivered = self.relay.deliver(answers).await;
        self.remember_held(&outcome, &held.session);
        delivered
    }

    fn run_config(&self) -> RunConfig {
        let mut config = self.runner.run_config().clone();
        if let Some(acting) = &self.acting {
            config.acting = acting.clone();
        }
        config
    }

    /// Keeps the calls `outcome` held, each until resumed or until its hold lapses.
    fn remember_held(self: &Arc<Self>, outcome: &RunOutcome, session: &Arc<MuseVoiceSession>) {
        for request in &outcome.requests {
            let Some(id) = request.function_call_id.clone() else {
                tracing::warn!(tool.name = %request.tool_name, "held muse backend call has no call ID; it cannot be resumed");
                continue;
            };
            let expires_at = tokio::time::Instant::now() + self.hold_timeout;
            let held =
                HeldCall { request: request.clone(), session: Arc::clone(session), expires_at };
            self.held.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), held);
            let driver = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep_until(expires_at).await;
                let Some(driver) = driver.upgrade() else { return };
                let lapsed = driver
                    .held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&id)
                    .is_some_and(|held| held.expires_at == expires_at);
                if lapsed {
                    tracing::warn!(call.id = %id, "muse backend call not approved in time; answered as denied");
                    let denied = ToolApproval::deny().with_message("not approved in time");
                    if let Err(error) = driver.resume(&id, denied).await {
                        tracing::warn!(error.code = %error.code, "lapsed muse backend call not answered");
                    }
                }
            });
        }
    }

    /// Serves `session` from now on. Returns the task that follows the session's events
    /// through [`MuseVoiceSession::subscribe`]; it ends when the session ends and its runs
    /// are done.
    pub fn attach(self: &Arc<Self>, session: Arc<MuseVoiceSession>) -> JoinHandle<()> {
        let mut events = session.subscribe();
        let driver = Arc::clone(self);
        tokio::spawn(async move {
            let mut gathered: Vec<MuseToolCall> = Vec::new();
            let mut tasks: Vec<JoinHandle<()>> = Vec::new();
            loop {
                let next = if gathered.is_empty() {
                    Ok(events.recv().await)
                } else {
                    tokio::time::timeout(SETTLE, events.recv()).await
                };
                match next {
                    Err(_settled) => {
                        let calls = std::mem::take(&mut gathered);
                        tasks.retain(|task| !task.is_finished());
                        tasks.push(driver.spawn_turn(&session, calls));
                    }
                    Ok(Ok(MuseVoiceEvent::ToolCall(call))) => {
                        if gathered.len() < CALL_LIMIT {
                            gathered.push(call);
                        } else {
                            tracing::warn!(tool.name = %call.name, "muse delegation step has too many calls; one answered as not run");
                            let error =
                                json!({ "error": "too many tool calls in one step" }).to_string();
                            let _ = session.send_tool_output(&call.call_id, &error).await;
                        }
                    }
                    Ok(Ok(MuseVoiceEvent::Closed { .. }) | Err(RecvError::Closed)) => break,
                    Ok(Ok(_)) => {}
                    Ok(Err(RecvError::Lagged(missed))) => {
                        tracing::warn!(
                            events.missed = missed,
                            "muse tool driver fell behind the session"
                        );
                    }
                }
            }
            if !gathered.is_empty() {
                tracing::warn!(
                    calls = gathered.len(),
                    "muse session closed before its backend calls ran"
                );
            }
            for task in tasks {
                let _ = task.await;
            }
        })
    }

    /// Runs `calls`, one delegation step's, as one turn.
    fn spawn_turn(
        self: &Arc<Self>,
        session: &Arc<MuseVoiceSession>,
        calls: Vec<MuseToolCall>,
    ) -> JoinHandle<()> {
        let turn = Arc::new(Turn::new(self.id, Arc::clone(session), calls));
        let driver = Arc::clone(self);
        tokio::spawn(async move { driver.run_turn(turn).await })
    }

    async fn run_turn(self: &Arc<Self>, turn: Arc<Turn>) {
        let _serial = self.serial.lock().await;
        self.relay.state().waiting.insert(turn.token.clone(), Arc::clone(&turn));
        let message = Content::new("user").with_text(format!("{TURN_PROMPT}\n\n{}", turn.marker()));
        let outcome = self.drive(message, self.run_config()).await;
        let unread = self.relay.state().waiting.remove(&turn.token);
        // Results the run produced outside a model call, such as one that skips summarization.
        let late = self.relay.take_answers(self.id, outcome.results.iter().rev());
        if let Err(error) = self.relay.deliver(late).await {
            tracing::warn!(error.code = %error.code, "muse backend results undelivered");
        }
        if let Some(unread) = unread {
            // A run that never read its turn leaves the backend waiting unless it is told.
            unread.outstanding.store(unread.calls.len(), Ordering::SeqCst);
            let not_run = json!({ "error": "the tool call was not run" }).to_string();
            let answers: Vec<Answer> = unread
                .calls
                .iter()
                .map(|call| (Arc::clone(&unread), call.call_id.clone(), not_run.clone()))
                .collect();
            if let Err(error) = self.relay.deliver(answers).await {
                tracing::warn!(error.code = %error.code, "muse backend calls left unanswered");
            }
            return;
        }
        self.relay.fail_open(&turn, &outcome.held, "the tool call returned no result").await;
        {
            let state = self.relay.state();
            self.held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|id, _| state.open.contains_key(&(self.id, id.clone())));
        }
        if !outcome.held.is_empty() {
            self.remember_held(&outcome, &turn.session);
            let pending = "A tool step of the delegated task is waiting for approval. Tell the \
                           caller it needs approval before it can finish.";
            if turn.session.instruct(pending).await.is_ok() {
                let _ = turn.session.reply_when_idle().await;
            }
        }
    }

    /// Runs the agent on `message` and reads the run to its end.
    async fn drive(&self, message: Content, config: RunConfig) -> RunOutcome {
        let mut outcome = RunOutcome::default();
        let run = self
            .runner
            .run_with_config(
                self.identity.user_id.clone(),
                self.identity.session_id.clone(),
                message,
                Some(config),
            )
            .await;
        let mut events = match run {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(error.code = %error.code, "muse backend run did not start");
                return outcome;
            }
        };
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    tracing::warn!(error.code = %error.code, "muse backend run failed");
                    break;
                }
            };
            if let Some(request) = &event.actions.tool_confirmation {
                outcome.held.extend(request.function_call_id.clone());
                outcome.requests.push(request.clone());
            }
            let Some(content) = event.content() else { continue };
            for part in &content.parts {
                if let Part::FunctionResponse { id, .. } = part {
                    if part.tool_result_status() == Some(ToolResultStatus::Held)
                        && let Some(id) = id
                    {
                        outcome.held.insert(id.clone());
                    }
                    outcome.results.push(part.clone());
                }
            }
        }
        outcome
    }
}
