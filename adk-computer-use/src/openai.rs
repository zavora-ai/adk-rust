//! OpenAI's GA `computer` tool as a governed ADK tool over a [`ComputerActuator`].
//!
//! The Responses API asks the client to act with a `computer_call` that carries a batch of
//! `actions` and, at times, `pending_safety_checks`. `adk-model` hands the call to the tool
//! that declares `{"type": "computer"}` as one function call; [`OpenAIComputerTool`] then puts
//! each action through the governed tool path on its own, in order, under the name of the
//! matching computer use member (`computer.left_click`, `computer.type`, ...), so one tool
//! policy governs Claude's and OpenAI's computer use alike. The first action that is refused,
//! held or fails stops the batch: the actions after it are answered with
//! [`COMPUTER_BATCH_HALT_TEXT`] and never reach the actuator.
//!
//! The tool acts only through the actuator an application hands it.

use std::sync::Arc;
use std::time::Duration;

use adk_core::egress::ToolEgress;
use adk_core::{
    ActuationOutput, AdkError, ApprovalScope, ComputerAction, ComputerActionKind, ComputerActuator,
    ExtraMouseButton, GovernedCall, InlineDataPart, MouseButton, Result, ScreenPoint, ScreenTarget,
    Screenshot, Tool, ToolAuthorization, ToolConfirmationDecision, ToolContext, ToolEffect,
    ToolGate, ToolOrigin,
};
use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::toolset::{COMPUTER_BATCH_HALT_TEXT, COMPUTER_TOOLSET};

/// The name of [`OpenAIComputerTool`], which `adk-model` calls with each `computer_call`.
pub const OPENAI_COMPUTER_TOOL: &str = "computer";

/// The governed call that asks a person to acknowledge a `computer_call`'s pending safety
/// checks. It always needs a person's decision; a tool policy can still deny it.
pub const OPENAI_SAFETY_CHECKS_TOOL: &str = "computer.acknowledge_safety_checks";

/// How long a `wait` action pauses; the action carries no duration, and OpenAI's samples
/// wait two seconds.
const WAIT: Duration = Duration::from_secs(2);

/// Finds the accessibility element at a point of the screen the model planned on, so a click
/// lands on that control by its reference instead of on a pixel.
///
/// OpenAI's actions name pixels only. With a resolver, [`OpenAIComputerTool`] clicks
/// [`ScreenTarget::Element`] wherever the actuator
/// [supports](ComputerActuator::supports_target) element targets, and the pixel otherwise.
///
/// # Example
///
/// ```rust
/// use adk_computer_use::ElementResolver;
/// use adk_core::{Result, ScreenPoint};
/// use async_trait::async_trait;
///
/// /// Elements of the last accessibility snapshot: reference and `[x0, y0, x1, y1]` bounds.
/// struct Snapshot(Vec<(String, [i64; 4])>);
///
/// #[async_trait]
/// impl ElementResolver for Snapshot {
///     async fn element_at(&self, at: ScreenPoint) -> Result<Option<String>> {
///         Ok(self
///             .0
///             .iter()
///             .find(|(_, [x0, y0, x1, y1])| (*x0..*x1).contains(&at.x) && (*y0..*y1).contains(&at.y))
///             .map(|(reference, _)| reference.clone()))
///     }
/// }
/// ```
#[async_trait]
pub trait ElementResolver: Send + Sync {
    /// The reference of the element at `at`, in screenshot pixels, or `None` when no element
    /// is there.
    ///
    /// # Errors
    ///
    /// Returns an error when the accessibility tree cannot be read; the click then falls back
    /// to the pixel.
    async fn element_at(&self, at: ScreenPoint) -> Result<Option<String>>;
}

