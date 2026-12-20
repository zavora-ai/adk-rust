//! OpenAI's GA `computer` tool as governed ADK tools over a [`ComputerActuator`].
//!
//! The Responses API asks the client to act with a `computer_call` that carries a batch of
//! `actions` and, at times, `pending_safety_checks`. [`OpenAIComputerTool`] offers the
//! `computer` tool and one member tool per kind of action (`computer.left_click`,
//! `computer.type`, ...), the names Claude's toolset uses. `adk-model` expands each
//! `computer_call` into one function call per action, so the agent puts every action through
//! its own governed path, as it does each member call of Claude's toolset: tool policy,
//! confirmations and held calls, the decision gate, guardrails, budgets, the kill switch,
//! lanes and the action ledger decide and record each one. The calls share one ordered batch:
//! the first action that is refused, held or fails stops the batch, and the actions after it
//! are answered with [`COMPUTER_BATCH_HALT_TEXT`] and never reach the actuator.
//!
//! The tools act only through the actuator an application hands them.

use std::sync::Arc;
use std::time::Duration;

use adk_core::egress::ToolEgress;
use adk_core::{
    ActuationOutput, AdkError, ApprovalScope, BatchGroup, CallIntent, ComputerAction,
    ComputerActionKind, ComputerActuator, ExtraMouseButton, GovernedCall, InlineDataPart,
    MouseButton, ReadonlyContext, Result, ScreenPoint, ScreenTarget, Tool, ToolAuthorization,
    ToolConfirmationDecision, ToolContext, ToolEffect, ToolGate, ToolOrigin, Toolset,
};
use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::toolset::{COMPUTER_BATCH_HALT_TEXT, COMPUTER_LANE, COMPUTER_TOOLSET};

/// The name of the tool `adk-model` calls first with each `computer_call`, which declares
/// `{"type": "computer"}` and acknowledges the call's pending safety checks.
pub const OPENAI_COMPUTER_TOOL: &str = "computer";

/// The governed call that asks a person to acknowledge a `computer_call`'s pending safety
/// checks. It always needs a person's decision; a tool policy can still deny it.
pub const OPENAI_SAFETY_CHECKS_TOOL: &str = "computer.acknowledge_safety_checks";

/// The name of the tool `adk-model` calls last with each `computer_call`, which captures the
/// screen the call is answered with.
pub const OPENAI_SCREEN_TOOL: &str = "computer.capture_screen";

/// Declaration key `adk-model` reads to expand a `computer_call`: the wire actions a member
/// performs, or that the tool captures the closing screen.
const MEMBER_KEY: &str = "x-adk-openai-computer-member";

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

/// OpenAI's GA `computer` tool over an actuator, with every action on the agent's governed
/// path.
///
/// Add it with `toolset(..)` to an agent whose model is an OpenAI Responses client. It offers
/// three kinds of tool, which `adk-model` calls in this order for each `computer_call` `C`:
///
/// | Call ID | Tool | Does |
/// |---------|------|------|
/// | `C` | [`OPENAI_COMPUTER_TOOL`] | Asks a person to acknowledge the pending safety checks, as [`OPENAI_SAFETY_CHECKS_TOOL`]; a refusal or a held decision stops the batch |
/// | `C/0`, `C/1`, ... | One member per action, below | Performs that action, once the agent's governed path authorizes it |
/// | `C/screen` | [`OPENAI_SCREEN_TOOL`] | Captures the screen, also after the batch stopped |
///
/// `adk-model` folds the answers into one `computer_call_output`: the latest screenshot, and
/// `acknowledged_safety_checks` when a person approved them.
///
/// | Action | Member | Performed as |
/// |--------|--------|--------------|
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
/// | Any other | `computer.unsupported_action` | Nothing |
///
/// An action that cannot be performed — an unknown type, a coordinate off the display, a kind
/// the actuator does not perform — is returned unmade before any policy or person sees it,
/// and stops the batch. A click with modifier keys stays a pixel click, since an element
/// target holds no keys.
///
/// Safety checks are acknowledged only on a decision from the run's confirmation handler or
/// approval store; a `tool_approvals` entry does not count, as it is no person's decision on
/// the checks in front of them.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_computer_use::{OPENAI_COMPUTER_TOOL, OPENAI_SCREEN_TOOL, OpenAIComputerTool};
/// use adk_core::{ActuationOutput, ComputerAction, ComputerActuator, Result};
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
/// let tools = OpenAIComputerTool::new(Arc::new(NoOp)).tools();
/// assert_eq!(tools[0].name(), OPENAI_COMPUTER_TOOL);
/// assert_eq!(tools[0].declaration()["x-adk-openai-tool"], serde_json::json!({ "type": "computer" }));
/// assert_eq!(tools.last().unwrap().name(), OPENAI_SCREEN_TOOL);
/// ```
pub struct OpenAIComputerTool {
    desk: Desk,
}

