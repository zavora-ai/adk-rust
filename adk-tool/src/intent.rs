//! Intent and hidden arguments (spec 3.8 §7.11, V-I10).
//!
//! [`IntentTool`] wraps a tool so the model states why it makes each call and what the call
//! does to the world, and so arguments reserved for a person never reach the tool from a
//! model. The intent arguments reach the run's policy and approval requests with the call's
//! arguments, and the run's audit trail in a record of their own; the wrapped tool never sees
//! them.

use std::collections::BTreeSet;
use std::sync::Arc;

use adk_core::audit_log::{
    AuditActor, AuditRecordDraft, AuditRecordKind, AuditRecordOutcome, AuditTrail,
};
use adk_core::{EffectClass, Result, Tool, ToolContext, ToolEffect};
use async_trait::async_trait;
use serde_json::{Value, json};

/// The [`AuditRecordKind::Other`] name of the records an [`IntentTool`] writes.
pub const INTENT_AUDIT_KIND: &str = "tool_intent";

/// A tool that asks the model for its intent and keeps hidden arguments from it.
///
/// | Setting | The model sees | What happens to a call |
/// |---------|----------------|------------------------|
/// | [`with_intent`](Self::with_intent) | Two required arguments: `why`, a sentence, and `effect`, an [`EffectClass`] | The policy and any approval request see `why` and `effect`; the wrapped tool runs without them |
/// | [`hide`](Self::hide) | The tool's parameters without the hidden ones | A call that sets one is returned unmade: the tool does not run, and the model reads a `not_run` result with a note instead of an error |
///
/// A declared effect only ever raises a call's class: a policy reads it with
/// [`DeclaredIntent::from_args`] and takes [`EffectClass::raised_by`] of the tool's own
/// [`effect_class`](Tool::effect_class). When the
/// run has an [audit trail](adk_core::RunConfig::audit), each call with intent and each call
/// returned unmade adds a record of kind [`INTENT_AUDIT_KIND`] with the declared and effective
/// classes and a digest of `why`; records carry digests, never the arguments.
///
/// A hidden argument set to `null` counts as not set and is removed before the tool runs.
/// Hide only optional arguments: a hidden argument leaves the schema's `required` list, so a
/// tool that needs it fails every call. A tool whose own parameters already name `why` or
/// `effect` keeps them, and `with_intent` leaves it unchanged with a warning.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
///
/// use adk_tool::{FunctionTool, IntentTool, Tool};
/// use schemars::JsonSchema;
/// use serde::{Deserialize, Serialize};
/// use serde_json::json;
///
/// #[derive(Serialize, Deserialize, JsonSchema)]
/// struct DeleteArgs {
///     path: String,
///     #[serde(default)]
///     force: bool,
/// }
///
/// let delete = FunctionTool::new("delete_file", "Deletes a file", |_ctx, args| async move {
///     Ok(json!({ "deleted": args["path"] }))
/// })
/// .with_parameters_schema::<DeleteArgs>();
///
/// let tool = IntentTool::wrap(Arc::new(delete)).with_intent().hide(["force"]);
/// let schema = tool.parameters_schema().unwrap();
/// assert!(schema["properties"].get("force").is_none());
/// assert_eq!(schema["required"], json!(["path", "why", "effect"]));
/// ```
pub struct IntentTool {
    inner: Arc<dyn Tool>,
    intent: bool,
    hidden: BTreeSet<String>,
    schema: Option<Value>,
}

impl std::fmt::Debug for IntentTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntentTool")
            .field("tool", &self.inner.name())
            .field("intent", &self.intent)
            .field("hidden", &self.hidden)
            .finish()
    }
}

impl IntentTool {
    /// The argument that carries why the model makes the call.
    pub const WHY: &'static str = "why";
    /// The argument that carries the [`EffectClass`] the model declares for the call.
    pub const EFFECT: &'static str = "effect";

