- **Anthropic failures without an HTTP response get their real category** (`adk-model`): a
  decode failure is `Internal`; a stream, I/O or HTTP-client failure is `Unavailable` and
  retried; a validation or URL failure is `InvalidInput`; an abort is `Cancelled`. Each keeps
  its own message, and none records upstream status `0`. They were all `InvalidInput` and never
  retried.