/// What every tool of one [`OpenAIComputerTool`] acts through.
#[derive(Clone)]
struct Desk {
    actuator: Arc<dyn ComputerActuator>,
    display: Option<(u32, u32)>,
    egress: ToolEgress,
    resolver: Option<Arc<dyn ElementResolver>>,
    lane: Option<String>,
}

impl OpenAIComputerTool {
    /// The tools over `actuator`.
    pub fn new(actuator: Arc<dyn ComputerActuator>) -> Self {
        let display = actuator.display_size();
        Self {
            desk: Desk {
                actuator,
                display,
                egress: ToolEgress::Undeclared,
                resolver: None,
                lane: Some(COMPUTER_LANE.to_string()),
            },
        }
    }

    /// Sets the display size in screenshot pixels, which bounds every coordinate.
    pub fn with_display(mut self, width: u32, height: u32) -> Self {
        self.desk.display = Some((width, height));
        self
    }

    /// What every acting member declares about its network use. Undeclared by default, which
    /// a run egress policy refuses; declare [`ToolEgress::Enforced`] when the environment's
    /// traffic passes through a proxy that enforces the run's policy.
    pub fn with_egress(mut self, egress: ToolEgress) -> Self {
        self.desk.egress = egress;
        self
    }

    /// Clicks the accessibility element `resolver` finds at a click's pixel, where the
    /// actuator supports element targets.
    pub fn with_element_resolver(mut self, resolver: Arc<dyn ElementResolver>) -> Self {
        self.desk.resolver = Some(resolver);
        self
    }

    /// Names the resource lane every tool that touches the desktop takes,
    /// [`COMPUTER_LANE`] by default. Calls on one lane run one at a time across every session
    /// of the process, so give each desktop its own lane.
    pub fn with_resource_lane(mut self, lane: impl Into<String>) -> Self {
        self.desk.lane = Some(lane.into());
        self
    }

    /// Takes no resource lane, for a desktop no other session drives.
    pub fn without_resource_lane(mut self) -> Self {
        self.desk.lane = None;
        self
    }

    /// The tools: [`OPENAI_COMPUTER_TOOL`], one member per kind of action, and
    /// [`OPENAI_SCREEN_TOOL`].
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let desk = Arc::new(self.desk.clone());
        std::iter::once(Arc::new(ComputerCallTool) as Arc<dyn Tool>)
            .chain(Member::ALL.iter().map(|member| {
                Arc::new(MemberTool {
                    member: *member,
                    name: member.tool_name(),
                    desk: desk.clone(),
                }) as Arc<dyn Tool>
            }))
            .chain(std::iter::once(Arc::new(ScreenTool { desk: desk.clone() }) as Arc<dyn Tool>))
            .collect()
    }
}

#[async_trait]
impl Toolset for OpenAIComputerTool {
    fn name(&self) -> &str {
        "openai_computer"
    }

    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> Result<Vec<Arc<dyn Tool>>> {
        Ok(OpenAIComputerTool::tools(self))
    }
}