/// OpenAI's GA `computer` tool over an actuator, with every action on the governed path.
///
/// Declare it on an agent whose model is an OpenAI Responses client. For each `computer_call`:
///
/// 1. Pending safety checks go to a person first, as [`OPENAI_SAFETY_CHECKS_TOOL`], a call
///    that always needs confirmation. Only an approval acknowledges them; a refusal or a
///    held decision runs no action.
/// 2. Each action is read, checked against the display and the actuator, and authorized on
///    the governed path as `computer.<member>` with the action as its arguments, in order,
///    up to the first that is not authorized. The whole batch is decided before the first
///    action runs, as the model planned it on one screenshot.
/// 3. The authorized actions run with [`ComputerActuator::perform_batch`], which stops at
///    the first failure.
/// 4. The tool answers with the screen as an image (the call's last screenshot, or a new
///    one), each action's outcome, and `acknowledged_safety_checks` when a person approved
///    them, which `adk-model` sends as the `computer_call_output`.
///
/// | Action | Governed as | Performed as |
/// |--------|-------------|--------------|
/// | `click` (`left`, `right`, `wheel`) | `computer.left_click`, `right_click`, `middle_click` | [`ComputerAction::ClickTarget`] on the resolved element, else [`ComputerAction::Click`] |
/// | `click` (`back`, `forward`) | `computer.back_click`, `forward_click` | [`ComputerAction::ExtraButton`] |
/// | `double_click` | `computer.double_click` | As `click`, twice |
/// | `drag` | `computer.left_click_drag` | [`ComputerAction::DragPath`], or [`ComputerAction::Drag`] for two points |
/// | `move` | `computer.mouse_move` | [`ComputerAction::MoveTo`], or [`ComputerAction::MoveWith`] with keys |
/// | `scroll` | `computer.scroll` | [`ComputerAction::ScrollBy`] by `scroll_x`, `scroll_y` |
/// | `keypress` | `computer.key` | [`ComputerAction::Key`] |
/// | `type` | `computer.type` | [`ComputerAction::Type`] |
/// | `wait` | `computer.wait` | Two seconds |
/// | `screenshot` | `computer.screenshot` | [`ComputerAction::Screenshot`] |
///
/// A click with modifier keys stays a pixel click, since an element target holds no keys. A
/// held action is recorded for its approver; the batch stops there, and the model's next call
/// with the same action runs it once approved.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_computer_use::{OPENAI_COMPUTER_TOOL, OpenAIComputerTool};
/// use adk_core::{ActuationOutput, ComputerAction, ComputerActuator, Result, Tool};
/// use async_trait::async_trait;
///
/// struct NoOp;
///
/// #[async_trait]
/// impl ComputerActuator for NoOp {
///     fn display_size(&self) -> Option<(u32, u32)> {
///         Some((1440, 900))
///     }
///
///     async fn perform(&self, _action: ComputerAction) -> Result<ActuationOutput> {
///         Ok(ActuationOutput::Done)
///     }
/// }
///
/// let tool = OpenAIComputerTool::new(Arc::new(NoOp));
/// assert_eq!(tool.name(), OPENAI_COMPUTER_TOOL);
/// assert_eq!(tool.declaration()["x-adk-openai-tool"], serde_json::json!({ "type": "computer" }));
/// ```
pub struct OpenAIComputerTool {
    actuator: Arc<dyn ComputerActuator>,
    display: Option<(u32, u32)>,
    egress: ToolEgress,
    resolver: Option<Arc<dyn ElementResolver>>,
}

impl OpenAIComputerTool {
    /// The tool over `actuator`.
    pub fn new(actuator: Arc<dyn ComputerActuator>) -> Self {
        let display = actuator.display_size();
        Self { actuator, display, egress: ToolEgress::Undeclared, resolver: None }
    }

    /// Sets the display size in screenshot pixels, which bounds every coordinate.
    pub fn with_display(mut self, width: u32, height: u32) -> Self {
        self.display = Some((width, height));
        self
    }

    /// What every acting action declares about its network use. Undeclared by default, which
    /// a run egress policy refuses; declare [`ToolEgress::Enforced`] when the environment's
    /// traffic passes through a proxy that enforces the run's policy.
    pub fn with_egress(mut self, egress: ToolEgress) -> Self {
        self.egress = egress;
        self
    }

    /// Clicks the accessibility element `resolver` finds at a click's pixel, where the
    /// actuator supports element targets.
    pub fn with_element_resolver(mut self, resolver: Arc<dyn ElementResolver>) -> Self {
        self.resolver = Some(resolver);
        self
    }

