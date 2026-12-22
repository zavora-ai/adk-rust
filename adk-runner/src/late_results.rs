//! Late results of long-running tool calls (spec 3.8 §7.6 step 7).

use crate::Runner;
use adk_core::{
    AdkError, AdkIdentity, AppName, Content, ErrorCategory, ErrorComponent, EventStream, Part,
    PendingToolResult, Result, SessionId, UserId,
};
use futures::StreamExt;
use serde_json::Value;

/// The error code [`Runner::deliver_tool_result`] returns when the call has no pending answer.
pub const DELIVER_NOT_PENDING_CODE: &str = "agent.deliver_tool_result.not_pending";

/// The error code [`Runner::deliver_tool_result`] returns when a turn runs on the session, a
/// delivery included.
pub const DELIVER_SESSION_BUSY_CODE: &str = "agent.deliver_tool_result.session_busy";

/// The error code [`Runner::deliver_tool_result`] returns when the agent that made the call is
/// not in the runner's agent tree.
pub const DELIVER_NO_AGENT_CODE: &str = "agent.deliver_tool_result.no_agent";

impl Runner {
    /// Delivers the result of a long-running tool call that answered as pending, and runs the
    /// agent that made the call on it.
    ///
    /// `LlmAgent` records the answer of a long-running tool that says its call is still
    /// running ([`PendingToolResult::running_answer`]) as a [`PendingToolResult`], and the turn
    /// goes on. The result arrives here, under the call's ID, as the session's next message: a
    /// function response with the call's ID and tool name ([`PendingToolResult::complete`]),
    /// which takes the pending answer's place in every later turn. A model with async tools
    /// receives it as the output of the original call; any other model reads it as the call's
    /// answer, as a late answer to a long-running call reads in 3.0.
    ///
    /// | Step | Delivery |
    /// |------|----------|
    /// | Claim | The session is claimed in the runner's [`SessionActivity`](crate::SessionActivity) in one step, so of two concurrent deliveries exactly one goes on, and none starts while a turn runs on the session |
    /// | Screen | The issuing agent's [`Agent::screen_late_tool_result`](adk_core::Agent::screen_late_tool_result) — `LlmAgent`'s tool guardrails — screens the result before it is saved |
    /// | Run | The agent that made the call runs on it, when it can be resumed directly; otherwise the agent the next message goes to |
    ///
    /// # Errors
    ///
    /// | Code | When |
    /// |------|------|
    /// | [`DELIVER_NOT_PENDING_CODE`] | The session's latest answer to `call_id` is not pending: no such call, or its result was already delivered |
    /// | [`DELIVER_SESSION_BUSY_CODE`] | A turn runs on the session — the run that made the call, another delivery, or any other run; deliver once it ends |
    /// | [`DELIVER_NO_AGENT_CODE`] | The agent that made the call is not in the runner's agent tree |
    /// | [`LATE_RESULT_NOT_SCREENED_CODE`](adk_core::LATE_RESULT_NOT_SCREENED_CODE) | The agent does not implement [`Agent::screen_late_tool_result`](adk_core::Agent::screen_late_tool_result), such as a wrapper that does not delegate it; nothing is saved and the call stays pending |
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
        // Held until the delivery's run ends, so no second delivery or run interleaves with it.
        let Some(claim) = self.session_activity().try_enter(identity.clone()) else {
            tracing::info!(
                session.id = %session_id,
                tool.call_id = call_id,
                "a turn runs on the session; the tool result is not delivered"
            );
            return Err(AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::Conflict,
                DELIVER_SESSION_BUSY_CODE,
                format!(
                    "session '{session_id}' has a turn running, so the result of the call \
                     '{call_id}' is not delivered now; deliver it again once the turn ends"
                ),
            ));
        };
        let session = self.session_service().get_for_identity(&identity).await?;
        let events: Vec<_> = session
            .events()
            .all()
            .into_iter()
            .filter(|event| !event.llm_response.partial)
            .collect();
        // The latest answer to the call decides: a delivered result follows its pending answer.
        let latest = events.iter().rev().find_map(|event| {
            let content = event.llm_response.content.as_ref()?;
            content
                .parts
                .iter()
                .rfind(|part| {
                    matches!(part, Part::FunctionResponse { id: Some(id), .. } if id == call_id)
                })
                .map(|part| (event.author.clone(), part.clone()))
        });
        let Some((issuer, pending)) =
            latest.and_then(|(author, part)| Some((author, PendingToolResult::from_part(&part)?)))
        else {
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
        let Some(agent) = Self::find_agent(&self.root_agent(), &issuer) else {
            return Err(AdkError::new(
                ErrorComponent::Agent,
                ErrorCategory::NotFound,
                DELIVER_NO_AGENT_CODE,
                format!(
                    "the call '{call_id}' was made by agent '{issuer}', which is not in this \
                     runner's agent tree, so its result cannot be screened or delivered to it"
                ),
            ));
        };
        let args = events
            .iter()
            .filter_map(|event| event.llm_response.content.as_ref())
            .flat_map(|content| &content.parts)
            .find_map(|part| match part {
                Part::FunctionCall { id: Some(id), args, .. } if id == call_id => {
                    Some(args.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        let result = agent.screen_late_tool_result(&pending.name, &args, result).await?;
        tracing::info!(
            session.id = %session_id,
            tool.name = %pending.name,
            tool.call_id = call_id,
            agent.name = %issuer,
            "delivering a long-running tool's result"
        );
        let content = Content { role: "user".to_string(), parts: vec![pending.complete(result)] };
        let events = self
            .start_invocation(user_id, session_id, content, None, Some(issuer))
            .await?
            .into_events();
        Ok(Box::pin(events.map(move |event| {
            let _claim = &claim;
            event
        })))
    }
}
