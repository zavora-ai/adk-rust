//! Configuration from the environment. Every value has a default except the provider keys.

use std::path::PathBuf;

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct Config {
    pub addr: String,
    pub data_dir: PathBuf,
    /// The ADK-Rust checkout Zarvis reviews, read-only.
    pub repo_dir: PathBuf,
    pub anthropic_key: String,
    pub openai_key: Option<String>,
    /// The deep mind: conversation, project synthesis, sprint planning and reviews.
    pub deep_model: String,
    /// Team members doing research and analysis.
    pub team_model: String,
    pub voice_model: String,
    pub voice: String,
    pub maintainer_token: String,
    pub mission_enabled: bool,
    pub mission_daily_usd: f64,
    pub sprint_every_hours: i64,
    pub signup_credits: i64,
    pub proposals_per_day: i64,
    pub comments_per_day: i64,
    pub max_body_chars: usize,
    pub github_token: Option<String>,
    pub github_repo: String,
    pub secure_cookies: bool,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn num<T: std::str::FromStr>(name: &str, default: T) -> T {
    var(name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let data_dir = PathBuf::from(var("ZARVIS_DATA").unwrap_or_else(|| "data".into()));
        std::fs::create_dir_all(&data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
        let maintainer_token = match var("ZARVIS_MAINTAINER_TOKEN") {
            Some(t) => t,
            None => maintainer_token_file(&data_dir)?,
        };
        let repo_dir = PathBuf::from(var("ZARVIS_REPO").unwrap_or_else(|| "../..".into()));
        let repo_dir = repo_dir.canonicalize().with_context(|| {
            format!("ZARVIS_REPO {} does not exist; point it at an ADK-Rust checkout", repo_dir.display())
        })?;
        Ok(Self {
            addr: var("ZARVIS_ADDR").unwrap_or_else(|| "127.0.0.1:8790".into()),
            data_dir,
            repo_dir,
            anthropic_key: var("ANTHROPIC_API_KEY")
                .context("ANTHROPIC_API_KEY is not set; Zarvis's deep mind runs on Claude")?,
            openai_key: var("OPENAI_API_KEY"),
            deep_model: var("ZARVIS_DEEP_MODEL").unwrap_or_else(|| "claude-fable-5-2".into()),
            team_model: var("ZARVIS_TEAM_MODEL").unwrap_or_else(|| "claude-sonnet-5-5".into()),
            voice_model: var("ZARVIS_VOICE_MODEL").unwrap_or_else(|| "gpt-live-1.1".into()),
            voice: var("ZARVIS_VOICE").unwrap_or_else(|| "marin".into()),
            maintainer_token,
            mission_enabled: var("ZARVIS_MISSION").map(|v| v != "off").unwrap_or(true),
            mission_daily_usd: num("ZARVIS_MISSION_DAILY_USD", 15.0),
            sprint_every_hours: num("ZARVIS_SPRINT_EVERY_HOURS", 12),
            signup_credits: num("ZARVIS_SIGNUP_CREDITS", 500),
            proposals_per_day: num("ZARVIS_PROPOSALS_PER_DAY", 5),
            comments_per_day: num("ZARVIS_COMMENTS_PER_DAY", 20),
            max_body_chars: num("ZARVIS_MAX_BODY_CHARS", 4000),
            github_token: var("ZARVIS_GITHUB_TOKEN"),
            github_repo: var("ZARVIS_GITHUB_REPO").unwrap_or_else(|| "zavora-ai/adk-rust".into()),
            secure_cookies: var("ZARVIS_SECURE_COOKIES").map(|v| v == "1" || v == "true").unwrap_or(false),
        })
    }
}

/// Without `ZARVIS_MAINTAINER_TOKEN`, a random token is kept in an owner-only file in the data directory.
fn maintainer_token_file(data_dir: &std::path::Path) -> Result<String> {
    let path = data_dir.join("maintainer-token");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let existing = existing.trim().to_string();
        if !existing.is_empty() {
            return Ok(existing);
        }
    }
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    std::fs::write(&path, &token).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(token)
}
