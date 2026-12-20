//! Middleware for integrating access control with adk-core.
//!
//! This module provides a `ProtectedTool` wrapper that enforces permissions
//! before tool execution and optionally logs audit events.

use crate::audit::{AuditEvent, AuditFailureMode, AuditOutcome, AuditSink, record_decision};
use crate::{AccessControl, Permission};
use adk_core::{Result, Tool, ToolContext};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;

macro_rules! impl_protected_tool {
    ($wrapper:ident<$generic:ident>, $self_ident:ident => $inner:expr) => {
        #[async_trait]
        impl<$generic: Tool + Send + Sync> Tool for $wrapper<$generic> {
            fn name(&self) -> &str {
                let $self_ident = self;
                ($inner).name()
            }

            fn description(&self) -> &str {
                let $self_ident = self;
                ($inner).description()
            }

            fn enhanced_description(&self) -> String {
                let $self_ident = self;
                ($inner).enhanced_description()
            }

            fn is_long_running(&self) -> bool {
                let $self_ident = self;
                ($inner).is_long_running()
            }

            fn parameters_schema(&self) -> Option<Value> {
                let $self_ident = self;
                ($inner).parameters_schema()
            }

            fn response_schema(&self) -> Option<Value> {
                let $self_ident = self;
                ($inner).response_schema()
            }

            fn required_scopes(&self) -> &[&str] {
                let $self_ident = self;
                ($inner).required_scopes()
            }

            fn effect(&self) -> adk_core::ToolEffect {
                let $self_ident = self;
                ($inner).effect()
            }

            fn effect_class(&self) -> adk_core::EffectClass {
                let $self_ident = self;
                ($inner).effect_class()
            }

            fn call_intent(&self, args: &Value) -> adk_core::CallIntent {
                let $self_ident = self;
                ($inner).call_intent(args)
            }

            fn requires_confirmation(&self, args: &Value) -> bool {
                let $self_ident = self;
                ($inner).requires_confirmation(args)
            }

            fn resource_lane(&self) -> Option<&str> {
                let $self_ident = self;
                ($inner).resource_lane()
            }

            fn egress(&self, args: &Value) -> adk_core::egress::ToolEgress {
                let $self_ident = self;
                ($inner).egress(args)
            }

            fn approval_evidence(&self, args: &Value) -> Vec<adk_core::Evidence> {
                let $self_ident = self;
                ($inner).approval_evidence(args)
            }

            fn batch_group(&self) -> Option<adk_core::BatchGroup> {
                let $self_ident = self;
                ($inner).batch_group()
            }

            fn annotations(&self) -> Option<&Value> {
                let $self_ident = self;
                ($inner).annotations()
            }

            fn origin(&self) -> &str {
                let $self_ident = self;
                ($inner).origin()
            }

            fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
                let $self_ident = self;
                ($inner).timeout_override()
            }

            fn declaration(&self) -> Value {
                let $self_ident = self;
                ($inner).declaration()
            }

            fn is_builtin(&self) -> bool {
                let $self_ident = self;
                ($inner).is_builtin()
            }

            fn is_read_only(&self) -> bool {
                let $self_ident = self;
                ($inner).is_read_only()
            }

            fn is_concurrency_safe(&self) -> bool {
                let $self_ident = self;
                ($inner).is_concurrency_safe()
            }

            fn is_agent_delegation(&self) -> bool {
                let $self_ident = self;
                ($inner).is_agent_delegation()
            }

            async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
                let $self_ident = self;
                execute_protected_tool(
                    ($inner),
                    self.access_control.as_ref(),
                    self.audit_sink.as_ref(),
                    self.audit_failure_mode,
                    ctx,
                    args,
                )
                .await
            }
        }
    };
    ($wrapper:ty, $self_ident:ident => $inner:expr) => {
        #[async_trait]
        impl Tool for $wrapper {
            fn name(&self) -> &str {
                let $self_ident = self;
                ($inner).name()
            }

            fn description(&self) -> &str {
                let $self_ident = self;
                ($inner).description()
            }

            fn enhanced_description(&self) -> String {
                let $self_ident = self;
                ($inner).enhanced_description()
            }

            fn is_long_running(&self) -> bool {
                let $self_ident = self;
                ($inner).is_long_running()
            }

            fn parameters_schema(&self) -> Option<Value> {
                let $self_ident = self;
                ($inner).parameters_schema()
            }

            fn response_schema(&self) -> Option<Value> {
                let $self_ident = self;
                ($inner).response_schema()
            }

            fn required_scopes(&self) -> &[&str] {
                let $self_ident = self;
                ($inner).required_scopes()
            }

            fn effect(&self) -> adk_core::ToolEffect {
                let $self_ident = self;
                ($inner).effect()
            }

            fn effect_class(&self) -> adk_core::EffectClass {
                let $self_ident = self;
                ($inner).effect_class()
            }

            fn call_intent(&self, args: &Value) -> adk_core::CallIntent {
                let $self_ident = self;
                ($inner).call_intent(args)
            }

            fn requires_confirmation(&self, args: &Value) -> bool {
                let $self_ident = self;
                ($inner).requires_confirmation(args)
            }

            fn resource_lane(&self) -> Option<&str> {
                let $self_ident = self;
                ($inner).resource_lane()
            }

            fn egress(&self, args: &Value) -> adk_core::egress::ToolEgress {
                let $self_ident = self;
                ($inner).egress(args)
            }

            fn approval_evidence(&self, args: &Value) -> Vec<adk_core::Evidence> {
                let $self_ident = self;
                ($inner).approval_evidence(args)
            }

            fn batch_group(&self) -> Option<adk_core::BatchGroup> {
                let $self_ident = self;
                ($inner).batch_group()
            }

            fn annotations(&self) -> Option<&Value> {
                let $self_ident = self;
                ($inner).annotations()
            }

            fn origin(&self) -> &str {
                let $self_ident = self;
                ($inner).origin()
            }

            fn timeout_override(&self) -> Option<Option<std::time::Duration>> {
                let $self_ident = self;
                ($inner).timeout_override()
            }

            fn declaration(&self) -> Value {
                let $self_ident = self;
                ($inner).declaration()
            }

            fn is_builtin(&self) -> bool {
                let $self_ident = self;
                ($inner).is_builtin()
            }

            fn is_read_only(&self) -> bool {
                let $self_ident = self;
                ($inner).is_read_only()
            }

            fn is_concurrency_safe(&self) -> bool {
                let $self_ident = self;
                ($inner).is_concurrency_safe()
            }

            fn is_agent_delegation(&self) -> bool {
                let $self_ident = self;
                ($inner).is_agent_delegation()
            }

            async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
                let $self_ident = self;
                execute_protected_tool(
                    ($inner),
                    self.access_control.as_ref(),
                    self.audit_sink.as_ref(),
                    self.audit_failure_mode,
                    ctx,
                    args,
                )
                .await
            }
        }
    };
}

