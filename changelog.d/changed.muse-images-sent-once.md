- **Muse Images requests are sent once and bounded in time** (`adk-model`): every
  `MuseImagesClient` request has a ten-minute total timeout, where 3.0 set only an idle timeout.
  A generation or edit is sent again only when the connection never opened or Meta answered
  429, no longer after a 5xx or a timeout, which could bill a second generation. When a sent
  request's answer is lost or cannot be read, `generate` and `edit` commit the requested image
  count and return a non-retryable error carrying the call's receipt under
  `details.metadata["receipts"]`, where 3.0 released the spend hold. `MuseImagesClient::new`
  replaces an Ember model with `muse-image-1.0`, as it does a Spark one.
- **Muse refuses a forced tool choice** (`adk-model`): a `tool_choice` in `extensions["muse"]`
  other than `"auto"` is refused with `model.unsupported_config` before sending, on Chat
  Completions and in Responses mode, where 3.0 sent it.
