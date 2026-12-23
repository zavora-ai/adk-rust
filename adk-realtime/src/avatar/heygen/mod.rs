//! HeyGen avatar provider for `adk-realtime`, for an API HeyGen has retired.
//!
//! > **Important:** HeyGen retired Interactive Avatar, whose streaming API
//! > (`api.heygen.com/v1/streaming.*`) this provider was written for, on 31 March 2026.
//! > [`HeyGenProvider`] opens no session: `start_session` returns an error that says so. An
//! > agent that has it goes on with audio alone.
//!
//! Its successor is [LiveAvatar](https://docs.liveavatar.com), a separate service with its own
//! host, API keys and session flow, which this crate does not implement. HeyGen's
//! [migration guide](https://docs.liveavatar.com/docs/interactive-avatar-migration-guide)
//! describes the change. To use it, implement [`AvatarProvider`]: LiveAvatar's LITE mode takes
//! the agent's own speech as PCM16 at 24 kHz, the format the agent hands to
//! [`send_audio`](AvatarProvider::send_audio).
//!
//! # Feature Flag
//!
//! This module requires the **`heygen-avatar`** Cargo feature.

pub mod api;
pub mod config;

pub use config::{HeyGenConfig, HeyGenQuality};

use async_trait::async_trait;

use super::types::AvatarSessionInfo;
use super::{AvatarProvider, AvatarResult};
use crate::error::RealtimeError;

/// HeyGen streaming avatar provider, whose API HeyGen has retired.
///
/// Every session is refused with an error that names the replacement; see the
/// [module documentation](self).
pub struct HeyGenProvider {
    config: HeyGenConfig,
}

impl std::fmt::Debug for HeyGenProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeyGenProvider").field("config", &self.config).finish()
    }
}

impl HeyGenProvider {
    /// Create a new `HeyGenProvider` with the given configuration.
    ///
    /// # Panics
    ///
    /// Panics if `api_base_url` does not use HTTPS (cleartext transport
    /// would expose API keys and session data).
    pub fn new(config: HeyGenConfig) -> Self {
        assert!(
            config.api_base_url.starts_with("https://"),
            "heygen: api_base_url must use https:// for secure transport, got: {}",
            config.api_base_url
        );
        Self { config }
    }
}

/// The answer to everything that needs a session.
fn retired() -> RealtimeError {
    RealtimeError::config(
        "heygen: HeyGen has retired the streaming avatar API this provider uses, so no session \
         can be opened. Its successor is LiveAvatar, with its own API keys \
         (https://docs.liveavatar.com/docs/interactive-avatar-migration-guide): implement \
         AvatarProvider for it, or remove the avatar from the agent",
    )
}

#[async_trait]
impl AvatarProvider for HeyGenProvider {
    fn name(&self) -> &str {
        "heygen"
    }

    async fn start_session(
        &self,
        _config: &super::config::AvatarConfig,
    ) -> AvatarResult<AvatarSessionInfo> {
        Err(retired())
    }

    async fn send_audio(&self, _session_id: &str, _audio: &[u8]) -> AvatarResult<()> {
        Err(retired())
    }

    async fn keep_alive(&self, _session_id: &str) -> AvatarResult<()> {
        Err(retired())
    }

    async fn stop_session(&self, _session_id: &str) -> AvatarResult<()> {
        Ok(())
    }

    async fn is_active(&self, _session_id: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avatar::{AvatarConfig, AvatarProviderKind};

    #[tokio::test]
    async fn a_session_is_refused_with_the_replacement() {
        let provider = HeyGenProvider::new(HeyGenConfig::new("key"));
        let config = AvatarConfig {
            source_url: "avatar".to_string(),
            lip_sync: None,
            rendering: None,
            provider: Some(AvatarProviderKind::HeyGen),
        };
        let refusal = provider.start_session(&config).await.unwrap_err().to_string();
        assert!(refusal.contains("retired") && refusal.contains("liveavatar.com"), "{refusal}");
        assert!(!provider.is_active("session").await);
        provider.stop_session("session").await.unwrap();
    }
}
