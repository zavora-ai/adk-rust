- **OpenAI webhook deliveries are checked the way OpenAI signs them** (`adk-server`,
  `openai-webhooks`): the handler read a hex HMAC of the body from `x-openai-signature`, a
  header OpenAI does not send, and a signature without a timestamp could be replayed
  indefinitely. It now verifies `webhook-id`, `webhook-timestamp` and `webhook-signature` over
  the raw body, refuses a delivery signed more than five minutes from the local clock, and
  broadcasts a `webhook-id` once. `OpenAIWebhookConfig`'s `Debug` output redacts the secret.

- **A PNG held as evidence cannot make a crop allocate without bound** (`adk-surface`, `web`):
  cropping or covering an image decoded a frame of whatever size the PNG header declared. An
  image of more than 40 million pixels is refused before it is decoded, and pixel offsets are
  computed in `usize`.

- **The AWP beacon's 2 KiB limit applies while the body is read** (`adk-server`, `awp`): a
  larger body was buffered up to the server's body limit before it was refused.

- **vite 6.4.5** (`adk-surface` web tooling): clears GHSA-8g5g-mxqh-grgj in the development
  server. The committed bundle is unchanged.