/// A tool wrapper that enforces access control and optionally logs audit events.
///
/// Wraps any tool and checks permissions before execution. With an audit sink, a call
/// whose decision the sink fails to record is refused
/// ([`AuditFailureMode::Block`], the default); see
/// [`with_audit_failure_mode`](Self::with_audit_failure_mode).
///
/// # Example
///
/// ```rust,ignore
/// use adk_auth::{AccessControl, ProtectedTool, Permission, Role};
/// use std::sync::Arc;
///
/// let ac = AccessControl::builder()
///     .role(Role::new("user").allow(Permission::Tool("search".into())))
///     .build()?;
///
/// let protected_search = ProtectedTool::new(search_tool, Arc::new(ac));
/// ```
pub struct ProtectedTool<T: Tool> {
    inner: T,
    access_control: Arc<AccessControl>,
    audit_sink: Option<Arc<dyn AuditSink>>,
    audit_failure_mode: AuditFailureMode,
}

async fn authorize_tool_access(
    tool_name: &str,
    access_control: &AccessControl,
    audit_sink: Option<&Arc<dyn AuditSink>>,
    audit_failure_mode: AuditFailureMode,
    ctx: &Arc<dyn ToolContext>,
) -> Result<()> {
    let permission = Permission::Tool(tool_name.to_string());
    let check_result = access_control.check(ctx.user_id(), &permission);

    let recorded = match audit_sink {
        Some(sink) => {
            let outcome =
                if check_result.is_ok() { AuditOutcome::Allowed } else { AuditOutcome::Denied };
            let event = AuditEvent::tool_access(ctx.user_id(), tool_name, outcome)
                .with_session(ctx.session_id())
                .with_acting_context(&ctx.acting_context());
            record_decision(sink.as_ref(), event, audit_failure_mode, tool_name).await
        }
        None => Ok(()),
    };

    check_result.map_err(|err| {
        // The model is told the call was refused and which permission it needed.
        let mut details = adk_core::ErrorDetails::default();
        details.metadata.insert("permission".to_string(), Value::String(err.permission.clone()));
        adk_core::AdkError::new(
            adk_core::ErrorComponent::Tool,
            adk_core::ErrorCategory::Forbidden,
            adk_core::TOOL_PERMISSION_DENIED_CODE,
            err.to_string(),
        )
        .with_details(details)
    })?;
    recorded
}