    fn point(
        &self,
        object: &Map<String, Value>,
        x: &str,
        y: &str,
    ) -> std::result::Result<ScreenPoint, String> {
        let (Some(x), Some(y)) =
            (object.get(x).and_then(Value::as_i64), object.get(y).and_then(Value::as_i64))
        else {
            return Err(format!("{x} and {y} must be integers in screenshot pixels"));
        };
        if let Some((width, height)) = self.display
            && (x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height))
        {
            return Err(format!("coordinate ({x}, {y}) is outside the {width}x{height} display"));
        }
        Ok(ScreenPoint::new(x, y))
    }

    /// A click at `at`, on the element there when one is found and the actuator clicks it.
    async fn click(
        &self,
        button: MouseButton,
        count: u8,
        at: ScreenPoint,
        modifiers: Vec<String>,
    ) -> ComputerAction {
        if modifiers.is_empty()
            && let Some(resolver) = &self.resolver
        {
            match resolver.element_at(at).await {
                Ok(Some(reference)) => {
                    let target = ScreenTarget::Element { reference };
                    if self.actuator.supports_target(&target) {
                        return ComputerAction::ClickTarget { target, button, count };
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "element lookup failed; clicking the pixel");
                }
            }
        }
        ComputerAction::Click { button, count, at: Some(at), modifiers }
    }

    /// Reads one wire action into the member it is governed as and the action to perform.
    async fn plan(
        &self,
        wire: &Value,
    ) -> std::result::Result<(&'static str, ComputerAction), String> {
        let object = wire.as_object().ok_or("an action must be an object")?;
        let kind = object.get("type").and_then(Value::as_str).ok_or("an action needs a type")?;
        let keys = |field: &str| -> Vec<String> {
            object
                .get(field)
                .and_then(Value::as_array)
                .map(|keys| keys.iter().filter_map(Value::as_str).map(key_name).collect())
                .unwrap_or_default()
        };
        let (member, action) = match kind {
            "screenshot" => ("screenshot", ComputerAction::Screenshot),
            "wait" => ("wait", ComputerAction::Wait { duration: WAIT }),
            "type" => {
                let text = object.get("text").and_then(Value::as_str).ok_or("text is required")?;
                ("type", ComputerAction::Type { text: text.to_string() })
            }
            "keypress" => {
                let keys = keys("keys");
                if keys.is_empty() {
                    return Err("keys must name at least one key".into());
                }
                ("key", ComputerAction::Key { keys: keys.join("+"), repeat: 1 })
            }
            "click" | "double_click" => {
                let at = self.point(object, "x", "y")?;
                let count = if kind == "double_click" { 2 } else { 1 };
                let button = object.get("button").and_then(Value::as_str).unwrap_or("left");
                let (member, button) = match (kind, button) {
                    ("double_click", _) => ("double_click", MouseButton::Left),
                    (_, "left") => ("left_click", MouseButton::Left),
                    (_, "right") => ("right_click", MouseButton::Right),
                    (_, "wheel") => ("middle_click", MouseButton::Middle),
                    (_, side @ ("back" | "forward")) => {
                        if !keys("keys").is_empty() {
                            return Err(format!("modifier keys cannot be held on a {side} click"));
                        }
                        let (member, button) = if side == "back" {
                            ("back_click", ExtraMouseButton::Back)
                        } else {
                            ("forward_click", ExtraMouseButton::Forward)
                        };
                        return self
                            .checked(member, ComputerAction::ExtraButton { button, at: Some(at) });
                    }
                    (_, other) => return Err(format!("unknown mouse button {other}")),
                };
                (member, self.click(button, count, at, keys("keys")).await)
            }
            "drag" => {
                let path = object
                    .get("path")
                    .and_then(Value::as_array)
                    .map(|path| {
                        path.iter()
                            .map(|point| {
                                point
                                    .as_object()
                                    .ok_or_else(|| "path points must be objects".to_string())
                                    .and_then(|point| self.point(point, "x", "y"))
                            })
                            .collect::<std::result::Result<Vec<_>, _>>()
                    })
                    .transpose()?
                    .unwrap_or_default();
                let modifiers = keys("keys");
                let action = match path.len() {
                    0 | 1 => return Err("path must have at least two points".into()),
                    2 if !self.actuator.supports(ComputerActionKind::DragPath) => {
                        ComputerAction::Drag { from: path[0], to: path[1], modifiers }
                    }
                    _ => ComputerAction::DragPath { path, modifiers },
                };
                ("left_click_drag", action)
            }
            "move" => {
                let at = self.point(object, "x", "y")?;
                let modifiers = keys("keys");
                let action = if modifiers.is_empty() {
                    ComputerAction::MoveTo { at }
                } else {
                    ComputerAction::MoveWith { at, modifiers }
                };
                ("mouse_move", action)
            }
            "scroll" => {
                let at = self.point(object, "x", "y")?;
                let distance = |field: &str| object.get(field).and_then(Value::as_i64).unwrap_or(0);
                let action = ComputerAction::ScrollBy {
                    at: Some(at),
                    dx: distance("scroll_x"),
                    dy: distance("scroll_y"),
                    modifiers: keys("keys"),
                };
                ("scroll", action)
            }
            other => return Err(format!("unsupported action type {other}")),
        };
        self.checked(member, action)
    }

    /// `action`, when the actuator performs its kind; the tool performs waits itself.
    fn checked(
        &self,
        member: &'static str,
        action: ComputerAction,
    ) -> std::result::Result<(&'static str, ComputerAction), String> {
        let kind = action.kind();
        if kind != ComputerActionKind::Wait && !self.actuator.supports(kind) {
            return Err(format!("the actuator does not perform {kind:?} actions"));
        }
        Ok((member, action))
    }

    /// Performs `actions` in order up to the first failure. Returns how many ran, the failure,
    /// and the image the last one returned.
    async fn perform(
        &self,
        actions: Vec<ComputerAction>,
    ) -> (usize, Option<AdkError>, Option<Screenshot>) {
        // An actuator that does not wait gets the actions between waits as separate batches.
        let local_wait = !self.actuator.supports(ComputerActionKind::Wait);
        let mut performed = 0;
        let mut last_image = None;
        let mut segment = Vec::new();
        let mut actions = actions.into_iter();
        loop {
            let wait = match actions.next() {
                Some(ComputerAction::Wait { duration }) if local_wait => Some(duration),
                Some(action) => {
                    segment.push(action);
                    continue;
                }
                None => None,
            };
            if !segment.is_empty() {
                let batch = self.actuator.perform_batch(std::mem::take(&mut segment)).await;
                performed += batch.outputs.len();
                last_image = match batch.outputs.last() {
                    Some(ActuationOutput::Image(image)) => Some(image.clone()),
                    _ => None,
                };
                if let Some(failure) = batch.failure {
                    return (performed, Some(failure), None);
                }
            }
            let Some(duration) = wait else { return (performed, None, last_image) };
            tokio::time::sleep(duration).await;
            performed += 1;
            last_image = None;
        }
    }

    async fn screenshot(&self) -> Result<Screenshot> {
        match self.actuator.perform(ComputerAction::Screenshot).await? {
            ActuationOutput::Image(image) => Ok(image),
            other => Err(AdkError::tool(format!(
                "Error: the actuator returned no image for a screenshot: {other:?}"
            ))),
        }
    }
}