/// A kind of OpenAI action, performed by one member tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Member {
    Screenshot,
    Wait,
    Type,
    Key,
    LeftClick,
    RightClick,
    MiddleClick,
    BackClick,
    ForwardClick,
    DoubleClick,
    Drag,
    Move,
    Scroll,
    Unsupported,
}

impl Member {
    const ALL: [Self; 14] = [
        Self::Screenshot,
        Self::Wait,
        Self::Type,
        Self::Key,
        Self::LeftClick,
        Self::RightClick,
        Self::MiddleClick,
        Self::BackClick,
        Self::ForwardClick,
        Self::DoubleClick,
        Self::Drag,
        Self::Move,
        Self::Scroll,
        Self::Unsupported,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Screenshot => "screenshot",
            Self::Wait => "wait",
            Self::Type => "type",
            Self::Key => "key",
            Self::LeftClick => "left_click",
            Self::RightClick => "right_click",
            Self::MiddleClick => "middle_click",
            Self::BackClick => "back_click",
            Self::ForwardClick => "forward_click",
            Self::DoubleClick => "double_click",
            Self::Drag => "left_click_drag",
            Self::Move => "mouse_move",
            Self::Scroll => "scroll",
            Self::Unsupported => "unsupported_action",
        }
    }

    fn tool_name(self) -> String {
        format!("{COMPUTER_TOOLSET}.{}", self.as_str())
    }

    /// The wire actions the member performs, as `adk-model` looks them up: `type/button`
    /// first, then `type`, then `*`.
    fn actions(self) -> &'static [&'static str] {
        match self {
            Self::Screenshot => &["screenshot"],
            Self::Wait => &["wait"],
            Self::Type => &["type"],
            Self::Key => &["keypress"],
            Self::LeftClick => &["click/left", "click"],
            Self::RightClick => &["click/right"],
            Self::MiddleClick => &["click/wheel"],
            Self::BackClick => &["click/back"],
            Self::ForwardClick => &["click/forward"],
            Self::DoubleClick => &["double_click"],
            Self::Drag => &["drag"],
            Self::Move => &["move"],
            Self::Scroll => &["scroll"],
            Self::Unsupported => &["*"],
        }
    }

    /// The member that performs `wire`, by the lookup `adk-model` makes.
    fn of(wire: &Value) -> Self {
        let kind = wire.get("type").and_then(Value::as_str).unwrap_or_default();
        let button = wire.get("button").and_then(Value::as_str).map(|b| format!("{kind}/{b}"));
        let performs = |key: &str| Self::ALL.into_iter().find(|m| m.actions().contains(&key));
        button.as_deref().and_then(performs).or_else(|| performs(kind)).unwrap_or(Self::Unsupported)
    }

    fn description(self) -> &'static str {
        match self {
            Self::Screenshot => "Captures the screen.",
            Self::Wait => "Pauses two seconds.",
            Self::Type => "Types text at the keyboard focus.",
            Self::Key => "Presses a key or key combination.",
            Self::LeftClick => "Left-clicks a point or the element there.",
            Self::RightClick => "Right-clicks a point or the element there.",
            Self::MiddleClick => "Middle-clicks a point or the element there.",
            Self::BackClick => "Clicks the back mouse button at a point.",
            Self::ForwardClick => "Clicks the forward mouse button at a point.",
            Self::DoubleClick => "Double-clicks a point or the element there.",
            Self::Drag => "Presses, drags along a path, and releases.",
            Self::Move => "Moves the cursor to a point.",
            Self::Scroll => "Scrolls at a point.",
            Self::Unsupported => "Answers an action no member performs; performs nothing.",
        }
    }

    /// Whether the member leaves the screen as it is.
    fn observes(self) -> bool {
        matches!(self, Self::Screenshot | Self::Wait | Self::Unsupported)
    }
}

impl Desk {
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