    /// Wraps `tool` without intent or hidden arguments; it behaves as `tool` until
    /// [`with_intent`](Self::with_intent) or [`hide`](Self::hide) is set.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::sync::Arc;
    ///
    /// use adk_tool::{ExitLoopTool, IntentTool, Tool};
    ///
    /// let tool = IntentTool::wrap(Arc::new(ExitLoopTool::new()));
    /// assert_eq!(tool.name(), "exit_loop");
    /// assert!(!tool.has_intent());
    /// ```
    pub fn wrap(tool: Arc<dyn Tool>) -> Self {
        let schema = tool.parameters_schema();
        Self { inner: tool, intent: false, hidden: BTreeSet::new(), schema }
    }

    /// Adds the required `why` and `effect` arguments to the tool's parameters.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::sync::Arc;
    ///
    /// use adk_tool::{ExitLoopTool, IntentTool, Tool};
    ///
    /// let tool = IntentTool::wrap(Arc::new(ExitLoopTool::new())).with_intent();
    /// let schema = tool.parameters_schema().unwrap();
    /// assert_eq!(schema["properties"]["effect"]["enum"][0], "read");
    /// assert!(tool.has_intent());
    /// ```
    #[must_use]
    pub fn with_intent(mut self) -> Self {
        let own = self.inner.parameters_schema();
        let properties = own.as_ref().and_then(|schema| schema.get("properties"));
        if let Some(taken) = [Self::WHY, Self::EFFECT]
            .into_iter()
            .find(|name| properties.is_some_and(|properties| properties.get(name).is_some()))
        {
            tracing::warn!(
                tool.name = %self.inner.name(),
                tool.argument = taken,
                "the tool already declares this argument; intent arguments not added"
            );
            return self;
        }
        self.intent = true;
        self.rebuild();
        self
    }

    /// Hides `names` from the model: they leave the tool's parameters, and a call that sets
    /// one is returned unmade.
    ///
    /// Nothing sets a hidden argument through a call: `execute` answers a call that sets one
    /// `not_run` even when an approver's edit added it, so the wrapped tool always runs on its
    /// own default. Names are top-level argument keys; a key nested inside an object argument
    /// is not hidden.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::sync::Arc;
    ///
    /// use adk_tool::{ExitLoopTool, IntentTool};
    ///
    /// let tool = IntentTool::wrap(Arc::new(ExitLoopTool::new())).hide(["force", "dry_run"]);
    /// assert_eq!(tool.hidden().collect::<Vec<_>>(), ["dry_run", "force"]);
    /// ```
    #[must_use]
    pub fn hide<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.hidden.extend(names.into_iter().map(Into::into));
        self.rebuild();
        self
    }

    /// Whether the model is asked for `why` and `effect`.
    pub fn has_intent(&self) -> bool {
        self.intent
    }

    /// The hidden argument names, in order.
    pub fn hidden(&self) -> impl Iterator<Item = &str> {
        self.hidden.iter().map(String::as_str)
    }

    /// The wrapped tool.
    pub fn inner(&self) -> &Arc<dyn Tool> {
        &self.inner
    }

    fn rebuild(&mut self) {
        let mut schema = match self.inner.parameters_schema() {
            Some(schema) => schema,
            None if self.intent => json!({ "type": "object" }),
            None => {
                self.schema = None;
                return;
            }
        };
        if let Some(object) = schema.as_object_mut() {
            if let Some(Value::Object(properties)) = object.get_mut("properties") {
                properties.retain(|name, _| !self.hidden.contains(name));
            }
            if let Some(Value::Array(required)) = object.get_mut("required") {
                required
                    .retain(|name| name.as_str().is_none_or(|name| !self.hidden.contains(name)));
            }
            if self.intent {
                let classes: Vec<&str> =
                    EffectClass::ALL.iter().map(|class| class.as_str()).collect();
                let properties = object.entry("properties").or_insert_with(|| json!({}));
                if let Some(properties) = properties.as_object_mut() {
                    properties.insert(
                        Self::WHY.into(),
                        json!({
                            "type": "string",
                            "description": "Why this call is needed, in one sentence."
                        }),
                    );
                    properties.insert(
                        Self::EFFECT.into(),
                        json!({
                            "type": "string",
                            "enum": classes,
                            "description": "What this call does to the world: read, write_local \
                                (changes the user's own data), execute (runs code), \
                                schedule_with_others, send_external, publish_public, financial \
                                (moves money), delete, system_change (settings, software or \
                                accounts), or other."
                        }),
                    );
                }
                let required = object.entry("required").or_insert_with(|| json!([]));
                if let Some(required) = required.as_array_mut() {
                    required.extend([json!(Self::WHY), json!(Self::EFFECT)]);
                }
            }
        }
        self.schema = Some(schema);
    }

    /// The hidden arguments `args` sets to a value; `null` counts as not set.
    fn hidden_set<'a>(&'a self, args: &Value) -> Vec<&'a str> {
        self.hidden().filter(|name| args.get(*name).is_some_and(|value| !value.is_null())).collect()
    }

    /// What the model reads for a call that sets the hidden arguments `set`.
    fn hidden_note(&self, set: &[&str]) -> String {
        let names = set.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ");
        format!(
            "not run: {names} of `{}` can be set only by a person, not by the model. The call \
             was not made; call the tool again without it.",
            self.inner.name()
        )
    }

    /// `args` as the wrapped tool receives them: without the intent and hidden arguments.
    fn strip(&self, mut args: Value) -> Value {
        if let Some(object) = args.as_object_mut() {
            if self.intent {
                object.remove(Self::WHY);
                object.remove(Self::EFFECT);
            }
            object.retain(|name, _| !self.hidden.contains(name));
        }
        args
    }

    /// Writes `draft` to the run's audit trail, when it has one.
    async fn record(
        &self,
        ctx: &dyn ToolContext,
        args: &Value,
        build: impl FnOnce(AuditRecordDraft, &AuditTrail) -> AuditRecordDraft,
    ) -> Result<()> {
        let Some(trail) = ctx.run_config().and_then(|config| config.audit.clone()) else {
            return Ok(());
        };
        let draft = AuditRecordDraft::new(
            AuditRecordKind::Other(INTENT_AUDIT_KIND.into()),
            self.inner.name(),
        )
        .actor(AuditActor::new(&ctx.acting_context(), ctx.invocation_id()))
        .args_digest(trail.digest(args))
        .ext("functionCallId", json!(ctx.function_call_id()))
        .ext("effectClass", json!(self.inner.effect_class()));
        trail.record(build(draft, &trail)).await
    }
}

