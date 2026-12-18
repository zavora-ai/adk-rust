- **Fast mode no longer accepts Claude Opus 4.8** (`adk-model`, `adk-anthropic`): Anthropic
  removed it on 2026-11-30, so `with_fast_mode(true)` on `claude-opus-4-8` fails with
  `model.anthropic.fast_mode_unsupported` before sending; the pricing and configuration docs and
  the `fast_mode` example name Opus 5.5, Fable 5.2, Mythos 5.2 and Opus 5.
- **Claude lifecycles follow Anthropic's retirements** (`adk-model`): `claude-sonnet-4-5` and
  its dated snapshot are `Retired` as of 2026-11-30, so `validate_model_selection` rejects them
  in favour of `claude-sonnet-5-5`; `claude-opus-4-5` and `claude-opus-4-5-20251101` are
  `Deprecated` with a 2027-01-22 shutdown and `claude-opus-5-5` as the replacement.
- **The Messages request limit is 128 MB on the first-party API** (`adk-anthropic`): text plus
  base64 media is held to 128 MB when the base URL is `api.anthropic.com` and to 32 MB on any
  other base URL, so a first-party request between 32 MB and 128 MB no longer fails validation
  before sending.
- **Memory store calls send `agent-memory-2026-07-22`** (`adk-anthropic`): `ManagedAgentsClient`
  memory store, memory and memory-version calls send that beta header in place of
  `managed-agents-2026-04-01`, which the API answers with 400 when both are sent.
