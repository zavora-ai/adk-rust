//! Late results of long-running tool calls (spec 3.8 §7.6 step 7).

use crate::Runner;
use adk_core::{
    AdkError, AdkIdentity, AppName, Content, ErrorCategory, ErrorComponent, EventStream, Part,
    PendingToolResult, Result, SessionId, UserId,
};
use serde_json::Value;

/// The error code [`Runner::deliver_tool_result`] returns when the call has no pending answer.
pub const DELIVER_NOT_PENDING_CODE: &str = "agent.deliver_tool_result.not_pending";

impl Runner {
    /// Delivers the result of a long-running tool call that answered as pending, and runs the
    /// agent on it.
    ///
    /// `LlmAgent` records the immediate answer of a long-running tool as a
    /// [`PendingToolResult`], and the turn goes on. The result arrives here, under the call's
    /// ID, as the session's next message: a function response with the call's ID and tool
    /// name ([`PendingToolResult::complete`]). A model with async tools receives it as the
    /// output of the original call; any other model reads it as the call's answer, as a late
    /// answer to a long-running call reads in 3.0.
    ///
    /// Deliver once the run that made the call has finished; a delivery during that run
    /// starts a second run on the session.
    ///
    /// # Errors
    ///
    /// | Code | When |
    /// |------|------|
    /// | [`DELIVER_NOT_PENDING_CODE`] | The session's latest answer to `call_id` is not pending: no such call, or its result was already delivered |
    /// | The session's or the run's code | The session cannot be read, or the run cannot start |
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_core::{SessionId, UserId};
    /// use serde_json::json;
    ///
    /// let mut events = runner
    ///     .deliver_tool_result(
    ///         UserId::try_from("alice")?,
    ///         SessionId::try_from("session-1")?,
    ///         "call_7",
    ///         json!({ "url": "https://example.com/video.mp4" }),
    ///     )
    ///     .await?;
    /// ```
    pub async fn deliver_tool_result(
        &self,
        user_id: UserId,
        session_id: SessionId,
        call_id: &str,
        result: Value,
    ) -> Result<EventStream> {
        let identity = AdkIdentity::new(
            AppName::try_from(self.app_name())?,
            user_id.clone(),
            session_id.clone(),
        );
        let session = self.session_service().get_for_identity(&identity).await?;
        // The latest answer to the call decides: a delivered result follows its pending answer.
        let latest = session
            .events()
            .all()
            .into_iter()
            .filter(|event| !event.llm_response.partial)
            .filter_map(|event| event.llm_response.content)
            .flat_map(|content| content.parts)
            .rfind(
                |part| matches!(part, Part::FunctionResponse { id: Some(id), .. } if id == call_id),
            );
        let Some(pending) = latest.as_ref().and_then(PendingToolResult::from_part) else {
            tracing::debug!(
                session.id = %session_id,
                tool.call_id = call_id,
                "no pending answer to deliver a tool result to"
            );
            return Err(AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::NotFound,
                DELIVER_NOT_PENDING_CODE,
                format!(
                    "session '{session_id}' has no pending answer to the call '{call_id}': the \
                     call is not a long-running tool's, or its result was already delivered"
                ),
            ));
        };
        tracing::info!(
            session.id = %session_id,
            tool.name = %pending.name,
            tool.call_id = call_id,
            "delivering a long-running tool's result"
        );
        let content = Content { role: "user".to_string(), parts: vec![pending.complete(result)] };
        self.run(user_id, session_id, content).await
    }
}
