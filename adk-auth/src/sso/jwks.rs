//! JWKS (JSON Web Key Set) caching.

#[cfg(feature = "sso")]
use dashmap::DashMap;
#[cfg(feature = "sso")]
use jsonwebtoken::DecodingKey;
#[cfg(feature = "sso")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "sso")]
use std::time::Duration;
#[cfg(feature = "sso")]
use tokio::sync::Mutex;

use super::TokenError;

/// Cached JWKS keys for token validation.
///
/// Automatically refreshes keys when:
/// - Cache is empty
/// - Refresh interval has passed, so a key its issuer withdrew stops being accepted
/// - A key ID is requested but not found (key rotation), at most once every 30 seconds
///
/// When a refresh of a loaded cache fails, the cached keys stay in use and the next refresh
/// waits 30 seconds, so an issuer's outage does not refuse every token.
///
/// A refresh gives up after [`JwksCache::DEFAULT_REQUEST_TIMEOUT`] (connect timeout 5
/// seconds), so an endpoint that never answers fails the validation instead of holding
/// it and every other refresh waiting on the refresh lock. Override the client with
/// [`with_http_client`](Self::with_http_client).
#[cfg(feature = "sso")]
pub struct JwksCache {
    /// Cached decoding keys by key ID (kid).
    keys: DashMap<String, DecodingKey>,
    /// JWKS endpoint URL.
    jwks_uri: String,
    /// Last successful refresh (Unix seconds); zero until the cache is loaded.
    last_refresh: AtomicU64,
    /// Last finished refresh, successful or not (Unix seconds).
    last_attempt: AtomicU64,
    /// Shortest time between two refreshes of a loaded cache.
    cooldown: Duration,
    /// Refresh interval.
    refresh_interval: Duration,
    /// Maximum number of keys to cache from a JWKS response.
    max_keys: usize,
    /// Ensures only one refresh runs at a time.
    refresh_lock: Mutex<()>,
    /// HTTP client.
    client: reqwest::Client,
}

#[cfg(feature = "sso")]
impl JwksCache {
    /// Longest time one JWKS request may take by default: 10 seconds.
    pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

    /// Shortest time between two refreshes of a loaded cache: 30 seconds. Tokens that name
    /// made-up key IDs cannot make the cache fetch more often than this.
    const REFRESH_COOLDOWN: Duration = Duration::from_secs(30);

    /// Create a new JWKS cache.
    pub fn new(jwks_uri: impl Into<String>) -> Self {
        Self {
            keys: DashMap::new(),
            jwks_uri: jwks_uri.into(),
            last_refresh: AtomicU64::new(0),
            last_attempt: AtomicU64::new(0),
            cooldown: Self::REFRESH_COOLDOWN,
            refresh_interval: Duration::from_secs(3600), // 1 hour
            max_keys: 100,
            refresh_lock: Mutex::new(()),
            client: crate::http::client(Self::DEFAULT_REQUEST_TIMEOUT),
        }
    }

    /// Fetch keys with `client`, for example one with other timeouts or a proxy.
    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    /// Create with custom refresh interval.
    pub fn with_refresh_interval(mut self, interval: Duration) -> Self {
        self.refresh_interval = interval;
        self
    }

    /// Create with a custom maximum number of cached keys.
    pub fn with_max_keys(mut self, max_keys: usize) -> Self {
        self.max_keys = max_keys.max(1);
        self
    }

    /// Get a decoding key by key ID, refreshing the cache if needed.
    ///
    /// Crate-private so the JWT library's key type stays out of the public API.
    pub(crate) async fn get_key(&self, kid: &str) -> Result<DecodingKey, TokenError> {
        // Cloned out, so no map guard is held across the refresh.
        let cached = self.keys.get(kid).map(|key| key.clone());
        match cached {
            Some(key) if !self.is_stale() => return Ok(key),
            Some(key) => {
                if let Err(error) = self.refresh().await {
                    tracing::warn!(
                        jwks.uri = %self.jwks_uri,
                        error = %error,
                        "jwks refresh failed, keeping the cached keys"
                    );
                    return Ok(key);
                }
            }
            // Key not found, try refreshing
            None => self.refresh().await?,
        }

        // Check again after refresh
        self.keys
            .get(kid)
            .map(|k| k.clone())
            .ok_or_else(|| TokenError::KeyNotFound(kid.to_string()))
    }

