//! Bearer-token credentials for the Anthropic client.

use std::borrow::Cow;

use adk_anthropic::Anthropic;
use adk_core::AdkError;
use async_trait::async_trait;

/// Supplies the bearer token of each Anthropic request, for credentials that expire.
///
/// [`AnthropicClient::with_token_provider`](super::AnthropicClient::with_token_provider)
/// asks for a token before every HTTP attempt, retries included, and sends it as
/// `Authorization: Bearer <token>` without `x-api-key`. Cache the token and refresh it
/// inside [`token`](Self::token) when it nears expiry.
///
/// # Example
///
/// ```
/// use adk_core::AdkError;
/// use adk_model::anthropic::AnthropicTokenProvider;
/// use async_trait::async_trait;
/// use tokio::sync::RwLock;
///
/// struct Refreshing {
///     current: RwLock<String>,
/// }
///
/// #[async_trait]
/// impl AnthropicTokenProvider for Refreshing {
///     async fn token(&self) -> Result<String, AdkError> {
///         // Refresh here when the cached token nears expiry.
///         Ok(self.current.read().await.clone())
///     }
/// }
/// ```
#[async_trait]
pub trait AnthropicTokenProvider: Send + Sync {
    /// Returns the bearer token to send now.
    ///
    /// # Errors
    ///
    /// An error fails the request before anything is sent and reaches the caller unchanged.
    async fn token(&self) -> Result<String, AdkError>;
}

/// `client`, authorized with `provider`'s current token when one is set.
pub(super) async fn authorize<'a>(
    client: &'a Anthropic,
    provider: Option<&dyn AnthropicTokenProvider>,
) -> Result<Cow<'a, Anthropic>, AdkError> {
    let Some(provider) = provider else {
        return Ok(Cow::Borrowed(client));
    };
    let token = provider.token().await?;
    client
        .clone()
        .with_auth_token(token)
        .map(Cow::Owned)
        .map_err(super::client::convert_anthropic_error)
}