    /// Reads the wire action `wire` that `member` performs into the action to perform, with
    /// clicks on pixels; the element a click lands on is resolved when it runs.
    fn plan(&self, member: Member, wire: &Value) -> std::result::Result<ComputerAction, String> {
        let object = wire.as_object().ok_or("an action must be an object")?;
        let kind = object.get("type").and_then(Value::as_str).ok_or("an action needs a type")?;
        if member == Member::Unsupported {
            return Err(format!("unsupported action type {kind}"));
        }
        let performer = Member::of(wire);
        if performer != member {
            return Err(format!("a {kind} action is performed by {}", performer.tool_name()));
        }
        let keys = |field: &str| -> Vec<String> {
            object
                .get(field)
                .and_then(Value::as_array)
                .map(|keys| keys.iter().filter_map(Value::as_str).map(key_name).collect())
                .unwrap_or_default()
        };
        let action = match member {
            Member::Screenshot => ComputerAction::Screenshot,
            Member::Wait => ComputerAction::Wait { duration: WAIT },
            Member::Type => {
                let text = object.get("text").and_then(Value::as_str).ok_or("text is required")?;
                ComputerAction::Type { text: text.to_string() }
            }
            Member::Key => {
                let keys = keys("keys");
                if keys.is_empty() {
                    return Err("keys must name at least one key".into());
                }
                ComputerAction::Key { keys: keys.join("+"), repeat: 1 }
            }
            Member::LeftClick | Member::RightClick | Member::MiddleClick | Member::DoubleClick => {
                let at = self.point(object, "x", "y")?;
                let (button, count) = match member {
                    Member::RightClick => (MouseButton::Right, 1),
                    Member::MiddleClick => (MouseButton::Middle, 1),
                    Member::DoubleClick => (MouseButton::Left, 2),
                    _ => match object.get("button").and_then(Value::as_str) {
                        None | Some("left") => (MouseButton::Left, 1),
                        Some(other) => return Err(format!("unknown mouse button {other}")),
                    },
                };
                ComputerAction::Click { button, count, at: Some(at), modifiers: keys("keys") }
            }
            Member::BackClick | Member::ForwardClick => {
                let at = self.point(object, "x", "y")?;
                if !keys("keys").is_empty() {
                    return Err(format!(
                        "modifier keys cannot be held on a {} click",
                        member.as_str()
                    ));
                }
                let button = if member == Member::BackClick {
                    ExtraMouseButton::Back
                } else {
                    ExtraMouseButton::Forward
                };
                ComputerAction::ExtraButton { button, at: Some(at) }
            }
            Member::Drag => {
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
                match path.len() {
                    0 | 1 => return Err("path must have at least two points".into()),
                    2 if !self.actuator.supports(ComputerActionKind::DragPath) => {
                        ComputerAction::Drag { from: path[0], to: path[1], modifiers }
                    }
                    _ => ComputerAction::DragPath { path, modifiers },
                }
            }
            Member::Move => {
                let at = self.point(object, "x", "y")?;
                let modifiers = keys("keys");
                if modifiers.is_empty() {
                    ComputerAction::MoveTo { at }
                } else {
                    ComputerAction::MoveWith { at, modifiers }
                }
            }
            Member::Scroll => {
                let at = self.point(object, "x", "y")?;
                let distance = |field: &str| object.get(field).and_then(Value::as_i64).unwrap_or(0);
                ComputerAction::ScrollBy {
                    at: Some(at),
                    dx: distance("scroll_x"),
                    dy: distance("scroll_y"),
                    modifiers: keys("keys"),
                }
            }
            Member::Unsupported => unreachable!("refused above"),
        };
        // The tool performs waits itself when the actuator does not.
        let kind = action.kind();
        if kind != ComputerActionKind::Wait && !self.actuator.supports(kind) {
            return Err(format!("the actuator does not perform {kind:?} actions"));
        }
        Ok(action)
    }