/// The intent a call's arguments declare through an [`IntentTool`]'s `why` and `effect`.
///
/// # Example
///
/// ```rust
/// use adk_core::EffectClass;
/// use adk_tool::DeclaredIntent;
/// use serde_json::json;
///
/// let intent = DeclaredIntent::from_args(&json!({
///     "to": "ana@example.com",
///     "why": "The user asked to send the invoice",
///     "effect": "send_external",
/// }));
/// assert_eq!(intent.effect, Some(EffectClass::SendExternal));
///
/// // A declaration only raises the tool's own class.
/// assert_eq!(EffectClass::WriteLocal.raised_by(intent.effect), EffectClass::SendExternal);
///
/// // An effect that names no class reads as the gravest.
/// let unknown = DeclaredIntent::from_args(&json!({ "effect": "harmless" }));
/// assert_eq!(unknown.effect, Some(EffectClass::Other));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeclaredIntent {
    /// Why the model makes the call, as it stated it.
    pub why: Option<String>,
    /// The class the model declared; a value that names no class reads as
    /// [`EffectClass::Other`], so it is never lighter than intended.
    pub effect: Option<EffectClass>,
}

impl DeclaredIntent {
    /// Reads the `why` and `effect` arguments of `args`; absent or `null` ones are `None`.
    pub fn from_args(args: &Value) -> Self {
        let why = args.get(IntentTool::WHY).and_then(Value::as_str).map(str::to_string);
        let effect = match args.get(IntentTool::EFFECT) {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value.as_str().and_then(|name| name.parse().ok()).unwrap_or(EffectClass::Other),
            ),
        };
        Self { why, effect }
    }
}

