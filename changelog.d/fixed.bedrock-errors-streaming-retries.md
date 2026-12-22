- **Bedrock failures fall back and retry** (`adk-model`): `BedrockClient` reported every AWS
  failure as an internal error, so throttling and outages were not retried and `FallbackLlm`
  stopped at the first model. Each AWS exception now has its category (throttling is
  `RateLimited`, service and model failures `Unavailable`, `ModelTimeoutException` `Timeout`,
  bad input, access and missing models their own), with the upstream status and retry delay. A
  stream that ends without a stop reason fails with `model.bedrock.incomplete_stream` instead of
  passing for a finished answer.
- **Bedrock streams turns that declare tools** (`adk-model`): a request with tools waited for the
  whole reply even when the run asked to stream. Streaming needs the
  `bedrock:InvokeModelWithResponseStream` permission. A role that allows only
  `bedrock:InvokeModel`, or a model that refuses tools in a streamed request, is called without
  streaming from then on.
- **`BedrockClient::with_retry_config` is honoured** (`adk-model`): the setting was stored and
  never read, and the AWS SDK's three attempts applied whatever it said.