/// An OpenAI key token (`CTRL`, `ARROWLEFT`, `CMD`, `a`) as the xdotool name
/// [`ComputerAction`] takes.
fn key_name(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    let name = match lower.as_str() {
        "ctrl" | "control" => "ctrl",
        "shift" => "shift",
        "alt" | "option" => "alt",
        "cmd" | "command" | "meta" | "super" | "win" | "windows" => "super",
        "enter" | "return" => "Return",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" => "space",
        "backspace" => "BackSpace",
        "delete" | "del" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "arrowup" | "up" => "Up",
        "arrowdown" | "down" => "Down",
        "arrowleft" | "left" => "Left",
        "arrowright" | "right" => "Right",
        "capslock" => "Caps_Lock",
        function
            if function.len() > 1
                && function.starts_with('f')
                && function[1..].parse::<u8>().is_ok() =>
        {
            return lower.to_ascii_uppercase();
        }
        single if single.chars().count() == 1 => return lower,
        _ => return token.to_string(),
    };
    name.to_string()
}

/// What became of one action of the call.
enum Outcome {
    /// Authorized; the batch decides whether it ran.
    Authorized,
    Performed,
    Refused(String),
    Held(String),
    Failed(String),
    NotRun,
}

impl Outcome {
    fn to_json(&self, wire: &Value) -> Value {
        let (status, reason) = match self {
            Self::Authorized | Self::Performed => ("performed", None),
            Self::Refused(reason) => ("refused", Some(reason.as_str())),
            Self::Held(reason) => ("held", Some(reason.as_str())),
            Self::Failed(reason) => ("failed", Some(reason.as_str())),
            Self::NotRun => ("not_run", Some(COMPUTER_BATCH_HALT_TEXT)),
        };
        let mut outcome =
            json!({ "type": wire.get("type").cloned().unwrap_or_default(), "status": status });
        if let Some(reason) = reason {
            outcome["reason"] = reason.into();
        }
        outcome
    }
}