async fn execute_protected_tool(
    inner: &dyn Tool,
    access_control: &AccessControl,
    audit_sink: Option<&Arc<dyn AuditSink>>,
    audit_failure_mode: AuditFailureMode,
    ctx: Arc<dyn ToolContext>,
    args: Value,
) -> Result<Value> {
    authorize_tool_access(inner.name(), access_control, audit_sink, audit_failure_mode, &ctx)
        .await?;
    inner.execute(ctx, args).await
}

impl<T: Tool> ProtectedTool<T> {
    /// Create a new protected tool.
    pub fn new(tool: T, access_control: Arc<AccessControl>) -> Self {
        Self {
            inner: tool,
            access_control,
            audit_sink: None,
            audit_failure_mode: AuditFailureMode::default(),
        }
    }

    /// Create a new protected tool with audit logging.
    ///
    /// A call whose decision `audit_sink` fails to record is refused; use
    /// [`with_audit_failure_mode`](Self::with_audit_failure_mode) to change that.
    pub fn with_audit(
        tool: T,
        access_control: Arc<AccessControl>,
        audit_sink: Arc<dyn AuditSink>,
    ) -> Self {
        Self {
            inner: tool,
            access_control,
            audit_sink: Some(audit_sink),
            audit_failure_mode: AuditFailureMode::default(),
        }
    }

    /// Sets what happens when the audit sink fails to record a decision.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_auth::{AuditFailureMode, ProtectedTool};
    ///
    /// let tool = ProtectedTool::with_audit(search, access_control, sink)
    ///     .with_audit_failure_mode(AuditFailureMode::Warn);
    /// ```
    pub fn with_audit_failure_mode(mut self, mode: AuditFailureMode) -> Self {
        self.audit_failure_mode = mode;
        self
    }
}

impl_protected_tool!(ProtectedTool<T>, wrapper => &wrapper.inner);

/// Extension trait for easily wrapping tools with access control.
pub trait ToolExt: Tool + Sized {
    /// Wrap this tool with access control.
    fn with_access_control(self, ac: Arc<AccessControl>) -> ProtectedTool<Self> {
        ProtectedTool::new(self, ac)
    }

    /// Wrap this tool with access control and audit logging.
    fn with_access_control_and_audit(
        self,
        ac: Arc<AccessControl>,
        audit: Arc<dyn AuditSink>,
    ) -> ProtectedTool<Self> {
        ProtectedTool::with_audit(self, ac, audit)
    }
}

impl<T: Tool> ToolExt for T {}

/// A collection of auth utilities for integrating with ADK.
pub struct AuthMiddleware {
    access_control: Arc<AccessControl>,
    audit_sink: Option<Arc<dyn AuditSink>>,
    audit_failure_mode: AuditFailureMode,
}

impl AuthMiddleware {
    /// Create a new auth middleware.
    pub fn new(access_control: AccessControl) -> Self {
        Self {
            access_control: Arc::new(access_control),
            audit_sink: None,
            audit_failure_mode: AuditFailureMode::default(),
        }
    }

