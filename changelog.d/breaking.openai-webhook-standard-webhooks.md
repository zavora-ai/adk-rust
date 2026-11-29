- **The OpenAI webhook handler verifies Standard Webhooks deliveries** (`adk-server`,
  `openai-webhooks`): `OpenAIWebhookHandler::new` returns `Result<Self, WebhookError>` and
  refuses a secret that is not `whsec_`-prefixed or bare base64.
  `OpenAIWebhookHandler::validate_signature` is removed; `verify(&WebhookHeaders, body)`
  replaces it, and `with_verifier` takes a `WebhookVerifier` for a rotating secret or another
  tolerance. See the [migration guide](docs/official_docs/migration/2.x-to-3.0.md#adk-server).
