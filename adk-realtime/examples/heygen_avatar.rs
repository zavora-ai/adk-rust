//! What an agent configured with the HeyGen avatar gets.
//!
//! HeyGen has retired the streaming avatar API this provider uses, so the provider refuses a
//! session and says what replaces it. An agent then goes on with audio alone.
//!
//! ```bash
//! cargo run -p adk-realtime --features heygen-avatar --example heygen_avatar
//! ```

use adk_realtime::avatar::heygen::{HeyGenConfig, HeyGenProvider};
use adk_realtime::avatar::{AvatarConfig, AvatarProvider, AvatarProviderKind};

#[tokio::main]
async fn main() {
    let provider = HeyGenProvider::new(HeyGenConfig::new("unused"));
    let config = AvatarConfig {
        source_url: "avatar_id".to_string(),
        lip_sync: None,
        rendering: None,
        provider: Some(AvatarProviderKind::HeyGen),
    };

    match provider.start_session(&config).await {
        Ok(session) => println!("session {} opened", session.session_id),
        Err(refusal) => println!("{refusal}"),
    }
}
