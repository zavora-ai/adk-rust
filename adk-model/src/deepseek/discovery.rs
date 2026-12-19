//! DeepSeek discovery and account endpoints: `GET /models` and `GET /user/balance`.

use std::time::Duration;

use adk_core::AdkError;
use serde::{Deserialize, Deserializer};

use super::client::DeepSeekClient;
use super::config::DEEPSEEK_API_BASE;
use super::files::read_json;

/// Total time a discovery or balance call may take.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

/// One model `GET /models` lists. Fields the API leaves out read as `None` or empty.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct DeepSeekModelInfo {
    /// The model ID, such as `deepseek-flash`.
    pub id: String,
    /// The most tokens a request may carry.
    #[serde(default)]
    pub context_window: Option<u64>,
    /// The most output tokens one response may carry, thinking included.
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    /// Input modalities, such as `text` and `image`.
    #[serde(default)]
    pub input_modalities: Vec<String>,
    /// Output modalities.
    #[serde(default)]
    pub output_modalities: Vec<String>,
    /// The reasoning efforts the model takes.
    #[serde(default)]
    pub effort: Option<DeepSeekEffortInfo>,
    /// How the model behaves on the other protocols DeepSeek serves.
    #[serde(default)]
    pub api_capabilities: Option<DeepSeekApiCapabilities>,
}

/// The reasoning efforts one model takes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct DeepSeekEffortInfo {
    /// The levels the model accepts, such as `low`, `high` and `max`.
    #[serde(default)]
    pub supported_levels: Vec<String>,
    /// The level a request without one runs at.
    #[serde(default)]
    pub default_level: Option<String>,
}

/// A model's behaviour on the protocols beside Chat Completions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct DeepSeekApiCapabilities {
    /// The Anthropic Messages endpoint.
    #[serde(default)]
    pub anthropic_messages: Option<DeepSeekMessagesCapabilities>,
}

/// How the Anthropic Messages endpoint takes changes inside a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct DeepSeekMessagesCapabilities {
    /// Where a changed system prompt may go, such as `in-history` or `leading-only`.
    #[serde(default)]
    pub system_prompt_update: Option<String>,
    /// How the tool list may change, such as `addition-only` or `leading-only`.
    #[serde(default)]
    pub tool_update: Option<String>,
}

/// The account balance `GET /user/balance` reports.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct DeepSeekBalance {
    /// Whether the balance covers API calls.
    pub is_available: bool,
    /// The balance in each currency.
    #[serde(default)]
    pub balance_infos: Vec<DeepSeekBalanceInfo>,
}

/// The balance in one currency, as the decimal strings DeepSeek reports.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct DeepSeekBalanceInfo {
    /// The currency, such as `CNY` or `USD`.
    pub currency: String,
    /// Granted plus topped-up balance.
    #[serde(deserialize_with = "decimal")]
    pub total_balance: String,
    /// Balance granted by DeepSeek.
    #[serde(deserialize_with = "decimal")]
    pub granted_balance: String,
    /// Balance the account paid for.
    #[serde(deserialize_with = "decimal")]
    pub topped_up_balance: String,
}

/// A decimal amount sent as a string or a number, kept as its text.
fn decimal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(text) => Ok(text),
        serde_json::Value::Number(number) => Ok(number.to_string()),
        other => Err(serde::de::Error::custom(format!("expected a decimal amount, found {other}"))),
    }
}

#[derive(Deserialize)]
struct ModelList {
    #[serde(default)]
    data: Vec<DeepSeekModelInfo>,
}

impl DeepSeekClient {
    /// The models the API serves, with their limits, modalities and effort levels
    /// (`GET /models`).
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig};
    ///
    /// # async fn run() -> adk_core::Result<()> {
    /// let client = DeepSeekClient::new(DeepSeekConfig::v4_flash("sk-key"))?;
    /// for model in client.list_models().await? {
    ///     tracing::info!(model.id = %model.id, model.context = ?model.context_window, "served");
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `model.deepseek.api_error` on rejection and `model.deepseek.invalid_response`
    /// for a body this client cannot read.
    pub async fn list_models(&self) -> Result<Vec<DeepSeekModelInfo>, AdkError> {
        let request = self
            .client
            .get(format!("{}/models", self.account_base()))
            .bearer_auth(&self.config.api_key)
            .timeout(DISCOVERY_TIMEOUT);
        let list: ModelList = read_json(request).await?;
        Ok(list.data)
    }

    /// The account balance, a pre-flight funding check (`GET /user/balance`); an empty
    /// balance otherwise surfaces as HTTP 402 on the next call.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_model::deepseek::{DeepSeekClient, DeepSeekConfig};
    ///
    /// # async fn run() -> adk_core::Result<()> {
    /// let client = DeepSeekClient::new(DeepSeekConfig::v4_flash("sk-key"))?;
    /// let balance = client.balance().await?;
    /// if !balance.is_available {
    ///     tracing::warn!("the DeepSeek balance does not cover API calls");
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `model.deepseek.api_error` on rejection and `model.deepseek.invalid_response`
    /// for a body this client cannot read.
    pub async fn balance(&self) -> Result<DeepSeekBalance, AdkError> {
        let request = self
            .client
            .get(format!("{}/user/balance", self.account_base()))
            .bearer_auth(&self.config.api_key)
            .timeout(DISCOVERY_TIMEOUT);
        read_json(request).await
    }

    /// The configured base URL, else the main API host, which serves these endpoints in beta
    /// mode too.
    fn account_base(&self) -> &str {
        self.config.base_url.as_deref().unwrap_or(DEEPSEEK_API_BASE).trim_end_matches('/')
    }
}
