- **Mistral requests follow Mistral's chat schema** (`adk-model`): `OpenAICompatible` with
  provider `mistral` sends `max_tokens` and `random_seed` instead of `max_completion_tokens` and
  `seed`, and no `stream_options`, none of which Mistral's schema accepts. Streamed usage is read
  from the final chunk, where Mistral sends it. Other providers send the same fields as before.
- **Reasoning replies from Mistral keep their answer** (`adk-model`): `content` returned as a list
  of `thinking` and `text` chunks, in a reply or in stream deltas, becomes `Part::Thinking`, with
  its signature, and the reply text, in order. A reasoning model's reply no longer comes back
  empty, and a stream no longer loses its thinking and its first answer fragment.
- **Mistral thinking is replayed** (`adk-model`): the new `ReasoningReplayField::ContentChunks`
  sends each `Part::Thinking` back as a `thinking` chunk of the assistant `content`, as Mistral
  asks. It is the default for provider `mistral`; `with_reasoning_replay(false)` turns it off.
- **Mistral Large 4 reasoning effort** (`adk-model`): a request's `effort` reaches
  `mistral-large-4`, `mistral-large-4-0`, `mistral-large-latest` and `mistral-large`, and a
  level Large 4 answers with HTTP 400 (`none`, `minimal`, `xhigh`, `max`) is sent as the
  nearest it takes, or under `EffortPolicy::Refuse` fails before sending with
  `model.mistral.effort_unsupported`.