#[async_trait]
impl Tool for OpenAIComputerTool {
    fn name(&self) -> &str {
        OPENAI_COMPUTER_TOOL
    }

    fn description(&self) -> &str {
        "Performs the actions of a computer call in order and returns a screenshot."
    }

    fn declaration(&self) -> Value {
        json!({
            "name": OPENAI_COMPUTER_TOOL,
            "description": self.description(),
            "x-adk-openai-tool": { "type": "computer" },
        })
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::NonIdempotent
    }

    fn egress(&self, args: &Value) -> ToolEgress {
        let observes = args.get("actions").and_then(Value::as_array).is_some_and(|actions| {
            actions.iter().all(|action| {
                matches!(action.get("type").and_then(Value::as_str), Some("screenshot" | "wait"))
            })
        });
        if observes { ToolEgress::None } else { self.egress.clone() }
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        if !self.actuator.supports(ComputerActionKind::Screenshot) {
            return Err(AdkError::tool(
                "Error: OpenAI answers a computer call only with a screenshot, and the actuator \
                 takes none",
            ));
        }
        let actions: Vec<Value> =
            args.get("actions").and_then(Value::as_array).cloned().ok_or_else(|| {
                AdkError::tool("Error: invalid input for computer: actions must be an array")
            })?;
        let checks: Vec<Value> = args
            .get("pending_safety_checks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut outcomes: Vec<Outcome> = Vec::with_capacity(actions.len());
        let mut acknowledged = None;
        let mut safety = None;
        let mut authorized = Vec::new();

        // Each action is governed on its own; a runtime that does not expose its run
        // configuration cannot do that, so nothing runs.
        if let Some(config) = ctx.run_config() {
            let call_id = ctx.function_call_id().to_string();
            let gate = ToolGate::new(
                config,
                ctx.agent_name(),
                ctx.invocation_id(),
                ApprovalScope::new(ctx.app_name(), ctx.user_id(), ctx.session_id()),
            )
            .with_acting_context(ctx.acting_context());
            let origin = ToolOrigin::of(self);

            if !checks.is_empty() {
                // A person's decision binds to what the checks say and to the actions, not to
                // check IDs, which a repeated call carries anew.
                let stated: Vec<Value> = checks
                    .iter()
                    .map(|check| json!({ "code": check.get("code"), "message": check.get("message") }))
                    .collect();
                let mut call = GovernedCall::new(
                    OPENAI_SAFETY_CHECKS_TOOL,
                    format!("{call_id}/safety_checks"),
                    json!({ "safety_checks": stated, "actions": actions }),
                )
                .with_egress(ToolEgress::None)
                .requiring_confirmation(true);
                call.origin = Some(origin.clone());
                safety = match adk_core::authorize_tool_call(&gate, call).await? {
                    ToolAuthorization::Execute {
                        confirmation: Some(ToolConfirmationDecision::Approve),
                        ..
                    } => {
                        acknowledged = Some(checks.clone());
                        None
                    }
                    ToolAuthorization::Execute { .. } => {
                        Some(("refused", "no person approved the safety checks".to_string()))
                    }
                    ToolAuthorization::Refuse { reason, .. } => Some(("refused", reason)),
                    ToolAuthorization::Pending { reason, .. } => Some(("held", reason)),
                };
            }

            let mut stopped = safety.is_some();
            for (index, wire) in actions.iter().enumerate() {
                if stopped {
                    outcomes.push(Outcome::NotRun);
                    continue;
                }
                let (member, action) = match self.plan(wire).await {
                    Ok(planned) => planned,
                    Err(why) => {
                        outcomes.push(Outcome::Failed(format!(
                            "Error: invalid computer action: {why}"
                        )));
                        stopped = true;
                        continue;
                    }
                };
                let observes = action.kind().is_observation();
                let egress = if observes || member == "wait" {
                    ToolEgress::None
                } else {
                    self.egress.clone()
                };
                let mut call = GovernedCall::new(
                    format!("{COMPUTER_TOOLSET}.{member}"),
                    format!("{call_id}/{index}"),
                    wire.clone(),
                )
                .with_read_only(observes)
                .with_egress(egress);
                call.origin = Some(origin.clone());
                match adk_core::authorize_tool_call(&gate, call).await? {
                    ToolAuthorization::Execute { args, .. } => {
                        // An approver may have edited the action.
                        let action = if args == *wire {
                            Ok(action)
                        } else {
                            self.plan(&args).await.map(|(_, action)| action)
                        };
                        match action {
                            Ok(action) => {
                                authorized.push(action);
                                outcomes.push(Outcome::Authorized);
                            }
                            Err(why) => {
                                outcomes.push(Outcome::Failed(format!(
                                    "Error: invalid computer action: {why}"
                                )));
                                stopped = true;
                            }
                        }
                    }
                    ToolAuthorization::Refuse { reason, .. } => {
                        outcomes.push(Outcome::Refused(reason));
                        stopped = true;
                    }
                    ToolAuthorization::Pending { reason, .. } => {
                        outcomes.push(Outcome::Held(reason));
                        stopped = true;
                    }
                }
            }
        } else {
            tracing::warn!(
                tool.name = OPENAI_COMPUTER_TOOL,
                "the runtime exposes no run configuration; no computer action runs"
            );
            safety = (!checks.is_empty())
                .then(|| ("refused", "the runtime cannot govern the call".to_string()));
            outcomes.extend(actions.iter().map(|_| {
                Outcome::Refused(
                    "Not executed: the runtime exposes no run configuration to govern each \
                     action with."
                        .to_string(),
                )
            }));
        }

        let attempted = authorized.len();
        let (performed, mut failure, last_image) = self.perform(authorized).await;
        let complete = performed == actions.len() && failure.is_none();
        // The batch stopped at the first authorized action that did not run; nothing after it
        // was attempted, whatever its own outcome would have been.
        let mut ran = 0;
        let mut halted = false;
        for outcome in &mut outcomes {
            if halted {
                *outcome = Outcome::NotRun;
            } else if matches!(outcome, Outcome::Authorized) {
                if ran < performed {
                    *outcome = Outcome::Performed;
                } else {
                    *outcome = failure
                        .take()
                        .map_or(Outcome::NotRun, |error| Outcome::Failed(error.message));
                    halted = true;
                }
                ran += 1;
            }
        }
        tracing::debug!(
            computer.actions = actions.len(),
            computer.authorized = attempted,
            computer.performed = performed,
            "computer call performed"
        );

        // The call is answered with the screen as it is now.
        let image = match last_image.filter(|_| complete) {
            Some(image) => image,
            None => self.screenshot().await?,
        };
        let inline = InlineDataPart {
            mime_type: image.mime_type,
            data: image.data,
            uri: None,
            annotations: None,
        };
        let mut result = json!({
            "status": if complete { "completed" } else { "halted" },
            "actions": actions
                .iter()
                .zip(&outcomes)
                .map(|(wire, outcome)| outcome.to_json(wire))
                .collect::<Vec<_>>(),
            "inline_data": [inline],
        });
        if let Some(checks) = acknowledged {
            result["acknowledged_safety_checks"] = Value::Array(checks);
        }
        if let Some((status, reason)) = safety {
            result["safety_checks"] = json!({ "status": status, "reason": reason });
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_key_tokens_become_xdotool_names() {
        let names: Vec<String> =
            ["CTRL", "SHIFT", "CMD", "ARROWLEFT", "ENTER", "a", "F5", "PageDown", "Menu"]
                .into_iter()
                .map(key_name)
                .collect();
        assert_eq!(
            names,
            ["ctrl", "shift", "super", "Left", "Return", "a", "F5", "Page_Down", "Menu"]
        );
    }
}
