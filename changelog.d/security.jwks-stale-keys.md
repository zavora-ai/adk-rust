- **`JwksCache` refreshes when its interval passes** (`adk-auth`, `sso` feature): a cached key
  was served forever, so a key its issuer withdrew kept passing. A new key is now fetched
  after 30 seconds instead of half the interval, and an issuer outage keeps the cached keys.