    /// `action`, with a pixel click turned into a click on the element there when one is
    /// found and the actuator clicks it.
    async fn resolved(&self, action: ComputerAction) -> ComputerAction {
        let ComputerAction::Click { button, count, at: Some(at), modifiers } = &action else {
            return action;
        };
        if !modifiers.is_empty() {
            return action;
        }
        let Some(resolver) = &self.resolver else { return action };
        match resolver.element_at(*at).await {
            Ok(Some(reference)) => {
                let target = ScreenTarget::Element { reference };
                if self.actuator.supports_target(&target) {
                    return ComputerAction::ClickTarget { target, button: *button, count: *count };
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(error = %error, "element lookup failed; clicking the pixel");
            }
        }
        action
    }

    /// The screen as an image result.
    async fn capture(&self) -> Result<Value> {
        match self.actuator.perform(ComputerAction::Screenshot).await? {
            ActuationOutput::Image(image) => Ok(screen_result(image)),
            other => Err(AdkError::tool(format!(
                "Error: the actuator returned no image for a screenshot: {other:?}"
            ))),
        }
    }
}

fn screen_result(image: adk_core::Screenshot) -> Value {
    let inline = InlineDataPart {
        mime_type: image.mime_type,
        data: image.data,
        uri: None,
        annotations: None,
    };
    json!({ "response": "Screenshot captured.", "inline_data": [inline] })
}

fn computer_batch() -> Option<BatchGroup> {
    Some(BatchGroup::new(COMPUTER_TOOLSET, COMPUTER_BATCH_HALT_TEXT))
}

/// [`OPENAI_COMPUTER_TOOL`]: opens each call's batch, acknowledging its safety checks.
struct ComputerCallTool;

#[async_trait]
impl Tool for ComputerCallTool {
    fn name(&self) -> &str {
        OPENAI_COMPUTER_TOOL
    }

    fn description(&self) -> &str {
        "Acknowledges a computer call's pending safety checks once a person approves them."
    }

    fn declaration(&self) -> Value {
        json!({
            "name": OPENAI_COMPUTER_TOOL,
            "description": self.description(),
            "x-adk-openai-tool": { "type": "computer" },
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    fn batch_group(&self) -> Option<BatchGroup> {
        computer_batch()
    }

    fn egress(&self, _args: &Value) -> ToolEgress {
        ToolEgress::None
    }

    /// A person's decision on the safety checks is waited for, not timed out (spec 3.8 §12 E9).
    fn timeout_override(&self) -> Option<Option<Duration>> {
        Some(None)
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        let checks: Vec<Value> = args
            .get("pending_safety_checks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if checks.is_empty() {
            return Ok(Value::String("OK".into()));
        }
        let Some(config) = ctx.run_config() else {
            return Err(AdkError::tool(
                "Error: the runtime exposes no run configuration, so no person can acknowledge \
                 the computer call's safety checks",
            ));
        };
        // A fingerprint pre-approval is no person's decision on the checks in front of them.
        let mut config = config.clone();
        config.tool_approvals.clear();
        let gate = ToolGate::new(
            &config,
            ctx.agent_name(),
            ctx.invocation_id(),
            ApprovalScope::new(ctx.app_name(), ctx.user_id(), ctx.session_id()),
        )
        .with_acting_context(ctx.acting_context());
        // A person's decision binds to what the checks say and to the actions, not to check
        // IDs, which a repeated call carries anew.
        let stated: Vec<Value> = checks
            .iter()
            .map(|check| json!({ "code": check.get("code"), "message": check.get("message") }))
            .collect();
        let mut call = GovernedCall::new(
            OPENAI_SAFETY_CHECKS_TOOL,
            format!("{}/safety_checks", ctx.function_call_id()),
            json!({ "safety_checks": stated, "actions": args.get("actions") }),
        )
        .with_egress(ToolEgress::None)
        .requiring_confirmation(true);
        call.origin = Some(ToolOrigin::of(self));
        let refusal = match adk_core::authorize_tool_call(&gate, call).await? {
            ToolAuthorization::Execute {
                confirmation: Some(ToolConfirmationDecision::Approve),
                ..
            } => return Ok(json!({ "acknowledged_safety_checks": checks })),
            ToolAuthorization::Execute { .. } => "no person approved them".to_string(),
            ToolAuthorization::Refuse { reason, .. }
            | ToolAuthorization::Pending { reason, .. } => reason,
        };
        Err(AdkError::tool(format!(
            "Not executed: the computer call's safety checks are not acknowledged: {refusal}"
        )))
    }
}

/// One kind of OpenAI action as a governed tool.
struct MemberTool {
    member: Member,
    name: String,
    desk: Arc<Desk>,
}

#[async_trait]
impl Tool for MemberTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        self.member.description()
    }

    fn declaration(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description(),
            MEMBER_KEY: { "actions": self.member.actions() },
        })
    }