    /// Whether the refresh interval has passed since the keys were last fetched.
    fn is_stale(&self) -> bool {
        let age = unix_now().saturating_sub(self.last_refresh.load(Ordering::Relaxed));
        age >= self.refresh_interval.as_secs()
    }

    /// Whether a loaded cache was refreshed too recently to refresh again. A cache that never
    /// loaded always tries, so a failed first fetch is reported and retried.
    fn cooling_down(&self) -> bool {
        let cooldown = self.cooldown.min(self.refresh_interval / 2);
        self.last_refresh.load(Ordering::Relaxed) > 0
            && unix_now().saturating_sub(self.last_attempt.load(Ordering::Relaxed))
                < cooldown.as_secs()
    }

    /// Refresh the JWKS cache, unless it was refreshed moments ago.
    pub async fn refresh(&self) -> Result<(), TokenError> {
        if self.cooling_down() {
            return Ok(());
        }

        let _refresh_guard = self.refresh_lock.lock().await;
        // Another caller may have refreshed while this one waited.
        if self.cooling_down() {
            return Ok(());
        }

        let fetched = self.fetch().await;
        self.last_attempt.store(unix_now(), Ordering::Relaxed);
        fetched
    }

    /// Fetches the key set and replaces the cached keys.
    async fn fetch(&self) -> Result<(), TokenError> {
        tracing::debug!(jwks.uri = %self.jwks_uri, "fetching jwks");

        let response = self
            .client
            .get(&self.jwks_uri)
            .send()
            .await?
            .error_for_status()
            .map_err(|e| TokenError::JwksFetchError(e.to_string()))?;

        let jwks: Jwks =
            response.json().await.map_err(|e| TokenError::JwksParseError(e.to_string()))?;

        // Clear old keys and add new ones
        let total_keys = jwks.keys.len();
        self.keys.clear();
        for key in jwks.keys.into_iter().take(self.max_keys) {
            if let Some(kid) = &key.kid
                && let Ok(decoding_key) = key.to_decoding_key()
            {
                self.keys.insert(kid.clone(), decoding_key);
            }
        }

        if total_keys > self.max_keys {
            tracing::warn!(
                jwks.uri = %self.jwks_uri,
                jwks.keys_total = total_keys,
                jwks.keys_cached = self.max_keys,
                "jwks response exceeded cache key limit"
            );
        }

        self.last_refresh.store(unix_now(), Ordering::Relaxed);
        tracing::debug!(jwks.keys_cached = self.keys.len(), "jwks cache refreshed");

        Ok(())
    }

    /// Get the number of cached keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Check if cache is empty.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// The current time in Unix seconds; zero if the clock is set before 1970.
#[cfg(feature = "sso")]
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// JWKS response structure.
#[cfg(feature = "sso")]
#[derive(Debug, serde::Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

/// Individual JWK (JSON Web Key).
#[cfg(feature = "sso")]
#[derive(Debug, serde::Deserialize)]
#[allow(dead_code)]
struct Jwk {
    /// Key type (RSA, EC, etc.)
    kty: String,
    /// Key ID
    kid: Option<String>,
    /// Algorithm
    alg: Option<String>,
    /// Key use (sig, enc)
    #[serde(rename = "use")]
    use_: Option<String>,
    /// RSA modulus
    n: Option<String>,
    /// RSA exponent
    e: Option<String>,
    /// EC x coordinate
    x: Option<String>,
    /// EC y coordinate
    y: Option<String>,
    /// EC curve
    crv: Option<String>,
}

#[cfg(feature = "sso")]
impl Jwk {
    fn to_decoding_key(&self) -> Result<DecodingKey, TokenError> {
        match self.kty.as_str() {
            "RSA" => {
                let n = self
                    .n
                    .as_ref()
                    .ok_or_else(|| TokenError::JwksParseError("Missing 'n' in RSA key".into()))?;
                let e = self
                    .e
                    .as_ref()
                    .ok_or_else(|| TokenError::JwksParseError("Missing 'e' in RSA key".into()))?;
                DecodingKey::from_rsa_components(n, e)
                    .map_err(|e| TokenError::JwksParseError(e.to_string()))
            }
            "EC" => {
                let x = self
                    .x
                    .as_ref()
                    .ok_or_else(|| TokenError::JwksParseError("Missing 'x' in EC key".into()))?;
                let y = self
                    .y
                    .as_ref()
                    .ok_or_else(|| TokenError::JwksParseError("Missing 'y' in EC key".into()))?;
                DecodingKey::from_ec_components(x, y)
                    .map_err(|e| TokenError::JwksParseError(e.to_string()))
            }
            _ => Err(TokenError::UnsupportedAlgorithm(self.kty.clone())),
        }
    }
}

// Stub for when SSO is not enabled
#[cfg(not(feature = "sso"))]
pub struct JwksCache;

#[cfg(not(feature = "sso"))]
impl JwksCache {
    pub fn new(_jwks_uri: impl Into<String>) -> Self {
        Self
    }
}

#[cfg(all(test, feature = "sso"))]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_jwks_endpoint_that_never_answers_fails_the_refresh() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/jwks", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let cache = JwksCache::new(uri);