    /// Create a new auth middleware with audit logging.
    ///
    /// Tools it protects refuse a call whose decision the sink fails to record; use
    /// [`with_audit_failure_mode`](Self::with_audit_failure_mode) to change that.
    pub fn with_audit(access_control: AccessControl, audit_sink: impl AuditSink + 'static) -> Self {
        Self {
            access_control: Arc::new(access_control),
            audit_sink: Some(Arc::new(audit_sink)),
            audit_failure_mode: AuditFailureMode::default(),
        }
    }

    /// Sets what tools protected from now on do when the audit sink fails.
    pub fn with_audit_failure_mode(mut self, mode: AuditFailureMode) -> Self {
        self.audit_failure_mode = mode;
        self
    }

    /// Get a reference to the access control.
    pub fn access_control(&self) -> &AccessControl {
        &self.access_control
    }

    /// Wrap a tool with access control.
    pub fn protect<T: Tool>(&self, tool: T) -> ProtectedTool<T> {
        match &self.audit_sink {
            Some(sink) => {
                ProtectedTool::with_audit(tool, self.access_control.clone(), sink.clone())
            }
            None => ProtectedTool::new(tool, self.access_control.clone()),
        }
        .with_audit_failure_mode(self.audit_failure_mode)
    }

    /// Wrap multiple tools with access control.
    pub fn protect_all(&self, tools: Vec<Arc<dyn Tool>>) -> Vec<Arc<dyn Tool>> {
        tools
            .into_iter()
            .map(|t| {
                let protected = match &self.audit_sink {
                    Some(sink) => {
                        ProtectedToolDyn::with_audit(t, self.access_control.clone(), sink.clone())
                    }
                    None => ProtectedToolDyn::new(t, self.access_control.clone()),
                }
                .with_audit_failure_mode(self.audit_failure_mode);
                Arc::new(protected) as Arc<dyn Tool>
            })
            .collect()
    }
}

/// Dynamic version of [`ProtectedTool`] for `Arc<dyn Tool>`.
pub struct ProtectedToolDyn {
    inner: Arc<dyn Tool>,
    access_control: Arc<AccessControl>,
    audit_sink: Option<Arc<dyn AuditSink>>,
    audit_failure_mode: AuditFailureMode,
}

impl ProtectedToolDyn {
    /// Create a new protected dynamic tool.
    pub fn new(tool: Arc<dyn Tool>, access_control: Arc<AccessControl>) -> Self {
        Self {
            inner: tool,
            access_control,
            audit_sink: None,
            audit_failure_mode: AuditFailureMode::default(),
        }
    }

    /// Create a new protected dynamic tool with audit logging.
    ///
    /// A call whose decision `audit_sink` fails to record is refused; use
    /// [`with_audit_failure_mode`](Self::with_audit_failure_mode) to change that.
    pub fn with_audit(
        tool: Arc<dyn Tool>,
        access_control: Arc<AccessControl>,
        audit_sink: Arc<dyn AuditSink>,
    ) -> Self {
        Self {
            inner: tool,
            access_control,
            audit_sink: Some(audit_sink),
            audit_failure_mode: AuditFailureMode::default(),
        }
    }

    /// Sets what happens when the audit sink fails to record a decision.
    pub fn with_audit_failure_mode(mut self, mode: AuditFailureMode) -> Self {
        self.audit_failure_mode = mode;
        self
    }
}

impl_protected_tool!(ProtectedToolDyn, wrapper => wrapper.inner.as_ref());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;

    // Mock tool for testing
    struct MockTool {
        name: String,
    }

    impl MockTool {
        fn new(name: &str) -> Self {
            Self { name: name.to_string() }
        }
    }

    #[async_trait]
    impl Tool for MockTool {
        fn name(&self) -> &str {
            &self.name
        }

        fn description(&self) -> &str {
            "Mock tool"
        }

        async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
            Ok(serde_json::json!({"result": "success"}))
        }
    }

    #[test]
    fn test_tool_ext() {
        let ac = AccessControl::builder()
            .role(Role::new("user").allow(Permission::Tool("mock".into())))
            .build()
            .unwrap();

        let tool = MockTool::new("mock");
        let protected = tool.with_access_control(Arc::new(ac));

        assert_eq!(protected.name(), "mock");
        assert_eq!(protected.description(), "Mock tool");
    }
}