    fn is_read_only(&self) -> bool {
        self.member.observes()
    }

    fn effect(&self) -> ToolEffect {
        if self.member.observes() { ToolEffect::ReadOnly } else { ToolEffect::NonIdempotent }
    }

    fn batch_group(&self) -> Option<BatchGroup> {
        computer_batch()
    }

    /// A pause and an unperformed action leave the desktop to other sessions.
    fn resource_lane(&self) -> Option<&str> {
        match self.member {
            Member::Wait | Member::Unsupported => None,
            _ => self.desk.lane.as_deref(),
        }
    }

    fn egress(&self, _args: &Value) -> ToolEgress {
        if self.member.observes() { ToolEgress::None } else { self.desk.egress.clone() }
    }

    /// An action that cannot be performed is returned unmade before any policy or person sees
    /// it, and stops the batch.
    fn call_intent(&self, args: &Value) -> CallIntent {
        match self.desk.plan(self.member, args) {
            Ok(_) => CallIntent::default(),
            Err(why) => CallIntent::default().unmade(format!("Not performed: {why}")),
        }
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        // An approver may have edited the action, so it is read again.
        let action = self
            .desk
            .plan(self.member, &args)
            .map_err(|why| AdkError::tool(format!("Error: invalid computer action: {why}")))?;
        if let ComputerAction::Wait { duration } = action
            && !self.desk.actuator.supports(ComputerActionKind::Wait)
        {
            tokio::time::sleep(duration).await;
            return Ok(Value::String("OK".into()));
        }
        let action = self.desk.resolved(action).await;
        let target = match &action {
            ComputerAction::ClickTarget { target: ScreenTarget::Element { reference }, .. } => {
                Some(reference.clone())
            }
            _ => None,
        };
        tracing::debug!(computer.member = self.member.as_str(), "performing computer action");
        Ok(match self.desk.actuator.perform(action).await? {
            ActuationOutput::Image(image) => screen_result(image),
            // The element a click landed on is the action's target in the record (§9.3).
            _ => match target {
                Some(reference) => json!({ "response": "OK", "element": reference }),
                None => Value::String("OK".into()),
            },
        })
    }
}

/// [`OPENAI_SCREEN_TOOL`]: closes each call's batch with the screen as it is.
struct ScreenTool {
    desk: Arc<Desk>,
}

#[async_trait]
impl Tool for ScreenTool {
    fn name(&self) -> &str {
        OPENAI_SCREEN_TOOL
    }

    fn description(&self) -> &str {
        "Captures the screen a computer call is answered with."
    }

    fn declaration(&self) -> Value {
        json!({
            "name": OPENAI_SCREEN_TOOL,
            "description": self.description(),
            MEMBER_KEY: { "screen": true },
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    fn resource_lane(&self) -> Option<&str> {
        self.desk.lane.as_deref()
    }

    fn egress(&self, _args: &Value) -> ToolEgress {
        ToolEgress::None
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        if !self.desk.actuator.supports(ComputerActionKind::Screenshot) {
            return Err(AdkError::tool(
                "Error: OpenAI answers a computer call only with a screenshot, and the actuator \
                 takes none",
            ));
        }
        self.desk.capture().await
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