        let refreshed =
            tokio::time::timeout(JwksCache::DEFAULT_REQUEST_TIMEOUT * 4, cache.refresh()).await;
        assert!(refreshed.expect("the refresh gives up on its own").is_err());
        // The refresh lock is free again.
        assert!(cache.refresh_lock.try_lock().is_ok());
    }

    /// An issuer that serves the key IDs in `kids`, or a 500 while there are none.
    async fn issuer(kids: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/jwks", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.read(&mut [0u8; 4096]).await;
                let kids = kids.lock().unwrap().clone();
                let status = if kids.is_empty() { "500 Down" } else { "200 OK" };
                let keys: Vec<_> = kids
                    .iter()
                    .map(|kid| serde_json::json!({"kty": "RSA", "kid": kid, "n": "AQAB", "e": "AQAB"}))
                    .collect();
                let body = serde_json::json!({ "keys": keys }).to_string();
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        uri
    }

    /// Makes the cached keys `age` old, with no recent attempt.
    fn age(cache: &JwksCache, age: Duration) {
        let then = unix_now() - age.as_secs();
        cache.last_refresh.store(then, Ordering::Relaxed);
        cache.last_attempt.store(then, Ordering::Relaxed);
    }

    #[tokio::test]
    async fn a_withdrawn_key_is_refused_once_the_refresh_interval_passes() {
        let kids = std::sync::Arc::new(std::sync::Mutex::new(vec!["old"]));
        let cache = JwksCache::new(issuer(kids.clone()).await);
        assert!(cache.get_key("old").await.is_ok());

        *kids.lock().unwrap() = vec!["new"];
        assert!(cache.get_key("old").await.is_ok(), "fresh keys are served from the cache");
        age(&cache, Duration::from_secs(3600));
        assert!(matches!(cache.get_key("old").await, Err(TokenError::KeyNotFound(_))));
        assert!(cache.get_key("new").await.is_ok());
    }

    #[tokio::test]
    async fn a_rotated_key_is_fetched_after_the_cooldown_not_half_the_interval() {
        let kids = std::sync::Arc::new(std::sync::Mutex::new(vec!["old"]));
        let cache = JwksCache::new(issuer(kids.clone()).await);
        assert!(cache.get_key("old").await.is_ok());

        *kids.lock().unwrap() = vec!["old", "new"];
        assert!(cache.get_key("new").await.is_err(), "made-up key IDs do not cause a fetch each");
        age(&cache, JwksCache::REFRESH_COOLDOWN);
        assert!(cache.get_key("new").await.is_ok());
    }

    #[tokio::test]
    async fn an_issuer_outage_keeps_the_cached_keys() {
        let kids = std::sync::Arc::new(std::sync::Mutex::new(vec!["old"]));
        let cache = JwksCache::new(issuer(kids.clone()).await);
        assert!(cache.get_key("old").await.is_ok());

        kids.lock().unwrap().clear();
        age(&cache, Duration::from_secs(7200));
        assert!(cache.get_key("old").await.is_ok());
        assert!(cache.cooling_down(), "the next token does not wait on the issuer again");

        // A cache that never loaded reports the failure instead of an unknown key.
        let empty = JwksCache::new(issuer(kids).await);
        assert!(matches!(empty.get_key("old").await, Err(TokenError::JwksFetchError(_))));
    }
}