#[async_trait]
impl Tool for IntentTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn declaration(&self) -> Value {
        let mut declaration = self.inner.declaration();
        if (self.intent || !self.hidden.is_empty())
            && let (Some(object), Some(schema)) = (declaration.as_object_mut(), &self.schema)
        {
            object.insert("parameters".into(), schema.clone());
        }
        declaration
    }

    fn enhanced_description(&self) -> String {
        self.inner.enhanced_description()
    }

    fn is_long_running(&self) -> bool {
        self.inner.is_long_running()
    }

    fn is_builtin(&self) -> bool {
        self.inner.is_builtin()
    }

    fn parameters_schema(&self) -> Option<Value> {
        self.schema.clone()
    }

    fn response_schema(&self) -> Option<Value> {
        self.inner.response_schema()
    }

    fn annotations(&self) -> Option<&Value> {
        self.inner.annotations()
    }

    fn origin(&self) -> &str {
        self.inner.origin()
    }

    fn required_scopes(&self) -> &[&str] {
        self.inner.required_scopes()
    }

    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    fn effect(&self) -> ToolEffect {
        self.inner.effect()
    }

    fn effect_class(&self) -> EffectClass {
        self.inner.effect_class()
    }

    fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
        self.inner.timeout_override()
    }

    fn resource_lane(&self) -> Option<&str> {
        self.inner.resource_lane()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    fn batch_group(&self) -> Option<adk_core::BatchGroup> {
        self.inner.batch_group()
    }

    fn is_agent_delegation(&self) -> bool {
        self.inner.is_agent_delegation()
    }

    fn egress(&self, args: &Value) -> adk_core::egress::ToolEgress {
        self.inner.egress(&self.strip(args.clone()))
    }

    fn approval_evidence(&self, args: &Value) -> Vec<adk_core::Evidence> {
        self.inner.approval_evidence(&self.strip(args.clone()))
    }

    fn requires_confirmation(&self, args: &Value) -> bool {
        self.inner.requires_confirmation(&self.strip(args.clone()))
    }

    /// The declared `effect`, when intent is on, raised by any the wrapped tool declares; and
    /// a note returning the call unmade when it sets a hidden argument, so the governed path
    /// answers it before the policy is asked.
    fn call_intent(&self, args: &Value) -> adk_core::CallIntent {
        let inner = self.inner.call_intent(&self.strip(args.clone()));
        let declared = if self.intent { DeclaredIntent::from_args(args).effect } else { None };
        let declared_effect = match (inner.declared_effect, declared) {
            (Some(inner), declared) => Some(inner.raised_by(declared)),
            (None, declared) => declared,
        };
        let mut intent = inner.clone().with_declared_effect(declared_effect);
        let set = self.hidden_set(args);
        if !set.is_empty() {
            intent = intent.unmade(self.hidden_note(&set));
        }
        intent
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        let set = self.hidden_set(&args);
        if !set.is_empty() {
            tracing::warn!(
                tool.name = %self.inner.name(),
                tool.hidden_arguments = ?set,
                "call sets a hidden argument; returned unmade"
            );
            // The call does not run either way, and the trail logs a record it cannot write.
            let _ = self
                .record(ctx.as_ref(), &args, |draft, _| {
                    draft.outcome(AuditRecordOutcome::NotRun).ext("hiddenArguments", json!(set))
                })
                .await;
            return Ok(json!({ "status": "not_run", "note": self.hidden_note(&set) }));
        }

        let intent = if self.intent { Some(DeclaredIntent::from_args(&args)) } else { None };
        let args = self.strip(args);
        if let Some(intent) = intent {
            let class = self.inner.effect_class();
            self.record(ctx.as_ref(), &args, |draft, trail| {
                let why = intent.why.map(|why| trail.digest(&Value::String(why)));
                draft
                    .ext("declaredEffect", json!(intent.effect))
                    .ext("effectiveEffect", json!(class.raised_by(intent.effect)))
                    .ext("whyDigest", json!(why))
            })
            .await?;
        }
        self.inner.execute(ctx, args).await
    }
}
